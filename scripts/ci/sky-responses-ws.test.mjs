import assert from "node:assert/strict";
import http from "node:http";
import { once } from "node:events";
import { test } from "node:test";
import { Continuation, createBridge } from "../sky-responses-ws.mjs";

const user = {role:"user",content:"Review"};
const output = {role:"assistant",type:"message",content:[{type:"output_text",text:"OK"}]};
const next = {role:"user",content:"Continue"};
const body = {model:"fixture",tools:[{type:"function",name:"policy"}],input:[user],stream:true,store:false,prompt_cache_key:"session"};
const reply = {id:"r1",status:"completed",output:[output],usage:{input_tokens:1500,input_tokens_details:{cached_tokens:1024}}};

test("continues only an exact completed history with the same model-facing settings",()=>{
  function prepared(changes) {
    const s=new Continuation();
    s.complete(s.prepare(body),reply);
    return s.prepare({...body,input:[user,output,next],...changes});
  }
  assert.deepEqual(prepared({}).frame.input,[next]);
  assert.equal(prepared({}).frame.previous_response_id,"r1");
  for (const changes of [{input:[user,next]},{input:[user]},{tools:[]},{instructions:"new"}]) {
    assert.equal(prepared(changes).reuse,false);
    assert.equal(prepared(changes).frame.previous_response_id,undefined);
  }
  const s=new Continuation();
  s.complete(s.prepare(body),{...reply,status:"failed"});
  assert.equal(s.prepare({...body,input:[user,output,next]}).reuse,false);
});

test("never continue a reply with an unfinished function call even when replay omits its status",()=>{
  const call = {type:"function_call",name:"policy",call_id:"t",arguments:"{}"};
  const result = {type:"function_call_output",call_id:"t",output:"OK"};
  for (const status of ["incomplete","failed","in_progress",null,"completed",undefined]) {
    const s = new Continuation();
    const item = status === undefined ? call : {...call,status};
    s.complete(s.prepare(body),{...reply,output:[output,item]});
    const input = [user,output,call,result];
    const request = s.prepare({...body,input});
    const complete = status === undefined || status === "completed";
    assert.equal(request.reuse,complete);
    assert.deepEqual(request.frame.input,complete ? [result] : input);
    assert.equal(request.frame.previous_response_id,complete ? reply.id : undefined);
  }
});

async function listen(server) {
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  return "http://127.0.0.1:"+server.address().port+"/v1";
}
async function stop(server) {
  const end=once(server,"close");
  server.close();
  server.closeAllConnections();
  await end;
}

test("carries provider usage intact and isolates simultaneous and differently authenticated callers",async()=>{
  const sockets=[], original=globalThis.WebSocket;
  class Socket extends EventTarget {
    static CLOSING=2;
    constructor(url,options) {
      super();this.headers=options.headers;this.frames=[];this.readyState=0;sockets.push(this);
      queueMicrotask(()=>{this.readyState=1;this.dispatchEvent(new Event("open"));});
    }
    send(text) {
      this.frames.push(JSON.parse(text));
      setTimeout(()=>this.dispatchEvent(new MessageEvent("message",{data:JSON.stringify({type:"response.completed",response:reply})})),25);
    }
    close() {this.readyState=3;this.dispatchEvent(new Event("close"));}
  }
  globalThis.WebSocket=Socket;
  const server=createBridge("http://127.0.0.1:8123/v1","fixture");
  try {
    const url=await listen(server);
    async function send(input,credential="Bearer fixture") {
      const res=await fetch(url+"/responses",{method:"POST",headers:{authorization:credential,"content-type":"application/json"},body:JSON.stringify({...body,input})});
      assert.equal(res.status,200);
      const text=await res.text();
      return JSON.parse(text.split("\n").find(x=>x.startsWith("data:")).slice(5));
    }
    assert.deepEqual((await send([user])).response.usage,reply.usage);
    await send([user,output,next]);
    assert.equal(sockets.length,1);
    assert.deepEqual(sockets[0].frames[1].input,[next]);
    assert.equal(sockets[0].headers.authorization,"Bearer fixture");
    await send([user,output,next],"Bearer other");
    assert.equal(sockets.length,2);
    assert.equal(sockets[1].frames[0].previous_response_id,undefined);
    await Promise.all([send([user]),send([user])]);
    assert.equal(sockets.length,3);
    assert.equal(sockets[2].readyState,3);
    assert.equal(sockets[0].readyState,1);
    const frames=sockets[0].frames.length;
    await send([user]);
    assert.equal(sockets.length,3);
    assert.equal(sockets[0].frames.length,frames+1);
  } finally {await stop(server);globalThis.WebSocket=original;}
});

