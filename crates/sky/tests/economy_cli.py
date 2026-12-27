"""Actual Sky CLI, captured loopback SSE, no external model or credentials."""
import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading


def run(binary, folder, options, document=False, document_excerpt=None):
    folder.mkdir(mode=0o700)
    source = folder/'source'; source.mkdir()
    goal = 'Set VALUE to 2 in main.py. Preserve all other bytes and files.'
    original = 'VALUE = 1\n# '+ 'comment '*350+'\n'
    expected = original.replace('VALUE = 1', 'VALUE = 2')
    files = {'main.py': original, 'TASK.md':goal+'\n', 'acceptance.py':'from main import VALUE\nassert VALUE == 2\n'}
    if document:
        files['guide.md'] = ('Advisory guide: VALUE must remain an integer. Preserve comments.\n' * 120)
        options = dict(options, documents=[dict(path='guide.md', sha256=hashlib.sha256(files['guide.md'].encode()).hexdigest(), compressed=document_excerpt if document_excerpt is not None else 'VALUE is an integer; preserve comments.')])
    for name, text in files.items(): (source/name).write_text(text)
    budget = dict(model_calls=12, tool_calls=32, seconds=120, context_chars=128000)
    check = dict(id='acceptance', argv=['python3','-B','acceptance.py'], cwd='.', timeout=20)
    draft = dict(schema_version=2, task_id='economy-fixture', goal=goal, inputs=sorted(files),
        scope=dict(write=['main.py']), checks=['acceptance'], commands=['build'],
        context=dict(summary='Synthetic economy fixture; no extra permissions.'),
        requirements=[dict(text=goal,source='TASK.md',checks=['acceptance'])], budgets=budget)
    policy = dict(read=sorted(files),write=['main.py'],checks=[check],commands=[dict(check,id='build')],budgets=budget)
    request = dict(messages=[dict(role='user',content=goal)],limits=dict(max_turns=12,max_tool_calls=32,max_context_bytes=128000),timeout_ms=120000,cancelled=False)
    for name,value in [('draft',draft),('policy',policy),('request',request)]:
        (folder/(name+'.json')).write_text(json.dumps(value))
    env = dict(PATH='/usr/bin:/bin',HOME=str(folder),LANG='C',SKY_ECONOMY_FIXTURE_KEY='synthetic-loopback-only')
    sealed = subprocess.run([str(binary),'contract','seal','--contract',str(folder/'draft.json'),'--project',str(source),'--operator',str(folder/'policy.json')],capture_output=True,env=env,timeout=20)
    seal = json.loads(sealed.stdout); assert seal['ok'],seal
    (folder/'task.contract').write_text(json.dumps(seal['contract']))
    steps = [[('read',dict(path='main.py'))],[('write',dict(path='main.py',content=expected))],
        [('read',dict(path='main.py'))],[('code_search',dict(query='VALUE',path='main.py'))],[]]
    if options.get('lazy_tools'):
        steps.insert(0,[('code_tools',dict(names=['code_search']))])
    if document:
        steps = [[('read',dict(path='guide.md'))],[('read',dict(path='guide.md'))],
            [('read',dict(path='main.py'))],[('write',dict(path='main.py',content=expected))],[]]
    received, errors = [], []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self,*unused): pass
        def do_POST(self):
            try:
                payload = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                received.append(payload)
                index = len(received)-1
                assert index < len(steps), 'UNEXPECTED_EXTRA_MODEL_CALL'
                calls = steps[index]
                names = [t['function']['name'] for t in payload['tools']]
                assert all(name in names for name,_ in calls), (index,names,calls)
                delta = dict(role='assistant',content='' if calls else 'Done.')
                if calls:
                    delta['tool_calls'] = [dict(index=i,id=f'call_{index}_{i}',type='function',function=dict(name=name,arguments=json.dumps(args))) for i,(name,args) in enumerate(calls)]
                event = dict(id='economy-fixture',model='fixture',object='chat.completion.chunk',choices=[dict(index=0,delta=delta,finish_reason='tool_calls' if calls else 'stop')],usage=dict(prompt_tokens=1,completion_tokens=1,total_tokens=2))
                body = ('data: '+json.dumps(event)+'\n\ndata: [DONE]\n\n').encode()
                self.send_response(200); self.send_header('Content-Type','text/event-stream'); self.send_header('Content-Length',str(len(body))); self.end_headers(); self.wfile.write(body)
            except Exception as error:
                errors.append(repr(error)); self.close_connection=True
    server = ThreadingHTTPServer(('127.0.0.1',0),Handler)
    thread = threading.Thread(target=server.serve_forever,daemon=True); thread.start()
    config = dict(base_url=f'http://127.0.0.1:{server.server_port}/v1',model='fixture',api_key_env='SKY_ECONOMY_FIXTURE_KEY',max_output_tokens=256,reasoning_effort='medium')
    if options: config['economy']=options
    (folder/'client.json').write_text(json.dumps(config))
    try:
        child = subprocess.run([str(binary),'model','--contract',str(folder/'task.contract'),'--project',str(source),'--operator',str(folder/'policy.json'),'--state',str(folder/'state'),'--config',str(folder/'client.json'),'--request',str(folder/'request.json')],capture_output=True,env=env,timeout=140)
    finally:
        server.shutdown(); server.server_close(); thread.join(5)
    (folder/'stdout.json').write_bytes(child.stdout); (folder/'stderr.log').write_bytes(child.stderr)
    (folder/'requests.json').write_text(json.dumps(received,ensure_ascii=False,indent=2))
    result = json.loads(child.stdout)
    assert not errors and not thread.is_alive(), errors
    assert child.returncode == 0 and result.get('error') is None and len(received)==len(steps),(result,errors)
    assert (folder/'state/prepared/workspace/main.py').read_text()==expected
    assert all((source/name).read_text()==text for name,text in files.items()),'SOURCE_CHANGED_WITHOUT_DELIVERY'
    assert 'synthetic-loopback-only' not in json.dumps(received)
    if options.get('lazy_tools'):
        assert 'code_search' not in [t['function']['name'] for t in received[0]['tools']]
        assert 'code_search' in [t['function']['name'] for t in received[1]['tools']]
        assert 'code_browser' not in json.dumps(received[0]['tools'])
    if options.get('history_keep_turns'):
        assert any('observation omitted' in m.get('content','') for p in received for m in p['messages'] if isinstance(m.get('content'),str))
    if document:
        first = [m for m in received[1]['messages'] if m['role']=='tool'][-1]['content']
        assert 'Lossy advisory document excerpt' in first and '1: Advisory guide' not in first
        # A duplicate page can refer to the first read. In the new request
        # that earlier tool result must now contain the full literal.
        results = [m for m in received[2]['messages'] if m['role'] == 'tool']
        assert len(results) == 2
        literal, repeat = results
        assert literal['tool_call_id'] == 'call_0_0' and repeat['tool_call_id'] == 'call_1_0'
        expected_text = ''.join(f'{n}: {line}' for n, line in enumerate(files['guide.md'].splitlines(True), 1))
        assert literal['content'].partition('\n')[2] == expected_text, 'LITERAL_RECOVERY_READ_UNAVAILABLE'
        assert 'Same file page as earlier code_read "call_0_0".' in repeat['content']
        assert '1: Advisory guide' not in repeat['content']
    return received,dict(passed=True,path=str(folder),model_requests=len(received),tools_used=result['tools_used'],request_utf8_bytes=sum(len(json.dumps(p,ensure_ascii=False,separators=(',',':')).encode()) for p in received))


