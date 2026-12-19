// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative fragment-list Rust code emitter with static HTML + marker coalescing.

use std::collections::HashMap;
use std::fmt::Write as _;

use webui_handler::aot_runtime::codegen;
use webui_protocol::web_ui_fragment::Fragment;
use webui_protocol::{
    ComponentWorkPolicy, WebUIFragment, WebUIFragmentAttribute, WebUIFragmentFor, WebUIFragmentIf,
    WebUIProtocol,
};

use crate::analyze::{rust_str_lit, structural_signal, AnalyzedProtocol, PropField};
use crate::emit_bootstrap::{
    emit_body_end_hook, emit_body_start_hook, emit_head_end_hook, emit_shadow_styles_hook,
    BootstrapCtx,
};
use crate::emit_expr::{
    emit_condition_expr, emit_path_expr, CompiledCondition, LexicalLoopVar, LexicalScope,
};
use crate::CodegenPlugin;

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
        }
    }

    fn fresh_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn flush_lit(&mut self, indent: &str) {
        self.lit.flush(self.out, indent);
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
        enum Frame<'p> {
            List {
                frag_id: &'p str,
                fragments: &'p [WebUIFragment],
                index: usize,
                indent: usize,
                scope: Box<LexicalScope<'p>>,
                attr_groups: HashMap<usize, CallsiteAttrGroup>,
                active_group: Option<(String, usize, bool)>,
                route_group_var: Option<String>,
                route_emitted_idx: usize,
            },
            CloseBlock {
                indent: usize,
                trailing_marker: Option<&'static str>,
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

        let (root_groups, root_route_var) =
            self.prepare_list(root_id_ref, &root_list.fragments, initial_indent);

        let mut stack: Vec<Frame<'a>> = vec![Frame::List {
            frag_id: root_id_ref,
            fragments: &root_list.fragments,
            index: start_index,
            indent: initial_indent,
            scope: Box::new(initial_scope),
            attr_groups: root_groups,
            active_group: None,
            route_group_var: root_route_var,
            route_emitted_idx: 0,
        }];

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
                Frame::List {
                    frag_id: cur_frag_id,
                    fragments,
                    mut index,
                    indent,
                    scope,
                    attr_groups,
                    mut active_group,
                    route_group_var,
                    mut route_emitted_idx,
                } => {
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
                                    if is_emitted_structural_signal(structural) {
                                        self.flush_lit(&ind);
                                        self.emit_structural_signal(&ind, structural);
                                    }
                                } else {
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
                            Some(Fragment::Attribute(attr)) => {
                                if attr.attr_start {
                                    if let Some(group) = attr_groups.get(&cur_idx) {
                                        if group.has_props {
                                            self.flush_lit(&ind);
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
                                        active_group = Some((
                                            group.comp_id.clone(),
                                            group.var_id,
                                            group.has_props,
                                        ));
                                    } else {
                                        active_group = None;
                                    }
                                }
                                self.emit_attribute(&ind, attr, active_group.as_ref(), &scope);
                            }
                            Some(Fragment::Component(comp)) => {
                                self.flush_lit(&ind);
                                let group_for_comp = active_group.take();
                                let comp_slot =
                                    self.analyzed.fragment_slots.get(&comp.fragment_id).copied();
                                let Some(slot) = comp_slot else {
                                    let _ = writeln!(
                                        self.out,
                                        "{ind}return Err(aot::missing_fragment({}));",
                                        rust_str_lit(&comp.fragment_id)
                                    );
                                    continue;
                                };
                                let needs_bss_guard = !comp.streaming_style_source
                                    && self.analyzed.uses_style
                                    && self.plugin == CodegenPlugin::WebUI;
                                if needs_bss_guard {
                                    let _ = writeln!(
                                        self.out,
                                        "{ind}let __saved_bss = ctx.buffered_style_source_scope;"
                                    );
                                    let _ = writeln!(
                                        self.out,
                                        "{ind}ctx.buffered_style_source_scope = false;"
                                    );
                                }
                                let target_has_props = self
                                    .analyzed
                                    .component_props
                                    .get(&comp.fragment_id)
                                    .is_some_and(|p| !p.is_empty());
                                if target_has_props {
                                    if let Some((ref gid, var_id, true)) = group_for_comp {
                                        if gid == &comp.fragment_id {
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
                                    let _ =
                                        writeln!(self.out, "{ind}render_comp_{slot}(out, ctx)?;");
                                }
                                if needs_bss_guard {
                                    let _ = writeln!(
                                        self.out,
                                        "{ind}ctx.buffered_style_source_scope = __saved_bss;"
                                    );
                                }
                            }
                            Some(Fragment::IfCond(if_cond)) => {
                                if let Some(child) =
                                    self.emit_if_start(&ind, indent, if_cond, &scope)
                                {
                                    stack.push(Frame::List {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        scope: scope.clone(),
                                        attr_groups,
                                        active_group,
                                        route_group_var,
                                        route_emitted_idx,
                                    });
                                    stack.push(Frame::CloseBlock {
                                        indent,
                                        trailing_marker: child.close_marker,
                                    });
                                    let child_indent = indent + 4;
                                    let (child_groups, child_route_var) = self.prepare_list(
                                        child.child_id,
                                        child.fragments,
                                        child_indent,
                                    );
                                    stack.push(Frame::List {
                                        frag_id: child.child_id,
                                        fragments: child.fragments,
                                        index: 0,
                                        indent: child_indent,
                                        scope,
                                        attr_groups: child_groups,
                                        active_group: None,
                                        route_group_var: child_route_var,
                                        route_emitted_idx: 0,
                                    });
                                    pushed_child = true;
                                    break;
                                }
                            }
                            Some(Fragment::ForLoop(for_loop)) => {
                                if let Some(child) =
                                    self.emit_for_start(&ind, indent, for_loop, &scope)
                                {
                                    stack.push(Frame::List {
                                        frag_id: cur_frag_id,
                                        fragments,
                                        index,
                                        indent,
                                        scope,
                                        attr_groups,
                                        active_group,
                                        route_group_var,
                                        route_emitted_idx,
                                    });
                                    stack.push(Frame::CloseBlock {
                                        indent,
                                        trailing_marker: child.close_marker,
                                    });
                                    stack.push(Frame::CloseBlock {
                                        indent: indent + 4,
                                        trailing_marker: None,
                                    });
                                    let child_indent = indent + 8;
                                    let (child_groups, child_route_var) = self.prepare_list(
                                        child.child_id,
                                        child.fragments,
                                        child_indent,
                                    );
                                    stack.push(Frame::List {
                                        frag_id: child.child_id,
                                        fragments: child.fragments,
                                        index: 0,
                                        indent: child_indent,
                                        scope: Box::new(child.scope),
                                        attr_groups: child_groups,
                                        active_group: None,
                                        route_group_var: child_route_var,
                                        route_emitted_idx: 0,
                                    });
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

                    if !pushed_child {
                        self.flush_lit(&ind);
                    }
                }
            }
        }
    }

    fn prepare_list(
        &mut self,
        frag_id: &str,
        fragments: &[WebUIFragment],
        indent: usize,
    ) -> (HashMap<usize, CallsiteAttrGroup>, Option<String>) {
        let mut attr_groups = HashMap::new();
        let mut current_start: Option<usize> = None;
        for (idx, frag) in fragments.iter().enumerate() {
            match frag.fragment.as_ref() {
                Some(Fragment::Attribute(attr)) if attr.attr_start => {
                    current_start = Some(idx);
                }
                Some(Fragment::Component(comp)) => {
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
                "{ind}let {var_name} = {{ let __segs = aot::routes::split_path(ctx.request_path); aot::routes::select_best_static_route(ROUTE_GROUP_{g}, &ctx.route_base, &__segs) }};"
            );
            var_name
        });

        (attr_groups, route_var)
    }

    fn emit_structural_signal(&mut self, indent: &str, structural: &str) {
        let bctx = BootstrapCtx {
            protocol: self.protocol,
            analyzed: self.analyzed,
            plugin: self.plugin,
        };
        if let Some(root) = structural.strip_prefix("shadow_styles:") {
            emit_shadow_styles_hook(self.out, indent, root, bctx);
            return;
        }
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
        active_group: Option<&(String, usize, bool)>,
        scope: &LexicalScope<'_>,
    ) {
        let target_prop = self.resolve_target_prop(attr, active_group);

        // 1. Boolean attribute (`?attr="condition"`).
        if let Some(cond) = &attr.condition_tree {
            self.flush_lit(indent);
            let cond_var = format!("__bcond_{}", self.fresh_id());
            match emit_condition_expr(cond, scope) {
                CompiledCondition::PureBool(expr) | CompiledCondition::FallibleBool(expr) => {
                    let _ = writeln!(self.out, "{indent}let {cond_var}: bool = {expr};");
                }
            }
            if let Some((var_id, field_ident)) = target_prop {
                let _ = writeln!(
                    self.out,
                    "{indent}__props_{var_id}.{field_ident} = aot::PropValue::Value(aot::StateRef::bool({cond_var}));"
                );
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
                    "{indent}return Err(aot::missing_fragment({}));",
                    rust_str_lit(&attr.template)
                );
                return;
            };
            if let Some((var_id, field_ident)) = target_prop {
                self.flush_lit(indent);
                let buf_var = format!("__tbuf_{}", self.fresh_id());
                let cap = estimate_template_attr_cap(&tmpl_list.fragments);
                let _ = writeln!(
                    self.out,
                    "{indent}let mut {buf_var} = String::with_capacity({cap});"
                );
                emit_template_attr_fill(self.out, indent, &buf_var, &tmpl_list.fragments, scope);
                let prefix = format!(" {}=\"", attr.name);
                let _ = writeln!(
                    self.out,
                    "{indent}out.write_prefixed_escaped_attribute({}, &{buf_var})?;",
                    rust_str_lit(&prefix)
                );
                let _ = writeln!(
                    self.out,
                    "{indent}__props_{var_id}.{field_ident} = aot::PropValue::Value(aot::StateRef::str(&{buf_var}));"
                );
            } else {
                // Direct pre-escaped streaming: pre-escape static parts into `LiteralBuffer`
                // and stream dynamic signals via `write_signal_escaped`, eliminating `attr_scratch`
                // heap allocations and avoiding cold escape slow-paths on static `/` prefixes.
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
                            self.flush_lit(indent);
                            let path_expr = emit_path_expr(&sig.value, scope);
                            let _ = writeln!(
                                self.out,
                                "{indent}if let Some(__v) = {path_expr} {{ aot::write_signal_escaped(out, __v)?; }}"
                            );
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
            if let Some((var_id, field_ident)) = target_prop {
                self.flush_lit(indent);
                let _ = writeln!(
                    self.out,
                    "{indent}__props_{var_id}.{field_ident} = aot::PropValue::Value(aot::StateRef::str({}));",
                    rust_str_lit(&attr.value)
                );
            }
            return;
        }

        if attr.value.is_empty() {
            return;
        }

        // 4. Complex `:prop` attribute (does NOT emit HTML; forwards Value or Absent to component).
        if attr.complex {
            if let Some((var_id, field_ident)) = target_prop {
                self.flush_lit(indent);
                let path_expr = emit_path_expr(&attr.value, scope);
                let _ = writeln!(
                    self.out,
                    "{indent}__props_{var_id}.{field_ident} = match {path_expr} {{ Some(__v) => aot::PropValue::Value(__v), None => aot::PropValue::Absent }};"
                );
            }
            return;
        }

        // 5. Simple dynamic attribute (`name="{{expr}}"`).
        self.flush_lit(indent);
        let path_expr = emit_path_expr(&attr.value, scope);
        let val_var = format!("__av_{}", self.fresh_id());
        let _ = writeln!(self.out, "{indent}let {val_var} = {path_expr};");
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
        if let Some((var_id, field_ident)) = target_prop {
            let _ = writeln!(
                self.out,
                "{indent}__props_{var_id}.{field_ident} = match {val_var} {{ Some(__v) => aot::PropValue::Value(__v), None => aot::PropValue::Absent }};"
            );
        }
    }

    fn resolve_target_prop(
        &self,
        attr: &WebUIFragmentAttribute,
        active_group: Option<&(String, usize, bool)>,
    ) -> Option<(usize, &'a str)> {
        if attr.attr_skip {
            return None;
        }
        let (comp_id, var_id, has_props) = active_group?;
        if !*has_props {
            return None;
        }
        let prop_name = codegen::component_attr_prop_name(attr);
        let fields = self.analyzed.component_props.get(comp_id)?;
        let field = fields.iter().find(|f| f.prop_name == prop_name)?;
        Some((*var_id, field.rust_ident.as_str()))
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
                "{indent}return Err(aot::HandlerError::Rendering(\"If fragment missing condition\".to_owned()));"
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
                    "{inner}return Err(aot::missing_fragment({}));",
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
                "{inner}return Err(aot::missing_fragment({}));",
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
            "{indent}let {arr_var} = match {col_expr} {{ Some(__c) => match __c.as_array() {{ Some(__a) => Some(__a), None => return Err(aot::collection_not_array({col_lit})) }}, None => None }};"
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
        child_scope.loops.push(LexicalLoopVar {
            item_name: for_loop.item.clone(),
            ref_ident,
            obj_ident,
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
                    "{body_ind}return Err(aot::missing_fragment({}));",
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
                "{body_ind}return Err(aot::missing_fragment({}));",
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
        let (group_idx, node_idx) = pos;
        let Some(group) = self.analyzed.route_groups.get(group_idx) else {
            return;
        };
        let Some(route) = group.nodes.get(node_idx) else {
            return;
        };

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
        let _ = writeln!(self.out, "{indent}out.write({})?;", rust_str_lit(&open));

        let comp_lit = rust_str_lit(&route.component);
        let _ = writeln!(
            self.out,
            "{indent}if let Some((__midx, ref __rm)) = {best_var} {{ if ROUTE_GROUP_{group_idx}[__midx].component == {comp_lit} {{"
        );
        let inner = format!("{indent}    ");
        let _ = writeln!(self.out, "{inner}let __ri = ctx.route_chain_index;");
        let _ = writeln!(self.out, "{inner}ctx.route_chain_index += 1;");
        let _ = writeln!(self.out, "{inner}out.write(\" data-ri=\\\"\")?;");
        let _ = writeln!(self.out, "{inner}aot::write_usize(out, __ri)?;");
        let _ = writeln!(self.out, "{inner}out.write(\"\\\" active>\")?;");
        let _ = writeln!(
            self.out,
            "{inner}let __saved_base = std::mem::replace(&mut ctx.route_base, std::borrow::Cow::Owned(aot::routes::next_route_base(ctx.request_path, __rm.consumed_segments)));"
        );
        let _ = writeln!(
            self.out,
            "{inner}let __saved_children = std::mem::replace(&mut ctx.route_children, ROUTE_GROUP_{group_idx}[{node_idx}].children);"
        );
        if self.analyzed.uses_style && self.plugin == CodegenPlugin::WebUI {
            let _ = writeln!(
                self.out,
                "{inner}let __saved_bss = ctx.buffered_style_source_scope;"
            );
            let _ = writeln!(
                self.out,
                "{inner}ctx.buffered_style_source_scope &= {};",
                route.streaming_style_source
            );
        }

        if !route.content_fragment_id.is_empty() {
            if let Some(&cslot) = self.analyzed.fragment_slots.get(&route.content_fragment_id) {
                emit_shared_subfragment_call(self.out, &inner, cslot, scope);
            }
        }

        if !route.component.is_empty() {
            let owns_css = codegen::component_owns_css_tree(&route.component, self.protocol);
            if !owns_css && self.analyzed.has_style_closures {
                let _ = writeln!(
                    self.out,
                    "{inner}emit_style_closure_by_name(out, ctx, {comp_lit}, false, false)?;"
                );
            }
            let interaction = self.component_interaction_attr(&route.component);
            let open_tag = format!("<{}{interaction}>", route.component);
            let _ = writeln!(self.out, "{inner}out.write({})?;", rust_str_lit(&open_tag));
            if let Some(&slot) = self.analyzed.fragment_slots.get(&route.component) {
                let target_has_props = self
                    .analyzed
                    .component_props
                    .get(&route.component)
                    .is_some_and(|p| !p.is_empty());
                if target_has_props {
                    let _ = writeln!(
                        self.out,
                        "{inner}render_comp_{slot}(out, ctx, &Props_{slot}::default())?;"
                    );
                } else {
                    let _ = writeln!(self.out, "{inner}render_comp_{slot}(out, ctx)?;");
                }
            }
            let close_tag = format!("</{}>", route.component);
            let _ = writeln!(self.out, "{inner}out.write({})?;", rust_str_lit(&close_tag));
        }

        if self.analyzed.uses_style && self.plugin == CodegenPlugin::WebUI {
            let _ = writeln!(
                self.out,
                "{inner}ctx.buffered_style_source_scope = __saved_bss;"
            );
        }
        let _ = writeln!(self.out, "{inner}ctx.route_base = __saved_base;");
        let _ = writeln!(self.out, "{inner}ctx.route_children = __saved_children;");
        let _ = writeln!(
            self.out,
            "{indent}}} else {{ out.write(\" style=\\\"display:none\\\">\")?; }} }} else {{ out.write(\" style=\\\"display:none\\\">\")?; }}"
        );
        let _ = writeln!(self.out, "{indent}out.write(\"</webui-route>\")?;");
    }

    fn component_interaction_attr(&self, tag: &str) -> &'static str {
        let wp = self
            .protocol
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
}

pub(crate) fn dyn_props_arg_expr(scope: &LexicalScope<'_>) -> String {
    if let Some(dp) = scope.dyn_props_param {
        return dp.to_owned();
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

pub(crate) fn emit_template_attr_fill(
    out: &mut String,
    indent: &str,
    buf_expr: &str,
    fragments: &[WebUIFragment],
    scope: &LexicalScope<'_>,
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
            _ => {}
        }
    }
}

pub(crate) fn estimate_template_attr_cap(fragments: &[WebUIFragment]) -> usize {
    fragments
        .iter()
        .map(|f| match f.fragment.as_ref() {
            Some(Fragment::Raw(raw)) => raw.value.len(),
            Some(Fragment::Signal(_)) => 32,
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
