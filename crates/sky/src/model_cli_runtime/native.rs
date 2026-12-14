// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{
    AtomicBool, CANCELLED, Client, INVALID_INPUT, Instant, NATIVE_JOURNAL_FAILED,
    NATIVE_SESSION_QUARANTINED, NativeRuntimeOwner, Ordering, Outcome, Prepared, Root, Tools,
    model_loop, private_state, spawn_cancel_observer, ui_runtime_install_adapters,
    ui_runtime_load_and_attach,
};

pub fn run_native(
    project: &std::path::Path,
    sealed: &str,
    policy: &crate::sealed::Policy,
    inputs: crate::model_cli_input::Inputs,
    state: &std::path::Path,
    native_profile_text: &str,
) -> Result<Outcome, &'static str> {
    #[cfg(target_os = "macos")]
    let scope = crate::worker_tools::NativeProfile::parse(native_profile_text)
        .map_err(|_| INVALID_INPUT)?
        .guest_scope()?;
    let result = run_native_inner(project, sealed, policy, inputs, state, native_profile_text);
    #[cfg(target_os = "macos")]
    if scope.map(|scope| scope.finish()).transpose().is_err() {
        return match result {
            Ok(mut outcome) => {
                outcome.outcome.error = Some(crate::guest_transport::CLEANUP_FAILED.to_string());
                Ok(outcome)
            }
            Err(_) => Err(crate::guest_transport::CLEANUP_FAILED),
        };
    }
    result
}

