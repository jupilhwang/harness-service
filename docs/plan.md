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

### Phase 7 — Semantic Spine 강화 (P0/P1/P2)

- **P0-1 그래프 쓰기/읽기**: `NewBlock.related_to`를 openkb CLI/MCP까지 연결하고, error-event→ErrorPattern(`evidenced_by`), reasoning-trace→SkillDraft(`derived_from`) 엣지를 기록한다. `openkb memory traverse`와 `harness_traverse` MCP 도구로 다중 홉 조회를 노출한다.
- **P0-2 ContextPacket**: `engine::recall`이 openkb recall 결과에 1-hop 링크 확장(`links`), harness 실시간 상태(`context`: 실패 fingerprint, 활성 job, 최근 이벤트), 엔티티 요약(`entities`)과 `packet{truth, matters_now, next}`를 합쳐 반환한다.
- **P0-3 자동 검증**: 승격 시 baseline 카운터를 기록하고, `verify_by` 도래 시 카운터 변화로 confirmed/refuted를 판정해 리뷰/outcome을 자동 갱신한다. refuted 규칙은 openkb에서 archive한다.
- **P1-4 최소 온톨로지**: `src/ontology.rs`에 엔티티 종류와 관계 타입(`evidenced_by`, `derived_from`, `applies_to`, `prevents`, `supersedes`) 레지스트리/검증을 두고 엣지 생성에 적용한다.
- **P1-5 스킬 평면 통합**: `SKILL.md`에 Preconditions/Fallback/Escalation 구조를 추가하고, harness-service가 `HARNESS_SKILLS_DIR`/`~/.agents/skills`의 스킬 로더·검증·철회를 소유한다. openkb는 저장·검색·recall과 문서/메모리 그래프만 담당한다.
- **P1-6 실행 피드백**: job 시작 시 `before_task` recall을 job log에 기록하고, 종료 시 reasoning-trace/실패 error-event와 카운터를 자동 기록한다.
- **P2-7 상태/모순/대시보드**: 엔티티 수와 링크를 recall packet에 포함하고, 반복 실패가 durable 규칙과 충돌하면 contradiction review를 생성하며, `/v1/overview`에 레이어별 semantic_spine 지표를 추가한다.
- **P0-4 recall 상한 정책**: 하네스 recall 경계에서 블록 수·섹션별 블록 수·블록 본문·전체 payload 상한을 적용한다. 기본값은 `HARNESS_RECALL_MAX_CHARS=32000`, `HARNESS_RECALL_MAX_BLOCK_CHARS=2000`, `HARNESS_RECALL_MAX_BLOCKS=24`, `HARNESS_RECALL_MAX_SECTION_BLOCKS=8`이며, 절단 블록에는 `truncated`/`original_chars`를, 응답에는 `truncation` 및 `packet.truth.recall_*` 메타데이터를 기록한다. openkb 쓰기 전에도 `MAX_MEMORY_CONTENT_CHARS=8000`으로 본문을 제한한다.
- **리뷰/최적화 수정(2026-12-26)**: 검증된 rule은 반복 improve에서 재작성·outcome 초기화·review 중복 생성을 하지 않고 baseline은 최초 생성 시에만 유지하며, 실패가 늘면 `contradiction` review만 dedupe 생성한다. `contradiction` review 해결은 promotion/openkb outcome을 바꾸지 않고 baseline만 갱신한다. `auto_verify_due`는 promotion.kind와 review.kind가 일치하는 항목만 처리하고 counter가 없으면 refute하지 않고 skip하며, legacy skill slug key는 task signature로 해소·이관한다. `record_execution`은 `execution_feedback` job dedupe 테이블로 1회만 집계하고 openkb outage와 무관하게 로컬 trace/error counter를 즉시 갱신한다(성공 시에만 openkb/evidence 기록). recall cap은 openkb Value move 기반으로 복제 없이 적용하고, recall traverse 최대 10개를 병렬 실행하며 중복 `harness_context` 키를 제거했다.
- 검증: `cargo test`, `cargo build --release`, `node --test integrations/opencode/harness-service-client.test.ts`.
- 상태(2026-12-26): P0/P1/P2 구현 및 전체 회귀/격리 openkb e2e 검증 완료. local launchd에 배포하고 실서비스 엔드포인트(`/v1/overview`, `/v1/recall`, `/mcp` `harness_traverse`)를 확인했으며, live 점검에서 발견한 recall 컨텍스트 폭주(상위 5개로 제한)와 overview due_reviews 불일치를 수정했다. 기존 8.4MB `UserPref_softdeadline` block은 백업 후 손상된 꼬리(역슬래시 반복)를 제거하고 원문 35자만 보존해 정리했으며, recall 상한 정책(P0-4)까지 적용해 live `/v1/recall` 응답을 27,450 bytes(블록 24개 서빙, 88개 생략, `truncation` 메타데이터 포함)로 축소했다.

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

