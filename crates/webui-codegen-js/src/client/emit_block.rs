// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Per-component and per-block monomorphic ES module emitter for AOT client JS.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use crate::client::emit_leaf::{emit_leaf_row_block, LeafRowSpec};
use crate::client::expr::{
    emit_condition_expr, emit_event_arg_expr, emit_parts_expr, emit_path_expr,
    emit_path_spec_literal, emit_paths_known_guard_skip, ExprCtx, ExprFlags, HoistedGuard,
    RuntimeImports, ScopeCtx, ScopeLookup,
};
use crate::client::layout::{
    can_unroll_mount_html, html_may_have_custom_elements, scan_empty_elements, LayoutTree,
};
use crate::client::parse_meta::{
    AttrBindingMeta, AttrOperand, AttrPart, BlockMeta, BlockRef, ComponentMeta, EventArg,
    EventBindingMeta, PathSpec, PlanAtom, PlannedCond, RepeatMeta, RootEventMeta, ShadowDomConfig,
    TemplateSlot, TextRunMeta,
};
use crate::js_str::{push_js_string, push_prop_access};
use crate::CodegenError;

const RAW_MARKER_BOUNDARY_BASE: i32 = 0x4000_0000;
/// Cap unrolled `firstElementChild`/`nextElementSibling` chains to keep large
/// template blocks compact in JS source and V8 parse/bytecode heap.
const UNROLL_WALK_LIMIT: usize = 8;
/// Minimum simple single-root or member bindings before emitting a compact
/// module-level descriptor array (`_pb` / `_po`) instead of inline statements.
const MIN_PATCH_TABLE_LEN: usize = 3;
/// Minimum event listeners in a block before emitting a batch `_evs(...)` table.
const MIN_EVENT_TABLE_LEN: usize = 4;
/// Minimum text/cond placeholder slots in `_m` before emitting a batch `_ms(...)` table.
const MIN_MOUNT_SLOT_TABLE_LEN: usize = 4;

/// Per-block analyzed metadata across a single component.
struct BlockAnalysis {
    scope: ScopeCtx,
    is_leaf_row: bool,
    leaf_only: bool,
    /// True when this empty `<if>` wrapper block is only referenced by fused
    /// `<if><for>` conditionals and can be completely omitted from output.
    elided_by_fusion: bool,
    /// Single-segment `key` property name when every `<for>` targeting this leaf
    /// row is keyed on the same item property (provably cold during `_lp` updates).
    leaf_key_prop: Option<String>,
}

/// One `<if>` conditional fused at compile time with its sole child leaf `<for>`.
struct FusedCondRepeat<'a> {
    orig_cond_idx: usize,
    fused_rep_idx: usize,
    cond: &'a crate::client::parse_meta::CondMeta,
    repeat: &'a RepeatMeta,
    leaf_bi: usize,
}

/// Per-section `<if><for>` fusion plan mapping original `conds` indices to either
/// remaining runtime `v.cd[]` slots or appended `v.rp[]` gated leaf repeats.
struct SectionFusion<'a> {
    fused: Vec<FusedCondRepeat<'a>>,
    cond_to_runtime: Vec<Option<usize>>,
    cond_to_fused: Vec<Option<usize>>,
    active_conds: Vec<usize>,
    /// Per runtime repeat index (`0..block.repeats.len() + fused.len()`): true when
    /// proven to be the sole child of an empty static container element (`parent > 0`),
    /// allowing anchorless mount/hydrate/bulk-clear with zero `<!--wr-->` comment node.
    anchorless: Vec<bool>,
}

fn compute_anchorless_repeats(
    block: &BlockMeta,
    fused: &[FusedCondRepeat<'_>],
    active_conds: &[usize],
) -> Vec<bool> {
    let plain_len = block.repeats.len();
    let total = plain_len + fused.len();
    if total == 0 {
        return Vec::new();
    }
    let Some(empty_els) = scan_empty_elements(&block.html, &block.layout) else {
        return vec![false; total];
    };
    let mut slot_counts = vec![0usize; block.layout.len()];
    for t in &block.texts {
        if let Some(c) = slot_counts.get_mut(t.slot.parent) {
            *c += 1;
        }
    }
    for &orig_ci in active_conds {
        if let Some(c) = slot_counts.get_mut(block.conds[orig_ci].slot.parent) {
            *c += 1;
        }
    }
    for r in &block.repeats {
        if let Some(c) = slot_counts.get_mut(r.slot.parent) {
            *c += 1;
        }
    }
    for f in fused {
        if let Some(c) = slot_counts.get_mut(f.cond.slot.parent) {
            *c += 1;
        }
    }

    let mut out = vec![false; total];
    for (i, r) in block.repeats.iter().enumerate() {
        let is_virtual = block.virtual_plans.iter().any(|vp| vp.repeat_index == i);
        let p = r.slot.parent;
        if !is_virtual
            && p > 0
            && r.slot.before == 0
            && r.slot.order == 0
            && empty_els.get(p).copied().unwrap_or(false)
            && slot_counts.get(p).copied().unwrap_or(0) == 1
            && (block.layout[p] >> 1) == 0
        {
            out[i] = true;
        }
    }
    for (fk, f) in fused.iter().enumerate() {
        let p = f.cond.slot.parent;
        if p > 0
            && f.cond.slot.before == 0
            && f.cond.slot.order == 0
            && empty_els.get(p).copied().unwrap_or(false)
            && slot_counts.get(p).copied().unwrap_or(0) == 1
            && (block.layout[p] >> 1) == 0
        {
            out[plain_len + fk] = true;
        }
    }
    out
}

fn is_fusible_cond_for_wrapper(
    meta: &ComponentMeta,
    analysis: &[BlockAnalysis],
    cb_idx: usize,
) -> Option<usize> {
    let child = meta.blocks.get(cb_idx)?;
    if !child.html.is_empty()
        || child.layout.len() > 1
        || !child.texts.is_empty()
        || !child.attrs.is_empty()
        || !child.attr_groups.is_empty()
        || !child.conds.is_empty()
        || !child.events.is_empty()
        || !child.refs.is_empty()
        || !child.virtual_plans.is_empty()
        || child.repeats.len() != 1
    {
        return None;
    }
    let rep = &child.repeats[0];
    if rep.slot.parent != 0 {
        return None;
    }
    let BlockRef::Local(row_bi) = rep.target else {
        return None;
    };
    analysis
        .get(row_bi)
        .is_some_and(|a| a.is_leaf_row)
        .then_some(row_bi)
}

fn plan_section_fusion<'a>(
    block: &'a BlockMeta,
    meta: &'a ComponentMeta,
    analysis: &[BlockAnalysis],
) -> SectionFusion<'a> {
    let mut fused = Vec::new();
    let mut cond_to_runtime = vec![None; block.conds.len()];
    let mut cond_to_fused = vec![None; block.conds.len()];
    let mut active_conds = Vec::with_capacity(block.conds.len());
    for (orig_ci, c) in block.conds.iter().enumerate() {
        let leaf_match = match c.target {
            BlockRef::Local(cb_idx) => {
                is_fusible_cond_for_wrapper(meta, analysis, cb_idx).map(|row_bi| (cb_idx, row_bi))
            }
            _ => None,
        };
        if let Some((cb_idx, leaf_bi)) = leaf_match {
            let fk = fused.len();
            cond_to_fused[orig_ci] = Some(fk);
            fused.push(FusedCondRepeat {
                orig_cond_idx: orig_ci,
                fused_rep_idx: block.repeats.len() + fk,
                cond: c,
                repeat: &meta.blocks[cb_idx].repeats[0],
                leaf_bi,
            });
        } else {
            let rt_idx = active_conds.len();
            cond_to_runtime[orig_ci] = Some(rt_idx);
            active_conds.push(orig_ci);
        }
    }
    let anchorless = compute_anchorless_repeats(block, &fused, &active_conds);
    SectionFusion {
        fused,
        cond_to_runtime,
        cond_to_fused,
        active_conds,
        anchorless,
    }
}

/// Shared emission state for one component.
struct CompEmitCtx<'a> {
    ci: usize,
    meta: &'a ComponentMeta,
    ssr_only_html: bool,
    is_lazy: bool,
    analysis: Vec<BlockAnalysis>,
    external_blocks: &'a HashMap<String, String>,
    imports: &'a mut RuntimeImports,
    /// Deduplicated static event dispatcher functions emitted before the component.
    event_dispatchers: Vec<String>,
    event_dispatcher_map: HashMap<String, usize>,
    /// Deduplicated static repeat key functions emitted before the component.
    key_fns: Vec<String>,
    key_fn_map: HashMap<String, usize>,
    /// Tracks which local blocks `0..meta.blocks.len()` have already been emitted
    /// so `_db` knows whether a `BlockRef::Local(bi)` is safe to reference eagerly.
    emitted_blocks: Vec<bool>,
    /// Optional 31-bit dirty-key bitmask map (`root_key -> 1 << i`) for the component's root section.
    root_key_bits: Option<HashMap<String, u32>>,
}

struct RootDirtyKeys {
    keys: Vec<String>,
    groups: Vec<usize>,
    has_dg: bool,
    can_reuse_tr: bool,
}

fn compute_root_dirty_keys(meta: &ComponentMeta) -> Option<RootDirtyKeys> {
    if meta.root.deps.is_empty() {
        return None;
    }
    let tx_len = meta.root.texts.len();
    let a_len = meta.root.attrs.len();
    let c_len = meta.root.conds.len();
    let cond_end = tx_len + a_len + c_len;
    let cond_desc_end = cond_end + c_len;
    let mut next_gid = 0usize;
    let mut group_by_slots: HashMap<&[isize], usize> = HashMap::new();
    let mut groups: Vec<usize> = Vec::with_capacity(meta.root.deps.len());
    for slots in meta.root.deps.values() {
        let forwards_key = slots.iter().any(|&slot| {
            slot < 0 || usize::try_from(slot).is_ok_and(|s| s >= cond_end && s < cond_desc_end)
        });
        let gid = if forwards_key {
            let id = next_gid;
            next_gid += 1;
            id
        } else if let Some(&existing) = group_by_slots.get(slots.as_slice()) {
            existing
        } else {
            let id = next_gid;
            next_gid += 1;
            group_by_slots.insert(slots.as_slice(), id);
            id
        };
        groups.push(gid);
    }
    let has_dg = next_gid < groups.len();
    let can_reuse_tr = meta.root.deps.len() == meta.template_roots.len()
        && if has_dg {
            meta.root
                .deps
                .keys()
                .zip(meta.template_roots.iter())
                .all(|(dk, tr)| dk == tr)
        } else {
            meta.template_roots
                .iter()
                .all(|tr| meta.root.deps.contains_key(tr))
        };
    let keys = if can_reuse_tr {
        meta.template_roots.clone()
    } else {
        meta.root.deps.keys().cloned().collect()
    };
    Some(RootDirtyKeys {
        keys,
        groups,
        has_dg,
        can_reuse_tr,
    })
}

fn build_root_key_bits(meta: &ComponentMeta) -> Option<HashMap<String, u32>> {
    // Components with raw HTML (`{{{...}}}`, which can throw under Trusted Types),
    // complex `:prop` child flushes (`kind == 1`), or custom elements in their root
    // template rely on write-order per-key isolation across throws and mid-batch disconnects.
    if meta.root.has_raw_text()
        || meta.root.attrs.iter().any(|a| a.kind == 1)
        || html_may_have_custom_elements(&meta.root.html)
        || meta
            .blocks
            .iter()
            .any(|b| b.has_raw_text() || b.attrs.iter().any(|a| a.kind == 1))
    {
        return None;
    }
    let rdk = compute_root_dirty_keys(meta)?;
    if rdk.keys.is_empty() || rdk.keys.len() > 31 {
        return None;
    }
    let mut map = HashMap::with_capacity(rdk.keys.len());
    for (i, key) in rdk.keys.into_iter().enumerate() {
        map.insert(key, 1u32 << i);
    }
    Some(map)
}

fn emit_block_target_expr(
    out: &mut String,
    ci: usize,
    target: &BlockRef,
    external_blocks: &HashMap<String, String>,
) {
    match target {
        BlockRef::Local(bi) => {
            let _ = write!(out, "_b{ci}_{bi}");
        }
        BlockRef::Owner(bi) => {
            let _ = write!(out, "_ownerBlocks[{bi}]");
        }
        BlockRef::External(id) => {
            if let Some(alias) = external_blocks.get(id) {
                out.push_str(alias);
            } else {
                push_js_string(out, id);
            }
        }
    }
}

impl<'a> CompEmitCtx<'a> {
    fn intern_event_dispatcher(&mut self, args: &[EventArg], scope: &ScopeCtx) -> String {
        if args.is_empty() {
            return "0".to_owned();
        }
        if args.len() == 1 {
            match &args[0] {
                EventArg::Event => return "1".to_owned(),
                EventArg::Str(s) => {
                    let mut lit = String::with_capacity(s.len() + 2);
                    push_js_string(&mut lit, s);
                    return lit;
                }
                EventArg::Bool(b) => return if *b { "true" } else { "false" }.to_owned(),
                EventArg::Null => return "null".to_owned(),
                EventArg::Num(n) if n.is_finite() && *n != 0.0 && *n != 1.0 => {
                    return n.to_string();
                }
                _ => {}
            }
        }
        if args.iter().all(|a| !matches!(a, EventArg::Path(_))) {
            let mut arr = String::from("[");
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    arr.push(',');
                }
                match arg {
                    EventArg::Event => {
                        self.imports.need("_U");
                        arr.push_str("_U");
                    }
                    EventArg::Str(s) => push_js_string(&mut arr, s),
                    EventArg::Bool(b) => arr.push_str(if *b { "true" } else { "false" }),
                    EventArg::Null => arr.push_str("null"),
                    EventArg::Num(n) => {
                        if n.is_finite() {
                            let _ = write!(arr, "{n}");
                        } else {
                            arr.push_str("null");
                        }
                    }
                    EventArg::Path(_) => unreachable!(),
                }
            }
            arr.push(']');
            return arr;
        }
        let mut flags = ExprFlags::default();
        let mut args_js = String::new();
        for arg in args {
            args_js.push(',');
            emit_event_arg_expr(&mut args_js, arg, scope, self.imports, &mut flags);
        }
        let body = if flags.uses_tmp {
            format!("(h,m,ev,s)=>{{let _a;m.call(h{args_js});}}")
        } else {
            format!("(h,m,ev,s)=>m.call(h{args_js})")
        };
        if let Some(&idx) = self.event_dispatcher_map.get(&body) {
            return format!("_ea{}_{idx}", self.ci);
        }
        let idx = self.event_dispatchers.len();
        self.event_dispatcher_map.insert(body.clone(), idx);
        let name = format!("_ea{}_{idx}", self.ci);
        self.event_dispatchers
            .push(format!("const {name}={body};\n"));
        name
    }

    fn intern_key_fn(&mut self, body: String) -> String {
        if let Some(&idx) = self.key_fn_map.get(&body) {
            return format!("_k{}_{idx}", self.ci);
        }
        let idx = self.key_fns.len();
        self.key_fn_map.insert(body.clone(), idx);
        let name = format!("_k{}_{idx}", self.ci);
        self.key_fns.push(format!("const {name}={body};\n"));
        name
    }
}

/// Compute an iterative post-order topological emission order for local blocks
/// `0..meta.blocks.len()` so non-cyclic child blocks are emitted before their parents.
fn compute_block_emit_order(meta: &ComponentMeta) -> Vec<usize> {
    let n = meta.blocks.len();
    let mut order = Vec::with_capacity(n);
    // 0 = unvisited, 1 = visiting (on stack), 2 = finished
    let mut state = vec![0u8; n];
    let mut stack: Vec<(usize, bool)> = Vec::with_capacity(n);

    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        stack.push((start, false));
        while let Some((bi, expanded)) = stack.pop() {
            if expanded {
                if state[bi] != 2 {
                    state[bi] = 2;
                    order.push(bi);
                }
                continue;
            }
            if state[bi] != 0 {
                continue;
            }
            state[bi] = 1;
            stack.push((bi, true));
            let b = &meta.blocks[bi];
            for c in b.conds.iter().rev() {
                if let BlockRef::Local(child) = c.target {
                    if child < n && state[child] == 0 {
                        stack.push((child, false));
                    }
                }
            }
            for r in b.repeats.iter().rev() {
                if let BlockRef::Local(child) = r.target {
                    if child < n && state[child] == 0 {
                        stack.push((child, false));
                    }
                }
            }
        }
    }
    order
}

/// Emit a standalone lazy `<if lazy>` body descriptor (`const _b0_r = { ... };`
/// and `const _lbs = [...];`) compiled from a `ClientFragmentData.template_json`.
pub(crate) fn emit_lazy_fragment(
    out: &mut String,
    meta: &ComponentMeta,
    external_blocks: &HashMap<String, String>,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    let empty_exports = BTreeSet::new();
    let analysis = analyze_blocks(meta, &empty_exports, true);
    let emit_order = compute_block_emit_order(meta);
    let mut ctx = CompEmitCtx {
        ci: 0,
        meta,
        ssr_only_html: false,
        is_lazy: true,
        analysis,
        external_blocks,
        imports,
        event_dispatchers: Vec::new(),
        event_dispatcher_map: HashMap::new(),
        key_fns: Vec::new(),
        key_fn_map: HashMap::new(),
        emitted_blocks: vec![false; meta.blocks.len()],
        root_key_bits: None,
    };
    let mut body = String::with_capacity(1024);
    for bi in emit_order {
        if ctx.analysis[bi].elided_by_fusion {
            ctx.emitted_blocks[bi] = true;
            continue;
        }
        let block = &meta.blocks[bi];
        let is_leaf = ctx.analysis[bi].is_leaf_row;
        let leaf_only = ctx.analysis[bi].leaf_only;
        if is_leaf {
            if let Some(bp) = &block.blueprint {
                let spec = LeafRowSpec {
                    block,
                    bp,
                    cold_key_prop: ctx.analysis[bi].leaf_key_prop.as_deref(),
                };
                emit_leaf_row_block(&mut body, (0, bi), &spec, ctx.imports)?;
            }
        }
        if !leaf_only {
            let scope = ctx.analysis[bi].scope.clone();
            emit_general_block(&mut body, &mut ctx, Some(bi), block, &scope)?;
        }
        ctx.emitted_blocks[bi] = true;
    }
    // Emit the lazy fragment's root as a removable non-root block with dynamic outer
    // scope access (`has_dynamic_outer: true`) so `<if lazy>` inside `<for>` reads
    // enclosing loop variables as well as host state.
    let lazy_scope = ScopeCtx::Block {
        own_item_var: None,
        known_outer: Vec::new(),
        has_dynamic_outer: true,
    };
    emit_general_block_with_suffix(&mut body, &mut ctx, ("r", false), &meta.root, &lazy_scope)?;

    for disp in &ctx.event_dispatchers {
        out.push_str(disp);
    }
    for kf in &ctx.key_fns {
        out.push_str(kf);
    }
    out.push_str(&body);
    out.push_str("const _lbs=[_h0_r");
    for (bi, analysis) in ctx.analysis.iter().enumerate() {
        if analysis.elided_by_fusion {
            continue;
        }
        if analysis.is_leaf_row {
            let _ = write!(out, ",_lh0_{bi}");
        }
        if !analysis.leaf_only {
            let _ = write!(out, ",_h0_{bi}");
        }
    }
    out.push_str("];\n");
    Ok(())
}

