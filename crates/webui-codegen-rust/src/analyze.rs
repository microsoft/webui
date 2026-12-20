// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative build-time protocol analysis for AOT Rust SSR codegen.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use webui_handler::aot_runtime::codegen::{self, RouteSegment};
use webui_handler::aot_runtime::routes::{StaticNavigationMode, StaticProjectionMode};
use webui_protocol::web_ui_fragment::Fragment;
use webui_protocol::{
    condition_expr, ConditionExpr, CssStrategy, InitialStateStrategy, StateProjectionMode,
    WebUIFragment, WebUIProtocol, WebUiFragmentRoute,
};

use crate::{CodegenPlugin, Result};

/// Fragment (or a transitive descendant) contains an `<if lazy>` gate.
pub(crate) const LAZY_FLAG_HAS_LAZY: u8 = 1;
/// Fragment (or a transitive descendant) contains an `<outlet>`.
pub(crate) const LAZY_FLAG_HAS_OUTLET: u8 = 2;

/// Complete analyzed build-time plan for emitting an AOT Rust module.
pub(crate) struct AnalyzedProtocol {
    pub(crate) fragment_ids: Vec<String>,
    pub(crate) fragment_slots: HashMap<String, usize>,
    pub(crate) lazy_flags: Vec<u8>,
    pub(crate) components: Vec<AnalyzedComponent>,
    pub(crate) component_by_name: HashMap<String, usize>,
    pub(crate) style_resources: Vec<AnalyzedStyleResource>,
    pub(crate) style_closures: BTreeMap<String, AnalyzedStyleClosure>,
    pub(crate) css_strategy: CssStrategy,
    pub(crate) uses_link: bool,
    pub(crate) uses_style: bool,
    pub(crate) uses_module: bool,
    pub(crate) initial_state_strategy: InitialStateStrategy,
    pub(crate) component_asset_manifest: String,
    pub(crate) component_asset_links: String,
    pub(crate) component_asset_hrefs: Vec<String>,
    pub(crate) component_props: HashMap<String, Vec<PropField>>,
    pub(crate) component_dotted_props: HashMap<String, HashSet<String>>,
    pub(crate) inline_component_costs: HashMap<String, (usize, usize)>,
    pub(crate) streaming_aot_components: BTreeSet<String>,
    pub(crate) component_targets: BTreeSet<String>,
    pub(crate) entry_targets: Vec<String>,
    pub(crate) root_entries: Vec<String>,
    pub(crate) shared_or_recursive_fragments: HashSet<String>,
    pub(crate) mpa_patterns: HashMap<String, (Vec<String>, Vec<String>)>,
    pub(crate) static_entry_bootstraps: HashMap<String, StaticEntryBootstrap>,
    pub(crate) static_route_bootstraps: BTreeMap<(String, String), StaticRouteBootstrap>,
    pub(crate) entry_doctype_splits: HashMap<String, Option<usize>>,
    pub(crate) entry_has_head_end: HashSet<String>,
    pub(crate) entry_has_body_end: HashSet<String>,
    pub(crate) entry_capacity_hints: HashMap<String, usize>,
    pub(crate) has_routes: bool,
    pub(crate) has_lazy: bool,
    pub(crate) has_boundaries: bool,
    pub(crate) has_hydration_reads: bool,
    pub(crate) hydration_reads_bytes: Option<Vec<u8>>,
    pub(crate) has_authored_raw_signals: bool,
    pub(crate) has_style_closures: bool,
    pub(crate) has_style_chunks: bool,
    pub(crate) has_style_only_inlined: bool,
    pub(crate) component_bit_words: usize,
    pub(crate) style_bit_words: usize,
    pub(crate) lazy_fragment_bits: HashMap<String, u32>,
    pub(crate) lazy_bit_words: usize,
    pub(crate) route_groups: Vec<AnalyzedRouteGroup>,
    pub(crate) fragment_route_group: HashMap<String, usize>,
}

/// One typed field on a generated `Props_<Component><'state>` struct.
#[derive(Clone, Debug)]
pub(crate) struct PropField {
    /// Canonical camelCase prop name (e.g. `"readOnly"`, `"myProp"`).
    pub(crate) prop_name: String,
    /// Valid, collision-free Rust struct field identifier (e.g. `"f_readOnly"`).
    pub(crate) rust_ident: String,
}

/// Analyzed component or client-fragment metadata.
pub(crate) struct AnalyzedComponent {
    pub(crate) name: String,
    pub(crate) component_bit: u32,
    pub(crate) is_client_fragment: bool,
    pub(crate) client_fragment_entry: bool,
    pub(crate) uses_shadow_dom: bool,
    pub(crate) inert_ssr_only: bool,
    pub(crate) has_template_payload: bool,
    pub(crate) ssr_template_json: String,
    pub(crate) full_template_json: String,
    pub(crate) legacy_template: String,
    pub(crate) css_href: String,
    pub(crate) css: String,
    pub(crate) css_strategy: CssStrategy,
    pub(crate) hydration_mode: StaticProjectionMode,
    pub(crate) hydration_keys: Vec<String>,
    pub(crate) navigation_mode: StaticNavigationMode,
    pub(crate) navigation_keys: Vec<String>,
    pub(crate) style_closure_units: Vec<u32>,
    pub(crate) style_closure_component_tags: Vec<String>,
    pub(crate) has_style_closure: bool,
    pub(crate) style_closure_uses_chunks: bool,
}

/// Analyzed style resource (component stylesheet or bundled chunk).
pub(crate) struct AnalyzedStyleResource {
    pub(crate) name: String,
    pub(crate) style_bit: u32,
    pub(crate) component_bit: Option<u32>,
    pub(crate) css_strategy: CssStrategy,
    pub(crate) resource: String,
    pub(crate) resource_json: String,
    pub(crate) members: Vec<String>,
    pub(crate) members_json: String,
    pub(crate) needs_style_escape: bool,
    pub(crate) inline_source_eligible: bool,
    pub(crate) is_chunk: bool,
    pub(crate) style_only_inlined: bool,
}

/// Resolved style closure for one Document, ShadowRoot, or lazy entry.
pub(crate) struct AnalyzedStyleClosure {
    pub(crate) unit_indices: Vec<usize>,
    pub(crate) component_tags: Vec<String>,
    pub(crate) uses_chunks: bool,
    /// Pre-baked static HTML when no CSP nonce or request `$webui.assetBase` override applies.
    pub(crate) static_html: String,
}

/// Pre-baked `#webui-data` metadata for a route-free, lazy-free entry.
pub(crate) struct StaticEntryBootstrap {
    pub(crate) reachable_components: Vec<String>,
    pub(crate) reachable_shadow_preload_units: Vec<usize>,
    pub(crate) full_state: bool,
    pub(crate) hydration_keys: Vec<String>,
    pub(crate) templates_json: String,
    pub(crate) css_hrefs_json: String,
    pub(crate) style_specs_json: String,
    pub(crate) style_inventory_hex: String,
    /// Ordered `(root, unit_indices)` for `componentStyles`.
    pub(crate) style_roots: Vec<(String, Vec<usize>)>,
    /// Pre-baked `componentStyles` JSON when `CssStrategy` is `Link` or `Module` (or empty).
    pub(crate) static_component_styles_json: Option<String>,
    /// Sorted unique style resource indices included in `componentStyles.resources`.
    pub(crate) style_resource_indices: Vec<usize>,
    /// Deferred CSS module importmaps `(tag, css)` for style-only compile-time inlined leaves.
    pub(crate) inlined_module_importmaps: Vec<(String, String)>,
}

/// Pre-baked `#webui-data` + `head_end` metadata for a pure-literal static route
/// (zero `:param`/`*splat`, lazy-free) so matching requests need 0 graph walks.
pub(crate) struct StaticRouteBootstrap {
    pub(crate) chain_json: String,
    pub(crate) chain_components: Vec<(String, bool)>,
    pub(crate) bootstrap: StaticEntryBootstrap,
}

/// Pre-compiled route tree node.
#[derive(Clone, Debug)]
pub(crate) struct AnalyzedRouteNode {
    pub(crate) path: String,
    pub(crate) component: String,
    pub(crate) component_idx: Option<u32>,
    pub(crate) segments: Vec<RouteSegment>,
    pub(crate) is_relative: bool,
    pub(crate) exact: bool,
    pub(crate) allowed_query: String,
    pub(crate) keep_alive: bool,
    pub(crate) cache_tags: Vec<String>,
    pub(crate) invalidates: Vec<String>,
    pub(crate) pending_component: String,
    pub(crate) pending_component_idx: Option<u32>,
    pub(crate) error_component: String,
    pub(crate) error_component_idx: Option<u32>,
    pub(crate) content_fragment_id: String,
    pub(crate) streaming_style_source: bool,
    pub(crate) children: Vec<AnalyzedRouteNode>,
}

/// Sibling `<route>` declarations inside one fragment list.
pub(crate) struct AnalyzedRouteGroup {
    pub(crate) nodes: Vec<AnalyzedRouteNode>,
}

