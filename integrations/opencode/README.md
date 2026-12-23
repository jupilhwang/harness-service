# OpenCode adapter

`harness-service-client.ts` is the thin client for OpenCode (and other hook-based clients).

- Disabled by default: only active when `HARNESS_SERVICE_URL` is set.
- `sendEvents()` posts `POST /v1/events`. On network/HTTP failure it buffers events to
  `HARNESS_EVENT_BUFFER` (default `~/.cache/harness-service/event-queue.json`, max 1000)
  and retries them idempotently on the next call/flush.
- Mapping helpers: `toolErrorEvent`, `correctionEvent`, `sessionStartEvent`,
  `toolCallEvent`, `sessionEndEvent`.

## Wiring in hooks

```ts
import {
  HarnessServiceClient,
  configured,
  optionsFromEnv,
  toolErrorEvent,
} from "./harness-service-client.ts";

const client = configured() ? new HarnessServiceClient(optionsFromEnv()!) : null;

// tool error hook
if (client) {
  await client.sendEvents([
    toolErrorEvent({ sessionId, tool, target, error }),
  ]);
}

// session start / tool call / session end
// sessionStartEvent(sessionId, firstPrompt)
// toolCallEvent(sessionId, tool, success, error)
// sessionEndEvent(sessionId, costMs)
```

Keep the legacy openkb embedded path while `HARNESS_SERVICE_URL` is unset; after
parallel verification, remove the direct `memory improve` calls.

## Test

```bash
node --test integrations/opencode/harness-service-client.test.ts
```
