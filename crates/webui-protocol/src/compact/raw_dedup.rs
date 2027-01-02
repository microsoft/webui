// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Wire-compatible build-time deduplication of repeated static HTML spans
//! inside `Fragment::Raw` instructions.
//!
//! `webui-parser` expands `<template w-inline>` / `<template w-inline="host">`
//! macros and coalesces adjacent static HTML into caller-specific `Raw` strings.
//! Identical mid-chunk or suffix HTML spans (such as repeated `<svg><path d="...">`
//! icons or expanded `w-inline` skeletons/setting rows) therefore defeat both
//! exact `StringPool` interning and adjacent prefix sharing.
//!
//! This pass finds maximal repeated HTML tag-boundary spans in deterministic
//! `O(N)` time (zero recursion, zero regex) and splits them into separate
//! `Fragment::Raw` operations **only** when the split strictly reduces both
//! wire bytes and total retained runtime RAM (`StringPool` + offsets +
//! 12-byte `CompactOp` arena).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::encode::{
    collect_named_root_ids, count_fragment_list_non_raw_strings, count_fragment_list_strings,
    count_fragment_list_strings_body_only, count_shell_external_route_boundary_strings,
};
use super::encode_tables::collect_catalog_strings;
use super::string_pool::StringPoolBuilder;
use super::CompactProtocol;
use crate::ir::web_ui_fragment::Fragment;
use crate::ir::{FragmentList, WebUIProtocol};
use crate::WebUIFragment;

/// Minimum byte length of an extracted repeated HTML span.
const MIN_SPAN_BYTES: usize = 48;

/// Required `StringPool` byte savings per extra `CompactOp::Raw` emitted.
/// Exceeds the 12-byte `CompactOp` + 4-byte pool offset runtime RAM cost so
/// every accepted split strictly reduces both wire size and retained memory.
const RAM_COST_PER_OP: usize = 24;

/// Fixed per-span overhead margin (bytes) before splitting a repeated span.
const SPAN_FIXED_OVERHEAD: usize = 32;

/// Maximum fixed-point passes so multi-stage splits converge idempotently.
const MAX_DEDUP_PASSES: usize = 4;

/// Deduplicate repeated static HTML tag-boundary spans across all eligible
/// `Fragment::Raw` instructions in `ir` (wire-compatible with `WUP2` v4).
pub fn deduplicate_raw_fragments(ir: &mut WebUIProtocol) {
    for _ in 0..MAX_DEDUP_PASSES {
        if !deduplicate_raw_fragments_once(ir) {
            break;
        }
    }
}

fn encoded_wire_len(ir: &WebUIProtocol) -> Option<usize> {
    CompactProtocol::from_ir(ir)
        .and_then(|compact| compact.to_bytes())
        .ok()
        .map(|bytes| bytes.len())
}

fn deduplicate_raw_fragments_once(ir: &mut WebUIProtocol) -> bool {
    let (slot_keys, pinned) = collect_eligible_keys_and_pinned(ir);

    let mut raw_freq: HashMap<String, usize> = HashMap::new();
    for key in &slot_keys {
        let Some(list) = ir.fragments.get(key) else {
            continue;
        };
        if slot_has_shadow_styles(list) {
            continue;
        }
        for (idx, frag) in list.fragments.iter().enumerate() {
            if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
                if pinned.count_of(&raw.value) == 0
                    && is_eligible_raw(&list.fragments, idx, &raw.value)
                {
                    *raw_freq.entry(raw.value.clone()).or_insert(0) += 1;
                }
            }
        }
    }

    if raw_freq.is_empty() {
        return false;
    }

    let mut entries: Vec<(String, usize)> = raw_freq.into_iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let split_map = compute_split_map(&entries);
    if split_map.is_empty() {
        return false;
    }

    let before_wire = encoded_wire_len(ir);
    let mut backups: Vec<(String, FragmentList)> = Vec::new();
    for key in &slot_keys {
        let Some(list) = ir.fragments.get_mut(key) else {
            continue;
        };
        if slot_has_shadow_styles(list) || !list_has_matching_split(list, &split_map) {
            continue;
        }
        backups.push((key.clone(), list.clone()));
        apply_splits_to_list(list, &split_map);
    }
    if backups.is_empty() {
        return false;
    }

    // Verify actual encoded WUP2 wire size strictly improved (guards against
    // disrupting existing adjacent-prefix sharing or crossing the 256-string threshold).
    if let (Some(before), Some(after)) = (before_wire, encoded_wire_len(ir)) {
        if after >= before {
            for (key, original) in backups {
                ir.fragments.insert(key, original);
            }
            return false;
        }
    }
    true
}

/// Collect deterministically sorted non-template slot keys plus every string
/// retained in `StringPool` by catalog metadata, named roots, non-`Raw` ops,
/// or excluded/ineligible `Raw` ops (so splitting an eligible `Raw` never
/// retains both the original string and its pieces).
fn collect_eligible_keys_and_pinned(ir: &WebUIProtocol) -> (Vec<String>, StringPoolBuilder) {
    let attr_templates = collect_attr_template_slots(ir);
    let frag_keys: Vec<&str> = ir.fragments.keys().map(String::as_str).collect();
    let (named_set, _) = collect_named_root_ids(ir, &frag_keys);

    let mut pinned = StringPoolBuilder::default();
    collect_catalog_strings(ir, &mut pinned);

    let mut slot_keys = Vec::with_capacity(ir.fragments.len());
    for (key, list) in &ir.fragments {
        if named_set.contains(key.as_str()) {
            pinned.count(key);
        }
        count_fragment_list_non_raw_strings(list, true, &mut pinned);
        let excluded_slot = attr_templates.contains(key.as_str()) || slot_has_shadow_styles(list);
        if !excluded_slot {
            slot_keys.push(key.clone());
        }
        for (idx, frag) in list.fragments.iter().enumerate() {
            if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
                if excluded_slot || !is_eligible_raw(&list.fragments, idx, &raw.value) {
                    pinned.count(&raw.value);
                }
            }
        }
    }
    slot_keys.sort_unstable();
    (slot_keys, pinned)
}

