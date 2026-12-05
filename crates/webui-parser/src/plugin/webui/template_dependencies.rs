// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{BTreeSet, HashMap, HashSet};

use webui_protocol::{web_ui_fragment::Fragment, WebUIFragmentRecords};

use crate::plugin::ComponentTemplateArtifact;
use crate::{ParserError, Result};

pub(super) fn attach(
    templates: &mut [ComponentTemplateArtifact],
    fragments: &WebUIFragmentRecords,
) -> Result<()> {
    let descendant_state = compute_descendant_state_roots(templates);
    let mut known = HashSet::with_capacity(templates.len());
    let mut payloads = Vec::with_capacity(templates.len());
    let mut lazy_payloads = Vec::new();
    for template in templates {
        if template.template_json.is_empty() {
            continue;
        }
        let tag = template.tag_name.as_str();
        known.insert(tag);
        payloads.push((tag, &mut template.template_json));
        for fragment in &mut template.lazy_templates {
            known.insert(fragment.id.as_str());
            lazy_payloads.push(&mut fragment.data);
        }
    }
    if payloads.is_empty() {
        return Ok(());
    }

    let mut scratch = DependencyScratch::default();
    for (tag, json) in payloads {
        scratch.collect(fragments, &known, tag)?;
        let ds = descendant_state
            .get(tag)
            .map(Vec::as_slice)
            .unwrap_or_default();
        append_metadata(tag, json, &scratch.dependencies, ds)?;
    }
    for data in lazy_payloads {
        data.dependencies.retain(|id| known.contains(id.as_str()));
        if !data.dependencies.is_empty() {
            data.template_json.truncate(data.template_json.len() - 1);
            data.template_json.push_str(",\"d\":[");
            for (position, id) in data.dependencies.iter().enumerate() {
                if position != 0 {
                    data.template_json.push(',');
                }
                super::emit_js_string(id, &mut data.template_json);
            }
            data.template_json.push_str("]}");
        }
    }
    Ok(())
}

