// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative HTML and expression rewriter for compile-time inlining of pure
//! Light-DOM scriptless leaf components.
//!
//! All traversals use explicit stacks (zero recursion, zero regex). Any
//! expression or prop binding that cannot be rewritten with 100% semantic
//! equivalence returns `None`, allowing the planner to fall back cleanly to
//! non-inlined component compilation (all-or-nothing per tag).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;

use webui_protocol::condition_expr::Expr;
use webui_protocol::{ComparisonOperator, ConditionExpr, LogicalOperator, PredicateOperand};

use crate::html_parser::{Element, Event, Walker};
use crate::native_property::{self, NativePropertyKind};
use crate::plugin::webui::MarkupNamespace;
use crate::{ConditionParser, HtmlParser};

/// One call-site attribute mapped onto a component's camelCase prop name.
#[derive(Debug, Clone)]
pub(crate) enum PropBinding {
    /// Whole-value state path from `:prop="{{expr}}"` or `prop="{{expr}}"`.
    Path(String),
    /// Static literal attribute value (HTML entities already decoded).
    StaticString(String),
    /// Mixed static + dynamic template attribute value (e.g. `Hello {{name}}`).
    MixedTemplate(String),
    /// Boolean attribute condition from `?prop="{{cond}}"`.
    BooleanCond(ConditionExpr),
    /// Bare boolean attribute with no value (e.g. `<my-leaf active>`).
    BareBoolean,
    /// Host-only attribute (`id`/`slot`/`part`) whose SSR vs client forwarding
    /// differs if referenced inside the leaf template.
    AmbiguousHostAttr,
}

/// Call-site host attributes parsed for inlining.
pub(crate) struct ParsedCallSite {
    /// Reconstructed opening tag attributes (all non-`:` host attributes kept
    /// verbatim; `:complex` attributes stripped).
    pub(crate) host_attrs_html: String,
    /// CamelCase prop name -> binding kind.
    pub(crate) bindings: HashMap<String, PropBinding>,
    /// True if any `:complex` binding was present on the host tag.
    pub(crate) has_complex_binding: bool,
}

/// Parent lexical context at one call site, used for soundness checks.
pub(crate) struct CallSiteScope<'a> {
    /// Loop item variables from `<for>` directives enclosing the call site.
    pub(crate) enclosing_loop_vars: &'a [String],
    /// Whether the enclosing parent component has an authored JS/TS module.
    pub(crate) parent_is_scripted: bool,
    /// Prop names / template roots visible in a scriptless parent component
    /// (empty when `parent_is_scripted` is true, since unpassed roots are
    /// rejected unconditionally in scripted parents).
    pub(crate) parent_shadowed_roots: &'a HashSet<String>,
}

/// Pre-prepared body of an eligible leaf component.
pub(crate) struct InlineBody<'a> {
    pub(crate) tag_name: &'a str,
    pub(crate) html: &'a str,
    pub(crate) has_css: bool,
    pub(crate) inlined_host_offsets: &'a [usize],
    pub(crate) inlined_style_sites: &'a [(usize, String)],
    pub(crate) inlined_tags: &'a [String],
}

/// Result of expanding one call site `<c-tag ...>...</c-tag>`.
pub(crate) struct ExpandedCallSite {
    pub(crate) html: String,
    /// Byte offsets relative to the start of `html` for every inlined host tag.
    pub(crate) host_offsets: Vec<usize>,
    /// `(relative_byte_offset, css_tag)` pairs in exact cascade order.
    pub(crate) style_sites: Vec<(usize, String)>,
    /// Leaf tags inlined within this expansion (including the outer leaf).
    pub(crate) inlined_tags: Vec<String>,
}

/// Parse a component call site's opening tag attributes.
///
/// Returns `None` if the call site carries any disqualifying attribute
/// (`w-*`, duplicate attributes, blocked complex properties, or malformed
/// bindings).
pub(crate) fn parse_call_site_attrs(
    element: &Element<'_>,
    condition_parser: &ConditionParser,
) -> Option<ParsedCallSite> {
    let mut host_attrs_html = String::with_capacity(element.opening().len());
    let mut bindings = HashMap::new();
    let mut seen_attr_names: HashSet<String> = HashSet::new();
    let mut has_complex_binding = false;

    for attr in element.attrs() {
        let name = attr.name;
        if name.starts_with("w-")
            || name.eq_ignore_ascii_case("virtual-sticky")
            || attr.value.is_some_and(crate::i18n::contains_message_marker)
        {
            return None;
        }
        let lower = name.to_ascii_lowercase();
        if !seen_attr_names.insert(lower) {
            return None;
        }

        if name.starts_with('@') || name == "key" {
            host_attrs_html.push(' ');
            host_attrs_html.push_str(attr.raw);
            continue;
        }

        if let Some(prop_name) = name.strip_prefix(':') {
            if native_property::is_blocked_complex_property(prop_name) {
                return None;
            }
            let expr = attr.value.and_then(HtmlParser::extract_single_handlebars)?;
            if !is_valid_state_path(expr) {
                return None;
            }
            let camel = webui_protocol::attrs::attribute_to_camel(prop_name);
            if bindings
                .insert(camel, PropBinding::Path(expr.to_string()))
                .is_some()
            {
                return None;
            }
            has_complex_binding = true;
            continue;
        }

        // Non-complex attributes remain on the outer `<leaf-tag ...>` host element.
        host_attrs_html.push(' ');
        host_attrs_html.push_str(attr.raw);

        if HtmlParser::is_skipped_attribute(name) {
            continue;
        }

        if let Some(bool_name) = name.strip_prefix('?') {
            let expr = attr.value.and_then(HtmlParser::extract_single_handlebars)?;
            let cond = condition_parser.parse(expr).ok()?;
            let camel = webui_protocol::attrs::attribute_to_camel(bool_name);
            if bindings
                .insert(camel, PropBinding::BooleanCond(cond))
                .is_some()
            {
                return None;
            }
            continue;
        }

        let camel = webui_protocol::attrs::attribute_to_camel(name);
        if matches!(name, "id" | "slot" | "part") {
            if bindings
                .insert(camel, PropBinding::AmbiguousHostAttr)
                .is_some()
            {
                return None;
            }
            continue;
        }
        let binding = match attr.value {
            Some(val) if HtmlParser::contains_handlebars(val) => {
                if let Some(expr) = HtmlParser::extract_single_handlebars(val) {
                    if !is_valid_state_path(expr) {
                        return None;
                    }
                    PropBinding::Path(expr.to_string())
                } else {
                    if val.contains("{{{") {
                        return None;
                    }
                    PropBinding::MixedTemplate(val.to_string())
                }
            }
            Some(val) => {
                let decoded = html_escape::decode_html_entities(val).into_owned();
                PropBinding::StaticString(decoded)
            }
            None => PropBinding::BareBoolean,
        };
        if bindings.insert(camel, binding).is_some() {
            return None;
        }
    }

    Some(ParsedCallSite {
        host_attrs_html,
        bindings,
        has_complex_binding,
    })
}

