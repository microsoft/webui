// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time CSS bundling.
//!
//! Every component stylesheet is render-blocking, so shipping one file per
//! component costs a request each and forfeits cross-file compression. Bundling
//! merges component stylesheets into chunks, and splits chunks so a stylesheet
//! reached from several CSS trees is downloaded and cached once instead of
//! being duplicated into every route bundle.
//!
//! # Delivery is unchanged
//!
//! Bundling composes with the `CssStrategy` rather than replacing it: it decides
//! *how stylesheets are grouped*, while the strategy decides *how they reach the
//! page*. A Link build gets fewer `<link>` tags and a Style build fewer inline
//! blocks. Module delivery is already inlined and therefore rejects bundling.
//!
//! # Cascade order is preserved exactly
//!
//! Merging stylesheets rewrites the order the browser sees rules in, which can
//! silently change computed styles. Two rules make that impossible here.
//!
//! *Only components with an identical set of consuming CSS trees may merge.*
//! Every tree that needs one member therefore needs all of them, so no tree ever
//! receives a rule it would not have received unbundled.
//!
//! *A chunk's members must be contiguous and identically ordered in every
//! consuming closure.* Walking a closure and emitting each chunk at its first
//! member then reproduces the unbundled rule sequence exactly. Both properties
//! are checked rather than assumed: any incompatible chunk is split back into
//! single-component chunks. Correctness never depends on the grouping heuristic
//! being clever.
//!
//! # Authored-Shadow stylesheets are never merged
//!
//! Parsing resolves an authored-Shadow component's own stylesheet into artifacts
//! that address it by tag, long before chunks exist: the `css_href` a plugin
//! injects into the shadow template it builds roots from, and the module
//! specifier recorded on `shadowrootadoptedstylesheets`. Keeping those
//! stylesheets in single-component chunks keeps both references correct, because
//! such a chunk is named after its sole member and carries that member's exact
//! bytes. Light components carry no such parse-time identity and merge freely,
//! which under a Light-first default is nearly all of them.

use std::collections::{BTreeMap, HashMap, HashSet};

use webui_parser::{
    lower_cascade_layers_detailed, minify_css, CssLinkOptions, CssMinifyOptions, LayerLowerOptions,
};
use webui_protocol::{web_ui_fragment, CssStrategy, StyleChunk, WebUIProtocol};

use crate::chunking::{group_runs, ConsumerMatrix};
use crate::WebUIError;

/// One declarative CSS bundle tier evaluated in declaration order.
///
/// Explicit tiers allow applications to group stylesheets into coarse chunks
/// (for example a startup shell tier plus per-route Frame-0 tiers) beyond the
/// automatic identical-consumer heuristic. Earlier tiers claim shared
/// stylesheets first so later route tiers only absorb route-specific rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CssBundleTier {
    /// Stable tier name used to name the emitted chunk (`_tier-<name>`).
    /// Must be non-empty and contain only ASCII alphanumerics, `-`, or `_`.
    pub name: String,
    /// Closure roots whose stylesheets belong to this tier (e.g., `"index.html"`,
    /// route component tags, or lazy region IDs).
    pub roots: Vec<String>,
    /// Optional explicit component tags to include in this tier in addition to
    /// components collected from [`Self::roots`].
    pub components: Vec<String>,
    /// Optional consuming-root allowlist: when non-empty, only components whose
    /// consuming roots are a subset of `exclusive_to` are absorbed into this
    /// tier, leaving shared components available for other tiers or standalone
    /// chunks.
    pub exclusive_to: Vec<String>,
}

/// One bundled CSS chunk entry recorded in [`CssManifest`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CssManifestChunk {
    /// Emitted Link-mode filename (content-hashed when the filename template
    /// includes `[hash]`), or empty for inline `Style` chunks.
    pub href: String,
    /// Ordered component tags merged into this chunk (in cascade order).
    pub members: Vec<String>,
    /// Declarative tier name when produced by a [`CssBundleTier`], or `None`
    /// for automatically grouped chunks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
}

/// Structured mapping of logical CSS resources, bundled chunks, and per-root
/// style closures to their emitted content-hashed CSS assets.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CssManifest {
    /// Logical resource name (component tag or chunk name) mapped to its
    /// emitted CSS filename.
    ///
    /// When standalone files are pruned under CSS bundling, absorbed components
    /// map to their covering chunk's emitted filename so every value refers to
    /// a real emitted asset in [`crate::BuildResult::css_files`].
    pub logical_to_hashed: BTreeMap<String, String>,
    /// Bundled chunks keyed by chunk name (`_tier-<name>`, `_chunk-...`, or
    /// single-member component tag). Empty when CSS bundling is disabled.
    pub chunks: BTreeMap<String, CssManifestChunk>,
    /// Ordered emitted stylesheet filenames (Link mode) or logical resource
    /// names (inline Style/Module mode) for each CSS tree root (entry document,
    /// route bodies/boundaries, lazy regions, and Shadow roots).
    pub route_closures: BTreeMap<String, Vec<String>>,
}

/// Configuration for [`bundle_style_chunks`].
pub(crate) struct BundleStyleConfig<'a> {
    pub(crate) entry: &'a str,
    pub(crate) tiers: &'a [CssBundleTier],
    pub(crate) lower_cascade_layers: &'a [String],
    pub(crate) minify_options: Option<CssMinifyOptions>,
}

/// Output of [`bundle_style_chunks`].
#[derive(Debug)]
pub(crate) struct StyleBundleOutput {
    pub(crate) files: Vec<(String, String)>,
    pub(crate) chunk_tiers: HashMap<String, String>,
}

/// Plan, name, and install bundled CSS chunks on `protocol`.
///
/// `css_by_tag` supplies each component's compiled stylesheet. Link builds have
/// already moved that text into standalone files, so it cannot be read back off
/// the protocol.
///
/// Returns the chunk files a Link build must write plus tier attribution for
/// [`CssManifest`]. Style and Module builds carry chunk bytes in the protocol
/// and return no files.
pub(crate) fn bundle_style_chunks(
    protocol: &mut WebUIProtocol,
    css_by_tag: &HashMap<&str, &str>,
    css_link_options: &CssLinkOptions,
    config: &BundleStyleConfig<'_>,
) -> Result<StyleBundleOutput, WebUIError> {
    let roots = collect_roots(protocol, config.entry);
    validate_tiers(protocol, &roots, config.tiers)?;
    let Some(plan) = plan_chunks(protocol, &roots, config.tiers)? else {
        return Ok(StyleBundleOutput {
            files: Vec::new(),
            chunk_tiers: HashMap::new(),
        });
    };
    for chunk in &plan.chunks {
        for tag in &chunk.component_tags {
            let css = css_by_tag
                .get(tag.as_str())
                .ok_or_else(|| missing_css(tag))?;
            if contains_top_level_import(css) {
                return Err(css_bundle_import(tag));
            }
        }
    }

    let default_strategy = protocol.css_strategy();
    let mut files = Vec::new();
    let mut chunks = Vec::with_capacity(plan.chunks.len());
    let mut chunk_tiers = HashMap::new();
    let mut layered_chunks = HashSet::new();
    for chunk in &plan.chunks {
        let mut css = concatenate(&chunk.component_tags, css_by_tag)?;
        let name = chunk
            .explicit_name
            .clone()
            .unwrap_or_else(|| chunk_name(&chunk.component_tags));
        if !config.lower_cascade_layers.is_empty() {
            let lowered = lower_cascade_layers_detailed(
                &css,
                &LayerLowerOptions {
                    layers: config.lower_cascade_layers,
                },
            )
            .map_err(|err| layer_lower_chunk_error(&name, &err))?;
            if lowered.had_layered_rules {
                layered_chunks.insert(name.clone());
            }
            if let std::borrow::Cow::Owned(rewritten) = lowered.css {
                css = match config.minify_options {
                    Some(opts) => minify_css(&rewritten, opts),
                    None => rewritten,
                };
            }
        }
        let chunk_strategy = chunk
            .component_tags
            .first()
            .map_or(default_strategy, |tag| protocol.component_css_strategy(tag));
        if let Some(tier_name) = &chunk.tier {
            chunk_tiers.insert(name.clone(), tier_name.clone());
        }
        let mut record = StyleChunk {
            name,
            css: String::new(),
            css_href: String::new(),
            component_tags: chunk.component_tags.clone(),
            css_strategy: (chunk_strategy != default_strategy).then_some(chunk_strategy as i32),
        };
        if chunk_strategy == CssStrategy::Link {
            let resolved = css_link_options.resolve_chunk(&record.name, &css);
            record.css_href.clone_from(&resolved.filename);
            files.push((resolved.filename, css));
        } else {
            record.css = css;
        }
        chunks.push(record);
    }

    for (root, chunk_ids) in plan.root_chunks {
        if let Some(closure) = protocol.style_closures.get_mut(&root) {
            closure.style_chunks = chunk_ids;
        }
    }
    protocol.style_chunks = chunks;
    if !layered_chunks.is_empty() {
        validate_lowered_layer_scope(protocol, config.entry, &layered_chunks)?;
    }
    Ok(StyleBundleOutput { files, chunk_tiers })
}

