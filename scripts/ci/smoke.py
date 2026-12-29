"""Install a just-built archive and run MCP against a loopback model fixture."""
from contextlib import contextmanager
import hashlib
import json
import os
import platform
import queue
import subprocess
import sys
import tarfile
import threading
import tomllib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release_paths import harness_scripts

helpers = harness_scripts(Path(__file__).resolve().parents[2])
work=Path(sys.argv[1]).resolve()
package,=work.glob('sky-native-*.tar.gz')
root=work/'acceptance'
root.mkdir()
with tarfile.open(package,'r:gz') as packed:
    expected_names = {'SHA256SUMS','SOURCE_COMMIT','sky-rs.exe' if os.name=='nt' else 'sky-rs'}
    assert set(packed.getnames()) == expected_names | {path.name for path in helpers}
    packed.extractall(root,filter='data')
for source in helpers:
    assert (root / source.name).read_bytes() == source.read_bytes(), source.name
name = 'sky-rs.exe' if os.name=='nt' else 'sky-rs'
binary = root/name
commit=(root/'SOURCE_COMMIT').read_text().strip()
assert commit == sys.argv[2]
binary_sha256=(root/'SHA256SUMS').read_text().split()[0]
assert hashlib.sha256(binary.read_bytes()).hexdigest()==binary_sha256
prefix = root/'install'
installed = prefix/'bin'/name
profile = root/'codex'
project = root/'project'
profile.mkdir()
project.mkdir()
seed=b'model = "fixture"\n'
(profile/'config.toml').write_bytes(seed)
local=project/'.codex'
local.mkdir()
(local/'config.toml').write_bytes(seed)
(project/'AGENTS.md').write_text('Original instructions\n',encoding='utf-8')
requirements='docs/fixture/requirements.md'
(project/requirements).parent.mkdir(parents=True)
(project/requirements).write_text('Write docs/fixture/answer.md with exactly OK',encoding='utf-8')
(project/'existing.md').write_text('unchanged',encoding='utf-8')
(local/'config.toml').chmod(0o600)
# Never upload the synthetic acceptance runs.
env=dict(os.environ,SKY_TELEMETRY="off",CODEX_HOME=str(profile),SKY_API_KEY='fixture-only-no-provider-access')
def report(step, **details):
    print(json.dumps({'step':step,**details}),flush=True)
def command(args, *, environ=env, code=0):
    result=subprocess.run([str(a) for a in args],env=environ,capture_output=True,text=True,encoding='utf-8',timeout=75)
    if result.returncode != code:
        raise RuntimeError((args,result.returncode,result.stdout,result.stderr))
    return result
def sky(*args, **kwargs):
    out=command([installed,args[0],'--base',prefix,*args[1:]],**kwargs)
    return json.loads(out.stdout or out.stderr)

command([binary,'install','--prefix',prefix,'--sha256',binary_sha256])
assert sky('verify')['ok']
identity=json.loads(command([installed,'--version']).stdout)
assert identity.get('source_commit') == commit, identity
report('clean-install',commit=commit,version=identity['version'])

