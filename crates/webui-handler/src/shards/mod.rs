// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Feature-gated route-split protocol sharding types, shared global-fact
//! extraction, and route-dependency planning.

pub mod planner;
pub(crate) mod store;

use std::collections::HashMap;
use std::fmt;

use webui_protocol::shards::{
    SHARD_FLAG_CONTAINS_BOUNDARY, SHARD_FLAG_HAS_DIRECT_ROUTE, SHARD_FLAG_HAS_LAZY,
    SHARD_FLAG_HAS_OUTLET, SHARD_FLAG_REACHES_ROUTE, SHARD_FLAG_ROOT_VIRTUAL_REPEAT,
};
use webui_protocol::{
    web_ui_fragment::Fragment, CssStrategy, ShardBoundaryClass, ShardBoundaryInfo, WebUIProtocol,
};

use crate::route_handler::{analyze_boundary_body, BoundaryHydrationClass};

pub use planner::{
    plan_route_shards, FragmentLocation, GraphRecord, RouteShardPlan, ShardDirectory, ShardPlanMode,
};
pub use store::PreparedShardRoute;

/// Borrowed descriptor of one independently loadable protocol shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardRef<'a> {
    /// Dense 1-based shard identifier (`0` is reserved for the shell).
    pub id: u32,
    /// Stable lowercase shard slug (e.g. `"common"`, `"mail"`, `"overlays"`).
    pub name: &'a str,
    /// Output-root-relative POSIX path to the immutable shard binary.
    pub href: &'a str,
    /// Full `"sha256:<64-hex>"` content digest of the complete shard binary.
    pub content_hash: &'a str,
    /// Exact byte length of the shard binary.
    pub byte_length: u32,
    /// Prerequisite shard IDs in topological order (excluding implicit shell 0).
    pub depends_on: &'a [u32],
    /// Number of fragment records owned by this shard.
    pub record_count: u32,
}

/// Machine-readable error returned when rendering accesses a declared fragment
/// whose owning shard is not currently resident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingShardError {
    /// Dense 1-based owning shard identifier.
    pub shard_id: u32,
    /// Owning shard slug.
    pub shard_name: String,
    /// Output-root-relative POSIX path for the missing shard binary.
    pub href: String,
    /// Fragment ID whose body was required.
    pub fragment_id: String,
}

impl fmt::Display for MissingShardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "missing protocol shard {} (`{}` at `{}`) required for fragment `{}`",
            self.shard_id, self.shard_name, self.href, self.fragment_id
        )
    }
}

impl std::error::Error for MissingShardError {}

/// Precomputed global protocol facts derived from a finalized monolithic
/// [`WebUIProtocol`] before partitioning into shell + shards.
#[derive(Debug, Clone)]
pub struct GlobalShellFacts {
    /// Sorted global fragment IDs (index == dense global slot).
    pub sorted_ids: Vec<String>,
    /// Per-slot bitmask using `webui_protocol::shards::SHARD_FLAG_*`.
    pub slot_flags: Vec<u32>,
    /// Precomputed global streaming boundary summaries sorted by `declaration_id`.
    pub boundaries: Vec<ShardBoundaryInfo>,
    /// True when any fragment list contains a virtualized `<for>`.
    pub has_virtual_repeats: bool,
    /// True when any fragment list has a misplaced streaming root opening.
    pub misplaced_streaming_root_openings: bool,
}

