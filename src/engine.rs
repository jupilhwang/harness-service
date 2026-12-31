use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use regex::Regex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::artifact;
use crate::config::Config;
use crate::db::{date_plus_days, now_rfc3339, Counter, Db, Job, Review};
use crate::normalize::{
    build_correction_fingerprint, build_error_fingerprint, hash16, normalize_task_signature,
    one_line, safe_token, sanitize_fingerprint,
};
use crate::ontology;
use crate::openkb::{bounded_content, NewBlock, OpenKb, RelatedLink};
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
                .and_then(|p| {
                    p.get("content")
                        .or_else(|| p.get("error"))
                        .or_else(|| p.get("text"))
                })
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

fn project_from_workspace(workspace: Option<&str>) -> Option<String> {
    let ws = workspace?.trim().trim_end_matches('/');
    std::path::Path::new(ws)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
}

fn event_project(ev: &EventInput) -> Option<String> {
    project_from_workspace(ev.workspace.as_deref())
}

fn evidence_links(db: &Db, kind: &str, key: &str, relation: &str) -> Vec<RelatedLink> {
    if !ontology::valid_relation(relation) {
        return vec![];
    }
    db.evidence_labels(kind, key, 5)
        .unwrap_or_default()
        .into_iter()
        .map(|label| RelatedLink {
            label,
            relation: relation.to_string(),
        })
        .collect()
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
            Ok(_) => {}
            Err(err) => {
                resp.errors
                    .push(format!("{}: db error: {err}", ev.event_id));
                continue;
            }
        }
        match state.db.claim_event(&ev.event_id) {
            Ok(true) => {}
            Ok(false) => {
                resp.duplicates += 1;
                continue;
            }
            Err(err) => {
                resp.errors
                    .push(format!("{}: db claim error: {err}", ev.event_id));
                continue;
            }
        }
        match process_event(state, &ev).await {
            Ok(()) => {
                if let Err(err) = state.db.mark_event_processed(&ev.event_id) {
                    let _ = state.db.release_event_claim(&ev.event_id);
                    resp.errors
                        .push(format!("{}: db complete error: {err}", ev.event_id));
                    continue;
                }
                resp.processed += 1;
                if ev.kind == "session-end" && state.config.auto_improve {
                    match run_improve(state, true).await {
                        Ok(_) => {}
                        Err(err) => tracing::warn!("[improve] auto improve failed: {err}"),
                    }
                }
            }
            Err(err) => {
                let _ = state.db.release_event_claim(&ev.event_id);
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
                state
                    .db
                    .delete_session(&session_id)
                    .map_err(|e| e.to_string())?;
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
                label: label.clone(),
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
                related_to: vec![],
            };
            state.openkb.memory_set(&block).await?;
            state
                .db
                .add_evidence("task_trace", &session.task_signature, &label)
                .map_err(|e| format!("db evidence error: {e}"))?;
            state
                .db
                .bump_trace_counter(
                    &session.task_signature,
                    success,
                    &tools.join(","),
                    &strategy,
                )
                .map_err(|e| format!("db counter error: {e}"))?;
            state
                .db
                .delete_session(&session_id)
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        other => Err(format!("unknown event type '{other}'")),
    }
}

async fn capture_failure(
    db: &Db,
    openkb: &dyn OpenKb,
    event_id: &str,
    project: Option<String>,
    tool: &str,
    target: &str,
    error: &str,
    fingerprint_override: Option<String>,
) -> Result<(), String> {
    let fp = fingerprint_override
        .filter(|v| !v.trim().is_empty())
        .map(|v| sanitize_fingerprint(&v))
        .unwrap_or_else(|| build_error_fingerprint(tool, target, error));
    let label = format!("ErrorEvent_{}_{}", fp, safe_token(event_id, 24));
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
        label: label.clone(),
        content,
        description: Some(format!("Auto-captured failure in {}", one_line(tool, 60))),
        tags: vec!["error-event".into(), "auto-captured".into()],
        importance: 0.6,
        memory_type: "error-event".into(),
        durability: Some("candidate".into()),
        prediction: None,
        verify_by: None,
        outcome: None,
        project,
        related_to: vec![],
    };
    openkb.memory_set(&block).await?;
    db.add_evidence("error_fingerprint", &fp, &label)
        .map_err(|e| format!("db evidence error: {e}"))?;
    db.bump_error_counter(&fp, tool, target, error)
        .map_err(|e| format!("db counter error: {e}"))?;
    Ok(())
}

