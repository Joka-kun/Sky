"""Mini environment using the existing Sky VM, with no host mounts or model calls.

The image, identities and resource/isolation flags match v177 command roles.
Unlike Sky's read-only check mount, mini needs a writable /work for bash edits.
That deliberate tool-interface difference is exposed in resource_spec(), never
represented as identical mount policy or as live model qualification.
"""
from __future__ import annotations

import base64
import hashlib
import json
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import time
import uuid

SSD = Path('/opt/sky/study')
IMAGE = 'docker.io/library/python@sha256:26730869004e2b9c4b9ad09cab8625e81d256d1ce97e72df5520e806b1709f92'
PROFILE = SSD / 'config/control-profile.json'
OWNER = 'sky-mini-v348'
FILES = {'TASK.md', 'solution.py', 'acceptance.py'}


def resource_spec() -> dict:
    return {'image': IMAGE, 'user': '501:501', 'rootless': True, 'userns': 'keep-id',
            'network': 'none', 'read_only_rootfs': True, 'cap_drop': ['ALL'],
            'no_new_privileges': True, 'pid': 'private', 'ipc': 'private', 'uts': 'private',
            'cgroupns': 'private', 'pids_limit': 128, 'memory': 536870912,
            'memory_swap': 536870912, 'cpu_period': 100000, 'cpu_quota': 100000,
            'tmp_bytes': 16777216, 'scratch_bytes': 268435456, 'user_host_mounts': [],
            'engine_bind_mounts': 'Only six per-container generated read-only identity/shm files; no project or oracle bind',
            'shell': '/bin/sh -c, matching POSIX LocalEnvironment subprocess shell=True default',
            'command_output_limit_bytes': 16777216,
            'work_mount': 'private writable tmpfs, 67108864 bytes, mode 1777; files owned by 501:501',
            'sky_work_mount_difference': 'Sky command checks bind the current workspace read-only; mini bash edits its private writable workspace',
            'production_equivalence_claim': False}


def _regular_snapshot(project: Path) -> dict:
    result = {}
    for p in sorted(project.rglob('*')):
        if p.is_symlink() or not p.is_file():
            raise ValueError('Nonregular fixture path')
        if p.is_file():
            data = p.read_bytes()
            result[p.relative_to(project).as_posix()] = {
                'body': base64.b64encode(data).decode(), 'mode': p.stat().st_mode & 0o777,
                'sha256': hashlib.sha256(data).hexdigest()}
    return result


BOOTSTRAP = r'''
import base64,hashlib,json,os,pathlib,selectors,signal,subprocess,sys,time
p=json.load(sys.stdin); work=pathlib.Path('/work')
if p['op']=='hydrate':
    pathlib.Path('/scratch/home').mkdir(exist_ok=True)
    for name,row in p['files'].items():
        f=work/name; f.write_bytes(base64.b64decode(row['body'])); f.chmod(row['mode'])
    print(json.dumps({'hydrated':True}));sys.exit(0)
if p['op']=='execute':
    proc=subprocess.Popen(['/bin/sh','-c',p['command']],cwd='/work',stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,stderr=subprocess.STDOUT,start_new_session=True)
    timed_out=False; output_limited=False; chunks=[]; output_bytes=0
    selector=selectors.DefaultSelector();selector.register(proc.stdout,selectors.EVENT_READ)
    deadline=time.monotonic()+p['timeout']
    try:
        while selector.get_map():
            if time.monotonic()>=deadline:timed_out=True;break
            ready=selector.select(min(.1,max(.001,deadline-time.monotonic())))
            for key,_ in ready:
                chunk=os.read(key.fileobj.fileno(),65536)
                if not chunk:selector.unregister(key.fileobj);continue
                chunks.append(chunk);output_bytes+=len(chunk)
                if output_bytes>16777216:output_limited=True;break
            if output_limited:break
    finally:
        selector.close()
        # Also reap normal background jobs in the command's process group.
        try:os.killpg(proc.pid,signal.SIGKILL)
        except ProcessLookupError:pass
        proc.wait()
    output=b''.join(chunks)
    reason='Command timed out' if timed_out else ('Command output limit exceeded' if output_limited else '')
    result={'output':output.decode('utf-8','replace'),'returncode':-1 if reason else proc.returncode,
            'exception_info':reason,'timed_out':timed_out,'output_limited':output_limited}
else: result={}
files={}; invalid=[]; total=0
for f in sorted(work.rglob('*')):
    name=f.relative_to(work).as_posix()
    if f.is_symlink() or not f.is_file():invalid.append(name);continue
    if f.is_file():
        size=f.stat().st_size;total+=size
        if len(files)>=128 or size>2097152 or total>4194304:invalid.append(name);continue
        data=f.read_bytes();files[name]={'body':base64.b64encode(data).decode(),
            'mode':f.stat().st_mode&0o777,'sha256':hashlib.sha256(data).hexdigest()}
result.update(files=files,invalid_paths=invalid)
print(json.dumps(result))
'''


