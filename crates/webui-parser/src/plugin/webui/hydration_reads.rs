// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashMap;

use super::{
    condition_plan, CompiledAttrBinding, CompiledAttrPart, CompiledRepeat, EventArg, EventBinding,
    TemplateMeta, TemplateSectionMeta,
};
use crate::{diagnostic::codes, Diagnostic, Result};
use webui_protocol::{
    HydrationReadField, HydrationReadNode, HydrationReadPath, HydrationReadPlan,
    HydrationReadRepeat, HydrationReadRoot, HydrationReadScope,
};

const MAX_PLAN_ENTRIES: usize = 262_144;

type Symbol<'a> = (usize, &'a str);

/// Build-time trigger metadata linking a component's reactive root keys,
/// event/primed reads, and child component callsites to the exact
/// `(node_id, value_index)` entries in [`HydrationReadPlan`]. Consumed during
/// build finalization and never serialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactiveReadTriggers {
    pub(super) section_count: usize,
    pub(super) node_sections: Vec<u32>,
    pub(super) section_lazy: Vec<Vec<String>>,
    pub(super) value_is_event: Vec<Vec<bool>>,
    pub(super) conditionals: Vec<ReactiveConditionalEdge>,
    pub(super) repeats: Vec<ReactiveRepeatEdge>,
    pub(super) mixed_bindings: Vec<ReactiveMixedBinding>,
    pub(super) message_nodes: Vec<u32>,
    pub(super) child_uses: Vec<ChildUseTrigger>,
    pub(super) complex_prop_reads: Vec<ReadRef>,
}

