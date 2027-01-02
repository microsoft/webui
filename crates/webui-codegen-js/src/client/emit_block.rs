// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Per-component and per-block monomorphic ES module emitter for AOT client JS.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use crate::client::emit_leaf::{emit_leaf_row_block, LeafRowSpec};
use crate::client::expr::{
    emit_condition_expr, emit_event_arg_expr, emit_html_box, emit_parts_expr, emit_path_expr,
    emit_path_spec_literal, emit_paths_known_guard_skip, ExprCtx, ExprFlags, HoistedGuard,
    RuntimeImports, ScopeCtx, ScopeLookup,
};
use crate::client::html_compact::{
    compact_client_html_in_ns, element_child_namespaces, HtmlStartNs,
};
use crate::client::layout::{
    can_unroll_mount_html, html_may_have_custom_elements, scan_custom_element_ordinals,
    scan_empty_elements, LayoutTree,
};
use crate::client::parse_meta::{
    AttrBindingMeta, AttrOperand, AttrPart, BlockMeta, BlockRef, ComponentMeta, EventArg,
    EventBindingMeta, PathSpec, PlanAtom, PlannedCond, RepeatMeta, RootEventMeta, ShadowDomConfig,
    TemplateSlot, TextRunMeta, VirtualPlanMeta,
};
use crate::js_str::{push_js_html_string, push_js_string, push_prop_access};
use crate::CodegenError;

const RAW_MARKER_BOUNDARY_BASE: i32 = 0x4000_0000;
/// Cap unrolled `firstElementChild`/`nextElementSibling` chains to keep large
/// template blocks compact in JS source and V8 parse/bytecode heap.
const UNROLL_WALK_LIMIT: usize = 8;
/// Minimum simple single-root bindings before emitting a `_pb` table in bitmask mode
/// (<= 3 stays inline in bitmask roots for peak hot-path speed).
const MIN_BM_PATCH_TABLE_LEN: usize = 3;
/// Minimum simple bindings before emitting a compact `_pb` (non-bitmask) or `_po` table.
const MIN_COMPACT_PATCH_TABLE_LEN: usize = 2;
/// Minimum event listeners in a block before emitting a batch `_evs(...)` table.
const MIN_EVENT_TABLE_LEN: usize = 4;
/// Minimum simple boolean conditionals on a hoisted object (outside `<for>` loop scopes)
/// before emitting a `_pc` table (keeps short & repeated hot paths inline/monomorphic).
const MIN_PC_TABLE_LEN: usize = 5;

/// Module-level interned pools for identical event dispatchers (`_ea*`) and
/// repeat key extractors (`_k*`), deduplicated across all components in a module,
/// plus module-wide count of blocks carrying `w-ref` bindings (to keep `_wr` out
/// of tiny single-ref startup bundles).
#[derive(Default)]
pub(crate) struct SharedFnPools {
    event_dispatchers: Vec<String>,
    event_dispatcher_map: HashMap<String, usize>,
    key_fns: Vec<String>,
    key_fn_map: HashMap<String, usize>,
    pub(crate) ref_block_count: usize,
}

impl SharedFnPools {
    pub(crate) fn add_ref_blocks(&mut self, meta: &ComponentMeta) {
        self.ref_block_count += std::iter::once(&meta.root)
            .chain(meta.blocks.iter())
            .filter(|b| !b.refs.is_empty())
            .count();
    }
    pub(crate) fn intern_event_dispatcher(&mut self, body: String) -> String {
        if let Some(&idx) = self.event_dispatcher_map.get(&body) {
            return format!("_ea{idx}");
        }
        let idx = self.event_dispatchers.len();
        self.event_dispatcher_map.insert(body.clone(), idx);
        let name = format!("_ea{idx}");
        self.event_dispatchers
            .push(format!("const {name}={body};\n"));
        name
    }

    pub(crate) fn intern_key_fn(&mut self, body: String) -> String {
        if let Some(&idx) = self.key_fn_map.get(&body) {
            return format!("_k{idx}");
        }
        let idx = self.key_fns.len();
        self.key_fn_map.insert(body.clone(), idx);
        let name = format!("_k{idx}");
        self.key_fns.push(format!("const {name}={body};\n"));
        name
    }

    pub(crate) fn emit_decls(&self, out: &mut String) {
        for disp in &self.event_dispatchers {
            out.push_str(disp);
        }
        for kf in &self.key_fns {
            out.push_str(kf);
        }
    }
}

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
    /// Statically inferred HTML/SVG/MathML insertion namespace for this block.
    start_ns: HtmlStartNs,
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
        || !child.i18n_inits.is_empty()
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
    root_start_ns: HtmlStartNs,
    i18n_scope: Option<String>,
    analysis: Vec<BlockAnalysis>,
    external_blocks: &'a HashMap<String, String>,
    owner_blocks: Option<&'a [BlockMeta]>,
    empty_global_externals: &'a HashSet<String>,
    global_externals: &'a HashSet<String>,
    imports: &'a mut RuntimeImports,
    pools: &'a mut SharedFnPools,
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

fn root_attrs_target_custom_element(root: &BlockMeta) -> bool {
    if root.attr_groups.is_empty() || !html_may_have_custom_elements(&root.html) {
        return false;
    }
    let Some(is_ce) = scan_custom_element_ordinals(&root.html, &root.layout) else {
        return true;
    };
    root.attr_groups
        .iter()
        .any(|g| g.target == 0 || is_ce.get(g.target).copied().unwrap_or(true))
}

fn build_root_key_bits(meta: &ComponentMeta) -> Option<HashMap<String, u32>> {
    // Components with raw HTML (`{{{...}}}`, which can throw under Trusted Types),
    // complex `:prop` child flushes (`kind == 1`), or dynamic attributes targeting a
    // custom element in their root template rely on write-order per-key isolation
    // across throws and mid-batch disconnects.
    if meta.root.has_raw_text()
        || meta.root.attrs.iter().any(|a| a.kind == 1)
        || root_attrs_target_custom_element(&meta.root)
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
        self.pools.intern_event_dispatcher(body)
    }

    fn intern_key_fn(&mut self, body: String) -> String {
        self.pools.intern_key_fn(body)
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

/// Inputs for emitting one standalone lazy `<if lazy>` body descriptor.
pub(crate) struct LazyFragmentEmitSpec<'a> {
    pub(crate) meta: &'a ComponentMeta,
    pub(crate) root_start_ns: HtmlStartNs,
    pub(crate) external_blocks: &'a HashMap<String, String>,
    pub(crate) owner_blocks: Option<&'a [BlockMeta]>,
    pub(crate) empty_global_externals: &'a HashSet<String>,
    pub(crate) global_externals: &'a HashSet<String>,
}

fn push_global_child_ref(
    target: &BlockRef,
    stack: &mut Vec<(bool, usize)>,
    visited_local: &mut [bool],
    visited_owner: &mut [bool],
    global_externals: &HashSet<String>,
) -> bool {
    match target {
        BlockRef::Local(bi) => {
            if let Some(seen) = visited_local.get_mut(*bi) {
                if !*seen {
                    *seen = true;
                    stack.push((false, *bi));
                }
            }
            false
        }
        BlockRef::Owner(bi) => {
            if let Some(seen) = visited_owner.get_mut(*bi) {
                if !*seen {
                    *seen = true;
                    stack.push((true, *bi));
                }
            }
            false
        }
        BlockRef::External(id) => global_externals.contains(id.as_str()),
    }
}

/// Iteratively checks whether `root` or any reachable descendant conditional/repeat block
/// binds a `@window:*` or `@document:*` global listener.
pub(crate) fn block_tree_has_global_events(
    root: &BlockMeta,
    local_blocks: &[BlockMeta],
    owner_blocks: Option<&[BlockMeta]>,
    global_externals: &HashSet<String>,
) -> bool {
    if root.has_global_events() {
        return true;
    }
    let mut stack: Vec<(bool, usize)> = Vec::new();
    let mut visited_local = vec![false; local_blocks.len()];
    let mut visited_owner = vec![false; owner_blocks.map_or(0, <[BlockMeta]>::len)];
    let mut cur = Some(root);
    while let Some(block) = cur {
        if block.has_global_events() {
            return true;
        }
        let child_targets = block
            .conds
            .iter()
            .map(|c| &c.target)
            .chain(block.repeats.iter().map(|r| &r.target));
        for target in child_targets {
            if push_global_child_ref(
                target,
                &mut stack,
                &mut visited_local,
                &mut visited_owner,
                global_externals,
            ) {
                return true;
            }
        }
        cur = stack.pop().and_then(|(is_owner, bi)| {
            if is_owner {
                owner_blocks.and_then(|bs| bs.get(bi))
            } else {
                local_blocks.get(bi)
            }
        });
    }
    false
}

