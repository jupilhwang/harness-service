# Harness Service Runbook

## 환경 변수

| 변수 | 기본값 | 설명 |
|---|---|---|
| `HARNESS_BIND` | `127.0.0.1:7788` | HTTP 바인딩. 로컬 바인딩 유지 |
| `HARNESS_STATE_DB` | `~/.local/state/harness-service/state.sqlite3` | 서비스 SQLite |
| `HARNESS_AGENTS_DIR` | `~/.agents` | `AGENTS.md`, `skills/` 위치 |
| `HARNESS_OPENKB_BIN` | `openkb` | openkb CLI 경로 |
| `HARNESS_OPENKB_MCP_URL` | `http://127.0.0.1:7777/mcp` | `/mcp`에서 프록시할 openkb MCP 엔드포인트 |
| `HARNESS_OPENCODE_BIN` | `opencode` | OpenCode CLI 경로 (`opencode run <prompt>`) |
| `HARNESS_CLAUDE_BIN` | `claude` | Claude Code CLI 경로 (`claude -p <prompt>`) |
| `HARNESS_API_TOKEN` | 없음 | 설정 시 모든 `/v1/*` 요청에 `Authorization: Bearer <token>` 필요 |
| `HARNESS_LLM_BASE_URL` | 없음 | OpenAI 호환 base URL (예: `https://api.openai.com/v1`) |
| `HARNESS_LLM_MODEL` | 없음 | `llm` executor 모델명 |
| `HARNESS_LLM_API_KEY` | 없음 | LLM API 키 (로그/알림에 기록하지 않음) |
| `HARNESS_TELEGRAM_TOKEN` | 없음 | 봇 토큰. 설정 시 아웃바운드 polling 시작. 미설정 시 `HARNESS_DOTENV`의 `api_token` 사용 |
| `HARNESS_DOTENV` | `./.env` | `telegram_bot`(봇 사용자명, `@` 유무 가능)와 `api_token`을 읽을 dotenv 파일 경로 |
| `HARNESS_TELEGRAM_MODEL` | `opencode-go/deepseek-v4.1-flash` | Telegram ACP 세션 기본 모델 |
| `HARNESS_TELEGRAM_EFFORT` | `high` | Telegram ACP reasoning effort (`low`/`high`/`max`/`default`) |
| `HARNESS_TELEGRAM_ALLOWLIST` | 빈 값 | 허용 chat id 목록(쉼표 구분). 토큰만 있고 비어 있으면 polling 비활성 |
| `HARNESS_TELEGRAM_CHAT_ID` | 없음 | 리뷰 만료/알림 기본 chat id |
| `HARNESS_COMPUTE_RUNTIME` | `docker` | compute-use 컨테이너 런타임 |
| `HARNESS_COMPUTE_IMAGE` | 없음 | compute-use 격리 이미지 |
| `HARNESS_COMPUTE_NETWORK` | `none` | 기본 컨테이너 네트워크 |
| `HARNESS_WORKSPACE_ROOTS` | 빈 값 | 허용 workspace 루트(`:` 구분). 비어 있으면 모든 기존 디렉터리 허용 |
| `HARNESS_MAX_CONCURRENCY` | `2` | 동시 실행 job 수 |
| `HARNESS_JOB_TIMEOUT_SECS` | `300` | job 타임아웃 |
| `HARNESS_MIN_ERRORS` | `2` | 규칙 승격 임계값 |
| `HARNESS_MIN_SKILLS` | `3` | 스킬 초안 승격 임계값 |
| `HARNESS_AUTO_IMPROVE` | `1` | `session-end` 수신 시 자동 승격(apply) 실행 |
| `HARNESS_SCHEDULER_INTERVAL_SECS` | `3600` | 주기 작업 간격(초), `0`이면 비활성 |
| `HARNESS_OPENKB_MEMORY_DB` | `~/.cache/openkb/memory.sqlite` | vault lint/recall용 openkb 메모리·문서 그래프 DB (read-only) |
| `HARNESS_OPENKB_DOC_DB` | `~/.cache/openkb/index.sqlite` | vault lint 문서 수 확인용 openkb 인덱스 DB (read-only) |
| `HARNESS_VAULT_LINT_INTERVAL_SECS` | `604800` | 주간 vault lint/triage 실행 간격(초), `0`이면 비활성 |
| `HARNESS_UPNOTE_REFRESH_INTERVAL_SECS` | `3600` | harness collector의 UpNote refresh 실행 간격(초), `0`이면 비활성 |
| `HARNESS_NOTE_WRITEBACK_DIR` | `~/.cache/openkb/vfs/resources/notes` | 승인된 note draft를 Markdown으로 기록할 경로 |
| `HARNESS_VAULT_TAG_SCHEMA` | 내장 허용 목록 | 쉼표 구분 태그 allowlist/prefix(`project/*`, `*`) |
| `HARNESS_VAULT_RELATION_SCHEMA` | 내장 허용 목록 | 쉼표 구분 relation allowlist/prefix |
| `HARNESS_RECALL_INJECT` | 없음 | `1`이면 OpenCode session-recall이 첫 메시지에 서비스 recall(`session_start`+`before_task`)을 `<openkb-context>`로 주입(opt-in, 기본 꺼짐) |

