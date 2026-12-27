// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Execution-engine selection.
//!
//! Checks always seal the operator's raw argv. The engine only decides where
//! that argv runs. Missing or unsupported engines never fall back to host.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// macOS Seatbelt (`sandbox-exec`) with a disposable writable workspace.
    NativeMacos,
    /// Ordinary host process. On Linux this is the current non-native backend.
    Host,
    /// Rootless or operator-configured local Podman service.
    Podman,
    /// Local Docker Engine or Docker Desktop.
    Docker,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Self::NativeMacos => "native_macos",
            Self::Host => "host",
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }
}

/// A Windows Antigravity installation explicitly configured for built-in
/// checks cannot execute external host commands. Never infer host otherwise.
pub fn for_provider(
    base: &Path,
    requested: Option<&str>,
    provider: &str,
) -> Result<Engine, String> {
    let installed = installed(base);
    if cfg!(windows)
        && provider == "antigravity"
        && matches!(requested, None | Some("auto" | "host"))
    {
        if installed.as_deref() == Some("host") {
            return Ok(Engine::Host);
        }
        if requested == Some("host") {
            return Err("Configure built-in checks in a fresh installation first".into());
        }
    }
    resolve(requested, installed.as_deref())
}

/// Resolves `--engine` (or `auto`) against the installed engine marker.
pub fn resolve(requested: Option<&str>, installed: Option<&str>) -> Result<Engine, String> {
    let requested = requested.unwrap_or("auto");
    let engine = match requested {
        "auto" => match installed
            .ok_or("Missing or invalid engine marker; refusing to select a fallback")?
        {
            "native_macos" => Engine::NativeMacos,
            "host" => return Err(
                "Host checks are unsandboxed; explicitly select --engine host for trusted checks"
                    .into(),
            ),
            "podman" => Engine::Podman,
            "docker" => Engine::Docker,
            other => return Err(format!("unknown installed engine '{other}'")),
        },
        "native" | "native_macos" => Engine::NativeMacos,
        "host" => Engine::Host,
        "podman" => Engine::Podman,
        "docker" => Engine::Docker,
        other => return Err(format!("unknown engine '{other}'")),
    };
    match engine {
        Engine::NativeMacos if !cfg!(target_os = "macos") => {
            Err("native macOS sandbox is only available on macOS".into())
        }
        Engine::Podman | Engine::Docker if installed != Some(engine.name()) => Err(format!(
            "Configure a pinned {} image and local endpoint with setup first",
            engine.name()
        )),
        _ => Ok(engine),
    }
}

#[derive(Debug)]
pub struct Availability {
    pub native_macos: bool,
    pub python3: Option<PathBuf>,
    pub podman: Option<PathBuf>,
    pub docker: Option<PathBuf>,
}

pub fn detect() -> Availability {
    Availability {
        native_macos: cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file(),
        python3: find_executable("python3"),
        podman: find_executable("podman"),
        docker: find_executable("docker"),
    }
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use rustix::fs::{Access, AtFlags, CWD, accessat};
        accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Finds an executable by name in `PATH`, without spawning anything.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        return is_executable(&path).then_some(path);
    }
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let mut candidate = dir.join(name);
        if cfg!(windows) && candidate.extension().is_none() {
            candidate.set_extension("exe");
        }
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Reads `<base>/runtime/engine.json` without trusting optional fields.
pub fn installed(base: &Path) -> Option<String> {
    let text = std::fs::read_to_string(base.join("runtime/engine.json")).ok()?;
    let value = sky::json::parse(&text).ok()?;
    value
        .get("engine")
        .and_then(sky::json::JsonValue::as_str)
        .map(str::to_string)
}

pub const PROJECT_PROFILES_DIR: &str = "runtime/projects";

/// Relative path under `<base>` for a canonical project's bound OCI profile.
pub fn project_profile_relpath(canonical_project: &Path) -> Result<String, String> {
    let text = canonical_project
        .to_str()
        .ok_or("Non-Unicode project path")?;
    Ok(format!(
        "{PROJECT_PROFILES_DIR}/{}.json",
        sky::sha256::hex(text.as_bytes())
    ))
}

