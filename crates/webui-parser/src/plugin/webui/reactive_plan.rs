// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::{
    condition_plan, emit_js_string, path_root, CompiledAttrBinding, CompiledAttrPart,
    ConditionExpr, TemplateMeta, TemplateSectionMeta,
};
use crate::virtual_repeat::VirtualColumns;
use std::collections::HashMap;
use std::fmt::Write as _;

/// Per-owner deduplicated path table emitted as `TemplateMeta.p`.
///
/// Single-segment paths emit as JSON strings (`"title"`); multi-segment dotted
/// paths emit as pre-split string arrays (`["row","meta","kind"]`) so the
/// browser walks segments directly with zero string slicing.
#[derive(Default)]
pub(super) struct PathTable {
    paths: Vec<String>,
    indices: HashMap<String, usize>,
}

impl PathTable {
    pub(super) fn intern(&mut self, path: &str) -> usize {
        if let Some(&idx) = self.indices.get(path) {
            return idx;
        }
        let idx = self.paths.len();
        let owned = path.to_owned();
        self.indices.insert(owned.clone(), idx);
        self.paths.push(owned);
        idx
    }

    pub(super) fn emit(&self, out: &mut String) {
        if self.paths.is_empty() {
            return;
        }
        out.push_str(",\"p\":[");
        for (index, path) in self.paths.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            if path.as_bytes().contains(&b'.') {
                out.push('[');
                for (seg_idx, segment) in path.split('.').enumerate() {
                    if seg_idx > 0 {
                        out.push(',');
                    }
                    emit_js_string(segment, out);
                }
                out.push(']');
            } else {
                emit_js_string(path, out);
            }
        }
        out.push(']');
    }
}

/// Static dependency entry for one root key inside a compiled section.
///
/// Each entry is a flat signed-integer list:
/// - `s >= 0` — direct slot index for a section with `T` texts, `A` attrs, `C` conds, `R` repeats:
///   - `0 .. T`: text run `s`
///   - `T .. T + A`: attr binding `s - T`
///   - `T + A .. T + A + C`: conditional `s - (T + A)` (toggle only)
///   - `T + A + C .. T + A + 2*C`: conditional `s - (T + A + C)` (toggle + descend if still active)
///   - `T + A + 2*C .. T + A + 2*C + R`: repeat `s - (T + A + 2*C)` (syncRepeat)
/// - `s < 0` — pure-descent child block `k = ~s` (`0..C` for conditionals, `C..C+R` for repeats),
///   emitted in reverse document order so LIFO stack pushes visit children in document order.
pub(super) struct DepEntry {
    slots: Vec<isize>,
}

impl DepEntry {
    fn emit(&self, out: &mut String) {
        out.push('[');
        for (index, value) in self.slots.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let _ = write!(out, "{value}");
        }
        out.push(']');
    }
}

const SKIP_NONE: u8 = 0;
const SKIP_FROZEN_AND_PRIMITIVE: u8 = 1;
const SKIP_PRIMITIVE_ONLY: u8 = 2;
const SKIP_IMMUTABLE: u8 = 3;

/// Per-section multi-root static dependency map emitted as `dp`.
#[derive(Default)]
pub(super) struct SectionDepMap {
    entries: Vec<(String, DepEntry)>,
    /// Build-time `<for>` row identity-skip capability emitted as `fs`:
    /// - `0`: none (not a repeat body, or subtree binds a native live property
    ///   such as `:value` / `:checked` to `item_var`)
    /// - `1`: shallow item paths only (depth <= 1, no complex `:prop` item
    ///   bindings, no nested `<for>` over item collections) — safe for
    ///   primitives and immutable `Object.freeze()` snapshots
    /// - `2`: no native live-property item bindings, but item paths traverse
    ///   nested sub-objects/collections — safe for primitives only
    skip_mode: u8,
}

impl SectionDepMap {
    pub(super) fn emit(&self, out: &mut String) {
        if self.skip_mode != SKIP_NONE {
            let _ = write!(out, ",\"fs\":{}", self.skip_mode);
        }
        if self.entries.is_empty() {
            return;
        }
        out.push_str(",\"dp\":{");
        for (index, (root, entry)) in self.entries.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            emit_js_string(root, out);
            out.push(':');
            entry.emit(out);
        }
        out.push('}');
    }
}

/// Build-time dependency plan across a component's root and all local/lazy blocks.
pub(super) struct DepPlan {
    root: SectionDepMap,
    blocks: Vec<SectionDepMap>,
}