## API 요약

- `POST /v1/events`: 이벤트 배치/단건 수신 (`event_id` idempotent). 일부 처리 실패 시 `502` + `result`에 상세; 재시도 시 완료 이벤트는 중복 무시.
  - 타입: `tool-error`, `user-correction`, `session-start`, `tool-call`, `session-end`
- `GET /v1/recall?trigger=session_start|before_task|before_delegate|on_failure[&project=]`
  - `project` 지정 시 해당 project로 태깅된 블록만 반환(전역/타 프로젝트 블록 제외). 이벤트의 `workspace` basename이 project로 저장된다.
- `GET /v1/status`
- `POST /v1/improve` body `{"apply": false|true}`
- `GET /v1/reviews?filter=all|pending|due`
- `POST /v1/reviews/{id}/outcome` body `{"outcome": "passed|failed|...", "notes": "..."}`
- `POST /v1/notifications/test` body `{"message": "...", "chat_id": ...}`
- `POST /v1/executions` body `{"prompt","executor?","workspace?","idempotency_key?","options?","requester?"}`
  - executor: `llm | opencode | claude | compute-use` (없으면 workspace 유무로 `opencode`/`llm` 라우팅)
- `GET /v1/executions?limit=50`, `GET /v1/executions/{id}` (`job` + `logs`)
- `POST /v1/executions/{id}/cancel`
- `POST /v1/executions/{id}/approve` body `{"approve": true|false}`
- `GET /executors`
- `GET /dashboard`: 자체 완결 HTML 대시보드 (5초 자동 갱신). `GET /v1/overview` 집계 데이터 사용(service/openkb/compute-use Colima/docker/LLM/Telegram/thin clients/recent jobs).
- `POST /mcp` (Streamable HTTP JSON-RPC): 클라이언트용 단일 MCP 경계. openkb 도구(`openkb_*`, `ctx_execute`, `workspace` 등)를 프록시하고 `harness_recall`, `harness_status`, `harness_improve`, `harness_reviews`를 제공. `openkb_memory action=recall`은 서비스 recall(project 스코프)로 우회.
  - OpenCode 설정 예: `"mcp": {"harness-service": {"type": "remote", "url": "http://127.0.0.1:7788/mcp", "enabled": true}}`

## Telegram Bot

1. `HARNESS_TELEGRAM_TOKEN`, `HARNESS_TELEGRAM_ALLOWLIST`(본인 chat id), 선택 `HARNESS_TELEGRAM_CHAT_ID` 설정 후 `serve`. 토큰 미설정 시 `HARNESS_DOTENV`(기본 `./.env`)에 `telegram_bot`(예: `OpenCodeJhwangBot` 또는 `@OpenCodeJhwangBot`)과 함께 `api_token`이 있으면 이를 봇 토큰으로 사용한다.
2. 아웃바운드 `getUpdates` polling만 사용하므로 웹훅/터널 불필요.
3. 명령:
   - `/status`, `/reviews`, `/improve [apply]`
   - `/new`: 현재 chat의 OpenCode 세션 맥락 초기화(다음 프롬프트부터 새 세션)
   - `/approve <job_id>`, `/reject <job_id>`, `/cancel <job_id>`
   - `/exec [executor] <prompt>`
   - `/exec <executor> <workspace> :: <prompt>` (예: `/exec opencode ~/work/app :: fix failing test`)
   - 일반 텍스트: OpenCode ACP(`opencode acp`) 세션으로 기본 라우팅. 모델은 `HARNESS_TELEGRAM_MODEL`(기본 `opencode-go/deepseek-v4.1-flash`, DeepSeek V4.1 Flash 1214)를 사용한다. 응답 토큰은 Telegram 메시지 실시간 `editMessageText`로 스트리밍되며, chat별 순차 실행 및 세션 재개(`session/resume`)가 적용된다. 작업 디렉터리는 `HARNESS_WORKSPACE_ROOTS`의 첫 경로(또는 `/exec` 지정 workspace)이며 이 목록 안의 경로만 허용된다.
   - 봇 토큰 테스트 시 `getUpdates` long polling과 병행해 외부 도구로 `getUpdates`를 호출하면 update가 분산되므로 운영 중 직접 `getUpdates` 호출을 피한다.
