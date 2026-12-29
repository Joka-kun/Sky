// SPDX-License-Identifier: MPL-2.0
// Relocatable operator-owned beta deployment. Model work never has this directory in scope.
use crate::native_fs::Root;
use std::path::PathBuf;
pub struct Runtime {
    pub base: PathBuf,
    pub python: PathBuf,
    pub helper: PathBuf,
}
impl Runtime {
    pub fn open() -> Result<Self, String> {
        #[cfg(all(test, target_os = "macos"))]
        if let Some(runtime) = testing::active() {
            runtime.verify()?;
            return Ok(runtime);
        }
        let exe = std::env::current_exe().map_err(|_| "BETA_EXECUTABLE_PATH")?;
        let base = exe
            .parent()
            .and_then(|p| p.parent())
            .ok_or("BETA_INSTALL_PATH")?
            .to_path_buf();
        #[cfg(target_os = "windows")]
        let mut base = base;
        #[cfg(target_os = "windows")]
        {
            let s = base.to_str().ok_or("BETA_INSTALL_PATH")?;
            if let Some(v) = s.strip_prefix(r"\\?\") {
                base = PathBuf::from(v);
            }
        }
        let root = Root::open(&base.join("runtime"))?;
        let value = root
            .read("python.path", 4096)?
            .ok_or("BETA_NOT_CONFIGURED_RUN_SETUP")?;
        let text = std::str::from_utf8(&value.bytes)
            .map_err(|_| "BETA_PYTHON_PATH")?
            .trim();
        let python = PathBuf::from(text);
        if !python.is_absolute() || !python.is_file() {
            return Err("BETA_PYTHON_MISSING_RUN_SETUP".into());
        }
        let r = Self {
            helper: base.join("runtime/sky_oci_command.py"),
            base,
            python,
        };
        r.verify()?;
        Ok(r)
    }
    pub fn verify(&self) -> Result<(), String> {
        let root = Root::open(&self.base.join("runtime"))?;
        #[cfg(target_os = "windows")]
        root.verify_private_acl()?;
        for (name, digest) in PINS {
            let value = root.read(name, 4194304)?.ok_or("BETA_RUNTIME_MISSING")?;
            if value.sha256 != *digest {
                return Err(format!("BETA_RUNTIME_PIN_MISMATCH:{name}"));
            }
        }
        Ok(())
    }
}
const PINS: &[(&str, &str)] = &[
    (
        "check_output.py",
        "66a202dccac3777cc2216f94ef0b416af18b649492b1f378fcab474fec2274df",
    ),
    (
        "check_runner.py",
        "f7949480cde8a3813fb9487091a39d402682a183c8c2395f1a217928ee71204c",
    ),
    (
        "general_project.py",
        "8cf47a6307736205b1cc9e5cfb5bd274db4ce80e723e0e9c8e4633efad76a93b",
    ),
    (
        "helper_linux.py",
        "0a16304c2f09d00bb3909a97df838459a15d41115208a70fbcda631b951ebb1e",
    ),
    (
        "helper_windows.py",
        "4d4c482e6a169beac9a6337ef7be9ff1353816f1224c9231209b33e565b0c435",
    ),
    (
        "image_profile.py",
        "3316c668aa69ac5b0111bcd2be83b44312adf6d57df566c7e513682c913eacbd",
    ),
    (
        "image_profile_macos.py",
        "a8985489821fda4a51619f451cb85b565e80011a5d82d5bcac45ab6aafde6a9e",
    ),
    (
        "macos_engine.py",
        "138ae226b8fb2e9011152ee9379bb29e43d93f168de314e13e83fffc4a7fad0b",
    ),
    (
        "oci_environment.py",
        "e3920acb1237bc7812a795ce479f7289147e1b21daf27898aaa398f52b0e8a13",
    ),
    (
        "oci_linux.py",
        "a7b646f629d9bd80f0ccd14da42b5ac54f6d94f2c52d12bd77a43429fb931bbd",
    ),
    (
        "oci_macos.py",
        "2afb4155c4fb8c2c9dbbd8dda6c147f07408937fc03e26799e60931e500e4947",
    ),
    (
        "oci_windows.py",
        "6a82b25512474d613a71fd84bdffbffdddd0f46181207a2c6ba2ed6af73d8cc0",
    ),
    (
        "sky_oci_command.py",
        "7e6ab2f6595c4577a49f1f27e4e16288f54ccb77fb9a53c06888e5aaa0fcf0cf",
    ),
    (
        "stdio_bridge.py",
        "129759e6591b0fb92d66d12385b42d0874d073aa6eb987aaac6628925eaff9cd",
    ),
];

#[cfg(all(test, target_os = "macos"))]
pub(crate) mod testing {
    use super::{PINS, Runtime};
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static TEST_RUNTIME: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn active() -> Option<Runtime> {
        TEST_RUNTIME.with(|path| {
            path.borrow().as_ref().map(|base| Runtime {
                base: base.clone(),
                python: base.join("python"),
                helper: base.join("fake_oci_helper.py"),
            })
        })
    }

    pub(crate) struct Fixture(PathBuf);

    impl Fixture {
        pub(crate) fn new() -> Self {
            let base = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "sky-beta-runtime-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&base).unwrap();
            let fixture = Self(base);
            fs::set_permissions(&fixture.0, fs::Permissions::from_mode(0o700)).unwrap();
            let runtime = fixture.0.join("runtime");
            fs::create_dir(&runtime).unwrap();
            fs::create_dir(fixture.runs()).unwrap();
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../beta/runtime");
            for (name, _) in PINS {
                fs::copy(source.join(name), runtime.join(name)).unwrap();
            }

            // A deterministic stand-in for the OCI helper. No VM or real workload is started.
            let real_python = Command::new("python3")
                .args([
                    "-I",
                    "-c",
                    "import os,sys; print(os.path.realpath(sys.executable))",
                ])
                .output()
                .unwrap();
            assert!(real_python.status.success());
            let real_python = std::str::from_utf8(&real_python.stdout).unwrap().trim();
            std::os::unix::fs::symlink(real_python, fixture.0.join("python")).unwrap();
            fs::write(
                fixture.0.join("fake_oci_helper.py"),
                r#"
import json, signal, sys, time
request = json.load(sys.stdin)
code = request["argv"][-1]
if code == "fixture-wait":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    time.sleep(30)
exit_code = int(code == "fixture-fail")
print(json.dumps(dict(exit_code=exit_code, timed_out=False, wall_seconds=0,
                      stdout="ready" if not exit_code else "", stderr="",
                      output_truncated=False)))
"#,
            )
            .unwrap();
            TEST_RUNTIME.with(|path| assert!(path.replace(Some(fixture.0.clone())).is_none()));
            fixture
        }

        pub(crate) fn runs(&self) -> PathBuf {
            self.0.join("runs")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            TEST_RUNTIME.with(|path| {
                if path.borrow().as_ref() == Some(&self.0) {
                    path.replace(None);
                }
            });
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
