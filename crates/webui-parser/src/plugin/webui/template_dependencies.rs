// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{BTreeSet, HashMap, HashSet};

use webui_protocol::{
    web_ui_fragment::Fragment, InitialStateStrategy, StateProjectionMode, WebUIFragmentRecords,
    WebUIProtocol,
};

use crate::plugin::ComponentTemplateArtifact;
use crate::{ParserError, Result};

#[derive(Debug, PartialEq, Eq)]
enum DescendantState {
    Keys(Vec<String>),
    All,
}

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
        append_metadata(tag, json, &scratch.dependencies, descendant_state.get(tag))?;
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

/// Refine compiler-emitted `"ds"` metadata after build-time state projection
/// has populated exact `hydration_keys` and `navigation_keys` on `protocol`.
///
/// Replaces conservative pre-projection `"ds":1` wildcards with exact sorted
/// key lists (`"ds":[...]`) whenever every reachable client-mountable
/// descendant has a proven exact state surface (`Keys` or `None`). Falls back
/// to `"ds":1` only when a reachable client-mountable descendant remains in
/// `StateProjectionMode::All`.
///
/// Returns `Ok(true)` when at least one `template_json` payload was modified.
pub fn finalize_descendant_state(
    protocol: &mut WebUIProtocol,
    templates: &mut [ComponentTemplateArtifact],
) -> Result<bool> {
    if protocol.initial_state_strategy != InitialStateStrategy::Components as i32 {
        return Ok(false);
    }
    let descendant_state = compute_projected_descendant_state(protocol, templates);
    let mut changed = false;
    for template in templates {
        let tag = template.tag_name.as_str();
        let next = descendant_state.get(tag);
        if let Some(component) = protocol.components.get_mut(tag) {
            if !component.template_json.is_empty() {
                changed |= rewrite_ds_metadata(tag, &mut component.template_json, next)?;
            }
        }
        if !template.template_json.is_empty() {
            rewrite_ds_metadata(tag, &mut template.template_json, next)?;
        }
    }
    Ok(changed)
}

/// Compute the projection-independent descendant forwarding metadata for each
/// component that can mount child components client-side (inside dynamic blocks
/// or transitively through mountable descendants, including across `<if lazy>`
/// edges).
///
/// - When every reachable mountable descendant is scriptless, emits the exact
///   sorted list of free template roots (keeping direct-child and
///   deeper-descendant roots separate so a callsite binding on an intermediate
///   child never suppresses a grandchild's free global root).
/// - When any reachable mountable descendant is scripted, conservatively emits
///   `"ds":1` until [`finalize_descendant_state`] narrows it with proven
///   projection surfaces (preserving compatibility for pre-projection
///   standalone component assets).
///
/// `ds` only controls runtime forwarding of keys already present in bootstrap
/// state; it never selects lazy reads on the server while their lazy gates are
/// closed.
fn compute_descendant_state_roots(
    templates: &[ComponentTemplateArtifact],
) -> HashMap<String, DescendantState> {
    compute_descendant_state_with(templates, |t| {
        if t.is_scripted {
            (BTreeSet::new(), true)
        } else {
            (all_template_roots(t), false)
        }
    })
}

fn compute_projected_descendant_state(
    protocol: &WebUIProtocol,
    templates: &[ComponentTemplateArtifact],
) -> HashMap<String, DescendantState> {
    let all_mode = StateProjectionMode::All as i32;
    compute_descendant_state_with(templates, |t| {
        let Some(component) = protocol.components.get(&t.tag_name) else {
            return if t.is_scripted {
                (BTreeSet::new(), true)
            } else {
                (all_template_roots(t), false)
            };
        };
        if component.hydration_mode == all_mode || component.navigation_mode == Some(all_mode) {
            return (BTreeSet::new(), true);
        }
        let mut roots = all_template_roots(t);
        for key in &component.hydration_keys {
            if key != "$webui" {
                roots.insert(key.clone());
            }
        }
        for key in &component.navigation_keys {
            if key != "$webui" {
                roots.insert(key.clone());
            }
        }
        (roots, false)
    })
}