/// Expand one call site `<c-tag ...>callsite_children</c-tag>` into an
/// inlined HTML fragment with exact host-tag preservation and offset tracking.
pub(crate) fn expand_call_site(
    element: &Element<'_>,
    call_site: &ParsedCallSite,
    body: &InlineBody<'_>,
    scope: &CallSiteScope<'_>,
    condition_parser: &ConditionParser,
) -> Option<ExpandedCallSite> {
    let body_is_empty = body.html.is_empty() || crate::is_formatting_whitespace(body.html);
    let call_children = &element.source()[element.inner()];
    let call_children_empty = is_whitespace_or_comments_only(call_children);

    if body_is_empty {
        if call_site.has_complex_binding {
            return None;
        }
        let mut html = String::with_capacity(
            element.name().len() * 2 + call_site.host_attrs_html.len() + call_children.len() + 6,
        );
        html.push('<');
        html.push_str(element.name());
        html.push_str(&call_site.host_attrs_html);
        if element.self_closing() {
            html.push_str("/>");
        } else {
            html.push('>');
            html.push_str(call_children);
            html.push_str("</");
            html.push_str(element.name());
            html.push('>');
        }
        let mut style_sites = Vec::new();
        if body.has_css {
            style_sites.push((0, body.tag_name.to_string()));
        }
        return Some(ExpandedCallSite {
            html,
            host_offsets: vec![0],
            style_sites,
            inlined_tags: vec![body.tag_name.to_string()],
        });
    }

    // Non-empty leaf body requires an explicit closing tag and no non-whitespace call-site children.
    if element.self_closing() || !call_children_empty {
        return None;
    }

    let mut ctx = RewriteCtx {
        bindings: &call_site.bindings,
        scope,
        condition_parser,
        body,
        local_loop_vars: Vec::new(),
        output: String::with_capacity(
            body.html.len() + call_site.host_attrs_html.len() + call_children.len() + 32,
        ),
        host_offsets: Vec::with_capacity(body.inlined_host_offsets.len() + 1),
        style_sites: Vec::with_capacity(body.inlined_style_sites.len() + usize::from(body.has_css)),
    };

    ctx.host_offsets.push(0);
    if body.has_css {
        ctx.style_sites.push((0, body.tag_name.to_string()));
    }
    ctx.output.push('<');
    ctx.output.push_str(element.name());
    ctx.output.push_str(&call_site.host_attrs_html);
    ctx.output.push('>');

    ctx.rewrite_range(0..body.html.len())?;
    // Match `enter_component_directive`: call-site children follow the leaf body.
    ctx.output.push_str(call_children);

    ctx.output.push_str("</");
    ctx.output.push_str(element.name());
    ctx.output.push('>');

    let mut inlined_tags = Vec::with_capacity(body.inlined_tags.len() + 1);
    inlined_tags.push(body.tag_name.to_string());
    for tag in body.inlined_tags {
        if !inlined_tags.contains(tag) {
            inlined_tags.push(tag.clone());
        }
    }

    Some(ExpandedCallSite {
        html: ctx.output,
        host_offsets: ctx.host_offsets,
        style_sites: ctx.style_sites,
        inlined_tags,
    })
}

/// Extract the set of free state roots referenced anywhere inside `html`.
///
/// Respects nested `<for each="item in coll">` lexical scopes. Iterative.
pub(crate) fn collect_free_roots(
    html: &str,
    condition_parser: &ConditionParser,
) -> Option<BTreeSet<String>> {
    let mut roots = BTreeSet::new();
    let mut loop_vars: Vec<String> = Vec::new();
    let mut ops = vec![ScanOp::Range(0..html.len(), MarkupNamespace::Html)];

    while let Some(op) = ops.pop() {
        match op {
            ScanOp::PopLoop => {
                loop_vars.pop();
            }
            ScanOp::Range(range, ns) => {
                for event in Walker::new_range_in_namespace(html, range.start, range.end, ns) {
                    match event {
                        Event::Text(text) => {
                            collect_handlebars_roots(text, &loop_vars, &mut roots)?;
                        }
                        Event::Comment(_) | Event::Declaration(_) => {}
                        Event::ClosingTag(_) => return None,
                        Event::Element(el) => {
                            let tail = el.close_end()..range.end;
                            if !tail.is_empty() {
                                ops.push(ScanOp::Range(tail, ns));
                            }
                            scan_element_roots(
                                (&el, ns),
                                condition_parser,
                                &mut loop_vars,
                                &mut roots,
                                &mut ops,
                            )?;
                            break;
                        }
                    }
                }
            }
        }
    }
    Some(roots)
}

enum ScanOp {
    Range(Range<usize>, MarkupNamespace),
    PopLoop,
}

