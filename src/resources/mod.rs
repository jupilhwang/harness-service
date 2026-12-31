//! Resource ingestion into the virtual filesystem.
//!
//! Supports local files/directories, HTTP(S) URLs, bounded same-host site
//! crawls, and shallow git clones. Records (including watch intervals) are
//! persisted in `{vfs_root}/.meta/resources.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::vfs::{VfsError, VirtualFs};

mod convert;
mod crawl;
pub(crate) mod db;
mod sources;

pub use convert::{csv_to_markdown, extract_html, json_to_text, rows_to_markdown_table};
pub use sources::{load_sources_file, SourcedIngest};

#[derive(Error, Debug)]
pub enum ResourceError {
    #[error("unsupported source: {0}")]
    UnsupportedSource(String),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("git error: {0}")]
    Git(String),
    #[error("VFS error: {0}")]
    Vfs(#[from] VfsError),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid target: {0}")]
    InvalidTarget(String),
    #[error("database error: {0}")]
    Database(String),
    #[error("connector plugin error: {0}")]
    Plugin(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceRecord {
    pub uri: String,
    pub source: String,
    pub kind: String,
    pub description: String,
    pub tags: Vec<String>,
    pub watch_interval: f64,
    pub last_refreshed: i64,
    #[serde(default)]
    pub canonical: Option<String>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub options: Option<serde_json::Value>,
    /// Connector id used to ingest/refresh this resource.
    #[serde(default)]
    pub connector: Option<String>,
    /// Connector-owned cursor/checkpoint state for incremental refresh.
    #[serde(default)]
    pub state: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct IngestOptions {
    pub to: Option<String>,
    pub description: String,
    pub tags: Vec<String>,
    pub site: bool,
    pub watch_interval: f64,
    pub depth: Option<u32>,
    pub max_pages: Option<usize>,
    pub delay_ms: Option<u64>,
    pub same_prefix: Option<String>,
    pub sitemap: Option<bool>,
    pub query: Option<String>,
    pub table: Option<String>,
    pub url_env: Option<String>,
    pub db_url: Option<String>,
    pub exclude: Vec<String>,
    pub connector: Option<String>,
    pub params: BTreeMap<String, serde_json::Value>,
}

impl IngestOptions {
    pub fn to_stored_json(&self) -> serde_json::Value {
        serde_json::json!({
            "to": self.to,
            "depth": self.depth,
            "max_pages": self.max_pages,
            "delay_ms": self.delay_ms,
            "same_prefix": self.same_prefix,
            "sitemap": self.sitemap,
            "query": self.query,
            "table": self.table,
            "url_env": self.url_env,
            "exclude": self.exclude,
            "connector": self.connector,
            "params": self.params,
        })
    }

    pub fn from_stored_json(v: &serde_json::Value) -> Self {
        let get_str = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
        Self {
            to: get_str("to"),
            depth: v.get("depth").and_then(|x| x.as_u64()).map(|x| x as u32),
            max_pages: v
                .get("max_pages")
                .and_then(|x| x.as_u64())
                .map(|x| x as usize),
            delay_ms: v.get("delay_ms").and_then(|x| x.as_u64()),
            same_prefix: get_str("same_prefix"),
            sitemap: v.get("sitemap").and_then(|x| x.as_bool()),
            query: get_str("query"),
            table: get_str("table"),
            url_env: get_str("url_env"),
            exclude: v
                .get("exclude")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            connector: get_str("connector"),
            params: v
                .get("params")
                .and_then(|x| x.as_object())
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default(),
            ..Default::default()
        }
    }
}

pub struct ResourceStore {
    path: PathBuf,
}

impl ResourceStore {
    pub fn new(vfs_root: &Path) -> Self {
        Self {
            path: vfs_root.join(".meta").join("resources.json"),
        }
    }

    pub fn load(&self) -> Result<Vec<ResourceRecord>, ResourceError> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let data = std::fs::read_to_string(&self.path)?;
        if data.trim().is_empty() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_str(&data)?)
    }

    fn save(&self, records: &[ResourceRecord]) -> Result<(), ResourceError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(records)?)?;
        Ok(())
    }

    pub fn upsert(&self, record: ResourceRecord) -> Result<(), ResourceError> {
        let mut records = self.load()?;
        records.retain(|r| r.uri != record.uri);
        records.push(record);
        records.sort_by(|a, b| a.uri.cmp(&b.uri));
        self.save(&records)
    }

    pub fn list(&self) -> Result<Vec<ResourceRecord>, ResourceError> {
        let mut records = self.load()?;
        records.sort_by(|a, b| a.uri.cmp(&b.uri));
        Ok(records)
    }

    pub fn list_watches(&self) -> Result<Vec<ResourceRecord>, ResourceError> {
        Ok(self
            .load()?
            .into_iter()
            .filter(|r| r.watch_interval > 0.0)
            .collect())
    }

    pub fn cancel_watch(&self, uri: &str) -> Result<bool, ResourceError> {
        let wanted = VirtualFs::normalize_uri(uri).unwrap_or_else(|_| uri.to_string());
        let mut records = self.load()?;
        let mut found = false;
        for record in &mut records {
            let current = VirtualFs::normalize_uri(&record.uri).unwrap_or_default();
            if record.uri == uri || current == wanted {
                if record.watch_interval > 0.0 {
                    record.watch_interval = 0.0;
                    found = true;
                }
            }
        }
        if found {
            self.save(&records)?;
        }
        Ok(found)
    }
}

