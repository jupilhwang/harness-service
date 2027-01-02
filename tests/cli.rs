use std::sync::Arc;

use tokio::net::TcpListener;

use harness_service::api::build_router;
use harness_service::config::Config;
use harness_service::openkb::{MemoryOpenKb, OpenKb};
use harness_service::state::build_state;

fn cfg(dir: &std::path::Path) -> Config {
    Config {
        bind: "127.0.0.1:0".into(),
        state_db: dir.join("state.sqlite3"),
        agents_dir: dir.join("agents"),
        openkb_bin: "openkb".into(),
        openkb_mcp_url: "http://127.0.0.1:1/mcp".into(),
        opencode_bin: "opencode".into(),
        claude_bin: "claude".into(),
        api_token: Some("cli-token".into()),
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
        job_timeout_secs: 30,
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

#[tokio::test]
async fn cli_status_improve_and_review() {
    let dir = tempfile::tempdir().unwrap();
    let kb = Arc::new(MemoryOpenKb::default());
    let state = build_state(cfg(dir.path()), kb as Arc<dyn OpenKb>).unwrap();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();
    let events = serde_json::json!({
        "events": [
            {"event_id": "e1", "type": "tool-error", "tool": "bash", "target": "build", "error": "Command failed: exit 1"},
            {"event_id": "e2", "type": "tool-error", "tool": "bash", "target": "build", "error": "Command failed: exit 2"}
        ]
    });
    let resp = http
        .post(format!("{base}/v1/events"))
        .bearer_auth("cli-token")
        .json(&events)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let bin = env!("CARGO_BIN_EXE_harness-service");
    let status = tokio::process::Command::new(bin)
        .arg("status")
        .env("HARNESS_BASE_URL", &base)
        .env("HARNESS_API_TOKEN", "cli-token")
        .output()
        .await
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(stdout.contains("\"service\": \"ok\""), "{stdout}");
    assert!(stdout.contains("\"pending_rules\": 1"), "{stdout}");

    let improve = tokio::process::Command::new(bin)
        .args(["improve", "--apply"])
        .env("HARNESS_BASE_URL", &base)
        .env("HARNESS_API_TOKEN", "cli-token")
        .output()
        .await
        .unwrap();
    assert!(
        improve.status.success(),
        "{}",
        String::from_utf8_lossy(&improve.stderr)
    );
    assert!(String::from_utf8_lossy(&improve.stdout).contains("\"written\": true"));

    let review = tokio::process::Command::new(bin)
        .args(["review", "--due"])
        .env("HARNESS_BASE_URL", &base)
        .env("HARNESS_API_TOKEN", "cli-token")
        .output()
        .await
        .unwrap();
    assert!(review.status.success());
    let review_out = String::from_utf8_lossy(&review.stdout);
    assert!(review_out.contains("\"reviews\": ["), "{review_out}");

    // unauthorized CLI request fails with non-zero exit
    let unauth = tokio::process::Command::new(bin)
        .arg("status")
        .env("HARNESS_BASE_URL", &base)
        .env_remove("HARNESS_API_TOKEN")
        .output()
        .await
        .unwrap();
    assert!(!unauth.status.success());
}
