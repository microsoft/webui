// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Strict-lexical-scope template rewriter and attribute merger for
//! `<template w-inline>` hostless fragment components.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;

use webui_protocol::condition_expr::Expr;
use webui_protocol::{ComparisonOperator, ConditionExpr, LogicalOperator, PredicateOperand};

use crate::diagnostic::{codes, Diagnostic};
use crate::html_parser::{Element, Event, Walker};
use crate::native_property::{self, NativePropertyKind};
use crate::plugin::webui::MarkupNamespace;
use crate::{ConditionParser, HtmlParser, ParserError, Result};

use super::rewrite::{
    attr_quote, collect_condition_roots, collect_free_roots, collect_handlebars_roots,
    expr_cannot_fail, fold_compound, format_condition_string_literal, is_opaque_raw_text_tag,
    is_text_interpolated_raw_tag, is_valid_condition_path, is_valid_for_collection,
    is_valid_state_path, push_attr_escaped, push_handlebars, push_text_escaped, record_path_root,
    serialize_and_verify_condition, split_for_each, split_root, strip_condition_braces,
    substitute_prop_path, text_binding_at, PropBinding, RewrittenCond,
};
use super::slots::{check_slotted_no_loop_capture, CallSiteSlots};

/// Collect all free prop roots referenced inside a `<template w-inline>` body,
/// including path arguments inside inner `@event="{handler(arg1, ...)}"` attributes.
pub(crate) fn collect_fragment_free_roots(
    html: &str,
    condition_parser: &ConditionParser,
) -> Option<BTreeSet<String>> {
    let mut roots = collect_free_roots(html, condition_parser)?;
    if !html.contains('@') {
        return Some(roots);
    }
    enum ScanOp {
        Range(Range<usize>, MarkupNamespace),
        PopLoop,
    }
    let mut loop_vars: Vec<String> = Vec::new();
    let mut ops = vec![ScanOp::Range(0..html.len(), MarkupNamespace::Html)];
    while let Some(op) = ops.pop() {
        match op {
            ScanOp::PopLoop => {
                loop_vars.pop();
            }
            ScanOp::Range(range, ns) => {
                for event in Walker::new_range_in_namespace(html, range.start, range.end, ns) {
                    let Event::Element(el) = event else {
                        continue;
                    };
                    let tail = el.close_end()..range.end;
                    if !tail.is_empty() {
                        ops.push(ScanOp::Range(tail, ns));
                    }
                    if el.name() == "for" {
                        if let Some((item, _)) = el.attr("each").and_then(split_for_each) {
                            if !el.self_closing() {
                                ops.push(ScanOp::PopLoop);
                                ops.push(ScanOp::Range(el.inner(), ns));
                                loop_vars.push(item.to_string());
                            }
                        }
                        break;
                    }
                    for attr in el.attrs() {
                        if attr.name.starts_with('@') {
                            if let Some(val) = attr.value {
                                collect_event_handler_roots(val, &loop_vars, &mut roots);
                            }
                        }
                    }
                    let is_html = ns.is_html_context();
                    if !el.self_closing()
                        && !(is_html
                            && (el.is_void()
                                || is_opaque_raw_text_tag(el.name())
                                || is_text_interpolated_raw_tag(el.name())))
                    {
                        let inner = el.inner();
                        if !inner.is_empty() {
                            let child_ns = ns.child_for_element(
                                el.name(),
                                el.attrs().map(|a| (a.name, a.value)),
                            );
                            ops.push(ScanOp::Range(inner, child_ns));
                        }
                    }
                    break;
                }
            }
        }
    }
    Some(roots)
}

/// Identified target element inside a `<template w-inline>` body for passthrough attrs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FragmentAttrTarget {
    None,
    SingleRoot(usize),
    ExplicitOffset(usize),
}

/// Caller attributes partitioned into callee prop bindings and passthrough attrs.
#[derive(Default)]
pub(crate) struct PartitionedCallerAttrs {
    pub(crate) prop_bindings: HashMap<String, PropBinding>,
    pub(crate) passthrough_raw: Vec<(String, String)>,
    pub(crate) caller_class: Option<(String, char)>,
    pub(crate) caller_style: Option<(String, char)>,
    pub(crate) root_key_raw: Option<String>,
}

impl PartitionedCallerAttrs {
    pub(crate) fn has_passthrough(&self) -> bool {
        !self.passthrough_raw.is_empty()
            || self.caller_class.is_some()
            || self.caller_style.is_some()
    }
}

/// Partition caller attributes on `<frag-tag ...>` against `callee_props`.
pub(crate) fn partition_caller_attrs(
    caller_tag: &str,
    callee_tag: &str,
    el: &Element<'_>,
    callee_props: &BTreeSet<String>,
    condition_parser: &ConditionParser,
) -> Result<PartitionedCallerAttrs> {
    let mut out = PartitionedCallerAttrs::default();
    let mut seen: HashSet<String> = HashSet::new();

    for attr in el.attrs() {
        let name = attr.name;
        let lower = name.to_ascii_lowercase();
        if !name.starts_with('@') && !seen.insert(lower.clone()) {
            return Err(fragment_call_error(
                caller_tag,
                callee_tag,
                format!("duplicate attribute `{name}` on <{callee_tag}>"),
            ));
        }
        if name == "key" {
            out.root_key_raw = Some(attr.raw.to_string());
            continue;
        }
        if name == "w-ref" || name.starts_with('@') {
            if crate::lazy::is_global_event_attr(name) {
                return Err(invalid_global_event_in_inline_fragment(
                    caller_tag, callee_tag, name,
                ));
            }
            out.passthrough_raw
                .push((String::new(), attr.raw.to_string()));
            continue;
        }
        if name.starts_with("w-") {
            return Err(fragment_call_error(
                caller_tag,
                callee_tag,
                format!("directive `{name}` is not supported on `<template w-inline>` fragment <{callee_tag}>"),
            ));
        }

        if (lower == "class" || lower == "style") && !callee_props.contains(&lower) {
            let val = attr.value.unwrap_or_default().to_string();
            let quote = attr_quote(attr.raw);
            if lower == "class" {
                out.caller_class = Some((val, quote));
            } else {
                out.caller_style = Some((val, quote));
            }
            continue;
        }

        let base = name.trim_prefix([':', '?']);
        let camel = webui_protocol::attrs::attribute_to_camel(base);
        if callee_props.contains(&camel) {
            let binding = parse_fragment_prop_binding(
                caller_tag,
                callee_tag,
                name,
                attr.value,
                condition_parser,
            )?;
            out.prop_bindings.insert(camel, binding);
        } else {
            out.passthrough_raw
                .push((base.to_ascii_lowercase(), attr.raw.to_string()));
        }
    }

    Ok(out)
}

fn parse_fragment_prop_binding(
    caller_tag: &str,
    callee_tag: &str,
    attr_name: &str,
    attr_val: Option<&str>,
    condition_parser: &ConditionParser,
) -> Result<PropBinding> {
    if attr_name.starts_with(':') {
        let raw_expr = attr_val
            .and_then(HtmlParser::extract_single_handlebars)
            .ok_or_else(|| {
                fragment_call_error(
                    caller_tag,
                    callee_tag,
                    format!(
                        "`{attr_name}` on <{callee_tag}> requires a single `{{{{expr}}}}` binding"
                    ),
                )
            })?;
        if is_valid_state_path(raw_expr) {
            return Ok(PropBinding::Path(raw_expr.to_string()));
        }
        if let Ok(cond) = condition_parser.parse(raw_expr) {
            return Ok(PropBinding::BooleanCond(cond));
        }
        return Err(fragment_call_error(
            caller_tag,
            callee_tag,
            format!(
                "`{attr_name}` on <{callee_tag}> requires a valid `{{{{path}}}}` or boolean condition expression"
            ),
        ));
    }
    if attr_name.starts_with('?') {
        let expr = attr_val
            .and_then(HtmlParser::extract_single_handlebars)
            .ok_or_else(|| {
                fragment_call_error(
                    caller_tag,
                    callee_tag,
                    format!("`{attr_name}` on <{callee_tag}> requires `{{{{condition}}}}`"),
                )
            })?;
        let cond = condition_parser.parse(expr)?;
        return Ok(PropBinding::BooleanCond(cond));
    }
    match attr_val {
        None => Ok(PropBinding::BareBoolean),
        Some(val) if HtmlParser::contains_handlebars(val) => {
            if let Some(expr) = HtmlParser::extract_single_handlebars(val) {
                if expr.starts_with('@') {
                    if !crate::i18n::allowed_attribute(attr_name) {
                        return Err(Diagnostic::error(format!(
                            "localized message is not allowed in `{attr_name}` attribute"
                        ))
                        .code(codes::UNSUPPORTED_MESSAGE_CONTEXT)
                        .component(caller_tag)
                        .element(callee_tag)
                        .snippet(format!("{attr_name}=\"{val}\""))
                        .help(format!(
                            "localized messages are only allowed in text content and {}",
                            crate::i18n::ALLOWED_ATTRIBUTES_HELP
                        ))
                        .into());
                    }
                    let _ = crate::i18n::parse_marker(expr)?;
                    return Ok(PropBinding::MixedTemplate(val.to_string()));
                }
                if !is_valid_state_path(expr) {
                    return Err(fragment_call_error(
                        caller_tag,
                        callee_tag,
                        format!("invalid state path `{expr}` in `{attr_name}` on <{callee_tag}>"),
                    ));
                }
                Ok(PropBinding::Path(expr.to_string()))
            } else {
                Ok(PropBinding::MixedTemplate(val.to_string()))
            }
        }
        Some(val) => Ok(PropBinding::StaticString(
            html_escape::decode_html_entities(val).into_owned(),
        )),
    }
}

