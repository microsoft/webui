// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Precompiled static route matching, `#webui-data` dynamic bootstrap metadata,
//! and `render_partial` helpers for AOT generated Rust modules.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

pub use crate::route_handler::RouteChainEntry;
use crate::route_handler::{
    encode_inventory, has_component, parse_inventory, resolve_tag_templates, route_chain_matches,
    set_component,
};
use crate::route_matcher::{compute_route_base, split_request_path, validate_param};
use crate::{HandlerError, ResponseWriter, Result, StateRef, STATE_INJECT_KEY};

/// One pre-parsed segment of a static route path template.
#[derive(Clone, Copy, Debug)]
pub enum StaticRouteSegment {
    Literal(&'static str),
    Param(&'static str),
    OptionalParam(&'static str),
    Splat(&'static str),
}

/// Pre-compiled route pattern stored in generated `&'static` tables.
#[derive(Clone, Copy, Debug)]
pub struct StaticRoutePattern {
    pub segments: &'static [StaticRouteSegment],
    pub is_relative: bool,
    pub exact: bool,
}

/// Static route node descriptor generated for each `<route>` in a protocol.
#[derive(Clone, Copy, Debug)]
pub struct StaticRouteNode {
    pub path: &'static str,
    pub component: &'static str,
    pub component_idx: Option<u32>,
    pub pattern: StaticRoutePattern,
    pub allowed_query: &'static str,
    pub keep_alive: bool,
    pub cache_tags: &'static [&'static str],
    pub invalidates: &'static [&'static str],
    pub pending_component: &'static str,
    pub pending_component_idx: Option<u32>,
    pub error_component: &'static str,
    pub error_component_idx: Option<u32>,
    pub content_fragment_id: &'static str,
    pub content_fragment_idx: Option<u32>,
    pub streaming_style_source: bool,
    pub children: &'static [StaticRouteNode],
}

/// Result of matching a [`StaticRoutePattern`] against pre-split request segments.
#[derive(Clone, Debug)]
pub struct StaticRouteMatch {
    pub params: HashMap<String, String>,
    pub specificity: usize,
    pub consumed_segments: usize,
}

/// Match one pre-compiled route pattern against pre-split request segments.
#[must_use]
pub fn match_static_route(
    pattern: &StaticRoutePattern,
    route_base: &str,
    request_segments: &[&str],
) -> Option<StaticRouteMatch> {
    let base_segments = if pattern.is_relative {
        route_base
            .split('/')
            .filter(|segment| !segment.is_empty())
            .count()
    } else {
        0
    };
    let remaining = request_segments.get(base_segments..)?;
    let mut matched = try_match_static(pattern.segments, remaining, pattern.exact)?;
    matched.specificity += base_segments;
    matched.consumed_segments += base_segments;
    Some(matched)
}

fn try_match_static(
    patterns: &[StaticRouteSegment],
    request_segments: &[&str],
    exact: bool,
) -> Option<StaticRouteMatch> {
    let mut params = HashMap::new();
    let mut specificity = 0usize;
    let mut req_idx = 0usize;

    for segment in patterns {
        match *segment {
            StaticRouteSegment::Literal(expected) => {
                if request_segments.get(req_idx).copied() != Some(expected) {
                    return None;
                }
                specificity += 1;
                req_idx += 1;
            }
            StaticRouteSegment::Param(name) => {
                let raw = *request_segments.get(req_idx)?;
                params.insert(name.to_owned(), validate_param(raw)?);
                req_idx += 1;
            }
            StaticRouteSegment::OptionalParam(name) => {
                if let Some(&raw) = request_segments.get(req_idx) {
                    params.insert(name.to_owned(), validate_param(raw)?);
                    req_idx += 1;
                }
            }
            StaticRouteSegment::Splat(name) => {
                let remaining = &request_segments[req_idx..];
                let mut decoded = Vec::with_capacity(remaining.len());
                for seg in remaining {
                    decoded.push(validate_param(seg)?);
                }
                params.insert(name.to_owned(), decoded.join("/"));
                req_idx = request_segments.len();
            }
        }
    }

    if exact && req_idx < request_segments.len() {
        return None;
    }

    Some(StaticRouteMatch {
        params,
        specificity,
        consumed_segments: req_idx,
    })
}

/// Select the best-matching child route in `siblings` by specificity.
#[must_use]
pub fn select_best_static_route(
    siblings: &'static [StaticRouteNode],
    route_base: &str,
    request_segments: &[&str],
) -> Option<(usize, StaticRouteMatch)> {
    let mut best: Option<(usize, StaticRouteMatch)> = None;
    for (idx, node) in siblings.iter().enumerate() {
        if let Some(m) = match_static_route(&node.pattern, route_base, request_segments) {
            let is_better = best
                .as_ref()
                .is_none_or(|(_, prev)| m.specificity > prev.specificity);
            if is_better {
                best = Some((idx, m));
            }
        }
    }
    best
}

/// Re-export path helpers for generated route matching.
#[inline]
#[must_use]
pub fn split_path(path: &str) -> Vec<&str> {
    split_request_path(path)
}

#[inline]
#[must_use]
pub fn next_route_base(request_path: &str, consumed_segments: usize) -> String {
    compute_route_base(request_path, consumed_segments)
}

/// Write hidden `<webui-route ... style="display:none"></webui-route>` siblings.
pub fn write_hidden_static_routes<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    routes: &[StaticRouteNode],
) -> Result<()> {
    for route in routes {
        if route.component.is_empty() {
            continue;
        }
        writer.write("<webui-route path=\"")?;
        writer.write(route.path)?;
        writer.write("\" component=\"")?;
        writer.write(route.component)?;
        writer.write("\"")?;
        if route.pattern.exact {
            writer.write(" exact")?;
        }
        write_static_route_nav_attrs(writer, route)?;
        writer.write(" style=\"display:none\"></webui-route>")?;
    }
    Ok(())
}

/// Write route navigation attributes (`pending`, `error`, `keep-alive`).
pub fn write_static_route_nav_attrs<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    route: &StaticRouteNode,
) -> Result<()> {
    if !route.pending_component.is_empty() {
        writer.write(" pending=\"")?;
        writer.write(route.pending_component)?;
        writer.write("\"")?;
    }
    if !route.error_component.is_empty() {
        writer.write(" error=\"")?;
        writer.write(route.error_component)?;
        writer.write("\"")?;
    }
    if route.keep_alive {
        writer.write(" keep-alive")?;
    }
    Ok(())
}