pub(super) type ReadRef = (u32, u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReactiveConditionalEdge {
    pub(super) section: u32,
    pub(super) child_section: u32,
    pub(super) cond_reads: Vec<ReadRef>,
    pub(super) is_lazy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReactiveRepeatEdge {
    pub(super) section: u32,
    pub(super) child_section: u32,
    pub(super) collection_node: u32,
    pub(super) item_node: u32,
    pub(super) key_read: Option<ReadRef>,
    pub(super) is_virtual: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReactiveMixedBinding {
    pub(super) section: u32,
    pub(super) reads: Vec<ReadRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChildUseTrigger {
    pub(super) section: u32,
    pub(super) child_tag: String,
    pub(super) bound_props: Vec<String>,
    pub(super) dynamic_props: Vec<ChildDynamicProp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChildDynamicProp {
    pub(super) prop: String,
    pub(super) reads: Vec<ReadRef>,
}

pub(super) struct CompiledHydrationReads {
    pub(super) plan: HydrationReadPlan,
    pub(super) triggers: ReactiveReadTriggers,
}

#[derive(Clone, Copy)]
struct Incoming<'a> {
    section: usize,
    repeat: Option<&'a CompiledRepeat>,
    lazy: Option<&'a str>,
}

impl<'a> Incoming<'a> {
    fn source(self, name: &'a str) -> (Symbol<'a>, Option<&'a str>) {
        if let Some(repeat) = self.repeat.filter(|repeat| repeat.item_var == name) {
            let (root, path) = split_path(&repeat.collection);
            return ((self.section, root), Some(path));
        }
        ((self.section, name), None)
    }
}

struct PendingRepeat<'a> {
    section: usize,
    child_section: usize,
    collection: &'a str,
    item_node: u32,
    key_read: Option<ReadRef>,
    is_virtual: bool,
}

struct Compiler<'a> {
    incoming: Vec<Vec<Incoming<'a>>>,
    ids: HashMap<Symbol<'a>, u32>,
    symbols: Vec<Symbol<'a>>,
    nodes: Vec<HydrationReadNode>,
    raw_value_is_event: Vec<Vec<bool>>,
    conditionals: Vec<ReactiveConditionalEdge>,
    pending_repeats: Vec<PendingRepeat<'a>>,
    mixed_bindings: Vec<ReactiveMixedBinding>,
    message_nodes: Vec<u32>,
    child_uses: Vec<ChildUseTrigger>,
    complex_prop_reads: Vec<ReadRef>,
    remaining: usize,
}

pub(super) fn compile(owner: &str, meta: &TemplateMeta) -> Result<CompiledHydrationReads> {
    let sections = || std::iter::once(&meta.root).chain(&meta.blocks);
    let mut compiler = Compiler {
        incoming: vec![Vec::new(); 1 + meta.blocks.len()],
        ids: HashMap::new(),
        symbols: Vec::new(),
        nodes: Vec::new(),
        raw_value_is_event: Vec::new(),
        conditionals: Vec::new(),
        pending_repeats: Vec::new(),
        mixed_bindings: Vec::new(),
        message_nodes: Vec::new(),
        child_uses: Vec::new(),
        complex_prop_reads: Vec::new(),
        remaining: MAX_PLAN_ENTRIES,
    };
    let lazy_ids: HashMap<_, _> = meta
        .lazy
        .iter()
        .map(|entry| (entry.block_index, entry.id.as_str()))
        .collect();
    for (index, section) in sections().enumerate() {
        for (position, (_, block)) in section.conditionals.iter().enumerate() {
            let lazy = section
                .is_lazy_condition(position)
                .then(|| lazy_ids.get(block).copied())
                .flatten();
            compiler.incoming[block + 1].push(Incoming {
                section: index,
                repeat: None,
                lazy,
            });
        }
        for repeat in &section.repeats {
            compiler.incoming[repeat.block_index + 1].push(Incoming {
                section: index,
                repeat: Some(repeat),
                lazy: None,
            });
        }
        compiler
            .add_section(index, section, &meta.blocks)
            .ok_or_else(|| limit_error(owner))?;
    }
    compiler
        .add_events(0, &meta.root_events)
        .ok_or_else(|| limit_error(owner))?;
    compiler.finish().ok_or_else(|| limit_error(owner))
}

impl<'a> Compiler<'a> {
    fn charge(&mut self) -> Option<()> {
        self.remaining = self.remaining.checked_sub(1)?;
        Some(())
    }

    fn node(&mut self, symbol: Symbol<'a>) -> Option<u32> {
        if let Some(&id) = self.ids.get(&symbol) {
            return Some(id);
        }
        self.charge()?;
        let id = u32::try_from(self.nodes.len()).ok()?;
        self.ids.insert(symbol, id);
        self.symbols.push(symbol);
        self.nodes.push(HydrationReadNode::default());
        self.raw_value_is_event.push(Vec::new());
        Some(id)
    }

    fn add_path(
        &mut self,
        symbol: Symbol<'a>,
        path: &str,
        truthy: bool,
        event: bool,
    ) -> Option<ReadRef> {
        self.charge()?;
        let id = self.node(symbol)?;
        let node = &mut self.nodes[id as usize];
        let val_idx = u32::try_from(node.values.len()).ok()?;
        node.values.push(HydrationReadPath {
            path: fields(path),
            truthy,
        });
        self.raw_value_is_event[id as usize].push(event);
        node.reads_event |= event;
        Some((id, val_idx))
    }

    fn read_ref(
        &mut self,
        section: usize,
        path: &'a str,
        truthy: bool,
        event: bool,
    ) -> Option<Option<ReadRef>> {
        if path.is_empty() {
            return Some(None);
        }
        let (root, suffix) = split_path(path);
        self.add_path((section, root), suffix, truthy, event)
            .map(Some)
    }

    fn add_events(&mut self, section: usize, events: &'a [EventBinding]) -> Option<()> {
        for (_, _, args, _) in events {
            for arg in args {
                if let EventArg::Path(path) = arg {
                    self.read_ref(section, path, false, true)?;
                }
            }
        }
        Some(())
    }

    fn add_parts(
        &mut self,
        section: usize,
        parts: &'a [CompiledAttrPart],
        reads: &mut Vec<ReadRef>,
    ) -> Option<()> {
        reads.clear();
        for part in parts {
            match part {
                CompiledAttrPart::Dynamic(path) => {
                    if let Some(read) = self.read_ref(section, path, false, false)? {
                        reads.push(read);
                    }
                }
                CompiledAttrPart::Message(msg) => {
                    for path in msg.paths() {
                        if let Some(read) = self.read_ref(section, path, false, false)? {
                            reads.push(read);
                            self.message_nodes.push(read.0);
                        }
                    }
                }
                CompiledAttrPart::Static(_) => {}
            }
        }
        if has_distinct_nodes(reads) {
            self.mixed_bindings.push(ReactiveMixedBinding {
                section: u32::try_from(section).ok()?,
                reads: reads.clone(),
            });
        }
        Some(())
    }

    fn add_condition(
        &mut self,
        section: usize,
        condition: &'a webui_protocol::ConditionExpr,
        reads_at_hydration: bool,
        reads: &mut Vec<ReadRef>,
    ) -> Option<()> {
        reads.clear();
        condition_plan::visit_read_paths(condition, |path, truthy| {
            let Some(read) = self.read_ref(section, path, truthy, reads_at_hydration) else {
                return false;
            };
            if let Some(read) = read {
                reads.push(read);
            }
            true
        })
        .then_some(())
    }

    fn add_section(
        &mut self,
        index: usize,
        section: &'a TemplateSectionMeta,
        blocks: &'a [TemplateSectionMeta],
    ) -> Option<()> {
        self.add_events(index, &section.events)?;
        let mut binding_reads = Vec::new();
        for (_, parts, _) in &section.text_runs {
            self.add_parts(index, parts, &mut binding_reads)?;
        }
        let mut attr_reads: Vec<Vec<ReadRef>> = Vec::with_capacity(section.attr_bindings.len());
        for attr in &section.attr_bindings {
            binding_reads.clear();
            match attr {
                CompiledAttrBinding::Simple { value, .. }
                | CompiledAttrBinding::NativeStringProp { value, .. } => {
                    if let Some(read) = self.read_ref(index, value, false, false)? {
                        binding_reads.push(read);
                    }
                }
                CompiledAttrBinding::Complex { value, .. } => {
                    if let Some(read) = self.read_ref(index, value, false, false)? {
                        self.complex_prop_reads.push(read);
                        binding_reads.push(read);
                    }
                }
                CompiledAttrBinding::Boolean { condition, .. } => {
                    self.add_condition(index, condition, false, &mut binding_reads)?;
                    if has_distinct_nodes(&binding_reads) {
                        self.mixed_bindings.push(ReactiveMixedBinding {
                            section: u32::try_from(index).ok()?,
                            reads: binding_reads.clone(),
                        });
                    }
                }
                CompiledAttrBinding::NativeBoolProp {
                    condition, prime, ..
                } => {
                    self.add_condition(index, condition, *prime, &mut binding_reads)?;
                    if has_distinct_nodes(&binding_reads) {
                        self.mixed_bindings.push(ReactiveMixedBinding {
                            section: u32::try_from(index).ok()?,
                            reads: binding_reads.clone(),
                        });
                    }
                }
                CompiledAttrBinding::Template { parts, .. } => {
                    self.add_parts(index, parts, &mut binding_reads)?;
                }
            }
            attr_reads.push(binding_reads.clone());
        }
        let section_u32 = u32::try_from(index).ok()?;
        for child in &section.child_uses {
            let mut dynamic_props = Vec::with_capacity(child.dynamic_props.len());
            for (prop, _, attr_idx) in &child.dynamic_props {
                if let Some(reads) = attr_reads.get(*attr_idx) {
                    if !reads.is_empty() {
                        dynamic_props.push(ChildDynamicProp {
                            prop: prop.clone(),
                            reads: reads.clone(),
                        });
                    }
                }
            }
            self.child_uses.push(ChildUseTrigger {
                section: section_u32,
                child_tag: child.tag_name.clone(),
                bound_props: child.bound_props.clone(),
                dynamic_props,
            });
        }
        for (position, (condition, block_index)) in section.conditionals.iter().enumerate() {
            let primes_empty_global = blocks
                .get(*block_index)
                .is_some_and(TemplateSectionMeta::is_empty_global_event_block);
            self.add_condition(index, condition, primes_empty_global, &mut binding_reads)?;
            self.conditionals.push(ReactiveConditionalEdge {
                section: section_u32,
                child_section: u32::try_from(block_index + 1).ok()?,
                cond_reads: binding_reads.clone(),
                is_lazy: section.is_lazy_condition(position),
            });
        }
        for (repeat_index, repeat) in section.repeats.iter().enumerate() {
            let is_virtual = section
                .virtual_plans
                .iter()
                .any(|plan| plan.repeat_index == repeat_index);
            let symbol = (repeat.block_index + 1, repeat.item_var.as_str());
            let (item_node, key_read) = if let Some(key) = &repeat.key_path {
                let read = self.add_path(symbol, key, false, is_virtual)?;
                (read.0, Some(read))
            } else {
                // The collection's positions matter even if no item fields are read.
                (self.node(symbol)?, None)
            };
            self.pending_repeats.push(PendingRepeat {
                section: index,
                child_section: repeat.block_index + 1,
                collection: repeat.collection.as_str(),
                item_node,
                key_read,
                is_virtual,
            });
        }
        for plan in &section.virtual_plans {
            if let Some(ct) = &plan.count_path {
                self.read_ref(index, ct, false, true)?;
            }
            if let Some(st) = &plan.start_path {
                self.read_ref(index, st, false, true)?;
            }
            if let Some(crate::virtual_repeat::VirtualColumns::Path(cp)) = &plan.columns {
                self.read_ref(index, cp, false, true)?;
            }
            if let Some((_, args)) = &plan.range_handler {
                for arg in args {
                    if let EventArg::Path(path) = arg {
                        self.read_ref(index, path, false, true)?;
                    }
                }
            }
            if let Some(sticky) = &plan.sticky_condition {
                if let Some(repeat) = section.repeats.get(plan.repeat_index) {
                    self.add_condition(repeat.block_index + 1, sticky, true, &mut binding_reads)?;
                }
            }
        }
        Some(())
    }

    fn finish(mut self) -> Option<CompiledHydrationReads> {
        let mut has_lazy_edges = false;
        let mut cursor = 0;
        while let Some(&(section, name)) = self.symbols.get(cursor) {
            let child = u32::try_from(cursor).ok()?;
            for index in 0..self.incoming[section].len() {
                let edge = self.incoming[section][index];
                let (symbol, collection) = edge.source(name);
                self.charge()?;
                let from = self.node(symbol)?;
                let node = &mut self.nodes[from as usize];
                if let Some(collection) = collection {
                    node.repeats.push(HydrationReadRepeat {
                        collection: fields(collection),
                        item: child,
                    });
                } else {
                    has_lazy_edges |= edge.lazy.is_some();
                    node.scopes.push(HydrationReadScope {
                        node: child,
                        lazy_fragment: edge.lazy.unwrap_or_default().to_owned(),
                    });
                }
            }
            cursor += 1;
        }
        let mut repeats = Vec::with_capacity(self.pending_repeats.len());
        for pending in &self.pending_repeats {
            let (root, _) = split_path(pending.collection);
            if let Some(&collection_node) = self.ids.get(&(pending.section, root)) {
                repeats.push(ReactiveRepeatEdge {
                    section: u32::try_from(pending.section).ok()?,
                    child_section: u32::try_from(pending.child_section).ok()?,
                    collection_node,
                    item_node: pending.item_node,
                    key_read: pending.key_read,
                    is_virtual: pending.is_virtual,
                });
            }
        }
        let section_lazy = compute_section_lazy(&self.incoming);
        let reaches_event = self.event_reachability();
        let node_sections: Vec<u32> = self
            .symbols
            .iter()
            .map(|(section, _)| u32::try_from(*section).ok())
            .collect::<Option<_>>()?;
        let mut roots: Vec<_> = self
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, (section, _))| *section == 0)
            .map(|(id, (_, name))| {
                Some(HydrationReadRoot {
                    key: (*name).to_owned(),
                    node: u32::try_from(id).ok()?,
                    reaches_event: reaches_event[id],
                })
            })
            .collect::<Option<_>>()?;
        roots.sort_unstable_by(|a, b| a.key.cmp(&b.key));

        let mut value_is_event = Vec::with_capacity(self.nodes.len());
        let mut value_remaps = Vec::with_capacity(self.nodes.len());
        for (node, raw_events) in self.nodes.iter_mut().zip(self.raw_value_is_event) {
            let (deduped_events, remap) = sort_and_dedup_values(&mut node.values, raw_events)?;
            value_is_event.push(deduped_events);
            value_remaps.push(remap);
        }
        remap_read_refs(
            &value_remaps,
            &mut self.conditionals,
            &mut repeats,
            &mut self.mixed_bindings,
            (&mut self.child_uses, &mut self.complex_prop_reads),
        );

        self.message_nodes.sort_unstable();
        self.message_nodes.dedup();
        Some(CompiledHydrationReads {
            plan: HydrationReadPlan {
                nodes: self.nodes,
                roots,
                has_lazy_edges,
            },
            triggers: ReactiveReadTriggers {
                section_count: self.incoming.len(),
                node_sections,
                section_lazy,
                value_is_event,
                conditionals: self.conditionals,
                repeats,
                mixed_bindings: self.mixed_bindings,
                message_nodes: self.message_nodes,
                child_uses: self.child_uses,
                complex_prop_reads: self.complex_prop_reads,
            },
        })
    }

    fn event_reachability(&self) -> Vec<bool> {
        let mut reaching = vec![false; self.nodes.len()];
        let mut pending = Vec::new();
        for (id, node) in self.nodes.iter().enumerate() {
            if node.reads_event {
                reaching[id] = true;
                pending.push(id);
            }
        }
        while let Some(id) = pending.pop() {
            let (section, name) = self.symbols[id];
            for edge in &self.incoming[section] {
                let (symbol, _) = edge.source(name);
                let parent = self.ids[&symbol] as usize;
                if !std::mem::replace(&mut reaching[parent], true) {
                    pending.push(parent);
                }
            }
        }
        reaching
    }
}

