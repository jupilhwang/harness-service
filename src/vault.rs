//! Vault graph lint, UpNote sync metrics, approved note write-back, and
//! document-graph context for recall.
//!
//! Harness-service owns policy/review; openkb owns storage. The read-only
//! SQLite queries here inspect openkb's local graph tables for lint/metrics
//! without mutating openkb state.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::Config;
use crate::db::{Db, NoteDraft};
use crate::gateway::CreateExecutionRequest;
use crate::state::AppState;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct VaultLint {
    pub generated_at: String,
    pub documents: usize,
    pub doc_nodes: usize,
    pub doc_edges: usize,
    pub pending_reference_count: usize,
    pub pending_references: Vec<Value>,
    pub orphan_docs: usize,
    pub duplicate_titles: usize,
    pub top_duplicate_titles: Vec<Value>,
    pub memory_blocks: usize,
    pub memory_edges: usize,
    pub possible_duplicates: usize,
    pub expired_verify_by: usize,
    pub tag_violations: Vec<Value>,
    pub relation_violations: Vec<Value>,
    pub pending_note_drafts: usize,
    pub issues: Vec<String>,
}

fn open_ro(path: &Path) -> Option<Connection> {
    if !path.exists() {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(800));
    Some(conn)
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table','view') AND name = ?1",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

fn count(conn: &Connection, sql: &str, label: &str, issues: &mut Vec<String>) -> usize {
    match conn.query_row(sql, [], |r| r.get::<_, i64>(0)) {
        Ok(n) => n as usize,
        Err(err) => {
            issues.push(format!("{label} query failed: {err}"));
            0
        }
    }
}

fn count_row(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
    label: &str,
    issues: &mut Vec<String>,
) -> usize {
    match conn.query_row(sql, params, |r| r.get::<_, i64>(0)) {
        Ok(n) => n as usize,
        Err(err) => {
            issues.push(format!("{label} query failed: {err}"));
            0
        }
    }
}

fn pattern_allows(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        value.starts_with(prefix)
    } else {
        pattern == value
    }
}

pub fn tag_allowed(tag: &str, schema: &[String]) -> bool {
    schema.is_empty() || schema.iter().any(|p| pattern_allows(p, tag))
}

pub fn relation_allowed(relation: &str, schema: &[String]) -> bool {
    schema.is_empty() || schema.iter().any(|p| pattern_allows(p, relation))
}

pub fn validate_tags(tags: &[String], schema: &[String]) -> Result<(), String> {
    for tag in tags {
        if !tag_allowed(tag, schema) {
            return Err(format!("tag '{tag}' is not allowed by vault tag schema"));
        }
    }
    Ok(())
}