/// Inputs for rewriting one `<template w-inline>` body at a call site.
pub(crate) struct FragmentRewriteInput<'a> {
    pub(crate) caller_tag: &'a str,
    pub(crate) callee_tag: &'a str,
    pub(crate) body_html: &'a str,
    pub(crate) body_style_sites: &'a [(usize, String)],
    pub(crate) attr_target: FragmentAttrTarget,
    pub(crate) single_outer_offset: Option<usize>,
    pub(crate) attrs: &'a PartitionedCallerAttrs,
    pub(crate) slots: &'a CallSiteSlots,
    pub(crate) condition_parser: &'a ConditionParser,
    pub(crate) max_output_bytes: usize,
}

/// Expanded `<template w-inline>` output at one call site.
pub(crate) struct FragmentRewriteOutput {
    pub(crate) html: String,
    pub(crate) style_sites: Vec<(usize, String)>,
}

pub(crate) fn rewrite_fragment_body(
    input: &FragmentRewriteInput<'_>,
) -> Result<FragmentRewriteOutput> {
    if input.attrs.root_key_raw.is_some() && input.single_outer_offset.is_none() {
        return Err(Diagnostic::error(format!(
            "`key` on multi-root `<template w-inline>` fragment <{}> is ambiguous",
            input.callee_tag
        ))
        .code(codes::INVALID_FOR_KEY)
        .component(input.caller_tag)
        .element(input.callee_tag)
        .help("wrap the `<template w-inline>` body in a single root element to use repeat `key`")
        .into());
    }
    let target_offset = match input.attr_target {
        FragmentAttrTarget::ExplicitOffset(off) | FragmentAttrTarget::SingleRoot(off) => Some(off),
        FragmentAttrTarget::None => {
            if input.attrs.has_passthrough() {
                return Err(ambiguous_target_error(input.caller_tag, input.callee_tag));
            }
            None
        }
    };

    let mut ctx = FragCtx {
        input,
        target_offset,
        local_loop_vars: Vec::new(),
        output: String::with_capacity(
            input
                .body_html
                .len()
                .min(input.max_output_bytes)
                .saturating_add(64),
        ),
        style_sites: Vec::new(),
        next_style_idx: 0,
    };
    ctx.rewrite_range(0..input.body_html.len())?;
    ctx.flush_styles_up_to(usize::MAX);
    Ok(FragmentRewriteOutput {
        html: ctx.output,
        style_sites: ctx.style_sites,
    })
}

enum Op<'a> {
    Range(Range<usize>, MarkupNamespace),
    EmitClose(&'a str),
    PopLoop,
}

struct FragCtx<'a> {
    input: &'a FragmentRewriteInput<'a>,
    target_offset: Option<usize>,
    local_loop_vars: Vec<String>,
    output: String,
    style_sites: Vec<(usize, String)>,
    next_style_idx: usize,
}

