# Tasks

## 2026-12-23 — 프로젝트 초기화 및 Phase 1~6 구현

- [x] `AGENTS.md`, `docs/plan.md`, `docs/tasks.md` 작성
- [x] Phase 0 결정: Rust + axum + SQLite, `127.0.0.1:7788`, 상태 SQLite, Bearer 토큰, Telegram polling
- [x] Phase 1: 이벤트 수신/정규화, openkb CLI adapter, 정책/승격 엔진, artifact writer, 리뷰 큐
  - 검증: `cargo test` (`tests/phase1.rs`, `tests/retry.rs`, `tests/openkb_e2e.rs`)
- [x] Phase 2: OpenCode adapter 클라이언트 + 로컬 버퍼/재시도 + 테스트 (`integrations/opencode/`)
  - 완료(2026-12-26): `~/.config/harness-service/enabled` 플래그로 전역 OpenCode hook 이벤트 전송 활성 상태 확인. 서비스 클라이언트 활성 중에는 embedded `MemoryClient.improve` fallback 미실행. `HARNESS_RECALL_INJECT=1` recall 주입 opt-in 검증 완료(2026-12-29, `docs/runbook.md`)
- [x] Phase 3: CLI(`status`/`improve`/`review`/`doctor`), 스케줄러, Telegram bot(polling/승인/실행)
- [x] Phase 4: 실행 게이트웨이(`POST /v1/executions`), `llm`/`opencode`/`claude`/`compute-use` executor, idempotency/취소/승인/타임아웃
- [x] Phase 5: compute-use 컨테이너 격리, host_mounts/external_side_effects 승인 게이트, 네트워크 제한
- [x] Phase 6: `docs/runbook.md`, `deploy/com.jhwang.harness-service.plist.example`, 롤백/백업 절차

## 운영 점검 상태 (선택 작업만 남음)

- 완료: launchd `com.jhwang.harness-service`와 `com.openkb.serve` 등록/실행 및 `com.openkb.improve` disabled 확인
- 완료: OpenCode enabled 플래그 파일 경로 이벤트 전송 실시간 확인(`HARNESS_SERVICE_URL` 불필요). `HARNESS_RECALL_INJECT=1` recall 주입 opt-in 검증 완료(2026-12-29): `opencode run --standalone` 세션 export에서 `<openkb-context>` 주입(Reasoning Traces/Error Prevention Rules) 확인, 미설정 시 미주입 확인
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

## 2026-12-25 — Phase 7 Semantic Spine (P0/P1/P2)

- [x] recall 상한 정책: 하네스 경계 상한(`HARNESS_RECALL_MAX_CHARS=32000`, `BLOCK_CHARS=2000`, `BLOCKS=24`, `SECTION_BLOCKS=8`), 블록별/Packet 절단 메타데이터, openkb 쓰기 전 `MAX_MEMORY_CONTENT_CHARS=8000` 제한 + 회귀 테스트 3개/단위 테스트 1개
- [x] code-review fix-all 및 최적화: settled rule review 중복/재작성/baseline reset 방지, contradiction-review outcome 격리 및 해결 시 baseline 갱신, auto-verify kind/counter 검증 + legacy skill key 해소, gateway 종료 피드백 openkb 장애 독립 카운터 반영·job 단위 멱등성(`execution_feedback`), recall cap move 기반 최적화·traverse 병렬화·`harness_context` 중복 제거, MemoryOpenKb archived recall 제외, 테스트 3개 추가

