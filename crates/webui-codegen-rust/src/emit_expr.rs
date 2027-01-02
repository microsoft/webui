// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative compilation of WebUI dotted paths and `ConditionExpr` trees into
//! native zero-allocation Rust expressions.

use std::collections::HashMap;

use webui_protocol::{
    condition_expr, ComparisonOperator, ConditionExpr, LogicalOperator, Predicate, PredicateOperand,
};

use crate::analyze::{rust_str_lit, PropField};

/// One active lexical `<for>` loop binding visible at the current codegen point.
#[derive(Clone, Debug)]
pub(crate) struct LexicalLoopVar {
    pub(crate) item_name: String,
    /// Rust local variable holding `StateRef<'state>`.
    pub(crate) ref_ident: String,
    /// Rust local variable holding `Option<StateObjectRef<'state>>`.
    pub(crate) obj_ident: String,
    /// Pre-hoisted root fallback object `Option<StateObjectRef<'state>>` for `ctx.root_obj[item_name]`.
    pub(crate) root_fb_ident: Option<String>,
    /// Stack-allocated `[0u32; K]` member-index hint array + field-to-slot map for `JsonTape` loops.
    pub(crate) hint_array: Option<(String, HashMap<String, usize>)>,
}

/// Direct local binding for a prop passed into an inlined component callsite.
///
/// Avoids constructing a `Props_<slot>` struct and eliminates `PropValue::Unset`
/// runtime branches since passed vs unpassed props are statically known at the callsite.
#[derive(Clone, Debug)]
pub(crate) enum InlinePropBinding {
    /// Local `Option<aot::StateRef<'state>>` variable (`None` means `Absent`, shadowing global state).
    OptIdent(String),
    /// Local `bool` variable from a `?attr` boolean attribute.
    BoolIdent(String),
    /// Local `String` variable from a template attribute.
    StrIdent(String),
    /// Compile-time static string literal from a `raw_value` attribute.
    StaticStr(String),
}

impl InlinePropBinding {
    pub(crate) fn as_opt_state_ref_expr(&self) -> String {
        match self {
            Self::OptIdent(id) => id.clone(),
            Self::BoolIdent(id) => format!("Some(aot::StateRef::bool({id}))"),
            Self::StrIdent(id) => format!("Some(aot::StateRef::str(&{id}))"),
            Self::StaticStr(s) => format!("Some(aot::StateRef::str({}))", rust_str_lit(s)),
        }
    }

    pub(crate) fn as_prop_value_expr(&self) -> String {
        match self {
            Self::OptIdent(id) => format!(
                "match {id} {{ Some(__v) => aot::PropValue::Value(__v), None => aot::PropValue::Absent }}"
            ),
            Self::BoolIdent(id) => format!("aot::PropValue::Value(aot::StateRef::bool({id}))"),
            Self::StrIdent(id) => format!("aot::PropValue::Value(aot::StateRef::str(&{id}))"),
            Self::StaticStr(s) => {
                format!("aot::PropValue::Value(aot::StateRef::str({}))", rust_str_lit(s))
            }
        }
    }
}

/// Pre-unpacked object handle + pre-hoisted root fallback for a dotted prop (`prop.field`).
#[derive(Clone, Debug)]
pub(crate) struct UnpackedPropObj {
    pub(crate) obj_ident: String,
    pub(crate) root_fb_ident: String,
}

/// Lexical scope active at a point inside a generated render function.
#[derive(Clone, Debug, Default)]
pub(crate) struct LexicalScope<'a> {
    /// Owning entry or component template ID for condition diagnostics.
    pub(crate) owner_id: &'a str,
    /// Active loop variables (outermost -> innermost) in the current component/entry.
    pub(crate) loops: Vec<LexicalLoopVar>,
    /// Props struct fields of the enclosing non-inlined component (empty for entries/routes/inlined).
    pub(crate) props: &'a [PropField],
    /// Direct local bindings for props passed at an inlined component callsite.
    pub(crate) inline_props: HashMap<String, InlinePropBinding>,
    /// Pre-unpacked `(prop_obj, root_fb_obj)` locals for dotted component props (`todo.*`, `meta.*`).
    pub(crate) prop_objs: HashMap<String, UnpackedPropObj>,
    /// Intra-block CSE map: full dotted path -> local `Option<aot::StateRef<'state>>`.
    pub(crate) cse_vals: HashMap<String, String>,
    /// Intra-block CSE map: 1-segment root path -> local `Option<aot::StateObjectRef<'state>>`.
    pub(crate) cse_objs: HashMap<String, String>,
    /// When rendering a shared/recursive sub-fragment function, dynamic loop vector
    /// parameter name (e.g. `Some("dyn_loops")`), otherwise `None`.
    pub(crate) dyn_loops_param: Option<&'a str>,
    /// When rendering a shared/recursive sub-fragment function, dynamic prop slice
    /// parameter name (e.g. `Some("dyn_props")`), otherwise `None`.
    pub(crate) dyn_props_param: Option<&'a str>,
}

