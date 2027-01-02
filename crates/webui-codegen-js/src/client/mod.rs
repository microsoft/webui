// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Ahead-of-time (AOT) JavaScript ESM client template code generator compiled
//! from `WebUIProtocol`.
//!
//! Compiles WebUI component templates, `<if>` conditionals, and `<for>` loops
//! into static, zero-`eval`, strict CSP & Trusted Types compliant ES modules
//! (`*.client.mjs` + `*.client.d.mts`) with monomorphic `item.prop` / `host.prop`
//! property access, unrolled DOM slot walks, and compact single-object leaf rows.

mod emit_block;
mod emit_leaf;
mod expr;
mod graph;
mod html_compact;
mod layout;
mod lazy;
mod parse_meta;
mod routes;
mod styles;

// Verification-only re-export for out-of-workspace property and fuzz tests.
#[doc(hidden)]
pub use html_compact::compact_client_html;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use webui_protocol::i18n::MessageScope;
use webui_protocol::{ComponentData, WebUIProtocol};

use crate::js_str::push_js_string;
use crate::CodegenError;
use expr::RuntimeImports;
use styles::{ComponentStylePlan, SharedHrefTable, StyleUnitInfo};

/// Default ESM specifier for the thin shared AOT client runtime.
pub const DEFAULT_CLIENT_RUNTIME_SPECIFIER: &str = "@microsoft/webui-framework/aot-runtime.js";

/// Default entry HTML fragment name used to partition startup vs. per-route AOT modules.
pub const DEFAULT_CLIENT_ENTRY: &str = "index.html";

/// Relative path of the emitted startup entry AOT client module.
pub const AOT_ENTRY_MODULE_PATH: &str = "aot/entry.client.mjs";

/// Relative path of the emitted dynamic route-loader AOT client module (routed protocols only).
pub const AOT_ROUTES_MODULE_PATH: &str = "aot/routes.client.mjs";

/// Options controlling split AOT JavaScript ESM client template code generation.
#[derive(Debug, Clone)]
pub struct JsClientOptions {
    /// Entry HTML fragment name used to partition startup vs. per-route AOT modules
    /// (default: `"index.html"`).
    pub entry: String,
    /// ESM import specifier for the thin AOT client runtime
    /// (default: `"@microsoft/webui-framework/aot-runtime.js"`).
    pub runtime_specifier: String,
    /// Resolved dynamic-import script specifiers per `<if lazy>` region ID
    /// (`region_id -> [(tag, specifier)]`), relative to `aot/lazy.client.mjs`
    /// (or bare package specifiers). When non-empty, `aot/lazy.client.mjs`
    /// automatically wires `_rls(...)` alongside `_rll(...)`.
    pub lazy_scripts: BTreeMap<String, Vec<(String, String)>>,
    /// When true, strip banner comments, leading indentation, and unnecessary
    /// line breaks from emitted `.client.mjs` modules.
    pub minify: bool,
}

impl Default for JsClientOptions {
    fn default() -> Self {
        Self {
            entry: DEFAULT_CLIENT_ENTRY.to_owned(),
            runtime_specifier: DEFAULT_CLIENT_RUNTIME_SPECIFIER.to_owned(),
            lazy_scripts: BTreeMap::new(),
            minify: false,
        }
    }
}

/// One emitted file in a split AOT client ES module graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsClientFile {
    /// Portable relative path using `/` separators (e.g. `"aot/entry.client.mjs"`,
    /// `"aot/components/item-card.client.mjs"`, `"aot/routes/about.client.mjs"`).
    pub path: String,
    /// UTF-8 source text (`.mjs` ES module or `.d.mts` TypeScript declaration).
    pub content: String,
}

/// Complete split AOT client ES module graph emitted from a [`WebUIProtocol`].
///
/// Never emits a monolithic bundle containing every component: each component
/// lives in its own tree-shakeable `aot/components/<tag>.client.mjs` module,
/// each referenced CSS resource lives in `aot/styles/<id>.client.mjs`,
/// `aot/entry.client.mjs` imports only startup/entry-reachable components, and
/// multi-route protocols emit one `aot/routes/<slug>.client.mjs` per `<route>`
/// plus a bundler-splittable `aot/routes.client.mjs` dynamic loader map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsClientOutput {
    /// Relative path of the startup entry module (`"aot/entry.client.mjs"`).
    pub entry: String,
    /// Relative path of the dynamic route-loader module (`"aot/routes.client.mjs"`)
    /// when the protocol declares `<route>` targets.
    pub routes_entry: Option<String>,
    /// Map from normalized declared route pattern (e.g. `"/"`, `"/mail/:folderId"`)
    /// to the ordered, deduplicated list of `aot/routes/<slug>.client.mjs` relative
    /// paths loaded for that route.
    pub route_modules: BTreeMap<String, Vec<String>>,
    /// Content-addressed client i18n message scopes keyed by `scope.id` for all
    /// emittable localized components and lazy regions (empty when unlocalized).
    /// The application build moves these into `BuildResult::i18n_manifest`
    /// at finalization rather than retaining a second copy of the contracts.
    pub i18n_scopes: BTreeMap<String, MessageScope>,
    /// All emitted `.client.mjs` and `.client.d.mts` files in deterministic sorted order.
    pub files: Vec<JsClientFile>,
}

impl JsClientOutput {
    /// Look up one emitted file's contents by relative path.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&str> {
        self.files
            .binary_search_by(|f| f.path.as_str().cmp(path))
            .ok()
            .map(|idx| self.files[idx].content.as_str())
    }
}

fn validate_protocol_fragments(protocol: &WebUIProtocol) -> Result<(), CodegenError> {
    // Streaming `<boundary>`, `<if lazy>`, and virtualized `<for>` are all
    // compiled by the AOT client backend; nothing to reject in fragment scan.
    let _ = protocol;
    Ok(())
}

