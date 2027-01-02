/**
 * Thin OpenCode/Claude/Codex adapter client for harness-service.
 *
 * Enabled only when HARNESS_SERVICE_URL is set. Events are posted to
 * POST /v1/events and buffered to disk when the service is unavailable;
 * the next call flushes them in order (idempotent by event_id).
 */
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { homedir } from "node:os";
import { randomUUID } from "node:crypto";

export interface HarnessEvent {
  event_id: string;
  type: string;
  session_id?: string;
  task_signature?: string;
  prompt?: string;
  content?: string;
  tool?: string;
  target?: string;
  error?: string;
  fingerprint?: string;
  success?: boolean;
  cost_ms?: number;
  tools?: string[];
  workspace?: string;
}

export interface ClientOptions {
  baseUrl: string;
  token?: string;
  bufferPath?: string;
  maxBuffer?: number;
  fetchImpl?: typeof fetch;
}

export function configured(env: NodeJS.ProcessEnv = process.env): boolean {
  return Boolean((env.HARNESS_SERVICE_URL ?? "").trim());
}

export function optionsFromEnv(env: NodeJS.ProcessEnv = process.env): ClientOptions | null {
  const baseUrl = (env.HARNESS_SERVICE_URL ?? "").trim().replace(/\/+$/, "");
  if (!baseUrl) return null;
  const bufferPath =
    env.HARNESS_EVENT_BUFFER?.trim() ||
    join(env.HOME || homedir(), ".cache", "harness-service", "event-queue.json");
  return { baseUrl, token: env.HARNESS_API_TOKEN?.trim() || undefined, bufferPath };
}

export function newEventId(prefix = "evt"): string {
  return `${prefix}_${Date.now()}_${randomUUID().slice(0, 8)}`;
}

