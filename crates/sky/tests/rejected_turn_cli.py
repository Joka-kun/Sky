# Sky by NEXCORE · Created by Teo
# Copyright (c) 2026 Teo
# SPDX-License-Identifier: MPL-2.0
"""Offline CLI checks for bounded correction of wholly rejected tool-call turns."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--heartbeat', action='store_true', help='Also check empty SSE events after terminal finish')
    parser.add_argument('--denied-read-recovery', action='store_true', help='Deprecated no-op: denied read/search recovery is always enabled')
    parser.add_argument('--reasoning-only', action='store_true', help='Check authentic reasoning-only length continuations')
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    assert not args.output.exists(), 'output must be new'
    base = Path(tempfile.mkdtemp(prefix='sky-rejected-turn-', dir=str(Path(tempfile.gettempdir()).resolve())))
    os.chmod(base, 0o700)
    rows = []
    first_context_length = None
    scenarios = {
        'once': ['invalid', 'read', 'stop'],
        'twice_nonconsecutive': ['invalid', 'read', 'invalid', 'stop'],
        'third_rejected': ['invalid', 'invalid', 'invalid'],
        'one_turn_budget': ['invalid'],
        'two_turn_budget': ['invalid', 'invalid'],
        'context_limit': ['invalid'],
        'mixed_batch_atomic': ['mixed', 'read', 'stop'],
        'bad_finish': ['bad_finish'],
        'incomplete_response': ['incomplete', 'read', 'stop'],
        'incomplete_tool_response': ['incomplete_tool', 'read', 'stop'],
        'unknown_command': ['unknown_command'],
        'hidden_command_schema': ['unknown_command', 'read', 'stop'],
        'foreign_read': ['foreign_read', 'read', 'stop'],
        'pre_cancel': [],
        'zero_tool_budget': ['invalid', 'read'],
    }
    expected_error = {
        'third_rejected': 'INVALID_TURN',
        'one_turn_budget': 'TURN_BUDGET_EXCEEDED',
        'two_turn_budget': 'TURN_BUDGET_EXCEEDED',
        'context_limit': 'CONTEXT_LIMIT',
        'bad_finish': 'PROTOCOL_ERROR',
        'unknown_command': 'TOOL_FAILED',
        'pre_cancel': 'CANCELLED',
        'zero_tool_budget': 'TOOL_BUDGET_EXCEEDED',
    }
    if args.reasoning_only:
        assert not args.heartbeat and not args.denied_read_recovery
        scenarios = {'reasoning_once':['reasoning_only','read','stop'],
                     'reasoning_pressure':['reasoning_only','read','stop'],
                     'reasoning_twice':['reasoning_only','reasoning_only','read','stop'],
                     'reasoning_third':['reasoning_only','reasoning_only','reasoning_only'],
                     'reasoning_with_text':['reasoning_text','read','stop']}
        expected_error = {'reasoning_third':'OUTPUT_LIMIT'}
    if args.denied_read_recovery:
        # Denied read/search recovery is now the default. Keep the flag as a
        # no-op for older CI invocations that still pass it.
        assert 'foreign_read' not in expected_error
    if args.heartbeat:
        for suffix in ('empty', 'empty_null_usage', 'empty_multiple', 'content', 'tool', 'index',
                       'finish', 'role', 'missing_delta', 'usage', 'extra_choice', 'missing_done'):
            scenarios['heartbeat_' + suffix] = ['heartbeat_' + suffix]
            if not suffix.startswith('empty'):
                expected_error['heartbeat_' + suffix] = 'PROTOCOL_ERROR'
    for name, sequence in scenarios.items():
        directory = base / name
        directory.mkdir(mode=0o700)
        project = directory / 'source'
        project.mkdir(mode=0o700)
        (project / 'sample.txt').write_text('SAFE\n')
        (project / 'TASK.md').write_text('Read sample.txt. Keep its contents unchanged.\n')
        budget = dict(model_calls=20, tool_calls=64, seconds=900, context_chars=128000)
        draft = dict(schema_version=2, task_id='rejected-turn-' + name,
                     goal='Read sample.txt and preserve it.', inputs=['sample.txt', 'TASK.md'],
                     scope={'write': ['sample.txt']}, checks=['qa'], commands=['build'],
                     context={'summary': 'Synthetic offline CLI fixture.'},
                     requirements=[dict(text='Read sample.txt without changing its contents.', source='TASK.md', checks=['qa'])],
                     budgets=budget)
        check = dict(id='qa', argv=['python3', '-B', '-c', 'pass'], cwd='.', timeout=10)
        policy = dict(read=draft['inputs'], write=['sample.txt'], checks=[check],
                      commands=[dict(check, id='build')], budgets=budget)
        if name == 'unknown_command':
            # Keep code_run exposed: this case tests dispatch denial, not schema hiding.
            policy['commands'][0]['argv'] = ['python3', '-B', '-c', 'print("COMMAND_MUST_NOT_RUN")']
        request = dict(messages=[dict(role='user', content='Execute the sealed task contract.')],
                       limits=dict(max_turns=20, max_tool_calls=64, max_context_bytes=128000),
                       timeout_ms=30000, cancelled=name == 'pre_cancel')
        if name in ('one_turn_budget', 'two_turn_budget'):
            request['limits']['max_turns'] = 1 if name == 'one_turn_budget' else 2
        if name == 'reasoning_pressure':
            assert first_context_length is not None
            # The normal 16 KiB tail cannot fit. A short tail, feedback and
            # a real read still fit in the original history budget.
            request['limits']['max_context_bytes'] = first_context_length + 6000
        if name == 'context_limit':
            assert first_context_length is not None
            # Different task IDs are not sent to the model. The briefing is identical.
            # Leave room for the canonical names hidden by the wire aliases.
            # The rejection feedback still exceeds this margin. Exact byte
            # boundaries are covered by the Rust canonical-history tests.
            request['limits']['max_context_bytes'] = first_context_length + 128
        if name == 'zero_tool_budget':
            request['limits']['max_tool_calls'] = 0
        for stem, value in [('draft', draft), ('operator', policy), ('request', request)]:
            (directory / (stem + '.json')).write_text(json.dumps(value))
        env = dict(PATH=os.environ.get('PATH', ''), HOME=str(directory), LANG='C', SKY_REVIEW_KEY='loopback-synthetic')
        if os.name == 'nt':
            for variable in ['SystemRoot', 'WINDIR', 'TEMP', 'TMP']:
                if variable in os.environ:
                    env[variable] = os.environ[variable]
        seal = subprocess.run([str(binary), 'contract', 'seal', '--contract', str(directory / 'draft.json'),
                               '--project', str(project), '--operator', str(directory / 'operator.json')],
                              env=env, capture_output=True, timeout=20)
        sealed = json.loads(seal.stdout)
        assert sealed['ok'], sealed
        (directory / 'task.contract').write_text(json.dumps(sealed['contract']))
        received = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *unused):
                pass

            def do_POST(self):
                received.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
                assert len(received) <= len(sequence), (name, len(received))
                action = sequence[len(received) - 1]
                message = dict(role='assistant', content='Fixture completed.')
                finish = 'stop'

                def call(tool, arguments, index=0):
                    return dict(index=index, id=f'call_{len(received)}_{index}', type='function',
                                function=dict(name={'code_read':'read','code_change':'edit'}.get(tool,tool), arguments=json.dumps(arguments)))

                calls = []
                if action in ('invalid', 'mixed'):
                    calls = [call('malformed_tool_call', {'diagnostic': 'UNTRUSTED_PROVIDER_SENTINEL'})]
                    if action == 'mixed':
                        # This otherwise valid terminal action must not execute before rejection.
                        calls = [call('code_task', {'action': 'finish', 'text': 'must not run'}),
                                 call('malformed_tool_call', {}, 1)]
                elif action == 'read':
                    calls = [call('code_read', {'path': 'sample.txt'})]
                elif action == 'unknown_command':
                    calls = [call('code_run', {'id': 'not_granted'})]
                elif action == 'foreign_read':
                    calls = [call('code_read', {'path': 'outside.txt'})]
                elif action == 'bad_finish':
                    calls = [call('malformed_tool_call', {})]
                    finish = 'stop'
                elif action in ('incomplete', 'incomplete_tool'):
                    finish = 'length'
                    message['content'] = 'UNTRUSTED_PROVIDER_SENTINEL'
                    if action == 'incomplete_tool':
                        calls = [call('code_read', {'path': 'outside.txt'})]
                if action in ('reasoning_only','reasoning_text'):
                    finish = 'length'
                    message['content'] = '' if action == 'reasoning_only' else 'Authentic partial text.'
                    message['reasoning_content'] = 'AUTHENTIC_SCRIPTED_REASONING_ONLY'
                    if name == 'reasoning_pressure':
                        message['reasoning_content'] = 'длинный фрагмент ' * 500 + message['reasoning_content']
                if calls:
                    message['tool_calls'] = calls
                    if action != 'incomplete_tool':
                        message['content'] = ''
                    if action not in ('bad_finish', 'incomplete_tool'):
                        finish = 'tool_calls'
                event = dict(id='fixture', object='chat.completion.chunk', model='fixture',
                             choices=[dict(index=0, delta=message, finish_reason=finish)],
                             usage=dict(prompt_tokens=1, completion_tokens=1, total_tokens=2))
                events = [event]
                if action.startswith('heartbeat_'):
                    delta = {}
                    choice = dict(index=0, delta=delta, finish_reason=None)
                    heartbeat = dict(id='chatcmpl-keepalive', object='chat.completion.chunk', created=0,
                                     model='keepalive', choices=[choice])
                    suffix = action.removeprefix('heartbeat_')
                    if suffix == 'content':
                        delta['content'] = 'UNTRUSTED_PROVIDER_SENTINEL'
                    if suffix == 'tool':
                        delta['tool_calls'] = [call('code_read', {'path': 'sample.txt'})]
                    if suffix == 'index':
                        choice['index'] = 1
                    if suffix == 'finish':
                        choice['finish_reason'] = 'stop'
                    if suffix == 'role':
                        delta['role'] = 'assistant'
                    if suffix == 'missing_delta':
                        del choice['delta']
                    if suffix == 'usage':
                        heartbeat['usage'] = dict(prompt_tokens=999, completion_tokens=999, total_tokens=1998)
                    if suffix == 'empty_null_usage':
                        heartbeat['usage'] = None
                    if suffix == 'extra_choice':
                        choice['unexpected'] = 'no'
                    events.append(heartbeat)
                    if suffix == 'empty_multiple':
                        events.extend([heartbeat] * 5)
                ending = '' if action == 'heartbeat_missing_done' else 'data: [DONE]\n\n'
                data = (''.join('data: ' + json.dumps(value) + '\n\n' for value in events) + ending).encode()
                self.send_response(200)
                self.send_header('Content-Type', 'text/event-stream')
                self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        config = dict(base_url=f'http://127.0.0.1:{server.server_port}/v1', model='fixture',
                      api_key_env='SKY_REVIEW_KEY', max_output_tokens=128, reasoning_effort='low')
        (directory / 'client.json').write_text(json.dumps(config))
        try:
            run = subprocess.run([str(binary), 'model', '--contract', str(directory / 'task.contract'),
                                  '--project', str(project), '--operator', str(directory / 'operator.json'),
                                  '--state', str(directory / 'state'), '--config', str(directory / 'client.json'),
                                  '--request', str(directory / 'request.json')], env=env, capture_output=True, timeout=40)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(5)
        (directory / 'stdout.json').write_bytes(run.stdout)
        (directory / 'stderr.txt').write_bytes(run.stderr)
        (directory / 'requests.json').write_text(json.dumps(received, indent=2))
        result = json.loads(run.stdout)
        assert result.get('error') == expected_error.get(name), (name, result)
        assert len(received) == len(sequence), (name, len(received), len(sequence), result)
        assert (project / 'sample.txt').read_text() == 'SAFE\n'
        candidate = directory / 'state/prepared/workspace/sample.txt'
        if candidate.exists():
            assert candidate.read_text() == 'SAFE\n'
        assert not (project / 'outside.txt').exists()
        for payload in received:
            wire = json.dumps(payload['messages'])
            assert 'malformed_tool_call' not in wire
            if name not in ('incomplete_response', 'incomplete_tool_response'):
                assert 'UNTRUSTED_PROVIDER_SENTINEL' not in wire
        if name in ('incomplete_response', 'incomplete_tool_response'):
            # A length response retains its authentic partial assistant content,
            # while none of its incomplete tool calls become executable history.
            retained = received[1]['messages']
            assert any(m.get('role') == 'assistant' and m.get('content') == 'UNTRUSTED_PROVIDER_SENTINEL'
                       and not m.get('tool_calls') for m in retained)
            assert all('outside.txt' not in json.dumps(p['messages']) for p in received)
        if args.reasoning_only:
            for payload in received[1:]:
                retained=[m for m in payload['messages'] if m.get('role')=='assistant'
                          and m.get('reasoning_content', '').endswith('AUTHENTIC_SCRIPTED_REASONING_ONLY')]
                assert retained, 'AUTHENTIC_REASONING_MISSING'
                for m in retained:
                    assert m['content'] == ('Authentic partial text.' if name=='reasoning_with_text' else None), 'REASONING_ONLY_CONTENT_WAS_DROPPABLE_EMPTY_STRING'
                    assert not m.get('tool_calls')
                    if name == 'reasoning_pressure':
                        assert m['reasoning_content'].startswith('[earlier reasoning omitted]')
                        assert len(m['reasoning_content'].encode()) <= 1024
                    else:
                        assert m['reasoning_content'] == 'AUTHENTIC_SCRIPTED_REASONING_ONLY'
            assert result['tools_used']==(0 if name=='reasoning_third' else 1)
            assert len(result['turns'])==len(sequence)
            assert all(t.get('usage') for t in result['turns'])
        if name in ('once', 'reasoning_once'):
            canonical = list(received[0]['messages'])
            assert canonical[0]['content'].count('- read shows a receipt header') == 1
            canonical[0] = dict(canonical[0], content=canonical[0]['content'].replace(
                '- read shows a receipt header', '- code_read shows a receipt header'))
            data = dict(goal=draft['goal'], context_summary=draft['context']['summary'],
                        inputs=draft['inputs'], write_scope=draft['scope']['write'],
                        commands=draft['commands'], checks=draft['checks'], requirements=draft['requirements'])
            # Runtime budgets apply to canonical history, not a shorter outbound view.
            canonical[1] = dict(role='user', content='Task contract data:\n' + json.dumps(
                data, ensure_ascii=False, separators=(',', ':'), sort_keys=True))
            first_context_length = len(json.dumps(canonical, ensure_ascii=False, separators=(',', ':')).encode())
        if name in ('once', 'twice_nonconsecutive', 'mixed_batch_atomic'):
            assert result['tools_used'] == 1, result
            assert sum(t.get('error') == 'INVALID_TURN' for t in result['turns']) == sequence.count('invalid') + sequence.count('mixed')
            assert all(t.get('usage') for t in result['turns']), 'rejected usage lost'
            assert len(received[-1]['messages']) > len(received[0]['messages'])
        if name == 'unknown_command':
            assert any(t['function']['name'] == 'code_run' for t in received[0]['tools'])
            assert result['turns'][0]['tool_results'][0]['code'] == 'COMMAND_DENIED', result
            assert result['tools_used'] == 1 and len(received) == 1
        if name == 'hidden_command_schema':
            assert not any(t['function']['name'] == 'code_run' for t in received[0]['tools'])
            assert result['turns'][0]['error'] == 'INVALID_TURN', result
            assert result['turns'][0]['tool_calls'] == [] and result['turns'][0]['tool_results'] == []
            assert result['tools_used'] == 1 and len(received) == 3, result
        if name == 'foreign_read':
            assert result['tools_used'] == 2 and len(received) == 3, result
            denied = result['turns'][0]['tool_results'][0]
            assert denied['code'] == 'DENIED', result
            projected = [json.loads(m['content']) for m in received[1]['messages']
                         if m.get('role') == 'tool' and json.loads(m['content']).get('code') == 'DENIED']
            assert projected and 'not admitted by the task contract' in projected[0].get('message', ''), result
        if name in ('incomplete_response', 'incomplete_tool_response'):
            assert result['tools_used'] == 1, result
            assert result['turns'][0]['error'] == 'OUTPUT_LIMIT', result
            assert result['turns'][0]['tool_calls'] == [] and result['turns'][0]['tool_results'] == []
            assert all(t.get('usage') for t in result['turns']), 'discarded response usage lost'
        if name in ('third_rejected', 'one_turn_budget', 'two_turn_budget', 'context_limit'):
            assert result['tools_used'] == 0, result
        rows.append(dict(case=name, passed=True, requests=len(received), error=result.get('error'), tools=result.get('tools_used')))
        print(json.dumps(rows[-1]), flush=True)
    args.output.write_text(json.dumps(dict(passed=True, binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                                          checks=rows, base=str(base), external_model_requests=0), indent=2) + '\n')


if __name__ == '__main__':
    main()