test("preserves explicit HTTP continuations and requires an authorized local destination",async()=>{
  assert.throws(()=>createBridge("https://example.org/v1","fixture"));
  let forwarded;
  const upstream=http.createServer(async(req,res)=>{
    const parts=[];
    for await(const part of req) parts.push(part);
    forwarded={url:req.url,headers:req.headers,body:JSON.parse(Buffer.concat(parts))};
    res.writeHead(200,{"content-type":"application/json","x-codex-turn-state":"hint"}).end('{"ok":true}');
  });
  const base=await listen(upstream);
  const local=createBridge(base,"fixture");
  try {
    const url=await listen(local), input={...body,previous_response_id:"caller-owned"};
    const send=(headers)=>fetch(url+"/responses",{method:"POST",headers,body:JSON.stringify(input)});
    const denied=await send({"content-type":"application/json"});assert.equal(denied.status,401);await denied.text();
    const res=await send({"content-type":"application/json","authorization":"Bearer own","x-codex-turn-state":"explicit"});
    assert.equal(res.status,200);assert.deepEqual(await res.json(),{ok:true});
    assert.equal(res.headers.get("x-codex-turn-state"),"hint");
    assert.deepEqual(forwarded.body,input);
    assert.equal(forwarded.headers["x-codex-turn-state"],"explicit");
    assert.equal(forwarded.url,"/v1/responses");
  } finally {await stop(local);await stop(upstream);}
});

test("recognizes returned tool calls only when caller preserves their meaning", () => {
  const essential = {type:"function_call",name:"policy",call_id:"c1",arguments:'{ "x": 9007199254740993, "s": "a  b" }'};
  const original = {...essential,id:"f1",status:"completed",metadata:{key:1},internal_chat_message_metadata_passthrough:{key:2}};
  function match(candidate, first=user) {
    const s=new Continuation();
    s.complete(s.prepare(body),{...reply,output:[original]});
    return s.prepare({...body,input:[first,candidate,next]});
  }
  assert.deepEqual(match(essential).frame.input,[next]);
  const compact={...essential,arguments:'{"x":9007199254740993,"s":"a  b"}'};
  assert.equal(match(compact).reuse,true);
  for (const changed of [{name:"other"},{call_id:"other"},{id:"other"},{metadata:{}},{extra:true},{arguments:compact.arguments.replace("993","992")},{arguments:compact.arguments.replace("a  b","a b")}]) {
    assert.equal(match({...compact,...changed}).reuse,false);
  }
  assert.equal(match(compact,{...user,metadata:{}}).reuse,false);
  const args = { description: 'one "two" three', line: "A\nB", path: "a\\b" };
  const formatted = { ...essential, arguments: JSON.stringify(args, null, "\t").replaceAll("\n", "\r\n") };
  function afterFormatted(candidate) {
    const history = new Continuation();
    history.complete(history.prepare(body), { ...reply, output: [formatted] });
    return history.prepare({ ...body, input: [user, { ...essential, arguments: JSON.stringify(candidate) }, next] });
  }
  assert.equal(afterFormatted(args).reuse, true);
  assert.equal(afterFormatted({ ...args, line: "AB" }).reuse, false);
  assert.equal(afterFormatted({ ...args, path: "ab" }).reuse, false);
  const c=new Continuation(); c.complete(c.prepare({...body,input:[original]}),{...reply,output:[original]});
  assert.equal(c.prepare({...body,input:[essential,essential,next]}).reuse,false);
});