pub(crate) fn analyze_protocol(
    protocol: &WebUIProtocol,
    plugin: CodegenPlugin,
) -> Result<AnalyzedProtocol> {
    codegen::validate_protocol(protocol)?;

    let mut fragment_ids: Vec<String> = protocol.fragments.keys().cloned().collect();
    fragment_ids.sort_unstable();
    let fragment_slots: HashMap<String, usize> = fragment_ids
        .iter()
        .enumerate()
        .map(|(idx, id)| (id.clone(), idx))
        .collect();

    let component_index = codegen::component_index(protocol);
    let style_index = codegen::style_resource_index(protocol, &component_index);
    let (style_escape, style_ineligible) =
        codegen::style_escape_and_ineligible(protocol, &style_index);
    let style_chunk_index_borrowed = protocol.style_chunk_index();

    let (style_resources, style_resource_by_name) = build_style_resources(
        protocol,
        &component_index,
        &style_index,
        &style_escape,
        &style_ineligible,
    );
    let style_closures = build_style_closures(
        protocol,
        &style_chunk_index_borrowed,
        &style_resource_by_name,
        &style_resources,
    );

    let (components, component_by_name) = build_components(
        protocol,
        &component_index,
        &style_closures,
        &style_resource_by_name,
    );

    let (component_asset_manifest, component_asset_links, component_asset_hrefs) =
        codegen::collect_component_asset_styles(protocol)?;

    let graph = analyze_fragment_graph(protocol, &fragment_ids)?;
    let (component_props, component_dotted_props) =
        analyze_component_props(protocol, &fragment_ids, &graph);
    let inline_component_costs = analyze_inline_components(protocol, &graph);
    let streaming_aot_components = if graph.has_boundaries {
        analyze_streaming_aot_components(protocol, &graph, &components, &component_by_name)
    } else {
        BTreeSet::new()
    };

    let (route_groups, fragment_route_group) =
        build_route_groups(protocol, &fragment_ids, &component_by_name);

    let mut mpa_patterns = HashMap::new();
    let mut entry_doctype_splits = HashMap::new();
    let mut entry_has_head_end = HashSet::new();
    let mut entry_has_body_end = HashSet::new();
    let mut entry_capacity_hints = HashMap::new();

    for entry_id in &graph.entry_targets {
        mpa_patterns.insert(
            entry_id.clone(),
            codegen::collect_mpa_patterns(protocol, entry_id),
        );
        let owns_css = codegen::component_owns_css_tree(entry_id, protocol);
        let has_head_end = fragment_has_structural_signal(protocol, entry_id, "}}}webui:head_end");
        if has_head_end {
            entry_has_head_end.insert(entry_id.clone());
        }
        if fragment_has_structural_signal(protocol, entry_id, "}}}webui:body_end") {
            entry_has_body_end.insert(entry_id.clone());
        }
        let split = (!owns_css && !has_head_end && !protocol.style_closures.is_empty())
            .then(|| {
                protocol
                    .fragments
                    .get(entry_id)
                    .and_then(|list| list.fragments.first())
                    .and_then(|frag| match frag.fragment.as_ref() {
                        Some(Fragment::Raw(raw)) => codegen::doctype_prefix_end(&raw.value),
                        _ => None,
                    })
            })
            .flatten();
        entry_doctype_splits.insert(entry_id.clone(), split);
        entry_capacity_hints.insert(
            entry_id.clone(),
            estimate_entry_capacity(protocol, &style_closures, entry_id),
        );
    }

    let mut static_entry_bootstraps = HashMap::new();
    let mut static_route_bootstraps = BTreeMap::new();
    let has_hydration_reads = !protocol.hydration_reads.is_empty();
    let hydration_reads_bytes = if has_hydration_reads {
        Some(encode_hydration_reads_subset(protocol)?)
    } else {
        None
    };
    if !graph.has_routes && !graph.has_lazy && plugin == CodegenPlugin::WebUI {
        for entry_id in &graph.entry_targets {
            let reachable = codegen::collect_static_reachable_components(protocol, entry_id);
            let bootstrap = build_static_entry_bootstrap_from_plan(
                protocol,
                entry_id,
                reachable,
                &[],
                (&style_closures, &style_resources),
            );
            static_entry_bootstraps.insert(entry_id.clone(), bootstrap);
        }
    } else if graph.has_routes && !graph.has_lazy && plugin == CodegenPlugin::WebUI {
        for entry_id in &graph.entry_targets {
            let paths = collect_pure_literal_route_paths(
                protocol,
                entry_id,
                &route_groups,
                &fragment_route_group,
            );
            for path in paths {
                let plan = codegen::collect_static_route_plan(protocol, entry_id, &path);
                if plan.chain_json.is_empty() {
                    continue;
                }
                let bootstrap = build_static_entry_bootstrap_from_plan(
                    protocol,
                    entry_id,
                    plan.reachable,
                    &plan.chain_style_roots,
                    (&style_closures, &style_resources),
                );
                static_route_bootstraps.insert(
                    (entry_id.clone(), path),
                    StaticRouteBootstrap {
                        chain_json: plan.chain_json,
                        chain_components: plan.chain_components,
                        bootstrap,
                    },
                );
            }
        }
    }

    let max_comp_bit = component_index
        .values()
        .copied()
        .max()
        .map_or(0, |b| (b as usize) + 1);
    let max_style_bit = style_index
        .values()
        .copied()
        .max()
        .map_or(0, |b| (b as usize) + 1);
    let lazy_bit_words = graph.lazy_fragment_bits.len().div_ceil(64).max(1);
    let lazy_flags = if graph.has_lazy {
        compute_lazy_flags(protocol, &fragment_ids, &fragment_slots)
    } else {
        Vec::new()
    };

    let has_style_only_inlined = style_resources.iter().any(|r| r.style_only_inlined);

    Ok(AnalyzedProtocol {
        fragment_ids,
        fragment_slots,
        lazy_flags,
        components,
        component_by_name,
        style_resources,
        style_closures,
        css_strategy: protocol.css_strategy(),
        uses_link: protocol.uses_css_strategy(CssStrategy::Link),
        uses_style: protocol.uses_css_strategy(CssStrategy::Style),
        uses_module: protocol.uses_css_strategy(CssStrategy::Module),
        initial_state_strategy: InitialStateStrategy::try_from(protocol.initial_state_strategy)
            .unwrap_or(InitialStateStrategy::Full),
        component_asset_manifest,
        component_asset_links,
        component_asset_hrefs,
        component_props,
        component_dotted_props,
        inline_component_costs,
        streaming_aot_components,
        component_targets: graph.component_targets,
        entry_targets: graph.entry_targets,
        root_entries: graph.root_entries,
        shared_or_recursive_fragments: graph.shared_or_recursive,
        mpa_patterns,
        static_entry_bootstraps,
        static_route_bootstraps,
        entry_doctype_splits,
        entry_has_head_end,
        entry_has_body_end,
        entry_capacity_hints,
        has_routes: graph.has_routes,
        has_lazy: graph.has_lazy,
        has_boundaries: graph.has_boundaries,
        has_hydration_reads,
        hydration_reads_bytes,
        has_authored_raw_signals: graph.has_authored_raw_signals,
        has_style_closures: !protocol.style_closures.is_empty(),
        has_style_chunks: !protocol.style_chunks.is_empty(),
        has_style_only_inlined,
        component_bit_words: max_comp_bit.div_ceil(64).max(1),
        style_bit_words: max_style_bit.div_ceil(64).max(1),
        lazy_fragment_bits: graph.lazy_fragment_bits,
        lazy_bit_words,
        route_groups,
        fragment_route_group,
    })
}

fn build_style_resources(
    protocol: &WebUIProtocol,
    component_index: &HashMap<String, u32>,
    style_index: &HashMap<String, u32>,
    style_escape: &HashSet<String>,
    style_ineligible: &[u8],
) -> (Vec<AnalyzedStyleResource>, HashMap<String, usize>) {
    let mut entries: BTreeMap<String, AnalyzedStyleResource> = BTreeMap::new();

    for tag in protocol.components.keys() {
        let Some(res) = protocol.component_style_resource(tag) else {
            continue;
        };
        let res_strategy = protocol.component_css_strategy(tag);
        let style_bit = style_index.get(tag).copied().unwrap_or(0);
        let component_bit = component_index.get(tag).copied();
        let needs_style_escape = style_escape.contains(tag);
        let inline_source_eligible = res_strategy == CssStrategy::Style
            && !needs_style_escape
            && !codegen::bit_set_in_bytes(style_ineligible, style_bit);
        let resource_json = script_safe_json_string(res);
        entries.insert(
            tag.clone(),
            AnalyzedStyleResource {
                name: tag.clone(),
                style_bit,
                component_bit,
                css_strategy: res_strategy,
                resource: res.to_owned(),
                resource_json,
                members: Vec::new(),
                members_json: String::new(),
                needs_style_escape,
                inline_source_eligible,
                is_chunk: false,
                style_only_inlined: !protocol.fragments.contains_key(tag),
            },
        );
    }

    for chunk in &protocol.style_chunks {
        let res_strategy = protocol.style_chunk_css_strategy(chunk);
        let resource = match res_strategy {
            CssStrategy::Link => chunk.css_href.as_str(),
            CssStrategy::Style | CssStrategy::Module => chunk.css.as_str(),
        };
        if resource.is_empty() {
            continue;
        }
        let style_bit = style_index.get(&chunk.name).copied().unwrap_or(0);
        let needs_style_escape = style_escape.contains(&chunk.name);
        let inline_source_eligible = res_strategy == CssStrategy::Style
            && !needs_style_escape
            && !codegen::bit_set_in_bytes(style_ineligible, style_bit);
        let resource_json = script_safe_json_string(resource);
        let members_json = if chunk.component_tags.len() > 1 {
            let raw = serde_json::to_string(&chunk.component_tags).unwrap_or_default();
            codegen::escape_script_safe_json(&raw)
        } else {
            String::new()
        };
        entries.insert(
            chunk.name.clone(),
            AnalyzedStyleResource {
                name: chunk.name.clone(),
                style_bit,
                component_bit: None,
                css_strategy: res_strategy,
                resource: resource.to_owned(),
                resource_json,
                members: chunk.component_tags.clone(),
                members_json,
                needs_style_escape,
                inline_source_eligible,
                is_chunk: true,
                style_only_inlined: protocol.components.contains_key(&chunk.name)
                    && !protocol.fragments.contains_key(&chunk.name),
            },
        );
    }

    let mut resources = Vec::with_capacity(entries.len());
    let mut by_name = HashMap::with_capacity(entries.len());
    for (name, res) in entries {
        let idx = resources.len();
        by_name.insert(name, idx);
        resources.push(res);
    }
    (resources, by_name)
}

