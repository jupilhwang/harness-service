use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use crate::config::Config;
use crate::db::Job;

#[derive(Clone, Debug)]
pub struct ExecContext {
    pub job: Job,
    pub timeout: Duration,
    pub progress: Option<mpsc::UnboundedSender<String>>,
}

#[derive(Clone, Debug)]
pub struct ExecOutcome {
    pub status: String,
    pub output: String,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub session_id: Option<String>,
}

impl ExecOutcome {
    pub fn failed(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        Self {
            status: "failed".to_string(),
            output: String::new(),
            exit_code: None,
            error: Some(msg),
            session_id: None,
        }
    }
}

#[async_trait]
pub trait Executor: Send + Sync {
    fn name(&self) -> &'static str;
    async fn run(&self, ctx: ExecContext) -> ExecOutcome;
}

fn truncate_out(s: &str) -> String {
    s.chars().take(100_000).collect()
}

pub fn validate_workspace(
    config: &Config,
    workspace: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let Some(raw) = workspace.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("workspace is required".to_string());
    };
    let path = PathBuf::from(raw);
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("workspace '{raw}' is not accessible: {e}"))?;
    if !canonical.is_dir() {
        return Err(format!("workspace '{raw}' is not a directory"));
    }
    if config.workspace_roots.is_empty() {
        return Err(
            "workspace allowlist is not configured (set HARNESS_WORKSPACE_ROOTS)".to_string(),
        );
    }
    let allowed = config.workspace_roots.iter().any(|root| {
        root.canonicalize()
            .map(|r| canonical.starts_with(&r))
            .unwrap_or(false)
    });
    if !allowed {
        return Err(format!(
            "workspace '{raw}' is outside HARNESS_WORKSPACE_ROOTS allowlist"
        ));
    }
    Ok(Some(canonical))
}

async fn run_process(
    bin: &str,
    args: &[String],
    cwd: Option<&Path>,
    timeout: Duration,
) -> ExecOutcome {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return ExecOutcome::failed(format!("failed to spawn {bin}: {err}")),
    };
    async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut r: R, cap: usize) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.len() < cap {
                        let take = (cap - out.len()).min(n);
                        out.extend_from_slice(&buf[..take]);
                    }
                }
            }
        }
        out
    }
    let stdout_task = child
        .stdout
        .take()
        .map(|out| tokio::spawn(read_capped(out, 400_000)));
    let stderr_task = child
        .stderr
        .take()
        .map(|err| tokio::spawn(read_capped(err, 400_000)));
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => return ExecOutcome::failed(format!("failed to run {bin}: {err}")),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return ExecOutcome {
                status: "timeout".into(),
                output: String::new(),
                exit_code: None,
                session_id: None,
                error: Some(format!("execution timed out after {}s", timeout.as_secs())),
            };
        }
    };
    let stdout = match stdout_task {
        Some(t) => t
            .await
            .ok()
            .map(|b| String::from_utf8_lossy(&b).to_string())
            .unwrap_or_default(),
        None => String::new(),
    };
    let stderr = match stderr_task {
        Some(t) => t
            .await
            .ok()
            .map(|b| String::from_utf8_lossy(&b).to_string())
            .unwrap_or_default(),
        None => String::new(),
    };
    let mut combined = stdout;
    if !stderr.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&stderr);
    }
    let combined = truncate_out(&combined);
    let code = status.code();
    if status.success() {
        ExecOutcome {
            status: "succeeded".into(),
            output: combined,
            exit_code: code,
            session_id: None,
            error: None,
        }
    } else {
        ExecOutcome {
            status: "failed".into(),
            output: combined,
            exit_code: code,
            session_id: None,
            error: Some(format!("process exited with {code:?}")),
        }
    }
}

pub struct LlmExecutor {
    pub config: Config,
}

