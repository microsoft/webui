// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Per-component and per-block monomorphic ES module emitter for AOT client JS.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use crate::client::emit_leaf::emit_leaf_row_block;
use crate::client::expr::{
    emit_condition_expr, emit_event_arg_expr, emit_parts_expr, emit_path_expr,
    emit_path_spec_literal, emit_paths_known_guard_skip, ExprCtx, ExprFlags, HoistedGuard,
    RuntimeImports, ScopeCtx, ScopeLookup,
};
use crate::client::layout::{can_unroll_mount_html, html_may_have_custom_elements, LayoutTree};
use crate::client::parse_meta::{
    AttrBindingMeta, AttrOperand, AttrPart, BlockMeta, BlockRef, ComponentMeta, EventArg,
    EventBindingMeta, PathSpec, PlannedCond, RepeatMeta, RootEventMeta, ShadowDomConfig,
    TemplateSlot, TextRunMeta,
};
use crate::js_str::{push_js_string, push_prop_access};
use crate::CodegenError;

const RAW_MARKER_BOUNDARY_BASE: i32 = 0x4000_0000;
/// Cap unrolled `firstElementChild`/`nextElementSibling` chains to keep large
/// template blocks compact in JS source and V8 parse/bytecode heap.
const UNROLL_WALK_LIMIT: usize = 8;
/// Above this root-key count, prefer single-copy unified `_p` over `switch(k)`
/// with recursive `k===void 0` full-pass delegation to avoid repeating every key
/// string and emitting N recursive calls.
const MAX_SWITCH_DELEGATE_KEYS: usize = 5;

