# OpenCode adapter client

Thin TypeScript client used by OpenCode hooks to talk to `harness-service` over loopback HTTP.

`harness-service-client.ts` is a **client library**, not a standalone OpenCode plugin entrypoint. OpenCode slim hooks already integrate it via `getServiceClient()` (for example `plugins/lib/hooks/session/session-self-improve.ts` in `~/.config/opencode`). Do not register this file itself in `plugins`.

## Activation

`getServiceClient()` returns a `HarnessServiceClient` when either is configured:

1. Environment: `HARNESS_SERVICE_URL` (optional `HARNESS_API_TOKEN`).
2. Flag file: `~/.config/harness-service/enabled` exists. It then defaults to `http://127.0.0.1:7788` and reads an optional bearer token from `~/.config/harness-service/token`.

The flag file is checked on each call, so creating or removing it does not require restarting OpenCode. Override `HARNESS_SERVICE_URL` or `HARNESS_WORKSPACE_ROOTS` only when non-default behavior is needed.

When `getServiceClient()` returns a client, the session self-improve hook sends events to harness-service and returns before its legacy `openkb memory improve` fallback. When no client is configured, that legacy fallback remains intact.

Session-start recall injection in `session-recall` is separate and opt-in via `HARNESS_RECALL_INJECT=1` (off by default).

## Library usage

```ts
import { getServiceClient, toolErrorEvent } from "./harness-service-client.ts";

const client = getServiceClient();
if (client) {
  await client.sendEvents([
    toolErrorEvent({
      eventId: crypto.randomUUID(),
      sessionId: "demo",
      tool: "bash",
      target: "npm test",
      error: "exit 1",
    }),
  ]);
}
```

`sendEvents` writes to `HARNESS_EVENT_BUFFER` (default `~/.cache/harness-service/event-queue.json`) when the service is unavailable and flushes on the next call.

## Verification

```sh
node --test integrations/opencode/harness-service-client.test.ts
```