async fn capture_error(
    state: &AppState,
    ev: &EventInput,
    tool: &str,
    target: &str,
    error: &str,
    fingerprint_override: Option<String>,
) -> Result<(), String> {
    capture_failure(
        &state.db,
        state.openkb.as_ref(),
        &ev.event_id,
        event_project(ev),
        tool,
        target,
        error,
        fingerprint_override,
    )
    .await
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

fn collect_error_text(value: &serde_json::Value, parts: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => parts.push(text.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_error_text(item, parts);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                parts.push(text.to_string());
                return;
            }
            if let Some(text) = map.get("content").and_then(Value::as_str) {
                parts.push(text.to_string());
                return;
            }
            if let Some(text) = map.get("output").and_then(Value::as_str) {
                parts.push(text.to_string());
                return;
            }
            for child in map.values() {
                collect_error_text(child, parts);
            }
        }
        _ => {}
    }
}

fn extract_error_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            let mut parts = Vec::new();
            collect_error_text(&value, &mut parts);
            if !parts.is_empty() {
                return parts.join("\n");
            }
        }
    }
    raw.to_string()
}

fn redact_rule_paths(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?:/Users|/home|/private|/var/folders|/tmp|/opt|/workspace)/[^\s"'`\)\]]+|[A-Za-z]:\\[^\s"'`\)\]]+"#)
            .expect("valid path redaction regex")
    });
    re.replace_all(text, "<path>").to_string()
}

fn failure_line_hint(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "error", "failed", "failure", "panic", "exception", "fatal", "denied",
        "not found", "exit code", "exit status", "assertion", "cannot find",
        "timed out", "permission",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Reduce raw tool output to a concise, generalized error line; reject content
/// dumps and source/skill/file-reading outputs that are not actionable errors.
pub(crate) fn sanitize_rule_error(raw: &str) -> Option<String> {
    let text = extract_error_text(raw);
    let lower_text = text.to_ascii_lowercase();
    if text.trim_start().starts_with("Read file ")
        || lower_text.contains("<skill_content")
        || lower_text.contains("openkb:auto-rules")
        || lower_text.contains("errorpattern_auto_")
        || lower_text.contains("\"type\":\"text\"")
    {
        return None;
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let chosen = lines
        .iter()
        .find(|line| failure_line_hint(line))
        .copied()
        .or_else(|| lines.first().copied())?;
    let clean = one_line(&redact_rule_paths(chosen), 160);
    if clean.chars().count() < 12 {
        return None;
    }
    let braces = clean.matches('{').count() + clean.matches('}').count();
    let code_like = [
        "const ",
        "let ",
        "fn ",
        "pub ",
        "use ",
        "import ",
        "def ",
        "class ",
        "//",
        "/*",
    ]
    .iter()
    .any(|prefix| clean.starts_with(prefix));
    let numbered_source_line = Regex::new(r"^\d+:").is_ok_and(|re| re.is_match(&clean));
    if braces > 4
        || clean.contains("\\n")
        || clean.contains("<!--")
        || clean.contains("\"type\":")
        || clean.starts_with("///")
        || clean.contains("pub fn ")
        || clean.contains("use std::")
        || clean.contains("fn main")
        || code_like
        || numbered_source_line
        || (clean.contains(" = ") && clean.ends_with(';'))
    {
        return None;
    }
    Some(clean)
}

fn render_rule_components(group: &Counter) -> Option<(String, String, String)> {
    let tool = one_line(&group.tool, 60);
    let target = one_line(&redact_rule_paths(&group.target), 120);
    let error = sanitize_rule_error(&group.error)?;
    let rule = format!("Before retrying {tool} on {target}, address: {error}");
    let content = format!(
        "Trigger: {tool} on {target}\nMistake: {error}\nRule: {rule}\nEvidence: {} recorded failures ({})",
        group.failures, group.key
    );
    Some((rule, content, error))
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
        let Some((rule, content, clean_error)) = render_rule_components(&group) else {
            continue;
        };
        let prediction = format!(
            "Auto-learned rule '{}' prevents repeated failures of '{}' on '{}' within 14 days.",
            label,
            one_line(&group.tool, 60),
            one_line(&group.target, 80)
        );
        let content_hash = hash16(&content);
        let existing = state.db.get_promotion(&label).map_err(|e| e.to_string())?;
        let prior_baseline = state.db.get_baseline(&label).unwrap_or(None);
        let unchanged = existing
            .as_ref()
            .and_then(|p| p.detail.as_deref())
            .is_some_and(|d| d == content_hash);
        let existing_outcome = existing.as_ref().and_then(|p| p.outcome.as_deref());
        let settled_rule = matches!(existing_outcome, Some("confirmed" | "passed" | "refuted"));
        let mut written = false;
        if apply && !settled_rule && !unchanged {
            let related_to =
                evidence_links(&state.db, "error_fingerprint", &group.key, "evidenced_by");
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
                related_to,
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
                    let _ = state
                        .db
                        .ensure_baseline(&label, group.failures, group.successes);
                    let _ = state.db.create_review(
                        "rule",
                        &label,
                        &format!("Verify auto-learned rule {label}"),
                        &prediction,
                        &verify_by,
                    );
                    let _ = crate::vault::create_note_draft(
                        state,
                        &format!("Auto rule {label}"),
                        &content,
                        &["auto-rule".to_string(), "error-pattern".to_string()],
                        std::slice::from_ref(&label),
                    );
                    written = true;
                }
                Err(err) => {
                    report
                        .errors
                        .push(format!("rule {label} openkb write failed: {err}"));
                    continue;
                }
            }
        } else if apply && matches!(existing_outcome, None | Some("pending")) {
            let _ = state.db.create_review(
                "rule",
                &label,
                &format!("Verify auto-learned rule {label}"),
                &prediction,
                &verify_by,
            );
        }
        if apply && matches!(existing_outcome, Some("confirmed" | "passed")) {
            if let Some((baseline_failures, _)) = prior_baseline {
                if group.failures > baseline_failures {
                    let _ = state.db.create_review(
                        "contradiction",
                        &label,
                        &format!("Contradiction: rule {label} still fails repeatedly"),
                        &prediction,
                        &date_plus_days(7),
                    );
                }
            }
        }
        report.rules.push(RuleCandidate {
            fingerprint: fp,
            label,
            tool: group.tool,
            target: redact_rule_paths(&group.target),
            error: clean_error,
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
    for group in trace_counters
        .into_iter()
        .filter(|c| c.successes >= min_skills && !c.key.trim_start().starts_with('/'))
    {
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
        if let Some(promotion) = existing.as_ref() {
            if promotion.kind == "skill" && promotion.key != signature {
                let _ = state.db.set_promotion_key(&label, &signature);
            }
        }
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
                        slug,
                        group.successes,
                        one_line(&signature, 160)
                    );
                    let related_to =
                        evidence_links(&state.db, "task_trace", &signature, "derived_from");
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
                        related_to,
                    };
                    match state.openkb.memory_set(&block).await {
                        Ok(()) => {
                            let _ = state.db.upsert_promotion(
                                &label,
                                "skill",
                                &signature,
                                Some(&verify_by),
                                Some("pending"),
                                Some(&hash16(&block_content)),
                            );
                            let _ =
                                state
                                    .db
                                    .ensure_baseline(&label, group.failures, group.successes);
                            let _ = state.db.create_review(
                                "skill",
                                &label,
                                &format!("Verify auto-drafted skill {slug} is reused"),
                                &prediction,
                                &verify_by,
                            );
                            let _ = crate::vault::create_note_draft(
                                state,
                                &format!("Auto skill {slug}"),
                                &block_content,
                                &["skill-draft".to_string(), "auto-generated".to_string()],
                                std::slice::from_ref(&label),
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
                Err(err) => report
                    .errors
                    .push(format!("{label}: write skill failed: {err}")),
            }
        }
        report.skills.push(candidate);
    }

    if apply {
        let mut section = String::from("## Auto-learned rules (harness-service)\n\n");
        if report.rules.is_empty() {
            section.push_str("- (no high-confidence auto-learned rules yet)\n");
        }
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
            Err(err) => report
                .errors
                .push(format!("rules file write failed: {err}")),
        }
    }
    Ok(report)
}