impl<'a> LexicalScope<'a> {
    fn find_loop(&self, name: &str) -> Option<&LexicalLoopVar> {
        self.loops.iter().rev().find(|lv| lv.item_name == name)
    }

    fn find_prop(&self, name: &str) -> Option<&PropField> {
        self.props.iter().find(|p| p.prop_name == name)
    }

    /// Remove any CSE entries whose root identifier is shadowed by `name`.
    pub(crate) fn invalidate_cse_root(&mut self, name: &str) {
        self.cse_objs.remove(name);
        self.cse_vals
            .retain(|path, _| path.split('.').next() != Some(name));
    }
}

/// Compile a dotted path (e.g. `"item.author.name"` or `"items.length"`) into a
/// Rust expression evaluating to `Option<aot::StateRef<'state>>`.
///
/// Splits the path at codegen time so runtime rendering never scans for `.` bytes.
pub(crate) fn emit_path_expr(path: &str, scope: &LexicalScope<'_>) -> String {
    // 0. Exact intra-block CSE hit!
    if let Some(ident) = scope.cse_vals.get(path) {
        return ident.clone();
    }

    let mut parts = path.split('.');
    let Some(first) = parts.next() else {
        return "None".to_owned();
    };
    let rest: Vec<&str> = parts.collect();

    // 1. Static active inline loop variable match (innermost wins; shadows captured
    //    outer loop bindings in shared helpers and component props).
    if let Some(lv) = scope.find_loop(first) {
        if rest.is_empty() {
            return format!("Some({})", lv.ref_ident);
        }
        return emit_loop_path_expr(lv, first, &rest);
    }

    // 2. Dynamic captured outer loop bindings for shared/recursive sub-fragment helpers.
    if let Some(dyn_param) = scope.dyn_loops_param {
        return emit_dynamic_loop_path_expr(path, first, &rest, scope, dyn_param);
    }

    // 3a. Direct inline component prop binding (zero `Props_N` struct, zero `Unset` branch!).
    if let Some(binding) = scope.inline_props.get(first) {
        if rest.is_empty() {
            return binding.as_opt_state_ref_expr();
        }
        if let (Some(unpacked), Some((&first_rest, tail))) =
            (scope.prop_objs.get(first), rest.split_first())
        {
            if first_rest != "length" {
                if tail.is_empty() {
                    return format!(
                        "aot::obj_field_with_fallback({}, {}, {})",
                        unpacked.obj_ident,
                        unpacked.root_fb_ident,
                        rust_str_lit(first_rest)
                    );
                }
                let mut local = format!(
                    "aot::obj_field({}, {})",
                    unpacked.obj_ident,
                    rust_str_lit(first_rest)
                );
                let mut root = format!(
                    "aot::obj_field({}, {})",
                    unpacked.root_fb_ident,
                    rust_str_lit(first_rest)
                );
                for &seg in tail {
                    local = append_segment_step(local, seg);
                    root = append_segment_step(root, seg);
                }
                return format!("({local}).or_else(|| {root})");
            }
        }
        let from_root = emit_root_path_chain(first, &rest);
        let base = binding.as_opt_state_ref_expr();
        let from_prop = emit_segment_chain("__v", &rest);
        return format!(
            "match {base} {{ Some(__v) => ({from_prop}).or_else(|| {from_root}), None => None }}"
        );
    }

    // 3b. Static non-inlined component prop match (direct struct field access, zero HashMap/scan).
    if let Some(prop) = scope.find_prop(first) {
        let field_access = format!("props.{}", prop.rust_ident);
        if rest.is_empty() {
            let from_root = emit_root_path_chain(first, &rest);
            return format!(
                "match {field_access} {{ aot::PropValue::Value(__v) => Some(__v), aot::PropValue::Absent => None, aot::PropValue::Unset => {from_root} }}"
            );
        }
        if let (Some(unpacked), Some((&first_rest, tail))) =
            (scope.prop_objs.get(first), rest.split_first())
        {
            if first_rest != "length" {
                if tail.is_empty() {
                    return format!(
                        "aot::obj_field_with_fallback({}, {}, {})",
                        unpacked.obj_ident,
                        unpacked.root_fb_ident,
                        rust_str_lit(first_rest)
                    );
                }
                let mut local = format!(
                    "aot::obj_field({}, {})",
                    unpacked.obj_ident,
                    rust_str_lit(first_rest)
                );
                let mut root = format!(
                    "aot::obj_field({}, {})",
                    unpacked.root_fb_ident,
                    rust_str_lit(first_rest)
                );
                for &seg in tail {
                    local = append_segment_step(local, seg);
                    root = append_segment_step(root, seg);
                }
                return format!("({local}).or_else(|| {root})");
            }
        }
        let from_root = emit_root_path_chain(first, &rest);
        let from_prop = emit_segment_chain("__v", &rest);
        return format!(
            "match {field_access} {{ aot::PropValue::Value(__v) => ({from_prop}).or_else(|| {from_root}), aot::PropValue::Absent => None, aot::PropValue::Unset => {from_root} }}"
        );
    }

    // 4. Dynamic forwarded component prop scope (when dyn_props is active without dyn_loops).
    if let Some(dyn_props) = scope.dyn_props_param {
        return emit_dyn_prop_fallback(first, &rest, dyn_props);
    }

    // 5. Intra-block CSE unpacked root object hit (e.g. `activeUser.name`, `activeUser.role`).
    if let (Some(obj_ident), Some((&first_rest, tail))) =
        (scope.cse_objs.get(first), rest.split_first())
    {
        if first_rest != "length" {
            let mut expr = format!("aot::obj_field({obj_ident}, {})", rust_str_lit(first_rest));
            for &seg in tail {
                expr = append_segment_step(expr, seg);
            }
            return expr;
        }
    }

    // 6. Direct root state lookup (zero loop/prop overhead).
    emit_root_path_chain(first, &rest)
}

