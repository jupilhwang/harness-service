//! Source connectors: built-in sources plus external CLI plugins.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

mod plugin;
mod upnote;

use crate::resources::{self, IngestOptions, ResourceError, ResourceRecord, ResourceStore};
use crate::vfs::VirtualFs;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy)]
pub struct ConnectorRequest<'a> {
    pub source: &'a str,
    pub opts: &'a IngestOptions,
    pub target: Option<&'a str>,
    pub previous: Option<&'a ResourceRecord>,
    pub now: i64,
}

pub trait Connector: Send + Sync {
    fn id(&self) -> &str;

    fn sync<'a>(
        &'a self,
        vfs: &'a VirtualFs,
        req: ConnectorRequest<'a>,
    ) -> BoxFuture<'a, Result<ResourceRecord, ResourceError>>;
}

struct LocalConnector;

impl Connector for LocalConnector {
    fn id(&self) -> &str {
        "local"
    }

    fn sync<'a>(
        &'a self,
        vfs: &'a VirtualFs,
        req: ConnectorRequest<'a>,
    ) -> BoxFuture<'a, Result<ResourceRecord, ResourceError>> {
        Box::pin(async move {
            if req.source.contains("://") {
                return Err(ResourceError::UnsupportedSource(req.source.to_string()));
            }
            let target = req.target.or(req.opts.to.as_deref());
            resources::ingest_local_with_excludes(
                vfs,
                Path::new(req.source),
                target,
                &req.opts.description,
                &req.opts.exclude,
            )
        })
    }
}

struct HttpConnector;

impl Connector for HttpConnector {
    fn id(&self) -> &str {
        "http"
    }

    fn sync<'a>(
        &'a self,
        vfs: &'a VirtualFs,
        req: ConnectorRequest<'a>,
    ) -> BoxFuture<'a, Result<ResourceRecord, ResourceError>> {
        Box::pin(async move {
            let site = req.opts.site || req.previous.map(|p| p.kind == "site").unwrap_or(false);
            let target = req.target.or(req.opts.to.as_deref());
            resources::ingest_url_with_opts(
                vfs,
                req.source,
                site,
                target,
                &req.opts.description,
                req.opts,
                req.previous,
            )
            .await
        })
    }
}

struct GitConnector;

impl Connector for GitConnector {
    fn id(&self) -> &str {
        "git"
    }

    fn sync<'a>(
        &'a self,
        vfs: &'a VirtualFs,
        req: ConnectorRequest<'a>,
    ) -> BoxFuture<'a, Result<ResourceRecord, ResourceError>> {
        Box::pin(async move {
            let target = req.target.or(req.opts.to.as_deref());
            resources::ingest_git_with_excludes(
                vfs,
                req.source,
                target,
                &req.opts.description,
                &req.opts.exclude,
            )
        })
    }
}

struct DbConnector;

impl Connector for DbConnector {
    fn id(&self) -> &str {
        "db"
    }

    fn sync<'a>(
        &'a self,
        vfs: &'a VirtualFs,
        req: ConnectorRequest<'a>,
    ) -> BoxFuture<'a, Result<ResourceRecord, ResourceError>> {
        Box::pin(async move {
            let resolved = if let Some(env_name) = req.opts.url_env.as_deref() {
                std::env::var(env_name).map_err(|_| {
                    ResourceError::InvalidTarget(format!(
                        "environment variable '{env_name}' is not set"
                    ))
                })?
            } else if let Some(db_url) = req.opts.db_url.as_deref() {
                db_url.to_string()
            } else {
                req.source.trim().to_string()
            };
            let mut opts = req.opts.clone();
            if let Some(target) = req.target {
                opts.to = Some(target.to_string());
            }
            resources::db::ingest_db(vfs, &resolved, &opts).await
        })
    }
}

struct UpNoteConnector;

impl Connector for UpNoteConnector {
    fn id(&self) -> &str {
        "upnote"
    }

