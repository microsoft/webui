// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use webui_protocol::{
    web_ui_fragment::Fragment, EntryStyleOp, FragmentList, WebUIProtocol, WebUiFragmentRoute,
};

pub(super) const HAS_LAZY: u8 = 1;
pub(super) const HAS_OUTLET: u8 = 2;
pub(super) const HAS_ENTRY_IF: u8 = 4;

pub(crate) enum CompiledEntryStyleOp {
    Units {
        owner: Arc<str>,
        start: usize,
        end: usize,
    },
    EnterIf {
        if_id: Arc<str>,
        skip_to: usize,
    },
}

pub(crate) struct LazyIndex {
    pub(super) records: Box<[RecordPlan]>,
    entry_doc_slots: Box<[bool]>,
    entry_if_targets: Box<[bool]>,
    entry_if_ids: Box<[Arc<str>]>,
    entry_style_plans: HashMap<usize, Box<[CompiledEntryStyleOp]>>,
}

pub(super) struct RecordPlan {
    pub(super) flags: u8,
    pub(super) steps: Box<[Step]>,
}

#[derive(Clone)]
pub(super) enum Step {
    Component {
        position: usize,
        attributes: Range<usize>,
    },
    Condition(usize),
    Repeat(usize),
    Route(usize),
    Outlet,
    BoundaryStart,
    BoundaryEnd,
}

