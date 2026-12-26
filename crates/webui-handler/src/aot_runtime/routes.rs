// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Precompiled static route matching, `#webui-data` dynamic bootstrap metadata,
//! and `render_partial` helpers for AOT generated Rust modules.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::ser::SerializeMap;
use serde_json::Value;

pub use crate::route_handler::RouteChainEntry;
use crate::route_handler::{
    encode_inventory, has_component, resolve_tag_templates, route_chain_matches, set_component,
};
use crate::route_matcher::{
    compute_route_base, is_valid_param, split_request_path, validate_param,
};
use crate::{
    HandlerError, KeyView, ResponseWriter, Result, StateObjectRef, StateRef,
    StateWithoutReservedKey, STATE_INJECT_KEY,
};

/// Allocation-free string deduplicator for small catalogs (`<= 32` entries)
/// that spills to a `HashSet` on larger catalogs to avoid quadratic scans.
struct SmallStrSet<'a> {
    inline: [&'a str; 32],
    len: usize,
    spilled: Option<HashSet<&'a str>>,
}

impl<'a> SmallStrSet<'a> {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [""; 32],
            len: 0,
            spilled: None,
        }
    }

    /// Returns `true` if `value` was not yet present and is now recorded.
    #[inline]
    fn insert(&mut self, value: &'a str) -> bool {
        if let Some(set) = &mut self.spilled {
            return set.insert(value);
        }
        if self.inline[..self.len].contains(&value) {
            return false;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = value;
            self.len += 1;
            true
        } else {
            let mut set: HashSet<&'a str> = HashSet::with_capacity(self.inline.len() * 2);
            set.extend(self.inline.iter().copied());
            set.insert(value);
            self.spilled = Some(set);
            true
        }
    }
}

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

/// Inline stack-backed path segments for zero-allocation URL splitting on
/// typical paths (`<= 16` segments), spilling to `Vec` only on deep paths.
pub struct StaticPathSegs<'a> {
    inline: [&'a str; 16],
    len: usize,
    overflow: Vec<&'a str>,
}

impl<'a> StaticPathSegs<'a> {
    /// Split `path` on `'/'` (filtering empty segments, matching
    /// `route_matcher::split_path` exactly) without heap allocation when
    /// `path` has at most 16 segments.
    #[inline]
    #[must_use]
    pub fn split(path: &'a str) -> Self {
        let mut inline = [""; 16];
        let mut len = 0usize;
        let mut overflow = Vec::new();
        for seg in path.split('/') {
            if seg.is_empty() {
                continue;
            }
            if overflow.is_empty() && len < inline.len() {
                inline[len] = seg;
                len += 1;
            } else {
                if overflow.is_empty() {
                    overflow.reserve(24);
                    overflow.extend_from_slice(&inline[..len]);
                }
                overflow.push(seg);
            }
        }
        Self {
            inline,
            len,
            overflow,
        }
    }

    /// Borrow the split segments as a contiguous slice.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[&'a str] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }
}

/// Zero-allocation route match metadata (used whenever route params are unneeded).
#[derive(Clone, Copy, Debug)]
pub struct StaticRouteHit {
    pub specificity: usize,
    pub consumed_segments: usize,
}

