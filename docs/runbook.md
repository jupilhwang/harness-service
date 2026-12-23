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
| `HARNESS_TELEGRAM_TOKEN` | 없음 | 봇 토큰. 설정 시 아웃바운드 polling 시작 |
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

1. `HARNESS_TELEGRAM_TOKEN`, `HARNESS_TELEGRAM_ALLOWLIST`(본인 chat id), 선택 `HARNESS_TELEGRAM_CHAT_ID` 설정 후 `serve`.
2. 아웃바운드 `getUpdates` polling만 사용하므로 웹훅/터널 불필요.
3. 명령:
   - `/status`, `/reviews`, `/improve [apply]`
   - `/approve <job_id>`, `/reject <job_id>`, `/cancel <job_id>`
   - `/exec [executor] <prompt>`
   - `/exec <executor> <workspace> :: <prompt>` (예: `/exec opencode ~/work/app :: fix failing test`)
   - 일반 텍스트는 기본 라우팅(`llm`)

## Executor 동작

- `llm`: `{HARNESS_LLM_BASE_URL}/chat/completions`에 OpenAI 호환 요청. 미설정 시 job은 명확한 오류로 실패.
- `opencode`: workspace 필수, `opencode run <prompt>`를 workspace에서 실행. 기존 OpenCode 서버(`*:17777`)에 의존하지 않음.
- `claude`: `claude -p <prompt>` (선택 workspace).
- `compute-use`: `docker run --rm -i --network none <image> <prompt>` 기본 실행(격리 내부 자동 허용).
  - `options.host_mounts=true` 또는 `options.external_side_effects=true`이면 `waiting_approval`로 생성, `/approve` 후에만 실행.
  - 승인 후 `host_mounts`는 `-v <workspace>:/workspace:rw -w /workspace` 추가; `options.network`로 네트워크 지정 가능.

## OpenCode adapter 전환 (Phase 2)

`integrations/opencode/harness-service-client.ts`가 서비스 이벤트 클라이언트다.

- 기능 플래그: `HARNESS_SERVICE_URL`이 설정될 때만 활성화.
- 서비스 미가용 시 이벤트를 `HARNESS_EVENT_BUFFER`(기본 `~/.cache/harness-service/event-queue.json`)에 최대 1000개까지 버퍼링하고 다음 요청에서 idempotent하게 재전송.
- 매핑: `toolErrorEvent`, `correctionEvent`, `sessionStartEvent`, `toolCallEvent`, `sessionEndEvent`.
- 기존 embedded 경로(plugin의 `memory improve`, `weekly-self-improve.sh`)는 `HARNESS_SERVICE_URL` 병행 검증이 끝날 때까지 유지하고, 이후 아래를 중지한다.

## 주간 작업 이관 (Phase 3/6)

서비스 `serve`의 scheduler가 주기적으로:
- `improve --apply` (규칙/스킬 승격)
- 만료 리뷰 Telegram 알림 (중복 방지)
- `openkb memory consolidate --json`
- `~/.agents/bin/sync-claude-skills.sh`

이관 순서:
1. 서비스 `serve`를 launchd에 등록한다 (`deploy/com.jhwang.harness-service.plist.example` 참고).
2. `harness-service status`/`doctor`, Telegram 테스트로 정상 동작 확인.
3. `launchctl unload ~/Library/LaunchAgents/com.openkb.improve.plist`로 기존 주간 스크립트 중지.
4. OpenCode plugin adapter를 켜고(`HARNESS_SERVICE_URL`) 세션 recall/guard/스킬 생성 동작을 확인.
5. 문제 시 `HARNESS_SERVICE_URL` 제거 + 기존 launchd 재로드로 롤백.

## 로컬 설치 상태 (이 머신)

- launchd: `~/Library/LaunchAgents/com.jhwang.harness-service.plist` (Label `com.jhwang.harness-service`, KeepAlive).
- 실행 wrapper: `~/.config/harness-service/run.sh`, 환경 파일: `~/.config/harness-service/env` (chmod 600).
- 상태 DB: `~/.local/state/harness-service/state.sqlite3`.
- OpenCode adapter 활성화 플래그: `~/.config/harness-service/enabled` (파일이 있으면 플러그인이 `http://127.0.0.1:7788`으로 이벤트 전송; 필요 시 `~/.config/harness-service/token`에 API 토큰).
- OpenCode MCP 등록: `~/.config/opencode/opencode.jsonc`의 `mcp.harness-service` = `http://127.0.0.1:7788/mcp` (openkb MCP 직접 등록 제거). `HARNESS_API_TOKEN` 설정 시 MCP 요청에도 `Authorization: Bearer` 헤더 필요.
- Claude/Codex MCP 등록: `~/.claude/settings.json`, `~/.claude/plugins/openkb/.mcp.json`, `~/.codex/config.toml` 모두 `harness-service` = `http://127.0.0.1:7788/mcp`. Claude openkb plugin hook의 직접 openkb 호출은 제거(recall은 `HARNESS_RECALL_INJECT=1`일 때만 서비스 경유).
- 기존 `com.openkb.improve` launchd는 `launchctl disable` + bootout으로 비활성화됨. 재활성화: `launchctl enable gui/$(id -u)/com.openkb.improve && launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.openkb.improve.plist`.
- 설정 변경 후 재시작: `launchctl kickstart -k gui/$(id -u)/com.jhwang.harness-service`.
- LLM executor: 로컬 omlx(`http://127.0.0.1:8001/v1`, `Qwen4-35B-A3B-UD-Q4_K_M`)로 설정됨. API 키는 env 파일에서 파일 참조로 읽고 저장소/문서에 남기지 않는다.
- compute-use: Colima VM(`brew services start colima`, launch agent `sh.brew.colima`)의 Docker runtime 사용. `DOCKER_CONTEXT=colima`, `HARNESS_COMPUTE_IMAGE=harness-compute:local`(로컬 검증용 이미지; 실제 에이전트 이미지로 교체).
- OpenCode는 재시작해야 수정된 플러그인/클라이언트가 적용됨.

## 장애/복구

- openkb 장애: 이벤트는 `processed_at`이 비어 재시도 가능, API는 `502` 반환, 어댑터는 로컬 버퍼에 보관. openkb 복구 후 재전송하면 중복 없이 처리된다.
- 서비스 상태 백업: `sqlite3 ~/.local/state/harness-service/state.sqlite3 ".backup state.bak.sqlite3"` (WAL 모드). openkb memory는 `OPENKB_CACHE_DIR`(기본 `~/.cache/openkb`) 백업.
- 자동 생성 규칙/스킬은 `verify_by`와 `pending` outcome을 가지며 리뷰 없이 삭제/덮어쓰지 않는다. 기존 `SKILL.md`와 `AGENTS.md` 마커 밖 내용은 보존한다.
- 시크릿은 환경 변수로만 전달하고 로그/알림에 남기지 않는다.
