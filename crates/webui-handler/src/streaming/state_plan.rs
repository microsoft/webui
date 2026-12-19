// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Route-scoped continuation state projection and bounded memoization.
//!
//! A streaming response's matched route chain is fixed for the lifetime of the
//! response (`resume()` can open new conditionals on that route, never switch
//! routes). Scoping the continuation state plan to the matched route chain:
//!
//! - prevents multi-route entries from hitting `MAX_FROZEN_STATE_KEYS` across
//!   the static union of unrelated routes,
//! - avoids retaining or diffing state for routes that cannot render in the
//!   current response, and
//! - caches plans by static matched-route signature so parameterized paths
//!   (`/items/1`, `/items/2`, ...) share a single cached plan with bounded
//!   Clock (second-chance) eviction.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use webui_protocol::{
    condition_expr, web_ui_fragment::Fragment, ConditionExpr, InitialStateStrategy,
    PredicateOperand, StateProjectionMode, WebUIFragment, WebUIProtocol, WebUiFragmentRoute,
};

use super::session::{MAX_CONTINUATION_DEPTH, MAX_FROZEN_STATE_KEYS};
use crate::route_handler::Protocol;
use crate::route_matcher::{self, CompiledRouteIndex};
use crate::route_renderer;
use crate::{structural_signal_value, HandlerError, Result, STATE_INJECT_KEY};

/// Maximum distinct matched-route continuation plans retained per routed entry.
///
/// Keyed by static matched-route node signature (not raw request path), so
/// parameterized URLs share one slot; this ceiling bounds adversarial protocols
/// with combinatorial parallel route groups using Clock eviction.
pub(crate) const MAX_CACHED_ROUTE_STATE_PLANS: usize = 256;

/// Maximum matched route selections permitted in one continuation state plan
/// signature or key collection walk, bounding adversarial self-referencing
/// relative routes before plan preparation or caching.
const MAX_ROUTE_PLAN_SELECTIONS: usize = MAX_CONTINUATION_DEPTH;

/// Maximum fragment visits permitted during route signature matching.
const MAX_ROUTE_SIGNATURE_VISITS: usize = 4_096;

/// Sentinel owner slot denoting a matched nested child route within its parent
/// route's `children` slice.
const NESTED_ROUTE_OWNER_SLOT: u32 = u32::MAX;

/// Immutable continuation state projection surface shared by responses with the
/// same entry and matched route chain.
pub(crate) struct ContinuationStatePlan {
    pub(crate) keys: Box<[Box<str>]>,
    pub(super) events: Box<[crate::hydration_reads::FrozenEventRoot]>,
    pub(super) has_route_host: bool,
    pub(crate) requires_full_state: bool,
}

impl ContinuationStatePlan {
    /// Shared full-state plan for sessions whose matched route chain renders a
    /// generated host with a plugin whose `reads_route_component_state()` is
    /// `true`.
    pub(crate) fn full_state_for_route_plugin() -> Arc<Self> {
        static PLAN: OnceLock<Arc<ContinuationStatePlan>> = OnceLock::new();
        Arc::clone(PLAN.get_or_init(|| {
            Arc::new(Self {
                keys: Box::default(),
                events: Box::default(),
                has_route_host: true,
                requires_full_state: true,
            })
        }))
    }
}

/// A memoized [`ContinuationStatePlan`], including a replayable failure.
///
/// Building the plan can fail on a malformed or over-budget protocol. Capturing
/// that failure keeps the memo authoritative without re-walking the graph on
/// every response, and boxing the failure keeps each memo cell compact.
pub(crate) struct PreparedContinuationStatePlan {
    result: std::result::Result<Arc<ContinuationStatePlan>, Box<ContinuationStatePlanError>>,
}

enum ContinuationStatePlanError {
    Boundary { signal: String, reason: String },
    MissingFragment(String),
    Invariant(String),
}

impl PreparedContinuationStatePlan {
    pub(crate) fn new_static(protocol: &WebUIProtocol, entry_id: &str) -> Self {
        let empty_routes = CompiledRouteIndex::empty();
        Self::from_result(collect_state_keys_for_request(
            protocol,
            entry_id,
            None,
            &empty_routes,
            MAX_FROZEN_STATE_KEYS,
        ))
    }

    pub(crate) fn new_for_request(protocol: &Protocol, entry_id: &str, request_path: &str) -> Self {
        Self::from_result(collect_state_keys_with_context(
            protocol.protocol(),
            entry_id,
            Some(request_path),
            RouteWalkContext {
                route_index: protocol.route_index(),
                reachability: Some((protocol, protocol.route_reachability_bits())),
            },
            MAX_FROZEN_STATE_KEYS,
        ))
    }

    fn from_result(result: Result<ContinuationStatePlan>) -> Self {
        Self {
            result: result
                .map(Arc::new)
                .map_err(|error| Box::new(ContinuationStatePlanError::capture(error))),
        }
    }

    pub(crate) fn resolve(&self) -> Result<&Arc<ContinuationStatePlan>> {
        self.result
            .as_ref()
            .map_err(|error| error.to_handler_error())
    }
}

impl ContinuationStatePlanError {
    #[cold]
    #[inline(never)]
    fn capture(error: HandlerError) -> Self {
        match error {
            HandlerError::StreamingBoundary(error) => Self::Boundary {
                signal: error.signal,
                reason: error.reason,
            },
            HandlerError::MissingFragment(id) => Self::MissingFragment(id),
            HandlerError::Invariant(message) => Self::Invariant(message),
            error => Self::Invariant(error.to_string()),
        }
    }

    #[cold]
    #[inline(never)]
    fn to_handler_error(&self) -> HandlerError {
        match self {
            Self::Boundary { signal, reason } => {
                HandlerError::StreamingBoundary(Box::new(crate::StreamingBoundaryError {
                    signal: signal.clone(),
                    reason: reason.clone(),
                }))
            }
            Self::MissingFragment(id) => HandlerError::MissingFragment(id.clone()),
            Self::Invariant(message) => HandlerError::Invariant(message.clone()),
        }
    }
}

/// Per-entry continuation state memo stored in `Protocol`'s lock-free slot table.
///
/// Route-free entries use [`Self::Static`] with zero locking and zero route
/// matching per response. Entries that can reach at least one `<route>` use
/// [`Self::Routed`], boxing the bounded Clock cache so every unused slot cell
/// stays compact (`size_of::<OnceLock<EntryContinuationPlan>>() <= 40`).
pub(crate) enum EntryContinuationPlan {
    Static(PreparedContinuationStatePlan),
    Routed(Box<RouteScopedPlanCache>),
}

impl EntryContinuationPlan {
    pub(crate) fn new(protocol: &Protocol, entry_id: &str, entry_slot: u32) -> Self {
        if protocol.protocol().initial_state_strategy != InitialStateStrategy::Components as i32
            || !protocol.route_index().has_routes()
        {
            return Self::Static(PreparedContinuationStatePlan::new_static(
                protocol.protocol(),
                entry_id,
            ));
        }
        if !bit_is_set(protocol.route_reachability_bits(), entry_slot) {
            return Self::Static(PreparedContinuationStatePlan::new_static(
                protocol.protocol(),
                entry_id,
            ));
        }
        Self::Routed(Box::new(RouteScopedPlanCache::new(
            MAX_CACHED_ROUTE_STATE_PLANS,
        )))
    }

    pub(crate) fn resolve_for_request(
        &self,
        protocol: &Protocol,
        entry_id: &str,
        entry_slot: u32,
        request_path: &str,
    ) -> Result<Arc<ContinuationStatePlan>> {
        match self {
            Self::Static(plan) => plan.resolve().map(Arc::clone),
            Self::Routed(cache) => cache.get_or_init(protocol, entry_id, entry_slot, request_path),
        }
    }
}

