// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time compiler inlining for pure Light-DOM scriptless leaf components.
//!
//! Pure Light-DOM scriptless components (effective Light DOM, no authored
//! `.ts`/`.js` module, no `w-render`/`w-hydrate` policy, no `<boundary>` /
//! `<route>` / `<outlet>` / `<if lazy>` / named `<for id>` / `<slot>` /
//! `<script>` / `<style>`) are expanded into their enclosing component
//! templates at build time while preserving the outer `<my-leaf ...>` host
//! element and its non-complex HTML attributes.
//!
//! Inlining is **all-or-nothing per component tag** so the browser's global
//! `customElements` registry never upgrades an inlined host element. All
//! graph analyses and template rewrites are strictly iterative (no recursion,
//! no regex) and bounded by explicit depth and byte-growth budgets.

pub(crate) mod fragment;
mod fragment_rewrite;
mod rewrite;
pub(crate) mod slots;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;

use webui_protocol::WebUIFragmentRecords;

use crate::component_policy::parse_component_render_policy;
use crate::component_registry::{Component, ComponentRegistry};
use crate::html_parser::{self as html, Element, Event, Walker};
use crate::{
    analyze_component_dom_with_diagnostic_source, css_light, native_property, ConditionParser,
    DomStrategy, HtmlParser,
};

use rewrite::{
    collect_free_roots, expand_call_site, parse_call_site_attrs, split_for_each, CallSiteScope,
    InlineBody,
};

/// Maximum transitive inlining nesting depth.
const MAX_INLINE_DEPTH: usize = 8;

/// Maximum effective body size (bytes) for a single-call-site leaf component.
const MAX_INLINE_SINGLE_USE_BYTES: usize = 8 * 1024;

/// Maximum effective body size (bytes) for a multi-call-site leaf component.
const MAX_INLINE_MULTI_USE_BODY_BYTES: usize = 1024;

/// Maximum total duplicated bytes (`body_len * (call_sites - 1)`) for one leaf.
const MAX_INLINE_TOTAL_GROWTH_BYTES: usize = 4 * 1024;

/// Maximum cumulative inline expansion growth (bytes) within any single parent.
const MAX_PARENT_INLINE_GROWTH_BYTES: usize = 16 * 1024;

/// Expanded HTML and sideband metadata produced when inlining into one parent.
pub(crate) struct InlinedTemplate {
    pub(crate) html: String,
    /// Sorted byte offsets in `html` of inlined `<leaf-tag>` opening tags.
    pub(crate) inlined_host_offsets: Vec<usize>,
    /// Sorted `(byte_offset, css_tag)` pairs in exact cascade order.
    pub(crate) inlined_style_sites: Vec<(usize, String)>,
    /// Deduplicated leaf tags inlined into this template.
    pub(crate) inlined_tags: Vec<String>,
}

/// Prepared body for one committed all-or-nothing inlined leaf component.
struct CommittedLeaf {
    html: String,
    has_css: bool,
    contains_for: bool,
    depth: usize,
    inlined_host_offsets: Vec<usize>,
    inlined_style_sites: Vec<(usize, String)>,
    inlined_tags: Vec<String>,
}

/// Precomputed build-wide inlining plan for one top-level `HtmlParser::parse`.
pub(crate) struct InlinePlan {
    leaves: HashMap<String, CommittedLeaf>,
    parents_with_inlined_children: HashSet<String>,
    parent_shadowed_roots: HashMap<String, HashSet<String>>,
}

struct ComponentScan {
    direct_children: Vec<String>,
    route_targets: Vec<String>,
    boundary_children: HashSet<String>,
    passed_props: Vec<(String, Vec<String>)>,
    call_counts: HashMap<String, usize>,
    contains_for: bool,
    leaf_disqualified: bool,
}

struct ValidationContext<'a> {
    infos: &'a BTreeMap<String, ComponentInfo>,
    expanded_bodies: &'a HashMap<String, InlinedTemplate>,
    parent_shadowed_roots: &'a HashMap<String, HashSet<String>>,
    parent_growth: &'a HashMap<String, usize>,
    condition_parser: &'a ConditionParser,
}

struct ComponentInfo {
    effective_body: String,
    has_css: bool,
    is_scripted: bool,
    contains_for: bool,
    direct_children: Vec<String>,
    call_counts: HashMap<String, usize>,
    free_roots: BTreeSet<String>,
}

/// Inputs for building a compile-time Light-DOM inlining plan.
pub(crate) struct InlinePlanInput<'a> {
    pub(crate) registry: &'a ComponentRegistry,
    pub(crate) dom_strategy: DomStrategy,
    pub(crate) entry_id: &'a str,
    pub(crate) entry_html: &'a str,
    pub(crate) component_asset_roots: &'a HashSet<String>,
    pub(crate) external_client_owned: &'a HashSet<String>,
    pub(crate) already_materialized: &'a WebUIFragmentRecords,
    pub(crate) allow_late_manifests: bool,
    pub(crate) fragment_plan: Option<&'a fragment::FragmentPlan>,
}

