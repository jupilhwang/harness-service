#!/usr/bin/env python3
"""Thin harness-service hooks for Claude Code and Codex.

Events: session_start, user_prompt_submit, pre_tool_use, post_tool_use, session_end.
Failures are swallowed and exit 0 so a stopped harness never blocks the agent.
"""
import json
import os
import re
import subprocess
import sys
import time
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

MAX_INJECT_CHARS = 6000
DEFAULT_URL = "http://127.0.0.1:7788"


def env(name, default=""):
    return os.environ.get(name, default)


def config_dir():
    return Path(env("HARNESS_CONFIG_DIR", os.path.expanduser("~/.config/harness-service")))


def state_dir():
    return Path(env("HARNESS_HOOKS_STATE_DIR", os.path.expanduser("~/.cache/harness-service/hooks/sessions")))


def enabled():
    if env("HARNESS_HOOKS_DISABLED") == "1":
        return False
    if env("HARNESS_SERVICE_URL"):
        return True
    return (config_dir() / "enabled").exists()


def service_url():
    return env("HARNESS_SERVICE_URL", DEFAULT_URL).rstrip("/")


def token():
    value = env("HARNESS_API_TOKEN")
    if value:
        return value
    path = config_dir() / "token"
    try:
        return path.read_text().strip()
    except OSError:
        return ""


def request_json(path, payload=None, query=None, timeout=5):
    if not enabled():
        return None
    url = service_url() + path
    if query:
        url += "?" + urllib.parse.urlencode({k: v for k, v in query.items() if v})
    data = None
    headers = {"Accept": "application/json"}
    if payload is not None:
        data = json.dumps(payload, ensure_ascii=False).encode()
        headers["Content-Type"] = "application/json"
    tok = token()
    if tok:
        headers["Authorization"] = "Bearer " + tok
    try:
        req = urllib.request.Request(url, data=data, headers=headers, method="POST" if data is not None else "GET")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode())
    except Exception:
        return None


def session_key(session_id):
    safe = re.sub(r"[^A-Za-z0-9_.-]", "_", session_id)[:80]
    return safe + "-" + uuid.uuid5(uuid.NAMESPACE_URL, session_id).hex[:8]


def state_path(session_id):
    return state_dir() / (session_key(session_id) + ".json")


def load_state(session_id):
    try:
        return json.loads(state_path(session_id).read_text())
    except Exception:
        return {}


def save_state(session_id, state):
    try:
        path = state_path(session_id)
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(f".tmp.{os.getpid()}")
        tmp.write_text(json.dumps(state, ensure_ascii=False))
        os.replace(tmp, path)
    except Exception:
        pass


def clear_state(session_id):
    try:
        state_path(session_id).unlink()
    except OSError:
        pass


def detect_project(value):
    cwd = value.get("cwd") or value.get("workspace_root") or value.get("workspace_cwd") or os.getcwd()
    try:
        root = subprocess.check_output(
            ["git", "rev-parse", "--show-toplevel"], cwd=cwd, stderr=subprocess.DEVNULL, timeout=1
        ).decode().strip()
        if root:
            return os.path.basename(root)
    except Exception:
        pass
    return os.path.basename(str(cwd).rstrip("/")) or None


def clip(text, limit):
    text = "" if text is None else str(text)
    if len(text) <= limit:
        return text
    return text[: max(0, limit - 12)] + "\n...[cut]"


def format_recall(data, trigger, project, rules=None):
    if not isinstance(data, dict):
        return ""
    lines = []
    rules = rules or []
    if rules:
        lines.append("## Harness rules")
        for rule in rules:
            lines.append("- " + clip(rule, 800))
    result = data.get("result")
    blocks = []
    if isinstance(result, dict):
        for section_name, section in result.items():
            if isinstance(section, list):
                for item in section:
                    if isinstance(item, dict):
                        blocks.append((section_name, item))
    lines.append(f"## Recalled context ({trigger}, project={project or '-'})")
    for section_name, item in blocks[:12]:
        label = item.get("label") or item.get("title") or section_name
        content = item.get("content") or item.get("description") or ""
        if isinstance(content, str):
            try:
                parsed = json.loads(content)
                if isinstance(parsed, dict) and "task_signature" in parsed:
                    content = json.dumps(parsed, ensure_ascii=False)
            except Exception:
                pass
        lines.append(f"- [{section_name}] {label}: {clip(content, 900)}")
    docs = data.get("documents")
    if isinstance(docs, list) and docs:
        lines.append("## Documents")
        for doc in docs[:5]:
            if isinstance(doc, dict):
                lines.append("- " + clip(doc.get("title") or doc.get("path"), 200))
    text = "\n".join(lines).strip()
    if not text or text == f"## Recalled context ({trigger}, project={project or '-'})":
        return ""
    return clip(text, MAX_INJECT_CHARS)


