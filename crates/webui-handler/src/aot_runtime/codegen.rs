// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time protocol analysis helpers shared with `microsoft-webui-codegen-rust`.
//!
//! Exposing canonical `webui-handler` indexing, escaping, elision, and metadata
//! algorithms here ensures AOT codegen cannot drift from runtime `webui-handler`.

use std::collections::{HashMap, HashSet};

use webui_protocol::{CompactProtocol, WebUIFragmentAttribute, WebUIProtocol};

use crate::route_handler::{
    build_component_index, build_style_escape_and_ineligible_resources, build_style_resource_index,
    collect_reachable_component_order_for_request, has_component,
};
use crate::route_matcher::CompiledRouteIndex;
use crate::{Protocol, Result};

/// Lowered protocol and compiled route index shared across all build-time AOT
/// codegen queries so `WebUIProtocol -> CompactProtocol` runs at most once per
/// build and never swallows lowering errors.
pub struct PreparedCodegenProtocol {
    compact: CompactProtocol,
    route_index: CompiledRouteIndex,
}

impl PreparedCodegenProtocol {
    /// Lower `protocol` once and precompile its route index.
    ///
    /// # Errors
    ///
    /// Returns [`crate::HandlerError::Protocol`] if lowering fails.
    pub fn new(protocol: &WebUIProtocol) -> Result<Self> {
        let compact = CompactProtocol::from_ir(protocol)?;
        let route_index = CompiledRouteIndex::new(&compact);
        Ok(Self {
            compact,
            route_index,
        })
    }

    /// Deterministic component-name → inventory bit-index map.
    #[must_use]
    pub fn component_index(&self) -> HashMap<String, u32> {
        build_component_index(&self.compact)
    }

    /// Live operand positions by server slot for the generated locale preparer.
    pub fn message_masks(&self) -> Result<Box<[u16]>> {
        Ok(self.compact.body.message_masks()?)
    }

    /// Deterministic style-resource → style-inventory bit-index map.
    #[must_use]
    pub fn style_resource_index(&self, comp_index: &HashMap<String, u32>) -> HashMap<String, u32> {
        let idx = build_style_resource_index(&self.compact);
        if idx.is_empty() {
            comp_index.clone()
        } else {
            idx
        }
    }

    /// Compute resources needing `</style` escaping and resources ineligible for `css: null`.
    #[must_use]
    pub fn style_escape_and_ineligible(
        &self,
        style_index: &HashMap<String, u32>,
    ) -> (HashSet<String>, Vec<u8>) {
        let (escape, ineligible) =
            build_style_escape_and_ineligible_resources(&self.compact, style_index);
        (escape, ineligible.into_vec())
    }

    /// Collect static reachable component order for a route-free, lazy-free entry.
    #[must_use]
    pub fn collect_static_reachable_components(&self, entry_id: &str) -> Vec<String> {
        collect_reachable_component_order_for_request(
            &self.compact,
            entry_id,
            "/",
            &self.route_index,
        )
    }

    /// Compute the canonical route chain and reachable components for a concrete
    /// literal `request_path` using the runtime handler's own route planner.
    #[must_use]
    pub fn collect_static_route_plan(
        &self,
        entry_id: &str,
        request_path: &str,
    ) -> PrebakedRoutePlan {
        let reachable = collect_reachable_component_order_for_request(
            &self.compact,
            entry_id,
            request_path,
            &self.route_index,
        );
        let plan = crate::route_handler::collect_route_chain_plan(
            &self.compact,
            entry_id,
            request_path,
            &self.route_index,
        );
        build_prebaked_route_plan(reachable, plan)
    }
}

/// Validate protocol style closures and template JSON identically to `Protocol::from_bytes`.
pub fn validate_protocol(protocol: &WebUIProtocol) -> Result<()> {
    Protocol::new(protocol.clone()).ensure_style_metadata()
}

/// Deterministic component-name → inventory bit-index map.
pub fn component_index(protocol: &WebUIProtocol) -> Result<HashMap<String, u32>> {
    Ok(PreparedCodegenProtocol::new(protocol)?.component_index())
}

/// Deterministic style-resource → style-inventory bit-index map.
pub fn style_resource_index(
    protocol: &WebUIProtocol,
    comp_index: &HashMap<String, u32>,
) -> Result<HashMap<String, u32>> {
    Ok(PreparedCodegenProtocol::new(protocol)?.style_resource_index(comp_index))
}

/// Compute resources needing `</style` escaping and resources ineligible for `css: null`.
pub fn style_escape_and_ineligible(
    protocol: &WebUIProtocol,
    style_index: &HashMap<String, u32>,
) -> Result<(HashSet<String>, Vec<u8>)> {
    Ok(PreparedCodegenProtocol::new(protocol)?.style_escape_and_ineligible(style_index))
}

/// Check whether a bit is set in an ineligible/inventory byte slice.
#[must_use]
pub fn bit_set_in_bytes(bytes: &[u8], index: u32) -> bool {
    has_component(bytes, index)
}

/// Canonical camelCase component prop name for an attribute fragment.
#[must_use]
pub fn component_attr_prop_name(attr: &WebUIFragmentAttribute) -> String {
    let mut name = String::new();
    crate::push_component_attr_name(&mut name, crate::component_attr_source(attr));
    name
}

