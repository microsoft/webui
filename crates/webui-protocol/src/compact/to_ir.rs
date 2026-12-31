// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Reconstruct a [`WebUIProtocol`] IR from a decoded [`CompactProtocol`]
//! (used by `webui inspect`, `webui-codegen-rust`, `webui-codegen-js`, and
//! round-trip tests).

use std::collections::{HashMap, HashSet};

use super::cond_bytecode::decode_cond_to_ir;
use super::{
    CompactOp, CompactProtocol, CompactVirtualConfig, FragId, ATTR_FLAG_COMPLEX,
    ATTR_FLAG_RAW_VALUE, ATTR_FLAG_SKIP, ATTR_FLAG_START, ATTR_KIND_COND, ATTR_KIND_MASK,
    ATTR_KIND_TEMPLATE, ATTR_KIND_VALUE, SIGNAL_FLAG_RAW, SIGNAL_FLAG_RAW_TEXT_CONTEXT,
    SLOT_FLAG_CONTAINS_BOUNDARY, SLOT_FLAG_MISSING,
};
use crate::ir::{
    web_ui_fragment::Fragment, ClientFragmentData, ComponentAssetStylePreload, ComponentData,
    ComponentStyleClosure, FragmentList, HydrationReadField, HydrationReadNode, HydrationReadPath,
    HydrationReadPlan, HydrationReadRepeat, HydrationReadRoot, HydrationReadScope, StyleChunk,
    VirtualRepeatConfig, WebUIProtocol, WebUiFragment, WebUiFragmentAttribute,
    WebUiFragmentBoundary, WebUiFragmentComponent, WebUiFragmentFor, WebUiFragmentIf,
    WebUiFragmentOutlet, WebUiFragmentPlugin, WebUiFragmentRaw, WebUiFragmentRoute,
    WebUiFragmentSignal,
};

