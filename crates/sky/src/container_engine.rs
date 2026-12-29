//! Isolated raw-argv checks through a local Docker/Podman CLI. Never use
//! the ambient Docker context, forward credentials, or bind mount host files.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::command::{CommandPaths, CommandReceipt};
use crate::model_client::Deadline;
use crate::sealed::PolicyRow;

const OUT_LIMIT: usize = 16 * 1024 * 1024;
const MIB: i64 = 1024 * 1024;
const MEMORY_BYTES: i64 = 2048 * MIB;
const TMPFS_WORK: &str = "/work:rw,nosuid,nodev,size=512m,mode=1777";
const TMPFS_WORK_OPTS: &[&str] = &["mode=1777", "nodev", "nosuid", "rw", "size=512m"];
const CONTAINER_USER: &str = "65534:65534";
const CONTAINER_UID: u64 = 65534;
const CONTAINER_GID: u64 = 65534;
const PROBE_BEGIN: &str = "SKY-PROBE-v1-BEGIN";
const PROBE_END: &str = "SKY-PROBE-v1-END";
// Slack beyond the in-container timeout for the outer capture backstop,
// mirroring the Python transport's `seconds + 10` exec budget.
const OUTER_SLACK: Duration = Duration::from_secs(10);
const BOUNDARY_PROBE: &str = r#"set -eu
umask 077
# Read the trusted shell's own status before unpacking or executing project data.
masks=0
while read -r key value rest; do
    case "$key" in
        CapInh:|CapPrm:|CapEff:|CapBnd:|CapAmb:)
            case "$value" in ''|*[!0]*) exit 126;; esac
            masks=$((masks + 1));;
    esac
done < /proc/self/status
test "$masks" -eq 5 || exit 126
printf '%s\n' 'SKY-PROBE-v1-BEGIN'
cat /proc/self/status
printf '%s\n' 'SKY-PROBE-v1-END'"#;

const CHECK: &str = r#"mkdir -p /work/project /work/home /work/tmp /work/cargo
cd /work/project
tar -xf -
for cache in registry git; do
    if test -d "/opt/sky/cargo/$cache"; then cp -R "/opt/sky/cargo/$cache" /work/cargo/ || exit 1; fi
done
if test -d /opt/sky/node-deps && ! test -r /opt/sky/node-deps/project.sha256; then
    printf '%s\n' 'Cannot read prepared Node dependency checksums' >&2
    exit 1