fn build_style_closures(
    protocol: &WebUIProtocol,
    chunk_index: &HashMap<&str, u32>,
    resource_by_name: &HashMap<String, usize>,
    resources: &[AnalyzedStyleResource],
) -> BTreeMap<String, AnalyzedStyleClosure> {
    let mut out = BTreeMap::new();

    for (root, closure) in &protocol.style_closures {
        let count = WebUIProtocol::style_closure_unit_count(closure);
        let mut units = Vec::with_capacity(count);
        let mut seen = HashSet::with_capacity(count);
        for pos in 0..count {
            let Some(unit) = protocol.style_closure_unit(closure, chunk_index, pos) else {
                continue;
            };
            if !seen.insert(unit.name) {
                continue;
            }
            if let Some(&res_idx) = resource_by_name.get(unit.name) {
                units.push(res_idx);
            }
        }
        let static_html = prebake_closure_html(protocol, &units, resources);
        out.insert(
            root.clone(),
            AnalyzedStyleClosure {
                unit_indices: units,
                component_tags: closure.component_tags.clone(),
                uses_chunks: !closure.style_chunks.is_empty(),
                static_html,
            },
        );
    }

    out
}

fn prebake_closure_html(
    protocol: &WebUIProtocol,
    units: &[usize],
    resources: &[AnalyzedStyleResource],
) -> String {
    let mut html = String::new();
    let default_base = (!protocol.asset_base.is_empty()).then_some(protocol.asset_base.as_str());
    for &idx in units {
        let Some(res) = resources.get(idx) else {
            continue;
        };
        match res.css_strategy {
            CssStrategy::Link => {
                let base = default_base.filter(|_| codegen::is_base_relative(&res.resource));
                webui_handler::append_component_style_link_to_string(
                    &mut html,
                    base,
                    &res.resource,
                    &res.name,
                );
            }
            CssStrategy::Style | CssStrategy::Module => {
                html.push_str("<style data-webui-resource=\"");
                webui_handler::append_escaped_to_string(&mut html, &res.name);
                html.push_str(if res.css_strategy == CssStrategy::Module {
                    "\" data-webui-strategy=\"module\">"
                } else {
                    "\" data-webui-strategy=\"style\">"
                });
                if res.needs_style_escape {
                    let mut sink = webui_handler::aot_runtime::StringSink(&mut html);
                    let _ = webui_handler::aot_runtime::write_style_text(&mut sink, &res.resource);
                } else {
                    html.push_str(&res.resource);
                }
                html.push_str("</style>");
            }
        }
    }
    html
}

fn build_components(
    protocol: &WebUIProtocol,
    component_index: &HashMap<String, u32>,
    style_closures: &BTreeMap<String, AnalyzedStyleClosure>,
    _resource_by_name: &HashMap<String, usize>,
) -> (Vec<AnalyzedComponent>, HashMap<String, usize>) {
    let mut names: BTreeSet<&str> = BTreeSet::new();
    names.extend(component_index.keys().map(String::as_str));
    names.extend(protocol.components.keys().map(String::as_str));
    names.extend(protocol.client_fragments.keys().map(String::as_str));

    let mut list = Vec::with_capacity(names.len());
    let mut by_name = HashMap::with_capacity(names.len());

    for name in names {
        let component_bit = component_index.get(name).copied().unwrap_or(0);
        let (
            is_client_fragment,
            client_fragment_entry,
            uses_shadow_dom,
            inert_ssr_only,
            has_template_payload,
            ssr_template_json,
            full_template_json,
            legacy_template,
            css_href,
            css,
            hydration_mode,
            hydration_keys,
            navigation_mode,
            navigation_keys,
        ) = if let Some(comp) = protocol.components.get(name) {
            let ssr_json = if comp.template_json.is_empty() || comp.inert_ssr_only {
                String::new()
            } else if comp.ssr_only_html {
                codegen::elide_and_escape_template_json(&comp.template_json)
            } else {
                codegen::escape_script_safe_json(&comp.template_json)
            };
            let nav_mode = match comp.navigation_mode {
                Some(m) => clamp_nav_mode(m),
                None if !comp.navigation_keys.is_empty() => StaticNavigationMode::Keys,
                None => StaticNavigationMode::Absent,
            };
            (
                false,
                false,
                comp.uses_shadow_dom,
                comp.inert_ssr_only,
                !comp.template_json.is_empty() || !comp.template.is_empty(),
                ssr_json,
                comp.template_json.clone(),
                comp.template.clone(),
                comp.css_href.clone(),
                comp.css.clone(),
                clamp_proj_mode(comp.hydration_mode),
                comp.hydration_keys.clone(),
                nav_mode,
                comp.navigation_keys.clone(),
            )
        } else if let Some(frag) = protocol.client_fragments.get(name) {
            let owner = protocol.components.get(&frag.owner);
            let ssr_json = if frag.template_json.is_empty() {
                String::new()
            } else {
                codegen::escape_script_safe_json(&frag.template_json)
            };
            let (hyd_mode, hyd_keys) = match owner {
                Some(c) => (clamp_proj_mode(c.hydration_mode), c.hydration_keys.clone()),
                None => (StaticProjectionMode::All, Vec::new()),
            };
            let nav_mode = frag
                .state_mode
                .map_or(StaticNavigationMode::Absent, clamp_nav_mode);
            (
                true,
                frag.entry,
                false,
                false,
                !frag.template_json.is_empty(),
                ssr_json,
                frag.template_json.clone(),
                String::new(),
                String::new(),
                String::new(),
                hyd_mode,
                hyd_keys,
                nav_mode,
                frag.state_keys.clone(),
            )
        } else {
            (
                false,
                false,
                false,
                false,
                false,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                StaticProjectionMode::All,
                Vec::new(),
                StaticNavigationMode::Absent,
                Vec::new(),
            )
        };

        let (
            style_closure_units,
            style_closure_component_tags,
            has_style_closure,
            style_closure_uses_chunks,
        ) = match style_closures.get(name) {
            Some(closure) => (
                closure
                    .unit_indices
                    .iter()
                    .map(|&u| {
                        #[allow(clippy::cast_possible_truncation)]
                        {
                            u as u32
                        }
                    })
                    .collect(),
                closure.component_tags.clone(),
                true,
                closure.uses_chunks,
            ),
            None => (Vec::new(), Vec::new(), false, false),
        };

        let idx = list.len();
        by_name.insert(name.to_owned(), idx);
        list.push(AnalyzedComponent {
            name: name.to_owned(),
            component_bit,
            is_client_fragment,
            client_fragment_entry,
            uses_shadow_dom,
            inert_ssr_only,
            has_template_payload,
            ssr_template_json,
            full_template_json,
            legacy_template,
            css_href,
            css,
            css_strategy: protocol.component_css_strategy(name),
            hydration_mode,
            hydration_keys,
            navigation_mode,
            navigation_keys,
            style_closure_units,
            style_closure_component_tags,
            has_style_closure,
            style_closure_uses_chunks,
        });
    }

    (list, by_name)
}

fn clamp_proj_mode(raw: i32) -> StaticProjectionMode {
    match StateProjectionMode::try_from(raw) {
        Ok(StateProjectionMode::None) => StaticProjectionMode::None,
        Ok(StateProjectionMode::Keys) => StaticProjectionMode::Keys,
        _ => StaticProjectionMode::All,
    }
}

fn clamp_nav_mode(raw: i32) -> StaticNavigationMode {
    match StateProjectionMode::try_from(raw) {
        Ok(StateProjectionMode::None) => StaticNavigationMode::None,
        Ok(StateProjectionMode::Keys) => StaticNavigationMode::Keys,
        _ => StaticNavigationMode::All,
    }
}