/// Compile an already-decoded [`WebUIProtocol`] IR into a split AOT JavaScript
/// ESM client module graph.
///
/// # Errors
///
/// Returns [`CodegenError`] if any component uses a non-WebUI plugin format,
/// carries malformed v8 template JSON, has an unsafe tag name, or uses a feature
/// not yet supported by the AOT client backend.
#[must_use = "the generated split ESM client modules must be written or bundled"]
pub fn emit_client(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    options: &JsClientOptions,
) -> Result<JsClientOutput, CodegenError> {
    validate_protocol_fragments(protocol)?;

    let components = collect_emittable_components(protocol, template_jsons)?;
    let runtime_spec = if options.runtime_specifier.is_empty() {
        DEFAULT_CLIENT_RUNTIME_SPECIFIER
    } else {
        options.runtime_specifier.as_str()
    };
    let entry_name = if options.entry.is_empty() {
        DEFAULT_CLIENT_ENTRY
    } else {
        options.entry.as_str()
    };

    let (mut style_units, comp_style_plans) =
        styles::build_split_style_plans(protocol, &components);
    styles::mark_standalone_style_units(&mut style_units, &comp_style_plans);
    let component_stems = build_component_stems(&components);
    let mut files: Vec<JsClientFile> =
        Vec::with_capacity(2 + style_units.len() + components.len() * 2 + 4);

    let known_set: BTreeSet<&str> = components.keys().copied().collect();
    let module_graph = graph::plan_client_module_graph(protocol, entry_name, &known_set)?;

    // Parse all component metas once and assign client message slots before
    // trivial-host detection and module emission.
    let mut parsed_metas: HashMap<&str, parse_meta::ComponentMeta> =
        HashMap::with_capacity(components.len());
    for (&tag, &data) in &components {
        let json = template_jsons.get(tag).map_or("", String::as_str);
        let mut meta = parse_meta::parse_component_meta(tag, json)?;
        meta.assign_messages(data.ssr_only_html)?;
        parsed_metas.insert(tag, meta);
    }

    let reachable_tags = collect_reachable_tags(&module_graph);
    let lazy_owners: HashSet<&str> = protocol
        .client_fragments
        .values()
        .map(|f| f.owner.as_str())
        .collect();
    let trivial_empty_hosts = collect_trivial_empty_hosts(
        &components,
        &parsed_metas,
        &comp_style_plans,
        &reachable_tags,
        &lazy_owners,
    );

    let lazy_plan_ctx = lazy::LazyPlanCtx {
        known_components: &known_set,
        trivial_empty_hosts: &trivial_empty_hosts,
        style_units: &style_units,
        comp_style_plans: &comp_style_plans,
        lazy_scripts: &options.lazy_scripts,
        template_jsons,
        parsed_metas: &parsed_metas,
    };
    let lazy_plan = lazy::plan_lazy_files(protocol, &lazy_plan_ctx)?;
    for region in &lazy_plan.regions {
        if region.meta.has_message_updates {
            if let Some(owner) = parsed_metas.get_mut(region.owner_tag.as_str()) {
                owner.has_message_updates = true;
            }
        }
    }
    let route_plan = routes::plan_route_loaders(&module_graph, &trivial_empty_hosts);
    let inline_owners =
        compute_single_owner_inlining(&module_graph, &route_plan, &lazy_plan, &trivial_empty_hosts);

    let entry_tags: HashSet<&str> = module_graph
        .entry_components
        .iter()
        .map(String::as_str)
        .collect();
    let module_href_sets = collect_module_link_href_sets(&HrefScanCtx {
        components: &components,
        style_units: &style_units,
        comp_style_plans: &comp_style_plans,
        module_graph: &module_graph,
        route_plan: &route_plan,
        lazy_plan: &lazy_plan,
        inline_owners: &inline_owners,
        trivial_empty_hosts: &trivial_empty_hosts,
        entry_tags: &entry_tags,
    });
    let shared_hrefs = styles::build_shared_href_table(&style_units, &module_href_sets);
    let eager_hrefs = shared_hrefs.tier_only();
    styles::emit_shared_and_style_files(protocol, &style_units, &shared_hrefs, &mut files);

    let comp_ctx = ComponentEmitCtx {
        protocol,
        known_components: &known_set,
        components: &components,
        style_units: &style_units,
        comp_style_plans: &comp_style_plans,
        shared_hrefs: &shared_hrefs,
        eager_hrefs: &eager_hrefs,
        entry_tags: &entry_tags,
        component_stems: &component_stems,
        trivial_empty_hosts: &trivial_empty_hosts,
        parsed_metas: &parsed_metas,
        owner_exported_blocks: &lazy_plan.owner_exported_blocks,
        owner_lazy: &lazy_plan.owner_lazy,
        empty_global_externals: &lazy_plan.empty_global_externals,
        global_externals: &lazy_plan.global_externals,
        runtime_spec,
    };
    emit_component_files(&components, &comp_ctx, &mut files)?;
    lazy::emit_lazy_files(
        &lazy_plan,
        &comp_ctx,
        &inline_owners,
        &options.lazy_scripts,
        &mut files,
    )?;

    emit_entry_file(
        &module_graph.entry_components,
        &comp_ctx,
        &inline_owners,
        lazy_plan.has_orphan_lazy,
        &mut files,
    )?;
    emit_component_asset_styles_file(
        protocol,
        &comp_ctx,
        &module_graph.entry_components,
        &mut files,
    );
    let route_out = routes::emit_route_files(
        &route_plan,
        &module_graph,
        &comp_ctx,
        &inline_owners,
        &mut files,
    )?;

    if options.minify {
        for file in &mut files {
            if file.path.ends_with(".client.mjs") {
                file.content = minify_emitted_client_js(&file.content);
            }
        }
    }
    let i18n_scopes =
        collect_emitted_i18n_scopes(parsed_metas, &trivial_empty_hosts, lazy_plan.regions);

    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(JsClientOutput {
        entry: AOT_ENTRY_MODULE_PATH.to_owned(),
        routes_entry: route_out.routes_entry,
        route_modules: route_out.route_modules,
        i18n_scopes,
        files,
    })
}

