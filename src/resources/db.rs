//! Read-only database source ingestion: sqlite:// and postgres://.

use std::path::Path;

use crate::vfs::VirtualFs;

use super::convert::rows_to_markdown_table;
use super::{IngestOptions, ResourceError, ResourceRecord};

const MAX_ROWS_PER_CHUNK: usize = 50;
const MAX_CHARS_PER_CHUNK: usize = 8000;
const MAX_ROWS_PER_TABLE: usize = 10_000;
const MAX_TABLES_PER_SOURCE: usize = 500;

pub fn redact_url(raw: &str) -> String {
    if let Some((scheme, rest)) = raw.split_once("://") {
        if let Some((userinfo, host)) = rest.split_once('@') {
            if let Some((user, _)) = userinfo.split_once(':') {
                return format!("{scheme}://{user}:***@{host}");
            }
        }
    }
    raw.to_string()
}

fn extract_password(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let (userinfo, _) = rest.split_once('@')?;
    let (_, pass) = userinfo.split_once(':')?;
    if pass.is_empty() {
        None
    } else {
        Some(pass.to_string())
    }
}

fn sanitize_error(msg: &str, url: &str) -> String {
    match extract_password(url) {
        Some(pass) => msg.replace(&pass, "***"),
        None => msg.to_string(),
    }
}

fn strip_sql_comments(query: &str) -> String {
    let mut out = String::new();
    let mut chars = query.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '-' && chars.peek() == Some(&'-') {
            while let Some(c) = chars.next() {
                if c == '\n' {
                    out.push('\n');
                    break;
                }
            }
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = '\0';
            for c in chars.by_ref() {
                if prev == '*' && c == '/' {
                    break;
                }
                prev = c;
            }
            out.push(' ');
            continue;
        }
        out.push(ch);
    }
    out
}

