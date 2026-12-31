// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Route-scoped continuation state key and event-read collector.

use std::collections::HashSet;

use webui_protocol::compact::cond_bytecode::{
    COND_OP_AND_SKIP, COND_OP_ERR_INVALID, COND_OP_ERR_MIXED, COND_OP_ERR_TOO_MANY, COND_OP_IDENT,
    COND_OP_LIT_FALSE, COND_OP_LIT_TRUE, COND_OP_NOT, COND_OP_OR_SKIP, COND_OP_PRED_GT,
    COND_OP_PRED_LE,
};
use webui_protocol::compact::{
    CompactRoute, ATTR_FLAG_RAW_VALUE, ATTR_KIND_COND, ATTR_KIND_MASK, ATTR_KIND_TEMPLATE,
    ATTR_KIND_VALUE, SLOT_FLAG_HAS_ROUTES,
};
use webui_protocol::{
    CompactOp, CompactProtocol, CondId, FragId, InitialStateStrategy, PredicateOperand,
    StateProjectionMode, StrId,
};

use super::signature::PathSegmentsBuf;
use super::{route_descends_into_routes, ContinuationStatePlan};
use crate::route_handler::Protocol;
use crate::route_matcher::{self, CompiledRouteIndex};
use crate::route_renderer;
use crate::streaming::session::MAX_CONTINUATION_DEPTH;
use crate::{structural_signal_value, HandlerError, Result, STATE_INJECT_KEY};

/// Compact stack-inline lexical `<for>` loop-item scope.
///
/// Inside `<for item="row">`, bare references to `row` always resolve from the
/// active loop binding and never read top-level `state["row"]`. Dotted paths
/// (`row.title`) can still fall back to `state` when a property is absent on
/// `row`, so only bare loop-item identifiers are skipped.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct LoopScope<'a> {
    inline: [&'a str; 4],
    len: usize,
    overflow: Vec<&'a str>,
}

impl<'a> LoopScope<'a> {
    const fn empty() -> Self {
        Self {
            inline: [""; 4],
            len: 0,
            overflow: Vec::new(),
        }
    }

    fn contains(&self, name: &str) -> bool {
        if self.overflow.is_empty() {
            self.inline[..self.len].contains(&name)
        } else {
            self.overflow.contains(&name)
        }
    }

    fn as_slice(&self) -> &[&'a str] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }

    fn is_subset_of(&self, other: &Self) -> bool {
        self.as_slice().iter().all(|name| other.contains(name))
    }

    fn intersect(&self, other: &Self) -> Self {
        let mut out = Self::empty();
        for &name in self.as_slice() {
            if other.contains(name) {
                out = out.with_item(name);
            }
        }
        out
    }

    fn with_item(&self, item: &'a str) -> Self {
        if item.is_empty() || self.contains(item) {
            return self.clone();
        }
        let mut next = self.clone();
        if next.overflow.is_empty() && next.len < next.inline.len() {
            next.inline[next.len] = item;
            next.len += 1;
            return next;
        }
        if next.overflow.is_empty() {
            next.overflow.reserve(next.inline.len() * 2);
            next.overflow.extend_from_slice(&next.inline[..next.len]);
        }
        next.overflow.push(item);
        next
    }
}

enum WalkItem<'a> {
    /// Fragment that may execute on the server during SSR/streaming.
    ServerFragment {
        slot: FragId,
        base_segments: usize,
        route_depth: usize,
        loop_scope: LoopScope<'a>,
    },
    /// Client-only component (route `pending_component` / `error_component` or
    /// its transitive component dependencies): never server-rendered, so only
    /// hydration keys and `hydration_reads` are retained.
    ClientOnlyComponent(&'a str),
    /// Internal non-component sub-fragment (`<if>`, `<for>`, attribute
    /// template) inside a client-only component, walked solely to discover
    /// nested child components.
    ClientOnlyFragment(FragId),
}

pub(super) struct RouteWalkContext<'a, 'req> {
    pub(super) route_index: &'req CompiledRouteIndex,
    pub(super) reachability: Option<(&'req Protocol, &'req [u8])>,
    #[cfg(feature = "shards")]
    pub(super) resident: Option<&'a crate::shards::store::ResidentSnapshot>,
    #[cfg(not(feature = "shards"))]
    pub(super) _marker: std::marker::PhantomData<&'a ()>,
}

const MAX_SCOPE_REFINEMENTS: u8 = 8;

struct VisitedLoopScope<'a> {
    scope: LoopScope<'a>,
    refinements: u8,
}