/// Re-coalesce adjacent `Fragment::Raw` instructions across all shards in one
/// pass when neither side has any other consumer in that shard's `StringPool`
/// (including non-`Raw` ops, and for shell bucket `0`, global catalog/route/boundary
/// strings).
///
/// `shard_buckets[0]` must be the shell (`owner_shard == 0`) slot list;
/// `shard_buckets[1..]` are isolated non-shell shards.
pub fn coalesce_unshared_raw_for_shards(
    ir: &WebUIProtocol,
    shard_buckets: &[Vec<&str>],
) -> HashMap<String, FragmentList> {
    let attr_templates = collect_attr_template_slots(ir);
    let mut overrides = HashMap::new();
    for (bucket_idx, shard_slot_ids) in shard_buckets.iter().enumerate() {
        if !shard_slot_ids.is_empty() {
            coalesce_shard_bucket(
                ir,
                bucket_idx == 0,
                shard_slot_ids,
                &attr_templates,
                &mut overrides,
            );
        }
    }
    overrides
}

fn coalesce_shard_bucket(
    ir: &WebUIProtocol,
    is_shell: bool,
    shard_slot_ids: &[&str],
    attr_templates: &HashSet<&str>,
    overrides: &mut HashMap<String, FragmentList>,
) {
    let pool_counts = build_shard_pool_counts(ir, is_shell, shard_slot_ids, None);
    let before_unique = pool_counts.unique_len();

    let mut bucket_overrides: HashMap<String, FragmentList> = HashMap::new();
    let mut saved_ops = 0usize;
    for &id in shard_slot_ids {
        if attr_templates.contains(id) {
            continue;
        }
        let Some(list) = ir.fragments.get(id) else {
            continue;
        };
        if slot_has_shadow_styles(list) || !has_mergeable_raw_pair(list, &pool_counts) {
            continue;
        }
        let mut merged: Vec<WebUIFragment> = Vec::with_capacity(list.fragments.len());
        let mut prev_can_merge = false;
        for (idx, frag) in list.fragments.iter().enumerate() {
            if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
                let after_streaming_root = preceded_by_streaming_root(&list.fragments, idx);
                let is_singleton = raw.value.is_empty() || pool_counts.count_of(&raw.value) <= 1;
                if !after_streaming_root && is_singleton && prev_can_merge {
                    if let Some(WebUIFragment {
                        fragment: Some(Fragment::Raw(prev)),
                    }) = merged.last_mut()
                    {
                        prev.value.push_str(&raw.value);
                        saved_ops += 1;
                        continue;
                    }
                }
                merged.push(frag.clone());
                prev_can_merge = !after_streaming_root && is_singleton;
            } else {
                merged.push(frag.clone());
                prev_can_merge = false;
            }
        }
        bucket_overrides.insert(
            id.to_owned(),
            FragmentList {
                fragments: merged,
                contains_boundary: list.contains_boundary,
            },
        );
    }

    if bucket_overrides.is_empty() {
        return;
    }

    // If this shard was eligible for sparse prefix sharing (>= 256 strings),
    // verify coalescing did not enlarge the encoded StringPool + op stream
    // (for instance by crossing below the 256-string threshold).
    if before_unique >= 256 {
        let after_counts =
            build_shard_pool_counts(ir, is_shell, shard_slot_ids, Some(&bucket_overrides));
        if let (Some(before_pool), Some(after_pool)) = (
            encoded_pool_len(pool_counts),
            encoded_pool_len(after_counts),
        ) {
            if after_pool >= before_pool.saturating_add(saved_ops.saturating_mul(2)) {
                return;
            }
        }
    }

    overrides.extend(bucket_overrides);
}

fn build_shard_pool_counts(
    ir: &WebUIProtocol,
    is_shell: bool,
    shard_slot_ids: &[&str],
    overrides: Option<&HashMap<String, FragmentList>>,
) -> StringPoolBuilder {
    let mut spb = StringPoolBuilder::default();
    if is_shell {
        collect_catalog_strings(ir, &mut spb);
        let frag_keys: Vec<&str> = ir.fragments.keys().map(String::as_str).collect();
        let (named_set, _) = collect_named_root_ids(ir, &frag_keys);
        let shell_set: HashSet<&str> = shard_slot_ids.iter().copied().collect();
        for (id, list) in &ir.fragments {
            if named_set.contains(id.as_str()) {
                spb.count(id);
            }
            if shell_set.contains(id.as_str()) {
                let effective = overrides.and_then(|map| map.get(id)).unwrap_or(list);
                count_fragment_list_strings(effective, &mut spb);
            } else {
                count_shell_external_route_boundary_strings(list, &mut spb);
            }
        }
    } else {
        for &id in shard_slot_ids {
            let Some(list) = overrides
                .and_then(|map| map.get(id))
                .or_else(|| ir.fragments.get(id))
            else {
                continue;
            };
            count_fragment_list_strings_body_only(list, &mut spb);
        }
    }
    spb
}

