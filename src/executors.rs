use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::process::Command;

use crate::config::Config;
use crate::db::Job;

#[derive(Clone, Debug)]
pub struct ExecContext {
    pub job: Job,
    pub timeout: Duration,
}

#[derive(Clone, Debug)]
pub struct ExecOutcome {
    pub status: String,
    pub output: String,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

impl ExecOutcome {
    pub fn failed(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        Self {
            status: "failed".to_string(),
            output: String::new(),
            exit_code: None,
            error: Some(msg),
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

pub fn validate_workspace(config: &Config, workspace: Option<&str>) -> Result<Option<PathBuf>, String> {
    let Some(raw) = workspace.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let path = PathBuf::from(raw);
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("workspace '{raw}' is not accessible: {e}"))?;
    if !canonical.is_dir() {
        return Err(format!("workspace '{raw}' is not a directory"));
    }
    if !config.workspace_roots.is_empty() {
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
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let mut combined = stdout;
            if !stderr.trim().is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&stderr);
            }
            let combined = truncate_out(&combined);
            let code = out.status.code();
            if out.status.success() {
                ExecOutcome {
                    status: "succeeded".into(),
                    output: combined,
                    exit_code: code,
                    error: None,
                }
            } else {
                ExecOutcome {
                    status: "failed".into(),
                    output: combined,
                    exit_code: code,
                    error: Some(format!("process exited with {:?}", out.status.code())),
                }
            }
        }
        Ok(Err(err)) => ExecOutcome::failed(format!("failed to spawn {bin}: {err}")),
        Err(_) => ExecOutcome {
            status: "timeout".into(),
            output: String::new(),
            exit_code: None,
            error: Some(format!("execution timed out after {}s", timeout.as_secs())),
        },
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
        match tokio::time::timeout(ctx.timeout, req.send()).await {
            Err(_) => ExecOutcome {
                status: "timeout".into(),
                output: String::new(),
                exit_code: None,
                error: Some(format!(
                    "LLM request timed out after {}s",
                    ctx.timeout.as_secs()
                )),
            },
            Ok(Err(err)) => ExecOutcome::failed(format!("LLM request failed: {err}")),
            Ok(Ok(resp)) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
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
                        error: None,
                    },
                    None => ExecOutcome {
                        status: "succeeded".into(),
                        output: truncate_out(&body),
                        exit_code: Some(0),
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

#[async_trait]
impl Executor for OpencodeExecutor {
    fn name(&self) -> &'static str {
        "opencode"
    }

    async fn run(&self, ctx: ExecContext) -> ExecOutcome {
        let cwd = match validate_workspace(&self.config, ctx.job.workspace.as_deref()) {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                return ExecOutcome::failed(
                    "opencode executor requires a workspace directory",
                )
            }
            Err(err) => return ExecOutcome::failed(err),
        };
        let args = vec!["run".to_string(), ctx.job.prompt.clone()];
        run_process(&self.config.opencode_bin, &args, Some(&cwd), ctx.timeout).await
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
            return ExecOutcome::failed(
                "compute-use not configured: set HARNESS_COMPUTE_IMAGE",
            );
        };
        let approved = ctx.job.approved == Some(true);
        let mut args: Vec<String> = vec![
            "run".into(),
            "--rm".into(),
            "-i".into(),
            "--network".into(),
        ];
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
