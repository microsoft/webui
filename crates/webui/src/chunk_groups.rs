// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Bundler-agnostic route and lazy-pack component chunk grouping.
//!
//! Derives an exact partition of scripted component modules from the compiled
//! WebUI fragment graph so external bundlers (such as Vite, Rollup, or
//! Rolldown) can coalesce co-loaded route or lazy-pack components without
//! hand-maintained regexes and without ever crossing `<if lazy>` boundaries.
//!
//! Grouping uses exact consumer-set equivalence over [`ConsumerMatrix`]:
//! - Components reached from the entry page without crossing `<route>` or
//!   `<if lazy>` belong to the `entry` group (startup dominates every route and
//!   lazy pack because the browser always loads startup code first).
//! - Remaining components are partitioned by their exact set of non-entry
//!   consumers (each `<route>` level and each `<if lazy>` pack):
//!   - Single route -> `route` group.
//!   - Multiple routes, or route(s) plus a lazy pack -> `shared` group.
//!   - Single `<if lazy>` pack (zero eager consumers) -> `lazy` group.
//!   - Multiple `<if lazy>` packs (zero eager consumers) -> `lazy-shared` group.
//!
//! Lazy-only components therefore never merge with `entry`, `route`, or eager
//! `shared` groups, and sibling/nested `<if lazy>` packs never merge unless
//! they genuinely share the exact same component set.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde::Serialize;
use webui_handler::lazy_packs::{module_specifier, startup_components, LazyPackFile};
use webui_protocol::{web_ui_fragment::Fragment, WebUIFragmentRoute, WebUIProtocol};

use crate::chunking::ConsumerMatrix;
use crate::lazy_defeats::portable_path;
use crate::lazy_scripts::ComponentScripts;

/// Delivery boundary category represented by a [`ChunkGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChunkGroupKind {
    /// Scripted components loaded eagerly on initial entry startup.
    Entry,
    /// Scripted components co-loaded exclusively by one `<route>` level.
    Route,
    /// Eager scripted components shared across multiple routes, or across a
    /// route and a lazy pack on another route.
    Shared,
    /// Lazy-only scripted components co-loaded exclusively by one `<if lazy>` pack.
    Lazy,
    /// Lazy-only scripted components shared across multiple `<if lazy>` packs
    /// and never used eagerly in entry or any route.
    LazyShared,
}

impl ChunkGroupKind {
    /// Wire/API kebab-case identifier (`"entry"`, `"route"`, `"shared"`, `"lazy"`, `"lazy-shared"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Route => "route",
            Self::Shared => "shared",
            Self::Lazy => "lazy",
            Self::LazyShared => "lazy-shared",
        }
    }
}

/// One scripted component module belonging to a [`ChunkGroup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkGroupComponent {
    /// Custom element tag name (e.g. `"chat-row"`).
    pub tag: String,
    /// Portable specifier relative to `modules_out` (or `app_dir`), or the
    /// explicit `component_modules` override specifier.
    pub module: String,
    /// Canonical local filesystem path using `/` separators, when the script
    /// resolves to a local file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// One bundler-agnostic group of co-loaded WebUI component modules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkGroup {
    /// Stable, unique, filesystem-safe group name (e.g. `"entry"`,
    /// `"route-chats"`, `"shared-0"`, `"lazy-chats-page-0"`, `"lazy-shared-0"`).
    pub name: String,
    /// Delivery boundary category.
    pub kind: ChunkGroupKind,
    /// Delivery roots consuming this group (`"entry:<entry>"`, `"route:<path>"`,
    /// `"lazy:<region>"`), sorted.
    pub consumers: Vec<String>,
    /// Route paths consuming this group, sorted (empty for entry/lazy-only groups).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<String>,
    /// Lazy region identities consuming this group, sorted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<String>,
    /// Scripted component modules belonging to this group, sorted by `tag`.
    pub components: Vec<ChunkGroupComponent>,
}

