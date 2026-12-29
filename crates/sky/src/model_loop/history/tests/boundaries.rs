// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn adversarial_boundaries_min_bytes_out_of_order_ref_and_failed_batch_rollback() {
    let cancel = AtomicBool::new(false);

    // 1. Exact COMPACT_MIN_TEXT_BYTES (256 vs 257) boundary:
    //    256 bytes is NEVER compacted; 257 bytes IS compacted.
    let sha_short = "1".repeat(64);
    let sha_long = "2".repeat(64);
    let text_256 = "a".repeat(COMPACT_MIN_TEXT_BYTES);
    let text_257 = "b".repeat(COMPACT_MIN_TEXT_BYTES + 1);
    let (c1, r1) = make_read_call(0, "short256", "s.rs", 1, &sha_short, &text_256);
    let (c2, r2) = make_read_call(1, "long257", "l.rs", 1, &sha_long, &text_257);
    let first_turn = one_turn::Outcome {
        content: None,
        reasoning_content: None,
        rejected_tool_turn: None,
        finish_reason: Some("tool_calls".into()),
        usage: None,
        error: None,
        tool_calls: vec![c1, c2],
        tool_results: vec![r1, r2],
    };
    let (c3, r3) = make_read_call(0, "next", "n.rs", 1, &"3".repeat(64), &"c".repeat(400));
    let next_turn = one_turn::Outcome {
        content: None,
        reasoning_content: None,
        rejected_tool_turn: None,
        finish_reason: Some("tool_calls".into()),
        usage: None,
        error: None,
        tool_calls: vec![c3],
        tool_results: vec![r3],
    };

    let mut opt_hist = JsonValue::Array(vec![]);
    let mut opt_notices = BudgetNotices::default();
    let mut leg_hist = JsonValue::Array(vec![]);
    let mut leg_indices = Vec::new();
    commit_validated_tool_turn(
        &mut opt_notices,
        &mut opt_hist,
        &first_turn,
        &[],
        192_000,
        Deadline::Unlimited,
        &cancel,
    )
    .unwrap();
    legacy_commit_tool_turn(&mut leg_indices, &mut leg_hist, &first_turn, &[], 192_000).unwrap();

    let full_next_len =
        legacy_projected_pair_len(&leg_hist, &next_turn, &next_turn.tool_results, 192_000).unwrap();
    // Force compaction by shrinking budget 10 bytes below uncompacted total.
    let tight = full_next_len - 10;
    let r_opt = commit_validated_tool_turn(
        &mut opt_notices,
        &mut opt_hist,
        &next_turn,
        &[],
        tight,
        Deadline::Unlimited,
        &cancel,
    );
    let r_leg = legacy_commit_tool_turn(&mut leg_indices, &mut leg_hist, &next_turn, &[], tight);
    assert_eq!(r_opt, r_leg);
    assert_eq!(opt_hist, leg_hist);
    assert_cache_matches_history(&opt_notices, &opt_hist);
    // Verify short256 remained literal while long257 compacted.
    let msgs = opt_hist.as_array().unwrap();
    assert!(
        msgs[1]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(&text_256)
    );
    assert!(
        msgs[2]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(COMPACTED_READ_PREFIX)
    );

    // 2. Failed multi-read batch rollback MUST NOT pollute HistoryCache with uncommitted pages.
    let before_hist = opt_hist.clone();
    let (cb1, rb1) = make_read_call(0, "rb1", "ghost.rs", 1, &"9".repeat(64), &"g".repeat(600));
    let (cb2, rb2) = make_read_call(1, "rb2", "ghost.rs", 1, &"9".repeat(64), &"g".repeat(600));
    let doomed = one_turn::Outcome {
        content: None,
        reasoning_content: None,
        rejected_tool_turn: None,
        finish_reason: Some("tool_calls".into()),
        usage: None,
        error: None,
        tool_calls: vec![cb1, cb2],
        tool_results: vec![rb1, rb2],
    };
    assert_eq!(
        commit_validated_tool_turn(
            &mut opt_notices,
            &mut opt_hist,
            &doomed,
            &[],
            400,
            Deadline::Unlimited,
            &cancel,
        ),
        Err(CONTEXT_LIMIT)
    );
    assert_eq!(opt_hist, before_hist);
    // Now commit the same ghost.rs page under a generous budget: must be literal (NOT referencing "rb1").
    let (cg, rg) = make_read_call(
        0,
        "real_g",
        "ghost.rs",
        1,
        &"9".repeat(64),
        &"g".repeat(600),
    );
    let real_turn = one_turn::Outcome {
        content: None,
        reasoning_content: None,
        rejected_tool_turn: None,
        finish_reason: Some("tool_calls".into()),
        usage: None,
        error: None,
        tool_calls: vec![cg],
        tool_results: vec![rg],
    };
    commit_validated_tool_turn(
        &mut opt_notices,
        &mut opt_hist,
        &real_turn,
        &[],
        192_000,
        Deadline::Unlimited,
        &cancel,
    )
    .unwrap();
    let last = opt_hist
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .get("content")
        .unwrap()
        .as_str()
        .unwrap();
    assert!(!last.contains(REPEATED_READ_PREFIX));
    assert!(last.contains(&"g".repeat(600)));

    // 3. Synthetic out-of-order reference (before target) must NOT be rewritten on compaction.
    let earlier_ref = JsonValue::Object(vec![
        ("role".into(), JsonValue::String("tool".into())),
        ("tool_call_id".into(), JsonValue::String("early_ref".into())),
        (
            "content".into(),
            JsonValue::String(format!(
                r#"{{"id":"early_ref","ok":true,"text":"{REPEATED_READ_PREFIX}\"target\"{REPEATED_READ_SUFFIX}"}}"#
            )),
        ),
    ]);
    let target_a = JsonValue::Object(vec![
        ("role".into(), JsonValue::String("assistant".into())),
        ("content".into(), JsonValue::Null),
        (
            "tool_calls".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("id".into(), JsonValue::String("target".into())),
                ("type".into(), JsonValue::String("function".into())),
                (
                    "function".into(),
                    JsonValue::Object(vec![
                        ("name".into(), JsonValue::String("code_read".into())),
                        (
                            "arguments".into(),
                            JsonValue::String(r#"{"path":"t.rs","start":1}"#.into()),
                        ),
                    ]),
                ),
            ])]),
        ),
    ]);
    let target_t = JsonValue::Object(vec![
        ("role".into(), JsonValue::String("tool".into())),
        ("tool_call_id".into(), JsonValue::String("target".into())),
        (
            "content".into(),
            JsonValue::String(format!(
                r#"{{"id":"target","ok":true,"path":"t.rs","revision":"{}","sha256":"{}","text":"{}","truncated":false}}"#,
                "b".repeat(64),
                "4".repeat(64),
                "t".repeat(900),
            )),
        ),
    ]);
    let mut ooo_opt = JsonValue::Array(vec![earlier_ref, target_a, target_t]);
    let mut ooo_leg = ooo_opt.clone();
    let mut ooo_notices = BudgetNotices::default();
    let mut ooo_leg_idx = Vec::new();
    let ooo_limit = canonical_json_len(&ooo_opt, 0, usize::MAX).unwrap() + 100;
    let ro = commit_validated_tool_turn(
        &mut ooo_notices,
        &mut ooo_opt,
        &next_turn,
        &[],
        ooo_limit,
        Deadline::Unlimited,
        &cancel,
    );
    let rl = legacy_commit_tool_turn(&mut ooo_leg_idx, &mut ooo_leg, &next_turn, &[], ooo_limit);
    assert_eq!(ro, rl);
    assert_eq!(ooo_opt, ooo_leg);
    assert!(
        ooo_opt.as_array().unwrap()[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(REPEATED_READ_PREFIX)
    );
}

