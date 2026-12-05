// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{HashMap, HashSet};

use super::hydration_reads::{ChildUseTrigger, ReactiveReadTriggers, ReactiveRepeatEdge, ReadRef};
use crate::plugin::ComponentTemplateArtifact;
use webui_protocol::{
    HydrationReadField, HydrationReadNode, HydrationReadPlan, HydrationReadRepeat,
    HydrationReadRoot, HydrationReadScope, InitialStateStrategy, StateProjectionMode,
    WebUIProtocol,
};

const MAX_NORMALIZED_PATHS: usize = 2_048;

struct ChildMeta {
    tag: String,
    section_lazy: Vec<Option<String>>,
    child_uses: Vec<ChildUseTrigger>,
}

struct ChildMount<'a> {
    child_idx: usize,
    bound_props: &'a [String],
    lazy_gate: Option<&'a str>,
}

struct StagedComponent {
    tag: String,
    is_scripted: bool,
    hydration_mode: i32,
    hydration_keys: Vec<String>,
    plan: Option<HydrationReadPlan>,
    triggers: Option<ReactiveReadTriggers>,
    select_values: Vec<Vec<bool>>,
    select_repeat_items: Vec<bool>,
    constrain_values: Vec<Vec<bool>>,
    section_mountable: Vec<bool>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum PathSeg {
    Field(String),
    AnyItem,
}

#[derive(Default)]
struct RootPathSet {
    paths: HashSet<Vec<PathSeg>>,
    any: bool,
}

impl RootPathSet {
    fn insert(&mut self, path: Vec<PathSeg>) {
        if self.any {
            return;
        }
        if self.paths.len() >= MAX_NORMALIZED_PATHS {
            self.any = true;
            self.paths.clear();
            return;
        }
        self.paths.insert(path);
    }

    fn matches_exact(&self, candidate: &[PathSeg]) -> bool {
        self.any
            || self
                .paths
                .iter()
                .any(|pattern| segments_match(pattern, candidate))
    }

    fn has_path_with_prefix(&self, prefix: &[PathSeg]) -> bool {
        self.any
            || self.paths.iter().any(|selected| {
                selected.len() >= prefix.len() && segments_match(&selected[..prefix.len()], prefix)
            })
    }
}

/// Attach compiled hydration read plans to `protocol`, prune each plan to only
/// needed event/primed reads, reactive template reads, and client-mountable
/// descendant free reads, add non-selecting `.length`/`:prop` conflict guards,
/// and drop plans that cannot contribute to projected initial hydration.
pub fn finalize_hydration_reads(
    protocol: &mut WebUIProtocol,
    artifacts: &mut [ComponentTemplateArtifact],
) {
    if protocol.initial_state_strategy != InitialStateStrategy::Components as i32 {
        return;
    }
    let mut staged = stage_components(protocol, artifacts);
    if staged.is_empty() {
        return;
    }
    let by_tag: HashMap<String, usize> = staged
        .iter()
        .enumerate()
        .map(|(idx, comp)| (comp.tag.clone(), idx))
        .collect();

    let may_trigger_nodes = propagate_may_trigger(&staged, &by_tag);
    for (idx, comp) in staged.iter_mut().enumerate() {
        if comp.is_scripted && comp.hydration_mode != StateProjectionMode::All as i32 {
            compute_component_selects(comp, &may_trigger_nodes[idx]);
        } else if comp.hydration_mode == StateProjectionMode::All as i32 {
            // Every non-root section of an All-mode component can mount client-side.
            for section in 1..comp.section_mountable.len() {
                comp.section_mountable[section] = true;
            }
        }
    }

    let original_plans: Vec<Option<HydrationReadPlan>> =
        staged.iter().map(|comp| comp.plan.clone()).collect();
    let child_metadata: Vec<Option<ChildMeta>> = staged
        .iter()
        .map(|comp| {
            comp.triggers.as_ref().map(|tr| ChildMeta {
                tag: comp.tag.clone(),
                section_lazy: tr.section_lazy.clone(),
                child_uses: tr.child_uses.clone(),
            })
        })
        .collect();
    let js_only_ds =
        merge_mountable_descendants(&mut staged, &by_tag, &original_plans, &child_metadata);
    backfill_js_only_descendant_state(protocol, &js_only_ds);

    let (length_conflicts, selected_paths) = collect_global_conflict_tables(&staged);
    for comp in &mut staged {
        if comp.hydration_mode == StateProjectionMode::All as i32 {
            continue;
        }
        apply_conflict_guards(comp, &length_conflicts, &selected_paths);
    }

    for mut comp in staged {
        if comp.hydration_mode == StateProjectionMode::All as i32 {
            continue;
        }
        let Some(mut plan) = comp.plan.take() else {
            continue;
        };
        if prune_plan(
            &mut plan,
            &comp.select_values,
            &comp.select_repeat_items,
            &comp.constrain_values,
            &comp.hydration_keys,
        ) {
            protocol.hydration_reads.insert(comp.tag, plan);
        }
    }
    protocol.retain_projected_read_plans();
}

fn stage_components(
    protocol: &WebUIProtocol,
    artifacts: &mut [ComponentTemplateArtifact],
) -> Vec<StagedComponent> {
    let mut staged = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        let plan = artifact.hydration_reads.take();
        let triggers = artifact.reactive_read_triggers.take();
        let Some(component) = protocol.components.get(&artifact.tag_name) else {
            continue;
        };
        let node_count = plan.as_ref().map_or(0, |p| p.nodes.len());
        let select_values = plan.as_ref().map_or_else(Vec::new, |p| {
            p.nodes
                .iter()
                .map(|n| vec![false; n.values.len()])
                .collect()
        });
        let constrain_values = select_values.clone();
        let section_count = triggers.as_ref().map_or(0, |tr| tr.section_count);
        staged.push(StagedComponent {
            tag: artifact.tag_name.clone(),
            is_scripted: artifact.is_scripted,
            hydration_mode: component.hydration_mode,
            hydration_keys: component.hydration_keys.clone(),
            plan,
            triggers,
            select_values,
            select_repeat_items: vec![false; node_count],
            constrain_values,
            section_mountable: vec![false; section_count],
        });
    }
    staged
}

