//! Batch ingest config file parsing (YAML or JSON).

use std::path::Path;

use serde::Deserialize;

use super::{IngestOptions, ResourceError};

#[derive(Debug, Clone, Deserialize)]
pub struct SourcedIngest {
    #[serde(alias = "path", alias = "url")]
    pub source: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub watch_interval: f64,
    #[serde(default)]
    pub site: bool,
    #[serde(default)]
    pub depth: Option<u32>,
    #[serde(default)]
    pub max_pages: Option<usize>,
    #[serde(default)]
    pub delay_ms: Option<u64>,
    #[serde(default)]
    pub same_prefix: Option<String>,
    #[serde(default)]
    pub sitemap: Option<bool>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub table: Option<String>,
    #[serde(default)]
    pub url_env: Option<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default, alias = "type")]
    pub connector: Option<String>,
    #[serde(default)]
    pub params: std::collections::BTreeMap<String, serde_json::Value>,
}

impl SourcedIngest {
    pub fn into_parts(self) -> (String, IngestOptions) {
        let opts = IngestOptions {
            to: self.to,
            description: self.description,
            tags: self.tags,
            site: self.site,
            watch_interval: self.watch_interval,
            depth: self.depth,
            max_pages: self.max_pages,
            delay_ms: self.delay_ms,
            same_prefix: self.same_prefix,
            sitemap: self.sitemap,
            query: self.query,
            table: self.table,
            url_env: self.url_env,
            db_url: None,
            exclude: self.exclude,
            connector: self.connector,
            params: self.params,
        };
        (self.source, opts)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SourcesDoc {
    Wrapped { sources: Vec<SourcedIngest> },
    List(Vec<SourcedIngest>),
}

pub fn parse_sources(raw: &str) -> Result<Vec<SourcedIngest>, ResourceError> {
    let doc: SourcesDoc = serde_yml::from_str(raw)
        .or_else(|_| serde_json::from_str(raw))
        .map_err(|e| ResourceError::InvalidTarget(format!("invalid sources config: {e}")))?;
    let sources = match doc {
        SourcesDoc::Wrapped { sources } => sources,
        SourcesDoc::List(sources) => sources,
    };
    for s in &sources {
        if s.source.trim().is_empty() {
            return Err(ResourceError::InvalidTarget(
                "sources config entry is missing 'source'".into(),
            ));
        }
    }
    Ok(sources)
}

pub fn load_sources_file(path: &Path) -> Result<Vec<SourcedIngest>, ResourceError> {
    let raw = std::fs::read_to_string(path)?;
    parse_sources(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_wrapped_sources() {
        let raw = r#"
sources:
  - source: /tmp/a.md
    description: notes
    tags: [docs, local]
    to: resources/custom
    watch_interval: 60
  - source: https://example.com
    site: true
    depth: 2
    max_pages: 10
    sitemap: false
  - source: sqlite:///tmp/x.db
    table: users
    query: null
"#;
        let list = parse_sources(raw).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].source, "/tmp/a.md");
        assert_eq!(list[0].tags, vec!["docs", "local"]);
        assert_eq!(list[1].depth, Some(2));
        assert_eq!(list[1].sitemap, Some(false));
        assert_eq!(list[2].table.as_deref(), Some("users"));
    }

    #[test]
    fn parses_json_list_and_path_alias() {
        let raw = r#"[{"path": "/tmp/b.txt", "description": "b"}]"#;
        let list = parse_sources(raw).unwrap();
        assert_eq!(list[0].source, "/tmp/b.txt");
    }

    #[test]
    fn rejects_missing_source() {
        assert!(parse_sources("sources:\n  - description: nope\n").is_err());
        assert!(parse_sources("sources:\n  - source: ''\n").is_err());
    }

    #[test]
    fn parses_connector_type_alias_and_params() {
        let raw = r#"
sources:
  - type: s3
    source: s3://bucket/prefix
    params:
      region: us-east-1
      recursive: true
  - connector: upnote
    source: upnote://General Space
    to: resources/upnote
"#;
        let list = parse_sources(raw).unwrap();
        assert_eq!(list[0].connector.as_deref(), Some("s3"));
        assert_eq!(list[0].params["region"], serde_json::json!("us-east-1"));
        assert_eq!(list[0].params["recursive"], serde_json::json!(true));
        let (source, opts) = list.into_iter().next().unwrap().into_parts();
        assert_eq!(source, "s3://bucket/prefix");
        assert_eq!(opts.connector.as_deref(), Some("s3"));
        assert_eq!(opts.params["region"], serde_json::json!("us-east-1"));
    }
}