#[test]
fn large_history_makes_room_once_then_keeps_the_prefix_stable() {
    let cancel = AtomicBool::new(false);
    let mut history = initial_history();
    let mut notices = BudgetNotices::default();
    let mut saw_compaction = false;
    const BUDGET: usize = 192_000;
    for i in 0..40 {
        let turn = make_read_batch_turn(i, 2, 45, 0);
        let before = history.as_array().unwrap().clone();
        let fits = history_pair_len(&history, &turn, &[], BUDGET).is_ok();
        commit_validated_tool_turn(
            &mut notices,
            &mut history,
            &turn,
            &[],
            BUDGET,
            Deadline::Unlimited,
            &cancel,
        )
        .unwrap();
        assert_cache_matches_history(&notices, &history);
        if fits {
            assert!(history.as_array().unwrap().starts_with(&before));
            continue;
        }
        saw_compaction = true;
        assert!(canonical_json_len(&history, 0, BUDGET).unwrap() <= BUDGET - 24_000);
        let items = history.as_array().unwrap();
        assert_eq!(&items[..2], &before[..2]);
        assert_eq!(
            &items[before.len() - 3..before.len()],
            &before[before.len() - 3..]
        );
        let stable = items.clone();
        for j in i + 1..=i + 2 {
            let next = make_read_batch_turn(j, 2, 45, 0);
            commit_validated_tool_turn(
                &mut notices,
                &mut history,
                &next,
                &[],
                BUDGET,
                Deadline::Unlimited,
                &cancel,
            )
            .unwrap();
            assert!(history.as_array().unwrap().starts_with(&stable));
            assert_cache_matches_history(&notices, &history);
        }
        break;
    }
    assert!(saw_compaction);
}