## Telegram OpenCode ACP 실시간 세션 연동 (2026-12-29)

목표: `@OpenCodeJhwangBot`으로 들어온 프롬프트를 OpenCode Go `deepseek-v4.1-flash`(canonical `deepseek/deepseek-v4.1-flash-1214`)로 실행하고, 채팅별 OpenCode 세션을 이어가며, 응답을 Telegram 메시지 실시간 편집으로 스트리밍한다.

- 자격 증명/허용 범위: `.env`의 `telegram_bot`(봇 핸들)과 `api_token`(BotFather 토큰)을 사용한다. `Config::from_env`는 `HARNESS_TELEGRAM_TOKEN` 미설정 시 `telegram_bot`이 있는 `.env`의 `api_token`을 Telegram 토큰으로 읽으며, `HARNESS_DOTENV` 경로로 `.env` 위치를 지정할 수 있다. allowlist·chat_id·workspace_roots는 launchd env 파일에 설정한다(토큰은 env 파일에 중복 기재하지 않음).
- 라우팅: Telegram plain text와 `/exec`(`llm`·`claude`·`compute-use` 명시 제외)는 기본 workspace(`workspace_roots[0]` 또는 `/exec` 지정 workspace)에서 `opencode` ACP 모드(`options.acp=true`, `stream=true`, `model` 기본 `opencode-go/deepseek-v4.1-flash`, `HARNESS_TELEGRAM_MODEL`로 재정의)로 실행한다. `/new`는 해당 chat의 저장된 OpenCode 세션을 초기화한다. Telegram `update_id`를 `idempotency_key`로 사용해 폴링 재수신 중복 실행을 막는다.
- 세션/스트리밍: `options.acp=true`인 OpenCode job은 `opencode acp` stdio JSON-RPC(`initialize` → `session/resume` 또는 `session/new` → `session/set_config_option(model)` → `session/prompt`)를 사용한다. `agent_message_chunk`를 누적해 unbounded progress channel로 보내고, gateway streamer task가 1.2초 간격으로 `editMessageText`(필요 시 신규 `sendMessage`)로 라이브 갱신한다. 권한 요청(`session/request_permission`)은 allow 계열 옵션을 선택해 자동 응답하고, 세션 cwd/workspace allowlist와 chat allowlist를 강제한다. 완료된 `sessionId`는 `telegram_sessions` 테이블에 `(chat_id, workspace)` 단위로 저장해 다음 프롬프트의 `session/resume`에 사용한다.
- 안전/중복 방지: 같은 Telegram chat의 job은 per-chat mutex로 직렬 실행한다. 스트리밍 최종 텍스트가 Telegram에 이미 반영된 성공 job은 종료 알림 중복 전송만 생략하며 알림 row는 기록한다. 비ACP `/v1/executions` OpenCode 호출은 기존 `opencode run <prompt>` 동작을 유지한다.
- Rich Message: Telegram ACP 응답은 진행 중 `sendRichMessageDraft`(폴백 `sendMessageDraft`→plain edit)로 스트리밍하고 완료 시 `sendRichMessage` Markdown(최대 32k 분할)으로 확정하며, 일반 응답 하단 인라인 버튼은 붙이지 않는다. 드래프트 중지 이벤트 `stopped_message_generation`은 실행 중 job 취소로 처리하고 `callback_query`는 호환용으로 처리하며, 봇 명령 메뉴는 `setMyCommands`로 등록한다.
- 검증: `.env` 파서/세션 매핑 단위 테스트, fake ACP stdio 스크립트와 mock Telegram HTTP API를 이용한 실시간 스트리밍·세션 이어가기·allowlist·중복 방지·Rich Message/버튼/중지 회귀 테스트, 전체 `cargo test`/`cargo build --release`/adapter 테스트 후 launchd 재시작 및 실제 `@OpenCodeJhwangBot` 왕복 확인.