impl InlinePlan {
    pub(crate) fn committed_leaf_tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self.leaves.keys().cloned().collect();
        tags.sort_unstable();
        tags
    }

    /// Analyze the reachable component graph from `entry_html` and build an
    /// all-or-nothing inlining plan.
    pub(crate) fn build(input: InlinePlanInput<'_>) -> Self {
        let InlinePlanInput {
            registry,
            dom_strategy,
            entry_id,
            entry_html,
            component_asset_roots,
            external_client_owned,
            already_materialized,
            allow_late_manifests,
            fragment_plan,
        } = input;
        if registry.is_empty() {
            return Self::empty();
        }
        let condition_parser = ConditionParser::new();
        let entry_is_component = registry.contains(entry_id);
        let mut non_inlinable: HashSet<String> = component_asset_roots.clone();
        non_inlinable.extend(external_client_owned.iter().cloned());
        for existing in already_materialized.keys() {
            if registry.contains(existing) {
                non_inlinable.insert(existing.clone());
            }
        }
        let mut seeds: Vec<String> = Vec::new();
        let mut passed_props_to: HashMap<String, HashSet<String>> = HashMap::new();

        let entry_scan = scan_html_graph(entry_html, registry, &condition_parser);
        for target in &entry_scan.route_targets {
            non_inlinable.insert(target.clone());
            seeds.push(target.clone());
        }
        for child in &entry_scan.boundary_children {
            non_inlinable.insert(child.clone());
            seeds.push(child.clone());
        }
        for child in &entry_scan.direct_children {
            if !entry_is_component {
                non_inlinable.insert(child.clone());
            }
            seeds.push(child.clone());
        }
        for (child, props) in entry_scan.passed_props {
            passed_props_to.entry(child).or_default().extend(props);
        }
        if entry_is_component {
            non_inlinable.insert(entry_id.to_string());
            seeds.push(entry_id.to_string());
        }
        for root in component_asset_roots {
            if registry.contains(root) {
                seeds.push(root.clone());
            }
        }

        let mut infos: BTreeMap<String, ComponentInfo> = BTreeMap::new();
        let mut work = seeds;
        while let Some(tag) = work.pop() {
            if infos.contains_key(&tag) || fragment_plan.is_some_and(|fp| fp.contains(&tag)) {
                continue;
            }
            let Some(component) = registry.get(&tag) else {
                continue;
            };
            let expanded_comp_html = fragment_plan
                .and_then(|fp| {
                    fp.expand_caller(
                        &tag,
                        &component.html_content,
                        Some(&component.html_content),
                        &condition_parser,
                    )
                    .ok()
                    .flatten()
                })
                .map(|exp| exp.html);
            let has_expanded_fragment = expanded_comp_html.is_some();
            let comp_source = expanded_comp_html
                .as_deref()
                .unwrap_or(&component.html_content);
            let scan = scan_html_graph(comp_source, registry, &condition_parser);
            for target in &scan.route_targets {
                non_inlinable.insert(target.clone());
                work.push(target.clone());
            }
            for child in &scan.boundary_children {
                non_inlinable.insert(child.clone());
            }
            let (effective_body, leaf_ok, free_roots) = analyze_candidate(
                component,
                comp_source,
                registry,
                dom_strategy,
                (&scan, &condition_parser),
            );
            for (child, props) in scan.passed_props {
                passed_props_to.entry(child).or_default().extend(props);
            }
            for child in &scan.direct_children {
                work.push(child.clone());
            }
            // Conservatively keep components containing expanded `<template w-inline>`
            // fragments materialized so fragment style sites and `w-inline="host"`
            // wrappers stay attached to their compiled parent record.
            if !leaf_ok || has_expanded_fragment {
                non_inlinable.insert(tag.clone());
            }
            let is_scripted = component.is_client_owned || external_client_owned.contains(&tag);
            infos.insert(
                tag,
                ComponentInfo {
                    effective_body,
                    has_css: component.css_content.is_some(),
                    is_scripted,
                    contains_for: scan.contains_for,
                    direct_children: scan.direct_children,
                    call_counts: scan.call_counts,
                    free_roots,
                },
            );
        }

        if infos.is_empty() {
            return Self::empty();
        }

        // Preserve specs/component-assets.md style-coverage contract: CSS-bearing
        // components reachable from component asset roots stay materialized, and
        // on split builds all asset-root descendants stay materialized so
        // generated `.webui.js` modules never depend on late manifest ownership.
        if !component_asset_roots.is_empty() {
            mark_asset_root_css_non_inlinable(
                component_asset_roots,
                &infos,
                allow_late_manifests,
                &mut non_inlinable,
            );
        }

        // Cycles cannot be inlined; let HtmlParser report RECURSIVE_TEMPLATE.
        mark_cycles_non_inlinable(&infos, &mut non_inlinable);

        // Compute shadowed roots per scriptless parent (own free roots + all props passed to it).
        let mut parent_shadowed_roots: HashMap<String, HashSet<String>> =
            HashMap::with_capacity(infos.len());
        for (tag, info) in &infos {
            if info.is_scripted {
                continue;
            }
            let mut shadowed: HashSet<String> = info.free_roots.iter().cloned().collect();
            if let Some(passed) = passed_props_to.get(tag) {
                shadowed.extend(passed.iter().cloned());
            }
            parent_shadowed_roots.insert(tag.clone(), shadowed);
        }

        // Compute reverse parent links and total call-site counts per tag.
        let mut parents_of: HashMap<String, Vec<String>> = HashMap::new();
        let mut total_calls: HashMap<String, usize> = HashMap::new();
        for (parent_tag, info) in &infos {
            for (child_tag, &count) in &info.call_counts {
                *total_calls.entry(child_tag.clone()).or_insert(0) += count;
                parents_of
                    .entry(child_tag.clone())
                    .or_default()
                    .push(parent_tag.clone());
            }
        }
        for parents in parents_of.values_mut() {
            parents.sort_unstable();
            parents.dedup();
        }

        let order = bottom_up_order(&infos, &non_inlinable);
        let mut leaves: HashMap<String, CommittedLeaf> = HashMap::new();
        let mut parent_growth: HashMap<String, usize> = HashMap::new();
        let mut expanded_bodies: HashMap<String, InlinedTemplate> = HashMap::new();
        let mut parents_with_inlined_children: HashSet<String> = HashSet::new();

        for tag in &order {
            let Some(info) = infos.get(tag) else {
                continue;
            };
            let has_inlined_child = info
                .direct_children
                .iter()
                .any(|child| leaves.contains_key(child));
            let (working_html, working_offsets, working_styles, working_tags, working_depth) =
                if has_inlined_child {
                    let shadowed = parent_shadowed_roots.get(tag).cloned().unwrap_or_default();
                    let Some((expanded, max_child_depth)) = expand_html_with_leaves(
                        &info.effective_body,
                        (&[], &[]),
                        (info.is_scripted, &shadowed),
                        &leaves,
                        &condition_parser,
                    ) else {
                        non_inlinable.insert(tag.clone());
                        continue;
                    };
                    parents_with_inlined_children.insert(tag.clone());
                    let html = expanded.html.clone();
                    let offsets = expanded.inlined_host_offsets.clone();
                    let styles = expanded.inlined_style_sites.clone();
                    let tags = expanded.inlined_tags.clone();
                    expanded_bodies.insert(tag.clone(), expanded);
                    (html, offsets, styles, tags, max_child_depth + 1)
                } else {
                    (
                        info.effective_body.clone(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        1,
                    )
                };

            if non_inlinable.contains(tag) || working_depth > MAX_INLINE_DEPTH {
                continue;
            }
            let call_sites = total_calls.get(tag).copied().unwrap_or(0);
            if call_sites == 0 || !within_leaf_size_budget(working_html.len(), call_sites) {
                continue;
            }

            let child_contains_for = info
                .direct_children
                .iter()
                .any(|child| leaves.get(child).is_some_and(|leaf| leaf.contains_for));
            let candidate = CommittedLeaf {
                html: working_html,
                has_css: info.has_css,
                contains_for: info.contains_for || child_contains_for,
                depth: working_depth,
                inlined_host_offsets: working_offsets,
                inlined_style_sites: working_styles,
                inlined_tags: working_tags,
            };

            let Some(parent_tags) = parents_of.get(tag) else {
                continue;
            };
            let val_ctx = ValidationContext {
                infos: &infos,
                expanded_bodies: &expanded_bodies,
                parent_shadowed_roots: &parent_shadowed_roots,
                parent_growth: &parent_growth,
                condition_parser: &condition_parser,
            };
            let Some(growth_deltas) =
                validate_all_call_sites(tag, &candidate, parent_tags, &val_ctx)
            else {
                continue;
            };

            for (parent_tag, delta) in growth_deltas {
                *parent_growth.entry(parent_tag.clone()).or_insert(0) += delta;
                parents_with_inlined_children.insert(parent_tag);
            }
            leaves.insert(tag.clone(), candidate);
        }

        Self {
            leaves,
            parents_with_inlined_children,
            parent_shadowed_roots,
        }
    }

    fn empty() -> Self {
        Self {
            leaves: HashMap::new(),
            parents_with_inlined_children: HashSet::new(),
            parent_shadowed_roots: HashMap::new(),
        }
    }

    /// Expand committed inlined leaf children inside `parent_tag`'s built HTML,
    /// accurately remapping any pre-existing fragment host offsets and style
    /// sites across the expanded output.
    ///
    /// Returns `None` without allocating when `parent_tag` has no inlined
    /// children.
    pub(crate) fn expand_parent_template(
        &self,
        parent_tag: &str,
        built_html: &str,
        parent_is_scripted: bool,
        (seed_hosts, seed_styles): (&[usize], &[(usize, String)]),
    ) -> Option<InlinedTemplate> {
        if self.leaves.is_empty() || !self.parents_with_inlined_children.contains(parent_tag) {
            return None;
        }
        let empty_shadowed = HashSet::new();
        let shadowed = self
            .parent_shadowed_roots
            .get(parent_tag)
            .unwrap_or(&empty_shadowed);
        let condition_parser = ConditionParser::new();
        let (expanded, _) = expand_html_with_leaves(
            built_html,
            (seed_hosts, seed_styles),
            (parent_is_scripted, shadowed),
            &self.leaves,
            &condition_parser,
        )?;
        (!expanded.inlined_host_offsets.is_empty()).then_some(expanded)
    }

    /// Evict `tag` (and any committed leaf that transitively inlined `tag`)
    /// from the plan, returning every evicted leaf tag name so the parser can
    /// rebuild affected cached parents cleanly.
    pub(crate) fn evict_leaf(&mut self, tag: &str) -> Vec<String> {
        let mut evicted = Vec::new();
        let mut queue = vec![tag.to_string()];
        while let Some(current) = queue.pop() {
            let removed = self.leaves.remove(&current).is_some();
            if removed || current == tag {
                if !evicted.contains(&current) {
                    evicted.push(current.clone());
                }
                let dependents: Vec<String> = self
                    .leaves
                    .iter()
                    .filter(|(_, leaf)| leaf.inlined_tags.iter().any(|t| t == &current))
                    .map(|(k, _)| k.clone())
                    .collect();
                queue.extend(dependents);
            }
        }
        evicted
    }
}

