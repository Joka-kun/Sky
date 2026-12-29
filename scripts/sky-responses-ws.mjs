import http from "node:http";
import { createHash } from "node:crypto";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { pathToFileURL } from "node:url";

const maxRequest = 2 * 1024 * 1024;
const maxFrame = 8 * 1024 * 1024;
const maxSessions = 32;
const idleMillis = 90_000;
const keptHeaders = ["authorization", "accept", "content-type", "openai-beta", "session_id",
  "session-id", "x-session-id", "x-codex-window-id", "x-codex-turn-metadata"];
const digest = value => createHash("sha256").update(value).digest("hex");

function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(Object.keys(value).sort().map(key => [key, canonical(value[key])]));
}
const signature = value => digest(JSON.stringify(canonical(value)));

const responseFields = ["id", "status", "metadata", "internal_chat_message_metadata_passthrough"];

// Ignore JSON formatting only. Preserve digits, ordering, escapes, duplicate keys and whitespace in strings.
function compactArguments(value) {
  try { JSON.parse(value); } catch { return value; }
  return value.replace(/"(?:[^"\\]|\\[\s\S])*"|[ \t\r\n]+/g, token => token.startsWith('"') ? token : "");
}

function toolProjection(item) {
  if (item?.type !== "function_call" || typeof item.arguments !== "string" ||
      typeof item.name !== "string" || !item.name || typeof item.call_id !== "string" || !item.call_id) return;
  const core = { ...item, arguments: compactArguments(item.arguments) };
  const optional = {};
  for (const key of responseFields) {
    if (Object.hasOwn(core, key)) {
      optional[key] = signature(core[key]);
      delete core[key];
    }
  }
  return { core: signature(core), optional };
}

function matchesOutput(saved, item, exact) {
  if (saved.exact === exact) return true;
  if (!saved.tool) return false;
  const candidate = toolProjection(item);
  return !!candidate && saved.tool.core === candidate.core &&
    Object.entries(candidate.optional).every(([k, v]) => saved.tool.optional[k] === v);
}

export class Continuation {
  prepare(body) {
    const { input, stream, ...contract } = body;
    const key = signature(contract);
    const heads = input.map(signature);
    const previous = this.previous;
    this.previous = undefined;
    const start = previous?.heads.length ?? 0;
    const end = start + (previous?.outputs.length ?? 0);
    const reuse = !!previous && previous.contract === key && heads.length > end &&
      previous.heads.every((hash, i) => hash === heads[i]) &&
      previous.outputs.every((saved, i) => matchesOutput(saved, input[start + i], heads[start + i]));
    const frame = reuse
      ? { ...contract, type: "response.create", previous_response_id: previous.id, input: input.slice(end) }
      : { ...contract, type: "response.create", input };
    return { frame, heads, key, reuse };
  }
  complete(request, response) {
    if (response?.status === "completed" && typeof response.id === "string" && response.id &&
        Array.isArray(response.output) && response.output.length &&
        !response.output.some(item => item?.type === "function_call" &&
          Object.hasOwn(item, "status") && item.status !== "completed")) {
      this.previous = { id: response.id, contract: request.key, heads: request.heads,
        outputs: response.output.map(item => ({ exact: signature(item), tool: toolProjection(item) })) };
    }
  }
}

function checkedBase(raw) {
  const base = new URL(raw);
  if (!["http:","https:"].includes(base.protocol) || !["127.0.0.1","[::1]","localhost"].includes(base.hostname) ||
      base.username || base.password || base.search || base.hash) throw Error("Use a loopback HTTP(S) API base URL");
  return base.href.replace(/\/+$/, "");
}
function fail(res, status, code) {
  if (!res.headersSent) res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify({ error: { code, message: code } }));
}
function headersFor(req) {
  const headers = {};
  for (const k of keptHeaders) if (typeof req.headers[k] === "string") headers[k] = req.headers[k];
  return headers;
}
function readBody(req) {
  return (async () => {
    const chunks = [];
    let size = 0;
    for await (const chunk of req) {
      size += chunk.length;
      if (size > maxRequest) throw Error("request_too_large");
      chunks.push(chunk);
    }
    return Buffer.concat(chunks).toString("utf8");
  })();
}

