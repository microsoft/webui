// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative `ConditionExpr` and lexical state-path compiler to specialized JS.
//!
//! Preserves exact `webui-expressions` & `webui-state` semantics:
//! - Empty arrays `[]` and empty objects `{}` are falsy.
//! - Missing identifier paths are falsy (`!missing` is `true`).
//! - Missing predicate operands cause the entire enclosing condition evaluation
//!   to resolve to `false` (even under `!` or `||` when reached), matching
//!   `Err(ExpressionError::MissingValue(_)) => Ok(false)`.
//! - Lexical scope lookup order: visible loop vars (innermost to outermost) ->
//!   component locals (respecting `_ABS` shadowing sentinel) -> global state.

use std::collections::HashMap;
use std::fmt::Write as _;

use webui_protocol::{
    condition_expr, ComparisonOperator, ConditionExpr, LogicalOperator, Predicate,
    PredicateOperand, WebUIProtocol,
};

use crate::analyze::describe_fragment_owner;
use crate::js_str::{push_js_string, push_prop_access};
use crate::CodegenError;

/// Module-level pool of deduplicated constant key-path arrays (`const _K0 = [...];`)
/// so multi-segment or `"length"` property lookups never allocate throwaway arrays per request.
#[derive(Default)]
pub(crate) struct KeyPool {
    map: HashMap<Vec<String>, usize>,
    entries: Vec<Vec<String>>,
}

impl KeyPool {
    #[must_use]
    pub(crate) fn intern(&mut self, keys: &[&str]) -> String {
        let owned: Vec<String> = keys.iter().map(|&k| k.to_owned()).collect();
        let idx = if let Some(&existing) = self.map.get(&owned) {
            existing
        } else {
            let idx = self.entries.len();
            self.map.insert(owned.clone(), idx);
            self.entries.push(owned);
            idx
        };
        format!("_K{idx}")
    }

    #[must_use]
    pub(crate) fn intern_full(&mut self, first: &str, rest: &[&str]) -> String {
        let mut owned = Vec::with_capacity(1 + rest.len());
        owned.push(first.to_owned());
        for &k in rest {
            owned.push(k.to_owned());
        }
        let idx = if let Some(&existing) = self.map.get(&owned) {
            existing
        } else {
            let idx = self.entries.len();
            self.map.insert(owned.clone(), idx);
            self.entries.push(owned);
            idx
        };
        format!("_K{idx}")
    }

    pub(crate) fn emit_declarations(&self, out: &mut String) {
        for (idx, keys) in self.entries.iter().enumerate() {
            let _ = write!(out, "const _K{idx} = [");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(out, k);
            }
            out.push_str("];\n");
        }
    }
}

/// Authoring directive hosting a compiled `ConditionExpr`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ConditionDirective<'a> {
    /// `<if condition="...">`
    If,
    /// Boolean attribute `?attr="{{...}}"` (or boolean native `:prop="{{...}}"`)
    BooleanAttr(&'a str),
}

/// Zero-allocation provenance descriptor passed to condition codegen.
#[derive(Clone, Copy)]
pub(crate) struct ConditionSite<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) frag_id: &'a str,
    pub(crate) directive: ConditionDirective<'a>,
}

