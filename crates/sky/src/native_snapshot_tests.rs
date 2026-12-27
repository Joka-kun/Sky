use super::*;
use crate::{approval::Approval, envelope, sealed};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) struct Fixture {
    pub(crate) root: PathBuf,
    pub(crate) producer: Prepared,
    pub(crate) package: Package,
    pub(crate) executor: crate::worker_tools::ProtectedNativeChecks,
}

fn overwrite_artifact(path: PathBuf) {
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, "{}\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
}

impl Fixture {
    pub(crate) fn open(label: &str, passing: bool) -> Self {
        let parent =
            PathBuf::from(std::env::var("SKY_NATIVE_PROOF_ROOT").expect("owned proof root"));
        let root = parent.join(label);
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let source = root.join("source");
        let journal = root.join("journal");
        for dir in [&source, &journal] {
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(source.join("main.py"), "OLD\n").unwrap();
        fs::write(
            source.join("acceptance.py"),
            if passing {
                "assert open('main.py').read() == 'NEW\\n'\n"
            } else {
                "raise AssertionError('intentional failure')\n"
            },
        )
        .unwrap();
        let draft = sealed::parse_draft(
            r#"{
            "schema_version":2,"task_id":"native-proof","goal":"Update main.py.",
            "inputs":["main.py","acceptance.py"],"scope":{"write":["main.py"]},
            "checks":["qa"],"commands":[],"context":{"summary":"Local native proof test."},
            "requirements":[{"source":"user","text":"Update main.py.","checks":["qa"]}],
            "budgets":{"model_calls":8,"tool_calls":32,"seconds":120,"context_chars":128000}
        }"#,
        )
        .unwrap();
        let policy = sealed::parse_policy(r#"{
            "read":["main.py","acceptance.py"],"write":["main.py"],
            "checks":[{"id":"qa","argv":["python3","-B","acceptance.py"],"cwd":".","timeout":40}],
            "commands":[],"budgets":{"model_calls":8,"tool_calls":32,"seconds":120,"context_chars":128000}
        }"#).unwrap();
        let envelope = envelope::seal(&source, &draft, &policy).unwrap();
        let producer = Prepared::open(
            &source,
            &json::stringify(&envelope),
            &policy,
            &root.join("producer"),
        )
        .unwrap();
        fs::write(producer.workspace().join("main.py"), "NEW\n").unwrap();
        let mut profile = json::parse(
            &fs::read_to_string(std::env::var("SKY_NATIVE_TEST_PROFILE").unwrap()).unwrap(),
        )
        .unwrap();
        if let JsonValue::Object(ref mut fields) = profile {
            for (key, value) in fields {
                if key == "journal" {
                    *value = JsonValue::String(journal.to_str().unwrap().to_string());
                }
                if key == "nonce_seed" {
                    *value = JsonValue::String(
                        sha256::hex(root.to_str().unwrap().as_bytes())[..32].to_string(),
                    );
                }
            }
        }
        let executor =
            crate::worker_tools::ProtectedNativeChecks::open(&producer, &json::stringify(&profile))
                .unwrap();
        let package = Package::capture_native(&producer, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            package.manifest().get("status").and_then(JsonValue::as_str),
            Some("captured")
        );
        assert_eq!(
            package.manifest().get("checks"),
            Some(&JsonValue::Array(vec![]))
        );
        assert_eq!(
            Self::intent_count_at(&journal),
            0,
            "capture must not execute checks"
        );
        Self {
            root,
            producer,
            package,
            executor,
        }
    }

    fn review(&mut self) -> Result<Review, String> {
        Review::run_native(
            &self.producer,
            &self.package,
            &self.root.join("review"),
            &mut self.executor,
            &AtomicBool::new(false),
        )
    }

    fn approval(&self, review: &Review) -> Approval {
        Approval::issue(
            &self.producer,
            &self.package,
            review,
            self.package.digest(),
            review.digest(),
        )
        .unwrap()
    }

