use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use harness_service::config::Config;
use harness_service::db::Job;
use harness_service::engine::{self, EventInput};
use harness_service::normalize::normalize_task_signature;
use harness_service::openkb::{MemoryOpenKb, NewBlock, OpenKb, RelatedLink};
use harness_service::state::{build_state, AppState};
use serde_json::{json, Value};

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
    let kb = Arc::new(MemoryOpenKb::default());
    let state = build_state(test_config(dir), kb.clone() as Arc<dyn OpenKb>).unwrap();
    (state, kb)
}

fn event(id: &str, kind: &str) -> EventInput {
    EventInput {
        event_id: id.into(),
        kind: kind.into(),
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
    }
}

fn tool_error(id: &str, err: &str) -> EventInput {
    EventInput {
        tool: Some("bash".into()),
        target: Some("build".into()),
        error: Some(err.into()),
        workspace: Some("/tmp/harness-service".into()),
        ..event(id, "tool-error")
    }
}

fn session_start(session: &str, signature: &str) -> EventInput {
    EventInput {
        session_id: Some(session.into()),
        task_signature: Some(signature.into()),
        ..event(&format!("start-{session}"), "session-start")
    }
}

fn tool_call(session: &str, tool: &str) -> EventInput {
    EventInput {
        session_id: Some(session.into()),
        tool: Some(tool.into()),
        success: Some(true),
        ..event(&format!("call-{session}-{tool}"), "tool-call")
    }
}

fn session_end(session: &str) -> EventInput {
    EventInput {
        session_id: Some(session.into()),
        cost_ms: Some(10),
        workspace: Some("/tmp/harness-service".into()),
        ..event(&format!("end-{session}"), "session-end")
    }
}

fn draft_block(label: &str) -> NewBlock {
    NewBlock {
        label: label.into(),
        content: format!("content for {label}"),
        description: Some("test block".into()),
        tags: vec!["test".into()],
        importance: 0.7,
        memory_type: "error-pattern".into(),
        durability: Some("durable".into()),
        prediction: None,
        verify_by: None,
        outcome: Some("pending".into()),
        project: None,
        related_to: vec![],
    }
}