def additional_context(event_name, text):
    if not text:
        return None
    return {
        "hookSpecificOutput": {
            "hookEventName": event_name,
            "additionalContext": text,
        }
    }


def event_payload(event_id, kind, session_id, project, **extra):
    payload = {
        "event_id": event_id,
        "type": kind,
        "session_id": session_id or None,
        "workspace": project,
    }
    payload.update({k: v for k, v in extra.items() if v is not None})
    return payload


def send_event(ev):
    result = request_json("/v1/events", {"events": [ev]}, timeout=3)
    return result is not None


def normalize_prompt(value):
    prompt = value.get("prompt") or value.get("user_prompt") or value.get("message") or value.get("content")
    if isinstance(prompt, dict):
        prompt = prompt.get("content") or prompt.get("text")
    if isinstance(prompt, list):
        parts = []
        for item in prompt:
            if isinstance(item, dict):
                parts.append(str(item.get("text") or item.get("content") or ""))
            else:
                parts.append(str(item))
        prompt = "\n".join(parts)
    return (prompt or "").strip()


def hook_eval(adapter, event, role, action, tool=None):
    payload = {
        "adapter_id": adapter,
        "event": event,
        "role": role,
        "action": action,
        "facts": {},
    }
    if tool:
        payload["tool"] = tool
    return request_json("/v1/hooks", payload, timeout=4)


def maybe_emit_context(event_name, data, trigger, project, rules=None):
    if env("HARNESS_RECALL_INJECT") != "1":
        return
    text = format_recall(data, trigger, project, rules)
    if text:
        print(json.dumps(additional_context(event_name, text), ensure_ascii=False))


def on_session_start(adapter, value):
    session_id = value.get("session_id") or ""
    project = detect_project(value)
    state = load_state(session_id) if session_id else {}
    if not state:
        state = {"adapter": adapter, "created_ms": int(time.time() * 1000), "tools": {}}
    state.update({"project": project, "cwd": value.get("cwd") or state.get("cwd")})
    if session_id:
        save_state(session_id, state)
    if env("HARNESS_RECALL_INJECT") != "1":
        return
    data = request_json(
        "/v1/recall",
        query={"trigger": "session_start", "project": project, "session_id": session_id},
        timeout=8,
    )
    maybe_emit_context("SessionStart", data, "session_start", project)


def ensure_session_started(adapter, session_id, project, cwd, prompt):
    state = load_state(session_id) if session_id else {}
    if not state:
        state = {"adapter": adapter, "created_ms": int(time.time() * 1000), "tools": {}, "project": project}
    state.setdefault("created_ms", int(time.time() * 1000))
    state.setdefault("tools", {})
    state["project"] = project
    state["cwd"] = cwd
    if not state.get("started") and prompt:
        signature = clip(prompt, 500)
        state["started"] = send_event(
            event_payload(
                f"hook_start_{uuid.uuid4().hex}",
                "session-start",
                session_id,
                project,
                task_signature=signature,
                prompt=prompt[:4000],
                content=prompt[:2000],
            )
        )
        state["task_signature"] = signature
    if session_id:
        save_state(session_id, state)
    return state


def on_user_prompt(adapter, value):
    session_id = value.get("session_id") or ""
    cwd = value.get("cwd") or os.getcwd()
    project = detect_project(value)
    prompt = normalize_prompt(value)
    ensure_session_started(adapter, session_id, project, cwd, prompt)
    eval_result = hook_eval(adapter, "start", "chat", clip(prompt, 500))
    rules = eval_result.get("rendered") if isinstance(eval_result, dict) and eval_result.get("decision") != "refuse" else []
    if isinstance(eval_result, dict) and eval_result.get("decision") == "refuse":
        reason = "\n".join(eval_result.get("rendered") or []) or "Blocked by harness rule pack"
        print(json.dumps({"decision": "block", "reason": reason}, ensure_ascii=False))
        return
    if env("HARNESS_RECALL_INJECT") != "1":
        return
    data = request_json(
        "/v1/recall",
        query={
            "trigger": "before_task",
            "project": project,
            "query": clip(prompt, 2000),
            "session_id": session_id,
        },
        timeout=8,
    )
    maybe_emit_context("UserPromptSubmit", data, "before_task", project, rules)


