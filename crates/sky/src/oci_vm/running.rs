// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::initialized::OciInitSnapshot;
use super::spec::OciSpecSnapshot;

pub const OCI_RUNNING_BOUNDS: &str = "OCI_RUNNING_BOUNDS";
pub const INVALID_OCI_RUNNING: &str = "INVALID_OCI_RUNNING";

pub struct OciRunningSnapshot {
    prestart_stdout_digest: [u8; 32],
    running_stdout_digest: [u8; 32],
    spec_stdout_digest: [u8; 32],
    cid_bytes: [u8; 64],
    nonce_bytes: [u8; 32],
    image_stdout_digest: [u8; 32],
}

impl OciRunningSnapshot {
    pub fn execution_authority(&self) -> bool {
        false
    }

    pub fn same_boundary(&self, other: &Self) -> bool {
        self.prestart_stdout_digest == other.prestart_stdout_digest
            && self.running_stdout_digest == other.running_stdout_digest
            && self.spec_stdout_digest == other.spec_stdout_digest
            && self.cid_bytes == other.cid_bytes
            && self.nonce_bytes == other.nonce_bytes
            && self.image_stdout_digest == other.image_stdout_digest
    }
}

fn oci_running_validate_capture_metadata(capture: &crate::oci_probe::Capture) -> bool {
    if capture.status != crate::oci_probe::CaptureStatus::Completed {
        return false;
    }
    if capture.exit_code != Some(0) {
        return false;
    }
    if !capture.child_reaped || !capture.pipes_closed || !capture.output_complete {
        return false;
    }
    if capture.unreaped_child.is_some() {
        return false;
    }
    if capture.signals_before_reap != 0 || capture.signals_after_reap != 0 {
        return false;
    }
    if capture.scope_cleanup_verified {
        return false;
    }
    if !capture.stderr.is_empty() {
        return false;
    }
    if !capture.wall_seconds.is_finite()
        || capture.wall_seconds < 0.0
        || capture.wall_seconds > 10.0
    {
        return false;
    }
    true
}

fn oci_running_validate_started_at(val: &crate::json::JsonValue) -> bool {
    let Some(s) = val.as_str() else {
        return false;
    };
    let bytes = s.as_bytes();
    let len = bytes.len();
    if !(1..=64).contains(&len) {
        return false;
    }
    if s == "0001-01-01T00:00:00Z" {
        return false;
    }
    for &b in bytes {
        if !(0x20..=0x7e).contains(&b) {
            return false;
        }
    }
    true
}

fn oci_running_validate_cgroup_path(val: &crate::json::JsonValue) -> bool {
    let Some(s) = val.as_str() else {
        return false;
    };
    let bytes = s.as_bytes();
    let len = bytes.len();
    if !(2..=1024).contains(&len) {
        return false;
    }
    for &b in bytes {
        if !(0x20..=0x7e).contains(&b) || b == b'\\' {
            return false;
        }
    }
    if bytes[0] != b'/' {
        return false;
    }
    let mut seg_start = 1;
    while seg_start < len {
        let seg_end = match bytes[seg_start..].iter().position(|&b| b == b'/') {
            Some(pos) => seg_start + pos,
            None => len,
        };
        let seg = &bytes[seg_start..seg_end];
        if seg.is_empty() || seg == b"." || seg == b".." {
            return false;
        }
        seg_start = seg_end + 1;
    }
    bytes[len - 1] != b'/'
}

fn oci_running_validate_u32_range(val: &crate::json::JsonValue) -> bool {
    let Some(n) = val.as_u64() else {
        return false;
    };
    (1..=2147483647).contains(&n)
}