/// Verify that lowered `@layer` rules within each CSS tree (the Document
/// Light-DOM tree and each isolated ShadowRoot) live in at most one emitted
/// stylesheet that is guaranteed to install first in that tree across initial
/// SSR, client route navigation, and lazy-region activation.
///
/// Lowered layered selectors all share the `:where(...)` specificity floor, so
/// layer rank and intra-layer specificity are encoded by emission order within
/// a stylesheet. Splitting layered rules across multiple stylesheets in the
/// same CSS tree — or allowing an unlayered stylesheet to load ahead of a
/// lowered-layer stylesheet on any navigation or lazy activation path — would
/// let later-installed rules invert layer or specificity precedence.
pub(crate) fn validate_lowered_layer_scope(
    protocol: &WebUIProtocol,
    entry: &str,
    layered_resources: &HashSet<String>,
) -> Result<(), WebUIError> {
    if layered_resources.is_empty() {
        return Ok(());
    }
    let chunk_index = protocol.style_chunk_index();
    let roots = collect_roots(protocol, entry);
    let trees = collect_css_tree_closures(protocol, entry, &roots);

    for (tree_owner, closures) in trees {
        let tree_label = if tree_owner == entry {
            "Document Light-DOM CSS tree".to_string()
        } else {
            format!("ShadowRoot <{tree_owner}>")
        };
        validate_single_tree_layered_scope(
            protocol,
            &chunk_index,
            layered_resources,
            (tree_owner, &tree_label),
            &closures,
        )?;
    }
    Ok(())
}

fn validate_single_tree_layered_scope(
    protocol: &WebUIProtocol,
    chunk_index: &HashMap<&str, u32>,
    layered_resources: &HashSet<String>,
    tree: (&str, &str),
    closures: &[&str],
) -> Result<(), WebUIError> {
    let (tree_owner, tree_label) = tree;
    let mut closure_units: Vec<(&str, Vec<&str>)> = Vec::with_capacity(closures.len());
    let mut tree_layered: Vec<&str> = Vec::new();
    for &root in closures {
        let units = resolved_closure_unit_names(protocol, root, chunk_index);
        for &unit in &units {
            if layered_resources.contains(unit) {
                tree_layered.push(unit);
            }
        }
        closure_units.push((root, units));
    }
    tree_layered.sort_unstable();
    tree_layered.dedup();
    if tree_layered.is_empty() {
        return Ok(());
    }
    if tree_layered.len() > 1 {
        return Err(cross_stylesheet_layers_error(tree_label, &tree_layered));
    }
    let layered = tree_layered[0];

    let root_installs_layered_first = closure_units
        .iter()
        .find(|(root_name, _)| *root_name == tree_owner)
        .is_some_and(|(_, units)| units.first() == Some(&layered));

    for (root_name, units) in &closure_units {
        let Some(&first) = units.first() else {
            continue;
        };
        if first == layered {
            continue;
        }
        // The tree owner itself must never install an unlayered sheet ahead of
        // `layered`. When the tree owner installs `layered` first, descendant
        // route/lazy closures run after `layered` is already mounted unless
        // they themselves list an unlayered sheet before `layered`. When the
        // tree owner is empty, every non-empty closure in the tree must start
        // with `layered` so client navigation (A -> B) cannot append `layered`
        // after an unlayered sheet.
        if *root_name == tree_owner || !root_installs_layered_first || units.contains(&layered) {
            return Err(non_first_layered_stylesheet_error(
                &format!("{tree_label} (closure `{root_name}`)"),
                layered,
                first,
            ));
        }
    }
    Ok(())
}

struct TreeWalkState<'a> {
    entry: &'a str,
    trees: BTreeMap<&'a str, Vec<&'a str>>,
    assigned: HashSet<&'a str>,
    work: Vec<(&'a str, &'a str)>,
}

/// Partition every CSS closure root into its containing CSS tree owner
/// (`entry` for the Document tree, or a Shadow component tag for its isolated
/// `ShadowRoot`), preserving the tree owner itself as the first entry.
fn collect_css_tree_closures<'a>(
    protocol: &'a WebUIProtocol,
    entry: &'a str,
    roots: &[&'a str],
) -> BTreeMap<&'a str, Vec<&'a str>> {
    let mut owners: Vec<&'a str> = Vec::new();
    if protocol.style_closures.contains_key(entry) {
        owners.push(entry);
    }
    for &root in roots {
        if root != entry && protocol.component_uses_shadow_dom(root) {
            owners.push(root);
        }
    }

    let mut state = TreeWalkState {
        entry,
        trees: BTreeMap::new(),
        assigned: owners.iter().copied().collect(),
        work: Vec::new(),
    };
    for &owner in &owners {
        state.trees.entry(owner).or_default().push(owner);
    }

    for &owner in &owners {
        collect_tree_descendant_closures(protocol, owner, &mut state);
    }

    // Any closure root not reachable from `entry` or a Shadow component
    // defaults to the Document tree so no root is ever skipped.
    let fallback_tree = state.trees.entry(entry).or_default();
    for &root in roots {
        if !state.assigned.contains(root) {
            fallback_tree.push(root);
        }
    }

    for (owner, closures) in &mut state.trees {
        closures.sort_unstable();
        closures.dedup();
        if let Some(pos) = closures.iter().position(|root| root == owner) {
            closures[..=pos].rotate_right(1);
        }
    }
    state.trees
}

fn collect_tree_descendant_closures<'a>(
    protocol: &'a WebUIProtocol,
    owner: &'a str,
    state: &mut TreeWalkState<'a>,
) {
    let owner_targets_document = owner == state.entry && !protocol.component_uses_shadow_dom(owner);
    state.work.clear();
    state.work.push((owner, owner));
    let mut visited: HashSet<(&'a str, &'a str)> = HashSet::new();

    while let Some((tree, frag_id)) = state.work.pop() {
        if !visited.insert((tree, frag_id)) {
            continue;
        }
        let Some(list) = protocol.fragments.get(frag_id) else {
            continue;
        };
        for fragment in &list.fragments {
            match fragment.fragment.as_ref() {
                Some(web_ui_fragment::Fragment::Component(comp)) => {
                    let tag = comp.fragment_id.as_str();
                    if !protocol.component_uses_shadow_dom(tag) {
                        state.work.push((tree, tag));
                    }
                }
                Some(web_ui_fragment::Fragment::ForLoop(for_loop)) => {
                    state.work.push((tree, for_loop.fragment_id.as_str()));
                }
                Some(web_ui_fragment::Fragment::IfCond(if_cond)) => {
                    let body = if_cond.fragment_id.as_str();
                    if if_cond.lazy && protocol.style_closures.contains_key(body) {
                        state.trees.entry(tree).or_default().push(body);
                        state.assigned.insert(body);
                    }
                    state.work.push((tree, body));
                }
                Some(web_ui_fragment::Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    state.work.push((tree, attr.template.as_str()));
                }
                Some(web_ui_fragment::Fragment::Route(route)) => {
                    enqueue_route_tree_closures(
                        protocol,
                        (tree, owner_targets_document && tree == state.entry),
                        route,
                        state,
                    );
                }
                _ => {}
            }
        }
    }
}

fn enqueue_route_tree_closures<'a>(
    protocol: &'a WebUIProtocol,
    initial: (&'a str, bool),
    root_route: &'a webui_protocol::WebUIFragmentRoute,
    state: &mut TreeWalkState<'a>,
) {
    let mut routes = vec![(initial.0, initial.1, root_route)];
    while let Some((tree, parent_targets_document, route)) = routes.pop() {
        if !route.content_fragment_id.is_empty() {
            state.work.push((tree, route.content_fragment_id.as_str()));
        }
        let route_targets_document = parent_targets_document
            && !protocol.component_uses_shadow_dom(route.fragment_id.as_str());
        for (is_body, candidate) in [
            (true, route.fragment_id.as_str()),
            (false, route.pending_component.as_str()),
            (false, route.error_component.as_str()),
        ] {
            if candidate.is_empty()
                || !protocol.style_closures.contains_key(candidate)
                || protocol.component_uses_shadow_dom(candidate)
            {
                continue;
            }
            state.trees.entry(tree).or_default().push(candidate);
            if is_body && route_targets_document && tree != state.entry {
                // `webui-handler`'s `collect_chain_from_children` keeps
                // `targets_document` true across Light -> Light nested routes
                // even when the parent renders `<outlet>` inside a Shadow child,
                // so SSR `emit_active_route_styles` also emits this route's
                // stylesheet into the Document `<head>`.
                state.trees.entry(state.entry).or_default().push(candidate);
            }
            state.assigned.insert(candidate);
            state.work.push((tree, candidate));
        }
        if !route.children.is_empty() {
            let child_tree = if route.fragment_id.is_empty() {
                tree
            } else {
                find_outlet_tree(protocol, route.fragment_id.as_str(), tree)
            };
            for child in &route.children {
                routes.push((child_tree, route_targets_document, child));
            }
        }
    }
}