impl<'a> FragCtx<'a> {
    fn check_budget(&self, pending_buf_len: usize, extra: usize) -> Result<()> {
        if self
            .output
            .len()
            .saturating_add(pending_buf_len)
            .saturating_add(extra)
            > self.input.max_output_bytes
        {
            return Err(fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                "`<template w-inline>` expansion exceeded the 256 KiB per-template safety budget"
                    .into(),
            ));
        }
        Ok(())
    }

    fn rewrite_range(&mut self, initial: Range<usize>) -> Result<()> {
        let mut ops = vec![Op::Range(initial, MarkupNamespace::Html)];
        while let Some(op) = ops.pop() {
            match op {
                Op::EmitClose(name) => {
                    self.output.push_str("</");
                    self.output.push_str(name);
                    self.output.push('>');
                }
                Op::PopLoop => {
                    self.local_loop_vars.pop();
                }
                Op::Range(range, ns) => {
                    self.step_range(range, ns, &mut ops)?;
                }
            }
        }
        Ok(())
    }

    fn flush_styles_up_to(&mut self, source_offset: usize) {
        let out_pos = self.output.len();
        while self.next_style_idx < self.input.body_style_sites.len()
            && self.input.body_style_sites[self.next_style_idx].0 <= source_offset
        {
            self.style_sites.push((
                out_pos,
                self.input.body_style_sites[self.next_style_idx].1.clone(),
            ));
            self.next_style_idx += 1;
        }
    }

    fn step_range(
        &mut self,
        range: Range<usize>,
        ns: MarkupNamespace,
        ops: &mut Vec<Op<'a>>,
    ) -> Result<()> {
        let source = self.input.body_html;
        let mut pos = range.start;
        for event in Walker::new_range_in_namespace(source, range.start, range.end, ns) {
            match event {
                Event::Text(text) => {
                    let t_end = pos + text.len();
                    self.flush_styles_up_to(t_end.saturating_sub(1));
                    self.rewrite_text(text)?;
                    pos = t_end;
                }
                Event::Comment(r) => {
                    self.flush_styles_up_to(r.end.saturating_sub(1));
                    pos = r.end;
                }
                Event::Declaration(r) => {
                    self.flush_styles_up_to(r.end.saturating_sub(1));
                    self.output.push_str(&source[r.clone()]);
                    pos = r.end;
                }
                Event::ClosingTag(_) => {
                    return Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        "unexpected closing tag in `<template w-inline>` body".into(),
                    ));
                }
                Event::Element(el) => {
                    let tail = el.close_end()..range.end;
                    if !tail.is_empty() {
                        ops.push(Op::Range(tail, ns));
                    }
                    self.rewrite_element(&el, ns, ops)?;
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn rewrite_element(
        &mut self,
        el: &Element<'a>,
        ns: MarkupNamespace,
        ops: &mut Vec<Op<'a>>,
    ) -> Result<()> {
        self.flush_styles_up_to(el.start);
        if el.name().eq_ignore_ascii_case("slot") {
            return self.project_slot(el, ns, ops);
        }
        match el.name() {
            "for" => return self.rewrite_for(el, ns, ops),
            "if" => return self.rewrite_if(el, ns, ops),
            _ => {}
        }

        let is_target = self.target_offset == Some(el.start);
        let is_outer = self.input.single_outer_offset == Some(el.start);
        self.output.push('<');
        self.output.push_str(el.name());
        if is_outer {
            if let Some(key_raw) = &self.input.attrs.root_key_raw {
                self.output.push(' ');
                self.output.push_str(key_raw);
            }
        }
        self.emit_element_attrs(el, is_target)?;
        if el.self_closing() {
            self.output.push_str("/>");
            return Ok(());
        }
        self.output.push('>');
        let is_html = ns.is_html_context();
        if !(is_html && el.is_void()) {
            if el.close_end() > el.content_end() {
                ops.push(Op::EmitClose(el.name()));
            }
            let inner = el.inner();
            if !inner.is_empty() {
                if is_html && is_opaque_raw_text_tag(el.name()) {
                    self.flush_styles_up_to(inner.end.saturating_sub(1));
                    let raw_inner = &self.input.body_html[inner];
                    if HtmlParser::contains_handlebars(raw_inner) {
                        return Err(fragment_call_error(
                            self.input.caller_tag,
                            self.input.callee_tag,
                            format!(
                                "`{{{{...}}}}` bindings inside `<{}>` are not supported in `<template w-inline>` fragments",
                                el.name()
                            ),
                        ));
                    }
                    self.check_budget(0, raw_inner.len())?;
                    self.output.push_str(raw_inner);
                } else if is_html && is_text_interpolated_raw_tag(el.name()) {
                    self.flush_styles_up_to(inner.end.saturating_sub(1));
                    self.rewrite_text(&self.input.body_html[inner])?;
                } else {
                    let child_ns =
                        ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                    ops.push(Op::Range(inner, child_ns));
                }
            }
        }
        Ok(())
    }

    fn project_slot(
        &mut self,
        el: &Element<'a>,
        ns: MarkupNamespace,
        ops: &mut Vec<Op<'a>>,
    ) -> Result<()> {
        let name = el
            .attrs()
            .find(|a| a.name.eq_ignore_ascii_case("name"))
            .and_then(|a| a.value)
            .map(|v| html_escape::decode_html_entities(v).into_owned());
        let (supplied, slot_styles) = match name.as_deref() {
            None | Some("") => (
                self.input.slots.default_html.as_deref(),
                self.input.slots.default_styles.as_slice(),
            ),
            Some(slot_name) => (
                self.input
                    .slots
                    .named_html
                    .get(slot_name)
                    .map(String::as_str),
                self.input
                    .slots
                    .named_styles
                    .get(slot_name)
                    .map_or(&[][..], Vec::as_slice),
            ),
        };
        if let Some(caller_html) = supplied {
            if !check_slotted_no_loop_capture(
                caller_html,
                &self.local_loop_vars,
                self.input.condition_parser,
            ) {
                return Err(fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    "slotted caller expression collides with an inner `<for>` loop variable".into(),
                ));
            }
            // Prevent a literal `{` preceding a slot from merging with a
            // leading `{` inside the slotted content into `{{` or `{{{`.
            if self.output.ends_with('{') && caller_html.starts_with('{') {
                self.check_budget(0, caller_html.len() + 5)?;
                self.output.pop();
                self.output.push_str("&#123;");
            } else {
                self.check_budget(0, caller_html.len())?;
            }
            let slot_base = self.output.len();
            for (rel, tag) in slot_styles {
                self.style_sites.push((slot_base + *rel, tag.clone()));
            }
            self.output.push_str(caller_html);
            // Skip any fallback-only nested styles inside `<slot>...</slot>`.
            while self.next_style_idx < self.input.body_style_sites.len()
                && self.input.body_style_sites[self.next_style_idx].0 < el.close_end()
            {
                self.next_style_idx += 1;
            }
        } else if !el.self_closing() {
            let inner = el.inner();
            if !inner.is_empty() {
                ops.push(Op::Range(inner, ns));
            }
        }
        Ok(())
    }

    fn rewrite_for(
        &mut self,
        el: &Element<'a>,
        ns: MarkupNamespace,
        ops: &mut Vec<Op<'a>>,
    ) -> Result<()> {
        for attr in el.attrs() {
            if !matches!(attr.name, "each" | "key") {
                return Err(fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    format!(
                        "`<for>` attribute `{}` is not supported inside `<template w-inline>` (only `each` and `key` are allowed)",
                        attr.name
                    ),
                ));
            }
        }
        let each = el.attr("each").ok_or_else(|| {
            fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                "missing `each` on `<for>`".into(),
            )
        })?;
        let (item, coll) = split_for_each(each).ok_or_else(|| {
            fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                format!("invalid `<for each=\"{each}\">`"),
            )
        })?;
        let _validated_key =
            crate::parse_for_tag_key(self.input.callee_tag, item, &el.tag, el.self_closing())?;
        let Some(rewritten_coll) = self.rewrite_path_opt(coll)? else {
            return Ok(());
        };
        if !is_valid_for_collection(&rewritten_coll) {
            return Err(fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                format!("invalid rewritten collection `{rewritten_coll}`"),
            ));
        }
        self.output.push_str("<for each=\"");
        self.output.push_str(item);
        self.output.push_str(" in ");
        self.output.push_str(&rewritten_coll);
        self.output.push('"');
        if let Some(raw_key) = el.attr("key") {
            self.output.push_str(" key=\"");
            self.output.push_str(raw_key);
            self.output.push('"');
        }
        if el.self_closing() {
            self.output.push_str("/>");
            return Ok(());
        }
        self.output.push('>');
        ops.push(Op::EmitClose("for"));
        ops.push(Op::PopLoop);
        self.local_loop_vars.push(item.to_string());
        ops.push(Op::Range(el.inner(), ns));
        Ok(())
    }

    fn rewrite_if(
        &mut self,
        el: &Element<'a>,
        ns: MarkupNamespace,
        ops: &mut Vec<Op<'a>>,
    ) -> Result<()> {
        if let Some(diag) = crate::lazy::if_attribute_error(&el.tag) {
            return Err(diag.component(self.input.callee_tag).into());
        }
        if let Some(attr) = el
            .attrs()
            .find(|attr| crate::lazy::is_global_event_attr(attr.name))
        {
            return Err(invalid_global_event_in_inline_fragment(
                self.input.caller_tag,
                self.input.callee_tag,
                attr.name,
            ));
        }
        if el.has_attr("lazy") {
            return Err(fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                "`<if lazy>` is not supported inside `<template w-inline>` (place `<if lazy>` around the fragment call site instead)".into(),
            ));
        }
        let cond_str = el.attr("condition").ok_or_else(|| {
            fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                "missing `condition` on `<if>`".into(),
            )
        })?;
        let cond = self
            .input
            .condition_parser
            .parse(strip_condition_braces(cond_str))?;
        match self.rewrite_condition(&cond)? {
            RewrittenCond::Const(false) => {
                // Dead branch: drop completely so callsites emit no `[7,0,false]`
                // block, dead markup, or unreachable nested style sites.
                while self.next_style_idx < self.input.body_style_sites.len()
                    && self.input.body_style_sites[self.next_style_idx].0 < el.close_end()
                {
                    self.next_style_idx += 1;
                }
            }
            RewrittenCond::Const(true) => {
                if !el.self_closing() {
                    ops.push(Op::Range(el.inner(), ns));
                }
            }
            RewrittenCond::Expr(expr) => {
                let serialized = serialize_and_verify_condition(&expr, self.input.condition_parser)
                    .ok_or_else(|| {
                        fragment_call_error(
                            self.input.caller_tag,
                            self.input.callee_tag,
                            "rewritten `<if>` condition exceeded expression limits".into(),
                        )
                    })?;
                self.output.push_str("<if condition=\"");
                self.output.push_str(&serialized);
                self.output.push('"');
                if el.self_closing() {
                    self.output.push_str("/>");
                } else {
                    self.output.push('>');
                    ops.push(Op::EmitClose("if"));
                    ops.push(Op::Range(el.inner(), ns));
                }
            }
        }
        Ok(())
    }

    fn emit_element_attrs(&mut self, el: &Element<'a>, is_target: bool) -> Result<()> {
        let overridden: HashSet<&str> = if is_target {
            self.input
                .attrs
                .passthrough_raw
                .iter()
                .filter(|(k, _)| !k.is_empty())
                .map(|(k, _)| k.as_str())
                .collect()
        } else {
            HashSet::new()
        };

        let mut merged_class = false;
        let mut merged_style = false;

        for attr in el.attrs() {
            let name = attr.name;
            if name.eq_ignore_ascii_case("w-attrs") {
                continue;
            }
            let base_lower = name.trim_prefix([':', '?']).to_ascii_lowercase();
            if is_target && overridden.contains(base_lower.as_str()) {
                continue;
            }
            if is_target && base_lower == "class" {
                if let Some((caller_cls, caller_q)) = &self.input.attrs.caller_class {
                    merged_class = true;
                    self.emit_merged_attr(
                        "class",
                        (attr.value, attr_quote(attr.raw)),
                        (caller_cls, *caller_q),
                        " ",
                    )?;
                    continue;
                }
            }
            if is_target && base_lower == "style" {
                if let Some((caller_st, caller_q)) = &self.input.attrs.caller_style {
                    merged_style = true;
                    self.emit_merged_attr(
                        "style",
                        (attr.value, attr_quote(attr.raw)),
                        (caller_st, *caller_q),
                        "; ",
                    )?;
                    continue;
                }
            }
            self.rewrite_single_attr(el.name(), &attr)?;
        }

        if is_target {
            if !self.local_loop_vars.is_empty() {
                self.check_passthrough_no_capture()?;
            }
            if !merged_class {
                if let Some((caller_cls, q)) = &self.input.attrs.caller_class {
                    self.output.push_str(" class=");
                    self.output.push(*q);
                    self.output.push_str(caller_cls);
                    self.output.push(*q);
                }
            }
            if !merged_style {
                if let Some((caller_st, q)) = &self.input.attrs.caller_style {
                    self.output.push_str(" style=");
                    self.output.push(*q);
                    self.output.push_str(caller_st);
                    self.output.push(*q);
                }
            }
            for (_, raw) in &self.input.attrs.passthrough_raw {
                self.output.push(' ');
                self.output.push_str(raw);
            }
        }
        Ok(())
    }

    fn check_passthrough_no_capture(&self) -> Result<()> {
        if let Some((cls, _)) = &self.input.attrs.caller_class {
            self.check_template_str_no_capture(cls)?;
        }
        if let Some((st, _)) = &self.input.attrs.caller_style {
            self.check_template_str_no_capture(st)?;
        }
        for (_, raw) in &self.input.attrs.passthrough_raw {
            let synthetic = format!("<x {raw}>");
            if let Some(tag) = crate::html_parser::parse_tag(&synthetic) {
                for attr in tag.attrs() {
                    if attr.name.starts_with('@') {
                        if let Some(val) = attr.value {
                            let mut roots = BTreeSet::new();
                            collect_event_handler_roots(val, &[], &mut roots);
                            self.check_root_set_no_capture(&roots)?;
                        }
                    } else if attr.name.starts_with('?') {
                        if let Some(expr) =
                            attr.value.and_then(HtmlParser::extract_single_handlebars)
                        {
                            if let Ok(cond) = self.input.condition_parser.parse(expr) {
                                self.check_cond_no_capture(&cond)?;
                            }
                        }
                    } else if let Some(val) = attr.value {
                        self.check_template_str_no_capture(val)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_merged_attr(
        &mut self,
        attr_name: &str,
        (callee_val, callee_q): (Option<&str>, char),
        (caller_val, caller_q): (&str, char),
        sep: &str,
    ) -> Result<()> {
        let quote = if callee_q == '"' || caller_q == '"' {
            '"'
        } else {
            '\''
        };
        let mut buf = String::new();
        if let Some(cv) = callee_val {
            self.rewrite_attr_into(cv, quote, &mut buf)?;
        }
        let mut escaped_callee = String::with_capacity(buf.len());
        if callee_q != quote {
            escape_attr_quote_preserving_handlebars(&buf, quote, &mut escaped_callee);
        } else {
            escaped_callee = buf;
        }
        let trimmed_callee = if attr_name == "style" {
            escaped_callee.trim_end().trim_end_matches(';').trim_end()
        } else {
            escaped_callee.trim_end()
        };
        let mut escaped_caller = String::with_capacity(caller_val.len());
        if caller_q != quote {
            escape_attr_quote_preserving_handlebars(caller_val, quote, &mut escaped_caller);
        } else {
            escaped_caller.push_str(caller_val);
        }
        let caller_trimmed = escaped_caller.trim();
        let mut combined =
            String::with_capacity(trimmed_callee.len() + sep.len() + caller_trimmed.len());
        combined.push_str(trimmed_callee);
        if !caller_trimmed.is_empty() {
            if !combined.is_empty() {
                combined.push_str(sep);
            }
            combined.push_str(caller_trimmed);
        }
        self.check_budget(0, combined.len() + attr_name.len() + 4)?;
        self.output.push(' ');
        self.output.push_str(attr_name);
        self.output.push('=');
        self.output.push(quote);
        self.output.push_str(&combined);
        self.output.push(quote);
        Ok(())
    }

    fn rewrite_single_attr(
        &mut self,
        el_name: &str,
        attr: &crate::html_parser::Attr<'a>,
    ) -> Result<()> {
        let is_custom = el_name.contains('-');
        let name = attr.name;

        if let Some(bool_name) = name.strip_prefix('?') {
            let Some(expr) = attr.value.and_then(HtmlParser::extract_single_handlebars) else {
                self.output.push(' ');
                self.output.push_str(attr.raw);
                return Ok(());
            };
            let cond = self.input.condition_parser.parse(expr)?;
            match self.rewrite_condition(&cond)? {
                RewrittenCond::Const(true) => {
                    self.output.push(' ');
                    if is_custom {
                        self.output.push_str(name);
                        self.output.push_str("=\"{{true}}\"");
                    } else {
                        self.output.push_str(bool_name);
                    }
                }
                RewrittenCond::Const(false) => {
                    if is_custom {
                        self.output.push(' ');
                        self.output.push_str(name);
                        self.output.push_str("=\"{{false}}\"");
                    }
                }
                RewrittenCond::Expr(rewritten) => {
                    let s = serialize_and_verify_condition(&rewritten, self.input.condition_parser)
                        .ok_or_else(|| {
                            fragment_call_error(
                                self.input.caller_tag,
                                self.input.callee_tag,
                                format!("invalid rewritten boolean condition on `{name}`"),
                            )
                        })?;
                    self.output.push(' ');
                    self.output.push_str(name);
                    self.output.push_str("=\"{{");
                    self.output.push_str(&s);
                    self.output.push_str("}}\"");
                }
            }
            return Ok(());
        }

        if let Some(prop_name) = name.strip_prefix(':') {
            let expr = attr
                .value
                .and_then(HtmlParser::extract_single_handlebars)
                .ok_or_else(|| {
                    fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!("invalid property binding `{name}`"),
                    )
                })?;
            if !is_custom {
                if let Some(spec) = native_property::resolve_native_property(el_name, prop_name) {
                    if spec.kind == NativePropertyKind::Boolean {
                        let cond = self.input.condition_parser.parse(expr)?;
                        match self.rewrite_condition(&cond)? {
                            RewrittenCond::Const(true) => {
                                self.output.push(' ');
                                self.output.push_str(name);
                                self.output.push_str("=\"{{true}}\"");
                            }
                            RewrittenCond::Const(false) => {
                                // Native boolean DOM properties (`checked`, `indeterminate`,
                                // `disabled`, `readOnly`, `selected`, `multiple`) default
                                // to `false`; omit dead constant-false bindings.
                            }
                            RewrittenCond::Expr(rewritten) => {
                                let s = serialize_and_verify_condition(
                                    &rewritten,
                                    self.input.condition_parser,
                                )
                                .ok_or_else(|| {
                                    fragment_call_error(
                                        self.input.caller_tag,
                                        self.input.callee_tag,
                                        format!("invalid rewritten property condition `{name}`"),
                                    )
                                })?;
                                self.output.push(' ');
                                self.output.push_str(name);
                                self.output.push_str("=\"{{");
                                self.output.push_str(&s);
                                self.output.push_str("}}\"");
                            }
                        }
                        return Ok(());
                    }
                }
            }
            if let Some(rewritten) = self.rewrite_path_opt(expr)? {
                self.output.push(' ');
                self.output.push_str(name);
                self.output.push_str("=\"{{");
                self.output.push_str(&rewritten);
                self.output.push_str("}}\"");
            } else if is_custom {
                return Err(fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    format!(
                        "omitted prop `{expr}` cannot be forwarded to nested component `<{el_name}>` via `{name}` without risking global state fallback; pass the prop explicitly or guard `<{el_name}>` with `<if>`"
                    ),
                ));
            }
            return Ok(());
        }

        if name.starts_with('@') {
            if crate::lazy::is_global_event_attr(name) {
                return Err(invalid_global_event_in_inline_fragment(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    name,
                ));
            }
            if let Some(raw_val) = attr.value {
                let quote = attr_quote(attr.raw);
                let rewritten = self.rewrite_event_handler_attr(raw_val, quote)?;
                self.output.push(' ');
                self.output.push_str(name);
                self.output.push('=');
                self.output.push(quote);
                self.output.push_str(&rewritten);
                self.output.push(quote);
                return Ok(());
            }
        }

        let Some(val) = attr.value else {
            self.output.push(' ');
            self.output.push_str(attr.raw);
            return Ok(());
        };
        if !HtmlParser::contains_handlebars(val) {
            self.output.push(' ');
            self.output.push_str(attr.raw);
            return Ok(());
        }

        // Whole-value attribute `attr="{{prop}}"`: omit on native HTML elements when
        // prop is omitted, but reject on nested custom elements so they cannot fall
        // back to same-named global state.
        if let Some(single) =
            HtmlParser::extract_single_handlebars(val).filter(|s| !s.starts_with('@'))
        {
            let (root, rest) = split_root(single);
            if !self.is_local_loop_var(root) && !self.input.attrs.prop_bindings.contains_key(root) {
                let _ = rest;
                if is_custom {
                    return Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!(
                            "omitted prop `{root}` cannot be forwarded to nested component `<{el_name}>` via `{name}` without risking global state fallback; pass the prop explicitly or guard `<{el_name}>` with `<if>`"
                        ),
                    ));
                }
                return Ok(());
            }
        }

        let quote = attr_quote(attr.raw);
        let mut buf = String::new();
        self.rewrite_attr_into(val, quote, &mut buf)?;
        self.output.push(' ');
        self.output.push_str(name);
        self.output.push('=');
        self.output.push(quote);
        self.output.push_str(&buf);
        self.output.push(quote);
        Ok(())
    }

    fn rewrite_text(&mut self, text: &str) -> Result<()> {
        // Prevent a literal `{` from a preceding slot or expansion from merging
        // with a leading `{` or `{{...}}` in the following fragment text.
        if self.output.ends_with('{') && text.starts_with('{') {
            self.check_budget(0, 5)?;
            let old_len = self.output.len();
            self.output.pop();
            self.output.push_str("&#123;");
            for (pos, _) in &mut self.style_sites {
                if *pos == old_len {
                    *pos += 5;
                }
            }
        }
        if !HtmlParser::contains_handlebars(text) {
            self.check_budget(0, text.len())?;
            self.output.push_str(text);
            return Ok(());
        }
        let bytes = text.as_bytes();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let Some(rel) = text[cursor..].find("{{") else {
                self.check_budget(0, text.len() - cursor)?;
                self.output.push_str(&text[cursor..]);
                break;
            };
            let start = cursor + rel;
            self.check_budget(0, start - cursor)?;
            self.output.push_str(&text[cursor..start]);
            let (expr, raw, after) = text_binding_at(text, start).ok_or_else(|| {
                fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    "unclosed `{{` in `<template w-inline>`".into(),
                )
            })?;
            let buf = std::mem::take(&mut self.output);
            let mut next = buf;
            self.emit_handlebars_into(expr, raw, None, &mut next)?;
            if next.ends_with('{') && bytes.get(after) == Some(&b'{') {
                next.pop();
                next.push_str("&#123;");
            }
            self.output = next;
            cursor = after;
        }
        Ok(())
    }

    fn rewrite_attr_into(&self, val: &str, quote: char, out: &mut String) -> Result<()> {
        let bytes = val.as_bytes();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let Some(rel) = val[cursor..].find("{{") else {
                self.check_budget(out.len(), val.len() - cursor)?;
                out.push_str(&val[cursor..]);
                break;
            };
            let start = cursor + rel;
            self.check_budget(out.len(), start - cursor)?;
            out.push_str(&val[cursor..start]);
            let end_idx = crate::i18n::binding_end(val, start + 2).ok_or_else(|| {
                fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    "unclosed `{{` in attribute".into(),
                )
            })?;
            let expr = val[start + 2..end_idx].trim();
            let after = end_idx + 2;
            self.emit_handlebars_into(expr, false, Some(quote), out)?;
            if out.ends_with('{') && bytes.get(after) == Some(&b'{') {
                out.pop();
                out.push_str("&#123;");
            }
            cursor = after;
        }
        Ok(())
    }

    fn emit_handlebars_into(
        &self,
        expr: &str,
        raw: bool,
        attr_quote: Option<char>,
        out: &mut String,
    ) -> Result<()> {
        if expr.starts_with('@') {
            return self.emit_message_marker_into(expr, raw, attr_quote, out);
        }
        let (root, rest) = split_root(expr);
        if self.is_local_loop_var(root) {
            if !raw && out.ends_with('{') {
                self.check_budget(out.len(), expr.len() + 11)?;
                out.pop();
                out.push_str("&#123;");
            } else {
                self.check_budget(out.len(), expr.len() + 6)?;
            }
            push_handlebars(out, expr, raw);
            return Ok(());
        }
        let Some(binding) = self.input.attrs.prop_bindings.get(root) else {
            // Strict lexical isolation: unpassed fragment prop evaluates to empty.
            return Ok(());
        };
        match binding {
            PropBinding::Path(target) => {
                self.check_no_capture(target)?;
                let rewritten = substitute_prop_path(root, target, rest).ok_or_else(|| {
                    fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!("cannot traverse `{expr}` through bound path `{target}`"),
                    )
                })?;
                if !raw && out.ends_with('{') {
                    self.check_budget(out.len(), rewritten.len() + 11)?;
                    out.pop();
                    out.push_str("&#123;");
                } else {
                    self.check_budget(out.len(), rewritten.len() + 6)?;
                }
                push_handlebars(out, &rewritten, raw);
                Ok(())
            }
            PropBinding::StaticString(lit) => {
                if rest.is_some() {
                    return Ok(());
                }
                if raw {
                    return Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!(
                            "static prop `{root}` cannot be substituted into raw HTML `{{{{{{{expr}}}}}}}`; bind a state path or project markup through `<slot>`"
                        ),
                    ));
                }
                self.check_budget(out.len(), lit.len())?;
                match attr_quote {
                    Some(q) => push_attr_escaped(out, lit, q),
                    None => push_text_escaped(out, lit),
                }
                self.check_budget(out.len(), 0)?;
                Ok(())
            }
            PropBinding::MixedTemplate(tmpl) => {
                if raw || rest.is_some() {
                    return Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!("mixed template prop `{root}` cannot be used as raw HTML or object path"),
                    ));
                }
                self.check_budget(out.len(), tmpl.len())?;
                self.emit_mixed_template_into(tmpl, attr_quote, out)?;
                self.check_budget(out.len(), 0)?;
                Ok(())
            }
            PropBinding::BareBoolean => {
                if rest.is_none() {
                    self.check_budget(out.len(), 4)?;
                    out.push_str("true");
                }
                Ok(())
            }
            PropBinding::BooleanCond(_) | PropBinding::AmbiguousHostAttr => Err(fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                format!("boolean prop `{root}` cannot be interpolated as text; use `<if>` or `?attr`"),
            )),
        }
    }

    fn rewrite_path_opt(&self, path: &str) -> Result<Option<String>> {
        let (root, rest) = split_root(path);
        if self.is_local_loop_var(root) {
            return Ok(Some(path.to_string()));
        }
        let Some(binding) = self.input.attrs.prop_bindings.get(root) else {
            return Ok(None);
        };
        match binding {
            PropBinding::Path(target) => {
                self.check_no_capture(target)?;
                substitute_prop_path(root, target, rest)
                    .map(Some)
                    .ok_or_else(|| {
                        fragment_call_error(
                            self.input.caller_tag,
                            self.input.callee_tag,
                            format!("cannot rewrite `{path}` with `{target}`"),
                        )
                    })
            }
            _ => Err(fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                format!("prop `{root}` must be bound as `{{{{path}}}}`"),
            )),
        }
    }

    fn rewrite_condition(&self, root_expr: &ConditionExpr) -> Result<RewrittenCond> {
        enum CondOp<'b> {
            Visit(&'b ConditionExpr),
            Not,
            Compound(LogicalOperator),
        }
        let root_is_sole_id = matches!(root_expr.expr.as_ref(), Some(Expr::Identifier(_)));
        let mut stack = vec![CondOp::Visit(root_expr)];
        let mut values: Vec<FragCond> = Vec::new();

        while let Some(op) = stack.pop() {
            match op {
                CondOp::Visit(node) => match node.expr.as_ref() {
                    Some(Expr::Identifier(id)) => {
                        values.push(FragCond::from_rewritten(
                            self.rewrite_cond_id(&id.value, root_is_sole_id)?,
                        ));
                    }
                    Some(Expr::Predicate(pred)) => {
                        let cmp = ComparisonOperator::try_from(pred.operator).map_err(|_| {
                            fragment_call_error(
                                self.input.caller_tag,
                                self.input.callee_tag,
                                "invalid comparison operator".into(),
                            )
                        })?;
                        values.push(self.rewrite_predicate(&pred.left, cmp, &pred.right)?);
                    }
                    Some(Expr::Not(not)) => {
                        if let Some(inner) = not.condition.as_deref() {
                            stack.push(CondOp::Not);
                            stack.push(CondOp::Visit(inner));
                        }
                    }
                    Some(Expr::Compound(comp)) => {
                        let log = LogicalOperator::try_from(comp.op).map_err(|_| {
                            fragment_call_error(
                                self.input.caller_tag,
                                self.input.callee_tag,
                                "invalid logical operator".into(),
                            )
                        })?;
                        if let (Some(l), Some(r)) = (comp.left.as_deref(), comp.right.as_deref()) {
                            stack.push(CondOp::Compound(log));
                            stack.push(CondOp::Visit(r));
                            stack.push(CondOp::Visit(l));
                        }
                    }
                    None => values.push(FragCond::Const(false)),
                },
                CondOp::Not => {
                    if let Some(v) = values.pop() {
                        values.push(match v {
                            FragCond::Const(b) => FragCond::Const(!b),
                            FragCond::Expr(e) => FragCond::Expr(ConditionExpr::negated(e)),
                            FragCond::MissingFail => FragCond::MissingFail,
                        });
                    }
                }
                CondOp::Compound(op) => {
                    if let (Some(r), Some(l)) = (values.pop(), values.pop()) {
                        let folded = fold_frag_compound(l, op, r).ok_or_else(|| {
                            fragment_call_error(
                                self.input.caller_tag,
                                self.input.callee_tag,
                                "cannot statically fold compound `<if>` condition combining a fallible comparison with a static or omitted prop".into(),
                            )
                        })?;
                        values.push(folded);
                    }
                }
            }
        }
        let result = match values.pop().unwrap_or(FragCond::Const(false)) {
            FragCond::Const(b) => RewrittenCond::Const(b),
            FragCond::MissingFail => RewrittenCond::Const(false),
            FragCond::Expr(expr) => {
                validate_runtime_condition(&expr).map_err(|msg| {
                    fragment_call_error(self.input.caller_tag, self.input.callee_tag, msg)
                })?;
                RewrittenCond::Expr(expr)
            }
        };
        Ok(result)
    }

    fn rewrite_cond_id(&self, path: &str, is_sole_root: bool) -> Result<RewrittenCond> {
        if path == "true" {
            return Ok(RewrittenCond::Const(true));
        }
        if path == "false" {
            return Ok(RewrittenCond::Const(false));
        }
        let (root, rest) = split_root(path);
        if self.is_local_loop_var(root) {
            return Ok(RewrittenCond::Expr(ConditionExpr::identifier(path)));
        }
        let Some(binding) = self.input.attrs.prop_bindings.get(root) else {
            return Ok(RewrittenCond::Const(false));
        };
        match binding {
            PropBinding::Path(target) => {
                self.check_no_capture(target)?;
                let rewritten = substitute_prop_path(root, target, rest).ok_or_else(|| {
                    fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!("cannot rewrite condition `{path}`"),
                    )
                })?;
                if !is_valid_condition_path(&rewritten) {
                    return Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!("invalid condition path `{rewritten}`"),
                    ));
                }
                Ok(RewrittenCond::Expr(ConditionExpr::identifier(rewritten)))
            }
            PropBinding::StaticString(lit) => {
                Ok(RewrittenCond::Const(rest.is_none() && !lit.is_empty()))
            }
            PropBinding::MixedTemplate(tmpl) => {
                if rest.is_some() {
                    return Ok(RewrittenCond::Const(false));
                }
                self.check_template_str_no_capture(tmpl)?;
                if mixed_template_has_static_content(tmpl) {
                    Ok(RewrittenCond::Const(true))
                } else {
                    Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!(
                            "mixed template prop `{root}` without static text cannot be folded into a boolean condition; bind a single path or boolean `?prop`"
                        ),
                    ))
                }
            }
            PropBinding::BareBoolean => Ok(RewrittenCond::Const(rest.is_none())),
            PropBinding::BooleanCond(cond) => {
                if rest.is_some() {
                    return Ok(RewrittenCond::Const(false));
                }
                self.check_cond_no_capture(cond)?;
                if !is_sole_root && !expr_cannot_fail(cond) {
                    return Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!(
                            "boolean prop `{root}` carries a fallible comparison predicate and cannot be negated or compounded inside `<template w-inline>` without altering missing-value semantics"
                        ),
                    ));
                }
                Ok(RewrittenCond::Expr(cond.clone()))
            }
            PropBinding::AmbiguousHostAttr => Ok(RewrittenCond::Const(false)),
        }
    }

    fn rewrite_predicate(
        &self,
        left: &str,
        op: ComparisonOperator,
        right: &str,
    ) -> Result<FragCond> {
        let (l_root, l_rest) = split_root(left);
        if !self.is_local_loop_var(l_root) {
            match self.input.attrs.prop_bindings.get(l_root) {
                None => return Ok(FragCond::MissingFail),
                Some(PropBinding::StaticString(lit)) if l_rest.is_none() => {
                    return self.fold_static_left_predicate(lit, op, right);
                }
                _ => {}
            }
        }
        let Some(new_left) = self.rewrite_path_opt(left)? else {
            return Ok(FragCond::MissingFail);
        };
        let new_right = match PredicateOperand::classify(right) {
            PredicateOperand::Path(rpath) => {
                let (r_root, r_rest) = split_root(rpath);
                if !self.is_local_loop_var(r_root) {
                    if let Some(PropBinding::StaticString(lit)) =
                        self.input.attrs.prop_bindings.get(r_root)
                    {
                        if r_rest.is_some() {
                            return Ok(FragCond::MissingFail);
                        }
                        format_condition_string_literal(lit).ok_or_else(|| {
                            fragment_call_error(
                                self.input.caller_tag,
                                self.input.callee_tag,
                                "cannot quote static literal".into(),
                            )
                        })?
                    } else {
                        let Some(rewritten) = self.rewrite_path_opt(rpath)? else {
                            return Ok(FragCond::MissingFail);
                        };
                        rewritten
                    }
                } else {
                    rpath.to_string()
                }
            }
            PredicateOperand::Invalid => return Ok(FragCond::MissingFail),
            _ => right.to_string(),
        };
        Ok(FragCond::Expr(ConditionExpr::predicate(
            new_left, op, new_right,
        )))
    }

    fn fold_static_left_predicate(
        &self,
        lit: &str,
        op: ComparisonOperator,
        right: &str,
    ) -> Result<FragCond> {
        match PredicateOperand::classify(right) {
            PredicateOperand::String(r_str) => Ok(compare_static_strings_cond(lit, op, r_str)),
            PredicateOperand::Integer(n) => Ok(match op {
                ComparisonOperator::Equal => FragCond::Const(false),
                ComparisonOperator::NotEqual => FragCond::Const(true),
                _ => match lit.parse::<f64>() {
                    Ok(a) if a.is_finite() => FragCond::Const(eval_ordered_f64(a, op, n as f64)),
                    _ => FragCond::MissingFail,
                },
            }),
            PredicateOperand::Uint(n) => Ok(match op {
                ComparisonOperator::Equal => FragCond::Const(false),
                ComparisonOperator::NotEqual => FragCond::Const(true),
                _ => match lit.parse::<f64>() {
                    Ok(a) if a.is_finite() => FragCond::Const(eval_ordered_f64(a, op, n as f64)),
                    _ => FragCond::MissingFail,
                },
            }),
            PredicateOperand::Float(n) => Ok(match op {
                ComparisonOperator::Equal => FragCond::Const(false),
                ComparisonOperator::NotEqual => FragCond::Const(true),
                _ => match lit.parse::<f64>() {
                    Ok(a) if a.is_finite() && n.is_finite() => {
                        FragCond::Const(eval_ordered_f64(a, op, n))
                    }
                    _ => FragCond::MissingFail,
                },
            }),
            PredicateOperand::Bool(b) => Ok(match op {
                ComparisonOperator::Equal => FragCond::Const(false),
                ComparisonOperator::NotEqual => FragCond::Const(true),
                _ => match lit.parse::<f64>() {
                    Ok(a) if a.is_finite() => {
                        FragCond::Const(eval_ordered_f64(a, op, if b { 1.0 } else { 0.0 }))
                    }
                    _ => FragCond::MissingFail,
                },
            }),
            PredicateOperand::Path(rpath) => {
                let (r_root, r_rest) = split_root(rpath);
                if !self.is_local_loop_var(r_root) {
                    match self.input.attrs.prop_bindings.get(r_root) {
                        None => return Ok(FragCond::MissingFail),
                        Some(PropBinding::StaticString(r_lit)) => {
                            if r_rest.is_some() {
                                return Ok(FragCond::MissingFail);
                            }
                            return Ok(compare_static_strings_cond(lit, op, r_lit));
                        }
                        _ => {}
                    }
                }
                let Some(new_r) = self.rewrite_path_opt(rpath)? else {
                    return Ok(FragCond::MissingFail);
                };
                match op {
                    ComparisonOperator::Equal | ComparisonOperator::NotEqual => {
                        let quoted = format_condition_string_literal(lit).ok_or_else(|| {
                            fragment_call_error(
                                self.input.caller_tag,
                                self.input.callee_tag,
                                "cannot quote static literal in condition".into(),
                            )
                        })?;
                        Ok(FragCond::Expr(ConditionExpr::predicate(new_r, op, quoted)))
                    }
                    _ => match lit.parse::<f64>() {
                        Ok(a) if a.is_finite() => {
                            let canonical = canonical_condition_number(a).ok_or_else(|| {
                                fragment_call_error(
                                    self.input.caller_tag,
                                    self.input.callee_tag,
                                    format!(
                                        "cannot emit canonical numeric literal for `{lit}` in condition"
                                    ),
                                )
                            })?;
                            let flipped = flip_ordered_op(op);
                            Ok(FragCond::Expr(ConditionExpr::predicate(
                                new_r, flipped, canonical,
                            )))
                        }
                        _ => Ok(FragCond::MissingFail),
                    },
                }
            }
            PredicateOperand::Invalid => Ok(FragCond::MissingFail),
        }
    }

    fn emit_mixed_template_into(
        &self,
        tmpl: &str,
        attr_quote: Option<char>,
        out: &mut String,
    ) -> Result<()> {
        let bytes = tmpl.as_bytes();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let Some(rel) = tmpl[cursor..].find("{{") else {
                emit_decoded_literal(&tmpl[cursor..], attr_quote, out);
                break;
            };
            let start = cursor + rel;
            if start > cursor {
                emit_decoded_literal(&tmpl[cursor..start], attr_quote, out);
            }
            if bytes.get(start + 2) == Some(&b'{') {
                return Err(fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    "raw `{{{...}}}` is not allowed inside a mixed template prop".into(),
                ));
            }
            let end_idx = crate::i18n::binding_end(tmpl, start + 2).ok_or_else(|| {
                fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    "unclosed `{{` in mixed template prop".into(),
                )
            })?;
            let expr = tmpl[start + 2..end_idx].trim();
            // Escape a trailing decoded `{` before appending `{{expr}}` so
            // `&#123;{{expr}}&#125;` never merges into raw HTML `{{{expr}}}`.
            if out.ends_with('{') {
                out.pop();
                out.push_str("&#123;");
            }
            if expr.starts_with('@') {
                let msg = crate::i18n::parse_marker(expr)?;
                for path in msg.paths() {
                    self.check_no_capture(path)?;
                }
                crate::i18n::format_marker_for_quote(&msg, attr_quote, out);
            } else {
                self.check_no_capture(expr)?;
                push_handlebars(out, expr, false);
            }
            cursor = end_idx + 2;
        }
        Ok(())
    }

    fn emit_message_marker_into(
        &self,
        expr: &str,
        raw: bool,
        attr_quote: Option<char>,
        out: &mut String,
    ) -> Result<()> {
        if raw {
            return Err(crate::i18n::raw_message_error(expr));
        }
        let mut msg = crate::i18n::parse_marker(expr)?;
        for arg in &mut msg.args {
            let webui_protocol::i18n::MessageValue::Path(path) = &arg.value else {
                continue;
            };
            let (root, rest) = split_root(path);
            if self.is_local_loop_var(root) {
                continue;
            }
            let Some(binding) = self.input.attrs.prop_bindings.get(root) else {
                // Strict lexical isolation: unpassed prop becomes empty literal,
                // never reading caller scope state.
                arg.value = webui_protocol::i18n::MessageValue::Text(String::new());
                continue;
            };
            arg.value = self.rewrite_message_prop_binding(root, rest, binding)?;
        }
        if out.ends_with('{') {
            self.check_budget(out.len(), 5)?;
            out.pop();
            out.push_str("&#123;");
        }
        let before = out.len();
        crate::i18n::format_marker_for_quote(&msg, attr_quote, out);
        self.check_budget(before, out.len() - before)?;
        Ok(())
    }

    fn rewrite_message_prop_binding(
        &self,
        root: &str,
        rest: Option<&str>,
        binding: &PropBinding,
    ) -> Result<webui_protocol::i18n::MessageValue> {
        use webui_protocol::i18n::MessageValue;
        match binding {
            PropBinding::Path(target) => {
                self.check_no_capture(target)?;
                let rewritten = substitute_prop_path(root, target, rest).ok_or_else(|| {
                    fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!("cannot traverse `{root}` through bound path `{target}`"),
                    )
                })?;
                Ok(MessageValue::Path(rewritten))
            }
            PropBinding::StaticString(lit) => Ok(match rest {
                None => MessageValue::Text(lit.clone()),
                // WebUI string length is the UTF-8 byte count, including for plural selectors.
                Some("length") => MessageValue::Number(lit.len().to_string()),
                Some(_) => MessageValue::Text(String::new()),
            }),
            PropBinding::BareBoolean => {
                if rest.is_some() {
                    Ok(MessageValue::Text(String::new()))
                } else {
                    Ok(MessageValue::Text("true".to_string()))
                }
            }
            PropBinding::MixedTemplate(_)
            | PropBinding::BooleanCond(_)
            | PropBinding::AmbiguousHostAttr => Err(fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                format!("prop `{root}` cannot be passed as a localized message argument; bind a state path or static literal"),
            )),
        }
    }

    fn rewrite_event_handler_attr(&self, raw_val: &str, attr_q: char) -> Result<String> {
        let decoded = html_escape::decode_html_entities(raw_val);
        let trimmed = decoded.trim();
        let (has_braces, inner) = match trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
        {
            Some(s) => (true, s.trim()),
            None => (false, trimmed),
        };
        let Some(open) = inner.find('(') else {
            return Ok(raw_val.to_string());
        };
        if !inner.ends_with(')') {
            return Ok(raw_val.to_string());
        }
        let handler_name = inner[..open].trim();
        let raw_args = inner[open + 1..inner.len() - 1].trim();
        if raw_args.is_empty() {
            return Ok(raw_val.to_string());
        }
        let Some(parts) = split_event_args_slice(raw_args) else {
            return Ok(raw_val.to_string());
        };
        let mut out = String::with_capacity(raw_val.len() + 16);
        if has_braces {
            out.push('{');
        }
        out.push_str(handler_name);
        out.push('(');
        for (i, raw_arg) in parts.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let arg = raw_arg.trim();
            if arg == "e"
                || arg == "$event"
                || matches!(arg, "true" | "false" | "null")
                || is_quoted_or_numeric_event_arg(arg)
            {
                push_attr_escaped(&mut out, arg, attr_q);
                continue;
            }
            if !is_valid_state_path(arg) {
                // Preserve malformed/non-path event expressions verbatim so
                // the downstream event parser reports `invalid-event-handler`
                // instead of silently turning `count + 1` or `other()` into `null`.
                push_attr_escaped(&mut out, arg, attr_q);
                continue;
            }
            let (root, rest) = split_root(arg);
            if self.is_local_loop_var(root) {
                out.push_str(arg);
                continue;
            }
            let Some(binding) = self.input.attrs.prop_bindings.get(root) else {
                // Omitted prop in fragment event arg -> `null` (never leak caller scope).
                out.push_str("null");
                continue;
            };
            match binding {
                PropBinding::Path(target) => {
                    self.check_no_capture(target)?;
                    let rewritten = substitute_prop_path(root, target, rest).ok_or_else(|| {
                        fragment_call_error(
                            self.input.caller_tag,
                            self.input.callee_tag,
                            format!("cannot rewrite event argument `{arg}` through `{target}`"),
                        )
                    })?;
                    if matches!(
                        rewritten.as_str(),
                        "e" | "$event" | "true" | "false" | "null"
                    ) {
                        return Err(fragment_call_error(
                            self.input.caller_tag,
                            self.input.callee_tag,
                            format!(
                                "forwarded prop `{root}` resolves to reserved `@event` token `{rewritten}`; rename the caller state/loop variable or pass a nested field"
                            ),
                        ));
                    }
                    out.push_str(&rewritten);
                }
                PropBinding::StaticString(lit) if rest.is_none() => {
                    self.check_budget(out.len(), lit.len() + 2)?;
                    push_js_event_string_literal(lit, attr_q, &mut out)?;
                    self.check_budget(out.len(), 0)?;
                }
                PropBinding::BareBoolean if rest.is_none() => out.push_str("true"),
                _ => {
                    return Err(fragment_call_error(
                        self.input.caller_tag,
                        self.input.callee_tag,
                        format!(
                            "prop `{root}` cannot be forwarded as an `@event` argument inside `<template w-inline>`"
                        ),
                    ));
                }
            }
        }
        out.push(')');
        if has_braces {
            out.push('}');
        }
        Ok(out)
    }

    fn is_local_loop_var(&self, name: &str) -> bool {
        self.local_loop_vars.iter().any(|v| v == name)
    }

    fn check_no_capture(&self, target_path: &str) -> Result<()> {
        let (root, _) = split_root(target_path);
        if self.is_local_loop_var(root) {
            return Err(fragment_call_error(
                self.input.caller_tag,
                self.input.callee_tag,
                format!("bound path `{target_path}` collides with inner `<for>` variable `{root}`"),
            ));
        }
        Ok(())
    }

    fn check_cond_no_capture(&self, cond: &ConditionExpr) -> Result<()> {
        let mut roots = BTreeSet::new();
        collect_condition_roots(cond, &[], &mut roots);
        self.check_root_set_no_capture(&roots)
    }

    fn check_template_str_no_capture(&self, tmpl: &str) -> Result<()> {
        let mut roots = BTreeSet::new();
        if collect_handlebars_roots(tmpl, &[], &mut roots).is_some() {
            self.check_root_set_no_capture(&roots)?;
        }
        Ok(())
    }

    fn check_root_set_no_capture(&self, roots: &BTreeSet<String>) -> Result<()> {
        for root in roots {
            if self.is_local_loop_var(root) {
                return Err(fragment_call_error(
                    self.input.caller_tag,
                    self.input.callee_tag,
                    format!("caller expression root `{root}` collides with inner `<for>` variable"),
                ));
            }
        }
        Ok(())
    }
}

