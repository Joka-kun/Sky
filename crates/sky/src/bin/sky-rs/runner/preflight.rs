// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

pub(super) fn cancellable_preflight<T>(
    run: &Path,
    external: Option<&Path>,
    deadline: Instant,
    probe: impl FnOnce(&std::sync::atomic::AtomicBool) -> Result<T, String>,
) -> Result<T, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{RecvTimeoutError, channel};
    let marker = run.join("cancel");
    let requested = || marker.exists() || external.is_some_and(Path::exists);
    if requested() {
        return Err("CANCELLED".into());
    }
    if Instant::now() >= deadline {
        return Err("DEADLINE_EXCEEDED".into());
    }
    let cancel = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        let (finished, wait) = channel::<()>();
        let flag = &cancel;
        scope.spawn(move || {
            while matches!(
                wait.recv_timeout(Duration::from_millis(25)),
                Err(RecvTimeoutError::Timeout)
            ) {
                if requested() {
                    flag.store(true, Ordering::Release);
                    break;
                }
            }
        });
        let result = probe(&cancel);
        drop(finished);
        result
    });
    if cancel.load(Ordering::Acquire) || requested() {
        Err("CANCELLED".into())
    } else if Instant::now() >= deadline {
        Err("DEADLINE_EXCEEDED".into())
    } else {
        result
    }
}

pub(super) const MISSING_TOOL_HINT: &str = "Put prose acceptance criteria in task. Each checks item must start with an executable available in the check environment. If the command is correct, configure an image containing that tool.";

/// Refine only the generic fallback. A backend can already have a more
/// specific recovery step, for example for the configured macOS interpreter.
/// The caller sets the top-level executable from a declared check only.
pub(super) fn refine_missing_tool_hint(result: &mut JsonValue, engine: Engine) {
    if util::get_str(result, "next_step") != Some(MISSING_TOOL_HINT) {
        return;
    }
    let toolchain = match util::get_str(result, "executable") {
        Some("node" | "nodejs" | "npm" | "npx") => "Node.js and the requested executable",
        Some("cargo" | "rustc" | "rustfmt") => "the Rust toolchain",
        Some("go" | "gofmt") => "the Go toolchain",
        Some("python" | "python3") => "Python",
        Some("cc" | "gcc" | "clang" | "c++" | "g++" | "clang++") => "the C/C++ compiler toolchain",
        _ => return,
    };
    let mut hint = format!(
        "Provide {toolchain} in the check environment, then rerun the original checks unchanged."
    );
    if matches!(engine, Engine::Docker | Engine::Podman) {
        hint.push_str(" Use sky-rs verify-image with --check to confirm availability in the image. It never installs tools.");
    }
    util::set_field(result, "next_step", s(hint));
}