fn encoded_pool_len(spb: StringPoolBuilder) -> Option<usize> {
    let (pool, _, _) = spb.finish().ok()?;
    let mut buf = Vec::new();
    pool.encode(&mut buf).ok()?;
    Some(buf.len())
}

fn has_mergeable_raw_pair(list: &FragmentList, pool_counts: &StringPoolBuilder) -> bool {
    let mut prev_singleton = false;
    for (idx, frag) in list.fragments.iter().enumerate() {
        if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
            let after_sr = preceded_by_streaming_root(&list.fragments, idx);
            let is_singleton =
                !after_sr && (raw.value.is_empty() || pool_counts.count_of(&raw.value) <= 1);
            if is_singleton && prev_singleton {
                return true;
            }
            prev_singleton = is_singleton;
        } else {
            prev_singleton = false;
        }
    }
    false
}

fn collect_attr_template_slots(ir: &WebUIProtocol) -> HashSet<&str> {
    let mut templates = HashSet::new();
    for list in ir.fragments.values() {
        for frag in &list.fragments {
            if let Some(Fragment::Attribute(attr)) = frag.fragment.as_ref() {
                if !attr.template.is_empty() {
                    templates.insert(attr.template.as_str());
                }
            }
        }
    }
    templates
}

fn is_structural_signal_prefix(frag: &WebUIFragment, prefix: &str) -> bool {
    let Some(Fragment::Signal(sig)) = frag.fragment.as_ref() else {
        return false;
    };
    if !sig.raw || sig.raw_text_context {
        return false;
    }
    let Some(rest) = sig.value.strip_prefix("}}}webui:") else {
        return false;
    };
    rest.starts_with(prefix)
}

fn slot_has_shadow_styles(list: &FragmentList) -> bool {
    list.fragments
        .iter()
        .any(|f| is_structural_signal_prefix(f, "shadow_styles:"))
}

fn preceded_by_streaming_root(frags: &[WebUIFragment], idx: usize) -> bool {
    idx > 0 && is_structural_signal_prefix(&frags[idx - 1], "streaming_root:")
}

fn is_eligible_raw(frags: &[WebUIFragment], idx: usize, value: &str) -> bool {
    value.len() >= MIN_SPAN_BYTES
        && value.contains('<')
        && !preceded_by_streaming_root(frags, idx)
        && !contains_raw_text_tag(value.as_bytes())
}

fn contains_raw_text_tag(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            return false;
        };
        let pos = i + rel + 1;
        let rest = &bytes[pos..];
        if starts_with_tag_ci(rest, b"script")
            || starts_with_tag_ci(rest, b"style")
            || starts_with_tag_ci(rest, b"textarea")
            || starts_with_tag_ci(rest, b"title")
        {
            return true;
        }
        i = pos;
    }
    false
}

fn starts_with_tag_ci(rest: &[u8], tag: &[u8]) -> bool {
    rest.len() > tag.len()
        && rest[..tag.len()].eq_ignore_ascii_case(tag)
        && matches!(rest[tag.len()], b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'>')
}

/// Tokenize `s` into non-empty HTML tag/text spans split strictly at `<` and
/// immediately after `>` outside attribute quotes and HTML comments.
///
/// Any leading UTF-8 BOM + ASCII whitespace + `<!DOCTYPE ...>` declaration is
/// kept as a single atomic token 0 so `doctype_prefix_end` always finds it on
/// `fragments[0]`. Any unclosed trailing opening tag (`<tag ...` with no
/// closing `>`) is excluded so component/attribute/streaming opening tags are
/// never split.
fn tokenize_html(s: &str) -> Vec<(usize, usize)> {
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0;

    if let Some(doctype_end) = leading_doctype_token_end(bytes) {
        tokens.push((0, doctype_end));
        i = doctype_end;
    }

    while i < n {
        if bytes[i] == b'<' {
            let start = i;
            if bytes[i..].starts_with(b"<!--") {
                let end = crate::html_scan::find_comment_end(bytes, i + 4);
                tokens.push((start, end));
                i = end;
                continue;
            }
            let Some(end) = scan_tag_end(bytes, i + 1) else {
                // Unclosed trailing opening tag: stop here so it stays intact.
                break;
            };
            tokens.push((start, end));
            i = end;
        } else {
            let start = i;
            let next = bytes[i..]
                .iter()
                .position(|&b| b == b'<')
                .map_or(n, |p| i + p);
            tokens.push((start, next));
            i = next;
        }
    }
    tokens
}

fn leading_doctype_token_end(bytes: &[u8]) -> Option<usize> {
    let mut pos = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let rest = bytes.get(pos..)?;
    if rest.len() < 9 || !rest[..9].eq_ignore_ascii_case(b"<!doctype") {
        return None;
    }
    if rest
        .get(9)
        .is_some_and(|&b| !b.is_ascii_whitespace() && b != b'>')
    {
        return None;
    }
    scan_tag_end(bytes, pos + 9)
}

fn scan_tag_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut quote: u8 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

struct TokenizedEntry {
    spans: Vec<(usize, usize)>,
    tok_ids: Vec<u32>,
}

#[derive(Clone, Copy)]
struct CandidateRun {
    entry_idx: usize,
    tok_start: usize,
    tok_end: usize,
    byte_start: usize,
    byte_end: usize,
}

