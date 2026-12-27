"""One stdio connection, delayed loopback response, independent JSON-RPC IDs."""
import json,os,queue,subprocess,sys,tempfile,threading,time
from pathlib import Path
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
entered=threading.Event()
release=threading.Event()
class Stub(BaseHTTPRequestHandler):
    def log_message(self,*a):pass
    def do_POST(self):
        self.rfile.read(int(self.headers['content-length']))
        entered.set()
        release.wait(10)
        arg=json.dumps({"edits":[{"path":"sample","content":"after"}]})
        reply={"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"f","type":"function","function":{"name":"batch_edit_verify","arguments":arg}}]}}],"usage":{"prompt_tokens":31,"completion_tokens":12}}
        data=json.dumps(reply).encode()
        self.send_response(200)
        self.send_header("Content-Type","application/json")
        self.send_header("Content-Length",str(len(data)))
        self.end_headers()
        self.wfile.write(data)
def test(exe):
    with tempfile.TemporaryDirectory() as td,ThreadingHTTPServer(('127.0.0.1',0),Stub) as srv:
        root=Path(td)
        threading.Thread(target=srv.serve_forever,daemon=True).start()
        proj=root/'project'
        proj.mkdir()
        (proj/'sample').write_text('before')
        args=dict(project=str(proj),request_id="cancel")
        env=dict(PATH=os.environ['PATH'],HOME=td,TMPDIR=td,SKY_TELEMETRY='off',SKY_PROVIDER='openai',SKY_MODEL='fixture',SKY_BASE_URL=f'http://127.0.0.1:{srv.server_port}/v1',SKY_API_KEY='loopback-only')
        q=queue.Queue()
        with subprocess.Popen([exe,'serve','--base',root/'base'],cwd=td,env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True) as p:
            def reader():
                for line in p.stdout:q.put(json.loads(line))
            threading.Thread(target=reader,daemon=True).start()
            def call(i,name,**extra):
                print(json.dumps(dict(jsonrpc="2.0",method="tools/call",id=i,params=dict(name=name,arguments=args|extra))),file=p.stdin,flush=True)
            def receive(i):
                r=q.get(timeout=4)
                assert r["id"]==i
                return json.loads(r["result"]["content"][0]["text"])
            try:
                call(1,"sky_delegate",task="Update sample",write=["sample"],checks=["test -s sample"])
                assert entered.wait(5)
                t=time.monotonic()
                call(2,"sky_status")
                assert receive(2)["state"]=="RUNNING"
                call(3,"sky_cancel")
                assert receive(3)["cancelled"]
                release.set()
                result=receive(1)
                assert result["state"]=="CANCELLED" and result["usage"]["in"]==31
                assert not result.get("apply_token") and not result["changed_files"]
                call(4,"sky_result")
                assert receive(4)["state"]=="CANCELLED"
                assert (proj/'sample').read_text()=='before'
                print('cancel PASS',round(time.monotonic()-t,4))
            finally:
                release.set()
                p.stdin.close()
                srv.shutdown()
if __name__=='__main__':test(Path(sys.argv[1]).resolve(strict=True))
