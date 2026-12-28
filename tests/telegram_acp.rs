use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Path;
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use harness_service::config::Config;
use harness_service::openkb::{MemoryOpenKb, OpenKb};
use harness_service::state::build_state;
use harness_service::telegram;

fn base_config(dir: &std::path::Path) -> Config {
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
        workspace_roots: vec![],
        max_concurrency: 2,
        job_timeout_secs: 15,
        min_errors: 2,
        min_skills: 3,
        auto_improve: false,
        scheduler_interval_secs: 0,
        recall_max_chars: 32000,
        recall_max_block_chars: 2000,
        recall_max_blocks: 24,
        recall_max_section_blocks: 8,
    }
}

fn write_fake_opencode(dir: &std::path::Path, trace: &std::path::Path) -> String {
    let script_path = dir.join("fake-opencode.py");
    let trace_s = trace.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        r#"#!/usr/bin/env python3
import sys, json, time

TRACE = "{trace_s}"
try:
    with open(TRACE + ".counter") as f:
        counter = int(f.read().strip() or "0")
except FileNotFoundError:
    counter = 0

def log(obj):
    with open(TRACE, "a") as f:
        f.write(json.dumps(obj) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

log({{"event": "start", "argv": sys.argv[1:]}})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    m = json.loads(line)
    method = m.get("method")
    mid = m.get("id")
    p = m.get("params", {{}})
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"protocolVersion": 1, "agentCapabilities": {{}}}}}})
    elif method == "session/new":
        counter += 1
        with open(TRACE + ".counter", "w") as f:
            f.write(str(counter))
        sid = f"ses_fake_{{counter}}"
        log({{"event": "new", "sessionId": sid, "cwd": p.get("cwd")}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": sid, "configOptions": []}}}})
    elif method == "session/resume":
        log({{"event": "resume", "sessionId": p.get("sessionId"), "cwd": p.get("cwd")}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"configOptions": []}}}})
    elif method == "session/set_config_option":
        log({{"event": "model", "configId": p.get("configId"), "value": p.get("value")}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"configOptions": []}}}})
    elif method == "session/prompt":
        prompt = p.get("prompt", [{{}}])[0].get("text", "")
        log({{"event": "prompt", "text": prompt}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": p.get("sessionId"), "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Hello "}}}}}}}})
        send({{"jsonrpc": "2.0", "id": 999, "method": "session/request_permission", "params": {{"options": [{{"optionId": "reject", "kind": "reject_once"}}, {{"optionId": "allow_once", "kind": "allow_once"}}]}}}})
        # wait for permission reply before finishing the turn
        deadline = time.time() + 5
        while time.time() < deadline:
            rl = sys.stdin.readline()
            if not rl:
                break
            rm = json.loads(rl)
            if rm.get("id") == 999:
                log({{"event": "permission_reply", "result": rm.get("result")}})
                break
        time.sleep(1.5)
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": p.get("sessionId"), "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "world\n\n<dcp-system-reminder>\nsecret harness note\n</dcp-system-reminder>\n\n@99@"}}}}}}}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
"#
    );
    fs::write(&script_path, script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();
    script_path.to_string_lossy().to_string()
}

struct TgMock {
    base: String,
    queue: Arc<Mutex<Vec<Value>>>,
    sent: Arc<Mutex<Vec<(i64, Value)>>>,
    edits: Arc<Mutex<Vec<Value>>>,
}