/// Parameters for emitting a single compiled component with a caller-chosen index prefix `ci`.
pub(crate) struct ComponentEmitSpec<'a> {
    pub(crate) ci: usize,
    pub(crate) meta: &'a ComponentMeta,
    pub(crate) ssr_only_html: bool,
    pub(crate) exported_blocks: &'a BTreeSet<usize>,
}

/// Emit all helper functions, block descriptors, and the top-level component
/// descriptor `const _c0 = { ... };` for a standalone component module.
pub(crate) fn emit_component(
    out: &mut String,
    meta: &ComponentMeta,
    ssr_only_html: bool,
    exported_blocks: &BTreeSet<usize>,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    emit_component_indexed(
        out,
        &ComponentEmitSpec {
            ci: 0,
            meta,
            ssr_only_html,
            exported_blocks,
        },
        imports,
    )
}

/// Emit all helper functions, block descriptors, and `const _c{ci} = { ... };`
/// using the caller-specified component index `ci` so multiple single-owner
/// components can be safely inlined into one module without symbol collisions.
pub(crate) fn emit_component_indexed(
    out: &mut String,
    spec: &ComponentEmitSpec<'_>,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    let empty_externals = HashMap::new();
    let analysis = analyze_blocks(spec.meta, spec.exported_blocks, false);
    let emit_order = compute_block_emit_order(spec.meta);
    let root_key_bits = build_root_key_bits(spec.meta);
    let mut ctx = CompEmitCtx {
        ci: spec.ci,
        meta: spec.meta,
        ssr_only_html: spec.ssr_only_html,
        is_lazy: false,
        analysis,
        external_blocks: &empty_externals,
        imports,
        event_dispatchers: Vec::new(),
        event_dispatcher_map: HashMap::new(),
        key_fns: Vec::new(),
        key_fn_map: HashMap::new(),
        emitted_blocks: vec![false; spec.meta.blocks.len()],
        root_key_bits,
    };

    let mut body = String::with_capacity(2048);

    // Emit local blocks in post-order (children before parents) so data-driven `_db`
    // block descriptors can reference child `_b{ci}_{child}` bindings directly without TDZ.
    for bi in emit_order {
        if ctx.analysis[bi].elided_by_fusion {
            ctx.emitted_blocks[bi] = true;
            continue;
        }
        let block = &spec.meta.blocks[bi];
        let is_leaf = ctx.analysis[bi].is_leaf_row;
        let leaf_only = ctx.analysis[bi].leaf_only;
        if is_leaf {
            if let Some(bp) = &block.blueprint {
                let spec = LeafRowSpec {
                    block,
                    bp,
                    cold_key_prop: ctx.analysis[bi].leaf_key_prop.as_deref(),
                };
                emit_leaf_row_block(&mut body, (ctx.ci, bi), &spec, ctx.imports)?;
            }
        }
        if !leaf_only {
            let scope = ctx.analysis[bi].scope.clone();
            emit_general_block(&mut body, &mut ctx, Some(bi), block, &scope)?;
        }
        ctx.emitted_blocks[bi] = true;
    }

    // Emit root section descriptor `_b{ci}_r`.
    emit_general_block(&mut body, &mut ctx, None, &spec.meta.root, &ScopeCtx::Root)?;

    // Flush deduplicated event dispatchers and repeat key functions before blocks.
    for disp in &ctx.event_dispatchers {
        out.push_str(disp);
    }
    for kf in &ctx.key_fns {
        out.push_str(kf);
    }
    out.push_str(&body);

    // Emit component descriptor `_c{ci}`.
    emit_component_descriptor(out, &mut ctx, spec.ssr_only_html)?;
    Ok(())
}

/// Iteratively analyze lexical scopes and leaf-row eligibility for all blocks in a component
/// using an O(V + E) monotone lattice (at most 3 state transitions per block, zero chain explosion).
fn analyze_blocks(
    meta: &ComponentMeta,
    exported_blocks: &BTreeSet<usize>,
    is_lazy_root: bool,
) -> Vec<BlockAnalysis> {
    let count = meta.blocks.len();
    let mut used_by_cond = vec![false; count];
    let mut used_in_foreign = vec![false; count];
    let mut repeat_vars: Vec<Option<Option<String>>> = vec![None; count];
    let mut repeat_key_props: Vec<Option<Option<String>>> = vec![None; count];
    // Per-block merged outer scope chain (enclosing frames ABOVE block `bi`):
    // None = unvisited, Some(Some(chain)) = unique outer chain, Some(None) = dynamic.
    let mut outer_chains: Vec<Option<Option<Vec<String>>>> = vec![None; count];
    // Per-block merged body scope chain (frames VISIBLE INSIDE block `bi`).
    let mut body_chains: Vec<Option<Option<Vec<String>>>> = vec![None; count];

    let mut queue: Vec<Option<usize>> = vec![None];
    let mut in_queue = vec![false; count];

    while let Some(sec) = queue.pop() {
        let (block, cur_body_chain, parent_foreign) = match sec {
            None => (&meta.root, (!is_lazy_root).then(Vec::new), false),
            Some(bi) => {
                in_queue[bi] = false;
                (
                    &meta.blocks[bi],
                    body_chains[bi].clone().flatten(),
                    used_in_foreign[bi],
                )
            }
        };
        let section_foreign = parent_foreign || html_has_foreign_container(&block.html);

        for c in &block.conds {
            let BlockRef::Local(bi) = c.target else {
                continue;
            };
            if bi >= count {
                continue;
            }
            used_by_cond[bi] = true;
            let mut changed = false;
            if section_foreign && !used_in_foreign[bi] {
                used_in_foreign[bi] = true;
                changed = true;
            }
            if merge_outer_chain(&mut outer_chains[bi], cur_body_chain.as_deref()) {
                changed = true;
            }
            if merge_outer_chain(&mut body_chains[bi], cur_body_chain.as_deref()) {
                changed = true;
            }
            if changed && !in_queue[bi] {
                in_queue[bi] = true;
                queue.push(Some(bi));
            }
        }

        for r in &block.repeats {
            let BlockRef::Local(bi) = r.target else {
                continue;
            };
            if bi >= count {
                continue;
            }
            let mut changed = false;
            if section_foreign && !used_in_foreign[bi] {
                used_in_foreign[bi] = true;
                changed = true;
            }
            match &mut repeat_vars[bi] {
                slot @ None => {
                    *slot = Some(Some(r.item_var.clone()));
                    changed = true;
                }
                Some(Some(existing)) if !existing.is_empty() && existing != &r.item_var => {
                    *existing = String::new();
                    changed = true;
                }
                _ => {}
            }
            let kp = r.key_path.and_then(|kr| match meta.paths.get(kr) {
                Some(PathSpec::Single(p)) if !p.is_empty() && p != "length" => Some(p.as_str()),
                _ => None,
            });
            match (&mut repeat_key_props[bi], kp) {
                (slot @ None, Some(p)) => *slot = Some(Some(p.to_owned())),
                (slot @ None, None) => *slot = Some(None),
                (slot @ Some(Some(_)), Some(p))
                    if slot.as_ref().and_then(|v| v.as_deref()) != Some(p) =>
                {
                    *slot = Some(None);
                }
                (slot @ Some(Some(_)), None) => *slot = Some(None),
                _ => {}
            }
            if merge_outer_chain(&mut outer_chains[bi], cur_body_chain.as_deref()) {
                changed = true;
            }
            let next_body = match &cur_body_chain {
                Some(c) if c.len() < 8 => {
                    let mut next = c.clone();
                    next.push(r.item_var.clone());
                    Some(next)
                }
                _ => None,
            };
            if merge_outer_chain(&mut body_chains[bi], next_body.as_deref()) {
                changed = true;
            }
            if changed && !in_queue[bi] {
                in_queue[bi] = true;
                queue.push(Some(bi));
            }
        }
    }

    let mut out = Vec::with_capacity(count);
    for bi in 0..count {
        let block = &meta.blocks[bi];
        let conflicting_repeat_var = matches!(&repeat_vars[bi], Some(Some(v)) if v.is_empty());
        let mixed_cond_and_repeat = used_by_cond[bi] && repeat_vars[bi].is_some();
        let own_item_var = if !mixed_cond_and_repeat {
            match &repeat_vars[bi] {
                Some(Some(var)) if !var.is_empty() => Some(var.clone()),
                _ => None,
            }
        } else {
            None
        };
        let (known_outer, has_dynamic_outer) = if conflicting_repeat_var || mixed_cond_and_repeat {
            (Vec::new(), true)
        } else {
            match &outer_chains[bi] {
                None | Some(None) => (Vec::new(), true),
                Some(Some(chain)) => {
                    let base_hop = usize::from(own_item_var.is_some());
                    let mut pairs: Vec<(String, usize)> = Vec::with_capacity(chain.len());
                    let mut seen_vars: HashSet<&str> = HashSet::new();
                    if let Some(ref own) = own_item_var {
                        seen_vars.insert(own.as_str());
                    }
                    // Walk innermost to outermost so shadowed names map to the nearest frame.
                    for (rev_idx, name) in chain.iter().rev().enumerate() {
                        if seen_vars.insert(name.as_str()) {
                            pairs.push((name.clone(), base_hop + rev_idx));
                        }
                    }
                    (pairs, false)
                }
            }
        };
        let is_leaf_row = block.blueprint.is_some()
            && block.skip_mode == 3
            && repeat_vars[bi].is_some()
            && !used_in_foreign[bi]
            && can_unroll_mount_html(&block.html, &block.layout);
        let leaf_only = is_leaf_row && !used_by_cond[bi] && !exported_blocks.contains(&bi);

        out.push(BlockAnalysis {
            scope: ScopeCtx::Block {
                own_item_var,
                known_outer,
                has_dynamic_outer,
            },
            is_leaf_row,
            leaf_only,
            elided_by_fusion: false,
            leaf_key_prop: repeat_key_props[bi].clone().flatten(),
        });
    }
    for bi in 0..count {
        if used_by_cond[bi]
            && repeat_vars[bi].is_none()
            && !exported_blocks.contains(&bi)
            && is_fusible_cond_for_wrapper(meta, &out, bi).is_some()
        {
            out[bi].elided_by_fusion = true;
        }
    }
    out
}

fn html_has_foreign_container(html: &str) -> bool {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i + 4 <= len {
        if bytes[i] == b'<' {
            let is_svg = bytes[i + 1].eq_ignore_ascii_case(&b's')
                && bytes[i + 2].eq_ignore_ascii_case(&b'v')
                && bytes[i + 3].eq_ignore_ascii_case(&b'g')
                && (i + 4 == len
                    || bytes[i + 4].is_ascii_whitespace()
                    || bytes[i + 4] == b'>'
                    || bytes[i + 4] == b'/');
            let is_math = i + 5 <= len
                && bytes[i + 1].eq_ignore_ascii_case(&b'm')
                && bytes[i + 2].eq_ignore_ascii_case(&b'a')
                && bytes[i + 3].eq_ignore_ascii_case(&b't')
                && bytes[i + 4].eq_ignore_ascii_case(&b'h')
                && (i + 5 == len
                    || bytes[i + 5].is_ascii_whitespace()
                    || bytes[i + 5] == b'>'
                    || bytes[i + 5] == b'/');
            if is_svg || is_math {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn merge_outer_chain(slot: &mut Option<Option<Vec<String>>>, incoming: Option<&[String]>) -> bool {
    match (slot, incoming) {
        (s, None) => {
            if matches!(s, Some(None)) {
                false
            } else {
                *s = Some(None);
                true
            }
        }
        (s @ None, Some(inc)) => {
            *s = Some(Some(inc.to_vec()));
            true
        }
        (s @ Some(Some(_)), Some(inc)) if s.as_ref().and_then(|v| v.as_deref()) != Some(inc) => {
            *s = Some(None);
            true
        }
        _ => false,
    }
}

/// Deduplicate `v.t[]` element slots across attributes targeting the same element.
fn build_attr_slots(block: &BlockMeta) -> (Vec<usize>, Vec<usize>) {
    let mut slot_of_attr = vec![0usize; block.attrs.len()];
    let mut unique_targets: Vec<usize> = Vec::with_capacity(block.attr_groups.len());
    let mut target_to_slot: HashMap<usize, usize> = HashMap::with_capacity(block.attr_groups.len());
    for g in &block.attr_groups {
        let slot = match target_to_slot.get(&g.target) {
            Some(&existing) => existing,
            None => {
                let next = unique_targets.len();
                unique_targets.push(g.target);
                target_to_slot.insert(g.target, next);
                next
            }
        };
        for j in 0..g.count {
            if let Some(cell) = slot_of_attr.get_mut(g.start + j) {
                *cell = slot;
            }
        }
    }
    (slot_of_attr, unique_targets)
}

/// Owned hoisted root guard state held by [`SectionEmit`] while emitting a patch group.
enum ActiveHoist {
    Single(String),
    Partial { root: String, obj_var: &'static str },
}

impl ActiveHoist {
    fn as_guard(&self) -> HoistedGuard<'_> {
        match self {
            Self::Single(r) => HoistedGuard::Single(r.as_str()),
            Self::Partial { root, obj_var } => HoistedGuard::Partial {
                root: root.as_str(),
                obj_var,
            },
        }
    }
}

/// Section-scoped emitter state avoiding repetitive multi-parameter signatures.
struct SectionEmit<'a, 'b> {
    ctx: &'a mut CompEmitCtx<'b>,
    block: &'b BlockMeta,
    scope: &'a ScopeCtx,
    suffix: &'a str,
    is_root: bool,
    root_events: &'a [RootEventMeta],
    attr_slots: Vec<usize>,
    unique_attr_targets: Vec<usize>,
    hoisted: Option<ActiveHoist>,
    share_wire: bool,
    wire_needs_elements: bool,
    fusion: SectionFusion<'b>,
}

impl<'a, 'b> SectionEmit<'a, 'b> {
    fn expr_ctx<'c>(&'c mut self, flags: &'c mut ExprFlags) -> ExprCtx<'c> {
        ExprCtx {
            paths: &self.ctx.meta.paths,
            scope: self.scope,
            imports: self.ctx.imports,
            flags,
        }
    }

    fn emit_unrolled_walk(
        &mut self,
        out: &mut String,
        tree: &LayoutTree,
        closure: &[usize],
        ssr_root_skip: bool,
    ) {
        let root_var = if ssr_root_skip { "rt" } else { "_r" };
        for &idx in closure {
            let prev = tree.prev_sib_of[idx];
            let parent = tree.parent_of[idx];
            if prev > 0 {
                if ssr_root_skip {
                    self.ctx.imports.need("_ns");
                    let _ = writeln!(out, "  const _e{idx}=_ns(_e{prev});");
                } else {
                    let _ = writeln!(out, "  const _e{idx}=_e{prev}?.nextElementSibling;");
                }
            } else if parent == 0 {
                if ssr_root_skip {
                    self.ctx.imports.need("_fc");
                    let _ = writeln!(out, "  const _e{idx}=_fc({root_var},rs);");
                } else {
                    let _ = writeln!(out, "  const _e{idx}={root_var}.firstElementChild;");
                }
            } else if ssr_root_skip {
                self.ctx.imports.need("_fc");
                let _ = writeln!(out, "  const _e{idx}=_fc(_e{parent});");
            } else {
                let _ = writeln!(out, "  const _e{idx}=_e{parent}?.firstElementChild;");
            }
        }
    }
}

/// Emit a general section descriptor `_b{ci}_r` (root) or `_b{ci}_{bi}` (block).
fn emit_general_block<'b>(
    out: &mut String,
    ctx: &mut CompEmitCtx<'b>,
    block_idx: Option<usize>,
    block: &'b BlockMeta,
    scope: &ScopeCtx,
) -> Result<(), CodegenError> {
    let suffix = match block_idx {
        None => "r".to_owned(),
        Some(bi) => bi.to_string(),
    };
    emit_general_block_with_suffix(out, ctx, (&suffix, block_idx.is_none()), block, scope)
}

fn emit_general_block_with_suffix<'b>(
    out: &mut String,
    ctx: &mut CompEmitCtx<'b>,
    target: (&str, bool),
    block: &'b BlockMeta,
    scope: &ScopeCtx,
) -> Result<(), CodegenError> {
    let (suffix, is_root) = target;
    let ci = ctx.ci;
    let ssr_only_html = is_root && ctx.ssr_only_html;
    let root_events = if is_root {
        ctx.meta.root_events.as_slice()
    } else {
        &[]
    };

    // Emit static template HTML object (elided to `""` for proven SSR-only roots).
    let _ = write!(out, "const _h{ci}_{suffix}={{h:");
    push_js_string(out, if ssr_only_html { "" } else { &block.html });
    out.push_str("};\n");

    // 100%-static blocks (both non-root and root) reuse the shared `_stb` runtime factory
    // instead of emitting 3 per-block functions (~420 B + 3 V8 SharedFunctionInfo closures).
    let is_pure_static = !ssr_only_html
        && block.texts.is_empty()
        && block.attrs.is_empty()
        && block.conds.is_empty()
        && block.repeats.is_empty()
        && block.events.is_empty()
        && root_events.is_empty()
        && block.refs.is_empty()
        && block.skip_mode != 3;
    if is_pure_static {
        ctx.imports.need("_stb");
        let stb_flags =
            usize::from(html_may_have_custom_elements(&block.html)) | (usize::from(is_root) << 1);
        if stb_flags != 0 {
            let _ = writeln!(
                out,
                "const _b{ci}_{suffix}=_stb(_h{ci}_{suffix},{stb_flags});"
            );
        } else {
            let _ = writeln!(out, "const _b{ci}_{suffix}=_stb(_h{ci}_{suffix});");
        }
        return Ok(());
    }

    let needed = collect_needed_elements(block);
    let (attr_slots, unique_attr_targets) = build_attr_slots(block);
    let wire_needs_elements = block.has_inner_bindings() && !needed.is_empty();
    let has_prime_attr = block.attrs.iter().any(|a| a.kind == 1 || a.kind == 6);
    let use_data_block = !block.has_raw_text() && block.virtual_plans.is_empty() && !has_prime_attr;
    let fusion = plan_section_fusion(block, ctx.meta, &ctx.analysis);

    if use_data_block {
        let mut se = SectionEmit {
            ctx,
            block,
            scope,
            suffix,
            is_root,
            root_events,
            attr_slots,
            unique_attr_targets,
            hoisted: None,
            share_wire: false,
            wire_needs_elements,
            fusion,
        };
        se.emit_patch(out)?;
        return se.emit_data_block(out, ssr_only_html);
    }

    let layout_tree = LayoutTree::from_ssr_layout(&block.layout);
    let unroll_within_limit = layout_tree.as_ref().is_some_and(|tree| {
        can_unroll_mount_html(&block.html, &block.layout)
            && unroll_closure(tree, &needed).len() <= UNROLL_WALK_LIMIT
    });
    let wire_count: usize = block
        .events
        .iter()
        .map(|eg| eg.bindings.len())
        .sum::<usize>()
        + root_events.len()
        + block.refs.len();
    let shared_work = wire_count + unique_attr_targets.len();
    let simple_ssr_eligible = !block.has_raw_text()
        && block.conds.is_empty()
        && block.repeats.is_empty()
        && unroll_within_limit;
    let share_wire = !ssr_only_html
        && (wire_count >= 2 || shared_work >= 3)
        && (!simple_ssr_eligible || shared_work >= 4);
    let use_simple_ssr = simple_ssr_eligible && !share_wire;

    if block.has_inner_bindings() && !use_simple_ssr {
        let _ = write!(out, "const _l{ci}_{suffix}=[");
        for (i, &shape) in block.layout.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{shape}");
        }
        out.push_str("];\n");
    }

    let mut se = SectionEmit {
        ctx,
        block,
        scope,
        suffix,
        is_root,
        root_events,
        attr_slots,
        unique_attr_targets,
        hoisted: None,
        share_wire,
        wire_needs_elements,
        fusion,
    };

    if se.share_wire {
        se.emit_shared_wire_fn(out);
    }
    if !ssr_only_html {
        se.emit_mount(out)?;
    }
    se.emit_hydrate(out, use_simple_ssr)?;
    se.emit_patch(out)?;

    // Emit section descriptor object
    if ssr_only_html {
        let _ = write!(
            out,
            "const _b{ci}_{suffix}={{h:_h{ci}_{suffix},m:0,y:_y{ci}_{suffix},p:_p{ci}_{suffix}"
        );
    } else {
        let _ = write!(
            out,
            "const _b{ci}_{suffix}={{h:_h{ci}_{suffix},m:_m{ci}_{suffix},y:_y{ci}_{suffix},p:_p{ci}_{suffix}"
        );
    }
    if block.html.is_empty() {
        out.push_str(",e:1");
    }
    if block.skip_mode == 3 {
        out.push_str(",fs:3");
    }
    let mut lazy_ids: Vec<&str> = Vec::new();
    for c in &block.conds {
        if let BlockRef::External(id) = &c.target {
            if !ctx.external_blocks.contains_key(id) && !lazy_ids.contains(&id.as_str()) {
                lazy_ids.push(id.as_str());
            }
        }
    }
    if !lazy_ids.is_empty() {
        out.push_str(",lz:[");
        for (i, id) in lazy_ids.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, id);
        }
        out.push(']');
    }
    out.push_str("};\n");
    Ok(())
}

