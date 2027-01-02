use std::sync::Arc;

use serde_json::Value;

use crate::db::{now_rfc3339, Db, Job};

pub struct TelegramClient {
    token: String,
    base_url: String,
    http: reqwest::Client,
}

impl TelegramClient {
    pub fn new(token: String) -> Self {
        Self {
            token,
            base_url: std::env::var("HARNESS_TELEGRAM_API_BASE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "https://api.telegram.org".to_string()),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    fn url(&self, method: &str) -> String {
        format!(
            "{}/bot{}/{}",
            self.base_url.trim_end_matches('/'),
            self.token,
            method
        )
    }

    async fn post_json(&self, method: &str, payload: Value) -> Result<Value, String> {
        let resp = self
            .http
            .post(self.url(method))
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("telegram {method} failed: {e}"))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() || body.get("ok").and_then(Value::as_bool) == Some(false) {
            return Err(format!(
                "telegram API error: {status} {}",
                truncate(&body.to_string(), 200)
            ));
        }
        Ok(body)
    }

    pub async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), String> {
        for chunk in split_chunks(text, 4000) {
            self.post_json(
                "sendMessage",
                serde_json::json!({ "chat_id": chat_id, "text": chunk }),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn send_message_id(&self, chat_id: i64, text: &str) -> Result<i64, String> {
        let body = self
            .post_json(
                "sendMessage",
                serde_json::json!({ "chat_id": chat_id, "text": text }),
            )
            .await?;
        body.pointer("/result/message_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| "telegram sendMessage missing message_id".to_string())
    }

    pub async fn edit_message(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
    ) -> Result<(), String> {
        match self
            .post_json(
                "editMessageText",
                serde_json::json!({
                    "chat_id": chat_id,
                    "message_id": message_id,
                    "text": text,
                }),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.contains("message is not modified") => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub async fn send_rich_message(
        &self,
        chat_id: i64,
        markdown: &str,
        reply_markup: Option<Value>,
    ) -> Result<(), String> {
        let chunks = split_chunks(markdown, 32_000);
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.iter().enumerate() {
            let mut payload = serde_json::json!({
                "chat_id": chat_id,
                "rich_message": { "markdown": chunk },
            });
            if i == last {
                if let Some(markup) = reply_markup.clone() {
                    payload["reply_markup"] = markup;
                }
            }
            self.post_json("sendRichMessage", payload).await?;
        }
        Ok(())
    }

    pub async fn edit_rich_message(
        &self,
        chat_id: i64,
        message_id: i64,
        markdown: &str,
        reply_markup: Option<Value>,
    ) -> Result<(), String> {
        let mut payload = serde_json::json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "rich_message": { "markdown": markdown },
        });
        if let Some(markup) = reply_markup {
            payload["reply_markup"] = markup;
        }
        match self.post_json("editMessageText", payload).await {
            Ok(_) => Ok(()),
            Err(e) if e.contains("message is not modified") => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub async fn send_rich_message_draft(
        &self,
        chat_id: i64,
        draft_id: i64,
        markdown: &str,
        can_stop: bool,
    ) -> Result<(), String> {
        self.post_json(
            "sendRichMessageDraft",
            serde_json::json!({
                "chat_id": chat_id,
                "draft_id": draft_id,
                "rich_message": { "markdown": markdown },
                "can_stop": can_stop,
            }),
        )
        .await
        .map(|_| ())
    }

    pub async fn send_message_draft(
        &self,
        chat_id: i64,
        draft_id: i64,
        text: &str,
        can_stop: bool,
    ) -> Result<(), String> {
        self.post_json(
            "sendMessageDraft",
            serde_json::json!({
                "chat_id": chat_id,
                "draft_id": draft_id,
                "text": text,
                "can_stop": can_stop,
            }),
        )
        .await
        .map(|_| ())
    }

    pub async fn answer_callback_query(
        &self,
        callback_query_id: &str,
        text: &str,
    ) -> Result<(), String> {
        self.post_json(
            "answerCallbackQuery",
            serde_json::json!({
                "callback_query_id": callback_query_id,
                "text": truncate(text, 200),
            }),
        )
        .await
        .map(|_| ())
    }

    pub async fn set_my_commands(&self, commands: &[(&str, &str)]) -> Result<(), String> {
        let list: Vec<Value> = commands
            .iter()
            .map(|(command, description)| {
                serde_json::json!({ "command": command, "description": description })
            })
            .collect();
        self.post_json("setMyCommands", serde_json::json!({ "commands": list }))
            .await
            .map(|_| ())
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
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("telegram poll json: {e}"))?;
        if body.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!(
                "telegram API error: {}",
                truncate(&body.to_string(), 200)
            ));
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
    skip_telegram_send: bool,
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
            &serde_json::json!({ "job_id": job.id, "status": job.status, "text": text })
                .to_string(),
        )
        .unwrap_or(false);
    if !inserted {
        return;
    }
    if !skip_telegram_send {
        if let (Some(tg), Some(chat_id)) = (telegram, parse_tg_requester(job.requester.as_deref()))
        {
            if let Err(err) = tg.send_message(chat_id, &text).await {
                tracing::warn!("[notify] {err}");
            }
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