#[async_trait]
impl Executor for LlmExecutor {
    fn name(&self) -> &'static str {
        "llm"
    }

    async fn run(&self, ctx: ExecContext) -> ExecOutcome {
        let (Some(base), Some(model)) = (
            self.config.llm_base_url.clone(),
            self.config.llm_model.clone(),
        ) else {
            return ExecOutcome::failed(
                "LLM API not configured: set HARNESS_LLM_BASE_URL and HARNESS_LLM_MODEL",
            );
        };
        let url = format!("{}/chat/completions", base.trim_end_matches('/'));
        let client = reqwest::Client::new();
        let mut req = client.post(&url).json(&serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": ctx.job.prompt}],
        }));
        if let Some(key) = self.config.llm_api_key.as_deref().filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }
        let request = async {
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            Ok::<(reqwest::StatusCode, String), String>((status, body))
        };
        match tokio::time::timeout(ctx.timeout, request).await {
            Err(_) => ExecOutcome {
                status: "timeout".into(),
                output: String::new(),
                exit_code: None,
                session_id: None,
                error: Some(format!(
                    "LLM request timed out after {}s",
                    ctx.timeout.as_secs()
                )),
            },
            Ok(Err(err)) => ExecOutcome::failed(format!("LLM request failed: {err}")),
            Ok(Ok((status, body))) => {
                if !status.is_success() {
                    return ExecOutcome::failed(format!(
                        "LLM API returned {status}: {}",
                        truncate_out(&body)
                    ));
                }
                let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let content = parsed
                    .pointer("/choices/0/message/content")
                    .and_then(Value::as_str)
                    .or_else(|| parsed.pointer("/choices/0/text").and_then(Value::as_str))
                    .map(|s| s.to_string());
                match content {
                    Some(text) => ExecOutcome {
                        status: "succeeded".into(),
                        output: truncate_out(&text),
                        exit_code: Some(0),
                        session_id: None,
                        error: None,
                    },
                    None => ExecOutcome {
                        status: "succeeded".into(),
                        output: truncate_out(&body),
                        exit_code: Some(0),
                        session_id: None,
                        error: None,
                    },
                }
            }
        }
    }
}

pub struct OpencodeExecutor {
    pub config: Config,
}

pub const DEFAULT_TELEGRAM_MODEL: &str = "opencode-go/deepseek-v4.1-flash";
pub const DEFAULT_TELEGRAM_EFFORT: &str = "high";

/// OpenCode ACP 스트림 끝에 붙는 하네스 리마인더/메시지 ID 꼬리표를 사용자 응답에서 제거한다.
fn clean_agent_text(raw: &str) -> String {
    const OPEN: &str = "<dcp-system-reminder";
    const CLOSE: &str = "</dcp-system-reminder>";
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        match rest[start..].find(CLOSE) {
            Some(end_rel) => rest = &rest[start + end_rel + CLOSE.len()..],
            None => return trim_message_id_tag(&out),
        }
    }
    out.push_str(rest);
    trim_message_id_tag(&out)
}

fn trim_message_id_tag(s: &str) -> String {
    let t = s.trim_end();
    if let Some(body) = t.strip_suffix('@') {
        if let Some(at) = body.rfind('@') {
            let inner = &body[at + 1..];
            if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
                let before = &body[..at];
                if before.is_empty() || before.ends_with(char::is_whitespace) {
                    return before.trim_end().to_string();
                }
            }
        }
    }
    t.to_string()
}

#[cfg(test)]
mod clean_text_tests {
    use super::clean_agent_text;

    #[test]
    fn strips_dcp_reminder_and_message_id_suffix() {
        let raw = "1 수신 확인했습니다.\n\n<dcp-system-reminder>\nEvaluate...\n</dcp-system-reminder>\n\n@39@";
        assert_eq!(clean_agent_text(raw), "1 수신 확인했습니다.");
        assert_eq!(
            clean_agent_text("중간 <dcp-system-reminder>x</dcp-system-reminder> 끝"),
            "중간  끝"
        );
        assert_eq!(
            clean_agent_text("답변\n\n<dcp-system-reminder>unclosed"),
            "답변"
        );
        assert_eq!(clean_agent_text("hello @someone@x"), "hello @someone@x");
    }
}

#[async_trait]
impl Executor for OpencodeExecutor {
    fn name(&self) -> &'static str {
        "opencode"
    }

    async fn run(&self, ctx: ExecContext) -> ExecOutcome {
        let cwd = match validate_workspace(&self.config, ctx.job.workspace.as_deref()) {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                return ExecOutcome::failed("opencode executor requires a workspace directory")
            }
            Err(err) => return ExecOutcome::failed(err),
        };
        if ctx
            .job
            .options
            .get("acp")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return run_acp(&self.config, &cwd, &ctx).await;
        }
        let args = vec!["run".to_string(), ctx.job.prompt.clone()];
        run_process(&self.config.opencode_bin, &args, Some(&cwd), ctx.timeout).await
    }
}

