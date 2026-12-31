// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Monomorphic JS expression, path, condition, and event-argument codegen
//! for the AOT client backend.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use webui_protocol::i18n::MessageValue;

use crate::client::parse_meta::{
    AttrPart, EventArg, MessagePart, PathSpec, PlanAtom, PlannedCond, StaticI18nInit,
    StaticI18nTarget,
};
use crate::js_str::{push_js_html_string, push_js_string, push_opt_prop_access, push_prop_access};
use crate::CodegenError;

/// Mutable codegen flags tracking hoisted locals (`_a`, `_sv`, `_o`, `_o1`, `_v`) inside one emitted function.
#[derive(Default)]
pub(crate) struct ExprFlags {
    pub(crate) uses_tmp: bool,
    pub(crate) allow_sv: bool,
    pub(crate) uses_sv: bool,
    /// When set, `ScopeLookup::Host` member reads on this root use the hoisted local `_o`.
    pub(crate) hoisted_obj: Option<String>,
    /// Active 2-hop hoisted sub-object `(root, sub_prop, local_var)` e.g. `("vm", "brief", "_o1")`.
    pub(crate) hoisted_sub: Option<(String, String, &'static str)>,
    /// Active single-key hoisted root value `(root, local_var)` e.g. `("allActive", "_v")`.
    pub(crate) hoisted_val: Option<(String, &'static str)>,
}

/// Shared emission context passed to expression/condition codegen helpers.
pub(crate) struct ExprCtx<'a> {
    pub(crate) paths: &'a [PathSpec],
    pub(crate) scope: &'a ScopeCtx,
    pub(crate) i18n_scope: Option<&'a str>,
    pub(crate) imports: &'a mut RuntimeImports,
    pub(crate) flags: &'a mut ExprFlags,
}

/// Tracks which runtime helpers are imported from `@microsoft/webui-framework/aot-runtime.js`.
#[derive(Default)]
pub(crate) struct RuntimeImports {
    names: BTreeSet<&'static str>,
}

impl RuntimeImports {
    pub(crate) fn need(&mut self, sym: &'static str) {
        self.names.insert(sym);
    }

    pub(crate) fn emit_import(&self, out: &mut String, specifier: &str) {
        if self.names.is_empty() {
            return;
        }
        out.push_str("import {");
        for (i, sym) in self.names.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(sym);
        }
        out.push_str("} from ");
        push_js_string(out, specifier);
        out.push_str(";\n");
    }
}

/// Static lexical scope context at a client codegen site.
#[derive(Debug, Clone)]
pub(crate) enum ScopeCtx {
    /// Component root template (no enclosing `<for>` scope; host is `h`).
    Root,
    /// General `<if>` or `<for>` block with host `h` and `ScopeFrame | undefined` `s`.
    Block {
        /// When this block is directly mounted by a `<for>`, its own `itemVar` is always `s.v`.
        own_item_var: Option<String>,
        /// Statically known enclosing `<for>` variables from innermost (`hops = 1`) outwards
        /// when the block has a single unambiguous nesting chain.
        known_outer: Vec<(String, usize)>,
        /// True when the block can be reached with dynamic outer `<for>` frames not in `known_outer`.
        has_dynamic_outer: bool,
    },
    /// Fast leaf `<for>` row where the item value is bound directly to JS local `v` (no `h`, no `s`).
    LeafRow { item_var: String },
}

impl ScopeCtx {
    #[must_use]
    pub(crate) fn in_repeat_scope(&self) -> bool {
        match self {
            Self::Root => false,
            Self::LeafRow { .. } => true,
            Self::Block {
                own_item_var,
                known_outer,
                has_dynamic_outer,
            } => own_item_var.is_some() || !known_outer.is_empty() || *has_dynamic_outer,
        }
    }