impl DepPlan {
    pub(super) fn build(meta: &TemplateMeta) -> Self {
        let section_count = 1 + meta.blocks.len();
        let mut interns = RootInterner::default();
        for idx in 0..section_count {
            collect_all_roots(section_at(meta, idx), &mut interns);
        }
        if interns.roots.is_empty() {
            return Self {
                root: SectionDepMap::default(),
                blocks: (0..meta.blocks.len())
                    .map(|_| SectionDepMap::default())
                    .collect(),
            };
        }

        let words = interns.roots.len().div_ceil(64);
        let mut needs: Vec<Vec<u64>> = (0..section_count).map(|_| vec![0u64; words]).collect();
        for (idx, bits) in needs.iter_mut().enumerate() {
            mark_direct_roots(section_at(meta, idx), &interns, bits);
        }

        propagate_bottom_up(meta, &interns, &mut needs);

        let repeat_specs = collect_repeat_item_vars(meta, section_count);

        let mut reachable: Vec<Vec<u64>> = (0..section_count).map(|_| vec![0u64; words]).collect();
        reachable[0].copy_from_slice(&needs[0]);
        for (child_idx, spec) in repeat_specs.iter().enumerate().skip(1) {
            if let Some((item_var, _)) = spec {
                if let Some(item_id) = interns.get(item_var) {
                    if has_bit(&needs[child_idx], item_id) {
                        set_bit(&mut reachable[child_idx], item_id);
                    }
                }
            }
        }
        propagate_top_down(meta, &interns, &needs, &mut reachable);

        let repeat_item_var: Vec<Option<&str>> = repeat_specs
            .iter()
            .map(|spec| spec.map(|(name, _)| name))
            .collect();
        let emit_dp = compute_emit_dp(meta, &interns, &needs, &reachable, &repeat_item_var);

        let root = build_section_map(meta, 0, &interns, &needs, &reachable[0]);
        let mut blocks = Vec::with_capacity(meta.blocks.len());
        for i in 0..meta.blocks.len() {
            let s_idx = i + 1;
            let skip_mode = repeat_specs[s_idx].map_or(SKIP_NONE, |(item_var, immutable)| {
                classify_skip_safety(meta, s_idx, item_var, immutable)
            });
            let mut map = if emit_dp[s_idx] {
                let mut m = build_section_map(meta, s_idx, &interns, &needs, &reachable[s_idx]);
                if let Some(item_var) = repeat_item_var[s_idx] {
                    if !m.entries.is_empty() && !m.entries.iter().any(|(root, _)| root == item_var)
                    {
                        m.entries
                            .push((item_var.to_owned(), DepEntry { slots: Vec::new() }));
                    }
                }
                m
            } else {
                SectionDepMap::default()
            };
            map.skip_mode = skip_mode;
            blocks.push(map);
        }
        Self { root, blocks }
    }

    pub(super) fn root(&self) -> &SectionDepMap {
        &self.root
    }

    pub(super) fn block(&self, index: usize) -> &SectionDepMap {
        &self.blocks[index]
    }
}

#[derive(Default)]
struct RootInterner<'a> {
    roots: Vec<&'a str>,
    ids: HashMap<&'a str, usize>,
}

impl<'a> RootInterner<'a> {
    fn intern(&mut self, root: &'a str) {
        if root.is_empty() || self.ids.contains_key(root) {
            return;
        }
        let id = self.roots.len();
        self.ids.insert(root, id);
        self.roots.push(root);
    }

    fn get(&self, root: &str) -> Option<usize> {
        self.ids.get(root).copied()
    }
}

fn section_at(meta: &TemplateMeta, idx: usize) -> &TemplateSectionMeta {
    if idx == 0 {
        &meta.root
    } else {
        &meta.blocks[idx - 1]
    }
}

fn set_bit(bits: &mut [u64], id: usize) {
    bits[id >> 6] |= 1u64 << (id & 63);
}

fn has_bit(bits: &[u64], id: usize) -> bool {
    (bits[id >> 6] & (1u64 << (id & 63))) != 0
}

fn or_bits(dst: &mut [u64], src: &[u64], skip: Option<usize>) -> bool {
    let mut changed = false;
    for (word_idx, (d, &s)) in dst.iter_mut().zip(src.iter()).enumerate() {
        let mut val = s;
        if let Some(id) = skip {
            if (id >> 6) == word_idx {
                val &= !(1u64 << (id & 63));
            }
        }
        let next = *d | val;
        if next != *d {
            *d = next;
            changed = true;
        }
    }
    changed
}

fn or_masked_bits(dst: &mut [u64], src: &[u64], mask: &[u64], skip: Option<usize>) -> bool {
    let mut changed = false;
    for (word_idx, ((d, &s), &m)) in dst.iter_mut().zip(src.iter()).zip(mask.iter()).enumerate() {
        let mut val = s & m;
        if let Some(id) = skip {
            if (id >> 6) == word_idx {
                val &= !(1u64 << (id & 63));
            }
        }
        let next = *d | val;
        if next != *d {
            *d = next;
            changed = true;
        }
    }
    changed
}

fn visit_section_direct_roots<'a>(
    section: &'a TemplateSectionMeta,
    mut visit: impl FnMut(&'a str),
) {
    for (_, parts, _) in &section.text_runs {
        for part in parts {
            if let CompiledAttrPart::Dynamic(path) = part {
                visit(path_root(path));
            }
        }
    }
    for binding in &section.attr_bindings {
        visit_attr_roots(binding, &mut visit);
    }
    for (cond, _) in &section.conditionals {
        condition_plan::visit_paths(cond, |path| {
            visit(path_root(path));
            true
        });
    }
    for repeat in &section.repeats {
        visit(path_root(&repeat.collection));
    }
    for plan in &section.virtual_plans {
        visit_virtual_plan_roots(section, plan, &mut visit);
    }
}

fn visit_attr_roots<'a>(binding: &'a CompiledAttrBinding, visit: &mut impl FnMut(&'a str)) {
    match binding {
        CompiledAttrBinding::Simple { value, .. }
        | CompiledAttrBinding::Complex { value, .. }
        | CompiledAttrBinding::NativeStringProp { value, .. } => visit(path_root(value)),
        CompiledAttrBinding::Template { parts, .. } => {
            for part in parts {
                if let CompiledAttrPart::Dynamic(path) = part {
                    visit(path_root(path));
                }
            }
        }
        CompiledAttrBinding::Boolean { condition, .. }
        | CompiledAttrBinding::NativeBoolProp { condition, .. } => {
            condition_plan::visit_paths(condition, |path| {
                visit(path_root(path));
                true
            });
        }
    }
}

fn visit_virtual_plan_roots<'a>(
    section: &'a TemplateSectionMeta,
    plan: &'a super::CompiledVirtualPlan,
    visit: &mut impl FnMut(&'a str),
) {
    if let Some(ct) = &plan.count_path {
        visit(path_root(ct));
    }
    if let Some(st) = &plan.start_path {
        visit(path_root(st));
    }
    if let Some(VirtualColumns::Path(cp)) = &plan.columns {
        visit(path_root(cp));
    }
    if let Some(sticky) = &plan.sticky_condition {
        let item_var = section
            .repeats
            .get(plan.repeat_index)
            .map(|r| r.item_var.as_str());
        condition_plan::visit_paths(sticky, |path| {
            let root = path_root(path);
            if item_var != Some(root) {
                visit(root);
            }
            true
        });
    }
}