def main():
    cli=argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary',type=Path,required=True); cli.add_argument('--control',type=Path,required=True); cli.add_argument('--output',type=Path,required=True)
    args=cli.parse_args(); assert not args.output.exists()
    args.binary = args.binary.resolve(strict=True)
    args.control = args.control.resolve(strict=True)
    base=Path(tempfile.mkdtemp(prefix='sky-token-economy-')).resolve(); base.chmod(0o700)
    variants = [('off',{}),('mask',dict(history_keep_turns=2)),('lazy',dict(lazy_tools=True)),
        ('brief',dict(brief=True)),('reuse',dict(reuse=True)),
        *[(f'workflow-{lang}',dict(workflow_language=lang)) for lang in ('en','zh','ru')],
        *[(f'reasoning-{lang}',dict(reasoning_language=lang)) for lang in ('en','zh','ru')],
        ('combined',dict(history_keep_turns=2,lazy_tools=True,brief=True,reuse=True)),('documents',{})]
    original,control=run(args.control,base/'control',{})
    rows=[dict(name='control',**control)]
    for name,options in variants:
        requests,row=run(args.binary,base/name,options,name=='documents')
        if name=='off': assert requests==original,'DEFAULT_WIRE_REGRESSION'
        rows.append(dict(name=name,**row))
        print(json.dumps(dict(name=name,passed=True,requests=row['model_requests'])),flush=True)
    receipt=dict(passed=True,rows=rows,external_model_requests=0,synthetic_usage=True,model_quality_measured=False,default_wire_identical=True)
    args.output.write_text(json.dumps(receipt,indent=2)); print(json.dumps(dict(passed=True,cases=len(rows),output=str(args.output))))


if __name__=='__main__': main()