/// Deterministic, zero-regex formatter for `--minify` `.client.mjs` output.
///
/// Every JS string literal emitted by this crate escapes embedded newlines as
/// `\n`, so every source line starts outside any string literal. Stripping
/// `//` comment lines, blank lines, leading indentation, and redundant line
/// breaks after `;`, `{`, `}`, `,`, `[`, `:` preserves 100% ESM validity.
fn minify_emitted_client_js(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for raw_line in code.lines() {
        let line = raw_line.trim_start_matches(' ');
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if let Some(&prev) = out.as_bytes().last() {
            if !matches!(prev, b';' | b'{' | b'}' | b',' | b'[' | b':') {
                out.push('\n');
            }
        }
        out.push_str(line);
    }
    out.push('\n');
    out
}

fn collect_emittable_components<'a>(
    protocol: &'a WebUIProtocol,
    template_jsons: &HashMap<String, String>,
) -> Result<BTreeMap<&'a str, &'a ComponentData>, CodegenError> {
    let mut components: BTreeMap<&str, &ComponentData> = BTreeMap::new();
    for (tag, data) in &protocol.components {
        if data.inert_ssr_only {
            continue;
        }
        let has_json = template_jsons.get(tag).is_some_and(|j| !j.is_empty());
        if !has_json {
            if !data.template.is_empty() {
                return Err(CodegenError::UnsupportedPlugin(format!(
                    "component <{tag}> uses non-WebUI template metadata; AOT client codegen requires `--plugin webui`"
                )));
            }
            if data.has_client_template {
                return Err(CodegenError::InvalidProtocol(format!(
                    "component <{tag}> is missing build-time client template metadata"
                )));
            }
            continue;
        }
        components.insert(tag.as_str(), data);
    }
    Ok(components)
}

fn build_component_stems<'a>(
    components: &BTreeMap<&'a str, &ComponentData>,
) -> HashMap<&'a str, String> {
    let mut used: HashSet<String> = HashSet::with_capacity(components.len());
    let mut stems: HashMap<&'a str, String> = HashMap::with_capacity(components.len());
    for &tag in components.keys() {
        let base = graph::sanitize_file_stem(tag, "component");
        let stem = graph::unique_slug(&base, &mut used);
        stems.insert(tag, stem);
    }
    stems
}

fn collect_reachable_tags(module_graph: &graph::ClientModuleGraph) -> HashSet<&str> {
    let mut out = HashSet::new();
    for tag in &module_graph.entry_components {
        out.insert(tag.as_str());
    }
    for tag in &module_graph.boundary_components {
        out.insert(tag.as_str());
    }
    for route in &module_graph.routes {
        for tag in &route.components {
            out.insert(tag.as_str());
        }
    }
    out
}

fn collect_trivial_empty_hosts<'a>(
    components: &BTreeMap<&'a str, &ComponentData>,
    parsed_metas: &HashMap<&'a str, parse_meta::ComponentMeta>,
    comp_style_plans: &BTreeMap<String, ComponentStylePlan>,
    reachable_tags: &HashSet<&str>,
    lazy_owners: &HashSet<&str>,
) -> BTreeSet<&'a str> {
    let mut out = BTreeSet::new();
    for (&tag, &data) in components {
        if !reachable_tags.contains(tag) || lazy_owners.contains(tag) {
            continue;
        }
        let has_styles = comp_style_plans
            .get(tag)
            .is_some_and(|p| !p.unit_ids.is_empty());
        if has_styles {
            continue;
        }
        let Some(meta) = parsed_metas.get(tag) else {
            continue;
        };
        let is_empty_th = meta.static_host
            && !data.ssr_only_html
            && meta.i18n.id.is_empty()
            && meta.root.html.is_empty()
            && meta.blocks.is_empty()
            && !meta.root.has_inner_bindings()
            && meta.root_events.is_empty()
            && matches!(meta.descendant_state, parse_meta::DescendantState::None)
            && matches!(meta.shadow, parse_meta::ShadowDomConfig::None)
            && meta.work_policy.is_none()
            && meta.template_roots.is_empty()
            && meta.template_attrs.is_none()
            && meta.root.deps.is_empty();
        if is_empty_th {
            out.insert(tag);
        }
    }
    out
}

/// Sole owning module for a single-owner component eligible for direct inlining.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InlineOwner {
    Entry,
    Boundary,
    Route(usize),
    Lazy(String),
}

fn compute_single_owner_inlining<'a>(
    module_graph: &'a graph::ClientModuleGraph,
    route_plan: &'a routes::RouteLoadersPlan,
    lazy_plan: &'a lazy::LazyPlan,
    trivial_empty_hosts: &BTreeSet<&str>,
) -> HashMap<&'a str, InlineOwner> {
    let mut owners: HashMap<&'a str, Option<InlineOwner>> = HashMap::new();
    let mut record = |tag: &'a str, owner: InlineOwner| {
        if trivial_empty_hosts.contains(tag) || lazy_plan.owner_exported_blocks.contains_key(tag) {
            return;
        }
        match owners.get_mut(tag) {
            None => {
                owners.insert(tag, Some(owner));
            }
            Some(slot) => {
                if slot.as_ref() != Some(&owner) {
                    *slot = None;
                }
            }
        }
    };
    for tag in &module_graph.entry_components {
        record(tag.as_str(), InlineOwner::Entry);
    }
    for tag in &module_graph.boundary_components {
        record(tag.as_str(), InlineOwner::Boundary);
    }
    for (li, umod) in route_plan.unique_modules.iter().enumerate() {
        for tag in &umod.components {
            record(tag.as_str(), InlineOwner::Route(li));
        }
    }
    for region in &lazy_plan.regions {
        for tag in &region.comp_deps {
            record(tag.as_str(), InlineOwner::Lazy(region.region_id.clone()));
        }
    }
    owners
        .into_iter()
        .filter_map(|(tag, opt)| opt.map(|o| (tag, o)))
        .collect()
}