/// Find the end byte offset of a leading `<!doctype ...>` prefix, if present.
#[must_use]
pub fn doctype_prefix_end(raw: &str) -> Option<usize> {
    crate::doctype_prefix_end(raw)
}

/// Escape `</` to `<\/` inside serialized JSON for `<script>` embedding.
#[must_use]
pub fn escape_script_safe_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut sink = super::StringSink(&mut out);
    let _ = super::write_script_safe_json_str(&mut sink, json);
    out
}

/// Collect static reachable component order for a route-free, lazy-free entry.
pub fn collect_static_reachable_components(
    protocol: &WebUIProtocol,
    entry_id: &str,
) -> Result<Vec<String>> {
    Ok(PreparedCodegenProtocol::new(protocol)?.collect_static_reachable_components(entry_id))
}

/// Precomputed canonical plan for a single pure-literal static route path.
pub struct PrebakedRoutePlan {
    pub reachable: Vec<String>,
    pub chain_json: String,
    pub chain_components: Vec<(String, bool)>,
    pub chain_style_roots: Vec<String>,
}

/// Compute the canonical route chain and reachable components for a concrete
/// literal `request_path` using the runtime handler's own route planner.
pub fn collect_static_route_plan(
    protocol: &WebUIProtocol,
    entry_id: &str,
    request_path: &str,
) -> Result<PrebakedRoutePlan> {
    Ok(PreparedCodegenProtocol::new(protocol)?.collect_static_route_plan(entry_id, request_path))
}

fn build_prebaked_route_plan(
    reachable: Vec<String>,
    plan: crate::route_handler::RouteChainPlan,
) -> PrebakedRoutePlan {
    let chain_components: Vec<(String, bool)> = plan
        .entries
        .iter()
        .zip(plan.document_style_targets.iter())
        .map(|(e, &doc)| (e.component.clone(), doc))
        .collect();
    let mut chain_style_roots = Vec::new();
    for entry in &plan.entries {
        if !entry.component.is_empty() {
            chain_style_roots.push(entry.component.clone());
        }
        if !entry.pending_component.is_empty() {
            chain_style_roots.push(entry.pending_component.clone());
        }
        if !entry.error_component.is_empty() {
            chain_style_roots.push(entry.error_component.clone());
        }
    }
    let chain_json = if plan.entries.is_empty() {
        String::new()
    } else {
        let vals: Vec<serde_json::Value> = plan
            .entries
            .iter()
            .map(crate::route_handler::RouteChainEntry::to_json)
            .collect();
        let raw = serde_json::to_string(&vals).unwrap_or_default();
        escape_script_safe_json(&raw)
    };
    PrebakedRoutePlan {
        reachable,
        chain_json,
        chain_components,
        chain_style_roots,
    }
}

/// Collect MPA safe/excluded route patterns for `entry_id`.
#[must_use]
pub fn collect_mpa_patterns(
    protocol: &WebUIProtocol,
    entry_id: &str,
) -> (Vec<String>, Vec<String>) {
    let patterns = crate::mpa::collect_mpa_route_patterns(protocol, entry_id);
    (patterns.allow, patterns.exclude)
}

/// Precompute component-asset style manifest, pre-rendered links, and Light hrefs.
pub fn collect_component_asset_styles(
    protocol: &WebUIProtocol,
) -> Result<(String, String, Vec<String>)> {
    let runtime_protocol = Protocol::new(protocol.clone());
    let manifest = runtime_protocol
        .component_asset_style_manifest()?
        .to_owned();
    let links = runtime_protocol.component_asset_style_links().to_owned();
    let hrefs = runtime_protocol.component_asset_style_hrefs().to_vec();
    Ok((manifest, links, hrefs))
}

/// Check if a root tag qualifies as a style root for `#webui-data` `componentStyles`.
#[must_use]
pub fn is_style_root(protocol: &WebUIProtocol, root: &str) -> bool {
    protocol.client_fragments.get(root).is_none_or(|fragment| {
        fragment.entry
            && protocol
                .style_closures
                .get(root)
                .is_none_or(|closure| !closure.component_tags.is_empty())
    })
}

/// Check if a component owns a Shadow CSS tree.
#[must_use]
pub fn component_owns_css_tree(component: &str, protocol: &WebUIProtocol) -> bool {
    !protocol.style_closures.is_empty()
        && protocol
            .components
            .get(component)
            .is_some_and(|data| data.uses_shadow_dom)
}

/// Whether `href` is relative to the build asset base (canonical handler rule).
#[must_use]
pub fn is_base_relative(href: &str) -> bool {
    crate::is_base_relative(href)
}

/// One parsed route-path segment produced by the canonical handler template parser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RouteSegment {
    Literal(String),
    Param(String),
    OptionalParam(String),
    Splat(String),
}

/// Parse an authored route path template using the handler's canonical matcher parser.
#[must_use]
pub fn parse_route_segments(template: &str) -> Vec<RouteSegment> {
    crate::route_matcher::parse_template(template)
        .into_iter()
        .map(|seg| match seg {
            crate::route_matcher::SegmentPattern::Literal(v) => RouteSegment::Literal(v),
            crate::route_matcher::SegmentPattern::Param(v) => RouteSegment::Param(v),
            crate::route_matcher::SegmentPattern::OptionalParam(v) => {
                RouteSegment::OptionalParam(v)
            }
            crate::route_matcher::SegmentPattern::Splat(v) => RouteSegment::Splat(v),
        })
        .collect()
}
