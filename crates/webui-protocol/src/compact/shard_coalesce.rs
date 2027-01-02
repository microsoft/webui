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
    count_shell_external_route_boundary_strings, BucketMeasureIndex,
};
use super::encode_tables::collect_catalog_strings;
use super::raw_dedup::{
    collect_attr_template_slots, preceded_by_streaming_root, slot_has_shadow_styles,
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
/// shell body sections including all external routes/boundaries for the shell
/// bucket).
pub fn coalesce_unshared_raw_for_shards(
    ir: &WebUIProtocol,
    shard_buckets: &[Vec<&str>],
    entry_id: Option<&str>,
) -> HashMap<String, FragmentList> {
    let attr_templates = collect_attr_template_slots(ir);
    let mut measure_index: Option<BucketMeasureIndex<'_>> = None;
    let mut overrides = HashMap::new();
    for (bucket_idx, shard_slot_ids) in shard_buckets.iter().enumerate() {
        if !shard_slot_ids.is_empty() {
            coalesce_shard_bucket(
                ir,
                (bucket_idx == 0, entry_id),
                shard_slot_ids,
                (&attr_templates, &mut measure_index),
                &mut overrides,
            );
        }
    }
    overrides
}

fn coalesce_shard_bucket<'a>(
    ir: &'a WebUIProtocol,
    (is_shell, entry_id): (bool, Option<&'a str>),
    shard_slot_ids: &[&'a str],
    (attr_templates, measure_index): (&HashSet<&str>, &mut Option<BucketMeasureIndex<'a>>),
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

    // Build global index once per coalescing pass and reuse across all buckets.
    if measure_index.is_none() {
        *measure_index = BucketMeasureIndex::new(ir, entry_id);
    }
    let Some(index) = measure_index.as_ref() else {
        return;
    };

    // Compare complete encoded wire bytes before and after coalescing for every
    // pool size (catches prefix-sharing threshold crossings and StrId 127 -> 128
    // varint bumps on signals, attributes, catalog tables, and external routes/boundaries).
    let before = index.encoded_bucket_wire_len(is_shell, shard_slot_ids, None);
    let after = index.encoded_bucket_wire_len(is_shell, shard_slot_ids, Some(&bucket_overrides));
    if matches!((before, after), (Some(b), Some(a)) if a < b) {
        overrides.extend(bucket_overrides);
    }
}

fn coalesce_slot_raw_ops(
    list: &FragmentList,
    pool_counts: &StringPoolBuilder,
) -> Option<FragmentList> {
    let mut merged: Option<Vec<WebUIFragment>> = None;
    let mut prev_can_merge = false;
    let mut leading_doctype = DoctypePrefixState::Start;

    for (idx, frag) in list.fragments.iter().enumerate() {
        if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
            let after_streaming_root = preceded_by_streaming_root(&list.fragments, idx);
            let is_singleton = raw.value.is_empty() || pool_counts.count_of(&raw.value) <= 1;
            if !after_streaming_root && is_singleton && prev_can_merge {
                let is_leading = merged.as_ref().map_or(idx, Vec::len) == 1;
                let next_state = if is_leading {
                    Some(leading_doctype.advance(raw.value.as_bytes()))
                } else {
                    None
                };
                let creates_doctype = next_state.is_some_and(|next| {
                    !matches!(leading_doctype, DoctypePrefixState::Complete)
                        && matches!(next, DoctypePrefixState::Complete)
                });
                if !creates_doctype {
                    if let Some(next) = next_state {
                        leading_doctype = next;
                    }
                    let out = merged.get_or_insert_with(|| {
                        let mut v = Vec::with_capacity(list.fragments.len() - 1);
                        v.extend_from_slice(&list.fragments[..idx]);
                        v
                    });
                    if let Some(WebUIFragment {
                        fragment: Some(Fragment::Raw(prev)),
                    }) = out.last_mut()
                    {
                        prev.value.push_str(&raw.value);
                    }
                    continue;
                }
            }
            if idx == 0 {
                leading_doctype = leading_doctype.advance(raw.value.as_bytes());
            }
            if let Some(out) = merged.as_mut() {
                out.push(frag.clone());
            }
            prev_can_merge = !after_streaming_root && is_singleton;
        } else {
            if let Some(out) = merged.as_mut() {
                out.push(frag.clone());
            }
            prev_can_merge = false;
        }
    }

    merged.map(|fragments| FragmentList {
        fragments,
        contains_boundary: list.contains_boundary,
    })
}

/// Incremental, zero-allocation leading-`<!DOCTYPE ...>` classifier matching
/// `raw_dedup::leading_doctype_token_end` in O(1) amortized time across merged
/// `Raw` chunks. Ordinary HTML enters `Impossible` within 1–2 bytes so later
/// merges take a constant-time fast path without copying accumulated strings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DoctypePrefixState {
    Start,
    LeadingWs,
    MatchingKeyword(u8),
    AfterKeyword,
    ScanningTagEnd { quote: u8 },
    Complete,
    Impossible,
}

impl DoctypePrefixState {
    pub(crate) fn advance(mut self, bytes: &[u8]) -> Self {
        if bytes.is_empty() || matches!(self, Self::Complete | Self::Impossible) {
            return self;
        }
        let mut i = 0usize;
        if matches!(self, Self::Start) {
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                i = 3;
            }
            self = Self::LeadingWs;
        }
        while i < bytes.len() {
            let b = bytes[i];
            match self {
                Self::LeadingWs => {
                    if !b.is_ascii_whitespace() {
                        self = if b == b'<' {
                            Self::MatchingKeyword(1)
                        } else {
                            return Self::Impossible;
                        };
                    }
                }
                Self::MatchingKeyword(matched) => {
                    let expected = b"<!doctype"[matched as usize];
                    if !b.eq_ignore_ascii_case(&expected) {
                        return Self::Impossible;
                    }
                    self = if matched + 1 == 9 {
                        Self::AfterKeyword
                    } else {
                        Self::MatchingKeyword(matched + 1)
                    };
                }
                Self::AfterKeyword => {
                    if b == b'>' {
                        return Self::Complete;
                    }
                    if b.is_ascii_whitespace() {
                        self = Self::ScanningTagEnd { quote: 0 };
                    } else {
                        return Self::Impossible;
                    }
                }
                Self::ScanningTagEnd { quote } => {
                    if quote != 0 {
                        if b == quote {
                            self = Self::ScanningTagEnd { quote: 0 };
                        }
                    } else if b == b'"' || b == b'\'' {
                        self = Self::ScanningTagEnd { quote: b };
                    } else if b == b'>' {
                        return Self::Complete;
                    }
                }
                Self::Start | Self::Complete | Self::Impossible => return self,
            }
            i += 1;
        }
        self
    }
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
    use crate::compact::raw_dedup::leading_doctype_token_end;
    use crate::{ConditionExpr, WebUIFragmentRoute};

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
        let index = BucketMeasureIndex::new(&proto, None).expect("index");
        let before = index
            .encoded_bucket_wire_len(false, &["shard-a"], None)
            .expect("before wire len");
        // Verify the merged candidate actually enlarges the encoded body because
        // `z9_ab` jumps ahead of `z0_hot`, bumping `z0_hot` from StrId(127) to StrId(128).
        let pool_counts = build_shard_pool_counts(&proto, false, &["shard-a"], None);
        let merged =
            coalesce_slot_raw_ops(&proto.fragments["shard-a"], &pool_counts).expect("candidate");
        let mut forced = HashMap::new();
        forced.insert("shard-a".to_string(), merged);
        let after_forced = index
            .encoded_bucket_wire_len(false, &["shard-a"], Some(&forced))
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

    #[test]
    fn doctype_prefix_state_matches_leading_doctype_token_end_across_all_splits() {
        let samples = [
            "<!DOCTYPE html><div>hi</div>",
            "\u{FEFF}  \n<!doctype HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\" \"a>b\"><div>x</div>",
            "   \u{FEFF}<!DOCTYPE html>",
            "<!DOCTYPE>ok",
            "<!DOCTYPEfoo>ok",
            "<div class=\"ordinary\"><span>hello</span></div>",
        ];
        for sample in samples {
            let expected = leading_doctype_token_end(sample.as_bytes()).is_some();
            for (split_idx, _) in sample.char_indices() {
                let (a, b) = sample.split_at(split_idx);
                let s = DoctypePrefixState::Start
                    .advance(a.as_bytes())
                    .advance(b.as_bytes());
                assert_eq!(
                    s == DoctypePrefixState::Complete,
                    expected,
                    "mismatch on 2-way split `{a}` + `{b}`"
                );
            }
        }
        // Multi-chunk split `<!D` + `OC` + `TYPE html>`: first two may merge to `<!DOC`,
        // third must NOT merge into `fragments[0]`.
        let mut fragments = HashMap::new();
        fragments.insert(
            "doc".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw("<!D"),
                    WebUIFragment::raw("OC"),
                    WebUIFragment::raw("TYPE html><p>hi</p>"),
                ],
            },
        );
        let proto = WebUIProtocol::new(fragments);
        let overrides = coalesce_unshared_raw_for_shards(&proto, &[vec!["doc"]], Some("doc"));
        if let Some(list) = overrides.get("doc") {
            let Some(Fragment::Raw(first)) = list.fragments[0].fragment.as_ref() else {
                panic!("expected leading Raw");
            };
            assert!(
                leading_doctype_token_end(first.value.as_bytes()).is_none(),
                "multi-chunk merge must never create a leading doctype on fragments[0]"
            );
        }
        // Ordinary HTML enters `Impossible` immediately on `<d`.
        assert_eq!(
            DoctypePrefixState::Start.advance(b"<div>hello</div>"),
            DoctypePrefixState::Impossible
        );
    }

    #[test]
    fn rejects_shell_coalescing_when_external_route_metadata_tier_bump_enlarges_shell() {
        // Fill 1-byte varint tier (1..=127) in the SHELL StringPool with 125 hot signals
        // (`k000..k124`, count 16 each) + `shell-root` (1 named_root + 15 external route
        // targets = count 16) = 126 strings at count 16. Give external route path `z0_ext`
        // count 15 (referenced ONLY in `ext-shard-slot` -> `StrId(127)` = 1-byte varint)
        // and `z9_ab` count 15 in `shell-root` (`StrId(128)`), plus singleton `Raw("z9_") + Raw("ab")`.
        // Merging bumps `z9_ab` from 15 to 16, pushing `z0_ext` from `StrId(127)` to `StrId(128)`
        // across all 15 external routes (+15 bytes in SEC_ROUTES > ~9 bytes saved in shell body)!
        let mut shell_frags = Vec::new();
        for i in 0..125 {
            let s = format!("k{i:03}");
            for _ in 0..16 {
                shell_frags.push(WebUIFragment::signal(s.clone(), false));
            }
        }
        for _ in 0..15 {
            shell_frags.push(WebUIFragment::raw("z9_ab"));
        }
        shell_frags.push(WebUIFragment::raw("z9_"));
        shell_frags.push(WebUIFragment::raw("ab"));

        let mut ext_frags = Vec::new();
        for _ in 0..15 {
            ext_frags.push(WebUIFragment {
                fragment: Some(Fragment::Route(Box::new(WebUIFragmentRoute {
                    path: "z0_ext".to_string(),
                    fragment_id: "shell-root".to_string(),
                    ..Default::default()
                }))),
            });
        }

        let mut fragments = HashMap::new();
        fragments.insert(
            "shell-root".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: shell_frags,
            },
        );
        fragments.insert(
            "ext-shard-slot".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: ext_frags,
            },
        );
        let proto = WebUIProtocol::new(fragments);
        let index = BucketMeasureIndex::new(&proto, Some("shell-root")).expect("index");
        let before = index
            .encoded_bucket_wire_len(true, &["shell-root"], None)
            .expect("before shell wire len");
        let pool_counts =
            build_shard_pool_counts(&proto, true, &["shell-root"], Some("shell-root"));
        let merged =
            coalesce_slot_raw_ops(&proto.fragments["shell-root"], &pool_counts).expect("candidate");
        let mut forced = HashMap::new();
        forced.insert("shell-root".to_string(), merged);
        let after_forced = index
            .encoded_bucket_wire_len(true, &["shell-root"], Some(&forced))
            .expect("after forced shell wire len");
        assert!(
            after_forced >= before,
            "external route metadata tier shift must enlarge full shell wire (before={before}, after={after_forced})"
        );

        let overrides = coalesce_unshared_raw_for_shards(
            &proto,
            &[vec!["shell-root"], vec!["ext-shard-slot"]],
            Some("shell-root"),
        );
        assert!(
            !overrides.contains_key("shell-root"),
            "shell coalescing must reject merges whose external route/boundary StrId bump enlarges the shell"
        );
    }
}
