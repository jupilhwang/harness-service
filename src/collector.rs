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
}
