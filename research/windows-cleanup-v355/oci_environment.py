"""Standalone, credential-free native Windows -> Docker Linux runtime for v351.

No registry calls, pulls, installs, daemon configuration or privilege changes.
This is a new amd64 Docker execution profile, not the historical arm64 profile.
"""
from __future__ import annotations

import base64
import hashlib
import json
import math
import ntpath
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import threading
import time
import uuid

PROFILE = Path(__file__).with_name('profile.json')
DOCKER = r'C:\Program Files\Docker\Docker\resources\bin\docker.exe'
DAEMON = 'npipe:////./pipe/dockerDesktopLinuxEngine'
SYSTEM_ROOT = r'C:\Windows'
ALLOWED_WORKSPACE_ROOT = r'C:\SkyStudy\v355'
EXPECTED_IMAGE = 'docker.io/library/python@sha256:47f36929d95852c8aa959380eeeea761ba7411ebe793d090da4cd518ac3af237'
# This Windows Docker Desktop containerd store exposes the manifest digest as Id.
EXPECTED_IMAGE_ID = 'sha256:47f36929d95852c8aa959380eeeea761ba7411ebe793d090da4cd518ac3af237'
EXPECTED_ROOTFS = [
    'sha256:34884abbe92863fce933ed7c39c0e045631af0ed86d5cc0dfbdf9fdca426ce3c',
    'sha256:460337c1ba7e527ed7b05b71c37014059ba6b0a49b89073b152a6cc80586866c',
    'sha256:d1acd644bdb683fa2347c9f7ba0ad074ec0cfa9f11b933fecab47e5eeb06428a',
    'sha256:92a229ac48b6a870f271c0bc8b312b5dbf2e8957ea42dbc843e96daa68811f8e']
EXPECTED_IMAGE_ENV = [
    'PATH=/usr/local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin',
    'PYTHON_VERSION=3.14.6',
    'PYTHON_SHA256=143b1dddefaec3bd2e21e3b839b34a2b7fb9842272883c576420d605e9f30c63']
CREATE_NO_WINDOW = 0x08000000
NATIVE_WINDOWS = sys.platform == 'win32'
CANCEL_POLL_SECONDS = .020
CLEANUP_SECONDS = 12
CREATE_SETTLE_SECONDS = 4
FILES = frozenset(('TASK.md', 'solution.py', 'acceptance.py'))
OWNER = 'sky-cross-platform-v351'
MIB = 1024 ** 2
TMPFS = {'/tmp': 'rw,nosuid,nodev,size=16777216,mode=1777',
         '/scratch': 'rw,nosuid,nodev,size=268435456,mode=1777',
         '/work': 'rw,nosuid,nodev,size=67108864,mode=1777'}
CONTAINER_ENV = {'HOME': '/scratch/home', 'PATH': '/usr/local/bin:/usr/bin:/bin',
                 'TMPDIR': '/tmp', 'LANG': 'C.UTF-8', 'PYTHONDONTWRITEBYTECODE': '1'}


class CancellationRequested(TimeoutError):
    cleanup_succeeded = False


class CliTerminationError(RuntimeError):
    pass


def digest(data):
    return hashlib.sha256(data).hexdigest()


def save(path, value):
    path = Path(path)
    temp = path.with_name(path.name + '.tmp-' + uuid.uuid4().hex)
    with temp.open('xb') as stream:
        os.chmod(temp, 0o600)
        stream.write(json.dumps(value, indent=2, ensure_ascii=False).encode() + b'\n')
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temp, path)


def canonical_path(path, *, existing=True):
    path = Path(path)
    if not path.is_absolute() or path.resolve(strict=existing) != path:
        raise ValueError('Ordinary canonical absolute path required')
    # Windows Path.resolve follows junctions. Reject every reparse component,
    # including junctions whose resolved target might compare equal by case.
    for component in (path, *path.parents):
        try:
            metadata = component.lstat()
        except FileNotFoundError:
            continue
        if (stat.S_ISLNK(metadata.st_mode)
                or getattr(metadata, 'st_file_attributes', 0) & 0x400
                or getattr(metadata, 'st_reparse_tag', 0)
                or getattr(component, 'is_junction', lambda: False)()):
            raise ValueError('Symlink/junction/reparse components are forbidden')
    return path