/// Format a `ConditionExpr` AST back into human-readable WebUI condition syntax
/// iteratively (zero recursion, cold error path only).
#[cold]
#[inline(never)]
#[must_use]
pub(crate) fn format_condition_expr(condition: &ConditionExpr) -> String {
    enum FmtOp<'a> {
        Node(&'a ConditionExpr),
        Lit(&'static str),
    }
    let mut out = String::new();
    let mut stack = vec![FmtOp::Node(condition)];
    while let Some(op) = stack.pop() {
        match op {
            FmtOp::Lit(s) => out.push_str(s),
            FmtOp::Node(node) => match node.expr.as_ref() {
                Some(condition_expr::Expr::Identifier(id)) => out.push_str(&id.value),
                Some(condition_expr::Expr::Predicate(pred)) => {
                    let op_str = match ComparisonOperator::try_from(pred.operator) {
                        Ok(ComparisonOperator::Equal) => "==",
                        Ok(ComparisonOperator::NotEqual) => "!=",
                        Ok(ComparisonOperator::GreaterThan) => ">",
                        Ok(ComparisonOperator::LessThan) => "<",
                        Ok(ComparisonOperator::GreaterThanOrEqual) => ">=",
                        Ok(ComparisonOperator::LessThanOrEqual) => "<=",
                        _ => "?",
                    };
                    let _ = write!(out, "{} {op_str} {}", pred.left, pred.right);
                }
                Some(condition_expr::Expr::Not(not)) => {
                    out.push('!');
                    if let Some(inner) = not.condition.as_deref() {
                        stack.push(FmtOp::Node(inner));
                    }
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    let op_str = match LogicalOperator::try_from(c.op) {
                        Ok(LogicalOperator::And) => " && ",
                        Ok(LogicalOperator::Or) => " || ",
                        _ => " ? ",
                    };
                    if let Some(right) = c.right.as_deref() {
                        stack.push(FmtOp::Node(right));
                    }
                    stack.push(FmtOp::Lit(op_str));
                    if let Some(left) = c.left.as_deref() {
                        stack.push(FmtOp::Node(left));
                    }
                }
                None => out.push_str("<empty>"),
            },
        }
    }
    out
}

#[cold]
#[inline(never)]
fn condition_site_error(
    site: ConditionSite<'_>,
    condition: &ConditionExpr,
    reason: &str,
    help: Option<&str>,
) -> CodegenError {
    let owner = describe_fragment_owner(site.protocol, site.frag_id);
    let formatted = format_condition_expr(condition);
    let context = match site.directive {
        ConditionDirective::If => format!("`<if condition=\"{formatted}\">`"),
        ConditionDirective::BooleanAttr(attr) => {
            format!("boolean attribute `?{attr}` (`{formatted}`)")
        }
    };
    match help {
        Some(hint) => {
            CodegenError::InvalidProtocol(format!("{reason} in {context} in {owner}; {hint}"))
        }
        None => CodegenError::InvalidProtocol(format!("{reason} in {context} in {owner}")),
    }
}

/// Static lexical scope known at a codegen emission site.
#[derive(Clone, Debug)]
pub(crate) struct LexicalScope<'a> {
    /// Whether component `loc` may be non-null (inside a component body).
    pub(crate) has_locals: bool,
    /// Dynamic outer loop-chain variable name (non-None in standalone loop/child functions).
    pub(crate) dynamic_loop_var: Option<&'static str>,
    /// Statically inlined loop bindings from outermost to innermost: `(item_name, val_var, is_obj_var)`.
    pub(crate) inline_loops: Vec<(&'a str, String, String)>,
    /// Hoisted component-local root variables at function entry: `(root_key, val_var, is_obj_var)`.
    pub(crate) hoisted_locals: Vec<(&'a str, String, String)>,
}

impl<'a> LexicalScope<'a> {
    #[must_use]
    pub(crate) fn entry() -> Self {
        Self {
            has_locals: false,
            dynamic_loop_var: None,
            inline_loops: Vec::new(),
            hoisted_locals: Vec::new(),
        }
    }

    #[must_use]
    pub(crate) fn component() -> Self {
        Self {
            has_locals: true,
            dynamic_loop_var: None,
            inline_loops: Vec::new(),
            hoisted_locals: Vec::new(),
        }
    }

    #[must_use]
    pub(crate) fn dynamic_fragment() -> Self {
        Self {
            has_locals: true,
            dynamic_loop_var: Some("lp"),
            inline_loops: Vec::new(),
            hoisted_locals: Vec::new(),
        }
    }

    /// Push an inlined loop variable onto the scope.
    pub(crate) fn push_loop(&mut self, item_name: &'a str, val_var: String, is_obj_var: String) {
        self.inline_loops.push((item_name, val_var, is_obj_var));
    }

    /// Pop the innermost inlined loop variable.
    pub(crate) fn pop_loop(&mut self) {
        self.inline_loops.pop();
    }
}

/// Emit a fast JS expression resolving dotted `path` in `scope`, evaluating to
/// the resolved value or `undefined` when missing.
///
/// Specializes hot cases (direct top-level state reads, single-hop loop item
/// property reads like `item.title`, hoisted component prop reads) so V8 TurboFan
/// and Bun JSC execute monomorphic property loads with zero path splitting or
/// per-call array allocation.
#[must_use]
pub(crate) fn emit_resolve_expr(
    path: &str,
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
) -> String {
    let mut parts_iter = path.split('.');
    let Some(first) = parts_iter.next() else {
        return "undefined".to_owned();
    };
    let rest: Vec<&str> = parts_iter.collect();

    // Fast path 1: Entry scope with no locals and no loops -> direct read from global `s`.
    if !scope.has_locals && scope.dynamic_loop_var.is_none() && scope.inline_loops.is_empty() {
        return emit_root_read("s", "_so", first, &rest, keys);
    }

    // Fast path 2: Innermost inlined loop matches `first`!
    // Matches Rust `resolve_value_from_sources`: innermost loop is checked FIRST,
    // BEFORE component locals!
    if let Some((item_name, val_var, is_obj_var)) = scope.inline_loops.last() {
        if *item_name == first {
            if rest.is_empty() {
                return val_var.clone();
            }
            if rest.len() == 1 && rest[0] != "length" {
                let mut out = String::with_capacity(64);
                if !is_object_prototype_key(rest[0]) {
                    let _ = write!(out, "({is_obj_var}&&(_lv=");
                    push_prop_access(&mut out, val_var, rest[0]);
                    let _ = write!(out, ")!==undefined?_lv:_gl1({val_var},");
                    push_js_string(&mut out, rest[0]);
                    out.push_str(",s,");
                    push_js_string(&mut out, first);
                    out.push_str("))");
                } else {
                    let _ = write!(out, "_gl1({val_var},");
                    push_js_string(&mut out, rest[0]);
                    out.push_str(",s,");
                    push_js_string(&mut out, first);
                    out.push(')');
                }
                return out;
            }
            let key_ref = keys.intern(&rest);
            let mut out = String::with_capacity(64);
            let _ = write!(out, "_gl({val_var},{key_ref},s,");
            push_js_string(&mut out, first);
            out.push(')');
            return out;
        }
    }

    // Fast path 3: Component scope with no dynamic loops and no matching inline loop
    // -> check `loc` then fall back to `s`.
    let matches_any_inline_loop = scope.inline_loops.iter().any(|(name, _, _)| *name == first);
    if scope.dynamic_loop_var.is_none() && !matches_any_inline_loop {
        if !scope.has_locals {
            return emit_root_read("s", "_so", first, &rest, keys);
        }
        return emit_local_then_global(first, &rest, scope, keys);
    }

    // General lexical lookup (outer inline loop or dynamic loop chain `lp`).
    emit_general_lookup(first, &rest, scope, keys)
}

fn emit_root_read(
    root: &str,
    is_obj: &str,
    first: &str,
    rest: &[&str],
    keys: &mut KeyPool,
) -> String {
    if rest.is_empty() {
        if first == "length" {
            let mut out = String::with_capacity(48);
            let _ = write!(out, "_g1({root},\"length\")");
            return out;
        }
        let mut out = String::with_capacity(48);
        let _ = write!(out, "({is_obj}&&_h({root},");
        push_js_string(&mut out, first);
        out.push_str(")?");
        push_prop_access(&mut out, root, first);
        out.push_str(":undefined)");
        return out;
    }
    if rest.len() == 1 && first != "length" && rest[0] != "length" {
        let mut out = String::with_capacity(64);
        let _ = write!(out, "_g2({root},");
        push_js_string(&mut out, first);
        out.push(',');
        push_js_string(&mut out, rest[0]);
        out.push(')');
        return out;
    }
    if rest.len() == 2 && first != "length" && rest[0] != "length" && rest[1] != "length" {
        let mut out = String::with_capacity(72);
        let _ = write!(out, "_g3({root},");
        push_js_string(&mut out, first);
        out.push(',');
        push_js_string(&mut out, rest[0]);
        out.push(',');
        push_js_string(&mut out, rest[1]);
        out.push(')');
        return out;
    }
    let key_ref = keys.intern_full(first, rest);
    format!("_gp({root},{key_ref})")
}

/// Return whether `name` exists on `Object.prototype` and therefore requires an
/// explicit own-property check even on compiler-constructed plain prop objects.
#[must_use]
pub(crate) fn is_object_prototype_key(name: &str) -> bool {
    matches!(
        name,
        "constructor"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
            | "toString"
            | "valueOf"
            | "__proto__"
            | "__defineGetter__"
            | "__defineSetter__"
            | "__lookupGetter__"
            | "__lookupSetter__"
    )
}

fn emit_local_then_global(
    first: &str,
    rest: &[&str],
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
) -> String {
    // Hoisted component-local root (`const _rN = _lo ? loc.<first> : undefined;`):
    // inline monomorphic property loads with zero array allocation and zero helper calls!
    if let Some((_, val_var, obj_var)) = scope
        .hoisted_locals
        .iter()
        .find(|(name, _, _)| *name == first)
    {
        if rest.is_empty() {
            let mut out = String::with_capacity(88);
            let _ = write!(
                out,
                "({val_var}!==undefined?({val_var}===_ABS?undefined:{val_var}):(_so&&_h(s,"
            );
            push_js_string(&mut out, first);
            out.push_str(")?");
            push_prop_access(&mut out, "s", first);
            out.push_str(":undefined))");
            return out;
        }
        if rest.len() == 1 && rest[0] != "length" {
            let mut out = String::with_capacity(88);
            if !is_object_prototype_key(rest[0]) {
                let _ = write!(out, "({obj_var}&&(_lv=");
                push_prop_access(&mut out, val_var, rest[0]);
                out.push_str(")!==undefined?_lv:_rl2(loc,s,");
                push_js_string(&mut out, first);
                out.push(',');
                push_js_string(&mut out, rest[0]);
                out.push_str("))");
            } else {
                out.push_str("_rl2(loc,s,");
                push_js_string(&mut out, first);
                out.push(',');
                push_js_string(&mut out, rest[0]);
                out.push(')');
            }
            return out;
        }
        if rest.len() == 2 && rest[0] != "length" && rest[1] != "length" {
            let mut out = String::with_capacity(120);
            let _ = write!(out, "((_lv=_g2({val_var},");
            push_js_string(&mut out, rest[0]);
            out.push(',');
            push_js_string(&mut out, rest[1]);
            let _ = write!(out, "))!==undefined?_lv:({val_var}===_ABS?undefined:_g3(s,");
            push_js_string(&mut out, first);
            out.push(',');
            push_js_string(&mut out, rest[0]);
            out.push(',');
            push_js_string(&mut out, rest[1]);
            out.push_str(")))");
            return out;
        }
    }

    if rest.is_empty() && first != "length" && !is_object_prototype_key(first) {
        // `loc` is always null or a compiler-constructed plain object whose
        // missing props are set to `_ABS` (never `undefined`). Static property
        // access keeps V8 TurboFan and Bun JSC inline caches 100% monomorphic!
        let mut out = String::with_capacity(96);
        out.push_str("(_lo&&(_lv=");
        push_prop_access(&mut out, "loc", first);
        out.push_str(")!==undefined?(_lv===_ABS?undefined:_lv):(_so&&_h(s,");
        push_js_string(&mut out, first);
        out.push_str(")?");
        push_prop_access(&mut out, "s", first);
        out.push_str(":undefined))");
        return out;
    }
    if rest.is_empty() {
        let mut out = String::with_capacity(72);
        out.push_str("_rl1(loc,s,");
        push_js_string(&mut out, first);
        out.push(')');
        return out;
    }
    if rest.len() == 1 && first != "length" && rest[0] != "length" {
        let mut out = String::with_capacity(72);
        out.push_str("_rl2(loc,s,");
        push_js_string(&mut out, first);
        out.push(',');
        push_js_string(&mut out, rest[0]);
        out.push(')');
        return out;
    }
    if rest.len() == 2 && first != "length" && rest[0] != "length" && rest[1] != "length" {
        let mut out = String::with_capacity(84);
        out.push_str("_rl3(loc,s,");
        push_js_string(&mut out, first);
        out.push(',');
        push_js_string(&mut out, rest[0]);
        out.push(',');
        push_js_string(&mut out, rest[1]);
        out.push(')');
        return out;
    }
    let key_ref = keys.intern(rest);
    let mut out = String::with_capacity(64);
    out.push_str("_rlp(loc,s,");
    push_js_string(&mut out, first);
    let _ = write!(out, ",{key_ref})");
    out
}

fn emit_general_lookup(
    first: &str,
    rest: &[&str],
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
) -> String {
    // Visible loop bindings always shadow component locals of the same name
    // (native loop entry removes the shadowed local for the loop's lifetime).
    if scope.dynamic_loop_var.is_none() {
        if let Some((_, val_var, _)) = scope
            .inline_loops
            .iter()
            .rev()
            .find(|(name, _, _)| *name == first)
        {
            if rest.is_empty() {
                return val_var.clone();
            }
            if rest.len() == 1 && rest[0] != "length" {
                let mut out = String::with_capacity(64);
                let _ = write!(out, "_gl1({val_var},");
                push_js_string(&mut out, rest[0]);
                out.push_str(",s,");
                push_js_string(&mut out, first);
                out.push(')');
                return out;
            }
            let key_ref = keys.intern(rest);
            let mut out = String::with_capacity(64);
            let _ = write!(out, "_gl({val_var},{key_ref},s,");
            push_js_string(&mut out, first);
            out.push(')');
            return out;
        }
    }

    // Full dynamic lookup with `lp` (linked list of `{n, v, p}`) + `loc` + `s`.
    let mut out = String::with_capacity(96);
    out.push_str("_res(");
    if scope.has_locals {
        out.push_str("loc");
    } else {
        out.push_str("null");
    }
    out.push(',');
    // Build combined loop chain if inline loops exist inside a dynamic fragment.
    if scope.inline_loops.is_empty() {
        out.push_str(scope.dynamic_loop_var.unwrap_or("null"));
    } else {
        for (name, val_var, _) in scope.inline_loops.iter().rev() {
            out.push_str("{n:");
            push_js_string(&mut out, name);
            out.push_str(",v:");
            out.push_str(val_var);
            out.push_str(",p:");
        }
        out.push_str(scope.dynamic_loop_var.unwrap_or("null"));
        for _ in &scope.inline_loops {
            out.push('}');
        }
    }
    out.push_str(",s,");
    push_js_string(&mut out, first);
    out.push(',');
    if rest.is_empty() {
        out.push_str("null");
    } else {
        out.push_str(&keys.intern(rest));
    }
    out.push(')');
    out
}

/// Validate a `ConditionExpr` against WebUI's logical-operator constraints
/// (max 5 logical operators, no mixing `&&` and `||`) iteratively.
fn validate_condition(
    condition: &ConditionExpr,
    site: ConditionSite<'_>,
) -> Result<bool, CodegenError> {
    let mut stack = vec![condition];
    let mut op_count = 0usize;
    let mut last_op: Option<i32> = None;
    let mut has_mixed = false;
    let mut has_predicate = false;

    while let Some(node) = stack.pop() {
        match node.expr.as_ref() {
            Some(condition_expr::Expr::Compound(c)) => {
                op_count += 1;
                if let Some(prev) = last_op {
                    if prev != c.op {
                        has_mixed = true;
                    }
                } else {
                    last_op = Some(c.op);
                }
                if let Some(r) = c.right.as_deref() {
                    stack.push(r);
                }
                if let Some(l) = c.left.as_deref() {
                    stack.push(l);
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Some(condition_expr::Expr::Predicate(_)) => {
                has_predicate = true;
            }
            Some(condition_expr::Expr::Identifier(_)) => {}
            None => {
                return Err(condition_site_error(
                    site,
                    condition,
                    "empty condition expression",
                    None,
                ));
            }
        }
    }

    if has_mixed {
        return Err(condition_site_error(
            site,
            condition,
            "mixed AND (`&&`) and OR (`||`) operators in condition",
            Some("WebUI conditions cannot mix `&&` and `||` in one expression — split into nested `<if>` blocks"),
        ));
    }
    if op_count > 5 {
        return Err(condition_site_error(
            site,
            condition,
            &format!("too many logical operators in condition (found {op_count}, maximum 5)"),
            Some("split complex conditions into nested `<if>` blocks or precompute a boolean in server state"),
        ));
    }

    Ok(has_predicate)
}

enum EmitStep<'a> {
    Visit(&'a ConditionExpr),
    ApplyNot,
    ApplyCompound(LogicalOperator),
}

/// Compile a `ConditionExpr` into a JS boolean expression matching
/// `WebUIHandler::evaluate_condition` byte-for-byte.
///
/// Uses an explicit iterative stack (zero recursion). When a condition contains
/// a `Predicate` nested inside `Not` or `Compound`, uses 3-state propagation
/// (`0` = false, `1` = true, `-1` = missing operand) so `Err(MissingValue) => false`
/// semantics match Rust even under `!` and `||`.
pub(crate) fn emit_condition_expr(
    condition: &ConditionExpr,
    scope: &LexicalScope<'_>,
    site: ConditionSite<'_>,
    keys: &mut KeyPool,
) -> Result<String, CodegenError> {
    let has_predicate = validate_condition(condition, site)?;

    // Fast path: standalone Identifier or standalone Predicate needs no 3-state wrapper.
    match condition.expr.as_ref() {
        Some(condition_expr::Expr::Identifier(id)) => {
            return Ok(emit_identifier_bool(&id.value, scope, keys));
        }
        Some(condition_expr::Expr::Predicate(pred)) => {
            return emit_predicate_expr(pred, scope, false, keys).map_err(|err| match err {
                CodegenError::InvalidProtocol(msg) => {
                    condition_site_error(site, condition, &msg, None)
                }
                other => other,
            });
        }
        _ => {}
    }

    // If no predicates appear anywhere in the tree, missing identifiers simply
    // evaluate to `false` so standard JS `!`, `&&`, `||` are 100% exact!
    if !has_predicate {
        return emit_boolean_tree(condition, scope, keys).map_err(|err| match err {
            CodegenError::InvalidProtocol(msg) => condition_site_error(site, condition, &msg, None),
            other => other,
        });
    }

    // Tree contains predicates inside Not/Compound: evaluate in 3-state mode
    // (`0` = false, `1` = true, `-1` = missing operand), then compare `=== 1`.
    let tri = emit_tristate_tree(condition, scope, keys).map_err(|err| match err {
        CodegenError::InvalidProtocol(msg) => condition_site_error(site, condition, &msg, None),
        other => other,
    })?;
    Ok(format!("({tri}===1)"))
}

fn emit_identifier_bool(value: &str, scope: &LexicalScope<'_>, keys: &mut KeyPool) -> String {
    if value == "true" {
        return "true".to_owned();
    }
    if value == "false" {
        return "false".to_owned();
    }
    let resolved = emit_resolve_expr(value, scope, keys);
    format!("_tr({resolved})")
}

fn emit_boolean_tree(
    condition: &ConditionExpr,
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
) -> Result<String, CodegenError> {
    let mut work = vec![EmitStep::Visit(condition)];
    let mut values: Vec<String> = Vec::new();

    while let Some(step) = work.pop() {
        match step {
            EmitStep::Visit(node) => match node.expr.as_ref() {
                Some(condition_expr::Expr::Identifier(id)) => {
                    values.push(emit_identifier_bool(&id.value, scope, keys));
                }
                Some(condition_expr::Expr::Not(not)) => {
                    let inner = not.condition.as_deref().ok_or_else(|| {
                        CodegenError::InvalidProtocol("not condition missing inner".to_owned())
                    })?;
                    work.push(EmitStep::ApplyNot);
                    work.push(EmitStep::Visit(inner));
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    let left = c.left.as_deref().ok_or_else(|| {
                        CodegenError::InvalidProtocol("compound missing left".to_owned())
                    })?;
                    let right = c.right.as_deref().ok_or_else(|| {
                        CodegenError::InvalidProtocol("compound missing right".to_owned())
                    })?;
                    let op = LogicalOperator::try_from(c.op).map_err(|_| {
                        CodegenError::InvalidProtocol(format!("invalid logical op {}", c.op))
                    })?;
                    work.push(EmitStep::ApplyCompound(op));
                    work.push(EmitStep::Visit(right));
                    work.push(EmitStep::Visit(left));
                }
                Some(condition_expr::Expr::Predicate(_)) | None => {
                    return Err(CodegenError::InvalidProtocol(
                        "unexpected node in pure-boolean condition tree".to_owned(),
                    ));
                }
            },
            EmitStep::ApplyNot => {
                let inner = values.pop().ok_or_else(|| {
                    CodegenError::InvalidProtocol("condition stack underflow".to_owned())
                })?;
                values.push(format!("(!{inner})"));
            }
            EmitStep::ApplyCompound(op) => {
                let right = values.pop().ok_or_else(|| {
                    CodegenError::InvalidProtocol("condition stack underflow".to_owned())
                })?;
                let left = values.pop().ok_or_else(|| {
                    CodegenError::InvalidProtocol("condition stack underflow".to_owned())
                })?;
                let js_op = match op {
                    LogicalOperator::And => "&&",
                    LogicalOperator::Or => "||",
                    LogicalOperator::Unspecified => {
                        return Err(CodegenError::InvalidProtocol(
                            "unspecified logical operator".to_owned(),
                        ));
                    }
                };
                values.push(format!("({left}{js_op}{right})"));
            }
        }
    }

    values.pop().ok_or_else(|| {
        CodegenError::InvalidProtocol("empty condition compilation result".to_owned())
    })
}

fn emit_tristate_tree(
    condition: &ConditionExpr,
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
) -> Result<String, CodegenError> {
    let mut work = vec![EmitStep::Visit(condition)];
    let mut values: Vec<String> = Vec::new();

    while let Some(step) = work.pop() {
        match step {
            EmitStep::Visit(node) => match node.expr.as_ref() {
                Some(condition_expr::Expr::Identifier(id)) => {
                    let b = emit_identifier_bool(&id.value, scope, keys);
                    values.push(format!("({b}?1:0)"));
                }
                Some(condition_expr::Expr::Predicate(pred)) => {
                    values.push(emit_predicate_expr(pred, scope, true, keys)?);
                }
                Some(condition_expr::Expr::Not(not)) => {
                    let inner = not.condition.as_deref().ok_or_else(|| {
                        CodegenError::InvalidProtocol("not condition missing inner".to_owned())
                    })?;
                    work.push(EmitStep::ApplyNot);
                    work.push(EmitStep::Visit(inner));
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    let left = c.left.as_deref().ok_or_else(|| {
                        CodegenError::InvalidProtocol("compound missing left".to_owned())
                    })?;
                    let right = c.right.as_deref().ok_or_else(|| {
                        CodegenError::InvalidProtocol("compound missing right".to_owned())
                    })?;
                    let op = LogicalOperator::try_from(c.op).map_err(|_| {
                        CodegenError::InvalidProtocol(format!("invalid logical op {}", c.op))
                    })?;
                    work.push(EmitStep::ApplyCompound(op));
                    work.push(EmitStep::Visit(right));
                    work.push(EmitStep::Visit(left));
                }
                None => {
                    return Err(CodegenError::InvalidProtocol(
                        "empty condition expression".to_owned(),
                    ));
                }
            },
            EmitStep::ApplyNot => {
                let inner = values.pop().ok_or_else(|| {
                    CodegenError::InvalidProtocol("condition stack underflow".to_owned())
                })?;
                values.push(format!("_cnot({inner})"));
            }
            EmitStep::ApplyCompound(op) => {
                let right = values.pop().ok_or_else(|| {
                    CodegenError::InvalidProtocol("condition stack underflow".to_owned())
                })?;
                let left = values.pop().ok_or_else(|| {
                    CodegenError::InvalidProtocol("condition stack underflow".to_owned())
                })?;
                // Preserve exact short-circuit evaluation: right is evaluated lazily!
                match op {
                    LogicalOperator::And => {
                        values.push(format!("((_ct=({left}))===1?({right}):_ct)"));
                    }
                    LogicalOperator::Or => {
                        values.push(format!("((_ct=({left}))===0?({right}):_ct)"));
                    }
                    LogicalOperator::Unspecified => {
                        return Err(CodegenError::InvalidProtocol(
                            "unspecified logical operator".to_owned(),
                        ));
                    }
                }
            }
        }
    }

    values.pop().ok_or_else(|| {
        CodegenError::InvalidProtocol("empty condition compilation result".to_owned())
    })
}

fn emit_predicate_expr(
    pred: &Predicate,
    scope: &LexicalScope<'_>,
    tristate: bool,
    keys: &mut KeyPool,
) -> Result<String, CodegenError> {
    let op = ComparisonOperator::try_from(pred.operator).map_err(|_| {
        CodegenError::InvalidProtocol(format!("invalid comparison operator {}", pred.operator))
    })?;
    let op_code: u8 = match op {
        ComparisonOperator::Equal => 0,
        ComparisonOperator::NotEqual => 1,
        ComparisonOperator::GreaterThan => 2,
        ComparisonOperator::LessThan => 3,
        ComparisonOperator::GreaterThanOrEqual => 4,
        ComparisonOperator::LessThanOrEqual => 5,
        ComparisonOperator::Unspecified => {
            return Err(CodegenError::InvalidProtocol(
                "unspecified comparison operator".to_owned(),
            ));
        }
    };

    let left_expr = emit_resolve_expr(&pred.left, scope, keys);

    match PredicateOperand::classify(&pred.right) {
        PredicateOperand::Path(right_path) => {
            let right_expr = emit_resolve_expr(right_path, scope, keys);
            let helper = if tristate { "_cmp3" } else { "_cmp" };
            Ok(format!("{helper}({left_expr},{op_code},{right_expr})"))
        }
        literal => {
            const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
            const MAX_SAFE_UINT: u64 = 9_007_199_254_740_991;
            let mut needs_eq_helper = false;
            let right_lit = match literal {
                PredicateOperand::String(s) => {
                    let mut lit = String::with_capacity(s.len() + 2);
                    push_js_string(&mut lit, s);
                    lit
                }
                PredicateOperand::Bool(b) => {
                    if b {
                        "true".to_owned()
                    } else {
                        "false".to_owned()
                    }
                }
                PredicateOperand::Integer(i) => {
                    if (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&i) {
                        i.to_string()
                    } else {
                        needs_eq_helper = true;
                        format!("{i}n")
                    }
                }
                PredicateOperand::Uint(u) => {
                    if u <= MAX_SAFE_UINT {
                        u.to_string()
                    } else {
                        needs_eq_helper = true;
                        format!("{u}n")
                    }
                }
                PredicateOperand::Float(f) if f.is_finite() => {
                    if f.abs() > MAX_SAFE_INT as f64 {
                        // State integers in `[i64::MIN, u64::MAX]` outside JS safe range
                        // decode as `BigInt`, so raw `===` would miss exact float matches.
                        needs_eq_helper = true;
                    }
                    let mut s = f.to_string();
                    if s == "-0" {
                        s = "0".to_owned();
                    }
                    s
                }
                _ => {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "invalid predicate literal `{}`",
                        pred.right
                    )));
                }
            };
            // Fast path for non-tristate `==` against a safe primitive literal!
            if !tristate && !needs_eq_helper && op == ComparisonOperator::Equal {
                return Ok(format!("({left_expr}==={right_lit})"));
            }
            if !tristate && op == ComparisonOperator::NotEqual {
                return Ok(format!("_cmp({left_expr},1,{right_lit})"));
            }
            let helper = if tristate { "_cmp3" } else { "_cmp" };
            Ok(format!("{helper}({left_expr},{op_code},{right_lit})"))
        }
    }
}