fn find_outlet_tree<'a>(
    protocol: &'a WebUIProtocol,
    fragment_id: &'a str,
    enclosing_tree: &'a str,
) -> &'a str {
    let start_tree = if protocol.component_uses_shadow_dom(fragment_id) {
        fragment_id
    } else {
        enclosing_tree
    };
    let mut work = vec![(start_tree, fragment_id)];
    let mut visited = HashSet::new();
    while let Some((tree, id)) = work.pop() {
        if !visited.insert((tree, id)) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for fragment in &list.fragments {
            match fragment.fragment.as_ref() {
                Some(web_ui_fragment::Fragment::Outlet(_)) => return tree,
                Some(web_ui_fragment::Fragment::Component(comp)) => {
                    let tag = comp.fragment_id.as_str();
                    let next_tree = if protocol.component_uses_shadow_dom(tag) {
                        tag
                    } else {
                        tree
                    };
                    work.push((next_tree, tag));
                }
                Some(web_ui_fragment::Fragment::ForLoop(for_loop)) => {
                    work.push((tree, for_loop.fragment_id.as_str()));
                }
                Some(web_ui_fragment::Fragment::IfCond(if_cond)) => {
                    work.push((tree, if_cond.fragment_id.as_str()));
                }
                _ => {}
            }
        }
    }
    start_tree
}

fn resolved_closure_unit_names<'a>(
    protocol: &'a WebUIProtocol,
    root: &str,
    chunk_index: &HashMap<&str, u32>,
) -> Vec<&'a str> {
    let Some(closure) = protocol.style_closures.get(root) else {
        return Vec::new();
    };
    let unit_count = WebUIProtocol::style_closure_unit_count(closure);
    let mut names = Vec::with_capacity(unit_count);
    let mut seen = HashSet::with_capacity(unit_count);
    for position in 0..unit_count {
        let Some(unit) = protocol.style_closure_unit(closure, chunk_index, position) else {
            continue;
        };
        if seen.insert(unit.name) {
            names.push(unit.name);
        }
    }
    names
}

/// Remove standalone per-component Link CSS files that are completely absorbed
/// into bundled chunks and not referenced by static component assets.
pub(crate) fn prune_superseded_standalone_css(
    protocol: &WebUIProtocol,
    css_files: &mut Vec<(String, String)>,
    asset_referenced_hrefs: &HashSet<String>,
) {
    if protocol.style_chunks.is_empty() {
        return;
    }
    let chunk_index = protocol.style_chunk_index();
    let mut retained: HashSet<&str> =
        HashSet::with_capacity(protocol.style_chunks.len() + asset_referenced_hrefs.len());
    for chunk in &protocol.style_chunks {
        if !chunk.css_href.is_empty() {
            retained.insert(chunk.css_href.as_str());
        }
    }
    for (tag, component) in &protocol.components {
        if !component.css_href.is_empty() && !chunk_index.contains_key(tag.as_str()) {
            retained.insert(component.css_href.as_str());
        }
    }
    for href in asset_referenced_hrefs {
        retained.insert(href.as_str());
    }
    css_files.retain(|(name, _)| retained.contains(name.as_str()));
}

/// Construct a deterministic [`CssManifest`] for `protocol` and its emitted
/// `css_files`.
pub(crate) fn build_css_manifest(
    protocol: &WebUIProtocol,
    entry: &str,
    css_files: &[(String, String)],
    chunk_tiers: &HashMap<String, String>,
) -> CssManifest {
    let emitted: HashSet<&str> = css_files.iter().map(|(name, _)| name.as_str()).collect();
    let chunk_index = protocol.style_chunk_index();
    let mut logical_to_hashed = BTreeMap::new();
    let mut chunks = BTreeMap::new();

    for chunk in &protocol.style_chunks {
        if !chunk.css_href.is_empty() {
            logical_to_hashed.insert(chunk.name.clone(), chunk.css_href.clone());
        }
        chunks.insert(
            chunk.name.clone(),
            CssManifestChunk {
                href: chunk.css_href.clone(),
                members: chunk.component_tags.clone(),
                tier: chunk_tiers.get(&chunk.name).cloned(),
            },
        );
    }

    for (tag, component) in &protocol.components {
        if component.css_href.is_empty() {
            continue;
        }
        if emitted.contains(component.css_href.as_str()) {
            logical_to_hashed.insert(tag.clone(), component.css_href.clone());
        } else if let Some(chunk_id) = chunk_index.get(tag.as_str()).copied() {
            if let Some(chunk) = protocol.style_chunks.get(chunk_id as usize) {
                if !chunk.css_href.is_empty() {
                    logical_to_hashed.insert(tag.clone(), chunk.css_href.clone());
                }
            }
        }
    }

    let roots = collect_roots(protocol, entry);
    let mut route_closures = BTreeMap::new();
    for root in roots {
        let Some(closure) = protocol.style_closures.get(root) else {
            continue;
        };
        let unit_count = WebUIProtocol::style_closure_unit_count(closure);
        let mut items = Vec::with_capacity(unit_count);
        let mut seen = HashSet::with_capacity(unit_count);
        for position in 0..unit_count {
            let Some(unit) = protocol.style_closure_unit(closure, &chunk_index, position) else {
                continue;
            };
            if !seen.insert(unit.name) {
                continue;
            }
            let entry_value = match unit.strategy {
                CssStrategy::Link => unit.resource.unwrap_or(unit.name),
                CssStrategy::Style | CssStrategy::Module => unit.name,
            };
            items.push(entry_value.to_string());
        }
        route_closures.insert(root.to_string(), items);
    }

    CssManifest {
        logical_to_hashed,
        chunks,
        route_closures,
    }
}

fn validate_tiers(
    protocol: &WebUIProtocol,
    css_tree_roots: &[&str],
    tiers: &[CssBundleTier],
) -> Result<(), WebUIError> {
    let mut seen_names = HashSet::with_capacity(tiers.len());
    for tier in tiers {
        if tier.name.is_empty()
            || !tier
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(invalid_tier_name(&tier.name));
        }
        if !seen_names.insert(tier.name.as_str()) {
            return Err(duplicate_tier_name(&tier.name));
        }
        if tier.roots.is_empty() && tier.components.is_empty() {
            return Err(empty_tier_definition(&tier.name));
        }
        for root in &tier.roots {
            if !protocol.style_closures.contains_key(root) {
                return Err(unknown_tier_root(&tier.name, "roots", root));
            }
        }
        for root in &tier.exclusive_to {
            if !css_tree_roots.contains(&root.as_str()) {
                return Err(unknown_tier_exclusive_root(&tier.name, root));
            }
        }
        for tag in &tier.components {
            if !protocol.components.contains_key(tag) && !protocol.fragments.contains_key(tag) {
                return Err(unknown_tier_component(&tier.name, tag));
            }
        }
    }
    Ok(())
}

struct ChunkDraft {
    explicit_name: Option<String>,
    tier: Option<String>,
    component_tags: Vec<String>,
}

struct PlannedChunk {
    explicit_name: Option<String>,
    tier: Option<String>,
    locked: bool,
    members: Vec<usize>,
}

struct BundlePlan {
    chunks: Vec<ChunkDraft>,
    root_chunks: Vec<(String, Vec<u32>)>,
}

