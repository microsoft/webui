// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative entry and per-route component reachability for split AOT client
//! ES module emission.
//!
//! Mirrors WebUI's SSR/delivery boundary rules so `aot/entry.client.mjs`
//! imports only startup-reachable components and each `aot/routes/<slug>.client.mjs`
//! imports only the non-entry components reachable from that route.

use std::collections::{BTreeSet, HashSet};

use webui_protocol::{web_ui_fragment::Fragment, WebUIFragmentRoute, WebUIProtocol};

use crate::CodegenError;

/// Partition of a protocol's non-inert components into startup entry vs. per-route sets.
#[derive(Debug, Clone)]
pub(crate) struct ClientModuleGraph {
    /// Entry-reachable component tags (sorted, deduplicated).
    pub(crate) entry_components: Vec<String>,
    /// Per-route non-entry component modules (sorted by `full_path`, then `slug`).
    pub(crate) routes: Vec<RouteModulePlan>,
}

/// One route's split AOT client module plan.
#[derive(Debug, Clone)]
pub(crate) struct RouteModulePlan {
    /// Normalized route path (e.g. `"/"`, `"/about"`, `"/users/:id"`).
    pub(crate) path: String,
    /// Unique filesystem-safe slug for `aot/routes/<slug>.client.mjs`.
    pub(crate) slug: String,
    /// Sorted non-entry component tags reachable from this route (including
    /// ancestor route layouts so direct visits hydrate completely).
    pub(crate) components: Vec<String>,
}

struct RouteParentCtx<'a> {
    base_path: &'a str,
    ancestor_fragments: &'a [String],
    ancestor_tags: &'a BTreeSet<String>,
}

struct PendingRoute<'a> {
    parent_path: String,
    route: &'a WebUIFragmentRoute,
    ancestor_fragments: Vec<String>,
    ancestor_tags: BTreeSet<String>,
}

/// Compute entry and per-route component sets strictly iteratively (zero recursion).
pub(crate) fn plan_client_module_graph(
    protocol: &WebUIProtocol,
    entry: &str,
    known_components: &BTreeSet<&str>,
) -> Result<ClientModuleGraph, CodegenError> {
    if !protocol.fragments.contains_key(entry) {
        // Synthetic protocols without an entry HTML fragment (e.g. unit/property tests)
        // register all known non-inert components in the entry module.
        return Ok(ClientModuleGraph {
            entry_components: known_components.iter().map(|&t| t.to_owned()).collect(),
            routes: Vec::new(),
        });
    }

    let mut entry_set: BTreeSet<String> = BTreeSet::new();
    collect_non_route_closure(protocol, &[entry], known_components, &mut entry_set);

    // Collect all <route> declarations reachable from entry and nested route bodies.
    let mut pending_routes: Vec<PendingRoute<'_>> = Vec::new();
    let root_ancestors = vec![entry.to_owned()];
    let empty_tags = BTreeSet::new();
    collect_direct_routes(
        protocol,
        entry,
        &RouteParentCtx {
            base_path: "",
            ancestor_fragments: &root_ancestors,
            ancestor_tags: &empty_tags,
        },
        &mut pending_routes,
    );

    let mut raw_routes: Vec<(String, BTreeSet<String>)> = Vec::new();

    while let Some(item) = pending_routes.pop() {
        let PendingRoute {
            parent_path,
            route,
            ancestor_fragments,
            ancestor_tags,
        } = item;
        let full_path = join_route_path(&parent_path, &route.path);

        // Guard against cyclic route-fragment graphs along the active ancestry
        // while still allowing acyclic DAG reuse under independent parents.
        let mut next_ancestors = ancestor_fragments;
        for frag_id in [
            route.fragment_id.as_str(),
            route.content_fragment_id.as_str(),
        ] {
            if !frag_id.is_empty() {
                if next_ancestors.iter().any(|a| a == frag_id) {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "cyclic route reference involving fragment `{frag_id}` at `{full_path}`"
                    )));
                }
                next_ancestors.push(frag_id.to_owned());
            }
        }

        // Pending and error boundary components must be available before the route chunk loads.
        for boundary in [
            route.pending_component.as_str(),
            route.error_component.as_str(),
        ] {
            if !boundary.is_empty() {
                collect_non_route_closure(protocol, &[boundary], known_components, &mut entry_set);
            }
        }

        // Carry ancestor route component closures into nested routes so a direct
        // visit to a child route hydrates its ancestor layout components too.
        let mut route_tags = ancestor_tags;
        let mut seeds: Vec<&str> = Vec::new();
        if !route.fragment_id.is_empty() {
            if known_components.contains(route.fragment_id.as_str()) {
                route_tags.insert(route.fragment_id.clone());
            }
            seeds.push(route.fragment_id.as_str());
        }
        if !route.content_fragment_id.is_empty() {
            if known_components.contains(route.content_fragment_id.as_str()) {
                route_tags.insert(route.content_fragment_id.clone());
            }
            seeds.push(route.content_fragment_id.as_str());
        }
        collect_non_route_closure(protocol, &seeds, known_components, &mut route_tags);
        raw_routes.push((full_path.clone(), route_tags.clone()));

        for child in &route.children {
            pending_routes.push(PendingRoute {
                parent_path: full_path.clone(),
                route: child,
                ancestor_fragments: next_ancestors.clone(),
                ancestor_tags: route_tags.clone(),
            });
        }
        let child_ctx = RouteParentCtx {
            base_path: &full_path,
            ancestor_fragments: &next_ancestors,
            ancestor_tags: &route_tags,
        };
        if !route.fragment_id.is_empty() {
            collect_direct_routes(
                protocol,
                &route.fragment_id,
                &child_ctx,
                &mut pending_routes,
            );
        }
        if !route.content_fragment_id.is_empty() {
            collect_direct_routes(
                protocol,
                &route.content_fragment_id,
                &child_ctx,
                &mut pending_routes,
            );
        }
    }

    // Merge duplicate routes sharing the same normalized path (if any) and drop
    // components already guaranteed loaded by `aot/entry.client.mjs`.
    raw_routes.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut merged: Vec<(String, BTreeSet<String>)> = Vec::new();
    for (path, tags) in raw_routes {
        if let Some(last) = merged.last_mut() {
            if last.0 == path {
                last.1.extend(tags);
                continue;
            }
        }
        merged.push((path, tags));
    }

    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut routes: Vec<RouteModulePlan> = Vec::with_capacity(merged.len());
    for (path, tags) in merged {
        let components: Vec<String> = tags
            .into_iter()
            .filter(|tag| !entry_set.contains(tag))
            .collect();
        let slug = unique_slug(&route_path_slug(&path), &mut used_slugs);
        routes.push(RouteModulePlan {
            path,
            slug,
            components,
        });
    }

    Ok(ClientModuleGraph {
        entry_components: entry_set.into_iter().collect(),
        routes,
    })
}

