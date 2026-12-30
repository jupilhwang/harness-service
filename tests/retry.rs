use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::net::TcpListener;

use harness_service::api::build_router;
use harness_service::config::Config;
use harness_service::openkb::{MemoryOpenKb, NewBlock, OpenKb};
use harness_service::state::build_state;

struct ToggleKb {
    inner: MemoryOpenKb,
    fail: AtomicBool,
}

#[async_trait]
impl OpenKb for ToggleKb {
    async fn memory_set(&self, block: &NewBlock) -> Result<(), String> {
        if self.fail.load(Ordering::SeqCst) {
            return Err("simulated openkb outage".into());
        }
        self.inner.memory_set(block).await
    }
    async fn memory_get(&self, label: &str) -> Result<Option<Value>, String> {
        self.inner.memory_get(label).await
    }
    async fn memory_update_outcome(&self, label: &str, outcome: &str) -> Result<(), String> {
        self.inner.memory_update_outcome(label, outcome).await
    }
    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String> {
        self.inner.recall(trigger, project).await
    }
    async fn memory_archive(&self, label: &str, archived: bool) -> Result<(), String> {
        self.inner.memory_archive(label, archived).await
    }
    async fn traverse(
        &self,
        label: &str,
        depth: u32,
        relation: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        self.inner.traverse(label, depth, relation).await
    }
}

fn cfg(dir: &std::path::Path) -> Config {
    Config {
        bind: "127.0.0.1:0".into(),
        state_db: dir.join("state.sqlite3"),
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
async fn event_batch_returns_502_on_openkb_outage_and_retries_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let kb = Arc::new(ToggleKb {
        inner: MemoryOpenKb::default(),
        fail: AtomicBool::new(true),
    });
    let state = build_state(cfg(dir.path()), kb.clone() as Arc<dyn OpenKb>).unwrap();
    let app = build_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let events = json!({
        "events": [
            {"event_id": "e1", "type": "tool-error", "tool": "bash", "target": "build", "error": "exit 1"},
            {"event_id": "e2", "type": "tool-error", "tool": "bash", "target": "build", "error": "exit 2"}
        ]
    });

    let failed = client
        .post(format!("{base}/v1/events"))
        .json(&events)
        .send()
        .await
        .unwrap();
    assert_eq!(failed.status(), 502);
    let body: Value = failed.json().await.unwrap();
    assert_eq!(body["result"]["processed"], 0);
    assert_eq!(state.db.counters("error_fingerprint").unwrap().len(), 0);

    kb.fail.store(false, Ordering::SeqCst);
    let retried = client
        .post(format!("{base}/v1/events"))
        .json(&events)
        .send()
        .await
        .unwrap();
    assert_eq!(retried.status(), 200);
    let body: Value = retried.json().await.unwrap();
    assert_eq!(body["processed"], 2);
    assert_eq!(body["duplicates"], 0);
    assert_eq!(kb.inner.count(), 2);

    // resending after success is a no-op
    let again: Value = client
        .post(format!("{base}/v1/events"))
        .json(&events)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["processed"], 0);
    assert_eq!(again["duplicates"], 2);
    assert_eq!(kb.inner.count(), 2);
    let counters = state.db.counters("error_fingerprint").unwrap();
    assert_eq!(counters.len(), 1);
    assert_eq!(counters[0].failures, 2);
}