async fn start_tg_mock() -> TgMock {
    let queue: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sent: Arc<Mutex<Vec<(i64, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let edits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::new(Mutex::new(100i64));

    let (q2, s2, e2, c2) = (queue.clone(), sent.clone(), edits.clone(), counter.clone());
    let app = Router::new().route(
        "/botTESTTOKEN/{method}",
        any(move |Path(method): Path<String>, body: axum::body::Bytes| {
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let q = q2.clone();
            let s = s2.clone();
            let e = e2.clone();
            let c = c2.clone();
            async move {
                match method.as_str() {
                    "getUpdates" => {
                        let mut items = q.lock().unwrap();
                        let out: Vec<Value> = items.drain(..).collect();
                        Json(json!({"ok": true, "result": out}))
                    }
                    "sendMessage" => {
                        let mut n = c.lock().unwrap();
                        *n += 1;
                        let mid = *n;
                        let chat = body.get("chat_id").and_then(Value::as_i64).unwrap_or(0);
                        s.lock().unwrap().push((mid, body.clone()));
                        Json(json!({"ok": true, "result": {"message_id": mid, "chat": {"id": chat}}}))
                    }
                    "editMessageText" => {
                        e.lock().unwrap().push(body.clone());
                        Json(json!({"ok": true, "result": {"message_id": body.get("message_id")}}))
                    }
                    _ => Json(json!({"ok": true, "result": true})),
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    TgMock {
        base: format!("http://{addr}"),
        queue,
        sent,
        edits,
    }
}

async fn wait_until<F>(what: &str, mut f: F)
where
    F: FnMut() -> bool,
{
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn telegram_prompt_streams_deepseek_session_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let trace = dir.path().join("trace.jsonl");
    let fake_bin = write_fake_opencode(dir.path(), &trace);

    let mock = start_tg_mock().await;
    std::env::set_var("HARNESS_TELEGRAM_API_BASE", &mock.base);
    std::env::remove_var("HARNESS_TELEGRAM_MODEL");

    let mut cfg = base_config(dir.path());
    cfg.opencode_bin = fake_bin;
    cfg.telegram_token = Some("TESTTOKEN".into());
    cfg.telegram_allowlist = vec![111];
    cfg.telegram_chat_id = Some(111);
    cfg.workspace_roots = vec![ws.clone()];

    let kb = Arc::new(MemoryOpenKb::default());
    let state = build_state(cfg, kb as Arc<dyn OpenKb>).unwrap();
    telegram::spawn_poller(state.clone());

    mock.queue.lock().unwrap().push(json!({
        "update_id": 1001,
        "message": {"chat": {"id": 111}, "text": "first question"}
    }));

    for _ in 0..200 {
        if state
            .db
            .list_jobs(20)
            .unwrap()
            .iter()
            .any(|j| j.executor == "opencode" && j.prompt == "first question" && j.status == "succeeded")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let jobs = state.db.list_jobs(20).unwrap();
    if !jobs.iter().any(|j| j.prompt == "first question" && j.status == "succeeded") {
        panic!(
            "first job failed: {:?}\ntrace={:?}\nsent={:?}",
            jobs.iter().map(|j| (&j.status, &j.error)).collect::<Vec<_>>(),
            fs::read_to_string(&trace).unwrap_or_default(),
            mock.sent.lock().unwrap()
        );
    }

    // 최종 텍스트("Hello world")가 라이브 메시지 편집(또는 최초 전송)으로 반영될 때까지 대기
    let mut delivered_clean = false;
    for _ in 0..200 {
        let edits = mock.edits.lock().unwrap();
        let sent = mock.sent.lock().unwrap();
        delivered_clean = edits.iter().any(|e| e.get("text").and_then(Value::as_str) == Some("Hello world"))
            || sent.iter().any(|(_, b)| b.get("text").and_then(Value::as_str) == Some("Hello world"));
        drop(edits);
        drop(sent);
        if delivered_clean {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(delivered_clean, "edits={:?} sent={:?}", mock.edits.lock().unwrap(), mock.sent.lock().unwrap());

    let edits = mock.edits.lock().unwrap();
    let sent = mock.sent.lock().unwrap();
    let partial_edits = edits.iter().filter(|e| {
        let t = e.get("text").and_then(Value::as_str).unwrap_or("");
        t.contains("Hello") && !t.contains("world")
    }).count();
    let partial_sent = sent.iter().filter(|(_, b)| {
        let t = b.get("text").and_then(Value::as_str).unwrap_or("");
        t.starts_with("Hello") && !t.contains("world")
    }).count();
    assert!(
        partial_edits + partial_sent > 0,
        "expected partial live message before full response, got edits: {:?}, sent: {:?}",
        edits,
        sent
    );
    drop(edits);
    drop(sent);
    wait_until("clean final edit delivered", || {
        let edits = mock.edits.lock().unwrap();
        let sent = mock.sent.lock().unwrap();
        let clean_ok = edits
            .iter()
            .any(|e| e.get("text").and_then(Value::as_str) == Some("Hello world"))
            || sent.iter().any(|(_, b)| b.get("text").and_then(Value::as_str) == Some("Hello world"));
        let any_noise = edits
            .iter()
            .filter(|e| e.get("text").and_then(Value::as_str).unwrap_or("").contains("world"))
            .any(|e| e.get("text").and_then(Value::as_str).unwrap_or("").contains("dcp-system-reminder"));
        clean_ok && !any_noise
    })
    .await;

    let trace_lines: Vec<Value> = fs::read_to_string(&trace)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(trace_lines.iter().any(|v| v["event"] == "model" && v["value"] == "opencode-go/deepseek-v4.1-flash"));
    assert!(trace_lines.iter().any(|v| v["event"] == "permission_reply"
        && v.pointer("/result/outcome/optionId").and_then(Value::as_str) == Some("allow_once")));

    // 두 번째 메시지는 이전 세션 ses_fake_1을 resume 해야 한다.
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1002,
        "message": {"chat": {"id": 111}, "text": "second question"}
    }));
    wait_until("second question resumed session", || {
        fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| v["event"] == "resume" && v["sessionId"] == "ses_fake_1")
    })
    .await;
    assert!(state.db.get_telegram_session(111, &ws.to_string_lossy()).unwrap() == Some("ses_fake_1".into()));

    // 비허용 chat은 무시된다.
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1003,
        "message": {"chat": {"id": 222}, "text": "intruder prompt"}
    }));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!state.db.list_jobs(50).unwrap().iter().any(|j| j.prompt == "intruder prompt"));

    // /new 이후에는 새 세션을 생성한다.
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1004,
        "message": {"chat": {"id": 111}, "text": "/new"}
    }));
    wait_until("new session confirmation", || {
        mock.sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, b)| b.get("text").and_then(Value::as_str).unwrap_or("").contains("새 OpenCode 세션"))
    })
    .await;
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1005,
        "message": {"chat": {"id": 111}, "text": "after reset"}
    }));
    wait_until("fresh session created after /new", || {
        fs::read_to_string(&trace)
            .unwrap()
            .contains("ses_fake_2")
    })
    .await;
}