struct KeyCollector<'a, 'req> {
    protocol: &'a CompactProtocol,
    entry_missing: Option<&'a str>,
    request_segments: Option<PathSegmentsBuf<'req>>,
    routes: RouteWalkContext<'a, 'req>,
    limit: usize,
    keys: HashSet<String>,
    pending: Vec<WalkItem<'a>>,
    visited_server: Vec<((FragId, usize), VisitedLoopScope<'a>)>,
    visited_client_components: HashSet<&'a str>,
    visited_client_fragments: HashSet<FragId>,
    visited_hydration_roots: HashSet<&'a str>,
    has_route_host: bool,
    requires_full_state: bool,
    key_limit_exceeded: bool,
}

impl<'a, 'req> KeyCollector<'a, 'req> {
    fn new(
        protocol: &'a CompactProtocol,
        entry_id: &'a str,
        request_path: Option<&'req str>,
        routes: RouteWalkContext<'a, 'req>,
        limit: usize,
    ) -> Self {
        let requires_full_state =
            protocol.initial_state_strategy != InitialStateStrategy::Components;
        let mut keys = HashSet::new();
        if !requires_full_state {
            keys.insert(STATE_INJECT_KEY.to_string());
        }
        #[cfg(feature = "shards")]
        let entry_slot = if let Some(res) = routes.resident {
            res.directory.slot(entry_id).map(FragId)
        } else {
            protocol.named_root(entry_id)
        };
        #[cfg(not(feature = "shards"))]
        let entry_slot = protocol.named_root(entry_id);
        let (pending, entry_missing) = match entry_slot {
            Some(slot) => (
                vec![WalkItem::ServerFragment {
                    slot,
                    base_segments: 0,
                    route_depth: 0,
                    loop_scope: LoopScope::empty(),
                }],
                None,
            ),
            None => (Vec::new(), Some(entry_id)),
        };
        Self {
            protocol,
            entry_missing,
            request_segments: request_path.map(PathSegmentsBuf::split),
            routes,
            limit,
            keys,
            pending,
            visited_server: Vec::new(),
            visited_client_components: HashSet::new(),
            visited_client_fragments: HashSet::new(),
            visited_hydration_roots: HashSet::new(),
            has_route_host: false,
            requires_full_state,
            key_limit_exceeded: false,
        }
    }

    fn canonical_child_base(&self, route: &CompactRoute, raw_base: usize) -> usize {
        if let Some((_, bits)) = self.routes.reachability {
            if !route_descends_into_routes(route, bits) {
                return 0;
            }
        }
        raw_base
    }

    #[inline]
    fn note_key_budget(&mut self) {
        if !self.requires_full_state && self.keys.len() > self.limit {
            self.key_limit_exceeded = true;
            self.keys.clear();
        }
    }

    fn insert_path_key(&mut self, path: &str, scope: &LoopScope<'a>) {
        if self.requires_full_state || self.key_limit_exceeded {
            return;
        }
        let Some(first) = path.split('.').next() else {
            return;
        };
        if first.is_empty() {
            return;
        }
        if first.len() == path.len() && scope.contains(first) {
            return;
        }
        self.keys.insert(first.to_owned());
        self.note_key_budget();
    }