fn contains_word(haystack: &str, word: &str) -> bool {
    for (idx, _) in haystack.match_indices(word) {
        let before_ok = haystack[..idx]
            .chars()
            .next_back()
            .map(|c| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(true);
        let after_ok = haystack[idx + word.len()..]
            .chars()
            .next()
            .map(|c| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

const WRITE_KEYWORDS: &[&str] = &[
    "insert", "update", "delete", "drop", "alter", "create", "replace", "truncate", "attach",
    "detach", "pragma", "vacuum", "grant", "revoke",
];

pub fn validate_read_only_query(query: &str) -> Result<(), ResourceError> {
    let cleaned = strip_sql_comments(query);
    let lower = cleaned.trim().to_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    if first != "select" && first != "with" {
        return Err(ResourceError::InvalidTarget(
            "read-only: only SELECT queries are allowed".into(),
        ));
    }
    for kw in WRITE_KEYWORDS {
        if contains_word(&lower, kw) {
            return Err(ResourceError::InvalidTarget(format!(
                "read-only: forbidden keyword '{kw}' in query"
            )));
        }
    }
    Ok(())
}

fn validate_identifier(name: &str) -> Result<(), ResourceError> {
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(ResourceError::InvalidTarget(format!(
            "invalid table name: '{name}'"
        )))
    }
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "data".to_string()
    } else {
        cleaned
    }
}

struct TableDoc {
    name: String,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

fn chunk_table_docs(table: &TableDoc, source: &str) -> Vec<(String, String)> {
    let mut chunks: Vec<Vec<Vec<String>>> = Vec::new();
    let mut current: Vec<Vec<String>> = Vec::new();
    let mut chars = 0usize;
    for row in &table.rows {
        let row_len: usize = row.iter().map(|c| c.len() + 3).sum();
        if !current.is_empty()
            && (current.len() >= MAX_ROWS_PER_CHUNK || chars + row_len > MAX_CHARS_PER_CHUNK)
        {
            chunks.push(std::mem::take(&mut current));
            chars = 0;
        }
        chars += row_len;
        current.push(row.clone());
    }
    if !current.is_empty() || chunks.is_empty() {
        chunks.push(current);
    }
    let total = chunks.len();
    let safe = sanitize_filename(&table.name);
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, rows)| {
            let heading = if total > 1 {
                format!("{} (part {})", table.name, i + 1)
            } else {
                table.name.clone()
            };
            let content = format!(
                "# {heading}\n\nSource: {source}\n\n{}",
                rows_to_markdown_table(&table.headers, &rows)
            );
            let filename = if total > 1 {
                format!("{safe}_{}.md", i + 1)
            } else {
                format!("{safe}.md")
            };
            (filename, content)
        })
        .collect()
}

fn target_dir(to: Option<&str>, default_slug: &str) -> Result<String, ResourceError> {
    let rel = match to.filter(|t| !t.trim().is_empty()) {
        Some(t) => VirtualFs::normalize_uri(t)?,
        None => format!("db/{default_slug}"),
    };
    Ok(super::ensure_resources_prefix(rel))
}

fn write_db_record(
    vfs: &VirtualFs,
    dir_rel: &str,
    files: &[(String, String)],
    url_for_record: &str,
    source_redacted: &str,
    opts: &IngestOptions,
) -> Result<ResourceRecord, ResourceError> {
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp_rel = format!("{dir_rel}.tmp-{nonce}");
    for (filename, content) in files {
        vfs.write(&format!("{tmp_rel}/{filename}"), content)?;
    }
    let final_path = vfs.resolve(dir_rel)?;
    let tmp_path = vfs.resolve(&tmp_rel)?;
    let backup_path = vfs.resolve(&format!("{dir_rel}.bak-{nonce}"))?;
    if backup_path.exists() {
        let _ = std::fs::remove_dir_all(&backup_path);
    }
    let had_existing = final_path.exists();
    if had_existing {
        std::fs::rename(&final_path, &backup_path).map_err(|e| {
            let _ = vfs.remove(&tmp_rel);
            ResourceError::Io(e)
        })?;
    }
    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        if had_existing {
            let _ = std::fs::rename(&backup_path, &final_path);
        }
        let _ = vfs.remove(&tmp_rel);
        return Err(ResourceError::Io(e));
    }
    if had_existing {
        let _ = std::fs::remove_dir_all(&backup_path);
    }
    Ok(ResourceRecord {
        uri: format!("viking://{dir_rel}"),
        source: redact_url(url_for_record),
        kind: "db".into(),
        description: if opts.description.is_empty() {
            format!("db source ({source_redacted})")
        } else {
            opts.description.clone()
        },
        tags: opts.tags.clone(),
        watch_interval: opts.watch_interval,
        last_refreshed: chrono::Utc::now().timestamp(),
        canonical: None,
        etag: None,
        last_modified: None,
        content_hash: None,
        options: None,
        connector: Some("db".into()),
        state: None,
    })
}

