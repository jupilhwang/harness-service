import test from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  HarnessServiceClient,
  configured,
  getServiceClient,
  correctionEvent,
  normalizeTaskSignature,
  optionsFromEnv,
  sessionEndEvent,
  sessionStartEvent,
  toolCallEvent,
  toolErrorEvent,
} from "./harness-service-client.ts";

test("enabled only when HARNESS_SERVICE_URL is set", () => {
  assert.equal(configured({}), false);
  assert.equal(configured({ HARNESS_SERVICE_URL: "http://127.0.0.1:7788" }), true);
  const opts = optionsFromEnv({ HARNESS_SERVICE_URL: "http://127.0.0.1:7788/", HARNESS_API_TOKEN: "t" });
  assert.equal(opts?.baseUrl, "http://127.0.0.1:7788");
  assert.equal(opts?.token, "t");
});

test("maps hook inputs to service events", () => {
  const err = toolErrorEvent({ sessionId: "s1", tool: "bash", target: "build", error: "exit 1" });
  assert.equal(err.type, "tool-error");
  assert.equal(err.tool, "bash");
  assert.ok(err.event_id.startsWith("err_"));
  assert.equal(correctionEvent("use tabs", "s1").type, "user-correction");
  assert.equal(normalizeTaskSignature("  Fix   THE bug!! "), "fix the bug");
  assert.equal(sessionStartEvent("s1", "  Fix   THE bug!! ").task_signature, "fix the bug");
  assert.equal(toolCallEvent("s1", "bash", false, "boom").success, false);
  assert.equal(sessionEndEvent("s1", 12).cost_ms, 12);
});

test("recall sends task query and session attribution params", async () => {
  const seen: string[] = [];
  const fetchImpl = (async (url: string) => {
    seen.push(String(url));
    return new Response(JSON.stringify({ trigger: "before_task" }), { status: 200 });
  }) as unknown as typeof fetch;
  const client = new HarnessServiceClient({ baseUrl: "http://example.test", fetchImpl });
  await client.recall("before_task", "proj", "fix login bug", "s1");
  const url = new URL(seen[0]);
  assert.equal(url.pathname, "/v1/recall");
  assert.equal(url.searchParams.get("trigger"), "before_task");
  assert.equal(url.searchParams.get("project"), "proj");
  assert.equal(url.searchParams.get("query"), "fix login bug");
  assert.equal(url.searchParams.get("session_id"), "s1");
});

test("hooks posts adapter decision input to /v1/hooks", async () => {
  const seen: any[] = [];
  const fetchImpl = (async (url: string, init?: RequestInit) => {
    seen.push({ url, body: JSON.parse(String(init?.body)) });
    return new Response(JSON.stringify({ decision: "refuse", rendered: ["no rm"] }), { status: 200 });
  }) as unknown as typeof fetch;
  const client = new HarnessServiceClient({ baseUrl: "http://example.test", fetchImpl });
  const res: any = await client.hooks("opencode", {
    event: "tool_call",
    role: "build",
    tool: "bash",
    action: "rm -rf /",
    facts: {},
  });
  assert.equal(res.decision, "refuse");
  assert.equal(seen[0].url, "http://example.test/v1/hooks");
  assert.equal(seen[0].body.adapter_id, "opencode");
  assert.equal(seen[0].body.event, "tool_call");
  assert.equal(seen[0].body.tool, "bash");
});

test("delivers events and clears the buffer", async () => {
  const dir = mkdtempSync(join(tmpdir(), "harness-client-"));
  const seen: any[] = [];
  const fetchImpl = (async (url: string, init?: RequestInit) => {
    seen.push({ url, headers: init?.headers, body: JSON.parse(String(init?.body)) });
    return new Response(JSON.stringify({ processed: 1 }), { status: 200 });
  }) as unknown as typeof fetch;
  const client = new HarnessServiceClient({
    baseUrl: "http://example.test",
    token: "secret",
    bufferPath: join(dir, "queue.json"),
    fetchImpl,
  });
  const result = await client.sendEvents([toolErrorEvent({ tool: "bash", error: "exit 1" })]);
  assert.equal(result.delivered, true);
  assert.equal(seen.length, 1);
  assert.equal(seen[0].url, "http://example.test/v1/events");
  assert.equal(seen[0].headers.authorization, "Bearer secret");
  assert.equal(seen[0].body.events.length, 1);
  assert.deepEqual(JSON.parse(readFileSync(join(dir, "queue.json"), "utf8")), []);
});