4. 응답 스트리밍·서식:
   - 진행 중에는 `sendRichMessageDraft`(`rich_message.markdown`, `can_stop=true`)로 실시간 미리보기를 갱신하고, 실패 시 `sendMessageDraft` → plain `editMessageText` 순서로 폴백한다.
   - 완료 시 `sendRichMessage`로 Markdown(제목·코드 하이라이트·표·`<details>` 등, 최대 32k 분할)을 확정한다. 실패 시 기존 plain 메시지로 폴백한다.
   - 일반 응답 하단에는 별도 인라인 버튼을 붙이지 않는다. `callback_query`(`new_session`/`cancel:<job_id>`)는 호환용으로 처리하고, 드래프트 중지 이벤트(`stopped_message_generation`)는 실행 중 job을 취소한다. 봇 명령은 `setMyCommands`로 등록한다.

## Executor 동작

- `llm`: `{HARNESS_LLM_BASE_URL}/chat/completions`에 OpenAI 호환 요청. 미설정 시 job은 명확한 오류로 실패.
- `opencode`: workspace 필수, `opencode run <prompt>`를 workspace에서 실행. 기존 OpenCode 서버(`*:17777`)에 의존하지 않음.
- `claude`: `claude -p <prompt>` (선택 workspace).
- `compute-use`: `docker run --rm -i --network none <image> <prompt>` 기본 실행(격리 내부 자동 허용).
  - `options.host_mounts=true` 또는 `options.external_side_effects=true`이면 `waiting_approval`로 생성, `/approve` 후에만 실행.
  - 승인 후 `host_mounts`는 `-v <workspace>:/workspace:rw -w /workspace` 추가; `options.network`로 네트워크 지정 가능.

## OpenCode adapter 전환 (Phase 2)

`integrations/opencode/harness-service-client.ts`가 서비스 이벤트 클라이언트다.

- 기능 플래그: 환경변수 `HARNESS_SERVICE_URL` 또는 플래그 파일 `~/.config/harness-service/enabled`가 있으면 활성화(파일 모드 기본 URL `http://127.0.0.1:7788`, 선택적 토큰 파일 `~/.config/harness-service/token`).
- 서비스 미가용 시 이벤트를 `HARNESS_EVENT_BUFFER`(기본 `~/.cache/harness-service/event-queue.json`)에 최대 1000개까지 버퍼링하고 다음 요청에서 idempotent하게 재전송.
- 매핑: `toolErrorEvent`, `correctionEvent`, `sessionStartEvent`, `toolCallEvent`, `sessionEndEvent`.
- 기존 embedded 경로(`openkb memory improve` 폴 백)는 서비스 클라이언트가 없을 때만 실행된다. slim self-improve hook은 서비스 클라이언트가 있으면 이벤트 전송 후 조기 반환하므로 legacy promote를 함께 실행하지 않는다. 클라이언트 미설정 시 장애 fallback으로 유지된다.

## 주간 작업 이관 (Phase 3/6)