pub fn ingest_sqlite(
    vfs: &VirtualFs,
    url: &str,
    opts: &IngestOptions,
) -> Result<ResourceRecord, ResourceError> {
    let db_path = url.strip_prefix("sqlite://").unwrap_or(url);
    if !Path::new(db_path).exists() {
        return Err(ResourceError::InvalidTarget(format!(
            "sqlite database not found: {db_path}"
        )));
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let conn = rusqlite::Connection::open_with_flags(db_path, flags)
        .map_err(|e| ResourceError::Database(format!("failed to open sqlite database: {e}")))?;
    let source_redacted = redact_url(url);
    let db_name = Path::new(db_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("sqlite");
    let dir_rel = target_dir(opts.to.as_deref(), &sanitize_filename(db_name))?;

    let mut tables: Vec<TableDoc> = Vec::new();
    if let Some(query) = opts.query.as_deref().filter(|q| !q.trim().is_empty()) {
        validate_read_only_query(query)?;
        let (headers, rows) = sqlite_run(&conn, query)?;
        tables.push(TableDoc {
            name: "query".to_string(),
            headers,
            rows,
        });
    } else {
        let names: Vec<String> = if let Some(table) = opts.table.as_deref() {
            validate_identifier(table)?;
            vec![table.to_string()]
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .map_err(|e| ResourceError::Database(format!("failed to list tables: {e}")))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| ResourceError::Database(format!("failed to list tables: {e}")))?;
            rows.filter_map(|r| r.ok()).collect()
        };
        if names.len() > MAX_TABLES_PER_SOURCE {
            return Err(ResourceError::Database(format!(
                "source has {} tables; limit is {MAX_TABLES_PER_SOURCE}",
                names.len()
            )));
        }
        for table in names {
            validate_identifier(&table)?;
            let (headers, rows) = sqlite_run(&conn, &format!("SELECT * FROM \"{table}\""))?;
            tables.push(TableDoc {
                name: table,
                headers,
                rows,
            });
        }
    }

    let mut files = Vec::new();
    for table in &tables {
        files.extend(chunk_table_docs(table, &source_redacted));
    }
    write_db_record(vfs, &dir_rel, &files, url, &source_redacted, opts)
}

fn sqlite_run(
    conn: &rusqlite::Connection,
    sql: &str,
) -> Result<(Vec<String>, Vec<Vec<String>>), ResourceError> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| ResourceError::Database(format!("query failed: {e}")))?;
    let headers: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let ncols = headers.len();
    let rows = stmt
        .query_map([], |row| {
            let mut cells = Vec::with_capacity(ncols);
            for i in 0..ncols {
                let val = match row.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => String::new(),
                    rusqlite::types::ValueRef::Integer(n) => n.to_string(),
                    rusqlite::types::ValueRef::Real(f) => f.to_string(),
                    rusqlite::types::ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
                    rusqlite::types::ValueRef::Blob(b) => format!("<blob {} bytes>", b.len()),
                };
                cells.push(val);
            }
            Ok(cells)
        })
        .map_err(|e| ResourceError::Database(format!("query failed: {e}")))?;
    let mut out = Vec::new();
    for row in rows {
        if out.len() >= MAX_ROWS_PER_TABLE {
            return Err(ResourceError::Database(format!(
                "result set exceeds the {MAX_ROWS_PER_TABLE} row limit"
            )));
        }
        out.push(row.map_err(|e| ResourceError::Database(format!("row read failed: {e}")))?);
    }
    Ok((headers, out))
}