struct HrefScanCtx<'a> {
    components: &'a BTreeMap<&'a str, &'a ComponentData>,
    style_units: &'a BTreeMap<String, StyleUnitInfo>,
    comp_style_plans: &'a BTreeMap<String, ComponentStylePlan>,
    module_graph: &'a graph::ClientModuleGraph,
    route_plan: &'a routes::RouteLoadersPlan,
    lazy_plan: &'a lazy::LazyPlan,
    inline_owners: &'a HashMap<&'a str, InlineOwner>,
    trivial_empty_hosts: &'a BTreeSet<&'a str>,
    entry_tags: &'a HashSet<&'a str>,
}

/// Collect per-module Link CSS href sets strictly across **deferred** client modules
/// (`routes/*.client.mjs`, `lazy/*.client.mjs`, and non-entry `components/*.client.mjs`).
/// Eager entry-level modules (`entry.client.mjs`, entry-imported `components/*.client.mjs`,
/// `routes.client.mjs`, `lazy.client.mjs`, `component-assets.client.mjs`) are excluded so
/// bundlers never merge deferred `_hrefs.client.mjs` exports into the Cold `/` runtime chunk.
fn collect_module_link_href_sets(scan: &HrefScanCtx<'_>) -> Vec<HashSet<String>> {
    let HrefScanCtx {
        components,
        style_units,
        comp_style_plans,
        module_graph,
        route_plan,
        lazy_plan,
        inline_owners,
        trivial_empty_hosts,
        entry_tags,
    } = *scan;
    let add_owner = |tag: &str, set: &mut HashSet<String>| {
        if let Some(plan) = comp_style_plans.get(tag) {
            if plan.is_pure_link(style_units) {
                for uid in &plan.unit_ids {
                    if let Some(u) = style_units.get(uid.as_str()) {
                        if u.shared_link_idx.is_none() {
                            if let Some(href) = u.link_href.as_deref() {
                                set.insert(href.to_owned());
                            }
                        }
                    }
                }
            }
        }
        if let Some(entries) = lazy_plan.owner_lazy.get(tag) {
            for e in entries {
                for h in &e.hrefs {
                    set.insert(h.clone());
                }
            }
        }
    };

    let mut sets: Vec<HashSet<String>> = Vec::new();
    // Deferred standalone component files only (exclude entry-reachable components so
    // `entry.client.mjs` never transitively imports `_hrefs.client.mjs`).
    for &tag in components.keys() {
        if trivial_empty_hosts.contains(tag)
            || inline_owners.contains_key(tag)
            || entry_tags.contains(tag)
        {
            continue;
        }
        let mut s = HashSet::new();
        add_owner(tag, &mut s);
        if !s.is_empty() {
            sets.push(s);
        }
    }
    // Deferred boundary module (`routes/_boundaries.client.mjs`)
    let mut boundary_set = HashSet::new();
    for tag in &module_graph.boundary_components {
        if matches!(inline_owners.get(tag.as_str()), Some(InlineOwner::Boundary)) {
            add_owner(tag, &mut boundary_set);
        }
    }
    if !boundary_set.is_empty() {
        sets.push(boundary_set);
    }
    // Deferred route modules (`routes/*.client.mjs`)
    for (li, umod) in route_plan.unique_modules.iter().enumerate() {
        let mut rs = HashSet::new();
        for tag in &umod.components {
            if matches!(inline_owners.get(tag.as_str()), Some(InlineOwner::Route(r)) if *r == li) {
                add_owner(tag, &mut rs);
            }
        }
        if !rs.is_empty() {
            sets.push(rs);
        }
    }
    // Deferred lazy region modules (`lazy/*.client.mjs`; exclude eager `lazy.client.mjs`)
    for r in &lazy_plan.regions {
        let mut ls = HashSet::new();
        add_owner(&r.region_id, &mut ls);
        for tag in &r.comp_deps {
            if matches!(inline_owners.get(tag.as_str()), Some(InlineOwner::Lazy(id)) if id == &r.region_id)
            {
                add_owner(tag, &mut ls);
            }
        }
        if !ls.is_empty() {
            sets.push(ls);
        }
    }
    sets
}

pub(crate) struct ComponentEmitCtx<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) known_components: &'a BTreeSet<&'a str>,
    pub(crate) components: &'a BTreeMap<&'a str, &'a ComponentData>,
    pub(crate) style_units: &'a BTreeMap<String, StyleUnitInfo>,
    pub(crate) comp_style_plans: &'a BTreeMap<String, ComponentStylePlan>,
    pub(crate) shared_hrefs: &'a SharedHrefTable,
    pub(crate) eager_hrefs: &'a SharedHrefTable,
    pub(crate) entry_tags: &'a HashSet<&'a str>,
    pub(crate) component_stems: &'a HashMap<&'a str, String>,
    pub(crate) trivial_empty_hosts: &'a BTreeSet<&'a str>,
    pub(crate) parsed_metas: &'a HashMap<&'a str, parse_meta::ComponentMeta>,
    pub(crate) owner_exported_blocks: &'a HashMap<String, BTreeSet<usize>>,
    pub(crate) owner_lazy: &'a HashMap<String, Vec<lazy::OwnerLazyEntry>>,
    pub(crate) empty_global_externals: &'a HashSet<String>,
    pub(crate) global_externals: &'a HashSet<String>,
    pub(crate) runtime_spec: &'a str,
}

pub(crate) fn collect_i18n_scopes_for_tags<'a>(
    tags: impl IntoIterator<Item = &'a str>,
    parsed_metas: &HashMap<&str, parse_meta::ComponentMeta>,
) -> Vec<String> {
    let mut scopes: BTreeSet<&str> = BTreeSet::new();
    for tag in tags {
        if let Some(meta) = parsed_metas.get(tag) {
            if !meta.i18n.id.is_empty() {
                scopes.insert(meta.i18n.id.as_str());
            }
        }
    }
    scopes.into_iter().map(str::to_owned).collect()
}