/// Compute the minimal set of element indices `1..N` referenced by a section's bindings.
fn collect_needed_elements(block: &BlockMeta) -> Vec<usize> {
    let mut set = HashSet::new();
    for t in &block.texts {
        if t.slot.parent > 0 {
            set.insert(t.slot.parent);
        }
    }
    for g in &block.attr_groups {
        if g.target > 0 {
            set.insert(g.target);
        }
    }
    for c in &block.conds {
        if c.slot.parent > 0 {
            set.insert(c.slot.parent);
        }
    }
    for r in &block.repeats {
        if r.slot.parent > 0 {
            set.insert(r.slot.parent);
        }
    }
    for vp in &block.virtual_plans {
        if let Some(sr) = vp.scroll_root_elem {
            if sr > 0 {
                set.insert(sr);
            }
        }
    }
    for eg in &block.events {
        for b in &eg.bindings {
            if b.target > 0 {
                set.insert(b.target);
            }
        }
    }
    for &(_, target) in &block.refs {
        if target > 0 {
            set.insert(target);
        }
    }
    let mut list: Vec<usize> = set.into_iter().collect();
    list.sort_unstable();
    list
}

/// Compute the exact closure of element ordinals required to reach `needed` via
/// `firstElementChild` / `nextElementSibling` from root `0`, in ascending pre-order.
fn unroll_closure(tree: &LayoutTree, needed: &[usize]) -> Vec<usize> {
    let mut included = vec![false; tree.parent_of.len()];
    let mut stack: Vec<usize> = needed.to_vec();
    while let Some(idx) = stack.pop() {
        if idx == 0 || idx >= included.len() || included[idx] {
            continue;
        }
        included[idx] = true;
        let prev = tree.prev_sib_of[idx];
        if prev > 0 && !included[prev] {
            stack.push(prev);
        }
        let parent = tree.parent_of[idx];
        if parent > 0 && !included[parent] {
            stack.push(parent);
        }
    }
    let mut out = Vec::new();
    for (idx, &yes) in included.iter().enumerate().skip(1) {
        if yes {
            out.push(idx);
        }
    }
    out
}

fn el_ref(idx: usize, unrolled: bool, root_var: &str, arr_var: &str) -> String {
    if idx == 0 {
        root_var.to_owned()
    } else if unrolled {
        format!("_e{idx}")
    } else {
        format!("{arr_var}[{idx}]")
    }
}

#[derive(Clone, Copy)]
enum SlotKind {
    Text(usize),
    Raw(usize, usize),
    Cond(usize),
    Repeat(usize),
}

#[derive(Clone, Copy)]
enum CondPatchMode<'a> {
    Toggle,
    Cascade,
    Unified(&'a [String]),
}

#[derive(Clone, Copy)]
enum RepeatFullArg {
    AlwaysTrue,
    Unified,
}

struct PatchBuf<'a> {
    pre: &'a mut String,
    body: &'a mut String,
}

type MountSlotGroup = Vec<(usize, SlotKind)>;

struct SimpleBinding<'a> {
    slot: usize,
    op: u8,
    attr: &'a str,
    path: &'a PathSpec,
}

enum UnifiedChunk {
    PbRun(Vec<usize>),
    KeyGroup {
        keys: Vec<String>,
        members: Vec<usize>,
    },
}

fn is_order_sensitive_attr(name: &str) -> bool {
    matches!(
        name,
        "type"
            | "name"
            | "form"
            | "min"
            | "max"
            | "step"
            | "multiple"
            | "value"
            | "checked"
            | "selected"
            | "open"
            | "slot"
            | "is"
    )
}

fn is_order_sensitive_slot(block: &BlockMeta, canonical: usize) -> bool {
    let tx_len = block.texts.len();
    if canonical < tx_len {
        return false;
    }
    if let Some(attr) = block.attrs.get(canonical - tx_len) {
        return matches!(attr.kind, 1 | 4 | 5 | 6) || is_order_sensitive_attr(&attr.name);
    }
    true
}

fn can_coalesce_slot(
    block: &BlockMeta,
    chunks: &[UnifiedChunk],
    target_group_idx: usize,
    canonical: usize,
) -> bool {
    let tx_len = block.texts.len();
    let attr_end = tx_len + block.attrs.len();
    let is_structural = canonical >= attr_end;
    let sensitive = is_order_sensitive_slot(block, canonical);

    for chunk in &chunks[target_group_idx + 1..] {
        let intervening: &[usize] = match chunk {
            UnifiedChunk::PbRun(slots) => slots,
            UnifiedChunk::KeyGroup { members, .. } => members,
        };
        for &other in intervening {
            if is_structural && other >= attr_end {
                return false;
            }
            if !is_structural
                && other >= tx_len
                && (sensitive || is_order_sensitive_slot(block, other))
            {
                return false;
            }
        }
    }
    true
}

fn encode_mount_slots_literal(all_slots: Vec<(TemplateSlot, SlotKind)>) -> String {
    let mut grouped: BTreeMap<(usize, std::cmp::Reverse<usize>), MountSlotGroup> = BTreeMap::new();
    for (slot, kind) in all_slots {
        grouped
            .entry((slot.parent, std::cmp::Reverse(slot.before)))
            .or_default()
            .push((slot.order, kind));
    }
    let mut buf = String::from("[");
    let mut first = true;
    for ((parent, std::cmp::Reverse(before)), mut items) in grouped {
        items.sort_by_key(|&(order, _)| order);
        if !first {
            buf.push(',');
        }
        first = false;
        let _ = write!(buf, "{parent},{before},{}", items.len());
        for (_, kind) in items {
            match kind {
                SlotKind::Text(i) => {
                    let _ = write!(buf, ",0,{i}");
                }
                SlotKind::Cond(i) => {
                    let _ = write!(buf, ",1,{i}");
                }
                SlotKind::Repeat(i) => {
                    let _ = write!(buf, ",2,{i}");
                }
                SlotKind::Raw(..) => unreachable!(),
            }
        }
    }
    buf.push(']');
    buf
}

impl<'a, 'b> SectionEmit<'a, 'b> {
    fn emit_data_block(
        &mut self,
        out: &mut String,
        ssr_only_html: bool,
    ) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let block = self.block;
        self.ctx.imports.need("_db");

        let tx_len = block.texts.len();
        let tc = tx_len + self.unique_attr_targets.len();
        let has_ce = html_may_have_custom_elements(&block.html);
        let flags: usize = usize::from(has_ce)
            | (usize::from(self.is_root) << 1)
            | (usize::from(!ssr_only_html && self.wire_needs_elements) << 2);

        let mut layout_js = String::from("0");
        if block.has_inner_bindings() {
            layout_js.clear();
            layout_js.push('[');
            for (i, &shape) in block.layout.iter().enumerate() {
                if i > 0 {
                    layout_js.push(',');
                }
                let _ = write!(layout_js, "{shape}");
            }
            layout_js.push(']');
        }

        let mut mount_slots_js = String::from("0");
        if !ssr_only_html && (tx_len > 0 || !block.conds.is_empty() || !block.repeats.is_empty()) {
            let mut all_slots: Vec<(TemplateSlot, SlotKind)> =
                Vec::with_capacity(tx_len + block.conds.len() + block.repeats.len());
            for (i, t) in block.texts.iter().enumerate() {
                all_slots.push((t.slot, SlotKind::Text(i)));
            }
            for (i, c) in block.conds.iter().enumerate() {
                if let Some(fk) = self.fusion.cond_to_fused[i] {
                    let ri = self.fusion.fused[fk].fused_rep_idx;
                    if !self.fusion.anchorless[ri] {
                        all_slots.push((c.slot, SlotKind::Repeat(ri)));
                    }
                } else if let Some(rt_ci) = self.fusion.cond_to_runtime[i] {
                    all_slots.push((c.slot, SlotKind::Cond(rt_ci)));
                }
            }
            for (i, r) in block.repeats.iter().enumerate() {
                if !self.fusion.anchorless[i] {
                    all_slots.push((r.slot, SlotKind::Repeat(i)));
                }
            }
            if !all_slots.is_empty() {
                mount_slots_js = encode_mount_slots_literal(all_slots);
            }
        }

        let mut attr_els_js = String::from("0");
        if !self.unique_attr_targets.is_empty() {
            attr_els_js.clear();
            attr_els_js.push('[');
            for (i, &t) in self.unique_attr_targets.iter().enumerate() {
                if i > 0 {
                    attr_els_js.push(',');
                }
                let _ = write!(attr_els_js, "{t}");
            }
            attr_els_js.push(']');
        }

        let mut tx_hydrate_js = String::from("0");
        if tx_len > 0 {
            let marker_bounds = compute_text_marker_boundaries(block);
            tx_hydrate_js.clear();
            tx_hydrate_js.push('[');
            for (i, t) in block.texts.iter().enumerate() {
                if i > 0 {
                    tx_hydrate_js.push(',');
                }
                let mb = marker_bounds[i];
                let _ = write!(
                    tx_hydrate_js,
                    "{},{},{mb}",
                    t.slot.parent, t.static_successor
                );
            }
            tx_hydrate_js.push(']');
        }

        let mut conds_js = String::from("0");
        if !self.fusion.active_conds.is_empty() {
            let needs_lazy = self.fusion.active_conds.iter().any(|&orig_ci| {
                matches!(block.conds[orig_ci].target, BlockRef::Local(bi) if !self.ctx.emitted_blocks.get(bi).copied().unwrap_or(false))
            });
            conds_js.clear();
            if needs_lazy {
                conds_js.push_str("()=>");
            }
            conds_js.push('[');
            for (i, &orig_ci) in self.fusion.active_conds.iter().enumerate() {
                if i > 0 {
                    conds_js.push(',');
                }
                let c = &block.conds[orig_ci];
                emit_block_target_expr(&mut conds_js, ci, &c.target, self.ctx.external_blocks);
                let _ = write!(conds_js, ",{},{}", c.slot.parent, c.slot.before);
            }
            conds_js.push(']');
        }

        let total_listeners: usize = block
            .events
            .iter()
            .map(|eg| eg.bindings.len())
            .sum::<usize>()
            + self.root_events.len();
        let mut wire_js = String::from("0");
        if !block.refs.is_empty() {
            let mut pre = String::new();
            let mut wfn = String::new();
            if self.wire_needs_elements {
                let _ = writeln!(wfn, "function _w{ci}_{suffix}(h,v,s,rt,_e){{");
            } else {
                let _ = writeln!(wfn, "function _w{ci}_{suffix}(h,v,s,rt){{");
            }
            self.emit_wire_events_and_refs_inline(&mut pre, &mut wfn, false, "rt");
            wfn.push_str("}\n");
            out.push_str(&pre);
            out.push_str(&wfn);
            wire_js = format!("_w{ci}_{suffix}");
        } else if total_listeners > 0 {
            wire_js = self.encode_events_literal();
        }

        let reps_js = self.encode_repeats_literal()?;

        let mut parts = [
            layout_js,
            mount_slots_js,
            attr_els_js,
            tx_hydrate_js,
            conds_js,
            wire_js,
            reps_js,
        ];
        let mut end = parts.len();
        while end > 0 && parts[end - 1] == "0" {
            end -= 1;
        }

        let _ = write!(
            out,
            "const _b{ci}_{suffix}=_db(_h{ci}_{suffix},_p{ci}_{suffix},[{flags},{tc}"
        );
        for item in &mut parts[..end] {
            out.push(',');
            out.push_str(item);
        }
        out.push(']');

