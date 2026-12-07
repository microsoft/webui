// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Safe duplicate/overridden declaration elimination, longhand -> shorthand
//! merging, and cascade-safe topological canonical declaration sorting.

use super::props::{
    contains_ascii_ci, is_css_wide_keyword, is_known_universal_value, properties_overlap,
    property_overlap_mask, strip_vendor_prefix, GROUP_BORDER, GROUP_BORDER_IMAGE,
    GROUP_BORDER_RADIUS, GROUP_CONTAINER, GROUP_GAP, GROUP_GRID, GROUP_INSET, GROUP_MARGIN,
    GROUP_OVERFLOW, GROUP_PADDING, GROUP_PLACE, GROUP_SCROLL_MARGIN, GROUP_SCROLL_PADDING,
};
use super::values::collapse_box_tokens;

use std::borrow::Cow;

/// Upper bound on contiguous declaration runs for pairwise deduplication and
/// cascade-safe topological sorting. Larger runs preserve source order in O(1)
/// instead of doing quadratic scans or allocating large dependency graphs.
const MAX_PAIRWISE_DECLS: usize = 512;

/// Upper bound on materialized dependency edges inside `sort_declarations_large`
/// (~64 KiB of `usize` indices). If exceeded, sorting aborts and preserves source order.
const MAX_SORT_EDGES: usize = 8_192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Decl<'a> {
    pub(super) prop: Cow<'a, str>,
    pub(super) value: Cow<'a, str>,
    pub(super) important: bool,
    pub(super) is_custom: bool,
}

impl Decl<'_> {
    pub(super) fn serialized_len(&self) -> usize {
        self.prop.len() + 1 + self.value.len() + if self.important { 10 } else { 0 }
    }
}