fi
if test -f /opt/sky/node-deps/project.sha256 && sha256sum -c /opt/sky/node-deps/project.sha256 >/dev/null 2>&1; then
    if test -f /opt/sky/node-deps/workspaces; then
        (cd /opt/sky/node-deps/project && find . -type d -name node_modules -prune -exec sh -ec '
            for d do
                parent=/work/project/${d%/*}
                test ! -d "$parent" || cp -a "$d" "$parent/"
            done' sky-deps {} +)
    else
        ln -s /opt/sky/node-deps/project/node_modules node_modules
    fi
fi
# Expose image-installed console scripts only after trusted workspace setup.
export PATH="/opt/sky/python-venv/bin:$PATH"
exec "$@" </dev/null"#;

// Only inspect the fixed PATH. A shell builtin/alias may be reported by
// command -v even when raw exec cannot launch it. Never run the check itself.
const CHECK_EXECUTABLES: &str = r#"export PATH="/opt/sky/python-venv/bin:$PATH"
IFS=:
i=0
for tool do
    found=0
    for dir in $PATH; do
        if test -f "$dir/$tool" && test -x "$dir/$tool"; then found=1; break; fi
    done
    if test "$found" -eq 0; then printf 'missing %s\n' "$i"; exit 42; fi
    i=$((i + 1))
done
printf 'available\n'"#;

// Pinned container environment. PATH resolution inside the container must
// never depend on workspace content or mutable image defaults, so the exact
// list is passed at create time and attested exactly after inspection.
const CONTAINER_ENV: &[(&str, &str)] = &[
    (
        "PATH",
        "/usr/local/go/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin",
    ),
    ("HOME", "/work/home"),
    ("TMPDIR", "/work/tmp"),
    ("LANG", "C.UTF-8"),
    ("CARGO_NET_OFFLINE", "true"),
    ("CARGO_HOME", "/work/cargo"),
    ("GOMODCACHE", "/opt/sky/go-mod"),
    ("GOCACHE", "/work/home/go-cache"),
    ("GOPROXY", "off"),
    ("GOTOOLCHAIN", "local"),
];

fn hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Accept Docker and Podman inspect output, and store one canonical digest.
pub fn image_digest(id: &str) -> Option<&str> {
    let digest = id.strip_prefix("sha256:").unwrap_or(id);
    hash(digest).then_some(digest)
}

fn valid_image(image: &str) -> bool {
    if let Some(id) = image.strip_prefix("sha256:") {
        return hash(id);
    }
    image.split_once("@sha256:").is_some_and(|(name, id)| {
        !name.is_empty()
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./-_:".contains(&b))
            && hash(id)
    })
}

fn object(fields: Vec<(&str, crate::json::JsonValue)>) -> crate::json::JsonValue {
    crate::json::JsonValue::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

fn set_field(object: &mut crate::json::JsonValue, key: &str, value: crate::json::JsonValue) {
    let crate::json::JsonValue::Object(fields) = object else {
        unreachable!("OCI profile document must be an object");
    };
    if let Some((_, slot)) = fields.iter_mut().find(|(name, _)| name == key) {
        *slot = value;
    } else {
        fields.push((key.into(), value));
    }
}

fn field<'a>(
    value: Option<&'a crate::json::JsonValue>,
    key: &str,
) -> Option<&'a crate::json::JsonValue> {
    value.and_then(|value| value.get(key))
}

fn index(value: &crate::json::JsonValue, index: usize) -> Option<&crate::json::JsonValue> {
    value.as_array().and_then(|items| items.get(index))
}

/// Python-style falsiness for inspect values: missing, null, false, zero,
/// empty array and empty object all count as absent.
fn absent(value: Option<&crate::json::JsonValue>) -> bool {
    use crate::json::JsonValue as J;
    match value {
        None | Some(J::Null) => true,
        Some(J::Bool(b)) => !*b,
        Some(J::Number(n)) => n.parse::<f64>() == Ok(0.0),
        Some(J::Array(items)) => items.is_empty(),
        Some(J::Object(entries)) => entries.is_empty(),
        Some(J::String(_)) => false,
    }
}

fn str_array(value: Option<&crate::json::JsonValue>) -> Option<Vec<String>> {
    value?
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// Native OCI architecture shared by setup and runtime image validation.
pub fn expected_image_architecture() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    }
}

fn validate_image_shape(image: Option<&crate::json::JsonValue>) -> Result<Vec<String>, String> {
    if field(image, "Os").and_then(|v| v.as_str()) != Some("linux") {
        return Err("Expected a Linux toolchain image".into());
    }
    if field(image, "Architecture").and_then(|v| v.as_str()) != Some(expected_image_architecture())
    {
        return Err("Container image architecture does not match this host".into());
    }
    if !absent(field(field(image, "Config"), "Volumes")) {
        return Err("Expected a Linux image without implicit volumes".into());
    }
    let env = str_array(field(field(image, "Config"), "Env")).unwrap_or_default();
    if env
        .iter()
        .any(|row| !row.contains('=') || row.contains('\0'))
    {
        return Err("Invalid image environment".into());
    }
    Ok(env)
}

#[cfg(any(windows, test))]
mod wsl;

/// Resolve the operator's opt-in endpoint before looking for a Windows Docker CLI.
pub fn wsl_launcher(kind: &str, endpoint: &str) -> Result<Option<PathBuf>, String> {
    if !endpoint.starts_with("wsl://") {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        wsl::distribution(kind, endpoint)?;
        wsl::system_binary().map(Some)
    }
    #[cfg(not(windows))]
    {
        let _ = kind;
        Err("wsl:// endpoints require native Windows Sky and Docker in WSL2".into())
    }
}

pub struct Engine {
    binary: PathBuf,
    endpoint: String,
    kind: String,
}

impl Engine {
    pub fn wsl_distribution(&self) -> Option<&str> {
        self.endpoint.strip_prefix("wsl://")
    }

    pub fn command(&self) -> Command {
        #[cfg(windows)]
        if let Some(name) = self.wsl_distribution() {
            return wsl::docker(&self.binary, name);
        }
        let mut cmd = Command::new(&self.binary);
        cmd.env_clear();
        for name in [
            "HOME",
            "USERPROFILE",
            "SystemRoot",
            "TMP",
            "TEMP",
            "TMPDIR",
            "XDG_RUNTIME_DIR",
        ] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        if self.kind == "docker" {
            cmd.arg("--host").arg(&self.endpoint);
        } else {
            cmd.arg("--remote").arg("--url").arg(&self.endpoint);
        }
        cmd
    }

    pub fn load(doc: &crate::json::JsonValue) -> Result<Self, String> {
        let engine = Self::parse(doc)?;
        #[cfg(windows)]
        if let Some(name) = engine.wsl_distribution() {
            wsl::verify(
                &engine.binary,
                name,
                Instant::now() + Duration::from_secs(15),
                &AtomicBool::new(false),
            )?;
        }
        Ok(engine)
    }

    fn parse(doc: &crate::json::JsonValue) -> Result<Self, String> {
        let kind = doc
            .get("engine")
            .and_then(|v| v.as_str())
            .ok_or("Invalid OCI kind")?;
        if !matches!(kind, "docker" | "podman") {
            return Err("Invalid OCI kind".into());
        }
        let binary = PathBuf::from(
            doc.get("binary")
                .and_then(|v| v.as_str())
                .ok_or("Invalid OCI binary")?,
        );
        if !binary.is_absolute() || !binary.is_file() {
            return Err("Missing pinned engine CLI".into());
        }
        let endpoint = doc
            .get("endpoint")
            .and_then(|v| v.as_str())
            .ok_or("Missing engine endpoint")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let path = Path::new(
                endpoint
                    .strip_prefix("unix://")
                    .ok_or("OCI requires a local Unix socket")?,
            );
            let meta = std::fs::metadata(path).map_err(|_| "OCI socket unavailable")?;
            if !path.is_absolute()
                || !meta.file_type().is_socket()
                || !(meta.uid() == 0 || meta.uid() == rustix::process::getuid().as_raw())
                || meta.mode() & 0o002 != 0
            {
                return Err("Untrusted OCI socket".into());
            }
        }
        #[cfg(windows)]
        if let Some(launcher) = wsl_launcher(kind, endpoint)? {
            if binary != launcher {
                return Err("The WSL endpoint requires the system wsl.exe".into());
            }
        } else if endpoint != "npipe:////./pipe/dockerDesktopLinuxEngine" || kind != "docker" {
            return Err("Windows requires the Docker Desktop Linux engine pipe or an explicit wsl://DISTRO Docker endpoint".into());
        }
        Ok(Self {
            binary,
            kind: kind.into(),
            endpoint: endpoint.into(),
        })
    }
}

struct Output {
    status: std::process::ExitStatus,
    out: Vec<u8>,
    err: Vec<u8>,
}

enum Capture {
    Exited(Output),
    // The capture deadline was reached or cancellation was requested. The
    // bounded partial output collected so far is preserved, never discarded.
    Expired { out: Vec<u8>, err: Vec<u8> },
}

mod capture_io;
use capture_io::capture;

/// Capture for engine operations whose partial output is irrelevant on
/// deadline expiry; the caller classifies ROW_TIMEOUT versus budget
/// exhaustion from its own deadline knowledge.
fn run_capture(
    cmd: Command,
    args: &[String],
    end: Instant,
    cancel: &AtomicBool,
) -> Result<Output, String> {
    match capture(cmd, args, None, end, cancel)? {
        Capture::Exited(output) => Ok(output),
        Capture::Expired { .. } => Err(if cancel.load(Ordering::Relaxed) {
            "CANCELLED"
        } else {
            "ROW_TIMEOUT"
        }
        .into()),
    }
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

// A stopped Docker Desktop daemon and an absent image can have the same
// exit status. Never return engine stderr (it may contain private paths).
pub fn image_inspection_failure(stderr: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if text.contains("cannot connect to the docker daemon")
        || text.contains("error during connect")
        || text.contains("failed to connect to the docker api")
        || text.contains("cannot connect to podman")
    {
        "Cannot connect to the configured OCI engine"
    } else if text.contains("no such image:") || text.contains("image not known") {
        "Image not installed"
    } else {
        "Cannot inspect the OCI image"
    }
}

pub fn provision(
    kind: &str,
    binary: &Path,
    endpoint: &str,
    image: &str,
    pull: bool,
) -> Result<crate::json::JsonValue, String> {
    provision_until(
        kind,
        binary,
        endpoint,
        image,
        pull,
        Instant::now() + Duration::from_secs(600),
    )
}

/// Use the caller's deadline for local checks that must not wait for a pull.
pub fn provision_until(
    kind: &str,
    binary: &Path,
    endpoint: &str,
    image: &str,
    pull: bool,
    end: Instant,
) -> Result<crate::json::JsonValue, String> {
    if !valid_image(image) {
        return Err("Use an immutable image ID or repository@sha256:digest".into());
    }
    let mut doc = object(vec![
        ("engine", crate::json::JsonValue::String(kind.into())),
        (
            "binary",
            crate::json::JsonValue::String(
                binary
                    .to_str()
                    .ok_or("OCI engine binary path is not valid UTF-8")?
                    .into(),
            ),
        ),
        ("endpoint", crate::json::JsonValue::String(endpoint.into())),
        ("image", crate::json::JsonValue::String(image.into())),
    ]);
    let engine = Engine::load(&doc)?;
    let cancel = AtomicBool::new(false);
    if pull {
        if !image.contains('@') {
            return Err("Pull requires an immutable repository digest".into());
        }
        if !run_capture(engine.command(), &args(&["pull", image]), end, &cancel)?
            .status
            .success()
        {
            return Err("Image pull failed".into());
        }
    }
    let inspected = run_capture(
        engine.command(),
        &args(&["image", "inspect", image]),
        end,
        &cancel,
    )?;
    if !inspected.status.success() {
        return Err(image_inspection_failure(&inspected.err).into());
    }
    let text = std::str::from_utf8(&inspected.out).map_err(|_| "Invalid image inspection")?;
    let rows: crate::json::JsonValue =
        crate::json::parse_control(text).map_err(|_| "Invalid image inspection")?;
    let img = index(&rows, 0);
    validate_image_shape(img)?;
    let id = field(img, "Id")
        .and_then(|v| v.as_str())
        .ok_or("Missing image ID")?;
    let digest = image_digest(id).ok_or("Invalid image ID")?;
    if image
        .strip_prefix("sha256:")
        .is_some_and(|pin| pin != digest)
    {
        return Err("Pinned base image changed".into());
    }
    set_field(
        &mut doc,
        "image_id",
        crate::json::JsonValue::String(format!("sha256:{digest}")),
    );
    Ok(doc)
}

fn hex_int(text: &str) -> Option<u64> {
    u64::from_str_radix(text.trim(), 16).ok()
}

type ProbeFields = Vec<(String, String)>;

/// Parse the runtime probe emitted by the pinned check shell before it execs
/// the check argv. The probe reflects the exact process boundary the check
/// inherits (no_new_privs, seccomp and capabilities survive exec), and it is
/// the first output in the stream, so check output cannot forge or precede it.
fn strip_probe(out: &[u8]) -> Option<(ProbeFields, &[u8])> {
    let begin = format!("{PROBE_BEGIN}\n");
    let rest = out.strip_prefix(begin.as_bytes())?;
    let end_marker = format!("{PROBE_END}\n");
    let pos = rest
        .windows(end_marker.len())
        .position(|w| w == end_marker.as_bytes())?;
    let body = &rest[..pos];
    let after = &rest[pos + end_marker.len()..];
    let mut rows = Vec::new();
    for line in body.split(|&b| b == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            return None;
        };
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once(':')?;
        rows.push((key.trim().to_string(), value.trim().to_string()));
    }
    Some((rows, after))
}

fn probe_boundary_valid(rows: &[(String, String)]) -> bool {
    let lookup = |key: &str| {
        rows.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    let ids_valid = |key: &str, expected: u64| {
        lookup(key).is_some_and(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            !columns.is_empty() && columns.iter().all(|c| c.parse::<u64>() == Ok(expected))
        })
    };
    let groups_valid = lookup("Groups").is_some_and(|line| {
        line.split_whitespace()
            .all(|g| g.parse::<u64>() == Ok(CONTAINER_GID))
    });
    ids_valid("Uid", CONTAINER_UID)
        && ids_valid("Gid", CONTAINER_GID)
        && groups_valid
        && lookup("CapEff").and_then(hex_int) == Some(0)
        && lookup("CapBnd").and_then(hex_int) == Some(0)
        && lookup("NoNewPrivs") == Some("1")
        && lookup("Seccomp") == Some("2")
}

// The trusted shell escapes natural exits that overlap GNU/BusyBox timeout
// statuses. Only the timeout utility itself can return a reserved status.
fn decode_exit(code: i32, stderr: &mut Vec<u8>) -> Result<(i32, bool), String> {
    if code == 125 {
        for original in [124, 125, 137, 143] {
            let trailer = format!("\nSKY-NATURAL-EXIT={original}\n");
            if stderr.ends_with(trailer.as_bytes()) {
                stderr.truncate(stderr.len() - trailer.len());
                return Ok((original, false));
            }
        }
        return Err("Missing OCI command exit receipt".into());
    }
    Ok((code, matches!(code, 124 | 137 | 143)))
}

fn exact_env_matches(
    actual: Option<&crate::json::JsonValue>,
    image_env: &[String],
    podman: bool,
) -> bool {
    let Some(actual) = actual.and_then(|v| v.as_array()) else {
        return false;
    };
    let mut expected: Vec<(String, String)> = Vec::new();
    let merge = |row: &str, expected: &mut Vec<(String, String)>| {
        if let Some((key, value)) = row.split_once('=') {
            if let Some((_, slot)) = expected.iter_mut().find(|(name, _)| name == key) {
                *slot = value.to_string();
            } else {
                expected.push((key.to_string(), value.to_string()));
            }
        }
    };
    for row in image_env {
        merge(row, &mut expected);
    }
    for (key, value) in CONTAINER_ENV {
        merge(&format!("{key}={value}"), &mut expected);
    }
    if podman {
        merge("container=podman", &mut expected);
    }
    let mut observed: Vec<(String, String)> = Vec::new();
    for row in actual {
        let Some(row) = row.as_str() else {
            return false;
        };
        let Some((key, value)) = row.split_once('=') else {
            return false;
        };
        if observed.iter().any(|(name, _)| name == key) {
            return false;
        }
        observed.push((key.to_string(), value.to_string()));
    }
    observed.len() == expected.len()
        && observed
            .iter()
            .all(|(key, value)| expected.iter().any(|(k, v)| k == key && v == value))
}

fn exact_tmpfs_matches(
    tmpfs: Option<&crate::json::JsonValue>,
    extra_allowed_opt: Option<&str>,
) -> bool {
    let Some(entries) = tmpfs.and_then(|v| v.as_object()) else {
        return false;
    };
    if entries.len() != 1 {
        return false;
    }
    let Some((path, value)) = entries.first() else {
        return false;
    };
    if path != "/work" {
        return false;
    }
    let Some(options) = value.as_str() else {
        return false;
    };
    let mut expected: Vec<&str> = TMPFS_WORK_OPTS.to_vec();
    if let Some(extra) = extra_allowed_opt {
        expected.push(extra);
        expected.sort_unstable();
    }
    let mut observed: Vec<&str> = options.split(',').collect();
    observed.sort_unstable();
    observed == expected
}

#[derive(Clone, Copy)]
struct ContainerIdentity<'a> {
    name: &'a str,
    owner: &'a str,
    id: &'a str,
}

fn create_argv(
    kind: &str,
    ContainerIdentity { name, owner, id }: ContainerIdentity<'_>,
    arch: &str,
    inner_seconds: f64,
    row_argv: &[String],
    script: &str,
) -> (Vec<String>, Vec<String>) {
    let mut create = args(&[
        "create",
        "-i",
        "--name",
        name,
        "--label",
        &format!("sky.owner={owner}"),
        "--pull=never",
        &format!("--platform=linux/{arch}"),
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        &format!("--user={CONTAINER_USER}"),
        "--ipc=private",
        "--cgroupns=private",
        "--pids-limit=128",
        "--memory=2147483648",
        "--memory-swap=2147483648",
        "--cpu-period=100000",
        "--cpu-quota=200000",
        "--restart=no",
        "--log-driver=none",
        "--no-healthcheck",
        "--workdir=/work",
    ]);
    if kind == "podman" {
        // Remote Podman injects the engine host's proxy variables into
        // containers unless explicitly disabled; credential-free checks must
        // never receive them (oci_macos.py --http-proxy=false). Podman also
        // accepts no Docker-style --runtime flag here.
        create.extend(args(&[
            "--read-only-tmpfs=false",
            "--http-proxy=false",
            "--systemd=false",
            "--sdnotify=ignore",
        ]));
    }
    let tmpfs = if kind == "podman" {
        format!("{TMPFS_WORK},notmpcopyup")
    } else {
        TMPFS_WORK.to_string()
    };
    create.extend(args(&["--tmpfs", &tmpfs]));
    for (key, value) in CONTAINER_ENV {
        create.push(format!("--env={key}={value}"));
    }
    create.push("--entrypoint=/usr/bin/timeout".into());
    create.push(id.into());
    let mut command = args(&[
        // The default Sky image uses BusyBox; GNU timeout also accepts -k.
        "-k",
        "2",
        &format!("{inner_seconds}"),
        "/bin/sh",
        "-c",
        r#"trap 'exit 143' TERM
/bin/sh -ec "$@"
rc=$?
case $rc in 124|125|137|143) printf '\nSKY-NATURAL-EXIT=%s\n' "$rc" >&2; exit 125;; esac
exit "$rc""#,
        "sky-timer",
        &format!("{BOUNDARY_PROBE}\n{script}"),
        "sky-check",
    ]);
    command.extend(row_argv.iter().cloned());
    create.extend(command.iter().cloned());
    (create, command)
}

// Podman on macOS expands --cap-drop=ALL to its default capability list in
// inspect. Accept this one exact representation only with the original flag.
fn expanded_podman_drops(drops: &[String], argv: &[String]) -> bool {
    const DEFAULTS: &[&str] = &[
        "CAP_CHOWN",
        "CAP_DAC_OVERRIDE",
        "CAP_FOWNER",
        "CAP_FSETID",
        "CAP_KILL",
        "CAP_NET_BIND_SERVICE",
        "CAP_SETFCAP",
        "CAP_SETGID",
        "CAP_SETPCAP",
        "CAP_SETUID",
        "CAP_SYS_CHROOT",
    ];
    let mut names: Vec<_> = drops.iter().map(String::as_str).collect();
    names.sort_unstable();
    names == DEFAULTS && argv.iter().any(|arg| arg == "--cap-drop=ALL")
}

fn attest_container(
    kind: &str,
    spec: Option<&crate::json::JsonValue>,
    cid: &str,
    ContainerIdentity { name, owner, id }: ContainerIdentity<'_>,
    expected_cmd: &[String],
    image_env: &[String],
) -> Result<(), String> {
    let podman = kind == "podman";
    let config = field(spec, "Config");
    let host = field(spec, "HostConfig");
    let mut failed: Vec<&str> = Vec::new();
    let mut check = |name: &'static str, ok: bool| {
        if !ok {
            failed.push(name);
        }
    };

    let observed_name = field(spec, "Name").and_then(|v| v.as_str());
    let name_matches = if podman {
        observed_name == Some(name)
    } else {
        observed_name == Some(format!("/{name}").as_str())
    };
    check(
        "owned_container_identity",
        name_matches && field(spec, "Id").and_then(|v| v.as_str()) == Some(cid),
    );
    let observed_image = field(spec, "Image").and_then(|v| v.as_str()).unwrap_or("");
    check(
        "image_id",
        if podman {
            image_digest(observed_image)
                .is_some_and(|digest| Some(digest) == id.strip_prefix("sha256:"))
        } else {
            observed_image == id
        },
    );
    check(
        "image_reference",
        field(config, "Image").and_then(|v| v.as_str()) == Some(id),
    );
    check(
        "nonroot_uid_gid",
        field(config, "User").and_then(|v| v.as_str()) == Some(CONTAINER_USER),
    );
    check(
        "entrypoint",
        str_array(field(config, "Entrypoint")) == Some(vec!["/usr/bin/timeout".to_string()]),
    );
    check(
        "command",
        str_array(field(config, "Cmd")).as_deref() == Some(expected_cmd),
    );
    check(
        "cwd",
        field(config, "WorkingDir").and_then(|v| v.as_str()) == Some("/work"),
    );
    check(
        "network_none",
        field(host, "NetworkMode").and_then(|v| v.as_str()) == Some("none"),
    );
    check(
        "readonly_rootfs",
        field(host, "ReadonlyRootfs").and_then(|v| v.as_bool()) == Some(true),
    );
    let capdrop_exact = str_array(field(host, "CapDrop")).is_some_and(|drops| {
        (drops.len() == 1 && drops[0].eq_ignore_ascii_case("ALL"))
            || (podman
                && str_array(field(config, "CreateCommand"))
                    .is_some_and(|argv| expanded_podman_drops(&drops, &argv)))
    });
    check(
        "capabilities_dropped",
        capdrop_exact && absent(field(host, "CapAdd")),
    );
    let security = str_array(field(host, "SecurityOpt")).unwrap_or_default();
    check(
        "no_new_privileges",
        security.len() == 1
            && matches!(
                security[0].as_str(),
                "no-new-privileges" | "no-new-privileges:true"
            ),
    );
    check(
        "not_privileged",
        field(host, "Privileged").and_then(|v| v.as_bool()) == Some(false),
    );
    if podman {
        check(
            "crun_runtime",
            field(spec, "OCIRuntime").and_then(|v| v.as_str()) == Some("crun"),
        );
    } else {
        check(
            "runc_runtime",
            field(host, "Runtime").and_then(|v| v.as_str()) == Some("runc"),
        );
    }
    let namespaces = if podman {
        ["PidMode", "IpcMode", "UTSMode", "CgroupMode"]
            .iter()
            .all(|key| field(host, key).and_then(|v| v.as_str()) == Some("private"))
    } else {
        field(host, "PidMode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty()
            && field(host, "IpcMode").and_then(|v| v.as_str()) == Some("private")
            && field(host, "UTSMode")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .is_empty()
            && field(host, "CgroupnsMode").and_then(|v| v.as_str()) == Some("private")
    };
    check("private_namespaces", namespaces);
    check(
        "no_user_namespace_override",
        field(host, "UsernsMode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty(),
    );
    check(
        "pids_limit",
        field(host, "PidsLimit").and_then(|v| v.as_i64()) == Some(128),
    );
    check(
        "memory_limit",
        field(host, "Memory").and_then(|v| v.as_i64()) == Some(MEMORY_BYTES)
            && field(host, "MemorySwap").and_then(|v| v.as_i64()) == Some(MEMORY_BYTES),
    );
    let cpu_exact = field(host, "CpuPeriod").and_then(|v| v.as_i64()) == Some(100000)
        && field(host, "CpuQuota").and_then(|v| v.as_i64()) == Some(200000)
        && if podman {
            field(host, "NanoCpus").and_then(|v| v.as_i64()) == Some(2_000_000_000)
        } else {
            absent(field(host, "NanoCpus"))
        };
    check("cpu_limit", cpu_exact);
    check(
        "no_extra_devices",
        absent(field(host, "Devices"))
            && absent(field(host, "DeviceRequests"))
            && absent(field(host, "DeviceCgroupRules")),
    );
    let mut network_keys: Vec<&str> = vec![
        "GroupAdd",
        "ExtraHosts",
        "PortBindings",
        "PublishAllPorts",
        "Links",
        "Sysctls",
    ];
    if podman {
        network_keys.extend(["Dns", "DnsOptions", "DnsSearch"]);
    }
    check(
        "no_extra_network_or_groups",
        network_keys.iter().all(|key| absent(field(host, key))),
    );
    check(
        "no_user_mounts",
        absent(field(host, "Binds"))
            && absent(field(host, "Mounts"))
            && absent(field(host, "VolumesFrom"))
            && absent(field(config, "Volumes"))
            && (!podman || absent(field(spec, "Mounts"))),
    );
    if podman {
        check(
            "exact_tmpfs_policy",
            exact_tmpfs_matches(field(host, "Tmpfs"), Some("rprivate")),
        );
    } else {
        let mounts_ok = field(spec, "Mounts")
            .and_then(|v| v.as_array())
            .is_some_and(|mounts| {
                mounts.iter().all(|m| {
                    m.get("Type").and_then(|v| v.as_str()) == Some("tmpfs")
                        && m.get("Destination").and_then(|v| v.as_str()) == Some("/work")
                        && absent(m.get("Source"))
                }) && {
                    let mut destinations: Vec<&str> = mounts
                        .iter()
                        .filter_map(|m| m.get("Destination").and_then(|v| v.as_str()))
                        .collect();
                    destinations.sort_unstable();
                    destinations.dedup();
                    destinations.len() == mounts.len()
                }
            });
        check("only_known_tmpfs_mounts", mounts_ok);
        check(
            "exact_tmpfs_policy",
            exact_tmpfs_matches(field(host, "Tmpfs"), None),
        );
    }
    check(
        "exact_pinned_environment",
        exact_env_matches(field(config, "Env"), image_env, podman),
    );
    let restart = field(host, "RestartPolicy");
    check(
        "no_restart",
        matches!(
            field(restart, "Name").and_then(|v| v.as_str()),
            Some("no" | "")
        ) && absent(field(restart, "MaximumRetryCount")),
    );
    check(
        "no_container_logging",
        field(field(host, "LogConfig"), "Type").and_then(|v| v.as_str()) == Some("none"),
    );
    check(
        "no_healthcheck",
        str_array(field(field(config, "Healthcheck"), "Test")) == Some(vec!["NONE".to_string()]),
    );
    check(
        "owner_label",
        field(field(config, "Labels"), "sky.owner").and_then(|v| v.as_str()) == Some(owner),
    );

    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "OCI isolation attestation failed: {}",
            failed.join(",")
        ))
    }
}

fn inspected_exit(
    kind: &str,
    cid: &str,
    container: Option<&crate::json::JsonValue>,
    attached: Option<i32>,
) -> Result<Option<i32>, String> {
    let state = field(container, "State");
    if field(container, "Id").and_then(|v| v.as_str()) != Some(cid)
        || field(state, "OOMKilled").and_then(|v| v.as_bool()) != Some(false)
        || field(state, "Error")
            .and_then(|v| v.as_str())
            .is_some_and(|e| !e.is_empty())
    {
        return Err("Container did not exit cleanly".into());
    }
    match field(state, "Status").and_then(|v| v.as_str()) {
        Some("exited") => {}
        // Podman can report stopped after the process exits, before its
        // runtime cleanup has advanced the container to exited.
        Some("stopped")
            if kind == "podman"
                && field(state, "Running").and_then(|v| v.as_bool()) == Some(false)
                && field(state, "FinishedAt")
                    .and_then(|v| v.as_str())
                    .is_some_and(|time| !time.is_empty() && !time.starts_with("0001-01-01")) => {}
        Some("running" | "stopping") => return Ok(None),
        _ => return Err("Container did not exit cleanly".into()),
    }
    let code = field(state, "ExitCode")
        .and_then(|v| v.as_i64())
        .and_then(|n| u8::try_from(n).ok())
        .map(i32::from)
        .ok_or("Missing OCI exit code")?;
    if attached != Some(code) {
        return Err("Container attachment failed".into());
    }
    Ok(Some(code))
}

static CLI_COUNTER: AtomicU64 = AtomicU64::new(1);

fn cli_command(engine: &Engine, home: &Path) -> Command {
    // The engine CLI must never read the operator's real HOME: credential
    // helpers, registry logins and engine configuration live there. Point it
    // at artifact-local scratch exactly like the Python transport's cli_env,
    // use a fixed minimal PATH, and keep XDG_RUNTIME_DIR for rootless Podman.
    let mut cmd = engine.command();
    if engine.wsl_distribution().is_some() {
        return cmd;
    }
    cmd.env("HOME", home);
    #[cfg(unix)]
    {
        cmd.env("PATH", "/usr/bin:/bin");
        cmd.env("LANG", "C.UTF-8");
    }
    #[cfg(windows)]
    {
        cmd.env("USERPROFILE", home);
    }
    cmd
}

pub fn execute(
    row: &PolicyRow,
    paths: &CommandPaths,
    cancel: &AtomicBool,
    deadline: Deadline,
) -> Result<CommandReceipt, String> {
    let file = std::env::var_os("SKY_STANDALONE_OCI").ok_or("Missing OCI profile")?;
    execute_profile(row, paths, cancel, deadline, Path::new(&file))
}

enum Outcome {
    // The container exited and post-inspection succeeded.
    Done {
        out: Vec<u8>,
        err: Vec<u8>,
        exit_code: i32,
        timed_out: bool,
    },
    // The outer capture deadline ended the attach before container exit.
    Expired {
        out: Vec<u8>,
        err: Vec<u8>,
        raw_outer_end: Instant,
    },
}

/// Resolve declared raw executables in one restricted container. Shell
/// programs are checked by name; their arguments and project scripts are
/// intentionally left to normal verification.
pub fn missing_check_executable<'a>(
    rows: &'a [PolicyRow],
    paths: &CommandPaths,
    cancel: &AtomicBool,
    deadline: Deadline,
    profile: &Path,
) -> Result<Option<&'a PolicyRow>, String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut candidates = Vec::new();
    for row in rows {
        let Some(tool) = row.argv.first() else {
            return Err("Invalid OCI command".into());
        };
        if !crate::builtin_check::supported(&row.argv)
            && !tool.contains(['/', '\\'])
            && seen.insert(tool)
        {
            candidates.push(row);
        }
    }
    if candidates.is_empty() {
        return Ok(None);
    }
    let probe = PolicyRow {
        id: "check-executables".into(),
        cwd: ".".into(),
        timeout: 30,
        argv: candidates.iter().map(|row| row.argv[0].clone()).collect(),
    };
    let receipt = execute_profile_mode(&probe, paths, cancel, deadline, profile, true)?;
    if receipt.timed_out {
        return Err("CHECK_TIMEOUT".into());
    }
    if !receipt.output_truncated {
        if receipt.exit_code == Some(0) && receipt.stdout == "available\n" {
            return Ok(None);
        }
        if receipt.exit_code == Some(42)
            && let Some(row) = receipt
                .stdout
                .strip_prefix("missing ")
                .and_then(|s| s.strip_suffix('\n'))
                .and_then(|s| s.parse::<usize>().ok())
                .and_then(|index| candidates.get(index))
        {
            return Ok(Some(*row));
        }
    }
    Err("Invalid OCI executable preflight result".into())
}

pub fn execute_profile(
    row: &PolicyRow,
    paths: &CommandPaths,
    cancel: &AtomicBool,
    deadline: Deadline,
    file: &Path,
) -> Result<CommandReceipt, String> {
    execute_profile_mode(row, paths, cancel, deadline, file, false)
}

// Killing wsl.exe can leave a Linux create request in flight. An empty first
// listing cannot prove absence. Keep the owner filter for every query, reserve
// time for removal, and report ambiguity if the result never arrives.
fn cleanup_listing(
    wsl_create_interrupted: bool,
    until: Instant,
    mut query: impl FnMut(Instant) -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    if !wsl_create_interrupted {
        return query(until);
    }
    let cutoff = until - Duration::from_secs(5);
    while Instant::now() < cutoff {
        let ids = query(cutoff)?;
        if !ids.trim_ascii().is_empty() {
            return Ok(ids);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("Cannot confirm cleanup after interrupted WSL container creation".into())
}

fn execute_profile_mode(
    row: &PolicyRow,
    paths: &CommandPaths,
    cancel: &AtomicBool,
    deadline: Deadline,
    file: &Path,
    probe_executables: bool,
) -> Result<CommandReceipt, String> {
    if !paths.extra_read.is_empty()
        || row.cwd != "."
        || !(1..=120).contains(&row.timeout)
        || row.argv.is_empty()
    {
        return Err("Invalid OCI command".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("CANCELLED".into());
    }
    let start = Instant::now();
    if matches!(deadline, Deadline::At(end) if start >= end) {
        return Err("BUDGET_EXHAUSTED".into());
    }
    let profile = crate::contract::read_control_file(file)?;
    let doc: crate::json::JsonValue =
        crate::json::parse_control(&profile).map_err(|_| "Invalid OCI profile")?;
    let engine = Engine::parse(&doc)?;
    let id = doc
        .get("image_id")
        .and_then(|v| v.as_str())
        .filter(|id| id.strip_prefix("sha256:").is_some_and(hash))
        .ok_or("Invalid image ID")?
        .to_string();
    let row_end = start + Duration::from_secs(row.timeout);
    let model_end = match deadline {
        Deadline::Unlimited => None,
        Deadline::At(t) => Some(t),
    };
    let bounded = |instant: Instant| -> Instant {
        match model_end {
            Some(end) => end.min(instant),
            None => instant,
        }
    };
    let op_end = bounded(row_end);
    // When the model budget is the tighter constraint, deadline expiry is
    // budget exhaustion, never a row timeout or a backend failure.
    let row_is_binding = model_end.is_none_or(|end| row_end <= end);

    let timeout_receipt = |out: Vec<u8>, err: Vec<u8>| -> CommandReceipt {
        // Preserve the capture-limit flag independently of the display excerpt.
        let byte_limited = out.len().saturating_add(err.len()) > OUT_LIMIT;
        let stdout_raw = strip_probe(&out).map(|(_, rest)| rest).unwrap_or(&out);
        let stdout = String::from_utf8_lossy(stdout_raw);
        let stderr = String::from_utf8_lossy(&err);
        CommandReceipt {
            exit_code: None,
            timed_out: true,
            wall_seconds: start.elapsed().as_secs_f64(),
            stdout: stdout.chars().take(12000).collect(),
            stderr: stderr.chars().take(12000).collect(),
            output_truncated: byte_limited,
        }
    };

    // Artifact-local CLI home; the engine CLI must never see the operator's
    // real HOME. Rootless Podman still receives XDG_RUNTIME_DIR.
    let sequence = CLI_COUNTER.fetch_add(1, Ordering::Relaxed);
    let cli_home = paths
        .scratch
        .join(format!(".oci-home-{}-{sequence}", std::process::id()));
    std::fs::create_dir(&cli_home).map_err(|_| "Cannot allocate OCI CLI home")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&cli_home, std::fs::Permissions::from_mode(0o700));
    }
    let cli_home = cli_home.as_path();

    let mut random = [0; 32];
    crate::secutil::fill_random(&mut random).map_err(|_| "Cannot allocate OCI identity")?;
    let owner = crate::sha256::hex(&random);
    let name = format!("sky-{}", &owner[..24]);

    let check_budget = || {
        if cancel.load(Ordering::Relaxed) {
            Err("CANCELLED".into())
        } else if Instant::now() >= op_end {
            Err("ROW_TIMEOUT".into())
        } else {
            Ok(())
        }
    };
    let mut creation_attempted = false;
    let mut wsl_create_interrupted = false;
    let mut run = || -> Result<Outcome, String> {
        #[cfg(windows)]
        if let Some(name) = engine.wsl_distribution() {
            wsl::verify(&engine.binary, name, op_end, cancel)?;
        }
        let archive = if probe_executables {
            Vec::new()
        } else {
            crate::container_input::archive(&paths.workspace, check_budget)?
        };
        // Charge image preflight, archiving and creation against the row
        // budget exactly like the Python helper charges environment setup.
        check_budget()?;
        let inspected = run_capture(
            cli_command(&engine, cli_home),
            &args(&["image", "inspect", &id]),
            op_end,
            cancel,
        )?;
        if !inspected.status.success() {
            return Err(image_inspection_failure(&inspected.err).into());
        }
        let text = std::str::from_utf8(&inspected.out).map_err(|_| "Invalid image inspection")?;
        let rows: crate::json::JsonValue =
            crate::json::parse_control(text).map_err(|_| "Invalid image inspection")?;
        let image = index(&rows, 0);
        let image_env = validate_image_shape(image)?;
        let observed_id = field(image, "Id").and_then(|v| v.as_str()).unwrap_or("");
        if image_digest(observed_id) != id.strip_prefix("sha256:") {
            return Err("Pinned image does not match the installed image".into());
        }
        let arch = field(image, "Architecture")
            .and_then(|v| v.as_str())
            .ok_or("Missing image architecture")?
            .to_string();

        // The in-container timeout is the row budget remaining after setup,
        // never the full row timeout; the outer capture deadline adds slack so
        // the inner timeout fires first and output arrives through the normal
        // container-exit path.
        let remaining = row_end
            .saturating_duration_since(Instant::now())
            .as_secs_f64();
        if remaining <= 0.0 {
            return Err("ROW_TIMEOUT".into());
        }
        let inner = remaining;
        let script = if probe_executables {
            CHECK_EXECUTABLES
        } else {
            CHECK
        };
        let identity = ContainerIdentity {
            name: &name,
            owner: &owner,
            id: &id,
        };
        let (create, expected_cmd) =
            create_argv(&engine.kind, identity, &arch, inner, &row.argv, script);

        check_budget()?;
        creation_attempted = true;
        let created = run_capture(cli_command(&engine, cli_home), &create, op_end, cancel);
        wsl_create_interrupted = created.is_err() && engine.wsl_distribution().is_some();
        let created = created?;
        if !created.status.success() {
            return Err("OCI create failed".into());
        }
        let cid = std::str::from_utf8(&created.out)
            .map_err(|_| "Invalid container identity")?
            .trim()
            .to_string();
        if !hash(&cid) {
            return Err("Invalid container identity".into());
        }
        let result = run_capture(
            cli_command(&engine, cli_home),
            &args(&["inspect", &cid]),
            op_end,
            cancel,
        )?;
        if !result.status.success() {
            return Err("Container attestation failed".into());
        }
        let text = std::str::from_utf8(&result.out).map_err(|_| "Container attestation failed")?;
        let inspect: crate::json::JsonValue =
            crate::json::parse_control(text).map_err(|_| "Container attestation failed")?;
        attest_container(
            &engine.kind,
            index(&inspect, 0),
            &cid,
            identity,
            &expected_cmd,
            &image_env,
        )?;

        // The row budget binds the whole row, including create/inspect/
        // attestation latency after `inner` was frozen: cap the outer capture
        // at the row deadline plus slack rather than attach-start plus the
        // frozen inner timeout. Normally the inner timeout still fires first
        // (create+attestation is far below the slack); when setup was slow the
        // outer expiry produces a timeout receipt with partial output instead
        // of silently overrunning the budget. This matches the Python helper,
        // which treats setup exhaustion as a timeout.
        let attach_started = Instant::now();
        let raw_outer_end = (attach_started + Duration::from_secs_f64(inner) + OUTER_SLACK)
            .min(row_end + OUTER_SLACK);
        let outer_end = bounded(raw_outer_end);
        let io = capture(
            cli_command(&engine, cli_home),
            &args(&["start", "-a", "-i", &cid]),
            Some((&archive, cli_home)),
            outer_end,
            cancel,
        )?;
        let io = match io {
            Capture::Expired { out, err } => {
                return Ok(Outcome::Expired {
                    out,
                    err,
                    raw_outer_end,
                });
            }
            Capture::Exited(output) => output,
        };
        let exit_end = bounded(Instant::now() + Duration::from_secs(15)).min(outer_end);
        let inspect_exit = || -> Result<Option<i32>, String> {
            let state = run_capture(
                cli_command(&engine, cli_home),
                &args(&["inspect", &cid]),
                exit_end,
                cancel,
            )?;
            if !state.status.success() {
                return Err("Missing OCI exit receipt".into());
            }
            let text = std::str::from_utf8(&state.out).map_err(|_| "Missing OCI exit receipt")?;
            let observed =
                crate::json::parse_control(text).map_err(|_| "Missing OCI exit receipt")?;
            inspected_exit(&engine.kind, &cid, index(&observed, 0), io.status.code())
        };
        let code = match inspect_exit()? {
            Some(code) => code,
            None => {
                // A remote attach can close before the engine records the exit.
                let waited = run_capture(
                    cli_command(&engine, cli_home),
                    &args(&["wait", &cid]),
                    exit_end,
                    cancel,
                )?;
                let code = std::str::from_utf8(&waited.out)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .ok_or("Missing OCI wait receipt")?;
                if !waited.status.success() || inspect_exit()? != Some(code) {
                    return Err("OCI wait and inspect receipts disagree".into());
                }
                code
            }
        };
        let mut stderr = io.err;
        let (code, timed_out) = decode_exit(code, &mut stderr)?;
        Ok(Outcome::Done {
            out: io.out,
            err: stderr,
            exit_code: code,
            timed_out,
        })
    };

    let result = run();
    // Clean up by verified identity even when the create/start CLI timed out.
    let clean = AtomicBool::new(false);
    let until = Instant::now() + Duration::from_secs(15);
    let cleanup = (|| -> Result<(), String> {
        if !creation_attempted {
            return Ok(());
        }
        let query = args(&[
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            &format!("label=sky.owner={owner}"),
        ]);
        let ids = cleanup_listing(wsl_create_interrupted, until, |limit| {
            let list = run_capture(cli_command(&engine, cli_home), &query, limit, &clean)?;
            if !list.status.success() {
                return Err("Cannot confirm OCI cleanup".into());
            }
            Ok(list.out)
        })?;
        for cid in std::str::from_utf8(&ids)
            .map_err(|_| "Invalid cleanup response")?
            .lines()
        {
            if !hash(cid)
                || !run_capture(
                    cli_command(&engine, cli_home),
                    &args(&["rm", "-f", cid]),
                    until,
                    &clean,
                )?
                .status
                .success()
            {
                return Err("Cannot remove owned check container".into());
            }
        }
        Ok(())
    })();
    let removed_home = std::fs::remove_dir_all(cli_home);
    cleanup?;
    let _ = removed_home;

    let outcome = match result {
        Err(error) => {
            return match error.as_str() {
                "CANCELLED" => Err(error),
                "ROW_TIMEOUT" if row_is_binding => Ok(timeout_receipt(Vec::new(), Vec::new())),
                "ROW_TIMEOUT" => Err("BUDGET_EXHAUSTED".into()),
                _ => Err(error),
            };
        }
        Ok(outcome) => outcome,
    };

    match outcome {
        Outcome::Expired {
            out,
            err,
            raw_outer_end,
        } => {
            if cancel.load(Ordering::Relaxed) {
                return Err("CANCELLED".into());
            }
            if model_end.is_some_and(|end| end < raw_outer_end) {
                // The model budget, not the row timeout, ended the capture.
                return Err("BUDGET_EXHAUSTED".into());
            }
            Ok(timeout_receipt(out, err))
        }
        Outcome::Done {
            out,
            err,
            exit_code,
            timed_out,
        } => {
            // The pinned shell emits the runtime boundary probe before any
            // check output; missing or contradictory proof fails closed.
            let Some((probe, rest)) = strip_probe(&out) else {
                return Err("OCI runtime boundary attestation failed".into());
            };
            if !probe_boundary_valid(&probe) {
                return Err("OCI runtime boundary attestation failed".into());
            }
            let stdout = String::from_utf8_lossy(rest);
            let stderr = String::from_utf8_lossy(&err);
            Ok(CommandReceipt {
                exit_code: if timed_out { None } else { Some(exit_code) },
                timed_out,
                wall_seconds: start.elapsed().as_secs_f64(),
                stdout: stdout.chars().take(12000).collect(),
                stderr: stderr.chars().take(12000).collect(),
                output_truncated: false,
            })
        }
    }
}

#[cfg(all(test, unix))]
mod live_tests;
#[cfg(test)]
mod tests;
