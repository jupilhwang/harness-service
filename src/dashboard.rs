//! Read-only operations dashboard: one aggregate `/v1/overview` endpoint and
//! a self-contained HTML page at `/dashboard`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use axum::response::Html;
use serde_json::{json, Value};

use crate::engine;
use crate::ontology;
use crate::state::AppState;

pub async fn dashboard_page() -> Html<&'static str> {
    Html(include_str!("dashboard.html"))
}

async fn run_cmd(program: &str, args: &[&str], timeout_ms: u64) -> Result<String, String> {
    let fut = tokio::process::Command::new(program)
        .args(args)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
        Err(_) => Err(format!("timeout after {timeout_ms}ms")),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(out)) => {
            if out.status.success() {
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            } else {
                let stderr: String = String::from_utf8_lossy(&out.stderr)
                    .trim()
                    .chars()
                    .take(200)
                    .collect();
                Err(format!(
                    "exit {}: {stderr}",
                    out.status.code().unwrap_or(-1)
                ))
            }
        }
    }
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn file_contains(path: &PathBuf, needle: &str) -> bool {
    std::fs::read_to_string(path)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

async fn openkb_overview(state: &AppState) -> Value {
    let bin = state.config.openkb_bin.clone();
    match run_cmd(&bin, &["doctor", "--json"], 5000).await {
        Ok(out) => {
            let parsed: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
            let result = &parsed["result"];
            if !result.is_object() {
                return json!({"ok": true, "raw": truncate(&out, 400)});
            }
            json!({
                "ok": true,
                "memory_active": result["memory_active"],
                "memory_total": result["memory_total"],
                "documents_indexed": result["documents_indexed"],
                "embeddings_cached": result["embeddings_cached"],
                "embedding": {
                    "reachable": result["embedding"]["reachable"],
                    "model": result["embedding"]["model"],
                    "latency_ms": result["embedding"]["latency_ms"],
                    "detail": result["embedding"]["detail"],
                },
                "rerank": {
                    "reachable": result["rerank"]["reachable"],
                    "model": result["rerank"]["model"],
                    "latency_ms": result["rerank"]["latency_ms"],
                },
                "query_expansion": {
                    "reachable": result["query_expansion"]["reachable"],
                    "model": result["query_expansion"]["model"],
                    "latency_ms": result["query_expansion"]["latency_ms"],
                }
            })
        }
        Err(err) => json!({"ok": false, "error": err}),
    }
}

async fn compute_overview(state: &AppState) -> Value {
    let runtime = state.config.compute_runtime.clone();
    let image = state
        .config
        .compute_image
        .clone()
        .filter(|s| !s.trim().is_empty());

    let (colima_res, docker_res, ps_res, image_res) = tokio::join!(
        run_cmd("colima", &["status", "--json"], 1500),
        run_cmd(
            &runtime,
            &[
                "info",
                "--format",
                "{{.ServerVersion}}|{{.OperatingSystem}}"
            ],
            2500
        ),
        run_cmd(
            &runtime,
            &["ps", "--format", "{{.Names}}\t{{.Image}}\t{{.Status}}"],
            2500
        ),
        async {
            match image.as_deref() {
                Some(img) => run_cmd(
                    &runtime,
                    &["image", "inspect", img, "--format", "{{.Id}}"],
                    2500,
                )
                .await
                .ok(),
                None => None,
            }
        }
    );

    let colima = match colima_res {
        Ok(out) => {
            let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
            let bytes_to_gb = |v: &Value| -> Value {
                v.as_f64()
                    .map(|b| json!((b / 1_073_741_824.0 * 10.0).round() / 10.0))
                    .unwrap_or(Value::Null)
            };
            json!({
                "present": true,
                "running": true,
                "driver": v["driver"],
                "arch": v["arch"],
                "runtime": v["runtime"],
                "cpu": v["cpu"],
                "memory_gb": bytes_to_gb(&v["memory"]),
                "disk_gb": bytes_to_gb(&v["disk"]),
                "docker_socket": v["docker_socket"],
            })
        }
        Err(err) => json!({"present": true, "running": false, "error": err}),
    };

    let docker = match docker_res {
        Ok(out) => {
            let (server_version, os) = out.split_once('|').unwrap_or((out.as_str(), ""));
            json!({"reachable": true, "server_version": server_version.trim(), "os": os.trim()})
        }
        Err(err) => json!({"reachable": false, "error": err}),
    };

    let containers: Vec<Value> = match ps_res {
        Ok(out) => out
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(12)
            .map(|line| {
                let mut parts = line.split('\t');
                json!({
                    "name": parts.next().unwrap_or(""),
                    "image": parts.next().unwrap_or(""),
                    "status": parts.next().unwrap_or(""),
                })
            })
            .collect(),
        Err(_) => vec![],
    };

    json!({
        "runtime": runtime,
        "configured_image": image,
        "image_present": image_res.is_some(),
        "colima": colima,
        "docker": docker,
        "containers": containers,
        "network": state.config.compute_network,
    })
}

async fn llm_overview(state: &AppState) -> Value {
    let base_url = state
        .config
        .llm_base_url
        .clone()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());
    let model = state
        .config
        .llm_model
        .clone()
        .filter(|s| !s.trim().is_empty());
    let key_set = state
        .config
        .llm_api_key
        .as_deref()
        .is_some_and(|k| !k.trim().is_empty());

    let Some(base_url) = base_url else {
        return json!({
            "configured": false, "base_url": Value::Null, "model": model,
            "api_key_set": key_set, "reachable": false
        });
    };
    let configured = model.is_some();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(2500))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut req = client.get(format!("{base_url}/models"));
    if let Some(key) = state
        .config
        .llm_api_key
        .as_deref()
        .filter(|k| !k.trim().is_empty())
    {
        req = req.bearer_auth(key);
    }
    let (reachable, models, error) = match req.send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(v) => (
                true,
                v["data"].as_array().map(|a| a.len()).unwrap_or(0),
                Value::Null,
            ),
            Err(e) => (true, 0, json!(e.to_string())),
        },
        Ok(resp) => (false, 0, json!(format!("HTTP {}", resp.status()))),
        Err(e) => (false, 0, json!(e.to_string())),
    };
    json!({
        "configured": configured,
        "base_url": base_url,
        "model": model,
        "api_key_set": key_set,
        "reachable": reachable,
        "models": models,
        "error": error,
    })
}

