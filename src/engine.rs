use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::artifact;
use crate::db::{date_plus_days, now_rfc3339, Counter, Job, Review};
use crate::normalize::{
    build_correction_fingerprint, build_error_fingerprint, hash16, normalize_task_signature,
    one_line, safe_token, sanitize_fingerprint,
};
use crate::openkb::NewBlock;
use crate::state::AppState;

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct EventInput {
    pub event_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub task_signature: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub success: Option<bool>,
    #[serde(default)]
    pub cost_ms: Option<u64>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum EventRequest {
    Batch { events: Vec<EventInput> },
    Single(Box<EventInput>),
}

impl EventRequest {
    pub fn into_events(self) -> Vec<EventInput> {
        match self {
            EventRequest::Batch { events } => events,
            EventRequest::Single(ev) => vec![*ev],
        }
    }
}

#[derive(Serialize, Debug, Default)]
pub struct EventsResponse {
    pub accepted: usize,
    pub duplicates: usize,
    pub processed: usize,
    pub errors: Vec<String>,
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

fn event_text(ev: &EventInput) -> String {
    ev.error
        .clone()
        .or_else(|| ev.content.clone())
        .or_else(|| ev.prompt.clone())
        .or_else(|| {
            ev.payload
                .as_ref()
                .and_then(|p| p.get("content").or_else(|| p.get("error")).or_else(|| p.get("text")))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

fn clamp_event(ev: &mut EventInput) {
    // Oversized hook payloads (e.g. injected prompt context) must not reach
    // openkb CLI args or state DB payloads.
    const MAX_TEXT: usize = 2000;
    for v in [&mut ev.content, &mut ev.error, &mut ev.prompt]
        .into_iter()
        .flatten()
    {
        if v.chars().count() > MAX_TEXT {
            *v = truncate_chars(v, MAX_TEXT);
        }
    }
    if let Some(target) = &mut ev.target {
        if target.chars().count() > 500 {
            *target = truncate_chars(target, 500);
        }
    }
}

fn event_project(ev: &EventInput) -> Option<String> {
    let ws = ev.workspace.as_deref()?.trim().trim_end_matches('/');
    std::path::Path::new(ws)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
}

fn filter_recall_for_project(mut value: Value, project: &str) -> Value {
    fn keep_only_project(arr: &mut Vec<Value>, project: &str) {
        arr.retain(|b| b.get("project").and_then(Value::as_str) == Some(project));
    }
    if let Some(obj) = value.as_object_mut() {
        if let Some(Value::Object(sections)) = obj.get_mut("result") {
            for section in sections.values_mut() {
                if let Value::Array(arr) = section {
                    keep_only_project(arr, project);
                }
            }
        } else {
            for section in obj.values_mut() {
                if let Value::Array(arr) = section {
                    keep_only_project(arr, project);
                }
            }
        }
    }
    value
}

pub async fn ingest_events(state: &AppState, events: Vec<EventInput>) -> EventsResponse {
    let mut resp = EventsResponse::default();
    for mut ev in events {
        clamp_event(&mut ev);
        resp.accepted += 1;
        let payload = serde_json::to_string(&ev)
            .map(|p| truncate_chars(&p, 8000))
            .unwrap_or_else(|_| "{}".to_string());
        let session_id = ev.session_id.as_deref();
        match state
            .db
            .insert_event(&ev.event_id, &ev.kind, session_id, &payload)
        {
            Ok(true) => {}
            Ok(false) => {
                // previously received but not finished? allow retry; otherwise duplicate
                match state.db.event_was_processed(&ev.event_id) {
                    Ok(false) => {}
                    _ => {
                        resp.duplicates += 1;
                        continue;
                    }
                }
            }
            Err(err) => {
                resp.errors.push(format!("{}: db error: {err}", ev.event_id));
                continue;
            }
        }
        match process_event(state, &ev).await {
            Ok(()) => {
                let _ = state.db.mark_event_processed(&ev.event_id);
                resp.processed += 1;
                if ev.kind == "session-end" && state.config.auto_improve {
                    match run_improve(state, true).await {
                        Ok(_) => {}
                        Err(err) => tracing::warn!("[improve] auto improve failed: {err}"),
                    }
                }
            }
            Err(err) => {
                resp.errors.push(format!("{}: {err}", ev.event_id));
            }
        }
    }
    resp
}

async fn process_event(state: &AppState, ev: &EventInput) -> Result<(), String> {
    match ev.kind.as_str() {
        "tool-error" => {
            let tool = ev.tool.clone().unwrap_or_else(|| "unknown".to_string());
            let target = ev.target.clone().unwrap_or_default();
            let error = event_text(ev);
            if error.trim().is_empty() {
                return Err("tool-error requires error text".to_string());
            }
            capture_error(state, ev, &tool, &target, &error, ev.fingerprint.clone()).await
        }
        "user-correction" => {
            let tool = ev
                .tool
                .clone()
                .unwrap_or_else(|| "user-correction".to_string());
            let target = ev
                .target
                .clone()
                .or_else(|| ev.session_id.clone())
                .unwrap_or_else(|| "prompt".to_string());
            let text = event_text(ev);
            if text.trim().is_empty() {
                return Err("user-correction requires content".to_string());
            }
            let fp = ev
                .fingerprint
                .clone()
                .unwrap_or_else(|| build_correction_fingerprint(&text));
            capture_error(state, ev, &tool, &target, &text, Some(fp)).await
        }
        "session-start" => {
            let session_id = ev
                .session_id
                .clone()
                .unwrap_or_else(|| format!("event-{}", ev.event_id));
            let raw_sig = ev
                .task_signature
                .clone()
                .or_else(|| ev.prompt.clone())
                .or_else(|| ev.content.clone())
                .unwrap_or_default();
            let signature = normalize_task_signature(&raw_sig);
            if signature.is_empty() {
                return Ok(());
            }
            state
                .db
                .upsert_session(&session_id, &signature)
                .map_err(|e| format!("db session error: {e}"))?;
            Ok(())
        }
        "tool-call" => {
            let session_id = ev.session_id.clone();
            let tool = ev.tool.clone().unwrap_or_else(|| "unknown".to_string());
            let failed = ev.success == Some(false) || ev.error.is_some();
            if failed {
                let error = event_text(ev);
                if !error.trim().is_empty() {
                    let target = ev.target.clone().unwrap_or_default();
                    let fp = ev
                        .fingerprint
                        .clone()
                        .unwrap_or_else(|| build_error_fingerprint(&tool, &target, &error));
                    capture_error(state, ev, &tool, &target, &error, Some(fp)).await?;
                }
            }
            if let Some(session_id) = session_id {
                state
                    .db
                    .record_session_tool(&session_id, &tool, failed)
                    .map_err(|e| format!("db session error: {e}"))?;
            }
            Ok(())
        }
        "session-end" => {
            let Some(session_id) = ev.session_id.clone() else {
                return Ok(());
            };
            let Some(session) = state
                .db
                .get_session(&session_id)
                .map_err(|e| format!("db session error: {e}"))?
            else {
                return Ok(());
            };
            if session.tool_calls == 0 && ev.tools.is_empty() {
                state.db.delete_session(&session_id).map_err(|e| e.to_string())?;
                return Ok(());
            }
            let mut tools = session.tools.clone();
            for tool in &ev.tools {
                if !tools.contains(tool) {
                    tools.push(tool.clone());
                }
            }
            let calls = session.tool_calls.max(if tools.is_empty() { 0 } else { 1 });
            let success = ev.success.unwrap_or(session.errors == 0);
            let strategy = format!(
                "Used {} across {} tool call(s)",
                if tools.is_empty() {
                    "no tools".to_string()
                } else {
                    tools.join(", ")
                },
                calls
            );
            let content = serde_json::json!({
                "task_signature": session.task_signature,
                "strategy": strategy,
                "tools": tools,
                "success": success,
                "cost_ms": ev.cost_ms.unwrap_or(0),
            })
            .to_string();
            let label = format!(
                "ReasoningTrace_{}_{}",
                safe_token(&session_id, 24),
                safe_token(&ev.event_id, 24)
            );
            let block = NewBlock {
                label,
                content,
                description: Some(format!(
                    "Reasoning trace for session {}",
                    one_line(&session_id, 60)
                )),
                tags: vec!["reasoning-trace".into(), "auto-generated".into()],
                importance: 0.5,
                memory_type: "reasoning-trace".into(),
                durability: Some("candidate".into()),
                prediction: None,
                verify_by: None,
                outcome: None,
                project: event_project(ev),
            };
            state.openkb.memory_set(&block).await?;
            state
                .db
                .bump_trace_counter(
                    &session.task_signature,
                    success,
                    &tools.join(","),
                    &strategy,
                )
                .map_err(|e| format!("db counter error: {e}"))?;
            state.db.delete_session(&session_id).map_err(|e| e.to_string())?;
            Ok(())
        }
        other => Err(format!("unknown event type '{other}'")),
    }
}

async fn capture_error(
    state: &AppState,
    ev: &EventInput,
    tool: &str,
    target: &str,
    error: &str,
    fingerprint_override: Option<String>,
) -> Result<(), String> {
    let fp = fingerprint_override
        .filter(|v| !v.trim().is_empty())
        .map(|v| sanitize_fingerprint(&v))
        .unwrap_or_else(|| build_error_fingerprint(tool, target, error));
    let label = format!("ErrorEvent_{}_{}", fp, safe_token(&ev.event_id, 24));
    let content = serde_json::json!({
        "fingerprint": fp,
        "tool": tool,
        "target": target,
        "error": error,
        "source": if tool == "user-correction" { "user-correction" } else { "tool-error" },
        "at": now_rfc3339(),
    })
    .to_string();
    let block = NewBlock {
        label,
        content,
        description: Some(format!("Auto-captured failure in {}", one_line(tool, 60))),
        tags: vec!["error-event".into(), "auto-captured".into()],
        importance: 0.6,
        memory_type: "error-event".into(),
        durability: Some("candidate".into()),
        prediction: None,
        verify_by: None,
        outcome: None,
        project: event_project(ev),
    };
    state.openkb.memory_set(&block).await?;
    state
        .db
        .bump_error_counter(&fp, tool, target, error)
        .map_err(|e| format!("db counter error: {e}"))?;
    Ok(())
}

#[derive(Serialize, Clone, Debug)]
pub struct RuleCandidate {
    pub fingerprint: String,
    pub label: String,
    pub tool: String,
    pub target: String,
    pub error: String,
    pub count: usize,
    pub rule: String,
    pub content: String,
    pub written: bool,
    pub promoted: bool,
    pub verify_by: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct SkillCandidate {
    pub slug: String,
    pub label: String,
    pub task_signature: String,
    pub successes: usize,
    pub failures: usize,
    pub path: Option<String>,
    pub created: bool,
    pub collision: bool,
    pub strategies: Vec<String>,
    pub tools: Vec<String>,
    pub verify_by: String,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct ImproveReport {
    pub applied: bool,
    pub rules: Vec<RuleCandidate>,
    pub skills: Vec<SkillCandidate>,
    pub rules_file_updated: bool,
    pub errors: Vec<String>,
}

fn render_rule_components(group: &Counter) -> (String, String) {
    let tool = one_line(&group.tool, 60);
    let target = one_line(&group.target, 120);
    let error = one_line(&group.error, 240);
    let rule = format!("Before retrying {tool} on {target}, address: {error}");
    let content = format!(
        "Trigger: {tool} on {target}\nMistake: {error}\nRule: {rule}\nEvidence: {} recorded failures ({})",
        group.failures, group.key
    );
    (rule, content)
}

pub async fn run_improve(state: &AppState, apply: bool) -> Result<ImproveReport, String> {
    let mut report = ImproveReport {
        applied: apply,
        ..Default::default()
    };
    let min_errors = state.config.min_errors;
    let min_skills = state.config.min_skills;
    let verify_by = date_plus_days(14);

    let counters = state
        .db
        .counters("error_fingerprint")
        .map_err(|e| format!("db error: {e}"))?;
    for group in counters.into_iter().filter(|c| c.failures >= min_errors) {
        let fp = sanitize_fingerprint(&group.key);
        let label = format!("ErrorPattern_Auto_{fp}");
        let (rule, content) = render_rule_components(&group);
        let prediction = format!(
            "Auto-learned rule '{}' prevents repeated failures of '{}' on '{}' within 14 days.",
            label,
            one_line(&group.tool, 60),
            one_line(&group.target, 80)
        );
        let content_hash = hash16(&content);
        let existing = state.db.get_promotion(&label).map_err(|e| e.to_string())?;
        let unchanged = existing
            .as_ref()
            .and_then(|p| p.detail.as_deref())
            .is_some_and(|d| d == content_hash);
        let mut written = false;
        if apply && !unchanged {
            let block = NewBlock {
                label: label.clone(),
                content: content.clone(),
                description: Some(format!(
                    "Auto-learned rule from {} repeated failure(s)",
                    group.failures
                )),
                tags: vec!["error-pattern".into(), "auto-rule".into()],
                importance: 0.85,
                memory_type: "error-pattern".into(),
                durability: Some("durable".into()),
                prediction: Some(prediction.clone()),
                verify_by: Some(verify_by.clone()),
                outcome: Some("pending".into()),
                project: None,
            };
            match state.openkb.memory_set(&block).await {
                Ok(()) => {
                    let _ = state.db.upsert_promotion(
                        &label,
                        "rule",
                        &fp,
                        Some(&verify_by),
                        Some("pending"),
                        Some(&content_hash),
                    );
                    let _ = state.db.create_review(
                        "rule",
                        &label,
                        &format!("Verify auto-learned rule {label}"),
                        &prediction,
                        &verify_by,
                    );
                    written = true;
                }
                Err(err) => {
                    report.errors.push(format!("{label}: {err}"));
                    continue;
                }
            }
        } else if apply && unchanged {
            let _ = state.db.create_review(
                "rule",
                &label,
                &format!("Verify auto-learned rule {label}"),
                &prediction,
                &verify_by,
            );
        }
        report.rules.push(RuleCandidate {
            fingerprint: fp,
            label,
            tool: group.tool,
            target: group.target,
            error: group.error,
            count: group.failures,
            rule,
            content,
            written,
            promoted: existing.is_some() || written,
            verify_by: verify_by.clone(),
        });
    }

    let trace_counters = state
        .db
        .counters("task_trace")
        .map_err(|e| format!("db error: {e}"))?;
    for group in trace_counters.into_iter().filter(|c| c.successes >= min_skills) {
        let signature = group.key.clone();
        let slug = artifact::skill_slug(&signature);
        let label = format!("SkillDraft_{slug}");
        let strategies = if group.target.trim().is_empty() {
            vec![]
        } else {
            vec![group.target.clone()]
        };
        let tools: Vec<String> = group
            .tool
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let prediction = format!(
            "Auto-drafted skill '{}' for '{}' is reused and reduces repeated work within 14 days.",
            slug,
            one_line(&signature, 80)
        );
        let existing = state.db.get_promotion(&label).map_err(|e| e.to_string())?;
        let mut candidate = SkillCandidate {
            slug: slug.clone(),
            label: label.clone(),
            task_signature: signature.clone(),
            successes: group.successes,
            failures: group.failures,
            path: None,
            created: false,
            collision: false,
            strategies: strategies.clone(),
            tools: tools.clone(),
            verify_by: verify_by.clone(),
        };
        let skills_dir = state.config.skills_dir();
        let path = skills_dir.join(&slug).join("SKILL.md");
        if existing.is_some() {
            candidate.path = Some(path.to_string_lossy().to_string());
            report.skills.push(candidate);
            continue;
        }
        if path.exists() {
            candidate.collision = true;
            candidate.path = Some(path.to_string_lossy().to_string());
            report.skills.push(candidate);
            continue;
        }
        if apply {
            let description = format!("Auto-learned workflow for: {}", one_line(&signature, 120));
            let content = artifact::render_skill_md(
                &slug,
                &description,
                &signature,
                &strategies,
                &tools,
                group.successes,
                group.failures,
            );
            match artifact::write_skill_if_absent(&skills_dir, &slug, &content) {
                Ok(true) => {
                    candidate.created = true;
                    candidate.path = Some(path.to_string_lossy().to_string());
                    let block_content = format!(
                        "Auto-drafted skill '{}' from {} successful trace(s) for task: {}.",
                        slug, group.successes, one_line(&signature, 160)
                    );
                    let block = NewBlock {
                        label: label.clone(),
                        content: block_content.clone(),
                        description: Some("Verify that an auto-drafted skill is reused".into()),
                        tags: vec!["skill-draft".into(), "auto-generated".into()],
                        importance: 0.6,
                        memory_type: "analysis".into(),
                        durability: Some("candidate".into()),
                        prediction: Some(prediction.clone()),
                        verify_by: Some(verify_by.clone()),
                        outcome: Some("pending".into()),
                        project: None,
                    };
                    match state.openkb.memory_set(&block).await {
                        Ok(()) => {
                            let _ = state.db.upsert_promotion(
                                &label,
                                "skill",
                                &slug,
                                Some(&verify_by),
                                Some("pending"),
                                Some(&hash16(&block_content)),
                            );
                            let _ = state.db.create_review(
                                "skill",
                                &label,
                                &format!("Verify auto-drafted skill {slug} is reused"),
                                &prediction,
                                &verify_by,
                            );
                        }
                        Err(err) => {
                            report.errors.push(format!("{label}: {err}"));
                        }
                    }
                }
                Ok(false) => {
                    candidate.collision = true;
                    candidate.path = Some(path.to_string_lossy().to_string());
                }
                Err(err) => report.errors.push(format!("{label}: write skill failed: {err}")),
            }
        }
        report.skills.push(candidate);
    }

    if apply && !report.rules.is_empty() {
        let mut section = String::from("## Auto-learned rules (harness-service)\n\n");
        for rule in &report.rules {
            section.push_str(&format!(
                "- {} (evidence: {}× `{}`)\n",
                one_line(&rule.rule, 240),
                rule.count,
                rule.label
            ));
        }
        match artifact::write_rules_section(&state.config.rules_file(), &section) {
            Ok(changed) => report.rules_file_updated = changed,
            Err(err) => report.errors.push(format!("rules file write failed: {err}")),
        }
    }
    Ok(report)
}

pub async fn recall(
    state: &AppState,
    trigger: &str,
    project: Option<&str>,
) -> Result<Value, String> {
    const TRIGGERS: [&str; 4] = ["session_start", "before_task", "before_delegate", "on_failure"];
    if !TRIGGERS.contains(&trigger) {
        return Err(format!(
            "invalid trigger '{trigger}', expected one of {}",
            TRIGGERS.join("|")
        ));
    }
    let mut value = state.openkb.recall(trigger, project).await?;
    if let Some(project) = project.map(str::trim).filter(|p| !p.is_empty()) {
        // openkb recall also returns project-less global blocks; scope to the requested project.
        value = filter_recall_for_project(value, project);
    }
    Ok(value)
}

pub async fn update_review_outcome(
    state: &AppState,
    id: i64,
    outcome: &str,
    notes: Option<&str>,
) -> Result<Option<Review>, String> {
    let outcome = outcome.trim();
    if outcome.is_empty() {
        return Err("outcome must not be empty".to_string());
    }
    let updated = state
        .db
        .update_review_outcome(id, outcome, notes)
        .map_err(|e| format!("db error: {e}"))?;
    if let Some(review) = &updated {
        if let Some(label) = &review.label {
            if let Err(err) = state.openkb.memory_update_outcome(label, outcome).await {
                tracing::warn!("[review] openkb outcome update failed for {label}: {err}");
            }
            let _ = state.db.set_promotion_outcome(label, outcome);
        }
    }
    Ok(updated)
}

#[derive(Serialize, Debug)]
pub struct StatusResponse {
    pub service: &'static str,
    pub events: usize,
    pub error_fingerprints: usize,
    pub task_traces: usize,
    pub pending_rules: usize,
    pub pending_skills: usize,
    pub pending_reviews: usize,
    pub due_reviews: usize,
    pub jobs: BTreeMap<String, usize>,
    pub recent_events: Vec<Value>,
}

pub fn status(state: &AppState) -> Result<StatusResponse, String> {
    let (events, error_fingerprints, task_traces) =
        state.db.status_counts().map_err(|e| e.to_string())?;
    let min_errors = state.config.min_errors;
    let min_skills = state.config.min_skills;
    let error_counters = state.db.counters("error_fingerprint").map_err(|e| e.to_string())?;
    let trace_counters = state.db.counters("task_trace").map_err(|e| e.to_string())?;
    let mut pending_rules = 0;
    for c in error_counters.iter().filter(|c| c.failures >= min_errors) {
        let label = format!("ErrorPattern_Auto_{}", sanitize_fingerprint(&c.key));
        if state.db.get_promotion(&label).map_err(|e| e.to_string())?.is_none() {
            pending_rules += 1;
        }
    }
    let mut pending_skills = 0;
    for c in trace_counters.iter().filter(|c| c.successes >= min_skills) {
        let label = format!("SkillDraft_{}", artifact::skill_slug(&c.key));
        if state.db.get_promotion(&label).map_err(|e| e.to_string())?.is_none() {
            pending_skills += 1;
        }
    }
    let pending_reviews = state.db.list_reviews("pending").map_err(|e| e.to_string())?.len();
    let due_reviews = state.db.list_reviews("due").map_err(|e| e.to_string())?.len();
    let jobs = state.db.job_status_counts().map_err(|e| e.to_string())?;
    let recent_events = state.db.recent_events(10).map_err(|e| e.to_string())?;
    Ok(StatusResponse {
        service: "ok",
        events,
        error_fingerprints,
        task_traces,
        pending_rules,
        pending_skills,
        pending_reviews,
        due_reviews,
        jobs,
        recent_events,
    })
}

/// Notification dedupe for due reviews (called by scheduler).
pub async fn notify_due_reviews(state: &AppState) {
    let Ok(due) = state.db.list_reviews("due") else {
        return;
    };
    for review in due {
        let key = format!("review_due:{}", review.id);
        let text = format!(
            "Review due #{} [{}] {} (verify_by {})\n{}",
            review.id,
            review.kind,
            review.title,
            review.verify_by.unwrap_or_default(),
            review.prediction.clone().unwrap_or_default()
        );
        let inserted = state
            .db
            .insert_notification(
                "review_due",
                Some(&key),
                &serde_json::json!({"review_id": review.id, "text": text}).to_string(),
            )
            .unwrap_or(false);
        if inserted {
            if let (Some(tg), Some(chat_id)) =
                (&state.telegram, state.config.telegram_chat_id)
            {
                if let Err(err) = tg.send_message(chat_id, &text).await {
                    tracing::warn!("[review] telegram notify failed: {err}");
                }
            }
        }
    }
}

/// Used by status/reviews only; keeps Job/Review types exported for handlers.
pub type JobList = Vec<Job>;
