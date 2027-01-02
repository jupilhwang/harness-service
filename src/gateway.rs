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
use crate::engine;
use crate::executors::{
    compute_requires_approval, validate_workspace, ClaudeExecutor, ComputeUseExecutor, ExecContext,
    ExecOutcome, Executor, LlmExecutor, OpencodeExecutor,
};
use crate::notify::{notify_job_terminal, parse_tg_requester, TelegramClient};

static CHAT_LOCKS: std::sync::OnceLock<
    std::sync::Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::OnceLock::new();

fn chat_lock(chat_id: i64) -> Arc<tokio::sync::Mutex<()>> {
    let map = CHAT_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap();
    guard
        .entry(chat_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn tail_chars(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let start = chars.len().saturating_sub(max);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..]);
    out
}

#[derive(Clone, Copy, PartialEq)]
enum TgLiveMode {
    RichDraft,
    PlainDraft,
    Edit,
}

pub fn draft_id_for_job(job_id: &str) -> i64 {
    let mut hash: u64 = 1469598103934665603;
    for byte in job_id.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    ((hash & 0x7fff_ffff_ffff_ffff) as i64).max(1)
}

async fn update_plain_live(
    tg: &TelegramClient,
    chat_id: i64,
    msg_id: &mut Option<i64>,
    text: &str,
) -> Result<(), String> {
    match *msg_id {
        Some(mid) => tg.edit_message(chat_id, mid, text).await,
        None => tg.send_message_id(chat_id, text).await.map(|id| {
            *msg_id = Some(id);
        }),
    }
}

fn spawn_telegram_streamer(
    db: Db,
    tg: Arc<TelegramClient>,
    chat_id: i64,
    job_id: String,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<String>,
) -> tokio::task::JoinHandle<bool> {
    let draft_id = draft_id_for_job(&job_id);
    tokio::spawn(async move {
        let mut text = String::new();
        let mut msg_id: Option<i64> = None;
        let mut live_mode = TgLiveMode::RichDraft;
        let mut last_flush = tokio::time::Instant::now() - Duration::from_secs(5);
        let mut last_logged_len = 0usize;
        let mut dirty = false;

        loop {
            tokio::select! {
                ev = rx.recv() => {
                    match ev {
                        Some(snapshot) => {
                            if snapshot.len() <= 200_000 {
                                text = snapshot;
                                dirty = true;
                            }
                        }
                        None => break,
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(400)) => {}
            }
            if dirty && last_flush.elapsed() >= Duration::from_millis(1200) {
                dirty = false;
                last_flush = tokio::time::Instant::now();
                if !text.trim().is_empty() {
                    let preview = tail_chars(&text, 3600);
                    let res = match live_mode {
                        TgLiveMode::RichDraft => {
                            match tg
                                .send_rich_message_draft(chat_id, draft_id, &preview, true)
                                .await
                            {
                                Ok(()) => Ok(()),
                                Err(err) => {
                                    tracing::warn!(
                                        "[telegram-stream] rich draft failed, falling back: {err}"
                                    );
                                    live_mode = TgLiveMode::PlainDraft;
                                    tg.send_message_draft(chat_id, draft_id, &preview, true)
                                        .await
                                }
                            }
                        }
                        TgLiveMode::PlainDraft => {
                            match tg
                                .send_message_draft(chat_id, draft_id, &preview, true)
                                .await
                            {
                                Ok(()) => Ok(()),
                                Err(err) => {
                                    tracing::warn!(
                                        "[telegram-stream] draft failed, falling back to message edits: {err}"
                                    );
                                    live_mode = TgLiveMode::Edit;
                                    update_plain_live(&tg, chat_id, &mut msg_id, &preview).await
                                }
                            }
                        }
                        TgLiveMode::Edit => {
                            update_plain_live(&tg, chat_id, &mut msg_id, &preview).await
                        }
                    };
                    if let Err(err) = res {
                        tracing::warn!("[telegram-stream] live update failed: {err}");
                    }
                    if text.len() >= last_logged_len + 2000 {
                        last_logged_len = text.len();
                        let _ = db.add_job_log(&job_id, "live", &preview);
                    }
                }
            }
        }

        if text.trim().is_empty() {
            return false;
        }
        if db
            .get_job(&job_id)
            .ok()
            .flatten()
            .map(|job| job.status == "cancelled")
            .unwrap_or(false)
        {
            return false;
        }
        let mut ok = true;
        if let Some(mid) = msg_id {
            let res = if text.chars().count() <= 32_000 {
                tg.edit_rich_message(chat_id, mid, &text, None).await
            } else {
                Err("response exceeds rich message limit".to_string())
            };
            if let Err(err) = res {
                tracing::warn!("[telegram-stream] final rich edit failed: {err}");
                let chars: Vec<char> = text.chars().collect();
                let first: String = chars.iter().take(3800).collect();
                if let Err(err) = tg.edit_message(chat_id, mid, &first).await {
                    tracing::warn!("[telegram-stream] final edit failed: {err}");
                    if tg.send_message(chat_id, &first).await.is_err() {
                        ok = false;
                    }
                }
                if chars.len() > 3800 {
                    let rest: String = chars[3800..].iter().collect();
                    if let Err(err) = tg.send_message(chat_id, &rest).await {
                        tracing::warn!("[telegram-stream] overflow send failed: {err}");
                        ok = false;
                    }
                }
            }
        } else if let Err(err) = tg.send_rich_message(chat_id, &text, None).await {
            tracing::warn!(
                "[telegram-stream] final rich send failed, falling back to plain: {err}"
            );
            if tg.send_message(chat_id, &text).await.is_err() {
                ok = false;
            }
        }
        ok
    })
}
use crate::openkb::OpenKb;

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
    openkb: Arc<dyn OpenKb>,
    executors: HashMap<String, Arc<dyn Executor>>,
    sem: Arc<Semaphore>,
    running: Arc<Mutex<HashMap<String, AbortHandle>>>,
}

