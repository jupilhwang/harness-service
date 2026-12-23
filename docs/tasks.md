# Tasks

## 2026-12-23 — 프로젝트 초기화 및 Phase 1~6 구현

- [x] `AGENTS.md`, `docs/plan.md`, `docs/tasks.md` 작성
- [x] Phase 0 결정: Rust + axum + SQLite, `127.0.0.1:7788`, 상태 SQLite, Bearer 토큰, Telegram polling
- [x] Phase 1: 이벤트 수신/정규화, openkb CLI adapter, 정책/승격 엔진, artifact writer, 리뷰 큐
  - 검증: `cargo test` (`tests/phase1.rs`, `tests/retry.rs`, `tests/openkb_e2e.rs`)
- [x] Phase 2: OpenCode adapter 클라이언트 + 로컬 버퍼/재시도 + 테스트 (`integrations/opencode/`)
  - 남은 운영 작업: `HARNESS_SERVICE_URL` 설정 후 전역 plugin 활성화 및 legacy 경로 비활성화 (`docs/runbook.md`)
- [x] Phase 3: CLI(`status`/`improve`/`review`/`doctor`), 스케줄러, Telegram bot(polling/승인/실행)
- [x] Phase 4: 실행 게이트웨이(`POST /v1/executions`), `llm`/`opencode`/`claude`/`compute-use` executor, idempotency/취소/승인/타임아웃
- [x] Phase 5: compute-use 컨테이너 격리, host_mounts/external_side_effects 승인 게이트, 네트워크 제한
- [x] Phase 6: `docs/runbook.md`, `deploy/com.jhwang.harness-service.plist.example`, 롤백/백업 절차

## 남은 운영 작업

- launchd에 서비스 등록 및 기존 `com.openkb.improve` 중지 (`docs/runbook.md`)
- OpenCode plugin에서 `HARNESS_SERVICE_URL` 활성화 후 병행 검증
- 실제 LLM API 키/모델과 compute-use 이미지 설정