#[tokio::test]
async fn recall_session_attribution_dedupes_delivery_and_records_session_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());
    let label = "ErrorPattern_SessionAttribution";
    kb.memory_set(&draft_block(label)).await.unwrap();

    // session_start and before_task deliver the same block once.
    let value = engine::recall_with_query_session(&state, "session_start", None, None, Some("s1"))
        .await
        .unwrap();
    assert_eq!(engine::recall_labels(&value), vec![label.to_string()]);
    engine::recall_with_query_session(&state, "before_task", None, None, Some("s1"))
        .await
        .unwrap();
    let usage = |state: &AppState| -> Value {
        serde_json::from_str(
            &state
                .db
                .kv_get(&format!("promotion_usage:{label}"))
                .unwrap()
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(usage(&state)["delivered"], 1);

    let resp = engine::ingest_events(
        &state,
        vec![
            session_start("s1", "Fix attribution"),
            tool_call("s1", "bash"),
            session_end("s1"),
        ],
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let after = usage(&state);
    assert_eq!(after["delivered"], 1);
    assert_eq!(after["successes"], 1);
    assert_eq!(after["failures"], 0);
    let cleared: Value = serde_json::from_str(
        &state
            .db
            .kv_get("recall_delivery:session:s1")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cleared["labels"], json!([]));

    // A failed session records a failure; missing session-start still consumes.
    engine::recall_with_query_session(&state, "before_task", None, None, Some("s2"))
        .await
        .unwrap();
    let failed_end = EventInput {
        success: Some(false),
        ..session_end("s2")
    };
    let resp = engine::ingest_events(&state, vec![failed_end]).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let after = usage(&state);
    assert_eq!(after["delivered"], 2);
    assert_eq!(after["successes"], 1);
    assert_eq!(after["failures"], 1);
}

#[tokio::test]
async fn graph_evidence_links_and_context_packet_flow_through_recall() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());

    let resp = engine::ingest_events(
        &state,
        vec![
            tool_error("e1", "failed exit 101"),
            tool_error("e2", "failed exit 202"),
        ],
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let fp = state.db.counters("error_fingerprint").unwrap()[0]
        .key
        .clone();
    assert_eq!(
        state
            .db
            .evidence_labels("error_fingerprint", &fp, 10)
            .unwrap()
            .len(),
        2
    );

    let report = engine::run_improve(&state, true).await.unwrap();
    let rule_label = report.rules[0].label.clone();
    let rule_block = kb.get_sync(&rule_label).unwrap();
    let rule_links = rule_block["related_to"].as_array().unwrap();
    assert_eq!(rule_links.len(), 2);
    assert!(rule_links.iter().all(|l| l["relation"] == "evidenced_by"
        && l["label"].as_str().unwrap().starts_with("ErrorEvent_")));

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
    let signature = normalize_task_signature("Fix the Login Bug");
    assert_eq!(
        state
            .db
            .evidence_labels("task_trace", &signature, 10)
            .unwrap()
            .len(),
        3
    );
    let report = engine::run_improve(&state, true).await.unwrap();
    let skill_label = report.skills[0].label.clone();
    let skill_block = kb.get_sync(&skill_label).unwrap();
    let skill_links = skill_block["related_to"].as_array().unwrap();
    assert_eq!(skill_links.len(), 3);
    assert!(skill_links.iter().all(|l| l["relation"] == "derived_from"
        && l["label"].as_str().unwrap().starts_with("ReasoningTrace_")));

    let recall = engine::recall(&state, "before_task", None).await.unwrap();
    assert_eq!(recall["trigger"], "before_task");
    assert!(recall["context"].is_object());
    assert!(recall["context"]["error_counters"].as_u64().unwrap() >= 1);
    assert!(!recall["context"]["failure_fingerprints"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(recall["context"]["recent_events"].is_array());
    assert!(
        recall["context"]["failure_fingerprints"]
            .as_array()
            .unwrap()
            .len()
            <= 5
    );
    let links = recall["links"].as_array().unwrap();
    assert!(links.iter().any(
        |l| l["from"] == rule_label && l["label"].as_str().unwrap().starts_with("ErrorEvent_")
    ));
    assert!(links
        .iter()
        .any(|l| l["from"] == skill_label
            && l["label"].as_str().unwrap().starts_with("ReasoningTrace_")));
    assert_eq!(recall["entities"]["promotions"]["rule"], 1);
    assert_eq!(recall["entities"]["promotions"]["skill"], 1);
    assert!(
        recall["entities"]["evidence"]["task_trace"]
            .as_u64()
            .unwrap()
            >= 3
    );
    assert_eq!(recall["packet"]["truth"]["trigger"], "before_task");
    assert!(recall["packet"]["truth"]["entity_count"].as_u64().unwrap() >= 2);
    assert_eq!(recall["packet"]["truth"]["links"], links.len());
    assert!(links.iter().all(|l| l["relation"].is_string()));
    assert!(recall["packet"]["matters_now"]["failures"].is_array());
    assert!(recall["packet"]["next"].is_array());
}

#[tokio::test]
async fn recall_graph_is_project_scoped_and_carries_relation() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());
    let mut start = draft_block("start");
    start.project = Some("projA".into());
    start.related_to = vec![
        RelatedLink {
            label: "other".into(),
            relation: "evidenced_by".into(),
        },
        RelatedLink {
            label: "shared".into(),
            relation: "derived_from".into(),
        },
    ];
    let mut other = draft_block("other");
    other.project = Some("projB".into());
    let shared = draft_block("shared");
    kb.memory_set(&start).await.unwrap();
    kb.memory_set(&other).await.unwrap();
    kb.memory_set(&shared).await.unwrap();

    let recall = engine::recall(&state, "before_task", Some("projA"))
        .await
        .unwrap();
    let labels: Vec<&str> = recall["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["label"].as_str())
        .collect();
    assert_eq!(labels, vec!["shared", "start"]);
    let links = recall["links"].as_array().unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["from"], "start");
    assert_eq!(links[0]["label"], "shared");
    assert_eq!(links[0]["relation"], "derived_from");
}

#[tokio::test]
async fn recall_context_bounds_failure_fingerprints() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _kb) = build(dir.path());
    for i in 0..8 {
        state
            .db
            .bump_error_counter(&format!("fp_{i}"), "bash", "build", "boom")
            .unwrap();
    }
    state
        .db
        .bump_error_counter("fp_hot", "bash", "build", "boom")
        .unwrap();
    state
        .db
        .bump_error_counter("fp_hot", "bash", "build", "boom")
        .unwrap();

    let recall = engine::recall(&state, "before_task", None).await.unwrap();
    assert_eq!(recall["context"]["error_counters"].as_u64(), Some(9));
    let fingerprints = recall["context"]["failure_fingerprints"]
        .as_array()
        .unwrap();
    assert_eq!(fingerprints.len(), 5);
    assert_eq!(fingerprints[0], "fp_hot");
    let failures = recall["packet"]["matters_now"]["failures"]
        .as_array()
        .unwrap();
    assert_eq!(failures.len(), 5);
    assert_eq!(failures[0]["fingerprint"], "fp_hot");
    assert_eq!(failures[0]["failures"].as_u64(), Some(2));
}

