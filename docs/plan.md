# Self-Improvement Harness Service 계획

## 목표

반복 실수와 반복 성공 작업을 자동으로 학습해 규칙과 스킬로 승격하는 **독립 Harness Service**를 만든다. 현재 openkb와 OpenCode plugin에 분산된 승격·스케줄·검증·알림 책임을 서비스 하나로 모으고, 클라이언트는 이벤트를 보내거나 결과를 조회하는 얇은 adapter로 축소한다.

### 핵심 원칙

- Harness Service가 상태와 판단을 소유한다.
- 클라이언트(OpenCode/Claude/Codex adapter, CLI, Telegram bot)는 HTTP API 클라이언트다.
- openkb는 저장소·검색·recall 엔진이다. 승격 정책을 새로 넣지 않는다.
- `~/.agents`의 규칙/스킬 파일은 artifact writer만 관리 마커 범위에서 수정한다.
- Telegram 등 원격 프롬프트 실행도 서비스가 라우팅·권한·세션·감사를 소유하고, 실제 실행은 교체 가능한 executor adapter(OpenCode/Claude/LLM/compute-use)에 위임한다. 클라이언트는 실행 로직을 직접 소유하지 않는다.

## 추천 아키텍처

```mermaid
flowchart TB
  subgraph Clients["클라이언트"]
    Plugin["OpenCode / Claude / Codex<br/>thin event adapter"]
    CLI["CLI<br/>harness status / improve / review"]
    TG["Telegram Bot<br/>알림 · 승인 · 조회 · 프롬프트 실행"]
  end

  Harness["Harness Service<br/>HTTP/JSON API + Core<br/>이벤트 정규화 · 정책 · 승격 · 검증 · 스케줄 · 알림"]

  Plugin -->|"POST /v1/events"| Harness
  CLI -->|"REST API"| Harness
  TG -->|"Bot ↔ REST API"| Harness
  Harness -->|"notifications"| TG
  Harness -->|"execution jobs"| Exec["Executor Adapters<br/>OpenCode · Claude Code · LLM API · Computer-use"]

  Harness -->|"memory set / recall / search"| OpenKB["openkb<br/>SQLite memory blocks<br/>HTTP 7777 / MCP"]
  Harness -->|"managed rules / skill drafts"| Artifacts["~/.agents<br/>AGENTS.md 관리 섹션<br/>skills/auto-*/SKILL.md"]
  Artifacts -->|"sync"| ClaudeSkills["~/.claude/skills symlinks"]
  Harness --> State["Harness state<br/>counters · jobs · reviews"]
```

### 컴포넌트 책임

| 컴포넌트 | 책임 |
|---|---|
| OpenCode / Claude / Codex plugin | 세션 이벤트(툴 에러, 사용자 correction, 첫 요청, 툴 사용/성공 여부)를 수집해 서비스로 전송. 서비스 응답으로 주입할 recall/가드만 반환. |
| CLI | 운영·디버그·수동 검토용 클라이언트. `status`, `improve`, `review`, `doctor` 조회/실행. |
| Telegram bot | 주간 리뷰 요약, 검증 만료 알림, 승인/거절/보류 버튼, 상태 조회. 프롬프트/작업 요청을 실행 API로 전달하고 진행·결과를 수신. 서비스 API만 호출. |
| Harness Service API | 인증(로컬 바인딩 기본), 이벤트 수신, recall 요청 중계, 관리 명령, 리뷰/상태 조회. |
| 정책 엔진 | 정규화된 fingerprint 빈도, task signature별 성공/실패 집계, 임계값 판단. |
| 승격 엔진 | 반복 실패 → durable error-pattern + 규칙, 반복 성공 task → 스킬 초안 + 검증 대기 블록. |
| 검증 큐 | `verify_by` 도래 항목, 스킬 초안 사용 여부, 규칙 오탐/노후화 검토 상태 관리. |
| 스케줄러 | 세션 종료 후 개선 실행, 주간 consolidate/리뷰/만료 검증 알림, skill sync. |
| Artifact writer | `~/.agents/AGENTS.md`의 관리 마커 섹션, `~/.agents/skills/auto-*/SKILL.md`, Claude symlink 동기화. 기존 파일 덮어쓰기 금지. |
| 실행 게이트웨이 | 프롬프트/작업 요청을 받아 executor 선택, 작업 큐·상태·취소·승인·타임아웃·동시성 제한을 관리. 작업별 workspace/권한/비용 정책 적용. |
| Executor adapter | OpenCode/Claude Code CLI(또는 serve), LLM API, computer-use 실행기를 균일한 job 인터페이스로 감싼다. 서비스가 지정한 workspace·환경·권한만 사용. |
| Notification bus | Telegram/CLI용 알림 생성, 중복 알림 방지, 승인 결과 반영, 실행 진행/완료 알림 전달. |
| openkb | memory block 저장/조회/recall/search, reasoning-trace와 error-pattern 보관. |

