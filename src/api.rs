use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::engine;
use crate::gateway::CreateExecutionRequest;
use crate::state::AppState;

type ApiError = (StatusCode, Json<Value>);

fn api_err(status: u16, msg: impl Into<String>) -> ApiError {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(json!({ "error": msg.into() })),
    )
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let v1 = Router::new()
        .route("/events", post(post_events))
        .route("/recall", get(get_recall))
        .route("/status", get(get_status))
        .route("/improve", post(post_improve))
        .route("/reviews", get(list_reviews))
        .route("/reviews/{id}/outcome", post(post_review_outcome))
        .route("/notifications/test", post(post_notification_test))
        .route("/executions", post(post_execution).get(list_executions))
        .route("/executions/{id}", get(get_execution))
        .route("/executions/{id}/cancel", post(cancel_execution))
        .route("/executions/{id}/approve", post(approve_execution))
        .route("/executors", get(list_executors))
        .route("/vault/lint", get(get_vault_lint).post(post_vault_lint))
        .route("/vault/analyze", post(post_vault_analyze))
        .route(
            "/notes/drafts",
            get(list_note_drafts).post(create_note_draft),
        )
        .route("/notes/drafts/{id}/approve", post(approve_note_draft))
        .route("/notes/drafts/{id}/reject", post(reject_note_draft))
        .route("/overview", get(get_overview))
        .route("/policy", get(policy_get))
        .route("/policy/evaluate", post(policy_evaluate))
        .route("/collector/ingest", post(collector_ingest))
        .route("/collector/resources", get(collector_resources))
        .route("/collector/refresh", post(collector_refresh))
        .route("/skills", get(skills_get))
        .route("/skills/validate", post(skills_validate))
        .route("/skills/{name}/revoke", post(skills_revoke))
        .route("/plugins", get(plugins_get))
        .route("/maintenance/compact", post(maintenance_compact))
        .route("/rules", get(rules_get))
        .route("/rules/validate", post(rules_validate))
        .route("/rules/trust", post(rules_trust))
        .route("/rules/evaluate", post(rules_evaluate))
        .route("/rules/lifecycle", get(rules_lifecycle))
        .route(
            "/rules/lifecycle/{pack_id}/{rule_id}",
            post(rules_lifecycle_set),
        )
        .route(
            "/adapters/capabilities",
            post(adapters_register).get(adapters_get),
        )
        .route("/adapters/activate", post(adapters_activate))
        .route("/hooks", post(hooks_evaluate))
        .route("/mining/run", post(mining_run))
        .route("/trials", get(trials_list).post(trials_create))
        .route("/trials/{id}", get(trials_get))
        .route("/trials/{id}/runs", post(trials_add_run))
        .route("/trials/{id}/report", get(trials_report))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth));

    let mcp = Router::new()
        .route(
            "/mcp",
            post(crate::mcp::post_mcp).delete(crate::mcp::delete_mcp),
        )
        .layer(middleware::from_fn_with_state(state.clone(), require_auth));

    let dashboard = Router::new()
        .route("/dashboard", get(crate::dashboard::dashboard_page))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth));

    Router::new()
        .route("/health", get(health))
        .merge(dashboard)
        .merge(mcp)
        .nest("/v1", v1)
        .with_state(state)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn require_auth(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if let Some(expected) = state.config.api_token.as_deref().filter(|t| !t.is_empty()) {
        let provided = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let alt = req
            .headers()
            .get("x-api-token")
            .and_then(|v| v.to_str().ok());
        let ok = provided.is_some_and(|p| constant_time_eq(p.as_bytes(), expected.as_bytes()))
            || alt.is_some_and(|p| constant_time_eq(p.as_bytes(), expected.as_bytes()));
        if !ok {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "unauthorized"})),
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "service": "harness-service" }))
}

async fn post_events(
    State(state): State<Arc<AppState>>,
    Json(req): Json<engine::EventRequest>,
) -> Result<Json<engine::EventsResponse>, ApiError> {
    let resp = engine::ingest_events(&state, req.into_events()).await;
    if resp.errors.is_empty() {
        Ok(Json(resp))
    } else {
        // Partial failure: non-2xx lets clients retry the batch; processed
        // event_ids are idempotently skipped on retry.
        Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "event processing failed", "result": resp })),
        ))
    }
}

#[derive(Deserialize)]
struct RecallQuery {
    trigger: String,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
}

