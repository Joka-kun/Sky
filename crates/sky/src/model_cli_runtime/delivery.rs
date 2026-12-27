// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{
    Arc, AtomicBool, CANCELLED, CancelObserverGuard, Client, INVALID_INPUT, Instant,
    NATIVE_JOURNAL_FAILED, NATIVE_SESSION_QUARANTINED, NativeDeliveryOutcome, NativeRuntimeOwner,
    Ordering, Outcome, Prepared, Root, Tools, model_loop, private_state, spawn_cancel_observer,
    ui_runtime_install_adapters, ui_runtime_load_and_attach,
};

const NATIVE_DELIVERY_CANCELLED: &str = "NATIVE_DELIVERY_CANCELLED";
const NATIVE_DELIVERY_DEADLINE_EXCEEDED: &str = "NATIVE_DELIVERY_DEADLINE_EXCEEDED";
const NATIVE_DELIVERY_APPLY_FAILED: &str = "NATIVE_DELIVERY_APPLY_FAILED";

fn apply_error_code(error: &str) -> &'static str {
    match error {
        "CANCELLED" => NATIVE_DELIVERY_CANCELLED,
        "DEADLINE_EXCEEDED" => NATIVE_DELIVERY_DEADLINE_EXCEEDED,
        _ => NATIVE_DELIVERY_APPLY_FAILED,
    }
}

#[test]
fn native_apply_reports_interruption_without_exposing_other_errors() {
    assert_eq!(apply_error_code("CANCELLED"), NATIVE_DELIVERY_CANCELLED);
    assert_eq!(
        apply_error_code("DEADLINE_EXCEEDED"),
        NATIVE_DELIVERY_DEADLINE_EXCEEDED
    );
    assert_eq!(
        apply_error_code("failed to lock directory"),
        NATIVE_DELIVERY_APPLY_FAILED
    );
    assert_eq!(
        apply_error_code("CANCELLED during recovery"),
        NATIVE_DELIVERY_APPLY_FAILED
    );
}

struct DeliveryBundle {
    prepared: Prepared,
    _guard: CancelObserverGuard,
    cancelled_flag: Arc<AtomicBool>,
    deadline: crate::model_client::Deadline,
    verified: Option<crate::worker_tools::VerifiedNativeSnapshot>,
}

struct DeliveryRun {
    outcome: model_loop::Outcome,
    tools_used: u64,
    terminal: bool,
    delivery_bundle: Option<DeliveryBundle>,
}

fn delivery_state_identity(
    session_private: &Root,
    source_root: &Root,
    journal_root: &Root,
) -> String {
    let state_seed = format!(
        "{}:{}:{}:{}:{}:{}",
        session_private.dev,
        session_private.inode,
        source_root.dev,
        source_root.inode,
        journal_root.dev,
        journal_root.inode
    );
    crate::sha256::hex(state_seed.as_bytes())
}

pub fn run_native_delivery(
    project: &std::path::Path,
    sealed: &str,
    policy: &crate::sealed::Policy,
    inputs: crate::model_cli_input::Inputs,
    state: &std::path::Path,
    native_profile_text: &str,
) -> Result<NativeDeliveryOutcome, &'static str> {
    #[cfg(target_os = "macos")]
    let scope = crate::worker_tools::NativeProfile::parse(native_profile_text)
        .map_err(|_| INVALID_INPUT)?
        .guest_scope()?;
    let result =
        run_native_delivery_inner(project, sealed, policy, inputs, state, native_profile_text);
    #[cfg(target_os = "macos")]
    if scope.map(|scope| scope.finish()).transpose().is_err() {
        return match result {
            Ok(mut outcome) => {
                // An applied patch remains recorded even when transport cleanup is uncertain.
                outcome.delivery_error = Some(crate::guest_transport::CLEANUP_FAILED.to_string());
                Ok(outcome)
            }
            Err(_) => Err(crate::guest_transport::CLEANUP_FAILED),
        };
    }
    result
}

