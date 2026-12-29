"""Build and smoke-test the standalone Sky release on a native runner."""
import argparse
from contextlib import contextmanager, ExitStack
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))  # Workers invoke this file with Python -I.
from release_paths import harness_scripts, pack_standalone, private_prefixes, release_environment, verify_archive

PLATFORMS = {
    ("Darwin", "arm64"): "macos-arm64",
    ("Linux", "x86_64"): "linux-x86_64",
    ("Windows", "amd64"): "windows-x86_64",
}


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_receipt(job, result):
    temp = job / "receipt.tmp"
    temp.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    temp.replace(job / "receipt.json")


def run_logged(argv, source, environment, logfile, timeout):
    with logfile.open("wb") as stream:
        subprocess.run(argv, cwd=source, env=environment, stdout=stream, stderr=subprocess.STDOUT,
                       check=True, timeout=timeout)


@contextmanager
def windows_test_runtime(source, target, image, env):
    # The Windows beta integration tests locate their pinned helper relative to
    # the Cargo test executable. The standalone package smoke is separate.
    beta = source / "beta"
    sys.path.insert(0, str(beta / "runtime"))
    try:
        from image_profile import make_profile
        from oci_windows import DAEMON, discover_docker
    finally:
        sys.path.pop(0)
    docker = discover_docker()
    metadata, = json.loads(subprocess.check_output(
        [str(docker), "--host=" + DAEMON, "image", "inspect", image], env=env, timeout=30
    ))
    if metadata["Id"] != image:
        raise ValueError("Windows test image does not match the pinned image ID")
    debug = target / "debug"
    runs = debug / "runs"
    runs.mkdir(parents=True, exist_ok=True)
    runtime = debug / "runtime"
    runtime.mkdir()
    try:
        # Replace the DACL entirely. Disabling inheritance can leave explicit
        # Administrators, SYSTEM and Owner Rights entries on owned runners.
        acl = """
        $ErrorActionPreference = 'Stop'
        $path = $env:SKY_CI_RUNTIME_PATH
        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $acl = Get-Acl -LiteralPath $path
        $acl.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;$sid)", [Security.AccessControl.AccessControlSections]::Access)
        Set-Acl -LiteralPath $path -AclObject $acl
        """
        subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", acl],
                       env=dict(env, SKY_CI_RUNTIME_PATH=str(runtime)), check=True, timeout=30)
        pinned = beta / "runtime"
        pins = json.loads((pinned / "PINS.json").read_text(encoding="utf-8"))
        for name, digest in pins.items():
            path = pinned / name
            if sha256(path) != digest:
                raise ValueError(f"Windows fixture runtime pin mismatch for {name}")
            shutil.copyfile(path, runtime / name)
        (runtime / "python.path").write_text(str(Path(sys.executable).resolve()) + "\n", encoding="utf-8")
        (runtime / "docker.path").write_text(str(docker) + "\n", encoding="utf-8")
        (runtime / "profile.json").write_text(json.dumps(make_profile(metadata, runs)), encoding="utf-8")
        with tempfile.TemporaryDirectory(prefix="ci-native-", dir=runs) as fixtures:
            yield dict(env, SKY_WINDOWS_NATIVE_TEST_ROOT=fixtures)
    finally:
        shutil.rmtree(runtime)