fn eval_ordered_f64(a: f64, op: ComparisonOperator, b: f64) -> bool {
    match op {
        ComparisonOperator::GreaterThan => a > b,
        ComparisonOperator::LessThan => a < b,
        ComparisonOperator::GreaterThanOrEqual => a >= b,
        ComparisonOperator::LessThanOrEqual => a <= b,
        _ => false,
    }
}

fn flip_ordered_op(op: ComparisonOperator) -> ComparisonOperator {
    match op {
        ComparisonOperator::GreaterThan => ComparisonOperator::LessThan,
        ComparisonOperator::LessThan => ComparisonOperator::GreaterThan,
        ComparisonOperator::GreaterThanOrEqual => ComparisonOperator::LessThanOrEqual,
        ComparisonOperator::LessThanOrEqual => ComparisonOperator::GreaterThanOrEqual,
        other => other,
    }
}

fn emit_decoded_literal(raw_segment: &str, attr_quote: Option<char>, out: &mut String) {
    let decoded = html_escape::decode_html_entities(raw_segment);
    match attr_quote {
        Some(q) => push_attr_escaped(out, &decoded, q),
        None => push_text_escaped(out, &decoded),
    }
}

fn escape_attr_quote_preserving_handlebars(input: &str, quote: char, out: &mut String) {
    let mut cursor = 0usize;
    while cursor < input.len() {
        let Some(rel) = input[cursor..].find("{{") else {
            push_quote_escaped(&input[cursor..], quote, out);
            break;
        };
        let start = cursor + rel;
        push_quote_escaped(&input[cursor..start], quote, out);
        if let Some(close_rel) = input[start + 2..].find("}}") {
            let end = start + 2 + close_rel + 2;
            out.push_str(&input[start..end]);
            cursor = end;
        } else {
            push_quote_escaped(&input[start..], quote, out);
            break;
        }
    }
}

