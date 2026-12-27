// SPDX-License-Identifier: MPL-2.0
//! Windows-side transport for an operator-selected WSL2 Docker daemon.
//! No default distro, shell command string, ambient Docker context or TCP.
use std::path::Path;
use std::process::Command;

pub(super) fn distribution<'a>(kind: &str, endpoint: &'a str) -> Result<&'a str, String> {
    let name = endpoint
        .strip_prefix("wsl://")
        .ok_or("Expected wsl://DISTRO")?;
    if kind != "docker"
        || name.len() > 128
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(
            "Use --engine docker --engine-endpoint wsl://DISTRO with a single distribution name"
                .into(),
        );
    }
    Ok(name)
}

// Do not rely on the current directory, PATH, or an operator-provided executable.
#[cfg(windows)]
pub(super) fn system_binary() -> Result<std::path::PathBuf, String> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buffer = [0u16; 32768];
    // SAFETY: size is the number of writable UTF-16 code units in buffer.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err("Cannot locate Windows system directory".into());
    }
    let binary = PathBuf::from(OsString::from_wide(&buffer[..len])).join("wsl.exe");
    if !binary.is_file() {
        return Err(
            "System wsl.exe is missing. Install WSL2 before configuring this endpoint.".into(),
        );
    }
    Ok(binary)
}

fn launcher(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.env_clear().env("WSL_UTF8", "1");
    if let Some(root) = binary.parent().and_then(Path::parent) {
        cmd.env("SystemRoot", root);
    }
    cmd
}

pub(super) fn docker(binary: &Path, distro: &str) -> Command {
    let mut cmd = launcher(binary);
    // /proc/self cannot contain an operator-controlled config.json or .docker.
    // env -i also excludes shell exports and variables injected by WSL.
    cmd.args([
        "--distribution",
        distro,
        "--cd",
        "/",
        "--exec",
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "HOME=/proc/self",
        "DOCKER_CONFIG=/proc/self",
        "LANG=C.UTF-8",
        "/usr/bin/docker",
        "--host",
        "unix:///var/run/docker.sock",
    ]);
    cmd
}

fn verify_version(output: &[u8], distro: &str) -> Result<(), String> {
    // Older wsl.exe versions can ignore WSL_UTF8 when stdout is a pipe.
    let listing = if output.contains(&0) && output.len().is_multiple_of(2) {
        let units: Vec<_> = output
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        String::from_utf16(&units).map_err(|_| "Invalid WSL distribution list")?
    } else {
        std::str::from_utf8(output)
            .map_err(|_| "Invalid WSL distribution list")?
            .to_owned()
    };
    // Headers and state strings are localized. Require an exact name and version.
    let mut versions = listing.lines().filter_map(|line| {
        let mut columns = line
            .trim_start_matches('\u{feff}')
            .trim_start()
            .trim_start_matches('*')
            .split_whitespace();
        if columns.next()? != distro {
            return None;
        }
        columns.next()?;
        let version = columns.next()?;
        columns.next().is_none().then_some(version)
    });
    if versions.next() != Some("2") || versions.next().is_some() {
        return Err("Expected one matching WSL2 distribution. Check its exact name and version with wsl.exe --list --verbose.".into());
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn verify(
    binary: &Path,
    distro: &str,
    end: std::time::Instant,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    use super::{args, run_capture};
    let output = run_capture(
        launcher(binary),
        &args(&["--list", "--verbose"]),
        end,
        cancel,
    )?;
    if !output.status.success() {
        return Err("Cannot list WSL distributions. Check wsl.exe --list --verbose.".into());
    }
    verify_version(&output.out, distro)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_docker_endpoint_only() {
        assert_eq!(
            distribution("docker", "wsl://Ubuntu-24.04").unwrap(),
            "Ubuntu-24.04"
        );
        assert!(distribution("podman", "wsl://Ubuntu").is_err());
        for name in [
            "",
            "--help",
            "../Ubuntu",
            "Ubuntu/other",
            "a b",
            "a:1",
            "a\n",
            "a;echo",
            "a\\b",
            "$(whoami)",
            "a?b",
            "a#b",
            "a\0",
        ] {
            assert!(distribution("docker", &format!("wsl://{name}")).is_err());
        }
    }

    #[test]
    fn requires_selected_distro_and_version_two() {
        let names = "* Ubuntu-22.04    Stopped    1\r\n  Ubuntu    Running    2\r\n";
        verify_version(names.as_bytes(), "Ubuntu").unwrap();
        let wide: Vec<_> = names.encode_utf16().flat_map(u16::to_le_bytes).collect();
        verify_version(&wide, "Ubuntu").unwrap();
        for name in ["Ubuntu-22.04", "Ubun", "ubuntu", "Debian"] {
            assert!(verify_version(names.as_bytes(), name).is_err());
        }
        assert!(verify_version(names.repeat(2).as_bytes(), "Ubuntu").is_err());
        assert!(verify_version(b"* Ubuntu Other  Running  2\n", "Ubuntu").is_err());
        assert!(verify_version(b"* Ubuntu  Running  1  2\n", "Ubuntu").is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn windows_transport_is_not_a_unix_fallback() {
        assert!(super::super::wsl_launcher("docker", "wsl://Ubuntu").is_err());
        assert!(
            super::super::wsl_launcher("docker", "unix:///var/run/docker.sock")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn docker_argv_has_no_shell_and_no_ambient_context() {
        let mut cmd = docker(Path::new("/system/wsl.exe"), "Ubuntu");
        let opaque = "printf '%s' \"$@\"\nexit 1";
        cmd.args(["create", "--network=none", opaque]);
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            &args[..7],
            &[
                "--distribution",
                "Ubuntu",
                "--cd",
                "/",
                "--exec",
                "/usr/bin/env",
                "-i"
            ]
        );
        assert!(args.contains(&"DOCKER_CONFIG=/proc/self"));
        assert!(args.ends_with(&[
            "/usr/bin/docker",
            "--host",
            "unix:///var/run/docker.sock",
            "create",
            "--network=none",
            opaque
        ]));
        assert!(
            cmd.get_envs()
                .all(|(k, _)| k == "SystemRoot" || k == "WSL_UTF8")
        );
    }
}