서비스 `serve`의 scheduler가 주기적으로:
- `improve --apply` (규칙/스킬 승격)
- 만료 리뷰 Telegram 알림 (중복 방지)
- `openkb memory consolidate --json`
- `~/.agents/bin/sync-claude-skills.sh`
- 주기적 harness collector refresh (`/v1/collector/refresh`, UpNote/openkb VFS freshness; `HARNESS_UPNOTE_REFRESH_INTERVAL_SECS`)
- 주간 vault lint (`openkb` 문서 그래프 + 메모리 그래프의 pending/forward ref, orphan docs, duplicate titles, expired verify_by, tag/relation schema violation 점검 → kv 저장 + Telegram 요약)
- 승격된 rule/skill은 `note_drafts`에 승인 대기 초안으로 기록되며 `POST /v1/notes/drafts/{id}/approve` 시 `HARNESS_NOTE_WRITEBACK_DIR`에 frontmatter Markdown으로 기록

## UpNote / 로컬 지식 그래프 경계

UpNote는 클라우드 노트 앱이므로 openkb처럼 로컬 Markdown 백링크 그래프를 직접 양방향 편집하지 않는다. 현재 harness-service collector의 UpNote connector는 원본을 openkb VFS로 수집하는 **읽기 소스**이고, harness-service의 note write-back은 `HARNESS_NOTE_WRITEBACK_DIR`(기본 openkb VFS `resources/notes`)에 로컬 mirror를 만든다. UpNote로 다시 반영하려면 승인된 Markdown을 UpNote import 또는 별도 exporter로 옮긴다. 장기적으로는 중요 노트를 openkb VFS Markdown을 canonical로 두고 UpNote는 capture 소스로 유지하는 구성을 권장한다.

이관 순서:
1. 서비스 `serve`를 launchd에 등록한다 (`deploy/com.jhwang.harness-service.plist.example` 참고).
2. `harness-service status`/`doctor`, Telegram 테스트로 정상 동작 확인.
3. `launchctl unload ~/Library/LaunchAgents/com.openkb.improve.plist`로 기존 주간 스크립트 중지.
4. OpenCode plugin adapter를 enabled 플래그 파일 또는 `HARNESS_SERVICE_URL`로 켜고 세션 이벤트 수신/recall/guard/스킬 생성 동작을 확인.
5. 문제 시 enabled 플래그 파일 또는 `HARNESS_SERVICE_URL`을 제거해 서비스 전송을 끈다(legacy 폴 백이 남아 있어 기존 동작으로 복귀).

## 로컬 설치 상태 (이 머신)

- launchd: `~/Library/LaunchAgents/com.jhwang.harness-service.plist` (Label `com.jhwang.harness-service`, KeepAlive).
- 실행 wrapper: `~/.config/harness-service/run.sh`, 환경 파일: `~/.config/harness-service/env` (chmod 600).
- 상태 DB: `~/.local/state/harness-service/state.sqlite3`.
- OpenCode adapter 활성화 플래그: `~/.config/harness-service/enabled` (파일이 있으면 플러그인이 `http://127.0.0.1:7788`으로 이벤트 전송; 필요 시 `~/.config/harness-service/token`에 API 토큰).
- 운영 확인(2026-12-26): `enabled` 파일 존재 및 최근 이벤트(`tool-call`/`session-end`/`tool-error`/`session-start`)가 harness DB에 적재됨을 확인. `HARNESS_RECALL_INJECT`는 미설정(꺼짐). `com.openkb.serve`는 저장·검색·recall 엔진으로만 유지하며, 스킬 로더/커넥터는 harness-service(`/v1/skills`, `/v1/collector/*`)가 담당한다.
- recall 주입 검증(2026-12-29): `HARNESS_RECALL_INJECT=1 opencode run --standalone` 세션 export에서 `<openkb-context>` 주입(Reasoning Traces/Error Prevention Rules, 2,459자)을 확인했고, 미설정 세션은 주입되지 않음을 확인. 기본값은 꺼짐 유지.
- OpenCode MCP 등록: `~/.config/opencode/opencode.jsonc`의 `mcp.harness-service` = `http://127.0.0.1:7788/mcp` (openkb MCP 직접 등록 제거). `HARNESS_API_TOKEN` 설정 시 MCP 요청에도 `Authorization: Bearer` 헤더 필요.
- Claude/Codex MCP 등록: `~/.claude/settings.json`, `~/.claude/plugins/openkb/.mcp.json`, `~/.codex/config.toml` 모두 `harness-service` = `http://127.0.0.1:7788/mcp`. Claude openkb plugin hook의 직접 openkb 호출은 제거(recall은 `HARNESS_RECALL_INJECT=1`일 때만 서비스 경유).
- 기존 `com.openkb.improve` launchd는 `launchctl disable` + bootout으로 비활성화됨. 재활성화: `launchctl enable gui/$(id -u)/com.openkb.improve && launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.openkb.improve.plist`.
- 설정 변경 후 재시작: `launchctl kickstart -k gui/$(id -u)/com.jhwang.harness-service`. openkb HTTP 서버: `launchctl kickstart -k gui/$(id -u)/com.openkb.serve`.
- openkb 바이너리 교체 후 `-9`/미기동 상태라면 `launchctl print gui/$(id -u)/com.openkb.serve`에서 codesign 사유를 확인하고, 설치 바이너리의 provenance 속성 제거 및 ad-hoc 서명 상태를 점검한다(이번 작업에서는 launchd KeepAlive가 재기동해 복구됨).
- LLM executor: 로컬 omlx(`http://127.0.0.1:8001/v1`, `Qwen4-35B-A3B-UD-Q4_K_M`)로 설정됨. API 키는 env 파일에서 파일 참조로 읽고 저장소/문서에 남기지 않는다. 2026-12-26 live `llm` job(`job_1798283104142_1`) succeeded: `context` job log의 before_task recall, `task_traces` 카운터 0→1, openkb `ReasoningTrace_job_*` 블록/evidence 생성 확인.
- compute-use: Colima VM(`brew services start colima`, launch agent `sh.brew.colima`)의 Docker runtime 사용. `DOCKER_CONTEXT=colima`, `HARNESS_COMPUTE_IMAGE=harness-compute:local`(로컬 검증용 이미지; 실제 에이전트 이미지로 교체).
- OpenCode는 재시작해야 수정된 플러그인/클라이언트가 적용됨.

