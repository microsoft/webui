// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Opt-in monomorphic typed-state Rust code emitter (`Codegen::with_typed_entry`).
//!
//! Generates concrete `render_typed*` functions accepting `&YourState` directly
//! (for structs deriving `#[derive(WebUIState)]`). Resolves fields via compile-time
//! `TypedField<KEY_HASH>` autoref dispatch with zero `StateRef` boxing, zero
//! `&dyn StateObject` / `&dyn StateSeq` vtable calls, and compile-time dead-code
//! elimination for undeclared fields (`TypedAbsent`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use webui_handler::aot_runtime::codegen;
use webui_handler::aot_runtime::typed::field_key_hash;
use webui_protocol::i18n::{MessageUse, MessageValue};
use webui_protocol::web_ui_fragment::Fragment;
use webui_protocol::{
    condition_expr, ComparisonOperator, ConditionExpr, CssStrategy, LogicalOperator, Predicate,
    PredicateOperand, WebUIFragment, WebUIFragmentAttribute, WebUIFragmentComponent,
    WebUIFragmentFor, WebUIFragmentIf, WebUIProtocol,
};

use crate::analyze::{
    estimate_loop_iter_capacity, rust_str_lit, structural_signal, AnalyzedProtocol,
};
use crate::emit_body::{emit_route_fragment_with, spaces, LiteralBuffer, RouteEmitCtx};
use crate::emit_bootstrap::{
    emit_body_end_hook, emit_body_start_hook, emit_document_static_closure, emit_head_end_hook,
    emit_shadow_styles_hook, BootstrapCtx,
};
use crate::CodegenPlugin;

const MAX_TYPED_INLINE_DEPTH: usize = 4;

/// Configuration for one opt-in typed entry renderer.
#[derive(Clone, Debug)]
pub(crate) struct TypedEntrySpec {
    pub(crate) entry_id: String,
    pub(crate) rust_type: String,
}

/// Emit monomorphic typed entry renderers and the `RenderState` dispatch trait
/// backing the default `render*()` API when `with_state_type` / `with_typed_entry`
/// is configured.
pub(crate) fn emit_typed_entries(
    out: &mut String,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
    plugin: CodegenPlugin,
    specs: &[TypedEntrySpec],
) {
    if specs.is_empty() {
        return;
    }
    let buffered_style_default = plugin == CodegenPlugin::WebUI;
    let mut by_type: BTreeMap<&str, Vec<(&str, usize)>> = BTreeMap::new();

    for spec in specs {
        let Some(&slot) = analyzed.fragment_slots.get(&spec.entry_id) else {
            continue;
        };
        by_type
            .entry(spec.rust_type.as_str())
            .or_default()
            .push((spec.entry_id.as_str(), slot));
        let rust_ty = &spec.rust_type;
        let entry_lit = rust_str_lit(&spec.entry_id);

        let _ = writeln!(
            out,
            "#[allow(dead_code, unused_variables, unused_mut, unused_parens, unused_imports)]"
        );
        let _ = writeln!(
            out,
            "fn render_typed_entry_{slot}<W: aot::ResponseWriter + ?Sized>(__root: &{rust_ty}, out: &mut W, ctx: &mut RenderCtx<'_, '_>) -> aot::AotResult<()> {{"
        );
        let _ = writeln!(
            out,
            "    use aot::typed::{{TypedAbsentFallback as _, TypedFieldFallback as _, TypedFieldLookup as _, TypedIntoPropValue as _, TypedIterLookup as _, TypedLengthFallback as _, TypedLengthLookup as _, TypedPresentKeep as _, TypedStateFieldFallback as _, TypedStateIterFallback as _, TypedStateLengthFallback as _, TypedValueFast as _, TypedValueStateFallback as _}};"
        );

        let owns_css = codegen::component_owns_css_tree(&spec.entry_id, protocol);
        let has_head_end = analyzed.entry_has_head_end.contains(&spec.entry_id);
        let doctype_split = analyzed
            .entry_doctype_splits
            .get(&spec.entry_id)
            .copied()
            .flatten();
        let track_shadow = owns_css && (analyzed.has_routes || analyzed.has_lazy);

        if track_shadow {
            let _ = writeln!(
                out,
                "    ctx.shadow_roots.push(ShadowRootFrame {{ root: {entry_lit}, static_emitted: false, routed: Vec::new() }});"
            );
        }

        let start_index = if let Some(split) = doctype_split {
            if let Some(Fragment::Raw(raw)) = protocol
                .fragments
                .get(&spec.entry_id)
                .and_then(|l| l.fragments.first())
                .and_then(|f| f.fragment.as_ref())
            {
                let _ = writeln!(
                    out,
                    "    out.write({})?;",
                    rust_str_lit(&raw.value[..split])
                );
                emit_document_static_closure(out, "    ", &spec.entry_id, analyzed, plugin);
                if analyzed.has_routes {
                    let _ = writeln!(
                        out,
                        "    emit_active_route_and_shadow_styles(out, ctx, {entry_lit}, false)?;"
                    );
                }
                let _ = writeln!(
                    out,
                    "    out.write({})?;",
                    rust_str_lit(&raw.value[split..])
                );
                1
            } else {
                0
            }
        } else {
            if !owns_css && !has_head_end && analyzed.has_style_closures {
                if !analyzed.style_closures.contains_key(&spec.entry_id) {
                    let _ = writeln!(
                        out,
                        "    return Err(aot::missing_style_closure_root({entry_lit}).into());"
                    );
                    let _ = writeln!(out, "}}\n");
                    continue;
                }
                emit_document_static_closure(out, "    ", &spec.entry_id, analyzed, plugin);
                if analyzed.has_routes {
                    let _ = writeln!(
                        out,
                        "    emit_active_route_and_shadow_styles(out, ctx, {entry_lit}, false)?;"
                    );
                }
            }
            0
        };

        let mut emitter = TypedBodyEmitter::new(out, protocol, analyzed, plugin, &spec.entry_id);
        emitter.emit_slice(&spec.entry_id, start_index, 4, TypedScope::default());

        if track_shadow {
            let _ = writeln!(out, "    ctx.shadow_roots.pop();");
        }
        let _ = writeln!(out, "    Ok(())");
        let _ = writeln!(out, "}}\n");
    }

    // Emit the unified `RenderState` dispatch trait so the default `render*()`
    // functions hit the zero-vtable monomorphic typed path for configured
    // structs while continuing to accept `JsonTape` and `serde_json::Value`.
    let _ = writeln!(
        out,
        "/// State accepted by the default [`render`] family (monomorphic typed structs + built-in JSON/tape sources)."
    );
    let _ = writeln!(out, "#[allow(dead_code)]");
    let _ = writeln!(out, "pub trait RenderState {{");
    let _ = writeln!(
        out,
        "    fn render_into<W: aot::ResponseWriter + ?Sized>(&self, options: &aot::RenderOptions<'_>, writer: &mut W) -> aot::Result<()>;"
    );
    let _ = writeln!(out, "}}\n");

    for (rust_ty, entries) in &by_type {
        let _ = writeln!(out, "impl RenderState for {rust_ty} {{");
        let _ = writeln!(out, "    #[inline]");
        let _ = writeln!(
            out,
            "    fn render_into<W: aot::ResponseWriter + ?Sized>(&self, options: &aot::RenderOptions<'_>, writer: &mut W) -> aot::Result<()> {{"
        );
        let _ = writeln!(out, "        match options.entry_id {{");
        for &(entry_id, slot) in entries {
            let entry_lit = rust_str_lit(entry_id);
            let _ = writeln!(out, "            {entry_lit} => {{");
            let _ = writeln!(
                out,
                "                let mut ctx = RenderCtx::new(aot::StateSource::as_state_ref(self), options, {buffered_style_default})?;"
            );
            let _ = writeln!(
                out,
                "                if let Err(err) = render_typed_entry_{slot}(self, writer, &mut ctx) {{ return Err(*err); }}"
            );
            let _ = writeln!(out, "                writer.end()");
            let _ = writeln!(out, "            }}");
        }
        let _ = writeln!(
            out,
            "            _ => render_state_source(self, options, writer),"
        );
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}\n");
    }

    for (ty_expr, builtin_paths) in [
        (
            "aot::JsonValue",
            &["serde_json::Value", "aot::JsonValue"] as &[&str],
        ),
        (
            "aot::JsonTape<'_>",
            &[
                "webui_state::JsonTape",
                "webui_handler::JsonTape",
                "webui::JsonTape",
                "aot::JsonTape",
            ],
        ),
        (
            "aot::OwnedJsonTape",
            &[
                "webui_state::OwnedJsonTape",
                "webui_handler::OwnedJsonTape",
                "webui::OwnedJsonTape",
                "aot::OwnedJsonTape",
            ],
        ),
    ] {
        let already_bound = by_type.keys().any(|t| {
            let trimmed = t.strip_prefix("::").unwrap_or(t);
            builtin_paths.contains(&trimmed)
        });
        if already_bound {
            continue;
        }
        let _ = writeln!(out, "impl RenderState for {ty_expr} {{");
        let _ = writeln!(out, "    #[inline]");
        let _ = writeln!(
            out,
            "    fn render_into<W: aot::ResponseWriter + ?Sized>(&self, options: &aot::RenderOptions<'_>, writer: &mut W) -> aot::Result<()> {{"
        );
        let _ = writeln!(out, "        render_state_source(self, options, writer)");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}\n");
    }

    for wrapper in [
        "&T",
        "&mut T",
        "Box<T>",
        "std::sync::Arc<T>",
        "std::rc::Rc<T>",
    ] {
        let _ = writeln!(
            out,
            "impl<T: RenderState + ?Sized> RenderState for {wrapper} {{"
        );
        let _ = writeln!(out, "    #[inline]");
        let _ = writeln!(
            out,
            "    fn render_into<W: aot::ResponseWriter + ?Sized>(&self, options: &aot::RenderOptions<'_>, writer: &mut W) -> aot::Result<()> {{"
        );
        let _ = writeln!(out, "        (**self).render_into(options, writer)");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}\n");
    }
}

