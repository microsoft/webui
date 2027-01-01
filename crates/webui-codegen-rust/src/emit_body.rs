// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative fragment-list Rust code emitter with static HTML + marker coalescing.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use webui_handler::aot_runtime::codegen;
use webui_protocol::i18n::{MessageUse, MessageValue};
use webui_protocol::web_ui_fragment::Fragment;
use webui_protocol::{
    condition_expr, ComponentWorkPolicy, ConditionExpr, CssStrategy, WebUIFragment,
    WebUIFragmentAttribute, WebUIFragmentComponent, WebUIFragmentFor, WebUIFragmentIf,
    WebUIProtocol,
};

use crate::analyze::{rust_str_lit, structural_signal, AnalyzedProtocol, PropField};
use crate::emit_bootstrap::{
    emit_body_end_hook, emit_body_start_hook, emit_head_end_hook, emit_shadow_styles_hook,
    BootstrapCtx,
};
use crate::emit_expr::{
    emit_condition_expr, emit_path_expr, CompiledCondition, InlinePropBinding, LexicalLoopVar,
    LexicalScope, UnpackedPropObj,
};
use crate::CodegenPlugin;

/// Maximum nested component inlining depth to keep code size strictly bounded.
const MAX_INLINE_COMPONENT_DEPTH: usize = 4;

/// Accumulates consecutive static HTML / hydration-marker chunks and flushes
/// them as a single contiguous `out.write("...")?;` statement.
pub(crate) struct LiteralBuffer {
    buf: String,
}

impl LiteralBuffer {
    pub(crate) fn new() -> Self {
        Self { buf: String::new() }
    }

    pub(crate) fn push(&mut self, s: &str) {
        self.buf.push_str(s);
    }

    pub(crate) fn take(&mut self) -> String {
        std::mem::take(&mut self.buf)
    }

    pub(crate) fn flush(&mut self, out: &mut String, indent: &str) {
        if !self.buf.is_empty() {
            let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&self.buf));
            self.buf.clear();
        }
    }
}

/// Maps each `attr_start` attribute index to its consuming `Component` callsite.
struct CallsiteAttrGroup {
    comp_id: String,
    var_id: usize,
    has_props: bool,
    inline: bool,
}

/// Active component attribute group collected between `attr_start` and `Component`.
enum ActiveAttrGroup {
    StructProps {
        comp_id: String,
        var_id: usize,
        has_props: bool,
    },
    InlineProps {
        comp_id: String,
        bindings: HashMap<String, InlinePropBinding>,
    },
}

/// Child block descriptor returned when inlining a component callsite.
struct InlineCompChild<'a> {
    child_id: &'a str,
    fragments: &'a [WebUIFragment],
    scope: LexicalScope<'a>,
    restore_bss_var: Option<String>,
    pop_shadow: bool,
}

/// Child block descriptor returned when inlining an `<if>` body.
struct InlineIfChild<'a> {
    child_id: &'a str,
    fragments: &'a [WebUIFragment],
    close_marker: Option<&'static str>,
}

/// Child block descriptor returned when inlining a `<for>` body.
struct InlineForChild<'a> {
    child_id: &'a str,
    fragments: &'a [WebUIFragment],
    scope: LexicalScope<'a>,
    close_marker: Option<&'static str>,
}

/// Shared emission state for generating one function body.
pub(crate) struct BodyEmitter<'a, 'out> {
    pub(crate) out: &'out mut String,
    pub(crate) lit: LiteralBuffer,
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) analyzed: &'a AnalyzedProtocol,
    pub(crate) plugin: CodegenPlugin,
    pub(crate) entry_id: &'a str,
    pub(crate) next_id: usize,
    inline_ops_used: usize,
    inline_bytes_used: usize,
}