fn telegram_overview(state: &AppState) -> Value {
    let token_set = state
        .config
        .telegram_token
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    let allowlist_count = state.config.telegram_allowlist.len();
    let chat_id_set = state.config.telegram_chat_id.is_some();
    json!({
        "configured": token_set && allowlist_count > 0,
        "polling": state.telegram.is_some() && token_set && allowlist_count > 0,
        "token_set": token_set,
        "allowlist_count": allowlist_count,
        "chat_id_set": chat_id_set,
    })
}

fn clients_overview(recent_events: &[Value]) -> Value {
    let home = home_dir();
    let flag = home.join(".config/harness-service/enabled");
    let token_file = home.join(".config/harness-service/token");
    let queue_path = home.join(".cache/harness-service/event-queue.json");
    let queue_bytes = std::fs::metadata(&queue_path).map(|m| m.len()).unwrap_or(0);
    let queue_events = if queue_bytes > 0 && queue_bytes < 5_000_000 {
        std::fs::read_to_string(&queue_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_array().map(|a| a.len()))
    } else {
        None
    };
    let mcp = vec![
        json!({
            "name": "OpenCode",
            "path": "~/.config/opencode/opencode.jsonc",
            "configured": file_contains(&home.join(".config/opencode/opencode.jsonc"), "7788/mcp"),
        }),
        json!({
            "name": "Claude",
            "path": "~/.claude/settings.json",
            "configured": file_contains(&home.join(".claude/settings.json"), "7788/mcp"),
        }),
        json!({
            "name": "Codex",
            "path": "~/.codex/config.toml",
            "configured": file_contains(&home.join(".codex/config.toml"), "7788/mcp"),
        }),
    ];
    let last_event_at = recent_events
        .first()
        .and_then(|e| e.get("received_at"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "activation_flag": flag.exists(),
        "token_file": token_file.exists(),
        "mcp": mcp,
        "queue": {
            "path": queue_path.to_string_lossy(),
            "bytes": queue_bytes,
            "events": queue_events,
        },
        "last_event_at": last_event_at,
    })
}

fn recent_jobs(state: &AppState) -> Vec<Value> {
    state
        .db
        .list_jobs(8)
        .unwrap_or_default()
        .into_iter()
        .map(|j| {
            json!({
                "id": j.id,
                "executor": j.executor,
                "status": j.status,
                "requester": j.requester,
                "workspace": j.workspace,
                "created_at": j.created_at,
                "finished_at": j.finished_at,
                "error": j.error.map(|e| truncate(&e, 160)),
                "result": j.result.map(|r| truncate(&r, 120)),
            })
        })
        .collect()
}