/// Emit a standalone lazy `<if lazy>` body descriptor (`const _b0_r = ...;`
/// and optional `const _lbs = [...];`) compiled from a `ClientFragmentData.template_json`.
/// Returns `true` when `_lbs` was emitted (non-empty child HTML boxes).
pub(crate) fn emit_lazy_fragment(
    out: &mut String,
    spec: &LazyFragmentEmitSpec<'_>,
    pools: &mut SharedFnPools,
    imports: &mut RuntimeImports,
) -> Result<bool, CodegenError> {
    let meta = spec.meta;
    let root_start_ns = spec.root_start_ns;
    let empty_exports = BTreeSet::new();
    let analysis = analyze_blocks(meta, &empty_exports, true, root_start_ns);
    let emit_order = compute_block_emit_order(meta);
    let i18n_scope = (!meta.i18n.id.is_empty()).then(|| "_ilz".to_owned());
    let mut ctx = CompEmitCtx {
        ci: 0,
        meta,
        ssr_only_html: false,
        is_lazy: true,
        root_start_ns,
        i18n_scope,
        analysis,
        external_blocks: spec.external_blocks,
        owner_blocks: spec.owner_blocks,
        empty_global_externals: spec.empty_global_externals,
        global_externals: spec.global_externals,
        imports,
        pools,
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
                    i18n_scope: ctx.i18n_scope.as_deref(),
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
    emit_general_block_with_suffix(
        &mut body,
        &mut ctx,
        ("r", false, None, root_start_ns),
        &meta.root,
        &lazy_scope,
    )?;

    emit_message_scope(out, &mut ctx);
    out.push_str(&body);
    let mut boxes: Vec<String> = Vec::new();
    for (bi, analysis) in ctx.analysis.iter().enumerate() {
        if analysis.elided_by_fusion {
            continue;
        }
        if analysis.is_leaf_row {
            boxes.push(format!("_lh0_{bi}"));
        } else if !meta.blocks[bi].html.is_empty() || meta.blocks[bi].has_raw_text() {
            boxes.push(format!("_b0_{bi}.h"));
        }
    }
    if !boxes.is_empty() {
        out.push_str("const _lbs=[");
        for (i, b) in boxes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(b);
        }
        out.push_str("];\n");
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Parameters for emitting a single compiled component with a caller-chosen index prefix `ci`.
pub(crate) struct ComponentEmitSpec<'a> {
    pub(crate) ci: usize,
    pub(crate) meta: &'a ComponentMeta,
    pub(crate) ssr_only_html: bool,
    pub(crate) exported_blocks: &'a BTreeSet<usize>,
    pub(crate) empty_global_externals: &'a HashSet<String>,
    pub(crate) global_externals: &'a HashSet<String>,
}

/// Emit all helper functions, block descriptors, and the top-level component
/// descriptor `const _c0 = { ... };` for a standalone component module.
#[cfg(test)]
pub(crate) fn emit_component(
    out: &mut String,
    meta: &ComponentMeta,
    ssr_only_html: bool,
    exported_blocks: &BTreeSet<usize>,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    let empty_global_externals = HashSet::new();
    let global_externals = HashSet::new();
    let mut pools = SharedFnPools::default();
    pools.add_ref_blocks(meta);
    let mut body = String::with_capacity(2048);
    emit_component_indexed(
        &mut body,
        &ComponentEmitSpec {
            ci: 0,
            meta,
            ssr_only_html,
            exported_blocks,
            empty_global_externals: &empty_global_externals,
            global_externals: &global_externals,
        },
        &mut pools,
        imports,
    )?;
    pools.emit_decls(out);
    out.push_str(&body);
    Ok(())
}

/// Emit all helper functions, block descriptors, and `const _c{ci} = { ... };`
/// using the caller-specified component index `ci` so multiple single-owner
/// components can be safely inlined into one module without symbol collisions.
pub(crate) fn emit_component_indexed(
    out: &mut String,
    spec: &ComponentEmitSpec<'_>,
    pools: &mut SharedFnPools,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    let empty_externals = HashMap::new();
    let analysis = analyze_blocks(spec.meta, spec.exported_blocks, false, HtmlStartNs::Html);
    let emit_order = compute_block_emit_order(spec.meta);
    let root_key_bits = build_root_key_bits(spec.meta);
    let i18n_scope = (!spec.meta.i18n.id.is_empty()).then(|| format!("_i{}", spec.ci));
    let mut ctx = CompEmitCtx {
        ci: spec.ci,
        meta: spec.meta,
        ssr_only_html: spec.ssr_only_html,
        is_lazy: false,
        root_start_ns: HtmlStartNs::Html,
        i18n_scope,
        analysis,
        external_blocks: &empty_externals,
        owner_blocks: None,
        empty_global_externals: spec.empty_global_externals,
        global_externals: spec.global_externals,
        imports,
        pools,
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
                    i18n_scope: ctx.i18n_scope.as_deref(),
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

    emit_message_scope(out, &mut ctx);
    out.push_str(&body);

    // Emit component descriptor `_c{ci}`.
    emit_component_descriptor(out, &mut ctx, spec.ssr_only_html)?;
    Ok(())
}

pub(crate) fn merge_start_ns(slot: &mut Option<HtmlStartNs>, incoming: HtmlStartNs) -> bool {
    match *slot {
        None => {
            *slot = Some(incoming);
            true
        }
        Some(cur) if cur == incoming || cur == HtmlStartNs::Ambiguous => false,
        Some(_) => {
            *slot = Some(HtmlStartNs::Ambiguous);
            true
        }
    }
}

fn block_element_child_ns(block: &BlockMeta, start_ns: HtmlStartNs) -> Option<Vec<HtmlStartNs>> {
    if start_ns == HtmlStartNs::Html && !html_has_foreign_container(&block.html) {
        return None;
    }
    let Some(mut ns) = element_child_namespaces(&block.html, start_ns) else {
        return Some(vec![HtmlStartNs::Ambiguous]);
    };
    if !block.layout.is_empty() && ns.len() != block.layout.len() {
        return Some(vec![HtmlStartNs::Ambiguous]);
    }
    // Any dynamic `encoding` attribute (e.g. `<annotation-xml encoding="{{enc}}">`)
    // makes its children's insertion namespace runtime-dependent.
    for g in &block.attr_groups {
        let has_dyn_encoding = (0..g.count).any(|j| {
            block
                .attrs
                .get(g.start + j)
                .is_some_and(|a| a.name.eq_ignore_ascii_case("encoding"))
        });
        if has_dyn_encoding {
            if let Some(cell) = ns.get_mut(g.target) {
                *cell = HtmlStartNs::Ambiguous;
            }
        }
    }
    Some(ns)
}

fn lookup_slot_child_ns(elem_ns: Option<&[HtmlStartNs]>, parent: usize) -> HtmlStartNs {
    match elem_ns {
        None => HtmlStartNs::Html,
        Some(v) => v.get(parent).copied().unwrap_or(HtmlStartNs::Ambiguous),
    }
}

/// Record the insertion namespace of every `BlockRef::External(id)` reachable from
/// `meta` starting in `root_start_ns`.
pub(crate) fn collect_external_block_namespaces(
    meta: &ComponentMeta,
    root_start_ns: HtmlStartNs,
    out: &mut HashMap<String, Option<HtmlStartNs>>,
) -> bool {
    let empty_exports = BTreeSet::new();
    let analysis = analyze_blocks(meta, &empty_exports, false, root_start_ns);
    let mut changed = false;
    let sections = std::iter::once((&meta.root, root_start_ns)).chain(
        meta.blocks
            .iter()
            .enumerate()
            .map(|(bi, b)| (b, analysis[bi].start_ns)),
    );
    for (block, start_ns) in sections {
        let elem_ns = block_element_child_ns(block, start_ns);
        for c in &block.conds {
            if let BlockRef::External(id) = &c.target {
                let child_ns = lookup_slot_child_ns(elem_ns.as_deref(), c.slot.parent);
                if merge_start_ns(out.entry(id.clone()).or_insert(None), child_ns) {
                    changed = true;
                }
            }
        }
        for r in &block.repeats {
            if let BlockRef::External(id) = &r.target {
                let child_ns = lookup_slot_child_ns(elem_ns.as_deref(), r.slot.parent);
                if merge_start_ns(out.entry(id.clone()).or_insert(None), child_ns) {
                    changed = true;
                }
            }
        }
    }
    changed
}

/// Iteratively analyze lexical scopes, foreign insertion namespaces, and leaf-row eligibility
/// for all blocks in a component using an O(V + E) monotone lattice.
fn analyze_blocks(
    meta: &ComponentMeta,
    exported_blocks: &BTreeSet<usize>,
    is_lazy_root: bool,
    root_start_ns: HtmlStartNs,
) -> Vec<BlockAnalysis> {
    let count = meta.blocks.len();
    let mut used_by_cond = vec![false; count];
    let mut used_in_foreign = vec![false; count];
    let mut block_ns: Vec<Option<HtmlStartNs>> = vec![None; count];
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
        let (block, cur_body_chain, cur_ns, parent_foreign) = match sec {
            None => (
                &meta.root,
                (!is_lazy_root).then(Vec::new),
                root_start_ns,
                root_start_ns != HtmlStartNs::Html,
            ),
            Some(bi) => {
                in_queue[bi] = false;
                (
                    &meta.blocks[bi],
                    body_chains[bi].clone().flatten(),
                    block_ns[bi].unwrap_or(HtmlStartNs::Html),
                    used_in_foreign[bi],
                )
            }
        };
        let section_foreign = parent_foreign || html_has_foreign_container(&block.html);
        let elem_ns = block_element_child_ns(block, cur_ns);

        for c in &block.conds {
            let BlockRef::Local(bi) = c.target else {
                continue;
            };
            if bi >= count {
                continue;
            }
            used_by_cond[bi] = true;
            let mut changed = false;
            let child_ns = lookup_slot_child_ns(elem_ns.as_deref(), c.slot.parent);
            if merge_start_ns(&mut block_ns[bi], child_ns) {
                changed = true;
            }
            if (section_foreign || child_ns != HtmlStartNs::Html) && !used_in_foreign[bi] {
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
            let child_ns = lookup_slot_child_ns(elem_ns.as_deref(), r.slot.parent);
            if merge_start_ns(&mut block_ns[bi], child_ns) {
                changed = true;
            }
            if (section_foreign || child_ns != HtmlStartNs::Html) && !used_in_foreign[bi] {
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

        let start_ns = if exported_blocks.contains(&bi) && block_ns[bi].is_none() {
            HtmlStartNs::Ambiguous
        } else {
            block_ns[bi].unwrap_or(HtmlStartNs::Html)
        };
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
            start_ns,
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
    Partial {
        root: String,
        obj_var: &'static str,
    },
    SubPartial {
        root: String,
        sub: String,
        obj_var: &'static str,
        u_var: &'static str,
    },
}

impl ActiveHoist {
    fn as_guard(&self) -> HoistedGuard<'_> {
        match self {
            Self::Single(r) => HoistedGuard::Single(r.as_str()),
            Self::Partial { root, obj_var } => HoistedGuard::Partial {
                root: root.as_str(),
                obj_var,
            },
            Self::SubPartial {
                root,
                sub,
                obj_var,
                u_var,
            } => HoistedGuard::SubPartial {
                root: root.as_str(),
                sub: sub.as_str(),
                obj_var,
                u_var,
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
    order_meta: Option<SlotOrderMeta<'b>>,
}

impl<'a, 'b> SectionEmit<'a, 'b> {
    fn expr_ctx<'c>(&'c mut self, flags: &'c mut ExprFlags) -> ExprCtx<'c> {
        ExprCtx {
            paths: &self.ctx.meta.paths,
            scope: self.scope,
            i18n_scope: self.ctx.i18n_scope.as_deref(),
            imports: self.ctx.imports,
            flags,
        }
    }

    fn emit_unrolled_walk(&self, out: &mut String, tree: &LayoutTree, closure: &[usize]) {
        for &idx in closure {
            let prev = tree.prev_sib_of[idx];
            let parent = tree.parent_of[idx];
            if prev > 0 {
                let _ = writeln!(out, "  const _e{idx}=_e{prev}?.nextElementSibling;");
            } else if parent == 0 {
                let _ = writeln!(out, "  const _e{idx}=_r.firstElementChild;");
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
    let reuse_leaf_bi = block_idx.filter(|&bi| ctx.analysis[bi].is_leaf_row);
    let start_ns = match block_idx {
        None => ctx.root_start_ns,
        Some(bi) => ctx.analysis[bi].start_ns,
    };
    emit_general_block_with_suffix(
        out,
        ctx,
        (&suffix, block_idx.is_none(), reuse_leaf_bi, start_ns),
        block,
        scope,
    )
}

fn emit_message_scope(out: &mut String, ctx: &mut CompEmitCtx<'_>) {
    if let Some(ref scope_var) = ctx.i18n_scope {
        ctx.imports.need("_is");
        let _ = write!(out, "const {scope_var}=_is(");
        push_js_string(out, &ctx.meta.i18n.id);
        out.push_str(");\n");
    }
}

fn emit_block_html_arg(
    out: &mut String,
    ctx: &mut CompEmitCtx<'_>,
    block: &BlockMeta,
    html_cfg: (bool, HtmlStartNs),
    reuse_leaf_bi: Option<usize>,
) -> Result<(), CodegenError> {
    let (ssr_only_html, start_ns) = html_cfg;
    if let Some(bi) = reuse_leaf_bi {
        let _ = write!(out, "_lh{}_{bi}", ctx.ci);
        return Ok(());
    }
    if ssr_only_html || block.html.is_empty() {
        out.push('0');
        return Ok(());
    }
    let compacted = compact_client_html_in_ns(&block.html, start_ns);
    if !block.i18n_inits.is_empty() {
        return emit_html_box(
            out,
            &compacted,
            &block.i18n_inits,
            ctx.i18n_scope.as_deref(),
            ctx.imports,
        );
    }
    push_js_html_string(out, &compacted);
    Ok(())
}

fn emit_general_block_with_suffix<'b>(
    out: &mut String,
    ctx: &mut CompEmitCtx<'b>,
    target: (&str, bool, Option<usize>, HtmlStartNs),
    block: &'b BlockMeta,
    scope: &ScopeCtx,
) -> Result<(), CodegenError> {
    let (suffix, is_root, reuse_leaf_bi, start_ns) = target;
    let ci = ctx.ci;
    let ssr_only_html = is_root && ctx.ssr_only_html;
    let root_events = if is_root {
        ctx.meta.root_events.as_slice()
    } else {
        &[]
    };

    // 100%-static blocks (both non-root and root) reuse the shared `_stb` runtime factory
    // directly with raw HTML string/0 instead of emitting `_h*` holders or 3 per-block closures.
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
        let _ = write!(out, "const _b{ci}_{suffix}=_stb(");
        emit_block_html_arg(out, ctx, block, (false, start_ns), reuse_leaf_bi)?;
        if stb_flags != 0 {
            let _ = writeln!(out, ",{stb_flags});");
        } else {
            out.push_str(");\n");
        }
        return Ok(());
    }

    let needed = collect_needed_elements(block);
    let (attr_slots, unique_attr_targets) = build_attr_slots(block);
    let wire_needs_elements = block.has_dom_bindings() && !needed.is_empty();
    let use_data_block = !block.has_raw_text();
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
            order_meta: None,
        };
        let has_patch = !block.texts.is_empty()
            || !block.attrs.is_empty()
            || !block.conds.is_empty()
            || !block.repeats.is_empty();
        if has_patch {
            se.emit_patch(out)?;
        }
        return se.emit_data_block(out, (ssr_only_html, start_ns), has_patch, reuse_leaf_bi);
    }

    // Emit static template HTML object (only for non-`_db` raw-HTML / virtual-<for> blocks).
    let _ = write!(out, "const _h{ci}_{suffix}=");
    if ssr_only_html {
        out.push_str("{h:\"\"}");
    } else {
        let compacted = compact_client_html_in_ns(&block.html, start_ns);
        emit_html_box(
            out,
            &compacted,
            &block.i18n_inits,
            ctx.i18n_scope.as_deref(),
            ctx.imports,
        )?;
    }
    out.push_str(";\n");

    let wire_count: usize = block
        .events
        .iter()
        .map(|eg| eg.bindings.len())
        .sum::<usize>()
        + root_events.len()
        + block.refs.len();
    let shared_work = wire_count + unique_attr_targets.len();
    let share_wire = !ssr_only_html && (wire_count >= 2 || shared_work >= 3);

    if block.has_dom_bindings() {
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
        order_meta: None,
    };

    if se.share_wire {
        se.emit_shared_wire_fn(out);
    }
    if !ssr_only_html {
        se.emit_mount(out)?;
    }
    se.emit_hydrate(out)?;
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
            if let Ok(idx) = usize::try_from(b.target) {
                if idx > 0 {
                    set.insert(idx);
                }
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
    Toggle(&'a str),
    Cascade,
    Unified(&'a [String], Option<&'a str>),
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

#[derive(Clone, Copy)]
struct UnifiedMemberCtx<'a> {
    cond_desc_keys: &'a [Vec<String>],
    sole_key: Option<&'a str>,
}

struct MemberSeqCfg<'a> {
    partial: Option<(&'a str, &'static str)>,
    unified: Option<UnifiedMemberCtx<'a>>,
    indent: &'a str,
    po_counter: &'a mut usize,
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

fn is_js_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Deterministic, zero-regex scanner returning byte offsets of true JS identifier
/// references to `ident` in `src` (skipping string literals, member properties after `.`,
/// and object literal keys before `:`).
fn find_js_ident_positions(src: &str, ident: &str) -> Vec<usize> {
    let bytes = src.as_bytes();
    let pat = ident.as_bytes();
    let n = bytes.len();
    let m = pat.len();
    let mut hits = Vec::new();
    if m == 0 || m > n {
        return hits;
    }
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if i + m <= n && &bytes[i..i + m] == pat {
            let prev_ok = i == 0 || (!is_js_ident_byte(bytes[i - 1]) && bytes[i - 1] != b'.');
            let next_ok = i + m == n || (!is_js_ident_byte(bytes[i + m]) && bytes[i + m] != b':');
            if prev_ok && next_ok {
                hits.push(i);
                i += m;
                continue;
            }
        }
        i += 1;
    }
    hits
}

fn plan_atoms_eq(a: &PlanAtom, b: &PlanAtom) -> bool {
    match (a, b) {
        (PlanAtom::Int(x), PlanAtom::Int(y)) => x == y,
        (PlanAtom::Uint(x), PlanAtom::Uint(y)) => x == y,
        (PlanAtom::Float(x), PlanAtom::Float(y)) => x.to_bits() == y.to_bits(),
        (PlanAtom::Str(x), PlanAtom::Str(y)) => x == y,
        (PlanAtom::Bool(x), PlanAtom::Bool(y)) => x == y,
        _ => false,
    }
}

fn plan_atom_i64(a: &PlanAtom) -> Option<i64> {
    match a {
        PlanAtom::Int(n) => Some(*n),
        _ => None,
    }
}

fn plan_path_ref(paths: &[usize], atom: &PlanAtom) -> Option<usize> {
    let slot = usize::try_from(plan_atom_i64(atom)?).ok()?;
    paths.get(slot).copied()
}

fn cond_test_eq(
    a_paths: &[usize],
    a_slice: &[PlanAtom],
    b_paths: &[usize],
    b_slice: &[PlanAtom],
) -> bool {
    let (Some(op_a), Some(op_b)) = (plan_atom_i64(&a_slice[0]), plan_atom_i64(&b_slice[0])) else {
        return false;
    };
    if op_a != op_b {
        return false;
    }
    if op_a == 7 {
        return plan_atoms_eq(&a_slice[2], &b_slice[2]);
    }
    if plan_path_ref(a_paths, &a_slice[1]) != plan_path_ref(b_paths, &b_slice[1]) {
        return false;
    }
    if (op_a & 8) != 0 {
        plan_path_ref(a_paths, &a_slice[2]) == plan_path_ref(b_paths, &b_slice[2])
    } else {
        plan_atoms_eq(&a_slice[2], &b_slice[2])
    }
}

fn cond_test_opposite_eq(
    a_paths: &[usize],
    a_slice: &[PlanAtom],
    b_paths: &[usize],
    b_slice: &[PlanAtom],
) -> bool {
    let (Some(op_a), Some(op_b)) = (plan_atom_i64(&a_slice[0]), plan_atom_i64(&b_slice[0])) else {
        return false;
    };
    if op_a == 7 && op_b == 7 {
        return matches!(
            (&a_slice[2], &b_slice[2]),
            (PlanAtom::Bool(x), PlanAtom::Bool(y)) if x != y
        );
    }
    if (op_a & 8) != (op_b & 8) || !matches!((op_a & 7, op_b & 7), (3, 4) | (4, 3)) {
        return false;
    }
    if plan_path_ref(a_paths, &a_slice[1]) != plan_path_ref(b_paths, &b_slice[1]) {
        return false;
    }
    if (op_a & 8) != 0 {
        plan_path_ref(a_paths, &a_slice[2]) == plan_path_ref(b_paths, &b_slice[2])
    } else {
        plan_atoms_eq(&a_slice[2], &b_slice[2])
    }
}

fn swap_terminal(t: i64) -> i64 {
    match t {
        -2 => -1,
        -1 => -2,
        other => other,
    }
}

fn dag_plans_complementary(a: &PlannedCond, b: &PlannedCond) -> bool {
    for off in (0..a.plan.len()).step_by(5) {
        let (Some(ya), Some(na), Some(yb), Some(nb)) = (
            plan_atom_i64(&a.plan[off + 3]),
            plan_atom_i64(&a.plan[off + 4]),
            plan_atom_i64(&b.plan[off + 3]),
            plan_atom_i64(&b.plan[off + 4]),
        ) else {
            return false;
        };
        let a_s = &a.plan[off..off + 3];
        let b_s = &b.plan[off..off + 3];
        let same_test = cond_test_eq(&a.paths, a_s, &b.paths, b_s)
            && yb == swap_terminal(ya)
            && nb == swap_terminal(na);
        let flipped_test = cond_test_opposite_eq(&a.paths, a_s, &b.paths, b_s)
            && yb == swap_terminal(na)
            && nb == swap_terminal(ya);
        if !same_test && !flipped_test {
            return false;
        }
    }
    true
}

/// True when `b` is the exact JS-sound boolean complement (`!a`) for every possible value
/// (including `NaN`, `null`, `undefined`, and De Morgan compound plans).
fn are_complementary_conds(a: &PlannedCond, b: &PlannedCond) -> bool {
    if a.paths.len() != b.paths.len() || !a.paths.iter().all(|p| b.paths.contains(p)) {
        return false;
    }
    match (a.plan.len(), b.plan.len()) {
        (1, 1) => matches!(
            (plan_atom_i64(&a.plan[0]), plan_atom_i64(&b.plan[0])),
            (Some(0), Some(1)) | (Some(1), Some(0))
        ),
        (3, 3) => cond_test_opposite_eq(&a.paths, &a.plan, &b.paths, &b.plan),
        (3, 5) => {
            cond_test_eq(&a.paths, &a.plan, &b.paths, &b.plan[..3])
                && plan_atom_i64(&b.plan[3]) == Some(-1)
                && plan_atom_i64(&b.plan[4]) == Some(-2)
        }
        (5, 3) => {
            cond_test_eq(&b.paths, &b.plan, &a.paths, &a.plan[..3])
                && plan_atom_i64(&a.plan[3]) == Some(-1)
                && plan_atom_i64(&a.plan[4]) == Some(-2)
        }
        (la, lb) if la == lb && la >= 5 && la.is_multiple_of(5) => dag_plans_complementary(a, b),
        _ => false,
    }
}

struct GuardedStmt {
    guard: Option<String>,
    action: String,
    hs_barrier: bool,
}

fn flush_guarded_stmts(out: &mut String, indent: &str, buf: &mut Vec<GuardedStmt>) {
    let mut i = 0usize;
    while i < buf.len() {
        let Some(ref g) = buf[i].guard else {
            out.push_str(indent);
            out.push_str(&buf[i].action);
            out.push('\n');
            i += 1;
            continue;
        };
        let is_local_guard = !g.contains("_hs(");
        let mut end = i + 1;
        if is_local_guard || !buf[i].hs_barrier {
            while end < buf.len() && buf[end].guard.as_deref() == Some(g.as_str()) {
                let stop_after = !is_local_guard && buf[end].hs_barrier;
                end += 1;
                if stop_after {
                    break;
                }
            }
        }
        out.push_str(indent);
        out.push_str("if(");
        out.push_str(g);
        if end - i == 1 {
            out.push(')');
            out.push_str(&buf[i].action);
        } else {
            out.push_str("){");
            for stmt in &buf[i..end] {
                out.push_str(&stmt.action);
            }
            out.push('}');
        }
        out.push('\n');
        i = end;
    }
    buf.clear();
}

fn is_hard_barrier_slot(block: &BlockMeta, canonical: usize) -> bool {
    let tx_len = block.texts.len();
    if canonical < tx_len {
        return block.texts[canonical].raw;
    }
    block
        .attrs
        .get(canonical - tx_len)
        .is_some_and(|attr| attr.kind == 1)
}

fn structural_target_ref(block: &BlockMeta, canonical: usize) -> Option<&BlockRef> {
    let attr_end = block.texts.len() + block.attrs.len();
    let cond_end = attr_end + block.conds.len();
    if canonical >= attr_end && canonical < cond_end {
        Some(&block.conds[canonical - attr_end].target)
    } else if canonical >= cond_end {
        block.repeats.get(canonical - cond_end).map(|r| &r.target)
    } else {
        None
    }
}

fn collect_structural_refs<'b>(meta: &'b ComponentMeta, target: &BlockRef) -> Option<Vec<&'b str>> {
    let BlockRef::Local(start_bi) = *target else {
        // External/owner blocks could define any ref; stay conservative.
        return None;
    };
    let mut refs: HashSet<&'b str> = HashSet::new();
    let mut visited = vec![false; meta.blocks.len()];
    let mut stack = vec![start_bi];
    while let Some(bi) = stack.pop() {
        if bi >= meta.blocks.len() || visited[bi] {
            continue;
        }
        visited[bi] = true;
        let blk = &meta.blocks[bi];
        for (name, _) in &blk.refs {
            refs.insert(name.as_str());
        }
        for c in &blk.conds {
            let BlockRef::Local(child) = c.target else {
                return None;
            };
            stack.push(child);
        }
        for r in &blk.repeats {
            let BlockRef::Local(child) = r.target else {
                return None;
            };
            stack.push(child);
        }
    }
    Some(refs.into_iter().collect())
}

/// O(n) precomputed per-slot ordering metadata for a single section so chunk
/// coalescing and partial-member bucketing avoid repeated `attr_groups` scans
/// and block-graph traversals.
struct SlotOrderMeta<'b> {
    tx_len: usize,
    attr_end: usize,
    raw_texts: Vec<bool>,
    attr_targets: Vec<Option<usize>>,
    /// True for `raw_text`, `:prop` (`kind == 1`), and custom-element attributes
    /// whose setters or `attributeChangedCallback` can observe sibling DOM or throw.
    attr_barriers: Vec<bool>,
    attr_form_order: Vec<bool>,
    /// `None` = external/owner block (unbounded refs); `Some(refs)` = local `w-ref` names.
    structural_refs: Vec<Option<Vec<&'b str>>>,
}

impl<'b> SlotOrderMeta<'b> {
    fn new(meta: &'b ComponentMeta, block: &'b BlockMeta) -> Self {
        let tx_len = block.texts.len();
        let a_len = block.attrs.len();
        let raw_texts = block.texts.iter().map(|t| t.raw).collect();
        let mut attr_targets = vec![None; a_len];
        for g in &block.attr_groups {
            for j in 0..g.count {
                if let Some(cell) = attr_targets.get_mut(g.start + j) {
                    *cell = Some(g.target);
                }
            }
        }
        let has_ce = html_may_have_custom_elements(&block.html);
        let ce_flags = if has_ce {
            scan_custom_element_ordinals(&block.html, &block.layout)
        } else {
            None
        };
        let mut attr_barriers = Vec::with_capacity(a_len);
        let mut attr_form_order = Vec::with_capacity(a_len);
        for (ai, attr) in block.attrs.iter().enumerate() {
            let is_ce = has_ce
                && attr_targets[ai].is_none_or(|elem| {
                    ce_flags
                        .as_deref()
                        .is_none_or(|v| v.get(elem).copied().unwrap_or(false))
                });
            attr_barriers.push(attr.kind == 1 || is_ce);
            attr_form_order.push(matches!(attr.kind, 4..=6) || is_order_sensitive_attr(&attr.name));
        }
        let mut structural_refs = Vec::with_capacity(block.conds.len() + block.repeats.len());
        for c in &block.conds {
            structural_refs.push(collect_structural_refs(meta, &c.target));
        }
        for r in &block.repeats {
            structural_refs.push(collect_structural_refs(meta, &r.target));
        }
        Self {
            tx_len,
            attr_end: tx_len + a_len,
            raw_texts,
            attr_targets,
            attr_barriers,
            attr_form_order,
            structural_refs,
        }
    }

    fn is_barrier(&self, slot: usize) -> bool {
        if slot < self.tx_len {
            self.raw_texts[slot]
        } else if slot < self.attr_end {
            self.attr_barriers[slot - self.tx_len]
        } else {
            false
        }
    }
}

/// Incremental O(1) conflict summary across a chunk or partial-hoist bucket.
#[derive(Default)]
struct OrderSummary<'b> {
    has_any: bool,
    has_barrier: bool,
    has_form_order: bool,
    has_structural: bool,
    has_unbounded_refs: bool,
    attr_elems: HashSet<usize>,
    order_sensitive_elems: HashSet<usize>,
    structural_refs: HashSet<&'b str>,
}

impl<'b> OrderSummary<'b> {
    fn add(&mut self, meta: &SlotOrderMeta<'b>, slot: usize) {
        self.has_any = true;
        if meta.is_barrier(slot) {
            self.has_barrier = true;
            return;
        }
        if slot < meta.tx_len {
            return;
        }
        if slot < meta.attr_end {
            let ai = slot - meta.tx_len;
            let form_ord = meta.attr_form_order[ai];
            if form_ord {
                self.has_form_order = true;
            }
            if let Some(elem) = meta.attr_targets[ai] {
                self.attr_elems.insert(elem);
                if form_ord {
                    self.order_sensitive_elems.insert(elem);
                }
            }
            return;
        }
        self.has_structural = true;
        match meta.structural_refs.get(slot - meta.attr_end) {
            Some(Some(refs)) => self.structural_refs.extend(refs.iter().copied()),
            _ => self.has_unbounded_refs = true,
        }
    }

    fn conflicts_with(&self, meta: &SlotOrderMeta<'b>, slot: usize) -> bool {
        if !self.has_any {
            return false;
        }
        if self.has_barrier || meta.is_barrier(slot) {
            return true;
        }
        if slot < meta.tx_len {
            return false;
        }
        if slot < meta.attr_end {
            let ai = slot - meta.tx_len;
            let elem = meta.attr_targets[ai];
            if meta.attr_form_order[ai] {
                return self.has_form_order || elem.is_some_and(|e| self.attr_elems.contains(&e));
            }
            return elem.is_some_and(|e| self.order_sensitive_elems.contains(&e));
        }
        if !self.has_structural {
            return false;
        }
        if self.has_unbounded_refs {
            return true;
        }
        match meta.structural_refs.get(slot - meta.attr_end) {
            Some(Some(refs)) => refs.iter().any(|r| self.structural_refs.contains(r)),
            _ => true,
        }
    }
}

fn can_coalesce_slot<'b>(
    meta: &SlotOrderMeta<'b>,
    summaries: &[OrderSummary<'b>],
    target_and_slot: (usize, usize),
) -> bool {
    let (target_group_idx, canonical) = target_and_slot;
    !summaries[target_group_idx + 1..]
        .iter()
        .any(|s| s.conflicts_with(meta, canonical))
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
    fn encode_wire_literal(&mut self) -> String {
        let total_listeners: usize = self
            .block
            .events
            .iter()
            .map(|eg| eg.bindings.len())
            .sum::<usize>()
            + self.root_events.len();
        let events_js = if total_listeners > 0 {
            self.encode_events_literal()
        } else {
            "0".to_owned()
        };
        if self.block.refs.is_empty() {
            return events_js;
        }
        let use_wr =
            !self.is_root || self.ctx.pools.ref_block_count >= 2 || self.block.refs.len() >= 3;
        if !use_wr {
            let mut buf = String::with_capacity(events_js.len() + self.block.refs.len() * 44 + 28);
            buf.push_str("[(h,v,s,r,e)=>{");
            if total_listeners > 0 {
                self.ctx.imports.need("_evs");
                let _ = write!(buf, "_evs(h,v,s,r,e,{events_js});");
            }
            for &(ref name, target) in &self.block.refs {
                if target == 0 {
                    buf.push_str("if(r?.nodeType===1)");
                    push_prop_access(&mut buf, "h", name);
                    buf.push_str("=r;");
                } else {
                    let _ = write!(buf, "if(e?.[{target}]?.nodeType===1)");
                    push_prop_access(&mut buf, "h", name);
                    let _ = write!(buf, "=e[{target}];");
                }
            }
            buf.push_str("}]");
            return buf;
        }
        self.ctx.imports.need("_wr");
        let mut buf = String::with_capacity(events_js.len() + self.block.refs.len() * 16 + 8);
        let _ = write!(buf, "[_wr,{events_js}");
        for (name, target) in &self.block.refs {
            let _ = write!(buf, ",{target},");
            push_js_string(&mut buf, name);
        }
        buf.push(']');
        buf
    }

    fn encode_virtual_plans_literal(&mut self) -> Result<String, CodegenError> {
        if self.block.virtual_plans.is_empty() {
            return Ok("0".to_owned());
        }
        self.ctx.imports.need("_vp");
        let mut plans: Vec<&VirtualPlanMeta> = self.block.virtual_plans.iter().collect();
        plans.sort_unstable_by_key(|p| p.repeat_index);
        let mut buf = String::with_capacity(plans.len() * 96 + 8);
        buf.push_str("[_vp");
        for plan in plans {
            let sr: isize = plan
                .scroll_root_elem
                .map_or(-1, |idx| isize::try_from(idx).unwrap_or(-1));
            let _ = write!(buf, ",{},{},{sr},", plan.repeat_index, plan.raw_json);
            if let Some(sk) = &plan.sticky {
                let rep = self.block.repeats.get(plan.repeat_index).ok_or_else(|| {
                    CodegenError::InvalidProtocol("virtual plan repeat index out of bounds".into())
                })?;
                let sk_fn = self.emit_sticky_fn(rep, sk)?;
                buf.push_str(&sk_fn);
            } else {
                buf.push('0');
            }
        }
        buf.push(']');
        Ok(buf)
    }

    fn subtree_has_global_events(&self) -> bool {
        block_tree_has_global_events(
            self.block,
            &self.ctx.meta.blocks,
            self.ctx.owner_blocks,
            self.ctx.global_externals,
        )
    }

    fn empty_global_cond_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for &orig_ci in &self.fusion.active_conds {
            let is_empty_global = match &self.block.conds[orig_ci].target {
                BlockRef::Local(bi) => self
                    .ctx
                    .meta
                    .blocks
                    .get(*bi)
                    .is_some_and(BlockMeta::is_empty_global_event_block),
                BlockRef::Owner(bi) => self
                    .ctx
                    .owner_blocks
                    .and_then(|bs| bs.get(*bi))
                    .is_some_and(BlockMeta::is_empty_global_event_block),
                BlockRef::External(id) => self.ctx.empty_global_externals.contains(id.as_str()),
            };
            if is_empty_global {
                out.push(orig_ci);
            }
        }
        out
    }

    fn emit_empty_global_cond_primes(
        &mut self,
        out: &mut String,
        cond_indices: &[usize],
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        if cond_indices.is_empty() {
            return Ok(());
        }
        let ci = self.ctx.ci;
        let check_scope = !matches!(self.scope, ScopeCtx::Root);
        self.ctx.imports.need("_ah");
        self.ctx.imports.need("_cond");
        if check_scope {
            self.ctx.imports.need("_sk");
            out.push_str("_ah(()=>{if(_sk(s)){");
        } else {
            out.push_str("_ah(()=>{");
        }
        for &orig_ci in cond_indices {
            let rt_ci = self.fusion.cond_to_runtime[orig_ci].unwrap_or(orig_ci);
            let c = &self.block.conds[orig_ci];
            out.push_str("if(");
            {
                let mut ec = self.expr_ctx(flags);
                emit_condition_expr(out, &c.cond, &mut ec)?;
            }
            let _ = write!(out, ")_cond(h,v,{rt_ci},true,");
            emit_block_target_expr(out, ci, &c.target, self.ctx.external_blocks);
            out.push_str(",true);");
        }
        if check_scope {
            out.push_str("}});");
        } else {
            out.push_str("});");
        }
        Ok(())
    }

    fn encode_prime_literal(&mut self) -> Result<String, CodegenError> {
        let prime_indices: Vec<usize> = self
            .block
            .attrs
            .iter()
            .enumerate()
            .filter_map(|(idx, a)| (a.kind == 1 || a.kind == 6).then_some(idx))
            .collect();
        let empty_global_conds = self.empty_global_cond_indices();
        if prime_indices.is_empty() && empty_global_conds.is_empty() {
            return Ok("0".to_owned());
        }
        let tx_len = self.block.texts.len();
        let all_simple_host_prop = empty_global_conds.is_empty()
            && prime_indices.iter().all(|&idx| {
                let a = &self.block.attrs[idx];
                if a.kind != 1 {
                    return false;
                }
                let AttrOperand::Path(r) = a.operand else {
                    return false;
                };
                matches!(
                    self.ctx.meta.paths.get(r),
                    Some(PathSpec::Single(root)) if self.scope.has_scope_var(root) == ScopeLookup::Host
                )
            });
        if all_simple_host_prop {
            self.ctx.imports.need("_pr");
            let mut buf = String::with_capacity(prime_indices.len() * 24 + 6);
            buf.push_str("[_pr");
            for &idx in &prime_indices {
                let a = &self.block.attrs[idx];
                let slot = tx_len + self.attr_slots[idx];
                let AttrOperand::Path(r) = a.operand else {
                    unreachable!()
                };
                let Some(PathSpec::Single(root)) = self.ctx.meta.paths.get(r) else {
                    unreachable!()
                };
                let _ = write!(buf, ",{slot},");
                push_js_string(&mut buf, &a.name);
                if root == &a.name {
                    buf.push_str(",0");
                } else {
                    buf.push(',');
                    push_js_string(&mut buf, root);
                }
            }
            buf.push(']');
            return Ok(buf);
        }
        let mut flags = ExprFlags::default();
        let mut body =
            String::with_capacity(prime_indices.len() * 64 + empty_global_conds.len() * 64);
        for &idx in &prime_indices {
            let slot = tx_len + self.attr_slots[idx];
            let _ = write!(body, "if(v.t[{slot}]){{");
            self.emit_patch_attr_stmt(&mut body, idx, false, &mut flags)?;
            body.push('}');
        }
        self.emit_empty_global_cond_primes(&mut body, &empty_global_conds, &mut flags)?;
        let prefix = if flags.uses_tmp { "let _a;" } else { "" };
        Ok(format!("(h,v,s)=>{{{prefix}{body}}}"))
    }

    fn emit_data_block(
        &mut self,
        out: &mut String,
        html_cfg: (bool, HtmlStartNs),
        has_patch: bool,
        reuse_leaf_bi: Option<usize>,
    ) -> Result<(), CodegenError> {
        let (ssr_only_html, _) = html_cfg;
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let block = self.block;
        self.ctx.imports.need("_db");

        let tx_len = block.texts.len();
        let tc = tx_len + self.unique_attr_targets.len();
        let has_ce = html_may_have_custom_elements(&block.html);
        let has_prime = block.attrs.iter().any(|a| a.kind == 1 || a.kind == 6)
            || !self.empty_global_cond_indices().is_empty();
        let flags: usize = usize::from(has_ce)
            | (usize::from(self.is_root) << 1)
            | (usize::from(!ssr_only_html && self.wire_needs_elements) << 2)
            | (usize::from(has_prime && self.ctx.is_lazy) << 3);

        let mut layout_js = String::from("0");
        if block.has_dom_bindings() {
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

        let wire_js = self.encode_wire_literal();
        let reps_js = self.encode_repeats_literal()?;
        let prime_js = self.encode_prime_literal()?;
        let vp_js = self.encode_virtual_plans_literal()?;

        let mut parts = [
            layout_js,
            mount_slots_js,
            attr_els_js,
            tx_hydrate_js,
            conds_js,
            wire_js,
            reps_js,
            prime_js,
            vp_js,
        ];
        let mut end = parts.len();
        while end > 0 && parts[end - 1] == "0" {
            end -= 1;
        }

        let _ = write!(out, "const _b{ci}_{suffix}=_db(");
        emit_block_html_arg(out, self.ctx, block, html_cfg, reuse_leaf_bi)?;
        if has_patch {
            let _ = write!(out, ",_p{ci}_{suffix},[{flags},{tc}");
        } else {
            let _ = write!(out, ",0,[{flags},{tc}");
        }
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
        if cond.plan.len() == 1 && matches!(cond.plan[0], PlanAtom::Int(0)) && cond.paths.len() == 1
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
            coll_path,
            PathSpec::Single(root) if self.scope.has_scope_var(root) == ScopeLookup::Host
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

        if block.has_dom_bindings() {
            if let (Some(ref lt), Some(ref cl)) = (&tree, &closure) {
                self.emit_unrolled_walk(&mut mount_body, lt, cl);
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
            self.emit_mount_slots_inline(
                &mut mount_body,
                all_slots,
                (raw_counter, tx_len, can_unroll),
            )?;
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
        let guard_global_mount = self.subtree_has_global_events();
        if guard_global_mount {
            self.ctx.imports.need("_dv");
            mount_body.push_str("  try{\n");
        }
        self.emit_wire_events_and_refs(&mut pre_mount, &mut mount_body, can_unroll, "_r");

        if !self.is_root {
            self.ctx.imports.need("_cn");
            self.ctx.imports.need("_sk");
            mount_body.push_str("  v.n=_cn(_r);\n");
            let _ = writeln!(
                mount_body,
                "  if(!(h.$us&&s&&!_sk(s)))_p{ci}_{suffix}(h,v,s,void 0,false);"
            );
            if c_len > 0 || r_len > 0 {
                self.ctx.imports.need("_rc");
                mount_body.push_str("  if(ct&&ct!==_r)_rc(v,_r,ct);\n");
            } else {
                mount_body.push_str("  if(ct)v.c=ct;\n");
            }
        }
        if guard_global_mount {
            mount_body.push_str("  }catch(_e){_dv(h,v,false);throw _e;}\n");
        }
        mount_body.push_str("  return v;\n}\n");
        out.push_str(&pre_mount);
        out.push_str(&mount_body);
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

    fn emit_hydrate(&mut self, out: &mut String) -> Result<(), CodegenError> {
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

        let mut flags = ExprFlags::default();
        let mut body = String::new();

        self.ctx.imports.need("_ssi");
        let need_flags: u8 = u8::from(total_conds > 0) | (u8::from(plain_r_len > 0) << 1) | 4;
        let _ = writeln!(
            &mut body,
            "  const _si=_ssi(_l{ci}_{suffix},rt,{need_flags},rs?rs.nextSibling:rt.firstChild,re);"
        );
        body.push_str("  const _e=_si.e;\n");

        let marker_bounds = compute_text_marker_boundaries(block);
        let _ = writeln!(&mut body, "  v.rw=new Array({tx_len});\n  let _rwc=0;");
        for (i, t) in block.texts.iter().enumerate() {
            let p_expr = el_ref(t.slot.parent, false, "rt", "_e");
            if t.raw {
                self.ctx.imports.need("_ft");
                let _ = writeln!(
                    &mut body,
                    "  const _rr{i}=_si.w[_rwc];\n  if(_rr{i}&&_rr{i}[0]?.parentNode==={p_expr}){{_rwc++;v.t[{i}]=_rr{i}[0];v.rw[{i}]={{e:_rr{i}[1],v:"
                );
                self.emit_parts_known_or_undef(&mut body, &t.parts, &mut flags)?;
                let _ = writeln!(&mut body, "}};}}else if({p_expr})v.t[{i}]=_ft({p_expr});");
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

        if self.share_wire {
            self.emit_wire_events_and_refs(&mut pre_hydrate, &mut body, false, "rt");
        }
        self.emit_hydrate_attrs(&mut body, &mut flags)?;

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
                        let _ = write!(&mut body, "_cm[{}],_cm[{}]", orig_ci * 2, orig_ci * 2 + 1);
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
                        emit_block_target_expr(&mut body, ci, &c.target, self.ctx.external_blocks);
                        let _ = write!(&mut body, ",{},{}", c.slot.parent, c.slot.before);
                    }
                    body.push_str("]);\n");
                } else {
                    self.ctx.imports.need("_hc");
                    for (rt_idx, &orig_ci) in self.fusion.active_conds.iter().enumerate() {
                        let c = &block.conds[orig_ci];
                        let _ = write!(&mut body, "    _hc(h,v,{rt_idx},");
                        emit_block_target_expr(&mut body, ci, &c.target, self.ctx.external_blocks);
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
                    let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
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
                    CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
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
        let empty_global_conds = self.empty_global_cond_indices();
        if !empty_global_conds.is_empty() {
            body.push_str("  ");
            self.emit_empty_global_cond_primes(&mut body, &empty_global_conds, &mut flags)?;
            body.push('\n');
        }

        let guard_global_hydrate = self.subtree_has_global_events();
        if guard_global_hydrate {
            self.ctx.imports.need("_dv");
        }
        out.push_str(&pre_hydrate);
        out.push_str(&head);
        if flags.uses_tmp {
            out.push_str("  let _a;\n");
        }
        if guard_global_hydrate {
            out.push_str("  try{\n");
        }
        out.push_str(&body);
        if !self.is_root {
            out.push_str("  if(rs)v.n=_rn(rs,re,v);\n");
        }
        if guard_global_hydrate {
            out.push_str("  }catch(_e){_dv(h,v,false);throw _e;}\n");
        }
        out.push_str("  return v;\n}\n");
        Ok(())
    }

    fn emit_hydrate_attrs(
        &mut self,
        out: &mut String,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let tx_len = self.block.texts.len();
        let mut assigned_slots = vec![self.share_wire; self.unique_attr_targets.len()];
        for g in &self.block.attr_groups {
            let el = el_ref(g.target, false, "rt", "_e");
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
        let path_refs = collect_parts_path_refs(parts);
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
            i18n_scope: self.ctx.i18n_scope.as_deref(),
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
        if total_listeners >= MIN_EVENT_TABLE_LEN && (!unrolled || !self.block.has_dom_events()) {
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
                    let (el, ev_flags) = match *target {
                        -2 => ("void 0".to_owned(), eg.flags | 4),
                        -3 => ("void 0".to_owned(), eg.flags | 8),
                        t => (
                            el_ref(usize::try_from(t).unwrap_or(0), unrolled, root_var, "_e"),
                            eg.flags,
                        ),
                    };
                    let disp = self.ctx.intern_event_dispatcher(args, self.scope);
                    let _ = write!(out, "  _ev(h,v,{el},");
                    push_js_string(out, &eg.name);
                    out.push(',');
                    push_js_string(out, handler);
                    if total_listeners > 1 {
                        let _ = writeln!(out, ",{disp},{ev_flags},s,{ls_idx});");
                    } else {
                        let _ = writeln!(out, ",{disp},{ev_flags},s);");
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

        if block.deps.is_empty() {
            if self.is_root {
                body.push_str("  if(k!==void 0)return;\n");
            }
            self.emit_patch_all(&mut pre, &mut body, depth0_sv, &mut flags)?;
        } else {
            self.emit_patch_unified(&mut pre, &mut body, &mut flags)?;
        }

        out.push_str(&pre);
        let mut fn_body = String::with_capacity(body.len() + 48);
        // Only a multi-key root that executes formatters needs recovery.
        // Keep the interrupted mask for the next edit, not an immediate retry
        // (which would spin on an invalid selector). No per-row bookkeeping.
        let retry = self.is_bitmask() && block.deps.len() > 1 && self.ctx.meta.has_message_updates;
        if retry {
            fn_body
                .push_str("  if(v.retryMask){if(k!==void 0)k|=v.retryMask;v.retryMask=0;}try{\n");
        }
        if flags.uses_tmp {
            fn_body.push_str("  let _a;\n");
        }
        if flags.uses_sv {
            self.ctx.imports.need("_ob");
            fn_body.push_str("  const _sv=_ob(s?.v);\n");
        }
        fn_body.push_str(&body);
        if retry {
            fn_body.push_str("  }catch(e){if(k&(k-1))v.retryMask=k;throw e;}\n");
        }
        const PARAMS: [&str; 6] = ["h", "v", "s", "k", "rk", "fl"];
        let mut param_count = PARAMS.len();
        while param_count > 0
            && find_js_ident_positions(&fn_body, PARAMS[param_count - 1]).is_empty()
        {
            param_count -= 1;
        }
        let _ = write!(out, "function _p{ci}_{suffix}(");
        for (i, p) in PARAMS[..param_count].iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(p);
        }
        out.push_str("){\n");
        out.push_str(&fn_body);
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
        let mut po_counter = 0usize;
        if let Some(sv_name) = depth0_sv {
            if total >= 2
                && can_hoist_partial_group(self.block, &self.ctx.meta.paths, 0..total, sv_name)
            {
                self.ctx.imports.need("_hk");
                body.push_str("  const _u=!rk?2:_hk(h,s,");
                push_js_string(body, sv_name);
                body.push_str(");if(!_u)return;\n");
                flags.uses_sv = true;
                self.hoisted = Some(ActiveHoist::Partial {
                    root: sv_name.to_owned(),
                    obj_var: "_sv",
                });
                let mut pb = PatchBuf { pre, body };
                let members: Vec<usize> = (0..total).collect();
                self.emit_hoisted_member_sequence(
                    &mut pb,
                    &members,
                    MemberSeqCfg {
                        partial: Some((sv_name, "_sv")),
                        unified: None,
                        indent: "  ",
                        po_counter: &mut po_counter,
                    },
                    flags,
                )?;
                self.hoisted = None;
                return Ok(());
            }
        }
        let mut pb = PatchBuf { pre, body };
        if total >= 2 {
            let slot_roots = self.infer_slot_single_roots(total);
            let chunks = self.plan_unified_chunks(&slot_roots, false);
            let has_hoistable = chunks.iter().any(|ch| {
                matches!(
                    ch,
                    UnifiedChunk::KeyGroup { keys, members }
                        if keys.len() == 1
                            && members.len() >= 2
                            && can_hoist_partial_group(
                                self.block,
                                &self.ctx.meta.paths,
                                members.iter().copied(),
                                &keys[0],
                            )
                )
            });
            if has_hoistable {
                for ch in &chunks {
                    let UnifiedChunk::KeyGroup { keys, members } = ch else {
                        continue;
                    };
                    if keys.len() == 1
                        && members.len() >= 2
                        && can_hoist_partial_group(
                            self.block,
                            &self.ctx.meta.paths,
                            members.iter().copied(),
                            &keys[0],
                        )
                    {
                        pb.body.push_str("  {\n");
                        let obj_var = self.begin_partial_hoist(pb.body, &keys[0], flags);
                        self.emit_hoisted_member_sequence(
                            &mut pb,
                            members,
                            MemberSeqCfg {
                                partial: obj_var.map(|ov| (keys[0].as_str(), ov)),
                                unified: None,
                                indent: if obj_var.is_some() { "    " } else { "  " },
                                po_counter: &mut po_counter,
                            },
                            flags,
                        )?;
                        self.hoisted = None;
                        flags.hoisted_obj = None;
                        if obj_var.is_some() {
                            pb.body.push_str("    }\n");
                        }
                        pb.body.push_str("  }\n");
                    } else {
                        self.emit_hoisted_member_sequence(
                            &mut pb,
                            members,
                            MemberSeqCfg {
                                partial: None,
                                unified: None,
                                indent: "  ",
                                po_counter: &mut po_counter,
                            },
                            flags,
                        )?;
                    }
                }
                return Ok(());
            }
        }
        let members: Vec<usize> = (0..total).collect();
        self.emit_hoisted_member_sequence(
            &mut pb,
            &members,
            MemberSeqCfg {
                partial: None,
                unified: None,
                indent: "  ",
                po_counter: &mut po_counter,
            },
            flags,
        )?;
        Ok(())
    }

    fn infer_slot_single_roots(&self, total: usize) -> Vec<Vec<String>> {
        let mut out = Vec::with_capacity(total);
        for c in 0..total {
            let refs = slot_path_refs(self.block, c);
            let mut roots: Vec<String> = Vec::new();
            for r in refs {
                if let Some(p) = self.ctx.meta.paths.get(r) {
                    if let Some(&root) = p.segments().first() {
                        if !root.is_empty() && !roots.iter().any(|k| k == root) {
                            roots.push(root.to_owned());
                        }
                    }
                }
            }
            out.push(roots);
        }
        out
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
                    body.push_str("      ");
                    self.emit_wc_reconcile_prefix(body, (k_desc, rt_ci), "k", flags)?;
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

        // Group non-`_wc` descents by runtime target slot (`rt_ci >= 0` for conds,
        // `!(ri as isize) < 0` for repeats) sorted in canonical ascending `k_desc` order
        // so sibling dispatch order always matches per-key `descents.iter().rev()`.
        let mut slot_masks: Vec<(usize, isize, u32, usize)> = Vec::new();
        let mut remaining_cases: Vec<(&str, Vec<usize>)> = Vec::new();
        for &(root_key, ref descents) in descent_cases {
            let bit = self.key_bit(root_key).unwrap_or(0);
            let mut has_wc = false;
            for &k_desc in descents {
                if k_desc < c_len
                    && self.fusion.cond_to_runtime[k_desc].is_some()
                    && self.is_empty_body_cond(k_desc)
                {
                    has_wc = true;
                    break;
                }
            }
            if has_wc {
                remaining_cases.push((root_key, descents.clone()));
                continue;
            }
            for &k_desc in descents.iter().rev() {
                let slot: isize = if k_desc < c_len {
                    let Some(rt_ci) = self.fusion.cond_to_runtime[k_desc] else {
                        continue;
                    };
                    isize::try_from(rt_ci).unwrap_or(0)
                } else {
                    !isize::try_from(k_desc - c_len).unwrap_or(0)
                };
                if let Some(entry) = slot_masks.iter_mut().find(|(_, s, _, _)| *s == slot) {
                    entry.2 |= bit;
                    entry.3 += 1;
                } else {
                    slot_masks.push((k_desc, slot, bit, 1));
                }
            }
        }
        slot_masks.sort_unstable_by_key(|&(k_desc, ..)| k_desc);

        let _ = writeln!(body, "  if(!_f&&(_m&{all_mask})){{");
        for &ci_idx in &factored {
            let rt_ci = self.fusion.cond_to_runtime[ci_idx].unwrap_or(ci_idx);
            let _ = write!(body, "    const _wc{ci_idx}=_k=>{{");
            self.emit_wc_reconcile_prefix(body, (ci_idx, rt_ci), "_k", flags)?;
            self.ctx.imports.need("_dc");
            let _ = writeln!(body, "_dc(h,v,{rt_ci},_k,rk,fl);}};");
        }
        for &(_, slot, mask, count) in &slot_masks {
            if count >= 2 {
                self.ctx.imports.need("_dd");
                if mask == all_mask {
                    let _ = writeln!(body, "    _dd(h,v,_m&{mask},{slot},rk,fl);");
                } else {
                    let _ = writeln!(body, "    if(_m&{mask})_dd(h,v,_m&{mask},{slot},rk,fl);");
                }
            } else {
                // Single key targeting this slot: keep direct `_dc`/`_dr` call.
                let key = descent_cases
                    .iter()
                    .find(|&&(rk, _)| self.key_bit(rk).unwrap_or(0) == mask)
                    .map_or("", |&(rk, _)| rk);
                let _ = write!(body, "    if(_m&{mask})");
                if slot >= 0 {
                    self.ctx.imports.need("_dc");
                    let _ = write!(body, "_dc(h,v,{slot},");
                } else {
                    self.ctx.imports.need("_dr");
                    let _ = write!(body, "_dr(h,v,{},", !slot);
                }
                push_js_string(body, key);
                body.push_str(",rk,fl);\n");
            }
        }
        for (root_key, descents) in &remaining_cases {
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
                        let mut key_lit = String::with_capacity(root_key.len() + 2);
                        push_js_string(&mut key_lit, root_key);
                        body.push_str("      ");
                        self.emit_wc_reconcile_prefix(body, (k_desc, rt_ci), &key_lit, flags)?;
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

    fn emit_wc_reconcile_prefix(
        &mut self,
        out: &mut String,
        cond: (usize, usize),
        dk_expr: &str,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let (ci_idx, rt_ci) = cond;
        let mut guard = String::new();
        let has_guard = !self.block.conds[ci_idx].cond.paths.is_empty()
            && emit_paths_known_guard_skip(
                &mut guard,
                &self.block.conds[ci_idx].cond.paths,
                &self.ctx.meta.paths,
                self.ctx.imports,
                self.hoisted.as_ref().map(ActiveHoist::as_guard),
            )?;
        let _ = write!(
            out,
            "if(v.cd[{rt_ci}]?.nodeType===8&&v.cd[{rt_ci}].data===\"wc\""
        );
        if has_guard {
            out.push_str("&&(");
            out.push_str(&guard);
            out.push(')');
        }
        out.push_str("){");
        self.emit_patch_cond_stmt(out, ci_idx, CondPatchMode::Toggle(dk_expr), flags)?;
        out.push_str("}else ");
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
            // External (including `<if lazy>`) and owner-referenced blocks live outside
            // `meta.blocks`, so their static HTML may be empty (e.g. text-only).
            // Reconciling an unmounted `<!--wc-->` marker on inner-key descent allows
            // empty SSR ranges to activate on subsequent value updates.
            BlockRef::Owner(_) | BlockRef::External(_) => true,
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
                let _ = write!(body, "    const _wc{ci_idx}=()=>{{");
                self.emit_wc_reconcile_prefix(body, (ci_idx, rt_ci), "k", flags)?;
                self.ctx.imports.need("_dc");
                let _ = writeln!(body, "_dc(h,v,{rt_ci},k,rk,fl);}};");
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

        let mut hoisted_val_active = false;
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
            if self.can_hoist_single_host_val(hk, members) {
                self.ctx.imports.need("_r");
                pb.body.push_str("    const _v=_r(h,");
                push_js_string(pb.body, hk);
                pb.body.push_str(");\n");
                flags.hoisted_val = Some((hk.to_owned(), "_v"));
                hoisted_val_active = true;
            }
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

        let sole_group_key = (keys.len() == 1).then(|| keys[0].as_str());
        self.emit_hoisted_member_sequence(
            pb,
            members,
            MemberSeqCfg {
                partial: hoisted_obj_var.map(|ov| (keys[0].as_str(), ov)),
                unified: Some(UnifiedMemberCtx {
                    cond_desc_keys,
                    sole_key: sole_group_key,
                }),
                indent: "    ",
                po_counter,
            },
            flags,
        )?;

        self.hoisted = None;
        flags.hoisted_obj = None;
        if hoisted_val_active {
            flags.hoisted_val = None;
        }
        if close_partial_brace {
            pb.body.push_str("    }\n");
        }
        if close_outer_brace {
            pb.body.push_str("  }\n");
        }
        Ok(())
    }

    fn can_hoist_single_host_val(&self, hk: &str, members: &[usize]) -> bool {
        if self.scope.has_scope_var(hk) != ScopeLookup::Host {
            return false;
        }
        let tx_len = self.block.texts.len();
        let attr_end = tx_len + self.block.attrs.len();
        let mut uses = 0usize;
        for &c in members {
            if is_hard_barrier_slot(self.block, c) {
                return false;
            }
            if c >= attr_end {
                if let Some(BlockRef::Local(bi)) = structural_target_ref(self.block, c) {
                    if self
                        .ctx
                        .meta
                        .blocks
                        .get(*bi)
                        .is_some_and(|b| html_may_have_custom_elements(&b.html))
                    {
                        return false;
                    }
                } else {
                    return false;
                }
            }
            for pr in slot_path_refs(self.block, c) {
                if matches!(self.ctx.meta.paths.get(pr), Some(PathSpec::Single(s)) if s == hk) {
                    uses += 1;
                }
            }
        }
        uses >= 2
    }

    fn reorder_safe_partial_members(&self, members: &[usize], root: &str) -> Vec<usize> {
        // Coalesce order-safe `_po` and 2-hop `root.sub` bindings across non-conflicting
        // slots (stopping at `raw_text`, `:prop`, custom-element attr barriers, and
        // form-control/shared-ref conflicts) using O(1) incremental `OrderSummary` checks.
        let owned_meta;
        let order_meta = match &self.order_meta {
            Some(m) => m,
            None => {
                owned_meta = SlotOrderMeta::new(self.ctx.meta, self.block);
                &owned_meta
            }
        };
        let mut out: Vec<usize> = Vec::with_capacity(members.len());
        let mut i = 0usize;
        while i < members.len() {
            if order_meta.is_barrier(members[i]) {
                out.push(members[i]);
                i += 1;
                continue;
            }
            let start = i;
            while i < members.len() && !order_meta.is_barrier(members[i]) {
                i += 1;
            }
            let seg = &members[start..i];
            let mut direct_po: Vec<usize> = Vec::new();
            let mut sub_order: Vec<&str> = Vec::new();
            let mut sub_buckets: Vec<Vec<usize>> = Vec::new();
            let mut sub_summaries: Vec<OrderSummary<'_>> = Vec::new();
            let mut rest: Vec<usize> = Vec::new();
            let mut rest_summary = OrderSummary::default();
            let mut non_direct_summary = OrderSummary::default();
            for &c in seg {
                if self.is_po_eligible(c, root) {
                    if !non_direct_summary.conflicts_with(order_meta, c) {
                        direct_po.push(c);
                        continue;
                    }
                } else if let Some(sub) = self.sole_sub_prop(c, root) {
                    let existing_sub = sub_order.iter().position(|&s| s == sub);
                    let target_sub = existing_sub.unwrap_or(sub_order.len());
                    let later_subs = if existing_sub.is_some() {
                        &sub_summaries[target_sub + 1..]
                    } else {
                        &[]
                    };
                    let blocked = rest_summary.conflicts_with(order_meta, c)
                        || later_subs.iter().any(|s| s.conflicts_with(order_meta, c));
                    if !blocked {
                        if existing_sub.is_none() {
                            sub_order.push(sub);
                            sub_buckets.push(Vec::new());
                            sub_summaries.push(OrderSummary::default());
                        }
                        sub_buckets[target_sub].push(c);
                        sub_summaries[target_sub].add(order_meta, c);
                        non_direct_summary.add(order_meta, c);
                        continue;
                    }
                }
                rest.push(c);
                rest_summary.add(order_meta, c);
                non_direct_summary.add(order_meta, c);
            }
            out.extend(direct_po);
            for list in sub_buckets {
                out.extend(list);
            }
            out.extend(rest);
        }
        out
    }

    fn is_pc_eligible(
        &self,
        canonical: usize,
        root: &str,
        sub: Option<&str>,
        unified: Option<UnifiedMemberCtx<'_>>,
    ) -> Option<(usize, bool, bool)> {
        if self.scope.in_repeat_scope() {
            return None;
        }
        let attr_end = self.block.texts.len() + self.block.attrs.len();
        let c_len = self.block.conds.len();
        if canonical < attr_end || canonical >= attr_end + c_len {
            return None;
        }
        let ci_idx = canonical - attr_end;
        if self.fusion.cond_to_fused[ci_idx].is_some() {
            return None;
        }
        let rt_ci = self.fusion.cond_to_runtime[ci_idx]?;
        let c = &self.block.conds[ci_idx];
        if c.cond.plan.len() != 1 || c.cond.paths.len() != 1 {
            return None;
        }
        let neg = match plan_atom_i64(&c.cond.plan[0]) {
            Some(0) => false,
            Some(1) => true,
            _ => return None,
        };
        if let BlockRef::Local(bi) = c.target {
            if !self.ctx.emitted_blocks.get(bi).copied().unwrap_or(false) {
                return None;
            }
        }
        let path = self.ctx.meta.paths.get(c.cond.paths[0])?;
        let segs = path.segments();
        let prop_ok = match sub {
            None => segs.len() == 2 && segs[0] == root && segs[1] != "length",
            Some(s) => segs.len() == 3 && segs[0] == root && segs[1] == s && segs[2] != "length",
        };
        if !prop_ok {
            return None;
        }
        let has_dk = match unified {
            None => false,
            Some(uctx) => {
                let dks = &uctx.cond_desc_keys[ci_idx];
                if dks.is_empty() {
                    false
                } else if dks.len() == 1 && uctx.sole_key == Some(dks[0].as_str()) {
                    true
                } else {
                    return None;
                }
            }
        };
        Some((rt_ci, neg, has_dk))
    }

    fn emit_pc_table_run(
        &mut self,
        pb: &mut PatchBuf<'_>,
        cfg: (&str, &str, &str, &str),
        members: &[usize],
        ctx: (Option<&str>, Option<UnifiedMemberCtx<'_>>, usize),
    ) {
        let (obj_var, u_var, tag, indent) = cfg;
        let (root_for_dk, unified, prop_seg_idx) = ctx;
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let attr_end = self.block.texts.len() + self.block.attrs.len();
        self.ctx.imports.need("_pc");
        let mut any_dk = false;
        let _ = write!(pb.pre, "const _dc{ci}_{suffix}_{tag}=[");
        for (i, &c) in members.iter().enumerate() {
            let ci_idx = c - attr_end;
            let rt_ci = self.fusion.cond_to_runtime[ci_idx].unwrap_or(ci_idx);
            let cond = &self.block.conds[ci_idx];
            let neg = usize::from(plan_atom_i64(&cond.cond.plan[0]) == Some(1));
            let has_dk = unified.is_some_and(|u| !u.cond_desc_keys[ci_idx].is_empty());
            if has_dk {
                any_dk = true;
            }
            let raw = (rt_ci << 2) | neg | (usize::from(has_dk) << 1);
            let Some(path) = self.ctx.meta.paths.get(cond.cond.paths[0]) else {
                continue;
            };
            let prop = path.segments()[prop_seg_idx];
            if i > 0 {
                pb.pre.push(',');
            }
            let _ = write!(pb.pre, "{raw},");
            push_js_string(pb.pre, prop);
            pb.pre.push(',');
            emit_block_target_expr(pb.pre, ci, &cond.target, self.ctx.external_blocks);
        }
        pb.pre.push_str("];\n");
        let fl_arg = if unified.is_some() { "_f||fl" } else { "1" };
        let _ = write!(
            pb.body,
            "{indent}_pc(h,v,{obj_var},{u_var},rk,{fl_arg},_dc{ci}_{suffix}_{tag}"
        );
        if any_dk {
            if let Some(rk) = root_for_dk {
                pb.body.push(',');
                push_js_string(pb.body, rk);
            }
        }
        pb.body.push_str(");\n");
    }

    fn try_ce_pair(
        &self,
        a: usize,
        b: usize,
        unified: Option<UnifiedMemberCtx<'_>>,
    ) -> Option<(usize, usize, usize)> {
        let attr_end = self.block.texts.len() + self.block.attrs.len();
        let c_len = self.block.conds.len();
        if a < attr_end || a >= attr_end + c_len || b < attr_end || b >= attr_end + c_len {
            return None;
        }
        let ca = a - attr_end;
        let cb = b - attr_end;
        if self.fusion.cond_to_fused[ca].is_some() || self.fusion.cond_to_fused[cb].is_some() {
            return None;
        }
        let rt_a = self.fusion.cond_to_runtime[ca]?;
        let rt_b = self.fusion.cond_to_runtime[cb]?;
        if rt_b != rt_a + 1 {
            return None;
        }
        if let Some(uctx) = unified {
            if self.is_bitmask()
                && (uctx.cond_desc_keys[ca].len() >= 2 || uctx.cond_desc_keys[cb].len() >= 2)
            {
                return None;
            }
        }
        if are_complementary_conds(&self.block.conds[ca].cond, &self.block.conds[cb].cond) {
            Some((ca, cb, rt_a))
        } else {
            None
        }
    }

    fn emit_hoisted_member_sequence(
        &mut self,
        pb: &mut PatchBuf<'_>,
        members: &[usize],
        cfg: MemberSeqCfg<'_>,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let MemberSeqCfg {
            partial,
            unified,
            indent,
            po_counter,
        } = cfg;
        let ordered = match partial {
            Some((root, _)) if members.len() >= 3 => {
                std::borrow::Cow::Owned(self.reorder_safe_partial_members(members, root))
            }
            _ => std::borrow::Cow::Borrowed(members),
        };
        let members = ordered.as_ref();
        let mut mi = 0usize;
        let mut guarded_buf: Vec<GuardedStmt> = Vec::new();
        while mi < members.len() {
            if let Some((root, obj_var)) = partial {
                let mut end = mi;
                while end < members.len() && self.is_po_eligible(members[end], root) {
                    end += 1;
                }
                if end - mi >= MIN_COMPACT_PATCH_TABLE_LEN {
                    flush_guarded_stmts(pb.body, indent, &mut guarded_buf);
                    let tag = format!("p{}", *po_counter);
                    *po_counter += 1;
                    self.emit_po_table_run(pb, (obj_var, "_u", &tag, indent), &members[mi..end], 1);
                    mi = end;
                    continue;
                }
                let mut pc_end = mi;
                while pc_end < members.len()
                    && self
                        .is_pc_eligible(members[pc_end], root, None, unified)
                        .is_some()
                {
                    pc_end += 1;
                }
                if pc_end - mi >= MIN_PC_TABLE_LEN {
                    flush_guarded_stmts(pb.body, indent, &mut guarded_buf);
                    let tag = format!("c{}", *po_counter);
                    *po_counter += 1;
                    self.emit_pc_table_run(
                        pb,
                        (obj_var, "_u", &tag, indent),
                        &members[mi..pc_end],
                        (Some(root), unified, 1),
                    );
                    mi = pc_end;
                    continue;
                }
                if let Some((sub, sub_end)) = self.find_sub_hoist_run(members, mi, root) {
                    flush_guarded_stmts(pb.body, indent, &mut guarded_buf);
                    self.emit_sub_hoisted_run(
                        pb,
                        (root, &sub, obj_var, &members[mi..sub_end]),
                        MemberSeqCfg {
                            partial: None,
                            unified,
                            indent,
                            po_counter,
                        },
                        flags,
                    )?;
                    mi = sub_end;
                    continue;
                }
            }
            if mi + 1 < members.len() {
                if let Some((ca, cb, rt_a)) =
                    self.try_ce_pair(members[mi], members[mi + 1], unified)
                {
                    let stmt = self.build_ce_pair_stmt((ca, cb, rt_a), unified, flags)?;
                    guarded_buf.push(stmt);
                    mi += 2;
                    continue;
                }
            }
            let stmt = self.build_guarded_member_stmt(members[mi], unified, flags)?;
            guarded_buf.push(stmt);
            mi += 1;
        }
        flush_guarded_stmts(pb.body, indent, &mut guarded_buf);
        Ok(())
    }

    fn find_sub_hoist_run(
        &self,
        members: &[usize],
        start: usize,
        root: &str,
    ) -> Option<(String, usize)> {
        let sub = self.sole_sub_prop(members[start], root)?.to_owned();
        let mut end = start + 1;
        while end < members.len() && self.sole_sub_prop(members[end], root) == Some(sub.as_str()) {
            end += 1;
        }
        (end - start >= 2).then_some((sub, end))
    }

    fn sole_sub_prop(&self, canonical: usize, root: &str) -> Option<&str> {
        let refs = slot_path_refs(self.block, canonical);
        if refs.is_empty() {
            return None;
        }
        let mut found: Option<&str> = None;
        for r in refs {
            let PathSpec::Multi(segs) = self.ctx.meta.paths.get(r)? else {
                return None;
            };
            if segs.len() < 3 || segs[0] != root || segs[1] == "length" {
                return None;
            }
            match found {
                None => found = Some(segs[1].as_str()),
                Some(prev) if prev != segs[1] => return None,
                _ => {}
            }
        }
        found
    }

    fn is_sub_po_eligible(&self, canonical: usize, root: &str, sub: &str) -> bool {
        let attr_end = self.block.texts.len() + self.block.attrs.len();
        if canonical >= attr_end {
            return false;
        }
        self.simple_binding(canonical).is_some_and(|sb| {
            let segs = sb.path.segments();
            segs.len() == 3 && segs[0] == root && segs[1] == sub && segs[2] != "length"
        })
    }

    fn emit_sub_hoisted_run(
        &mut self,
        pb: &mut PatchBuf<'_>,
        target: (&str, &str, &'static str, &[usize]),
        cfg: MemberSeqCfg<'_>,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let (root, sub, parent_obj_var, run) = target;
        let MemberSeqCfg {
            unified,
            indent,
            po_counter,
            ..
        } = cfg;
        self.ctx.imports.need("_ho");

        let prev_hoisted = self.hoisted.replace(ActiveHoist::SubPartial {
            root: root.to_owned(),
            sub: sub.to_owned(),
            obj_var: "_o1",
            u_var: "_u1",
        });
        let prev_sub = flags
            .hoisted_sub
            .replace((root.to_owned(), sub.to_owned(), "_o1"));

        let sub_indent = format!("{indent}  ");
        let mut sub_body = String::with_capacity(run.len() * 48);
        let mut sub_pb = PatchBuf {
            pre: pb.pre,
            body: &mut sub_body,
        };
        let mut guarded_buf: Vec<GuardedStmt> = Vec::new();
        let mut i = 0usize;
        while i < run.len() {
            let mut end = i;
            while end < run.len() && self.is_sub_po_eligible(run[end], root, sub) {
                end += 1;
            }
            if end - i >= MIN_COMPACT_PATCH_TABLE_LEN {
                flush_guarded_stmts(sub_pb.body, &sub_indent, &mut guarded_buf);
                let tag = format!("s{}", *po_counter);
                *po_counter += 1;
                self.emit_po_table_run(
                    &mut sub_pb,
                    ("_o1", "_u1", &tag, &sub_indent),
                    &run[i..end],
                    2,
                );
                i = end;
                continue;
            }
            let mut pc_end = i;
            while pc_end < run.len()
                && self
                    .is_pc_eligible(run[pc_end], root, Some(sub), unified)
                    .is_some()
            {
                pc_end += 1;
            }
            if pc_end - i >= MIN_PC_TABLE_LEN {
                flush_guarded_stmts(sub_pb.body, &sub_indent, &mut guarded_buf);
                let tag = format!("sc{}", *po_counter);
                *po_counter += 1;
                self.emit_pc_table_run(
                    &mut sub_pb,
                    ("_o1", "_u1", &tag, &sub_indent),
                    &run[i..pc_end],
                    (Some(root), unified, 2),
                );
                i = pc_end;
                continue;
            }
            if i + 1 < run.len() {
                if let Some((ca, cb, rt_a)) = self.try_ce_pair(run[i], run[i + 1], unified) {
                    let stmt = self.build_ce_pair_stmt((ca, cb, rt_a), unified, flags)?;
                    guarded_buf.push(stmt);
                    i += 2;
                    continue;
                }
            }
            let stmt = self.build_guarded_member_stmt(run[i], unified, flags)?;
            guarded_buf.push(stmt);
            i += 1;
        }
        flush_guarded_stmts(sub_pb.body, &sub_indent, &mut guarded_buf);

        self.hoisted = prev_hoisted;
        flags.hoisted_sub = prev_sub;

        let _ = write!(pb.body, "{indent}{{const _u1=_u>1?2:_ho({parent_obj_var},");
        push_js_string(pb.body, sub);
        pb.body.push_str(")?1:0;if(_u1){\n");
        let o1_uses = find_js_ident_positions(&sub_body, "_o1");
        if o1_uses.len() >= 2 {
            self.ctx.imports.need("_ob");
            let _ = write!(pb.body, "{indent}  const _o1=_ob(");
            crate::js_str::push_opt_prop_access(pb.body, parent_obj_var, sub);
            pb.body.push_str(");\n");
            pb.body.push_str(&sub_body);
        } else if o1_uses.len() == 1 {
            self.ctx.imports.need("_ob");
            let pos = o1_uses[0];
            pb.body.push_str(&sub_body[..pos]);
            pb.body.push_str("_ob(");
            crate::js_str::push_opt_prop_access(pb.body, parent_obj_var, sub);
            pb.body.push(')');
            pb.body.push_str(&sub_body[pos + 3..]);
        } else {
            pb.body.push_str(&sub_body);
        }
        let _ = writeln!(pb.body, "{indent}}}}}");
        Ok(())
    }

    fn build_guarded_member_stmt(
        &mut self,
        canonical: usize,
        unified: Option<UnifiedMemberCtx<'_>>,
        flags: &mut ExprFlags,
    ) -> Result<GuardedStmt, CodegenError> {
        let tx_len = self.block.texts.len();
        let attr_end = tx_len + self.block.attrs.len();
        let c_len = self.block.conds.len();
        if canonical < tx_len {
            let t = &self.block.texts[canonical];
            let path_refs = collect_parts_path_refs(&t.parts);
            let guard = self.build_known_guard(&path_refs)?;
            let mut action = String::new();
            self.emit_patch_text_action(&mut action, canonical, flags)?;
            return Ok(GuardedStmt {
                guard,
                action,
                hs_barrier: t.raw,
            });
        }
        if canonical < attr_end {
            let idx = canonical - tx_len;
            let attr = &self.block.attrs[idx];
            let path_refs: Vec<usize> = match &attr.operand {
                AttrOperand::Path(r) => vec![*r],
                AttrOperand::Condition(c) => c.paths.clone(),
                AttrOperand::Parts(parts) => collect_parts_path_refs(parts),
            };
            let guard = self.build_known_guard(&path_refs)?;
            let mut action = String::new();
            self.emit_patch_attr_action(&mut action, idx, true, flags)?;
            return Ok(GuardedStmt {
                guard,
                action,
                hs_barrier: attr.kind == 1,
            });
        }
        if canonical < attr_end + c_len {
            let ci_idx = canonical - attr_end;
            let mode = match unified {
                Some(ctx) => CondPatchMode::Unified(&ctx.cond_desc_keys[ci_idx], ctx.sole_key),
                None => CondPatchMode::Cascade,
            };
            let can_separate = self.fusion.cond_to_fused[ci_idx].is_none()
                && !matches!(mode, CondPatchMode::Unified(dks, _) if self.is_bitmask() && dks.len() >= 2);
            if can_separate {
                let guard = self.build_known_guard(&self.block.conds[ci_idx].cond.paths)?;
                let mut action = String::new();
                self.emit_patch_cond_action(&mut action, ci_idx, mode, flags)?;
                return Ok(GuardedStmt {
                    guard,
                    action,
                    hs_barrier: false,
                });
            }
            let mut action = String::new();
            self.emit_patch_cond_stmt(&mut action, ci_idx, mode, flags)?;
            return Ok(GuardedStmt {
                guard: None,
                action,
                hs_barrier: false,
            });
        }
        let idx = canonical - attr_end - c_len;
        let full_arg = if unified.is_some() {
            RepeatFullArg::Unified
        } else {
            RepeatFullArg::AlwaysTrue
        };
        let guard = self.build_known_guard(&[self.block.repeats[idx].collection])?;
        let mut action = String::new();
        self.emit_patch_repeat_action(&mut action, idx, full_arg, flags)?;
        Ok(GuardedStmt {
            guard,
            action,
            hs_barrier: false,
        })
    }

    fn build_ce_pair_stmt(
        &mut self,
        pair: (usize, usize, usize),
        unified: Option<UnifiedMemberCtx<'_>>,
        flags: &mut ExprFlags,
    ) -> Result<GuardedStmt, CodegenError> {
        let (ca, cb, rt_a) = pair;
        let ci = self.ctx.ci;
        let c_a = &self.block.conds[ca];
        let c_b = &self.block.conds[cb];
        let guard = self.build_known_guard(&c_a.cond.paths)?;
        self.ctx.imports.need("_ce");
        let mut action = String::with_capacity(96);
        let _ = write!(action, "_ce(h,v,{rt_a},");
        {
            let mut ec = self.expr_ctx(flags);
            emit_condition_expr(&mut action, &c_a.cond, &mut ec)?;
        }
        action.push(',');
        emit_block_target_expr(&mut action, ci, &c_a.target, self.ctx.external_blocks);
        action.push(',');
        emit_block_target_expr(&mut action, ci, &c_b.target, self.ctx.external_blocks);
        match unified {
            None => action.push_str(",rk,1);"),
            Some(uctx) => {
                let k_a = self.cond_desc_key_expr(&uctx.cond_desc_keys[ca], uctx.sole_key);
                let k_b = self.cond_desc_key_expr(&uctx.cond_desc_keys[cb], uctx.sole_key);
                match (k_a, k_b) {
                    (None, None) => action.push_str(",rk,_f||fl);"),
                    (Some(ka), None) => {
                        let _ = write!(action, ",rk,_f||fl,{ka});");
                    }
                    (None, Some(kb)) => {
                        let _ = write!(action, ",rk,_f||fl,void 0,{kb});");
                    }
                    (Some(ka), Some(kb)) => {
                        let _ = write!(action, ",rk,_f||fl,{ka},{kb});");
                    }
                }
            }
        }
        Ok(GuardedStmt {
            guard,
            action,
            hs_barrier: false,
        })
    }

    fn cond_desc_key_expr(
        &self,
        desc_keys: &[String],
        sole_group_key: Option<&str>,
    ) -> Option<String> {
        if desc_keys.is_empty() {
            return None;
        }
        let mut out = String::new();
        if desc_keys.len() == 1 && sole_group_key == Some(desc_keys[0].as_str()) {
            push_js_string(&mut out, &desc_keys[0]);
            return Some(out);
        }
        if self.is_bitmask() {
            let dk = &desc_keys[0];
            if self.block.deps.len() == 1 {
                push_js_string(&mut out, dk);
            } else {
                let bit = self.key_bit(dk).unwrap_or(0);
                let _ = write!(out, "(_m&{bit})?");
                push_js_string(&mut out, dk);
                out.push_str(":void 0");
            }
        } else {
            out.push('(');
            for (i, dk) in desc_keys.iter().enumerate() {
                if i > 0 {
                    out.push_str("||");
                }
                out.push_str("k===");
                push_js_string(&mut out, dk);
            }
            out.push_str(")?k:void 0");
        }
        Some(out)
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

    fn plan_unified_chunks(
        &mut self,
        slot_keys: &[Vec<String>],
        allow_pb: bool,
    ) -> Vec<UnifiedChunk> {
        let total = slot_keys.len();
        let order_meta = SlotOrderMeta::new(self.ctx.meta, self.block);
        let min_pb = if self.is_bitmask() {
            MIN_BM_PATCH_TABLE_LEN
        } else {
            MIN_COMPACT_PATCH_TABLE_LEN
        };
        let mut chunks: Vec<UnifiedChunk> = Vec::new();
        let mut summaries: Vec<OrderSummary<'b>> = Vec::new();
        let mut last_barrier: Option<usize> = None;
        let mut i = 0usize;
        while i < total {
            let slot_is_barrier = order_meta.is_barrier(i);
            if allow_pb && self.is_pb_eligible(i, slot_keys) {
                if !slot_is_barrier {
                    if let Some(pbi) = chunks
                        .iter()
                        .rposition(|ch| matches!(ch, UnifiedChunk::PbRun(_)))
                    {
                        if last_barrier.is_none_or(|b| pbi >= b)
                            && can_coalesce_slot(&order_meta, &summaries, (pbi, i))
                        {
                            if let UnifiedChunk::PbRun(slots) = &mut chunks[pbi] {
                                slots.push(i);
                            }
                            summaries[pbi].add(&order_meta, i);
                            i += 1;
                            continue;
                        }
                    }
                }
                let mut end = i + 1;
                while end < total && self.is_pb_eligible(end, slot_keys) {
                    end += 1;
                }
                if end - i >= min_pb {
                    let mut sum = OrderSummary::default();
                    for s in i..end {
                        sum.add(&order_meta, s);
                    }
                    if sum.has_barrier {
                        last_barrier = Some(chunks.len());
                    }
                    chunks.push(UnifiedChunk::PbRun((i..end).collect()));
                    summaries.push(sum);
                    i = end;
                    continue;
                }
            }
            let keys = slot_keys[i].as_slice();
            let target_idx = chunks.iter().rposition(
                |ch| matches!(ch, UnifiedChunk::KeyGroup { keys: gk, .. } if gk.as_slice() == keys),
            );
            if let Some(gi) = target_idx {
                let adj = gi + 1 == chunks.len();
                let ok = adj
                    || (!slot_is_barrier
                        && last_barrier.is_none_or(|b| gi >= b)
                        && can_coalesce_slot(&order_meta, &summaries, (gi, i)));
                if ok {
                    if let UnifiedChunk::KeyGroup { members, .. } = &mut chunks[gi] {
                        members.push(i);
                    }
                    summaries[gi].add(&order_meta, i);
                    if slot_is_barrier {
                        last_barrier = Some(gi);
                    }
                    i += 1;
                    continue;
                }
            }
            let mut sum = OrderSummary::default();
            sum.add(&order_meta, i);
            if sum.has_barrier {
                last_barrier = Some(chunks.len());
            }
            chunks.push(UnifiedChunk::KeyGroup {
                keys: keys.to_vec(),
                members: vec![i],
            });
            summaries.push(sum);
            i += 1;
        }
        // Fuse non-adjacent order-safe single-member `pb`-eligible KeyGroups into ONE PbRun.
        if allow_pb {
            self.promote_eligible_groups_to_pb(
                (&mut chunks, &mut summaries),
                slot_keys,
                &order_meta,
                min_pb,
            );
        }
        self.order_meta = Some(order_meta);
        chunks
    }

    fn promote_eligible_groups_to_pb(
        &self,
        state: (&mut Vec<UnifiedChunk>, &mut Vec<OrderSummary<'b>>),
        slot_keys: &[Vec<String>],
        order_meta: &SlotOrderMeta<'b>,
        min_pb: usize,
    ) {
        let (chunks, summaries) = state;
        let mut idx = 0usize;
        while idx < chunks.len() {
            let first_slot = match &chunks[idx] {
                UnifiedChunk::KeyGroup { members, .. }
                    if members.len() == 1 && self.is_pb_eligible(members[0], slot_keys) =>
                {
                    members[0]
                }
                _ => {
                    idx += 1;
                    continue;
                }
            };
            let mut gather_indices: Vec<usize> = vec![idx];
            let mut gather_slots: Vec<usize> = vec![first_slot];
            for j in (idx + 1)..chunks.len() {
                if summaries[j].has_barrier {
                    break;
                }
                let UnifiedChunk::KeyGroup { members, .. } = &chunks[j] else {
                    continue;
                };
                if members.len() != 1 || !self.is_pb_eligible(members[0], slot_keys) {
                    continue;
                }
                let cand = members[0];
                if can_coalesce_slot(order_meta, &summaries[..j], (idx, cand)) {
                    gather_indices.push(j);
                    gather_slots.push(cand);
                }
            }
            if gather_slots.len() >= min_pb {
                for &rm in gather_indices.iter().skip(1).rev() {
                    chunks.remove(rm);
                    summaries.remove(rm);
                }
                let mut merged = OrderSummary::default();
                for &s in &gather_slots {
                    merged.add(order_meta, s);
                }
                summaries[idx] = merged;
                chunks[idx] = UnifiedChunk::PbRun(gather_slots);
            }
            idx += 1;
        }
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
                let key_idx = bit.trailing_zeros();
                let _ = write!(pb.pre, "{key_idx},{},{}", sb.slot, sb.op);
            } else {
                push_js_string(pb.pre, root);
                let _ = write!(pb.pre, ",{},{}", sb.slot, sb.op);
            }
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
        cfg: (&str, &str, &str, &str),
        members: &[usize],
        prop_seg_idx: usize,
    ) {
        let (obj_var, u_var, tag, indent) = cfg;
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        self.ctx.imports.need("_po");
        let _ = write!(pb.pre, "const _do{ci}_{suffix}_{tag}=[");
        for (i, &c) in members.iter().enumerate() {
            let Some(sb) = self.simple_binding(c) else {
                continue;
            };
            let prop = sb.path.segments()[prop_seg_idx];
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
            "{indent}_po(h,v.t,{obj_var},{u_var},_do{ci}_{suffix}_{tag});"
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

    fn build_known_guard(&mut self, path_refs: &[usize]) -> Result<Option<String>, CodegenError> {
        if path_refs.is_empty() {
            return Ok(None);
        }
        let mut guard = String::new();
        if emit_paths_known_guard_skip(
            &mut guard,
            path_refs,
            &self.ctx.meta.paths,
            self.ctx.imports,
            self.hoisted.as_ref().map(ActiveHoist::as_guard),
        )? {
            Ok(Some(guard))
        } else {
            Ok(None)
        }
    }

    fn emit_known_if_prefix(
        &mut self,
        out: &mut String,
        path_refs: &[usize],
    ) -> Result<(), CodegenError> {
        if let Some(guard) = self.build_known_guard(path_refs)? {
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
        let path_refs = collect_parts_path_refs(&t.parts);

        self.emit_known_if_prefix(out, &path_refs)?;
        self.emit_patch_text_action(out, idx, flags)
    }

    fn emit_patch_text_action(
        &mut self,
        out: &mut String,
        idx: usize,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let t: &TextRunMeta = &self.block.texts[idx];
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
        let path_refs: Vec<usize> = match &attr.operand {
            AttrOperand::Path(r) => vec![*r],
            AttrOperand::Condition(c) => c.paths.clone(),
            AttrOperand::Parts(parts) => collect_parts_path_refs(parts),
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
        self.emit_patch_attr_action(out, idx, replay, flags)
    }

    fn emit_patch_attr_action(
        &mut self,
        out: &mut String,
        idx: usize,
        replay: bool,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let attr: &AttrBindingMeta = &self.block.attrs[idx];
        let target_slot = self.block.texts.len() + self.attr_slots[idx];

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
                CondPatchMode::Toggle(_) => "fl",
                CondPatchMode::Cascade => "true",
                CondPatchMode::Unified(..) => "_f||fl",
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
            CondPatchMode::Unified(desc_keys, _) if is_bm && desc_keys.len() >= 2 => {
                Some(desc_keys)
            }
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
        if !matches!(mode, CondPatchMode::Toggle(_)) {
            self.emit_known_if_prefix(out, &c.cond.paths)?;
        }
        let _ = write!(out, "_cond(h,v,{rt_ci},");
        let mut ec = self.expr_ctx(flags);
        emit_condition_expr(out, &c.cond, &mut ec)?;
        out.push(',');
        emit_block_target_expr(out, ci, &c.target, self.ctx.external_blocks);
        self.emit_cond_tail(out, mode, is_lazy_cond);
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

    fn emit_cond_unified_tail(
        &self,
        out: &mut String,
        desc_keys: &[String],
        sole_group_key: Option<&str>,
        is_lazy_cond: bool,
    ) {
        let is_bm = self.is_bitmask();
        let multi_bm = is_bm && desc_keys.len() >= 2;
        let lazy_multi_bm = multi_bm && is_lazy_cond;
        if lazy_multi_bm {
            out.push_str(",rk,(_f||fl||(_wh&(_wh-1)))?1:0,(");
            for dk in desc_keys {
                let bit = self.key_bit(dk).unwrap_or(0);
                let _ = write!(out, "_wh==={bit}?");
                push_js_string(out, dk);
                out.push(':');
            }
            out.push_str("void 0),_f||fl);");
            return;
        }
        if desc_keys.is_empty() || multi_bm {
            out.push_str(",rk,_f||fl);");
            return;
        }
        out.push_str(",rk,_f||fl,");
        if desc_keys.len() == 1 && sole_group_key == Some(desc_keys[0].as_str()) {
            push_js_string(out, &desc_keys[0]);
            out.push_str(");");
            return;
        }
        if is_bm {
            let dk = &desc_keys[0];
            if self.block.deps.len() == 1 {
                push_js_string(out, dk);
            } else {
                let bit = self.key_bit(dk).unwrap_or(0);
                let _ = write!(out, "(_m&{bit})?");
                push_js_string(out, dk);
                out.push_str(":void 0");
            }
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
        out.push_str(");");
    }

    fn emit_patch_cond_action(
        &mut self,
        out: &mut String,
        idx: usize,
        mode: CondPatchMode<'_>,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let rt_ci = self.fusion.cond_to_runtime[idx].unwrap_or(idx);
        let c = &self.block.conds[idx];
        let is_lazy_cond = matches!(
            &c.target,
            BlockRef::External(id) if !self.ctx.external_blocks.contains_key(id)
        );
        self.ctx.imports.need("_cond");
        let _ = write!(out, "_cond(h,v,{rt_ci},");
        let mut ec = self.expr_ctx(flags);
        emit_condition_expr(out, &c.cond, &mut ec)?;
        out.push(',');
        emit_block_target_expr(out, ci, &c.target, self.ctx.external_blocks);
        self.emit_cond_tail(out, mode, is_lazy_cond);
        Ok(())
    }

    fn emit_cond_tail(&self, out: &mut String, mode: CondPatchMode<'_>, is_lazy_cond: bool) {
        match mode {
            CondPatchMode::Toggle(dk_expr) if is_lazy_cond => {
                let _ = write!(out, ",rk,fl,{dk_expr});");
            }
            CondPatchMode::Toggle(_) => out.push_str(",rk,fl);"),
            CondPatchMode::Cascade => out.push_str(",rk,1);"),
            CondPatchMode::Unified(desc_keys, sole_group_key) => {
                self.emit_cond_unified_tail(out, desc_keys, sole_group_key, is_lazy_cond);
            }
        }
    }

    fn emit_patch_repeat_action(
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

fn collect_parts_path_refs(parts: &[AttrPart]) -> Vec<usize> {
    let mut out = Vec::new();
    for part in parts {
        match part {
            AttrPart::Static(_) => {}
            AttrPart::Path(r) => out.push(*r),
            AttrPart::Message(mp) => out.extend_from_slice(&mp.path_refs),
        }
    }
    out
}

fn slot_path_refs(block: &BlockMeta, canonical: usize) -> Vec<usize> {
    let tx_len = block.texts.len();
    let attr_end = tx_len + block.attrs.len();
    let cond_end = attr_end + block.conds.len();
    if canonical < tx_len {
        collect_parts_path_refs(&block.texts[canonical].parts)
    } else if canonical < attr_end {
        match &block.attrs[canonical - tx_len].operand {
            AttrOperand::Path(r) => vec![*r],
            AttrOperand::Condition(c) => c.paths.clone(),
            AttrOperand::Parts(parts) => collect_parts_path_refs(parts),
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
    let parts_match = |parts: &[AttrPart]| {
        parts.iter().any(|p| match p {
            AttrPart::Static(_) => false,
            AttrPart::Path(r) => matches_key(*r),
            AttrPart::Message(mp) => mp.path_refs.iter().any(|&r| matches_key(r)),
        })
    };
    let tx_len = block.texts.len();
    let attr_end = tx_len + block.attrs.len();
    let cond_end = attr_end + block.conds.len();
    if canonical < tx_len {
        parts_match(&block.texts[canonical].parts)
    } else if canonical < attr_end {
        match &block.attrs[canonical - tx_len].operand {
            AttrOperand::Path(r) => matches_key(*r),
            AttrOperand::Condition(c) => c.paths.iter().any(|&r| matches_key(r)),
            AttrOperand::Parts(parts) => parts_match(parts),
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

    // List non-root static HTML boxes owned by this component (`spec.r.h` is registered
    // and GC-retained directly by `registerOneAot`, `collectAotTemplates`, and `styleMetaShim`).
    let mut boxes: Vec<String> = Vec::new();
    for (bi, analysis) in ctx.analysis.iter().enumerate() {
        if analysis.elided_by_fusion {
            continue;
        }
        if analysis.is_leaf_row {
            boxes.push(format!("_lh{ci}_{bi}"));
        } else if !meta.blocks[bi].html.is_empty() || meta.blocks[bi].has_raw_text() {
            boxes.push(format!("_b{ci}_{bi}.h"));
        }
    }
    if !boxes.is_empty() {
        out.push_str(",bs:[");
        for (i, b) in boxes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(b);
        }
        out.push(']');
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::parse_meta::parse_component_meta;

    #[test]
    fn pure_static_localized_block_stays_stb_with_preclone_init() {
        let json = r#"{
            "v": 8,
            "h": "<button>\u200b</button>",
            "l": [2, 0],
            "il": [
                [1, 0, [{"m": {"key": "action.save", "args": []}}]],
                [1, "title", [{"m": {"key": "action.saveTip", "args": []}}]]
            ]
        }"#;
        let Ok(mut meta) = parse_component_meta("save-btn", json) else {
            panic!("expected valid meta");
        };
        assert!(meta.assign_messages(false).is_ok());
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        assert!(
            out.contains("const _i0=_is("),
            "expected scope handle _i0: {out}"
        );
        assert!(
            out.contains("i:_f=>_ii(_f,[[1,0,_ix(_i0,0)],[1,\"title\",_ix(_i0,1)]])"),
            "expected _ii pre-clone init on the static block: {out}"
        );
        assert!(
            out.contains("const _b0_r=_stb({h:") && out.contains("])},2);"),
            "pure-static localized root should stay _stb: {out}"
        );
        assert!(
            out.contains(",nb:1"),
            "static-only localized root must preserve nb:1: {out}"
        );
    }

    #[test]
    fn reactive_messages_emit_im_void0_constants_partial_guards_and_preserve_bitmask() {
        let json = r#"{
            "v": 8,
            "h": "<div><span></span></div>",
            "l": [2, 2, 0],
            "p": ["count", ["search", "query"]],
            "tr": ["count", "search"],
            "tx": [
                [[2, 0, 0], [{"m": {"key": "results", "args": [
                    {"name": "count", "value": {"Path": "count"}},
                    {"name": "kind", "value": {"Text": "files"}},
                    {"name": "query", "value": {"Path": "search.query"}}
                ]}}]]
            ],
            "a": [
                ["aria-label", 3, ["Summary: ", {"m": {"key": "results.aria", "args": [
                    {"name": "", "value": {"Path": "count"}}
                ]}}]]
            ],
            "ag": [[1, 0, 1]],
            "dp": {
                "count": [0, 1],
                "search": [0]
            }
        }"#;
        let Ok(mut meta) = parse_component_meta("search-summary", json) else {
            panic!("expected valid meta");
        };
        assert!(meta.assign_messages(false).is_ok());
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        assert!(
            out.contains("_im(_i0,0,_r(h,\"count\"),void 0,_ro(h,\"search\")?.query)"),
            "expected _im with direct lexical reads and void 0 for literal slot: {out}"
        );
        assert!(
            out.contains("if(!rk||(_hs(h,s,\"count\")&&_hs(h,s,\"search.query\")))"),
            "expected complete multi-path partial-state guard on tx: {out}"
        );
        assert!(
            out.contains("_sa(v.t[1],\"aria-label\",\"Summary: \"+_im(_i0,1,_r(h,\"count\")))"),
            "expected mixed template attr with _im and no redundant _s(): {out}"
        );
        assert!(
            out.contains(",bm:1"),
            "localized component should preserve bitmask dirty dispatch: {out}"
        );
        assert!(out.contains("v.retryMask=k;throw e;"));
    }

    #[test]
    fn partial_object_hoisting_works_with_localized_member_args() {
        let json = r#"{
            "v": 8,
            "h": "<div><span></span><span></span></div>",
            "l": [2, 4, 0, 0],
            "p": [["user", "name"], ["user", "role"]],
            "tr": ["user"],
            "tx": [
                [[2, 0, 0], [{"m": {"key": "user.greeting", "args": [
                    {"name": "name", "value": {"Path": "user.name"}}
                ]}}]],
                [[3, 0, 0], [1]]
            ],
            "dp": {
                "user": [0, 1]
            }
        }"#;
        let Ok(mut meta) = parse_component_meta("user-badge", json) else {
            panic!("expected valid meta");
        };
        assert!(meta.assign_messages(false).is_ok());
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        assert!(
            out.contains("const _o=_ro(h,\"user\");")
                && out.contains("if(_u>1||_ho(_o,\"name\"))_pt(v.t[0],_im(_i0,0,_o?.name));"),
            "expected hoisted _o and _ho guard for localized member arg: {out}"
        );
    }

    #[test]
    fn ssr_only_html_suppresses_root_il_without_client_scope_or_i18n_imports() {
        let json = r#"{
            "v": 8,
            "h": "<h1>\u200b</h1>",
            "l": [2, 0],
            "il": [[1, 0, [{"m": {"key": "hero.title", "args": []}}]]]
        }"#;
        let Ok(mut meta) = parse_component_meta("hero-banner", json) else {
            panic!("expected valid meta");
        };
        assert!(meta.assign_messages(true).is_ok());
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, true, &exports, &mut imports).is_ok());

        assert!(
            out.contains("const _b0_r=_db(0,0,") && !out.contains("<h1>"),
            "ssr_only_html root must omit html and i: {out}"
        );
        assert!(
            !out.contains("_is(") && !out.contains("_ii(") && !out.contains("_ix("),
            "ssr_only_html static-only root must emit zero i18n helpers: {out}"
        );
        let mut imp_js = String::new();
        imports.emit_import(&mut imp_js, "@microsoft/webui-framework/aot-runtime.js");
        assert!(
            !imp_js.contains("_is")
                && !imp_js.contains("_ii")
                && !imp_js.contains("_ix")
                && !imp_js.contains("_im")
                && !imp_js.contains("_il"),
            "unexpected i18n runtime import: {imp_js}"
        );
    }

    #[test]
    fn ssr_only_root_elides_constant_localized_tx_adjacent_to_raw_preserving_raw_slots() {
        // `<div>{{{raw}}}{{@after}}</div>`
        let after_json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["raw"],
            "tr": ["raw"],
            "tx": [
                [[1, 0, 0], [0], 1],
                [[1, 0, 1], [{"m": {"key": "after", "args": []}}]]
            ],
            "dp": {"raw": [0]}
        }"#;
        let Ok(mut meta_after) = parse_component_meta("raw-after", after_json) else {
            panic!("expected valid meta");
        };
        assert!(meta_after.assign_messages(true).is_ok());
        assert!(
            meta_after.i18n.id.is_empty(),
            "ssr_only_html root with only static tx adjacent to raw must not create a client i18n scope: {:?}",
            meta_after.i18n
        );
        let mut out_after = String::new();
        let mut imp_after = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(
            emit_component(&mut out_after, &meta_after, true, &exports, &mut imp_after).is_ok()
        );
        assert!(
            !out_after.contains("_is(")
                && !out_after.contains("_ix(")
                && !out_after.contains("_im(")
                && !out_after.contains("_pt("),
            "ssr_only_html root must emit no i18n scope/formatter or static _pt for label after raw:\n{out_after}"
        );
        assert!(
            out_after.contains("v.rw=new Array(1);")
                && out_after.contains("v.t[0]=_rr0[0];v.rw[0]=")
                && out_after.contains("_raw(v.t[0],v.rw[0],_s(_r(h,\"raw\")),v);")
                && !out_after.contains("v.t[1]="),
            "raw slot 0 hydration/patching must be preserved while static slot 1 is elided:\n{out_after}"
        );
        let mut imp_js = String::new();
        imp_after.emit_import(&mut imp_js, "@microsoft/webui-framework/aot-runtime.js");
        assert!(
            !imp_js.contains("_is")
                && !imp_js.contains("_ix")
                && !imp_js.contains("_im")
                && !imp_js.contains("_pt"),
            "unexpected i18n/_pt runtime import: {imp_js}"
        );

        // Same template on CSR (`ssr_only_html = false`) must keep scope, mount, and static _pt.
        let Ok(mut meta_csr) = parse_component_meta("raw-after-csr", after_json) else {
            panic!("expected valid meta");
        };
        assert!(meta_csr.assign_messages(false).is_ok());
        assert!(!meta_csr.i18n.id.is_empty());
        let mut out_csr = String::new();
        let mut imp_csr = RuntimeImports::default();
        assert!(emit_component(&mut out_csr, &meta_csr, false, &exports, &mut imp_csr).is_ok());
        assert!(
            out_csr.contains("const _i0=_is(")
                && out_csr.contains("function _m0_r(")
                && out_csr.contains("_pt(v.t[1],_ix(_i0,0));"),
            "CSR root must keep i18n scope, mount, and static label patch:\n{out_csr}"
        );

        // `<div>{{@before}}{{{raw}}}{{@after}}</div>` with surrounding attribute binding:
        // Only the raw and attribute targets need slots on adoption.
        let both_json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["raw", "cls"],
            "tr": ["raw", "cls"],
            "tx": [
                [[1, 0, 0], [{"m": {"key": "before", "args": []}}]],
                [[1, 0, 1], [0], 1],
                [[1, 0, 2], [{"m": {"key": "after", "args": []}}]]
            ],
            "a": [["class", 0, 1]],
            "ag": [[1, 0, 1]],
            "dp": {"raw": [1], "cls": [3]}
        }"#;
        let Ok(mut meta_both) = parse_component_meta("raw-both", both_json) else {
            panic!("expected valid meta");
        };
        assert!(meta_both.assign_messages(true).is_ok());
        assert!(meta_both.i18n.id.is_empty());
        let mut out_both = String::new();
        let mut imp_both = RuntimeImports::default();
        assert!(emit_component(&mut out_both, &meta_both, true, &exports, &mut imp_both).is_ok());
        assert!(
            !out_both.contains("_is(")
                && !out_both.contains("_ix(")
                && !out_both.contains("_pt("),
            "ssr_only_html root must emit no i18n or static _pt for labels before/after raw:\n{out_both}"
        );
        assert!(
            out_both.contains("const v=_vw(rt,s,void 0,2,0,0,_p0_r);")
                && out_both.contains("v.rw=new Array(1);")
                && out_both.contains("v.t[0]=_rr0[0];v.rw[0]=")
                && out_both.contains("v.t[1]=_e[1];")
                && out_both.contains("_raw(v.t[0],v.rw[0],_s(_r(h,\"raw\")),v);")
                && out_both.contains("_sa(v.t[1],\"class\",_r(h,\"cls\"));")
                && !out_both.contains("v.t[2]="),
            "the raw range and attribute should use compact, correctly remapped targets:\n{out_both}"
        );
    }

    #[test]
    fn ssr_only_root_preserves_mixed_live_and_path_messages_and_inactive_blocks_adjacent_to_raw() {
        let json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["raw", "count", "user", "show"],
            "tr": ["raw", "count", "user", "show"],
            "tx": [
                [[1, 0, 0], [0], 1],
                [[1, 0, 1], [{"m": {"key": "after.live", "args": []}}, " ", 1]],
                [[1, 0, 2], [{"m": {"key": "after.path", "args": [{"name": "u", "value": {"Path": "user"}}]}}]]
            ],
            "c": [[[[0], [3]], 0, [1, 0, 3], 4]],
            "b": [
                {
                    "h": "<p></p>",
                    "l": [2, 0],
                    "tx": [
                        [[1, 0, 0], [0], 1],
                        [[1, 0, 1], [{"m": {"key": "block.static", "args": []}}]]
                    ],
                    "dp": {"raw": [0]}
                }
            ],
            "dp": {"raw": [0], "count": [1], "user": [2], "show": [3]}
        }"#;
        let Ok(mut meta) = parse_component_meta("raw-live", json) else {
            panic!("expected valid meta");
        };
        assert!(meta.assign_messages(true).is_ok());
        assert_eq!(meta.i18n.messages.len(), 3);
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, true, &exports, &mut imports).is_ok());
        assert!(
            out.contains("const _i0=_is(")
                && out.contains("_ix(_i0,")
                && out.contains("_im(_i0,")
                && out.contains("_pt(v.t[1],")
                && out.contains("_pt(v.t[2],"),
            "mixed live sentence, path message, and inactive block static label must be preserved:\n{out}"
        );
    }

    #[test]
    fn scope_names_never_collide_between_inlined_components_and_lazy_fragment() {
        let json = r#"{
            "v": 8,
            "h": "<p>\u200b</p>",
            "l": [2, 0],
            "il": [[1, 0, [{"m": {"key": "shared.copy", "args": []}}]]]
        }"#;
        let Ok(mut meta_a) = parse_component_meta("comp-a", json) else {
            panic!("expected valid meta");
        };
        let Ok(mut meta_b) = parse_component_meta("comp-b", json) else {
            panic!("expected valid meta");
        };
        let Ok(mut meta_lz) = parse_component_meta("lazy-frag", json) else {
            panic!("expected valid meta");
        };
        assert!(meta_a.assign_messages(false).is_ok());
        assert!(meta_b.assign_messages(false).is_ok());
        assert!(meta_lz.assign_messages(false).is_ok());

        let mut combined = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        let externals = HashMap::new();
        let empty_global_externals = HashSet::new();
        let global_externals = HashSet::new();
        let mut pools = SharedFnPools::default();
        assert!(emit_component_indexed(
            &mut combined,
            &ComponentEmitSpec {
                ci: 1,
                meta: &meta_a,
                ssr_only_html: false,
                exported_blocks: &exports,
                empty_global_externals: &empty_global_externals,
                global_externals: &global_externals,
            },
            &mut pools,
            &mut imports,
        )
        .is_ok());
        assert!(emit_component_indexed(
            &mut combined,
            &ComponentEmitSpec {
                ci: 2,
                meta: &meta_b,
                ssr_only_html: false,
                exported_blocks: &exports,
                empty_global_externals: &empty_global_externals,
                global_externals: &global_externals,
            },
            &mut pools,
            &mut imports,
        )
        .is_ok());
        assert!(emit_lazy_fragment(
            &mut combined,
            &LazyFragmentEmitSpec {
                meta: &meta_lz,
                root_start_ns: HtmlStartNs::Html,
                external_blocks: &externals,
                owner_blocks: None,
                empty_global_externals: &empty_global_externals,
                global_externals: &global_externals,
            },
            &mut pools,
            &mut imports,
        )
        .is_ok());

        assert!(combined.contains("const _i1=_is("), "{combined}");
        assert!(combined.contains("const _i2=_is("), "{combined}");
        assert!(combined.contains("const _ilz=_is("), "{combined}");
        assert!(combined.contains("_ix(_i1,0)"), "{combined}");
        assert!(combined.contains("_ix(_i2,0)"), "{combined}");
        assert!(combined.contains("_ix(_ilz,0)"), "{combined}");
    }

    #[test]
    fn nonlocalized_component_emits_zero_i18n_helpers() {
        let json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["title"],
            "tr": ["title"],
            "tx": [[[1, 0, 0], [0]]],
            "dp": {"title": [0]}
        }"#;
        let Ok(mut meta) = parse_component_meta("plain-card", json) else {
            panic!("expected valid meta");
        };
        assert!(meta.assign_messages(false).is_ok());
        assert!(meta.i18n.id.is_empty());

        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());
        let mut imp_js = String::new();
        imports.emit_import(&mut imp_js, "@microsoft/webui-framework/aot-runtime.js");
        assert!(
            !out.contains("_is(")
                && !out.contains("_ix(")
                && !out.contains("_im(")
                && !out.contains("_ii(")
                && !out.contains("_il(")
                && !imp_js.contains("_is")
                && !imp_js.contains("_ix")
                && !imp_js.contains("_im")
                && !imp_js.contains("_ii")
                && !imp_js.contains("_il"),
            "nonlocalized output must have zero i18n overhead: {imp_js}\n{out}"
        );
    }

    #[test]
    fn lazy_external_cond_descent_reconciles_empty_ssr_wc_marker_and_forwards_dirty_key() {
        let json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["open", "value"],
            "tr": ["open", "value"],
            "c": [
                [[[0], [0]], "demo-host::lazy:@0", [1, 0, 0], 4]
            ],
            "dp": {
                "open": [0],
                "value": [-1]
            }
        }"#;
        let Ok(meta) = parse_component_meta("demo-host", json) else {
            panic!("expected valid meta");
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        assert!(
            out.contains(
                "if(v.cd[0]?.nodeType===8&&v.cd[0].data===\"wc\"&&(!rk||_hs(h,s,\"open\"))){_cond(h,v,0,_t(_r(h,\"open\")),\"demo-host::lazy:@0\",rk,fl,\"value\");}else _dc(h,v,0,\"value\",rk,fl);"
            ),
            "expected empty-SSR wc reconciliation with forwarded dirty key for lazy cond descent: {out}"
        );
    }

    #[test]
    fn lazy_external_cond_multi_key_descent_factors_wc_helper_with_key_param() {
        let json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["open", "a", "b"],
            "tr": ["open", "a", "b"],
            "c": [
                [[[0], [0]], "demo-host::lazy:@0", [1, 0, 0], 4]
            ],
            "dp": {
                "open": [0],
                "a": [-1],
                "b": [-1]
            }
        }"#;
        let Ok(meta) = parse_component_meta("demo-host", json) else {
            panic!("expected valid meta");
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        assert!(
            out.contains(
                "const _wc0=_k=>{if(v.cd[0]?.nodeType===8&&v.cd[0].data===\"wc\"&&(!rk||_hs(h,s,\"open\"))){_cond(h,v,0,_t(_r(h,\"open\")),\"demo-host::lazy:@0\",rk,fl,_k);}else _dc(h,v,0,_k,rk,fl);};"
            ),
            "expected factored _wc0 helper forwarding _k for multi-key lazy descent: {out}"
        );
        assert!(
            out.contains("_wc0(\"a\");") && out.contains("_wc0(\"b\");"),
            "expected both keys to call _wc0: {out}"
        );
    }

    #[test]
    fn emits_global_events_with_negative_targets_and_skips_dom_layout_when_global_only() {
        let json = r#"{
            "v": 8,
            "h": "<p>static</p>",
            "l": [2, 0],
            "p": ["open", "track"],
            "tr": ["open", "track"],
            "c": [
                [[[0], [0]], 0, [0, 1, 0]],
                [[[0], [1]], 1, [0, 1, 1]]
            ],
            "eg": [
                ["resize", [["onResize", [["e"]], -3, 1]], 2]
            ],
            "dp": {
                "open": [0],
                "track": [1]
            },
            "b": [
                {
                    "h": "<div class=\"menu\">m</div>",
                    "l": [2, 0],
                    "eg": [
                        ["keydown", [["onKey", [["e"]], -2, 1]], 1]
                    ]
                },
                {
                    "h": "",
                    "l": [0],
                    "eg": [
                        ["blur", [["onBlur", [], -3]]]
                    ]
                }
            ]
        }"#;
        let Ok(meta) = parse_component_meta("global-panel", json) else {
            panic!("expected valid global event metadata");
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        // Root & conditional `_db` wire specs carry -3 (window) and -2 (document).
        assert!(
            out.contains("[-3,\"resize\",\"onResize\",1,2]"),
            "expected root window:resize.passive in _evs table: {out}"
        );
        assert!(
            out.contains("[-2,\"keydown\",\"onKey\",1,1]"),
            "expected <if> document:keydown.capture in _evs table: {out}"
        );
        assert!(
            out.contains("[-3,\"blur\",\"onBlur\",0,0]"),
            "expected empty <if> window:blur in _evs table: {out}"
        );
        // Conditional blocks with ONLY global events skip SSR layout (`0` in slot 2 of `_db` def)
        // and omit `needsEls` (flags bit 2 = 0).
        assert!(
            out.contains(
                "_db(\"<div class=menu>m</div>\",0,[0,0,0,0,0,0,0,[-2,\"keydown\",\"onKey\",1,1]])"
            ),
            "global-only <if> block must elide layout and element walk: {out}"
        );
        // Empty global-event <if> emits `_ah` prime on SSR hydration.
        assert!(
            out.contains("_ah(()=>{"),
            "expected _ah hydration prime for empty global-event <if>: {out}"
        );
        let mut imp = String::new();
        imports.emit_import(&mut imp, "r");
        assert!(imp.contains("_ah"), "expected _ah import: {imp}");
        assert!(
            !out.contains(",nb:1"),
            "component with global events must not emit nb:1: {out}"
        );
    }

    #[test]
    fn emits_global_event_inside_raw_html_block() {
        let json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["raw"],
            "tr": ["raw"],
            "tx": [[[1, 0, 0], [0], 1]],
            "eg": [
                ["resize", [["onResize", [["e"]], -3, 1]], 2]
            ],
            "dp": { "raw": [0] }
        }"#;
        let Ok(meta) = parse_component_meta("raw-global", json) else {
            panic!("expected valid raw + global event metadata");
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        // Single global event in raw-HTML block encodes window flag bit (8) | passive (2) = 10,
        // and wraps mount/hydrate in try/catch with `_dv(h,v,false)` cleanup.
        assert!(
            out.contains("_ev(h,v,void 0,\"resize\",\"onResize\",1,10,s);"),
            "expected inline _ev global window passive flags (10): {out}"
        );
        assert!(
            out.contains("}catch(_e){_dv(h,v,false);throw _e;}"),
            "expected _dv cleanup guard on raw-HTML block with global event: {out}"
        );
    }

    #[test]
    fn primes_negated_missing_or_and_localized_empty_global_event_conds_on_ssr() {
        let json = r#"{
            "v": 8,
            "h": "",
            "l": [1],
            "p": ["missing", "present", "open"],
            "tr": ["missing", "present", "open"],
            "c": [
                [[[1], [0]], 0, [0, 0, 0]],
                [[[0, 0, 0, -2, -1, 0, 1, 0, -2, 0], [0, 1]], 1, [0, 0, 1]],
                [[[0], [2]], 2, [0, 0, 2]]
            ],
            "dp": {
                "missing": [0, 1],
                "present": [1],
                "open": [2]
            },
            "b": [
                {
                    "h": "",
                    "l": [1],
                    "eg": [["resize", [["onNeg", [], -3]]]]
                },
                {
                    "h": "",
                    "l": [1],
                    "eg": [["blur", [["onOr", [], -3]]]]
                },
                {
                    "h": "&#x200b;",
                    "l": [1],
                    "il": [[0, 0, [{"m": {"key": "label", "args": [], "slot": 0}}]]],
                    "eg": [["focus", [["onI18n", [], -3]]]]
                }
            ]
        }"#;
        let mut meta = match parse_component_meta("edge-global", json) {
            Ok(meta) => meta,
            Err(err) => panic!("expected valid meta: {err}"),
        };
        assert!(meta.assign_messages(false).is_ok());
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        assert!(emit_component(&mut out, &meta, false, &exports, &mut imports).is_ok());

        // `!missing` and `present || missing` must NOT gate on `_hs(h,s,"missing")`
        // so genuinely absent server state keys still evaluate truthy at SSR hydration.
        assert!(
            out.contains("if(!_t(_r(h,\"missing\")))_cond(h,v,0,true,_b0_0,true);"),
            "expected unguarded !missing prime: {out}"
        );
        assert!(
            out.contains(
                "if((_t(_r(h,\"present\"))||_t(_r(h,\"missing\"))))_cond(h,v,1,true,_b0_1,true);"
            ),
            "expected unguarded || prime: {out}"
        );
        // Localized-only `&#x200b;` + `il` block must be classified as potentially empty and primed.
        assert!(
            out.contains("if(_t(_r(h,\"open\")))_cond(h,v,2,true,_b0_2,true);"),
            "expected localized-only global <if> prime: {out}"
        );
    }

    #[test]
    fn primes_text_only_and_lazy_external_empty_global_event_conds_on_ssr() {
        let json = r#"{
            "v": 8,
            "h": "",
            "l": [1],
            "p": ["textOpen", "status", "lazyOpen"],
            "tr": ["textOpen", "status", "lazyOpen"],
            "c": [
                [[[0], [0]], 0, [0, 0, 0]],
                [[[0], [2]], "host::lazy:@0", [0, 0, 1], 4]
            ],
            "dp": {
                "textOpen": [0],
                "status": [-1],
                "lazyOpen": [1]
            },
            "b": [
                {
                    "h": "",
                    "l": [1],
                    "tx": [[[0, 0, 0], [1]]],
                    "eg": [
                        ["focus", [["onFocus", [], -3]]]
                    ],
                    "dp": { "status": [0] }
                }
            ]
        }"#;
        let Ok(meta) = parse_component_meta("host", json) else {
            panic!("expected valid meta");
        };
        let mut empty_global_externals = HashSet::new();
        empty_global_externals.insert("host::lazy:@0".to_owned());
        let global_externals = empty_global_externals.clone();
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let exports = BTreeSet::new();
        let mut pools = SharedFnPools::default();
        assert!(emit_component_indexed(
            &mut out,
            &ComponentEmitSpec {
                ci: 0,
                meta: &meta,
                ssr_only_html: false,
                exported_blocks: &exports,
                empty_global_externals: &empty_global_externals,
                global_externals: &global_externals,
            },
            &mut pools,
            &mut imports,
        )
        .is_ok());

        assert!(
            out.contains("_cond(h,v,0,true,_b0_0,true);"),
            "text-only global-event <if> must be primed in _ah: {out}"
        );
        assert!(
            out.contains("_cond(h,v,1,true,\"host::lazy:@0\",true);"),
            "empty lazy global-event <if> must be primed in _ah: {out}"
        );
    }

    #[test]
    fn guards_raw_html_lazy_mount_and_hydrate_when_only_descendant_has_global_events() {
        // Parent lazy fragment root uses raw HTML (`tx` with `raw = true`) and has NO direct
        // global events, while child block `b[0]` binds `@window:resize`.
        let json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["rawHtml", "inner"],
            "tr": ["rawHtml", "inner"],
            "tx": [[[1, 0, 0], [0], 1]],
            "c": [[[[0], [1]], 0, [0, 0, 1]]],
            "dp": {
                "rawHtml": [-1],
                "inner": [0]
            },
            "b": [
                {
                    "h": "<span>child</span>",
                    "l": [2, 0],
                    "eg": [
                        ["resize", [["onResize", [], -3]]]
                    ]
                }
            ]
        }"#;
        let Ok(meta) = parse_component_meta("lazy-raw", json) else {
            panic!("expected valid meta");
        };
        let externals = HashMap::new();
        let empty_global_externals = HashSet::new();
        let global_externals = HashSet::new();
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let mut pools = SharedFnPools::default();
        assert!(emit_lazy_fragment(
            &mut out,
            &LazyFragmentEmitSpec {
                meta: &meta,
                root_start_ns: HtmlStartNs::Html,
                external_blocks: &externals,
                owner_blocks: None,
                empty_global_externals: &empty_global_externals,
                global_externals: &global_externals,
            },
            &mut pools,
            &mut imports,
        )
        .is_ok());

        let m_idx = out.find("function _m0_r(").expect("raw-HTML _m0_r");
        let y_idx = out.find("function _y0_r(").expect("raw-HTML _y0_r");
        let p_idx = out.find("function _p0_r(").expect("raw-HTML _p0_r");
        let mount_fn = &out[m_idx..y_idx];
        let hydrate_fn = &out[y_idx..p_idx];
        assert!(
            mount_fn.contains("}catch(_e){_dv(h,v,false);throw _e;}"),
            "expected _dv catch guard in raw-HTML _m0_r when descendant has global events: {mount_fn}"
        );
        assert!(
            hydrate_fn.contains("}catch(_e){_dv(h,v,false);throw _e;}"),
            "expected _dv catch guard in raw-HTML _y0_r when descendant has global events: {hydrate_fn}"
        );

        // Negative control: raw-HTML lazy fragment with NO global events anywhere must NOT emit `_dv` guard.
        let plain_json = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "p": ["rawHtml", "inner"],
            "tr": ["rawHtml", "inner"],
            "tx": [[[1, 0, 0], [0], 1]],
            "c": [[[[0], [1]], 0, [0, 0, 1]]],
            "dp": {
                "rawHtml": [-1],
                "inner": [0]
            },
            "b": [
                {
                    "h": "<span>child</span>",
                    "l": [2, 0]
                }
            ]
        }"#;
        let Ok(plain_meta) = parse_component_meta("lazy-plain", plain_json) else {
            panic!("expected valid plain meta");
        };
        let mut plain_out = String::new();
        let mut plain_imports = RuntimeImports::default();
        let mut plain_pools = SharedFnPools::default();
        assert!(emit_lazy_fragment(
            &mut plain_out,
            &LazyFragmentEmitSpec {
                meta: &plain_meta,
                root_start_ns: HtmlStartNs::Html,
                external_blocks: &externals,
                owner_blocks: None,
                empty_global_externals: &empty_global_externals,
                global_externals: &global_externals,
            },
            &mut plain_pools,
            &mut plain_imports,
        )
        .is_ok());
        assert!(
            !plain_out.contains("_dv("),
            "plain raw-HTML block without global events must not emit _dv guard: {plain_out}"
        );
    }
}