fn new_record(
    uri: String,
    source: String,
    kind: &str,
    description: &str,
    now: i64,
) -> ResourceRecord {
    ResourceRecord {
        uri,
        source,
        kind: kind.to_string(),
        description: description.to_string(),
        tags: Vec::new(),
        watch_interval: 0.0,
        last_refreshed: now,
        canonical: None,
        etag: None,
        last_modified: None,
        content_hash: None,
        options: None,
        connector: None,
        state: None,
    }
}

pub(crate) fn ensure_resources_prefix(rel: String) -> String {
    if rel == "resources" || rel.starts_with("resources/") {
        rel
    } else if rel.is_empty() {
        "resources".to_string()
    } else {
        format!("resources/{rel}")
    }
}

fn copy_dir_into(
    vfs: &VirtualFs,
    src: &Path,
    target_rel: &str,
    excludes: &[String],
) -> Result<(), ResourceError> {
    std::fs::create_dir_all(vfs.resolve(target_rel)?)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || excludes.iter().any(|ex| ex == &name) {
            continue;
        }
        let path = entry.path();
        let child_target = format!("{target_rel}/{name}");
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            copy_dir_into(vfs, &path, &child_target, excludes)?;
        } else if file_type.is_file() {
            let bytes = std::fs::read(&path)?;
            let converted = convert::convert_file_content(&child_target, &bytes);
            let next_bytes: &[u8] = converted
                .as_deref()
                .map(str::as_bytes)
                .unwrap_or(bytes.as_slice());
            let dest = vfs.resolve(&child_target).ok();
            if dest
                .as_ref()
                .and_then(|p| std::fs::read(p).ok())
                .is_some_and(|existing| existing == next_bytes)
            {
                continue;
            }
            match converted {
                Some(text) => vfs.write(&child_target, &text)?,
                None => vfs.write_bytes(&child_target, &bytes)?,
            }
        }
    }
    Ok(())
}

fn derive_repo_name(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':']).next().unwrap_or("repo");
    let name = last.strip_suffix(".git").unwrap_or(last);
    if name.is_empty() {
        "repo".to_string()
    } else {
        name.to_string()
    }
}

pub async fn ingest(
    vfs: &VirtualFs,
    source: &str,
    opts: &IngestOptions,
) -> Result<ResourceRecord, ResourceError> {
    crate::connectors::ingest(vfs, source, opts).await
}

pub fn ingest_local(
    vfs: &VirtualFs,
    path: &Path,
    to: Option<&str>,
    description: &str,
) -> Result<ResourceRecord, ResourceError> {
    ingest_local_with_excludes(vfs, path, to, description, &[])
}