fn collect_all_roots<'a>(section: &'a TemplateSectionMeta, interns: &mut RootInterner<'a>) {
    visit_section_direct_roots(section, |root| interns.intern(root));
}

fn mark_direct_roots(section: &TemplateSectionMeta, interns: &RootInterner<'_>, bits: &mut [u64]) {
    visit_section_direct_roots(section, |root| {
        if let Some(id) = interns.get(root) {
            set_bit(bits, id);
        }
    });
}

fn propagate_bottom_up(meta: &TemplateMeta, interns: &RootInterner<'_>, needs: &mut [Vec<u64>]) {
    let section_count = needs.len();
    let mut changed = true;
    while changed {
        changed = false;
        for s_idx in 0..section_count {
            let section = section_at(meta, s_idx);
            for &(_, block_idx) in &section.conditionals {
                changed |= merge_child_needs(needs, s_idx, block_idx + 1, None);
            }
            for repeat in &section.repeats {
                let skip = interns.get(&repeat.item_var);
                changed |= merge_child_needs(needs, s_idx, repeat.block_index + 1, skip);
            }
        }
    }
}

fn merge_child_needs(
    needs: &mut [Vec<u64>],
    parent_idx: usize,
    child_idx: usize,
    skip: Option<usize>,
) -> bool {
    if child_idx >= needs.len() || child_idx == parent_idx {
        return false;
    }
    if parent_idx < child_idx {
        let (left, right) = needs.split_at_mut(child_idx);
        or_bits(&mut left[parent_idx], &right[0], skip)
    } else {
        let (left, right) = needs.split_at_mut(parent_idx);
        or_bits(&mut right[0], &left[child_idx], skip)
    }
}

fn propagate_top_down(
    meta: &TemplateMeta,
    interns: &RootInterner<'_>,
    needs: &[Vec<u64>],
    reachable: &mut [Vec<u64>],
) {
    let section_count = reachable.len();
    let mut changed = true;
    while changed {
        changed = false;
        for s_idx in 0..section_count {
            let section = section_at(meta, s_idx);
            for &(_, block_idx) in &section.conditionals {
                changed |= merge_parent_reachable(reachable, needs, s_idx, block_idx + 1, None);
            }
            for repeat in &section.repeats {
                let skip = interns.get(&repeat.item_var);
                changed |=
                    merge_parent_reachable(reachable, needs, s_idx, repeat.block_index + 1, skip);
            }
        }
    }
}

fn merge_parent_reachable(
    reachable: &mut [Vec<u64>],
    needs: &[Vec<u64>],
    parent_idx: usize,
    child_idx: usize,
    skip: Option<usize>,
) -> bool {
    if child_idx >= reachable.len() || child_idx == parent_idx {
        return false;
    }
    if parent_idx < child_idx {
        let (left, right) = reachable.split_at_mut(child_idx);
        or_masked_bits(&mut right[0], &left[parent_idx], &needs[child_idx], skip)
    } else {
        let (left, right) = reachable.split_at_mut(parent_idx);
        or_masked_bits(&mut left[child_idx], &right[0], &needs[child_idx], skip)
    }
}

fn build_section_map(
    meta: &TemplateMeta,
    s_idx: usize,
    interns: &RootInterner<'_>,
    needs: &[Vec<u64>],
    reachable_bits: &[u64],
) -> SectionDepMap {
    if reachable_bits.iter().all(|&word| word == 0) {
        return SectionDepMap::default();
    }
    let section = section_at(meta, s_idx);
    let mut entries = Vec::new();
    for (root_id, &root) in interns.roots.iter().enumerate() {
        if !has_bit(reachable_bits, root_id) {
            continue;
        }
        let entry = build_root_entry(section, root, root_id, needs);
        if !entry.slots.is_empty() {
            entries.push((root.to_owned(), entry));
        }
    }
    SectionDepMap {
        entries,
        skip_mode: SKIP_NONE,
    }
}

fn has_any_bit(bits: &[u64]) -> bool {
    bits.iter().any(|&word| word != 0)
}

fn has_any_bit_except(bits: &[u64], skip: Option<usize>) -> bool {
    for (word_idx, &word) in bits.iter().enumerate() {
        let mut val = word;
        if let Some(id) = skip {
            if (id >> 6) == word_idx {
                val &= !(1u64 << (id & 63));
            }
        }
        if val != 0 {
            return true;
        }
    }
    false
}

fn shares_any_bit_except(a: &[u64], b: &[u64], skip: Option<usize>) -> bool {
    for (word_idx, (&wa, &wb)) in a.iter().zip(b.iter()).enumerate() {
        let mut val = wa & wb;
        if let Some(id) = skip {
            if (id >> 6) == word_idx {
                val &= !(1u64 << (id & 63));
            }
        }
        if val != 0 {
            return true;
        }
    }
    false
}

fn collect_repeat_item_vars(
    meta: &TemplateMeta,
    section_count: usize,
) -> Vec<Option<(&str, bool)>> {
    let mut repeat_item_var: Vec<Option<(&str, bool)>> = vec![None; section_count];
    for s_idx in 0..section_count {
        for repeat in &section_at(meta, s_idx).repeats {
            let child_idx = repeat.block_index + 1;
            if child_idx < section_count {
                let prev_imm = repeat_item_var[child_idx].is_some_and(|(_, imm)| imm);
                repeat_item_var[child_idx] =
                    Some((repeat.item_var.as_str(), prev_imm || repeat.immutable));
            }
        }
    }
    repeat_item_var
}