async fn get_recall(
    State(state): State<Arc<AppState>>,
    Query(q): Query<RecallQuery>,
) -> Result<Json<Value>, ApiError> {
    match engine::recall_with_query_session(
        &state,
        &q.trigger,
        q.project.as_deref(),
        q.query.as_deref(),
        q.session_id.as_deref(),
    )
    .await
    {
        Ok(v) => Ok(Json(v)),
        Err(err) => {
            if err.starts_with("invalid trigger") {
                Err(api_err(400, err))
            } else {
                Err(api_err(502, err))
            }
        }
    }
}

async fn get_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<engine::StatusResponse>, ApiError> {
    engine::status(&state)
        .map(Json)
        .map_err(|e| api_err(500, e))
}

#[derive(Deserialize, Default)]
struct ImproveRequest {
    #[serde(default)]
    apply: bool,
}

async fn post_improve(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ImproveRequest>,
) -> Result<Json<engine::ImproveReport>, ApiError> {
    engine::run_improve(&state, req.apply)
        .await
        .map(Json)
        .map_err(|e| api_err(500, e))
}

#[derive(Deserialize)]
struct FilterQuery {
    #[serde(default = "default_filter")]
    filter: String,
}

fn default_filter() -> String {
    "all".to_string()
}

async fn list_reviews(
    State(state): State<Arc<AppState>>,
    Query(q): Query<FilterQuery>,
) -> Result<Json<Value>, ApiError> {
    let filter = q.filter.as_str();
    if !["all", "pending", "due"].contains(&filter) {
        return Err(api_err(400, "filter must be all|pending|due"));
    }
    let reviews = state
        .db
        .list_reviews(filter)
        .map_err(|e| api_err(500, e.to_string()))?;
    Ok(Json(json!({ "filter": filter, "reviews": reviews })))
}

#[derive(Deserialize)]
struct OutcomeRequest {
    outcome: String,
    #[serde(default)]
    notes: Option<String>,
}

async fn post_review_outcome(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(req): Json<OutcomeRequest>,
) -> Result<Json<Value>, ApiError> {
    let updated = engine::update_review_outcome(&state, id, &req.outcome, req.notes.as_deref())
        .await
        .map_err(|e| api_err(500, e))?;
    match updated {
        Some(review) => Ok(Json(json!({ "review": review }))),
        None => Err(api_err(404, format!("review {id} not found"))),
    }
}

#[derive(Deserialize)]
struct TestNotifyRequest {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    chat_id: Option<i64>,
}

async fn post_notification_test(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TestNotifyRequest>,
) -> Result<Json<Value>, ApiError> {
    let Some(tg) = &state.telegram else {
        return Err(api_err(
            400,
            "telegram not configured (HARNESS_TELEGRAM_TOKEN)",
        ));
    };
    let chat_id = req
        .chat_id
        .or(state.config.telegram_chat_id)
        .ok_or_else(|| api_err(400, "chat_id or HARNESS_TELEGRAM_CHAT_ID required"))?;
    let message = req
        .message
        .unwrap_or_else(|| "harness-service notification test".to_string());
    tg.send_message(chat_id, &message)
        .await
        .map_err(|e| api_err(502, e))?;
    Ok(Json(json!({ "ok": true, "chat_id": chat_id })))
}

async fn list_executors(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({ "executors": state.gateway.executor_names() }))
}

async fn get_vault_lint(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(crate::vault::overview(&state.config, &state.db))
}