struct FragmentGraph {
    component_targets: BTreeSet<String>,
    component_callsite_counts: HashMap<String, usize>,
    entry_targets: Vec<String>,
    root_entries: Vec<String>,
    shared_or_recursive: HashSet<String>,
    lazy_fragment_bits: HashMap<String, u32>,
    has_routes: bool,
    has_lazy: bool,
    has_boundaries: bool,
    has_authored_raw_signals: bool,
}

fn encode_hydration_reads_subset(protocol: &WebUIProtocol) -> Result<Vec<u8>> {
    let mut subset = WebUIProtocol {
        hydration_reads: protocol.hydration_reads.clone(),
        ..WebUIProtocol::default()
    };
    for owner in protocol.hydration_reads.keys() {
        subset
            .components
            .insert(owner.clone(), webui_protocol::ComponentData::default());
    }
    for (id, frag) in &protocol.client_fragments {
        if protocol.components.contains_key(&frag.owner) {
            subset.components.entry(frag.owner.clone()).or_default();
        }
        subset.client_fragments.insert(
            id.clone(),
            webui_protocol::ClientFragmentData {
                owner: frag.owner.clone(),
                entry: frag.entry,
                ..webui_protocol::ClientFragmentData::default()
            },
        );
    }
    let bytes = subset.to_protobuf_deterministic()?;
    // Validate the compact subset at codegen time so a schema/owner mismatch
    // can never defer into a runtime decode error in generated code.
    let _ = WebUIProtocol::from_protobuf(&bytes)?;
    Ok(bytes)
}

fn analyze_fragment_graph(
    protocol: &WebUIProtocol,
    fragment_ids: &[String],
) -> Result<FragmentGraph> {
    let mut component_targets: BTreeSet<String> = BTreeSet::new();
    let mut component_callsite_counts: HashMap<String, usize> = HashMap::new();
    let mut subfragment_in_degree: HashMap<String, usize> = HashMap::new();
    let mut lazy_fragment_bits: HashMap<String, u32> = HashMap::new();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut has_routes = false;
    let mut has_lazy = false;
    let mut has_boundaries = false;
    let mut has_authored_raw_signals = false;

    for id in fragment_ids {
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        if list.contains_boundary {
            has_boundaries = true;
        }
        if protocol.components.contains_key(id) {
            component_targets.insert(id.clone());
        }
        let edges = adj.entry(id.as_str()).or_default();
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(comp)) => {
                    component_targets.insert(comp.fragment_id.clone());
                    *component_callsite_counts
                        .entry(comp.fragment_id.clone())
                        .or_insert(0) += 1;
                }
                Some(Fragment::ForLoop(fl)) => {
                    if fl.virtual_config.is_some() {
                        return Err(crate::CodegenError::UnsupportedFeature {
                            feature: "virtualized <for> repeats",
                            fragment: id.clone(),
                            help: "use runtime `WebUIHandler` with `Protocol` for protocols containing virtualized repeats",
                        });
                    }
                    *subfragment_in_degree
                        .entry(fl.fragment_id.clone())
                        .or_insert(0) += 1;
                    edges.push(fl.fragment_id.as_str());
                }
                Some(Fragment::IfCond(ic)) => {
                    if ic.lazy {
                        has_lazy = true;
                        let next_bit = u32::try_from(lazy_fragment_bits.len()).unwrap_or(u32::MAX);
                        lazy_fragment_bits
                            .entry(ic.fragment_id.clone())
                            .or_insert(next_bit);
                    }
                    *subfragment_in_degree
                        .entry(ic.fragment_id.clone())
                        .or_insert(0) += 1;
                    edges.push(ic.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    *subfragment_in_degree
                        .entry(attr.template.clone())
                        .or_insert(0) += 1;
                }
                Some(Fragment::Route(route)) => {
                    has_routes = true;
                    collect_route_targets_iterative(
                        route,
                        &mut component_targets,
                        &mut subfragment_in_degree,
                        edges,
                    );
                }
                Some(Fragment::Boundary(_)) => {
                    has_boundaries = true;
                }
                Some(Fragment::Signal(sig))
                    if sig.raw && !sig.raw_text_context && !sig.value.starts_with("}}}webui:") =>
                {
                    has_authored_raw_signals = true;
                }
                _ => {}
            }
        }
    }

    // Detect shared (>1 callsite) or cyclic non-component subfragments via iterative DFS.
    let mut shared_or_recursive: HashSet<String> = subfragment_in_degree
        .iter()
        .filter(|&(_, &deg)| deg > 1)
        .map(|(id, _)| id.clone())
        .collect();

    let mut color: HashMap<&str, u8> = HashMap::new(); // 0=unvisited, 1=visiting, 2=done
    for id in fragment_ids {
        if color.get(id.as_str()).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(id.as_str(), 0)];
        color.insert(id.as_str(), 1);
        while let Some((node, edge_idx)) = stack.last_mut() {
            let neighbors = adj.get(node).map(Vec::as_slice).unwrap_or(&[]);
            if *edge_idx < neighbors.len() {
                let next = neighbors[*edge_idx];
                *edge_idx += 1;
                match color.get(next).copied().unwrap_or(0) {
                    0 => {
                        color.insert(next, 1);
                        stack.push((next, 0));
                    }
                    1 => {
                        // Back edge -> cycle!
                        shared_or_recursive.insert(next.to_owned());
                    }
                    _ => {}
                }
            } else {
                color.insert(*node, 2);
                stack.pop();
            }
        }
    }

    // Entry targets: every protocol fragment (matching runtime `WebUIHandler::render`,
    // which accepts any existing fragment ID including ordinary subfragments).
    let entry_targets = fragment_ids.to_vec();
    let root_entries = fragment_ids
        .iter()
        .filter(|id| {
            !component_targets.contains(*id)
                && subfragment_in_degree.get(*id).copied().unwrap_or(0) == 0
        })
        .cloned()
        .collect();

    Ok(FragmentGraph {
        component_targets,
        component_callsite_counts,
        entry_targets,
        root_entries,
        shared_or_recursive,
        lazy_fragment_bits,
        has_routes,
        has_lazy,
        has_boundaries,
        has_authored_raw_signals,
    })
}

fn collect_route_targets_iterative<'a>(
    root: &'a WebUiFragmentRoute,
    component_targets: &mut BTreeSet<String>,
    subfragment_in_degree: &mut HashMap<String, usize>,
    edges: &mut Vec<&'a str>,
) {
    let mut stack = vec![root];
    while let Some(route) = stack.pop() {
        if !route.fragment_id.is_empty() {
            component_targets.insert(route.fragment_id.clone());
        }
        if !route.content_fragment_id.is_empty() {
            *subfragment_in_degree
                .entry(route.content_fragment_id.clone())
                .or_insert(0) += 1;
            edges.push(route.content_fragment_id.as_str());
        }
        for child in &route.children {
            stack.push(child);
        }
    }
}

/// Select components safe and profitable to inline directly at their callsites
/// (eliminating `Props_<slot>` stack structs and 3-way `PropValue` dispatches):
/// single-callsite or small (`<= 16` non-raw ops and `<= 4096` raw bytes)
/// components with no routes, outlets, boundaries, or cyclic (direct or mutual)
/// component references. Also returns per-component `(non_raw_ops, raw_bytes)`
/// costs so emitters can enforce a cumulative per-function expansion budget.
fn analyze_inline_components(
    protocol: &WebUIProtocol,
    graph: &FragmentGraph,
) -> HashMap<String, (usize, usize)> {
    const SMALL_COMP_MAX_OPS: usize = 16;
    const SMALL_COMP_MAX_RAW_BYTES: usize = 4096;
    let comp_edges = build_component_call_edges(protocol, &graph.component_targets);
    let cyclic_comps = find_cyclic_components(&graph.component_targets, &comp_edges);

    let mut costs = HashMap::new();
    for comp_id in &graph.component_targets {
        if graph.shared_or_recursive.contains(comp_id)
            || cyclic_comps.contains(comp_id.as_str())
            || !protocol.fragments.contains_key(comp_id)
        {
            continue;
        }
        let callsites = graph
            .component_callsite_counts
            .get(comp_id)
            .copied()
            .unwrap_or(0);
        if callsites == 0 {
            continue;
        }
        let Some((non_raw_ops, raw_bytes)) = measure_inlineable_comp_cost(protocol, comp_id) else {
            continue;
        };
        if callsites == 1
            || (non_raw_ops <= SMALL_COMP_MAX_OPS && raw_bytes <= SMALL_COMP_MAX_RAW_BYTES)
        {
            costs.insert(comp_id.clone(), (non_raw_ops, raw_bytes));
        }
    }
    costs
}