#[tokio::test]
async fn refuted_rules_are_excluded_from_rules_file() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _kb) = build(dir.path());
    engine::ingest_events(
        &state,
        vec![
            tool_error("v1", "failed exit 101"),
            tool_error("v2", "failed exit 202"),
        ],
    )
    .await;
    let report = engine::run_improve(&state, true).await.unwrap();
    let rule = &report.rules[0];
    let path = state.config.rules_file();
    let initial = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(initial.contains(&rule.label), "initial={initial}");
    state
        .db
        .upsert_promotion(
            &rule.label,
            "rule",
            &rule.fingerprint,
            Some("2000-01-01"),
            Some("refuted"),
            Some("hash"),
        )
        .unwrap();
    engine::refresh_rules_file(&state).unwrap();
    let after = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(!after.contains(&rule.label), "after={after}");
}

#[tokio::test]
async fn auto_verify_due_confirms_or_refutes_and_archives_refuted_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());

    // Refuted rule: failures exceeded the promotion baseline.
    let fp = "due_rule_fp";
    let rule_label = format!("ErrorPattern_Auto_{fp}");
    state
        .db
        .bump_error_counter(fp, "bash", "build", "boom")
        .unwrap();
    state
        .db
        .bump_error_counter(fp, "bash", "build", "boom")
        .unwrap();
    kb.memory_set(&draft_block(&rule_label)).await.unwrap();
    state
        .db
        .upsert_promotion(
            &rule_label,
            "rule",
            fp,
            Some("2000-01-01"),
            Some("pending"),
            Some("hash"),
        )
        .unwrap();
    state.db.upsert_baseline(&rule_label, 1, 0).unwrap();
    let rule_review = state
        .db
        .create_review("rule", &rule_label, "Verify rule", "pred", "2000-01-01")
        .unwrap();

    // Confirmed rule: failure count did not exceed the baseline.
    let ok_fp = "ok_rule_fp";
    let ok_label = format!("ErrorPattern_Auto_{ok_fp}");
    state
        .db
        .bump_error_counter(ok_fp, "bash", "build", "ok err")
        .unwrap();
    state
        .db
        .upsert_promotion(
            &ok_label,
            "rule",
            ok_fp,
            Some("2000-01-01"),
            Some("pending"),
            Some("hash"),
        )
        .unwrap();
    state.db.upsert_baseline(&ok_label, 1, 0).unwrap();
    let ok_review = state
        .db
        .create_review("rule", &ok_label, "Verify ok rule", "pred", "2000-01-01")
        .unwrap();

    // Confirmed skill: successful traces increased past the baseline.
    let sig = normalize_task_signature("Fix the Skill Bug");
    for _ in 0..4 {
        state
            .db
            .bump_trace_counter(&sig, true, "bash", "strategy")
            .unwrap();
    }
    let skill_label = format!("SkillDraft_{}", harness_service::artifact::skill_slug(&sig));
    state
        .db
        .upsert_promotion(
            &skill_label,
            "skill",
            &sig,
            Some("2000-01-01"),
            Some("pending"),
            Some("hash"),
        )
        .unwrap();
    state.db.upsert_baseline(&skill_label, 0, 3).unwrap();
    let skill_review = state
        .db
        .create_review("skill", &skill_label, "Verify skill", "pred", "2000-01-01")
        .unwrap();

    // Usage observation is required for confirmation: both rules were
    // delivered, and the skill was delivered with an observed success.
    engine::record_recall_delivery(&state.db, "verify-refuted", &[rule_label.clone()]);
    engine::record_recall_delivery(&state.db, "verify-ok", &[ok_label.clone()]);
    engine::record_recall_delivery(&state.db, "verify-skill", &[skill_label.clone()]);
    state
        .db
        .kv_set(
            &format!("promotion_usage:{skill_label}"),
            &json!({"delivered": 1, "successes": 1, "failures": 0}).to_string(),
        )
        .unwrap();

    let report = engine::auto_verify_due(&state).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.checked, 3);
    assert_eq!(report.refuted, vec![rule_label.clone()]);
    assert_eq!(report.confirmed.len(), 2);
    assert_eq!(
        state.db.get_review(rule_review).unwrap().unwrap().outcome,
        "refuted"
    );
    assert_eq!(
        state.db.get_review(ok_review).unwrap().unwrap().outcome,
        "confirmed"
    );
    assert_eq!(
        state.db.get_review(skill_review).unwrap().unwrap().outcome,
        "confirmed"
    );
    assert_eq!(
        state
            .db
            .get_promotion(&rule_label)
            .unwrap()
            .unwrap()
            .outcome
            .as_deref(),
        Some("refuted")
    );
    assert_eq!(kb.get_sync(&rule_label).unwrap()["outcome"], "refuted");
    assert_eq!(kb.get_sync(&rule_label).unwrap()["archived"], true);
}

