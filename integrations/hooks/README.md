# Claude Code / Codex hooks

`harness_hook.py` is a stdlib-only adapter that wires Claude Code and Codex hooks to harness-service.
Install it at `~/.config/harness-service/hooks/harness_hook.py` and call it as:

```sh
python3 "$HOME/.config/harness-service/hooks/harness_hook.py" <claude|codex> <event>
```

Events: `session_start`, `user_prompt_submit`, `pre_tool_use`, `post_tool_use`, `session_end`.

- `session_start` / `user_prompt_submit`: sends `session-start` once per session, recalls
  `session_start` / `before_task` context with `session_id` (so recall delivery/usage is attributed),
  and evaluates adapter `start` rules.
- `pre_tool_use`: evaluates `/v1/hooks` event `tool_call`; `refuse` returns a PreToolUse deny decision.
- `post_tool_use`: sends a `tool-call` event with a conservative failure heuristic.
- `session_end`: sends `session-end` with duration, tools and success; removes per-session state.

Behavior:
- Active when `HARNESS_SERVICE_URL` is set or `~/.config/harness-service/enabled` exists.
  `HARNESS_HOOKS_DISABLED=1` disables all calls.
- Bearer token comes from `HARNESS_API_TOKEN` or `~/.config/harness-service/token`.
- Recall context injection is opt-in with `HARNESS_RECALL_INJECT=1` (default off). Event tracking and
  rule refusal still run when injection is off.
- All failures are swallowed (exit 0) so a stopped harness never blocks the agent.
- Per-session state lives under `~/.cache/harness-service/hooks/sessions/`.

Claude Code: register commands in `~/.claude/settings.json` (or a plugin `hooks/hooks.json`).
Codex: register commands in `~/.codex/hooks.json` and add matching `[hooks.state."<path>:<event>:<group>:<handler>"]`
trust entries in `~/.codex/config.toml`. Register adapter capabilities before trusting rulepacks:

```json
{"adapter_id":"claude","adapter_version":"1.0.0","capabilities":{"tell":true,"refuse_call":true}}
```

Tests: `python3 -m unittest integrations/hooks/test_harness_hook.py -v`.
