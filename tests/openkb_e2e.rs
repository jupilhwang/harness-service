use std::fs;
use std::sync::Arc;

use harness_service::config::Config;
use harness_service::engine::{self, EventInput};
use harness_service::openkb::{CliOpenKb, OpenKb};
use harness_service::state::build_state;

fn has_openkb() -> bool {
    std::process::Command::new("openkb")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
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

fn ev(
    id: &str,
    kind: &str,
    session: Option<&str>,
    sig: Option<&str>,
    tool: Option<&str>,
    err: Option<&str>,
) -> EventInput {
    EventInput {
        event_id: id.into(),
        kind: kind.into(),
        session_id: session.map(str::to_string),
        task_signature: sig.map(str::to_string),
        prompt: None,
        content: None,
        tool: tool.map(str::to_string),
        target: Some("cargo test".into()),
        error: err.map(str::to_string),
        fingerprint: None,
        success: Some(true),
        cost_ms: Some(5),
        tools: vec![],
        workspace: None,
        payload: None,
    }
}

/// End-to-end against a real openkb binary with an isolated SEARCH_DB.
/// Skips when openkb is not installed.
#[tokio::test]
async fn real_openkb_isolated_promotion_loop() {
    if !has_openkb() {
        eprintln!("skipping: openkb not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let kb_db = dir.path().join("openkb.sqlite");
    let vfs = dir.path().join("vfs");
    let cache = dir.path().join("openkb-cache");
    // openkb memory commands use OPENKB_CACHE_DIR (not SEARCH_DB) for memory.sqlite
    std::env::set_var("OPENKB_CACHE_DIR", &cache);
    std::env::set_var("SEARCH_DB", &kb_db);
    std::env::set_var("OPENKB_VFS_ROOT", &vfs);
    // avoid embedding/rerank service calls during test
    std::env::set_var("OPENKB_EMBEDDING_BASE_URL", "http://127.0.0.1:9");
    std::env::set_var("OPENKB_RERANK_BASE_URL", "http://127.0.0.1:9");

    let kb = Arc::new(CliOpenKb::new("openkb"));
    let state = build_state(cfg(dir.path()), kb.clone() as Arc<dyn OpenKb>).unwrap();

    // 2 repeated failures -> rule
    for (i, err) in ["Command failed: exit 101", "Command failed: exit 202"]
        .iter()
        .enumerate()
    {
        let resp = engine::ingest_events(
            &state,
            vec![ev(
                &format!("err{i}"),
                "tool-error",
                None,
                None,
                Some("bash"),
                Some(err),
            )],
        )
        .await;
        assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    }
    let report = engine::run_improve(&state, true).await.unwrap();
    assert_eq!(report.rules.len(), 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let label = report.rules[0].label.clone();
    let stored = kb
        .memory_get(&label)
        .await
        .unwrap()
        .expect("rule stored in openkb");
    assert_eq!(stored["outcome"], "pending");
    assert!(stored["verify_by"].as_str().is_some());
    let traversed = kb.traverse(&label, 1, Some("evidenced_by")).await.unwrap();
    assert_eq!(traversed.len(), 2);
    assert!(traversed
        .iter()
        .all(|l| l["label"].as_str().unwrap().starts_with("ErrorEvent_")));
    let rules = fs::read_to_string(dir.path().join("agents/AGENTS.md")).unwrap();
    assert!(rules.contains(&label));
    assert!(rules.contains("<!-- openkb:auto-rules:start -->"));

    // 3 successful sessions -> skill draft
    for i in 1..=3 {
        let session = format!("s{i}");
        let resp = engine::ingest_events(
            &state,
            vec![
                ev(
                    &format!("start{i}"),
                    "session-start",
                    Some(&session),
                    Some("Explain this module"),
                    None,
                    None,
                ),
                ev(
                    &format!("call{i}"),
                    "tool-call",
                    Some(&session),
                    None,
                    Some("read"),
                    None,
                ),
                ev(
                    &format!("end{i}"),
                    "session-end",
                    Some(&session),
                    None,
                    None,
                    None,
                ),
            ],
        )
        .await;
        assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    }
    let report = engine::run_improve(&state, true).await.unwrap();
    assert_eq!(report.skills.len(), 1);
    assert!(report.skills[0].created, "{:?}", report.errors);
    let slug = &report.skills[0].slug;
    let draft = kb
        .memory_get(&format!("SkillDraft_{slug}"))
        .await
        .unwrap()
        .expect("draft stored in openkb");
    assert_eq!(draft["outcome"], "pending");
    let draft_traversed = kb
        .traverse(&format!("SkillDraft_{slug}"), 1, Some("derived_from"))
        .await
        .unwrap();
    assert_eq!(draft_traversed.len(), 3);
    assert!(draft_traversed
        .iter()
        .all(|l| l["label"].as_str().unwrap().starts_with("ReasoningTrace_")));
    assert!(dir
        .path()
        .join("agents/skills")
        .join(slug)
        .join("SKILL.md")
        .exists());

    // evidence blocks exist in openkb
    let recall = kb.recall("before_task", None).await.unwrap();
    assert!(recall.is_object());
    let context = engine::recall(&state, "before_task", None).await.unwrap();
    assert!(context["links"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["from"] == label));
    assert!(
        context["packet"]["truth"]["evidence_records"]
            .as_u64()
            .unwrap()
            >= 4
    );
    let db_size = fs::metadata(cache.join("memory.sqlite"))
        .map(|m| m.len())
        .unwrap_or(0);
    assert!(db_size > 0);
}
