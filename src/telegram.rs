use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::engine;
use crate::gateway::CreateExecutionRequest;
use crate::state::AppState;

const HELP: &str = "harness-service bot commands:\n\
/status — service status\n\
/reviews — pending reviews\n\
/improve [apply] — dry-run or apply promotions\n\
/approve <job_id> / /reject <job_id> — approve or reject waiting job\n\
/cancel <job_id> — cancel job\n\
/exec [executor] <prompt> — run with llm|opencode|claude|compute-use\n\
/exec <executor> <workspace> :: <prompt> — run in workspace\n\
plain text — run with default executor";

pub fn spawn_poller(state: Arc<AppState>) {
    let Some(telegram) = state.telegram.clone() else {
        return;
    };
    if state.config.telegram_allowlist.is_empty() {
        tracing::warn!(
            "[telegram] HARNESS_TELEGRAM_TOKEN is set but HARNESS_TELEGRAM_ALLOWLIST is empty; polling disabled"
        );
        return;
    }
    tokio::spawn(async move {
        let mut offset: i64 = 0;
        tracing::info!("[telegram] polling started");
        loop {
            match telegram.get_updates(offset, 25).await {
                Ok(updates) => {
                    for update in updates {
                        if let Some(update_id) = update.get("update_id").and_then(Value::as_i64) {
                            offset = offset.max(update_id + 1);
                        }
                        let Some(message) = update.get("message") else {
                            continue;
                        };
                        let Some(chat_id) = message.pointer("/chat/id").and_then(Value::as_i64) else {
                            continue;
                        };
                        if !state.config.telegram_allowlist.contains(&chat_id) {
                            tracing::warn!("[telegram] ignored message from non-allowlisted chat {chat_id}");
                            continue;
                        }
                        let Some(text) = message.get("text").and_then(Value::as_str) else {
                            continue;
                        };
                        let reply = handle_message(&state, chat_id, text).await;
                        if let Err(err) = telegram.send_message(chat_id, &reply).await {
                            tracing::warn!("[telegram] send failed: {err}");
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!("[telegram] {err}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    });
}

async fn handle_message(state: &Arc<AppState>, chat_id: i64, text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return HELP.to_string();
    }
    if trimmed == "/start" || trimmed == "/help" {
        return HELP.to_string();
    }
    if trimmed == "/status" {
        return match engine::status(state) {
            Ok(st) => serde_json::to_string_pretty(&st).unwrap_or_else(|_| "status unavailable".into()),
            Err(err) => format!("status error: {err}"),
        };
    }
    if trimmed == "/reviews" {
        return match state.db.list_reviews("pending") {
            Ok(reviews) if reviews.is_empty() => "no pending reviews".to_string(),
            Ok(reviews) => reviews
                .iter()
                .map(|r| format!("#{} [{}] {} (due {})", r.id, r.kind, r.title, r.verify_by.clone().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(err) => format!("reviews error: {err}"),
        };
    }
    if let Some(rest) = trimmed.strip_prefix("/improve") {
        let apply = rest.trim() == "apply";
        return match engine::run_improve(state, apply).await {
            Ok(report) => serde_json::to_string_pretty(&report).unwrap_or_else(|_| "done".into()),
            Err(err) => format!("improve error: {err}"),
        };
    }
    if let Some(rest) = trimmed.strip_prefix("/approve ") {
        return match state.gateway.approve_job(rest.trim(), true) {
            Ok(job) => format!("Job {} approved ({})", job.id, job.status),
            Err((_, msg)) => msg,
        };
    }
    if let Some(rest) = trimmed.strip_prefix("/reject ") {
        return match state.gateway.approve_job(rest.trim(), false) {
            Ok(job) => format!("Job {} rejected ({})", job.id, job.status),
            Err((_, msg)) => msg,
        };
    }
    if let Some(rest) = trimmed.strip_prefix("/cancel ") {
        return match state.gateway.cancel_job(rest.trim()) {
            Ok(job) => format!("Job {} cancelled ({})", job.id, job.status),
            Err((_, msg)) => msg,
        };
    }
    let (executor, workspace, prompt) = if let Some(rest) = trimmed.strip_prefix("/exec") {
        parse_exec(rest.trim())
    } else {
        (None, None, trimmed.to_string())
    };
    if prompt.trim().is_empty() {
        return "prompt is empty".to_string();
    }
    let req = CreateExecutionRequest {
        prompt,
        executor,
        workspace,
        idempotency_key: None,
        requester: Some(format!("tg:{chat_id}")),
        options: serde_json::json!({}),
    };
    match state.gateway.submit(req).await {
        Ok(job) => format!(
            "Job {} created: executor={} status={}",
            job.id, job.executor, job.status
        ),
        Err((_, msg)) => format!("execution error: {msg}"),
    }
}

fn parse_exec(body: &str) -> (Option<String>, Option<String>, String) {
    let (left, prompt_after_sep) = match body.split_once("::") {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (body.trim(), None),
    };
    let mut parts = left.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("").trim();
    let rest = parts.next().unwrap_or("").trim();
    let lower = first.to_ascii_lowercase();
    if ["llm", "opencode", "claude", "compute-use"].contains(&lower.as_str()) {
        let (workspace, prompt) = match prompt_after_sep {
            Some(prompt) => {
                let ws = rest.trim_matches('"').trim();
                let ws = if ws.is_empty() {
                    None
                } else {
                    Some(ws.to_string())
                };
                (ws, prompt.to_string())
            }
            None => (None, rest.to_string()),
        };
        (Some(lower), workspace, prompt)
    } else {
        (None, None, body.trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_exec_handles_executor_workspace_and_default() {
        let (ex, ws, prompt) = parse_exec("opencode fix bug");
        assert_eq!(ex.as_deref(), Some("opencode"));
        assert_eq!(ws, None);
        assert_eq!(prompt, "fix bug");

        let (ex, ws, prompt) = parse_exec("opencode /tmp/proj :: fix bug");
        assert_eq!(ex.as_deref(), Some("opencode"));
        assert_eq!(ws.as_deref(), Some("/tmp/proj"));
        assert_eq!(prompt, "fix bug");

        let (ex, ws, prompt) = parse_exec("summarize this");
        assert_eq!(ex, None);
        assert_eq!(ws, None);
        assert_eq!(prompt, "summarize this");

        let (ex, ws, prompt) = parse_exec("llm :: answer me");
        assert_eq!(ex.as_deref(), Some("llm"));
        assert_eq!(ws, None);
        assert_eq!(prompt, "answer me");
    }
}