## Vault lint / graph quality / note write-back (2026-12-30)

X 글(Karpathy-style knowledge stack)의 교훈을 harness-service에 반영: 로컬 그래프를 ground truth로 두고, 에이전트가 유용한 결과를 노트로 되돌리며, 모델이 만든 dead link/불일치 tag를 주기적으로 lint/triage한다.

- 주간 vault lint job (`POST /v1/vault/lint`, scheduler interval): 문서 그래프 `pending_reference`/dangling link, orphan docs, duplicate titles, expired `verify_by`, tag/relation schema violation, pending note drafts를 점검하고 kv 저장 + Telegram 요약.
- UpNote/collector freshness: harness-service의 collector(`/v1/collector/refresh`, `HARNESS_COLLECTOR_ROOT`)가 UpNote를 포함한 소스 수집·갱신을 소유하고 scheduler 주기 작업으로 마지막 sync/error를 `/v1/vault/lint` 및 `/v1/overview.vault`에 노출한다.
- 승인 기반 note write-back: `note_drafts`에 초안 저장(rule/skill 승격 시 자동 초안 포함), approve 시 `HARNESS_NOTE_WRITEBACK_DIR`에 frontmatter Markdown 기록, reject 시 폐기. UpNote는 harness-service collector가 읽는 소스이고 canonical 로컬 Markdown mirror는 openkb VFS에 둔다(openkb는 수집/스킬 로더 기능을 노출하지 않는다).
- Graph-aware recall: recall packet에 관련 문서 노드의 1-hop links/backlinks와 pending reference를 포함한다.
- 장문맥 batch: `POST /v1/vault/analyze`로 lint report 기반 `llm` job을 생성해 vault 전체 개선안을 주기적으로 검토한다.
- Ontology validation: `HARNESS_VAULT_TAG_SCHEMA`/`HARNESS_VAULT_RELATION_SCHEMA`로 문서·메모리 태그/관계를 lint하고 note draft 생성 시 검증한다.
- Dashboard: `/v1/overview.vault` 및 `/dashboard`에 lint/sync/draft 지표 추가.

## 2026-12-30 — Collector/Loader 경계 정리 (Hermes 1.1)

- 소스 수집·커넥터·플러그인(`src/collector.rs`, `src/connectors/`, `src/resources/`, `src/vfs/`)과 스킬 로더·검증·철회(`src/skills.rs`, `src/registry.rs`)를 harness-service로 이동했다. openkb의 ingest/refresh/skills/skill/skill_search 및 `openkb add`/`openkb_add`는 harness-service로 이동 안내 오류를 반환한다.
- openkb는 문서/메모리 저장, 검색, recall, 임베딩, 그래프에 집중한다.
- 추가 Hermes Agent 1.1 대응: per-tool approval policy(`/v1/policy`), durable job 재시도/복구, recall TTL 캐시/로그 정리(`/v1/maintenance/compact`), plugin manifest + TestHost, 스킬 레지스트리 검증/격리/철회(`/v1/skills`).

