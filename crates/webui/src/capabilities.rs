// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time derivation and bundle verification of opt-in browser runtime
//! capabilities (`startRuntime(...)` and `startStreaming(...)`).
//!
//! Derives the exact stylesheet strategy, dormant static-host requirement, and
//! progressive streaming sub-capabilities needed by a compiled [`WebUIProtocol`]
//! so build hosts and bundlers can fail fast when a client entry omits a
//! required capability.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use webui_protocol::{
    web_ui_fragment::Fragment, ComponentData, CssStrategy, WebUIFragmentRoute, WebUIProtocol,
};

/// Component stylesheet runtime strategy required by a compiled protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequiredStyleCapability {
    /// Shadow DOM and/or Light DOM `<link>` stylesheet runtime (`linkStyles`).
    Link,
    /// Light DOM-only `<link>` stylesheet runtime (`lightLinkStyles`).
    LightLink,
    /// Inline `<style>` stylesheet runtime (`inlineStyles`).
    Style,
    /// Constructable CSS module stylesheet runtime (`moduleStyles`).
    Module,
}

impl RequiredStyleCapability {
    /// Canonical kebab-case string representation matching the JS/JSON wire name.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::LightLink => "light-link",
            Self::Style => "style",
            Self::Module => "module",
        }
    }
}

/// Exact opt-in browser runtime capabilities required by a compiled protocol.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequiredCapabilities {
    /// Primary required stylesheet runtime strategy for `startRuntime({ styles })`,
    /// or `None` when no client CSS runtime is needed. Mirrors
    /// `style_strategies.first().copied()`.
    pub styles: Option<RequiredStyleCapability>,
    /// All required stylesheet runtime strategies in deterministic order.
    /// Contains multiple entries when per-component stylesheet overrides mix
    /// delivery strategies (for example `.link.css` alongside `.style.css`).
    #[serde(default)]
    pub style_strategies: Vec<RequiredStyleCapability>,
    /// Whether `startRuntime({ staticHosts })` is needed for dynamically
    /// instantiated dormant scriptless custom-element hosts.
    pub static_hosts: bool,
    /// Whether `startStreaming(...)` is needed for progressive streaming
    /// hydration.
    pub streaming: bool,
    /// Whether `startStreaming({ spans: streamingSpans })` is needed for
    /// component-owned `<boundary>` spans.
    pub streaming_spans: bool,
    /// Whether `startStreaming({ styles: streamingStyles })` is needed for
    /// inline `<style>` resolution inside streamed boundaries.
    pub streaming_styles: bool,
    /// Whether `startStreaming({ staticHosts: streamingStaticHosts(...) })` is
    /// needed for dormant scriptless hosts inside streamed boundaries.
    pub streaming_static_hosts: bool,
}

#[derive(Default)]
struct StreamingCapabilities {
    streaming: bool,
    streaming_spans: bool,
    streaming_styles: bool,
    streaming_static_hosts: bool,
}

#[derive(Default)]
struct RetainedCapabilityFlags {
    has_runtime: bool,
    has_element: bool,
    has_markers: bool,
    has_link_styles: bool,
    has_light_link_styles: bool,
    has_inline_styles: bool,
    has_module_styles: bool,
    has_static_hosts: bool,
    has_streaming_runtime: bool,
    has_streaming_spans: bool,
    has_streaming_styles: bool,
    has_streaming_static_hosts_module: bool,
}

/// Derive the exact opt-in browser runtime capabilities required by `protocol`.
///
/// Strictly iterative (explicit worklists, zero recursion, zero regex).
#[must_use]
pub fn derive_required_capabilities(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    keep_client_templates: bool,
) -> RequiredCapabilities {
    derive_required_capabilities_with_client_owned(
        protocol,
        template_jsons,
        keep_client_templates,
        &[],
    )
}

pub(crate) fn derive_required_capabilities_with_client_owned(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    keep_client_templates: bool,
    client_owned: &[String],
) -> RequiredCapabilities {
    let style_strategies =
        derive_style_capabilities(protocol, template_jsons, keep_client_templates);
    let styles = style_strategies.first().copied();
    let static_hosts = derive_static_hosts_inner(
        protocol,
        template_jsons,
        keep_client_templates,
        true,
        client_owned,
    );
    let streaming = derive_streaming_capabilities(protocol);

    RequiredCapabilities {
        styles,
        style_strategies,
        static_hosts,
        streaming: streaming.streaming,
        streaming_spans: streaming.streaming_spans,
        streaming_styles: streaming.streaming_styles,
        streaming_static_hosts: streaming.streaming_static_hosts,
    }
}

/// Whether dormant static hosts are instantiated outside `<route>` containers.
///
/// Used by managed MPA builds whose client bundle does not include a
/// client-side router.
pub(crate) fn has_non_route_static_hosts(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    keep_client_templates: bool,
) -> bool {
    derive_static_hosts_inner(protocol, template_jsons, keep_client_templates, false, &[])
}

/// Verify that a set of retained client module paths retains the SSR hydration
/// engine (`element/markers.js`) whenever `required_features` requires
/// [`crate::FEATURE_HYDRATE`] and `element.js` is bundled.
#[must_use]
pub fn verify_retained_runtime_features<'a, I>(
    required_features: u32,
    retained_modules: I,
) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut missing = Vec::new();
    if (required_features & crate::runtime_features::FEATURE_HYDRATE) != 0 {
        let flags = scan_retained_modules(retained_modules);
        if flags.has_element && !flags.has_markers {
            missing.push(
                "Missing SSR hydration engine: __WEBUI_FEATURES__ disabled FEATURE_HYDRATE, but this protocol renders SSR components. Pass createRuntimeDefines(prepared) (or { hydrate: true }) to your bundler."
                    .to_string(),
            );
        }
    }
    missing
}

/// Verify that a set of retained client module paths (after bundler
/// tree-shaking) provides every capability required by `required`.
///
/// Returns actionable, human-readable error messages naming the exact import
/// and `startRuntime(...)` / `startStreaming(...)` option for each missing
/// capability.
#[must_use]
pub fn verify_retained_client_modules<'a, I>(
    required: &RequiredCapabilities,
    retained_modules: I,
) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let flags = scan_retained_modules(retained_modules);
    let mut missing = Vec::new();
    if flags.has_runtime {
        check_runtime_capabilities(required, &flags, &mut missing);
    }
    if flags.has_streaming_runtime {
        check_streaming_capabilities(required, &flags, &mut missing);
    }
    missing
}

fn is_dormant_static_host(component: &ComponentData) -> bool {
    !component.inert_ssr_only && component.is_template_host
}