- [x] P0-1 openkb `related_to` 쓰기 + `memory traverse` + `harness_traverse`
- [x] P0-2 ContextPacket (`links`, `context`, `entities`, `packet`)
- [x] P0-3 `verify_by` 도래 항목 카운터 기반 자동 검증/refuted archive
- [x] P1-4 최소 온톨로지 관계 레지스트리/검증
- [x] P1-5 구조화된 SKILL.md + openkb SkillStore 경로 통합
- [x] P1-6 실행 시작 recall 주입 + 종료 trace/error 자동 기록
- [x] P2-7 엔티티 상태/모순 리뷰/레이어별 대시보드 지표
- 검증: `cargo test`, `cargo build --release`, `node --test integrations/opencode/harness-service-client.test.ts`
- 결과(2026-12-26): harness-service `cargo test` 전체 통과, `cargo build --release` 통과, 어댑터 테스트 6개 통과, openkb `cargo test` 전체(727개) 통과 및 release 빌드/설치 완료. 실제 openkb 격리 e2e에서 `related_to`/traverse/ContextPacket 확인.
- 운영 반영(2026-12-26): state DB 백업 후 local launchd 재시작. 실서비스 `/health`, `/v1/overview.semantic_spine`, `/v1/recall`(top 5 `failure_fingerprints`/`failures`, `links`, `context`, `entities`, `packet`), `/mcp` `harness_traverse` 확인. 실서비스 점검에서 발견한 recall fingerprint 전체 나열과 overview `due_reviews` 불일치를 수정하고 회귀 테스트 추가.
- 운영 참고(정리 완료, 2026-12-26): 기존 openkb `UserPref_softdeadline` block content 8,388,665자가 손상된 역슬래시 꼬리여서 `~/.cache/openkb/memory.sqlite`를 백업(`memory.sqlite.bak-pre-cleanup-20261226002810`) 후 원문 35자만 남기고 정리했다. recall 상한 정책 적용 후 live `/v1/recall`은 27,450 bytes(원본 112블록 중 24개 서빙, 88개 생략, `truncation.truncated=true`, `budget_exhausted=false`), `/v1/overview` 및 `/health` 정상. 전체 테스트: unit 14, api 11, cli 1, openkb_e2e 1, phase1 5, phase7 11, retry 1 통과, release 빌드 및 어댑터 테스트 6개 통과.
- 코드 리뷰/최적화(2026-12-26): recall 상한 적용을 전체 payload clone에서 `mem::take` 기반 블록 이동으로 변경, 링크 조회 traverse를 `JoinSet` 병렬 실행(최대 10개), 중복 `harness_context` 응답 키 제거, `bounded_content` ASCII fast path 추가, 메모리 mock recall에서 archived 블록 제외(openkb 동작과 일치).

## 2026-12-29 — Telegram OpenCode ACP 실시간 세션 연동

- baseline_revision: `8d7df1b8a6697919c795151726a2733e87b26382` (작업 브랜치 `feat/telegram-opencode-session`, 기존 미커밋 변경 보존, 커밋하지 않음)
- 완료(2026-12-29, 커밋 없음): `.env` `api_token`/`telegram_bot` 연결, plain text → opencode-go `deepseek-v4.1-flash` ACP 스트리밍, `(chat_id, workspace)` 세션 유지(`session/resume`), Telegram `editMessageText` 라이브 갱신, `/new` 초기화(generation 카운터로 실행 중 job의 stale 세션 덮어쓰기 방지), launchd env 반영 및 실서비스 검증.
- 검증 결과: `cargo test` 전체 통과(기존 스위트 + `tests/telegram_acp.rs` fake ACP/mock Telegram 스트리밍·resume·allowlist 테스트, config dotenv 단위 테스트), `cargo build --release` 통과, adapter 테스트 7개 통과. `pdca-checker` 전용 서브에이전트는 이 환경에 없어 직접 테스트·실서비스 확인으로 대체.
- 운영 반영: `~/.config/harness-service/env`에 `HARNESS_DOTENV`, `HARNESS_TELEGRAM_ALLOWLIST=124951486`, `HARNESS_TELEGRAM_CHAT_ID=124951486`, `HARNESS_WORKSPACE_ROOTS`, `HARNESS_JOB_TIMEOUT_SECS=1800` 설정(토큰은 env 파일에 미기재, repo `.env` chmod 600). launchd `com.jhwang.harness-service` 재시작 후 `/v1/overview.telegram` = `configured:true, polling:true, token_set:true, allowlist_count:1` 확인. 실 OpenCode ACP smoke job `job_1798472435501_1`(`opencode-go/deepseek-v4.1-flash`) 성공(`LIVE_ACP_OK`), Telegram chat `124951486`으로 스트리밍 전송 및 `telegram_sessions` 세션 ID 저장 확인.
- 남은 확인: 실제 사용자 Telegram 클라이언트에서 봇으로 보낸 inbound 프롬프트 왕복(봇이 봇에게 메시지를 볼 수 없어 사용자 발신 확인 필요).
- 완료(2026-12-29): `HARNESS_RECALL_INJECT=1` opt-in recall 주입 검증. `HARNESS_RECALL_INJECT=1 opencode run --standalone` 세션 export에서 서비스 recall(`session_start`+`before_task`, project 스코프)이 `<openkb-context>`로 첫 메시지에 주입됨(Reasoning Traces/Error Prevention Rules, 2,459자)을 확인했고, 미설정 세션은 주입 0건임을 확인.
- 사용자 실발신 왕복 확인(2026-12-29): 사용자 Telegram chat `124951486`에서 보낸 `/task`, `/tasklist`, `/projects`, `1` 등이 동일 세션(`ses_d42b16d46ffeN7VTbh0my5I8Ej`)으로 처리·응답됨.
- 후속 수정(2026-12-29, 커밋 없음):
  - OpenCode 하네스가 붙이는 `<dcp-system-reminder>...</dcp-system-reminder>`와 줄 끝 `@<숫자>@` 태그를 `clean_agent_text`로 제거하고, progress 채널에는 정제된 전체 스냅샷을 보내 streamer가 스냅샷 교체 방식으로 갱신하도록 변경(`src/executors.rs`, `src/gateway.rs`).
  - 서비스 재시작 시 중단된 `running` 및 대기 중인 `queued` Telegram(`requester`가 `tg:`) job을 자동 재실행하는 `Gateway::recover_unfinished_telegram_jobs`를 `serve` 시작 경로(`spawn_poller` 전)에 연결(`src/gateway.rs`, `src/main.rs`).
  - 회귀 테스트(`tests/telegram_acp.rs` 노이즈 포함 스트림 정제 확인, 단위 테스트) 포함 `cargo test` 전체 및 `cargo build --release` 통과.
  - 배포: 사용자 작업 `job_1798472677627_8` 실행 중 무단 kill을 피하려고 `running` job이 0개가 되는 시점에 launchd를 재시작하는 감시 스크립트를 띄움. 재시작 후 큐에 있던 Telegram job들은 신규 복구 로직이 자동 재개.
