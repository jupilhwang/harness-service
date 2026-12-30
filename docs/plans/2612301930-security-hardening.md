# Deferred security findings

- baseline_revision: `7cf772c`
- Goal: address deferred non-breaking security findings.
- Items:
  1. Refuse non-loopback harness bind without API token; default-deny workspace unless allowlisted.
  2. Remove ACP request_permission auto-allow; require explicit job opt-in.
  3. Harden openkb HTTP: remove wildcard CORS, optional bearer token + refuse non-loopback bind without token.
  4. Harden adapter event queue file/dir permissions.
  5. Verify obsolete PostgreSQL read-only finding (collector code removed).
- Acceptance: tests updated/passing in both repos, docs/runbook updated, deployed.