fn is_empty_leaf_body(html: &str) -> bool {
    html.is_empty() || crate::is_formatting_whitespace(html)
}

fn within_leaf_size_budget(body_len: usize, call_sites: usize) -> bool {
    if body_len == 0 {
        return true;
    }
    if call_sites <= 1 {
        return body_len <= MAX_INLINE_SINGLE_USE_BYTES;
    }
    body_len <= MAX_INLINE_MULTI_USE_BODY_BYTES
        && body_len.saturating_mul(call_sites - 1) <= MAX_INLINE_TOTAL_GROWTH_BYTES
}

fn analyze_candidate(
    component: &Component,
    comp_source: &str,
    registry: &ComponentRegistry,
    dom_strategy: DomStrategy,
    (scan, condition_parser): (&ComponentScan, &ConditionParser),
) -> (String, bool, BTreeSet<String>) {
    let authored = registry.component_authored_source(&component.tag_name);
    let dom = match analyze_component_dom_with_diagnostic_source(
        &component.tag_name,
        comp_source,
        dom_strategy,
        authored.as_deref(),
    ) {
        Ok(dom) => dom,
        Err(_) => return (comp_source.to_string(), false, BTreeSet::new()),
    };

    let policy_authored = match parse_component_render_policy(&component.tag_name, comp_source) {
        Ok(policy) => {
            policy.is_authored() || crate::is_root_directive_template_wrapper(comp_source)
        }
        Err(_) => return (comp_source.to_string(), false, BTreeSet::new()),
    };

    let effective_body = extract_effective_body(comp_source, dom.authored_light_root);
    let free_roots = collect_free_roots(&effective_body, condition_parser);
    let css_ok = if !dom.uses_shadow_dom {
        component
            .css_content
            .as_deref()
            .is_none_or(|css| css_light::validate_global_css(&component.tag_name, css).is_ok())
    } else {
        false
    };

    let leaf_ok = !component.is_client_owned
        && !dom.uses_shadow_dom
        && dom.inline_fragment_root.is_none()
        && !policy_authored
        && !scan.leaf_disqualified
        && !contains_opening_template_tag(&effective_body)
        && css_ok
        // Keep components defining CSS custom properties (`--*`) materialized
        // so `token_analysis()` preserves their token-definition ancestry scope.
        && component.css_definitions.is_empty()
        && free_roots.is_some();

    (effective_body, leaf_ok, free_roots.unwrap_or_default())
}