pub fn lint(config: &Config, db: &Db) -> VaultLint {
    let mut out = VaultLint {
        generated_at: Utc::now().to_rfc3339(),
        pending_note_drafts: db.count_note_drafts("pending").unwrap_or(0),
        ..Default::default()
    };
    if let Some(doc_db) = open_ro(&config.openkb_doc_db) {
        if table_exists(&doc_db, "documents") {
            out.documents = count(
                &doc_db,
                "SELECT COUNT(*) FROM documents",
                "documents",
                &mut out.issues,
            );
        }
    }
    let Some(conn) = open_ro(&config.openkb_memory_db) else {
        out.issues.push(format!(
            "openkb memory db not readable: {}",
            config.openkb_memory_db.display()
        ));
        return out;
    };
    if table_exists(&conn, "doc_nodes") {
        out.doc_nodes = count(
            &conn,
            "SELECT COUNT(*) FROM doc_nodes",
            "doc_nodes",
            &mut out.issues,
        );
    }
    if table_exists(&conn, "doc_edges") {
        out.doc_edges = count(
            &conn,
            "SELECT COUNT(*) FROM doc_edges",
            "doc_edges",
            &mut out.issues,
        );
        if table_exists(&conn, "doc_nodes") && table_exists(&conn, "memory_blocks") {
            out.pending_reference_count = count_row(
                &conn,
                "SELECT COUNT(*) FROM doc_edges e
                 WHERE e.relation = 'pending_reference'
                    OR (e.dst NOT IN (SELECT doc_id FROM doc_nodes)
                        AND e.dst NOT IN (SELECT label FROM memory_blocks))",
                &[],
                "pending references",
                &mut out.issues,
            );
            let mut stmt = conn
                .prepare(
                    "SELECT src, dst, relation FROM doc_edges e
                     WHERE e.relation = 'pending_reference'
                        OR (e.dst NOT IN (SELECT doc_id FROM doc_nodes)
                            AND e.dst NOT IN (SELECT label FROM memory_blocks))
                     ORDER BY src, dst LIMIT 50",
                )
                .ok();
            if let Some(stmt) = stmt.as_mut() {
                out.pending_references = stmt
                    .query_map([], |r| {
                        Ok(json!({
                            "src": r.get::<_, String>(0)?,
                            "dst": r.get::<_, String>(1)?,
                            "relation": r.get::<_, String>(2)?,
                        }))
                    })
                    .ok()
                    .map(|rows| rows.filter_map(|r| r.ok()).collect())
                    .unwrap_or_default();
            }
            out.orphan_docs = count_row(
                &conn,
                "SELECT COUNT(*) FROM doc_nodes d
                 WHERE NOT EXISTS (SELECT 1 FROM doc_edges e WHERE e.src = d.doc_id OR e.dst = d.doc_id)",
                &[],
                "orphan docs",
                &mut out.issues,
            );
            out.duplicate_titles = count_row(
                &conn,
                "SELECT COUNT(*) FROM (
                    SELECT LOWER(title) FROM doc_nodes GROUP BY LOWER(title) HAVING COUNT(*) > 1
                 )",
                &[],
                "duplicate titles",
                &mut out.issues,
            );
            if let Ok(mut stmt) = conn.prepare(
                "SELECT LOWER(title), COUNT(*) c FROM doc_nodes GROUP BY LOWER(title)
                 HAVING c > 1 ORDER BY c DESC, LOWER(title) LIMIT 10",
            ) {
                out.top_duplicate_titles = stmt
                    .query_map([], |r| {
                        Ok(json!({"title": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?}))
                    })
                    .ok()
                    .map(|rows| rows.filter_map(|r| r.ok()).collect())
                    .unwrap_or_default();
            }
        }
    }
    let mut relations: HashMap<String, usize> = HashMap::new();
    if table_exists(&conn, "memory_blocks") {
        out.memory_blocks = count(
            &conn,
            "SELECT COUNT(*) FROM memory_blocks WHERE archived = 0",
            "memory_blocks",
            &mut out.issues,
        );
        let now = Utc::now().to_rfc3339();
        out.expired_verify_by = count_row(
            &conn,
            "SELECT COUNT(*) FROM memory_blocks
             WHERE archived = 0 AND verify_by IS NOT NULL AND verify_by != ''
               AND verify_by <= ?1 AND (outcome IS NULL OR outcome = 'pending')",
            &[&now],
            "expired verify_by",
            &mut out.issues,
        );
        if let Ok(mut stmt) = conn.prepare(
            "SELECT label, tags FROM memory_blocks WHERE archived = 0 ORDER BY label LIMIT 2100",
        ) {
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)));
            if let Ok(rows) = rows {
                for (label, tags_raw) in rows.flatten() {
                    let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
                    for tag in tags {
                        if !tag_allowed(&tag, &config.vault_tag_schema)
                            && out.tag_violations.len() < 100
                        {
                            out.tag_violations.push(json!({"label": label, "tag": tag}));
                        }
                    }
                }
            }
        }
    }
    if table_exists(&conn, "memory_edges") {
        out.memory_edges = count(
            &conn,
            "SELECT COUNT(*) FROM memory_edges",
            "memory_edges",
            &mut out.issues,
        );
        out.possible_duplicates = count(
            &conn,
            "SELECT COUNT(*) FROM memory_edges WHERE relation = 'possible_duplicate'",
            "possible duplicates",
            &mut out.issues,
        );
        match conn.prepare("SELECT relation, COUNT(*) FROM memory_edges GROUP BY relation") {
            Ok(mut stmt) => {
                match stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
                    Ok(rows) => {
                        for row in rows {
                            match row {
                                Ok((rel, n)) => *relations.entry(rel).or_insert(0) += n as usize,
                                Err(err) => out
                                    .issues
                                    .push(format!("memory relation rows failed: {err}")),
                            }
                        }
                    }
                    Err(err) => out
                        .issues
                        .push(format!("memory relation query failed: {err}")),
                }
            }
            Err(err) => out
                .issues
                .push(format!("memory relation prepare failed: {err}")),
        }
    }
    if table_exists(&conn, "doc_edges") {
        match conn.prepare("SELECT relation, COUNT(*) FROM doc_edges GROUP BY relation") {
            Ok(mut stmt) => match stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            {
                Ok(rows) => {
                    for row in rows {
                        match row {
                            Ok((rel, n)) => *relations.entry(rel).or_insert(0) += n as usize,
                            Err(err) => out.issues.push(format!("doc relation rows failed: {err}")),
                        }
                    }
                }
                Err(err) => out.issues.push(format!("doc relation query failed: {err}")),
            },
            Err(err) => out
                .issues
                .push(format!("doc relation prepare failed: {err}")),
        }
    }
    let mut rels: Vec<_> = relations.into_iter().collect();
    rels.sort_by(|a, b| a.0.cmp(&b.0));
    for (relation, count) in rels {
        if !relation_allowed(&relation, &config.vault_relation_schema) {
            out.relation_violations
                .push(json!({"relation": relation, "count": count}));
        }
    }
    if out.pending_reference_count > 0 {
        out.issues.push(format!(
            "{} pending/forward reference(s) need triage",
            out.pending_reference_count
        ));
    }
    if out.orphan_docs > 0 {
        out.issues
            .push(format!("{} orphan document(s)", out.orphan_docs));
    }
    if out.duplicate_titles > 0 {
        out.issues.push(format!(
            "{} duplicate document title group(s)",
            out.duplicate_titles
        ));
    }
    if out.expired_verify_by > 0 {
        out.issues.push(format!(
            "{} memory block(s) past verify_by",
            out.expired_verify_by
        ));
    }
    if !out.tag_violations.is_empty() {
        out.issues.push(format!(
            "{} tag schema violation(s)",
            out.tag_violations.len()
        ));
    }
    if !out.relation_violations.is_empty() {
        out.issues.push(format!(
            "{} relation schema violation(s)",
            out.relation_violations.len()
        ));
    }
    if out.pending_note_drafts > 0 {
        out.issues.push(format!(
            "{} note draft(s) waiting for approval",
            out.pending_note_drafts
        ));
    }
    out
}