class Upstream {
  constructor(url, headers, onClose) {
    this.history = new Continuation();
    this.socket = new WebSocket(url, { headers: {...headers, "OpenAI-Beta":"responses_websockets=2026-02-06"} });
    this.socket.binaryType = "arraybuffer";
    this.ready = new Promise((resolve,reject) => {
      this.socket.addEventListener("open",resolve,{once:true});
      this.socket.addEventListener("error",()=>reject(Error("ws_connect_failed")),{once:true});
      this.socket.addEventListener("close",()=>reject(Error("ws_closed")),{once:true});
    });
    this.socket.addEventListener("close",()=>{onClose(this);this.reject?.(Error("ws_closed"));});
    this.socket.addEventListener("error",()=>this.reject?.(Error("ws_error")));
    this.socket.addEventListener("message",e=>this.onMessage?.(e.data));
  }
  close() {
    clearTimeout(this.idle);
    this.socket.close();
  }
  async stream(body, res, onRoute) {
    this.busy = true;
    clearTimeout(this.idle);
    const timeout = setTimeout(()=>this.close(),105_000);
    const abort = ()=>{if (!res.writableEnded) this.close();};
    res.once("close",abort);
    try {
      await this.ready;
      const request = this.history.prepare(body);
      onRoute?.({ incremental:request.reuse, originalItems:body.input.length, sentItems:request.frame.input.length });
      await new Promise((resolve,reject)=>{
        this.reject = reject;
        this.onMessage = raw => {
          try {
            const text = typeof raw === "string" ? raw : Buffer.from(raw).toString("utf8");
            if (Buffer.byteLength(text) > maxFrame) throw Error("ws_frame_too_large");
            const event = JSON.parse(text);
            if (typeof event.type !== "string" || !/^[a-zA-Z0-9._-]{1,128}$/.test(event.type)) throw Error("ws_invalid_event");
            if (res.writableLength > maxFrame) throw Error("ws_slow_reader");
            if (!res.headersSent) res.writeHead(200,{"content-type":"text/event-stream","cache-control":"no-store"});
            res.write("event: "+event.type+"\ndata: "+compactArguments(text)+"\n\n");
            if (event.type === "response.completed") { this.history.complete(request,event.response);resolve(); }
            else if (["response.failed","response.incomplete","response.cancelled","error"].includes(event.type)) reject(Error("ws_response_failed"));
          } catch (e) {reject(e);}
        };
        try {this.socket.send(JSON.stringify(request.frame));} catch (e) {reject(e);}
      });
      res.end();
    } finally {
      clearTimeout(timeout);
      this.reject = undefined;
      this.onMessage = undefined;
      res.off("close",abort);
      this.busy = false;
      this.idle = setTimeout(()=>this.close(),idleMillis);
      this.idle.unref?.();
    }
  }
}