/// Inputs required to derive a build's bundler-agnostic chunk-group manifest.
pub(crate) struct ChunkGroupInput<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) entry: &'a str,
    pub(crate) modules_dir: &'a Path,
    pub(crate) packs: &'a [LazyPackFile],
    pub(crate) component_scripts: &'a ComponentScripts,
    pub(crate) component_modules: &'a BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Consumer {
    Route {
        id: String,
        path: String,
        fragment_id: String,
    },
    Lazy {
        id: String,
        region: String,
    },
}

impl Consumer {
    fn id(&self) -> &str {
        match self {
            Self::Route { id, .. } | Self::Lazy { id, .. } => id,
        }
    }
}

struct RouteRoot {
    full_path: String,
    fragment_id: String,
    components: BTreeSet<String>,
}

/// Derive deterministic, lazy-safe component chunk groups for external bundlers.
#[must_use]
pub(crate) fn derive_chunk_groups(input: &ChunkGroupInput<'_>) -> Vec<ChunkGroup> {
    if input.component_scripts.is_empty() && input.component_modules.is_empty() {
        return Vec::new();
    }

    let modules_dir =
        std::path::absolute(input.modules_dir).unwrap_or_else(|_| input.modules_dir.to_path_buf());
    let resolved_modules = resolve_scripted_components(
        input.protocol,
        input.component_scripts,
        input.component_modules,
        &modules_dir,
    );
    if resolved_modules.is_empty() {
        return Vec::new();
    }

    let entry_tags: BTreeSet<&str> = startup_components(input.protocol, input.entry)
        .into_iter()
        .filter(|tag| resolved_modules.contains_key(*tag))
        .collect();

    let (route_roots, boundary_tags) =
        collect_route_roots(input.protocol, input.entry, &resolved_modules);
    let consumers = build_consumers(&route_roots, input.packs);

    // Exclude both startup components and route pending/error boundary closures
    // from route/lazy coalescing so boundary UI (which must be available before
    // route loading succeeds or when it fails) never pulls the destination route
    // chunk into startup.
    let mut excluded_tags = entry_tags.clone();
    for tag in &boundary_tags {
        if let Some((key, _)) = resolved_modules.get_key_value(tag.as_str()) {
            excluded_tags.insert(key.as_str());
        }
    }

    let non_entry_tags: Vec<&str> =
        collect_non_entry_tags(&route_roots, input.packs, &excluded_tags, &resolved_modules);

    let mut groups: Vec<ChunkGroup> = Vec::new();
    let mut used_names: HashSet<String> = HashSet::new();

    if !entry_tags.is_empty() {
        let components = entry_tags
            .iter()
            .filter_map(|tag| resolved_modules.get(*tag).cloned())
            .collect();
        let name = unique_name("entry", &mut used_names);
        groups.push(ChunkGroup {
            name,
            kind: ChunkGroupKind::Entry,
            consumers: vec![format!("entry:{}", input.entry)],
            routes: Vec::new(),
            regions: Vec::new(),
            components,
        });
    }

    if !non_entry_tags.is_empty() && !consumers.is_empty() {
        let state = NonEntryGrouping {
            tags: &non_entry_tags,
            consumers: &consumers,
            route_roots: &route_roots,
            packs: input.packs,
            resolved_modules: &resolved_modules,
        };
        state.append_groups(&mut used_names, &mut groups);
    }

    groups
}

fn resolve_scripted_components(
    protocol: &WebUIProtocol,
    component_scripts: &ComponentScripts,
    component_modules: &BTreeMap<String, String>,
    modules_dir: &Path,
) -> BTreeMap<String, ChunkGroupComponent> {
    let mut out = BTreeMap::new();

    for (tag, script_path) in component_scripts {
        if !protocol.fragments.contains_key(tag) {
            continue;
        }
        if let Some(component) = resolve_one_component(
            tag,
            script_path.as_deref(),
            component_modules.get(tag).map(String::as_str),
            modules_dir,
        ) {
            out.insert(tag.clone(), component);
        }
    }

    for (tag, specifier) in component_modules {
        if out.contains_key(tag) || !protocol.fragments.contains_key(tag) {
            continue;
        }
        if let Some(component) = resolve_one_component(tag, None, Some(specifier), modules_dir) {
            out.insert(tag.clone(), component);
        }
    }

    out
}