/// One static `<route>` selection recorded in deterministic walk order,
/// including its incoming and outgoing route-base segment counts so shared
/// routed fragments visited under distinct bases never collide in cache.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct RouteSelectionKey {
    owner_slot: u32,
    index: u32,
    base_segments: usize,
    next_base_segments: usize,
}

/// Stack-inline signature buffer avoiding heap allocation on cache hits for
/// typical route chains (up to 8 matched route levels).
struct RouteSignatureBuf {
    inline: [RouteSelectionKey; 8],
    len: usize,
    overflow: Vec<RouteSelectionKey>,
}

impl RouteSignatureBuf {
    const fn new() -> Self {
        Self {
            inline: [RouteSelectionKey {
                owner_slot: 0,
                index: 0,
                base_segments: 0,
                next_base_segments: 0,
            }; 8],
            len: 0,
            overflow: Vec::new(),
        }
    }

    fn push(&mut self, key: RouteSelectionKey) -> Result<()> {
        if self.as_slice().len() >= MAX_ROUTE_PLAN_SELECTIONS {
            return Err(route_plan_limit_error(MAX_ROUTE_PLAN_SELECTIONS));
        }
        if self.overflow.is_empty() && self.len < self.inline.len() {
            self.inline[self.len] = key;
            self.len += 1;
            return Ok(());
        }
        if self.overflow.is_empty() {
            self.overflow.reserve(self.inline.len() * 2);
            self.overflow.extend_from_slice(&self.inline[..self.len]);
        }
        self.overflow.push(key);
        Ok(())
    }

    fn as_slice(&self) -> &[RouteSelectionKey] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }

    fn into_arc_slice(self) -> Arc<[RouteSelectionKey]> {
        if self.overflow.is_empty() {
            Arc::from(&self.inline[..self.len])
        } else {
            Arc::from(self.overflow.into_boxed_slice())
        }
    }
}

struct CachedRoutePlan {
    plan: PreparedContinuationStatePlan,
    referenced: AtomicBool,
}

struct RoutePlanCacheInner {
    entries: HashMap<Arc<[RouteSelectionKey]>, CachedRoutePlan>,
    ring: Vec<Arc<[RouteSelectionKey]>>,
    clock_hand: usize,
    capacity: usize,
}

impl RoutePlanCacheInner {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            ring: Vec::new(),
            clock_hand: 0,
            capacity,
        }
    }

    fn get_or_insert(
        &mut self,
        key: Arc<[RouteSelectionKey]>,
        plan: PreparedContinuationStatePlan,
    ) -> Result<Arc<ContinuationStatePlan>> {
        if let Some(existing) = self.entries.get(key.as_ref()) {
            mark_referenced(&existing.referenced);
            return existing.plan.resolve().map(Arc::clone);
        }
        let result = plan.resolve().map(Arc::clone);
        if self.capacity == 0 {
            return result;
        }
        let cached = CachedRoutePlan {
            plan,
            referenced: AtomicBool::new(true),
        };
        if self.entries.len() < self.capacity {
            self.ring.push(Arc::clone(&key));
            self.entries.insert(key, cached);
            return result;
        }
        let ring_len = self.ring.len();
        if ring_len == 0 {
            return result;
        }
        // Clock (second-chance) eviction: terminates in at most `ring_len + 1`
        // steps, keeps hot routes resident under cold scans, and never freezes.
        loop {
            let slot = self.clock_hand % ring_len;
            self.clock_hand = (slot + 1) % ring_len;
            let should_evict = self
                .entries
                .get(&self.ring[slot])
                .is_none_or(|entry| !entry.referenced.swap(false, Ordering::Relaxed));
            if should_evict {
                let evicted = std::mem::replace(&mut self.ring[slot], Arc::clone(&key));
                self.entries.remove(&evicted);
                self.entries.insert(key, cached);
                return result;
            }
        }
    }
}

#[inline]
fn mark_referenced(flag: &AtomicBool) {
    if !flag.load(Ordering::Relaxed) {
        flag.store(true, Ordering::Relaxed);
    }
}

/// Bounded per-entry cache mapping static matched-route signatures to
/// continuation state plans.
pub(crate) struct RouteScopedPlanCache {
    cache: RwLock<RoutePlanCacheInner>,
}

impl RouteScopedPlanCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            cache: RwLock::new(RoutePlanCacheInner::new(capacity)),
        }
    }

    pub(crate) fn get_or_init(
        &self,
        protocol: &Protocol,
        entry_id: &str,
        entry_slot: u32,
        request_path: &str,
    ) -> Result<Arc<ContinuationStatePlan>> {
        let can_reach_route = protocol.route_reachability_bits();
        let signature = match_route_signature(protocol, entry_slot, request_path, can_reach_route)?;
        if let Ok(guard) = self.cache.read() {
            if let Some(cached) = guard.entries.get(signature.as_slice()) {
                mark_referenced(&cached.referenced);
                return cached.plan.resolve().map(Arc::clone);
            }
        }
        let prepared =
            PreparedContinuationStatePlan::new_for_request(protocol, entry_id, request_path);
        if let Ok(mut guard) = self.cache.write() {
            return guard.get_or_insert(signature.into_arc_slice(), prepared);
        }
        prepared.resolve().map(Arc::clone)
    }

    #[cfg(test)]
    pub(crate) fn cached_len(&self) -> usize {
        self.cache.read().map_or(0, |guard| guard.entries.len())
    }
}

// ── Route Reachability & Signature Matching ──────────────────────────────

#[inline]
fn bit_is_set(bits: &[u8], slot: u32) -> bool {
    let Ok(slot) = usize::try_from(slot) else {
        return false;
    };
    bits.get(slot / 8)
        .is_some_and(|byte| byte & (1u8 << (slot % 8)) != 0)
}

#[inline]
fn set_bit(bits: &mut [u8], slot: u32) -> bool {
    let Ok(slot) = usize::try_from(slot) else {
        return false;
    };
    let Some(byte) = bits.get_mut(slot / 8) else {
        return false;
    };
    let mask = 1u8 << (slot % 8);
    let newly_set = (*byte & mask) == 0;
    *byte |= mask;
    newly_set
}

/// Precompute which fragment slots contain a `<route>` or can reach one through
/// static non-route edges (`Component`, `IfCond`, `ForLoop`, `Attribute.template`,
/// `Boundary.fallback`).
pub(crate) fn build_route_reachability_bits(protocol: &Protocol) -> Box<[u8]> {
    let count = protocol.fragment_count();
    let mut bits = vec![0u8; count.div_ceil(8)];
    let mut reverse: Vec<Vec<u32>> = vec![Vec::new(); count];
    let mut work = Vec::new();
    let raw = protocol.protocol();

    for slot_idx in 0..count {
        let Ok(slot) = u32::try_from(slot_idx) else {
            break;
        };
        if protocol.render_fragments().has_routes(slot_idx) && set_bit(&mut bits, slot) {
            work.push(slot);
        }
        let Some(id) = protocol.fragment_id(slot) else {
            continue;
        };
        let Some(list) = raw.fragments.get(id) else {
            continue;
        };
        for fragment in &list.fragments {
            if let Some(child_id) = static_child_fragment_id(fragment) {
                if let Some(child_slot) = protocol.fragment_slot(child_id) {
                    if let Ok(child_idx) = usize::try_from(child_slot) {
                        if let Some(parents) = reverse.get_mut(child_idx) {
                            parents.push(slot);
                        }
                    }
                }
            }
        }
    }

    while let Some(slot) = work.pop() {
        let Ok(idx) = usize::try_from(slot) else {
            continue;
        };
        if let Some(parents) = reverse.get(idx) {
            for &parent in parents {
                if set_bit(&mut bits, parent) {
                    work.push(parent);
                }
            }
        }
    }

    bits.into_boxed_slice()
}