/// Eliminate exact duplicates and cascade-dead earlier overrides within one
/// contiguous declaration run, preserving progressive-enhancement fallbacks.
pub(super) fn dedup_declarations(decls: &mut Vec<Decl<'_>>) {
    if decls.len() <= 1 || decls.len() > MAX_PAIRWISE_DECLS {
        return;
    }
    let mut keep = vec![true; decls.len()];

    for i in 0..decls.len() {
        for j in (i + 1)..decls.len() {
            if !keep[j] {
                continue;
            }
            if decls[i].prop != decls[j].prop {
                continue;
            }
            if decls[i].value.contains("/*") || decls[j].value.contains("/*") {
                continue;
            }
            // Earlier `!important` is NOT overridden by a later non-important declaration.
            if decls[i].important && !decls[j].important {
                // Unless exact same value? Even then, drop the later non-important one!
                if decls[i].value == decls[j].value {
                    keep[j] = false;
                }
                continue;
            }
            // Exact duplicate (same prop & value, later has equal or higher importance).
            if decls[i].value == decls[j].value {
                keep[i] = false;
                break;
            }
            // Custom property re-declaration in same block.
            if decls[i].is_custom {
                if !decls[j].value.contains(decls[i].prop.as_ref()) {
                    keep[i] = false;
                    break;
                }
                continue;
            }
            // Standard property override: drop the earlier declaration only
            // when the later value is positively known to be universally valid.
            if is_known_universal_value(&decls[j].prop, &decls[j].value) {
                keep[i] = false;
                break;
            }
        }
    }

    let mut idx = 0usize;
    decls.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

/// Merge concrete longhand declarations into shorter shorthands within one
/// contiguous declaration run. Uses a single bitmask pre-filter so rules
/// without candidate longhands pay only one pass of bit ops.
pub(super) fn merge_shorthands<'a>(decls: &mut Vec<Decl<'a>>) {
    if decls.len() < 2 {
        return;
    }
    let mut mask = 0u64;
    for d in decls.iter() {
        mask |= property_overlap_mask(&d.prop);
    }
    if mask == 0 {
        return;
    }

    if (mask & GROUP_MARGIN) != 0 {
        merge_four_sided(
            decls,
            "margin",
            ["margin-top", "margin-right", "margin-bottom", "margin-left"],
        );
        merge_two_sided(
            decls,
            "margin-inline",
            ["margin-inline-start", "margin-inline-end"],
            |_| true,
        );
        merge_two_sided(
            decls,
            "margin-block",
            ["margin-block-start", "margin-block-end"],
            |_| true,
        );
    }
    if (mask & GROUP_PADDING) != 0 {
        merge_four_sided(
            decls,
            "padding",
            [
                "padding-top",
                "padding-right",
                "padding-bottom",
                "padding-left",
            ],
        );
        merge_two_sided(
            decls,
            "padding-inline",
            ["padding-inline-start", "padding-inline-end"],
            |_| true,
        );
        merge_two_sided(
            decls,
            "padding-block",
            ["padding-block-start", "padding-block-end"],
            |_| true,
        );
    }
    if (mask & GROUP_INSET) != 0 {
        merge_four_sided(decls, "inset", ["top", "right", "bottom", "left"]);
        merge_two_sided(
            decls,
            "inset-inline",
            ["inset-inline-start", "inset-inline-end"],
            |_| true,
        );
        merge_two_sided(
            decls,
            "inset-block",
            ["inset-block-start", "inset-block-end"],
            |_| true,
        );
    }
    if (mask & GROUP_SCROLL_MARGIN) != 0 {
        merge_four_sided(
            decls,
            "scroll-margin",
            [
                "scroll-margin-top",
                "scroll-margin-right",
                "scroll-margin-bottom",
                "scroll-margin-left",
            ],
        );
    }
    if (mask & GROUP_SCROLL_PADDING) != 0 {
        merge_four_sided(
            decls,
            "scroll-padding",
            [
                "scroll-padding-top",
                "scroll-padding-right",
                "scroll-padding-bottom",
                "scroll-padding-left",
            ],
        );
    }
    if (mask & GROUP_BORDER_RADIUS) != 0 {
        merge_four_sided(
            decls,
            "border-radius",
            [
                "border-top-left-radius",
                "border-top-right-radius",
                "border-bottom-right-radius",
                "border-bottom-left-radius",
            ],
        );
    }
    if (mask & GROUP_OVERFLOW) != 0 {
        merge_two_sided(decls, "overflow", ["overflow-x", "overflow-y"], |_| true);
    }
    if (mask & GROUP_GAP) != 0 {
        merge_two_sided(decls, "gap", ["row-gap", "column-gap"], |_| true);
    }
    if (mask & GROUP_PLACE) != 0 {
        merge_two_sided(
            decls,
            "place-items",
            ["align-items", "justify-items"],
            is_safe_place_items_kw,
        );
        merge_two_sided(
            decls,
            "place-content",
            ["align-content", "justify-content"],
            is_safe_place_content_kw,
        );
        merge_two_sided(
            decls,
            "place-self",
            ["align-self", "justify-self"],
            is_safe_place_self_kw,
        );
    }
    if (mask & GROUP_CONTAINER) != 0 {
        merge_container_shorthand(decls);
    }
    if (mask & GROUP_BORDER) != 0 {
        merge_border_shorthand(decls);
    }
    if (mask & GROUP_GRID) != 0 {
        merge_grid_area_shorthand(decls);
    }
}

fn merge_grid_area_shorthand<'a>(decls: &mut Vec<Decl<'a>>) {
    let Some(indices) = find_mergeable_group(decls, "grid-area", &["grid-row", "grid-column"])
    else {
        return;
    };
    let row = &decls[indices[0]].value;
    let col = &decls[indices[1]].value;
    if !is_simple_grid_line(row) || !is_simple_grid_line(col) {
        return;
    }
    let merged = Decl {
        prop: Cow::Borrowed("grid-area"),
        value: Cow::Owned(format!("{row}/{col}")),
        important: decls[indices[0]].important,
        is_custom: false,
    };
    apply_shorthand_replacement(decls, &indices, merged);
}