def validate_cancel_path(path, scratch=None):
    path = canonical_path(path, existing=False)
    if (not path.is_relative_to(Path(ALLOWED_WORKSPACE_ROOT))
            or not re.fullmatch(r'\.?sky-oci-cancel-[0-9]+-[0-9]+', path.name)
            or scratch is not None and path.parent != scratch):
        raise ValueError('Unique cancellation marker must be a direct child of owned scratch')
    canonical_path(path.parent)
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return path
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
        raise ValueError('Cancellation marker must be regular and single-link')
    return path


def marker_present(path):
    if path is None:
        return False
    path = validate_cancel_path(path)
    try:
        path.lstat()
        return True
    except FileNotFoundError:
        return False


def load_profile(profile=PROFILE):
    if isinstance(profile, dict):
        value = json.loads(json.dumps(profile))
    else:
        path = canonical_path(profile)
        mode = path.lstat()
        if not stat.S_ISREG(mode.st_mode) or mode.st_nlink != 1:
            raise ValueError('Profile must be a regular single-link file under native ACL/pin guards')
        value = json.loads(path.read_text())
    fields = {'schema', 'experiment', 'image', 'image_id', 'architecture', 'os',
              'image_env', 'uid', 'gid', 'allowed_workspace_root'}
    if set(value) != fields or type(value['schema']) is not int or value['schema'] != 1 or value['experiment'] != OWNER:
        raise ValueError('Exact v351 profile schema required')
    if value['image'] != EXPECTED_IMAGE or value['image_id'] != EXPECTED_IMAGE_ID:
        raise ValueError('Exactly the separately registered amd64 manifest/local image ID are required')
    if value['architecture'] != 'amd64' or value['os'] != 'linux':
        raise ValueError('A separately inspected linux/amd64 image is required')
    if any(type(value[k]) is not int or value[k] != 1000 for k in ('uid', 'gid')):
        raise ValueError('Registered container UID/GID must both be 1000')
    env = value['image_env']
    if env != EXPECTED_IMAGE_ENV:
        raise ValueError('Exact separately pinned image Config.Env list required')
    if ntpath.normcase(ntpath.normpath(value['allowed_workspace_root'])) != ntpath.normcase(ntpath.normpath(ALLOWED_WORKSPACE_ROOT)):
        raise ValueError('Only the registered study root is admitted')
    canonical_path(value['allowed_workspace_root'])
    return value


def snapshot(project, *, public_only=True):
    project = canonical_path(project)
    files, total = {}, 0
    for path in sorted(project.rglob('*')):
        canonical_path(path)
        metadata = path.lstat()
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
            raise ValueError('Fixture must contain only regular, single-link files')
        body = path.read_bytes()
        total += len(body)
        if len(body) > 2 * MIB or total > 4 * MIB or len(files) >= 128:
            raise ValueError('Public fixture snapshot limit')
        files[path.relative_to(project).as_posix()] = {
            'body': base64.b64encode(body).decode(), 'sha256': digest(body),
            'mode': stat.S_IMODE(metadata.st_mode)}
    if public_only and set(files) != FILES:
        raise ValueError('Exactly TASK.md, solution.py and acceptance.py are admitted')
    return files


def inventory(project):
    return {name: {k: row[k] for k in ('sha256', 'mode')}
            for name, row in snapshot(project).items()}


def resource_spec(profile=PROFILE, *, readonly=False):
    p = load_profile(profile)
    return {'experiment': OWNER, 'runtime': 'Windows native Python313 -> Docker Desktop Linux', 'platform': 'linux/amd64',
            'image': p['image'], 'image_id': p['image_id'], 'user': f"{p['uid']}:{p['gid']}",
            'network': 'none', 'read_only_rootfs': True, 'cap_drop': ['ALL'],
            'no_new_privileges': True, 'pids_limit': 128, 'memory': 512 * MIB,
            'memory_swap': 512 * MIB, 'cpu_period': 100000, 'cpu_quota': 100000,
            'tmpfs': TMPFS, 'user_bind_mounts': [], 'image_volumes': 'forbidden',
            'docker_engine_generated_files': 'Docker-owned hostname/hosts/resolv files; no public/project/oracle bind',
            'host_credentials_in_container': False, 'image_environment': 'exact separately pinned Config.Env',
            'workspace_mode': 'root-owned snapshot with write bits stripped, directory0555; nonroot check process'
                              if readonly else 'private writable tmpfs, deliver only solution.py',
            'host_platform': 'Windows', 'historical_arm64_equivalence': False, 'live_acceptance': False}