#[test]
fn read_heavy_session_rewrites_the_prefix_less_often_under_the_same_budget() {
    const BUDGET: usize = 192_000;
    let cancel = AtomicBool::new(false);
    let mut history = initial_history();
    let mut legacy = history.clone();
    let mut notices = BudgetNotices::default();
    let mut old_indices = Vec::new();
    let (mut rewrites, mut legacy_rewrites) = (0, 0);
    for i in 0..48 {
        let turn = make_read_batch_turn(i, 2, 45, 0);
        let before = history.clone();
        let old_before = legacy.clone();
        commit_validated_tool_turn(
            &mut notices,
            &mut history,
            &turn,
            &[],
            BUDGET,
            Deadline::Unlimited,
            &cancel,
        )
        .unwrap();
        legacy_commit_tool_turn(&mut old_indices, &mut legacy, &turn, &[], BUDGET).unwrap();
        assert_cache_matches_history(&notices, &history);
        assert!(canonical_json_len(&history, 0, BUDGET).unwrap() <= BUDGET);
        let current = history.as_array().unwrap();
        let other = legacy.as_array().unwrap();
        assert_eq!(&current[current.len() - 3..], &other[other.len() - 3..]);
        rewrites += usize::from(!current.starts_with(before.as_array().unwrap()));
        legacy_rewrites += usize::from(!other.starts_with(old_before.as_array().unwrap()));
    }
    eprintln!("prefix rewrites in 48 batches: {rewrites}, legacy: {legacy_rewrites}");
    assert!(rewrites > 0 && rewrites * 2 <= legacy_rewrites);
}

#[test]
fn large_overflows_keep_early_reads_and_their_folded_notice_on_the_wire() {
    const BUDGET: usize = 192_000;
    let limits = Limits {
        max_turns: 32,
        max_tool_calls: 96,
        max_context_bytes: BUDGET,
    };
    let mut history = initial_history();
    let mut notices = BudgetNotices::default();
    let wire = |history: &JsonValue, notices: &BudgetNotices| {
        let mut view = history.clone();
        crate::model_wire::fold_notices(&mut view, notices.indices());
        crate::model_wire::render_in_place(&mut view);
        view
    };
    let mut anchor = None;
    let mut resets = 0;
    for i in 0..48 {
        let turn = make_read_batch_turn(i, 2, 45, 0);
        let before = history.clone();
        commit_validated_tool_turn(
            &mut notices,
            &mut history,
            &turn,
            &[],
            BUDGET,
            Deadline::Unlimited,
            &AtomicBool::new(false),
        )
        .unwrap();
        if i == 1 {
            append_budget_notice(&mut history, &limits, 6, 48, &mut notices);
            assert_eq!(notices.indices().len(), 1);
            anchor = Some(wire(&history, &notices));
        }
        if !history
            .as_array()
            .unwrap()
            .starts_with(before.as_array().unwrap())
        {
            resets += 1;
            let prefix = anchor.as_ref().unwrap().as_array().unwrap();
            assert!(
                wire(&history, &notices)
                    .as_array()
                    .unwrap()
                    .starts_with(prefix),
                "lost stable prefix at batch {i}"
            );
            assert_cache_matches_history(&notices, &history);
        }
    }
    assert!(resets > 0);
}

#[test]
fn smaller_middle_reserve_keeps_the_longest_prefix_and_recent_pages() {
    const BUDGET: usize = 120_000;
    let cancel = AtomicBool::new(false);
    let mut history = initial_history();
    let mut notices = BudgetNotices::default();
    let mut reads = make_read_batch_turn(0, 0, 0, 0);
    for i in 0..12 {
        let (call, result) = make_read_call(
            i,
            &format!("old-{i}"),
            "file.rs",
            i + 1,
            &"1".repeat(64),
            &"x".repeat(5000),
        );
        reads.tool_calls.push(call);
        reads.tool_results.push(result);
    }
    let commit =
        |history: &mut JsonValue, notices: &mut BudgetNotices, turn: &one_turn::Outcome| {
            commit_validated_tool_turn(
                notices,
                history,
                turn,
                &[],
                BUDGET,
                Deadline::Unlimited,
                &cancel,
            )
            .unwrap();
            assert_cache_matches_history(notices, history);
        };
    commit(&mut history, &mut notices, &reads);
    let before = history.as_array().unwrap().clone();
    let mut next = make_read_batch_turn(20, 1, 1, 0);
    next.content = Some(String::new());
    let base = history_pair_len(&history, &next, &[], BUDGET).unwrap();
    // Five middle pages cannot save 25k. Four suffice for the smaller
    // reserve (16k), leaving the first four and last four pages intact.
    next.content = Some("y".repeat(BUDGET + 1000 - base));
    commit(&mut history, &mut notices, &next);
    let after = history.as_array().unwrap();
    let first = before.len() - 12;
    assert_eq!(&after[..first + 4], &before[..first + 4]);
    assert_eq!(&after[first + 8..before.len()], &before[first + 8..]);
    for msg in &after[first + 4..first + 8] {
        assert!(
            msg.get("content")
                .unwrap()
                .as_str()
                .unwrap()
                .contains(COMPACTED_READ_PREFIX)
        );
    }
    let len = canonical_json_len(&history, 0, BUDGET).unwrap();
    assert!(len <= BUDGET - BUDGET / 8 && len > BUDGET - BUDGET / 5);
}