    fn intent_count_at(journal: &Path) -> usize {
        fs::read_dir(journal)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|p| p.file_name().to_string_lossy().starts_with("intent-"))
            .count()
    }
    fn intent_count(&self) -> usize {
        Self::intent_count_at(&self.root.join("journal"))
    }
}

#[test]
#[ignore = "requires explicitly owned native profile/root; real OCI, no model"]
fn native_snapshot_acceptance_rejects_tampering_without_reexecution() {
    let faults = [
        "success",
        "cancel",
        "deadline",
        "producer-bytes",
        "reviewer-bytes",
        "artifact",
        "manifest",
        "receipt",
        "source",
        "extra-file",
        "reviewer-mode",
        "missing-proof",
        "empty-proof",
        "duplicate-proof",
        "readonly-input",
    ];
    for fault in faults {
        let mut f = Fixture::open(fault, true);
        let mut review = f.review().unwrap_or_else(|e| panic!("{fault}: {e}"));
        assert_eq!(f.intent_count(), 1, "{fault}: exactly one final check");
        let mut approval = f.approval(&review);
        let cancel = AtomicBool::new(false);
        let mut deadline = Instant::now() + Duration::from_secs(30);
        match fault {
            "success" => {}
            "cancel" => cancel.store(true, Ordering::Release),
            "deadline" => deadline = Instant::now() - Duration::from_secs(1),
            "producer-bytes" => fs::write(f.producer.workspace().join("main.py"), "BAD\n").unwrap(),
            "reviewer-bytes" => {
                fs::write(review.clone.workspace().join("main.py"), "BAD\n").unwrap()
            }
            "artifact" => overwrite_artifact(f.producer.artifacts().join("change-0000.bin")),
            "manifest" => overwrite_artifact(f.producer.artifacts().join("manifest.json")),
            "receipt" => overwrite_artifact(review.clone.artifacts().join("review.json")),
            "source" => {
                fs::write(f.producer.source_project().join("main.py"), "EXTERNAL\n").unwrap()
            }
            "extra-file" => fs::write(review.clone.workspace().join("extra.py"), "pass\n").unwrap(),
            "reviewer-mode" => fs::set_permissions(
                review.clone.workspace().join("main.py"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap(),
            "missing-proof" => review.native_receipts = None,
            "empty-proof" => review.native_receipts = Some(vec![]),
            "duplicate-proof" => {
                let r = review.native_receipts.as_mut().unwrap();
                r.push(r[0].clone());
            }
            "readonly-input" => {
                fs::write(review.clone.workspace().join("acceptance.py"), "pass\n").unwrap()
            }
            _ => unreachable!(),
        }
        let before = fs::read(f.producer.source_project().join("main.py")).unwrap();
        let result = approval.apply_native_until(
            &mut f.producer,
            &f.package,
            &review,
            &cancel,
            deadline,
            None,
        );
        if fault == "success" {
            let receipt = result.unwrap();
            assert_eq!(receipt.status(), "applied");
            let value = receipt.to_json_value();
            assert_eq!(
                value.get("acceptance_mode").and_then(JsonValue::as_str),
                Some("verified-review-snapshot")
            );
            assert_eq!(value.get("acceptance"), review.receipt_value.get("checks"));
            assert_eq!(
                fs::read(f.producer.source_project().join("main.py")).unwrap(),
                b"NEW\n"
            );
        } else {
            assert!(
                result.is_err(),
                "{fault}: must reject before writing source"
            );
            assert_eq!(
                fs::read(f.producer.source_project().join("main.py")).unwrap(),
                before,
                "{fault}"
            );
        }
        assert!(
            approval
                .apply_native_until(
                    &mut f.producer,
                    &f.package,
                    &review,
                    &cancel,
                    deadline,
                    None
                )
                .is_err(),
            "{fault}: permit must be consumed even on failure"
        );
        assert_eq!(
            f.intent_count(),
            1,
            "{fault}: acceptance must not start another OCI check"
        );
        eprintln!("native-snapshot fault={fault} passed=true executions=1");
    }
    let mut f = Fixture::open("failed-review", false);
    assert!(
        f.review().is_err(),
        "failing final test must not produce Review"
    );
    assert_eq!(f.intent_count(), 1);
    assert_eq!(
        fs::read(f.producer.source_project().join("main.py")).unwrap(),
        b"OLD\n"
    );
    eprintln!("native-snapshot fault=failed-review passed=true executions=1");
}

#[test]
#[ignore = "requires explicitly owned native profile/root; real OCI, no model"]
fn approval_boundaries_reject_live_drift_after_coalescing_nested_checks() {
    let faults = [
        "success",
        "producer-bytes",
        "reviewer-bytes",
        "artifact",
        "manifest",
        "receipt",
        "source",
        "extra-file",
        "producer-mode",
        "reviewer-mode",
        "readonly-input",
    ];
    for phase in ["issue", "take", "permit"] {
        for fault in faults {
            let label = format!("approval-{phase}-{fault}");
            let mut f = Fixture::open(&label, true);
            let review = f.review().unwrap();
            let mut approval = if phase == "issue" {
                None
            } else {
                Some(f.approval(&review))
            };
            let permit = if phase == "permit" {
                Some(
                    approval
                        .as_mut()
                        .unwrap()
                        .take(&f.producer, &f.package, &review)
                        .unwrap(),
                )
            } else {
                None
            };
            match fault {
                "success" => {}
                "producer-bytes" => {
                    fs::write(f.producer.workspace().join("main.py"), "BAD\n").unwrap()
                }
                "reviewer-bytes" => {
                    fs::write(review.clone.workspace().join("main.py"), "BAD\n").unwrap()
                }
                "artifact" => overwrite_artifact(f.producer.artifacts().join("change-0000.bin")),
                "manifest" => overwrite_artifact(f.producer.artifacts().join("manifest.json")),
                "receipt" => overwrite_artifact(review.clone.artifacts().join("review.json")),
                "source" => {
                    fs::write(f.producer.source_project().join("main.py"), "EXTERNAL\n").unwrap()
                }
                "extra-file" => {
                    fs::write(review.clone.workspace().join("extra.py"), "pass\n").unwrap()
                }
                "producer-mode" => fs::set_permissions(
                    f.producer.workspace().join("main.py"),
                    fs::Permissions::from_mode(0o755),
                )
                .unwrap(),
                "reviewer-mode" => fs::set_permissions(
                    review.clone.workspace().join("main.py"),
                    fs::Permissions::from_mode(0o755),
                )
                .unwrap(),
                "readonly-input" => {
                    fs::write(f.producer.workspace().join("acceptance.py"), "pass\n").unwrap()
                }
                _ => unreachable!(),
            }
            let source_before = fs::read(f.producer.source_project().join("main.py")).unwrap();
            let accepted = match phase {
                "issue" => Approval::issue(
                    &f.producer,
                    &f.package,
                    &review,
                    f.package.digest(),
                    review.digest(),
                )
                .is_ok(),
                "take" => {
                    let token = approval.as_mut().unwrap();
                    let accepted = token.take(&f.producer, &f.package, &review).is_ok();
                    assert!(
                        token.is_consumed(),
                        "{label}: consume before any validation"
                    );
                    assert!(
                        token.take(&f.producer, &f.package, &review).is_err(),
                        "{label}: single use"
                    );
                    accepted
                }
                "permit" => permit
                    .as_ref()
                    .unwrap()
                    .verify(&f.producer, &f.package, &review)
                    .is_ok(),
                _ => unreachable!(),
            };
            assert_eq!(accepted, fault == "success", "{label}");
            assert_eq!(
                fs::read(f.producer.source_project().join("main.py")).unwrap(),
                source_before,
                "{label}: no Apply"
            );
            assert_eq!(
                f.intent_count(),
                1,
                "{label}: proof validation must not execute another suite"
            );
            eprintln!("approval-boundary phase={phase} fault={fault} passed=true executions=1");
        }
    }
}