fn build_component_call_edges<'a>(
    protocol: &'a WebUIProtocol,
    component_targets: &'a BTreeSet<String>,
) -> HashMap<&'a str, Vec<&'a str>> {
    let mut edges: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
    for comp_id in component_targets {
        let mut callees = Vec::new();
        let mut seen_frags = HashSet::new();
        let mut seen_callees = HashSet::new();
        let mut stack = vec![comp_id.as_str()];
        while let Some(id) = stack.pop() {
            if !seen_frags.insert(id) {
                continue;
            }
            let Some(list) = protocol.fragments.get(id) else {
                continue;
            };
            for frag in &list.fragments {
                match frag.fragment.as_ref() {
                    Some(Fragment::Component(c)) => {
                        if seen_callees.insert(c.fragment_id.as_str()) {
                            callees.push(c.fragment_id.as_str());
                        }
                    }
                    Some(Fragment::IfCond(ic)) => stack.push(ic.fragment_id.as_str()),
                    Some(Fragment::ForLoop(fl)) => stack.push(fl.fragment_id.as_str()),
                    Some(Fragment::Route(r)) if !r.fragment_id.is_empty() => {
                        stack.push(r.fragment_id.as_str());
                    }
                    _ => {}
                }
            }
        }
        edges.insert(comp_id.as_str(), callees);
    }
    edges
}

fn find_cyclic_components<'a>(
    component_targets: &'a BTreeSet<String>,
    edges: &HashMap<&'a str, Vec<&'a str>>,
) -> HashSet<&'a str> {
    let mut cyclic = HashSet::new();
    for start in component_targets {
        let start = start.as_str();
        let mut visited = HashSet::new();
        let mut stack: Vec<&'a str> = edges.get(start).cloned().unwrap_or_default();
        while let Some(node) = stack.pop() {
            if node == start {
                cyclic.insert(start);
                break;
            }
            if !visited.insert(node) {
                continue;
            }
            if let Some(next) = edges.get(node) {
                stack.extend(next.iter().copied());
            }
        }
    }
    cyclic
}

/// Count `(non_raw_ops, raw_bytes)` across a component's own scope; returns `None`
/// if it contains `<route>`, `<outlet>`, `<boundary>`, or self-recursion.
fn measure_inlineable_comp_cost(protocol: &WebUIProtocol, comp_id: &str) -> Option<(usize, usize)> {
    let mut ops = 0usize;
    let mut raw_bytes = 0usize;
    let mut visited = HashSet::new();
    let mut stack = vec![comp_id];
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let list = protocol.fragments.get(id)?;
        if list.contains_boundary {
            return None;
        }
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => {
                    raw_bytes = raw_bytes.saturating_add(raw.value.len());
                }
                None => {}
                Some(Fragment::Route(_))
                | Some(Fragment::Outlet(_))
                | Some(Fragment::Boundary(_))
                | Some(Fragment::BoundaryEnd(_)) => return None,
                Some(Fragment::Component(c)) => {
                    if c.fragment_id == comp_id {
                        return None;
                    }
                    ops += 1;
                }
                Some(Fragment::IfCond(ic)) => {
                    ops += 1;
                    stack.push(ic.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(fl)) => {
                    ops += 1;
                    stack.push(fl.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attr)) => {
                    ops += 1;
                    raw_bytes = raw_bytes
                        .saturating_add(attr.name.len())
                        .saturating_add(attr.value.len());
                    if !attr.template.is_empty() {
                        stack.push(attr.template.as_str());
                    }
                }
                _ => {
                    ops += 1;
                }
            }
        }
    }
    Some((ops, raw_bytes))
}

/// Select boundary-free, route-free, lazy-free components whose entire reachable
/// subtree can safely execute via compiled AOT `render_comp_<slot>` during
/// `render_streaming` / `stream_response`.
fn analyze_streaming_aot_components(
    protocol: &WebUIProtocol,
    graph: &FragmentGraph,
    components: &[AnalyzedComponent],
    component_by_name: &HashMap<String, usize>,
) -> BTreeSet<String> {
    let mut eligible = BTreeSet::new();
    for comp_id in &graph.component_targets {
        if is_streaming_aot_eligible(protocol, comp_id, components, component_by_name) {
            eligible.insert(comp_id.clone());
        }
    }
    eligible
}

fn is_streaming_aot_eligible(
    protocol: &WebUIProtocol,
    root_comp: &str,
    components: &[AnalyzedComponent],
    component_by_name: &HashMap<String, usize>,
) -> bool {
    let mut visited = HashSet::new();
    let mut stack = vec![root_comp];
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            return false;
        };
        if list.contains_boundary {
            return false;
        }
        if let Some(&cidx) = component_by_name.get(id) {
            let cmeta = &components[cidx];
            if cmeta.css_strategy == CssStrategy::Module && !cmeta.css.is_empty() {
                return false;
            }
        }
        let frags = &list.fragments;
        for (idx, frag) in frags.iter().enumerate() {
            match frag.fragment.as_ref() {
                Some(Fragment::Route(_))
                | Some(Fragment::Outlet(_))
                | Some(Fragment::Boundary(_))
                | Some(Fragment::BoundaryEnd(_)) => return false,
                Some(Fragment::IfCond(ic)) => {
                    if ic.lazy {
                        return false;
                    }
                    stack.push(ic.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(fl)) => {
                    stack.push(fl.fragment_id.as_str());
                }
                Some(Fragment::Component(c)) => {
                    stack.push(c.fragment_id.as_str());
                }
                Some(Fragment::Signal(sig)) => {
                    if let Some(structural) = structural_signal(frag) {
                        if let Some(root) = structural.strip_prefix("shadow_styles:") {
                            // Streaming Shadow `CssStrategy::Style` tags emit `data-ws-style`
                            // only on the first unharvested occurrence of each resource.
                            if protocol.style_closures.contains_key(root)
                                && protocol.uses_css_strategy(CssStrategy::Style)
                            {
                                return false;
                            }
                        } else if let Some(tag) = structural.strip_prefix("streaming_root:") {
                            // Require compiler-valid sequence: `streaming_root:<tag>`, `Raw(">")`, `Component(<tag>)`.
                            let valid_next = matches!(
                                frags.get(idx + 1).and_then(|f| f.fragment.as_ref()),
                                Some(Fragment::Raw(r)) if r.value == ">"
                            ) && matches!(
                                frags.get(idx + 2).and_then(|f| f.fragment.as_ref()),
                                Some(Fragment::Component(c)) if c.fragment_id == tag
                            );
                            if !valid_next {
                                return false;
                            }
                        }
                    } else if sig.raw && !sig.raw_text_context {
                        // Authored raw signals increment plugin `raw_index`.
                        return false;
                    }
                }
                _ => {}
            }
        }
    }
    true
}

fn analyze_component_props(
    protocol: &WebUIProtocol,
    fragment_ids: &[String],
    graph: &FragmentGraph,
) -> (
    HashMap<String, Vec<PropField>>,
    HashMap<String, HashSet<String>>,
) {
    // Pass 1: find all canonical prop names passed to each component at any callsite.
    let mut passed_props: HashMap<String, BTreeSet<String>> = HashMap::new();
    for id in fragment_ids {
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        let mut pending: Vec<String> = Vec::new();
        let mut collecting = false;
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Attribute(attr)) => {
                    if attr.attr_start {
                        pending.clear();
                        collecting = true;
                    }
                    if collecting && !attr.attr_skip {
                        pending.push(codegen::component_attr_prop_name(attr));
                    }
                }
                Some(Fragment::Component(comp)) if collecting => {
                    let entry = passed_props.entry(comp.fragment_id.clone()).or_default();
                    for prop in pending.drain(..) {
                        entry.insert(prop);
                    }
                    collecting = false;
                }
                _ => {}
            }
        }
    }

    // Pass 2: for each component, find root identifiers read inside its non-component scope
    // and which of those are accessed with dotted subpaths (`prop.field`, e.g. `todo.*`, `meta.*`).
    let mut props_map = HashMap::new();
    let mut dotted_map = HashMap::new();
    for comp_id in &graph.component_targets {
        let Some(passed) = passed_props.get(comp_id) else {
            props_map.insert(comp_id.clone(), Vec::new());
            dotted_map.insert(comp_id.clone(), HashSet::new());
            continue;
        };
        let (referenced, dotted) = collect_component_root_refs(protocol, comp_id);
        let mut fields = Vec::new();
        let mut dotted_props = HashSet::new();
        let mut used_idents = HashSet::new();
        for prop_name in passed {
            if !referenced.contains(prop_name) {
                continue;
            }
            if dotted.contains(prop_name) {
                dotted_props.insert(prop_name.clone());
            }
            let rust_ident = make_unique_rust_ident("p_", prop_name, &mut used_idents);
            fields.push(PropField {
                prop_name: prop_name.clone(),
                rust_ident,
            });
        }
        props_map.insert(comp_id.clone(), fields);
        dotted_map.insert(comp_id.clone(), dotted_props);
    }
    (props_map, dotted_map)
}

fn record_path_root(path: &str, roots: &mut HashSet<String>, dotted: &mut HashSet<String>) {
    let mut parts = path.split('.');
    let Some(first) = parts.next() else {
        return;
    };
    roots.insert(first.to_owned());
    if let Some(second) = parts.next() {
        if second != "length" {
            dotted.insert(first.to_owned());
        }
    }
}