fn push_quote_escaped(s: &str, quote: char, out: &mut String) {
    for ch in s.chars() {
        if ch == '"' && quote == '"' {
            out.push_str("&quot;");
        } else if ch == '\'' && quote == '\'' {
            out.push_str("&#39;");
        } else {
            out.push(ch);
        }
    }
}

fn mixed_template_has_static_content(tmpl: &str) -> bool {
    let mut cursor = 0usize;
    while cursor < tmpl.len() {
        let Some(rel) = tmpl[cursor..].find("{{") else {
            return !html_escape::decode_html_entities(&tmpl[cursor..]).is_empty();
        };
        if rel > 0 && !html_escape::decode_html_entities(&tmpl[cursor..cursor + rel]).is_empty() {
            return true;
        }
        let Some(close_rel) = tmpl[cursor + rel + 2..].find("}}") else {
            return true;
        };
        cursor += rel + 2 + close_rel + 2;
    }
    false
}

fn collect_event_handler_roots(raw_val: &str, loop_vars: &[String], roots: &mut BTreeSet<String>) {
    let decoded = html_escape::decode_html_entities(raw_val);
    let trimmed = decoded.trim();
    let inner = trimmed
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(trimmed)
        .trim();
    let Some(open) = inner.find('(') else {
        return;
    };
    if !inner.ends_with(')') {
        return;
    }
    let raw_args = inner[open + 1..inner.len() - 1].trim();
    if raw_args.is_empty() {
        return;
    }
    let Some(parts) = split_event_args_slice(raw_args) else {
        return;
    };
    for part in parts {
        let arg = part.trim();
        if arg.is_empty()
            || arg == "e"
            || arg == "$event"
            || matches!(arg, "true" | "false" | "null")
            || is_quoted_or_numeric_event_arg(arg)
        {
            continue;
        }
        record_path_root(arg, loop_vars, roots);
    }
}