/// Lightweight matched route chain entry referencing its `'static` node directly
/// (zero `String`/`Vec<String>` clones for static metadata).
#[derive(Clone, Debug)]
pub struct StaticChainEntry {
    pub node: &'static StaticRouteNode,
    pub params: Vec<(&'static str, String)>,
}

/// Result of matching a [`StaticRoutePattern`] against pre-split request segments.
#[derive(Clone, Debug)]
pub struct StaticRouteMatch {
    pub params: HashMap<String, String>,
    pub specificity: usize,
    pub consumed_segments: usize,
}

/// Match one pre-compiled route pattern without allocating a params map.
#[must_use]
pub fn match_static_route_hit(
    pattern: &StaticRoutePattern,
    base_segments: usize,
    request_segments: &[&str],
) -> Option<StaticRouteHit> {
    let base = if pattern.is_relative {
        base_segments
    } else {
        0
    };
    let remaining = request_segments.get(base..)?;
    let mut specificity = 0usize;
    let mut req_idx = 0usize;
    for segment in pattern.segments {
        match *segment {
            StaticRouteSegment::Literal(expected) => {
                if remaining.get(req_idx).copied() != Some(expected) {
                    return None;
                }
                specificity += 1;
                req_idx += 1;
            }
            StaticRouteSegment::Param(_) => {
                let raw = *remaining.get(req_idx)?;
                if !is_valid_param(raw) {
                    return None;
                }
                req_idx += 1;
            }
            StaticRouteSegment::OptionalParam(_) => {
                if let Some(&raw) = remaining.get(req_idx) {
                    if !is_valid_param(raw) {
                        return None;
                    }
                    req_idx += 1;
                }
            }
            StaticRouteSegment::Splat(_) => {
                for seg in &remaining[req_idx..] {
                    if !is_valid_param(seg) {
                        return None;
                    }
                }
                req_idx = remaining.len();
            }
        }
    }
    if pattern.exact && req_idx < remaining.len() {
        return None;
    }
    Some(StaticRouteHit {
        specificity: specificity + base,
        consumed_segments: req_idx + base,
    })
}

/// Select the best-matching child route in `siblings` without allocating params.
#[must_use]
pub fn select_best_static_route_hit(
    siblings: &'static [StaticRouteNode],
    base_segments: usize,
    request_segments: &[&str],
) -> Option<(usize, StaticRouteHit)> {
    let mut best: Option<(usize, StaticRouteHit)> = None;
    for (idx, node) in siblings.iter().enumerate() {
        if let Some(hit) = match_static_route_hit(&node.pattern, base_segments, request_segments) {
            if best.is_none_or(|(_, prev)| hit.specificity > prev.specificity) {
                best = Some((idx, hit));
            }
        }
    }
    best
}

/// Extract validated route params for an already-selected winning `pattern`.
/// Zero heap allocations when `pattern` contains no param/splat segments.
#[must_use]
pub fn extract_static_route_params(
    pattern: &StaticRoutePattern,
    base_segments: usize,
    request_segments: &[&str],
) -> Vec<(&'static str, String)> {
    let has_params = pattern
        .segments
        .iter()
        .any(|s| !matches!(s, StaticRouteSegment::Literal(_)));
    if !has_params {
        return Vec::new();
    }
    let base = if pattern.is_relative {
        base_segments
    } else {
        0
    };
    let Some(remaining) = request_segments.get(base..) else {
        return Vec::new();
    };
    let mut params = Vec::new();
    let mut req_idx = 0usize;
    for segment in pattern.segments {
        match *segment {
            StaticRouteSegment::Literal(_) => req_idx += 1,
            StaticRouteSegment::Param(name) => {
                if let Some(&raw) = remaining.get(req_idx) {
                    if let Some(val) = validate_param(raw) {
                        params.push((name, val));
                    }
                    req_idx += 1;
                }
            }
            StaticRouteSegment::OptionalParam(name) => {
                if let Some(&raw) = remaining.get(req_idx) {
                    if let Some(val) = validate_param(raw) {
                        params.push((name, val));
                    }
                    req_idx += 1;
                }
            }
            StaticRouteSegment::Splat(name) => {
                let tail = &remaining[req_idx..];
                let mut decoded = Vec::with_capacity(tail.len());
                for seg in tail {
                    if let Some(val) = validate_param(seg) {
                        decoded.push(val);
                    }
                }
                params.push((name, decoded.join("/")));
                req_idx = remaining.len();
            }
        }
    }
    params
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
    let hit = match_static_route_hit(pattern, base_segments, request_segments)?;
    let params_vec = extract_static_route_params(pattern, base_segments, request_segments);
    let mut params = HashMap::with_capacity(params_vec.len());
    for (k, v) in params_vec {
        params.insert(k.to_owned(), v);
    }
    Some(StaticRouteMatch {
        params,
        specificity: hit.specificity,
        consumed_segments: hit.consumed_segments,
    })
}

/// Select the best-matching child route in `siblings` by specificity.
#[must_use]
pub fn select_best_static_route(
    siblings: &'static [StaticRouteNode],
    route_base: &str,
    request_segments: &[&str],
) -> Option<(usize, StaticRouteMatch)> {
    let base_segments = route_base
        .split('/')
        .filter(|segment| !segment.is_empty())
        .count();
    let (idx, hit) = select_best_static_route_hit(siblings, base_segments, request_segments)?;
    let params_vec =
        extract_static_route_params(&siblings[idx].pattern, base_segments, request_segments);
    let mut params = HashMap::with_capacity(params_vec.len());
    for (k, v) in params_vec {
        params.insert(k.to_owned(), v);
    }
    Some((
        idx,
        StaticRouteMatch {
            params,
            specificity: hit.specificity,
            consumed_segments: hit.consumed_segments,
        },
    ))
}

/// Re-export path helpers for generated route matching.
#[inline]
#[must_use]
pub fn split_path(path: &str) -> Vec<&str> {
    split_request_path(path)
}

#[inline]
#[must_use]
pub fn split_path_inline(path: &str) -> StaticPathSegs<'_> {
    StaticPathSegs::split(path)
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

/// Check whether a collected static route chain matches `request_path`
/// without allocating owned [`RouteChainEntry`] values.
///
/// Mirrors `route_handler::route_chain_matches` exactly.
#[must_use]
pub fn chain_matches_request_static(chain: &[StaticChainEntry], request_path: &str) -> bool {
    if request_path
        .split_once('?')
        .map_or(request_path, |(path, _)| path)
        == "/"
    {
        return !chain.is_empty();
    }
    match chain {
        [] => false,
        [only] => only.node.path != "/",
        _ => true,
    }
}

/// Stream a slice of [`StaticChainEntry`] values directly as script-safe JSON
/// (alphabetical key order matching [`RouteChainEntry::to_json`] byte-for-byte,
/// zero `Value`/`BTreeMap` allocations).
pub fn write_static_chain_json<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    chain: &[StaticChainEntry],
) -> Result<()> {
    write_static_chain_json_impl(writer, scratch, chain, None, true)
}

