// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Per-component and per-block monomorphic ES module emitter for AOT client JS.

use std::collections::{hash_map::Entry, BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use crate::client::expr::{
    emit_condition_expr, emit_event_arg_expr, emit_parts_expr, emit_path_expr,
    emit_path_spec_literal, emit_paths_known_guard, ExprCtx, RuntimeImports, ScopeCtx,
};
use crate::client::parse_meta::{
    can_unroll_mount_html, html_may_have_custom_elements, AttrBindingMeta, AttrOperand, AttrPart,
    BlockMeta, BlueprintMeta, ComponentMeta, EventArg, EventBindingMeta, LayoutTree, PathSpec,
    RootEventMeta, ShadowDomConfig, TemplateSlot, TextRunMeta,
};
use crate::js_str::{push_js_string, push_prop_access};
use crate::CodegenError;

const RAW_MARKER_BOUNDARY_BASE: i32 = 0x4000_0000;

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
    analysis: Vec<BlockAnalysis>,
    imports: &'a mut RuntimeImports,
    /// Deduplicated static event dispatcher functions emitted before the component.
    event_dispatchers: Vec<String>,
    event_dispatcher_map: HashMap<String, usize>,
}

impl<'a> CompEmitCtx<'a> {
    fn intern_event_dispatcher(&mut self, args: &[EventArg], scope: &ScopeCtx) -> String {
        if args.is_empty() {
            return "0".to_owned();
        }
        if args.len() == 1 && matches!(args[0], EventArg::Event) {
            return "1".to_owned();
        }
        let mut uses_tmp = false;
        let mut args_js = String::new();
        for arg in args {
            args_js.push(',');
            emit_event_arg_expr(&mut args_js, arg, scope, self.imports, &mut uses_tmp);
        }
        let body = if uses_tmp {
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

/// Emit all helper functions, block descriptors, and the top-level component
/// descriptor `const _c{ci} = { ... };` for one component.
pub(crate) fn emit_component(
    out: &mut String,
    ci: usize,
    meta: &ComponentMeta,
    ssr_only_html: bool,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    let analysis = analyze_blocks(meta);
    let mut ctx = CompEmitCtx {
        ci,
        meta,
        ssr_only_html,
        analysis,
        imports,
        event_dispatchers: Vec::new(),
        event_dispatcher_map: HashMap::new(),
    };

    let mut body = String::with_capacity(2048);

    // Emit local blocks first so root/outer blocks can reference `_b{ci}_{bi}` directly.
    // Recursive blocks reference each other via function/const bindings (JS hoists `function`
    // and closures capture `const _b{ci}_{bi}` before runtime invocation).
    for bi in 0..meta.blocks.len() {
        let block = &meta.blocks[bi];
        let is_leaf = ctx.analysis[bi].is_leaf_row;
        let leaf_only = ctx.analysis[bi].leaf_only;
        if is_leaf {
            if let Some(bp) = &block.blueprint {
                emit_leaf_row_block(&mut body, &mut ctx, bi, block, bp)?;
            }
        }
        if !leaf_only {
            let scope = ctx.analysis[bi].scope.clone();
            emit_general_block(&mut body, &mut ctx, Some(bi), block, &scope)?;
        }
    }

    // Emit root section descriptor `_b{ci}_r`.
    emit_general_block(&mut body, &mut ctx, None, &meta.root, &ScopeCtx::Root)?;

    // Flush event dispatchers before blocks.
    for disp in &ctx.event_dispatchers {
        out.push_str(disp);
    }
    out.push_str(&body);

    // Emit component descriptor `_c{ci}`.
    emit_component_descriptor(out, &mut ctx, ssr_only_html)?;
    Ok(())
}

/// Iteratively analyze lexical scopes and leaf-row eligibility for all blocks in a component
/// using an O(V + E) monotone lattice (at most 3 state transitions per block, zero chain explosion).
fn analyze_blocks(meta: &ComponentMeta) -> Vec<BlockAnalysis> {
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
    let mut in_queue_root = true;
    let mut in_queue = vec![false; count];

    while let Some(sec) = queue.pop() {
        let (block, cur_body_chain, parent_foreign) = match sec {
            None => {
                in_queue_root = false;
                (&meta.root, Some(Vec::new()), false)
            }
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
            let bi = c.block_index;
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
            let bi = r.block_index;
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
                Some(Some(existing)) if existing != &r.item_var => {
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
    let _ = in_queue_root;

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
        let leaf_only = is_leaf_row && !used_by_cond[bi];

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

/// Emit an ultra-fast monomorphic single-object leaf `<for>` row spec `_lf{ci}_{bi}`.
fn emit_leaf_row_block(
    out: &mut String,
    ctx: &mut CompEmitCtx<'_>,
    bi: usize,
    block: &BlockMeta,
    bp: &BlueprintMeta,
) -> Result<(), CodegenError> {
    let ci = ctx.ci;
    ctx.imports.need("_el");
    ctx.imports.need("_U");
    if !bp.tx_s.is_empty() {
        ctx.imports.need("_ft");
    }

    // Deduplicate item property reads across text and attr slots.
    let mut prop_names: Vec<String> = Vec::new();
    let mut prop_idx_map: HashMap<String, usize> = HashMap::new();
    let mut intern_prop = |name: &str| -> usize {
        if let Some(&idx) = prop_idx_map.get(name) {
            return idx;
        }
        let idx = prop_names.len();
        prop_idx_map.insert(name.to_owned(), idx);
        prop_names.push(name.to_owned());
        idx
    };

    let tx_props: Vec<usize> = bp.tk.iter().map(|k| intern_prop(k)).collect();
    let attr_props: Vec<usize> = bp.ak.iter().map(|k| intern_prop(k)).collect();

    // Determine which distinct prop indices need string/text caching vs bool caching.
    let mut prop_needs_str = vec![false; prop_names.len()];
    let mut prop_needs_bool: Vec<(bool, bool)> = vec![(false, false); prop_names.len()]; // (normal, inverted)
    for &pi in &tx_props {
        prop_needs_str[pi] = true;
    }
    for (j, &pi) in attr_props.iter().enumerate() {
        match bp.am.get(j).copied().unwrap_or(0) {
            0 => prop_needs_str[pi] = true,
            1 => prop_needs_bool[pi].0 = true,
            2 => prop_needs_bool[pi].1 = true,
            _ => {}
        }
    }
    if prop_needs_str.iter().any(|&b| b) {
        ctx.imports.need("_s");
        ctx.imports.need("_pr");
    }
    if prop_needs_bool.iter().any(|&(a, b)| a || b) {
        ctx.imports.need("_t");
    }
    let has_str_attr = bp.am.contains(&0);
    let has_bool_attr = bp.am.iter().any(|&m| m == 1 || m == 2);
    if has_str_attr {
        ctx.imports.need("_la");
    }
    if has_bool_attr {
        ctx.imports.need("_lb");
    }

    // Identify unique non-root element slots needed for attr targets on the row object.
    // Root element is always stored as `r.n` (slot 0), so slot 0 needs no extra `e` field!
    let mut attr_slot_field: HashMap<usize, String> = HashMap::new();
    let mut extra_el_slots: Vec<(usize, String)> = Vec::new();
    for &slot in &bp.a_s {
        if slot == 0 {
            attr_slot_field.insert(0, "n".to_owned());
        } else if let Entry::Vacant(entry) = attr_slot_field.entry(slot) {
            let field = format!("e{}", extra_el_slots.len());
            entry.insert(field.clone());
            extra_el_slots.push((slot, field));
        }
    }

    let _ = write!(out, "const _lh{ci}_{bi}={{h:");
    push_js_string(out, &block.html);
    out.push_str("};\n");
    let _ = write!(
        out,
        "let _le{ci}_{bi};\nconst _lt{ci}_{bi}=()=>_le{ci}_{bi}||(_le{ci}_{bi}=_el(_lh{ci}_{bi},["
    );
    for (i, &op) in bp.ops.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{op}");
    }
    out.push_str("],[");
    for (i, &slot) in bp.tx_s.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{slot}");
    }
    out.push_str("]));\n");

    // Emit mount function `_lm{ci}_{bi}(v)`
    let _ = writeln!(out, "function _lm{ci}_{bi}(v){{");
    let _ = writeln!(out, "  const _n0=_lt{ci}_{bi}().cloneNode(true);");
    emit_bp_walk_vars(out, &bp.ops);
    for (i, &slot) in bp.tx_s.iter().enumerate() {
        let _ = writeln!(out, "  const _t{i}=_n{slot}.firstChild;");
    }
    out.push_str("  const _o=typeof v===\"object\"&&v;\n");
    for (pi, name) in prop_names.iter().enumerate() {
        let _ = write!(out, "  const _v{pi}=_o?");
        push_prop_access(out, "_o", name);
        out.push_str(":void 0;\n");
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = writeln!(out, "  const _s{pi}=_s(_v{pi});");
        }
    }
    for (i, &pi) in tx_props.iter().enumerate() {
        let _ = writeln!(out, "  if(_s{pi})_t{i}.data=_s{pi};");
    }
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = writeln!(out, "  const _bn{pi}=_t(_v{pi});");
        }
        if inv {
            let _ = writeln!(out, "  const _bi{pi}=!_t(_v{pi});");
        }
    }
    for (j, &pi) in attr_props.iter().enumerate() {
        let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
        let el_slot = bp.a_s[j];
        let mode = bp.am.get(j).copied().unwrap_or(0);
        match mode {
            0 => {
                let _ = write!(out, "  if(_v{pi}!=null)_n{el_slot}.setAttribute(");
                push_js_string(out, attr_name);
                let _ = writeln!(out, ",_s{pi});");
            }
            1 => {
                let _ = write!(out, "  if(_bn{pi})_n{el_slot}.setAttribute(");
                push_js_string(out, attr_name);
                out.push_str(",\"\");\n");
            }
            2 => {
                let _ = write!(out, "  if(_bi{pi})_n{el_slot}.setAttribute(");
                push_js_string(out, attr_name);
                out.push_str(",\"\");\n");
            }
            _ => {}
        }
    }

    // Build monomorphic row object literal (exact same property order in _lm and _ly!).
    out.push_str("  return {n:_n0,v");
    for i in 0..bp.tx_s.len() {
        let _ = write!(out, ",t{i}:_t{i}");
    }
    for (slot, field) in &extra_el_slots {
        let _ = write!(out, ",{field}:_n{slot}");
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = write!(out, ",ps{pi}:_pr(_v{pi})");
        }
    }
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = write!(out, ",pn{pi}:_bn{pi}");
        }
        if inv {
            let _ = write!(out, ",pi{pi}:_bi{pi}");
        }
    }
    out.push_str("};\n}\n");

    // Emit patch function `_lp{ci}_{bi}(r, v)`
    let _ = writeln!(out, "function _lp{ci}_{bi}(r,v){{");
    out.push_str("  const _o=typeof v===\"object\"&&v;\n");
    for (pi, name) in prop_names.iter().enumerate() {
        let _ = write!(out, "  const _v{pi}=_o?");
        push_prop_access(out, "_o", name);
        out.push_str(":void 0;\n");
    }
    let mut uses_lt = false;
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if !needs_str {
            continue;
        }
        let tx_for_prop: Vec<usize> = tx_props
            .iter()
            .enumerate()
            .filter_map(|(i, &p)| (p == pi).then_some(i))
            .collect();
        let attr_for_prop: Vec<usize> = attr_props
            .iter()
            .enumerate()
            .filter_map(|(j, &p)| (p == pi && bp.am.get(j).copied().unwrap_or(0) == 0).then_some(j))
            .collect();
        if tx_for_prop.len() == 1 && attr_for_prop.is_empty() {
            uses_lt = true;
            let ti = tx_for_prop[0];
            let _ = writeln!(out, "  r.ps{pi}=_lt(r.t{ti},_v{pi},r.ps{pi});");
            continue;
        }
        let _ = writeln!(
            out,
            "  const _q{pi}=_pr(_v{pi});\n  if(_q{pi}===_U||!Object.is(r.ps{pi},_q{pi})){{",
        );
        let _ = writeln!(out, "    const _s{pi}=_s(_v{pi});");
        for ti in tx_for_prop {
            let _ = writeln!(out, "    if(r.t{ti}.data!==_s{pi})r.t{ti}.data=_s{pi};");
        }
        for j in attr_for_prop {
            let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
            let field = attr_slot_field.get(&bp.a_s[j]).map_or("n", String::as_str);
            let _ = write!(out, "    _la(r.{field},");
            push_js_string(out, attr_name);
            let _ = writeln!(out, ",_v{pi},_s{pi},r.ps{pi});");
        }
        let _ = writeln!(out, "    r.ps{pi}=_q{pi};\n  }}");
    }
    if uses_lt {
        ctx.imports.need("_lt");
    }
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = writeln!(out, "  const _bn{pi}=_t(_v{pi});");
            let _ = writeln!(out, "  if(r.pn{pi}!==_bn{pi}){{");
            for (j, &api) in attr_props.iter().enumerate() {
                if api == pi && bp.am.get(j).copied().unwrap_or(0) == 1 {
                    let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
                    let field = attr_slot_field.get(&bp.a_s[j]).map_or("n", String::as_str);
                    let _ = write!(out, "    _lb(r.{field},");
                    push_js_string(out, attr_name);
                    let _ = writeln!(out, ",_bn{pi},r.pn{pi});");
                }
            }
            let _ = writeln!(out, "    r.pn{pi}=_bn{pi};\n  }}");
        }
        if inv {
            let _ = writeln!(out, "  const _bi{pi}=!_t(_v{pi});");
            let _ = writeln!(out, "  if(r.pi{pi}!==_bi{pi}){{");
            for (j, &api) in attr_props.iter().enumerate() {
                if api == pi && bp.am.get(j).copied().unwrap_or(0) == 2 {
                    let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
                    let field = attr_slot_field.get(&bp.a_s[j]).map_or("n", String::as_str);
                    let _ = write!(out, "    _lb(r.{field},");
                    push_js_string(out, attr_name);
                    let _ = writeln!(out, ",_bi{pi},r.pi{pi});");
                }
            }
            let _ = writeln!(out, "    r.pi{pi}=_bi{pi};\n  }}");
        }
    }
    out.push_str("  r.v=v;\n}\n");

    // Emit SSR hydrate function `_ly{ci}_{bi}(start, v, known)` with identical V8 object shape!
    ctx.imports.need("_wl");
    let _ = writeln!(out, "function _ly{ci}_{bi}(st,v,kn){{");
    let _ = write!(out, "  const _w=_wl(st,[");
    for (i, &op) in bp.ops.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{op}");
    }
    out.push_str("]);\n  if(!_w)return null;\n  return {n:_w[0],v:kn?v:_U");
    for (i, &slot) in bp.tx_s.iter().enumerate() {
        let succ = block.texts.get(i).map_or(0, |t| t.static_successor);
        if succ != 0 {
            let _ = write!(out, ",t{i}:_ft(_w[{slot}],{succ})");
        } else {
            let _ = write!(out, ",t{i}:_ft(_w[{slot}])");
        }
    }
    for (slot, field) in &extra_el_slots {
        let _ = write!(out, ",{field}:_w[{slot}]");
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = write!(out, ",ps{pi}:_U");
        }
    }
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = write!(out, ",pn{pi}:_U");
        }
        if inv {
            let _ = write!(out, ",pi{pi}:_U");
        }
    }
    out.push_str("};\n}\n");

    let _ = writeln!(
        out,
        "const _lf{ci}_{bi}={{m:_lm{ci}_{bi},p:_lp{ci}_{bi},y:_ly{ci}_{bi}}};"
    );
    Ok(())
}