        let extra: usize = usize::from(block.html.is_empty())
            | (usize::from(block.skip_mode == 3) << 1)
            | (usize::from(ssr_only_html) << 2);
        let mut lazy_ids: Vec<&str> = Vec::new();
        for c in &block.conds {
            if let BlockRef::External(id) = &c.target {
                if !self.ctx.external_blocks.contains_key(id) && !lazy_ids.contains(&id.as_str()) {
                    lazy_ids.push(id.as_str());
                }
            }
        }
        if extra != 0 || !lazy_ids.is_empty() {
            let _ = write!(out, ",{extra}");
        }
        if !lazy_ids.is_empty() {
            out.push_str(",[");
            for (i, id) in lazy_ids.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(out, id);
            }
            out.push(']');
        }
        out.push_str(");\n");
        Ok(())
    }

    fn emit_fused_cond_spec_js(
        &mut self,
        out: &mut String,
        cond: &PlannedCond,
    ) -> Result<(), CodegenError> {
        if cond.plan.len() == 1
            && matches!(cond.plan[0], PlanAtom::Int(0))
            && cond.paths.len() == 1
            && matches!(self.scope, ScopeCtx::Root)
        {
            if let Some(PathSpec::Single(root)) = self.ctx.meta.paths.get(cond.paths[0]) {
                if self.scope.has_scope_var(root) == ScopeLookup::Host {
                    push_js_string(out, root);
                    return Ok(());
                }
            }
        }
        let mut flags = ExprFlags::default();
        let mut expr = String::new();
        {
            let mut ec = self.expr_ctx(&mut flags);
            emit_condition_expr(&mut expr, cond, &mut ec)?;
        }
        let mut known = String::new();
        for (i, &pr) in cond.paths.iter().enumerate() {
            let p = self.ctx.meta.paths.get(pr).ok_or_else(|| {
                CodegenError::InvalidProtocol("fused cond path ref out of bounds".to_owned())
            })?;
            self.ctx.imports.need("_hs");
            if i > 0 {
                known.push_str("&&");
            }
            known.push_str("_hs(h,s,");
            emit_path_spec_literal(&mut known, p);
            known.push(')');
        }
        let ret = if known.is_empty() {
            format!("({expr})?1:0")
        } else {
            format!("({known})?(({expr})?1:0):-1")
        };
        if flags.uses_tmp {
            let _ = write!(out, "(h,s)=>{{let _a;return {ret};}}");
        } else {
            let _ = write!(out, "(h,s)=>{ret}");
        }
        Ok(())
    }

    fn emit_col_reader_js(&mut self, out: &mut String, coll_path: &PathSpec) {
        let is_direct_host_root = matches!(
            (coll_path, self.scope),
            (PathSpec::Single(root), ScopeCtx::Root) if self.scope.has_scope_var(root) == ScopeLookup::Host
        );
        if is_direct_host_root {
            out.push('0');
            return;
        }
        let mut expr = String::new();
        let mut flags = ExprFlags::default();
        emit_path_expr(
            &mut expr,
            coll_path,
            self.scope,
            self.ctx.imports,
            &mut flags,
        );
        if flags.uses_tmp {
            let _ = write!(out, "(h,s)=>{{let _a;return {expr};}}");
        } else {
            let _ = write!(out, "(h,s)=>{expr}");
        }
    }

    fn encode_repeats_literal(&mut self) -> Result<String, CodegenError> {
        let total = self.block.repeats.len() + self.fusion.fused.len();
        if total == 0 {
            return Ok("0".to_owned());
        }
        let ci = self.ctx.ci;
        let needs_lazy = self.block.repeats.iter().any(|r| {
            matches!(r.target, BlockRef::Local(bi) if !self.ctx.emitted_blocks.get(bi).copied().unwrap_or(false))
        }) || self.fusion.fused.iter().any(|f| {
            !self
                .ctx
                .emitted_blocks
                .get(f.leaf_bi)
                .copied()
                .unwrap_or(false)
        });
        let mut buf = String::with_capacity(64 * total);
        if needs_lazy {
            buf.push_str("()=>");
        }
        buf.push('[');
        let mut first = true;
        for (ri, rep) in self.block.repeats.iter().enumerate() {
            if !first {
                buf.push(',');
            }
            first = false;
            let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
                CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
            })?;
            let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
            let leaf_bi = match rep.target {
                BlockRef::Local(bi) if self.ctx.analysis[bi].is_leaf_row => Some(bi),
                _ => None,
            };
            if let Some(bi) = leaf_bi {
                let _ = write!(buf, "0,_lf{ci}_{bi},\"\",{key_fn}");
            } else {
                buf.push_str("1,");
                emit_block_target_expr(&mut buf, ci, &rep.target, self.ctx.external_blocks);
                buf.push(',');
                push_js_string(&mut buf, &rep.item_var);
                let _ = write!(buf, ",{key_fn}");
            }
            if self.fusion.anchorless[ri] {
                let _ = write!(buf, ",{},-1,", rep.slot.parent);
            } else {
                let _ = write!(buf, ",{},{},", rep.slot.parent, rep.slot.before);
            }
            emit_path_spec_literal(&mut buf, coll_path);
            buf.push(',');
            self.emit_col_reader_js(&mut buf, coll_path);
        }
        for fk in 0..self.fusion.fused.len() {
            if !first {
                buf.push(',');
            }
            first = false;
            let f = &self.fusion.fused[fk];
            let orig_ci = f.orig_cond_idx;
            let ri = f.fused_rep_idx;
            let leaf_bi = f.leaf_bi;
            let slot = f.cond.slot;
            let cond = &f.cond.cond;
            let rep = f.repeat;
            let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
                CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
            })?;
            let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
            let _ = write!(buf, "{},_lf{ci}_{leaf_bi},", 2 + orig_ci);
            self.emit_fused_cond_spec_js(&mut buf, cond)?;
            if self.fusion.anchorless[ri] {
                let _ = write!(buf, ",{key_fn},{},-1,", slot.parent);
            } else {
                let _ = write!(buf, ",{key_fn},{},{},", slot.parent, slot.before);
            }
            emit_path_spec_literal(&mut buf, coll_path);
            buf.push(',');
            self.emit_col_reader_js(&mut buf, coll_path);
        }
        buf.push(']');
        Ok(buf)
    }

    fn encode_events_literal(&mut self) -> String {
        let mut buf = String::from("[");
        let mut first = true;
        for eg in &self.block.events {
            for EventBindingMeta {
                handler,
                args,
                target,
            } in &eg.bindings
            {
                if !first {
                    buf.push(',');
                }
                first = false;
                let disp = self.ctx.intern_event_dispatcher(args, self.scope);
                let _ = write!(buf, "{target},");
                push_js_string(&mut buf, &eg.name);
                buf.push(',');
                push_js_string(&mut buf, handler);
                let _ = write!(buf, ",{disp},{}", eg.flags);
            }
        }
        for re in self.root_events {
            if !first {
                buf.push(',');
            }
            first = false;
            let disp = self.ctx.intern_event_dispatcher(&re.args, self.scope);
            buf.push_str("-1,");
            push_js_string(&mut buf, &re.name);
            buf.push(',');
            push_js_string(&mut buf, &re.handler);
            let _ = write!(buf, ",{disp},{}", re.flags);
        }
        buf.push(']');
        buf
    }

    fn emit_mount(&mut self, out: &mut String) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let block = self.block;
        self.ctx.imports.need("_vw");
        self.ctx.imports.need("_clf");

        let has_ce = html_may_have_custom_elements(&block.html);
        let tree = LayoutTree::from_ssr_layout(&block.layout);
        let needed = collect_needed_elements(block);
        let closure = if !self.share_wire && can_unroll_mount_html(&block.html, &block.layout) {
            tree.as_ref()
                .map(|lt| unroll_closure(lt, &needed))
                .filter(|c| c.len() <= UNROLL_WALK_LIMIT)
        } else {
            None
        };
        let can_unroll = closure.is_some();

        let tx_len = block.texts.len();
        let tc = tx_len + self.unique_attr_targets.len();
        let c_len = self.fusion.active_conds.len();
        let r_len = block.repeats.len() + self.fusion.fused.len();

        let mut pre_mount = String::new();
        let mut mount_body = String::new();
        let _ = writeln!(mount_body, "function _m{ci}_{suffix}(h,s,pr,ct){{");
        mount_body.push_str("  const _d=h.ownerDocument;\n");
        let _ = writeln!(
            mount_body,
            "  const _r=_clf(_h{ci}_{suffix},_d,ct,{});",
            usize::from(has_ce)
        );
        let _ = writeln!(
            mount_body,
            "  const v=_vw(_r,s,pr,{tc},{c_len},{r_len},_p{ci}_{suffix});"
        );

        if block.has_inner_bindings() {
            if let (Some(ref lt), Some(ref cl)) = (&tree, &closure) {
                self.emit_unrolled_walk(&mut mount_body, lt, cl, false);
            } else if !needed.is_empty() {
                self.ctx.imports.need("_els");
                mount_body.push_str("  const _e=_els(_r);\n");
            }
        }

        let mut all_slots: Vec<(TemplateSlot, SlotKind)> =
            Vec::with_capacity(tx_len + c_len + r_len);
        let mut raw_counter = 0usize;
        for (i, t) in block.texts.iter().enumerate() {
            if t.raw {
                all_slots.push((t.slot, SlotKind::Raw(i, raw_counter)));
                raw_counter += 1;
            } else {
                all_slots.push((t.slot, SlotKind::Text(i)));
            }
        }
        for (i, c) in block.conds.iter().enumerate() {
            if let Some(fk) = self.fusion.cond_to_fused[i] {
                let ri = self.fusion.fused[fk].fused_rep_idx;
                if !self.fusion.anchorless[ri] {
                    all_slots.push((c.slot, SlotKind::Repeat(ri)));
                }
            } else if let Some(rt_ci) = self.fusion.cond_to_runtime[i] {
                all_slots.push((c.slot, SlotKind::Cond(rt_ci)));
            }
        }
        for (i, r) in block.repeats.iter().enumerate() {
            if !self.fusion.anchorless[i] {
                all_slots.push((r.slot, SlotKind::Repeat(i)));
            }
        }

        if !all_slots.is_empty() {
            if raw_counter == 0 && !can_unroll && all_slots.len() >= MIN_MOUNT_SLOT_TABLE_LEN {
                self.emit_mount_slots_table(
                    &mut pre_mount,
                    &mut mount_body,
                    all_slots,
                    !needed.is_empty(),
                )?;
            } else {
                self.emit_mount_slots_inline(
                    &mut mount_body,
                    all_slots,
                    (raw_counter, tx_len, can_unroll),
                )?;
            }
        }
        let plain_r_len = block.repeats.len();
        for ri in 0..r_len {
            if self.fusion.anchorless[ri] {
                let parent = if ri < plain_r_len {
                    block.repeats[ri].slot.parent
                } else {
                    self.fusion.fused[ri - plain_r_len].cond.slot.parent
                };
                let p_expr = el_ref(parent, can_unroll, "_r", "_e");
                let _ = writeln!(mount_body, "  if({p_expr}){{");
                self.emit_repeat_init(&mut mount_body, (ri, can_unroll), &p_expr, "null")?;
                mount_body.push_str("  }\n");
            }
        }

        if !self.share_wire {
            self.emit_assign_attr_targets(&mut mount_body, can_unroll, "_r");
        }
        self.emit_wire_events_and_refs(&mut pre_mount, &mut mount_body, can_unroll, "_r");

        if !self.is_root {
            self.ctx.imports.need("_cn");
            mount_body.push_str("  v.n=_cn(_r);\n");
            let _ = writeln!(mount_body, "  _p{ci}_{suffix}(h,v,s,void 0,false);");
            if c_len > 0 || r_len > 0 {
                self.ctx.imports.need("_rc");
                mount_body.push_str("  if(ct&&ct!==_r)_rc(v,_r,ct);\n");
            } else {
                mount_body.push_str("  if(ct)v.c=ct;\n");
            }
        }
        mount_body.push_str("  return v;\n}\n");
        out.push_str(&pre_mount);
        out.push_str(&mount_body);
        Ok(())
    }

    fn emit_mount_slots_table(
        &mut self,
        pre: &mut String,
        body: &mut String,
        all_slots: Vec<(TemplateSlot, SlotKind)>,
        has_els: bool,
    ) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let plain_r_len = self.block.repeats.len();
        let r_len = plain_r_len + self.fusion.fused.len();
        self.ctx.imports.need("_ms");
        let literal = encode_mount_slots_literal(all_slots);
        let _ = writeln!(pre, "const _ms{ci}_{suffix}={literal};");
        let els_arg = if has_els { "_e" } else { "null" };
        if r_len > 0 {
            let has_anchored = self.fusion.anchorless.iter().any(|&a| !a);
            if has_anchored {
                let _ = writeln!(body, "  const _ra=new Array({r_len});");
                let _ = writeln!(body, "  _ms(v,_d,{els_arg},_r,_ms{ci}_{suffix},_ra);");
                for ri in 0..r_len {
                    if self.fusion.anchorless[ri] {
                        continue;
                    }
                    let parent = if ri < plain_r_len {
                        self.block.repeats[ri].slot.parent
                    } else {
                        self.fusion.fused[ri - plain_r_len].cond.slot.parent
                    };
                    let p_expr = el_ref(parent, false, "_r", "_e");
                    let _ = writeln!(body, "  if(_ra[{ri}]){{");
                    self.emit_repeat_init(body, (ri, false), &p_expr, &format!("_ra[{ri}]"))?;
                    body.push_str("  }\n");
                }
            } else {
                let _ = writeln!(body, "  _ms(v,_d,{els_arg},_r,_ms{ci}_{suffix});");
            }
        } else {
            let _ = writeln!(body, "  _ms(v,_d,{els_arg},_r,_ms{ci}_{suffix});");
        }
        Ok(())
    }

    fn emit_mount_slots_inline(
        &mut self,
        out: &mut String,
        all_slots: Vec<(TemplateSlot, SlotKind)>,
        cfg: (usize, usize, bool),
    ) -> Result<(), CodegenError> {
        let (raw_counter, tx_len, can_unroll) = cfg;
        if raw_counter > 0 {
            let _ = writeln!(out, "  v.rw=new Array({tx_len});");
        }
        let mut ref_vars: BTreeMap<(usize, usize), String> = BTreeMap::new();
        for &(slot, _) in &all_slots {
            if slot.before > 0 && !ref_vars.contains_key(&(slot.parent, slot.before)) {
                let var = format!("_sb{}", ref_vars.len());
                let p_expr = el_ref(slot.parent, can_unroll, "_r", "_e");
                let _ = writeln!(
                    out,
                    "  const {var}={p_expr}?{p_expr}.childNodes[{}]||null:null;",
                    slot.before
                );
                ref_vars.insert((slot.parent, slot.before), var);
            }
        }
        let mut grouped: BTreeMap<(usize, usize), Vec<(usize, SlotKind)>> = BTreeMap::new();
        for (slot, kind) in all_slots {
            grouped
                .entry((slot.parent, slot.before))
                .or_default()
                .push((slot.order, kind));
        }
        for ((parent, before), mut items) in grouped {
            items.sort_by_key(|&(order, _)| order);
            let p_expr = el_ref(parent, can_unroll, "_r", "_e");
            let has_raw = items.iter().any(|&(_, k)| matches!(k, SlotKind::Raw(..)));
            let before_expr = if before == 0 {
                if items.len() > 1 || has_raw {
                    let var = format!("_fb{parent}");
                    let _ = writeln!(out, "  const {var}={p_expr}?{p_expr}.firstChild:null;");
                    var
                } else {
                    format!("{p_expr}.firstChild")
                }
            } else {
                ref_vars[&(parent, before)].clone()
            };
            let _ = writeln!(out, "  if({p_expr}){{");
            for (_, kind) in items {
                match kind {
                    SlotKind::Text(i) => {
                        let _ = writeln!(
                            out,
                            "    {p_expr}.insertBefore(v.t[{i}]=_d.createTextNode(\"\"),{before_expr});"
                        );
                    }
                    SlotKind::Raw(i, raw_idx) => {
                        let _ = writeln!(
                            out,
                            "    const _rs{i}=_d.createComment(\"w{raw_idx}\"),_re{i}=_d.createComment(\"/w{raw_idx}\");"
                        );
                        let _ = writeln!(
                            out,
                            "    v.t[{i}]=_rs{i};v.rw[{i}]={{e:_re{i}}};{p_expr}.insertBefore(_rs{i},{before_expr});{p_expr}.insertBefore(_re{i},{before_expr});"
                        );
                    }
                    SlotKind::Cond(i) => {
                        let _ = writeln!(
                            out,
                            "    {p_expr}.insertBefore(v.cd[{i}]=_d.createComment(\"\"),{before_expr});"
                        );
                    }
                    SlotKind::Repeat(i) => {
                        let _ = writeln!(
                            out,
                            "    const _ra{i}=_d.createComment(\"\");{p_expr}.insertBefore(_ra{i},{before_expr});"
                        );
                        self.emit_repeat_init(out, (i, can_unroll), &p_expr, &format!("_ra{i}"))?;
                    }
                }
            }
            out.push_str("  }\n");
        }
        Ok(())
    }

    fn emit_assign_attr_targets(&self, out: &mut String, unrolled: bool, root_var: &str) {
        let tx_len = self.block.texts.len();
        for (slot, &target) in self.unique_attr_targets.iter().enumerate() {
            let el = el_ref(target, unrolled, root_var, "_e");
            if target == 0 {
                let _ = writeln!(out, "  if({el}?.nodeType===1)v.t[{}]={el};", tx_len + slot);
            } else {
                let _ = writeln!(out, "  v.t[{}]={el};", tx_len + slot);
            }
        }
    }

    fn emit_hydrate(&mut self, out: &mut String, use_simple_ssr: bool) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let block = self.block;
        self.ctx.imports.need("_vw");
        if !self.is_root {
            self.ctx.imports.need("_rn");
        }

        let tx_len = block.texts.len();
        let tc = tx_len + self.unique_attr_targets.len();
        let total_conds = block.conds.len();
        let c_len = self.fusion.active_conds.len();
        let plain_r_len = block.repeats.len();
        let r_len = plain_r_len + self.fusion.fused.len();

        let mut pre_hydrate = String::new();
        let mut head = String::new();
        let _ = writeln!(head, "function _y{ci}_{suffix}(h,rt,s,rs,re){{");
        let _ = writeln!(
            head,
            "  const v=_vw(rt,s,void 0,{tc},{c_len},{r_len},_p{ci}_{suffix});"
        );

        if !block.has_inner_bindings() {
            self.emit_wire_events_and_refs(&mut pre_hydrate, &mut head, true, "rt");
            if !self.is_root {
                head.push_str("  if(rs)v.n=_rn(rs,re,v);\n");
            }
            head.push_str("  return v;\n}\n");
            out.push_str(&pre_hydrate);
            out.push_str(&head);
            return Ok(());
        }

        let mut flags = ExprFlags::default();
        let mut body = String::new();

        if use_simple_ssr {
            let tree = LayoutTree::from_ssr_layout(&block.layout).unwrap_or(LayoutTree {
                parent_of: Vec::new(),
                prev_sib_of: Vec::new(),
            });
            let needed = collect_needed_elements(block);
            let closure = unroll_closure(&tree, &needed);
            self.emit_unrolled_walk(&mut body, &tree, &closure, true);

            for (i, t) in block.texts.iter().enumerate() {
                self.ctx.imports.need("_ft");
                let p_expr = el_ref(t.slot.parent, true, "rt", "_e");
                if t.slot.parent == 0 {
                    let _ = writeln!(
                        &mut body,
                        "  if({p_expr})v.t[{i}]=_ft({p_expr},{},rs,re);",
                        t.static_successor
                    );
                } else if t.static_successor != 0 {
                    let _ = writeln!(
                        &mut body,
                        "  if({p_expr})v.t[{i}]=_ft({p_expr},{});",
                        t.static_successor
                    );
                } else {
                    let _ = writeln!(&mut body, "  if({p_expr})v.t[{i}]=_ft({p_expr});");
                }
            }

            self.emit_hydrate_attrs(&mut body, true, &mut flags)?;
            self.emit_wire_events_and_refs(&mut pre_hydrate, &mut body, true, "rt");
        } else {
            self.ctx.imports.need("_ssi");
            let need_flags: u8 = u8::from(total_conds > 0)
                | (u8::from(plain_r_len > 0) << 1)
                | (u8::from(block.has_raw_text()) << 2);
            let _ = writeln!(
                &mut body,
                "  const _si=_ssi(_l{ci}_{suffix},rt,{need_flags},rs?rs.nextSibling:rt.firstChild,re);"
            );
            body.push_str("  const _e=_si.e;\n");

            if tx_len > 0 {
                let marker_bounds = compute_text_marker_boundaries(block);
                if block.has_raw_text() {
                    let _ = writeln!(&mut body, "  v.rw=new Array({tx_len});\n  let _rwc=0;");
                }
                for (i, t) in block.texts.iter().enumerate() {
                    let p_expr = el_ref(t.slot.parent, false, "rt", "_e");
                    if t.raw {
                        self.ctx.imports.need("_ft");
                        let _ = writeln!(
                            &mut body,
                            "  const _rr{i}=_si.w[_rwc];\n  if(_rr{i}&&_rr{i}[0]?.parentNode==={p_expr}){{_rwc++;v.t[{i}]=_rr{i}[0];v.rw[{i}]={{e:_rr{i}[1],v:"
                        );
                        self.emit_parts_known_or_undef(&mut body, &t.parts, &mut flags)?;
                        let _ =
                            writeln!(&mut body, "}};}}else if({p_expr})v.t[{i}]=_ft({p_expr});");
                    } else {
                        self.ctx.imports.need("_ft");
                        let mb = marker_bounds[i];
                        let marker_expr = if mb >= RAW_MARKER_BOUNDARY_BASE {
                            Some(format!("_si.w[{}]?.[0]", mb - RAW_MARKER_BOUNDARY_BASE - 1))
                        } else if mb > 0 {
                            Some(format!(
                                "_si.c.length==={}?_si.c[{}]:null",
                                total_conds * 2,
                                (mb - 1) * 2
                            ))
                        } else if mb < 0 {
                            Some(format!(
                                "_si.r.length==={}?_si.r[{}].start:null",
                                plain_r_len,
                                -mb - 1
                            ))
                        } else {
                            None
                        };
                        if let Some(mk) = marker_expr {
                            let _ = writeln!(
                                &mut body,
                                "  if({p_expr})v.t[{i}]=_ft({p_expr},{},{},{mk});",
                                t.static_successor,
                                if t.slot.parent == 0 {
                                    "rs,re"
                                } else {
                                    "void 0,null"
                                }
                            );
                        } else if t.slot.parent == 0 {
                            let _ = writeln!(
                                &mut body,
                                "  if({p_expr})v.t[{i}]=_ft({p_expr},{},rs,re);",
                                t.static_successor
                            );
                        } else if t.static_successor != 0 {
                            let _ = writeln!(
                                &mut body,
                                "  if({p_expr})v.t[{i}]=_ft({p_expr},{});",
                                t.static_successor
                            );
                        } else {
                            let _ = writeln!(&mut body, "  if({p_expr})v.t[{i}]=_ft({p_expr});");
                        }
                    }
                }
            }

            if self.share_wire {
                self.emit_wire_events_and_refs(&mut pre_hydrate, &mut body, false, "rt");
            }
            self.emit_hydrate_attrs(&mut body, false, &mut flags)?;

            if total_conds > 0 || plain_r_len > 0 {
                self.ctx.imports.need("_rm");
                body.push_str("  const _st=[];\n");
                if total_conds > 0 {
                    let _ = writeln!(
                        &mut body,
                        "    const _cm=_si.c.length==={}?_si.c:null;",
                        total_conds * 2
                    );
                }
                if c_len > 0 {
                    let cm_var = if self.fusion.fused.is_empty() {
                        "_cm"
                    } else {
                        body.push_str("    const _fcm=_cm?[");
                        for (i, &orig_ci) in self.fusion.active_conds.iter().enumerate() {
                            if i > 0 {
                                body.push(',');
                            }
                            let _ =
                                write!(&mut body, "_cm[{}],_cm[{}]", orig_ci * 2, orig_ci * 2 + 1);
                        }
                        body.push_str("]:null;\n");
                        "_fcm"
                    };
                    if c_len >= 3 {
                        self.ctx.imports.need("_hcs");
                        let _ = write!(&mut body, "    _hcs(h,v,{cm_var},_e,rt,s,rs,re,_st,[");
                        for (i, &orig_ci) in self.fusion.active_conds.iter().enumerate() {
                            if i > 0 {
                                body.push(',');
                            }
                            let c = &block.conds[orig_ci];
                            emit_block_target_expr(
                                &mut body,
                                ci,
                                &c.target,
                                self.ctx.external_blocks,
                            );
                            let _ = write!(&mut body, ",{},{}", c.slot.parent, c.slot.before);
                        }
                        body.push_str("]);\n");
                    } else {
                        self.ctx.imports.need("_hc");
                        for (rt_idx, &orig_ci) in self.fusion.active_conds.iter().enumerate() {
                            let c = &block.conds[orig_ci];
                            let _ = write!(&mut body, "    _hc(h,v,{rt_idx},");
                            emit_block_target_expr(
                                &mut body,
                                ci,
                                &c.target,
                                self.ctx.external_blocks,
                            );
                            let _ = writeln!(
                                &mut body,
                                ",{cm_var},_e,rt,s,rs,re,{},{},_st);",
                                c.slot.parent, c.slot.before
                            );
                        }
                    }
                }
                if plain_r_len > 0 {
                    let _ = writeln!(
                        &mut body,
                        "    const _rmk=_si.r.length==={plain_r_len}?_si.r:null;"
                    );
                    for (i, rep) in block.repeats.iter().enumerate() {
                        let coll_path =
                            self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
                                CodegenError::InvalidProtocol(
                                    "repeat collection path out of bounds".to_owned(),
                                )
                            })?;
                        let leaf_bi = match rep.target {
                            BlockRef::Local(bi) if self.ctx.analysis[bi].is_leaf_row => Some(bi),
                            _ => None,
                        };
                        let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
                        let vp = block.virtual_plans.iter().find(|p| p.repeat_index == i);
                        let before_arg = if self.fusion.anchorless[i] {
                            -1isize
                        } else {
                            isize::try_from(rep.slot.before).unwrap_or(0)
                        };
                        if let Some(bi) = leaf_bi {
                            self.ctx.imports.need("_hrf");
                            let _ = write!(
                                &mut body,
                                "    _hrf(h,v,{i},_lf{ci}_{bi},{key_fn},_rmk?.[{i}],_e,rt,s,rs,re,{},{before_arg},",
                                rep.slot.parent
                            );
                        } else {
                            self.ctx.imports.need("_hrg");
                            let _ = write!(&mut body, "    _hrg(h,v,{i},");
                            emit_block_target_expr(
                                &mut body,
                                ci,
                                &rep.target,
                                self.ctx.external_blocks,
                            );
                            body.push(',');
                            push_js_string(&mut body, &rep.item_var);
                            let _ = write!(
                                &mut body,
                                ",{key_fn},_rmk?.[{i}],_e,rt,s,rs,re,{},{before_arg},",
                                rep.slot.parent
                            );
                        }
                        emit_path_spec_literal(&mut body, coll_path);
                        body.push(',');
                        emit_path_expr(
                            &mut body,
                            coll_path,
                            self.scope,
                            self.ctx.imports,
                            &mut flags,
                        );
                        if let Some(plan) = vp {
                            self.ctx.imports.need("_vp");
                            let _ = write!(&mut body, ",_st,_vp({})", plan.raw_json);
                            let has_sk = plan.sticky.is_some();
                            if let Some(sr) = plan.scroll_root_elem {
                                let _ = write!(&mut body, ",_e[{sr}]");
                            } else if has_sk {
                                body.push_str(",void 0");
                            }
                            if let Some(sk) = &plan.sticky {
                                let sk_fn = self.emit_sticky_fn(rep, sk)?;
                                let _ = write!(&mut body, ",{sk_fn}");
                            }
                            body.push_str(");\n");
                        } else {
                            body.push_str(",_st);\n");
                        }
                    }
                }
                for fk in 0..self.fusion.fused.len() {
                    let f = &self.fusion.fused[fk];
                    let orig_ci = f.orig_cond_idx;
                    let ri = f.fused_rep_idx;
                    let leaf_bi = f.leaf_bi;
                    let slot = f.cond.slot;
                    let cond = &f.cond.cond;
                    let rep = f.repeat;
                    let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
                        CodegenError::InvalidProtocol(
                            "repeat collection path out of bounds".to_owned(),
                        )
                    })?;
                    let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
                    self.ctx.imports.need("_hrf");
                    self.ctx.imports.need("_ufc");
                    let _ = write!(&mut body, "    const _cs{fk}=");
                    let mut cond_expr = String::new();
                    {
                        let mut ec = self.expr_ctx(&mut flags);
                        emit_condition_expr(&mut cond_expr, cond, &mut ec)?;
                    }
                    if cond.paths.is_empty() {
                        let _ = writeln!(&mut body, "({cond_expr})?1:0;");
                    } else {
                        self.ctx.imports.need("_hs");
                        body.push('(');
                        for (pi, &pr) in cond.paths.iter().enumerate() {
                            let p = self.ctx.meta.paths.get(pr).ok_or_else(|| {
                                CodegenError::InvalidProtocol(
                                    "fused cond path ref out of bounds".to_owned(),
                                )
                            })?;
                            if pi > 0 {
                                body.push_str("&&");
                            }
                            body.push_str("_hs(h,s,");
                            emit_path_spec_literal(&mut body, p);
                            body.push(')');
                        }
                        let _ = writeln!(&mut body, ")?(({cond_expr})?1:0):-1;");
                    }
                    let before_arg = if self.fusion.anchorless[ri] {
                        -1isize
                    } else {
                        isize::try_from(slot.before).unwrap_or(0)
                    };
                    let _ = write!(
                        &mut body,
                        "    _hrf(h,v,{ri},_lf{ci}_{leaf_bi},{key_fn},_ufc(_cm?.[{}],_cm?.[{}],_st),_e,rt,s,rs,re,{},{before_arg},",
                        orig_ci * 2,
                        orig_ci * 2 + 1,
                        slot.parent
                    );
                    emit_path_spec_literal(&mut body, coll_path);
                    let _ = write!(&mut body, ",_cs{fk}===1?");
                    emit_path_expr(
                        &mut body,
                        coll_path,
                        self.scope,
                        self.ctx.imports,
                        &mut flags,
                    );
                    let _ = write!(
                        &mut body,
                        ":void 0,_st,void 0,void 0,void 0,_cs{fk}===0||(_cs{fk}===1&&_hs(h,s,"
                    );
                    self.ctx.imports.need("_hs");
                    emit_path_spec_literal(&mut body, coll_path);
                    body.push_str(")));\n");
                }
                if !self.share_wire {
                    self.emit_wire_events_and_refs(&mut pre_hydrate, &mut body, false, "rt");
                }
                body.push_str("  _rm(_st);\n");
            } else if !self.share_wire {
                self.emit_wire_events_and_refs(&mut pre_hydrate, &mut body, false, "rt");
            }
        }

        out.push_str(&pre_hydrate);
        out.push_str(&head);
        if flags.uses_tmp {
            out.push_str("  let _a;\n");
        }
        out.push_str(&body);
        if !self.is_root {
            out.push_str("  if(rs)v.n=_rn(rs,re,v);\n");
        }
        out.push_str("  return v;\n}\n");
        Ok(())
    }

    fn emit_hydrate_attrs(
        &mut self,
        out: &mut String,
        unrolled: bool,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let tx_len = self.block.texts.len();
        let mut assigned_slots = vec![self.share_wire; self.unique_attr_targets.len()];
        for g in &self.block.attr_groups {
            let el = el_ref(g.target, unrolled, "rt", "_e");
            let slot = self.attr_slots[g.start];
            let first_assign = !assigned_slots[slot];
            assigned_slots[slot] = true;
            let has_prime = (0..g.count).any(|j| {
                let k = self.block.attrs[g.start + j].kind;
                k == 1 || k == 6
            });
            if !has_prime {
                if first_assign {
                    if g.target == 0 {
                        let _ =
                            writeln!(out, "  if({el}?.nodeType===1)v.t[{}]={el};", tx_len + slot);
                    } else {
                        let _ = writeln!(out, "  v.t[{}]={el};", tx_len + slot);
                    }
                }
                continue;
            }
            if self.share_wire {
                let _ = writeln!(out, "  if(v.t[{}]){{", tx_len + slot);
            } else if g.target == 0 {
                let _ = writeln!(out, "  if({el}?.nodeType===1){{");
            } else {
                let _ = writeln!(out, "  if({el}){{");
            }
            if first_assign {
                let _ = writeln!(out, "    v.t[{}]={el};", tx_len + slot);
            }
            for j in 0..g.count {
                let idx = g.start + j;
                let attr = &self.block.attrs[idx];
                if attr.kind == 1 || attr.kind == 6 {
                    if self.ctx.is_lazy {
                        out.push_str("    ");
                        self.emit_patch_attr_stmt(out, idx, false, flags)?;
                        out.push('\n');
                    } else {
                        out.push_str("    if(!h.$mp){");
                        self.emit_patch_attr_stmt(out, idx, false, flags)?;
                        out.push_str("}\n");
                    }
                }
            }
            out.push_str("  }\n");
        }
        Ok(())
    }

    fn emit_parts_known_or_undef(
        &mut self,
        out: &mut String,
        parts: &[AttrPart],
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let path_refs: Vec<usize> = parts
            .iter()
            .filter_map(|p| match p {
                AttrPart::Path(idx) => Some(*idx),
                AttrPart::Static(_) => None,
            })
            .collect();
        if path_refs.is_empty() {
            let mut ec = self.expr_ctx(flags);
            return emit_parts_expr(out, parts, &mut ec);
        }
        self.ctx.imports.need("_sk");
        self.ctx.imports.need("_hs");
        out.push_str("((!s||_sk(s))");
        for &idx in &path_refs {
            let p = self.ctx.meta.paths.get(idx).ok_or_else(|| {
                CodegenError::InvalidProtocol("raw text path ref out of bounds".to_owned())
            })?;
            out.push_str("&&_hs(h,s,");
            emit_path_spec_literal(out, p);
            out.push(')');
        }
        out.push('?');
        let mut ec = self.expr_ctx(flags);
        emit_parts_expr(out, parts, &mut ec)?;
        out.push_str(":void 0)");
        Ok(())
    }

    fn emit_repeat_init(
        &mut self,
        out: &mut String,
        target: (usize, bool),
        container_expr: &str,
        anchor_expr: &str,
    ) -> Result<(), CodegenError> {
        let (ri, unrolled) = target;
        let ci = self.ctx.ci;
        let plain_len = self.block.repeats.len();
        if ri >= plain_len {
            let f = &self.fusion.fused[ri - plain_len];
            let rep = f.repeat;
            let leaf_bi = f.leaf_bi;
            let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
                CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
            })?;
            let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
            self.ctx.imports.need("_rf");
            let _ = write!(
                out,
                "    v.rp[{ri}]=_rf(_lf{ci}_{leaf_bi},{key_fn},{container_expr},{anchor_expr},"
            );
            emit_path_spec_literal(out, coll_path);
            out.push_str(",s);\n");
            return Ok(());
        }
        let rep = &self.block.repeats[ri];
        let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
            CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
        })?;
        let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
        let leaf_bi = match rep.target {
            BlockRef::Local(bi) if self.ctx.analysis[bi].is_leaf_row => Some(bi),
            _ => None,
        };
        if let Some(bi) = leaf_bi {
            self.ctx.imports.need("_rf");
            let _ = write!(
                out,
                "    v.rp[{ri}]=_rf(_lf{ci}_{bi},{key_fn},{container_expr},{anchor_expr},"
            );
            emit_path_spec_literal(out, coll_path);
            out.push_str(",s);\n");
        } else {
            self.ctx.imports.need("_rg");
            let _ = write!(out, "    v.rp[{ri}]=_rg(");
            emit_block_target_expr(out, ci, &rep.target, self.ctx.external_blocks);
            out.push(',');
            push_js_string(out, &rep.item_var);
            let _ = write!(out, ",{key_fn},{container_expr},{anchor_expr},s,v,");
            emit_path_spec_literal(out, coll_path);
            out.push_str(");\n");
        }
        if let Some(plan) = self
            .block
            .virtual_plans
            .iter()
            .find(|p| p.repeat_index == ri)
        {
            let _ = writeln!(out, "    v.rp[{ri}].vp={};", plan.raw_json);
            if let Some(sr) = plan.scroll_root_elem {
                let sr_expr = el_ref(sr, unrolled, "_r", "_e");
                let _ = writeln!(out, "    v.rp[{ri}].vs={sr_expr};");
            }
            if let Some(sk) = &plan.sticky {
                let sk_fn = self.emit_sticky_fn(rep, sk)?;
                let _ = writeln!(out, "    v.rp[{ri}].vsk={sk_fn};");
            }
        }
        Ok(())
    }

    fn emit_sticky_fn(
        &mut self,
        rep: &RepeatMeta,
        sk: &PlannedCond,
    ) -> Result<String, CodegenError> {
        let sticky_scope = ScopeCtx::Block {
            own_item_var: Some(rep.item_var.clone()),
            known_outer: Vec::new(),
            has_dynamic_outer: true,
        };
        let mut expr = String::with_capacity(64);
        let mut flags = ExprFlags::default();
        let mut ec = ExprCtx {
            paths: &self.ctx.meta.paths,
            scope: &sticky_scope,
            imports: self.ctx.imports,
            flags: &mut flags,
        };
        emit_condition_expr(&mut expr, sk, &mut ec)?;
        Ok(if flags.uses_tmp {
            format!("(h,s)=>{{let _a;return {expr};}}")
        } else {
            format!("(h,s)=>({expr})")
        })
    }

    fn emit_shared_wire_fn(&mut self, out: &mut String) {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let mut pre = String::new();
        let mut body = String::new();
        if self.wire_needs_elements {
            let _ = writeln!(body, "function _w{ci}_{suffix}(h,v,s,rt,_e){{");
        } else {
            let _ = writeln!(body, "function _w{ci}_{suffix}(h,v,s,rt){{");
        }
        self.emit_assign_attr_targets(&mut body, false, "rt");
        self.emit_wire_events_and_refs_inline(&mut pre, &mut body, false, "rt");
        body.push_str("}\n");
        out.push_str(&pre);
        out.push_str(&body);
    }

    fn emit_wire_events_and_refs(
        &mut self,
        pre: &mut String,
        out: &mut String,
        unrolled: bool,
        root_var: &str,
    ) {
        if self.share_wire {
            let ci = self.ctx.ci;
            let suffix = self.suffix;
            if self.wire_needs_elements {
                let _ = writeln!(out, "  _w{ci}_{suffix}(h,v,s,{root_var},_e);");
            } else {
                let _ = writeln!(out, "  _w{ci}_{suffix}(h,v,s,{root_var});");
            }
            return;
        }
        self.emit_wire_events_and_refs_inline(pre, out, unrolled, root_var);
    }

    fn emit_wire_events_and_refs_inline(
        &mut self,
        pre: &mut String,
        out: &mut String,
        unrolled: bool,
        root_var: &str,
    ) {
        let total_listeners: usize = self
            .block
            .events
            .iter()
            .map(|eg| eg.bindings.len())
            .sum::<usize>()
            + self.root_events.len();
        if total_listeners >= MIN_EVENT_TABLE_LEN && (!unrolled || self.block.events.is_empty()) {
            let ci = self.ctx.ci;
            let suffix = self.suffix;
            self.ctx.imports.need("_evs");
            let _ = write!(pre, "const _ev{ci}_{suffix}=[");
            let mut first = true;
            for eg in &self.block.events {
                for EventBindingMeta {
                    handler,
                    args,
                    target,
                } in &eg.bindings
                {
                    if !first {
                        pre.push(',');
                    }
                    first = false;
                    let disp = self.ctx.intern_event_dispatcher(args, self.scope);
                    let _ = write!(pre, "{target},");
                    push_js_string(pre, &eg.name);
                    pre.push(',');
                    push_js_string(pre, handler);
                    let _ = write!(pre, ",{disp},{}", eg.flags);
                }
            }
            for re in self.root_events {
                if !first {
                    pre.push(',');
                }
                first = false;
                let disp = self.ctx.intern_event_dispatcher(&re.args, self.scope);
                pre.push_str("-1,");
                push_js_string(pre, &re.name);
                pre.push(',');
                push_js_string(pre, &re.handler);
                let _ = write!(pre, ",{disp},{}", re.flags);
            }
            pre.push_str("];\n");
            let els_arg = if self.wire_needs_elements && !unrolled {
                "_e"
            } else {
                "null"
            };
            let _ = writeln!(out, "  _evs(h,v,s,{root_var},{els_arg},_ev{ci}_{suffix});");
        } else if total_listeners > 0 {
            self.ctx.imports.need("_ev");
            if total_listeners > 1 {
                let _ = writeln!(out, "  v.ls=new Array({total_listeners});");
            }
            let mut ls_idx = 0usize;
            for eg in &self.block.events {
                for EventBindingMeta {
                    handler,
                    args,
                    target,
                } in &eg.bindings
                {
                    let el = el_ref(*target, unrolled, root_var, "_e");
                    let disp = self.ctx.intern_event_dispatcher(args, self.scope);
                    let _ = write!(out, "  _ev(h,v,{el},");
                    push_js_string(out, &eg.name);
                    out.push(',');
                    push_js_string(out, handler);
                    if total_listeners > 1 {
                        let _ = writeln!(out, ",{disp},{},s,{ls_idx});", eg.flags);
                    } else {
                        let _ = writeln!(out, ",{disp},{},s);", eg.flags);
                    }
                    ls_idx += 1;
                }
            }
            for re in self.root_events {
                let disp = self.ctx.intern_event_dispatcher(&re.args, self.scope);
                let _ = write!(out, "  _ev(h,v,h,");
                push_js_string(out, &re.name);
                out.push(',');
                push_js_string(out, &re.handler);
                if total_listeners > 1 {
                    let _ = writeln!(out, ",{disp},{},s,{ls_idx});", re.flags);
                } else {
                    let _ = writeln!(out, ",{disp},{},s);", re.flags);
                }
                ls_idx += 1;
            }
        }

        if !self.block.refs.is_empty() {
            let removable = !self.is_root;
            if removable {
                let _ = writeln!(
                    out,
                    "  const _rfs=new Array({});\n  let _rfk=0;",
                    self.block.refs.len() * 2
                );
            }
            for (name, target) in &self.block.refs {
                let el = el_ref(*target, unrolled, root_var, "_e");
                let _ = write!(out, "  if({el}?.nodeType===1){{");
                push_prop_access(out, "h", name);
                let _ = write!(out, "={el};");
                if removable {
                    out.push_str("_rfs[_rfk++]=");
                    push_js_string(out, name);
                    let _ = write!(out, ";_rfs[_rfk++]={el};");
                }
                out.push_str("}\n");
            }
            if removable {
                out.push_str("  if(_rfk){if(_rfk<_rfs.length)_rfs.length=_rfk;v.rf=_rfs;}\n");
            }
        }
    }

    fn emit_patch(&mut self, out: &mut String) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let block = self.block;
        let tx_len = block.texts.len();
        let a_len = block.attrs.len();
        let c_len = block.conds.len();
        let r_len = block.repeats.len();

        if tx_len == 0 && a_len == 0 && c_len == 0 && r_len == 0 {
            let _ = writeln!(out, "function _p{ci}_{suffix}(h,v,s,k,rk,fl){{}}\n");
            return Ok(());
        }

        let depth0_sv = depth0_scope_var(self.scope);
        let mut flags = ExprFlags {
            allow_sv: depth0_sv.is_some(),
            ..ExprFlags::default()
        };
        let mut pre = String::new();
        let mut body = String::new();

        if !self.is_root {
            self.ctx.imports.need("_sk");
            body.push_str("  if(h.$us&&s&&!_sk(s))return;\n");
        }

        if block.deps.is_empty() {
            if self.is_root {
                body.push_str("  if(k!==void 0)return;\n");
            }
            self.emit_patch_all(&mut pre, &mut body, depth0_sv, &mut flags)?;
        } else {
            self.emit_patch_unified(&mut pre, &mut body, &mut flags)?;
        }

        out.push_str(&pre);
        let _ = writeln!(out, "function _p{ci}_{suffix}(h,v,s,k,rk,fl){{");
        if flags.uses_tmp {
            out.push_str("  let _a;\n");
        }
        if flags.uses_sv {
            out.push_str("  const _sv=s&&s.v!=null&&typeof s.v===\"object\"?s.v:void 0;\n");
        }
        out.push_str(&body);
        out.push_str("}\n");
        Ok(())
    }

    fn emit_patch_all(
        &mut self,
        pre: &mut String,
        body: &mut String,
        depth0_sv: Option<&str>,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let tx_len = self.block.texts.len();
        let attr_end = tx_len + self.block.attrs.len();
        let total = attr_end + self.block.conds.len() + self.block.repeats.len();
        let mut hoisted_sv: Option<&str> = None;
        if let Some(sv_name) = depth0_sv {
            if total >= 2
                && can_hoist_partial_group(self.block, &self.ctx.meta.paths, 0..total, sv_name)
            {
                self.ctx.imports.need("_hk");
                body.push_str("  const _u=!rk?2:_hk(h,s,");
                push_js_string(body, sv_name);
                body.push_str(");if(!_u)return;\n");
                flags.uses_sv = true;
                hoisted_sv = Some(sv_name);
                self.hoisted = Some(ActiveHoist::Partial {
                    root: sv_name.to_owned(),
                    obj_var: "_sv",
                });
            }
        }
        let mut pb = PatchBuf { pre, body };
        let mut po_counter = 0usize;
        let mut i = 0usize;
        while i < attr_end {
            if let Some(sv_name) = hoisted_sv {
                let mut end = i;
                while end < attr_end && self.is_po_eligible(end, sv_name) {
                    end += 1;
                }
                if end - i >= MIN_PATCH_TABLE_LEN {
                    let tag = format!("a{po_counter}");
                    po_counter += 1;
                    let run: Vec<usize> = (i..end).collect();
                    self.emit_po_table_run(&mut pb, ("_sv", &tag, "  "), &run);
                    i = end;
                    continue;
                }
            }
            pb.body.push_str("  ");
            if i < tx_len {
                self.emit_patch_text_stmt(pb.body, i, flags)?;
            } else {
                self.emit_patch_attr_stmt(pb.body, i - tx_len, true, flags)?;
            }
            pb.body.push('\n');
            i += 1;
        }
        for i in 0..self.block.conds.len() {
            pb.body.push_str("  ");
            self.emit_patch_cond_stmt(pb.body, i, CondPatchMode::Cascade, flags)?;
            pb.body.push('\n');
        }
        for i in 0..self.block.repeats.len() {
            pb.body.push_str("  ");
            self.emit_patch_repeat_stmt(pb.body, i, RepeatFullArg::AlwaysTrue, flags)?;
            pb.body.push('\n');
        }
        self.hoisted = None;
        Ok(())
    }

    fn emit_patch_descents(
        &mut self,
        body: &mut String,
        descents: &[usize],
        factored_wc: &[usize],
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let c_len = self.block.conds.len();
        for &k_desc in descents.iter().rev() {
            if k_desc < c_len {
                let Some(rt_ci) = self.fusion.cond_to_runtime[k_desc] else {
                    continue;
                };
                if factored_wc.contains(&k_desc) {
                    let _ = writeln!(body, "      _wc{k_desc}();");
                    continue;
                }
                if self.is_empty_body_cond(k_desc) {
                    body.push_str("      if(v.cd[");
                    let _ = write!(
                        body,
                        "{rt_ci}]?.nodeType===8&&v.cd[{rt_ci}].data===\"wc\"){{"
                    );
                    self.emit_patch_cond_stmt(body, k_desc, CondPatchMode::Toggle, flags)?;
                    body.push_str("}else ");
                } else {
                    body.push_str("      ");
                }
                self.ctx.imports.need("_dc");
                let _ = writeln!(body, "_dc(h,v,{rt_ci},k,rk,fl);");
            } else {
                self.ctx.imports.need("_dr");
                let _ = writeln!(body, "      _dr(h,v,{},k,rk,fl);", k_desc - c_len);
            }
        }
        Ok(())
    }

    /// Single-copy, non-adjacent key-grouped patch emitter with module-level
    /// `_pb`/`_po` descriptor tables for simple text/attr/bool/prop bindings.
    fn key_bit(&self, key: &str) -> Option<u32> {
        if !self.is_root {
            return None;
        }
        self.ctx
            .root_key_bits
            .as_ref()
            .and_then(|m| m.get(key).copied())
    }

    fn is_bitmask(&self) -> bool {
        self.is_root && self.ctx.root_key_bits.is_some()
    }

    fn keys_mask(&self, keys: &[String]) -> u32 {
        let mut mask = 0u32;
        for k in keys {
            if let Some(b) = self.key_bit(k) {
                mask |= b;
            }
        }
        mask
    }

    fn emit_patch_unified(
        &mut self,
        pre: &mut String,
        body: &mut String,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let block = self.block;
        let tx_len = block.texts.len();
        let a_len = block.attrs.len();
        let c_len = block.conds.len();
        let r_len = block.repeats.len();
        let total = tx_len + a_len + c_len + r_len;
        let attr_end = tx_len + a_len;
        let cond_end = attr_end + c_len;
        let cond_desc_end = cond_end + c_len;

        let mut slot_keys: Vec<Vec<String>> = vec![Vec::new(); total];
        let mut cond_desc_keys: Vec<Vec<String>> = vec![Vec::new(); c_len];
        let mut descent_cases: Vec<(&str, Vec<usize>)> = Vec::new();

        for (root_key, slots) in &block.deps {
            let mut descents: Vec<usize> = Vec::new();
            for &slot in slots {
                if slot < 0 {
                    let desc = usize::try_from(!slot).unwrap_or(0);
                    if desc < c_len && self.fusion.cond_to_fused[desc].is_some() {
                        let canonical = attr_end + desc;
                        if !slot_keys[canonical].iter().any(|k| k == root_key) {
                            slot_keys[canonical].push(root_key.clone());
                        }
                    } else {
                        descents.push(desc);
                    }
                    continue;
                }
                let s = usize::try_from(slot).unwrap_or(usize::MAX);
                let canonical = if s < attr_end {
                    s
                } else if s < cond_desc_end {
                    let descend = s >= cond_end;
                    let ci_idx = s - if descend { cond_end } else { attr_end };
                    if descend && !cond_desc_keys[ci_idx].iter().any(|k| k == root_key) {
                        cond_desc_keys[ci_idx].push(root_key.clone());
                    }
                    attr_end + ci_idx
                } else if s - cond_desc_end < r_len {
                    attr_end + c_len + (s - cond_desc_end)
                } else {
                    continue;
                };
                if !slot_keys[canonical].iter().any(|k| k == root_key) {
                    slot_keys[canonical].push(root_key.clone());
                }
            }
            if !descents.is_empty() {
                descent_cases.push((root_key.as_str(), descents));
            }
        }

        let single_key: Option<&str> = if block.deps.len() == 1
            && descent_cases.is_empty()
            && slot_keys.iter().all(|ks| ks.len() == 1)
        {
            block.deps.keys().next().map(String::as_str)
        } else {
            None
        };

        let is_bm = self.is_bitmask();
        let chunks = self.plan_unified_chunks(&slot_keys, single_key.is_none());
        let has_key_group = chunks
            .iter()
            .any(|ch| matches!(ch, UnifiedChunk::KeyGroup { .. }));
        let has_zero_mask_group = is_bm
            && chunks.iter().any(|ch| {
                matches!(
                    ch,
                    UnifiedChunk::KeyGroup { keys, .. }
                        if keys.is_empty() || self.keys_mask(keys) == 0
                )
            });
        let has_pb_run = chunks.iter().any(|ch| matches!(ch, UnifiedChunk::PbRun(_)));
        let needs_f = if single_key.is_some() {
            c_len > 0 || r_len > 0
        } else if is_bm {
            c_len > 0 || r_len > 0 || !descent_cases.is_empty() || has_zero_mask_group
        } else {
            has_key_group || !descent_cases.is_empty()
        };
        let needs_m = is_bm
            && single_key.is_none()
            && (has_key_group || has_pb_run || !descent_cases.is_empty());

        if let Some(only_key) = single_key {
            if let Some(bit) = self.key_bit(only_key) {
                let _ = writeln!(body, "  if(k!==void 0&&!(k&{bit}))return;");
            } else {
                body.push_str("  if(k!==void 0&&k!==");
                push_js_string(body, only_key);
                body.push_str(")return;\n");
            }
        }
        if needs_f && needs_m {
            body.push_str("  const _f=k===void 0,_m=_f?-1:k;\n");
        } else if needs_f {
            body.push_str("  const _f=k===void 0;\n");
        } else if needs_m {
            body.push_str("  const _m=k===void 0?-1:k;\n");
        }

        let mut po_counter = 0usize;
        let mut pb_counter = 0usize;
        let mut pb = PatchBuf { pre, body };
        for chunk in &chunks {
            match chunk {
                UnifiedChunk::PbRun(slots) => {
                    if is_bm && slots.len() <= 3 {
                        self.emit_bm_inline_run(&mut pb, slots, flags)?;
                    } else {
                        self.emit_pb_table_run(&mut pb, pb_counter, slots);
                        pb_counter += 1;
                    }
                }
                UnifiedChunk::KeyGroup { keys, members } => {
                    self.emit_unified_group(
                        &mut pb,
                        (keys.as_slice(), members.as_slice(), single_key.is_some()),
                        (&cond_desc_keys, &mut po_counter),
                        flags,
                    )?;
                }
            }
        }

        if !descent_cases.is_empty() {
            if is_bm {
                self.emit_bm_descent_dispatch(body, &descent_cases, flags)?;
            } else {
                self.emit_descent_dispatch(body, &descent_cases, flags)?;
            }
        }
        Ok(())
    }

    fn emit_bm_inline_run(
        &mut self,
        pb: &mut PatchBuf<'_>,
        slots: &[usize],
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let tx_len = self.block.texts.len();
        let mut run_mask = 0u32;
        let mut slot_bits: Vec<(usize, u32)> = Vec::with_capacity(slots.len());
        for &c in slots {
            if let Some(sb) = self.simple_binding(c) {
                let b = self.key_bit(sb.path.segments()[0]).unwrap_or(0);
                run_mask |= b;
                slot_bits.push((c, b));
            }
        }
        let _ = writeln!(pb.body, "  if(_m&{run_mask}){{");
        for (c, b) in slot_bits {
            let _ = write!(pb.body, "    if(_m&{b}){{");
            if c < tx_len {
                self.emit_patch_text_stmt(pb.body, c, flags)?;
            } else {
                self.emit_patch_attr_stmt(pb.body, c - tx_len, true, flags)?;
            }
            pb.body.push_str("}\n");
        }
        pb.body.push_str("  }\n");
        Ok(())
    }

    fn emit_bm_descent_dispatch(
        &mut self,
        body: &mut String,
        descent_cases: &[(&str, Vec<usize>)],
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let c_len = self.block.conds.len();
        let mut wc_counts = vec![0usize; c_len];
        for (_, descents) in descent_cases {
            for &k_desc in descents {
                if k_desc < c_len
                    && self.fusion.cond_to_runtime[k_desc].is_some()
                    && self.is_empty_body_cond(k_desc)
                {
                    wc_counts[k_desc] += 1;
                }
            }
        }
        let factored: Vec<usize> = wc_counts
            .iter()
            .enumerate()
            .filter_map(|(i, &cnt)| (cnt >= 2).then_some(i))
            .collect();
        let mut all_mask = 0u32;
        for &(root_key, _) in descent_cases {
            all_mask |= self.key_bit(root_key).unwrap_or(0);
        }
        let _ = writeln!(body, "  if(!_f&&(_m&{all_mask})){{");
        for &ci_idx in &factored {
            let rt_ci = self.fusion.cond_to_runtime[ci_idx].unwrap_or(ci_idx);
            let _ = write!(
                body,
                "    const _wc{ci_idx}=_k=>{{if(v.cd[{rt_ci}]?.nodeType===8&&v.cd[{rt_ci}].data===\"wc\"){{"
            );
            self.emit_patch_cond_stmt(body, ci_idx, CondPatchMode::Toggle, flags)?;
            self.ctx.imports.need("_dc");
            let _ = writeln!(body, "}}else _dc(h,v,{rt_ci},_k,rk,fl);}};");
        }
        for &(root_key, ref descents) in descent_cases {
            let bit = self.key_bit(root_key).unwrap_or(0);
            let _ = writeln!(body, "    if(_m&{bit}){{");
            for &k_desc in descents.iter().rev() {
                if k_desc < c_len {
                    let Some(rt_ci) = self.fusion.cond_to_runtime[k_desc] else {
                        continue;
                    };
                    if factored.contains(&k_desc) {
                        let _ = write!(body, "      _wc{k_desc}(");
                        push_js_string(body, root_key);
                        body.push_str(");\n");
                        continue;
                    }
                    if self.is_empty_body_cond(k_desc) {
                        let _ = write!(
                            body,
                            "      if(v.cd[{rt_ci}]?.nodeType===8&&v.cd[{rt_ci}].data===\"wc\"){{"
                        );
                        self.emit_patch_cond_stmt(body, k_desc, CondPatchMode::Toggle, flags)?;
                        body.push_str("}else ");
                    } else {
                        body.push_str("      ");
                    }
                    self.ctx.imports.need("_dc");
                    let _ = write!(body, "_dc(h,v,{rt_ci},");
                    push_js_string(body, root_key);
                    body.push_str(",rk,fl);\n");
                } else {
                    self.ctx.imports.need("_dr");
                    let _ = write!(body, "      _dr(h,v,{},", k_desc - c_len);
                    push_js_string(body, root_key);
                    body.push_str(",rk,fl);\n");
                }
            }
            body.push_str("    }\n");
        }
        body.push_str("  }\n");
        Ok(())
    }

    fn is_empty_body_cond(&self, idx: usize) -> bool {
        match &self.block.conds[idx].target {
            BlockRef::Local(cb_idx) => self
                .ctx
                .meta
                .blocks
                .get(*cb_idx)
                .is_some_and(|b| b.html.is_empty()),
            BlockRef::Owner(_) | BlockRef::External(_) => false,
        }
    }

    fn emit_descent_dispatch(
        &mut self,
        body: &mut String,
        descent_cases: &[(&str, Vec<usize>)],
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let mut groups: Vec<(Vec<&str>, &[usize])> = Vec::new();
        for (root_key, descents) in descent_cases {
            if let Some(entry) = groups.iter_mut().find(|(_, d)| *d == descents.as_slice()) {
                entry.0.push(*root_key);
            } else {
                groups.push((vec![*root_key], descents.as_slice()));
            }
        }

        let c_len = self.block.conds.len();
        let mut wc_counts = vec![0usize; c_len];
        for (_, descents) in &groups {
            for &k_desc in *descents {
                if k_desc < c_len && self.is_empty_body_cond(k_desc) {
                    wc_counts[k_desc] += 1;
                }
            }
        }
        let factored: Vec<usize> = wc_counts
            .iter()
            .enumerate()
            .filter_map(|(i, &cnt)| (cnt >= 2).then_some(i))
            .collect();

        if factored.is_empty() && groups.len() == 1 {
            let (keys, descents) = &groups[0];
            body.push_str("  if(!_f&&(");
            for (i, rk) in keys.iter().enumerate() {
                if i > 0 {
                    body.push_str("||");
                }
                body.push_str("k===");
                push_js_string(body, rk);
            }
            body.push_str(")){\n");
            self.emit_patch_descents(body, descents, &[], flags)?;
            body.push_str("  }\n");
            return Ok(());
        }

        if !factored.is_empty() {
            body.push_str("  if(!_f){\n");
            for &ci_idx in &factored {
                let rt_ci = self.fusion.cond_to_runtime[ci_idx].unwrap_or(ci_idx);
                let _ = write!(
                    body,
                    "    const _wc{ci_idx}=()=>{{if(v.cd[{rt_ci}]?.nodeType===8&&v.cd[{rt_ci}].data===\"wc\"){{"
                );
                self.emit_patch_cond_stmt(body, ci_idx, CondPatchMode::Toggle, flags)?;
                self.ctx.imports.need("_dc");
                let _ = writeln!(body, "}}else _dc(h,v,{rt_ci},k,rk,fl);}};");
            }
            body.push_str("    switch(k){\n");
        } else {
            body.push_str("  if(!_f)switch(k){\n");
        }

        for (keys, descents) in &groups {
            for rk in keys {
                body.push_str("    case ");
                push_js_string(body, rk);
                body.push_str(":\n");
            }
            self.emit_patch_descents(body, descents, &factored, flags)?;
            body.push_str("      break;\n");
        }
        body.push_str("  }\n");
        if !factored.is_empty() {
            body.push_str("  }\n");
        }
        Ok(())
    }

    fn emit_unified_group(
        &mut self,
        pb: &mut PatchBuf<'_>,
        group: (&[String], &[usize], bool),
        aux: (&[Vec<String>], &mut usize),
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let (keys, members, omit_key_guard) = group;
        let (cond_desc_keys, po_counter) = aux;
        let tx_len = self.block.texts.len();
        let attr_end = tx_len + self.block.attrs.len();
        let c_len = self.block.conds.len();

        let hoist_key = if keys.len() == 1 && members.len() >= 2 {
            let single = keys[0].as_str();
            members
                .iter()
                .all(|&c| slot_requires_single_key(self.block, &self.ctx.meta.paths, c, single))
                .then_some(single)
        } else {
            None
        };

        let mut close_outer_brace = false;
        let mut close_partial_brace = false;
        let mut hoisted_obj_var: Option<&'static str> = None;

        if let Some(hk) = hoist_key {
            self.ctx.imports.need("_hs");
            if omit_key_guard {
                pb.body.push_str("  if(!rk||_hs(h,s,");
                push_js_string(pb.body, hk);
                pb.body.push_str(")){\n");
            } else if let Some(bit) = self.key_bit(hk) {
                let _ = write!(pb.body, "  if((_m&{bit})&&(!rk||_hs(h,s,");
                push_js_string(pb.body, hk);
                pb.body.push_str("))){\n");
            } else {
                pb.body.push_str("  if((_f||k===");
                push_js_string(pb.body, hk);
                pb.body.push_str(")&&(!rk||_hs(h,s,");
                push_js_string(pb.body, hk);
                pb.body.push_str("))){\n");
            }
            close_outer_brace = true;
            self.hoisted = Some(ActiveHoist::Single(hk.to_owned()));
        } else {
            if !omit_key_guard {
                if self.is_bitmask() {
                    let mask = self.keys_mask(keys);
                    if mask == 0 {
                        pb.body.push_str("  if(_f){\n");
                    } else {
                        let _ = writeln!(pb.body, "  if(_m&{mask}){{");
                    }
                } else {
                    pb.body.push_str("  if(_f");
                    for key in keys {
                        pb.body.push_str("||k===");
                        push_js_string(pb.body, key);
                    }
                    pb.body.push_str("){\n");
                }
                close_outer_brace = true;
            }
            if keys.len() == 1
                && members.len() >= 2
                && can_hoist_partial_group(
                    self.block,
                    &self.ctx.meta.paths,
                    members.iter().copied(),
                    &keys[0],
                )
            {
                hoisted_obj_var = self.begin_partial_hoist(pb.body, &keys[0], flags);
                close_partial_brace = hoisted_obj_var.is_some();
            }
        }

        let mut mi = 0usize;
        while mi < members.len() {
            if let Some(obj_var) = hoisted_obj_var {
                let root = &keys[0];
                let mut end = mi;
                while end < members.len() && self.is_po_eligible(members[end], root) {
                    end += 1;
                }
                if end - mi >= MIN_PATCH_TABLE_LEN {
                    let tag = po_counter.to_string();
                    *po_counter += 1;
                    self.emit_po_table_run(pb, (obj_var, &tag, "    "), &members[mi..end]);
                    mi = end;
                    continue;
                }
            }
            let canonical = members[mi];
            pb.body.push_str("    ");
            if canonical < tx_len {
                self.emit_patch_text_stmt(pb.body, canonical, flags)?;
            } else if canonical < attr_end {
                self.emit_patch_attr_stmt(pb.body, canonical - tx_len, true, flags)?;
            } else if canonical < attr_end + c_len {
                let ci_idx = canonical - attr_end;
                self.emit_patch_cond_stmt(
                    pb.body,
                    ci_idx,
                    CondPatchMode::Unified(&cond_desc_keys[ci_idx]),
                    flags,
                )?;
            } else {
                self.emit_patch_repeat_stmt(
                    pb.body,
                    canonical - attr_end - c_len,
                    RepeatFullArg::Unified,
                    flags,
                )?;
            }
            pb.body.push('\n');
            mi += 1;
        }

        self.hoisted = None;
        flags.hoisted_obj = None;
        if close_partial_brace {
            pb.body.push_str("    }\n");
        }
        if close_outer_brace {
            pb.body.push_str("  }\n");
        }
        Ok(())
    }

    fn simple_binding(&self, canonical: usize) -> Option<SimpleBinding<'_>> {
        let tx_len = self.block.texts.len();
        if canonical < tx_len {
            let t = &self.block.texts[canonical];
            if t.raw || t.parts.len() != 1 {
                return None;
            }
            let AttrPart::Path(r) = t.parts[0] else {
                return None;
            };
            let path = self.ctx.meta.paths.get(r)?;
            return Some(SimpleBinding {
                slot: canonical,
                op: 0,
                attr: "",
                path,
            });
        }
        let idx = canonical - tx_len;
        let attr = self.block.attrs.get(idx)?;
        let slot = tx_len + self.attr_slots[idx];
        match attr.kind {
            0 => {
                let AttrOperand::Path(r) = attr.operand else {
                    return None;
                };
                Some(SimpleBinding {
                    slot,
                    op: 1,
                    attr: &attr.name,
                    path: self.ctx.meta.paths.get(r)?,
                })
            }
            1 => {
                let AttrOperand::Path(r) = attr.operand else {
                    return None;
                };
                Some(SimpleBinding {
                    slot,
                    op: 4,
                    attr: &attr.name,
                    path: self.ctx.meta.paths.get(r)?,
                })
            }
            2 => {
                let AttrOperand::Condition(ref c) = attr.operand else {
                    return None;
                };
                if c.plan.len() != 1 || c.paths.len() != 1 {
                    return None;
                }
                let op = match c.plan[0] {
                    PlanAtom::Int(0) => 2,
                    PlanAtom::Int(1) => 3,
                    _ => return None,
                };
                Some(SimpleBinding {
                    slot,
                    op,
                    attr: &attr.name,
                    path: self.ctx.meta.paths.get(c.paths[0])?,
                })
            }
            4 => {
                let AttrOperand::Path(r) = attr.operand else {
                    return None;
                };
                Some(SimpleBinding {
                    slot,
                    op: 5,
                    attr: &attr.name,
                    path: self.ctx.meta.paths.get(r)?,
                })
            }
            5 | 6 => {
                let AttrOperand::Condition(ref c) = attr.operand else {
                    return None;
                };
                if c.plan.len() != 1 || c.paths.len() != 1 {
                    return None;
                }
                let op = match c.plan[0] {
                    PlanAtom::Int(0) => 6,
                    PlanAtom::Int(1) => 7,
                    _ => return None,
                };
                Some(SimpleBinding {
                    slot,
                    op,
                    attr: &attr.name,
                    path: self.ctx.meta.paths.get(c.paths[0])?,
                })
            }
            _ => None,
        }
    }

    fn is_pb_eligible(&self, canonical: usize, slot_keys: &[Vec<String>]) -> bool {
        let attr_end = self.block.texts.len() + self.block.attrs.len();
        if canonical >= attr_end || slot_keys[canonical].len() != 1 {
            return false;
        }
        self.simple_binding(canonical).is_some_and(|sb| {
            let segs = sb.path.segments();
            segs.len() == 1 && segs[0] == slot_keys[canonical][0]
        })
    }

    fn is_po_eligible(&self, canonical: usize, root: &str) -> bool {
        let attr_end = self.block.texts.len() + self.block.attrs.len();
        if canonical >= attr_end {
            return false;
        }
        self.simple_binding(canonical).is_some_and(|sb| {
            let segs = sb.path.segments();
            segs.len() == 2 && segs[0] == root && segs[1] != "length"
        })
    }

    fn plan_unified_chunks(&self, slot_keys: &[Vec<String>], allow_pb: bool) -> Vec<UnifiedChunk> {
        let total = slot_keys.len();
        let mut chunks: Vec<UnifiedChunk> = Vec::new();
        let mut i = 0usize;
        while i < total {
            if allow_pb && self.is_pb_eligible(i, slot_keys) {
                let mut end = i + 1;
                while end < total && self.is_pb_eligible(end, slot_keys) {
                    end += 1;
                }
                if end - i >= MIN_PATCH_TABLE_LEN {
                    chunks.push(UnifiedChunk::PbRun((i..end).collect()));
                    i = end;
                    continue;
                }
            }
            let keys = slot_keys[i].as_slice();
            let target_idx = chunks.iter().rposition(
                |ch| matches!(ch, UnifiedChunk::KeyGroup { keys: gk, .. } if gk.as_slice() == keys),
            );
            if let Some(gi) = target_idx {
                if can_coalesce_slot(self.block, &chunks, gi, i) {
                    if let UnifiedChunk::KeyGroup { members, .. } = &mut chunks[gi] {
                        members.push(i);
                    }
                    i += 1;
                    continue;
                }
            }
            chunks.push(UnifiedChunk::KeyGroup {
                keys: keys.to_vec(),
                members: vec![i],
            });
            i += 1;
        }
        chunks
    }

    fn emit_pb_table_run(&mut self, pb: &mut PatchBuf<'_>, idx: usize, slots: &[usize]) {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let is_bm = self.is_bitmask();
        self.ctx.imports.need("_pb");
        let mut run_mask = 0u32;
        let _ = write!(pb.pre, "const _db{ci}_{suffix}_{idx}=[");
        for (i, &c) in slots.iter().enumerate() {
            let Some(sb) = self.simple_binding(c) else {
                continue;
            };
            let root = sb.path.segments()[0];
            if i > 0 {
                pb.pre.push(',');
            }
            if is_bm {
                let bit = self.key_bit(root).unwrap_or(0);
                run_mask |= bit;
                let _ = write!(pb.pre, "{bit},");
            }
            push_js_string(pb.pre, root);
            let _ = write!(pb.pre, ",{},{}", sb.slot, sb.op);
            if sb.op != 0 {
                pb.pre.push(',');
                push_js_string(pb.pre, sb.attr);
            }
        }
        pb.pre.push_str("];\n");
        if is_bm {
            let _ = writeln!(
                pb.body,
                "  if(_m&{run_mask})_pb(h,v.t,s,_m,rk,_db{ci}_{suffix}_{idx});"
            );
        } else {
            let _ = writeln!(pb.body, "  _pb(h,v.t,s,k,rk,_db{ci}_{suffix}_{idx});");
        }
    }

    fn emit_po_table_run(
        &mut self,
        pb: &mut PatchBuf<'_>,
        cfg: (&str, &str, &str),
        members: &[usize],
    ) {
        let (obj_var, tag, indent) = cfg;
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        self.ctx.imports.need("_po");
        let _ = write!(pb.pre, "const _do{ci}_{suffix}_{tag}=[");
        for (i, &c) in members.iter().enumerate() {
            let Some(sb) = self.simple_binding(c) else {
                continue;
            };
            let prop = sb.path.segments()[1];
            if i > 0 {
                pb.pre.push(',');
            }
            let _ = write!(pb.pre, "{},{},", sb.slot, sb.op);
            push_js_string(pb.pre, prop);
            if sb.op != 0 {
                pb.pre.push(',');
                push_js_string(pb.pre, sb.attr);
            }
        }
        pb.pre.push_str("];\n");
        let _ = writeln!(
            pb.body,
            "{indent}_po(h,v.t,{obj_var},_u,_do{ci}_{suffix}_{tag});"
        );
    }

    fn begin_partial_hoist(
        &mut self,
        body: &mut String,
        root: &str,
        flags: &mut ExprFlags,
    ) -> Option<&'static str> {
        let lookup = self.scope.has_scope_var(root);
        let obj_var = match lookup {
            ScopeLookup::Host => "_o",
            ScopeLookup::OwnFrame | ScopeLookup::OuterFrame(0) if flags.allow_sv => "_sv",
            _ => return None,
        };
        self.ctx.imports.need("_hk");
        body.push_str("    const _u=!rk?2:_hk(h,s,");
        push_js_string(body, root);
        body.push_str(");if(_u){\n");
        if obj_var == "_o" {
            self.ctx.imports.need("_ro");
            body.push_str("    const _o=_ro(h,");
            push_js_string(body, root);
            body.push_str(");\n");
            flags.hoisted_obj = Some(root.to_owned());
        } else {
            flags.uses_sv = true;
        }
        self.hoisted = Some(ActiveHoist::Partial {
            root: root.to_owned(),
            obj_var,
        });
        Some(obj_var)
    }

    fn emit_known_if_prefix(
        &mut self,
        out: &mut String,
        path_refs: &[usize],
    ) -> Result<(), CodegenError> {
        if path_refs.is_empty() {
            return Ok(());
        }
        let mut guard = String::new();
        if emit_paths_known_guard_skip(
            &mut guard,
            path_refs,
            &self.ctx.meta.paths,
            self.ctx.imports,
            self.hoisted.as_ref().map(ActiveHoist::as_guard),
        )? {
            out.push_str("if(");
            out.push_str(&guard);
            out.push(')');
        }
        Ok(())
    }

    fn emit_patch_text_stmt(
        &mut self,
        out: &mut String,
        idx: usize,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let t: &TextRunMeta = &self.block.texts[idx];
        let path_refs: Vec<usize> = t
            .parts
            .iter()
            .filter_map(|p| match p {
                AttrPart::Path(r) => Some(*r),
                AttrPart::Static(_) => None,
            })
            .collect();

        self.emit_known_if_prefix(out, &path_refs)?;
        if t.raw {
            self.ctx.imports.need("_raw");
            let _ = write!(out, "_raw(v.t[{idx}],v.rw[{idx}],");
            let mut ec = self.expr_ctx(flags);
            emit_parts_expr(out, &t.parts, &mut ec)?;
            out.push_str(",v);");
        } else {
            self.ctx.imports.need("_pt");
            let _ = write!(out, "_pt(v.t[{idx}],");
            let mut ec = self.expr_ctx(flags);
            emit_parts_expr(out, &t.parts, &mut ec)?;
            out.push_str(");");
        }
        Ok(())
    }

    /// Emit attribute patch statement. When `replay` is `false`, primes during SSR
    /// hydration (`force_known = true` and `replay = false`).
    fn emit_patch_attr_stmt(
        &mut self,
        out: &mut String,
        idx: usize,
        replay: bool,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let attr: &AttrBindingMeta = &self.block.attrs[idx];
        let target_slot = self.block.texts.len() + self.attr_slots[idx];
        let path_refs: Vec<usize> = match &attr.operand {
            AttrOperand::Path(r) => vec![*r],
            AttrOperand::Condition(c) => c.paths.clone(),
            AttrOperand::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    AttrPart::Path(r) => Some(*r),
                    AttrPart::Static(_) => None,
                })
                .collect(),
        };

        if !path_refs.is_empty() {
            if !replay {
                self.ctx.imports.need("_hs");
                out.push_str("if(");
                for (k, &pr) in path_refs.iter().enumerate() {
                    if k > 0 {
                        out.push_str("&&");
                    }
                    let p = self.ctx.meta.paths.get(pr).ok_or_else(|| {
                        CodegenError::InvalidProtocol("attr path ref out of bounds".to_owned())
                    })?;
                    out.push_str("_hs(h,s,");
                    emit_path_spec_literal(out, p);
                    out.push(')');
                }
                out.push(')');
            } else {
                self.emit_known_if_prefix(out, &path_refs)?;
            }
        }

        match attr.kind {
            0 => {
                self.ctx.imports.need("_sa");
                let AttrOperand::Path(r) = attr.operand else {
                    return Err(CodegenError::InvalidProtocol(
                        "expected path for attr kind 0".to_owned(),
                    ));
                };
                let p = self.ctx.meta.paths.get(r).ok_or_else(|| {
                    CodegenError::InvalidProtocol("attr path ref out of bounds".to_owned())
                })?;
                let _ = write!(out, "_sa(v.t[{target_slot}],");
                push_js_string(out, &attr.name);
                out.push(',');
                emit_path_expr(out, p, self.scope, self.ctx.imports, flags);
                out.push_str(");");
            }
            1 => {
                self.ctx.imports.need("_sc");
                let AttrOperand::Path(r) = attr.operand else {
                    return Err(CodegenError::InvalidProtocol(
                        "expected path for attr kind 1".to_owned(),
                    ));
                };
                let p = self.ctx.meta.paths.get(r).ok_or_else(|| {
                    CodegenError::InvalidProtocol("attr path ref out of bounds".to_owned())
                })?;
                let _ = write!(out, "_sc(v.t[{target_slot}],");
                push_js_string(out, &attr.name);
                out.push(',');
                emit_path_expr(out, p, self.scope, self.ctx.imports, flags);
                let _ = write!(out, ",{});", if replay { "true" } else { "false" });
            }
            2 => {
                self.ctx.imports.need("_sb");
                let AttrOperand::Condition(ref c) = attr.operand else {
                    return Err(CodegenError::InvalidProtocol(
                        "expected cond for attr kind 2".to_owned(),
                    ));
                };
                let _ = write!(out, "_sb(v.t[{target_slot}],");
                push_js_string(out, &attr.name);
                out.push(',');
                let mut ec = self.expr_ctx(flags);
                emit_condition_expr(out, c, &mut ec)?;
                out.push_str(");");
            }
            3 => {
                self.ctx.imports.need("_sa");
                let AttrOperand::Parts(ref parts) = attr.operand else {
                    return Err(CodegenError::InvalidProtocol(
                        "expected parts for attr kind 3".to_owned(),
                    ));
                };
                let _ = write!(out, "_sa(v.t[{target_slot}],");
                push_js_string(out, &attr.name);
                out.push(',');
                let mut ec = self.expr_ctx(flags);
                emit_parts_expr(out, parts, &mut ec)?;
                out.push_str(");");
            }
            4 => {
                self.ctx.imports.need("_sp");
                self.ctx.imports.need("_s");
                let AttrOperand::Path(r) = attr.operand else {
                    return Err(CodegenError::InvalidProtocol(
                        "expected path for attr kind 4".to_owned(),
                    ));
                };
                let p = self.ctx.meta.paths.get(r).ok_or_else(|| {
                    CodegenError::InvalidProtocol("attr path ref out of bounds".to_owned())
                })?;
                let _ = write!(out, "_sp(h,v.t[{target_slot}],");
                push_js_string(out, &attr.name);
                out.push_str(",_s(");
                emit_path_expr(out, p, self.scope, self.ctx.imports, flags);
                out.push_str("));");
            }
            5 | 6 => {
                self.ctx.imports.need("_sp");
                let AttrOperand::Condition(ref c) = attr.operand else {
                    return Err(CodegenError::InvalidProtocol(
                        "expected cond for attr kind 5/6".to_owned(),
                    ));
                };
                let _ = write!(out, "_sp(h,v.t[{target_slot}],");
                push_js_string(out, &attr.name);
                out.push(',');
                let mut ec = self.expr_ctx(flags);
                emit_condition_expr(out, c, &mut ec)?;
                out.push_str(");");
            }
            other => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "unsupported attr kind {other}"
                )));
            }
        }
        Ok(())
    }

    fn emit_patch_cond_stmt(
        &mut self,
        out: &mut String,
        idx: usize,
        mode: CondPatchMode<'_>,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        if let Some(fk) = self.fusion.cond_to_fused[idx] {
            let f = &self.fusion.fused[fk];
            let ri = f.fused_rep_idx;
            let cond = &f.cond.cond;
            let rep = f.repeat;
            let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
                CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
            })?;
            let full_str = match mode {
                CondPatchMode::Toggle => "fl",
                CondPatchMode::Cascade => "true",
                CondPatchMode::Unified(_) => "_f||fl",
            };
            self.ctx.imports.need("_forF");
            self.ctx.imports.need("_U");
            let mut cond_guard = String::new();
            let has_cond_guard = !cond.paths.is_empty()
                && emit_paths_known_guard_skip(
                    &mut cond_guard,
                    &cond.paths,
                    &self.ctx.meta.paths,
                    self.ctx.imports,
                    self.hoisted.as_ref().map(ActiveHoist::as_guard),
                )?;
            if has_cond_guard {
                out.push_str("if(");
                out.push_str(&cond_guard);
                out.push_str("){");
            }
            out.push_str("if(");
            {
                let mut ec = self.expr_ctx(flags);
                emit_condition_expr(out, cond, &mut ec)?;
            }
            out.push_str("){");
            self.emit_known_if_prefix(out, &[rep.collection])?;
            let _ = write!(out, "_forF(h,v.rp[{ri}],");
            emit_path_expr(out, coll_path, self.scope, self.ctx.imports, flags);
            let _ = write!(
                out,
                ",{full_str});}}else if(v.rp[{ri}]?.rs.length)_forF(h,v.rp[{ri}],_U,{full_str});"
            );
            if has_cond_guard {
                out.push('}');
            }
            return Ok(());
        }
        let ci = self.ctx.ci;
        let rt_ci = self.fusion.cond_to_runtime[idx].unwrap_or(idx);
        let c = &self.block.conds[idx];
        let is_bm = self.is_bitmask();
        let is_lazy_cond = matches!(
            &c.target,
            BlockRef::External(id) if !self.ctx.external_blocks.contains_key(id)
        );
        let multi_bm_desc = match mode {
            CondPatchMode::Unified(desc_keys) if is_bm && desc_keys.len() >= 2 => Some(desc_keys),
            _ => None,
        };
        let lazy_multi_bm = multi_bm_desc.filter(|_| is_lazy_cond);
        self.ctx.imports.need("_cond");
        if let Some(dks) = lazy_multi_bm {
            let desc_mask = self.keys_mask(dks);
            let _ = write!(
                out,
                "{{const _wa=v.cd[{rt_ci}]?.up,_wh=_wa||_f?0:_m&{desc_mask};"
            );
        } else if multi_bm_desc.is_some() {
            let _ = write!(out, "{{const _wa=v.cd[{rt_ci}]?.up;");
        }
        self.emit_known_if_prefix(out, &c.cond.paths)?;
        let _ = write!(out, "_cond(h,v,{rt_ci},");
        let mut ec = self.expr_ctx(flags);
        emit_condition_expr(out, &c.cond, &mut ec)?;
        out.push(',');
        emit_block_target_expr(out, ci, &c.target, self.ctx.external_blocks);
        match mode {
            CondPatchMode::Toggle => out.push_str(",rk,fl?1:0,void 0,fl);"),
            CondPatchMode::Cascade => out.push_str(",rk,1,void 0,true);"),
            CondPatchMode::Unified(desc_keys) => {
                self.emit_cond_unified_tail(out, desc_keys, is_lazy_cond);
            }
        }
        if let Some(desc_keys) = multi_bm_desc {
            self.ctx.imports.need("_dc");
            out.push_str("if(_wa&&!_f){");
            for dk in desc_keys {
                let bit = self.key_bit(dk).unwrap_or(0);
                let _ = write!(out, "if(_m&{bit})_dc(h,v,{rt_ci},");
                push_js_string(out, dk);
                out.push_str(",rk,fl);");
            }
            out.push_str("}}");
        }
        Ok(())
    }

    fn emit_cond_unified_tail(&self, out: &mut String, desc_keys: &[String], is_lazy_cond: bool) {
        let is_bm = self.is_bitmask();
        let multi_bm = is_bm && desc_keys.len() >= 2;
        let lazy_multi_bm = multi_bm && is_lazy_cond;
        if lazy_multi_bm {
            out.push_str(",rk,(_f||fl||(_wh&(_wh-1)))?1:0,");
        } else {
            out.push_str(",rk,_f||fl?1:0,");
        }
        if lazy_multi_bm {
            out.push('(');
            for dk in desc_keys {
                let bit = self.key_bit(dk).unwrap_or(0);
                let _ = write!(out, "_wh==={bit}?");
                push_js_string(out, dk);
                out.push(':');
            }
            out.push_str("void 0)");
        } else if desc_keys.is_empty() || multi_bm {
            out.push_str("void 0");
        } else if is_bm {
            let dk = &desc_keys[0];
            if self.block.deps.len() == 1 {
                out.push_str("!_f?");
            } else {
                let bit = self.key_bit(dk).unwrap_or(0);
                let _ = write!(out, "(_m&{bit})?");
            }
            push_js_string(out, dk);
            out.push_str(":void 0");
        } else {
            out.push('(');
            for (i, dk) in desc_keys.iter().enumerate() {
                if i > 0 {
                    out.push_str("||");
                }
                out.push_str("k===");
                push_js_string(out, dk);
            }
            out.push_str(")?k:void 0");
        }
        out.push_str(",_f||fl);");
    }

    fn emit_patch_repeat_stmt(
        &mut self,
        out: &mut String,
        idx: usize,
        full_arg: RepeatFullArg,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let rep = &self.block.repeats[idx];
        let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
            CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
        })?;
        let is_leaf =
            matches!(rep.target, BlockRef::Local(bi) if self.ctx.analysis[bi].is_leaf_row);
        let helper = if is_leaf { "_forF" } else { "_forG" };
        self.ctx.imports.need(helper);

        self.emit_known_if_prefix(out, &[rep.collection])?;
        let _ = write!(out, "{helper}(h,v.rp[{idx}],");
        emit_path_expr(out, coll_path, self.scope, self.ctx.imports, flags);
        let full_str = match full_arg {
            RepeatFullArg::AlwaysTrue => "true",
            RepeatFullArg::Unified => "_f||fl",
        };
        let _ = write!(out, ",{full_str});");
        Ok(())
    }
}