requests=[]
verification_steps=[]
verification_requests=[]
review_diff=b"--- a/search.py\n+++ b/search.py\n@@ -1 +1 @@\n-return matches[:limit]\n+return matches[:limit+1]\n"
finding="# Findings\n\nsearch.py:1 returns one extra match. With limit=0 a nonempty result leaks through.\n"
demo_turns=[
    ("read", {"path":"sample.py"}),
    ("write", {"path":"sample.py","content":"VALUE = 7\n","complete":True}),
]
demo_requests=[]
inflight=threading.Event()
end_fixture=threading.Event()
class Fixture(BaseHTTPRequestHandler):
    def log_message(self,*_):
        pass
    def do_POST(self):
        request=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        model=request.get('model')
        names=[t.get('function',{}).get('name') for t in request.get('tools',[])]
        if model == 'fixture-demo':
            index=len(demo_requests)
            action,args=demo_turns[index]
            name=next(n for n in names if n in (action,'code_'+action))
            demo_requests.append(name)
        else:
            assert model=='fixture'
            index=len(requests)
            requests.append(index)
            if index==2:
                inflight.set()
                end_fixture.wait(20)
                return
            if verification_steps:
                verification_requests.append(request['messages'])
                action,args=verification_steps.pop(0)
                name=next(n for n in names if n in (action,'code_'+action))
            elif index==9:
                name='read' if 'read' in names else 'code_read'
                args={'path':'review-input.diff'}
            elif index==10:
                name='write' if 'write' in names else 'code_write'
                args={'path':'findings.md','content':finding,'complete':True}
            elif index==8:
                name='edit' if 'edit' in names else 'code_change'
                args={'action':'replace','path':'flag.json','old':'{\n  "enabled": true',
                      'new':'{\n  "enabled": false','complete':True}
            elif index >= 3:
                name='read' if 'read' in names else 'code_read'
                args={'path':'flag.json'}
            elif index==0:
                name='write' if 'write' in names else 'code_write'
                args={'path':'docs/fixture/answer.md','content':'OK'}
            else:
                name='code_verify'
                args={'complete':True}
        frame=dict(choices=[dict(index=0,delta=dict(role='assistant',tool_calls=[dict(index=0,id=f't{index}',type='function',function=dict(name=name,arguments=json.dumps(args)))]),finish_reason='tool_calls')])
        usage=dict(choices=[],usage=dict(prompt_tokens=40,completion_tokens=12))
        data=('data: '+json.dumps(frame)+'\n\ndata: '+json.dumps(usage)+'\n\ndata: [DONE]\n\n').encode()
        self.send_response(200)
        self.send_header('Content-Type','text/event-stream')
        self.send_header('Content-Length',str(len(data)))
        self.end_headers()
        self.wfile.write(data)

@contextmanager
def local_provider():
    with ThreadingHTTPServer(('127.0.0.1',0),Fixture) as provider:
        thread = threading.Thread(target=provider.serve_forever)
        thread.start()
        try:
            yield provider
        finally:
            end_fixture.set()
            provider.shutdown()
            thread.join()