fn contains_link_start_tag(input: &str) -> bool {
    let bytes = input.as_bytes();
    if bytes.len() < 6 {
        return false;
    }
    let mut i = 0;
    while i + 5 < bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1].eq_ignore_ascii_case(&b'l')
            && bytes[i + 2].eq_ignore_ascii_case(&b'i')
            && bytes[i + 3].eq_ignore_ascii_case(&b'n')
            && bytes[i + 4].eq_ignore_ascii_case(&b'k')
        {
            let next = bytes[i + 5];
            if next.is_ascii_whitespace() || next == b'/' || next == b'>' {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[derive(Default)]
struct StyleStrategyNeeds {
    shadow_link: bool,
    light_link: bool,
    style: bool,
    module: bool,
}

impl StyleStrategyNeeds {
    fn record(&mut self, strategy: CssStrategy, is_shadow_host: bool) {
        match strategy {
            CssStrategy::Link => {
                if is_shadow_host {
                    self.shadow_link = true;
                } else {
                    self.light_link = true;
                }
            }
            CssStrategy::Style => self.style = true,
            CssStrategy::Module => self.module = true,
        }
    }

    fn record_module_only(&mut self, strategy: CssStrategy) {
        if strategy == CssStrategy::Module {
            self.module = true;
        }
    }
}

fn record_closure_strategies(
    protocol: &WebUIProtocol,
    key: &str,
    is_shadow_host: bool,
    module_only: bool,
    needs: &mut StyleStrategyNeeds,
) {
    let Some(closure) = protocol.style_closures.get(key) else {
        return;
    };
    for dep_tag in &closure.component_tags {
        let strategy = protocol.component_css_strategy(dep_tag);
        if module_only {
            needs.record_module_only(strategy);
        } else {
            needs.record(strategy, is_shadow_host);
        }
    }
    for &chunk_idx in &closure.style_chunks {
        let strategy = protocol.style_chunks.get(chunk_idx as usize).map_or_else(
            || protocol.css_strategy(),
            |c| protocol.style_chunk_css_strategy(c),
        );
        if module_only {
            needs.record_module_only(strategy);
        } else {
            needs.record(strategy, is_shadow_host);
        }
    }
}

fn derive_style_capabilities(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    keep_client_templates: bool,
) -> Vec<RequiredStyleCapability> {
    let mut needs = StyleStrategyNeeds::default();
    let mut has_non_link_shadow_authored_link = false;
    let mut has_non_link_light_authored_link = false;

    for (tag, comp) in &protocol.components {
        let json = template_jsons.get(tag).map_or("", String::as_str);
        if contains_link_start_tag(json) {
            if protocol.component_css_strategy(tag) == CssStrategy::Link {
                needs.shadow_link = true;
            } else if comp.uses_shadow_dom {
                has_non_link_shadow_authored_link = true;
            } else {
                has_non_link_light_authored_link = true;
            }
        }
        let has_own_styles = !comp.css.is_empty() || !comp.css_href.is_empty();
        if comp.uses_shadow_dom {
            record_closure_strategies(protocol, tag, true, false, &mut needs);
            if has_own_styles {
                needs.record(protocol.component_css_strategy(tag), true);
            }
        } else {
            let client_light = !comp.ssr_only_html || keep_client_templates;
            let module_only = !client_light;
            record_closure_strategies(protocol, tag, false, module_only, &mut needs);
            if has_own_styles {
                let strategy = protocol.component_css_strategy(tag);
                if module_only {
                    needs.record_module_only(strategy);
                } else {
                    needs.record(strategy, false);
                }
            }
        }
    }

    if !protocol.client_fragments.is_empty() {
        let shadow_owners = shadow_tree_components(protocol);
        for (id, fragment) in &protocol.client_fragments {
            let is_shadow = shadow_owners.contains(fragment.owner.as_str());
            record_closure_strategies(protocol, id, is_shadow, false, &mut needs);
        }
    }
    for preload in &protocol.component_asset_style_preloads {
        let is_shadow = !protocol
            .components
            .get(&preload.root)
            .is_some_and(|c| !c.uses_shadow_dom);
        needs.record(CssStrategy::Link, is_shadow);
    }

    // Authored `<link rel="stylesheet">` elements require a component style
    // runtime to be installed at all, and Shadow templates with authored links
    // cannot run with `lightLinkStyles` alone (`installedStyleCaps === 1`).
    let has_any = needs.shadow_link || needs.light_link || needs.style || needs.module;
    if !has_any && (has_non_link_light_authored_link || has_non_link_shadow_authored_link) {
        needs.record(protocol.css_strategy(), true);
    } else if has_non_link_shadow_authored_link
        && needs.light_link
        && !needs.shadow_link
        && !needs.style
        && !needs.module
    {
        needs.shadow_link = true;
    }

    let mut strategies = Vec::with_capacity(3);
    let link_cap = if needs.shadow_link {
        Some(RequiredStyleCapability::Link)
    } else if needs.light_link {
        Some(RequiredStyleCapability::LightLink)
    } else {
        None
    };
    let ordered_default = match protocol.css_strategy() {
        CssStrategy::Link => [
            link_cap,
            needs.style.then_some(RequiredStyleCapability::Style),
            needs.module.then_some(RequiredStyleCapability::Module),
        ],
        CssStrategy::Style => [
            needs.style.then_some(RequiredStyleCapability::Style),
            link_cap,
            needs.module.then_some(RequiredStyleCapability::Module),
        ],
        CssStrategy::Module => [
            needs.module.then_some(RequiredStyleCapability::Module),
            link_cap,
            needs.style.then_some(RequiredStyleCapability::Style),
        ],
    };
    for cap in ordered_default.into_iter().flatten() {
        strategies.push(cap);
    }
    strategies
}

fn component_uses_style_strategy(protocol: &WebUIProtocol, tag: &str, target: CssStrategy) -> bool {
    if protocol.components.get(tag).is_some_and(|c| {
        (!c.css.is_empty() || !c.css_href.is_empty())
            && protocol.component_css_strategy(tag) == target
    }) {
        return true;
    }
    protocol.style_closures.get(tag).is_some_and(|closure| {
        closure
            .component_tags
            .iter()
            .any(|dep| protocol.component_css_strategy(dep) == target)
            || closure.style_chunks.iter().any(|&chunk_idx| {
                protocol.style_chunks.get(chunk_idx as usize).map_or_else(
                    || protocol.css_strategy(),
                    |c| protocol.style_chunk_css_strategy(c),
                ) == target
            })
    })
}

fn is_dormant_static_host_for(
    protocol: &WebUIProtocol,
    tag: &str,
    client_owned: &[String],
) -> bool {
    !client_owned.iter().any(|owned| owned == tag)
        && protocol
            .components
            .get(tag)
            .is_some_and(is_dormant_static_host)
}

fn derive_static_hosts_inner(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    keep_client_templates: bool,
    include_routes: bool,
    client_owned: &[String],
) -> bool {
    if !protocol
        .components
        .iter()
        .any(|(tag, comp)| is_dormant_static_host(comp) && !client_owned.iter().any(|o| o == tag))
    {
        return false;
    }
    if keep_client_templates {
        return true;
    }

    let (component_seeds, record_stack) =
        collect_dynamic_static_host_seeds(protocol, template_jsons, include_routes, client_owned);

    if component_seeds
        .iter()
        .any(|tag| is_dormant_static_host_for(protocol, tag, client_owned))
    {
        return true;
    }

    reaches_dormant_static_host(protocol, include_routes, client_owned, record_stack)
}

fn collect_dynamic_static_host_seeds<'a>(
    protocol: &'a WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    include_routes: bool,
    client_owned: &[String],
) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut component_seeds: Vec<&'a str> = Vec::new();
    let mut record_stack: Vec<&'a str> = Vec::new();
    for (owner_id, list) in &protocol.fragments {
        let owner_has_prop_bindings = template_jsons
            .get(owner_id)
            .is_some_and(|json| json.contains(r#""p":["#));
        let mut open_tag_has_dynamic_attr = false;
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => {
                    if raw.value.contains('<') {
                        open_tag_has_dynamic_attr = false;
                    }
                }
                Some(Fragment::Attribute(_)) => {
                    open_tag_has_dynamic_attr = true;
                }
                Some(Fragment::Component(comp)) => {
                    if (open_tag_has_dynamic_attr || owner_has_prop_bindings)
                        && is_dormant_static_host_for(protocol, &comp.fragment_id, client_owned)
                    {
                        component_seeds.push(&comp.fragment_id);
                    }
                    open_tag_has_dynamic_attr = false;
                }
                Some(Fragment::ForLoop(fl)) => {
                    open_tag_has_dynamic_attr = false;
                    record_stack.push(&fl.fragment_id);
                }
                Some(Fragment::IfCond(ic)) => {
                    open_tag_has_dynamic_attr = false;
                    record_stack.push(&ic.fragment_id);
                }
                Some(Fragment::Route(route)) if include_routes => {
                    open_tag_has_dynamic_attr = false;
                    collect_route_targets(route, &mut component_seeds, &mut record_stack);
                }
                _ => {
                    open_tag_has_dynamic_attr = false;
                }
            }
        }
    }
    for fragment in protocol.client_fragments.values() {
        for dep in &fragment.dependencies {
            component_seeds.push(dep.as_str());
            record_stack.push(dep.as_str());
        }
    }
    (component_seeds, record_stack)
}