## 장애/복구

- openkb 장애: 이벤트는 `processed_at`이 비어 재시도 가능, API는 `502` 반환, 어댑터는 로컬 버퍼에 보관. openkb 복구 후 재전송하면 중복 없이 처리된다.
- 서비스 상태 백업: `sqlite3 ~/.local/state/harness-service/state.sqlite3 ".backup state.bak.sqlite3"` (WAL 모드). openkb memory는 `OPENKB_CACHE_DIR`(기본 `~/.cache/openkb`) 백업.
- 자동 생성 규칙/스킬은 `verify_by`와 `pending` outcome을 가지며 리뷰 없이 삭제/덮어쓰지 않는다. 기존 `SKILL.md`와 `AGENTS.md` 마커 밖 내용은 보존한다.
- 시크릿은 환경 변수로만 전달하고 로그/알림에 남기지 않는다.

## Collector/Loader와 스킬 경계 (2026-12-30)

- openkb의 `workspace ingest/refresh/skills/skill/skill_search`, `openkb add`/`ingest`, MCP `openkb_add`는 폐기 예정이며 harness-service로 이동 안내 오류를 반환한다.
- 수집/커넥터/플러그인/VFS: `HARNESS_COLLECTOR_ROOT`(기본 openkb VFS), `/v1/collector/ingest`, `/v1/collector/resources`, `/v1/collector/refresh`.
- 스킬 로더/검증/철회: `HARNESS_AGENTS_DIR/skills`, `/v1/skills`, `/v1/skills/validate`, `/v1/skills/{name}/revoke`; scheduler가 주기적으로 무효 스킬을 `.quarantine`으로 격리한다.
- 승인 정책: `HARNESS_APPROVAL_POLICY_JSON` 또는 `/v1/policy`; durable 재시도는 job 옵션 `durable:true`,`max_attempts`, 재시도 backoff `HARNESS_RETRY_BACKOFF_SECS`; recall 캐시 `HARNESS_RECALL_CACHE_TTL_SECS`.

## Modulator-inspired controls (2026-12-30)

추가 환경 변수:

| 변수 | 기본값 | 설명 |
|---|---|---|
| `HARNESS_OFFLOAD_DIR` | `~/.local/state/harness-service/outputs` | 대용량 job 출력 파일 저장 디렉토리 |
| `HARNESS_OFFLOAD_THRESHOLD_CHARS` | `16000` | 이 문자 수를 넘는 출력은 파일로 offload하고 요약/참조 반환 |
| `HARNESS_VERIFICATION_MAX_ROUNDS` | `1` | isolated verification 기본 repair 라운드 수 (최대 3) |
| `HARNESS_FAILURE_MIN_OCCURRENCES` | `2` | failure mining 최소 반복 횟수 |