/// Worklist fixed point computing which nodes in each component *may* change on
/// the client (either via authored hydration keys or via dynamic attributes
/// passed by any parent). Used solely to detect triggers, never to suppress
/// needed reads.
fn propagate_may_trigger(
    staged: &[StagedComponent],
    by_tag: &HashMap<String, usize>,
) -> Vec<Vec<bool>> {
    let mut reactive: Vec<Vec<bool>> = staged
        .iter()
        .map(|comp| vec![false; comp.plan.as_ref().map_or(0, |p| p.nodes.len())])
        .collect();
    let outgoing = build_child_prop_edges(staged, by_tag);
    let mut queue = seed_reactive_nodes(staged, &mut reactive);

    while let Some((comp_idx, id)) = queue.pop() {
        let Some(plan) = &staged[comp_idx].plan else {
            continue;
        };
        let node = &plan.nodes[id];
        for edge in &node.scopes {
            mark_node(&mut reactive[comp_idx], &mut queue, comp_idx, edge.node);
        }
        for edge in &node.repeats {
            mark_node(&mut reactive[comp_idx], &mut queue, comp_idx, edge.item);
        }
        for &(child_idx, prop) in &outgoing[comp_idx][id] {
            let Some(child_plan) = &staged[child_idx].plan else {
                continue;
            };
            if let Ok(pos) = child_plan
                .roots
                .binary_search_by(|r| r.key.as_str().cmp(prop))
            {
                mark_node(
                    &mut reactive[child_idx],
                    &mut queue,
                    child_idx,
                    child_plan.roots[pos].node,
                );
            }
        }
    }
    reactive
}