fn write_static_chain_json_impl<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    chain: &[StaticChainEntry],
    resolved_invalidates: Option<&[Vec<String>]>,
    script_safe: bool,
) -> Result<()> {
    writer.write("[")?;
    for (idx, entry) in chain.iter().enumerate() {
        if idx > 0 {
            writer.write(",")?;
        }
        let node = entry.node;
        writer.write("{")?;
        let mut wrote = false;
        if !node.allowed_query.is_empty() {
            write_chain_str_kv(
                writer,
                scratch,
                &mut wrote,
                ("allowedQuery", node.allowed_query),
                script_safe,
            )?;
        }
        write_chain_str_kv(
            writer,
            scratch,
            &mut wrote,
            ("component", node.component),
            script_safe,
        )?;
        if !node.error_component.is_empty() {
            write_chain_str_kv(
                writer,
                scratch,
                &mut wrote,
                ("errorComponent", node.error_component),
                script_safe,
            )?;
        }
        if node.pattern.exact {
            writer.write(",\"exact\":true")?;
        }
        if let Some(inv_slice) = resolved_invalidates.and_then(|s| s.get(idx)) {
            if !inv_slice.is_empty() {
                writer.write(",\"invalidates\":[")?;
                for (i, tag) in inv_slice.iter().enumerate() {
                    if i > 0 {
                        writer.write(",")?;
                    }
                    write_chain_str_val(writer, scratch, tag, script_safe)?;
                }
                writer.write("]")?;
            }
        } else if !node.invalidates.is_empty() {
            writer.write(",\"invalidates\":[")?;
            for (i, tag) in node.invalidates.iter().enumerate() {
                if i > 0 {
                    writer.write(",")?;
                }
                write_chain_str_val(writer, scratch, tag, script_safe)?;
            }
            writer.write("]")?;
        }
        if node.keep_alive {
            writer.write(",\"keepAlive\":true")?;
        }
        if !entry.params.is_empty() {
            writer.write(",\"params\":{")?;
            if entry.params.len() == 1 {
                let (k, ref v) = entry.params[0];
                write_chain_str_val(writer, scratch, k, script_safe)?;
                writer.write(":")?;
                write_chain_str_val(writer, scratch, v, script_safe)?;
            } else {
                let mut pairs: Vec<(&str, &str)> =
                    entry.params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                pairs.sort_unstable_by_key(|(k, _)| *k);
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        writer.write(",")?;
                    }
                    write_chain_str_val(writer, scratch, k, script_safe)?;
                    writer.write(":")?;
                    write_chain_str_val(writer, scratch, v, script_safe)?;
                }
            }
            writer.write("}")?;
        }
        write_chain_str_kv(
            writer,
            scratch,
            &mut wrote,
            ("path", node.path),
            script_safe,
        )?;
        if !node.pending_component.is_empty() {
            write_chain_str_kv(
                writer,
                scratch,
                &mut wrote,
                ("pendingComponent", node.pending_component),
                script_safe,
            )?;
        }
        writer.write("}")?;
    }
    writer.write("]")
}

#[inline]
fn write_chain_str_kv<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    wrote: &mut bool,
    kv: (&str, &str),
    script_safe: bool,
) -> Result<()> {
    let (key, val) = kv;
    if *wrote {
        writer.write(",")?;
    }
    *wrote = true;
    writer.write("\"")?;
    writer.write(key)?;
    writer.write("\":")?;
    write_chain_str_val(writer, scratch, val, script_safe)
}

#[inline]
fn write_chain_str_val<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    val: &str,
    script_safe: bool,
) -> Result<()> {
    let safe_fast = if script_safe {
        val.bytes()
            .all(|b| b >= 0x20 && b != b'"' && b != b'\\' && b != b'<')
    } else {
        val.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\')
    };
    if safe_fast {
        writer.write("\"")?;
        writer.write(val)?;
        writer.write("\"")
    } else if script_safe {
        super::write_script_safe_json(writer, scratch, val)
    } else {
        scratch.clear();
        serde_json::to_writer(&mut *scratch, val)
            .map_err(|e| HandlerError::Rendering(e.to_string()))?;
        let text =
            std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
        writer.write(text)?;
        scratch.clear();
        Ok(())
    }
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

/// Build-time CSS delivery strategy stored in static AOT metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StaticCssStrategy {
    Link,
    Style,
    Module,
}

impl StaticCssStrategy {
    #[inline]
    const fn wire_name(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Style => "style",
            Self::Module => "module",
        }
    }
}

/// Build-time initial SSR state projection strategy stored in static AOT metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StaticInitialStateStrategy {
    Full,
    Components,
}

/// Component initial-hydration state projection mode stored in static AOT metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StaticProjectionMode {
    None,
    Keys,
    All,
}

/// Component partial-navigation state projection mode stored in static AOT metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StaticNavigationMode {
    None,
    Keys,
    All,
    Absent,
}

/// Pre-baked style resource entry for AOT style closure & partial assembly.
#[derive(Clone, Copy)]
pub struct StaticStyleResourceMeta {
    pub name: &'static str,
    pub css_strategy: StaticCssStrategy,
    pub style_bit: u32,
    /// Owning component's inventory bit when this resource is a non-chunk component stylesheet.
    pub component_bit: Option<u32>,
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
    /// True when this resource belongs to a style-only compile-time inlined
    /// Light-DOM leaf component (present in `protocol.components` with no `fragments` record).
    pub style_only_inlined: bool,
}

/// One candidate style root passed to [`write_dynamic_component_styles`].
#[derive(Clone, Copy)]
pub struct StaticStyleRoot {
    pub root: &'static str,
    pub units: &'static [u32],
    pub uses_chunks: bool,
    pub component_tags: &'static [&'static str],
}

/// Pre-baked component or client-fragment metadata for dynamic route/partial responses.
#[derive(Clone, Copy)]
pub struct StaticComponentMeta {
    pub name: &'static str,
    pub css_strategy: StaticCssStrategy,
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
    pub hydration_mode: StaticProjectionMode,
    pub hydration_keys: &'static [&'static str],
    pub navigation_mode: StaticNavigationMode,
    pub navigation_keys: &'static [&'static str],
    /// Style closure resource indices (into `STYLE_RESOURCES`) when this component is a style root.
    pub style_closure_units: &'static [u32],
    /// Original authored component tags in this closure (for chunk-coverage pruning).
    pub style_closure_component_tags: &'static [&'static str],
    pub has_style_closure: bool,
    pub style_closure_uses_chunks: bool,
}

/// Static protocol-wide metadata shared by dynamic `render_partial` and routed SSR `body_end`.
pub struct StaticProtocolMeta {
    pub build_id: &'static str,
    pub css_strategy: StaticCssStrategy,
    pub initial_state_strategy: StaticInitialStateStrategy,
    pub has_style_closures: bool,
    pub has_style_chunks: bool,
    pub has_style_only_inlined: bool,
    pub components: &'static [StaticComponentMeta],
    pub style_resources: &'static [StaticStyleResourceMeta],
}