export function createBridge(baseURL, allowedModel, observe, prepare = body => body) {
  const base = checkedBase(baseURL);
  if (!allowedModel) throw Error("Provide the upstream model ID");
  const sockets = new Set(), sessions = new Map();
  const server = http.createServer(async(req,res)=>{
    let connection;
    try {
      const models = req.method === "GET" && req.url === "/v1/models";
      if (!models && (req.method !== "POST" || req.url !== "/v1/responses")) return fail(res,404,"unknown_route");
      const headers = headersFor(req);
      if (!headers.authorization) return fail(res,401,"missing_authorization");
      const text = models ? undefined : await readBody(req);
      // JSON numbers outside the safe integer range must retain their wire
      // spelling. Send the original body through the existing HTTP path.
      let body = null, useRawHTTP = false;
      if (!models) {
        try {
          body = JSON.parse(text, (_key, value) => {
            if (typeof value === "number" && (!Number.isFinite(value) ||
                (Number.isInteger(value) && !Number.isSafeInteger(value)))) useRawHTTP = true;
            return value;
          });
        } catch (error) {
          if (error instanceof SyntaxError) return fail(res,400,"invalid_json");
          throw error;
        }
      }
      const session = headers.session_id || headers["session-id"] || headers["x-session-id"] || body?.prompt_cache_key;
      if (models || useRawHTTP || !body || body.model !== allowedModel || body.stream !== true || !Array.isArray(body.input) ||
          !Array.isArray(body.tools) || !body.tools.length || body.previous_response_id || body.conversation ||
          body.store === true || body.background || body.input.some(item=>item?.type==="item_reference") ||
          typeof session !== "string" || !session || session.length > 512 || req.headers["x-codex-turn-state"]) {
        const stop = new AbortController();
        const abort = ()=>{if (!res.writableEnded) stop.abort();};
        res.once("close",abort);
        try {
          if (typeof req.headers["x-codex-turn-state"] === "string") headers["x-codex-turn-state"]=req.headers["x-codex-turn-state"];
          const upstream = await fetch(base+(models?"/models":"/responses"),{method:req.method,headers,body:text,signal:stop.signal,redirect:"manual"});
          const returned = {};
          for (const k of ["content-type","x-codex-turn-state","retry-after"]) if (upstream.headers.has(k)) returned[k]=upstream.headers.get(k);
          res.writeHead(upstream.status,returned);
          if (upstream.body) await pipeline(Readable.fromWeb(upstream.body),res); else res.end();
        } finally {res.off("close",abort);}
        return;
      }
      const key = signature([digest(headers.authorization),session,body.model]);
      const handshake = signature([headers["x-codex-window-id"], headers["x-codex-turn-metadata"]]);
      connection = sessions.get(key);
      // A WebSocket handshake cannot be updated in place. Retire only idle
      // connections. An overlapping request already gets its own socket.
      if (connection && !connection.busy && connection.handshake !== handshake) {
        sessions.delete(key);
        connection.close();
        connection = undefined;
      }
      if (!connection || connection.busy || connection.socket.readyState >= WebSocket.CLOSING) {
        if (sockets.size >= maxSessions) return fail(res,503,"ws_session_limit");
        const overlapping = connection?.busy;
        connection = new Upstream(base.replace(/^http/,"ws")+"/responses",headers,closed=>{
          sockets.delete(closed); if (sessions.get(key)===closed) sessions.delete(key);
        });
        connection.handshake = handshake;
        sockets.add(connection);
        if (!overlapping) sessions.set(key,connection);
      }
      await connection.stream(prepare(body),res,info=>observe?.(req,connection,info));
      if (sessions.get(key) !== connection) connection.close();
    } catch (err) {
      connection?.close();
      if (res.headersSent) {
        if (!res.destroyed && err?.message!=="ws_response_failed") res.write('event: error\ndata: {"type":"error","code":"ws_interrupted","message":"Upstream stream interrupted"}\n\n');
        return res.end();
      }
      const tooLarge=err?.message==="request_too_large";
      fail(res,tooLarge?413:502,tooLarge?"request_too_large":(err instanceof SyntaxError?"upstream_invalid_json":"upstream_failed"));
    }
  });
  server.on("close",()=>{for(const socket of sockets) socket.close();});
  return server;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [base,model,rawPort] = process.argv.slice(2);
  if (!base || !model || !/^\d+$/.test(rawPort || "") || Number(rawPort)>65535) {
    process.stderr.write("Usage: node sky-responses-ws.mjs <loopback-api-base> <wire-model-id> <local-port>\n");
    process.exitCode = 2;
  } else {
    const layout = process.env.SKY_CACHE_INSTRUCTIONS;
    const prepare = layout ? (await import("./sky-cache-instructions.mjs")).instructionLayout(layout, model) : undefined;
    const app = createBridge(base, model, undefined, prepare);
    app.listen(Number(rawPort),"127.0.0.1",()=>process.stdout.write("Listening at http://127.0.0.1:"+app.address().port+"/v1\n"));
  }
}