impl CompactProtocol {
    /// Reconstruct a semantically equivalent [`WebUIProtocol`] IR.
    ///
    /// Named roots keep their exact authored IDs; internal unnamed slots receive
    /// unique deterministic synthetic IDs (`__f<slot>`).
    #[must_use]
    pub fn to_ir(&self) -> WebUIProtocol {
        let slot_names = assign_slot_names(self);
        let mut fragments = HashMap::with_capacity(slot_names.len());

        for (slot_idx, slot_name) in slot_names.iter().enumerate() {
            if (self.body.slot_flags(slot_idx) & SLOT_FLAG_MISSING) != 0 {
                continue;
            }
            let ops = self.body.slot_ops(slot_idx);
            let mut list = Vec::with_capacity(ops.len());
            for &op in ops {
                list.push(op_to_ir(self, op, &slot_names));
            }
            let contains_boundary =
                (self.body.slot_flags(slot_idx) & SLOT_FLAG_CONTAINS_BOUNDARY) != 0;
            fragments.insert(
                slot_name.clone(),
                FragmentList {
                    fragments: list,
                    contains_boundary,
                },
            );
        }

        let mut components = HashMap::with_capacity(self.components.len());
        for c in &self.components {
            let tag = self.str(c.tag).to_owned();
            components.insert(
                tag,
                ComponentData {
                    template: self.str(c.template).to_owned(),
                    css: self.str(c.css).to_owned(),
                    css_href: self.str(c.css_href).to_owned(),
                    hydration_keys: self
                        .component_hydration_keys(c)
                        .iter()
                        .map(|&id| self.str(id).to_owned())
                        .collect(),
                    navigation_keys: self
                        .component_navigation_keys(c)
                        .iter()
                        .map(|&id| self.str(id).to_owned())
                        .collect(),
                    hydration_mode: c.hydration_mode() as i32,
                    navigation_mode: c.navigation_mode_opt().map(|m| m as i32),
                    uses_shadow_dom: c.uses_shadow_dom(),
                    work_policy: c.work_policy() as i32,
                    ssr_only_html: c.ssr_only_html(),
                    inert_ssr_only: c.inert_ssr_only(),
                    css_strategy: c.css_strategy_override().map(|s| s as i32),
                    is_template_host: c.is_template_host(),
                    has_client_template: c.has_client_template(),
                },
            );
        }

        let mut style_closures = HashMap::with_capacity(self.style_closures.len());
        for cl in &self.style_closures {
            style_closures.insert(
                self.str(cl.root).to_owned(),
                ComponentStyleClosure {
                    component_tags: self
                        .style_closure_tags(cl)
                        .iter()
                        .map(|&id| self.str(id).to_owned())
                        .collect(),
                    style_chunks: self.style_closure_chunks(cl).to_vec(),
                },
            );
        }

        let style_chunks = self
            .style_chunks
            .iter()
            .map(|ch| {
                let s = ch.tags_start as usize;
                let e = s + ch.tags_len as usize;
                StyleChunk {
                    name: self.str(ch.name).to_owned(),
                    css: self.str(ch.css).to_owned(),
                    css_href: self.str(ch.css_href).to_owned(),
                    component_tags: self.style_chunk_tags[s..e]
                        .iter()
                        .map(|&id| self.str(id).to_owned())
                        .collect(),
                    css_strategy: ch.css_strategy.map(|s| s as i32),
                }
            })
            .collect();

        let mut client_fragments = HashMap::with_capacity(self.client_fragments.len());
        for cf in &self.client_fragments {
            client_fragments.insert(
                self.str(cf.id).to_owned(),
                ClientFragmentData {
                    owner: self.str(cf.owner).to_owned(),
                    dependencies: self
                        .client_fragment_deps(cf)
                        .iter()
                        .map(|&id| self.str(id).to_owned())
                        .collect(),
                    state_keys: self
                        .client_fragment_state_keys(cf)
                        .iter()
                        .map(|&id| self.str(id).to_owned())
                        .collect(),
                    state_mode: cf.state_mode.map(|m| m as i32),
                    entry: cf.entry,
                },
            );
        }

        let hydration_reads = hydration_reads_to_ir(self);

        let component_asset_style_preloads = self
            .asset_style_preloads
            .iter()
            .map(|p| {
                let s = p.hrefs_start as usize;
                let e = s + p.hrefs_len as usize;
                ComponentAssetStylePreload {
                    root: self.str(p.root).to_owned(),
                    style_hrefs: self.asset_style_hrefs[s..e]
                        .iter()
                        .map(|&id| self.str(id).to_owned())
                        .collect(),
                }
            })
            .collect();

        WebUIProtocol {
            fragments,
            tokens: self
                .tokens
                .iter()
                .map(|&id| self.str(id).to_owned())
                .collect(),
            components,
            css_strategy: self.css_strategy as i32,
            initial_state_strategy: self.initial_state_strategy as i32,
            module_preloads: self
                .module_preloads
                .iter()
                .map(|&id| self.str(id).to_owned())
                .collect(),
            component_render_css: self.str(self.component_render_css).to_owned(),
            style_closures,
            style_chunks,
            component_asset_style_preloads,
            build_id: self.build_id.to_string(),
            client_fragments,
            asset_base: self.asset_base.to_string(),
            hydration_reads,
        }
    }
}

fn assign_slot_names(proto: &CompactProtocol) -> Vec<String> {
    let slot_count = proto.body.slot_count();
    let mut names: Vec<Option<String>> = vec![None; slot_count];
    let mut used: HashSet<&str> = HashSet::with_capacity(proto.named_roots.len());
    for &(sid, frag) in &proto.named_roots {
        let s = proto.str(sid);
        if let Some(entry) = names.get_mut(frag.0 as usize) {
            *entry = Some(s.to_owned());
            used.insert(s);
        }
    }
    let mut out = Vec::with_capacity(slot_count);
    for (idx, name) in names.into_iter().enumerate() {
        if let Some(n) = name {
            out.push(n);
        } else {
            let mut candidate = format!("~f{idx:06}");
            let mut suffix = 0u32;
            while used.contains(candidate.as_str()) {
                suffix += 1;
                candidate = format!("~f{idx:06}_{suffix}");
            }
            out.push(candidate);
        }
    }
    out
}

fn slot_name(slot_names: &[String], id: FragId) -> String {
    if id.is_none() {
        String::new()
    } else {
        slot_names.get(id.0 as usize).cloned().unwrap_or_default()
    }
}