## 데이터 흐름

### 1. 반복 실수 → 규칙

1. Adapter가 tool 에러 또는 사용자 correction을 `POST /v1/events`로 전송한다.
2. 서비스가 툴/대상/에러를 정규화해 fingerprint를 계산하고 이벤트를 openkb에 `error-event` 블록으로 저장한다.
3. 정책 엔진이 같은 fingerprint가 `min_errors`(기본 2) 이상이면 승격 후보로 판단한다.
4. 승격 엔진이 `ErrorPattern_Auto_<fp>` durable 블록을 만들고 `AGENTS.md` 관리 섹션에 규칙을 upsert한다.
5. 다음 세션의 recall/가드 응답에 규칙이 포함된다.

### 2. 반복 성공 작업 → 스킬 초안

1. Adapter가 세션 첫 요청을 task signature로, 툴 호출/에러 여부를 세션 이벤트로 전송한다.
2. 세션 종료 시 서비스가 `reasoning-trace` 블록을 openkb에 기록한다. 성공은 해당 세션에 툴 에러가 없었는지로 판정한다.
3. 정규화된 task signature의 성공 trace가 `min_skills`(기본 3) 이상이면 스킬 후보다.
4. 승격 엔진이 `~/.agents/skills/auto-<slug>/SKILL.md` 초안을 만들고(기존 파일 덮어쓰지 않음) `SkillDraft_*` 검증 블록을 만든다.
5. 주간 리뷰/검증 큐가 사용 여부를 확인해 승격 유지, 수정, 폐기 중 하나로 안내한다.

### 4. Telegram/원격 프롬프트 → 실행 위임

1. Telegram bot이 허용된 chat/user의 프롬프트를 `POST /v1/executions`로 보낸다. `executor`(opencode|claude|llm|compute-use) 미지정 시 서비스 기본 라우팅을 사용한다.
2. 서비스가 작업을 SQLite에 저장하고 workspace·시간·동시성·비용 정책과 승인 필요 여부를 판정한다.
3. 승인 필요 작업은 Telegram 승인 버튼/CLI로 승인될 때까지 `waiting_approval` 상태로 둔다.
4. 승인되면 worker가 executor adapter로 실행하고 stdout/이벤트/결과 파일을 수집해 상태 전이(`queued → running → succeeded|failed|cancelled|timeout`)를 기록한다.
5. 서비스는 진행 요약과 최종 결과를 notification bus로 Telegram에 보내고, 필요한 trace는 openkb에 남긴다.
6. 실행 결과 재사용/학습 후보는 기존 승격 규칙(반복 실수/성공)을 그대로 따른다.

### 5. 검증과 폐기

- 모든 자동 생성 규칙/스킬은 생성 시 예측과 `verify_by`를 가진다.
- `verify_by`가 지난 항목은 Telegram/CLI 리뷰 큐에 올라간다.
- 사용되지 않거나 오탐인 스킬/규칙은 폐기 후보가 되며, 자동 삭제 대신 승인 또는 명시적 정책에 따라 처리한다.

## API 초안

| 메서드 | 경로 | 용도 |
|---|---|---|
| `POST` | `/v1/events` | tool-error, user-correction, session-start, session-end 등 이벤트 배치 수신 |
| `GET` | `/v1/recall?trigger=session_start\|before_task\|on_failure` | openkb recall 결과를 서비스 정책과 함께 반환 |
| `GET` | `/v1/status` | 최근 이벤트, 대기 중 규칙/스킬 후보, 검증 만료, 서비스 상태 |
| `POST` | `/v1/improve` | 개선 실행 (`apply=false`로 dry-run) |
| `GET` | `/v1/reviews` | 검증 대기/만료 항목 조회 |
| `POST` | `/v1/reviews/{id}/outcome` | 검증 결과 반영 |
| `POST` | `/v1/notifications/test` | Telegram 알림 경로 점검 |
| `POST` | `/v1/executions` | 프롬프트/작업 실행 요청 생성 (`idempotency_key` 지원, executor/workspace/승인 옵션) |
| `GET` | `/v1/executions` | 실행 작업 목록/상태 조회 |
| `GET` | `/v1/executions/{id}` | 작업 상태·진행·결과 조회 |
| `POST` | `/v1/executions/{id}/cancel` | 실행 취소 |
| `POST` | `/v1/executions/{id}/approve` | 대기 중 작업 승인/거절 |