    #[must_use]
    pub(crate) fn has_scope_var(&self, root: &str) -> ScopeLookup {
        match self {
            Self::Root => ScopeLookup::Host,
            Self::LeafRow { item_var } => {
                if item_var == root {
                    ScopeLookup::DirectItem
                } else {
                    ScopeLookup::Host
                }
            }
            Self::Block {
                own_item_var,
                known_outer,
                has_dynamic_outer,
            } => {
                if own_item_var.as_deref() == Some(root) {
                    return ScopeLookup::OwnFrame;
                }
                for (name, hops) in known_outer {
                    if name == root {
                        return ScopeLookup::OuterFrame(*hops);
                    }
                }
                if *has_dynamic_outer {
                    ScopeLookup::Dynamic
                } else {
                    ScopeLookup::Host
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeLookup {
    Host,
    DirectItem,
    OwnFrame,
    OuterFrame(usize),
    Dynamic,
}

/// Emit a compact host-root read: `_r(h,"key")`.
pub(crate) fn emit_host_root(out: &mut String, root: &str, imports: &mut RuntimeImports) {
    imports.need("_r");
    out.push_str("_r(h,");
    push_js_string(out, root);
    out.push(')');
}

/// Emit a monomorphic JS expression evaluating `path` in `scope`.
/// Updates `flags` when the emitted expression uses hoisted locals (`_a`, `_sv`).
pub(crate) fn emit_path_expr(
    out: &mut String,
    path: &PathSpec,
    scope: &ScopeCtx,
    imports: &mut RuntimeImports,
    flags: &mut ExprFlags,
) {
    let segs = path.segments();
    if segs.len() >= 2 && segs.last().copied() == Some("length") {
        imports.need("_ul");
        out.push_str("_ul(");
        emit_path_segs(out, &segs[..segs.len() - 1], scope, imports, flags);
        out.push(')');
        return;
    }
    emit_path_segs(out, &segs, scope, imports, flags);
}

/// Maximum intermediate `_ob(...)` nesting hops before switching to a flat
/// short-circuiting `&&` chain so arbitrarily deep paths never exceed V8's
/// parser/compiler recursion limit.
const MAX_NESTED_OB_HOPS: usize = 8;

fn emit_ob_chain(
    out: &mut String,
    base_obj: &str,
    rest: &[&str],
    imports: &mut RuntimeImports,
    flags: &mut ExprFlags,
) {
    if rest.len() == 1 {
        push_opt_prop_access(out, base_obj, rest[0]);
        return;
    }
    imports.need("_ob");
    let hops = rest.len() - 1;
    if hops > MAX_NESTED_OB_HOPS {
        flags.uses_tmp = true;
        out.push_str("((_a=_ob(");
        push_opt_prop_access(out, base_obj, rest[0]);
        out.push_str("))");
        for &seg in &rest[1..hops] {
            out.push_str("&&(_a=_ob(");
            push_prop_access(out, "_a", seg);
            out.push_str("))");
        }
        out.push('?');
        push_prop_access(out, "_a", rest[hops]);
        out.push_str(":void 0)");
        return;
    }
    for _ in 0..hops {
        out.push_str("_ob(");
    }
    out.push_str(base_obj);
    for &seg in &rest[..hops] {
        push_opt_prop_access(out, "", seg);
        out.push(')');
    }
    push_opt_prop_access(out, "", rest[hops]);
}

fn emit_path_segs(
    out: &mut String,
    segs: &[&str],
    scope: &ScopeCtx,
    imports: &mut RuntimeImports,
    flags: &mut ExprFlags,
) {
    let root = segs.first().copied().unwrap_or("");
    let rest = if segs.len() > 1 { &segs[1..] } else { &[] };

    let lookup = scope.has_scope_var(root);

    // 2-hop hoisted sub-object fast path (`_o1?.prop` instead of `_ob(_o?.sub)?.prop`).
    if let Some((ref hr, ref hs, sub_var)) = flags.hoisted_sub {
        if rest.len() >= 2 && root == hr && rest[0] == hs && rest[1] != "length" {
            emit_ob_chain(out, sub_var, &rest[1..], imports, flags);
            return;
        }
    }

    // Hoisted `<for>` depth-0 frame object guard (`_sv`): emit `_sv?.prop` or `_ob(_sv?.a)?.b`.
    if matches!(lookup, ScopeLookup::OwnFrame | ScopeLookup::OuterFrame(0))
        && flags.allow_sv
        && !rest.is_empty()
        && rest[0] != "length"
    {
        flags.uses_sv = true;
        emit_ob_chain(out, "_sv", rest, imports, flags);
        return;
    }

    // Compact object-root reads for host (`_ro` / hoisted `_o`) and dynamic scope (`_rso`)
    // when the first member segment is not `.length` (preserves `_ul` UTF-8 string length).
    if !rest.is_empty() && rest[0] != "length" {
        match lookup {
            ScopeLookup::Host => {
                let obj_expr = if flags.hoisted_obj.as_deref() == Some(root) {
                    "_o".to_owned()
                } else {
                    imports.need("_ro");
                    let mut s = String::with_capacity(root.len() + 10);
                    s.push_str("_ro(h,");
                    push_js_string(&mut s, root);
                    s.push(')');
                    s
                };
                emit_ob_chain(out, &obj_expr, rest, imports, flags);
                return;
            }
            ScopeLookup::Dynamic => {
                imports.need("_rso");
                let mut obj_expr = String::with_capacity(root.len() + 13);
                obj_expr.push_str("_rso(h,s,");
                push_js_string(&mut obj_expr, root);
                obj_expr.push(')');
                emit_ob_chain(out, &obj_expr, rest, imports, flags);
                return;
            }
            _ => {}
        }
    }

    let mut base = String::new();
    match lookup {
        ScopeLookup::DirectItem => base.push('v'),
        ScopeLookup::OwnFrame => base.push_str("s.v"),
        ScopeLookup::OuterFrame(hops) => {
            base.push('s');
            for _ in 0..hops {
                base.push_str(".p");
            }
            base.push_str(".v");
        }
        ScopeLookup::Host => {
            if let Some((ref hr, var)) = flags.hoisted_val {
                if hr == root {
                    base.push_str(var);
                } else {
                    emit_host_root(&mut base, root, imports);
                }
            } else {
                emit_host_root(&mut base, root, imports);
            }
        }
        ScopeLookup::Dynamic => {
            imports.need("_rs");
            base.push_str("_rs(h,s,");
            push_js_string(&mut base, root);
            base.push(')');
        }
    }

    if rest.is_empty() {
        out.push_str(&base);
        return;
    }

    // Wrap base via `_ob(...)` and chain optional property accesses (flat `&&` beyond depth cap).
    imports.need("_ob");
    let mut ob_expr = String::with_capacity(base.len() + 5);
    ob_expr.push_str("_ob(");
    ob_expr.push_str(&base);
    ob_expr.push(')');
    emit_ob_chain(out, &ob_expr, rest, imports, flags);
}

/// Emit one static `AotHtmlBox` literal: `{h:"..."}` or, when localized static
/// pre-clone inits are present, `{h:"...",i:_f=>_ii(_f,[[parent,target,expr],...])}`.
pub(crate) fn emit_html_box(
    out: &mut String,
    html: &str,
    inits: &[StaticI18nInit],
    i18n_scope: Option<&str>,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    out.push_str("{h:");
    push_js_html_string(out, html);
    if !inits.is_empty() {
        imports.need("_ii");
        out.push_str(",i:_f=>_ii(_f,[");
        let mut flags = ExprFlags::default();
        let mut ec = ExprCtx {
            paths: &[],
            scope: &ScopeCtx::Root,
            i18n_scope,
            imports,
            flags: &mut flags,
        };
        for (idx, init) in inits.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(out, "[{},", init.parent);
            match &init.target {
                StaticI18nTarget::ChildNode(child_idx) => {
                    let _ = write!(out, "{child_idx},");
                }
                StaticI18nTarget::Attr(name) => {
                    push_js_string(out, name);
                    out.push(',');
                }
            }
            emit_parts_expr(out, &init.parts, &mut ec)?;
            out.push(']');
        }
        out.push_str("])");
    }
    out.push('}');
    Ok(())
}

fn emit_message_expr(
    out: &mut String,
    mp: &MessagePart,
    ec: &mut ExprCtx<'_>,
) -> Result<(), CodegenError> {
    let scope_var = ec.i18n_scope.ok_or_else(|| {
        CodegenError::InvalidProtocol(
            "localized message emitted without assigned MessageScope".to_owned(),
        )
    })?;
    if mp.message.is_static() {
        ec.imports.need("_ix");
        let _ = write!(out, "_ix({scope_var},{})", mp.message.slot);
        return Ok(());
    }
    ec.imports.need("_im");
    let _ = write!(out, "_im({scope_var},{}", mp.message.slot);
    let mut path_iter = mp.path_refs.iter();
    for arg in &mp.message.args {
        out.push(',');
        match &arg.value {
            MessageValue::Path(_) => {
                let path_idx = *path_iter.next().ok_or_else(|| {
                    CodegenError::InvalidProtocol(
                        "missing resolved path index for message argument".to_owned(),
                    )
                })?;
                let path = resolve_path(ec.paths, path_idx)?;
                emit_path_expr(out, path, ec.scope, ec.imports, ec.flags);
            }
            MessageValue::Text(_) | MessageValue::Number(_) => {
                out.push_str("void 0");
            }
        }
    }
    out.push(')');
    Ok(())
}

/// Emit a monomorphic JS expression evaluating `parts` as a concatenated string.
pub(crate) fn emit_parts_expr(
    out: &mut String,
    parts: &[AttrPart],
    ec: &mut ExprCtx<'_>,
) -> Result<(), CodegenError> {
    if parts.is_empty() {
        out.push_str("\"\"");
        return Ok(());
    }
    if parts.len() == 1 {
        match &parts[0] {
            AttrPart::Static(s) => push_js_string(out, s),
            AttrPart::Path(idx) => {
                let path = resolve_path(ec.paths, *idx)?;
                ec.imports.need("_s");
                out.push_str("_s(");
                emit_path_expr(out, path, ec.scope, ec.imports, ec.flags);
                out.push(')');
            }
            AttrPart::Message(mp) => emit_message_expr(out, mp, ec)?,
        }
        return Ok(());
    }

    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push('+');
        }
        match part {
            AttrPart::Static(s) => push_js_string(out, s),
            AttrPart::Path(idx) => {
                let path = resolve_path(ec.paths, *idx)?;
                ec.imports.need("_s");
                out.push_str("_s(");
                emit_path_expr(out, path, ec.scope, ec.imports, ec.flags);
                out.push(')');
            }
            AttrPart::Message(mp) => emit_message_expr(out, mp, ec)?,
        }
    }
    Ok(())
}

/// Emit a compiled `PlannedCond` as a monomorphic short-circuiting JS boolean expression.
pub(crate) fn emit_condition_expr(
    out: &mut String,
    cond: &PlannedCond,
    ec: &mut ExprCtx<'_>,
) -> Result<(), CodegenError> {
    let plan = &cond.plan;
    if plan.len() == 1 {
        let op = atom_as_i64(&plan[0])?;
        if op != 0 && op != 1 {
            return Err(CodegenError::InvalidProtocol(format!(
                "invalid unary condition op {op}"
            )));
        }
        let path_ref = *cond.paths.first().ok_or_else(|| {
            CodegenError::InvalidProtocol("unary condition missing path ref".to_owned())
        })?;
        let path = resolve_path(ec.paths, path_ref)?;
        ec.imports.need("_t");
        if op == 1 {
            out.push('!');
        }
        out.push_str("_t(");
        emit_path_expr(out, path, ec.scope, ec.imports, ec.flags);
        out.push(')');
        return Ok(());
    }

    if plan.len() == 3 {
        return emit_single_test(out, plan, 0, &cond.paths, ec);
    }

    if plan.len() < 5 || !plan.len().is_multiple_of(5) {
        return Err(CodegenError::InvalidProtocol(format!(
            "invalid condition plan length {}",
            plan.len()
        )));
    }

    let node_count = plan.len() / 5;
    let mut in_degree = vec![0usize; node_count];
    for node in 0..node_count {
        let offset = node * 5;
        let yes = atom_as_i64(&plan[offset + 3])?;
        let no = atom_as_i64(&plan[offset + 4])?;
        for target in [yes, no] {
            if target >= 0 {
                let t = usize::try_from(target).map_err(|_| {
                    CodegenError::InvalidProtocol("invalid condition jump target".to_owned())
                })?;
                if t >= node {
                    return Err(CodegenError::InvalidProtocol(
                        "non-acyclic condition jump target".to_owned(),
                    ));
                }
                in_degree[t] += 1;
            } else if target != -1 && target != -2 {
                return Err(CodegenError::InvalidProtocol(format!(
                    "invalid terminal condition jump {target}"
                )));
            }
        }
    }

    if node_count <= 32 && in_degree.iter().all(|&d| d <= 1) {
        let mut exprs: Vec<String> = Vec::with_capacity(node_count);
        for node in 0..node_count {
            let offset = node * 5;
            let mut test = String::new();
            emit_single_test(&mut test, plan, offset, &cond.paths, ec)?;
            let yes = atom_as_i64(&plan[offset + 3])?;
            let no = atom_as_i64(&plan[offset + 4])?;
            let combined = combine_branch(&test, yes, no, &exprs);
            exprs.push(combined);
        }
        if let Some(root_expr) = exprs.last() {
            out.push_str(root_expr);
        }
        return Ok(());
    }

    // Shared-node DAG fallback: compact iterative switch loop (O(N) code size).
    let entry = node_count - 1;
    let _ = write!(out, "(()=>{{let _n={entry};for(;;)switch(_n){{");
    for node in 0..node_count {
        let offset = node * 5;
        let _ = write!(out, "case {node}:_n=(");
        emit_single_test(out, plan, offset, &cond.paths, ec)?;
        let yes = atom_as_i64(&plan[offset + 3])?;
        let no = atom_as_i64(&plan[offset + 4])?;
        let _ = write!(out, ")?{yes}:{no};if(_n<0)return _n===-2;break;");
    }
    out.push_str("}})()");
    Ok(())
}

fn combine_branch(test: &str, yes: i64, no: i64, exprs: &[String]) -> String {
    match (yes, no) {
        (-2, -1) => test.to_owned(),
        (-1, -2) => format!("!({test})"),
        (-2, -2) => format!("(({test}),true)"),
        (-1, -1) => format!("(({test}),false)"),
        (-2, n) if n >= 0 => format!("({test}||{})", exprs[usize::try_from(n).unwrap_or(0)]),
        (y, -1) if y >= 0 => format!("({test}&&{})", exprs[usize::try_from(y).unwrap_or(0)]),
        (-1, n) if n >= 0 => format!("(!({test})&&{})", exprs[usize::try_from(n).unwrap_or(0)]),
        (y, -2) if y >= 0 => format!("(!({test})||{})", exprs[usize::try_from(y).unwrap_or(0)]),
        (y, n) => format!(
            "({test}?{}:{})",
            exprs[usize::try_from(y).unwrap_or(0)],
            exprs[usize::try_from(n).unwrap_or(0)]
        ),
    }
}

fn emit_single_test(
    out: &mut String,
    plan: &[PlanAtom],
    offset: usize,
    cond_paths: &[usize],
    ec: &mut ExprCtx<'_>,
) -> Result<(), CodegenError> {
    let op = atom_as_i64(&plan[offset])?;
    if !(0..15).contains(&op) || op == 8 {
        return Err(CodegenError::InvalidProtocol(format!(
            "invalid condition test op {op}"
        )));
    }
    if op == 7 {
        let b = matches!(plan[offset + 2], PlanAtom::Bool(true));
        out.push_str(if b { "true" } else { "false" });
        return Ok(());
    }
    let left_slot = usize::try_from(atom_as_i64(&plan[offset + 1])?)
        .map_err(|_| CodegenError::InvalidProtocol("invalid condition left slot".to_owned()))?;
    let left_ref = *cond_paths.get(left_slot).ok_or_else(|| {
        CodegenError::InvalidProtocol("condition left path ref out of bounds".to_owned())
    })?;
    let left_path = resolve_path(ec.paths, left_ref)?;

    let cmp = op & 7;
    if cmp == 0 {
        ec.imports.need("_t");
        out.push_str("_t(");
        emit_path_expr(out, left_path, ec.scope, ec.imports, ec.flags);
        out.push(')');
        return Ok(());
    }

    let op_str = match cmp {
        1 => ">",
        2 => "<",
        3 => "==",
        4 => "!=",
        5 => ">=",
        6 => "<=",
        _ => unreachable!(),
    };

    emit_path_expr(out, left_path, ec.scope, ec.imports, ec.flags);
    out.push_str(op_str);
    if (op & 8) != 0 {
        let right_slot = usize::try_from(atom_as_i64(&plan[offset + 2])?).map_err(|_| {
            CodegenError::InvalidProtocol("invalid condition right slot".to_owned())
        })?;
        let right_ref = *cond_paths.get(right_slot).ok_or_else(|| {
            CodegenError::InvalidProtocol("condition right path ref out of bounds".to_owned())
        })?;
        let right_path = resolve_path(ec.paths, right_ref)?;
        emit_path_expr(out, right_path, ec.scope, ec.imports, ec.flags);
    } else {
        emit_plan_literal(out, &plan[offset + 2]);
    }
    Ok(())
}

fn emit_plan_literal(out: &mut String, atom: &PlanAtom) {
    match atom {
        PlanAtom::Int(n) => {
            let _ = write!(out, "{n}");
        }
        PlanAtom::Float(f) => {
            let _ = write!(out, "{f}");
        }
        PlanAtom::Str(s) => push_js_string(out, s),
        PlanAtom::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
    }
}

fn atom_as_i64(atom: &PlanAtom) -> Result<i64, CodegenError> {
    match atom {
        PlanAtom::Int(n) => Ok(*n),
        _ => Err(CodegenError::InvalidProtocol(
            "expected integer atom in condition plan".to_owned(),
        )),
    }
}

fn resolve_path(paths: &[PathSpec], idx: usize) -> Result<&PathSpec, CodegenError> {
    paths
        .get(idx)
        .ok_or_else(|| CodegenError::InvalidProtocol(format!("path index {idx} out of bounds")))
}

/// Active hoisted root known-state guard inside a patch group.
#[derive(Clone, Copy)]
pub(crate) enum HoistedGuard<'a> {
    /// Enclosing guard already verified `PathSpec::Single(root)` is known.
    Single(&'a str),
    /// Enclosing guard bound `_u = !rk ? 2 : _hk(h, s, root)` and verified `_u != 0`,
    /// with `obj_var` (`"_o"` or `"_sv"`) holding the object-guarded root value.
    Partial { root: &'a str, obj_var: &'a str },
    /// Enclosing sub-object guard bound `_u1 = _u > 1 ? 2 : _ho(parent, sub) ? 1 : 0`
    /// and verified `_u1 != 0`, with `obj_var` (`"_o1"`) holding `_ob(parent?.sub)`.
    SubPartial {
        root: &'a str,
        sub: &'a str,
        obj_var: &'a str,
        u_var: &'a str,
    },
}

/// Emit a runtime `hasStateRoot` guard expression for `path_refs` when `rk` is true,
/// omitting any `PathSpec::Single(k)` already guaranteed by an enclosing hoisted guard
/// and shortening hoisted 2-segment/3-segment member checks to `_u>1||_ho(obj,"prop")`.
/// Returns `true` if a guard condition was written to `out`.
pub(crate) fn emit_paths_known_guard_skip(
    out: &mut String,
    path_refs: &[usize],
    paths: &[PathSpec],
    imports: &mut RuntimeImports,
    hoisted: Option<HoistedGuard<'_>>,
) -> Result<bool, CodegenError> {
    if path_refs.is_empty() {
        return Ok(false);
    }
    let skip_root = match hoisted {
        Some(
            HoistedGuard::Single(r)
            | HoistedGuard::Partial { root: r, .. }
            | HoistedGuard::SubPartial { root: r, .. },
        ) => Some(r),
        None => None,
    };
    let mut seen: BTreeSet<usize> = BTreeSet::new();
    let mut unique: Vec<usize> = Vec::with_capacity(path_refs.len());
    for &idx in path_refs {
        let path = resolve_path(paths, idx)?;
        if let (Some(skip), PathSpec::Single(s)) = (skip_root, path) {
            if s == skip {
                continue;
            }
        }
        if let (Some(HoistedGuard::SubPartial { root, sub, .. }), PathSpec::Multi(segs)) =
            (hoisted, path)
        {
            if segs.len() == 2 && segs[0] == root && segs[1] == sub {
                continue;
            }
        }
        if seen.insert(idx) {
            unique.push(idx);
        }
    }
    if unique.is_empty() {
        return Ok(false);
    }

    if let Some(h) = hoisted {
        if emit_all_hoisted_guard(out, &unique, paths, imports, h) {
            return Ok(true);
        }
    }

    imports.need("_hs");
    out.push_str("!rk||");
    if unique.len() > 1 {
        out.push('(');
    }
    for (i, idx) in unique.iter().enumerate() {
        let path = resolve_path(paths, *idx)?;
        if i > 0 {
            out.push_str("&&");
        }
        if emit_one_hoisted_check(out, path, imports, hoisted) {
            continue;
        }
        out.push_str("_hs(h,s,");
        emit_path_spec_literal(out, path);
        out.push(')');
    }
    if unique.len() > 1 {
        out.push(')');
    }
    Ok(true)
}

fn emit_one_hoisted_check(
    out: &mut String,
    path: &PathSpec,
    imports: &mut RuntimeImports,
    hoisted: Option<HoistedGuard<'_>>,
) -> bool {
    let PathSpec::Multi(segs) = path else {
        return false;
    };
    match hoisted {
        Some(HoistedGuard::Partial { root, obj_var })
            if segs.len() == 2 && segs[0] == root && segs[1] != "length" =>
        {
            imports.need("_ho");
            out.push_str("(_u>1||_ho(");
            out.push_str(obj_var);
            out.push(',');
            push_js_string(out, &segs[1]);
            out.push_str("))");
            true
        }
        Some(HoistedGuard::SubPartial {
            root,
            sub,
            obj_var,
            u_var,
        }) if segs.len() == 3 && segs[0] == root && segs[1] == sub && segs[2] != "length" => {
            imports.need("_ho");
            out.push('(');
            out.push_str(u_var);
            out.push_str(">1||_ho(");
            out.push_str(obj_var);
            out.push(',');
            push_js_string(out, &segs[2]);
            out.push_str("))");
            true
        }
        _ => false,
    }
}

fn emit_all_hoisted_guard(
    out: &mut String,
    unique: &[usize],
    paths: &[PathSpec],
    imports: &mut RuntimeImports,
    hoisted: HoistedGuard<'_>,
) -> bool {
    let (u_var, root, sub_opt, obj_var) = match hoisted {
        HoistedGuard::Partial { root, obj_var } => ("_u", root, None, obj_var),
        HoistedGuard::SubPartial {
            root,
            sub,
            obj_var,
            u_var,
        } => (u_var, root, Some(sub), obj_var),
        HoistedGuard::Single(_) => return false,
    };
    // Verify every path belongs to this hoisted root (so `u_var > 1` guarantees all are known).
    for &idx in unique {
        let Some(PathSpec::Multi(segs)) = paths.get(idx) else {
            return false;
        };
        if segs.first().map(String::as_str) != Some(root) {
            return false;
        }
        if let Some(sub) = sub_opt {
            if segs.get(1).map(String::as_str) != Some(sub) {
                return false;
            }
        }
    }
    out.push_str(u_var);
    out.push_str(">1||");
    if unique.len() > 1 {
        out.push('(');
    }
    for (i, &idx) in unique.iter().enumerate() {
        if i > 0 {
            out.push_str("&&");
        }
        let Some(PathSpec::Multi(segs)) = paths.get(idx) else {
            continue;
        };
        let direct_prop = match sub_opt {
            None if segs.len() == 2 && segs[1] != "length" => Some(segs[1].as_str()),
            Some(_) if segs.len() == 3 && segs[2] != "length" => Some(segs[2].as_str()),
            _ => None,
        };
        if let Some(prop) = direct_prop {
            imports.need("_ho");
            out.push_str("_ho(");
            out.push_str(obj_var);
            out.push(',');
            push_js_string(out, prop);
            out.push(')');
        } else {
            imports.need("_hs");
            out.push_str("_hs(h,s,");
            emit_path_spec_literal(out, &paths[idx]);
            out.push(')');
        }
    }
    if unique.len() > 1 {
        out.push(')');
    }
    true
}

/// Emit a compact `PathSpec` literal: dot-joined string `"a.b"` when segments contain no `.`
/// (zero per-call JS Array allocation), falling back to `["a.x","b"]` otherwise.
pub(crate) fn emit_path_spec_literal(out: &mut String, path: &PathSpec) {
    match path {
        PathSpec::Single(s) => push_js_string(out, s),
        PathSpec::Multi(segs) => {
            if !segs.is_empty() && segs.iter().all(|s| !s.is_empty() && !s.contains('.')) {
                let mut joined = String::with_capacity(segs.iter().map(|s| s.len() + 1).sum());
                for (i, seg) in segs.iter().enumerate() {
                    if i > 0 {
                        joined.push('.');
                    }
                    joined.push_str(seg);
                }
                push_js_string(out, &joined);
                return;
            }
            out.push('[');
            for (i, seg) in segs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(out, seg);
            }
            out.push(']');
        }
    }
}

/// Emit an event argument expression inside a static module-level event dispatcher
/// `(h, m, ev, s) => m.call(h, ...)`.
pub(crate) fn emit_event_arg_expr(
    out: &mut String,
    arg: &EventArg,
    scope: &ScopeCtx,
    imports: &mut RuntimeImports,
    flags: &mut ExprFlags,
) {
    match arg {
        EventArg::Event => out.push_str("ev"),
        EventArg::Null => out.push_str("null"),
        EventArg::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        EventArg::Num(n) => {
            let _ = write!(out, "{n}");
        }
        EventArg::Str(s) => push_js_string(out, s),
        EventArg::Path(raw) => {
            let spec = if raw.contains('.') {
                PathSpec::Multi(raw.split('.').map(str::to_owned).collect())
            } else {
                PathSpec::Single(raw.clone())
            };
            emit_path_expr(out, &spec, scope, imports, flags);
        }
    }
}
