// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compact contiguous shell directory and route-dependency planner.
//!
//! Uses the existing [`CompiledRouteIndex`] and
//! [`crate::route_matcher::match_route_shape_with_segments`] directly over
//! [`CompactProtocol::routes`] with zero `compiler-ir` runtime dependency.

use std::collections::HashMap;
use std::sync::Arc;

use webui_protocol::shards::SHARD_FLAG_CONTAINS_BOUNDARY;
use webui_protocol::{
    CompactProtocol, FragId, ProtocolShardDescriptor, ProtocolShell, ShardEdgeKind,
};

use crate::route_matcher::{
    match_route_shape_with_segments, split_request_path, CompiledRouteIndex,
};

/// Whether shard planning targets a buffered render (excluding inactive
/// `<if lazy>` bodies) or a streaming render (preflighting active route,
/// shared/overlay, and boundary-bearing `<if lazy>` bodies up front).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShardPlanMode {
    /// Buffered SSR or `render_partial`: inactive `<if lazy>` targets are
    /// omitted unless reached via another eager/active path.
    Buffered,
    /// Progressive streaming (`StreamingSession`): preflights the active route
    /// closure plus local, shared, overlay, and boundary-bearing `<if lazy>`
    /// targets without eagerly pulling unrelated workspace shards.
    Streaming,
}

/// Physical owner and dense local slot for one global fragment slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentLocation {
    /// Owning shard ID (`0` = shell, `1..=N` = loadable shard).
    pub owner: u32,
    /// Dense 0-based slot inside the owning shard's [`webui_protocol::CompactBodyBlock`].
    pub local_slot: u32,
}

/// Compact graph metadata for one global fragment slot inside [`ShardDirectory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphRecord {
    /// Start word offset into [`ShardDirectory::edge_words`] (multiple of 3).
    pub edge_start: u32,
    /// Number of words in [`ShardDirectory::edge_words`] (multiple of 3).
    pub edge_len: u32,
    /// Bitmask of `webui_protocol::shards::SHARD_FLAG_*`.
    pub flags: u32,
    /// Exact number of operations in the fragment body.
    pub fragment_count: u32,
}

/// Contiguous, zero-per-record-`Vec` decoded representation of a
/// [`ProtocolShell`]'s logical directory.
pub struct ShardDirectory {
    /// Global fragment IDs sorted lexicographically (index == global slot).
    pub fragment_ids: Box<[Arc<str>]>,
    /// Lookup from fragment ID to dense global slot.
    pub fragment_slots: HashMap<Arc<str>, u32>,
    /// Physical owner + local slot for each global slot.
    pub locations: Box<[FragmentLocation]>,
    /// Compact edge slice offsets and precomputed flags for each global slot.
    pub records: Box<[GraphRecord]>,
    /// Single contiguous buffer of packed `[position, edge_kind, operand]` triples.
    pub edge_words: Box<[u32]>,
    /// Precompiled matcher covering every authored route pattern in `shell.catalog.routes`.
    pub(crate) route_index: CompiledRouteIndex,
    /// Ordered shard descriptors (`shard_id` 1..=N).
    pub descriptors: Box<[ProtocolShardDescriptor]>,
}

impl ShardDirectory {
    /// Build the contiguous directory from a validated [`ProtocolShell`].
    #[must_use]
    pub fn from_shell(shell: &ProtocolShell) -> Self {
        let dir_len = shell.directory.len();
        let total_edge_words: usize = shell
            .directory
            .iter()
            .map(|info| info.edge_words.len())
            .sum();

        let mut fragment_ids = Vec::with_capacity(dir_len);
        let mut fragment_slots = HashMap::with_capacity(dir_len);
        let mut locations = Vec::with_capacity(dir_len);
        let mut records = Vec::with_capacity(dir_len);
        let mut edge_words = Vec::with_capacity(total_edge_words);

        for (idx, info) in shell.directory.iter().enumerate() {
            let id: Arc<str> = Arc::from(info.fragment_id.as_str());
            #[allow(clippy::cast_possible_truncation)]
            let slot = idx as u32;
            fragment_slots.insert(Arc::clone(&id), slot);
            fragment_ids.push(id);
            locations.push(FragmentLocation {
                owner: info.owner_shard,
                local_slot: info.local_slot,
            });
            #[allow(clippy::cast_possible_truncation)]
            let edge_start = edge_words.len() as u32;
            #[allow(clippy::cast_possible_truncation)]
            let edge_len = info.edge_words.len() as u32;
            edge_words.extend_from_slice(&info.edge_words);
            records.push(GraphRecord {
                edge_start,
                edge_len,
                flags: info.flags,
                fragment_count: info.fragment_count,
            });
        }

        let route_index = CompiledRouteIndex::new(&shell.catalog);

        Self {
            fragment_ids: fragment_ids.into_boxed_slice(),
            fragment_slots,
            locations: locations.into_boxed_slice(),
            records: records.into_boxed_slice(),
            edge_words: edge_words.into_boxed_slice(),
            route_index,
            descriptors: shell.shards.clone().into_boxed_slice(),
        }
    }

