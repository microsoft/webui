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

/// Per-section multi-root static dependency map emitted as `dp`.
#[derive(Default)]
pub(super) struct SectionDepMap {
    entries: Vec<(String, DepEntry)>,
}

impl SectionDepMap {
    pub(super) fn emit(&self, out: &mut String) {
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

        let mut reachable: Vec<Vec<u64>> = (0..section_count).map(|_| vec![0u64; words]).collect();
        reachable[0].copy_from_slice(&needs[0]);
        propagate_top_down(meta, &interns, &needs, &mut reachable);

        let root = build_section_map(meta, 0, &interns, &needs, &reachable[0]);
        let mut blocks = Vec::with_capacity(meta.blocks.len());
        for i in 0..meta.blocks.len() {
            blocks.push(build_section_map(
                meta,
                i + 1,
                &interns,
                &needs,
                &reachable[i + 1],
            ));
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
    SectionDepMap { entries }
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
        } else if repeat.item_var != root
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
        assert!(json.contains(r#""dp":{"secret":[0]}"#), "{json}");
        assert!(json.contains(r#""dp":{"both":[0]}"#), "{json}");
    }

    #[test]
    fn repeat_shadows_item_var_and_propagates_outer_roots() {
        let html = r#"<div><h1>{{header}}</h1><ul><for each="row in rows"><li data-s="{{selected}}">{{row.name}}</li></for></ul></div>"#;
        let json = generate_compiled_template("test-rep-dp", html).unwrap();
        assert!(
            json.contains(r#""dp":{"header":[0],"rows":[1],"selected":[-1]}"#),
            "{json}"
        );
        // Repeat body: T=1 (row.name), A=1 (selected); `row` is shadowed so only `selected` is in block dp.
        assert!(json.contains(r#""dp":{"selected":[1]}"#), "{json}");
        assert!(!json.contains(r#""row":"#), "{json}");
    }

    #[test]
    fn repeat_with_only_item_bindings_omits_block_dp() {
        let html = r#"<ul><for each="item in items"><li>{{item.label}}</li></for></ul>"#;
        let json = generate_compiled_template("test-rep-clean", html).unwrap();
        assert_eq!(json.matches(r#""dp":"#).count(), 1, "{json}");
    }

    #[test]
    fn recursive_named_repeat_propagates_outer_root_through_cycle() {
        let html = r#"<ul><for id="node" each="n in tree"><li>{{n.name}} {{theme}}<if condition="n.children"><for id="node" each="n in n.children" /></if></li></for></ul>"#;
        let json = generate_compiled_template("test-rec", html).unwrap();
        assert!(json.contains(r#""dp":{"tree":[0],"theme":[-1]}"#), "{json}");
        // Inside node block: tx[0] reads theme AND child if[0] descends into recursive node.
        assert!(json.contains(r#""dp":{"theme":[0,-1]}"#), "{json}");
        assert!(!json.contains(r#""n":"#), "{json}");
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