struct AcpRunner {
    stdin: ChildStdin,
    lines: tokio::io::Lines<BufReader<ChildStdout>>,
    stderr_buf: std::sync::Arc<std::sync::Mutex<String>>,
    progress: Option<mpsc::UnboundedSender<String>>,
    policy: crate::policy::ApprovalPolicy,
    executor: String,
    ask_approved: bool,
    allow_override: bool,
    text: String,
    text_chars: usize,
    last_progress: Option<tokio::time::Instant>,
    next_id: u64,
}

impl AcpRunner {
    async fn send(&mut self, v: &Value) -> Result<(), String> {
        let mut line = v.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("acp stdin write failed: {e}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("acp stdin flush failed: {e}"))
    }

    fn stderr_tail(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    async fn handle_inbound(&mut self, msg: &Value) -> Result<(), String> {
        let method = msg.get("method").and_then(Value::as_str);
        if method == Some("session/update") {
            let update = msg
                .pointer("/params/update")
                .cloned()
                .unwrap_or(Value::Null);
            if update.get("sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk") {
                if let Some(chunk) = update.pointer("/content/text").and_then(Value::as_str) {
                    if !chunk.is_empty() {
                        let remaining = 100_000usize.saturating_sub(self.text_chars);
                        if remaining > 0 {
                            let take: String = chunk.chars().take(remaining).collect();
                            self.text_chars += take.chars().count();
                            self.text.push_str(&take);
                        }
                        if let Some(tx) = &self.progress {
                            let due = self
                                .last_progress
                                .map(|at| at.elapsed() >= std::time::Duration::from_millis(500))
                                .unwrap_or(true);
                            if due {
                                let cleaned = clean_agent_text(&self.text);
                                if !cleaned.trim().is_empty() {
                                    let _ = tx.send(cleaned);
                                    self.last_progress = Some(tokio::time::Instant::now());
                                }
                            }
                        }
                    }
                }
            }
            return Ok(());
        }
        if method.is_some() {
            if let Some(id) = msg.get("id") {
                let result = if method == Some("session/request_permission") {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    let tc = params.get("toolCall").or_else(|| params.get("tool_call"));
                    let tool = tc
                        .and_then(|t| {
                            t.get("kind")
                                .or_else(|| t.get("name"))
                                .or_else(|| t.get("title"))
                                .and_then(Value::as_str)
                        })
                        .or_else(|| params.get("tool").and_then(Value::as_str))
                        .unwrap_or("acp_tool");
                    let action_value = tc
                        .and_then(|t| {
                            t.pointer("/rawInput/command")
                                .or_else(|| t.get("title"))
                                .or_else(|| t.get("rawInput"))
                        })
                        .cloned()
                        .unwrap_or(Value::Null);
                    let action = action_value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| action_value.to_string());
                    let default = if self.allow_override {
                        crate::policy::PolicyDecision::Allow
                    } else {
                        crate::policy::PolicyDecision::Ask
                    };
                    let decision = self.policy.evaluate_with_default(
                        &self.executor,
                        &serde_json::json!({ "tool": tool, "action": action }),
                        default,
                    );
                    let allowed = match decision {
                        crate::policy::PolicyDecision::Allow => true,
                        crate::policy::PolicyDecision::Ask => {
                            self.ask_approved || self.allow_override
                        }
                        crate::policy::PolicyDecision::Deny => false,
                    };
                    if !allowed {
                        tracing::warn!(
                            "[acp] permission denied for tool '{}' action '{}' ({})",
                            tool,
                            action.chars().take(120).collect::<String>(),
                            decision.as_str()
                        );
                        // Never auto-approve tool permissions from an agent.
                        serde_json::json!({ "outcome": { "outcome": "cancelled" } })
                    } else {
                        let opts = msg
                            .pointer("/params/options")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let chosen = opts
                            .iter()
                            .find(|o| {
                                o.get("kind").and_then(Value::as_str) == Some("allow_once")
                                    || o.get("optionId").and_then(Value::as_str)
                                        == Some("allow_once")
                            })
                            .or_else(|| {
                                opts.iter().find(|o| {
                                    o.get("kind")
                                        .and_then(Value::as_str)
                                        .map(|k| k.starts_with("allow"))
                                        .unwrap_or(false)
                                })
                            });
                        match chosen.and_then(|o| o.get("optionId")) {
                            Some(opt_id) => serde_json::json!({
                                "outcome": { "outcome": "selected", "optionId": opt_id }
                            }),
                            None => serde_json::json!({ "outcome": { "outcome": "cancelled" } }),
                        }
                    }
                } else {
                    self.send(&serde_json::json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": { "code": -32601, "message": "unsupported client method" }
                    }))
                    .await?;
                    return Ok(());
                };
                self.send(&serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                    .await?;
            }
        }
        Ok(())
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))
        .await?;
        loop {
            let line = self
                .lines
                .next_line()
                .await
                .map_err(|e| format!("acp stdout read failed: {e}"))?;
            let Some(line) = line else {
                return Err(format!(
                    "opencode acp exited unexpectedly during {method}: {}",
                    self.stderr_tail()
                ));
            };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if msg.get("method").is_none() && msg.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = msg.get("error") {
                    return Err(format!("acp {method} error: {err}"));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            self.handle_inbound(&msg).await?;
        }
    }
}

