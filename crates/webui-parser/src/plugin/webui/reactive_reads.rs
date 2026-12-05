// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{HashMap, HashSet};

use super::{
    condition_plan,
    hydration_reads::{ReactiveReadTriggers, ReactiveRepeatEdge},
};
use crate::plugin::ComponentTemplateArtifact;
use webui_protocol::{
    web_ui_fragment::Fragment, HydrationReadPlan, InitialStateStrategy, StateProjectionMode,
    WebUIFragment, WebUIProtocol,
};

struct ParentAttrEdge<'a> {
    parent: &'a str,
    child: &'a str,
    child_prop: String,
    source_roots: Vec<String>,
}

/// Attach compiled hydration read plans to `protocol`, prune each plan to only
/// event arguments and template-only reads driven by reactive component state,
/// and drop plans that cannot contribute to projected initial hydration.
pub fn finalize_hydration_reads(
    protocol: &mut WebUIProtocol,
    artifacts: &mut [ComponentTemplateArtifact],
) {
    if protocol.initial_state_strategy != InitialStateStrategy::Components as i32 {
        return;
    }
    let reactive = propagate_reactive_keys(protocol);
    let empty_keys = HashSet::new();
    let mut staged: Vec<(String, HydrationReadPlan, NeededReads)> = Vec::new();
    let mut length_roots: HashSet<String> = HashSet::new();

    for artifact in artifacts {
        let plan = artifact.hydration_reads.take();
        let triggers = artifact.reactive_read_triggers.take();
        let Some(component) = protocol.components.get(&artifact.tag_name) else {
            continue;
        };
        if !artifact.is_scripted || component.hydration_mode == StateProjectionMode::All as i32 {
            continue;
        }
        let (Some(plan), Some(triggers)) = (plan, triggers) else {
            continue;
        };
        let keys = reactive.get(&artifact.tag_name).unwrap_or(&empty_keys);
        let needed = triggers.compute_needed(&plan, keys);
        record_top_level_length_roots(&plan, &needed, &component.hydration_keys, &mut length_roots);
        staged.push((artifact.tag_name.clone(), plan, needed));
    }

    for (tag, mut plan, mut needed) in staged {
        let Some(component) = protocol.components.get(&tag) else {
            continue;
        };
        preserve_cross_component_length_conflicts(&plan, &length_roots, &mut needed);
        if prune_plan(&mut plan, &needed, &component.hydration_keys) {
            protocol.hydration_reads.insert(tag, plan);
        }
    }
    protocol.retain_projected_read_plans();
}

fn propagate_reactive_keys(protocol: &WebUIProtocol) -> HashMap<String, HashSet<String>> {
    let mut reactive: HashMap<String, HashSet<String>> = HashMap::new();
    for (tag, component) in &protocol.components {
        if component.hydration_mode == StateProjectionMode::Keys as i32
            && !component.hydration_keys.is_empty()
        {
            reactive.insert(
                tag.clone(),
                component.hydration_keys.iter().cloned().collect(),
            );
        }
    }
    let edges = collect_parent_attr_edges(protocol);
    if edges.is_empty() || reactive.is_empty() {
        return reactive;
    }
    loop {
        let mut changed = false;
        for edge in &edges {
            let driven = reactive
                .get(edge.parent)
                .is_some_and(|keys| edge.source_roots.iter().any(|root| keys.contains(root)));
            if driven {
                changed |= reactive
                    .entry(edge.child.to_owned())
                    .or_default()
                    .insert(edge.child_prop.clone());
            }
        }
        if !changed {
            break;
        }
    }
    reactive
}

fn collect_parent_attr_edges(protocol: &WebUIProtocol) -> Vec<ParentAttrEdge<'_>> {
    let mut edges = Vec::new();
    for parent_tag in protocol.components.keys() {
        collect_component_edges(protocol, parent_tag, &mut edges);
    }
    edges
}

type ScopeEntry<'a> = (&'a str, Vec<String>);