#[derive(Clone, Debug, Default)]
struct TypedScope {
    /// Active `<for>` loop bindings `(item_name, rust_var_ident)`.
    loops: Vec<(String, String)>,
    /// Active inlined component prop bindings `prop_name -> rust_expr`.
    inline_props: HashMap<String, String>,
}

impl TypedScope {
    fn find_loop(&self, name: &str) -> Option<&str> {
        self.loops
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn emit_typed_field_chain(base_expr: &str, segments: &[&str]) -> String {
    let mut expr = base_expr.to_owned();
    for &seg in segments {
        let seg_lit = rust_str_lit(seg);
        let h = field_key_hash(seg);
        if seg == "length" {
            expr = format!(
                "{{ let __tlp = {expr}; aot::typed::PresentProbe((&aot::typed::FieldProbe::<_, {h}_u64>(__tlp)).webui_typed_field(\"length\")).webui_or_fallback(|| (&aot::typed::LengthProbe(__tlp)).webui_typed_length()) }}"
            );
        } else {
            expr = format!(
                "(&aot::typed::FieldProbe::<_, {h}_u64>({expr})).webui_typed_field({seg_lit})"
            );
        }
    }
    expr
}

fn emit_typed_path_expr(path: &str, scope: &TypedScope) -> String {
    let mut parts = path.split('.');
    let Some(first) = parts.next() else {
        return "aot::typed::TypedAbsent".to_owned();
    };
    let rest: Vec<&str> = parts.collect();
    if let Some(loop_var) = scope.find_loop(first) {
        let primary = emit_typed_field_chain(loop_var, &rest);
        if rest.is_empty() {
            return primary;
        }
        let h_first = field_key_hash(first);
        let first_lit = rust_str_lit(first);
        let root_base = format!(
            "(&aot::typed::FieldProbe::<_, {h_first}_u64>(__root)).webui_typed_field({first_lit})"
        );
        let fallback = emit_typed_field_chain(&root_base, &rest);
        return format!("aot::typed::PresentProbe({primary}).webui_or_fallback(|| {fallback})");
    }
    if let Some(prop_expr) = scope.inline_props.get(first) {
        if rest.is_empty() {
            return prop_expr.clone();
        }
        let from_prop = emit_typed_field_chain("__tp_base", &rest);
        let h_first = field_key_hash(first);
        let first_lit = rust_str_lit(first);
        let root_base = format!(
            "(&aot::typed::FieldProbe::<_, {h_first}_u64>(__root)).webui_typed_field({first_lit})"
        );
        let from_root = emit_typed_field_chain(&root_base, &rest);
        return format!(
            "{{ let __tp_base = {prop_expr}; if aot::typed::TypedPresence::is_typed_present(&__tp_base) {{ aot::typed::TypedMaybe::Present(aot::typed::PresentProbe({from_prop}).webui_or_fallback(|| {from_root})) }} else {{ aot::typed::TypedMaybe::Absent }} }}"
        );
    }
    let first_lit = rust_str_lit(first);
    let h = field_key_hash(first);
    let first_expr = if first == "length" {
        format!(
            "aot::typed::PresentProbe((&aot::typed::FieldProbe::<_, {h}_u64>(__root)).webui_typed_field(\"length\")).webui_or_fallback(|| (&aot::typed::LengthProbe(__root)).webui_typed_length())"
        )
    } else {
        format!("(&aot::typed::FieldProbe::<_, {h}_u64>(__root)).webui_typed_field({first_lit})")
    };
    emit_typed_field_chain(&first_expr, &rest)
}

enum TypedCond {
    Pure(String),
    Fallible(String),
}

fn emit_typed_condition(cond: &ConditionExpr, scope: &TypedScope) -> TypedCond {
    // Iterative post-order compilation for typed conditions.
    enum Step<'a> {
        Visit(&'a ConditionExpr),
        Not,
        Compound(LogicalOperator),
    }
    let mut has_fallible = false;
    let mut op_count = 0usize;
    let mut last_op: Option<i32> = None;
    let mut mixed = false;
    let mut scan = vec![cond];
    while let Some(node) = scan.pop() {
        match &node.expr {
            Some(condition_expr::Expr::Predicate(p)) => {
                match ComparisonOperator::try_from(p.operator) {
                    Ok(ComparisonOperator::Equal | ComparisonOperator::NotEqual) => {
                        if matches!(
                            PredicateOperand::classify(&p.right),
                            PredicateOperand::Invalid
                        ) || matches!(PredicateOperand::classify(&p.right), PredicateOperand::Float(f) if !f.is_finite())
                        {
                            has_fallible = true;
                        }
                    }
                    _ => {
                        has_fallible = true;
                    }
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    scan.push(inner);
                }
            }
            Some(condition_expr::Expr::Compound(c)) => {
                op_count += 1;
                if let Some(prev) = last_op {
                    if prev != c.op {
                        mixed = true;
                    }
                } else {
                    last_op = Some(c.op);
                }
                if let Some(r) = c.right.as_deref() {
                    scan.push(r);
                }
                if let Some(l) = c.left.as_deref() {
                    scan.push(l);
                }
            }
            _ => {}
        }
    }
    if op_count > 5 {
        return TypedCond::Fallible(format!(
            "Err::<bool, aot::HandlerError>(aot::eval_error(\"Too many logical operators: Maximum of 5 allowed, found {op_count}\"))?"
        ));
    }
    if mixed {
        return TypedCond::Fallible(
            "Err::<bool, aot::HandlerError>(aot::eval_error(\"Mixed logical operators: Cannot mix AND and OR operators\"))?".to_owned(),
        );
    }

    let mut work = vec![Step::Visit(cond)];
    let mut vals: Vec<String> = Vec::new();
    while let Some(step) = work.pop() {
        match step {
            Step::Visit(node) => match &node.expr {
                Some(condition_expr::Expr::Identifier(id)) => {
                    let b = if id.value == "true" {
                        "true".to_owned()
                    } else if id.value == "false" {
                        "false".to_owned()
                    } else {
                        format!(
                            "aot::typed::ValueProbe({}).webui_is_truthy()",
                            emit_typed_path_expr(&id.value, scope)
                        )
                    };
                    if has_fallible {
                        vals.push(format!("Ok::<Option<bool>, aot::HandlerError>(Some({b}))"));
                    } else {
                        vals.push(format!("Some({b})"));
                    }
                }
                Some(condition_expr::Expr::Predicate(pred)) => {
                    vals.push(emit_typed_predicate(pred, scope, has_fallible));
                }
                Some(condition_expr::Expr::Not(n)) => {
                    if let Some(inner) = n.condition.as_deref() {
                        work.push(Step::Not);
                        work.push(Step::Visit(inner));
                    }
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    let op = LogicalOperator::try_from(c.op).unwrap_or(LogicalOperator::And);
                    if let (Some(l), Some(r)) = (c.left.as_deref(), c.right.as_deref()) {
                        work.push(Step::Compound(op));
                        work.push(Step::Visit(r));
                        work.push(Step::Visit(l));
                    }
                }
                None => {
                    if has_fallible {
                        vals.push("Ok::<Option<bool>, aot::HandlerError>(None)".to_owned());
                    } else {
                        vals.push("None".to_owned());
                    }
                }
            },
            Step::Not => {
                if let Some(inner) = vals.pop() {
                    if has_fallible {
                        vals.push(format!("({inner}).map(|__o| __o.map(|__b| !__b))"));
                    } else {
                        vals.push(format!("({inner}).map(|__b| !__b)"));
                    }
                }
            }
            Step::Compound(op) => {
                if let (Some(r), Some(l)) = (vals.pop(), vals.pop()) {
                    if has_fallible {
                        match op {
                            LogicalOperator::And => vals.push(format!(
                                "match {l}? {{ Some(false) => Ok::<Option<bool>, aot::HandlerError>(Some(false)), Some(true) => {r}, None => Ok(None) }}"
                            )),
                            _ => vals.push(format!(
                                "match {l}? {{ Some(true) => Ok::<Option<bool>, aot::HandlerError>(Some(true)), Some(false) => {r}, None => Ok(None) }}"
                            )),
                        }
                    } else {
                        match op {
                            LogicalOperator::And => vals.push(format!(
                                "match {l} {{ Some(false) => Some(false), Some(true) => {r}, None => None }}"
                            )),
                            _ => vals.push(format!(
                                "match {l} {{ Some(true) => Some(true), Some(false) => {r}, None => None }}"
                            )),
                        }
                    }
                }
            }
        }
    }
    let expr = vals.pop().unwrap_or_else(|| "None".to_owned());
    if has_fallible {
        TypedCond::Fallible(format!("({expr})?.unwrap_or(false)"))
    } else {
        TypedCond::Pure(format!("({expr}).unwrap_or(false)"))
    }
}

fn emit_typed_predicate(pred: &Predicate, scope: &TypedScope, as_result: bool) -> String {
    let left = emit_typed_path_expr(&pred.left, scope);
    let op = ComparisonOperator::try_from(pred.operator).ok();
    if matches!(
        op,
        Some(ComparisonOperator::Equal | ComparisonOperator::NotEqual)
    ) {
        let is_ne = op == Some(ComparisonOperator::NotEqual);
        let neg = if is_ne { ".map(|__b| !__b)" } else { "" };
        match PredicateOperand::classify(&pred.right) {
            PredicateOperand::Float(f) if !f.is_finite() => {
                let msg = format!("Type error: Cannot convert {} to JSON number", pred.right);
                return format!(
                    "{{ let __tl = {left}; if aot::typed::TypedPresence::is_typed_present(&__tl) {{ Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})) }} else {{ Ok(None) }} }}",
                    rust_str_lit(&msg)
                );
            }
            PredicateOperand::Invalid => {
                let msg = format!("Type error: Invalid literal: {}", pred.right);
                return format!(
                    "{{ let __tl = {left}; if aot::typed::TypedPresence::is_typed_present(&__tl) {{ Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})) }} else {{ Ok(None) }} }}",
                    rust_str_lit(&msg)
                );
            }
            _ => {}
        }
        let opt = match PredicateOperand::classify(&pred.right) {
            PredicateOperand::String(s) => format!(
                "(aot::typed::ValueProbe({left}).webui_eq_str({})){neg}",
                rust_str_lit(s)
            ),
            PredicateOperand::Bool(b) => {
                format!("(aot::typed::ValueProbe({left}).webui_eq_bool({b})){neg}")
            }
            PredicateOperand::Integer(n) => {
                format!("(aot::typed::ValueProbe({left}).webui_eq_i64({n}_i64)){neg}")
            }
            PredicateOperand::Uint(n) => {
                format!("(aot::typed::ValueProbe({left}).webui_eq_u64({n}_u64)){neg}")
            }
            PredicateOperand::Float(f) => {
                format!("(aot::typed::ValueProbe({left}).webui_eq_f64({f:?}_f64)){neg}")
            }
            PredicateOperand::Path(rp) => {
                let right = emit_typed_path_expr(rp, scope);
                format!("(aot::typed::ValueProbe({left}).webui_with_state_ref(|__l| aot::typed::ValueProbe({right}).webui_with_state_ref(|__r| aot::typed::eq_opt_state_refs(__l, __r)))){neg}")
            }
            PredicateOperand::Invalid => unreachable!("handled above"),
        };
        return if as_result {
            format!("Ok::<Option<bool>, aot::HandlerError>({opt})")
        } else {
            opt
        };
    }

    let op_tok = match op {
        Some(ComparisonOperator::GreaterThan) => "aot::OrderedOp::Gt",
        Some(ComparisonOperator::LessThan) => "aot::OrderedOp::Lt",
        Some(ComparisonOperator::GreaterThanOrEqual) => "aot::OrderedOp::Ge",
        Some(ComparisonOperator::LessThanOrEqual) => "aot::OrderedOp::Le",
        _ => {
            return "Err::<Option<bool>, aot::HandlerError>(aot::eval_error(\"Invalid comparison operator\"))".to_owned();
        }
    };
    match PredicateOperand::classify(&pred.right) {
        PredicateOperand::Integer(n) => {
            format!("aot::typed::ValueProbe({left}).webui_cmp_ordered_i64({n}_i64, {op_tok})")
        }
        PredicateOperand::Uint(n) => {
            let rf = n as f64;
            format!("aot::typed::ValueProbe({left}).webui_cmp_ordered_f64({rf:?}_f64, {op_tok})")
        }
        PredicateOperand::Float(f) if f.is_finite() => {
            format!("aot::typed::ValueProbe({left}).webui_cmp_ordered_f64({f:?}_f64, {op_tok})")
        }
        PredicateOperand::Float(_) => {
            let msg = format!("Type error: Cannot convert {} to JSON number", pred.right);
            format!(
                "{{ let __tl = {left}; if aot::typed::TypedPresence::is_typed_present(&__tl) {{ Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})) }} else {{ Ok(None) }} }}",
                rust_str_lit(&msg)
            )
        }
        PredicateOperand::Bool(b) => {
            let n = i64::from(b);
            format!("aot::typed::ValueProbe({left}).webui_cmp_ordered_i64({n}_i64, {op_tok})")
        }
        PredicateOperand::String(s) => {
            let lit = rust_str_lit(s);
            format!("aot::typed::ValueProbe({left}).webui_with_state_ref(|__l| aot::typed::cmp_opt_state_refs(__l, Some(aot::StateRef::str({lit})), {op_tok}))")
        }
        PredicateOperand::Path(rp) => {
            let right = emit_typed_path_expr(rp, scope);
            format!("aot::typed::ValueProbe({left}).webui_with_state_ref(|__l| aot::typed::ValueProbe({right}).webui_with_state_ref(|__r| aot::typed::cmp_opt_state_refs(__l, __r, {op_tok})))")
        }
        PredicateOperand::Invalid => {
            let msg = format!("Type error: Invalid literal: {}", pred.right);
            format!(
                "{{ let __tl = {left}; if aot::typed::TypedPresence::is_typed_present(&__tl) {{ Err::<Option<bool>, aot::HandlerError>(aot::eval_error({})) }} else {{ Ok(None) }} }}",
                rust_str_lit(&msg)
            )
        }
    }
}

type TypedAttrStartMap = HashMap<usize, (String, bool, usize, bool)>;

struct TypedAttrGroup {
    comp_id: String,
    inline: bool,
    bindings: HashMap<String, String>,
    var_id: usize,
    has_props: bool,
}

struct TypedInlineCompChild<'a> {
    frag_id: &'a str,
    fragments: &'a [WebUIFragment],
    scope: TypedScope,
    restore_bss: Option<String>,
    pop_shadow: bool,
}

struct TypedBodyEmitter<'a, 'out> {
    out: &'out mut String,
    lit: LiteralBuffer,
    protocol: &'a WebUIProtocol,
    analyzed: &'a AnalyzedProtocol,
    plugin: CodegenPlugin,
    entry_id: &'a str,
    next_id: usize,
    inline_ops_used: usize,
    inline_bytes_used: usize,
}

impl<'a, 'out> TypedBodyEmitter<'a, 'out> {
    fn new(
        out: &'out mut String,
        protocol: &'a WebUIProtocol,
        analyzed: &'a AnalyzedProtocol,
        plugin: CodegenPlugin,
        entry_id: &'a str,
    ) -> Self {
        Self {
            out,
            lit: LiteralBuffer::new(),
            protocol,
            analyzed,
            plugin,
            entry_id,
            next_id: 0,
            inline_ops_used: 0,
            inline_bytes_used: 0,
        }
    }

