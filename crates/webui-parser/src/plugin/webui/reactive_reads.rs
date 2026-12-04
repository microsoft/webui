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

/// Attach compiled hydration read plans to `protocol`, mark reads driven by
/// reactive component state, and prune plans that cannot contribute to
/// projected initial hydration.
pub fn finalize_hydration_reads(
    protocol: &mut WebUIProtocol,
    artifacts: &mut [ComponentTemplateArtifact],
) {
    if protocol.initial_state_strategy != InitialStateStrategy::Components as i32 {
        return;
    }
    let reactive = propagate_reactive_keys(protocol);
    for artifact in artifacts {
        let plan = artifact.hydration_reads.take();
        let triggers = artifact.reactive_read_triggers.take();
        if !protocol.components.contains_key(&artifact.tag_name) {
            continue;
        }
        let Some(mut plan) = plan else {
            continue;
        };
        if artifact.is_scripted {
            if let (Some(triggers), Some(keys)) = (triggers, reactive.get(&artifact.tag_name)) {
                if !keys.is_empty() {
                    triggers.apply(&mut plan, keys);
                }
            }
        }
        protocol
            .hydration_reads
            .insert(artifact.tag_name.clone(), plan);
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

impl ReactiveReadTriggers {
    pub(super) fn apply(&self, plan: &mut HydrationReadPlan, reactive_roots: &HashSet<String>) {
        let node_count = plan.nodes.len();
        if node_count == 0 {
            return;
        }
        let node_reactive = mark_reactive_nodes(plan, reactive_roots);
        let mut node_needed = vec![false; node_count];
        let (section_mountable, section_active) =
            self.propagate_mountable_sections(&node_reactive, &mut node_needed);
        for id in 0..node_count {
            let section = self.node_sections[id] as usize;
            if section_mountable[section] && self.direct_read_nodes[id] {
                node_needed[id] = true;
            }
        }
        self.propagate_active_repeat_scopes(section_active, &mut node_needed);
        let mut any_reactive = false;
        for (id, (node, needed)) in plan.nodes.iter_mut().zip(node_needed).enumerate() {
            if needed && !node_reactive[id] {
                node.reads_reactive = true;
                any_reactive = true;
            }
        }
        if any_reactive {
            propagate_reactive_reachability(plan);
        }
    }

    fn propagate_mountable_sections(
        &self,
        node_reactive: &[bool],
        node_needed: &mut [bool],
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
                .cond_nodes
                .iter()
                .any(|&node| node_reactive[node as usize])
            {
                section_active[edge.section as usize] = true;
                for &node in &edge.cond_nodes {
                    node_needed[node as usize] = true;
                }
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
        }
        for edge in &self.repeats {
            if node_reactive[edge.collection_node as usize] {
                section_active[edge.section as usize] = true;
                node_needed[edge.collection_node as usize] = true;
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
        }
        for binding in &self.mixed_bindings {
            if binding
                .nodes
                .iter()
                .any(|&node| node_reactive[node as usize])
            {
                section_active[binding.section as usize] = true;
                for &node in &binding.nodes {
                    node_needed[node as usize] = true;
                }
            }
        }

        while let Some(section) = queue.pop() {
            for &idx in &outgoing_conds[section] {
                let edge = &self.conditionals[idx];
                for &node in &edge.cond_nodes {
                    node_needed[node as usize] = true;
                }
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
            for &idx in &outgoing_repeats[section] {
                let edge = &self.repeats[idx];
                node_needed[edge.collection_node as usize] = true;
                enqueue_section(&mut section_mountable, &mut queue, edge.child_section);
            }
        }
        (section_mountable, section_active)
    }

    fn propagate_active_repeat_scopes(&self, mut active: Vec<bool>, node_needed: &mut [bool]) {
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
                node_needed[edge.item_node as usize] = true;
                let parent = edge.section as usize;
                if !std::mem::replace(&mut active[parent], true) {
                    queue.push(parent);
                }
            }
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

fn propagate_reactive_reachability(plan: &mut HydrationReadPlan) {
    let node_count = plan.nodes.len();
    let mut parents = vec![Vec::new(); node_count];
    for (id, node) in plan.nodes.iter().enumerate() {
        for edge in &node.scopes {
            parents[edge.node as usize].push(id);
        }
        for edge in &node.repeats {
            parents[edge.item as usize].push(id);
        }
    }
    let mut reaching = vec![false; node_count];
    let mut queue = Vec::new();
    for (id, node) in plan.nodes.iter().enumerate() {
        if node.reads_reactive {
            reaching[id] = true;
            queue.push(id);
        }
    }
    while let Some(id) = queue.pop() {
        for &parent in &parents[id] {
            if !std::mem::replace(&mut reaching[parent], true) {
                queue.push(parent);
            }
        }
    }
    for root in &mut plan.roots {
        root.reaches_reactive |= reaching[root.node as usize];
    }
}