fn static_child_fragment_id(fragment: &WebUIFragment) -> Option<&str> {
    match fragment.fragment.as_ref() {
        Some(Fragment::Component(component)) => Some(&component.fragment_id),
        Some(Fragment::ForLoop(for_loop)) => Some(&for_loop.fragment_id),
        Some(Fragment::IfCond(if_cond)) => Some(&if_cond.fragment_id),
        Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
            Some(&attribute.template)
        }
        Some(Fragment::Boundary(boundary)) if !boundary.fallback_fragment_id.is_empty() => {
            Some(&boundary.fallback_fragment_id)
        }
        _ => None,
    }
}

/// Stack-inline request-path segment splitter avoiding heap allocation for
/// typical URLs (up to 16 path segments).
struct PathSegmentsBuf<'a> {
    inline: [&'a str; 16],
    len: usize,
    overflow: Vec<&'a str>,
}

impl<'a> PathSegmentsBuf<'a> {
    fn split(path: &'a str) -> Self {
        let mut buf = Self {
            inline: [""; 16],
            len: 0,
            overflow: Vec::new(),
        };
        for seg in path.split('/').filter(|segment| !segment.is_empty()) {
            if buf.overflow.is_empty() && buf.len < buf.inline.len() {
                buf.inline[buf.len] = seg;
                buf.len += 1;
            } else {
                if buf.overflow.is_empty() {
                    buf.overflow.reserve(buf.inline.len() * 2);
                    buf.overflow.extend_from_slice(&buf.inline[..buf.len]);
                }
                buf.overflow.push(seg);
            }
        }
        buf
    }

    fn as_slice(&self) -> &[&'a str] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }
}

/// Stack-inline visited set for `(slot, base_segments)` during route-signature
/// matching, spilling to a `HashSet` only when more than 8 route-bearing slots
/// are visited.
struct SignatureVisited {
    inline: [(u32, usize); 8],
    len: usize,
    overflow: Option<HashSet<(u32, usize)>>,
}

impl SignatureVisited {
    const fn new() -> Self {
        Self {
            inline: [(0, 0); 8],
            len: 0,
            overflow: None,
        }
    }

    fn insert(&mut self, item: (u32, usize)) -> bool {
        if let Some(set) = self.overflow.as_mut() {
            return set.insert(item);
        }
        if self.inline[..self.len].contains(&item) {
            return false;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = item;
            self.len += 1;
            return true;
        }
        let mut set = HashSet::with_capacity(self.inline.len() * 2);
        set.extend(self.inline[..self.len].iter().copied());
        let inserted = set.insert(item);
        self.overflow = Some(set);
        inserted
    }
}

/// Stack-inline work stack for `(slot, base_segments)` during route-signature
/// matching, avoiding heap allocation in the common shallow-router case.
struct SignatureStack {
    inline: [(u32, usize); 8],
    len: usize,
    overflow: Option<Vec<(u32, usize)>>,
}

impl SignatureStack {
    const fn with_root(slot: u32) -> Self {
        let mut inline = [(0, 0); 8];
        inline[0] = (slot, 0);
        Self {
            inline,
            len: 1,
            overflow: None,
        }
    }

    fn push(&mut self, item: (u32, usize)) {
        if let Some(vec) = self.overflow.as_mut() {
            vec.push(item);
            return;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = item;
            self.len += 1;
            return;
        }
        let mut vec = Vec::with_capacity(self.inline.len() * 2);
        vec.extend_from_slice(&self.inline[..self.len]);
        vec.push(item);
        self.len = 0;
        self.overflow = Some(vec);
    }

    fn pop(&mut self) -> Option<(u32, usize)> {
        if let Some(vec) = self.overflow.as_mut() {
            return vec.pop();
        }
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(self.inline[self.len])
    }
}

/// Whether a matched route can reach any descendant `<route>` through nested
/// children or its server targets.
///
/// Leaf routes that cannot reach any descendant route have no sensitivity to
/// `next_base_segments`, so canonicalizing their outgoing base to `0` lets
/// depth-varying splat paths (`/files/a`, `/files/a/b/c`) share one cached plan.
fn route_descends_into_routes(
    protocol: &Protocol,
    route: &WebUiFragmentRoute,
    can_reach_route: &[u8],
) -> bool {
    if !route.children.is_empty() {
        return true;
    }
    [
        route.content_fragment_id.as_str(),
        route.fragment_id.as_str(),
    ]
    .into_iter()
    .filter(|id| !id.is_empty())
    .any(|id| {
        protocol
            .fragment_slot(id)
            .is_some_and(|slot| bit_is_set(can_reach_route, slot))
    })
}

/// Compute the deterministic static matched-route signature for
/// `(entry_slot, request_path)` with zero heap allocations on typical paths,
/// visiting only fragments that can reach a `<route>`.
fn match_route_signature(
    protocol: &Protocol,
    entry_slot: u32,
    request_path: &str,
    can_reach_route: &[u8],
) -> Result<RouteSignatureBuf> {
    let mut signature = RouteSignatureBuf::new();
    let segments_buf = PathSegmentsBuf::split(request_path);
    let request_segments = segments_buf.as_slice();
    let route_index = protocol.route_index();
    let raw = protocol.protocol();
    let mut visited = SignatureVisited::new();
    let mut stack = SignatureStack::with_root(entry_slot);
    let mut visits = 0usize;

    while let Some((slot, base_segments)) = stack.pop() {
        if !bit_is_set(can_reach_route, slot) || !visited.insert((slot, base_segments)) {
            continue;
        }
        visits += 1;
        if visits > MAX_ROUTE_SIGNATURE_VISITS {
            return Err(route_plan_limit_error(MAX_ROUTE_PLAN_SELECTIONS));
        }
        let Some(id) = protocol.fragment_id(slot) else {
            continue;
        };
        let Some(list) = raw.fragments.get(id) else {
            continue;
        };
        let has_routes = usize::try_from(slot)
            .ok()
            .is_some_and(|idx| protocol.render_fragments().has_routes(idx));
        let best_route = if has_routes {
            route_renderer::find_best_route_shape_with_segments(
                &list.fragments,
                request_segments,
                base_segments,
                route_index,
            )
        } else {
            None
        };

        for (frag_idx, fragment) in list.fragments.iter().enumerate() {
            if let Some(Fragment::Route(route)) = fragment.fragment.as_ref() {
                if let Some((best_idx, route_match)) = best_route {
                    if best_idx == frag_idx {
                        let descends = route_descends_into_routes(protocol, route, can_reach_route);
                        let child_base = if descends {
                            route_match.consumed_segments
                        } else {
                            0
                        };
                        if let Ok(index) = u32::try_from(frag_idx) {
                            signature.push(RouteSelectionKey {
                                owner_slot: slot,
                                index,
                                base_segments,
                                next_base_segments: child_base,
                            })?;
                        }
                        if descends {
                            push_route_targets_for_signature(
                                protocol,
                                route,
                                child_base,
                                can_reach_route,
                                &mut stack,
                            );
                            match_nested_route_children_signature(
                                NestedSignatureCtx {
                                    protocol,
                                    request_segments,
                                    can_reach_route,
                                },
                                &route.children,
                                child_base,
                                (&mut signature, &mut stack),
                            )?;
                        }
                    }
                }
                continue;
            }
            if let Some(child_id) = static_child_fragment_id(fragment) {
                if let Some(child_slot) = protocol.fragment_slot(child_id) {
                    if bit_is_set(can_reach_route, child_slot) {
                        stack.push((child_slot, base_segments));
                    }
                }
            }
        }
    }

    Ok(signature)
}

fn push_route_targets_for_signature(
    protocol: &Protocol,
    route: &WebUiFragmentRoute,
    child_base: usize,
    can_reach_route: &[u8],
    stack: &mut SignatureStack,
) {
    for target_id in [
        route.content_fragment_id.as_str(),
        route.fragment_id.as_str(),
    ] {
        if target_id.is_empty() {
            continue;
        }
        if let Some(target_slot) = protocol.fragment_slot(target_id) {
            if bit_is_set(can_reach_route, target_slot) {
                stack.push((target_slot, child_base));
            }
        }
    }
}

struct NestedSignatureCtx<'a> {
    protocol: &'a Protocol,
    request_segments: &'a [&'a str],
    can_reach_route: &'a [u8],
}