impl Gateway {
    pub fn new(
        config: Config,
        db: Db,
        telegram: Option<Arc<TelegramClient>>,
        openkb: Arc<dyn OpenKb>,
    ) -> Self {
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
            openkb,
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
        let executor = match req
            .executor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(name) => {
                let name = name.to_ascii_lowercase();
                if !EXECUTORS.contains(&name.as_str()) {
                    return Err((
                        400,
                        format!(
                            "unknown executor '{name}', expected one of {}",
                            EXECUTORS.join("|")
                        ),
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
        if workspace.is_none() && matches!(executor.as_str(), "opencode" | "claude") {
            return Err((
                400,
                format!("workspace is required for executor '{executor}'"),
            ));
        }
        let idempotency_key = req.idempotency_key.clone().filter(|k| !k.trim().is_empty());
        if let Some(key) = &idempotency_key {
            if let Some(existing) = self.db.find_job_by_idempotency(key).map_err(internal)? {
                return Ok(existing);
            }
        }
        let mut options = if req.options.is_null() {
            serde_json::json!({})
        } else {
            req.options.clone()
        };
        let durable = options
            .get("durable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if durable && options.get("max_attempts").is_none() {
            if let Some(obj) = options.as_object_mut() {
                obj.insert(
                    "max_attempts".to_string(),
                    Value::from(self.config.features.default_max_attempts.max(1)),
                );
            }
        }
        let max_attempts = options
            .get("max_attempts")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .clamp(1, 100) as u32;
        if let Some(trial_val) = options.get("trial_id") {
            let trial_id = trial_val
                .as_u64()
                .or_else(|| {
                    trial_val
                        .as_str()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                })
                .ok_or_else(|| {
                    (
                        400,
                        "options.trial_id must be a positive integer".to_string(),
                    )
                })?;
            let requested = options.get("trial_variant").and_then(Value::as_str);
            let (variant, trial_model) =
                crate::trials::assign_variant(&self.db, trial_id, requested)
                    .map_err(|e| (400, e))?;
            if let Some(obj) = options.as_object_mut() {
                obj.entry("trial_variant".to_string())
                    .or_insert_with(|| Value::from(variant));
                if let Some(model) = trial_model {
                    if obj.get("model").map(|v| v.is_null()).unwrap_or(true) {
                        obj.insert("model".to_string(), Value::from(model));
                    }
                }
            }
        }
        let policy =
            crate::policy::ApprovalPolicy::from_json(&self.config.features.approval_policy_json);
        let decision = policy.evaluate(&executor, &options);
        if decision == crate::policy::PolicyDecision::Deny {
            return Err((403, format!("policy denied executor '{executor}'")));
        }
        let approval_required = decision == crate::policy::PolicyDecision::Ask
            || (executor == "compute-use" && compute_requires_approval(&options));
        let now = now_rfc3339();
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let id = format!("job_{}_{}", millis, JOB_SEQ.fetch_add(1, Ordering::Relaxed));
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
        self.db
            .configure_job_durability(&job.id, durable, max_attempts)
            .map_err(internal)?;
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
        let openkb = self.openkb.clone();
        let executors = self
            .executors
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<HashMap<_, _>>();
        let sem = self.sem.clone();
        let running = self.running.clone();
        let handle_key = job_id.clone();
        let handle = tokio::spawn(async move {
            run_job(
                db,
                config,
                telegram,
                openkb,
                executors,
                sem,
                running.clone(),
                job_id,
            )
            .await;
        });
        let abort = handle.abort_handle();
        self.running
            .lock()
            .unwrap()
            .insert(handle_key.clone(), abort);
        // A fast job can finish before its handle is inserted; remove stale handle.
        if let Ok(Some(job)) = self.db.get_job(&handle_key) {
            if !matches!(job.status.as_str(), "queued" | "running") {
                self.running.lock().unwrap().remove(&handle_key);
            }
        }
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
                let changed = self
                    .db
                    .finish_job(id, "cancelled", None, Some("cancelled by request"), None)
                    .map_err(internal)?;
                if !changed {
                    return Err((409, format!("job '{id}' is no longer cancellable")));
                }
                if let Some(handle) = self.running.lock().unwrap().remove(id) {
                    handle.abort();
                }
            }
            _ => {
                let changed = self
                    .db
                    .finish_job(id, "cancelled", None, Some("cancelled by request"), None)
                    .map_err(internal)?;
                if !changed {
                    return Err((409, format!("job '{id}' is no longer cancellable")));
                }
            }
        }
        self.get_job(id)
    }

    /// 이전 프로세스 종료로 running/queued에 남은 Telegram 작업을 다시 실행한다.
    pub fn recover_unfinished_telegram_jobs(&self) -> usize {
        let Ok(mut jobs) = self.db.list_jobs(500) else {
            return 0;
        };
        jobs.reverse(); // list_jobs는 최신순이므로 생성 순서대로 스폰
        let mut recovered = 0;
        for job in jobs {
            let is_tg = job
                .requester
                .as_deref()
                .map(|r| r.starts_with("tg:"))
                .unwrap_or(false);
            if !is_tg || (job.status != "queued" && job.status != "running") {
                continue;
            }
            if job.status == "running" {
                if job.options.get("durable").and_then(Value::as_bool) == Some(true) {
                    let max_attempts = job
                        .options
                        .get("max_attempts")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.config.features.default_max_attempts as u64)
                        .clamp(1, 100);
                    let attempts = self.db.job_attempts(&job.id).unwrap_or(0) as u64;
                    if attempts + 1 < max_attempts {
                        let delay = self.config.features.retry_backoff_secs;
                        let next_at = (chrono::Utc::now()
                            + chrono::Duration::seconds(delay as i64))
                        .to_rfc3339();
                        if self
                            .db
                            .schedule_job_retry(
                                &job.id,
                                Some("interrupted by service restart; retry scheduled"),
                                &next_at,
                            )
                            .unwrap_or(false)
                        {
                            self.spawn_job(job.id);
                            recovered += 1;
                            continue;
                        }
                    }
                }
                let _ = self.db.finish_job(
                    &job.id,
                    "interrupted",
                    None,
                    Some("interrupted by service restart"),
                    None,
                );
                continue;
            }
            self.spawn_job(job.id);
            recovered += 1;
        }
        recovered
    }

    /// Requeue durable jobs whose retry delay has elapsed.
    pub fn resume_due_jobs(&self) -> usize {
        let now = crate::db::now_rfc3339();
        let Ok(jobs) = self.db.list_due_durable_jobs(&now) else {
            return 0;
        };
        let ids: Vec<String> = {
            let running = self.running.lock().unwrap();
            jobs.into_iter()
                .filter(|job| !running.contains_key(&job.id))
                .map(|job| job.id)
                .collect()
        };
        let mut resumed = 0;
        for id in ids {
            self.spawn_job(id);
            resumed += 1;
        }
        resumed
    }

    pub fn approve_job(&self, id: &str, approve: bool) -> GwResult<Job> {
        let job = self.get_job(id)?;
        if job.status != "waiting_approval" {
            return Err((
                409,
                format!("job '{id}' is {} and not waiting for approval", job.status),
            ));
        }
        if !self.db.approve_waiting_job(id, approve).map_err(internal)? {
            return Err((409, format!("job '{id}' approval state changed")));
        }
        if approve {
            self.spawn_job(id.to_string());
        }
        self.get_job(id)
    }
}

async fn run_job(
    db: Db,
    config: Config,
    telegram: Option<Arc<TelegramClient>>,
    openkb: Arc<dyn OpenKb>,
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
    // 같은 Telegram chat에서 동시에 같은 OpenCode 세션을 재개하지 않도록 직렬화한다.
    let tg_chat_id = parse_tg_requester(job.requester.as_deref());
    let _chat_guard = match tg_chat_id {
        Some(cid) => Some(chat_lock(cid).lock_owned().await),
        None => None,
    };
    if let Ok(Some(current)) = db.get_job(&job_id) {
        if current.status != "queued" {
            cleanup(&running);
            return;
        }
    }
    if !db.mark_job_running(&job_id).unwrap_or(false) {
        cleanup(&running);
        return;
    }
    let project = engine::project_for_job(&job);
    let mut recall_injection: Option<String> = None;
    match engine::recall_with_context(
        &db,
        &config,
        &openkb,
        "before_task",
        project.as_deref(),
        Some(&job.prompt),
    )
    .await
    {
        Ok(value) => {
            let summary = value
                .pointer("/packet/truth")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "{}".to_string());
            let labels = engine::recall_labels(&value);
            if !labels.is_empty() {
                engine::record_recall_delivery(&db, &job_id, &labels);
                recall_injection = Some(engine::render_recall_prompt(
                    &value,
                    config.recall_max_chars.min(12_000),
                ));
            }
            let _ = db.add_job_log(
                &job_id,
                "context",
                &format!("before_task recall: {summary}"),
            );
        }
        Err(err) => {
            let _ = db.add_job_log(
                &job_id,
                "context",
                &format!("before_task recall unavailable: {err}"),
            );
        }
    }
    let timeout = Duration::from_secs(config.job_timeout_secs.max(1));
    let stream_enabled = job.executor == "opencode"
        && job
            .options
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        && tg_chat_id.is_some()
        && telegram.is_some();
    let (progress_tx, streamer_handle) = if stream_enabled {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let handle = spawn_telegram_streamer(
            db.clone(),
            telegram.as_ref().unwrap().clone(),
            tg_chat_id.unwrap(),
            job_id.clone(),
            rx,
        );
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };

    let hook_input = crate::rulepack::RuleInput {
        event: "start".to_string(),
        role: Some("build".to_string()),
        tool: Some(job.executor.clone()),
        action: Some(job.prompt.chars().take(200).collect()),
        facts: std::collections::BTreeMap::new(),
    };
    let (hook_refusal, hook_injection) =
        match crate::lifecycle::evaluate(&db, &hook_input, "active", None) {
            Ok(result) => {
                let rendered =
                    crate::rulepack::render_templates(&result.delivered, &hook_input.facts);
                if result.evaluation.decision == "refuse" {
                    let message = if rendered.is_empty() {
                        "refused by active rule pack".to_string()
                    } else {
                        format!("refused by active rule pack: {}", rendered.join(" | "))
                    };
                    (Some(message), String::new())
                } else if rendered.is_empty() {
                    (None, String::new())
                } else {
                    (
                        None,
                        format!("## Harness rules (start)\n{}\n\n", rendered.join("\n")),
                    )
                }
            }
            Err(err) => {
                tracing::warn!("[gateway] start hook evaluation failed: {err}");
                (None, String::new())
            }
        };
    let mut exec_job = job.clone();
    if let Some(injection) = recall_injection {
        exec_job.prompt = format!("{injection}{}", exec_job.prompt);
    }
    if !hook_injection.is_empty() {
        exec_job.prompt = format!("{hook_injection}{}", exec_job.prompt);
    }
    let mut session_generation = 0i64;
    if exec_job.executor == "opencode"
        && exec_job
            .options
            .get("acp")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        if exec_job
            .options
            .get("session_id")
            .and_then(Value::as_str)
            .is_none()
        {
            if let Some((chat_id, ws)) = tg_chat_id.zip(exec_job.workspace.as_deref()) {
                if let Ok((sid_opt, generation)) = db.get_telegram_session_state(chat_id, ws) {
                    session_generation = generation;
                    if let Some(sid) = sid_opt {
                        if let Some(map) = exec_job.options.as_object_mut() {
                            map.insert("session_id".into(), Value::String(sid));
                        }
                    }
                }
            }
        }
    }

    let durable = job
        .options
        .get("durable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_attempts = job
        .options
        .get("max_attempts")
        .and_then(Value::as_u64)
        .unwrap_or(config.features.default_max_attempts as u64)
        .clamp(1, 100) as u32;
    let mut outcome = if let Some(reason) = hook_refusal {
        let _ = db.add_job_log(
            &job_id,
            "context",
            &format!("rule pack refused job: {reason}"),
        );
        ExecOutcome::failed(format!("rule_refused: {reason}"))
    } else {
        match executors.get(&job.executor) {
            Some(executor) => {
                executor
                    .run(ExecContext {
                        job: exec_job,
                        timeout,
                        progress: progress_tx,
                    })
                    .await
            }
            None => ExecOutcome::failed(format!("executor '{}' is not registered", job.executor)),
        }
    };
    if outcome.status == "succeeded" && crate::verification::requested(&job.options).is_some() {
        match crate::verification::run_stage(&executors, &config, &db, &job, &outcome).await {
            Ok(()) => {
                let _ = db.add_job_log(&job_id, "verification", "isolated verification passed");
            }
            Err(err) => {
                let _ = db.add_job_log(
                    &job_id,
                    "verification",
                    &format!("verification failed: {err}"),
                );
                outcome.status = "failed".to_string();
                outcome.error = Some(format!("verification_failed: {err}"));
            }
        }
    }
    if let (Some(chat_id), Some(sid)) = (tg_chat_id, outcome.session_id.as_deref()) {
        if !sid.is_empty() {
            let _ = db.set_telegram_session(
                chat_id,
                job.workspace.as_deref().unwrap_or(""),
                sid,
                session_generation,
            );
        }
    }
    if let Ok(Some(summary)) = crate::offload::maybe_offload(
        &config.features.offload_dir,
        &job_id,
        &outcome.output,
        config.features.offload_threshold_chars,
    ) {
        let _ = db.add_job_log(
            &job_id,
            "offload",
            &format!(
                "full output stored ({} chars); result keeps bounded head/tail reference",
                outcome.output.chars().count()
            ),
        );
        outcome.output = summary;
    }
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
    let delivered = match streamer_handle {
        Some(handle) => handle.await.unwrap_or(false),
        None => false,
    };
    let result = if outcome.output.trim().is_empty() {
        None
    } else {
        Some(outcome.output.as_str())
    };
    if durable && matches!(outcome.status.as_str(), "failed" | "timeout") {
        let attempts = db.job_attempts(&job_id).unwrap_or(0);
        if attempts + 1 < max_attempts {
            let delay = config
                .features
                .retry_backoff_secs
                .saturating_mul((attempts + 1) as u64);
            let next_at = chrono::Utc::now() + chrono::Duration::seconds(delay as i64);
            let scheduled = db
                .schedule_job_retry(
                    &job_id,
                    Some(outcome.error.as_deref().unwrap_or("retry scheduled")),
                    &next_at.to_rfc3339(),
                )
                .unwrap_or(false);
            if scheduled {
                let _ = db.add_job_log(
                    &job_id,
                    "system",
                    &format!(
                        "retry scheduled after {delay}s (attempt {}/{max_attempts})",
                        attempts + 1
                    ),
                );
                cleanup(&running);
                return;
            }
        }
    }
    let finished_ok = db
        .finish_running_job(
            &job_id,
            &outcome.status,
            result,
            outcome.error.as_deref(),
            outcome.exit_code,
        )
        .unwrap_or(false);
    if finished_ok {
        if let Ok(Some(finished)) = db.get_job(&job_id) {
            engine::record_execution(&db, openkb.as_ref(), &finished).await;
            notify_job_terminal(
                &db,
                telegram.as_ref(),
                &finished,
                delivered && outcome.status == "succeeded",
            )
            .await;
        }
    }
    cleanup(&running);
}
