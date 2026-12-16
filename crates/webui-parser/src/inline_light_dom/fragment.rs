// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time planner and iterative expander for `<template w-inline>`
//! hostless fragment components.
//!
//! `<template w-inline>` components compile away completely during template
//! compilation: zero custom-element wrapper tags, zero `customElements.define`
//! entries, zero `#webui-data.templates` bytes, and zero client runtime bytes,
//! while preserving ordered paired `.css` closures, static `<slot>` projection,
//! strict lexical prop isolation, and caller attribute/event/`w-ref` passthrough.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;

use crate::component_registry::ComponentRegistry;
use crate::diagnostic::{codes, Diagnostic};
use crate::html_parser::{Element, Event, Walker};
use crate::{
    analyze_component_dom_with_diagnostic_source, css_light, ConditionParser, DomStrategy,
    InlineFragmentMode, ParserError, Result,
};

use super::fragment_rewrite::{
    partition_caller_attrs, rewrite_fragment_body, FragmentAttrTarget, FragmentRewriteInput,
};
use super::rewrite::collect_free_roots;
use super::slots::{distribute_call_site_children, scan_slots, SlotCatalog};
use super::strip_html_comments;

/// Maximum expanded HTML size (bytes) permitted for one caller after `<template w-inline>` expansion.
const MAX_CALLER_FRAGMENT_EXPANSION_BYTES: usize = 256 * 1024;

/// Compiled definition of one `<template w-inline>` fragment component.
struct CompiledInlineFragment {
    mode: InlineFragmentMode,
    body_html: String,
    has_css: bool,
    style_sites: Vec<(usize, String)>,
    style_tags: Vec<String>,
    slots: SlotCatalog,
    free_roots: BTreeSet<String>,
    attr_target: FragmentAttrTarget,
    single_outer_offset: Option<usize>,
}

/// Expanded caller HTML plus style closure and host offsets from `<template w-inline>`.
pub(crate) struct ExpandedFragments {
    pub(crate) html: String,
    pub(crate) host_offsets: Vec<usize>,
    pub(crate) style_sites: Vec<(usize, String)>,
    pub(crate) inlined_tags: Vec<String>,
}

/// Build-wide registry of validated `<template w-inline>` fragment components.
#[derive(Default)]
pub(crate) struct FragmentPlan {
    fragments: HashMap<String, CompiledInlineFragment>,
}

impl FragmentPlan {
    pub(crate) fn is_empty(&self) -> bool {
        self.fragments.is_empty()
    }

    pub(crate) fn contains(&self, tag: &str) -> bool {
        self.fragments.contains_key(tag)
    }

