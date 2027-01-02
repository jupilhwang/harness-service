use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::engine;
use crate::gateway::CreateExecutionRequest;
use crate::state::AppState;

const HELP: &str = "@OpenCodeJhwangBot commands:\n\
plain text — OpenCode Go deepseek-v4.1-flash와 대화 (세션 유지·실시간 응답)\n\
/new — 현재 chat의 OpenCode 세션 초기화\n\
/cancel <job_id> — 실행 중인 job 취소\n\
/status — service status\n\
/reviews — pending reviews\n\
/approve <job_id> / /reject <job_id> — approve or reject waiting job\n\
/exec llm <prompt> — llm executor로 실행\n\
/exec opencode <workspace> :: <prompt> — 특정 workspace에서 OpenCode 실행\n\
/improve [apply] — dry-run or apply promotions";

const BOT_COMMANDS: &[(&str, &str)] = &[
    ("new", "현재 OpenCode 세션 초기화"),
    ("status", "서비스 상태"),
    ("reviews", "대기 중 리뷰"),
    ("improve", "승격 실행 (apply 옵션)"),
    ("exec", "executor/workspace 지정 실행"),
    ("cancel", "실행 중 job 취소"),
    ("approve", "대기 job 승인"),
    ("reject", "대기 job 거부"),
    ("help", "명령어 도움말"),
];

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
        if let Err(err) = telegram.set_my_commands(BOT_COMMANDS).await {
            tracing::warn!("[telegram] setMyCommands failed: {err}");
        }
        let mut offset: i64 = 0;
        tracing::info!("[telegram] polling started");
        loop {
            match telegram.get_updates(offset, 25).await {
                Ok(updates) => {
                    for update in updates {
                        if let Some(update_id) = update.get("update_id").and_then(Value::as_i64) {
                            offset = offset.max(update_id + 1);
                        }
                        if let Some(cb) = update.get("callback_query") {
                            let Some(chat_id) = cb
                                .pointer("/message/chat/id")
                                .and_then(Value::as_i64)
                                .or_else(|| cb.pointer("/from/id").and_then(Value::as_i64))
                            else {
                                continue;
                            };
                            if !state.config.telegram_allowlist.contains(&chat_id) {
                                tracing::warn!(
                                    "[telegram] ignored callback from non-allowlisted chat {chat_id}"
                                );
                                continue;
                            }
                            let cb_id = cb.get("id").and_then(Value::as_str).unwrap_or("");
                            let data = cb.get("data").and_then(Value::as_str).unwrap_or("");
                            let reply = handle_callback(&state, chat_id, data).await;
                            if let Err(err) = telegram.answer_callback_query(cb_id, &reply).await {
                                tracing::warn!("[telegram] answerCallbackQuery failed: {err}");
                            }
                            continue;
                        }
                        if let Some(stop) = update.get("stopped_message_generation") {
                            let Some(chat_id) = stop.pointer("/chat/id").and_then(Value::as_i64)
                            else {
                                continue;
                            };
                            if !state.config.telegram_allowlist.contains(&chat_id) {
                                tracing::warn!(
                                    "[telegram] ignored stop event from non-allowlisted chat {chat_id}"
                                );
                                continue;
                            }
                            let draft_id = stop.get("draft_id").and_then(Value::as_i64);
                            if let Some(job_id) =
                                latest_running_job_for_chat(&state, chat_id, draft_id)
                            {
                                match state.gateway.cancel_job(&job_id) {
                                    Ok(job) => {
                                        tracing::info!(
                                            "[telegram] generation stopped: {} ({})",
                                            job.id,
                                            job.status
                                        );
                                        let _ = telegram
                                            .send_message(chat_id, "⏹ 생성을 중지했습니다.")
                                            .await;
                                    }
                                    Err((_, msg)) => {
                                        tracing::warn!("[telegram] stop cancel failed: {msg}")
                                    }
                                }
                            }
                            continue;
                        }
                        let Some(message) = update.get("message") else {
                            continue;
                        };
                        let Some(chat_id) = message.pointer("/chat/id").and_then(Value::as_i64)
                        else {
                            continue;
                        };
                        if !state.config.telegram_allowlist.contains(&chat_id) {
                            tracing::warn!(
                                "[telegram] ignored message from non-allowlisted chat {chat_id}"
                            );
                            continue;
                        }
                        let Some(text) = message.get("text").and_then(Value::as_str) else {
                            continue;
                        };
                        let update_id =
                            update.get("update_id").and_then(Value::as_i64).unwrap_or(0);
                        let reply = handle_message(&state, chat_id, text, update_id).await;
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

async fn handle_callback(state: &Arc<AppState>, chat_id: i64, data: &str) -> String {
    if data == "new_session" || data == "new" {
        return match state.db.clear_telegram_sessions(chat_id) {
            Ok(_) => "새 OpenCode 세션을 시작합니다.".to_string(),
            Err(err) => format!("session reset error: {err}"),
        };
    }
    if let Some(job_id) = data.strip_prefix("cancel:") {
        return match state.gateway.cancel_job(job_id.trim()) {
            Ok(job) => format!("Job {} cancelled ({})", job.id, job.status),
            Err((_, msg)) => msg,
        };
    }
    "unknown action".to_string()
}

fn latest_running_job_for_chat(
    state: &Arc<AppState>,
    chat_id: i64,
    draft_id: Option<i64>,
) -> Option<String> {
    let requester = format!("tg:{chat_id}");
    state
        .db
        .list_jobs(100)
        .ok()?
        .into_iter()
        .find(|job| {
            job.requester.as_deref() == Some(requester.as_str())
                && job.status == "running"
                && draft_id
                    .map(|id| crate::gateway::draft_id_for_job(&job.id) == id)
                    .unwrap_or(false)
        })
        .map(|job| job.id)
}

async fn handle_message(state: &Arc<AppState>, chat_id: i64, text: &str, update_id: i64) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return HELP.to_string();
    }
    if trimmed == "/start" || trimmed == "/help" {
        return HELP.to_string();
    }
    if trimmed == "/new" {
        return match state.db.clear_telegram_sessions(chat_id) {
            Ok(_) => {
                "새 OpenCode 세션을 시작합니다. 다음 메시지부터 이전 대화 맥락 없이 실행합니다."
                    .to_string()
            }
            Err(err) => format!("session reset error: {err}"),
        };
    }
    if trimmed == "/status" {
        return match engine::status(state) {
            Ok(st) => {
                serde_json::to_string_pretty(&st).unwrap_or_else(|_| "status unavailable".into())
            }
            Err(err) => format!("status error: {err}"),
        };
    }
    if trimmed == "/reviews" {
        return match state.db.list_reviews("pending") {
            Ok(reviews) if reviews.is_empty() => "no pending reviews".to_string(),
            Ok(reviews) => reviews
                .iter()
                .map(|r| {
                    format!(
                        "#{} [{}] {} (due {})",
                        r.id,
                        r.kind,
                        r.title,
                        r.verify_by.clone().unwrap_or_default()
                    )
                })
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
    // llm/claude/compute-use를 명시한 경우만 그대로 두고, 일반 프롬프트는 OpenCode ACP로 보낸다.
    let explicit_other = matches!(executor.as_deref(), Some("llm" | "claude" | "compute-use"));
    let (executor, workspace, options) = if explicit_other {
        (executor, workspace, serde_json::json!({}))
    } else {
        let ws = workspace.or_else(|| {
            state
                .config
                .workspace_roots
                .first()
                .map(|p| p.to_string_lossy().to_string())
        });
        let Some(ws) = ws else {
            return "opencode 실행에 workspace가 필요합니다. HARNESS_WORKSPACE_ROOTS를 설정하거나 /exec opencode <workspace> :: <prompt>를 사용하세요.".to_string();
        };
        let model = std::env::var("HARNESS_TELEGRAM_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::executors::DEFAULT_TELEGRAM_MODEL.to_string());
        (
            Some("opencode".to_string()),
            Some(ws),
            serde_json::json!({
                "acp": true,
                "stream": true,
                "model": model,
            }),
        )
    };
    let req = CreateExecutionRequest {
        prompt,
        executor,
        workspace,
        idempotency_key: if update_id > 0 {
            Some(format!("tg:{chat_id}:{update_id}"))
        } else {
            None
        },
        requester: Some(format!("tg:{chat_id}")),
        options,
    };
    match state.gateway.submit(req).await {
        Ok(job) if job.executor == "opencode" && job.status == "queued" => {
            format!(
            "▶️ Job {} 실행 시작 (model={}, workspace={}). 응답을 이 채팅에 실시간으로 보냅니다.",
            job.id,
            job.options.get("model").and_then(Value::as_str).unwrap_or("default"),
            job.workspace.as_deref().unwrap_or("-"),
        )
        }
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
