# Lessons

## 2026-12-23 — 설계 문서를 실제 구현과 대조하지 않음

- 실수: `docs/plan.md`의 가정(모든 자동 생성 규칙의 `verify_by` 존재, 세션 hook의 `improve` 호출만 교체하면 임베디드 경로 제거, 주간 `improve`만 서비스로 이관)이 실제 `openkb` 구현·launchd·plugin hook과 어긋났다.
- 규칙: 설계를 확인/수정할 때 실제 코드, 스케줄러, 플러그인 구현을 항목별로 대조하고 근거 경로를 함께 남긴다.

## 2026-12-23 — 클라이언트 경계(openkb 직결)와 recall 스코프 누락

- 실수: OpenCode에 openkb MCP를 직접 등록해 클라이언트가 서비스 경계를 우회했고, harness-service 이벤트가 project/workspace를 저장하지 않아 recall에 타 프로젝트 메모리가 섞였다.
- 규칙: 클라이언트는 harness-service MCP/API만 등록·호출하고 openkb 도구는 서비스가 프록시한다. recall 응답은 project로 스코프하고, 프롬프트 자동 주입은 예산/기본 비활성화로 제한한다.

## 2026-12-23 — 대형 이벤트가 openkb CLI 인자/버퍼를 막아 재시도 루프 발생

- 실수: plugin이 컨텍스트가 섞인 16MB `user-correction` 이벤트를 그대로 전송하고, 서비스/클라이언트에 크기 상한이 없어 openkb CLI `E2BIG` → 502 → 이벤트 큐 33MB 누적 및 전체 배치 재시도 정체를 유발했다.
- 규칙: 이벤트 텍스트/저장 payload는 클라이언트와 서비스 양쪽에서 상한을 적용하고, 상태 버퍼는 크기 상한과 flush 경로를 테스트한다.

## 2026-12-29 — 문서/메모리 저장 경로 비대칭 및 openkb 바이너리 갱신 시 로컬 CLI 변경 누락

- 실수: openkb에서 문서는 벡터 검색만, 메모리는 그래프만 저장하는 비대칭 구조로 구현·문서화해 사용자 정정을 받았다. 또한 openkb 바이너리를 clean 커밋만으로 재빌드해 작업트리에 있던 미커밋 CLI 변경(`--related-to`, `memory traverse`)이 빠지면서 harness-service `openkb_e2e`가 실패했다.
- 규칙: 문서와 메모리 모두 검색용 벡터와 그래프 노드/엣지를 갖도록 통합 저장하고 테스트로 확인한다. openkb 바이너리를 교체할 때는 기존 설치본이 의존하는 로컬 변경 여부를 확인하고, 빌드 소스와 설치 바이너리의 CLI 플래그/테스트 호환성을 검증한 뒤 재시작한다.

## 2026-12-29 — 외부 사이트 업데이트 확인 시 접근 가능 여부 미확인

- 실수: 외부 사이트 업데이트 확인 요청에서 프로젝트 문서 기반 URL 목록과 공개/로그인/차단 상태를 먼저 분리하지 않고 추측으로 사이트를 특정할 수 있었다.
- 규칙: 프로젝트 문서에서 외부 URL/사이트 목록을 먼저 추출하고, 각 사이트의 공개 접근 결과(로그인 벽/403/없음)를 확인해 확인된 것과 확인 불가한 것을 분리 보고한다.

## 2026-12-30 — 임시 worktree 정리 누락

- 실수: clean 빌드용 임시 git worktree를 만든 뒤 작업 완료 후 제거하지 않아 사용자가 정리를 요청했다.
- 규칙: 임시 worktree는 작업 종료 시 `git worktree remove` + `git worktree prune`으로 정리하고 `git worktree list`로 잔여 여부를 확인한다.

## 2026-12-30 — openkb에 collector/loader 책임을 남긴 경계 혼재

- 실수: 수집(connector/ingestion)과 스킬 loader 같은 수집·적재 기능이 openkb 내부에 남아 있어, 저장·검색·recall 엔진이어야 할 openkb가 harness-service의 정책/소유권 경계를 넘었다.
- 규칙: 수집·적재·스킬 로딩 정책은 harness-service가 소유하고 openkb에는 저장·검색·recall 엔진만 둔다. 경계 변경 시 `docs/plan.md` 컴포넌트 책임 표와 실제 호출 경로를 대조하고, 필요한 개선은 Hermes Agent 1.1 릴리스의 durable/resume/compaction/plugin/permission 변경도 함께 검토한다.

## 2026-12-30 — 전체 저장소 cargo fmt --all로 무관한 파일까지 재포맷

- 실수: 정리 작업 중 `cargo fmt --all`을 실행해 작업과 무관한 기존 파일들까지 대량 재포맷 diff를 만들었다.
- 규칙: 수정한 파일에만 rustfmt를 실행하고, 커밋 전 `git diff --stat`/`git status`로 무관한 파일이 섞이지 않았는지 확인한다. 실수로 생긴 재포맷은 `git checkout -- <무관 파일>`로 되돌린 뒤 필요한 수정만 다시 적용한다.

## 2026-12-31 — 권한 부여 후 이전 실패 기록만으로 재확인

- 실수: macOS launchd/TCC 권한 오류를 사용자가 해결한 뒤에도 이전 실패 로그만 보고 남아 있는 문제로 단정할 수 있었다.
- 규칙: TCC/launchd 오류는 실제 launchd wrapper와 exec 바이너리 경로를 확인하고, 권한 부여 후 프로세스를 재시작해 실제 refresh 작업을 재실행한 새 결과로 검증한다.

## 2026-12-31 — 세션 열기 요청에 조회 결과만 출력

- 실수: 사용자가 기존 세션을 열어달라고 했을 때 DB에서 최신 메시지만 조회해 보여주고, 실제 세션 전환/오픈을 시도하지 않았다.
- 규칙: 세션 열기 요청은 가능한 UI/API/CLI 전환 경로를 먼저 시도하고, 에이전트 프로세스에서 UI 전환이 불가능하면 제약을 먼저 설명한 뒤 열기 명령을 제시한다.

## 2026-12-31 — macOS 대소문자 비구분 workspace 경로 혼동

- 실수: `/Users/jhwang/Works/test/crypto`처럼 대문자 경로로 작업 경로를 표기해 사용자가 실제 workspace가 `/Users/jhwang/works/test/crypto`임을 정정했다.
- 규칙: 작업 전 `pwd -P`/`git rev-parse --show-toplevel`로 canonical 경로를 확인하고, macOS 대소문자 비구분 파일시스템이어도 소문자 `works` 경로를 명령·보고에 사용한다.

## 2026-12-31 — 거래소 delisted 심볼 수집 실패 처리

- 실수: OKX 기준 TON fetch가 `instrument ID 51001`로 실패했을 때 대체 거래소 데이터와 저장 검증을 바로 체계화하지 않았다. Binance 응답 timestamp 형식을 문자열로 가정해 첫 수집이 잘못 저장되기도 했다.
- 규칙: 심볼 수집 실패 시 거래소 상품 목록으로 delisted 여부를 확인하고, Binance USD-M 등 대체 거래소 fallback을 사용하며 저장 전 bar 수·시간 범위·venue를 검증한다.