fn run_native_inner(
    project: &std::path::Path,
    sealed: &str,
    policy: &crate::sealed::Policy,
    inputs: crate::model_cli_input::Inputs,
    state: &std::path::Path,
    native_profile_text: &str,
) -> Result<Outcome, &'static str> {
    // 1. Pure admissions before credentials/state/network:
    // envelope::validate
    let validated =
        crate::envelope::validate(project, sealed, policy).map_err(|_| INVALID_INPUT)?;

    // model_request::validate preserving CONTEXT_LIMIT
    let request =
        crate::model_request::validate(&inputs.request, &validated.draft.budgets, &policy.budgets)
            .map_err(|e| {
                if e == crate::model_loop::CONTEXT_LIMIT {
                    crate::model_loop::CONTEXT_LIMIT
                } else {
                    INVALID_INPUT
                }
            })?;

    // NativeProfile::parse. Invalid profile fails even on a precancel request.
    let profile = crate::worker_tools::NativeProfile::parse(native_profile_text)
        .map_err(|_| INVALID_INPUT)?;

    // Then precancel returns original CANCELLED outcome/tools0/terminaltrue with NO Root/state/credential/network/process effects.
    if request.cancelled {
        return Ok(Outcome {
            outcome: crate::model_loop::Outcome {
                messages: crate::json::JsonValue::Null,
                turns: Vec::new(),
                error: Some(CANCELLED.to_string()),
            },
            tools_used: 0,
            terminal: true,
        });
    }

    profile.validate_checks(&validated.draft, &validated.policy)?;

    // Pin and verify profile host_stage and journal roots;
    let shared_root = Root::open(profile.host_stage()).map_err(|_| INVALID_INPUT)?;
    shared_root
        .verify_visible_root()
        .map_err(|_| INVALID_INPUT)?;

    let journal_root = Root::open(profile.journal()).map_err(|_| INVALID_INPUT)?;
    journal_root
        .verify_visible_root()
        .map_err(|_| INVALID_INPUT)?;

    // refuse any native-quarantine.json or failed marker read before Client::open/private state.
    // Exact marker read admission: only Ok(None) admits. Ok(Some(_)) OR Err(_) must immediately return INVALID_INPUT before Client::open and state creation.
    // A nonempty oversized/unreadable/linked marker is NEVER absence. Check native-quarantine.json in the journal, no invented filename named failed. No partial pattern that ignores read errors.
    match journal_root.read("native-quarantine.json", 64 * 1024) {
        Ok(None) => {}
        _ => return Err(INVALID_INPUT),
    }

    // Client::open remains the sole credential reader.

    let ui_adapters = ui_runtime_load_and_attach()?;

    let client = Client::open(inputs.config).map_err(|_| INVALID_INPUT)?;

    // Original project Root and private_state::create, Prepared::open.
    let project_root = Root::open(project).map_err(|_| INVALID_INPUT)?;
    let session_private = private_state::create(&project_root, state).map_err(|_| INVALID_INPUT)?;

    let prepared_path = state.join("prepared");
    let session_path = state.join("session");

    let startup_phase = Instant::now();
    let prepared =
        Prepared::open(project, sealed, policy, &prepared_path).map_err(|_| INVALID_INPUT)?;
    prepared.verify().map_err(|_| INVALID_INPUT)?;
    crate::live_log::eprint_line(&format!(
        "sky prepare_total_ms {}",
        startup_phase.elapsed().as_millis()
    ));

    // Pin native source Root from actual Prepared.workspace(), never input project.
    let source_root = Root::open(prepared.workspace()).map_err(|_| INVALID_INPUT)?;
    source_root
        .verify_visible_root()
        .map_err(|_| INVALID_INPUT)?;

    // All roots distinct. Check dev & inode pairs across source, shared, journal.
    if (source_root.dev == shared_root.dev && source_root.inode == shared_root.inode)
        || (source_root.dev == journal_root.dev && source_root.inode == journal_root.inode)
        || (shared_root.dev == journal_root.dev && shared_root.inode == journal_root.inode)
    {
        return Err(INVALID_INPUT);
    }

    // Store all source/shared/journal Root values in outer stack frame for entire command lifetime,
    // original supervisor outside the owner; capacity/home from validated profile.
    let mut supervisor = crate::oci_probe::NativeCommandSupervisor::open(
        &source_root,
        &shared_root,
        &journal_root,
        profile.home(),
        profile.capacity(),
    )
    .map_err(|_| INVALID_INPUT)?;

    // NativeRuntimeOwner::new stores borrowed original supervisor + journal + actual validated digest + 64lowerhex state identity hash derived from pinned state/root identity, no key.
    let state_seed = format!(
        "{}:{}:{}:{}:{}:{}",
        session_private.dev,
        session_private.inode,
        source_root.dev,
        source_root.inode,
        journal_root.dev,
        journal_root.inode
    );
    let state_identity = crate::sha256::hex(state_seed.as_bytes());

    let (inner_res, journal_failed, drain_uncertain) = {
        let mut owner = NativeRuntimeOwner::new(
            &mut supervisor,
            &journal_root,
            &validated.digest,
            &state_identity,
        )
        .map_err(|_| INVALID_INPUT)?;

        // MANDATORY nesting: construct the accepted NativeRuntimeOwner BEFORE entering inner Tools/model closure/scope.
        // Tools::open_native borrows owner.supervisor, it does not own/move/rebuild it.
        // The inner scope MUST be an actual immediately invoked closure returning Result.
        let inner = (|| -> Result<(model_loop::Outcome, u64, bool), &'static str> {
            let tools_phase = Instant::now();
            let mut tools = Tools::open_native(prepared, &session_path, owner.supervisor, profile)
                .map_err(|_| INVALID_INPUT)?;
            crate::live_log::eprint_line(&format!(
                "sky tools_open_ms {}",
                tools_phase.elapsed().as_millis()
            ));

            // Cancel file matches default: exclusive0600 initial0, exact pinned dev/inode, backoff watcher, invalid/replaced file sets AtomicBool, CancelObserverGuard stops/joins.
            let cancel_initial = session_private
                .create("cancel", b"0", 0o600)
                .map_err(|_| INVALID_INPUT)?;

            let pinned_dev = cancel_initial.dev;
            let pinned_inode = cancel_initial.inode;

            let (cancelled_flag, _guard) =
                spawn_cancel_observer(session_private, pinned_dev, pinned_inode, None)
                    .map_err(|_| INVALID_INPUT)?;

            let requested_deadline =
                crate::model_client::Deadline::after_millis(request.timeout_ms)
                    .ok_or(INVALID_INPUT)?;
            let deadline = requested_deadline.min(tools.deadline());

            // model_loop::run exactly once
            ui_runtime_install_adapters(&mut tools, ui_adapters)?;

            let outcome = model_loop::run_with_submission(
                &client,
                request.messages,
                &mut tools,
                request.limits,
                deadline,
                &cancelled_flag,
                model_loop::Submission::new(
                    request.parent_feedback.then_some(state),
                    request.require_report,
                ),
            );

            let tools_used = tools.used();
            let terminal = tools.is_terminal();

            Ok((outcome, tools_used, terminal))
        })();

        // After inner scope ends always finish accepted owner.
        owner.finish();

        (inner, owner.journal_failed, owner.drain_uncertain_or_error)
    };

    // Snapshot supervisor.is_quarantined after owner borrow ends.
    let quarantined = supervisor.is_quarantined();

    let has_failure = journal_failed || drain_uncertain || quarantined;

    match inner_res {
        Ok((mut outcome, tools_used, terminal)) => {
            if has_failure {
                let outcome_terminal = true;
                if outcome.error.is_none() {
                    if journal_failed {
                        outcome.error = Some(NATIVE_JOURNAL_FAILED.to_string());
                    } else {
                        outcome.error = Some(NATIVE_SESSION_QUARANTINED.to_string());
                    }
                }
                Ok(Outcome {
                    outcome,
                    tools_used,
                    terminal: outcome_terminal,
                })
            } else {
                Ok(Outcome {
                    outcome,
                    tools_used,
                    terminal,
                })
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

pub(crate) fn run_protected_check_native(
    prepared: &Prepared,
    context: &crate::oci_roles::Context<'_>,
    profile: &crate::worker_tools::NativeProfile,
    cancel: &AtomicBool,
) -> Result<crate::checks::CheckReceipt, String> {
    let shared_path = profile.host_stage();
    let journal_path = profile.journal();
    let home = profile.home();
    let capacity = profile.capacity();
    let seccomp_digest = profile.seccomp_digest();
    if !prepared.is_ready() {
        return Err("workspace is not ready".to_string());
    }
    prepared.verify()?;

    let authority = prepared.authority();
    if !authority.draft.checks.iter().any(|c| c == context.check_id) {
        return Err(crate::checks::CHECK_DENIED.to_string());
    }
    let matching_rows: Vec<&crate::sealed::PolicyRow> = prepared
        .policy()
        .checks
        .iter()
        .filter(|r| r.id == context.check_id)
        .collect();
    if matching_rows.len() != 1 {
        return Err(crate::checks::CHECK_DENIED.to_string());
    }
    let row = matching_rows[0];
    if context.contract_digest != authority.digest {
        return Err(crate::checks::UNSUPPORTED_CHECK_CAPABILITY.to_string());
    }
    let current_rev = crate::checks::workspace_revision(prepared)?;
    if context.revision != current_rev {
        return Err(crate::checks::UNSUPPORTED_CHECK_CAPABILITY.to_string());
    }
    if context.timeout_seconds != row.timeout {
        return Err(crate::checks::UNSUPPORTED_CHECK_CAPABILITY.to_string());
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.to_string());
    }

    let shared_root = Root::open(shared_path).map_err(|e| e.to_string())?;
    shared_root
        .verify_visible_root()
        .map_err(|e| e.to_string())?;

    let journal_root = Root::open(journal_path).map_err(|e| e.to_string())?;
    journal_root
        .verify_visible_root()
        .map_err(|e| e.to_string())?;

    match journal_root.read("native-quarantine.json", 65536) {
        Ok(None) => {}
        _ => return Err("journal quarantine marker check failed".to_string()),
    }

    let source_root = Root::open(prepared.workspace()).map_err(|e| e.to_string())?;
    source_root
        .verify_visible_root()
        .map_err(|e| e.to_string())?;

    let mut supervisor = crate::oci_probe::NativeCommandSupervisor::open(
        &source_root,
        &shared_root,
        &journal_root,
        home,
        capacity,
    )
    .map_err(|e| e.to_string())?;

    let state_seed = format!(
        "{}:{}:{}:{}:{}",
        source_root.dev, source_root.inode, journal_root.dev, journal_root.inode, context.nonce
    );
    let state_identity = crate::sha256::hex(state_seed.as_bytes());

    let (inner_res, journal_failed, drain_uncertain) = {
        let mut owner = NativeRuntimeOwner::new(
            &mut supervisor,
            &journal_root,
            &authority.digest,
            &state_identity,
        )
        .map_err(|e| e.to_string())?;

        let inner = crate::checks::run_check_native(
            prepared,
            context.check_id,
            &mut *owner.supervisor,
            context,
            seccomp_digest,
            cancel,
        );

        owner.finish();

        (inner, owner.journal_failed, owner.drain_uncertain_or_error)
    };

    let quarantined = supervisor.is_quarantined();

    match inner_res {
        Ok(receipt) => {
            if journal_failed {
                Err(NATIVE_JOURNAL_FAILED.to_string())
            } else if drain_uncertain || quarantined {
                Err(NATIVE_SESSION_QUARANTINED.to_string())
            } else {
                Ok(receipt)
            }
        }
        Err(err) => Err(err),
    }
}