/// Build a [`RouteChainEntry`] from a matched [`StaticRouteNode`] and its params.
#[must_use]
pub fn make_chain_entry(
    node: &StaticRouteNode,
    params: HashMap<String, String>,
) -> RouteChainEntry {
    RouteChainEntry {
        component: node.component.to_owned(),
        path: node.path.to_owned(),
        params,
        exact: node.pattern.exact,
        allowed_query: node.allowed_query.to_owned(),
        keep_alive: node.keep_alive,
        cache_tags: node.cache_tags.iter().map(|s| (*s).to_owned()).collect(),
        invalidates: node.invalidates.iter().map(|s| (*s).to_owned()).collect(),
        pending_component: node.pending_component.to_owned(),
        error_component: node.error_component.to_owned(),
    }
}

/// Check whether a collected route chain matches `request_path` (matching `Protocol::matches_route`).
#[must_use]
pub fn chain_matches_request(chain: &[RouteChainEntry], request_path: &str) -> bool {
    route_chain_matches(chain, request_path)
}

/// Serialize a slice of [`RouteChainEntry`] values as a JSON array into `writer`.
pub fn write_chain_json<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    chain: &[RouteChainEntry],
) -> Result<()> {
    let values: Vec<Value> = chain.iter().map(RouteChainEntry::to_json).collect();
    super::write_script_safe_json(writer, scratch, &values)
}

// ── Static Style & Component Metadata for Dynamic Routes / Partials ────