class OCIEnvironment:
    def __init__(self, project: Path, artifact_dir: Path, profile: dict | Path = PROFILE,
                 timeout: int = 40, root_seconds: int = 600):
        self.project = Path(project).resolve(strict=True)
        self.artifact_dir = Path(artifact_dir).resolve()
        if not self.project.is_relative_to(SSD) or not self.artifact_dir.is_relative_to(SSD):
            raise ValueError('New workspace and artifacts must be on study SSD')
        if self.artifact_dir.is_relative_to(self.project):
            raise ValueError('Artifacts must not be in agent project')
        if not 1 <= timeout <= 600 or not 1 <= root_seconds <= 1200:
            raise ValueError('Invalid timeout')
        self.profile = dict(profile) if isinstance(profile, dict) else json.loads(Path(profile).read_text())
        for key, expected in {'machine': 'sky-m3b', 'connection': 'sky-m3b', 'image': IMAGE,
                              'guest_uid': 501, 'container_gid': 501, 'host_uid': 501,
                              'seccomp_digest': '4f4c3e4278b510d4512037aa14b0404c982221340fe7b6fe789538911b89d9a7'}.items():
            if self.profile.get(key) != expected:
                raise ValueError('Profile pin mismatch: ' + key)
        self.podman = self.profile['podman']
        if self.podman != '/opt/homebrew/bin/podman':
            raise ValueError('Unexpected podman executable')
        self.before = _regular_snapshot(self.project)
        if set(self.before) != FILES:
            raise ValueError('Only the three frozen public files are admitted')
        self.timeout, self.deadline = timeout, time.monotonic() + root_seconds
        self.artifact_dir.mkdir(parents=True, exist_ok=False)
        (self.artifact_dir / 'tmp').mkdir()
        self.name = 'sky-mini-v348-' + uuid.uuid4().hex
        self.created = self.closed = False
        self.steps = 0
        self.scope_valid = True
        self.invalid_paths = []
        self._save('ENVIRONMENT.json', {'resource_spec': resource_spec(), 'name': self.name,
                    'profile_sha256': hashlib.sha256(json.dumps(self.profile,sort_keys=True).encode()).hexdigest(),
                    'new_model_calls': 0, 'host_stage_used': False, 'vm_configuration_changed': False})
        try:
            self._preflight()
            flags = self._create_argv(root_seconds)
            self._save('CREATE.json', {'argv': flags})
            p = self._podman(flags, 30)
            if p.returncode != 0:
                raise RuntimeError('OCI create failed: ' + p.stderr.decode('utf-8','replace')[:1000])
            self.created = True
            self._json_exec({'op': 'hydrate', 'files': self.before}, 20)
            inspected = json.loads(self._podman(['inspect', self.name], 15).stdout)
            self._save('INSPECT.json', inspected)
            self._attest_spec(inspected[0])
        except BaseException as exc:
            try:
                self.close()
            except BaseException as cleanup_error:
                exc.add_note('Cleanup also failed: ' + str(cleanup_error)[:500])
            raise

    def _save(self, name, value):
        (self.artifact_dir / name).write_text(json.dumps(value, indent=2, ensure_ascii=False) + '\n')

    def _podman(self, argv, timeout, stdin: bytes | None = None):
        env = dict(os.environ)
        env['TMPDIR'] = str(self.artifact_dir / 'tmp')
        proc = subprocess.Popen([self.podman, '--remote', '--connection', 'sky-m3b', *argv],
                                stdin=subprocess.PIPE if stdin is not None else subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, start_new_session=True)
        try:
            out, err = proc.communicate(stdin, timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            out, err = proc.communicate()
            raise subprocess.TimeoutExpired(argv, timeout, output=out, stderr=err)
        return subprocess.CompletedProcess(argv, proc.returncode, out, err)

    def _preflight(self):
        free = {name: os.statvfs(path).f_bavail * os.statvfs(path).f_frsize
                for name, path in {'mac': '/System/Volumes/Data', 'ssd': str(SSD)}.items()}
        if free['mac'] < 5 * 1024**3 or free['ssd'] < 20 * 1024**3:
            raise RuntimeError('Host/SSD reserve below required floor')
        p = self._podman(['info', '--format', '{{json .Host}}'], 15)
        if p.returncode != 0:
            raise RuntimeError('Existing rootless OCI service unavailable')
        info = json.loads(p.stdout)
        if not info['security']['rootless'] or info['arch'] != 'arm64':
            raise RuntimeError('Existing OCI identity does not match')
        p = self._podman(['image', 'inspect', IMAGE], 15)
        if p.returncode != 0:
            raise RuntimeError('Pinned image absent; pulling is forbidden')
        image = json.loads(p.stdout)[0]
        if image.get('Architecture') != 'arm64' or image.get('Os') != 'linux':
            raise RuntimeError('Pinned image platform mismatch')
        self._save('PREFLIGHT.json', {'rootless': True, 'image_id': image['Id'],
                   'platform': 'linux/arm64', 'service_mutated': False, 'free_bytes': free})

    def _attest_spec(self, inspected):
        cid, config_path = inspected['Id'], inspected['OCIConfigPath']
        if not re.fullmatch('[0-9a-f]{64}', cid) or not re.fullmatch(
                r'/[A-Za-z0-9_./-]+/' + cid + r'/userdata/config\.json', config_path):
            raise RuntimeError('Unexpected owned OCI config path')
        p = subprocess.run([self.podman, 'machine', 'ssh', 'sky-m3b', 'cat', config_path],
                           capture_output=True, timeout=15, env=dict(os.environ, TMPDIR=str(self.artifact_dir / 'tmp')))
        if p.returncode:
            raise RuntimeError('Cannot attest owned OCI spec')
        spec = json.loads(p.stdout)
        self._save('OCI-SPEC.json', spec)
        seccomp = json.dumps(spec['linux']['seccomp'], sort_keys=True, separators=(',', ':'), ensure_ascii=False)
        digest = hashlib.sha256(seccomp.encode()).hexdigest()
        binds = [m for m in spec['mounts'] if m.get('type') == 'bind']
        owned_binds = {'/etc/passwd': 'passwd', '/etc/group': 'group', '/run/.containerenv': '.containerenv',
                       '/etc/hostname': 'hostname', '/etc/hosts': 'hosts', '/dev/shm': 'shm'}
        own_sources = {
            '/var/home/core/.local/share/containers/storage/overlay-containers/' + cid + '/userdata/',
            '/run/user/501/containers/overlay-containers/' + cid + '/userdata/',
        }
        bind_policy = len(binds) == 6 and {m['destination'] for m in binds} == set(owned_binds)
        for mount in binds:
            expected_name = owned_binds.get(mount['destination'])
            bind_policy = bind_policy and expected_name is not None and any(
                mount['source'] == prefix + expected_name for prefix in own_sources)
            bind_policy = bind_policy and {'ro','nosuid','nodev','noexec','rprivate'}.issubset(mount['options'])
        mounts = {m['destination']: m for m in spec['mounts']}
        tmpfs_ok = all(mounts[n]['type'] == 'tmpfs' and set(options).issubset(mounts[n]['options'])
                       for n, options in {
                           '/work': ['rw','nosuid','nodev','size=67108864','mode=1777'],
                           '/tmp': ['rw','nosuid','nodev','size=16777216'],
                           '/scratch': ['rw','nosuid','nodev','size=268435456','mode=1777'],
                           '/run/secrets': ['ro','nosuid','nodev','noexec','size=65536','mode=0555'],
                       }.items())
        env_names = {s.split('=',1)[0] for s in spec['process']['env']}
        checks = {
            'seccomp_pin': digest == self.profile['seccomp_digest'],
            'readonly_rootfs': spec['root']['readonly'] is True,
            'uid_gid': spec['process']['user']['uid'] == 501 and spec['process']['user']['gid'] == 501,
            'no_new_privileges': spec['process']['noNewPrivileges'] is True,
            'empty_capabilities': all(not values for values in spec['process']['capabilities'].values()),
            'pids_limit': spec['linux']['resources']['pids']['limit'] == 128,
            'memory_limit': spec['linux']['resources']['memory']['limit'] == 536870912,
            'memory_swap': spec['linux']['resources']['memory']['swap'] == 536870912,
            'cpu_period': spec['linux']['resources']['cpu']['period'] == 100000,
            'cpu_quota': spec['linux']['resources']['cpu']['quota'] == 100000,
            'only_engine_owned_readonly_binds': bind_policy,
            'exact_16_mount_destinations': len(spec['mounts']) == 16 and set(mounts) == {
                '/work','/tmp','/scratch','/proc','/dev','/sys','/run/secrets','/dev/pts',
                '/dev/mqueue','/etc/passwd','/etc/group','/run/.containerenv','/etc/hostname',
                '/etc/hosts','/dev/shm','/sys/fs/cgroup'},
            'tmpfs_policy': tmpfs_ok,
            'private_namespaces': {n['type'] for n in spec['linux']['namespaces']} == {
                'pid','network','ipc','uts','mount','user','cgroup'} and all('path' not in n for n in spec['linux']['namespaces']),
            'network_none': inspected['HostConfig']['NetworkMode'] == 'none',
            'no_inherited_environment': env_names == {'HOME','CARGO_HOME','CARGO_TARGET_DIR','CARGO_NET_OFFLINE',
                                                       'RUSTUP_HOME','PATH','TMPDIR','LANG','HOSTNAME'}
                and 'HOSTNAME=' + cid[:12] in spec['process']['env'],
        }
        self._save('ATTESTATION.json', {'checks': checks, 'seccomp_canonical_sha256': digest,
                   'passed': all(checks.values()), 'work_mount_difference': resource_spec()['sky_work_mount_difference']})
        if not all(checks.values()):
            raise RuntimeError('OCI isolation attestation failed: ' + ','.join(k for k,v in checks.items() if not v))

    def _create_argv(self, root_seconds):
        return ['run', '--detach', '--name=' + self.name, '--label=sky.mini.owner=' + OWNER,
                '--pull=never', '--network=none', '--read-only', '--read-only-tmpfs=false',
                '--cap-drop=all', '--security-opt=no-new-privileges', '--userns=keep-id', '--user=501:501',
                '--pid=private', '--ipc=private', '--uts=private', '--cgroupns=private',
                '--pids-limit=128', '--memory=536870912', '--memory-swap=536870912',
                '--cpu-period=100000', '--cpu-quota=100000',
                '--tmpfs=/tmp:rw,nosuid,nodev,size=16777216,notmpcopyup',
                '--tmpfs=/scratch:rw,nosuid,nodev,size=268435456,mode=1777,notmpcopyup',
                '--tmpfs=/run/secrets:ro,nosuid,nodev,noexec,size=65536,mode=0555,notmpcopyup',
                '--tmpfs=/work:rw,nosuid,nodev,size=67108864,mode=1777,notmpcopyup',
                '--unsetenv-all', '--http-proxy=false', '--image-volume=ignore', '--log-driver=none',
                '--restart=no', '--systemd=false', '--no-healthcheck', '--workdir=/work',
                '--timeout=' + str(root_seconds + 5), '--env=HOME=/scratch/home',
                '--env=CARGO_HOME=/scratch/cargo', '--env=CARGO_TARGET_DIR=/scratch/target',
                '--env=CARGO_NET_OFFLINE=true', '--env=RUSTUP_HOME=/usr/local/rustup',
                '--env=PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin', '--env=TMPDIR=/tmp',
                '--env=LANG=C.UTF-8', '--entrypoint=/usr/local/bin/python3', IMAGE, '-B', '-c',
                'import time; time.sleep(' + str(root_seconds) + ')']

    def _json_exec(self, request, timeout):
        p = self._podman(['exec', '--interactive', self.name, '/usr/local/bin/python3', '-B', '-c', BOOTSTRAP],
                         timeout, json.dumps(request).encode())
        if p.returncode != 0:
            raise RuntimeError('OCI command wrapper failed: ' + p.stderr.decode('utf-8','replace')[:1000])
        return json.loads(p.stdout)

    def _deliver(self, result):
        files = result['files']
        invalid = list(result['invalid_paths'])
        self.scope_valid = not invalid and set(files) == set(self.before) and all(
            files[n]['mode'] == old['mode'] and (n == 'solution.py' or files[n]['sha256'] == old['sha256'])
            for n, old in self.before.items())
        self.invalid_paths = invalid
        # Delivery is only solution.py. The runner must AND scope_valid into its
        # strict gate: discarded out-of-scope edits remain visible in receipts.
        for name, row in files.items():
            if name != 'solution.py':
                continue
            pp = Path(name)
            if pp.is_absolute() or '..' in pp.parts or any(part.startswith('.') for part in pp.parts):
                self.scope_valid = False
                continue
            data = base64.b64decode(row['body'], validate=True)
            if hashlib.sha256(data).hexdigest() != row['sha256']:
                raise RuntimeError('OCI snapshot digest mismatch')
            dst = self.project / pp
            if dst.is_symlink() or any(p.is_symlink() for p in dst.parents if p.is_relative_to(self.project)):
                raise RuntimeError('Host extraction symlink')
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_bytes(data); dst.chmod(row['mode'])
        candidate = self.project / 'solution.py'
        if 'solution.py' not in files and candidate.is_file():
            candidate.unlink()

    def execute(self, action: dict | str, cwd: str = '', *, timeout: int | None = None) -> dict:
        if self.closed:
            raise RuntimeError('OCI environment is closed')
        if cwd not in ('', '/work', '.'):
            raise ValueError('Only /work cwd is admitted')
        if not isinstance(action, (str, dict)):
            raise ValueError('Expected upstream action dictionary or command string')
        command = action if isinstance(action, str) else action.get('command', '')
        if not isinstance(command, str) or len(command.encode()) > 128000:
            raise ValueError('Invalid command')
        requested_timeout = self.timeout if timeout is None else timeout
        if not isinstance(requested_timeout, (int, float)) or not math.isfinite(requested_timeout) or requested_timeout <= 0:
            raise ValueError('Invalid command timeout')
        seconds = min(requested_timeout, self.deadline - time.monotonic())
        if seconds <= 0:
            raise TimeoutError('Root wall time exhausted')
        self.steps += 1
        stem = f'{self.steps:04d}'
        self._save(stem + '.intent.json', {'command': command, 'timeout': seconds})
        started = time.monotonic()
        try:
            result = self._json_exec({'op': 'execute', 'command': command, 'timeout': seconds}, seconds + 10)
            self._deliver(result)
            self._save(stem + '.receipt.json', result | {'seconds': time.monotonic() - started,
                        'scope_valid': self.scope_valid, 'new_model_calls': 0})
            output = {k: result[k] for k in ('output', 'returncode', 'exception_info')}
            output['extra'] = {'scope_valid': self.scope_valid, 'timed_out': result['timed_out'],
                               'output_limited': result['output_limited']}
            # Match upstream LocalEnvironment submission semantics exactly.
            from minisweagent.environments.local import LocalEnvironment
            LocalEnvironment._check_finished(self, output)
            return output
        except BaseException as exc:
            if type(exc).__name__ != 'Submitted':
                self._save(stem + '.error.json', {'type': type(exc).__name__, 'message': str(exc)[:1000]})
            raise

    def get_template_vars(self, **kwargs):
        return {'cwd': '/work', 'system': 'Linux', 'release': 'existing-sky-m3b', 'machine': 'aarch64',
                'node': 'isolated-oci', 'version': 'pinned-image', 'HOME': '/scratch/home',
                'PATH': '/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin', **kwargs}

    def serialize(self):
        return {'info': {'config': {'environment_type': __name__ + '.OCIEnvironment',
                'environment': resource_spec()}, 'scope_valid': self.scope_valid,
                'container_name': self.name, 'closed': self.closed}}

    def close(self):
        if self.closed:
            return
        self.closed = True
        # Name is generated here and never comes from model input.
        p = self._podman(['rm', '--force', self.name], 20)
        self._save('CLEANUP.json', {'returncode': p.returncode,
             'stderr': p.stderr.decode('utf-8','replace')[:1000], 'name': self.name,
             'removed': p.returncode == 0, 'created': self.created})
        if self.created and p.returncode != 0:
            raise RuntimeError('Owned OCI container cleanup failed')

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()