    pub(crate) fn all_tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self.fragments.keys().cloned().collect();
        tags.sort_unstable();
        tags
    }

    pub(crate) fn collect_host_offsets_in(&self, html: &str) -> Vec<usize> {
        collect_host_mode_offsets(html, &self.fragments)
    }

    /// Discover, validate, and bottom-up expand all `<template w-inline>`
    /// components in `registry`.
    pub(crate) fn build(
        registry: &ComponentRegistry,
        dom_strategy: DomStrategy,
        component_asset_roots: &HashSet<String>,
        external_client_owned: &HashSet<String>,
    ) -> Result<Self> {
        let mut raw_bodies: BTreeMap<String, (String, bool, InlineFragmentMode)> = BTreeMap::new();
        for component in registry.get_all() {
            let tag = &component.tag_name;
            if !component.html_content.contains("w-inline") {
                continue;
            }
            let authored = registry.component_authored_source(tag);
            let dom = analyze_component_dom_with_diagnostic_source(
                tag,
                &component.html_content,
                dom_strategy,
                authored.as_deref(),
            )?;
            let Some(((start, end), mode)) = dom.inline_fragment_root else {
                continue;
            };
            if component.is_client_owned || external_client_owned.contains(tag) {
                return Err(inline_fragment_with_script_error(tag));
            }
            if component_asset_roots.contains(tag) {
                return Err(invalid_fragment_usage_error(
                    tag,
                    "a `<template w-inline>` fragment cannot be a standalone component-asset root",
                ));
            }
            if let Some(css) = component.css_content.as_deref() {
                css_light::validate_global_css(tag, css)?;
            }
            let mut stripped = strip_html_comments(&component.html_content[start..end]);
            if mode == InlineFragmentMode::Host {
                let mut wrapped = String::with_capacity(stripped.len() + tag.len() * 2 + 5);
                wrapped.push('<');
                wrapped.push_str(tag);
                wrapped.push('>');
                wrapped.push_str(&stripped);
                wrapped.push_str("</");
                wrapped.push_str(tag);
                wrapped.push('>');
                stripped = wrapped;
            }
            raw_bodies.insert(
                tag.clone(),
                (stripped, component.css_content.is_some(), mode),
            );
        }

        if raw_bodies.is_empty() {
            return Ok(Self::default());
        }

        let order = topological_fragment_order(&raw_bodies)?;
        let condition_parser = ConditionParser::new();
        let mut plan = Self {
            fragments: HashMap::with_capacity(raw_bodies.len()),
        };

        for tag in order {
            let Some((raw_body, has_css, mode)) = raw_bodies.remove(&tag) else {
                continue;
            };
            let (body_html, nested_hosts, style_sites, mut style_tags) =
                match plan.expand_caller(&tag, &raw_body, &condition_parser)? {
                    Some(exp) => (
                        exp.html,
                        exp.host_offsets,
                        exp.style_sites,
                        exp.inlined_tags,
                    ),
                    None => (raw_body, Vec::new(), Vec::new(), Vec::new()),
                };
            let _ = nested_hosts;
            if has_css && !style_tags.contains(&tag) {
                style_tags.insert(0, tag.clone());
            }
            let slots = scan_slots(&tag, &body_html)?;
            let free_roots =
                collect_free_roots(&body_html, &condition_parser).ok_or_else(|| {
                    invalid_fragment_usage_error(
                        &tag,
                        "invalid binding or directive inside `<template w-inline>` body",
                    )
                })?;
            let (attr_target, single_outer_offset) = analyze_attr_target(&tag, &body_html)?;
            plan.fragments.insert(
                tag,
                CompiledInlineFragment {
                    mode,
                    body_html,
                    has_css,
                    style_sites,
                    style_tags,
                    slots,
                    free_roots,
                    attr_target,
                    single_outer_offset,
                },
            );
        }

        Ok(plan)
    }

    /// Expand all `<template w-inline>` call sites inside `source` iteratively.
    /// Returns `Ok(None)` without allocating when `source` contains no `<template w-inline>` tags.
    pub(crate) fn expand_caller(
        &self,
        caller_tag: &str,
        source: &str,
        condition_parser: &ConditionParser,
    ) -> Result<Option<ExpandedFragments>> {
        if self.fragments.is_empty() || !contains_any_fragment_tag(source, &self.fragments) {
            return Ok(None);
        }
        let mut ctx = ExpandCallerCtx {
            plan: self,
            caller_tag,
            condition_parser,
            style_sites: Vec::new(),
            inlined_tags: Vec::new(),
            seen_tags: HashSet::new(),
        };
        let html = ctx.expand_range_str(source, 0..source.len(), 0)?;
        let host_offsets = collect_host_mode_offsets(&html, &self.fragments);
        Ok(Some(ExpandedFragments {
            html,
            host_offsets,
            style_sites: ctx.style_sites,
            inlined_tags: ctx.inlined_tags,
        }))
    }
}

struct ExpandCallerCtx<'a> {
    plan: &'a FragmentPlan,
    caller_tag: &'a str,
    condition_parser: &'a ConditionParser,
    style_sites: Vec<(usize, String)>,
    inlined_tags: Vec<String>,
    seen_tags: HashSet<String>,
}