pub(crate) fn push_js_string_array(out: &mut String, items: &[String]) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, item);
    }
    out.push(']');
}

fn collect_component_i18n_scopes(
    protocol: &WebUIProtocol,
    tag: &str,
    known_components: &BTreeSet<&str>,
    parsed_metas: &HashMap<&str, parse_meta::ComponentMeta>,
) -> Vec<String> {
    let mut closure: BTreeSet<String> = BTreeSet::new();
    graph::collect_component_closure(protocol, &[tag], known_components, &mut closure);
    collect_i18n_scopes_for_tags(closure.iter().map(String::as_str), parsed_metas)
}

fn collect_emitted_i18n_scopes(
    parsed_metas: HashMap<&str, parse_meta::ComponentMeta>,
    trivial_empty_hosts: &BTreeSet<&str>,
    lazy_regions: Vec<lazy::PlannedLazyRegion>,
) -> BTreeMap<String, MessageScope> {
    parsed_metas
        .into_iter()
        .filter(|(tag, _)| !trivial_empty_hosts.contains(tag))
        .map(|(_, meta)| meta.i18n)
        .chain(lazy_regions.into_iter().map(|region| region.meta.i18n))
        .filter(|scope| !scope.id.is_empty())
        .map(|scope| (scope.id.clone(), scope))
        .collect()
}

#[derive(Default)]
pub(crate) struct MultiCompModuleState<'a> {
    pub(crate) imports: RuntimeImports,
    pub(crate) fn_pools: emit_block::SharedFnPools,
    pub(crate) needs_build_id: bool,
    pub(crate) needs_css_strategy: bool,
    pub(crate) standalone_style_ids: BTreeMap<&'a str, usize>,
    pub(crate) shared_link_ids: BTreeSet<usize>,
    pub(crate) shared_cf_ids: BTreeSet<usize>,
    pub(crate) lazy_hrefs: lazy::LazyHrefPool,
    pub(crate) lazy_scripts: lazy::LazyScriptPool,
}

impl<'a> MultiCompModuleState<'a> {
    pub(crate) fn record_style_plan(
        &mut self,
        plan: Option<&'a ComponentStylePlan>,
        units: &BTreeMap<String, StyleUnitInfo>,
        shared_hrefs: &SharedHrefTable,
    ) {
        let Some(plan) = plan else {
            return;
        };
        if plan.is_pure_link(units) {
            for uid in &plan.unit_ids {
                if let Some(unit) = units.get(uid.as_str()) {
                    if let Some(idx) = unit.shared_link_idx {
                        self.shared_link_ids.insert(idx);
                    } else if let Some(href) = unit.link_href.as_deref() {
                        if let Some(&cf) = shared_hrefs.href_to_cf.get(href) {
                            self.shared_cf_ids.insert(cf);
                        }
                    }
                }
            }
        } else {
            self.needs_css_strategy = true;
            for uid in &plan.unit_ids {
                if units.get(uid.as_str()).is_some_and(|u| u.standalone) {
                    let next = self.standalone_style_ids.len();
                    self.standalone_style_ids
                        .entry(uid.as_str())
                        .or_insert(next);
                }
            }
        }
    }
}

pub(crate) struct InlinedComponentOut {
    pub(crate) body: String,
    pub(crate) reg_stmt: String,
}

/// Compile one single-owner component directly into its sole owning module (`entry`,
/// `routes/<slug>`, or `lazy/<slug>`) using distinct `_b{ci}_...`/`_c{ci}` symbols.
pub(crate) fn compile_inlined_component<'a>(
    tag: &str,
    ci: usize,
    in_subdir: bool,
    ctx: &'a ComponentEmitCtx<'a>,
    state: &mut MultiCompModuleState<'a>,
) -> Result<InlinedComponentOut, CodegenError> {
    let meta = ctx.parsed_metas.get(tag).ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("missing parsed meta for component <{tag}>"))
    })?;
    let ssr_only_html = ctx
        .components
        .get(tag)
        .is_some_and(|data| data.ssr_only_html);
    let empty_exports = BTreeSet::new();
    state.imports.need("_r1");
    state.needs_build_id = true;

    let mut body = String::with_capacity(1024);
    emit_block::emit_component_indexed(
        &mut body,
        &emit_block::ComponentEmitSpec {
            ci,
            meta,
            ssr_only_html,
            exported_blocks: &empty_exports,
            empty_global_externals: ctx.empty_global_externals,
            global_externals: ctx.global_externals,
        },
        &mut state.fn_pools,
        &mut state.imports,
    )?;

    let href_table = if in_subdir {
        ctx.shared_hrefs
    } else {
        ctx.eager_hrefs
    };
    let style_plan = ctx
        .comp_style_plans
        .get(tag)
        .filter(|p| !p.unit_ids.is_empty());
    styles::register_style_runtime_imports(style_plan, ctx.style_units, &mut state.imports);
    state.record_style_plan(style_plan, ctx.style_units, href_table);
    let style_inline_kind = match style_plan {
        None => 0u8,
        Some(p) if p.is_pure_link(ctx.style_units) => 1u8,
        Some(_) => {
            let style_var = format!("const _cs{ci}");
            styles::append_component_styles_binding(
                &mut body,
                (&style_var, tag),
                style_plan,
                ctx.style_units,
                (&state.standalone_style_ids, href_table),
            );
            2u8
        }
    };

    let mut reg_stmt = String::with_capacity(96);
    if let Some(entries) = ctx.owner_lazy.get(tag) {
        lazy::emit_owner_lazy_statements(
            &mut reg_stmt,
            entries,
            &mut lazy::OwnerLazyEmitCtx {
                in_subdir,
                shared_hrefs: href_table,
                sm_ids: &mut state.shared_link_ids,
                cf_ids: &mut state.shared_cf_ids,
                shared_pool: Some(&mut state.lazy_hrefs),
                script_pool: &mut state.lazy_scripts,
                imports: &mut state.imports,
            },
        );
    }
    reg_stmt.push_str("_r1(");
    push_js_string(&mut reg_stmt, tag);
    let _ = write!(reg_stmt, ",_c{ci},");
    match style_inline_kind {
        0 => reg_stmt.push('0'),
        1 => {
            if let Some(plan) = style_plan {
                styles::emit_pure_link_expr(&mut reg_stmt, tag, plan, ctx.style_units, href_table);
            }
        }
        _ => {
            let _ = write!(reg_stmt, "_cs{ci}");
        }
    }
    reg_stmt.push_str(",buildId);");
    Ok(InlinedComponentOut { body, reg_stmt })
}