    /// Resolve a fragment ID to its dense global slot.
    #[inline]
    #[must_use]
    pub fn slot(&self, id: &str) -> Option<u32> {
        self.fragment_slots.get(id).copied()
    }

    /// Borrow the fragment ID string for a dense global slot.
    #[inline]
    #[must_use]
    pub fn slot_name(&self, slot: FragId) -> Option<&str> {
        self.fragment_ids.get(slot.0 as usize).map(Arc::as_ref)
    }

    /// Borrow packed edge triples `[position, kind, operand]` for `slot`.
    #[inline]
    #[must_use]
    pub fn edges(&self, slot: u32) -> &[[u32; 3]] {
        let Some(rec) = self.records.get(slot as usize) else {
            return &[];
        };
        let start = rec.edge_start as usize;
        let end = start.saturating_add(rec.edge_len as usize);
        self.edge_words
            .get(start..end)
            .map_or(&[], |s| s.as_chunks::<3>().0)
    }
}

/// Deterministic dependency-ordered shard plan for one matched route signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteShardPlan {
    /// Non-shell shard IDs required for rendering, in topological order
    /// (prerequisites before dependent route shards).
    pub required_shards: Box<[u32]>,
    /// Static route-selection signature distinguishing matched route
    /// declarations (independent of dynamic param values or query strings).
    pub route_signature: Box<[u32]>,
}

/// Frame for iterative route-aware shard dependency planning.
struct PlanFrame {
    slot: u32,
    base_segments: usize,
    /// `(children_start, children_len, consumed_segments)` into `catalog.route_children`.
    outlet_children: Option<(u32, u32, usize)>,
}