/// Group every styled component into exactly one chunk.
///
/// Returns `None` when the build has no component stylesheets to bundle.
fn plan_chunks(
    protocol: &WebUIProtocol,
    roots: &[&str],
    tiers: &[CssBundleTier],
) -> Result<Option<BundlePlan>, WebUIError> {
    let components = collect_components(protocol, roots, tiers);
    if components.is_empty() {
        return Ok(None);
    }
    // A component belongs to exactly one chunk, so bounding the component count
    // bounds the chunk indices the protocol stores as `u32` handles.
    u32::try_from(components.len()).map_err(|_| style_bundle_graph_too_large())?;

    let index: HashMap<&str, usize> = components
        .iter()
        .enumerate()
        .map(|(id, tag)| (*tag, id))
        .collect();
    let root_ids: HashMap<&str, usize> = roots
        .iter()
        .enumerate()
        .map(|(id, root)| (*root, id))
        .collect();
    let mut consumers = ConsumerMatrix::new(components.len(), roots.len())
        .ok_or_else(style_bundle_graph_too_large)?;
    for (root_id, root) in roots.iter().enumerate() {
        for tag in closure_tags(protocol, root) {
            if let Some(component) = index.get(tag.as_str()) {
                consumers.insert(*component, root_id);
            }
        }
    }

    let isolated: Vec<bool> = components
        .iter()
        .map(|tag| {
            protocol.component_uses_shadow_dom(tag)
                || protocol.component_css_strategy(tag) == CssStrategy::Module
        })
        .collect();
    let strategies: Vec<CssStrategy> = components
        .iter()
        .map(|tag| protocol.component_css_strategy(tag))
        .collect();
    let traits = ComponentChunkTraits {
        isolated: &isolated,
        strategies: &strategies,
    };
    let mut owner = vec![usize::MAX; components.len()];
    let mut chunks: Vec<PlannedChunk> = Vec::new();

    // Phase 1: Assign declarative tiers in declaration order.
    assign_declarative_tiers(
        protocol,
        tiers,
        &TierPlanningContext {
            index: &index,
            root_ids: &root_ids,
            root_count: roots.len(),
            traits: &traits,
            consumers: &consumers,
        },
        &mut owner,
        &mut chunks,
    );

    // Phase 2: Group remaining unassigned components via consumer-set runs.
    for root in roots {
        let unassigned: Vec<usize> = closure_tags(protocol, root)
            .iter()
            .filter_map(|tag| index.get(tag.as_str()).copied())
            .filter(|component| owner[*component] == usize::MAX)
            .collect();
        assign_chunks(&unassigned, &traits, &consumers, &mut owner, &mut chunks);
    }
    // Any styled component declared only in `tier.components` (not in a root
    // closure) that was isolated still needs a chunk owner.
    for (component, slot) in owner.iter_mut().enumerate() {
        if *slot == usize::MAX {
            *slot = chunks.len();
            chunks.push(PlannedChunk {
                explicit_name: None,
                tier: None,
                locked: false,
                members: vec![component],
            });
        }
    }

    split_incompatible_chunks(protocol, roots, &index, &mut owner, &mut chunks);

    let chunk_drafts: Vec<ChunkDraft> = chunks
        .into_iter()
        .map(|chunk| ChunkDraft {
            explicit_name: chunk.explicit_name,
            tier: chunk.tier,
            component_tags: chunk
                .members
                .into_iter()
                .map(|component| components[component].to_string())
                .collect(),
        })
        .collect();
    let chunk_count = chunk_drafts.len();
    let root_chunks = roots
        .iter()
        .map(|root| {
            (
                (*root).to_string(),
                chunk_sequence(protocol, root, &index, &owner, chunk_count),
            )
        })
        .collect();

    Ok(Some(BundlePlan {
        chunks: chunk_drafts,
        root_chunks,
    }))
}

struct TierPlanningContext<'a> {
    index: &'a HashMap<&'a str, usize>,
    root_ids: &'a HashMap<&'a str, usize>,
    root_count: usize,
    traits: &'a ComponentChunkTraits<'a>,
    consumers: &'a ConsumerMatrix,
}

fn assign_declarative_tiers(
    protocol: &WebUIProtocol,
    tiers: &[CssBundleTier],
    ctx: &TierPlanningContext<'_>,
    owner: &mut [usize],
    chunks: &mut Vec<PlannedChunk>,
) {
    let words = ctx.root_count.div_ceil(u64::BITS as usize);
    let mut allowed_mask = vec![0u64; words];
    let mut seen_candidate = vec![false; owner.len()];

    for tier in tiers {
        let has_exclusive = !tier.exclusive_to.is_empty();
        if has_exclusive {
            allowed_mask.fill(0);
            for root in &tier.exclusive_to {
                if let Some(&root_id) = ctx.root_ids.get(root.as_str()) {
                    allowed_mask[root_id / u64::BITS as usize] |=
                        1u64 << (root_id % u64::BITS as usize);
                }
            }
        }

        seen_candidate.fill(false);
        let mut by_strategy: Vec<(CssStrategy, Vec<usize>)> = Vec::new();
        let mut push_candidate = |component: usize| {
            if seen_candidate[component]
                || owner[component] != usize::MAX
                || ctx.traits.isolated[component]
            {
                return;
            }
            if has_exclusive
                && !consumer_row_within_mask(ctx.consumers.row(component), &allowed_mask)
            {
                return;
            }
            seen_candidate[component] = true;
            let strategy = ctx.traits.strategies[component];
            if let Some((_, list)) = by_strategy.iter_mut().find(|(s, _)| *s == strategy) {
                list.push(component);
            } else {
                by_strategy.push((strategy, vec![component]));
            }
        };

        for root in &tier.roots {
            for tag in closure_tags(protocol, root) {
                if let Some(&component) = ctx.index.get(tag.as_str()) {
                    push_candidate(component);
                }
            }
        }
        for tag in &tier.components {
            if let Some(&component) = ctx.index.get(tag.as_str()) {
                push_candidate(component);
            }
        }

        let multi_strategy = by_strategy.len() > 1;
        for (strategy, members) in by_strategy {
            let explicit_name = if multi_strategy {
                format!("_tier-{}-{}", tier.name, strategy.wire_name())
            } else {
                format!("_tier-{}", tier.name)
            };
            let chunk_id = chunks.len();
            for &member in &members {
                owner[member] = chunk_id;
            }
            chunks.push(PlannedChunk {
                explicit_name: Some(explicit_name),
                tier: Some(tier.name.clone()),
                locked: true,
                members,
            });
        }
    }
}

fn consumer_row_within_mask(row: &[u64], allowed_mask: &[u64]) -> bool {
    row.iter()
        .zip(allowed_mask.iter())
        .all(|(bits, allowed)| (bits & !allowed) == 0)
}

/// Assign every still-unowned component of one closure to a chunk.
///
/// Components marked `isolated` each get a chunk of their own; the stretches
/// between them are grouped by identical consumer sets. Splitting on isolated
/// members rather than filtering them out keeps the surviving members in closure
/// order, so chunks stay contiguous and the cascade is preserved.
struct ComponentChunkTraits<'a> {
    isolated: &'a [bool],
    strategies: &'a [CssStrategy],
}

fn assign_chunks(
    unassigned: &[usize],
    traits: &ComponentChunkTraits<'_>,
    consumers: &ConsumerMatrix,
    owner: &mut [usize],
    chunks: &mut Vec<PlannedChunk>,
) {
    let mut start = 0;
    while start < unassigned.len() {
        let component = unassigned[start];
        if traits.isolated[component] {
            owner[component] = chunks.len();
            chunks.push(PlannedChunk {
                explicit_name: None,
                tier: None,
                locked: false,
                members: vec![component],
            });
            start += 1;
            continue;
        }
        let strategy = traits.strategies[component];
        let mut end = start;
        while end < unassigned.len()
            && !traits.isolated[unassigned[end]]
            && traits.strategies[unassigned[end]] == strategy
        {
            end += 1;
        }
        let segment = &unassigned[start..end];
        for run in group_runs(segment, consumers) {
            let members = segment[run].to_vec();
            for member in &members {
                owner[*member] = chunks.len();
            }
            chunks.push(PlannedChunk {
                explicit_name: None,
                tier: None,
                locked: false,
                members,
            });
        }
        start = end;
    }
}

/// Break apart any auto-grouped chunk whose members are not contiguous and
/// identically ordered in every closure that consumes it.
///
/// Explicit declarative tier chunks (`locked == true`) are intentionally coarse
/// and are never split back into singletons.
fn split_incompatible_chunks(
    protocol: &WebUIProtocol,
    roots: &[&str],
    index: &HashMap<&str, usize>,
    owner: &mut [usize],
    chunks: &mut Vec<PlannedChunk>,
) {
    let mut incompatible = vec![false; chunks.len()];
    let mut seen = vec![false; chunks.len()];
    let mut next_member = vec![0usize; chunks.len()];
    let mut member_position = vec![usize::MAX; owner.len()];
    for chunk in chunks.iter() {
        for (position, member) in chunk.members.iter().enumerate() {
            member_position[*member] = position;
        }
    }

    let mut touched = Vec::with_capacity(chunks.len());
    for root in roots {
        let mut current = usize::MAX;
        touched.clear();
        for tag in closure_tags(protocol, root) {
            let Some(component) = index.get(tag.as_str()) else {
                continue;
            };
            let chunk = owner[*component];
            if chunk == usize::MAX {
                continue;
            }
            if chunks[chunk].locked {
                current = chunk;
                continue;
            }
            if chunk != current {
                if seen[chunk] {
                    incompatible[chunk] = true;
                } else {
                    seen[chunk] = true;
                    touched.push(chunk);
                }
                current = chunk;
            }
            if member_position[*component] != next_member[chunk] {
                incompatible[chunk] = true;
            }
            next_member[chunk] += 1;
        }
        for &chunk in &touched {
            seen[chunk] = false;
            next_member[chunk] = 0;
        }
    }
    if !incompatible.iter().any(|split| *split) {
        return;
    }

    let mut rebuilt: Vec<PlannedChunk> = Vec::with_capacity(chunks.len());
    for (chunk_idx, chunk) in chunks.drain(..).enumerate() {
        if incompatible[chunk_idx] {
            for member in chunk.members {
                owner[member] = rebuilt.len();
                rebuilt.push(PlannedChunk {
                    explicit_name: None,
                    tier: None,
                    locked: false,
                    members: vec![member],
                });
            }
        } else {
            for &member in &chunk.members {
                owner[member] = rebuilt.len();
            }
            rebuilt.push(chunk);
        }
    }
    *chunks = rebuilt;
}

