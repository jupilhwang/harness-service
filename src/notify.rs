use std::sync::Arc;

use serde_json::Value;

use crate::db::{now_rfc3339, Db, Job};

pub struct TelegramClient {
    token: String,
    http: reqwest::Client,
}

impl TelegramClient {
    pub fn new(token: String) -> Self {
        Self {
            token,
            http: reqwest::Client::new(),
        }
    }

    fn url(&self, method: &str) -> String {
        format!("https://api.telegram.org/bot{}/{}", self.token, method)
    }

    pub async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), String> {
        for chunk in split_chunks(text, 4000) {
            let resp = self
                .http
                .post(self.url("sendMessage"))
                .json(&serde_json::json!({ "chat_id": chat_id, "text": chunk }))
                .send()
                .await
                .map_err(|e| format!("telegram send failed: {e}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if !status.is_success() || body.get("ok").and_then(Value::as_bool) == Some(false) {
                return Err(format!("telegram API error: {status} {}", truncate(&body.to_string(), 200)));
            }
        }
        Ok(())
    }

    pub async fn get_updates(&self, offset: i64, timeout_secs: u64) -> Result<Vec<Value>, String> {
        let resp = self
            .http
            .get(self.url("getUpdates"))
            .query(&[
                ("offset", offset.to_string()),
                ("timeout", timeout_secs.to_string()),
            ])
            .send()
            .await
            .map_err(|e| format!("telegram poll failed: {e}"))?;
        let body: Value = resp.json().await.map_err(|e| format!("telegram poll json: {e}"))?;
        if body.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!("telegram API error: {}", truncate(&body.to_string(), 200)));
        }
        Ok(body
            .get("result")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }
}

fn split_chunks(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if current.chars().count() >= max {
            out.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        out.push(current);
    }
    if out.is_empty() {
        out.push("(empty)".to_string());
    }
    out
}

pub fn truncate(s: &str, max: usize) -> String {
    let mut t: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        t.push('…');
    }
    t
}

pub fn parse_tg_requester(requester: Option<&str>) -> Option<i64> {
    requester
        .and_then(|r| r.strip_prefix("tg:"))
        .and_then(|id| id.parse::<i64>().ok())
}

/// Persist and deliver a job terminal notification once.
pub async fn notify_job_terminal(
    db: &Db,
    telegram: Option<&Arc<TelegramClient>>,
    job: &Job,
) {
    let text = format!(
        "Job {} [{}] {} \n{}",
        job.id,
        job.executor,
        job.status,
        truncate(
            job.result
                .as_deref()
                .or(job.error.as_deref())
                .unwrap_or("(no output)"),
            1500
        )
    );
    let dedupe = format!("job_done:{}", job.id);
    let inserted = db
        .insert_notification(
            "job_done",
            Some(&dedupe),
            &serde_json::json!({ "job_id": job.id, "status": job.status, "text": text }).to_string(),
        )
        .unwrap_or(false);
    if !inserted {
        return;
    }
    if let (Some(tg), Some(chat_id)) = (telegram, parse_tg_requester(job.requester.as_deref())) {
        if let Err(err) = tg.send_message(chat_id, &text).await {
            tracing::warn!("[notify] {err}");
        }
    }
}

pub fn record_alert(db: &Db, kind: &str, dedupe: &str, text: &str) {
    let _ = db.insert_notification(
        kind,
        Some(dedupe),
        &serde_json::json!({"text": text, "at": now_rfc3339()}).to_string(),
    );
}