test("uses byte-preserving HTTP for integers beyond the safe range", async () => {
  let received;
  const upstream = http.createServer(async (req, res) => {
    const parts = [];
    for await (const part of req) parts.push(part);
    received = Buffer.concat(parts).toString();
    res.end("ok");
  });
  const base = await listen(upstream);
  const local = createBridge(base, "fixture");
  try {
    const url = await listen(local);
    for (const number of ["9007199254740993", "-9007199254740993", "1e400"]) {
      const raw = JSON.stringify({...body, tools: [{parameters: {enum: ["NUMBER"]}}]}).replace('"NUMBER"', number);
      const response = await fetch(url+"/responses", {method:"POST", headers:{authorization:"Bearer fixture"}, body:raw});
      assert.equal(await response.text(), "ok");
      assert.equal(received, raw);
    }
  } finally { await stop(local); await stop(upstream); }
});

test("changes turn headers on reuse and distinguishes caller and server JSON errors", async () => {
  const original = globalThis.WebSocket;
  const seen = [];
  let frame = '{"type":"response.completed","response":{"id":"a","value":9007199254740993}}';
  globalThis.WebSocket = class extends EventTarget {
    static CLOSING = 2;
    constructor(_url, {headers}) {
      super();
      this.headers = headers;
      this.readyState = 1;
      queueMicrotask(() => this.dispatchEvent(new Event("open")));
    }
    send() {
      seen.push(this.headers["x-codex-turn-metadata"]);
      queueMicrotask(() => this.dispatchEvent(new MessageEvent("message", {data:frame})));
    }
    close() { this.readyState = 3; this.dispatchEvent(new Event("close")); }
  };
  const local = createBridge("http://127.0.0.1:8123/v1","fixture");
  try {
    const url = await listen(local);
    const send = (headers, text = JSON.stringify(body)) => fetch(url+"/responses", {
      method:"POST", headers:{authorization:"Bearer fixture",...headers}, body:text, signal:AbortSignal.timeout(3000),
    });
    for (const turn of ["first","second",undefined]) {
      const response = await send(turn ? {"x-codex-turn-metadata":turn} : {});
      assert.equal(response.status, 200);
      assert.match(await response.text(), /9007199254740993/);
    }
    assert.deepEqual(seen, ["first","second",undefined]);
    const client = await send({}, "{");
    assert.equal(client.status, 400);
    assert.equal((await client.json()).error.code, "invalid_json");
    assert.equal(seen.length, 3);
    frame = "{";
    const server = await send({});
    assert.equal(server.status, 502);
    assert.equal((await server.json()).error.code, "upstream_invalid_json");
    assert.equal(seen.length, 4);
    // The upstream socket stays open after cancellation. SSE must still end.
    frame = JSON.stringify({type:"response.cancelled",response:{status:"cancelled"}});
    const cancelled = await send({});
    assert.equal(cancelled.status, 200);
    assert.equal(await cancelled.text(), "event: response.cancelled\ndata: "+frame+"\n\n");
  } finally { await stop(local); globalThis.WebSocket = original; }
});

test("HTTP fallback preserves Retry-After on a rate-limited tool turn", async () => {
  const upstream = http.createServer((req, res) => {
    req.resume();
    res.writeHead(429, {"retry-after":"2", "content-type":"application/json"}).end("{}");
  });
  const local = createBridge(await listen(upstream), "fixture");
  try {
    const url = await listen(local);
    const response = await fetch(url + "/responses", {
      method:"POST", headers:{authorization:"Bearer fixture", "x-codex-turn-state":"hint"},
      body:JSON.stringify(body)
    });
    assert.equal(response.status, 429);
    assert.equal(response.headers.get("retry-after"), "2");
    assert.deepEqual(await response.json(), {});
  } finally { await stop(local); await stop(upstream); }
});
