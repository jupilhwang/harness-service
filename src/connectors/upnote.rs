//! UpNote backup source resolution.

use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::resources::ResourceError;

const DEFAULT_SPACE: &str = "General Space";

fn safe_space_path(spec: &str) -> Result<PathBuf, ResourceError> {
    let mut out = PathBuf::new();
    for comp in Path::new(spec).components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => {
                return Err(ResourceError::InvalidTarget(format!(
                    "invalid UpNote space: '{spec}'"
                )))
            }
        }
    }
    Ok(out)
}

fn latest_account_markdown(root: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<(SystemTime, PathBuf, PathBuf)> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let markdown = path.join("Markdown");
            if markdown.is_dir() {
                let modified = path
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                Some((modified, path.clone(), markdown))
            } else {
                None
            }
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    candidates
        .into_iter()
        .next()
        .map(|(_, _, markdown)| markdown)
}

fn markdown_root(path: &Path) -> Option<PathBuf> {
    if path.join("Markdown").is_dir() {
        return Some(path.join("Markdown"));
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("Markdown") && path.is_dir() {
        return Some(path.to_path_buf());
    }
    if path.join(DEFAULT_SPACE).is_dir() {
        return Some(path.to_path_buf());
    }
    latest_account_markdown(path)
}

fn default_backup_root() -> Result<PathBuf, ResourceError> {
    if let Ok(raw) = std::env::var("OPENKB_UPNOTE_BACKUP_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if path.is_dir() {
                return Ok(path);
            }
            return Err(ResourceError::InvalidTarget(format!(
                "OPENKB_UPNOTE_BACKUP_DIR not found: {}",
                path.display()
            )));
        }
    }
    let home = dirs::home_dir().ok_or_else(|| {
        ResourceError::InvalidTarget("cannot locate home directory for UpNote backup".into())
    })?;
    let path = home.join(
        "Library/Containers/com.getupnote.desktop/Data/Library/Application Support/UpNote/UpNote Backup",
    );
    if path.is_dir() {
        Ok(path)
    } else {
        Err(ResourceError::InvalidTarget(format!(
            "UpNote backup not found at {}; set OPENKB_UPNOTE_BACKUP_DIR or pass a path",
            path.display()
        )))
    }
}

fn resolve_space(base: &Path, spec: &str) -> Result<PathBuf, ResourceError> {
    let spec = spec.trim();
    let space = if spec.is_empty() { DEFAULT_SPACE } else { spec };
    let rel = safe_space_path(space)?;
    let candidate = base.join(&rel);
    if candidate.is_dir() {
        return Ok(candidate);
    }
    let mut available: Vec<String> = std::fs::read_dir(base)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().to_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    available.sort();
    Err(ResourceError::InvalidTarget(format!(
        "UpNote space '{space}' not found under {} (available: {})",
        base.display(),
        available.join(", ")
    )))
}

/// Resolve `upnote://`, `upnote://<space>`, `upnote`, or an explicit backup/Markdown path.
pub(crate) fn resolve_upnote_source(source: &str) -> Result<PathBuf, ResourceError> {
    let raw = source.trim();
    let is_spec = raw.is_empty() || raw == "upnote" || raw.starts_with("upnote://");
    if is_spec {
        let spec = raw.strip_prefix("upnote://").unwrap_or("");
        let root = default_backup_root()?;
        let markdown = markdown_root(&root).ok_or_else(|| {
            ResourceError::InvalidTarget(format!(
                "could not find an UpNote Markdown backup under {}",
                root.display()
            ))
        })?;
        return resolve_space(&markdown, spec);
    }

    let path = PathBuf::from(raw);
    if !path.exists() {
        return Err(ResourceError::InvalidTarget(format!(
            "UpNote source not found: {raw}"
        )));
    }
    if path.is_dir() {
        if let Some(markdown) = markdown_root(&path) {
            if path.join("Markdown").is_dir()
                || path.file_name().and_then(|n| n.to_str()) == Some("Markdown")
                || path.join(DEFAULT_SPACE).is_dir()
                || latest_account_markdown(&path).is_some()
            {
                return resolve_space(&markdown, "");
            }
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_explicit_general_space_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let space = dir.path().join("General Space");
        std::fs::create_dir_all(&space).unwrap();
        assert_eq!(
            resolve_upnote_source(space.to_str().unwrap()).unwrap(),
            space
        );
    }

    #[test]
    fn resolves_account_markdown_root_to_general_space() {
        let dir = tempfile::TempDir::new().unwrap();
        let backup = dir.path().join("UpNote Backup");
        let space = backup.join("acct/Markdown/General Space");
        std::fs::create_dir_all(&space).unwrap();
        assert_eq!(
            resolve_upnote_source(backup.to_str().unwrap()).unwrap(),
            space
        );
    }

    #[test]
    #[serial_test::serial]
    fn rejects_space_traversal() {
        let dir = tempfile::TempDir::new().unwrap();
        let markdown = dir.path().join("Markdown");
        std::fs::create_dir_all(markdown.join("General Space")).unwrap();
        let old = std::env::var("OPENKB_UPNOTE_BACKUP_DIR").ok();
        std::env::set_var("OPENKB_UPNOTE_BACKUP_DIR", dir.path());
        let err = resolve_upnote_source("upnote://../secret").unwrap_err();
        match old {
            Some(v) => std::env::set_var("OPENKB_UPNOTE_BACKUP_DIR", v),
            None => std::env::remove_var("OPENKB_UPNOTE_BACKUP_DIR"),
        }
        assert!(
            err.to_string().contains("invalid UpNote space"),
            "got: {err}"
        );
    }
}
