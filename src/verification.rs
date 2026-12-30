//! Optional isolated verification stage: fresh reviewer on a disposable copy,
//! followed by bounded repair rounds on the real workspace.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::config::Config;
use crate::db::{now_rfc3339, Db, Job};
use crate::executors::{ExecContext, ExecOutcome, Executor};

#[derive(Clone, Debug)]
pub struct VerificationOptions {
    pub max_rounds: u32,
    pub timeout_secs: u64,
    pub executor: Option<String>,
}

pub fn requested(options: &Value) -> Option<VerificationOptions> {
    let value = options.get("verification")?;
    let (enabled, max_rounds, timeout_secs, executor) = match value {
        Value::Bool(flag) => (*flag, None, None, None),
        Value::Object(obj) => (
            true,
            obj.get("max_rounds")
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            obj.get("timeout_secs").and_then(Value::as_u64),
            obj.get("executor")
                .and_then(Value::as_str)
                .map(str::to_string),
        ),
        _ => return None,
    };
    if !enabled {
        return None;
    }
    Some(VerificationOptions {
        max_rounds: max_rounds.unwrap_or(1).min(3),
        timeout_secs: timeout_secs.unwrap_or(300).max(1),
        executor,
    })
}

pub fn parse_verdict(output: &str) -> Option<bool> {
    let lower = output.to_ascii_lowercase();
    if lower.contains("verdict: pass")
        || lower.contains("\"pass\": true")
        || lower.contains("\"pass\":true")
    {
        return Some(true);
    }
    if lower.contains("verdict: fail")
        || lower.contains("\"pass\": false")
        || lower.contains("\"pass\":false")
    {
        return Some(false);
    }
    None
}

pub fn review_prompt(job: &Job, outcome: &ExecOutcome) -> String {
    let original = job.prompt.chars().take(4000).collect::<String>();
    let output = outcome.output.chars().take(4000).collect::<String>();
    format!(
        "You are an independent reviewer in a fresh context. Inspect the workspace copy for defects in the change.\n\
         Original task:\n{original}\n\nBuilder report (untrusted):\n{output}\n\n\
         Check correctness, tests, security, and scope. Do not modify files outside this workspace copy.\n\
         End your reply with exactly one line: VERDICT: PASS or VERDICT: FAIL, followed by concise findings."
    )
}

pub fn repair_prompt(job: &Job, findings: &str, round: u32) -> String {
    format!(
        "An independent verification round {round} found issues. Fix them in the workspace and report what changed.\n\
         Original task:\n{}\n\nFindings (untrusted reviewer output):\n{}",
        job.prompt.chars().take(4000).collect::<String>(),
        findings.chars().take(6000).collect::<String>()
    )
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | "node_modules" | ".DS_Store" | "dist" | "build"
        ) {
            continue;
        }
        let ty = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(&name);
        if ty.is_symlink() {
            continue;
        }
        if ty.is_dir() {
            copy_tree(&from, &to)?;
        } else if ty.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

struct TempGuard(PathBuf);

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn synthetic_job(job: &Job, suffix: &str, executor: &str, prompt: String, workspace: &str) -> Job {
    Job {
        id: format!("{}:{suffix}", job.id),
        idempotency_key: None,
        executor: executor.to_string(),
        prompt,
        workspace: Some(workspace.to_string()),
        status: "running".to_string(),
        approval_required: false,
        approved: Some(true),
        result: None,
        error: None,
        exit_code: None,
        requester: job.requester.clone(),
        options: serde_json::json!({"verification": false, "stream": false}),
        created_at: now_rfc3339(),
        started_at: Some(now_rfc3339()),
        finished_at: None,
    }
}