fn lint_summary(lint: &VaultLint) -> String {
    let mut lines = vec![
        format!(
            "🗂 Vault lint: docs={} doc_nodes={} doc_edges={} pending_refs={} orphan_docs={} duplicate_titles={}",
            lint.documents,
            lint.doc_nodes,
            lint.doc_edges,
            lint.pending_reference_count,
            lint.orphan_docs,
            lint.duplicate_titles
        ),
        format!(
            "🧠 Memory: blocks={} edges={} possible_duplicates={} expired_verify_by={} tag_violations={} relation_violations={}",
            lint.memory_blocks,
            lint.memory_edges,
            lint.possible_duplicates,
            lint.expired_verify_by,
            lint.tag_violations.len(),
            lint.relation_violations.len()
        ),
        format!("📝 Pending note drafts: {}", lint.pending_note_drafts),
    ];
    if lint.issues.is_empty() {
        lines.push("✅ No vault lint issues.".to_string());
    } else {
        for issue in &lint.issues {
            lines.push(format!("- {issue}"));
        }
    }
    lines.join("\n")
}

pub async fn run_lint(state: &AppState) -> Result<VaultLint, String> {
    let lint = lint(&state.config, &state.db);
    let json_text = serde_json::to_string(&lint).map_err(|e| e.to_string())?;
    state
        .db
        .kv_set("vault_lint:latest", &json_text)
        .map_err(|e| format!("vault lint persist failed: {e}"))?;
    state
        .db
        .kv_set("vault_lint:last_run", &lint.generated_at)
        .map_err(|e| format!("vault lint timestamp persist failed: {e}"))?;
    if let (Some(tg), Some(chat_id)) = (state.telegram.as_ref(), state.config.telegram_chat_id) {
        if let Err(err) = tg.send_message(chat_id, &lint_summary(&lint)).await {
            tracing::warn!("[vault-lint] telegram send failed: {err}");
        }
    }
    Ok(lint)
}