/// Absolute path under `<base>` for a canonical project's bound OCI profile.
pub fn project_profile_path(base: &Path, canonical_project: &Path) -> Result<PathBuf, String> {
    Ok(base.join(project_profile_relpath(canonical_project)?))
}

/// Resolves the OCI profile for `canonical_project`: uses the operator-bound
/// per-project profile if present, otherwise falls back to `<base>/runtime/engine.json`.
pub fn resolve_oci_profile(base: &Path, canonical_project: &Path) -> Result<PathBuf, String> {
    let expected = canonical_project
        .to_str()
        .ok_or("Non-Unicode project path")?;
    let bound = project_profile_path(base, canonical_project)?;
    match bound.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok(base.join("runtime/engine.json"))
        }
        Err(err) => Err(format!("Cannot inspect project OCI profile: {err}")),
        Ok(meta) if !meta.is_file() => Err("Invalid project OCI profile file type".into()),
        Ok(_) => {
            let text = sky::contract::read_control_file(&bound)?;
            let doc = sky::json::parse_control(&text)
                .map_err(|_| "Invalid project OCI profile".to_string())?;
            let recorded = doc
                .get("project")
                .and_then(sky::json::JsonValue::as_str)
                .ok_or("Project OCI profile is missing its canonical project path")?;
            if recorded != expected {
                return Err("Project OCI profile does not match canonical project path".into());
            }
            Ok(bound)
        }
    }
}

/// Reads `image_id` from an OCI profile JSON file, if present.
pub fn profile_image_id(profile: &Path) -> Option<String> {
    profile_details(profile)?.0
}

/// Read both diagnostic fields from the same bounded OCI profile snapshot.
pub fn profile_details(profile: &Path) -> Option<(Option<String>, Option<String>)> {
    let text = sky::contract::read_control_file(profile).ok()?;
    let value = sky::json::parse_control(&text).ok()?;
    let field = |key| value.get(key).and_then(sky::json::JsonValue::as_str);
    let distro = field("endpoint").and_then(|v| v.strip_prefix("wsl://"));
    Some((
        field("image_id").map(str::to_owned),
        distro.map(str::to_owned),
    ))
}