async fn run_acp(config: &Config, cwd: &Path, ctx: &ExecContext) -> ExecOutcome {
    use tokio::io::AsyncReadExt;

    let mut cmd = Command::new(&config.opencode_bin);
    cmd.arg("acp")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ExecOutcome::failed(format!("failed to spawn {} acp: {e}", config.opencode_bin))
        }
    };
    let Some(stdin) = child.stdin.take() else {
        return ExecOutcome::failed("failed to open acp stdin");
    };
    let Some(stdout) = child.stdout.take() else {
        return ExecOutcome::failed("failed to open acp stdout");
    };
    let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let buf = stderr_buf.clone();
        tokio::spawn(async move {
            let mut tmp = [0u8; 2048];
            loop {
                match stderr.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut g) = buf.lock() {
                            g.push_str(&String::from_utf8_lossy(&tmp[..n]));
                            if g.len() > 4000 {
                                let mut cut = g.len() - 4000;
                                while cut < g.len() && !g.is_char_boundary(cut) {
                                    cut += 1;
                                }
                                g.drain(..cut);
                            }
                        }
                    }
                }
            }
        });
    }

    let model = ctx
        .job
        .options
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            std::env::var("HARNESS_TELEGRAM_MODEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_TELEGRAM_MODEL.to_string());
    let effort = ctx
        .job
        .options
        .get("effort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("HARNESS_TELEGRAM_EFFORT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_TELEGRAM_EFFORT.to_string());
    let prior_session = ctx
        .job
        .options
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let prompt = ctx.job.prompt.clone();
    let cwd_str = cwd.to_string_lossy().to_string();
    // Per-tool ACP permission requests are evaluated against the approval
    // policy; unattended tools fail closed unless explicitly allowed.
    let allow_override = ctx
        .job
        .options
        .get("acp_permission")
        .and_then(Value::as_str)
        .map(|v| matches!(v.to_ascii_lowercase().as_str(), "allow" | "allow_once"))
        .unwrap_or(false);
    let mut current_session_id = prior_session.clone();

    let mut client = AcpRunner {
        stdin,
        lines: BufReader::new(stdout).lines(),
        stderr_buf,
        progress: ctx.progress.clone(),
        policy: crate::policy::ApprovalPolicy::from_json(&config.features.approval_policy_json),
        executor: ctx.job.executor.clone(),
        ask_approved: ctx.job.approved == Some(true),
        allow_override,
        text: String::new(),
        text_chars: 0,
        last_progress: None,
        next_id: 0,
    };

    let work = async {
        client
            .call(
                "initialize",
                serde_json::json!({
                    "protocolVersion": 1,
                    "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false } }
                }),
            )
            .await?;
        let mut resumed = false;
        let mut session_id = prior_session.clone().unwrap_or_default();
        if let Some(prior) = &prior_session {
            if client
                .call(
                    "session/resume",
                    serde_json::json!({
                        "sessionId": prior, "cwd": cwd_str, "mcpServers": []
                    }),
                )
                .await
                .is_ok()
            {
                resumed = true;
            }
        }
        if !resumed {
            let res = client
                .call(
                    "session/new",
                    serde_json::json!({ "cwd": cwd_str, "mcpServers": [] }),
                )
                .await?;
            session_id = res
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| "session/new missing sessionId".to_string())?;
        }
        current_session_id = Some(session_id.clone());
        client
            .call(
                "session/set_config_option",
                serde_json::json!({
                    "sessionId": session_id, "configId": "model", "value": model
                }),
            )
            .await?;
        if effort != "default" {
            if let Err(err) = client
                .call(
                    "session/set_config_option",
                    serde_json::json!({
                        "sessionId": session_id, "configId": "effort", "value": effort
                    }),
                )
                .await
            {
                tracing::warn!("[acp] set effort '{}' failed: {err}", effort);
            }
        }
        let prompt_res = client
            .call(
                "session/prompt",
                serde_json::json!({
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": prompt }]
                }),
            )
            .await?;
        let stop = prompt_res
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        Ok::<(String, String), String>((session_id, stop))
    };

    let result = tokio::time::timeout(ctx.timeout, work).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    let output = truncate_out(&clean_agent_text(&client.text));
    match result {
        Ok(Ok((sid, stop))) if stop == "end_turn" => ExecOutcome {
            status: "succeeded".into(),
            output,
            exit_code: Some(0),
            error: None,
            session_id: Some(sid),
        },
        Ok(Ok((_, stop))) => ExecOutcome {
            status: "failed".into(),
            output,
            exit_code: None,
            error: Some(format!("opencode acp stopped with {stop}")),
            session_id: current_session_id,
        },
        Ok(Err(err)) => ExecOutcome {
            status: "failed".into(),
            output,
            exit_code: None,
            error: Some(err),
            session_id: current_session_id,
        },
        Err(_) => ExecOutcome {
            status: "timeout".into(),
            output,
            exit_code: None,
            error: Some(format!(
                "execution timed out after {}s",
                ctx.timeout.as_secs()
            )),
            session_id: current_session_id,
        },
    }
}