/// Plan the exact non-shell shard IDs required to render `(entry_slot, request_path)`
/// under `mode`, in topological dependency order.
#[must_use]
pub fn plan_route_shards(
    dir: &ShardDirectory,
    catalog: &CompactProtocol,
    entry_slot: u32,
    request_path: &str,
    mode: ShardPlanMode,
) -> RouteShardPlan {
    let stripped_path = request_path.split(['?', '#']).next().unwrap_or("/");
    let segments = split_request_path(stripped_path);

    let shard_count = dir.descriptors.len();
    let mut shard_needed = vec![false; shard_count + 1];
    let mut visited_slots = vec![false; dir.locations.len()];
    let mut visited_outlet: std::collections::HashSet<(u32, (u32, u32, usize))> =
        std::collections::HashSet::new();
    let mut deferred_streaming_lazy: Vec<(u32, usize)> = Vec::new();
    let mut planner = RoutePlannerState {
        dir,
        catalog,
        segments: &segments,
        signature: Vec::new(),
        stack: vec![PlanFrame {
            slot: entry_slot,
            base_segments: 0,
            outlet_children: None,
        }],
    };

    while let Some(frame) = planner.stack.pop() {
        let slot_idx = frame.slot as usize;
        let Some(loc) = dir.locations.get(slot_idx) else {
            continue;
        };
        if let Some(flag) = shard_needed.get_mut(loc.owner as usize) {
            *flag = true;
        }
        if let Some(outlet_ctx) = frame.outlet_children {
            if !visited_outlet.insert((frame.slot, outlet_ctx)) {
                continue;
            }
        } else {
            if visited_slots[slot_idx] {
                continue;
            }
            visited_slots[slot_idx] = true;
        }

        let edges = dir.edges(frame.slot);
        let mut idx = 0usize;
        while idx < edges.len() {
            let [pos, kind_u32, operand] = edges[idx];
            let kind = ShardEdgeKind::try_from(i32::try_from(kind_u32).unwrap_or(0))
                .unwrap_or(ShardEdgeKind::Unspecified);
            match kind {
                ShardEdgeKind::Route => {
                    let mut group_end = idx + 1;
                    let mut prev_pos = pos;
                    while group_end < edges.len() {
                        let [next_pos, next_kind, _] = edges[group_end];
                        if next_kind == kind_u32 && next_pos == prev_pos.saturating_add(1) {
                            prev_pos = next_pos;
                            group_end += 1;
                        } else {
                            break;
                        }
                    }
                    planner.select_from_route_edges(&edges[idx..group_end], frame.base_segments);
                    idx = group_end;
                    continue;
                }
                ShardEdgeKind::Outlet => {
                    if let Some((start, len, child_base)) = frame.outlet_children {
                        planner.select_from_child_routes(start, len, child_base);
                    }
                }
                ShardEdgeKind::LazyIf => {
                    if mode == ShardPlanMode::Streaming {
                        deferred_streaming_lazy.push((operand, frame.base_segments));
                    }
                }
                ShardEdgeKind::Component
                | ShardEdgeKind::If
                | ShardEdgeKind::For
                | ShardEdgeKind::Attribute
                | ShardEdgeKind::BoundaryFallback => {
                    // Propagate active child-route outlet context into nested layout
                    // fragments that transitively reach `<outlet />`.
                    let child_outlet = frame.outlet_children.filter(|_| {
                        dir.records.get(operand as usize).is_some_and(|r| {
                            (r.flags & webui_protocol::shards::SHARD_FLAG_HAS_OUTLET) != 0
                        })
                    });
                    planner.stack.push(PlanFrame {
                        slot: operand,
                        base_segments: frame.base_segments,
                        outlet_children: child_outlet,
                    });
                }
                ShardEdgeKind::Unspecified => {}
            }
            idx += 1;
        }
    }

    if mode == ShardPlanMode::Streaming && !deferred_streaming_lazy.is_empty() {
        expand_streaming_lazy_shards(
            dir,
            &deferred_streaming_lazy,
            &mut shard_needed,
            &mut visited_slots,
            &mut planner.stack,
        );
    }

    // Close over transitive `depends_on` prerequisites.
    for shard_id in (1..=shard_count).rev() {
        if shard_needed[shard_id] {
            if let Some(desc) = dir.descriptors.get(shard_id - 1) {
                for &dep in &desc.depends_on {
                    if let Some(flag) = shard_needed.get_mut(dep as usize) {
                        *flag = true;
                    }
                }
            }
        }
    }

    let required_shards: Vec<u32> = (1..=shard_count)
        .filter(|&id| shard_needed[id])
        .filter_map(|id| u32::try_from(id).ok())
        .collect();

    RouteShardPlan {
        required_shards: required_shards.into_boxed_slice(),
        route_signature: planner.signature.into_boxed_slice(),
    }
}

fn expand_streaming_lazy_shards(
    dir: &ShardDirectory,
    deferred: &[(u32, usize)],
    shard_needed: &mut [bool],
    visited_slots: &mut [bool],
    stack: &mut Vec<PlanFrame>,
) {
    let overlays_id = dir
        .descriptors
        .iter()
        .find(|d| d.name == "overlays")
        .map(|d| d.shard_id);
    let common_id = dir
        .descriptors
        .iter()
        .find(|d| d.name == "common")
        .map(|d| d.shard_id);
    for &(target_slot, base_segments) in deferred {
        let target_idx = target_slot as usize;
        let Some(loc) = dir.locations.get(target_idx) else {
            continue;
        };
        let has_boundary = dir
            .records
            .get(target_idx)
            .is_some_and(|r| (r.flags & SHARD_FLAG_CONTAINS_BOUNDARY) != 0);
        let owner = loc.owner;
        let is_active_or_overlay = owner == 0
            || Some(owner) == common_id
            || Some(owner) == overlays_id
            || shard_needed.get(owner as usize).copied().unwrap_or(false);
        if has_boundary || is_active_or_overlay {
            stack.push(PlanFrame {
                slot: target_slot,
                base_segments,
                outlet_children: None,
            });
        }
    }
    while let Some(frame) = stack.pop() {
        let slot_idx = frame.slot as usize;
        let Some(loc) = dir.locations.get(slot_idx) else {
            continue;
        };
        if let Some(flag) = shard_needed.get_mut(loc.owner as usize) {
            *flag = true;
        }
        if visited_slots[slot_idx] {
            continue;
        }
        visited_slots[slot_idx] = true;
        for &[_, kind_u32, operand] in dir.edges(frame.slot) {
            let kind = ShardEdgeKind::try_from(i32::try_from(kind_u32).unwrap_or(0))
                .unwrap_or(ShardEdgeKind::Unspecified);
            match kind {
                ShardEdgeKind::Component
                | ShardEdgeKind::If
                | ShardEdgeKind::For
                | ShardEdgeKind::Attribute
                | ShardEdgeKind::BoundaryFallback => {
                    stack.push(PlanFrame {
                        slot: operand,
                        base_segments: frame.base_segments,
                        outlet_children: None,
                    });
                }
                _ => {}
            }
        }
    }
}