def on_pre_tool(adapter, value):
    tool = value.get("tool_name") or value.get("tool") or "unknown"
    tool_input = value.get("tool_input")
    if tool_input is None:
        tool_input = value.get("input") or {}
    try:
        action = json.dumps(tool_input, ensure_ascii=False, sort_keys=True)
    except Exception:
        action = str(tool_input)
    result = hook_eval(adapter, "tool_call", "build", clip(action, 500), tool=tool)
    if isinstance(result, dict) and result.get("decision") == "refuse":
        reason = "\n".join(result.get("rendered") or []) or "Blocked by harness rule pack"
        print(
            json.dumps(
                {
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "deny",
                        "permissionDecisionReason": reason,
                    }
                },
                ensure_ascii=False,
            )
        )


def extract_tool_result(response):
    if isinstance(response, dict):
        is_error = bool(response.get("is_error") or response.get("isError") or response.get("interrupted"))
        if response.get("error"):
            is_error = True
        for key in ("exit_code", "exitCode", "code"):
            if isinstance(response.get(key), int) and response[key] != 0:
                is_error = True
        text = response.get("stderr") or response.get("error") or response.get("output") or response.get("content") or ""
        if not isinstance(text, str):
            text = json.dumps(text, ensure_ascii=False)
    else:
        is_error = False
        text = "" if response is None else str(response)
    match = re.search(r"(?:Exit code|exit code)\s*[:=]?\s*([1-9][0-9]*)", text)
    if match:
        is_error = True
    return (not is_error), (clip(text, 1000) if is_error else None)


def on_post_tool(adapter, value):
    session_id = value.get("session_id") or ""
    project = detect_project(value)
    tool = value.get("tool_name") or value.get("tool") or "unknown"
    tool_input = value.get("tool_input")
    if tool_input is None:
        tool_input = value.get("input") or {}
    target = ""
    if isinstance(tool_input, dict):
        target = str(tool_input.get("command") or tool_input.get("file_path") or tool_input.get("path") or "")[:300]
    success, error = extract_tool_result(value.get("tool_response", value.get("tool_result")))
    state = load_state(session_id) if session_id else {}
    if state:
        state["tool_calls"] = int(state.get("tool_calls", 0)) + 1
        if not success:
            state["errors"] = int(state.get("errors", 0)) + 1
        tools = state.setdefault("tools", {})
        tools[tool] = int(tools.get(tool, 0)) + 1
        save_state(session_id, state)
    send_event(
        event_payload(
            f"hook_call_{uuid.uuid4().hex}",
            "tool-call",
            session_id,
            project,
            tool=tool,
            target=target or tool,
            success=success,
            error=error,
            task_signature=state.get("task_signature"),
        )
    )


def on_session_end(adapter, value):
    session_id = value.get("session_id") or ""
    state = load_state(session_id) if session_id else {}
    project = detect_project(value) or state.get("project")
    now_ms = int(time.time() * 1000)
    created = int(state.get("created_ms") or now_ms)
    errors = int(state.get("errors", 0))
    send_event(
        event_payload(
            f"hook_end_{uuid.uuid4().hex}",
            "session-end",
            session_id,
            project,
            success=errors == 0,
            cost_ms=max(0, now_ms - created),
            tools=sorted((state.get("tools") or {}).keys()),
            task_signature=state.get("task_signature"),
        )
    )
    if session_id:
        clear_state(session_id)


HANDLERS = {
    "session_start": on_session_start,
    "user_prompt_submit": on_user_prompt,
    "pre_tool_use": on_pre_tool,
    "post_tool_use": on_post_tool,
    "session_end": on_session_end,
}


def main(argv):
    if len(argv) < 3:
        return 0
    adapter, event = argv[1], argv[2]
    handler = HANDLERS.get(event)
    if handler is None or adapter not in ("claude", "codex"):
        return 0
    try:
        raw = sys.stdin.read()
        value = json.loads(raw) if raw.strip() else {}
        if not isinstance(value, dict):
            value = {}
        if enabled():
            handler(adapter, value)
    except Exception:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
