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

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;

use crate::component_registry::ComponentRegistry;
use crate::diagnostic::{codes, Diagnostic};
use crate::html_parser::{Element, Event, Walker};
use crate::plugin::webui::MarkupNamespace;
use crate::{
    analyze_component_dom_with_diagnostic_source, css_light, ConditionParser, DomStrategy,
    InlineFragmentMode, ParserError, Result,
};

use super::fragment_rewrite::{
    collect_fragment_free_roots, partition_caller_attrs, rewrite_fragment_body, FragmentAttrTarget,
    FragmentRewriteInput, PartitionedCallerAttrs,
};
use super::slots::{
    distribute_call_site_children, resolve_call_site_diagnostic_site, scan_slots, CallSiteSlots,
    SlotCatalog, SlotDiagContext,
};
use super::strip_html_comments;

/// Maximum expanded HTML size (bytes) permitted for one caller after `<template w-inline>` expansion.
const MAX_CALLER_FRAGMENT_EXPANSION_BYTES: usize = 256 * 1024;

/// Maximum nested `<template w-inline>` call-site depth inside slotted children.
const MAX_FRAGMENT_NESTING_DEPTH: usize = 32;

/// Compiled definition of one `<template w-inline>` fragment component.
struct CompiledInlineFragment {
    mode: InlineFragmentMode,
    body_html: String,
    has_css: bool,
    style_sites: Vec<(usize, String)>,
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
            if !super::slots::contains_ascii_case_insensitive(&component.html_content, b"w-inline")
            {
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
            if super::slots::contains_ascii_case_insensitive(&stripped, b"<style") {
                validate_inline_style_blocks(tag, &stripped)?;
            }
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
            let authored = registry.component_authored_source(&tag);
            let authored_ref = authored
                .as_deref()
                .or_else(|| registry.get(&tag).map(|c| c.html_content.as_str()));
            let (body_html, _nested_hosts, style_sites) =
                match plan.expand_caller(&tag, &raw_body, authored_ref, &condition_parser)? {
                    Some(exp) => (exp.html, exp.host_offsets, exp.style_sites),
                    None => (raw_body, Vec::new(), Vec::new()),
                };
            validate_no_inline_global_events(&tag, &body_html, authored_ref)?;
            let slots = scan_slots(&tag, &body_html, authored_ref)?;
            let free_roots = collect_fragment_free_roots(&body_html, &condition_parser)
                .ok_or_else(|| {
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
                    slots,
                    free_roots,
                    attr_target,
                    single_outer_offset,
                },
            );
        }

        Ok(plan)
    }

    /// Expand all `<template w-inline>` call sites inside `source` iteratively
    /// (zero recursion, bounded nesting depth and incremental byte budget).
    /// Returns `Ok(None)` when `source` contains no actual `<template w-inline>`
    /// call sites.
    pub(crate) fn expand_caller(
        &self,
        caller_tag: &str,
        source: &str,
        authored_source: Option<&str>,
        condition_parser: &ConditionParser,
    ) -> Result<Option<ExpandedFragments>> {
        if self.fragments.is_empty() || !contains_any_fragment_tag(source, &self.fragments) {
            return Ok(None);
        }
        let mut ctx = ExpandCallerCtx {
            plan: self,
            caller_tag,
            caller_source: source,
            caller_authored_source: authored_source,
            condition_parser,
            inlined_tags: Vec::new(),
            seen_tags: HashSet::new(),
            call_site_ordinals: HashMap::new(),
            did_expand: false,
            total_emitted_bytes: 0,
        };
        let Some(ExpandedBody { html, style_sites }) = ctx.expand_iterative(source)? else {
            return Ok(None);
        };
        let host_offsets = collect_host_mode_offsets(&html, &self.fragments);
        Ok(Some(ExpandedFragments {
            html,
            host_offsets,
            style_sites,
            inlined_tags: ctx.inlined_tags,
        }))
    }
}

enum FrameOp {
    Range(Range<usize>, MarkupNamespace),
    Close(Range<usize>),
}

