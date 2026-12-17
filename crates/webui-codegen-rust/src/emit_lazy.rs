// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Pruned lazy-gate discovery code emitter for AOT `render_partial`.
//!
//! Emits minimal `select_lazy_*` functions (only when `analyzed.has_lazy`)
//! that mirror `webui_handler::lazy::select`: branches containing neither an
//! `<if lazy>` gate nor a reachable `<outlet>` are skipped before resolving
//! their state, while errors in lazy-relevant branches are preserved.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;

use webui_handler::aot_runtime::codegen;
use webui_protocol::web_ui_fragment::Fragment;
use webui_protocol::{
    WebUIFragment, WebUIFragmentAttribute, WebUIFragmentFor, WebUIFragmentIf, WebUIProtocol,
};

use crate::analyze::{
    rust_str_lit, AnalyzedProtocol, AnalyzedRouteNode, LAZY_FLAG_HAS_ENTRY_IF, LAZY_FLAG_HAS_LAZY,
    LAZY_FLAG_HAS_OUTLET,
};
use crate::emit_body::{
    dyn_props_arg_expr, emit_template_attr_fill, estimate_template_attr_cap, spaces,
};
use crate::emit_expr::{
    emit_condition_expr, emit_path_expr, CompiledCondition, LexicalLoopVar, LexicalScope,
};

/// Emit all lazy-selection context, dispatchers, and pruned fragment walkers.
pub(crate) fn emit_lazy_selection_helpers(
    out: &mut String,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
) {
    emit_lazy_ctx(out, analyzed);
    emit_select_lazy_for_entry(out, analyzed);
    if analyzed.has_routes {
        emit_lazy_route_dispatchers(out, analyzed);
    }
    emit_lazy_subfragments(out, protocol, analyzed);
    emit_lazy_components(out, protocol, analyzed);
    emit_lazy_entries(out, protocol, analyzed);
}