fn count_bits_at_least_two(bits: &[u64]) -> bool {
    let mut total = 0u32;
    for &word in bits {
        total = total.saturating_add(word.count_ones());
        if total >= 2 {
            return true;
        }
    }
    false
}

fn compute_has_descendant_repeat(meta: &TemplateMeta, section_count: usize) -> Vec<bool> {
    let mut has_repeat: Vec<bool> = (0..section_count)
        .map(|idx| !section_at(meta, idx).repeats.is_empty())
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for s_idx in 0..section_count {
            if has_repeat[s_idx] {
                continue;
            }
            for &(_, block_idx) in &section_at(meta, s_idx).conditionals {
                let child_idx = block_idx + 1;
                if child_idx < section_count && has_repeat[child_idx] {
                    has_repeat[s_idx] = true;
                    changed = true;
                    break;
                }
            }
        }
    }
    has_repeat
}

struct CondDpContext<'a> {
    needs: &'a [Vec<u64>],
    reachable: &'a [Vec<u64>],
    has_descendant_repeat: &'a [bool],
}

fn compute_emit_dp(
    meta: &TemplateMeta,
    interns: &RootInterner<'_>,
    needs: &[Vec<u64>],
    reachable: &[Vec<u64>],
    repeat_item_var: &[Option<&str>],
) -> Vec<bool> {
    let section_count = reachable.len();
    let mut emit_dp = vec![false; section_count];
    emit_dp[0] = true;
    let has_descendant_repeat = compute_has_descendant_repeat(meta, section_count);
    let cond_ctx = CondDpContext {
        needs,
        reachable,
        has_descendant_repeat: &has_descendant_repeat,
    };

    for s_idx in 1..section_count {
        if let Some(item_var) = repeat_item_var[s_idx] {
            let skip = interns.get(item_var);
            if has_any_bit_except(&reachable[s_idx], skip)
                || !section_at(meta, s_idx).repeats.is_empty()
            {
                emit_dp[s_idx] = true;
            }
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for s_idx in 0..section_count {
            let section = section_at(meta, s_idx);
            changed |= propagate_cond_emit_dp(section, &cond_ctx, &mut emit_dp, s_idx);
            if !emit_dp[s_idx]
                && repeat_needs_parent_dp(section, interns, needs, &reachable[s_idx], &emit_dp)
            {
                emit_dp[s_idx] = true;
                changed = true;
            }
        }
    }
    emit_dp
}

fn propagate_cond_emit_dp(
    section: &TemplateSectionMeta,
    ctx: &CondDpContext<'_>,
    emit_dp: &mut [bool],
    s_idx: usize,
) -> bool {
    let section_count = emit_dp.len();
    let mut changed = false;
    for &(_, block_idx) in &section.conditionals {
        let child_idx = block_idx + 1;
        if child_idx >= section_count {
            continue;
        }
        // A conditional subtree whose bindings all depend on a single root and
        // contains no nested repeats needs no `dp` map: parent `dp[root]` only
        // descends when that root changes, so `$updateInstance` updates every
        // binding directly without redundant per-block `dp` metadata.
        let child_needs_dp =
            count_bits_at_least_two(&ctx.needs[child_idx]) || ctx.has_descendant_repeat[child_idx];
        if emit_dp[s_idx]
            && !emit_dp[child_idx]
            && child_needs_dp
            && has_any_bit(&ctx.reachable[child_idx])
        {
            emit_dp[child_idx] = true;
            changed = true;
        }
        if emit_dp[child_idx] && !emit_dp[s_idx] && has_any_bit(&ctx.reachable[s_idx]) {
            emit_dp[s_idx] = true;
            changed = true;
        }
    }
    changed
}

fn repeat_needs_parent_dp(
    section: &TemplateSectionMeta,
    interns: &RootInterner<'_>,
    needs: &[Vec<u64>],
    reachable_self: &[u64],
    emit_dp: &[bool],
) -> bool {
    for repeat in &section.repeats {
        let child_idx = repeat.block_index + 1;
        if child_idx >= emit_dp.len() || !emit_dp[child_idx] {
            continue;
        }
        let skip = interns.get(&repeat.item_var);
        if shares_any_bit_except(reachable_self, &needs[child_idx], skip) {
            return true;
        }
    }
    false
}

fn is_shallow_item_path(path: &str, item_var: &str) -> bool {
    if path == item_var {
        return true;
    }
    match path
        .strip_prefix(item_var)
        .and_then(|rest| rest.strip_prefix('.'))
    {
        Some(prop) => !prop.as_bytes().contains(&b'.'),
        None => true,
    }
}

fn add_derived_var<'a>(dst: &mut Vec<&'a str>, var: &'a str) -> bool {
    if dst.contains(&var) {
        return false;
    }
    dst.push(var);
    true
}

fn propagate_derived_vars<'a>(
    section_vars: &mut [Vec<&'a str>],
    parent_idx: usize,
    child_idx: usize,
    shadow_and_alias: Option<(&'a str, &'a str)>,
) -> bool {
    if child_idx >= section_vars.len() {
        return false;
    }
    if child_idx == parent_idx {
        if let Some((coll_root, alias)) = shadow_and_alias {
            if section_vars[parent_idx].contains(&coll_root) {
                return add_derived_var(&mut section_vars[parent_idx], alias);
            }
        }
        return false;
    }
    let (src, dst) = if parent_idx < child_idx {
        let (left, right) = section_vars.split_at_mut(child_idx);
        (&left[parent_idx], &mut right[0])
    } else {
        let (left, right) = section_vars.split_at_mut(parent_idx);
        (&right[0], &mut left[child_idx])
    };
    let mut changed = false;
    let shadowed = shadow_and_alias.map(|(_, alias)| alias);
    for &var in src {
        if Some(var) != shadowed {
            changed |= add_derived_var(dst, var);
        }
    }
    if let Some((coll_root, alias)) = shadow_and_alias {
        if src.contains(&coll_root) {
            changed |= add_derived_var(dst, alias);
        }
    }
    changed
}