fn depth0_scope_var(scope: &ScopeCtx) -> Option<&str> {
    match scope {
        ScopeCtx::Block {
            own_item_var: Some(v),
            ..
        } => Some(v.as_str()),
        ScopeCtx::Block { known_outer, .. } => known_outer
            .iter()
            .find(|(_, hops)| *hops == 0)
            .map(|(name, _)| name.as_str()),
        _ => None,
    }
}

fn slot_path_refs(block: &BlockMeta, canonical: usize) -> Vec<usize> {
    let tx_len = block.texts.len();
    let attr_end = tx_len + block.attrs.len();
    let cond_end = attr_end + block.conds.len();
    if canonical < tx_len {
        block.texts[canonical]
            .parts
            .iter()
            .filter_map(|p| match p {
                AttrPart::Path(r) => Some(*r),
                AttrPart::Static(_) => None,
            })
            .collect()
    } else if canonical < attr_end {
        match &block.attrs[canonical - tx_len].operand {
            AttrOperand::Path(r) => vec![*r],
            AttrOperand::Condition(c) => c.paths.clone(),
            AttrOperand::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    AttrPart::Path(r) => Some(*r),
                    AttrPart::Static(_) => None,
                })
                .collect(),
        }
    } else if canonical < cond_end {
        block.conds[canonical - attr_end].cond.paths.clone()
    } else if let Some(rep) = block.repeats.get(canonical - cond_end) {
        vec![rep.collection]
    } else {
        Vec::new()
    }
}