#[tokio::test]
async fn record_execution_writes_trace_and_failure_feedback() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());

    let failed = Job {
        id: "job_fail_1".into(),
        idempotency_key: None,
        executor: "claude".into(),
        prompt: "Ship the release".into(),
        workspace: Some("/tmp/demo-project".into()),
        status: "failed".into(),
        approval_required: false,
        approved: None,
        result: None,
        error: Some("exit 2".into()),
        exit_code: Some(2),
        requester: None,
        options: json!({}),
        created_at: "2026-12-25T00:00:00Z".into(),
        started_at: None,
        finished_at: None,
    };
    engine::record_execution(&state.db, state.openkb.as_ref(), &failed).await;
    let sig = normalize_task_signature("Ship the release");
    let trace_counter = state.db.counter("task_trace", &sig).unwrap().unwrap();
    assert_eq!(trace_counter.failures, 1);
    assert_eq!(
        state
            .db
            .evidence_labels("task_trace", &sig, 10)
            .unwrap()
            .len(),
        1
    );
    let errors = state.db.counters("error_fingerprint").unwrap();
    assert_eq!(errors.len(), 1);
    let fp = errors[0].key.clone();
    assert_eq!(
        state
            .db
            .evidence_labels("error_fingerprint", &fp, 10)
            .unwrap()
            .len(),
        1
    );
    assert!(kb.get_sync("ReasoningTrace_job_job_fail_1").is_some());
    assert!(kb
        .labels()
        .iter()
        .any(|l| l.starts_with(&format!("ErrorEvent_{fp}_"))));

    let succeeded = Job {
        id: "job_ok_1".into(),
        prompt: "Document the module".into(),
        status: "succeeded".into(),
        error: None,
        exit_code: Some(0),
        ..failed
    };
    engine::record_execution(&state.db, state.openkb.as_ref(), &succeeded).await;
    let ok_sig = normalize_task_signature("Document the module");
    assert_eq!(
        state
            .db
            .counter("task_trace", &ok_sig)
            .unwrap()
            .unwrap()
            .successes,
        1
    );
    assert_eq!(state.db.counters("error_fingerprint").unwrap().len(), 1);
}