    fn collect_condition_keys(
        &mut self,
        body: &'a webui_protocol::CompactBodyBlock,
        cond: CondId,
        scope: &LoopScope<'a>,
    ) {
        if self.requires_full_state || self.key_limit_exceeded || cond.is_none() {
            return;
        }
        let Some(tape) = body.cond_slice(cond) else {
            return;
        };
        let mut pc = 0usize;
        while pc < tape.len() {
            let op = tape[pc];
            pc += 1;
            match op {
                COND_OP_LIT_TRUE | COND_OP_LIT_FALSE | COND_OP_NOT | COND_OP_ERR_MIXED
                | COND_OP_ERR_INVALID => {}
                COND_OP_ERR_TOO_MANY | COND_OP_AND_SKIP | COND_OP_OR_SKIP => {
                    let _ = read_cond_varint_u32(tape, &mut pc);
                }
                COND_OP_IDENT => {
                    let id = StrId(read_cond_varint_u32(tape, &mut pc));
                    let path = body.str(id);
                    if !matches!(path, "true" | "false") {
                        self.insert_path_key(path, scope);
                    }
                }
                COND_OP_PRED_GT..=COND_OP_PRED_LE => {
                    let left = StrId(read_cond_varint_u32(tape, &mut pc));
                    let right = StrId(read_cond_varint_u32(tape, &mut pc));
                    self.insert_path_key(body.str(left), scope);
                    if let PredicateOperand::Path(path) =
                        PredicateOperand::classify(body.str(right))
                    {
                        self.insert_path_key(path, scope);
                    }
                }
                _ => break,
            }
        }
    }

    fn collect_component_hydration_keys(&mut self, component: &'a str) {
        self.visited_hydration_roots.insert(component);
        if self.requires_full_state {
            return;
        }
        let Some(data) = self.protocol.component_by_tag(component) else {
            self.requires_full_state = true;
            self.keys.clear();
            return;
        };
        let mode = data.hydration_mode();
        let hkeys = self.protocol.component_hydration_keys(data);
        if mode == StateProjectionMode::All {
            self.requires_full_state = true;
            self.keys.clear();
        } else if (mode == StateProjectionMode::Keys
            || (mode == StateProjectionMode::None && !hkeys.is_empty()))
            && !self.key_limit_exceeded
        {
            for &key_id in hkeys {
                self.keys.insert(self.protocol.str(key_id).to_owned());
                if self.keys.len() > self.limit {
                    self.key_limit_exceeded = true;
                    self.keys.clear();
                    break;
                }
            }
        }
    }