## Modulator-inspired improvements (2026-12-30)

Added after comparing PathGuided/modulator's rule, harness, and research surfaces:

- **Rule packs** (`src/rulepack.rs`): JSON-only `harness-rule-pack/v1` packs with strict schema (unknown fields fail closed), `global < stack < project` precedence, digest (`sha256:`) trust, disabled rules, built-in detectors, allowed event/action matrix, and `tell/change/refuse/review` evaluation.
- **Rule lifecycle** (`src/lifecycle.rs`): rules start as `candidate` and are observed silently (no actions delivered) until `pilot`/`active`; `revoked` stops execution. Tracks opportunities/deliveries/suppressions/outcomes and recommends `observe|keep|revise|drop`.
- **Isolated verification** (`src/verification.rs`): opt-in job option `verification: true|{max_rounds,timeout_secs,executor}` runs a fresh-context reviewer on a disposable copy (skips `.git`, `target`, `node_modules`, symlinks), parses `VERDICT: PASS|FAIL`, and performs bounded repair rounds on the real workspace.
- **Adapter capability contract** (`src/adapter.rs`): manifests declare 7 capabilities (`tell/change_input/change_output/refuse_call/refuse_finish/isolated_review/cancel_observation`); activation and hook evaluation fail closed when a required capability is missing.
- **Failure mining** (`src/mining.rs`): clusters `error_fingerprint` counters, redacts secrets/URLs/absolute paths, normalizes volatile numbers, and creates pending note drafts for human approval.
- **Trial registry** (`src/trials.rs`): experiments with variants, holdout flag, budget, run metrics (success/score/tokens/cost/latency), paired comparison report, and `keep|revise|drop|not_enough_runs` recommendation.
- **Output offload** (`src/offload.rs`): large job outputs are written atomically to `HARNESS_OFFLOAD_DIR` and replaced with a bounded head/tail summary + file reference; maintenance/scheduler prune old output files.
- API routes: `/v1/rules*`, `/v1/adapters/*`, `/v1/hooks`, `/v1/mining/run`, `/v1/trials*`; existing `/v1/maintenance/compact` also reports `outputs_pruned`.
- Tests: unit tests in new modules + end-to-end API test covering rule trust/evaluate/activation/hook, verification, output offload, mining draft, and trial report.

## Security hardening (2026-12-30)

- Non-loopback `HARNESS_BIND` requires a non-empty `HARNESS_API_TOKEN`; otherwise `serve` refuses to start.
- Workspace execution is default-deny: `HARNESS_WORKSPACE_ROOTS` must be configured (env default is `$HOME`), and unset/empty roots reject workspace jobs.
- ACP `session/request_permission` defaults to allow for now; explicit rejection is available with job option `acp_permission: "reject"` or `"deny"`.
- OpenKB HTTP removes wildcard CORS and supports `OPENKB_HTTP_TOKEN` bearer/x-api-token auth while remaining loopback-only.
- OpenCode adapter event queue directory/lock/file use restrictive permissions (`0700`/`0600`) and atomic writes.
- PostgreSQL read-only keyword check finding is obsolete: openkb runtime DB ingestion module was removed in `4883a7e`.

## Collector -> Scheduler -> openkb sync (2026-12-31)

- Harness collector resources (VFS) are refreshed by the scheduler (`maybe_refresh_upnote` interval) via `Collector::refresh_due` instead of the retired openkb `workspace --action refresh` CLI.
- After refresh, and immediately after `/v1/collector/ingest`, `/v1/collector/refresh`, and approved note write-back, harness calls `POST /vfs/sync` on the openkb HTTP daemon.
- openkb `/vfs/sync` updates document DB/FTS5/vector/graph stores and reloads in-memory documents + BM25 index, so newly collected docs become searchable without daemon restart.
- Event/session memory already flows through `engine` -> `OpenKb` (`memory_set`/promotions/recording) and scheduler `run_improve`; VFS collection only feeds document indexing.