fn emit_loop_path_expr(lv: &LexicalLoopVar, first: &str, rest: &[&str]) -> String {
    let Some((&first_rest, tail)) = rest.split_first() else {
        return format!("Some({})", lv.ref_ident);
    };
    if first_rest != "length" {
        if let Some(ref fb_ident) = lv.root_fb_ident {
            let first_lit = rust_str_lit(first_rest);
            if tail.is_empty() {
                if let Some((ref hints_ident, ref slots)) = lv.hint_array {
                    if let Some(&slot_idx) = slots.get(first_rest) {
                        return format!(
                            "aot::obj_field_hinted_with_fallback({}, {}, {}, &mut {hints_ident}[{slot_idx}])",
                            lv.obj_ident, fb_ident, first_lit
                        );
                    }
                }
                return format!(
                    "aot::obj_field_with_fallback({}, {}, {})",
                    lv.obj_ident, fb_ident, first_lit
                );
            }
            let mut local = if let Some((ref hints_ident, ref slots)) = lv.hint_array {
                if let Some(&slot_idx) = slots.get(first_rest) {
                    format!(
                        "aot::obj_field_hinted_with_fallback({}, None, {}, &mut {hints_ident}[{slot_idx}])",
                        lv.obj_ident, first_lit
                    )
                } else {
                    format!("aot::obj_field({}, {})", lv.obj_ident, first_lit)
                }
            } else {
                format!("aot::obj_field({}, {})", lv.obj_ident, first_lit)
            };
            let mut root = format!("aot::obj_field({}, {})", fb_ident, first_lit);
            for &seg in tail {
                local = append_segment_step(local, seg);
                root = append_segment_step(root, seg);
            }
            return format!("({local}).or_else(|| {root})");
        }
    }
    let from_loop = emit_segment_chain_from_loop(lv, rest);
    let from_root = emit_root_path_chain(first, rest);
    format!("({from_loop}).or_else(|| {from_root})")
}

fn emit_dyn_prop_fallback(first: &str, rest: &[&str], dyn_props: &str) -> String {
    let first_lit = rust_str_lit(first);
    let from_root = emit_root_path_chain(first, rest);
    if rest.is_empty() {
        format!(
            "match aot::lookup_dyn_prop({dyn_props}, {first_lit}) {{ aot::PropValue::Value(__v) => Some(__v), aot::PropValue::Absent => None, aot::PropValue::Unset => {from_root} }}"
        )
    } else {
        let from_prop = emit_segment_chain("__v", rest);
        format!(
            "match aot::lookup_dyn_prop({dyn_props}, {first_lit}) {{ aot::PropValue::Value(__v) => ({from_prop}).or_else(|| {from_root}), aot::PropValue::Absent => None, aot::PropValue::Unset => {from_root} }}"
        )
    }
}

