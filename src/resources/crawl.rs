//! Website crawling with robots.txt, rate limiting, conditional fetch, and text extraction.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::vfs::VirtualFs;

use super::convert::{extract_html, resolve_url, HtmlDoc};
use super::{ResourceError, ResourceRecord};

pub const USER_AGENT: &str = "openkb/0.1 (+https://github.com/openkb)";
const DEFAULT_DEPTH: u32 = 1;
const DEFAULT_MAX_PAGES: usize = 25;
const DEFAULT_DELAY_MS: u64 = 1000;

static LOC_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<loc>\s*([^<]+?)\s*</loc>").expect("loc"));
static ATOM_LINK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?is)<link[^>]+href\s*=\s*["']([^"']+)["']"#).expect("atom link"));
static RSS_LINK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<link>\s*(?:<!\[CDATA\[)?\s*([^<\]]+)").expect("rss link"));

#[derive(Debug, Clone)]
pub struct CrawlOptions {
    pub depth: u32,
    pub max_pages: usize,
    pub delay_ms: u64,
    pub sitemap: bool,
    pub same_prefix: Option<String>,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        Self {
            depth: DEFAULT_DEPTH,
            max_pages: DEFAULT_MAX_PAGES,
            delay_ms: DEFAULT_DELAY_MS,
            sitemap: true,
            same_prefix: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageMeta {
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub local_path: String,
    #[serde(default)]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub canonical: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrawlState {
    #[serde(default)]
    pub pages: HashMap<String, PageMeta>,
}

#[allow(dead_code)] // counters are asserted by connector tests only
pub struct CrawlSiteResult {
    pub record: ResourceRecord,
    pub written: usize,
    pub skipped_unchanged: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, Default)]
pub struct RobotsRules {
    rules: Vec<(bool, String)>,
}

impl RobotsRules {
    pub fn is_allowed(&self, path: &str) -> bool {
        let mut best: Option<(usize, bool)> = None;
        for (allow, pattern) in &self.rules {
            let pat = pattern.trim_end_matches('*');
            if pat.is_empty() {
                continue;
            }
            if path.starts_with(pat) {
                let len = pat.len();
                if best.map(|(l, _)| len > l).unwrap_or(true) {
                    best = Some((len, *allow));
                }
            }
        }
        best.map(|(_, allow)| allow).unwrap_or(true)
    }
}

pub fn parse_robots(txt: &str, user_agent: &str) -> RobotsRules {
    let ua_token = user_agent
        .split('/')
        .next()
        .unwrap_or(user_agent)
        .to_lowercase();
    let mut groups: Vec<(Vec<String>, Vec<(bool, String)>)> = Vec::new();
    let mut agents: Vec<String> = Vec::new();
    let mut rules: Vec<(bool, String)> = Vec::new();
    for raw in txt.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            if !agents.is_empty() && !rules.is_empty() {
                groups.push((std::mem::take(&mut agents), std::mem::take(&mut rules)));
            }
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim().to_lowercase();
        let val = v.trim();
        match key.as_str() {
            "user-agent" => {
                if !rules.is_empty() {
                    groups.push((std::mem::take(&mut agents), std::mem::take(&mut rules)));
                }
                agents.push(val.to_lowercase());
            }
            "allow" if !val.is_empty() => rules.push((true, val.to_string())),
            "disallow" if !val.is_empty() => rules.push((false, val.to_string())),
            _ => {}
        }
    }
    if !agents.is_empty() || !rules.is_empty() {
        groups.push((agents, rules));
    }
    let mut specific = Vec::new();
    let mut wildcard = Vec::new();
    for (group_agents, group_rules) in groups {
        let exact = group_agents.iter().any(|a| {
            !a.is_empty() && a != "*" && (ua_token == *a || ua_token.contains(a.as_str()))
        });
        let star = group_agents.iter().any(|a| a == "*" || a.is_empty());
        if exact {
            specific.extend(group_rules);
        } else if star {
            wildcard.extend(group_rules);
        }
    }
    RobotsRules {
        rules: if specific.is_empty() {
            wildcard
        } else {
            specific
        },
    }
}

pub fn parse_sitemap_urls(xml: &str) -> Vec<String> {
    LOC_RE
        .captures_iter(xml)
        .map(|c| c[1].trim().to_string())
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .collect()
}

pub fn parse_feed_urls(xml: &str, base_url: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for c in ATOM_LINK_RE.captures_iter(xml) {
        let resolved = resolve_url(base_url, &c[1]);
        if !resolved.is_empty() && !urls.contains(&resolved) {
            urls.push(resolved);
        }
    }
    for c in RSS_LINK_RE.captures_iter(xml) {
        let resolved = resolve_url(base_url, c[1].trim());
        if !resolved.is_empty() && !urls.contains(&resolved) {
            urls.push(resolved);
        }
    }
    urls
}

pub fn is_sitemap(xml: &str) -> bool {
    let lower = xml.to_lowercase();
    lower.contains("<urlset") || lower.contains("<sitemapindex")
}

pub fn is_feed(xml: &str) -> bool {
    let lower = xml.to_lowercase();
    lower.contains("<rss") || lower.contains("<feed")
}

pub fn crawl_state_path(vfs_root: &Path, root_url: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(root_url.as_bytes());
    let short = format!("{:x}", hash);
    vfs_root
        .join(".meta")
        .join(format!("crawl-{}.json", &short[..12]))
}

fn load_state(path: &Path) -> CrawlState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(path: &Path, state: &CrawlState) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(data) = serde_json::to_string_pretty(state) {
        let _ = std::fs::write(path, data);
    }
}