fn build_child_prop_edges<'a>(
    staged: &'a [StagedComponent],
    by_tag: &HashMap<String, usize>,
) -> Vec<Vec<Vec<(usize, &'a str)>>> {
    let mut outgoing: Vec<Vec<Vec<(usize, &'a str)>>> = staged
        .iter()
        .map(|comp| vec![Vec::new(); comp.plan.as_ref().map_or(0, |p| p.nodes.len())])
        .collect();
    for (comp_idx, comp) in staged.iter().enumerate() {
        let Some(triggers) = &comp.triggers else {
            continue;
        };
        for child in &triggers.child_uses {
            let Some(&child_idx) = by_tag.get(&child.child_tag) else {
                continue;
            };
            for prop in &child.dynamic_props {
                for &(node, _) in &prop.reads {
                    if let Some(slot) = outgoing[comp_idx].get_mut(node as usize) {
                        slot.push((child_idx, prop.prop.as_str()));
                    }
                }
            }
        }
    }
    outgoing
}

fn seed_reactive_nodes(
    staged: &[StagedComponent],
    reactive: &mut [Vec<bool>],
) -> Vec<(usize, usize)> {
    let mut queue = Vec::new();
    for (comp_idx, comp) in staged.iter().enumerate() {
        let Some(plan) = &comp.plan else {
            continue;
        };
        if comp.hydration_mode == StateProjectionMode::All as i32 {
            for root in &plan.roots {
                mark_node(&mut reactive[comp_idx], &mut queue, comp_idx, root.node);
            }
        } else if comp.hydration_mode == StateProjectionMode::Keys as i32 {
            for key in &comp.hydration_keys {
                if let Ok(pos) = plan.roots.binary_search_by(|r| r.key.as_str().cmp(key)) {
                    mark_node(
                        &mut reactive[comp_idx],
                        &mut queue,
                        comp_idx,
                        plan.roots[pos].node,
                    );
                }
            }
        }
    }
    queue
}

fn mark_node(flags: &mut [bool], queue: &mut Vec<(usize, usize)>, comp_idx: usize, node_id: u32) {
    let id = node_id as usize;
    if !std::mem::replace(&mut flags[id], true) {
        queue.push((comp_idx, id));
    }
}

fn compute_component_selects(comp: &mut StagedComponent, may_trigger: &[bool]) {
    let Some(triggers) = &comp.triggers else {
        return;
    };
    let node_count = comp.select_values.len();
    for (dst, src) in comp
        .select_values
        .iter_mut()
        .zip(triggers.value_is_event.iter())
    {
        dst.copy_from_slice(src);
    }

    let (section_active, mut queue) = seed_triggered_sections(
        triggers,
        may_trigger,
        &mut comp.section_mountable,
        &mut comp.select_values,
        &mut comp.select_repeat_items,
    );
    expand_mountable_sections(
        triggers,
        &mut queue,
        &mut comp.section_mountable,
        &mut comp.select_values,
        &mut comp.select_repeat_items,
    );
    for id in 0..node_count {
        if comp.section_mountable[triggers.node_sections[id] as usize] {
            comp.select_values[id].fill(true);
        }
    }
    propagate_active_repeat_scopes(
        triggers,
        section_active,
        &mut comp.select_repeat_items,
        &mut comp.select_values,
    );
}

fn seed_triggered_sections(
    triggers: &ReactiveReadTriggers,
    may_trigger: &[bool],
    section_mountable: &mut [bool],
    select_values: &mut [Vec<bool>],
    select_repeat_items: &mut [bool],
) -> (Vec<bool>, Vec<usize>) {
    let mut section_active = vec![false; triggers.section_count];
    let mut queue = Vec::new();
    for (id, events) in triggers.value_is_event.iter().enumerate() {
        if events.iter().any(|&is_event| is_event) {
            section_active[triggers.node_sections[id] as usize] = true;
        }
    }
    for edge in &triggers.conditionals {
        if edge
            .cond_reads
            .iter()
            .any(|&(node, _)| may_trigger[node as usize])
        {
            section_active[edge.section as usize] = true;
            mark_select_reads(&edge.cond_reads, select_values);
            enqueue_section(section_mountable, &mut queue, edge.child_section);
        }
    }
    for edge in &triggers.repeats {
        if may_trigger[edge.collection_node as usize] {
            section_active[edge.section as usize] = true;
            select_repeat_items[edge.item_node as usize] = true;
            if let Some((node, val)) = edge.key_read {
                select_values[node as usize][val as usize] = true;
            }
            enqueue_section(section_mountable, &mut queue, edge.child_section);
        }
    }
    for binding in &triggers.mixed_bindings {
        if binding
            .reads
            .iter()
            .any(|&(node, _)| may_trigger[node as usize])
        {
            section_active[binding.section as usize] = true;
            mark_select_reads(&binding.reads, select_values);
        }
    }
    (section_active, queue)
}

fn expand_mountable_sections(
    triggers: &ReactiveReadTriggers,
    queue: &mut Vec<usize>,
    section_mountable: &mut [bool],
    select_values: &mut [Vec<bool>],
    select_repeat_items: &mut [bool],
) {
    let mut outgoing_conds = vec![Vec::new(); triggers.section_count];
    let mut outgoing_repeats = vec![Vec::new(); triggers.section_count];
    for (idx, edge) in triggers.conditionals.iter().enumerate() {
        outgoing_conds[edge.section as usize].push(idx);
    }
    for (idx, edge) in triggers.repeats.iter().enumerate() {
        outgoing_repeats[edge.section as usize].push(idx);
    }
    while let Some(section) = queue.pop() {
        for &idx in &outgoing_conds[section] {
            let edge = &triggers.conditionals[idx];
            mark_select_reads(&edge.cond_reads, select_values);
            enqueue_section(section_mountable, queue, edge.child_section);
        }
        for &idx in &outgoing_repeats[section] {
            let edge = &triggers.repeats[idx];
            select_repeat_items[edge.item_node as usize] = true;
            if let Some((node, val)) = edge.key_read {
                select_values[node as usize][val as usize] = true;
            }
            enqueue_section(section_mountable, queue, edge.child_section);
        }
    }
}

fn mark_select_reads(reads: &[ReadRef], select_values: &mut [Vec<bool>]) {
    for &(node, val) in reads {
        select_values[node as usize][val as usize] = true;
    }
}

fn enqueue_section(visited: &mut [bool], queue: &mut Vec<usize>, section: u32) {
    let idx = section as usize;
    if !std::mem::replace(&mut visited[idx], true) {
        queue.push(idx);
    }
}

fn propagate_active_repeat_scopes(
    triggers: &ReactiveReadTriggers,
    mut active: Vec<bool>,
    select_repeat_items: &mut [bool],
    select_values: &mut [Vec<bool>],
) {
    let mut incoming_conds = vec![Vec::new(); triggers.section_count];
    let mut incoming_repeats: Vec<Vec<&ReactiveRepeatEdge>> =
        vec![Vec::new(); triggers.section_count];
    for edge in &triggers.conditionals {
        if !edge.is_lazy {
            incoming_conds[edge.child_section as usize].push(edge.section as usize);
        }
    }
    for edge in &triggers.repeats {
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
            select_repeat_items[edge.item_node as usize] = true;
            if let Some((node, val)) = edge.key_read {
                select_values[node as usize][val as usize] = true;
            }
            let parent = edge.section as usize;
            if !std::mem::replace(&mut active[parent], true) {
                queue.push(parent);
            }
        }
    }
}