/// Output of [`write_dynamic_component_styles`].
pub struct DynamicStylesOutput {
    pub style_inventory: String,
    /// Sorted `STYLE_RESOURCES` indices for style-only compile-time inlined
    /// Light-DOM leaf resources emitted in `componentStyles.resources`
    /// (empty unless `meta.has_style_only_inlined` and strategy is Link/Module).
    pub inlined_style_resources: Vec<u32>,
}

/// Once-per-module cache of canonicalized component template JSON strings for
/// `render_partial`, preserving the consuming host's `serde_json` key ordering.
pub struct StaticTemplateCache(OnceLock<std::result::Result<Box<[Box<str>]>, String>>);

impl StaticTemplateCache {
    #[must_use]
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    fn get_or_init(&self, components: &[StaticComponentMeta]) -> Result<&[Box<str>]> {
        let cached = self.0.get_or_init(|| {
            let mut entries = Vec::with_capacity(components.len());
            for comp in components {
                if !comp.full_template_json.is_empty() {
                    let parsed: Value =
                        serde_json::from_str(comp.full_template_json).map_err(|error| {
                            format!(
                                "failed to parse template metadata for {}: {error}",
                                comp.name
                            )
                        })?;
                    let serialized = serde_json::to_string(&parsed).map_err(|error| {
                        format!(
                            "failed to serialize template metadata for {}: {error}",
                            comp.name
                        )
                    })?;
                    entries.push(serialized.into_boxed_str());
                } else if !comp.legacy_template.is_empty() {
                    let serialized =
                        serde_json::to_string(comp.legacy_template).map_err(|error| {
                            format!(
                                "failed to serialize legacy template for {}: {error}",
                                comp.name
                            )
                        })?;
                    entries.push(serialized.into_boxed_str());
                } else {
                    entries.push(Box::from(""));
                }
            }
            Ok(entries.into_boxed_slice())
        });
        match cached {
            Ok(slice) => Ok(slice),
            Err(message) => Err(HandlerError::Rendering(message.clone())),
        }
    }
}

impl Default for StaticTemplateCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Write `componentStyles` JSON object for `#webui-data`, applying `css: null` for any
/// style resource whose bit is set in `inline_source_bits` (for `StaticCssStrategy::Style`)
/// and pruning component closures already covered by selected chunks.
pub fn write_dynamic_component_styles<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    meta: &StaticProtocolMeta,
    style_roots: &[StaticStyleRoot],
    inline_source_bits: &[u64],
) -> Result<DynamicStylesOutput> {
    write_dynamic_component_styles_filtered(writer, meta, style_roots, inline_source_bits, &[])
}

/// Resolve an optional client inventory string (`"<build_id>:<hex>"` or raw `"<hex>"`).
pub fn resolve_client_inventory(build_id: &str, raw: Option<&str>) -> Result<Vec<u8>> {
    crate::route_handler::resolve_client_inventory(build_id, raw)
}

/// Check whether `index` is set in `inv`.
#[must_use]
#[inline]
pub fn has_inventory_bit(inv: &[u8], index: u32) -> bool {
    crate::route_handler::has_component(inv, index)
}