fn resolve_one_component(
    tag: &str,
    script_path: Option<&Path>,
    override_specifier: Option<&str>,
    modules_dir: &Path,
) -> Option<ChunkGroupComponent> {
    if let Some(specifier) = override_specifier {
        let file = if specifier.starts_with("./") || specifier.starts_with("../") {
            let (clean, query) = split_specifier_query(specifier);
            crate::lazy_defeats::resolve_relative_module(modules_dir, clean).map(|resolved| {
                let mut portable = portable_path(&resolved);
                if let Some(query) = query {
                    portable.push_str(query);
                }
                portable
            })
        } else {
            None
        };
        return Some(ChunkGroupComponent {
            tag: tag.to_owned(),
            module: specifier.to_owned(),
            file,
        });
    }

    let path = script_path?;
    let abs = std::path::absolute(path).ok()?;
    let module = module_specifier(modules_dir, &abs).unwrap_or_else(|| portable_path(&abs));
    let file = std::fs::canonicalize(&abs)
        .map(|canonical| portable_path(&canonical))
        .unwrap_or_else(|_| portable_path(&abs));
    Some(ChunkGroupComponent {
        tag: tag.to_owned(),
        module,
        file: Some(file),
    })
}

/// Split a relative module specifier into its path portion and optional `?query`
/// (stripping any `#fragment` suffix after the first character).
fn split_specifier_query(specifier: &str) -> (&str, Option<&str>) {
    let without_fragment = match specifier.get(1..).and_then(|rest| rest.find('#')) {
        Some(idx) => &specifier[..idx + 1],
        None => specifier,
    };
    match without_fragment.find('?') {
        Some(q) => (&without_fragment[..q], Some(&without_fragment[q..])),
        None => (without_fragment, None),
    }
}

/// Iteratively collect every `<route>` reachable from `entry` (and nested
/// inside route components) together with its non-lazy scripted components,
/// plus the set of scripted components reachable from route `pending`/`error`
/// boundaries (which must remain outside destination route chunks).
fn collect_route_roots(
    protocol: &WebUIProtocol,
    entry: &str,
    scripted: &BTreeMap<String, ChunkGroupComponent>,
) -> (Vec<RouteRoot>, BTreeSet<String>) {
    let mut routes: Vec<RouteRoot> = Vec::new();
    let mut seen_routes: HashSet<(String, String)> = HashSet::new();
    let mut boundary_tags: BTreeSet<String> = BTreeSet::new();

    // Queue entries: (parent_path, route_node)
    let mut pending_routes: Vec<(String, &WebUIFragmentRoute)> = Vec::new();
    collect_fragment_routes(protocol, entry, "", &mut pending_routes);

    while let Some((parent_path, route)) = pending_routes.pop() {
        let full_path = join_route_path(&parent_path, &route.path);
        let key = (full_path.clone(), route.fragment_id.clone());
        if !seen_routes.insert(key) {
            continue;
        }

        let components = collect_route_non_lazy_components(protocol, route, scripted);
        routes.push(RouteRoot {
            full_path: full_path.clone(),
            fragment_id: route.fragment_id.clone(),
            components,
        });

        for boundary in [
            route.pending_component.as_str(),
            route.error_component.as_str(),
        ] {
            if !boundary.is_empty() {
                collect_non_lazy_closure(protocol, &[boundary], scripted, &mut boundary_tags);
            }
        }

        for child in &route.children {
            pending_routes.push((full_path.clone(), child));
        }
        if !route.fragment_id.is_empty() {
            collect_fragment_routes(
                protocol,
                &route.fragment_id,
                &full_path,
                &mut pending_routes,
            );
        }
        if !route.content_fragment_id.is_empty() {
            collect_fragment_routes(
                protocol,
                &route.content_fragment_id,
                &full_path,
                &mut pending_routes,
            );
        }
    }

    routes.sort_unstable_by(|left, right| {
        left.full_path
            .cmp(&right.full_path)
            .then_with(|| left.fragment_id.cmp(&right.fragment_id))
    });
    (routes, boundary_tags)
}