fn reaches_dormant_static_host<'a>(
    protocol: &'a WebUIProtocol,
    include_routes: bool,
    client_owned: &[String],
    mut record_stack: Vec<&'a str>,
) -> bool {
    let mut visited: HashSet<&'a str> = HashSet::new();

    while let Some(record_id) = record_stack.pop() {
        if !visited.insert(record_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(record_id) else {
            continue;
        };
        if visit_dynamic_fragment_list(
            protocol,
            list,
            include_routes,
            client_owned,
            &mut record_stack,
        ) {
            return true;
        }
    }
    false
}

fn visit_dynamic_fragment_list<'a>(
    protocol: &'a WebUIProtocol,
    list: &'a webui_protocol::FragmentList,
    include_routes: bool,
    client_owned: &[String],
    record_stack: &mut Vec<&'a str>,
) -> bool {
    let mut route_components: Vec<&'a str> = Vec::new();
    for frag in &list.fragments {
        match frag.fragment.as_ref() {
            Some(Fragment::Component(comp)) => {
                if is_dormant_static_host_for(protocol, &comp.fragment_id, client_owned) {
                    return true;
                }
                record_stack.push(&comp.fragment_id);
            }
            Some(Fragment::ForLoop(fl)) => record_stack.push(&fl.fragment_id),
            Some(Fragment::IfCond(ic)) => record_stack.push(&ic.fragment_id),
            Some(Fragment::Route(route)) if include_routes => {
                route_components.clear();
                collect_route_targets(route, &mut route_components, record_stack);
                if route_components
                    .iter()
                    .any(|tag| is_dormant_static_host_for(protocol, tag, client_owned))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn collect_route_targets<'a>(
    root: &'a WebUIFragmentRoute,
    components: &mut Vec<&'a str>,
    records: &mut Vec<&'a str>,
) {
    let mut stack = vec![root];
    while let Some(route) = stack.pop() {
        if !route.fragment_id.is_empty() {
            components.push(&route.fragment_id);
            records.push(&route.fragment_id);
        }
        if !route.content_fragment_id.is_empty() {
            records.push(&route.content_fragment_id);
        }
        if !route.pending_component.is_empty() {
            components.push(&route.pending_component);
            records.push(&route.pending_component);
        }
        if !route.error_component.is_empty() {
            components.push(&route.error_component);
            records.push(&route.error_component);
        }
        for child in &route.children {
            stack.push(child);
        }
    }
}

fn derive_streaming_capabilities(protocol: &WebUIProtocol) -> StreamingCapabilities {
    let has_any_boundary = protocol.fragments.values().any(|list| {
        list.fragments
            .iter()
            .any(|frag| matches!(frag.fragment.as_ref(), Some(Fragment::Boundary(_))))
    });
    let has_client_components = protocol.components.values().any(|c| !c.inert_ssr_only);
    let streaming = has_any_boundary && has_client_components;
    if !streaming {
        return StreamingCapabilities::default();
    }

    let streaming_spans = has_component_owned_boundary(protocol);
    let reached_components = collect_boundary_reached_components(protocol);
    let streaming_static_hosts = reached_components.iter().any(|tag| {
        protocol
            .components
            .get(*tag)
            .is_some_and(is_dormant_static_host)
    });
    let streaming_styles = reached_components
        .iter()
        .any(|tag| component_uses_style_strategy(protocol, tag, CssStrategy::Style));

    StreamingCapabilities {
        streaming,
        streaming_spans,
        streaming_styles,
        streaming_static_hosts,
    }
}

fn has_component_owned_boundary(protocol: &WebUIProtocol) -> bool {
    let mut stack: Vec<&str> = protocol.components.keys().map(String::as_str).collect();
    let mut visited: HashSet<&str> = HashSet::new();

    while let Some(record_id) = stack.pop() {
        if !visited.insert(record_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(record_id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Boundary(_)) => return true,
                Some(Fragment::ForLoop(fl)) => stack.push(&fl.fragment_id),
                Some(Fragment::IfCond(ic)) => stack.push(&ic.fragment_id),
                _ => {}
            }
        }
    }
    false
}

fn collect_boundary_reached_components(protocol: &WebUIProtocol) -> HashSet<&str> {
    let mut reached_components: HashSet<&str> = HashSet::new();
    let mut record_stack: Vec<&str> = Vec::new();

    for list in protocol.fragments.values() {
        collect_list_boundary_seeds(list, &mut reached_components, &mut record_stack);
    }

    expand_boundary_records(protocol, record_stack, &mut reached_components);
    reached_components
}

fn collect_list_boundary_seeds<'a>(
    list: &'a webui_protocol::FragmentList,
    reached_components: &mut HashSet<&'a str>,
    record_stack: &mut Vec<&'a str>,
) {
    let mut boundary_depth = 0_usize;
    let mut route_components: Vec<&'a str> = Vec::new();

    for frag in &list.fragments {
        match frag.fragment.as_ref() {
            Some(Fragment::Boundary(boundary)) => {
                boundary_depth += 1;
                if !boundary.fallback_fragment_id.is_empty() {
                    record_stack.push(&boundary.fallback_fragment_id);
                }
            }
            Some(Fragment::BoundaryEnd(_)) => {
                boundary_depth = boundary_depth.saturating_sub(1);
            }
            Some(Fragment::Component(comp)) if boundary_depth > 0 => {
                if reached_components.insert(&comp.fragment_id) {
                    record_stack.push(&comp.fragment_id);
                }
            }
            Some(Fragment::ForLoop(fl)) if boundary_depth > 0 => {
                record_stack.push(&fl.fragment_id);
            }
            Some(Fragment::IfCond(ic)) if boundary_depth > 0 => {
                record_stack.push(&ic.fragment_id);
            }
            Some(Fragment::Route(route)) if boundary_depth > 0 => {
                route_components.clear();
                collect_route_targets(route, &mut route_components, record_stack);
                reached_components.extend(route_components.iter().copied());
            }
            _ => {}
        }
    }
}

fn shadow_tree_components(protocol: &WebUIProtocol) -> HashSet<&str> {
    let mut reachable: HashSet<&str> = HashSet::new();
    let mut record_stack: Vec<&str> = Vec::new();
    for (tag, comp) in &protocol.components {
        if comp.uses_shadow_dom {
            reachable.insert(tag.as_str());
            record_stack.push(tag.as_str());
        }
    }
    if reachable.is_empty() {
        return reachable;
    }

    let mut visited_records: HashSet<&str> = HashSet::new();
    let mut visited_lazy: HashSet<&str> = HashSet::new();
    loop {
        while let Some(record_id) = record_stack.pop() {
            if !visited_records.insert(record_id) {
                continue;
            }
            if let Some(list) = protocol.fragments.get(record_id) {
                visit_boundary_fragment_list(list, &mut reachable, &mut record_stack);
            }
        }
        let mut added = false;
        for (cf_id, cf) in &protocol.client_fragments {
            if !reachable.contains(cf.owner.as_str()) || !visited_lazy.insert(cf_id.as_str()) {
                continue;
            }
            record_stack.push(cf_id.as_str());
            for dep in &cf.dependencies {
                if reachable.insert(dep.as_str()) {
                    record_stack.push(dep.as_str());
                }
            }
            added = true;
        }
        if !added {
            break;
        }
    }
    reachable
}

fn expand_boundary_records<'a>(
    protocol: &'a WebUIProtocol,
    mut record_stack: Vec<&'a str>,
    reached_components: &mut HashSet<&'a str>,
) {
    let mut visited: HashSet<&'a str> = HashSet::new();

    while let Some(record_id) = record_stack.pop() {
        if !visited.insert(record_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(record_id) else {
            continue;
        };
        visit_boundary_fragment_list(list, reached_components, &mut record_stack);
    }
}

fn visit_boundary_fragment_list<'a>(
    list: &'a webui_protocol::FragmentList,
    reached_components: &mut HashSet<&'a str>,
    record_stack: &mut Vec<&'a str>,
) {
    let mut route_components: Vec<&'a str> = Vec::new();
    for frag in &list.fragments {
        match frag.fragment.as_ref() {
            Some(Fragment::Component(comp)) => {
                if reached_components.insert(&comp.fragment_id) {
                    record_stack.push(&comp.fragment_id);
                }
            }
            Some(Fragment::ForLoop(fl)) => record_stack.push(&fl.fragment_id),
            Some(Fragment::IfCond(ic)) => record_stack.push(&ic.fragment_id),
            Some(Fragment::Boundary(boundary)) => {
                if !boundary.fallback_fragment_id.is_empty() {
                    record_stack.push(&boundary.fallback_fragment_id);
                }
            }
            Some(Fragment::Route(route)) => {
                route_components.clear();
                collect_route_targets(route, &mut route_components, record_stack);
                reached_components.extend(route_components.iter().copied());
            }
            _ => {}
        }
    }
}