fn compute_descendant_state_with(
    templates: &[ComponentTemplateArtifact],
    own_surface: impl Fn(&ComponentTemplateArtifact) -> (BTreeSet<String>, bool),
) -> HashMap<String, DescendantState> {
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

    let client_mountable = find_client_mountable(templates, &by_tag);
    if !client_mountable.iter().any(|&m| m) {
        return HashMap::new();
    }

    let mut own_roots = Vec::with_capacity(templates.len());
    let mut own_full = Vec::with_capacity(templates.len());
    for (idx, t) in templates.iter().enumerate() {
        if client_mountable[idx] {
            let (roots, full) = own_surface(t);
            own_roots.push(roots);
            own_full.push(full);
        } else {
            own_roots.push(BTreeSet::new());
            own_full.push(false);
        }
    }
    let (descendant_roots, descendant_full) = propagate_descendant_requirements(
        templates,
        &by_tag,
        &client_mountable,
        &own_roots,
        &own_full,
    );

    let mut result = HashMap::new();
    for (idx, template) in templates.iter().enumerate() {
        let Some(triggers) = &template.reactive_read_triggers else {
            continue;
        };
        let mut needs_full = false;
        let mut ds = BTreeSet::new();
        for child in &triggers.child_uses {
            if child.section == 0 && !client_mountable[idx] {
                continue;
            }
            let Some(&child_idx) = by_tag.get(child.child_tag.as_str()) else {
                continue;
            };
            if own_full[child_idx] || descendant_full[child_idx] {
                needs_full = true;
                break;
            }
            for root in &own_roots[child_idx] {
                if !child.bound_props.contains(root) {
                    ds.insert(root.clone());
                }
            }
            for root in &descendant_roots[child_idx] {
                ds.insert(root.clone());
            }
        }
        if needs_full {
            result.insert(template.tag_name.clone(), DescendantState::All);
        } else if !ds.is_empty() {
            result.insert(
                template.tag_name.clone(),
                DescendantState::Keys(ds.into_iter().collect()),
            );
        }
    }
    result
}

fn find_client_mountable(
    templates: &[ComponentTemplateArtifact],
    by_tag: &HashMap<&str, usize>,
) -> Vec<bool> {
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
            if let Some(&child_idx) = by_tag.get(child.child_tag.as_str()) {
                if !std::mem::replace(&mut client_mountable[child_idx], true) {
                    queue.push(child_idx);
                }
            }
        }
    }
    client_mountable
}

fn propagate_descendant_requirements(
    templates: &[ComponentTemplateArtifact],
    by_tag: &HashMap<&str, usize>,
    client_mountable: &[bool],
    own_roots: &[BTreeSet<String>],
    own_full: &[bool],
) -> (Vec<BTreeSet<String>>, Vec<bool>) {
    let mut descendant_roots = vec![BTreeSet::new(); templates.len()];
    let mut descendant_full = vec![false; templates.len()];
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
                let Some(&child_idx) = by_tag.get(child.child_tag.as_str()) else {
                    continue;
                };
                if own_full[child_idx] || descendant_full[child_idx] {
                    if !std::mem::replace(&mut descendant_full[idx], true) {
                        descendant_roots[idx].clear();
                        changed = true;
                    }
                    continue;
                }
                if descendant_full[idx] {
                    continue;
                }
                let additions: Vec<String> = own_roots[child_idx]
                    .iter()
                    .filter(|root| !child.bound_props.contains(*root))
                    .chain(descendant_roots[child_idx].iter())
                    .cloned()
                    .collect();
                for root in additions {
                    changed |= descendant_roots[idx].insert(root);
                }
            }
        }
        if !changed {
            break;
        }
    }
    (descendant_roots, descendant_full)
}