async fn post_vault_lint(
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::vault::VaultLint>, ApiError> {
    crate::vault::run_lint(&state)
        .await
        .map(Json)
        .map_err(|e| api_err(500, e))
}

async fn post_vault_analyze(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    crate::vault::analyze_vault(&state)
        .await
        .map(Json)
        .map_err(|e| api_err(500, e))
}

#[derive(Deserialize, Default)]
struct NoteDraftRequest {
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    related_to: Vec<String>,
}

async fn create_note_draft(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NoteDraftRequest>,
) -> Result<Json<crate::db::NoteDraft>, ApiError> {
    crate::vault::create_note_draft(&state, &req.title, &req.content, &req.tags, &req.related_to)
        .map(Json)
        .map_err(|e| api_err(400, e))
}

#[derive(Deserialize)]
struct DraftQuery {
    #[serde(default = "default_pending")]
    status: String,
}

fn default_pending() -> String {
    "pending".to_string()
}

async fn list_note_drafts(
    State(state): State<Arc<AppState>>,
    Query(q): Query<DraftQuery>,
) -> Result<Json<Value>, ApiError> {
    let drafts = state
        .db
        .list_note_drafts(&q.status)
        .map_err(|e| api_err(500, e.to_string()))?;
    Ok(Json(json!({ "status": q.status, "drafts": drafts })))
}

async fn approve_note_draft(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::db::NoteDraft>, ApiError> {
    let draft = crate::vault::approve_note_draft(&state, id).map_err(|e| api_err(400, e))?;
    let _ = crate::collector::sync_to_openkb(&state.config).await;
    Ok(Json(draft))
}

async fn reject_note_draft(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::db::NoteDraft>, ApiError> {
    crate::vault::reject_note_draft(&state, id)
        .map(Json)
        .map_err(|e| api_err(400, e))
}

async fn get_overview(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(crate::dashboard::overview(&state).await)
}

async fn post_execution(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateExecutionRequest>,
) -> Result<Json<Value>, ApiError> {
    let job = state
        .gateway
        .submit(req)
        .await
        .map_err(|(code, msg)| api_err(code, msg))?;
    let logs = state
        .db
        .job_logs(&job.id)
        .map_err(|e| api_err(500, e.to_string()))?;
    Ok(Json(json!({ "job": job, "logs": logs })))
}

#[derive(Deserialize)]
struct LimitQuery {
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    50
}

async fn list_executions(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let jobs = state
        .gateway
        .list_jobs(q.limit)
        .map_err(|(code, msg)| api_err(code, msg))?;
    Ok(Json(json!({ "jobs": jobs })))
}

async fn get_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state
        .gateway
        .job_with_logs(&id)
        .map(Json)
        .map_err(|(code, msg)| api_err(code, msg))
}

async fn cancel_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let job = state
        .gateway
        .cancel_job(&id)
        .map_err(|(code, msg)| api_err(code, msg))?;
    Ok(Json(json!({ "job": job })))
}

#[derive(Deserialize)]
struct ApproveRequest {
    approve: bool,
}

async fn approve_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ApproveRequest>,
) -> Result<Json<Value>, ApiError> {
    let job = state
        .gateway
        .approve_job(&id, req.approve)
        .map_err(|(code, msg)| api_err(code, msg))?;
    Ok(Json(json!({ "job": job })))
}

#[derive(Deserialize)]
struct PolicyEvaluateRequest {
    executor: String,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    action: Option<String>,
}

async fn policy_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let policy =
        crate::policy::ApprovalPolicy::from_json(&state.config.features.approval_policy_json);
    Json(json!({"rules": policy.rules()}))
}

async fn policy_evaluate(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PolicyEvaluateRequest>,
) -> Json<Value> {
    let policy =
        crate::policy::ApprovalPolicy::from_json(&state.config.features.approval_policy_json);
    let options = json!({"tool": req.tool, "action": req.action});
    let decision = policy.evaluate(&req.executor, &options);
    Json(json!({"decision": decision}))
}

#[derive(Deserialize)]
struct CollectorIngestRequest {
    source: String,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    site: Option<bool>,
    #[serde(default)]
    watch_interval: Option<f64>,
    #[serde(default)]
    depth: Option<u32>,
    #[serde(default)]
    max_pages: Option<usize>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    same_prefix: Option<String>,
    #[serde(default)]
    sitemap: Option<bool>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    url_env: Option<String>,
    #[serde(default)]
    db_url: Option<String>,
    #[serde(default)]
    exclude: Option<Vec<String>>,
    #[serde(default)]
    connector: Option<String>,
    #[serde(default)]
    params: Option<serde_json::Map<String, Value>>,
}

