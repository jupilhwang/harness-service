//! External connector plugin runner (NDJSON protocol).

use std::path::PathBuf;
use std::process::Stdio;

use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::resources::{ResourceError, ResourceRecord};
use crate::vfs::VirtualFs;

use super::ConnectorRequest;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PluginEvent {
    File {
        path: String,
        #[serde(default)]
        content: Option<String>,
        #[serde(default)]
        content_base64: Option<String>,
    },
    Delete {
        path: String,
    },
    Meta {
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        canonical: Option<String>,
        #[serde(default)]
        etag: Option<String>,
        #[serde(default)]
        last_modified: Option<String>,
        #[serde(default)]
        content_hash: Option<String>,
        #[serde(default)]
        state: Option<Value>,
    },
}

fn resolve_executable(id: &str) -> PathBuf {
    if id.contains('/') || id.contains('\\') {
        return PathBuf::from(id);
    }
    let name = format!("openkb-connector-{id}");
    if let Ok(raw) = std::env::var("OPENKB_CONNECTOR_DIR") {
        for dir in std::env::split_paths(&raw) {
            let candidate = dir.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let candidate = home.join(".config/openkb/connectors").join(&name);
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(name)
}

fn plugin_path(target_rel: &str, path: &str) -> Result<String, ResourceError> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.split('/').any(|seg| seg == "..")
    {
        return Err(ResourceError::InvalidTarget(format!(
            "connector plugin path escapes target: {path}"
        )));
    }
    let rel = VirtualFs::normalize_uri(&format!("{target_rel}/{trimmed}"))?;
    if rel != target_rel && !rel.starts_with(&format!("{target_rel}/")) {
        return Err(ResourceError::InvalidTarget(format!(
            "connector plugin path escapes target: {path}"
        )));
    }
    Ok(rel)
}

fn plugin_error(id: &str, message: impl std::fmt::Display) -> ResourceError {
    ResourceError::Plugin(format!("connector plugin '{id}': {message}"))
}

/// Run `openkb-connector-<id>` and apply its NDJSON event stream to the VFS.
pub(super) async fn sync(
    id: &str,
    vfs: &VirtualFs,
    req: ConnectorRequest<'_>,
    target_rel: &str,
) -> Result<ResourceRecord, ResourceError> {
    let executable = resolve_executable(id);
    let previous = req.previous.map(|p| {
        json!({
            "uri": p.uri,
            "kind": p.kind,
            "source": p.source,
            "etag": p.etag,
            "last_modified": p.last_modified,
            "content_hash": p.content_hash,
            "state": p.state,
        })
    });
    let payload = json!({
        "protocol": 1,
        "action": "sync",
        "connector": id,
        "source": req.source,
        "target": format!("viking://{target_rel}"),
        "description": req.opts.description,
        "tags": req.opts.tags,
        "watch_interval": req.opts.watch_interval,
        "options": req.opts,
        "params": req.opts.params,
        "previous": previous,
    });

    const PLUGIN_TIMEOUT_SECS: u64 = 120;
    const PLUGIN_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
    let mut child = tokio::process::Command::new(&executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            plugin_error(
                id,
                format!("failed to start '{}': {e}", executable.display()),
            )
        })?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| plugin_error(id, "stdin pipe was not available"))?;
    stdin
        .write_all(payload.to_string().as_bytes())
        .await
        .map_err(|e| plugin_error(id, format!("failed to write request: {e}")))?;
    drop(stdin);

    let output = match tokio::time::timeout(
        std::time::Duration::from_secs(PLUGIN_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await
    {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(plugin_error(id, format!("failed to wait: {e}"))),
        Err(_) => {
            return Err(plugin_error(
                id,
                format!("connector timed out after {PLUGIN_TIMEOUT_SECS}s"),
            ))
        }
    };
    if output.stdout.len() > PLUGIN_MAX_OUTPUT_BYTES
        || output.stderr.len() > PLUGIN_MAX_OUTPUT_BYTES
    {
        return Err(plugin_error(
            id,
            "connector output exceeded the 16 MB limit".to_string(),
        ));
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let excerpt: String = stderr.trim().chars().take(500).collect();
        return Err(plugin_error(
            id,
            format!("exited with {}: {excerpt}", output.status),
        ));
    }

    let mut kind: Option<String> = None;
    let mut canonical = None;
    let mut etag = None;
    let mut last_modified = None;
    let mut content_hash = None;
    let mut state = None;

    let stdout = String::from_utf8_lossy(&output.stdout);
    for (idx, line) in stdout.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let event: PluginEvent = serde_json::from_str(line)
            .map_err(|e| plugin_error(id, format!("invalid event on line {}: {e}", idx + 1)))?;
        match event {
            PluginEvent::File {
                path,
                content,
                content_base64,
            } => {
                let rel = plugin_path(target_rel, &path)?;
                match (content, content_base64) {
                    (Some(text), None) => vfs.write(&rel, &text)?,
                    (None, Some(encoded)) => {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(encoded.trim())
                            .map_err(|e| {
                                plugin_error(id, format!("invalid base64 for '{path}': {e}"))
                            })?;
                        vfs.write_bytes(&rel, &bytes)?;
                    }
                    _ => {
                        return Err(plugin_error(
                            id,
                            format!("file event '{path}' must contain exactly one of content/content_base64"),
                        ))
                    }
                }
            }
            PluginEvent::Delete { path } => {
                let rel = plugin_path(target_rel, &path)?;
                let _ = vfs.remove(&rel)?;
            }
            PluginEvent::Meta {
                kind: meta_kind,
                canonical: meta_canonical,
                etag: meta_etag,
                last_modified: meta_last_modified,
                content_hash: meta_content_hash,
                state: meta_state,
            } => {
                if meta_kind.is_some() {
                    kind = meta_kind;
                }
                if meta_canonical.is_some() {
                    canonical = meta_canonical;
                }
                if meta_etag.is_some() {
                    etag = meta_etag;
                }
                if meta_last_modified.is_some() {
                    last_modified = meta_last_modified;
                }
                if meta_content_hash.is_some() {
                    content_hash = meta_content_hash;
                }
                if meta_state.is_some() {
                    state = meta_state;
                }
            }
        }
    }

    Ok(ResourceRecord {
        uri: format!("viking://{target_rel}"),
        source: req.source.to_string(),
        kind: kind.unwrap_or_else(|| id.to_string()),
        description: req.opts.description.clone(),
        tags: req.opts.tags.clone(),
        watch_interval: req.opts.watch_interval,
        last_refreshed: req.now,
        canonical,
        etag,
        last_modified,
        content_hash,
        options: None,
        connector: Some(id.to_string()),
        state,
    })
}