/// Find direct `<route>` declarations inside `root` without crossing `<if lazy>`
/// or descending into nested `<route>` bodies.
fn collect_fragment_routes<'a>(
    protocol: &'a WebUIProtocol,
    root: &str,
    base_path: &str,
    out: &mut Vec<(String, &'a WebUIFragmentRoute)>,
) {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut pending: Vec<&str> = vec![root];
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for fragment in &list.fragments {
            match fragment.fragment.as_ref() {
                Some(Fragment::Route(route)) => out.push((base_path.to_owned(), route)),
                Some(Fragment::Component(component)) => {
                    pending.push(component.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(repeat)) => pending.push(repeat.fragment_id.as_str()),
                Some(Fragment::IfCond(condition)) if !condition.lazy => {
                    pending.push(condition.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
                    pending.push(attribute.template.as_str());
                }
                _ => {}
            }
        }
    }
}

/// Scripted components reachable from a route level without crossing child
/// `<route>`s or `<if lazy>` boundaries. Route `pending` and `error` boundary
/// components are deliberately excluded so importing them ahead of navigation
/// does not load the destination route's chunk eagerly.
fn collect_route_non_lazy_components(
    protocol: &WebUIProtocol,
    route: &WebUIFragmentRoute,
    scripted: &BTreeMap<String, ChunkGroupComponent>,
) -> BTreeSet<String> {
    let mut components = BTreeSet::new();
    let mut roots: Vec<&str> = Vec::with_capacity(2);
    if !route.fragment_id.is_empty() {
        roots.push(route.fragment_id.as_str());
    }
    if !route.content_fragment_id.is_empty() {
        roots.push(route.content_fragment_id.as_str());
    }
    collect_non_lazy_closure(protocol, &roots, scripted, &mut components);
    components
}

fn collect_non_lazy_closure(
    protocol: &WebUIProtocol,
    roots: &[&str],
    scripted: &BTreeMap<String, ChunkGroupComponent>,
    components: &mut BTreeSet<String>,
) {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut pending: Vec<&str> = Vec::with_capacity(roots.len());

    for &root in roots {
        if !root.is_empty() {
            if scripted.contains_key(root) {
                components.insert(root.to_owned());
            }
            pending.push(root);
        }
    }

    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for fragment in &list.fragments {
            match fragment.fragment.as_ref() {
                Some(Fragment::Component(component)) => {
                    if scripted.contains_key(&component.fragment_id) {
                        components.insert(component.fragment_id.clone());
                    }
                    pending.push(component.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(repeat)) => pending.push(repeat.fragment_id.as_str()),
                Some(Fragment::IfCond(condition)) if !condition.lazy => {
                    pending.push(condition.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
                    pending.push(attribute.template.as_str());
                }
                _ => {}
            }
        }
    }
}

fn build_consumers(route_roots: &[RouteRoot], packs: &[LazyPackFile]) -> Vec<Consumer> {
    let mut path_counts: HashMap<&str, usize> = HashMap::new();
    for route in route_roots {
        *path_counts.entry(route.full_path.as_str()).or_default() += 1;
    }

    let mut consumers = Vec::with_capacity(route_roots.len() + packs.len());
    for route in route_roots {
        let id = if path_counts
            .get(route.full_path.as_str())
            .copied()
            .unwrap_or(0)
            > 1
        {
            format!("route:{}#{}", route.full_path, route.fragment_id)
        } else {
            format!("route:{}", route.full_path)
        };
        consumers.push(Consumer::Route {
            id,
            path: route.full_path.clone(),
            fragment_id: route.fragment_id.clone(),
        });
    }

    let mut sorted_packs: Vec<&LazyPackFile> = packs
        .iter()
        .filter(|pack| !pack.is_shared_chunk())
        .collect();
    sorted_packs.sort_unstable_by(|left, right| left.region.cmp(&right.region));
    for pack in sorted_packs {
        consumers.push(Consumer::Lazy {
            id: format!("lazy:{}", pack.region),
            region: pack.region.clone(),
        });
    }

    consumers
}

fn collect_non_entry_tags<'a>(
    route_roots: &[RouteRoot],
    packs: &[LazyPackFile],
    entry_tags: &BTreeSet<&str>,
    resolved_modules: &'a BTreeMap<String, ChunkGroupComponent>,
) -> Vec<&'a str> {
    let mut set: BTreeSet<&'a str> = BTreeSet::new();
    for route in route_roots {
        for tag in &route.components {
            if !entry_tags.contains(tag.as_str()) {
                if let Some((key, _)) = resolved_modules.get_key_value(tag.as_str()) {
                    set.insert(key.as_str());
                }
            }
        }
    }
    for pack in packs.iter().filter(|pack| !pack.is_shared_chunk()) {
        for tag in &pack.components {
            if !entry_tags.contains(tag.as_str()) {
                if let Some((key, _)) = resolved_modules.get_key_value(tag.as_str()) {
                    set.insert(key.as_str());
                }
            }
        }
    }
    set.into_iter().collect()
}