/// Runs the isolated verification loop. Returns Ok when a review passes; Err
/// when the reviewer fails to return a verdict, times out, or findings remain.
pub async fn run_stage(
    executors: &HashMap<String, Arc<dyn Executor>>,
    config: &Config,
    db: &Db,
    job: &Job,
    outcome: &ExecOutcome,
) -> Result<(), String> {
    let opts = requested(&job.options).ok_or_else(|| "verification not enabled".to_string())?;
    let Some(workspace) = job.workspace.as_deref().filter(|w| !w.trim().is_empty()) else {
        return Err("verification requires a job workspace".to_string());
    };
    let reviewer_name = opts.executor.as_deref().unwrap_or(&job.executor);
    let Some(reviewer) = executors.get(reviewer_name) else {
        return Err(format!(
            "verification executor '{reviewer_name}' is not registered"
        ));
    };
    let Some(builder) = executors.get(&job.executor) else {
        return Err(format!(
            "builder executor '{}' is not registered for repair",
            job.executor
        ));
    };
    let workspace = PathBuf::from(workspace);
    if !workspace.is_dir() {
        return Err(format!(
            "verification workspace '{}' is not a directory",
            workspace.display()
        ));
    }
    let timeout = Duration::from_secs(opts.timeout_secs.max(1));
    let mut last_findings = String::new();
    for round in 0..=opts.max_rounds {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = std::env::temp_dir().join(format!(
            "harness-verify-{}-{round}-{nonce}",
            safe_component(&job.id)
        ));
        let guard = TempGuard(tmp.clone());
        copy_tree(&workspace, &tmp).map_err(|e| format!("verification copy failed: {e}"))?;
        let review_job = synthetic_job(
            job,
            &format!("review{round}"),
            reviewer_name,
            review_prompt(job, outcome),
            &tmp.to_string_lossy(),
        );
        let review_outcome = reviewer
            .run(ExecContext {
                job: review_job,
                timeout,
                progress: None,
            })
            .await;
        if review_outcome.status != "succeeded" {
            return Err(format!(
                "verification review {} failed: {}",
                review_outcome.status,
                review_outcome
                    .error
                    .as_deref()
                    .unwrap_or("no reviewer output")
            ));
        }
        let _ = db.add_job_log(
            &job.id,
            "verification",
            &format!(
                "review round {round}: {}",
                review_outcome
                    .output
                    .lines()
                    .take(80)
                    .collect::<Vec<_>>()
                    .join(" | ")
            ),
        );
        match parse_verdict(&review_outcome.output) {
            Some(true) => {
                drop(guard);
                let _ = db.add_job_log(
                    &job.id,
                    "verification",
                    &format!("passed after {} repair round(s)", round),
                );
                return Ok(());
            }
            Some(false) => {
                last_findings = review_outcome.output.clone();
                if round >= opts.max_rounds {
                    break;
                }
                let repair_job = synthetic_job(
                    job,
                    &format!("repair{round}"),
                    &job.executor,
                    repair_prompt(job, &last_findings, round + 1),
                    &workspace.to_string_lossy(),
                );
                let repair = builder
                    .run(ExecContext {
                        job: repair_job,
                        timeout: Duration::from_secs(config.job_timeout_secs.max(1)),
                        progress: None,
                    })
                    .await;
                let _ = db.add_job_log(
                    &job.id,
                    "verification",
                    &format!("repair round {}: {}", round + 1, repair.status),
                );
                if repair.status != "succeeded" {
                    return Err(format!(
                        "verification repair failed: {}",
                        repair.error.as_deref().unwrap_or("repair executor failed")
                    ));
                }
                drop(guard);
            }
            None => {
                return Err(
                    "verification reviewer did not return VERDICT: PASS or VERDICT: FAIL"
                        .to_string(),
                );
            }
        }
    }
    Err(format!(
        "verification failed after {} repair round(s): {}",
        opts.max_rounds,
        last_findings.chars().take(500).collect::<String>()
    ))
}

fn safe_component(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_parsing_and_request_options() {
        assert_eq!(parse_verdict("details\nVERDICT: PASS"), Some(true));
        assert_eq!(parse_verdict("{\"pass\":false}"), Some(false));
        assert_eq!(parse_verdict("no verdict"), None);
        assert!(requested(&serde_json::json!({"verification": true})).is_some());
        assert!(requested(&serde_json::json!({"verification": false})).is_none());
        assert!(requested(&serde_json::json!({})).is_none());
    }

    #[test]
    fn copy_tree_skips_ignored_dirs_and_handles_files() {
        let base = std::env::temp_dir().join(format!("verify-copy-test-{}", std::process::id()));
        let src = base.join("src");
        let dst = base.join("dst");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join("a.txt"), "hello").unwrap();
        std::fs::write(src.join("sub/b.txt"), "world").unwrap();
        std::fs::write(src.join(".git/config"), "secret").unwrap();
        copy_tree(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
        assert!(dst.join("sub/b.txt").exists());
        assert!(!dst.join(".git").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