type DescendantContext<'a> = (
    &'a HashMap<String, usize>,
    &'a [Option<HydrationReadPlan>],
    &'a [Option<ChildMeta>],
    &'a [Vec<String>],
);

/// Merge free non-lazy reads of client-mountable descendant components into
/// their mounting parent's `HydrationReadPlan` (gating behind the parent's
/// `lazy_fragment` when the child sits inside an `<if lazy>`). Returns any
/// JS-only `@observable` keys that must be added to a parent's `"ds"` metadata.
fn merge_mountable_descendants(
    staged: &mut [StagedComponent],
    by_tag: &HashMap<String, usize>,
    original_plans: &[Option<HydrationReadPlan>],
    child_metadata: &[Option<ChildMeta>],
) -> HashMap<String, Vec<String>> {
    let hydration_keys_by_comp: Vec<Vec<String>> = staged
        .iter()
        .map(|comp| comp.hydration_keys.clone())
        .collect();
    let mut js_only_ds: HashMap<String, Vec<String>> = HashMap::new();

    for parent_idx in 0..staged.len() {
        if !staged[parent_idx].is_scripted {
            continue;
        }
        let Some(meta) = &child_metadata[parent_idx] else {
            continue;
        };
        let mountable_children: Vec<(&ChildUseTrigger, Option<&str>)> = meta
            .child_uses
            .iter()
            .filter(|child| staged[parent_idx].section_mountable[child.section as usize])
            .map(|child| (child, meta.section_lazy[child.section as usize].as_deref()))
            .collect();
        if mountable_children.is_empty() {
            continue;
        }

        for (child, lazy_gate) in mountable_children {
            let Some(&child_idx) = by_tag.get(&child.child_tag) else {
                continue;
            };
            merge_descendant_tree(
                &mut staged[parent_idx],
                ChildMount {
                    child_idx,
                    bound_props: &child.bound_props,
                    lazy_gate,
                },
                (
                    by_tag,
                    original_plans,
                    child_metadata,
                    &hydration_keys_by_comp,
                ),
                &mut js_only_ds,
            );
        }
    }
    js_only_ds
}

fn merge_descendant_tree(
    parent: &mut StagedComponent,
    mount: ChildMount<'_>,
    (by_tag, original_plans, child_metadata, hydration_keys): DescendantContext<'_>,
    js_only_ds: &mut HashMap<String, Vec<String>>,
) {
    let merge_reads = parent.hydration_mode != StateProjectionMode::All as i32;
    let mut pending: Vec<(usize, Vec<String>)> =
        vec![(mount.child_idx, mount.bound_props.to_vec())];
    let mut seen: HashSet<(usize, Vec<String>)> = HashSet::new();

    while let Some((cur_idx, mut bound_props)) = pending.pop() {
        bound_props.sort_unstable();
        bound_props.dedup();
        if !seen.insert((cur_idx, bound_props.clone())) {
            continue;
        }
        record_unbound_hydration_keys(
            &parent.tag,
            &hydration_keys[cur_idx],
            &bound_props,
            js_only_ds,
        );
        if merge_reads {
            if let Some(child_plan) = &original_plans[cur_idx] {
                for root in &child_plan.roots {
                    if root.key != "$webui"
                        && bound_props.binary_search(&root.key).is_err()
                        && hydration_keys[cur_idx].binary_search(&root.key).is_err()
                    {
                        merge_eager_root_subgraph(parent, child_plan, root, mount.lazy_gate);
                    }
                }
            }
        }
        if let Some(cur_meta) = &child_metadata[cur_idx] {
            for grandchild in &cur_meta.child_uses {
                if cur_meta.section_lazy[grandchild.section as usize].is_none() {
                    if let Some(&gc_idx) = by_tag.get(&grandchild.child_tag) {
                        record_unbound_hydration_keys(
                            &cur_meta.tag,
                            &hydration_keys[gc_idx],
                            &grandchild.bound_props,
                            js_only_ds,
                        );
                        pending.push((gc_idx, grandchild.bound_props.clone()));
                    }
                }
            }
        }
    }
}