struct PendingCallSite<'a> {
    callee_tag: String,
    frag: &'a CompiledInlineFragment,
    attrs: PartitionedCallerAttrs,
    callsite_ns: MarkupNamespace,
    expanded_slots: CallSiteSlots,
    pending_buckets: Vec<(Option<String>, String)>,
    active_bucket: Option<Option<String>>,
}

struct ExpandFrame<'a> {
    source: Cow<'a, str>,
    ops: Vec<FrameOp>,
    out: String,
    style_sites: Vec<(usize, String)>,
    pending_call: Option<PendingCallSite<'a>>,
    is_root: bool,
    last_was_fragment: bool,
}

struct ExpandCallerCtx<'a> {
    plan: &'a FragmentPlan,
    caller_tag: &'a str,
    caller_source: &'a str,
    caller_authored_source: Option<&'a str>,
    condition_parser: &'a ConditionParser,
    inlined_tags: Vec<String>,
    seen_tags: HashSet<String>,
    call_site_ordinals: HashMap<String, usize>,
    did_expand: bool,
    total_emitted_bytes: usize,
}

struct ExpandedBody {
    html: String,
    style_sites: Vec<(usize, String)>,
}

impl<'a> ExpandCallerCtx<'a> {
    fn push_frame_bytes(&self, out: &mut String, text: &str) -> Result<()> {
        if self.did_expand
            && out.len().saturating_add(text.len()) > MAX_CALLER_FRAGMENT_EXPANSION_BYTES
        {
            return Err(invalid_fragment_usage_error(
                self.caller_tag,
                "`<template w-inline>` expansion exceeded the 256 KiB per-template safety budget",
            ));
        }
        out.push_str(text);
        Ok(())
    }

    fn expand_iterative(&mut self, source: &'a str) -> Result<Option<ExpandedBody>> {
        let mut frames = Vec::with_capacity(4);
        frames.push(ExpandFrame {
            source: Cow::Borrowed(source),
            ops: vec![FrameOp::Range(0..source.len(), MarkupNamespace::Html)],
            out: String::with_capacity(source.len().min(MAX_CALLER_FRAGMENT_EXPANSION_BYTES)),
            style_sites: Vec::new(),
            pending_call: None,
            is_root: true,
            last_was_fragment: false,
        });

        while let Some(frame) = frames.last_mut() {
            let Some(op) = frame.ops.pop() else {
                let finished = frames.pop().unwrap_or_else(|| unreachable!());
                if let Some(parent) = frames.last_mut() {
                    if let Some((next_bucket, bucket_ns)) =
                        self.complete_bucket_frame(finished, parent)?
                    {
                        self.push_bucket_frame(&mut frames, next_bucket, bucket_ns)?;
                    }
                    continue;
                }
                if !self.did_expand {
                    return Ok(None);
                }
                if finished.out.len() > MAX_CALLER_FRAGMENT_EXPANSION_BYTES {
                    return Err(invalid_fragment_usage_error(
                        self.caller_tag,
                        "`<template w-inline>` expansion exceeded the 256 KiB per-template safety budget",
                    ));
                }
                return Ok(Some(ExpandedBody {
                    html: finished.out,
                    style_sites: finished.style_sites,
                }));
            };

            match op {
                FrameOp::Close(name_range) => {
                    let close_len = name_range.len() + 3;
                    if self.did_expand
                        && frame.out.len().saturating_add(close_len)
                            > MAX_CALLER_FRAGMENT_EXPANSION_BYTES
                    {
                        return Err(invalid_fragment_usage_error(
                            self.caller_tag,
                            "`<template w-inline>` expansion exceeded the 256 KiB per-template safety budget",
                        ));
                    }
                    frame.out.push_str("</");
                    frame.out.push_str(&frame.source[name_range]);
                    frame.out.push('>');
                    frame.last_was_fragment = false;
                }
                FrameOp::Range(range, ns) => {
                    if let Some((bucket_html, bucket_ns)) =
                        self.step_frame_range(range, ns, frame)?
                    {
                        self.push_bucket_frame(&mut frames, bucket_html, bucket_ns)?;
                    }
                }
            }
        }
        Ok(None)
    }