BOOTSTRAP = r'''
import base64,hashlib,json,os,pathlib,selectors,signal,subprocess,sys,time
p=json.load(sys.stdin); work=pathlib.Path('/work')
if p['op']=='hydrate':
    if p['readonly']:
        if os.getuid()!=0:raise RuntimeError('Readonly snapshot hydration requires owned root bootstrap')
    else:
        pathlib.Path('/scratch/home').mkdir(exist_ok=True)
    for name,row in p['files'].items():
        if name not in {'TASK.md','solution.py','acceptance.py'}:raise RuntimeError('Unexpected input')
        data=base64.b64decode(row['body'],validate=True)
        if hashlib.sha256(data).hexdigest()!=row['sha256']:raise RuntimeError('Hydration digest mismatch')
        f=work/name;f.write_bytes(data);f.chmod(row['mode']&~0o222 if p['readonly'] else row['mode'])
    if p['readonly']:work.chmod(0o555)
    print(json.dumps({'hydrated':True}));sys.exit(0)
if p['op']!='execute':raise RuntimeError('Unknown bootstrap operation')
argv=p['argv'] if p.get('argv') is not None else ['/bin/sh','-c',p['command']]
proc=subprocess.Popen(argv,cwd='/work',stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,start_new_session=True,env=p['environment'])
selector=selectors.DefaultSelector();selector.register(proc.stdout,selectors.EVENT_READ)
chunks=[];size=0;timed=False;limited=False;deadline=time.monotonic()+p['timeout']
try:
    while selector.get_map():
        if time.monotonic()>=deadline:timed=True;break
        for key,_ in selector.select(min(.1,max(.001,deadline-time.monotonic()))):
            chunk=os.read(key.fileobj.fileno(),65536)
            if not chunk:selector.unregister(key.fileobj);continue
            room=16777216-size;chunks.append(chunk[:max(0,room)]);size+=len(chunk)
            if size>16777216:limited=True;break
        if limited:break
finally:
    selector.close()
    try:os.killpg(proc.pid,signal.SIGKILL)
    except ProcessLookupError:pass
    proc.wait()
files={};invalid=[];total=0
for f in sorted(work.rglob('*')):
    name=f.relative_to(work).as_posix()
    if f.is_symlink() or not f.is_file():invalid.append(name);continue
    m=f.stat();total+=m.st_size
    if m.st_nlink!=1 or len(files)>=128 or m.st_size>2097152 or total>4194304:invalid.append(name);continue
    data=f.read_bytes();files[name]={'body':base64.b64encode(data).decode(),
        'mode':m.st_mode&0o777,'sha256':hashlib.sha256(data).hexdigest()}
reason='Command timed out' if timed else ('Command output limit exceeded' if limited else '')
print(json.dumps({'output':b''.join(chunks).decode('utf-8','replace'),'returncode':-1 if reason else proc.returncode,
    'exception_info':reason,'timed_out':timed,'output_limited':limited,'files':files,'invalid_paths':invalid}))
'''