impl LazyIndex {
    pub(crate) fn new(
        protocol: &WebUIProtocol,
        ids: &[Arc<str>],
        slots: &HashMap<Arc<str>, u32>,
    ) -> Option<Self> {
        // Fast zero-allocation pre-check: skip entry-document graph discovery
        // and scratch allocations completely when the protocol contains neither
        // lazy `<if>` fragments nor any prunable non-lazy `<if>` candidates.
        let mut has_any_lazy = false;
        let mut has_potential_entry_if = false;
        let style_closures_empty = protocol.style_closures.is_empty();
        for list in protocol.fragments.values() {
            for fragment in &list.fragments {
                if let Some(Fragment::IfCond(condition)) = fragment.fragment.as_ref() {
                    if condition.lazy {
                        has_any_lazy = true;
                    } else if style_closures_empty
                        || protocol.style_closures.contains_key(&condition.fragment_id)
                    {
                        has_potential_entry_if = true;
                    }
                }
            }
        }
        if !has_any_lazy && !has_potential_entry_if {
            return None;
        }

        let entry_docs = protocol.entry_document_fragments();
        let mut entry_doc_slots = vec![false; ids.len()];
        let mut in_entry_scope = vec![false; ids.len()];
        let mut entry_if_targets = vec![false; ids.len()];
        let mut entry_work: Vec<usize> = Vec::new();
        for (slot, id) in ids.iter().enumerate() {
            if entry_docs.contains(id.as_ref()) {
                entry_doc_slots[slot] = true;
                entry_work.push(slot);
            }
        }
        let mut has_any_entry_if = false;
        if has_potential_entry_if {
            while let Some(slot) = entry_work.pop() {
                if in_entry_scope[slot] {
                    continue;
                }
                in_entry_scope[slot] = true;
                let Some(list) = protocol.fragments.get(ids[slot].as_ref()) else {
                    continue;
                };
                for fragment in &list.fragments {
                    match fragment.fragment.as_ref() {
                        Some(Fragment::IfCond(condition)) => {
                            if let Some(&child) = slots.get(condition.fragment_id.as_str()) {
                                if !condition.lazy
                                    && protocol.is_prunable_entry_if(&condition.fragment_id)
                                {
                                    entry_if_targets[child as usize] = true;
                                    has_any_entry_if = true;
                                }
                                entry_work.push(child as usize);
                            }
                        }
                        Some(Fragment::ForLoop(repeat)) => {
                            if let Some(&child) = slots.get(repeat.fragment_id.as_str()) {
                                entry_work.push(child as usize);
                            }
                        }
                        Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                            if let Some(&child) = slots.get(attr.template.as_str()) {
                                entry_work.push(child as usize);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        if !has_any_lazy && !has_any_entry_if {
            return None;
        }

        let mut flags = vec![0u8; ids.len()];
        let mut entry_flags = vec![0u8; ids.len()];
        let mut reverse = vec![Vec::new(); ids.len()];
        let mut entry_reverse = vec![Vec::new(); ids.len()];
        let mut targets = Vec::new();
        for (slot, id) in ids.iter().enumerate() {
            let Some(list) = protocol.fragments.get(id.as_ref()) else {
                continue;
            };
            targets.clear();
            let slot_in_entry = in_entry_scope[slot];
            for fragment in &list.fragments {
                match fragment.fragment.as_ref() {
                    Some(Fragment::IfCond(condition)) => {
                        if condition.lazy {
                            flags[slot] |= HAS_LAZY;
                        } else if slot_in_entry
                            && protocol.is_prunable_entry_if(&condition.fragment_id)
                        {
                            entry_flags[slot] |= HAS_ENTRY_IF;
                        }
                        if slot_in_entry {
                            if let Some(&child) = slots.get(condition.fragment_id.as_str()) {
                                entry_reverse[child as usize].push(slot);
                            }
                        }
                        targets.push(condition.fragment_id.as_str());
                    }
                    Some(Fragment::ForLoop(repeat)) => {
                        if slot_in_entry {
                            if let Some(&child) = slots.get(repeat.fragment_id.as_str()) {
                                entry_reverse[child as usize].push(slot);
                            }
                        }
                        targets.push(repeat.fragment_id.as_str());
                    }
                    Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                        if slot_in_entry {
                            if let Some(&child) = slots.get(attr.template.as_str()) {
                                entry_reverse[child as usize].push(slot);
                            }
                        }
                        targets.push(attr.template.as_str());
                    }
                    Some(Fragment::Component(component)) => {
                        targets.push(component.fragment_id.as_str())
                    }
                    Some(Fragment::Route(route)) => route_targets(route, &mut targets),
                    Some(Fragment::Outlet(_)) => flags[slot] |= HAS_OUTLET,
                    _ => {}
                }
            }
            for target in &targets {
                if let Some(&child) = slots.get(*target) {
                    reverse[child as usize].push(slot);
                }
            }
        }
        propagate(&mut flags, &reverse);
        propagate(&mut entry_flags, &entry_reverse);
        for (combined, entry_only) in flags.iter_mut().zip(entry_flags) {
            *combined |= entry_only;
        }

        let mut entry_style_plans = HashMap::new();
        if has_any_entry_if && !protocol.style_closures.is_empty() {
            for (slot, id) in ids.iter().enumerate() {
                if !entry_doc_slots[slot] || flags[slot] & HAS_ENTRY_IF == 0 {
                    continue;
                }
                let plan = protocol.entry_style_plan(id.as_ref());
                if plan.is_empty() {
                    continue;
                }
                let compiled: Vec<CompiledEntryStyleOp> = plan
                    .into_iter()
                    .map(|op| match op {
                        EntryStyleOp::Units { owner, start, end } => {
                            let interned = slots
                                .get(owner)
                                .and_then(|&s| ids.get(s as usize))
                                .map_or_else(|| Arc::from(owner), Arc::clone);
                            CompiledEntryStyleOp::Units {
                                owner: interned,
                                start,
                                end,
                            }
                        }
                        EntryStyleOp::EnterIf { if_id, skip_to } => {
                            let interned = slots
                                .get(if_id)
                                .and_then(|&s| ids.get(s as usize))
                                .map_or_else(|| Arc::from(if_id), Arc::clone);
                            CompiledEntryStyleOp::EnterIf {
                                if_id: interned,
                                skip_to,
                            }
                        }
                    })
                    .collect();
                entry_style_plans.insert(slot, compiled.into_boxed_slice());
            }
        }

        let records = ids
            .iter()
            .zip(flags)
            .map(|(id, flags)| {
                let steps = protocol
                    .fragments
                    .get(id.as_ref())
                    .filter(|_| flags != 0)
                    .map_or_else(Vec::new, compile_steps);
                RecordPlan {
                    flags,
                    steps: steps.into_boxed_slice(),
                }
            })
            .collect();
        let entry_if_ids: Vec<Arc<str>> = entry_if_targets
            .iter()
            .enumerate()
            .filter(|&(_, &is_target)| is_target)
            .map(|(slot, _)| Arc::clone(&ids[slot]))
            .collect();
        Some(Self {
            records,
            entry_doc_slots: entry_doc_slots.into_boxed_slice(),
            entry_if_targets: entry_if_targets.into_boxed_slice(),
            entry_if_ids: entry_if_ids.into_boxed_slice(),
            entry_style_plans,
        })
    }

    pub(crate) fn relevant_in_scope(
        &self,
        slot: usize,
        has_route_children: bool,
        in_entry_scope: bool,
    ) -> bool {
        self.records.get(slot).is_some_and(|record| {
            record.flags & HAS_LAZY != 0
                || (in_entry_scope && record.flags & HAS_ENTRY_IF != 0)
                || (has_route_children && record.flags & HAS_OUTLET != 0)
        })
    }

    #[inline]
    pub(crate) fn is_entry_doc(&self, slot: usize) -> bool {
        self.entry_doc_slots.get(slot).copied().unwrap_or(false)
    }

    #[inline]
    pub(crate) fn entry_has_entry_ifs(&self, slot: usize) -> bool {
        self.is_entry_doc(slot)
            && self
                .records
                .get(slot)
                .is_some_and(|record| record.flags & HAS_ENTRY_IF != 0)
    }

    #[inline]
    pub(crate) fn is_entry_if(&self, slot: usize) -> bool {
        self.entry_if_targets.get(slot).copied().unwrap_or(false)
    }

    pub(crate) fn entry_if_ids(&self) -> &[Arc<str>] {
        &self.entry_if_ids
    }

    #[inline]
    pub(crate) fn entry_style_plan(&self, slot: usize) -> Option<&[CompiledEntryStyleOp]> {
        self.entry_style_plans.get(&slot).map(Box::as_ref)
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

fn propagate(flags: &mut [u8], reverse: &[Vec<usize>]) {
    let mut pending: Vec<usize> = flags
        .iter()
        .enumerate()
        .filter_map(|(slot, flags)| (*flags != 0).then_some(slot))
        .collect();
    while let Some(child) = pending.pop() {
        for &parent in &reverse[child] {
            let next = flags[parent] | flags[child];
            if next != flags[parent] {
                flags[parent] = next;
                pending.push(parent);
            }
        }
    }
}

fn compile_steps(list: &FragmentList) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut attributes = None;
    for (position, fragment) in list.fragments.iter().enumerate() {
        match fragment.fragment.as_ref() {
            Some(Fragment::Attribute(attribute)) if attribute.attr_start => {
                attributes = Some(position)
            }
            Some(Fragment::Component(_)) => {
                steps.push(Step::Component {
                    position,
                    attributes: attributes.take().unwrap_or(position)..position,
                });
            }
            Some(Fragment::IfCond(_)) => steps.push(Step::Condition(position)),
            Some(Fragment::ForLoop(_)) => steps.push(Step::Repeat(position)),
            Some(Fragment::Route(_)) => steps.push(Step::Route(position)),
            Some(Fragment::Outlet(_)) => steps.push(Step::Outlet),
            Some(Fragment::Boundary(_)) => steps.push(Step::BoundaryStart),
            Some(Fragment::BoundaryEnd(_)) => steps.push(Step::BoundaryEnd),
            _ => {}
        }
    }
    steps
}