/// Pre-baked style resource entry for AOT style closure & partial assembly.
#[derive(Clone, Copy)]
pub struct StaticStyleResourceMeta {
    pub name: &'static str,
    pub style_bit: u32,
    /// Raw CSS (for Style/Module) or href (for Link).
    pub resource: &'static str,
    /// Pre-serialized JSON string literal for `resource` (or href) ready for JSON emission.
    pub resource_json: &'static str,
    /// Pre-serialized `"members":[...]` JSON fragment if chunk has >1 member, else `""`.
    pub members_json: &'static str,
    /// Member component tags if bundled chunk, else `&[]`.
    pub members: &'static [&'static str],
    pub needs_style_escape: bool,
    pub inline_source_eligible: bool,
    pub is_chunk: bool,
}

/// Pre-baked component or client-fragment metadata for dynamic route/partial responses.
#[derive(Clone, Copy)]
pub struct StaticComponentMeta {
    pub name: &'static str,
    pub component_bit: u32,
    pub is_client_fragment: bool,
    pub client_fragment_entry: bool,
    pub uses_shadow_dom: bool,
    pub inert_ssr_only: bool,
    pub has_template_payload: bool,
    /// Pre-elided & script-safe JSON for buffered SSR `#webui-data` (`"se":1` when `ssr_only_html`).
    pub ssr_template_json: &'static str,
    /// Full (non-elided) template JSON for `render_partial`, or empty when legacy/absent.
    pub full_template_json: &'static str,
    /// Legacy non-JSON template string (if any).
    pub legacy_template: &'static str,
    pub css_href: &'static str,
    pub css: &'static str,
    /// State projection mode for initial hydration: 0=None, 1=Keys, 2=All.
    pub hydration_mode: u8,
    pub hydration_keys: &'static [&'static str],
    /// State projection mode for partial navigation: 0=None, 1=Keys, 2=All, 3=Absent (legacy full).
    pub navigation_mode: u8,
    pub navigation_keys: &'static [&'static str],
    /// Style closure resource indices (into `STYLE_RESOURCES`) when this component is a style root.
    pub style_closure_units: &'static [u32],
    pub has_style_closure: bool,
    pub style_closure_uses_chunks: bool,
}

/// Static protocol-wide metadata shared by dynamic `render_partial` and routed SSR `body_end`.
pub struct StaticProtocolMeta {
    pub build_id: &'static str,
    pub css_strategy: u8,           // 0=Link, 1=Style, 2=Module
    pub initial_state_strategy: u8, // 0=Full, 1=Components
    pub has_style_closures: bool,
    pub has_style_chunks: bool,
    pub components: &'static [StaticComponentMeta],
    pub style_resources: &'static [StaticStyleResourceMeta],
}