fn compute_split_map(entries: &[(String, usize)]) -> HashMap<String, Vec<String>> {
    let mut intern: HashMap<&str, u32> = HashMap::new();
    let mut tok_counts: Vec<u32> = Vec::new();
    let mut bigram_counts: HashMap<(u32, u32), u32> = HashMap::new();
    let mut tokenized: Vec<Option<TokenizedEntry>> = Vec::with_capacity(entries.len());

    for (s, freq) in entries {
        if RAM_COST_PER_OP.saturating_mul(*freq) >= s.len() {
            tokenized.push(None);
            continue;
        }
        let spans = tokenize_html(s);
        if spans.is_empty() {
            tokenized.push(None);
            continue;
        }
        if spans.len() == 1 {
            // Still record standalone single-token Raw strings so embedded
            // occurrences inside multi-token Raw strings see count >= 2.
            let (a, b) = spans[0];
            let piece = &s[a..b];
            if let Some(&existing) = intern.get(piece) {
                tok_counts[existing as usize] = tok_counts[existing as usize].saturating_add(1);
            } else if let Ok(new_id) = u32::try_from(tok_counts.len()) {
                intern.insert(piece, new_id);
                tok_counts.push(1);
            }
            tokenized.push(None);
            continue;
        }
        let mut tok_ids = Vec::with_capacity(spans.len());
        let mut prev_id: Option<u32> = None;
        for &(a, b) in &spans {
            let piece = &s[a..b];
            let id = if let Some(&existing) = intern.get(piece) {
                tok_counts[existing as usize] = tok_counts[existing as usize].saturating_add(1);
                existing
            } else {
                let Ok(new_id) = u32::try_from(tok_counts.len()) else {
                    return HashMap::new();
                };
                intern.insert(piece, new_id);
                tok_counts.push(1);
                new_id
            };
            if let Some(prev) = prev_id {
                *bigram_counts.entry((prev, id)).or_insert(0) += 1;
            }
            prev_id = Some(id);
            tok_ids.push(id);
        }
        tokenized.push(Some(TokenizedEntry { spans, tok_ids }));
    }

    let mut raw_runs = Vec::new();
    for (entry_idx, tok_opt) in tokenized.iter().enumerate() {
        let Some(tok) = tok_opt else {
            continue;
        };
        collect_entry_runs(entry_idx, tok, &tok_counts, &bigram_counts, &mut raw_runs);
    }

    let refined = refine_singleton_runs(&raw_runs, entries, &tokenized, &bigram_counts);
    select_and_build_splits(entries, &refined)
}

fn collect_entry_runs(
    entry_idx: usize,
    tok: &TokenizedEntry,
    tok_counts: &[u32],
    bigram_counts: &HashMap<(u32, u32), u32>,
    out: &mut Vec<CandidateRun>,
) {
    let mut run_start: Option<usize> = None;
    let mut run_freq: u32 = 0;
    for j in 0..tok.tok_ids.len() {
        let cur_id = tok.tok_ids[j];
        let cur_c = tok_counts[cur_id as usize];
        if cur_c < 2 {
            if let Some(st) = run_start.take() {
                push_run_if_long(entry_idx, tok, st, j, out);
            }
            continue;
        }
        if let Some(st) = run_start {
            let prev_id = tok.tok_ids[j - 1];
            let prev_c = tok_counts[prev_id as usize];
            let bc = bigram_counts.get(&(prev_id, cur_id)).copied().unwrap_or(0);
            let run_bytes = tok.spans[j - 1].1 - tok.spans[st].0;
            if bc < run_freq && (run_bytes >= MIN_SPAN_BYTES || bc < prev_c.min(cur_c)) {
                push_run_if_long(entry_idx, tok, st, j, out);
                run_start = Some(j);
                run_freq = cur_c;
            } else {
                run_freq = run_freq.min(bc);
            }
        } else {
            run_start = Some(j);
            run_freq = cur_c;
        }
    }
    if let Some(st) = run_start {
        push_run_if_long(entry_idx, tok, st, tok.tok_ids.len(), out);
    }
}

fn push_run_if_long(
    entry_idx: usize,
    tok: &TokenizedEntry,
    tok_start: usize,
    tok_end: usize,
    out: &mut Vec<CandidateRun>,
) {
    if tok_end <= tok_start {
        return;
    }
    let byte_start = tok.spans[tok_start].0;
    let byte_end = tok.spans[tok_end - 1].1;
    if byte_end - byte_start >= MIN_SPAN_BYTES {
        out.push(CandidateRun {
            entry_idx,
            tok_start,
            tok_end,
            byte_start,
            byte_end,
        });
    }
}

fn refine_singleton_runs(
    raw_runs: &[CandidateRun],
    entries: &[(String, usize)],
    tokenized: &[Option<TokenizedEntry>],
    bigram_counts: &HashMap<(u32, u32), u32>,
) -> Vec<CandidateRun> {
    let mut text_counts: HashMap<&str, usize> = HashMap::with_capacity(raw_runs.len());
    for (s, _) in entries {
        *text_counts.entry(s.as_str()).or_insert(0) += 1;
    }
    for run in raw_runs {
        let s = &entries[run.entry_idx].0;
        if run.byte_start == 0 && run.byte_end == s.len() {
            continue;
        }
        *text_counts
            .entry(&s[run.byte_start..run.byte_end])
            .or_insert(0) += 1;
    }

    let mut out = Vec::with_capacity(raw_runs.len());
    for &run in raw_runs {
        let s = &entries[run.entry_idx].0;
        if run.byte_start == 0 && run.byte_end == s.len() {
            continue;
        }
        let text = &s[run.byte_start..run.byte_end];
        if text_counts.get(text).copied().unwrap_or(0) >= 2 {
            out.push(run);
            continue;
        }
        if run.tok_end - run.tok_start <= 1 {
            continue;
        }
        let Some(tok) = tokenized[run.entry_idx].as_ref() else {
            continue;
        };
        let mut min_bc = u32::MAX;
        let mut cut = 0usize;
        for j in run.tok_start..run.tok_end - 1 {
            let bc = bigram_counts
                .get(&(tok.tok_ids[j], tok.tok_ids[j + 1]))
                .copied()
                .unwrap_or(0);
            if bc < min_bc {
                min_bc = bc;
                cut = j + 1;
            }
        }
        if cut > run.tok_start && cut < run.tok_end {
            push_run_if_long(run.entry_idx, tok, run.tok_start, cut, &mut out);
            push_run_if_long(run.entry_idx, tok, cut, run.tok_end, &mut out);
        }
    }
    out
}