pub fn validate_running_container(
    initialized: &OciInitSnapshot,
    prestart: &crate::oci_probe::Capture,
    running: &crate::oci_probe::Capture,
    spec: &OciSpecSnapshot,
) -> Result<OciRunningSnapshot, &'static str> {
    let pre_stdout_len = prestart.stdout.len();
    let run_stdout_len = running.stdout.len();
    let pre_stderr_len = prestart.stderr.len();
    let run_stderr_len = running.stderr.len();

    if !(1..=65536).contains(&pre_stdout_len)
        || !(1..=65536).contains(&run_stdout_len)
        || pre_stderr_len > 65536
        || run_stderr_len > 65536
    {
        return Err(OCI_RUNNING_BOUNDS);
    }

    if !oci_running_validate_capture_metadata(prestart)
        || !oci_running_validate_capture_metadata(running)
    {
        return Err(INVALID_OCI_RUNNING);
    }

    let prestart_digest = crate::sha256::digest(&prestart.stdout);
    if prestart_digest != initialized.container_stdout_digest {
        return Err(INVALID_OCI_RUNNING);
    }
    if spec.stdout_digest != initialized.spec_stdout_digest
        || spec.cid_bytes != initialized.cid_bytes
        || spec.nonce_bytes != initialized.nonce_bytes
    {
        return Err(INVALID_OCI_RUNNING);
    }

    let prestart_str = match std::str::from_utf8(&prestart.stdout) {
        Ok(s) => s,
        Err(_) => return Err(INVALID_OCI_RUNNING),
    };
    let running_str = match std::str::from_utf8(&running.stdout) {
        Ok(s) => s,
        Err(_) => return Err(INVALID_OCI_RUNNING),
    };

    let prestart_json = match crate::json::parse(prestart_str) {
        Ok(v) => v,
        Err(_) => return Err(INVALID_OCI_RUNNING),
    };
    let running_json = match crate::json::parse(running_str) {
        Ok(v) => v,
        Err(_) => return Err(INVALID_OCI_RUNNING),
    };

    let (Some(pre_arr), Some(run_arr)) = (prestart_json.as_array(), running_json.as_array()) else {
        return Err(INVALID_OCI_RUNNING);
    };
    if pre_arr.len() != 1 || run_arr.len() != 1 {
        return Err(INVALID_OCI_RUNNING);
    }

    let (Some(pre_obj), Some(run_obj)) = (pre_arr[0].as_object(), run_arr[0].as_object()) else {
        return Err(INVALID_OCI_RUNNING);
    };
    let pre_klen = pre_obj.len();
    let run_klen = run_obj.len();
    if !(1..=128).contains(&pre_klen) || pre_klen != run_klen {
        return Err(INVALID_OCI_RUNNING);
    }

    let mut has_state = false;
    for (k, pre_v) in pre_obj.iter() {
        let k_str = k.as_str();
        if k_str == "State" {
            has_state = true;
        }
        let Some(run_v) = pre_arr[0]
            .get(k_str)
            .and_then(|_| run_obj.iter().find(|(rk, _)| rk == k).map(|(_, rv)| rv))
        else {
            return Err(INVALID_OCI_RUNNING);
        };
        if k_str != "State" && pre_v != run_v {
            return Err(INVALID_OCI_RUNNING);
        }
    }
    if !has_state {
        return Err(INVALID_OCI_RUNNING);
    }

    for (rk, _) in run_obj.iter() {
        if !pre_obj.iter().any(|(pk, _)| pk == rk) {
            return Err(INVALID_OCI_RUNNING);
        }
    }

    let pre_state = match pre_arr[0].get("State").and_then(|v| v.as_object()) {
        Some(o) => o,
        None => return Err(INVALID_OCI_RUNNING),
    };
    let run_state = match run_arr[0].get("State").and_then(|v| v.as_object()) {
        Some(o) => o,
        None => return Err(INVALID_OCI_RUNNING),
    };
    let pre_state_len = pre_state.len();
    let run_state_len = run_state.len();
    if !(1..=32).contains(&pre_state_len) || !(1..=32).contains(&run_state_len) {
        return Err(INVALID_OCI_RUNNING);
    }

    let pre_has_cgroup = pre_state.iter().any(|(k, _)| k == "CgroupPath");
    let expected_run_len = if pre_has_cgroup {
        pre_state_len
    } else {
        pre_state_len + 1
    };
    if run_state_len != expected_run_len {
        return Err(INVALID_OCI_RUNNING);
    }

    for (pk, _) in pre_state.iter() {
        if !run_state.iter().any(|(rk, _)| rk == pk) {
            return Err(INVALID_OCI_RUNNING);
        }
    }

    for (rk, _) in run_state.iter() {
        if rk == "CgroupPath" {
            continue;
        }
        if !pre_state.iter().any(|(pk, _)| pk == rk) {
            return Err(INVALID_OCI_RUNNING);
        }
    }

    for (pk, pv) in pre_state.iter() {
        let k = pk.as_str();
        if k == "Status"
            || k == "Running"
            || k == "Pid"
            || k == "ConmonPid"
            || k == "StartedAt"
            || k == "CgroupPath"
        {
            continue;
        }
        let Some((_, rv)) = run_state.iter().find(|(rk, _)| rk == pk) else {
            return Err(INVALID_OCI_RUNNING);
        };
        if pv != rv {
            return Err(INVALID_OCI_RUNNING);
        }
    }

    let run_state_val = &run_arr[0].get("State").unwrap();

    let Some(status) = run_state_val.get("Status").and_then(|v| v.as_str()) else {
        return Err(INVALID_OCI_RUNNING);
    };
    if status != "running" {
        return Err(INVALID_OCI_RUNNING);
    }

    let Some(running_flag) = run_state_val.get("Running").and_then(|v| v.as_bool()) else {
        return Err(INVALID_OCI_RUNNING);
    };
    if !running_flag {
        return Err(INVALID_OCI_RUNNING);
    }

    for &bool_key in &["Paused", "Restarting", "OOMKilled", "Dead"] {
        let Some(b) = run_state_val.get(bool_key).and_then(|v| v.as_bool()) else {
            return Err(INVALID_OCI_RUNNING);
        };
        if b {
            return Err(INVALID_OCI_RUNNING);
        }
    }

    let Some(exit_code) = run_state_val.get("ExitCode").and_then(|v| v.as_u64()) else {
        return Err(INVALID_OCI_RUNNING);
    };
    if exit_code != 0 {
        return Err(INVALID_OCI_RUNNING);
    }

    let Some(err_str) = run_state_val.get("Error").and_then(|v| v.as_str()) else {
        return Err(INVALID_OCI_RUNNING);
    };
    if !err_str.is_empty() {
        return Err(INVALID_OCI_RUNNING);
    }

    let Some(finished_at) = run_state_val.get("FinishedAt").and_then(|v| v.as_str()) else {
        return Err(INVALID_OCI_RUNNING);
    };
    if finished_at != "0001-01-01T00:00:00Z" {
        return Err(INVALID_OCI_RUNNING);
    }

    let (Some(pre_oci), Some(run_oci)) = (
        pre_arr[0].get("State").unwrap().get("OciVersion"),
        run_state_val.get("OciVersion"),
    ) else {
        return Err(INVALID_OCI_RUNNING);
    };
    if pre_oci != run_oci {
        return Err(INVALID_OCI_RUNNING);
    }

    let (Some(pid_val), Some(conmon_val)) =
        (run_state_val.get("Pid"), run_state_val.get("ConmonPid"))
    else {
        return Err(INVALID_OCI_RUNNING);
    };
    if !oci_running_validate_u32_range(pid_val) || !oci_running_validate_u32_range(conmon_val) {
        return Err(INVALID_OCI_RUNNING);
    }

    let Some(started_at_val) = run_state_val.get("StartedAt") else {
        return Err(INVALID_OCI_RUNNING);
    };
    if !oci_running_validate_started_at(started_at_val) {
        return Err(INVALID_OCI_RUNNING);
    }

    let Some(cgroup_val) = run_state_val.get("CgroupPath") else {
        return Err(INVALID_OCI_RUNNING);
    };
    if !oci_running_validate_cgroup_path(cgroup_val) {
        return Err(INVALID_OCI_RUNNING);
    }

    let running_digest = crate::sha256::digest(&running.stdout);

    Ok(OciRunningSnapshot {
        prestart_stdout_digest: prestart_digest,
        running_stdout_digest: running_digest,
        spec_stdout_digest: initialized.spec_stdout_digest,
        cid_bytes: initialized.cid_bytes,
        nonce_bytes: initialized.nonce_bytes,
        image_stdout_digest: initialized.image_stdout_digest,
    })
}
