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
        workspace_roots: vec![dir.to_path_buf()],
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

fn write_fake_opencode(dir: &std::path::Path, trace: &std::path::Path) -> String {
    let script_path = dir.join("fake-opencode.py");
    let trace_s = trace
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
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
    rich: Arc<Mutex<Vec<Value>>>,
    drafts: Arc<Mutex<Vec<Value>>>,
    callbacks: Arc<Mutex<Vec<Value>>>,
    commands: Arc<Mutex<Vec<Value>>>,
}

async fn start_tg_mock() -> TgMock {
    let queue: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sent: Arc<Mutex<Vec<(i64, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let edits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let rich: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let drafts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let callbacks: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let commands: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::new(Mutex::new(100i64));

    let (q2, s2, e2, r2, d2, cb2, cm2, c2) = (
        queue.clone(),
        sent.clone(),
        edits.clone(),
        rich.clone(),
        drafts.clone(),
        callbacks.clone(),
        commands.clone(),
        counter.clone(),
    );
    let app = Router::new().route(
        "/botTESTTOKEN/{method}",
        any(move |Path(method): Path<String>, body: axum::body::Bytes| {
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let q = q2.clone();
            let s = s2.clone();
            let e = e2.clone();
            let r = r2.clone();
            let d = d2.clone();
            let cb = cb2.clone();
            let cm = cm2.clone();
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
                    "sendRichMessage" => {
                        let mut n = c.lock().unwrap();
                        *n += 1;
                        let mid = *n;
                        let chat = body.get("chat_id").and_then(Value::as_i64).unwrap_or(0);
                        r.lock().unwrap().push(body.clone());
                        Json(json!({"ok": true, "result": {"message_id": mid, "chat": {"id": chat}}}))
                    }
                    "sendMessageDraft" | "sendRichMessageDraft" => {
                        d.lock().unwrap().push(json!({"method": method, "body": body.clone()}));
                        Json(json!({"ok": true, "result": true}))
                    }
                    "editMessageText" => {
                        e.lock().unwrap().push(body.clone());
                        Json(json!({"ok": true, "result": {"message_id": body.get("message_id")}}))
                    }
                    "answerCallbackQuery" => {
                        cb.lock().unwrap().push(body.clone());
                        Json(json!({"ok": true, "result": true}))
                    }
                    "setMyCommands" => {
                        cm.lock().unwrap().push(body.clone());
                        Json(json!({"ok": true, "result": true}))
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
        rich,
        drafts,
        callbacks,
        commands,
    }
}

fn message_text(body: &Value) -> &str {
    body.pointer("/rich_message/markdown")
        .and_then(Value::as_str)
        .or_else(|| body.get("text").and_then(Value::as_str))
        .unwrap_or("")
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
    cfg.features.approval_policy_json =
        r#"[{"executor":"opencode","tool":"*","action":"*","decision":"allow"}]"#.into();

    let kb = Arc::new(MemoryOpenKb::default());
    let state = build_state(cfg, kb as Arc<dyn OpenKb>).unwrap();
    telegram::spawn_poller(state.clone());

    mock.queue.lock().unwrap().push(json!({
        "update_id": 1001,
        "message": {"chat": {"id": 111}, "text": "first question"}
    }));

    for _ in 0..200 {
        if state.db.list_jobs(20).unwrap().iter().any(|j| {
            j.executor == "opencode" && j.prompt == "first question" && j.status == "succeeded"
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let jobs = state.db.list_jobs(20).unwrap();
    if !jobs
        .iter()
        .any(|j| j.prompt == "first question" && j.status == "succeeded")
    {
        panic!(
            "first job failed: {:?}\ntrace={:?}\nsent={:?}",
            jobs.iter()
                .map(|j| (&j.status, &j.error))
                .collect::<Vec<_>>(),
            fs::read_to_string(&trace).unwrap_or_default(),
            mock.sent.lock().unwrap()
        );
    }

    wait_until("clean final rich message delivered", || {
        let rich = mock.rich.lock().unwrap();
        rich.iter().any(|b| message_text(b) == "Hello world")
    })
    .await;
    let rich = mock.rich.lock().unwrap();
    let final_msg = rich
        .iter()
        .find(|b| message_text(b) == "Hello world")
        .expect("final rich message");
    assert!(
        final_msg.get("reply_markup").is_none(),
        "final message should not have bottom buttons"
    );
    drop(rich);

    let drafts = mock.drafts.lock().unwrap();
    let partial_drafts = drafts
        .iter()
        .filter(|d| {
            let text = message_text(d.get("body").unwrap_or(&Value::Null));
            text.contains("Hello") && !text.contains("world")
        })
        .count();
    assert!(
        partial_drafts > 0,
        "expected partial live draft before full response, got drafts: {:?}",
        *drafts
    );
    let edits = mock.edits.lock().unwrap();
    let sent = mock.sent.lock().unwrap();
    let any_noise = mock
        .rich
        .lock()
        .unwrap()
        .iter()
        .chain(edits.iter())
        .chain(sent.iter().map(|(_, b)| b))
        .chain(drafts.iter().map(|d| d.get("body").unwrap_or(&Value::Null)))
        .filter(|b| message_text(b).contains("world"))
        .any(|b| message_text(b).contains("dcp-system-reminder"));
    assert!(!any_noise, "noise leaked into delivered message");
    drop(drafts);
    drop(edits);
    drop(sent);

    wait_until("setMyCommands called", || {
        !mock.commands.lock().unwrap().is_empty()
    })
    .await;
    let commands = mock.commands.lock().unwrap();
    let names: Vec<String> = commands[0]
        .pointer("/commands")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|c| c.get("command").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert!(names.contains(&"new".to_string()), "commands={names:?}");
    assert!(names.contains(&"exec".to_string()), "commands={names:?}");
    drop(commands);

    let trace_lines: Vec<Value> = fs::read_to_string(&trace)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(trace_lines
        .iter()
        .any(|v| v["event"] == "model" && v["value"] == "opencode-go/deepseek-v4.1-flash"));
    assert!(trace_lines
        .iter()
        .any(|v| v["event"] == "model" && v["configId"] == "effort" && v["value"] == "high"));
    assert!(
        trace_lines.iter().any(|v| v["event"] == "permission_reply"
            && v.pointer("/result/outcome/optionId")
                .and_then(Value::as_str)
                == Some("allow_once")),
        "trace={trace_lines:?}"
    );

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
    assert!(
        state
            .db
            .get_telegram_session(111, &ws.to_string_lossy())
            .unwrap()
            == Some("ses_fake_1".into())
    );

    // 최종 메시지의 "새 세션" 콜백 버튼은 세션을 초기화하고 answerCallbackQuery로 응답한다.
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1006,
        "callback_query": {
            "id": "cb-new-session",
            "data": "new_session",
            "message": {"chat": {"id": 111}}
        }
    }));
    wait_until("callback new_session clears session", || {
        state
            .db
            .get_telegram_session(111, &ws.to_string_lossy())
            .unwrap()
            .is_none()
    })
    .await;
    wait_until("callback answered", || {
        mock.callbacks
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.get("callback_query_id").and_then(Value::as_str) == Some("cb-new-session"))
    })
    .await;

    // 비허용 chat은 무시된다.
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1003,
        "message": {"chat": {"id": 222}, "text": "intruder prompt"}
    }));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!state
        .db
        .list_jobs(50)
        .unwrap()
        .iter()
        .any(|j| j.prompt == "intruder prompt"));

    // /new 이후에는 새 세션을 생성한다.
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1004,
        "message": {"chat": {"id": 111}, "text": "/new"}
    }));
    wait_until("new session confirmation", || {
        mock.sent.lock().unwrap().iter().any(|(_, b)| {
            b.get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .contains("새 OpenCode 세션")
        })
    })
    .await;
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1005,
        "message": {"chat": {"id": 111}, "text": "after reset"}
    }));
    wait_until("fresh session created after /new", || {
        fs::read_to_string(&trace).unwrap().contains("ses_fake_2")
    })
    .await;
    wait_until("after reset job succeeded", || {
        state
            .db
            .list_jobs(50)
            .unwrap()
            .iter()
            .any(|j| j.prompt == "after reset" && j.status == "succeeded")
    })
    .await;

    // 드래프트 중지 버튼(stopped_message_generation)은 채팅의 실행 중 job을 취소한다.
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1007,
        "message": {"chat": {"id": 111}, "text": "cancel me"}
    }));
    wait_until("cancel job running", || {
        state
            .db
            .list_jobs(50)
            .unwrap()
            .iter()
            .any(|j| j.prompt == "cancel me" && j.status == "running")
    })
    .await;
    let cancel_job_id = state
        .db
        .list_jobs(50)
        .unwrap()
        .into_iter()
        .find(|j| j.prompt == "cancel me")
        .unwrap()
        .id;
    let draft_id = harness_service::gateway::draft_id_for_job(&cancel_job_id);
    let rich_before = mock.rich.lock().unwrap().len();
    mock.queue.lock().unwrap().push(json!({
        "update_id": 1008,
        "stopped_message_generation": {"chat": {"id": 111}, "draft_id": draft_id}
    }));
    wait_until("stopped generation cancels job", || {
        state
            .db
            .list_jobs(50)
            .unwrap()
            .iter()
            .any(|j| j.prompt == "cancel me" && j.status == "cancelled")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1700)).await;
    assert_eq!(
        mock.rich.lock().unwrap().len(),
        rich_before,
        "cancelled job must not send a final rich message"
    );
}