/// Map a closure's component order onto deduplicated chunk indices, preserving
/// first-seen order.
fn chunk_sequence(
    protocol: &WebUIProtocol,
    root: &str,
    index: &HashMap<&str, usize>,
    owner: &[usize],
    chunk_count: usize,
) -> Vec<u32> {
    let mut sequence: Vec<u32> = Vec::new();
    let mut seen = vec![false; chunk_count];
    for tag in closure_tags(protocol, root) {
        let Some(component) = index.get(tag.as_str()) else {
            continue;
        };
        let chunk = owner[*component];
        if chunk == usize::MAX || chunk >= chunk_count || seen[chunk] {
            continue;
        }
        // `plan_chunks` bounds the component count, and chunks never outnumber
        // components, so this conversion always succeeds.
        let Ok(chunk_u32) = u32::try_from(chunk) else {
            continue;
        };
        seen[chunk] = true;
        sequence.push(chunk_u32);
    }
    sequence
}

/// Order the CSS tree roots that chunks may be planned for.
///
/// Only closures the runtime installs *as a unit* qualify: the entry document,
/// every Shadow component (which owns its own `ShadowRoot`), and every route
/// root (installed at its route host into the inherited tree), and each lazy
/// body (installed into its anchor's tree on activation). A plain Light
/// component also keeps a stored closure for independent loading, but it does
/// not own a CSS tree: its normal ancestor tree installs the covering chunk
/// before the host connects. Treating every Light fallback as a consumer would
/// make every component unique and prevent all merging.
///
/// Excluded plain-Light closures keep an empty `style_chunks`; delivery resolves
/// a chunk only when its complete ordered membership is present in that
/// closure, otherwise it falls back to per-component resources. This prevents a
/// partial closure from receiving unrelated bundled CSS.
///
/// The entry comes first because chunks are shaped by whichever closure claims
/// their members first and the entry is what every request pays for. Remaining
/// roots are sorted so a build is reproducible.
fn collect_roots<'a>(protocol: &'a WebUIProtocol, entry: &'a str) -> Vec<&'a str> {
    let mut roots: Vec<&str> = Vec::new();
    for (tag, component) in &protocol.components {
        if tag != entry && component.uses_shadow_dom && protocol.style_closures.contains_key(tag) {
            roots.push(tag.as_str());
        }
    }
    for fragments in protocol.fragments.values() {
        for fragment in &fragments.fragments {
            if let Some(web_ui_fragment::Fragment::IfCond(condition)) = fragment.fragment.as_ref() {
                if condition.lazy {
                    roots.push(condition.fragment_id.as_str());
                }
            }
            let Some(web_ui_fragment::Fragment::Route(route)) = fragment.fragment.as_ref() else {
                continue;
            };
            collect_route_roots(protocol, route, entry, &mut roots);
        }
    }
    roots.sort_unstable();
    roots.dedup();
    if protocol.style_closures.contains_key(entry) {
        roots.insert(0, entry);
    }
    roots
}

/// Walk a route tree iteratively, collecting every component installed as its
/// own closure: route bodies plus their pending and error boundaries.
fn collect_route_roots<'a>(
    protocol: &'a WebUIProtocol,
    route: &'a webui_protocol::WebUIFragmentRoute,
    entry: &str,
    roots: &mut Vec<&'a str>,
) {
    let mut work = vec![route];
    while let Some(route) = work.pop() {
        for candidate in [
            route.fragment_id.as_str(),
            route.pending_component.as_str(),
            route.error_component.as_str(),
        ] {
            if !candidate.is_empty()
                && candidate != entry
                && protocol.style_closures.contains_key(candidate)
            {
                roots.push(candidate);
            }
        }
        work.extend(route.children.iter());
    }
}

/// Collect every component reachable from a closure or explicit tier, in a
/// stable order.
fn collect_components<'a>(
    protocol: &'a WebUIProtocol,
    roots: &[&str],
    tiers: &'a [CssBundleTier],
) -> Vec<&'a str> {
    let mut components: Vec<&str> = roots
        .iter()
        .flat_map(|root| closure_tags(protocol, root))
        .map(String::as_str)
        .collect();
    for tier in tiers {
        for tag in &tier.components {
            if protocol.component_style_resource(tag).is_some() {
                components.push(tag.as_str());
            }
        }
    }
    components.sort_unstable();
    components.dedup();
    components
}

fn closure_tags<'a>(protocol: &'a WebUIProtocol, root: &str) -> &'a [String] {
    protocol
        .style_closures
        .get(root)
        .map_or(&[], |closure| closure.component_tags.as_slice())
}

/// Name a chunk after its first member so emitted files stay attributable.
///
/// Multi-member IDs begin with `_`, which cannot begin a custom-element name, so
/// they cannot collide with component resource IDs. A single-member chunk keeps
/// its component's identity because authored-Shadow templates address it by tag.
fn chunk_name(component_tags: &[String]) -> String {
    match component_tags.first() {
        Some(first) if component_tags.len() > 1 => {
            format!("_chunk-{first}-{}", component_tags.len())
        }
        Some(first) => first.clone(),
        None => "chunk".to_string(),
    }
}

fn concatenate(
    component_tags: &[String],
    css_by_tag: &HashMap<&str, &str>,
) -> Result<String, WebUIError> {
    let mut total = 0usize;
    for tag in component_tags {
        let css = css_by_tag
            .get(tag.as_str())
            .ok_or_else(|| missing_css(tag))?;
        total += css.len() + 1;
    }
    let mut bundled = String::with_capacity(total);
    for tag in component_tags {
        let css = css_by_tag
            .get(tag.as_str())
            .ok_or_else(|| missing_css(tag))?;
        if !bundled.is_empty() && !bundled.ends_with('\n') {
            bundled.push('\n');
        }
        bundled.push_str(css);
    }
    Ok(bundled)
}

fn contains_top_level_import(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut index = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut statement_has_token = false;
    while index < bytes.len() {
        match bytes[index] {
            b'"' | b'\'' => {
                statement_has_token = true;
                index = skip_quoted(source, index);
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = skip_block_comment(source, index);
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index = skip_line_comment(source, index);
            }
            b'\\' => {
                statement_has_token = true;
                index = (index + 2).min(bytes.len());
            }
            b'(' => {
                statement_has_token = true;
                paren_depth += 1;
                index += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                index += 1;
            }
            b'[' => {
                statement_has_token = true;
                bracket_depth += 1;
                index += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                index += 1;
            }
            b'@' if paren_depth == 0
                && bracket_depth == 0
                && !statement_has_token
                && is_import_at_rule(bytes, index) =>
            {
                return true;
            }
            b';' | b'{' | b'}' if paren_depth == 0 && bracket_depth == 0 => {
                statement_has_token = false;
                index += 1;
            }
            byte if byte.is_ascii_whitespace() => index += 1,
            _ => {
                statement_has_token = true;
                index += 1;
            }
        }
    }
    false
}

fn is_import_at_rule(bytes: &[u8], start: usize) -> bool {
    const IMPORT: &[u8] = b"import";
    let Some(end) = start.checked_add(1 + IMPORT.len()) else {
        return false;
    };
    if end > bytes.len() {
        return false;
    }
    if !bytes[start + 1..end]
        .iter()
        .zip(IMPORT)
        .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
    {
        return false;
    }
    !bytes
        .get(end)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_'))
}

fn skip_quoted(source: &str, start: usize) -> usize {
    let bytes = source.as_bytes();
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index = (index + 2).min(bytes.len());
        } else if bytes[index] == quote {
            return index + 1;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn skip_block_comment(source: &str, start: usize) -> usize {
    source[start + 2..]
        .find("*/")
        .map_or(source.len(), |offset| start + offset + 4)
}

fn skip_line_comment(source: &str, start: usize) -> usize {
    source[start + 2..]
        .find('\n')
        .map_or(source.len(), |offset| start + offset + 2)
}

#[cold]
#[inline(never)]
fn missing_css(tag: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "CSS bundling found no compiled stylesheet for <{tag}>, but its style closure requires one"
    ))
}

#[cold]
#[inline(never)]
fn css_bundle_import(tag: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "CSS bundling cannot include @import in <{tag}>; move the import to entry CSS, inline the imported rules, or disable --css-bundle"
    ))
}

#[cold]
#[inline(never)]
fn style_bundle_graph_too_large() -> WebUIError {
    WebUIError::InvalidBuildOptions("CSS bundle graph is too large to index safely".to_string())
}

#[cold]
#[inline(never)]
fn invalid_tier_name(name: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "Invalid CSS bundle tier name '{name}': expected a non-empty ASCII name containing only letters, digits, '-', or '_'."
    ))
}

#[cold]
#[inline(never)]
fn duplicate_tier_name(name: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "Duplicate CSS bundle tier name '{name}': each tier must have a unique name."
    ))
}

#[cold]
#[inline(never)]
fn empty_tier_definition(name: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "CSS bundle tier '{name}' must specify at least one root in `roots` or component tag in `components`."
    ))
}

#[cold]
#[inline(never)]
fn unknown_tier_root(tier: &str, field: &str, root: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "CSS bundle tier '{tier}' references unknown closure root '{root}' in `{field}`."
    ))
}