impl<'a> ExpandCallerCtx<'a> {
    fn expand_range_str(
        &mut self,
        source: &str,
        initial: Range<usize>,
        base_out_offset: usize,
    ) -> Result<String> {
        enum Op<'b> {
            Range(Range<usize>),
            Close(&'b str),
        }
        let mut out = String::with_capacity(initial.len());
        let mut ops = vec![Op::Range(initial)];

        while let Some(op) = ops.pop() {
            match op {
                Op::Close(name) => {
                    out.push_str("</");
                    out.push_str(name);
                    out.push('>');
                }
                Op::Range(range) => {
                    for event in Walker::new_range(source, range.start, range.end) {
                        match event {
                            Event::Text(t) => out.push_str(t),
                            Event::Comment(r) | Event::Declaration(r) | Event::ClosingTag(r) => {
                                out.push_str(&source[r]);
                            }
                            Event::Element(el) => {
                                let tail = el.close_end()..range.end;
                                if !tail.is_empty() {
                                    ops.push(Op::Range(tail));
                                }
                                if el.name() == "route" {
                                    self.check_route_not_fragment(&el)?;
                                }
                                if !(el.name() == self.caller_tag && el.start == 0) {
                                    if let Some(frag) = self.plan.fragments.get(el.name()) {
                                        self.expand_one_call_site(
                                            &el,
                                            frag,
                                            base_out_offset,
                                            &mut out,
                                        )?;
                                        break;
                                    }
                                }
                                out.push_str(el.opening());
                                if !el.self_closing() && !el.is_void() {
                                    if el.close_end() > el.content_end() {
                                        ops.push(Op::Close(el.name()));
                                    }
                                    let inner = el.inner();
                                    if !inner.is_empty() && !is_raw_skip(el.name()) {
                                        ops.push(Op::Range(inner));
                                    } else if !inner.is_empty() {
                                        out.push_str(&source[inner]);
                                    }
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
        if out.len() > MAX_CALLER_FRAGMENT_EXPANSION_BYTES {
            return Err(invalid_fragment_usage_error(
                self.caller_tag,
                "`<template w-inline>` expansion exceeded the 256 KiB per-template safety budget",
            ));
        }
        Ok(out)
    }

    fn expand_one_call_site(
        &mut self,
        el: &Element<'_>,
        frag: &CompiledInlineFragment,
        base_out_offset: usize,
        out: &mut String,
    ) -> Result<()> {
        let source = el.source();
        let callee_tag = el.name();
        let site_offset = base_out_offset + out.len();
        if frag.has_css {
            self.style_sites.push((site_offset, callee_tag.to_string()));
        }
        for t in &frag.style_tags {
            if self.seen_tags.insert(t.clone()) {
                self.inlined_tags.push(t.clone());
            }
        }
        if self.seen_tags.insert(callee_tag.to_string()) {
            self.inlined_tags.push(callee_tag.to_string());
        }

        let attrs = partition_caller_attrs(
            self.caller_tag,
            callee_tag,
            el,
            &frag.free_roots,
            self.condition_parser,
        )?;

        // Expand any nested `<template w-inline>` usages inside caller children first!
        let mut inner_styles = Vec::new();
        let expanded_inner = if el.self_closing() || el.inner().is_empty() {
            String::new()
        } else {
            let prev_styles = std::mem::take(&mut self.style_sites);
            let res = self.expand_range_str(source, el.inner(), 0);
            inner_styles = std::mem::replace(&mut self.style_sites, prev_styles);
            res?
        };
        for (_, st_tag) in inner_styles {
            self.style_sites.push((site_offset, st_tag));
        }

        let slots = distribute_call_site_children(
            self.caller_tag,
            callee_tag,
            &expanded_inner,
            &frag.slots,
            true,
        )?;

        let rewritten = rewrite_fragment_body(&FragmentRewriteInput {
            caller_tag: self.caller_tag,
            callee_tag,
            body_html: &frag.body_html,
            body_style_sites: &frag.style_sites,
            attr_target: frag.attr_target,
            single_outer_offset: frag.single_outer_offset,
            attrs: &attrs,
            slots: &slots,
            condition_parser: self.condition_parser,
        })?;

        for (rel, st_tag) in rewritten.style_sites {
            self.style_sites.push((site_offset + rel, st_tag));
        }
        out.push_str(&rewritten.html);
        Ok(())
    }

    fn check_route_not_fragment(&self, el: &Element<'_>) -> Result<()> {
        for attr in ["component", "pending", "error"] {
            if let Some(target) = el.attr(attr) {
                if self.plan.fragments.contains_key(target) {
                    return Err(invalid_fragment_usage_error(
                        self.caller_tag,
                        &format!(
                            "`<route {attr}=\"{target}\">` cannot reference `<template w-inline>` fragment <{target}> (routes require a mountable component)"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn contains_any_fragment_tag(
    source: &str,
    fragments: &HashMap<String, CompiledInlineFragment>,
) -> bool {
    fragments.keys().any(|tag| source.contains(tag.as_str()))
}

fn collect_host_mode_offsets(
    source: &str,
    fragments: &HashMap<String, CompiledInlineFragment>,
) -> Vec<usize> {
    if !fragments
        .values()
        .any(|f| f.mode == InlineFragmentMode::Host)
    {
        return Vec::new();
    }
    let mut offsets = Vec::new();
    let mut stack = Vec::with_capacity(8);
    stack.push(0..source.len());
    while let Some(range) = stack.pop() {
        for event in Walker::new_range(source, range.start, range.end) {
            let Event::Element(el) = event else {
                continue;
            };
            if fragments
                .get(el.name())
                .is_some_and(|f| f.mode == InlineFragmentMode::Host)
            {
                offsets.push(el.start);
            }
            if !el.self_closing() && !el.is_void() && !is_raw_skip(el.name()) {
                let inner = el.inner();
                if !inner.is_empty() {
                    stack.push(inner);
                }
            }
        }
    }
    offsets.sort_unstable();
    offsets
}

fn analyze_attr_target(tag: &str, body_html: &str) -> Result<(FragmentAttrTarget, Option<usize>)> {
    let mut explicit: Vec<usize> = Vec::new();
    let mut top_elements: Vec<(usize, bool)> = Vec::new();
    let mut has_top_text = false;
    let mut stack = vec![(0..body_html.len(), true)];

    while let Some((range, top_level)) = stack.pop() {
        for event in Walker::new_range(body_html, range.start, range.end) {
            match event {
                Event::Text(t) if top_level && !t.trim().is_empty() => {
                    has_top_text = true;
                }
                Event::Element(el) => {
                    if top_level {
                        let is_concrete = !matches!(el.name(), "if" | "for" | "template")
                            && !el.name().eq_ignore_ascii_case("slot");
                        top_elements.push((el.start, is_concrete));
                    }
                    if el.attrs().any(|a| a.name.eq_ignore_ascii_case("w-attrs")) {
                        if matches!(el.name(), "if" | "for" | "template")
                            || el.name().eq_ignore_ascii_case("slot")
                        {
                            return Err(ambiguous_attr_decl_error(
                                tag,
                                "`w-attrs` must be placed on a concrete HTML element",
                            ));
                        }
                        explicit.push(el.start);
                    }
                    if !el.self_closing() && !el.is_void() && !is_raw_skip(el.name()) {
                        let inner = el.inner();
                        if !inner.is_empty() {
                            stack.push((inner, false));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if explicit.len() > 1 {
        return Err(ambiguous_attr_decl_error(
            tag,
            "at most one element in a `<template w-inline>` fragment may declare `w-attrs`",
        ));
    }
    let single_outer = if !has_top_text && top_elements.len() == 1 && top_elements[0].1 {
        Some(top_elements[0].0)
    } else {
        None
    };
    let attr_target = if let Some(&off) = explicit.first() {
        FragmentAttrTarget::ExplicitOffset(off)
    } else if let Some(off) = single_outer {
        FragmentAttrTarget::SingleRoot(off)
    } else {
        FragmentAttrTarget::None
    };
    Ok((attr_target, single_outer))
}

fn topological_fragment_order(
    raw_bodies: &BTreeMap<String, (String, bool, InlineFragmentMode)>,
) -> Result<Vec<String>> {
    let mut deps_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut reverse: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut in_degree: BTreeMap<&str, usize> = BTreeMap::new();

    for (tag, (body, _, _)) in raw_bodies {
        let mut deps = Vec::new();
        let mut stack = Vec::with_capacity(8);
        stack.push(0..body.len());
        while let Some(range) = stack.pop() {
            for event in Walker::new_range(body, range.start, range.end) {
                let Event::Element(el) = event else {
                    continue;
                };
                if el.name() != tag.as_str() || el.start > 0 {
                    if let Some((dep_key, _)) = raw_bodies.get_key_value(el.name()) {
                        if !deps.contains(&dep_key.as_str()) {
                            deps.push(dep_key.as_str());
                        }
                    }
                }
                if !el.self_closing() && !el.is_void() && !is_raw_skip(el.name()) {
                    let inner = el.inner();
                    if !inner.is_empty() {
                        stack.push(inner);
                    }
                }
            }
        }
        in_degree.insert(tag.as_str(), deps.len());
        for &dep in &deps {
            reverse.entry(dep).or_default().push(tag.as_str());
        }
        deps_of.insert(tag.as_str(), deps);
    }

    let mut ready: BTreeSet<&str> = in_degree
        .iter()
        .filter_map(|(&t, &d)| (d == 0).then_some(t))
        .collect();
    let mut order = Vec::with_capacity(raw_bodies.len());
    while let Some(tag) = ready.pop_first() {
        order.push(tag.to_string());
        if let Some(parents) = reverse.get(tag) {
            for &p in parents {
                if let Some(deg) = in_degree.get_mut(p) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(p);
                    }
                }
            }
        }
    }

    if order.len() != raw_bodies.len() {
        let cycle_tag = in_degree
            .iter()
            .find_map(|(&t, &d)| (d > 0).then_some(t))
            .unwrap_or("fragment");
        return Err(Diagnostic::error(format!(
            "recursive `<template w-inline>` fragment reference involving <{cycle_tag}>"
        ))
        .code(codes::RECURSIVE_TEMPLATE)
        .component(cycle_tag)
        .help("break the compile-time cycle between `<template w-inline>` fragments")
        .into());
    }
    Ok(order)
}

fn is_raw_skip(name: &str) -> bool {
    name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("textarea")
        || name.eq_ignore_ascii_case("title")
}

#[cold]
#[inline(never)]
fn inline_fragment_with_script_error(tag: &str) -> ParserError {
    Diagnostic::error(format!(
        "`<template w-inline>` fragment <{tag}> cannot have a client script"
    ))
    .code(codes::INLINE_FRAGMENT_WITH_SCRIPT)
    .component(tag)
    .help(format!(
        "remove `{tag}.ts`/`.js` (and any `componentModules` entry) to keep <{tag}> a zero-runtime hostless fragment, or drop `w-inline` to use a custom element host"
    ))
    .into()
}

#[cold]
#[inline(never)]
fn invalid_fragment_usage_error(tag: &str, title: &str) -> ParserError {
    Diagnostic::error(title)
        .code(codes::INVALID_INLINE_FRAGMENT)
        .component(tag)
        .help("use `<template w-inline>` only for stateless markup/slot fragments expanded inside templates")
        .into()
}

#[cold]
#[inline(never)]
fn ambiguous_attr_decl_error(tag: &str, title: &str) -> ParserError {
    Diagnostic::error(title)
        .code(codes::AMBIGUOUS_FRAGMENT_ATTR_TARGET)
        .component(tag)
        .help("declare `w-attrs` on a single concrete HTML element inside `<template w-inline>`")
        .into()
}