/// Write `componentStyles` JSON object for `#webui-data`, applying `css: null` for any
/// style resource whose bit is set in `inline_source_bits` (for `CssStrategy::Style`).
pub fn write_dynamic_component_styles<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    meta: &StaticProtocolMeta,
    style_roots: &[(&str, &[u32])],
    inline_source_bits: &[u64],
) -> Result<String> {
    let strategy_wire = match meta.css_strategy {
        1 => "style",
        2 => "module",
        _ => "link",
    };

    if !meta.has_style_closures || style_roots.is_empty() {
        writer.write("{\"closures\":{},\"resources\":{},\"strategy\":\"")?;
        writer.write(strategy_wire)?;
        writer.write("\",\"version\":1}")?;
        return Ok(String::new());
    }

    let mut seen_roots: HashSet<&str> = HashSet::with_capacity(style_roots.len());
    let mut closures: Vec<(&str, &[u32])> = Vec::with_capacity(style_roots.len());
    let mut resource_indices: Vec<u32> = Vec::new();
    let mut seen_resources: HashSet<u32> = HashSet::new();

    for &(root, units) in style_roots {
        if !seen_roots.insert(root) {
            continue;
        }
        closures.push((root, units));
        for &res_idx in units {
            if seen_resources.insert(res_idx) {
                resource_indices.push(res_idx);
            }
        }
    }

    closures.sort_unstable_by_key(|(root, _)| *root);
    resource_indices.sort_unstable_by_key(|&idx| {
        meta.style_resources
            .get(idx as usize)
            .map_or("", |r| r.name)
    });

    // Build styleInventory bits matching `borrowed_style_inventory`.
    let mut style_inv_bytes: Vec<u8> = Vec::new();
    if !meta.build_id.is_empty() {
        for &res_idx in &resource_indices {
            if let Some(res) = meta.style_resources.get(res_idx as usize) {
                set_component(&mut style_inv_bytes, res.style_bit);
            }
        }
    }

    writer.write("{\"closures\":{")?;
    for (idx, (root, units)) in closures.iter().enumerate() {
        if idx > 0 {
            writer.write(",")?;
        }
        write_json_string_literal(writer, root)?;
        writer.write(":[")?;
        for (u_idx, &res_idx) in units.iter().enumerate() {
            if u_idx > 0 {
                writer.write(",")?;
            }
            if let Some(res) = meta.style_resources.get(res_idx as usize) {
                write_json_string_literal(writer, res.name)?;
            }
        }
        writer.write("]")?;
    }
    writer.write("},\"resources\":{")?;
    for (idx, &res_idx) in resource_indices.iter().enumerate() {
        let Some(res) = meta.style_resources.get(res_idx as usize) else {
            continue;
        };
        if idx > 0 {
            writer.write(",")?;
        }
        write_json_string_literal(writer, res.name)?;
        writer.write(":{")?;
        let use_null_css = meta.css_strategy == 1 && bit_is_set(inline_source_bits, res.style_bit);
        match meta.css_strategy {
            0 => {
                writer.write("\"href\":")?;
                writer.write(res.resource_json)?;
                writer.write(",\"kind\":\"link\"")?;
                if !res.members_json.is_empty() {
                    writer.write(",\"members\":")?;
                    writer.write(res.members_json)?;
                }
            }
            1 => {
                writer.write("\"css\":")?;
                if use_null_css {
                    writer.write("null")?;
                } else {
                    writer.write(res.resource_json)?;
                }
                writer.write(",\"kind\":\"style\"")?;
                if !res.members_json.is_empty() {
                    writer.write(",\"members\":")?;
                    writer.write(res.members_json)?;
                }
            }
            _ => {
                writer.write("\"css\":")?;
                writer.write(res.resource_json)?;
                writer.write(",\"kind\":\"module\"")?;
                if !res.members_json.is_empty() {
                    writer.write(",\"members\":")?;
                    writer.write(res.members_json)?;
                }
                writer.write(",\"specifier\":")?;
                write_json_string_literal(writer, res.name)?;
            }
        }
        writer.write("}")?;
    }
    writer.write("},\"strategy\":\"")?;
    writer.write(strategy_wire)?;
    writer.write("\",\"version\":1}")?;

    Ok(encode_inventory(&style_inv_bytes))
}

#[inline]
fn bit_is_set(bits: &[u64], index: u32) -> bool {
    let word = (index / 64) as usize;
    let bit = index % 64;
    bits.get(word).is_some_and(|w| (w & (1u64 << bit)) != 0)
}

fn write_json_string_literal<W: ResponseWriter + ?Sized>(writer: &mut W, s: &str) -> Result<()> {
    if s.bytes()
        .all(|b| b >= 0x20 && b != b'"' && b != b'\\' && b != b'<')
    {
        writer.write("\"")?;
        writer.write(s)?;
        writer.write("\"")
    } else {
        let mut scratch = Vec::with_capacity(s.len() + 4);
        super::write_script_safe_json(writer, &mut scratch, s)
    }
}

/// Request parameters for [`render_static_partial`].
pub struct StaticPartialRequest<'a> {
    pub state: StateRef<'a>,
    pub request_path: &'a str,
    pub inventory_hex: &'a str,
    pub component_bits: &'a [u32],
    pub chain: Vec<RouteChainEntry>,
    pub hydration_reads: Option<&'a super::AotHydrationReads>,
}