fn select_and_build_splits(
    entries: &[(String, usize)],
    runs: &[CandidateRun],
) -> HashMap<String, Vec<String>> {
    let existing_exact: HashSet<&str> = entries.iter().map(|(s, _)| s.as_str()).collect();
    let mut by_text: HashMap<&str, Vec<CandidateRun>> = HashMap::new();
    for &run in runs {
        let s = &entries[run.entry_idx].0;
        if run.byte_start == 0 && run.byte_end == s.len() {
            continue;
        }
        by_text
            .entry(&s[run.byte_start..run.byte_end])
            .or_default()
            .push(run);
    }

    // Score each candidate span deterministically and accept profitable ones
    // in descending net-savings order without overlapping cuts in any string.
    let mut scored: Vec<(usize, &str, Vec<CandidateRun>)> = Vec::new();
    for (text, occs) in by_text {
        let span_len = text.len();
        let filtered = filter_profitable_occurrences(span_len, &occs, entries);
        let already_exact = usize::from(existing_exact.contains(text));
        let total_occ = filtered.len() + already_exact;
        if total_occ < 2 || filtered.is_empty() {
            continue;
        }
        let delta_ops: usize = filtered
            .iter()
            .map(|r| occurrence_extra_ops(r, entries))
            .sum();
        let saved_blob = span_len.saturating_mul(total_occ - 1);
        let cost = RAM_COST_PER_OP
            .saturating_mul(delta_ops)
            .saturating_add(SPAN_FIXED_OVERHEAD);
        if saved_blob > cost {
            scored.push((saved_blob - cost, text, filtered));
        }
    }

    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));

    let mut chosen: Vec<BTreeMap<usize, usize>> = vec![BTreeMap::new(); entries.len()];
    for (_, text, occs) in scored {
        let non_overlapping: Vec<CandidateRun> = occs
            .into_iter()
            .filter(|run| !overlaps_chosen(&chosen[run.entry_idx], run.byte_start, run.byte_end))
            .collect();
        let total_occ = non_overlapping.len() + usize::from(existing_exact.contains(text));
        if total_occ < 2 || non_overlapping.is_empty() {
            continue;
        }
        let delta_ops: usize = non_overlapping
            .iter()
            .map(|r| occurrence_extra_ops(r, entries))
            .sum();
        let saved_blob = text.len().saturating_mul(total_occ - 1);
        let cost = RAM_COST_PER_OP
            .saturating_mul(delta_ops)
            .saturating_add(SPAN_FIXED_OVERHEAD);
        if saved_blob <= cost {
            continue;
        }
        for run in non_overlapping {
            if !overlaps_chosen(&chosen[run.entry_idx], run.byte_start, run.byte_end) {
                chosen[run.entry_idx].insert(run.byte_start, run.byte_end);
            }
        }
    }

    let mut split_map = HashMap::new();
    for (idx, cuts) in chosen.into_iter().enumerate() {
        if cuts.is_empty() {
            continue;
        }
        let s = &entries[idx].0;
        let mut pieces = Vec::with_capacity(cuts.len() * 2 + 1);
        let mut pos = 0usize;
        for (start, end) in cuts {
            if start > pos {
                pieces.push(s[pos..start].to_owned());
            }
            pieces.push(s[start..end].to_owned());
            pos = end;
        }
        if pos < s.len() {
            pieces.push(s[pos..].to_owned());
        }
        if pieces.len() > 1 {
            split_map.insert(s.clone(), pieces);
        }
    }
    split_map
}

/// O(log K) disjoint interval overlap check against sorted non-overlapping
/// half-open `[start, end)` intervals in `cuts`.
fn overlaps_chosen(cuts: &BTreeMap<usize, usize>, start: usize, end: usize) -> bool {
    cuts.range(..end)
        .next_back()
        .is_some_and(|(_, &prev_end)| prev_end > start)
}

fn occurrence_extra_ops(run: &CandidateRun, entries: &[(String, usize)]) -> usize {
    let (s, freq) = &entries[run.entry_idx];
    let per_ref = usize::from(run.byte_start > 0) + usize::from(run.byte_end < s.len());
    per_ref.saturating_mul(*freq)
}

/// Drop occurrences inside high-frequency already-interned `Raw` strings whose
/// individual op-arena cost would exceed their string-pool savings.
fn filter_profitable_occurrences(
    span_len: usize,
    occs: &[CandidateRun],
    entries: &[(String, usize)],
) -> Vec<CandidateRun> {
    let mut per_entry: HashMap<usize, (usize, usize)> = HashMap::new();
    for run in occs {
        let entry = per_entry.entry(run.entry_idx).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(occurrence_extra_ops(run, entries));
    }
    occs.iter()
        .copied()
        .filter(|run| {
            let Some(&(count_in_str, extra_ops)) = per_entry.get(&run.entry_idx) else {
                return false;
            };
            span_len.saturating_mul(count_in_str) > RAM_COST_PER_OP.saturating_mul(extra_ops)
        })
        .collect()
}