fn op_to_ir(proto: &CompactProtocol, op: CompactOp, slot_names: &[String]) -> WebUiFragment {
    let frag = match op {
        CompactOp::Raw(id) => Fragment::Raw(WebUiFragmentRaw {
            value: proto.str(id).to_owned(),
        }),
        CompactOp::Signal { value, flags } => Fragment::Signal(WebUiFragmentSignal {
            value: proto.str(value).to_owned(),
            raw: (flags & SIGNAL_FLAG_RAW) != 0,
            raw_text_context: (flags & SIGNAL_FLAG_RAW_TEXT_CONTEXT) != 0,
        }),
        CompactOp::Component {
            target,
            streaming_style_source,
            ..
        } => Fragment::Component(WebUiFragmentComponent {
            fragment_id: slot_name(slot_names, target),
            streaming_style_source,
        }),
        CompactOp::ForLoop(idx) => {
            let Some(&fl) = proto.body.for_loops.get(idx as usize) else {
                return WebUiFragment { fragment: None };
            };
            let virtual_config = (fl.virtual_config != u32::MAX)
                .then(|| {
                    proto
                        .body
                        .virtual_configs
                        .get(fl.virtual_config as usize)
                        .map(|vc| Box::new(vcfg_to_ir(proto, vc)))
                })
                .flatten();
            Fragment::ForLoop(Box::new(WebUiFragmentFor {
                item: proto.str(fl.item).to_owned(),
                collection: proto.str(fl.collection).to_owned(),
                fragment_id: slot_name(slot_names, fl.target),
                virtual_config,
            }))
        }
        CompactOp::IfCond { cond, target, lazy } => Fragment::IfCond(Box::new(WebUiFragmentIf {
            condition: proto
                .body
                .cond_slice(cond)
                .map(|s| decode_cond_to_ir(s, &proto.body.strings)),
            fragment_id: slot_name(slot_names, target),
            lazy,
        })),
        CompactOp::Attribute {
            name,
            operand,
            flags,
        } => {
            let mut attr = WebUiFragmentAttribute {
                name: proto.str(name).to_owned(),
                complex: (flags & ATTR_FLAG_COMPLEX) != 0,
                attr_start: (flags & ATTR_FLAG_START) != 0,
                attr_skip: (flags & ATTR_FLAG_SKIP) != 0,
                raw_value: (flags & ATTR_FLAG_RAW_VALUE) != 0,
                ..Default::default()
            };
            match flags & ATTR_KIND_MASK {
                ATTR_KIND_VALUE => attr.value = proto.str(super::StrId(operand)).to_owned(),
                ATTR_KIND_TEMPLATE => attr.template = slot_name(slot_names, FragId(operand)),
                ATTR_KIND_COND => {
                    attr.condition_tree = proto
                        .body
                        .cond_slice(super::CondId(operand))
                        .map(|s| decode_cond_to_ir(s, &proto.body.strings));
                }
                _ => {}
            }
            Fragment::Attribute(Box::new(attr))
        }
        CompactOp::AttributeExt(idx) => {
            let Some(&ext) = proto.body.attr_ext.get(idx as usize) else {
                return WebUiFragment { fragment: None };
            };
            Fragment::Attribute(Box::new(WebUiFragmentAttribute {
                name: proto.str(ext.name).to_owned(),
                value: proto.str(ext.value).to_owned(),
                template: slot_name(slot_names, ext.template),
                complex: (ext.flags & ATTR_FLAG_COMPLEX) != 0,
                attr_start: (ext.flags & ATTR_FLAG_START) != 0,
                attr_skip: (ext.flags & ATTR_FLAG_SKIP) != 0,
                raw_value: (ext.flags & ATTR_FLAG_RAW_VALUE) != 0,
                condition_tree: proto
                    .body
                    .cond_slice(ext.cond)
                    .map(|s| decode_cond_to_ir(s, &proto.body.strings)),
            }))
        }
        CompactOp::Plugin { start, len } => Fragment::Plugin(WebUiFragmentPlugin {
            data: proto.body.plugin_bytes(start, len).to_vec(),
        }),
        CompactOp::Route(idx) => Fragment::Route(Box::new(route_to_ir(proto, idx, slot_names))),
        CompactOp::Outlet {
            streaming_style_source,
        } => Fragment::Outlet(WebUiFragmentOutlet {
            streaming_style_source,
        }),
        CompactOp::Boundary { idx, .. } => {
            let Some(&b) = proto.boundaries.get(idx as usize) else {
                return WebUiFragment { fragment: None };
            };
            Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                declaration_id: b.declaration_id,
                owner_fragment_id: slot_name(slot_names, b.owner_frag),
                name: proto.str(b.name).to_owned(),
                key: (!b.key.is_empty()).then(|| proto.str(b.key).to_owned()),
                may_repeat: b.may_repeat(),
                fallback_fragment_id: slot_name(slot_names, b.fallback_frag),
                deferrable: b.deferrable(),
            }))
        }
        CompactOp::BoundaryEnd(decl_id) => Fragment::BoundaryEnd(decl_id),
        CompactOp::Message(idx) => {
            let Some(&msg) = proto.body.messages.get(idx as usize) else {
                return WebUiFragment { fragment: None };
            };
            let args = proto
                .body
                .message_args(&msg)
                .iter()
                .map(|arg| {
                    let raw_val = proto.str(arg.value).to_owned();
                    let value = match arg.kind {
                        crate::i18n::MessageArgKind::Path => {
                            crate::i18n::MessageValue::Path(raw_val)
                        }
                        crate::i18n::MessageArgKind::Text => {
                            crate::i18n::MessageValue::Text(raw_val)
                        }
                        crate::i18n::MessageArgKind::Number => {
                            crate::i18n::MessageValue::Number(raw_val)
                        }
                    };
                    crate::i18n::MessageArg {
                        name: proto.str(arg.name).to_owned(),
                        value,
                    }
                })
                .collect();
            Fragment::Message(Box::new(crate::i18n::MessageUse {
                key: proto.str(msg.key).to_owned(),
                args,
                slot: msg.slot,
            }))
        }
    };
    WebUiFragment {
        fragment: Some(frag),
    }
}