    fn try_reserve_inline_budget(&mut self, comp_id: &str, inline_depth: usize) -> bool {
        const MAX_INLINE_OPS_PER_FN: usize = 256;
        const MAX_INLINE_BYTES_PER_FN: usize = 64 * 1024;
        if inline_depth >= MAX_TYPED_INLINE_DEPTH {
            return false;
        }
        let Some(&(ops, bytes)) = self.analyzed.inline_component_costs.get(comp_id) else {
            return false;
        };
        if self.inline_ops_used.saturating_add(ops) > MAX_INLINE_OPS_PER_FN
            || self.inline_bytes_used.saturating_add(bytes) > MAX_INLINE_BYTES_PER_FN
        {
            return false;
        }
        self.inline_ops_used += ops;
        self.inline_bytes_used += bytes;
        true
    }

    fn fresh_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn flush_lit(&mut self, ind: &str) {
        self.lit.flush(self.out, ind);
    }

    fn emit_typed_message(
        &mut self,
        ind: &str,
        msg: &MessageUse,
        scope: &TypedScope,
        target_buf: Option<&str>,
    ) {
        if msg.is_static() {
            if let Some(bv) = target_buf {
                let _ = writeln!(
                    self.out,
                    "{ind}ctx.locale_pack.append_raw({}u32, &[], &mut {bv})?;",
                    msg.slot
                );
            } else {
                let _ = writeln!(
                    self.out,
                    "{ind}ctx.locale_pack.write_escaped({}u32, &[], out)?;",
                    msg.slot
                );
            }
            return;
        }

        let path_args: Vec<(usize, &str)> = msg
            .args
            .iter()
            .enumerate()
            .filter_map(|(i, arg)| match &arg.value {
                MessageValue::Path(path) => Some((i, path.as_str())),
                MessageValue::Text(_) | MessageValue::Number(_) => None,
            })
            .collect();
        let arg_tokens: Vec<String> = msg
            .args
            .iter()
            .enumerate()
            .map(|(i, arg)| match &arg.value {
                MessageValue::Path(_) => format!("__ma_{i}"),
                MessageValue::Text(_) | MessageValue::Number(_) => "None".to_owned(),
            })
            .collect();

        let last_pos = path_args.len().saturating_sub(1);
        for (pos, &(arg_idx, path)) in path_args.iter().enumerate() {
            let expr = emit_typed_path_expr(path, scope);
            let ret = if pos == last_pos {
                " -> aot::AotResult<()>"
            } else {
                ""
            };
            let _ = writeln!(
                self.out,
                "{ind}aot::typed::ValueProbe({expr}).webui_with_state_ref(|__ma_{arg_idx}|{ret} {{"
            );
        }
        if let Some(bv) = target_buf {
            let _ = writeln!(
                self.out,
                "{ind}    ctx.locale_pack.append_raw({}u32, &[{}], &mut {bv})?;",
                msg.slot,
                arg_tokens.join(", ")
            );
        } else {
            let _ = writeln!(
                self.out,
                "{ind}    ctx.locale_pack.write_escaped({}u32, &[{}], out)?;",
                msg.slot,
                arg_tokens.join(", ")
            );
        }
        let _ = writeln!(self.out, "{ind}    Ok(())");
        for pos in (0..path_args.len()).rev() {
            if pos == 0 {
                let _ = writeln!(self.out, "{ind}}})?;");
            } else {
                let _ = writeln!(self.out, "{ind}}})");
            }
        }
    }