pub fn ingest_local_with_excludes(
    vfs: &VirtualFs,
    path: &Path,
    to: Option<&str>,
    description: &str,
    excludes: &[String],
) -> Result<ResourceRecord, ResourceError> {
    let src = std::fs::canonicalize(path)
        .map_err(|_| ResourceError::InvalidTarget(format!("path not found: {}", path.display())))?;
    let now = chrono::Utc::now().timestamp();
    if src.is_file() {
        let file_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| ResourceError::InvalidTarget("invalid file name".into()))?;
        let target_rel = match to {
            Some(t) if !t.trim().is_empty() => {
                let base = VirtualFs::normalize_uri(t)?;
                if t.ends_with('/') {
                    if base.is_empty() {
                        file_name.to_string()
                    } else {
                        format!("{base}/{file_name}")
                    }
                } else {
                    base
                }
            }
            _ => format!("resources/{file_name}"),
        };
        let target_rel = ensure_resources_prefix(target_rel);
        let bytes = std::fs::read(&src)?;
        match convert::convert_file_content(&target_rel, &bytes) {
            Some(text) => vfs.write(&target_rel, &text)?,
            None => vfs.write_bytes(&target_rel, &bytes)?,
        }
        Ok(new_record(
            format!("viking://{target_rel}"),
            src.to_string_lossy().into_owned(),
            "file",
            description,
            now,
        ))
    } else if src.is_dir() {
        let dir_name = src.file_name().and_then(|n| n.to_str()).unwrap_or("dir");
        let target_rel = match to {
            Some(t) if !t.trim().is_empty() => VirtualFs::normalize_uri(t)?,
            _ => format!("resources/{dir_name}"),
        };
        let target_rel = ensure_resources_prefix(target_rel);
        copy_dir_into(vfs, &src, &target_rel, excludes)?;
        Ok(new_record(
            format!("viking://{target_rel}"),
            src.to_string_lossy().into_owned(),
            "dir",
            description,
            now,
        ))
    } else {
        Err(ResourceError::InvalidTarget(format!(
            "unsupported path: {}",
            path.display()
        )))
    }
}

pub fn ingest_git(
    vfs: &VirtualFs,
    url: &str,
    to: Option<&str>,
    description: &str,
) -> Result<ResourceRecord, ResourceError> {
    ingest_git_with_excludes(vfs, url, to, description, &[])
}

