import assert from "node:assert/strict";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { wrapSkyFetch } from "../omp-sky-cache.mjs";

const base = "http://127.0.0.1:8080/v1";
const model = "example-model";
const user = { role: "user", content: "Review this source." };
const call = { type: "function_call", name: "sky_policy" };
const result = { type: "function_call_output", output: "scope" };

function fixture(chunks) {
  let sent;
  let completed = true;
  let responseHint = "provider-hint";
  const fetch = wrapSkyFetch(async (url, init) => {
    sent = { headers: new Headers(init.headers), body: JSON.parse(init.body) };
    const type = completed ? "response.completed" : "response.failed";
    const status = completed ? "completed" : "failed";
    const event = JSON.stringify({ type, response: { status } });
    const wire = chunks ? new ReadableStream({
      start(controller) {
        for (const chunk of chunks) controller.enqueue(new TextEncoder().encode(chunk));
        controller.close();
      }
    }) : `data: ${event}\n\n`;
    return new Response(wire, {
      headers: { "content-type": "text/event-stream", ...(responseHint && { "x-codex-turn-state": responseHint }) }
    });
  }, base, model);
  return {
    setResponseHint(hint) { responseHint = hint; },
    setFailed() { completed = false; },
    async send(input, overrides = {}, headers = {}, url = base + "/responses") {
      const body = { model, input, tools: [{ name: "sky_policy" }], stream: true, prompt_cache_key: "thread", ...overrides };
      const response = await fetch(url, {
        method: "POST",
        headers: { authorization: "Bearer fixture", session_id: "thread", ...headers },
        body: JSON.stringify(body)
      });
      await response.text();
      await setImmediate();
      return sent;
    }
  };
}

test("shares a scope and echoes the returned hint on an appended tool turn", async () => {
  const f = fixture();
  const first = await f.send([user]);
  const key = first.body.prompt_cache_key;
  assert.notEqual(key, "thread");
  assert.equal(first.headers.get("session_id"), key);
  assert(!first.headers.has("x-codex-turn-state"));
  const next = await f.send([user, call, result]);
  assert.equal(next.body.prompt_cache_key, key);
  assert.equal(next.headers.get("x-codex-turn-state"), "provider-hint");
});

test("retains the first hint across completed tool calls and expires it on a new user turn", async () => {
  const f = fixture();
  await f.send([user]);
  f.setResponseHint(null);
  await f.send([user, call]);
  f.setResponseHint("different-hint");
  const third = await f.send([user, call, result]);
  assert.equal(third.headers.get("x-codex-turn-state"), "provider-hint");
  const fourth = await f.send([user, call, result, call]);
  assert.equal(fourth.headers.get("x-codex-turn-state"), "provider-hint");
  const newTurn = await f.send([user, call, result, call, { role: "user", content: "Next" }]);
  assert(!newTurn.headers.has("x-codex-turn-state"));
});

test("isolates credentials and suppresses stale routing state", async () => {
  const f = fixture();
  const first = await f.send([user]);
  const other = await f.send([user, call], {}, { authorization: "Bearer separate" });
  assert.notEqual(first.body.prompt_cache_key, other.body.prompt_cache_key);
  assert(!other.headers.has("x-codex-turn-state"));
  const newTurn = await f.send([user, { role: "user", content: "Next task" }]);
  assert(!newTurn.headers.has("x-codex-turn-state"));
  f.setFailed();
  await f.send([user]);
  const afterFailure = await f.send([user, call]);
  assert(!afterFailure.headers.has("x-codex-turn-state"));
});

test("passes through other routes, models, explicit continuations and caller hints", async () => {
  const f = fixture();
  for (const overrides of [{ tools: [] }, { model: "another" }, { store: true }, { background: true },
    { previous_response_id: "id" }, { conversation: "id" }, { input: [{ type: "item_reference", id: "history" }] }]) {
    const sent = await f.send([user], overrides);
    assert.equal(sent.body.prompt_cache_key, "thread");
  }
  const explicit = await f.send([user], {}, { "x-codex-turn-state": "client-state" });
  assert.equal(explicit.headers.get("x-codex-turn-state"), "client-state");
  assert.equal(explicit.body.prompt_cache_key, "thread");
  const otherRoute = await f.send([user], {}, {}, base + "/chat/completions");
  assert.equal(otherRoute.body.prompt_cache_key, "thread");
  assert.throws(() => wrapSkyFetch(fetch, "https://example.org/v1", model));
});