async fn collector_ingest(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CollectorIngestRequest>,
) -> Result<Json<Value>, ApiError> {
    let opts = crate::resources::IngestOptions {
        to: req.to,
        description: req.description.unwrap_or_default(),
        tags: req.tags.unwrap_or_default(),
        site: req.site.unwrap_or(false),
        watch_interval: req.watch_interval.unwrap_or(0.0),
        depth: req.depth,
        max_pages: req.max_pages,
        delay_ms: req.delay_ms,
        same_prefix: req.same_prefix,
        sitemap: req.sitemap,
        query: req.query,
        table: req.table,
        url_env: req.url_env,
        db_url: req.db_url,
        exclude: req.exclude.unwrap_or_default(),
        connector: req.connector,
        params: req.params.unwrap_or_default().into_iter().collect(),
    };
    let collector = crate::collector::Collector::from_config(&state.config);
    match collector.ingest(&req.source, &opts).await {
        Ok(record) => {
            let (indexed, sync_error) = match crate::collector::sync_to_openkb(&state.config).await
            {
                Ok(n) => (Some(n), None),
                Err(e) => (None, Some(e)),
            };
            Ok(Json(json!({
                "status": "ok",
                "record": record,
                "indexed": indexed,
                "sync_error": sync_error
            })))
        }
        Err(err) => Err(api_err(400, err.to_string())),
    }
}

async fn collector_resources(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let collector = crate::collector::Collector::from_config(&state.config);
    collector
        .list_resources()
        .map(|resources| Json(json!({"status": "ok", "resources": resources})))
        .map_err(|err| api_err(500, err.to_string()))
}

async fn collector_refresh(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let collector = crate::collector::Collector::from_config(&state.config);
    let now = chrono::Utc::now().timestamp();
    match collector.refresh_due(now).await {
        Ok(refreshed) => {
            let (indexed, sync_error) = match crate::collector::sync_to_openkb(&state.config).await
            {
                Ok(n) => (Some(n), None),
                Err(e) => (None, Some(e)),
            };
            Ok(Json(json!({
                "status": "ok",
                "refreshed": refreshed,
                "indexed": indexed,
                "sync_error": sync_error
            })))
        }
        Err(err) => Err(api_err(500, err.to_string())),
    }
}

async fn skills_get(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let skills =
        crate::registry::list_skills(&state.db, &state.config).map_err(|err| api_err(500, err))?;
    let issues = crate::registry::validate_skills(&state.db, &state.config);
    Ok(Json(
        json!({"status": "ok", "skills": skills, "issues": issues}),
    ))
}

async fn skills_validate(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let quarantined = crate::registry::quarantine_invalid(&state.db, &state.config)
        .map_err(|err| api_err(500, err))?;
    Ok(Json(json!({"status": "ok", "quarantined": quarantined})))
}

async fn skills_revoke(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let revoked = crate::registry::revoke_skill(&state.db, &state.config, &name)
        .map_err(|err| api_err(400, err))?;
    Ok(Json(json!({"status": "ok", "revoked": revoked})))
}

async fn plugins_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let manifests = crate::plugin::list_manifests(&state.config.features.plugins_dir);
    Json(json!({"status": "ok", "plugins": manifests}))
}

async fn maintenance_compact(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    let cache = state
        .db
        .purge_expired_recall_cache(now)
        .map_err(|err| api_err(500, err.to_string()))?;
    let cutoff = (chrono::Utc::now()
        - chrono::Duration::days(state.config.features.maintenance_retention_days as i64))
    .to_rfc3339();
    let logs = state
        .db
        .purge_old_logs(&cutoff)
        .map_err(|err| api_err(500, err.to_string()))?;
    let outputs = crate::offload::purge_old_outputs(
        &state.config.features.offload_dir,
        state.config.features.maintenance_retention_days,
    );
    Ok(Json(
        json!({"status": "ok", "cache_purged": cache, "logs_pruned": logs, "outputs_pruned": outputs}),
    ))
}

fn parse_rule_pack_body(body: Value) -> Result<crate::rulepack::RulePack, String> {
    let pack_value = body.get("pack").cloned().unwrap_or(body);
    serde_json::from_value::<crate::rulepack::RulePack>(pack_value)
        .map_err(|e| format!("invalid rule pack: {e}"))
}

async fn rules_get(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let packs = crate::rulepack::list_store(&state.db).map_err(|e| api_err(500, e))?;
    let metrics: Vec<Value> = crate::lifecycle::list_metrics(&state.db)
        .into_iter()
        .map(|m| {
            let recommendation = crate::lifecycle::recommendation(&m);
            let mut value = serde_json::to_value(&m).unwrap_or_else(|_| json!({}));
            value["recommendation"] = json!(recommendation);
            value
        })
        .collect();
    Ok(Json(
        json!({"status": "ok", "packs": packs, "lifecycle": metrics}),
    ))
}