fn emit_bp_walk_vars(out: &mut String, ops: &[isize]) {
    for (s, &op) in ops.iter().enumerate() {
        let dst = s + 1;
        if op < 0 {
            let src = !op;
            let _ = writeln!(out, "  const _n{dst}=_n{src}.nextElementSibling;");
        } else {
            let _ = writeln!(out, "  const _n{dst}=_n{op}.firstElementChild;");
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
}

impl<'a, 'b> SectionEmit<'a, 'b> {
    fn expr_ctx<'c>(&'c mut self, uses_tmp: &'c mut bool) -> ExprCtx<'c> {
        ExprCtx {
            paths: &self.ctx.meta.paths,
            scope: self.scope,
            imports: self.ctx.imports,
            uses_tmp,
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
    let ci = ctx.ci;
    let suffix = match block_idx {
        None => "r".to_owned(),
        Some(bi) => bi.to_string(),
    };
    let is_root = block_idx.is_none();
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

    // Emit SSR layout array if needed for general SSR hydration.
    let use_simple_ssr = !block.has_raw_text()
        && block.conds.is_empty()
        && block.repeats.is_empty()
        && can_unroll_mount_html(&block.html, &block.layout)
        && LayoutTree::from_ssr_layout(&block.layout).is_some();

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
        suffix: &suffix,
        is_root,
        root_events,
    };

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
enum CondPatchMode {
    Toggle,
    ToggleDescend,
    Cascade,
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
        let can_unroll = tree.is_some() && can_unroll_mount_html(&block.html, &block.layout);
        let needed = collect_needed_elements(block);

        let tx_len = block.texts.len();
        let a_len = block.attrs.len();
        let tc = tx_len + a_len;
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
            if can_unroll {
                if let Some(ref lt) = tree {
                    let closure = unroll_closure(lt, &needed);
                    self.emit_unrolled_walk(out, lt, &closure, false);
                }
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
                            self.emit_repeat_init(out, i, &p_expr, &format!("_ra{i}"))?;
                        }
                    }
                }
                out.push_str("  }\n");
            }
        }

        for g in &block.attr_groups {
            let el = el_ref(g.target, can_unroll, "_r", "_e");
            if g.count == 1 {
                let _ = writeln!(out, "  v.t[{}]={el};", tx_len + g.start);
            } else {
                let _ = writeln!(out, "  if({el}?.nodeType===1){{");
                for j in 0..g.count {
                    let _ = writeln!(out, "    v.t[{}]={el};", tx_len + g.start + j);
                }
                out.push_str("  }\n");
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
        let a_len = block.attrs.len();
        let tc = tx_len + a_len;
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

        let mut uses_tmp = false;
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

            self.emit_hydrate_attrs(&mut body, true, &mut uses_tmp)?;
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
                        self.emit_parts_known_or_undef(&mut body, &t.parts, &mut uses_tmp)?;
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

            self.emit_hydrate_attrs(&mut body, false, &mut uses_tmp)?;

            if c_len > 0 || r_len > 0 {
                self.ctx.imports.need("_rm");
                body.push_str("  const _st=[];\n");
                if c_len > 0 {
                    self.ctx.imports.need("_hc");
                    let _ = writeln!(
                        &mut body,
                        "    const _cm=_si.c.length==={}?_si.c:null;",
                        c_len * 2
                    );
                    for (i, c) in block.conds.iter().enumerate() {
                        let _ = writeln!(
                            &mut body,
                            "    _hc(h,v,{i},_b{ci}_{},_cm,_e,rt,s,rs,re,{},{},_st);",
                            c.block_index, c.slot.parent, c.slot.before
                        );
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
                        let is_leaf = self.ctx.analysis[rep.block_index].is_leaf_row;
                        let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
                        if is_leaf {
                            self.ctx.imports.need("_hrf");
                            let _ = write!(
                                &mut body,
                                "    _hrf(h,v,{i},_lf{ci}_{},{key_fn},_rmk?.[{i}],_e,rt,s,rs,re,{},{},",
                                rep.block_index, rep.slot.parent, rep.slot.before
                            );
                        } else {
                            self.ctx.imports.need("_hrg");
                            let _ =
                                write!(&mut body, "    _hrg(h,v,{i},_b{ci}_{},", rep.block_index);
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
                            &mut uses_tmp,
                        );
                        body.push_str(",_st);\n");
                    }
                }
                self.emit_wire_events_and_refs(&mut body, false, "rt");
                body.push_str("  _rm(_st);\n");
            } else {
                self.emit_wire_events_and_refs(&mut body, false, "rt");
            }
        }

        if uses_tmp {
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
        uses_tmp: &mut bool,
    ) -> Result<(), CodegenError> {
        let tx_len = self.block.texts.len();
        for g in &self.block.attr_groups {
            let el = el_ref(g.target, unrolled, "rt", "_e");
            let _ = writeln!(out, "  if({el}?.nodeType===1){{");
            for j in 0..g.count {
                let idx = g.start + j;
                let _ = writeln!(out, "    v.t[{}]={el};", tx_len + idx);
                let attr = &self.block.attrs[idx];
                if attr.kind == 1 || attr.kind == 6 {
                    out.push_str("    if(!h.$mp){");
                    self.emit_patch_attr_stmt(out, idx, false, uses_tmp)?;
                    out.push_str("}\n");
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
        uses_tmp: &mut bool,
    ) -> Result<(), CodegenError> {
        let path_refs: Vec<usize> = parts
            .iter()
            .filter_map(|p| match p {
                AttrPart::Path(idx) => Some(*idx),
                AttrPart::Static(_) => None,
            })
            .collect();
        if path_refs.is_empty() {
            let mut ec = self.expr_ctx(uses_tmp);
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
        let mut ec = self.expr_ctx(uses_tmp);
        emit_parts_expr(out, parts, &mut ec)?;
        out.push_str(":void 0)");
        Ok(())
    }

    fn emit_repeat_init(
        &mut self,
        out: &mut String,
        ri: usize,
        container_expr: &str,
        anchor_expr: &str,
    ) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let rep = &self.block.repeats[ri];
        let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
            CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
        })?;
        let key_fn = emit_repeat_key_fn(self.ctx, rep)?;
        if self.ctx.analysis[rep.block_index].is_leaf_row {
            self.ctx.imports.need("_rf");
            let _ = write!(
                out,
                "    v.rp[{ri}]=_rf(_lf{ci}_{},{key_fn},{container_expr},{anchor_expr},",
                rep.block_index
            );
            emit_path_spec_literal(out, coll_path);
            out.push_str(",s);\n");
        } else {
            self.ctx.imports.need("_rg");
            let _ = write!(out, "    v.rp[{ri}]=_rg(_b{ci}_{},", rep.block_index);
            push_js_string(out, &rep.item_var);
            let _ = write!(out, ",{key_fn},{container_expr},{anchor_expr},s,v,");
            emit_path_spec_literal(out, coll_path);
            out.push_str(");\n");
        }
        Ok(())
    }

    fn emit_wire_events_and_refs(&mut self, out: &mut String, unrolled: bool, root_var: &str) {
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

        let mut uses_tmp = false;
        let mut body = String::new();

        if !self.is_root {
            self.ctx.imports.need("_sk");
            body.push_str("  if(h.$us&&s&&!_sk(s))return;\n");
        }

        let can_delegate_full = can_delegate_full_pass(block);
        if !block.deps.is_empty() {
            if can_delegate_full {
                body.push_str("  if(k===void 0){\n");
                for (root_key, slots) in &block.deps {
                    if slots.iter().any(|&s| s >= 0) {
                        let _ = write!(&mut body, "    _p{ci}_{suffix}(h,v,s,");
                        push_js_string(&mut body, root_key);
                        body.push_str(",rk,true);\n");
                    }
                }
                body.push_str("    return;\n  }\n  switch(k){\n");
            } else {
                body.push_str("  if(k!==void 0){\n    switch(k){\n");
            }
            let attr_end = tx_len + a_len;
            let cond_end = attr_end + c_len;
            let cond_desc_end = cond_end + c_len;
            for (root_key, slots) in &block.deps {
                body.push_str("      case ");
                push_js_string(&mut body, root_key);
                body.push_str(":\n");
                let mut descents: Vec<usize> = Vec::new();
                for &slot in slots {
                    if slot < 0 {
                        descents.push(usize::try_from(!slot).unwrap_or(0));
                        continue;
                    }
                    let s_idx = usize::try_from(slot).unwrap_or(0);
                    body.push_str("        ");
                    if s_idx < tx_len {
                        self.emit_patch_text_stmt(&mut body, s_idx, &mut uses_tmp)?;
                    } else if s_idx < attr_end {
                        self.emit_patch_attr_stmt(&mut body, s_idx - tx_len, true, &mut uses_tmp)?;
                    } else if s_idx < cond_desc_end {
                        let descend = s_idx >= cond_end;
                        let ci_idx = s_idx - if descend { cond_end } else { attr_end };
                        self.emit_patch_cond_stmt(
                            &mut body,
                            ci_idx,
                            if descend {
                                CondPatchMode::ToggleDescend
                            } else {
                                CondPatchMode::Toggle
                            },
                            &mut uses_tmp,
                        )?;
                    } else {
                        self.emit_patch_repeat_stmt(
                            &mut body,
                            s_idx - cond_desc_end,
                            false,
                            &mut uses_tmp,
                        )?;
                    }
                    body.push('\n');
                }
                for k_desc in descents.into_iter().rev() {
                    if k_desc < c_len {
                        let cb_idx = block.conds[k_desc].block_index;
                        let is_empty_body = self
                            .ctx
                            .meta
                            .blocks
                            .get(cb_idx)
                            .is_some_and(|b| b.html.is_empty());
                        if is_empty_body {
                            body.push_str("        if(v.cd[");
                            let _ = write!(
                                &mut body,
                                "{k_desc}]?.nodeType===8&&v.cd[{k_desc}].data===\"wc\"){{"
                            );
                            self.emit_patch_cond_stmt(
                                &mut body,
                                k_desc,
                                CondPatchMode::Toggle,
                                &mut uses_tmp,
                            )?;
                            body.push_str("}else ");
                        } else {
                            body.push_str("        ");
                        }
                        self.ctx.imports.need("_dc");
                        let _ = writeln!(&mut body, "_dc(h,v,{k_desc},k,rk,fl);");
                    } else {
                        self.ctx.imports.need("_dr");
                        let _ = writeln!(&mut body, "        _dr(h,v,{},k,rk,fl);", k_desc - c_len);
                    }
                }
                body.push_str("        break;\n");
            }
            if can_delegate_full {
                body.push_str("  }\n");
            } else {
                body.push_str("    }\n    return;\n  }\n");
            }
        } else if self.is_root {
            body.push_str("  if(k!==void 0)return;\n");
        }

        if !can_delegate_full {
            for i in 0..tx_len {
                body.push_str("  ");
                self.emit_patch_text_stmt(&mut body, i, &mut uses_tmp)?;
                body.push('\n');
            }
            for i in 0..a_len {
                body.push_str("  ");
                self.emit_patch_attr_stmt(&mut body, i, true, &mut uses_tmp)?;
                body.push('\n');
            }
            for i in 0..c_len {
                body.push_str("  ");
                self.emit_patch_cond_stmt(&mut body, i, CondPatchMode::Cascade, &mut uses_tmp)?;
                body.push('\n');
            }
            for i in 0..r_len {
                body.push_str("  ");
                self.emit_patch_repeat_stmt(&mut body, i, true, &mut uses_tmp)?;
                body.push('\n');
            }
        }

        if uses_tmp {
            out.push_str("  let _a;\n");
        }
        out.push_str(&body);
        out.push_str("}\n");
        Ok(())
    }

    fn emit_patch_text_stmt(
        &mut self,
        out: &mut String,
        idx: usize,
        uses_tmp: &mut bool,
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

        if !path_refs.is_empty() {
            out.push_str("if(");
            emit_paths_known_guard(out, &path_refs, &self.ctx.meta.paths, self.ctx.imports)?;
            out.push(')');
        }
        if t.raw {
            self.ctx.imports.need("_raw");
            let _ = write!(out, "_raw(v.t[{idx}],v.rw[{idx}],");
            let mut ec = self.expr_ctx(uses_tmp);
            emit_parts_expr(out, &t.parts, &mut ec)?;
            out.push_str(",v);");
        } else {
            self.ctx.imports.need("_pt");
            let _ = write!(out, "_pt(v.t[{idx}],");
            let mut ec = self.expr_ctx(uses_tmp);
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
        uses_tmp: &mut bool,
    ) -> Result<(), CodegenError> {
        let attr: &AttrBindingMeta = &self.block.attrs[idx];
        let target_slot = self.block.texts.len() + idx;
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
                out.push_str("if(");
                emit_paths_known_guard(out, &path_refs, &self.ctx.meta.paths, self.ctx.imports)?;
                out.push(')');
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
                emit_path_expr(out, p, self.scope, self.ctx.imports, uses_tmp);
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
                emit_path_expr(out, p, self.scope, self.ctx.imports, uses_tmp);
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
                let mut ec = self.expr_ctx(uses_tmp);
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
                let mut ec = self.expr_ctx(uses_tmp);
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
                emit_path_expr(out, p, self.scope, self.ctx.imports, uses_tmp);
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
                let mut ec = self.expr_ctx(uses_tmp);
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
        mode: CondPatchMode,
        uses_tmp: &mut bool,
    ) -> Result<(), CodegenError> {
        let ci = self.ctx.ci;
        let c = &self.block.conds[idx];
        let cascade = matches!(mode, CondPatchMode::Cascade);
        let descend = matches!(mode, CondPatchMode::ToggleDescend);
        self.ctx.imports.need("_cond");
        if !c.cond.paths.is_empty() {
            out.push_str("if(");
            emit_paths_known_guard(out, &c.cond.paths, &self.ctx.meta.paths, self.ctx.imports)?;
            out.push(')');
        }
        let _ = write!(out, "_cond(h,v,{idx},");
        let mut ec = self.expr_ctx(uses_tmp);
        emit_condition_expr(out, &c.cond, &mut ec)?;
        let _ = write!(
            out,
            ",_b{ci}_{},rk,{},{},{});",
            c.block_index,
            if cascade { "1" } else { "fl?1:0" },
            if descend { "k" } else { "void 0" },
            if cascade { "true" } else { "fl" }
        );
        Ok(())
    }

    fn emit_patch_repeat_stmt(
        &mut self,
        out: &mut String,
        idx: usize,
        force_full: bool,
        uses_tmp: &mut bool,
    ) -> Result<(), CodegenError> {
        let rep = &self.block.repeats[idx];
        let coll_path = self.ctx.meta.paths.get(rep.collection).ok_or_else(|| {
            CodegenError::InvalidProtocol("repeat collection path out of bounds".to_owned())
        })?;
        let is_leaf = self.ctx.analysis[rep.block_index].is_leaf_row;
        let helper = if is_leaf { "_forF" } else { "_forG" };
        self.ctx.imports.need(helper);

        out.push_str("if(");
        emit_paths_known_guard(
            out,
            &[rep.collection],
            &self.ctx.meta.paths,
            self.ctx.imports,
        )?;
        let _ = write!(out, "){helper}(h,v.rp[{idx}],");
        emit_path_expr(out, coll_path, self.scope, self.ctx.imports, uses_tmp);
        let _ = write!(out, ",{});", if force_full { "true" } else { "fl" });
        Ok(())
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
    let mut uses_tmp = false;
    emit_path_expr(
        &mut expr,
        &full_key,
        &leaf_scope,
        ctx.imports,
        &mut uses_tmp,
    );
    if uses_tmp {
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
    if !meta.root.deps.is_empty() {
        out.push_str(",dk:[");
        for (i, k) in meta.root.deps.keys().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, k);
        }
        out.push(']');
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
