use std::fs;
use std::sync::Arc;

use harness_service::config::Config;
use harness_service::engine::{self, EventInput};
use harness_service::openkb::{MemoryOpenKb, OpenKb};
use harness_service::state::{build_state, AppState};

fn test_config(dir: &std::path::Path) -> Config {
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

fn build(dir: &std::path::Path) -> (Arc<AppState>, Arc<MemoryOpenKb>) {
    let cfg = test_config(dir);
    let kb = Arc::new(MemoryOpenKb::default());
    let state = build_state(cfg, kb.clone() as Arc<dyn OpenKb>).unwrap();
    (state, kb)
}

fn tool_error(event_id: &str, error: &str) -> EventInput {
    EventInput {
        event_id: event_id.into(),
        kind: "tool-error".into(),
        session_id: None,
        task_signature: None,
        prompt: None,
        content: None,
        tool: Some("bash".into()),
        target: Some("cargo test".into()),
        error: Some(error.into()),
        fingerprint: None,
        success: None,
        cost_ms: None,
        tools: vec![],
        workspace: None,
        payload: None,
    }
}

fn session_start(session: &str, signature: &str) -> EventInput {
    EventInput {
        event_id: format!("start-{session}"),
        kind: "session-start".into(),
        session_id: Some(session.into()),
        task_signature: Some(signature.into()),
        prompt: None,
        content: None,
        tool: None,
        target: None,
        error: None,
        fingerprint: None,
        success: None,
        cost_ms: None,
        tools: vec![],
        workspace: None,
        payload: None,
    }
}

fn tool_call(session: &str, tool: &str) -> EventInput {
    EventInput {
        event_id: format!("call-{session}-{tool}"),
        kind: "tool-call".into(),
        session_id: Some(session.into()),
        task_signature: None,
        prompt: None,
        content: None,
        tool: Some(tool.into()),
        target: None,
        error: None,
        fingerprint: None,
        success: Some(true),
        cost_ms: None,
        tools: vec![],
        workspace: None,
        payload: None,
    }
}

fn session_end(session: &str) -> EventInput {
    EventInput {
        event_id: format!("end-{session}"),
        kind: "session-end".into(),
        session_id: Some(session.into()),
        task_signature: None,
        prompt: None,
        content: None,
        tool: None,
        target: None,
        error: None,
        fingerprint: None,
        success: None,
        cost_ms: Some(10),
        tools: vec![],
        workspace: None,
        payload: None,
    }
}

#[tokio::test]
async fn repeated_errors_promote_idempotently_with_markers_and_review() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(agents.join("AGENTS.md"), "# Rules\n\nkeep this line\n").unwrap();
    let (state, kb) = build(dir.path());

    let resp = engine::ingest_events(
        &state,
        vec![
            tool_error("e1", "failed exit 101"),
            tool_error("e2", "failed exit 202"),
        ],
    )
    .await;
    assert_eq!(resp.processed, 2);
    assert!(resp.errors.is_empty());

    // duplicate event is ignored
    let dup = engine::ingest_events(&state, vec![tool_error("e2", "failed exit 202")]).await;
    assert_eq!(dup.duplicates, 1);
    assert_eq!(dup.processed, 0);

    // threshold is 2, so only pending candidate before apply
    let st = engine::status(&state).unwrap();
    assert_eq!(st.error_fingerprints, 1);
    assert_eq!(st.pending_rules, 1);

    let dry = engine::run_improve(&state, false).await.unwrap();
    assert_eq!(dry.rules.len(), 1);
    assert!(!dry.rules[0].written);
    assert_eq!(kb.count(), 2); // only error-event blocks
    assert!(!fs::read_to_string(agents.join("AGENTS.md"))
        .unwrap()
        .contains("auto-rules"));

    let applied = engine::run_improve(&state, true).await.unwrap();
    assert_eq!(applied.rules.len(), 1);
    assert!(applied.rules[0].written);
    assert!(applied.rules_file_updated);
    let label = applied.rules[0].label.clone();
    assert!(label.starts_with("ErrorPattern_Auto_"));
    let block = kb.get_sync(&label).expect("rule block");
    assert_eq!(block["outcome"], "pending");
    assert!(block["verify_by"].as_str().unwrap().len() == 10);
    assert!(block["prediction"].as_str().unwrap().contains(&label));

    let rules_text = fs::read_to_string(agents.join("AGENTS.md")).unwrap();
    assert!(rules_text.starts_with("# Rules\n\nkeep this line\n"));
    assert!(rules_text.contains("<!-- openkb:auto-rules:start -->"));
    assert!(rules_text.contains(&label));

    let pending = state.db.list_reviews("pending").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, "rule");

    // re-run apply is idempotent: no new block, no file change, no duplicate review
    let count_before = kb.count();
    let text_before = fs::read_to_string(agents.join("AGENTS.md")).unwrap();
    let rerun = engine::run_improve(&state, true).await.unwrap();
    assert!(!rerun.rules[0].written);
    assert!(!rerun.rules_file_updated);
    assert_eq!(kb.count(), count_before);
    assert_eq!(
        fs::read_to_string(agents.join("AGENTS.md")).unwrap(),
        text_before
    );
    assert_eq!(state.db.list_reviews("pending").unwrap().len(), 1);

    // review outcome propagates to openkb + promotion
    let updated = engine::update_review_outcome(&state, pending[0].id, "passed", Some("ok"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.outcome, "passed");
    assert_eq!(kb.get_sync(&label).unwrap()["outcome"], "passed");
    assert_eq!(
        state
            .db
            .get_promotion(&label)
            .unwrap()
            .unwrap()
            .outcome
            .as_deref(),
        Some("passed")
    );
}

