// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Stage changes to older reads and commit only when the incoming turn fits.

use super::*;

fn replace_text_in_content(
    old_content: &str,
    text_val_range: Option<(usize, usize)>,
    replacement_text: &str,
) -> Option<String> {
    if let Some((start, end)) = text_val_range {
        debug_assert!(start <= end && end <= old_content.len());
        let esc_len = crate::json::escaped_len(replacement_text, usize::MAX)?;
        let mut out = String::with_capacity(start + esc_len + (old_content.len() - end));
        out.push_str(&old_content[..start]);
        crate::json::escape_str_into(replacement_text, &mut out);
        out.push_str(&old_content[end..]);
        return Some(out);
    }
    let Ok(JsonValue::Object(mut fields)) = json::parse(old_content) else {
        return None;
    };
    let (_, value) = fields.iter_mut().find(|(k, _)| k == "text")?;
    *value = JsonValue::String(replacement_text.to_owned());
    Some(json::stringify(&JsonValue::Object(fields)))
}

// When appending the next tool turn would exceed the context budget, replace
// the body text of older committed `code_read` tool messages with short
// stubs until the new exchange fits. Leaves system/user messages, mutations,
// verification receipts, and any read page referenced by the current turn
// intact. Never runs when the turn already fits, preserving prompt-cache
// prefixes on the fast path.
//
// Operates without cloning `committed`: tracks exact canonical byte deltas in
// O(1) per compacted message and stages edits in memory, mutating `committed`
// and `notices.cache` in place only once the final history fits within budget.
pub(super) fn compact_older_read_history(
    committed: &mut JsonValue,
    prepared: &PreparedTurn<'_>,
    protected_ids: &HashSet<String>,
    budget: usize,
    notices: &mut BudgetNotices,
) -> Option<usize> {
    // A small eviction at the front invalidates almost every cached token.
    // On large histories first try to leave both the prefix and recent reads
    // intact, including folded notices. Staging is atomic. If there is not
    // enough space in the middle, fall back to oldest-first admission.
    if budget >= 96_000 {
        for (strategy, extra) in [
            (Eviction::Middle, (budget / 5).min(40_000)),
            // Try the smaller reserve before dropping the cached prefix.
            (Eviction::Middle, (budget / 8).min(24_000)),
            (Eviction::OldestHalf, (budget / 8).min(24_000)),
        ] {
            if let Some(len) = try_compact(
                committed,
                prepared,
                protected_ids,
                budget - extra,
                notices,
                strategy,
            ) {
                return Some(len);
            }
        }
    }
    try_compact(
        committed,
        prepared,
        protected_ids,
        budget,
        notices,
        Eviction::Required,
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Eviction {
    Middle,
    OldestHalf,
    Required,
}

fn try_compact(
    committed: &mut JsonValue,
    prepared: &PreparedTurn<'_>,
    protected_ids: &HashSet<String>,
    budget: usize,
    notices: &mut BudgetNotices,
    strategy: Eviction,
) -> Option<usize> {
    let base_len = {
        let cache = ensure_len_cache(committed, notices).ok()?;
        cache.canonical_len
    };
    let orig_count = match committed {
        JsonValue::Array(messages) => messages.len(),
        _ => return None,
    };

    let mut cand_len = base_len;
    let mut cand_count = orig_count;

    // 1. Account for removing optional budget notices without mutating yet.
    let mut removed_notices = if strategy == Eviction::Middle {
        Vec::new()
    } else {
        notices.indices.clone()
    };
    removed_notices.sort_unstable();
    removed_notices.dedup();
    if !removed_notices.is_empty() {
        let JsonValue::Array(messages) = &*committed else {
            return None;
        };
        let mut notices_bytes = 0usize;
        for &idx in &removed_notices {
            let msg = messages.get(idx)?;
            let msg_len = canonical_json_len(msg, 1, usize::MAX).ok()?;
            notices_bytes = notices_bytes.checked_add(msg_len)?;
        }
        let next_count = orig_count.checked_sub(removed_notices.len())?;
        let removed_commas = orig_count
            .saturating_sub(1)
            .checked_sub(next_count.saturating_sub(1))?;
        cand_len = cand_len
            .checked_sub(notices_bytes)?
            .checked_sub(removed_commas)?;
        cand_count = next_count;

        if let Ok(final_len) = prepared.total_for(cand_len, cand_count, budget) {
            if let JsonValue::Array(messages) = committed {
                for &idx in removed_notices.iter().rev() {
                    messages.remove(idx);
                }
            }
            if let Some(cache) = &mut notices.cache {
                cache.msg_count = cand_count;
                cache.canonical_len = cand_len;
                cache.shift_indices_after_removals(&removed_notices);
            }
            notices.indices.clear();
            return Some(final_len);
        }
    }

    // 2. Hydrate the read/reference index, then stage compactions with
    // O(1) exact canonical byte deltas per message.
    {
        let cache = notices.cache.as_mut()?;
        cache.ensure_reads_hydrated(committed);
    }

    let JsonValue::Array(messages) = &*committed else {
        return None;
    };
    let cache = notices.cache.as_ref()?;

    let mut staged_edits: Vec<(usize, String)> = Vec::new();
    let mut compacted_positions: Vec<usize> = Vec::new(); // indices into cache.compactable_reads
    let mut compacted_msg_indices: Vec<usize> = Vec::new();
    let mut invalidated_targets: Vec<(String, usize)> = Vec::new();
    let mut compacted_reads: usize = 0;
    let mut saved_bytes: usize = 0;

    let ref_stub = format!("{COMPACTED_READ_PREFIX}(referenced page); re-read the required range.");

    let candidates = &cache.compactable_reads;
    let n = candidates.len();
    let mut range = match strategy {
        Eviction::Required => 0..n,
        _ if n < 8 => return None,
        Eviction::OldestHalf => 0..n / 2,
        Eviction::Middle => {
            // Bound the pinned part by both count and bytes. A single
            // enormous first read must not starve the recent window.
            let mut room = budget / 4;
            let mut start = 0;
            for entry in &candidates[..n / 4] {
                let Some(left) = room.checked_sub(entry.old_content_esc_len) else {
                    break;
                };
                room = left;
                start += 1;
            }
            if start == 0 {
                return None;
            }
            start..n - n.div_ceil(3)
        }
    };
    // Within the middle window work backwards from the protected recent
    // reads. Stop as soon as the turn fits to keep the longest prior prefix.
    let middle = strategy == Eviction::Middle;
    while let Some(pos) = if middle {
        range.next_back()
    } else {
        range.next()
    } {
        let entry = &candidates[pos];
        if protected_ids.contains(&entry.call_id) {
            continue;
        }
        let stub = format!(
            "{COMPACTED_READ_PREFIX}({} bytes for {}) to fit context budget; re-read a specific line range if needed.",
            entry.orig_text_len, entry.path_label
        );
        if stub.len() >= entry.orig_text_len {
            continue;
        }
        let Some(old_content) = messages[entry.msg_idx]
            .get("content")
            .and_then(JsonValue::as_str)
        else {
            continue;
        };
        let Some(new_content) = replace_text_in_content(old_content, entry.text_val_range, &stub)
        else {
            continue;
        };
        if new_content.len() >= old_content.len() {
            continue;
        }
        let new_content_esc_len = crate::json::escaped_len(&new_content, usize::MAX)?;
        let delta = old_content.len() - new_content.len();

        cand_len = cand_len
            .checked_sub(entry.old_content_esc_len)?
            .checked_add(new_content_esc_len)?;
        staged_edits.push((entry.msg_idx, new_content));
        compacted_positions.push(pos);
        compacted_msg_indices.push(entry.msg_idx);
        compacted_reads += 1;
        saved_bytes += delta;

        // Invalidate only later tool messages that reference `entry.call_id`.
        if let Some(refs) = cache.read_refs.get(&entry.call_id) {
            let mut any_invalidated = false;
            for r in refs {
                if r.msg_idx <= entry.msg_idx {
                    continue;
                }
                let Some(old_ref_content) = messages[r.msg_idx]
                    .get("content")
                    .and_then(JsonValue::as_str)
                else {
                    continue;
                };
                let Some(new_ref_content) =
                    replace_text_in_content(old_ref_content, r.text_val_range, &ref_stub)
                else {
                    continue;
                };
                let new_ref_esc_len = crate::json::escaped_len(&new_ref_content, usize::MAX)?;
                cand_len = cand_len
                    .checked_sub(r.old_content_esc_len)?
                    .checked_add(new_ref_esc_len)?;
                staged_edits.push((r.msg_idx, new_ref_content));
                any_invalidated = true;
            }
            if any_invalidated {
                invalidated_targets.push((entry.call_id.clone(), entry.msg_idx));
            }
        }

        if let Ok(final_len) = prepared.total_for(cand_len, cand_count, budget) {
            // Commit staged edits in place BEFORE removing notice indices so
            // pre-removal indices remain valid.
            if let JsonValue::Array(messages_mut) = committed {
                for (msg_idx, new_content) in staged_edits {
                    if let JsonValue::Object(fields) = &mut messages_mut[msg_idx]
                        && let Some((_, value)) = fields.iter_mut().find(|(k, _)| k == "content")
                    {
                        *value = JsonValue::String(new_content);
                    }
                }
                for &idx in removed_notices.iter().rev() {
                    messages_mut.remove(idx);
                }
            }

            if let Some(cache_mut) = &mut notices.cache {
                // Remove highest indices first. Middle already visits them
                // in descending order, even when protected reads were skipped.
                if !middle {
                    compacted_positions.reverse();
                }
                for pos in compacted_positions {
                    cache_mut.compactable_reads.remove(pos);
                }
                for msg_idx in compacted_msg_indices {
                    cache_mut.remove_read_page(msg_idx);
                }
                for (target_id, after_idx) in invalidated_targets {
                    if let Some(refs) = cache_mut.read_refs.get_mut(&target_id) {
                        refs.retain(|r| r.msg_idx <= after_idx);
                        if refs.is_empty() {
                            cache_mut.read_refs.remove(&target_id);
                        }
                    }
                }
                cache_mut.msg_count = cand_count;
                cache_mut.canonical_len = cand_len;
                cache_mut.shift_indices_after_removals(&removed_notices);
            }

            if !removed_notices.is_empty() {
                notices.indices.clear();
            }
            crate::telemetry::emit(
                "history_compacted",
                &[
                    ("compacted_reads", crate::telemetry::number(compacted_reads)),
                    ("saved_bytes", crate::telemetry::number(saved_bytes)),
                ],
            );
            return Some(final_len);
        }
    }

    None
}
