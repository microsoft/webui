// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Route-scoped continuation state key and event-read collector.

use std::collections::HashSet;

use webui_protocol::{
    condition_expr, web_ui_fragment::Fragment, ConditionExpr, InitialStateStrategy,
    PredicateOperand, StateProjectionMode, WebUIFragment, WebUIProtocol, WebUiFragmentRoute,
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
        id: &'a str,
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
    ClientOnlyFragment(&'a str),
}

pub(super) struct RouteWalkContext<'a, 'req> {
    pub(super) route_index: &'req CompiledRouteIndex,
    pub(super) reachability: Option<(&'req Protocol, &'req [u8])>,
    #[cfg(feature = "shards")]
    pub(super) resident: Option<&'a crate::shards::store::ResidentSnapshot>,
    #[cfg(not(feature = "shards"))]
    pub(super) _marker: std::marker::PhantomData<&'a ()>,
}

/// Maximum strict-intersection refinements per `(fragment, base_segments)`
/// before widening to an empty scope, preserving exact common bindings across
/// multi-caller shared loop bodies while keeping total visits O(V).
const MAX_SCOPE_REFINEMENTS: u8 = 8;

struct VisitedLoopScope<'a> {
    scope: LoopScope<'a>,
    refinements: u8,
}

struct KeyCollector<'a, 'req> {
    protocol: &'a WebUIProtocol,
    request_segments: Option<PathSegmentsBuf<'req>>,
    routes: RouteWalkContext<'a, 'req>,
    limit: usize,
    keys: HashSet<String>,
    pending: Vec<WalkItem<'a>>,
    visited_server: Vec<((&'a str, usize), VisitedLoopScope<'a>)>,
    visited_client_components: HashSet<&'a str>,
    visited_client_fragments: HashSet<&'a str>,
    visited_hydration_roots: HashSet<&'a str>,
    has_route_host: bool,
    requires_full_state: bool,
    key_limit_exceeded: bool,
}

impl<'a, 'req> KeyCollector<'a, 'req> {
    fn new(
        protocol: &'a WebUIProtocol,
        entry_id: &'a str,
        request_path: Option<&'req str>,
        routes: RouteWalkContext<'a, 'req>,
        limit: usize,
    ) -> Self {
        let requires_full_state =
            protocol.initial_state_strategy != InitialStateStrategy::Components as i32;
        let mut keys = HashSet::new();
        if !requires_full_state {
            keys.insert(STATE_INJECT_KEY.to_string());
        }
        Self {
            protocol,
            request_segments: request_path.map(PathSegmentsBuf::split),
            routes,
            limit,
            keys,
            pending: vec![WalkItem::ServerFragment {
                id: entry_id,
                base_segments: 0,
                route_depth: 0,
                loop_scope: LoopScope::empty(),
            }],
            visited_server: Vec::new(),
            visited_client_components: HashSet::new(),
            visited_client_fragments: HashSet::new(),
            visited_hydration_roots: HashSet::new(),
            has_route_host: false,
            requires_full_state,
            key_limit_exceeded: false,
        }
    }

