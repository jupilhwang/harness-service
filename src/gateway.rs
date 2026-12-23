use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;

use crate::config::Config;
use crate::db::{now_rfc3339, Db, Job};
use crate::executors::{
    compute_requires_approval, validate_workspace, ClaudeExecutor, ComputeUseExecutor, ExecContext,
    ExecOutcome, Executor, LlmExecutor, OpencodeExecutor,
};
use crate::notify::{notify_job_terminal, TelegramClient};

static JOB_SEQ: AtomicU64 = AtomicU64::new(1);

const EXECUTORS: [&str; 4] = ["llm", "opencode", "claude", "compute-use"];

pub type GwResult<T> = Result<T, (u16, String)>;

fn internal(err: impl std::fmt::Display) -> (u16, String) {
    (500, format!("internal error: {err}"))
}

#[derive(Deserialize, Debug, Clone)]
pub struct CreateExecutionRequest {
    pub prompt: String,
    #[serde(default)]
    pub executor: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub requester: Option<String>,
    #[serde(default)]
    pub options: Value,
}

pub struct Gateway {
    config: Config,
    db: Db,
    telegram: Option<Arc<TelegramClient>>,
    executors: HashMap<String, Arc<dyn Executor>>,
    sem: Arc<Semaphore>,
    running: Arc<Mutex<HashMap<String, AbortHandle>>>,
}

impl Gateway {
    pub fn new(config: Config, db: Db, telegram: Option<Arc<TelegramClient>>) -> Self {
        let mut executors: HashMap<String, Arc<dyn Executor>> = HashMap::new();
        executors.insert(
            "llm".into(),
            Arc::new(LlmExecutor {
                config: config.clone(),
            }),
        );
        executors.insert(
            "opencode".into(),
            Arc::new(OpencodeExecutor {
                config: config.clone(),
            }),
        );
        executors.insert(
            "claude".into(),
            Arc::new(ClaudeExecutor {
                config: config.clone(),
            }),
        );
        executors.insert(
            "compute-use".into(),
            Arc::new(ComputeUseExecutor {
                config: config.clone(),
            }),
        );
        let sem = Arc::new(Semaphore::new(config.max_concurrency.max(1)));
        Self {
            config,
            db,
            telegram,
            executors,
            sem,
            running: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn executor_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.executors.keys().cloned().collect();
        names.sort();
        names
    }

    pub async fn submit(&self, req: CreateExecutionRequest) -> GwResult<Job> {
        let prompt = req.prompt.trim().to_string();
        if prompt.is_empty() {
            return Err((400, "prompt must not be empty".into()));
        }
        let workspace = req
            .workspace
            .clone()
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty());
        if workspace.is_some() {
            validate_workspace(&self.config, workspace.as_deref()).map_err(|e| (400, e))?;
        }
        let executor = match req.executor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                let name = name.to_ascii_lowercase();
                if !EXECUTORS.contains(&name.as_str()) {
                    return Err((
                        400,
                        format!("unknown executor '{name}', expected one of {}", EXECUTORS.join("|")),
                    ));
                }
                name
            }
            None => {
                if workspace.is_some() {
                    "opencode".to_string()
                } else {
                    "llm".to_string()
                }
            }
        };
        let idempotency_key = req
            .idempotency_key
            .clone()
            .filter(|k| !k.trim().is_empty());
        if let Some(key) = &idempotency_key {
            if let Some(existing) = self
                .db
                .find_job_by_idempotency(key)
                .map_err(internal)?
            {
                return Ok(existing);
            }
        }
        let options = if req.options.is_null() {
            serde_json::json!({})
        } else {
            req.options.clone()
        };
        let approval_required =
            executor == "compute-use" && compute_requires_approval(&options);
        let now = now_rfc3339();
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let id = format!(
            "job_{}_{}",
            millis,
            JOB_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let status = if approval_required {
            "waiting_approval"
        } else {
            "queued"
        };
        let job = Job {
            id: id.clone(),
            idempotency_key: idempotency_key.clone(),
            executor,
            prompt,
            workspace,
            status: status.to_string(),
            approval_required,
            approved: None,
            result: None,
            error: None,
            exit_code: None,
            requester: req.requester.clone(),
            options,
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        if let Err(err) = self.db.insert_job(&job) {
            // unique race on idempotency key: return the winner
            if let Some(key) = &idempotency_key {
                if let Ok(Some(existing)) = self.db.find_job_by_idempotency(key) {
                    return Ok(existing);
                }
            }
            return Err(internal(err));
        }
        if status == "queued" {
            self.spawn_job(id);
            // reload to reflect queued state (status already queued)
            if let Ok(Some(job)) = self.db.get_job(&job.id) {
                return Ok(job);
            }
        }
        Ok(job)
    }

    fn spawn_job(&self, job_id: String) {
        let db = self.db.clone();
        let config = self.config.clone();
        let telegram = self.telegram.clone();
        let executors = self
            .executors
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<HashMap<_, _>>();
        let sem = self.sem.clone();
        let running = self.running.clone();
        let handle_key = job_id.clone();
        let handle = tokio::spawn(async move {
            run_job(db, config, telegram, executors, sem, running.clone(), job_id).await;
        });
        let abort = handle.abort_handle();
        self.running.lock().unwrap().insert(handle_key, abort);
    }

    pub fn get_job(&self, id: &str) -> GwResult<Job> {
        self.db
            .get_job(id)
            .map_err(internal)?
            .ok_or((404, format!("job '{id}' not found")))
    }

    pub fn job_with_logs(&self, id: &str) -> GwResult<Value> {
        let job = self.get_job(id)?;
        let logs = self.db.job_logs(id).map_err(internal)?;
        Ok(serde_json::json!({ "job": job, "logs": logs }))
    }

    pub fn list_jobs(&self, limit: usize) -> GwResult<Vec<Job>> {
        self.db.list_jobs(limit.min(500)).map_err(internal)
    }

    pub fn cancel_job(&self, id: &str) -> GwResult<Job> {
        let job = self.get_job(id)?;
        match job.status.as_str() {
            "succeeded" | "failed" | "cancelled" | "rejected" | "timeout" => {
                return Err((409, format!("job '{id}' is already {}", job.status)));
            }
            "running" => {
                if let Some(handle) = self.running.lock().unwrap().remove(id) {
                    handle.abort();
                }
                self.db
                    .finish_job(id, "cancelled", None, Some("cancelled by request"), None)
                    .map_err(internal)?;
            }
            _ => {
                self.db
                    .finish_job(id, "cancelled", None, Some("cancelled by request"), None)
                    .map_err(internal)?;
            }
        }
        self.get_job(id)
    }

    pub fn approve_job(&self, id: &str, approve: bool) -> GwResult<Job> {
        let job = self.get_job(id)?;
        if job.status != "waiting_approval" {
            return Err((
                409,
                format!("job '{id}' is {} and not waiting for approval", job.status),
            ));
        }
        if approve {
            self.db.set_job_approval(id, true).map_err(internal)?;
            self.db.set_job_status(id, "queued").map_err(internal)?;
            self.spawn_job(id.to_string());
        } else {
            self.db.set_job_approval(id, false).map_err(internal)?;
            self.db
                .finish_job(id, "rejected", None, Some("rejected by approver"), None)
                .map_err(internal)?;
        }
        self.get_job(id)
    }
}

