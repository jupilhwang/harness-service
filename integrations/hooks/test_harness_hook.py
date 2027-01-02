#!/usr/bin/env python3
import json
import os
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

SCRIPT = Path(__file__).with_name("harness_hook.py")


class MockHandler(BaseHTTPRequestHandler):
    requests = []

    def log_message(self, *args):
        pass

    def _reply(self, payload):
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urlparse(self.path)
        self.requests.append(
            {"method": "GET", "path": parsed.path, "query": parse_qs(parsed.query), "headers": dict(self.headers)}
        )
        if parsed.path == "/v1/recall":
            self._reply(
                {
                    "result": {
                        "error_patterns": [{"label": "Rule_test", "content": "Run tests after edits"}]
                    },
                    "documents": [{"title": "doc"}],
                }
            )
        else:
            self._reply({})

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length).decode() or "{}")
        self.requests.append(
            {"method": "POST", "path": self.path, "body": body, "headers": dict(self.headers)}
        )
        if self.path == "/v1/hooks":
            if body.get("event") == "tool_call":
                self._reply(
                    {
                        "status": "ok",
                        "decision": "refuse",
                        "matches": [],
                        "observed": [],
                        "rendered": ["No dangerous command"],
                    }
                )
            else:
                self._reply(
                    {
                        "status": "ok",
                        "decision": "allow",
                        "matches": [],
                        "observed": [],
                        "rendered": ["Use targeted tests"],
                    }
                )
        elif self.path == "/v1/events":
            self._reply({"status": "ok", "events": []})
        else:
            self._reply({})