## Self-improvement quality gate (2027-01-02)

- OpenCode plugin error capture now unwraps tool content blocks, requires explicit failure lines, skips read-only tools, and ignores source/skill dumps.
- Harness `render_rule_components` sanitizes raw tool output (extracts text, picks a concise failure line, redacts absolute paths), rejects content/code/skill dumps, and always rebuilds the `AGENTS.md` auto-rules section on apply (including an empty placeholder when no high-confidence rules remain).
- Scheduler now runs periodically within at most 60s after startup instead of waiting the full hour, and records `scheduler:last_run`.

## Retrieval & self-improvement loop completeness audit (2027-01-02, implemented 2027-01-03)

감사 대상: openkb 검색엔진, harness 컨텍스트 조립/정책/검증/실행 피드백 루프. 코드 정적 감사 + live 상태(`/health`, `openkb doctor`: 12,981 docs, embedding/rerank/query expansion reachable, memory 689 active / 788 total, 만료 검증 4건).

### 결론

- openkb는 하이브리드 검색(FTS5+BM25+벡터+RRF+rerank+query expansion), memory dedup/consolidation/graph가 이미 동작하는 견고한 코어이나, 신선도·rerank 탈락·semantic 폴백에서 실사용 누락 위험이 있다.
- harness는 recall packet/상한/캐시/그래프 확장, rule pack/수명주기/격리 검증/mining/trials를 갖췄지만, **실행 경로에 강제로 연결되지 않은 조각이 많다**: recall이 질의를 모르고 executor에 주입되지 않으며, rule/hook/per-tool 정책이 실제 툴 호출을 통제하지 않고, 자동 검증은 사용 여부 없이 "실패 증가 없음"만으로 confirm한다.

### P0 — 누락·오작동 직결 (먼저 수정)

1. openkb rerank가 top-20 밖/부분 응답 결과를 삭제하는 문제(`hybrid.rs` apply_rerank drain/filter) — 후보 전체 유지 또는 재랭크 구간 splice, >20/부분 응답 회귀 테스트.
2. 인덱스 신선도 — search-root `FileWatcher` 미연결, VFS는 mtime(초)만 비교 — watcher 연결 또는 주기적 mtime+size/hash 증분 reindex, 같은 초 수정 테스트.
3. `before_task` recall을 gateway executor 프롬프트에 실제 주입(현재 job 로그만) + 주입 여부/사용 관측 기록.
4. per-tool 정책을 실행 경계에 연결 — ACP `session/request_permission`이 `policy` allow/ask/deny를 따르게 하고 기본 auto-allow 제거(ask는 승인 대기/Telegram 경유), 툴 호출 단위 테스트.
5. refuted rule/skill이 파일에 계속 반영되는 문제 — AGENTS.md auto-rules는 active/confirmed만 렌더, refuted skill은 로드 차단/제거. marker 문자열 이스케이프도 함께.

### P1 — 검색·컨텍스트·검증 품질

6. query-aware recall: `/v1/recall`(및 MCP/plugin)에 `query` 추가, openkb 하이브리드 검색으로 블록 관련도 랭킹. recall 캐시는 openkb 부분만(또는 이벤트 무효화), live `context`/`packet`은 항상 재계산.
7. 프로젝트 스코프 안정화 — basename/substring 대신 명시적 project id(저장 태그/메타데이터), project 지정 시 전역 블록 유지 정책 명시. graph traverse에도 archived/project 필터.
8. openkb semantic 부분 벡터 허용(전 블록 벡터 없어도 lexical+가용 벡터로), 임베딩 차원 불일치 health 경고, FTS5 쿼리 이스케이프, 장문 문서 chunk 임베딩(4000-byte 절단 해소).
9. recall 예산에 links/context/packet 포함, 링크 확장은 사전순이 아닌 관련도/업데이트 기준.
10. 격리 검증 신뢰성 — reviewer 기본 executor 분리(또는 명시 요구), 엄격한 verdict 파싱(단독 VERDICT 라인), timeout 일관성, 검증 실패가 error rule로 승격되지 않게 분리.
11. 자동 검증 기준 강화 — 사용/배달 관측 기반 confirm, 미관측 rule은 confirm 대신 expire/drop, contradiction 재생성 루프 수정.

