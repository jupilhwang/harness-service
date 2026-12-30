use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub id: String,
    pub idempotency_key: Option<String>,
    pub executor: String,
    pub prompt: String,
    pub workspace: Option<String>,
    pub status: String,
    pub approval_required: bool,
    pub approved: Option<bool>,
    pub result: Option<String>,
    pub error: Option<String>,
    pub exit_code: Option<i32>,
    pub requester: Option<String>,
    pub options: Value,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Review {
    pub id: i64,
    pub kind: String,
    pub label: Option<String>,
    pub title: String,
    pub prediction: Option<String>,
    pub verify_by: Option<String>,
    pub outcome: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NoteDraft {
    pub id: i64,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub related_to: Vec<String>,
    pub status: String,
    pub path: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Promotion {
    pub label: String,
    pub kind: String,
    pub key: String,
    pub created_at: String,
    pub verify_by: Option<String>,
    pub outcome: Option<String>,
    pub detail: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Counter {
    pub kind: String,
    pub key: String,
    pub tool: String,
    pub target: String,
    pub error: String,
    pub successes: usize,
    pub failures: usize,
    pub updated_at: String,
}

#[derive(Clone, Debug)]
pub struct SessionState {
    pub task_signature: String,
    pub tools: Vec<String>,
    pub tool_calls: usize,
    pub errors: usize,
    pub started_at: String,
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub fn today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

pub fn date_plus_days(days: i64) -> String {
    (Utc::now() + Duration::days(days))
        .format("%Y-%m-%d")
        .to_string()
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let options_text: String = row.get("options").unwrap_or_else(|_| "{}".to_string());
    Ok(Job {
        id: row.get("id")?,
        idempotency_key: row.get("idempotency_key")?,
        executor: row.get("executor")?,
        prompt: row.get("prompt")?,
        workspace: row.get("workspace")?,
        status: row.get("status")?,
        approval_required: row.get::<_, i64>("approval_required")? != 0,
        approved: row.get::<_, Option<i64>>("approved")?.map(|v| v != 0),
        result: row.get("result")?,
        error: row.get("error")?,
        exit_code: row.get("exit_code")?,
        requester: row.get("requester")?,
        options: serde_json::from_str(&options_text).unwrap_or(Value::Null),
        created_at: row.get("created_at")?,
        started_at: row.get("started_at")?,
        finished_at: row.get("finished_at")?,
    })
}

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS events (
                event_id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                session_id TEXT,
                payload TEXT NOT NULL,
                received_at TEXT NOT NULL,
                processed_at TEXT
            );
            CREATE TABLE IF NOT EXISTS counters (
                kind TEXT NOT NULL,
                key TEXT NOT NULL,
                tool TEXT NOT NULL DEFAULT '',
                target TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '',
                successes INTEGER NOT NULL DEFAULT 0,
                failures INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (kind, key)
            );
            CREATE TABLE IF NOT EXISTS sessions (
                session_id TEXT PRIMARY KEY,
                task_signature TEXT NOT NULL,
                tools TEXT NOT NULL DEFAULT '[]',
                tool_calls INTEGER NOT NULL DEFAULT 0,
                errors INTEGER NOT NULL DEFAULT 0,
                started_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS promotions (
                label TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                key TEXT NOT NULL,
                created_at TEXT NOT NULL,
                verify_by TEXT,
                outcome TEXT,
                detail TEXT
            );
            CREATE TABLE IF NOT EXISTS reviews (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                label TEXT,
                title TEXT NOT NULL,
                prediction TEXT,
                verify_by TEXT,
                outcome TEXT NOT NULL DEFAULT 'pending',
                notes TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY,
                idempotency_key TEXT UNIQUE,
                executor TEXT NOT NULL,
                prompt TEXT NOT NULL,
                workspace TEXT,
                status TEXT NOT NULL,
                approval_required INTEGER NOT NULL DEFAULT 0,
                approved INTEGER,
                result TEXT,
                error TEXT,
                exit_code INTEGER,
                requester TEXT,
                options TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT
            );
            CREATE TABLE IF NOT EXISTS job_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                stream TEXT NOT NULL,
                line TEXT NOT NULL,
                at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS notifications (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                dedupe_key TEXT UNIQUE,
                payload TEXT NOT NULL,
                created_at TEXT NOT NULL,
                sent_at TEXT
            );
            CREATE TABLE IF NOT EXISTS evidence (
                kind TEXT NOT NULL,
                key TEXT NOT NULL,
                label TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (kind, key, label)
            );
            CREATE TABLE IF NOT EXISTS promotion_baselines (
                label TEXT PRIMARY KEY,
                failures INTEGER NOT NULL DEFAULT 0,
                successes INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS execution_feedback (
                job_id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS telegram_sessions (
                chat_id INTEGER NOT NULL,
                workspace TEXT NOT NULL,
                session_id TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                generation INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (chat_id, workspace)
            );
            CREATE TABLE IF NOT EXISTS kv (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS note_drafts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '[]',
                related_to TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT 'pending',
                path TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            "#,
        )?;
        let _ = conn.execute(
            "ALTER TABLE telegram_sessions ADD COLUMN generation INTEGER NOT NULL DEFAULT 0",
            [],
        );
        for sql in [
            "ALTER TABLE jobs ADD COLUMN durable INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE jobs ADD COLUMN max_attempts INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE jobs ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE jobs ADD COLUMN next_attempt_at TEXT",
        ] {
            let _ = conn.execute(sql, []);
        }

        Ok(())
    }

    pub fn add_evidence(&self, kind: &str, key: &str, label: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO evidence (kind, key, label, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![kind, key, label, now_rfc3339()],
        )?;
        Ok(())
    }

    pub fn evidence_labels(
        &self,
        kind: &str,
        key: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT label FROM evidence WHERE kind = ?1 AND key = ?2 ORDER BY rowid DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![kind, key, limit as i64], |r| r.get(0))?;
        rows.collect()
    }

    pub fn evidence_stats(&self) -> rusqlite::Result<BTreeMap<String, usize>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT kind, COUNT(*) FROM evidence GROUP BY kind")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut map = BTreeMap::new();
        for row in rows {
            let (kind, count) = row?;
            map.insert(kind, count as usize);
        }
        Ok(map)
    }

    pub fn upsert_baseline(
        &self,
        label: &str,
        failures: usize,
        successes: usize,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO promotion_baselines (label, failures, successes, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(label) DO UPDATE SET
               failures = excluded.failures,
               successes = excluded.successes,
               created_at = excluded.created_at",
            params![label, failures as i64, successes as i64, now_rfc3339()],
        )?;
        Ok(())
    }

    pub fn ensure_baseline(
        &self,
        label: &str,
        failures: usize,
        successes: usize,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO promotion_baselines (label, failures, successes, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![label, failures as i64, successes as i64, now_rfc3339()],
        )?;
        Ok(())
    }

    pub fn set_promotion_key(&self, label: &str, key: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE promotions SET key = ?2 WHERE label = ?1",
            params![label, key],
        )?;
        Ok(())
    }

    pub fn claim_execution_feedback(&self, job_id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "INSERT OR IGNORE INTO execution_feedback (job_id, created_at) VALUES (?1, ?2)",
            params![job_id, now_rfc3339()],
        )?;
        Ok(changed > 0)
    }

    pub fn get_baseline(&self, label: &str) -> rusqlite::Result<Option<(usize, usize)>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT failures, successes FROM promotion_baselines WHERE label = ?1",
            params![label],
            |r| Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)? as usize)),
        )
        .optional()
    }

    pub fn counter(&self, kind: &str, key: &str) -> rusqlite::Result<Option<Counter>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT kind, key, tool, target, error, successes, failures, updated_at
             FROM counters WHERE kind = ?1 AND key = ?2",
            params![kind, key],
            |r| {
                Ok(Counter {
                    kind: r.get(0)?,
                    key: r.get(1)?,
                    tool: r.get(2)?,
                    target: r.get(3)?,
                    error: r.get(4)?,
                    successes: r.get::<_, i64>(5)? as usize,
                    failures: r.get::<_, i64>(6)? as usize,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()
    }

    pub fn promotions_by_kind(&self) -> rusqlite::Result<BTreeMap<String, usize>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT kind, COUNT(*) FROM promotions GROUP BY kind")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut map = BTreeMap::new();
        for row in rows {
            let (kind, count) = row?;
            map.insert(kind, count as usize);
        }
        Ok(map)
    }

    pub fn insert_event(
        &self,
        event_id: &str,
        kind: &str,
        session_id: Option<&str>,
        payload: &str,
    ) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "INSERT OR IGNORE INTO events (event_id, kind, session_id, payload, received_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![event_id, kind, session_id, payload, now_rfc3339()],
        )?;
        Ok(changed > 0)
    }

    /// Returns true when the event has finished processing before.
    pub fn event_was_processed(&self, event_id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let processed: Option<Option<String>> = conn
            .query_row(
                "SELECT processed_at FROM events WHERE event_id = ?1",
                params![event_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(matches!(processed, Some(Some(_))))
    }

    pub fn claim_event(&self, event_id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE events SET processed_at = 'processing' WHERE event_id = ?1 AND processed_at IS NULL",
            params![event_id],
        )?;
        Ok(changed > 0)
    }

    pub fn release_event_claim(&self, event_id: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE events SET processed_at = NULL WHERE event_id = ?1 AND processed_at = 'processing'",
            params![event_id],
        )?;
        Ok(())
    }

    pub fn mark_event_processed(&self, event_id: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE events SET processed_at = ?1 WHERE event_id = ?2",
            params![now_rfc3339(), event_id],
        )?;
        Ok(())
    }

    pub fn error_count(&self, fingerprint: &str) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: Option<i64> = conn
            .query_row(
                "SELECT COUNT(*) FROM counters WHERE kind = 'error_fingerprint' AND key = ?1",
                params![fingerprint],
                |r| r.get(0),
            )
            .optional()?;
        Ok(count.unwrap_or(0) as usize)
    }

    pub fn bump_error_counter(
        &self,
        fingerprint: &str,
        tool: &str,
        target: &str,
        error: &str,
    ) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO counters (kind, key, tool, target, error, failures, updated_at)
             VALUES ('error_fingerprint', ?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(kind, key) DO UPDATE SET
               tool = excluded.tool,
               target = excluded.target,
               error = excluded.error,
               failures = counters.failures + 1,
               updated_at = excluded.updated_at",
            params![fingerprint, tool, target, error, now_rfc3339()],
        )?;
        let failures: i64 = conn.query_row(
            "SELECT failures FROM counters WHERE kind = 'error_fingerprint' AND key = ?1",
            params![fingerprint],
            |r| r.get(0),
        )?;
        Ok(failures as usize)
    }

    pub fn upsert_session(&self, session_id: &str, task_signature: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (session_id, task_signature, tools, tool_calls, errors, started_at)
             VALUES (?1, ?2, '[]', 0, 0, ?3)
             ON CONFLICT(session_id) DO UPDATE SET task_signature = excluded.task_signature",
            params![session_id, task_signature, now_rfc3339()],
        )?;
        Ok(())
    }

    pub fn get_session(&self, session_id: &str) -> rusqlite::Result<Option<SessionState>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT task_signature, tools, tool_calls, errors, started_at FROM sessions WHERE session_id = ?1",
                params![session_id],
                |r| {
                    let tools_text: String = r.get(1)?;
                    Ok(SessionState {
                        task_signature: r.get(0)?,
                        tools: serde_json::from_str(&tools_text).unwrap_or_default(),
                        tool_calls: r.get::<_, i64>(2)? as usize,
                        errors: r.get::<_, i64>(3)? as usize,
                        started_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn record_session_tool(
        &self,
        session_id: &str,
        tool: &str,
        error: bool,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        let existing: Option<(String, i64, i64)> = conn
            .query_row(
                "SELECT tools, tool_calls, errors FROM sessions WHERE session_id = ?1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((tools_text, calls, errors)) = existing else {
            return Ok(());
        };
        let mut tools: Vec<String> = serde_json::from_str(&tools_text).unwrap_or_default();
        let cleaned: String = tool
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(40)
            .collect();
        if !cleaned.is_empty() && !tools.contains(&cleaned) {
            tools.push(cleaned);
        }
        let tools_json = serde_json::to_string(&tools).unwrap_or_else(|_| "[]".to_string());
        conn.execute(
            "UPDATE sessions SET tools = ?1, tool_calls = ?2, errors = ?3 WHERE session_id = ?4",
            params![
                tools_json,
                calls + 1,
                errors + if error { 1 } else { 0 },
                session_id
            ],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, session_id: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM sessions WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    pub fn bump_trace_counter(
        &self,
        task_signature: &str,
        success: bool,
        tool: &str,
        strategy: &str,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        let inc = if success { "successes" } else { "failures" };
        conn.execute(
            &format!(
                "INSERT INTO counters (kind, key, tool, target, error, successes, failures, updated_at)
                 VALUES ('task_trace', ?1, ?2, ?3, '', ?4, ?5, ?6)
                 ON CONFLICT(kind, key) DO UPDATE SET
                   {inc} = counters.{inc} + 1,
                   tool = excluded.tool,
                   target = CASE WHEN length(excluded.target) > 0 THEN excluded.target ELSE counters.target END,
                   updated_at = excluded.updated_at"
            ),
            params![
                task_signature,
                tool,
                strategy,
                if success { 1 } else { 0 },
                if success { 0 } else { 1 },
                now_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn counters(&self, kind: &str) -> rusqlite::Result<Vec<Counter>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT kind, key, tool, target, error, successes, failures, updated_at
             FROM counters WHERE kind = ?1 ORDER BY key",
        )?;
        let rows = stmt.query_map(params![kind], |r| {
            Ok(Counter {
                kind: r.get(0)?,
                key: r.get(1)?,
                tool: r.get(2)?,
                target: r.get(3)?,
                error: r.get(4)?,
                successes: r.get::<_, i64>(5)? as usize,
                failures: r.get::<_, i64>(6)? as usize,
                updated_at: r.get(7)?,
            })
        })?;
        rows.collect()
    }

    pub fn get_promotion(&self, label: &str) -> rusqlite::Result<Option<Promotion>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT label, kind, key, created_at, verify_by, outcome, detail FROM promotions WHERE label = ?1",
            params![label],
            |r| {
                Ok(Promotion {
                    label: r.get(0)?,
                    kind: r.get(1)?,
                    key: r.get(2)?,
                    created_at: r.get(3)?,
                    verify_by: r.get(4)?,
                    outcome: r.get(5)?,
                    detail: r.get(6)?,
                })
            },
        )
        .optional()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_promotion(
        &self,
        label: &str,
        kind: &str,
        key: &str,
        verify_by: Option<&str>,
        outcome: Option<&str>,
        detail: Option<&str>,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO promotions (label, kind, key, created_at, verify_by, outcome, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(label) DO UPDATE SET
               verify_by = excluded.verify_by,
               outcome = excluded.outcome,
               detail = excluded.detail",
            params![label, kind, key, now_rfc3339(), verify_by, outcome, detail],
        )?;
        Ok(())
    }

    pub fn set_promotion_outcome(&self, label: &str, outcome: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE promotions SET outcome = ?1 WHERE label = ?2",
            params![outcome, label],
        )?;
        Ok(())
    }

    pub fn create_review(
        &self,
        kind: &str,
        label: &str,
        title: &str,
        prediction: &str,
        verify_by: &str,
    ) -> rusqlite::Result<i64> {
        let conn = self.conn.lock().unwrap();
        if let Some(id) = conn
            .query_row(
                "SELECT id FROM reviews WHERE kind = ?1 AND label = ?2 AND outcome = 'pending'",
                params![kind, label],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok(id);
        }
        let now = now_rfc3339();
        conn.execute(
            "INSERT INTO reviews (kind, label, title, prediction, verify_by, outcome, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7)",
            params![kind, label, title, prediction, verify_by, now, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_reviews(&self, filter: &str) -> rusqlite::Result<Vec<Review>> {
        let conn = self.conn.lock().unwrap();
        let now_today = today();
        let sql = match filter {
            "due" => "SELECT id, kind, label, title, prediction, verify_by, outcome, created_at, updated_at FROM reviews WHERE outcome = 'pending' AND verify_by IS NOT NULL AND verify_by <= ?1 ORDER BY id",
            "pending" => "SELECT id, kind, label, title, prediction, verify_by, outcome, created_at, updated_at FROM reviews WHERE outcome = 'pending' ORDER BY id",
            _ => "SELECT id, kind, label, title, prediction, verify_by, outcome, created_at, updated_at FROM reviews ORDER BY id",
        };
        let mut stmt = conn.prepare(sql)?;
        fn map_review(r: &rusqlite::Row<'_>) -> rusqlite::Result<Review> {
            Ok(Review {
                id: r.get(0)?,
                kind: r.get(1)?,
                label: r.get(2)?,
                title: r.get(3)?,
                prediction: r.get(4)?,
                verify_by: r.get(5)?,
                outcome: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        }
        let rows: Vec<Review> = if filter == "due" {
            stmt.query_map(params![now_today], map_review)?
                .collect::<rusqlite::Result<_>>()?
        } else {
            stmt.query_map([], map_review)?
                .collect::<rusqlite::Result<_>>()?
        };
        Ok(rows)
    }

    pub fn get_review(&self, id: i64) -> rusqlite::Result<Option<Review>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, kind, label, title, prediction, verify_by, outcome, created_at, updated_at FROM reviews WHERE id = ?1",
            params![id],
            |r| {
                Ok(Review {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    label: r.get(2)?,
                    title: r.get(3)?,
                    prediction: r.get(4)?,
                    verify_by: r.get(5)?,
                    outcome: r.get(6)?,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            },
        )
        .optional()
    }

    pub fn update_review_outcome(
        &self,
        id: i64,
        outcome: &str,
        notes: Option<&str>,
    ) -> rusqlite::Result<Option<Review>> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE reviews SET outcome = ?1, notes = COALESCE(?2, notes), updated_at = ?3 WHERE id = ?4",
            params![outcome, notes, now_rfc3339(), id],
        )?;
        drop(conn);
        if changed == 0 {
            Ok(None)
        } else {
            self.get_review(id)
        }
    }

    pub fn status_counts(&self) -> rusqlite::Result<(usize, usize, usize)> {
        let conn = self.conn.lock().unwrap();
        let events: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
        let errors: i64 = conn.query_row(
            "SELECT COUNT(*) FROM counters WHERE kind='error_fingerprint'",
            [],
            |r| r.get(0),
        )?;
        let traces: i64 = conn.query_row(
            "SELECT COUNT(*) FROM counters WHERE kind='task_trace'",
            [],
            |r| r.get(0),
        )?;
        Ok((events as usize, errors as usize, traces as usize))
    }

    pub fn event_payload(&self, event_id: &str) -> rusqlite::Result<String> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT payload FROM events WHERE event_id = ?1",
            params![event_id],
            |r| r.get(0),
        )
    }

    pub fn recent_events(&self, limit: usize) -> rusqlite::Result<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT event_id, kind, session_id, received_at, processed_at FROM events ORDER BY received_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(serde_json::json!({
                "event_id": r.get::<_, String>(0)?,
                "type": r.get::<_, String>(1)?,
                "session_id": r.get::<_, Option<String>>(2)?,
                "received_at": r.get::<_, String>(3)?,
                "processed_at": r.get::<_, Option<String>>(4)?,
            }))
        })?;
        rows.collect()
    }

    // ---- jobs ----
    pub fn find_job_by_idempotency(&self, key: &str) -> rusqlite::Result<Option<Job>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT * FROM jobs WHERE idempotency_key = ?1",
            params![key],
            row_to_job,
        )
        .optional()
    }

    pub fn insert_job(&self, job: &Job) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO jobs (id, idempotency_key, executor, prompt, workspace, status, approval_required, approved, result, error, exit_code, requester, options, created_at, started_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                job.id,
                job.idempotency_key,
                job.executor,
                job.prompt,
                job.workspace,
                job.status,
                if job.approval_required { 1 } else { 0 },
                job.approved.map(|v| if v { 1 } else { 0 }),
                job.result,
                job.error,
                job.exit_code,
                job.requester,
                serde_json::to_string(&job.options).unwrap_or_else(|_| "{}".to_string()),
                job.created_at,
                job.started_at,
                job.finished_at
            ],
        )?;
        Ok(())
    }

    pub fn get_job(&self, id: &str) -> rusqlite::Result<Option<Job>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT * FROM jobs WHERE id = ?1", params![id], row_to_job)
            .optional()
    }

    pub fn list_jobs(&self, limit: usize) -> rusqlite::Result<Vec<Job>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT * FROM jobs ORDER BY created_at DESC, rowid DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], row_to_job)?;
        rows.collect()
    }

    pub fn list_unfinished_jobs(&self) -> rusqlite::Result<Vec<Job>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT * FROM jobs WHERE status IN ('queued','running') ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], row_to_job)?;
        rows.collect()
    }

    pub fn job_status_counts(&self) -> rusqlite::Result<std::collections::BTreeMap<String, usize>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM jobs GROUP BY status")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut map = std::collections::BTreeMap::new();
        for row in rows {
            let (status, count) = row?;
            map.insert(status, count as usize);
        }
        Ok(map)
    }

    pub fn mark_job_running(&self, id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = 'running', started_at = ?1
             WHERE id = ?2 AND status = 'queued' AND (approval_required = 0 OR approved = 1)",
            params![now_rfc3339(), id],
        )?;
        Ok(changed > 0)
    }

    /// Terminal transition for a running job. Never overwrites a cancellation or
    /// another terminal state written concurrently.
    pub fn finish_running_job(
        &self,
        id: &str,
        status: &str,
        result: Option<&str>,
        error: Option<&str>,
        exit_code: Option<i32>,
    ) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = ?1, result = ?2, error = ?3, exit_code = ?4, finished_at = ?5
             WHERE id = ?6 AND status = 'running'",
            params![status, result, error, exit_code, now_rfc3339(), id],
        )?;
        Ok(changed > 0)
    }

    /// Terminal transition for queued/running/waiting_approval jobs (cancel/recovery/reject).
    pub fn finish_job(
        &self,
        id: &str,
        status: &str,
        result: Option<&str>,
        error: Option<&str>,
        exit_code: Option<i32>,
    ) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = ?1, result = ?2, error = ?3, exit_code = ?4, finished_at = ?5
             WHERE id = ?6 AND status NOT IN ('succeeded','failed','cancelled','rejected','timeout','interrupted')",
            params![status, result, error, exit_code, now_rfc3339(), id],
        )?;
        Ok(changed > 0)
    }

    pub fn approve_waiting_job(&self, id: &str, approve: bool) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = if approve {
            conn.execute(
                "UPDATE jobs SET approved = 1, status = 'queued'
                 WHERE id = ?1 AND status = 'waiting_approval'",
                params![id],
            )?
        } else {
            conn.execute(
                "UPDATE jobs SET approved = 0, status = 'rejected', error = 'rejected by approver', finished_at = ?2
                 WHERE id = ?1 AND status = 'waiting_approval'",
                params![id, now_rfc3339()],
            )?
        };
        Ok(changed > 0)
    }

    pub fn set_job_status(&self, id: &str, status: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE jobs SET status = ?1 WHERE id = ?2",
            params![status, id],
        )?;
        Ok(())
    }

    pub fn configure_job_durability(
        &self,
        id: &str,
        durable: bool,
        max_attempts: u32,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE jobs SET durable = ?1, max_attempts = ?2 WHERE id = ?3",
            params![durable as i32, max_attempts.max(1) as i64, id],
        )?;
        Ok(())
    }

    pub fn job_attempts(&self, id: &str) -> rusqlite::Result<u32> {
        let conn = self.conn.lock().unwrap();
        let attempts: i64 = conn.query_row(
            "SELECT attempts FROM jobs WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        Ok(attempts.max(0) as u32)
    }

    pub fn schedule_job_retry(
        &self,
        id: &str,
        error: Option<&str>,
        next_attempt_at: &str,
    ) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = 'queued', error = ?1, next_attempt_at = ?2, finished_at = NULL,
                    attempts = attempts + 1
             WHERE id = ?3 AND status = 'running'",
            params![error, next_attempt_at, id],
        )?;
        Ok(changed > 0)
    }

    pub fn list_due_durable_jobs(&self, now: &str) -> rusqlite::Result<Vec<Job>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT * FROM jobs
             WHERE status = 'queued' AND durable = 1
               AND (next_attempt_at IS NULL OR next_attempt_at <= ?1)
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![now], row_to_job)?;
        rows.collect()
    }

    pub fn purge_expired_recall_cache(&self, now_epoch: u64) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT key, value FROM kv WHERE key LIKE 'recall_cache:%'")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut expired = Vec::new();
        for (key, raw) in rows.flatten() {
            let expires = serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|v| v.get("expires_at").and_then(Value::as_u64))
                .unwrap_or(0);
            if expires <= now_epoch {
                expired.push(key);
            }
        }
        let mut removed = 0;
        for key in expired {
            removed += conn.execute("DELETE FROM kv WHERE key = ?1", params![key])?;
        }
        Ok(removed)
    }

    pub fn purge_old_logs(&self, cutoff: &str) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        let logs = conn.execute("DELETE FROM job_logs WHERE at < ?1", params![cutoff])?;
        let events = conn.execute(
            "DELETE FROM events WHERE processed_at IS NOT NULL AND processed_at != 'processing' AND processed_at < ?1",
            params![cutoff],
        )?;
        Ok(logs + events)
    }

    pub fn transition_note_draft_status(
        &self,
        id: i64,
        from_status: &str,
        to_status: &str,
        path: Option<&str>,
    ) -> rusqlite::Result<Option<NoteDraft>> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE note_drafts SET status = ?1, path = COALESCE(?2, path), updated_at = ?3
             WHERE id = ?4 AND status = ?5",
            params![to_status, path, now_rfc3339(), id, from_status],
        )?;
        drop(conn);
        if changed == 0 {
            return Ok(None);
        }
        self.get_note_draft(id)
    }

    pub fn get_telegram_session(
        &self,
        chat_id: i64,
        workspace: &str,
    ) -> rusqlite::Result<Option<String>> {
        let (sid, _) = self.get_telegram_session_state(chat_id, workspace)?;
        Ok(sid)
    }

    pub fn get_telegram_session_state(
        &self,
        chat_id: i64,
        workspace: &str,
    ) -> rusqlite::Result<(Option<String>, i64)> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT session_id, generation FROM telegram_sessions WHERE chat_id = ?1 AND workspace = ?2",
            params![chat_id, workspace],
            |r| {
                let sid: String = r.get(0)?;
                let generation: i64 = r.get(1)?;
                Ok((if sid.is_empty() { None } else { Some(sid) }, generation))
            },
        )
        .optional()
        .map(|row| row.unwrap_or((None, 0)))
    }

    pub fn set_telegram_session(
        &self,
        chat_id: i64,
        workspace: &str,
        session_id: &str,
        generation: i64,
    ) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO telegram_sessions (chat_id, workspace, session_id, updated_at, generation) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(chat_id, workspace) DO UPDATE SET session_id = excluded.session_id, updated_at = excluded.updated_at WHERE telegram_sessions.generation = excluded.generation",
            params![chat_id, workspace, session_id, now_rfc3339(), generation],
        )?;
        Ok(())
    }

    pub fn clear_telegram_sessions(&self, chat_id: i64) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE telegram_sessions SET session_id = '', generation = generation + 1, updated_at = ?2 WHERE chat_id = ?1",
            params![chat_id, now_rfc3339()],
        )
    }

    pub fn add_job_log(&self, job_id: &str, stream: &str, line: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO job_logs (job_id, stream, line, at) VALUES (?1, ?2, ?3, ?4)",
            params![job_id, stream, line, now_rfc3339()],
        )?;
        Ok(())
    }

    pub fn job_logs(&self, job_id: &str) -> rusqlite::Result<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT stream, line, at FROM job_logs WHERE job_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok(serde_json::json!({
                "stream": r.get::<_, String>(0)?,
                "line": r.get::<_, String>(1)?,
                "at": r.get::<_, String>(2)?,
            }))
        })?;
        rows.collect()
    }

    pub fn insert_notification(
        &self,
        kind: &str,
        dedupe_key: Option<&str>,
        payload: &str,
    ) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "INSERT OR IGNORE INTO notifications (kind, dedupe_key, payload, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![kind, dedupe_key, payload, now_rfc3339()],
        )?;
        Ok(changed > 0)
    }

    pub fn kv_get(&self, key: &str) -> rusqlite::Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| {
            r.get(0)
        })
        .optional()
    }

    pub fn kv_set(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO kv (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now_rfc3339()],
        )?;
        Ok(())
    }

    pub fn kv_list_prefix(&self, prefix: &str) -> rusqlite::Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT key, value FROM kv WHERE key LIKE ?1 ESCAPE '\\' ORDER BY key")?;
        let escaped = prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("{escaped}%");
        let rows = stmt.query_map(params![pattern], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect()
    }

    fn row_to_note_draft(row: &rusqlite::Row<'_>) -> rusqlite::Result<NoteDraft> {
        let tags_raw: String = row.get("tags")?;
        let related_raw: String = row.get("related_to")?;
        Ok(NoteDraft {
            id: row.get("id")?,
            title: row.get("title")?,
            content: row.get("content")?,
            tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
            related_to: serde_json::from_str(&related_raw).unwrap_or_default(),
            status: row.get("status")?,
            path: row.get("path")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn create_note_draft(
        &self,
        title: &str,
        content: &str,
        tags: &[String],
        related_to: &[String],
    ) -> rusqlite::Result<NoteDraft> {
        let conn = self.conn.lock().unwrap();
        let now = now_rfc3339();
        conn.execute(
            "INSERT INTO note_drafts (title, content, tags, related_to, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6)",
            params![
                title,
                content,
                serde_json::to_string(tags).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(related_to).unwrap_or_else(|_| "[]".into()),
                now,
                now
            ],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_note_draft(id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    pub fn get_note_draft(&self, id: i64) -> rusqlite::Result<Option<NoteDraft>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, title, content, tags, related_to, status, path, created_at, updated_at
             FROM note_drafts WHERE id = ?1",
            params![id],
            Self::row_to_note_draft,
        )
        .optional()
    }

    pub fn list_note_drafts(&self, status: &str) -> rusqlite::Result<Vec<NoteDraft>> {
        let conn = self.conn.lock().unwrap();
        let sql = if status == "all" || status.is_empty() {
            "SELECT id, title, content, tags, related_to, status, path, created_at, updated_at FROM note_drafts ORDER BY id DESC"
        } else {
            "SELECT id, title, content, tags, related_to, status, path, created_at, updated_at FROM note_drafts WHERE status = ?1 ORDER BY id DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows: Vec<NoteDraft> = if status == "all" || status.is_empty() {
            stmt.query_map([], Self::row_to_note_draft)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            stmt.query_map(params![status], Self::row_to_note_draft)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    }

    pub fn update_note_draft_status(
        &self,
        id: i64,
        status: &str,
        path: Option<&str>,
    ) -> rusqlite::Result<Option<NoteDraft>> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE note_drafts SET status = ?1, path = COALESCE(?2, path), updated_at = ?3 WHERE id = ?4",
            params![status, path, now_rfc3339(), id],
        )?;
        drop(conn);
        self.get_note_draft(id)
    }

    pub fn count_note_drafts(&self, status: &str) -> rusqlite::Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM note_drafts WHERE status = ?1",
            params![status],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }
}

#[cfg(test)]
mod durable_tests {
    use super::*;
    use serde_json::json;

    fn test_job(id: &str, options: Value) -> Job {
        Job {
            id: id.to_string(),
            idempotency_key: None,
            executor: "llm".to_string(),
            prompt: "prompt".to_string(),
            status: "queued".to_string(),
            options,
            created_at: now_rfc3339(),
            started_at: None,
            finished_at: None,
            result: None,
            error: None,
            exit_code: None,
            approval_required: false,
            approved: None,
            requester: None,
            workspace: None,
        }
    }

    #[test]
    fn durable_retry_schedules_and_lists_due_job() {
        let db = Db::open_in_memory().unwrap();
        db.insert_job(&test_job(
            "job1",
            json!({"durable": true, "max_attempts": 3}),
        ))
        .unwrap();
        db.configure_job_durability("job1", true, 3).unwrap();
        assert!(db.mark_job_running("job1").unwrap());
        assert_eq!(db.job_attempts("job1").unwrap(), 0);
        assert!(db
            .schedule_job_retry("job1", Some("temporary outage"), "2030-01-01T00:00:00Z")
            .unwrap());
        assert_eq!(db.job_attempts("job1").unwrap(), 1);
        let job = db.get_job("job1").unwrap().unwrap();
        assert_eq!(job.status, "queued");
        assert!(db
            .list_due_durable_jobs("2030-01-02T00:00:00Z")
            .unwrap()
            .iter()
            .any(|j| j.id == "job1"));
        assert!(db
            .list_due_durable_jobs("2029-01-01T00:00:00Z")
            .unwrap()
            .is_empty());
        assert!(!db
            .schedule_job_retry("job1", Some("late"), "2030-01-01T00:00:00Z")
            .unwrap());
    }

    #[test]
    fn recall_cache_purge_and_old_log_compaction() {
        let db = Db::open_in_memory().unwrap();
        db.kv_set("recall_cache:before_task:old", r#"{"expires_at":1}"#)
            .unwrap();
        db.kv_set(
            "recall_cache:before_task:live",
            r#"{"expires_at":9999999999}"#,
        )
        .unwrap();
        let purged = db.purge_expired_recall_cache(100).unwrap();
        assert_eq!(purged, 1);
        assert!(db.kv_get("recall_cache:before_task:old").unwrap().is_none());
        assert!(db
            .kv_get("recall_cache:before_task:live")
            .unwrap()
            .is_some());
        {
            let conn = db.conn.lock().unwrap();
            conn.execute("INSERT INTO job_logs (job_id, stream, line, at) VALUES ('j','stdout','old','2000-01-01T00:00:00Z')", []).unwrap();
            conn.execute("INSERT INTO events (event_id, kind, payload, received_at, processed_at) VALUES ('e','x','{}','2000-01-01T00:00:00Z','2000-01-01T00:00:00Z')", []).unwrap();
        }
        let compacted = db.purge_old_logs("2025-01-01T00:00:00Z").unwrap();
        assert_eq!(compacted, 2);
    }
}