fn emit_component_files(
    components: &BTreeMap<&str, &ComponentData>,
    ctx: &ComponentEmitCtx<'_>,
    files: &mut Vec<JsClientFile>,
) -> Result<(), CodegenError> {
    let comp_decl = emit_component_declaration(ctx.runtime_spec, false);
    let comp_decl_i18n = ctx
        .parsed_metas
        .values()
        .any(|meta| !meta.i18n.id.is_empty())
        .then(|| emit_component_declaration(ctx.runtime_spec, true));
    let empty_exports = BTreeSet::new();
    for (&tag, &data) in components {
        if ctx.trivial_empty_hosts.contains(tag) {
            continue;
        }
        let Some(meta) = ctx.parsed_metas.get(tag) else {
            continue;
        };
        let exported = ctx.owner_exported_blocks.get(tag).unwrap_or(&empty_exports);
        for &bi in exported {
            if bi >= meta.blocks.len() {
                return Err(CodegenError::InvalidProtocol(format!(
                    "lazy fragment references owner block b[{bi}] out of bounds ({}) on <{tag}>",
                    meta.blocks.len()
                )));
            }
        }
        let href_table = if ctx.entry_tags.contains(tag) {
            ctx.eager_hrefs
        } else {
            ctx.shared_hrefs
        };
        let mut imports = RuntimeImports::default();
        imports.need("_r1");
        let mut body = String::with_capacity(1024);
        let mut pools = emit_block::SharedFnPools::default();
        pools.add_ref_blocks(meta);
        emit_block::emit_component_indexed(
            &mut body,
            &emit_block::ComponentEmitSpec {
                ci: 0,
                meta,
                ssr_only_html: data.ssr_only_html,
                exported_blocks: exported,
                empty_global_externals: ctx.empty_global_externals,
                global_externals: ctx.global_externals,
            },
            &mut pools,
            &mut imports,
        )?;
        let mut full_body = String::with_capacity(body.len() + 256);
        pools.emit_decls(&mut full_body);
        full_body.push_str(&body);
        let body = full_body;

        let mut owner_lazy_js = String::new();
        let mut extra_sm: BTreeSet<usize> = BTreeSet::new();
        let mut extra_cf: BTreeSet<usize> = BTreeSet::new();
        let mut script_pool = lazy::LazyScriptPool::default();
        if let Some(entries) = ctx.owner_lazy.get(tag) {
            script_pool.count_entries(entries, true);
            lazy::emit_owner_lazy_statements(
                &mut owner_lazy_js,
                entries,
                &mut lazy::OwnerLazyEmitCtx {
                    in_subdir: true,
                    shared_hrefs: href_table,
                    sm_ids: &mut extra_sm,
                    cf_ids: &mut extra_cf,
                    shared_pool: None,
                    script_pool: &mut script_pool,
                    imports: &mut imports,
                },
            );
        }

        let style_plan = ctx
            .comp_style_plans
            .get(tag)
            .filter(|p| !p.unit_ids.is_empty());
        styles::register_style_runtime_imports(style_plan, ctx.style_units, &mut imports);
        let comp_i18n_scopes = if comp_decl_i18n.is_some() {
            collect_component_i18n_scopes(ctx.protocol, tag, ctx.known_components, ctx.parsed_metas)
        } else {
            Vec::new()
        };
        let mut comp_js = String::with_capacity(body.len() + owner_lazy_js.len() + 384);
        comp_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
        comp_js
            .push_str("// Zero-eval, strict CSP & Trusted Types compliant static ES module.\n\n");
        imports.emit_import(&mut comp_js, ctx.runtime_spec);
        styles::emit_style_module_imports(
            &mut comp_js,
            style_plan,
            ctx.style_units,
            (&extra_sm, &extra_cf),
            href_table,
        );
        script_pool.emit_decls(&mut comp_js);
        comp_js.push_str(&body);
        comp_js.push_str("\nexport const tag=");
        push_js_string(&mut comp_js, tag);
        comp_js.push_str(";\nexport const template=_c0;\n");

        styles::append_component_styles_export(
            &mut comp_js,
            tag,
            style_plan,
            ctx.style_units,
            href_table,
        );
        if !comp_i18n_scopes.is_empty() {
            comp_js.push_str("export const i18nScopes=");
            push_js_string_array(&mut comp_js, &comp_i18n_scopes);
            comp_js.push_str(";\n");
        }

        comp_js.push_str("let _done;\nexport function register(){if(_done)return;_done=1;");
        comp_js.push_str(&owner_lazy_js);
        comp_js.push_str("_r1(");
        push_js_string(&mut comp_js, tag);
        comp_js.push_str(",_c0,componentStyles,buildId);}\n");
        if !exported.is_empty() {
            comp_js.push_str("export const _eb={");
            for (ei, &bi) in exported.iter().enumerate() {
                if ei > 0 {
                    comp_js.push(',');
                }
                let _ = write!(comp_js, "{bi}:_b0_{bi}");
            }
            comp_js.push_str("};\n");
        }

        let stem = ctx.component_stems.get(tag).map_or(tag, String::as_str);
        files.push(JsClientFile {
            path: format!("aot/components/{stem}.client.mjs"),
            content: comp_js,
        });
        files.push(JsClientFile {
            path: format!("aot/components/{stem}.client.d.mts"),
            content: comp_decl_i18n
                .as_ref()
                .filter(|_| !comp_i18n_scopes.is_empty())
                .unwrap_or(&comp_decl)
                .clone(),
        });
    }
    Ok(())
}

