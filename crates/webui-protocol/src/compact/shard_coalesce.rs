// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Per-shard re-coalescing of adjacent unshared `Fragment::Raw` instructions.
//!
//! Monolithic builds may split a static HTML span that repeats across distinct
//! shards (for example once in `alpha` and once in `beta`). Inside a single
//! shard where adjacent split pieces have no other `StringPool` consumer,
//! merging them reduces op-tape bytes, 12-byte `CompactOp` arena RAM, and SSR
//! writes without inflating the shard's `StringPool`.

use std::collections::{HashMap, HashSet};

use super::encode::{
    count_fragment_list_strings, count_fragment_list_strings_body_only,
    count_shell_external_route_boundary_strings, encoded_bucket_wire_len,
};
use super::encode_tables::collect_catalog_strings;
use super::raw_dedup::{
    collect_attr_template_slots, leading_doctype_token_end, preceded_by_streaming_root,
    slot_has_shadow_styles,
};
use super::string_pool::StringPoolBuilder;
use crate::ir::web_ui_fragment::Fragment;
use crate::ir::{FragmentList, WebUIProtocol};
use crate::WebUIFragment;

/// Re-coalesce adjacent `Fragment::Raw` instructions across all shards in one
/// pass when neither side has any other consumer in that shard's `StringPool`
/// (including non-`Raw` ops, and for shell bucket `0`, global catalog, named
/// root — including explicit `entry_id` — and external route/boundary strings).
///
/// `shard_buckets[0]` must be the shell (`owner_shard == 0`) slot list;
/// `shard_buckets[1..]` are isolated non-shell shards. Every shard's candidate
/// coalescing is committed only when it strictly shrinks the complete encoded
/// bucket payload (`SEC_BODY_BLOCK` for non-shell shards, or full catalog +
/// shell body sections for the shell bucket).
pub fn coalesce_unshared_raw_for_shards(
    ir: &WebUIProtocol,
    shard_buckets: &[Vec<&str>],
    entry_id: Option<&str>,
) -> HashMap<String, FragmentList> {
    let attr_templates = collect_attr_template_slots(ir);
    let mut overrides = HashMap::new();
    for (bucket_idx, shard_slot_ids) in shard_buckets.iter().enumerate() {
        if !shard_slot_ids.is_empty() {
            coalesce_shard_bucket(
                ir,
                (bucket_idx == 0, entry_id),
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
    (is_shell, entry_id): (bool, Option<&str>),
    shard_slot_ids: &[&str],
    attr_templates: &HashSet<&str>,
    overrides: &mut HashMap<String, FragmentList>,
) {
    let pool_counts = build_shard_pool_counts(ir, is_shell, shard_slot_ids, entry_id);

    let mut bucket_overrides: HashMap<String, FragmentList> = HashMap::new();
    for &id in shard_slot_ids {
        if attr_templates.contains(id) {
            continue;
        }
        let Some(list) = ir.fragments.get(id) else {
            continue;
        };
        if slot_has_shadow_styles(list) {
            continue;
        }
        if let Some(merged) = coalesce_slot_raw_ops(list, &pool_counts) {
            bucket_overrides.insert(id.to_owned(), merged);
        }
    }

    if bucket_overrides.is_empty() {
        return;
    }

    // Compare complete encoded wire bytes before and after coalescing for every
    // pool size (catches both prefix-sharing threshold crossings and StrId
    // 127 -> 128 varint bumps on signals, attributes, or catalog tables).
    let before = encoded_bucket_wire_len(ir, is_shell, shard_slot_ids, None, entry_id);
    let after = encoded_bucket_wire_len(
        ir,
        is_shell,
        shard_slot_ids,
        Some(&bucket_overrides),
        entry_id,
    );
    if matches!((before, after), (Some(b), Some(a)) if a < b) {
        overrides.extend(bucket_overrides);
    }
}

fn coalesce_slot_raw_ops(
    list: &FragmentList,
    pool_counts: &StringPoolBuilder,
) -> Option<FragmentList> {
    let mut merged: Vec<WebUIFragment> = Vec::with_capacity(list.fragments.len());
    let mut prev_can_merge = false;
    let mut did_merge = false;

    for (idx, frag) in list.fragments.iter().enumerate() {
        if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
            let after_streaming_root = preceded_by_streaming_root(&list.fragments, idx);
            let is_singleton = raw.value.is_empty() || pool_counts.count_of(&raw.value) <= 1;
            if !after_streaming_root && is_singleton && prev_can_merge {
                let is_leading = merged.len() == 1;
                if let Some(WebUIFragment {
                    fragment: Some(Fragment::Raw(prev)),
                }) = merged.last_mut()
                {
                    if !(is_leading && merge_changes_leading_doctype(&prev.value, &raw.value)) {
                        prev.value.push_str(&raw.value);
                        did_merge = true;
                        continue;
                    }
                }
            }
            merged.push(frag.clone());
            prev_can_merge = !after_streaming_root && is_singleton;
        } else {
            merged.push(frag.clone());
            prev_can_merge = false;
        }
    }

    did_merge.then_some(FragmentList {
        fragments: merged,
        contains_boundary: list.contains_boundary,
    })
}

/// Preserve leading `Raw` boundaries when merging `prev + next` at `fragments[0]`
/// would alter `doctype_prefix_end` recognition compared to the monolithic IR.
fn merge_changes_leading_doctype(prev: &str, next: &str) -> bool {
    if leading_doctype_token_end(prev.as_bytes()).is_some() {
        return false;
    }
    let mut combined = String::with_capacity(prev.len() + next.len());
    combined.push_str(prev);
    combined.push_str(next);
    leading_doctype_token_end(combined.as_bytes()).is_some()
}

fn build_shard_pool_counts(
    ir: &WebUIProtocol,
    is_shell: bool,
    shard_slot_ids: &[&str],
    entry_id: Option<&str>,
) -> StringPoolBuilder {
    let mut spb = StringPoolBuilder::default();
    if is_shell {
        collect_catalog_strings(ir, &mut spb);
        let named_set = ir.named_root_ids_with_entry(entry_id);
        let shell_set: HashSet<&str> = shard_slot_ids.iter().copied().collect();
        for (id, list) in &ir.fragments {
            if named_set.contains(id.as_str()) {
                spb.count(id);
            }
            if shell_set.contains(id.as_str()) {
                count_fragment_list_strings(list, &mut spb);
            } else {
                count_shell_external_route_boundary_strings(list, &mut spb);
            }
        }
    } else {
        for &id in shard_slot_ids {
            let Some(list) = ir.fragments.get(id) else {
                continue;
            };
            count_fragment_list_strings_body_only(list, &mut spb);
        }
    }
    spb
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConditionExpr;

    #[test]
    fn coalesces_shard_singleton_adjacent_raw_ops() {
        let svg = format!(
            r#"<svg viewBox="0 0 24 24"><path d="M0 0{}Z"></path></svg>"#,
            "L10 20".repeat(30)
        );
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
        let overrides =
            coalesce_unshared_raw_for_shards(&proto, &[Vec::new(), vec!["alpha"]], None);
        assert_eq!(overrides["alpha"].fragments.len(), 1);
        assert!(matches!(
            overrides["alpha"].fragments[0].fragment.as_ref(),
            Some(Fragment::Raw(r)) if r.value == format!(r#"<div class="a">{svg}</div>"#)
        ));
    }

    #[test]
    fn skips_coalescing_when_non_raw_shard_or_shell_consumers_retain_string() {
        let mut fragments = HashMap::new();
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
        // Explicit entry with an incoming eager `<if>` edge retains its own name in the shell pool.
        fragments.insert(
            "outer".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("ok"),
                    "pinned-entry",
                )],
            },
        );
        fragments.insert(
            "pinned-entry".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw("pinned-entry"),
                    WebUIFragment::raw("-suffix"),
                ],
            },
        );
        let mut proto = WebUIProtocol::new(fragments);
        proto.tokens.push("part-c".to_string());

        let overrides = coalesce_unshared_raw_for_shards(
            &proto,
            &[
                vec!["shell-slot", "outer", "pinned-entry"],
                vec!["shard-slot"],
            ],
            Some("pinned-entry"),
        );
        assert!(
            !overrides.contains_key("shard-slot"),
            "shard coalescing must not merge Raw when a shard attribute retains one side"
        );
        assert!(
            !overrides.contains_key("shell-slot"),
            "shell coalescing must not merge Raw when a catalog string retains one side"
        );
        assert!(
            !overrides.contains_key("pinned-entry"),
            "shell coalescing must not merge Raw retained by explicit entry_id in named_roots"
        );
    }

    #[test]
    fn preserves_split_leading_doctype_raw_boundary_for_monolith_parity() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw("<!DOC"),
                    WebUIFragment::raw("TYPE html><main>hello</main>"),
                ],
            },
        );
        let proto = WebUIProtocol::new(fragments);
        let overrides =
            coalesce_unshared_raw_for_shards(&proto, &[vec!["index.html"]], Some("index.html"));
        assert!(
            !overrides.contains_key("index.html"),
            "coalescing must not merge leading Raw ops when doing so alters doctype recognition"
        );
    }

    #[test]
    fn rejects_coalescing_when_frequency_tier_bump_enlarges_encoded_body() {
        // Fill 1-byte varint tier (1..=127) with 126 strings of count 10 and one hot
        // signal `hot_sig` of count 9 (`StrId(127)` = 1-byte varint). Give `"ab"` count 9
        // as well (sorted after `hot_sig` -> `StrId(128)`), plus singleton `Raw("a")` + `Raw("b")`.
        // Merging `Raw("a") + Raw("b")` bumps `"ab"` from count 9 to 10, pushing `hot_sig`
        // from 1-byte `StrId(127)` to 2-byte `StrId(128)` (+9 bytes on signals vs -4 bytes saved)!
        let mut frags = Vec::new();
        for i in 0..126 {
            let s = format!("k{i:03}");
            for _ in 0..10 {
                frags.push(WebUIFragment::signal(s.clone(), false));
            }
        }
        for _ in 0..9 {
            frags.push(WebUIFragment::signal("z0_hot", false));
        }
        for _ in 0..9 {
            frags.push(WebUIFragment::raw("z9_ab"));
        }
        frags.push(WebUIFragment::raw("z9_"));
        frags.push(WebUIFragment::raw("ab"));

        let mut fragments = HashMap::new();
        fragments.insert(
            "shard-a".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: frags,
            },
        );
        let proto = WebUIProtocol::new(fragments);
        let before = encoded_bucket_wire_len(&proto, false, &["shard-a"], None, None)
            .expect("before wire len");
        // Verify the merged candidate actually enlarges the encoded body because
        // `z9_ab` jumps ahead of `z0_hot`, bumping `z0_hot` from StrId(127) to StrId(128).
        let pool_counts = build_shard_pool_counts(&proto, false, &["shard-a"], None);
        let merged =
            coalesce_slot_raw_ops(&proto.fragments["shard-a"], &pool_counts).expect("candidate");
        let mut forced = HashMap::new();
        forced.insert("shard-a".to_string(), merged);
        let after_forced =
            encoded_bucket_wire_len(&proto, false, &["shard-a"], Some(&forced), None)
                .expect("after forced wire len");
        assert!(
            after_forced >= before,
            "fixture must trigger a StrId frequency-tier wire regression (before={before}, after={after_forced})"
        );

        let overrides =
            coalesce_unshared_raw_for_shards(&proto, &[Vec::new(), vec!["shard-a"]], None);
        assert!(
            !overrides.contains_key("shard-a"),
            "coalescing must reject merges that enlarge the encoded body via StrId tier shift"
        );
    }
}