/// Compute the sorted free template roots that each component must capture from
/// bootstrap state and forward to client-mounted child components (inside
/// non-lazy `<if>`/`<for>` blocks, and transitively through their descendants).
fn compute_descendant_state_roots(
    templates: &[ComponentTemplateArtifact],
) -> HashMap<String, Vec<String>> {
    let by_tag: HashMap<&str, usize> = templates
        .iter()
        .enumerate()
        .map(|(idx, t)| (t.tag_name.as_str(), idx))
        .collect();
    if !templates.iter().any(|t| {
        t.reactive_read_triggers
            .as_ref()
            .is_some_and(|tr| !tr.child_uses.is_empty())
    }) {
        return HashMap::new();
    }

    // 1. Find every component that can itself be client-mounted (inside any
    //    component's dynamic block `section > 0`, including open-then-toggled
    //    `<if lazy>` blocks, and transitively through their non-lazy children).
    let mut client_mountable = vec![false; templates.len()];
    let mut queue = Vec::new();
    for template in templates {
        let Some(triggers) = &template.reactive_read_triggers else {
            continue;
        };
        for child in &triggers.child_uses {
            if child.section > 0 {
                if let Some(&idx) = by_tag.get(child.child_tag.as_str()) {
                    if !std::mem::replace(&mut client_mountable[idx], true) {
                        queue.push(idx);
                    }
                }
            }
        }
    }
    while let Some(idx) = queue.pop() {
        let Some(triggers) = &templates[idx].reactive_read_triggers else {
            continue;
        };
        for child in &triggers.child_uses {
            if triggers.section_lazy[child.section as usize].is_none() {
                if let Some(&child_idx) = by_tag.get(child.child_tag.as_str()) {
                    if !std::mem::replace(&mut client_mountable[child_idx], true) {
                        queue.push(child_idx);
                    }
                }
            }
        }
    }
    if !client_mountable.iter().any(|&m| m) {
        return HashMap::new();
    }

    // 2. Fixed-point free non-lazy template roots of each client-mountable tag.
    let mut free_roots: Vec<BTreeSet<String>> = templates
        .iter()
        .enumerate()
        .map(|(idx, t)| {
            if client_mountable[idx] {
                eager_template_roots(t)
            } else {
                BTreeSet::new()
            }
        })
        .collect();
    loop {
        let mut changed = false;
        for (idx, template) in templates.iter().enumerate() {
            if !client_mountable[idx] {
                continue;
            }
            let Some(triggers) = &template.reactive_read_triggers else {
                continue;
            };
            for child in &triggers.child_uses {
                if triggers.section_lazy[child.section as usize].is_some() {
                    continue;
                }
                let Some(&child_idx) = by_tag.get(child.child_tag.as_str()) else {
                    continue;
                };
                let additions: Vec<String> = free_roots[child_idx]
                    .iter()
                    .filter(|root| !child.bound_props.contains(*root))
                    .cloned()
                    .collect();
                for root in additions {
                    changed |= free_roots[idx].insert(root);
                }
            }
        }
        if !changed {
            break;
        }
    }

    // 3. Collect `ds` per parent component: dynamic child uses for all owners,
    //    plus root child uses for client-mountable owners.
    let mut result = HashMap::new();
    for (idx, template) in templates.iter().enumerate() {
        let Some(triggers) = &template.reactive_read_triggers else {
            continue;
        };
        let mut ds = BTreeSet::new();
        for child in &triggers.child_uses {
            if child.section == 0
                && (!client_mountable[idx]
                    || triggers.section_lazy[child.section as usize].is_some())
            {
                continue;
            }
            let Some(&child_idx) = by_tag.get(child.child_tag.as_str()) else {
                continue;
            };
            for root in &free_roots[child_idx] {
                if !child.bound_props.contains(root) {
                    ds.insert(root.clone());
                }
            }
        }
        if !ds.is_empty() {
            result.insert(template.tag_name.clone(), ds.into_iter().collect());
        }
    }
    result
}

/// Non-lazy template roots of `template` (excludes roots read exclusively
/// behind `<if lazy>` edges and reserved `$webui`).
fn eager_template_roots(template: &ComponentTemplateArtifact) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let (Some(plan), Some(triggers)) =
        (&template.hydration_reads, &template.reactive_read_triggers)
    {
        for root in &plan.roots {
            if root.key != "$webui" && root_has_eager_read(plan, triggers, root.node) {
                out.insert(root.key.clone());
            }
        }
        return out;
    }
    for root in &template.template_roots {
        if root != "$webui" {
            out.insert(root.clone());
        }
    }
    out
}

fn root_has_eager_read(
    plan: &webui_protocol::HydrationReadPlan,
    triggers: &super::ReactiveReadTriggers,
    start: u32,
) -> bool {
    let mut seen = HashSet::new();
    let mut stack = vec![start as usize];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if triggers.section_lazy[triggers.node_sections[id] as usize].is_some() {
            continue;
        }
        let node = &plan.nodes[id];
        if !node.values.is_empty() || !node.repeats.is_empty() {
            return true;
        }
        for edge in &node.scopes {
            if edge.lazy_fragment.is_empty() {
                stack.push(edge.node as usize);
            }
        }
    }
    false
}

#[derive(Default)]
struct DependencyScratch<'a> {
    visited: HashSet<&'a str>,
    seen_components: HashSet<&'a str>,
    pending: Vec<&'a str>,
    dependencies: Vec<&'a str>,
}