fn is_simple_grid_line(val: &str) -> bool {
    let bytes = val.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let digits = bytes.strip_prefix(b"-").unwrap_or(bytes);
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

fn is_concrete_single_token(val: &str) -> bool {
    !val.is_empty()
        && !val.contains(char::is_whitespace)
        && !val.contains('/')
        && !val.contains(',')
        && !val.contains("/*")
        && !contains_ascii_ci(val, "var(")
        && !contains_ascii_ci(val, "env(")
        && !is_css_wide_keyword(val)
}

fn is_safe_place_items_kw(val: &str) -> bool {
    matches!(
        val,
        "normal"
            | "stretch"
            | "start"
            | "end"
            | "center"
            | "flex-start"
            | "flex-end"
            | "self-start"
            | "self-end"
            | "baseline"
    )
}

fn is_safe_place_content_kw(val: &str) -> bool {
    matches!(
        val,
        "normal"
            | "stretch"
            | "start"
            | "end"
            | "center"
            | "flex-start"
            | "flex-end"
            | "space-between"
            | "space-around"
            | "space-evenly"
            | "baseline"
    )
}

fn is_safe_place_self_kw(val: &str) -> bool {
    matches!(
        val,
        "auto"
            | "normal"
            | "stretch"
            | "start"
            | "end"
            | "center"
            | "flex-start"
            | "flex-end"
            | "self-start"
            | "self-end"
            | "baseline"
    )
}

fn find_mergeable_group(
    decls: &[Decl<'_>],
    shorthand: &str,
    longhands: &[&str],
) -> Option<Vec<usize>> {
    let mut indices = Vec::with_capacity(longhands.len());
    for &lh in longhands {
        let pos = decls.iter().rposition(|d| d.prop == lh)?;
        indices.push(pos);
    }
    let min_idx = *indices.iter().min()?;
    let max_idx = *indices.iter().max()?;
    let important = decls[indices[0]].important;

    for &idx in &indices {
        if decls[idx].important != important {
            return None;
        }
        if !is_concrete_single_token(&decls[idx].value) {
            return None;
        }
        // Reject if the same longhand appears more than once (e.g. fallback pair).
        let count = decls.iter().filter(|d| d.prop == decls[idx].prop).count();
        if count != 1 {
            return None;
        }
    }

    // Ensure no intervening or later overlapping declaration (like an existing
    // shorthand or `all`) is reordered across our merged shorthand.
    for (k, d) in decls.iter().enumerate() {
        if indices.contains(&k) {
            continue;
        }
        if k > min_idx && properties_overlap(&d.prop, shorthand) {
            return None;
        }
    }
    // Check nothing between min_idx and max_idx overlaps any longhand either.
    for (k, d) in decls.iter().enumerate().take(max_idx + 1).skip(min_idx) {
        if indices.contains(&k) {
            continue;
        }
        if longhands.iter().any(|lh| properties_overlap(&d.prop, lh)) {
            return None;
        }
    }

    Some(indices)
}

fn apply_shorthand_replacement<'a>(decls: &mut Vec<Decl<'a>>, indices: &[usize], merged: Decl<'a>) {
    // Compare serialized cost including `;` separators between replaced decls.
    let old_cost: usize = indices
        .iter()
        .map(|&i| decls[i].serialized_len())
        .sum::<usize>()
        + indices.len().saturating_sub(1);
    if merged.serialized_len() >= old_cost {
        return;
    }

    let Some(&insert_at) = indices.iter().max() else {
        return;
    };
    decls[insert_at] = merged;
    let mut to_remove: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| i != insert_at)
        .collect();
    to_remove.sort_unstable_by(|a, b| b.cmp(a));
    for idx in to_remove {
        decls.remove(idx);
    }
}