struct NonEntryGrouping<'a> {
    tags: &'a [&'a str],
    consumers: &'a [Consumer],
    route_roots: &'a [RouteRoot],
    packs: &'a [LazyPackFile],
    resolved_modules: &'a BTreeMap<String, ChunkGroupComponent>,
}

impl NonEntryGrouping<'_> {
    fn append_groups(&self, used_names: &mut HashSet<String>, groups: &mut Vec<ChunkGroup>) {
        let Some(mut matrix) = ConsumerMatrix::new(self.tags.len(), self.consumers.len()) else {
            return;
        };
        let tag_index: HashMap<&str, usize> = self
            .tags
            .iter()
            .enumerate()
            .map(|(idx, tag)| (*tag, idx))
            .collect();

        for (consumer_idx, route) in self.route_roots.iter().enumerate() {
            for tag in &route.components {
                if let Some(&unit) = tag_index.get(tag.as_str()) {
                    matrix.insert(unit, consumer_idx);
                }
            }
        }

        let mut sorted_packs: Vec<&LazyPackFile> = self
            .packs
            .iter()
            .filter(|pack| !pack.is_shared_chunk())
            .collect();
        sorted_packs.sort_unstable_by(|left, right| left.region.cmp(&right.region));
        for (offset, pack) in sorted_packs.iter().enumerate() {
            let consumer_idx = self.route_roots.len() + offset;
            for tag in &pack.components {
                if let Some(&unit) = tag_index.get(tag.as_str()) {
                    matrix.insert(unit, consumer_idx);
                }
            }
        }

        // Group units with identical bitset rows into equivalence classes.
        let mut by_signature: BTreeMap<Vec<u64>, Vec<usize>> = BTreeMap::new();
        for unit in 0..self.tags.len() {
            let sig = matrix.row(unit).to_vec();
            if sig.iter().all(|&word| word == 0) {
                continue;
            }
            by_signature.entry(sig).or_default().push(unit);
        }

        let mut drafts: Vec<GroupDraft> = Vec::with_capacity(by_signature.len());
        for (sig, units) in by_signature {
            let mut active_consumers: Vec<&Consumer> = Vec::new();
            for (idx, consumer) in self.consumers.iter().enumerate() {
                let word = sig[idx / (u64::BITS as usize)];
                if (word & (1u64 << (idx % (u64::BITS as usize)))) != 0 {
                    active_consumers.push(consumer);
                }
            }
            drafts.push(build_draft(
                &active_consumers,
                &units,
                self.tags,
                self.resolved_modules,
            ));
        }

        // Order deterministically: routes -> shared -> lazy -> lazy-shared.
        drafts.sort_unstable_by(|left, right| {
            kind_order(left.kind)
                .cmp(&kind_order(right.kind))
                .then_with(|| left.consumers.cmp(&right.consumers))
                .then_with(|| left.first_tag.cmp(&right.first_tag))
        });

        let mut shared_counter = 0usize;
        let mut lazy_shared_counter = 0usize;
        for draft in drafts {
            let base_name = match draft.kind {
                ChunkGroupKind::Route | ChunkGroupKind::Lazy => draft.preferred_name,
                ChunkGroupKind::Shared => {
                    let name = format!("shared-{shared_counter}");
                    shared_counter += 1;
                    name
                }
                ChunkGroupKind::LazyShared => {
                    let name = format!("lazy-shared-{lazy_shared_counter}");
                    lazy_shared_counter += 1;
                    name
                }
                ChunkGroupKind::Entry => "entry".to_owned(),
            };
            let name = unique_name(&base_name, used_names);
            groups.push(ChunkGroup {
                name,
                kind: draft.kind,
                consumers: draft.consumers,
                routes: draft.routes,
                regions: draft.regions,
                components: draft.components,
            });
        }
    }
}