impl<'a> DependencyScratch<'a> {
    fn collect(
        &mut self,
        fragments: &'a WebUIFragmentRecords,
        known: &HashSet<&str>,
        root: &'a str,
    ) -> Result<()> {
        self.visited.clear();
        self.seen_components.clear();
        self.pending.clear();
        self.dependencies.clear();
        self.pending.push(root);

        while let Some(id) = self.pending.pop() {
            if !self.visited.insert(id) {
                continue;
            }
            let list = fragments
                .get(id)
                .ok_or_else(|| missing_fragment(root, id))?;
            for fragment in &list.fragments {
                match fragment.fragment.as_ref() {
                    Some(Fragment::Component(component)) => {
                        let child = component.fragment_id.as_str();
                        if known.contains(child) {
                            if self.seen_components.insert(child) {
                                self.dependencies.push(child);
                            }
                        } else {
                            self.pending.push(child);
                        }
                    }
                    Some(Fragment::ForLoop(repeat)) => {
                        self.pending.push(repeat.fragment_id.as_str());
                    }
                    Some(Fragment::IfCond(condition)) if !condition.lazy => {
                        self.pending.push(condition.fragment_id.as_str());
                    }
                    Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
                        self.pending.push(attribute.template.as_str());
                    }
                    // Route activation owns its destination independently.
                    _ => {}
                }
            }
        }

        self.dependencies.sort_unstable();
        Ok(())
    }
}

fn append_metadata(
    tag: &str,
    json: &mut String,
    dependencies: &[&str],
    descendant_state: &[String],
) -> Result<()> {
    if !json.starts_with('{') || !json.ends_with('}') {
        return Err(invalid_payload(tag));
    }
    json.truncate(json.len() - 1);
    if !dependencies.is_empty() {
        json.push_str(",\"d\":[");
        for (index, dependency) in dependencies.iter().enumerate() {
            if index != 0 {
                json.push(',');
            }
            super::emit_js_string(dependency, json);
        }
        json.push(']');
    }
    if !descendant_state.is_empty() {
        json.push_str(",\"ds\":[");
        for (index, key) in descendant_state.iter().enumerate() {
            if index != 0 {
                json.push(',');
            }
            super::emit_js_string(key, json);
        }
        json.push(']');
    }
    json.push('}');
    Ok(())
}

#[cold]
#[inline(never)]
fn missing_fragment(component: &str, fragment: &str) -> ParserError {
    ParserError::ClientTemplateMetadata {
        component: component.into(),
        reason: format!("missing compiled fragment '{fragment}'").into_boxed_str(),
    }
}

#[cold]
#[inline(never)]
fn invalid_payload(component: &str) -> ParserError {
    ParserError::ClientTemplateMetadata {
        component: component.into(),
        reason: "the WebUI plugin did not produce an object metadata payload".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_protocol::{FragmentList, WebUIFragment};

    #[test]
    fn named_fragment_cycles_are_walked_once() {
        let fragments = WebUIFragmentRecords::from([
            (
                "x-root".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::for_loop("item", "items", "body")],
                    ..Default::default()
                },
            ),
            (
                "body".into(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::component("x-child"),
                        WebUIFragment::for_loop("item", "item.children", "body"),
                    ],
                    ..Default::default()
                },
            ),
        ]);
        let mut scratch = DependencyScratch::default();
        scratch
            .collect(&fragments, &HashSet::from(["x-root", "x-child"]), "x-root")
            .expect("finite graph walk");
        assert_eq!(scratch.dependencies, ["x-child"]);
    }

    #[test]
    fn missing_fragments_return_a_typed_metadata_error() {
        let mut scratch = DependencyScratch::default();
        assert!(matches!(
            scratch.collect(&WebUIFragmentRecords::new(), &HashSet::new(), "x-root"),
            Err(ParserError::ClientTemplateMetadata { .. })
        ));
    }

    #[test]
    fn invalid_plugin_payloads_are_not_repaired_silently() {
        let mut json = "invalid".to_string();
        assert!(matches!(
            append_metadata("x-root", &mut json, &[], &[]),
            Err(ParserError::ClientTemplateMetadata { .. })
        ));
        assert_eq!(json, "invalid");
    }
}
