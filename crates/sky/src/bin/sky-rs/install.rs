//! Install the currently running Rust binary in a new private prefix. Uninstall
//! requires its ownership marker; never recursively remove an arbitrary --base.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::util::{obj, s};
use super::{Opts, VERSION, info_skill, util};
use sky::json::JsonValue;

pub(super) fn executable() -> &'static str {
    if cfg!(windows) {
        "bin/sky-rs.exe"
    } else {
        "bin/sky-rs"
    }
}

#[cfg(windows)]
fn system32() -> Result<PathBuf, String> {
    Ok(PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?).join("System32"))
}

#[cfg(windows)]
fn require_windows_acl_volume(path: &Path) -> Result<(), String> {
    use std::path::{Component, Prefix};
    use std::process::Command;

    let mut components = path.components();
    let drive = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => {
                return Err("Windows Sky requires a local drive path for its installation".into());
            }
        },
        _ => return Err("Windows Sky requires a local drive path for its installation".into()),
    };
    if !matches!(components.next(), Some(Component::RootDir)) {
        return Err("Windows Sky requires a local drive path for its installation".into());
    }
    // GetVolumePathNameW/GetVolumeInformationW would be exact, but this binary
    // forbids unsafe code and has no Windows API crate. This std-only icacls
    // probe is a best-effort persistent-ACL preflight; the restrictive ACL
    // write below remains enforcing and fails on a filesystem without ACLs.
    let root = format!("{}:\\", drive as char);
    let probe = Command::new(system32()?.join("icacls.exe"))
        .arg(&root)
        .output()
        .map_err(|_| "Cannot inspect the installation volume".to_string())?;
    if !probe.status.success() {
        return Err(format!(
            "Windows Sky requires a local drive with persistent ACLs, such as NTFS: {root}"
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn restrict_windows_directory(dir: &Path) -> Result<(), String> {
    use std::process::Command;

    let system = system32()?;
    let user = Command::new(system.join("whoami.exe"))
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .map_err(|_| "Cannot identify installation owner")?;
    if !user.status.success() {
        return Err("Invalid installation owner".into());
    }
    let sid = super::util::windows_owner_sid(&user.stdout)?;
    let grant = format!("*{sid}:(OI)(CI)F");
    let status = Command::new(system.join("icacls.exe"))
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", &grant, "/Q"])
        .output()
        .map_err(|_| "Cannot restrict installation directory")?;
    if !status.status.success() {
        return Err("Cannot restrict installation directory".into());
    }
    Ok(())
}

fn create_install_stage(prefix: &Path) -> Result<PathBuf, String> {
    let name = prefix
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid prefix")?;
    for _ in 0..8 {
        let mut random = [0u8; 16];
        sky::secutil::fill_random(&mut random).map_err(|_| "Cannot allocate install stage")?;
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let stage = prefix.with_file_name(format!("{name}.install-{suffix}"));
        let dir = fs::DirBuilder::new();
        #[cfg(unix)]
        let dir = {
            use std::os::unix::fs::DirBuilderExt;
            let mut b = dir;
            b.mode(0o700);
            b
        };
        match dir.create(&stage) {
            Ok(()) => {
                if let Err(error) = util::set_mode(&stage, 0o700) {
                    let _ = fs::remove_dir(&stage);
                    return Err(error);
                }
                return Ok(stage);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot create install stage: {e}")),
        }
    }
    Err("Cannot allocate install stage".into())
}

#[cfg(test)]
pub fn install(prefix: &Path, expected: Option<&str>) -> Result<JsonValue, String> {
    let opts = Opts::default();
    install_with_options(prefix, expected, &opts)
}

pub fn install_with_options(
    prefix: &Path,
    expected: Option<&str>,
    opts: &Opts,
) -> Result<JsonValue, String> {
    if !prefix.is_absolute() || prefix.file_name().is_none() || prefix.symlink_metadata().is_ok() {
        return Err("Install requires a new absolute --prefix".into());
    }
    let raw_parent = prefix.parent().ok_or("Invalid prefix")?;
    util::reject_symlink_components(raw_parent)?;
    let parent = raw_parent.canonicalize().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if parent != raw_parent {
        return Err("Installation parent must be canonical and not be a symlink".into());
    }
    let prefix = parent.join(prefix.file_name().ok_or("Invalid prefix")?);
    let prefix_text = prefix
        .to_str()
        .ok_or("Install prefix must be valid UTF-8")?;
    #[cfg(windows)]
    require_windows_acl_volume(&parent)?;

    let bytes =
        fs::read(std::env::current_exe().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let digest = sky::sha256::hex(&bytes);
    if expected.is_some_and(|hash| hash != digest) {
        return Err("Executable SHA-256 does not match the supplied digest".into());
    }

    // Populate a private sibling first and publish the complete installation
    // with one rename. Any failure before that rename removes only this run's
    // randomly named stage, leaving the final prefix absent so install can be
    // retried exactly as in beta/install.py.
    let choice = super::telemetry::Choice::select(opts)?;
    let mut enabled = false;
    let stage = create_install_stage(&prefix)?;
    let published: Result<(), String> = (|| {
        #[cfg(windows)]
        restrict_windows_directory(&stage)?;
        util::ensure_dir(&stage.join("bin"), 0o700)?;
        util::write_new(&stage.join(executable()), &bytes, 0o700)?;
        let mut marker = obj(vec![
            ("owner", s("sky-rs")),
            ("version", s(VERSION)),
            ("prefix", s(prefix_text)),
            ("binary_sha256", s(digest)),
        ]);
        info_skill::bundle(&stage, &mut marker)?;
        util::save_json(&stage.join("INSTALL.json"), &marker)?;
        enabled = choice.initialize(&stage);
        fs::rename(&stage, &prefix).map_err(|e| format!("cannot publish installation: {e}"))
    })();
    if let Err(error) = published {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }

    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("installed", s(prefix_text)),
        ("telemetry", choice.receipt(enabled)),
        (
            "info_skill",
            s(prefix.join(info_skill::FILE).display().to_string()),
        ),
        (
            "command",
            s(prefix.join(executable()).display().to_string()),
        ),
    ]))
}

pub fn verify(prefix: &Path) -> Result<JsonValue, String> {
    // Canonicalizing first would erase the very redirect this check must reject.
    util::reject_symlink_components(prefix)?;
    let root = prefix.canonicalize().map_err(|e| e.to_string())?;
    let marker = util::read_json(&root.join("INSTALL.json"), 8192)?;
    if util::get_str(&marker, "owner") != Some("sky-rs")
        || util::get_str(&marker, "prefix") != root.to_str()
    {
        return Err("Not an owned standalone installation".into());
    }
    info_skill::verify(&root, &marker)?;
    let bin = root.join(executable());
    if !bin.symlink_metadata().is_ok_and(|m| m.is_file())
        || !root
            .join("bin")
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
    {
        return Err("Invalid installed executable".into());
    }
    let hash = sky::sha256::hex(&fs::read(bin).map_err(|e| e.to_string())?);
    if Some(hash.as_str()) != util::get_str(&marker, "binary_sha256") {
        return Err("Installed executable changed".into());
    }
    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("binary_sha256", s(hash)),
    ]))
}