fn scan_element_roots(
    (el, ns): (&Element<'_>, MarkupNamespace),
    condition_parser: &ConditionParser,
    loop_vars: &mut Vec<String>,
    roots: &mut BTreeSet<String>,
    ops: &mut Vec<ScanOp>,
) -> Option<()> {
    match el.name() {
        "for" => {
            let each = el.attr("each")?;
            let (item, coll) = split_for_each(each)?;
            record_path_root(coll, loop_vars, roots);
            if !el.self_closing() {
                ops.push(ScanOp::PopLoop);
                ops.push(ScanOp::Range(el.inner(), ns));
                loop_vars.push(item.to_string());
            }
            return Some(());
        }
        "if" => {
            let cond_str = el.attr("condition")?;
            let cond = condition_parser
                .parse(strip_condition_braces(cond_str))
                .ok()?;
            collect_condition_roots(&cond, loop_vars, roots);
            if !el.self_closing() {
                ops.push(ScanOp::Range(el.inner(), ns));
            }
            return Some(());
        }
        _ => {}
    }

    for attr in el.attrs() {
        if let Some(bool_name) = attr.name.strip_prefix('?') {
            let _ = bool_name;
            if let Some(expr) = attr.value.and_then(HtmlParser::extract_single_handlebars) {
                let cond = condition_parser.parse(expr).ok()?;
                collect_condition_roots(&cond, loop_vars, roots);
            }
        } else if let Some(prop_name) = attr.name.strip_prefix(':') {
            if let Some(expr) = attr.value.and_then(HtmlParser::extract_single_handlebars) {
                if !el.name().contains('-') {
                    if let Some(spec) =
                        native_property::resolve_native_property(el.name(), prop_name)
                    {
                        if spec.kind == NativePropertyKind::Boolean {
                            let cond = condition_parser.parse(expr).ok()?;
                            collect_condition_roots(&cond, loop_vars, roots);
                            continue;
                        }
                    }
                }
                record_path_root(expr, loop_vars, roots);
            }
        } else if let Some(val) = attr.value {
            if HtmlParser::contains_handlebars(val) {
                collect_handlebars_roots(val, loop_vars, roots)?;
            }
        }
    }

    let is_html = ns.is_html_context();
    if !el.self_closing() && !(is_html && el.is_void()) {
        let inner = el.inner();
        if !inner.is_empty() {
            if is_html && is_opaque_raw_text_tag(el.name()) {
                return Some(());
            }
            if is_html && is_text_interpolated_raw_tag(el.name()) {
                collect_handlebars_roots(&el.source()[inner], loop_vars, roots)?;
                return Some(());
            }
            let child_ns = ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
            ops.push(ScanOp::Range(inner, child_ns));
        }
    }
    Some(())
}

pub(super) fn is_opaque_raw_text_tag(name: &str) -> bool {
    name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("xmp")
}

pub(super) fn is_text_interpolated_raw_tag(name: &str) -> bool {
    name.eq_ignore_ascii_case("textarea")
        || name.eq_ignore_ascii_case("title")
        || name.eq_ignore_ascii_case("plaintext")
}

// ── Iterative template rewriter ─────────────────────────────────────────

enum RewriteOp<'a> {
    Range(Range<usize>, MarkupNamespace),
    EmitClose(&'a str),
    PopLoop,
}

struct RewriteCtx<'a> {
    bindings: &'a HashMap<String, PropBinding>,
    scope: &'a CallSiteScope<'a>,
    condition_parser: &'a ConditionParser,
    body: &'a InlineBody<'a>,
    local_loop_vars: Vec<String>,
    output: String,
    host_offsets: Vec<usize>,
    style_sites: Vec<(usize, String)>,
}

impl<'a> RewriteCtx<'a> {
    fn rewrite_range(&mut self, initial: Range<usize>) -> Option<()> {
        let mut ops = vec![RewriteOp::Range(initial, MarkupNamespace::Html)];
        while let Some(op) = ops.pop() {
            match op {
                RewriteOp::EmitClose(name) => {
                    self.output.push_str("</");
                    self.output.push_str(name);
                    self.output.push('>');
                }
                RewriteOp::PopLoop => {
                    self.local_loop_vars.pop();
                }
                RewriteOp::Range(range, ns) => {
                    self.step_range(range, ns, &mut ops)?;
                }
            }
        }
        Some(())
    }

    fn step_range(
        &mut self,
        range: Range<usize>,
        ns: MarkupNamespace,
        ops: &mut Vec<RewriteOp<'a>>,
    ) -> Option<()> {
        let source = self.body.html;
        for event in Walker::new_range_in_namespace(source, range.start, range.end, ns) {
            match event {
                Event::Text(text) => {
                    self.rewrite_text(text)?;
                }
                Event::Comment(r) => {
                    self.output.push_str(&source[r]);
                }
                Event::Declaration(r) => {
                    self.output.push_str(&source[r]);
                }
                Event::ClosingTag(_) => return None,
                Event::Element(el) => {
                    let tail = el.close_end()..range.end;
                    if !tail.is_empty() {
                        ops.push(RewriteOp::Range(tail, ns));
                    }
                    self.rewrite_element(&el, ns, ops)?;
                    return Some(());
                }
            }
        }
        Some(())
    }

    fn rewrite_element(
        &mut self,
        el: &Element<'a>,
        ns: MarkupNamespace,
        ops: &mut Vec<RewriteOp<'a>>,
    ) -> Option<()> {
        match el.name() {
            "for" => return self.rewrite_for(el, ns, ops),
            "if" => return self.rewrite_if(el, ns, ops),
            _ => {}
        }

        let out_offset = self.output.len();
        if self
            .body
            .inlined_host_offsets
            .binary_search(&el.start)
            .is_ok()
        {
            self.host_offsets.push(out_offset);
        }
        let style_start = self
            .body
            .inlined_style_sites
            .partition_point(|(offset, _)| *offset < el.start);
        for (offset, tag) in &self.body.inlined_style_sites[style_start..] {
            if *offset != el.start {
                break;
            }
            self.style_sites.push((out_offset, tag.clone()));
        }

        self.output.push('<');
        self.output.push_str(el.name());
        self.rewrite_element_attrs(el)?;
        if el.self_closing() {
            self.output.push_str("/>");
            return Some(());
        }
        self.output.push('>');

        let is_html = ns.is_html_context();
        if !(is_html && el.is_void()) {
            if el.close_end() > el.content_end() {
                ops.push(RewriteOp::EmitClose(el.name()));
            }
            let inner = el.inner();
            if !inner.is_empty() {
                if is_html && is_opaque_raw_text_tag(el.name()) {
                    self.output.push_str(&self.body.html[inner]);
                } else if is_html && is_text_interpolated_raw_tag(el.name()) {
                    self.rewrite_text(&self.body.html[inner])?;
                } else {
                    let child_ns =
                        ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                    ops.push(RewriteOp::Range(inner, child_ns));
                }
            }
        }
        Some(())
    }