#[tokio::test]
async fn repeated_failures_against_verified_rule_create_contradiction_review() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _kb) = build(dir.path());
    engine::ingest_events(
        &state,
        vec![
            tool_error("c1", "failed exit 101"),
            tool_error("c2", "failed exit 202"),
        ],
    )
    .await;
    let report = engine::run_improve(&state, true).await.unwrap();
    let label = report.rules[0].label.clone();
    let review = state.db.list_reviews("pending").unwrap().remove(0);
    engine::update_review_outcome(&state, review.id, "passed", Some("ok"))
        .await
        .unwrap();

    engine::ingest_events(&state, vec![tool_error("c3", "failed exit 303")]).await;
    engine::run_improve(&state, true).await.unwrap();
    let reviews = state.db.list_reviews("all").unwrap();
    let contradiction: Vec<_> = reviews
        .iter()
        .filter(|r| r.kind == "contradiction" && r.label.as_deref() == Some(label.as_str()))
        .collect();
    assert_eq!(contradiction.len(), 1);
    let _: Value = json!(contradiction[0].outcome);
}

struct SectionKb {
    response: Value,
}

#[async_trait]
impl OpenKb for SectionKb {
    async fn memory_set(&self, _block: &NewBlock) -> Result<(), String> {
        Ok(())
    }
    async fn memory_get(&self, _label: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }
    async fn memory_update_outcome(&self, _label: &str, _outcome: &str) -> Result<(), String> {
        Ok(())
    }
    async fn memory_archive(&self, _label: &str, _archived: bool) -> Result<(), String> {
        Ok(())
    }
    async fn traverse(
        &self,
        label: &str,
        _depth: u32,
        _relation: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        Ok(vec![
            json!({"label": format!("{label}-neighbor"), "depth": 1}),
        ])
    }
    async fn recall(&self, _trigger: &str, _project: Option<&str>) -> Result<Value, String> {
        Ok(self.response.clone())
    }
}

fn section_blocks(prefix: &str) -> Vec<Value> {
    (1..=4)
        .map(|i| json!({"label": format!("{prefix}-{i}"), "content": "short content"}))
        .collect()
}

#[tokio::test]
async fn recall_cap_truncates_and_limits_flat_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.recall_max_chars = 100_000;
    cfg.recall_max_block_chars = 100;
    cfg.recall_max_blocks = 3;
    cfg.recall_max_section_blocks = 2;
    let kb = Arc::new(MemoryOpenKb::default());
    for i in 0..5 {
        let mut block = draft_block(&format!("flat-{i}"));
        block.content = "x".repeat(500);
        kb.memory_set(&block).await.unwrap();
    }
    let state = build_state(cfg, kb.clone() as Arc<dyn OpenKb>).unwrap();
    let recall = engine::recall(&state, "before_task", None).await.unwrap();
    assert_eq!(recall["trigger"], "before_task");
    let blocks = recall["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 3);
    for block in blocks {
        assert_eq!(block["truncated"], true);
        assert_eq!(block["original_chars"], 500);
        let content = block["content"].as_str().unwrap();
        assert!(content.chars().count() <= 100);
        assert!(content.contains("truncated"));
    }
    let tr = &recall["truncation"];
    assert_eq!(tr["truncated"], true);
    assert_eq!(tr["original_blocks"], 5);
    assert_eq!(tr["served_blocks"], 3);
    assert_eq!(tr["omitted_blocks"], 2);
    assert_eq!(tr["truncated_blocks"], 3);
    assert_eq!(tr["budget_exhausted"], false);
    assert!(tr["payload_chars"].as_u64().unwrap() <= 100_000);
    assert_eq!(recall["packet"]["truth"]["recall_truncated"], true);
    assert_eq!(recall["packet"]["truth"]["recall_served_blocks"], 3);
    assert_eq!(recall["packet"]["truth"]["recall_omitted_blocks"], 2);
}

