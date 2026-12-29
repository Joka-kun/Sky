"""Credential-free common OCI executor for the isolated Sky comparison build."""
from __future__ import annotations
import json, math, os
from pathlib import Path
import shlex, signal, sys, time, uuid

from prepare import D, W, inventory, save
sys.path.insert(0,str(W/'vendor/mini-swe-agent/src'))
os.environ.update(MSWEA_GLOBAL_CONFIG_DIR=str(W/'isolated-mini-config'),MSWEA_SILENT_STARTUP='1')
from oci_environment import OCIEnvironment


def main():
    start = time.monotonic()
    req = json.load(sys.stdin)
    assert set(req) == {'schema','argv','cwd','workspace','scratch','timeout'} and req['schema'] == 1
    project, scratch = Path(req['workspace']), Path(req['scratch'])
    for p in [project, scratch]:
        assert p.is_absolute() and p.resolve(strict=True) == p and p.is_relative_to(D)
    argv = req['argv']
    assert (isinstance(argv,list) and argv[0] == 'python3' and argv[1:-1] in [['-I','-c'],['-I','-B','-c']]
            and all(isinstance(a,str) and '\0' not in a and len(a)<=4000 for a in argv))
    assert req['cwd'] == '.' and 0 < req['timeout'] <= 120
    # Operator-side Podman config is read only; no host path/credential enters OCI.
    os.environ.update(HOME=str(Path.home()), PATH='/opt/homebrew/bin:/usr/bin:/bin',
                      PYTHONDONTWRITEBYTECODE='1', TMPDIR=str(scratch))
    root = scratch / ('oci-' + uuid.uuid4().hex)
    before = inventory(project)
    save(root / 'REQUEST.json', req)
    receipt = {'exit_code':None,'timed_out':False,'wall_seconds':0.0,
               'stdout':'','stderr':'','output_truncated':False}
    env = None
    def terminate(*_):
        raise TimeoutError('Sky command cancelled or deadline reached')
    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGINT, terminate)
    try:
        env = OCIEnvironment(project,root/'environment',timeout=40,
                             root_seconds=min(600,max(1,math.ceil(req['timeout']))))
        remaining = req['timeout'] - (time.monotonic()-start)
        if remaining <= 0:
            raise TimeoutError('Command setup exhausted timeout')
        result = env.execute(shlex.join(argv), timeout=remaining)
        text = result['output']
        receipt.update(exit_code=result['returncode'],timed_out=result['extra']['timed_out'],
                       stdout=text[:12000],output_truncated=len(text)>12000 or result['extra']['output_limited'])
        if not env.scope_valid or inventory(project) != before:
            receipt.update(exit_code=None,stderr='Read-only Sky check changed workspace')
    except BaseException as exc:
        receipt.update(exit_code=None,timed_out=isinstance(exc,TimeoutError),stderr=type(exc).__name__+': '+str(exc)[:1500])
    finally:
        signal.signal(signal.SIGTERM,signal.SIG_IGN)
        signal.signal(signal.SIGINT,signal.SIG_IGN)
        if env:
            try: env.close()
            except BaseException as exc:receipt.update(exit_code=None,stderr='OCI cleanup failed: '+type(exc).__name__)
        receipt['wall_seconds']=time.monotonic()-start
        save(root/'RESULT.json',receipt)
    print(json.dumps(receipt))


if __name__=='__main__': main()
