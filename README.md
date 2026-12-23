# Harness Service

자기 개선(반복 실수 → 규칙, 반복 성공 → 스킬 초안)과 Telegram/원격 프롬프트 실행을 담당하는 로컬 서비스.

- 언어/런타임: Rust + axum + SQLite
- 기본 바인딩: `127.0.0.1:7788`
- 저장: 상태 DB(`HARNESS_STATE_DB`), memory block/recall은 openkb

## 빌드 및 테스트

```bash
cargo build --release
cargo test
node --test integrations/opencode/harness-service-client.test.ts
```

## 실행

```bash
HARNESS_API_TOKEN="$(openssl rand -hex 24)" cargo run --release -- serve
```

CLI:

```bash
HARNESS_BASE_URL=http://127.0.0.1:7788 HARNESS_API_TOKEN=... harness-service status
HARNESS_BASE_URL=http://127.0.0.1:7788 HARNESS_API_TOKEN=... harness-service improve --apply
HARNESS_BASE_URL=http://127.0.0.1:7788 HARNESS_API_TOKEN=... harness-service review --due
HARNESS_BASE_URL=http://127.0.0.1:7788 HARNESS_API_TOKEN=... harness-service doctor
```

자세한 설정, Telegram/LLM/OpenCode/Claude/compute-use 연동, 이관/복구 절차는 [docs/runbook.md](docs/runbook.md)를 본다.
