use super::*;
use crate::independent_review::native_snapshot_tests::Fixture;
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
#[ignore = "requires owned native profile/root; real OCI, no model"]
fn verified_native_snapshot_binds_identity_authority_and_exact_files() {
    let mut f = Fixture::open("verified-proof-fields", true);
    let capture = crate::artifact_capture::capture(&f.producer).unwrap();
    let receipt = f
        .executor
        .run(&f.producer, "qa", &AtomicBool::new(false))
        .unwrap();
    let digest = f.executor.profile.verification_digest();
    let cases = [
        "success",
        "source-inode",
        "workspace-inode",
        "source-path",
        "workspace-path",
        "contract",
        "operator",
        "profile",
        "revision",
        "receipt-count",
        "file-count",
        "bytes",
        "mode",
        "inode",
    ];
    for case in cases {
        let mut proof = VerifiedNativeSnapshot::seal(
            &f.producer,
            capture.clone(),
            vec![receipt.clone()],
            digest.clone(),
        )
        .unwrap();
        match case {
            "success" => {}
            "source-inode" => proof.source.2 += 1,
            "workspace-inode" => proof.workspace.2 += 1,
            "source-path" => proof.source.0 = f.root.join("another-source"),
            "workspace-path" => proof.workspace.0 = f.root.join("another-workspace"),
            "contract" => proof.contract_digest = "0".repeat(64),
            "operator" => proof.operator_sha256 = "0".repeat(64),
            "profile" => proof.execution_profile_digest.clear(),
            "revision" => proof.capture.revision = "0".repeat(64),
            "receipt-count" => proof.receipts.clear(),
            "file-count" => {
                proof.capture.files.remove("main.py");
            }
            "bytes" => proof
                .capture
                .files
                .get_mut("main.py")
                .unwrap()
                .as_mut()
                .unwrap()
                .bytes
                .push(b'x'),
            "mode" => {
                proof
                    .capture
                    .files
                    .get_mut("main.py")
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .mode ^= 0o100
            }
            "inode" => {
                proof
                    .capture
                    .files
                    .get_mut("main.py")
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .inode += 1
            }
            _ => unreachable!(),
        }
        assert_eq!(
            proof.receipts_for(&f.producer).is_ok(),
            case == "success",
            "{case}"
        );
        eprintln!("typed-proof case={case} passed=true");
    }
    let proof = VerifiedNativeSnapshot::seal(
        &f.producer,
        capture.clone(),
        vec![receipt.clone()],
        digest.clone(),
    )
    .unwrap();
    fs::write(f.producer.workspace().join("main.py"), "LATE\n").unwrap();
    assert!(proof.receipts_for(&f.producer).is_err());
    fs::write(f.producer.workspace().join("main.py"), "NEW\n").unwrap();
    assert!(
        proof.receipts_for(&f.producer).is_ok(),
        "same inode/exact restored bytes still match; no claim of detecting transient edits"
    );
    fs::set_permissions(
        f.producer.workspace().join("main.py"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert!(proof.receipts_for(&f.producer).is_err());
    eprintln!("typed-proof late-bytes-and-mode passed=true");
}

#[test]
#[ignore = "requires owned native profile/root; real OCI, no model"]
fn verified_native_snapshot_review_uses_no_second_container() {
    let mut f = Fixture::open("verified-proof-review", true);
    let capture = crate::artifact_capture::capture(&f.producer).unwrap();
    let receipt = f
        .executor
        .run(&f.producer, "qa", &AtomicBool::new(false))
        .unwrap();
    let proof = VerifiedNativeSnapshot::seal(
        &f.producer,
        capture,
        vec![receipt],
        f.executor.profile.verification_digest(),
    )
    .unwrap();
    let review = crate::independent_review::Review::run_native_with_snapshot(
        &f.producer,
        &f.package,
        &f.root.join("review"),
        &mut f.executor,
        &AtomicBool::new(false),
        Some(proof),
    )
    .unwrap();
    assert_eq!(
        review
            .receipt()
            .get("verification_origin")
            .and_then(JsonValue::as_str),
        Some("model-code-verify")
    );
    let receipts = review
        .accept_verified_native(&f.producer, &f.package, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(receipts.len(), 1);
    let mut approval = crate::approval::Approval::issue(
        &f.producer,
        &f.package,
        &review,
        f.package.digest(),
        review.digest(),
    )
    .unwrap();
    let applied = approval
        .apply_native_until(
            &mut f.producer,
            &f.package,
            &review,
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(30),
            None,
        )
        .unwrap();
    assert_eq!(applied.status(), "applied");
    assert_eq!(
        fs::read(f.producer.source_project().join("main.py")).unwrap(),
        b"NEW\n"
    );
    let intents = fs::read_dir(f.root.join("journal"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|p| p.file_name().to_string_lossy().starts_with("intent-"))
        .count();
    assert_eq!(
        intents, 1,
        "review/acceptance/Apply must not reexecute the verified snapshot"
    );
}