fn emit_lazy_ctx(out: &mut String, analyzed: &AnalyzedProtocol) {
    let lazy_words = analyzed.lazy_bit_words;
    let _ = writeln!(out, "#[allow(dead_code)]");
    let _ = writeln!(out, "struct LazySelectCtx<'opt, 'state> {{");
    let _ = writeln!(out, "    root: aot::StateRef<'state>,");
    let _ = writeln!(out, "    root_obj: Option<aot::StateObjectRef<'state>>,");
    let _ = writeln!(out, "    request_path: &'opt str,");
    let _ = writeln!(out, "    active_lazy_bits: [u64; {lazy_words}],");
    let _ = writeln!(out, "    steps: usize,");
    let _ = writeln!(out, "    depth: usize,");
    if analyzed.has_lazy && analyzed.has_entry_if {
        let _ = writeln!(out, "    skip_entry_ifs: bool,");
    }
    if analyzed.has_routes {
        let _ = writeln!(out, "    route_base: std::borrow::Cow<'opt, str>,");
        let _ = writeln!(
            out,
            "    route_children: &'static [aot::routes::StaticRouteNode],"
        );
    }
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(
        out,
        "#[allow(dead_code)]\nimpl<'opt, 'state> LazySelectCtx<'opt, 'state> {{"
    );
    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(
        out,
        "    fn new(root: aot::StateRef<'state>, request_path: &'opt str) -> Self {{"
    );
    let _ = writeln!(out, "        Self {{");
    let _ = writeln!(out, "            root,");
    let _ = writeln!(out, "            root_obj: root.as_object(),");
    let _ = writeln!(out, "            request_path,");
    let _ = writeln!(out, "            active_lazy_bits: [0u64; {lazy_words}],");
    let _ = writeln!(out, "            steps: 0,");
    let _ = writeln!(out, "            depth: 0,");
    if analyzed.has_lazy && analyzed.has_entry_if {
        let _ = writeln!(out, "            skip_entry_ifs: false,");
    }
    if analyzed.has_routes {
        let _ = writeln!(
            out,
            "            route_base: std::borrow::Cow::Borrowed(\"/\"),"
        );
        let _ = writeln!(out, "            route_children: &[],");
    }
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}\n");

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    fn push_frame(&mut self) {{");
    let _ = writeln!(out, "        self.depth += 1;");
    let _ = writeln!(out, "    }}\n");

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    fn pop_frame(&mut self) -> aot::Result<()> {{");
    let _ = writeln!(out, "        self.depth = self.depth.saturating_sub(1);");
    let _ = writeln!(out, "        self.steps += 1;");
    let _ = writeln!(
        out,
        "        if self.steps > aot::LAZY_MAX_STEPS || self.depth > aot::LAZY_MAX_DEPTH {{ return Err(aot::lazy_selection_limit()); }}"
    );
    let _ = writeln!(out, "        Ok(())");
    let _ = writeln!(out, "    }}\n");

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    fn advance_step(&mut self) -> aot::Result<()> {{");
    let _ = writeln!(out, "        self.advance_steps(1)");
    let _ = writeln!(out, "    }}\n");

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(
        out,
        "    fn advance_steps(&mut self, count: usize) -> aot::Result<()> {{"
    );
    let _ = writeln!(out, "        let after_pop = self.depth.saturating_sub(1);");
    let _ = writeln!(
        out,
        "        self.steps = self.steps.saturating_add(count);"
    );
    let _ = writeln!(
        out,
        "        if self.steps > aot::LAZY_MAX_STEPS || after_pop > aot::LAZY_MAX_DEPTH {{ return Err(aot::lazy_selection_limit()); }}"
    );
    let _ = writeln!(out, "        Ok(())");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}\n");
}

fn emit_select_lazy_for_entry(out: &mut String, analyzed: &AnalyzedProtocol) {
    let lazy_words = analyzed.lazy_bit_words;
    let mut all_entry_bits = vec![0u64; lazy_words];
    for id in &analyzed.entry_if_set {
        if let Some(&bit) = analyzed.lazy_fragment_bits.get(id) {
            let word = (bit / 64) as usize;
            let mask = 1u64 << (bit % 64);
            if let Some(slot) = all_entry_bits.get_mut(word) {
                *slot |= mask;
            }
        }
    }
    let _ = writeln!(out, "#[allow(dead_code, unused_mut)]");
    let _ = writeln!(
        out,
        "fn select_lazy_for_entry(entry_id: &str, root: aot::StateRef<'_>, request_path: &str) -> aot::Result<[u64; {lazy_words}]> {{"
    );
    let _ = writeln!(
        out,
        "    let mut ctx = LazySelectCtx::new(root, request_path);"
    );
    let _ = writeln!(out, "    match entry_id {{");
    for entry_id in &analyzed.entry_targets {
        if let Some(&slot) = analyzed.fragment_slots.get(entry_id) {
            let flags = analyzed.effective_lazy_flag(slot);
            let bits_lit: Vec<String> = all_entry_bits
                .iter()
                .map(|w| format!("{w:#x}u64"))
                .collect();
            let has_lazy = flags & LAZY_FLAG_HAS_LAZY != 0;
            let has_entry = flags & LAZY_FLAG_HAS_ENTRY_IF != 0;
            if has_lazy && has_entry {
                let _ = writeln!(
                    out,
                    "        {} => {{ if let Err(__err) = select_lazy_entry_{slot}(&mut ctx) {{ if ctx.steps > aot::LAZY_MAX_STEPS && ctx.depth <= aot::LAZY_MAX_DEPTH {{ ctx = LazySelectCtx::new(root, request_path); ctx.skip_entry_ifs = true; select_lazy_entry_{slot}(&mut ctx)?; let __all = [{}]; for (__dst, __src) in ctx.active_lazy_bits.iter_mut().zip(__all.iter()) {{ *__dst |= *__src; }} }} else {{ return Err(__err); }} }} }}",
                    rust_str_lit(entry_id),
                    bits_lit.join(", ")
                );
            } else if has_lazy {
                let _ = writeln!(
                    out,
                    "        {} => select_lazy_entry_{slot}(&mut ctx)?,",
                    rust_str_lit(entry_id)
                );
            } else if has_entry {
                let _ = writeln!(
                    out,
                    "        {} => {{ if let Err(__err) = select_lazy_entry_{slot}(&mut ctx) {{ if ctx.steps > aot::LAZY_MAX_STEPS && ctx.depth <= aot::LAZY_MAX_DEPTH {{ return Ok([{}]); }} return Err(__err); }} }}",
                    rust_str_lit(entry_id),
                    bits_lit.join(", ")
                );
            } else {
                let _ = writeln!(out, "        {} => {{}}", rust_str_lit(entry_id));
            }
        }
    }
    let _ = writeln!(
        out,
        "        other => return Err(aot::missing_fragment(other)),"
    );
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    Ok(ctx.active_lazy_bits)");
    let _ = writeln!(out, "}}\n");
}

fn emit_lazy_route_dispatchers(out: &mut String, analyzed: &AnalyzedProtocol) {
    let _ = writeln!(out, "#[allow(dead_code)]");
    let _ = writeln!(
        out,
        "fn select_lazy_outlet(ctx: &mut LazySelectCtx<'_, '_>) -> aot::Result<()> {{"
    );
    let _ = writeln!(
        out,
        "    let __children = std::mem::take(&mut ctx.route_children);"
    );
    let _ = writeln!(out, "    if __children.is_empty() {{ return Ok(()); }}");
    let _ = writeln!(
        out,
        "    let __segs = aot::routes::split_path(ctx.request_path);"
    );
    let _ = writeln!(
        out,
        "    if let Some((__idx, __rm)) = aot::routes::select_best_static_route(__children, &ctx.route_base, &__segs) {{"
    );
    let _ = writeln!(out, "        let __child = &__children[__idx];");
    let _ = writeln!(
        out,
        "        let __saved_base = std::mem::replace(&mut ctx.route_base, std::borrow::Cow::Owned(aot::routes::next_route_base(ctx.request_path, __rm.consumed_segments)));"
    );
    let _ = writeln!(out, "        ctx.route_children = __child.children;");
    let _ = writeln!(out, "        ctx.push_frame();");
    let _ = writeln!(
        out,
        "        if !__child.component.is_empty() {{ ctx.push_frame(); }}"
    );
    let _ = writeln!(
        out,
        "        if let Some(__cfrag) = __child.content_fragment_idx {{"
    );
    let _ = writeln!(out, "            select_lazy_sub_by_slot(ctx, __cfrag)?;");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "        if !__child.component.is_empty() {{");
    let _ = writeln!(out, "            ctx.pop_frame()?;");
    let _ = writeln!(
        out,
        "            select_lazy_comp_by_name(ctx, __child.component)?;"
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "        ctx.pop_frame()?;");
    let _ = writeln!(out, "        ctx.route_base = __saved_base;");
    let _ = writeln!(out, "        ctx.route_children = &[];");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    Ok(())");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(out, "#[allow(dead_code, unused_variables)]");
    let _ = writeln!(
        out,
        "fn select_lazy_comp_by_name(ctx: &mut LazySelectCtx<'_, '_>, name: &str) -> aot::Result<()> {{"
    );
    let _ = writeln!(out, "    match name {{");
    for comp_id in &analyzed.component_targets {
        if let Some(&slot) = analyzed.fragment_slots.get(comp_id) {
            let flags = analyzed.effective_lazy_flag(slot);
            let lit = rust_str_lit(comp_id);
            if flags == 0 {
                let _ = writeln!(out, "        {lit} => Ok(()),");
            } else {
                let call = comp_default_call(analyzed, comp_id, slot);
                if flags == LAZY_FLAG_HAS_OUTLET {
                    let _ = writeln!(
                        out,
                        "        {lit} => {{ if !ctx.route_children.is_empty() {{ ctx.push_frame(); {call}?; ctx.pop_frame()?; }} Ok(()) }}"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "        {lit} => {{ ctx.push_frame(); {call}?; ctx.pop_frame() }}"
                    );
                }
            }
        }
    }
    let _ = writeln!(out, "        other => Err(aot::missing_fragment(other)),");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(
        out,
        "#[allow(dead_code, unused_variables, clippy::match_single_binding)]"
    );
    let _ = writeln!(
        out,
        "fn select_lazy_sub_by_slot(ctx: &mut LazySelectCtx<'_, '_>, slot: u32) -> aot::Result<()> {{"
    );
    let _ = writeln!(out, "    match slot {{");
    let mut emitted = HashSet::new();
    for sub_id in collect_lazy_sub_ids(analyzed) {
        if let Some(&slot) = analyzed.fragment_slots.get(sub_id) {
            let flags = analyzed.effective_lazy_flag(slot);
            if flags != 0 && emitted.insert(slot) {
                if flags == LAZY_FLAG_HAS_OUTLET {
                    let _ = writeln!(
                        out,
                        "        {slot}u32 => if !ctx.route_children.is_empty() {{ select_lazy_sub_{slot}(ctx, &[], &mut Vec::new(), false) }} else {{ Ok(()) }},"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "        {slot}u32 => select_lazy_sub_{slot}(ctx, &[], &mut Vec::new(), false),"
                    );
                }
            }
        }
    }
    let _ = writeln!(out, "        _ => Ok(()),");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}\n");
}

fn collect_lazy_sub_ids(analyzed: &AnalyzedProtocol) -> BTreeSet<&str> {
    let mut sub_ids: BTreeSet<&str> = analyzed
        .shared_or_recursive_fragments
        .iter()
        .map(String::as_str)
        .collect();
    for group in &analyzed.route_groups {
        let mut stack: Vec<&AnalyzedRouteNode> = group.nodes.iter().collect();
        while let Some(node) = stack.pop() {
            if !node.content_fragment_id.is_empty() {
                sub_ids.insert(node.content_fragment_id.as_str());
            }
            stack.extend(node.children.iter());
        }
    }
    sub_ids
}

fn emit_lazy_subfragments(out: &mut String, protocol: &WebUIProtocol, analyzed: &AnalyzedProtocol) {
    for sub_id in collect_lazy_sub_ids(analyzed) {
        let Some(&slot) = analyzed.fragment_slots.get(sub_id) else {
            continue;
        };
        if analyzed.effective_lazy_flag(slot) == 0 {
            continue;
        }
        let _ = writeln!(
            out,
            "#[allow(dead_code, unused_variables, unused_mut, unused_parens, clippy::field_reassign_with_default)]"
        );
        let _ = writeln!(
            out,
            "fn select_lazy_sub_{slot}<'scope, 'state: 'scope>(ctx: &mut LazySelectCtx<'_, 'state>, dyn_props: &[(&'static str, aot::PropValue<'scope>)], dyn_loops: &mut Vec<(&'static str, aot::StateRef<'scope>)>, in_entry_scope: bool) -> aot::Result<()> {{"
        );
        let scope = LexicalScope {
            owner_id: sub_id,
            loops: Vec::new(),
            props: &[],
            dyn_loops_param: Some("dyn_loops"),
            dyn_props_param: Some("dyn_props"),
        };
        let mut emitter =
            LazyBodyEmitter::new(out, protocol, analyzed, EntryScopeMode::RuntimeParam);
        emitter.emit_fragment_list(sub_id, 4, scope);
        let _ = writeln!(out, "    Ok(())");
        let _ = writeln!(out, "}}\n");
    }
}

fn emit_lazy_components(out: &mut String, protocol: &WebUIProtocol, analyzed: &AnalyzedProtocol) {
    for comp_id in &analyzed.component_targets {
        let Some(&slot) = analyzed.fragment_slots.get(comp_id) else {
            continue;
        };
        if analyzed.effective_lazy_flag(slot) & (LAZY_FLAG_HAS_LAZY | LAZY_FLAG_HAS_OUTLET) == 0 {
            continue;
        }
        let props = analyzed
            .component_props
            .get(comp_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let _ = writeln!(
            out,
            "#[allow(dead_code, unused_variables, unused_mut, unused_parens, clippy::field_reassign_with_default)]"
        );
        if props.is_empty() {
            let _ = writeln!(
                out,
                "fn select_lazy_comp_{slot}<'state>(ctx: &mut LazySelectCtx<'_, 'state>) -> aot::Result<()> {{"
            );
        } else {
            let _ = writeln!(
                out,
                "fn select_lazy_comp_{slot}<'props, 'state: 'props>(ctx: &mut LazySelectCtx<'_, 'state>, props: &Props_{slot}<'props>) -> aot::Result<()> {{"
            );
        }
        let scope = LexicalScope {
            owner_id: comp_id,
            loops: Vec::new(),
            props,
            dyn_loops_param: None,
            dyn_props_param: None,
        };
        let mut emitter = LazyBodyEmitter::new(out, protocol, analyzed, EntryScopeMode::Component);
        emitter.emit_fragment_list(comp_id, 4, scope);
        let _ = writeln!(out, "    Ok(())");
        let _ = writeln!(out, "}}\n");
    }
}

fn emit_lazy_entries(out: &mut String, protocol: &WebUIProtocol, analyzed: &AnalyzedProtocol) {
    let entry_docs = protocol.entry_document_fragments();
    for entry_id in &analyzed.entry_targets {
        let Some(&slot) = analyzed.fragment_slots.get(entry_id) else {
            continue;
        };
        let flags = analyzed.effective_lazy_flag(slot);
        if flags & (LAZY_FLAG_HAS_LAZY | LAZY_FLAG_HAS_ENTRY_IF) == 0 {
            continue;
        }
        let in_entry_scope = entry_docs.contains(entry_id.as_str());
        let _ = writeln!(
            out,
            "#[allow(dead_code, unused_variables, unused_mut, unused_parens, clippy::field_reassign_with_default)]"
        );
        let _ = writeln!(
            out,
            "fn select_lazy_entry_{slot}<'state>(ctx: &mut LazySelectCtx<'_, 'state>) -> aot::Result<()> {{"
        );
        if analyzed.shared_or_recursive_fragments.contains(entry_id) {
            let _ = writeln!(
                out,
                "    select_lazy_sub_{slot}(ctx, &[], &mut Vec::new(), {in_entry_scope})"
            );
            let _ = writeln!(out, "}}\n");
            continue;
        }
        let scope = LexicalScope {
            owner_id: entry_id,
            ..LexicalScope::default()
        };
        let mode = if in_entry_scope {
            EntryScopeMode::Entry
        } else {
            EntryScopeMode::Component
        };
        let mut emitter = LazyBodyEmitter::new(out, protocol, analyzed, mode);
        emitter.emit_fragment_list(entry_id, 4, scope);
        let _ = writeln!(out, "    Ok(())");
        let _ = writeln!(out, "}}\n");
    }
}

fn comp_default_call(analyzed: &AnalyzedProtocol, comp_id: &str, slot: usize) -> String {
    let has_props = analyzed
        .component_props
        .get(comp_id)
        .is_some_and(|p| !p.is_empty());
    if has_props {
        format!("select_lazy_comp_{slot}(ctx, &Props_{slot}::default())")
    } else {
        format!("select_lazy_comp_{slot}(ctx)")
    }
}

#[derive(Clone, Copy)]
enum CloseTrailer {
    None,
    /// Closes `for` loop body: pops `Frame::IterationEnd` before `}`.
    IterationEnd,
    /// Closes `if let Some(__arr)`: emits `}` then pops `Frame::Repeat { next: len }` and `Frame::RepeatEnd`.
    RepeatEnd,
}

struct LazyInlineChild<'a> {
    child_id: &'a str,
    fragments: &'a [WebUIFragment],
    child_indent: usize,
    scope: LexicalScope<'a>,
    close_blocks: Vec<(usize, CloseTrailer)>,
}

struct LazyChildSpec<'a> {
    frag_id: &'a str,
    slot: usize,
    child_indent: usize,
    close_blocks: Vec<(usize, CloseTrailer)>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum EntryScopeMode {
    Component,
    Entry,
    RuntimeParam,
}

impl EntryScopeMode {
    #[inline]
    fn may_be_entry(self) -> bool {
        !matches!(self, Self::Component)
    }

    #[inline]
    fn arg_expr(self) -> &'static str {
        match self {
            Self::Component => "false",
            Self::Entry => "true",
            Self::RuntimeParam => "in_entry_scope",
        }
    }
}

struct LazyBodyEmitter<'a, 'out> {
    out: &'out mut String,
    protocol: &'a WebUIProtocol,
    analyzed: &'a AnalyzedProtocol,
    entry_scope: EntryScopeMode,
    next_id: usize,
}

impl<'a, 'out> LazyBodyEmitter<'a, 'out> {
    fn new(
        out: &'out mut String,
        protocol: &'a WebUIProtocol,
        analyzed: &'a AnalyzedProtocol,
        entry_scope: EntryScopeMode,
    ) -> Self {
        Self {
            out,
            protocol,
            analyzed,
            entry_scope,
            next_id: 0,
        }
    }

    fn fresh_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Emit pruned lazy-discovery logic iteratively (zero Rust recursion).
    fn emit_fragment_list(
        &mut self,
        frag_id: &str,
        initial_indent: usize,
        initial_scope: LexicalScope<'a>,
    ) {
        enum Frame<'p> {
            List {
                frag_id: &'p str,
                fragments: &'p [WebUIFragment],
                index: usize,
                indent: usize,
                scope: LexicalScope<'p>,
                attr_start: Option<usize>,
                route_group_var: Option<String>,
                route_emitted_idx: usize,
                pending_steps: usize,
            },
            CloseBlock {
                indent: usize,
                trailer: CloseTrailer,
            },
        }

        let Some(root_list) = self.protocol.fragments.get(frag_id) else {
            return;
        };
        let Some(root_id) = self
            .analyzed
            .fragment_ids
            .iter()
            .find(|id| id.as_str() == frag_id)
            .map(String::as_str)
        else {
            return;
        };

        let _ = writeln!(self.out, "{}ctx.push_frame();", spaces(initial_indent));
        let root_route_var = self.prepare_route_var(root_id, initial_indent);
        let mut stack = vec![Frame::List {
            frag_id: root_id,
            fragments: &root_list.fragments,
            index: 0,
            indent: initial_indent,
            scope: initial_scope,
            attr_start: None,
            route_group_var: root_route_var,
            route_emitted_idx: 0,
            pending_steps: 0,
        }];

        while let Some(frame) = stack.pop() {
            match frame {
                Frame::CloseBlock { indent, trailer } => {
                    emit_close_block(self.out, indent, trailer);
                }
                Frame::List {
                    frag_id: cur_frag_id,
                    fragments,
                    mut index,
                    indent,
                    scope,
                    mut attr_start,
                    route_group_var,
                    mut route_emitted_idx,
                    mut pending_steps,
                } => {
                    let ind = spaces(indent);
                    let mut pushed_child = false;
                    while index < fragments.len() {
                        let cur_idx = index;
                        index += 1;
                        let inline_child = match fragments[cur_idx].fragment.as_ref() {
                            Some(Fragment::Attribute(attr)) if attr.attr_start => {
                                attr_start = Some(cur_idx);
                                None
                            }
                            Some(Fragment::Component(comp)) => {
                                pending_steps += 1;
                                let start = attr_start.take().unwrap_or(cur_idx);
                                if self.component_is_active(&comp.fragment_id) {
                                    flush_pending_steps(self.out, &ind, &mut pending_steps);
                                    self.emit_component(
                                        indent,
                                        &comp.fragment_id,
                                        &fragments[start..cur_idx],
                                        &scope,
                                    );
                                }
                                None
                            }
                            Some(Fragment::IfCond(if_cond)) => {
                                pending_steps += 1;
                                if self.if_is_active(if_cond) {
                                    flush_pending_steps(self.out, &ind, &mut pending_steps);
                                    self.emit_if(indent, if_cond, &scope)
                                } else {
                                    None
                                }
                            }
                            Some(Fragment::ForLoop(for_loop)) => {
                                pending_steps += 1;
                                if self.for_is_active(for_loop) {
                                    flush_pending_steps(self.out, &ind, &mut pending_steps);
                                    self.emit_for(indent, for_loop, &scope)
                                } else {
                                    None
                                }
                            }
                            Some(Fragment::Route(_)) => {
                                pending_steps += 1;
                                flush_pending_steps(self.out, &ind, &mut pending_steps);
                                if let (Some(g), Some(ref best_var)) = (
                                    self.analyzed.fragment_route_group.get(cur_frag_id).copied(),
                                    &route_group_var,
                                ) {
                                    self.emit_route(&ind, (g, route_emitted_idx), best_var, &scope);
                                }
                                route_emitted_idx += 1;
                                None
                            }
                            Some(Fragment::Outlet(_)) => {
                                pending_steps += 1;
                                if self.analyzed.has_routes {
                                    flush_pending_steps(self.out, &ind, &mut pending_steps);
                                    let _ = writeln!(self.out, "{ind}select_lazy_outlet(ctx)?;");
                                }
                                None
                            }
                            _ => None,
                        };

                        if let Some(child) = inline_child {
                            stack.push(Frame::List {
                                frag_id: cur_frag_id,
                                fragments,
                                index,
                                indent,
                                scope,
                                attr_start,
                                route_group_var,
                                route_emitted_idx,
                                pending_steps,
                            });
                            for (close_ind, trailer) in child.close_blocks {
                                stack.push(Frame::CloseBlock {
                                    indent: close_ind,
                                    trailer,
                                });
                            }
                            let _ = writeln!(
                                self.out,
                                "{}ctx.push_frame();",
                                spaces(child.child_indent)
                            );
                            let child_route_var =
                                self.prepare_route_var(child.child_id, child.child_indent);
                            stack.push(Frame::List {
                                frag_id: child.child_id,
                                fragments: child.fragments,
                                index: 0,
                                indent: child.child_indent,
                                scope: child.scope,
                                attr_start: None,
                                route_group_var: child_route_var,
                                route_emitted_idx: 0,
                                pending_steps: 0,
                            });
                            pushed_child = true;
                            break;
                        }
                    }

                    if !pushed_child {
                        flush_pending_steps(self.out, &ind, &mut pending_steps);
                        let _ = writeln!(self.out, "{ind}ctx.pop_frame()?;");
                    }
                }
            }
        }
    }

    fn component_is_active(&self, comp_id: &str) -> bool {
        self.analyzed
            .fragment_slots
            .get(comp_id)
            .is_none_or(|&slot| {
                self.analyzed.effective_lazy_flag(slot)
                    & (LAZY_FLAG_HAS_LAZY | LAZY_FLAG_HAS_OUTLET)
                    != 0
            })
    }

    fn if_is_active(&self, if_cond: &WebUIFragmentIf) -> bool {
        let may_be_entry = self.entry_scope.may_be_entry();
        if_cond.lazy
            || (may_be_entry && self.analyzed.entry_if_set.contains(&if_cond.fragment_id))
            || self
                .analyzed
                .fragment_slots
                .get(&if_cond.fragment_id)
                .is_none_or(|&slot| {
                    let flags = self.analyzed.effective_lazy_flag(slot);
                    flags & (LAZY_FLAG_HAS_LAZY | LAZY_FLAG_HAS_OUTLET) != 0
                        || (may_be_entry && flags & LAZY_FLAG_HAS_ENTRY_IF != 0)
                })
    }

    fn for_is_active(&self, for_loop: &WebUIFragmentFor) -> bool {
        let may_be_entry = self.entry_scope.may_be_entry();
        self.analyzed
            .fragment_slots
            .get(&for_loop.fragment_id)
            .is_none_or(|&slot| {
                let flags = self.analyzed.effective_lazy_flag(slot);
                flags & (LAZY_FLAG_HAS_LAZY | LAZY_FLAG_HAS_OUTLET) != 0
                    || (may_be_entry && flags & LAZY_FLAG_HAS_ENTRY_IF != 0)
            })
    }

    fn prepare_route_var(&mut self, frag_id: &str, indent: usize) -> Option<String> {
        let &g = self.analyzed.fragment_route_group.get(frag_id)?;
        let ind = spaces(indent);
        let var_name = format!("__lroute_{}", self.fresh_id());
        let _ = writeln!(
            self.out,
            "{ind}let {var_name} = {{ let __segs = aot::routes::split_path(ctx.request_path); aot::routes::select_best_static_route(ROUTE_GROUP_{g}, &ctx.route_base, &__segs) }};"
        );
        Some(var_name)
    }

    fn emit_component(
        &mut self,
        indent_n: usize,
        comp_id: &str,
        attrs: &[WebUIFragment],
        scope: &LexicalScope<'a>,
    ) {
        let ind = spaces(indent_n);
        let Some(&slot) = self.analyzed.fragment_slots.get(comp_id) else {
            let _ = writeln!(
                self.out,
                "{ind}return Err(aot::missing_fragment({}));",
                rust_str_lit(comp_id)
            );
            return;
        };
        let flags = self.analyzed.effective_lazy_flag(slot);
        if flags == 0 {
            return;
        }

        if flags == LAZY_FLAG_HAS_OUTLET {
            let _ = writeln!(self.out, "{ind}if !ctx.route_children.is_empty() {{");
        } else {
            let _ = writeln!(self.out, "{ind}{{");
        }

        let inner = spaces(indent_n + 4);
        let props = self
            .analyzed
            .component_props
            .get(comp_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let var_id = self.fresh_id();
        if !props.is_empty() {
            let _ = writeln!(
                self.out,
                "{inner}let mut __props_{var_id} = Props_{slot}::default();"
            );
        }

        for frag in attrs {
            if let Some(Fragment::Attribute(attr)) = frag.fragment.as_ref() {
                if attr.attr_skip {
                    continue;
                }
                let prop_name = codegen::component_attr_prop_name(attr);
                let target = props
                    .iter()
                    .find(|f| f.prop_name == prop_name)
                    .map(|f| (var_id, f.rust_ident.as_str()));
                self.emit_component_attr(&inner, attr, target, scope);
            }
        }

        let _ = writeln!(self.out, "{inner}ctx.push_frame();");
        if props.is_empty() {
            let _ = writeln!(self.out, "{inner}select_lazy_comp_{slot}(ctx)?;");
        } else {
            let _ = writeln!(
                self.out,
                "{inner}select_lazy_comp_{slot}(ctx, &__props_{var_id})?;"
            );
        }
        let _ = writeln!(self.out, "{inner}ctx.pop_frame()?;");
        let _ = writeln!(self.out, "{ind}}}");
    }

    fn emit_component_attr(
        &mut self,
        inner: &str,
        attr: &WebUIFragmentAttribute,
        target: Option<(usize, &str)>,
        scope: &LexicalScope<'_>,
    ) {
        if let Some(cond) = &attr.condition_tree {
            let cond_var = format!("__lbcond_{}", self.fresh_id());
            let expr = match emit_condition_expr(cond, scope) {
                CompiledCondition::PureBool(e) | CompiledCondition::FallibleBool(e) => e,
            };
            let _ = writeln!(self.out, "{inner}let {cond_var}: bool = {expr};");
            if let Some((var_id, field)) = target {
                let _ = writeln!(
                    self.out,
                    "{inner}__props_{var_id}.{field} = aot::PropValue::Value(aot::StateRef::bool({cond_var}));"
                );
            }
            return;
        }
        if !attr.template.is_empty() {
            let Some(tmpl_list) = self.protocol.fragments.get(&attr.template) else {
                let _ = writeln!(
                    self.out,
                    "{inner}return Err(aot::missing_fragment({}));",
                    rust_str_lit(&attr.template)
                );
                return;
            };
            if let Some((var_id, field)) = target {
                let buf_var = format!("__ltbuf_{}", self.fresh_id());
                let cap = estimate_template_attr_cap(&tmpl_list.fragments);
                let _ = writeln!(
                    self.out,
                    "{inner}let mut {buf_var} = String::with_capacity({cap});"
                );
                emit_template_attr_fill(self.out, inner, &buf_var, &tmpl_list.fragments, scope);
                let _ = writeln!(
                    self.out,
                    "{inner}__props_{var_id}.{field} = aot::PropValue::Value(aot::StateRef::str(&{buf_var}));"
                );
            }
            return;
        }
        let Some((var_id, field)) = target else {
            return;
        };
        if attr.raw_value {
            let _ = writeln!(
                self.out,
                "{inner}__props_{var_id}.{field} = aot::PropValue::Value(aot::StateRef::str({}));",
                rust_str_lit(&attr.value)
            );
        } else if !attr.value.is_empty() {
            let path_expr = emit_path_expr(&attr.value, scope);
            let _ = writeln!(
                self.out,
                "{inner}__props_{var_id}.{field} = match {path_expr} {{ Some(__v) => aot::PropValue::Value(__v), None => aot::PropValue::Absent }};"
            );
        }
    }

    fn emit_if(
        &mut self,
        indent_n: usize,
        if_cond: &WebUIFragmentIf,
        scope: &LexicalScope<'a>,
    ) -> Option<LazyInlineChild<'a>> {
        let ind = spaces(indent_n);
        let Some(&target_slot) = self.analyzed.fragment_slots.get(&if_cond.fragment_id) else {
            let _ = writeln!(
                self.out,
                "{ind}return Err(aot::missing_fragment({}));",
                rust_str_lit(&if_cond.fragment_id)
            );
            return None;
        };
        let target_flags = self.analyzed.effective_lazy_flag(target_slot);
        let may_be_entry = self.entry_scope.may_be_entry();
        let is_entry_if = !if_cond.lazy
            && may_be_entry
            && self.analyzed.entry_if_set.contains(&if_cond.fragment_id);
        let relevant_target = target_flags & (LAZY_FLAG_HAS_LAZY | LAZY_FLAG_HAS_OUTLET) != 0
            || (may_be_entry && target_flags & LAZY_FLAG_HAS_ENTRY_IF != 0);
        if !if_cond.lazy && !is_entry_if && !relevant_target {
            return None;
        }

        let guard_outer_outlet =
            !if_cond.lazy && !is_entry_if && target_flags == LAZY_FLAG_HAS_OUTLET;
        let cond_indent_n = if guard_outer_outlet {
            let _ = writeln!(self.out, "{ind}if !ctx.route_children.is_empty() {{");
            indent_n + 4
        } else {
            indent_n
        };
        let cond_ind = spaces(cond_indent_n);

        let Some(cond) = &if_cond.condition else {
            let _ = writeln!(
                self.out,
                "{cond_ind}return Err(aot::HandlerError::Rendering(\"If fragment missing condition\".to_owned()));"
            );
            if guard_outer_outlet {
                let _ = writeln!(self.out, "{ind}}}");
            }
            return None;
        };
        let cond_expr = match emit_condition_expr(cond, scope) {
            CompiledCondition::PureBool(e) | CompiledCondition::FallibleBool(e) => e,
        };
        let _ = writeln!(self.out, "{cond_ind}if {cond_expr} {{");

        let body_indent_n = cond_indent_n + 4;
        let body_ind = spaces(body_indent_n);
        if if_cond.lazy || is_entry_if {
            if let Some(&bit) = self.analyzed.lazy_fragment_bits.get(&if_cond.fragment_id) {
                let word = (bit / 64) as usize;
                let mask = 1u64 << (bit % 64);
                if !if_cond.lazy && self.entry_scope == EntryScopeMode::RuntimeParam {
                    let _ = writeln!(
                        self.out,
                        "{body_ind}if in_entry_scope {{ ctx.active_lazy_bits[{word}] |= {mask:#x}u64; }}"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "{body_ind}ctx.active_lazy_bits[{word}] |= {mask:#x}u64;"
                    );
                }
            }
        }

        if !relevant_target {
            let _ = writeln!(self.out, "{cond_ind}}}");
            return None;
        }

        let mut close_blocks = Vec::with_capacity(2);
        if guard_outer_outlet {
            close_blocks.push((indent_n, CloseTrailer::None));
        }
        close_blocks.push((cond_indent_n, CloseTrailer::None));

        let guard_inner_outlet =
            (if_cond.lazy || is_entry_if) && target_flags == LAZY_FLAG_HAS_OUTLET;
        let child_indent_n = if guard_inner_outlet {
            let _ = writeln!(self.out, "{body_ind}if !ctx.route_children.is_empty() {{");
            close_blocks.push((body_indent_n, CloseTrailer::None));
            body_indent_n + 4
        } else {
            body_indent_n
        };

        self.enter_child_fragment(
            LazyChildSpec {
                frag_id: &if_cond.fragment_id,
                slot: target_slot,
                child_indent: child_indent_n,
                close_blocks,
            },
            scope.clone(),
        )
    }

    fn emit_for(
        &mut self,
        indent_n: usize,
        for_loop: &WebUIFragmentFor,
        scope: &LexicalScope<'a>,
    ) -> Option<LazyInlineChild<'a>> {
        let ind = spaces(indent_n);
        let Some(&target_slot) = self.analyzed.fragment_slots.get(&for_loop.fragment_id) else {
            let _ = writeln!(
                self.out,
                "{ind}return Err(aot::missing_fragment({}));",
                rust_str_lit(&for_loop.fragment_id)
            );
            return None;
        };
        let target_flags = self.analyzed.effective_lazy_flag(target_slot);
        if target_flags == 0 {
            return None;
        }

        let guard_outlet = target_flags == LAZY_FLAG_HAS_OUTLET;
        let guard_entry_only = self.analyzed.has_lazy
            && self.analyzed.has_entry_if
            && target_flags == LAZY_FLAG_HAS_ENTRY_IF;
        let base_n = if guard_outlet {
            let _ = writeln!(self.out, "{ind}if !ctx.route_children.is_empty() {{");
            indent_n + 4
        } else if guard_entry_only {
            let _ = writeln!(self.out, "{ind}if !ctx.skip_entry_ifs {{");
            indent_n + 4
        } else {
            indent_n
        };
        let base_ind = spaces(base_n);
        let arr_var = format!("__larr_{}", self.fresh_id());
        let col_expr = emit_path_expr(&for_loop.collection, scope);
        let col_lit = rust_str_lit(&for_loop.collection);
        let _ = writeln!(
            self.out,
            "{base_ind}let {arr_var} = match {col_expr} {{ Some(__c) => match __c.as_array() {{ Some(__a) => Some(__a), None => return Err(aot::collection_not_array({col_lit})) }}, None => None }};"
        );
        let _ = writeln!(self.out, "{base_ind}ctx.push_frame();");
        let _ = writeln!(self.out, "{base_ind}ctx.push_frame();");
        let _ = writeln!(self.out, "{base_ind}if let Some(__arr) = {arr_var} {{");

        let loop_n = base_n + 4;
        let loop_ind = spaces(loop_n);
        let item_id = self.fresh_id();
        let ref_ident = format!("__litem_{item_id}");
        let obj_ident = format!("__litem_obj_{item_id}");
        let _ = writeln!(self.out, "{loop_ind}for {ref_ident} in __arr.iter() {{");

        let body_n = loop_n + 4;
        let body_ind = spaces(body_n);
        let _ = writeln!(self.out, "{body_ind}ctx.pop_frame()?;");
        let _ = writeln!(self.out, "{body_ind}ctx.push_frame();");
        let _ = writeln!(self.out, "{body_ind}ctx.push_frame();");
        let _ = writeln!(
            self.out,
            "{body_ind}let {obj_ident} = {ref_ident}.as_object();"
        );

        let mut child_scope = scope.clone();
        child_scope.loops.push(LexicalLoopVar {
            item_name: for_loop.item.clone(),
            ref_ident,
            obj_ident,
        });

        let mut close_blocks = Vec::with_capacity(4);
        if guard_outlet || guard_entry_only {
            close_blocks.push((indent_n, CloseTrailer::None));
        }
        close_blocks.push((base_n, CloseTrailer::RepeatEnd));
        close_blocks.push((loop_n, CloseTrailer::IterationEnd));

        let child_indent_n = if guard_outlet {
            let _ = writeln!(self.out, "{body_ind}if !ctx.route_children.is_empty() {{");
            close_blocks.push((body_n, CloseTrailer::None));
            body_n + 4
        } else {
            body_n
        };

        self.enter_child_fragment(
            LazyChildSpec {
                frag_id: &for_loop.fragment_id,
                slot: target_slot,
                child_indent: child_indent_n,
                close_blocks,
            },
            child_scope,
        )
    }

    fn enter_child_fragment(
        &mut self,
        spec: LazyChildSpec<'_>,
        scope: LexicalScope<'a>,
    ) -> Option<LazyInlineChild<'a>> {
        let LazyChildSpec {
            frag_id,
            slot,
            child_indent,
            close_blocks,
        } = spec;
        if self
            .analyzed
            .shared_or_recursive_fragments
            .contains(frag_id)
        {
            emit_lazy_shared_sub_call(
                self.out,
                &spaces(child_indent),
                slot,
                &scope,
                self.entry_scope.arg_expr(),
            );
            for (close_ind, trailer) in close_blocks.into_iter().rev() {
                emit_close_block(self.out, close_ind, trailer);
            }
            return None;
        }
        let Some(child_list) = self.protocol.fragments.get(frag_id) else {
            let _ = writeln!(
                self.out,
                "{}return Err(aot::missing_fragment({}));",
                spaces(child_indent),
                rust_str_lit(frag_id)
            );
            for (close_ind, trailer) in close_blocks.into_iter().rev() {
                emit_close_block(self.out, close_ind, trailer);
            }
            return None;
        };
        let child_id = self
            .analyzed
            .fragment_ids
            .iter()
            .find(|id| id.as_str() == frag_id)
            .map(String::as_str)?;
        Some(LazyInlineChild {
            child_id,
            fragments: &child_list.fragments,
            child_indent,
            scope,
            close_blocks,
        })
    }

    fn emit_route(
        &mut self,
        indent: &str,
        pos: (usize, usize),
        best_var: &str,
        scope: &LexicalScope<'_>,
    ) {
        let (group_idx, node_idx) = pos;
        let Some(route) = self
            .analyzed
            .route_groups
            .get(group_idx)
            .and_then(|g| g.nodes.get(node_idx))
        else {
            return;
        };
        let content_flags = self
            .analyzed
            .effective_lazy_flag_for(&route.content_fragment_id);
        let comp_flags = self.analyzed.effective_lazy_flag_for(&route.component);

        let _ = writeln!(
            self.out,
            "{indent}if let Some((__midx, ref __rm)) = {best_var} {{ if __midx == {node_idx} {{"
        );
        let inner = format!("{indent}    ");
        let _ = writeln!(
            self.out,
            "{inner}let __saved_base = std::mem::replace(&mut ctx.route_base, std::borrow::Cow::Owned(aot::routes::next_route_base(ctx.request_path, __rm.consumed_segments)));"
        );
        let _ = writeln!(
            self.out,
            "{inner}let __saved_children = std::mem::replace(&mut ctx.route_children, ROUTE_GROUP_{group_idx}[{node_idx}].children);"
        );
        let _ = writeln!(self.out, "{inner}ctx.push_frame();");
        if !route.component.is_empty() {
            let _ = writeln!(self.out, "{inner}ctx.push_frame();");
        }

        if content_flags != 0 {
            if let Some(&cslot) = self.analyzed.fragment_slots.get(&route.content_fragment_id) {
                if content_flags == LAZY_FLAG_HAS_OUTLET {
                    let _ = writeln!(self.out, "{inner}if !ctx.route_children.is_empty() {{");
                    let nested = format!("{inner}    ");
                    emit_lazy_shared_sub_call(self.out, &nested, cslot, scope, "false");
                    let _ = writeln!(self.out, "{inner}}}");
                } else {
                    emit_lazy_shared_sub_call(self.out, &inner, cslot, scope, "false");
                }
            }
        }

        if !route.component.is_empty() {
            let _ = writeln!(self.out, "{inner}ctx.pop_frame()?;");
            if comp_flags != 0 {
                if let Some(&slot) = self.analyzed.fragment_slots.get(&route.component) {
                    let call = comp_default_call(self.analyzed, &route.component, slot);
                    if comp_flags == LAZY_FLAG_HAS_OUTLET {
                        let _ = writeln!(
                            self.out,
                            "{inner}if !ctx.route_children.is_empty() {{ ctx.push_frame(); {call}?; ctx.pop_frame()?; }}"
                        );
                    } else {
                        let _ = writeln!(
                            self.out,
                            "{inner}ctx.push_frame(); {call}?; ctx.pop_frame()?;"
                        );
                    }
                }
            }
        }

        let _ = writeln!(self.out, "{inner}ctx.pop_frame()?;");
        let _ = writeln!(self.out, "{inner}ctx.route_base = __saved_base;");
        let _ = writeln!(self.out, "{inner}ctx.route_children = __saved_children;");
        let _ = writeln!(self.out, "{indent}}} }}");
    }
}