추가 API:

- `GET /v1/rules`, `POST /v1/rules/validate`, `POST /v1/rules/trust`, `POST /v1/rules/evaluate`, `GET /v1/rules/lifecycle`, `POST /v1/rules/lifecycle/{pack_id}/{rule_id}`
- `POST/GET /v1/adapters/capabilities`, `POST /v1/adapters/activate`, `POST /v1/hooks`
- `POST /v1/mining/run`
- `POST/GET /v1/trials`, `GET /v1/trials/{id}`, `POST /v1/trials/{id}/runs`, `GET /v1/trials/{id}/report`

운영 규칙:

- 새 규칙 팩은 `rules/validate` → `rules/trust` 후 lifecycle status가 `candidate`이면 silent 관찰만 하고 action을 전달하지 않는다. 검증 후 `pilot`/`active`로 승격한다.
- Adapter는 `/v1/adapters/capabilities`에 7개 capability를 등록해야 하며, 요청한 규칙에 필요한 capability가 없으면 `/v1/adapters/activate`와 `/v1/hooks`가 409로 fail-closed 한다.
- `POST /v1/mining/run`은 기본 dry-run이며 `apply: true`일 때만 redacted/generalized note draft를 생성한다. 초안은 기존 note draft 승인 절차로 검토한다.
- `POST /v1/maintenance/compact`와 스케줄러는 recall cache, 오래된 job log/event, 오래된 offload 파일을 정리한다.

## Security guardrails (2026-12-30)

- `HARNESS_BIND` must be loopback (`127.x`, `localhost`, `::1`) unless `HARNESS_API_TOKEN` is set; non-loopback without a token fails startup.
- `HARNESS_WORKSPACE_ROOTS` is required for executor workspaces. If unset and `$HOME/works` exists it defaults to that directory, otherwise empty and workspace jobs are rejected.
- ACP `session/request_permission` evaluates the configured approval policy per tool call and fails closed (`ask` cancels unless the job was pre-approved or an explicit allow policy/`acp_permission: "allow"` applies).
- openkb HTTP binds `127.0.0.1` only, sends no wildcard CORS headers, and optionally requires `Authorization: Bearer <OPENKB_HTTP_TOKEN>` or `x-api-token` when `OPENKB_HTTP_TOKEN` is set.

## Collector -> openkb 동기화 (2027-01-01)

- 스케줄러 tick에서 `Collector::refresh_due(now)`로 watch가 도래한 소스(UpNote 포함)를 harness VFS에 갱신하고, 이어서 openkb HTTP `POST /vfs/sync`를 호출합니다.
- `POST /v1/collector/ingest`, `POST /v1/collector/refresh`, note draft approve 직후에도 즉시 best-effort 동기화를 호출합니다.
- 실패 시 수집 결과는 VFS에 남고 `upnote_refresh:last_error`/API `sync_error`에 기록되며 다음 tick에 재시도됩니다.
- openkb `/vfs/sync`는 변경된 VFS 문서만 incremental FTS/vector/graph 업데이트하고 in-memory documents/BM25를 재적재합니다.
- 세션 이벤트/메모리는 별도 경로(`/v1/events` → engine counters/traces/promotions → OpenKb memory write)로 흐릅니다.

## Self-improvement 품질 점검 (2027-01-02)

- 자동 규칙은 raw JSON/소스/skill 덤프를 승격하지 않도록 품질 게이트를 통과한 간결한 실패 줄만 사용하며 절대경로는 `<path>`로 redaction됩니다.
- `improve --apply`는 현재 유효한 규칙만으로 `AGENTS.md` auto-rules 섹션을 전체 재작성합니다. 오염된 과거 규칙은 결과에서 빠지고 `scheduler:last_run`으로 주기 실행 여부를 확인할 수 있습니다.
- OpenCode plugin `detectErrorSnippet`은 성공 출력의 일반 문자열/JSON content block을 오류로 오인하지 않고 `Error:`/`error[E...]`/`Command failed`/`FAILED` 등 명시적 실패 줄과 read-only tool 제외를 사용합니다.

## 남은 연결성 과제 해결 (2027-01-03)