/// Per-block analyzed metadata across a single component.
struct BlockAnalysis {
    scope: ScopeCtx,
    is_leaf_row: bool,
    leaf_only: bool,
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
        if args.len() == 1 && matches!(args[0], EventArg::Event) {
            return "1".to_owned();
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
    };
    let mut body = String::with_capacity(1024);
    for bi in 0..meta.blocks.len() {
        let block = &meta.blocks[bi];
        let is_leaf = ctx.analysis[bi].is_leaf_row;
        let leaf_only = ctx.analysis[bi].leaf_only;
        if is_leaf {
            if let Some(bp) = &block.blueprint {
                emit_leaf_row_block(&mut body, (0, bi), block, bp, ctx.imports)?;
            }
        }
        if !leaf_only {
            let scope = ctx.analysis[bi].scope.clone();
            emit_general_block(&mut body, &mut ctx, Some(bi), block, &scope)?;
        }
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
    out.push_str(&body);
    out.push_str("const _lbs=[_h0_r");
    for (bi, analysis) in ctx.analysis.iter().enumerate() {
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
    };

    let mut body = String::with_capacity(2048);

    // Emit local blocks first so root/outer blocks can reference `_b{ci}_{bi}` directly.
    // Recursive blocks reference each other via function/const bindings (JS hoists `function`
    // and closures capture `const _b{ci}_{bi}` before runtime invocation).
    for bi in 0..spec.meta.blocks.len() {
        let block = &spec.meta.blocks[bi];
        let is_leaf = ctx.analysis[bi].is_leaf_row;
        let leaf_only = ctx.analysis[bi].leaf_only;
        if is_leaf {
            if let Some(bp) = &block.blueprint {
                emit_leaf_row_block(&mut body, (ctx.ci, bi), block, bp, ctx.imports)?;
            }
        }
        if !leaf_only {
            let scope = ctx.analysis[bi].scope.clone();
            emit_general_block(&mut body, &mut ctx, Some(bi), block, &scope)?;
        }
    }

    // Emit root section descriptor `_b{ci}_r`.
    emit_general_block(&mut body, &mut ctx, None, &spec.meta.root, &ScopeCtx::Root)?;

    // Flush event dispatchers before blocks.
    for disp in &ctx.event_dispatchers {
        out.push_str(disp);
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
        });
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
    block: &'a BlockMeta,
    scope: &'a ScopeCtx,
    suffix: &'a str,
    is_root: bool,
    root_events: &'a [RootEventMeta],
    attr_slots: Vec<usize>,
    unique_attr_targets: Vec<usize>,
    hoisted: Option<ActiveHoist>,
    share_wire: bool,
    wire_needs_elements: bool,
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
fn emit_general_block(
    out: &mut String,
    ctx: &mut CompEmitCtx<'_>,
    block_idx: Option<usize>,
    block: &BlockMeta,
    scope: &ScopeCtx,
) -> Result<(), CodegenError> {
    let suffix = match block_idx {
        None => "r".to_owned(),
        Some(bi) => bi.to_string(),
    };
    emit_general_block_with_suffix(out, ctx, (&suffix, block_idx.is_none()), block, scope)
}

fn emit_general_block_with_suffix(
    out: &mut String,
    ctx: &mut CompEmitCtx<'_>,
    target: (&str, bool),
    block: &BlockMeta,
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

    // 100%-static non-root blocks reuse the shared `_stb` runtime factory instead of
    // emitting 3 per-block functions (~420 B + 3 V8 SharedFunctionInfo closures).
    let is_pure_static = !is_root
        && !ssr_only_html
        && block.texts.is_empty()
        && block.attrs.is_empty()
        && block.conds.is_empty()
        && block.repeats.is_empty()
        && block.events.is_empty()
        && block.refs.is_empty()
        && block.skip_mode != 3;
    if is_pure_static {
        ctx.imports.need("_stb");
        if html_may_have_custom_elements(&block.html) {
            let _ = writeln!(out, "const _b{ci}_{suffix}=_stb(_h{ci}_{suffix},1);");
        } else {
            let _ = writeln!(out, "const _b{ci}_{suffix}=_stb(_h{ci}_{suffix});");
        }
        return Ok(());
    }

    let needed = collect_needed_elements(block);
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
    let simple_ssr_eligible = !block.has_raw_text()
        && block.conds.is_empty()
        && block.repeats.is_empty()
        && unroll_within_limit;
    let share_wire = !ssr_only_html && wire_count >= 2 && (!simple_ssr_eligible || wire_count >= 3);
    let use_simple_ssr = simple_ssr_eligible && !share_wire;
    let wire_needs_elements = block.has_inner_bindings() && !needed.is_empty();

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

    let (attr_slots, unique_attr_targets) = build_attr_slots(block);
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
    ToggleDescend,
    Cascade,
    Unified(&'a [String]),
}

#[derive(Clone, Copy)]
enum RepeatFullArg {
    AlwaysTrue,
    Flag,
    Unified,
}

impl<'a, 'b> SectionEmit<'a, 'b> {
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
        let c_len = block.conds.len();
        let r_len = block.repeats.len();

        let _ = writeln!(out, "function _m{ci}_{suffix}(h,s,pr,ct){{");
        out.push_str("  const _d=h.ownerDocument;\n");
        let _ = writeln!(
            out,
            "  const _r=_clf(_h{ci}_{suffix},_d,ct,{});",
            usize::from(has_ce)
        );
        let _ = writeln!(
            out,
            "  const v=_vw(_r,s,pr,{tc},{c_len},{r_len},_p{ci}_{suffix});"
        );

        if block.has_inner_bindings() {
            if let (Some(ref lt), Some(ref cl)) = (&tree, &closure) {
                self.emit_unrolled_walk(out, lt, cl, false);
            } else if !needed.is_empty() {
                self.ctx.imports.need("_els");
                out.push_str("  const _e=_els(_r);\n");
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
            all_slots.push((c.slot, SlotKind::Cond(i)));
        }
        for (i, r) in block.repeats.iter().enumerate() {
            all_slots.push((r.slot, SlotKind::Repeat(i)));
        }

        if !all_slots.is_empty() {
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
                            self.emit_repeat_init(
                                out,
                                (i, can_unroll),
                                &p_expr,
                                &format!("_ra{i}"),
                            )?;
                        }
                    }
                }
                out.push_str("  }\n");
            }
        }

        for (slot, &target) in self.unique_attr_targets.iter().enumerate() {
            let el = el_ref(target, can_unroll, "_r", "_e");
            if target == 0 {
                let _ = writeln!(out, "  if({el}?.nodeType===1)v.t[{}]={el};", tx_len + slot);
            } else {
                let _ = writeln!(out, "  v.t[{}]={el};", tx_len + slot);
            }
        }

        self.emit_wire_events_and_refs(out, can_unroll, "_r");

        if !self.is_root {
            self.ctx.imports.need("_cn");
            out.push_str("  v.n=_cn(_r);\n");
            let _ = writeln!(out, "  _p{ci}_{suffix}(h,v,s,void 0,false);");
            if c_len > 0 || r_len > 0 {
                self.ctx.imports.need("_rc");
                out.push_str("  if(ct&&ct!==_r)_rc(v,_r,ct);\n");
            } else {
                out.push_str("  if(ct)v.c=ct;\n");
            }
        }
        out.push_str("  return v;\n}\n");
        Ok(())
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
        let c_len = block.conds.len();
        let r_len = block.repeats.len();

        let _ = writeln!(out, "function _y{ci}_{suffix}(h,rt,s,rs,re){{");
        let _ = writeln!(
            out,
            "  const v=_vw(rt,s,void 0,{tc},{c_len},{r_len},_p{ci}_{suffix});"
        );

        if !block.has_inner_bindings() {
            self.emit_wire_events_and_refs(out, true, "rt");
            if !self.is_root {
                out.push_str("  if(rs)v.n=_rn(rs,re,v);\n");
            }
            out.push_str("  return v;\n}\n");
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
            self.emit_wire_events_and_refs(&mut body, true, "rt");
        } else {
            self.ctx.imports.need("_ssi");
            let need_flags: u8 = u8::from(c_len > 0)
                | (u8::from(r_len > 0) << 1)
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
                                c_len * 2,
                                (mb - 1) * 2
                            ))
                        } else if mb < 0 {
                            Some(format!(
                                "_si.r.length==={}?_si.r[{}].start:null",
                                r_len,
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

            self.emit_hydrate_attrs(&mut body, false, &mut flags)?;

            if c_len > 0 || r_len > 0 {
                self.ctx.imports.need("_rm");
                body.push_str("  const _st=[];\n");
                if c_len > 0 {
                    let _ = writeln!(
                        &mut body,
                        "    const _cm=_si.c.length==={}?_si.c:null;",
                        c_len * 2
                    );
                    if c_len >= 3 {
                        self.ctx.imports.need("_hcs");
                        body.push_str("    _hcs(h,v,_cm,_e,rt,s,rs,re,_st,[");
                        for (i, c) in block.conds.iter().enumerate() {
                            if i > 0 {
                                body.push(',');
                            }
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
                        for (i, c) in block.conds.iter().enumerate() {
                            let _ = write!(&mut body, "    _hc(h,v,{i},");
                            emit_block_target_expr(
                                &mut body,
                                ci,
                                &c.target,
                                self.ctx.external_blocks,
                            );
                            let _ = writeln!(
                                &mut body,
                                ",_cm,_e,rt,s,rs,re,{},{},_st);",
                                c.slot.parent, c.slot.before
                            );
                        }
                    }
                }
                if r_len > 0 {
                    let _ = writeln!(
                        &mut body,
                        "    const _rmk=_si.r.length==={r_len}?_si.r:null;"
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
                        if let Some(bi) = leaf_bi {
                            self.ctx.imports.need("_hrf");
                            let _ = write!(
                                &mut body,
                                "    _hrf(h,v,{i},_lf{ci}_{bi},{key_fn},_rmk?.[{i}],_e,rt,s,rs,re,{},{},",
                                rep.slot.parent, rep.slot.before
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
                                ",{key_fn},_rmk?.[{i}],_e,rt,s,rs,re,{},{},",
                                rep.slot.parent, rep.slot.before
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
                self.emit_wire_events_and_refs(&mut body, false, "rt");
                body.push_str("  _rm(_st);\n");
            } else {
                self.emit_wire_events_and_refs(&mut body, false, "rt");
            }
        }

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
        let mut assigned_slots = vec![false; self.unique_attr_targets.len()];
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
            if g.target == 0 {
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
        if self.wire_needs_elements {
            let _ = writeln!(out, "function _w{ci}_{suffix}(h,v,s,rt,_e){{");
        } else {
            let _ = writeln!(out, "function _w{ci}_{suffix}(h,v,s,rt){{");
        }
        self.emit_wire_events_and_refs_inline(out, false, "rt");
        out.push_str("}\n");
    }

    fn emit_wire_events_and_refs(&mut self, out: &mut String, unrolled: bool, root_var: &str) {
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
        self.emit_wire_events_and_refs_inline(out, unrolled, root_var);
    }

    fn emit_wire_events_and_refs_inline(
        &mut self,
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
        if total_listeners > 0 {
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

        let _ = writeln!(out, "function _p{ci}_{suffix}(h,v,s,k,rk,fl){{");
        if tx_len == 0 && a_len == 0 && c_len == 0 && r_len == 0 {
            out.push_str("}\n");
            return Ok(());
        }

        let depth0_sv = depth0_scope_var(self.scope);
        let mut flags = ExprFlags {
            allow_sv: depth0_sv.is_some(),
            ..ExprFlags::default()
        };
        let mut body = String::new();

        if !self.is_root {
            self.ctx.imports.need("_sk");
            body.push_str("  if(h.$us&&s&&!_sk(s))return;\n");
        }

        if block.deps.is_empty() {
            if self.is_root {
                body.push_str("  if(k!==void 0)return;\n");
            }
            self.emit_patch_all(&mut body, depth0_sv, &mut flags)?;
        } else if block.deps.len() <= MAX_SWITCH_DELEGATE_KEYS && can_delegate_full_pass(block) {
            self.emit_patch_switch(&mut body, &mut flags)?;
        } else {
            self.emit_patch_unified(&mut body, &mut flags)?;
        }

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
        body: &mut String,
        depth0_sv: Option<&str>,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let total = self.block.texts.len()
            + self.block.attrs.len()
            + self.block.conds.len()
            + self.block.repeats.len();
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
            }
        }
        for i in 0..self.block.texts.len() {
            body.push_str("  ");
            self.emit_patch_text_stmt(body, i, flags)?;
            body.push('\n');
        }
        for i in 0..self.block.attrs.len() {
            body.push_str("  ");
            self.emit_patch_attr_stmt(body, i, true, flags)?;
            body.push('\n');
        }
        for i in 0..self.block.conds.len() {
            body.push_str("  ");
            self.emit_patch_cond_stmt(body, i, CondPatchMode::Cascade, flags)?;
            body.push('\n');
        }
        for i in 0..self.block.repeats.len() {
            body.push_str("  ");
            self.emit_patch_repeat_stmt(body, i, RepeatFullArg::AlwaysTrue, flags)?;
            body.push('\n');
        }
        self.hoisted = None;
        Ok(())
    }

    fn emit_patch_descents(
        &mut self,
        body: &mut String,
        descents: &[usize],
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let c_len = self.block.conds.len();
        for &k_desc in descents.iter().rev() {
            if k_desc < c_len {
                let is_empty_body = match &self.block.conds[k_desc].target {
                    BlockRef::Local(cb_idx) => self
                        .ctx
                        .meta
                        .blocks
                        .get(*cb_idx)
                        .is_some_and(|b| b.html.is_empty()),
                    BlockRef::Owner(_) | BlockRef::External(_) => false,
                };
                if is_empty_body {
                    body.push_str("        if(v.cd[");
                    let _ = write!(
                        body,
                        "{k_desc}]?.nodeType===8&&v.cd[{k_desc}].data===\"wc\"){{"
                    );
                    self.emit_patch_cond_stmt(body, k_desc, CondPatchMode::Toggle, flags)?;
                    body.push_str("}else ");
                } else {
                    body.push_str("        ");
                }
                self.ctx.imports.need("_dc");
                let _ = writeln!(body, "_dc(h,v,{k_desc},k,rk,fl);");
            } else {
                self.ctx.imports.need("_dr");
                let _ = writeln!(body, "        _dr(h,v,{},k,rk,fl);", k_desc - c_len);
            }
        }
        Ok(())
    }

    fn emit_patch_switch(
        &mut self,
        body: &mut String,
        flags: &mut ExprFlags,
    ) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let suffix = self.suffix;
        let block = self.block;
        let tx_len = block.texts.len();
        let attr_end = tx_len + block.attrs.len();
        let cond_end = attr_end + block.conds.len();
        let cond_desc_end = cond_end + block.conds.len();

        body.push_str("  if(k===void 0){\n");
        for (root_key, slots) in &block.deps {
            if slots.iter().any(|&s| s >= 0) {
                let _ = write!(body, "    _p{ci}_{suffix}(h,v,s,");
                push_js_string(body, root_key);
                body.push_str(",rk,true);\n");
            }
        }
        body.push_str("    return;\n  }\n  switch(k){\n");

        for (root_key, slots) in &block.deps {
            body.push_str("      case ");
            push_js_string(body, root_key);
            body.push_str(":\n");
            let mut descents: Vec<usize> = Vec::new();
            let mut positives: Vec<usize> = Vec::new();
            for &slot in slots {
                if slot < 0 {
                    descents.push(usize::try_from(!slot).unwrap_or(0));
                } else {
                    positives.push(usize::try_from(slot).unwrap_or(0));
                }
            }
            let canonical_pos = |s_idx: usize| -> usize {
                if s_idx < attr_end {
                    s_idx
                } else if s_idx < cond_desc_end {
                    attr_end
                        + (s_idx
                            - if s_idx >= cond_end {
                                cond_end
                            } else {
                                attr_end
                            })
                } else {
                    attr_end + block.conds.len() + (s_idx - cond_desc_end)
                }
            };
            let hoist_key = descents.is_empty()
                && positives.len() >= 2
                && positives.iter().all(|&s_idx| {
                    slot_requires_single_key(
                        block,
                        &self.ctx.meta.paths,
                        canonical_pos(s_idx),
                        root_key,
                    )
                });
            let mut close_partial_brace = false;
            if hoist_key {
                self.ctx.imports.need("_hs");
                body.push_str("        if(rk&&!_hs(h,s,");
                push_js_string(body, root_key);
                body.push_str("))break;\n");
                self.hoisted = Some(ActiveHoist::Single(root_key.clone()));
            } else if descents.is_empty()
                && positives.len() >= 2
                && can_hoist_partial_group(
                    block,
                    &self.ctx.meta.paths,
                    positives.iter().map(|&s| canonical_pos(s)),
                    root_key,
                )
            {
                close_partial_brace = self.begin_partial_hoist(body, root_key, flags, true);
            }
            for s_idx in positives {
                body.push_str("        ");
                if s_idx < tx_len {
                    self.emit_patch_text_stmt(body, s_idx, flags)?;
                } else if s_idx < attr_end {
                    self.emit_patch_attr_stmt(body, s_idx - tx_len, true, flags)?;
                } else if s_idx < cond_desc_end {
                    let descend = s_idx >= cond_end;
                    let ci_idx = s_idx - if descend { cond_end } else { attr_end };
                    let mode = if descend {
                        CondPatchMode::ToggleDescend
                    } else {
                        CondPatchMode::Toggle
                    };
                    self.emit_patch_cond_stmt(body, ci_idx, mode, flags)?;
                } else {
                    self.emit_patch_repeat_stmt(
                        body,
                        s_idx - cond_desc_end,
                        RepeatFullArg::Flag,
                        flags,
                    )?;
                }
                body.push('\n');
            }
            self.hoisted = None;
            flags.hoisted_obj = None;
            if close_partial_brace {
                body.push_str("        }\n");
            }
            self.emit_patch_descents(body, &descents, flags)?;
            body.push_str("        break;\n");
        }
        body.push_str("  }\n");
        Ok(())
    }

    /// Single-copy patch emitter for blocks with multi-key or scope-only bindings:
    /// emits every text/attr/cond/repeat binding once instead of duplicating across
    /// every matching `switch` case plus a full-pass fallthrough.
    fn emit_patch_unified(
        &mut self,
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
                    descents.push(usize::try_from(!slot).unwrap_or(0));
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

        body.push_str("  const _f=k===void 0;\n");

        let mut i = 0usize;
        while i < total {
            let keys = slot_keys[i].as_slice();
            let mut end = i + 1;
            while end < total && slot_keys[end].as_slice() == keys {
                end += 1;
            }
            let hoist_key = if keys.len() == 1 && end - i >= 2 {
                let single = keys[0].as_str();
                (i..end)
                    .all(|c| slot_requires_single_key(block, &self.ctx.meta.paths, c, single))
                    .then_some(single)
            } else {
                None
            };
            let mut close_partial_brace = false;
            if let Some(hk) = hoist_key {
                self.ctx.imports.need("_hs");
                body.push_str("  if((_f||k===");
                push_js_string(body, hk);
                body.push_str(")&&(!rk||_hs(h,s,");
                push_js_string(body, hk);
                body.push_str("))){\n");
                self.hoisted = Some(ActiveHoist::Single(hk.to_owned()));
            } else {
                body.push_str("  if(_f");
                for key in keys {
                    body.push_str("||k===");
                    push_js_string(body, key);
                }
                body.push_str("){\n");
                if keys.len() == 1
                    && end - i >= 2
                    && can_hoist_partial_group(block, &self.ctx.meta.paths, i..end, &keys[0])
                {
                    close_partial_brace = self.begin_partial_hoist(body, &keys[0], flags, false);
                }
            }
            for canonical in i..end {
                body.push_str("    ");
                if canonical < tx_len {
                    self.emit_patch_text_stmt(body, canonical, flags)?;
                } else if canonical < attr_end {
                    self.emit_patch_attr_stmt(body, canonical - tx_len, true, flags)?;
                } else if canonical < attr_end + c_len {
                    let ci_idx = canonical - attr_end;
                    self.emit_patch_cond_stmt(
                        body,
                        ci_idx,
                        CondPatchMode::Unified(&cond_desc_keys[ci_idx]),
                        flags,
                    )?;
                } else {
                    self.emit_patch_repeat_stmt(
                        body,
                        canonical - attr_end - c_len,
                        RepeatFullArg::Unified,
                        flags,
                    )?;
                }
                body.push('\n');
            }
            self.hoisted = None;
            flags.hoisted_obj = None;
            if close_partial_brace {
                body.push_str("    }\n");
            }
            body.push_str("  }\n");
            i = end;
        }

        if !descent_cases.is_empty() {
            body.push_str("  if(!_f)switch(k){\n");
            for (root_key, descents) in &descent_cases {
                body.push_str("    case ");
                push_js_string(body, root_key);
                body.push_str(":\n");
                self.emit_patch_descents(body, descents, flags)?;
                body.push_str("      break;\n");
            }
            body.push_str("  }\n");
        }
        Ok(())
    }

    fn begin_partial_hoist(
        &mut self,
        body: &mut String,
        root: &str,
        flags: &mut ExprFlags,
        in_switch: bool,
    ) -> bool {
        let indent = if in_switch { "        " } else { "    " };
        let lookup = self.scope.has_scope_var(root);
        let obj_var = match lookup {
            ScopeLookup::Host => "_o",
            ScopeLookup::OwnFrame | ScopeLookup::OuterFrame(0) if flags.allow_sv => "_sv",
            _ => return false,
        };
        self.ctx.imports.need("_hk");
        body.push_str(indent);
        if in_switch {
            body.push_str("{const _u=!rk?2:_hk(h,s,");
            push_js_string(body, root);
            body.push_str(");if(!_u)break;\n");
        } else {
            body.push_str("const _u=!rk?2:_hk(h,s,");
            push_js_string(body, root);
            body.push_str(");if(_u){\n");
        }
        if obj_var == "_o" {
            self.ctx.imports.need("_ro");
            body.push_str(indent);
            body.push_str("const _o=_ro(h,");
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
        true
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
        let ci = self.ctx.ci;
        let c = &self.block.conds[idx];
        self.ctx.imports.need("_cond");
        self.emit_known_if_prefix(out, &c.cond.paths)?;
        let _ = write!(out, "_cond(h,v,{idx},");
        let mut ec = self.expr_ctx(flags);
        emit_condition_expr(out, &c.cond, &mut ec)?;
        out.push(',');
        emit_block_target_expr(out, ci, &c.target, self.ctx.external_blocks);
        match mode {
            CondPatchMode::Toggle => out.push_str(",rk,fl?1:0,void 0,fl);"),
            CondPatchMode::ToggleDescend => out.push_str(",rk,fl?1:0,k,fl);"),
            CondPatchMode::Cascade => out.push_str(",rk,1,void 0,true);"),
            CondPatchMode::Unified(desc_keys) => {
                out.push_str(",rk,_f||fl?1:0,");
                if desc_keys.is_empty() {
                    out.push_str("void 0");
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
        }
        Ok(())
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
            RepeatFullArg::Flag => "fl",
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
                    if segs.len() == 2 && segs[1] != "length" {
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

fn can_delegate_full_pass(block: &BlockMeta) -> bool {
    if block.deps.is_empty() {
        return false;
    }
    let tx_len = block.texts.len();
    let a_len = block.attrs.len();
    let c_len = block.conds.len();
    let r_len = block.repeats.len();
    let total = tx_len + a_len + c_len + r_len;
    if total == 0 {
        return false;
    }
    let attr_end = tx_len + a_len;
    let cond_end = attr_end + c_len;
    let cond_desc_end = cond_end + c_len;
    let mut counts = vec![0u8; total];
    for slots in block.deps.values() {
        for &slot in slots {
            if slot < 0 {
                continue;
            }
            let s = usize::try_from(slot).unwrap_or(usize::MAX);
            let canonical = if s < attr_end {
                s
            } else if s < cond_desc_end {
                let ci = s - if s >= cond_end { cond_end } else { attr_end };
                attr_end + ci
            } else if s - cond_desc_end < r_len {
                attr_end + c_len + (s - cond_desc_end)
            } else {
                return false;
            };
            counts[canonical] = counts[canonical].saturating_add(1);
        }
    }
    counts.iter().all(|&c| c == 1)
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
    if flags.uses_tmp {
        Ok(format!("v=>{{let _a;return {expr};}}"))
    } else {
        Ok(format!("v=>{expr}"))
    }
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
    if !meta.root.deps.is_empty() {
        out.push_str(",dk:[");
        for (i, k) in meta.root.deps.keys().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, k);
        }
        out.push(']');
        let tx_len = meta.root.texts.len();
        let a_len = meta.root.attrs.len();
        let c_len = meta.root.conds.len();
        let cond_end = tx_len + a_len + c_len;
        let cond_desc_end = cond_end + c_len;
        let mut next_gid = 0usize;
        let mut group_by_slots: HashMap<&[isize], usize> = HashMap::new();
        let mut groups: Vec<usize> = Vec::with_capacity(meta.root.deps.len());
        for slots in meta.root.deps.values() {
            // Keys whose root patch arm forwards `k` into a child view (`_dc`/`_dr`
            // via negative slots, or `ToggleDescend` via `cond_end..cond_desc_end`)
            // dispatch dynamically on `k` inside child blocks and MUST NOT be merged
            // into a shared `dg` wildcard deduplication group.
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
        if next_gid < groups.len() {
            out.push_str(",dg:[");
            for (i, gid) in groups.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{gid}");
            }
            out.push(']');
        }
    }

    // List all static HTML boxes owned by this component so `registerAotTemplates`
    // freezes and registers every box up front under the `'webui'` Trusted Types policy.
    out.push_str(",bs:[_h");
    let _ = write!(out, "{ci}_r");
    for (bi, analysis) in ctx.analysis.iter().enumerate() {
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
