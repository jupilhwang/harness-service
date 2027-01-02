use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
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
        openkb_mcp_url: "http://127.0.0.1:1/mcp".into(),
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
        workspace_roots: vec![dir.to_path_buf()],
        max_concurrency: 2,
        job_timeout_secs: 10,
        min_errors: 2,
        min_skills: 3,
        auto_improve: false,
        scheduler_interval_secs: 0,
        recall_max_chars: 32000,
        recall_max_block_chars: 2000,
        recall_max_blocks: 24,
        recall_max_section_blocks: 8,
        openkb_memory_db: dir.join("openkb-memory.sqlite"),
        openkb_doc_db: dir.join("openkb-index.sqlite"),
        vault_lint_interval_secs: 0,
        upnote_refresh_interval_secs: 0,
        note_writeback_dir: dir.join("notes"),
        vault_tag_schema: vec!["*".to_string()],
        vault_relation_schema: vec!["*".to_string()],

        features: harness_service::config::FeatureConfig::for_dir(dir),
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
    let client = reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap();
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
    let resp = unauth
        .get(format!("{base}/v1/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    let events = json!({
        "events": [
            {"event_id": "e1", "type": "tool-error", "tool": "bash", "target": "build", "error": "Command failed: exit 1"},
            {"event_id": "e2", "type": "tool-error", "tool": "bash", "target": "build", "error": "Command failed: exit 2"}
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
    assert!(done["job"]["result"]
        .as_str()
        .unwrap()
        .contains("answer: ping"));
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
    assert!(result.contains(&format!(
        "cwd={}",
        allowed.canonicalize().unwrap().display()
    )));
    assert!(result.contains("args=run fix bug"));
    let logs = done["logs"].as_array().unwrap();
    assert!(logs
        .iter()
        .any(|l| l["stream"] == "context"
            && l["line"].as_str().unwrap().contains("before_task recall:")));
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
        .json(&json!({
            "prompt": "long",
            "executor": "claude",
            "workspace": dir.path().to_string_lossy()
        }))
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

#[tokio::test]
async fn recall_project_scope_excludes_unrelated_global_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let (base, _state, client) = start_service(base_config(dir.path())).await;
    let resp = client
        .post(format!("{base}/v1/events"))
        .json(&json!({
            "events": [
                {"event_id": "scope-1", "type": "tool-error", "tool": "bash", "target": "a", "error": "boom a", "workspace": "/tmp/harness-service"},
                {"event_id": "scope-2", "type": "tool-error", "tool": "bash", "target": "b", "error": "boom b", "workspace": "/tmp/other-project"}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let scoped: Value = client
        .get(format!(
            "{base}/v1/recall?trigger=on_failure&project=harness-service"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let blocks = scoped["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["project"], "harness-service");

    let all: Value = client
        .get(format!("{base}/v1/recall?trigger=on_failure"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all["blocks"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn mcp_exposes_harness_tools_and_routes_recall_through_service() {
    let dir = tempfile::tempdir().unwrap();
    let (base, _state, client) = start_service(base_config(dir.path())).await;

    let list: Value = client
        .post(format!("{base}/mcp"))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "harness_recall"));
    assert!(tools.iter().any(|t| t["name"] == "harness_status"));
    assert!(tools.iter().any(|t| t["name"] == "harness_traverse"));

    let status = client
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"harness_status","arguments":{}}
        }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(status["result"]["isError"], false);
    assert!(status["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("\"service\":\"ok\""));

    let recall = client
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"openkb_memory","arguments":{"action":"recall","trigger":"before_task","project":"harness-service"}}
        }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(recall["result"]["isError"], false);
    let text = recall["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed["project"], "harness-service");
    assert!(parsed["packet"]["truth"].is_object());

    let traverse = client
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "harness_traverse", "arguments": {"label": "missing-label", "depth": 2, "project": "harness-service", "relation": " evidenced_by "}}
        }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(traverse["result"]["isError"], false);
    let traverse_text = traverse["result"]["content"][0]["text"].as_str().unwrap();
    let traverse_parsed: Value = serde_json::from_str(traverse_text).unwrap();
    assert!(traverse_parsed["results"].is_array());
    assert_eq!(traverse_parsed["project"], "harness-service");
    assert_eq!(traverse_parsed["relation"], "evidenced_by");
    assert_eq!(traverse_parsed["count"], 0);
}

async fn fake_openkb_mcp(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    match body["method"].as_str().unwrap_or("") {
        "initialize" => {
            let mut resp = Json(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "openkb", "version": "test"},
                    "instructions": "old instructions"
                }
            }))
            .into_response();
            resp.headers_mut().insert(
                "mcp-session-id",
                axum::http::HeaderValue::from_static("fake-session"),
            );
            resp
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            assert_eq!(
                headers.get("mcp-session-id").and_then(|v| v.to_str().ok()),
                Some("fake-session")
            );
            Json(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"tools": [{"name": "openkb_search", "description": "search", "inputSchema": {"type": "object"}}]}
            }))
            .into_response()
        }
        "tools/call" => {
            assert_eq!(body["params"]["name"], "openkb_search");
            Json(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"content": [{"type": "text", "text": "proxied"}], "isError": false}
            }))
            .into_response()
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