impl<'a, 'out> BodyEmitter<'a, 'out> {
    pub(crate) fn new(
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
        if inline_depth >= MAX_INLINE_COMPONENT_DEPTH {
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

    fn flush_lit(&mut self, indent: &str) {
        self.lit.flush(self.out, indent);
    }

    fn emit_message_write_escaped(
        &mut self,
        indent: &str,
        msg: &MessageUse,
        scope: &LexicalScope<'_>,
    ) {
        let args_expr = format_message_args_expr(msg, scope);
        let _ = writeln!(
            self.out,
            "{indent}ctx.locale_pack.write_escaped({}u32, {args_expr}, out)?;",
            msg.slot
        );
    }

    /// Emit code for a fragment list slice iteratively (with explicit stack for
    /// inlined `<if>` and `<for>` sub-fragments — zero Rust recursion!).
    pub(crate) fn emit_fragment_slice(
        &mut self,
        frag_id: &str,
        start_index: usize,
        initial_indent: usize,
        initial_scope: LexicalScope<'a>,
    ) {
        struct ListFrame<'p> {
            frag_id: &'p str,
            fragments: &'p [WebUIFragment],
            index: usize,
            indent: usize,
            inline_depth: usize,
            scope: LexicalScope<'p>,
            cse_candidates: HashSet<String>,
            attr_groups: HashMap<usize, CallsiteAttrGroup>,
            inline_comps: HashSet<usize>,
            active_group: Option<ActiveAttrGroup>,
            route_group_var: Option<String>,
            route_emitted_idx: usize,
        }

        enum Frame<'p> {
            List(Box<ListFrame<'p>>),
            CloseBlock {
                indent: usize,
                trailing_marker: Option<&'static str>,
            },
            CloseInlineComp {
                indent: usize,
                restore_bss_var: Option<String>,
                pop_shadow: bool,
            },
        }

        let Some(root_list) = self.protocol.fragments.get(frag_id) else {
            return;
        };
        let Some(root_id_ref) = self
            .analyzed
            .fragment_ids
            .iter()
            .find(|id| id.as_str() == frag_id)
            .map(String::as_str)
        else {
            return;
        };

        let (root_groups, root_inline_comps, root_route_var) =
            self.prepare_list(root_id_ref, &root_list.fragments, initial_indent, 0);
        let root_cse = collect_cse_candidates(
            self.protocol,
            &root_list.fragments,
            start_index,
            &initial_scope,
        );

        let mut stack: Vec<Frame<'a>> = vec![Frame::List(Box::new(ListFrame {
            frag_id: root_id_ref,
            fragments: &root_list.fragments,
            index: start_index,
            indent: initial_indent,
            inline_depth: 0,
            scope: initial_scope,
            cse_candidates: root_cse,
            attr_groups: root_groups,
            inline_comps: root_inline_comps,
            active_group: None,
            route_group_var: root_route_var,
            route_emitted_idx: 0,
        }))];

        while let Some(frame) = stack.pop() {
            match frame {
                Frame::CloseBlock {
                    indent,
                    trailing_marker,
                } => {
                    let ind = spaces(indent);
                    self.flush_lit(&ind);
                    let _ = writeln!(self.out, "{ind}}}");
                    if let Some(marker) = trailing_marker {
                        self.lit.push(marker);
                    }
                }
                Frame::CloseInlineComp {
                    indent,
                    restore_bss_var,
                    pop_shadow,
                } => {
                    let ind = spaces(indent);
                    if pop_shadow {
                        let _ = writeln!(self.out, "{ind}ctx.shadow_roots.pop();");
                    }
                    if let Some(saved_var) = restore_bss_var {
                        let _ = writeln!(
                            self.out,
                            "{ind}ctx.buffered_style_source_scope = {saved_var};"
                        );
                    }
                }
                Frame::List(list_frame) => {
                    let ListFrame {
                        frag_id: cur_frag_id,
                        fragments,
                        mut index,
                        indent,
                        inline_depth,
                        mut scope,
                        cse_candidates,
                        attr_groups,
                        inline_comps,
                        mut active_group,
                        route_group_var,
                        mut route_emitted_idx,
                    } = *list_frame;
                    let ind = spaces(indent);
                    let mut pushed_child = false;

                    while index < fragments.len() {
                        let frag = &fragments[index];
                        let cur_idx = index;
                        index += 1;

                        match frag.fragment.as_ref() {
                            Some(Fragment::Raw(raw)) => {
                                self.lit.push(&raw.value);
                            }
                            Some(Fragment::Signal(sig)) => {
                                if let Some(structural) = structural_signal(frag) {
                                    if let Some(root) = structural.strip_prefix("shadow_styles:") {
                                        let prefix_lit = self.lit.take();
                                        let suffix_lit = match fragments
                                            .get(index)
                                            .and_then(|f| f.fragment.as_ref())
                                        {
                                            Some(Fragment::Raw(next_raw)) => {
                                                index += 1;
                                                next_raw.value.as_str()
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
                                            (&prefix_lit, suffix_lit),
                                        );
                                    } else if self.analyzed.has_boundaries
                                        && structural.starts_with("streaming_root:")
                                    {
                                        self.flush_lit(&ind);
                                        let _ = writeln!(
                                            self.out,
                                            "{ind}if let Some(__ws) = ctx.streaming_root_attr {{ out.write(__ws)?; }}"
                                        );
                                    } else if is_emitted_structural_signal(structural) {
                                        self.flush_lit(&ind);
                                        self.emit_structural_signal(&ind, structural);
                                    }
                                } else {
                                    self.materialize_cse_for_path(
                                        &ind,
                                        &sig.value,
                                        &mut scope,
                                        &cse_candidates,
                                    );
                                    let owns_range = sig.raw && !sig.raw_text_context;
                                    self.flush_lit(&ind);
                                    let path_expr = emit_path_expr(&sig.value, &scope);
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
                                            "{ind}if let Some(__v) = {path_expr} {{ aot::write_signal_raw(out, __v)?; }}"
                                        );
                                    } else {
                                        let _ = writeln!(
                                            self.out,
                                            "{ind}if let Some(__v) = {path_expr} {{ aot::write_signal_escaped(out, __v)?; }}"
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
                                for path in msg.paths() {
                                    self.materialize_cse_for_path(
                                        &ind,
                                        path,
                                        &mut scope,
                                        &cse_candidates,
                                    );
                                }
                                self.flush_lit(&ind);
                                self.emit_message_write_escaped(&ind, msg, &scope);
                            }
                            Some(Fragment::Attribute(attr)) => {
                                if attr.attr_start {
                                    active_group =
                                        self.begin_attr_group(&ind, attr_groups.get(&cur_idx));
                                }
                                self.emit_attribute(
                                    &ind,
                                    attr,
                                    active_group.as_mut(),
                                    (&mut scope, &cse_candidates),
                                );
                            }
                            Some(Fragment::Component(comp)) => {
                                let group_for_comp = active_group.take();
                                let can_inline = inline_comps.contains(&cur_idx);
                                if let Some(child) = self.emit_component_fragment(
                                    &ind,
                                    comp,
                                    group_for_comp,
                                    can_inline,
                                ) {
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        inline_depth,
                                        scope,
                                        cse_candidates,
                                        attr_groups,
                                        inline_comps,
                                        active_group: None,
                                        route_group_var,
                                        route_emitted_idx,
                                    })));
                                    stack.push(Frame::CloseInlineComp {
                                        indent,
                                        restore_bss_var: child.restore_bss_var,
                                        pop_shadow: child.pop_shadow,
                                    });
                                    let child_depth = inline_depth + 1;
                                    let (child_groups, child_inline_comps, child_route_var) = self
                                        .prepare_list(
                                            child.child_id,
                                            child.fragments,
                                            indent,
                                            child_depth,
                                        );
                                    let child_cse = collect_cse_candidates(
                                        self.protocol,
                                        child.fragments,
                                        0,
                                        &child.scope,
                                    );
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: child.child_id,
                                        fragments: child.fragments,
                                        index: 0,
                                        indent,
                                        inline_depth: child_depth,
                                        scope: child.scope,
                                        cse_candidates: child_cse,
                                        attr_groups: child_groups,
                                        inline_comps: child_inline_comps,
                                        active_group: None,
                                        route_group_var: child_route_var,
                                        route_emitted_idx: 0,
                                    })));
                                    pushed_child = true;
                                    break;
                                }
                            }
                            Some(Fragment::IfCond(if_cond)) => {
                                if let Some(cond) = &if_cond.condition {
                                    self.materialize_cse_for_condition(
                                        &ind,
                                        cond,
                                        &mut scope,
                                        &cse_candidates,
                                    );
                                }
                                if let Some(child) =
                                    self.emit_if_start(&ind, indent, if_cond, &scope)
                                {
                                    let parent_scope = scope.clone();
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        inline_depth,
                                        scope: parent_scope,
                                        cse_candidates: cse_candidates.clone(),
                                        attr_groups,
                                        inline_comps,
                                        active_group,
                                        route_group_var,
                                        route_emitted_idx,
                                    })));
                                    stack.push(Frame::CloseBlock {
                                        indent,
                                        trailing_marker: child.close_marker,
                                    });
                                    let child_indent = indent + 4;
                                    let (child_groups, child_inline_comps, child_route_var) = self
                                        .prepare_list(
                                            child.child_id,
                                            child.fragments,
                                            child_indent,
                                            inline_depth,
                                        );
                                    let child_cse = collect_cse_candidates(
                                        self.protocol,
                                        child.fragments,
                                        0,
                                        &scope,
                                    );
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: child.child_id,
                                        fragments: child.fragments,
                                        index: 0,
                                        indent: child_indent,
                                        inline_depth,
                                        scope,
                                        cse_candidates: child_cse,
                                        attr_groups: child_groups,
                                        inline_comps: child_inline_comps,
                                        active_group: None,
                                        route_group_var: child_route_var,
                                        route_emitted_idx: 0,
                                    })));
                                    pushed_child = true;
                                    break;
                                }
                            }
                            Some(Fragment::ForLoop(for_loop)) => {
                                self.materialize_cse_for_path(
                                    &ind,
                                    &for_loop.collection,
                                    &mut scope,
                                    &cse_candidates,
                                );
                                if let Some(child) =
                                    self.emit_for_start(&ind, indent, for_loop, &scope)
                                {
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        inline_depth,
                                        scope,
                                        cse_candidates,
                                        attr_groups,
                                        inline_comps,
                                        active_group,
                                        route_group_var,
                                        route_emitted_idx,
                                    })));
                                    stack.push(Frame::CloseBlock {
                                        indent,
                                        trailing_marker: child.close_marker,
                                    });
                                    stack.push(Frame::CloseBlock {
                                        indent: indent + 4,
                                        trailing_marker: None,
                                    });
                                    let child_indent = indent + 8;
                                    let (child_groups, child_inline_comps, child_route_var) = self
                                        .prepare_list(
                                            child.child_id,
                                            child.fragments,
                                            child_indent,
                                            inline_depth,
                                        );
                                    let child_cse = collect_cse_candidates(
                                        self.protocol,
                                        child.fragments,
                                        0,
                                        &child.scope,
                                    );
                                    stack.push(Frame::List(Box::new(ListFrame {
                                        frag_id: child.child_id,
                                        fragments: child.fragments,
                                        index: 0,
                                        indent: child_indent,
                                        inline_depth,
                                        scope: child.scope,
                                        cse_candidates: child_cse,
                                        attr_groups: child_groups,
                                        inline_comps: child_inline_comps,
                                        active_group: None,
                                        route_group_var: child_route_var,
                                        route_emitted_idx: 0,
                                    })));
                                    pushed_child = true;
                                    break;
                                }
                            }
                            Some(Fragment::Route(_)) => {
                                self.flush_lit(&ind);
                                if let (Some(group_idx), Some(ref best_var)) = (
                                    self.analyzed.fragment_route_group.get(cur_frag_id).copied(),
                                    &route_group_var,
                                ) {
                                    self.emit_route_fragment(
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
                            Some(Fragment::Outlet(_))
                            | Some(Fragment::Plugin(_))
                            | Some(Fragment::Boundary(_))
                            | Some(Fragment::BoundaryEnd(_))
                            | None => {}
                        }
                    }

                    if !pushed_child && !matches!(stack.last(), Some(Frame::CloseInlineComp { .. }))
                    {
                        self.flush_lit(&ind);
                    }
                }
            }
        }
        self.flush_lit(&spaces(initial_indent));
    }

    fn begin_attr_group(
        &mut self,
        ind: &str,
        group: Option<&CallsiteAttrGroup>,
    ) -> Option<ActiveAttrGroup> {
        let group = group?;
        if group.inline {
            return Some(ActiveAttrGroup::InlineProps {
                comp_id: group.comp_id.clone(),
                bindings: HashMap::new(),
            });
        }
        if group.has_props {
            self.flush_lit(ind);
            let comp_slot = self
                .analyzed
                .fragment_slots
                .get(&group.comp_id)
                .copied()
                .unwrap_or(0);
            let _ = writeln!(
                self.out,
                "{ind}let mut __props_{} = Props_{comp_slot}::default();",
                group.var_id
            );
        }
        Some(ActiveAttrGroup::StructProps {
            comp_id: group.comp_id.clone(),
            var_id: group.var_id,
            has_props: group.has_props,
        })
    }

    fn emit_component_fragment(
        &mut self,
        ind: &str,
        comp: &WebUIFragmentComponent,
        group_for_comp: Option<ActiveAttrGroup>,
        can_inline: bool,
    ) -> Option<InlineCompChild<'a>> {
        if can_inline {
            if let Some(child) = self.emit_inline_component_enter(ind, comp, group_for_comp) {
                return Some(child);
            }
            return None;
        }

        self.flush_lit(ind);
        let Some(slot) = self.analyzed.fragment_slots.get(&comp.fragment_id).copied() else {
            let _ = writeln!(
                self.out,
                "{ind}return Err(aot::missing_fragment({}).into());",
                rust_str_lit(&comp.fragment_id)
            );
            return None;
        };
        let needs_bss_guard = !comp.streaming_style_source
            && self.analyzed.uses_style
            && self.plugin == CodegenPlugin::WebUI;
        if needs_bss_guard {
            let _ = writeln!(
                self.out,
                "{ind}let __saved_bss = ctx.buffered_style_source_scope;"
            );
            let _ = writeln!(self.out, "{ind}ctx.buffered_style_source_scope = false;");
        }
        let target_has_props = self
            .analyzed
            .component_props
            .get(&comp.fragment_id)
            .is_some_and(|p| !p.is_empty());
        if target_has_props {
            if let Some(ActiveAttrGroup::StructProps {
                ref comp_id,
                var_id,
                has_props: true,
            }) = group_for_comp
            {
                if comp_id == &comp.fragment_id {
                    let _ = writeln!(
                        self.out,
                        "{ind}render_comp_{slot}(out, ctx, &__props_{var_id})?;"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "{ind}render_comp_{slot}(out, ctx, &Props_{slot}::default())?;"
                    );
                }
            } else {
                let _ = writeln!(
                    self.out,
                    "{ind}render_comp_{slot}(out, ctx, &Props_{slot}::default())?;"
                );
            }
        } else {
            let _ = writeln!(self.out, "{ind}render_comp_{slot}(out, ctx)?;");
        }
        if needs_bss_guard {
            let _ = writeln!(
                self.out,
                "{ind}ctx.buffered_style_source_scope = __saved_bss;"
            );
        }
        None
    }

    fn emit_inline_component_enter(
        &mut self,
        ind: &str,
        comp: &WebUIFragmentComponent,
        group_for_comp: Option<ActiveAttrGroup>,
    ) -> Option<InlineCompChild<'a>> {
        let Some(child_list) = self.protocol.fragments.get(&comp.fragment_id) else {
            self.flush_lit(ind);
            let _ = writeln!(
                self.out,
                "{ind}return Err(aot::missing_fragment({}).into());",
                rust_str_lit(&comp.fragment_id)
            );
            return None;
        };
        let child_id = self
            .analyzed
            .fragment_ids
            .iter()
            .find(|id| id.as_str() == comp.fragment_id)
            .map(String::as_str)?;

        let needs_bss_guard = !comp.streaming_style_source
            && self.analyzed.uses_style
            && self.plugin == CodegenPlugin::WebUI;
        let restore_bss_var = if needs_bss_guard {
            let v = format!("__saved_bss_{}", self.fresh_id());
            let _ = writeln!(self.out, "{ind}let {v} = ctx.buffered_style_source_scope;");
            let _ = writeln!(self.out, "{ind}ctx.buffered_style_source_scope = false;");
            Some(v)
        } else {
            None
        };

        if let Some(&cidx) = self.analyzed.component_by_name.get(&comp.fragment_id) {
            let cmeta = &self.analyzed.components[cidx];
            if cmeta.css_strategy == CssStrategy::Module && !cmeta.css.is_empty() {
                self.flush_lit(ind);
                let _ = writeln!(
                    self.out,
                    "{ind}if !ctx.is_rendered({}u32) {{",
                    cmeta.component_bit
                );
                let _ = writeln!(
                    self.out,
                    "{ind}    aot::write_css_module_importmap(out, {}, {}, ctx.nonce)?;",
                    rust_str_lit(&cmeta.name),
                    rust_str_lit(&cmeta.css)
                );
                let _ = writeln!(
                    self.out,
                    "{ind}    ctx.mark_rendered({}u32);",
                    cmeta.component_bit
                );
                let _ = writeln!(self.out, "{ind}}}");
            } else if self.plugin == CodegenPlugin::WebUI {
                let _ = writeln!(
                    self.out,
                    "{ind}ctx.mark_rendered({}u32);",
                    cmeta.component_bit
                );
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

        let inline_props = match group_for_comp {
            Some(ActiveAttrGroup::InlineProps { comp_id, bindings })
                if comp_id == comp.fragment_id =>
            {
                bindings
            }
            _ => HashMap::new(),
        };

        // Pre-unpack `.as_object()` + hoisted root fallback ONCE for dotted inline props.
        let mut prop_objs = HashMap::new();
        if let Some(dotted) = self.analyzed.component_dotted_props.get(&comp.fragment_id) {
            let mut sorted_names: Vec<&String> = dotted
                .iter()
                .filter(|name| inline_props.contains_key(name.as_str()))
                .collect();
            sorted_names.sort_unstable();
            for prop_name in sorted_names {
                if let Some(binding) = inline_props.get(prop_name) {
                    let uid = self.fresh_id();
                    let obj_ident = format!("__ipobj_{uid}");
                    let fb_ident = format!("__iproot_{uid}");
                    let val_expr = binding.as_opt_state_ref_expr();
                    let name_lit = rust_str_lit(prop_name);
                    let _ = writeln!(
                        self.out,
                        "{ind}let ({obj_ident}, {fb_ident}) = match {val_expr} {{ Some(__v) => (__v.as_object(), aot::obj_field(ctx.root_obj, {name_lit}).and_then(aot::StateRef::as_object)), None => (None, None) }};"
                    );
                    prop_objs.insert(
                        prop_name.clone(),
                        UnpackedPropObj {
                            obj_ident,
                            root_fb_ident: fb_ident,
                        },
                    );
                }
            }
        }

        let scope = LexicalScope {
            owner_id: child_id,
            inline_props,
            prop_objs,
            ..LexicalScope::default()
        };
        Some(InlineCompChild {
            child_id,
            fragments: &child_list.fragments,
            scope,
            restore_bss_var,
            pop_shadow,
        })
    }

    fn prepare_list(
        &mut self,
        frag_id: &str,
        fragments: &[WebUIFragment],
        indent: usize,
        inline_depth: usize,
    ) -> (
        HashMap<usize, CallsiteAttrGroup>,
        HashSet<usize>,
        Option<String>,
    ) {
        let mut attr_groups = HashMap::new();
        let mut inline_comps = HashSet::new();
        let mut current_start: Option<usize> = None;
        for (idx, frag) in fragments.iter().enumerate() {
            match frag.fragment.as_ref() {
                Some(Fragment::Attribute(attr)) if attr.attr_start => {
                    current_start = Some(idx);
                }
                Some(Fragment::Component(comp)) => {
                    let inline = self.try_reserve_inline_budget(&comp.fragment_id, inline_depth);
                    if inline {
                        inline_comps.insert(idx);
                    }
                    if let Some(start_idx) = current_start.take() {
                        let has_props = self
                            .analyzed
                            .component_props
                            .get(&comp.fragment_id)
                            .is_some_and(|p| !p.is_empty());
                        let var_id = self.fresh_id();
                        attr_groups.insert(
                            start_idx,
                            CallsiteAttrGroup {
                                comp_id: comp.fragment_id.clone(),
                                var_id,
                                has_props,
                                inline,
                            },
                        );
                    }
                }
                _ => {}
            }
        }

        let route_var = self.analyzed.fragment_route_group.get(frag_id).map(|&g| {
            let ind = spaces(indent);
            self.flush_lit(&ind);
            let var_name = format!("__best_route_{}", self.fresh_id());
            let _ = writeln!(
                self.out,
                "{ind}let {var_name} = {{ let __segs = aot::routes::split_path_inline(ctx.request_path); aot::routes::select_best_static_route_hit(ROUTE_GROUP_{g}, ctx.route_base_segs, __segs.as_slice()) }};"
            );
            var_name
        });

        (attr_groups, inline_comps, route_var)
    }

    fn materialize_cse_for_path(
        &mut self,
        indent: &str,
        path: &str,
        scope: &mut LexicalScope<'_>,
        candidates: &HashSet<String>,
    ) {
        if scope.dyn_loops_param.is_some()
            || scope.dyn_props_param.is_some()
            || scope.cse_vals.contains_key(path)
        {
            return;
        }
        // 1. Materialize 1-segment parent root object (e.g. `activeUser` for `activeUser.name`).
        if let Some((first, second)) = path.split_once('.') {
            let next_seg = second.split('.').next().unwrap_or("");
            if next_seg != "length"
                && candidates.contains(first)
                && !scope.cse_objs.contains_key(first)
                && !scope.loops.iter().any(|lv| lv.item_name == first)
                && !scope.inline_props.contains_key(first)
                && !scope.props.iter().any(|p| p.prop_name == first)
            {
                let base_expr = emit_path_expr(first, scope);
                let obj_var = format!("__cobj_{}", self.fresh_id());
                let _ = writeln!(
                    self.out,
                    "{indent}let {obj_var} = ({base_expr}).and_then(aot::StateRef::as_object);"
                );
                scope.cse_objs.insert(first.to_owned(), obj_var);
            }
        }
        // 2. Materialize exact repeated path (skip trivial single-ident loop/inline-prop locals).
        if !candidates.contains(path) {
            return;
        }
        if !path.contains('.')
            && (scope.loops.iter().any(|lv| lv.item_name == path)
                || scope.inline_props.contains_key(path))
        {
            return;
        }
        let expr = emit_path_expr(path, scope);
        let val_var = format!("__cval_{}", self.fresh_id());
        let _ = writeln!(self.out, "{indent}let {val_var} = {expr};");
        scope.cse_vals.insert(path.to_owned(), val_var);
    }

    fn materialize_cse_for_condition(
        &mut self,
        indent: &str,
        cond: &ConditionExpr,
        scope: &mut LexicalScope<'_>,
        candidates: &HashSet<String>,
    ) {
        // Only materialize unconditional top-level identifier/predicate LHS (preserving
        // exact short-circuit semantics on `&&`/`||`).
        match &cond.expr {
            Some(condition_expr::Expr::Identifier(id))
                if id.value != "true" && id.value != "false" =>
            {
                self.materialize_cse_for_path(indent, &id.value, scope, candidates);
            }
            Some(condition_expr::Expr::Predicate(pred)) => {
                self.materialize_cse_for_path(indent, &pred.left, scope, candidates);
                if let Some((parent, seg)) = pred.left.split_once('.') {
                    if seg == "length" {
                        self.materialize_cse_for_path(indent, parent, scope, candidates);
                    }
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    if let Some(condition_expr::Expr::Identifier(id)) = &inner.expr {
                        if id.value != "true" && id.value != "false" {
                            self.materialize_cse_for_path(indent, &id.value, scope, candidates);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn emit_structural_signal(&mut self, indent: &str, structural: &str) {
        let bctx = BootstrapCtx {
            protocol: self.protocol,
            analyzed: self.analyzed,
            plugin: self.plugin,
        };
        if structural == "head_end" {
            emit_head_end_hook(self.out, indent, self.entry_id, bctx);
            return;
        }
        if structural == "body_start" {
            emit_body_start_hook(self.out, indent, self.analyzed);
            return;
        }
        if structural == "body_end" {
            emit_body_end_hook(self.out, indent, self.entry_id, bctx);
        }
    }

    fn emit_attribute(
        &mut self,
        indent: &str,
        attr: &WebUIFragmentAttribute,
        active_group: Option<&mut ActiveAttrGroup>,
        scope_cse: (&mut LexicalScope<'_>, &HashSet<String>),
    ) {
        let (scope, cse_candidates) = scope_cse;
        let target_prop = self.resolve_target_prop(attr, active_group.as_deref());

        // 1. Boolean attribute (`?attr="condition"`).
        if let Some(cond) = &attr.condition_tree {
            self.materialize_cse_for_condition(indent, cond, scope, cse_candidates);
            self.flush_lit(indent);
            let cond_var = format!("__bcond_{}", self.fresh_id());
            match emit_condition_expr(cond, scope) {
                CompiledCondition::PureBool(expr) | CompiledCondition::FallibleBool(expr) => {
                    let _ = writeln!(self.out, "{indent}let {cond_var}: bool = {expr};");
                }
            }
            if let Some(target) = target_prop {
                match target {
                    TargetProp::Struct(var_id, field_ident) => {
                        let _ = writeln!(
                            self.out,
                            "{indent}__props_{var_id}.{field_ident} = aot::PropValue::Value(aot::StateRef::bool({cond_var}));"
                        );
                    }
                    TargetProp::Inline(prop_name) => {
                        if let Some(ActiveAttrGroup::InlineProps { bindings, .. }) = active_group {
                            bindings
                                .insert(prop_name, InlinePropBinding::BoolIdent(cond_var.clone()));
                        }
                    }
                }
            }
            let attr_str = format!(" {}", attr.name);
            let _ = writeln!(
                self.out,
                "{indent}if {cond_var} {{ out.write({})?; }}",
                rust_str_lit(&attr_str)
            );
            return;
        }

        // 2. Template attribute (mixed static + dynamic).
        if !attr.template.is_empty() {
            let Some(tmpl_list) = self.protocol.fragments.get(&attr.template) else {
                self.flush_lit(indent);
                let _ = writeln!(
                    self.out,
                    "{indent}return Err(aot::missing_fragment({}).into());",
                    rust_str_lit(&attr.template)
                );
                return;
            };
            if let Some(target) = target_prop {
                self.flush_lit(indent);
                let buf_var = format!("__tbuf_{}", self.fresh_id());
                let cap = estimate_template_attr_cap(&tmpl_list.fragments);
                let _ = writeln!(
                    self.out,
                    "{indent}let mut {buf_var} = String::with_capacity({cap});"
                );
                emit_template_attr_fill(
                    self.out,
                    (indent, &buf_var),
                    &tmpl_list.fragments,
                    scope,
                    false,
                );
                let prefix = format!(" {}=\"", attr.name);
                let _ = writeln!(
                    self.out,
                    "{indent}out.write_prefixed_escaped_attribute({}, &{buf_var})?;",
                    rust_str_lit(&prefix)
                );
                match target {
                    TargetProp::Struct(var_id, field_ident) => {
                        let _ = writeln!(
                            self.out,
                            "{indent}__props_{var_id}.{field_ident} = aot::PropValue::Value(aot::StateRef::str(&{buf_var}));"
                        );
                    }
                    TargetProp::Inline(prop_name) => {
                        if let Some(ActiveAttrGroup::InlineProps { bindings, .. }) = active_group {
                            bindings.insert(prop_name, InlinePropBinding::StrIdent(buf_var));
                        }
                    }
                }
            } else {
                // Direct pre-escaped streaming into `LiteralBuffer` + `write_signal_escaped`.
                self.lit.push(" ");
                self.lit.push(&attr.name);
                self.lit.push("=\"");
                for frag in &tmpl_list.fragments {
                    match frag.fragment.as_ref() {
                        Some(Fragment::Raw(raw)) => {
                            let escaped = webui_handler::encode_safe(&raw.value);
                            self.lit.push(&escaped);
                        }
                        Some(Fragment::Signal(sig)) => {
                            self.materialize_cse_for_path(
                                indent,
                                &sig.value,
                                scope,
                                cse_candidates,
                            );
                            self.flush_lit(indent);
                            let path_expr = emit_path_expr(&sig.value, scope);
                            let _ = writeln!(
                                self.out,
                                "{indent}if let Some(__v) = {path_expr} {{ aot::write_signal_escaped(out, __v)?; }}"
                            );
                        }
                        Some(Fragment::Message(msg)) => {
                            for path in msg.paths() {
                                self.materialize_cse_for_path(indent, path, scope, cse_candidates);
                            }
                            self.flush_lit(indent);
                            self.emit_message_write_escaped(indent, msg, scope);
                        }
                        _ => {}
                    }
                }
                self.lit.push("\"");
            }
            return;
        }

        // 3. Static `raw_value` attribute — pre-escaped at codegen time into LiteralBuffer!
        if attr.raw_value {
            let escaped = webui_handler::encode_safe(&attr.value);
            self.lit.push(" ");
            self.lit.push(&attr.name);
            self.lit.push("=\"");
            self.lit.push(&escaped);
            self.lit.push("\"");
            if let Some(target) = target_prop {
                match target {
                    TargetProp::Struct(var_id, field_ident) => {
                        self.flush_lit(indent);
                        let _ = writeln!(
                            self.out,
                            "{indent}__props_{var_id}.{field_ident} = aot::PropValue::Value(aot::StateRef::str({}));",
                            rust_str_lit(&attr.value)
                        );
                    }
                    TargetProp::Inline(prop_name) => {
                        if let Some(ActiveAttrGroup::InlineProps { bindings, .. }) = active_group {
                            bindings.insert(
                                prop_name,
                                InlinePropBinding::StaticStr(attr.value.clone()),
                            );
                        }
                    }
                }
            }
            return;
        }

        if attr.value.is_empty() {
            return;
        }

        // 4. Complex `:prop` attribute (does NOT emit HTML; forwards Value or Absent to component).
        if attr.complex {
            if let Some(target) = target_prop {
                self.materialize_cse_for_path(indent, &attr.value, scope, cse_candidates);
                let path_expr = emit_path_expr(&attr.value, scope);
                match target {
                    TargetProp::Struct(var_id, field_ident) => {
                        self.flush_lit(indent);
                        let _ = writeln!(
                            self.out,
                            "{indent}__props_{var_id}.{field_ident} = match {path_expr} {{ Some(__v) => aot::PropValue::Value(__v), None => aot::PropValue::Absent }};"
                        );
                    }
                    TargetProp::Inline(prop_name) => {
                        let ip_var = if let Some(cse_id) = scope.cse_vals.get(&attr.value) {
                            cse_id.clone()
                        } else {
                            let v = format!("__ip_{}", self.fresh_id());
                            let _ = writeln!(self.out, "{indent}let {v} = {path_expr};");
                            v
                        };
                        if let Some(ActiveAttrGroup::InlineProps { bindings, .. }) = active_group {
                            bindings.insert(prop_name, InlinePropBinding::OptIdent(ip_var));
                        }
                    }
                }
            }
            return;
        }

        // 5. Simple dynamic attribute (`name="{{expr}}"`).
        self.materialize_cse_for_path(indent, &attr.value, scope, cse_candidates);
        self.flush_lit(indent);
        let val_var = if let Some(cse_id) = scope.cse_vals.get(&attr.value) {
            cse_id.clone()
        } else {
            let path_expr = emit_path_expr(&attr.value, scope);
            let v = format!("__av_{}", self.fresh_id());
            let _ = writeln!(self.out, "{indent}let {v} = {path_expr};");
            v
        };
        if attr.name == "value" {
            let _ = writeln!(
                self.out,
                "{indent}if let Some(__v) = {val_var} {{ aot::write_dynamic_value_attr(out, __v)?; }}"
            );
        } else {
            let prefix = format!(" {}=\"", attr.name);
            let _ = writeln!(
                self.out,
                "{indent}if let Some(__v) = {val_var} {{ aot::write_prefixed_dynamic_attr(out, {}, __v)?; }}",
                rust_str_lit(&prefix)
            );
        }
        if let Some(target) = target_prop {
            match target {
                TargetProp::Struct(var_id, field_ident) => {
                    let _ = writeln!(
                        self.out,
                        "{indent}__props_{var_id}.{field_ident} = match {val_var} {{ Some(__v) => aot::PropValue::Value(__v), None => aot::PropValue::Absent }};"
                    );
                }
                TargetProp::Inline(prop_name) => {
                    if let Some(ActiveAttrGroup::InlineProps { bindings, .. }) = active_group {
                        bindings.insert(prop_name, InlinePropBinding::OptIdent(val_var));
                    }
                }
            }
        }
    }

    fn resolve_target_prop(
        &self,
        attr: &WebUIFragmentAttribute,
        active_group: Option<&ActiveAttrGroup>,
    ) -> Option<TargetProp<'a>> {
        if attr.attr_skip {
            return None;
        }
        let group = active_group?;
        let (comp_id, is_inline, var_id) = match group {
            ActiveAttrGroup::StructProps {
                comp_id,
                var_id,
                has_props,
            } => {
                if !*has_props {
                    return None;
                }
                (comp_id.as_str(), false, *var_id)
            }
            ActiveAttrGroup::InlineProps { comp_id, .. } => (comp_id.as_str(), true, 0),
        };
        let prop_name = codegen::component_attr_prop_name(attr);
        let fields = self.analyzed.component_props.get(comp_id)?;
        let field = fields.iter().find(|f| f.prop_name == prop_name)?;
        if is_inline {
            Some(TargetProp::Inline(field.prop_name.clone()))
        } else {
            Some(TargetProp::Struct(var_id, field.rust_ident.as_str()))
        }
    }

    fn emit_if_start(
        &mut self,
        indent: &str,
        indent_n: usize,
        if_cond: &WebUIFragmentIf,
        scope: &LexicalScope<'a>,
    ) -> Option<InlineIfChild<'a>> {
        let Some(cond) = &if_cond.condition else {
            self.flush_lit(indent);
            let _ = writeln!(
                self.out,
                "{indent}return Err(aot::HandlerError::Rendering(\"If fragment missing condition\".to_owned()).into());"
            );
            return None;
        };

        let cond_code = match emit_condition_expr(cond, scope) {
            CompiledCondition::PureBool(expr) => {
                if self.plugin == CodegenPlugin::WebUI {
                    self.lit.push("<!--wc-->");
                }
                self.flush_lit(indent);
                expr
            }
            CompiledCondition::FallibleBool(expr) => {
                self.flush_lit(indent);
                let cv = format!("__icond_{}", self.fresh_id());
                let _ = writeln!(self.out, "{indent}let {cv}: bool = {expr};");
                if self.plugin == CodegenPlugin::WebUI {
                    let _ = writeln!(self.out, "{indent}out.write(\"<!--wc-->\")?;");
                }
                cv
            }
        };

        let _ = writeln!(self.out, "{indent}if {cond_code} {{");
        let inner = spaces(indent_n + 4);

        if if_cond.lazy {
            let frag_lit = rust_str_lit(&if_cond.fragment_id);
            if let Some(&bit) = self.analyzed.lazy_fragment_bits.get(&if_cond.fragment_id) {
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
                    "{inner}emit_style_closure_by_name(out, ctx, {frag_lit}, false, true)?;"
                );
            }
        }

        let trailing = (self.plugin == CodegenPlugin::WebUI).then_some("<!--/wc-->");

        if self
            .analyzed
            .shared_or_recursive_fragments
            .contains(&if_cond.fragment_id)
        {
            if let Some(&slot) = self.analyzed.fragment_slots.get(&if_cond.fragment_id) {
                emit_shared_subfragment_call(self.out, &inner, slot, scope);
            } else {
                let _ = writeln!(
                    self.out,
                    "{inner}return Err(aot::missing_fragment({}).into());",
                    rust_str_lit(&if_cond.fragment_id)
                );
            }
            let _ = writeln!(self.out, "{indent}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        }

        let Some(child_list) = self.protocol.fragments.get(&if_cond.fragment_id) else {
            let _ = writeln!(
                self.out,
                "{inner}return Err(aot::missing_fragment({}).into());",
                rust_str_lit(&if_cond.fragment_id)
            );
            let _ = writeln!(self.out, "{indent}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        };
        let child_id = self
            .analyzed
            .fragment_ids
            .iter()
            .find(|id| id.as_str() == if_cond.fragment_id)
            .map(String::as_str)?;

        Some(InlineIfChild {
            child_id,
            fragments: &child_list.fragments,
            close_marker: trailing,
        })
    }

    fn emit_for_start(
        &mut self,
        indent: &str,
        indent_n: usize,
        for_loop: &WebUIFragmentFor,
        scope: &LexicalScope<'a>,
    ) -> Option<InlineForChild<'a>> {
        self.flush_lit(indent);

        let arr_var = format!("__arr_{}", self.fresh_id());
        let col_expr = emit_path_expr(&for_loop.collection, scope);
        let col_lit = rust_str_lit(&for_loop.collection);
        let _ = writeln!(
            self.out,
            "{indent}let {arr_var} = match {col_expr} {{ Some(__c) => match __c.as_array() {{ Some(__a) => Some(__a), None => return Err(aot::collection_not_array({col_lit}).into()) }}, None => None }};"
        );
        if self.plugin == CodegenPlugin::WebUI {
            let _ = writeln!(self.out, "{indent}out.write(\"<!--wr-->\")?;");
        }
        let trailing = (self.plugin == CodegenPlugin::WebUI).then_some("<!--/wr-->");

        let _ = writeln!(self.out, "{indent}if let Some(__arr) = {arr_var} {{");
        let per_iter = crate::analyze::estimate_loop_iter_capacity(
            self.protocol,
            &self.analyzed.style_closures,
            &for_loop.fragment_id,
        );
        let item_id = self.fresh_id();
        let ref_ident = format!("__item_{item_id}");
        let obj_ident = format!("__item_obj_{item_id}");
        let inner = spaces(indent_n + 4);
        let _ = writeln!(
            self.out,
            "{inner}out.reserve(__arr.len().saturating_mul({per_iter}).min(4 * 1024 * 1024));"
        );
        let (root_fb_ident, hint_array) = if !self
            .analyzed
            .shared_or_recursive_fragments
            .contains(&for_loop.fragment_id)
        {
            let dotted_fields =
                collect_loop_dotted_fields(self.protocol, &for_loop.fragment_id, &for_loop.item);
            if dotted_fields.is_empty() {
                (None, None)
            } else {
                let fb = format!("__root_fb_{item_id}");
                let _ = writeln!(
                    self.out,
                    "{inner}let {fb} = aot::obj_field(ctx.root_obj, {}).and_then(aot::StateRef::as_object);",
                    rust_str_lit(&for_loop.item)
                );
                let hints_ident = format!("__hints_{item_id}");
                let count = dotted_fields.len();
                let _ = writeln!(self.out, "{inner}let mut {hints_ident} = [0u32; {count}];");
                let slot_map: HashMap<String, usize> = dotted_fields
                    .into_iter()
                    .enumerate()
                    .map(|(idx, field)| (field, idx))
                    .collect();
                (Some(fb), Some((hints_ident, slot_map)))
            }
        } else {
            (None, None)
        };
        let _ = writeln!(self.out, "{inner}for {ref_ident} in __arr.iter() {{");
        let body_ind = spaces(indent_n + 8);
        let _ = writeln!(
            self.out,
            "{body_ind}let {obj_ident} = {ref_ident}.as_object();"
        );

        if self.plugin == CodegenPlugin::WebUI {
            self.lit.push("<!--wi-->");
        }

        let mut child_scope = scope.clone();
        child_scope.invalidate_cse_root(&for_loop.item);
        child_scope.loops.push(LexicalLoopVar {
            item_name: for_loop.item.clone(),
            ref_ident,
            obj_ident,
            root_fb_ident,
            hint_array,
        });

        if self
            .analyzed
            .shared_or_recursive_fragments
            .contains(&for_loop.fragment_id)
        {
            self.flush_lit(&body_ind);
            if let Some(&slot) = self.analyzed.fragment_slots.get(&for_loop.fragment_id) {
                emit_shared_subfragment_call(self.out, &body_ind, slot, &child_scope);
            } else {
                let _ = writeln!(
                    self.out,
                    "{body_ind}return Err(aot::missing_fragment({}).into());",
                    rust_str_lit(&for_loop.fragment_id)
                );
            }
            let _ = writeln!(self.out, "{inner}}}");
            let _ = writeln!(self.out, "{indent}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        }

        let Some(child_list) = self.protocol.fragments.get(&for_loop.fragment_id) else {
            self.flush_lit(&body_ind);
            let _ = writeln!(
                self.out,
                "{body_ind}return Err(aot::missing_fragment({}).into());",
                rust_str_lit(&for_loop.fragment_id)
            );
            let _ = writeln!(self.out, "{inner}}}");
            let _ = writeln!(self.out, "{indent}}}");
            if let Some(m) = trailing {
                self.lit.push(m);
            }
            return None;
        };
        let child_id = self
            .analyzed
            .fragment_ids
            .iter()
            .find(|id| id.as_str() == for_loop.fragment_id)
            .map(String::as_str)?;

        Some(InlineForChild {
            child_id,
            fragments: &child_list.fragments,
            scope: child_scope,
            close_marker: trailing,
        })
    }

    fn emit_route_fragment(
        &mut self,
        indent: &str,
        pos: (usize, usize),
        best_var: &str,
        scope: &LexicalScope<'_>,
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
            |out, inner, cslot| emit_shared_subfragment_call(out, inner, cslot, scope),
        );
    }
}

pub(crate) struct RouteEmitCtx<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) analyzed: &'a AnalyzedProtocol,
    pub(crate) plugin: CodegenPlugin,
    pub(crate) indent: &'a str,
    pub(crate) pos: (usize, usize),
    pub(crate) best_var: &'a str,
}

pub(crate) fn component_interaction_attr(protocol: &WebUIProtocol, tag: &str) -> &'static str {
    let wp = protocol
        .components
        .get(tag)
        .and_then(|c| ComponentWorkPolicy::try_from(c.work_policy).ok());
    if matches!(
        wp,
        Some(ComponentWorkPolicy::Interaction | ComponentWorkPolicy::LazyRenderInteraction)
    ) {
        " data-webui-interaction"
    } else {
        ""
    }
}

pub(crate) fn emit_route_fragment_with(
    out: &mut String,
    rctx: RouteEmitCtx<'_>,
    emit_content: impl FnOnce(&mut String, &str, usize),
) {
    let (group_idx, node_idx) = rctx.pos;
    let Some(group) = rctx.analyzed.route_groups.get(group_idx) else {
        return;
    };
    let Some(route) = group.nodes.get(node_idx) else {
        return;
    };
    let indent = rctx.indent;

    let mut open = format!("<webui-route path=\"{}\"", route.path);
    if !route.component.is_empty() {
        let _ = write!(&mut open, " component=\"{}\"", route.component);
    }
    if route.exact {
        open.push_str(" exact");
    }
    if !route.pending_component.is_empty() {
        let _ = write!(&mut open, " pending=\"{}\"", route.pending_component);
    }
    if !route.error_component.is_empty() {
        let _ = write!(&mut open, " error=\"{}\"", route.error_component);
    }
    if route.keep_alive {
        open.push_str(" keep-alive");
    }
    let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&open));

    let _ = writeln!(
        out,
        "{indent}if let Some((__midx, ref __rm)) = {} {{ if __midx == {node_idx} {{",
        rctx.best_var
    );
    let inner = format!("{indent}    ");
    let _ = writeln!(out, "{inner}let __ri = ctx.route_chain_index;");
    let _ = writeln!(out, "{inner}ctx.route_chain_index += 1;");
    let _ = writeln!(out, "{inner}out.write(\" data-ri=\\\"\")?;");
    let _ = writeln!(out, "{inner}aot::write_usize(out, __ri)?;");
    let _ = writeln!(out, "{inner}out.write(\"\\\" active>\")?;");
    let _ = writeln!(
        out,
        "{inner}let __saved_base = std::mem::replace(&mut ctx.route_base_segs, __rm.consumed_segments);"
    );
    let _ = writeln!(
        out,
        "{inner}let __saved_children = std::mem::replace(&mut ctx.route_children, ROUTE_GROUP_{group_idx}[{node_idx}].children);"
    );
    if rctx.analyzed.uses_style && rctx.plugin == CodegenPlugin::WebUI {
        let _ = writeln!(
            out,
            "{inner}let __saved_bss = ctx.buffered_style_source_scope;"
        );
        let _ = writeln!(
            out,
            "{inner}ctx.buffered_style_source_scope &= {};",
            route.streaming_style_source
        );
    }

    if !route.content_fragment_id.is_empty() {
        if let Some(&cslot) = rctx.analyzed.fragment_slots.get(&route.content_fragment_id) {
            emit_content(out, &inner, cslot);
        }
    }

    if !route.component.is_empty() {
        let owns_css = codegen::component_owns_css_tree(&route.component, rctx.protocol);
        if !owns_css && rctx.analyzed.has_style_closures {
            let comp_lit = rust_str_lit(&route.component);
            let _ = writeln!(
                out,
                "{inner}emit_style_closure_by_name(out, ctx, {comp_lit}, false, false)?;"
            );
        }
        let interaction = component_interaction_attr(rctx.protocol, &route.component);
        let open_tag = format!("<{}{interaction}>", route.component);
        let _ = writeln!(out, "{inner}out.write({})?;", rust_str_lit(&open_tag));
        if let Some(&slot) = rctx.analyzed.fragment_slots.get(&route.component) {
            let target_has_props = rctx
                .analyzed
                .component_props
                .get(&route.component)
                .is_some_and(|p| !p.is_empty());
            if target_has_props {
                let _ = writeln!(
                    out,
                    "{inner}render_comp_{slot}(out, ctx, &Props_{slot}::default())?;"
                );
            } else {
                let _ = writeln!(out, "{inner}render_comp_{slot}(out, ctx)?;");
            }
        }
        let close_tag = format!("</{}>", route.component);
        let _ = writeln!(out, "{inner}out.write({})?;", rust_str_lit(&close_tag));
    }

    if rctx.analyzed.uses_style && rctx.plugin == CodegenPlugin::WebUI {
        let _ = writeln!(out, "{inner}ctx.buffered_style_source_scope = __saved_bss;");
    }
    let _ = writeln!(out, "{inner}ctx.route_base_segs = __saved_base;");
    let _ = writeln!(out, "{inner}ctx.route_children = __saved_children;");
    let _ = writeln!(
        out,
        "{indent}}} else {{ out.write(\" style=\\\"display:none\\\">\")?; }} }} else {{ out.write(\" style=\\\"display:none\\\">\")?; }}"
    );
    let _ = writeln!(out, "{indent}out.write(\"</webui-route>\")?;");
}

enum TargetProp<'a> {
    Struct(usize, &'a str),
    Inline(String),
}

fn collect_cse_candidates(
    protocol: &WebUIProtocol,
    fragments: &[WebUIFragment],
    start_index: usize,
    scope: &LexicalScope<'_>,
) -> HashSet<String> {
    if scope.dyn_loops_param.is_some() || scope.dyn_props_param.is_some() {
        return HashSet::new();
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut visited = HashSet::new();
    let mut stack: Vec<(&[WebUIFragment], usize)> = vec![(fragments, start_index)];

    while let Some((slice, idx)) = stack.pop() {
        for frag in &slice[idx..] {
            match frag.fragment.as_ref() {
                Some(Fragment::Signal(sig)) if !(sig.raw && sig.value.starts_with("}}}webui:")) => {
                    bump_cse_path(&sig.value, &mut counts);
                }
                Some(Fragment::Message(msg)) => {
                    for path in msg.paths() {
                        bump_cse_path(path, &mut counts);
                    }
                }
                Some(Fragment::Attribute(attr)) => {
                    if let Some(cond) = &attr.condition_tree {
                        bump_cse_cond(cond, &mut counts);
                    }
                    if !attr.template.is_empty() && visited.insert(attr.template.as_str()) {
                        if let Some(list) = protocol.fragments.get(&attr.template) {
                            stack.push((&list.fragments, 0));
                        }
                    } else if !attr.raw_value && !attr.value.is_empty() {
                        bump_cse_path(&attr.value, &mut counts);
                    }
                }
                Some(Fragment::IfCond(ic)) => {
                    if let Some(cond) = &ic.condition {
                        bump_cse_cond(cond, &mut counts);
                    }
                    if visited.insert(ic.fragment_id.as_str()) {
                        if let Some(list) = protocol.fragments.get(&ic.fragment_id) {
                            stack.push((&list.fragments, 0));
                        }
                    }
                }
                Some(Fragment::ForLoop(fl)) => {
                    bump_cse_path(&fl.collection, &mut counts);
                }
                _ => {}
            }
        }
    }
    counts
        .into_iter()
        .filter_map(|(k, c)| (c >= 2).then_some(k))
        .collect()
}

fn bump_cse_path(path: &str, counts: &mut HashMap<String, usize>) {
    *counts.entry(path.to_owned()).or_insert(0) += 1;
    if let Some((first, _)) = path.split_once('.') {
        *counts.entry(first.to_owned()).or_insert(0) += 1;
    }
}

fn bump_cse_cond(root: &ConditionExpr, counts: &mut HashMap<String, usize>) {
    let mut stack = vec![root];
    while let Some(cond) = stack.pop() {
        match &cond.expr {
            Some(condition_expr::Expr::Identifier(id))
                if id.value != "true" && id.value != "false" =>
            {
                bump_cse_path(&id.value, counts);
            }
            Some(condition_expr::Expr::Predicate(pred)) => {
                bump_cse_path(&pred.left, counts);
                if let webui_protocol::PredicateOperand::Path(right) =
                    webui_protocol::PredicateOperand::classify(&pred.right)
                {
                    bump_cse_path(right, counts);
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Some(condition_expr::Expr::Compound(c)) => {
                if let Some(l) = c.left.as_deref() {
                    stack.push(l);
                }
                if let Some(r) = c.right.as_deref() {
                    stack.push(r);
                }
            }
            _ => {}
        }
    }
}

fn collect_loop_dotted_fields(protocol: &WebUIProtocol, frag_id: &str, item: &str) -> Vec<String> {
    const MAX_LOOP_HINT_SLOTS: usize = 64;
    let prefix = format!("{item}.");
    let mut fields = std::collections::BTreeSet::new();
    let mut visited = HashSet::new();
    let mut stack = vec![frag_id];
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Signal(sig)) if !(sig.raw && sig.value.starts_with("}}}webui:")) => {
                    record_dotted_field(&sig.value, &prefix, &mut fields);
                }
                Some(Fragment::Message(msg)) => {
                    for path in msg.paths() {
                        record_dotted_field(path, &prefix, &mut fields);
                    }
                }
                Some(Fragment::Attribute(attr)) => {
                    if let Some(cond) = &attr.condition_tree {
                        collect_cond_dotted_fields(cond, &prefix, &mut fields);
                    }
                    if !attr.template.is_empty() {
                        stack.push(attr.template.as_str());
                    } else if !attr.raw_value {
                        record_dotted_field(&attr.value, &prefix, &mut fields);
                    }
                }
                Some(Fragment::IfCond(ic)) => {
                    if let Some(c) = &ic.condition {
                        collect_cond_dotted_fields(c, &prefix, &mut fields);
                    }
                    stack.push(ic.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(fl)) => {
                    record_dotted_field(&fl.collection, &prefix, &mut fields);
                    if fl.item != item {
                        stack.push(fl.fragment_id.as_str());
                    }
                }
                _ => {}
            }
        }
    }
    fields.into_iter().take(MAX_LOOP_HINT_SLOTS).collect()
}

fn record_dotted_field(path: &str, prefix: &str, fields: &mut std::collections::BTreeSet<String>) {
    if let Some(rest) = path.strip_prefix(prefix) {
        if let Some(first_field) = rest.split('.').next() {
            if !first_field.is_empty() && first_field != "length" {
                fields.insert(first_field.to_owned());
            }
        }
    }
}

fn collect_cond_dotted_fields(
    root: &ConditionExpr,
    prefix: &str,
    fields: &mut std::collections::BTreeSet<String>,
) {
    let mut stack = vec![root];
    while let Some(cond) = stack.pop() {
        match &cond.expr {
            Some(condition_expr::Expr::Identifier(id)) => {
                record_dotted_field(&id.value, prefix, fields);
            }
            Some(condition_expr::Expr::Predicate(pred)) => {
                record_dotted_field(&pred.left, prefix, fields);
                if let webui_protocol::PredicateOperand::Path(right) =
                    webui_protocol::PredicateOperand::classify(&pred.right)
                {
                    record_dotted_field(right, prefix, fields);
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Some(condition_expr::Expr::Compound(c)) => {
                if let Some(l) = c.left.as_deref() {
                    stack.push(l);
                }
                if let Some(r) = c.right.as_deref() {
                    stack.push(r);
                }
            }
            None => {}
        }
    }
}

pub(crate) fn dyn_props_arg_expr(scope: &LexicalScope<'_>) -> String {
    if let Some(dp) = scope.dyn_props_param {
        return dp.to_owned();
    }
    if !scope.inline_props.is_empty() {
        let mut keys: Vec<&String> = scope.inline_props.keys().collect();
        keys.sort_unstable();
        let pairs: Vec<String> = keys
            .into_iter()
            .filter_map(|k| {
                scope
                    .inline_props
                    .get(k)
                    .map(|b| format!("({}, {})", rust_str_lit(k), b.as_prop_value_expr()))
            })
            .collect();
        return format!("&[{}]", pairs.join(", "));
    }
    if scope.props.is_empty() {
        return "&[]".to_owned();
    }
    let pairs: Vec<String> = scope
        .props
        .iter()
        .map(|p| format!("({}, props.{})", rust_str_lit(&p.prop_name), p.rust_ident))
        .collect();
    format!("&[{}]", pairs.join(", "))
}

fn emit_shared_subfragment_call(
    out: &mut String,
    indent: &str,
    slot: usize,
    scope: &LexicalScope<'_>,
) {
    let dp_expr = dyn_props_arg_expr(scope);
    if let Some(dyn_param) = scope.dyn_loops_param {
        if scope.loops.is_empty() {
            let _ = writeln!(
                out,
                "{indent}render_sub_{slot}(out, ctx, {dp_expr}, {dyn_param})?;"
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
                "{indent}let __dl_res = render_sub_{slot}(out, ctx, {dp_expr}, {dyn_param});"
            );
            let _ = writeln!(out, "{indent}{dyn_param}.truncate(__dl_saved);");
            let _ = writeln!(out, "{indent}__dl_res?;");
        }
    } else if scope.loops.is_empty() {
        let _ = writeln!(
            out,
            "{indent}render_sub_{slot}(out, ctx, {dp_expr}, &mut Vec::new())?;"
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
            "{indent}render_sub_{slot}(out, ctx, {dp_expr}, &mut __dl)?;"
        );
    }
}

fn format_message_args_expr(msg: &MessageUse, scope: &LexicalScope<'_>) -> String {
    if msg.is_static() {
        return "&[]".to_owned();
    }
    let mut out = String::from("&[");
    for (idx, arg) in msg.args.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        match &arg.value {
            MessageValue::Path(path) => out.push_str(&emit_path_expr(path, scope)),
            MessageValue::Text(_) | MessageValue::Number(_) => out.push_str("None"),
        }
    }
    out.push(']');
    out
}

pub(crate) fn emit_template_attr_fill(
    out: &mut String,
    (indent, buf_expr): (&str, &str),
    fragments: &[WebUIFragment],
    scope: &LexicalScope<'_>,
    speculative: bool,
) {
    for frag in fragments {
        match frag.fragment.as_ref() {
            Some(Fragment::Raw(raw)) => {
                let _ = writeln!(
                    out,
                    "{indent}{buf_expr}.push_str({});",
                    rust_str_lit(&raw.value)
                );
            }
            Some(Fragment::Signal(sig)) => {
                let path_expr = emit_path_expr(&sig.value, scope);
                let _ = writeln!(
                    out,
                    "{indent}if let Some(__v) = {path_expr} {{ aot::append_signal_to_string(&mut {buf_expr}, __v); }}"
                );
            }
            Some(Fragment::Message(msg)) => {
                let args_expr = format_message_args_expr(msg, scope);
                if speculative {
                    let _ = writeln!(
                        out,
                        "{indent}if !ctx.locale_pack.append_if_ready({}u32, {args_expr}, &mut {buf_expr})? {{ break 'attr aot::PropValue::Absent; }}",
                        msg.slot
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "{indent}ctx.locale_pack.append_raw({}u32, {args_expr}, &mut {buf_expr})?;",
                        msg.slot
                    );
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn estimate_template_attr_cap(fragments: &[WebUIFragment]) -> usize {
    fragments
        .iter()
        .map(|f| match f.fragment.as_ref() {
            Some(Fragment::Raw(raw)) => raw.value.len(),
            Some(Fragment::Signal(_)) | Some(Fragment::Message(_)) => 32,
            _ => 0,
        })
        .sum()
}

pub(crate) fn spaces(n: usize) -> String {
    " ".repeat(n)
}

fn is_emitted_structural_signal(structural: &str) -> bool {
    structural.starts_with("shadow_styles:")
        || matches!(structural, "head_end" | "body_start" | "body_end")
}

/// Helper to build a component's `Props_<slot><'props>` struct definition.
pub(crate) fn emit_props_struct(out: &mut String, slot: usize, fields: &[PropField]) {
    if fields.is_empty() {
        return;
    }
    let _ = writeln!(out, "#[allow(non_camel_case_types, non_snake_case)]");
    let _ = writeln!(out, "#[derive(Clone, Copy, Default)]");
    let _ = writeln!(out, "struct Props_{slot}<'props> {{");
    for field in fields {
        let _ = writeln!(out, "    {}: aot::PropValue<'props>,", field.rust_ident);
    }
    let _ = writeln!(out, "}}\n");
}