fn scan_retained_modules<'a, I>(retained_modules: I) -> RetainedCapabilityFlags
where
    I: IntoIterator<Item = &'a str>,
{
    let mut flags = RetainedCapabilityFlags::default();

    for raw in retained_modules {
        let normalized: Cow<'a, str> = if raw.contains('\\') {
            Cow::Owned(raw.replace('\\', "/"))
        } else {
            Cow::Borrowed(raw)
        };
        let path = normalized.as_ref();
        record_runtime_module_flags(path, &mut flags);
        record_streaming_module_flags(path, &mut flags);
    }

    flags
}

fn record_runtime_module_flags(path: &str, flags: &mut RetainedCapabilityFlags) {
    if !is_framework_module_path(path) {
        return;
    }
    if matches_runtime_module(path) {
        flags.has_runtime = true;
    }
    if matches_element_module(path) {
        flags.has_element = true;
    }
    if matches_module_marker(path, "element/markers.") {
        flags.has_markers = true;
    }
    if matches_any_marker(
        path,
        &[
            "styles/link.",
            "element/link-only-styles.",
            "element/link-styles.",
        ],
    ) {
        flags.has_link_styles = true;
    }
    if matches_any_marker(path, &["styles/light-link.", "element/light-link-styles."]) {
        flags.has_light_link_styles = true;
    }
    if matches_any_marker(path, &["styles/style.", "element/inline-styles."]) {
        flags.has_inline_styles = true;
    }
    if matches_any_marker(path, &["styles/module.", "element/module-styles."]) {
        flags.has_module_styles = true;
    }
    if !matches_any_marker(
        path,
        &["streaming/static-hosts.", "streaming-template-hosts."],
    ) && matches_any_marker(path, &["static-hosts."])
    {
        flags.has_static_hosts = true;
    }
}

fn record_streaming_module_flags(path: &str, flags: &mut RetainedCapabilityFlags) {
    if !is_framework_module_path(path) {
        return;
    }
    if matches_any_marker(path, &["streaming-runtime.", "streaming-install."]) {
        flags.has_streaming_runtime = true;
    }
    if matches_any_marker(path, &["streaming/spans.", "streaming-spans."]) {
        flags.has_streaming_spans = true;
    }
    if matches_any_marker(path, &["streaming/styles.", "streaming-styles-entry."]) {
        flags.has_streaming_styles = true;
    }
    if matches_any_marker(
        path,
        &["streaming/static-hosts.", "streaming-template-hosts."],
    ) {
        flags.has_streaming_static_hosts_module = true;
    }
}

/// Returns `true` only when a normalized module path resolves inside the
/// `@microsoft/webui-framework` package (npm, workspace, or materialized
/// `.webui/toolchain/<version>/framework/`). App-owned files like
/// `src/lib/runtime.ts` or `src/styles/link.ts` are never matched.
fn is_framework_module_path(path: &str) -> bool {
    if matches_module_marker(path, "@microsoft/webui-framework/")
        || matches_module_marker(path, "webui-framework/")
        || matches_module_marker(path, ".webui/framework/")
    {
        return true;
    }
    if let Some(tc_pos) = find_subslice(path.as_bytes(), b".webui/toolchain/") {
        if (tc_pos == 0 || path.as_bytes()[tc_pos - 1] == b'/')
            && find_subslice(
                &path.as_bytes()[tc_pos + b".webui/toolchain/".len()..],
                b"/framework/",
            )
            .is_some()
        {
            return true;
        }
    }
    false
}

fn matches_any_marker(path: &str, markers: &[&str]) -> bool {
    markers
        .iter()
        .any(|marker| matches_module_marker(path, marker))
}

fn check_runtime_capabilities(
    required: &RequiredCapabilities,
    flags: &RetainedCapabilityFlags,
    missing: &mut Vec<String>,
) {
    let required_styles: &[RequiredStyleCapability] = if !required.style_strategies.is_empty() {
        &required.style_strategies
    } else {
        required.styles.as_slice()
    };
    let mixed_hint = if required_styles.len() > 1 {
        " (pass an array such as startRuntime({ styles: [linkStyles, inlineStyles] }) when mixing per-component CSS strategy overrides)"
    } else {
        ""
    };

    for style_cap in required_styles {
        match style_cap {
            RequiredStyleCapability::Link if !flags.has_link_styles => {
                missing.push(format!(
                    "Missing client stylesheet capability: import {{ linkStyles }} from '@microsoft/webui-framework/styles/link.js' and pass startRuntime({{ styles: linkStyles }}){mixed_hint}."
                ));
            }
            RequiredStyleCapability::LightLink
                if !(flags.has_link_styles || flags.has_light_link_styles) =>
            {
                missing.push(format!(
                    "Missing client stylesheet capability: import {{ lightLinkStyles }} from '@microsoft/webui-framework/styles/light-link.js' (or {{ linkStyles }} from '@microsoft/webui-framework/styles/link.js') and pass startRuntime({{ styles: lightLinkStyles }}){mixed_hint}."
                ));
            }
            RequiredStyleCapability::Style if !flags.has_inline_styles => {
                missing.push(format!(
                    "Missing client stylesheet capability: import {{ inlineStyles }} from '@microsoft/webui-framework/styles/style.js' and pass startRuntime({{ styles: inlineStyles }}){mixed_hint}."
                ));
            }
            RequiredStyleCapability::Module if !flags.has_module_styles => {
                missing.push(format!(
                    "Missing client stylesheet capability: import {{ moduleStyles }} from '@microsoft/webui-framework/styles/module.js' and pass startRuntime({{ styles: moduleStyles }}){mixed_hint}."
                ));
            }
            _ => {}
        }
    }

    if required.static_hosts && !flags.has_static_hosts {
        missing.push(
            "Missing dormant static-host capability: import { staticHosts } from '@microsoft/webui-framework/static-hosts.js' and pass startRuntime({ staticHosts }).".to_string(),
        );
    }
}

