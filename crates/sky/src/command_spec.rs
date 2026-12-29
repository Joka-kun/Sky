// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "macos")]
use std::os::unix::fs::MetadataExt;
#[cfg(any(test, target_os = "macos"))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
use crate::json::{JsonValue, stringify};
use crate::native_fs::Root;
use crate::sealed::PolicyRow;

pub const INVALID_COMMAND: &str = "INVALID_COMMAND";
pub const INVALID_PATH: &str = "INVALID_PATH";
pub const UNSUPPORTED_PLATFORM: &str = "UNSUPPORTED_PLATFORM";

#[cfg(target_os = "macos")]
const FIXED_PATH_STR: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

#[cfg(target_os = "macos")]
const FIXED_PATH_DIRS: &[&str] = &[
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
    "/usr/sbin",
    "/sbin",
];

#[cfg(target_os = "macos")]
const TRUSTED_BIN_PREFIXES: &[&str] = &[
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/Library/Frameworks",
    "/opt/homebrew",
];

// Runtime/toolchain read scope for the Seatbelt profile. Only the paths a
// check interpreter or toolchain actually needs: system frameworks and
// libraries, the dyld cache, and the binary/library/support subtrees of the
// toolchain prefixes. The etc/var subtrees of the Homebrew prefixes are
// deliberately excluded: nothing in the toolchain needs them, they can hold
// operator service configuration and credentials, and every readable byte is
// exfiltratable through check stdout.
#[cfg(any(test, target_os = "macos"))]
const TRUSTED_READ_DIRS: &[&str] = &[
    "/System",
    "/usr/bin",
    "/usr/lib",
    "/usr/libexec",
    "/usr/share",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/Cellar",
    "/usr/local/Frameworks",
    "/usr/local/include",
    "/usr/local/lib",
    "/usr/local/opt",
    "/usr/local/sbin",
    "/usr/local/share",
    "/bin",
    "/sbin",
    "/Library/Apple",
    "/Library/Frameworks",
    "/Library/Developer/CommandLineTools",
    "/opt/homebrew/bin",
    "/opt/homebrew/Cellar",
    "/opt/homebrew/Frameworks",
    "/opt/homebrew/include",
    "/opt/homebrew/lib",
    "/opt/homebrew/opt",
    "/opt/homebrew/sbin",
    "/opt/homebrew/share",
    "/private/var/db/dyld",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPaths {
    pub workspace: PathBuf,
    pub scratch: PathBuf,
    pub extra_read: Vec<PathBuf>,
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct Plan {
    pub(crate) executable: PathBuf,
    pub(crate) arguments: Vec<String>,
    pub(crate) cwd: PathBuf,
    pub(crate) scratch: PathBuf,
    pub(crate) environment: Vec<(String, String)>,
    pub(crate) profile: String,
    pub(crate) timeout: u64,
    pub(crate) workspace_root: Root,
    pub(crate) scratch_root: Root,
    pub(crate) cwd_root: Root,
    pub(crate) runtime_roots: Vec<Root>,
}

impl Plan {
    pub fn verify_roots(&self) -> Result<(), String> {
        self.workspace_root
            .verify_visible_root()
            .map_err(|_| INVALID_PATH.to_string())?;
        self.scratch_root
            .verify_visible_root()
            .map_err(|_| INVALID_PATH.to_string())?;
        self.cwd_root
            .verify_visible_root()
            .map_err(|_| INVALID_PATH.to_string())?;
        for r in &self.runtime_roots {
            r.verify_visible_root()
                .map_err(|_| INVALID_PATH.to_string())?;
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn json_quote(s: &str) -> String {
    stringify(&JsonValue::String(s.to_string()))
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn validate_raw_path_string(p: &Path) -> Result<&str, String> {
    let s = p.to_str().ok_or_else(|| INVALID_PATH.to_string())?;
    if s.is_empty() || s.contains('\0') {
        return Err(INVALID_PATH.to_string());
    }
    if !s.starts_with('/') {
        return Err(INVALID_PATH.to_string());
    }
    if s == "/" || s == "/Users" || s == "/home" {
        return Err(INVALID_PATH.to_string());
    }
    if s.ends_with('/') {
        return Err(INVALID_PATH.to_string());
    }
    for seg in s[1..].split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(INVALID_PATH.to_string());
        }
    }
    Ok(s)
}

#[cfg(any(test, target_os = "macos"))]
fn validate_metadata(row: &PolicyRow) -> Result<(), String> {
    if row.timeout < 1 || row.timeout > 120 {
        return Err(INVALID_COMMAND.to_string());
    }
    if row.argv.is_empty() || row.argv.len() > 64 {
        return Err(INVALID_COMMAND.to_string());
    }
    for arg in &row.argv {
        let char_count = arg.chars().count();
        if !(1..=4000).contains(&char_count) || arg.contains('\0') {
            return Err(INVALID_COMMAND.to_string());
        }
    }
    // argv[0] must be a basename (no path separators)
    let argv0 = &row.argv[0];
    if argv0.contains('/') || argv0.contains('\\') || argv0 == "." || argv0 == ".." {
        return Err(INVALID_COMMAND.to_string());
    }

    // cwd: "." else CENTRAL contract::validate_path_syntax(false)
    if row.cwd != "." {
        crate::contract::validate_path_syntax(&row.cwd, false)
            .map_err(|_| INVALID_COMMAND.to_string())?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[derive(Debug)]
struct RustToolchain {
    root: PathBuf,
    cargo: PathBuf,
    rustc: PathBuf,
    rustdoc: PathBuf,
    root_handle: Root,
}

#[cfg(target_os = "macos")]
fn validate_toolchain_file(path: &Path) -> Result<(), ()> {
    #[cfg(not(target_os = "macos"))]
    {
        Err(())
    }
    #[cfg(target_os = "macos")]
    {
        let s = validate_raw_path_string(path).map_err(|_| ())?;
        if s.is_empty() || s.contains('\0') || !path.is_absolute() {
            return Err(());
        }
        let meta = std::fs::symlink_metadata(path).map_err(|_| ())?;
        if !meta.file_type().is_file() {
            return Err(());
        }
        if meta.nlink() != 1 {
            return Err(());
        }
        // Executable bits check (must be executable by user/group/other)
        #[cfg(unix)]
        {
            if (meta.mode() & 0o111) == 0 {
                return Err(());
            }
        }
        let canon = std::fs::canonicalize(path).map_err(|_| ())?;
        if canon != path {
            return Err(());
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn find_rust_toolchain() -> Option<RustToolchain> {
    let expected_chain = format!("stable-{}-apple-darwin", std::env::consts::ARCH);

    let home_var = std::env::var("HOME").ok()?;
    let p_home = PathBuf::from(&home_var);
    if !p_home.is_absolute() {
        return None;
    }
    let _ = validate_raw_path_string(&p_home).ok()?;
    let canon_home = std::fs::canonicalize(&p_home).ok()?;
    if canon_home != p_home {
        return None;
    }

    let tc_root = p_home
        .join(".rustup")
        .join("toolchains")
        .join(&expected_chain);
    // Raw absolute valid path
    let _tc_str = validate_raw_path_string(&tc_root).ok()?;

    // Canonicalize AND require equal raw path
    let canon_root = std::fs::canonicalize(&tc_root).ok()?;
    if canon_root != tc_root {
        return None;
    }

    // Root::open exact toolchain root verifies no symlink ancestors via O_NOFOLLOW_ANY
    let root_handle = Root::open(&tc_root).ok()?;

    let cargo = tc_root.join("bin").join("cargo");
    let rustc = tc_root.join("bin").join("rustc");
    let rustdoc = tc_root.join("bin").join("rustdoc");

    validate_toolchain_file(&cargo).ok()?;
    validate_toolchain_file(&rustc).ok()?;
    validate_toolchain_file(&rustdoc).ok()?;

    Some(RustToolchain {
        root: tc_root,
        cargo,
        rustc,
        rustdoc,
        root_handle,
    })
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn is_component_aware_under(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

#[cfg(target_os = "macos")]
fn resolve_executable(
    argv0: &str,
    toolchain: Option<&RustToolchain>,
) -> Result<(PathBuf, bool), String> {
    #[cfg(not(target_os = "macos"))]
    {
        Err(UNSUPPORTED_PLATFORM.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        if (argv0 == "cargo" || argv0 == "rustc" || argv0 == "rustdoc")
            && let Some(tc) = toolchain
        {
            let p = match argv0 {
                "cargo" => &tc.cargo,
                "rustc" => &tc.rustc,
                "rustdoc" => &tc.rustdoc,
                _ => unreachable!(),
            };
            if validate_toolchain_file(p).is_ok() {
                return Ok((p.clone(), true));
            }
        }

        if argv0 == "python3"
            && let Some(path) = std::env::var_os("SKY_NATIVE_PYTHON")
        {
            let chosen = crate::command::checked_python(Path::new(&path))?;
            return Ok((
                chosen
                    .canonicalize()
                    .map_err(|e| format!("{}: {e}", chosen.display()))?,
                false,
            ));
        }

        for dir in FIXED_PATH_DIRS {
            let candidate = Path::new(dir).join(argv0);
            if std::fs::symlink_metadata(&candidate).is_ok()
                && let Ok(canonical) = std::fs::canonicalize(&candidate)
                && let Ok(canon_meta) = std::fs::symlink_metadata(&canonical)
            {
                let single_or_root_shim = canon_meta.nlink() == 1
                    || (canon_meta.uid() == 0
                        && (is_component_aware_under(&canonical, Path::new("/usr/bin"))
                            || is_component_aware_under(&canonical, Path::new("/bin"))
                            || is_component_aware_under(&canonical, Path::new("/sbin"))));
                if canon_meta.file_type().is_file() && single_or_root_shim {
                    #[cfg(unix)]
                    let is_exec = (canon_meta.mode() & 0o111) != 0;
                    #[cfg(not(unix))]
                    let is_exec = true;

                    if is_exec {
                        let in_trusted = TRUSTED_BIN_PREFIXES.iter().any(|prefix| {
                            let prefix_path = Path::new(prefix);
                            is_component_aware_under(&canonical, prefix_path)
                        });

                        if in_trusted {
                            let is_rust =
                                argv0 == "cargo" || argv0 == "rustc" || argv0 == "rustdoc";
                            return Ok((canonical, is_rust));
                        }
                    }
                }
            }
        }

        if let Some(tc) = toolchain {
            let p = match argv0 {
                "cargo" => &tc.cargo,
                "rustc" => &tc.rustc,
                "rustdoc" => &tc.rustdoc,
                _ => return Err(INVALID_COMMAND.to_string()),
            };
            if validate_toolchain_file(p).is_ok() {
                return Ok((p.clone(), true));
            }
        }

        Err(INVALID_COMMAND.to_string())
    }
}

#[cfg(target_os = "macos")]
fn sandbox_python(path: Option<&Path>) -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Some(path) = path {
        // The standalone launcher has no bundled runtime. Never expand the
        // Seatbelt read policy to accommodate its configured interpreter.
        let chosen = crate::command::checked_python(path)?;
        if crate::command::is_virtualenv_python(chosen) {
            return Err(
                "The native sandbox cannot access the configured virtual environment".into(),
            );
        }
        let python = chosen
            .canonicalize()
            .map_err(|e| format!("{}: {e}", chosen.display()))?;
        if !TRUSTED_BIN_PREFIXES
            .iter()
            .any(|prefix| python.starts_with(prefix))
        {
            return Err(INVALID_COMMAND.into());
        }
        let meta = std::fs::metadata(&python).map_err(|_| INVALID_COMMAND)?;
        if !meta.is_file() || meta.mode() & 0o111 == 0 {
            return Err(INVALID_COMMAND.into());
        }
        Ok((python, None))
    } else {
        // The installer verifies this exact bundled interpreter. Grant reads
        // to its runtime only, outside the account/config directories.
        let bin = std::env::current_exe().map_err(|_| INVALID_COMMAND.to_string())?;
        let prefix = bin.parent().and_then(Path::parent).ok_or(INVALID_COMMAND)?;
        let runtime = prefix.join("python");
        let python = runtime.join("bin/python3");
        let meta = std::fs::symlink_metadata(&python).map_err(|_| INVALID_COMMAND.to_string())?;
        if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o111 == 0 {
            return Err(INVALID_COMMAND.into());
        }
        Ok((python, Some(runtime)))
    }
}

/// Check the same fixed executable locations as the native worker, without
/// running any command. The worker resolves them again at execution time.
#[cfg(target_os = "macos")]
pub fn missing_check_executable<'a>(
    rows: &'a [PolicyRow],
    python: Option<&Path>,
) -> Result<Option<&'a PolicyRow>, String> {
    let toolchain = find_rust_toolchain();
    let mut seen = std::collections::BTreeSet::new();
    for row in rows {
        if crate::builtin_check::supported(&row.argv) {
            continue;
        }
        validate_metadata(row)?;
        let name = row.argv[0].as_str();
        if !seen.insert(name) {
            continue;
        }
        let resolved = if name == "python3" {
            // The standalone launcher has no bundled interpreter. An invalid
            // configured path must not silently select a different Python.
            let Some(path) = python else {
                return Ok(Some(row));
            };
            sandbox_python(Some(path))
                .map(|_| ())
                .map_err(|_| INVALID_COMMAND.to_string())
        } else {
            resolve_executable(name, toolchain.as_ref()).map(|_| ())
        };
        match resolved {
            Ok(()) => {}
            Err(error) if error == INVALID_COMMAND => return Ok(Some(row)),
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
#[test]
fn native_preflight_matches_launch_without_executing_checks() {
    let row = |args: &[&str]| PolicyRow {
        id: "acceptance".into(),
        cwd: ".".into(),
        timeout: 1,
        argv: args.iter().map(|s| s.to_string()).collect(),
    };
    let rows = [
        row(&["sky-file-check", "markdown", "output.md"]),
        row(&["python3", "-B", "test.py"]),
        row(&["test", "-f", "output.md"]),
        row(&["sky-absent-fixture-cmd"]),
    ];
    let python = Some(Path::new("/usr/bin/true"));
    assert!(
        missing_check_executable(&rows[..3], python)
            .unwrap()
            .is_none()
    );
    assert!(std::ptr::eq(
        missing_check_executable(&rows, python).unwrap().unwrap(),
        &rows[3]
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn native_preflight_rejects_unavailable_python_without_falling_back() {
    let rows = [PolicyRow {
        id: "check".into(),
        cwd: ".".into(),
        timeout: 1,
        argv: vec!["python3".into(), "-B".into(), "test.py".into()],
    }];
    for path in [None, Some(Path::new("/usr/bin/sky-absent-python"))] {
        assert!(missing_check_executable(&rows, path).unwrap().is_some());
    }
}

pub fn prepare(row: &PolicyRow, paths: &CommandPaths) -> Result<Plan, String> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = row;
        let _ = paths;
        return Err(UNSUPPORTED_PLATFORM.to_string());
    }

    #[cfg(target_os = "macos")]
    {
        validate_metadata(row)?;
        let ws_str = validate_raw_path_string(&paths.workspace)?;
        let sc_str = validate_raw_path_string(&paths.scratch)?;

        let workspace_root = Root::open(&paths.workspace).map_err(|_| INVALID_PATH.to_string())?;
        let scratch_root = Root::open(&paths.scratch).map_err(|_| INVALID_PATH.to_string())?;

        if workspace_root.dev == scratch_root.dev && workspace_root.inode == scratch_root.inode {
            return Err(INVALID_PATH.to_string());
        }

        let mut cur = paths.scratch.as_path();
        while let Some(parent) = cur.parent() {
            if let Ok(meta) = std::fs::symlink_metadata(parent)
                && meta.dev() == workspace_root.dev
                && meta.ino() == workspace_root.inode
            {
                return Err(INVALID_PATH.to_string());
            }
            cur = parent;
        }

        let mut cur = paths.workspace.as_path();
        while let Some(parent) = cur.parent() {
            if let Ok(meta) = std::fs::symlink_metadata(parent)
                && meta.dev() == scratch_root.dev
                && meta.ino() == scratch_root.inode
            {
                return Err(INVALID_PATH.to_string());
            }
            cur = parent;
        }

        let cwd_path = if row.cwd == "." {
            paths.workspace.clone()
        } else {
            paths.workspace.join(&row.cwd)
        };
        let cwd_root = Root::open(&cwd_path).map_err(|_| INVALID_PATH.to_string())?;

        if row.cwd == "." {
            if cwd_root.dev != workspace_root.dev || cwd_root.inode != workspace_root.inode {
                return Err(INVALID_PATH.to_string());
            }
        } else {
            let mut found = false;
            let mut cur = cwd_path.as_path();
            while let Some(parent) = cur.parent() {
                if let Ok(meta) = std::fs::symlink_metadata(parent)
                    && meta.dev() == workspace_root.dev
                    && meta.ino() == workspace_root.inode
                {
                    found = true;
                    break;
                }
                cur = parent;
            }
            if !found {
                return Err(INVALID_PATH.to_string());
            }
        }

        if paths.extra_read.len() > 64 {
            return Err(INVALID_PATH.to_string());
        }

        let rust_toolchain = find_rust_toolchain();
        let mut extra_read_dirs = Vec::new();
        let mut extra_read_files = Vec::new();
        let mut runtime_roots = Vec::new();
        let mut toolchain_dir_granted = false;

        for extra in &paths.extra_read {
            let extra_str = validate_raw_path_string(extra)?;
            let sym_meta =
                std::fs::symlink_metadata(extra).map_err(|_| INVALID_PATH.to_string())?;
            if sym_meta.file_type().is_symlink() {
                return Err(INVALID_PATH.to_string());
            }

            if sym_meta.is_dir() {
                let is_trusted = TRUSTED_READ_DIRS
                    .iter()
                    .any(|p| is_component_aware_under(extra, Path::new(p)));
                let is_tc = rust_toolchain
                    .as_ref()
                    .map(|tc| is_component_aware_under(extra, &tc.root))
                    .unwrap_or(false);

                if !is_trusted && !is_tc {
                    return Err(INVALID_PATH.to_string());
                }
                if is_tc {
                    toolchain_dir_granted = true;
                }
                let dir_root = Root::open(extra).map_err(|_| INVALID_PATH.to_string())?;
                runtime_roots.push(dir_root);
                extra_read_dirs.push(extra_str.to_string());
            } else if sym_meta.is_file() {
                let parent = extra.parent().ok_or_else(|| INVALID_PATH.to_string())?;
                let leaf = extra
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| INVALID_PATH.to_string())?;
                let parent_root = Root::open(parent).map_err(|_| INVALID_PATH.to_string())?;
                let snap = parent_root
                    .read(leaf, 4 * 1024 * 1024)
                    .map_err(|_| INVALID_PATH.to_string())?;
                if snap.is_none() {
                    return Err(INVALID_PATH.to_string());
                }
                runtime_roots.push(parent_root);
                extra_read_files.push(extra_str.to_string());
            } else {
                return Err(INVALID_PATH.to_string());
            }
        }

        let (executable, is_rust) =
            if row.argv[0] == "python3" && crate::command::uses_macos_sandbox() {
                let path = std::env::var_os("SKY_STANDALONE_PYTHON");
                let (python, bundled) = sandbox_python(path.as_deref().map(Path::new))?;
                if let Some(runtime) = bundled {
                    let held = Root::open(&runtime)?;
                    extra_read_dirs.push(validate_raw_path_string(&runtime)?.to_string());
                    runtime_roots.push(held);
                }
                (python, false)
            } else {
                resolve_executable(&row.argv[0], rust_toolchain.as_ref())?
            };
        if row.argv[0] == "python3"
            && !crate::command::uses_macos_sandbox()
            && let Some(py_root) = executable.parent().and_then(|p| p.parent())
        {
            let in_trusted = TRUSTED_READ_DIRS
                .iter()
                .any(|p| is_component_aware_under(py_root, Path::new(p)));
            if !in_trusted && let Ok(py_str) = validate_raw_path_string(py_root) {
                extra_read_dirs.push(py_str.to_string());
            }
        }

        let mut path_val = FIXED_PATH_STR.to_string();
        if row.argv[0] == "python3"
            && let Some(py_bin) = executable.parent()
            && let Some(py_bin_str) = py_bin.to_str()
            && !FIXED_PATH_DIRS.contains(&py_bin_str)
        {
            path_val = format!("{}:{}", py_bin_str, FIXED_PATH_STR);
        }
        let mut env: Vec<(String, String)> = Vec::new();
        env.push(("PATH".to_string(), path_val));
        env.push(("HOME".to_string(), sc_str.to_string()));
        env.push(("TMPDIR".to_string(), sc_str.to_string()));
        env.push(("LANG".to_string(), "en_US.UTF-8".to_string()));
        env.push(("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()));
        env.push(("PYTHONPATH".to_string(), ws_str.to_string()));
        env.push(("XDG_CACHE_HOME".to_string(), format!("{}/cache", sc_str)));

        if is_rust {
            env.push(("CARGO_HOME".to_string(), format!("{}/cargo", sc_str)));
            env.push(("CARGO_TARGET_DIR".to_string(), format!("{}/target", sc_str)));
            env.push(("CARGO_NET_OFFLINE".to_string(), "true".to_string()));
            env.push(("CARGO_INCREMENTAL".to_string(), "0".to_string()));
            if let Some(tc) = &rust_toolchain {
                if let Some(s) = tc.rustc.to_str() {
                    env.push(("RUSTC".to_string(), s.to_string()));
                }
                if let Some(s) = tc.rustdoc.to_str() {
                    env.push(("RUSTDOC".to_string(), s.to_string()));
                }
            }
        }

        let mut profile = String::new();
        profile.push_str("(version 1)\n");
        profile.push_str("(deny default)\n");
        profile.push_str("(allow process-exec*)\n");
        profile.push_str("(allow process-fork)\n");
        profile.push_str("(allow sysctl-read)\n");
        profile.push_str("(allow process-info* (target same-sandbox))\n");
        profile.push_str("(allow file-read-metadata)\n");
        profile.push_str("(allow file-read* (literal \"/\"))\n");

        for dir in TRUSTED_READ_DIRS {
            profile.push_str(&format!(
                "(allow file-read* (subpath {}))\n",
                json_quote(dir)
            ));
        }
        for dev in &["/dev/null", "/dev/random", "/dev/urandom"] {
            profile.push_str(&format!(
                "(allow file-read* (literal {}))\n",
                json_quote(dev)
            ));
        }
        profile.push_str(&format!(
            "(allow file-read* (subpath {}))\n",
            json_quote(ws_str)
        ));
        profile.push_str(&format!(
            "(allow file-read* (subpath {}))\n",
            json_quote(sc_str)
        ));

        if is_rust
            && let Some(tc) = &rust_toolchain
            && let Some(s) = tc.root.to_str()
        {
            profile.push_str(&format!("(allow file-read* (subpath {}))\n", json_quote(s)));
        }

        // Pinned runtime_roots for toolchain
        if let Some(tc) = rust_toolchain
            && (is_rust || toolchain_dir_granted)
        {
            runtime_roots.push(tc.root_handle);
        }

        for d in &extra_read_dirs {
            profile.push_str(&format!("(allow file-read* (subpath {}))\n", json_quote(d)));
        }
        for f in &extra_read_files {
            profile.push_str(&format!("(allow file-read* (literal {}))\n", json_quote(f)));
        }
        profile.push_str(&format!(
            "(allow file-write* (subpath {}))\n",
            json_quote(sc_str)
        ));
        profile.push_str("(allow file-write* (literal \"/dev/null\"))\n");

        workspace_root
            .verify_visible_root()
            .map_err(|_| INVALID_PATH.to_string())?;
        scratch_root
            .verify_visible_root()
            .map_err(|_| INVALID_PATH.to_string())?;
        cwd_root
            .verify_visible_root()
            .map_err(|_| INVALID_PATH.to_string())?;
        for r in &runtime_roots {
            r.verify_visible_root()
                .map_err(|_| INVALID_PATH.to_string())?;
        }

        let arguments = row.argv[1..].to_vec();

        Ok(Plan {
            executable,
            arguments,
            cwd: cwd_path,
            scratch: paths.scratch.clone(),
            environment: env,
            profile,
            timeout: row.timeout,
            workspace_root,
            scratch_root,
            cwd_root,
            runtime_roots,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn preflight_skips_builtins_and_distinguishes_missing_tools_from_exit_127() {
        let row = |id: &str, args: &[&str]| PolicyRow {
            id: id.into(),
            cwd: ".".into(),
            timeout: 10,
            argv: args.iter().map(|arg| arg.to_string()).collect(),
        };
        let rows = [
            row("builtin", &["sky-file-check", "markdown", "report.md"]),
            row("shell", &["sh", "-c", "exit 127"]),
            row("missing", &["sky-nonexistent-qa-tool", "--version"]),
        ];
        assert_eq!(missing_check_executable(&rows[..2], None).unwrap(), None);
        assert_eq!(
            missing_check_executable(&rows, None).unwrap(),
            Some(&rows[2])
        );
        let invalid = [row("bad", &["./command"])];
        assert_eq!(
            missing_check_executable(&invalid, None).unwrap_err(),
            INVALID_COMMAND
        );
    }

    #[test]
    fn test_raw_dot_rejection() {
        // Raw dot rejection: Path::components() normalizes dot away,
        // but raw UTF-8 slash split must reject it.
        assert!(validate_raw_path_string(Path::new("/workspace/./sub")).is_err());
        assert!(validate_raw_path_string(Path::new("/workspace/sub/.")).is_err());
        assert!(validate_raw_path_string(Path::new("/.")).is_err());
        assert!(validate_raw_path_string(Path::new("/..")).is_err());
        assert!(validate_raw_path_string(Path::new("/workspace/../sub")).is_err());
        assert!(validate_raw_path_string(Path::new("/workspace//sub")).is_err());
        assert!(validate_raw_path_string(Path::new("/workspace/sub/")).is_err());
        assert!(validate_raw_path_string(Path::new("/")).is_err());
        assert!(validate_raw_path_string(Path::new("/Users")).is_err());
        assert!(validate_raw_path_string(Path::new("/home")).is_err());
        assert!(validate_raw_path_string(Path::new("relative/path")).is_err());

        // Valid paths beneath /Users and scratch must pass
        assert!(validate_raw_path_string(Path::new("/Users/operator/workspace")).is_ok());
        assert!(validate_raw_path_string(Path::new("/tmp/scratch")).is_ok());
    }

    #[test]
    fn test_unicode_4000_and_4001() {
        // Multi-byte Unicode: exactly 4000 Unicode chars (chars().count() == 4000)
        let crab_4000: String = "🦀".chars().cycle().take(4000).collect();
        assert_eq!(crab_4000.chars().count(), 4000);

        let row_valid = PolicyRow {
            id: "test".to_string(),
            argv: vec!["echo".to_string(), crab_4000],
            cwd: ".".to_string(),
            timeout: 10,
        };
        assert!(validate_metadata(&row_valid).is_ok());

        // 4001 chars must be rejected
        let crab_4001: String = "🦀".chars().cycle().take(4001).collect();
        assert_eq!(crab_4001.chars().count(), 4001);

        let row_invalid = PolicyRow {
            id: "test".to_string(),
            argv: vec!["echo".to_string(), crab_4001],
            cwd: ".".to_string(),
            timeout: 10,
        };
        assert_eq!(
            validate_metadata(&row_invalid),
            Err(INVALID_COMMAND.to_string())
        );

        // ASCII 4000 vs 4001
        let ascii_4000 = "a".repeat(4000);
        let row_ascii_valid = PolicyRow {
            id: "test".to_string(),
            argv: vec!["echo".to_string(), ascii_4000],
            cwd: ".".to_string(),
            timeout: 10,
        };
        assert!(validate_metadata(&row_ascii_valid).is_ok());

        let ascii_4001 = "a".repeat(4001);
        let row_ascii_invalid = PolicyRow {
            id: "test".to_string(),
            argv: vec!["echo".to_string(), ascii_4001],
            cwd: ".".to_string(),
            timeout: 10,
        };
        assert_eq!(
            validate_metadata(&row_ascii_invalid),
            Err(INVALID_COMMAND.to_string())
        );
    }

    #[test]
    fn test_prefix_boundary() {
        let root = Path::new("/opt/homebrew");
        assert!(is_component_aware_under(Path::new("/opt/homebrew"), root));
        assert!(is_component_aware_under(
            Path::new("/opt/homebrew/bin"),
            root
        ));
        assert!(is_component_aware_under(
            Path::new("/opt/homebrew/Cellar/python/bin"),
            root
        ));

        // Prefix boundary attack: byte prefix matches but not component boundary
        assert!(!is_component_aware_under(
            Path::new("/opt/homebrew_fake"),
            root
        ));
        assert!(!is_component_aware_under(
            Path::new("/opt/homebrew_malicious/bin"),
            root
        ));
        assert!(!is_component_aware_under(Path::new("/opt/home"), root));
        assert!(!is_component_aware_under(Path::new("/opt"), root));
        assert!(!is_component_aware_under(Path::new("/"), root));

        let usr_root = Path::new("/usr");
        assert!(is_component_aware_under(Path::new("/usr/bin"), usr_root));
        assert!(is_component_aware_under(Path::new("/usr"), usr_root));
        assert!(!is_component_aware_under(Path::new("/usr_fake"), usr_root));
    }

    #[test]
    fn test_metadata_validation_details() {
        let make_row = |argv0: &str| PolicyRow {
            id: "test".to_string(),
            argv: vec![argv0.to_string()],
            cwd: ".".to_string(),
            timeout: 10,
        };
        assert!(validate_metadata(&make_row("sh")).is_ok());
        assert_eq!(
            validate_metadata(&make_row("/bin/sh")),
            Err(INVALID_COMMAND.to_string())
        );
        assert_eq!(
            validate_metadata(&make_row("bin\\sh")),
            Err(INVALID_COMMAND.to_string())
        );
        assert_eq!(
            validate_metadata(&make_row(".")),
            Err(INVALID_COMMAND.to_string())
        );
        assert_eq!(
            validate_metadata(&make_row("..")),
            Err(INVALID_COMMAND.to_string())
        );

        let make_timeout_row = |to: u64| PolicyRow {
            id: "test".to_string(),
            argv: vec!["sh".to_string()],
            cwd: ".".to_string(),
            timeout: to,
        };
        assert_eq!(
            validate_metadata(&make_timeout_row(0)),
            Err(INVALID_COMMAND.to_string())
        );
        assert!(validate_metadata(&make_timeout_row(1)).is_ok());
        assert!(validate_metadata(&make_timeout_row(120)).is_ok());
        assert_eq!(
            validate_metadata(&make_timeout_row(121)),
            Err(INVALID_COMMAND.to_string())
        );

        let make_cwd_row = |cwd: &str| PolicyRow {
            id: "test".to_string(),
            argv: vec!["sh".to_string()],
            cwd: cwd.to_string(),
            timeout: 10,
        };
        assert!(validate_metadata(&make_cwd_row(".")).is_ok());
        assert!(validate_metadata(&make_cwd_row("src")).is_ok());
        assert_eq!(
            validate_metadata(&make_cwd_row("")),
            Err(INVALID_COMMAND.to_string())
        );
        assert_eq!(
            validate_metadata(&make_cwd_row("/src")),
            Err(INVALID_COMMAND.to_string())
        );
        assert_eq!(
            validate_metadata(&make_cwd_row("src/..")),
            Err(INVALID_COMMAND.to_string())
        );
        assert_eq!(
            validate_metadata(&make_cwd_row("src/.")),
            Err(INVALID_COMMAND.to_string())
        );
    }

    #[test]
    fn test_device_profile_bounds() {
        assert!(!TRUSTED_READ_DIRS.contains(&"/dev"));
        assert!(
            !TRUSTED_READ_DIRS
                .iter()
                .any(|d| *d == "/dev" || d.starts_with("/dev/"))
        );

        #[cfg(target_os = "macos")]
        {
            let row = PolicyRow {
                id: "echo".to_string(),
                argv: vec!["echo".to_string(), "hi".to_string()],
                cwd: ".".to_string(),
                timeout: 5,
            };
            let dev_paths = CommandPaths {
                workspace: PathBuf::from("/Users/test/workspace"),
                scratch: PathBuf::from("/tmp/scratch_test"),
                extra_read: vec![PathBuf::from("/dev")],
            };
            let dev_res = prepare(&row, &dev_paths);
            assert!(dev_res.is_err());
        }
    }
}