fn record_unbound_hydration_keys(
    parent_tag: &str,
    child_keys: &[String],
    bound_props: &[String],
    js_only_ds: &mut HashMap<String, Vec<String>>,
) {
    for key in child_keys {
        if !bound_props.iter().any(|bound| bound == key) {
            let entry = js_only_ds.entry(parent_tag.to_owned()).or_default();
            if !entry.contains(key) {
                entry.push(key.clone());
            }
        }
    }
}

/// Clone the non-lazy subgraph reachable from `child_root` in `child_plan` into
/// `parent`'s plan (optionally gated behind `lazy_gate`), marking every cloned
/// read and repeat item as selected.
fn merge_eager_root_subgraph(
    parent: &mut StagedComponent,
    child_plan: &HydrationReadPlan,
    child_root: &HydrationReadRoot,
    lazy_gate: Option<&str>,
) {
    let (order, reachable, repeat_targets) = collect_eager_subgraph(child_plan, child_root.node);
    let has_any_read = order.iter().any(|&id| {
        let node = &child_plan.nodes[id as usize];
        !node.values.is_empty() || !node.repeats.is_empty()
    });
    if !has_any_read {
        return;
    }

    let plan = parent.plan.get_or_insert_with(HydrationReadPlan::default);
    let base = plan.nodes.len();
    let Ok(base_u32) = u32::try_from(base) else {
        return;
    };
    if u32::try_from(base.saturating_add(order.len())).is_err() {
        return;
    }
    for &old_id in &order {
        let src = &child_plan.nodes[old_id as usize];
        let cloned = clone_eager_node(src, &reachable, base_u32);
        let val_count = cloned.values.len();
        plan.nodes.push(cloned);
        parent.select_values.push(vec![true; val_count]);
        parent.constrain_values.push(vec![false; val_count]);
        parent
            .select_repeat_items
            .push(repeat_targets.contains(&old_id));
    }

    let Some(parent_root_node) = ensure_parent_root(parent, &child_root.key) else {
        return;
    };
    let Some(plan) = parent.plan.as_mut() else {
        return;
    };
    if lazy_gate.is_some() {
        plan.has_lazy_edges = true;
    }
    plan.nodes[parent_root_node as usize]
        .scopes
        .push(HydrationReadScope {
            node: base_u32,
            lazy_fragment: lazy_gate.unwrap_or_default().to_owned(),
        });
}

fn collect_eager_subgraph(
    child_plan: &HydrationReadPlan,
    start: u32,
) -> (Vec<u32>, HashMap<u32, u32>, HashSet<u32>) {
    let mut reachable = HashMap::<u32, u32>::new();
    let mut order = Vec::new();
    let mut repeat_targets = HashSet::new();
    let mut stack = vec![start];
    while let Some(old_id) = stack.pop() {
        if reachable.contains_key(&old_id) {
            continue;
        }
        let Ok(local_id) = u32::try_from(order.len()) else {
            break;
        };
        reachable.insert(old_id, local_id);
        order.push(old_id);
        let node = &child_plan.nodes[old_id as usize];
        for edge in &node.scopes {
            if edge.lazy_fragment.is_empty() {
                stack.push(edge.node);
            }
        }
        for edge in &node.repeats {
            repeat_targets.insert(edge.item);
            stack.push(edge.item);
        }
    }
    (order, reachable, repeat_targets)
}

fn clone_eager_node(
    src: &HydrationReadNode,
    reachable: &HashMap<u32, u32>,
    base: u32,
) -> HydrationReadNode {
    let mut cloned = HydrationReadNode {
        values: src.values.clone(),
        repeats: Vec::with_capacity(src.repeats.len()),
        scopes: Vec::with_capacity(src.scopes.len()),
        reads_event: !src.values.is_empty(),
    };
    for edge in &src.repeats {
        if let Some(&mapped) = reachable.get(&edge.item) {
            cloned.repeats.push(HydrationReadRepeat {
                collection: edge.collection.clone(),
                item: base.saturating_add(mapped),
            });
        }
    }
    for edge in &src.scopes {
        if edge.lazy_fragment.is_empty() {
            if let Some(&mapped) = reachable.get(&edge.node) {
                cloned.scopes.push(HydrationReadScope {
                    node: base.saturating_add(mapped),
                    lazy_fragment: String::new(),
                });
            }
        }
    }
    cloned
}