    fn rewrite_for(
        &mut self,
        el: &Element<'a>,
        ns: MarkupNamespace,
        ops: &mut Vec<RewriteOp<'a>>,
    ) -> Option<()> {
        let each = el.attr("each")?;
        let (item, coll) = split_for_each(each)?;
        let rewritten_coll = self.rewrite_path_required(coll)?;
        if !is_valid_for_collection(&rewritten_coll) {
            return None;
        }
        self.output.push_str("<for each=\"");
        self.output.push_str(item);
        self.output.push_str(" in ");
        self.output.push_str(&rewritten_coll);
        self.output.push('"');
        for attr in el.attrs() {
            if attr.name != "each" {
                self.output.push(' ');
                self.output.push_str(attr.raw);
            }
        }
        if el.self_closing() {
            self.output.push_str("/>");
            return Some(());
        }
        self.output.push('>');
        ops.push(RewriteOp::EmitClose("for"));
        ops.push(RewriteOp::PopLoop);
        self.local_loop_vars.push(item.to_string());
        ops.push(RewriteOp::Range(el.inner(), ns));
        Some(())
    }

    fn rewrite_if(
        &mut self,
        el: &Element<'a>,
        ns: MarkupNamespace,
        ops: &mut Vec<RewriteOp<'a>>,
    ) -> Option<()> {
        if crate::lazy::if_attribute_error(&el.tag).is_some()
            || el.attrs().any(|a| a.name.starts_with('@'))
        {
            return None;
        }
        let cond_str = el.attr("condition")?;
        let cond = self
            .condition_parser
            .parse(strip_condition_braces(cond_str))
            .ok()?;
        match self.rewrite_condition(&cond)? {
            RewrittenCond::Const(false) => {
                // Keep a compiled `condition="false"` branch so child CSS
                // dependencies, token analysis, and inner template validation
                // match ordinary non-lazy `<if>` compilation.
                self.output.push_str("<if condition=\"false\"");
                if el.self_closing() {
                    self.output.push_str("/>");
                    return Some(());
                }
                self.output.push('>');
                ops.push(RewriteOp::EmitClose("if"));
                ops.push(RewriteOp::Range(el.inner(), ns));
                Some(())
            }
            RewrittenCond::Const(true) => {
                if !el.self_closing() {
                    ops.push(RewriteOp::Range(el.inner(), ns));
                }
                Some(())
            }
            RewrittenCond::Expr(expr) => {
                let serialized = serialize_and_verify_condition(&expr, self.condition_parser)?;
                self.output.push_str("<if condition=\"");
                self.output.push_str(&serialized);
                self.output.push('"');
                if el.self_closing() {
                    self.output.push_str("/>");
                    return Some(());
                }
                self.output.push('>');
                ops.push(RewriteOp::EmitClose("if"));
                ops.push(RewriteOp::Range(el.inner(), ns));
                Some(())
            }
        }
    }

    fn rewrite_element_attrs(&mut self, el: &Element<'a>) -> Option<()> {
        let is_custom = el.name().contains('-');
        for attr in el.attrs() {
            let name = attr.name;
            if let Some(bool_name) = name.strip_prefix('?') {
                let Some(expr) = attr.value.and_then(HtmlParser::extract_single_handlebars) else {
                    self.output.push(' ');
                    self.output.push_str(attr.raw);
                    continue;
                };
                let cond = self.condition_parser.parse(expr).ok()?;
                match self.rewrite_condition(&cond)? {
                    RewrittenCond::Const(true) => {
                        // Custom component boolean props carry explicit `Value::Bool`;
                        // a bare attribute sets `""` instead of `true`.
                        if is_custom {
                            return None;
                        }
                        self.output.push(' ');
                        self.output.push_str(bool_name);
                    }
                    RewrittenCond::Const(false) => {
                        // Dropping `?prop` on a custom component removes explicit
                        // `false` shadowing and allows global state fallback.
                        if is_custom {
                            return None;
                        }
                    }
                    RewrittenCond::Expr(rewritten) => {
                        let serialized =
                            serialize_and_verify_condition(&rewritten, self.condition_parser)?;
                        self.output.push(' ');
                        self.output.push_str(name);
                        self.output.push_str("=\"{{");
                        self.output.push_str(&serialized);
                        self.output.push_str("}}\"");
                    }
                }
                continue;
            }

            if let Some(prop_name) = name.strip_prefix(':') {
                let expr = attr.value.and_then(HtmlParser::extract_single_handlebars)?;
                if !is_custom {
                    let spec = native_property::resolve_native_property(el.name(), prop_name)?;
                    if spec.kind == NativePropertyKind::Boolean {
                        let cond = self.condition_parser.parse(expr).ok()?;
                        match self.rewrite_condition(&cond)? {
                            RewrittenCond::Const(true) => {
                                self.output.push(' ');
                                self.output.push_str(name);
                                self.output.push_str("=\"{{true}}\"");
                            }
                            RewrittenCond::Const(false) => {}
                            RewrittenCond::Expr(rewritten) => {
                                let serialized = serialize_and_verify_condition(
                                    &rewritten,
                                    self.condition_parser,
                                )?;
                                self.output.push(' ');
                                self.output.push_str(name);
                                self.output.push_str("=\"{{");
                                self.output.push_str(&serialized);
                                self.output.push_str("}}\"");
                            }
                        }
                        continue;
                    }
                }
                let rewritten = self.rewrite_path_required(expr)?;
                self.output.push(' ');
                self.output.push_str(name);
                self.output.push_str("=\"{{");
                self.output.push_str(&rewritten);
                self.output.push_str("}}\"");
                continue;
            }

            let Some(val) = attr.value else {
                self.output.push(' ');
                self.output.push_str(attr.raw);
                continue;
            };
            if !HtmlParser::contains_handlebars(val) {
                self.output.push(' ');
                self.output.push_str(attr.raw);
                continue;
            }

            let quote = attr_quote(attr.raw);
            self.output.push(' ');
            self.output.push_str(name);
            self.output.push('=');
            self.output.push(quote);
            self.rewrite_attr_value(val, quote)?;
            self.output.push(quote);
        }
        Some(())
    }

