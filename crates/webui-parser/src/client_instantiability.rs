// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time client-instantiability analysis for eliding unused `TemplateMeta.h`.
//!
//! A component is **client-instantiable** if the browser can ever clone and
//! mount a fresh instance of it after initial SSR:
//! - Referenced inside any `<for>` body (directly or transitively).
//! - Referenced inside any `<if>` body, eager or `<if lazy>` (directly or transitively).
//! - Owns top-level `<for>` or `<if>` structural blocks in its own root
//!   template (or is transitively reachable from such an owner), because
//!   reconnecting after `$destroy()` clears DOM and remounts from root `h`.
//! - Referenced inside any `<route>` (`fragment_id`, `content_fragment_id`,
//!   `pending_component`, `error_component`, nested `children`, `keep_alive`),
//!   directly or transitively.
//! - Listed in `--emit-component-assets` (`component_asset_roots`) or
//!   transitively reachable from one.
//! - Referenced by any compiled `client_fragments` lazy region.
//! - Carries an authored `<link>` or `<style>` tag inside its root template HTML
//!   (kept conservatively so template-level author style detection stays exact).
//!
//! Every other component that is statically reachable from the entry document
//! is proven **SSR-only**, allowing handlers to elide its top-level `h` HTML
//! string from initial `#webui-data` and streaming checkpoints while preserving
//! full `template_json` in `protocol.bin` for partial navigation.

use std::collections::{HashMap, HashSet};

use webui_protocol::{web_ui_fragment::Fragment, WebUIFragmentRoute, WebUIProtocol};

/// Compute the set of component tags that may be instantiated client-side.
///
/// Strictly iterative (explicit worklist, zero recursion, zero regex).
#[must_use]
pub fn compute_client_instantiable_components(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    component_asset_roots: &[String],
) -> HashSet<String> {
    let mut seeds: Vec<&str> = Vec::new();
    let mut dynamic_records: Vec<&str> = Vec::new();

    for (record_id, list) in &protocol.fragments {
        let mut owns_structural_block = false;
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::ForLoop(fl)) => {
                    owns_structural_block = true;
                    dynamic_records.push(&fl.fragment_id);
                }
                Some(Fragment::IfCond(ic)) => {
                    owns_structural_block = true;
                    dynamic_records.push(&ic.fragment_id);
                }
                Some(Fragment::Route(route)) => {
                    collect_route_seeds(route, &mut seeds, &mut dynamic_records);
                }
                _ => {}
            }
        }
        // A component owning top-level `<if>` or `<for>` blocks clears and
        // remounts from root `h` on reconnect after teardown (`remountStructuralTemplate`),
        // so both it and its statically nested descendants must retain root `h`.
        if owns_structural_block && protocol.components.contains_key(record_id.as_str()) {
            seeds.push(record_id.as_str());
        }
    }

    for root in component_asset_roots {
        seeds.push(root.as_str());
    }
    for fragment in protocol.client_fragments.values() {
        for dep in &fragment.dependencies {
            seeds.push(dep.as_str());
        }
    }
    for tag in protocol.components.keys() {
        if template_jsons
            .get(tag)
            .is_some_and(|json| root_template_contains_style_or_link(json))
        {
            seeds.push(tag.as_str());
        }
    }

    let mut visited_records: HashSet<&str> = HashSet::new();
    let mut client_instantiable: HashSet<String> = HashSet::new();
    let mut stack: Vec<&str> = Vec::with_capacity(seeds.len() + dynamic_records.len());

    for seed in seeds {
        if protocol.components.contains_key(seed) && client_instantiable.insert(seed.to_owned()) {
            stack.push(seed);
        }
    }
    for record in dynamic_records {
        stack.push(record);
    }

    while let Some(record_id) = stack.pop() {
        if !visited_records.insert(record_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(record_id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(comp)) => {
                    if client_instantiable.insert(comp.fragment_id.clone()) {
                        stack.push(&comp.fragment_id);
                    }
                }
                Some(Fragment::ForLoop(fl)) => stack.push(&fl.fragment_id),
                Some(Fragment::IfCond(ic)) => stack.push(&ic.fragment_id),
                Some(Fragment::Route(route)) => {
                    let mut extra_seeds = Vec::new();
                    let mut extra_records = Vec::new();
                    collect_route_seeds(route, &mut extra_seeds, &mut extra_records);
                    for s in extra_seeds {
                        if protocol.components.contains_key(s)
                            && client_instantiable.insert(s.to_owned())
                        {
                            stack.push(s);
                        }
                    }
                    stack.extend(extra_records);
                }
                _ => {}
            }
        }
    }

    client_instantiable
}

/// Compute the set of component tags proven SSR-only whose root `TemplateMeta.h`
/// can safely be elided from initial `#webui-data` and streaming checkpoints.
#[must_use]
pub fn compute_ssr_only_html_components(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    entry: &str,
    component_asset_roots: &[String],
    keep_client_templates: bool,
) -> HashSet<String> {
    if keep_client_templates {
        return HashSet::new();
    }

    let client_instantiable =
        compute_client_instantiable_components(protocol, template_jsons, component_asset_roots);
    let mut reachable: HashSet<String> = HashSet::new();
    let mut visited_records: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = vec![entry];

    while let Some(record_id) = stack.pop() {
        if !visited_records.insert(record_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(record_id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(comp)) => {
                    if reachable.insert(comp.fragment_id.clone()) {
                        stack.push(&comp.fragment_id);
                    }
                }
                Some(Fragment::ForLoop(fl)) => stack.push(&fl.fragment_id),
                Some(Fragment::IfCond(ic)) => stack.push(&ic.fragment_id),
                _ => {}
            }
        }
    }

    reachable
        .into_iter()
        .filter(|tag| {
            !client_instantiable.contains(tag)
                && template_jsons.get(tag).is_some_and(|json| !json.is_empty())
        })
        .collect()
}