class OCIEnvironment:
    def __init__(self, project, artifact_dir, profile=PROFILE, timeout=40, root_seconds=600,
                 *, readonly=False, submission_checker=None, cancel_path=None):
        self.profile = load_profile(profile)
        self.project = canonical_path(project)
        self.artifact_dir = canonical_path(artifact_dir, existing=False)
        allowed = Path(self.profile['allowed_workspace_root'])
        if (not self.project.is_relative_to(allowed) or not self.artifact_dir.is_relative_to(allowed)
                or self.artifact_dir.is_relative_to(self.project) or self.project.is_relative_to(self.artifact_dir)):
            raise ValueError('Disjoint project/artifacts beneath registered workspace root required')
        if (type(root_seconds) not in (int, float) or not math.isfinite(root_seconds) or not 0 < root_seconds <= 1200
                or type(timeout) not in (int, float) or not math.isfinite(timeout) or not 0 < timeout <= 120):
            raise ValueError('Bounded root seconds and command timeout <=120 required')
        self.before = snapshot(self.project)
        self.readonly = bool(readonly)
        self.cancel_path = validate_cancel_path(cancel_path) if cancel_path is not None else None
        self.cleaning = False
        self.cli_stop_failed = False
        self.submission_checker = submission_checker
        self.timeout, self.deadline = timeout, time.monotonic() + root_seconds
        self.closed = self.created = self.creation_attempted = False
        self.create_settlement = "not_dispatched"
        self.cleanup_verified = False
        self.steps, self.scope_valid, self.invalid_paths = 0, True, []
        self.artifact_dir.mkdir(parents=True, exist_ok=False, mode=0o700)
        (self.artifact_dir / 'home').mkdir(mode=0o700)
        (self.artifact_dir / 'tmp').mkdir(mode=0o700)
        config = self.artifact_dir / 'home/docker-config'
        config.mkdir(mode=0o700)
        save(config / 'config.json', {'auths': {}, 'currentContext': 'default'})
        self.name = 'sky-v351-' + uuid.uuid4().hex
        self.cli_env = {'SystemRoot': SYSTEM_ROOT, 'WINDIR': SYSTEM_ROOT,
                        'PATH': SYSTEM_ROOT + r'\System32;' + SYSTEM_ROOT + r';' + SYSTEM_ROOT + r'\System32\Wbem',
                        'HOME': str(self.artifact_dir / 'home'), 'USERPROFILE': str(self.artifact_dir / 'home'),
                        'TEMP': str(self.artifact_dir / 'tmp'), 'TMP': str(self.artifact_dir / 'tmp'),
                        'DOCKER_CONFIG': str(config), 'DOCKER_HOST': DAEMON}
        self._save('ENVIRONMENT.json', {'resource_spec': resource_spec(self.profile, readonly=self.readonly),
                   'name': self.name, 'profile_sha256': digest(json.dumps(self.profile, sort_keys=True).encode()),
                   'runtime_source_sha256': {p.name: digest(p.read_bytes()) for p in
                      (Path(__file__), Path(__file__).with_name('sky_oci_command.py')) if p.is_file()},
                   'model_calls': 0, 'service_mutated': False, 'project_host_mount': False,
                   'cancel_path': str(self.cancel_path) if self.cancel_path is not None else None})
        try:
            self._preflight()
            flags = self._create_argv(root_seconds)
            self._save('CREATE.json', {'argv': flags})
            self.creation_attempted = True
            result = self._docker(flags, 30)
            if result.returncode:
                raise RuntimeError('Docker create failed: ' + result.stderr.decode('utf-8', 'replace')[:1000])
            self.created = True
            observed = json.loads(self._require(['inspect', self.name], 15).stdout)[0]
            self._save('INSPECT.json', observed)
            self._attest_spec(observed)
            self._require(['start', self.name], 15)
            self._json_exec({'op': 'hydrate', 'files': self.before, 'readonly': self.readonly}, 20,
                            root=self.readonly)
        except BaseException as exc:
            try:
                self.close()
                exc.cleanup_succeeded = True
            except BaseException as cleanup_error:
                if hasattr(exc, 'add_note'):
                    exc.add_note('Cleanup also failed: ' + str(cleanup_error)[:500])
            raise

    def _save(self, name, value):
        save(self.artifact_dir / name, value)

    def _docker(self, argv, timeout, stdin=None):
        if not NATIVE_WINDOWS:
            raise RuntimeError('Native Windows is required; ordinary host execution is forbidden')
        if not self.cleaning and marker_present(self.cancel_path):
            raise CancellationRequested('Cancellation marker observed before Docker dispatch')
        proc = subprocess.Popen([DOCKER, '--host=' + DAEMON, *argv], env=self.cli_env,
                                stdin=subprocess.PIPE if stdin is not None else subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                creationflags=CREATE_NO_WINDOW, close_fds=True)
        is_create = bool(argv and argv[0] == "create")
        if is_create:
            self.create_settlement = "pending"
        done, reply = threading.Event(), {}

        def communicate():
            try:
                reply['stdout'], reply['stderr'] = proc.communicate(stdin)
            except BaseException as exc:
                reply['error'] = exc
            finally:
                done.set()

        worker = threading.Thread(target=communicate, name='owned-docker-stdio', daemon=True)
        worker.start()
        deadline = time.monotonic() + max(.01, timeout)
        reason = None
        while not done.wait(CANCEL_POLL_SECONDS):
            try:
                cancelled = not self.cleaning and marker_present(self.cancel_path)
            except BaseException as exc:
                reason = exc
                break
            if cancelled:
                reason = CancellationRequested('Cancellation marker observed during Docker call')
                break
            if time.monotonic() >= deadline:
                reason = subprocess.TimeoutExpired(argv, timeout)
                break
        if reason is None and 'error' in reply:
            reason = reply['error']
        if is_create:
            # Killing a CLI does not cancel an already dispatched daemon create.
            # Let its exact result settle inside the existing cancellation grace.
            if reason is not None and not done.is_set():
                done.wait(CREATE_SETTLE_SECONDS)
            confirmed = (done.is_set() and 'error' not in reply and proc.returncode == 0
                         and re.fullmatch(rb'[0-9a-f]{64}', reply.get('stdout', b'').strip()) is not None)
            self.create_settlement = 'confirmed' if confirmed else 'uncertain'
            self._save('CREATE-CALL.json', {'settlement': self.create_settlement,
                'returncode': proc.returncode, 'reason': type(reason).__name__ if reason else None,
                'stdout_sha256': digest(reply.get('stdout', b'')),
                'stderr': reply.get('stderr', b'').decode('utf-8', 'replace')[:1000]})
        if reason is not None:
            try:
                if proc.poll() is None:
                    proc.kill()  # TerminateProcess for only this owned docker.exe.
                proc.wait(timeout=2)
                if not done.wait(.5):
                    raise CliTerminationError('Owned Docker CLI stdio did not close after termination')
            except BaseException as exc:
                self.cli_stop_failed = True
                raise CliTerminationError('Cannot prove owned Docker CLI stopped: ' + type(exc).__name__) from exc
            raise reason
        if not self.cleaning and marker_present(self.cancel_path):
            raise CancellationRequested('Cancellation marker observed after Docker call')
        return subprocess.CompletedProcess(argv, proc.returncode, reply.get('stdout', b''), reply.get('stderr', b''))

    def _require(self, argv, timeout, stdin=None):
        result = self._docker(argv, timeout, stdin)
        if result.returncode:
            raise RuntimeError('Docker ' + argv[0] + ' failed: ' + result.stderr.decode('utf-8', 'replace')[:1000])
        return result

    def _preflight(self):
        info = json.loads(self._require(['info', '--format', '{{json .}}'], 15).stdout)
        if info.get('OSType') != 'linux' or info.get('Architecture') not in ('x86_64', 'amd64'):
            raise RuntimeError('Docker daemon is not linux/amd64')
        image = json.loads(self._require(['image', 'inspect', self.profile['image']], 15).stdout)[0]
        if (image.get('Architecture') != 'amd64' or image.get('Os') != 'linux'
                or image.get('Id') != self.profile['image_id']
                or image.get('Descriptor', {}).get('digest') != EXPECTED_IMAGE_ID
                or image.get('RootFS', {}).get('Type') != 'layers'
                or image.get('RootFS', {}).get('Layers') != EXPECTED_ROOTFS
                or image.get('Config', {}).get('Cmd') != ['python3']
                or image.get('Config', {}).get('Entrypoint') is not None
                or image.get('Config', {}).get('WorkingDir') != '/'
                or not any(self._same_manifest_reference(r, self.profile['image']) for r in image.get('RepoDigests', []))
                or image.get('Config', {}).get('Env') != self.profile['image_env']
                or image.get('Config', {}).get('Volumes')):
            raise RuntimeError('Pinned amd64 image/config absent or mismatched; pulling is forbidden')
        self._save('IMAGE.json', image)
        self._save('PREFLIGHT.json', {k: info.get(k) for k in ('OSType', 'Architecture', 'ServerVersion', 'SecurityOptions')} |
                   {'image_id': image['Id'], 'platform': 'linux/amd64', 'pull_performed': False,
                    'credentials_forwarded': False, 'historical_arm64_equivalence': False})

    @staticmethod
    def _same_manifest_reference(left, right):
        def canonical(reference):
            if not isinstance(reference, str) or '@sha256:' not in reference:
                return None
            name, h = reference.split('@', 1)
            if name == 'python' or name == 'library/python':
                name = 'docker.io/library/python'
            return name + '@' + h
        return canonical(left) is not None and canonical(left) == canonical(right)

    def _create_argv(self, root_seconds):
        flags = ['create', '--name=' + self.name, '--label=sky.study.owner=' + OWNER,
                 '--pull=never', '--platform=linux/amd64', '--runtime=runc', '--network=none', '--read-only',
                 '--cap-drop=ALL', '--security-opt=no-new-privileges',
                 '--user=' + str(self.profile['uid']) + ':' + str(self.profile['gid']),
                 '--ipc=private', '--cgroupns=private', '--pids-limit=128',
                 '--memory=536870912', '--memory-swap=536870912',
                 '--cpu-period=100000', '--cpu-quota=100000', '--restart=no', '--log-driver=none',
                 '--no-healthcheck', '--workdir=/work']
        flags += ['--tmpfs=' + path + ':' + options for path, options in TMPFS.items()]
        flags += ['--env=' + key + '=' + value for key, value in CONTAINER_ENV.items()]
        self.keepalive_argv = ['-I', '-B', '-c', 'import time; time.sleep(' + str(math.ceil(root_seconds) + 15) + ')']
        return flags + ['--entrypoint=/usr/local/bin/python3', self.profile['image'], *self.keepalive_argv]

    def _attest_spec(self, observed):
        config, host = observed.get('Config', {}), observed.get('HostConfig', {})
        expected_env = dict(x.split('=', 1) for x in self.profile['image_env']) | CONTAINER_ENV
        actual_env = config.get('Env') or []
        env_map = dict(x.split('=', 1) for x in actual_env if isinstance(x, str) and '=' in x)
        tmpfs = host.get('Tmpfs') or {}
        mounts = observed.get('Mounts') or []
        security = host.get('SecurityOpt') or []
        restart = host.get('RestartPolicy') or {}
        checks = {
            'owned_container_identity': observed.get('Name') == '/' + self.name
                                        and re.fullmatch('[0-9a-f]{64}', observed.get('Id', '')) is not None,
            'image_id': observed.get('Image') == self.profile['image_id'],
            'image_reference': config.get('Image') == self.profile['image'],
            'nonroot_uid_gid': config.get('User') == f"{self.profile['uid']}:{self.profile['gid']}",
            'entrypoint': config.get('Entrypoint') == ['/usr/local/bin/python3'],
            'keepalive_command': config.get('Cmd') == self.keepalive_argv,
            'cwd': config.get('WorkingDir') == '/work',
            'network_none': host.get('NetworkMode') == 'none',
            'readonly_rootfs': host.get('ReadonlyRootfs') is True,
            'capabilities_dropped': {x.upper() for x in host.get('CapDrop') or []} == {'ALL'} and not host.get('CapAdd'),
            'no_new_privileges': security in (['no-new-privileges'], ['no-new-privileges:true']),
            'not_privileged': host.get('Privileged') is False,
            'runc_runtime': host.get('Runtime') == 'runc',
            'private_namespaces': host.get('PidMode', '') == '' and host.get('IpcMode') == 'private'
                                  and host.get('UTSMode', '') == '' and host.get('CgroupnsMode') == 'private',
            'no_user_namespace_override': host.get('UsernsMode', '') == '',
            'pids_limit': host.get('PidsLimit') == 128,
            'memory_limit': host.get('Memory') == 512 * MIB and host.get('MemorySwap') == 512 * MIB,
            'cpu_limit': host.get('CpuPeriod') == 100000 and host.get('CpuQuota') == 100000
                         and not host.get('NanoCpus'),
            'no_extra_devices': not host.get('Devices') and not host.get('DeviceRequests') and not host.get('DeviceCgroupRules'),
            'no_extra_network_or_groups': not host.get('GroupAdd') and not host.get('ExtraHosts')
                                          and not host.get('PortBindings') and not host.get('PublishAllPorts')
                                          and not host.get('Links') and not host.get('Sysctls'),
            'no_user_mounts': not host.get('Binds') and not host.get('Mounts') and not host.get('VolumesFrom')
                              and not config.get('Volumes'),
            'only_known_tmpfs_mounts': all(m.get('Type') == 'tmpfs' and m.get('Destination') in TMPFS
                                           and not m.get('Source') for m in mounts)
                                      and len({m.get('Destination') for m in mounts}) == len(mounts),
            'exact_tmpfs_policy': set(tmpfs) == set(TMPFS) and all(
                set(tmpfs[p].split(',')) == set(TMPFS[p].split(',')) for p in TMPFS),
            'exact_pinned_environment': len(actual_env) == len(env_map) and env_map == expected_env,
            'no_restart': restart.get('Name') in ('no', '') and not restart.get('MaximumRetryCount'),
            'no_container_logging': (host.get('LogConfig') or {}).get('Type') == 'none',
            'no_healthcheck': (config.get('Healthcheck') or {}).get('Test') == ['NONE'],
            'owner_label': (config.get('Labels') or {}).get('sky.study.owner') == OWNER,
        }
        self._save('ATTESTATION.json', {'checks': checks, 'passed': all(checks.values()),
                   'attestation_scope': 'Docker Config/HostConfig/Mounts; not a raw OCI seccomp equivalence proof',
                   'historical_arm64_equivalence': False})
        if not all(checks.values()):
            raise RuntimeError('Docker isolation attestation failed: ' + ','.join(k for k, v in checks.items() if not v))

    def _json_exec(self, request, timeout, *, root=False):
        argv = ['exec', '--interactive', '--user=' + ('0:0' if root else f"{self.profile['uid']}:{self.profile['gid']}"),
                self.name, '/usr/local/bin/python3', '-I', '-B', '-c', BOOTSTRAP]
        result = self._require(argv, timeout, json.dumps(request).encode())
        if len(result.stdout) > 24 * MIB:
            raise RuntimeError('Bootstrap JSON output budget exceeded')
        return json.loads(result.stdout)

    def _deliver(self, result):
        files = result['files']
        self.invalid_paths = result['invalid_paths']
        expected_modes = {n: r['mode'] & ~0o222 if self.readonly else r['mode'] for n, r in self.before.items()}
        self.scope_valid = (not self.invalid_paths and set(files) == set(self.before)
                            and all(files[n]['mode'] == expected_modes[n] and
                                    (not self.readonly and n == 'solution.py' or files[n]['sha256'] == old['sha256'])
                                    for n, old in self.before.items()))
        if self.readonly:
            self.scope_valid &= snapshot(self.project) == self.before
            return
        row = files.get('solution.py')
        if row is not None:
            body = base64.b64decode(row['body'], validate=True)
            if digest(body) != row['sha256'] or len(body) > 2 * MIB:
                raise RuntimeError('Delivery snapshot digest/size mismatch')
            path = self.project / 'solution.py'
            if path.is_symlink() or (path.exists() and (not path.is_file() or path.stat().st_nlink != 1)):
                raise RuntimeError('Unsafe delivery destination')
            path.write_bytes(body)
            path.chmod(row['mode'] & 0o777)
        elif (self.project / 'solution.py').is_file():
            path = self.project / 'solution.py'
            if path.is_symlink() or path.stat().st_nlink != 1:
                raise RuntimeError('Unsafe missing-solution delivery destination')
            # Match the original mini adapter: missing output stays missing.
            # Exact input and deletion evidence remain in the original fixture
            # manifest and raw container snapshot receipt.
            path.unlink()

    def execute(self, action, cwd='', *, timeout=None):
        if self.closed or cwd not in ('', '.', '/work'):
            raise ValueError('Closed environment or unregistered cwd')
        command = action if isinstance(action, str) else action.get('command') if isinstance(action, dict) else None
        if not isinstance(command, str) or '\0' in command or len(command.encode()) > 128000:
            raise ValueError('Bounded command string required')
        return self._execute({'command': command, 'argv': None}, timeout)

    def execute_argv(self, argv, *, timeout=None):
        if (not isinstance(argv, list) or len(argv) not in (4, 5) or argv[0] != 'python3'
                or argv[1:-1] not in (['-I', '-c'], ['-I', '-B', '-c'])
                or not all(isinstance(a, str) and '\0' not in a and len(a) <= 4000 for a in argv)):
            raise ValueError('Only python3 -I [-B] -c CODE is admitted')
        if not self.readonly:
            raise ValueError('Sky argv checks require a readonly snapshot')
        return self._execute({'argv': argv, 'command': None}, timeout)

    def _execute(self, action, requested):
        requested = self.timeout if requested is None else requested
        if self.closed or type(requested) not in (int, float) or not math.isfinite(requested) or not 0 < requested <= 120:
            raise ValueError('Open environment and finite timeout <=120 required')
        seconds = min(requested, self.deadline - time.monotonic())
        if seconds <= 0:
            raise TimeoutError('Root wall time exhausted')
        self.steps += 1
        number = f'{self.steps:04d}'
        self._save(number + '.intent.json', action | {'timeout': seconds, 'readonly_snapshot': self.readonly})
        started = time.monotonic()
        try:
            result = self._json_exec({'op': 'execute', **action, 'timeout': seconds,
                                     'environment': CONTAINER_ENV}, seconds + 10)
            self._deliver(result)
            self._save(number + '.receipt.json', result | {'seconds': time.monotonic() - started,
                       'scope_valid': self.scope_valid, 'model_calls': 0, 'host_workspace_delivered': not self.readonly})
            output = {k: result[k] for k in ('output', 'returncode', 'exception_info')}
            output['extra'] = {'scope_valid': self.scope_valid, 'timed_out': result['timed_out'],
                               'output_limited': result['output_limited']}
            if self.submission_checker is not None:
                self.submission_checker(self, output)
            return output
        except BaseException as exc:
            self._save(number + '.error.json', {'type': type(exc).__name__, 'message': str(exc)[:1500]})
            raise

    def get_template_vars(self, **kwargs):
        return {'cwd': '/work', 'system': 'Linux', 'release': 'v351-windows-docker-amd64', 'machine': 'x86_64',
                'node': 'isolated-oci', 'version': 'separately-pinned-image', **CONTAINER_ENV, **kwargs}

    def serialize(self):
        return {'info': {'config': {'environment_type': __name__ + '.OCIEnvironment',
                                   'environment': resource_spec(self.profile, readonly=self.readonly)},
                         'container_name': self.name, 'closed': self.closed, 'scope_valid': self.scope_valid}}

    def close(self):
        if self.closed:
            if not self.cleanup_verified:
                raise RuntimeError('Previous owned cleanup was not verified')
            return
        self.closed = True
        self.cleaning = True
        if not self.creation_attempted:
            self.cleanup_verified = True
            self._save('CLEANUP.json', {'removed': True, 'created': False, 'name': self.name,
                                      'create_settlement': self.create_settlement})
            return
        deadline = time.monotonic() + CLEANUP_SECONDS
        try:
            result = self._docker(['rm', '--force', self.name], max(.01, deadline-time.monotonic()))
            observed = self._docker(['inspect', self.name], max(.01, deadline-time.monotonic()))
            try:
                inspected_absent = json.loads(observed.stdout) == []
            except (ValueError, UnicodeError):
                inspected_absent = False
            # This pinned Windows CLI can return 0 even for an absent object.
            absent = inspected_absent and b'no such' in observed.stderr.lower()
            settled = self.create_settlement in ('not_dispatched', 'confirmed')
            removed = absent and settled and not self.cli_stop_failed
            self.cleanup_verified = removed
            self._save('CLEANUP.json', {'removed': removed, 'created': self.created,
                'creation_attempted': self.creation_attempted, 'create_settlement': self.create_settlement,
                'returncode': result.returncode, 'stderr': result.stderr.decode('utf-8', 'replace')[:1000],
                'absence_verified': absent, 'inspect_returncode': observed.returncode,
                'inspect_stderr': observed.stderr.decode('utf-8', 'replace')[:1000], 'name': self.name})
        except BaseException as exc:
            self._save('CLEANUP.json', {'removed': False, 'created': self.created,
                'creation_attempted': self.creation_attempted, 'create_settlement': self.create_settlement,
                'name': self.name, 'exception': type(exc).__name__, 'message': str(exc)[:1000]})
            raise
        if not self.cleanup_verified:
            raise RuntimeError('Owned cleanup unverified; create may still be pending in daemon')

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()
