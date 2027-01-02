//! Minimal MCP (Streamable HTTP JSON-RPC) facade over openkb plus harness tools.
//! Clients register only harness-service; openkb tools are proxied, and
//! memory recall is routed through harness-service policy/scoping.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::engine;
use crate::state::AppState;

fn harness_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "harness_recall",
            "description": "Recall memory through harness-service (project-scoped when project is given) and return an enriched ContextPacket with graph links and live harness state. Triggers: session_start, before_task, before_delegate, on_failure.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "trigger": {"type": "string", "enum": ["session_start", "before_task", "before_delegate", "on_failure"]},
                    "project": {"type": "string"},
                    "query": {"type": "string"},
                    "session_id": {"type": "string", "description": "Optional client session id for delivery/usage attribution; report session-end to record outcome."}
                },
                "required": ["trigger"]
            }
        }),
        json!({
            "name": "harness_status",
            "description": "Harness-service status: recent events, pending promotions/reviews, jobs.",
            "inputSchema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": "harness_improve",
            "description": "Promote repeated failures to rules and successful tasks to skill drafts. apply=false is dry-run.",
            "inputSchema": {
                "type": "object",
                "properties": {"apply": {"type": "boolean"}}
            }
        }),
        json!({
            "name": "harness_reviews",
            "description": "List verification review items (filter: all|pending|due).",
            "inputSchema": {
                "type": "object",
                "properties": {"filter": {"type": "string", "enum": ["all", "pending", "due"]}}
            }
        }),
        json!({
            "name": "harness_traverse",
            "description": "Traverse openkb graph links from a memory block label (optionally scoped to a project; global blocks are included).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "label": {"type": "string"},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 8},
                    "relation": {"type": "string"},
                    "project": {"type": "string"}
                },
                "required": ["label"]
            }
        }),
    ]
}

fn rewrite_initialize(mut body: Value) -> Value {
    if let Some(result) = body.get_mut("result") {
        result["serverInfo"] = json!({
            "name": "harness-service",
            "version": env!("CARGO_PKG_VERSION")
        });
        result["instructions"] = json!(
            "Harness Service MCP boundary. Prefer harness_recall for session/task recall. \
             openkb tools are proxied through harness-service; openkb_memory action=recall \
             is routed through harness-service recall (pass project when known). \
             Use harness_traverse to inspect explicit graph links between entities."
        );
    }
    body
}

struct Forwarded {
    body: Value,
    session_id: Option<String>,
}

async fn forward(
    client: &reqwest::Client,
    url: &str,
    method: reqwest::Method,
    item: Option<&Value>,
    session_id: Option<&str>,
) -> Result<Forwarded, String> {
    let mut req = client
        .request(method, url)
        .header("content-type", "application/json")
        .header("accept", "application/json");
    if let Some(sid) = session_id.filter(|s| !s.trim().is_empty()) {
        req = req.header("mcp-session-id", sid);
    }
    if let Some(item) = item {
        req = req.json(item);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("openkb MCP request failed: {e}"))?;
    let status = resp.status();
    let new_sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "openkb MCP returned {status}: {}",
            text.chars().take(200).collect::<String>()
        ));
    }
    let body = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).map_err(|e| format!("invalid openkb MCP JSON: {e}"))?
    };
    Ok(Forwarded {
        body,
        session_id: new_sid,
    })
}