pub fn ingest_git_with_excludes(
    vfs: &VirtualFs,
    url: &str,
    to: Option<&str>,
    description: &str,
    excludes: &[String],
) -> Result<ResourceRecord, ResourceError> {
    let tmp = std::env::temp_dir().join(format!("openkb-git-{}", ulid::Ulid::new()));
    let output = std::process::Command::new("git")
        .args(["clone", "--depth", "1", url])
        .arg(&tmp)
        .output()
        .map_err(|e| ResourceError::Git(format!("failed to run git: {e}")))?;
    if !output.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(ResourceError::Git(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    let target_rel = match to {
        Some(t) if !t.trim().is_empty() => VirtualFs::normalize_uri(t)?,
        _ => format!("resources/{}", derive_repo_name(url)),
    };
    let target_rel = ensure_resources_prefix(target_rel);
    let copy_result = copy_dir_into(vfs, &tmp, &target_rel, excludes);
    let _ = std::fs::remove_dir_all(&tmp);
    copy_result?;
    Ok(new_record(
        format!("viking://{target_rel}"),
        url.to_string(),
        "git",
        description,
        chrono::Utc::now().timestamp(),
    ))
}

fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn sanitize_component(value: &str) -> String {
    let cleaned: String = value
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
        "site".to_string()
    } else {
        cleaned
    }
}

fn sanitize_path(path: &str) -> String {
    path.split('/')
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .map(|s| sanitize_component(s))
        .collect::<Vec<_>>()
        .join("/")
}

fn resolve_link(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty()
        || href.starts_with('#')
        || href.starts_with("mailto:")
        || href.starts_with("javascript:")
        || href.starts_with("tel:")
    {
        return None;
    }
    let href = href.split('#').next().unwrap_or(href);
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    let (scheme, rest) = base.split_once("://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if href.starts_with("//") {
        return Some(format!("{scheme}:{href}"));
    }
    if href.starts_with('/') {
        return Some(format!("{scheme}://{host}{href}"));
    }
    let base_path = format!("/{path}");
    let dir = match base_path.rfind('/') {
        Some(idx) => &base_path[..=idx],
        None => "/",
    };
    Some(format!("{scheme}://{host}{dir}{href}"))
}

fn extract_links(base: &str, html: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#).unwrap();
    re.captures_iter(html)
        .filter_map(|cap| cap.get(1))
        .filter_map(|m| resolve_link(base, m.as_str()))
        .collect()
}

fn crawl_options_from(opts: &IngestOptions) -> crawl::CrawlOptions {
    crawl::CrawlOptions {
        depth: opts.depth.unwrap_or(1),
        max_pages: opts.max_pages.unwrap_or(25),
        delay_ms: opts.delay_ms.unwrap_or(1000),
        sitemap: opts.sitemap.unwrap_or(true),
        same_prefix: opts.same_prefix.clone(),
    }
}

fn default_page_name_md(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let path = rest.split_once('/').map(|(_, p)| p).unwrap_or("");
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    if path.is_empty() {
        return "index.md".to_string();
    }
    let safe = sanitize_path(path);
    if safe.ends_with(".md") {
        safe
    } else {
        format!("{safe}.md")
    }
}

pub async fn ingest_url(
    vfs: &VirtualFs,
    url: &str,
    site: bool,
    to: Option<&str>,
    description: &str,
) -> Result<ResourceRecord, ResourceError> {
    ingest_url_with_opts(
        vfs,
        url,
        site,
        to,
        description,
        &IngestOptions::default(),
        None,
    )
    .await
}

pub async fn ingest_url_with_opts(
    vfs: &VirtualFs,
    url: &str,
    site: bool,
    to: Option<&str>,
    description: &str,
    opts: &IngestOptions,
    previous: Option<&ResourceRecord>,
) -> Result<ResourceRecord, ResourceError> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ResourceError::UnsupportedSource(url.to_string()));
    }
    if site {
        let crawl_opts = crawl_options_from(opts);
        let result = crawl::crawl_site(vfs, url, to, description, &crawl_opts).await?;
        return Ok(result.record);
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(crawl::USER_AGENT)
        .build()?;
    let mut req = client.get(url);
    if let Some(prev) = previous {
        if let Some(etag) = &prev.etag {
            req = req.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        if let Some(lm) = &prev.last_modified {
            req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
        }
    }
    let resp = req.send().await?;
    let status = resp.status();
    if status.as_u16() == 304 {
        if let Some(prev) = previous {
            return Ok(prev.clone());
        }
    }
    if status.as_u16() == 404 || status.as_u16() == 410 {
        if let Some(prev) = previous {
            let _ = vfs.remove(&prev.uri);
        }
        return Err(ResourceError::InvalidTarget(format!(
            "HTTP {} for {}",
            status.as_u16(),
            db::redact_url(url)
        )));
    }
    if !status.is_success() {
        return Err(ResourceError::InvalidTarget(format!(
            "HTTP {} for {}",
            status.as_u16(),
            db::redact_url(url)
        )));
    }
    let etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let last_modified = resp
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let body = resp.text().await?;
    if crawl::is_sitemap(&body) || crawl::is_feed(&body) {
        return ingest_feed(vfs, url, &body, to, description, opts).await;
    }
    let host = host_of(url).ok_or_else(|| ResourceError::UnsupportedSource(url.to_string()))?;
    let host_slug = sanitize_component(&host);
    let mut canonical = None;
    let converted = if content_type.contains("json") {
        convert::json_to_text(&body).unwrap_or_else(|_| body.clone())
    } else if content_type.contains("csv") {
        convert::csv_to_markdown(&body)
    } else {
        let doc = convert::extract_html(&body, url);
        canonical = doc.canonical.clone();
        crawl::format_crawled_page(&doc, url, canonical.as_deref().unwrap_or(url), description)
    };
    let target_rel = match to.filter(|t| !t.trim().is_empty()) {
        Some(t) => {
            let base = VirtualFs::normalize_uri(t)?;
            if t.ends_with('/') || base.is_empty() {
                format!("{base}/{}", default_page_name_md(url))
            } else {
                base
            }
        }
        _ => format!("resources/{host_slug}/{}", default_page_name_md(url)),
    };
    let target_rel = ensure_resources_prefix(target_rel);
    vfs.write(&target_rel, &converted)?;
    let mut record = new_record(
        format!("viking://{target_rel}"),
        db::redact_url(url),
        "url",
        description,
        chrono::Utc::now().timestamp(),
    );
    record.canonical = canonical;
    record.etag = etag;
    record.last_modified = last_modified;
    record.content_hash = Some(crawl::content_hash(&converted));
    Ok(record)
}

async fn ingest_feed(
    vfs: &VirtualFs,
    url: &str,
    body: &str,
    to: Option<&str>,
    description: &str,
    opts: &IngestOptions,
) -> Result<ResourceRecord, ResourceError> {
    let is_sitemap = crawl::is_sitemap(body);
    let urls = if is_sitemap {
        crawl::parse_sitemap_urls(body)
    } else {
        crawl::parse_feed_urls(body, url)
    };
    let host = host_of(url).ok_or_else(|| ResourceError::UnsupportedSource(url.to_string()))?;
    let host_slug = sanitize_component(&host);
    let dir_rel = match to.filter(|t| !t.trim().is_empty()) {
        Some(t) => ensure_resources_prefix(VirtualFs::normalize_uri(t)?),
        None => format!("resources/{host_slug}"),
    };
    let _ = vfs.remove(&dir_rel);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(crawl::USER_AGENT)
        .build()?;
    let max_pages = opts.max_pages.unwrap_or(25);
    let delay = opts.delay_ms.unwrap_or(200);
    for (i, page_url) in urls.iter().take(max_pages).enumerate() {
        if i > 0 && delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        let Ok(resp) = client.get(page_url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(html) = resp.text().await else {
            continue;
        };
        let doc = convert::extract_html(&html, page_url);
        let canonical = doc.canonical.clone().unwrap_or_else(|| page_url.clone());
        let rel = crawl::page_rel_md(&dir_rel, &canonical, false);
        let stored = crawl::format_crawled_page(&doc, page_url, &canonical, description);
        vfs.write(&rel, &stored)?;
    }
    let kind = if is_sitemap { "sitemap" } else { "feed" };
    Ok(new_record(
        format!("viking://{dir_rel}"),
        db::redact_url(url),
        kind,
        description,
        chrono::Utc::now().timestamp(),
    ))
}

pub async fn refresh_due(
    vfs: &VirtualFs,
    store: &ResourceStore,
    now: i64,
) -> Result<Vec<ResourceRecord>, ResourceError> {
    crate::connectors::refresh_due(vfs, store, now).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn vfs() -> (TempDir, VirtualFs) {
        let dir = TempDir::new().unwrap();
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        (dir, vfs)
    }

    async fn serve(routes: Vec<(&'static str, &'static str)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => break,
                };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let body = routes
                        .iter()
                        .find(|(p, _)| *p == path)
                        .map(|(_, b)| *b)
                        .unwrap_or("<html>not found</html>");
                    let status = if routes.iter().any(|(p, _)| *p == path) {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        format!("http://{}", addr)
    }

    #[test]
    fn local_file_ingest_copies_and_records_uri() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("notes.md");
        fs::write(&src, "resource content").unwrap();
        let (_d, vfs) = vfs();

        let rec = ingest_local(&vfs, &src, None, "my notes").unwrap();
        assert_eq!(rec.uri, "viking://resources/notes.md");
        assert_eq!(rec.kind, "file");
        assert_eq!(rec.description, "my notes");
        assert_eq!(vfs.read(&rec.uri).unwrap(), "resource content");
    }

    #[test]
    fn local_dir_ingest_copies_tree() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("docs");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.md"), "a").unwrap();
        fs::write(src.join("sub/b.md"), "b").unwrap();
        let (_d, vfs) = vfs();

        let rec = ingest_local(&vfs, &src, None, "").unwrap();
        assert_eq!(rec.uri, "viking://resources/docs");
        assert_eq!(rec.kind, "dir");
        assert_eq!(vfs.read("viking://resources/docs/a.md").unwrap(), "a");
        assert_eq!(vfs.read("viking://resources/docs/sub/b.md").unwrap(), "b");
    }

    #[tokio::test]
    async fn url_ingest_fetches_and_stores() {
        let base = serve(vec![("/page", "<html><body>hello remote</body></html>")]).await;
        let (_d, vfs) = vfs();

        let rec = ingest_url(&vfs, &format!("{base}/page"), false, None, "test")
            .await
            .unwrap();
        assert_eq!(rec.kind, "url");
        assert!(rec.uri.starts_with("viking://resources/"));
        assert!(vfs.read(&rec.uri).unwrap().contains("hello remote"));
    }

    #[tokio::test]
    async fn site_ingest_follows_same_host_links_only() {
        let base = serve(vec![
            ("/", "<html><a href=\"/about\">About</a><a href=\"https://other.invalid/x\">Ext</a></html>"),
            ("/about", "<html>about page</html>"),
        ])
        .await;
        let (_d, vfs) = vfs();

        let rec = ingest_url(&vfs, &base, true, None, "").await.unwrap();
        assert_eq!(rec.kind, "site");
        let files = vfs.glob("resources/**").unwrap();
        assert_eq!(files.len(), 2, "files: {files:?}");
        assert!(files.iter().any(|f| f.ends_with("about.md")));
        let all: String = files
            .iter()
            .map(|f| vfs.read(f).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("about page"));
    }

    #[test]
    fn git_ingest_clones_local_repo() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("README.md"), "# repo readme").unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "git failed: {:?}", out);
        };
        run(&["init", "-q"]);
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);

        let (_d, vfs) = vfs();
        let url = repo.to_string_lossy().to_string();
        let rec = ingest_git(&vfs, &url, None, "").unwrap();
        assert_eq!(rec.kind, "git");
        assert_eq!(
            vfs.read("viking://resources/repo/README.md").unwrap(),
            "# repo readme"
        );
        assert!(!vfs.glob("resources/repo/.git/**").unwrap().len() > 0);
    }

    #[test]
    fn resource_store_upsert_list_and_cancel_watch() {
        let (dir, vfs) = vfs();
        let store = ResourceStore::new(vfs.root());
        let rec = ResourceRecord {
            uri: "viking://resources/a.md".into(),
            source: dir.path().to_string_lossy().into_owned(),
            kind: "file".into(),
            description: String::new(),
            tags: vec![],
            watch_interval: 30.0,
            last_refreshed: 0,
            canonical: None,
            etag: None,
            last_modified: None,
            content_hash: None,
            options: None,
            connector: None,
            state: None,
        };
        store.upsert(rec.clone()).unwrap();
        store.upsert(rec.clone()).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.list_watches().unwrap().len(), 1);
        assert!(store.cancel_watch(&rec.uri).unwrap());
        assert!(store.list_watches().unwrap().is_empty());
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(!store.cancel_watch(&rec.uri).unwrap());
    }

    #[tokio::test]
    async fn refresh_due_reingests_only_due_watches() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("watch.md");
        fs::write(&src, "v1").unwrap();
        let (_d, vfs) = vfs();
        let store = ResourceStore::new(vfs.root());

        let mut rec = ingest_local(&vfs, &src, None, "").unwrap();
        rec.watch_interval = 10.0;
        rec.last_refreshed = 1_000;
        store.upsert(rec).unwrap();

        fs::write(&src, "v2").unwrap();
        let refreshed = refresh_due(&vfs, &store, 1_700).await.unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(vfs.read("viking://resources/watch.md").unwrap(), "v2");

        let again = refresh_due(&vfs, &store, 1_700).await.unwrap();
        assert!(again.is_empty());
        assert_eq!(store.list().unwrap()[0].last_refreshed, 1_700);
    }

    #[tokio::test]
    async fn ingest_dispatches_by_source_and_rejects_unknown_scheme() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("x.md");
        fs::write(&src, "x").unwrap();
        let (_d, vfs) = vfs();

        let rec = ingest(
            &vfs,
            src.to_str().unwrap(),
            &IngestOptions {
                watch_interval: 5.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(rec.kind, "file");
        assert_eq!(rec.watch_interval, 5.0);

        let err = ingest(&vfs, "ftp://example.com/x", &IngestOptions::default())
            .await
            .unwrap_err();
        assert!(matches!(err, ResourceError::UnsupportedSource(_)));
    }

    #[test]
    fn local_ingest_converts_html_and_json() {
        let dir = TempDir::new().unwrap();
        let html = dir.path().join("page.html");
        fs::write(
            &html,
            "<html><body><script>evil()</script><p>visible text</p></body></html>",
        )
        .unwrap();
        let json = dir.path().join("data.json");
        fs::write(&json, r#"[{"name":"alice","role":"dev"}]"#).unwrap();
        let (_d, vfs) = vfs();
        ingest_local(&vfs, &html, None, "").unwrap();
        ingest_local(&vfs, &json, None, "").unwrap();
        let h = vfs.read("viking://resources/page.html").unwrap();
        assert!(h.contains("visible text") && !h.contains("evil()"));
        let j = vfs.read("viking://resources/data.json").unwrap();
        assert!(j.contains("alice") && j.contains("|"), "got: {j}");
    }

    #[tokio::test]
    async fn feed_url_ingest_fetches_items_as_markdown() {
        let base = serve(vec![
            (
                "/feed.xml",
                "<rss><channel><item><link>/p1</link></item></channel></rss>",
            ),
            (
                "/p1",
                "<html><body><h1>Post One</h1><p>feed body</p></body></html>",
            ),
        ])
        .await;
        let (_d, vfs) = vfs();
        let rec = ingest_url(&vfs, &format!("{base}/feed.xml"), false, None, "my feed")
            .await
            .unwrap();
        assert_eq!(rec.kind, "feed");
        let files = vfs.glob("resources/**").unwrap();
        assert!(
            files.iter().any(|f| f.ends_with("p1.md")),
            "files: {files:?}"
        );
        let all: String = files
            .iter()
            .map(|f| vfs.read(f).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("feed body") && all.contains("Post One"));
    }

    #[tokio::test]
    async fn ingest_dispatches_sqlite_url() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("t.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER, name TEXT); INSERT INTO items VALUES (1, 'widget');",
        )
        .unwrap();
        drop(conn);
        let (_d, vfs) = vfs();
        let opts = IngestOptions {
            table: Some("items".into()),
            description: "widgets".into(),
            tags: vec!["db".into()],
            ..Default::default()
        };
        let rec = ingest(&vfs, &format!("sqlite://{}", db.display()), &opts)
            .await
            .unwrap();
        assert_eq!(rec.kind, "db");
        assert_eq!(rec.tags, vec!["db"]);
        let files = vfs.glob("resources/**").unwrap();
        assert!(
            files.iter().any(|f| f.ends_with("items.md")),
            "files: {files:?}"
        );
    }

    #[tokio::test]
    async fn refresh_due_recrawls_site_using_stored_options() {
        let base = serve(vec![("/", "<html><body>site refresh body</body></html>")]).await;
        let (_d, vfs) = vfs();
        let store = ResourceStore::new(vfs.root());
        let mut rec = new_record(
            "viking://resources/site".into(),
            base.clone(),
            "site",
            "",
            0,
        );
        rec.watch_interval = 5.0;
        rec.last_refreshed = 1_000;
        rec.options = Some(
            IngestOptions {
                delay_ms: Some(0),
                sitemap: Some(false),
                ..Default::default()
            }
            .to_stored_json(),
        );
        store.upsert(rec).unwrap();
        let refreshed = refresh_due(&vfs, &store, 2_000).await.unwrap();
        assert_eq!(refreshed.len(), 1);
        let all: String = vfs
            .glob("resources/**")
            .unwrap()
            .iter()
            .map(|f| vfs.read(f).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("site refresh body"), "got: {all}");
    }

    #[test]
    fn dir_ingest_respects_repeatable_exclude_names() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("notes");
        fs::create_dir_all(src.join("trash/deep")).unwrap();
        fs::create_dir_all(src.join("sub/trash")).unwrap();
        fs::write(src.join("keep.md"), "keep").unwrap();
        fs::write(src.join(".DS_Store"), "junk").unwrap();
        fs::write(src.join("trash/del.md"), "deleted").unwrap();
        fs::write(src.join("trash/deep/del2.md"), "deleted").unwrap();
        fs::write(src.join("sub/keep2.md"), "keep2").unwrap();
        fs::write(src.join("sub/.DS_Store"), "junk").unwrap();
        fs::write(src.join("sub/trash/old.md"), "old").unwrap();
        let (_d, vfs) = vfs();
        let excludes = vec!["trash".to_string(), ".DS_Store".to_string()];
        let rec =
            ingest_local_with_excludes(&vfs, &src, Some("resources/upnote"), "notes", &excludes)
                .unwrap();
        assert_eq!(rec.uri, "viking://resources/upnote");
        let files = vfs.glob("resources/**").unwrap();
        let mut names: Vec<String> = files
            .iter()
            .map(|f| f.rsplit('/').next().unwrap_or(f).to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["keep.md", "keep2.md"]);
        let all: String = files
            .iter()
            .map(|f| vfs.read(f).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!all.contains("deleted") && !all.contains("junk") && !all.contains("old"));
    }
}