pub fn installed_executable(base: &Path) -> Result<PathBuf, String> {
    verify(base)?;
    Ok(base
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join(executable()))
}

fn logical_install_name(relative: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else {
            return Err("Invalid installation path".into());
        };
        parts.push(part.to_str().ok_or("Non-Unicode installation entry")?);
    }
    if parts.is_empty() {
        return Err("Invalid installation path".into());
    }
    Ok(parts.join("/"))
}

pub fn uninstall(prefix: &Path, opts: &Opts) -> Result<JsonValue, String> {
    if !opts.flag("yes") {
        return Err("Use uninstall --yes after archiving your results".into());
    }
    util::reject_symlink_components(prefix)?;
    let root = prefix.canonicalize().map_err(|e| e.to_string())?;
    let home =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if root.parent().is_none()
        || home
            .as_ref()
            .is_some_and(|p| p == &root || p.starts_with(&root))
    {
        return Err("Refusing to remove a home directory or its ancestor".into());
    }
    verify(&root)?;
    if cfg!(windows)
        && std::env::current_exe()
            .map_err(|e| e.to_string())?
            .starts_with(&root)
    {
        return Err("Run uninstall from the original binary outside this prefix".into());
    }
    let marker = util::read_json(&root.join("INSTALL.json"), 8192)?;
    let managed = |name: &str, directory: bool| {
        info_skill::ALL.iter().any(|skill| {
            marker.get(skill.key).is_some()
                && if directory {
                    name == "skills" || skill.file.strip_suffix("/SKILL.md") == Some(name)
                } else {
                    name == skill.file
                }
        })
    };
    let allowed: BTreeSet<&str> = [
        executable(),
        "INSTALL.json",
        "config.json",
        "runtime/engine.json",
        "runtime/python.path",
        "auth/session.lock",
        "auth/chatgpt.json",
        "auth/profiles.json",
        "runtime/targets.json",
        "auth/host-id",
        "telemetry.json",
        "telemetry.lock",
        "telemetry-queue.lock",
        "telemetry-delivery.json",
    ]
    .into_iter()
    .collect();
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut todo = vec![root.clone()];
    while let Some(dir) = todo.pop() {
        dirs.push(dir.clone());
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let relative = path
                .strip_prefix(&root)
                .map_err(|_| "Invalid installation path")?;
            let name = logical_install_name(relative)?;
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if name.starts_with("runs/") && !opts.flag("purge") {
                return Err("Archive run evidence or explicitly pass --purge".into());
            }
            let policy = name
                .strip_prefix("policies/")
                .and_then(|s| s.strip_suffix(".json"))
                .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
            let project_profile = name
                .strip_prefix("runtime/projects/")
                .and_then(|s| s.strip_suffix(".json"))
                .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
            let codex_record = name
                .strip_prefix("codex-registrations/")
                .and_then(|s| s.strip_suffix(".json"))
                .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
            if kind.is_dir()
                && (matches!(
                    name.as_str(),
                    "runs"
                        | "policies"
                        | "auth"
                        | "bin"
                        | "runtime"
                        | "runtime/projects"
                        | "integrations"
                        | super::registration::RECORD_DIR
                ) || managed(&name, true)
                    || name.starts_with("runs/"))
            {
                todo.push(path);
            } else if (kind.is_file()
                && (allowed.contains(name.as_str())
                    || managed(&name, false)
                    || (super::telemetry::queue_file(&name)
                        && entry.metadata().is_ok_and(|meta| meta.len() == 0))
                    || policy
                    || project_profile
                    || codex_record))
                || (name.starts_with("runs/") && !kind.is_dir())
            {
                files.push(path);
            } else {
                return Err(format!("Unrecognized entry prevents uninstall: {name}"));
            }
        }
    }
    super::registration::detach(&root)?;
    if root.join("auth/chatgpt.json").exists() && !super::oauth::logout(&root)? {
        eprintln!("Remote session revocation not confirmed. Disconnect Sky in ChatGPT settings.");
    }
    for file in files {
        fs::remove_file(file).map_err(|e| e.to_string())?;
    }
    // remove_dir refuses new/unrecognized content introduced after preflight.
    for dir in dirs.into_iter().rev() {
        fs::remove_dir(dir).map_err(|e| e.to_string())?;
    }
    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("removed", s(root.display().to_string())),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_root(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky-rs-install-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn install_verify_and_uninstall_round_trip() {
        let root = test_root("round-trip");
        let prefix = root.join("install");
        let receipt = install(&prefix, None).unwrap();
        assert_eq!(
            receipt.get("installed").and_then(JsonValue::as_str),
            prefix.to_str()
        );
        verify(&prefix).unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert!(install(&prefix, None).is_err());

        let mut opts = crate::Opts::default();
        opts.flags.insert("yes".into());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let linked_prefix = root.join("linked-prefix");
            symlink(&prefix, &linked_prefix).unwrap();
            assert!(verify(&linked_prefix).is_err());
            assert!(uninstall(&linked_prefix, &opts).is_err());
            fs::remove_file(&linked_prefix).unwrap();

            let backslash_entry = prefix.join("runs\\backup");
            fs::write(&backslash_entry, b"not a run").unwrap();
            let error = uninstall(&prefix, &opts).unwrap_err();
            assert!(
                error.contains("Unrecognized entry"),
                "unexpected error: {error}"
            );
            fs::remove_file(&backslash_entry).unwrap();
        }
        uninstall(&prefix, &opts).unwrap();
        assert!(!prefix.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn install_rejects_non_utf8_prefix_before_staging() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let root = test_root("non-utf8");
        let mut bytes = root.as_os_str().as_bytes().to_vec();
        bytes.extend_from_slice(b"/sky-\xff");
        let prefix = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        let error = install(&prefix, None).unwrap_err();
        assert!(error.contains("UTF-8"), "unexpected error: {error}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn install_rejects_symlinked_parent() {
        use std::os::unix::fs::symlink;

        let root = test_root("parent-link");
        let real = root.join("real");
        fs::create_dir(&real).unwrap();
        let linked = root.join("linked");
        symlink(&real, &linked).unwrap();
        assert!(install(&linked.join("install"), None).is_err());
        assert!(!real.join("install").exists());
        assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn logical_names_use_components_not_separator_rewriting() {
        assert_eq!(
            logical_install_name(Path::new("runs/backup")).unwrap(),
            "runs/backup"
        );
        #[cfg(unix)]
        assert_eq!(
            logical_install_name(Path::new("runs\\backup")).unwrap(),
            "runs\\backup"
        );
    }
}