export function normalizeTaskSignature(text: string): string {
  return text
    .trim()
    .toLowerCase()
    .replace(/\s+/g, " ")
    .replace(/^[\s"'`]+|[\s"'`.!?]+$/g, "")
    .slice(0, 160);
}

const MAX_EVENT_TEXT = 4000;

function clampText(value: string | undefined, max: number): string | undefined {
  if (typeof value !== "string" || value.length <= max) return value;
  return value.slice(0, max);
}

function sanitizeEvent(event: HarnessEvent): HarnessEvent {
  return {
    ...event,
    workspace: event.workspace || process.cwd(),
    prompt: clampText(event.prompt, MAX_EVENT_TEXT),
    content: clampText(event.content, MAX_EVENT_TEXT),
    error: clampText(event.error, MAX_EVENT_TEXT),
    target: clampText(event.target, 500),
    task_signature: clampText(event.task_signature, 200),
  };
}

export function toolErrorEvent(input: {
  sessionId?: string;
  tool: string;
  target?: string;
  error: string;
  eventId?: string;
}): HarnessEvent {
  return {
    event_id: input.eventId ?? newEventId("err"),
    type: "tool-error",
    session_id: input.sessionId,
    tool: input.tool,
    target: input.target ?? "",
    error: input.error,
  };
}

export function correctionEvent(content: string, sessionId?: string): HarnessEvent {
  return {
    event_id: newEventId("cor"),
    type: "user-correction",
    session_id: sessionId,
    content,
  };
}

export function sessionStartEvent(sessionId: string, firstPrompt: string): HarnessEvent {
  return {
    event_id: newEventId("start"),
    type: "session-start",
    session_id: sessionId,
    task_signature: normalizeTaskSignature(firstPrompt),
  };
}

export function toolCallEvent(
  sessionId: string,
  tool: string,
  success: boolean,
  error?: string,
): HarnessEvent {
  return {
    event_id: newEventId("call"),
    type: "tool-call",
    session_id: sessionId,
    tool,
    success,
    error,
  };
}

export function sessionEndEvent(sessionId: string, costMs = 0): HarnessEvent {
  return {
    event_id: newEventId("end"),
    type: "session-end",
    session_id: sessionId,
    cost_ms: costMs,
  };
}

export class HarnessServiceClient {
  private readonly baseUrl: string;
  private readonly token?: string;
  private readonly bufferPath: string;
  private readonly maxBuffer: number;
  private readonly fetchImpl: typeof fetch;

  constructor(opts: ClientOptions) {
    this.baseUrl = opts.baseUrl.replace(/\/+$/, "");
    this.token = opts.token;
    this.bufferPath =
      opts.bufferPath || join(homedir(), ".cache", "harness-service", "event-queue.json");
    this.maxBuffer = opts.maxBuffer ?? 1000;
    this.fetchImpl = opts.fetchImpl ?? fetch;
  }

  private headers(): Record<string, string> {
    const headers: Record<string, string> = { "content-type": "application/json" };
    if (this.token) headers.authorization = `Bearer ${this.token}`;
    return headers;
  }

  private withQueueLock<T>(fn: () => T): T {
    const queueDir = dirname(this.bufferPath);
    mkdirSync(queueDir, { recursive: true, mode: 0o700 });
    try { chmodSync(queueDir, 0o700); } catch {}
    const lockPath = `${this.bufferPath}.lock`;
    const wait = new Int32Array(new SharedArrayBuffer(4));
    const deadline = Date.now() + 5000;
    for (;;) {
      try {
        mkdirSync(lockPath, { mode: 0o700 });
        break;
      } catch (err) {
        if ((err as NodeJS.ErrnoException).code !== "EEXIST") throw err;
        try {
          if (Date.now() - statSync(lockPath).mtimeMs > 10_000) {
            rmSync(lockPath, { recursive: true, force: true });
            continue;
          }
        } catch {}
        if (Date.now() >= deadline) {
          throw new Error(`timed out waiting for event queue lock: ${lockPath}`);
        }
        Atomics.wait(wait, 0, 0, 10);
      }
    }
    try {
      return fn();
    } finally {
      rmSync(lockPath, { recursive: true, force: true });
    }
  }

  private readQueueUnlocked(): HarnessEvent[] {
    try {
      const raw = JSON.parse(readFileSync(this.bufferPath, "utf8"));
      if (Array.isArray(raw)) return raw as HarnessEvent[];
      const quarantine = `${this.bufferPath}.corrupt-${Date.now()}`;
      try { renameSync(this.bufferPath, quarantine); } catch {}
      return [];
    } catch (err) {
      if (existsSync(this.bufferPath)) {
        const quarantine = `${this.bufferPath}.corrupt-${Date.now()}`;
        try { renameSync(this.bufferPath, quarantine); } catch {}
      }
      return [];
    }
  }

  private writeQueueUnlocked(events: HarnessEvent[]): void {
    const queueDir = dirname(this.bufferPath);
    mkdirSync(queueDir, { recursive: true, mode: 0o700 });
    const tmp = `${this.bufferPath}.${process.pid}.${randomUUID()}.tmp`;
    writeFileSync(tmp, JSON.stringify(events), { mode: 0o600 });
    renameSync(tmp, this.bufferPath);
    try { chmodSync(this.bufferPath, 0o600); } catch {}
  }

  private readQueue(): HarnessEvent[] {
    return this.withQueueLock(() => this.readQueueUnlocked());
  }

  private updateQueue(fn: (events: HarnessEvent[]) => HarnessEvent[]): HarnessEvent[] {
    return this.withQueueLock(() => {
      const next = fn(this.readQueueUnlocked());
      this.writeQueueUnlocked(next);
      return next;
    });
  }

  private removeDelivered(delivered: HarnessEvent[]): number {
    const ids = new Set(delivered.map((e) => e.event_id));
    const next = this.updateQueue((current) => current.filter((e) => !ids.has(e.event_id)));
    return next.length;
  }

  private batches(events: HarnessEvent[]): HarnessEvent[][] {
    const batches: HarnessEvent[][] = [];
    let current: HarnessEvent[] = [];
    let bytes = 2;
    for (const event of events) {
      const size = Buffer.byteLength(JSON.stringify(event)) + 1;
      if (current.length > 0 && (current.length >= 100 || bytes + size > 200_000)) {
        batches.push(current);
        current = [];
        bytes = 2;
      }
      current.push(event);
      bytes += size;
    }
    if (current.length > 0) batches.push(current);
    return batches;
  }

  private enqueue(events: HarnessEvent[]): number {
    const kept = this.updateQueue((current) => {
      const merged = [...current, ...events];
      return merged.slice(Math.max(0, merged.length - this.maxBuffer));
    });
    return kept.length;
  }

  private async tryPost(
    batch: HarnessEvent[],
  ): Promise<{ ok: boolean; processed?: number }> {
    try {
      const resp = await this.fetchImpl(`${this.baseUrl}/v1/events`, {
        method: "POST",
        headers: this.headers(),
        body: JSON.stringify({ events: batch }),
        signal: AbortSignal.timeout(10000),
      });
      if (!resp.ok) return { ok: false };
      const body = (await resp.json().catch(() => ({}))) as { processed?: number };
      return { ok: true, processed: body.processed };
    } catch {
      return { ok: false };
    }
  }

  /** Deliver a batch; on failure buffer for retry. Returns delivered=false when buffered. */
  async sendEvents(
    events: HarnessEvent[],
  ): Promise<{ delivered: boolean; buffered: number; processed?: number }> {
    if (events.length === 0) {
      return { delivered: true, buffered: this.readQueue().length };
    }
    const sanitized = events.map(sanitizeEvent);
    const pending = this.updateQueue((current) => {
      const merged = [...current.map(sanitizeEvent), ...sanitized];
      return merged.slice(Math.max(0, merged.length - this.maxBuffer));
    });
    const batches = this.batches(pending);
    const delivered: HarnessEvent[] = [];
    let processed: number | undefined;
    for (const batch of batches) {
      const result = await this.tryPost(batch);
      if (!result.ok) {
        const remaining = this.removeDelivered(delivered);
        return {
          delivered: delivered.length > 0,
          buffered: remaining,
          processed,
        };
      }
      delivered.push(...batch);
      processed = result.processed;
    }
    this.removeDelivered(delivered);
    return { delivered: true, buffered: 0, processed };
  }

  async flush(): Promise<number> {
    const pending = this.readQueue().map(sanitizeEvent);
    if (pending.length === 0) return 0;
    const batches = this.batches(pending);
    const delivered: HarnessEvent[] = [];
    for (const batch of batches) {
      const result = await this.tryPost(batch);
      if (!result.ok) {
        return this.removeDelivered(delivered);
      }
      delivered.push(...batch);
    }
    this.removeDelivered(delivered);
    return 0;
  }

  async getStatus(): Promise<unknown> {
    const resp = await this.fetchImpl(`${this.baseUrl}/v1/status`, {
      headers: this.headers(),
      signal: AbortSignal.timeout(10000),
    });
    if (!resp.ok) throw new Error(`status failed: ${resp.status}`);
    return resp.json();
  }

  async recall(
    trigger: "session_start" | "before_task" | "before_delegate" | "on_failure",
    project?: string,
    taskQuery?: string,
    sessionId?: string,
  ) {
    const query = new URLSearchParams({ trigger });
    if (project) query.set("project", project);
    if (taskQuery) query.set("query", taskQuery);
    if (sessionId) query.set("session_id", sessionId);
    const resp = await this.fetchImpl(`${this.baseUrl}/v1/recall?${query.toString()}`, {
      headers: this.headers(),
      signal: AbortSignal.timeout(10000),
    });
    if (!resp.ok) throw new Error(`recall failed: ${resp.status}`);
    return resp.json();
  }

  async hooks(
    adapterId: string,
    input: {
      event: "start" | "tool_call" | "tool_result" | "finish";
      role?: string;
      tool?: string;
      action?: string;
      facts?: Record<string, boolean>;
    },
    mode?: "silent" | "active",
    outcome?: string,
  ): Promise<unknown> {
    const body: Record<string, unknown> = { adapter_id: adapterId, ...input };
    if (mode) body.mode = mode;
    if (outcome) body.outcome = outcome;
    const resp = await this.fetchImpl(`${this.baseUrl}/v1/hooks`, {
      method: "POST",
      headers: this.headers(),
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(10000),
    });
    if (!resp.ok) throw new Error(`hooks failed: ${resp.status}`);
    return resp.json();
  }

  async improve(apply = false): Promise<unknown> {
    const resp = await this.fetchImpl(`${this.baseUrl}/v1/improve`, {
      method: "POST",
      headers: this.headers(),
      body: JSON.stringify({ apply }),
      signal: AbortSignal.timeout(10000),
    });
    if (!resp.ok) throw new Error(`improve failed: ${resp.status}`);
    return resp.json();
  }

  async listReviews(filter: "all" | "pending" | "due" = "pending"): Promise<unknown> {
    const resp = await this.fetchImpl(`${this.baseUrl}/v1/reviews?filter=${filter}`, {
      headers: this.headers(),
    });
    if (!resp.ok) throw new Error(`reviews failed: ${resp.status}`);
    return resp.json();
  }
}

/**
 * Resolve a client from env, or from the local activation flag
 * `~/.config/harness-service/enabled` (used by the OpenCode plugin so no
 * shell profile edit is required). Returns null when disabled.
 */
export function getServiceClient(env: NodeJS.ProcessEnv = process.env): HarnessServiceClient | null {
  const fromEnv = optionsFromEnv(env);
  if (fromEnv) return new HarnessServiceClient(fromEnv);
  const home = env.HOME || homedir();
  const enabledFlag = join(home, ".config", "harness-service", "enabled");
  try {
    if (!existsSync(enabledFlag)) return null;
  } catch {
    return null;
  }
  let token: string | undefined;
  try {
    token = readFileSync(join(home, ".config", "harness-service", "token"), "utf8").trim() || undefined;
  } catch {
    token = undefined;
  }
  const baseUrl =
    (env.HARNESS_SERVICE_URL ?? "").trim() || "http://127.0.0.1:7788";
  return new HarnessServiceClient({ baseUrl, token });
}