- Telegram Rich Message/버튼/명령 메뉴 구현(2026-12-29, 브랜치 `feat/telegram-rich-messages`):
  - `src/notify.rs`: `send_rich_message`, `edit_rich_message`, `send_rich_message_draft`, `send_message_draft`, `answer_callback_query`, `set_my_commands`, 인라인 버튼 마크업 추가.
  - `src/gateway.rs`: 스트리머가 `sendRichMessageDraft` → `sendMessageDraft` → plain `editMessageText` 폴백으로 라이브 갱신하고, 완료 시 `sendRichMessage`로 Rich Markdown 확정(일반 응답 하단 버튼 없음). 취소된 job은 최종 메시지를 보내지 않음.
  - `src/telegram.rs`: `callback_query`(`new_session`/`cancel:<job_id>`) 호환 처리, `stopped_message_generation`(실행 중 job 취소), `setMyCommands` 등록.
  - 검증: `cargo test` 전체 통과(mock Telegram에서 Rich 최종 메시지·드래프트 partial·버튼·콜백·중지 취소 확인), `cargo build --release` 통과.
- reasoning effort 기본 high(2026-12-29): OpenCode 전역 build/plan agent를 `opencode-go/deepseek-v4.1-flash#high`로 설정하고, harness-service Telegram ACP는 `HARNESS_TELEGRAM_EFFORT`(기본 `high`)를 `session/set_config_option` `configId=effort`로 전달하도록 추가(`executors.rs`). `tests/telegram_acp.rs`에서 effort=high 설정 호출 확인.

## 2026-12-30 — Vault lint / graph quality / note write-back (P0/P1/P2)

- P0: 주간 vault lint job (`POST /v1/vault/lint`), UpNote/openkb refresh scheduler + freshness kv, tag/relation schema validation, 승인 기반 note write-back 초안/approve/reject API.
- P1: graph-aware recall(`documents` + 1-hop links/pending refs), long-context vault analyze job(`POST /v1/vault/analyze`), openkb `pending_reference` forward-link 저장.
- P2: UpNote 경계/로컬 mirror runbook 문서화, `/v1/overview.vault` + dashboard Vault 카드, 승격 rule/skill과 note draft 연결(related_to).
- 검증: `cargo test` 전체 통과, openkb `cargo test memory_blocks::doc_graph` 통과.

## 2026-12-30 — Hermes 1.1 improvements (items 1-6)
- Baseline: `71ad4c63bda6bbf101c915548f4b983399c79903`
- [x] Collector/loader ownership in harness-service
- [x] Per-tool allow/ask/deny policy
- [x] Durable resumable jobs/outage retry
- [x] Background compaction and recall cache
- [x] Plugin SDK boundary + offline TestHost
- [x] Skill registry validation/revocation
- [x] Full verification

## 2026-12-30 — Hermes Agent 1.1 대응 6개 항목