fn pg_cell(row: &postgres::Row, idx: usize) -> String {
    if let Ok(Some(v)) = row.try_get::<usize, Option<String>>(idx) {
        return v;
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<i64>>(idx) {
        return v.to_string();
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<i32>>(idx) {
        return v.to_string();
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<i16>>(idx) {
        return v.to_string();
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<f64>>(idx) {
        return v.to_string();
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<f32>>(idx) {
        return v.to_string();
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<bool>>(idx) {
        return v.to_string();
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<chrono::NaiveDateTime>>(idx) {
        return v.to_string();
    }
    if let Ok(Some(v)) = row.try_get::<usize, Option<chrono::DateTime<chrono::Utc>>>(idx) {
        return v.to_string();
    }
    if let Ok(None) = row.try_get::<usize, Option<String>>(idx) {
        return String::new();
    }
    "<unsupported>".to_string()
}

pub fn ingest_postgres(
    vfs: &VirtualFs,
    url: &str,
    opts: &IngestOptions,
) -> Result<ResourceRecord, ResourceError> {
    if let Some(query) = opts.query.as_deref().filter(|q| !q.trim().is_empty()) {
        validate_read_only_query(query)?;
    }
    let mut client = postgres::Client::connect(url, postgres::NoTls).map_err(|e| {
        ResourceError::Database(sanitize_error(
            &format!("failed to connect to postgres: {e}"),
            url,
        ))
    })?;
    let source_redacted = redact_url(url);
    let dir_rel = target_dir(opts.to.as_deref(), "postgres")?;

    let mut tables: Vec<TableDoc> = Vec::new();
    if let Some(query) = opts.query.as_deref().filter(|q| !q.trim().is_empty()) {
        validate_read_only_query(query)?;
        let stmt = client.prepare(query).map_err(|e| {
            ResourceError::Database(sanitize_error(&format!("query failed: {e}"), url))
        })?;
        let headers: Vec<String> = stmt
            .columns()
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        let rows = client.query(&stmt, &[]).map_err(|e| {
            ResourceError::Database(sanitize_error(&format!("query failed: {e}"), url))
        })?;
        tables.push(TableDoc {
            name: "query".to_string(),
            headers,
            rows: pg_rows(&rows, &stmt),
        });
    } else {
        let names: Vec<String> = if let Some(table) = opts.table.as_deref() {
            validate_identifier(table)?;
            vec![table.to_string()]
        } else {
            let rows = client
                .query(
                    "SELECT table_name FROM information_schema.tables WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' ORDER BY table_name",
                    &[],
                )
                .map_err(|e| {
                    ResourceError::Database(sanitize_error(
                        &format!("failed to list tables: {e}"),
                        url,
                    ))
                })?;
            rows.iter()
                .filter_map(|r| pg_cell(r, 0).into())
                .filter(|s: &String| !s.is_empty())
                .collect()
        };
        for table in names {
            validate_identifier(&table)?;
            let sql = format!("SELECT * FROM \"{table}\"");
            let stmt = client.prepare(&sql).map_err(|e| {
                ResourceError::Database(sanitize_error(&format!("query failed: {e}"), url))
            })?;
            let headers: Vec<String> = stmt
                .columns()
                .iter()
                .map(|c| c.name().to_string())
                .collect();
            let rows = client.query(&stmt, &[]).map_err(|e| {
                ResourceError::Database(sanitize_error(&format!("query failed: {e}"), url))
            })?;
            tables.push(TableDoc {
                name: table,
                headers,
                rows: pg_rows(&rows, &stmt),
            });
        }
    }

    let mut files = Vec::new();
    for table in &tables {
        files.extend(chunk_table_docs(table, &source_redacted));
    }
    write_db_record(vfs, &dir_rel, &files, url, &source_redacted, opts)
}

fn pg_rows(rows: &[postgres::Row], _stmt: &postgres::Statement) -> Vec<Vec<String>> {
    rows.iter()
        .map(|row| (0..row.columns().len()).map(|i| pg_cell(row, i)).collect())
        .collect()
}

pub async fn ingest_db(
    vfs: &VirtualFs,
    url: &str,
    opts: &IngestOptions,
) -> Result<ResourceRecord, ResourceError> {
    if url.starts_with("sqlite://") {
        let vfs = vfs.clone();
        let url = url.to_string();
        let opts = opts.clone();
        return tokio::task::spawn_blocking(move || ingest_sqlite(&vfs, &url, &opts))
            .await
            .map_err(|e| ResourceError::Database(format!("sqlite task failed: {e}")))?;
    }
    let vfs = vfs.clone();
    let url = url.to_string();
    let opts = opts.clone();
    tokio::task::spawn_blocking(move || ingest_postgres(&vfs, &url, &opts))
        .await
        .map_err(|e| ResourceError::Database(format!("postgres task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sqlite_fixture(dir: &TempDir) -> String {
        let path = dir.path().join("app.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO users (id, name) VALUES (1, 'alice'), (2, 'bob');
             CREATE TABLE orders (id INTEGER, item TEXT);
             INSERT INTO orders (id, item) VALUES (10, 'book');",
        )
        .unwrap();
        format!("sqlite://{}", path.display())
    }

    fn vfs_fixture() -> (TempDir, VirtualFs) {
        let dir = TempDir::new().unwrap();
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        (dir, vfs)
    }

    #[test]
    fn redact_url_masks_password() {
        assert_eq!(
            redact_url("postgres://user:secret@host:5432/db"),
            "postgres://user:***@host:5432/db"
        );
        assert_eq!(
            redact_url("postgres://user@host/db"),
            "postgres://user@host/db"
        );
        assert_eq!(redact_url("sqlite:///tmp/a.db"), "sqlite:///tmp/a.db");
    }

    #[test]
    fn validate_read_only_accepts_select_and_with() {
        assert!(validate_read_only_query("SELECT * FROM users").is_ok());
        assert!(validate_read_only_query("  -- comment\n select id from users").is_ok());
        assert!(validate_read_only_query("WITH x AS (SELECT 1) SELECT * FROM x").is_ok());
        for bad in [
            "DELETE FROM users",
            "UPDATE users SET name='x'",
            "INSERT INTO users VALUES (1)",
            "DROP TABLE users",
            "SELECT 1; DROP TABLE users",
            "PRAGMA table_info(users)",
        ] {
            assert!(
                validate_read_only_query(bad).is_err(),
                "should reject: {bad}"
            );
        }
    }

    #[test]
    fn sqlite_ingest_writes_markdown_table() {
        let dir = TempDir::new().unwrap();
        let url = sqlite_fixture(&dir);
        let (_vdir, vfs) = vfs_fixture();
        let opts = IngestOptions {
            table: Some("users".into()),
            description: Some("users table".into()).unwrap_or_default(),
            ..Default::default()
        };
        let rec = ingest_sqlite(&vfs, &url, &opts).unwrap();
        assert_eq!(rec.kind, "db");
        assert_eq!(rec.uri, "viking://resources/db/app");
        let content = vfs.read("viking://resources/db/app/users.md").unwrap();
        assert!(content.contains("| id | name |"), "got: {content}");
        assert!(content.contains("| 1 | alice |"));
        assert!(content.contains("| 2 | bob |"));
    }

    #[test]
    fn sqlite_ingest_query_and_reingest_replaces() {
        let dir = TempDir::new().unwrap();
        let url = sqlite_fixture(&dir);
        let (_vdir, vfs) = vfs_fixture();
        let opts = IngestOptions {
            query: Some("SELECT name FROM users WHERE id = 1".into()),
            ..Default::default()
        };
        ingest_sqlite(&vfs, &url, &opts).unwrap();
        let content = vfs.read("viking://resources/db/app/query.md").unwrap();
        assert!(content.contains("| alice |"));
        assert!(!content.contains("bob"));

        let opts_all = IngestOptions::default();
        ingest_sqlite(&vfs, &url, &opts_all).unwrap();
        let files = vfs.glob("resources/db/app/**").unwrap();
        assert!(files.iter().any(|f| f.ends_with("users.md")));
        assert!(files.iter().any(|f| f.ends_with("orders.md")));
        assert!(!files.iter().any(|f| f.ends_with("query.md")));
    }

    #[test]
    fn sqlite_ingest_rejects_write_query() {
        let dir = TempDir::new().unwrap();
        let url = sqlite_fixture(&dir);
        let (_vdir, vfs) = vfs_fixture();
        let opts = IngestOptions {
            query: Some("DELETE FROM users".into()),
            ..Default::default()
        };
        let err = ingest_sqlite(&vfs, &url, &opts).unwrap_err();
        assert!(err.to_string().contains("read-only"), "err: {err}");
    }

    #[tokio::test]
    async fn postgres_failure_is_friendly_and_redacted() {
        let (_vdir, vfs) = vfs_fixture();
        let url = "postgres://user:supersecret@127.0.0.1:1/db";
        let err = ingest_db(&vfs, url, &IngestOptions::default())
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("supersecret"), "leaked password: {msg}");
        assert!(msg.contains("postgres"), "msg: {msg}");
    }

    #[tokio::test]
    async fn postgres_query_validation_runs_before_connect() {
        let (_vdir, vfs) = vfs_fixture();
        let opts = IngestOptions {
            query: Some("UPDATE x SET y=1".into()),
            ..Default::default()
        };
        let err = ingest_db(&vfs, "postgres://u:p@127.0.0.1:1/db", &opts)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("read-only"), "err: {err}");
    }
}