fn merge_four_sided<'a>(decls: &mut Vec<Decl<'a>>, shorthand: &'static str, longhands: [&str; 4]) {
    let Some(indices) = find_mergeable_group(decls, shorthand, &longhands) else {
        return;
    };
    let raw = format!(
        "{} {} {} {}",
        decls[indices[0]].value,
        decls[indices[1]].value,
        decls[indices[2]].value,
        decls[indices[3]].value
    );
    let collapsed = collapse_box_tokens(&raw);
    let merged = Decl {
        prop: Cow::Borrowed(shorthand),
        value: Cow::Owned(collapsed),
        important: decls[indices[0]].important,
        is_custom: false,
    };
    apply_shorthand_replacement(decls, &indices, merged);
}

fn merge_two_sided<'a, F>(
    decls: &mut Vec<Decl<'a>>,
    shorthand: &'static str,
    longhands: [&str; 2],
    allow_val: F,
) where
    F: Fn(&str) -> bool,
{
    let Some(indices) = find_mergeable_group(decls, shorthand, &longhands) else {
        return;
    };
    let v0 = &decls[indices[0]].value;
    let v1 = &decls[indices[1]].value;
    if !allow_val(v0) || !allow_val(v1) {
        return;
    }
    let combined = if v0 == v1 {
        v0.clone()
    } else {
        Cow::Owned(format!("{v0} {v1}"))
    };
    let merged = Decl {
        prop: Cow::Borrowed(shorthand),
        value: combined,
        important: decls[indices[0]].important,
        is_custom: false,
    };
    apply_shorthand_replacement(decls, &indices, merged);
}

fn merge_container_shorthand<'a>(decls: &mut Vec<Decl<'a>>) {
    let Some(indices) =
        find_mergeable_group(decls, "container", &["container-name", "container-type"])
    else {
        return;
    };
    let name = &decls[indices[0]].value;
    let ctype = &decls[indices[1]].value;
    if name.eq_ignore_ascii_case("none") {
        return;
    }
    if !(ctype.eq_ignore_ascii_case("size")
        || ctype.eq_ignore_ascii_case("inline-size")
        || ctype.eq_ignore_ascii_case("normal"))
    {
        return;
    }
    let merged = Decl {
        prop: Cow::Borrowed("container"),
        value: Cow::Owned(format!("{name}/{ctype}")),
        important: decls[indices[0]].important,
        is_custom: false,
    };
    apply_shorthand_replacement(decls, &indices, merged);
}

fn merge_border_shorthand<'a>(decls: &mut Vec<Decl<'a>>) {
    let Some(indices) = find_mergeable_group(
        decls,
        "border",
        &["border-width", "border-style", "border-color"],
    ) else {
        return;
    };
    // The `border` shorthand resets `border-image` to `none`, unlike its
    // width/style/color longhands; abort if any earlier `border-image*` exists.
    let Some(&max_idx) = indices.iter().max() else {
        return;
    };
    let has_earlier_border_image = decls[..max_idx].iter().any(|d| {
        (property_overlap_mask(&d.prop) & GROUP_BORDER_IMAGE) != 0
            && strip_vendor_prefix(&d.prop) != "border"
    });
    if has_earlier_border_image {
        return;
    }
    let merged = Decl {
        prop: Cow::Borrowed("border"),
        value: Cow::Owned(format!(
            "{} {} {}",
            decls[indices[0]].value, decls[indices[1]].value, decls[indices[2]].value
        )),
        important: decls[indices[0]].important,
        is_custom: false,
    };
    apply_shorthand_replacement(decls, &indices, merged);
}

