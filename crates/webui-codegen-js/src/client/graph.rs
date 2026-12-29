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
    /// Route `pending`/`error` boundary components excluded from eager startup unless already in entry.
    pub(crate) boundary_components: Vec<String>,
    /// Per-route non-entry component modules in exact declaration priority order.
    pub(crate) routes: Vec<RouteModulePlan>,
    /// Independent fragment-local sibling groups of top-level route indices.
    pub(crate) root_groups: Vec<Vec<usize>>,
}

/// One route's split AOT client module plan.
#[derive(Debug, Clone)]
pub(crate) struct RouteModulePlan {
    /// Index of the parent route in `ClientModuleGraph.routes`, if nested.
    pub(crate) parent: Option<usize>,
    /// Authored route pattern (e.g. `"/"`, `"./profile"`, `"/settings"`, `":id"`).
    pub(crate) raw_path: String,
    /// Normalized full route path (e.g. `"/"`, `"/account/profile"`, `"/users/:id"`).
    pub(crate) path: String,
    /// Whether this route requires an exact full-path match (mirrors `WebUIFragmentRoute.exact`).
    pub(crate) exact: bool,
    /// Independent fragment-local sibling groups of child route indices.
    pub(crate) child_groups: Vec<Vec<usize>>,
    /// Unique filesystem-safe slug for `aot/routes/<slug>.client.mjs`.
    pub(crate) slug: String,
    /// Non-entry delta component tags owned by this route level (excluding components
    /// already provided by ancestor route layouts), ordered parent-before-child.
    pub(crate) components: Vec<String>,
}

#[derive(Clone, Copy)]
enum GroupTarget {
    Root(usize),
    Child(usize, usize),
}

struct RawRoute {
    parent: Option<usize>,
    raw_path: String,
    path: String,
    exact: bool,
    own_tags: BTreeSet<String>,
    child_groups: Vec<Vec<usize>>,
}