fn semantic_spine_overview(state: &AppState) -> Value {
    let (events, error_patterns, task_traces) = state.db.status_counts().unwrap_or((0, 0, 0));
    let evidence = state.db.evidence_stats().unwrap_or_default();
    let evidence_total: usize = evidence.values().sum();
    let promotions = state.db.promotions_by_kind().unwrap_or_default();
    let promotions_total: usize = promotions.values().sum();
    let reviews = state.db.list_reviews("all").unwrap_or_default();
    let mut review_outcomes: BTreeMap<String, usize> = BTreeMap::new();
    for review in &reviews {
        *review_outcomes.entry(review.outcome.clone()).or_insert(0) += 1;
    }
    let due_reviews = state.db.list_reviews("due").map(|v| v.len()).unwrap_or(0);
    let jobs = state.db.job_status_counts().unwrap_or_default();
    let active_jobs: usize = ["queued", "running", "waiting_approval"]
        .iter()
        .map(|s| jobs.get(*s).copied().unwrap_or(0))
        .sum();
    json!({
        "ontology": {
            "entity_kinds": ontology::ENTITY_KINDS.len(),
            "relations": ontology::RELATIONS.len(),
            "kinds": ontology::ENTITY_KINDS,
            "relation_types": ontology::RELATIONS,
        },
        "knowledge_graph": {
            "evidence_total": evidence_total,
            "evidence_by_kind": evidence,
            "entity_count": error_patterns + task_traces + promotions_total,
        },
        "context_graph": {
            "events": events,
            "error_patterns": error_patterns,
            "task_traces": task_traces,
            "recall_packet_enabled": true,
        },
        "procedural_graph": {
            "promotions_total": promotions_total,
            "promotions_by_kind": promotions,
            "pending_reviews": review_outcomes.get("pending").copied().unwrap_or(0),
        },
        "ai_agent": {
            "active_jobs": active_jobs,
            "jobs_by_status": jobs,
            "auto_improve": state.config.auto_improve,
        },
        "trace_learn": {
            "reviews_total": reviews.len(),
            "review_outcomes": review_outcomes,
            "due_reviews": due_reviews,
            "evidence_total": evidence_total,
        },
    })
}

pub async fn overview(state: &AppState) -> Value {
    let (openkb, compute, llm) = tokio::join!(
        openkb_overview(state),
        compute_overview(state),
        llm_overview(state)
    );
    let status =
        engine::status(state).and_then(|s| serde_json::to_value(s).map_err(|e| e.to_string()));
    let status_value = status.unwrap_or_else(|e| json!({"error": e}));
    let empty_events: Vec<Value> = vec![];
    let recent_events = status_value["recent_events"]
        .as_array()
        .unwrap_or(&empty_events);
    let clients = clients_overview(recent_events);
    let jobs = recent_jobs(state);
    let now = chrono::Utc::now();
    let uptime_secs = now
        .signed_duration_since(state.started_at)
        .num_seconds()
        .max(0);
    let bound_port = state
        .config
        .bind
        .rsplit_once(':')
        .map(|(_, p)| p.to_string())
        .unwrap_or_default();

    json!({
        "generated_at": now.to_rfc3339(),
        "service": {
            "status": status_value["service"],
            "version": env!("CARGO_PKG_VERSION"),
            "uptime_secs": uptime_secs,
            "bind": state.config.bind,
            "port": bound_port,
            "api_token_enabled": state.config.api_token.as_deref().is_some_and(|t| !t.is_empty()),
            "auto_improve": state.config.auto_improve,
            "min_errors": state.config.min_errors,
            "min_skills": state.config.min_skills,
            "scheduler_interval_secs": state.config.scheduler_interval_secs,
            "max_concurrency": state.config.max_concurrency,
            "job_timeout_secs": state.config.job_timeout_secs,
            "workspace_roots": state.config.workspace_roots.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
            "events": status_value["events"],
            "error_fingerprints": status_value["error_fingerprints"],
            "task_traces": status_value["task_traces"],
            "pending_rules": status_value["pending_rules"],
            "pending_skills": status_value["pending_skills"],
            "pending_reviews": status_value["pending_reviews"],
            "due_reviews": status_value["due_reviews"],
            "jobs": status_value["jobs"],
            "recent_events": status_value["recent_events"],
        },
        "openkb": openkb,
        "compute": compute,
        "llm": llm,
        "telegram": telegram_overview(state),
        "clients": clients,
        "recent_jobs": jobs,
        "semantic_spine": semantic_spine_overview(state),
        "vault": crate::vault::overview(&state.config, &state.db),
    })
}