fn check_streaming_capabilities(
    required: &RequiredCapabilities,
    flags: &RetainedCapabilityFlags,
    missing: &mut Vec<String>,
) {
    if required.streaming_spans && !flags.has_streaming_spans {
        missing.push(
            "Missing streaming span capability: import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js' and pass startStreaming({ spans: streamingSpans }).".to_string(),
        );
    }
    if required.streaming_styles && !flags.has_streaming_styles {
        missing.push(
            "Missing streaming stylesheet capability: import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js' and pass startStreaming({ styles: streamingStyles }).".to_string(),
        );
    }
    if required.streaming_static_hosts
        && !(flags.has_streaming_static_hosts_module || flags.has_static_hosts)
    {
        missing.push(
            "Missing streaming static-host capability: import { streamingStaticHosts } from '@microsoft/webui-framework/streaming/static-hosts.js' and pass startStreaming({ staticHosts: streamingStaticHosts(...) }) (or pass staticHosts to startRuntime({ staticHosts })).".to_string(),
        );
    }
}

fn matches_runtime_module(path: &str) -> bool {
    const RUNTIME_MODULES: &[&str] = &[
        "runtime.js",
        "runtime.ts",
        "runtime.mjs",
        "runtime.mts",
        "aot-runtime.js",
        "aot-runtime.ts",
        "aot-runtime.mjs",
        "aot-runtime.mts",
    ];
    matches_element_module(path)
        || RUNTIME_MODULES
            .iter()
            .any(|name| matches_exact_module(path, name))
}

fn matches_element_module(path: &str) -> bool {
    const ELEMENT_MODULES: &[&str] = &["element.js", "element.ts", "element.mjs", "element.mts"];
    ELEMENT_MODULES
        .iter()
        .any(|name| matches_exact_module(path, name))
}