#[tokio::test]
async fn repeated_success_traces_create_skill_draft_once() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());

    for i in 1..=3 {
        let session = format!("s{i}");
        let resp = engine::ingest_events(
            &state,
            vec![
                session_start(&session, "Fix the Login Bug"),
                tool_call(&session, "bash"),
                session_end(&session),
            ],
        )
        .await;
        assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    }

    let dry = engine::run_improve(&state, false).await.unwrap();
    assert_eq!(dry.skills.len(), 1);
    assert!(!dry.skills[0].created);
    assert!(!dir
        .path()
        .join("agents/skills/auto-fix-the-login-bug/SKILL.md")
        .exists());

    let applied = engine::run_improve(&state, true).await.unwrap();
    assert_eq!(applied.skills.len(), 1);
    assert!(applied.skills[0].created);
    let slug = &applied.skills[0].slug;
    assert_eq!(slug, "auto-fix-the-login-bug");
    let path = dir.path().join("agents/skills").join(slug).join("SKILL.md");
    assert!(path.exists());
    let content = fs::read_to_string(&path).unwrap();
    assert!(content.contains("name: auto-fix-the-login-bug"));
    let draft = kb
        .get_sync(&format!("SkillDraft_{slug}"))
        .expect("draft block");
    assert_eq!(draft["outcome"], "pending");
    assert_eq!(state.db.list_reviews("pending").unwrap().len(), 1);

    let before = fs::read_to_string(&path).unwrap();
    let count_before = kb.count();
    let rerun = engine::run_improve(&state, true).await.unwrap();
    assert!(!rerun.skills[0].created);
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    assert_eq!(kb.count(), count_before);
    assert_eq!(state.db.list_reviews("pending").unwrap().len(), 1);
}

#[tokio::test]
async fn existing_manual_auto_skill_is_never_overwritten_or_claimed() {
    let dir = tempfile::tempdir().unwrap();
    let manual_dir = dir.path().join("agents/skills/auto-manual-skill");
    fs::create_dir_all(&manual_dir).unwrap();
    fs::write(manual_dir.join("SKILL.md"), "manual skill").unwrap();
    let (state, kb) = build(dir.path());

    for i in 1..=3 {
        let session = format!("m{i}");
        engine::ingest_events(
            &state,
            vec![
                session_start(&session, "manual skill"),
                tool_call(&session, "bash"),
                session_end(&session),
            ],
        )
        .await;
    }
    let report = engine::run_improve(&state, true).await.unwrap();
    assert_eq!(report.skills.len(), 1);
    assert!(report.skills[0].collision);
    assert!(!report.skills[0].created);
    assert_eq!(
        fs::read_to_string(manual_dir.join("SKILL.md")).unwrap(),
        "manual skill"
    );
    assert!(kb.get_sync("SkillDraft_auto-manual-skill").is_none());
    assert!(state.db.list_reviews("pending").unwrap().is_empty());
}

#[tokio::test]
async fn user_correction_events_count_toward_error_rules() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _kb) = build(dir.path());
    for (i, msg) in ["no, use tabs at line 10", "no, use tabs at line 20"]
        .iter()
        .enumerate()
    {
        let ev = EventInput {
            event_id: format!("corr{i}"),
            kind: "user-correction".into(),
            session_id: Some(format!("s{i}")),
            task_signature: None,
            prompt: None,
            content: Some((*msg).into()),
            tool: None,
            target: None,
            error: None,
            fingerprint: None,
            success: None,
            cost_ms: None,
            tools: vec![],
            workspace: None,
            payload: None,
        };
        let resp = engine::ingest_events(&state, vec![ev]).await;
        assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    }
    let dry = engine::run_improve(&state, false).await.unwrap();
    assert_eq!(dry.rules.len(), 1);
    assert_eq!(dry.rules[0].count, 2);
}

#[tokio::test]
async fn unknown_event_reports_error_and_is_retryable() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _kb) = build(dir.path());
    let ev = EventInput {
        event_id: "bad-1".into(),
        kind: "weird".into(),
        session_id: None,
        task_signature: None,
        prompt: None,
        content: None,
        tool: None,
        target: None,
        error: None,
        fingerprint: None,
        success: None,
        cost_ms: None,
        tools: vec![],
        workspace: None,
        payload: None,
    };
    let resp = engine::ingest_events(&state, vec![ev]).await;
    assert_eq!(resp.processed, 0);
    assert_eq!(resp.errors.len(), 1);
    assert!(!state.db.event_was_processed("bad-1").unwrap());
}