    fn push_bucket_frame(
        &self,
        frames: &mut Vec<ExpandFrame<'a>>,
        bucket_html: String,
        ns: MarkupNamespace,
    ) -> Result<()> {
        if frames.len() >= MAX_FRAGMENT_NESTING_DEPTH {
            return Err(invalid_fragment_usage_error(
                self.caller_tag,
                "`<template w-inline>` call-site nesting exceeded the 32-level safety limit",
            ));
        }
        let len = bucket_html.len();
        frames.push(ExpandFrame {
            source: Cow::Owned(bucket_html),
            ops: vec![FrameOp::Range(0..len, ns)],
            out: String::with_capacity(len.min(MAX_CALLER_FRAGMENT_EXPANSION_BYTES)),
            style_sites: Vec::new(),
            pending_call: None,
            is_root: false,
            last_was_fragment: false,
        });
        Ok(())
    }

    fn complete_bucket_frame(
        &mut self,
        finished: ExpandFrame<'a>,
        parent: &mut ExpandFrame<'a>,
    ) -> Result<Option<(String, MarkupNamespace)>> {
        let Some(pending) = parent.pending_call.as_mut() else {
            return Ok(None);
        };
        if let Some(bucket_key) = pending.active_bucket.take() {
            match bucket_key {
                None => {
                    pending.expanded_slots.default_html = Some(finished.out);
                    pending.expanded_slots.default_styles = finished.style_sites;
                }
                Some(name) => {
                    pending
                        .expanded_slots
                        .named_html
                        .insert(name.clone(), finished.out);
                    if !finished.style_sites.is_empty() {
                        pending
                            .expanded_slots
                            .named_styles
                            .insert(name, finished.style_sites);
                    }
                }
            }
        }
        if let Some((next_key, next_html)) = pending.pending_buckets.pop() {
            pending.active_bucket = Some(next_key);
            return Ok(Some((next_html, pending.callsite_ns)));
        }
        if let Some(completed) = parent.pending_call.take() {
            self.finish_call_site(completed, parent)?;
        }
        Ok(None)
    }

