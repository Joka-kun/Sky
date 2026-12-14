// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub use crate::command_spec::CommandPaths;
use crate::sealed::PolicyRow;

#[derive(Debug, Clone, PartialEq)]
pub struct CommandReceipt {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub wall_seconds: f64,
    pub stdout: String,
    pub stderr: String,
    // A real capture limit invalidates the check. stdout/stderr are bounded
    // display excerpts even when the complete output was captured.
    pub output_truncated: bool,
}

pub const SANDBOX_UNAVAILABLE: &str = "SANDBOX_UNAVAILABLE";
pub const OUTPUT_LIMIT: &str = "OUTPUT_LIMIT";
pub const COMMAND_FAILED: &str = "COMMAND_FAILED";
pub const UNSUPPORTED_PLATFORM: &str = "UNSUPPORTED_PLATFORM";

pub fn host_check_supported(argv: &[String]) -> Result<(), String> {
    if crate::builtin_check::supported(argv) {
        return Ok(());
    }
    if cfg!(windows) {
        return Err("External Windows checks require --engine docker or podman; host supports sky-file-check only".into());
    }
    if argv.first().map(String::as_str) != Some("python3") {
        return Err(
            "Host checks currently support python3 -I [-B] -c ...; use --engine native on macOS \
             for arbitrary tools."
                .into(),
        );
    }
    let mut index = 1;
    let mut saw_c = false;
    while index < argv.len() {
        match argv[index].as_str() {
            "-B" | "-I" => index += 1,
            "-c" if !saw_c => {
                saw_c = true;
                index += 1;
                break;
            }
            _ => break,
        }
    }
    if !saw_c || index + 1 != argv.len() {
        return Err(
            "Host checks currently support python3 -I [-B] -c <literal> with no extra arguments."
                .into(),
        );
    }
    Ok(())
}

pub fn uses_macos_sandbox() -> bool {
    cfg!(target_os = "macos")
        && std::env::var_os("SKY_NATIVE_SANDBOX").as_deref() == Some(std::ffi::OsStr::new("1"))
}

#[cfg(target_os = "macos")]
pub fn probe_macos_sandbox(root: &std::path::Path) -> Result<(), String> {
    probe_macos_sandbox_until(
        root,
        &std::sync::atomic::AtomicBool::new(false),
        crate::model_client::Deadline::Unlimited,
    )
}

#[cfg(target_os = "macos")]
pub fn probe_macos_sandbox_until(
    root: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
    deadline: crate::model_client::Deadline,
) -> Result<(), String> {
    let paths = crate::command_spec::CommandPaths {
        workspace: root.join("workspace"),
        scratch: root.join("scratch"),
        extra_read: Vec::new(),
    };
    let row = crate::sealed::PolicyRow {
        id: "doctor".into(),
        argv: vec![
            "bash".into(),
            "--noprofile".into(),
            "--norc".into(),
            "-c".into(),
            r#"IFS= read -r -n 3 value < input && [[ $value == sky ]] || exit 1
printf disposable > input || exit 2
if printf forbidden > "$SKY_SEALED_WORKSPACE/input"; then exit 3; fi
if exec 3<>/dev/udp/127.0.0.1/9; then exit 4; fi
exit 0"#
                .into(),
        ],
        cwd: ".".into(),
        timeout: 15,
    };
    let result = unix::execute_until_macos_native(&row, &paths, cancel, deadline)?;
    if result.exit_code != Some(0) || result.timed_out || result.output_truncated {
        return Err(format!("{SANDBOX_UNAVAILABLE}: {}", result.stderr));
    }
    Ok(())
}

pub fn is_virtualenv_python(path: &std::path::Path) -> bool {
    path.parent()
        .and_then(std::path::Path::parent)
        .is_some_and(|p| p.join("pyvenv.cfg").is_file())
}