    fn rewrite_text(&mut self, text: &str) -> Option<()> {
        if !HtmlParser::contains_handlebars(text) {
            self.output.push_str(text);
            return Some(());
        }
        let mut cursor = 0usize;
        while cursor < text.len() {
            let Some(rel) = text[cursor..].find("{{") else {
                self.output.push_str(&text[cursor..]);
                break;
            };
            let start = cursor + rel;
            self.output.push_str(&text[cursor..start]);
            let (expr, raw, after) = text_binding_at(text, start)?;
            self.emit_rewritten_handlebars(expr, raw, None)?;
            cursor = after;
        }
        Some(())
    }

    fn rewrite_attr_value(&mut self, val: &str, quote: char) -> Option<()> {
        let bytes = val.as_bytes();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let Some(rel) = val[cursor..].find("{{") else {
                self.output.push_str(&val[cursor..]);
                break;
            };
            let start = cursor + rel;
            self.output.push_str(&val[cursor..start]);
            if bytes.get(start + 2) == Some(&b'{') {
                return None;
            }
            let end_idx = crate::i18n::binding_end(val, start + 2)?;
            let expr = val[start + 2..end_idx].trim();
            self.emit_rewritten_handlebars(expr, false, Some(quote))?;
            cursor = end_idx + 2;
        }
        Some(())
    }

    fn emit_rewritten_handlebars(
        &mut self,
        expr: &str,
        raw: bool,
        attr_quote: Option<char>,
    ) -> Option<()> {
        if expr.is_empty() || expr.starts_with('@') {
            return None;
        }
        let (root, rest) = split_root(expr);
        if self.is_local_loop_var(root) {
            push_handlebars(&mut self.output, expr, raw);
            return Some(());
        }
        match self.bindings.get(root) {
            Some(PropBinding::Path(target)) => {
                self.check_no_alpha_capture(target)?;
                let rewritten = substitute_prop_path(root, target, rest)?;
                push_handlebars(&mut self.output, &rewritten, raw);
                Some(())
            }
            Some(PropBinding::StaticString(lit)) => {
                if raw || rest.is_some() || lit.contains("{{") {
                    return None;
                }
                match attr_quote {
                    Some(q) => push_attr_escaped(&mut self.output, lit, q),
                    None => {
                        // A decoded newline folded into source text can be
                        // stripped by `is_formatting_whitespace`.
                        if lit.contains('\n') || lit.contains('\r') {
                            return None;
                        }
                        push_text_escaped(&mut self.output, lit);
                    }
                }
                Some(())
            }
            Some(PropBinding::MixedTemplate(tmpl)) => {
                if raw
                    || rest.is_some()
                    || tmpl.contains("{{{")
                    || tmpl.contains('<')
                    || tmpl.contains('>')
                {
                    return None;
                }
                self.check_template_no_alpha_capture(tmpl)?;
                if let Some(q) = attr_quote {
                    if (q == '"' && tmpl.contains('"')) || (q == '\'' && tmpl.contains('\'')) {
                        return None;
                    }
                    self.output.push_str(tmpl);
                } else {
                    self.output.push_str(tmpl);
                }
                Some(())
            }
            Some(
                PropBinding::BooleanCond(_)
                | PropBinding::BareBoolean
                | PropBinding::AmbiguousHostAttr,
            ) => None,
            None => {
                self.check_unpassed_root_sound(root)?;
                push_handlebars(&mut self.output, expr, raw);
                Some(())
            }
        }
    }

    fn rewrite_path_required(&self, path: &str) -> Option<String> {
        let (root, rest) = split_root(path);
        if self.is_local_loop_var(root) {
            return Some(path.to_string());
        }
        match self.bindings.get(root) {
            Some(PropBinding::Path(target)) => {
                self.check_no_alpha_capture(target)?;
                substitute_prop_path(root, target, rest)
            }
            Some(_) => None,
            None => {
                self.check_unpassed_root_sound(root)?;
                Some(path.to_string())
            }
        }
    }

    fn rewrite_condition(&self, root_expr: &ConditionExpr) -> Option<RewrittenCond> {
        enum CondOp<'b> {
            Visit(&'b ConditionExpr),
            ApplyNot,
            ApplyCompound(LogicalOperator),
        }
        let mut stack = vec![CondOp::Visit(root_expr)];
        let mut values: Vec<RewrittenCond> = Vec::new();

        while let Some(op) = stack.pop() {
            match op {
                CondOp::Visit(node) => match node.expr.as_ref()? {
                    Expr::Identifier(id) => {
                        values.push(self.rewrite_cond_identifier(&id.value)?);
                    }
                    Expr::Predicate(pred) => {
                        values.push(self.rewrite_cond_predicate(
                            &pred.left,
                            ComparisonOperator::try_from(pred.operator).ok()?,
                            &pred.right,
                        )?);
                    }
                    Expr::Not(not) => {
                        stack.push(CondOp::ApplyNot);
                        stack.push(CondOp::Visit(not.condition.as_deref()?));
                    }
                    Expr::Compound(comp) => {
                        let logical = LogicalOperator::try_from(comp.op).ok()?;
                        stack.push(CondOp::ApplyCompound(logical));
                        stack.push(CondOp::Visit(comp.right.as_deref()?));
                        stack.push(CondOp::Visit(comp.left.as_deref()?));
                    }
                },
                CondOp::ApplyNot => {
                    let inner = values.pop()?;
                    values.push(match inner {
                        RewrittenCond::Const(b) => RewrittenCond::Const(!b),
                        RewrittenCond::Expr(e) => RewrittenCond::Expr(ConditionExpr::negated(e)),
                    });
                }
                CondOp::ApplyCompound(op) => {
                    let right = values.pop()?;
                    let left = values.pop()?;
                    values.push(fold_compound(left, op, right)?);
                }
            }
        }

        if values.len() == 1 {
            values.pop()
        } else {
            None
        }
    }

    fn rewrite_cond_identifier(&self, path: &str) -> Option<RewrittenCond> {
        if path == "true" {
            return Some(RewrittenCond::Const(true));
        }
        if path == "false" {
            return Some(RewrittenCond::Const(false));
        }
        let (root, rest) = split_root(path);
        if self.is_local_loop_var(root) {
            return Some(RewrittenCond::Expr(ConditionExpr::identifier(path)));
        }
        match self.bindings.get(root) {
            Some(PropBinding::Path(target)) => {
                self.check_no_alpha_capture(target)?;
                let rewritten = substitute_prop_path(root, target, rest)?;
                if !is_valid_condition_path(&rewritten) {
                    return None;
                }
                Some(RewrittenCond::Expr(ConditionExpr::identifier(rewritten)))
            }
            Some(PropBinding::StaticString(lit)) => {
                if rest.is_some() {
                    return None;
                }
                Some(RewrittenCond::Const(!lit.is_empty()))
            }
            Some(PropBinding::BooleanCond(cond)) => {
                // Only plain identifier boolean bindings preserve exact
                // evaluated-boolean semantics across negation/missing values
                // and cannot mix or exceed logical operator limits.
                if rest.is_some() || !matches!(cond.expr.as_ref(), Some(Expr::Identifier(_))) {
                    return None;
                }
                self.check_condition_no_alpha_capture(cond)?;
                Some(RewrittenCond::Expr(cond.clone()))
            }
            Some(
                PropBinding::MixedTemplate(_)
                | PropBinding::BareBoolean
                | PropBinding::AmbiguousHostAttr,
            ) => None,
            None => {
                self.check_unpassed_root_sound(root)?;
                Some(RewrittenCond::Expr(ConditionExpr::identifier(path)))
            }
        }
    }

    fn rewrite_cond_predicate(
        &self,
        left: &str,
        op: ComparisonOperator,
        right: &str,
    ) -> Option<RewrittenCond> {
        let (l_root, l_rest) = split_root(left);
        if !self.is_local_loop_var(l_root) {
            if let Some(PropBinding::StaticString(lit)) = self.bindings.get(l_root) {
                if l_rest.is_some() {
                    return None;
                }
                return self.rewrite_static_left_predicate(lit, op, right);
            }
        }

        let new_left = self.rewrite_path_required(left)?;
        if !is_valid_condition_path(&new_left) {
            return None;
        }
        let new_right = match PredicateOperand::classify(right) {
            PredicateOperand::Path(rpath) => {
                let (r_root, r_rest) = split_root(rpath);
                if !self.is_local_loop_var(r_root) {
                    if let Some(PropBinding::StaticString(lit)) = self.bindings.get(r_root) {
                        if r_rest.is_some() {
                            return None;
                        }
                        format_condition_string_literal(lit)?
                    } else {
                        let rewritten = self.rewrite_path_required(rpath)?;
                        if !is_valid_condition_path(&rewritten) {
                            return None;
                        }
                        rewritten
                    }
                } else {
                    rpath.to_string()
                }
            }
            PredicateOperand::String(_)
            | PredicateOperand::Bool(_)
            | PredicateOperand::Integer(_)
            | PredicateOperand::Uint(_)
            | PredicateOperand::Float(_) => right.to_string(),
            PredicateOperand::Invalid => return None,
        };
        Some(RewrittenCond::Expr(ConditionExpr::predicate(
            new_left, op, new_right,
        )))
    }

    fn rewrite_static_left_predicate(
        &self,
        lit: &str,
        op: ComparisonOperator,
        right: &str,
    ) -> Option<RewrittenCond> {
        match PredicateOperand::classify(right) {
            PredicateOperand::String(r_str) => match op {
                ComparisonOperator::Equal => Some(RewrittenCond::Const(lit == r_str)),
                ComparisonOperator::NotEqual => Some(RewrittenCond::Const(lit != r_str)),
                _ => None,
            },
            PredicateOperand::Path(rpath)
                if matches!(op, ComparisonOperator::Equal | ComparisonOperator::NotEqual) =>
            {
                let new_right = self.rewrite_path_required(rpath)?;
                if !is_valid_condition_path(&new_right) {
                    return None;
                }
                let quoted = format_condition_string_literal(lit)?;
                Some(RewrittenCond::Expr(ConditionExpr::predicate(
                    new_right, op, quoted,
                )))
            }
            _ => None,
        }
    }

    fn is_local_loop_var(&self, name: &str) -> bool {
        self.local_loop_vars.iter().any(|var| var == name)
    }

    fn check_no_alpha_capture(&self, target_path: &str) -> Option<()> {
        let (target_root, _) = split_root(target_path);
        if self.is_local_loop_var(target_root) {
            return None;
        }
        Some(())
    }

    fn check_template_no_alpha_capture(&self, tmpl: &str) -> Option<()> {
        let mut cursor = 0usize;
        while let Some(rel) = tmpl[cursor..].find("{{") {
            let start = cursor + rel + 2;
            let close_rel = tmpl[start..].find("}}")?;
            let expr = tmpl[start..start + close_rel].trim();
            self.check_no_alpha_capture(expr)?;
            cursor = start + close_rel + 2;
        }
        Some(())
    }

    fn check_condition_no_alpha_capture(&self, cond: &ConditionExpr) -> Option<()> {
        let mut roots = BTreeSet::new();
        collect_condition_roots(cond, &[], &mut roots);
        for root in &roots {
            if self.is_local_loop_var(root) {
                return None;
            }
        }
        Some(())
    }

    fn check_unpassed_root_sound(&self, root: &str) -> Option<()> {
        // Scripted parents may define arbitrary JS fields/getters matching
        // `root` that `webui-parser` cannot observe without JS analysis.
        if self.scope.parent_is_scripted {
            return None;
        }
        if self.scope.enclosing_loop_vars.iter().any(|var| var == root) {
            return None;
        }
        if self.scope.parent_shadowed_roots.contains(root) {
            return None;
        }
        Some(())
    }
}