pub struct ClaudeExecutor {
    pub config: Config,
}

#[async_trait]
impl Executor for ClaudeExecutor {
    fn name(&self) -> &'static str {
        "claude"
    }

    async fn run(&self, ctx: ExecContext) -> ExecOutcome {
        let cwd = match validate_workspace(&self.config, ctx.job.workspace.as_deref()) {
            Ok(dir) => dir,
            Err(err) => return ExecOutcome::failed(err),
        };
        let args = vec!["-p".to_string(), ctx.job.prompt.clone()];
        run_process(&self.config.claude_bin, &args, cwd.as_deref(), ctx.timeout).await
    }
}

pub struct ComputeUseExecutor {
    pub config: Config,
}

fn opt_bool(options: &Value, key: &str) -> bool {
    options.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub fn compute_requires_approval(options: &Value) -> bool {
    opt_bool(options, "host_mounts") || opt_bool(options, "external_side_effects")
}

#[async_trait]
impl Executor for ComputeUseExecutor {
    fn name(&self) -> &'static str {
        "compute-use"
    }

    async fn run(&self, ctx: ExecContext) -> ExecOutcome {
        let Some(image) = self.config.compute_image.clone() else {
            return ExecOutcome::failed("compute-use not configured: set HARNESS_COMPUTE_IMAGE");
        };
        let approved = ctx.job.approved == Some(true);
        let mut args: Vec<String> =
            vec!["run".into(), "--rm".into(), "-i".into(), "--network".into()];
        let network = if approved {
            ctx.job
                .options
                .get("network")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .unwrap_or(&self.config.compute_network)
                .to_string()
        } else {
            self.config.compute_network.clone()
        };
        args.push(network);
        let cwd = if opt_bool(&ctx.job.options, "host_mounts") {
            if !approved {
                return ExecOutcome::failed("host_mounts requires approval");
            }
            match validate_workspace(&self.config, ctx.job.workspace.as_deref()) {
                Ok(Some(dir)) => {
                    args.push("-v".into());
                    args.push(format!("{}:/workspace:rw", dir.display()));
                    args.push("-w".into());
                    args.push("/workspace".into());
                    Some(dir)
                }
                Ok(None) => {
                    return ExecOutcome::failed("host_mounts requires a workspace directory")
                }
                Err(err) => return ExecOutcome::failed(err),
            }
        } else {
            None
        };
        args.push(image);
        args.push(ctx.job.prompt.clone());
        run_process(
            &self.config.compute_runtime,
            &args,
            cwd.as_deref(),
            ctx.timeout,
        )
        .await
    }
}