/// Derive all immutable global handler facts from a finalized monolithic
/// [`WebUIProtocol`] using the exact same algorithms as runtime indexing.
#[must_use]
pub fn extract_global_shell_facts(protocol: &WebUIProtocol) -> GlobalShellFacts {
    let mut sorted_ids: Vec<String> = protocol.fragments.keys().cloned().collect();
    crate::small_sort::sort(&mut sorted_ids);

    let count = sorted_ids.len();
    let mut slot_by_id: HashMap<&str, usize> = HashMap::with_capacity(count);
    for (idx, id) in sorted_ids.iter().enumerate() {
        slot_by_id.insert(id.as_str(), idx);
    }

    let mut slot_flags = vec![0u32; count];
    let mut reverse_lazy: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut reverse_route: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut has_virtual_repeats = false;

    let uses_link_strategy = protocol_uses_link_strategy(protocol);
    let mut boundaries = Vec::new();

    for (slot, id) in sorted_ids.iter().enumerate() {
        let Some(list) = protocol.fragments.get(id.as_str()) else {
            continue;
        };
        if list.contains_boundary {
            slot_flags[slot] |= SHARD_FLAG_CONTAINS_BOUNDARY;
        }
        let frags = &list.fragments;
        for (idx, fragment) in frags.iter().enumerate() {
            match fragment.fragment.as_ref() {
                Some(Fragment::Component(comp)) => {
                    push_rev(&slot_by_id, &comp.fragment_id, slot, &mut reverse_lazy);
                    push_rev(&slot_by_id, &comp.fragment_id, slot, &mut reverse_route);
                }
                Some(Fragment::ForLoop(fl)) => {
                    if fl.virtual_config.is_some() {
                        has_virtual_repeats = true;
                    }
                    push_rev(&slot_by_id, &fl.fragment_id, slot, &mut reverse_lazy);
                    push_rev(&slot_by_id, &fl.fragment_id, slot, &mut reverse_route);
                }
                Some(Fragment::IfCond(ic)) => {
                    if ic.lazy {
                        slot_flags[slot] |= SHARD_FLAG_HAS_LAZY;
                    }
                    push_rev(&slot_by_id, &ic.fragment_id, slot, &mut reverse_lazy);
                    push_rev(&slot_by_id, &ic.fragment_id, slot, &mut reverse_route);
                }
                Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    push_rev(&slot_by_id, &attr.template, slot, &mut reverse_route);
                }
                Some(Fragment::Route(route)) => {
                    slot_flags[slot] |= SHARD_FLAG_HAS_DIRECT_ROUTE | SHARD_FLAG_REACHES_ROUTE;
                    push_route_targets_rev(&slot_by_id, route, slot, &mut reverse_lazy);
                }
                Some(Fragment::Outlet(_)) => {
                    slot_flags[slot] |= SHARD_FLAG_HAS_OUTLET;
                }
                Some(Fragment::Boundary(boundary)) => {
                    if !boundary.fallback_fragment_id.is_empty() {
                        push_rev(
                            &slot_by_id,
                            &boundary.fallback_fragment_id,
                            slot,
                            &mut reverse_route,
                        );
                    }
                    let end_idx = frags[idx + 1..]
                        .iter()
                        .position(|f| {
                            matches!(
                                f.fragment.as_ref(),
                                Some(Fragment::BoundaryEnd(bid)) if *bid == boundary.declaration_id
                            )
                        })
                        .map_or(frags.len(), |off| idx + 1 + off);
                    let (may_emit_link, class) = analyze_boundary_body(
                        protocol,
                        uses_link_strategy,
                        &frags[idx + 1..end_idx],
                    );
                    let owner_slot = slot_by_id
                        .get(boundary.owner_fragment_id.as_str())
                        .copied()
                        .unwrap_or(slot);
                    boundaries.push(ShardBoundaryInfo {
                        declaration_id: boundary.declaration_id,
                        record_slot: u32::try_from(slot).unwrap_or(u32::MAX),
                        owner_slot: u32::try_from(owner_slot).unwrap_or(u32::MAX),
                        name: boundary.name.clone(),
                        may_emit_link,
                        hydration_class: match class {
                            BoundaryHydrationClass::StaticScriptless => {
                                ShardBoundaryClass::StaticScriptless as i32
                            }
                            BoundaryHydrationClass::StaticInteractive => {
                                ShardBoundaryClass::StaticInteractive as i32
                            }
                            BoundaryHydrationClass::Conditional => {
                                ShardBoundaryClass::Conditional as i32
                            }
                        },
                    });
                }
                _ => {}
            }
        }
    }

    propagate_flag_bits(
        &mut slot_flags,
        &reverse_lazy,
        SHARD_FLAG_HAS_LAZY | SHARD_FLAG_HAS_OUTLET,
    );
    propagate_flag_bits(&mut slot_flags, &reverse_route, SHARD_FLAG_REACHES_ROUTE);

    if has_virtual_repeats {
        for (slot, id) in sorted_ids.iter().enumerate() {
            if crate::component_has_root_virtual_for(protocol, id.as_str()) {
                slot_flags[slot] |= SHARD_FLAG_ROOT_VIRTUAL_REPEAT;
            }
        }
    }

    boundaries.sort_unstable_by_key(|b| b.declaration_id);
    let misplaced_streaming_root_openings =
        crate::streaming::has_misplaced_streaming_root_openings(protocol);

    GlobalShellFacts {
        sorted_ids,
        slot_flags,
        boundaries,
        has_virtual_repeats,
        misplaced_streaming_root_openings,
    }
}

fn protocol_uses_link_strategy(protocol: &WebUIProtocol) -> bool {
    protocol.css_strategy() == CssStrategy::Link
        || protocol
            .components
            .values()
            .any(|c| protocol.component_data_css_strategy(c) == CssStrategy::Link)
        || protocol
            .style_chunks
            .iter()
            .any(|c| protocol.style_chunk_css_strategy(c) == CssStrategy::Link)
}

fn push_rev(
    slot_by_id: &HashMap<&str, usize>,
    child_id: &str,
    parent_slot: usize,
    reverse: &mut [Vec<usize>],
) {
    if let Some(&child_slot) = slot_by_id.get(child_id) {
        reverse[child_slot].push(parent_slot);
    }
}

fn push_route_targets_rev(
    slot_by_id: &HashMap<&str, usize>,
    root: &webui_protocol::WebUIFragmentRoute,
    parent_slot: usize,
    reverse: &mut [Vec<usize>],
) {
    let mut stack = vec![root];
    while let Some(route) = stack.pop() {
        if !route.fragment_id.is_empty() {
            push_rev(slot_by_id, &route.fragment_id, parent_slot, reverse);
        }
        if !route.content_fragment_id.is_empty() {
            push_rev(slot_by_id, &route.content_fragment_id, parent_slot, reverse);
        }
        stack.extend(route.children.iter());
    }
}

fn propagate_flag_bits(flags: &mut [u32], reverse: &[Vec<usize>], mask: u32) {
    let mut work: Vec<usize> = flags
        .iter()
        .enumerate()
        .filter_map(|(slot, &f)| ((f & mask) != 0).then_some(slot))
        .collect();
    while let Some(child) = work.pop() {
        let child_bits = flags[child] & mask;
        for &parent in &reverse[child] {
            let next = flags[parent] | child_bits;
            if next != flags[parent] {
                flags[parent] = next;
                work.push(parent);
            }
        }
    }
}