    fn visit_server_fragment(
        &mut self,
        slot: FragId,
        pos: (usize, usize),
        loop_scope: LoopScope<'a>,
    ) -> Result<()> {
        let (base_segments, route_depth) = pos;
        let visit_key = (slot, base_segments);
        let effective_scope = match self
            .visited_server
            .binary_search_by(|(key, _)| key.cmp(&visit_key))
        {
            Err(pos) => {
                self.visited_server.insert(
                    pos,
                    (
                        visit_key,
                        VisitedLoopScope {
                            scope: loop_scope.clone(),
                            refinements: 0,
                        },
                    ),
                );
                loop_scope
            }
            Ok(pos) if self.visited_server[pos].1.scope.is_subset_of(&loop_scope) => return Ok(()),
            Ok(pos) => {
                let entry = &mut self.visited_server[pos].1;
                let next_scope = if entry.refinements < MAX_SCOPE_REFINEMENTS {
                    entry.refinements += 1;
                    entry.scope.intersect(&loop_scope)
                } else {
                    LoopScope::empty()
                };
                entry.scope = next_scope.clone();
                next_scope
            }
        };
        #[cfg(feature = "shards")]
        let slot_name = crate::resolve_slot_name(self.protocol, self.routes.resident, slot);
        #[cfg(not(feature = "shards"))]
        let slot_name = crate::resolve_slot_name(self.protocol, slot);
        if let Some(name) = slot_name {
            self.visited_hydration_roots.insert(name);
        }
        #[cfg(feature = "shards")]
        let resolved = crate::resolve_slot_body(self.protocol, self.routes.resident, slot)?;
        #[cfg(not(feature = "shards"))]
        let resolved = crate::resolve_slot_body(self.protocol, slot)?;
        let Some((body, local_slot)) = resolved else {
            return Err(HandlerError::MissingFragment(
                slot_name.map_or_else(|| format!("slot:{}", slot.0), str::to_owned),
            ));
        };
        let ops = body.slot_ops(local_slot);
        let has_route = (body.slot_flags(local_slot) & SLOT_FLAG_HAS_ROUTES) != 0;
        let best_route = if has_route {
            self.request_segments.as_ref().and_then(|segments| {
                route_renderer::find_best_route_shape_with_segments(
                    self.protocol,
                    ops,
                    segments.as_slice(),
                    base_segments,
                    self.routes.route_index,
                )
            })
        } else {
            None
        };

        for (frag_idx, &op) in ops.iter().enumerate() {
            let selected_route = best_route
                .filter(|(best_idx, _)| *best_idx == frag_idx)
                .map(|(_, shape)| shape);
            self.visit_op(
                (body, op),
                (base_segments, route_depth),
                &effective_scope,
                selected_route,
            );
        }
        Ok(())
    }