/// Produce a partial-navigation JSON response from any [`crate::StateSource`],
/// matching `Protocol::render_partial` byte-for-byte.
pub fn render_static_partial(
    meta: &StaticProtocolMeta,
    request: StaticPartialRequest<'_>,
) -> Result<String> {
    let StaticPartialRequest {
        state,
        request_path,
        inventory_hex,
        component_bits,
        mut chain,
        hydration_reads,
    } = request;
    let client_inv = parse_inventory(inventory_hex)?;
    let mut updated_inv = client_inv.clone();
    let mut needed: Vec<&StaticComponentMeta> = Vec::with_capacity(component_bits.len());

    // Resolve navigation state projection across reachable components.
    let mut full_state = false;
    let mut nav_keys: Vec<&'static str> = Vec::new();
    let mut reachable_names: Vec<&'static str> = Vec::with_capacity(component_bits.len());
    for &idx in component_bits {
        let Some(comp) = meta.components.get(idx as usize) else {
            full_state = true;
            continue;
        };
        reachable_names.push(comp.name);
        if !has_component(&client_inv, comp.component_bit) {
            needed.push(comp);
        }
        set_component(&mut updated_inv, comp.component_bit);
        if !full_state {
            match comp.navigation_mode {
                0 if comp.navigation_keys.is_empty() => {}
                0 | 1 => nav_keys.extend_from_slice(comp.navigation_keys),
                _ => full_state = true,
            }
        }
    }
    if !full_state {
        nav_keys.sort_unstable();
        nav_keys.dedup();
    }
    let narrow_reads = if !full_state {
        match hydration_reads {
            Some(reads_holder) => crate::hydration_reads::select(
                &reads_holder.protocol,
                reachable_names.iter().copied(),
                crate::KeyView::Borrowed(&nav_keys),
                false,
            )?,
            None => None,
        }
    } else {
        None
    };

    // Resolve cache tags and invalidation templates across the chain.
    let mut accumulated_params: HashMap<String, String> = HashMap::new();
    let mut all_resolved_tags: Vec<String> = Vec::new();
    for entry in &mut chain {
        for (k, v) in &entry.params {
            accumulated_params.insert(k.clone(), v.clone());
        }
        entry.cache_tags = resolve_tag_templates(&entry.cache_tags, &accumulated_params);
        entry.invalidates = resolve_tag_templates(&entry.invalidates, &accumulated_params);
        all_resolved_tags.extend(entry.cache_tags.iter().cloned());
    }

    let component_styles = build_partial_component_styles(meta, &needed, &client_inv)?;

    let mut templates = Map::new();
    let mut sorted_needed = needed;
    sorted_needed.sort_unstable_by_key(|c| c.name);
    for comp in sorted_needed {
        if !comp.full_template_json.is_empty() {
            let parsed: Value = serde_json::from_str(comp.full_template_json).map_err(|error| {
                HandlerError::Rendering(format!(
                    "failed to parse template metadata for {}: {error}",
                    comp.name
                ))
            })?;
            templates.insert(comp.name.to_owned(), parsed);
        } else if !comp.legacy_template.is_empty() {
            templates.insert(
                comp.name.to_owned(),
                Value::String(comp.legacy_template.to_owned()),
            );
        }
    }

    let chain_array = Value::Array(chain.iter().map(RouteChainEntry::to_json).collect());

    let mut result = Map::with_capacity(8);
    if !meta.build_id.is_empty() {
        result.insert("buildId".into(), Value::String(meta.build_id.to_owned()));
        let style_inv = compute_partial_style_inventory(&component_styles, meta)?;
        result.insert("styleInventory".into(), Value::String(style_inv));
    }
    result.insert("componentStyles".into(), component_styles);
    result.insert("templates".into(), Value::Object(templates));
    result.insert(
        "inventory".into(),
        Value::String(encode_inventory(&updated_inv)),
    );
    result.insert("path".into(), Value::String(request_path.to_owned()));
    result.insert("chain".into(), chain_array);
    if !all_resolved_tags.is_empty() {
        let mut seen = HashSet::new();
        let deduped: Vec<Value> = all_resolved_tags
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .map(Value::String)
            .collect();
        result.insert("cacheTags".into(), Value::Array(deduped));
    }

    // Serialize response fields first, then `"state"` last — exact match with
    // `PartialResponseWithState::serialize` in `route_handler.rs`!
    let mut out = String::with_capacity(1024);
    let mut sink = super::StringSink(&mut out);
    let mut scratch = Vec::new();
    sink.write("{")?;
    let mut first = true;
    for (k, v) in &result {
        if !first {
            sink.write(",")?;
        }
        first = false;
        serde_json::to_writer(&mut scratch, k)
            .map_err(|e| HandlerError::Rendering(e.to_string()))?;
        let key_json =
            std::str::from_utf8(&scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
        sink.write(key_json)?;
        scratch.clear();
        sink.write(":")?;
        serde_json::to_writer(&mut scratch, v)
            .map_err(|e| HandlerError::Rendering(e.to_string()))?;
        let val_json =
            std::str::from_utf8(&scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
        sink.write(val_json)?;
        scratch.clear();
    }
    if !first {
        sink.write(",")?;
    }
    sink.write("\"state\":")?;
    write_partial_state_json(
        &mut sink,
        &mut scratch,
        state,
        PartialStateSpec {
            full_state,
            nav_keys: &nav_keys,
            narrow_reads: narrow_reads.as_ref(),
        },
    )?;
    sink.write("}")?;
    Ok(out)
}

struct PartialStateSpec<'a> {
    full_state: bool,
    nav_keys: &'a [&'static str],
    narrow_reads: Option<&'a crate::hydration_reads::ReadSelection<'a>>,
}

