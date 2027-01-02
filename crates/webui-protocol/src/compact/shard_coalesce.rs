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
    collect_named_root_ids, count_fragment_list_strings, count_fragment_list_strings_body_only,
    count_shell_external_route_boundary_strings,
};
use super::encode_tables::collect_catalog_strings;
use super::raw_dedup::{
    collect_attr_template_slots, preceded_by_streaming_root, slot_has_shadow_styles,
};
use super::string_pool::{StringPoolBuilder, MIN_POOL_STRINGS};
use crate::ir::web_ui_fragment::Fragment;
use crate::ir::{FragmentList, WebUIProtocol};
use crate::WebUIFragment;

/// Re-coalesce adjacent `Fragment::Raw` instructions across all shards in one
/// pass when neither side has any other consumer in that shard's `StringPool`
/// (including non-`Raw` ops, and for shell bucket `0`, global catalog, named
/// root, and external route/boundary strings).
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

    // If this shard was eligible for sparse prefix sharing (`>= MIN_POOL_STRINGS`),
    // verify coalescing did not enlarge the encoded `StringPool` + op stream
    // (for instance by crossing below the prefix-sharing threshold).
    if before_unique >= MIN_POOL_STRINGS as usize {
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let overrides = coalesce_unshared_raw_for_shards(&proto, &[Vec::new(), vec!["alpha"]]);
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
        let mut proto = WebUIProtocol::new(fragments);
        proto.tokens.push("part-c".to_string());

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
}
