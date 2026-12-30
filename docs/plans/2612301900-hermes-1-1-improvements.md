# Hermes 1.1-inspired improvements (items 1–6)

- baseline_revision: `71ad4c63bda6bbf101c915548f4b983399c79903`
- openkb baseline: `32804606e5c1467367098cdfdf8770becc159f47`
- Goal: move collector/loader ownership into harness-service, keep openkb as storage/search/recall, and add the Hermes 1.1-inspired safety/durability improvements.
- Authorization: user explicitly approved "1-6 모두 진행". Implementation proceeds through PLAN→DO→CHECK→ACT. No merge/push to main without explicit request.

## Acceptance criteria

1. **Collector/loader ownership**: harness-service exposes collector ingestion and skill loading APIs/CLI with path confinement and caps; openkb's connector/skill loader surfaces are retired or clearly forwarded as storage-only, and docs/plan reflect the boundary.
2. **Approval policy**: per-executor/tool/action allow/ask/deny policy with strictest-match semantics (`deny > ask > allow`); deny blocks creation, ask waits, allow queues; policy exposed read-only via `/v1/policy`.
3. **Durable jobs/outages**: jobs persist attempts/next_attempt_at; configured retries use bounded backoff; interrupted durable jobs recover after restart; scheduler resumes due jobs.
4. **Background compression/recall caching**: recall responses cached with TTL and invalidated/expired safely; scheduler purges expired cache and compacts memory.
5. **Plugin SDK extension boundary**: typed plugin manifest/event runner with timeout/output caps, Host abstraction, and offline `TestHost` that applies events without external processes.
6. **Skill registry validation/revocation**: harness validates skill metadata, persists registry status/hash, rejects revoked skills on load/write, and scheduler revokes/quarantines revoked skill directories.

All new behavior has focused tests; existing harness (`cargo test`, TS adapter) and openkb test suites stay green.

## Steps

1. Add plan/tasks baseline; add harness modules `policy`, `collector`, `skills`, `plugin`, config fields, DB migrations/methods.
2. Wire gateway policy decisions, durable retry/resume state, scheduler resume/compression/skills sync, engine recall cache and skill-registry guards.
3. Wire API/MCP/CLI surfaces and update state/lib/config docs.
4. Update openkb boundary: retire collector/skill loader actions from workspace/CLI/MCP or make them storage-only, preserve storage/search/recall, update docs.
5. Add tests (policy strictest match, collector caps/path safety, durable retry transition, recall cache TTL, plugin TestHost events, skill validation/revocation), run fmt/tests/clippy, update plan/tasks and report.