pub(super) enum RewrittenCond {
    Const(bool),
    Expr(ConditionExpr),
}

pub(super) fn expr_cannot_fail(root: &ConditionExpr) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.expr.as_ref() {
            Some(Expr::Identifier(_)) => {}
            Some(Expr::Not(not)) => {
                if let Some(inner) = not.condition.as_deref() {
                    stack.push(inner);
                } else {
                    return false;
                }
            }
            Some(Expr::Compound(comp)) => {
                let (Some(l), Some(r)) = (comp.left.as_deref(), comp.right.as_deref()) else {
                    return false;
                };
                stack.push(r);
                stack.push(l);
            }
            // Comparison predicates can error with `MissingValue`/`TypeError`,
            // which `webui-handler` converts to `false` for the whole condition.
            Some(Expr::Predicate(_)) | None => return false,
        }
    }
    true
}

pub(super) fn fold_compound(
    left: RewrittenCond,
    op: LogicalOperator,
    right: RewrittenCond,
) -> Option<RewrittenCond> {
    Some(match (op, left, right) {
        (LogicalOperator::Unspecified, _, _) => return None,
        (LogicalOperator::And, RewrittenCond::Const(false), RewrittenCond::Const(_))
        | (LogicalOperator::And, RewrittenCond::Const(_), RewrittenCond::Const(false)) => {
            RewrittenCond::Const(false)
        }
        (LogicalOperator::And, RewrittenCond::Const(false), RewrittenCond::Expr(e))
        | (LogicalOperator::And, RewrittenCond::Expr(e), RewrittenCond::Const(false)) => {
            if !expr_cannot_fail(&e) {
                return None;
            }
            RewrittenCond::Const(false)
        }
        (LogicalOperator::And, RewrittenCond::Const(true), other)
        | (LogicalOperator::And, other, RewrittenCond::Const(true)) => other,
        (LogicalOperator::Or, RewrittenCond::Const(true), RewrittenCond::Const(_))
        | (LogicalOperator::Or, RewrittenCond::Const(_), RewrittenCond::Const(true)) => {
            RewrittenCond::Const(true)
        }
        (LogicalOperator::Or, RewrittenCond::Const(true), RewrittenCond::Expr(e))
        | (LogicalOperator::Or, RewrittenCond::Expr(e), RewrittenCond::Const(true)) => {
            if !expr_cannot_fail(&e) {
                return None;
            }
            RewrittenCond::Const(true)
        }
        (LogicalOperator::Or, RewrittenCond::Const(false), other)
        | (LogicalOperator::Or, other, RewrittenCond::Const(false)) => other,
        (_, RewrittenCond::Expr(l), RewrittenCond::Expr(r)) => {
            RewrittenCond::Expr(ConditionExpr::compound(l, op, r))
        }
    })
}