fn flush_pending_steps(out: &mut String, indent: &str, pending: &mut usize) {
    match *pending {
        0 => {}
        1 => {
            let _ = writeln!(out, "{indent}ctx.advance_step()?;");
            *pending = 0;
        }
        n => {
            let _ = writeln!(out, "{indent}ctx.advance_steps({n})?;");
            *pending = 0;
        }
    }
}

fn emit_close_block(out: &mut String, indent: usize, trailer: CloseTrailer) {
    let ind = spaces(indent);
    match trailer {
        CloseTrailer::None => {
            let _ = writeln!(out, "{ind}}}");
        }
        CloseTrailer::IterationEnd => {
            let _ = writeln!(out, "{}ctx.pop_frame()?;", spaces(indent + 4));
            let _ = writeln!(out, "{ind}}}");
        }
        CloseTrailer::RepeatEnd => {
            let _ = writeln!(out, "{ind}}}");
            let _ = writeln!(out, "{ind}ctx.pop_frame()?;");
            let _ = writeln!(out, "{ind}ctx.pop_frame()?;");
        }
    }
}

fn emit_lazy_shared_sub_call(
    out: &mut String,
    indent: &str,
    slot: usize,
    scope: &LexicalScope<'_>,
    entry_scope_expr: &str,
) {
    let dp_expr = dyn_props_arg_expr(scope);
    if let Some(dyn_param) = scope.dyn_loops_param {
        if scope.loops.is_empty() {
            let _ = writeln!(
                out,
                "{indent}select_lazy_sub_{slot}(ctx, {dp_expr}, {dyn_param}, {entry_scope_expr})?;"
            );
        } else {
            let _ = writeln!(out, "{indent}let __dl_saved = {dyn_param}.len();");
            for lv in &scope.loops {
                let _ = writeln!(
                    out,
                    "{indent}{dyn_param}.push(({}, {}));",
                    rust_str_lit(&lv.item_name),
                    lv.ref_ident
                );
            }
            let _ = writeln!(
                out,
                "{indent}let __dl_res = select_lazy_sub_{slot}(ctx, {dp_expr}, {dyn_param}, {entry_scope_expr});"
            );
            let _ = writeln!(out, "{indent}{dyn_param}.truncate(__dl_saved);");
            let _ = writeln!(out, "{indent}__dl_res?;");
        }
    } else if scope.loops.is_empty() {
        let _ = writeln!(
            out,
            "{indent}select_lazy_sub_{slot}(ctx, {dp_expr}, &mut Vec::new(), {entry_scope_expr})?;"
        );
    } else {
        let pairs: Vec<String> = scope
            .loops
            .iter()
            .map(|lv| format!("({}, {})", rust_str_lit(&lv.item_name), lv.ref_ident))
            .collect();
        let _ = writeln!(out, "{indent}let mut __dl = vec![{}];", pairs.join(", "));
        let _ = writeln!(
            out,
            "{indent}select_lazy_sub_{slot}(ctx, {dp_expr}, &mut __dl, {entry_scope_expr})?;"
        );
    }
}