fn collect_route_seeds<'a>(
    root: &'a WebUIFragmentRoute,
    seeds: &mut Vec<&'a str>,
    records: &mut Vec<&'a str>,
) {
    let mut stack = vec![root];
    while let Some(route) = stack.pop() {
        if !route.fragment_id.is_empty() {
            seeds.push(&route.fragment_id);
            records.push(&route.fragment_id);
        }
        if !route.content_fragment_id.is_empty() {
            records.push(&route.content_fragment_id);
        }
        if !route.pending_component.is_empty() {
            seeds.push(&route.pending_component);
        }
        if !route.error_component.is_empty() {
            seeds.push(&route.error_component);
        }
        for child in &route.children {
            stack.push(child);
        }
    }
}

/// Check only the top-level `"h"` string inside `template_json` for `<link` or `<style`.
fn root_template_contains_style_or_link(template_json: &str) -> bool {
    let Some((start, end)) = find_top_level_h_span(template_json) else {
        return false;
    };
    let h = &template_json[start..end];
    contains_ascii_icase(h, b"<link") || contains_ascii_icase(h, b"<style")
}

fn contains_ascii_icase(haystack: &str, needle_lower: &[u8]) -> bool {
    let bytes = haystack.as_bytes();
    if bytes.len() < needle_lower.len() {
        return false;
    }
    for start in 0..=bytes.len() - needle_lower.len() {
        if bytes[start] == needle_lower[0]
            && bytes[start..start + needle_lower.len()]
                .iter()
                .zip(needle_lower.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return true;
        }
    }
    false
}

fn find_top_level_h_span(json: &str) -> Option<(usize, usize)> {
    let bytes = json.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= len || bytes[i] != b'{' {
        return None;
    }
    i += 1;
    let mut depth = 1_usize;
    let mut expecting_key = true;

    while i < len {
        match bytes[i] {
            b'"' => {
                let key_start = i + 1;
                i = scan_json_string_end(bytes, i)?;
                let key_end = i - 1;
                if depth == 1 && expecting_key {
                    let is_h = key_end == key_start + 1 && bytes[key_start] == b'h';
                    while i < len && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < len && bytes[i] == b':' {
                        i += 1;
                        while i < len && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if is_h && i < len && bytes[i] == b'"' {
                            let val_start = i + 1;
                            let after_quote = scan_json_string_end(bytes, i)?;
                            return Some((val_start, after_quote - 1));
                        }
                    }
                    expecting_key = false;
                }
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            b',' if depth == 1 => {
                expecting_key = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn scan_json_string_end(bytes: &[u8], open_quote: usize) -> Option<usize> {
    let mut i = open_quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{
        ComponentData, FragmentList, WebUIFragment, WebUIFragmentComponent, WebUIFragmentFor,
        WebUIFragmentIf,
    };

    fn comp_frag(tag: &str) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::Component(WebUIFragmentComponent {
                fragment_id: tag.into(),
                streaming_style_source: false,
            })),
        }
    }

    #[test]
    fn static_ssr_shell_is_ssr_only_while_for_if_route_children_are_client_instantiable() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments = HashMap::from([
            (
                "index.html".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![comp_frag("static-header"), comp_frag("app-shell")],
                },
            ),
            (
                "app-shell".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![
                        comp_frag("shell-banner"),
                        WebUIFragment {
                            fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                                item: "item".into(),
                                collection: "items".into(),
                                fragment_id: "for-0".into(),
                                virtual_config: None,
                            }))),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::IfCond(Box::new(WebUIFragmentIf {
                                condition: None,
                                fragment_id: "if-0".into(),
                                lazy: false,
                            }))),
                        },
                    ],
                },
            ),
            (
                "static-header".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![],
                },
            ),
            (
                "shell-banner".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![],
                },
            ),
            (
                "for-0".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![comp_frag("row-card")],
                },
            ),
            (
                "row-card".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![comp_frag("row-badge")],
                },
            ),
            (
                "row-badge".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![],
                },
            ),
            (
                "if-0".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![comp_frag("alert-banner")],
                },
            ),
            (
                "alert-banner".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![],
                },
            ),
        ]);
        let mut template_jsons = HashMap::new();
        for tag in [
            "app-shell",
            "static-header",
            "shell-banner",
            "row-card",
            "row-badge",
            "alert-banner",
            "unreferenced-modal",
        ] {
            protocol.components.insert(
                tag.into(),
                ComponentData {
                    has_client_template: true,
                    ..Default::default()
                },
            );
            template_jsons.insert(tag.into(), format!(r#"{{"v":8,"h":"<div>{tag}</div>"}}"#));
        }

        let ssr_only =
            compute_ssr_only_html_components(&protocol, &template_jsons, "index.html", &[], false);
        // Non-structural top-level component is SSR-only.
        assert!(ssr_only.contains("static-header"));
        // Structural-block owner (`app-shell` owns <for>/<if>) and its descendants
        // retain root `h` so reconnect after $destroy() can remount cleanly.
        assert!(!ssr_only.contains("app-shell"));
        assert!(!ssr_only.contains("shell-banner"));
        assert!(!ssr_only.contains("row-card"));
        assert!(!ssr_only.contains("row-badge"));
        assert!(!ssr_only.contains("alert-banner"));
        assert!(!ssr_only.contains("unreferenced-modal"));

        // Explicit opt-out disables all elision.
        assert!(compute_ssr_only_html_components(
            &protocol,
            &template_jsons,
            "index.html",
            &[],
            true,
        )
        .is_empty());
    }
}