struct PendingRoute<'a> {
    parent_path: String,
    target: GroupTarget,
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
            boundary_components: Vec::new(),
            routes: Vec::new(),
            root_groups: Vec::new(),
        });
    }

    let mut entry_set: BTreeSet<String> = BTreeSet::new();
    let mut boundary_set: BTreeSet<String> = BTreeSet::new();
    collect_non_route_closure(protocol, &[entry], known_components, &mut entry_set);

    // Collect top-level <route> declarations grouped by their declaring FragmentList
    // so independent fragments match routes independently (mirroring SSR).
    let mut pending_routes: Vec<PendingRoute<'_>> = Vec::new();
    let mut raw_routes: Vec<RawRoute> = Vec::new();
    let mut root_groups: Vec<Vec<usize>> = Vec::new();
    let root_expanded = vec![entry.to_owned()];
    let empty_tags = BTreeSet::new();

    let entry_groups = collect_direct_route_groups(protocol, entry);
    let mut root_group_targets: Vec<(GroupTarget, Vec<&WebUIFragmentRoute>)> =
        Vec::with_capacity(entry_groups.len());
    for grp in entry_groups {
        let gid = root_groups.len();
        root_groups.push(Vec::with_capacity(grp.len()));
        root_group_targets.push((GroupTarget::Root(gid), grp));
    }
    for (target, grp) in root_group_targets.into_iter().rev() {
        for route in grp.into_iter().rev() {
            pending_routes.push(PendingRoute {
                parent_path: String::new(),
                target,
                route,
                expanded_fragments: root_expanded.clone(),
                ancestor_tags: empty_tags.clone(),
            });
        }
    }

    while let Some(item) = pending_routes.pop() {
        let PendingRoute {
            parent_path,
            target,
            route,
            expanded_fragments,
            ancestor_tags,
        } = item;
        let full_path = join_route_path(&parent_path, &route.path);

        // Collect route pending/error boundary components separately so cold error/skeleton UI
        // stays out of `entry.client.mjs` and loads on demand when a boundary mounts.
        for boundary in [
            route.pending_component.as_str(),
            route.error_component.as_str(),
        ] {
            if !boundary.is_empty() {
                collect_non_route_closure(
                    protocol,
                    &[boundary],
                    known_components,
                    &mut boundary_set,
                );
            }
        }

        // Compute this route level's own component closure; child routes inherit
        // `cumulative_tags` so each level emits only its delta (parent layouts load
        // alongside children via `_matchLoaders`, eliminating duplicate cross-route chunks).
        let mut own_closure: BTreeSet<String> = BTreeSet::new();
        let mut seeds: Vec<&str> = Vec::new();
        if !route.fragment_id.is_empty() {
            if known_components.contains(route.fragment_id.as_str()) {
                own_closure.insert(route.fragment_id.clone());
            }
            seeds.push(route.fragment_id.as_str());
        }
        if !route.content_fragment_id.is_empty() {
            if known_components.contains(route.content_fragment_id.as_str()) {
                own_closure.insert(route.content_fragment_id.clone());
            }
            seeds.push(route.content_fragment_id.as_str());
        }
        collect_non_route_closure(protocol, &seeds, known_components, &mut own_closure);

        let own_tags: BTreeSet<String> = own_closure
            .iter()
            .filter(|t| !ancestor_tags.contains(*t))
            .cloned()
            .collect();
        let mut route_tags = ancestor_tags;
        route_tags.extend(own_closure);

        let parent = match target {
            GroupTarget::Root(_) => None,
            GroupTarget::Child(p, _) => Some(p),
        };
        let my_idx = raw_routes.len();
        raw_routes.push(RawRoute {
            parent,
            raw_path: route.path.clone(),
            path: full_path.clone(),
            exact: route.exact,
            own_tags,
            child_groups: Vec::new(),
        });
        match target {
            GroupTarget::Root(gid) => root_groups[gid].push(my_idx),
            GroupTarget::Child(p, gid) => raw_routes[p].child_groups[gid].push(my_idx),
        }

        // Allocate explicit `route.children` group first (if any), followed by each
        // fragment-local group discovered inside `fragment_id` / `content_fragment_id`.
        let explicit_gid = if route.children.is_empty() {
            None
        } else {
            let gid = raw_routes[my_idx].child_groups.len();
            raw_routes[my_idx]
                .child_groups
                .push(Vec::with_capacity(route.children.len()));
            Some(gid)
        };

        let mut expanded_batches: Vec<(GroupTarget, Vec<&WebUIFragmentRoute>, Vec<String>)> =
            Vec::new();
        for frag_id in [
            route.fragment_id.as_str(),
            route.content_fragment_id.as_str(),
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
            for grp in collect_direct_route_groups(protocol, frag_id) {
                let gid = raw_routes[my_idx].child_groups.len();
                raw_routes[my_idx]
                    .child_groups
                    .push(Vec::with_capacity(grp.len()));
                expanded_batches.push((
                    GroupTarget::Child(my_idx, gid),
                    grp,
                    next_expanded.clone(),
                ));
            }
        }

        // Push fragment-expanded groups in reverse first, then explicit `route.children`
        // in reverse so `pending_routes.pop()` visits all groups & routes in exact order.
        for (grp_target, grp, next_exp) in expanded_batches.into_iter().rev() {
            for child_route in grp.into_iter().rev() {
                pending_routes.push(PendingRoute {
                    parent_path: full_path.clone(),
                    target: grp_target,
                    route: child_route,
                    expanded_fragments: next_exp.clone(),
                    ancestor_tags: route_tags.clone(),
                });
            }
        }
        if let Some(gid) = explicit_gid {
            for child in route.children.iter().rev() {
                pending_routes.push(PendingRoute {
                    parent_path: full_path.clone(),
                    target: GroupTarget::Child(my_idx, gid),
                    route: child,
                    expanded_fragments: expanded_fragments.clone(),
                    ancestor_tags: route_tags.clone(),
                });
            }
        }
    }

    // If the entire app sits inside a single universal non-exact root layout
    // `<route path="/" component="shell">...</route>` that wraps child routes,
    // promote its own component closure into `entry_components` so the shell
    // bundles directly into the entry chunk without an extra route module.
    if root_groups.len() == 1 && root_groups[0].len() == 1 {
        let root_idx = root_groups[0][0];
        if let Some(root) = raw_routes.get(root_idx) {
            if root.raw_path == "/" && !root.exact && !root.child_groups.is_empty() {
                entry_set.extend(root.own_tags.iter().cloned());
            }
        }
    }

    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut routes: Vec<RouteModulePlan> = Vec::with_capacity(raw_routes.len());
    for raw in raw_routes {
        let delta: Vec<&str> = raw
            .own_tags
            .iter()
            .filter(|tag| !entry_set.contains(*tag))
            .map(String::as_str)
            .collect();
        let components = sort_parent_first(&delta, protocol);
        let slug = unique_slug(&route_path_slug(&raw.path), &mut used_slugs);
        routes.push(RouteModulePlan {
            parent: raw.parent,
            raw_path: raw.raw_path,
            path: raw.path,
            exact: raw.exact,
            child_groups: raw.child_groups,
            slug,
            components,
        });
    }

    let entry_refs: Vec<&str> = entry_set.iter().map(String::as_str).collect();
    let boundary_refs: Vec<&str> = boundary_set
        .iter()
        .filter(|tag| !entry_set.contains(*tag))
        .map(String::as_str)
        .collect();
    Ok(ClientModuleGraph {
        entry_components: sort_parent_first(&entry_refs, protocol),
        boundary_components: sort_parent_first(&boundary_refs, protocol),
        routes,
        root_groups,
    })
}