    fn step_frame_range(
        &mut self,
        range: Range<usize>,
        ns: MarkupNamespace,
        frame: &mut ExpandFrame<'a>,
    ) -> Result<Option<(String, MarkupNamespace)>> {
        let mut cursor = range.start;
        while cursor < range.end {
            enum StepAction {
                Text(Range<usize>),
                Verbatim(Range<usize>),
                CallSite {
                    el_start: usize,
                    el_close_end: usize,
                    el_inner: Range<usize>,
                    el_self_closing: bool,
                    callee_tag: String,
                    attrs: PartitionedCallerAttrs,
                },
                RegularEl {
                    opening: Range<usize>,
                    name_range: Range<usize>,
                    close_end: usize,
                    content_end: usize,
                    inner: Range<usize>,
                    self_closing: bool,
                    is_void: bool,
                    raw_skip: bool,
                    child_ns: MarkupNamespace,
                },
            }

            let action = {
                let source = frame.source.as_ref();
                let Some(event) =
                    Walker::new_range_in_namespace(source, cursor, range.end, ns).next()
                else {
                    break;
                };
                match event {
                    Event::Text(t) => StepAction::Text(cursor..cursor + t.len()),
                    Event::Comment(r) | Event::Declaration(r) | Event::ClosingTag(r) => {
                        StepAction::Verbatim(r)
                    }
                    Event::Element(el) => {
                        if el.name() == "route" {
                            self.check_route_not_fragment(&el)?;
                        }
                        let is_self_root = frame.is_root
                            && el.name() == self.caller_tag
                            && el.start == 0
                            && self
                                .plan
                                .fragments
                                .get(el.name())
                                .is_some_and(|f| f.mode == InlineFragmentMode::Host);
                        let is_html = ns.is_html_context();
                        if !is_self_root {
                            if let Some(frag) = self.plan.fragments.get(el.name()) {
                                let attrs = partition_caller_attrs(
                                    self.caller_tag,
                                    el.name(),
                                    &el,
                                    &frag.free_roots,
                                    self.condition_parser,
                                )?;
                                StepAction::CallSite {
                                    el_start: el.start,
                                    el_close_end: el.close_end(),
                                    el_inner: el.inner(),
                                    el_self_closing: el.self_closing(),
                                    callee_tag: el.name().to_string(),
                                    attrs,
                                }
                            } else {
                                let opening_end = el.start + el.opening().len();
                                let name_start = el.start + 1;
                                let name_end = name_start + el.name().len();
                                let child_ns = ns.child_for_element(
                                    el.name(),
                                    el.attrs().map(|a| (a.name, a.value)),
                                );
                                StepAction::RegularEl {
                                    opening: el.start..opening_end,
                                    name_range: name_start..name_end,
                                    close_end: el.close_end(),
                                    content_end: el.content_end(),
                                    inner: el.inner(),
                                    self_closing: el.self_closing(),
                                    is_void: is_html && el.is_void(),
                                    raw_skip: is_html && is_raw_skip(el.name()),
                                    child_ns,
                                }
                            }
                        } else {
                            let opening_end = el.start + el.opening().len();
                            let name_start = el.start + 1;
                            let name_end = name_start + el.name().len();
                            let child_ns = ns.child_for_element(
                                el.name(),
                                el.attrs().map(|a| (a.name, a.value)),
                            );
                            StepAction::RegularEl {
                                opening: el.start..opening_end,
                                name_range: name_start..name_end,
                                close_end: el.close_end(),
                                content_end: el.content_end(),
                                inner: el.inner(),
                                self_closing: el.self_closing(),
                                is_void: is_html && el.is_void(),
                                raw_skip: is_html && is_raw_skip(el.name()),
                                child_ns,
                            }
                        }
                    }
                }
            };

            match action {
                StepAction::Text(r) => {
                    let end = r.end;
                    if frame.last_was_fragment
                        && frame.out.ends_with('{')
                        && frame.source[r.clone()].starts_with('{')
                    {
                        let old_len = frame.out.len();
                        self.push_frame_bytes(&mut frame.out, "&#123;")?;
                        // Replace the single trailing `{` with `&#123;` (+5 bytes net).
                        frame.out.drain(old_len - 1..old_len);
                        for (pos, _) in &mut frame.style_sites {
                            if *pos == old_len {
                                *pos += 5;
                            }
                        }
                    }
                    self.push_frame_bytes(&mut frame.out, &frame.source[r])?;
                    frame.last_was_fragment = false;
                    cursor = end;
                }
                StepAction::Verbatim(r) => {
                    let end = r.end;
                    self.push_frame_bytes(&mut frame.out, &frame.source[r])?;
                    frame.last_was_fragment = false;
                    cursor = end;
                }
                StepAction::CallSite {
                    el_start,
                    el_close_end,
                    el_inner,
                    el_self_closing,
                    callee_tag,
                    attrs,
                } => {
                    let tail = el_close_end..range.end;
                    if !tail.is_empty() {
                        frame.ops.push(FrameOp::Range(tail, ns));
                    }
                    let Some(frag) = self.plan.fragments.get(callee_tag.as_str()) else {
                        return Ok(None);
                    };
                    return self.begin_call_site(
                        (callee_tag, frag, attrs),
                        (el_start, el_inner, el_self_closing, ns),
                        frame,
                    );
                }
                StepAction::RegularEl {
                    opening,
                    name_range,
                    close_end,
                    content_end,
                    inner,
                    self_closing,
                    is_void,
                    raw_skip,
                    child_ns,
                } => {
                    let tail = close_end..range.end;
                    if !tail.is_empty() {
                        frame.ops.push(FrameOp::Range(tail, ns));
                    }
                    self.push_frame_bytes(&mut frame.out, &frame.source[opening])?;
                    frame.last_was_fragment = false;
                    if !self_closing && !is_void {
                        if close_end > content_end {
                            frame.ops.push(FrameOp::Close(name_range));
                        }
                        if !inner.is_empty() && !raw_skip {
                            frame.ops.push(FrameOp::Range(inner, child_ns));
                        } else if !inner.is_empty() {
                            self.push_frame_bytes(&mut frame.out, &frame.source[inner])?;
                        }
                    }
                    return Ok(None);
                }
            }
        }
        Ok(None)
    }

