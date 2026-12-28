use crate::types::{SkyError, SkyResult};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Persistent pre-warmed Python 3 worker script.
/// Keeps the Python interpreter and stdlib hot in RAM across calls while snapshotting
/// `sys.modules` and `sys.path` so every check runs in a clean namespace against `cwd`.
const WARM_PY_BOOTSTRAP: &str = r#"
import contextlib, io, json, os, sys, traceback

_BASE_MODULES = set(sys.modules.keys())
_BASE_PATH = list(sys.path)
_BASE_CWD = os.getcwd()

for _raw in sys.stdin:
    _raw = _raw.strip()
    if not _raw:
        continue
    try:
        _req = json.loads(_raw)
    except Exception as _e:
        sys.stdout.write(json.dumps({"ok": False, "exit_code": 2, "stdout": "", "stderr": str(_e)}) + "\n")
        sys.stdout.flush()
        continue

    _code = _req.get("code", "")
    _cwd = _req.get("cwd", _BASE_CWD)
    _pypath = _req.get("pythonpath", "")
    _out_buf = io.StringIO()
    _err_buf = io.StringIO()
    _exit_code = 0
    _prev_env = os.environ.get("PYTHONPATH")

    try:
        os.chdir(_cwd)
        _new_path = []
        if _pypath:
            for _seg in _pypath.split(os.pathsep):
                if _seg:
                    _new_path.append(os.path.abspath(_seg) if not os.path.isabs(_seg) else _seg)
        _new_path.append(_cwd)
        _new_path.extend(_BASE_PATH)
        sys.path[:] = _new_path
        if _pypath:
            os.environ["PYTHONPATH"] = _pypath
        _ns = {"__name__": "__main__", "__file__": "<sky-warm>"}
        with contextlib.redirect_stdout(_out_buf), contextlib.redirect_stderr(_err_buf):
            exec(compile(_code, "<string>", "exec"), _ns, _ns)
    except SystemExit as _se:
        if isinstance(_se.code, int):
            _exit_code = _se.code
        elif _se.code is None:
            _exit_code = 0
        else:
            _err_buf.write(str(_se.code) + "\n")
            _exit_code = 1
    except BaseException:
        traceback.print_exc(file=_err_buf)
        _exit_code = 1
    finally:
        for _k in list(sys.modules.keys()):
            if _k not in _BASE_MODULES:
                sys.modules.pop(_k, None)
        sys.path[:] = _BASE_PATH
        try:
            os.chdir(_BASE_CWD)
        except Exception:
            pass
        if _prev_env is None:
            os.environ.pop("PYTHONPATH", None)
        else:
            os.environ["PYTHONPATH"] = _prev_env

    sys.stdout.write(json.dumps({
        "ok": _exit_code == 0,
        "exit_code": _exit_code,
        "stdout": _out_buf.getvalue(),
        "stderr": _err_buf.getvalue(),
    }) + "\n")
    sys.stdout.flush()
"#;

struct WarmPyProc {
    child: Child,
    stdin: ChildStdin,
    replies: std::sync::mpsc::Receiver<String>,
}

impl WarmPyProc {
    fn spawn() -> SkyResult<Self> {
        let mut cmd = Command::new("python3");
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .env_clear()
            .env("PATH", crate::checks::CHECK_PATH)
            .arg("-I")
            .arg("-B")
            .arg("-u")
            .arg("-c")
            .arg(WARM_PY_BOOTSTRAP)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| SkyError::Io(format!("spawn warm python3: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| SkyError::Io("warm python3 missing stdin".into()))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| SkyError::Io("warm python3 missing stdout".into()))?,
        );
        let (tx, replies) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut stdout = stdout;
            loop {
                let mut line = String::new();
                if stdout
                    .by_ref()
                    .take(1024 * 1024)
                    .read_line(&mut line)
                    .is_err()
                    || !line.ends_with('\n')
                    || tx.send(line).is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            replies,
        })
    }