test("keeps the cache key when the adapter restarts without restoring a turn hint", async () => {
  const prior = await fixture().send([user]);
  const resumed = await fixture().send([user, call, result]);
  assert.match(resumed.body.prompt_cache_key, /^[a-f0-9]{8}-[a-f0-9]{4}-5[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/);
  assert.equal(resumed.body.prompt_cache_key, prior.body.prompt_cache_key);
  assert.equal(resumed.headers.get("session_id"), prior.headers.get("session_id"));
  assert(!resumed.headers.has("x-codex-turn-state"));
});

test("honors distinct caller cache keys within one harness session", async () => {
  const f = fixture();
  const a = await f.send([user], { prompt_cache_key: "project-a" });
  const b = await f.send([user, call], { prompt_cache_key: "project-b" });
  assert.notEqual(a.body.prompt_cache_key, b.body.prompt_cache_key);
  assert(!b.headers.has("x-codex-turn-state"));
});

test("evicting a session drops the hint but preserves its cache key", async () => {
  const f = fixture();
  const first = await f.send([user]);
  for (let i = 0; i < 64; i++) await f.send([user], {}, { session_id: "other-" + i });
  const resumed = await f.send([user, call]);
  assert.equal(resumed.body.prompt_cache_key, first.body.prompt_cache_key);
  assert(!resumed.headers.has("x-codex-turn-state"));
});

test("passes unsafe numeric literals through byte-for-byte", async () => {
  const fetch = wrapSkyFetch(async (_url, init) => ({ ...init, headers: new Headers() }), base, model);
  for (const number of ["9007199254740993", "-9007199254740993", "1e400", "9007199254740991"]) {
    const body = JSON.stringify({ model, input: [user], tools: [{ parameters: { enum: ["id"] } }],
      stream: true, prompt_cache_key: "thread" }).replace('"id"', number);
    const sent = await fetch(base + "/responses", {
      method: "POST", headers: { authorization: "Bearer fixture" }, body
    });
    if (number === "9007199254740991") {
      assert.notEqual(sent.body, body);
      assert.equal(JSON.parse(sent.body).tools[0].parameters.enum[0], Number.MAX_SAFE_INTEGER);
    } else {
      assert.equal(sent.body, body);
    }
  }
});

test("only reuses a tool turn hint with unchanged reasoning settings", async () => {
  for (const [before, after, reuse] of [["low", "low", true], ["low", "high", false],
    [undefined, "low", false], ["high", undefined, false]]) {
    const f = fixture();
    await f.send([user], before ? { reasoning: { effort: before } } : {});
    const next = await f.send([user, call], after ? { reasoning: { effort: after } } : {});
    assert.equal(next.headers.has("x-codex-turn-state"), reuse);
  }
});

test("uses complete SSE events across lines, CRLF boundaries and chunks", async () => {
  const start = 'data: {"type":"response.completed",';
  const end = '"response":{"status":"completed"}}';
  for (const [parts, reuse] of [
    [[start + "\n", ": comment\n", "data: " + end + "\n\n"], true],
    [[start + "\r", "\ndata: " + end + "\r", "\n\r", "\n"], true],
    [[start + "\rdata:" + end + "\r\r"], true],
    [[start + end + "\n"], false],
    [[start + end + "\r", "\n"], false],
    [[start + end + "\ndata: extra\n\n"], false],
    [['data: {"type":"response.failed"}\n\n', start + end + "\n\n"], false],
  ]) {
    const f = fixture(parts);
    await f.send([user]);
    const next = await f.send([user, call]);
    assert.equal(next.headers.has("x-codex-turn-state"), reuse, JSON.stringify(parts));
  }
});