fn contains_opening_template_tag(html: &str) -> bool {
    if !slots::contains_ascii_case_insensitive(html, b"<template") {
        return false;
    }
    let mut stack = Vec::with_capacity(8);
    stack.push((0..html.len(), crate::plugin::webui::MarkupNamespace::Html));
    while let Some((range, ns)) = stack.pop() {
        for event in Walker::new_range(html, range.start, range.end) {
            if let Event::Element(el) = event {
                let name = el.name();
                if (ns.is_html_context() || ns.is_dynamic_annotation_xml())
                    && name.eq_ignore_ascii_case("template")
                {
                    return true;
                }
                if !el.self_closing()
                    && !(ns.is_html_context() && (el.is_void() || is_raw_text_scan_skip(name)))
                {
                    let inner = el.inner();
                    if !inner.is_empty() {
                        let child_ns =
                            ns.child_for_element(name, el.attrs().map(|a| (a.name, a.value)));
                        stack.push((inner, child_ns));
                    }
                }
            }
        }
    }
    false
}

fn find_sole_root_template_start(source: &str) -> Option<usize> {
    let (trimmed, offset) = html::leading_content(source.trim_end());
    let tag = html::parse_tag(trimmed)?;
    if tag.closing || tag.self_closing || !tag.name.eq_ignore_ascii_case("template") {
        return None;
    }
    let is_root_wrapper = tag
        .attrs()
        .any(|a| a.name.eq_ignore_ascii_case("shadowrootmode"))
        || tag.attrs().all(|a| {
            a.name.eq_ignore_ascii_case("w-inline")
                || crate::is_component_root_directive_attr(a.name)
        });
    if !is_root_wrapper {
        return None;
    }
    let (_, close_end) = html::find_matching_end_in_html(trimmed, tag.name, tag.close + 1)?;
    let (tail, _) = html::leading_content(&trimmed[close_end..]);
    tail.is_empty().then_some(offset)
}

fn extract_effective_body(html: &str, authored_light_root: Option<(usize, usize)>) -> String {
    let raw = match authored_light_root {
        Some((start, end)) => &html[start..end],
        None => {
            let trimmed_end = html.trim_end();
            html::leading_content(trimmed_end).0
        }
    };
    strip_html_comments(raw)
}

pub(crate) fn strip_html_comments(input: &str) -> String {
    if !input.contains("<!--") {
        return input.to_string();
    }
    use crate::plugin::webui::MarkupNamespace;
    // Walk actual HTML lexer comment tokens via `Walker` so `<!--...-->`
    // inside quoted attribute values (e.g. `data-label="a<!--literal-->b"`)
    // is preserved verbatim.
    let mut comment_ranges: Vec<Range<usize>> = Vec::new();
    let mut stack = Vec::with_capacity(8);
    stack.push((0..input.len(), MarkupNamespace::Html));
    while let Some((range, ns)) = stack.pop() {
        for event in Walker::new_range_in_namespace(input, range.start, range.end, ns) {
            match event {
                Event::Comment(r) => comment_ranges.push(r),
                Event::Element(el) => {
                    if !el.self_closing()
                        && !(ns.is_html_context()
                            && (el.is_void() || is_raw_text_scan_skip(el.name())))
                    {
                        let inner = el.inner();
                        if !inner.is_empty() {
                            let child_ns = ns.child_for_element(
                                el.name(),
                                el.attrs().map(|a| (a.name, a.value)),
                            );
                            stack.push((inner, child_ns));
                        }
                    }
                }
                Event::Text(_) | Event::Declaration(_) | Event::ClosingTag(_) => {}
            }
        }
    }
    if comment_ranges.is_empty() {
        return input.to_string();
    }
    comment_ranges.sort_unstable_by_key(|r| r.start);
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    for r in comment_ranges {
        if r.start >= cursor {
            out.push_str(&input[cursor..r.start]);
            cursor = r.end;
        }
    }
    if cursor < input.len() {
        out.push_str(&input[cursor..]);
    }
    out
}