/// For each section, determine whether it is only reachable behind lazy
/// conditional edges, returning all alternative enclosing lazy fragment IDs
/// (sorted and deduplicated) when so. Sections reachable via any eager path
/// (including shared named repeats used both eagerly and lazily) return an
/// empty vector.
fn compute_section_lazy(incoming: &[Vec<Incoming<'_>>]) -> Vec<Vec<String>> {
    let count = incoming.len();
    let mut children = vec![Vec::new(); count];
    for (child, edges) in incoming.iter().enumerate() {
        for edge in edges {
            children[edge.section].push((child, edge.lazy));
        }
    }
    let mut eager = vec![false; count];
    let mut queue = Vec::new();
    if count > 0 {
        eager[0] = true;
        queue.push(0);
    }
    while let Some(section) = queue.pop() {
        for &(child, lazy) in &children[section] {
            if lazy.is_none() && !std::mem::replace(&mut eager[child], true) {
                queue.push(child);
            }
        }
    }
    let mut section_lazy: Vec<Vec<String>> = vec![Vec::new(); count];
    for (section, edges) in incoming.iter().enumerate() {
        if eager[section] {
            continue;
        }
        let mut added = false;
        for edge in edges {
            if let Some(id) = edge.lazy {
                if !section_lazy[section].iter().any(|existing| existing == id) {
                    section_lazy[section].push(id.to_owned());
                    added = true;
                }
            }
        }
        if added {
            queue.push(section);
        }
    }
    while let Some(section) = queue.pop() {
        let owner_lazies = section_lazy[section].clone();
        if owner_lazies.is_empty() {
            continue;
        }
        for &(child, lazy) in &children[section] {
            if eager[child] || lazy.is_some() {
                continue;
            }
            let mut changed = false;
            for id in &owner_lazies {
                if !section_lazy[child].iter().any(|existing| existing == id) {
                    section_lazy[child].push(id.clone());
                    changed = true;
                }
            }
            if changed {
                queue.push(child);
            }
        }
    }
    for gates in &mut section_lazy {
        gates.sort_unstable();
    }
    section_lazy
}

fn sort_and_dedup_values(
    values: &mut Vec<HydrationReadPath>,
    raw_events: Vec<bool>,
) -> Option<(Vec<bool>, Vec<u32>)> {
    let count = values.len();
    if count == 0 {
        return Some((Vec::new(), Vec::new()));
    }
    let mut entries: Vec<(HydrationReadPath, bool, usize)> = std::mem::take(values)
        .into_iter()
        .zip(raw_events)
        .enumerate()
        .map(|(idx, (path, is_event))| (path, is_event, idx))
        .collect();
    entries.sort_unstable_by(|a, b| {
        a.0.path
            .iter()
            .map(|field| field.key.as_str())
            .cmp(b.0.path.iter().map(|field| field.key.as_str()))
            .then_with(|| a.0.truthy.cmp(&b.0.truthy))
    });
    let mut deduped_events = Vec::with_capacity(count);
    let mut remap = vec![0u32; count];
    for (path, is_event, orig_idx) in entries {
        if values.last() == Some(&path) {
            if let Some(last_event) = deduped_events.last_mut() {
                *last_event |= is_event;
            }
            remap[orig_idx] = u32::try_from(values.len() - 1).ok()?;
        } else {
            let new_idx = u32::try_from(values.len()).ok()?;
            values.push(path);
            deduped_events.push(is_event);
            remap[orig_idx] = new_idx;
        }
    }
    Some((deduped_events, remap))
}

fn remap_read_refs(
    remaps: &[Vec<u32>],
    conditionals: &mut [ReactiveConditionalEdge],
    repeats: &mut [ReactiveRepeatEdge],
    mixed_bindings: &mut [ReactiveMixedBinding],
    (child_uses, complex_prop_reads): (&mut [ChildUseTrigger], &mut Vec<ReadRef>),
) {
    let remap_list = |list: &mut Vec<ReadRef>| {
        for (node, val) in list.iter_mut() {
            *val = remaps[*node as usize][*val as usize];
        }
        list.sort_unstable();
        list.dedup();
    };
    for cond in conditionals {
        remap_list(&mut cond.cond_reads);
    }
    for repeat in repeats {
        if let Some((node, val)) = repeat.key_read.as_mut() {
            *val = remaps[*node as usize][*val as usize];
        }
    }
    for binding in mixed_bindings {
        remap_list(&mut binding.reads);
    }
    for child in child_uses {
        for prop in &mut child.dynamic_props {
            remap_list(&mut prop.reads);
        }
    }
    remap_list(complex_prop_reads);
}

fn has_distinct_nodes(reads: &[ReadRef]) -> bool {
    let Some(&(first, _)) = reads.first() else {
        return false;
    };
    reads.iter().any(|&(node, _)| node != first)
}

fn split_path(path: &str) -> (&str, &str) {
    path.split_once('.').unwrap_or((path, ""))
}

fn fields(path: &str) -> Vec<HydrationReadField> {
    if path.is_empty() {
        return Vec::new();
    }
    path.split('.')
        .map(|key| {
            let array_index = (key.as_bytes().first().is_some_and(u8::is_ascii_digit)
                && !(key.len() > 1 && key.starts_with('0')))
            .then(|| key.parse::<u32>().ok().filter(|&index| index != u32::MAX))
            .flatten();
            HydrationReadField {
                key: key.to_owned(),
                array_index,
            }
        })
        .collect()
}

#[cold]
#[inline(never)]
fn limit_error(owner: &str) -> crate::ParserError {
    Diagnostic::error("compiled template hydration dependencies exceed the plan limit")
        .code(codes::HYDRATION_READ_LIMIT)
        .component(owner)
        .help("split the template or shared repeats into smaller components")
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn shared_repeat_read_plan_grows_with_graph_facts_not_scope_combinations() -> Result<()> {
        const DEPTH: usize = 18;
        let mut markup = String::new();
        for level in 0..DEPTH {
            let _ = write!(
                markup,
                r#"<for id="shared-{level}" each="v{level} in left{level}">"#
            );
        }
        let _ = write!(
            markup,
            r#"<button @click="{{select(v0.id, v{}.id)}}">Select</button>"#,
            DEPTH - 1
        );
        for level in (0..DEPTH).rev() {
            let _ = write!(
                markup,
                r#"</for><for id="shared-{level}" each="v{level} in right{level}" />"#,
            );
        }
        let meta =
            super::super::compile_to_metadata("test-graph", markup.as_str().into(), Vec::new())?;
        let compiled = compile("test-graph", &meta)?;
        let selected: Vec<_> = compiled
            .plan
            .roots
            .iter()
            .filter(|root| root.reaches_event)
            .map(|root| root.key.as_str())
            .collect();
        assert_eq!(selected, ["left0", "left17", "right0", "right17"]);
        assert!(compiled.plan.nodes.len() <= 4 * DEPTH * DEPTH);
        Ok(())
    }
}