/// Deterministic iterative Kahn topological sort placing parent components before
/// any child components they reference (lexicographic tie-breaking; cycles resolved
/// deterministically by appending remaining tags in lexicographic order).
pub(crate) fn sort_parent_first(tags: &[&str], protocol: &WebUIProtocol) -> Vec<String> {
    if tags.len() <= 1 {
        return tags.iter().map(|&t| t.to_owned()).collect();
    }
    let member_set: BTreeSet<&str> = tags.iter().copied().collect();
    let mut children_of: std::collections::HashMap<&str, Vec<&str>> =
        std::collections::HashMap::with_capacity(member_set.len());
    let mut in_deg: std::collections::HashMap<&str, usize> =
        member_set.iter().map(|&t| (t, 0)).collect();

    for &parent in &member_set {
        let direct = collect_direct_child_components(protocol, parent, &member_set);
        for child in direct {
            if child != parent {
                children_of.entry(parent).or_default().push(child);
                if let Some(deg) = in_deg.get_mut(child) {
                    *deg += 1;
                }
            }
        }
    }

    let mut ready: BTreeSet<&str> = in_deg
        .iter()
        .filter_map(|(&t, &d)| (d == 0).then_some(t))
        .collect();
    let mut out: Vec<String> = Vec::with_capacity(member_set.len());
    let mut emitted: HashSet<&str> = HashSet::with_capacity(member_set.len());

    while let Some(tag) = ready.pop_first() {
        emitted.insert(tag);
        out.push(tag.to_owned());
        if let Some(kids) = children_of.get(tag) {
            for &kid in kids {
                if let Some(deg) = in_deg.get_mut(kid) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(kid);
                    }
                }
            }
        }
    }
    if out.len() < member_set.len() {
        for &tag in &member_set {
            if !emitted.contains(tag) {
                out.push(tag.to_owned());
            }
        }
    }
    out
}