fn emit_entry_file(
    entry_components: &[String],
    ctx: &ComponentEmitCtx<'_>,
    inline_owners: &HashMap<&str, InlineOwner>,
    has_lazy: bool,
    files: &mut Vec<JsClientFile>,
) -> Result<(), CodegenError> {
    let trivial_empty_hosts = ctx.trivial_empty_hosts;
    let component_stems = ctx.component_stems;
    let runtime_spec = ctx.runtime_spec;
    let active_entry: Vec<&str> = entry_components
        .iter()
        .map(String::as_str)
        .filter(|tag| !trivial_empty_hosts.contains(tag))
        .collect();

    let mut mod_state = MultiCompModuleState {
        needs_build_id: true,
        ..MultiCompModuleState::default()
    };
    if !trivial_empty_hosts.is_empty() {
        mod_state.imports.need("_re");
    }

    for &tag in &active_entry {
        if inline_owners
            .get(tag)
            .is_some_and(|o| matches!(o, InlineOwner::Entry))
        {
            if let Some(meta) = ctx.parsed_metas.get(tag) {
                mod_state.fn_pools.add_ref_blocks(meta);
            }
            if let Some(entries) = ctx.owner_lazy.get(tag) {
                mod_state.lazy_scripts.count_entries(entries, false);
            }
        }
    }

    let mut imported: Vec<(usize, &str)> = Vec::new();
    let mut inlined_bodies = String::new();
    let mut reg_stmts = String::new();
    let mut next_ci = 0usize;
    for &tag in &active_entry {
        let is_sole_owner = inline_owners
            .get(tag)
            .is_some_and(|o| matches!(o, InlineOwner::Entry));
        if is_sole_owner {
            let inlined = compile_inlined_component(tag, next_ci, false, ctx, &mut mod_state)?;
            next_ci += 1;
            inlined_bodies.push_str(&inlined.body);
            reg_stmts.push_str(&inlined.reg_stmt);
        } else {
            let idx = imported.len();
            imported.push((idx, tag));
            let _ = write!(reg_stmts, "_cr{idx}();");
        }
    }

    let mut lh_js = String::new();
    mod_state.lazy_hrefs.emit_const(
        &mut lh_js,
        ctx.eager_hrefs,
        &mut mod_state.shared_link_ids,
        &mut mod_state.shared_cf_ids,
    );

    let mut entry_js = String::with_capacity(
        256 + inlined_bodies.len()
            + lh_js.len()
            + (imported.len() + trivial_empty_hosts.len()) * 64,
    );
    entry_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    entry_js.push_str("// Imports and registers only startup/entry-reachable components.\n\n");
    mod_state.imports.emit_import(&mut entry_js, runtime_spec);
    styles::emit_multi_style_imports(
        &mut entry_js,
        &styles::MultiStyleImportSpec {
            include_build_id: true,
            needs_css_strategy: mod_state.needs_css_strategy,
            in_subdir: false,
            standalone_ids: &mod_state.standalone_style_ids,
            shared_link_ids: &mod_state.shared_link_ids,
            shared_cf_ids: &mod_state.shared_cf_ids,
        },
        ctx.style_units,
    );
    if has_lazy {
        entry_js.push_str("import {registerAotLazyLoaders as _rl} from \"./lazy.client.mjs\";\n");
    }
    for (idx, tag) in &imported {
        let stem = component_stems.get(tag).map_or(*tag, String::as_str);
        let _ = writeln!(
            entry_js,
            "import {{register as _cr{idx}}} from \"./components/{stem}.client.mjs\";"
        );
    }
    entry_js.push_str(&lh_js);
    mod_state.lazy_scripts.emit_decls(&mut entry_js);
    mod_state.fn_pools.emit_decls(&mut entry_js);
    let entry_i18n_scopes =
        collect_i18n_scopes_for_tags(active_entry.iter().copied(), ctx.parsed_metas);
    entry_js.push_str(&inlined_bodies);
    entry_js.push_str("\nexport {buildId};\n");
    if !entry_i18n_scopes.is_empty() {
        entry_js.push_str("export const i18nScopes=");
        push_js_string_array(&mut entry_js, &entry_i18n_scopes);
        entry_js.push_str(";\n");
    }
    entry_js.push_str("let _done;\nexport function registerAotClient(){if(_done)return;_done=1;");
    if has_lazy {
        entry_js.push_str("_rl();");
    }
    entry_js.push_str(&reg_stmts);
    for &tag in trivial_empty_hosts {
        entry_js.push_str("_re(");
        push_js_string(&mut entry_js, tag);
        entry_js.push_str(",buildId);");
    }
    entry_js.push_str("}\n");

    files.push(JsClientFile {
        path: AOT_ENTRY_MODULE_PATH.to_owned(),
        content: entry_js,
    });
    files.push(JsClientFile {
        path: "aot/entry.client.d.mts".to_owned(),
        content: emit_entry_declaration(!entry_i18n_scopes.is_empty()).to_owned(),
    });
    Ok(())
}