pub async fn maybe_run_vault_lint(state: &AppState) {
    let interval = state.config.vault_lint_interval_secs;
    if interval == 0 {
        return;
    }
    let now = Utc::now().timestamp();
    let last = state
        .db
        .kv_get("vault_lint:last_epoch")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    if now - last < interval as i64 {
        return;
    }
    match run_lint(state).await {
        Ok(lint) => {
            let _ = state.db.kv_set("vault_lint:last_epoch", &now.to_string());
            tracing::info!(
                "[scheduler] vault lint pending_refs={} orphan_docs={} expired_verify_by={} issues={}",
                lint.pending_reference_count,
                lint.orphan_docs,
                lint.expired_verify_by,
                lint.issues.len()
            );
        }
        Err(err) => tracing::warn!("[scheduler] vault lint failed: {err}"),
    }
}

pub async fn maybe_refresh_upnote(state: &AppState) {
    let interval = state.config.upnote_refresh_interval_secs;
    if interval == 0 {
        return;
    }
    let now = Utc::now().timestamp();
    let last = state
        .db
        .kv_get("upnote_refresh:last_epoch")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    if now - last < interval as i64 {
        return;
    }
    let collector = crate::collector::Collector::from_config(&state.config);
    let result = match collector.refresh_due(now).await {
        Ok(refreshed) => match crate::collector::sync_to_openkb(&state.config).await {
            Ok(indexed) => {
                let _ = state.db.kv_set("upnote_refresh:last_error", "");
                let _ = state.db.kv_set(
                    "upnote_refresh:last_result",
                    &format!("refreshed={} indexed={}", refreshed.len(), indexed),
                );
                tracing::info!(
                    "[scheduler] collector refreshed={} openkb_indexed={}",
                    refreshed.len(),
                    indexed
                );
                Ok(())
            }
            Err(err) => {
                let msg = format!("collector refreshed but openkb sync failed: {err}");
                let _ = state.db.kv_set("upnote_refresh:last_error", &msg);
                Err(msg)
            }
        },
        Err(err) => {
            let msg = format!("collector refresh failed: {err}");
            let _ = state.db.kv_set("upnote_refresh:last_error", &msg);
            Err(msg)
        }
    };
    let _ = state
        .db
        .kv_set("upnote_refresh:last_at", &Utc::now().to_rfc3339());
    let _ = state
        .db
        .kv_set("upnote_refresh:last_epoch", &now.to_string());
    if let Err(err) = result {
        tracing::warn!("[scheduler] upnote/openkb refresh failed: {err}");
    }
}

pub fn overview(config: &Config, db: &Db) -> Value {
    let latest: Value = db
        .kv_get("vault_lint:latest")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    json!({
        "latest_lint": latest,
        "last_lint_run": db.kv_get("vault_lint:last_run").ok().flatten(),
        "pending_note_drafts": db.count_note_drafts("pending").unwrap_or(0),
        "note_writeback_dir": config.note_writeback_dir,
        "upnote_refresh": {
            "last_at": db.kv_get("upnote_refresh:last_at").ok().flatten(),
            "last_error": db.kv_get("upnote_refresh:last_error").ok().flatten(),
            "last_result": db.kv_get("upnote_refresh:last_result").ok().flatten(),
        },
        "schemas": {
            "tags": config.vault_tag_schema,
            "relations": config.vault_relation_schema,
        },
    })
}