fn match_nested_route_children_signature(
    ctx: NestedSignatureCtx<'_>,
    mut current: &[WebUiFragmentRoute],
    mut base_segments: usize,
    state: (&mut RouteSignatureBuf, &mut SignatureStack),
) -> Result<()> {
    let (signature, stack) = state;
    while !current.is_empty() {
        let Some((idx, route_match)) = route_renderer::select_best_child_route_shape_with_segments(
            current,
            ctx.request_segments,
            base_segments,
            ctx.protocol.route_index(),
        ) else {
            break;
        };
        let Some(matched) = current.get(idx) else {
            break;
        };
        let descends = route_descends_into_routes(ctx.protocol, matched, ctx.can_reach_route);
        // Match `process_outlet` / `step_outlet`: an absolute `/` child that
        // consumes zero segments preserves its enclosing outlet's route base.
        let next_base = if !descends {
            0
        } else if route_match.consumed_segments > 0 {
            route_match.consumed_segments
        } else {
            base_segments
        };
        if let Ok(index) = u32::try_from(idx) {
            signature.push(RouteSelectionKey {
                owner_slot: NESTED_ROUTE_OWNER_SLOT,
                index,
                base_segments,
                next_base_segments: next_base,
            })?;
        }
        if !descends {
            break;
        }
        push_route_targets_for_signature(
            ctx.protocol,
            matched,
            next_base,
            ctx.can_reach_route,
            stack,
        );
        current = &matched.children;
        base_segments = next_base;
    }
    Ok(())
}

// ── Route-Scoped Continuation Key Collector ──────────────────────────────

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

struct RouteWalkContext<'req> {
    route_index: &'req CompiledRouteIndex,
    reachability: Option<(&'req Protocol, &'req [u8])>,
}

struct KeyCollector<'a, 'req> {
    protocol: &'a WebUIProtocol,
    request_segments: Option<PathSegmentsBuf<'req>>,
    routes: RouteWalkContext<'req>,
    limit: usize,
    selected_routes: usize,
    keys: HashSet<String>,
    pending: Vec<WalkItem<'a>>,
    visited_server: HashMap<(&'a str, usize), Option<LoopScope<'a>>>,
    visited_client_components: HashSet<&'a str>,
    visited_client_fragments: HashSet<&'a str>,
    visited_hydration_roots: HashSet<&'a str>,
    has_route_host: bool,
    requires_full_state: bool,
}

impl<'a, 'req> KeyCollector<'a, 'req> {
    fn new(
        protocol: &'a WebUIProtocol,
        entry_id: &'a str,
        request_path: Option<&'req str>,
        routes: RouteWalkContext<'req>,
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
            selected_routes: 0,
            keys,
            pending: vec![WalkItem::ServerFragment {
                id: entry_id,
                base_segments: 0,
                loop_scope: LoopScope::empty(),
            }],
            visited_server: HashMap::new(),
            visited_client_components: HashSet::new(),
            visited_client_fragments: HashSet::new(),
            visited_hydration_roots: HashSet::new(),
            has_route_host: false,
            requires_full_state,
        }
    }

    fn record_selected_route(&mut self) -> Result<()> {
        self.selected_routes += 1;
        if self.selected_routes > MAX_ROUTE_PLAN_SELECTIONS {
            return Err(route_plan_limit_error(MAX_ROUTE_PLAN_SELECTIONS));
        }
        Ok(())
    }

    fn canonical_child_base(&self, route: &WebUiFragmentRoute, raw_base: usize) -> usize {
        if let Some((prepared, bits)) = self.routes.reachability {
            if !route_descends_into_routes(prepared, route, bits) {
                return 0;
            }
        }
        raw_base
    }