- **OpenCode plugin rule hooks**: `session-recall`이 첫 메시지에서 `/v1/hooks`(`event:start`) 결과의 `rendered` 규칙을 recall 컨텍스트와 함께 주입하고, `session-self-improve`의 `session-rule-tool` 훅이 매 `tool.execute.before`에서 `/v1/hooks`(`event:tool_call`)를 호출해 `decision:refuse`면 도구 실행을 차단합니다. adapters가 미등록이면 404를 무시하고 기존 동작으로 폴백합니다. 활성화하려면:
  ```bash
  curl -s -X POST http://127.0.0.1:7788/v1/adapters/capabilities \
    -H "Authorization: Bearer $HARNESS_API_TOKEN" -H 'content-type: application/json' \
    -d '{"adapter_id":"opencode","adapter_version":"1.0.0","capabilities":{"tell":true,"change_input":true,"change_output":true,"refuse_call":true,"refuse_finish":true,"isolated_review":true,"cancel_observation":false}}'
  ```
  이후 규칙 팩을 trust하고 lifecycle을 `pilot`/`active`로 올린 뒤 `/v1/adapters/activate`로 capability를 확인한다.
- **Trials 자동 배정**: `POST /v1/executions`의 `options.trial_id`만 지정하면 실행 중인 실험에서 run 수가 가장 적은 variant를 자동 배정(`options.trial_variant`)하고 실험 `model`을 job model 기본값으로 채운다. 완료 시 `record_execution`이 run을 기록한다. 명시적 `options.trial_variant`는 검증 후 유지된다.
- **Vault 문서 프로젝트 매칭**: `recall_documents`는 부분문자열 대신 경로 세그먼트 경계(`/project/`, `/project`, 프로젝트/파일 prefix)로 매칭해 `app`이 `myapp` 문서를 잡지 않는다.
- **OpenKB watcher 비용**: 변경 감지 시 100ms 디바운스 후 search-root incremental sync를 수행한다. 대형 트리에서 잦은 변경이 있으면 `OPENKB_SEARCH_ROOT`를 저장소 범위로 좁히거나 필요 시 `openkb reindex` 수동 경로를 사용한다(코드 변경 없음, 운영 한계로 유지).

## Claude Code / Codex hooks (2027-01-03)

- 스크립트: `integrations/hooks/harness_hook.py` → `~/.config/harness-service/hooks/harness_hook.py`. 토큰은 `HARNESS_API_TOKEN` 또는 `~/.config/harness-service/token`, 활성 조건은 `HARNESS_SERVICE_URL` 또는 `~/.config/harness-service/enabled` 파일이다. `HARNESS_HOOKS_DISABLED=1`로 전체 비활성화한다.
- Claude Code: `~/.claude/settings.json`의 `hooks`에 `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `SessionEnd` 명령을 등록했다. 기존 `~/.claude/plugins/openkb/hooks/session-start.sh`의 중복 recall은 no-op으로 변경했다.
- Codex: `~/.codex/hooks.json`에 동일 이벤트를 등록하고 `[hooks.state."/Users/jhwang/.codex/hooks.json:<event>:<group>:<handler>"]` trust 항목을 `~/.codex/config.toml`에 추가했다. Codex 버전 업으로 hook 명령이나 timeout이 바뀌면 trusted_hash를 재계산해야 한다.
- adapter 등록: `claude`, `codex`, `opencode`를 `tell`/`refuse_call` capability로 등록했다. 검증:
  ```bash
  python3 -m unittest integrations/hooks/test_harness_hook.py -v
  # 실제 서비스 대상 pre_tool_use 확인(출력 없음, exit 0)
  printf '{"session_id":"x","cwd":"/tmp","tool_name":"Bash","tool_input":{"command":"echo ok"}}' \
    | python3 ~/.config/harness-service/hooks/harness_hook.py claude pre_tool_use
  ```
- recall 컨텍스트 주입은 `HARNESS_RECALL_INJECT=1`일 때만 켜진다(기본 꺼짐). 꺼져도 이벤트 수집과 `pre_tool_use` 규칙 차단은 동작한다. 서비스/네트워크 오류는 fail-open(exit 0)이다.
- Claude/Codex 앱을 재시작해야 새 hooks 설정이 적용된다. 앱 내부 실제 세션 E2E는 아직 미검증이다.