pub fn recall_documents(config: &Config, project: Option<&str>) -> Vec<Value> {
    let Some(conn) = open_ro(&config.openkb_memory_db) else {
        return Vec::new();
    };
    if !table_exists(&conn, "doc_nodes") {
        return Vec::new();
    }
    let mut out = Vec::new();
    // Match a whole path segment (or multi-segment prefix such as `p/a` in
    // `/p/a.md`) rather than substring so project `app` does not match `myapp`.
    let (sql, params): (String, Vec<String>) = match project
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        Some(p) => {
            let lower = p.to_lowercase().trim_matches('/').replace('\\', "/");
            if lower.is_empty() {
                (
                    "SELECT doc_id, title, path, updated_at FROM doc_nodes
                     ORDER BY updated_at DESC LIMIT 8"
                        .to_string(),
                    vec![],
                )
            } else {
                let escaped = lower
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                let mut clauses = vec![
                    "LOWER(REPLACE(path, '\\', '/')) = ?1".to_string(),
                    "LOWER(REPLACE(path, '\\', '/')) LIKE ?2 ESCAPE '\\'".to_string(),
                    "LOWER(REPLACE(path, '\\', '/')) LIKE ?3 ESCAPE '\\'".to_string(),
                    "LOWER(REPLACE(path, '\\', '/')) LIKE ?4 ESCAPE '\\'".to_string(),
                    "LOWER(title) = ?1".to_string(),
                    "LOWER(title) LIKE ?2 ESCAPE '\\'".to_string(),
                ];
                let mut params = vec![
                    lower.clone(),
                    format!("{escaped}/%"),
                    format!("%/{escaped}"),
                    format!("%/{escaped}/%"),
                ];
                if lower.contains('/') {
                    clauses.push("LOWER(REPLACE(path, '\\', '/')) LIKE ?5 ESCAPE '\\'".to_string());
                    params.push(format!("%/{escaped}.%"));
                }
                (
                    format!(
                        "SELECT doc_id, title, path, updated_at FROM doc_nodes
                         WHERE {} ORDER BY updated_at DESC LIMIT 8",
                        clauses.join(" OR ")
                    ),
                    params,
                )
            }
        }
        None => (
            "SELECT doc_id, title, path, updated_at FROM doc_nodes
             ORDER BY updated_at DESC LIMIT 8"
                .to_string(),
            vec![],
        ),
    };
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String, String, String)> {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    };
    let docs: Vec<(String, String, String, String)> = if params.is_empty() {
        match stmt.query_map([], map_row) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => return out,
        }
    } else {
        let refs: Vec<&dyn rusqlite::ToSql> =
            params.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
        match stmt.query_map(refs.as_slice(), map_row) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => return out,
        }
    };
    let has_edges = table_exists(&conn, "doc_edges");
    for (id, title, path, updated_at) in docs {
        let mut links: Vec<Value> = Vec::new();
        if has_edges {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT dst, relation, 'outgoing' FROM doc_edges WHERE src = ?1
                 UNION
                 SELECT src, relation, 'incoming' FROM doc_edges WHERE dst = ?1
                 LIMIT 8",
            ) {
                if let Ok(rows) = stmt.query_map([&id], |r| {
                    Ok(json!({
                        "label": r.get::<_, String>(0)?,
                        "relation": r.get::<_, String>(1)?,
                        "direction": r.get::<_, String>(2)?,
                    }))
                }) {
                    links = rows.filter_map(|r| r.ok()).collect();
                }
            }
        }
        out.push(json!({
            "id": id,
            "title": title,
            "path": path,
            "updated_at": updated_at,
            "links": links,
        }));
    }
    out
}

pub async fn analyze_vault(state: &AppState) -> Result<Value, String> {
    let lint = lint(&state.config, &state.db);
    let lint_json = serde_json::to_string_pretty(&lint).unwrap_or_else(|_| "{}".into());
    let prompt = format!(
        "You are performing a periodic openkb/harness-service vault review.\n\
         Analyze this vault lint report and propose the highest-impact, concrete fixes.\n\
         Focus on: forward/pending references, orphan documents, duplicate titles, expired memory reviews, \
         tag/relation schema violations, missing document-memory links, and UpNote/openkb sync gaps.\n\
         Return a short prioritized checklist with reasons. Do not invent facts not present in the report.\n\n\
         Vault lint report:\n{lint_json}\n"
    );
    let req = CreateExecutionRequest {
        prompt,
        executor: Some("llm".into()),
        workspace: None,
        idempotency_key: None,
        requester: Some("vault".into()),
        options: json!({}),
    };
    let job = state.gateway.submit(req).await.map_err(|(_, msg)| msg)?;
    Ok(json!({ "lint": lint, "job": job }))
}

