# Modulator-inspired harness improvements (1-7)

- baseline_revision: `89d90bf`
- Goal: implement all seven proposed improvements in harness-service with focused tests and docs.
- Scope:
  1. Declarative JSON rule pack schema/validation, layered precedence, digest/trust metadata, rule evaluate endpoint.
  2. Silent-trial/candidate lifecycle: observe rule opportunities without injection, track compliance/outcomes, keep/revise/drop recommendations.
  3. Optional isolated verification stage for jobs: fresh-context reviewer and bounded repair loop on a disposable workspace copy.
  4. Adapter capability manifest + hook contract + fail-closed activation validation.
  5. Failure mining -> redacted/generalized rule draft -> review queue.
  6. Experiment/trial registry with paired metrics, holdout tags, keep/revise/drop reporting.
  7. Large job/tool output offload to artifact file with bounded reference + compaction/retention.
- Constraints: local-only, no new external dependencies if practical, preserve existing APIs/tests, no security changes.

## Acceptance criteria
- Existing tests remain green and new focused tests cover each item.
- `POST /v1/rules/validate`, `/v1/rules/evaluate`, `/v1/rules/trust`, `/v1/rules/drafts` etc work; invalid packs fail closed.
- Candidate/silent trial records opportunities/deliveries and lifecycle recommendations.
- Job option `verification` runs reviewer stage and respects timeout/budget/errors.
- `/v1/adapters/capabilities` validates requested rules fail-closed against capability manifest.
- Failure mining produces reviewed, redacted draft from event/job logs.
- Trials CRUD+metrics produce deterministic report.
- Large outputs offloaded with file reference and retention cleanup; job logs remain bounded.
- Docs updated; full tests pass.
