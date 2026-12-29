// SPDX-License-Identifier: MPL-2.0
//! Exercise installation and image preparation through the released CLI interface.
#![cfg(unix)]

use sky::json::{self, JsonValue};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_sky-rs");

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky-image-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn cli(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .env("PATH", &self.0)
            .env("SKY_TELEMETRY", "off")
            .output()
            .unwrap()
    }
    fn install(&self, base: &Path) {
        success(self.cli(&["install", "--prefix", base.to_str().unwrap()]));
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn success(out: Output) -> JsonValue {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    json::parse(std::str::from_utf8(&out.stdout).unwrap()).unwrap()
}

fn error(out: Output) -> String {
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let doc = json::parse(std::str::from_utf8(&out.stderr).unwrap()).unwrap();
    doc.get("error").unwrap().as_str().unwrap().to_string()
}

#[test]
fn fresh_installation_work_error_links_to_available_setup_help() {
    let dir = Fixture::new();
    let base = dir.0.join("install");
    dir.install(&base);
    let installed = |args: &[&str]| {
        Command::new(base.join("bin/sky-rs"))
            .current_dir(&dir.0)
            .env("HOME", &dir.0)
            .args(args)
            .output()
            .unwrap()
    };
    let base_path = base.to_str().unwrap();
    success(installed(&["work", "--base", base_path, "--prepare"]));
    let work = installed(&["work", "--base", base_path]);
    assert_eq!(work.status.code(), Some(2), "{work:?}");
    let doc = json::parse(std::str::from_utf8(&work.stderr).unwrap()).unwrap();
    assert!(
        doc.get("error")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("Sky setup is incomplete")
    );
    let next = doc.get("next_step").unwrap().as_str().unwrap();
    assert!(next.contains("sky-rs setup --help"), "{next}");
    let help = installed(&["setup", "--help"]);
    assert!(help.status.success(), "{help:?}");
    assert!(
        std::str::from_utf8(&help.stdout)
            .unwrap()
            .contains("usage: sky-rs setup")
    );
}

#[test]
fn setup_requires_an_installation_and_an_existing_explicit_python() {
    let dir = Fixture::new();
    let base = dir.0.join("install");
    let args = [
        "setup",
        "--base",
        base.to_str().unwrap(),
        "--model",
        "fixture",
        "--engine",
        "host",
    ];
    assert!(error(dir.cli(&args)).contains("installed Sky prefix"));
    assert!(!base.exists());
    dir.install(&base);
    let mut invalid = args.to_vec();
    invalid.extend(["--python", "./missing-python"]);
    assert!(error(dir.cli(&invalid)).contains("missing-python"));
    assert!(!base.join("config.json").exists());
    assert!(!base.join("runtime/engine.json").exists());

    let python = dir.0.join("chosen-python");
    fs::write(&python, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&python, fs::Permissions::from_mode(0o700)).unwrap();
    let mut valid = args.to_vec();
    valid.extend(["--python", "./chosen-python"]);
    let doc = success(dir.cli(&valid));
    assert_eq!(doc.get("credentials_saved").unwrap().as_bool(), Some(false));
    let stored = fs::read_to_string(base.join("runtime/python.path")).unwrap();
    assert_eq!(Path::new(stored.trim_end()), python);
}

#[test]
fn docker_and_podman_ids_and_output_paths_support_prepare_and_build_diagnostics() {
    let dir = Fixture::new();
    // AF_UNIX limits addresses to about 100 bytes. Typical temporary paths
    // fit; a short relative bind also supports long workspace/TMPDIR paths.
    let socket = dir.0.join("engine.sock");
    let (listener, socket) = if socket.as_os_str().len() < 100 {
        (UnixListener::bind(&socket).unwrap(), socket)
    } else {
        let short = format!(".sky-image-{}.sock", std::process::id());
        (
            UnixListener::bind(&short).unwrap(),
            std::env::current_dir().unwrap().join(short),
        )
    };
    drop(listener);
    struct SocketPath(PathBuf);
    impl Drop for SocketPath {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _unlink = SocketPath(socket.clone());
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let endpoint = format!("unix://{}", socket.display());
    let digest = "a".repeat(64);
    let id = format!("sha256:{digest}");
    let built_digest = "b".repeat(64);
    let built_id = format!("sha256:{built_digest}");
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let project = dir.0.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("Cargo.toml"), "[workspace]\nmembers=[]\n").unwrap();
    fs::write(project.join("Cargo.lock"), "version = 3\n").unwrap();
    fs::write(
        project.join("package.json"),
        r#"{"name":"fixture","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(project.join("package-lock.json"), "{}").unwrap();

    for engine in ["podman", "docker"] {
        let cli = dir.0.join(engine);
        let observed_id = if engine == "podman" { &digest } else { &id };
        let observed_built = if engine == "podman" {
            &built_digest
        } else {
            &built_id
        };
        // Accept both engines' global endpoint options before the subcommand.
        let script = format!(
            r#"#!/bin/sh
[ "$1" != "--remote" ] || shift
[ "$1" != "--url" ] && [ "$1" != "--host" ] || shift 2
fixture=${{0%/*}}
case "$1 $2" in
  'image inspect')
    case "$3" in
      sky-offline:test) echo 'error during connect: private-path' >&2; exit 1 ;;
      sky-missing:test) echo 'No such image: private-image' >&2; exit 1 ;;
      sky-unknown:test) echo 'private-diagnostic' >&2; exit 1 ;;
    esac
    inspected='{observed_id}'
    config='{{}}'
    if [ "$3" = '{built_id}' ]; then
      inspected='{observed_built}'
      [ ! -f "$fixture/invalid-result" ] || config='{{"Volumes":{{"/data":{{}}}}}}'
    fi
    printf '[{{"Id":"%s","Os":"linux","Architecture":"{arch}","Config":%s,"RepoTags":["original:tag","sky-base:test"]}}]\n' "$inspected" "$config" ;;
  'tag '*)
    case "$3" in
      sky-base:*) ;;
      *) printf '%s %s\n' "$2" "$3" >> "$fixture/published" ;;
    esac ;;
  'image rm'|'ps -aq') exit 0 ;;
  'create '*) exit 71 ;;
  'build '*)
    [ "$3" = "--iidfile" ] || exit 73
    if [ -f "$fixture/fail-build" ]; then echo 'intentional build diagnostic' >&2; exit 72; fi
    printf '%s\n' '{observed_built}' > "$4" ;;
  *) echo "unexpected engine command $*" >&2; exit 19 ;;
esac
"#
        );
        fs::write(&cli, script).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let base = dir.0.join(format!("install-{engine}"));
        dir.install(&base);
        let base = base.to_str().unwrap();
        success(dir.cli(&[
            "setup",
            "--base",
            base,
            "--engine",
            engine,
            "--model",
            "fixture",
            "--engine-endpoint",
            &endpoint,
            "--image",
            &id,
        ]));
        let cfg =
            json::parse(&fs::read_to_string(Path::new(base).join("runtime/engine.json")).unwrap())
                .unwrap();
        assert_eq!(cfg.get("image_id").unwrap().as_str(), Some(id.as_str()));
        for (reference, expected) in [
            (
                "sky-offline:test",
                "Cannot connect to the configured OCI engine",
            ),
            ("sky-missing:test", "Image not installed"),
            ("sky-unknown:test", "Cannot inspect the OCI image"),
        ] {
            let failure = dir.cli(&[
                "verify-image",
                "--base",
                base,
                "--image",
                reference,
                "--check",
                "node --version",
            ]);
            assert!(!String::from_utf8_lossy(&failure.stderr).contains("private-"));
            assert_eq!(error(failure), expected);
        }
        // Both inspect representations must reach the same container-create
        // sentinel. The fixture never launches a container.
        assert_eq!(
            error(dir.cli(&[
                "verify-image",
                "--base",
                base,
                "--image",
                "sky-verify:test",
                "--check",
                "node --version"
            ])),
            "OCI create failed"
        );
        assert_eq!(
            error(dir.cli(&[
                "verify-image",
                "--base",
                base,
                "--image",
                &id,
                "--check",
                "/usr/bin/python3 -V"
            ])),
            "Use a tool basename in the pinned image PATH"
        );
        let internal = success(dir.cli(&[
            "verify-image",
            "--base",
            base,
            "--image",
            &id,
            "--check",
            "sky-file-check markdown README.md",
        ]));
        assert_eq!(
            internal
                .get("executables")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            internal
                .get("built_in_checks")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let unknown_id = format!("sha256:{}", "c".repeat(64));
        assert!(
            error(dir.cli(&[
                "verify-image",
                "--base",
                base,
                "--image",
                &unknown_id,
                "--check",
                "sky-file-check markdown README.md"
            ]))
            .contains("does not match")
        );
        let prepare = |output: &str, tag: &str| {
            dir.cli(&[
                "prepare-image",
                "--base",
                base,
                "--project",
                "project",
                "--output",
                output,
                "--tag",
                tag,
            ])
        };
        let absolute = dir.0.join(format!("{engine}-absolute"));
        for output in [
            format!("{engine}-bare"),
            format!("./{engine}-dot"),
            absolute.display().to_string(),
        ] {
            let result = success(prepare(&output, "sky-pass:test"));
            assert_eq!(
                result.get("image").unwrap().as_str(),
                Some(built_id.as_str())
            );
            assert!(dir.0.join(&output).join("IMAGE.json").is_file());
            assert_eq!(
                fs::metadata(dir.0.join(&output).join("project.sha256"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            let recipe = fs::read_to_string(dir.0.join(&output).join("Dockerfile")).unwrap();
            assert!(recipe.contains("COPY project.sha256 /opt/sky/node-deps/project.sha256\nRUN chmod -R a+rX,go-w /opt/sky/node-deps"));
        }
        let published_path = dir.0.join("published");
        let published = fs::read_to_string(&published_path).unwrap();
        assert!(
            published
                .lines()
                .all(|line| line == format!("{built_id} sky-pass:test"))
        );
        let invalid = dir.0.join("invalid-result");
        fs::write(&invalid, "").unwrap();
        assert_eq!(
            error(prepare(&format!("{engine}-invalid"), "sky-pass:test")),
            "Result image has implicit mounts"
        );
        fs::remove_file(invalid).unwrap();
        assert_eq!(fs::read_to_string(&published_path).unwrap(), published);
        let failed = format!("{engine}-failed");
        let fail = dir.0.join("fail-build");
        fs::write(&fail, "").unwrap();
        let reason = error(prepare(&failed, "sky-fail:test"));
        fs::remove_file(fail).unwrap();
        let (_, log) = reason.split_once("inspect ").unwrap();
        let log = Path::new(log);
        assert!(
            fs::read_to_string(log)
                .unwrap()
                .contains("intentional build diagnostic")
        );
        assert_eq!(fs::metadata(log).unwrap().permissions().mode() & 0o077, 0);
        assert!(!dir.0.join(&failed).join("IMAGE.json").exists());
        if !dir.0.join(&failed).exists() {
            success(prepare(&failed, "sky-pass:test"));
        }
    }
}