fn emit_dynamic_loop_path_expr(
    _full_path: &str,
    first: &str,
    rest: &[&str],
    scope: &LexicalScope<'_>,
    dyn_param: &str,
) -> String {
    let first_lit = rust_str_lit(first);
    let from_root = emit_root_path_chain(first, rest);
    let fallback = if let Some(prop) = scope.find_prop(first) {
        let field_access = format!("props.{}", prop.rust_ident);
        if rest.is_empty() {
            format!(
                "match {field_access} {{ aot::PropValue::Value(__v) => Some(__v), aot::PropValue::Absent => None, aot::PropValue::Unset => {from_root} }}"
            )
        } else {
            let from_prop = emit_segment_chain("__v", rest);
            format!(
                "match {field_access} {{ aot::PropValue::Value(__v) => ({from_prop}).or_else(|| {from_root}), aot::PropValue::Absent => None, aot::PropValue::Unset => {from_root} }}"
            )
        }
    } else if let Some(dyn_props) = scope.dyn_props_param {
        emit_dyn_prop_fallback(first, rest, dyn_props)
    } else {
        from_root.clone()
    };

    if rest.is_empty() {
        format!(
            "match {dyn_param}.iter().rev().find(|(__k, _)| *__k == {first_lit}) {{ Some((_, __v)) => Some(*__v), None => {fallback} }}"
        )
    } else {
        let from_loop = emit_segment_chain("*__v", rest);
        format!(
            "match {dyn_param}.iter().rev().find(|(__k, _)| *__k == {first_lit}) {{ Some((_, __v)) => ({from_loop}).or_else(|| {from_root}), None => {fallback} }}"
        )
    }
}

fn emit_segment_chain_from_loop(lv: &LexicalLoopVar, rest: &[&str]) -> String {
    let Some((&first_rest, tail)) = rest.split_first() else {
        return format!("Some({})", lv.ref_ident);
    };
    let mut expr = if first_rest == "length" {
        format!("aot::field_or_length({})", lv.ref_ident)
    } else {
        format!(
            "aot::obj_field({}, {})",
            lv.obj_ident,
            rust_str_lit(first_rest)
        )
    };
    for &seg in tail {
        expr = append_segment_step(expr, seg);
    }
    expr
}

fn emit_root_path_chain(first: &str, rest: &[&str]) -> String {
    let mut expr = if first == "length" {
        "aot::root_field_or_length(ctx.root)".to_owned()
    } else {
        format!("aot::obj_field(ctx.root_obj, {})", rust_str_lit(first))
    };
    for &seg in rest {
        expr = append_segment_step(expr, seg);
    }
    expr
}

fn emit_segment_chain(base_expr: &str, segments: &[&str]) -> String {
    let Some((&first, tail)) = segments.split_first() else {
        return format!("Some({base_expr})");
    };
    let mut expr = if first == "length" {
        format!("aot::field_or_length({base_expr})")
    } else {
        format!("aot::field({base_expr}, {})", rust_str_lit(first))
    };
    for &seg in tail {
        expr = append_segment_step(expr, seg);
    }
    expr
}

fn append_segment_step(prev: String, seg: &str) -> String {
    if seg == "length" {
        format!("({prev}).and_then(aot::field_or_length)")
    } else {
        format!(
            "({prev}).and_then(|__s| aot::field(__s, {}))",
            rust_str_lit(seg)
        )
    }
}

/// Output shape of a compiled condition expression.
pub(crate) enum CompiledCondition {
    /// Pure infallible `bool` expression (zero `Result`, zero `Option`).
    PureBool(String),
    /// Fallible expression producing `aot::Result<bool>`.
    FallibleBool(String),
}

