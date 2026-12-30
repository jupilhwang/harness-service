use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginManifest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

pub fn load_manifest(path: &Path) -> Result<PluginManifest, String> {
    let text =
        std::fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let manifest: PluginManifest =
        serde_json::from_str(&text).map_err(|err| format!("parse {}: {err}", path.display()))?;
    if manifest.id.trim().is_empty() {
        return Err("plugin manifest id must not be empty".to_string());
    }
    Ok(manifest)
}

pub fn list_manifests(plugins_dir: &Path) -> Vec<PluginManifest> {
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut manifests: Vec<PluginManifest> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter_map(|path| {
            let manifest_path = if path.is_dir() {
                path.join("manifest.json")
            } else if path.extension().is_some_and(|ext| ext == "json") {
                path
            } else {
                return None;
            };
            load_manifest(&manifest_path).ok()
        })
        .collect();
    manifests.sort_by(|a, b| a.id.cmp(&b.id));
    manifests
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginMeta {
    pub kind: Option<String>,
    pub canonical: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_hash: Option<String>,
    pub state: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginEvent {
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
        state: Option<serde_json::Value>,
    },
}

#[async_trait::async_trait]
pub trait PluginHost: Send {
    async fn write_file(&mut self, path: &str, content: &str) -> Result<(), String>;
    async fn delete_file(&mut self, path: &str) -> Result<(), String>;
    async fn set_meta(&mut self, meta: PluginMeta) -> Result<(), String>;
    fn log(&mut self, event: &PluginEvent);
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TestHost {
    pub files: HashMap<String, String>,
    pub deleted: Vec<String>,
    pub meta: PluginMeta,
    pub log: Vec<PluginEvent>,
}

#[async_trait::async_trait]
impl PluginHost for TestHost {
    async fn write_file(&mut self, path: &str, content: &str) -> Result<(), String> {
        self.files.insert(path.to_string(), content.to_string());
        Ok(())
    }

    async fn delete_file(&mut self, path: &str) -> Result<(), String> {
        self.files.remove(path);
        self.deleted.push(path.to_string());
        Ok(())
    }

    async fn set_meta(&mut self, meta: PluginMeta) -> Result<(), String> {
        self.meta = meta;
        Ok(())
    }

    fn log(&mut self, event: &PluginEvent) {
        self.log.push(event.clone());
    }
}

pub async fn apply_events(
    host: &mut impl PluginHost,
    events: &[PluginEvent],
) -> Result<(), String> {
    for event in events {
        host.log(event);
        match event {
            PluginEvent::File { path, content, .. } => {
                let text = content.clone().unwrap_or_default();
                host.write_file(path, &text).await?;
            }
            PluginEvent::Delete { path } => host.delete_file(path).await?,
            PluginEvent::Meta {
                kind,
                canonical,
                etag,
                last_modified,
                content_hash,
                state,
            } => {
                host.set_meta(PluginMeta {
                    kind: kind.clone(),
                    canonical: canonical.clone(),
                    etag: etag.clone(),
                    last_modified: last_modified.clone(),
                    content_hash: content_hash.clone(),
                    state: state.clone(),
                })
                .await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_requires_id() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("manifest.json");
        std::fs::write(&path, r#"{"name":"x"}"#).unwrap();
        assert!(load_manifest(&path).is_err());
        std::fs::write(&path, r#"{"id":"echo","name":"Echo","version":"1.0"}"#).unwrap();
        assert_eq!(load_manifest(&path).unwrap().id, "echo");
    }

    #[tokio::test]
    async fn test_host_applies_events_offline() {
        let mut host = TestHost::default();
        apply_events(
            &mut host,
            &[
                PluginEvent::File {
                    path: "a.md".into(),
                    content: Some("hello".into()),
                    content_base64: None,
                },
                PluginEvent::Meta {
                    kind: Some("doc".into()),
                    canonical: None,
                    etag: Some("etag-1".into()),
                    last_modified: None,
                    content_hash: None,
                    state: None,
                },
            ],
        )
        .await
        .unwrap();
        assert_eq!(host.files.get("a.md").map(String::as_str), Some("hello"));
        assert_eq!(host.meta.etag.as_deref(), Some("etag-1"));
    }
}