- baseline_revision: `71ad4c63bda6bbf101c915548f4b983399c79903` (worktree `feat/hermes-1-1-improvements`)
- [x] collector/loader/skills 경계를 harness-service로 이동, openkb 표면 폐기
- [x] per-tool allow/ask/deny 정책(`/v1/policy`)
- [x] durable job attempts/backoff/restart resume
- [x] recall TTL cache + maintenance purge/compact
- [x] plugin manifest/events + TestHost
- [x] skill registry validation/quarantine/revocation
- 검증: harness worktree `cargo test` 전체 통과(94 lib + integration), openkb worktree `cargo test` 전체 통과(732 lib, 1 ignored)
- 변경은 worktree 브랜치에 있으며 사용자 명시 요청 전까지 커밋/푸시하지 않음.

## 2026-12-30 — Modulator-inspired improvements 1-7
- Baseline: `89d90bf`
- [x] 1 rule pack schema/trust/evaluate
- [x] 2 silent trial lifecycle
- [x] 3 isolated verification stage
- [x] 4 adapter capability contract
- [x] 5 failure mining/draft pipeline
- [x] 6 trial registry
- [x] 7 output offload/compaction
- [x] verification + docs

## 2026-12-30 — Deferred security hardening
- Baseline: `7cf772c`
- [x] bind/auth guard + workspace default deny
- [x] ACP permission auto-allow 제거
- [x] openkb HTTP auth/CORS
- [x] TS event queue permissions
- [x] verification + deploy

## 2026-12-31 — Collector -> Scheduler -> openkb sync
- Baseline: `10a7689`
- [x] openkb /vfs/sync endpoint + in-memory reload
- [x] harness scheduler collector refresh + sync
- [x] tests/docs/deploy

## 2027-01-02 — Self-improvement false-positive fix

- [x] OpenCode plugin error detection quality gate + tests
- [x] Harness rule sanitization/generalization gate + AGENTS rewrite on apply
- [x] Scheduler startup first-run delay and last_run metric
- [x] Full test run / deployment


## 2027-01-02/03 — Retrieval & self-improvement loop completeness (P0/P1/P2)

- baseline_revision: harness `ca023b5` (branch `feat/retrieval-loop-completeness`), openkb `ebede03` (branch `feat/retrieval-completeness`); 기존 미커밋 변경(`docs/lessons.md`, openkb `.DS_Store`) 보존, 커밋/푸시 없음.
- [x] openkb P0: rerank top-20 밖/부분 응답 후보 보존, FileWatcher 증분 동기화 + VFS content hash(same-second edit 감지)
- [x] openkb P1: query-aware memory recall(`--query`), graph archived/project 필터, 부분 semantic 벡터, embedding 차원 doctor/health 진단, FTS5 escaping, 장문 문서 chunk 임베딩
- [x] harness P0: `before_task` recall 주입 + 전달/사용 관측, ACP per-tool 정책(기본 auto-allow 제거), refuted/expired rule·skill 미배포 및 제거, marker escape
- [x] harness P1: query-aware recall + openkb 부분 TTL 캐시(라이브 context/packet 매번 재계산), link/context/packet 예산, link 관련도 순서, 사용 기반 auto-verify/expiry, contradiction 루프 수정, 독립 reviewer/엄격 verdict/timeout/rollback/검증실패 분리
- [x] harness P2: scheduler `auto_improve` 존중 + `interval=0` 유지보수, mining/trials 연결, skills revocation/검증 필터, rulepack digest 재검증, workspace 기본 allowlist 축소, `/dashboard` 인증/상수시간 토큰 비교
- 검증: harness `cargo test` 전 스위트 통과(lib 114 + integration), `cargo build --release` 통과, adapter `node --test` 7 passed; openkb `cargo test` 692 passed / 0 failed / 1 ignored.
- 남은 한계: ACP mid-run `ask`는 사전 승인 없는 job에서 tool 취소(fail-closed), graph link traverse의 project 전달 미연결, vault 문서 project 부분문자열 매칭, openkb watcher 대형 트리 비용, 실행 중 daemon 재시작 전 구 바이너리 사용.

## 2027-01-03 — Harness graph 개선

- [x] openkb `memory traverse --json`이 edge `relation`을 반환(`traverse_detailed_with_project`, 기존 API 유지)
- [x] harness recall graph expansion이 project 스코프(명시 project 우선, 없으면 recalled 블록 project)와 전역 블록 정책을 적용
- [x] recall `links`에 relation 포함, 중복/자기 링크 제거, source별 상한 유지
- [x] `harness_traverse` MCP에 `project` 인자, relation trim, depth 1..8 제한, `count` 응답 추가
- [x] MemoryOpenKb scoped traversal이 project/archived 필터와 relation을 반영
- 검증: harness `cargo test` 전체 통과(lib 115 + integration), openkb `cargo test` 692 passed / 1 ignored.

