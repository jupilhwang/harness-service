use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use harness_service::api::build_router;
use harness_service::config::Config;
use harness_service::openkb::{MemoryOpenKb, OpenKb};
use harness_service::state::{build_state, AppState};

fn base_config(dir: &std::path::Path) -> Config {
    Config {
        bind: "127.0.0.1:0".into(),
        state_db: dir.join("state/state.sqlite3"),
        agents_dir: dir.join("agents"),
        openkb_bin: "openkb".into(),
        opencode_bin: "opencode".into(),
        claude_bin: "claude".into(),
        api_token: None,
        llm_base_url: None,
        llm_model: None,
        llm_api_key: None,
        telegram_token: None,
        telegram_allowlist: vec![],
        telegram_chat_id: None,
        compute_runtime: "docker".into(),
        compute_image: None,
        compute_network: "none".into(),
        workspace_roots: vec![],
        max_concurrency: 2,
        job_timeout_secs: 10,
        min_errors: 2,
        min_skills: 3,
        auto_improve: false,
        scheduler_interval_secs: 0,
    }
}

async fn start_service(cfg: Config) -> (String, Arc<AppState>, reqwest::Client) {
    let kb = Arc::new(MemoryOpenKb::default());
    let state = build_state(cfg, kb as Arc<dyn OpenKb>).unwrap();
    let app = build_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = state.config.api_token.as_deref() {
        let mut v = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
        v.set_sensitive(true);
        headers.insert(reqwest::header::AUTHORIZATION, v);
    }
    let client = reqwest::Client::builder().default_headers(headers).build().unwrap();
    (format!("http://{addr}"), state, client)
}

