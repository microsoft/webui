// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-allocation static matched-route signature computation for continuation
//! state plan caching.

use std::sync::Arc;

use webui_protocol::{web_ui_fragment::Fragment, WebUiFragmentRoute};

use super::{bit_is_set, route_descends_into_routes, static_child_fragment_id};
use crate::route_handler::Protocol;
use crate::route_renderer;
use crate::streaming::session::MAX_CONTINUATION_DEPTH;

/// Sentinel owner slot denoting a matched nested child route within its parent
/// route's `children` slice.
const NESTED_ROUTE_OWNER_SLOT: u32 = u32::MAX;

/// Maximum matched route selections stored in a cached signature before
/// falling back to uncached plan preparation for wide, shallow graphs.
pub(super) const MAX_CACHED_SIGNATURE_SELECTIONS: usize = 256;

/// Maximum fragment visits allowed while building a cached signature before
/// falling back to uncached plan preparation for wide, shallow graphs.
const MAX_ROUTE_SIGNATURE_VISITS: usize = 4_096;

/// One static `<route>` selection recorded in deterministic walk order,
/// including its incoming and outgoing route-base segment counts so shared
/// routed fragments visited under distinct bases never collide in cache.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) struct RouteSelectionKey {
    owner_slot: u32,
    index: u32,
    base_segments: usize,
    next_base_segments: usize,
}

/// Stack-inline signature buffer avoiding heap allocation on cache hits for
/// typical route chains (up to 8 matched route levels).
pub(super) struct RouteSignatureBuf {
    inline: [RouteSelectionKey; 8],
    len: usize,
    overflow: Vec<RouteSelectionKey>,
}

impl RouteSignatureBuf {
    pub(super) const fn new() -> Self {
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

    /// Push a selection, returning `false` if the signature reached the cache
    /// size cap.
    fn try_push(&mut self, key: RouteSelectionKey) -> bool {
        if self.as_slice().len() >= MAX_CACHED_SIGNATURE_SELECTIONS {
            return false;
        }
        if self.overflow.is_empty() && self.len < self.inline.len() {
            self.inline[self.len] = key;
            self.len += 1;
            return true;
        }
        if self.overflow.is_empty() {
            self.overflow.reserve(self.inline.len() * 2);
            self.overflow.extend_from_slice(&self.inline[..self.len]);
        }
        self.overflow.push(key);
        true
    }

    pub(super) fn as_slice(&self) -> &[RouteSelectionKey] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }

    pub(super) fn into_arc_slice(self) -> Arc<[RouteSelectionKey]> {
        if self.overflow.is_empty() {
            Arc::from(&self.inline[..self.len])
        } else {
            Arc::from(self.overflow.into_boxed_slice())
        }
    }
}

/// Stack-inline request-path segment splitter avoiding heap allocation for
/// typical URLs (up to 16 path segments).
pub(super) struct PathSegmentsBuf<'a> {
    inline: [&'a str; 16],
    len: usize,
    overflow: Vec<&'a str>,
}

impl<'a> PathSegmentsBuf<'a> {
    pub(super) fn split(path: &'a str) -> Self {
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

    pub(super) fn as_slice(&self) -> &[&'a str] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }
}

/// Stack-inline visited set for `(slot, base_segments)` during route-signature
/// matching, spilling to a sorted `Vec` only when more than 8 route-bearing
/// slots are visited.
struct SignatureVisited {
    inline: [(u32, usize); 8],
    len: usize,
    overflow: Option<Vec<(u32, usize)>>,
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
            return match set.binary_search(&item) {
                Ok(_) => false,
                Err(pos) => {
                    set.insert(pos, item);
                    true
                }
            };
        }
        if self.inline[..self.len].contains(&item) {
            return false;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = item;
            self.len += 1;
            return true;
        }
        let mut set = Vec::with_capacity(self.inline.len() * 2);
        set.extend_from_slice(&self.inline[..self.len]);
        crate::small_sort::sort(&mut set);
        let inserted = match set.binary_search(&item) {
            Ok(_) => false,
            Err(pos) => {
                set.insert(pos, item);
                true
            }
        };
        self.overflow = Some(set);
        inserted
    }
}

/// Stack-inline work stack for `(slot, base_segments, route_depth)` during
/// route-signature matching, avoiding heap allocation in the common shallow
/// router case.
pub(super) struct SignatureStack {
    inline: [(u32, usize, usize); 8],
    len: usize,
    overflow: Option<Vec<(u32, usize, usize)>>,
}

impl SignatureStack {
    pub(super) const fn with_root(slot: u32) -> Self {
        let mut inline = [(0, 0, 0); 8];
        inline[0] = (slot, 0, 0);
        Self {
            inline,
            len: 1,
            overflow: None,
        }
    }

