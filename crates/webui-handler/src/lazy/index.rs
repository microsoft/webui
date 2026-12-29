// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::sync::OnceLock;
use webui_protocol::compact::ATTR_FLAG_START;
use webui_protocol::{CompactOp, CompactProtocol};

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
    pub(crate) fn new(protocol: &CompactProtocol) -> Option<Self> {
        if !protocol
            .body
            .ops
            .iter()
            .any(|op| matches!(*op, CompactOp::IfCond { lazy: true, .. }))
        {
            return None;
        }

        let count = protocol.body.slot_count();
        let mut flags = vec![0u8; count];
        let mut edges: Vec<(u32, u32)> = Vec::new();
        let mut in_degree = vec![0u32; count];
        let mut targets = Vec::new();
        for (slot, slot_flag) in flags.iter_mut().enumerate().take(count) {
            targets.clear();
            for &op in protocol.body.slot_ops(slot) {
                match op {
                    CompactOp::IfCond { target, lazy, .. } => {
                        if lazy {
                            *slot_flag |= HAS_LAZY;
                        }
                        targets.push(target.0);
                    }
                    CompactOp::ForLoop(idx) => {
                        if let Some(fl) = protocol.body.for_loops.get(idx as usize) {
                            targets.push(fl.target.0);
                        }
                    }
                    CompactOp::Component { target, .. } => targets.push(target.0),
                    CompactOp::Route(route_idx) => route_targets(protocol, route_idx, &mut targets),
                    CompactOp::Outlet { .. } => *slot_flag |= HAS_OUTLET,
                    _ => {}
                }
            }
            #[allow(clippy::cast_possible_truncation)]
            let parent = slot as u32;
            for &child in &targets {
                if (child as usize) < count {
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
    pub(super) fn steps(
        &self,
        slot: usize,
        ops: &[CompactOp],
        attr_ext: &[webui_protocol::compact::CompactAttrExt],
    ) -> &[Step] {
        if self.flags.get(slot).copied().unwrap_or(0) == 0 {
            return &[];
        }
        let Some(cell) = self.steps.get(slot) else {
            return &[];
        };
        if let Some(steps) = cell.get() {
            return steps;
        }
        Self::init_steps_cold(cell, ops, attr_ext)
    }

    #[cold]
    #[inline(never)]
    fn init_steps_cold<'a>(
        cell: &'a OnceLock<Box<[Step]>>,
        ops: &[CompactOp],
        attr_ext: &[webui_protocol::compact::CompactAttrExt],
    ) -> &'a [Step] {
        cell.get_or_init(|| compile_steps(ops, attr_ext).into_boxed_slice())
    }
}

fn route_targets(protocol: &CompactProtocol, root_idx: u32, targets: &mut Vec<u32>) {
    let mut pending = vec![root_idx];
    while let Some(idx) = pending.pop() {
        let Some(route) = protocol.routes.get(idx as usize) else {
            continue;
        };
        if !route.target_frag.is_none() {
            targets.push(route.target_frag.0);
        }
        if !route.content_frag.is_none() {
            targets.push(route.content_frag.0);
        }
        pending.extend_from_slice(protocol.route_child_indices(route));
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
fn compile_steps(
    ops: &[CompactOp],
    attr_ext: &[webui_protocol::compact::CompactAttrExt],
) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut attributes: Option<u32> = None;
    for (position, &op) in ops.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let pos = position as u32;
        match op {
            CompactOp::Attribute { flags, .. } if (flags & ATTR_FLAG_START) != 0 => {
                attributes = Some(pos);
            }
            CompactOp::AttributeExt(idx) => {
                if attr_ext
                    .get(idx as usize)
                    .is_some_and(|ext| (ext.flags & ATTR_FLAG_START) != 0)
                {
                    attributes = Some(pos);
                }
            }
            CompactOp::Component { .. } => {
                steps.push(Step::Component {
                    position: pos,
                    attr_start: attributes.take().unwrap_or(pos),
                    attr_end: pos,
                });
            }
            CompactOp::IfCond { .. } => steps.push(Step::Condition(pos)),
            CompactOp::ForLoop(_) => steps.push(Step::Repeat(pos)),
            CompactOp::Route(_) => steps.push(Step::Route(pos)),
            CompactOp::Outlet { .. } => steps.push(Step::Outlet),
            _ => {}
        }
    }
    steps
}