fn run_native_delivery_inner(
    project: &std::path::Path,
    sealed: &str,
    policy: &crate::sealed::Policy,
    inputs: crate::model_cli_input::Inputs,
    state: &std::path::Path,
    native_profile_text: &str,
) -> Result<NativeDeliveryOutcome, &'static str> {
    const NATIVE_DELIVERY_NOT_ELIGIBLE: &str = "NATIVE_DELIVERY_NOT_ELIGIBLE";
    const NATIVE_DELIVERY_PROFILE_FAILED: &str = "NATIVE_DELIVERY_PROFILE_FAILED";
    const NATIVE_DELIVERY_EXECUTOR_FAILED: &str = "NATIVE_DELIVERY_EXECUTOR_FAILED";
    const NATIVE_DELIVERY_PACKAGE_FAILED: &str = "NATIVE_DELIVERY_PACKAGE_FAILED";
    const NATIVE_DELIVERY_REVIEW_FAILED: &str = "NATIVE_DELIVERY_REVIEW_FAILED";
    const NATIVE_DELIVERY_APPROVAL_FAILED: &str = "NATIVE_DELIVERY_APPROVAL_FAILED";

    let validated =
        crate::envelope::validate(project, sealed, policy).map_err(|_| INVALID_INPUT)?;

    let request =
        crate::model_request::validate(&inputs.request, &validated.draft.budgets, &policy.budgets)
            .map_err(|e| {
                if e == crate::model_loop::CONTEXT_LIMIT {
                    crate::model_loop::CONTEXT_LIMIT
                } else {
                    INVALID_INPUT
                }
            })?;

    let profile = crate::worker_tools::NativeProfile::parse(native_profile_text)
        .map_err(|_| INVALID_INPUT)?;

    if request.cancelled {
        return Ok(NativeDeliveryOutcome {
            runtime: Outcome {
                outcome: crate::model_loop::Outcome {
                    messages: crate::json::JsonValue::Null,
                    turns: Vec::new(),
                    error: Some(CANCELLED.to_string()),
                },
                tools_used: 0,
                terminal: true,
            },
            delivery: None,
            delivery_error: Some(NATIVE_DELIVERY_NOT_ELIGIBLE.to_string()),
        });
    }

    profile.validate_checks(&validated.draft, &validated.policy)?;

    let shared_root = Root::open(profile.host_stage()).map_err(|_| INVALID_INPUT)?;
    shared_root
        .verify_visible_root()
        .map_err(|_| INVALID_INPUT)?;

    let journal_root = Root::open(profile.journal()).map_err(|_| INVALID_INPUT)?;
    journal_root
        .verify_visible_root()
        .map_err(|_| INVALID_INPUT)?;

    match journal_root.read("native-quarantine.json", 64 * 1024) {
        Ok(None) => {}
        _ => return Err(INVALID_INPUT),
    }

    let ui_adapters = ui_runtime_load_and_attach()?;

    let client = Client::open(inputs.config).map_err(|_| INVALID_INPUT)?;

    let project_root = Root::open(project).map_err(|_| INVALID_INPUT)?;
    let session_private = private_state::create(&project_root, state).map_err(|_| INVALID_INPUT)?;

    let prepared_path = state.join("prepared");
    let session_path = state.join("session");

    let prepared =
        Prepared::open(project, sealed, policy, &prepared_path).map_err(|_| INVALID_INPUT)?;
    prepared.verify().map_err(|_| INVALID_INPUT)?;

    let source_root = Root::open(prepared.workspace()).map_err(|_| INVALID_INPUT)?;
    source_root
        .verify_visible_root()
        .map_err(|_| INVALID_INPUT)?;

    if (source_root.dev == shared_root.dev && source_root.inode == shared_root.inode)
        || (source_root.dev == journal_root.dev && source_root.inode == journal_root.inode)
        || (shared_root.dev == journal_root.dev && shared_root.inode == journal_root.inode)
    {
        return Err(INVALID_INPUT);
    }

    let mut supervisor = crate::oci_probe::NativeCommandSupervisor::open(
        &source_root,
        &shared_root,
        &journal_root,
        profile.home(),
        profile.capacity(),
    )
    .map_err(|_| INVALID_INPUT)?;

    let state_identity = delivery_state_identity(&session_private, &source_root, &journal_root);

    let (inner_res, journal_failed, drain_uncertain) = {
        let mut owner = NativeRuntimeOwner::new(
            &mut supervisor,
            &journal_root,
            &validated.digest,
            &state_identity,
        )
        .map_err(|_| INVALID_INPUT)?;

        let inner = (|| -> Result<DeliveryRun, &'static str> {
            let mut tools = Tools::open_native(prepared, &session_path, owner.supervisor, profile)
                .map_err(|_| INVALID_INPUT)?;

            let cancel_initial = session_private
                .create("cancel", b"0", 0o600)
                .map_err(|_| INVALID_INPUT)?;

            let pinned_dev = cancel_initial.dev;
            let pinned_inode = cancel_initial.inode;

            let requested_deadline =
                crate::model_client::Deadline::after_millis(request.timeout_ms)
                    .ok_or(INVALID_INPUT)?;
            let deadline = requested_deadline.min(tools.deadline());

            let (cancelled_flag, guard) =
                spawn_cancel_observer(session_private, pinned_dev, pinned_inode, Some(deadline))
                    .map_err(|_| INVALID_INPUT)?;

            ui_runtime_install_adapters(&mut tools, ui_adapters)?;

            let submission = request.submission(state);
            let outcome = model_loop::run_with_submission(
                &client,
                request.messages,
                &mut tools,
                request.limits,
                deadline,
                &cancelled_flag,
                submission,
            );

            let tools_used = tools.used();
            let terminal = tools.is_terminal();

            let delivery_bundle = if outcome.error.is_none()
                && !terminal
                && !cancelled_flag.load(Ordering::Relaxed)
                && Instant::now() < deadline
            {
                let (prep, verified) = tools.into_native_delivery().map_err(|_| INVALID_INPUT)?;
                Some(DeliveryBundle {
                    prepared: prep,
                    _guard: guard,
                    cancelled_flag,
                    deadline,
                    verified,
                })
            } else {
                None
            };

            Ok(DeliveryRun {
                outcome,
                tools_used,
                terminal,
                delivery_bundle,
            })
        })();

        owner.finish();

        (inner, owner.journal_failed, owner.drain_uncertain_or_error)
    };

    let quarantined = supervisor.is_quarantined();
    let has_failure = journal_failed || drain_uncertain || quarantined;

    match inner_res {
        Ok(DeliveryRun {
            mut outcome,
            tools_used,
            terminal,
            delivery_bundle,
        }) => {
            if has_failure {
                let outcome_terminal = true;
                if outcome.error.is_none() {
                    if journal_failed {
                        outcome.error = Some(NATIVE_JOURNAL_FAILED.to_string());
                    } else {
                        outcome.error = Some(NATIVE_SESSION_QUARANTINED.to_string());
                    }
                }
                Ok(NativeDeliveryOutcome {
                    runtime: Outcome {
                        outcome,
                        tools_used,
                        terminal: outcome_terminal,
                    },
                    delivery: None,
                    delivery_error: Some(NATIVE_DELIVERY_NOT_ELIGIBLE.to_string()),
                })
            } else {
                match delivery_bundle {
                    Some(DeliveryBundle {
                        prepared: mut prep,
                        _guard: guard,
                        cancelled_flag: cancel_flag,
                        deadline,
                        verified,
                    }) => {
                        prep.verify().map_err(|_| INVALID_INPUT)?;

                        if cancel_flag.load(Ordering::Acquire) {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_CANCELLED.to_string()),
                            });
                        }
                        if Instant::now() >= deadline {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_DEADLINE_EXCEEDED.to_string()),
                            });
                        }

                        let artifact_prof_text =
                            match crate::worker_tools::NativeProfile::artifact_phase_text(
                                native_profile_text,
                                &validated.digest,
                                &state_identity,
                            ) {
                                Ok(t) => t,
                                Err(_) => {
                                    return Ok(NativeDeliveryOutcome {
                                        runtime: Outcome {
                                            outcome,
                                            tools_used,
                                            terminal,
                                        },
                                        delivery: None,
                                        delivery_error: Some(
                                            NATIVE_DELIVERY_PROFILE_FAILED.to_string(),
                                        ),
                                    });
                                }
                            };

                        let mut executor = match crate::worker_tools::ProtectedNativeChecks::open(
                            &prep,
                            &artifact_prof_text,
                        ) {
                            Ok(e) => e,
                            Err(_) => {
                                return Ok(NativeDeliveryOutcome {
                                    runtime: Outcome {
                                        outcome,
                                        tools_used,
                                        terminal,
                                    },
                                    delivery: None,
                                    delivery_error: Some(
                                        NATIVE_DELIVERY_EXECUTOR_FAILED.to_string(),
                                    ),
                                });
                            }
                        };

                        if cancel_flag.load(Ordering::Acquire) {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_CANCELLED.to_string()),
                            });
                        }
                        if Instant::now() >= deadline {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_DEADLINE_EXCEEDED.to_string()),
                            });
                        }

                        let package =
                            match crate::artifacts::Package::capture_native(&prep, &cancel_flag) {
                                Ok(pkg) => pkg,
                                Err(_) => {
                                    return Ok(NativeDeliveryOutcome {
                                        runtime: Outcome {
                                            outcome,
                                            tools_used,
                                            terminal,
                                        },
                                        delivery: None,
                                        delivery_error: Some(
                                            NATIVE_DELIVERY_PACKAGE_FAILED.to_string(),
                                        ),
                                    });
                                }
                            };

                        if cancel_flag.load(Ordering::Acquire) {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_CANCELLED.to_string()),
                            });
                        }
                        if Instant::now() >= deadline {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_DEADLINE_EXCEEDED.to_string()),
                            });
                        }

                        let review_dir = state.join("native-review");
                        let review =
                            match crate::independent_review::Review::run_native_with_snapshot(
                                &prep,
                                &package,
                                &review_dir,
                                &mut executor,
                                &cancel_flag,
                                verified,
                            ) {
                                Ok(rev) => rev,
                                Err(_) => {
                                    return Ok(NativeDeliveryOutcome {
                                        runtime: Outcome {
                                            outcome,
                                            tools_used,
                                            terminal,
                                        },
                                        delivery: None,
                                        delivery_error: Some(
                                            NATIVE_DELIVERY_REVIEW_FAILED.to_string(),
                                        ),
                                    });
                                }
                            };

                        if cancel_flag.load(Ordering::Acquire) {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_CANCELLED.to_string()),
                            });
                        }
                        if Instant::now() >= deadline {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_DEADLINE_EXCEEDED.to_string()),
                            });
                        }

                        let mut approval = match crate::approval::Approval::issue(
                            &prep,
                            &package,
                            &review,
                            package.digest(),
                            review.digest(),
                        ) {
                            Ok(app) => app,
                            Err(_) => {
                                return Ok(NativeDeliveryOutcome {
                                    runtime: Outcome {
                                        outcome,
                                        tools_used,
                                        terminal,
                                    },
                                    delivery: None,
                                    delivery_error: Some(
                                        NATIVE_DELIVERY_APPROVAL_FAILED.to_string(),
                                    ),
                                });
                            }
                        };

                        if cancel_flag.load(Ordering::Acquire) {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_CANCELLED.to_string()),
                            });
                        }
                        if Instant::now() >= deadline {
                            return Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(NATIVE_DELIVERY_DEADLINE_EXCEEDED.to_string()),
                            });
                        }

                        match approval.apply_native_until(
                            &mut prep,
                            &package,
                            &review,
                            &cancel_flag,
                            deadline,
                            Some(&guard.marker),
                        ) {
                            Ok(receipt) => {
                                let receipt_json = receipt.to_json_value();
                                let deliv_err =
                                    if receipt.status() != "applied" || receipt.error().is_some() {
                                        Some(NATIVE_DELIVERY_APPLY_FAILED.to_string())
                                    } else {
                                        None
                                    };
                                Ok(NativeDeliveryOutcome {
                                    runtime: Outcome {
                                        outcome,
                                        tools_used,
                                        terminal,
                                    },
                                    delivery: Some(receipt_json),
                                    delivery_error: deliv_err,
                                })
                            }
                            Err(error) => Ok(NativeDeliveryOutcome {
                                runtime: Outcome {
                                    outcome,
                                    tools_used,
                                    terminal,
                                },
                                delivery: None,
                                delivery_error: Some(apply_error_code(&error).to_string()),
                            }),
                        }
                    }
                    None => Ok(NativeDeliveryOutcome {
                        runtime: Outcome {
                            outcome,
                            tools_used,
                            terminal,
                        },
                        delivery: None,
                        delivery_error: Some(NATIVE_DELIVERY_NOT_ELIGIBLE.to_string()),
                    }),
                }
            }
        }
        Err(err) => {
            if journal_failed {
                Err(NATIVE_JOURNAL_FAILED)
            } else if drain_uncertain || quarantined {
                Err(NATIVE_SESSION_QUARANTINED)
            } else {
                Err(err)
            }
        }
    }
}