    fn visit_op(
        &mut self,
        source: (&'a webui_protocol::CompactBodyBlock, CompactOp),
        pos: (usize, usize),
        scope: &LoopScope<'a>,
        selected_route: Option<route_matcher::RouteMatchShape>,
    ) {
        let (body, op) = source;
        let (base_segments, route_depth) = pos;
        match op {
            CompactOp::Signal { value, flags } => {
                let s = body.str(value);
                if structural_signal_value(s, flags).is_none() {
                    self.insert_path_key(s, scope);
                }
            }
            CompactOp::Message(msg_idx) => {
                if let Some(message) = body.messages.get(msg_idx as usize) {
                    for arg in body.message_args(message) {
                        if arg.kind == webui_protocol::i18n::MessageArgKind::Path {
                            self.insert_path_key(body.str(arg.value), scope);
                        }
                    }
                }
            }
            CompactOp::Component { target, .. } => {
                self.pending.push(WalkItem::ServerFragment {
                    slot: target,
                    base_segments,
                    route_depth,
                    loop_scope: LoopScope::empty(),
                });
                #[cfg(feature = "shards")]
                let tag = crate::resolve_slot_name(self.protocol, self.routes.resident, target);
                #[cfg(not(feature = "shards"))]
                let tag = crate::resolve_slot_name(self.protocol, target);
                if let Some(tag) = tag {
                    self.collect_component_hydration_keys(tag);
                }
            }
            CompactOp::ForLoop(idx) => {
                let fl = body.for_loops[idx as usize];
                self.insert_path_key(body.str(fl.collection), scope);
                let child_scope = scope.with_item(body.str(fl.item));
                if fl.virtual_config != u32::MAX {
                    let vcfg = &body.virtual_configs[fl.virtual_config as usize];
                    if !vcfg.count_path.is_empty() {
                        self.insert_path_key(body.str(vcfg.count_path), scope);
                    }
                    if !vcfg.start_path.is_empty() {
                        self.insert_path_key(body.str(vcfg.start_path), scope);
                    }
                    if !vcfg.columns_path.is_empty() {
                        self.insert_path_key(body.str(vcfg.columns_path), scope);
                    }
                    self.collect_condition_keys(body, vcfg.sticky_condition, &child_scope);
                }
                self.pending.push(WalkItem::ServerFragment {
                    slot: fl.target,
                    base_segments,
                    route_depth,
                    loop_scope: child_scope,
                });
            }
            CompactOp::IfCond { cond, target, lazy } => {
                self.collect_condition_keys(body, cond, scope);
                #[cfg(feature = "shards")]
                if lazy {
                    if let Some(res) = self.routes.resident {
                        if res.resolve_slot(self.protocol, target).is_err() {
                            if let Some(target_name) = res.slot_name(target) {
                                if let Some(cf) = self.protocol.client_fragment(target_name) {
                                    match cf.state_mode {
                                        Some(StateProjectionMode::All) => {
                                            self.requires_full_state = true;
                                        }
                                        Some(StateProjectionMode::Keys) => {
                                            for &k in self.protocol.client_fragment_state_keys(cf) {
                                                self.insert_path_key(
                                                    self.protocol.str(k),
                                                    &LoopScope::empty(),
                                                );
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            return;
                        }
                    }
                }
                let _ = lazy;
                self.pending.push(WalkItem::ServerFragment {
                    slot: target,
                    base_segments,
                    route_depth,
                    loop_scope: scope.clone(),
                });
            }
            CompactOp::Attribute { operand, flags, .. } => match flags & ATTR_KIND_MASK {
                ATTR_KIND_VALUE if (flags & ATTR_FLAG_RAW_VALUE) == 0 => {
                    self.insert_path_key(body.str(StrId(operand)), scope);
                }
                ATTR_KIND_COND => self.collect_condition_keys(body, CondId(operand), scope),
                ATTR_KIND_TEMPLATE => {
                    self.pending.push(WalkItem::ServerFragment {
                        slot: FragId(operand),
                        base_segments,
                        route_depth,
                        loop_scope: scope.clone(),
                    });
                }
                _ => {}
            },
            CompactOp::AttributeExt(idx) => {
                let ext = body.attr_ext[idx as usize];
                if (ext.flags & ATTR_FLAG_RAW_VALUE) == 0 && !ext.value.is_empty() {
                    self.insert_path_key(body.str(ext.value), scope);
                }
                self.collect_condition_keys(body, ext.cond, scope);
                if !ext.template.is_none() {
                    self.pending.push(WalkItem::ServerFragment {
                        slot: ext.template,
                        base_segments,
                        route_depth,
                        loop_scope: scope.clone(),
                    });
                }
            }
            CompactOp::Boundary { idx, .. } => {
                let boundary = self.protocol.boundaries[idx as usize];
                if !boundary.key.is_empty() {
                    self.insert_path_key(boundary_key_path(self.protocol.str(boundary.key)), scope);
                }
                if !boundary.fallback_frag.is_none() {
                    self.pending.push(WalkItem::ServerFragment {
                        slot: boundary.fallback_frag,
                        base_segments,
                        route_depth,
                        loop_scope: scope.clone(),
                    });
                }
            }
            CompactOp::Route(route_idx) => {
                if let Some(route) = self.protocol.routes.get(route_idx as usize) {
                    self.visit_route_fragment(route, route_depth, scope, selected_route);
                }
            }
            _ => {}
        }
    }

    fn visit_route_fragment(
        &mut self,
        route: &'a CompactRoute,
        route_depth: usize,
        scope: &LoopScope<'a>,
        selected_route: Option<route_matcher::RouteMatchShape>,
    ) {
        if self.request_segments.is_none() {
            self.enqueue_static_route_targets(route);
            return;
        }
        let Some(route_match) = selected_route else {
            return;
        };
        let next_depth = route_depth + 1;
        if next_depth > MAX_CONTINUATION_DEPTH {
            self.requires_full_state = true;
            self.keys.clear();
            return;
        }
        let child_base = self.canonical_child_base(route, route_match.consumed_segments);
        self.enqueue_matched_route_targets(route, (child_base, next_depth), scope);
        self.enqueue_route_boundary_components(route);
        self.walk_matched_route_children(
            self.protocol.route_child_indices(route),
            (child_base, next_depth),
        );
    }

    fn enqueue_static_route_targets(&mut self, root: &'a CompactRoute) {
        let mut remaining = vec![root];
        while let Some(current) = remaining.pop() {
            if !current.target_frag.is_none() {
                self.has_route_host = true;
            }
            for target_slot in [current.content_frag, current.target_frag] {
                if !target_slot.is_none() {
                    self.pending.push(WalkItem::ServerFragment {
                        slot: target_slot,
                        base_segments: 0,
                        route_depth: 0,
                        loop_scope: LoopScope::empty(),
                    });
                }
            }
            for boundary_sid in [current.pending_component, current.error_component] {
                if !boundary_sid.is_empty() {
                    self.pending.push(WalkItem::ClientOnlyComponent(
                        self.protocol.str(boundary_sid),
                    ));
                }
            }
            for &kid in self.protocol.route_child_indices(current) {
                if let Some(child) = self.protocol.routes.get(kid as usize) {
                    remaining.push(child);
                }
            }
        }
    }

    fn enqueue_matched_route_targets(
        &mut self,
        route: &'a CompactRoute,
        child_pos: (usize, usize),
        scope: &LoopScope<'a>,
    ) {
        let (child_base, child_depth) = child_pos;
        if !route.content_frag.is_none() {
            self.pending.push(WalkItem::ServerFragment {
                slot: route.content_frag,
                base_segments: child_base,
                route_depth: child_depth,
                loop_scope: scope.clone(),
            });
        }
        if !route.target_frag.is_none() {
            self.has_route_host = true;
            self.pending.push(WalkItem::ServerFragment {
                slot: route.target_frag,
                base_segments: child_base,
                route_depth: child_depth,
                loop_scope: LoopScope::empty(),
            });
            if !route.target_name.is_empty() {
                self.collect_component_hydration_keys(self.protocol.str(route.target_name));
            }
        }
    }

    fn enqueue_route_boundary_components(&mut self, root: &'a CompactRoute) {
        let mut remaining = vec![root];
        while let Some(current) = remaining.pop() {
            for sid in [current.pending_component, current.error_component] {
                if !sid.is_empty() {
                    self.pending
                        .push(WalkItem::ClientOnlyComponent(self.protocol.str(sid)));
                }
            }
            for &kid in self.protocol.route_child_indices(current) {
                if let Some(child) = self.protocol.routes.get(kid as usize) {
                    remaining.push(child);
                }
            }
        }
    }

    fn walk_matched_route_children(&mut self, mut current: &'a [u32], pos: (usize, usize)) {
        let (mut base_segments, mut route_depth) = pos;
        while !current.is_empty() {
            let matched_child = self.request_segments.as_ref().and_then(|segments| {
                route_renderer::select_best_child_route_shape_with_segments(
                    self.protocol,
                    current,
                    segments.as_slice(),
                    base_segments,
                    self.routes.route_index,
                )
            });
            let Some((idx, route_match)) = matched_child else {
                break;
            };
            let Some(&route_idx) = current.get(idx) else {
                break;
            };
            let Some(matched) = self.protocol.routes.get(route_idx as usize) else {
                break;
            };
            route_depth += 1;
            if route_depth > MAX_CONTINUATION_DEPTH {
                self.requires_full_state = true;
                self.keys.clear();
                return;
            }
            let raw_next = if route_match.consumed_segments > 0 {
                route_match.consumed_segments
            } else {
                base_segments
            };
            let next_base = self.canonical_child_base(matched, raw_next);
            let empty_scope = LoopScope::empty();
            self.enqueue_matched_route_targets(matched, (next_base, route_depth), &empty_scope);
            current = self.protocol.route_child_indices(matched);
            base_segments = next_base;
        }
    }

    fn visit_client_only_component(&mut self, id: &'a str) -> Result<()> {
        if !self.visited_client_components.insert(id) {
            return Ok(());
        }
        #[cfg(feature = "shards")]
        let slot = if let Some(res) = self.routes.resident {
            res.directory.slot(id).map(FragId)
        } else {
            self.protocol.named_root(id)
        };
        #[cfg(not(feature = "shards"))]
        let slot = self.protocol.named_root(id);
        let cf = self.protocol.client_fragment(id);
        if slot.is_none() && self.protocol.component_by_tag(id).is_none() && cf.is_none() {
            return Err(HandlerError::MissingFragment(id.to_string()));
        }
        self.collect_component_hydration_keys(id);
        if let Some(fragment) = cf {
            for &dep_id in self.protocol.client_fragment_deps(fragment) {
                self.pending
                    .push(WalkItem::ClientOnlyComponent(self.protocol.str(dep_id)));
            }
        }
        if let Some(slot) = slot {
            self.visit_client_only_fragment(slot);
        }
        Ok(())
    }

    fn visit_client_only_fragment(&mut self, slot: FragId) {
        if !self.visited_client_fragments.insert(slot) {
            return;
        }
        #[cfg(feature = "shards")]
        let resolved = crate::resolve_slot_body(self.protocol, self.routes.resident, slot)
            .ok()
            .flatten();
        #[cfg(not(feature = "shards"))]
        let resolved = crate::resolve_slot_body(self.protocol, slot).ok().flatten();
        let Some((body, local_slot)) = resolved else {
            return;
        };
        for &op in body.slot_ops(local_slot) {
            match op {
                CompactOp::Component { target, .. } => {
                    #[cfg(feature = "shards")]
                    let name =
                        crate::resolve_slot_name(self.protocol, self.routes.resident, target);
                    #[cfg(not(feature = "shards"))]
                    let name = crate::resolve_slot_name(self.protocol, target);
                    if let Some(name) = name {
                        self.pending.push(WalkItem::ClientOnlyComponent(name));
                    }
                }
                CompactOp::ForLoop(idx) => {
                    let fl = body.for_loops[idx as usize];
                    self.pending.push(WalkItem::ClientOnlyFragment(fl.target));
                }
                CompactOp::IfCond { target, .. } => {
                    self.pending.push(WalkItem::ClientOnlyFragment(target));
                }
                CompactOp::Attribute { operand, flags, .. }
                    if (flags & ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
                {
                    self.pending
                        .push(WalkItem::ClientOnlyFragment(FragId(operand)));
                }
                CompactOp::AttributeExt(idx) => {
                    let ext = body.attr_ext[idx as usize];
                    if !ext.template.is_none() {
                        self.pending
                            .push(WalkItem::ClientOnlyFragment(ext.template));
                    }
                }
                CompactOp::Route(route_idx) => {
                    if let Some(route) = self.protocol.routes.get(route_idx as usize) {
                        self.enqueue_client_only_route(route);
                    }
                }
                _ => {}
            }
        }
    }

    fn enqueue_client_only_route(&mut self, root: &'a CompactRoute) {
        let mut remaining = vec![root];
        while let Some(current) = remaining.pop() {
            if !current.content_frag.is_none() {
                self.pending
                    .push(WalkItem::ClientOnlyFragment(current.content_frag));
            }
            for sid in [
                current.target_name,
                current.pending_component,
                current.error_component,
            ] {
                if !sid.is_empty() {
                    self.pending
                        .push(WalkItem::ClientOnlyComponent(self.protocol.str(sid)));
                }
            }
            for &kid in self.protocol.route_child_indices(current) {
                if let Some(child) = self.protocol.routes.get(kid as usize) {
                    remaining.push(child);
                }
            }
        }
    }

    fn finish(mut self) -> Result<ContinuationStatePlan> {
        if let Some(missing) = self.entry_missing {
            return Err(HandlerError::MissingFragment(missing.to_string()));
        }
        while let Some(item) = self.pending.pop() {
            match item {
                WalkItem::ServerFragment {
                    slot,
                    base_segments,
                    route_depth,
                    loop_scope,
                } => self.visit_server_fragment(slot, (base_segments, route_depth), loop_scope)?,
                WalkItem::ClientOnlyComponent(id) => self.visit_client_only_component(id)?,
                WalkItem::ClientOnlyFragment(slot) => self.visit_client_only_fragment(slot),
            }
        }

        if self.requires_full_state {
            return Ok(ContinuationStatePlan {
                keys: Box::default(),
                events: Box::default(),
                has_route_host: self.has_route_host,
                requires_full_state: true,
            });
        }

        if self.key_limit_exceeded || self.keys.len() > self.limit {
            return Err(state_key_limit_error(self.limit));
        }

        let mut keys: Vec<Box<str>> = self.keys.into_iter().map(String::into_boxed_str).collect();
        crate::small_sort::sort(&mut keys);
        let mut events = Box::default();
        if !self.protocol.hydration_reads.plans.is_empty() {
            let whole = keys.iter().map(Box::as_ref).collect::<Vec<_>>();
            let limit = self.limit;
            if let Some(reads) = crate::hydration_reads::select_checked(
                self.protocol,
                self.visited_hydration_roots.iter().copied(),
                crate::KeyView::Borrowed(&whole),
                true,
                |count| {
                    if count > limit.saturating_sub(keys.len()) {
                        Err(state_key_limit_error(limit))
                    } else {
                        Ok(())
                    }
                },
            )? {
                events = reads.into_frozen()?;
            }
        }
        Ok(ContinuationStatePlan {
            keys: keys.into_boxed_slice(),
            events,
            has_route_host: self.has_route_host,
            requires_full_state: false,
        })
    }
}

fn read_cond_varint_u32(tape: &[u8], pc: &mut usize) -> u32 {
    let mut result = 0u32;
    let mut shift = 0u32;
    while let Some(&b) = tape.get(*pc) {
        *pc += 1;
        result |= u32::from(b & 0x7f) << shift;
        if b < 0x80 || shift >= 28 {
            break;
        }
        shift += 7;
    }
    result
}

/// Build the bounded frozen continuation surface for `entry_id`, scoped to the
/// matched route chain when `request_path` is provided.
pub(super) fn collect_state_keys_for_request(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: Option<&str>,
    route_index: &CompiledRouteIndex,
    limit: usize,
) -> Result<ContinuationStatePlan> {
    collect_state_keys_with_context(
        protocol,
        entry_id,
        request_path,
        RouteWalkContext {
            route_index,
            reachability: None,
            #[cfg(feature = "shards")]
            resident: None,
            #[cfg(not(feature = "shards"))]
            _marker: std::marker::PhantomData,
        },
        limit,
    )
}

pub(super) fn collect_state_keys_with_context<'a>(
    protocol: &'a CompactProtocol,
    entry_id: &'a str,
    request_path: Option<&str>,
    routes: RouteWalkContext<'a, '_>,
    limit: usize,
) -> Result<ContinuationStatePlan> {
    KeyCollector::new(protocol, entry_id, request_path, routes, limit).finish()
}

#[inline]
pub(crate) fn boundary_key_path(raw: &str) -> &str {
    let trimmed = raw.trim_ascii();
    trimmed
        .strip_prefix("{{")
        .and_then(|value| value.strip_suffix("}}"))
        .map_or(trimmed, str::trim_ascii)
}

#[cold]
#[inline(never)]
fn state_key_limit_error(limit: usize) -> HandlerError {
    HandlerError::StreamingBoundary(Box::new(crate::StreamingBoundaryError {
        signal: "state snapshot".to_string(),
        reason: format!(
            "continuation state projection exceeds {limit} top-level keys; split the route or entry, or tighten component hydration projections"
        ),
    }))
}
