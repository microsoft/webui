// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::sync::{Arc, OnceLock};
use webui_protocol::{web_ui_fragment::Fragment, WebUIFragment, WebUIProtocol, WebUiFragmentRoute};

pub(crate) const HAS_LAZY: u8 = 1;
pub(crate) const HAS_OUTLET: u8 = 2;

pub(crate) struct LazyIndex {
    pub(super) flags: Box<[u8]>,
    steps: Box<[OnceLock<Box<[Step]>>]>,
}

#[derive(Clone, Copy)]
pub(super) enum Step {
    Component {
        position: u32,
        attr_start: u32,
        attr_end: u32,
    },
    Condition(u32),
    Repeat(u32),
    Route(u32),
    Outlet,
}

impl LazyIndex {
    pub(crate) fn new(protocol: &WebUIProtocol, ids: &[Arc<str>]) -> Option<Self> {
        if !protocol.fragments.values().any(|list| {
            list.fragments.iter().any(|fragment| {
                matches!(fragment.fragment.as_ref(), Some(Fragment::IfCond(condition)) if condition.lazy)
            })
        }) {
            return None;
        }

        let count = ids.len();
        let mut flags = vec![0u8; count];
        // Flat CSR reverse-edge representation avoids `count` separate `Vec`
        // allocations during load-time flag propagation.
        let mut edges: Vec<(u32, u32)> = Vec::new();
        let mut in_degree = vec![0u32; count];
        let mut targets = Vec::new();
        for (slot, id) in ids.iter().enumerate() {
            let Some(list) = protocol.fragments.get(id.as_ref()) else {
                continue;
            };
            targets.clear();
            for fragment in &list.fragments {
                match fragment.fragment.as_ref() {
                    Some(Fragment::IfCond(condition)) => {
                        if condition.lazy {
                            flags[slot] |= HAS_LAZY;
                        }
                        targets.push(condition.fragment_id.as_str());
                    }
                    Some(Fragment::ForLoop(repeat)) => targets.push(repeat.fragment_id.as_str()),
                    Some(Fragment::Component(component)) => {
                        targets.push(component.fragment_id.as_str())
                    }
                    Some(Fragment::Route(route)) => route_targets(route, &mut targets),
                    Some(Fragment::Outlet(_)) => flags[slot] |= HAS_OUTLET,
                    _ => {}
                }
            }
            #[allow(clippy::cast_possible_truncation)]
            let parent = slot as u32;
            for target in &targets {
                if let Ok(child_idx) = ids.binary_search_by(|k| k.as_ref().cmp(*target)) {
                    #[allow(clippy::cast_possible_truncation)]
                    let child = child_idx as u32;
                    in_degree[child as usize] += 1;
                    edges.push((child, parent));
                }
            }
        }
        let mut offsets = Vec::with_capacity(count + 1);
        let mut running = 0u32;
        for &deg in &in_degree {
            offsets.push(running);
            running += deg;
        }
        offsets.push(running);
        let mut write_pos = offsets[..count].to_vec();
        let mut parents = vec![0u32; running as usize];
        for (child, parent) in edges {
            let idx = write_pos[child as usize] as usize;
            parents[idx] = parent;
            write_pos[child as usize] += 1;
        }
        drop(write_pos);
        drop(in_degree);

        propagate(&mut flags, &offsets, &parents);
        drop(offsets);
        drop(parents);

        let steps = (0..count).map(|_| OnceLock::new()).collect();
        Some(Self {
            flags: flags.into_boxed_slice(),
            steps,
        })
    }

    /// Construct a [`LazyIndex`] from precomputed global `HAS_LAZY`/`HAS_OUTLET`
    /// flags only (for zero-clone sharded protocols; per-slot steps compile lazily
    /// on first visit from the resident shard's fragment body).
    #[cfg(feature = "shards")]
    pub(crate) fn from_flags_only(flags: &[u8]) -> Self {
        let steps = (0..flags.len()).map(|_| OnceLock::new()).collect();
        Self {
            flags: flags.to_vec().into_boxed_slice(),
            steps,
        }
    }

    #[inline]
    pub(crate) fn relevant(&self, slot: usize, has_route_children: bool) -> bool {
        self.flags.get(slot).is_some_and(|&flags| {
            flags & HAS_LAZY != 0 || (has_route_children && flags & HAS_OUTLET != 0)
        })
    }

    #[inline]
    pub(super) fn steps(&self, slot: usize, fragments: &[WebUIFragment]) -> &[Step] {
        if self.flags.get(slot).copied().unwrap_or(0) == 0 {
            return &[];
        }
        let Some(cell) = self.steps.get(slot) else {
            return &[];
        };
        if let Some(steps) = cell.get() {
            return steps;
        }
        Self::init_steps_cold(cell, fragments)
    }

    #[cold]
    #[inline(never)]
    fn init_steps_cold<'a>(
        cell: &'a OnceLock<Box<[Step]>>,
        fragments: &[WebUIFragment],
    ) -> &'a [Step] {
        cell.get_or_init(|| compile_steps(fragments).into_boxed_slice())
    }
}

fn route_targets<'a>(route: &'a WebUiFragmentRoute, targets: &mut Vec<&'a str>) {
    let mut pending = vec![route];
    while let Some(route) = pending.pop() {
        targets.push(route.fragment_id.as_str());
        if !route.content_fragment_id.is_empty() {
            targets.push(route.content_fragment_id.as_str());
        }
        pending.extend(&route.children);
    }
}

fn propagate(flags: &mut [u8], offsets: &[u32], parents: &[u32]) {
    let mut pending: Vec<u32> = flags
        .iter()
        .enumerate()
        .filter_map(|(slot, &f)| {
            #[allow(clippy::cast_possible_truncation)]
            (f != 0).then_some(slot as u32)
        })
        .collect();
    while let Some(child) = pending.pop() {
        let child_flags = flags[child as usize];
        let start = offsets[child as usize] as usize;
        let end = offsets[child as usize + 1] as usize;
        for &parent in &parents[start..end] {
            let next = flags[parent as usize] | child_flags;
            if next != flags[parent as usize] {
                flags[parent as usize] = next;
                pending.push(parent);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn compile_steps(fragments: &[WebUIFragment]) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut attributes: Option<u32> = None;
    for (position, fragment) in fragments.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let pos = position as u32;
        match fragment.fragment.as_ref() {
            Some(Fragment::Attribute(attribute)) if attribute.attr_start => attributes = Some(pos),
            Some(Fragment::Component(_)) => {
                steps.push(Step::Component {
                    position: pos,
                    attr_start: attributes.take().unwrap_or(pos),
                    attr_end: pos,
                });
            }
            Some(Fragment::IfCond(_)) => steps.push(Step::Condition(pos)),
            Some(Fragment::ForLoop(_)) => steps.push(Step::Repeat(pos)),
            Some(Fragment::Route(_)) => steps.push(Step::Route(pos)),
            Some(Fragment::Outlet(_)) => steps.push(Step::Outlet),
            _ => {}
        }
    }
    steps
}