    fn begin_call_site(
        &mut self,
        (callee_tag, frag, attrs): (String, &'a CompiledInlineFragment, PartitionedCallerAttrs),
        (call_site_offset, inner_range, self_closing, callsite_ns): (
            usize,
            Range<usize>,
            bool,
            MarkupNamespace,
        ),
        frame: &mut ExpandFrame<'a>,
    ) -> Result<Option<(String, MarkupNamespace)>> {
        self.did_expand = true;
        let ordinal = {
            let entry = self
                .call_site_ordinals
                .entry(callee_tag.clone())
                .or_insert(0);
            let current = *entry;
            *entry += 1;
            current
        };
        let (diag_source, diag_offset) = resolve_call_site_diagnostic_site(
            if frame.is_root {
                self.caller_source
            } else {
                frame.source.as_ref()
            },
            self.caller_authored_source,
            &callee_tag,
            call_site_offset,
            ordinal,
        );

        // Distribute authored children into slot buckets BEFORE expanding nested
        // child fragments so `slot="name"` on a multi-root child fragment (e.g.
        // `<outer-card><inner-badge slot="header"></inner-badge></outer-card>`)
        // routes the entire child fragment into the named slot rather than
        // leaking `slot="header"` as an ambiguous passthrough attribute.
        let authored_slots = if self_closing || inner_range.is_empty() {
            CallSiteSlots::default()
        } else {
            distribute_call_site_children(
                SlotDiagContext {
                    caller_tag: self.caller_tag,
                    callee_tag: &callee_tag,
                    caller_source: diag_source,
                    call_site_offset: diag_offset,
                },
                (&frame.source[inner_range], callsite_ns),
                &[],
                &frag.slots,
                true,
            )?
        };

        let mut expanded_slots = CallSiteSlots::default();
        let mut pending_buckets: Vec<(Option<String>, String)> = Vec::new();
        if let Some(default_html) = authored_slots.default_html {
            if contains_any_fragment_tag(&default_html, &self.plan.fragments) {
                pending_buckets.push((None, default_html));
            } else {
                expanded_slots.default_html = Some(default_html);
            }
        }
        let mut named_entries: Vec<(String, String)> =
            authored_slots.named_html.into_iter().collect();
        named_entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, html) in named_entries {
            if contains_any_fragment_tag(&html, &self.plan.fragments) {
                pending_buckets.push((Some(name), html));
            } else {
                expanded_slots.named_html.insert(name, html);
            }
        }

        let mut pending = PendingCallSite {
            callee_tag,
            frag,
            attrs,
            callsite_ns,
            expanded_slots,
            pending_buckets,
            active_bucket: None,
        };
        if let Some((next_key, next_html)) = pending.pending_buckets.pop() {
            pending.active_bucket = Some(next_key);
            frame.pending_call = Some(pending);
            return Ok(Some((next_html, callsite_ns)));
        }
        self.finish_call_site(pending, frame)?;
        Ok(None)
    }