fn collect_component_root_refs(
    protocol: &WebUIProtocol,
    comp_id: &str,
) -> (HashSet<String>, HashSet<String>) {
    let mut roots = HashSet::new();
    let mut dotted = HashSet::new();
    let mut visited = HashSet::new();
    let mut stack = vec![comp_id];

    while let Some(frag_id) = stack.pop() {
        if !visited.insert(frag_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(frag_id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Signal(sig)) => {
                    if !(sig.raw && sig.value.starts_with("}}}webui:")) {
                        record_path_root(&sig.value, &mut roots, &mut dotted);
                    }
                }
                Some(Fragment::Attribute(attr)) => {
                    if let Some(cond) = &attr.condition_tree {
                        collect_condition_roots(cond, &mut roots, &mut dotted);
                    }
                    if !attr.template.is_empty() {
                        stack.push(attr.template.as_str());
                    } else if !attr.raw_value && !attr.value.is_empty() {
                        record_path_root(&attr.value, &mut roots, &mut dotted);
                    }
                }
                Some(Fragment::IfCond(ic)) => {
                    if let Some(cond) = &ic.condition {
                        collect_condition_roots(cond, &mut roots, &mut dotted);
                    }
                    stack.push(ic.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(fl)) => {
                    record_path_root(&fl.collection, &mut roots, &mut dotted);
                    if let Some(vc) = &fl.virtual_config {
                        for path in [&vc.columns_path, &vc.count_path, &vc.start_path] {
                            if !path.is_empty() {
                                record_path_root(path, &mut roots, &mut dotted);
                            }
                        }
                        if let Some(cond) = &vc.sticky_condition {
                            collect_condition_roots(cond, &mut roots, &mut dotted);
                        }
                    }
                    stack.push(fl.fragment_id.as_str());
                }
                Some(Fragment::Route(route)) if !route.content_fragment_id.is_empty() => {
                    stack.push(route.content_fragment_id.as_str());
                }
                _ => {}
            }
        }
    }
    (roots, dotted)
}

fn collect_condition_roots(
    root_cond: &ConditionExpr,
    out: &mut HashSet<String>,
    dotted: &mut HashSet<String>,
) {
    let mut stack = vec![root_cond];
    while let Some(cond) = stack.pop() {
        match &cond.expr {
            Some(condition_expr::Expr::Identifier(id)) => {
                if id.value != "true" && id.value != "false" {
                    record_path_root(&id.value, out, dotted);
                }
            }
            Some(condition_expr::Expr::Predicate(pred)) => {
                record_path_root(&pred.left, out, dotted);
                if let webui_protocol::PredicateOperand::Path(path) =
                    webui_protocol::PredicateOperand::classify(&pred.right)
                {
                    record_path_root(path, out, dotted);
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Some(condition_expr::Expr::Compound(c)) => {
                if let Some(l) = c.left.as_deref() {
                    stack.push(l);
                }
                if let Some(r) = c.right.as_deref() {
                    stack.push(r);
                }
            }
            None => {}
        }
    }
}

fn build_route_groups(
    protocol: &WebUIProtocol,
    fragment_ids: &[String],
    component_by_name: &HashMap<String, usize>,
) -> (Vec<AnalyzedRouteGroup>, HashMap<String, usize>) {
    let mut groups = Vec::new();
    let mut map = HashMap::new();
    for id in fragment_ids {
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        let mut nodes = Vec::new();
        for frag in &list.fragments {
            if let Some(Fragment::Route(route)) = frag.fragment.as_ref() {
                nodes.push(analyze_route_node_iterative(route, component_by_name));
            }
        }
        if !nodes.is_empty() {
            let group_idx = groups.len();
            groups.push(AnalyzedRouteGroup { nodes });
            map.insert(id.clone(), group_idx);
        }
    }
    (groups, map)
}

fn analyze_route_node_iterative(
    root: &WebUiFragmentRoute,
    component_by_name: &HashMap<String, usize>,
) -> AnalyzedRouteNode {
    // Iterative post-order construction of the route tree.
    enum Work<'a> {
        Enter(&'a WebUiFragmentRoute),
        Build(&'a WebUiFragmentRoute, usize),
    }
    let mut work = vec![Work::Enter(root)];
    let mut built: Vec<AnalyzedRouteNode> = Vec::new();

    while let Some(step) = work.pop() {
        match step {
            Work::Enter(route) => {
                work.push(Work::Build(route, route.children.len()));
                for child in route.children.iter().rev() {
                    work.push(Work::Enter(child));
                }
            }
            Work::Build(route, child_count) => {
                let split_at = built.len().saturating_sub(child_count);
                let children: Vec<AnalyzedRouteNode> = built.drain(split_at..).collect();
                let is_relative = route.path.is_empty()
                    || webui_handler::route_matcher::is_relative_path(&route.path);
                built.push(AnalyzedRouteNode {
                    path: route.path.clone(),
                    component: route.fragment_id.clone(),
                    component_idx: component_by_name
                        .get(&route.fragment_id)
                        .and_then(|&i| u32::try_from(i).ok()),
                    segments: codegen::parse_route_segments(&route.path),
                    is_relative,
                    exact: route.exact,
                    allowed_query: route.allowed_query.clone(),
                    keep_alive: route.keep_alive,
                    cache_tags: route.cache_tags.clone(),
                    invalidates: route.invalidates.clone(),
                    pending_component: route.pending_component.clone(),
                    pending_component_idx: component_by_name
                        .get(&route.pending_component)
                        .and_then(|&i| u32::try_from(i).ok()),
                    error_component: route.error_component.clone(),
                    error_component_idx: component_by_name
                        .get(&route.error_component)
                        .and_then(|&i| u32::try_from(i).ok()),
                    content_fragment_id: route.content_fragment_id.clone(),
                    streaming_style_source: route.streaming_style_source,
                    children,
                });
            }
        }
    }

    built.pop().unwrap_or(AnalyzedRouteNode {
        path: String::new(),
        component: String::new(),
        component_idx: None,
        segments: Vec::new(),
        is_relative: false,
        exact: false,
        allowed_query: String::new(),
        keep_alive: false,
        cache_tags: Vec::new(),
        invalidates: Vec::new(),
        pending_component: String::new(),
        pending_component_idx: None,
        error_component: String::new(),
        error_component_idx: None,
        content_fragment_id: String::new(),
        streaming_style_source: false,
        children: Vec::new(),
    })
}

/// Iteratively enumerate pure-literal static route paths reachable from `entry_id`
/// (bounded to 64 paths and depth 8, cycle-guarded) for build-time bootstrap pre-baking.
fn collect_pure_literal_route_paths(
    protocol: &WebUIProtocol,
    entry_id: &str,
    route_groups: &[AnalyzedRouteGroup],
    fragment_route_group: &HashMap<String, usize>,
) -> Vec<String> {
    const MAX_STATIC_PATHS: usize = 64;
    const MAX_DEPTH: usize = 8;

    let Some(&group_idx) = fragment_route_group.get(entry_id) else {
        return Vec::new();
    };
    let Some(group) = route_groups.get(group_idx) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<(&AnalyzedRouteNode, Vec<String>, usize)> = Vec::new();
    for node in group.nodes.iter().rev() {
        stack.push((node, Vec::new(), 0));
    }
    while let Some((node, base_segs, depth)) = stack.pop() {
        if out.len() >= MAX_STATIC_PATHS || depth > MAX_DEPTH {
            continue;
        }
        let mut cur_segs = if node.is_relative {
            base_segs
        } else {
            Vec::new()
        };
        let mut all_literal = true;
        for seg in &node.segments {
            match seg {
                RouteSegment::Literal(lit) => cur_segs.push(lit.clone()),
                _ => {
                    all_literal = false;
                    break;
                }
            }
        }
        if !all_literal {
            continue;
        }
        let canonical = if cur_segs.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", cur_segs.join("/"))
        };
        // Only pre-bake when the route's own component doesn't introduce dynamic sub-routes.
        let comp_has_subroutes = !node.component.is_empty()
            && protocol.fragments.get(&node.component).is_some_and(|l| {
                l.fragments
                    .iter()
                    .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::Route(_))))
            });
        if !comp_has_subroutes && seen.insert(canonical.clone()) {
            out.push(canonical);
        }
        for child in node.children.iter().rev() {
            stack.push((child, cur_segs.clone(), depth + 1));
        }
    }
    out.sort_unstable();
    out
}