    fn canonical_child_base(&self, route: &WebUiFragmentRoute, raw_base: usize) -> usize {
        if let Some((prepared, bits)) = self.routes.reachability {
            if !route_descends_into_routes(prepared, route, bits) {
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
        // Bare references to an active `<for>` item always resolve from the
        // lexical loop binding and never read top-level state.
        if first.len() == path.len() && scope.contains(first) {
            return;
        }
        self.keys.insert(first.to_owned());
        self.note_key_budget();
    }

    fn collect_condition_keys(&mut self, condition: &ConditionExpr, scope: &LoopScope<'a>) {
        if self.requires_full_state || self.key_limit_exceeded {
            return;
        }
        let mut pending = vec![condition];
        while let Some(current) = pending.pop() {
            match current.expr.as_ref() {
                Some(condition_expr::Expr::Identifier(identifier))
                    if !matches!(identifier.value.as_str(), "true" | "false") =>
                {
                    self.insert_path_key(&identifier.value, scope);
                }
                Some(condition_expr::Expr::Predicate(predicate)) => {
                    self.insert_path_key(&predicate.left, scope);
                    if let PredicateOperand::Path(path) =
                        PredicateOperand::classify(&predicate.right)
                    {
                        self.insert_path_key(path, scope);
                    }
                }
                Some(condition_expr::Expr::Not(not)) => {
                    if let Some(inner) = not.condition.as_deref() {
                        pending.push(inner);
                    }
                }
                Some(condition_expr::Expr::Compound(compound)) => {
                    if let Some(left) = compound.left.as_deref() {
                        pending.push(left);
                    }
                    if let Some(right) = compound.right.as_deref() {
                        pending.push(right);
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_component_hydration_keys(&mut self, component: &'a str) {
        self.visited_hydration_roots.insert(component);
        if self.requires_full_state {
            return;
        }
        let Some(data) = self.protocol.components.get(component) else {
            self.requires_full_state = true;
            self.keys.clear();
            return;
        };
        let mode = data.hydration_mode;
        if mode == StateProjectionMode::All as i32 {
            self.requires_full_state = true;
            self.keys.clear();
        } else if mode == StateProjectionMode::Keys as i32
            || (mode == StateProjectionMode::None as i32 && !data.hydration_keys.is_empty())
        {
            if !self.key_limit_exceeded {
                for key in &data.hydration_keys {
                    self.keys.insert(key.clone());
                    if self.keys.len() > self.limit {
                        self.key_limit_exceeded = true;
                        self.keys.clear();
                        break;
                    }
                }
            }
        } else if mode != StateProjectionMode::None as i32 {
            self.requires_full_state = true;
            self.keys.clear();
        }
    }

    fn visit_server_fragment(
        &mut self,
        id: &'a str,
        pos: (usize, usize),
        loop_scope: LoopScope<'a>,
    ) -> Result<()> {
        let (base_segments, route_depth) = pos;
        // O(V) bounded visit check for shared fragments: refine by strict
        // intersection up to `MAX_SCOPE_REFINEMENTS` times to preserve outer
        // bindings guaranteed across all callers, widening to empty only if an
        // adversarial deeply-nested shared body exceeds the refinement cap.
        let visit_key = (id, base_segments);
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
        self.visited_hydration_roots.insert(id);
        #[cfg(feature = "shards")]
        let list = if let Some(res) = self.routes.resident {
            res.fragment_by_id(id)?
                .ok_or_else(|| HandlerError::MissingFragment(id.to_string()))?
        } else {
            self.protocol
                .fragments
                .get(id)
                .ok_or_else(|| HandlerError::MissingFragment(id.to_string()))?
        };
        #[cfg(not(feature = "shards"))]
        let list = self
            .protocol
            .fragments
            .get(id)
            .ok_or_else(|| HandlerError::MissingFragment(id.to_string()))?;

        let has_route = list
            .fragments
            .iter()
            .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::Route(_))));
        let best_route = if has_route {
            self.request_segments.as_ref().and_then(|segments| {
                route_renderer::find_best_route_shape_with_segments(
                    &list.fragments,
                    segments.as_slice(),
                    base_segments,
                    self.routes.route_index,
                )
            })
        } else {
            None
        };

        for (frag_idx, fragment) in list.fragments.iter().enumerate() {
            let selected_route = best_route
                .filter(|(best_idx, _)| *best_idx == frag_idx)
                .map(|(_, shape)| shape);
            self.visit_fragment(
                fragment,
                (base_segments, route_depth),
                &effective_scope,
                selected_route,
            );
        }
        Ok(())
    }

    fn visit_fragment(
        &mut self,
        fragment: &'a WebUIFragment,
        pos: (usize, usize),
        scope: &LoopScope<'a>,
        selected_route: Option<route_matcher::RouteMatchShape>,
    ) {
        let (base_segments, route_depth) = pos;
        match fragment.fragment.as_ref() {
            Some(Fragment::Signal(signal)) => {
                if structural_signal_value(signal).is_none() {
                    self.insert_path_key(&signal.value, scope);
                }
            }
            Some(Fragment::Component(component)) => {
                self.pending.push(WalkItem::ServerFragment {
                    id: &component.fragment_id,
                    base_segments,
                    route_depth,
                    loop_scope: LoopScope::empty(),
                });
                self.collect_component_hydration_keys(&component.fragment_id);
            }
            Some(Fragment::ForLoop(for_loop)) => {
                self.insert_path_key(&for_loop.collection, scope);
                let child_scope = scope.with_item(&for_loop.item);
                if let Some(vcfg) = for_loop.virtual_config.as_ref() {
                    if !vcfg.count_path.is_empty() {
                        self.insert_path_key(&vcfg.count_path, scope);
                    }
                    if !vcfg.start_path.is_empty() {
                        self.insert_path_key(&vcfg.start_path, scope);
                    }
                    if !vcfg.columns_path.is_empty() {
                        self.insert_path_key(&vcfg.columns_path, scope);
                    }
                    if let Some(sticky) = vcfg.sticky_condition.as_ref() {
                        self.collect_condition_keys(sticky, &child_scope);
                    }
                }
                self.pending.push(WalkItem::ServerFragment {
                    id: &for_loop.fragment_id,
                    base_segments,
                    route_depth,
                    loop_scope: child_scope,
                });
            }
            Some(Fragment::IfCond(if_cond)) => {
                if let Some(condition) = if_cond.condition.as_ref() {
                    self.collect_condition_keys(condition, scope);
                }
                #[cfg(feature = "shards")]
                if if_cond.lazy {
                    if let Some(res) = self.routes.resident {
                        if res.fragment_by_id(&if_cond.fragment_id).is_err() {
                            if let Some(cf) =
                                self.protocol.client_fragments.get(&if_cond.fragment_id)
                            {
                                match cf
                                    .state_mode
                                    .and_then(|m| StateProjectionMode::try_from(m).ok())
                                {
                                    Some(StateProjectionMode::All) => {
                                        self.requires_full_state = true;
                                    }
                                    Some(StateProjectionMode::Keys) => {
                                        for key in &cf.state_keys {
                                            self.insert_path_key(key, &LoopScope::empty());
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            return;
                        }
                    }
                }
                self.pending.push(WalkItem::ServerFragment {
                    id: &if_cond.fragment_id,
                    base_segments,
                    route_depth,
                    loop_scope: scope.clone(),
                });
            }
            Some(Fragment::Attribute(attribute)) => {
                if !attribute.raw_value && !attribute.value.is_empty() {
                    self.insert_path_key(&attribute.value, scope);
                }
                if let Some(condition) = attribute.condition_tree.as_ref() {
                    self.collect_condition_keys(condition, scope);
                }
                if !attribute.template.is_empty() {
                    self.pending.push(WalkItem::ServerFragment {
                        id: &attribute.template,
                        base_segments,
                        route_depth,
                        loop_scope: scope.clone(),
                    });
                }
            }
            Some(Fragment::Boundary(boundary)) => {
                if let Some(key) = boundary.key.as_deref() {
                    self.insert_path_key(boundary_key_path(key), scope);
                }
                if !boundary.fallback_fragment_id.is_empty() {
                    self.pending.push(WalkItem::ServerFragment {
                        id: &boundary.fallback_fragment_id,
                        base_segments,
                        route_depth,
                        loop_scope: scope.clone(),
                    });
                }
            }
            Some(Fragment::Route(route)) => {
                self.visit_route_fragment(route, route_depth, scope, selected_route);
            }
            _ => {}
        }
    }

    fn visit_route_fragment(
        &mut self,
        route: &'a WebUiFragmentRoute,
        route_depth: usize,
        scope: &LoopScope<'a>,
        selected_route: Option<route_matcher::RouteMatchShape>,
    ) {
        if self.request_segments.is_none() {
            // Static (non-request-scoped) plan: validate all statically
            // declared route targets once at plan initialization so missing
            // fragments fail before any bytes are written.
            self.enqueue_static_route_targets(route);
            return;
        }
        let Some(route_match) = selected_route else {
            return;
        };
        let next_depth = route_depth + 1;
        if next_depth > MAX_CONTINUATION_DEPTH {
            // Static planning cannot tell whether an unreachable `<if>` or
            // outlet-less parent guards this deep chain; fall back to full
            // state conservatively and let the VM enforce depth if executed.
            self.requires_full_state = true;
            self.keys.clear();
            return;
        }
        let child_base = self.canonical_child_base(route, route_match.consumed_segments);
        self.enqueue_matched_route_targets(route, (child_base, next_depth), scope);
        self.enqueue_route_boundary_components(route);
        self.walk_matched_route_children(&route.children, (child_base, next_depth));
    }

    fn enqueue_static_route_targets(&mut self, root: &'a WebUiFragmentRoute) {
        let mut remaining = vec![root];
        while let Some(current) = remaining.pop() {
            if !current.fragment_id.is_empty() {
                self.has_route_host = true;
            }
            for target_id in [
                current.content_fragment_id.as_str(),
                current.fragment_id.as_str(),
            ] {
                if !target_id.is_empty() {
                    self.pending.push(WalkItem::ServerFragment {
                        id: target_id,
                        base_segments: 0,
                        route_depth: 0,
                        loop_scope: LoopScope::empty(),
                    });
                }
            }
            for boundary_id in [
                current.pending_component.as_str(),
                current.error_component.as_str(),
            ] {
                if !boundary_id.is_empty() {
                    self.pending
                        .push(WalkItem::ClientOnlyComponent(boundary_id));
                }
            }
            remaining.extend(current.children.iter());
        }
    }

    fn enqueue_matched_route_targets(
        &mut self,
        route: &'a WebUiFragmentRoute,
        child_pos: (usize, usize),
        scope: &LoopScope<'a>,
    ) {
        let (child_base, child_depth) = child_pos;
        if !route.content_fragment_id.is_empty() {
            self.pending.push(WalkItem::ServerFragment {
                id: &route.content_fragment_id,
                base_segments: child_base,
                route_depth: child_depth,
                loop_scope: scope.clone(),
            });
        }
        if !route.fragment_id.is_empty() {
            self.has_route_host = true;
            self.pending.push(WalkItem::ServerFragment {
                id: &route.fragment_id,
                base_segments: child_base,
                route_depth: child_depth,
                loop_scope: LoopScope::empty(),
            });
            self.collect_component_hydration_keys(&route.fragment_id);
        }
    }

    /// Collect `pending_component` and `error_component` for a matched route
    /// and its nested route subtree as client-only components, mirroring
    /// `route_handler::collect_route_boundary_components`.
    fn enqueue_route_boundary_components(&mut self, root: &'a WebUiFragmentRoute) {
        let mut remaining = vec![root];
        while let Some(current) = remaining.pop() {
            for component in [&current.pending_component, &current.error_component] {
                if !component.is_empty() {
                    self.pending
                        .push(WalkItem::ClientOnlyComponent(component.as_str()));
                }
            }
            remaining.extend(current.children.iter());
        }
    }

    fn walk_matched_route_children(
        &mut self,
        mut current: &'a [WebUiFragmentRoute],
        pos: (usize, usize),
    ) {
        let (mut base_segments, mut route_depth) = pos;
        while !current.is_empty() {
            let matched_child = self.request_segments.as_ref().and_then(|segments| {
                route_renderer::select_best_child_route_shape_with_segments(
                    current,
                    segments.as_slice(),
                    base_segments,
                    self.routes.route_index,
                )
            });
            let Some((idx, route_match)) = matched_child else {
                break;
            };
            let Some(matched) = current.get(idx) else {
                break;
            };
            route_depth += 1;
            if route_depth > MAX_CONTINUATION_DEPTH {
                self.requires_full_state = true;
                self.keys.clear();
                return;
            }
            // Match `process_outlet` / `step_outlet`: an absolute `/` child
            // that consumes zero segments preserves its enclosing outlet's base.
            let raw_next = if route_match.consumed_segments > 0 {
                route_match.consumed_segments
            } else {
                base_segments
            };
            let next_base = self.canonical_child_base(matched, raw_next);
            let empty_scope = LoopScope::empty();
            self.enqueue_matched_route_targets(matched, (next_base, route_depth), &empty_scope);
            current = &matched.children;
            base_segments = next_base;
        }
    }

    fn visit_client_only_component(&mut self, id: &'a str) -> Result<()> {
        if !self.visited_client_components.insert(id) {
            return Ok(());
        }
        #[cfg(feature = "shards")]
        let has_frag = self.routes.resident.map_or_else(
            || self.protocol.fragments.contains_key(id),
            |r| r.directory.slot(id).is_some(),
        );
        #[cfg(not(feature = "shards"))]
        let has_frag = self.protocol.fragments.contains_key(id);
        if !has_frag
            && !self.protocol.components.contains_key(id)
            && !self.protocol.client_fragments.contains_key(id)
        {
            return Err(HandlerError::MissingFragment(id.to_string()));
        }
        self.collect_component_hydration_keys(id);
        if let Some(fragment) = self.protocol.client_fragments.get(id) {
            for dependency in &fragment.dependencies {
                self.pending
                    .push(WalkItem::ClientOnlyComponent(dependency.as_str()));
            }
        }
        self.visit_client_only_fragment(id);
        Ok(())
    }

    fn visit_client_only_fragment(&mut self, id: &'a str) {
        if !self.visited_client_fragments.insert(id) {
            return;
        }
        #[cfg(feature = "shards")]
        let list = if let Some(res) = self.routes.resident {
            res.fragment_by_id(id).ok().flatten()
        } else {
            self.protocol.fragments.get(id)
        };
        #[cfg(not(feature = "shards"))]
        let list = self.protocol.fragments.get(id);
        let Some(list) = list else {
            return;
        };
        for fragment in &list.fragments {
            match fragment.fragment.as_ref() {
                Some(Fragment::Component(component)) => {
                    self.pending
                        .push(WalkItem::ClientOnlyComponent(&component.fragment_id));
                }
                Some(Fragment::ForLoop(for_loop)) => {
                    self.pending
                        .push(WalkItem::ClientOnlyFragment(&for_loop.fragment_id));
                }
                Some(Fragment::IfCond(if_cond)) => {
                    self.pending
                        .push(WalkItem::ClientOnlyFragment(&if_cond.fragment_id));
                }
                Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
                    self.pending
                        .push(WalkItem::ClientOnlyFragment(&attribute.template));
                }
                Some(Fragment::Route(route)) => {
                    self.enqueue_client_only_route(route);
                }
                _ => {}
            }
        }
    }

    /// Conservatively follow `<route>` edges inside a client-only component
    /// (`pending_component` / `error_component`) so checkpoint reachability
    /// never includes a child component whose hydration keys or event reads
    /// were discarded.
    fn enqueue_client_only_route(&mut self, root: &'a WebUiFragmentRoute) {
        let mut remaining = vec![root];
        while let Some(current) = remaining.pop() {
            if !current.content_fragment_id.is_empty() {
                self.pending
                    .push(WalkItem::ClientOnlyFragment(&current.content_fragment_id));
            }
            for component in [
                &current.fragment_id,
                &current.pending_component,
                &current.error_component,
            ] {
                if !component.is_empty() {
                    self.pending
                        .push(WalkItem::ClientOnlyComponent(component.as_str()));
                }
            }
            remaining.extend(current.children.iter());
        }
    }

    fn finish(mut self) -> Result<ContinuationStatePlan> {
        while let Some(item) = self.pending.pop() {
            match item {
                WalkItem::ServerFragment {
                    id,
                    base_segments,
                    route_depth,
                    loop_scope,
                } => self.visit_server_fragment(id, (base_segments, route_depth), loop_scope)?,
                WalkItem::ClientOnlyComponent(id) => self.visit_client_only_component(id)?,
                WalkItem::ClientOnlyFragment(id) => self.visit_client_only_fragment(id),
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
        if !self.protocol.hydration_reads.is_empty() {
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

/// Build the bounded frozen continuation surface for `entry_id`, scoped to the
/// matched route chain when `request_path` is provided.
pub(super) fn collect_state_keys_for_request(
    protocol: &WebUIProtocol,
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
    protocol: &'a WebUIProtocol,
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