fn split_event_args_slice(raw_args: &str) -> Option<Vec<&str>> {
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (idx, byte) in raw_args.bytes().enumerate() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
                continue;
            }
            if byte == b'\\' {
                escaped = true;
                continue;
            }
            if byte == q {
                quote = None;
            }
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
            continue;
        }
        if byte == b',' {
            args.push(&raw_args[start..idx]);
            start = idx + 1;
        }
    }
    if quote.is_some() || escaped {
        return None;
    }
    args.push(&raw_args[start..]);
    Some(args)
}

fn is_quoted_or_numeric_event_arg(arg: &str) -> bool {
    let bytes = arg.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'))
    {
        return true;
    }
    !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E'))
        && arg.parse::<f64>().is_ok()
}

enum FragCond {
    Const(bool),
    Expr(ConditionExpr),
    /// Comparison with a missing/omitted operand that errors with `MissingValue`
    /// in `webui-expressions` (aborts `Not` and compound evaluation unless a
    /// preceding left operand short-circuits).
    MissingFail,
}

impl FragCond {
    fn from_rewritten(value: RewrittenCond) -> Self {
        match value {
            RewrittenCond::Const(b) => Self::Const(b),
            RewrittenCond::Expr(e) => Self::Expr(e),
        }
    }
}

fn fold_frag_compound(left: FragCond, op: LogicalOperator, right: FragCond) -> Option<FragCond> {
    match (op, left, right) {
        (LogicalOperator::Unspecified, _, _) => None,
        (_, FragCond::MissingFail, _) => Some(FragCond::MissingFail),
        (LogicalOperator::And, FragCond::Const(false), FragCond::MissingFail) => {
            Some(FragCond::Const(false))
        }
        (LogicalOperator::Or, FragCond::Const(true), FragCond::MissingFail) => {
            Some(FragCond::Const(true))
        }
        (LogicalOperator::And, FragCond::Const(true), FragCond::MissingFail)
        | (LogicalOperator::Or, FragCond::Const(false), FragCond::MissingFail) => {
            Some(FragCond::MissingFail)
        }
        (_, FragCond::Expr(_), FragCond::MissingFail) => None,
        (op, l, r) => {
            let l_rw = match l {
                FragCond::Const(b) => RewrittenCond::Const(b),
                FragCond::Expr(e) => RewrittenCond::Expr(e),
                FragCond::MissingFail => return Some(FragCond::MissingFail),
            };
            let r_rw = match r {
                FragCond::Const(b) => RewrittenCond::Const(b),
                FragCond::Expr(e) => RewrittenCond::Expr(e),
                FragCond::MissingFail => return None,
            };
            fold_compound(l_rw, op, r_rw).map(FragCond::from_rewritten)
        }
    }
}