fn write_partial_state_json(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    state: StateRef<'_>,
    spec: PartialStateSpec<'_>,
) -> Result<()> {
    let PartialStateSpec {
        full_state,
        nav_keys,
        narrow_reads,
    } = spec;
    if full_state {
        let Some(obj) = state.as_object() else {
            serde_json::to_writer(&mut *scratch, &state)
                .map_err(|e| HandlerError::Rendering(e.to_string()))?;
            let text =
                std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
            sink.write(text)?;
            scratch.clear();
            return Ok(());
        };
        if !obj.has_webui_key() {
            if let Some(raw) = obj.compact_raw_json() {
                return sink.write(raw);
            }
            serde_json::to_writer(&mut *scratch, &state)
                .map_err(|e| HandlerError::Rendering(e.to_string()))?;
            let text =
                std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
            sink.write(text)?;
            scratch.clear();
            return Ok(());
        }
        let mut filtered = Map::with_capacity(obj.len().saturating_sub(1));
        obj.for_each_entry(&mut |k, v| {
            if k != STATE_INJECT_KEY {
                filtered.insert(k.to_owned(), v.to_value());
            }
        });
        serde_json::to_writer(&mut *scratch, &filtered)
            .map_err(|e| HandlerError::Rendering(e.to_string()))?;
        let text =
            std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
        sink.write(text)?;
        scratch.clear();
        return Ok(());
    }

    let Some(obj) = state.as_object() else {
        return sink.write("{}");
    };
    let mut projected = Map::with_capacity(nav_keys.len().min(obj.len()));
    for &key in nav_keys {
        if key == STATE_INJECT_KEY {
            continue;
        }
        if let Some(v) = obj.get(key) {
            projected.insert(key.to_owned(), v.to_value());
        }
    }
    if let Some(events) = narrow_reads {
        let mut narrow_source = Map::new();
        obj.for_each_entry(&mut |key, value| {
            if key != STATE_INJECT_KEY && events.contains(key) {
                narrow_source.insert(key.to_owned(), value.to_value());
            }
        });
        events.take_present(&mut narrow_source, &mut projected)?;
    }
    serde_json::to_writer(&mut *scratch, &projected)
        .map_err(|e| HandlerError::Rendering(e.to_string()))?;
    let text = std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
    sink.write(text)?;
    scratch.clear();
    Ok(())
}