## 2027-01-03 — 전체 연결성 감사 및 세션 recall 귀속

- [x] `/v1/recall`·MCP·OpenCode plugin `session_id`/query 전달, `session:{id}` 배달 라벨 병합·중복 제거, `session-end` 사용 성공/실패 반영
- [x] `session-recall` 플러그인이 `session_start`→`before_task` 순차 호출, task query와 sessionID 전달(외부 플러그인 동기화)
- [x] scheduler에서 `quarantine_invalid`를 `sync_claude_skills`보다 먼저 실행
- [x] 미사용 `promotion_usage_delivered` 제거, 회귀 테스트 추가
- 검증: harness `cargo test` 전 스위트 통과(lib 115 + integration), adapter `node --test` 8 passed, `git diff --check` clean.
- 남은 한계: 실제 세션 훅 플러그인은 아직 `/v1/hooks`를 직접 호출하지 않음, trials 변형 할당은 job 옵션 수동 지정, vault project 부분문자열 매칭, openkb watcher 전체 sync 비용, 실행 중 daemon 재시작 필요.

## 2027-01-03 — 남은 연결성 과제 후속

- [x] OpenCode plugin `/v1/hooks` 연결: `session-recall` start 규칙 주입 + `session-rule-tool`의 `tool_call` refuse 차단, TS 클라이언트 `hooks()` 및 테스트, 미등록 adapter 404 폴백·runbook 등록 절차
- [x] trials 자동 variant 배정: `options.trial_id`만으로 least-sampled variant·실험 model 자동 채움, 비-running/미등록 variant 거부, API e2e에서 자동 run 기록 확인
- [x] vault `recall_documents` 프로젝트 경계 매칭(부분문자열 오매칭 제거)과 회귀 테스트
- [x] openkb watcher 비용은 운영 한계로 문서화(변경 감지 시 debounce 후 incremental sync, search-root 축소 권장)
- [x] runbook의 구 workspace/ACP 설명 최신화
- 검증: harness `cargo test` 전 스위트 통과(lib 116 + integration), `cargo build --release` 통과, adapter `node --test` 9 passed, plugin 3개 파일 `bun build` transpile 통과, `git diff --check` clean.

## 2027-01-03 — Claude Code / Codex hook 통합

- [x] `integrations/hooks/harness_hook.py` stdlib 어댑터 추가: Claude/Codex의 `session_start`·`user_prompt_submit`·`pre_tool_use`·`post_tool_use`·`session_end` 처리
- [x] 세션 시작 이벤트 1회 전송, recall(`session_id`/task query 포함)로 전달·사용 귀속, `HARNESS_RECALL_INJECT=1`일 때만 컨텍스트 주입
- [x] `pre_tool_use`에서 `/v1/hooks` `tool_call` 평가 후 `refuse`면 Claude/Codex 공통 `permissionDecision: deny` 반환, `user_prompt_submit`의 `start` refuse는 prompt block
- [x] `post_tool_use` 도구 이벤트 기록, `session_end` 비용/도구/성공 여부 전송 및 상태 정리, 서비스 장애 시 fail-open(exit 0)
- [x] 테스트 `integrations/hooks/test_harness_hook.py` 4개 추가, README 작성
- [x] 로컬 설치 및 설정 연결: `~/.config/harness-service/hooks/harness_hook.py`, `~/.claude/settings.json`, `~/.codex/hooks.json`, `~/.codex/config.toml` trust hash, 기존 Claude plugin `session-start.sh` 중복 recall 비활성화
- [x] adapter 등록: `claude`, `codex`, `opencode`(tell/refuse_call) 및 `/v1/hooks` 200 확인
- 검증: `python3 -m unittest integrations/hooks/test_harness_hook.py -v` 4 passed; 실제 서비스 대상 Claude/Codex `pre_tool_use` exit 0; `codex mcp get harness-service`/`codex mcp list`로 config 파싱 확인.
- 남은 한계: Claude/Codex 앱 내부 실제 세션 E2E는 앱 재시작 후 확인 필요, recall 주입은 `HARNESS_RECALL_INJECT=1` opt-in, trust hash는 Codex 0.180 정규화 규칙으로 계산(버전 업 시 재확인 필요).