    fn exec(
        &mut self,
        code: &str,
        cwd: &Path,
        pythonpath: &str,
        timeout_ms: u64,
    ) -> SkyResult<(i64, String, String)> {
        let req = json!({
            "code": code,
            "cwd": cwd.display().to_string(),
            "pythonpath": pythonpath,
        });
        let line = serde_json::to_string(&req).map_err(|e| SkyError::Json(e.to_string()))?;
        writeln!(self.stdin, "{line}").map_err(|e| SkyError::Io(format!("warm py write: {e}")))?;
        self.stdin
            .flush()
            .map_err(|e| SkyError::Io(format!("warm py flush: {e}")))?;

        let resp_line = match self
            .replies
            .recv_timeout(std::time::Duration::from_millis(timeout_ms))
        {
            Ok(line) => line,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Ok((-1, String::new(), "time limit exceeded".into()));
            }
            Err(_) => return Err(SkyError::Io("warm python3 closed its output".into())),
        };
        let v: Value =
            serde_json::from_str(resp_line.trim()).map_err(|e| SkyError::Json(e.to_string()))?;
        let exit_code = v.get("exit_code").and_then(Value::as_i64).unwrap_or(1);
        let stdout = v
            .get("stdout")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let stderr = v
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok((exit_code, stdout, stderr))
    }
}

impl Drop for WarmPyProc {
    fn drop(&mut self) {
        crate::checks::terminate(&mut self.child);
    }
}

fn warm_slot() -> &'static Mutex<Option<WarmPyProc>> {
    static SLOT: OnceLock<Mutex<Option<WarmPyProc>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Runs inline Python 3 code on the pre-warmed persistent interpreter (~1-3ms vs ~75ms cold spawn).
pub fn run_warm_python(
    code: &str,
    cwd: &Path,
    pythonpath: &str,
    timeout_ms: u64,
) -> SkyResult<(i64, u64, String, String)> {
    let start = Instant::now();
    let mut guard = warm_slot()
        .lock()
        .map_err(|_| SkyError::Io("warm python lock poisoned".into()))?;
    if guard.is_none() {
        *guard = Some(WarmPyProc::spawn()?);
    }
    let res = guard
        .as_mut()
        .unwrap()
        .exec(code, cwd, pythonpath, timeout_ms);
    if matches!(res, Err(_) | Ok((-1, _, _))) {
        *guard = None;
    }
    let (code, out, err) = res?;
    Ok((code, start.elapsed().as_millis() as u64, out, err))
}

/// Detects simple inline Python check commands eligible for the pre-warmed daemon:
/// e.g. `python3 -B -c "..."` or `PYTHONPATH=src python3 -B -c "..."` (no shell pipes/redirects).
pub fn parse_inline_python_check(command: &str) -> Option<(String, String)> {
    let trimmed = command.trim();
    // Reject shell chaining/redirection/subshells
    for forbidden in ["&&", "||", "|", ">", "<", "$(", "`"] {
        if trimmed.contains(forbidden) {
            return None;
        }
    }
    let mut rest = trimmed;
    let mut pythonpath = String::new();
    if let Some(after_pp) = rest.strip_prefix("PYTHONPATH=") {
        let (val, tail) = after_pp.split_once(char::is_whitespace)?;
        pythonpath = val.trim_matches(['\'', '"']).to_string();
        rest = tail.trim_start();
    }
    let after_py = rest
        .strip_prefix("python3 ")
        .or_else(|| rest.strip_prefix("python "))?;
    let mut r = after_py.trim_start();
    if let Some(after_b) = r.strip_prefix("-B ") {
        r = after_b.trim_start();
    }
    let after_c = r.strip_prefix("-c ")?.trim();
    if after_c.len() < 2 {
        return None;
    }
    let quote = after_c.as_bytes()[0];
    if (quote != b'"' && quote != b'\'') || after_c.as_bytes()[after_c.len() - 1] != quote {
        return None;
    }
    let inner = &after_c[1..after_c.len() - 1];
    // For single-quoted strings, shell passes verbatim; for double-quoted, unescape \" and \\
    let code = if quote == b'\'' {
        if inner.contains('\'') {
            return None;
        }
        inner.to_string()
    } else {
        let mut unescaped = String::with_capacity(inner.len());
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.peek() {
                    Some('"') => {
                        chars.next();
                        unescaped.push('"');
                    }
                    Some('\\') => {
                        chars.next();
                        unescaped.push('\\');
                    }
                    Some('$') => {
                        chars.next();
                        unescaped.push('$');
                    }
                    _ => unescaped.push('\\'),
                }
            } else if c == '"' {
                // Unescaped quote inside means complex shell quoting -> fall back to /bin/sh
                return None;
            } else {
                unescaped.push(c);
            }
        }
        unescaped
    };
    Some((pythonpath, code))
}