pub fn create_note_draft(
    state: &AppState,
    title: &str,
    content: &str,
    tags: &[String],
    related_to: &[String],
) -> Result<NoteDraft, String> {
    let title = title.trim();
    let content = content.trim();
    if title.is_empty() || content.is_empty() {
        return Err("title and content must not be empty".into());
    }
    validate_tags(tags, &state.config.vault_tag_schema)?;
    state
        .db
        .create_note_draft(title, content, tags, related_to)
        .map_err(|e| e.to_string())
}

fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in input.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').chars().take(80).collect::<String>();
    if trimmed.is_empty() {
        "note".to_string()
    } else {
        trimmed
    }
}

pub fn approve_note_draft(state: &AppState, id: i64) -> Result<NoteDraft, String> {
    let draft = state
        .db
        .get_note_draft(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("note draft {id} not found"))?;
    if draft.status != "pending" {
        return Err(format!("note draft {id} is {}", draft.status));
    }
    let dir: PathBuf = state.config.note_writeback_dir.clone();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug = slugify(&draft.title);
    let path = dir.join(format!("{slug}-{id}.md"));
    let tags_json = serde_json::to_string(&draft.tags).unwrap_or_else(|_| "[]".into());
    let related_json = serde_json::to_string(&draft.related_to).unwrap_or_else(|_| "[]".into());
    let safe_title = serde_json::to_string(&draft.title).map_err(|e| e.to_string())?;
    let body = format!(
        "---\ntitle: {safe_title}\ntags: {tags_json}\nrelated_to: {related_json}\ncreated_at: {}\nsource: harness-service\n---\n\n{}\n",
        draft.created_at, draft.content
    );
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .map_err(|e| format!("note write failed: {e}"))?;
        file.write_all(body.as_bytes())
            .map_err(|e| format!("note write failed: {e}"))?;
    }
    match state.db.transition_note_draft_status(
        id,
        "pending",
        "approved",
        Some(&path.to_string_lossy()),
    ) {
        Ok(Some(done)) => Ok(done),
        Ok(None) => {
            let _ = std::fs::remove_file(&path);
            Err(format!("note draft {id} is no longer pending"))
        }
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e.to_string())
        }
    }
}