- 이벤트 수신은 `event_id`로 idempotent하게 처리한다.
- API 인증은 로컬 바인딩을 기본으로 하고, Telegram webhook/외부 노출 시 토큰/서명 검증을 추가한다.

## 구현 단계

### Phase 0 — 문서와 저장소 기반 (현재)

- `AGENTS.md`, `docs/plan.md`, `docs/tasks.md` 작성
- 서비스 스택, 포트, 상태 저장 방식 결정
- 상태: 완료 (Rust + axum + SQLite, `127.0.0.1:7788`, 상태 SQLite)

### Phase 1 — Harness Service MVP

- 이벤트 수신/정규화, openkb adapter(memory set/recall), 정책 엔진, 승격 엔진 구현
- Artifact writer로 규칙 블록/AGENTS.md 관리 섹션/스킬 초안/SkillDraft 생성
- 단위 테스트: fingerprint 정규화, 임계값 경계, idempotency, 파일 마커 보존, 기존 SKILL.md 보호
- 완료 기준: 임시 openkb/임시 `~/.agents` 환경에서 반복 에러 2회와 성공 trace 3회로 end-to-end 승격이 재현된다.
- 상태: 완료 (`tests/phase1.rs`, `tests/retry.rs`, `tests/openkb_e2e.rs`)

### Phase 2 — OpenCode adapter 전환

- Plugin의 직접 `memory improve`/직접 캡처 호출을 서비스 이벤트 API로 교체
- 기능 플래그로 기존 embedded 경로와 병행 검증 후 제거
- 서비스 미가용 시 이벤트 손실을 막기 위한 로컬 버퍼/재시도 정책 정의
- 완료 기준: 기존 세션 recall/가드/스킬 생성 동작이 서비스 경유로 동일하게 유지된다.
- 상태: 어댑터 클라이언트·로컬 버퍼·재시도 구현/테스트 완료(`integrations/opencode/`). 전역 plugin 활성화는 `docs/runbook.md` 이관 절차에 따름.

### Phase 3 — CLI, 스케줄러, Telegram Bot

- CLI 클라이언트 구현 (`status`, `improve`, `review`)
- 기존 launchd 주간 스크립트를 서비스 스케줄러 호출로 대체하거나 서비스가 직접 점검
- Telegram 알림/승인 흐름 추가, chat allowlist 및 토큰 환경변수 처리
- 완료 기준: 검증 만료 항목이 Telegram으로 전달되고 CLI에서도 같은 상태를 조회한다.
- 상태: 완료 (CLI `status/improve/review/doctor`, 스케줄러, Telegram polling/승인/실행. `tests/cli.rs`)

### Phase 4 — 실행 게이트웨이 (Telegram/원격 프롬프트)

- `POST /v1/executions` 작업 큐·상태 저장·idempotency·취소·타임아웃·동시성 제한 구현 (Rust worker)
- 단일 `Executor` trait 아래 두 어댑터를 먼저 구현: `llm`(직접 LLM API 호출, 도구 없는 빠른 질의/요약)과 `opencode`(OpenCode CLI subprocess로 workspace 작업 위임). Claude Code 어댑터는 같은 trait로 후속 추가
- 기본 라우팅: 요청에 executor 명시 → 그대로 사용, 없으면 workspace/코딩 작업은 `opencode`, 단순 질의는 `llm`. OpenCode는 기존 `*:17777` 서버에 의존하지 않고 CLI subprocess 또는 `127.0.0.1` 전용 serve로 실행
- Telegram bot에서 프롬프트 수신 → 작업 생성 → 진행/결과 회신
- 작업 로그/결과는 workspace 경로 allowlist 안에서만 읽고 쓰며, 시크릿·토큰을 로그/알림에 남기지 않는다
- 완료 기준: Telegram에서 보낸 프롬프트가 서비스 job으로 기록되고 `llm`/`opencode` executor로 실행되어 결과와 상태가 Telegram/CLI에서 동일하게 조회된다.
- 상태: 완료 (`llm`, `opencode`, `claude`, `compute-use` executor, 큐/취소/승인/타임아웃/멱등성. `tests/api.rs`)

### Phase 5 — Compute-use 실행기