async fn rules_validate(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    match parse_rule_pack_body(body) {
        Ok(pack) => {
            let errors = crate::rulepack::validate_pack(&pack);
            let digest = crate::rulepack::canonical_digest(&pack);
            Json(json!({"valid": errors.is_empty(), "errors": errors, "digest": digest}))
        }
        Err(err) => Json(json!({"valid": false, "errors": [err], "digest": null})),
    }
}

async fn rules_trust(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let pack = parse_rule_pack_body(body).map_err(|e| api_err(422, e))?;
    match crate::rulepack::trust_pack(&state.db, &pack) {
        Ok(stored) => Ok(Json(json!({"status": "ok", "pack": stored}))),
        Err(errors) => Err(api_err(
            422,
            format!("rule pack rejected: {}", errors.join("; ")),
        )),
    }
}

#[derive(Deserialize)]
struct RuleEvaluateRequest {
    #[serde(flatten)]
    input: crate::rulepack::RuleInput,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    outcome: Option<String>,
}

async fn rules_evaluate(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RuleEvaluateRequest>,
) -> Result<Json<Value>, ApiError> {
    let mode = req.mode.as_deref().unwrap_or("active");
    let result = crate::lifecycle::evaluate(&state.db, &req.input, mode, req.outcome.as_deref())
        .map_err(|e| api_err(500, e))?;
    let rendered = crate::rulepack::render_templates(&result.delivered, &req.input.facts);
    Ok(Json(json!({
        "status": "ok",
        "decision": result.evaluation.decision,
        "matches": result.delivered,
        "observed": result.observed,
        "rendered": rendered
    })))
}

async fn rules_lifecycle(State(state): State<Arc<AppState>>) -> Json<Value> {
    let entries: Vec<Value> = crate::lifecycle::list_metrics(&state.db)
        .into_iter()
        .map(|m| {
            let recommendation = crate::lifecycle::recommendation(&m);
            let mut value = serde_json::to_value(&m).unwrap_or_else(|_| json!({}));
            value["recommendation"] = json!(recommendation);
            value
        })
        .collect();
    Json(json!({"status": "ok", "metrics": entries}))
}

#[derive(Deserialize)]
struct LifecycleStatusRequest {
    status: String,
}

async fn rules_lifecycle_set(
    State(state): State<Arc<AppState>>,
    Path((pack_id, rule_id)): Path<(String, String)>,
    Json(req): Json<LifecycleStatusRequest>,
) -> Result<Json<Value>, ApiError> {
    let metric = crate::lifecycle::set_status(&state.db, &pack_id, &rule_id, &req.status)
        .map_err(|e| api_err(400, e))?;
    let recommendation = crate::lifecycle::recommendation(&metric);
    Ok(Json(
        json!({"status": "ok", "metric": metric, "recommendation": recommendation}),
    ))
}

async fn adapters_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"status": "ok", "adapters": crate::adapter::list(&state.db)}))
}

async fn adapters_register(
    State(state): State<Arc<AppState>>,
    Json(manifest): Json<crate::adapter::AdapterManifest>,
) -> Result<Json<Value>, ApiError> {
    crate::adapter::register(&state.db, &manifest).map_err(|errs| {
        api_err(
            422,
            format!("invalid adapter manifest: {}", errs.join("; ")),
        )
    })?;
    Ok(Json(json!({"status": "ok", "adapter": manifest})))
}

#[derive(Deserialize)]
struct AdapterActivateRequest {
    adapter_id: String,
    #[serde(default)]
    pack_ids: Option<Vec<String>>,
}

async fn adapters_activate(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdapterActivateRequest>,
) -> Result<Json<Value>, ApiError> {
    let manifest = crate::adapter::get(&state.db, &req.adapter_id)
        .ok_or_else(|| api_err(404, format!("adapter '{}' not registered", req.adapter_id)))?;
    let mut packs = crate::rulepack::trusted_packs(&state.db);
    if let Some(ids) = req.pack_ids.as_deref() {
        packs.retain(|p| ids.iter().any(|id| id == &p.pack_id));
    }
    let check = crate::adapter::validate_activation(&manifest, &packs);
    if !check.ok {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error": "capability activation refused", "check": check})),
        ));
    }
    Ok(Json(json!({"status": "ok", "check": check})))
}

#[derive(Deserialize)]
struct HookRequest {
    adapter_id: String,
    #[serde(flatten)]
    eval: RuleEvaluateRequest,
}