#[tokio::test]
async fn mcp_proxies_openkb_with_session_and_merges_tools() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new().route("/mcp", post(fake_openkb_mcp));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let mut cfg = base_config(dir.path());
    cfg.openkb_mcp_url = format!("http://{addr}/mcp");
    let (base, _state, client) = start_service(cfg).await;

    let init = client
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        init.headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok()),
        Some("fake-session")
    );
    let init_body: Value = init.json().await.unwrap();
    assert_eq!(init_body["result"]["serverInfo"]["name"], "harness-service");

    let notif = client
        .post(format!("{base}/mcp"))
        .header("mcp-session-id", "fake-session")
        .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await
        .unwrap();
    assert_eq!(notif.status(), 202);

    let list: Value = client
        .post(format!("{base}/mcp"))
        .header("mcp-session-id", "fake-session")
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "openkb_search"));
    assert!(tools.iter().any(|t| t["name"] == "harness_recall"));

    let call: Value = client
        .post(format!("{base}/mcp"))
        .header("mcp-session-id", "fake-session")
        .json(&json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"openkb_search","arguments":{"query":"x"}}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(call["result"]["content"][0]["text"], "proxied");
}

#[tokio::test]
async fn oversized_event_text_is_clamped() {
    let dir = tempfile::tempdir().unwrap();
    let (base, state, client) = start_service(base_config(dir.path())).await;
    let big = "x".repeat(100_000);
    let resp = client
        .post(format!("{base}/v1/events"))
        .json(&json!({
            "event_id": "big-1",
            "type": "user-correction",
            "session_id": "s-big",
            "content": big
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let stored = state.db.event_payload("big-1").unwrap();
    assert!(stored.chars().count() <= 8000);
}

#[tokio::test]
async fn dashboard_page_and_overview_report_all_subsystems() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = base_config(dir.path());
    cfg.openkb_bin = "false".into();
    cfg.compute_runtime = "false".into();
    let (base, state, client) = start_service(cfg).await;

    let page = client
        .get(format!("{base}/dashboard"))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert!(page
        .text()
        .await
        .unwrap()
        .contains("Harness Service Dashboard"));

    let overview: Value = client
        .get(format!("{base}/v1/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["service"]["status"], "ok");
    assert_eq!(overview["openkb"]["ok"], false);
    assert_eq!(overview["compute"]["docker"]["reachable"], false);
    assert_eq!(overview["compute"]["colima"]["present"], true);
    assert_eq!(overview["llm"]["configured"], false);
    assert_eq!(overview["telegram"]["configured"], false);
    assert!(overview["clients"]["mcp"].is_array());
    assert_eq!(overview["semantic_spine"]["ontology"]["entity_kinds"], 7);
    assert_eq!(overview["semantic_spine"]["ontology"]["relations"], 6);
    assert!(overview["semantic_spine"]["knowledge_graph"]["evidence_total"].is_number());
    assert!(
        overview["semantic_spine"]["context_graph"]["recall_packet_enabled"]
            .as_bool()
            .unwrap()
    );
    assert!(overview["semantic_spine"]["procedural_graph"]["promotions_total"].is_number());
    assert!(overview["semantic_spine"]["ai_agent"]["jobs_by_status"].is_object());
    assert!(overview["semantic_spine"]["trace_learn"]["reviews_total"].is_number());

    state
        .db
        .create_review("rule", "label-due", "due", "pred", "2000-01-01")
        .unwrap();
    state
        .db
        .create_review("rule", "label-future", "future", "pred", "2999-01-01")
        .unwrap();
    let overview: Value = client
        .get(format!("{base}/v1/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let status: Value = client
        .get(format!("{base}/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["semantic_spine"]["trace_learn"]["due_reviews"], 1);
    assert_eq!(
        overview["semantic_spine"]["trace_learn"]["due_reviews"],
        status["due_reviews"]
    );
}

#[tokio::test]
async fn vault_lint_note_draft_and_analyze_endpoints_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = base_config(dir.path());
    let llm = start_fake_llm("VAULT_ANALYSIS").await;
    cfg.llm_base_url = Some(llm);
    cfg.llm_model = Some("fake-model".into());
    cfg.llm_api_key = Some("test-key".into());
    let (base, _state, client) = start_service(cfg).await;

    let lint: Value = client
        .post(format!("{base}/v1/vault/lint"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(lint["generated_at"].is_string(), "lint={lint}");

    let draft: Value = client
        .post(format!("{base}/v1/notes/drafts"))
        .json(&json!({
            "title": "Weekly Review",
            "content": "Body text",
            "tags": ["project/demo"],
            "related_to": ["Rule_1"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(draft["status"], "pending", "draft={draft}");
    let id = draft["id"].as_i64().unwrap();
    let approved: Value = client
        .post(format!("{base}/v1/notes/drafts/{id}/approve"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["status"], "approved", "approved={approved}");
    assert!(std::path::Path::new(approved["path"].as_str().unwrap()).exists());

    let analyzed: Value = client
        .post(format!("{base}/v1/vault/analyze"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_id = analyzed["job"]["id"].as_str().unwrap();
    let done = wait_job(&client, &base, job_id).await;
    assert_eq!(done["job"]["status"], "succeeded", "done={done}");
    assert!(done["job"]["result"]
        .as_str()
        .unwrap_or("")
        .contains("VAULT_ANALYSIS"));

    let overview: Value = client
        .get(format!("{base}/v1/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(overview["vault"]["latest_lint"].is_object());
    assert_eq!(overview["vault"]["pending_note_drafts"], 0);
}

#[tokio::test]
async fn modulator_inspired_endpoints_work_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = base_config(dir.path());
    // Fake model: reviewer requests get a deterministic verdict, others a long output.
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let prompt = body
                .pointer("/messages/0/content")
                .and_then(Value::as_str)
                .unwrap_or("");
            let content = if prompt.contains("independent reviewer") {
                "reviewed\nVERDICT: PASS".to_string()
            } else {
                "normal output that is deliberately longer than the offload threshold".to_string()
            };
            Json(json!({"choices": [{"message": {"content": content}}]}))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    cfg.llm_base_url = Some(format!("http://{addr}/v1"));
    cfg.llm_model = Some("fake".into());
    cfg.claude_bin = write_script(
        dir.path(),
        "fake-reviewer",
        "printf 'reviewed\\nVERDICT: PASS\\n'",
    );
    cfg.features.offload_threshold_chars = 10;
    let workspace = dir.path().join("work");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("note.txt"), "hello").unwrap();
    let (base, _state, client) = start_service(cfg).await;

    // 1+2+4: rule trust/evaluate, silent candidate, activation, adapter check, hook.
    let pack = json!({
        "pack_id": "team-rules",
        "layer": "project",
        "version": "1.0.0",
        "owner": "test",
        "rules": [{"id": "hello-rule", "when": {"event": "start"}, "do": {"tell": "hello {rule_id}"}}]
    });
    let invalid = client
        .post(format!("{base}/v1/rules/validate"))
        .json(&json!({"pack_id": "bad"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(invalid["valid"], false, "invalid={invalid}");
    let validated = client
        .post(format!("{base}/v1/rules/validate"))
        .json(&json!({"pack": pack}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(validated["valid"], true, "validated={validated}");
    let trusted = client
        .post(format!("{base}/v1/rules/trust"))
        .json(&json!({"pack": pack}))
        .send()
        .await
        .unwrap();
    assert_eq!(trusted.status(), 200);
    let silent = client
        .post(format!("{base}/v1/rules/evaluate"))
        .json(&json!({"event": "start", "role": "chat"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        silent["matches"].as_array().unwrap().len(),
        0,
        "silent={silent}"
    );
    assert_eq!(silent["observed"][0], "hello-rule");
    let activated = client
        .post(format!("{base}/v1/rules/lifecycle/team-rules/hello-rule"))
        .json(&json!({"status": "active"}))
        .send()
        .await
        .unwrap();
    assert_eq!(activated.status(), 200);
    let active = client
        .post(format!("{base}/v1/rules/evaluate"))
        .json(&json!({"event": "start", "role": "chat", "outcome": "success"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        active["matches"].as_array().unwrap().len(),
        1,
        "active={active}"
    );
    assert_eq!(active["rendered"][0], "hello hello-rule");
    client
        .post(format!("{base}/v1/adapters/capabilities"))
        .json(&json!({"adapter_id": "opencode", "adapter_version": "1.0.0", "capabilities": {"tell": true}}))
        .send().await.unwrap();
    let cap = client
        .post(format!("{base}/v1/adapters/activate"))
        .json(&json!({"adapter_id": "opencode"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(cap["status"], "ok", "cap={cap}");
    let hook = client
        .post(format!("{base}/v1/hooks"))
        .json(&json!({"adapter_id": "opencode", "event": "start", "role": "chat"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(hook["status"], "ok", "hook={hook}");
    assert_eq!(hook["decision"], "tell");

    // 3+7: isolated verification passes and large output is offloaded.
    let exec = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "prompt": "do work",
            "executor": "llm",
            "workspace": workspace.to_string_lossy(),
            "options": {"verification": {"max_rounds": 1}}
        }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let job_id = exec["job"]["id"].as_str().unwrap().to_string();
    let done = wait_job(&client, &base, &job_id).await;
    assert_eq!(done["job"]["status"], "succeeded", "done={done}");
    let result = done["job"]["result"].as_str().unwrap_or("");
    assert!(result.contains("output offloaded"), "result={result}");
    assert!(
        std::path::Path::new(&format!("{}/outputs/{}.txt", dir.path().display(), job_id)).exists()
    );

    // 5: failure mining creates a redacted review draft.
    let events = json!({"events": [
        {"event_id": "m1", "type": "tool-error", "tool": "bash", "target": "/Users/x/proj/a.rs", "error": "failed token sk-abcdefghijkl at line 42"},
        {"event_id": "m2", "type": "tool-error", "tool": "bash", "target": "/Users/x/proj/a.rs", "error": "failed token sk-abcdefghijkl at line 42"}
    ]});
    let _ = client
        .post(format!("{base}/v1/events"))
        .json(&events)
        .send()
        .await
        .unwrap();
    let mined = client
        .post(format!("{base}/v1/mining/run"))
        .json(&json!({"apply": true, "min_occurrences": 1}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(
        !mined["report"]["clusters"].as_array().unwrap().is_empty(),
        "mined={mined}"
    );
    assert!(mined["report"]["clusters"][0]["error"]
        .as_str()
        .unwrap()
        .contains("redacted"));
    assert!(
        !mined["report"]["drafts"].as_array().unwrap().is_empty(),
        "mined={mined}"
    );

    // 6: trial registry + paired report.
    let exp = client
        .post(format!("{base}/v1/trials"))
        .json(&json!({"name": "gate", "variants": ["baseline", "verify"], "holdout": true}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = exp["experiment"]["id"].as_u64().unwrap();
    for (variant, success, score) in [
        ("baseline", false, 0.2),
        ("baseline", false, 0.3),
        ("verify", true, 0.8),
        ("verify", true, 0.9),
    ] {
        client
            .post(format!("{base}/v1/trials/{id}/runs"))
            .json(&json!({"variant": variant, "success": success, "score": score}))
            .send()
            .await
            .unwrap();
    }
    let report = client
        .get(format!("{base}/v1/trials/{id}/report"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        report["report"]["recommendation"], "keep",
        "report={report}"
    );

    // Submitting a job with only trial_id auto-assigns a balanced variant and
    // records the run after execution.
    let trial_job = client
        .post(format!("{base}/v1/executions"))
        .json(&json!({
            "executor": "llm",
            "prompt": "trial auto assign",
            "options": {"trial_id": id}
        }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(trial_job["job"]["options"]["trial_variant"], "baseline");
    let trial_job_id = trial_job["job"]["id"].as_str().unwrap().to_string();
    let done = wait_job(&client, &base, &trial_job_id).await;
    assert_eq!(done["job"]["status"], "succeeded");
    let exp_after = client
        .get(format!("{base}/v1/trials/{id}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(exp_after["experiment"]["runs"].as_array().unwrap().len(), 5);
    assert_eq!(exp_after["experiment"]["runs"][4]["variant"], "baseline");
}