async fn start_fake_llm(text: &'static str) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| async move {
            let prompt = body
                .pointer("/messages/0/content")
                .and_then(Value::as_str)
                .unwrap_or("");
            Json(json!({
                "choices": [{"message": {"content": format!("{text}: {prompt}")}}]
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

fn write_script(dir: &std::path::Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path.to_string_lossy().to_string()
}

async fn wait_job(client: &reqwest::Client, base: &str, id: &str) -> Value {
    for _ in 0..200 {
        let body: Value = client
            .get(format!("{base}/v1/executions/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let status = body["job"]["status"].as_str().unwrap_or("");
        if ["succeeded", "failed", "cancelled", "rejected", "timeout"].contains(&status) {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("job {id} did not finish in time");
}

#[tokio::test]
async fn http_auth_events_status_and_improve() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = base_config(dir.path());
    cfg.api_token = Some("secret".into());
    let (base, _state, client) = start_service(cfg).await;

    let unauth = reqwest::Client::new();
    let resp = unauth.get(format!("{base}/v1/status")).send().await.unwrap();
    assert_eq!(resp.status(), 401);

    let events = json!({
        "events": [
            {"event_id": "e1", "type": "tool-error", "tool": "bash", "target": "build", "error": "exit 1"},
            {"event_id": "e2", "type": "tool-error", "tool": "bash", "target": "build", "error": "exit 2"}
        ]
    });
    let resp = client
        .post(format!("{base}/v1/events"))
        .json(&events)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["processed"], 2);

    let status: Value = client
        .get(format!("{base}/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["error_fingerprints"], 1);
    assert_eq!(status["pending_rules"], 1);

    let dry: Value = client
        .post(format!("{base}/v1/improve"))
        .json(&json!({"apply": false}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dry["rules"].as_array().unwrap().len(), 1);
    assert_eq!(dry["rules"][0]["written"], false);

    let applied: Value = client
        .post(format!("{base}/v1/improve"))
        .json(&json!({"apply": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(applied["rules"][0]["written"], true);

    let reviews: Value = client
        .get(format!("{base}/v1/reviews?filter=pending"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = reviews["reviews"][0]["id"].as_i64().unwrap();
    let outcome: Value = client
        .post(format!("{base}/v1/reviews/{id}/outcome"))
        .json(&json!({"outcome": "passed", "notes": "verified"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(outcome["review"]["outcome"], "passed");

    let recall: Value = client
        .get(format!("{base}/v1/recall?trigger=before_task"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recall["trigger"], "before_task");
    let bad_trigger = client
        .get(format!("{base}/v1/recall?trigger=nope"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_trigger.status(), 400);
}

#[tokio::test]
async fn llm_executor_runs_job_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = base_config(dir.path());
    cfg.llm_base_url = Some(start_fake_llm("answer").await);
    cfg.llm_model = Some("test-model".into());
    let (base, _state, client) = start_service(cfg).await;

    let payload = json!({
        "prompt": "ping",
        "executor": "llm",
        "idempotency_key": "idem-1"
    });
    let first: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = first["job"]["id"].as_str().unwrap().to_string();

    let second: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["job"]["id"], id);

    let done = wait_job(&client, &base, &id).await;
    assert_eq!(done["job"]["status"], "succeeded");
    assert!(done["job"]["result"].as_str().unwrap().contains("answer: ping"));
    assert!(!done["logs"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn opencode_executor_uses_workspace_and_respects_allowlist() {
    let dir = tempfile::tempdir().unwrap();
    let allowed = dir.path().join("allowed");
    let denied = dir.path().join("denied");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&denied).unwrap();
    let fake_opencode = write_script(dir.path(), "fake-opencode", "echo \"cwd=$(pwd) args=$*\"");
    let mut cfg = base_config(dir.path());
    cfg.opencode_bin = fake_opencode;
    cfg.workspace_roots = vec![allowed.clone()];
    let (base, _state, client) = start_service(cfg).await;

    let denied_resp = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "prompt": "fix bug",
            "executor": "opencode",
            "workspace": denied.to_string_lossy()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_resp.status(), 400);

    let created: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "prompt": "fix bug",
            "executor": "opencode",
            "workspace": allowed.to_string_lossy()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["job"]["id"].as_str().unwrap().to_string();
    // omitted executor with workspace routes to opencode
    let routed: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "prompt": "fix bug",
            "workspace": allowed.to_string_lossy()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(routed["job"]["executor"], "opencode");
    let done = wait_job(&client, &base, &id).await;
    assert_eq!(done["job"]["status"], "succeeded");
    let result = done["job"]["result"].as_str().unwrap();
    assert!(result.contains(&format!("cwd={}", allowed.canonicalize().unwrap().display())));
    assert!(result.contains("args=run fix bug"));
}

#[tokio::test]
async fn compute_use_requires_approval_for_host_mounts_and_runs_auto_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    let fake_runtime = write_script(dir.path(), "fake-runtime", "echo \"runtime $*\"");
    let mut cfg = base_config(dir.path());
    cfg.compute_runtime = fake_runtime;
    cfg.compute_image = Some("img:latest".into());
    let (base, _state, client) = start_service(cfg).await;

    // auto inside isolated container
    let auto: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "prompt": "open browser",
            "executor": "compute-use"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto["job"]["status"], "queued");
    let auto_done = wait_job(&client, &base, auto["job"]["id"].as_str().unwrap()).await;
    assert_eq!(auto_done["job"]["status"], "succeeded");
    assert!(auto_done["job"]["result"]
        .as_str()
        .unwrap()
        .contains("runtime run --rm -i --network none img:latest open browser"));

    // host mount requires approval
    let gated: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "prompt": "edit repo",
            "executor": "compute-use",
            "workspace": workspace.to_string_lossy(),
            "options": {"host_mounts": true}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gated["job"]["status"], "waiting_approval");
    let id = gated["job"]["id"].as_str().unwrap();

    let approved: Value = client
        .post(format!("{base}/v1/executions/{id}/approve"))
        .json(&json!({"approve": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["job"]["status"], "queued");
    let done = wait_job(&client, &base, id).await;
    assert_eq!(done["job"]["status"], "succeeded");
    let result = done["job"]["result"].as_str().unwrap();
    assert!(result.contains("-v"));
    assert!(result.contains("/workspace:rw"));

    // reject path
    let gated2: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "prompt": "danger",
            "executor": "compute-use",
            "options": {"host_mounts": true}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id2 = gated2["job"]["id"].as_str().unwrap();
    let rejected: Value = client
        .post(format!("{base}/v1/executions/{id2}/approve"))
        .json(&json!({"approve": false}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rejected["job"]["status"], "rejected");
}

#[tokio::test]
async fn running_job_can_be_cancelled_and_validation_errors_are_400() {
    let dir = tempfile::tempdir().unwrap();
    let slow = write_script(dir.path(), "slow-claude", "sleep 5; echo done");
    let mut cfg = base_config(dir.path());
    cfg.claude_bin = slow;
    let (base, _state, client) = start_service(cfg).await;

    let bad = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({"prompt": "x", "executor": "unknown"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let empty = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({"prompt": "   "}))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), 400);
    let missing = client
        .get(format!("{base}/v1/executions/nope"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);

    let created: Value = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({"prompt": "long", "executor": "claude"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["job"]["id"].as_str().unwrap().to_string();
    // wait until running
    for _ in 0..100 {
        let cur: Value = client
            .get(format!("{base}/v1/executions/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if cur["job"]["status"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let cancelled: Value = client
        .post(format!("{base}/v1/executions/{id}/cancel"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancelled["job"]["status"], "cancelled");
    let again = client
        .post(format!("{base}/v1/executions/{id}/cancel"))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 409);
}

#[tokio::test]
async fn notification_test_requires_telegram_config() {
    let dir = tempfile::tempdir().unwrap();
    let (base, _state, client) = start_service(base_config(dir.path())).await;
    let resp = client
        .post(format!("{base}/v1/notifications/test"))
        .json(&json!({"message": "hi", "chat_id": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}