/// Bound the openkb recall payload before it reaches a model context.
/// Moves/selects blocks in place (no full-payload clone), trims oversized
/// content, caps blocks per section and overall (round-robin for fairness),
/// and enforces a serialized block payload budget.
fn apply_recall_cap(mut value: Value, config: &Config) -> (Value, Value) {
    let max_chars = config.recall_max_chars.max(1);
    let max_block_chars = config.recall_max_block_chars.max(1);
    let max_blocks = config.recall_max_blocks.max(1);
    let max_section_blocks = config.recall_max_section_blocks.max(1);

    let mut sections: Vec<(String, Vec<Value>)> = Vec::new();
    if let Some(Value::Object(result)) = value.get_mut("result") {
        for (key, section) in result.iter_mut() {
            if let Value::Array(blocks) = section {
                sections.push((key.clone(), std::mem::take(blocks)));
            }
        }
    }
    let flat = sections.is_empty();
    if flat {
        if let Some(obj) = value.as_object_mut() {
            if let Some(Value::Array(blocks)) = obj.get_mut("blocks") {
                sections.push(("blocks".to_string(), std::mem::take(blocks)));
            }
        }
    }

    let original_blocks: usize = sections.iter().map(|(_, blocks)| blocks.len()).sum();
    let original_chars: usize = sections
        .iter()
        .flat_map(|(_, blocks)| blocks.iter())
        .filter_map(|block| block.get("content").and_then(Value::as_str))
        .map(|content| content.chars().count())
        .sum();
    let per_section_limit = if flat {
        max_blocks
    } else {
        max_section_blocks.min(max_blocks)
    };
    let section_keys: Vec<String> = sections.iter().map(|(key, _)| key.clone()).collect();
    let mut iterators: Vec<_> = sections
        .into_iter()
        .map(|(_, blocks)| blocks.into_iter())
        .collect();
    let has_sections = !iterators.is_empty();

    let mut selected: Vec<Vec<Value>> = vec![Vec::new(); iterators.len()];
    let mut served_blocks = 0usize;
    let mut served_chars = 0usize;
    let mut served_payload = 0usize;
    let mut truncated_blocks = 0usize;
    let mut budget_exhausted = false;
    'outer: for _ in 0..per_section_limit {
        let mut had_candidate = false;
        for (section_index, blocks) in iterators.iter_mut().enumerate() {
            let Some(mut block) = blocks.next() else {
                continue;
            };
            had_candidate = true;
            if served_blocks >= max_blocks {
                break 'outer;
            }
            let bounded = block
                .get("content")
                .and_then(Value::as_str)
                .and_then(|content| {
                    let original = content.chars().count();
                    if original > max_block_chars {
                        let (truncated, _) = bounded_content(content, max_block_chars);
                        Some((truncated, original))
                    } else {
                        None
                    }
                });
            let block_truncated = if let Some((content, original)) = bounded {
                if let Some(obj) = block.as_object_mut() {
                    obj.insert("content".into(), Value::String(content));
                    obj.insert("truncated".into(), Value::Bool(true));
                    obj.insert("original_chars".into(), Value::from(original));
                }
                true
            } else {
                false
            };
            let payload_chars = serde_json::to_string(&block)
                .map(|serialized| serialized.chars().count())
                .unwrap_or(0);
            if served_payload.saturating_add(payload_chars) > max_chars {
                budget_exhausted = true;
                break 'outer;
            }
            served_payload += payload_chars;
            served_blocks += 1;
            if block_truncated {
                truncated_blocks += 1;
            }
            served_chars += block
                .get("content")
                .and_then(Value::as_str)
                .map(|content| content.chars().count())
                .unwrap_or(0);
            selected[section_index].push(block);
        }
        if !had_candidate {
            break;
        }
    }

    if has_sections {
        if flat {
            if let Some(blocks) = selected.into_iter().next() {
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("blocks".into(), Value::Array(blocks));
                }
            }
        } else if let Some(Value::Object(result)) = value.get_mut("result") {
            for (key, blocks) in section_keys.into_iter().zip(selected) {
                result.insert(key, Value::Array(blocks));
            }
        }
    }

    let omitted_blocks = original_blocks.saturating_sub(served_blocks);
    let truncation = serde_json::json!({
        "truncated": truncated_blocks > 0 || omitted_blocks > 0,
        "max_chars": max_chars,
        "max_block_chars": max_block_chars,
        "max_blocks": max_blocks,
        "max_section_blocks": max_section_blocks,
        "original_blocks": original_blocks,
        "served_blocks": served_blocks,
        "omitted_blocks": omitted_blocks,
        "truncated_blocks": truncated_blocks,
        "original_chars": original_chars,
        "served_chars": served_chars,
        "payload_chars": served_payload,
        "budget_exhausted": budget_exhausted,
    });
    (value, truncation)
}

