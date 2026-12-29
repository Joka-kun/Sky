#!/usr/bin/env python3
# Sky by NEXCORE · Created by Teo
# SPDX-License-Identifier: MPL-2.0
"""Exercise the actual installer in private profiles. No model or network."""
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time


def main(binary):
    binary = binary.resolve()
    with tempfile.TemporaryDirectory(prefix="sky-privacy-") as work:
        root = Path(work).resolve()
        home = root / "home"
        home.mkdir()
        env = dict(os.environ, HOME=str(home), USERPROFILE=str(home), LANG="en_US.UTF-8")
        for name in ("LC_ALL", "LC_MESSAGES", "SKY_TELEMETRY", "DO_NOT_TRACK", "SKY_BASE"):
            env.pop(name, None)

        def cli(*args, changes=None, reject=False):
            result = sp.run(args, cwd=home, input=b"", env={**env, **(changes or {})},
                            capture_output=True, timeout=20)
            if (not reject and "install" in args and json.loads(result.stdout)["telemetry"]["enabled"]
                    and "--telemetry" not in args and "--telemetry=on" not in args):
                assert b"--no-telemetry" in result.stderr and b"nexcoreai.ru" in result.stderr
            assert result.returncode == (2 if reject else 0), (args, result.stderr[:512])
            return json.loads(result.stderr if reject else result.stdout)

        def install(name, *args, enabled, changes=None, answer=None):
            prefix = root / name
            command = [binary, "install", "--prefix", prefix, *args]
            if answer is None:
                receipt = cli(*command, changes=changes)
            else:
                import pty
                import select
                master, slave = pty.openpty()
                try:
                    with sp.Popen(command, cwd=home, stdin=slave, stderr=slave, stdout=sp.PIPE,
                                  env={**env, **(changes or {})}) as child:
                        try:
                            notice = b""
                            while not notice.endswith(b") "):
                                assert select.select([master], [], [], 6)[0], "no opt-out prompt"
                                notice += os.read(master, 2048)
                                assert len(notice) < 4096
                            assert b"nexcoreai.ru" in notice and b"sky-rs telemetry off" in notice
                            assert not prefix.exists(), "installation published before question"
                            assert child.poll() is None
                            os.write(master, (answer + "\n").encode())
                            receipt = json.loads(child.communicate(timeout=10)[0])
                            assert child.returncode == 0
                        finally:
                            if child.poll() is None:
                                child.kill()
                finally:
                    os.close(slave)
                    os.close(master)
            cfg = receipt["telemetry"]
            assert cfg["enabled"] is enabled and cfg["install_opt_out"] == "--no-telemetry"
            assert "nexcoreai.ru" in cfg["notice"] and "key" not in cfg
            exe = Path(receipt["command"])
            assert cli(exe, "verify")["ok"]
            assert cli(exe, "telemetry")["enabled"] is enabled
            preview = cli(exe, "telemetry", "preview")
            assert not preview["buckets"] and "local_only" not in preview
            diag = cli(exe, "telemetry", "diagnose", "--days", "1")
            assert diag["upload_enabled"] is enabled and diag["local_only"]
            assert diag["days"] == 1 and diag["all"]["runs"] == 0
            assert not diag["errors"] and diag["last_delivery"] is None
            assert not cli(exe, "telemetry", "diagnose", "--logs", reject=True)["ok"]
            assert not (prefix / "telemetry-delivery.json").exists()
            assert ("key" in json.loads((prefix / "telemetry.json").read_bytes())) == enabled
            return exe

        primary = install("fresh", enabled=True)
        for override in ({"DO_NOT_TRACK": "1"}, {"SKY_TELEMETRY": "off"}):
            assert not cli(primary, "telemetry", "status", changes=override)["enabled"]
            assert cli(primary, "telemetry", "on", changes=override, reject=True)["ok"] is False
        install("env", enabled=False, changes={"DO_NOT_TRACK": "1"})
        if os.name == "posix":
            install("english", enabled=True, answer="")
            install("decline", enabled=False, answer="n")
            install("upgrade-off", enabled=False, answer="")
            install("ru-accept", enabled=True, answer="да", changes={"LC_ALL": "ru_RU.UTF-8"})
            install("ru-decline", enabled=False, answer="нет", changes={"LC_ALL": "ru_RU.UTF-8"})
        assert not cli(primary, "telemetry", "off")["enabled"]
        install("next", enabled=False)
        assert cli(primary, "telemetry", "on")["enabled"]
        install("after-on", enabled=True)
        install("optout", "--no-telemetry", enabled=False)
        install("next-after-flag", enabled=False)
        install("explicit", "--telemetry", "on", enabled=True)
        install("explicit-off", "--telemetry=off", enabled=False)
        for flags in (["--telemetry=maybe"], ["--telemetry=off", "--telemetry=on"],
                      ["--telemetry", "on", "--no-telemetry"]):
            cli(binary, "install", "--prefix", root/"bad", *flags, reject=True)
            assert not (root/"bad").exists()
        malformed = primary.parent.parent / "telemetry.json"
        malformed.write_text("invalid")
        assert not cli(primary, "telemetry")["enabled"]
        assert not cli(primary, "telemetry", "off")["enabled"]
        assert cli(binary, "uninstall", "--base", primary.parent.parent, "--yes")["ok"]
        assert not primary.exists()
        # A recent receipt must defer the sender until the next slot. This
        # installation has no runs to upload, even if the wait regresses.
        waiting = install("waiting", "--telemetry=on", enabled=True)
        prefix = waiting.parent.parent
        key = json.loads((prefix / "telemetry.json").read_bytes())["key"]
        period = hashlib.sha256(f"sky:usage:delivery:{key}".encode()).hexdigest()
        receipt = {"time": int(time.time()), "period": period, "status": "sent"}
        (prefix / "telemetry-delivery.json").write_text(json.dumps(receipt))
        with sp.Popen([waiting, "__usage-upload", "--base", prefix],
                      cwd=home, env=env, stdin=sp.DEVNULL) as child:
            try:
                time.sleep(2.5)
                assert child.poll() is None, "sender exited during cooldown"
                # Concurrent completions share the same wait. Neither a
                # second waiter nor a second transmission should be started.
                other = sp.run([waiting, "__usage-upload", "--base", prefix],
                               cwd=home, env=env, stdin=sp.DEVNULL, timeout=5)
                assert other.returncode == 0 and child.poll() is None
                assert not cli(waiting, "telemetry", "off")["enabled"]
                assert cli(waiting, "telemetry", "on")["enabled"]
                assert json.loads((prefix / "telemetry.json").read_bytes())["key"] != key
                assert child.wait(timeout=5) == 0
                assert cli(waiting, "telemetry", "status")["last_delivery"] is None
            finally:
                if child.poll() is None:
                    child.kill()
        assert cli(binary, "uninstall", "--base", prefix, "--yes")["ok"]
        print(json.dumps({"installer_defaults_and_flags": True, "terminal": os.name == "posix",
                          "cooldown_cancelled_by_opt_out": True, "coalesced": True,
                          "saved_choice": True, "opt_out_runtime": True, "uninstall": True}))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