#[cold]
#[inline(never)]
fn unknown_tier_exclusive_root(tier: &str, root: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "CSS bundle tier '{tier}' references '{root}' in `exclusiveTo`, which is not a CSS tree root (entry document, route root, lazy region, or Shadow component)."
    ))
}

#[cold]
#[inline(never)]
fn unknown_tier_component(tier: &str, tag: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "CSS bundle tier '{tier}' references unknown component '<{tag}>' in `components`."
    ))
}

#[cold]
#[inline(never)]
fn layer_lower_chunk_error(chunk: &str, err: &webui_parser::LayerLowerError) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "Failed to lower CSS @layer in bundle chunk '{chunk}': {err}"
    ))
}

#[cold]
#[inline(never)]
fn cross_stylesheet_layers_error(tree: &str, stylesheets: &[&str]) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "Cannot lower CSS @layer across multiple emitted stylesheets in {tree} ({}): lowered `:where(...)` rules encode layer rank by order within one stylesheet. Bundle all layered components for this tree into a single first-loaded `cssBundle` tier/chunk, or disable `lowerCascadeLayers`.",
        stylesheets.join(", ")
    ))
}

#[cold]
#[inline(never)]
fn non_first_layered_stylesheet_error(tree: &str, layered: &str, first: &str) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "Cannot lower CSS @layer in stylesheet '{layered}' within {tree} because unlayered stylesheet '{first}' loads before it: lowered `:where(...)` rules must load before unlayered rules. Place layered components in the first-loaded `cssBundle` tier/chunk (or use `cssOrder: \"post-order\"`), or disable `lowerCascadeLayers`."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_protocol::{ComponentData, ComponentStyleClosure, FragmentList, WebUIFragment};

    /// Build a protocol whose non-entry roots are genuine CSS trees.
    ///
    /// Only closures the runtime installs as a unit are chunked, so each
    /// non-entry root is declared as a route root off the entry — the shape a
    /// real routed app produces.
    fn protocol_with(closures: &[(&str, &[&str])], strategy: CssStrategy) -> WebUIProtocol {
        let mut fragments = HashMap::new();
        let mut entry_fragments = Vec::new();
        for (root, tags) in closures {
            if *root == "index.html" {
                continue;
            }
            entry_fragments.push(WebUIFragment::route(format!("/{root}"), *root));
            fragments.insert(
                (*root).to_string(),
                FragmentList {
                    fragments: tags
                        .iter()
                        .map(|tag| WebUIFragment::component(*tag))
                        .collect(),
                    contains_boundary: false,
                },
            );
        }
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: entry_fragments,
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(strategy);
        for (root, tags) in closures {
            protocol.style_closures.insert(
                (*root).to_string(),
                ComponentStyleClosure {
                    component_tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
                    style_chunks: Vec::new(),
                },
            );
            for tag in *tags {
                protocol
                    .components
                    .entry((*tag).to_string())
                    .or_insert_with(|| ComponentData {
                        css: format!(".{tag}{{}}"),
                        ..Default::default()
                    });
            }
        }
        protocol
    }

    fn bundle(protocol: &mut WebUIProtocol) -> Vec<(String, String)> {
        bundle_with(protocol, &[], &[])
    }

    fn bundle_with(
        protocol: &mut WebUIProtocol,
        tiers: &[CssBundleTier],
        lower_cascade_layers: &[String],
    ) -> Vec<(String, String)> {
        let css: HashMap<String, String> = protocol
            .components
            .iter()
            .map(|(tag, data)| (tag.clone(), data.css.clone()))
            .collect();
        let borrowed: HashMap<&str, &str> = css
            .iter()
            .map(|(tag, value)| (tag.as_str(), value.as_str()))
            .collect();
        let cfg = BundleStyleConfig {
            entry: "index.html",
            tiers,
            lower_cascade_layers,
            minify_options: None,
        };
        bundle_style_chunks(protocol, &borrowed, &CssLinkOptions::default(), &cfg)
            .expect("bundle")
            .files
    }

    /// The delivered rule sequence for a root, flattened back to component tags.
    fn delivered(protocol: &WebUIProtocol, root: &str) -> Vec<String> {
        protocol
            .style_closure_chunks(root)
            .expect("closure")
            .iter()
            .flat_map(|chunk| {
                protocol.style_chunks[*chunk as usize]
                    .component_tags
                    .clone()
            })
            .collect()
    }

    #[test]
    fn merges_a_contiguous_run_that_shares_one_consumer() {
        let mut protocol = protocol_with(
            &[("index.html", &["page-header", "page-body", "page-footer"])],
            CssStrategy::Style,
        );

        bundle(&mut protocol);

        assert_eq!(protocol.style_chunks.len(), 1);
        assert_eq!(
            protocol.style_chunks[0].component_tags,
            ["page-header", "page-body", "page-footer"]
        );
        assert_eq!(
            protocol.style_chunks[0].css,
            ".page-header{}\n.page-body{}\n.page-footer{}"
        );
        assert_eq!(
            protocol.style_closure_chunks("index.html"),
            Some([0].as_slice())
        );
    }

    #[test]
    fn splits_shared_components_away_from_route_local_ones() {
        let mut protocol = protocol_with(
            &[
                ("index.html", &["app-shell", "home-hero"]),
                ("about-page", &["app-shell", "about-body"]),
            ],
            CssStrategy::Style,
        );

        bundle(&mut protocol);

        // app-shell is reached by both roots, so it cannot merge into either
        // route's bundle without being downloaded twice.
        let shared: Vec<&[String]> = protocol
            .style_chunks
            .iter()
            .map(|chunk| chunk.component_tags.as_slice())
            .collect();
        assert!(shared.contains(&["app-shell".to_string()].as_slice()));
        assert_eq!(
            delivered(&protocol, "index.html"),
            ["app-shell", "home-hero"]
        );
        assert_eq!(
            delivered(&protocol, "about-page"),
            ["app-shell", "about-body"]
        );
    }

    #[test]
    fn independently_loaded_light_closure_does_not_receive_partial_chunk() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.set_css_strategy(CssStrategy::Style);
        protocol.style_closures.insert(
            "index.html".to_string(),
            ComponentStyleClosure {
                component_tags: ["a-card", "b-card"]
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                style_chunks: Vec::new(),
            },
        );
        protocol.style_closures.insert(
            "lazy-panel".to_string(),
            ComponentStyleClosure {
                component_tags: vec!["a-card".to_string()],
                style_chunks: Vec::new(),
            },
        );
        for tag in ["a-card", "b-card"] {
            protocol.components.insert(
                tag.to_string(),
                ComponentData {
                    css: format!(".{tag}{{}}"),
                    ..Default::default()
                },
            );
        }
        let css = HashMap::from([("a-card", ".a-card{}"), ("b-card", ".b-card{}")]);

        let cfg = BundleStyleConfig {
            entry: "index.html",
            tiers: &[],
            lower_cascade_layers: &[],
            minify_options: None,
        };
        bundle_style_chunks(&mut protocol, &css, &CssLinkOptions::default(), &cfg).expect("bundle");

        let chunks: Vec<Vec<String>> = protocol
            .style_chunks
            .iter()
            .map(|chunk| chunk.component_tags.clone())
            .collect();
        assert_eq!(
            chunks,
            vec![vec!["a-card".to_string(), "b-card".to_string()]]
        );
        assert_eq!(
            protocol.style_closure_chunks("lazy-panel"),
            Some([].as_slice())
        );
        let chunk_index = protocol.style_chunk_index();
        let closure = protocol.style_closures.get("lazy-panel").unwrap();
        let unit = protocol
            .style_closure_unit(closure, &chunk_index, 0)
            .expect("component closure unit");
        assert_eq!(unit.name, "a-card");
        assert_eq!(unit.chunk, None);
        assert_eq!(
            protocol.style_chunk_members(0),
            Some(["a-card".to_string(), "b-card".to_string()].as_slice())
        );
    }

    #[test]
    fn preserves_cascade_order_when_a_shared_run_is_interleaved() {
        // `index.html` orders the shared pair adjacently; `about-page` splits
        // them around a local component, so the pair must not merge.
        let mut protocol = protocol_with(
            &[
                ("index.html", &["shared-a", "shared-b"]),
                ("about-page", &["shared-a", "about-body", "shared-b"]),
            ],
            CssStrategy::Style,
        );

        bundle(&mut protocol);

        assert_eq!(delivered(&protocol, "index.html"), ["shared-a", "shared-b"]);
        assert_eq!(
            delivered(&protocol, "about-page"),
            ["shared-a", "about-body", "shared-b"]
        );
    }

    #[test]
    fn preserves_cascade_order_when_consumers_reverse_a_shared_run() {
        let mut protocol = protocol_with(
            &[
                ("index.html", &["shared-a", "shared-b"]),
                ("about-page", &["shared-b", "shared-a"]),
            ],
            CssStrategy::Style,
        );

        bundle(&mut protocol);

        assert_eq!(delivered(&protocol, "index.html"), ["shared-a", "shared-b"]);
        assert_eq!(delivered(&protocol, "about-page"), ["shared-b", "shared-a"]);
        assert!(
            protocol
                .style_chunks
                .iter()
                .all(|chunk| chunk.component_tags.len() == 1),
            "oppositely ordered members cannot share a chunk"
        );
    }

    #[test]
    fn emits_one_file_per_chunk_for_link_builds() {
        let mut protocol = protocol_with(
            &[("index.html", &["page-header", "page-body"])],
            CssStrategy::Link,
        );

        let files = bundle(&mut protocol);

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "_chunk-page-header-2.css");
        assert_eq!(files[0].1, ".page-header{}\n.page-body{}");
        assert!(protocol.style_chunks[0].css.is_empty());
        assert_eq!(
            protocol.style_chunks[0].css_href,
            "_chunk-page-header-2.css"
        );
        assert_eq!(
            protocol.style_chunk_resource(0),
            Some(("_chunk-page-header-2", "_chunk-page-header-2.css"))
        );
    }

    #[test]
    fn rejects_top_level_imports_when_bundling() {
        let mut protocol = protocol_with(
            &[("index.html", &["page-header", "page-body"])],
            CssStrategy::Style,
        );
        protocol.components.get_mut("page-header").unwrap().css =
            "@import \"base.css\"; .header{}".to_string();
        let css = HashMap::from([
            ("page-header", "@import \"base.css\"; .header{}"),
            ("page-body", ".body{}"),
        ]);

        let cfg = BundleStyleConfig {
            entry: "index.html",
            tiers: &[],
            lower_cascade_layers: &[],
            minify_options: None,
        };
        let error = bundle_style_chunks(&mut protocol, &css, &CssLinkOptions::default(), &cfg)
            .expect_err("bundled @import must fail");
        assert!(error.to_string().contains("disable --css-bundle"));
    }

    #[test]
    fn import_detection_ignores_values_and_comments() {
        assert!(!contains_top_level_import(
            ".card{--url:@import;content:\"@import\"}/* @import \"x\" */"
        ));
        assert!(contains_top_level_import("@IMPORT \"base.css\";"));
    }

    #[test]
    fn multi_member_chunk_ids_cannot_collide_with_component_tags() {
        let mut protocol = protocol_with(
            &[
                ("index.html", &["a-card", "b-card", "chunk-a-card-2"]),
                ("about-page", &["chunk-a-card-2"]),
            ],
            CssStrategy::Style,
        );

        bundle(&mut protocol);

        let names: Vec<&str> = protocol
            .style_chunks
            .iter()
            .map(|chunk| chunk.name.as_str())
            .collect();
        assert!(names.contains(&"_chunk-a-card-2"));
        assert!(names.contains(&"chunk-a-card-2"));
    }

    #[test]
    fn plans_nothing_when_no_component_has_a_stylesheet() {
        let mut protocol = protocol_with(&[("index.html", &[])], CssStrategy::Style);

        let files = bundle(&mut protocol);

        assert!(files.is_empty());
        assert!(protocol.style_chunks.is_empty());
        assert_eq!(
            protocol.style_closure_chunks("index.html"),
            Some([].as_slice())
        );
    }

    #[test]
    fn produces_the_same_plan_on_every_run() {
        let closures: &[(&str, &[&str])] = &[
            ("index.html", &["app-shell", "home-hero"]),
            ("about-page", &["app-shell", "about-body"]),
            ("contact-page", &["app-shell", "about-body", "contact-form"]),
        ];

        let mut first = protocol_with(closures, CssStrategy::Style);
        bundle(&mut first);
        for _ in 0..8 {
            let mut next = protocol_with(closures, CssStrategy::Style);
            bundle(&mut next);
            assert_eq!(next.style_chunks, first.style_chunks);
            assert_eq!(next.style_closures, first.style_closures);
        }
    }

    #[test]
    fn declarative_tiers_group_coarse_bundles_without_duplicating_chunks() {
        // `ui-btn` and `ui-icon` have different consumer sets across routes, so
        // automatic bundling cannot merge them; explicit tiers group them into
        // one shell tier and one per-route tier while preserving deduplicated
        // chunk sequences even when a route interleaves shell members.
        let mut protocol = protocol_with(
            &[
                ("index.html", &["ui-btn", "ui-icon", "app-header"]),
                (
                    "home-page",
                    &["ui-btn", "home-list", "ui-icon", "home-card"],
                ),
                ("settings-page", &["ui-btn", "settings-form"]),
            ],
            CssStrategy::Link,
        );
        let tiers = vec![
            CssBundleTier {
                name: "shell".to_string(),
                roots: vec!["index.html".to_string()],
                ..Default::default()
            },
            CssBundleTier {
                name: "home-frame0".to_string(),
                roots: vec!["home-page".to_string()],
                ..Default::default()
            },
        ];

        let files = bundle_with(&mut protocol, &tiers, &[]);
        let shell_chunk = protocol
            .style_chunks
            .iter()
            .find(|c| c.name == "_tier-shell")
            .expect("shell tier chunk");
        assert_eq!(
            shell_chunk.component_tags,
            ["ui-btn", "ui-icon", "app-header"]
        );

        let home_chunk = protocol
            .style_chunks
            .iter()
            .find(|c| c.name == "_tier-home-frame0")
            .expect("home tier chunk");
        assert_eq!(home_chunk.component_tags, ["home-list", "home-card"]);

        // `home-page` interleaves `ui-btn` and `ui-icon` around `home-list`,
        // yet `_tier-shell` must appear only once in its `style_chunks`.
        let home_chunks = protocol.style_closure_chunks("home-page").unwrap();
        assert_eq!(home_chunks.len(), 2);
        assert_ne!(home_chunks[0], home_chunks[1]);
        assert!(files.iter().any(|(name, _)| name == "_tier-shell.css"));
        assert!(files
            .iter()
            .any(|(name, _)| name == "_tier-home-frame0.css"));
    }

    #[test]
    fn declarative_tier_exclusive_to_leaves_shared_components_outside_tier() {
        let mut protocol = protocol_with(
            &[
                ("index.html", &["shell-bar"]),
                ("route-a", &["shared-widget", "a-only"]),
                ("route-b", &["shared-widget", "b-only"]),
            ],
            CssStrategy::Style,
        );
        let tiers = vec![CssBundleTier {
            name: "route-a-only".to_string(),
            roots: vec!["route-a".to_string()],
            exclusive_to: vec!["route-a".to_string()],
            ..Default::default()
        }];

        bundle_with(&mut protocol, &tiers, &[]);

        let tier_chunk = protocol
            .style_chunks
            .iter()
            .find(|c| c.name == "_tier-route-a-only")
            .expect("exclusive tier chunk");
        assert_eq!(tier_chunk.component_tags, ["a-only"]);
        assert!(
            protocol
                .style_chunks
                .iter()
                .any(|c| c.component_tags == ["shared-widget"]),
            "shared component used outside exclusiveTo must stay independent"
        );
    }

    #[test]
    fn declarative_tier_never_absorbs_shadow_or_module_components() {
        let mut protocol = protocol_with(
            &[("index.html", &["light-atom", "shadow-box", "mod-box"])],
            CssStrategy::Style,
        );
        protocol
            .components
            .get_mut("shadow-box")
            .unwrap()
            .uses_shadow_dom = true;
        protocol.components.get_mut("mod-box").unwrap().css_strategy =
            Some(CssStrategy::Module as i32);

        let tiers = vec![CssBundleTier {
            name: "shell".to_string(),
            roots: vec!["index.html".to_string()],
            ..Default::default()
        }];
        bundle_with(&mut protocol, &tiers, &[]);

        let tier_chunk = protocol
            .style_chunks
            .iter()
            .find(|c| c.name == "_tier-shell")
            .expect("shell tier");
        assert_eq!(tier_chunk.component_tags, ["light-atom"]);
        assert!(protocol
            .style_chunks
            .iter()
            .any(|c| c.name == "shadow-box" && c.component_tags == ["shadow-box"]));
        assert!(protocol
            .style_chunks
            .iter()
            .any(|c| c.name == "mod-box" && c.component_tags == ["mod-box"]));
    }

    #[test]
    fn declarative_tier_validation_rejects_invalid_configs() {
        let mut protocol = protocol_with(&[("index.html", &["a-card"])], CssStrategy::Style);
        // Plain Light component closure (not a CSS tree root).
        protocol.style_closures.insert(
            "a-card".to_string(),
            ComponentStyleClosure {
                component_tags: vec!["a-card".to_string()],
                style_chunks: Vec::new(),
            },
        );
        let css = HashMap::from([("a-card", ".a-card{}")]);
        let run = |tiers: &[CssBundleTier]| {
            let mut cloned = protocol.clone();
            let cfg = BundleStyleConfig {
                entry: "index.html",
                tiers,
                lower_cascade_layers: &[],
                minify_options: None,
            };
            bundle_style_chunks(&mut cloned, &css, &CssLinkOptions::default(), &cfg)
        };

        assert!(run(&[CssBundleTier {
            name: "../bad".to_string(),
            roots: vec!["index.html".to_string()],
            ..Default::default()
        }])
        .is_err());

        assert!(run(&[
            CssBundleTier {
                name: "dup".to_string(),
                roots: vec!["index.html".to_string()],
                ..Default::default()
            },
            CssBundleTier {
                name: "dup".to_string(),
                roots: vec!["index.html".to_string()],
                ..Default::default()
            },
        ])
        .is_err());

        assert!(run(&[CssBundleTier {
            name: "empty".to_string(),
            ..Default::default()
        }])
        .is_err());

        assert!(run(&[CssBundleTier {
            name: "missing-root".to_string(),
            roots: vec!["no-such-route".to_string()],
            ..Default::default()
        }])
        .is_err());

        assert!(run(&[CssBundleTier {
            name: "missing-comp".to_string(),
            components: vec!["no-such-comp".to_string()],
            ..Default::default()
        }])
        .is_err());

        let non_root_err = run(&[CssBundleTier {
            name: "bad-exclusive".to_string(),
            roots: vec!["index.html".to_string()],
            exclusive_to: vec!["a-card".to_string()],
            ..Default::default()
        }])
        .expect_err("non-root exclusiveTo must fail explicitly");
        assert!(non_root_err.to_string().contains("CSS tree root"));
    }

    #[test]
    fn bundle_lowers_cascade_layers_across_concatenated_chunk_members() {
        let mut protocol =
            protocol_with(&[("index.html", &["atom-a", "atom-b"])], CssStrategy::Style);
        protocol.components.get_mut("atom-a").unwrap().css =
            "@layer atoms { .btn.primary { color: blue; } }".to_string();
        protocol.components.get_mut("atom-b").unwrap().css =
            "@layer reset { * { box-sizing: border-box; } } @layer atoms { .btn { color: gray; } }"
                .to_string();

        let layers = vec!["reset".to_string(), "atoms".to_string()];
        bundle_with(&mut protocol, &[], &layers);

        assert_eq!(protocol.style_chunks.len(), 1);
        let css = &protocol.style_chunks[0].css;
        assert!(!css.contains("@layer"), "{css}");
        let reset_pos = css.find(":where(*)").unwrap();
        let btn_pos = css.find(":where(.btn){").unwrap();
        let primary_pos = css.find(":where(.btn.primary)").unwrap();
        assert!(reset_pos < btn_pos && btn_pos < primary_pos, "{css}");
    }

    #[test]
    fn rejects_lowered_layers_spanning_multiple_chunks_in_same_document_tree() {
        let mut protocol = protocol_with(
            &[
                ("index.html", &["atom-a"]),
                ("home-page", &["atom-a", "atom-b"]),
            ],
            CssStrategy::Link,
        );
        protocol.components.get_mut("atom-a").unwrap().css =
            "@layer atoms { .btn.primary { color: blue; } }".to_string();
        protocol.components.get_mut("atom-b").unwrap().css =
            "@layer reset { * { color: black; } }".to_string();
        let css = HashMap::from([
            ("atom-a", "@layer atoms { .btn.primary { color: blue; } }"),
            ("atom-b", "@layer reset { * { color: black; } }"),
        ]);
        let layers = vec!["reset".to_string(), "atoms".to_string()];
        let tiers = vec![
            CssBundleTier {
                name: "shell".to_string(),
                roots: vec!["index.html".to_string()],
                ..Default::default()
            },
            CssBundleTier {
                name: "home".to_string(),
                roots: vec!["home-page".to_string()],
                ..Default::default()
            },
        ];
        let cfg = BundleStyleConfig {
            entry: "index.html",
            tiers: &tiers,
            lower_cascade_layers: &layers,
            minify_options: None,
        };
        let err = bundle_style_chunks(&mut protocol, &css, &CssLinkOptions::default(), &cfg)
            .expect_err("lowered @layer across two chunks in one document must fail");
        assert!(
            err.to_string().contains("_tier-shell") && err.to_string().contains("_tier-home"),
            "{err}"
        );
    }

    #[test]
    fn rejects_lowered_layer_chunk_loaded_after_unlayered_entry_chunk() {
        let mut protocol = protocol_with(
            &[
                ("index.html", &["shell-bar"]),
                ("home-page", &["shell-bar", "layered-atom"]),
            ],
            CssStrategy::Link,
        );
        protocol.components.get_mut("shell-bar").unwrap().css = "* { margin: 0; }".to_string();
        protocol.components.get_mut("layered-atom").unwrap().css =
            "@layer reset { * { margin: 8px; } }".to_string();
        let css = HashMap::from([
            ("shell-bar", "* { margin: 0; }"),
            ("layered-atom", "@layer reset { * { margin: 8px; } }"),
        ]);
        let layers = vec!["reset".to_string()];
        let tiers = vec![
            CssBundleTier {
                name: "shell".to_string(),
                roots: vec!["index.html".to_string()],
                ..Default::default()
            },
            CssBundleTier {
                name: "home".to_string(),
                roots: vec!["home-page".to_string()],
                ..Default::default()
            },
        ];
        let cfg = BundleStyleConfig {
            entry: "index.html",
            tiers: &tiers,
            lower_cascade_layers: &layers,
            minify_options: None,
        };
        let err = bundle_style_chunks(&mut protocol, &css, &CssLinkOptions::default(), &cfg)
            .expect_err("lowered layer chunk after unlayered entry chunk must fail");
        assert!(
            err.to_string().contains("_tier-home") && err.to_string().contains("_tier-shell"),
            "{err}"
        );
    }

    #[test]
    fn rejects_empty_entry_with_unlayered_route_and_layered_route() {
        // Trigger: empty entry, Route A has only unlayered `[route-a-card]`,
        // Route B has layered `[layered-atom]`. Client navigation A -> B would
        // append `layered-atom` after `route-a-card`, inverting precedence.
        let mut protocol = protocol_with(
            &[
                ("index.html", &[]),
                ("route-a", &["route-a-card"]),
                ("route-b", &["layered-atom"]),
            ],
            CssStrategy::Link,
        );
        protocol.components.get_mut("route-a-card").unwrap().css =
            "* { box-sizing: border-box; }".to_string();
        protocol.components.get_mut("layered-atom").unwrap().css =
            "@layer reset { * { box-sizing: content-box; } }".to_string();

        let layered = HashSet::from(["layered-atom".to_string()]);
        let err = validate_lowered_layer_scope(&protocol, "index.html", &layered)
            .expect_err("empty entry + unlayered route A + layered route B must fail");
        assert!(
            err.to_string().contains("route-a") && err.to_string().contains("layered-atom"),
            "{err}"
        );

        // When every non-empty route starts with the layered unit, navigation
        // in either direction (A -> B or B -> A) keeps `layered-atom` first.
        protocol
            .style_closures
            .get_mut("route-a")
            .unwrap()
            .component_tags = vec!["layered-atom".to_string(), "route-a-card".to_string()];
        validate_lowered_layer_scope(&protocol, "index.html", &layered)
            .expect("empty entry passes when every non-empty route starts with layered unit");
    }

    #[test]
    fn maps_lazy_roots_inside_shadow_dom_to_their_shadow_tree() {
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::component("doc-shell"),
                        WebUIFragment::component("shadow-host"),
                    ],
                    contains_boundary: false,
                },
            ),
            ("doc-shell".to_string(), FragmentList::default()),
            (
                "shadow-host".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::lazy_if(
                        webui_protocol::ConditionExpr::identifier("open"),
                        "shadow-host::lazy:@0",
                    )],
                    contains_boundary: false,
                },
            ),
            (
                "shadow-host::lazy:@0".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::component("shadow-lazy-body")],
                    contains_boundary: false,
                },
            ),
            ("shadow-lazy-body".to_string(), FragmentList::default()),
        ]));
        protocol.set_css_strategy(CssStrategy::Link);
        for (tag, is_shadow) in [
            ("doc-shell", false),
            ("shadow-host", true),
            ("shadow-lazy-body", false),
        ] {
            protocol.components.insert(
                tag.to_string(),
                ComponentData {
                    uses_shadow_dom: is_shadow,
                    css_href: format!("{tag}.css"),
                    ..Default::default()
                },
            );
        }
        protocol.populate_style_closures(&["index.html"]);

        // Case 1: `shadow-host` is unlayered, its lazy child is layered ->
        // must fail inside `ShadowRoot <shadow-host>`, not Document.
        let lazy_layered = HashSet::from(["shadow-lazy-body".to_string()]);
        let err = validate_lowered_layer_scope(&protocol, "index.html", &lazy_layered)
            .expect_err("layered lazy child inside unlayered ShadowRoot must fail");
        assert!(
            err.to_string().contains("ShadowRoot <shadow-host>")
                && err.to_string().contains("shadow-lazy-body"),
            "{err}"
        );

        // Case 2: `shadow-host` is layered, its lazy child is unlayered, and
        // `index.html` has unlayered `doc-shell` -> valid (isolated trees).
        let host_layered = HashSet::from(["shadow-host".to_string()]);
        validate_lowered_layer_scope(&protocol, "index.html", &host_layered)
            .expect("layered ShadowRoot with unlayered lazy child and unlayered Document is valid");
    }
}