fn collect_recalled_labels(value: &Value, out: &mut BTreeSet<String>) {
    let mut push_blocks = |arr: &[Value]| {
        for block in arr {
            if let Some(label) = block.get("label").and_then(Value::as_str) {
                out.insert(label.to_string());
            }
        }
    };
    if let Some(blocks) = value.get("blocks").and_then(Value::as_array) {
        push_blocks(blocks);
    }
    if let Some(sections) = value.get("result").and_then(Value::as_object) {
        for section in sections.values() {
            if let Some(blocks) = section.as_array() {
                push_blocks(blocks);
            }
        }
    }
}

pub async fn recall(
    state: &AppState,
    trigger: &str,
    project: Option<&str>,
) -> Result<Value, String> {
    recall_with_context(&state.db, &state.config, &state.openkb, trigger, project).await
}

/// Recall from openkb, enforce project scope, and attach the live harness
/// execution context plus graph traversal links for the recalled entities.
pub async fn recall_with_context(
    db: &Db,
    config: &Config,
    openkb: &Arc<dyn OpenKb>,
    trigger: &str,
    project: Option<&str>,
) -> Result<Value, String> {
    const TRIGGERS: [&str; 4] = [
        "session_start",
        "before_task",
        "before_delegate",
        "on_failure",
    ];
    if !TRIGGERS.contains(&trigger) {
        return Err(format!(
            "invalid trigger '{trigger}', expected one of {}",
            TRIGGERS.join("|")
        ));
    }
    let cache_key = format!("recall_cache:{}:{}", trigger, project.unwrap_or("_"));
    let cache_ttl = config.features.recall_cache_ttl_secs;
    if cache_ttl > 0 {
        let now_epoch = chrono::Utc::now().timestamp().max(0) as u64;
        if let Ok(Some(raw)) = db.kv_get(&cache_key) {
            if let Ok(cached) = serde_json::from_str::<Value>(&raw) {
                if cached
                    .get("expires_at")
                    .and_then(Value::as_u64)
                    .is_some_and(|exp| exp > now_epoch)
                {
                    if let Some(payload) = cached
                        .get("payload_json")
                        .and_then(Value::as_str)
                        .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    {
                        return Ok(payload);
                    }
                }
            }
        }
    }
    let mut value = openkb.recall(trigger, project).await?;
    if let Some(project) = project.map(str::trim).filter(|p| !p.is_empty()) {
        // openkb recall also returns project-less global blocks; scope to the requested project.
        value = filter_recall_for_project(value, project);
    }
    let (mut value, mut truncation) = apply_recall_cap(value, config);

    let mut label_set = BTreeSet::new();
    collect_recalled_labels(&value, &mut label_set);
    let labels: Vec<String> = label_set.into_iter().collect();
    let mut tasks = tokio::task::JoinSet::new();
    for label in labels.iter().take(10).cloned() {
        let kb = openkb.clone();
        tasks.spawn(async move {
            let result = kb.traverse(&label, 1, None).await;
            (label, result)
        });
    }
    let mut traversed: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok((label, Ok(items))) => {
                traversed.insert(label, items);
            }
            Ok((label, Err(err))) => {
                tracing::warn!("[recall] traverse failed for {label}: {err}");
            }
            Err(err) => tracing::warn!("[recall] traverse task failed: {err}"),
        }
    }
    let mut links: Vec<Value> = Vec::new();
    for label in labels.iter().take(10) {
        let Some(items) = traversed.get(label) else {
            continue;
        };
        for item in items.iter().take(10) {
            links.push(serde_json::json!({
                "from": label,
                "label": item.get("label").cloned().unwrap_or(Value::Null),
                "depth": item.get("depth").cloned().unwrap_or(Value::from(1)),
            }));
        }
    }

    let error_counters = db.counters("error_fingerprint").unwrap_or_default();
    let trace_counters = db.counters("task_trace").unwrap_or_default();
    let evidence_stats = db.evidence_stats().unwrap_or_default();
    let promotions = db.promotions_by_kind().unwrap_or_default();
    let job_status = db.job_status_counts().unwrap_or_default();
    let recent_events = db.recent_events(5).unwrap_or_default();
    let due_reviews = db.list_reviews("due").map(|v| v.len()).unwrap_or(0);
    let active_jobs = ["queued", "running", "waiting_approval"]
        .iter()
        .map(|s| job_status.get(*s).copied().unwrap_or(0))
        .sum::<usize>();
    let mut ranked_errors: Vec<&Counter> =
        error_counters.iter().filter(|c| c.failures > 0).collect();
    ranked_errors.sort_by(|a, b| b.failures.cmp(&a.failures).then_with(|| a.key.cmp(&b.key)));
    let failure_fingerprints: Vec<&str> = ranked_errors
        .iter()
        .take(5)
        .map(|c| c.key.as_str())
        .collect();
    let failures: Vec<Value> = ranked_errors
        .iter()
        .take(5)
        .map(|c| {
            serde_json::json!({
                "fingerprint": c.key,
                "tool": c.tool,
                "target": c.target,
                "failures": c.failures,
            })
        })
        .collect();
    let evidence_total: usize = evidence_stats.values().sum();
    let promotions_total: usize = promotions.values().sum();
    let mut documents = crate::vault::recall_documents(config, project);
    let max_chars = config.recall_max_chars.max(1);
    let max_blocks = config.recall_max_blocks.max(1);
    let mut used_chars = truncation
        .get("payload_chars")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let original_docs = documents.len();
    let mut kept_docs = Vec::new();
    for doc in documents.drain(..) {
        let size = serde_json::to_string(&doc)
            .map(|serialized| serialized.chars().count())
            .unwrap_or(0);
        if kept_docs.len() >= max_blocks || used_chars.saturating_add(size) > max_chars {
            continue;
        }
        used_chars += size;
        kept_docs.push(doc);
    }
    let omitted_docs = original_docs.saturating_sub(kept_docs.len());
    if omitted_docs > 0 {
        if let Some(obj) = truncation.as_object_mut() {
            obj.insert("truncated".into(), Value::Bool(true));
            obj.insert("omitted_documents".into(), Value::from(omitted_docs));
        }
    }
    let documents = kept_docs;
    let truth = serde_json::json!({
        "trigger": trigger,
        "project": project,
        "recalled_blocks": labels.len(),
        "documents": documents.len(),
        "error_patterns": error_counters.len(),
        "task_traces": trace_counters.len(),
        "rule_promotions": promotions.get("rule").copied().unwrap_or(0),
        "skill_promotions": promotions.get("skill").copied().unwrap_or(0),
        "entity_count": error_counters.len() + trace_counters.len() + promotions_total,
        "evidence_records": evidence_total,
        "links": links.len(),
        "recall_truncated": truncation.get("truncated").and_then(Value::as_bool).unwrap_or(false),
        "recall_served_blocks": truncation.get("served_blocks").and_then(Value::as_u64).unwrap_or(0),
        "recall_omitted_blocks": truncation.get("omitted_blocks").and_then(Value::as_u64).unwrap_or(0),
    });
    let matters_now = serde_json::json!({
        "failures": failures,
        "active_jobs": active_jobs,
        "job_status": job_status,
        "due_reviews": due_reviews,
        "recent_events": recent_events,
    });
    let mut next: Vec<String> = Vec::new();
    if due_reviews > 0 {
        next.push(format!(
            "Verify {due_reviews} due review(s) before promoting new rules or skills."
        ));
    }
    if !failures.is_empty() {
        next.push(format!(
            "Check the top {} recorded failure pattern(s) before retrying similar work.",
            failures.len()
        ));
    }
    if active_jobs > 0 {
        next.push(format!(
            "Inspect {active_jobs} active execution job(s) via /v1/executions."
        ));
    }
    if next.is_empty() {
        next.push("Proceed with the task; no pending harness interventions.".into());
    }
    if let Some(obj) = value.as_object_mut() {
        let context = serde_json::json!({
            "generated_at": now_rfc3339(),
            "error_counters": error_counters.len(),
            "failure_fingerprints": failure_fingerprints,
            "task_traces": trace_counters.len(),
            "active_jobs": active_jobs,
            "job_status": job_status,
            "due_reviews": due_reviews,
            "recent_events": recent_events,
        });
        obj.insert("context".into(), context);
        obj.insert(
            "entities".into(),
            serde_json::json!({
                "kinds": ontology::ENTITY_KINDS,
                "promotions": promotions,
                "evidence": evidence_stats,
            }),
        );
        obj.insert("links".into(), Value::Array(links));
        obj.insert("documents".into(), Value::Array(documents));
        obj.insert("truncation".into(), truncation);
        obj.insert(
            "packet".into(),
            serde_json::json!({
                "truth": truth,
                "matters_now": matters_now,
                "next": next,
            }),
        );
    }
    if cache_ttl > 0 {
        let expires_at = chrono::Utc::now().timestamp().max(0) as u64 + cache_ttl;
        if let Ok(payload_json) = serde_json::to_string(&value) {
            let wrapper = serde_json::json!({
                "expires_at": expires_at,
                "payload_json": payload_json,
            });
            let _ = db.kv_set(&cache_key, &wrapper.to_string());
        }
    }
    Ok(value)
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct VerifyReport {
    pub checked: usize,
    pub confirmed: Vec<String>,
    pub refuted: Vec<String>,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Compare due promotions against their promotion-time counter baseline and
/// settle the review automatically. Refuted rules/skills are archived in openkb.
fn task_trace_counter_for(db: &Db, label: &str, key: &str) -> Option<Counter> {
    if let Ok(Some(c)) = db.counter("task_trace", key) {
        return Some(c);
    }
    let slug = label.strip_prefix("SkillDraft_").unwrap_or("");
    db.counters("task_trace").ok()?.into_iter().find(|c| {
        let candidate = artifact::skill_slug(&c.key);
        candidate == key || candidate == slug
    })
}

pub async fn auto_verify_due(state: &AppState) -> VerifyReport {
    let mut report = VerifyReport::default();
    let due = match state.db.list_reviews("due") {
        Ok(v) => v,
        Err(err) => {
            report.errors.push(format!("list due reviews: {err}"));
            return report;
        }
    };
    for review in due {
        let Some(label) = review.label.clone() else {
            report.skipped += 1;
            continue;
        };
        let Some(promotion) = state.db.get_promotion(&label).unwrap_or(None) else {
            report.skipped += 1;
            continue;
        };
        if review.kind != promotion.kind || !matches!(promotion.kind.as_str(), "rule" | "skill") {
            report.skipped += 1;
            continue;
        }
        let Some((baseline_failures, baseline_successes)) =
            state.db.get_baseline(&label).unwrap_or(None)
        else {
            report.skipped += 1;
            continue;
        };
        let (outcome, notes) = match promotion.kind.as_str() {
            "rule" => {
                let Some(counter) = state
                    .db
                    .counter("error_fingerprint", &promotion.key)
                    .ok()
                    .flatten()
                else {
                    report.skipped += 1;
                    continue;
                };
                let failures = counter.failures;
                if failures <= baseline_failures {
                    (
                        "confirmed",
                        format!(
                            "error failures stayed at {failures} (baseline {baseline_failures})"
                        ),
                    )
                } else {
                    (
                        "refuted",
                        format!("error failures rose from {baseline_failures} to {failures}"),
                    )
                }
            }
            "skill" => {
                let Some(counter) = task_trace_counter_for(&state.db, &label, &promotion.key)
                else {
                    report.skipped += 1;
                    continue;
                };
                if counter.key != promotion.key {
                    let _ = state.db.set_promotion_key(&label, &counter.key);
                }
                let successes = counter.successes;
                if successes > baseline_successes {
                    (
                        "confirmed",
                        format!("task successes rose from {baseline_successes} to {successes}"),
                    )
                } else {
                    (
                        "refuted",
                        format!(
                            "task successes stayed at {successes} (baseline {baseline_successes})"
                        ),
                    )
                }
            }
            _ => {
                report.skipped += 1;
                continue;
            }
        };
        report.checked += 1;
        if outcome == "refuted" {
            if let Err(err) = state.openkb.memory_archive(&label, true).await {
                report.errors.push(format!("archive {label} failed: {err}"));
                continue;
            }
        }
        match update_review_outcome(state, review.id, outcome, Some(&notes)).await {
            Ok(Some(_)) => {
                if outcome == "confirmed" {
                    report.confirmed.push(label.clone());
                } else {
                    report.refuted.push(label.clone());
                }
            }
            Ok(None) => report.errors.push(format!("review {} vanished", review.id)),
            Err(err) => report.errors.push(format!("review {}: {err}", review.id)),
        }
    }
    report
}

pub async fn record_execution(db: &Db, openkb: &dyn OpenKb, job: &Job) {
    if !db.claim_execution_feedback(&job.id).unwrap_or(false) {
        return;
    }
    let raw_sig = if job.prompt.trim().is_empty() {
        job.id.clone()
    } else {
        job.prompt.clone()
    };
    let signature = normalize_task_signature(&raw_sig);
    let success = job.status == "succeeded";
    let strategy = format!("Executed via {} executor", job.executor);
    let project = project_from_workspace(job.workspace.as_deref());
    let label = format!("ReasoningTrace_job_{}", safe_token(&job.id, 24));
    if let Err(err) = db.bump_trace_counter(&signature, success, &job.executor, &strategy) {
        tracing::warn!("[gateway] trace counter failed for {}: {err}", job.id);
    }
    let content = serde_json::json!({
        "job_id": job.id,
        "executor": job.executor,
        "workspace": job.workspace,
        "task_signature": signature,
        "strategy": strategy,
        "tools": [job.executor],
        "success": success,
        "status": job.status,
        "exit_code": job.exit_code,
        "cost_ms": 0,
    })
    .to_string();
    let block = NewBlock {
        label: label.clone(),
        content,
        description: Some(format!("Execution trace for job {}", one_line(&job.id, 60))),
        tags: vec!["reasoning-trace".into(), "auto-generated".into()],
        importance: 0.5,
        memory_type: "reasoning-trace".into(),
        durability: Some("candidate".into()),
        prediction: None,
        verify_by: None,
        outcome: None,
        project: project.clone(),
        related_to: vec![],
    };
    match openkb.memory_set(&block).await {
        Ok(()) => {
            if let Err(err) = db.add_evidence("task_trace", &signature, &label) {
                tracing::warn!("[gateway] evidence write failed for {}: {err}", job.id);
            }
        }
        Err(err) => tracing::warn!("[gateway] trace memory write failed for {}: {err}", job.id),
    }

    if !success && matches!(job.status.as_str(), "failed" | "timeout") {
        let target = job
            .workspace
            .clone()
            .unwrap_or_else(|| job.executor.clone());
        let error = job
            .error
            .clone()
            .or_else(|| job.result.clone())
            .filter(|e| !e.trim().is_empty())
            .unwrap_or_else(|| format!("job {} ended with status {}", job.id, job.status));
        let fp = build_error_fingerprint(&job.executor, &target, &error);
        if let Err(err) = db.bump_error_counter(&fp, &job.executor, &target, &error) {
            tracing::warn!("[gateway] error counter failed for {}: {err}", job.id);
        }
        let error_label = format!("ErrorEvent_{}_{}", fp, safe_token(&job.id, 24));
        let error_block = NewBlock {
            label: error_label.clone(),
            content: serde_json::json!({
                "fingerprint": fp,
                "tool": job.executor,
                "target": target,
                "error": error,
                "source": "tool-error",
                "at": now_rfc3339(),
            })
            .to_string(),
            description: Some(format!(
                "Auto-captured failure in {}",
                one_line(&job.executor, 60)
            )),
            tags: vec!["error-event".into(), "auto-captured".into()],
            importance: 0.6,
            memory_type: "error-event".into(),
            durability: Some("candidate".into()),
            prediction: None,
            verify_by: None,
            outcome: None,
            project,
            related_to: vec![],
        };
        match openkb.memory_set(&error_block).await {
            Ok(()) => {
                if let Err(err) = db.add_evidence("error_fingerprint", &fp, &error_label) {
                    tracing::warn!("[gateway] error evidence failed for {}: {err}", job.id);
                }
            }
            Err(err) => tracing::warn!("[gateway] error memory write failed for {}: {err}", job.id),
        }
    }
}

pub async fn update_review_outcome(
    state: &AppState,
    id: i64,
    outcome: &str,
    notes: Option<&str>,
) -> Result<Option<Review>, String> {
    let outcome = outcome.trim();
    if outcome.is_empty() {
        return Err("outcome must not be empty".into());
    }
    let Some(review) = state
        .db
        .update_review_outcome(id, outcome, notes)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    if let Some(label) = review.label.as_deref() {
        if let Some(promotion) = state.db.get_promotion(label).map_err(|e| e.to_string())? {
            if review.kind == promotion.kind && matches!(review.kind.as_str(), "rule" | "skill") {
                state
                    .openkb
                    .memory_update_outcome(label, outcome)
                    .await
                    .map_err(|e| e.to_string())?;
                state
                    .db
                    .set_promotion_outcome(label, outcome)
                    .map_err(|e| e.to_string())?;
            } else if review.kind == "contradiction"
                && matches!(outcome, "confirmed" | "passed" | "resolved")
            {
                if promotion.kind == "rule" {
                    if let Ok(Some(c)) = state.db.counter("error_fingerprint", &promotion.key) {
                        let _ = state.db.upsert_baseline(label, c.failures, c.successes);
                    }
                } else if promotion.kind == "skill" {
                    if let Some(c) = task_trace_counter_for(&state.db, label, &promotion.key) {
                        if c.key != promotion.key {
                            let _ = state.db.set_promotion_key(label, &c.key);
                        }
                        let _ = state.db.upsert_baseline(label, c.failures, c.successes);
                    }
                }
            }
        }
    }
    Ok(Some(review))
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
    let error_counters = state
        .db
        .counters("error_fingerprint")
        .map_err(|e| e.to_string())?;
    let trace_counters = state.db.counters("task_trace").map_err(|e| e.to_string())?;
    let mut pending_rules = 0;
    for c in error_counters.iter().filter(|c| c.failures >= min_errors) {
        let label = format!("ErrorPattern_Auto_{}", sanitize_fingerprint(&c.key));
        if state
            .db
            .get_promotion(&label)
            .map_err(|e| e.to_string())?
            .is_none()
        {
            pending_rules += 1;
        }
    }
    let mut pending_skills = 0;
    for c in trace_counters.iter().filter(|c| c.successes >= min_skills) {
        let label = format!("SkillDraft_{}", artifact::skill_slug(&c.key));
        if state
            .db
            .get_promotion(&label)
            .map_err(|e| e.to_string())?
            .is_none()
        {
            pending_skills += 1;
        }
    }
    let pending_reviews = state
        .db
        .list_reviews("pending")
        .map_err(|e| e.to_string())?
        .len();
    let due_reviews = state
        .db
        .list_reviews("due")
        .map_err(|e| e.to_string())?
        .len();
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
            if let (Some(tg), Some(chat_id)) = (&state.telegram, state.config.telegram_chat_id) {
                if let Err(err) = tg.send_message(chat_id, &text).await {
                    tracing::warn!("[review] telegram notify failed: {err}");
                }
            }
        }
    }
}