impl Run<'_> {
    pub(super) fn preflight(&self, docs: &contract::Documents) -> Result<Option<Outcome>, String> {
        let Self {
            run,
            trace,
            public,
            cancel_path,
            ..
        } = self;
        let Plan {
            base,
            config,
            oci_profile,
            check_image,
            ..
        } = &self.plan;
        let engine = self.plan.engine;
        let (started, check_backend, run_deadline) =
            (self.started, self.check_backend, self.deadline());
        if matches!(
            engine,
            Engine::Podman | Engine::Docker | Engine::NativeMacos
        ) && docs
            .policy
            .checks
            .iter()
            .any(|row| !sky::builtin_check::supported(&row.argv))
        {
            let paths = sky::command::CommandPaths {
                workspace: public.clone(),
                scratch: run.clone(),
                extra_read: Vec::new(),
            };
            let observed = Instant::now();
            let preflight =
                cancellable_preflight(run, cancel_path.as_deref(), run_deadline, |cancel| {
                    if engine == Engine::NativeMacos {
                        config::check_isolation(
                            base,
                            "native_macos",
                            oci_profile,
                            cancel,
                            sky::model_client::Deadline::At(run_deadline),
                        )?;
                        #[cfg(target_os = "macos")]
                        return sky::command_spec::missing_check_executable(
                            &docs.policy.checks,
                            process::python_for_checks(base, &self.plan.commands)
                                .ok()
                                .flatten()
                                .as_deref(),
                        );
                        #[cfg(not(target_os = "macos"))]
                        return Ok(None);
                    }
                    sky::container_engine::missing_check_executable(
                        &docs.policy.checks,
                        &paths,
                        cancel,
                        sky::model_client::Deadline::At(run_deadline),
                        oci_profile,
                    )
                });
            phase_done(
                trace,
                "check_preflight",
                observed,
                matches!(preflight, Ok(None)),
            );
            let failure = match preflight {
                Ok(None) => None,
                Ok(Some(row)) => {
                    let code = sky::checks::CHECK_EXECUTABLE_MISSING;
                    let mut result = terminal_failure_result(
                        run,
                        config,
                        check_backend,
                        check_image.as_deref(),
                        started,
                        code,
                    );
                    util::set_field(&mut result, "check_id", s(&row.id));
                    util::set_field(&mut result, "executable", s(&row.argv[0]));
                    let hint = if engine == Engine::NativeMacos && row.argv[0] == "python3" {
                        "Check the configured Python interpreter. The native sandbox requires an executable system or Homebrew Python outside a virtual environment. Restore it or configure a new installation."
                    } else if engine == Engine::NativeMacos {
                        "The native sandbox cannot resolve this check. Verify the tool basename and availability in the trusted macOS tool directories. Keep the required check intact."
                    } else {
                        MISSING_TOOL_HINT
                    };
                    util::set_field(&mut result, "next_step", s(hint));
                    run_event(
                        trace,
                        "check_executable_missing",
                        vec![
                            ("check_id", s(&row.id)),
                            ("executable", s(&row.argv[0])),
                            ("stage", s("preflight")),
                        ],
                    );
                    refine_missing_tool_hint(&mut result, engine);
                    Some((result, 1))
                }
                Err(reason) => {
                    let (code, status, exit) = match reason.as_str() {
                        "CANCELLED" => ("CANCELLED", "CANCELLED", 2),
                        "DEADLINE_EXCEEDED" | "BUDGET_EXHAUSTED" => {
                            ("DEADLINE_EXCEEDED", "TIMEOUT", 2)
                        }
                        "CHECK_TIMEOUT" => ("CHECK_TIMEOUT", "TIMEOUT", 1),
                        _ => ("CHECK_BACKEND_FAILED", "FAILED", 1),
                    };
                    let mut result = terminal_failure_result(
                        run,
                        config,
                        check_backend,
                        check_image.as_deref(),
                        started,
                        code,
                    );
                    util::set_field(&mut result, "status", s(status));
                    if code == "CHECK_BACKEND_FAILED" {
                        util::set_field(&mut result, "error", s(&reason));
                        util::set_field(
                            &mut result,
                            "next_step",
                            s(if engine == Engine::NativeMacos {
                                "Run sky-rs doctor from the MCP launch environment. Start Sky outside a nested macOS sandbox or use an isolated container engine."
                            } else if matches!(
                                reason.as_str(),
                                "Cannot connect to the configured OCI engine"
                                    | "OCI socket unavailable"
                            ) {
                                if cfg!(windows) {
                                    "Start Docker Desktop in Linux container mode. Check the server with docker version and run sky-rs doctor from the MCP launch environment."
                                } else {
                                    "Check the configured local engine and its socket from the MCP launch environment, then run sky-rs doctor."
                                }
                            } else if reason == "Image not installed" {
                                "Restore the pinned check image and run sky-rs verify-image with the same image and required checks."
                            } else {
                                "Run sky-rs doctor and verify the configured OCI engine and image."
                            }),
                        );
                    }
                    Some((result, exit))
                }
            };
            if let Some((mut result, exit)) = failure {
                util::set_field(&mut result, "usage", before_worker_usage());
                if config.provider_name == "antigravity" {
                    util::set_field(
                        &mut result,
                        "external_agent",
                        crate::antigravity::Report::default().json(),
                    );
                }
                record_cancel_source(&mut result, cancel_path.as_deref());
                persist_terminal_failure(run, trace, &result)?;
                return Ok(Some((result, exit)));
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod missing_tool_hint_tests {
    use super::*;

    fn hint(executable: &str, engine: Engine, fallback: &str) -> String {
        let mut result = obj(vec![
            ("executable", s(executable)),
            ("next_step", s(fallback)),
        ]);
        refine_missing_tool_hint(&mut result, engine);
        util::require_str(&result, "next_step").unwrap()
    }

    #[test]
    fn known_toolchains_preserve_checks_and_use_the_correct_environment() {
        for (executable, toolchain) in [
            ("node", "Node.js"),
            ("nodejs", "Node.js"),
            ("npm", "Node.js"),
            ("npx", "Node.js"),
            ("cargo", "Rust toolchain"),
            ("rustc", "Rust toolchain"),
            ("rustfmt", "Rust toolchain"),
            ("go", "Go toolchain"),
            ("gofmt", "Go toolchain"),
            ("python", "Python"),
            ("python3", "Python"),
            ("cc", "C/C++ compiler toolchain"),
            ("gcc", "C/C++ compiler toolchain"),
            ("clang", "C/C++ compiler toolchain"),
            ("c++", "C/C++ compiler toolchain"),
            ("g++", "C/C++ compiler toolchain"),
            ("clang++", "C/C++ compiler toolchain"),
        ] {
            for engine in [
                Engine::Docker,
                Engine::Podman,
                Engine::NativeMacos,
                Engine::Host,
            ] {
                let step = hint(executable, engine, MISSING_TOOL_HINT);
                assert!(step.contains(toolchain));
                assert!(step.contains("original checks unchanged"));
                let container = matches!(engine, Engine::Docker | Engine::Podman);
                assert_eq!(step.contains("verify-image with --check"), container);
                assert_eq!(step.contains("never installs tools"), container);
            }
        }
    }

    #[test]
    fn unknown_tools_and_specific_backend_guidance_are_left_alone() {
        assert_eq!(
            hint("untrusted-input", Engine::Docker, MISSING_TOOL_HINT),
            MISSING_TOOL_HINT
        );
        let native = "Check the configured Python interpreter.";
        assert_eq!(hint("python3", Engine::NativeMacos, native), native);
        let mut missing = obj(vec![("next_step", s(MISSING_TOOL_HINT))]);
        refine_missing_tool_hint(&mut missing, Engine::Docker);
        assert_eq!(
            util::get_str(&missing, "next_step"),
            Some(MISSING_TOOL_HINT)
        );
    }
}