fn compare_static_strings_cond(left: &str, op: ComparisonOperator, right: &str) -> FragCond {
    match op {
        ComparisonOperator::Equal => FragCond::Const(left == right),
        ComparisonOperator::NotEqual => FragCond::Const(left != right),
        _ => match (left.parse::<f64>(), right.parse::<f64>()) {
            (Ok(a), Ok(b)) if a.is_finite() && b.is_finite() => {
                FragCond::Const(eval_ordered_f64(a, op, b))
            }
            _ => FragCond::MissingFail,
        },
    }
}

fn canonical_condition_number(value: f64) -> Option<String> {
    let normalized = if value == 0.0 { 0.0 } else { value };
    let text = normalized.to_string();
    matches!(
        PredicateOperand::classify(&text),
        PredicateOperand::Integer(_) | PredicateOperand::Uint(_) | PredicateOperand::Float(_)
    )
    .then_some(text)
}

/// Mirror `webui-expressions`'s runtime grammar guard (at most 5 logical
/// operators and no mixed `&&` / `||`) so splicing a `?prop` `BooleanCond`
/// into a fragment `<if>` never produces a condition that fails SSR at runtime.
fn validate_runtime_condition(root: &ConditionExpr) -> std::result::Result<(), String> {
    let mut stack = vec![root];
    let mut logical_ops = 0usize;
    let mut seen_and = false;
    let mut seen_or = false;
    while let Some(node) = stack.pop() {
        match node.expr.as_ref() {
            Some(Expr::Compound(comp)) => {
                logical_ops += 1;
                match LogicalOperator::try_from(comp.op) {
                    Ok(LogicalOperator::And) => seen_and = true,
                    Ok(LogicalOperator::Or) => seen_or = true,
                    _ => {}
                }
                if let Some(r) = comp.right.as_deref() {
                    stack.push(r);
                }
                if let Some(l) = comp.left.as_deref() {
                    stack.push(l);
                }
            }
            Some(Expr::Not(not)) => {
                if let Some(inner) = not.condition.as_deref() {
                    stack.push(inner);
                }
            }
            _ => {}
        }
    }
    if logical_ops > 5 {
        return Err(format!(
            "expanded `<if>` condition exceeds the 5-operator runtime limit ({logical_ops} operators)"
        ));
    }
    if seen_and && seen_or {
        return Err(
            "expanded `<if>` condition mixes `&&` and `||` operators after splicing a `?prop` condition"
                .to_string(),
        );
    }
    Ok(())
}