pub fn reject_note_draft(state: &AppState, id: i64) -> Result<NoteDraft, String> {
    state
        .db
        .transition_note_draft_status(id, "pending", "rejected", None)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("note draft {id} is not pending or not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db::Db;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn test_config(dir: &Path) -> Config {
        Config {
            bind: "127.0.0.1:0".into(),
            state_db: dir.join("state.sqlite3"),
            agents_dir: dir.join("agents"),
            openkb_bin: "openkb".into(),
            openkb_mcp_url: "http://127.0.0.1:1/mcp".into(),
            opencode_bin: "opencode".into(),
            claude_bin: "claude".into(),
            api_token: None,
            llm_base_url: None,
            llm_model: None,
            llm_api_key: None,
            telegram_token: None,
            telegram_allowlist: vec![],
            telegram_chat_id: None,
            compute_runtime: "docker".into(),
            compute_image: None,
            compute_network: "none".into(),
            workspace_roots: vec![dir.to_path_buf()],
            max_concurrency: 2,
            job_timeout_secs: 30,
            min_errors: 2,
            min_skills: 3,
            auto_improve: false,
            scheduler_interval_secs: 0,
            recall_max_chars: 32000,
            recall_max_block_chars: 2000,
            recall_max_blocks: 24,
            recall_max_section_blocks: 8,
            openkb_memory_db: dir.join("memory.sqlite"),
            openkb_doc_db: dir.join("index.sqlite"),
            vault_lint_interval_secs: 0,
            upnote_refresh_interval_secs: 0,
            note_writeback_dir: dir.join("notes"),
            vault_tag_schema: vec!["project/*".into(), "auto-rule".into()],
            vault_relation_schema: vec![
                "mentions".into(),
                "links_to".into(),
                "pending_reference".into(),
            ],

            features: crate::config::FeatureConfig::for_dir(dir),
        }
    }

    #[test]
    fn lint_reports_forward_refs_orphans_and_schema_violations() {
        let dir = TempDir::new().unwrap();
        let cfg = test_config(dir.path());
        let db = Db::open_in_memory().unwrap();
        let conn = Connection::open(&cfg.openkb_memory_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE doc_nodes(doc_id TEXT PRIMARY KEY, path TEXT, title TEXT, content_type TEXT, updated_at TEXT);
             CREATE TABLE doc_edges(src TEXT, dst TEXT, relation TEXT, created_at TEXT);
             CREATE TABLE memory_blocks(label TEXT PRIMARY KEY, content TEXT, tags TEXT, archived INTEGER DEFAULT 0, verify_by TEXT, outcome TEXT);
             CREATE TABLE memory_edges(src TEXT, dst TEXT, relation TEXT, created_at TEXT);
             INSERT INTO doc_nodes VALUES ('d1','/p/a.md','a.md','prose','2026-01-01');
             INSERT INTO doc_nodes VALUES ('d2','/p/dup.md','dup.md','prose','2026-01-01');
             INSERT INTO doc_nodes VALUES ('d3','/q/dup.md','dup.md','prose','2026-01-01');
             INSERT INTO doc_nodes VALUES ('d4','/myapp/a.md','a.md','prose','2026-01-02');
             INSERT INTO doc_nodes VALUES ('d5','/app/index.md','app','prose','2026-01-03');
             INSERT INTO doc_edges VALUES ('d1','missing','pending_reference','2026-01-01');
             INSERT INTO memory_blocks VALUES ('m1','x','[\"bad-tag\"]',0,'2020-01-01','pending');
             INSERT INTO memory_edges VALUES ('m1','m2','weird_relation','2026-01-01');",
        )
        .unwrap();
        let lint = lint(&cfg, &db);
        assert_eq!(lint.doc_nodes, 5);
        assert_eq!(lint.pending_reference_count, 1);
        assert_eq!(lint.orphan_docs, 4);
        assert_eq!(lint.duplicate_titles, 2);
        assert_eq!(lint.expired_verify_by, 1);
        assert_eq!(lint.tag_violations.len(), 1);
        assert_eq!(lint.relation_violations.len(), 1);
        let docs = recall_documents(&cfg, Some("p/a"));
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["links"][0]["relation"], "pending_reference");
        let app_docs = recall_documents(&cfg, Some("app"));
        assert_eq!(app_docs.len(), 1);
        assert_eq!(app_docs[0]["id"], "d5");
        assert!(recall_documents(&cfg, Some("myap")).is_empty());
        let nested = recall_documents(&cfg, Some("myapp"));
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0]["id"], "d4");
    }

    #[test]
    fn note_draft_approval_writes_frontmatter_markdown() {
        let dir = TempDir::new().unwrap();
        let cfg = test_config(dir.path());
        let db = Db::open(&cfg.state_db).unwrap();
        let state = AppState {
            config: cfg.clone(),
            db: db.clone(),
            openkb: Arc::new(crate::openkb::MemoryOpenKb::default()),
            gateway: std::sync::Arc::new(crate::gateway::Gateway::new(
                cfg.clone(),
                db.clone(),
                None,
                std::sync::Arc::new(crate::openkb::MemoryOpenKb::default()),
            )),
            telegram: None,
            started_at: Utc::now(),
        };
        let draft = create_note_draft(
            &state,
            "Weekly Review",
            "Body text",
            &["project/demo".into()],
            &["Rule_1".into()],
        )
        .unwrap();
        assert_eq!(draft.status, "pending");
        let approved = approve_note_draft(&state, draft.id).unwrap();
        assert_eq!(approved.status, "approved");
        let path = PathBuf::from(approved.path.unwrap());
        let body = std::fs::read_to_string(path).unwrap();
        assert!(body.contains("title: \"Weekly Review\""));
        assert!(body.contains("Body text"));
        assert!(create_note_draft(&state, "Bad", "Body", &["not-allowed".into()], &[]).is_err());
    }
}