    fn sync<'a>(
        &'a self,
        vfs: &'a VirtualFs,
        req: ConnectorRequest<'a>,
    ) -> BoxFuture<'a, Result<ResourceRecord, ResourceError>> {
        Box::pin(async move {
            let dir = upnote::resolve_upnote_source(req.source)?;
            let target = req
                .target
                .or(req.opts.to.as_deref())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or("resources/upnote");
            let mut excludes = req.opts.exclude.clone();
            for default in ["trash", ".DS_Store"] {
                if !excludes.iter().any(|e| e == default) {
                    excludes.push(default.to_string());
                }
            }
            let source_label = if req.source.trim().is_empty() {
                "upnote://"
            } else {
                req.source
            };
            let mut record = resources::ingest_local_with_excludes(
                vfs,
                &dir,
                Some(target),
                &req.opts.description,
                &excludes,
            )?;
            record.kind = "upnote".to_string();
            record.source = source_label.to_string();
            record.connector = Some("upnote".to_string());
            Ok(record)
        })
    }
}

struct ExternalConnector {
    id: String,
}

impl ExternalConnector {
    fn new(id: &str) -> Self {
        Self { id: id.to_string() }
    }
}

fn safe_target_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "plugin".to_string()
    } else {
        cleaned
    }
}

fn plugin_target(
    id: &str,
    opts: &IngestOptions,
    target_override: Option<&str>,
) -> Result<String, ResourceError> {
    let chosen = target_override
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .or_else(|| opts.to.as_deref().map(str::trim).filter(|t| !t.is_empty()));
    let rel = match chosen {
        Some(to) => VirtualFs::normalize_uri(to)?,
        None => format!("resources/{}", safe_target_id(id)),
    };
    Ok(crate::resources::ensure_resources_prefix(rel))
}

impl Connector for ExternalConnector {
    fn id(&self) -> &str {
        &self.id
    }

    fn sync<'a>(
        &'a self,
        vfs: &'a VirtualFs,
        req: ConnectorRequest<'a>,
    ) -> BoxFuture<'a, Result<ResourceRecord, ResourceError>> {
        Box::pin(async move {
            let target_rel = plugin_target(&self.id, req.opts, req.target)?;
            plugin::sync(&self.id, vfs, req, &target_rel).await
        })
    }
}

fn builtin_by_id(id: &str) -> Option<Box<dyn Connector>> {
    match id {
        // `file` is reserved for the external `file://` plugin; legacy
        // records with `kind=file` and no connector are mapped below.
        "local" | "dir" => Some(Box::new(LocalConnector)),
        "http" | "url" | "site" | "feed" | "sitemap" => Some(Box::new(HttpConnector)),
        "git" | "repo" => Some(Box::new(GitConnector)),
        "db" | "sqlite" | "postgres" | "postgresql" => Some(Box::new(DbConnector)),
        "upnote" => Some(Box::new(UpNoteConnector)),
        _ => None,
    }
}

fn is_git_source(source: &str) -> bool {
    source.starts_with("git@")
        || source.starts_with("ssh://")
        || source.starts_with("git://")
        || source.ends_with(".git")
}

fn resolve_connector(source: &str, opts: &IngestOptions) -> Box<dyn Connector> {
    if let Some(id) = opts
        .connector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(connector) = builtin_by_id(id) {
            return connector;
        }
        return Box::new(ExternalConnector::new(id));
    }

    let trimmed = source.trim();
    if trimmed == "upnote" || trimmed.starts_with("upnote://") {
        Box::new(UpNoteConnector)
    } else if trimmed.starts_with("file://") {
        Box::new(ExternalConnector::new("file"))
    } else if trimmed.starts_with("sqlite://")
        || trimmed.starts_with("postgres://")
        || trimmed.starts_with("postgresql://")
        || opts.db_url.is_some()
        || opts.url_env.is_some()
    {
        Box::new(DbConnector)
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Box::new(HttpConnector)
    } else if is_git_source(trimmed) {
        Box::new(GitConnector)
    } else {
        Box::new(LocalConnector)
    }
}

