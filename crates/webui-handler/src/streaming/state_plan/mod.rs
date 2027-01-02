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

mod collect;
mod signature;
#[cfg(test)]
mod tests;

#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
pub(crate) use collect::state_key_limit_error;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use webui_protocol::compact::{
    CompactRoute, ATTR_KIND_MASK, ATTR_KIND_TEMPLATE, SLOT_FLAG_HAS_ROUTES,
};
use webui_protocol::{CompactOp, CompactProtocol, FragId, InitialStateStrategy};

use super::session::MAX_FROZEN_STATE_KEYS;
use crate::route_handler::Protocol;
use crate::route_matcher::CompiledRouteIndex;
use crate::{HandlerError, Result};

pub(super) use collect::boundary_key_path;
use collect::{collect_state_keys_for_request, collect_state_keys_with_context, RouteWalkContext};
use signature::{match_route_signature, RouteSelectionKey, RouteSignatureBuf};

/// Maximum distinct matched-route continuation plans retained per routed entry.
///
/// Keyed by static matched-route node signature (not raw request path), so
/// parameterized URLs share one slot; this ceiling bounds adversarial protocols
/// with combinatorial parallel route groups using Clock eviction.
pub(crate) const MAX_CACHED_ROUTE_STATE_PLANS: usize = 256;