### P2 — 루프 자동화·운영

12. mining·trials를 scheduler와 job 경로에 연결(변형 할당·자동 지표 기록), 규칙 수명주기/훅을 실제 세션 훅에서 호출.
13. scheduler가 `auto_improve=false`를 존중하고 `scheduler_interval_secs=0`이 유지보수(만료·purge·resume)까지 끄지 않게 분리.
14. skill revocation을 로드 시점에 강제, `/v1/skills` 기본 필터, skill frontmatter만이 아니라 Preconditions/Fallback/Escalation 검증.
15. rule pack trust 서명/소유자 검증, recall project 정규화, workspace 기본 allowlist `$HOME` 축소 검토, `/health`·`/dashboard` 인증 검토.

### 검증 기준

- 각 항목에 회귀 테스트(특히 위 P0: rerank>20, same-second VFS, before_task 주입, ACP deny/ask, refuted rule 미배포).
- `cargo test`(harness + openkb), `cargo build --release`, adapter 테스트 통과, live `/v1/recall`·`/mcp`·openkb `doctor` 재확인.

### 구현 결과 (2027-01-03)

브랜치: harness-service `feat/retrieval-loop-completeness`, openkb `feat/retrieval-completeness` (둘 다 커밋/푸시 없음).
검증: harness `cargo test` 전 스위트 통과(lib 114 + integration), openkb `cargo test` 692 passed/1 ignored, adapter `node --test` 7 passed, `cargo build --release` 통과.

- P0-1~5, P1-6~11, P2-12~15 모두 구현. 주요 동작:
  - openkb: rerank 후보 보존, FileWatcher 증분 동기화 + VFS content hash, `recall_with_query`/CLI `--query`, graph archived/project 필터(`--project`), 부분 벡터/차원 진단/FTS5 escaping/장문 chunk 임베딩.
  - harness: recall `query` + openkb 부분만 TTL 캐시(라이브 state는 매번 재계산), gateway `before_task` recall·rules 템플릿 주입과 전달/사용 관측, ACP permission 경계 per-tool 정책, refuted/expired rule·skill 미배포/제거 및 marker escape, 사용 관측 기반 auto-verify와 contradiction 루프 수정, 독립 reviewer·엄격 verdict·rollback·timeout 통일·검증실패 error rule 제외, scheduler `auto_improve` 존중/`interval=0` 유지보수 유지/mining·trial 기록, skills 필터/검증, rulepack digest 재검증, workspace 기본 allowlist 축소, `/dashboard` 인증·상수시간 토큰 비교.
- 편차/남은 한계:
  - ACP 실행 중 `ask`는 대화형 승인 UI가 없어 job이 사전 승인(`approved=true`)되지 않았으면 해당 tool 요청을 취소한다(명시적 `acp_permission=allow` 또는 allow 정책이 있으면 허용).
  - openkb watcher는 변경 감지 시 search-root 전체 incremental sync를 수행하므로 대형 트리에서 잦은 쓰기 시 비용이 있다.
  - harness graph link traverse는 명시적 project 또는 각 recalled 블록의 project로 스코프를 전달하고(전역 블록 포함), link에 relation을 포함하며 중복/자기 링크를 제거한다. `harness_traverse` MCP는 `project` 인자와 depth 1..8을 지원한다. openkb CLI의 `memory traverse --json`도 relation을 반환한다.
  - vault 문서 매칭은 여전히 project 부분문자열(`LIKE`) 기반이며, 실제 세션 훅 플러그인(`session-recall`)은 `/v1/hooks`를 직접 호출하지 않는다.
  - openkb/harness 실행 중 daemon은 재빌드/재시작 전까지 구 바이너리를 사용한다.