test("buffers on outage and flushes idempotently on recovery", async () => {
  const dir = mkdtempSync(join(tmpdir(), "harness-client-"));
  const bufferPath = join(dir, "queue.json");
  let down = true;
  const deliveredBatches: any[][] = [];
  const fetchImpl = (async (_url: string, init?: RequestInit) => {
    if (down) throw new Error("unreachable");
    deliveredBatches.push(JSON.parse(String(init?.body)).events);
    return new Response(JSON.stringify({ processed: 2 }), { status: 200 });
  }) as unknown as typeof fetch;
  const client = new HarnessServiceClient({
    baseUrl: "http://example.test",
    bufferPath,
    maxBuffer: 10,
    fetchImpl,
  });
  const e1 = toolErrorEvent({ eventId: "e1", tool: "bash", error: "x" });
  const first = await client.sendEvents([e1]);
  assert.equal(first.delivered, false);
  assert.equal(first.buffered, 1);
  assert.equal(JSON.parse(readFileSync(bufferPath, "utf8"))[0].event_id, "e1");
  assert.equal(statSync(bufferPath).mode & 0o777, 0o600);
  assert.equal(statSync(dir).mode & 0o777, 0o700);

  // retry while still down keeps single copy (pending = queue + new)
  await client.sendEvents([toolErrorEvent({ eventId: "e2", tool: "bash", error: "y" })]);
  assert.equal(JSON.parse(readFileSync(bufferPath, "utf8")).length, 2);

  down = false;
  const flushed = await client.flush();
  assert.equal(flushed, 0);
  assert.equal(deliveredBatches[0].length, 2);
  assert.deepEqual(
    deliveredBatches[0].map((e) => e.event_id),
    ["e1", "e2"],
  );
  assert.deepEqual(JSON.parse(readFileSync(bufferPath, "utf8")), []);
});

test("buffer is capped at maxBuffer keeping newest events", async () => {
  const dir = mkdtempSync(join(tmpdir(), "harness-client-"));
  const bufferPath = join(dir, "queue.json");
  const fetchImpl = (async () => {
    throw new Error("down");
  }) as unknown as typeof fetch;
  const client = new HarnessServiceClient({
    baseUrl: "http://example.test",
    bufferPath,
    maxBuffer: 2,
    fetchImpl,
  });
  for (const id of ["a", "b", "c"]) {
    await client.sendEvents([toolErrorEvent({ eventId: id, tool: "bash", error: "x" })]);
  }
  assert.deepEqual(
    JSON.parse(readFileSync(bufferPath, "utf8")).map((e: any) => e.event_id),
    ["b", "c"],
  );
});

test("clamps oversized event text and stamps workspace", async () => {
  const dir = mkdtempSync(join(tmpdir(), "harness-client-"));
  const seen: any[] = [];
  const fetchImpl = (async (_url: string, init?: RequestInit) => {
    seen.push(JSON.parse(String(init?.body)));
    return new Response(JSON.stringify({ processed: 1 }), { status: 200 });
  }) as unknown as typeof fetch;
  const client = new HarnessServiceClient({
    baseUrl: "http://example.test",
    bufferPath: join(dir, "queue.json"),
    fetchImpl,
  });
  await client.sendEvents([
    { event_id: "e1", type: "user-correction", content: "x".repeat(100000), error: "y".repeat(100000) },
  ]);
  const event = seen[0].events[0];
  assert.equal(event.content.length, 4000);
  assert.equal(event.error.length, 4000);
  assert.ok(event.workspace);
});

test("getServiceClient activates via flag file or HARNESS_SERVICE_URL", () => {
  const dir = mkdtempSync(join(tmpdir(), "harness-flag-test-"));
  const homeEnv = { HOME: dir };
  assert.equal(getServiceClient(homeEnv), null);

  const flagDir = join(dir, ".config", "harness-service");
  mkdirSync(flagDir, { recursive: true });
  writeFileSync(join(flagDir, "enabled"), "");
  const byFlag = getServiceClient(homeEnv);
  assert.ok(byFlag);
  assert.equal((byFlag as any).baseUrl, "http://127.0.0.1:7788");

  const byEnv = getServiceClient({
    HARNESS_SERVICE_URL: "http://127.0.0.1:9999",
  });
  assert.ok(byEnv);
  assert.equal((byEnv as any).baseUrl, "http://127.0.0.1:9999");
});