/// All free template roots of `template` (both eager and lazy, excluding
/// reserved `$webui`).
fn all_template_roots(template: &ComponentTemplateArtifact) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(plan) = &template.hydration_reads {
        for root in &plan.roots {
            if root.key != "$webui" {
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
    descendant_state: Option<&DescendantState>,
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
    match descendant_state {
        Some(DescendantState::All) => json.push_str(",\"ds\":1"),
        Some(DescendantState::Keys(keys)) if !keys.is_empty() => {
            write_ds_keys_field(keys, json);
        }
        _ => {}
    }
    json.push('}');
    Ok(())
}

fn write_ds_keys_field(keys: &[String], out: &mut String) {
    out.push_str(",\"ds\":[");
    for (index, key) in keys.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        super::emit_js_string(key, out);
    }
    out.push(']');
}

fn format_ds_value(state: Option<&DescendantState>) -> Option<String> {
    match state {
        Some(DescendantState::All) => Some("1".to_string()),
        Some(DescendantState::Keys(keys)) if !keys.is_empty() => {
            let mut out = String::from("[");
            for (index, key) in keys.iter().enumerate() {
                if index != 0 {
                    out.push(',');
                }
                super::emit_js_string(key, &mut out);
            }
            out.push(']');
            Some(out)
        }
        _ => None,
    }
}

struct TopLevelKeySpan {
    /// Start byte of the entry (the preceding `,` if present, otherwise key `"`).
    entry_start: usize,
    /// End byte right after the JSON value.
    value_end: usize,
    /// Start byte of the JSON value itself (after `:`).
    value_start: usize,
    /// Whether this key was preceded by a `,`.
    has_leading_comma: bool,
    /// Byte offset of a trailing `,` if this was the first key and followed by another key.
    trailing_comma: Option<usize>,
}

fn skip_json_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn scan_json_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn scan_json_value_end(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    if first == b'"' {
        return scan_json_string_end(bytes, start);
    }
    if first == b'{' || first == b'[' {
        let mut depth = 0usize;
        let mut i = start;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => i = scan_json_string_end(bytes, i)?,
                b'{' | b'[' => {
                    depth += 1;
                    i += 1;
                }
                b'}' | b']' => {
                    depth = depth.checked_sub(1)?;
                    i += 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => i += 1,
            }
        }
        return None;
    }
    let mut i = start;
    while i < bytes.len() && !matches!(bytes[i], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
    {
        i += 1;
    }
    (i > start).then_some(i)
}

fn find_top_level_key_span(json: &str, target_key: &str) -> Option<TopLevelKeySpan> {
    let bytes = json.as_bytes();
    let mut i = skip_json_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i = skip_json_ws(bytes, i + 1);
    let mut leading_comma: Option<usize> = None;

    while i < bytes.len() && bytes[i] != b'}' {
        let key_start = i;
        let key_end = scan_json_string_end(bytes, key_start)?;
        let key = &json[key_start + 1..key_end - 1];
        i = skip_json_ws(bytes, key_end);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        let value_start = skip_json_ws(bytes, i + 1);
        let value_end = scan_json_value_end(bytes, value_start)?;
        let after = skip_json_ws(bytes, value_end);
        let trailing_comma = (bytes.get(after) == Some(&b',')).then_some(after);

        if key == target_key {
            return Some(TopLevelKeySpan {
                entry_start: leading_comma.unwrap_or(key_start),
                value_start,
                value_end,
                has_leading_comma: leading_comma.is_some(),
                trailing_comma,
            });
        }

        let Some(comma) = trailing_comma else {
            break;
        };
        leading_comma = Some(comma);
        i = skip_json_ws(bytes, comma + 1);
    }
    None
}

fn rewrite_ds_metadata(
    tag: &str,
    json: &mut String,
    next: Option<&DescendantState>,
) -> Result<bool> {
    if !json.starts_with('{') || !json.ends_with('}') {
        return Err(invalid_payload(tag));
    }
    let desired_value = format_ds_value(next);
    if let Some(span) = find_top_level_key_span(json, "ds") {
        match desired_value {
            Some(new_val) => {
                if json[span.value_start..span.value_end] == new_val {
                    return Ok(false);
                }
                json.replace_range(span.value_start..span.value_end, &new_val);
                Ok(true)
            }
            None => {
                if span.has_leading_comma {
                    json.replace_range(span.entry_start..span.value_end, "");
                } else if let Some(comma) = span.trailing_comma {
                    json.replace_range(span.entry_start..=comma, "");
                } else {
                    json.replace_range(span.entry_start..span.value_end, "");
                }
                Ok(true)
            }
        }
    } else if let Some(new_val) = desired_value {
        // Keep `"ds"` ahead of any trailing `"lp"`/`"lc"`/`"lm"` suffix so
        // `lazy_packs::strip_appended_references` never truncates `"ds"`.
        let insert_at =
            find_top_level_key_span(json, "lp").map_or(json.len() - 1, |span| span.entry_start);
        let has_preceding_keys = json[1..insert_at].bytes().any(|b| !b.is_ascii_whitespace());
        let mut field = String::with_capacity(new_val.len() + 9);
        if has_preceding_keys {
            field.push(',');
        }
        field.push_str("\"ds\":");
        field.push_str(&new_val);
        if !has_preceding_keys && insert_at < json.len() - 1 {
            field.push(',');
        }
        json.insert_str(insert_at, &field);
        Ok(true)
    } else {
        Ok(false)
    }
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
            append_metadata("x-root", &mut json, &[], None),
            Err(ParserError::ClientTemplateMetadata { .. })
        ));
        assert_eq!(json, "invalid");
    }

    #[test]
    fn rewrite_ds_metadata_narrows_removes_and_preserves_siblings() {
        // Narrowing ds:1 -> scoped keys while preserving trailing lazy pack maps and HTML literal `"ds":1`.
        let mut json =
            r#"{"h":"<p>\"ds\":1</p>","v":8,"ds":1,"lp":{"a::lazy:@0":"_webui/packs/p.json"}}"#
                .to_string();
        let changed = rewrite_ds_metadata(
            "x-host",
            &mut json,
            Some(&DescendantState::Keys(vec!["alpha".into(), "beta".into()])),
        )
        .expect("rewrite succeeds");
        assert!(changed);
        assert_eq!(
            json,
            r#"{"h":"<p>\"ds\":1</p>","v":8,"ds":["alpha","beta"],"lp":{"a::lazy:@0":"_webui/packs/p.json"}}"#
        );

        // No-op when identical.
        let changed = rewrite_ds_metadata(
            "x-host",
            &mut json,
            Some(&DescendantState::Keys(vec!["alpha".into(), "beta".into()])),
        )
        .expect("no-op rewrite succeeds");
        assert!(!changed);

        // Removing ds when descendant surface is empty preserves surrounding keys.
        let changed = rewrite_ds_metadata("x-host", &mut json, None).expect("remove succeeds");
        assert!(changed);
        assert_eq!(
            json,
            r#"{"h":"<p>\"ds\":1</p>","v":8,"lp":{"a::lazy:@0":"_webui/packs/p.json"}}"#
        );

        // Widening from absent -> ds:1 inserts ahead of `"lp"` so lazy-pack
        // re-emission suffix stripping never truncates `"ds"`.
        let changed = rewrite_ds_metadata("x-host", &mut json, Some(&DescendantState::All))
            .expect("widen succeeds");
        assert!(changed);
        assert_eq!(
            json,
            r#"{"h":"<p>\"ds\":1</p>","v":8,"ds":1,"lp":{"a::lazy:@0":"_webui/packs/p.json"}}"#
        );
    }
}
