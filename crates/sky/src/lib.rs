// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub mod admission;
pub mod apply_plan;
pub mod approval;
pub mod approval_apply;
mod archive_edit;
pub mod artifact_capture;
pub mod artifacts;
#[cfg(feature = "study-atomic-edits")]
pub mod atomic_edits;
pub mod b64;
pub mod backups;
pub mod builtin_check;
mod cancel_marker;
pub mod candidate_delivery;
pub mod checks;
#[doc(hidden)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod child_exit;
pub mod command;
pub mod command_spec;
pub mod container_engine;
mod container_input;
pub mod contract;
pub mod envelope;
pub mod file_state;
pub mod file_xattrs;
mod gltf_track;
pub mod http_body;
pub mod independent_review;
pub mod json;
pub mod live_log;
pub mod mcp_server;
pub mod model_client;
mod model_compute;
pub mod model_economy;
pub mod native_cli;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    path = "native_create_unsupported.rs"
)]
#[cfg_attr(target_os = "windows", path = "native_create_windows.rs")]
pub mod native_create;
pub mod reasoning_routing;
pub mod source_metadata;
mod telemetry;
pub mod tool_json_recovery;
pub mod usage;

mod execution_budget;
#[cfg_attr(target_os = "windows", path = "native_fs_windows.rs")]
pub mod native_fs;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    path = "native_mutation_unsupported.rs"
)]
#[cfg_attr(target_os = "windows", path = "native_mutation_windows.rs")]
pub mod native_mutation;
mod native_mutation_error;
pub mod native_stage_lock;
pub mod patch_text;
#[cfg_attr(target_os = "windows", path = "private_state_windows.rs")]
pub mod private_state;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    path = "private_tree_unsupported.rs"
)]
#[cfg_attr(target_os = "windows", path = "private_tree_windows.rs")]
pub mod private_tree;
pub mod review_checks;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    path = "review_clone_unsupported.rs"
)]
#[cfg_attr(target_os = "windows", path = "review_clone_windows.rs")]
pub mod review_clone;
pub mod revision;
pub mod sealed;
pub mod secutil;
pub mod session;
pub mod session_change;
pub mod sha256;
pub mod source_actions;
pub mod sse;
pub mod stream_turn;
pub mod tool_protocol;
pub mod tool_text;
#[cfg(windows)]
pub mod winffi;
pub mod worker_tools;
pub mod workspace;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_contract_roundtrip_and_validation() {
        let contract_json = r#"{
            "schema_version": 1,
            "task_id": "test-task-1",
            "goal": "Ensure valid execution",
            "inputs": ["Cargo.toml"],
            "scope": {
                "write": ["Cargo.toml"]
            }
        }"#;

        let parsed = contract::parse_contract(contract_json).expect("should parse valid contract");
        assert_eq!(parsed.schema_version, 1);
        assert_eq!(parsed.task_id, "test-task-1");
        assert_eq!(parsed.inputs, vec!["Cargo.toml"]);
        assert_eq!(parsed.write_scope, vec!["Cargo.toml"]);
    }
}
#[cfg(feature = "study-fused-verify")]
mod fused_verify;
#[cfg(target_os = "macos")]
mod guest_transport;
pub mod jev_client;
pub mod model_catalog;
pub mod model_cli_args;
pub mod model_cli_input;
pub mod model_cli_runtime;
mod model_completion;
pub mod model_guidance;
pub mod model_history;
mod model_interface;
pub mod model_loop;
mod model_names;
pub mod model_plan;
pub mod model_profile;
pub mod model_request;
pub mod model_resume_checkpoint;
pub mod model_review;
pub mod model_tool_result;
mod model_wire;
pub mod native_computer_cli;
pub mod native_computer_engine;
pub mod native_macos_computer;
mod native_preflight;
pub mod oci_probe;
pub mod oci_roles;
pub mod oci_vm;
pub mod one_turn;
pub mod plan_cli;
#[cfg_attr(not(target_os = "macos"), path = "runtime_setup_unsupported.rs")]
pub mod runtime_setup;
pub mod tool_call_id;
pub mod turn_gate;
pub mod ui_guard;
pub mod ui_host;
pub mod ui_host_cli;
pub mod ui_host_request;
pub mod ui_privacy;

mod search_read;

pub(crate) mod beta_runtime;
#[cfg(target_os = "linux")]
mod linux_posix;

pub mod parent_feedback;

#[cfg(all(test, target_os = "macos"))]
mod oci_command_tests;