fn vcfg_to_ir(proto: &CompactProtocol, vc: &CompactVirtualConfig) -> VirtualRepeatConfig {
    VirtualRepeatConfig {
        mode: vc.mode as i32,
        row_size: vc.row_size,
        anchor: vc.anchor as i32,
        container_kind: vc.container_kind as i32,
        table_cols: vc.table_cols,
        column_size: vc.column_size,
        columns_path: proto.str(vc.columns_path).to_owned(),
        columns_literal: vc.columns_literal,
        count_path: proto.str(vc.count_path).to_owned(),
        start_path: proto.str(vc.start_path).to_owned(),
        sticky_condition: proto
            .body
            .cond_slice(vc.sticky_condition)
            .map(|s| decode_cond_to_ir(s, &proto.body.strings)),
        is_aria_grid: vc.is_aria_grid,
        row_unit: proto.str(vc.row_unit).to_owned(),
        column_unit: proto.str(vc.column_unit).to_owned(),
        ssr_window_rows: vc.ssr_window_rows,
    }
}

/// Iteratively reconstruct a nested `WebUiFragmentRoute` tree from flat `CompactRoute`s.
fn route_to_ir(
    proto: &CompactProtocol,
    root_idx: u32,
    slot_names: &[String],
) -> WebUiFragmentRoute {
    enum Task {
        Enter(u32),
        Finish { idx: u32, child_count: usize },
    }
    let mut stack = vec![Task::Enter(root_idx)];
    let mut visited = HashSet::new();
    let mut built: Vec<WebUiFragmentRoute> = Vec::new();
    while let Some(task) = stack.pop() {
        match task {
            Task::Enter(idx) => {
                let Some(&r) = proto.routes.get(idx as usize) else {
                    built.push(WebUiFragmentRoute::default());
                    continue;
                };
                if !visited.insert(idx) {
                    built.push(WebUiFragmentRoute::default());
                    continue;
                }
                let kids = proto.route_child_indices(&r);
                stack.push(Task::Finish {
                    idx,
                    child_count: kids.len(),
                });
                for &kid in kids.iter().rev() {
                    stack.push(Task::Enter(kid));
                }
            }
            Task::Finish { idx, child_count } => {
                let Some(&r) = proto.routes.get(idx as usize) else {
                    continue;
                };
                let split_at = built.len().saturating_sub(child_count);
                let children = built.split_off(split_at);
                built.push(WebUiFragmentRoute {
                    path: proto.str(r.path).to_owned(),
                    fragment_id: slot_name(slot_names, r.target_frag),
                    exact: r.exact(),
                    children,
                    allowed_query: proto.str(r.allowed_query).to_owned(),
                    keep_alive: r.keep_alive(),
                    cache_tags: proto
                        .route_cache_tags(&r)
                        .iter()
                        .map(|&id| proto.str(id).to_owned())
                        .collect(),
                    invalidates: proto
                        .route_invalidates(&r)
                        .iter()
                        .map(|&id| proto.str(id).to_owned())
                        .collect(),
                    pending_component: proto.str(r.pending_component).to_owned(),
                    error_component: proto.str(r.error_component).to_owned(),
                    content_fragment_id: slot_name(slot_names, r.content_frag),
                    streaming_style_source: r.streaming_style_source(),
                });
            }
        }
    }
    built.pop().unwrap_or_default()
}