/// Write `bits | extra` as canonical hex. Uses the zero-allocation stack fast
/// path whenever `extra` is empty.
pub fn write_merged_inventory_hex<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    bits: &[u64],
    extra: &[u8],
) -> Result<()> {
    if extra.is_empty() {
        return super::write_inventory_hex(writer, bits);
    }
    let mut bytes = Vec::with_capacity((bits.len() * 8).max(extra.len()));
    for &word in bits {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    crate::route_handler::merge_inventory_bytes(&mut bytes, extra);
    let hex = encode_inventory(&bytes);
    writer.write(&hex)
}

/// Variant of [`write_dynamic_component_styles`] that omits style resources
/// already present in `known_style_inventory`.
pub fn write_dynamic_component_styles_filtered<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    meta: &StaticProtocolMeta,
    style_roots: &[StaticStyleRoot],
    inline_source_bits: &[u64],
    known_style_inventory: &[u8],
) -> Result<DynamicStylesOutput> {
    let strategy_wire = meta.css_strategy.wire_name();

    if !meta.has_style_closures || style_roots.is_empty() {
        writer.write("{\"closures\":{},\"resources\":{},\"strategy\":\"")?;
        writer.write(strategy_wire)?;
        writer.write("\",\"version\":1}")?;
        let style_inventory = if !meta.build_id.is_empty() && !known_style_inventory.is_empty() {
            let mut merged = Vec::new();
            crate::route_handler::merge_inventory_bytes(&mut merged, known_style_inventory);
            encode_inventory(&merged)
        } else {
            String::new()
        };
        return Ok(DynamicStylesOutput {
            style_inventory,
            inlined_style_resources: Vec::new(),
        });
    }

    let mut unique_roots: Vec<StaticStyleRoot> = Vec::with_capacity(style_roots.len());
    let mut seen_roots = SmallStrSet::new();
    let mut covered: HashSet<&str> = HashSet::new();

    for &entry in style_roots {
        if !seen_roots.insert(entry.root) {
            continue;
        }
        if meta.has_style_chunks && entry.uses_chunks {
            for &res_idx in entry.units {
                if let Some(res) = meta.style_resources.get(res_idx as usize) {
                    covered.extend(res.members.iter().copied());
                }
            }
        }
        unique_roots.push(entry);
    }

    if meta.has_style_chunks && !known_style_inventory.is_empty() {
        for res in meta.style_resources {
            if !res.members.is_empty()
                && crate::route_handler::has_component(known_style_inventory, res.style_bit)
            {
                covered.extend(res.members.iter().copied());
            }
        }
    }

    let mut closures: Vec<(&str, &[u32])> = Vec::with_capacity(unique_roots.len());
    let mut resource_indices: Vec<u32> = Vec::new();
    let mut seen_res_bits = [0u64; 4];

    for entry in unique_roots {
        if is_closure_covered(entry.uses_chunks, entry.component_tags, &covered) {
            continue;
        }
        closures.push((entry.root, entry.units));
        for &res_idx in entry.units {
            if let Some(res) = meta.style_resources.get(res_idx as usize) {
                if crate::route_handler::has_component(known_style_inventory, res.style_bit) {
                    continue;
                }
            }
            let already_seen = if (res_idx as usize) < 256 {
                let word = (res_idx / 64) as usize;
                let mask = 1u64 << (res_idx % 64);
                let had = (seen_res_bits[word] & mask) != 0;
                seen_res_bits[word] |= mask;
                had
            } else {
                resource_indices.contains(&res_idx)
            };
            if !already_seen {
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

    // Build styleInventory bits matching `borrowed_style_inventory`, plus
    // style-only compile-time inlined resources when present.
    let mut style_inv_bytes: Vec<u8> = Vec::new();
    let mut inlined_style_resources: Vec<u32> = Vec::new();
    for &res_idx in &resource_indices {
        if let Some(res) = meta.style_resources.get(res_idx as usize) {
            if !meta.build_id.is_empty() {
                set_component(&mut style_inv_bytes, res.style_bit);
            }
            if meta.has_style_only_inlined
                && res.style_only_inlined
                && res.css_strategy != StaticCssStrategy::Style
            {
                inlined_style_resources.push(res_idx);
            }
        }
    }

    if !meta.build_id.is_empty() && !known_style_inventory.is_empty() {
        crate::route_handler::merge_inventory_bytes(&mut style_inv_bytes, known_style_inventory);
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
        let use_null_css = res.css_strategy == StaticCssStrategy::Style
            && bit_is_set(inline_source_bits, res.style_bit);
        write_style_resource_entry(writer, res.css_strategy, res, use_null_css)?;
        writer.write("}")?;
    }
    writer.write("},\"strategy\":\"")?;
    writer.write(strategy_wire)?;
    writer.write("\",\"version\":1}")?;

    Ok(DynamicStylesOutput {
        style_inventory: encode_inventory(&style_inv_bytes),
        inlined_style_resources,
    })
}

#[inline]
fn is_closure_covered(uses_chunks: bool, component_tags: &[&str], covered: &HashSet<&str>) -> bool {
    !uses_chunks
        && !component_tags.is_empty()
        && component_tags.iter().all(|tag| covered.contains(tag))
}

fn write_style_resource_entry<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    strategy: StaticCssStrategy,
    res: &StaticStyleResourceMeta,
    use_null_css: bool,
) -> Result<()> {
    match strategy {
        StaticCssStrategy::Link => {
            writer.write("\"href\":")?;
            writer.write(res.resource_json)?;
            writer.write(",\"kind\":\"link\"")?;
            if !res.members_json.is_empty() {
                writer.write(",\"members\":")?;
                writer.write(res.members_json)?;
            }
        }
        StaticCssStrategy::Style => {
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
        StaticCssStrategy::Module => {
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
    Ok(())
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

fn write_raw_json_string(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    s: &str,
) -> Result<()> {
    if s.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\') {
        sink.write("\"")?;
        sink.write(s)?;
        sink.write("\"")
    } else {
        scratch.clear();
        serde_json::to_writer(&mut *scratch, s)
            .map_err(|e| HandlerError::Rendering(e.to_string()))?;
        let text =
            std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
        sink.write(text)?;
        scratch.clear();
        Ok(())
    }
}

/// Request parameters for [`render_static_partial`].
pub struct StaticPartialRequest<'a> {
    pub state: StateRef<'a>,
    pub request_path: &'a str,
    pub inventory_hex: &'a str,
    pub component_bits: &'a [u32],
    pub chain: Vec<StaticChainEntry>,
    pub hydration_reads: Option<&'a super::AotHydrationReads>,
    pub template_cache: &'a StaticTemplateCache,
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
        chain,
        hydration_reads,
        template_cache,
    } = request;
    let client_style_inv = resolve_client_inventory(
        meta.build_id,
        if inventory_hex.is_empty() {
            None
        } else {
            Some(inventory_hex)
        },
    )?;
    let mut needed: Vec<(usize, &StaticComponentMeta)> = Vec::with_capacity(component_bits.len());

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
        needed.push((idx as usize, comp));
        if !full_state {
            match comp.navigation_mode {
                StaticNavigationMode::None if comp.navigation_keys.is_empty() => {}
                StaticNavigationMode::None | StaticNavigationMode::Keys => {
                    nav_keys.extend_from_slice(comp.navigation_keys);
                }
                StaticNavigationMode::All | StaticNavigationMode::Absent => full_state = true,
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
                KeyView::Borrowed(&nav_keys),
                false,
            )?,
            None => None,
        }
    } else {
        None
    };

    // Resolve cache tags and invalidation templates across the chain without
    // allocating a HashMap unless a tag actually contains `{param}` syntax.
    let mut accumulated_params: HashMap<String, String> = HashMap::new();
    let mut resolved_invalidates: Vec<Vec<String>> = Vec::with_capacity(chain.len());
    let mut deduped_tags: Vec<String> = Vec::new();
    let has_any_templates = chain.iter().any(|e| {
        e.node.cache_tags.iter().any(|t| t.contains('{'))
            || e.node.invalidates.iter().any(|t| t.contains('{'))
    });
    for entry in &chain {
        if has_any_templates {
            for (k, v) in &entry.params {
                accumulated_params.insert((*k).to_owned(), v.clone());
            }
        }
        let resolve_slice = |raw: &[&'static str], params: &HashMap<String, String>| {
            if raw.is_empty() {
                return Vec::new();
            }
            if !has_any_templates {
                return raw.iter().map(|s| (*s).to_owned()).collect();
            }
            let owned: Vec<String> = raw.iter().map(|s| (*s).to_owned()).collect();
            resolve_tag_templates(&owned, params)
        };
        for tag in resolve_slice(entry.node.cache_tags, &accumulated_params) {
            if !deduped_tags.contains(&tag) {
                deduped_tags.push(tag);
            }
        }
        resolved_invalidates.push(resolve_slice(entry.node.invalidates, &accumulated_params));
    }

    let (component_styles_json, style_inv_hex) =
        build_partial_component_styles_json(meta, &needed, &client_style_inv)?;

    needed.sort_unstable_by_key(|(_, c)| c.name);
    let cached_templates = if needed.is_empty() {
        &[][..]
    } else {
        template_cache.get_or_init(meta.components)?
    };
    let mut out = String::with_capacity(1024);
    let mut sink = super::StringSink(&mut out);
    let mut scratch = Vec::new();
    let ctx = PartialEmitFields {
        build_id: meta.build_id,
        style_inv_hex: &style_inv_hex,
        component_styles_json: &component_styles_json,
        needed: &needed,
        cached_templates,
        request_path,
        chain: &chain,
        resolved_invalidates: &resolved_invalidates,
        cache_tags: &deduped_tags,
    };

    sink.write("{")?;
    let mut first = true;
    if super::serde_json_preserves_order() {
        emit_partial_fields_insertion_order(&mut sink, &mut scratch, &ctx, &mut first)?;
    } else {
        emit_partial_fields_sorted_order(&mut sink, &mut scratch, &ctx, &mut first)?;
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

struct PartialEmitFields<'a> {
    build_id: &'a str,
    style_inv_hex: &'a str,
    component_styles_json: &'a str,
    needed: &'a [(usize, &'static StaticComponentMeta)],
    cached_templates: &'a [Box<str>],
    request_path: &'a str,
    chain: &'a [StaticChainEntry],
    resolved_invalidates: &'a [Vec<String>],
    cache_tags: &'a [String],
}

fn emit_partial_raw_field(
    sink: &mut super::StringSink<'_>,
    first: &mut bool,
    key: &str,
    raw_json: &str,
) -> Result<()> {
    if !*first {
        sink.write(",")?;
    }
    *first = false;
    sink.write("\"")?;
    sink.write(key)?;
    sink.write("\":")?;
    sink.write(raw_json)
}

fn emit_partial_chain_field(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    first: &mut bool,
    chain: &[StaticChainEntry],
    resolved_invalidates: &[Vec<String>],
) -> Result<()> {
    if !*first {
        sink.write(",")?;
    }
    *first = false;
    sink.write("\"chain\":")?;
    write_static_chain_json_impl(sink, scratch, chain, Some(resolved_invalidates), false)
}

fn emit_partial_fields_sorted_order(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    f: &PartialEmitFields<'_>,
    first: &mut bool,
) -> Result<()> {
    if !f.build_id.is_empty() {
        emit_partial_str_field(sink, scratch, first, "buildId", f.build_id)?;
    }
    if !f.cache_tags.is_empty() {
        emit_partial_json_field(sink, scratch, first, "cacheTags", f.cache_tags)?;
    }
    emit_partial_chain_field(sink, scratch, first, f.chain, f.resolved_invalidates)?;
    emit_partial_raw_field(sink, first, "componentStyles", f.component_styles_json)?;
    emit_partial_str_field(sink, scratch, first, "path", f.request_path)?;
    emit_partial_static_hosts_field(sink, scratch, first, f.needed)?;
    if !f.build_id.is_empty() {
        emit_partial_str_field(sink, scratch, first, "styleInventory", f.style_inv_hex)?;
    }
    emit_partial_legacy_templates_field(sink, scratch, first, f.needed, f.cached_templates)
}

fn emit_partial_fields_insertion_order(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    f: &PartialEmitFields<'_>,
    first: &mut bool,
) -> Result<()> {
    if !f.build_id.is_empty() {
        emit_partial_str_field(sink, scratch, first, "buildId", f.build_id)?;
        emit_partial_str_field(sink, scratch, first, "styleInventory", f.style_inv_hex)?;
    }
    emit_partial_raw_field(sink, first, "componentStyles", f.component_styles_json)?;
    emit_partial_legacy_templates_field(sink, scratch, first, f.needed, f.cached_templates)?;
    emit_partial_static_hosts_field(sink, scratch, first, f.needed)?;
    emit_partial_str_field(sink, scratch, first, "path", f.request_path)?;
    emit_partial_chain_field(sink, scratch, first, f.chain, f.resolved_invalidates)?;
    if !f.cache_tags.is_empty() {
        emit_partial_json_field(sink, scratch, first, "cacheTags", f.cache_tags)?;
    }
    Ok(())
}

fn emit_partial_static_hosts_field(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    first: &mut bool,
    needed: &[(usize, &'static StaticComponentMeta)],
) -> Result<()> {
    if !needed
        .iter()
        .any(|(_, c)| c.ssr_template_json.contains(r#""th":1"#))
    {
        return Ok(());
    }
    if !*first {
        sink.write(",")?;
    }
    *first = false;
    sink.write("\"staticHosts\":[")?;
    let mut first_tag = true;
    for &(_, comp) in needed {
        if !comp.ssr_template_json.contains(r#""th":1"#) {
            continue;
        }
        if !first_tag {
            sink.write(",")?;
        }
        first_tag = false;
        write_raw_json_string(sink, scratch, comp.name)?;
    }
    sink.write("]")
}

fn emit_partial_legacy_templates_field(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    first: &mut bool,
    needed: &[(usize, &'static StaticComponentMeta)],
    cached_templates: &[Box<str>],
) -> Result<()> {
    let has_legacy = needed
        .iter()
        .any(|(_, c)| c.ssr_template_json.is_empty() && !c.legacy_template.is_empty());
    if !has_legacy {
        return Ok(());
    }
    emit_partial_templates_field(sink, scratch, first, needed, cached_templates)
}

fn emit_partial_str_field(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    first: &mut bool,
    key: &str,
    val: &str,
) -> Result<()> {
    if !*first {
        sink.write(",")?;
    }
    *first = false;
    sink.write("\"")?;
    sink.write(key)?;
    sink.write("\":")?;
    write_raw_json_string(sink, scratch, val)
}

fn emit_partial_json_field<T: serde::Serialize + ?Sized>(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    first: &mut bool,
    key: &str,
    val: &T,
) -> Result<()> {
    if !*first {
        sink.write(",")?;
    }
    *first = false;
    sink.write("\"")?;
    sink.write(key)?;
    sink.write("\":")?;
    scratch.clear();
    serde_json::to_writer(&mut *scratch, val)
        .map_err(|e| HandlerError::Rendering(e.to_string()))?;
    let text = std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
    sink.write(text)?;
    scratch.clear();
    Ok(())
}

fn emit_partial_templates_field(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    first: &mut bool,
    needed: &[(usize, &'static StaticComponentMeta)],
    cached_templates: &[Box<str>],
) -> Result<()> {
    if !*first {
        sink.write(",")?;
    }
    *first = false;
    sink.write("\"templates\":{")?;
    let mut first_tmpl = true;
    for &(comp_idx, comp) in needed {
        let Some(cached) = cached_templates.get(comp_idx) else {
            continue;
        };
        if cached.is_empty() {
            continue;
        }
        if !first_tmpl {
            sink.write(",")?;
        }
        first_tmpl = false;
        write_raw_json_string(sink, scratch, comp.name)?;
        sink.write(":")?;
        sink.write(cached)?;
    }
    sink.write("}")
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
        if let Some(obj) = state.as_object() {
            if !obj.has_webui_key() {
                if let Some(raw) = obj.compact_raw_json() {
                    return sink.write(raw);
                }
                return write_serialized_raw(sink, scratch, &state);
            }
            return write_serialized_raw(sink, scratch, &StateWithoutReservedKey { value: state });
        }
        return write_serialized_raw(sink, scratch, &state);
    }

    let Some(obj) = state.as_object() else {
        return sink.write("{}");
    };
    if let Some(events) = narrow_reads {
        events.write_partial_json(scratch, state, KeyView::Borrowed(nav_keys))?;
        let text =
            std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
        sink.write(text)?;
        scratch.clear();
        return Ok(());
    }
    if nav_keys.is_empty() {
        return sink.write("{}");
    }
    if obj.supports_raw_json() {
        return write_tape_partial_object(sink, scratch, obj, nav_keys);
    }
    write_serialized_raw(
        sink,
        scratch,
        &SortedProjectedState {
            obj,
            keys: nav_keys,
        },
    )
}

/// Borrowed serializer that always emits `keys` in sorted allowlist order
/// (matching `route_handler::select_owned_state` even under `serde_json/preserve_order`)
/// without deep-copying selected subtrees into `Value`.
struct SortedProjectedState<'a> {
    obj: StateObjectRef<'a>,
    keys: &'a [&'static str],
}

impl serde::Serialize for SortedProjectedState<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut out = serializer.serialize_map(None)?;
        if let Some(map) = self.obj.as_json_map() {
            for &key in self.keys {
                if key == STATE_INJECT_KEY {
                    continue;
                }
                if let Some(value) = map.get(key) {
                    out.serialize_entry(key, value)?;
                }
            }
            return out.end();
        }
        for &key in self.keys {
            if key == STATE_INJECT_KEY {
                continue;
            }
            if let Some(value) = self.obj.get(key) {
                out.serialize_entry(key, &value)?;
            }
        }
        out.end()
    }
}

fn write_serialized_raw<T: serde::Serialize + ?Sized>(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    value: &T,
) -> Result<()> {
    scratch.clear();
    serde_json::to_writer(&mut *scratch, value)
        .map_err(|e| HandlerError::Rendering(e.to_string()))?;
    let text = std::str::from_utf8(scratch).map_err(|e| HandlerError::Rendering(e.to_string()))?;
    sink.write(text)?;
    scratch.clear();
    Ok(())
}

fn write_tape_partial_object(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    obj: crate::StateObjectRef<'_>,
    keys: &[&str],
) -> Result<()> {
    sink.write("{")?;
    let mut first = true;
    let mut previous = None;
    for &key in keys {
        if key == STATE_INJECT_KEY || previous == Some(key) {
            continue;
        }
        previous = Some(key);
        if let Some((value, raw_opt)) = obj.get_with_raw(key) {
            if !first {
                sink.write(",")?;
            }
            first = false;
            write_raw_json_string(sink, scratch, key)?;
            sink.write(":")?;
            if let Some(raw) = raw_opt {
                sink.write(raw)?;
            } else {
                write_serialized_raw(sink, scratch, &value)?;
            }
        }
    }
    sink.write("}")
}

fn build_partial_component_styles_json(
    meta: &StaticProtocolMeta,
    needed: &[(usize, &StaticComponentMeta)],
    client_inventory: &[u8],
) -> Result<(String, String)> {
    let strategy_wire = meta.css_strategy.wire_name();
    if !meta.has_style_closures {
        return Ok((
            format!("{{\"closures\":{{}},\"resources\":{{}},\"strategy\":\"{strategy_wire}\",\"version\":1}}"),
            String::new(),
        ));
    }

    let mut covered: HashSet<&str> = HashSet::new();
    if meta.has_style_chunks {
        for &(_, comp) in needed {
            if comp.style_closure_uses_chunks {
                for &res_idx in comp.style_closure_units {
                    if let Some(res) = meta.style_resources.get(res_idx as usize) {
                        covered.extend(res.members.iter().copied());
                    }
                }
            }
        }
        if !client_inventory.is_empty() {
            for res in meta.style_resources {
                if res.is_chunk && has_component(client_inventory, res.style_bit) {
                    covered.extend(res.members.iter().copied());
                }
            }
        }
    }

    let mut closures: Vec<(&'static str, Vec<&'static str>)> = Vec::with_capacity(needed.len());
    let mut seen_closures = SmallStrSet::new();
    let mut resource_indices: Vec<u32> = Vec::new();
    let mut seen_res_bits = [0u64; 4];
    let mut style_inv_bits: Vec<u8> = Vec::new();

    for &(_, comp) in needed {
        if comp.is_client_fragment
            && !(comp.client_fragment_entry && !comp.style_closure_units.is_empty())
        {
            continue;
        }
        if !comp.has_style_closure || !seen_closures.insert(comp.name) {
            continue;
        }
        if is_closure_covered(
            comp.style_closure_uses_chunks,
            comp.style_closure_component_tags,
            &covered,
        ) {
            continue;
        }

        let mut ordered: Vec<&'static str> = Vec::with_capacity(comp.style_closure_units.len());
        for &res_idx in comp.style_closure_units {
            let Some(res) = meta.style_resources.get(res_idx as usize) else {
                continue;
            };
            if ordered.contains(&res.name) {
                continue;
            }
            let client_has_it = has_component(client_inventory, res.style_bit);
            if !client_has_it {
                let already_seen = if (res_idx as usize) < 256 {
                    let word = (res_idx / 64) as usize;
                    let mask = 1u64 << (res_idx % 64);
                    let had = (seen_res_bits[word] & mask) != 0;
                    seen_res_bits[word] |= mask;
                    had
                } else {
                    resource_indices.contains(&res_idx)
                };
                if !already_seen {
                    resource_indices.push(res_idx);
                    if !meta.build_id.is_empty() {
                        set_component(&mut style_inv_bits, res.style_bit);
                    }
                }
            }
            ordered.push(res.name);
        }
        closures.push((comp.name, ordered));
    }

    closures.sort_unstable_by_key(|(name, _)| *name);
    resource_indices.sort_unstable_by_key(|&idx| {
        meta.style_resources
            .get(idx as usize)
            .map_or("", |r| r.name)
    });

    let mut json = String::with_capacity(256);
    let mut sink = super::StringSink(&mut json);
    let mut scratch = Vec::new();
    sink.write("{\"closures\":{")?;
    for (idx, (root, names)) in closures.iter().enumerate() {
        if idx > 0 {
            sink.write(",")?;
        }
        write_raw_json_string(&mut sink, &mut scratch, root)?;
        sink.write(":[")?;
        for (u_idx, name) in names.iter().enumerate() {
            if u_idx > 0 {
                sink.write(",")?;
            }
            write_raw_json_string(&mut sink, &mut scratch, name)?;
        }
        sink.write("]")?;
    }
    sink.write("},\"resources\":{")?;
    for (idx, &res_idx) in resource_indices.iter().enumerate() {
        let Some(res) = meta.style_resources.get(res_idx as usize) else {
            continue;
        };
        if idx > 0 {
            sink.write(",")?;
        }
        write_raw_json_string(&mut sink, &mut scratch, res.name)?;
        sink.write(":{")?;
        write_partial_style_resource_entry(&mut sink, &mut scratch, res)?;
        sink.write("}")?;
    }
    sink.write("},\"strategy\":\"")?;
    sink.write(strategy_wire)?;
    sink.write("\",\"version\":1}")?;

    let style_inv_hex = if meta.build_id.is_empty() {
        String::new()
    } else {
        encode_inventory(&style_inv_bits)
    };
    Ok((json, style_inv_hex))
}

fn write_partial_style_resource_entry(
    sink: &mut super::StringSink<'_>,
    scratch: &mut Vec<u8>,
    res: &StaticStyleResourceMeta,
) -> Result<()> {
    match res.css_strategy {
        StaticCssStrategy::Link => {
            sink.write("\"href\":")?;
            write_raw_json_string(sink, scratch, res.resource)?;
            sink.write(",\"kind\":\"link\"")?;
        }
        StaticCssStrategy::Style => {
            sink.write("\"css\":")?;
            write_raw_json_string(sink, scratch, res.resource)?;
            sink.write(",\"kind\":\"style\"")?;
        }
        StaticCssStrategy::Module => {
            sink.write("\"css\":")?;
            write_raw_json_string(sink, scratch, res.resource)?;
            sink.write(",\"kind\":\"module\"")?;
        }
    }
    if res.members.len() > 1 {
        sink.write(",\"members\":[")?;
        for (i, m) in res.members.iter().enumerate() {
            if i > 0 {
                sink.write(",")?;
            }
            write_raw_json_string(sink, scratch, m)?;
        }
        sink.write("]")?;
    }
    if res.css_strategy == StaticCssStrategy::Module {
        sink.write(",\"specifier\":")?;
        write_raw_json_string(sink, scratch, res.name)?;
    }
    Ok(())
}