fn ensure_parent_root(parent: &mut StagedComponent, key: &str) -> Option<u32> {
    let plan = parent.plan.get_or_insert_with(HydrationReadPlan::default);
    match plan.roots.binary_search_by(|r| r.key.as_str().cmp(key)) {
        Ok(pos) => Some(plan.roots[pos].node),
        Err(pos) => {
            let root_node_id = u32::try_from(plan.nodes.len()).ok()?;
            plan.nodes.push(HydrationReadNode::default());
            parent.select_values.push(Vec::new());
            parent.constrain_values.push(Vec::new());
            parent.select_repeat_items.push(false);
            plan.roots.insert(
                pos,
                HydrationReadRoot {
                    key: key.to_owned(),
                    node: root_node_id,
                    reaches_event: true,
                },
            );
            Some(root_node_id)
        }
    }
}

fn backfill_js_only_descendant_state(
    protocol: &mut WebUIProtocol,
    js_only_ds: &HashMap<String, Vec<String>>,
) {
    for (tag, keys) in js_only_ds {
        if keys.is_empty() {
            continue;
        }
        let Some(component) = protocol.components.get_mut(tag) else {
            continue;
        };
        if component.template_json.is_empty() {
            continue;
        }
        append_missing_ds_keys(&mut component.template_json, keys);
    }
}

fn append_missing_ds_keys(json: &mut String, keys: &[String]) {
    if !json.ends_with('}') {
        return;
    }
    let marker = r#","ds":["#;
    if let Some(pos) = json.find(marker) {
        let array_start = pos + marker.len();
        let Some(rel_end) = json[array_start..].find(']') else {
            return;
        };
        let array_end = array_start + rel_end;
        let existing_slice = &json[array_start..array_end];
        let mut to_add = Vec::new();
        for key in keys {
            let mut needle = String::with_capacity(key.len() + 2);
            super::emit_js_string(key, &mut needle);
            if !existing_slice.contains(&needle) {
                to_add.push(needle);
            }
        }
        if to_add.is_empty() {
            return;
        }
        let mut insertion = String::new();
        for encoded in to_add {
            if !existing_slice.is_empty() || !insertion.is_empty() {
                insertion.push(',');
            }
            insertion.push_str(&encoded);
        }
        json.insert_str(array_end, &insertion);
    } else {
        let mut sorted: Vec<&str> = keys.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        sorted.dedup();
        json.truncate(json.len() - 1);
        json.push_str(marker);
        for (i, key) in sorted.iter().enumerate() {
            if i != 0 {
                json.push(',');
            }
            super::emit_js_string(key, json);
        }
        json.push_str("]}");
    }
}

fn collect_global_conflict_tables(
    staged: &[StagedComponent],
) -> (HashMap<String, RootPathSet>, HashMap<String, RootPathSet>) {
    let mut length_conflicts: HashMap<String, RootPathSet> = HashMap::new();
    let mut selected_paths: HashMap<String, RootPathSet> = HashMap::new();

    for comp in staged {
        if comp.hydration_mode == StateProjectionMode::All as i32 {
            continue;
        }
        let Some(plan) = &comp.plan else {
            continue;
        };
        for root in &plan.roots {
            if root.key == "$webui" || comp.hydration_keys.binary_search(&root.key).is_ok() {
                continue;
            }
            record_root_selected_paths(
                comp,
                plan,
                root,
                &mut length_conflicts,
                &mut selected_paths,
            );
        }
    }
    (length_conflicts, selected_paths)
}

fn record_root_selected_paths(
    comp: &StagedComponent,
    plan: &HydrationReadPlan,
    root: &HydrationReadRoot,
    length_conflicts: &mut HashMap<String, RootPathSet>,
    selected_paths: &mut HashMap<String, RootPathSet>,
) {
    walk_root_paths(plan, root, |node_id, prefix, capped| {
        if capped {
            if comp.select_values[node_id].iter().any(|&v| v) || comp.select_repeat_items[node_id] {
                selected_paths.entry(root.key.clone()).or_default().any = true;
                if has_selected_length(&plan.nodes[node_id], &comp.select_values[node_id]) {
                    length_conflicts.entry(root.key.clone()).or_default().any = true;
                }
            }
            return;
        }
        if comp.select_repeat_items[node_id] {
            selected_paths
                .entry(root.key.clone())
                .or_default()
                .insert(prefix.to_vec());
        }
        for (val_idx, &is_sel) in comp.select_values[node_id].iter().enumerate() {
            if !is_sel {
                continue;
            }
            let full = append_fields(prefix, &plan.nodes[node_id].values[val_idx].path);
            if let Some((PathSeg::Field(last), parent_prefix)) = full.split_last() {
                if last == "length" {
                    length_conflicts
                        .entry(root.key.clone())
                        .or_default()
                        .insert(parent_prefix.to_vec());
                }
            }
            selected_paths
                .entry(root.key.clone())
                .or_default()
                .insert(full);
        }
    });
}