fn build_static_entry_bootstrap_from_plan(
    protocol: &WebUIProtocol,
    entry_id: &str,
    reachable: Vec<String>,
    extra_style_roots: &[String],
    style_meta: (
        &BTreeMap<String, AnalyzedStyleClosure>,
        &[AnalyzedStyleResource],
    ),
) -> StaticEntryBootstrap {
    let (style_closures, style_resources) = style_meta;
    let strategy = protocol.css_strategy();

    // Shadow Link preloads at head_end.
    let mut reachable_shadow_preload_units = Vec::new();
    if protocol.uses_css_strategy(CssStrategy::Link) {
        let mut seen = HashSet::new();
        for comp in &reachable {
            if protocol.component_uses_shadow_dom(comp) {
                if let Some(closure) = style_closures.get(comp) {
                    for &unit_idx in &closure.unit_indices {
                        if style_resources
                            .get(unit_idx)
                            .is_some_and(|r| r.css_strategy == CssStrategy::Link)
                            && seen.insert(unit_idx)
                        {
                            reachable_shadow_preload_units.push(unit_idx);
                        }
                    }
                }
            }
        }
    }

    // State projection keys.
    let mut full_state = protocol.initial_state_strategy != InitialStateStrategy::Components as i32;
    let mut hydration_keys: Vec<String> = Vec::new();
    if !full_state {
        for name in &reachable {
            let owner = protocol
                .client_fragments
                .get(name)
                .map_or(name.as_str(), |f| f.owner.as_str());
            let Some(comp) = protocol.components.get(owner) else {
                full_state = true;
                break;
            };
            match StateProjectionMode::try_from(comp.hydration_mode) {
                Ok(StateProjectionMode::All) | Err(_) => {
                    full_state = true;
                    break;
                }
                Ok(StateProjectionMode::Keys) => {
                    hydration_keys.extend(comp.hydration_keys.iter().cloned());
                }
                Ok(StateProjectionMode::None) if !comp.hydration_keys.is_empty() => {
                    hydration_keys.extend(comp.hydration_keys.iter().cloned());
                }
                Ok(StateProjectionMode::None) => {}
            }
        }
        if !full_state {
            hydration_keys.sort_unstable();
            hydration_keys.dedup();
        } else {
            hydration_keys.clear();
        }
    }

    // Pre-baked templates map JSON.
    let mut templates_json = String::new();
    let mut wrote_template = false;
    for name in &reachable {
        let payload = if let Some(comp) = protocol.components.get(name) {
            if comp.template_json.is_empty() || comp.inert_ssr_only {
                None
            } else if comp.ssr_only_html {
                Some(codegen::elide_and_escape_template_json(&comp.template_json))
            } else {
                Some(codegen::escape_script_safe_json(&comp.template_json))
            }
        } else if let Some(frag) = protocol.client_fragments.get(name) {
            if frag.template_json.is_empty() {
                None
            } else {
                Some(codegen::escape_script_safe_json(&frag.template_json))
            }
        } else {
            None
        };
        if let Some(json_body) = payload {
            if !wrote_template {
                templates_json.push('{');
                wrote_template = true;
            } else {
                templates_json.push(',');
            }
            templates_json.push_str(&script_safe_json_string(name));
            templates_json.push(':');
            templates_json.push_str(&json_body);
        }
    }
    if wrote_template {
        templates_json.push('}');
    }

    // Pre-baked css hrefs and module style specs (completed after componentStyles
    // so style-only compile-time inlined Light-DOM leaf CSS resources are included).
    let mut css_hrefs: Vec<&str> = if protocol.uses_css_strategy(CssStrategy::Link) {
        reachable
            .iter()
            .filter_map(|name| {
                protocol
                    .components
                    .get(name)
                    .filter(|c| protocol.component_data_css_strategy(c) == CssStrategy::Link)
                    .map(|c| c.css_href.as_str())
                    .filter(|h| !h.is_empty())
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut style_specs: Vec<&str> = if protocol.uses_css_strategy(CssStrategy::Module) {
        reachable
            .iter()
            .filter(|name| {
                protocol.components.get(name.as_str()).is_some_and(|c| {
                    protocol.component_data_css_strategy(c) == CssStrategy::Module
                        && !c.css.is_empty()
                })
            })
            .map(String::as_str)
            .collect()
    } else {
        Vec::new()
    };
    let mut inlined_module_importmaps: Vec<(String, String)> = Vec::new();

    // Component styles closures & resources (exact parity with `collect_borrowed_component_style_delta`).
    let mut style_roots: Vec<(String, Vec<usize>)> = Vec::new();
    let mut style_resource_indices: Vec<usize> = Vec::new();
    let mut style_inventory_hex = String::new();

    if !protocol.style_closures.is_empty() {
        let mut candidate_roots: Vec<&str> =
            Vec::with_capacity(reachable.len() + extra_style_roots.len() + 1);
        candidate_roots.push(entry_id);
        for name in extra_style_roots {
            if codegen::is_style_root(protocol, name) {
                candidate_roots.push(name.as_str());
            }
        }
        for name in &reachable {
            if codegen::is_style_root(protocol, name) {
                candidate_roots.push(name.as_str());
            }
        }
        let mut seen_roots = HashSet::new();
        let unique_roots: Vec<&str> = candidate_roots
            .into_iter()
            .filter(|root| codegen::is_style_root(protocol, root) && seen_roots.insert(*root))
            .collect();

        // Compute covered components for chunked builds.
        let mut covered: HashSet<&str> = HashSet::new();
        if !protocol.style_chunks.is_empty() {
            for root in &unique_roots {
                if let Some(closure) = protocol.style_closures.get(*root) {
                    for &chunk_idx in &closure.style_chunks {
                        if let Some(chunk) = protocol.style_chunks.get(chunk_idx as usize) {
                            covered.extend(chunk.component_tags.iter().map(String::as_str));
                        }
                    }
                }
            }
        }

        let mut seen_res = HashSet::new();
        for root in unique_roots {
            let Some(closure) = style_closures.get(root) else {
                continue;
            };
            if !closure.uses_chunks
                && !closure.component_tags.is_empty()
                && closure
                    .component_tags
                    .iter()
                    .all(|tag| covered.contains(tag.as_str()))
            {
                continue;
            }
            for &u in &closure.unit_indices {
                if seen_res.insert(u) {
                    style_resource_indices.push(u);
                }
            }
            style_roots.push((root.to_owned(), closure.unit_indices.clone()));
        }
        style_roots.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        style_resource_indices
            .sort_unstable_by(|&a, &b| style_resources[a].name.cmp(&style_resources[b].name));

        // Append style-only compile-time inlined Light-DOM leaf CSS resources
        // (exact parity with `webui_handler::collect_style_only_inlined_assets`).
        for &res_idx in &style_resource_indices {
            let res = &style_resources[res_idx];
            if !res.style_only_inlined || res.resource.is_empty() {
                continue;
            }
            match res.css_strategy {
                CssStrategy::Link => {
                    if !css_hrefs.contains(&res.resource.as_str()) {
                        css_hrefs.push(res.resource.as_str());
                    }
                }
                CssStrategy::Module => {
                    if !style_specs.contains(&res.name.as_str()) {
                        style_specs.push(res.name.as_str());
                    }
                    if !inlined_module_importmaps
                        .iter()
                        .any(|(n, _)| n == &res.name)
                    {
                        inlined_module_importmaps.push((res.name.clone(), res.resource.clone()));
                    }
                }
                CssStrategy::Style => {}
            }
        }

        if !protocol.build_id.is_empty() {
            let mut inv_bytes = Vec::new();
            for &res_idx in &style_resource_indices {
                let bit = style_resources[res_idx].style_bit;
                let byte_idx = (bit / 8) as usize;
                if byte_idx >= inv_bytes.len() {
                    inv_bytes.resize(byte_idx + 1, 0);
                }
                inv_bytes[byte_idx] |= 1 << (bit % 8);
            }
            style_inventory_hex = webui_handler::route_handler::encode_inventory(&inv_bytes);
        }
    }

    let css_hrefs_json = if css_hrefs.is_empty() {
        String::new()
    } else {
        codegen::escape_script_safe_json(&serde_json::to_string(&css_hrefs).unwrap_or_default())
    };
    let style_specs_json = if style_specs.is_empty() {
        String::new()
    } else {
        codegen::escape_script_safe_json(&serde_json::to_string(&style_specs).unwrap_or_default())
    };

    let has_style_resource = style_resource_indices
        .iter()
        .any(|&idx| style_resources[idx].css_strategy == CssStrategy::Style);
    let static_component_styles_json = if !has_style_resource {
        Some(prebake_static_component_styles_json(
            strategy,
            &style_roots,
            &style_resource_indices,
            style_resources,
        ))
    } else {
        None
    };

    StaticEntryBootstrap {
        reachable_components: reachable,
        reachable_shadow_preload_units,
        full_state,
        hydration_keys,
        templates_json,
        css_hrefs_json,
        style_specs_json,
        style_inventory_hex,
        style_roots,
        static_component_styles_json,
        style_resource_indices,
        inlined_module_importmaps,
    }
}

fn prebake_static_component_styles_json(
    strategy: CssStrategy,
    style_roots: &[(String, Vec<usize>)],
    resource_indices: &[usize],
    style_resources: &[AnalyzedStyleResource],
) -> String {
    let mut out = String::from("{\"closures\":{");
    for (idx, (root, units)) in style_roots.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&script_safe_json_string(root));
        out.push_str(":[");
        for (u_idx, &res_idx) in units.iter().enumerate() {
            if u_idx > 0 {
                out.push(',');
            }
            out.push_str(&script_safe_json_string(&style_resources[res_idx].name));
        }
        out.push(']');
    }
    out.push_str("},\"resources\":{");
    for (idx, &res_idx) in resource_indices.iter().enumerate() {
        let res = &style_resources[res_idx];
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&script_safe_json_string(&res.name));
        out.push_str(":{");
        match res.css_strategy {
            CssStrategy::Link => {
                out.push_str("\"href\":");
                out.push_str(&res.resource_json);
                out.push_str(",\"kind\":\"link\"");
                if !res.members_json.is_empty() {
                    out.push_str(",\"members\":");
                    out.push_str(&res.members_json);
                }
            }
            CssStrategy::Style => {
                out.push_str("\"css\":");
                out.push_str(&res.resource_json);
                out.push_str(",\"kind\":\"style\"");
                if !res.members_json.is_empty() {
                    out.push_str(",\"members\":");
                    out.push_str(&res.members_json);
                }
            }
            CssStrategy::Module => {
                out.push_str("\"css\":");
                out.push_str(&res.resource_json);
                out.push_str(",\"kind\":\"module\"");
                if !res.members_json.is_empty() {
                    out.push_str(",\"members\":");
                    out.push_str(&res.members_json);
                }
                out.push_str(",\"specifier\":");
                out.push_str(&script_safe_json_string(&res.name));
            }
        }
        out.push('}');
    }
    out.push_str("},\"strategy\":\"");
    out.push_str(strategy.wire_name());
    out.push_str("\",\"version\":1}");
    out
}