fn classify_skip_safety(
    meta: &TemplateMeta,
    repeat_section_idx: usize,
    item_var: &str,
    immutable: bool,
) -> u8 {
    let section_count = 1 + meta.blocks.len();
    if repeat_section_idx >= section_count {
        return SKIP_NONE;
    }
    let mut section_vars: Vec<Vec<&str>> = vec![Vec::new(); section_count];
    let mut shallow_checked = vec![false; section_count];
    let mut stack = Vec::with_capacity(4);
    let mut frozen_safe = !immutable;
    section_vars[repeat_section_idx].push(item_var);
    stack.push(repeat_section_idx);
    while let Some(s_idx) = stack.pop() {
        let section = section_at(meta, s_idx);
        if section_has_any_live_prop(section, &section_vars[s_idx]) {
            return SKIP_NONE;
        }
        if frozen_safe && !shallow_checked[s_idx] {
            shallow_checked[s_idx] = true;
            if !section_is_frozen_safe(section, item_var) {
                frozen_safe = false;
            }
        }
        for &(_, block_idx) in &section.conditionals {
            if propagate_derived_vars(&mut section_vars, s_idx, block_idx + 1, None) {
                stack.push(block_idx + 1);
            }
        }
        for repeat in &section.repeats {
            let coll_root = path_root(&repeat.collection);
            if frozen_safe && coll_root == item_var {
                frozen_safe = false;
            }
            let child_idx = repeat.block_index + 1;
            if propagate_derived_vars(
                &mut section_vars,
                s_idx,
                child_idx,
                Some((coll_root, repeat.item_var.as_str())),
            ) {
                stack.push(child_idx);
            }
        }
    }
    if immutable {
        SKIP_IMMUTABLE
    } else if frozen_safe {
        SKIP_FROZEN_AND_PRIMITIVE
    } else {
        SKIP_PRIMITIVE_ONLY
    }
}

fn section_has_any_live_prop(section: &TemplateSectionMeta, vars: &[&str]) -> bool {
    section.attr_bindings.iter().any(|binding| match binding {
        CompiledAttrBinding::NativeStringProp { value, .. } => vars.contains(&path_root(value)),
        CompiledAttrBinding::NativeBoolProp { condition, .. } => {
            vars.iter().any(|&var| condition_reads_root(condition, var))
        }
        _ => false,
    })
}

fn section_is_frozen_safe(section: &TemplateSectionMeta, item_var: &str) -> bool {
    for (_, parts, _) in &section.text_runs {
        if !parts_are_frozen_safe(parts, item_var) {
            return false;
        }
    }
    for binding in &section.attr_bindings {
        if !attr_is_frozen_safe(binding, item_var) {
            return false;
        }
    }
    for (cond, _) in &section.conditionals {
        if !condition_is_frozen_safe(cond, item_var) {
            return false;
        }
    }
    for plan in &section.virtual_plans {
        if !virtual_plan_is_frozen_safe(section, plan, item_var) {
            return false;
        }
    }
    true
}

fn parts_are_frozen_safe(parts: &[CompiledAttrPart], item_var: &str) -> bool {
    parts.iter().all(|part| match part {
        CompiledAttrPart::Dynamic(path) => is_shallow_item_path(path, item_var),
        CompiledAttrPart::Static(_) => true,
    })
}

fn condition_is_frozen_safe(condition: &ConditionExpr, item_var: &str) -> bool {
    let mut safe = true;
    condition_plan::visit_paths(condition, |path| {
        if !is_shallow_item_path(path, item_var) {
            safe = false;
            false
        } else {
            true
        }
    });
    safe
}

fn attr_is_frozen_safe(binding: &CompiledAttrBinding, item_var: &str) -> bool {
    match binding {
        CompiledAttrBinding::Complex { value, .. } => path_root(value) != item_var,
        CompiledAttrBinding::Simple { value, .. }
        | CompiledAttrBinding::NativeStringProp { value, .. } => {
            is_shallow_item_path(value, item_var)
        }
        CompiledAttrBinding::Template { parts, .. } => parts_are_frozen_safe(parts, item_var),
        CompiledAttrBinding::Boolean { condition, .. }
        | CompiledAttrBinding::NativeBoolProp { condition, .. } => {
            condition_is_frozen_safe(condition, item_var)
        }
    }
}

fn virtual_plan_is_frozen_safe(
    section: &TemplateSectionMeta,
    plan: &super::CompiledVirtualPlan,
    item_var: &str,
) -> bool {
    if let Some(ct) = &plan.count_path {
        if !is_shallow_item_path(ct, item_var) {
            return false;
        }
    }
    if let Some(st) = &plan.start_path {
        if !is_shallow_item_path(st, item_var) {
            return false;
        }
    }
    if let Some(VirtualColumns::Path(cp)) = &plan.columns {
        if !is_shallow_item_path(cp, item_var) {
            return false;
        }
    }
    if let Some(sticky) = &plan.sticky_condition {
        let child_item = section
            .repeats
            .get(plan.repeat_index)
            .map(|r| r.item_var.as_str());
        if child_item != Some(item_var) && !condition_is_frozen_safe(sticky, item_var) {
            return false;
        }
    }
    true
}

fn slot_value(index: usize) -> isize {
    isize::try_from(index).unwrap_or(isize::MAX)
}

fn child_descent_value(child_index: usize) -> isize {
    !slot_value(child_index)
}