class HarnessHookTest(unittest.TestCase):
    def setUp(self):
        MockHandler.requests = []
        self.server = HTTPServer(("127.0.0.1", 0), MockHandler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.repo = self.base / "repo-project"
        self.repo.mkdir()
        self.env = os.environ.copy()
        self.env.update(
            {
                "HARNESS_SERVICE_URL": f"http://127.0.0.1:{self.server.server_port}",
                "HARNESS_API_TOKEN": "test-token",
                "HARNESS_CONFIG_DIR": str(self.base / "config"),
                "HARNESS_HOOKS_STATE_DIR": str(self.base / "state"),
                "HARNESS_RECALL_INJECT": "1",
            }
        )
        self.env.pop("HARNESS_HOOKS_DISABLED", None)

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.tmp.cleanup()

    def run_hook(self, adapter, event, payload, env=None):
        proc = subprocess.run(
            ["python3", str(SCRIPT), adapter, event],
            input=json.dumps(payload),
            text=True,
            capture_output=True,
            env=env or self.env,
            timeout=15,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def test_full_session_flow_attributes_recall_and_guards_tools(self):
        self.run_hook(
            "claude",
            "session_start",
            {"session_id": "s1", "cwd": str(self.repo), "hook_event_name": "SessionStart"},
        )
        recall_get = MockHandler.requests[-1]
        self.assertEqual(recall_get["path"], "/v1/recall")
        self.assertEqual(recall_get["query"]["trigger"], ["session_start"])
        self.assertEqual(recall_get["query"]["project"], ["repo-project"])
        self.assertEqual(recall_get["query"]["session_id"], ["s1"])
        self.assertEqual(recall_get["headers"].get("Authorization"), "Bearer test-token")

        out1 = self.run_hook(
            "claude",
            "user_prompt_submit",
            {"session_id": "s1", "cwd": str(self.repo), "prompt": "fix the failing test"},
        )
        injected = json.loads(out1)
        context = injected["hookSpecificOutput"]["additionalContext"]
        self.assertEqual(injected["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit")
        self.assertIn("Use targeted tests", context)
        self.assertIn("Run tests after edits", context)
        events = [r for r in MockHandler.requests if r["path"] == "/v1/events"]
        self.assertEqual(len(events), 1)
        start_event = events[0]["body"]["events"][0]
        self.assertEqual(start_event["type"], "session-start")
        self.assertEqual(start_event["session_id"], "s1")
        self.assertEqual(start_event["task_signature"], "fix the failing test")

        self.run_hook(
            "claude",
            "user_prompt_submit",
            {"session_id": "s1", "cwd": str(self.repo), "prompt": "second prompt"},
        )
        events = [r for r in MockHandler.requests if r["path"] == "/v1/events"]
        self.assertEqual(len(events), 1, "session-start must only be sent once per session")

        deny_out = self.run_hook(
            "claude",
            "pre_tool_use",
            {
                "session_id": "s1",
                "cwd": str(self.repo),
                "tool_name": "Bash",
                "tool_input": {"command": "rm -rf /"},
            },
        )
        deny = json.loads(deny_out)["hookSpecificOutput"]
        self.assertEqual(deny["hookEventName"], "PreToolUse")
        self.assertEqual(deny["permissionDecision"], "deny")
        self.assertEqual(deny["permissionDecisionReason"], "No dangerous command")
        hook_req = [r for r in MockHandler.requests if r["path"] == "/v1/hooks"][-1]
        self.assertEqual(hook_req["body"]["adapter_id"], "claude")
        self.assertEqual(hook_req["body"]["event"], "tool_call")
        self.assertEqual(hook_req["body"]["tool"], "Bash")
        self.assertIn("rm -rf /", hook_req["body"]["action"])

        self.run_hook(
            "claude",
            "post_tool_use",
            {
                "session_id": "s1",
                "cwd": str(self.repo),
                "tool_name": "Bash",
                "tool_input": {"command": "false"},
                "tool_response": {"exit_code": 1, "stderr": "boom"},
            },
        )
        tool_event = [r for r in MockHandler.requests if r["path"] == "/v1/events"][-1]["body"]["events"][0]
        self.assertEqual(tool_event["type"], "tool-call")
        self.assertFalse(tool_event["success"])
        self.assertIn("boom", tool_event["error"])

        self.run_hook("claude", "session_end", {"session_id": "s1", "cwd": str(self.repo)})
        end_event = [r for r in MockHandler.requests if r["path"] == "/v1/events"][-1]["body"]["events"][0]
        self.assertEqual(end_event["type"], "session-end")
        self.assertFalse(end_event["success"])
        self.assertIn("Bash", end_event["tools"])
        self.assertGreaterEqual(end_event["cost_ms"], 0)
        self.assertEqual(list((self.base / "state").glob("*.json")), [])

    def test_no_recall_when_injection_disabled_but_events_still_sent(self):
        env = self.env.copy()
        env.pop("HARNESS_RECALL_INJECT", None)
        out = self.run_hook(
            "codex",
            "user_prompt_submit",
            {"session_id": "s2", "cwd": str(self.repo), "prompt": "hello"},
            env=env,
        )
        self.assertEqual(out, "")
        self.assertFalse(any(r["path"] == "/v1/recall" for r in MockHandler.requests))
        events = [r for r in MockHandler.requests if r["path"] == "/v1/events"]
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["body"]["events"][0]["type"], "session-start")

    def test_start_refusal_blocks_prompt(self):
        MockHandler.requests = []
        # Override start response with a refuse by using a tiny local override server behavior.
        original = MockHandler.do_POST

        def refuse_start(handler):
            if handler.path == "/v1/hooks":
                length = int(handler.headers.get("Content-Length", "0"))
                body = json.loads(handler.rfile.read(length).decode() or "{}")
                MockHandler.requests.append({"method": "POST", "path": handler.path, "body": body})
                handler._reply({"status": "ok", "decision": "refuse", "rendered": ["Blocked prompt"]})
                return
            original(handler)

        MockHandler.do_POST = refuse_start
        try:
            out = self.run_hook(
                "codex",
                "user_prompt_submit",
                {"session_id": "s3", "cwd": str(self.repo), "prompt": "dangerous"},
            )
        finally:
            MockHandler.do_POST = original
        blocked = json.loads(out)
        self.assertEqual(blocked["decision"], "block")
        self.assertEqual(blocked["reason"], "Blocked prompt")
        self.assertFalse(any(r["path"] == "/v1/recall" for r in MockHandler.requests))
        events = [r for r in MockHandler.requests if r["path"] == "/v1/events"]
        self.assertEqual(len(events), 1)

    def test_service_down_fails_open(self):
        env = self.env.copy()
        env["HARNESS_SERVICE_URL"] = "http://127.0.0.1:1"
        env["HARNESS_HOOKS_STATE_DIR"] = str(self.base / "state-down")
        out = self.run_hook(
            "claude",
            "pre_tool_use",
            {"session_id": "s4", "cwd": str(self.repo), "tool_name": "Bash", "tool_input": {}},
            env=env,
        )
        self.assertEqual(out, "")


if __name__ == "__main__":
    unittest.main()