fn list_has_matching_split(list: &FragmentList, split_map: &HashMap<String, Vec<String>>) -> bool {
    list.fragments.iter().enumerate().any(|(idx, frag)| {
        matches!(frag.fragment.as_ref(), Some(Fragment::Raw(raw))
            if !preceded_by_streaming_root(&list.fragments, idx)
                && split_map.contains_key(&raw.value))
    })
}

fn apply_splits_to_list(list: &mut FragmentList, split_map: &HashMap<String, Vec<String>>) {
    let original = std::mem::take(&mut list.fragments);
    let mut out = Vec::with_capacity(original.len() + 4);
    for (idx, frag) in original.iter().enumerate() {
        if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
            if !preceded_by_streaming_root(&original, idx) {
                if let Some(pieces) = split_map.get(&raw.value) {
                    for piece in pieces {
                        out.push(WebUIFragment::raw(piece.clone()));
                    }
                    continue;
                }
            }
        }
        out.push(frag.clone());
    }
    list.fragments = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_svg(seed: usize, len: usize) -> String {
        let path: String = (0..len)
            .map(|i| char::from(b'A' + ((seed + i) % 20) as u8))
            .collect();
        format!(r#"<svg viewBox="0 0 24 24"><path d="M0 0{path}Z"></path></svg>"#)
    }

    #[test]
    fn deduplicates_mid_chunk_svgs_and_is_idempotent() -> crate::Result<()> {
        let svg = make_svg(1, 180);
        let mut fragments = HashMap::new();
        for i in 0..4 {
            fragments.insert(
                format!("panel-{i}"),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![
                        WebUIFragment::raw(format!(
                            r#"<div class="p-{i}"><button data-id="{i}">{svg}<span>Go {i}</span></button>"#
                        )),
                        WebUIFragment::signal("label", false),
                        WebUIFragment::raw("</div>"),
                    ],
                },
            );
        }
        let mut proto = WebUIProtocol::new(fragments);
        let before_bytes = proto.to_bytes()?;

        deduplicate_raw_fragments(&mut proto);
        let after_bytes = proto.to_bytes()?;
        assert!(
            after_bytes.len() < before_bytes.len() - 400,
            "expected >400 B savings, got {} -> {}",
            before_bytes.len(),
            after_bytes.len()
        );

        // Exact HTML concatenation parity per slot.
        for i in 0..4 {
            let list = &proto.fragments[&format!("panel-{i}")];
            let mut joined = String::new();
            for f in &list.fragments {
                if let Some(Fragment::Raw(r)) = f.fragment.as_ref() {
                    joined.push_str(&r.value);
                } else {
                    break;
                }
            }
            assert_eq!(
                joined,
                format!(
                    r#"<div class="p-{i}"><button data-id="{i}">{svg}<span>Go {i}</span></button>"#
                )
            );
        }

        // Running a second time must be 100% idempotent.
        let snapshot = proto.fragments.clone();
        deduplicate_raw_fragments(&mut proto);
        assert_eq!(proto.fragments, snapshot);
        assert_eq!(proto.to_bytes()?, after_bytes);
        Ok(())
    }

    #[test]
    fn preserves_unclosed_opening_tags_and_shadow_styles_and_streaming_root() {
        let big = format!(
            r#"<div class="sk-box" data-surface="placeholder">{}</div>"#,
            "<span>line</span>".repeat(12)
        );
        let mut fragments = HashMap::new();
        // Unclosed trailing component tag must stay intact.
        fragments.insert(
            "a".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw(format!(r#"<section class="a">{big}<my-comp data-x="1""#)),
                    WebUIFragment::signal("}}}webui:streaming_root:my-comp", true),
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-comp"),
                ],
            },
        );
        fragments.insert(
            "b".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw(format!(r#"<section class="b">{big}<my-comp data-x="2""#)),
                    WebUIFragment::signal("}}}webui:streaming_root:my-comp", true),
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-comp"),
                ],
            },
        );
        // Shadow-styles 3-op pattern must remain untouched.
        fragments.insert(
            "my-comp".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw(format!(r#"<template shadowrootmode="open">{big}"#)),
                    WebUIFragment::signal("}}}webui:shadow_styles:my-comp", true),
                    WebUIFragment::raw(format!(r#"{big}</template>"#)),
                ],
            },
        );

        let mut proto = WebUIProtocol::new(fragments);
        deduplicate_raw_fragments(&mut proto);

        assert_eq!(proto.fragments["my-comp"].fragments.len(), 3);
        for key in ["a", "b"] {
            let frags = &proto.fragments[key].fragments;
            let Some(sr_pos) = frags
                .iter()
                .position(|f| is_structural_signal_prefix(f, "streaming_root:"))
            else {
                panic!("streaming_root preserved");
            };
            assert!(matches!(
                frags[sr_pos + 1].fragment.as_ref(),
                Some(Fragment::Raw(r)) if r.value == ">"
            ));
            assert!(matches!(
                frags[sr_pos - 1].fragment.as_ref(),
                Some(Fragment::Raw(r)) if r.value.contains("<my-comp ")
            ));
        }
    }

    #[test]
    fn coalesces_shard_singleton_adjacent_raw_ops() {
        let svg = make_svg(3, 180);
        let mut fragments = HashMap::new();
        fragments.insert(
            "alpha".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw(r#"<div class="a">"#),
                    WebUIFragment::raw(svg.clone()),
                    WebUIFragment::raw("</div>"),
                ],
            },
        );
        fragments.insert(
            "beta".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw(r#"<div class="b">"#),
                    WebUIFragment::raw(svg.clone()),
                    WebUIFragment::raw("</div>"),
                ],
            },
        );
        let proto = WebUIProtocol::new(fragments);
        let overrides = coalesce_unshared_raw_for_shards(&proto, &[Vec::new(), vec!["alpha"]]);
        assert_eq!(overrides["alpha"].fragments.len(), 1);
        assert!(matches!(
            overrides["alpha"].fragments[0].fragment.as_ref(),
            Some(Fragment::Raw(r)) if r.value == format!(r#"<div class="a">{svg}</div>"#)
        ));
    }

    #[test]
    fn reuses_standalone_single_token_raw_and_skips_raw_text_tags_and_hot_strings() {
        let path_tag = format!(
            r#"<path fill="currentColor" d="M0 0{}Z"/>"#,
            "L10 20".repeat(30)
        );
        let mut fragments = HashMap::new();
        // Standalone single-token Raw matching an embedded occurrence.
        fragments.insert(
            "standalone".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(path_tag.clone())],
            },
        );
        fragments.insert(
            "embedded".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(format!(
                    r#"<div class="e"><svg viewBox="0 0 24 24">{path_tag}</svg></div>"#
                ))],
            },
        );
        // Raw-text <script> / <style> blocks must never be split even if repeated.
        let script_chunk =
            format!(r#"<div class="s1"><script>const x = "<svg>{path_tag}</svg>";</script></div>"#);
        fragments.insert(
            "scripted".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(script_chunk.clone())],
            },
        );
        // Hot already-interned Raw string referenced 30x must not be split (op RAM cost > savings).
        let hot_raw = format!(r#"<div class="hot"><svg>{path_tag}</svg></div>"#);
        fragments.insert(
            "hot-caller".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: (0..30)
                    .map(|_| WebUIFragment::raw(hot_raw.clone()))
                    .collect(),
            },
        );

        let mut proto = WebUIProtocol::new(fragments);
        deduplicate_raw_fragments(&mut proto);

        assert!(
            proto.fragments["embedded"].fragments.len() > 1,
            "embedded occurrence should split out standalone path_tag"
        );
        assert_eq!(proto.fragments["scripted"].fragments.len(), 1);
        assert_eq!(proto.fragments["hot-caller"].fragments.len(), 30);
    }

    #[test]
    fn preserves_leading_bom_and_whitespace_before_doctype() {
        let shared_hdr = format!(
            r#"<div class="hdr-wrap">{}</div>"#,
            r#"<span class="nav-pill">item</span>"#.repeat(4)
        );
        let mut fragments = HashMap::new();
        fragments.insert(
            "entry-ws".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(format!(
                    "\n  <!DOCTYPE html>{shared_hdr}<main>A</main>"
                ))],
            },
        );
        fragments.insert(
            "entry-bom".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(format!(
                    "\u{FEFF}<!DOCTYPE html>{shared_hdr}<main>B</main>"
                ))],
            },
        );
        fragments.insert(
            "entry-plain".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(format!(
                    "<!DOCTYPE html>{shared_hdr}<main>C</main>"
                ))],
            },
        );

        let mut proto = WebUIProtocol::new(fragments);
        deduplicate_raw_fragments(&mut proto);

        for (key, prefix) in [
            ("entry-ws", "\n  <!DOCTYPE html>"),
            ("entry-bom", "\u{FEFF}<!DOCTYPE html>"),
            ("entry-plain", "<!DOCTYPE html>"),
        ] {
            assert!(
                matches!(
                    proto.fragments[key].fragments.first().and_then(|f| f.fragment.as_ref()),
                    Some(Fragment::Raw(r)) if r.value.starts_with(prefix)
                ),
                "first Raw op in `{key}` must keep `{prefix}` intact"
            );
        }
    }

    #[test]
    fn abba_multi_pass_is_strictly_idempotent_and_skips_pinned_strings() {
        let tag_a = format!(
            r#"<section data-kind="a-{}" class="block-a">"#,
            "x".repeat(80)
        );
        let tag_b = format!(
            r#"<article data-kind="b-{}" class="block-b">"#,
            "y".repeat(80)
        );
        let pinned_raw = format!(r#"<div class="pin">{tag_a}{tag_b}</div>"#);

        let mut fragments = HashMap::new();
        fragments.insert(
            "abba".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(format!(
                    "{tag_a}{tag_b}{tag_b}{tag_a}<z>"
                ))],
            },
        );
        // Pin `pinned_raw` inside an attribute-template slot so splitting it elsewhere
        // would keep both original and pieces in StringPool.
        fragments.insert(
            "owner".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::attribute_template("data-tpl", "tpl-slot"),
                    WebUIFragment::raw(pinned_raw.clone()),
                ],
            },
        );
        fragments.insert(
            "tpl-slot".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(pinned_raw)],
            },
        );

        let mut proto = WebUIProtocol::new(fragments);
        deduplicate_raw_fragments(&mut proto);
        let after_first = proto.fragments.clone();
        deduplicate_raw_fragments(&mut proto);
        assert_eq!(
            proto.fragments, after_first,
            "dedup must reach fixed point in one call"
        );
        assert_eq!(
            proto.fragments["owner"].fragments.len(),
            2,
            "Raw string pinned in an excluded slot must not be split"
        );
    }

    #[test]
    fn non_raw_consumers_pin_strings_during_dedup_and_coalescing() {
        let svg = make_svg(5, 180);
        let shared_raw = format!(r#"<div class="pinned">{svg}<span>x</span></div>"#);
        let mut fragments = HashMap::new();
        // Attribute value retains `shared_raw`, so dedup must NOT split `shared_raw`!
        fragments.insert(
            "a".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw(shared_raw.clone()),
                    WebUIFragment::attribute("data-cache", shared_raw),
                ],
            },
        );
        // Another slot with same `svg` embedded so `svg` would otherwise look profitable.
        fragments.insert(
            "b".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw(format!(
                    r#"<div class="other">{svg}<span>y</span></div>"#
                ))],
            },
        );
        // Adjacent Raw("part-a") + Raw("part-b") where an attribute in the same shard
        // retains "part-a" and a catalog token retains "part-c" in the shell bucket!
        fragments.insert(
            "shard-slot".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw("part-a"),
                    WebUIFragment::raw("part-b"),
                    WebUIFragment::attribute("data-a", "part-a"),
                ],
            },
        );
        fragments.insert(
            "shell-slot".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("part-c"), WebUIFragment::raw("part-d")],
            },
        );

        let mut proto = WebUIProtocol::new(fragments);
        proto.tokens.push("part-c".to_string());
        deduplicate_raw_fragments(&mut proto);
        assert_eq!(
            proto.fragments["a"].fragments.len(),
            2,
            "Raw string referenced by an attribute must remain pinned and unsplit"
        );

        let overrides =
            coalesce_unshared_raw_for_shards(&proto, &[vec!["shell-slot"], vec!["shard-slot"]]);
        assert!(
            !overrides.contains_key("shard-slot"),
            "shard coalescing must not merge Raw when a shard attribute retains one side"
        );
        assert!(
            !overrides.contains_key("shell-slot"),
            "shell coalescing must not merge Raw when a catalog string retains one side"
        );
    }

    #[test]
    fn rejects_raw_splits_that_increase_encoded_wire_size() -> crate::Result<()> {
        // Construct a 256-string pool that triggers sparse prefix sharing (>10% savings):
        // 252 prefix-shared entries + "index.html" named root + standalone `tag_a`
        // + standalone `tag_b` + `tag_a + tag_b` = 256 unique strings total.
        // Splitting `tag_a + tag_b` into `[tag_a, tag_b]` drops the pool from 256 to 255
        // strings, turning OFF sparse prefix sharing and blowing up encoded wire bytes!
        let tag_a = format!(r#"<section data-part="a-{}">"#, "a".repeat(80));
        let tag_b = format!(r#"<article data-part="b-{}">"#, "b".repeat(80));
        let mut fragments = HashMap::new();
        let mut frags = Vec::with_capacity(255);
        for i in 0..252 {
            // 24-byte shared prefix + 24-byte unique tail (~50% shared, within
            // `StringPool`'s >10% savings and <=4x expansion window).
            frags.push(WebUIFragment::raw(format!(
                "shared-prefix-0123456789-{i:04}-unique-tail-{:06}",
                i * 7919
            )));
        }
        frags.push(WebUIFragment::raw(tag_a.clone()));
        frags.push(WebUIFragment::raw(tag_b.clone()));
        frags.push(WebUIFragment::raw(format!("{tag_a}{tag_b}")));
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: frags,
            },
        );
        let mut proto = WebUIProtocol::new(fragments);
        let before_compact = CompactProtocol::from_ir(&proto)?;
        assert_eq!(before_compact.body.strings.len(), 256);
        let before_bytes = proto.to_bytes()?;
        assert!(
            before_bytes.len() < before_compact.body.strings.blob_len(),
            "baseline 256-string pool must have sparse prefix sharing active"
        );

        deduplicate_raw_fragments(&mut proto);
        let after_bytes = proto.to_bytes()?;
        assert_eq!(
            after_bytes.len(),
            before_bytes.len(),
            "dedup must revert threshold-crossing split that disables prefix sharing"
        );
        assert_eq!(after_bytes, before_bytes);
        assert_eq!(
            proto.fragments["index.html"].fragments.len(),
            255,
            "threshold-crossing split must be reverted to preserve prefix sharing"
        );

        // Also cover an already-prefix-shared pool staying >= 256 strings where
        // splitting a repeated prefix (already elided by StringPool prefix sharing)
        // would only add op bytes: encoded wire bytes must never increase.
        let shared_prefix = format!(r#"<div class="shared-hdr-{}">"#, "p".repeat(64));
        let mut pref_frags = Vec::with_capacity(270);
        for i in 0..268 {
            pref_frags.push(WebUIFragment::raw(format!(
                "prefix-pool-0123456789ab-{i:04}-unique-tail-{:06}",
                i * 7919
            )));
        }
        pref_frags.push(WebUIFragment::raw(format!(
            "{shared_prefix}<span class=\"u1\">one</span></div>"
        )));
        pref_frags.push(WebUIFragment::raw(format!(
            "{shared_prefix}<span class=\"u2\">two</span></div>"
        )));
        let mut pref_map = HashMap::new();
        pref_map.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: pref_frags,
            },
        );
        let mut pref_proto = WebUIProtocol::new(pref_map);
        let pref_before = pref_proto.to_bytes()?;
        deduplicate_raw_fragments(&mut pref_proto);
        let pref_after = pref_proto.to_bytes()?;
        assert!(
            pref_after.len() <= pref_before.len(),
            "dedup on already-prefix-shared pool must never regress wire bytes ({} -> {})",
            pref_before.len(),
            pref_after.len()
        );
        Ok(())
    }
}
