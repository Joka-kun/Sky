// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::attach::{
    CANCELLED, NATIVE_ATTACH_BOUNDS, UNSUPPORTED_PLATFORM, check_argv_bounds, check_capture_bounds,
    check_context_bounds,
};
use super::capture::collect_child;
use super::cleanup::{INVALID_NATIVE_SCOPE, NativeCleanupCapture};
use super::initialization::{
    NativeCreatedTaskCapture, NativeInitializationRequest,
    native_created_task_collect_with_watchdog,
};
use super::scope::{
    NativeCreatedScopeBinding, NativeCreatedScopeRequest, native_created_scope_bind,
    native_created_scope_cleanup_collect,
};
use super::{Capture, GuestRole, guest_probe, podman_command};
#[cfg(target_os = "macos")]
use super::{
    attach::{INVALID_NATIVE_ATTACH, check_boot_uuid, check_capture_metadata},
    scope::compute_boundary_digest,
    valid_home,
};

pub(crate) struct NativeCreationIntent {
    pub(super) filename: String,
    pub(super) record: crate::native_fs::FileSnapshot,
    pub(super) boot_uuid: String,
    #[cfg(target_os = "macos")]
    boundary_digest: [u8; 32],
    pub(super) journal_path: std::path::PathBuf,
    #[cfg(target_os = "macos")]
    journal_dev: u64,
    #[cfg(target_os = "macos")]
    journal_inode: u64,
    pub(super) source_path: std::path::PathBuf,
    #[cfg(target_os = "macos")]
    source_dev: u64,
    #[cfg(target_os = "macos")]
    source_inode: u64,
}