### 연결성 감사 (2027-01-03)

전체 P0/P1/P2 변경을 호출 경로 단위로 추적한 결과, 아래 두 단절을 추가로 수정했다.

- `/v1/recall`·MCP·OpenCode `session-recall` 경로가 recall 전달/사용을 기록하지 않아 해당 경로로 배달된 rule/skill이 auto-verify에서 `expired`가 되던 문제: recall 요청에 `session_id`를 추가하고, `session:{id}` 단위로 배달 라벨을 병합·중복 제거해 기록하며 `session-end`에서 성공/실패 사용량을 반영한다. 플러그인은 `sessionID`와 task query를 전달하고 `session_start`→`before_task` 순차 호출로 병합 경합을 피한다.
- scheduler가 `sync-claude-skills`로 심링크를 갱신하기 전에 `quarantine_invalid`를 실행하도록 순서를 바꿔, 철회/무효 스킬이 다음 주기까지 재노출되지 않게 했다.
- 미사용 `promotion_usage_delivered` 제거. adapter 테스트 8개, harness 전체 테스트 통과(lib 115 + integration), `git diff --check` clean.

### 남은 과제 후속 (2027-01-03)

- OpenCode plugin을 `/v1/hooks`에 연결했다: `session-recall`은 `start` 규칙 렌더를 recall과 함께 주입하고, `session-self-improve`의 `session-rule-tool` 훅이 `tool_call` 평가의 `refuse` 시 도구를 차단한다. adapter 미등록(404) 시 기존 동작으로 폴백하며 TS `HarnessServiceClient.hooks()`와 테스트를 추가했다.
- trials는 `options.trial_id`만 지정해도 실행 중 실험이 least-sampled variant를 자동 배정하고 실험 model을 기본 적용하며, 완료 job이 run을 자동 기록한다. 비-running 실험/미등록 variant는 400으로 거부한다.
- vault 문서 recall은 substring 대신 경로 세그먼트 경계 매칭으로 바꿔 `app` 프로젝트가 `myapp` 문서를 잡지 않는다.
- openkb watcher 대형 트리 비용은 코드 변경 대신 운영 한계로 유지(debounce 후 incremental sync, search-root 축소 권장).
- 검증: harness `cargo test` 전 스위트 통과(lib 116 + integration, trial 자동 배정 e2e 포함), `cargo build --release`, adapter `node --test` 9 passed, plugin TS `bun build` 확인.

### Claude Code / Codex hook 통합 (2027-01-03)

- `integrations/hooks/harness_hook.py`가 양쪽 클라이언트의 lifecycle hook JSON을 harness `/v1/events`, `/v1/recall`, `/v1/hooks`로 변환한다. 설정 파일별 별도 로직 없이 CLI 인자(`claude|codex`, 이벤트)만 다르다.
- `pre_tool_use`는 tool 입력을 500자로 잘라 `tool_call` 규칙을 평가하고 `refuse`면 공통 deny 응답을 낸다. `user_prompt_submit`은 세션 시작 이벤트를 1회만 보내고 `before_task` recall을 task query/session_id로 요청한다.
- `post_tool_use`/`session_end`는 도구 성공·실패와 세션 비용/도구 목록을 기록해 recall 전달 라벨의 사용 성공/실패가 auto-verify에 반영되게 한다.
- recall 컨텍스트 주입은 기존 OpenCode와 같은 `HARNESS_RECALL_INJECT=1` opt-in이며, 주입이 꺼져 있으면 이벤트/규칙 차단만 동작하고 recall 호출은 하지 않는다.
- 한계: 앱 내부 E2E와 Codex 버전 업 시 trust hash 재생성은 운영 확인이 필요하다. 서비스가 꺼져 있으면 hook은 fail-open으로 아무것도 하지 않는다.

