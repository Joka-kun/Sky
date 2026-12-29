# SPDX-License-Identifier: MPL-2.0
"""Native CLI / scripted SSE peer acceptance. No external model or credentials."""
import argparse, hashlib, json, os, subprocess, tempfile, threading
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

def main():
    ap=argparse.ArgumentParser();ap.add_argument('--binary',type=Path,required=True)
    ap.add_argument('--output',type=Path,required=True);ap.add_argument('--fixture',type=Path,required=True)
    a=ap.parse_args();assert not a.output.exists()
    binary=a.binary.resolve(strict=True)
    root=Path(tempfile.mkdtemp(prefix='read-continuation-')).resolve();root.chmod(0o700)
    rows=[]
    cases={'original-ttl-lru':a.fixture.read_bytes(),
        'unicode-crlf':('first\r\n'+'界🦀e\u0301'*9000+'\r\n\r\nlast').encode(),
        'split-crlf': ('x' * 11996 + '\r\nnext\u2028line\x0b1: literal\n').encode(),
        'prefix-boundary':('x'*11993+'\n'+'\na'*20).encode()}
    for name,data in cases.items():
        base=root/name;base.mkdir(mode=0o700);project=base/'source';project.mkdir(mode=0o700)
        (project/'long.txt').write_bytes(data)
        budget=dict(model_calls=12,tool_calls=12,seconds=90,context_chars=192000)
        draft=dict(schema_version=2,task_id=name,goal='Read the selected file completely.',inputs=['long.txt'],
            scope={'write':['long.txt']},checks=['qa'],commands=[],context={'summary':'Offline regression fixture.'},
            requirements=[dict(source='user',text='Read the entire selected file.',checks=['qa'])],budgets=budget)
        policy=dict(read=['long.txt'],write=['long.txt'],checks=[dict(id='qa',argv=['python' if os.name=='nt' else 'python3','-c','pass'],cwd='.',timeout=10)],commands=[],budgets=budget)
        request=dict(messages=[dict(role='user',content='Read the sealed task file.')],
            limits=dict(max_turns=12,max_tool_calls=12,max_context_bytes=192000),timeout_ms=60000,cancelled=False)
        env=dict(os.environ,SKY_REVIEW_KEY='synthetic-loopback-only')
        # Do not pass any inherited context projection switches into the test.
        for k in list(env):
            if k.startswith('SKY_') and k!='SKY_REVIEW_KEY':env.pop(k)
        for stem,value in [('draft',draft),('operator',policy),('request',request)]:
            (base/(stem+'.json')).write_text(json.dumps(value),encoding='utf-8')
        sealed=subprocess.run([str(binary),'contract','seal','--contract',str(base/'draft.json'),'--project',str(project),'--operator',str(base/'operator.json')],env=env,capture_output=True,timeout=20)
        doc=json.loads(sealed.stdout);assert doc['ok'],doc
        (base/'task.contract').write_text(json.dumps(doc['contract']),encoding='utf-8')
        received=[];pages=[];errors=[]
        class Handler(BaseHTTPRequestHandler):
            def log_message(self,*args):pass
            def do_POST(self):
                try:
                    body=json.loads(self.rfile.read(int(self.headers['Content-Length'])));received.append(body)
                    tools={t['function']['name']:t['function'] for t in body['tools']}
                    assert 'cursor' in tools['read']['parameters']['properties']
                    arguments={'path':'long.txt'};done=False
                    if len(received)>1:
                        last=[m for m in body['messages'] if m['role']=='tool'][-1]['content']
                        if '\n' in last and last.startswith('{'):
                            header,text=last.split('\n',1);reply=json.loads(header);reply['text']=text
                        else:reply=json.loads(last)
                        assert reply['ok'],reply
                        assert len(reply['text'])<=12000
                        pages.append(reply)
                        if reply['truncated']:
                            assert reply.get('next') and (not pages[:-1] or reply['next']!=pages[-2].get('next'))
                            arguments['cursor']=reply['next']
                        else:done=True
                    message=dict(role='assistant',content='All pages received.');finish='stop'
                    if not done:
                        message=dict(role='assistant',content='',tool_calls=[dict(index=0,id='page_'+str(len(received)),type='function',function=dict(name='read',arguments=json.dumps(arguments)))])
                        finish='tool_calls'
                    event=dict(id='fixture',object='chat.completion.chunk',model='fixture',choices=[dict(index=0,delta=message,finish_reason=finish)],usage=dict(prompt_tokens=1,completion_tokens=1,total_tokens=2))
                    wire=('data: '+json.dumps(event)+'\n\ndata: [DONE]\n\n').encode()
                    self.send_response(200);self.send_header('Content-Type','text/event-stream');self.send_header('Content-Length',str(len(wire)));self.end_headers();self.wfile.write(wire)
                except Exception as exc:
                    errors.append(repr(exc));self.send_error(500)
        server=ThreadingHTTPServer(('127.0.0.1',0),Handler);thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
        (base/'client.json').write_text(json.dumps(dict(base_url=f'http://127.0.0.1:{server.server_port}/v1',model='fixture',api_key_env='SKY_REVIEW_KEY',max_output_tokens=128,reasoning_effort='low')),encoding='utf-8')
        try:
            run=subprocess.run([str(binary),'model','--contract',str(base/'task.contract'),'--project',str(project),'--operator',str(base/'operator.json'),'--state',str(base/'state'),'--config',str(base/'client.json'),'--request',str(base/'request.json')],env=env,capture_output=True,timeout=75)
        finally:server.shutdown();server.server_close();thread.join(5)
        (base/'requests.json').write_text(json.dumps(received,ensure_ascii=False,indent=2),encoding='utf-8')
        (base/'stdout.json').write_bytes(run.stdout);(base/'stderr.txt').write_bytes(run.stderr)
        result=json.loads(run.stdout);assert not errors,(errors,result)
        assert result.get('error') is None,result
        assert pages and not pages[-1]['truncated'],result
        # Rust numbers LF-delimited lines. A cursor can resume mid-line,
        # including between CR and LF. Keep every byte after the prefix.
        if name == 'split-crlf':
            assert len(pages) == 2 and pages[0]['text'].endswith('\r')
            assert pages[1]['text'].startswith('1: \n2: next')
        segments = []
        line = 1
        for page in pages:
            text = page['text']
            while text:
                prefix = f'{line}: '
                assert text.startswith(prefix), (name, line, text[:40])
                content, lf, text = text[len(prefix):].partition('\n')
                assert content or lf, (name, line, 'empty page fragment')
                segments.append(content + lf)
                if lf:
                    line += 1
        assert ''.join(segments).encode('utf-8') == data, name
        assert (project/'long.txt').read_bytes()==data
        row=dict(case=name,passed=True,pages=len(pages),scripted_requests=len(received),source_sha256=hashlib.sha256(data).hexdigest(),source_bytes=len(data),max_text_chars=max(len(p['text']) for p in pages))
        rows.append(row);print(json.dumps(row),flush=True)
    a.output.write_text(json.dumps(dict(passed=True,platform=os.name,cases=rows,binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),base=str(root),external_model_requests=0),indent=2)+'\n',encoding='utf-8')
if __name__=='__main__':main()