/// Validate an explicit interpreter without changing its spelling: resolving
/// a venv's executable symlink can select the global Python environment.
pub fn checked_python(path: &std::path::Path) -> Result<&std::path::Path, String> {
    let executable = std::fs::metadata(path).is_ok_and(|meta| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            meta.is_file()
        }
    });
    if executable {
        Ok(path)
    } else {
        Err(format!(
            "Configured Python is missing or not executable: {}",
            path.display()
        ))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn execute_until(
    _row: &PolicyRow,
    _paths: &CommandPaths,
    _cancel: &std::sync::atomic::AtomicBool,
    _deadline: crate::model_client::Deadline,
) -> Result<CommandReceipt, String> {
    Err(UNSUPPORTED_PLATFORM.to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn execute(_row: &PolicyRow, _paths: &CommandPaths) -> Result<CommandReceipt, String> {
    Err(UNSUPPORTED_PLATFORM.to_string())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use unix::{execute, execute_until};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn test_truncate_unicode_lossy_helper() {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use unix::truncate_unicode_lossy;
            let normal = "hello world".as_bytes();
            let (res, trunc) = truncate_unicode_lossy(normal, 5);
            assert_eq!(res, "hello");
            assert!(trunc);

            let invalid_utf8 = b"hello\xFF\xFEworld";
            let (res_inv, trunc_inv) = truncate_unicode_lossy(invalid_utf8, 100);
            assert!(res_inv.contains('\u{FFFD}'));
            assert!(!trunc_inv);

            let unicode_sample = "Привет, мир! 🚀".as_bytes();
            let (res_u, trunc_u) = truncate_unicode_lossy(unicode_sample, 7);
            assert_eq!(res_u, "Привет,");
            assert!(trunc_u);
        }
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod truncate_unicode_lossy_tests {
    use super::unix::truncate_unicode_lossy;

    // Byte-for-byte copy of the pre-optimization implementation. Keeping the
    // oracle in the test makes the bounded scan prove exact output equality
    // instead of merely approximating it.
    fn legacy_truncate_unicode_lossy(bytes: &[u8], max_chars: usize) -> (String, bool) {
        let s = String::from_utf8_lossy(bytes);
        let char_count = s.chars().count();
        if char_count <= max_chars {
            (s.into_owned(), false)
        } else {
            let truncated_s: String = s.chars().take(max_chars).collect();
            (truncated_s, true)
        }
    }

    fn assert_matches_legacy(bytes: &[u8], cap: usize) {
        assert_eq!(
            truncate_unicode_lossy(bytes, cap),
            legacy_truncate_unicode_lossy(bytes, cap),
            "cap {cap}, bytes {bytes:02x?}",
        );
    }

    fn assert_cap_matrix(bytes: &[u8], highest_cap: usize) {
        for cap in 0..=highest_cap {
            assert_matches_legacy(bytes, cap);
        }
    }

    #[test]
    fn ascii_shorter_exact_and_over_cap_match_legacy() {
        for input in [
            &b""[..],
            &b"a"[..],
            &b"hello world"[..],
            &b"ascii exact"[..],
        ] {
            assert_cap_matrix(input, input.len() + 2);
        }

        let long_ascii = vec![b'x'; 100_000];
        for cap in [0, 1, 11, 12, 999, 12_000] {
            assert_matches_legacy(&long_ascii, cap);
        }
    }

    #[test]
    fn multibyte_boundary_positions_match_legacy() {
        let mixed = "aé€😀bъ漢🦀e\u{301}".repeat(24);
        assert_cap_matrix(mixed.as_bytes(), mixed.chars().count() + 2);

        for input in [
            "é".repeat(80),
            "€".repeat(80),
            "😀".repeat(80),
            "Привет, мир! 🚀".repeat(8),
        ] {
            assert_cap_matrix(input.as_bytes(), input.chars().count() + 2);
        }

        let long_four_byte = "😀".repeat(20_000);
        for cap in [0, 1, 2, 999, 12_000] {
            assert_matches_legacy(long_four_byte.as_bytes(), cap);
        }
    }

    #[test]
    fn invalid_utf8_and_truncated_sequences_match_legacy() {
        let atoms: &[&[u8]] = &[
            &[0xff],
            &[0x80],
            &[0xc2],
            &[0xc2, b'a'],
            &[0xe0, 0x80, b'a'],
            &[0xe1, 0x80],
            &[0xe1, 0x80, b'a'],
            &[0xed, 0xa0, 0x80],
            &[0xf0, 0x9f, 0x9a],
            &[0xf0, 0x9f, 0x9a, b'a'],
            &[0xf4, 0x90, 0x80, 0x80],
            b"hello\xfffeworld",
        ];
        for atom in atoms {
            let mut repeated = Vec::new();
            for _ in 0..24 {
                repeated.extend_from_slice(atom);
            }
            assert_cap_matrix(atom, 16);
            assert_cap_matrix(&repeated, 32);
        }
    }

    #[test]
    fn deterministic_byte_matrix_matches_legacy() {
        let mut seed = 0x0123_4567_89ab_cdef_u64;
        let mut next_byte = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let selector = (seed % 100) as u8;
            let value = match selector {
                0..=39 => b'a' + (seed % 26) as u8,
                40..=59 => 0x80 + (seed % 0x40) as u8,
                60..=74 => 0xc0 + (seed % 0x40) as u8,
                75..=89 => 0xe0 + (seed % 0x10) as u8,
                90..=97 => 0xf0 + (seed % 0x08) as u8,
                _ => seed as u8,
            };
            seed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(1);
            value
        };

        for len in [0usize, 1, 2, 3, 4, 5, 8, 16, 32, 64, 128, 256] {
            for _case in 0..64 {
                let bytes: Vec<u8> = (0..len).map(|_| next_byte()).collect();
                for cap in [0, 1, 2, 3, 4, 5, 7, 8, 15, 16, 31] {
                    assert_matches_legacy(&bytes, cap);
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[path = "command_windows.rs"]
mod windows_impl;
#[cfg(target_os = "windows")]
pub use windows_impl::{execute, execute_until};