fn build_partial_component_styles(
    meta: &StaticProtocolMeta,
    needed: &[&StaticComponentMeta],
    client_inventory: &[u8],
) -> Result<Value> {
    let strategy_wire = match meta.css_strategy {
        1 => "style",
        2 => "module",
        _ => "link",
    };

    if !meta.has_style_closures {
        return Ok(make_component_styles_value(
            strategy_wire,
            Map::new(),
            Map::new(),
        ));
    }

    let mut resources = Map::new();
    let mut closures = Map::new();
    let mut seen_roots: HashSet<&str> = HashSet::new();

    // Covered components when chunks are present (mirrors `covered_components` in `route_handler.rs`).
    let mut covered: HashSet<&str> = HashSet::new();
    if meta.has_style_chunks {
        for comp in needed {
            if comp.style_closure_uses_chunks {
                for &res_idx in comp.style_closure_units {
                    if let Some(res) = meta.style_resources.get(res_idx as usize) {
                        covered.extend(res.members.iter().copied());
                    }
                }
            }
        }
    }

    for comp in needed {
        if comp.is_client_fragment
            && !(comp.client_fragment_entry && !comp.style_closure_units.is_empty())
        {
            continue;
        }
        if !comp.has_style_closure || !seen_roots.insert(comp.name) {
            continue;
        }
        if !comp.style_closure_uses_chunks
            && !comp.style_closure_units.is_empty()
            && comp.style_closure_units.iter().all(|&res_idx| {
                meta.style_resources
                    .get(res_idx as usize)
                    .is_some_and(|r| covered.contains(r.name))
            })
        {
            continue;
        }

        let mut ordered = Vec::with_capacity(comp.style_closure_units.len());
        let mut emitted: HashSet<&str> = HashSet::new();
        for &res_idx in comp.style_closure_units {
            let Some(res) = meta.style_resources.get(res_idx as usize) else {
                continue;
            };
            if !emitted.insert(res.name) {
                continue;
            }
            let client_has_it = !res.is_chunk
                && meta
                    .components
                    .iter()
                    .find(|c| c.name == res.name)
                    .is_some_and(|c| has_component(client_inventory, c.component_bit));
            if !client_has_it && !resources.contains_key(res.name) {
                let mut entry = Map::new();
                match meta.css_strategy {
                    0 => {
                        entry.insert("href".into(), Value::String(res.resource.to_owned()));
                        entry.insert("kind".into(), Value::String("link".into()));
                    }
                    1 => {
                        entry.insert("css".into(), Value::String(res.resource.to_owned()));
                        entry.insert("kind".into(), Value::String("style".into()));
                    }
                    _ => {
                        entry.insert("css".into(), Value::String(res.resource.to_owned()));
                        entry.insert("kind".into(), Value::String("module".into()));
                        entry.insert("specifier".into(), Value::String(res.name.to_owned()));
                    }
                }
                if res.members.len() > 1 {
                    entry.insert(
                        "members".into(),
                        Value::Array(
                            res.members
                                .iter()
                                .map(|m| Value::String((*m).to_owned()))
                                .collect(),
                        ),
                    );
                }
                entry.sort_keys();
                resources.insert(res.name.to_owned(), Value::Object(entry));
            }
            ordered.push(Value::String(res.name.to_owned()));
        }
        closures.insert(comp.name.to_owned(), Value::Array(ordered));
    }

    Ok(make_component_styles_value(
        strategy_wire,
        resources,
        closures,
    ))
}

fn make_component_styles_value(
    strategy_wire: &str,
    mut resources: Map<String, Value>,
    mut closures: Map<String, Value>,
) -> Value {
    resources.sort_keys();
    closures.sort_keys();
    let mut payload = Map::with_capacity(4);
    payload.insert("closures".into(), Value::Object(closures));
    payload.insert("resources".into(), Value::Object(resources));
    payload.insert("strategy".into(), Value::String(strategy_wire.to_owned()));
    payload.insert("version".into(), Value::Number(1.into()));
    Value::Object(payload)
}

fn compute_partial_style_inventory(styles: &Value, meta: &StaticProtocolMeta) -> Result<String> {
    let mut bits = Vec::new();
    if let Some(resources) = styles.get("resources").and_then(Value::as_object) {
        for name in resources.keys() {
            let Some(res) = meta.style_resources.iter().find(|r| r.name == name) else {
                return Err(HandlerError::Invariant(format!(
                    "style resource '{name}' has no inventory index"
                )));
            };
            set_component(&mut bits, res.style_bit);
        }
    }
    Ok(encode_inventory(&bits))
}
