import { createHash, createHmac } from "node:crypto";

const hash = (value) => createHash("sha256").update(value).digest("hex");
const stateHeader = "x-codex-turn-state";
const maxSessions = 64;
const ttl = 5 * 60 * 1000;

// Name-based UUID in the RFC 9562 URL namespace. A credential-scoped name keeps
// the provider key stable across restarts without sharing caller identifiers.
const urlNamespace = Buffer.from("6ba7b8119dad11d180b400c04fd430c8", "hex");

function cacheSessionId(endpoint, auth, session, model, callerKey) {
  const name = createHmac("sha256", auth).update(JSON.stringify([session, model, callerKey])).digest("hex");
  const bytes = createHash("sha1").update(urlNamespace).update(endpoint + "#sky-cache/" + name).digest();
  bytes[6] = (bytes[6] & 0x0f) | 0x50;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const id = bytes.toString("hex", 0, 16);
  return [id.slice(0, 8), id.slice(8, 12), id.slice(12, 16), id.slice(16, 20), id.slice(20)].join("-");
}

function endpointFor(base) {
  const url = new URL(base);
  if (!["http:", "https:"].includes(url.protocol) || !["127.0.0.1", "[::1]", "localhost"].includes(url.hostname) ||
      url.username || url.password || url.search || url.hash) {
    throw new Error("SKY_CACHE_BASE_URL must be a loopback API base URL");
  }
  return url.href.replace(/\/+$/, "") + "/responses";
}

// Keep the original SDK Response intact. Read only enough SSE to attest completion.
async function completed(response) {
  const reader = response.clone().body?.getReader();
  if (!reader) return false;
  const decoder = new TextDecoder();
  let bytes = 0, pending = "", afterCR = false;
  const data = [];
  const timer = setTimeout(() => { reader.cancel().catch(() => {}); }, 90_000);
  timer.unref?.();
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) return false;
      bytes += value.byteLength;
      if (bytes > 2_000_000) return false;
      pending += decoder.decode(value, { stream: true });
      let newline;
      while ((newline = pending.search(/[\r\n]/)) !== -1) {
        const line = pending.slice(0, newline);
        const cr = pending[newline] === "\r";
        pending = pending.slice(newline + 1);
        // A CRLF split across chunks still ends just one line.
        const pairedLF = afterCR && !cr && !line;
        afterCR = cr;
        if (pairedLF) continue;
        if (line) {
          if (line === "data") data.push("");
          else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
          continue;
        }
        // Dispatch only on an empty line. EOF never commits a pending event.
        if (!data.length) continue;
        const payload = data.join("\n");
        data.length = 0;
        let event;
        try { event = JSON.parse(payload); } catch { continue; }
        if (event?.type === "response.completed") return event.response?.status === "completed";
        if (["response.failed", "response.incomplete", "error"].includes(event?.type)) return false;
      }
    }
  } finally {
    clearTimeout(timer);
    void reader.cancel().catch(() => {});
  }
}

export function wrapSkyFetch(original, base, allowedModel, prepare = body => body) {
  const endpoint = endpointFor(base);
  const sessions = new Map();
  async function wrapped(input, init) {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input?.url;
    if (url !== endpoint || (init?.method ?? input?.method)?.toUpperCase() !== "POST" ||
        typeof init?.body !== "string" || Buffer.byteLength(init.body) > 2_000_000) {
      return original(input, init);
    }
    let body;
    // Re-encoding an unsafe integer can silently change tool arguments or schemas.
    try {
      body = JSON.parse(init.body, (_key, value) => {
        if (typeof value === "number" && (!Number.isFinite(value) ||
            (Number.isInteger(value) && !Number.isSafeInteger(value)))) {
          throw new RangeError("Cannot safely rewrite this request");
        }
        return value;
      });
    } catch { return original(input, init); }
    if (body?.model !== allowedModel || !Array.isArray(body.input) || !Array.isArray(body.tools) ||
        !body.tools.length || body.stream !== true || body.previous_response_id || body.conversation ||
        body.store === true || body.background || body.input.some(item => item?.type === "item_reference")) {
      return original(input, init);
    }
    const headers = new Headers(init.headers ?? input?.headers);
    const session = headers.get("session-id") || headers.get("session_id") || headers.get("x-session-id") || body.prompt_cache_key;
    const auth = headers.get("authorization");
    if (typeof session !== "string" || !session || session.length > 512 || !auth || headers.has(stateHeader)) {
      return original(input, init);
    }
    body = prepare(body);
    const scope = cacheSessionId(endpoint, auth, session, body.model, body.prompt_cache_key ?? null);
    const now = Date.now();
    for (const [k,v] of sessions) if (v.until <= now) sessions.delete(k);
    let s = sessions.get(scope);
    if (!s) {
      if (sessions.size >= maxSessions) sessions.delete(sessions.keys().next().value);
      s = { epoch: 0 };
    }
    sessions.delete(scope);
    sessions.set(scope, s);
    s.until = now + ttl;
    const index = ++s.epoch;
    const old = s.previous;
    s.previous = undefined;
    const heads = body.input.map(item => hash(JSON.stringify(item)));
    const contract = hash(JSON.stringify([body.instructions, body.tools, body.tool_choice, body.model, body.reasoning]));
    const appended = old && old.contract === contract && old.until > now &&
      heads.length > old.heads.length && old.heads.every((h,i) => h === heads[i]) &&
      body.input.slice(old.heads.length).every(item =>
        item?.role === "assistant" || item?.role === "tool" ||
        ["reasoning", "function_call", "function_call_output", "custom_tool_call", "custom_tool_call_output"].includes(item?.type)
      );
    if (appended) headers.set(stateHeader, old.hint);
    headers.delete("session-id");
    headers.delete("x-session-id");
    headers.set("session_id", scope);
    headers.delete("content-length");
    const response = await original(input, { ...init, headers, body: JSON.stringify({ ...body, prompt_cache_key: scope }) });
    // The provider may send its turn-scoped token only on the first response.
    const hint = appended ? old.hint : response.headers.get(stateHeader);
    const until = appended ? old.until : now + ttl;
    if (response.status === 200 && hint && /^[\x21-\x7e ]{1,8191}$/.test(hint) &&
        response.headers.get("content-type")?.includes("text/event-stream")) {
      void completed(response).then(ok => {
        if (ok && s.epoch === index && sessions.get(scope) === s) s.previous = { heads, contract, hint, until };
      }).catch(() => {});
    }
    return response;
  }
  return Object.assign(wrapped, original);
}

if (process.env.SKY_CACHE_BASE_URL && process.env.SKY_CACHE_MODEL) {
  const model = process.env.SKY_CACHE_MODEL;
  const layout = process.env.SKY_CACHE_INSTRUCTIONS;
  const prepare = layout ? (await import("./sky-cache-instructions.mjs")).instructionLayout(layout, model) : undefined;
  globalThis.fetch = wrapSkyFetch(globalThis.fetch, process.env.SKY_CACHE_BASE_URL, model, prepare);
}