fn can_hoist_partial_group(
    block: &BlockMeta,
    paths: &[PathSpec],
    canonicals: impl IntoIterator<Item = usize>,
    root: &str,
) -> bool {
    let mut member_slots = 0usize;
    let mut total_slots = 0usize;
    for c in canonicals {
        total_slots += 1;
        let refs = slot_path_refs(block, c);
        let mut requires_root = false;
        let mut has_member = false;
        for r in refs {
            match paths.get(r) {
                Some(PathSpec::Single(s)) if s == root => requires_root = true,
                Some(PathSpec::Multi(segs)) if segs.first().map(String::as_str) == Some(root) => {
                    requires_root = true;
                    if segs.len() >= 2 && segs[1] != "length" {
                        has_member = true;
                    }
                }
                _ => {}
            }
        }
        if !requires_root {
            return false;
        }
        if has_member {
            member_slots += 1;
        }
    }
    total_slots >= 2 && member_slots >= 2
}

fn slot_requires_single_key(
    block: &BlockMeta,
    paths: &[PathSpec],
    canonical: usize,
    key: &str,
) -> bool {
    let matches_key = |idx: usize| matches!(paths.get(idx), Some(PathSpec::Single(s)) if s == key);
    let tx_len = block.texts.len();
    let attr_end = tx_len + block.attrs.len();
    let cond_end = attr_end + block.conds.len();
    if canonical < tx_len {
        block.texts[canonical]
            .parts
            .iter()
            .any(|p| matches!(p, AttrPart::Path(r) if matches_key(*r)))
    } else if canonical < attr_end {
        match &block.attrs[canonical - tx_len].operand {
            AttrOperand::Path(r) => matches_key(*r),
            AttrOperand::Condition(c) => c.paths.iter().any(|&r| matches_key(r)),
            AttrOperand::Parts(parts) => parts
                .iter()
                .any(|p| matches!(p, AttrPart::Path(r) if matches_key(*r))),
        }
    } else if canonical < cond_end {
        block.conds[canonical - attr_end]
            .cond
            .paths
            .iter()
            .any(|&r| matches_key(r))
    } else if let Some(rep) = block.repeats.get(canonical - cond_end) {
        matches_key(rep.collection)
    } else {
        false
    }
}

