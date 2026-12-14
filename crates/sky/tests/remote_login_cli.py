"""Offline acceptance checks. Use only disposable installations and synthetic accounts."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from urllib.parse import parse_qs, urlsplit
from urllib.request import urlopen

DIST = Path(sys.argv[1]).resolve()


def cli(*args, ok=True, stdin=""):
    p = subprocess.run([binary, *args], env=env, input=stdin, text=True,
                       capture_output=True, timeout=30)
    assert (p.returncode == 0) == ok, (args, p.stderr, p.stdout)
    assert "fixture-secret" not in p.stderr + p.stdout
    return json.loads(p.stdout) if ok else p.stderr


def headless(kind):
    with subprocess.Popen([binary, "login", "--provider", kind, "--headless"], env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as p:
        try:
            hint = [p.stderr.readline() for _ in range(4)]
            url = urlsplit(hint[-1].strip())
            params = parse_qs(url.query)
            assert url.hostname == {"google": "accounts.google.com", "chatgpt": "auth.openai.com"}[kind]
            assert params["code_challenge_method"] == ["S256"]
            redirect = params["redirect_uri"][0]
            callback = urlsplit(redirect)
            assert callback.hostname == "127.0.0.1" and callback.path == "/auth/callback"
            assert f"-L {callback.netloc}:{callback.netloc}" in hint[1]
            assert "fixture-secret" not in "".join(hint)
            for bad in ["wrong", params["state"][0] + "&state=duplicate"]:
                try:
                    urlopen(redirect + "?error=access_denied&state=" + bad, timeout=3).close()
                    raise AssertionError("Invalid OAuth state accepted")
                except OSError:
                    pass
                assert p.poll() is None
            with urlopen(redirect + "?error=access_denied&state=" + params["state"][0], timeout=3) as reply:
                assert reply.status == 200
            assert p.wait(timeout=5) != 0
            assert "declined" in p.stderr.read()
        finally:
            if p.poll() is None:
                p.kill()


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory).resolve()
    env = dict(PATH=os.environ["PATH"], HOME=str(root),
               SKY_GOOGLE_CLIENT_ID="fixture.apps.googleusercontent.com",
               SKY_GOOGLE_CLIENT_SECRET="fixture-secret")
    for key in ["SystemRoot", "USERPROFILE", "WINDIR"]:
        if key in os.environ:
            env[key] = os.environ[key]
    binary = DIST
    base = root / "install"
    binary = cli("install", "--prefix", base)["command"]
    # A server-managed provider must work immediately after install, without
    # a local model, provider environment, setup or a pre-existing runtime.
    assert cli("target-list") == {}
    cli("target-add", "--target", "server", "--host", "fixture", "--remote-base",
        "/srv/sky", "--policy-sha256", "a" * 64)
    assert list(cli("target-list")) == ["server"]
    entry = cli("remote-config", "--target", "server")["mcpServers"]["sky_remote"]
    assert entry["command"] == binary and "server" in entry["args"]
    assert not (base / "config.json").exists()
    cli("target-remove", "--target", "server")
    assert cli("target-list") == {}
    for provider in ["chatgpt", "google"]:
        headless(provider)
    assert not (base / "auth/chatgpt.json").exists()
    assert not (base / "auth/profiles.json").exists()

    if os.name == "posix":
        # Verify the explicit broker command without installing or signing into OMP.
        stub = root / "omp"
        stub.write_text('#!/bin/sh\n[ "$*" = "auth-broker login openai-codex" ] || exit 3\n')
        stub.chmod(0o700)
        env["PATH"] = str(root) + os.pathsep + env["PATH"]
        assert cli("login", "--provider", "omp", "--subscription", "openai-codex")["managed_by"] == "omp"
        cli("login", "--provider", "omp", "--subscription", "-flag", ok=False)
    for provider in ["omniroute", "omp"]:
        for label in ["first", "second"]:
            cli("login", "--provider", provider, "--account", label,
                "--token-stdin", stdin="fixture-secret-" + label + "\n")
        cli("login", "--provider", provider, "--account", "bad", "--token-stdin",
            stdin="fixture-secret\nextra", ok=False)
    if os.name == "posix":
        assert (base / "auth/profiles.json").stat().st_mode & 0o077 == 0
    setup = ["setup", "--provider", "omp", "--engine", "host", "--model", "fixture",
             "--account", "first", "--account", "second"]
    cli(*setup, "--base-url", "https://example.invalid/v1", ok=False)
    cli(*setup)
    cfg = (base / "config.json").read_text()
    assert "fixture-secret" not in cfg
    assert json.loads(cfg)["upstream_url"] == "http://127.0.0.1:4000/v1"
    assert json.loads(cfg)["accounts"] == ["first", "second"]
    cli("logout", "--provider", "omp", "--account", "first")
    assert "omp/first" not in json.loads((base / "auth/profiles.json").read_text())
    for name in ["alpha", "beta"]:
        add = ["target-add", "--target", name, "--host", "fixture", "--remote-base",
               "/srv/sky", "--policy-sha256", "a" * 64, "--controller"]
        cli(*add)
        cli(*add, ok=False)
    for option, value in [("--host", "-V"), ("--host", "bad host"), ("--remote-base", "/srv/x;exit"),
                          ("--remote-base", "/srv/../bin"), ("--policy-sha256", "0")]:
        args = add.copy()
        args[2] = "invalid"
        args[args.index(option) + 1] = value
        cli(*args, ok=False)
    assert sorted(cli("target-list")) == ["alpha", "beta"]
    server = cli("remote-config", "--target", "alpha")["mcpServers"]["sky_remote"]
    frames = [
        ("initialize", {}), ("tools/list", {}),
        ("tools/call", dict(name="sky_delegate", arguments=dict(target="beta", request_id="x", task="x"))),
        ("tools/call", dict(name="sky_delegate", arguments=dict(target="alpha", request_id="x", task="x", project="/"))),
    ]
    rows = "".join(json.dumps(dict(id=i, jsonrpc="2.0", method=m, params=p)) + "\n"
                   for i, (m, p) in enumerate(frames))
    output = subprocess.run([server["command"], *server["args"]], input=rows, env=env,
                            capture_output=True, text=True, timeout=10, check=True)
    results = [json.loads(row)["result"] for row in output.stdout.splitlines()]
    delegate = next(t for t in results[1]["tools"] if t["name"] == "sky_delegate")
    assert delegate["inputSchema"]["properties"]["target"]["enum"] == ["alpha"]
    # Legacy clients omit clientInfo. They still need the Code Mode handoff.
    instructions = results[0]["instructions"]
    assert "sky_delegate once" in instructions and "functions.exec" in instructions
    assert "SUCCEEDED" in instructions and "isError" in instructions and "exit()" in instructions
    assert "same cell" in delegate["description"] and "SUCCEEDED" in delegate["description"]
    assert results[2]["isError"] and results[3]["isError"]
    cli("target-remove", "--target", "alpha")
    assert sorted(cli("target-list")) == ["beta"]
    binary = DIST
    cli("uninstall", "--base", base, "--yes", "--purge")
    assert not base.exists()
    base = root / "google"
    binary = cli("install", "--prefix", base)["command"]
    cli("login", "--provider", "omp", "--account", "tmp",
        "--token-stdin", stdin="fixture-secret")
    store = base / "auth/profiles.json"
    store.write_text(json.dumps({"google": {"access": "fixture-secret", "expires": int(time.time()) + 600}}))
    cli("setup", "--provider", "google", "--google-project", "sky-dev",
        "--model", "google/fixture", "--engine", "host")
    cfg = (base / "config.json").read_text()
    assert "fixture-secret" not in cfg
    assert "us-central1-aiplatform.googleapis.com/v1beta1/projects/sky-dev/" in cfg
    cli("logout", "--provider", "google")
    assert "google" not in json.loads(store.read_text())
    binary = DIST
    cli("uninstall", "--base", base, "--yes", "--purge")
    assert not base.exists()
    installed = cli("install", "--prefix", root / "one-step", "--configure",
                    "--engine", "host", "--provider", "omniroute", "--model", "fixture")
    assert installed["setup"]["configured"]
    assert json.loads((root / "one-step/config.json").read_text())["provider"] == "omniroute"
    cli("uninstall", "--base", root / "one-step", "--yes", "--purge")
    assert not (root / "one-step").exists()
    print("PASS headless OAuth denial, Google config, gateway profiles, target isolation, MCP scope, install and uninstall")