    fn emit_slice(
        &mut self,
        frag_id: &'a str,
        start_index: usize,
        initial_indent: usize,
        initial_scope: TypedScope,
    ) {
        struct ListFrame<'p> {
            frag_id: &'p str,
            fragments: &'p [WebUIFragment],
            index: usize,
            indent: usize,
            inline_depth: usize,
            scope: TypedScope,
            attr_starts: HashMap<usize, (String, bool, usize, bool)>,
            inline_comps: HashSet<usize>,
            active_group: Option<TypedAttrGroup>,
            route_group_var: Option<String>,
            route_emitted_idx: usize,
        }
        enum Frame<'p> {
            List(Box<ListFrame<'p>>),
            CloseBlock {
                indent: usize,
                trailing: Option<&'static str>,
            },
            CloseInlineComp {
                indent: usize,
                restore_bss: Option<String>,
                pop_shadow: bool,
            },
        }

        let Some(root_list) = self.protocol.fragments.get(frag_id) else {
            return;
        };
        let (root_attrs, root_inline_comps) = self.scan_attr_groups(&root_list.fragments, 0);
        let root_route_var = self.maybe_emit_route_group_prematch(frag_id, &spaces(initial_indent));
        let mut stack = vec![Frame::List(Box::new(ListFrame {
            frag_id,
            fragments: &root_list.fragments,
            index: start_index,
            indent: initial_indent,
            inline_depth: 0,
            scope: initial_scope,
            attr_starts: root_attrs,
            inline_comps: root_inline_comps,
            active_group: None,
            route_group_var: root_route_var,
            route_emitted_idx: 0,
        }))];