pub(crate) fn native_creation_intent_write(
    journal: &crate::native_fs::Root,
    source: &crate::native_fs::Root,
    home: &std::path::Path,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    boot: &Capture,
) -> Result<NativeCreationIntent, &'static str> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (journal, source, home, context, argv, boot);
        Err(UNSUPPORTED_PLATFORM)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;

        if !cfg!(target_os = "macos") {
            return Err(UNSUPPORTED_PLATFORM);
        }

        let home_enc = home.as_os_str().as_encoded_bytes();
        if home_enc.is_empty() || home_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let journal_enc = journal.path.as_os_str().as_encoded_bytes();
        if journal_enc.is_empty() || journal_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let source_enc = source.path.as_os_str().as_encoded_bytes();
        if source_enc.is_empty() || source_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        check_context_bounds(context)?;
        check_argv_bounds(argv)?;
        check_capture_bounds(boot)?;

        if boot.stdout.len() > 37 {
            return Err(INVALID_NATIVE_ATTACH);
        }
        check_capture_metadata(boot)?;
        check_boot_uuid(&boot.stdout)?;

        let valid_exe = match argv[0] {
            "/usr/local/cargo/bin/cargo" | "/usr/local/cargo/bin/rustc" => {
                context.image.starts_with("docker.io/library/rust@sha256:")
            }
            "/usr/local/bin/python3" => context
                .image
                .starts_with("docker.io/library/python@sha256:"),
            "/usr/local/bin/node" => context.image.starts_with("docker.io/library/node@sha256:"),
            _ => false,
        };
        if !valid_exe {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if !valid_home(home) {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let _plan =
            crate::oci_roles::plan_with_budget(context, crate::oci_roles::Role::Create { argv })?;

        crate::private_state::validate_lexical_path(&journal.path)
            .map_err(|_| INVALID_NATIVE_SCOPE)?;
        crate::private_state::validate_lexical_path(&source.path)
            .map_err(|_| INVALID_NATIVE_SCOPE)?;

        let host_stage_path = std::path::Path::new(context.host_stage);

        if journal.path.starts_with(&source.path) || source.path.starts_with(&journal.path) {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if journal.path.starts_with(host_stage_path) || host_stage_path.starts_with(&journal.path) {
            return Err(INVALID_NATIVE_SCOPE);
        }

        source
            .verify_visible_root()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;
        journal
            .verify_visible_root()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        let journal_file = std::fs::File::from(
            journal
                .fd
                .try_clone()
                .map_err(|_| "NATIVE_CREATION_INTENT_IO")?,
        );
        let m = journal_file
            .metadata()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        if !m.is_dir() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m.dev() != journal.dev || m.ino() != journal.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m.uid() != context.host_uid || m.gid() != context.host_gid {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if (m.mode() & 0o7777) != 0o700 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        source
            .verify_visible_root()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        let boundary_digest = compute_boundary_digest(home, context, argv)?;

        let mut boundary_hex = String::with_capacity(64);
        for b in boundary_digest {
            use std::fmt::Write;
            let _ = write!(&mut boundary_hex, "{:02x}", b);
        }

        let boot_uuid_bytes = boot.stdout.get(..36).ok_or(INVALID_NATIVE_ATTACH)?;
        let boot_uuid = std::str::from_utf8(boot_uuid_bytes)
            .map_err(|_| INVALID_NATIVE_ATTACH)?
            .to_ascii_lowercase();

        let filename = format!("intent-{}.json", context.nonce);

        let home_str = home.to_str().ok_or(INVALID_NATIVE_SCOPE)?;
        let journal_root_str = journal.path.to_str().ok_or(INVALID_NATIVE_SCOPE)?;
        let source_root_str = source.path.to_str().ok_or(INVALID_NATIVE_SCOPE)?;
        let container_name = format!("sky-m3b-native-{}", context.nonce);

        let mut argv_elements = Vec::with_capacity(argv.len());
        for &arg in argv {
            argv_elements.push(crate::json::JsonValue::String(arg.to_string()));
        }

        let context_obj = vec![
            (
                "podman".to_string(),
                crate::json::JsonValue::String(context.podman.to_string()),
            ),
            (
                "machine".to_string(),
                crate::json::JsonValue::String(context.machine.to_string()),
            ),
            (
                "connection".to_string(),
                crate::json::JsonValue::String(context.connection.to_string()),
            ),
            (
                "image".to_string(),
                crate::json::JsonValue::String(context.image.to_string()),
            ),
            (
                "platform_digest".to_string(),
                crate::json::JsonValue::String(context.platform_digest.to_string()),
            ),
            (
                "host_stage".to_string(),
                crate::json::JsonValue::String(context.host_stage.to_string()),
            ),
            (
                "configured_stage".to_string(),
                crate::json::JsonValue::String(context.configured_stage.to_string()),
            ),
            (
                "canonical_stage".to_string(),
                crate::json::JsonValue::String(context.canonical_stage.to_string()),
            ),
            (
                "share_tag".to_string(),
                crate::json::JsonValue::String(context.share_tag.to_string()),
            ),
            (
                "nonce".to_string(),
                crate::json::JsonValue::String(context.nonce.to_string()),
            ),
            (
                "contract_digest".to_string(),
                crate::json::JsonValue::String(context.contract_digest.to_string()),
            ),
            (
                "revision".to_string(),
                crate::json::JsonValue::String(context.revision.to_string()),
            ),
            (
                "check_id".to_string(),
                crate::json::JsonValue::String(context.check_id.to_string()),
            ),
            (
                "host_uid".to_string(),
                crate::json::JsonValue::Number(context.host_uid.to_string()),
            ),
            (
                "host_gid".to_string(),
                crate::json::JsonValue::Number(context.host_gid.to_string()),
            ),
            (
                "guest_uid".to_string(),
                crate::json::JsonValue::Number(context.guest_uid.to_string()),
            ),
            (
                "guest_gid".to_string(),
                crate::json::JsonValue::Number(context.guest_gid.to_string()),
            ),
            (
                "container_gid".to_string(),
                crate::json::JsonValue::Number(context.container_gid.to_string()),
            ),
            (
                "timeout_seconds".to_string(),
                crate::json::JsonValue::Number(context.timeout_seconds.to_string()),
            ),
        ];

        let root_obj = vec![
            (
                "version".to_string(),
                crate::json::JsonValue::Number("1".to_string()),
            ),
            (
                "state".to_string(),
                crate::json::JsonValue::String("intent".to_string()),
            ),
            (
                "owner".to_string(),
                crate::json::JsonValue::String("sky-native-v1".to_string()),
            ),
            (
                "nonce".to_string(),
                crate::json::JsonValue::String(context.nonce.to_string()),
            ),
            (
                "machine".to_string(),
                crate::json::JsonValue::String(context.machine.to_string()),
            ),
            (
                "connection".to_string(),
                crate::json::JsonValue::String(context.connection.to_string()),
            ),
            (
                "home".to_string(),
                crate::json::JsonValue::String(home_str.to_string()),
            ),
            (
                "container_name".to_string(),
                crate::json::JsonValue::String(container_name),
            ),
            (
                "boundary_digest".to_string(),
                crate::json::JsonValue::String(boundary_hex),
            ),
            (
                "boot_uuid".to_string(),
                crate::json::JsonValue::String(boot_uuid.clone()),
            ),
            (
                "journal_root".to_string(),
                crate::json::JsonValue::String(journal_root_str.to_string()),
            ),
            (
                "journal_dev".to_string(),
                crate::json::JsonValue::Number(journal.dev.to_string()),
            ),
            (
                "journal_inode".to_string(),
                crate::json::JsonValue::Number(journal.inode.to_string()),
            ),
            (
                "source_root".to_string(),
                crate::json::JsonValue::String(source_root_str.to_string()),
            ),
            (
                "source_dev".to_string(),
                crate::json::JsonValue::Number(source.dev.to_string()),
            ),
            (
                "source_inode".to_string(),
                crate::json::JsonValue::Number(source.inode.to_string()),
            ),
            (
                "argv".to_string(),
                crate::json::JsonValue::Array(argv_elements),
            ),
            (
                "context".to_string(),
                crate::json::JsonValue::Object(context_obj),
            ),
        ];

        let payload_str = crate::json::stringify(&crate::json::JsonValue::Object(root_obj));
        let payload = payload_str.as_bytes();
        if payload.len() > 65536 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        journal
            .verify_visible_root()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;
        source
            .verify_visible_root()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        let record = journal
            .create(&filename, payload, 0o600)
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        journal_file
            .sync_all()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        source
            .verify_visible_root()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;
        journal
            .verify_visible_root()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        let m_after = journal_file
            .metadata()
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;
        if !m_after.is_dir() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m_after.dev() != journal.dev || m_after.ino() != journal.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m_after.uid() != context.host_uid || m_after.gid() != context.host_gid {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if (m_after.mode() & 0o7777) != 0o700 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let read_opt = journal
            .read(&filename, 65536)
            .map_err(|_| "NATIVE_CREATION_INTENT_IO")?;

        let read_record = match read_opt {
            Some(r) => r,
            None => return Err("NATIVE_CREATION_INTENT_IO"),
        };

        if read_record != record {
            return Err("NATIVE_CREATION_INTENT_IO");
        }
        if read_record.bytes != payload {
            return Err("NATIVE_CREATION_INTENT_IO");
        }
        if read_record.mode != 0o600 {
            return Err("NATIVE_CREATION_INTENT_IO");
        }

        Ok(NativeCreationIntent {
            filename,
            record,
            boot_uuid,
            boundary_digest,
            journal_path: journal.path.clone(),
            journal_dev: journal.dev,
            journal_inode: journal.inode,
            source_path: source.path.clone(),
            source_dev: source.dev,
            source_inode: source.inode,
        })
    }
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

static NATIVE_CREATION_CLAIM_IO: &str = "NATIVE_CREATION_CLAIM_IO";

pub(crate) struct NativeCreationAttempt {
    pub(super) filename: String,
    pub(super) record: crate::native_fs::FileSnapshot,
    boundary_digest: [u8; 32],
    pub(super) boot_uuid: String,
    pub(super) intent_sha256: String,
    pub(super) journal_path: std::path::PathBuf,
    journal_dev: u64,
    journal_inode: u64,
    pub(super) source_path: std::path::PathBuf,
    source_dev: u64,
    source_inode: u64,
}

#[derive(Clone, Copy)]
pub(super) struct CreationRoots<'a> {
    pub(super) journal: &'a crate::native_fs::Root,
    pub(super) source: &'a crate::native_fs::Root,
    pub(super) home: &'a std::path::Path,
}

fn validate_creation_inputs(
    roots: CreationRoots<'_>,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    boot: &Capture,
    intent: &NativeCreationIntent,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<([u8; 32], String, String), &'static str> {
    let CreationRoots {
        journal,
        source,
        home,
    } = roots;
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (journal, source, home, context, argv, boot, intent, cancel);
        Err(UNSUPPORTED_PLATFORM)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;

        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CANCELLED);
        }

        if !cfg!(target_os = "macos") {
            return Err(UNSUPPORTED_PLATFORM);
        }

        let home_enc = home.as_os_str().as_encoded_bytes();
        if home_enc.is_empty() || home_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let journal_enc = journal.path.as_os_str().as_encoded_bytes();
        if journal_enc.is_empty() || journal_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let source_enc = source.path.as_os_str().as_encoded_bytes();
        if source_enc.is_empty() || source_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let intent_fn_bytes = intent.filename.as_bytes();
        if intent_fn_bytes.is_empty() || intent_fn_bytes.len() > 256 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let intent_jp_enc = intent.journal_path.as_os_str().as_encoded_bytes();
        if intent_jp_enc.is_empty() || intent_jp_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let intent_sp_enc = intent.source_path.as_os_str().as_encoded_bytes();
        if intent_sp_enc.is_empty() || intent_sp_enc.len() > 4096 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let intent_boot_bytes = intent.boot_uuid.as_bytes();
        if intent_boot_bytes.len() != 36 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        if intent.record.bytes.is_empty() || intent.record.bytes.len() > 65536 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        if intent.record.sha256.len() != 64 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        for &b in intent.record.sha256.as_bytes() {
            if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
                return Err(INVALID_NATIVE_SCOPE);
            }
        }

        let computed_intent_sha = crate::sha256::digest(&intent.record.bytes);
        let mut computed_intent_hex = String::with_capacity(64);
        for b in computed_intent_sha {
            use std::fmt::Write;
            let _ = write!(&mut computed_intent_hex, "{:02x}", b);
        }
        if computed_intent_hex != intent.record.sha256 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if boot.stdout.len() > 37 {
            return Err(INVALID_NATIVE_ATTACH);
        }
        check_capture_metadata(boot)?;
        check_boot_uuid(&boot.stdout)?;

        let valid_exe = match argv[0] {
            "/usr/local/cargo/bin/cargo" | "/usr/local/cargo/bin/rustc" => {
                context.image.starts_with("docker.io/library/rust@sha256:")
            }
            "/usr/local/bin/python3" => context
                .image
                .starts_with("docker.io/library/python@sha256:"),
            "/usr/local/bin/node" => context.image.starts_with("docker.io/library/node@sha256:"),
            _ => false,
        };
        if !valid_exe {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if !valid_home(home) {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let _plan =
            crate::oci_roles::plan_with_budget(context, crate::oci_roles::Role::Create { argv })?;

        let expected_intent_fn = format!("intent-{}.json", context.nonce);
        if intent.filename != expected_intent_fn {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if intent.record.mode != 0o600 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let boundary_digest = compute_boundary_digest(home, context, argv)?;
        if boundary_digest != intent.boundary_digest {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let boot_uuid_bytes = boot.stdout.get(..36).ok_or(INVALID_NATIVE_ATTACH)?;
        let boot_uuid = std::str::from_utf8(boot_uuid_bytes)
            .map_err(|_| INVALID_NATIVE_ATTACH)?
            .to_ascii_lowercase();

        if boot_uuid != intent.boot_uuid {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if journal.path != intent.journal_path
            || journal.dev != intent.journal_dev
            || journal.inode != intent.journal_inode
            || source.path != intent.source_path
            || source.dev != intent.source_dev
            || source.inode != intent.source_inode
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        crate::private_state::validate_lexical_path(&journal.path)
            .map_err(|_| INVALID_NATIVE_SCOPE)?;
        crate::private_state::validate_lexical_path(&source.path)
            .map_err(|_| INVALID_NATIVE_SCOPE)?;

        let host_stage_path = std::path::Path::new(context.host_stage);
        if journal.path.starts_with(&source.path) || source.path.starts_with(&journal.path) {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if journal.path.starts_with(host_stage_path) || host_stage_path.starts_with(&journal.path) {
            return Err(INVALID_NATIVE_SCOPE);
        }

        source
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        journal
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        let journal_file = std::fs::File::from(
            journal
                .fd
                .try_clone()
                .map_err(|_| NATIVE_CREATION_CLAIM_IO)?,
        );
        let m = journal_file
            .metadata()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        if !m.is_dir() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m.dev() != journal.dev || m.ino() != journal.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m.uid() != context.host_uid || m.gid() != context.host_gid {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if (m.mode() & 0o7777) != 0o700 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let read_opt = journal
            .read(&intent.filename, 65536)
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        let read_record = match read_opt {
            Some(r) => r,
            None => return Err(NATIVE_CREATION_CLAIM_IO),
        };

        if read_record != intent.record {
            return Err(NATIVE_CREATION_CLAIM_IO);
        }

        source
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        journal
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        let m_after = journal_file
            .metadata()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        if !m_after.is_dir() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m_after.dev() != journal.dev || m_after.ino() != journal.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m_after.uid() != context.host_uid || m_after.gid() != context.host_gid {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if (m_after.mode() & 0o7777) != 0o700 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        Ok((boundary_digest, boot_uuid, intent.record.sha256.clone()))
    }
}

fn check_pinned_permissions_clean(
    journal: &crate::native_fs::Root,
    source: &crate::native_fs::Root,
    context: &crate::oci_roles::Context<'_>,
    intent: &NativeCreationIntent,
) -> Result<(), &'static str> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (journal, source, context, intent);
        Err(UNSUPPORTED_PLATFORM)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;

        source
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        journal
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        let journal_file = std::fs::File::from(
            journal
                .fd
                .try_clone()
                .map_err(|_| NATIVE_CREATION_CLAIM_IO)?,
        );
        let m = journal_file
            .metadata()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        if !m.is_dir() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m.dev() != journal.dev || m.ino() != journal.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m.uid() != context.host_uid || m.gid() != context.host_gid {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if (m.mode() & 0o7777) != 0o700 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let intent_read = journal
            .read(&intent.filename, 65536)
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        let intent_snapshot = match intent_read {
            Some(r) => r,
            None => return Err(NATIVE_CREATION_CLAIM_IO),
        };
        if intent_snapshot != intent.record {
            return Err(NATIVE_CREATION_CLAIM_IO);
        }

        source
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        journal
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        let m_final = journal_file
            .metadata()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        if !m_final.is_dir() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m_final.dev() != journal.dev || m_final.ino() != journal.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if m_final.uid() != context.host_uid || m_final.gid() != context.host_gid {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if (m_final.mode() & 0o7777) != 0o700 {
            return Err(INVALID_NATIVE_SCOPE);
        }

        Ok(())
    }
}

pub(super) fn native_creation_attempt_claim(
    roots: CreationRoots<'_>,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    boot: &Capture,
    intent: &NativeCreationIntent,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<NativeCreationAttempt, &'static str> {
    let CreationRoots {
        journal, source, ..
    } = roots;
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (journal, source, context, argv, boot, intent, cancel);
        Err(UNSUPPORTED_PLATFORM)
    }
    #[cfg(target_os = "macos")]
    {
        check_context_bounds(context)?;
        check_argv_bounds(argv)?;
        check_capture_bounds(boot)?;

        let (boundary_digest, boot_uuid, intent_sha256) =
            validate_creation_inputs(roots, context, argv, boot, intent, cancel)?;

        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CANCELLED);
        }

        let mut boundary_hex = String::with_capacity(64);
        for b in boundary_digest {
            use std::fmt::Write;
            let _ = write!(&mut boundary_hex, "{:02x}", b);
        }

        let attempt_filename = format!("attempt-{}.json", context.nonce);

        let attempt_obj = vec![
            (
                "version".to_string(),
                crate::json::JsonValue::Number("1".to_string()),
            ),
            (
                "state".to_string(),
                crate::json::JsonValue::String("attempt".to_string()),
            ),
            (
                "owner".to_string(),
                crate::json::JsonValue::String("sky-native-v1".to_string()),
            ),
            (
                "nonce".to_string(),
                crate::json::JsonValue::String(context.nonce.to_string()),
            ),
            (
                "intent".to_string(),
                crate::json::JsonValue::String(intent.filename.to_string()),
            ),
            (
                "intent_sha256".to_string(),
                crate::json::JsonValue::String(intent_sha256.clone()),
            ),
            (
                "boundary_digest".to_string(),
                crate::json::JsonValue::String(boundary_hex),
            ),
            (
                "boot_uuid".to_string(),
                crate::json::JsonValue::String(boot_uuid.clone()),
            ),
        ];

        let payload_str = crate::json::stringify(&crate::json::JsonValue::Object(attempt_obj));
        let payload = payload_str.as_bytes();
        if payload.len() > 65536 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        journal
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        source
            .verify_visible_root()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CANCELLED);
        }

        let record = journal
            .create(&attempt_filename, payload, 0o600)
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        let journal_file = std::fs::File::from(
            journal
                .fd
                .try_clone()
                .map_err(|_| NATIVE_CREATION_CLAIM_IO)?,
        );
        journal_file
            .sync_all()
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;

        check_pinned_permissions_clean(journal, source, context, intent)?;

        let attempt_read_opt = journal
            .read(&attempt_filename, 65536)
            .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
        let attempt_read = match attempt_read_opt {
            Some(r) => r,
            None => return Err(NATIVE_CREATION_CLAIM_IO),
        };

        if attempt_read != record {
            return Err(NATIVE_CREATION_CLAIM_IO);
        }
        if attempt_read.bytes != payload {
            return Err(NATIVE_CREATION_CLAIM_IO);
        }
        if attempt_read.mode != 0o600 {
            return Err(NATIVE_CREATION_CLAIM_IO);
        }

        Ok(NativeCreationAttempt {
            filename: attempt_filename,
            record,
            boundary_digest,
            boot_uuid,
            intent_sha256,
            journal_path: journal.path.clone(),
            journal_dev: journal.dev,
            journal_inode: journal.inode,
            source_path: source.path.clone(),
            source_dev: source.dev,
            source_inode: source.inode,
        })
    }
}

pub(super) fn native_creation_attempt_verify(
    roots: CreationRoots<'_>,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    boot: &Capture,
    intent: &NativeCreationIntent,
    attempt: &NativeCreationAttempt,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(), &'static str> {
    let CreationRoots {
        journal, source, ..
    } = roots;
    check_context_bounds(context)?;
    check_argv_bounds(argv)?;
    check_capture_bounds(boot)?;

    let att_fn_bytes = attempt.filename.as_bytes();
    if att_fn_bytes.is_empty() || att_fn_bytes.len() > 256 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let att_jp_enc = attempt.journal_path.as_os_str().as_encoded_bytes();
    if att_jp_enc.is_empty() || att_jp_enc.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let att_sp_enc = attempt.source_path.as_os_str().as_encoded_bytes();
    if att_sp_enc.is_empty() || att_sp_enc.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let att_boot_bytes = attempt.boot_uuid.as_bytes();
    if att_boot_bytes.len() != 36 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if attempt.intent_sha256.len() != 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if attempt.record.bytes.is_empty() || attempt.record.bytes.len() > 65536 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if attempt.record.sha256.len() != 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if attempt.record.mode != 0o600 {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let expected_attempt_fn = format!("attempt-{}.json", context.nonce);
    if attempt.filename != expected_attempt_fn {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let (boundary_digest, boot_uuid, intent_sha256) =
        validate_creation_inputs(roots, context, argv, boot, intent, cancel)?;

    if attempt.boundary_digest != boundary_digest {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if attempt.boot_uuid != boot_uuid {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if attempt.intent_sha256 != intent_sha256 {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if attempt.journal_path != journal.path
        || attempt.journal_dev != journal.dev
        || attempt.journal_inode != journal.inode
        || attempt.source_path != source.path
        || attempt.source_dev != source.dev
        || attempt.source_inode != source.inode
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let actual_attempt_read_opt = journal
        .read(&attempt.filename, 65536)
        .map_err(|_| NATIVE_CREATION_CLAIM_IO)?;
    let actual_attempt_read = match actual_attempt_read_opt {
        Some(r) => r,
        None => return Err(NATIVE_CREATION_CLAIM_IO),
    };

    if actual_attempt_read != attempt.record {
        return Err(NATIVE_CREATION_CLAIM_IO);
    }
    if actual_attempt_read.mode != 0o600 {
        return Err(NATIVE_CREATION_CLAIM_IO);
    }

    check_pinned_permissions_clean(journal, source, context, intent)?;

    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }

    Ok(())
}

// Sky by NEXCORE · Created by Teo; Copyright (c) 2026 Teo; SPDX-License-Identifier: MPL-2.0.

pub(crate) struct NativeCreationRequest<'a> {
    pub(crate) journal: &'a crate::native_fs::Root,
    pub(crate) source: &'a crate::native_fs::Root,
    pub(crate) home: &'a std::path::Path,
    pub(crate) context: &'a crate::oci_roles::Context<'a>,
    pub(crate) argv: &'a [&'a str],
    pub(crate) boot: &'a Capture,
    pub(crate) intent: &'a NativeCreationIntent,
    pub(crate) stored: &'a crate::oci_vm::StoredSnapshot,
    pub(crate) connected: &'a crate::oci_vm::ConnectedSnapshot,
    pub(crate) host: &'a crate::oci_vm::HostSnapshot,
    pub(crate) cancel: &'a std::sync::atomic::AtomicBool,
}

pub(crate) struct NativeCreationCapture {
    pub(crate) fresh_host: crate::oci_vm::HostSnapshot,
    pub(crate) attempt: NativeCreationAttempt,
    pub(crate) boot_capture: Option<Capture>,
    pub(crate) create_capture: Option<Capture>,
    pub(crate) scope: Option<NativeCreatedScopeBinding>,
    pub(crate) error: Option<&'static str>,
}

fn execute_fixed_create(
    argv: &[String],
    home: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Capture, &'static str> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }

    let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let mut cmd = podman_command(home, &args, cancel)?;
    cmd.env_clear();
    cmd.env("HOME", home.as_os_str());
    cmd.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    cmd.env("LANG", "C");
    cmd.current_dir(home);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return Err("SPAWN_FAILED"),
    };

    Ok(collect_child(
        child,
        std::time::Duration::from_secs(8),
        cancel,
    ))
}

pub(crate) fn native_creation_collect(
    request: &NativeCreationRequest<'_>,
    attempt: NativeCreationAttempt,
) -> Result<NativeCreationCapture, &'static str> {
    let start_time = std::time::Instant::now();
    let total_budget = std::time::Duration::from_secs(20);

    let check_reserve = |req_ms: u64| -> bool {
        let elapsed = std::time::Instant::now().checked_duration_since(start_time);
        match elapsed {
            Some(d) => match total_budget.checked_sub(d) {
                Some(rem) => rem >= std::time::Duration::from_millis(req_ms),
                None => false,
            },
            None => false,
        }
    };

    native_creation_attempt_verify(
        CreationRoots {
            journal: request.journal,
            source: request.source,
            home: request.home,
        },
        request.context,
        request.argv,
        request.boot,
        request.intent,
        &attempt,
        request.cancel,
    )?;

    let plan = crate::oci_roles::plan_with_budget(
        request.context,
        crate::oci_roles::Role::Create { argv: request.argv },
    )?;

    if plan.role() != "create" || plan.execution_authority() {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let plan_argv = plan.argv();
    if plan_argv.is_empty() || plan_argv[0] != "/opt/homebrew/bin/podman" {
        return Err(INVALID_NATIVE_SCOPE);
    }

    request.stored.verify_current()?;
    request.connected.verify_current()?;
    request.host.verify_current()?;

    let expected = crate::oci_vm::HostExpected {
        host_stage: std::path::Path::new(request.context.host_stage),
        share_tag: request.context.share_tag,
        host_uid: request.context.host_uid,
        host_gid: request.context.host_gid,
    };

    let fresh_host = crate::oci_vm::read_host_constraints(request.home, &expected)?;

    fresh_host.verify_current()?;
    request.stored.verify_current()?;
    request.connected.verify_current()?;
    request.host.verify_current()?;

    native_creation_attempt_verify(
        CreationRoots {
            journal: request.journal,
            source: request.source,
            home: request.home,
        },
        request.context,
        request.argv,
        request.boot,
        request.intent,
        &attempt,
        request.cancel,
    )?;

    fresh_host.verify_current()?;
    request.stored.verify_current()?;
    request.connected.verify_current()?;
    request.host.verify_current()?;

    if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }

    if !check_reserve(17500) {
        return Err("TIMEOUT");
    }

    let mut result = NativeCreationCapture {
        fresh_host,
        attempt,
        boot_capture: None,
        create_capture: None,
        scope: None,
        error: None,
    };

    let boot_res = guest_probe(request.home, GuestRole::BootId, request.cancel);
    let current_boot = match boot_res {
        Ok(cap) => {
            result.boot_capture = Some(cap);
            match result.boot_capture.as_ref() {
                Some(c) => c,
                None => {
                    result.error = Some("INTERNAL_ERROR");
                    return Ok(result);
                }
            }
        }
        Err(err_msg) => {
            result.error = Some(err_msg);
            return Ok(result);
        }
    };

    if !check_reserve(1000) {
        result.error = Some("TIMEOUT");
        return Ok(result);
    }

    if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
        result.error = Some(CANCELLED);
        return Ok(result);
    }

    if let Err(err_msg) = native_creation_attempt_verify(
        CreationRoots {
            journal: request.journal,
            source: request.source,
            home: request.home,
        },
        request.context,
        request.argv,
        current_boot,
        request.intent,
        &result.attempt,
        request.cancel,
    ) {
        result.error = Some(err_msg);
        return Ok(result);
    }

    if let Err(err_msg) = result.fresh_host.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.stored.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.connected.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.host.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }

    if let Err(err_msg) = native_creation_attempt_verify(
        CreationRoots {
            journal: request.journal,
            source: request.source,
            home: request.home,
        },
        request.context,
        request.argv,
        current_boot,
        request.intent,
        &result.attempt,
        request.cancel,
    ) {
        result.error = Some(err_msg);
        return Ok(result);
    }

    if let Err(err_msg) = result.fresh_host.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.stored.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.connected.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.host.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }

    if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
        result.error = Some(CANCELLED);
        return Ok(result);
    }

    if !check_reserve(9250) {
        result.error = Some("TIMEOUT");
        return Ok(result);
    }

    let create_res = execute_fixed_create(plan_argv, request.home, request.cancel);
    let current_create = match create_res {
        Ok(cap) => {
            result.create_capture = Some(cap);
            match result.create_capture.as_ref() {
                Some(c) => c,
                None => {
                    result.error = Some("INTERNAL_ERROR");
                    return Ok(result);
                }
            }
        }
        Err(err_msg) => {
            result.error = Some(err_msg);
            return Ok(result);
        }
    };

    if !check_reserve(1000) {
        result.error = Some("TIMEOUT");
        return Ok(result);
    }

    if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
        result.error = Some(CANCELLED);
        return Ok(result);
    }

    let scope_req = NativeCreatedScopeRequest {
        home: request.home,
        context: request.context,
        argv: request.argv,
        create_capture: current_create,
        boot_capture: current_boot,
        stored: request.stored,
        connected: request.connected,
        host: request.host,
    };

    let bind_res = native_created_scope_bind(&scope_req, &result.fresh_host);
    match bind_res {
        Ok(b) => {
            result.scope = Some(b);
        }
        Err(err_msg) => {
            result.error = Some(err_msg);
            return Ok(result);
        }
    }

    if let Err(err_msg) = native_creation_attempt_verify(
        CreationRoots {
            journal: request.journal,
            source: request.source,
            home: request.home,
        },
        request.context,
        request.argv,
        current_boot,
        request.intent,
        &result.attempt,
        request.cancel,
    ) {
        result.error = Some(err_msg);
        return Ok(result);
    }

    if let Err(err_msg) = result.fresh_host.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.stored.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.connected.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }
    if let Err(err_msg) = request.host.verify_current() {
        result.error = Some(err_msg);
        return Ok(result);
    }

    if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
        result.error = Some(CANCELLED);
        return Ok(result);
    }

    if !check_reserve(1000) {
        result.error = Some("TIMEOUT");
        return Ok(result);
    }

    result.error = None;
    Ok(result)
}

