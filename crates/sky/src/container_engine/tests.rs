// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn interrupted_wsl_create_needs_positive_cleanup_evidence() {
    let until = Instant::now() + Duration::from_secs(15);
    let mut replies = [Vec::new(), b"owned\n".to_vec()].into_iter();
    let ids = cleanup_listing(true, until, |deadline| {
        assert!(deadline < until);
        Ok(replies.next().unwrap())
    })
    .unwrap();
    assert_eq!(ids, b"owned\n");
    assert!(
        cleanup_listing(true, Instant::now() + Duration::from_secs(5), |_| Ok(
            vec![]
        ))
        .is_err()
    );
    assert!(
        cleanup_listing(false, until, |_| Ok(vec![]))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn podman_stopped_requires_a_completed_matching_exit_receipt() {
    let receipt = r#"{"Id":"owned","State":{"Status":"stopped","Running":false,"OOMKilled":false,"Error":"","ExitCode":42,"FinishedAt":"2026-12-09T06:54:25.750157773+03:00"}}"#;
    let check = |engine, id, attached, document: &str| {
        let value = crate::json::parse_control(document).unwrap();
        inspected_exit(engine, id, Some(&value), attached)
    };
    assert_eq!(
        check("podman", "owned", Some(42), receipt).unwrap(),
        Some(42)
    );
    assert!(check("docker", "owned", Some(42), receipt).is_err());
    assert!(check("podman", "other", Some(42), receipt).is_err());
    assert!(check("podman", "owned", Some(0), receipt).is_err());
    assert!(check("podman", "owned", None, receipt).is_err());
    let running = receipt
        .replace("stopped", "running")
        .replace(r#""Running":false"#, r#""Running":true"#);
    assert_eq!(check("podman", "owned", Some(42), &running).unwrap(), None);
    for invalid in [
        receipt.replace(
            "2026-12-09T06:54:25.750157773+03:00",
            "0001-01-01T00:00:00Z",
        ),
        receipt.replace(r#""Running":false"#, r#""Running":true"#),
        receipt.replace(r#""OOMKilled":false"#, r#""OOMKilled":true"#),
        receipt.replace(r#""Error":"""#, r#""Error":"failure""#),
    ] {
        assert!(check("podman", "owned", Some(42), &invalid).is_err());
    }
}

#[cfg(unix)]
#[test]
fn prepared_cargo_cache_checks_a_locked_git_dependency_offline() {
    // Relocate the production check script's two mount points into a
    // disposable directory. No daemon or remote dependency is required.
    let worker = format!(
        "IFS=; set -f\n{}",
        CHECK
            .replace("/work", "${R}/work")
            .replace("/opt/sky", "${R}/opt/sky")
    );
    let out = Command::new("/bin/sh")
            .args(["-eu", "-c", r#"
R=$(mktemp -d "${TMPDIR:-/tmp}/sky-cargo.XXXXXXXX")
trap 'rm -rf "$R"' EXIT
export R GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export CARGO_HOME="$R/opt/sky/cargo" CARGO_TARGET_DIR="$R/target"
mkdir -p "$R/dep/src" "$R/project/src"
printf '[package]\nname="dep"\nversion="0.1.0"\nedition="2021"\n' > "$R/dep/Cargo.toml"
printf 'pub fn value() -> u8 { 1 }\n' > "$R/dep/src/lib.rs"
git -C "$R/dep" init -q
git -C "$R/dep" add .
git -C "$R/dep" -c user.name=Sky -c user.email=sky@example.invalid commit -qm fixture
printf '[package]\nname="sample"\nversion="0.1.0"\nedition="2021"\n[dependencies]\ndep={git="file://%s/dep"}\n' "$R" > "$R/project/Cargo.toml"
printf 'pub fn value() -> u8 { dep::value() }\n' > "$R/project/src/lib.rs"
cd "$R/project"
"$CARGO" generate-lockfile
"$CARGO" fetch --locked
mv "$R/dep" "$R/removed-dependency"
export CARGO_HOME="$R/work/cargo" CARGO_NET_OFFLINE=true
tar -cf - Cargo.toml Cargo.lock src | /bin/sh -eu -c "$SKY_CHECK_SCRIPT" sky-check "$CARGO" check --offline --locked
"#])
            .env("CARGO", env!("CARGO"))
            .env_remove("CARGO_NET_OFFLINE")
            .env("SKY_CHECK_SCRIPT", worker)
            .output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn prepared_node_checksums_gate_the_dependency_tree() {
    let worker = CHECK
        .replace("/work/", "${R}/work/")
        .replace("/opt/sky", "${R}/opt/sky");
    let result = Command::new("/bin/sh")
        .args([
            "-eu",
            "-c",
            r#"
R=$(mktemp -d "${TMPDIR:-/tmp}/sky-node.XXXXXXXX")
export R
trap 'rm -rf "$R"' EXIT
deps="$R/opt/sky/node-deps"
mkdir -p "$deps/project/node_modules/fixture" "$R/project"
printf 'module.exports = 42\n' > "$deps/project/node_modules/fixture/index.js"
cd "$R/project"
printf '{}\n' > package.json
check() { tar -cf - package.json | /bin/sh -eu -c "$SKY_CHECK" sky-check "$@"; }
if check true 2>"$R/err"; then exit 1; fi
grep -q 'Cannot read prepared Node dependency checksums' "$R/err"
sha256sum package.json > "$deps/project.sha256"
check /bin/sh -ec 'test -r node_modules/fixture/index.js'
rm -rf "$R/work"
printf '{"changed":true}\n' > package.json
check /bin/sh -ec 'test ! -e node_modules'
"#,
        ])
        .env("SKY_CHECK", worker)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[cfg(unix)]
#[test]
fn prepared_python_and_console_scripts_are_available_only_to_checks() {
    let worker = CHECK
        .replace("/work/", "${R}/work/")
        .replace("/opt/sky", "${R}/opt/sky");
    let probe = CHECK_EXECUTABLES.replace("/opt/sky", "${R}/opt/sky");
    let result = Command::new("/bin/sh").args(["-eu", "-c", r#"
R=$(mktemp -d "${TMPDIR:-/tmp}/sky-python.XXXXXXXX")
export R
trap 'rm -rf "$R"' EXIT
venv="$R/opt/sky/python-venv"
python3 -m venv --without-pip "$venv"
"$venv/bin/python3" -c 'import pathlib, sysconfig; (pathlib.Path(sysconfig.get_path("purelib")) / "sky_fixture.py").write_text("value = 42\n")'
# A console script can have the same name as a trusted setup command.
printf '#!/bin/sh\nexit 91\n' > "$venv/bin/tar"
cp "$venv/bin/tar" "$venv/bin/sky-console"
chmod 755 "$venv/bin/tar" "$venv/bin/sky-console"
/bin/sh -eu -c "$SKY_PROBE" sky-probe sky-console
tar -cf - -T /dev/null | /bin/sh -eu -c "$SKY_CHECK" sky-check python3 -c 'import sky_fixture; assert sky_fixture.value == 42'
"#]).env("SKY_CHECK", worker).env("SKY_PROBE", probe).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, b"available\n");
}

#[cfg(unix)]
#[test]
fn executable_probe_uses_real_path_entries_and_reports_first_missing_tool() {
    let run = |names: &[&str]| {
        Command::new("/bin/sh")
            .args(["-c", CHECK_EXECUTABLES, "sky-check"])
            .args(names)
            .env_clear()
            .env("PATH", "/bin:/usr/bin")
            .output()
            .unwrap()
    };
    let available = run(&["sh", "ls"]);
    assert_eq!(available.status.code(), Some(0));
    assert_eq!(available.stdout, b"available\n");
    // "cd" is a shell builtin, so use ":" which has no executable of its
    // own on platforms that do ship an external cd.
    let missing = run(&["sh", ":", "also-missing"]);
    assert_eq!(missing.status.code(), Some(42));
    assert_eq!(missing.stdout, b"missing 1\n");
}

#[test]
fn cancelled_and_expired_rows_skip_profile_io() {
    let row = PolicyRow {
        id: "noop".into(),
        argv: args(&["true"]),
        cwd: ".".into(),
        timeout: 1,
    };
    let paths = CommandPaths {
        workspace: PathBuf::new(),
        scratch: PathBuf::new(),
        extra_read: vec![],
    };
    let missing = Path::new("missing-profile.json");
    assert_eq!(
        execute_profile(
            &row,
            &paths,
            &AtomicBool::new(true),
            Deadline::Unlimited,
            missing
        )
        .unwrap_err(),
        "CANCELLED"
    );
    assert_eq!(
        execute_profile(
            &row,
            &paths,
            &AtomicBool::new(false),
            Deadline::At(Instant::now()),
            missing
        )
        .unwrap_err(),
        "BUDGET_EXHAUSTED"
    );
}

#[test]
fn internal_and_project_checks_do_not_require_an_image_probe() {
    let rows: Vec<_> = [
        ["sky-file-check", "markdown", "README.md"].as_slice(),
        &["./gradlew"],
    ]
    .iter()
    .map(|args| PolicyRow {
        id: "check".into(),
        argv: args.iter().map(|s| s.to_string()).collect(),
        cwd: ".".into(),
        timeout: 1,
    })
    .collect();
    let paths = CommandPaths {
        workspace: PathBuf::new(),
        scratch: PathBuf::new(),
        extra_read: vec![],
    };
    let result = missing_check_executable(
        &rows,
        &paths,
        &AtomicBool::new(false),
        Deadline::Unlimited,
        Path::new("nonexistent-engine.json"),
    );
    assert_eq!(result, Ok(None));
}

#[test]
fn natural_exits_remain_distinct_from_the_container_timer() {
    assert_eq!(decode_exit(0, &mut vec![]).unwrap(), (0, false));
    for rc in [124, 137, 143] {
        assert_eq!(decode_exit(rc, &mut vec![]).unwrap(), (rc, true));
        let mut err = format!("err\nSKY-NATURAL-EXIT={rc}\n").into_bytes();
        assert_eq!(decode_exit(125, &mut err).unwrap(), (rc, false));
        assert_eq!(err, b"err");
    }
}

#[test]
fn expanded_capabilities_require_all_defaults_and_original_flag() {
    let mut drops = args(&[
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
    ]);
    assert!(expanded_podman_drops(&drops, &args(&["--cap-drop=ALL"])));
    assert!(!expanded_podman_drops(&drops, &[]));
    drops.pop();
    assert!(!expanded_podman_drops(&drops, &args(&["--cap-drop=ALL"])));
}

#[test]
fn test_probe_strip_and_validation() {
    let body = b"SKY-PROBE-v1-BEGIN\nUid:\t65534\t65534\t65534\t65534\nGid:\t65534\t65534\t65534\t65534\nGroups:\t65534 \nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nNoNewPrivs:\t1\nSeccomp:\t2\nSKY-PROBE-v1-END\nuser-output";
    let (rows, rest) = strip_probe(body).expect("probe parses");
    assert_eq!(rest, b"user-output");
    assert!(probe_boundary_valid(&rows));

    // Wrong capabilities must fail closed.
    let bad = b"SKY-PROBE-v1-BEGIN\nUid:\t65534\t65534\t65534\t65534\nGid:\t65534\t65534\t65534\t65534\nGroups:\t65534 \nCapEff:\t0000000000000001\nCapBnd:\t0000000000000000\nNoNewPrivs:\t1\nSeccomp:\t2\nSKY-PROBE-v1-END\nx";
    let (rows, _) = strip_probe(bad).unwrap();
    assert!(!probe_boundary_valid(&rows));

    // Unconfined seccomp must fail closed.
    let bad = b"SKY-PROBE-v1-BEGIN\nUid:\t65534\t65534\t65534\t65534\nGid:\t65534\t65534\t65534\t65534\nGroups:\t65534 \nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nNoNewPrivs:\t1\nSeccomp:\t0\nSKY-PROBE-v1-END\nx";
    let (rows, _) = strip_probe(bad).unwrap();
    assert!(!probe_boundary_valid(&rows));

    // Root execution must fail closed.
    let bad = b"SKY-PROBE-v1-BEGIN\nUid:\t0\t0\t0\t0\nGid:\t65534\t65534\t65534\t65534\nGroups:\t65534 \nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nNoNewPrivs:\t1\nSeccomp:\t2\nSKY-PROBE-v1-END\nx";
    let (rows, _) = strip_probe(bad).unwrap();
    assert!(!probe_boundary_valid(&rows));

    // Missing probe is not acceptable output.
    assert!(strip_probe(b"no probe here").is_none());
}

#[test]
fn test_exact_env_matches() {
    use crate::json::JsonValue as J;
    let actual = J::Array(vec![
        J::String(
            "PATH=/usr/local/go/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin".into(),
        ),
        J::String("HOME=/work/home".into()),
        J::String("TMPDIR=/work/tmp".into()),
        J::String("LANG=C.UTF-8".into()),
        J::String("CARGO_NET_OFFLINE=true".into()),
        J::String("CARGO_HOME=/work/cargo".into()),
        J::String("GOMODCACHE=/opt/sky/go-mod".into()),
        J::String("GOCACHE=/work/home/go-cache".into()),
        J::String("GOPROXY=off".into()),
        J::String("GOTOOLCHAIN=local".into()),
    ]);
    assert!(exact_env_matches(Some(&actual), &[], false));

    // A leaked proxy variable must fail exact attestation.
    let mut leaked = actual.as_array().unwrap().clone();
    leaked.push(J::String("HTTP_PROXY=http://engine:3128".into()));
    assert!(!exact_env_matches(Some(&J::Array(leaked)), &[], false));

    // A missing variable must fail exact attestation.
    let missing = actual.as_array().unwrap()[..9].to_vec();
    assert!(!exact_env_matches(Some(&J::Array(missing)), &[], false));

    // Duplicate keys must fail even with otherwise correct content.
    let mut dup = actual.as_array().unwrap().clone();
    dup.push(J::String("HOME=/work/home".into()));
    assert!(!exact_env_matches(Some(&J::Array(dup)), &[], false));

    // Image environment is merged and overridden by the pinned values.
    let image_env = vec![
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string(),
        "GOLANG_VERSION=1.25".to_string(),
    ];
    let mut merged = vec![J::String("GOLANG_VERSION=1.25".into())];
    merged.extend(actual.as_array().unwrap().clone());
    assert!(exact_env_matches(
        Some(&J::Array(merged.clone())),
        &image_env,
        false
    ));

    // Podman adds its container marker.
    let mut pod = merged.clone();
    pod.push(J::String("container=podman".into()));
    assert!(exact_env_matches(Some(&J::Array(pod)), &image_env, true));
    assert!(!exact_env_matches(
        Some(&J::Array(merged)),
        &image_env,
        true
    ));
}

#[test]
fn test_exact_tmpfs_matches() {
    use crate::json::JsonValue as J;
    let tmpfs = J::Object(vec![(
        "/work".into(),
        J::String("rw,nosuid,nodev,size=512m,mode=1777".into()),
    )]);
    assert!(exact_tmpfs_matches(Some(&tmpfs), None));
    // Option order does not matter.
    let reordered = J::Object(vec![(
        "/work".into(),
        J::String("mode=1777,size=512m,nodev,nosuid,rw".into()),
    )]);
    assert!(exact_tmpfs_matches(Some(&reordered), None));
    // Extra options fail on docker but rprivate is tolerated for podman.
    let extra = J::Object(vec![(
        "/work".into(),
        J::String("rw,nosuid,nodev,size=512m,mode=1777,rprivate".into()),
    )]);
    assert!(!exact_tmpfs_matches(Some(&extra), None));
    assert!(exact_tmpfs_matches(Some(&extra), Some("rprivate")));
    // Missing options or destinations fail.
    let shrunk = J::Object(vec![(
        "/work".into(),
        J::String("rw,nosuid,nodev,size=512m".into()),
    )]);
    assert!(!exact_tmpfs_matches(Some(&shrunk), None));
    assert!(!exact_tmpfs_matches(Some(&J::Object(vec![])), None));
}

#[test]
fn image_lookup_does_not_infer_absence_from_an_engine_failure() {
    for message in [
        "error during connect: open //./pipe/dockerDesktopLinuxEngine: private",
        "Cannot connect to the Docker daemon at unix:///private",
        "Cannot connect to Podman: private",
    ] {
        assert_eq!(
            image_inspection_failure(message.as_bytes()),
            "Cannot connect to the configured OCI engine"
        );
    }
    assert_eq!(
        image_inspection_failure(b"Error response from daemon: No such image: private"),
        "Image not installed"
    );
    for message in ["", "Permission denied: private"] {
        assert_eq!(
            image_inspection_failure(message.as_bytes()),
            "Cannot inspect the OCI image"
        );
    }
}