#[tokio::test]
async fn recall_cap_round_robins_real_sections_and_caps_each_section() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.recall_max_chars = 100_000;
    cfg.recall_max_block_chars = 2000;
    cfg.recall_max_blocks = 6;
    cfg.recall_max_section_blocks = 2;
    let response = json!({
        "status": "ok",
        "result": {
            "analyses": section_blocks("a"),
            "error_patterns": section_blocks("e"),
            "preferences": section_blocks("p"),
        }
    });
    let kb = Arc::new(SectionKb { response });
    let state = build_state(cfg, kb as Arc<dyn OpenKb>).unwrap();
    let recall = engine::recall(&state, "before_task", None).await.unwrap();
    assert_eq!(recall["status"], "ok");
    let result = recall["result"].as_object().unwrap();
    for key in ["analyses", "error_patterns", "preferences"] {
        assert_eq!(result[key].as_array().unwrap().len(), 2);
    }
    let tr = &recall["truncation"];
    assert_eq!(tr["truncated"], true);
    assert_eq!(tr["original_blocks"], 12);
    assert_eq!(tr["served_blocks"], 6);
    assert_eq!(tr["omitted_blocks"], 6);
    assert_eq!(tr["truncated_blocks"], 0);
    assert_eq!(tr["budget_exhausted"], false);
    let links = recall["links"].as_array().unwrap();
    assert_eq!(links.len(), 6);
    for bad in ["a-3", "a-4", "e-3", "e-4", "p-3", "p-4"] {
        assert!(!links.iter().any(|l| l["from"] == bad));
    }
    assert_eq!(recall["packet"]["truth"]["recall_truncated"], true);
    assert_eq!(recall["packet"]["truth"]["recall_served_blocks"], 6);
    assert_eq!(recall["packet"]["truth"]["recall_omitted_blocks"], 6);
}

#[tokio::test]
async fn recall_cap_enforces_total_payload_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.recall_max_chars = 300;
    cfg.recall_max_block_chars = 100;
    cfg.recall_max_blocks = 10;
    cfg.recall_max_section_blocks = 10;
    let blocks: Vec<Value> = (0..5)
        .map(|i| json!({"label": format!("k{i}"), "content": "y".repeat(150)}))
        .collect();
    let response = json!({"status": "ok", "result": {"analyses": blocks}});
    let kb = Arc::new(SectionKb { response });
    let state = build_state(cfg, kb as Arc<dyn OpenKb>).unwrap();
    let recall = engine::recall(&state, "before_task", None).await.unwrap();
    let served = recall["result"]["analyses"].as_array().unwrap();
    let tr = &recall["truncation"];
    assert_eq!(tr["budget_exhausted"], true);
    assert_eq!(tr["truncated"], true);
    assert!(!served.is_empty() && served.len() < 5);
    assert_eq!(tr["served_blocks"].as_u64().unwrap() as usize, served.len());
    assert_eq!(
        tr["omitted_blocks"].as_u64().unwrap() as usize,
        5 - served.len()
    );
    assert!(tr["payload_chars"].as_u64().unwrap() <= 300);
    for block in served {
        assert_eq!(block["truncated"], true);
        assert_eq!(block["original_chars"], 150);
        assert!(block["content"].as_str().unwrap().chars().count() <= 100);
    }
    assert!(recall["links"].as_array().unwrap().len() <= served.len());
    assert_eq!(
        recall["packet"]["truth"]["recall_served_blocks"]
            .as_u64()
            .unwrap() as usize,
        served.len()
    );
    assert_eq!(
        recall["packet"]["truth"]["recall_omitted_blocks"]
            .as_u64()
            .unwrap() as usize,
        5 - served.len()
    );
}

struct FlakyKb {
    inner: MemoryOpenKb,
    fail: AtomicBool,
}