impl AnalyzedProtocol {
    /// Effective lazy-discovery relevance flags for `slot` (`HAS_LAZY` / `HAS_OUTLET`),
    /// masking out `HAS_OUTLET` when the protocol contains no routes.
    pub(crate) fn effective_lazy_flag(&self, slot: usize) -> u8 {
        let raw = self.lazy_flags.get(slot).copied().unwrap_or(0);
        if self.has_routes {
            raw
        } else {
            raw & LAZY_FLAG_HAS_LAZY
        }
    }

    /// Effective lazy-discovery relevance flags for a fragment ID.
    pub(crate) fn effective_lazy_flag_for(&self, id: &str) -> u8 {
        self.fragment_slots
            .get(id)
            .map_or(0, |&slot| self.effective_lazy_flag(slot))
    }
}

/// Iteratively compute `HAS_LAZY` and `HAS_OUTLET` propagation flags per fragment
/// slot, matching `webui_handler::lazy::LazyIndex::new`.
fn compute_lazy_flags(
    protocol: &WebUIProtocol,
    fragment_ids: &[String],
    fragment_slots: &HashMap<String, usize>,
) -> Vec<u8> {
    let mut flags = vec![0u8; fragment_ids.len()];
    let mut reverse = vec![Vec::new(); fragment_ids.len()];
    let mut targets = Vec::new();
    let mut route_stack = Vec::new();

    for (slot, id) in fragment_ids.iter().enumerate() {
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        targets.clear();
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::IfCond(cond)) => {
                    if cond.lazy {
                        flags[slot] |= LAZY_FLAG_HAS_LAZY;
                    }
                    targets.push(cond.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(fl)) => targets.push(fl.fragment_id.as_str()),
                Some(Fragment::Component(comp)) => targets.push(comp.fragment_id.as_str()),
                Some(Fragment::Route(route)) => {
                    route_stack.push(route);
                    while let Some(node) = route_stack.pop() {
                        if !node.fragment_id.is_empty() {
                            targets.push(node.fragment_id.as_str());
                        }
                        if !node.content_fragment_id.is_empty() {
                            targets.push(node.content_fragment_id.as_str());
                        }
                        route_stack.extend(node.children.iter());
                    }
                }
                Some(Fragment::Outlet(_)) => flags[slot] |= LAZY_FLAG_HAS_OUTLET,
                _ => {}
            }
        }
        for target in &targets {
            if let Some(&child) = fragment_slots.get(*target) {
                reverse[child].push(slot);
            }
        }
    }

    let mut pending: Vec<usize> = flags
        .iter()
        .enumerate()
        .filter_map(|(slot, &f)| (f != 0).then_some(slot))
        .collect();
    while let Some(child) = pending.pop() {
        for &parent in &reverse[child] {
            let next = flags[parent] | flags[child];
            if next != flags[parent] {
                flags[parent] = next;
                pending.push(parent);
            }
        }
    }

    flags
}

fn fragment_has_structural_signal(protocol: &WebUIProtocol, entry_id: &str, signal: &str) -> bool {
    protocol.fragments.get(entry_id).is_some_and(|list| {
        list.fragments.iter().any(|frag| {
            matches!(
                frag.fragment.as_ref(),
                Some(Fragment::Signal(sig)) if sig.raw && sig.value == signal
            )
        })
    })
}

fn estimate_entry_capacity(
    protocol: &WebUIProtocol,
    style_closures: &BTreeMap<String, AnalyzedStyleClosure>,
    entry_id: &str,
) -> usize {
    // Estimate only the non-loop page shell (plus static CSS closures). `<for>`
    // loops reserve exact runtime capacity using `__arr.len() * PER_ITER_BYTES`,
    // avoiding both 5-10x over-allocation on small lists and geometric reallocs
    // on large lists.
    let mut visited = HashSet::new();
    let mut stack = vec![entry_id];
    let mut estimate = 256usize;
    if let Some(doc_closure) = style_closures.get(entry_id) {
        estimate = estimate.saturating_add(doc_closure.static_html.len());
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
                Some(Fragment::Raw(raw)) => {
                    estimate = estimate.saturating_add(raw.value.len());
                }
                Some(Fragment::Signal(sig)) => {
                    if let Some(root) = sig.value.strip_prefix("}}}webui:shadow_styles:") {
                        if let Some(c) = style_closures.get(root) {
                            estimate = estimate.saturating_add(c.static_html.len());
                        }
                    } else if sig.value != "}}}webui:head_end"
                        && sig.value != "}}}webui:body_start"
                        && sig.value != "}}}webui:body_end"
                    {
                        estimate = estimate.saturating_add(24);
                    }
                }
                Some(Fragment::Attribute(attr)) => {
                    estimate = estimate.saturating_add(attr.name.len() + 20);
                }
                Some(Fragment::Component(comp)) => {
                    stack.push(comp.fragment_id.as_str());
                }
                Some(Fragment::IfCond(ic)) => {
                    stack.push(ic.fragment_id.as_str());
                }
                _ => {}
            }
        }
    }
    estimate.clamp(1024, 64 * 1024)
}

/// Estimate the rendered byte size of one iteration of a `<for>` loop body
/// (including static shadow CSS closures, attributes, signals, and nested loops).
pub(crate) fn estimate_loop_iter_capacity(
    protocol: &WebUIProtocol,
    style_closures: &BTreeMap<String, AnalyzedStyleClosure>,
    frag_id: &str,
) -> usize {
    let mut visited = HashSet::new();
    let mut stack = vec![(frag_id, 1usize)];
    let mut estimate = 16usize;
    while let Some((id, mult)) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => {
                    estimate = estimate.saturating_add(raw.value.len().saturating_mul(mult));
                }
                Some(Fragment::Signal(sig)) => {
                    if let Some(root) = sig.value.strip_prefix("}}}webui:shadow_styles:") {
                        if let Some(c) = style_closures.get(root) {
                            estimate =
                                estimate.saturating_add(c.static_html.len().saturating_mul(mult));
                        }
                    } else if !sig.value.starts_with("}}}webui:") {
                        estimate = estimate.saturating_add(28usize.saturating_mul(mult));
                    }
                }
                Some(Fragment::Attribute(attr)) if !attr.complex => {
                    estimate = estimate.saturating_add((attr.name.len() + 24).saturating_mul(mult));
                }
                Some(Fragment::Component(comp)) => {
                    stack.push((comp.fragment_id.as_str(), mult));
                }
                Some(Fragment::IfCond(ic)) => {
                    stack.push((ic.fragment_id.as_str(), mult));
                }
                Some(Fragment::ForLoop(fl)) => {
                    stack.push((fl.fragment_id.as_str(), mult.saturating_mul(2).min(8)));
                }
                _ => {}
            }
        }
    }
    estimate.clamp(32, 64 * 1024)
}

pub(crate) fn script_safe_json_string(value: &str) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
    codegen::escape_script_safe_json(&raw)
}

/// Sanitize an arbitrary fragment or prop name into a valid, unique Rust identifier.
pub(crate) fn make_unique_rust_ident(
    prefix: &str,
    raw: &str,
    used: &mut HashSet<String>,
) -> String {
    let mut base = String::with_capacity(prefix.len() + raw.len());
    base.push_str(prefix);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            base.push(ch);
        } else {
            base.push('_');
        }
    }
    if used.insert(base.clone()) {
        return base;
    }
    let mut suffix = 1usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

/// Format a Rust string literal (`"..."` escaped cleanly).
pub(crate) fn rust_str_lit(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Format raw bytes as a single Rust byte-string literal (`b"..."`) so `rustc`
/// parses one token instead of one decimal expression per byte.
pub(crate) fn rust_byte_str_lit(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2 + 3);
    out.push_str("b\"");
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(char::from(b)),
            _ => {
                out.push_str("\\x");
                out.push(char::from(HEX[usize::from(b >> 4)]));
                out.push(char::from(HEX[usize::from(b & 0x0f)]));
            }
        }
    }
    out.push('"');
    out
}

/// Extract structural signal name (`head_end`, `body_end`, `shadow_styles:...`, etc.).
pub(crate) fn structural_signal(frag: &WebUIFragment) -> Option<&str> {
    match frag.fragment.as_ref()? {
        Fragment::Signal(sig) if sig.raw => sig.value.strip_prefix("}}}webui:"),
        _ => None,
    }
}