/// Serialize a `ConditionExpr` back to template syntax iteratively and verify
/// exact AST round-trip equivalence via `ConditionParser`.
pub(super) fn serialize_and_verify_condition(
    expr: &ConditionExpr,
    parser: &ConditionParser,
) -> Option<String> {
    enum EmitOp<'a> {
        Node(&'a ConditionExpr),
        Lit(&'static str),
    }
    let mut out = String::new();
    let mut stack = vec![EmitOp::Node(expr)];

    while let Some(op) = stack.pop() {
        match op {
            EmitOp::Lit(s) => out.push_str(s),
            EmitOp::Node(node) => match node.expr.as_ref()? {
                Expr::Identifier(id) => out.push_str(&id.value),
                Expr::Predicate(pred) => {
                    let op_str = match ComparisonOperator::try_from(pred.operator).ok()? {
                        ComparisonOperator::Equal => " == ",
                        ComparisonOperator::NotEqual => " != ",
                        ComparisonOperator::GreaterThan => " > ",
                        ComparisonOperator::LessThan => " < ",
                        ComparisonOperator::GreaterThanOrEqual => " >= ",
                        ComparisonOperator::LessThanOrEqual => " <= ",
                        ComparisonOperator::Unspecified => return None,
                    };
                    out.push_str(&pred.left);
                    out.push_str(op_str);
                    out.push_str(&pred.right);
                }
                Expr::Not(not) => {
                    out.push('!');
                    stack.push(EmitOp::Node(not.condition.as_deref()?));
                }
                Expr::Compound(comp) => {
                    let op_str = match LogicalOperator::try_from(comp.op).ok()? {
                        LogicalOperator::And => " && ",
                        LogicalOperator::Or => " || ",
                        LogicalOperator::Unspecified => return None,
                    };
                    stack.push(EmitOp::Node(comp.right.as_deref()?));
                    stack.push(EmitOp::Lit(op_str));
                    stack.push(EmitOp::Node(comp.left.as_deref()?));
                }
            },
        }
    }

    // Condition attributes are emitted verbatim inside double-quoted attributes
    // (and `{{...}}` for boolean/property bindings) without HTML entity escaping
    // because downstream condition parsers read raw attribute text. Reject any
    // serialization that would break those delimiters.
    if out.contains('"') || out.contains("}}") || out.contains('\r') || out.contains('\n') {
        return None;
    }

    let reparsed = parser.parse(&out).ok()?;
    (reparsed == *expr).then_some(out)
}

// ── Shared helpers ──────────────────────────────────────────────────────

pub(crate) fn split_root(path: &str) -> (&str, Option<&str>) {
    match path.split_once('.') {
        Some((root, rest)) => (root, Some(rest)),
        None => (path, None),
    }
}

pub(super) fn substitute_prop_path(root: &str, target: &str, rest: Option<&str>) -> Option<String> {
    match rest {
        Some(rest) => {
            if target != root {
                return None;
            }
            let mut out = String::with_capacity(target.len() + 1 + rest.len());
            out.push_str(target);
            out.push('.');
            out.push_str(rest);
            Some(out)
        }
        None => Some(target.to_string()),
    }
}

pub(super) fn push_handlebars(out: &mut String, expr: &str, raw: bool) {
    if raw {
        out.push_str("{{{");
        out.push_str(expr);
        out.push_str("}}}");
    } else {
        out.push_str("{{");
        out.push_str(expr);
        out.push_str("}}");
    }
}

pub(super) fn push_text_escaped(out: &mut String, value: &str) {
    let mut chars = value.chars().peekable();
    let mut first = true;
    while let Some(ch) = chars.next() {
        let prev_open_brace = first && out.ends_with('{');
        first = false;
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '{' if prev_open_brace || chars.peek() == Some(&'{') => out.push_str("&#123;"),
            _ => out.push(ch),
        }
    }
}