fn hydration_reads_to_ir(proto: &CompactProtocol) -> HashMap<String, HydrationReadPlan> {
    let hr = &proto.hydration_reads;
    let mut out = HashMap::with_capacity(hr.plans.len());
    for p in &hr.plans {
        let Some(comp) = proto.component(p.owner) else {
            continue;
        };
        let rs = p.roots_start as usize;
        let re = rs + p.roots_len as usize;
        let roots = hr.roots[rs..re]
            .iter()
            .map(|r| HydrationReadRoot {
                key: proto.str(r.key).to_owned(),
                node: r.node,
                reaches_event: r.reaches_event,
            })
            .collect();

        let ns = p.nodes_start as usize;
        let ne = ns + p.nodes_len as usize;
        let nodes = hr.nodes[ns..ne]
            .iter()
            .map(|n| {
                let vs = n.vals_start as usize;
                let ve = vs + n.vals_len as usize;
                let values = hr.paths[vs..ve]
                    .iter()
                    .map(|vp| {
                        let fs = vp.fields_start as usize;
                        let fe = fs + vp.fields_len as usize;
                        HydrationReadPath {
                            path: hr.fields[fs..fe]
                                .iter()
                                .map(|f| HydrationReadField {
                                    key: proto.str(f.key).to_owned(),
                                    array_index: f.array_index_opt(),
                                })
                                .collect(),
                            truthy: vp.truthy,
                        }
                    })
                    .collect();

                let rps = n.reps_start as usize;
                let rpe = rps + n.reps_len as usize;
                let repeats = hr.repeats[rps..rpe]
                    .iter()
                    .map(|rp| {
                        let fs = rp.fields_start as usize;
                        let fe = fs + rp.fields_len as usize;
                        HydrationReadRepeat {
                            collection: hr.fields[fs..fe]
                                .iter()
                                .map(|f| HydrationReadField {
                                    key: proto.str(f.key).to_owned(),
                                    array_index: f.array_index_opt(),
                                })
                                .collect(),
                            item: rp.item,
                        }
                    })
                    .collect();

                let scs = n.scopes_start as usize;
                let sce = scs + n.scopes_len as usize;
                let scopes = hr.scopes[scs..sce]
                    .iter()
                    .map(|sc| HydrationReadScope {
                        node: sc.node,
                        lazy_fragment: proto.str(sc.lazy_fragment).to_owned(),
                    })
                    .collect();

                HydrationReadNode {
                    values,
                    repeats,
                    scopes,
                    reads_event: n.reads_event,
                }
            })
            .collect();

        out.insert(
            proto.str(comp.tag).to_owned(),
            HydrationReadPlan {
                roots,
                nodes,
                has_lazy_edges: p.has_lazy_edges,
            },
        );
    }
    out
}