#[cold]
#[inline(never)]
fn format_condition_for_diag(condition: &ConditionExpr) -> String {
    use std::fmt::Write as _;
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
fn format_condition_diag_suffix(condition: &ConditionExpr, owner_id: &str) -> String {
    let expr = format_condition_for_diag(condition);
    if owner_id.is_empty() {
        format!(" (`{expr}`)")
    } else {
        format!(" in `{owner_id}` (`{expr}`)")
    }
}

/// Compile a `ConditionExpr` AST iteratively into a native Rust boolean expression.
///
/// Enforces the exact same validation limits (`<= 5` logical ops, no mixed `AND`/`OR`),
/// short-circuiting, truthiness, missing-operand propagation through `Not`/`Compound`,
/// and numeric coercion rules as `webui-expressions`.
pub(crate) fn emit_condition_expr(
    condition: &ConditionExpr,
    scope: &LexicalScope<'_>,
) -> CompiledCondition {
    let stats = inspect_condition(condition);

    if stats.logical_op_count > 5 {
        let suffix = format_condition_diag_suffix(condition, scope.owner_id);
        let msg = format!(
            "Too many logical operators: Maximum of 5 allowed, found {}{suffix}",
            stats.logical_op_count
        );
        return CompiledCondition::FallibleBool(format!(
            "Err::<bool, aot::HandlerError>(aot::eval_error({}))?",
            rust_str_lit(&msg)
        ));
    }
    if stats.has_mixed_ops {
        let suffix = format_condition_diag_suffix(condition, scope.owner_id);
        let msg = format!("Mixed logical operators: Cannot mix AND and OR operators{suffix}");
        return CompiledCondition::FallibleBool(format!(
            "Err::<bool, aot::HandlerError>(aot::eval_error({}))?",
            rust_str_lit(&msg)
        ));
    }
    if stats.has_invalid_structure {
        let suffix = format_condition_diag_suffix(condition, scope.owner_id);
        let msg = format!("Evaluation error: Invalid condition expression{suffix}");
        return CompiledCondition::FallibleBool(format!(
            "Err::<bool, aot::HandlerError>(aot::eval_error({}))?",
            rust_str_lit(&msg)
        ));
    }

    // Fast path: identifier-only trees (no Predicate) never produce MissingValue or TypeError!
    if !stats.has_predicates {
        let expr = compile_pure_bool_iterative(condition, scope);
        return CompiledCondition::PureBool(expr);
    }

    // Predicate-bearing trees: use Option<bool> (None = MissingValue) when only == / !=,
    // or Result<Option<bool>> when ordered numeric comparisons are present.
    if !stats.has_fallible_predicates {
        let opt_expr = compile_opt_bool_iterative(condition, scope);
        return CompiledCondition::PureBool(format!("({opt_expr}).unwrap_or(false)"));
    }

    let res_opt_expr = compile_res_opt_bool_iterative(condition, scope);
    CompiledCondition::FallibleBool(format!("({res_opt_expr})?.unwrap_or(false)"))
}

struct ConditionStats {
    logical_op_count: usize,
    has_mixed_ops: bool,
    has_predicates: bool,
    has_fallible_predicates: bool,
    has_invalid_structure: bool,
}

fn inspect_condition(root: &ConditionExpr) -> ConditionStats {
    let mut stats = ConditionStats {
        logical_op_count: 0,
        has_mixed_ops: false,
        has_predicates: false,
        has_fallible_predicates: false,
        has_invalid_structure: false,
    };
    let mut last_op: Option<i32> = None;
    let mut stack = vec![root];

    while let Some(cond) = stack.pop() {
        match &cond.expr {
            Some(condition_expr::Expr::Identifier(_)) => {}
            Some(condition_expr::Expr::Predicate(pred)) => {
                stats.has_predicates = true;
                match ComparisonOperator::try_from(pred.operator) {
                    Ok(ComparisonOperator::Equal | ComparisonOperator::NotEqual) => {
                        match PredicateOperand::classify(&pred.right) {
                            PredicateOperand::Float(f) if !f.is_finite() => {
                                stats.has_fallible_predicates = true;
                            }
                            PredicateOperand::Invalid => {
                                stats.has_fallible_predicates = true;
                            }
                            _ => {}
                        }
                    }
                    Ok(
                        ComparisonOperator::GreaterThan
                        | ComparisonOperator::LessThan
                        | ComparisonOperator::GreaterThanOrEqual
                        | ComparisonOperator::LessThanOrEqual,
                    ) => {
                        stats.has_fallible_predicates = true;
                    }
                    _ => {
                        stats.has_fallible_predicates = true;
                    }
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    stack.push(inner);
                } else {
                    stats.has_invalid_structure = true;
                }
            }
            Some(condition_expr::Expr::Compound(c)) => {
                stats.logical_op_count += 1;
                if let Some(prev) = last_op {
                    if prev != c.op {
                        stats.has_mixed_ops = true;
                    }
                } else {
                    last_op = Some(c.op);
                }
                if !matches!(
                    LogicalOperator::try_from(c.op),
                    Ok(LogicalOperator::And | LogicalOperator::Or)
                ) {
                    stats.has_invalid_structure = true;
                }
                if let Some(r) = c.right.as_deref() {
                    stack.push(r);
                } else {
                    stats.has_invalid_structure = true;
                }
                if let Some(l) = c.left.as_deref() {
                    stack.push(l);
                } else {
                    stats.has_invalid_structure = true;
                }
            }
            None => {
                stats.has_invalid_structure = true;
            }
        }
    }
    stats
}

enum PostOrder<'a> {
    Visit(&'a ConditionExpr),
    Not,
    Compound(LogicalOperator),
}

fn compile_pure_bool_iterative(root: &ConditionExpr, scope: &LexicalScope<'_>) -> String {
    let mut work = vec![PostOrder::Visit(root)];
    let mut vals: Vec<String> = Vec::new();

    while let Some(step) = work.pop() {
        match step {
            PostOrder::Visit(cond) => match &cond.expr {
                Some(condition_expr::Expr::Identifier(id)) => {
                    if id.value == "true" {
                        vals.push("true".to_owned());
                    } else if id.value == "false" {
                        vals.push("false".to_owned());
                    } else {
                        let path = emit_path_expr(&id.value, scope);
                        vals.push(format!("({path}).is_some_and(aot::StateRef::is_truthy)"));
                    }
                }
                Some(condition_expr::Expr::Not(n)) => {
                    if let Some(inner) = n.condition.as_deref() {
                        work.push(PostOrder::Not);
                        work.push(PostOrder::Visit(inner));
                    }
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    let op = LogicalOperator::try_from(c.op).unwrap_or(LogicalOperator::And);
                    if let (Some(l), Some(r)) = (c.left.as_deref(), c.right.as_deref()) {
                        work.push(PostOrder::Compound(op));
                        work.push(PostOrder::Visit(r));
                        work.push(PostOrder::Visit(l));
                    }
                }
                _ => vals.push("false".to_owned()),
            },
            PostOrder::Not => {
                if let Some(inner) = vals.pop() {
                    vals.push(format!("(!({inner}))"));
                }
            }
            PostOrder::Compound(op) => {
                if let (Some(r), Some(l)) = (vals.pop(), vals.pop()) {
                    let sym = match op {
                        LogicalOperator::And => "&&",
                        _ => "||",
                    };
                    vals.push(format!("(({l}) {sym} ({r}))"));
                }
            }
        }
    }

    vals.pop().unwrap_or_else(|| "false".to_owned())
}

fn compile_opt_bool_iterative(root: &ConditionExpr, scope: &LexicalScope<'_>) -> String {
    let mut work = vec![PostOrder::Visit(root)];
    let mut vals: Vec<String> = Vec::new();

    while let Some(step) = work.pop() {
        match step {
            PostOrder::Visit(cond) => match &cond.expr {
                Some(condition_expr::Expr::Identifier(id)) => {
                    if id.value == "true" {
                        vals.push("Some(true)".to_owned());
                    } else if id.value == "false" {
                        vals.push("Some(false)".to_owned());
                    } else {
                        let path = emit_path_expr(&id.value, scope);
                        vals.push(format!(
                            "Some(({path}).is_some_and(aot::StateRef::is_truthy))"
                        ));
                    }
                }
                Some(condition_expr::Expr::Predicate(pred)) => {
                    vals.push(emit_eq_predicate_opt(pred, scope));
                }
                Some(condition_expr::Expr::Not(n)) => {
                    if let Some(inner) = n.condition.as_deref() {
                        work.push(PostOrder::Not);
                        work.push(PostOrder::Visit(inner));
                    }
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    let op = LogicalOperator::try_from(c.op).unwrap_or(LogicalOperator::And);
                    if let (Some(l), Some(r)) = (c.left.as_deref(), c.right.as_deref()) {
                        work.push(PostOrder::Compound(op));
                        work.push(PostOrder::Visit(r));
                        work.push(PostOrder::Visit(l));
                    }
                }
                None => vals.push("None".to_owned()),
            },
            PostOrder::Not => {
                if let Some(inner) = vals.pop() {
                    vals.push(format!("({inner}).map(|__b| !__b)"));
                }
            }
            PostOrder::Compound(op) => {
                if let (Some(r), Some(l)) = (vals.pop(), vals.pop()) {
                    match op {
                        LogicalOperator::And => {
                            vals.push(format!(
                                "match {l} {{ Some(false) => Some(false), Some(true) => {r}, None => None }}"
                            ));
                        }
                        _ => {
                            vals.push(format!(
                                "match {l} {{ Some(true) => Some(true), Some(false) => {r}, None => None }}"
                            ));
                        }
                    }
                }
            }
        }
    }

    vals.pop().unwrap_or_else(|| "None".to_owned())
}

fn compile_res_opt_bool_iterative(root: &ConditionExpr, scope: &LexicalScope<'_>) -> String {
    let mut work = vec![PostOrder::Visit(root)];
    let mut vals: Vec<String> = Vec::new();

    while let Some(step) = work.pop() {
        match step {
            PostOrder::Visit(cond) => match &cond.expr {
                Some(condition_expr::Expr::Identifier(id)) => {
                    if id.value == "true" {
                        vals.push("Ok::<Option<bool>, aot::HandlerError>(Some(true))".to_owned());
                    } else if id.value == "false" {
                        vals.push("Ok::<Option<bool>, aot::HandlerError>(Some(false))".to_owned());
                    } else {
                        let path = emit_path_expr(&id.value, scope);
                        vals.push(format!(
                            "Ok::<Option<bool>, aot::HandlerError>(Some(({path}).is_some_and(aot::StateRef::is_truthy)))"
                        ));
                    }
                }
                Some(condition_expr::Expr::Predicate(pred)) => {
                    vals.push(emit_predicate_res_opt(pred, scope));
                }
                Some(condition_expr::Expr::Not(n)) => {
                    if let Some(inner) = n.condition.as_deref() {
                        work.push(PostOrder::Not);
                        work.push(PostOrder::Visit(inner));
                    }
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    let op = LogicalOperator::try_from(c.op).unwrap_or(LogicalOperator::And);
                    if let (Some(l), Some(r)) = (c.left.as_deref(), c.right.as_deref()) {
                        work.push(PostOrder::Compound(op));
                        work.push(PostOrder::Visit(r));
                        work.push(PostOrder::Visit(l));
                    }
                }
                None => vals.push(
                    "Err::<Option<bool>, aot::HandlerError>(aot::eval_error(\"Empty condition expression\"))"
                        .to_owned(),
                ),
            },
            PostOrder::Not => {
                if let Some(inner) = vals.pop() {
                    vals.push(format!("({inner}).map(|__o| __o.map(|__b| !__b))"));
                }
            }
            PostOrder::Compound(op) => {
                if let (Some(r), Some(l)) = (vals.pop(), vals.pop()) {
                    match op {
                        LogicalOperator::And => {
                            vals.push(format!(
                                "match {l}? {{ Some(false) => Ok::<Option<bool>, aot::HandlerError>(Some(false)), Some(true) => {r}, None => Ok(None) }}"
                            ));
                        }
                        _ => {
                            vals.push(format!(
                                "match {l}? {{ Some(true) => Ok::<Option<bool>, aot::HandlerError>(Some(true)), Some(false) => {r}, None => Ok(None) }}"
                            ));
                        }
                    }
                }
            }
        }
    }

    vals.pop()
        .unwrap_or_else(|| "Ok::<Option<bool>, aot::HandlerError>(None)".to_owned())
}

fn emit_eq_predicate_opt(pred: &Predicate, scope: &LexicalScope<'_>) -> String {
    let left_expr = emit_path_expr(&pred.left, scope);
    let is_ne = ComparisonOperator::try_from(pred.operator) == Ok(ComparisonOperator::NotEqual);
    let neg = if is_ne { "!" } else { "" };

    match PredicateOperand::classify(&pred.right) {
        PredicateOperand::String(s) => format!(
            "({left_expr}).map(|__l| {neg}aot::eq_str(__l, {}))",
            rust_str_lit(s)
        ),
        PredicateOperand::Bool(b) => {
            format!("({left_expr}).map(|__l| {neg}aot::eq_bool(__l, {b}))")
        }
        PredicateOperand::Integer(n) => {
            format!("({left_expr}).map(|__l| {neg}aot::eq_i64(__l, {n}_i64))")
        }
        PredicateOperand::Uint(n) => {
            format!("({left_expr}).map(|__l| {neg}aot::eq_u64(__l, {n}_u64))")
        }
        PredicateOperand::Float(f) => {
            format!("({left_expr}).map(|__l| {neg}aot::eq_f64(__l, {f:?}_f64))")
        }
        PredicateOperand::Path(right_path) => {
            let right_expr = emit_path_expr(right_path, scope);
            format!(
                "match ({left_expr}) {{ Some(__l) => ({right_expr}).map(|__r| {neg}aot::eq_values(__l, __r)), None => None }}"
            )
        }
        PredicateOperand::Invalid => "None".to_owned(),
    }
}

fn emit_predicate_res_opt(pred: &Predicate, scope: &LexicalScope<'_>) -> String {
    let op = match ComparisonOperator::try_from(pred.operator) {
        Ok(op) => op,
        Err(_) => {
            let msg = format!(
                "Evaluation error: Invalid comparison operator: {}",
                pred.operator
            );
            return format!(
                "Err::<Option<bool>, aot::HandlerError>(aot::eval_error({}))",
                rust_str_lit(&msg)
            );
        }
    };

    if matches!(op, ComparisonOperator::Equal | ComparisonOperator::NotEqual) {
        match PredicateOperand::classify(&pred.right) {
            PredicateOperand::Float(f) if !f.is_finite() => {
                let left_expr = emit_path_expr(&pred.left, scope);
                let msg = format!("Type error: Cannot convert {} to JSON number", pred.right);
                return format!(
                    "match ({left_expr}) {{ Some(_) => Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})), None => Ok(None) }}",
                    rust_str_lit(&msg)
                );
            }
            PredicateOperand::Invalid => {
                let left_expr = emit_path_expr(&pred.left, scope);
                let msg = format!("Type error: Invalid literal: {}", pred.right);
                return format!(
                    "match ({left_expr}) {{ Some(_) => Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})), None => Ok(None) }}",
                    rust_str_lit(&msg)
                );
            }
            _ => {}
        }
        let opt = emit_eq_predicate_opt(pred, scope);
        return format!("Ok::<Option<bool>, aot::HandlerError>({opt})");
    }

    let op_token = match op {
        ComparisonOperator::GreaterThan => "aot::OrderedOp::Gt",
        ComparisonOperator::LessThan => "aot::OrderedOp::Lt",
        ComparisonOperator::GreaterThanOrEqual => "aot::OrderedOp::Ge",
        ComparisonOperator::LessThanOrEqual => "aot::OrderedOp::Le",
        _ => {
            return "Err::<Option<bool>, aot::HandlerError>(aot::eval_error(\"Unspecified comparison operator\"))".to_owned();
        }
    };

    let left_expr = emit_path_expr(&pred.left, scope);
    match PredicateOperand::classify(&pred.right) {
        PredicateOperand::Integer(n) => {
            format!(
                "match ({left_expr}) {{ Some(__l) => aot::cmp_ordered_i64(__l, {n}_i64, {op_token}).map(Some), None => Ok(None) }}"
            )
        }
        PredicateOperand::Uint(n) => {
            let rf = n as f64;
            format!(
                "match ({left_expr}) {{ Some(__l) => aot::cmp_ordered_f64(__l, {rf:?}_f64, {op_token}).map(Some), None => Ok(None) }}"
            )
        }
        PredicateOperand::Float(f) => {
            if !f.is_finite() {
                let msg = format!("Type error: Cannot convert {} to JSON number", pred.right);
                return format!(
                    "match ({left_expr}) {{ Some(_) => Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})), None => Ok(None) }}",
                    rust_str_lit(&msg)
                );
            }
            format!(
                "match ({left_expr}) {{ Some(__l) => aot::cmp_ordered_f64(__l, {f:?}_f64, {op_token}).map(Some), None => Ok(None) }}"
            )
        }
        PredicateOperand::Bool(b) => {
            let rf = if b { 1.0_f64 } else { 0.0_f64 };
            format!(
                "match ({left_expr}) {{ Some(__l) => aot::cmp_ordered_f64(__l, {rf:?}_f64, {op_token}).map(Some), None => Ok(None) }}"
            )
        }
        PredicateOperand::String(s) => {
            let lit = rust_str_lit(s);
            format!(
                "match ({left_expr}) {{ Some(__l) => aot::cmp_ordered(__l, aot::StateRef::str({lit}), {op_token}).map(Some), None => Ok(None) }}"
            )
        }
        PredicateOperand::Path(right_path) => {
            let right_expr = emit_path_expr(right_path, scope);
            format!(
                "match ({left_expr}) {{ Some(__l) => match ({right_expr}) {{ Some(__r) => aot::cmp_ordered(__l, __r, {op_token}).map(Some), None => Ok(None) }}, None => Ok(None) }}"
            )
        }
        PredicateOperand::Invalid => {
            let msg = format!("Type error: Invalid literal: {}", pred.right);
            format!(
                "match ({left_expr}) {{ Some(_) => Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})), None => Ok(None) }}",
                rust_str_lit(&msg)
            )
        }
    }
}