pub(super) fn push_attr_escaped(out: &mut String, value: &str, quote: char) {
    let mut chars = value.chars().peekable();
    let mut first = true;
    while let Some(ch) = chars.next() {
        let prev_open_brace = first && out.ends_with('{');
        first = false;
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if quote == '"' => out.push_str("&quot;"),
            '\'' if quote == '\'' => out.push_str("&#39;"),
            '{' if prev_open_brace || chars.peek() == Some(&'{') => out.push_str("&#123;"),
            _ => out.push(ch),
        }
    }
}

pub(super) fn attr_quote(raw_attr: &str) -> char {
    let Some((_, rhs)) = raw_attr.split_once('=') else {
        return '"';
    };
    let trimmed = rhs.trim_start();
    if trimmed.starts_with('\'') {
        '\''
    } else {
        '"'
    }
}

pub(super) fn format_condition_string_literal(lit: &str) -> Option<String> {
    if lit.contains("{{") {
        return None;
    }
    if !lit.contains('\'') {
        let mut out = String::with_capacity(lit.len() + 2);
        out.push('\'');
        out.push_str(lit);
        out.push('\'');
        return Some(out);
    }
    if !lit.contains('"') {
        let mut out = String::with_capacity(lit.len() + 2);
        out.push('"');
        out.push_str(lit);
        out.push('"');
        return Some(out);
    }
    None
}

pub(super) fn is_valid_state_path(path: &str) -> bool {
    if path.is_empty() || matches!(path, "true" | "false" | "null") {
        return false;
    }
    let mut chars = path.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_alphabetic() && first != '_' && first != '$' {
        return false;
    }
    !path.ends_with('.')
        && !path.contains("..")
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '$')
}

pub(super) fn is_valid_condition_path(path: &str) -> bool {
    if path.is_empty() || matches!(path, "true" | "false" | "null") {
        return false;
    }
    let mut chars = path.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_alphabetic() && first != '_' {
        return false;
    }
    !path.ends_with('.')
        && !path.contains("..")
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '.')
}

pub(super) fn is_valid_for_collection(path: &str) -> bool {
    !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

pub(crate) fn split_for_each(each: &str) -> Option<(&str, &str)> {
    let mut parts = each.split_whitespace();
    let (Some(item), Some("in"), Some(collection), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    Some((item, collection))
}

pub(super) fn strip_condition_braces(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix("{{")
        .and_then(|v| v.strip_suffix("}}"))
        .map_or(value, str::trim)
}

pub(crate) fn is_whitespace_or_comments_only(source: &str) -> bool {
    for event in Walker::new_range(source, 0, source.len()) {
        match event {
            Event::Text(text) if text.trim().is_empty() => {}
            Event::Comment(_) => {}
            _ => return false,
        }
    }
    true
}

pub(super) fn record_path_root(path: &str, loop_vars: &[String], roots: &mut BTreeSet<String>) {
    if matches!(path, "true" | "false" | "null") {
        return;
    }
    let (root, _) = split_root(path);
    if !root.is_empty() && !loop_vars.iter().any(|v| v == root) {
        roots.insert(root.to_string());
    }
}

// Root collection and both inline rewriters must consume the same source range.
pub(super) fn text_binding_at(text: &str, start: usize) -> Option<(&str, bool, usize)> {
    let raw = text.as_bytes().get(start + 2) == Some(&b'{');
    let width = if raw { 3 } else { 2 };
    let body = start + width;
    let end = if raw {
        body + text[body..].find("}}}")?
    } else {
        crate::i18n::binding_end(text, body)?
    };
    Some((text[body..end].trim(), raw, end + width))
}

pub(super) fn collect_handlebars_roots(
    text: &str,
    loop_vars: &[String],
    roots: &mut BTreeSet<String>,
) -> Option<()> {
    if !HtmlParser::contains_handlebars(text) {
        return Some(());
    }
    let mut cursor = 0usize;
    while cursor < text.len() {
        let Some(rel) = text[cursor..].find("{{") else {
            break;
        };
        let (expr, raw, after) = text_binding_at(text, cursor + rel)?;
        if expr.is_empty() {
            return None;
        }
        if expr.starts_with('@') {
            if raw {
                return None;
            }
            let msg = crate::i18n::parse_marker(expr).ok()?;
            for path in msg.paths() {
                record_path_root(path, loop_vars, roots);
            }
        } else {
            record_path_root(expr, loop_vars, roots);
        }
        cursor = after;
    }
    Some(())
}

pub(super) fn collect_condition_roots(
    cond: &ConditionExpr,
    loop_vars: &[String],
    roots: &mut BTreeSet<String>,
) {
    let mut stack = vec![cond];
    while let Some(node) = stack.pop() {
        let Some(expr) = node.expr.as_ref() else {
            continue;
        };
        match expr {
            Expr::Identifier(id) => record_path_root(&id.value, loop_vars, roots),
            Expr::Predicate(pred) => {
                record_path_root(&pred.left, loop_vars, roots);
                if let PredicateOperand::Path(rpath) = PredicateOperand::classify(&pred.right) {
                    record_path_root(rpath, loop_vars, roots);
                }
            }
            Expr::Not(not) => {
                if let Some(inner) = not.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Expr::Compound(comp) => {
                if let Some(left) = comp.left.as_deref() {
                    stack.push(left);
                }
                if let Some(right) = comp.right.as_deref() {
                    stack.push(right);
                }
            }
        }
    }
}
