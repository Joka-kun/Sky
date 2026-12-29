"""Fixed native Windows Python313 helper; six-field stdin/stdout and marker cancel."""
from __future__ import annotations

import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid

# Python -I omits the script directory. Import only the adjacent pinned runtime.
_trusted_sibling = str(Path(__file__).resolve(strict=True).parent)
sys.path.insert(0, _trusted_sibling)
try:
    from oci_environment import (CancellationRequested, OCIEnvironment, PROFILE,
                                 canonical_path, inventory, load_profile,
                                 marker_present, save, validate_cancel_path)
    from check_output import present
finally:
    if sys.path[0] == _trusted_sibling:
        del sys.path[0]

FIXED_DEPLOYMENT = str(Path(__file__).resolve())
FIXED_PYTHON = r'C:\Program Files\Python313\python.exe'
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
    if (request['cwd'] != '.' or type(request['timeout']) not in (int, float)
            or not math.isfinite(request['timeout']) or not 0 < request['timeout'] <= 120):
        raise ValueError('cwd=. and finite timeout in (0,120] required')
    project, scratch = canonical_path(request['workspace']), canonical_path(request['scratch'])
    allowed = Path(profile['allowed_workspace_root'])
    if (not project.is_dir() or not scratch.is_dir() or not project.is_relative_to(allowed)
            or not scratch.is_relative_to(allowed) or project.is_relative_to(scratch) or scratch.is_relative_to(project)):
        raise ValueError('Existing disjoint project/scratch beneath registered root required')
    return project, scratch


def run_request(request, profile=PROFILE, *, environment_factory=OCIEnvironment, cancel_path=None):
    started = time.monotonic()
    receipt = {'exit_code': None, 'timed_out': False, 'wall_seconds': 0.0,
               'stdout': '', 'stderr': '', 'output_truncated': False}
    env, root, before, project, marker = None, None, None, None, None
    cleanup_succeeded, operational_failure, timed_reason = True, False, False
    try:
        profile = load_profile(profile)
        project, scratch = validate_request(request, profile)
        if cancel_path is None:
            raise ValueError('SKY_OCI_CANCEL_PATH is required')
        marker = validate_cancel_path(cancel_path, scratch)
        before = inventory(project)
        root = scratch / ('oci-' + uuid.uuid4().hex)
        root.mkdir(mode=0o700)
        save(root / 'REQUEST.json', request)
        if marker_present(marker):
            exc = CancellationRequested('Cancellation marker present before setup')
            exc.cleanup_succeeded = True
            raise exc
        cleanup_succeeded = False
        env = environment_factory(project, root / 'environment', profile=profile, timeout=40,
                                  root_seconds=max(1, math.ceil(request['timeout'])),
                                  readonly=True, cancel_path=marker)
        remaining = request['timeout'] - (time.monotonic() - started)
        if remaining <= 0:
            raise TimeoutError('Command setup exhausted timeout')
        result = env.execute_argv(request['argv'], timeout=remaining)
        output, limited = present(result['output'], result['extra']['output_limited'], root)
        receipt.update(exit_code=result['returncode'], timed_out=result['extra']['timed_out'],
                       stdout=output, output_truncated=limited)
        if not env.scope_valid or inventory(project) != before:
            operational_failure = True
            receipt.update(exit_code=None, stderr='Readonly snapshot or host workspace changed')
    except BaseException as exc:
        timed_reason = isinstance(exc, (TimeoutError, subprocess.TimeoutExpired))
        if env is None:
            cleanup_succeeded = getattr(exc, 'cleanup_succeeded', cleanup_succeeded)
        operational_failure |= not timed_reason
        receipt.update(exit_code=0 if timed_reason else None, timed_out=timed_reason,
                       stderr=type(exc).__name__ + ': ' + str(exc)[:1500])
    finally:
        if env is not None:
            try:
                env.close()
                cleanup_succeeded = True
            except BaseException as exc:
                cleanup_succeeded = False
                operational_failure = True
                receipt.update(exit_code=None, stderr='OCI cleanup failed: ' + type(exc).__name__)
        if before is not None and project is not None:
            try:
                if inventory(project) != before:
                    operational_failure = True
                    receipt.update(exit_code=None, stderr='Host workspace changed during readonly Sky check')
            except BaseException as exc:
                operational_failure = True
                receipt.update(exit_code=None, stderr='Cannot verify unchanged host workspace: ' + type(exc).__name__)
        try:
            if marker_present(marker) and not operational_failure:
                timed_reason = True
                receipt.update(exit_code=0, timed_out=True)
        except BaseException as exc:
            operational_failure = True
            receipt.update(exit_code=None, stderr='Cancellation path invalid: ' + type(exc).__name__)
        if not cleanup_succeeded or operational_failure:
            receipt['exit_code'] = None
        receipt['wall_seconds'] = time.monotonic() - started
        if root is not None:
            save(root / 'HELPER-PROVENANCE.json', {'cleanup_succeeded': cleanup_succeeded,
                 'timed_reason': timed_reason, 'operational_failure': operational_failure,
                 'cancel_path': str(marker) if marker is not None else None,
                 'host_workspace_unchanged': not operational_failure and before is not None,
                 'model_calls': 0, 'host_fallback': False})
            save(root / 'RESULT.json', receipt)
    assert set(receipt) == FIELDS
    return receipt


def helper_exit_status(receipt):
    return 0 if receipt['exit_code'] is not None else 1


def main():
    try:
        if os.name == 'nt' and Path(__file__).resolve(strict=True) != Path(FIXED_DEPLOYMENT):
            raise ValueError('Helper must run from the registered fixed Windows path')
        raw = sys.stdin.buffer.read(65537)
        if len(raw) > 65536:
            raise ValueError('Input JSON exceeds 65536 bytes')
        request = json.loads(raw)
        receipt = run_request(request, cancel_path=os.environ.get('SKY_OCI_CANCEL_PATH'))
    except BaseException as exc:
        receipt = {'exit_code': None, 'timed_out': isinstance(exc, (TimeoutError, subprocess.TimeoutExpired)),
                   'wall_seconds': 0.0, 'stdout': '',
                   'stderr': type(exc).__name__ + ': ' + str(exc)[:1500], 'output_truncated': False}
    # The native caller reads UTF-8 bytes. ASCII JSON is valid UTF-8 under every
    # Windows pipe code page, including CP1251; decoded log text is preserved.
    print(json.dumps(receipt, ensure_ascii=True), flush=True)
    return helper_exit_status(receipt)


if __name__ == '__main__':
    raise SystemExit(main())