#[async_trait]
impl OpenKb for FlakyKb {
    async fn memory_set(&self, block: &NewBlock) -> Result<(), String> {
        if self.fail.load(Ordering::SeqCst) {
            Err("openkb offline".into())
        } else {
            self.inner.memory_set(block).await
        }
    }
    async fn memory_get(&self, label: &str) -> Result<Option<Value>, String> {
        self.inner.memory_get(label).await
    }
    async fn memory_update_outcome(&self, label: &str, outcome: &str) -> Result<(), String> {
        self.inner.memory_update_outcome(label, outcome).await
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
    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String> {
        self.inner.recall(trigger, project).await
    }
}

fn terminal_job(id: &str) -> Job {
    Job {
        id: id.into(),
        idempotency_key: None,
        executor: "claude".into(),
        prompt: "Build release artifacts".into(),
        workspace: Some("/tmp/release-project".into()),
        status: "failed".into(),
        approval_required: false,
        approved: None,
        result: None,
        error: Some("compile failed".into()),
        exit_code: Some(1),
        requester: None,
        options: json!({}),
        created_at: "2026-12-26T00:00:00Z".into(),
        started_at: None,
        finished_at: None,
    }
}

#[tokio::test]
async fn record_execution_counts_feedback_once_during_openkb_outage() {
    let dir = tempfile::tempdir().unwrap();
    let kb = Arc::new(FlakyKb {
        inner: MemoryOpenKb::default(),
        fail: AtomicBool::new(true),
    });
    let state = build_state(test_config(dir.path()), kb.clone()).unwrap();
    let job = terminal_job("job-outage-1");

    engine::record_execution(&state.db, kb.as_ref(), &job).await;
    let sig = normalize_task_signature(&job.prompt);
    assert_eq!(
        state
            .db
            .counter("task_trace", &sig)
            .unwrap()
            .unwrap()
            .failures,
        1
    );
    let errors = state.db.counters("error_fingerprint").unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].failures, 1);
    assert!(state
        .db
        .evidence_labels("task_trace", &sig, 10)
        .unwrap()
        .is_empty());

    kb.fail.store(false, Ordering::SeqCst);
    engine::record_execution(&state.db, kb.as_ref(), &job).await;
    assert_eq!(
        state
            .db
            .counter("task_trace", &sig)
            .unwrap()
            .unwrap()
            .failures,
        1
    );
    assert_eq!(
        state.db.counters("error_fingerprint").unwrap()[0].failures,
        1
    );
    assert!(state
        .db
        .evidence_labels("task_trace", &sig, 10)
        .unwrap()
        .is_empty());

    let recovered_job = terminal_job("job-outage-2");
    engine::record_execution(&state.db, kb.as_ref(), &recovered_job).await;
    assert_eq!(
        state
            .db
            .counter("task_trace", &sig)
            .unwrap()
            .unwrap()
            .failures,
        2
    );
    assert_eq!(
        state.db.counters("error_fingerprint").unwrap()[0].failures,
        2
    );
    assert_eq!(
        state
            .db
            .evidence_labels("task_trace", &sig, 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        state
            .db
            .evidence_labels("error_fingerprint", &errors[0].key, 10)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn passed_rule_keeps_promotion_and_baseline_while_contradiction_is_reviewed() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());
    engine::ingest_events(
        &state,
        vec![
            tool_error("v1", "failed exit 101"),
            tool_error("v2", "failed exit 202"),
        ],
    )
    .await;
    let report = engine::run_improve(&state, true).await.unwrap();
    let label = report.rules[0].label.clone();
    let initial_review = state
        .db
        .list_reviews("pending")
        .unwrap()
        .into_iter()
        .find(|r| r.kind == "rule" && r.label.as_deref() == Some(label.as_str()))
        .unwrap();
    engine::update_review_outcome(&state, initial_review.id, "passed", None)
        .await
        .unwrap();
    assert_eq!(state.db.get_baseline(&label).unwrap(), Some((2, 0)));

    engine::ingest_events(&state, vec![tool_error("v3", "failed exit 303")]).await;
    engine::run_improve(&state, true).await.unwrap();
    engine::run_improve(&state, true).await.unwrap();

    assert_eq!(state.db.get_baseline(&label).unwrap(), Some((2, 0)));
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
    let block = kb.get_sync(&label).unwrap();
    assert_eq!(block["outcome"], "passed");
    assert_ne!(block["archived"], true);

    let reviews = state.db.list_reviews("all").unwrap();
    let pending_rule_reviews = reviews
        .iter()
        .filter(|r| {
            r.kind == "rule" && r.outcome == "pending" && r.label.as_deref() == Some(label.as_str())
        })
        .count();
    let pending_contradictions: Vec<_> = reviews
        .iter()
        .filter(|r| {
            r.kind == "contradiction"
                && r.outcome == "pending"
                && r.label.as_deref() == Some(label.as_str())
        })
        .collect();
    assert_eq!(pending_rule_reviews, 0);
    assert_eq!(pending_contradictions.len(), 1);

    engine::update_review_outcome(&state, pending_contradictions[0].id, "passed", None)
        .await
        .unwrap();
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
    assert_eq!(kb.get_sync(&label).unwrap()["outcome"], "passed");
    assert_eq!(state.db.get_baseline(&label).unwrap(), Some((3, 0)));

    engine::run_improve(&state, true).await.unwrap();
    let reviews = state.db.list_reviews("pending").unwrap();
    assert!(!reviews
        .iter()
        .any(|r| r.kind == "contradiction" && r.label.as_deref() == Some(label.as_str())));
}