fn collect_component_edges<'a>(
    protocol: &'a WebUIProtocol,
    parent_tag: &'a str,
    edges: &mut Vec<ParentAttrEdge<'a>>,
) {
    let mut visited = HashSet::new();
    let mut pending: Vec<(&'a str, Vec<ScopeEntry<'a>>)> = vec![(parent_tag, Vec::new())];
    while let Some((fragment_id, scope)) = pending.pop() {
        if !visited.insert(fragment_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(fragment_id) else {
            continue;
        };
        let mut attr_start = None;
        for (pos, fragment) in list.fragments.iter().enumerate() {
            match fragment.fragment.as_ref() {
                Some(Fragment::Attribute(attr)) if attr.attr_start => {
                    attr_start = Some(pos);
                }
                Some(Fragment::Component(comp)) => {
                    if let Some(start) = attr_start.take() {
                        record_component_attr_edges(
                            protocol,
                            (parent_tag, &comp.fragment_id),
                            &list.fragments[start..pos],
                            &scope,
                            edges,
                        );
                    }
                }
                Some(Fragment::IfCond(cond)) => {
                    pending.push((&cond.fragment_id, scope.clone()));
                }
                Some(Fragment::ForLoop(repeat)) => {
                    let resolved = resolve_path_roots(&repeat.collection, &scope);
                    let mut child_scope = scope.clone();
                    child_scope.push((&repeat.item, resolved));
                    pending.push((&repeat.fragment_id, child_scope));
                }
                _ => {}
            }
        }
    }
}

fn record_component_attr_edges<'a>(
    protocol: &'a WebUIProtocol,
    (parent_tag, child_tag): (&'a str, &'a str),
    attrs: &'a [WebUIFragment],
    scope: &[ScopeEntry<'a>],
    edges: &mut Vec<ParentAttrEdge<'a>>,
) {
    for fragment in attrs {
        let Some(Fragment::Attribute(attr)) = fragment.fragment.as_ref() else {
            continue;
        };
        if attr.attr_skip || attr.raw_value {
            continue;
        }
        let mut source_roots = Vec::new();
        if !attr.value.is_empty() {
            extend_resolved_roots(&mut source_roots, &attr.value, scope);
        }
        if let Some(condition) = &attr.condition_tree {
            condition_plan::visit_read_paths(condition, |path, _| {
                extend_resolved_roots(&mut source_roots, path, scope);
                true
            });
        }
        if !attr.template.is_empty() {
            if let Some(list) = protocol.fragments.get(&attr.template) {
                for part in &list.fragments {
                    if let Some(Fragment::Signal(signal)) = part.fragment.as_ref() {
                        extend_resolved_roots(&mut source_roots, &signal.value, scope);
                    }
                }
            }
        }
        if !source_roots.is_empty() {
            let name = attr.name.strip_prefix(':').unwrap_or(&attr.name);
            edges.push(ParentAttrEdge {
                parent: parent_tag,
                child: child_tag,
                child_prop: webui_protocol::attrs::attribute_to_camel(name),
                source_roots,
            });
        }
    }
}

fn extend_resolved_roots(target: &mut Vec<String>, path: &str, scope: &[(&str, Vec<String>)]) {
    for root in resolve_path_roots(path, scope) {
        push_unique_string(target, root);
    }
}

fn resolve_path_roots(path: &str, scope: &[(&str, Vec<String>)]) -> Vec<String> {
    let root = path.split('.').next().unwrap_or("");
    if root.is_empty() {
        return Vec::new();
    }
    if let Some((_, mapped)) = scope.iter().rev().find(|(name, _)| *name == root) {
        mapped.clone()
    } else {
        vec![root.to_owned()]
    }
}

fn push_unique_string(list: &mut Vec<String>, value: String) {
    if !list.iter().any(|existing| existing == &value) {
        list.push(value);
    }
}

struct NeededReads {
    values: Vec<Vec<bool>>,
    repeat_items: Vec<bool>,
}

impl ReactiveReadTriggers {
    fn compute_needed(
        &self,
        plan: &HydrationReadPlan,
        reactive_roots: &HashSet<String>,
    ) -> NeededReads {
        let node_count = plan.nodes.len();
        let mut needed = NeededReads {
            values: self.value_is_event.clone(),
            repeat_items: vec![false; node_count],
        };
        if node_count == 0 {
            return needed;
        }
        let node_reactive = mark_reactive_nodes(plan, reactive_roots);
        let (section_mountable, mut section_active) =
            self.propagate_mountable_sections(&node_reactive, &mut needed);
        for (id, events) in self.value_is_event.iter().enumerate() {
            if events.iter().any(|&is_event| is_event) {
                section_active[self.node_sections[id] as usize] = true;
            }
        }
        for (id, needed_vals) in needed.values.iter_mut().enumerate() {
            if section_mountable[self.node_sections[id] as usize] && !node_reactive[id] {
                needed_vals.fill(true);
            }
        }
        self.propagate_active_repeat_scopes(section_active, &node_reactive, &mut needed);
        preserve_same_component_length_conflicts(plan, &mut needed);
        needed
    }

    fn propagate_mountable_sections(
        &self,
        node_reactive: &[bool],
        needed: &mut NeededReads,
    ) -> (Vec<bool>, Vec<bool>) {
        let mut outgoing_conds = vec![Vec::new(); self.section_count];
        let mut outgoing_repeats = vec![Vec::new(); self.section_count];
        for (idx, edge) in self.conditionals.iter().enumerate() {
            outgoing_conds[edge.section as usize].push(idx);
        }
        for (idx, edge) in self.repeats.iter().enumerate() {
            outgoing_repeats[edge.section as usize].push(idx);
        }

        let mut section_mountable = vec![false; self.section_count];
        let mut section_active = vec![false; self.section_count];
        let mut queue = Vec::new();

        for edge in &self.conditionals {
            if edge
                .cond_reads
                .iter()
                .any(|&(node, _)| node_reactive[node as usize])
            {
                section_active[edge.section as usize] = true;
                mark_reads(&edge.cond_reads, node_reactive, needed);
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
        }
        for edge in &self.repeats {
            if node_reactive[edge.collection_node as usize] {
                section_active[edge.section as usize] = true;
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
        }
        for binding in &self.mixed_bindings {
            if binding
                .reads
                .iter()
                .any(|&(node, _)| node_reactive[node as usize])
            {
                section_active[binding.section as usize] = true;
                mark_reads(&binding.reads, node_reactive, needed);
            }
        }

        while let Some(section) = queue.pop() {
            for &idx in &outgoing_conds[section] {
                let edge = &self.conditionals[idx];
                mark_reads(&edge.cond_reads, node_reactive, needed);
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
            for &idx in &outgoing_repeats[section] {
                let edge = &self.repeats[idx];
                if !node_reactive[edge.item_node as usize] {
                    needed.repeat_items[edge.item_node as usize] = true;
                    if let Some((node, val)) = edge.key_read {
                        needed.values[node as usize][val as usize] = true;
                    }
                }
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
        }
        (section_mountable, section_active)
    }

    fn propagate_active_repeat_scopes(
        &self,
        mut active: Vec<bool>,
        node_reactive: &[bool],
        needed: &mut NeededReads,
    ) {
        let mut incoming_conds = vec![Vec::new(); self.section_count];
        let mut incoming_repeats: Vec<Vec<&ReactiveRepeatEdge>> =
            vec![Vec::new(); self.section_count];
        for edge in &self.conditionals {
            if !edge.is_lazy {
                incoming_conds[edge.child_section as usize].push(edge.section as usize);
            }
        }
        for edge in &self.repeats {
            incoming_repeats[edge.child_section as usize].push(edge);
        }
        let mut queue: Vec<usize> = active
            .iter()
            .enumerate()
            .filter_map(|(section, &is_active)| is_active.then_some(section))
            .collect();
        while let Some(section) = queue.pop() {
            for &parent in &incoming_conds[section] {
                if !std::mem::replace(&mut active[parent], true) {
                    queue.push(parent);
                }
            }
            for edge in &incoming_repeats[section] {
                if !node_reactive[edge.item_node as usize] {
                    needed.repeat_items[edge.item_node as usize] = true;
                    if let Some((node, val)) = edge.key_read {
                        needed.values[node as usize][val as usize] = true;
                    }
                }
                let parent = edge.section as usize;
                if !std::mem::replace(&mut active[parent], true) {
                    queue.push(parent);
                }
            }
        }
    }
}

fn mark_reads(reads: &[(u32, u32)], node_reactive: &[bool], needed: &mut NeededReads) {
    for &(node, val) in reads {
        let idx = node as usize;
        if !node_reactive[idx] {
            needed.values[idx][val as usize] = true;
        }
    }
}

fn enqueue_section(visited: &mut [bool], queue: &mut Vec<usize>, section: u32) {
    let idx = section as usize;
    if !std::mem::replace(&mut visited[idx], true) {
        queue.push(idx);
    }
}

fn mark_reactive_nodes(plan: &HydrationReadPlan, reactive_roots: &HashSet<String>) -> Vec<bool> {
    let mut reactive = vec![false; plan.nodes.len()];
    let mut queue = Vec::new();
    for root in &plan.roots {
        if reactive_roots.contains(&root.key) {
            let id = root.node as usize;
            if !std::mem::replace(&mut reactive[id], true) {
                queue.push(id);
            }
        }
    }
    while let Some(id) = queue.pop() {
        let node = &plan.nodes[id];
        for edge in &node.scopes {
            let next = edge.node as usize;
            if !std::mem::replace(&mut reactive[next], true) {
                queue.push(next);
            }
        }
        for edge in &node.repeats {
            let next = edge.item as usize;
            if !std::mem::replace(&mut reactive[next], true) {
                queue.push(next);
            }
        }
    }
    reactive
}

/// If a needed read accesses `P.length`, preserve any unpruned read of `P`
/// on the same lexical value (across scope edges, including lazy scopes) so
/// long-string length compaction cannot collide with a value/truthy read of `P`.
fn preserve_same_component_length_conflicts(plan: &HydrationReadPlan, needed: &mut NeededReads) {
    let node_count = plan.nodes.len();
    let mut scope_adj = vec![Vec::new(); node_count];
    for (id, node) in plan.nodes.iter().enumerate() {
        for edge in &node.scopes {
            let child = edge.node as usize;
            scope_adj[id].push(child);
            scope_adj[child].push(id);
        }
    }
    let mut visited = vec![false; node_count];
    let mut component = Vec::new();
    let mut stack = Vec::new();
    for start in 0..node_count {
        if visited[start] {
            continue;
        }
        component.clear();
        visited[start] = true;
        stack.push(start);
        while let Some(id) = stack.pop() {
            component.push(id);
            for &next in &scope_adj[id] {
                if !std::mem::replace(&mut visited[next], true) {
                    stack.push(next);
                }
            }
        }
        let mut length_parents = Vec::new();
        for &id in &component {
            for (val_idx, &is_needed) in needed.values[id].iter().enumerate() {
                if !is_needed {
                    continue;
                }
                if let Some((last, parent)) = plan.nodes[id].values[val_idx].path.split_last() {
                    if last.key == "length" {
                        length_parents.push(parent);
                    }
                }
            }
        }
        if length_parents.is_empty() {
            continue;
        }
        for &id in &component {
            for (val_idx, read) in plan.nodes[id].values.iter().enumerate() {
                if !needed.values[id][val_idx] && length_parents.contains(&read.path.as_slice()) {
                    needed.values[id][val_idx] = true;
                }
            }
        }
    }
}

fn record_top_level_length_roots(
    plan: &HydrationReadPlan,
    needed: &NeededReads,
    hydration_keys: &[String],
    out: &mut HashSet<String>,
) {
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    for root in &plan.roots {
        if root.key == "$webui" || hydration_keys.binary_search(&root.key).is_ok() {
            continue;
        }
        visited.clear();
        stack.clear();
        stack.push(root.node as usize);
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            let has_top_length = needed.values[id].iter().enumerate().any(|(idx, &keep)| {
                keep && matches!(
                    plan.nodes[id].values[idx].path.as_slice(),
                    [field] if field.key == "length"
                )
            });
            if has_top_length {
                out.insert(root.key.clone());
                break;
            }
            for edge in &plan.nodes[id].scopes {
                stack.push(edge.node as usize);
            }
        }
    }
}

fn preserve_cross_component_length_conflicts(
    plan: &HydrationReadPlan,
    length_roots: &HashSet<String>,
    needed: &mut NeededReads,
) {
    if length_roots.is_empty() {
        return;
    }
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    for root in &plan.roots {
        if !length_roots.contains(&root.key) {
            continue;
        }
        visited.clear();
        stack.clear();
        stack.push(root.node as usize);
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            for (idx, read) in plan.nodes[id].values.iter().enumerate() {
                if read.path.is_empty() {
                    needed.values[id][idx] = true;
                }
            }
            for edge in &plan.nodes[id].scopes {
                stack.push(edge.node as usize);
            }
        }
    }
}

/// Prune `plan` in place to only surviving needed reads, live edges, and
/// compacted node indices. Returns `true` if at least one root survives.
fn prune_plan(
    plan: &mut HydrationReadPlan,
    needed: &NeededReads,
    hydration_keys: &[String],
) -> bool {
    let node_count = plan.nodes.len();
    let mut direct_need = vec![false; node_count];
    for (id, node) in plan.nodes.iter_mut().enumerate() {
        let mut keep = needed.values[id].iter();
        node.values
            .retain(|_| keep.next().copied().unwrap_or(false));
        direct_need[id] = !node.values.is_empty() || needed.repeat_items[id];
    }

    let reaches_need = backward_reachability(&plan.nodes, &direct_need);
    plan.roots.retain(|root| {
        reaches_need[root.node as usize]
            && root.key != "$webui"
            && hydration_keys.binary_search(&root.key).is_err()
    });
    if plan.roots.is_empty() {
        plan.nodes.clear();
        plan.has_lazy_edges = false;
        return false;
    }

    let live = forward_live_nodes(&plan.nodes, &plan.roots, &reaches_need);
    compact_plan(plan, &live, &direct_need);
    !plan.roots.is_empty()
}

fn backward_reachability(
    nodes: &[webui_protocol::HydrationReadNode],
    direct_need: &[bool],
) -> Vec<bool> {
    let mut parents = vec![Vec::new(); nodes.len()];
    for (id, node) in nodes.iter().enumerate() {
        for edge in &node.scopes {
            parents[edge.node as usize].push(id);
        }
        for edge in &node.repeats {
            parents[edge.item as usize].push(id);
        }
    }
    let mut reaching = direct_need.to_vec();
    let mut queue: Vec<usize> = reaching
        .iter()
        .enumerate()
        .filter_map(|(id, &hit)| hit.then_some(id))
        .collect();
    while let Some(id) = queue.pop() {
        for &parent in &parents[id] {
            if !std::mem::replace(&mut reaching[parent], true) {
                queue.push(parent);
            }
        }
    }
    reaching
}

fn forward_live_nodes(
    nodes: &[webui_protocol::HydrationReadNode],
    roots: &[webui_protocol::HydrationReadRoot],
    reaches_need: &[bool],
) -> Vec<bool> {
    let mut live = vec![false; nodes.len()];
    let mut queue = Vec::new();
    for root in roots {
        let id = root.node as usize;
        if !std::mem::replace(&mut live[id], true) {
            queue.push(id);
        }
    }
    while let Some(id) = queue.pop() {
        let node = &nodes[id];
        for edge in &node.scopes {
            let next = edge.node as usize;
            if reaches_need[next] && !std::mem::replace(&mut live[next], true) {
                queue.push(next);
            }
        }
        for edge in &node.repeats {
            let next = edge.item as usize;
            if reaches_need[next] && !std::mem::replace(&mut live[next], true) {
                queue.push(next);
            }
        }
    }
    live
}

fn compact_plan(plan: &mut HydrationReadPlan, live: &[bool], direct_need: &[bool]) {
    let mut remap = vec![None; plan.nodes.len()];
    let mut next_id = 0u32;
    for (old_id, &is_live) in live.iter().enumerate() {
        if is_live {
            remap[old_id] = Some(next_id);
            next_id += 1;
        }
    }
    let mut compacted = Vec::with_capacity(next_id as usize);
    let mut has_lazy_edges = false;
    for (old_id, mut node) in std::mem::take(&mut plan.nodes).into_iter().enumerate() {
        if remap[old_id].is_none() {
            continue;
        }
        node.reads_event = direct_need[old_id];
        node.scopes.retain_mut(|edge| {
            let Some(mapped) = remap[edge.node as usize] else {
                return false;
            };
            edge.node = mapped;
            has_lazy_edges |= !edge.lazy_fragment.is_empty();
            true
        });
        node.repeats.retain_mut(|edge| {
            let Some(mapped) = remap[edge.item as usize] else {
                return false;
            };
            edge.item = mapped;
            true
        });
        compacted.push(node);
    }
    plan.nodes = compacted;
    plan.has_lazy_edges = has_lazy_edges;
    for root in &mut plan.roots {
        if let Some(mapped) = remap[root.node as usize] {
            root.node = mapped;
            root.reaches_event = true;
        }
    }
}
