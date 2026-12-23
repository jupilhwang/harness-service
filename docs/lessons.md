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
