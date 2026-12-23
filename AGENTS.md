# harness-service Agent Guidelines

공통 규칙은 `~/.agents/AGENTS.md`를 따른다. 이 파일은 이 프로젝트에만 해당하는 경계와 규칙을 정의한다.

## 먼저 읽을 것

- `docs/plan.md`: 목표 아키텍처와 단계별 계획
- `docs/tasks.md`: 현재 작업 상태와 다음 단계

## 프로젝트 경계

- **Harness Service**가 상태, 정책 판단, 승격, 스케줄링, 검증 대기, 알림을 소유한다.
- **클라이언트** (OpenCode/Claude/Codex adapter, CLI, Telegram bot)는 서비스 API만 호출한다. 정책·승격 로직을 클라이언트에 복제하지 않는다.
- **openkb**는 저장소·검색·recall 엔진으로만 사용한다. 승격 규칙이나 스케줄을 openkb 안에 새로 넣지 않는다.
- `~/.agents/AGENTS.md`와 `~/.agents/skills/`는 artifact writer를 통해서만 수정한다. 관리 마커(`<!-- openkb:auto-rules:start -->` 등) 밖의 내용을 보존한다.
- 자격 증명, Telegram 토큰, API 토큰을 저장소나 문서에 남기지 않는다. 로컬 바인딩(`127.0.0.1`)을 기본으로 한다.

## 개발 규칙

- 비단순 작업은 `docs/plan.md`의 마일스톤과 `docs/tasks.md`에 맞춰 진행한다.
- 결정이 바뀌면 코드만 고치지 말고 `docs/plan.md` 또는 `docs/adr/`에 이유와 대안을 남긴다.
- 새 기능은 정상 경로, 중복/재시도(idempotency), 실패 복구, 권한 경계를 테스트한다.
- 스택과 실행 명령이 확정되면 이 파일의 "명령" 섹션에 실제 검증 명령을 추가한다. 확정 전까지는 검증하지 않은 명령을 적지 않는다.

## 명령

- 빌드: `cargo build --release`
- 테스트: `cargo test`
- 어댑터 테스트: `node --test integrations/opencode/harness-service-client.test.ts`
- 서비스 실행: `cargo run --release -- serve`
- CLI: `cargo run --release -- status` (또는 빌드된 `harness-service status`)

## 현재 상태

- Phase 1~6 구현과 회귀 테스트 완료(`cargo test`, adapter 테스트 통과). 운영 launchd/plugin 전환은 `docs/runbook.md` 절차로 남아 있다.