async fn call_harness(state: &AppState, name: &str, args: &Value) -> Value {
    let outcome: Result<Value, String> = match name {
        "harness_recall" => {
            let trigger = args.get("trigger").and_then(Value::as_str).unwrap_or("");
            let project = args.get("project").and_then(Value::as_str);
            let query = args.get("query").and_then(Value::as_str);
            let session_id = args.get("session_id").and_then(Value::as_str);
            engine::recall_with_query_session(state, trigger, project, query, session_id).await
        }
        "openkb_memory" => {
            let trigger = args
                .get("trigger")
                .and_then(Value::as_str)
                .unwrap_or("session_start");
            let project = args.get("project").and_then(Value::as_str);
            let query = args.get("query").and_then(Value::as_str);
            let session_id = args.get("session_id").and_then(Value::as_str);
            engine::recall_with_query_session(state, trigger, project, query, session_id).await
        }
        "harness_status" => {
            engine::status(state).and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
        }
        "harness_improve" => {
            let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);
            engine::run_improve(state, apply)
                .await
                .and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
        }
        "harness_reviews" => {
            let filter = args
                .get("filter")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            state
                .db
                .list_reviews(filter)
                .map_err(|e| e.to_string())
                .and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
        }
        "harness_traverse" => {
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match label {
                Some(label) => {
                    let depth = args
                        .get("depth")
                        .and_then(Value::as_u64)
                        .unwrap_or(2)
                        .clamp(1, 8) as u32;
                    let relation = args
                        .get("relation")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|r| !r.is_empty());
                    let project = args
                        .get("project")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|p| !p.is_empty());
                    state
                        .openkb
                        .traverse_scoped(label, depth, relation, project)
                        .await
                        .map(|items| {
                            let count = items.len();
                            json!({
                                "label": label,
                                "depth": depth,
                                "relation": relation,
                                "project": project,
                                "count": count,
                                "results": items,
                            })
                        })
                }
                None => Err("label must not be empty".to_string()),
            }
        }
        other => Err(format!("unknown tool: {other}")),
    };
    match outcome {
        Ok(v) => json!({
            "content": [{"type": "text", "text": v.to_string()}],
            "isError": false
        }),
        Err(e) => json!({
            "content": [{"type": "text", "text": e}],
            "isError": true
        }),
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

pub async fn post_mcp(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {"code": -32700, "message": format!("Parse error: {e}")}
                })),
            )
                .into_response()
        }
    };
    let is_batch = parsed.is_array();
    let items: Vec<Value> = match parsed.as_array() {
        Some(arr) => arr.clone(),
        None => vec![parsed],
    };
    if is_batch && items.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {"code": -32600, "message": "Invalid Request: empty batch"}
            })),
        )
            .into_response();
    }

    let url = state.config.openkb_mcp_url.clone();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut session_id = header_str(&headers, "mcp-session-id").map(str::to_string);
    let mut responses: Vec<Value> = vec![];

    for item in &items {
        let method = item.get("method").and_then(Value::as_str).unwrap_or("");
        let id = item.get("id").cloned();
        match method {
            "ping" if id.is_some() => {
                responses.push(json!({"jsonrpc": "2.0", "id": id, "result": {}}));
            }
            "tools/list" if id.is_some() => {
                let openkb_tools = match forward(
                    &client,
                    &url,
                    reqwest::Method::POST,
                    Some(item),
                    session_id.as_deref(),
                )
                .await
                {
                    Ok(f) => {
                        if let Some(sid) = f.session_id {
                            session_id = Some(sid);
                        }
                        f.body
                            .pointer("/result/tools")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    }
                    Err(err) => {
                        tracing::warn!("[mcp] openkb tools/list failed: {err}");
                        vec![]
                    }
                };
                let mut tools = openkb_tools;
                tools.extend(harness_tools());
                responses.push(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"tools": tools}
                }));
            }
            "tools/call" if id.is_some() => {
                let name = item
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let args = item
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let local = name.starts_with("harness_")
                    || (name == "openkb_memory"
                        && args.get("action").and_then(Value::as_str) == Some("recall"));
                if local {
                    let result = call_harness(&state, name, &args).await;
                    responses.push(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                } else {
                    match forward(
                        &client,
                        &url,
                        reqwest::Method::POST,
                        Some(item),
                        session_id.as_deref(),
                    )
                    .await
                    {
                        Ok(f) => {
                            if let Some(sid) = f.session_id {
                                session_id = Some(sid);
                            }
                            if !f.body.is_null() {
                                responses.push(f.body);
                            }
                        }
                        Err(err) => responses.push(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": -32603, "message": err}
                        })),
                    }
                }
            }
            _ => match forward(
                &client,
                &url,
                reqwest::Method::POST,
                Some(item),
                session_id.as_deref(),
            )
            .await
            {
                Ok(f) => {
                    if let Some(sid) = f.session_id {
                        session_id = Some(sid);
                    }
                    if id.is_some() && !f.body.is_null() {
                        let body = if method == "initialize" {
                            rewrite_initialize(f.body)
                        } else {
                            f.body
                        };
                        responses.push(body);
                    }
                }
                Err(err) => {
                    if let Some(id) = id {
                        responses.push(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": -32603, "message": err}
                        }));
                    }
                }
            },
        }
    }

    if responses.is_empty() {
        return StatusCode::ACCEPTED.into_response();
    }
    let payload = if is_batch {
        Value::Array(responses)
    } else {
        responses.remove(0)
    };
    let mut resp = Json(payload).into_response();
    if let Some(sid) = session_id {
        if let Ok(value) = HeaderValue::from_str(&sid) {
            resp.headers_mut().insert("mcp-session-id", value);
        }
    }
    resp
}

pub async fn delete_mcp(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    match forward(
        &client,
        &state.config.openkb_mcp_url,
        reqwest::Method::DELETE,
        None,
        header_str(&headers, "mcp-session-id"),
    )
    .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::BAD_GATEWAY, err).into_response(),
    }
}
