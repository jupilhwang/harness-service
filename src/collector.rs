use std::path::{Path, PathBuf};

use crate::resources::{self, IngestOptions, ResourceError, ResourceRecord, ResourceStore};
use crate::vfs::VirtualFs;

#[derive(Clone, Debug)]
pub struct Collector {
    root: PathBuf,
}

impl Collector {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn from_config(config: &crate::config::Config) -> Self {
        Self::new(config.features.collector_root.clone())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn vfs(&self) -> VirtualFs {
        VirtualFs::new(self.root.clone())
    }

    pub fn store(&self) -> ResourceStore {
        ResourceStore::new(&self.root)
    }

    pub fn list_resources(&self) -> Result<Vec<ResourceRecord>, ResourceError> {
        self.store().list()
    }

    pub async fn ingest(
        &self,
        source: &str,
        opts: &IngestOptions,
    ) -> Result<ResourceRecord, ResourceError> {
        let vfs = self.vfs();
        let record = resources::ingest(&vfs, source, opts).await?;
        self.store().upsert(record.clone())?;
        Ok(record)
    }

    pub async fn refresh_due(&self, now: i64) -> Result<Vec<ResourceRecord>, ResourceError> {
        let vfs = self.vfs();
        let store = self.store();
        resources::refresh_due(&vfs, &store, now).await
    }
}

/// Ask the openkb HTTP daemon to index VFS resource documents into its
/// document/BM25/FTS/vector/graph stores.
pub async fn sync_to_openkb_url(mcp_url: &str) -> Result<usize, String> {
    let base = mcp_url
        .trim()
        .trim_end_matches('/')
        .strip_suffix("/mcp")
        .unwrap_or(mcp_url.trim().trim_end_matches('/'))
        .trim_end_matches('/');
    if base.is_empty() {
        return Err("openkb_mcp_url is empty".to_string());
    }
    let url = format!("{base}/vfs/sync");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| format!("openkb sync client failed: {e}"))?;
    let mut req = client.post(&url);
    if let Ok(token) = std::env::var("OPENKB_HTTP_TOKEN") {
        if !token.trim().is_empty() {
            req = req.bearer_auth(token.trim());
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("openkb sync request failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "openkb sync returned {status}: {}",
            text.chars().take(300).collect::<String>()
        ));
    }
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("openkb sync invalid JSON: {e}"))?;
    Ok(value
        .get("documents")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize)
}

pub async fn sync_to_openkb(config: &crate::config::Config) -> Result<usize, String> {
    sync_to_openkb_url(&config.openkb_mcp_url).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn local_ingest_writes_vfs_and_resource_store() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("note.md");
        fs::write(&file, "hello collector").unwrap();
        let root = dir.path().join("vfs");
        let collector = Collector::new(root.clone());
        let opts = IngestOptions {
            description: "local note".into(),
            ..Default::default()
        };
        let record = collector
            .ingest(file.to_str().unwrap(), &opts)
            .await
            .unwrap();
        assert_eq!(record.kind, "file");
        assert!(collector
            .list_resources()
            .unwrap()
            .iter()
            .any(|r| r.uri == record.uri));
        assert!(root.exists());
    }

    #[tokio::test]
    async fn sync_to_openkb_posts_vfs_sync_and_reads_count() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.starts_with("POST /vfs/sync "), "req={req}");
            let body = r#"{"status":"ok","documents":3}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        });
        let n = sync_to_openkb_url(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        assert_eq!(n, 3);
        server.await.unwrap();
    }
}