fn has_selected_length(node: &HydrationReadNode, selected: &[bool]) -> bool {
    node.values
        .iter()
        .zip(selected)
        .any(|(read, &sel)| sel && read.path.last().is_some_and(|field| field.key == "length"))
}

fn apply_conflict_guards(
    comp: &mut StagedComponent,
    length_conflicts: &HashMap<String, RootPathSet>,
    selected_paths: &HashMap<String, RootPathSet>,
) {
    let Some(plan) = &comp.plan else {
        return;
    };
    let complex_set: HashSet<(usize, usize)> = if comp.is_scripted {
        comp.triggers
            .as_ref()
            .map(|tr| {
                tr.complex_prop_reads
                    .iter()
                    .map(|&(n, v)| (n as usize, v as usize))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        HashSet::new()
    };

    for root in &plan.roots {
        if root.key == "$webui" || comp.hydration_keys.binary_search(&root.key).is_ok() {
            continue;
        }
        let len_set = length_conflicts.get(&root.key);
        let sel_set = (!complex_set.is_empty())
            .then(|| selected_paths.get(&root.key))
            .flatten();
        if len_set.is_none() && sel_set.is_none() {
            continue;
        }
        mark_root_conflicts(
            plan,
            root,
            (&comp.select_values, &mut comp.constrain_values),
            (len_set, sel_set),
            &complex_set,
        );
    }
}

fn mark_root_conflicts(
    plan: &HydrationReadPlan,
    root: &HydrationReadRoot,
    (select_values, constrain_values): (&[Vec<bool>], &mut [Vec<bool>]),
    (len_set, sel_set): (Option<&RootPathSet>, Option<&RootPathSet>),
    complex_set: &HashSet<(usize, usize)>,
) {
    walk_root_paths(plan, root, |node_id, prefix, capped| {
        for (val_idx, read) in plan.nodes[node_id].values.iter().enumerate() {
            if select_values[node_id][val_idx] || constrain_values[node_id][val_idx] {
                continue;
            }
            if capped {
                let len_hit =
                    len_set.is_some() && read.path.last().is_none_or(|field| field.key != "length");
                let prop_hit = sel_set.is_some() && complex_set.contains(&(node_id, val_idx));
                if len_hit || prop_hit {
                    constrain_values[node_id][val_idx] = true;
                }
                continue;
            }
            let full = append_fields(prefix, &read.path);
            let is_terminal_length =
                matches!(full.last(), Some(PathSeg::Field(k)) if k == "length");
            let len_hit = !is_terminal_length && len_set.is_some_and(|s| s.matches_exact(&full));
            let prop_hit = complex_set.contains(&(node_id, val_idx))
                && sel_set.is_some_and(|s| s.has_path_with_prefix(&full));
            if len_hit || prop_hit {
                constrain_values[node_id][val_idx] = true;
            }
        }
    });
}

/// Bounded iterative walk from `root` yielding `(node_id, normalized_prefix, capped)`.
/// Guarantees polynomial runtime even on exponential shared-repeat diamonds.
fn walk_root_paths(
    plan: &HydrationReadPlan,
    root: &HydrationReadRoot,
    mut visit: impl FnMut(usize, &[PathSeg], bool),
) {
    let mut stack: Vec<(usize, Vec<PathSeg>)> = vec![(root.node as usize, Vec::new())];
    let mut seen: HashSet<(usize, Vec<PathSeg>)> = HashSet::new();
    let mut steps = 0usize;

    while let Some((node_id, prefix)) = stack.pop() {
        steps += 1;
        if steps > MAX_NORMALIZED_PATHS {
            visit_capped_remainder(plan, node_id, &mut visit);
            return;
        }
        if !seen.insert((node_id, prefix.clone())) {
            continue;
        }
        visit(node_id, &prefix, false);
        let node = &plan.nodes[node_id];
        for edge in &node.scopes {
            stack.push((edge.node as usize, prefix.clone()));
        }
        for edge in &node.repeats {
            let mut next = append_fields(&prefix, &edge.collection);
            next.push(PathSeg::AnyItem);
            stack.push((edge.item as usize, next));
        }
    }
}

fn visit_capped_remainder(
    plan: &HydrationReadPlan,
    start: usize,
    visit: &mut impl FnMut(usize, &[PathSeg], bool),
) {
    let mut fallback = vec![start];
    let mut visited_nodes: HashSet<usize> = HashSet::new();
    while let Some(id) = fallback.pop() {
        if !visited_nodes.insert(id) {
            continue;
        }
        visit(id, &[], true);
        let node = &plan.nodes[id];
        for edge in &node.scopes {
            fallback.push(edge.node as usize);
        }
        for edge in &node.repeats {
            fallback.push(edge.item as usize);
        }
    }
}

fn append_fields(prefix: &[PathSeg], fields: &[HydrationReadField]) -> Vec<PathSeg> {
    let mut out = Vec::with_capacity(prefix.len() + fields.len());
    out.extend_from_slice(prefix);
    for field in fields {
        out.push(PathSeg::Field(field.key.clone()));
    }
    out
}

fn segments_match(a: &[PathSeg], b: &[PathSeg]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).all(|(x, y)| match (x, y) {
        (PathSeg::Field(l), PathSeg::Field(r)) => l == r,
        (PathSeg::AnyItem, PathSeg::AnyItem) => true,
        (PathSeg::AnyItem, PathSeg::Field(k)) | (PathSeg::Field(k), PathSeg::AnyItem) => {
            k.as_bytes().first().is_some_and(u8::is_ascii_digit)
        }
    })
}

/// Prune `plan` in place to only surviving selected or constrained reads, live
/// edges, and compacted node indices. Keeps `reads_event`/`reaches_event` true
/// strictly for `select` nodes/roots (never `constrain`-only nodes/roots).
fn prune_plan(
    plan: &mut HydrationReadPlan,
    select_values: &[Vec<bool>],
    select_repeat_items: &[bool],
    constrain_values: &[Vec<bool>],
    hydration_keys: &[String],
) -> bool {
    let node_count = plan.nodes.len();
    let mut direct_select = vec![false; node_count];
    let mut direct_any = vec![false; node_count];
    for (id, node) in plan.nodes.iter_mut().enumerate() {
        let sel_flags = &select_values[id];
        let con_flags = &constrain_values[id];
        let mut idx = 0usize;
        let mut has_sel = false;
        let mut has_any = false;
        node.values.retain(|_| {
            let s = sel_flags.get(idx).copied().unwrap_or(false);
            let c = con_flags.get(idx).copied().unwrap_or(false);
            idx += 1;
            has_sel |= s;
            has_any |= s || c;
            s || c
        });
        direct_select[id] = has_sel || select_repeat_items[id];
        direct_any[id] = has_any || select_repeat_items[id];
    }

    let reaches_select = backward_reachability(&plan.nodes, &direct_select);
    let reaches_any = backward_reachability(&plan.nodes, &direct_any);
    plan.roots.retain(|root| {
        reaches_any[root.node as usize]
            && root.key != "$webui"
            && hydration_keys.binary_search(&root.key).is_err()
    });
    if plan.roots.is_empty() {
        plan.nodes.clear();
        plan.has_lazy_edges = false;
        return false;
    }

    let live = forward_live_nodes(&plan.nodes, &plan.roots, &reaches_any);
    compact_plan(plan, &live, &direct_select, &reaches_select);
    !plan.roots.is_empty()
}

fn backward_reachability(nodes: &[HydrationReadNode], direct: &[bool]) -> Vec<bool> {
    let mut parents = vec![Vec::new(); nodes.len()];
    for (id, node) in nodes.iter().enumerate() {
        for edge in &node.scopes {
            parents[edge.node as usize].push(id);
        }
        for edge in &node.repeats {
            parents[edge.item as usize].push(id);
        }
    }
    let mut reaching = direct.to_vec();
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
    nodes: &[HydrationReadNode],
    roots: &[HydrationReadRoot],
    reaches_any: &[bool],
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
            if reaches_any[next] && !std::mem::replace(&mut live[next], true) {
                queue.push(next);
            }
        }
        for edge in &node.repeats {
            let next = edge.item as usize;
            if reaches_any[next] && !std::mem::replace(&mut live[next], true) {
                queue.push(next);
            }
        }
    }
    live
}

fn compact_plan(
    plan: &mut HydrationReadPlan,
    live: &[bool],
    direct_select: &[bool],
    reaches_select: &[bool],
) {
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
        node.reads_event = direct_select[old_id];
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
        let old_id = root.node as usize;
        if let Some(mapped) = remap[old_id] {
            root.node = mapped;
            root.reaches_event = reaches_select[old_id];
        }
    }
}