fn build_root_entry(
    section: &TemplateSectionMeta,
    root: &str,
    root_id: usize,
    needs: &[Vec<u64>],
) -> DepEntry {
    let text_len = section.text_runs.len();
    let attr_end = text_len + section.attr_bindings.len();
    let cond_len = section.conditionals.len();
    let cond_end = attr_end + cond_len;
    let cond_desc_end = cond_end + cond_len;

    let mut slots = Vec::new();
    let mut pure_children = Vec::new();

    for (i, (_, parts, _)) in section.text_runs.iter().enumerate() {
        if parts_read_root(parts, root) {
            slots.push(slot_value(i));
        }
    }
    for (i, binding) in section.attr_bindings.iter().enumerate() {
        if attr_reads_root(binding, root) {
            slots.push(slot_value(text_len + i));
        }
    }
    for (ci, (cond, block_idx)) in section.conditionals.iter().enumerate() {
        let cond_reads = condition_reads_root(cond, root);
        let child_needs = needs
            .get(*block_idx + 1)
            .is_some_and(|bits| has_bit(bits, root_id));
        if cond_reads && child_needs {
            slots.push(slot_value(cond_end + ci));
        } else if cond_reads {
            slots.push(slot_value(attr_end + ci));
        } else if child_needs {
            pure_children.push(ci);
        }
    }
    for (ri, repeat) in section.repeats.iter().enumerate() {
        let rep_reads =
            path_root(&repeat.collection) == root || virtual_plan_reads_root(section, ri, root);
        if rep_reads {
            slots.push(slot_value(cond_desc_end + ri));
        }
        if repeat.item_var != root
            && needs
                .get(repeat.block_index + 1)
                .is_some_and(|bits| has_bit(bits, root_id))
        {
            pure_children.push(cond_len + ri);
        }
    }

    // Reverse document order so pushing onto the runtime LIFO stack visits children in document order.
    for &child_idx in pure_children.iter().rev() {
        slots.push(child_descent_value(child_idx));
    }

    DepEntry { slots }
}

fn parts_read_root(parts: &[CompiledAttrPart], root: &str) -> bool {
    parts.iter().any(|part| match part {
        CompiledAttrPart::Dynamic(path) => path_root(path) == root,
        CompiledAttrPart::Static(_) => false,
    })
}

fn attr_reads_root(binding: &CompiledAttrBinding, root: &str) -> bool {
    match binding {
        CompiledAttrBinding::Simple { value, .. }
        | CompiledAttrBinding::Complex { value, .. }
        | CompiledAttrBinding::NativeStringProp { value, .. } => path_root(value) == root,
        CompiledAttrBinding::Template { parts, .. } => parts_read_root(parts, root),
        CompiledAttrBinding::Boolean { condition, .. }
        | CompiledAttrBinding::NativeBoolProp { condition, .. } => {
            condition_reads_root(condition, root)
        }
    }
}

fn condition_reads_root(condition: &ConditionExpr, root: &str) -> bool {
    let mut matched = false;
    condition_plan::visit_paths(condition, |path| {
        if path_root(path) == root {
            matched = true;
            false
        } else {
            true
        }
    });
    matched
}