/// Cascade-safe canonical topological sort of one contiguous declaration run.
///
/// Preserves relative order whenever `properties_overlap(a.prop, b.prop)` is
/// true, while sorting independent declarations canonically by `(prop, value,
/// important)` so identical property clusters produce identical byte sequences
/// for Brotli LZ77 matching and same-body rule merging.
pub(super) fn sort_declarations_cascade_safe<'a>(decls: &mut Vec<Decl<'a>>) {
    let n = decls.len();
    if n <= 1 || n > MAX_PAIRWISE_DECLS {
        return;
    }
    if n <= 64 {
        sort_declarations_small(decls);
        return;
    }
    sort_declarations_large(decls);
}

/// Stack-allocated zero-heap-edge topological sort for rules with <= 64
/// declarations (covers >99.9% of CSS rules).
fn sort_declarations_small<'a>(decls: &mut Vec<Decl<'a>>) {
    let n = decls.len();
    let mut succ = [0u64; 64];
    let mut in_degree = [0u8; 64];
    let mut masks = [0u64; 64];
    for (idx, d) in decls.iter().enumerate() {
        masks[idx] = property_overlap_mask(&d.prop);
    }

    for i in 0..n {
        let mi = masks[i];
        for j in (i + 1)..n {
            let overlaps = ((mi & masks[j]) != 0)
                || ((mi == 0 || masks[j] == 0)
                    && properties_overlap(&decls[i].prop, &decls[j].prop));
            if overlaps {
                succ[i] |= 1u64 << j;
                in_degree[j] = in_degree[j].saturating_add(1);
            }
        }
    }

    let mut remaining: u64 = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
    let mut order = [0usize; 64];
    let mut ordered = 0usize;

    while remaining != 0 {
        let mut best: Option<usize> = None;
        let mut bits = remaining;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if in_degree[i] != 0 {
                continue;
            }
            if best.is_none_or(|b| decl_cmp(&decls[i], &decls[b]) == std::cmp::Ordering::Less) {
                best = Some(i);
            }
        }
        let Some(chosen) = best else {
            return;
        };
        remaining &= !(1u64 << chosen);
        order[ordered] = chosen;
        ordered += 1;
        let mut s = succ[chosen];
        while s != 0 {
            let next = s.trailing_zeros() as usize;
            s &= s - 1;
            in_degree[next] = in_degree[next].saturating_sub(1);
        }
    }

    let mut slots: Vec<Option<Decl>> = decls.drain(..).map(Some).collect();
    for &idx in &order[..ordered] {
        if let Some(decl) = slots[idx].take() {
            decls.push(decl);
        }
    }
}

fn sort_declarations_large<'a>(decls: &mut Vec<Decl<'a>>) {
    let n = decls.len();
    let mut in_degree = vec![0usize; n];
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut edge_count = 0usize;

    for i in 0..n {
        for j in (i + 1)..n {
            if properties_overlap(&decls[i].prop, &decls[j].prop) {
                edge_count += 1;
                if edge_count > MAX_SORT_EDGES {
                    return;
                }
                edges[i].push(j);
                in_degree[j] += 1;
            }
        }
    }

    let mut used = vec![false; n];
    let mut order = Vec::with_capacity(n);

    for _ in 0..n {
        let mut best: Option<usize> = None;
        for i in 0..n {
            if used[i] || in_degree[i] != 0 {
                continue;
            }
            if best.is_none_or(|b| decl_cmp(&decls[i], &decls[b]) == std::cmp::Ordering::Less) {
                best = Some(i);
            }
        }
        let Some(chosen) = best else {
            return;
        };
        used[chosen] = true;
        order.push(chosen);
        for &next in &edges[chosen] {
            in_degree[next] -= 1;
        }
    }

    let mut slots: Vec<Option<Decl>> = decls.drain(..).map(Some).collect();
    for idx in order {
        if let Some(decl) = slots[idx].take() {
            decls.push(decl);
        }
    }
}

fn decl_cmp(a: &Decl<'_>, b: &Decl<'_>) -> std::cmp::Ordering {
    a.prop
        .cmp(&b.prop)
        .then_with(|| a.value.cmp(&b.value))
        .then_with(|| a.important.cmp(&b.important))
}