async fn run_job(
    db: Db,
    config: Config,
    telegram: Option<Arc<TelegramClient>>,
    executors: HashMap<String, Arc<dyn Executor>>,
    sem: Arc<Semaphore>,
    running: Arc<Mutex<HashMap<String, AbortHandle>>>,
    job_id: String,
) {
    let _permit = match sem.acquire_owned().await {
        Ok(p) => p,
        Err(_) => return,
    };
    let cleanup = |running: &Arc<Mutex<HashMap<String, AbortHandle>>>| {
        running.lock().unwrap().remove(&job_id);
    };
    let Some(job) = db.get_job(&job_id).ok().flatten() else {
        cleanup(&running);
        return;
    };
    if job.status != "queued" {
        cleanup(&running);
        return;
    }
    let _ = db.mark_job_running(&job_id);
    let timeout = Duration::from_secs(config.job_timeout_secs.max(1));
    let outcome = match executors.get(&job.executor) {
        Some(executor) => {
            executor
                .run(ExecContext {
                    job: job.clone(),
                    timeout,
                })
                .await
        }
        None => ExecOutcome::failed(format!("executor '{}' is not registered", job.executor)),
    };
    if let Some(output) = Some(outcome.output.as_str()).filter(|o| !o.trim().is_empty()) {
        for line in output.lines().take(400) {
            let _ = db.add_job_log(&job_id, "output", line);
        }
    }
    // Do not overwrite a cancellation that arrived while the job was running.
    if let Ok(Some(current)) = db.get_job(&job_id) {
        if current.status == "cancelled" {
            cleanup(&running);
            return;
        }
    }
    let result = if outcome.output.trim().is_empty() {
        None
    } else {
        Some(outcome.output.as_str())
    };
    let _ = db.finish_job(
        &job_id,
        &outcome.status,
        result,
        outcome.error.as_deref(),
        outcome.exit_code,
    );
    if let Ok(Some(finished)) = db.get_job(&job_id) {
        notify_job_terminal(&db, telegram.as_ref(), &finished).await;
    }
    cleanup(&running);
}