- computer-use 작업은 전용 VM 또는 컨테이너에서 실행한다. 격리 환경 안의 동작은 자동 허용하고, 호스트 마운트·자격 증명·외부 부작용 작업만 승인 게이트를 둔다
- 스냅샷/리셋, 자원 상한, 중단(kill switch), 감사 로그, 대상 앱/도메인 allowlist 정의
- 완료 기준: test job이 격리 VM/컨테이너에서 자동 실행·중단·감사 추적 가능하고, 호스트 자원 접근은 정책대로 차단 또는 승인 대기된다.
- 상태: 완료 (컨테이너 executor, host_mounts/external_side_effects 승인 게이트, 네트워크 제한. `tests/api.rs`)

### Phase 6 — 정리와 이관

- openkb의 `memory improve`와 plugin의 승격 책임을 호환성 유지 기간 후 deprecated 처리
- 운영 문서, 장애 복구(runbook), 백업/복원 절차 작성
- 완료 기준: 임베디드 경로 없이 서비스 경유로 전체 루프가 동작하고 회귀 테스트가 통과한다.
- 상태: runbook/배포 예시/이관 절차 작성 완료. 레거시 launchd/plugin 비활성화는 운영 시 `docs/runbook.md` 절차로 수행.

## 기술 결정

### 확정

- **언어/런타임**: Rust + `axum` + SQLite.
- **서비스 상태 저장**: 서비스 전용 SQLite (`~/.local/state/harness-service/` 등)에 이벤트 수신 기록, 집계, 작업, 리뷰를 저장하고, memory block/trace/recall은 openkb에 둔다.
- **openkb 연동**: 초기에는 기존 CLI 어댑터로 시작하고, 필요하면 openkb HTTP API/MCP로 전환한다.
- **MCP 경계**: 클라이언트(OpenCode 등)는 harness-service `/mcp`만 등록한다. 서비스가 openkb MCP 도구를 프록시하고 recall은 서비스 정책·project 스코프를 적용한다.
- **마이그레이션**: 기존 `openkb memory improve`의 규칙/스킬 파일 형식과 마커를 그대로 호환한다.
- **실행 위임**: Rust worker가 제한된 동시성으로 executor를 실행하고 job 상태·로그·결과를 SQLite에 기록한 뒤 Telegram/CLI에 알린다. 장시간 작업은 별도 worker 프로세스로 분리한다.
- **Executor 전략**: `llm`(직접 LLM API)과 `opencode`(CLI subprocess)를 단일 `Executor` trait로 함께 제공한다. 어느 하나만 택하지 않고, workspace/코딩 작업은 `opencode`가 도구·스킬·파일 편집을 담당하고 단순 질의/요약은 `llm`이 빠르고 저렴하게 처리한다. Claude Code는 같은 trait로 후속 추가. 기존 OpenCode 서버(`*:17777`)에는 의존하지 않는다.
- **compute-use 격리/승인**: 전용 VM 또는 컨테이너에서만 실행한다. 격리 내부 동작은 자동 허용하고, 호스트 마운트·자격 증명·외부 부작용(결제/전송/계정 변경)만 승인 게이트를 둔다.
- **권한**: Telegram chat/user allowlist, 작업별 workspace allowlist, 작업당 타임아웃/동시성/자원 상한을 서비스가 강제한다.
- **포트/인증**: `127.0.0.1:7788` 로컬 바인딩. `HARNESS_API_TOKEN` 설정 시 `/v1/*`에 Bearer 토큰(또는 `x-api-token`) 필요. Telegram은 아웃바운드 polling만 사용(웹훅/외부 노출 없음).

## 비목표

- openkb 자체를 정책/스케줄러 서비스로 확장하지 않는다.
- 클라이언트가 규칙 생성/스킬 작성 로직을 직접 소유하지 않는다.
- 자동 생성 스킬을 검증 없이 삭제하거나 덮어쓰지 않는다.
- 클라우드 다중 사용자 서비스, 원격 공개 API는 초기 범위에 포함하지 않는다.
- Telegram/실행 게이트웨이는 허용된 사용자·workspace 안에서 동작하는 개인 자동화 범위로 한정하고, 임의 코드를 무승인 실행하지 않는다.

## 검증 원칙

- 모든 승격 경로는 dry-run과 apply를 모두 테스트한다.
- 같은 이벤트 재전송, 같은 규칙/스킬 재생성 시 중복 블록·파일 변경이 없어야 한다.
- `~/.agents`의 기존 내용과 관리 마커 밖 내용이 보존되는지 검증한다.
- openkb 장애 시 서비스 상태가 손상되지 않고 재시도 가능해야 한다.