        while let Some(frame) = stack.pop() {
            match frame {
                Frame::CloseBlock { indent, trailing } => {
                    let ind = spaces(indent);
                    self.flush_lit(&ind);
                    let _ = writeln!(self.out, "{ind}}}");
                    if let Some(m) = trailing {
                        self.lit.push(m);
                    }
                }
                Frame::CloseInlineComp {
                    indent,
                    restore_bss,
                    pop_shadow,
                } => {
                    let ind = spaces(indent);
                    if pop_shadow {
                        let _ = writeln!(self.out, "{ind}ctx.shadow_roots.pop();");
                    }
                    if let Some(v) = restore_bss {
                        let _ = writeln!(self.out, "{ind}ctx.buffered_style_source_scope = {v};");
                    }
                }
                Frame::List(lf) => {
                    let ListFrame {
                        frag_id: cur_frag_id,
                        fragments,
                        mut index,
                        indent,
                        inline_depth,
                        scope,
                        attr_starts,
                        inline_comps,
                        mut active_group,
                        route_group_var,
                        mut route_emitted_idx,
                    } = *lf;
                    let ind = spaces(indent);
                    let mut pushed = false;

                    while index < fragments.len() {
                        let frag = &fragments[index];
                        let cur_idx = index;
                        index += 1;
                        match frag.fragment.as_ref() {
                            Some(Fragment::Raw(r)) => self.lit.push(&r.value),
                            Some(Fragment::Signal(sig)) => {
                                if let Some(structural) = structural_signal(frag) {
                                    if let Some(root) = structural.strip_prefix("shadow_styles:") {
                                        let pre = self.lit.take();
                                        let suf = match fragments
                                            .get(index)
                                            .and_then(|f| f.fragment.as_ref())
                                        {
                                            Some(Fragment::Raw(nr)) => {
                                                index += 1;
                                                nr.value.as_str()
                                            }
                                            _ => "",
                                        };
                                        let bctx = BootstrapCtx {
                                            protocol: self.protocol,
                                            analyzed: self.analyzed,
                                            plugin: self.plugin,
                                        };
                                        emit_shadow_styles_hook(
                                            self.out,
                                            &ind,
                                            root,
                                            bctx,
                                            (&pre, suf),
                                        );
                                    } else {
                                        self.emit_structural(&ind, structural);
                                    }
                                } else {
                                    self.flush_lit(&ind);
                                    let expr = emit_typed_path_expr(&sig.value, &scope);
                                    let owns_range = sig.raw && !sig.raw_text_context;
                                    if owns_range && self.plugin == CodegenPlugin::WebUI {
                                        let _ =
                                            writeln!(self.out, "{ind}let __ri = ctx.raw_index;");
                                        let _ = writeln!(
                                            self.out,
                                            "{ind}aot::write_raw_marker(out, __ri, false)?;"
                                        );
                                    }
                                    if sig.raw {
                                        let _ = writeln!(
                                            self.out,
                                            "{ind}aot::typed::ValueProbe({expr}).webui_write_raw(out)?;"
                                        );
                                    } else {
                                        let _ = writeln!(
                                            self.out,
                                            "{ind}aot::typed::ValueProbe({expr}).webui_write_escaped(out)?;"
                                        );
                                    }
                                    if owns_range && self.plugin == CodegenPlugin::WebUI {
                                        let _ = writeln!(
                                            self.out,
                                            "{ind}aot::write_raw_marker(out, __ri, true)?;"
                                        );
                                        let _ =
                                            writeln!(self.out, "{ind}ctx.raw_index = __ri + 1;");
                                    }
                                }
                            }
                            Some(Fragment::Message(msg)) => {
                                self.flush_lit(&ind);
                                self.emit_typed_message(&ind, msg, &scope, None);
                            }
                            Some(Fragment::Attribute(attr)) => {
                                if attr.attr_start {
                                    active_group = attr_starts.get(&cur_idx).map(
                                        |(cid, inline, var_id, has_props)| {
                                            if !inline && *has_props {
                                                self.flush_lit(&ind);
                                                let slot = self
                                                    .analyzed
                                                    .fragment_slots
                                                    .get(cid)
                                                    .copied()
                                                    .unwrap_or(0);
                                                let _ = writeln!(
                                                    self.out,
                                                    "{ind}let mut __props_{var_id} = Props_{slot}::default();"
                                                );
                                            }
                                            TypedAttrGroup {
                                                comp_id: cid.clone(),
                                                inline: *inline,
                                                bindings: HashMap::new(),
                                                var_id: *var_id,
                                                has_props: *has_props,
                                            }
                                        },
                                    );
                                }
                                self.emit_attr(&ind, attr, active_group.as_mut(), &scope);
                            }
                            Some(Fragment::Component(comp)) => {
                                let grp = active_group.take();
                                let can_inline = inline_comps.contains(&cur_idx);
                                if let Some(child) = self.emit_comp(&ind, comp, grp, can_inline) {
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        inline_depth,
                                        scope,
                                        attr_starts,
                                        inline_comps,
                                        active_group: None,
                                        route_group_var,
                                        route_emitted_idx,
                                    })));
                                    stack.push(Frame::CloseInlineComp {
                                        indent,
                                        restore_bss: child.restore_bss,
                                        pop_shadow: child.pop_shadow,
                                    });
                                    let next_d = inline_depth + 1;
                                    let (child_attrs, child_inline_comps) =
                                        self.scan_attr_groups(child.fragments, next_d);
                                    let child_rv =
                                        self.maybe_emit_route_group_prematch(child.frag_id, &ind);
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: child.frag_id,
                                        fragments: child.fragments,
                                        index: 0,
                                        indent,
                                        inline_depth: next_d,
                                        scope: child.scope,
                                        attr_starts: child_attrs,
                                        inline_comps: child_inline_comps,
                                        active_group: None,
                                        route_group_var: child_rv,
                                        route_emitted_idx: 0,
                                    })));
                                    pushed = true;
                                    break;
                                }
                            }
                            Some(Fragment::IfCond(ic)) => {
                                if let Some((cfrags, trailing)) =
                                    self.emit_if(&ind, indent, ic, &scope)
                                {
                                    let pscope = scope.clone();
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        inline_depth,
                                        scope: pscope,
                                        attr_starts,
                                        inline_comps,
                                        active_group,
                                        route_group_var,
                                        route_emitted_idx,
                                    })));
                                    stack.push(Frame::CloseBlock { indent, trailing });
                                    let ci = indent + 4;
                                    let cind = spaces(ci);
                                    let (child_attrs, child_inline_comps) =
                                        self.scan_attr_groups(cfrags, inline_depth);
                                    let child_rv = self
                                        .maybe_emit_route_group_prematch(&ic.fragment_id, &cind);
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: &ic.fragment_id,
                                        fragments: cfrags,
                                        index: 0,
                                        indent: ci,
                                        inline_depth,
                                        scope,
                                        attr_starts: child_attrs,
                                        inline_comps: child_inline_comps,
                                        active_group: None,
                                        route_group_var: child_rv,
                                        route_emitted_idx: 0,
                                    })));
                                    pushed = true;
                                    break;
                                }
                            }
                            Some(Fragment::ForLoop(fl)) => {
                                if let Some((cfrags, cscope, trailing)) =
                                    self.emit_for(&ind, indent, fl, &scope)
                                {
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        inline_depth,
                                        scope,
                                        attr_starts,
                                        inline_comps,
                                        active_group,
                                        route_group_var,
                                        route_emitted_idx,
                                    })));
                                    stack.push(Frame::CloseBlock { indent, trailing });
                                    stack.push(Frame::CloseBlock {
                                        indent: indent + 4,
                                        trailing: None,
                                    });
                                    let ci = indent + 8;
                                    let cind = spaces(ci);
                                    let (child_attrs, child_inline_comps) =
                                        self.scan_attr_groups(cfrags, inline_depth);
                                    let child_rv = self
                                        .maybe_emit_route_group_prematch(&fl.fragment_id, &cind);
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: &fl.fragment_id,
                                        fragments: cfrags,
                                        index: 0,
                                        indent: ci,
                                        inline_depth,
                                        scope: cscope,
                                        attr_starts: child_attrs,
                                        inline_comps: child_inline_comps,
                                        active_group: None,
                                        route_group_var: child_rv,
                                        route_emitted_idx: 0,
                                    })));
                                    pushed = true;
                                    break;
                                }
                            }
                            Some(Fragment::Route(_)) => {
                                self.flush_lit(&ind);
                                if let (Some(group_idx), Some(ref best_var)) = (
                                    self.analyzed.fragment_route_group.get(cur_frag_id).copied(),
                                    &route_group_var,
                                ) {
                                    self.emit_typed_route_fragment(
                                        &ind,
                                        (group_idx, route_emitted_idx),
                                        best_var,
                                        &scope,
                                    );
                                    route_emitted_idx += 1;
                                }
                            }
                            Some(Fragment::Outlet(outlet)) if self.analyzed.has_routes => {
                                self.flush_lit(&ind);
                                let _ = writeln!(
                                    self.out,
                                    "{ind}render_outlet(out, ctx, {})?;",
                                    outlet.streaming_style_source
                                );
                            }
                            _ => {}
                        }
                    }

                    if !pushed && !matches!(stack.last(), Some(Frame::CloseInlineComp { .. })) {
                        self.flush_lit(&ind);
                    }
                }
            }
        }
        self.flush_lit(&spaces(initial_indent));
    }

    fn scan_attr_groups(
        &mut self,
        fragments: &[WebUIFragment],
        inline_depth: usize,
    ) -> (TypedAttrStartMap, HashSet<usize>) {
        let mut map = HashMap::new();
        let mut inline_comps = HashSet::new();
        let mut start = None;
        for (idx, frag) in fragments.iter().enumerate() {
            match frag.fragment.as_ref() {
                Some(Fragment::Attribute(a)) if a.attr_start => start = Some(idx),
                Some(Fragment::Component(c)) => {
                    let inline = self.try_reserve_inline_budget(&c.fragment_id, inline_depth);
                    if inline {
                        inline_comps.insert(idx);
                    }
                    if let Some(s) = start.take() {
                        let has_props = self
                            .analyzed
                            .component_props
                            .get(&c.fragment_id)
                            .is_some_and(|p| !p.is_empty());
                        let vid = self.fresh_id();
                        map.insert(s, (c.fragment_id.clone(), inline, vid, has_props));
                    }
                }
                _ => {}
            }
        }
        (map, inline_comps)
    }

    fn emit_structural(&mut self, ind: &str, structural: &str) {
        let bctx = BootstrapCtx {
            protocol: self.protocol,
            analyzed: self.analyzed,
            plugin: self.plugin,
        };
        match structural {
            "head_end" => {
                self.flush_lit(ind);
                emit_head_end_hook(self.out, ind, self.entry_id, bctx);
            }
            "body_start" => {
                self.flush_lit(ind);
                emit_body_start_hook(self.out, ind, self.analyzed);
            }
            "body_end" => {
                self.flush_lit(ind);
                emit_body_end_hook(self.out, ind, self.entry_id, bctx);
            }
            _ => {}
        }
    }

    fn emit_attr(
        &mut self,
        ind: &str,
        attr: &WebUIFragmentAttribute,
        active_group: Option<&mut TypedAttrGroup>,
        scope: &TypedScope,
    ) {
        let prop_name = (!attr.attr_skip)
            .then(|| {
                let g = active_group.as_deref()?;
                let pname = codegen::component_attr_prop_name(attr);
                let fields = self.analyzed.component_props.get(&g.comp_id)?;
                fields
                    .iter()
                    .find(|f| f.prop_name == pname)
                    .map(|f| (pname, f.rust_ident.as_str(), g.inline, g.var_id))
            })
            .flatten();

        if let Some(cond) = &attr.condition_tree {
            self.flush_lit(ind);
            let cv = format!("__tb_{}", self.fresh_id());
            let expr = match emit_typed_condition(cond, scope) {
                TypedCond::Pure(e) | TypedCond::Fallible(e) => e,
            };
            let _ = writeln!(self.out, "{ind}let {cv}: bool = {expr};");
            if let Some((pname, fident, inline, vid)) = prop_name {
                if inline {
                    if let Some(g) = active_group {
                        g.bindings.insert(pname, format!("(&{cv})"));
                    }
                } else {
                    let _ = writeln!(
                        self.out,
                        "{ind}__props_{vid}.{fident} = aot::PropValue::Value(aot::StateRef::bool({cv}));"
                    );
                }
            }
            let attr_str = format!(" {}", attr.name);
            let _ = writeln!(
                self.out,
                "{ind}if {cv} {{ out.write({})?; }}",
                rust_str_lit(&attr_str)
            );
            return;
        }

        if !attr.template.is_empty() {
            let Some(tmpl) = self.protocol.fragments.get(&attr.template) else {
                self.flush_lit(ind);
                let _ = writeln!(
                    self.out,
                    "{ind}return Err(aot::missing_fragment({}).into());",
                    rust_str_lit(&attr.template)
                );
                return;
            };
            if let Some((pname, fident, inline, vid)) = prop_name {
                self.flush_lit(ind);
                let bv = format!("__ttb_{}", self.fresh_id());
                let _ = writeln!(self.out, "{ind}let mut {bv} = String::with_capacity(32);");
                for f in &tmpl.fragments {
                    match f.fragment.as_ref() {
                        Some(Fragment::Raw(r)) => {
                            let _ = writeln!(
                                self.out,
                                "{ind}{bv}.push_str({});",
                                rust_str_lit(&r.value)
                            );
                        }
                        Some(Fragment::Signal(s)) => {
                            let e = emit_typed_path_expr(&s.value, scope);
                            let _ = writeln!(
                                self.out,
                                "{ind}aot::typed::ValueProbe({e}).webui_append_to_string(&mut {bv});"
                            );
                        }
                        Some(Fragment::Message(msg)) => {
                            self.emit_typed_message(ind, msg, scope, Some(&bv));
                        }
                        _ => {}
                    }
                }
                let prefix = format!(" {}=\"", attr.name);
                let _ = writeln!(
                    self.out,
                    "{ind}out.write_prefixed_escaped_attribute({}, &{bv})?;",
                    rust_str_lit(&prefix)
                );
                if inline {
                    if let Some(g) = active_group {
                        g.bindings.insert(pname, format!("(&{bv})"));
                    }
                } else {
                    let _ = writeln!(
                        self.out,
                        "{ind}__props_{vid}.{fident} = aot::PropValue::Value(aot::StateRef::str(&{bv}));"
                    );
                }
            } else {
                self.lit.push(" ");
                self.lit.push(&attr.name);
                self.lit.push("=\"");
                for f in &tmpl.fragments {
                    match f.fragment.as_ref() {
                        Some(Fragment::Raw(r)) => {
                            self.lit.push(&webui_handler::encode_safe(&r.value));
                        }
                        Some(Fragment::Signal(s)) => {
                            self.flush_lit(ind);
                            let e = emit_typed_path_expr(&s.value, scope);
                            let _ = writeln!(
                                self.out,
                                "{ind}aot::typed::ValueProbe({e}).webui_write_escaped(out)?;"
                            );
                        }
                        Some(Fragment::Message(msg)) => {
                            self.flush_lit(ind);
                            self.emit_typed_message(ind, msg, scope, None);
                        }
                        _ => {}
                    }
                }
                self.lit.push("\"");
            }
            return;
        }

        if attr.raw_value {
            let escaped = webui_handler::encode_safe(&attr.value);
            self.lit.push(" ");
            self.lit.push(&attr.name);
            self.lit.push("=\"");
            self.lit.push(&escaped);
            self.lit.push("\"");
            if let Some((pname, fident, inline, vid)) = prop_name {
                if inline {
                    if let Some(g) = active_group {
                        g.bindings.insert(pname, rust_str_lit(&attr.value));
                    }
                } else {
                    self.flush_lit(ind);
                    let _ = writeln!(
                        self.out,
                        "{ind}__props_{vid}.{fident} = aot::PropValue::Value(aot::StateRef::str({}));",
                        rust_str_lit(&attr.value)
                    );
                }
            }
            return;
        }

        if attr.value.is_empty() {
            return;
        }

        if attr.complex {
            if let Some((pname, fident, inline, vid)) = prop_name {
                let expr = emit_typed_path_expr(&attr.value, scope);
                if inline {
                    let pv = format!("__tp_{}", self.fresh_id());
                    let _ = writeln!(self.out, "{ind}let {pv} = {expr};");
                    if let Some(g) = active_group {
                        g.bindings.insert(pname, pv);
                    }
                } else {
                    self.flush_lit(ind);
                    let _ = writeln!(
                        self.out,
                        "{ind}__props_{vid}.{fident} = aot::typed::TypedIntoPropValue::into_prop_value({expr});"
                    );
                }
            }
            return;
        }

        self.flush_lit(ind);
        let expr = emit_typed_path_expr(&attr.value, scope);
        let vv = format!("__tv_{}", self.fresh_id());
        let _ = writeln!(self.out, "{ind}let {vv} = {expr};");
        if attr.name == "value" {
            let _ = writeln!(
                self.out,
                "{ind}aot::typed::ValueProbe({vv}).webui_write_value_attr(out)?;"
            );
        } else {
            let prefix = format!(" {}=\"", attr.name);
            let _ = writeln!(
                self.out,
                "{ind}aot::typed::ValueProbe({vv}).webui_write_prefixed_attr(out, {})?;",
                rust_str_lit(&prefix)
            );
        }
        if let Some((pname, fident, inline, vid)) = prop_name {
            if inline {
                if let Some(g) = active_group {
                    g.bindings.insert(pname, vv);
                }
            } else {
                let _ = writeln!(
                    self.out,
                    "{ind}__props_{vid}.{fident} = aot::typed::TypedIntoPropValue::into_prop_value({vv});"
                );
            }
        }
    }

    fn emit_comp(
        &mut self,
        ind: &str,
        comp: &'a WebUIFragmentComponent,
        grp: Option<TypedAttrGroup>,
        can_inline: bool,
    ) -> Option<TypedInlineCompChild<'a>> {
        if can_inline {
            let child_list = self.protocol.fragments.get(&comp.fragment_id)?;
            let needs_bss = !comp.streaming_style_source
                && self.analyzed.uses_style
                && self.plugin == CodegenPlugin::WebUI;
            let restore_bss = if needs_bss {
                let v = format!("__tbss_{}", self.fresh_id());
                let _ = writeln!(self.out, "{ind}let {v} = ctx.buffered_style_source_scope;");
                let _ = writeln!(self.out, "{ind}ctx.buffered_style_source_scope = false;");
                Some(v)
            } else {
                None
            };
            if let Some(&cidx) = self.analyzed.component_by_name.get(&comp.fragment_id) {
                let cm = &self.analyzed.components[cidx];
                if cm.css_strategy == CssStrategy::Module && !cm.css.is_empty() {
                    self.flush_lit(ind);
                    let _ = writeln!(
                        self.out,
                        "{ind}if !ctx.is_rendered({}u32) {{",
                        cm.component_bit
                    );
                    let _ = writeln!(
                        self.out,
                        "{ind}    aot::write_css_module_importmap(out, {}, {}, ctx.nonce)?;",
                        rust_str_lit(&cm.name),
                        rust_str_lit(&cm.css)
                    );
                    let _ = writeln!(
                        self.out,
                        "{ind}    ctx.mark_rendered({}u32);",
                        cm.component_bit
                    );
                    let _ = writeln!(self.out, "{ind}}}");
                } else if self.plugin == CodegenPlugin::WebUI {
                    let _ = writeln!(self.out, "{ind}ctx.mark_rendered({}u32);", cm.component_bit);
                }
            }
            let owns_css = codegen::component_owns_css_tree(&comp.fragment_id, self.protocol);
            let pop_shadow = owns_css && (self.analyzed.has_routes || self.analyzed.has_lazy);
            if pop_shadow {
                let _ = writeln!(
                    self.out,
                    "{ind}ctx.shadow_roots.push(ShadowRootFrame {{ root: {}, static_emitted: false, routed: Vec::new() }});",
                    rust_str_lit(&comp.fragment_id)
                );
            }
            let inline_props = match grp {
                Some(g) if g.inline && g.comp_id == comp.fragment_id => g.bindings,
                _ => HashMap::new(),
            };
            return Some(TypedInlineCompChild {
                frag_id: &comp.fragment_id,
                fragments: &child_list.fragments,
                scope: TypedScope {
                    loops: Vec::new(),
                    inline_props,
                },
                restore_bss,
                pop_shadow,
            });
        }

        // Non-inlined component fallback: delegate cleanly to `render_comp_<slot>`.
        self.flush_lit(ind);
        let Some(&slot) = self.analyzed.fragment_slots.get(&comp.fragment_id) else {
            let _ = writeln!(
                self.out,
                "{ind}return Err(aot::missing_fragment({}).into());",
                rust_str_lit(&comp.fragment_id)
            );
            return None;
        };
        let has_props = self
            .analyzed
            .component_props
            .get(&comp.fragment_id)
            .is_some_and(|p| !p.is_empty());
        let needs_bss = !comp.streaming_style_source
            && self.analyzed.uses_style
            && self.plugin == CodegenPlugin::WebUI;
        let saved_bss = if needs_bss {
            let v = format!("__tbss_{}", self.fresh_id());
            let _ = writeln!(self.out, "{ind}let {v} = ctx.buffered_style_source_scope;");
            let _ = writeln!(self.out, "{ind}ctx.buffered_style_source_scope = false;");
            Some(v)
        } else {
            None
        };
        let call_expr = if has_props {
            if let Some(g) = grp {
                if !g.inline && g.has_props && g.comp_id == comp.fragment_id {
                    format!("render_comp_{slot}(out, ctx, &__props_{})", g.var_id)
                } else {
                    format!("render_comp_{slot}(out, ctx, &Props_{slot}::default())")
                }
            } else {
                format!("render_comp_{slot}(out, ctx, &Props_{slot}::default())")
            }
        } else {
            format!("render_comp_{slot}(out, ctx)")
        };
        if let Some(v) = saved_bss {
            let _ = writeln!(self.out, "{ind}let __tc_res = {call_expr};");
            let _ = writeln!(self.out, "{ind}ctx.buffered_style_source_scope = {v};");
            let _ = writeln!(self.out, "{ind}__tc_res?;");
        } else {
            let _ = writeln!(self.out, "{ind}{call_expr}?;");
        }
        None
    }

    fn emit_if(
        &mut self,
        ind: &str,
        indent_n: usize,
        ic: &WebUIFragmentIf,
        scope: &TypedScope,
    ) -> Option<(&'a [WebUIFragment], Option<&'static str>)> {
        let Some(cond) = &ic.condition else {
            self.flush_lit(ind);
            let _ = writeln!(
                self.out,
                "{ind}return Err(aot::HandlerError::Rendering(\"If fragment missing condition\".to_owned()).into());"
            );
            return None;
        };
        let cexpr = match emit_typed_condition(cond, scope) {
            TypedCond::Pure(e) => {
                if self.plugin == CodegenPlugin::WebUI {
                    self.lit.push("<!--wc-->");
                }
                self.flush_lit(ind);
                e
            }
            TypedCond::Fallible(e) => {
                self.flush_lit(ind);
                let cv = format!("__tic_{}", self.fresh_id());
                let _ = writeln!(self.out, "{ind}let {cv}: bool = {e};");
                if self.plugin == CodegenPlugin::WebUI {
                    let _ = writeln!(self.out, "{ind}out.write(\"<!--wc-->\")?;");
                }
                cv
            }
        };
        let _ = writeln!(self.out, "{ind}if {cexpr} {{");
        let inner = spaces(indent_n + 4);
        if ic.lazy {
            if let Some(&bit) = self.analyzed.lazy_fragment_bits.get(&ic.fragment_id) {
                let word = (bit / 64) as usize;
                let mask = 1u64 << (bit % 64);
                let _ = writeln!(
                    self.out,
                    "{inner}ctx.active_lazy_bits[{word}] |= {mask:#x}u64;"
                );
            }
            if self.analyzed.has_style_closures {
                let _ = writeln!(
                    self.out,
                    "{inner}emit_style_closure_by_name(out, ctx, {}, false, true)?;",
                    rust_str_lit(&ic.fragment_id)
                );
            }
        }
        let trailing = (self.plugin == CodegenPlugin::WebUI).then_some("<!--/wc-->");
        if self
            .analyzed
            .shared_or_recursive_fragments
            .contains(&ic.fragment_id)
        {
            if let Some(&slot) = self.analyzed.fragment_slots.get(&ic.fragment_id) {
                self.emit_typed_shared_subfragment_call(&inner, slot, scope);
            } else {
                let _ = writeln!(
                    self.out,
                    "{inner}return Err(aot::missing_fragment({}).into());",
                    rust_str_lit(&ic.fragment_id)
                );
            }
            let _ = writeln!(self.out, "{ind}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        }
        let Some(clist) = self.protocol.fragments.get(&ic.fragment_id) else {
            let _ = writeln!(
                self.out,
                "{inner}return Err(aot::missing_fragment({}).into());",
                rust_str_lit(&ic.fragment_id)
            );
            let _ = writeln!(self.out, "{ind}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        };
        Some((&clist.fragments, trailing))
    }

    fn emit_for(
        &mut self,
        ind: &str,
        indent_n: usize,
        fl: &WebUIFragmentFor,
        scope: &TypedScope,
    ) -> Option<(&'a [WebUIFragment], TypedScope, Option<&'static str>)> {
        self.flush_lit(ind);
        let col_expr = emit_typed_path_expr(&fl.collection, scope);
        let col_lit = rust_str_lit(&fl.collection);
        let iter_var = format!("__titer_{}", self.fresh_id());
        let _ = writeln!(
            self.out,
            "{ind}let {iter_var} = aot::typed::typed_iter_outcome((&aot::typed::IterProbe({col_expr})).webui_typed_iter(), {col_lit})?;"
        );
        if self.plugin == CodegenPlugin::WebUI {
            let _ = writeln!(self.out, "{ind}out.write(\"<!--wr-->\")?;");
        }
        let trailing = (self.plugin == CodegenPlugin::WebUI).then_some("<!--/wr-->");
        let _ = writeln!(self.out, "{ind}if let Some(__ti) = {iter_var} {{");
        let per_iter = estimate_loop_iter_capacity(
            self.protocol,
            &self.analyzed.style_closures,
            &fl.fragment_id,
        );
        let inner = spaces(indent_n + 4);
        let _ = writeln!(
            self.out,
            "{inner}out.reserve(__ti.len().saturating_mul({per_iter}).min(4 * 1024 * 1024));"
        );
        let ivar = format!("__titem_{}", self.fresh_id());
        let _ = writeln!(self.out, "{inner}for {ivar} in __ti {{");
        if self.plugin == CodegenPlugin::WebUI {
            self.lit.push("<!--wi-->");
        }
        let mut cscope = scope.clone();
        cscope.loops.push((fl.item.clone(), ivar));
        if self
            .analyzed
            .shared_or_recursive_fragments
            .contains(&fl.fragment_id)
        {
            let bind = spaces(indent_n + 8);
            self.flush_lit(&bind);
            if let Some(&slot) = self.analyzed.fragment_slots.get(&fl.fragment_id) {
                self.emit_typed_shared_subfragment_call(&bind, slot, &cscope);
            } else {
                let _ = writeln!(
                    self.out,
                    "{bind}return Err(aot::missing_fragment({}).into());",
                    rust_str_lit(&fl.fragment_id)
                );
            }
            let _ = writeln!(self.out, "{inner}}}");
            let _ = writeln!(self.out, "{ind}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        }
        let Some(clist) = self.protocol.fragments.get(&fl.fragment_id) else {
            let bind = spaces(indent_n + 8);
            self.flush_lit(&bind);
            let _ = writeln!(
                self.out,
                "{bind}return Err(aot::missing_fragment({}).into());",
                rust_str_lit(&fl.fragment_id)
            );
            let _ = writeln!(self.out, "{inner}}}");
            let _ = writeln!(self.out, "{ind}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        };
        Some((&clist.fragments, cscope, trailing))
    }

    fn maybe_emit_route_group_prematch(&mut self, frag_id: &str, ind: &str) -> Option<String> {
        let group_idx = self.analyzed.fragment_route_group.get(frag_id).copied()?;
        self.flush_lit(ind);
        let var_name = format!("__troute_best_{}", self.fresh_id());
        let _ = writeln!(
            self.out,
            "{ind}let {var_name} = {{ let __segs = aot::routes::split_path_inline(ctx.request_path); aot::routes::select_best_static_route_hit(ROUTE_GROUP_{group_idx}, ctx.route_base_segs, __segs.as_slice()) }};"
        );
        Some(var_name)
    }

    fn emit_typed_route_fragment(
        &mut self,
        indent: &str,
        pos: (usize, usize),
        best_var: &str,
        scope: &TypedScope,
    ) {
        emit_route_fragment_with(
            self.out,
            RouteEmitCtx {
                protocol: self.protocol,
                analyzed: self.analyzed,
                plugin: self.plugin,
                indent,
                pos,
                best_var,
            },
            |out, inner, cslot| emit_typed_shared_subfragment_call_into(out, inner, cslot, scope),
        );
    }

    fn emit_typed_shared_subfragment_call(
        &mut self,
        indent: &str,
        slot: usize,
        scope: &TypedScope,
    ) {
        emit_typed_shared_subfragment_call_into(self.out, indent, slot, scope);
    }
}

fn emit_typed_shared_subfragment_call_into(
    out: &mut String,
    indent: &str,
    slot: usize,
    scope: &TypedScope,
) {
    let props_expr = if scope.inline_props.is_empty() {
        "&[]".to_owned()
    } else {
        let mut keys: Vec<&String> = scope.inline_props.keys().collect();
        keys.sort();
        let mut s = String::from("&[");
        for (i, k) in keys.into_iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            let val_expr = &scope.inline_props[k];
            let _ = write!(
                &mut s,
                "({}, aot::typed::TypedIntoPropValue::into_prop_value({val_expr}))",
                rust_str_lit(k)
            );
        }
        s.push(']');
        s
    };
    if scope.loops.is_empty() {
        let _ = writeln!(
            out,
            "{indent}render_sub_{slot}(out, ctx, {props_expr}, &mut Vec::new())?;"
        );
    } else {
        let mut pairs = String::new();
        for (i, (name, var)) in scope.loops.iter().enumerate() {
            if i > 0 {
                pairs.push_str(", ");
            }
            let _ = write!(
                &mut pairs,
                "({}, match aot::typed::TypedIntoPropValue::into_prop_value({var}) {{ aot::PropValue::Value(__v) => __v, _ => aot::StateRef::null() }})",
                rust_str_lit(name)
            );
        }
        let _ = writeln!(out, "{indent}let mut __tdl = vec![{pairs}];");
        let _ = writeln!(
            out,
            "{indent}render_sub_{slot}(out, ctx, {props_expr}, &mut __tdl)?;"
        );
    }
}