#[tokio::test]
async fn auto_verify_skips_mismatched_and_missing_counters_and_resolves_legacy_skill_key() {
    let dir = tempfile::tempdir().unwrap();
    let (state, kb) = build(dir.path());

    let missing_fp = "no_such_counter";
    let rule_label = format!("ErrorPattern_Auto_{missing_fp}");
    kb.memory_set(&draft_block(&rule_label)).await.unwrap();
    state
        .db
        .upsert_promotion(
            &rule_label,
            "rule",
            missing_fp,
            Some("2000-01-01"),
            Some("pending"),
            Some("h"),
        )
        .unwrap();
    state.db.upsert_baseline(&rule_label, 1, 0).unwrap();
    let missing_review = state
        .db
        .create_review("rule", &rule_label, "Missing counter", "p", "2000-01-01")
        .unwrap();
    let contradiction_review = state
        .db
        .create_review(
            "contradiction",
            &rule_label,
            "Contradiction",
            "p",
            "2000-01-01",
        )
        .unwrap();

    let sig = normalize_task_signature("Legacy Skill Promotion");
    for _ in 0..4 {
        state
            .db
            .bump_trace_counter(&sig, true, "bash", "strategy")
            .unwrap();
    }
    let slug = harness_service::artifact::skill_slug(&sig);
    let skill_label = format!("SkillDraft_{slug}");
    state
        .db
        .upsert_promotion(
            &skill_label,
            "skill",
            &slug,
            Some("2000-01-01"),
            Some("pending"),
            Some("h"),
        )
        .unwrap();
    state.db.upsert_baseline(&skill_label, 0, 3).unwrap();
    let skill_review = state
        .db
        .create_review("skill", &skill_label, "Legacy skill", "p", "2000-01-01")
        .unwrap();

    engine::record_recall_delivery(&state.db, "verify-legacy-skill", &[skill_label.clone()]);
    state
        .db
        .kv_set(
            &format!("promotion_usage:{skill_label}"),
            &json!({"delivered": 1, "successes": 1, "failures": 0}).to_string(),
        )
        .unwrap();
    let report = engine::auto_verify_due(&state).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.checked, 1);
    assert_eq!(report.confirmed, vec![skill_label.clone()]);
    assert_eq!(report.refuted.len(), 0);
    assert_eq!(report.skipped, 2);
    assert_eq!(
        state
            .db
            .get_review(missing_review)
            .unwrap()
            .unwrap()
            .outcome,
        "pending"
    );
    assert_eq!(
        state
            .db
            .get_review(contradiction_review)
            .unwrap()
            .unwrap()
            .outcome,
        "pending"
    );
    assert_eq!(
        state.db.get_review(skill_review).unwrap().unwrap().outcome,
        "confirmed"
    );
    assert_eq!(
        state.db.get_promotion(&skill_label).unwrap().unwrap().key,
        sig
    );
    assert_eq!(kb.get_sync(&rule_label).unwrap()["outcome"], "pending");
    assert_ne!(kb.get_sync(&rule_label).unwrap()["archived"], true);
}