fn collect_non_route_closure(
    protocol: &WebUIProtocol,
    seeds: &[&str],
    known_components: &BTreeSet<&str>,
    out: &mut BTreeSet<String>,
) {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = Vec::with_capacity(seeds.len() + 8);
    for &seed in seeds {
        if !seed.is_empty() {
            if known_components.contains(seed) {
                out.insert(seed.to_owned());
            }
            stack.push(seed);
        }
    }
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(comp)) => {
                    if known_components.contains(comp.fragment_id.as_str()) {
                        out.insert(comp.fragment_id.clone());
                    }
                    stack.push(comp.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(rep)) => stack.push(rep.fragment_id.as_str()),
                Some(Fragment::IfCond(cond)) if !cond.lazy => {
                    stack.push(cond.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    stack.push(attr.template.as_str());
                }
                _ => {}
            }
        }
    }
}

fn collect_direct_routes<'a>(
    protocol: &'a WebUIProtocol,
    root: &'a str,
    ctx: &RouteParentCtx<'_>,
    out: &mut Vec<PendingRoute<'a>>,
) {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = vec![root];
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Route(route)) => {
                    out.push(PendingRoute {
                        parent_path: ctx.base_path.to_owned(),
                        route,
                        ancestor_fragments: ctx.ancestor_fragments.to_vec(),
                        ancestor_tags: ctx.ancestor_tags.clone(),
                    });
                }
                Some(Fragment::Component(comp)) => stack.push(comp.fragment_id.as_str()),
                Some(Fragment::ForLoop(rep)) => stack.push(rep.fragment_id.as_str()),
                Some(Fragment::IfCond(cond)) if !cond.lazy => {
                    stack.push(cond.fragment_id.as_str());
                }
                _ => {}
            }
        }
    }
}

/// Mirror `webui_handler::route_matcher::resolve_route_path_cow`:
/// - empty child resolves to parent base (`"/"` when top-level)
/// - absolute child (starting with `'/'`) is preserved verbatim
/// - relative child strips a leading `"./"` and joins onto parent base
fn join_route_path(parent: &str, child: &str) -> String {
    let route_base = if parent.is_empty() { "/" } else { parent };
    if child.is_empty() {
        return route_base.to_owned();
    }
    if child.starts_with('/') {
        return child.to_owned();
    }
    let relative = child.strip_prefix("./").unwrap_or(child);
    if relative.is_empty() {
        return route_base.to_owned();
    }
    let mut resolved = String::with_capacity(route_base.len() + relative.len() + 1);
    resolved.push_str(route_base);
    if !route_base.ends_with('/') {
        resolved.push('/');
    }
    resolved.push_str(relative);
    resolved
}

fn route_path_slug(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return "index".to_owned();
    }
    let mut slug = String::with_capacity(trimmed.len());
    let mut prev_dash = false;
    for b in trimmed.bytes() {
        if b.is_ascii_alphanumeric() {
            slug.push(b.to_ascii_lowercase() as char);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "route".to_owned()
    } else {
        slug
    }
}

pub(crate) fn sanitize_file_stem(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            out.push(b as char);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        fallback.to_owned()
    } else {
        out
    }
}

pub(crate) fn unique_slug(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut n = 1usize;
    loop {
        let candidate = format!("{base}-{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}
