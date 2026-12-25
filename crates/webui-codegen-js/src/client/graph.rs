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
    /// Per-route non-entry component modules in exact declaration priority order.
    pub(crate) routes: Vec<RouteModulePlan>,
    /// Indices into `routes` for top-level routes in declaration order.
    pub(crate) root_routes: Vec<usize>,
}

/// One route's split AOT client module plan.
#[derive(Debug, Clone)]
pub(crate) struct RouteModulePlan {
    /// Authored route pattern (e.g. `"/"`, `"./profile"`, `"/settings"`, `":id"`).
    pub(crate) raw_path: String,
    /// Normalized full route path (e.g. `"/"`, `"/account/profile"`, `"/users/:id"`).
    pub(crate) path: String,
    /// Whether this route requires an exact full-path match (mirrors `WebUIFragmentRoute.exact`).
    pub(crate) exact: bool,
    /// Child route indices in `ClientModuleGraph::routes` (exact declaration order).
    pub(crate) children: Vec<usize>,
    /// Unique filesystem-safe slug for `aot/routes/<slug>.client.mjs`.
    pub(crate) slug: String,
    /// Sorted non-entry component tags reachable from this route (including
    /// ancestor route layouts so direct visits hydrate completely).
    pub(crate) components: Vec<String>,
}

struct RouteParentCtx<'a> {
    base_path: &'a str,
    parent_idx: Option<usize>,
    expanded_fragments: &'a [String],
    ancestor_tags: &'a BTreeSet<String>,
}

struct RawRoute {
    raw_path: String,
    path: String,
    exact: bool,
    tags: BTreeSet<String>,
    children: Vec<usize>,
}

struct PendingRoute<'a> {
    parent_path: String,
    parent_idx: Option<usize>,
    route: &'a WebUIFragmentRoute,
    /// Fragment IDs actually expanded via `protocol.fragments` along this ancestry.
    /// Explicit `route.children` form a finite protobuf tree and inherit this list
    /// without marking the parent's component ID as a fragment-reference cycle.
    expanded_fragments: Vec<String>,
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
            root_routes: Vec::new(),
        });
    }

    let mut entry_set: BTreeSet<String> = BTreeSet::new();
    collect_non_route_closure(protocol, &[entry], known_components, &mut entry_set);

    // Collect all <route> declarations in exact declaration order using a DFS stack
    // where children/siblings are pushed in reverse so pop() visits top-down left-to-right.
    let mut pending_routes: Vec<PendingRoute<'_>> = Vec::new();
    let root_expanded = vec![entry.to_owned()];
    let empty_tags = BTreeSet::new();
    collect_direct_routes(
        protocol,
        entry,
        &RouteParentCtx {
            base_path: "",
            parent_idx: None,
            expanded_fragments: &root_expanded,
            ancestor_tags: &empty_tags,
        },
        &mut pending_routes,
    );

    let mut raw_routes: Vec<RawRoute> = Vec::new();
    let mut root_routes: Vec<usize> = Vec::new();

    while let Some(item) = pending_routes.pop() {
        let PendingRoute {
            parent_path,
            parent_idx,
            route,
            expanded_fragments,
            ancestor_tags,
        } = item;
        let full_path = join_route_path(&parent_path, &route.path);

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

        let my_idx = raw_routes.len();
        raw_routes.push(RawRoute {
            raw_path: route.path.clone(),
            path: full_path.clone(),
            exact: route.exact,
            tags: route_tags.clone(),
            children: Vec::new(),
        });
        if let Some(p) = parent_idx {
            raw_routes[p].children.push(my_idx);
        } else {
            root_routes.push(my_idx);
        }

        // Push fragment-expanded routes first (so explicit `route.children` pop first
        // in declaration order), checking fragment-reference cycles only when expanding
        // back into `protocol.fragments`.
        for frag_id in [
            route.content_fragment_id.as_str(),
            route.fragment_id.as_str(),
        ] {
            if frag_id.is_empty() {
                continue;
            }
            if expanded_fragments.iter().any(|a| a == frag_id) {
                return Err(CodegenError::InvalidProtocol(format!(
                    "cyclic route reference involving fragment `{frag_id}` at `{full_path}`"
                )));
            }
            let mut next_expanded = expanded_fragments.clone();
            next_expanded.push(frag_id.to_owned());
            let child_ctx = RouteParentCtx {
                base_path: &full_path,
                parent_idx: Some(my_idx),
                expanded_fragments: &next_expanded,
                ancestor_tags: &route_tags,
            };
            collect_direct_routes(protocol, frag_id, &child_ctx, &mut pending_routes);
        }

        // Explicit `route.children` form a finite tree: allow layout component reuse
        // across parent/child while preserving exact declaration order.
        for child in route.children.iter().rev() {
            pending_routes.push(PendingRoute {
                parent_path: full_path.clone(),
                parent_idx: Some(my_idx),
                route: child,
                expanded_fragments: expanded_fragments.clone(),
                ancestor_tags: route_tags.clone(),
            });
        }
    }

    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut routes: Vec<RouteModulePlan> = Vec::with_capacity(raw_routes.len());
    for raw in raw_routes {
        let components: Vec<String> = raw
            .tags
            .into_iter()
            .filter(|tag| !entry_set.contains(tag))
            .collect();
        let slug = unique_slug(&route_path_slug(&raw.path), &mut used_slugs);
        routes.push(RouteModulePlan {
            raw_path: raw.raw_path,
            path: raw.path,
            exact: raw.exact,
            children: raw.children,
            slug,
            components,
        });
    }

    Ok(ClientModuleGraph {
        entry_components: entry_set.into_iter().collect(),
        routes,
        root_routes,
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
    let mut found: Vec<&'a WebUIFragmentRoute> = Vec::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        let mut child_frags: Vec<&str> = Vec::new();
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Route(route)) => found.push(route),
                Some(Fragment::Component(comp)) => child_frags.push(comp.fragment_id.as_str()),
                Some(Fragment::ForLoop(rep)) => child_frags.push(rep.fragment_id.as_str()),
                Some(Fragment::IfCond(cond)) if !cond.lazy => {
                    child_frags.push(cond.fragment_id.as_str());
                }
                _ => {}
            }
        }
        for child_id in child_frags.into_iter().rev() {
            stack.push(child_id);
        }
    }
    // Push in reverse onto the caller's DFS stack so routes pop in exact declaration order.
    for route in found.into_iter().rev() {
        out.push(PendingRoute {
            parent_path: ctx.base_path.to_owned(),
            parent_idx: ctx.parent_idx,
            route,
            expanded_fragments: ctx.expanded_fragments.to_vec(),
            ancestor_tags: ctx.ancestor_tags.clone(),
        });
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