fn push_js_event_string_literal(lit: &str, attr_q: char, out: &mut String) -> Result<()> {
    let q = if attr_q == '"' { '\'' } else { '"' };
    out.push(q);
    for ch in lit.chars() {
        if ch == q || ch == '\\' {
            out.push('\\');
            out.push(ch);
        } else if ch == '&' {
            out.push_str("&amp;");
        } else if ch == '<' {
            out.push_str("&lt;");
        } else if ch == '>' {
            out.push_str("&gt;");
        } else if ch == attr_q {
            if attr_q == '"' {
                out.push_str("&quot;");
            } else {
                out.push_str("&#39;");
            }
        } else {
            out.push(ch);
        }
    }
    out.push(q);
    Ok(())
}

#[cold]
#[inline(never)]
fn invalid_global_event_in_inline_fragment(
    caller_tag: &str,
    callee_tag: &str,
    attr_name: &str,
) -> ParserError {
    Diagnostic::error(format!(
        "global event listener `{attr_name}` is not supported in `<template w-inline>` fragment <{callee_tag}>"
    ))
    .code(codes::INVALID_GLOBAL_EVENT)
    .component(caller_tag)
    .element(callee_tag)
    .snippet(attr_name)
    .help(
        "place `@window:*` or `@document:*` on the owning scripted component's root `<template>` or an `<if>` block instead of inside or on a `<template w-inline>` fragment",
    )
    .into()
}

#[cold]
#[inline(never)]
fn fragment_call_error(caller_tag: &str, callee_tag: &str, title: String) -> ParserError {
    Diagnostic::error(title)
        .code(codes::INVALID_INLINE_FRAGMENT)
        .component(caller_tag)
        .element(callee_tag)
        .help(format!(
            "check the attributes passed to `<{callee_tag}>` or its `<template w-inline>` body"
        ))
        .into()
}

#[cold]
#[inline(never)]
fn ambiguous_target_error(caller_tag: &str, callee_tag: &str) -> ParserError {
    Diagnostic::error(format!(
        "<{callee_tag}> has multiple root elements and no `w-attrs` target for passthrough attributes"
    ))
    .code(codes::AMBIGUOUS_FRAGMENT_ATTR_TARGET)
    .component(caller_tag)
    .element(callee_tag)
    .help(format!(
        "add `w-attrs` to the inner element inside `{callee_tag}.html` that should receive HTML attributes, `@event`s, and `w-ref`, or wrap `{callee_tag}.html` in a single root element"
    ))
    .into()
}