fn matches_exact_module(path: &str, name: &str) -> bool {
    let bytes = path.as_bytes();
    let needle = name.as_bytes();
    if bytes.len() < needle.len() {
        return false;
    }
    let mut start = 0;
    while start + needle.len() <= bytes.len() {
        let Some(rel) = find_subslice(&bytes[start..], needle) else {
            return false;
        };
        let pos = start + rel;
        let end = pos + needle.len();
        let before_ok = pos == 0 || bytes[pos - 1] == b'/';
        let after_ok = end == bytes.len() || bytes[end] == b'?' || bytes[end] == b'#';
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn matches_module_marker(path: &str, marker: &str) -> bool {
    let bytes = path.as_bytes();
    let needle = marker.as_bytes();
    if bytes.len() < needle.len() {
        return false;
    }
    let mut start = 0;
    while start + needle.len() <= bytes.len() {
        let Some(rel) = find_subslice(&bytes[start..], needle) else {
            return false;
        };
        let pos = start + rel;
        if pos == 0 || bytes[pos - 1] == b'/' {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        let rel = memchr::memchr(first, &haystack[offset..])?;
        let pos = offset + rel;
        if pos + needle.len() > haystack.len() {
            return None;
        }
        if &haystack[pos..pos + needle.len()] == needle {
            return Some(pos);
        }
        offset = pos + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{
        ComponentStyleClosure, FragmentList, WebUIFragment, WebUIFragmentBoundary,
        WebUIFragmentComponent, WebUIFragmentFor, WebUIFragmentIf, WebUIFragmentRaw,
    };

    fn comp_frag(tag: &str) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::Component(WebUIFragmentComponent {
                fragment_id: tag.to_string(),
                streaming_style_source: false,
            })),
        }
    }

    fn boundary_start(declaration_id: u32, owner: &str, name: &str) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::Boundary(Box::new(WebUIFragmentBoundary {
                declaration_id,
                owner_fragment_id: owner.to_string(),
                name: name.to_string(),
                key: None,
                may_repeat: false,
                fallback_fragment_id: String::new(),
                deferrable: owner == "index.html",
            }))),
        }
    }

    fn boundary_end(declaration_id: u32) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::BoundaryEnd(declaration_id)),
        }
    }

    #[test]
    fn light_dom_ssr_only_link_and_style_require_no_client_css_runtime() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        protocol.components.insert(
            "ssr-banner".to_string(),
            ComponentData {
                css_href: "/ssr-banner.css".to_string(),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        protocol.style_closures.insert(
            "ssr-banner".to_string(),
            ComponentStyleClosure {
                component_tags: vec!["ssr-banner".to_string()],
                style_chunks: Vec::new(),
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert_eq!(caps.styles, None);

        // Opting into keep_client_templates requires light-link styles.
        let kept = derive_required_capabilities(&protocol, &HashMap::new(), true);
        assert_eq!(kept.styles, Some(RequiredStyleCapability::LightLink));

        // Same Light DOM SSR-only component under --css style also needs 0 B CSS runtime.
        protocol.css_strategy = CssStrategy::Style as i32;
        protocol.components.insert(
            "ssr-banner".to_string(),
            ComponentData {
                css: "header { color: red; }".to_string(),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(&protocol, &HashMap::new(), false).styles,
            None
        );
    }

    #[test]
    fn light_dom_client_instantiable_link_requires_light_link_capability() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        protocol.components.insert(
            "list-row".to_string(),
            ComponentData {
                css_href: "/list-row.css".to_string(),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: false,
                ..Default::default()
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert_eq!(caps.styles, Some(RequiredStyleCapability::LightLink));
        assert_eq!(RequiredStyleCapability::LightLink.as_str(), "light-link");
    }

    #[test]
    fn shadow_dom_link_or_authored_template_link_requires_full_link_capability() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        protocol.components.insert(
            "shadow-card".to_string(),
            ComponentData {
                css_href: "/shadow-card.css".to_string(),
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert_eq!(caps.styles, Some(RequiredStyleCapability::Link));
        assert_eq!(RequiredStyleCapability::Link.as_str(), "link");

        // Authored <link> in Light DOM component template also requires full Link capability.
        let mut authored_link = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        authored_link.components.insert(
            "external-theme".to_string(),
            ComponentData {
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(
                &authored_link,
                &HashMap::from([(
                    "external-theme".to_string(),
                    r#"{"v":8,"h":"<LINK rel=\"stylesheet\" href=\"/a.css\">"}"#.to_string()
                )]),
                false
            )
            .styles,
            Some(RequiredStyleCapability::Link)
        );
    }

    #[test]
    fn style_and_module_css_strategies_derive_exact_capabilities() {
        let mut style_proto = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        style_proto.components.insert(
            "styled-box".to_string(),
            ComponentData {
                css: ".box { padding: 8px; }".to_string(),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: false,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(&style_proto, &HashMap::new(), false).styles,
            Some(RequiredStyleCapability::Style)
        );
        assert_eq!(RequiredStyleCapability::Style.as_str(), "style");

        let mut module_proto = WebUIProtocol {
            css_strategy: CssStrategy::Module as i32,
            ..Default::default()
        };
        module_proto.components.insert(
            "mod-box".to_string(),
            ComponentData {
                css: ":host { display: block; }".to_string(),
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(&module_proto, &HashMap::new(), false).styles,
            Some(RequiredStyleCapability::Module)
        );
        assert_eq!(RequiredStyleCapability::Module.as_str(), "module");
    }

    #[test]
    fn static_hosts_distinguishes_top_level_for_owner_from_dynamic_host_instantiation() {
        // Top-level static scriptless component owning an internal <for> with plain HTML rows.
        let mut top_level_only = WebUIProtocol::default();
        top_level_only.fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![comp_frag("site-sidebar")],
                },
            ),
            (
                "site-sidebar".to_string(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "item".to_string(),
                            collection: "items".to_string(),
                            fragment_id: "for-0".to_string(),
                            virtual_config: None,
                        }))),
                    }],
                },
            ),
            (
                "for-0".to_string(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Raw(WebUIFragmentRaw {
                            value: "<li>Row</li>".to_string(),
                        })),
                    }],
                },
            ),
        ]);
        top_level_only.components.insert(
            "site-sidebar".to_string(),
            ComponentData {
                is_template_host: true,
                has_client_template: true,
                inert_ssr_only: false,
                ..Default::default()
            },
        );
        assert!(
            !derive_required_capabilities(&top_level_only, &HashMap::new(), false).static_hosts
        );
        assert!(derive_required_capabilities(&top_level_only, &HashMap::new(), true).static_hosts);

        // Scriptless component inside <if> requires staticHosts.
        let mut inside_if = WebUIProtocol::default();
        inside_if.fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::IfCond(Box::new(WebUIFragmentIf {
                            condition: None,
                            fragment_id: "if-0".to_string(),
                            lazy: false,
                        }))),
                    }],
                },
            ),
            (
                "if-0".to_string(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![comp_frag("alert-badge")],
                },
            ),
            ("alert-badge".to_string(), FragmentList::default()),
        ]);
        inside_if.components.insert(
            "alert-badge".to_string(),
            ComponentData {
                is_template_host: true,
                has_client_template: true,
                inert_ssr_only: false,
                ..Default::default()
            },
        );
        assert!(derive_required_capabilities(&inside_if, &HashMap::new(), false).static_hosts);
        assert!(has_non_route_static_hosts(
            &inside_if,
            &HashMap::new(),
            false
        ));

        // Scriptless component inside <route> requires staticHosts (and is route-only).
        let mut inside_route = WebUIProtocol::default();
        inside_route.fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUIFragmentRoute {
                            path: "/about".to_string(),
                            fragment_id: "about-page".to_string(),
                            exact: true,
                            ..Default::default()
                        }))),
                    }],
                },
            ),
            ("about-page".to_string(), FragmentList::default()),
        ]);
        inside_route.components.insert(
            "about-page".to_string(),
            ComponentData {
                is_template_host: true,
                has_client_template: true,
                inert_ssr_only: false,
                ..Default::default()
            },
        );
        assert!(derive_required_capabilities(&inside_route, &HashMap::new(), false).static_hosts);
        assert!(!has_non_route_static_hosts(
            &inside_route,
            &HashMap::new(),
            false
        ));

        // Parent dynamically binding an attribute (`?playing`) onto a dormant static-host child
        // requires `staticHosts` so `_sa`/`_sb` pending-parent-attr work unblocks `$whenRendered()`.
        let mut parent_attr = WebUIProtocol::default();
        parent_attr.fragments = HashMap::from([
            (
                "app-shell".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::Raw(WebUIFragmentRaw {
                                value: "<qr-animation".to_string(),
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Attribute(Box::new(
                                webui_protocol::WebUIFragmentAttribute {
                                    name: "playing".to_string(),
                                    ..Default::default()
                                },
                            ))),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Raw(WebUIFragmentRaw {
                                value: ">".to_string(),
                            })),
                        },
                        comp_frag("qr-animation"),
                    ],
                    ..Default::default()
                },
            ),
            ("qr-animation".to_string(), FragmentList::default()),
        ]);
        parent_attr.components.insert(
            "app-shell".to_string(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        parent_attr.components.insert(
            "qr-animation".to_string(),
            ComponentData {
                is_template_host: true,
                has_client_template: true,
                inert_ssr_only: false,
                ..Default::default()
            },
        );
        assert!(derive_required_capabilities(&parent_attr, &HashMap::new(), false).static_hosts);
        assert!(has_non_route_static_hosts(
            &parent_attr,
            &HashMap::new(),
            false
        ));
    }

    #[test]
    fn streaming_capabilities_distinguish_entry_only_link_from_component_style_static_host() {
        // Case 1: Entry-only <boundary> with external <link> + scripted component.
        let mut entry_only = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        entry_only.fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    contains_boundary: true,
                    fragments: vec![
                        boundary_start(0, "index.html", "hero"),
                        comp_frag("hero-widget"),
                        boundary_end(0),
                    ],
                },
            ),
            ("hero-widget".to_string(), FragmentList::default()),
        ]);
        entry_only.components.insert(
            "hero-widget".to_string(),
            ComponentData {
                css_href: "/hero-widget.css".to_string(),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: true,
                inert_ssr_only: false,
                ..Default::default()
            },
        );
        let entry_caps = derive_required_capabilities(&entry_only, &HashMap::new(), false);
        assert!(entry_caps.streaming);
        assert!(!entry_caps.streaming_spans);
        assert!(!entry_caps.streaming_styles);
        assert!(!entry_caps.streaming_static_hosts);

        // Case 2: Component-owned <boundary> + --css style + scriptless static host.
        let mut full_streaming = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        full_streaming.fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    contains_boundary: true,
                    fragments: vec![comp_frag("page-shell")],
                },
            ),
            (
                "page-shell".to_string(),
                FragmentList {
                    contains_boundary: true,
                    fragments: vec![
                        boundary_start(0, "page-shell", "details"),
                        comp_frag("detail-panel"),
                        boundary_end(0),
                    ],
                },
            ),
            ("detail-panel".to_string(), FragmentList::default()),
        ]);
        full_streaming.components.insert(
            "page-shell".to_string(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        full_streaming.components.insert(
            "detail-panel".to_string(),
            ComponentData {
                css: ".panel { display: grid; }".to_string(),
                is_template_host: true,
                has_client_template: true,
                ..Default::default()
            },
        );
        let full_caps = derive_required_capabilities(&full_streaming, &HashMap::new(), false);
        assert!(full_caps.streaming);
        assert!(full_caps.streaming_spans);
        assert!(full_caps.streaming_styles);
        assert!(full_caps.streaming_static_hosts);
    }

    #[test]
    fn verify_retained_runtime_features_validates_hydration_retention() {
        let needs_hydrate = crate::runtime_features::FEATURE_HYDRATE;
        let client_only = crate::runtime_features::FEATURE_CLIENT_MOUNT;

        // Disabled hydration requirement never reports missing hydration.
        assert!(verify_retained_runtime_features(
            client_only,
            ["node_modules/@microsoft/webui-framework/dist/element.js"],
        )
        .is_empty());

        // App-owned lookalike filenames must not trigger or satisfy framework checks.
        assert!(verify_retained_runtime_features(
            needs_hydrate,
            ["src/element.ts", "src/element/markers.ts"],
        )
        .is_empty());

        // Missing element/markers.js alongside framework element.js fails,
        // even when an app-owned src/element/markers.ts is present.
        let missing = verify_retained_runtime_features(
            needs_hydrate,
            [
                "node_modules/@microsoft/webui-framework/dist/element.js",
                "src/element/markers.ts",
            ],
        );
        assert_eq!(missing.len(), 1);
        assert!(missing[0].contains("FEATURE_HYDRATE"));

        // Windows backslash paths and materialized toolchain paths pass when markers are retained.
        assert!(verify_retained_runtime_features(
            needs_hydrate,
            [
                ".webui\\toolchain\\3.6.2\\framework\\dist\\element.js",
                ".webui\\toolchain\\3.6.2\\framework\\dist\\element\\markers.js",
            ],
        )
        .is_empty());

        // Bare startRuntime() barrel without element.js reports no hydration error.
        assert!(verify_retained_runtime_features(
            needs_hydrate,
            ["node_modules/@microsoft/webui-framework/dist/runtime.js"],
        )
        .is_empty());
    }

    #[test]
    fn verify_retained_client_modules_catches_missing_and_underpowered_capabilities() {
        let shadow_link_req = RequiredCapabilities {
            styles: Some(RequiredStyleCapability::Link),
            style_strategies: vec![RequiredStyleCapability::Link],
            static_hosts: true,
            streaming: true,
            streaming_spans: true,
            streaming_styles: true,
            streaming_static_hosts: true,
        };

        // Bundle without WebUI runtime or streaming runtime produces no errors,
        // even when app-owned files share basenames/suffixes like runtime.ts or styles/link.ts.
        assert!(verify_retained_client_modules(
            &shadow_link_req,
            ["app/main.ts", "src/lib/runtime.ts", "src/styles/link.ts"]
        )
        .is_empty());

        // lightLinkStyles must FAIL when full Shadow DOM Link capability is required,
        // and an app-owned src/styles/link.ts must NOT satisfy the framework linkStyles requirement.
        let underpowered = verify_retained_client_modules(
            &shadow_link_req,
            [
                "node_modules/@microsoft/webui-framework/dist/runtime.js",
                "node_modules/@microsoft/webui-framework/dist/styles/light-link.js",
                "node_modules/@microsoft/webui-framework/dist/element/light-link-styles.js",
                "src/styles/link.ts",
                "src/static-hosts.ts",
            ],
        );
        assert_eq!(underpowered.len(), 2);
        assert!(underpowered.iter().any(|m| m.contains("linkStyles")));
        assert!(underpowered.iter().any(|m| m.contains("staticHosts")));

        // Bare startStreaming() misses spans, styles, and staticHosts.
        let bare_streaming = verify_retained_client_modules(
            &shadow_link_req,
            [".webui\\toolchain\\0.14.0\\framework\\dist\\streaming-runtime.js"],
        );
        assert_eq!(bare_streaming.len(), 3);
        assert!(bare_streaming.iter().any(|m| m.contains("streamingSpans")));
        assert!(bare_streaming.iter().any(|m| m.contains("streamingStyles")));
        assert!(bare_streaming
            .iter()
            .any(|m| m.contains("streamingStaticHosts")));

        // Unified static-host verification for element.js / aot-runtime.js + static-hosts.js.
        let static_req = RequiredCapabilities {
            static_hosts: true,
            ..Default::default()
        };
        let missing_static = verify_retained_client_modules(
            &static_req,
            ["node_modules/@microsoft/webui-framework/dist/element.js"],
        );
        assert_eq!(missing_static.len(), 1);
        assert!(missing_static[0].contains("@microsoft/webui-framework/static-hosts.js"));

        let missing_aot_runtime_static = verify_retained_client_modules(
            &static_req,
            ["node_modules/@microsoft/webui-framework/dist/aot-runtime.js"],
        );
        assert_eq!(missing_aot_runtime_static.len(), 1);
        assert!(
            missing_aot_runtime_static[0].contains("@microsoft/webui-framework/static-hosts.js")
        );

        let static_ok = verify_retained_client_modules(
            &static_req,
            [
                "node_modules/@microsoft/webui-framework/dist/element.js",
                "node_modules/@microsoft/webui-framework/dist/static-hosts.js",
            ],
        );
        assert!(static_ok.is_empty());

        // Full runtime + streaming modules pass cleanly.
        let complete = verify_retained_client_modules(
            &shadow_link_req,
            [
                ".webui/toolchain/0.14.0/framework/dist/runtime.js",
                ".webui/toolchain/0.14.0/framework/dist/styles/link.js",
                ".webui/toolchain/0.14.0/framework/dist/static-hosts.js",
                ".webui/toolchain/0.14.0/framework/dist/streaming-runtime.js",
                ".webui/toolchain/0.14.0/framework/dist/streaming-spans.js",
                ".webui/toolchain/0.14.0/framework/dist/streaming-styles-entry.js",
                ".webui/toolchain/0.14.0/framework/dist/streaming-template-hosts.js",
            ],
        );
        assert!(complete.is_empty(), "unexpected errors: {complete:?}");

        // linkStyles satisfies LightLink as a superset.
        let light_req = RequiredCapabilities {
            styles: Some(RequiredStyleCapability::LightLink),
            ..Default::default()
        };
        assert!(verify_retained_client_modules(
            &light_req,
            ["framework/dist/runtime.js", "framework/dist/styles/link.js"],
        )
        .is_empty());
        assert!(verify_retained_client_modules(
            &light_req,
            [
                "framework/dist/runtime.js",
                "framework/dist/styles/light-link.js",
            ],
        )
        .is_empty());
    }

    #[test]
    fn mixed_per_component_css_strategies_derive_and_verify_all_required_styles() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        protocol.components.insert(
            "shadow-link".to_string(),
            ComponentData {
                css_href: "/shadow-link.css".to_string(),
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        protocol.components.insert(
            "inline-badge".to_string(),
            ComponentData {
                css: ".badge { color: green; }".to_string(),
                css_strategy: Some(CssStrategy::Style as i32),
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        protocol.components.insert(
            "mod-chip".to_string(),
            ComponentData {
                css: ":host { display: inline-block; }".to_string(),
                css_strategy: Some(CssStrategy::Module as i32),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: true,
                ..Default::default()
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert_eq!(caps.styles, Some(RequiredStyleCapability::Link));
        assert_eq!(
            caps.style_strategies,
            vec![
                RequiredStyleCapability::Link,
                RequiredStyleCapability::Style,
                RequiredStyleCapability::Module,
            ]
        );

        // Retaining only linkStyles must report both inlineStyles and moduleStyles missing.
        let missing = verify_retained_client_modules(
            &caps,
            [
                "node_modules/@microsoft/webui-framework/dist/runtime.js",
                "node_modules/@microsoft/webui-framework/dist/styles/link.js",
            ],
        );
        assert_eq!(missing.len(), 2, "unexpected missing list: {missing:?}");
        assert!(missing.iter().any(|m| m.contains("inlineStyles")));
        assert!(missing.iter().any(|m| m.contains("moduleStyles")));

        // Retaining all three installers satisfies verification cleanly.
        let complete = verify_retained_client_modules(
            &caps,
            [
                "node_modules/@microsoft/webui-framework/dist/runtime.js",
                "node_modules/@microsoft/webui-framework/dist/styles/link.js",
                "node_modules/@microsoft/webui-framework/dist/styles/style.js",
                "node_modules/@microsoft/webui-framework/dist/styles/module.js",
            ],
        );
        assert!(complete.is_empty(), "unexpected errors: {complete:?}");
    }

    #[test]
    fn streamed_style_override_under_link_default_requires_streaming_styles() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        protocol.fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: true,
                fragments: vec![
                    boundary_start(0, "index.html", "details"),
                    comp_frag("inline-detail"),
                    boundary_end(0),
                ],
            },
        );
        protocol.components.insert(
            "inline-detail".to_string(),
            ComponentData {
                css: ".detail { color: purple; }".to_string(),
                css_strategy: Some(CssStrategy::Style as i32),
                has_client_template: true,
                ..Default::default()
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert!(caps.streaming);
        assert!(
            caps.streaming_styles,
            "expected streaming_styles=true for .style.css override inside <boundary>"
        );
        assert_eq!(caps.styles, Some(RequiredStyleCapability::Style));
        assert_eq!(caps.style_strategies, vec![RequiredStyleCapability::Style]);
    }

    #[test]
    fn shadow_client_fragment_owner_requires_shadow_link_styles() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        protocol.components.insert(
            "shadow-host".to_string(),
            ComponentData {
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
        protocol.components.insert(
            "lazy-link-child".to_string(),
            ComponentData {
                css_href: "/lazy-link-child.css".to_string(),
                css_strategy: Some(CssStrategy::Link as i32),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
        protocol.client_fragments.insert(
            "lazy-frag-0".to_string(),
            webui_protocol::ClientFragmentData {
                owner: "shadow-host".to_string(),
                entry: true,
                ..Default::default()
            },
        );
        protocol.style_closures.insert(
            "lazy-frag-0".to_string(),
            ComponentStyleClosure {
                component_tags: vec!["lazy-link-child".to_string()],
                ..Default::default()
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert_eq!(
            caps.style_strategies,
            vec![RequiredStyleCapability::Link],
            "Shadow owner of client_fragments must require Shadow Link, not LightLink"
        );
    }

    #[test]
    fn pruned_component_asset_style_preload_defaults_to_shadow_link() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        // Root component was pruned by retain_entry_protocol, leaving only the preload entry.
        protocol
            .component_asset_style_preloads
            .push(webui_protocol::ComponentAssetStylePreload {
                root: "pruned-asset".to_string(),
                style_hrefs: vec!["pruned-asset.css".to_string()],
            });

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert_eq!(
            caps.style_strategies,
            vec![RequiredStyleCapability::Link],
            "pruned component asset preload must conservatively default to Shadow Link"
        );
    }

    #[test]
    fn authored_link_in_style_build_without_link_overrides_does_not_require_link_styles() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        protocol.components.insert(
            "styled-card".to_string(),
            ComponentData {
                css: ".card { color: navy; }".to_string(),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: false,
                ..Default::default()
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::from([("styled-card".to_string(), r#"{"v":8,"h":"<link rel=\"stylesheet\" href=\"/ext.css\"><div class=\"card\"></div>"}"#.to_string())]), false);
        assert_eq!(
            caps.style_strategies,
            vec![RequiredStyleCapability::Style],
            "authored <link> must not require linkStyles when no component uses Link delivery"
        );
    }

    #[test]
    fn light_lazy_owner_nested_in_shadow_shell_requires_shadow_link_styles() {
        let mut protocol = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        protocol.fragments.insert(
            "shadow-shell".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![comp_frag("light-owner")],
            },
        );
        protocol.components.insert(
            "shadow-shell".to_string(),
            ComponentData {
                css: ":host { display: block; }".to_string(),
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        protocol.components.insert(
            "light-owner".to_string(),
            ComponentData {
                uses_shadow_dom: false,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        protocol.components.insert(
            "lazy-link-leaf".to_string(),
            ComponentData {
                css_href: "/lazy-link-leaf.css".to_string(),
                css_strategy: Some(CssStrategy::Link as i32),
                uses_shadow_dom: false,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        protocol.client_fragments.insert(
            "lazy-frag-nested".to_string(),
            webui_protocol::ClientFragmentData {
                owner: "light-owner".to_string(),
                entry: true,
                ..Default::default()
            },
        );
        protocol.style_closures.insert(
            "lazy-frag-nested".to_string(),
            ComponentStyleClosure {
                component_tags: vec!["lazy-link-leaf".to_string()],
                ..Default::default()
            },
        );

        let caps = derive_required_capabilities(&protocol, &HashMap::new(), false);
        assert_eq!(
            caps.style_strategies,
            vec![RequiredStyleCapability::Style, RequiredStyleCapability::Link],
            "Light lazy owner nested inside a Shadow shell must require Shadow Link (linkStyles), not LightLink"
        );
    }

    #[test]
    fn authored_link_respects_per_component_effective_strategy() {
        // Case 1: Under Link default, a Shadow component overriding to .style.css with an authored <link>
        // should NOT require Link capability when no component actually uses Link delivery.
        let mut style_override = WebUIProtocol {
            css_strategy: CssStrategy::Link as i32,
            ..Default::default()
        };
        style_override.components.insert(
            "shadow-styled".to_string(),
            ComponentData {
                css: ":host { display: block; }".to_string(),
                css_strategy: Some(CssStrategy::Style as i32),
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(
                &style_override,
                &HashMap::from([(
                    "shadow-style".to_string(),
                    r#"{"v":8,"h":"<link rel=\"stylesheet\" href=\"/theme.css\"><p></p>","sd":1}"#
                        .to_string()
                )]),
                false
            )
            .style_strategies,
            vec![RequiredStyleCapability::Style],
            "Shadow .style.css override with authored <link> must not pull Link under Link default"
        );

        // Case 2: Under Style default, a no-CSS component with an authored <link> falls back to
        // the default Style capability (inlineStyles already satisfies the runtime guard).
        let mut no_css_under_style = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        no_css_under_style.components.insert(
            "authored-only".to_string(),
            ComponentData {
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(&no_css_under_style, &HashMap::from([("authored-only".to_string(), r#"{"v":8,"h":"<link rel=\"stylesheet\" href=\"/theme.css\"><p></p>","sd":1}"#.to_string())]), false).style_strategies,
            vec![RequiredStyleCapability::Style],
            "no-CSS component with authored <link> under Style default should fall back to Style capability"
        );

        // Case 3: Light .link.css + Shadow .style.css with authored <link> keeps [Style, LightLink]
        // (matching runtime guard where [lightLinkStyles, inlineStyles] has installedStyleCaps === 5).
        let mut mixed_light_link_and_shadow_style = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        mixed_light_link_and_shadow_style.components.insert(
            "light-link-leaf".to_string(),
            ComponentData {
                css_href: "/light-link-leaf.css".to_string(),
                css_strategy: Some(CssStrategy::Link as i32),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: false,
                ..Default::default()
            },
        );
        mixed_light_link_and_shadow_style.components.insert(
            "shadow-authored".to_string(),
            ComponentData {
                css: ":host { display: block; }".to_string(),
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(
                &mixed_light_link_and_shadow_style,
                &HashMap::from([(
                    "shadow-authored".to_string(),
                    r#"{"v":8,"h":"<link rel=\"stylesheet\" href=\"/ext.css\"><p></p>","sd":1}"#
                        .to_string()
                )]),
                false
            )
            .style_strategies,
            vec![
                RequiredStyleCapability::Style,
                RequiredStyleCapability::LightLink
            ],
            "Light .link.css plus Shadow .style.css with authored <link> stays [Style, LightLink]"
        );

        // Case 4: Light .link.css + no-CSS Shadow component with authored <link> under Style default
        // upgrades LightLink to Link because lightLinkStyles alone (installedStyleCaps === 1) rejects it.
        let mut light_link_only_and_shadow_authored = WebUIProtocol {
            css_strategy: CssStrategy::Style as i32,
            ..Default::default()
        };
        light_link_only_and_shadow_authored.components.insert(
            "light-link-leaf".to_string(),
            ComponentData {
                css_href: "/light-link-leaf.css".to_string(),
                css_strategy: Some(CssStrategy::Link as i32),
                has_client_template: true,
                uses_shadow_dom: false,
                ssr_only_html: false,
                ..Default::default()
            },
        );
        light_link_only_and_shadow_authored.components.insert(
            "shadow-authored".to_string(),
            ComponentData {
                has_client_template: true,
                uses_shadow_dom: true,
                ssr_only_html: true,
                ..Default::default()
            },
        );
        assert_eq!(
            derive_required_capabilities(
                &light_link_only_and_shadow_authored,
                &HashMap::from([(
                    "shadow-authored".to_string(),
                    r#"{"v":8,"h":"<link rel=\"stylesheet\" href=\"/ext.css\"><p></p>","sd":1}"#
                        .to_string()
                )]),
                false
            )
            .style_strategies,
            vec![RequiredStyleCapability::Link],
            "LightLink-only plus Shadow authored <link> must upgrade LightLink to Link"
        );
    }
}