    fn insert_path_key(&mut self, path: &str, scope: Option<&LoopScope<'a>>) {
        if self.requires_full_state {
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
        if first.len() == path.len() && scope.is_some_and(|active| active.contains(first)) {
            return;
        }
        self.keys.insert(first.to_owned());
    }

    fn collect_condition_keys(&mut self, condition: &ConditionExpr, scope: Option<&LoopScope<'a>>) {
        if self.requires_full_state {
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
            self.keys.extend(data.hydration_keys.iter().cloned());
        } else if mode != StateProjectionMode::None as i32 {
            self.requires_full_state = true;
            self.keys.clear();
        }
    }

    fn check_limit(&self) -> Result<()> {
        if !self.requires_full_state && self.keys.len() > self.limit {
            return Err(state_key_limit_error(self.limit));
        }
        Ok(())
    }

    fn visit_server_fragment(
        &mut self,
        id: &'a str,
        base_segments: usize,
        loop_scope: LoopScope<'a>,
    ) -> Result<()> {
        // O(V) bounded visit check for shared loop bodies: first sighting
        // records its lexical loop scope; a second sighting with a different
        // scope upgrades to `None` (no shadowing) and walks once more.
        let effective_scope = match self.visited_server.get_mut(&(id, base_segments)) {
            None => {
                self.visited_server
                    .insert((id, base_segments), Some(loop_scope.clone()));
                Some(loop_scope)
            }
            Some(Some(prev)) if *prev == loop_scope => return Ok(()),
            Some(slot @ Some(_)) => {
                *slot = None;
                None
            }
            Some(None) => return Ok(()),
        };
        self.visited_hydration_roots.insert(id);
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
                base_segments,
                effective_scope.as_ref(),
                selected_route,
            )?;
            self.check_limit()?;
        }
        Ok(())
    }

    fn visit_fragment(
        &mut self,
        fragment: &'a WebUIFragment,
        base_segments: usize,
        scope: Option<&LoopScope<'a>>,
        selected_route: Option<route_matcher::RouteMatchShape>,
    ) -> Result<()> {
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
                    loop_scope: LoopScope::empty(),
                });
                self.collect_component_hydration_keys(&component.fragment_id);
            }
            Some(Fragment::ForLoop(for_loop)) => {
                self.insert_path_key(&for_loop.collection, scope);
                let child_scope =
                    scope.map_or_else(LoopScope::empty, |active| active.with_item(&for_loop.item));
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
                        let sticky_scope = scope.map(|_| &child_scope);
                        self.collect_condition_keys(sticky, sticky_scope);
                    }
                }
                self.pending.push(WalkItem::ServerFragment {
                    id: &for_loop.fragment_id,
                    base_segments,
                    loop_scope: child_scope,
                });
            }
            Some(Fragment::IfCond(if_cond)) => {
                if let Some(condition) = if_cond.condition.as_ref() {
                    self.collect_condition_keys(condition, scope);
                }
                self.pending.push(WalkItem::ServerFragment {
                    id: &if_cond.fragment_id,
                    base_segments,
                    loop_scope: scope.cloned().unwrap_or_default(),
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
                        loop_scope: scope.cloned().unwrap_or_default(),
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
                        loop_scope: scope.cloned().unwrap_or_default(),
                    });
                }
            }
            Some(Fragment::Route(route)) => {
                self.visit_route_fragment(route, scope, selected_route)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn visit_route_fragment(
        &mut self,
        route: &'a WebUiFragmentRoute,
        scope: Option<&LoopScope<'a>>,
        selected_route: Option<route_matcher::RouteMatchShape>,
    ) -> Result<()> {
        if self.request_segments.is_none() {
            // Static (non-request-scoped) plan: validate all statically
            // declared route targets once at plan initialization so missing
            // fragments fail before any bytes are written.
            self.enqueue_static_route_targets(route);
            return Ok(());
        }
        let Some(route_match) = selected_route else {
            return Ok(());
        };
        self.record_selected_route()?;
        let child_base = self.canonical_child_base(route, route_match.consumed_segments);
        self.enqueue_matched_route_targets(route, child_base, scope);
        self.enqueue_route_boundary_components(route);
        self.walk_matched_route_children(&route.children, child_base)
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
                current.pending_component.as_str(),
                current.error_component.as_str(),
            ] {
                if !target_id.is_empty() {
                    self.pending.push(WalkItem::ServerFragment {
                        id: target_id,
                        base_segments: 0,
                        loop_scope: LoopScope::empty(),
                    });
                }
            }
            remaining.extend(current.children.iter());
        }
    }

    fn enqueue_matched_route_targets(
        &mut self,
        route: &'a WebUiFragmentRoute,
        child_base: usize,
        scope: Option<&LoopScope<'a>>,
    ) {
        if !route.content_fragment_id.is_empty() {
            self.pending.push(WalkItem::ServerFragment {
                id: &route.content_fragment_id,
                base_segments: child_base,
                loop_scope: scope.cloned().unwrap_or_default(),
            });
        }
        if !route.fragment_id.is_empty() {
            self.has_route_host = true;
            self.pending.push(WalkItem::ServerFragment {
                id: &route.fragment_id,
                base_segments: child_base,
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
        mut base_segments: usize,
    ) -> Result<()> {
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
            self.record_selected_route()?;
            // Match `process_outlet` / `step_outlet`: an absolute `/` child
            // that consumes zero segments preserves its enclosing outlet's base.
            let raw_next = if route_match.consumed_segments > 0 {
                route_match.consumed_segments
            } else {
                base_segments
            };
            let next_base = self.canonical_child_base(matched, raw_next);
            self.enqueue_matched_route_targets(matched, next_base, None);
            current = &matched.children;
            base_segments = next_base;
        }
        Ok(())
    }

    fn visit_client_only_component(&mut self, id: &'a str) -> Result<()> {
        if !self.visited_client_components.insert(id) {
            return Ok(());
        }
        self.collect_component_hydration_keys(id);
        self.check_limit()?;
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
        let Some(list) = self.protocol.fragments.get(id) else {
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
                _ => {}
            }
        }
    }

    fn finish(mut self) -> Result<ContinuationStatePlan> {
        while let Some(item) = self.pending.pop() {
            match item {
                WalkItem::ServerFragment {
                    id,
                    base_segments,
                    loop_scope,
                } => self.visit_server_fragment(id, base_segments, loop_scope)?,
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

        let mut keys: Vec<Box<str>> = self.keys.into_iter().map(String::into_boxed_str).collect();
        keys.sort_unstable();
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
pub(crate) fn collect_state_keys_for_request(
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
        },
        limit,
    )
}

fn collect_state_keys_with_context(
    protocol: &WebUIProtocol,
    entry_id: &str,
    request_path: Option<&str>,
    routes: RouteWalkContext<'_>,
    limit: usize,
) -> Result<ContinuationStatePlan> {
    KeyCollector::new(protocol, entry_id, request_path, routes, limit).finish()
}

#[inline]
pub(super) fn boundary_key_path(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("{{")
        .and_then(|value| value.strip_suffix("}}"))
        .map_or(trimmed, str::trim)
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

#[cold]
#[inline(never)]
fn route_plan_limit_error(limit: usize) -> HandlerError {
    HandlerError::StreamingBoundary(Box::new(crate::StreamingBoundaryError {
        signal: "state snapshot".to_string(),
        reason: format!(
            "continuation route-plan traversal exceeds {limit} matched route selections; remove cyclic relative routes or reduce route nesting depth"
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_protocol::{ComponentData, FragmentList, WebUIFragmentFor};

    #[test]
    fn route_key_collection_scopes_to_matched_route_and_children() -> Result<()> {
        let child = WebUiFragmentRoute {
            path: "child".to_string(),
            fragment_id: "child-page".to_string(),
            ..Default::default()
        };
        let other_child = WebUiFragmentRoute {
            path: "other".to_string(),
            fragment_id: "other-child".to_string(),
            ..Default::default()
        };
        let matched_route = WebUiFragmentRoute {
            path: "/".to_string(),
            fragment_id: "route-page".to_string(),
            content_fragment_id: "route-content".to_string(),
            pending_component: "pending-card".to_string(),
            error_component: "error-card".to_string(),
            children: vec![child, other_child],
            ..Default::default()
        };
        let unmatched_sibling = WebUiFragmentRoute {
            path: "/admin".to_string(),
            fragment_id: "admin-page".to_string(),
            pending_component: "admin-pending".to_string(),
            ..Default::default()
        };
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::Route(matched_route)),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Route(unmatched_sibling)),
                        },
                    ],
                    contains_boundary: true,
                },
            ),
            (
                "route-content".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("contentState", false)],
                    contains_boundary: true,
                },
            ),
            (
                "pending-card".to_string(),
                FragmentList {
                    // Server-only signal inside a client-only pending card must
                    // not inflate top-level server state keys.
                    fragments: vec![WebUIFragment::signal("pendingServerOnly", false)],
                    contains_boundary: false,
                },
            ),
        ]);
        for tag in [
            "route-page",
            "error-card",
            "child-page",
            "other-child",
            "admin-page",
            "admin-pending",
        ] {
            fragments.insert(tag.to_string(), FragmentList::default());
        }
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        for (tag, key) in [
            ("route-page", "routeHydration"),
            ("pending-card", "pendingHydration"),
            ("error-card", "errorHydration"),
            ("child-page", "childHydration"),
            ("other-child", "otherChildHydration"),
            ("admin-page", "adminHydration"),
            ("admin-pending", "adminPendingHydration"),
        ] {
            protocol.components.insert(
                tag.to_string(),
                ComponentData {
                    hydration_mode: StateProjectionMode::Keys as i32,
                    hydration_keys: vec![key.to_string()],
                    ..Default::default()
                },
            );
        }
        let route_index = CompiledRouteIndex::new(&protocol);

        let root_plan =
            collect_state_keys_for_request(&protocol, "index.html", Some("/"), &route_index, 16)?;
        assert!(!root_plan.requires_full_state);
        assert!(root_plan.has_route_host);
        assert_eq!(
            root_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            [
                "$webui",
                "contentState",
                "errorHydration",
                "pendingHydration",
                "routeHydration",
            ]
        );

        let child_plan = collect_state_keys_for_request(
            &protocol,
            "index.html",
            Some("/child"),
            &route_index,
            16,
        )?;
        assert_eq!(
            child_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            [
                "$webui",
                "childHydration",
                "contentState",
                "errorHydration",
                "pendingHydration",
                "routeHydration",
            ]
        );
        Ok(())
    }

    #[test]
    fn bare_for_loop_item_is_excluded_while_dotted_and_shared_bodies_stay_safe() -> Result<()> {
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::ForLoop(WebUIFragmentFor {
                                item: "tag".to_string(),
                                collection: "tags".to_string(),
                                fragment_id: "for-bare".to_string(),
                                virtual_config: None,
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::ForLoop(WebUIFragmentFor {
                                item: "row".to_string(),
                                collection: "rows".to_string(),
                                fragment_id: "for-dotted".to_string(),
                                virtual_config: None,
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::ForLoop(WebUIFragmentFor {
                                item: "alpha".to_string(),
                                collection: "alphas".to_string(),
                                fragment_id: "shared-body".to_string(),
                                virtual_config: None,
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::ForLoop(WebUIFragmentFor {
                                item: "beta".to_string(),
                                collection: "betas".to_string(),
                                fragment_id: "shared-body".to_string(),
                                virtual_config: None,
                            })),
                        },
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "for-bare".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::signal("tag", false),
                        WebUIFragment::signal("globalTitle", false),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "for-dotted".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("row.name", false)],
                    contains_boundary: false,
                },
            ),
            (
                "shared-body".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("alpha", false)],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut protocol = WebUIProtocol::new(std::mem::take(&mut fragments));
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        let route_index = CompiledRouteIndex::empty();

        let plan = collect_state_keys_for_request(&protocol, "index.html", None, &route_index, 16)?;
        assert_eq!(
            plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            [
                "$webui",
                "alpha",
                "alphas",
                "betas",
                "globalTitle",
                "row",
                "rows",
                "tags"
            ]
        );
        Ok(())
    }

    #[test]
    fn route_scoped_plan_cache_shares_parameterized_paths_and_evicts_with_clock() -> Result<()> {
        let mut fragments = HashMap::new();
        let mut route_frags = Vec::new();
        for idx in 0..4 {
            let tag = format!("route-{idx}-page");
            route_frags.push(WebUIFragment {
                fragment: Some(Fragment::Route(WebUiFragmentRoute {
                    path: format!("/r{idx}/:id"),
                    fragment_id: tag.clone(),
                    ..Default::default()
                })),
            });
            fragments.insert(
                tag,
                FragmentList {
                    fragments: vec![WebUIFragment::signal(format!("key{idx}"), false)],
                    contains_boundary: false,
                },
            );
        }
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: route_frags,
                contains_boundary: false,
            },
        );
        let mut doc = WebUIProtocol::new(fragments);
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        for idx in 0..4 {
            doc.components.insert(
                format!("route-{idx}-page"),
                ComponentData {
                    hydration_mode: StateProjectionMode::None as i32,
                    ..Default::default()
                },
            );
        }
        let protocol = Protocol::new(doc);
        let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
        let cache = RouteScopedPlanCache::new(2);

        // Distinct parameter values share one cached plan.
        let p0_a = cache.get_or_init(&protocol, "index.html", entry_slot, "/r0/1")?;
        let p0_b = cache.get_or_init(&protocol, "index.html", entry_slot, "/r0/999")?;
        assert!(Arc::ptr_eq(&p0_a, &p0_b));
        assert_eq!(cache.cached_len(), 1);

        // Fill capacity to 2, then touch r0 so r1 is evicted when r2 arrives.
        let p1 = cache.get_or_init(&protocol, "index.html", entry_slot, "/r1/1")?;
        assert_eq!(cache.cached_len(), 2);
        let _ = cache.get_or_init(&protocol, "index.html", entry_slot, "/r0/2")?;

        let p2 = cache.get_or_init(&protocol, "index.html", entry_slot, "/r2/1")?;
        assert_eq!(cache.cached_len(), 2, "cache must stay strictly bounded");
        assert!(
            cache
                .get_or_init(&protocol, "index.html", entry_slot, "/r2/2")
                .is_ok_and(|again| Arc::ptr_eq(&p2, &again)),
            "newly inserted route must remain cached (no cap-and-freeze)"
        );

        // r3 also inserts and caches cleanly instead of being rejected by a frozen cap.
        let p3_a = cache.get_or_init(&protocol, "index.html", entry_slot, "/r3/1")?;
        let p3_b = cache.get_or_init(&protocol, "index.html", entry_slot, "/r3/2")?;
        assert!(Arc::ptr_eq(&p3_a, &p3_b));
        assert_eq!(cache.cached_len(), 2);

        // Distinct unmatched / 404 paths share one cached empty-signature plan.
        let miss_a = cache.get_or_init(&protocol, "index.html", entry_slot, "/nope/1")?;
        let miss_b = cache.get_or_init(&protocol, "index.html", entry_slot, "/other/2")?;
        assert!(Arc::ptr_eq(&miss_a, &miss_b));
        assert!(!miss_a.has_route_host);
        let _ = p1;
        Ok(())
    }

    #[test]
    fn unmatched_all_projection_route_does_not_force_full_state_on_matched_route() -> Result<()> {
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/narrow".to_string(),
                                fragment_id: "narrow-page".to_string(),
                                ..Default::default()
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/opaque".to_string(),
                                fragment_id: "opaque-page".to_string(),
                                ..Default::default()
                            })),
                        },
                    ],
                    contains_boundary: true,
                },
            ),
            (
                "narrow-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("narrowKey", false)],
                    contains_boundary: true,
                },
            ),
            ("opaque-page".to_string(), FragmentList::default()),
        ]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        doc.components.insert(
            "narrow-page".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["narrowKey".to_string()],
                ..Default::default()
            },
        );
        doc.components.insert(
            "opaque-page".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::All as i32,
                ..Default::default()
            },
        );
        let protocol = Protocol::new(doc);

        let narrow = protocol.continuation_state_plan("index.html", "/narrow")?;
        assert!(!narrow.requires_full_state);
        assert_eq!(
            narrow.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            ["$webui", "narrowKey"]
        );

        let opaque = protocol.continuation_state_plan("index.html", "/opaque")?;
        assert!(opaque.requires_full_state);
        assert!(opaque.keys.is_empty());
        Ok(())
    }

    #[test]
    fn templateless_route_components_and_nested_inline_content_retain_server_roots() -> Result<()> {
        let nested_leaf = WebUiFragmentRoute {
            path: "leaf".to_string(),
            fragment_id: "html-only-leaf".to_string(),
            ..Default::default()
        };
        let inline_child = WebUiFragmentRoute {
            path: "section".to_string(),
            fragment_id: String::new(),
            content_fragment_id: "section-inline".to_string(),
            children: vec![nested_leaf],
            ..Default::default()
        };
        let parent = WebUiFragmentRoute {
            path: "/docs".to_string(),
            fragment_id: String::new(),
            content_fragment_id: "docs-inline".to_string(),
            children: vec![inline_child],
            ..Default::default()
        };
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(parent)),
                    }],
                    contains_boundary: true,
                },
            ),
            (
                "docs-inline".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("docsHeader", false)],
                    contains_boundary: false,
                },
            ),
            (
                "section-inline".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("sectionTitle", false)],
                    contains_boundary: false,
                },
            ),
            (
                "html-only-leaf".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("leafBody", false)],
                    contains_boundary: true,
                },
            ),
        ]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        // Template-less HTML-only route component (empty template_json, None hydration).
        doc.components.insert(
            "html-only-leaf".to_string(),
            ComponentData {
                template_json: String::new(),
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        let protocol = Protocol::new(doc);

        let plan = protocol.continuation_state_plan("index.html", "/docs/section/leaf")?;
        assert!(!plan.requires_full_state);
        assert!(plan.has_route_host);
        assert_eq!(
            plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            ["$webui", "docsHeader", "leafBody", "sectionTitle"]
        );
        Ok(())
    }

    #[test]
    fn cyclic_routed_fragment_graph_terminates_cleanly() -> Result<()> {
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(WebUiFragmentRoute {
                            path: "/loop".to_string(),
                            fragment_id: "loop-a".to_string(),
                            ..Default::default()
                        })),
                    }],
                    contains_boundary: false,
                },
            ),
            (
                "loop-a".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::signal("loopKeyA", false),
                        WebUIFragment::component("loop-b"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "loop-b".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::signal("loopKeyB", false),
                        WebUIFragment::component("loop-a"),
                    ],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        for tag in ["loop-a", "loop-b"] {
            doc.components.insert(
                tag.to_string(),
                ComponentData {
                    hydration_mode: StateProjectionMode::None as i32,
                    ..Default::default()
                },
            );
        }
        let protocol = Protocol::new(doc);
        let plan = protocol.continuation_state_plan("index.html", "/loop")?;
        assert_eq!(
            plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            ["$webui", "loopKeyA", "loopKeyB"]
        );
        Ok(())
    }

    #[test]
    fn signature_stack_and_path_segments_spill_cleanly_without_duplicates() {
        let mut stack = SignatureStack::with_root(0);
        for i in 1u32..12 {
            stack.push((i, i as usize));
        }
        let mut popped = Vec::new();
        while let Some(item) = stack.pop() {
            popped.push(item);
        }
        assert_eq!(
            popped,
            (0u32..12)
                .rev()
                .map(|i| (i, i as usize))
                .collect::<Vec<_>>(),
            "spilled SignatureStack must drain each pushed item exactly once"
        );
        // Pushing again after draining must still use overflow cleanly.
        stack.push((99, 3));
        assert_eq!(stack.pop(), Some((99, 3)));
        assert_eq!(stack.pop(), None);

        let long_path = (0..20)
            .map(|i| format!("seg{i}"))
            .collect::<Vec<_>>()
            .join("/");
        let segs = PathSegmentsBuf::split(&long_path);
        assert_eq!(segs.as_slice().len(), 20);
        assert_eq!(segs.as_slice()[0], "seg0");
        assert_eq!(segs.as_slice()[19], "seg19");
    }

    #[test]
    fn content_only_and_shared_component_siblings_select_only_matched_index() -> Result<()> {
        // 20 content-only sibling routes (empty fragment_id) with 60 distinct keys each =
        // 1,200 union keys (> MAX_FROZEN_STATE_KEYS = 1,024). Selecting by fragment index
        // keeps only the single matched sibling's 60 keys.
        const ROUTES: usize = 20;
        const KEYS_PER_ROUTE: usize = 60;
        let mut fragments = HashMap::new();
        let mut entry_routes = Vec::with_capacity(ROUTES);
        for r in 0..ROUTES {
            let content_id = format!("inline-route-{r}");
            entry_routes.push(WebUIFragment {
                fragment: Some(Fragment::Route(WebUiFragmentRoute {
                    path: format!("/inline-{r}"),
                    fragment_id: String::new(),
                    content_fragment_id: content_id.clone(),
                    ..Default::default()
                })),
            });
            let mut body = Vec::with_capacity(KEYS_PER_ROUTE);
            for k in 0..KEYS_PER_ROUTE {
                body.push(WebUIFragment::signal(format!("ir{r}_k{k}"), false));
            }
            fragments.insert(
                content_id,
                FragmentList {
                    fragments: body,
                    contains_boundary: false,
                },
            );
        }
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: entry_routes,
                contains_boundary: false,
            },
        );
        let mut doc = WebUIProtocol::new(fragments);
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        let protocol = Protocol::new(doc);

        let plan = protocol.continuation_state_plan("index.html", "/inline-7")?;
        assert!(!plan.requires_full_state);
        assert!(plan.keys.iter().any(|k| k.as_ref() == "ir7_k0"));
        assert!(!plan.keys.iter().any(|k| k.as_ref() == "ir0_k0"));
        assert_eq!(plan.keys.len(), KEYS_PER_ROUTE + 1);

        // Two sibling routes sharing one component name with distinct inline content.
        let mut shared_fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/first".to_string(),
                                fragment_id: "shared-view".to_string(),
                                content_fragment_id: "first-content".to_string(),
                                ..Default::default()
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/second".to_string(),
                                fragment_id: "shared-view".to_string(),
                                content_fragment_id: "second-content".to_string(),
                                ..Default::default()
                            })),
                        },
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "shared-view".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("sharedKey", false)],
                    contains_boundary: false,
                },
            ),
            (
                "first-content".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("firstOnly", false)],
                    contains_boundary: false,
                },
            ),
            (
                "second-content".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("secondOnly", false)],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut shared_doc = WebUIProtocol::new(std::mem::take(&mut shared_fragments));
        shared_doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        shared_doc.components.insert(
            "shared-view".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        let shared_protocol = Protocol::new(shared_doc);
        let first_plan = shared_protocol.continuation_state_plan("index.html", "/first")?;
        assert_eq!(
            first_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            ["$webui", "firstOnly", "sharedKey"]
        );
        let second_plan = shared_protocol.continuation_state_plan("index.html", "/second")?;
        assert_eq!(
            second_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
            ["$webui", "secondOnly", "sharedKey"]
        );
        Ok(())
    }

    #[test]
    fn shared_routed_loop_body_with_different_visit_bases_does_not_collide_in_cache() -> Result<()>
    {
        // `/a` parent renders `<for item="alpha">` over `shared-body` (which
        // contains relative `<route path="child">` whose content reads bare
        // `alpha`). Nested optional child `:id?` renders `<for item="beta">`
        // over the same `shared-body`.
        // - `/a/child`: `:id?` consumes `child` (base=2) so only `/a` (base=1)
        //   matches `child` under `alpha` scope -> `alpha` is shadowed.
        // - `/a/x/child`: `:id?` consumes `x` (base=2) so `:id?` matches
        //   `child` under `beta` scope -> bare `alpha` is NOT shadowed and must
        //   be retained!
        let make_protocol = || {
            let opt_child = WebUiFragmentRoute {
                path: ":id?".to_string(),
                fragment_id: String::new(),
                content_fragment_id: "opt-content".to_string(),
                ..Default::default()
            };
            let parent = WebUiFragmentRoute {
                path: "/a".to_string(),
                fragment_id: String::new(),
                content_fragment_id: "a-content".to_string(),
                children: vec![opt_child],
                ..Default::default()
            };
            let fragments = HashMap::from([
                (
                    "index.html".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment {
                            fragment: Some(Fragment::Route(parent)),
                        }],
                        contains_boundary: false,
                    },
                ),
                (
                    "a-content".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment {
                            fragment: Some(Fragment::ForLoop(WebUIFragmentFor {
                                item: "alpha".to_string(),
                                collection: "alphas".to_string(),
                                fragment_id: "shared-body".to_string(),
                                virtual_config: None,
                            })),
                        }],
                        contains_boundary: false,
                    },
                ),
                (
                    "opt-content".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment {
                            fragment: Some(Fragment::ForLoop(WebUIFragmentFor {
                                item: "beta".to_string(),
                                collection: "betas".to_string(),
                                fragment_id: "shared-body".to_string(),
                                virtual_config: None,
                            })),
                        }],
                        contains_boundary: false,
                    },
                ),
                (
                    "shared-body".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "child".to_string(),
                                fragment_id: String::new(),
                                content_fragment_id: "child-content".to_string(),
                                ..Default::default()
                            })),
                        }],
                        contains_boundary: false,
                    },
                ),
                (
                    "child-content".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment::signal("alpha", false)],
                        contains_boundary: false,
                    },
                ),
            ]);
            let mut doc = WebUIProtocol::new(fragments);
            doc.initial_state_strategy = InitialStateStrategy::Components as i32;
            Protocol::new(doc)
        };

        // Warm `/a/child` first, then request `/a/x/child`.
        let p1 = make_protocol();
        let narrow = p1.continuation_state_plan("index.html", "/a/child")?;
        let wide = p1.continuation_state_plan("index.html", "/a/x/child")?;
        assert!(!Arc::ptr_eq(&narrow, &wide));
        assert!(
            !narrow.keys.iter().any(|k| k.as_ref() == "alpha"),
            "bare alpha is shadowed on /a/child"
        );
        assert!(
            wide.keys.iter().any(|k| k.as_ref() == "alpha"),
            "bare alpha must be retained on /a/x/child even after warming /a/child"
        );

        // Warm in reverse order.
        let p2 = make_protocol();
        let wide_rev = p2.continuation_state_plan("index.html", "/a/x/child")?;
        let narrow_rev = p2.continuation_state_plan("index.html", "/a/child")?;
        assert!(!Arc::ptr_eq(&wide_rev, &narrow_rev));
        assert!(wide_rev.keys.iter().any(|k| k.as_ref() == "alpha"));
        assert!(!narrow_rev.keys.iter().any(|k| k.as_ref() == "alpha"));
        Ok(())
    }

    #[test]
    fn non_component_strategy_uses_lock_free_static_memo_for_routed_entries() -> Result<()> {
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/a".to_string(),
                                fragment_id: "page-a".to_string(),
                                ..Default::default()
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/b".to_string(),
                                fragment_id: "page-b".to_string(),
                                ..Default::default()
                            })),
                        },
                    ],
                    contains_boundary: false,
                },
            ),
            ("page-a".to_string(), FragmentList::default()),
            ("page-b".to_string(), FragmentList::default()),
        ]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Full as i32;
        let protocol = Protocol::new(doc);

        let slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
        assert!(matches!(
            EntryContinuationPlan::new(&protocol, "index.html", slot),
            EntryContinuationPlan::Static(_)
        ));
        let a = protocol.continuation_state_plan("index.html", "/a")?;
        let b = protocol.continuation_state_plan("index.html", "/b")?;
        assert!(a.requires_full_state);
        assert!(
            Arc::ptr_eq(&a, &b),
            "non-Components strategies must share one static plan across routes"
        );
        Ok(())
    }

    #[test]
    fn concurrent_routed_cache_misses_share_one_cached_plan() -> Result<()> {
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(WebUiFragmentRoute {
                            path: "/items/:id".to_string(),
                            fragment_id: "item-page".to_string(),
                            ..Default::default()
                        })),
                    }],
                    contains_boundary: false,
                },
            ),
            (
                "item-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("itemTitle", false)],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        doc.components.insert(
            "item-page".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        let protocol = Protocol::new(doc);
        let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
        let cache = RouteScopedPlanCache::new(4);
        let barrier = std::sync::Barrier::new(8);

        let addresses: Vec<usize> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|idx| {
                    let protocol = &protocol;
                    let cache = &cache;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        let path = format!("/items/{idx}");
                        cache
                            .get_or_init(protocol, "index.html", entry_slot, &path)
                            .map(|plan| Arc::as_ptr(&plan).addr())
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect::<Result<Vec<_>>>()
        })?;

        assert_eq!(addresses.len(), 8);
        assert_eq!(cache.cached_len(), 1);
        assert!(
            addresses.iter().all(|&addr| addr == addresses[0]),
            "concurrent misses for the same signature must all receive the single cached Arc"
        );
        Ok(())
    }

    #[test]
    fn self_referencing_relative_route_is_bounded_and_not_cached() {
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(WebUiFragmentRoute {
                            path: "x".to_string(),
                            fragment_id: "self-route".to_string(),
                            ..Default::default()
                        })),
                    }],
                    contains_boundary: false,
                },
            ),
            (
                "self-route".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(WebUiFragmentRoute {
                            path: "x".to_string(),
                            fragment_id: "self-route".to_string(),
                            ..Default::default()
                        })),
                    }],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        doc.components.insert(
            "self-route".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        let protocol = Protocol::new(doc);
        let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
        let cache = RouteScopedPlanCache::new(4);
        let deep_path = "/x".repeat(MAX_ROUTE_PLAN_SELECTIONS + 16);

        let err = cache
            .get_or_init(&protocol, "index.html", entry_slot, &deep_path)
            .err()
            .expect("self-referencing relative route walk must be rejected");
        assert!(
            err.to_string().contains("matched route selections"),
            "unexpected error: {err}"
        );
        assert_eq!(
            cache.cached_len(),
            0,
            "oversized route walk must fail before caching a signature"
        );
    }

    #[test]
    fn leaf_splat_route_shares_one_cached_plan_across_url_depths() -> Result<()> {
        let mut fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/hot".to_string(),
                                fragment_id: "hot-page".to_string(),
                                ..Default::default()
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Route(WebUiFragmentRoute {
                                path: "/files/*rest".to_string(),
                                fragment_id: "files-page".to_string(),
                                ..Default::default()
                            })),
                        },
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "hot-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("hotKey", false)],
                    contains_boundary: false,
                },
            ),
            (
                "files-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("filesKey", false)],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        for tag in ["hot-page", "files-page"] {
            doc.components.insert(
                tag.to_string(),
                ComponentData {
                    hydration_mode: StateProjectionMode::None as i32,
                    ..Default::default()
                },
            );
        }
        let protocol = Protocol::new(doc);
        let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
        let cache = RouteScopedPlanCache::new(2);

        let hot = cache.get_or_init(&protocol, "index.html", entry_slot, "/hot")?;
        let d1 = cache.get_or_init(&protocol, "index.html", entry_slot, "/files/a")?;
        let d2 = cache.get_or_init(&protocol, "index.html", entry_slot, "/files/a/b")?;
        let d4 = cache.get_or_init(&protocol, "index.html", entry_slot, "/files/a/b/c/d")?;
        assert!(Arc::ptr_eq(&d1, &d2));
        assert!(Arc::ptr_eq(&d1, &d4));
        assert_eq!(cache.cached_len(), 2);
        let hot_again = cache.get_or_init(&protocol, "index.html", entry_slot, "/hot")?;
        assert!(
            Arc::ptr_eq(&hot, &hot_again),
            "depth-varying leaf splat requests must not evict sibling hot routes"
        );
        Ok(())
    }

    #[test]
    fn full_state_static_plan_validates_missing_route_targets_up_front() {
        let mut fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(WebUiFragmentRoute {
                        path: "/broken".to_string(),
                        fragment_id: "missing-route-page".to_string(),
                        ..Default::default()
                    })),
                }],
                contains_boundary: false,
            },
        )]);
        let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
        doc.initial_state_strategy = InitialStateStrategy::Full as i32;
        let protocol = Protocol::new(doc);

        match protocol.continuation_state_plan("index.html", "/").err() {
            Some(HandlerError::MissingFragment(id)) => assert_eq!(id, "missing-route-page"),
            other => panic!("expected MissingFragment up front for Full strategy, got {other:?}"),
        }
    }
}
