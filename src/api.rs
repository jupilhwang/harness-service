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
        .route("/notes/drafts", get(list_note_drafts).post(create_note_draft))
        .route("/notes/drafts/{id}/approve", post(approve_note_draft))
        .route("/notes/drafts/{id}/reject", post(reject_note_draft))
        .route("/overview", get(get_overview))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth));

    let mcp = Router::new()
        .route(
            "/mcp",
            post(crate::mcp::post_mcp).delete(crate::mcp::delete_mcp),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_auth,
        ));

    Router::new()
        .route("/health", get(health))
        .route("/dashboard", get(crate::dashboard::dashboard_page))
        .merge(mcp)
        .nest("/v1", v1)
        .with_state(state)
}

async fn require_auth(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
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
        let ok = provided == Some(expected) || alt == Some(expected);
        if !ok {
            return (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauthorized"}))).into_response();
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
}

async fn get_recall(
    State(state): State<Arc<AppState>>,
    Query(q): Query<RecallQuery>,
) -> Result<Json<Value>, ApiError> {
    match engine::recall(&state, &q.trigger, q.project.as_deref()).await {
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

async fn get_status(State(state): State<Arc<AppState>>) -> Result<Json<engine::StatusResponse>, ApiError> {
    engine::status(&state).map(Json).map_err(|e| api_err(500, e))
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
        return Err(api_err(400, "telegram not configured (HARNESS_TELEGRAM_TOKEN)"));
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

async fn post_vault_lint(State(state): State<Arc<AppState>>) -> Result<Json<crate::vault::VaultLint>, ApiError> {
    crate::vault::run_lint(&state).await.map(Json).map_err(|e| api_err(500, e))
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
    crate::vault::approve_note_draft(&state, id)
        .map(Json)
        .map_err(|e| api_err(400, e))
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