async fn hooks_evaluate(
    State(state): State<Arc<AppState>>,
    Json(req): Json<HookRequest>,
) -> Result<Json<Value>, ApiError> {
    let manifest = crate::adapter::get(&state.db, &req.adapter_id)
        .ok_or_else(|| api_err(404, format!("adapter '{}' not registered", req.adapter_id)))?;
    let mode = req.eval.mode.as_deref().unwrap_or("active");
    let result = crate::lifecycle::evaluate(
        &state.db,
        &req.eval.input,
        mode,
        req.eval.outcome.as_deref(),
    )
    .map_err(|e| api_err(500, e))?;
    let mut missing = Vec::new();
    for matched in &result.delivered {
        let capability =
            crate::adapter::capability_for_match(&req.eval.input.event, &matched.action);
        if !manifest.capabilities.supports(capability) {
            missing.push(format!(
                "{}:{} requires capability '{}'",
                matched.pack_id, matched.rule_id, capability
            ));
        }
    }
    if !missing.is_empty() {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error": "adapter capability check failed", "errors": missing})),
        ));
    }
    let rendered = crate::rulepack::render_templates(&result.delivered, &req.eval.input.facts);
    Ok(Json(json!({
        "status": "ok",
        "decision": result.evaluation.decision,
        "matches": result.delivered,
        "observed": result.observed,
        "rendered": rendered
    })))
}

#[derive(Deserialize, Default)]
struct MiningRunRequest {
    #[serde(default)]
    apply: bool,
    #[serde(default)]
    min_occurrences: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn mining_run(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MiningRunRequest>,
) -> Result<Json<Value>, ApiError> {
    let min_occurrences = req
        .min_occurrences
        .unwrap_or(state.config.features.failure_min_occurrences)
        .max(1);
    let limit = req.limit.unwrap_or(20).clamp(1, 100);
    let report = crate::mining::run(&state, req.apply, min_occurrences, limit)
        .map_err(|e| api_err(400, e))?;
    Ok(Json(json!({"status": "ok", "report": report})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialCreateRequest {
    name: String,
    #[serde(default)]
    hypothesis: String,
    #[serde(default)]
    variants: Vec<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    metric: Option<String>,
    #[serde(default)]
    holdout: bool,
    #[serde(default)]
    budget_usd: Option<f64>,
}

async fn trials_create(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TrialCreateRequest>,
) -> Result<Json<Value>, ApiError> {
    let exp = crate::trials::create(
        &state.db,
        req.name,
        req.hypothesis,
        req.variants,
        req.model,
        req.metric,
        req.holdout,
        req.budget_usd,
    )
    .map_err(|e| api_err(400, e))?;
    Ok(Json(json!({"status": "ok", "experiment": exp})))
}

async fn trials_list(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"status": "ok", "experiments": crate::trials::list(&state.db)}))
}

async fn trials_get(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<Value>, ApiError> {
    let experiment = crate::trials::get(&state.db, id)
        .ok_or_else(|| api_err(404, format!("experiment {id} not found")))?;
    Ok(Json(json!({"status": "ok", "experiment": experiment})))
}

#[derive(Deserialize)]
struct TrialRunRequest {
    variant: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    holdout: bool,
    success: bool,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    tokens: Option<u64>,
    #[serde(default)]
    cost_usd: Option<f64>,
    #[serde(default)]
    latency_ms: Option<u64>,
    #[serde(default)]
    notes: Option<String>,
}

async fn trials_add_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
    Json(req): Json<TrialRunRequest>,
) -> Result<Json<Value>, ApiError> {
    let run = crate::trials::ExperimentRun {
        variant: req.variant,
        model: req.model,
        holdout: req.holdout,
        success: req.success,
        score: req.score,
        tokens: req.tokens,
        cost_usd: req.cost_usd,
        latency_ms: req.latency_ms,
        notes: req.notes,
        created_at: crate::db::now_rfc3339(),
    };
    let experiment = crate::trials::add_run(&state.db, id, run).map_err(|e| api_err(400, e))?;
    Ok(Json(json!({"status": "ok", "experiment": experiment})))
}

async fn trials_report(
    State(state): State<Arc<AppState>>,
    Path(id): Path<u64>,
) -> Result<Json<Value>, ApiError> {
    let report = crate::trials::report(&state.db, id).map_err(|e| api_err(404, e))?;
    Ok(Json(json!({"status": "ok", "report": report})))
}