    pub(super) fn push(&mut self, item: (u32, usize, usize)) {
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

    pub(super) fn pop(&mut self) -> Option<(u32, usize, usize)> {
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

/// Populate `signature` with the deterministic static matched-route signature
/// for `(entry_slot, request_path)` with zero heap allocations on typical
/// paths, visiting only fragments that can reach a `<route>`.
///
/// Returns `false` when the static walk exceeds the cached signature selection,
/// fragment-visit, or nesting-depth budget (`MAX_CONTINUATION_DEPTH`), so the
/// caller computes a bounded plan uncached without pinning oversized keys or
/// rejecting valid sessions whose deep routes sit behind false conditionals.
pub(super) fn match_route_signature(
    protocol: &Protocol,
    entry_slot: u32,
    request_path: &str,
    can_reach_route: &[u8],
    signature: &mut RouteSignatureBuf,
) -> bool {
    let segments_buf = PathSegmentsBuf::split(request_path);
    let request_segments = segments_buf.as_slice();
    let route_index = protocol.route_index();
    let raw = protocol.protocol();
    let mut visited = SignatureVisited::new();
    let mut stack = SignatureStack::with_root(entry_slot);
    let mut visits = 0usize;

    while let Some((slot, base_segments, route_depth)) = stack.pop() {
        if !bit_is_set(can_reach_route, slot) || !visited.insert((slot, base_segments)) {
            continue;
        }
        visits += 1;
        if visits > MAX_ROUTE_SIGNATURE_VISITS {
            return false;
        }
        let Some(id) = protocol.fragment_id(slot) else {
            continue;
        };
        let Some(list) = raw.fragments.get(id) else {
            continue;
        };
        let has_routes = usize::try_from(slot)
            .ok()
            .is_some_and(|idx| protocol.render_fragments().has_routes(idx, protocol));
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
                        let next_depth = route_depth + 1;
                        if next_depth > MAX_CONTINUATION_DEPTH {
                            return false;
                        }
                        let descends = route_descends_into_routes(protocol, route, can_reach_route);
                        let child_base = if descends {
                            route_match.consumed_segments
                        } else {
                            0
                        };
                        if let Ok(index) = u32::try_from(frag_idx) {
                            if !signature.try_push(RouteSelectionKey {
                                owner_slot: slot,
                                index,
                                base_segments,
                                next_base_segments: child_base,
                            }) {
                                return false;
                            }
                        }
                        if descends {
                            push_route_targets_for_signature(
                                protocol,
                                route,
                                (child_base, next_depth),
                                can_reach_route,
                                &mut stack,
                            );
                            if !match_nested_route_children_signature(
                                NestedSignatureCtx {
                                    protocol,
                                    request_segments,
                                    can_reach_route,
                                },
                                &route.children,
                                (child_base, next_depth),
                                (signature, &mut stack),
                            ) {
                                return false;
                            }
                        }
                    }
                }
                continue;
            }
            if let Some(child_id) = static_child_fragment_id(fragment) {
                if let Some(child_slot) = protocol.fragment_slot(child_id) {
                    if bit_is_set(can_reach_route, child_slot) {
                        stack.push((child_slot, base_segments, route_depth));
                    }
                }
            }
        }
    }

    true
}

fn push_route_targets_for_signature(
    protocol: &Protocol,
    route: &WebUiFragmentRoute,
    child_pos: (usize, usize),
    can_reach_route: &[u8],
    stack: &mut SignatureStack,
) {
    let (child_base, child_depth) = child_pos;
    for target_id in [
        route.content_fragment_id.as_str(),
        route.fragment_id.as_str(),
    ] {
        if target_id.is_empty() {
            continue;
        }
        if let Some(target_slot) = protocol.fragment_slot(target_id) {
            if bit_is_set(can_reach_route, target_slot) {
                stack.push((target_slot, child_base, child_depth));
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
    pos: (usize, usize),
    state: (&mut RouteSignatureBuf, &mut SignatureStack),
) -> bool {
    let (mut base_segments, mut route_depth) = pos;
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
        route_depth += 1;
        if route_depth > MAX_CONTINUATION_DEPTH {
            return false;
        }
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
            if !signature.try_push(RouteSelectionKey {
                owner_slot: NESTED_ROUTE_OWNER_SLOT,
                index,
                base_segments,
                next_base_segments: next_base,
            }) {
                return false;
            }
        }
        if !descends {
            break;
        }
        push_route_targets_for_signature(
            ctx.protocol,
            matched,
            (next_base, route_depth),
            ctx.can_reach_route,
            stack,
        );
        current = &matched.children;
        base_segments = next_base;
    }
    true
}
