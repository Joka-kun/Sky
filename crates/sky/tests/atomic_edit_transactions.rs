//! Offline regressions: actual session bytes, freshness, custody and history.
#[cfg(feature = "study-atomic-edits")]
use sky::model_tool_result;
use sky::{
    envelope,
    json::{self, JsonValue as J},
    model_history, sealed,
    stream_turn::ToolCall,
    worker_tools::Tools,
    workspace::Prepared,
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture {
    source: PathBuf,
    session: Tools<'static, 'static>,
    next: u64,
}
impl Fixture {
    fn new() -> Self {
        #[cfg(not(windows))]
        let base = std::env::temp_dir().canonicalize().unwrap();
        // Windows mutations are admitted only to a private `workspace` below
        // this executable's install-root/runs. Exercise that real authority;
        // an arbitrary TEMP fixture is correctly rejected by the backend.
        #[cfg(windows)]
        let base = {
            let exe = std::env::current_exe().unwrap();
            let install = exe.parent().unwrap().parent().unwrap().to_str().unwrap();
            let install = PathBuf::from(install.strip_prefix(r"\\?\").unwrap_or(install));
            let runs = install.join("runs");
            fs::create_dir_all(&runs).unwrap();
            runs
        };
        let root = base.join(format!(
            "sky-atomic-edits-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.txt"), "OLD\r\n界🦀\r\n").unwrap();
        fs::write(source.join("protected.txt"), "KEEP").unwrap();
        let draft=sealed::parse_draft(r#"{"schema_version":2,"task_id":"atomic-edits","goal":"Update selected text","inputs":["a.txt","protected.txt"],"scope":{"write":["a.txt","new.txt"]},"checks":["qa"],"commands":[],"context":{"summary":"Offline regression"},"requirements":[{"source":"user","text":"Update selected text","checks":["qa"]}],"budgets":{"model_calls":20,"tool_calls":64,"seconds":120,"context_chars":128000}}"#).unwrap();
        let policy=sealed::parse_policy(r#"{"read":["a.txt","new.txt","protected.txt"],"write":["a.txt","new.txt"],"checks":[{"id":"qa","argv":["python3","-B","-c","from pathlib import Path;assert 'BROKEN' not in Path('a.txt').read_text()"],"cwd":".","timeout":10}],"commands":[],"budgets":{"model_calls":20,"tool_calls":64,"seconds":120,"context_chars":128000}}"#).unwrap();
        let contract = envelope::seal(&source, &draft, &policy).unwrap();
        let prepared = Prepared::open(
            &source,
            &json::stringify(&contract),
            &policy,
            &root.join("run"),
        )
        .unwrap();
        let source = prepared.workspace().to_path_buf();
        let session = Tools::open(prepared, &root.join("private")).unwrap();
        Self {
            source,
            session,
            next: 0,
        }
    }
    fn call(&mut self, name: &str, args: J) -> (ToolCall, J) {
        self.next += 1;
        let id = format!("r-{}", self.next);
        let call = ToolCall {
            index: 0,
            id: id.clone(),
            name: name.into(),
            arguments: args.clone(),
        };
        let request = J::Object(vec![
            ("id".into(), J::String(id)),
            ("tool".into(), J::String(name.into())),
            ("arguments".into(), args),
        ]);
        let result = self
            .session
            .dispatch(&json::stringify(&request), &AtomicBool::new(false));
        (call, result)
    }
    fn read(&mut self) -> String {
        let (_, v) = self.call("code_read", json::parse(r#"{"path":"a.txt"}"#).unwrap());
        assert_eq!(v.get("ok"), Some(&J::Bool(true)));
        v.get("sha256").unwrap().as_str().unwrap().into()
    }
    fn batch(&mut self, path: &str, sha: &str, edits: &[(&str, &str)]) -> (ToolCall, J) {
        self.call("code_change", batch_args(path, sha, edits))
    }
    fn bytes(&self) -> Vec<u8> {
        fs::read(self.source.join("a.txt")).unwrap()
    }
}
fn batch_args(path: &str, sha: &str, edits: &[(&str, &str)]) -> J {
    J::Object(vec![
        ("action".into(), J::String("batch_replace".into())),
        ("path".into(), J::String(path.into())),
        ("sha256".into(), J::String(sha.into())),
        (
            "edits".into(),
            J::Array(
                edits
                    .iter()
                    .map(|(old, new)| {
                        J::Object(vec![
                            ("old".into(), J::String((*old).into())),
                            ("new".into(), J::String((*new).into())),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}
fn code(v: &J) -> Option<&str> {
    v.get("code").and_then(J::as_str)
}

fn single_args(action: &str, path: &str, sha: &str, old: &str, new: &str) -> J {
    J::Object(vec![
        ("action".into(), J::String(action.into())),
        ("path".into(), J::String(path.into())),
        ("sha256".into(), J::String(sha.into())),
        ("old".into(), J::String(old.into())),
        ("new".into(), J::String(new.into())),
    ])
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn single_replace_accepts_advertised_current_sha_and_preserves_history() {
    let mut f = Fixture::new();
    let sha = f.read();
    let (call, value) = f.call(
        "code_change",
        single_args("replace", "a.txt", &sha, "OLD", "GOOD"),
    );
    assert_eq!(value.get("ok"), Some(&J::Bool(true)), "{value:?}");
    assert_eq!(f.bytes(), "GOOD\r\n界🦀\r\n".as_bytes());
    assert_eq!(
        value.get("sha256").and_then(J::as_str),
        Some(sky::sha256::hex(&f.bytes()).as_str())
    );
    model_tool_result::project(&call, &value, &["qa".into()], 192000).unwrap();
    let canonical = json::stringify(&call.arguments);
    model_history::validate_resume_arguments("code_change", &canonical, 192000).unwrap();
    assert!(
        model_history::validate_resume_arguments("code_change", &format!(" {canonical}"), 192000)
            .is_err()
    );
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn single_delete_accepts_current_sha_and_keeps_original_custody() {
    let mut f = Fixture::new();
    let sha = f.read();
    let (call, value) = f.call("code_change", single_args("delete", "a.txt", &sha, "", ""));
    assert_eq!(value.get("ok"), Some(&J::Bool(true)), "{value:?}");
    assert!(!f.source.join("a.txt").exists());
    model_tool_result::project(&call, &value, &["qa".into()], 192000).unwrap();
    model_history::validate_resume_arguments(
        "code_change",
        &json::stringify(&call.arguments),
        192000,
    )
    .unwrap();
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn optional_single_hash_never_replaces_fresh_read_or_scope() {
    let mut f = Fixture::new();
    let original = f.bytes();
    let sha = sky::sha256::hex(&original);
    assert_eq!(
        code(
            &f.call(
                "code_change",
                single_args("replace", "a.txt", &sha, "OLD", "BAD")
            )
            .1
        ),
        Some("STALE_READ")
    );
    f.read();
    assert_eq!(
        code(
            &f.call(
                "code_change",
                single_args("replace", "a.txt", &"0".repeat(64), "OLD", "BAD")
            )
            .1
        ),
        Some("STALE_READ")
    );
    for path in ["protected.txt", "../a.txt", "/a.txt", "/workspace/a.txt"] {
        assert_eq!(
            code(
                &f.call(
                    "code_change",
                    single_args("replace", path, &sha, "OLD", "BAD")
                )
                .1
            ),
            Some("DENIED")
        );
    }
    assert_eq!(
        code(
            &f.call(
                "code_change",
                single_args("replace", "new.txt", &sha, "OLD", "BAD")
            )
            .1
        ),
        Some("FILE_NOT_FOUND")
    );
    assert_eq!(f.bytes(), original);
    assert_eq!(fs::read(f.source.join("protected.txt")).unwrap(), b"KEEP");
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn external_change_is_not_authorized_by_its_known_sha() {
    let mut f = Fixture::new();
    let prior = f.read();
    fs::write(f.source.join("a.txt"), "EXTERNAL").unwrap();
    let actual = sky::sha256::hex(b"EXTERNAL");
    for hash in [&prior, &actual] {
        assert_eq!(
            code(
                &f.call(
                    "code_change",
                    single_args("replace", "a.txt", hash, "EXTERNAL", "BAD")
                )
                .1
            ),
            Some("STALE_READ")
        );
        assert_eq!(f.bytes(), b"EXTERNAL");
    }
    f.read();
    assert_eq!(
        f.call(
            "code_change",
            single_args("replace", "a.txt", &actual, "EXTERNAL", "GOOD")
        )
        .1
        .get("ok"),
        Some(&J::Bool(true))
    );
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn single_sha_malformed_arguments_and_unadvertised_create_change_no_bytes() {
    let mut f = Fixture::new();
    let sha = f.read();
    let original = f.bytes();
    let good = single_args("replace", "a.txt", &sha, "OLD", "GOOD");
    let mut cases = vec![
        single_args("create", "new.txt", &sha, "", "BAD"),
        single_args("delete", "a.txt", &sha, "", "NONEMPTY"),
        single_args("replace", "a.txt", &sha, "", "BAD"),
        single_args("replace", "a.txt", "z".repeat(64).as_str(), "OLD", "BAD"),
    ];
    for (key, value) in [
        ("sha256", J::Null),
        ("sha256", J::Number("12".into())),
        ("sha256", J::String(sha.to_uppercase())),
        ("sha256", J::String("a".repeat(63))),
        ("old", J::Bool(true)),
        ("path", J::Bool(true)),
    ] {
        let mut malformed = good.clone();
        if let J::Object(fields) = &mut malformed {
            fields.iter_mut().find(|(k, _)| k == key).unwrap().1 = value;
        }
        cases.push(malformed);
    }
    let mut extra = good.clone();
    if let J::Object(fields) = &mut extra {
        fields.push(("edits".into(), J::Array(vec![])));
    }
    cases.push(extra);
    let mut duplicate = good.clone();
    if let J::Object(fields) = &mut duplicate {
        fields.push(("sha256".into(), J::String(sha.clone())));
    }
    cases.push(duplicate);
    for args in cases {
        assert!(
            model_history::validate_resume_arguments(
                "code_change",
                &json::stringify(&args),
                192000
            )
            .is_err()
        );
        let (_, value) = f.call("code_change", args);
        assert_ne!(value.get("ok"), Some(&J::Bool(true)), "{value:?}");
        assert_eq!(f.bytes(), original);
        assert!(!f.source.join("new.txt").exists());
    }
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn single_sha_does_not_relax_unique_patch_or_atomicity() {
    let mut f = Fixture::new();
    let sha = f.read();
    let original = f.bytes();
    let (_, value) = f.call(
        "code_change",
        single_args("replace", "a.txt", &sha, "absent", "BAD"),
    );
    assert_eq!(code(&value), Some("PATCH_NOT_UNIQUE"));
    assert_eq!(f.bytes(), original);
    assert_eq!(
        f.call(
            "code_change",
            single_args("replace", "a.txt", &sha, "OLD", "GOOD")
        )
        .1
        .get("ok"),
        Some(&J::Bool(true))
    );
}

#[cfg(not(feature = "study-atomic-edits"))]
#[test]
fn default_single_edit_still_rejects_sha_field() {
    let mut f = Fixture::new();
    let sha = f.read();
    let original = f.bytes();
    let args = single_args("replace", "a.txt", &sha, "OLD", "BAD");
    assert!(
        model_history::validate_resume_arguments("code_change", &json::stringify(&args), 192000)
            .is_err()
    );
    assert_eq!(
        code(&f.call("code_change", args).1),
        Some("INVALID_ARGUMENTS")
    );
    assert_eq!(f.bytes(), original);
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn dependent_edits_commit_once_with_valid_receipt_and_canonical_history() {
    let mut f = Fixture::new();
    let sha = f.read();
    let (call, v) = f.batch(
        "a.txt",
        &sha,
        &[("OLD", "FIRST"), ("FIRST", "FINAL"), ("界🦀", "Ж🚀")],
    );
    assert_eq!(v.get("ok"), Some(&J::Bool(true)), "{v:?}");
    assert_eq!(f.bytes(), "FINAL\r\nЖ🚀\r\n".as_bytes());
    assert_eq!(
        v.get("sha256").and_then(J::as_str),
        Some(sky::sha256::hex(&f.bytes()).as_str())
    );
    assert_eq!(v.get("action").and_then(J::as_str), Some("batch_replace"));
    model_tool_result::validate(&call, &v, &["qa".into()], 192000).unwrap();
    let projected = model_tool_result::project(&call, &v, &["qa".into()], 192000).unwrap();
    assert!(!json::stringify(&projected).is_empty());
    let canonical = json::stringify(&call.arguments);
    model_history::validate_resume_arguments("code_change", &canonical, 192000).unwrap();
    assert!(
        model_history::validate_resume_arguments("code_change", &format!(" {canonical}"), 192000)
            .is_err()
    );
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn batch_accepts_null_single_replacement_without_loosening_edit_checks() {
    let mut fixture = Fixture::new();
    let _ = fixture.read();
    let before = fixture.bytes();
    for extra in [
        r#""new":"""#,
        r#""new":"unexpected""#,
        r#""new":null,"old":"OLD""#,
    ] {
        let args = json::parse(&format!(r#"{{"action":"batch_replace","path":"a.txt","edits":[{{"old":"OLD","new":""}}],{extra}}}"#)).unwrap();
        assert_eq!(
            code(&fixture.call("code_change", args).1),
            Some("INVALID_ARGUMENTS")
        );
        assert_eq!(fixture.bytes(), before);
    }
    let args = json::parse(
        r#"{"action":"batch_replace","path":"a.txt","edits":[{"old":"OLD","new":""}],"new":null}"#,
    )
    .unwrap();
    model_history::validate_resume_arguments("code_change", &json::stringify(&args), 192000)
        .unwrap();
    let (call, result) = fixture.call("code_change", args);
    assert_eq!(result.get("ok"), Some(&J::Bool(true)));
    assert_eq!(fixture.bytes(), "\r\n界🦀\r\n".as_bytes());
    model_tool_result::validate(&call, &result, &["qa".into()], 192000).unwrap();
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn null_outer_old_placeholder_is_not_a_patch_or_a_read_grant() {
    let mut f = Fixture::new();
    let args = json::parse(
        r#"{"action":"batch_replace","path":"a.txt","edits":[{"old":"OLD","new":"GOOD"}],"old":null,"new":null}"#
    ).unwrap();
    model_history::validate_resume_arguments("code_change", &json::stringify(&args), 192000)
        .unwrap();
    let before = f.bytes();
    assert_eq!(
        code(&f.call("code_change", args.clone()).1),
        Some("STALE_READ")
    );
    assert_eq!(f.bytes(), before);
    let _ = f.read();
    for invalid in [
        r#"{"action":"batch_replace","path":"a.txt","edits":[{"old":null,"new":"GOOD"}],"old":null,"new":null}"#,
        r#"{"action":"batch_replace","path":"a.txt","edits":[{"old":"OLD","new":"GOOD"}],"old":"extra","new":null}"#,
    ] {
        let value = json::parse(invalid).unwrap();
        assert_eq!(
            code(&f.call("code_change", value).1),
            Some("INVALID_ARGUMENTS")
        );
        assert_eq!(f.bytes(), before);
    }
    let (call, result) = f.call("code_change", args);
    assert_eq!(result.get("ok"), Some(&J::Bool(true)));
    assert_eq!(f.bytes(), "GOOD\r\n界🦀\r\n".as_bytes());
    model_tool_result::validate(&call, &result, &["qa".into()], 192000).unwrap();
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn batch_without_explicit_sha_still_requires_fresh_scoped_source() {
    let mut fixture = Fixture::new();
    let original = fixture.bytes();
    let arguments = json::parse(r#"{"action":"batch_replace","path":"a.txt","edits":[{"old":"OLD","new":"FIRST"},{"old":"FIRST","new":"FINAL"}]}"#).unwrap();
    assert_eq!(
        code(&fixture.call("code_change", arguments.clone()).1),
        Some("STALE_READ")
    );
    assert_eq!(fixture.bytes(), original);

    fixture.read();
    fs::write(fixture.source.join("a.txt"), b"OLD\nexternal change\n").unwrap();
    assert_eq!(
        code(&fixture.call("code_change", arguments.clone()).1),
        Some("STALE_READ")
    );
    assert_eq!(fixture.bytes(), b"OLD\nexternal change\n");

    fixture.read();
    let (call, result) = fixture.call("code_change", arguments);
    assert_eq!(result.get("ok"), Some(&J::Bool(true)));
    assert_eq!(fixture.bytes(), b"FINAL\nexternal change\n");
    model_history::validate_resume_arguments(
        "code_change",
        &json::stringify(&call.arguments),
        192000,
    )
    .unwrap();
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn late_patch_failure_keeps_original_bytes_and_freshness() {
    let mut f = Fixture::new();
    let sha = f.read();
    let original = f.bytes();
    let (_, v) = f.batch("a.txt", &sha, &[("OLD", "FIRST"), ("absent", "BROKEN")]);
    assert_eq!(code(&v), Some("PATCH_NOT_UNIQUE"));
    assert_eq!(f.bytes(), original);
    let (_, good) = f.batch("a.txt", &sha, &[("OLD", "GOOD")]);
    assert_eq!(good.get("ok"), Some(&J::Bool(true)));
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn late_failure_identifies_sequential_edit_and_survives_public_history() {
    let mut f = Fixture::new();
    let sha = f.read();
    let original = f.bytes();
    let (call, value) = f.batch("a.txt", &sha, &[("OLD", "FIRST"), ("absent", "BROKEN")]);
    let message = value.get("message").and_then(J::as_str).unwrap();
    assert!(message.starts_with("Batch edit 2 rejected: old was not found (zero matches)."));
    assert!(message.contains("including earlier staged edits"));
    assert!(!message.contains("BROKEN"));
    assert_eq!(f.bytes(), original);
    let projected = model_tool_result::project(&call, &value, &["qa".into()], 192000).unwrap();
    assert_eq!(projected.get("message"), value.get("message"));
    model_tool_result::ph_public_result(&call, &projected, &["qa".into()], 192000).unwrap();
    let messages = J::Array(vec![
        json::parse(r#"{"role":"system","content":"Trusted workflow."}"#).unwrap(),
        json::parse(r#"{"role":"user","content":"Update selected text."}"#).unwrap(),
        J::Object(vec![
            ("role".into(), J::String("assistant".into())),
            ("content".into(), J::Null),
            (
                "tool_calls".into(),
                J::Array(vec![J::Object(vec![
                    ("id".into(), J::String(call.id.clone())),
                    ("type".into(), J::String("function".into())),
                    (
                        "function".into(),
                        J::Object(vec![
                            ("name".into(), J::String(call.name.clone())),
                            (
                                "arguments".into(),
                                J::String(json::stringify(&call.arguments)),
                            ),
                        ]),
                    ),
                ])]),
            ),
        ]),
        J::Object(vec![
            ("role".into(), J::String("tool".into())),
            ("tool_call_id".into(), J::String(call.id.clone())),
            ("content".into(), J::String(json::stringify(&projected))),
        ]),
    ]);
    model_tool_result::validate_public_history(&messages, &["qa".into()], 192000).unwrap();
    let (_, good) = f.batch("a.txt", &sha, &[("OLD", "GOOD")]);
    assert_eq!(good.get("ok"), Some(&J::Bool(true)));
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn ambiguous_staged_edit_is_reported_without_committing_earlier_edits() {
    let mut f = Fixture::new();
    let sha = f.read();
    let original = f.bytes();
    let (call, value) = f.batch("a.txt", &sha, &[("OLD", "same same"), ("same", "ONE")]);
    assert_eq!(code(&value), Some("PATCH_NOT_UNIQUE"));
    assert!(
        value
            .get("message")
            .and_then(J::as_str)
            .unwrap()
            .starts_with("Batch edit 2 rejected: old matched more than once")
    );
    assert_eq!(f.bytes(), original);
    model_tool_result::project(&call, &value, &["qa".into()], 192000).unwrap();
    let (_, good) = f.batch("a.txt", &sha, &[("OLD", "GOOD")]);
    assert_eq!(good.get("ok"), Some(&J::Bool(true)));
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn batch_hint_is_bound_to_action_edit_count_identity_and_exact_host_text() {
    let mut f = Fixture::new();
    let sha = f.read();
    let (call, value) = f.batch("a.txt", &sha, &[("OLD", "FIRST"), ("absent", "BROKEN")]);
    let projected = model_tool_result::project(&call, &value, &["qa".into()], 192000).unwrap();
    for (needle, replacement) in [
        ("Batch edit 2", "Batch edit 0"),
        ("Batch edit 2", "Batch edit 3"),
        ("Batch edit 2", "Batch edit 02"),
        ("No bytes", "PRIVATE No bytes"),
    ] {
        let mut forged = projected.clone();
        if let J::Object(fields) = &mut forged {
            let message = fields.iter_mut().find(|(key, _)| key == "message").unwrap();
            message.1 = J::String(message.1.as_str().unwrap().replace(needle, replacement));
        }
        assert!(
            model_tool_result::ph_public_result(&call, &forged, &["qa".into()], 192000).is_err()
        );
        assert!(
            model_tool_result::project(&call, &forged, &["qa".into()], 192000)
                .unwrap()
                .get("message")
                .is_none()
        );
    }
    let mut other = call.clone();
    other.arguments = batch_args("a.txt", &sha, &[("OLD", "FIRST")]);
    assert!(
        model_tool_result::ph_public_result(&other, &projected, &["qa".into()], 192000).is_err()
    );
    other.arguments =
        json::parse(r#"{"action":"replace","path":"a.txt","old":"OLD","new":"NEW"}"#).unwrap();
    assert!(
        model_tool_result::ph_public_result(&other, &projected, &["qa".into()], 192000).is_err()
    );
    other = call.clone();
    other.id = "foreign".into();
    assert!(
        model_tool_result::ph_public_result(&other, &projected, &["qa".into()], 192000).is_err()
    );
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn current_hash_is_required_but_does_not_grant_read_or_write_authority() {
    let mut f = Fixture::new();
    let sha = sky::sha256::hex(&f.bytes());
    assert_eq!(
        code(&f.batch("a.txt", &sha, &[("OLD", "BAD")]).1),
        Some("STALE_READ")
    );
    f.read();
    assert_eq!(
        code(&f.batch("a.txt", &"0".repeat(64), &[("OLD", "BAD")]).1),
        Some("STALE_READ")
    );
    for path in ["protected.txt", "../a.txt", "/a.txt", "/workspace/a.txt"] {
        assert_eq!(
            code(&f.batch(path, &sha, &[("OLD", "BAD")]).1),
            Some("DENIED")
        );
    }
    assert_eq!(
        code(&f.batch("new.txt", &sha, &[("OLD", "BAD")]).1),
        Some("FILE_NOT_FOUND")
    );
    assert_eq!(f.bytes(), "OLD\r\n界🦀\r\n".as_bytes());
    assert_eq!(fs::read(f.source.join("protected.txt")).unwrap(), b"KEEP");
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn external_change_after_read_or_own_receipt_requires_a_new_read() {
    let mut f = Fixture::new();
    let sha = f.read();
    let (_, first) = f.batch("a.txt", &sha, &[("OLD", "MINE")]);
    assert_eq!(first.get("ok"), Some(&J::Bool(true)));
    let own = first.get("sha256").unwrap().as_str().unwrap();
    #[cfg(feature = "study-post-write-receipt")]
    assert_eq!(
        f.batch("a.txt", own, &[("MINE", "SECOND")]).1.get("ok"),
        Some(&J::Bool(true))
    );
    fs::write(f.source.join("a.txt"), "EXTERNAL").unwrap();
    assert_eq!(
        code(&f.batch("a.txt", own, &[("EXTERNAL", "BAD")]).1),
        Some("STALE_READ")
    );
    assert_eq!(f.bytes(), b"EXTERNAL");
    let fresh = f.read();
    assert_eq!(
        f.batch("a.txt", &fresh, &[("EXTERNAL", "GOOD")])
            .1
            .get("ok"),
        Some(&J::Bool(true))
    );
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn malformed_and_ambiguous_batches_write_nothing() {
    let mut f = Fixture::new();
    let sha = f.read();
    let good = batch_args("a.txt", &sha, &[("OLD", "NEW")]);
    let mut cases = vec![
        batch_args("a.txt", &sha, &[]),
        batch_args("a.txt", &sha, &vec![("OLD", "NEW"); 33]),
        batch_args("a.txt", &sha, &[("", "NEW")]),
        batch_args("a.txt", &sha, &[("OLD", "界"), ("界", "X")]),
        batch_args("a.txt", &sha.to_uppercase(), &[("OLD", "NEW")]),
    ];
    let mut extra = good.clone();
    if let J::Object(v) = &mut extra {
        v.push(("extra".into(), J::Bool(true)));
    }
    cases.push(extra);
    let mut duplicate = good.clone();
    if let J::Object(v) = &mut duplicate {
        v.push(("path".into(), J::String("a.txt".into())));
    }
    cases.push(duplicate);
    for args in cases {
        let (_, v) = f.call("code_change", args);
        assert_ne!(v.get("ok"), Some(&J::Bool(true)), "{v:?}");
        assert_eq!(f.bytes(), "OLD\r\n界🦀\r\n".as_bytes());
    }
}

#[cfg(not(feature = "study-atomic-edits"))]
#[test]
fn unmodified_build_does_not_advertise_or_execute_batch_replace() {
    let mut f = Fixture::new();
    let sha = f.read();
    assert_eq!(
        code(&f.batch("a.txt", &sha, &[("OLD", "NEW")]).1),
        Some("INVALID_ARGUMENTS")
    );
    assert!(!json::stringify(&sky::one_turn::tool_schema()).contains("batch_replace"));
    assert!(
        model_history::validate_resume_arguments(
            "code_change",
            &json::stringify(&batch_args("a.txt", &sha, &[("OLD", "NEW")])),
            192000
        )
        .is_err()
    );
    assert_eq!(f.bytes(), "OLD\r\n界🦀\r\n".as_bytes());
}