pub fn content_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(text.as_bytes());
    format!("{:x}", hash)[..16].to_string()
}

fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() {
        None
    } else {
        Some(format!("{scheme}://{host}"))
    }
}

fn host_of_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    rest.split(['/', '?', '#']).next().map(String::from)
}

fn path_of_url(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    match rest.find('/') {
        Some(idx) => rest[idx..]
            .split(['?', '#'])
            .next()
            .unwrap_or("/")
            .to_string(),
        None => "/".to_string(),
    }
}

fn strip_fragment(url: &str) -> String {
    url.split('#').next().unwrap_or(url).to_string()
}

pub fn normalize_url(url: &str) -> String {
    let no_frag = strip_fragment(url.trim());
    match no_frag.split_once('?') {
        Some((base, query)) if !query.is_empty() => format!("{base}?{query}"),
        _ => no_frag,
    }
}

fn sanitize_url_path(path: &str) -> String {
    let cleaned: String = path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    cleaned.trim_matches('_').to_string()
}

pub fn page_rel_md(dir_rel: &str, url: &str, is_root: bool) -> String {
    if is_root {
        return format!("{dir_rel}/index.md");
    }
    let path = path_of_url(url);
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return format!("{dir_rel}/index.md");
    }
    let mut parts: Vec<String> = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        parts.push(sanitize_url_path(seg));
    }
    let mut safe = parts.join("/");
    if safe.is_empty() {
        safe = "index".to_string();
    }
    if !safe.ends_with(".md") {
        safe.push_str(".md");
    }
    format!("{dir_rel}/{safe}")
}

pub fn format_crawled_page(doc: &HtmlDoc, url: &str, canonical: &str, description: &str) -> String {
    let title = if doc.title.is_empty() {
        url
    } else {
        &doc.title
    };
    let mut out = format!("# {title}\n\nURL: {canonical}\n");
    if !doc.description.is_empty() {
        out.push_str(&format!("Description: {}\n", doc.description));
    } else if !description.is_empty() && description != url {
        out.push_str(&format!("Description: {description}\n"));
    }
    out.push('\n');
    out.push_str(&doc.markdown);
    out
}

struct RobotsCache {
    by_origin: HashMap<String, RobotsRules>,
}

impl RobotsCache {
    fn new() -> Self {
        Self {
            by_origin: HashMap::new(),
        }
    }