/// Lists operator-bound `(project, image_id)` entries sorted by project path.
pub fn project_bindings(base: &Path) -> Result<Vec<(String, String)>, String> {
    let dir = base.join(PROJECT_PROFILES_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.to_string()),
    };
    let mut rows = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let text = sky::contract::read_control_file(&path)?;
        let doc = sky::json::parse_control(&text)
            .map_err(|_| "Invalid project OCI profile".to_string())?;
        let project = doc
            .get("project")
            .and_then(sky::json::JsonValue::as_str)
            .ok_or("Project OCI profile is missing its canonical project path")?;
        let image_id = doc
            .get("image_id")
            .and_then(sky::json::JsonValue::as_str)
            .ok_or("Project OCI profile is missing image_id")?;
        rows.push((project.to_string(), image_id.to_string()));
    }
    rows.sort();
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn tool_requires_execute_permission() {
        use std::os::unix::fs::PermissionsExt;
        let temp = super::super::util::TempDir::new().unwrap();
        let executable = temp.path().join("tool");
        std::fs::write(&executable, b"fixture").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(find_executable(executable.to_str().unwrap()), None);
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            find_executable(executable.to_str().unwrap()),
            Some(executable)
        );
    }

    #[test]
    fn auto_prefers_installed_native_engine() {
        let native = resolve(None, Some("native_macos"));
        if cfg!(target_os = "macos") {
            assert_eq!(native.unwrap(), Engine::NativeMacos);
        } else {
            assert!(native.unwrap_err().contains("macOS"));
        }
        assert!(resolve(None, None).is_err());
        assert!(resolve(None, Some("host")).is_err());
        assert_eq!(resolve(Some("host"), None).unwrap(), Engine::Host);
    }

    #[test]
    fn container_engines_fail_explicitly() {
        assert!(resolve(Some("podman"), None).is_err());
        assert!(resolve(Some("docker"), None).is_err());
        assert_eq!(resolve(None, Some("docker")).unwrap(), Engine::Docker);
    }

    #[test]
    fn explicit_native_is_platform_gated() {
        let result = resolve(Some("native"), None);
        if cfg!(target_os = "macos") {
            assert_eq!(result.unwrap(), Engine::NativeMacos);
        } else {
            assert!(result.unwrap_err().contains("macOS"));
        }
    }

    #[test]
    fn per_project_oci_profile_resolution_and_isolation() {
        let temp = super::super::util::TempDir::new().unwrap();
        let base = temp.path().join("sky-base");
        let proj_a = temp.path().join("proj-a");
        let proj_b = temp.path().join("proj-b");
        let proj_c = temp.path().join("proj-c");
        std::fs::create_dir_all(base.join(PROJECT_PROFILES_DIR)).unwrap();
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        std::fs::create_dir_all(&proj_c).unwrap();
        let proj_a = proj_a.canonicalize().unwrap();
        let proj_b = proj_b.canonicalize().unwrap();
        let proj_c = proj_c.canonicalize().unwrap();

        let default_img = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
        let img_a = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let img_b = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        std::fs::write(
            base.join("runtime/engine.json"),
            format!(r#"{{"engine":"docker","image_id":"{default_img}"}}"#),
        )
        .unwrap();
        let path_a = project_profile_path(&base, &proj_a).unwrap();
        let path_b = project_profile_path(&base, &proj_b).unwrap();
        std::fs::write(
            &path_a,
            format!(
                r#"{{"engine":"docker","image_id":"{img_a}","project":{}}}"#,
                sky::json::stringify(&sky::json::JsonValue::String(proj_a.display().to_string()))
            ),
        )
        .unwrap();
        std::fs::write(
            &path_b,
            format!(
                r#"{{"engine":"docker","image_id":"{img_b}","project":{}}}"#,
                sky::json::stringify(&sky::json::JsonValue::String(proj_b.display().to_string()))
            ),
        )
        .unwrap();

        // Bound projects resolve to their own profiles without overwriting each other.
        let resolved_a = resolve_oci_profile(&base, &proj_a).unwrap();
        let resolved_b = resolve_oci_profile(&base, &proj_b).unwrap();
        assert_eq!(resolved_a, path_a);
        assert_eq!(resolved_b, path_b);
        assert_eq!(profile_image_id(&resolved_a).as_deref(), Some(img_a));
        assert_eq!(profile_image_id(&resolved_b).as_deref(), Some(img_b));

        // Unregistered project falls back to default runtime/engine.json.
        let resolved_c = resolve_oci_profile(&base, &proj_c).unwrap();
        assert_eq!(resolved_c, base.join("runtime/engine.json"));
        assert_eq!(profile_image_id(&resolved_c).as_deref(), Some(default_img));

        // Bindings list returns both registered projects sorted.
        let bindings = project_bindings(&base).unwrap();
        assert_eq!(bindings.len(), 2);
        assert_eq!(
            bindings,
            vec![
                (proj_a.to_str().unwrap().to_string(), img_a.to_string()),
                (proj_b.to_str().unwrap().to_string(), img_b.to_string()),
            ]
        );

        // Tampered or mismatched project field fails closed.
        std::fs::write(
            &path_a,
            format!(
                r#"{{"engine":"docker","image_id":"{img_a}","project":{}}}"#,
                sky::json::stringify(&sky::json::JsonValue::String(proj_b.display().to_string()))
            ),
        )
        .unwrap();
        assert!(resolve_oci_profile(&base, &proj_a).is_err());
        let invalid = project_profile_path(&base, &proj_c).unwrap();
        std::fs::create_dir(&invalid).unwrap();
        assert!(resolve_oci_profile(&base, &proj_c).is_err());
    }
}