struct GroupDraft {
    kind: ChunkGroupKind,
    preferred_name: String,
    consumers: Vec<String>,
    routes: Vec<String>,
    regions: Vec<String>,
    components: Vec<ChunkGroupComponent>,
    first_tag: String,
}

fn build_draft(
    active_consumers: &[&Consumer],
    units: &[usize],
    non_entry_tags: &[&str],
    resolved_modules: &BTreeMap<String, ChunkGroupComponent>,
) -> GroupDraft {
    let mut route_count = 0usize;
    let mut lazy_count = 0usize;
    let mut route_paths: BTreeSet<String> = BTreeSet::new();
    let mut regions: BTreeSet<String> = BTreeSet::new();
    let mut consumer_ids: Vec<String> = Vec::with_capacity(active_consumers.len());

    for consumer in active_consumers {
        consumer_ids.push(consumer.id().to_owned());
        match consumer {
            Consumer::Route { path, .. } => {
                route_count += 1;
                route_paths.insert(path.clone());
            }
            Consumer::Lazy { region, .. } => {
                lazy_count += 1;
                regions.insert(region.clone());
            }
        }
    }
    consumer_ids.sort_unstable();

    let (kind, preferred_name) = match (route_count, lazy_count) {
        (1, 0) => {
            let Consumer::Route {
                path, fragment_id, ..
            } = active_consumers[0]
            else {
                unreachable!()
            };
            let slug = route_slug(path, fragment_id);
            (ChunkGroupKind::Route, format!("route-{slug}"))
        }
        (r, _) if r >= 1 => (ChunkGroupKind::Shared, String::new()),
        (0, 1) => {
            let Consumer::Lazy { region, .. } = active_consumers[0] else {
                unreachable!()
            };
            (ChunkGroupKind::Lazy, format!("lazy-{}", lazy_slug(region)))
        }
        _ => (ChunkGroupKind::LazyShared, String::new()),
    };

    let mut components: Vec<ChunkGroupComponent> = units
        .iter()
        .filter_map(|&unit| resolved_modules.get(non_entry_tags[unit]).cloned())
        .collect();
    components.sort_unstable_by(|left, right| left.tag.cmp(&right.tag));
    let first_tag = components
        .first()
        .map(|c| c.tag.clone())
        .unwrap_or_default();

    GroupDraft {
        kind,
        preferred_name,
        consumers: consumer_ids,
        routes: route_paths.into_iter().collect(),
        regions: regions.into_iter().collect(),
        components,
        first_tag,
    }
}