fn collect_direct_child_components<'a>(
    protocol: &'a WebUIProtocol,
    parent: &str,
    member_set: &BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    let mut out = BTreeSet::new();
    let mut visited: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = vec![parent];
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
                    let cid = comp.fragment_id.as_str();
                    if let Some(&member) = member_set.get(cid) {
                        out.insert(member);
                    } else if cid != parent {
                        stack.push(cid);
                    }
                }
                Some(Fragment::ForLoop(rep)) => stack.push(rep.fragment_id.as_str()),
                Some(Fragment::IfCond(cond)) if !cond.lazy => {
                    stack.push(cond.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    stack.push(attr.template.as_str());
                }
                Some(Fragment::Boundary(b)) if !b.fallback_fragment_id.is_empty() => {
                    stack.push(b.fallback_fragment_id.as_str());
                }
                _ => {}
            }
        }
    }
    out
}

pub(crate) fn collect_component_closure(
    protocol: &WebUIProtocol,
    seeds: &[&str],
    known_components: &BTreeSet<&str>,
    out: &mut BTreeSet<String>,
) {
    collect_non_route_closure(protocol, seeds, known_components, out);
}

fn collect_non_route_closure(
    protocol: &WebUIProtocol,
    seeds: &[&str],
    known_components: &BTreeSet<&str>,
    out: &mut BTreeSet<String>,
) {
    let mut visited: HashSet<(&str, bool)> = HashSet::new();
    let mut stack: Vec<(&str, bool)> = Vec::with_capacity(seeds.len() + 8);
    for &seed in seeds {
        if !seed.is_empty() {
            let is_comp = known_components.contains(seed);
            if is_comp {
                out.insert(seed.to_owned());
            }
            stack.push((seed, is_comp));
        }
    }
    while let Some((id, in_comp)) = stack.pop() {
        if !visited.insert((id, in_comp)) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(comp)) => {
                    let is_comp = known_components.contains(comp.fragment_id.as_str());
                    if is_comp {
                        out.insert(comp.fragment_id.clone());
                    }
                    stack.push((comp.fragment_id.as_str(), in_comp || is_comp));
                }
                Some(Fragment::ForLoop(rep)) => stack.push((rep.fragment_id.as_str(), in_comp)),
                Some(Fragment::IfCond(cond)) if !cond.lazy || !in_comp => {
                    stack.push((cond.fragment_id.as_str(), in_comp));
                }
                Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    stack.push((attr.template.as_str(), in_comp));
                }
                Some(Fragment::Boundary(b)) if !b.fallback_fragment_id.is_empty() => {
                    stack.push((b.fallback_fragment_id.as_str(), in_comp));
                }
                _ => {}
            }
        }
    }
}

/// Collect direct `<route>` declarations reachable from `root`, preserving each
/// declaring `FragmentList` as its own independent sibling group (mirroring SSR
/// `find_best_route_match` per fragment list).
fn collect_direct_route_groups<'a>(
    protocol: &'a WebUIProtocol,
    root: &'a str,
) -> Vec<Vec<&'a WebUIFragmentRoute>> {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = vec![root];
    let mut groups: Vec<Vec<&'a WebUIFragmentRoute>> = Vec::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        let mut local_routes: Vec<&'a WebUIFragmentRoute> = Vec::new();
        let mut child_frags: Vec<&str> = Vec::new();
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Route(route)) => local_routes.push(route),
                Some(Fragment::Component(comp)) => child_frags.push(comp.fragment_id.as_str()),
                Some(Fragment::ForLoop(rep)) => child_frags.push(rep.fragment_id.as_str()),
                Some(Fragment::IfCond(cond)) if !cond.lazy => {
                    child_frags.push(cond.fragment_id.as_str());
                }
                Some(Fragment::Boundary(b)) if !b.fallback_fragment_id.is_empty() => {
                    child_frags.push(b.fallback_fragment_id.as_str());
                }
                _ => {}
            }
        }
        if !local_routes.is_empty() {
            groups.push(local_routes);
        }
        for child_id in child_frags.into_iter().rev() {
            stack.push(child_id);
        }
    }
    groups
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