def build(args, result):
    job = Path(args.job).resolve(strict=True)
    source = (job / "source").resolve(strict=True)
    target = Path(args.target).expanduser().resolve()
    # The Windows cargo.exe rustup proxy dispatches by its invocation name.
    cargo = Path(args.cargo).expanduser().absolute()
    if not cargo.is_file():
        raise FileNotFoundError(cargo)
    temp = job / "tmp"
    temp.mkdir()
    env = {
        key: value for key, value in os.environ.items()
        if not key.upper().startswith(("SKY_", "OPENAI_", "ANTHROPIC_", "CODEX_", "GH_"))
        and not key.upper().endswith(("_TOKEN", "_API_KEY"))
    }
    env.update(CARGO_TARGET_DIR=str(target), CARGO_INCREMENTAL="0", SKY_BUILD_COMMIT=result["commit"], TMPDIR=str(temp),
               TMP=str(temp), TEMP=str(temp), CARGO_TERM_COLOR="never")
    env["PATH"] = str(cargo.parent) + os.pathsep + env["PATH"]
    if result["platform"] == "windows-x86_64":
        env["PATH"] = str(Path(sys.executable).parent) + os.pathsep + env["PATH"]
    flags = ["--locked", "--manifest-path", "crates/sky/Cargo.toml",
             "--features", "standalone-client", "-j", "2"]
    result["phase"] = "toolchain"
    run_logged([str(cargo), "--version"], source, env, job / "toolchain.log", timeout=30)
    # Git archives preserve commit mtimes. A shared target can otherwise reuse
    # a newer build of older source. Keep dependency artifacts but rebuild Sky.
    result["phase"] = "clean-project"
    for profile in ("dev", "release"):
        run_logged([str(cargo), "clean", "--locked", "--offline", "--package", "sky",
                    "--profile", profile, "--manifest-path", "crates/sky/Cargo.toml"],
                   source, env, job / f"clean-{profile}.log", timeout=180)
    result["phase"] = "test"
    with ExitStack() as stack:
        test_env = env
        if result["platform"] == "windows-x86_64":
            # The pinned helper is discovered relative to the test executable.
            # Keep both private to this job, even if a previous worker was killed.
            test_target = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="t-", dir=job)))
            test_env = stack.enter_context(windows_test_runtime(
                source, test_target, args.image, dict(env, CARGO_TARGET_DIR=str(test_target))))
        run_logged([str(cargo), "test", *flags, "--no-fail-fast"], source, test_env,
                   job / "test.log", timeout=1800)
    result["phase"] = "build"
    prefixes = private_prefixes(source, job, target, env)
    release_env = release_environment(cargo, source, job, env, prefixes)
    run_logged([str(cargo), "build", *flags, "--release", "--bin", "sky-rs"], source, release_env,
               job / "build.log", timeout=1800)
    executable = "sky-rs.exe" if result["platform"] == "windows-x86_64" else "sky-rs"
    binary = target / "release" / executable
    result["phase"] = "profile-regressions"
    for suite in ("registration_cli", "telemetry_cli"):
        run_logged(
            [sys.executable, "-I", "-B", str(source / "crates/sky/tests" / (suite + ".py")), str(binary)],
            source, env, job / (suite + ".log"), timeout=180,
        )
    result["phase"] = "package"
    identity = json.loads(subprocess.check_output([str(binary), "--version"], env=env, timeout=20))
    if identity.get("source_commit") != result["commit"]:
        raise ValueError("Compiled binary does not match the scheduled source commit")
    version = identity["version"]
    if not re.fullmatch(r"[0-9A-Za-z.+-]+", version):
        raise ValueError(f"Unexpected version {version!r}")
    digest = sha256(binary)
    sums = job / "SHA256SUMS"
    marker = job / "SOURCE_COMMIT"
    sums.write_text(f"{digest}  {executable}\n", encoding="ascii")
    marker.write_text(result["commit"] + "\n", encoding="ascii")
    archive = job / f"sky-native-{version}-{result['platform']}.tar.gz"
    pack_standalone(archive, (binary, sums, marker, *harness_scripts(source)))
    verify_archive(archive, executable, prefixes)
    result["phase"] = "installed-smoke"
    run_logged(
        [sys.executable, "-I", "-B", str(source / "scripts" / "ci" / "smoke.py"),
         str(job), result["commit"], args.image],
        source, env, job / "smoke.log", timeout=250,
    )
    if result["platform"] == "linux-x86_64":
        result["phase"] = "installed-cli-regressions"
        installed = job / "acceptance" / "install" / "bin" / executable
        for suite in ("project_connection_cli", "worker_file_contract_cli", "work_and_check_cli", "selected_task_cli"):
            run_logged(
                [sys.executable, "-E", "-s", "-B", str(source / "crates/sky/tests" / (suite + ".py")),
                 "--binary", str(installed)],
                source, env, job / (suite + ".log"), timeout=180,
            )
    result.update(version=version, archive=archive.name, archive_sha256=sha256(archive),
                  binary_sha256=digest, phase="passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--platform", required=True, choices=PLATFORMS.values())
    parser.add_argument("--job", required=True)
    parser.add_argument("--cargo", required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--image", default="")
    args = parser.parse_args()
    job = Path(args.job).resolve(strict=True)
    if not re.fullmatch(r"[0-9a-f]{40}", args.commit):
        parser.error("Expected the full Git SHA")
    result = {"commit": args.commit, "platform": args.platform, "phase": "preflight", "passed": False}
    started = time.monotonic()
    try:
        actual = PLATFORMS.get((platform.system(), platform.machine().lower()))
        if args.platform != actual:
            raise RuntimeError(f"Runner architecture mismatch: expected {args.platform}, got {actual}")
        build(args, result)
        result["passed"] = True
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        result["error"] = str(error)
    result["seconds"] = round(time.monotonic() - started, 2)
    write_receipt(job, result)
    print(json.dumps(result), flush=True)
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