/// Immutable continuation state projection surface shared by responses with the
/// same entry and matched route chain.
///
/// Invariant: `keys` and `events` are each sorted in ascending lexicographic
/// key order, deduplicated, and strictly disjoint.
#[cfg_attr(
    not(any(feature = "serde-json", feature = "streaming-tape")),
    allow(dead_code)
)]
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

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    #[inline]
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.keys.binary_search_by(|k| k.as_ref().cmp(key)).is_ok()
    }

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    #[inline]
    pub(crate) fn find_event(&self, key: &str) -> Option<&crate::hydration_reads::FrozenEventRoot> {
        if self.events.is_empty() {
            return None;
        }
        self.events
            .binary_search_by(|root| root.key.as_ref().cmp(key))
            .ok()
            .map(|idx| &self.events[idx])
    }

    /// True when `key` is retained whole by this plan (either as a whole
    /// hydration/template key or a whole event root).
    #[cfg(feature = "streaming-tape")]
    #[inline]
    pub(crate) fn allows_whole_key(&self, key: &str) -> bool {
        self.contains_key(key) || self.find_event(key).is_some_and(|root| root.is_whole())
    }

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    #[inline]
    pub(crate) fn total_key_count(&self) -> usize {
        self.keys.len().saturating_add(self.events.len())
    }

    /// True when iterating `incoming_len` entries of a tape object and binary-
    /// searching `self` beats probing `incoming` once per planned key.
    ///
    /// Small tape objects (`<= webui_state::TAPE_LINEAR_OBJECT_MAX` members)
    /// scan linearly on `.get()`, so incoming-first wins whenever
    /// `incoming_len < plan_len`. Larger tape objects use an O(1) hash or
    /// binary-search index, so incoming-first is selected only when
    /// `incoming_len * ceil(log2(plan_len)) < plan_len`.
    #[inline]
    #[cfg(feature = "streaming-tape")]
    pub(crate) fn prefer_incoming_scan_for_tape(&self, incoming_len: usize) -> bool {
        let plan_len = self.total_key_count();
        if incoming_len == 0 || plan_len == 0 || incoming_len >= plan_len {
            return false;
        }
        if incoming_len <= webui_state::TAPE_LINEAR_OBJECT_MAX {
            return true;
        }
        let log2_plan = (usize::BITS - plan_len.leading_zeros()) as usize;
        incoming_len.saturating_mul(log2_plan) < plan_len
    }

    /// True when iterating `incoming_len` entries of a `serde_json::Map`
    /// (`BTreeMap`) and binary-searching `self` beats `plan_len` map lookups.
    #[cfg(feature = "serde-json")]
    #[inline]
    pub(crate) fn prefer_incoming_scan_for_json(&self, incoming_len: usize) -> bool {
        let plan_len = self.total_key_count();
        incoming_len > 0 && incoming_len < plan_len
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
    pub(crate) fn new_static(protocol: &CompactProtocol, entry_id: &str) -> Self {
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
                #[cfg(feature = "shards")]
                resident: None,
                #[cfg(not(feature = "shards"))]
                _marker: std::marker::PhantomData,
            },
            MAX_FROZEN_STATE_KEYS,
        ))
    }

    #[cfg(feature = "shards")]
    pub(crate) fn new_for_request_with_resident(
        protocol: &Protocol,
        entry_id: &str,
        request_path: &str,
        resident: &crate::shards::store::ResidentSnapshot,
    ) -> Self {
        Self::from_result(collect_state_keys_with_context(
            protocol.protocol(),
            entry_id,
            Some(request_path),
            RouteWalkContext {
                route_index: protocol.route_index(),
                reachability: Some((protocol, protocol.route_reachability_bits())),
                resident: Some(resident),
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
/// Route-free entries and non-`Components` strategies use [`Self::Static`] with
/// zero locking and zero route matching per response. Entries under
/// `InitialStateStrategy::Components` that can reach at least one `<route>` use
/// [`Self::Routed`], boxing the bounded Clock cache so every unused slot cell
/// stays compact (`size_of::<OnceLock<EntryContinuationPlan>>() <= 40`).
pub(crate) enum EntryContinuationPlan {
    Static(PreparedContinuationStatePlan),
    Routed(Box<RouteScopedPlanCache>),
}

impl EntryContinuationPlan {
    pub(crate) fn new(protocol: &Protocol, entry_id: &str, entry_slot: u32) -> Self {
        if protocol.protocol().initial_state_strategy != InitialStateStrategy::Components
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

/// Maximum exact-path fast-lookup entries retained alongside the signature
/// cache, skipping static route-graph re-matching on hot repeated paths.
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAST_PATH_ENTRIES: usize = 16;

/// Maximum byte length of a `request_path` retained in the exact-path fast
/// lookup ring, avoiding oversized allocations on pathological URLs.
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAST_PATH_BYTES: usize = 128;

struct CachedRoutePlan {
    key: Arc<[RouteSelectionKey]>,
    plan: PreparedContinuationStatePlan,
    referenced: AtomicBool,
}

struct RoutePlanCacheInner {
    // Ring slots hold entries in Clock-hand order; `order` stores slot indices
    // sorted by `slots[slot].key` for O(log N) lookup without `HashMap` bloat.
    slots: Vec<CachedRoutePlan>,
    order: Vec<usize>,
    // Bounded FIFO ring of recent exact `request_path -> slot` mappings so hot
    // paths bypass `match_route_signature` without unbounded memory growth.
    #[cfg(not(target_arch = "wasm32"))]
    path_fast: Vec<(Box<str>, usize)>,
    #[cfg(not(target_arch = "wasm32"))]
    path_hand: usize,
    clock_hand: usize,
    capacity: usize,
}

impl RoutePlanCacheInner {
    fn new(capacity: usize) -> Self {
        Self {
            slots: Vec::new(),
            order: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            path_fast: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            path_hand: 0,
            clock_hand: 0,
            capacity,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn get_by_path(&self, request_path: &str) -> Option<&CachedRoutePlan> {
        let &(_, slot) = self
            .path_fast
            .iter()
            .find(|(path, _)| path.as_ref() == request_path)?;
        self.slots.get(slot)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn record_path(&mut self, request_path: &str, slot: usize) {
        if self.capacity == 0 || request_path.len() > MAX_FAST_PATH_BYTES {
            return;
        }
        if let Some(entry) = self
            .path_fast
            .iter_mut()
            .find(|(path, _)| path.as_ref() == request_path)
        {
            entry.1 = slot;
            return;
        }
        let item = (Box::from(request_path), slot);
        if self.path_fast.len() < MAX_FAST_PATH_ENTRIES {
            self.path_fast.push(item);
        } else {
            let idx = self.path_hand % MAX_FAST_PATH_ENTRIES;
            self.path_hand = (idx + 1) % MAX_FAST_PATH_ENTRIES;
            self.path_fast[idx] = item;
        }
    }

    #[inline]
    fn find_slot(&self, key: &[RouteSelectionKey]) -> std::result::Result<usize, usize> {
        self.order
            .binary_search_by(|&slot| self.slots[slot].key.as_ref().cmp(key))
    }

    #[inline]
    fn get_slot(&self, key: &[RouteSelectionKey]) -> Option<usize> {
        let pos = self.find_slot(key).ok()?;
        Some(self.order[pos])
    }

    fn get_or_insert(
        &mut self,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))] request_path: &str,
        key: Arc<[RouteSelectionKey]>,
        plan: PreparedContinuationStatePlan,
    ) -> Result<Arc<ContinuationStatePlan>> {
        if let Some(slot) = self.get_slot(key.as_ref()) {
            let existing = &self.slots[slot];
            mark_referenced(&existing.referenced);
            let resolved = existing.plan.resolve().map(Arc::clone);
            #[cfg(not(target_arch = "wasm32"))]
            self.record_path(request_path, slot);
            return resolved;
        }
        let result = plan.resolve().map(Arc::clone);
        if self.capacity == 0 {
            return result;
        }
        let cached = CachedRoutePlan {
            key,
            plan,
            referenced: AtomicBool::new(true),
        };
        if self.slots.len() < self.capacity {
            let slot = self.slots.len();
            let insert_pos = self.find_slot(cached.key.as_ref()).unwrap_or_else(|p| p);
            self.slots.push(cached);
            self.order.insert(insert_pos, slot);
            #[cfg(not(target_arch = "wasm32"))]
            self.record_path(request_path, slot);
            return result;
        }
        let ring_len = self.slots.len();
        if ring_len == 0 {
            return result;
        }
        // Clock (second-chance) eviction: terminates in at most `ring_len + 1`
        // steps, keeps hot routes resident under cold scans, and never freezes.
        loop {
            let slot = self.clock_hand % ring_len;
            self.clock_hand = (slot + 1) % ring_len;
            if !self.slots[slot].referenced.swap(false, Ordering::Relaxed) {
                if let Ok(old_pos) = self.find_slot(self.slots[slot].key.as_ref()) {
                    self.order.remove(old_pos);
                }
                #[cfg(not(target_arch = "wasm32"))]
                self.path_fast.retain(|(_, s)| *s != slot);
                let new_pos = self.find_slot(cached.key.as_ref()).unwrap_or_else(|p| p);
                self.slots[slot] = cached;
                self.order.insert(new_pos, slot);
                #[cfg(not(target_arch = "wasm32"))]
                self.record_path(request_path, slot);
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
    #[cfg(not(target_arch = "wasm32"))]
    path_fast_misses: AtomicU32,
}

impl RouteScopedPlanCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            cache: RwLock::new(RoutePlanCacheInner::new(capacity)),
            #[cfg(not(target_arch = "wasm32"))]
            path_fast_misses: AtomicU32::new(0),
        }
    }

    pub(crate) fn get_or_init(
        &self,
        protocol: &Protocol,
        entry_id: &str,
        entry_slot: u32,
        request_path: &str,
    ) -> Result<Arc<ContinuationStatePlan>> {
        #[cfg(not(target_arch = "wasm32"))]
        if request_path.len() <= MAX_FAST_PATH_BYTES {
            if let Ok(guard) = self.cache.read() {
                if let Some(cached) = guard.get_by_path(request_path) {
                    mark_referenced(&cached.referenced);
                    return cached.plan.resolve().map(Arc::clone);
                }
            }
        }
        let can_reach_route = protocol.route_reachability_bits();
        let mut signature = RouteSignatureBuf::new();
        if !match_route_signature(
            protocol,
            entry_slot,
            request_path,
            can_reach_route,
            &mut signature,
        ) {
            // Wide or deep static route graph exceeding the cached signature
            // budget: compute the plan directly without pinning an oversized
            // key in the cache.
            return PreparedContinuationStatePlan::new_for_request(
                protocol,
                entry_id,
                request_path,
            )
            .resolve()
            .map(Arc::clone);
        }
        if let Ok(guard) = self.cache.read() {
            if let Some(slot) = guard.get_slot(signature.as_slice()) {
                let cached = &guard.slots[slot];
                mark_referenced(&cached.referenced);
                let resolved = cached.plan.resolve().map(Arc::clone);
                #[cfg(not(target_arch = "wasm32"))]
                if request_path.len() <= MAX_FAST_PATH_BYTES
                    && (self.path_fast_misses.fetch_add(1, Ordering::Relaxed) & 7) == 0
                {
                    drop(guard);
                    if let Ok(mut write_guard) = self.cache.try_write() {
                        if write_guard.get_slot(signature.as_slice()) == Some(slot) {
                            write_guard.record_path(request_path, slot);
                        }
                    }
                }
                return resolved;
            }
        }
        let prepared =
            PreparedContinuationStatePlan::new_for_request(protocol, entry_id, request_path);
        if let Ok(mut guard) = self.cache.write() {
            return guard.get_or_insert(request_path, signature.into_arc_slice(), prepared);
        }
        prepared.resolve().map(Arc::clone)
    }

    #[cfg(test)]
    pub(crate) fn cached_len(&self) -> usize {
        self.cache.read().map_or(0, |guard| guard.slots.len())
    }
}

// ── Shared Route Reachability Helpers ────────────────────────────────────

#[inline]
pub(super) fn bit_is_set(bits: &[u8], slot: u32) -> bool {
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
    let raw = protocol.protocol();
    let count = raw.body.slot_count();
    let mut bits = vec![0u8; count.div_ceil(8)];
    let mut reverse: Vec<Vec<u32>> = vec![Vec::new(); count];
    let mut work = Vec::new();

    for slot_idx in 0..count {
        let Ok(slot) = u32::try_from(slot_idx) else {
            break;
        };
        if (raw.body.slot_flags(slot_idx) & SLOT_FLAG_HAS_ROUTES) != 0 && set_bit(&mut bits, slot) {
            work.push(slot);
        }
        for &op in raw.body.slot_ops(slot_idx) {
            if let Some(child_slot) = static_child_fragment_slot(raw, op) {
                if let Some(parents) = reverse.get_mut(child_slot.0 as usize) {
                    parents.push(slot);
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

pub(super) fn static_child_fragment_slot(
    protocol: &CompactProtocol,
    op: CompactOp,
) -> Option<FragId> {
    match op {
        CompactOp::Component { target, .. } | CompactOp::IfCond { target, .. } => Some(target),
        CompactOp::ForLoop(idx) => protocol
            .body
            .for_loops
            .get(idx as usize)
            .map(|fl| fl.target),
        CompactOp::Attribute { operand, flags, .. }
            if (flags & ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
        {
            Some(FragId(operand))
        }
        CompactOp::AttributeExt(idx) => protocol
            .body
            .attr_ext
            .get(idx as usize)
            .filter(|ext| !ext.template.is_none())
            .map(|ext| ext.template),
        CompactOp::Boundary { idx, .. } => protocol
            .boundaries
            .get(idx as usize)
            .filter(|b| !b.fallback_frag.is_none())
            .map(|b| b.fallback_frag),
        _ => None,
    }
}

pub(super) fn route_descends_into_routes(route: &CompactRoute, can_reach_route: &[u8]) -> bool {
    if route.children_len > 0 {
        return true;
    }
    [route.content_frag, route.target_frag]
        .into_iter()
        .filter(|id| !id.is_none())
        .any(|slot| bit_is_set(can_reach_route, slot.0))
}