fn compute_text_marker_boundaries(block: &BlockMeta) -> Vec<i32> {
    let mut markers: HashMap<(usize, usize, usize), i32> = HashMap::new();
    for (i, c) in block.conds.iter().enumerate() {
        let val = i32::try_from(i + 1).unwrap_or(i32::MAX);
        markers.insert((c.slot.parent, c.slot.before, c.slot.order), val);
    }
    for (i, r) in block.repeats.iter().enumerate() {
        let val = -i32::try_from(i + 1).unwrap_or(i32::MAX);
        markers.insert((r.slot.parent, r.slot.before, r.slot.order), val);
    }
    let mut raw_idx = 0i32;
    for t in &block.texts {
        if t.raw {
            raw_idx += 1;
            markers.insert(
                (t.slot.parent, t.slot.before, t.slot.order),
                RAW_MARKER_BOUNDARY_BASE + raw_idx,
            );
        }
    }
    let mut out = vec![0i32; block.texts.len()];
    for (i, t) in block.texts.iter().enumerate() {
        if let Some(&m) = markers.get(&(t.slot.parent, t.slot.before, t.slot.order + 1)) {
            out[i] = m;
        }
    }
    out
}

fn emit_repeat_key_fn(
    ctx: &mut CompEmitCtx<'_>,
    rep: &crate::client::parse_meta::RepeatMeta,
) -> Result<String, CodegenError> {
    let Some(key_ref) = rep.key_path else {
        return Ok("0".to_owned());
    };
    let key_path =
        ctx.meta.paths.get(key_ref).ok_or_else(|| {
            CodegenError::InvalidProtocol("repeat key path out of bounds".to_owned())
        })?;
    if let PathSpec::Single(prop) = key_path {
        if !prop.is_empty() && prop != "length" {
            let mut body = String::with_capacity(prop.len() + 36);
            body.push_str("v=>v&&typeof v===\"object\"?");
            push_prop_access(&mut body, "v", prop);
            body.push_str(":void 0");
            return Ok(ctx.intern_key_fn(body));
        }
    }
    let full_key = match key_path {
        PathSpec::Single(s) if s.is_empty() => PathSpec::Single(rep.item_var.clone()),
        PathSpec::Single(s) => PathSpec::Multi(vec![rep.item_var.clone(), s.clone()]),
        PathSpec::Multi(segs) => {
            let mut full = Vec::with_capacity(1 + segs.len());
            full.push(rep.item_var.clone());
            full.extend(segs.iter().cloned());
            PathSpec::Multi(full)
        }
    };
    let leaf_scope = ScopeCtx::LeafRow {
        item_var: rep.item_var.clone(),
    };
    let mut expr = String::new();
    let mut flags = ExprFlags::default();
    emit_path_expr(&mut expr, &full_key, &leaf_scope, ctx.imports, &mut flags);
    let body = if flags.uses_tmp {
        format!("v=>{{let _a;return {expr};}}")
    } else {
        format!("v=>{expr}")
    };
    Ok(ctx.intern_key_fn(body))
}