fn scan_html_graph(
    source: &str,
    registry: &ComponentRegistry,
    condition_parser: &ConditionParser,
) -> ComponentScan {
    use crate::plugin::webui::MarkupNamespace;
    enum Op {
        Range(Range<usize>, MarkupNamespace),
        ExitBoundary,
        ExitInertTemplate,
    }
    let sole_root_template_start = find_sole_root_template_start(source);
    let mut direct_children = Vec::new();
    let mut seen_children = HashSet::new();
    let mut route_targets = Vec::new();
    let mut boundary_children = HashSet::new();
    let mut passed_props = Vec::new();
    let mut call_counts: HashMap<String, usize> = HashMap::new();
    let mut contains_for = false;
    let mut leaf_disqualified = false;
    let mut in_boundary = false;
    let mut inert_template_depth = 0usize;
    let mut ops = vec![Op::Range(0..source.len(), MarkupNamespace::Html)];

    while let Some(op) = ops.pop() {
        match op {
            Op::ExitBoundary => in_boundary = false,
            Op::ExitInertTemplate => {
                inert_template_depth = inert_template_depth.saturating_sub(1);
            }
            Op::Range(range, ns) => {
                for event in Walker::new_range_in_namespace(source, range.start, range.end, ns) {
                    match event {
                        Event::Text(text) => {
                            if text.contains('<') || crate::i18n::contains_message_marker(text) {
                                leaf_disqualified = true;
                            }
                        }
                        Event::Comment(r) => {
                            if !source[r].ends_with("-->") {
                                leaf_disqualified = true;
                            }
                        }
                        Event::Declaration(r) => {
                            if !source[r].ends_with('>') {
                                leaf_disqualified = true;
                            }
                        }
                        Event::ClosingTag(_) => {
                            leaf_disqualified = true;
                        }
                        Event::Element(el) => {
                            let tail = el.close_end()..range.end;
                            if !tail.is_empty() {
                                ops.push(Op::Range(tail, ns));
                            }
                            if !el.self_closing()
                                && !(ns.is_html_context() && el.is_void())
                                && el.close_end() == el.content_end()
                            {
                                leaf_disqualified = true;
                            }
                            let name = el.name();
                            if name == "for" {
                                contains_for = true;
                            }
                            if name == "route" {
                                leaf_disqualified = true;
                                collect_route_targets_from_element(
                                    &el,
                                    registry,
                                    &mut route_targets,
                                    &mut boundary_children,
                                );
                                break;
                            }
                            if name == "boundary" {
                                leaf_disqualified = true;
                                if !el.self_closing() {
                                    ops.push(Op::ExitBoundary);
                                    ops.push(Op::Range(el.inner(), ns));
                                    in_boundary = true;
                                }
                                break;
                            }
                            if is_forbidden_leaf_element(&el) {
                                leaf_disqualified = true;
                            }
                            if element_has_forbidden_leaf_attrs(&el, condition_parser) {
                                leaf_disqualified = true;
                            }

                            if registry.contains(name) {
                                *call_counts.entry(name.to_string()).or_insert(0) += 1;
                                if seen_children.insert(name.to_string()) {
                                    direct_children.push(name.to_string());
                                }
                                if in_boundary || inert_template_depth > 0 {
                                    boundary_children.insert(name.to_string());
                                }
                                let props = collect_passed_prop_names(&el);
                                if !props.is_empty() {
                                    passed_props.push((name.to_string(), props));
                                }
                            }

                            if !el.self_closing()
                                && !(ns.is_html_context()
                                    && (el.is_void() || is_raw_text_scan_skip(name)))
                            {
                                let inner = el.inner();
                                if !inner.is_empty() {
                                    let is_inert_tpl = (ns.is_html_context()
                                        || ns.is_dynamic_annotation_xml())
                                        && name.eq_ignore_ascii_case("template")
                                        && sole_root_template_start != Some(el.start);
                                    if is_inert_tpl {
                                        ops.push(Op::ExitInertTemplate);
                                        inert_template_depth += 1;
                                    }
                                    let child_ns = ns.child_for_element(
                                        name,
                                        el.attrs().map(|a| (a.name, a.value)),
                                    );
                                    ops.push(Op::Range(inner, child_ns));
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    ComponentScan {
        direct_children,
        route_targets,
        boundary_children,
        passed_props,
        call_counts,
        contains_for,
        leaf_disqualified,
    }
}

fn is_raw_text_scan_skip(name: &str) -> bool {
    name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("textarea")
        || name.eq_ignore_ascii_case("title")
        || name.eq_ignore_ascii_case("xmp")
        || name.eq_ignore_ascii_case("iframe")
        || name.eq_ignore_ascii_case("noembed")
        || name.eq_ignore_ascii_case("noframes")
        || name.eq_ignore_ascii_case("plaintext")
}

fn is_forbidden_leaf_element(el: &Element<'_>) -> bool {
    let name = el.name();
    if name == "outlet" || name == "webui-hydrate" {
        return true;
    }
    if name == "if" {
        if el.has_attr("lazy")
            || crate::lazy::if_attribute_error(&el.tag).is_some()
            || el.attrs().any(|a| a.name.starts_with('@'))
        {
            return true;
        }
        return el.attr("condition").is_none();
    }
    if name == "for" {
        if el.has_attr("id") || el.has_attr("template") {
            return true;
        }
        if el.attrs().any(|a| !matches!(a.name, "each" | "key")) {
            return true;
        }
        let Some((item_var, _)) = el.attr("each").and_then(split_for_each) else {
            return true;
        };
        if let Some(raw_key) = el.attr("key") {
            if crate::parse_relative_repeat_key_expr("", item_var, raw_key).is_err() {
                return true;
            }
        }
        return false;
    }
    name.eq_ignore_ascii_case("slot")
        || name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("noscript")
        || name.eq_ignore_ascii_case("xmp")
        || name.eq_ignore_ascii_case("iframe")
        || name.eq_ignore_ascii_case("noembed")
        || name.eq_ignore_ascii_case("noframes")
        || name.eq_ignore_ascii_case("plaintext")
}

fn element_has_forbidden_leaf_attrs(el: &Element<'_>, condition_parser: &ConditionParser) -> bool {
    let is_custom = el.name().contains('-');
    let is_slot = el.name().eq_ignore_ascii_case("slot");
    for attr in el.attrs() {
        let name = attr.name;
        if is_slot
            && (!name.eq_ignore_ascii_case("name")
                || attr.value.is_some_and(HtmlParser::contains_handlebars))
        {
            return true;
        }
        if name.starts_with('@')
            || name == "w-ref"
            || name == "virtual-sticky"
            || name.starts_with("w-")
            || attr.value.is_some_and(crate::i18n::contains_message_marker)
        {
            return true;
        }
        if let Some(prop) = name.strip_prefix(':') {
            if !is_custom {
                let Some(spec) = native_property::resolve_native_property(el.name(), prop) else {
                    return true;
                };
                if matches!(spec.ssr, native_property::NativePropertySsr::None) {
                    return true;
                }
                if spec.kind == native_property::NativePropertyKind::Boolean {
                    let ok = attr
                        .value
                        .and_then(HtmlParser::extract_single_handlebars)
                        .and_then(|expr| condition_parser.parse(expr).ok())
                        .is_some();
                    if !ok {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn collect_route_targets_from_element(
    root: &Element<'_>,
    registry: &ComponentRegistry,
    out: &mut Vec<String>,
    boundary_children: &mut HashSet<String>,
) {
    let mut stack = Vec::with_capacity(4);
    stack.push((root.start..root.close_end(), false));
    let source = root.source();
    while let Some((range, in_route_boundary)) = stack.pop() {
        for event in Walker::new_range(source, range.start, range.end) {
            let Event::Element(el) = event else {
                continue;
            };
            let name = el.name();
            if name == "route" {
                for attr in ["component", "pending", "error"] {
                    if let Some(target) = el.attr(attr).filter(|t| !t.is_empty()) {
                        out.push(target.to_string());
                    }
                }
                if !el.self_closing() && !el.is_void() {
                    let inner = el.inner();
                    if !inner.is_empty() {
                        stack.push((inner, false));
                    }
                }
                continue;
            }
            if name == "boundary" {
                if !el.self_closing() && !el.is_void() {
                    let inner = el.inner();
                    if !inner.is_empty() {
                        stack.push((inner, true));
                    }
                }
                continue;
            }
            if in_route_boundary && registry.contains(name) {
                boundary_children.insert(name.to_string());
                out.push(name.to_string());
            }
            if !el.self_closing() && !el.is_void() && !is_raw_text_scan_skip(name) {
                let inner = el.inner();
                if !inner.is_empty() {
                    stack.push((inner, in_route_boundary));
                }
            }
        }
    }
}

fn collect_passed_prop_names(el: &Element<'_>) -> Vec<String> {
    let mut props = Vec::new();
    for attr in el.attrs() {
        let name = attr.name;
        if name.starts_with('@')
            || name == "key"
            || name.starts_with("w-")
            || HtmlParser::is_skipped_attribute(name)
        {
            continue;
        }
        let base = name.trim_prefix([':', '?']);
        props.push(webui_protocol::attrs::attribute_to_camel(base));
    }
    props
}

fn mark_asset_root_css_non_inlinable(
    roots: &HashSet<String>,
    infos: &BTreeMap<String, ComponentInfo>,
    all_descendants: bool,
    non_inlinable: &mut HashSet<String>,
) {
    let mut visited = HashSet::new();
    let mut stack: Vec<&str> = roots.iter().map(String::as_str).collect();
    while let Some(tag) = stack.pop() {
        if !visited.insert(tag) {
            continue;
        }
        let Some(info) = infos.get(tag) else {
            continue;
        };
        if all_descendants || info.has_css {
            non_inlinable.insert(tag.to_string());
        }
        for child in &info.direct_children {
            stack.push(child.as_str());
        }
    }
}

fn mark_cycles_non_inlinable(
    infos: &BTreeMap<String, ComponentInfo>,
    non_inlinable: &mut HashSet<String>,
) {
    // 0 = unvisited, 1 = on active stack, 2 = finished.
    let mut state: HashMap<&str, u8> = HashMap::with_capacity(infos.len());
    let mut path: Vec<&str> = Vec::new();
    let mut frames: Vec<(&str, usize)> = Vec::new();

    for start in infos.keys() {
        if state.get(start.as_str()).copied().unwrap_or(0) != 0 {
            continue;
        }
        state.insert(start.as_str(), 1);
        path.push(start.as_str());
        frames.push((start.as_str(), 0));

        while let Some((node, idx)) = frames.last_mut() {
            let children = infos
                .get(*node)
                .map_or(&[][..], |info| info.direct_children.as_slice());
            if *idx < children.len() {
                let next = children[*idx].as_str();
                *idx += 1;
                if !infos.contains_key(next) {
                    continue;
                }
                match state.get(next).copied().unwrap_or(0) {
                    0 => {
                        state.insert(next, 1);
                        path.push(next);
                        frames.push((next, 0));
                    }
                    1 => {
                        if let Some(pos) = path.iter().position(|&p| p == next) {
                            for &cyc in &path[pos..] {
                                non_inlinable.insert(cyc.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                let done = *node;
                frames.pop();
                path.pop();
                state.insert(done, 2);
            }
        }
    }
}

/// Deterministic bottom-up order (children before parents) over the component
/// graph, ignoring cycle back-edges.
fn bottom_up_order(
    infos: &BTreeMap<String, ComponentInfo>,
    non_inlinable: &HashSet<String>,
) -> Vec<String> {
    let mut remaining_children: BTreeMap<&str, usize> = BTreeMap::new();
    let mut parents_of: HashMap<&str, Vec<&str>> = HashMap::new();

    for (tag, info) in infos {
        let mut count = 0usize;
        for child in &info.direct_children {
            if infos.contains_key(child.as_str())
                && child != tag
                && !(non_inlinable.contains(tag.as_str()) && non_inlinable.contains(child.as_str()))
            {
                count += 1;
                parents_of
                    .entry(child.as_str())
                    .or_default()
                    .push(tag.as_str());
            }
        }
        remaining_children.insert(tag.as_str(), count);
    }

    let mut ready: BTreeSet<&str> = remaining_children
        .iter()
        .filter_map(|(&tag, &deg)| (deg == 0).then_some(tag))
        .collect();
    let mut order = Vec::with_capacity(infos.len());
    let mut emitted = HashSet::with_capacity(infos.len());

    while let Some(tag) = ready.pop_first() {
        if !emitted.insert(tag) {
            continue;
        }
        order.push(tag.to_string());
        if let Some(parents) = parents_of.get(tag) {
            for &parent in parents {
                if let Some(deg) = remaining_children.get_mut(parent) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(parent);
                    }
                }
            }
        }
    }
    for tag in infos.keys() {
        if emitted.insert(tag.as_str()) {
            order.push(tag.clone());
        }
    }
    order
}

/// Dry-run every call site of `target_tag` across all its reachable parents.
/// Returns per-parent byte-growth deltas if every call site succeeds within
/// budget; returns `None` if ANY call site fails (all-or-nothing).
fn validate_all_call_sites(
    target_tag: &str,
    candidate: &CommittedLeaf,
    parent_tags: &[String],
    ctx: &ValidationContext<'_>,
) -> Option<Vec<(String, usize)>> {
    let body = InlineBody {
        tag_name: target_tag,
        html: &candidate.html,
        has_css: candidate.has_css,
        inlined_host_offsets: &candidate.inlined_host_offsets,
        inlined_style_sites: &candidate.inlined_style_sites,
        inlined_tags: &candidate.inlined_tags,
    };
    let empty_shadowed = HashSet::new();
    let mut deltas = Vec::with_capacity(parent_tags.len());
    let mut total_leaf_delta = 0usize;
    let mut max_site_delta = 0usize;
    let mut total_sites = 0usize;

    for parent_tag in parent_tags {
        let info = ctx.infos.get(parent_tag)?;
        // A `<for>`-owning scriptless component acts as an O(1) dormant SSR
        // boundary (`StaticTemplateHost`); inlining it into an eagerly
        // hydrating scripted parent would force O(N) eager hydration of all
        // repeat items on initial load.
        if info.is_scripted && candidate.contains_for {
            return None;
        }
        let source = ctx
            .expanded_bodies
            .get(parent_tag)
            .map_or(info.effective_body.as_str(), |exp| exp.html.as_str());
        let shadowed = ctx
            .parent_shadowed_roots
            .get(parent_tag)
            .unwrap_or(&empty_shadowed);
        let (delta, parent_max_site, sites) = dry_run_parent_call_sites(
            source,
            &body,
            info.is_scripted,
            shadowed,
            ctx.condition_parser,
        )?;
        let existing = ctx.parent_growth.get(parent_tag).copied().unwrap_or(0);
        if existing.saturating_add(delta) > MAX_PARENT_INLINE_GROWTH_BYTES {
            return None;
        }
        total_leaf_delta = total_leaf_delta.saturating_add(delta);
        max_site_delta = max_site_delta.max(parent_max_site);
        total_sites = total_sites.saturating_add(sites);
        deltas.push((parent_tag.clone(), delta));
    }

    // Enforce per-leaf and aggregate growth budgets on actual post-substitution
    // output so small templates expanded with large static props cannot bloat
    // the protocol across parents.
    if total_sites <= 1 {
        if total_leaf_delta > MAX_INLINE_SINGLE_USE_BYTES {
            return None;
        }
    } else if max_site_delta > MAX_INLINE_MULTI_USE_BODY_BYTES
        || total_leaf_delta.saturating_sub(candidate.html.len()) > MAX_INLINE_TOTAL_GROWTH_BYTES
    {
        return None;
    }

    Some(deltas)
}

fn dry_run_parent_call_sites(
    source: &str,
    body: &InlineBody<'_>,
    parent_is_scripted: bool,
    parent_shadowed_roots: &HashSet<String>,
    condition_parser: &ConditionParser,
) -> Option<(usize, usize, usize)> {
    use crate::plugin::webui::MarkupNamespace;
    enum Op {
        Range(Range<usize>, MarkupNamespace),
        PopLoop,
        ExitBoundary,
    }
    let mut loop_vars: Vec<String> = Vec::new();
    let mut in_boundary = false;
    let mut total_delta = 0usize;
    let mut max_site_delta = 0usize;
    let mut site_count = 0usize;
    let mut ops = vec![Op::Range(0..source.len(), MarkupNamespace::Html)];

    while let Some(op) = ops.pop() {
        match op {
            Op::PopLoop => {
                loop_vars.pop();
            }
            Op::ExitBoundary => {
                in_boundary = false;
            }
            Op::Range(range, ns) => {
                for event in Walker::new_range_in_namespace(source, range.start, range.end, ns) {
                    let Event::Element(el) = event else {
                        continue;
                    };
                    let tail = el.close_end()..range.end;
                    if !tail.is_empty() {
                        ops.push(Op::Range(tail, ns));
                    }
                    if el.name() == "boundary" {
                        if !el.self_closing() {
                            ops.push(Op::ExitBoundary);
                            ops.push(Op::Range(el.inner(), ns));
                            in_boundary = true;
                        }
                        break;
                    }
                    if el.name() == "for" {
                        let item = el
                            .attr("each")
                            .and_then(split_for_each)
                            .map(|(item, _)| item.to_string());
                        if !el.self_closing() {
                            if let Some(item) = item {
                                ops.push(Op::PopLoop);
                                ops.push(Op::Range(el.inner(), ns));
                                loop_vars.push(item);
                            } else {
                                ops.push(Op::Range(el.inner(), ns));
                            }
                        }
                        break;
                    }
                    if el.name() == body.tag_name {
                        if in_boundary {
                            return None;
                        }
                        let call_site = parse_call_site_attrs(&el, condition_parser)?;
                        let scope = CallSiteScope {
                            enclosing_loop_vars: &loop_vars,
                            parent_is_scripted,
                            parent_shadowed_roots,
                        };
                        let expanded =
                            expand_call_site(&el, &call_site, body, &scope, condition_parser)?;
                        let original_len = el.close_end().saturating_sub(el.start);
                        let site_delta = expanded.html.len().saturating_sub(original_len);
                        total_delta = total_delta.saturating_add(site_delta);
                        max_site_delta = max_site_delta.max(site_delta);
                        site_count = site_count.saturating_add(1);
                        if is_empty_leaf_body(body.html) && !el.self_closing() {
                            let inner = el.inner();
                            if !inner.is_empty() {
                                ops.push(Op::Range(inner, ns));
                            }
                        }
                        break;
                    }
                    if !el.self_closing()
                        && !(ns.is_html_context()
                            && (el.is_void() || is_raw_text_scan_skip(el.name())))
                    {
                        let inner = el.inner();
                        if !inner.is_empty() {
                            let child_ns = ns.child_for_element(
                                el.name(),
                                el.attrs().map(|a| (a.name, a.value)),
                            );
                            ops.push(Op::Range(inner, child_ns));
                        }
                    }
                    break;
                }
            }
        }
    }
    Some((total_delta, max_site_delta, site_count))
}

/// Expand all committed leaf call sites in `source` iteratively in exact
/// left-to-right document order while remapping any pre-existing fragment host
/// offsets and style sites (`seed_hosts`, `seed_styles`) to exact post-expansion
/// offsets.
fn expand_html_with_leaves(
    source: &str,
    (seed_hosts, seed_styles): (&[usize], &[(usize, String)]),
    (parent_is_scripted, parent_shadowed_roots): (bool, &HashSet<String>),
    leaves: &HashMap<String, CommittedLeaf>,
    condition_parser: &ConditionParser,
) -> Option<(InlinedTemplate, usize)> {
    use crate::plugin::webui::MarkupNamespace;
    enum Op<'a> {
        Range(Range<usize>, MarkupNamespace),
        EmitClose(&'a str, usize),
        PopLoop,
        ExitBoundary,
    }
    let mut output = String::with_capacity(source.len());
    let mut inlined_host_offsets = Vec::with_capacity(seed_hosts.len());
    let mut inlined_style_sites = Vec::with_capacity(seed_styles.len());
    let mut inlined_tags = Vec::new();
    let mut seen_tags = HashSet::new();
    let mut loop_vars: Vec<String> = Vec::new();
    let mut in_boundary = false;
    let mut max_child_depth = 0usize;
    let mut seed_style_cursor = 0usize;
    let mut ops = vec![Op::Range(0..source.len(), MarkupNamespace::Html)];

    let flush_seed_styles_up_to =
        |up_to: usize,
         out_pos: usize,
         cursor: &mut usize,
         out_styles: &mut Vec<(usize, String)>| {
            while *cursor < seed_styles.len() && seed_styles[*cursor].0 <= up_to {
                out_styles.push((out_pos, seed_styles[*cursor].1.clone()));
                *cursor += 1;
            }
        };

    while let Some(op) = ops.pop() {
        match op {
            Op::EmitClose(name, content_end) => {
                if !seed_styles.is_empty() {
                    flush_seed_styles_up_to(
                        content_end,
                        output.len(),
                        &mut seed_style_cursor,
                        &mut inlined_style_sites,
                    );
                }
                output.push_str("</");
                output.push_str(name);
                output.push('>');
            }
            Op::PopLoop => {
                loop_vars.pop();
            }
            Op::ExitBoundary => {
                in_boundary = false;
            }
            Op::Range(range, ns) => {
                let mut pos = range.start;
                for event in Walker::new_range_in_namespace(source, range.start, range.end, ns) {
                    match event {
                        Event::Text(text) => {
                            let t_end = pos + text.len();
                            if !seed_styles.is_empty() && t_end > pos {
                                flush_seed_styles_up_to(
                                    t_end - 1,
                                    output.len(),
                                    &mut seed_style_cursor,
                                    &mut inlined_style_sites,
                                );
                            }
                            output.push_str(text);
                            pos = t_end;
                        }
                        Event::Comment(r) | Event::Declaration(r) | Event::ClosingTag(r) => {
                            if !seed_styles.is_empty() && r.end > r.start {
                                flush_seed_styles_up_to(
                                    r.end - 1,
                                    output.len(),
                                    &mut seed_style_cursor,
                                    &mut inlined_style_sites,
                                );
                            }
                            output.push_str(&source[r.clone()]);
                            pos = r.end;
                        }
                        Event::Element(el) => {
                            if !seed_styles.is_empty() {
                                flush_seed_styles_up_to(
                                    el.start,
                                    output.len(),
                                    &mut seed_style_cursor,
                                    &mut inlined_style_sites,
                                );
                            }
                            let tail = el.close_end()..range.end;
                            if !tail.is_empty() {
                                ops.push(Op::Range(tail, ns));
                            }
                            if !in_boundary {
                                if let Some(leaf) = leaves.get(el.name()) {
                                    let call_site = parse_call_site_attrs(&el, condition_parser)?;
                                    if is_empty_leaf_body(&leaf.html) {
                                        if call_site.has_complex_binding {
                                            return None;
                                        }
                                        let base = output.len();
                                        inlined_host_offsets.push(base);
                                        if leaf.has_css {
                                            inlined_style_sites.push((base, el.name().to_string()));
                                        }
                                        if seen_tags.insert(el.name().to_string()) {
                                            inlined_tags.push(el.name().to_string());
                                        }
                                        max_child_depth = max_child_depth.max(leaf.depth);
                                        output.push('<');
                                        output.push_str(el.name());
                                        output.push_str(&call_site.host_attrs_html);
                                        if el.self_closing() {
                                            output.push_str("/>");
                                        } else {
                                            output.push('>');
                                            ops.push(Op::EmitClose(el.name(), el.content_end()));
                                            let inner = el.inner();
                                            if !inner.is_empty() {
                                                ops.push(Op::Range(inner, ns));
                                            }
                                        }
                                        break;
                                    }
                                    let scope = CallSiteScope {
                                        enclosing_loop_vars: &loop_vars,
                                        parent_is_scripted,
                                        parent_shadowed_roots,
                                    };
                                    let body = InlineBody {
                                        tag_name: el.name(),
                                        html: &leaf.html,
                                        has_css: leaf.has_css,
                                        inlined_host_offsets: &leaf.inlined_host_offsets,
                                        inlined_style_sites: &leaf.inlined_style_sites,
                                        inlined_tags: &leaf.inlined_tags,
                                    };
                                    let expanded = expand_call_site(
                                        &el,
                                        &call_site,
                                        &body,
                                        &scope,
                                        condition_parser,
                                    )?;
                                    let base = output.len();
                                    output.push_str(&expanded.html);
                                    for rel in expanded.host_offsets {
                                        inlined_host_offsets.push(base + rel);
                                    }
                                    for (rel, style_tag) in expanded.style_sites {
                                        inlined_style_sites.push((base + rel, style_tag));
                                    }
                                    for tag in expanded.inlined_tags {
                                        if seen_tags.insert(tag.clone()) {
                                            inlined_tags.push(tag);
                                        }
                                    }
                                    max_child_depth = max_child_depth.max(leaf.depth);
                                    break;
                                }
                            }

                            if !seed_hosts.is_empty() && seed_hosts.binary_search(&el.start).is_ok()
                            {
                                inlined_host_offsets.push(output.len());
                            }
                            output.push_str(el.opening());
                            let is_html = ns.is_html_context();
                            if !el.self_closing() && !(is_html && el.is_void()) {
                                if el.close_end() > el.content_end() {
                                    ops.push(Op::EmitClose(el.name(), el.content_end()));
                                }
                                let inner = el.inner();
                                if el.name() == "boundary" {
                                    ops.push(Op::ExitBoundary);
                                    in_boundary = true;
                                    if !inner.is_empty() {
                                        ops.push(Op::Range(inner, ns));
                                    }
                                } else if el.name() == "for" {
                                    if let Some((item, _)) =
                                        el.attr("each").and_then(split_for_each)
                                    {
                                        ops.push(Op::PopLoop);
                                        loop_vars.push(item.to_string());
                                    }
                                    if !inner.is_empty() {
                                        ops.push(Op::Range(inner, ns));
                                    }
                                } else if !inner.is_empty() {
                                    if is_html && is_raw_text_scan_skip(el.name()) {
                                        output.push_str(&source[inner]);
                                    } else {
                                        let child_ns = ns.child_for_element(
                                            el.name(),
                                            el.attrs().map(|a| (a.name, a.value)),
                                        );
                                        ops.push(Op::Range(inner, child_ns));
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
    if !seed_styles.is_empty() {
        flush_seed_styles_up_to(
            usize::MAX,
            output.len(),
            &mut seed_style_cursor,
            &mut inlined_style_sites,
        );
    }

    Some((
        InlinedTemplate {
            html: output,
            inlined_host_offsets,
            inlined_style_sites,
            inlined_tags,
        },
        max_child_depth,
    ))
}

#[cfg(test)]
mod tests {
    use super::rewrite::is_whitespace_or_comments_only;
    use super::*;

    #[test]
    fn whitespace_and_comments_only_detection() {
        assert!(is_whitespace_or_comments_only(""));
        assert!(is_whitespace_or_comments_only("  \n<!-- comment -->\t "));
        assert!(!is_whitespace_or_comments_only("<span>hi</span>"));
        assert!(!is_whitespace_or_comments_only("{{label}}"));
    }

    #[test]
    fn size_budget_caps_multi_use_growth_and_allows_empty_or_single_use() {
        assert!(within_leaf_size_budget(0, 50));
        assert!(within_leaf_size_budget(4096, 1));
        assert!(!within_leaf_size_budget(MAX_INLINE_SINGLE_USE_BYTES + 1, 1));
        assert!(within_leaf_size_budget(512, 5));
        assert!(!within_leaf_size_budget(1500, 3));
        assert!(!within_leaf_size_budget(1024, 10));
    }
}