struct RoutePlannerState<'a, 's> {
    dir: &'a ShardDirectory,
    catalog: &'a CompactProtocol,
    segments: &'s [&'s str],
    signature: Vec<u32>,
    stack: Vec<PlanFrame>,
}

impl RoutePlannerState<'_, '_> {
    fn select_from_route_edges(&mut self, group: &[[u32; 3]], base_segments: usize) {
        let mut best: Option<(usize, usize, u32)> = None;
        for &[_, _, route_idx] in group {
            let Some(route) = self.catalog.routes.get(route_idx as usize) else {
                continue;
            };
            let path = self.catalog.str(route.path);
            if let Some(shape) = match_route_shape_with_segments(
                &self.dir.route_index,
                path,
                base_segments,
                self.segments,
                route.exact(),
            ) {
                let wins = best.is_none_or(|(best_spec, _, _)| shape.specificity > best_spec);
                if wins {
                    best = Some((shape.specificity, shape.consumed_segments, route_idx));
                }
            }
        }
        if let Some((_, consumed, route_idx)) = best {
            self.signature.push(route_idx);
            self.push_matched_route(route_idx, consumed);
        }
    }

    fn select_from_child_routes(&mut self, start: u32, len: u32, base_segments: usize) {
        let s = start as usize;
        let e = s.saturating_add(len as usize);
        let Some(children) = self.catalog.route_children.get(s..e) else {
            return;
        };
        let mut best: Option<(usize, usize, u32, usize)> = None;
        for (ord, &child_idx) in children.iter().enumerate() {
            let Some(child) = self.catalog.routes.get(child_idx as usize) else {
                continue;
            };
            let path = self.catalog.str(child.path);
            if let Some(shape) = match_route_shape_with_segments(
                &self.dir.route_index,
                path,
                base_segments,
                self.segments,
                child.exact(),
            ) {
                let wins = best.is_none_or(|(best_spec, _, _, _)| shape.specificity > best_spec);
                if wins {
                    best = Some((shape.specificity, shape.consumed_segments, child_idx, ord));
                }
            }
        }
        if let Some((_, consumed, child_idx, ord)) = best {
            if let Ok(ord_u32) = u32::try_from(ord) {
                self.signature.push(ord_u32 | 0x8000_0000);
            }
            self.push_matched_route(child_idx, consumed);
        }
    }

    fn push_matched_route(&mut self, route_idx: u32, consumed_segments: usize) {
        let Some(route) = self.catalog.routes.get(route_idx as usize) else {
            return;
        };
        let child_ctx = (route.children_len > 0).then_some((
            route.children_start,
            route.children_len,
            consumed_segments,
        ));
        if !route.target_frag.is_none() {
            self.stack.push(PlanFrame {
                slot: route.target_frag.0,
                base_segments: consumed_segments,
                outlet_children: child_ctx,
            });
        }
        if !route.content_frag.is_none() {
            self.stack.push(PlanFrame {
                slot: route.content_frag.0,
                base_segments: consumed_segments,
                outlet_children: if route.target_frag.is_none() {
                    child_ctx
                } else {
                    None
                },
            });
        }
        for boundary_str in [route.pending_component, route.error_component] {
            if !boundary_str.is_empty() {
                if let Some(slot) = self.dir.slot(self.catalog.str(boundary_str)) {
                    self.stack.push(PlanFrame {
                        slot,
                        base_segments: consumed_segments,
                        outlet_children: None,
                    });
                }
            }
        }
    }
}