// Sky by NEXCORE · Created by Teo; Copyright (c) 2026 Teo; SPDX-License-Identifier: MPL-2.0.

pub(crate) struct NativeCreationTaskCapture {
    pub(crate) creation: NativeCreationCapture,
    pub(crate) task: Option<NativeCreatedTaskCapture>,
    pub(crate) recovered_scope: Option<NativeCreatedScopeBinding>,
    pub(crate) safety_cleanup: Option<NativeCleanupCapture>,
    pub(crate) scope_error: Option<&'static str>,
    pub(crate) task_error: Option<&'static str>,
    pub(crate) safety_cleanup_error: Option<&'static str>,
}

pub(super) fn validate_task_bounds(
    timeout_seconds: u64,
    seccomp_digest: &str,
    attach_budget: std::time::Duration,
) -> Result<(), &'static str> {
    if !(40..=3600).contains(&timeout_seconds) {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let digest_bytes = seccomp_digest.as_bytes();
    if digest_bytes.len() != 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let mut idx = 0;
    while idx < 64 {
        let b = digest_bytes[idx];
        if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        idx += 1;
    }
    if attach_budget.subsec_nanos() != 0 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let attach_secs = attach_budget.as_secs();
    if !(35..=3595).contains(&attach_secs) {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if attach_secs > timeout_seconds - 5 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    Ok(())
}

pub(crate) fn native_creation_task_collect(
    request: &NativeCreationRequest<'_>,
    attempt: NativeCreationAttempt,
    seccomp_digest: &str,
    attach_budget: std::time::Duration,
) -> Result<NativeCreationTaskCapture, &'static str> {
    validate_task_bounds(
        request.context.timeout_seconds,
        seccomp_digest,
        attach_budget,
    )?;

    let creation_capture = native_creation_collect(request, attempt)?;

    let mut result = NativeCreationTaskCapture {
        creation: creation_capture,
        task: None,
        recovered_scope: None,
        safety_cleanup: None,
        scope_error: None,
        task_error: None,
        safety_cleanup_error: None,
    };

    if result.creation.error.is_none() && result.creation.scope.is_some() {
        let current_boot = match result.creation.boot_capture.as_ref() {
            Some(b) => b,
            None => {
                result.task_error = Some(INVALID_NATIVE_SCOPE);
                return Ok(result);
            }
        };
        let current_create = match result.creation.create_capture.as_ref() {
            Some(c) => c,
            None => {
                result.task_error = Some(INVALID_NATIVE_SCOPE);
                return Ok(result);
            }
        };
        let actual_scope = match result.creation.scope.as_ref() {
            Some(s) => s,
            None => {
                result.task_error = Some(INVALID_NATIVE_SCOPE);
                return Ok(result);
            }
        };

        let scope_req = NativeCreatedScopeRequest {
            home: request.home,
            context: request.context,
            argv: request.argv,
            create_capture: current_create,
            boot_capture: current_boot,
            stored: request.stored,
            connected: request.connected,
            host: request.host,
        };

        let init_req = NativeInitializationRequest {
            created: &scope_req,
            scope: actual_scope,
            seccomp_digest,
            cancel: request.cancel,
        };

        let task_res = native_created_task_collect_with_watchdog(&init_req, attach_budget);
        match task_res {
            Ok(task_capture) => {
                result.task = Some(task_capture);
                let task_ref = match result.task.as_ref() {
                    Some(t) => t,
                    None => return Ok(result),
                };
                if let Some(err) = task_ref.initialization_error {
                    result.task_error = Some(err);
                } else if let Some(err) = task_ref.attach_error {
                    result.task_error = Some(err);
                } else if let Some(err) = task_ref.cleanup_error {
                    result.task_error = Some(err);
                }
                return Ok(result);
            }
            Err(err) => {
                result.task_error = Some(err);
            }
        }
    }

    let current_boot = match result.creation.boot_capture.as_ref() {
        Some(b) => b,
        None => {
            result.scope_error = Some(INVALID_NATIVE_SCOPE);
            return Ok(result);
        }
    };
    let current_create = match result.creation.create_capture.as_ref() {
        Some(c) => c,
        None => {
            result.scope_error = Some(INVALID_NATIVE_SCOPE);
            return Ok(result);
        }
    };

    let scope_req = NativeCreatedScopeRequest {
        home: request.home,
        context: request.context,
        argv: request.argv,
        create_capture: current_create,
        boot_capture: current_boot,
        stored: request.stored,
        connected: request.connected,
        host: request.host,
    };

    if result.creation.scope.is_none() {
        let bind_res = native_created_scope_bind(&scope_req, &result.creation.fresh_host);
        match bind_res {
            Ok(bound_scope) => {
                result.recovered_scope = Some(bound_scope);
            }
            Err(err) => {
                result.scope_error = Some(err);
                return Ok(result);
            }
        }
    }

    let cleanup_scope = match result.creation.scope.as_ref() {
        Some(s) => s,
        None => match result.recovered_scope.as_ref() {
            Some(s) => s,
            None => {
                result.scope_error = Some(INVALID_NATIVE_SCOPE);
                return Ok(result);
            }
        },
    };

    let cleanup_res = native_created_scope_cleanup_collect(&scope_req, cleanup_scope);
    match cleanup_res {
        Ok(cleanup_capture) => {
            result.safety_cleanup = Some(cleanup_capture);
            if let Some(retained_cleanup) = result.safety_cleanup.as_ref() {
                if let Some(err) = retained_cleanup.error {
                    result.safety_cleanup_error = Some(err);
                } else if !retained_cleanup.cleanup_verified {
                    result.safety_cleanup_error = Some(INVALID_NATIVE_SCOPE);
                }
            }
        }
        Err(err) => {
            result.safety_cleanup_error = Some(err);
        }
    }

    Ok(result)
}