fn connector_for_record(record: &ResourceRecord) -> Box<dyn Connector> {
    if let Some(id) = record
        .connector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(connector) = builtin_by_id(id) {
            return connector;
        }
        return Box::new(ExternalConnector::new(id));
    }
    if record.kind == "file" {
        return Box::new(LocalConnector);
    }
    if let Some(connector) = builtin_by_id(record.kind.as_str()) {
        return connector;
    }
    Box::new(ExternalConnector::new(&record.kind))
}

/// Ingest a source through the matching built-in or external connector.
pub async fn ingest(
    vfs: &VirtualFs,
    source: &str,
    opts: &IngestOptions,
) -> Result<ResourceRecord, ResourceError> {
    let connector = resolve_connector(source, opts);
    let req = ConnectorRequest {
        source,
        opts,
        target: None,
        previous: None,
        now: chrono::Utc::now().timestamp(),
    };
    let mut record = connector.sync(vfs, req).await?;
    record.tags = opts.tags.clone();
    record.watch_interval = opts.watch_interval;
    record.options = Some(opts.to_stored_json());
    if record.connector.is_none() {
        record.connector = Some(connector.id().to_string());
    }
    Ok(record)
}

/// Refresh resources whose watch interval is due.
pub async fn refresh_due(
    vfs: &VirtualFs,
    store: &ResourceStore,
    now: i64,
) -> Result<Vec<ResourceRecord>, ResourceError> {
    let mut refreshed = Vec::new();
    for record in store.list()? {
        if record.watch_interval <= 0.0 {
            continue;
        }
        let interval_secs = (record.watch_interval * 60.0) as i64;
        if record.last_refreshed + interval_secs > now {
            continue;
        }
        let opts = record
            .options
            .as_ref()
            .map(IngestOptions::from_stored_json)
            .unwrap_or_default();
        let connector = connector_for_record(&record);
        let uri_rel = record
            .uri
            .strip_prefix("viking://")
            .unwrap_or(&record.uri)
            .to_string();
        let req = ConnectorRequest {
            source: &record.source,
            opts: &opts,
            target: Some(&uri_rel),
            previous: Some(&record),
            now,
        };
        let mut updated = connector.sync(vfs, req).await?;
        updated.tags = record.tags.clone();
        updated.watch_interval = record.watch_interval;
        updated.last_refreshed = now;
        updated.options = record.options.clone();
        if updated.connector.is_none() {
            updated.connector = record
                .connector
                .clone()
                .or_else(|| Some(connector.id().to_string()));
        }
        if updated.state.is_none() {
            updated.state = record.state.clone();
        }
        store.upsert(updated.clone())?;
        refreshed.push(updated);
    }
    Ok(refreshed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::ResourceStore;
    use crate::vfs::VirtualFs;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use tempfile::TempDir;

    struct EnvGuard {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn write_script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn external_plugin_ingests_and_refreshes_with_state() {
        let dir = TempDir::new().unwrap();
        let script = write_script(
            dir.path(),
            "plugin.sh",
            r#"#!/bin/sh
input=$(cat)
case "$input" in *'"bucket":"my-bucket"'*) ;; *) echo "missing bucket param" >&2; exit 7;; esac
V=1
case "$input" in *'"cursor":"c1"'*) V=2;; esac
printf '{"type":"file","path":"notes/a.md","content":"plugin v%s"}\n' "$V"
printf '%s\n' '{"type":"file","path":"img.bin","content_base64":"aGk="}'
printf '%s\n' '{"type":"delete","path":"notes/old.md"}'
printf '{"type":"meta","kind":"fake","canonical":"https://example.test","etag":"e%s","state":{"cursor":"c%s"}}\n' "$V" "$V"
"#,
        );
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        let store = ResourceStore::new(vfs.root());
        vfs.write("resources/custom/notes/old.md", "old").unwrap();

        let mut params = BTreeMap::new();
        params.insert("bucket".to_string(), json!("my-bucket"));
        let opts = IngestOptions {
            to: Some("resources/custom".into()),
            description: "from plugin".into(),
            tags: vec!["plugin".into()],
            watch_interval: 60.0,
            connector: Some(script.to_string_lossy().into_owned()),
            params,
            ..Default::default()
        };

        let rec = ingest(&vfs, "s3://my-bucket/prefix", &opts).await.unwrap();
        assert_eq!(rec.kind, "fake");
        assert_eq!(
            rec.connector.as_deref(),
            Some(script.to_string_lossy().as_ref())
        );
        assert_eq!(rec.canonical.as_deref(), Some("https://example.test"));
        assert_eq!(rec.etag.as_deref(), Some("e1"));
        assert_eq!(rec.state, Some(json!({"cursor": "c1"})));
        assert_eq!(
            vfs.read("resources/custom/notes/a.md").unwrap(),
            "plugin v1"
        );
        assert_eq!(
            std::fs::read(vfs.resolve("resources/custom/img.bin").unwrap()).unwrap(),
            b"hi"
        );
        assert!(!vfs
            .resolve("resources/custom/notes/old.md")
            .unwrap()
            .exists());

        let mut stored = rec.clone();
        stored.last_refreshed = 0;
        store.upsert(stored).unwrap();
        let refreshed = refresh_due(&vfs, &store, 1_000_000).await.unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(
            vfs.read("resources/custom/notes/a.md").unwrap(),
            "plugin v2"
        );
        assert_eq!(refreshed[0].etag.as_deref(), Some("e2"));
        assert_eq!(refreshed[0].state, Some(json!({"cursor": "c2"})));
        assert_eq!(
            store.list().unwrap()[0].state,
            Some(json!({"cursor": "c2"}))
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn discovers_plugin_from_connector_dir() {
        let dir = TempDir::new().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        write_script(
            &bin_dir,
            "openkb-connector-fake",
            r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"type":"file","path":"hello.md","content":"discovered"}'
"#,
        );
        let _guard = EnvGuard::set("OPENKB_CONNECTOR_DIR", bin_dir.to_str().unwrap());
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        let opts = IngestOptions {
            connector: Some("fake".into()),
            ..Default::default()
        };
        let rec = ingest(&vfs, "anything", &opts).await.unwrap();
        assert_eq!(rec.uri, "viking://resources/fake");
        assert_eq!(vfs.read("resources/fake/hello.md").unwrap(), "discovered");
    }

    #[tokio::test]
    async fn plugin_errors_include_status_and_stderr() {
        let dir = TempDir::new().unwrap();
        let script = write_script(
            dir.path(),
            "fail.sh",
            "#!/bin/sh\ncat >/dev/null\necho 'plugin boom' >&2\nexit 4\n",
        );
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        let opts = IngestOptions {
            connector: Some(script.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let err = ingest(&vfs, "x", &opts).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("plugin boom"), "got: {msg}");
        assert!(msg.contains("4"), "got: {msg}");
    }

    #[tokio::test]
    async fn plugin_rejects_path_traversal() {
        let dir = TempDir::new().unwrap();
        let script = write_script(
            dir.path(),
            "escape.sh",
            r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"type":"file","path":"../escape.md","content":"bad"}'
"#,
        );
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        let opts = IngestOptions {
            connector: Some(script.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let err = ingest(&vfs, "x", &opts).await.unwrap_err();
        assert!(err.to_string().contains("escapes target"), "got: {err}");
        assert!(!dir.path().join("vfs/escape.md").exists());
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn upnote_connector_ingests_markdown_and_refreshes() {
        let dir = TempDir::new().unwrap();
        let backup = dir.path().join("UpNote Backup");
        let markdown = backup.join("acct/Markdown");
        let space = markdown.join("General Space");
        std::fs::create_dir_all(space.join("notebooks")).unwrap();
        std::fs::create_dir_all(space.join("trash")).unwrap();
        std::fs::write(space.join("a.md"), "note a").unwrap();
        std::fs::write(space.join("notebooks/nb.md"), "notebook").unwrap();
        std::fs::write(space.join("trash/old.md"), "trash").unwrap();
        let _guard = EnvGuard::set("OPENKB_UPNOTE_BACKUP_DIR", backup.to_str().unwrap());

        let vfs = VirtualFs::new(dir.path().join("vfs"));
        let store = ResourceStore::new(vfs.root());
        let opts = IngestOptions {
            to: Some("resources/upnote".into()),
            description: "UpNote notes".into(),
            tags: vec!["upnote".into()],
            watch_interval: 60.0,
            ..Default::default()
        };
        let mut rec = ingest(&vfs, "upnote://", &opts).await.unwrap();
        assert_eq!(rec.kind, "upnote");
        assert_eq!(rec.connector.as_deref(), Some("upnote"));
        assert_eq!(rec.source, "upnote://");
        assert_eq!(vfs.read("resources/upnote/a.md").unwrap(), "note a");
        assert_eq!(
            vfs.read("resources/upnote/notebooks/nb.md").unwrap(),
            "notebook"
        );
        assert!(!vfs
            .resolve("resources/upnote/trash/old.md")
            .unwrap()
            .exists());

        std::fs::write(space.join("a.md"), "note a updated").unwrap();
        std::fs::write(space.join("new.md"), "new note").unwrap();
        rec.last_refreshed = 0;
        store.upsert(rec).unwrap();
        let refreshed = refresh_due(&vfs, &store, 1_000_000).await.unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].kind, "upnote");
        assert_eq!(vfs.read("resources/upnote/a.md").unwrap(), "note a updated");
        assert_eq!(vfs.read("resources/upnote/new.md").unwrap(), "new note");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn file_uri_plugin_ingests_updates_and_deletes() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("notes");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join("a.md"), "hello").unwrap();
        std::fs::write(src.join("sub/b.md"), "world").unwrap();
        std::fs::write(src.join("bin.bin"), [0xff_u8, 0x00, 0x01]).unwrap();
        std::fs::write(src.join(".git/config"), "skip").unwrap();

        let plugin_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins");
        let _guard = EnvGuard::set("OPENKB_CONNECTOR_DIR", plugin_dir.to_str().unwrap());
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        let store = ResourceStore::new(vfs.root());
        let uri = format!("file://{}", src.display());
        let opts = IngestOptions {
            to: Some("resources/notes".into()),
            watch_interval: 60.0,
            ..Default::default()
        };

        let rec = ingest(&vfs, &uri, &opts).await.unwrap();
        assert_eq!(rec.kind, "dir");
        assert_eq!(rec.connector.as_deref(), Some("file"));
        assert_eq!(rec.source, uri);
        assert_eq!(vfs.read("resources/notes/a.md").unwrap(), "hello");
        assert_eq!(vfs.read("resources/notes/sub/b.md").unwrap(), "world");
        assert_eq!(
            std::fs::read(vfs.resolve("resources/notes/bin.bin").unwrap()).unwrap(),
            [0xff, 0x00, 0x01]
        );
        assert!(!vfs.resolve("resources/notes/.git/config").unwrap().exists());

        std::fs::remove_file(src.join("a.md")).unwrap();
        std::fs::write(src.join("sub/b.md"), "world2").unwrap();
        std::fs::write(src.join("c.md"), "new").unwrap();
        let mut stored = rec.clone();
        stored.last_refreshed = 0;
        store.upsert(stored).unwrap();
        let refreshed = refresh_due(&vfs, &store, 1_000_000).await.unwrap();
        assert_eq!(refreshed.len(), 1);
        assert!(!vfs.resolve("resources/notes/a.md").unwrap().exists());
        assert_eq!(vfs.read("resources/notes/sub/b.md").unwrap(), "world2");
        assert_eq!(vfs.read("resources/notes/c.md").unwrap(), "new");

        let mut explicit = opts.clone();
        explicit.connector = Some("file".into());
        explicit.to = Some("resources/single".into());
        let rec_single = ingest(
            &vfs,
            &format!("file://{}", src.join("c.md").display()),
            &explicit,
        )
        .await
        .unwrap();
        assert_eq!(rec_single.kind, "file");
        assert_eq!(rec_single.connector.as_deref(), Some("file"));
        assert_eq!(vfs.read("resources/single/c.md").unwrap(), "new");
    }
}