fn virtual_plan_reads_root(section: &TemplateSectionMeta, repeat_idx: usize, root: &str) -> bool {
    for plan in &section.virtual_plans {
        if plan.repeat_index != repeat_idx {
            continue;
        }
        let mut matched = false;
        visit_virtual_plan_roots(section, plan, &mut |found| {
            if found == root {
                matched = true;
            }
        });
        if matched {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::plugin::webui::{compile_to_metadata, generate_compiled_template};

    #[test]
    fn path_table_interns_and_splits_dotted_paths() {
        let html = r#"<div><span>{{title}}</span><p data-k="{{row.meta.kind}}">{{row.meta.kind}}</p></div>"#;
        let json = generate_compiled_template("test-paths", html).unwrap();
        assert!(json.contains(r#""v":8"#), "{json}");
        assert!(
            json.contains(r#""p":["title",["row","meta","kind"]]"#),
            "{json}"
        );
        assert!(json.contains(r#""dp":{"title":[0],"row":[1,2]}"#), "{json}");
    }

    #[test]
    fn nested_if_and_empty_text_only_if_set_child_descent() {
        let html =
            r#"<div><if condition="show">{{secret}}</if><if condition="both">{{both}}</if></div>"#;
        let json = generate_compiled_template("test-cond-mask", html).unwrap();
        // T=0, A=0, C=2:
        // - show: cond 0 only -> [0]
        // - secret: pure descent into cond 0 -> [-1]
        // - both: cond 1 toggle+descend -> [3]
        assert!(
            json.contains(r#""dp":{"show":[0],"both":[3],"secret":[-1]}"#),
            "{json}"
        );
        // Single-root repeat-free `<if>` children omit redundant `dp` maps;
        // `updateRoot` reconciles them directly via `$updateInstance`.
        assert!(!json.contains(r#""dp":{"secret":[0]}"#), "{json}");
        assert!(!json.contains(r#""dp":{"both":[0]}"#), "{json}");

        // Multi-root `<if>` children still emit `dp` so unrelated root writes stay targeted.
        let multi = r#"<div><if condition="show"><span>{{a}}</span><em>{{b}}</em></if></div>"#;
        let multi_json = generate_compiled_template("test-cond-multi", multi).unwrap();
        assert!(
            multi_json.contains(r#""dp":{"a":[0],"b":[1]}"#),
            "{multi_json}"
        );
    }

    #[test]
    fn repeat_shadows_item_var_and_propagates_outer_roots() {
        let html = r#"<div><h1>{{header}}</h1><ul><for each="row in rows"><li data-s="{{selected}}">{{row.name}}</li></for></ul></div>"#;
        let json = generate_compiled_template("test-rep-dp", html).unwrap();
        assert!(
            json.contains(r#""dp":{"header":[0],"rows":[1],"selected":[-1]}"#),
            "{json}"
        );
        // Repeat body: T=1 (row.name), A=1 (selected); root dp still excludes shadowed `row`,
        // while the repeat block emits `dp["row"]` for scoped row updates and `"fs":1` for shallow frozen skips.
        assert!(
            json.contains(r#""fs":1,"dp":{"row":[0],"selected":[1]}"#),
            "{json}"
        );
    }

    #[test]
    fn repeat_with_only_item_bindings_omits_block_dp() {
        let html = r#"<ul><for each="item in items"><li>{{item.label}}</li></for></ul>"#;
        let json = generate_compiled_template("test-rep-clean", html).unwrap();
        assert_eq!(json.matches(r#""dp":"#).count(), 1, "{json}");
        assert!(json.contains(r#""fs":1"#), "{json}");
    }

    #[test]
    fn recursive_named_repeat_propagates_outer_root_through_cycle() {
        let html = r#"<ul><for id="node" each="n in tree"><li>{{n.name}} {{theme}}<if condition="n.children"><for id="node" each="n in n.children" /></if></li></for></ul>"#;
        let json = generate_compiled_template("test-rec", html).unwrap();
        assert!(json.contains(r#""dp":{"tree":[0],"theme":[-1]}"#), "{json}");
        // Inside node block: tx[0] reads theme + n, cond[0] reads n and descends into recursive node.
        // Because a nested <for> iterates `n.children`, `"fs":2` (primitive-only) is emitted instead of `"fs":1`.
        assert!(
            json.contains(r#""fs":2,"dp":{"n":[0,2],"theme":[0,-1]}"#),
            "{json}"
        );
        assert!(!json.contains(r#""fs":1"#), "{json}");
    }

    #[test]
    fn frozen_safe_marks_shallow_item_paths_and_rejects_deep_complex_nested_or_live_prop() {
        let shallow = r#"<ul><for each="row in rows"><li ?data-on="{{row.active}}" data-id="{{row.id}}"><if condition="row.visible"><span>{{row.label}}</span></if></li></for></ul>"#;
        let shallow_json = generate_compiled_template("test-fs-shallow", shallow).unwrap();
        assert!(shallow_json.contains(r#""fs":1"#), "{shallow_json}");

        let deep_text = r#"<ul><for each="row in rows"><li>{{row.meta.count}}</li></for></ul>"#;
        let deep_json = generate_compiled_template("test-fs-deep", deep_text).unwrap();
        assert!(deep_json.contains(r#""fs":2"#), "{deep_json}");
        assert!(!deep_json.contains(r#""fs":1"#), "{deep_json}");

        let nested_len = r#"<ul><for each="row in rows"><li>{{row.tags.length}}</li></for></ul>"#;
        let len_json = generate_compiled_template("test-fs-len", nested_len).unwrap();
        assert!(len_json.contains(r#""fs":2"#), "{len_json}");
        assert!(!len_json.contains(r#""fs":1"#), "{len_json}");

        let deep_in_if = r#"<ul><for each="row in rows"><li><if condition="show">{{row.meta.count}}</if></li></for></ul>"#;
        let if_json = generate_compiled_template("test-fs-if", deep_in_if).unwrap();
        assert!(if_json.contains(r#""fs":2"#), "{if_json}");
        assert!(!if_json.contains(r#""fs":1"#), "{if_json}");

        let complex_prop =
            r#"<ul><for each="row in rows"><x-card :item="{{row}}"></x-card></for></ul>"#;
        let complex_json = generate_compiled_template("test-fs-complex", complex_prop).unwrap();
        assert!(complex_json.contains(r#""fs":2"#), "{complex_json}");
        assert!(!complex_json.contains(r#""fs":1"#), "{complex_json}");

        let nested_for = r#"<ul><for each="row in rows"><li><for each="tag in row.tags"><span>{{tag}}</span></for></li></for></ul>"#;
        let nested_json = generate_compiled_template("test-fs-nested", nested_for).unwrap();
        // Outer row block iterates `row.tags` (`fs: 2`), while inner tag block reads `tag` directly (`fs: 1`).
        assert_eq!(nested_json.matches(r#""fs":1"#).count(), 1, "{nested_json}");
        assert_eq!(nested_json.matches(r#""fs":2"#).count(), 1, "{nested_json}");
        assert!(
            nested_json.contains(r#""h":"<span></span>","l":[3,1],"tx":[[[1,0],[2]]],"fs":1"#),
            "{nested_json}"
        );

        // Native live-property bindings reading `item_var` disable skipping entirely (no `fs`).
        let live_input =
            r#"<ul><for each="item in items"><li><input :value="{{item}}"></li></for></ul>"#;
        let live_json = generate_compiled_template("test-fs-live-str", live_input).unwrap();
        assert!(!live_json.contains(r#""fs":"#), "{live_json}");

        let live_bool = r#"<ul><for each="row in rows"><li><if condition="edit"><input type="checkbox" :checked="{{row.done}}"></if></li></for></ul>"#;
        let live_bool_json = generate_compiled_template("test-fs-live-bool", live_bool).unwrap();
        assert!(!live_bool_json.contains(r#""fs":"#), "{live_bool_json}");

        // Opt-in `<for ... immutable>` emits `"fs":3` across deep paths, `:prop`, and nested `<for>`,
        // while still omitting `fs` when a native live form property binds to `item_var`.
        let imm_chat = r#"<div><for each="turn in turns" immutable key="{{turn.id}}"><article>{{turn.author.name}}<x-card :turn="{{turn}}"></x-card><for each="step in turn.steps"><span>{{step.name}}</span></for></article></for></div>"#;
        let imm_json = generate_compiled_template("test-fs-imm", imm_chat).unwrap();
        assert!(imm_json.contains(r#""fs":3"#), "{imm_json}");

        let imm_live = r#"<ul><for each="row in rows" immutable><li><input :value="{{row.text}}"></li></for></ul>"#;
        let imm_live_json = generate_compiled_template("test-fs-imm-live", imm_live).unwrap();
        assert!(!imm_live_json.contains(r#""fs":"#), "{imm_live_json}");

        // Nested item-derived loop variable binding a native live property also disables `fs:3` on the outer loop.
        let nested_imm_live = r#"<ul><for each="row in rows" immutable><li><for each="field in row.fields"><input :value="{{field.text}}"></for></li></for></ul>"#;
        let nested_imm_live_json =
            generate_compiled_template("test-fs-imm-nested-live", nested_imm_live).unwrap();
        assert!(
            !nested_imm_live_json.contains(r#""fs":3"#),
            "{nested_imm_live_json}"
        );

        // An unrelated nested `<for>` that shadows `row` does NOT disable `fs:3` on the outer loop.
        let shadowed_imm = r#"<ul><for each="row in rows" immutable><li>{{row.name}}<for each="row in other"><input :value="{{row.text}}"></for></li></for></ul>"#;
        let shadowed_imm_json =
            generate_compiled_template("test-fs-imm-shadowed", shadowed_imm).unwrap();
        assert!(
            shadowed_imm_json.contains(r#""fs":3"#),
            "{shadowed_imm_json}"
        );

        let bad_imm = crate::plugin::webui::compile_to_metadata(
            "test-bad-imm",
            r#"<for each="row in rows" immutable="false"><span>{{row.name}}</span></for>"#.into(),
            Vec::new(),
        )
        .err()
        .expect("immutable=\"false\" must fail");
        let crate::ParserError::Template(diag) = bad_imm else {
            panic!("expected template diagnostic");
        };
        assert_eq!(
            diag.error_code(),
            Some(crate::diagnostic::codes::INVALID_FOR_IMMUTABLE)
        );
    }

    #[test]
    fn collection_root_shared_with_row_body_emits_sync_and_descent() {
        let html = r#"<ul><for each="row in state.rows"><li class="{{state.theme}}">{{row.name}}</li></for></ul>"#;
        let json = generate_compiled_template("test-shared-root", html).unwrap();
        assert!(json.contains(r#""dp":{"state":[0,-1]}"#), "{json}");
        assert!(
            json.contains(r#""fs":1,"dp":{"state":[1],"row":[0]}"#),
            "{json}"
        );

        let with_len =
            r#"<ul><for each="row in rows"><li>{{row.name}} of {{rows.length}}</li></for></ul>"#;
        let len_json = generate_compiled_template("test-rows-len", with_len).unwrap();
        assert!(len_json.contains(r#""dp":{"rows":[0,-1]}"#), "{len_json}");
        assert!(
            len_json.contains(r#""fs":1,"dp":{"rows":[0],"row":[0]}"#),
            "{len_json}"
        );
    }

    #[test]
    fn repeat_with_only_outer_bindings_emits_empty_item_var_slot_in_dp() {
        let html = r#"<ul><for each="row in rows"><li class="{{theme}}">Static</li></for></ul>"#;
        let json = generate_compiled_template("test-outer-only", html).unwrap();
        assert!(
            json.contains(r#""fs":1,"dp":{"theme":[0],"row":[]}"#),
            "{json}"
        );
    }

    #[test]
    fn nested_for_with_outer_item_var_emits_scoped_dp_at_both_levels() {
        let html = r#"<div><for each="row in rows"><section><h2>{{row.title}}</h2><for each="child in row.children"><span>{{child.name}}</span><em>{{row.badge}}</em></for></section></for></div>"#;
        let json = generate_compiled_template("test-nested-scoped", html).unwrap();
        // Outer row block has tx[0] (row.title), r[0] (row.children -> slot 1), and descends `row` into r[0] (-1).
        assert!(json.contains(r#""dp":{"row":[0,1,-1]}"#), "{json}");
        // Inner child block has tx[0] (child.name), tx[1] (row.badge), and is frozen-safe on `child`.
        assert!(
            json.contains(r#""fs":1,"dp":{"row":[1],"child":[0]}"#),
            "{json}"
        );
    }

    #[test]
    fn shared_named_repeat_respects_per_callsite_shadowing() {
        let html = concat!(
            r#"<for each="left in lefts"><for id="shared" each="item in left.items"><p title="{{left.label}}">{{right.label}} {{item.name}}</p></for></for>"#,
            r#"<for each="right in rights"><for id="shared" each="item in right.items"/></for>"#,
        );
        let json = generate_compiled_template("test-shared-shadow", html).unwrap();
        // Root: lefts -> rep 0, rights -> rep 1; `right` descends only into rep 0 (-1), `left` only into rep 1 (-2).
        assert!(json.contains(r#""right":[-1]"#), "{json}");
        assert!(json.contains(r#""left":[-2]"#), "{json}");
    }

    #[test]
    fn child_descent_handles_more_than_32_child_blocks() {
        let mut html = String::from("<div>");
        for i in 0..35 {
            html.push_str(&format!(
                r#"<if condition="f{i}"><span>{{{{shared}}}}</span></if>"#
            ));
        }
        html.push_str("</div>");
        let meta = compile_to_metadata("test-wide-mask", html.as_str().into(), Vec::new()).unwrap();
        assert_eq!(meta.root.conditionals.len(), 35);
        let json = generate_compiled_template("test-wide-mask", &html).unwrap();
        assert!(json.contains(r#""shared":[-35,-34,"#), "{json}");
        assert!(json.contains(",-2,-1]"), "{json}");
    }
}
