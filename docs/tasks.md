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
- 실제 LLM API 키/모델: 로컬 omlx `http://127.0.0.1:8001/v1` + `Qwen4-35B-A3B-UD-Q4_K_M` 설정, `llm` executor end-to-end 성공 확인 (`~/.config/harness-service/env`, 키는 파일 참조)
- compute-use: Colima VM Docker runtime + `harness-compute:local` 이미지 설정, `compute-use` executor end-to-end 성공 확인 (`--network none` 격리). 실제 에이전트 이미지로 교체 필요

## 2026-12-23 — 후속 정리

- [x] recall project 스코프: 이벤트 `workspace` basename을 project로 태깅, `/v1/recall?project=`는 해당 project 블록만 반환 (`tests/api.rs`)
- [x] openkb 메모리 정리: 자동 캡처 `ErrorPattern_Auto_*` 2,167개 삭제, 기존 블록 프로젝트 재태깅
- [x] harness-service MCP `/mcp` 추가(openkb 도구 프록시 + harness 도구), OpenCode 설정을 openkb MCP → harness-service MCP로 전환
- [x] Claude/Codex도 harness-service MCP로 전환, Claude openkb hook의 직접 호출 제거
- [x] 이벤트 크기 제한(클라이언트 4k/서비스 2k) 및 33MB 적체 큐 정리, stale state DB 카운터/이벤트 초기화
- [x] 운영 대시보드 `/dashboard` + `/v1/overview` 추가 (service, openkb, Colima/docker, LLM, Telegram, thin clients, jobs/events)
- [x] LLM executor 로컬 omlx 연동 검증, compute-use Colima VM 전환 및 실행 검증