/// Used by status/reviews only; keeps Job/Review types exported for handlers.
pub type JobList = Vec<Job>;

#[cfg(test)]
mod rule_quality_tests {
    use super::sanitize_rule_error;

    #[test]
    fn rejects_wrapped_source_and_skill_dumps() {
        let read_dump = r#"[{"type":"text","text":"Read file /Users/alice/project/src/lib.rs, lines 1-20\n1: use std::fs;"}]"#;
        assert_eq!(sanitize_rule_error(read_dump), None);
        let skill_dump = r#"[{"type":"text","text":"<skill_content name=\"pdca\">Error: not a failure</skill_content>"}]"#;
        assert_eq!(sanitize_rule_error(skill_dump), None);
        let source = "const error_fingerprint = something;";
        assert_eq!(sanitize_rule_error(source), None);
    }

    #[test]
    fn keeps_concise_error_and_redacts_absolute_paths() {
        let raw = r#"[{"type":"text","text":"error[E0425]: cannot find value in /Users/alice/project/src/main.rs"}]"#;
        let cleaned = sanitize_rule_error(raw).unwrap();
        assert!(cleaned.contains("E0425"));
        assert!(cleaned.contains("<path>"));
        assert!(!cleaned.contains("/Users/alice"));
        assert!(sanitize_rule_error("Command failed: npm test -- --watch").is_some());
    }
}

