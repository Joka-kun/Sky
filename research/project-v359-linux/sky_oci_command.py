"""Fixed v351 Linux Sky helper. stdin schema1, stdout exactly six legacy fields."""
from __future__ import annotations

import json
import math
from pathlib import Path
import signal
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from oci_environment import OCIEnvironment, PROFILE, canonical_path, inventory, load_profile, save

FIXED_DEPLOYMENT = '/opt/sky/study/v359/runtime/sky_oci_command.py'
FIELDS = frozenset(('exit_code', 'timed_out', 'wall_seconds', 'stdout', 'stderr', 'output_truncated'))


def validate_request(request, profile):
    if not isinstance(request, dict) or set(request) != {'schema', 'argv', 'cwd', 'workspace', 'scratch', 'timeout'}:
        raise ValueError('Exact schema/argv/cwd/workspace/scratch/timeout fields required')
    if type(request['schema']) is not int or request['schema'] != 1:
        raise ValueError('schema=1 required')
    argv = request['argv']
    if (not isinstance(argv, list) or len(argv) not in (4, 5) or argv[0] != 'python3'
            or argv[1:-1] not in (['-I', '-c'], ['-I', '-B', '-c'])
            or not all(isinstance(a, str) and '\0' not in a and len(a) <= 4000 for a in argv)):
        raise ValueError('Only python3 -I [-B] -c CODE is allowed')
    if request['cwd'] != '.' or type(request['timeout']) not in (int, float) or not math.isfinite(request['timeout']) or not 0 < request['timeout'] <= 120:
        raise ValueError('cwd=. and finite timeout in (0,120] required')
    project, scratch = canonical_path(request['workspace']), canonical_path(request['scratch'])
    allowed = Path(profile['allowed_workspace_root'])
    if (not project.is_dir() or not scratch.is_dir() or not project.is_relative_to(allowed)
            or not scratch.is_relative_to(allowed) or project.is_relative_to(scratch) or scratch.is_relative_to(project)):
        raise ValueError('Existing disjoint project/scratch below registered root required')
    return project, scratch


def run_request(request, profile=PROFILE, *, environment_factory=OCIEnvironment, cleanup_signal_guard=False):
    started = time.monotonic()
    receipt = {'exit_code': None, 'timed_out': False, 'wall_seconds': 0.0,
               'stdout': '', 'stderr': '', 'output_truncated': False}
    env, root, before, project = None, None, None, None
    try:
        profile = load_profile(profile)
        project, scratch = validate_request(request, profile)
        before = inventory(project)
        root = scratch / ('oci-' + uuid.uuid4().hex)
        root.mkdir(mode=0o700)
        save(root / 'REQUEST.json', request)
        env = environment_factory(project, root / 'environment', profile=profile, timeout=40,
                                  root_seconds=max(1, math.ceil(request['timeout'])), readonly=True)
        remaining = request['timeout'] - (time.monotonic() - started)
        if remaining <= 0:
            raise TimeoutError('Command setup exhausted timeout')
        result = env.execute_argv(request['argv'], timeout=remaining)
        output = result['output']
        receipt.update(exit_code=result['returncode'], timed_out=result['extra']['timed_out'],
                       stdout=output[:12000], output_truncated=len(output) > 12000 or result['extra']['output_limited'])
        if not env.scope_valid or inventory(project) != before:
            receipt.update(exit_code=None, stderr='Read-only Sky check changed snapshot or host workspace')
    except BaseException as exc:
        receipt.update(exit_code=None, timed_out=isinstance(exc, TimeoutError),
                       stderr=type(exc).__name__ + ': ' + str(exc)[:1500])
    finally:
        if cleanup_signal_guard:
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
            signal.signal(signal.SIGINT, signal.SIG_IGN)
        if env is not None:
            try:
                env.close()
            except BaseException as exc:
                receipt.update(exit_code=None, stderr='OCI cleanup failed: ' + type(exc).__name__)
        if before is not None and project is not None:
            try:
                if inventory(project) != before:
                    receipt.update(exit_code=None, stderr='Host workspace changed during readonly Sky check')
            except BaseException as exc:
                receipt.update(exit_code=None, stderr='Cannot verify unchanged host workspace: ' + type(exc).__name__)
        receipt['wall_seconds'] = time.monotonic() - started
        if root is not None:
            save(root / 'RESULT.json', receipt)
    assert set(receipt) == FIELDS
    return receipt


def main():
    def terminate(*_):
        raise TimeoutError('Sky command cancelled or deadline reached')

    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGINT, terminate)
    try:
        raw = sys.stdin.buffer.read(65537)
        if len(raw) > 65536:
            raise ValueError('Input JSON exceeds 65536 bytes')
        request = json.loads(raw)
        receipt = run_request(request, cleanup_signal_guard=True)
    except BaseException as exc:
        receipt = {'exit_code': None, 'timed_out': isinstance(exc, TimeoutError), 'wall_seconds': 0.0,
                   'stdout': '', 'stderr': type(exc).__name__ + ': ' + str(exc)[:1500], 'output_truncated': False}
    print(json.dumps(receipt, ensure_ascii=False), flush=True)


if __name__ == '__main__':
    main()