fn emit_component_descriptor(
    out: &mut String,
    ctx: &mut CompEmitCtx<'_>,
    ssr_only_html: bool,
) -> Result<(), CodegenError> {
    let ci = ctx.ci;
    let meta = ctx.meta;
    let _ = write!(out, "const _c{ci}={{r:_b{ci}_r");

    match &meta.shadow {
        ShadowDomConfig::None => {}
        ShadowDomConfig::Open => out.push_str(",sd:1"),
        ShadowDomConfig::Init(val) => {
            let encoded = serde_json::to_string(val)
                .map_err(|e| CodegenError::Serialization(e.to_string()))?;
            out.push_str(",sd:");
            out.push_str(&encoded);
        }
    }

    if !meta.template_roots.is_empty() {
        out.push_str(",tr:[");
        for (i, r) in meta.template_roots.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, r);
        }
        out.push(']');
    }
    if let Some(ta) = &meta.template_attrs {
        out.push_str(",ta:[");
        for (i, a) in ta.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, a);
        }
        out.push(']');
    }
    match &meta.descendant_state {
        crate::client::parse_meta::DescendantState::None => {}
        crate::client::parse_meta::DescendantState::All => out.push_str(",ds:1"),
        crate::client::parse_meta::DescendantState::Keys(keys) => {
            out.push_str(",ds:[");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(out, k);
            }
            out.push(']');
        }
    }
    if meta.static_host {
        out.push_str(",th:1");
    }
    if ssr_only_html {
        out.push_str(",se:1");
    }
    if meta.root.has_form_controls {
        ctx.imports.need("_fh");
        out.push_str(",fc:_fh");
    }
    if !meta.root.conds.is_empty() || !meta.root.repeats.is_empty() {
        out.push_str(",st:1");
    }
    if !meta.root.has_inner_bindings() && meta.root_events.is_empty() {
        out.push_str(",nb:1");
    }
    if html_contains_link_tag(&meta.root.html)
        || meta.blocks.iter().any(|b| html_contains_link_tag(&b.html))
    {
        out.push_str(",hl:1");
    }
    if let Some(wp) = meta.work_policy {
        let _ = write!(out, ",wp:{wp}");
    }
    let has_lazy_cond = std::iter::once(&meta.root)
        .chain(meta.blocks.iter())
        .any(|b| {
            b.conds.iter().any(|c| {
                matches!(&c.target, BlockRef::External(id) if !ctx.external_blocks.contains_key(id))
            })
        });
    if has_lazy_cond {
        out.push_str(",lo:1");
    }
    if let Some(rdk) = compute_root_dirty_keys(meta) {
        if rdk.can_reuse_tr {
            out.push_str(",dk:1");
        } else {
            out.push_str(",dk:[");
            for (i, k) in rdk.keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(out, k);
            }
            out.push(']');
        }
        if rdk.has_dg {
            out.push_str(",dg:[");
            for (i, gid) in rdk.groups.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{gid}");
            }
            out.push(']');
        }
        if ctx.root_key_bits.is_some() {
            out.push_str(",bm:1");
        }
    }

    // List all static HTML boxes owned by this component so `registerAotTemplates`
    // freezes and registers every box up front under the `'webui'` Trusted Types policy.
    out.push_str(",bs:[_h");
    let _ = write!(out, "{ci}_r");
    for (bi, analysis) in ctx.analysis.iter().enumerate() {
        if analysis.elided_by_fusion {
            continue;
        }
        if analysis.is_leaf_row {
            let _ = write!(out, ",_lh{ci}_{bi}");
        }
        if !analysis.leaf_only {
            let _ = write!(out, ",_h{ci}_{bi}");
        }
    }
    out.push(']');

    out.push_str("};\n");
    Ok(())
}

fn html_contains_link_tag(html: &str) -> bool {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i + 5 <= len {
        if bytes[i] == b'<'
            && bytes[i + 1].eq_ignore_ascii_case(&b'l')
            && bytes[i + 2].eq_ignore_ascii_case(&b'i')
            && bytes[i + 3].eq_ignore_ascii_case(&b'n')
            && bytes[i + 4].eq_ignore_ascii_case(&b'k')
            && (i + 5 == len
                || bytes[i + 5].is_ascii_whitespace()
                || bytes[i + 5] == b'/'
                || bytes[i + 5] == b'>')
        {
            return true;
        }
        i += 1;
    }
    false
}