const fn kind_order(kind: ChunkGroupKind) -> u8 {
    match kind {
        ChunkGroupKind::Entry => 0,
        ChunkGroupKind::Route => 1,
        ChunkGroupKind::Shared => 2,
        ChunkGroupKind::Lazy => 3,
        ChunkGroupKind::LazyShared => 4,
    }
}

fn join_route_path(parent: &str, child: &str) -> String {
    let child_trimmed = child.trim();
    if child_trimmed.starts_with('/') {
        return normalize_route_path(child_trimmed);
    }
    let parent_trimmed = parent.trim_end_matches('/');
    let child_rel = child_trimmed.trim_start_matches('/');
    if child_rel.is_empty() {
        return if parent_trimmed.is_empty() {
            "/".to_owned()
        } else {
            normalize_route_path(parent_trimmed)
        };
    }
    let mut joined = String::with_capacity(parent_trimmed.len() + child_rel.len() + 2);
    if parent_trimmed.is_empty() {
        joined.push('/');
    } else {
        if !parent_trimmed.starts_with('/') {
            joined.push('/');
        }
        joined.push_str(parent_trimmed);
        joined.push('/');
    }
    joined.push_str(child_rel);
    normalize_route_path(&joined)
}

fn normalize_route_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_owned();
    }
    let mut out = String::with_capacity(trimmed.len() + 1);
    for segment in trimmed.split('/').filter(|seg| !seg.is_empty()) {
        out.push('/');
        out.push_str(segment);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn route_slug(path: &str, fragment_id: &str) -> String {
    let slug = sanitize_slug(path);
    if slug.is_empty() {
        let fallback = sanitize_slug(fragment_id);
        if fallback.is_empty() {
            "index".to_owned()
        } else {
            fallback
        }
    } else {
        slug
    }
}

fn lazy_slug(region: &str) -> String {
    // Regions have the canonical shape `<owner>::lazy:@<index>`.
    if let Some((owner, index)) = region.split_once("::lazy:@") {
        let owner_slug = sanitize_slug(owner);
        let index_slug = sanitize_slug(index);
        if !owner_slug.is_empty() && !index_slug.is_empty() {
            return format!("{owner_slug}-{index_slug}");
        }
    }
    let fallback = sanitize_slug(region);
    if fallback.is_empty() {
        "region".to_owned()
    } else {
        fallback
    }
}

fn sanitize_slug(input: &str) -> String {
    let mut slug = String::with_capacity(input.len());
    let mut prev_dash = true;
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() {
            slug.push(byte.to_ascii_lowercase() as char);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

fn unique_name(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}-{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_and_lazy_slugs_are_clean_and_deterministic() {
        assert_eq!(route_slug("/", "home-page"), "home-page");
        assert_eq!(route_slug("/chats", "chats-page"), "chats");
        assert_eq!(route_slug("/chats/:id", "chat-thread"), "chats-id");
        assert_eq!(
            route_slug("/settings/account", "account-page"),
            "settings-account"
        );
        assert_eq!(lazy_slug("chats-page::lazy:@0"), "chats-page-0");
        assert_eq!(lazy_slug("app-shell::lazy:@12"), "app-shell-12");
    }

    #[test]
    fn route_path_joining_normalizes_slashes_and_index_children() {
        assert_eq!(join_route_path("", "/chats"), "/chats");
        assert_eq!(join_route_path("/chats", ""), "/chats");
        assert_eq!(join_route_path("/chats", ":id"), "/chats/:id");
        assert_eq!(join_route_path("/", "settings"), "/settings");
        assert_eq!(join_route_path("/chats/", "/absolute"), "/absolute");
    }
}