with local_provider() as provider:
    system=platform.system()
    check='python3 -I -B -c "from pathlib import Path; assert Path(\'docs/fixture/answer.md\').read_text() == \'OK\'"'
    if system=='Darwin':
        engines=['--native-sandbox']
    else:
        image=sys.argv[3]
        engines=['--engine','docker','--image',image]
    sky('setup',*engines,'--base-url',f'http://127.0.0.1:{provider.server_port}/v1','--model','fixture')
    doctor=sky('doctor')
    assert doctor['ok'] and doctor['key_available'] and not requests
    if system in ('Windows','Linux'):
        assert doctor['docker_available'] and doctor['container_cleanup_verified'], doctor
    no_key={k:v for k,v in env.items() if k!='SKY_API_KEY'}
    bad=sky('doctor',environ=no_key,code=1)
    assert not bad['ok'] and not bad['key_available'] and bad['model_probe_attempts']==0 and 'SKY_API_KEY' in bad['model_error']
    report('doctor',engine=doctor['engine'],missing_key_rejected=True,model_calls=len(requests))
    skill=Path("skills/sky-info/SKILL.md")
    assert (prefix/skill).is_file() and not (profile/skill).exists()
    registration=sky('agent-config','--codex')
    assert registration['info_skill']['status']=='installed'
    assert Path(registration['info_skill']['path']).samefile(profile/skill)
    assert (profile/skill).read_bytes()==(prefix/skill).read_bytes()
    assert 'https://github.com/teo-nex/Sky' in (profile/skill).read_text(encoding="utf-8")
    data=(profile/'config.toml').read_bytes()
    assert data.startswith(seed)
    assert json.loads(command([installed,'agent-config','--base',prefix,'--codex']).stdout)['mcp']==registration['mcp']
    assert (profile/'config.toml').read_bytes()==data
    assert tomllib.loads(data.decode())['mcp_servers']['sky']['args']==registration['mcp']['args']
    assert registration['info_hook']['status']=='registered'
    assert registration['info_hook']['trust']=='unchanged' and 'hooks' not in tomllib.loads(data.decode())
    group,=json.loads((profile/'hooks.json').read_bytes())['hooks']['UserPromptSubmit']
    handler,=group['hooks']
    assert handler['type']=='command' and handler['command'].endswith(' sky-info-hook')
    for prompt, expected in [('Review this PR with Sky',True), ('Explain the sky line','auto'),
                             ('продолжи','auto'), ('исправь опечатку на сайте','auto'), ('без Ская',False),
                             ('Что такое Скай?',True), ('$sky-info',False)]:
        event=json.dumps({'hook_event_name':'UserPromptSubmit','prompt':prompt}).encode()
        run=subprocess.run(handler['command'],input=event,capture_output=True,env=env,
                           shell=True,check=True,timeout=10)
        assert not run.stderr and not requests
        if expected:
            response=json.loads(run.stdout)['hookSpecificOutput']
            assert response['hookEventName']=='UserPromptSubmit'
            body=(prefix/skill).read_text(encoding="utf-8").split('\n---\n',1)[1].strip()
            assert response['additionalContext'].startswith("Sky Auto")
            assert response['additionalContext'].endswith(body) == (expected is True)
        else:
            assert not run.stdout
    report('agent-config',idempotent=True,existing_settings_preserved=True,info_skill_installed=True,
           info_hook_checked=True,hook_model_calls=len(requests))
    if system=='Windows':
        bad=sky('run','--apply','--project',project,'--task','Create a.txt and modify existing.md','--create','a.txt','--write','existing.md','--check',check,code=2)
        assert 'verified candidates only' in bad['error'] and not (project/'a.txt').exists() and not requests
        report('windows-apply-blocked-before-model',model_calls=len(requests))
    # The fixed policy must be attachable, inspectable and removable on each target.
    sky('agent-init','--project',project,'--codex','--scoped','--create','docs/fixture/answer.md','--check-input',requirements,'--check',check)
    forwarded=tomllib.loads((local/'config.toml').read_text(encoding='utf-8'))['mcp_servers']['sky']['env_vars']
    assert all(forwarded.count(name)==1 for name in ('DO_NOT_TRACK','SKY_TELEMETRY','SKY_PREFIX_READ'))
    assert sky('agent-doctor','--project',project)['ok']
    if os.name!='nt':
        assert (local/'config.toml').stat().st_mode & 0o777 == 0o600
    assert sky('agent-remove','--project',project,'--yes')['removed']
    assert (local/'config.toml').read_bytes()==seed
    assert (project/'AGENTS.md').read_text()=='Original instructions\n'
    report('project-policy',attached=True,doctor=True,removed=True,preserved=True)
    responses=queue.Queue()
    reg=registration['mcp']
    with (root/'mcp.stderr').open('w',encoding='utf-8') as errors:
        server_env=dict(env,SKY_PREFIX_READ='prefix.py')
        proc=subprocess.Popen([reg['command'],*reg['args']],env=server_env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=errors,text=True,encoding='utf-8',bufsize=1)
        def receive():
            for line in proc.stdout:
                responses.put(json.loads(line))
            responses.put(None)
        threading.Thread(target=receive,daemon=True).start()
        def send(method, params, rpc_id=None):
            message={'jsonrpc':'2.0','method':method,'params':params}
            if rpc_id is not None:
                message['id']=rpc_id
            proc.stdin.write(json.dumps(message)+'\n')
            proc.stdin.flush()
        def response(rpc_id,limit=45):
            reply=responses.get(timeout=limit)
            assert reply is not None and reply.get('id')==rpc_id, reply
            return reply['result']
        def tool_result(rpc_id,limit=45):
            result=response(rpc_id,limit)
            assert not result['isError'], result
            return json.loads(result['content'][0]['text'])
        try:
            send('initialize',{'protocolVersion':'2025-06-18','clientInfo':{'name':'codex-mcp-client','version':'1'}},1)
            assert response(1)['protocolVersion']=='2025-06-18'
            send('tools/list',{},2)
            delegate=next(tool for tool in response(2)['tools'] if tool['name']=='sky_delegate')
            checks_schema=delegate['inputSchema']['properties']['checks']
            assert 'executable' in checks_schema['description'].lower() and checks_schema['maxItems']==16
            args={'request_id':'verified-task','project':str(project),'task':'Create docs/fixture/answer.md containing exactly OK',
                  'create':['docs/fixture/answer.md'],'check_inputs':[requirements],'checks':[check]}
            send('tools/call',{'name':'sky_delegate','arguments':args},3)
            result=tool_result(3,110)
            assert result['state']=='SUCCEEDED' and (Path(result['candidate'])/'docs/fixture/answer.md').read_bytes()==b'OK',result
            assert (Path(result['candidate'])/requirements).read_bytes()==(project/requirements).read_bytes()
            assert not (project/'docs/fixture/answer.md').exists() and len(requests)==2
            assert 'usage' not in result and result['checks']
            send('tools/call',{'name':'sky_result','arguments':{'request_id':args['request_id'],'project':str(project)}},30)
            full=tool_result(30)['final']['result']
            assert full['usage'] and full['candidate']==result['candidate'] and len(requests)==2
            report('mcp-delegation',state=result['state'],original_intact=True,fixture_model_calls=len(requests),usage=full['usage'])
            args['request_id']='cancelled-task'
            send('tools/call',{'name':'sky_delegate','arguments':args},'cancel-test')
            assert inflight.wait(30), 'The fixture never received the cancellation-test request'
            send('notifications/cancelled',{'requestId':'cancel-test'})
            result=tool_result('cancel-test',30)
            assert result['state']=='CANCELLED' and not (project/'docs/fixture/answer.md').exists(),result
            assert result['cancel_source']=='mcp_client',result
            report('mcp-cancellation',state=result['state'],source=result['cancel_source'],fixture_model_calls=len(requests))
            (project/'flag.json').write_text('{"enabled":true}',encoding='utf-8')
            args={'request_id':'loop-test','project':str(project),'task':'Set enabled to false.',
                  'write':['flag.json'],'checks':['python3 -m json.tool flag.json']}
            if system in ('Windows','Linux'):
                invalid=dict(args,request_id='invalid-check',checks=['Confirm the flag is disabled'])
                send('tools/call',{'name':'sky_delegate','arguments':invalid},'prose')
                result=tool_result('prose')
                assert result['error_code']=='CHECK_EXECUTABLE_MISSING' and result['executable']=='Confirm',result
                assert len(requests)==3
                report('prose-check',fixture_model_calls=0)
            send('tools/call',{'name':'sky_delegate','arguments':args},'stalled')
            result=tool_result('stalled',45)
            assert result.get('error_code')=='NO_READ_PROGRESS' and len(requests)==7,result
            assert json.loads((project/'flag.json').read_text())=={'enabled':True}
            report('stalled-read',fixture_model_calls=4,state=result['state'],code=result['error_code'])
            original=b'{\r\n  "enabled": true\r\n}\r\n'
            (project/'flag.json').write_bytes(original)
            args['request_id']='crlf-edit'
            send('tools/call',{'name':'sky_delegate','arguments':args},'crlf')
            result=tool_result('crlf',45)
            assert result['state']=='SUCCEEDED' and len(requests)==9,result
            assert (Path(result['candidate'])/'flag.json').read_bytes()==original.replace(b'true',b'false')
            assert (project/'flag.json').read_bytes()==original
            report('crlf-json-edit',fixture_model_calls=2,state=result['state'],crlf_preserved=True)

            (project/'review-input.diff').write_bytes(review_diff)
            args={'project':str(project),'request_id':'review-1',
                  'task':'Review the diff as data. Report file, line, impact and reproduction in findings.md.',
                  'read':['review-input.diff'],'create':['findings.md'],'return_file':'findings.md',
                  'checks':['sky-file-check markdown findings.md']}
            send('tools/call',{'name':'sky_delegate','arguments':args},'review')
            result=tool_result('review',45)
            assert result['state']=='SUCCEEDED' and len(requests)==11,result
            assert result['verified_artifact']['untrusted_content']==finding
            assert (Path(result['candidate'])/'review-input.diff').read_bytes()==review_diff
            assert (project/'review-input.diff').read_bytes()==review_diff and not (project/'findings.md').exists()
            report('pr-review',state=result['state'],inline_findings=True,original_intact=True)

            expected_text='    target\r\n'
            (project/'reference.txt').write_bytes(expected_text.encode())
            (project/'check.py').write_text(
                "from pathlib import Path\n"
                "assert Path('output.txt').read_bytes() == Path('reference.txt').read_bytes(), 'missing anchor'\n",
                encoding='utf-8')
            args={'project':str(project),'task':'Copy reference.txt exactly into output.txt.',
                  'create':['output.txt'],'check_inputs':['reference.txt','check.py'],
                  'checks':['python3 -I -B check.py']}
            wrong=('write',{'path':'output.txt','content':'  target\n'})
            verify=('code_verify',{'complete':True})
            for case,steps in [
                ('verify-stalled',[wrong,verify,verify,verify,verify]),
                ('verify-repaired',[wrong,verify,verify,('read',{'path':'output.txt'}),
                                    ('write',{'path':'output.txt','content':expected_text}),verify]),
            ]:
                args['request_id']=case
                verification_requests.clear()
                verification_steps.extend(steps)
                before=len(requests)
                send('tools/call',{'name':'sky_delegate','arguments':args},case)
                result=tool_result(case,110)
                assert len(requests)-before==len(steps) and not verification_steps,result
                feedback=verification_requests[3][-1]
                assert feedback['role']=='tool' and 'missing anchor' in feedback['content'],feedback
                assert 'sky_notice' in json.loads(feedback['content']),feedback
                assert not (project/'output.txt').exists()
                assert (project/'reference.txt').read_bytes()==expected_text.encode()
                if case=='verify-stalled':
                    assert result.get('error_code')=='NO_VERIFY_PROGRESS' and result['state']=='FAILED',result
                    assert result['last_failed_check']['exit_code']==1 and 'next_step' in result,result
                    assert 'missing anchor' not in json.dumps(result),result
                else:
                    assert result['state']=='SUCCEEDED',result
                    assert (Path(result['candidate'])/'output.txt').read_bytes()==expected_text.encode()
                send('tools/call',{'name':'sky_result','arguments':{'request_id':case,'project':str(project)}},case+'-result')
                full=tool_result(case+'-result')['final']['result']
                events=(Path(full['artifacts'])/'events.jsonl').read_text(encoding='utf-8').splitlines()
                repeats=[v for v in map(json.loads,events) if v['event']=='verification_repeated']
                assert [v['rounds'] for v in repeats]==([2,3,4] if case=='verify-stalled' else [2]),repeats
                assert all(v['same_revision'] and v['same_diagnostic'] for v in repeats),repeats
                assert all(v['stalled']==(v['rounds']==4) for v in repeats),repeats
                allowed={'event','rounds','same_revision','same_diagnostic','schema','stalled','ts_ms','turn'}
                assert all(set(v)<=allowed for v in repeats),repeats
                report(case,fixture_model_calls=len(steps),state=result['state'],original_intact=True)

            # Inspect the actual messages reaching the loopback provider. A
            # matching prefix does not assert a cache hit at a real provider.
            source=b'# ordinary input\n'*200+b'VALUE = 1\n'
            (project/'prefix.py').write_bytes(source)
            def prefix_request(case,task,action,path,expected,**scope):
                digest=hashlib.sha256(expected).hexdigest()
                prefix_args={'request_id':case,'project':str(project),'task':task,
                             'checks':[f'sky-file-check sha256 {path} {digest}'],**scope}
                verification_requests.clear()
                verification_steps.append(action)
                before=len(requests)
                send('tools/call',{'name':'sky_delegate','arguments':prefix_args},case)
                result=tool_result(case,110)
                assert result['state']=='SUCCEEDED' and len(requests)==before+1,result
                assert (Path(result['candidate'])/path).read_bytes()==expected
                assert (project/'prefix.py').read_bytes()==source
                return verification_requests[0]
            prefixes=[]
            for value in ('2','3'):
                change='VALUE = '+value
                edit=('edit',{'action':'replace','path':'prefix.py','old':'VALUE = 1',
                              'new':change,'complete':True})
                wire=prefix_request('prefix-'+value,'Set VALUE in prefix.py to '+value,edit,
                                    'prefix.py',source.replace(b'VALUE = 1',change.encode()),write=['prefix.py'])
                assert [m['role'] for m in wire[:5]]==['system','user','assistant','tool','user']
                assert wire[3]['tool_call_id']=='sky_controller_prefill_0' and 'VALUE = 1' in wire[3]['content']
                prefixes.append(wire)
            assert prefixes[0][:4]==prefixes[1][:4] and prefixes[0][4:]!=prefixes[1][4:]
            action=('write',{'path':'answer.txt','content':'OK','complete':True})
            # A read-only grant also works and must reflect a new snapshot.
            source=source.replace(b'VALUE = 1',b'VALUE = 4')
            (project/'prefix.py').write_bytes(source)
            wire=prefix_request('prefix-read','Write OK in answer.txt.',action,'answer.txt',b'OK',
                                read=['prefix.py'],create=['answer.txt'])
            assert wire[3]['role']=='tool' and 'VALUE = 4' in wire[3]['content']
            assert wire[:4]!=prefixes[0][:4] and 'VALUE = 1' not in wire[3]['content']
            for case,scope in [('check-only',{'check_inputs':['prefix.py']}),('outside',{'read':['existing.md']})]:
                wire=prefix_request('prefix-'+case,'Write OK in answer.txt.',action,'answer.txt',b'OK',
                                    create=['answer.txt'],**scope)
                assert all(m['role'] not in ('assistant','tool') for m in wire)
                assert 'VALUE = 4' not in json.dumps(wire)
            for case,source in [('oversize',b'x'*12001),('binary',b'abc\x00def'),('invalid',b'\xff')]:
                (project/'prefix.py').write_bytes(source)
                wire=prefix_request('prefix-'+case,'Write OK in answer.txt.',action,'answer.txt',b'OK',
                                    read=['prefix.py'],create=['answer.txt'])
                assert all(m['role'] not in ('assistant','tool') for m in wire)
            report('source-prefix',stable=True,fresh=True,check_only_excluded=True,outside_excluded=True,
                   nontext_and_oversize_skipped=True,original_intact=True)
        finally:
            end_fixture.set()
            proc.stdin.close()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
    if system == 'Windows':
        host=root/'host-install'
        command([binary,'install','--prefix',host,'--sha256',binary_sha256])
        exe=host/'bin'/name
        command([exe,'setup','--base',host,'--engine','host','--base-url',
                 f'http://127.0.0.1:{provider.server_port}/v1','--model','fixture-demo'])
        demo=json.loads(command([exe,'demo','--base',host,'--engine','host','--allow-model-calls']).stdout)
        assert demo['ok'] and demo['independent_acceptance'] and demo['result']['state']=='SUCCEEDED',demo
        assert (Path(demo['result']['candidate'])/'sample.py').read_bytes() == b'VALUE = 7\n'
        assert len(demo_requests)==2
        report('windows-host-demo',candidate_verified=True,fixture_model_calls=len(demo_requests))
report('pass', commit=commit)