    async fn rules_for(&mut self, origin: &str, client: &reqwest::Client) -> &RobotsRules {
        if !self.by_origin.contains_key(origin) {
            let url = format!("{origin}/robots.txt");
            let rules = match client.get(&url).send().await {
                Ok(r) if r.status().is_success() => match r.text().await {
                    Ok(txt) => parse_robots(&txt, USER_AGENT),
                    Err(_) => RobotsRules::default(),
                },
                _ => RobotsRules::default(),
            };
            self.by_origin.insert(origin.to_string(), rules);
        }
        self.by_origin.get(origin).expect("inserted")
    }
}

fn within_prefix(url: &str, prefix: Option<&str>) -> bool {
    match prefix {
        None => true,
        Some(p) => {
            let p = if p.starts_with('/') {
                p.to_string()
            } else {
                format!("/{p}")
            };
            let path = path_of_url(url);
            path == p || path.starts_with(&format!("{p}/"))
        }
    }
}

pub async fn crawl_site(
    vfs: &VirtualFs,
    root_url: &str,
    to: Option<&str>,
    description: &str,
    opts: &CrawlOptions,
) -> Result<CrawlSiteResult, ResourceError> {
    let root_url = normalize_url(root_url);
    let origin =
        origin_of(&root_url).ok_or_else(|| ResourceError::UnsupportedSource(root_url.clone()))?;
    let host = host_of_url(&root_url).unwrap_or_default();
    let host_slug = super::sanitize_component(&host);
    let dir_rel = match to.filter(|t| !t.trim().is_empty()) {
        Some(t) => {
            let base = VirtualFs::normalize_uri(t)?;
            super::ensure_resources_prefix(base)
        }
        None => format!("resources/{host_slug}"),
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(USER_AGENT)
        .build()?;
    let state_path = crawl_state_path(vfs.root(), &root_url);
    let old_state = load_state(&state_path);
    let mut new_state = old_state.clone();
    let mut robots = RobotsCache::new();
    let rules = robots.rules_for(&origin, &client).await.clone();

    let mut queue: VecDeque<(String, u32)> = VecDeque::new();
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(root_url.clone());
    queue.push_back((root_url.clone(), 0));

    if opts.sitemap && opts.depth >= 1 {
        let sitemap_url = format!("{origin}/sitemap.xml");
        if let Ok(resp) = client.get(&sitemap_url).send().await {
            if resp.status().is_success() {
                if let Ok(xml) = resp.text().await {
                    for loc in parse_sitemap_urls(&xml) {
                        let loc = normalize_url(&loc);
                        if host_of_url(&loc).as_deref() == Some(host.as_str())
                            && within_prefix(&loc, opts.same_prefix.as_deref())
                            && rules.is_allowed(&path_of_url(&loc))
                            && visited.insert(loc.clone())
                        {
                            queue.push_back((loc, 1));
                        }
                    }
                }
            }
        }
    }

    let mut written = 0usize;
    let mut skipped = 0usize;
    let mut removed = 0usize;
    let mut requests = 0usize;

    while let Some((url, depth)) = queue.pop_front() {
        if written + skipped >= opts.max_pages {
            break;
        }
        if !rules.is_allowed(&path_of_url(&url)) {
            continue;
        }
        if requests > 0 && opts.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(opts.delay_ms)).await;
        }
        requests += 1;
        let prev = old_state.pages.get(&url).cloned();
        let mut req = client.get(&url);
        if let Some(p) = &prev {
            if let Some(etag) = &p.etag {
                req = req.header(reqwest::header::IF_NONE_MATCH, etag);
            }
            if let Some(lm) = &p.last_modified {
                req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
            }
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(_) => continue,
        };
        let status = resp.status();
        if status.as_u16() == 304 {
            if prev.is_some() {
                skipped += 1;
            }
            continue;
        }
        if status.as_u16() == 404 || status.as_u16() == 410 {
            if let Some(p) = old_state.pages.get(&url) {
                let _ = vfs.remove(&p.local_path);
                new_state.pages.remove(&url);
                removed += 1;
            }
            continue;
        }
        if !status.is_success() {
            continue;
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
        let body = resp.text().await.unwrap_or_default();
        let doc = extract_html(&body, &url);
        let canonical = doc.canonical.clone().unwrap_or_else(|| url.clone());
        let rel = page_rel_md(&dir_rel, &canonical, url == root_url);
        let stored = format_crawled_page(&doc, &url, &canonical, description);
        vfs.write(&rel, &stored)?;
        new_state.pages.insert(
            url.clone(),
            PageMeta {
                etag,
                last_modified,
                local_path: rel,
                content_hash: Some(content_hash(&stored)),
                canonical: Some(canonical),
            },
        );
        written += 1;

        if depth < opts.depth {
            for link in super::extract_links(&url, &body) {
                let link = normalize_url(&link);
                if host_of_url(&link).as_deref() != Some(host.as_str()) {
                    continue;
                }
                if !within_prefix(&link, opts.same_prefix.as_deref()) {
                    continue;
                }
                if !rules.is_allowed(&path_of_url(&link)) {
                    continue;
                }
                if visited.insert(link.clone()) {
                    queue.push_back((link, depth + 1));
                }
            }
        }
    }

    save_state(&state_path, &new_state);

    Ok(CrawlSiteResult {
        record: ResourceRecord {
            uri: format!("viking://{dir_rel}"),
            source: root_url,
            kind: "site".into(),
            description: description.to_string(),
            tags: Vec::new(),
            watch_interval: 0.0,
            last_refreshed: chrono::Utc::now().timestamp(),
            canonical: Some(origin),
            etag: None,
            last_modified: None,
            content_hash: None,
            options: None,
            connector: None,
            state: None,
        },
        written,
        skipped_unchanged: skipped,
        removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robots_respects_disallow_and_longest_allow() {
        let txt = "User-agent: *\nDisallow: /private\nAllow: /private/public\n\nUser-agent: other\nDisallow: /\n";
        let rules = parse_robots(txt, USER_AGENT);
        assert!(!rules.is_allowed("/private/x"));
        assert!(rules.is_allowed("/private/public/page"));
        assert!(rules.is_allowed("/docs"));
    }

    #[test]
    fn robots_specific_user_agent() {
        let txt = "User-agent: openkb\nDisallow: /secret\n\nUser-agent: *\nDisallow: /other\n";
        let rules = parse_robots(txt, USER_AGENT);
        assert!(!rules.is_allowed("/secret/a"));
        assert!(rules.is_allowed("/other"));
    }

    #[test]
    fn parses_sitemap_and_feed_urls() {
        let sitemap = "<urlset><url><loc>https://ex.com/a</loc></url><url><loc>https://ex.com/b</loc></url></urlset>";
        assert_eq!(
            parse_sitemap_urls(sitemap),
            vec!["https://ex.com/a", "https://ex.com/b"]
        );
        let rss = "<rss><channel><item><link>https://ex.com/post1</link></item><item><link>https://ex.com/post2</link></item></channel></rss>";
        assert_eq!(
            parse_feed_urls(rss, "https://ex.com/feed"),
            vec!["https://ex.com/post1", "https://ex.com/post2"]
        );
        let atom = r#"<feed><entry><link href="/p1"/></entry><entry><link href="https://ex.com/p2"/></entry></feed>"#;
        assert_eq!(
            parse_feed_urls(atom, "https://ex.com/atom.xml"),
            vec!["https://ex.com/p1", "https://ex.com/p2"]
        );
    }

    #[test]
    fn page_rel_md_sanitizes_paths() {
        assert_eq!(
            page_rel_md("resources/x", "https://h/", true),
            "resources/x/index.md"
        );
        assert_eq!(
            page_rel_md("resources/x", "https://h/docs/a b", false),
            "resources/x/docs/a_b.md"
        );
    }

    #[test]
    fn normalize_url_strips_fragment() {
        assert_eq!(
            normalize_url("https://ex.com/a?x=1#frag"),
            "https://ex.com/a?x=1"
        );
    }

    #[cfg(test)]
    mod http_tests {
        use super::*;
        use std::sync::{Arc, Mutex};
        use tempfile::TempDir;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        type Route = (u16, Vec<(String, String)>, String);
        type Routes = Arc<Mutex<std::collections::HashMap<String, Route>>>;
        type Log = Arc<Mutex<Vec<String>>>;

        async fn start(routes: Routes, log: Log) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                loop {
                    let (mut stream, _) = match listener.accept().await {
                        Ok(x) => x,
                        Err(_) => break,
                    };
                    let routes = routes.clone();
                    let log = log.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]).to_string();
                        let first = req.lines().next().unwrap_or("");
                        let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                        log.lock().unwrap().push(req.to_lowercase());
                        let route = routes.lock().unwrap().get(&path).cloned();
                        let (status, headers, body) = match route {
                            Some((st, hdrs, b)) => {
                                let etag_match = hdrs.iter().any(|(k, v)| {
                                    k.eq_ignore_ascii_case("etag")
                                        && req.to_lowercase().contains(&format!(
                                            "if-none-match: {}",
                                            v.to_lowercase()
                                        ))
                                });
                                if st == 200 && etag_match {
                                    (304, vec![], "".to_string())
                                } else {
                                    (st, hdrs, b)
                                }
                            }
                            None => (404, vec![], "not found".to_string()),
                        };
                        let reason = match status {
                            200 => "OK",
                            304 => "Not Modified",
                            404 => "Not Found",
                            _ => "Status",
                        };
                        let mut resp = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in headers {
                            resp.push_str(&format!("{k}: {v}\r\n"));
                        }
                        resp.push_str("\r\n");
                        resp.push_str(&body);
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            });
            format!("http://{addr}")
        }

        fn routes(items: Vec<(&str, u16, Vec<(&str, &str)>, &str)>) -> Routes {
            let mut map = std::collections::HashMap::new();
            for (path, status, hdrs, body) in items {
                map.insert(
                    path.to_string(),
                    (
                        status,
                        hdrs.into_iter()
                            .map(|(k, v)| (k.to_string(), v.to_string()))
                            .collect(),
                        body.to_string(),
                    ),
                );
            }
            Arc::new(Mutex::new(map))
        }

        #[tokio::test]
        async fn crawl_respects_depth_prefix_robots_and_extracts_text() {
            let rs = routes(vec![
                ("/robots.txt", 200, vec![], "User-agent: *\nDisallow: /private\n"),
                ("/", 200, vec![], "<html><head><title>Home</title></head><body><script>evil()</script><a href=\"/a\">A</a><a href=\"/private/x\">P</a><a href=\"https://other.invalid/z\">X</a><p>root body</p></body></html>"),
                ("/a", 200, vec![], "<html><body><a href=\"/a/b\">B</a><a href=\"/c\">C</a> page a</body></html>"),
                ("/a/b", 200, vec![], "<html><body>page ab</body></html>"),
                ("/c", 200, vec![], "<html><body>page c</body></html>"),
                ("/private/x", 200, vec![], "<html><body>secret</body></html>"),
            ]);
            let log: Log = Arc::new(Mutex::new(Vec::new()));
            let base = start(rs, log.clone()).await;
            let dir = TempDir::new().unwrap();
            let vfs = VirtualFs::new(dir.path().join("vfs"));
            let opts = CrawlOptions {
                depth: 1,
                max_pages: 10,
                delay_ms: 0,
                sitemap: true,
                same_prefix: None,
            };
            let res = crawl_site(&vfs, &base, None, "", &opts).await.unwrap();
            assert_eq!(res.written, 2, "written pages");
            assert_eq!(res.record.kind, "site");
            let files = vfs.glob("resources/**").unwrap();
            assert!(
                files.iter().any(|f| f.ends_with("index.md")),
                "files: {files:?}"
            );
            assert!(
                files.iter().any(|f| f.ends_with("a.md")),
                "files: {files:?}"
            );
            assert!(
                !files.iter().any(|f| f.ends_with("b.md")),
                "files: {files:?}"
            );
            let index = vfs
                .read("resources/127.0.0.1_port/index.md")
                .unwrap_or_default();
            let all: String = files
                .iter()
                .map(|f| vfs.read(f).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(all.contains("root body") && all.contains("page a"));
            assert!(!all.contains("evil()"));
            assert!(!index.contains("<html"));
            let requests = log.lock().unwrap().clone();
            assert!(
                !requests.iter().any(|r| r.contains("/private/x")),
                "robots ignored"
            );
            assert!(requests.iter().all(|r| r.contains("user-agent: openkb")));
        }

        #[tokio::test]
        async fn crawl_prefix_and_depth_two() {
            let rs = routes(vec![
                ("/robots.txt", 404, vec![], ""),
                (
                    "/a",
                    200,
                    vec![],
                    "<html><body><a href=\"/a/b\">B</a> page a</body></html>",
                ),
                ("/a/b", 200, vec![], "<html><body>page ab</body></html>"),
                ("/c", 200, vec![], "<html><body>page c</body></html>"),
            ]);
            let log: Log = Arc::new(Mutex::new(Vec::new()));
            let base = start(rs, log.clone()).await;
            let dir = TempDir::new().unwrap();
            let vfs = VirtualFs::new(dir.path().join("vfs"));
            let opts = CrawlOptions {
                depth: 2,
                max_pages: 10,
                delay_ms: 0,
                sitemap: false,
                same_prefix: Some("/a".into()),
            };
            let res = crawl_site(&vfs, &format!("{base}/a"), None, "", &opts)
                .await
                .unwrap();
            assert_eq!(
                res.written,
                2,
                "files: {:?}",
                vfs.glob("resources/**").unwrap()
            );
            let requests = log.lock().unwrap().clone();
            assert!(!requests.iter().any(|r| r.contains(" /c ")));
        }

        #[tokio::test]
        async fn crawl_uses_sitemap_and_conditional_fetch_and_removes_404() {
            let rs = routes(vec![
                ("/robots.txt", 404, vec![], ""),
                ("/sitemap.xml", 200, vec![], "<urlset><url><loc>PLACEHOLDER/extra</loc></url><url><loc>PLACEHOLDER/gone</loc></url></urlset>"),
                ("/", 200, vec![("ETag", "v1")], "<html><body><a href=\"/gone\">G</a> home</body></html>"),
                ("/gone", 200, vec![("ETag", "g1")], "<html><body>gone page</body></html>"),
                ("/extra", 200, vec![("ETag", "e1")], "<html><body>extra page</body></html>"),
            ]);
            let log: Log = Arc::new(Mutex::new(Vec::new()));
            let base = start(rs.clone(), log.clone()).await;
            {
                let mut map = rs.lock().unwrap();
                let sitemap = map
                    .get("/sitemap.xml")
                    .unwrap()
                    .2
                    .replace("PLACEHOLDER", &base);
                map.get_mut("/sitemap.xml").unwrap().2 = sitemap;
            }
            let dir = TempDir::new().unwrap();
            let vfs = VirtualFs::new(dir.path().join("vfs"));
            let opts = CrawlOptions {
                depth: 1,
                max_pages: 10,
                delay_ms: 0,
                sitemap: true,
                same_prefix: None,
            };
            let res = crawl_site(&vfs, &base, None, "", &opts).await.unwrap();
            assert_eq!(
                res.written,
                3,
                "root + sitemap extra + gone, got: {:?}",
                vfs.glob("resources/**").unwrap()
            );

            {
                let mut map = rs.lock().unwrap();
                map.insert("/gone".into(), (404, vec![], "nope".into()));
            }
            let res2 = crawl_site(&vfs, &base, None, "", &opts).await.unwrap();
            assert_eq!(res2.skipped_unchanged, 2, "root + extra should be 304");
            assert_eq!(res2.removed, 1, "gone should be removed");
            assert!(!vfs
                .glob("resources/**")
                .unwrap()
                .iter()
                .any(|f| f.ends_with("gone.md")));
        }
    }
}