    fn finish_call_site(
        &mut self,
        pending: PendingCallSite<'a>,
        frame: &mut ExpandFrame<'a>,
    ) -> Result<()> {
        let PendingCallSite {
            callee_tag,
            frag,
            attrs,
            expanded_slots,
            ..
        } = pending;

        let slotted_bytes = expanded_slots
            .default_html
            .as_ref()
            .map_or(0, String::len)
            .saturating_add(
                expanded_slots
                    .named_html
                    .values()
                    .map(String::len)
                    .sum::<usize>(),
            );
        let frame_remaining = MAX_CALLER_FRAGMENT_EXPANSION_BYTES.saturating_sub(frame.out.len());
        let work_cap = MAX_CALLER_FRAGMENT_EXPANSION_BYTES * 2;
        let work_remaining = work_cap
            .saturating_sub(self.total_emitted_bytes)
            .saturating_add(slotted_bytes);
        let max_output_bytes = frame_remaining.min(work_remaining);

        let rewritten = rewrite_fragment_body(&FragmentRewriteInput {
            caller_tag: self.caller_tag,
            callee_tag: &callee_tag,
            body_html: &frag.body_html,
            body_style_sites: &frag.style_sites,
            attr_target: frag.attr_target,
            single_outer_offset: frag.single_outer_offset,
            attrs: &attrs,
            slots: &expanded_slots,
            condition_parser: self.condition_parser,
            max_output_bytes,
        })?;

        if self.seen_tags.insert(callee_tag.clone()) {
            self.inlined_tags.push(callee_tag.clone());
        }
        for (_, st_tag) in &rewritten.style_sites {
            if self.seen_tags.insert(st_tag.clone()) {
                self.inlined_tags.push(st_tag.clone());
            }
        }

        // Prevent a literal `{` before this call site from merging with a
        // leading `{` or `{{...}}` emitted by the fragment into `{{` / `{{{`.
        let brace_escape_extra = if frame.out.ends_with('{') && rewritten.html.starts_with('{') {
            5
        } else {
            0
        };

        // Charge only the bytes added by this call site so nested slotted
        // content is not charged once per nesting level.
        let added_bytes = rewritten.html.len().saturating_sub(slotted_bytes);
        self.total_emitted_bytes = self.total_emitted_bytes.saturating_add(added_bytes);
        if frame
            .out
            .len()
            .saturating_add(brace_escape_extra)
            .saturating_add(rewritten.html.len())
            > MAX_CALLER_FRAGMENT_EXPANSION_BYTES
        {
            return Err(invalid_fragment_usage_error(
                self.caller_tag,
                "`<template w-inline>` expansion exceeded the 256 KiB per-template safety budget",
            ));
        }
        if self.total_emitted_bytes > work_cap {
            return Err(invalid_fragment_usage_error(
                self.caller_tag,
                "`<template w-inline>` cumulative expansion work exceeded the 512 KiB safety budget",
            ));
        }

        if brace_escape_extra > 0 {
            let old_len = frame.out.len();
            frame.out.pop();
            frame.out.push_str("&#123;");
            for (pos, _) in &mut frame.style_sites {
                if *pos == old_len {
                    *pos += 5;
                }
            }
        }
        let site_offset = frame.out.len();
        if frag.has_css {
            frame.style_sites.push((site_offset, callee_tag));
        }
        for (rel, st_tag) in rewritten.style_sites {
            frame.style_sites.push((site_offset + rel, st_tag));
        }
        frame.out.push_str(&rewritten.html);
        frame.last_was_fragment = true;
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

fn validate_inline_style_blocks(tag: &str, body_html: &str) -> Result<()> {
    let mut stack = Vec::with_capacity(8);
    stack.push((0..body_html.len(), MarkupNamespace::Html));
    while let Some((range, ns)) = stack.pop() {
        for event in Walker::new_range_in_namespace(body_html, range.start, range.end, ns) {
            let Event::Element(el) = event else {
                continue;
            };
            let is_html = ns.is_html_context();
            if is_html && el.name().eq_ignore_ascii_case("style") {
                if !el.self_closing() {
                    css_light::validate_global_css(tag, &body_html[el.inner()])?;
                }
            } else if !el.self_closing() && !(is_html && (el.is_void() || is_raw_skip(el.name()))) {
                let inner = el.inner();
                if !inner.is_empty() {
                    let child_ns =
                        ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                    stack.push((inner, child_ns));
                }
            }
        }
    }
    Ok(())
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
    stack.push((0..source.len(), MarkupNamespace::Html));
    while let Some((range, ns)) = stack.pop() {
        for event in Walker::new_range_in_namespace(source, range.start, range.end, ns) {
            let Event::Element(el) = event else {
                continue;
            };
            if fragments
                .get(el.name())
                .is_some_and(|f| f.mode == InlineFragmentMode::Host)
            {
                offsets.push(el.start);
            }
            if !el.self_closing()
                && !(ns.is_html_context() && (el.is_void() || is_raw_skip(el.name())))
            {
                let inner = el.inner();
                if !inner.is_empty() {
                    let child_ns =
                        ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                    stack.push((inner, child_ns));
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
    let mut stack = vec![(0..body_html.len(), true, MarkupNamespace::Html)];

    while let Some((range, top_level, ns)) = stack.pop() {
        for event in Walker::new_range_in_namespace(body_html, range.start, range.end, ns) {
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
                    if !el.self_closing()
                        && !(ns.is_html_context() && (el.is_void() || is_raw_skip(el.name())))
                    {
                        let inner = el.inner();
                        if !inner.is_empty() {
                            let child_ns = ns.child_for_element(
                                el.name(),
                                el.attrs().map(|a| (a.name, a.value)),
                            );
                            stack.push((inner, false, child_ns));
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
    let mut reverse: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut in_degree: BTreeMap<&str, usize> = BTreeMap::new();

    for (tag, (body, _, mode)) in raw_bodies {
        let mut deps = Vec::new();
        let mut stack = Vec::with_capacity(8);
        stack.push((0..body.len(), MarkupNamespace::Html));
        while let Some((range, ns)) = stack.pop() {
            for event in Walker::new_range_in_namespace(body, range.start, range.end, ns) {
                let Event::Element(el) = event else {
                    continue;
                };
                let is_synthetic_host_wrapper =
                    *mode == InlineFragmentMode::Host && el.name() == tag.as_str() && el.start == 0;
                if !is_synthetic_host_wrapper {
                    if let Some((dep_key, _)) = raw_bodies.get_key_value(el.name()) {
                        if !deps.contains(&dep_key.as_str()) {
                            deps.push(dep_key.as_str());
                        }
                    }
                }
                if !el.self_closing()
                    && !(ns.is_html_context() && (el.is_void() || is_raw_skip(el.name())))
                {
                    let inner = el.inner();
                    if !inner.is_empty() {
                        let child_ns =
                            ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                        stack.push((inner, child_ns));
                    }
                }
            }
        }
        in_degree.insert(tag.as_str(), deps.len());
        for &dep in &deps {
            reverse.entry(dep).or_default().push(tag.as_str());
        }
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

fn validate_no_inline_global_events(
    tag: &str,
    body_html: &str,
    authored_source: Option<&str>,
) -> Result<()> {
    if !body_html.contains("@window:") && !body_html.contains("@document:") {
        return Ok(());
    }
    let mut ranges = Vec::with_capacity(4);
    ranges.push((0..body_html.len(), MarkupNamespace::Html));
    while let Some((range, ns)) = ranges.pop() {
        for event in Walker::new_range_in_namespace(body_html, range.start, range.end, ns) {
            let Event::Element(el) = event else {
                continue;
            };
            for attr in el.attrs() {
                if crate::lazy::is_global_event_attr(attr.name) {
                    let mut diag = Diagnostic::error(format!(
                        "global event listener `{}` is not supported inside `<template w-inline>` fragment <{tag}>",
                        attr.name
                    ))
                    .code(codes::INVALID_GLOBAL_EVENT)
                    .component(tag)
                    .element(el.name())
                    .snippet(attr.raw)
                    .help(
                        "place `@window:*` or `@document:*` on a scripted component's root `<template>` or `<if>` block instead of inside `<template w-inline>`",
                    );
                    if let Some(source) = authored_source {
                        if let Some(offset) = source.find(attr.raw) {
                            diag = diag.at_offset(source, offset);
                        }
                    }
                    return Err(diag.into());
                }
            }
            if !el.self_closing()
                && !(ns.is_html_context() && (el.is_void() || is_raw_skip(el.name())))
                && !el.inner().is_empty()
            {
                let child_ns =
                    ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                ranges.push((el.inner(), child_ns));
            }
        }
    }
    Ok(())
}

fn is_raw_skip(name: &str) -> bool {
    super::rewrite::is_opaque_raw_text_tag(name)
        || super::rewrite::is_text_interpolated_raw_tag(name)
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