fn emit_component_asset_styles_file(
    protocol: &WebUIProtocol,
    ctx: &ComponentEmitCtx<'_>,
    entry_components: &[String],
    files: &mut Vec<JsClientFile>,
) {
    let style_units = ctx.style_units;
    let comp_style_plans = ctx.comp_style_plans;
    let shared_hrefs = ctx.eager_hrefs;
    let mut map: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for preload in &protocol.component_asset_style_preloads {
        if !preload.style_hrefs.is_empty() {
            map.insert(
                preload.root.as_str(),
                preload.style_hrefs.iter().map(String::as_str).collect(),
            );
        }
    }
    for (tag, plan) in comp_style_plans {
        if map.contains_key(tag.as_str()) || entry_components.iter().any(|e| e == tag) {
            continue;
        }
        let hrefs: Vec<&str> = plan
            .unit_ids
            .iter()
            .filter_map(|id| style_units.get(id)?.link_href.as_deref())
            .collect();
        if !hrefs.is_empty() {
            map.insert(tag.as_str(), hrefs);
        }
    }
    if map.is_empty() {
        return;
    }
    let mut href_counts: HashMap<&str, usize> = HashMap::new();
    let mut href_order: Vec<&str> = Vec::new();
    for hrefs in map.values() {
        for &h in hrefs {
            if !shared_hrefs.tier_href_to_sm.contains_key(h) {
                let entry = href_counts.entry(h).or_insert(0);
                if *entry == 0 {
                    href_order.push(h);
                }
                *entry += 1;
            }
        }
    }
    // Deduplicate repeated hrefs via direct local `const _hN="...";` references
    // (zero runtime Object.entries/fromEntries reconstruction allocations) only
    // when strictly smaller than repeating the literal.
    let mut local_const_hrefs: Vec<&str> = Vec::new();
    let mut local_const_idx: HashMap<&str, usize> = HashMap::new();
    for &h in &href_order {
        let count = href_counts[h];
        // `const _h0="...";` (or `,_hN="..."`) + `count` references of `_hN` (3–4 B).
        if count >= 2 && (count - 1) * (h.len() + 2) > 13 + 3 * count {
            let idx = local_const_hrefs.len();
            local_const_hrefs.push(h);
            local_const_idx.insert(h, idx);
        }
    }
    let mut sm_ids: BTreeSet<usize> = BTreeSet::new();
    let mut cf_ids: BTreeSet<usize> = BTreeSet::new();
    let mut body = String::with_capacity(256 + map.len() * 48);
    if !local_const_hrefs.is_empty() {
        body.push_str("const ");
        for (i, &h) in local_const_hrefs.iter().enumerate() {
            if i > 0 {
                body.push(',');
            }
            let _ = write!(body, "_h{i}=");
            push_js_string(&mut body, h);
        }
        body.push_str(";\n");
    }
    body.push_str("export const componentAssetStyles={");
    for (i, (root, hrefs)) in map.iter().enumerate() {
        if i > 0 {
            body.push(',');
        }
        push_js_string(&mut body, root);
        body.push_str(":[");
        for (j, &href) in hrefs.iter().enumerate() {
            if j > 0 {
                body.push(',');
            }
            if let Some(&idx) = local_const_idx.get(href) {
                let _ = write!(body, "_h{idx}");
            } else {
                shared_hrefs.emit_href_expr(&mut body, href, &mut sm_ids, &mut cf_ids);
            }
        }
        body.push(']');
    }
    body.push_str("};\n");
    body.push_str("export function preloadComponentAssetStyles(root,priority){const h=componentAssetStyles[root];return h&&typeof window<\"u\"?window.__webuiPreloadStyles?.(h,priority):void 0;}\n");
    let mut out = String::with_capacity(body.len() + 192);
    out.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    out.push_str(
        "// Stylesheet preload closures for programmatically imported AOT components.\n\n",
    );
    let empty_standalone: BTreeMap<&str, usize> = BTreeMap::new();
    styles::emit_multi_style_imports(
        &mut out,
        &styles::MultiStyleImportSpec {
            include_build_id: false,
            needs_css_strategy: false,
            in_subdir: false,
            standalone_ids: &empty_standalone,
            shared_link_ids: &sm_ids,
            shared_cf_ids: &cf_ids,
        },
        style_units,
    );
    out.push_str(&body);
    files.push(JsClientFile {
        path: "aot/component-assets.client.mjs".to_owned(),
        content: out,
    });
    files.push(JsClientFile {
        path: "aot/component-assets.client.d.mts".to_owned(),
        content: "// Generated by WebUI AOT Client JS backend. Do not edit.\n\n/** Ordered stylesheet href closures keyed by component-asset root tag. */\nexport const componentAssetStyles: Readonly<Record<string, readonly string[]>>;\n\n/** Start stylesheet preloads for a component-asset root before dynamic `import()`. */\nexport function preloadComponentAssetStyles(root: string, priority?: RequestPriority): Promise<void> | undefined;\n".to_owned(),
    });
}

fn emit_component_declaration(runtime_spec: &str, has_i18n: bool) -> String {
    let mut out = String::with_capacity(if has_i18n { 540 } else { 420 });
    out.push_str(
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nimport type {\n  AotComponentSpec,\n  ComponentStyles,\n} from ",
    );
    push_js_string(&mut out, runtime_spec);
    out.push_str(
        ";\n\n/** Custom element tag name for this compiled component. */\nexport const tag: string;\n\n/** Compiled monomorphic AOT descriptor for this component. */\nexport const template: AotComponentSpec;\n\n/** Stylesheet catalog covering only this component's closure (or `undefined`). */\nexport const componentStyles: ComponentStyles | undefined;\n",
    );
    if has_i18n {
        out.push_str(
            "\n/** Content-addressed i18n scope IDs required before registering this component. */\nexport const i18nScopes: readonly string[];\n",
        );
    }
    out.push_str(
        "\n/** Idempotently register this component and its stylesheet closure with the AOT runtime. */\nexport function register(): void;\n",
    );
    out
}

const fn emit_entry_declaration(has_i18n: bool) -> &'static str {
    if has_i18n {
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\n/** Content-addressed build identity of the compiled protocol. */\nexport const buildId: string;\n\n/** Content-addressed i18n scope IDs required before calling `registerAotClient()`. */\nexport const i18nScopes: readonly string[];\n\n/** Register only the startup/entry-reachable AOT components and their styles. */\nexport function registerAotClient(): void;\n"
    } else {
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\n/** Content-addressed build identity of the compiled protocol. */\nexport const buildId: string;\n\n/** Register only the startup/entry-reachable AOT components and their styles. */\nexport function registerAotClient(): void;\n"
    }
}
