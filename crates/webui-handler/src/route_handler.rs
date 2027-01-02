// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Route component inventory management for incremental route rendering.
//!
//! These helpers walk the normal render fragment graph. The request-aware path is
//! route-aware but state-agnostic: it follows the active route chain for the
//! current request path, while conservatively traversing `if`, `for`, and
//! attribute-template edges without evaluating runtime state.

use crate::{route_matcher, route_renderer, HandlerError, RenderOptions, StateSelection};
use route_matcher::CompiledRouteIndex;
#[cfg(feature = "serde-json")]
use serde::ser::SerializeMap;
#[cfg(feature = "serde-json")]
use serde::Serialize;
#[cfg(feature = "serde-json")]
use serde_json::{Map, Value};
use webui_protocol::byte_scan::find_byte2 as memchr2;
use webui_state::write_json_str;

mod event_json;
mod raw_json;
use crate::hydration_reads::{self, ReadSelection};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use webui_protocol::compact::{
    CompactAssetStylePreload, CompactRoute, ATTR_KIND_MASK, ATTR_KIND_TEMPLATE, SIGNAL_FLAG_RAW,
};
#[cfg(feature = "compiler-ir")]
use webui_protocol::WebUIProtocol;
use webui_protocol::{
    CompactComponent, CompactOp, CompactProtocol, CssStrategy, FragId, StateProjectionMode, StrId,
};

fn partition_component_asset_style_preloads(
    protocol: &CompactProtocol,
) -> (Vec<CompactAssetStylePreload>, Vec<CompactAssetStylePreload>) {
    let mut shadow = Vec::new();
    let mut light = Vec::new();
    for &preload in &protocol.asset_style_preloads {
        let root = protocol.str(preload.root);
        if protocol
            .component_by_tag(root)
            .is_some_and(|component| !component.uses_shadow_dom())
        {
            light.push(preload);
        } else {
            shadow.push(preload);
        }
    }
    (shadow, light)
}
use crate::streaming::{ContinuationStatePlan, EntryContinuationPlan};

// ── Protocol Index ──────────────────────────────────────────────────────

/// A decoded compact `WUP2` protocol with reusable deterministic indices.
pub struct Protocol {
    protocol: CompactProtocol,
    style_metadata_error: Option<String>,
    css_strategy_mask: u8,
    tokens_cache: OnceLock<Box<[String]>>,
    message_masks: OnceLock<Result<Box<[u16]>, String>>,
    lazy_index: OnceLock<Option<crate::lazy::LazyIndex>>,
    component_asset_style_manifest: std::result::Result<String, String>,
    component_asset_style_links: String,
    component_asset_style_hrefs: Vec<String>,
    component_index: HashMap<String, u32>,
    /// Dense `CompId -> component_index` mapping (`u32::MAX` when unindexed),
    /// ensuring `render_component_body` stays strictly in `component_index` namespace
    /// for `prepared_shadow_styles` and `rendered_component_bits`.
    comp_to_component_index: Box<[u32]>,
    /// Dense `CompId -> prepared_shadow_styles` slot (`u16::MAX` when absent),
    /// eliminating per-component binary search on native Shadow DOM renders.
    #[cfg(not(target_arch = "wasm32"))]
    comp_to_shadow_style_slot: Box<[u16]>,
    style_resource_index: HashMap<String, u32>,
    style_chunk_index: HashMap<String, u32>,
    has_style_only_inlined: bool,
    has_virtual_repeats: bool,
    style_resources_requiring_escape: HashSet<String>,
    inline_style_source_ineligible: Box<[u8]>,
    prepared_shadow_styles: Box<[PreparedShadowStyle]>,
    component_reachability: OnceLock<ComponentReachabilityIndex>,
    route_index: OnceLock<CompiledRouteIndex>,
    route_reachability_bits: OnceLock<Box<[u8]>>,
    boundary_declarations: OnceLock<BoundaryDeclarationIndex>,
    continuation_state_plans: OnceLock<Box<[OnceLock<EntryContinuationPlan>]>>,
    mpa_route_patterns: OnceLock<Box<[OnceLock<crate::mpa::MpaRoutePatterns>]>>,
    misplaced_streaming_root_openings: OnceLock<bool>,
    #[cfg(feature = "shards")]
    shards: Option<Arc<crate::shards::store::ShardedStore>>,
    #[cfg(feature = "shards")]
    unloaded_directory: Option<Arc<crate::shards::ShardDirectory>>,
}

/// Compile-time hydration classification for a streaming boundary body.
///
/// Precomputed once per protocol so deferred `<template for="wb{id}">` patches
/// that cannot emit `<link>` tags can stream directly to the response writer
/// without heap-buffering their HTML body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BoundaryHydrationClass {
    /// Reachable body has zero components, routes, outlets, or virtual loops.
    StaticScriptless,
    /// Direct inline body unconditionally renders at least one component host.
    StaticInteractive,
    /// Interactivity depends on runtime branches (`<if>`, `<for>`, `<route>`).
    Conditional,
}

/// Build-time identity and fast-path metadata of one streaming boundary declaration.
///
/// Interned once per protocol in a dense declaration-ID slice so a discovered
/// occurrence clones two pointers with O(1) indexing instead of hashing or
/// allocating authored strings on every response.
pub(crate) struct BoundaryDeclaration {
    pub(crate) owner: Arc<str>,
    pub(crate) name: Arc<str>,
    pub(crate) may_emit_link: bool,
    pub(crate) hydration_class: BoundaryHydrationClass,
}

impl Protocol {
    /// Decode `WUP2` binary bytes directly into a reusable runtime protocol.
    ///
    /// # Errors
    ///
    /// Returns a protocol error when `bytes` is not a valid WebUI `WUP2` artifact.
    pub fn from_bytes(bytes: &[u8]) -> std::result::Result<Self, webui_protocol::ProtocolError> {
        let protocol = CompactProtocol::from_bytes(bytes)?;
        if let Some(error) = Self::validate_component_style_metadata(&protocol) {
            return Err(webui_protocol::ProtocolError::Validation(error));
        }
        Ok(Self::new_with_style_metadata(protocol, None))
    }

    /// Decode an owned `WUP2` byte buffer, dropping it immediately after
    /// decoding before constructing runtime indices (key on monotonic WASM heaps).
    ///
    /// # Errors
    ///
    /// Returns a protocol error when `bytes` is not a valid WebUI `WUP2` artifact.
    pub fn from_owned_bytes(
        bytes: Vec<u8>,
    ) -> std::result::Result<Self, webui_protocol::ProtocolError> {
        let protocol = CompactProtocol::from_bytes(&bytes)?;
        drop(bytes);
        if let Some(error) = Self::validate_component_style_metadata(&protocol) {
            return Err(webui_protocol::ProtocolError::Validation(error));
        }
        Ok(Self::new_with_style_metadata(protocol, None))
    }

    /// Create a reusable runtime protocol directly from an already decoded [`CompactProtocol`].
    #[must_use]
    pub fn from_compact(protocol: CompactProtocol) -> Self {
        let style_metadata_error = Self::validate_component_style_metadata(&protocol);
        Self::new_with_style_metadata(protocol, style_metadata_error)
    }

    /// Lower a build-time [`WebUIProtocol`] IR into a reusable runtime [`Protocol`].
    #[cfg(feature = "compiler-ir")]
    #[must_use]
    pub fn new(protocol: WebUIProtocol) -> Self {
        match CompactProtocol::from_ir(&protocol) {
            Ok(compact) => Self::from_compact(compact),
            Err(err) => {
                Self::new_with_style_metadata(CompactProtocol::default(), Some(err.to_string()))
            }
        }
    }

    fn new_with_style_metadata(
        mut protocol: CompactProtocol,
        style_metadata_error: Option<String>,
    ) -> Self {
        let has_preloads = !protocol.asset_style_preloads.is_empty();
        let style_scan = scan_protocol_styles(&protocol, has_preloads);
        let css_strategy_mask = style_scan.css_strategy_mask;
        let has_link_strategy = css_strategy_mask_has(css_strategy_mask, CssStrategy::Link);
        let has_style_strategy = css_strategy_mask_has(css_strategy_mask, CssStrategy::Style);
        let (
            component_asset_style_hrefs,
            component_asset_style_links,
            component_asset_style_manifest,
        ) = {
            let (shadow_preloads, light_preloads) =
                partition_component_asset_style_preloads(&protocol);
            let hrefs = if has_link_strategy {
                crate::collect_component_asset_style_hrefs(&protocol, &light_preloads)
            } else {
                Vec::new()
            };
            let links = crate::serialize_component_asset_style_links(&hrefs);
            let manifest = if has_link_strategy {
                Ok(crate::serialize_component_asset_style_manifest(
                    &protocol,
                    &shadow_preloads,
                ))
            } else {
                Ok(String::new())
            };
            (hrefs, links, manifest)
        };
        let component_index = build_component_index(&protocol);
        let has_style_only_inlined = style_scan.has_style_only_inlined;
        let style_resource_index =
            build_style_resource_index_with_inlined(&protocol, has_style_only_inlined);
        let effective_style_index = if style_resource_index.is_empty() {
            &component_index
        } else {
            &style_resource_index
        };
        let style_resources_requiring_escape = style_scan.style_resources_requiring_escape;
        let inline_style_source_ineligible = if style_scan.ineligible_names.is_empty() {
            Box::default()
        } else {
            let mut ineligible = Vec::new();
            for name in style_scan.ineligible_names {
                if let Some(&index) = effective_style_index.get(name) {
                    set_component(&mut ineligible, index);
                }
            }
            ineligible.into_boxed_slice()
        };
        let prepared_shadow_styles = if style_metadata_error.is_none()
            && (has_link_strategy || has_style_strategy)
            && protocol.style_chunks.is_empty()
        {
            prepare_shadow_styles(
                &protocol,
                &ShadowStylePrepContext {
                    component_index: &component_index,
                    style_resource_index: effective_style_index,
                    style_resources_requiring_escape: &style_resources_requiring_escape,
                    inline_style_source_ineligible: &inline_style_source_ineligible,
                    #[cfg(feature = "shards")]
                    shard_directory: None,
                },
            )
        } else {
            Box::default()
        };
        // Preloads have been materialized into manifest/links/hrefs; drop the
        // raw slices so runtime memory never retains both copies.
        protocol.asset_style_preloads = Box::default();
        protocol.asset_style_hrefs = Box::default();
        let comp_to_component_index: Box<[u32]> = protocol
            .components
            .iter()
            .map(|c| {
                component_index
                    .get(protocol.str(c.tag))
                    .copied()
                    .unwrap_or(u32::MAX)
            })
            .collect();
        #[cfg(not(target_arch = "wasm32"))]
        let comp_to_shadow_style_slot =
            build_comp_to_shadow_style_slot(&comp_to_component_index, &prepared_shadow_styles);
        let style_chunk_index = protocol.style_chunk_index_owned();
        let has_virtual_repeats = !protocol.body.virtual_configs.is_empty();
        Self {
            protocol,
            style_metadata_error,
            css_strategy_mask,
            tokens_cache: OnceLock::new(),
            message_masks: OnceLock::new(),
            lazy_index: OnceLock::new(),
            component_asset_style_manifest,
            component_asset_style_links,
            component_asset_style_hrefs,
            component_index,
            comp_to_component_index,
            #[cfg(not(target_arch = "wasm32"))]
            comp_to_shadow_style_slot,
            style_resource_index,
            style_chunk_index,
            has_style_only_inlined,
            has_virtual_repeats,
            style_resources_requiring_escape,
            inline_style_source_ineligible,
            prepared_shadow_styles,
            component_reachability: OnceLock::new(),
            route_index: OnceLock::new(),
            route_reachability_bits: OnceLock::new(),
            boundary_declarations: OnceLock::new(),
            continuation_state_plans: OnceLock::new(),
            mpa_route_patterns: OnceLock::new(),
            misplaced_streaming_root_openings: OnceLock::new(),
            #[cfg(feature = "shards")]
            shards: None,
            #[cfg(feature = "shards")]
            unloaded_directory: None,
        }
    }

    #[cfg(feature = "shards")]
    pub(crate) fn from_sharded_shell(
        mut protocol: CompactProtocol,
        parts: crate::shards::store::ShardedShellParts,
    ) -> Self {
        let style_metadata_error = Self::validate_sharded_shell_style_metadata(
            &protocol,
            &parts.directory,
            &parts.shell_global_slots,
        );
        let style_scan = scan_protocol_styles_with_declared(
            &protocol,
            !protocol.asset_style_preloads.is_empty(),
            |tag| parts.directory.slot(tag).is_some(),
        );
        let css_strategy_mask = style_scan.css_strategy_mask;
        let has_link_strategy = css_strategy_mask_has(css_strategy_mask, CssStrategy::Link);
        let has_style_strategy = css_strategy_mask_has(css_strategy_mask, CssStrategy::Style);
        let (shadow_preloads, light_preloads) = partition_component_asset_style_preloads(&protocol);
        let component_asset_style_hrefs = if has_link_strategy {
            crate::collect_component_asset_style_hrefs(&protocol, &light_preloads)
        } else {
            Vec::new()
        };
        let component_asset_style_links =
            crate::serialize_component_asset_style_links(&component_asset_style_hrefs);
        let component_asset_style_manifest = if has_link_strategy {
            Ok(crate::serialize_component_asset_style_manifest(
                &protocol,
                &shadow_preloads,
            ))
        } else {
            Ok(String::new())
        };
        let component_index = build_component_index(&protocol);
        let comp_to_component_index: Box<[u32]> = protocol
            .components
            .iter()
            .map(|c| {
                component_index
                    .get(protocol.str(c.tag))
                    .copied()
                    .unwrap_or(u32::MAX)
            })
            .collect();
        let has_style_only_inlined = style_scan.has_style_only_inlined;
        let style_resource_index =
            build_style_resource_index_with_inlined(&protocol, has_style_only_inlined);
        let style_chunk_index = protocol.style_chunk_index_owned();
        let effective_style_index = if style_resource_index.is_empty() {
            &component_index
        } else {
            &style_resource_index
        };
        let style_resources_requiring_escape = style_scan.style_resources_requiring_escape;
        let inline_style_source_ineligible = if style_scan.ineligible_names.is_empty() {
            Box::default()
        } else {
            let mut ineligible = Vec::new();
            for name in style_scan.ineligible_names {
                if let Some(&index) = effective_style_index.get(name) {
                    set_component(&mut ineligible, index);
                }
            }
            ineligible.into_boxed_slice()
        };
        let prepared_shadow_styles = if style_metadata_error.is_none()
            && (has_link_strategy || has_style_strategy)
            && protocol.style_chunks.is_empty()
        {
            prepare_shadow_styles(
                &protocol,
                &ShadowStylePrepContext {
                    component_index: &component_index,
                    style_resource_index: effective_style_index,
                    style_resources_requiring_escape: &style_resources_requiring_escape,
                    inline_style_source_ineligible: &inline_style_source_ineligible,
                    shard_directory: Some(&parts.directory),
                },
            )
        } else {
            Box::default()
        };
        #[cfg(not(target_arch = "wasm32"))]
        let comp_to_shadow_style_slot =
            build_comp_to_shadow_style_slot(&comp_to_component_index, &prepared_shadow_styles);
        protocol.asset_style_preloads = Box::default();
        protocol.asset_style_hrefs = Box::default();
        Self {
            protocol,
            style_metadata_error,
            css_strategy_mask,
            tokens_cache: OnceLock::new(),
            message_masks: OnceLock::new(),
            lazy_index: crate::shards::store::initialized_once_lock(parts.lazy_index),
            component_asset_style_manifest,
            component_asset_style_links,
            component_asset_style_hrefs,
            component_index,
            comp_to_component_index,
            #[cfg(not(target_arch = "wasm32"))]
            comp_to_shadow_style_slot,
            style_resource_index,
            style_chunk_index,
            has_style_only_inlined,
            has_virtual_repeats: parts.has_virtual_repeats,
            style_resources_requiring_escape,
            inline_style_source_ineligible,
            prepared_shadow_styles,
            component_reachability: OnceLock::new(),
            route_index: crate::shards::store::initialized_once_lock(parts.route_index),
            route_reachability_bits: crate::shards::store::initialized_once_lock(
                parts.route_reach_bits,
            ),
            boundary_declarations: crate::shards::store::initialized_once_lock(
                parts.boundary_index,
            ),
            continuation_state_plans: OnceLock::new(),
            mpa_route_patterns: OnceLock::new(),
            misplaced_streaming_root_openings: crate::shards::store::initialized_once_lock(
                parts.misplaced_streaming_root_openings,
            ),
            shards: None,
            unloaded_directory: Some(parts.directory),
        }
    }

    #[cfg(feature = "shards")]
    pub(crate) fn attach_sharded_store(&mut self, store: Arc<crate::shards::store::ShardedStore>) {
        self.shards = Some(store);
    }

    #[cfg(feature = "shards")]
    pub(crate) fn sharded_store(&self) -> Option<&Arc<crate::shards::store::ShardedStore>> {
        self.shards.as_ref()
    }

    /// Decode a route-split [`webui_protocol::ProtocolShell`] binary (`shell.<64-hex>.bin`).
    #[cfg(feature = "shards")]
    pub fn from_shell_bytes(
        bytes: &[u8],
    ) -> std::result::Result<Self, webui_protocol::ProtocolError> {
        crate::shards::store::protocol_from_shell_bytes(bytes)
    }

    /// Construct a sharded [`Protocol`] from an already decoded [`webui_protocol::ProtocolShell`]
    /// (allowing WASM hosts to drop the input byte buffer before index construction).
    #[cfg(feature = "shards")]
    pub fn from_decoded_shell(
        shell: webui_protocol::ProtocolShell,
    ) -> std::result::Result<Self, webui_protocol::ProtocolError> {
        crate::shards::store::protocol_from_decoded_shell(shell)
    }

    /// Whether this protocol was loaded from a route-split shell envelope.
    #[cfg(feature = "shards")]
    #[must_use]
    pub fn is_sharded(&self) -> bool {
        self.shards.is_some()
    }

    /// Opaque content build identity (`"sha256:..."`).
    #[must_use]
    pub fn build_id(&self) -> &str {
        &self.protocol.build_id
    }

    // All languages share the same contract. Keep concurrent cold preparations
    // from rescanning every template or allocating a scratch table per language.
    pub(crate) fn server_message_masks(&self) -> Result<&[u16], HandlerError> {
        #[cfg(feature = "shards")]
        if let Some(store) = &self.shards {
            return Ok(&store.message_masks);
        }
        self.message_masks
            .get_or_init(|| {
                self.protocol
                    .body
                    .message_masks()
                    .map_err(|e| e.to_string())
            })
            .as_deref()
            .map_err(|error| HandlerError::Invariant(error.clone()))
    }

    /// Whether any fragment in this protocol contains a virtualized `<for>`.
    #[inline]
    pub(crate) fn has_virtual_repeats(&self) -> bool {
        self.has_virtual_repeats
    }

    /// Borrow all shard descriptors declared by a sharded shell (empty for monolithic).
    #[cfg(feature = "shards")]
    #[must_use]
    pub fn shard_descriptors(&self) -> Vec<crate::shards::ShardRef<'_>> {
        self.shards
            .as_ref()
            .map_or_else(Vec::new, |store| store.descriptors())
    }

    /// Determine which non-shell shard(s) are not yet resident for `(entry_id, request_path)`
    /// under `mode`, returned in topological dependency order (zero I/O).
    #[cfg(feature = "shards")]
    pub fn missing_shards_for_route(
        &self,
        entry_id: &str,
        request_path: &str,
        mode: crate::shards::ShardPlanMode,
    ) -> Result<Vec<crate::shards::ShardRef<'_>>, HandlerError> {
        let Some(store) = self.shards.as_ref() else {
            return Ok(Vec::new());
        };
        store.missing_shards_for_route(&self.protocol, entry_id, request_path, mode)
    }

    /// Prepare a route in one call: matches the route, atomically reserves its
    /// required shard set, returns numeric missing shard IDs, and captures a
    /// lightweight resident snapshot when ready (zero protocol cloning).
    #[cfg(feature = "shards")]
    pub fn prepare_shard_route(
        self: &Arc<Self>,
        entry_id: &str,
        request_path: &str,
        mode: crate::shards::ShardPlanMode,
    ) -> Result<crate::shards::PreparedShardRoute, HandlerError> {
        let Some(store) = self.shards.as_ref() else {
            return Err(HandlerError::Invariant(
                "prepare_shard_route() requires a Protocol loaded via from_shell_bytes()"
                    .to_string(),
            ));
        };
        store.prepare_route(self, entry_id, request_path, mode)
    }

    /// Verify SHA-256 + directory integrity and load one shard binary (`idempotent`).
    #[cfg(feature = "shards")]
    pub fn load_shard(&self, shard_id: u32, bytes: &[u8]) -> Result<(), HandlerError> {
        let Some(store) = self.shards.as_ref() else {
            return Err(HandlerError::Invariant(
                "load_shard() requires a Protocol loaded via from_shell_bytes()".to_string(),
            ));
        };
        store.load_shard(self, shard_id, bytes)
    }

    /// Evict a resident non-shell shard, returning `true` if it was loaded.
    #[cfg(feature = "shards")]
    pub fn evict_shard(&self, shard_id: u32) -> bool {
        self.shards
            .as_ref()
            .is_some_and(|store| store.evict_shard(shard_id))
    }

    /// Currently resident non-shell shard IDs.
    #[cfg(feature = "shards")]
    #[must_use]
    pub fn loaded_shards(&self) -> Vec<u32> {
        self.shards
            .as_ref()
            .map_or_else(Vec::new, |store| store.loaded_shards())
    }

    /// Configure an optional automatic LRU residency cap on non-shell shards.
    #[cfg(feature = "shards")]
    pub fn set_max_loaded_shards(&self, cap: Option<usize>) {
        if let Some(store) = self.shards.as_ref() {
            store.set_max_loaded_shards(cap);
        }
    }

    #[cfg(feature = "shards")]
    pub(crate) fn snapshot_for_route(
        &self,
        entry_id: &str,
        request_path: &str,
        mode: crate::shards::ShardPlanMode,
    ) -> Result<Option<crate::shards::store::ResidentSnapshot>, HandlerError> {
        let Some(store) = self.shards.as_ref() else {
            return Ok(None);
        };
        store
            .snapshot_for_route(&self.protocol, entry_id, request_path, mode)
            .map(Some)
    }

    #[cfg(feature = "shards")]
    #[cold]
    #[inline(never)]
    pub(crate) fn upgrade_missing_fragment_error(&self, err: HandlerError) -> HandlerError {
        let HandlerError::MissingFragment(ref id) = err else {
            return err;
        };
        let Some(dir) = self.unloaded_directory.as_ref() else {
            return err;
        };
        let Some(slot) = dir.slot(id) else {
            return err;
        };
        let owner = dir.locations[slot as usize].owner;
        if owner == 0 {
            return err;
        }
        let (shard_name, href) = owner
            .checked_sub(1)
            .and_then(|idx| dir.descriptors.get(idx as usize))
            .map_or_else(
                || (format!("shard-{owner}"), String::new()),
                |d| (d.name.clone(), d.href.clone()),
            );
        HandlerError::MissingShard(Box::new(crate::shards::MissingShardError {
            shard_id: owner,
            shard_name,
            href,
            fragment_id: id.clone(),
        }))
    }

    pub(crate) fn protocol(&self) -> &CompactProtocol {
        &self.protocol
    }

    #[inline]
    pub(crate) fn comp_to_component_index(&self) -> &[u32] {
        &self.comp_to_component_index
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn comp_to_shadow_style_slot(&self) -> &[u16] {
        &self.comp_to_shadow_style_slot
    }

    #[inline]
    pub(crate) fn style_chunk_index(&self) -> &HashMap<String, u32> {
        &self.style_chunk_index
    }

    pub(crate) fn ensure_style_metadata(&self) -> Result<(), HandlerError> {
        self.style_metadata_error
            .as_ref()
            .map_or(Ok(()), |error| Err(HandlerError::Invariant(error.clone())))
    }

    pub(crate) fn css_strategy_mask(&self) -> u8 {
        self.css_strategy_mask
    }

    pub(crate) fn check_streaming_root_openings(&self) -> bool {
        *self
            .misplaced_streaming_root_openings
            .get_or_init(|| crate::streaming::has_misplaced_streaming_root_openings(&self.protocol))
    }

    #[inline]
    pub(crate) fn lazy_index(&self) -> Option<&crate::lazy::LazyIndex> {
        if let Some(index) = self.lazy_index.get() {
            return index.as_ref();
        }
        self.init_lazy_index_cold()
    }

    #[cold]
    #[inline(never)]
    fn init_lazy_index_cold(&self) -> Option<&crate::lazy::LazyIndex> {
        self.lazy_index
            .get_or_init(|| crate::lazy::LazyIndex::new(&self.protocol))
            .as_ref()
    }

    pub(crate) fn component_asset_style_manifest(&self) -> Result<&str, HandlerError> {
        match &self.component_asset_style_manifest {
            Ok(manifest) => Ok(manifest),
            Err(message) => Err(HandlerError::Rendering(message.clone())),
        }
    }

    pub(crate) fn component_asset_style_links(&self) -> &str {
        &self.component_asset_style_links
    }

    /// Hrefs behind [`Self::component_asset_style_links`], for renders that
    /// prefix them with an asset base.
    pub(crate) fn component_asset_style_hrefs(&self) -> &[String] {
        &self.component_asset_style_hrefs
    }

    pub(crate) fn component_index(&self) -> &HashMap<String, u32> {
        &self.component_index
    }

    pub(crate) fn style_resource_index(&self) -> &HashMap<String, u32> {
        if self.style_resource_index.is_empty() {
            &self.component_index
        } else {
            &self.style_resource_index
        }
    }

    #[inline]
    pub(crate) fn has_style_only_inlined(&self) -> bool {
        self.has_style_only_inlined
    }

    pub(crate) fn style_resources_requiring_escape(&self) -> &HashSet<String> {
        &self.style_resources_requiring_escape
    }

    pub(crate) fn inline_style_source_ineligible(&self) -> &[u8] {
        &self.inline_style_source_ineligible
    }

    pub(crate) fn prepared_shadow_styles(&self) -> &[PreparedShadowStyle] {
        &self.prepared_shadow_styles
    }

    pub(crate) fn component_reachability(&self) -> &ComponentReachabilityIndex {
        self.component_reachability.get_or_init(|| {
            #[cfg(feature = "shards")]
            if let Some(dir) = self.unloaded_directory.as_ref() {
                return ComponentReachabilityIndex::new_from_directory(
                    &self.protocol,
                    dir,
                    &self.component_index,
                );
            }
            ComponentReachabilityIndex::new(&self.protocol, &self.component_index)
        })
    }

    #[inline]
    pub(crate) fn route_index(&self) -> &CompiledRouteIndex {
        if let Some(index) = self.route_index.get() {
            return index;
        }
        self.init_route_index_cold()
    }

    #[cold]
    #[inline(never)]
    fn init_route_index_cold(&self) -> &CompiledRouteIndex {
        self.route_index
            .get_or_init(|| CompiledRouteIndex::new(&self.protocol))
    }

    /// Borrow the memoized protocol-wide bitset of fragment slots that can
    /// statically reach at least one `<route>` fragment.
    pub(crate) fn route_reachability_bits(&self) -> &[u8] {
        self.route_reachability_bits
            .get_or_init(|| crate::streaming::build_route_reachability_bits(self))
    }

    /// Resolve a compiled named fragment root ID to its dense slot.
    pub(crate) fn fragment_slot(&self, id: &str) -> Option<u32> {
        #[cfg(feature = "shards")]
        if let Some(dir) = self.unloaded_directory.as_ref() {
            return dir.slot(id);
        }
        self.protocol.named_root(id).map(|fid| fid.0)
    }

    /// Borrow the compiled named fragment ID for a dense slot (when named).
    pub(crate) fn fragment_id(&self, slot: u32) -> Option<&str> {
        #[cfg(feature = "shards")]
        if let Some(dir) = self.unloaded_directory.as_ref() {
            return dir.slot_name(FragId(slot));
        }
        self.protocol.slot_name(FragId(slot))
    }

    /// Number of compiled fragment records in this protocol.
    pub(crate) fn fragment_count(&self) -> usize {
        #[cfg(feature = "shards")]
        if let Some(dir) = self.unloaded_directory.as_ref() {
            return dir.locations.len();
        }
        self.protocol.body.slot_count()
    }

    /// Borrow the interned identity of one build-time boundary declaration.
    ///
    /// The table is built on first streaming use and shared by every later
    /// response, so discovering an occurrence never re-allocates the authored
    /// owner or name.
    #[inline]
    pub(crate) fn boundary_declaration(&self, declaration_id: u32) -> Option<&BoundaryDeclaration> {
        let index = self.boundary_declarations.get_or_init(|| {
            build_boundary_declarations(
                &self.protocol,
                css_strategy_mask_has(self.css_strategy_mask, CssStrategy::Link),
            )
        });
        index.get(declaration_id)
    }

    /// Resolve the memoized continuation projection surface for `(entry_id, request_path)`.
    ///
    /// Route-free entries use a lock-free `OnceLock` static plan with zero
    /// route matching or locking per response. Routed entries scope the plan to
    /// the matched route chain for `request_path` and cache plans by static
    /// matched-route signature with bounded Clock eviction so parameterized
    /// paths share one cached plan.
    #[cfg(test)]
    pub(crate) fn continuation_state_plan(
        &self,
        entry_id: &str,
        request_path: &str,
    ) -> Result<Arc<ContinuationStatePlan>, HandlerError> {
        let slot = self
            .fragment_slot(entry_id)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        self.continuation_state_plan_at_slot(entry_id, slot, request_path)
    }

    pub(crate) fn continuation_state_plan_at_slot(
        &self,
        entry_id: &str,
        slot: u32,
        request_path: &str,
    ) -> Result<Arc<ContinuationStatePlan>, HandlerError> {
        let index = usize::try_from(slot).map_err(|_| {
            HandlerError::Invariant("continuation plan slot does not fit usize".to_string())
        })?;
        let plans = self.continuation_state_plans.get_or_init(|| {
            (0..self.fragment_count())
                .map(|_| OnceLock::new())
                .collect()
        });
        let cell = plans
            .get(index)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        let entry_plan = cell.get_or_init(|| EntryContinuationPlan::new(self, entry_id, slot));
        entry_plan.resolve_for_request(self, entry_id, slot, request_path)
    }

    /// Borrow memoized MPA safe/excluded `<route>` patterns for `entry_id`.
    ///
    /// Computed at most once per entry for the lifetime of this [`Protocol`];
    /// protocols that never enable MPA navigation allocate nothing.
    #[cold]
    #[inline(never)]
    pub(crate) fn mpa_route_patterns(
        &self,
        entry_id: &str,
    ) -> Option<&crate::mpa::MpaRoutePatterns> {
        let slot = self.fragment_slot(entry_id)?;
        let index = usize::try_from(slot).ok()?;
        let table = self.mpa_route_patterns.get_or_init(|| {
            (0..self.fragment_count())
                .map(|_| OnceLock::new())
                .collect()
        });
        let cell = table.get(index)?;
        Some(cell.get_or_init(|| {
            #[cfg(feature = "shards")]
            if let Some(store) = self.sharded_store() {
                return crate::mpa::collect_mpa_route_patterns_from_directory(
                    &store.directory,
                    &self.protocol,
                    entry_id,
                );
            }
            crate::mpa::collect_mpa_route_patterns_compact(&self.protocol, FragId(slot))
        }))
    }

    /// Borrow the build-time CSS token list (materialized lazily on first call).
    #[must_use]
    pub fn tokens(&self) -> &[String] {
        self.tokens_cache.get_or_init(|| {
            self.protocol
                .tokens
                .iter()
                .map(|&id| self.protocol.str(id).to_owned())
                .collect()
        })
    }

    /// Whether `id` names a fragment root in this protocol.
    #[doc(hidden)]
    #[must_use]
    pub fn has_fragment(&self, id: &str) -> bool {
        self.fragment_slot(id).is_some()
    }

    /// Produce a complete partial-navigation response from serialized state.
    ///
    /// This variant validates serialized host input while borrowing selected raw
    /// values into the response. Rust callers that already own parsed state
    /// should use [`Self::render_partial`] instead.
    pub fn render_partial_json(
        &self,
        state_json: &str,
        entry_id: &str,
        request_path: &str,
        inventory_hex: &str,
    ) -> Result<String, HandlerError> {
        self.render_partial_json_with_options(
            state_json,
            &RenderOptions::new(entry_id, request_path).with_style_inventory(inventory_hex),
        )
    }

    /// Render partial JSON using the entry, path, style inventory and the
    /// document's prepared locale. HTML injections do not apply.
    pub fn render_partial_json_with_options(
        &self,
        state_json: &str,
        options: &RenderOptions<'_>,
    ) -> Result<String, HandlerError> {
        #[cfg(feature = "shards")]
        if let Some(snap) = self.snapshot_for_route(
            options.entry_id,
            options.request_path,
            crate::shards::ShardPlanMode::Buffered,
        )? {
            return self.render_partial_json_with_snapshot(state_json, options, &snap);
        }
        self.render_partial_json_inner(
            state_json,
            options,
            #[cfg(feature = "shards")]
            None,
        )
    }

    #[cfg(feature = "shards")]
    pub(crate) fn render_partial_json_with_snapshot(
        &self,
        state_json: &str,
        options: &RenderOptions<'_>,
        snapshot: &crate::shards::store::ResidentSnapshot,
    ) -> Result<String, HandlerError> {
        self.render_partial_json_inner(state_json, options, Some(snapshot))
            .map_err(|err| self.upgrade_missing_fragment_error(err))
    }

    fn render_partial_json_inner(
        &self,
        state_json: &str,
        options: &RenderOptions<'_>,
        #[cfg(feature = "shards")] resident: Option<&crate::shards::store::ResidentSnapshot>,
    ) -> Result<String, HandlerError> {
        self.ensure_style_metadata()?;
        self.check_locale(options.locale_pack)?;
        let (entry_id, request_path) = (options.entry_id, options.request_path);
        let inventory_hex = options.style_inventory.unwrap_or("");
        if let Some(lazy_index) = self.lazy_index().filter(|index| {
            self.fragment_slot(entry_id)
                .is_some_and(|slot| index.relevant(slot as usize, false))
        }) {
            return webui_state::with_thread_local_tape(state_json, |tape| {
                let active = crate::lazy::select(crate::lazy::SelectionInput {
                    protocol: self.protocol(),
                    #[cfg(feature = "shards")]
                    resident,
                    index: lazy_index,
                    state: tape.root(),
                    locale_pack: options.locale_pack,
                    entry: entry_id,
                    request_path,
                    routes: self.route_index(),
                })?;
                #[cfg(feature = "shards")]
                let mut index = self.request_index_with_resident(resident);
                #[cfg(not(feature = "shards"))]
                let mut index = self.request_index();
                index.active_lazy = Some(&active);
                let (response, state_selection, _) = render_partial_indexed_with_state(
                    self.protocol(),
                    entry_id,
                    request_path,
                    inventory_hex,
                    &mut index,
                )?;
                serialize_partial_response(&response, state_json, &state_selection)
            })
            .unwrap_or_else(|error| Err(invalid_state_json(&error.to_string())));
        }
        #[cfg(feature = "shards")]
        let mut index = self.request_index_with_resident(resident);
        #[cfg(not(feature = "shards"))]
        let mut index = self.request_index();
        let (response, state_selection, _) = render_partial_indexed_with_state(
            self.protocol(),
            entry_id,
            request_path,
            inventory_hex,
            &mut index,
        )?;
        serialize_partial_response(&response, state_json, &state_selection)
    }

    /// Produce a complete partial-navigation response from parsed state.
    ///
    /// This ownership-taking variant moves selected values into the response
    /// instead of serializing and reparsing the complete state tree. Use it when
    /// the caller already owns a [`serde_json::Value`] for the request.
    #[cfg(feature = "serde-json")]
    pub fn render_partial(
        &self,
        state: Value,
        entry_id: &str,
        request_path: &str,
        inventory_hex: &str,
    ) -> Result<String, HandlerError> {
        self.render_partial_with_options(
            state,
            &RenderOptions::new(entry_id, request_path).with_style_inventory(inventory_hex),
        )
    }

    /// Render parsed state as partial JSON using the same options as
    /// [`Self::prepare_partial_with_options`].
    #[cfg(feature = "serde-json")]
    pub fn render_partial_with_options(
        &self,
        state: Value,
        options: &RenderOptions<'_>,
    ) -> Result<String, HandlerError> {
        let response = self.prepare_partial_with_options(state, options)?;
        serde_json::to_string(&response)
            .map_err(|error| partial_serialize_error(&error.to_string()))
    }

    #[cfg(all(feature = "shards", feature = "serde-json"))]
    pub(crate) fn render_partial_with_snapshot(
        &self,
        state: Value,
        options: &RenderOptions<'_>,
        snapshot: &crate::shards::store::ResidentSnapshot,
    ) -> Result<String, HandlerError> {
        let response = self.prepare_partial_with_snapshot(state, options, snapshot)?;
        serde_json::to_string(&response)
            .map_err(|error| partial_serialize_error(&error.to_string()))
    }

    /// Prepare a serializable partial-navigation response with projected state.
    ///
    /// Moves compiler-selected values from the caller's owned state without
    /// cloning the state tree. Unknown component surfaces retain full state for
    /// correctness; reserved host injection state is excluded in either case.
    /// The response includes [`PartialNavigation::is_match`] so hosts can decide
    /// their HTTP status before serializing directly to their output buffer.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid compiled style metadata or client inventory.
    #[cfg(feature = "serde-json")]
    #[must_use = "handle preparation errors before serializing the navigation response"]
    pub fn prepare_partial(
        &self,
        state: Value,
        entry_id: &str,
        request_path: &str,
        inventory_hex: &str,
    ) -> Result<PartialNavigation, HandlerError> {
        self.prepare_partial_with_options(
            state,
            &RenderOptions::new(entry_id, request_path).with_style_inventory(inventory_hex),
        )
    }

    /// Prepare a partial using the entry, path, style inventory and fixed locale.
    /// Only lazy-region selection reads translations; the client never receives the pack.
    #[cfg(feature = "serde-json")]
    pub fn prepare_partial_with_options(
        &self,
        state: Value,
        options: &RenderOptions<'_>,
    ) -> Result<PartialNavigation, HandlerError> {
        #[cfg(feature = "shards")]
        if let Some(snap) = self.snapshot_for_route(
            options.entry_id,
            options.request_path,
            crate::shards::ShardPlanMode::Buffered,
        )? {
            return self.prepare_partial_with_snapshot(state, options, &snap);
        }
        self.prepare_partial_inner(
            state,
            options,
            #[cfg(feature = "shards")]
            None,
        )
    }

    #[cfg(all(feature = "shards", feature = "serde-json"))]
    pub(crate) fn prepare_partial_with_snapshot(
        &self,
        state: Value,
        options: &RenderOptions<'_>,
        snapshot: &crate::shards::store::ResidentSnapshot,
    ) -> Result<PartialNavigation, HandlerError> {
        self.prepare_partial_inner(state, options, Some(snapshot))
            .map_err(|err| self.upgrade_missing_fragment_error(err))
    }

    #[cfg(feature = "serde-json")]
    fn prepare_partial_inner(
        &self,
        state: Value,
        options: &RenderOptions<'_>,
        #[cfg(feature = "shards")] resident: Option<&crate::shards::store::ResidentSnapshot>,
    ) -> Result<PartialNavigation, HandlerError> {
        self.ensure_style_metadata()?;
        let (entry_id, request_path) = (options.entry_id, options.request_path);
        let inventory_hex = options.style_inventory.unwrap_or("");
        let root = webui_state::StateSource::as_state_ref(&state);
        self.check_locale(options.locale_pack)?;
        crate::i18n::reject_state_pack(root)?;
        let active = self
            .lazy_index()
            .map(|index| {
                let res = crate::lazy::select(crate::lazy::SelectionInput {
                    protocol: self.protocol(),
                    #[cfg(feature = "shards")]
                    resident,
                    index,
                    state: root,
                    locale_pack: options.locale_pack,
                    entry: entry_id,
                    request_path,
                    routes: self.route_index(),
                });
                #[cfg(feature = "shards")]
                let res = res.map_err(|err| self.upgrade_missing_fragment_error(err));
                res
            })
            .transpose()?;
        #[cfg(feature = "shards")]
        let mut index = self.request_index_with_resident(resident);
        #[cfg(not(feature = "shards"))]
        let mut index = self.request_index();
        index.active_lazy = active.as_ref();
        let (response, state_selection, matched) = render_partial_indexed_with_state(
            self.protocol(),
            entry_id,
            request_path,
            inventory_hex,
            &mut index,
        )?;
        let asset_base = match crate::StateInject::resolve(root) {
            Ok(inject) => PartialAssetBase::Effective(
                inject
                    .effective_asset_base(self.protocol())
                    .map(str::to_owned),
            ),
            Err(_) => PartialAssetBase::InvalidRequestOverride,
        };
        let state = select_owned_state(state, &state_selection)?;
        let response = PartialResponseWithState {
            response: response.into_serde_map(),
            state,
        };
        Ok(PartialNavigation {
            response,
            matched,
            asset_base,
        })
    }

    /// Test route existence using the compiled route matcher, without rendering
    /// component assets or serializing state.
    #[must_use]
    pub fn matches_route(&self, entry_id: &str, request_path: &str) -> bool {
        let chain =
            collect_route_chain_plan(self.protocol(), entry_id, request_path, self.route_index());
        route_chain_matches(&chain.entries, request_path)
    }

    fn validate_style_closures_table(protocol: &CompactProtocol) -> Option<String> {
        if protocol.style_closures.is_empty() {
            let requires_closures = protocol.components.iter().any(|component| {
                protocol.component_style_resource(component).0.is_some()
                    || component.uses_shadow_dom()
            });
            if requires_closures {
                return Some(
                    "component style closure metadata is required by this protocol".to_string(),
                );
            }
            return None;
        }
        let mut seen_resources = HashSet::new();
        for closure in &protocol.style_closures {
            let root = protocol.str(closure.root);
            let tags = protocol.style_closure_tags(closure);
            seen_resources.clear();
            seen_resources.reserve(tags.len());
            for &tag_id in tags {
                let tag = protocol.str(tag_id);
                if !seen_resources.insert(tag) {
                    return Some(format!(
                        "component style closure `{root}` contains duplicate resource `{tag}`"
                    ));
                }
                if protocol.component_style_resource_by_tag(tag).is_none() {
                    return Some(format!(
                        "component style closure `{root}` references missing resource `{tag}`"
                    ));
                }
            }
        }
        None
    }

    fn validate_component_style_metadata(protocol: &CompactProtocol) -> Option<String> {
        if let Some(error) = Self::validate_style_closures_table(protocol) {
            return Some(error);
        }
        if protocol.style_closures.is_empty() {
            return None;
        }
        validate_body_shadow_style_hooks(protocol, &protocol.body, |local_slot| {
            let slot_id = u32::try_from(local_slot).unwrap_or(u32::MAX);
            protocol.slot_name(FragId(slot_id))
        })
    }

    #[cfg(feature = "shards")]
    fn validate_sharded_shell_style_metadata(
        protocol: &CompactProtocol,
        directory: &crate::shards::ShardDirectory,
        shell_global_slots: &[u32],
    ) -> Option<String> {
        if let Some(error) = Self::validate_style_closures_table(protocol) {
            return Some(error);
        }
        if protocol.style_closures.is_empty() {
            return None;
        }
        for component in &protocol.components {
            if !component.uses_shadow_dom() {
                continue;
            }
            let tag = protocol.str(component.tag);
            if directory.slot(tag).is_some() && protocol.style_closure(tag).is_none() {
                return Some(format!(
                    "component style closure metadata is missing Shadow root `{tag}`"
                ));
            }
        }
        validate_body_shadow_style_hooks(protocol, &protocol.body, |local_slot| {
            let global_slot = *shell_global_slots.get(local_slot)?;
            directory.slot_name(FragId(global_slot))
        })
    }

    #[cfg(test)]
    fn render_partial_metadata(
        &self,
        entry_id: &str,
        request_path: &str,
        inventory_hex: &str,
    ) -> Result<Value, HandlerError> {
        self.ensure_style_metadata()?;
        let mut index = self.request_index();
        render_partial_indexed(
            self.protocol(),
            entry_id,
            request_path,
            inventory_hex,
            &mut index,
        )
    }

    #[cfg_attr(feature = "shards", allow(dead_code))]
    fn request_index(&self) -> RequestProtocolIndex<'_> {
        RequestProtocolIndex {
            style_resource_index: self.style_resource_index(),
            style_chunk_index: self.style_chunk_index(),
            route_index: self.route_index(),
            active_lazy: None,
            #[cfg(feature = "shards")]
            resident: None,
        }
    }

    #[cfg(feature = "shards")]
    fn request_index_with_resident<'a>(
        &'a self,
        resident: Option<&'a crate::shards::store::ResidentSnapshot>,
    ) -> RequestProtocolIndex<'a> {
        RequestProtocolIndex {
            style_resource_index: self.style_resource_index(),
            style_chunk_index: self.style_chunk_index(),
            route_index: self.route_index(),
            active_lazy: None,
            resident,
        }
    }
}

/// Pre-computed index for a protocol, caching expensive lookups.
///
/// The component bit-index map is deterministic for a given protocol. The
/// route index and template metadata cache support test callers that create and
/// reuse a standalone index directly.
#[cfg(test)]
struct ProtocolIndex {
    /// Component name → bit index for inventory tracking.
    pub component_index: HashMap<String, u32>,
    /// Authored route template patterns compiled once.
    pub route_index: CompiledRouteIndex,
    style_resource_index: HashMap<String, u32>,
    style_chunk_index: HashMap<String, u32>,
}

struct ComponentAssets<'a> {
    component_styles: BorrowedComponentStyleDelta<'a>,
    templates: Vec<(&'a str, &'a str)>,
    static_hosts: Vec<&'a str>,
}

/// Build the versioned, tree-local component style metadata for the requested
/// roots.
#[cfg(all(test, feature = "serde-json"))]
pub(crate) fn collect_component_styles<'a>(
    protocol: &CompactProtocol,
    roots: impl IntoIterator<Item = &'a str>,
) -> Result<Value, HandlerError> {
    collect_component_styles_inner(protocol, roots, None)
}

#[derive(Clone, Copy)]
struct StyleInventoryView<'a> {
    bits: &'a [u8],
    index: &'a HashMap<String, u32>,
    chunks_are_indexed: bool,
}

impl StyleInventoryView<'_> {
    fn contains_component(self, tag: &str) -> bool {
        self.index
            .get(tag)
            .is_some_and(|&index| has_component(self.bits, index))
    }

    fn contains_chunk(self, name: &str) -> bool {
        self.chunks_are_indexed && self.contains_component(name)
    }
}

#[cfg(all(test, feature = "serde-json"))]
pub(crate) fn collect_component_style_delta<'a>(
    protocol: &CompactProtocol,
    roots: impl IntoIterator<Item = &'a str>,
    style_inventory: &[u8],
    style_resource_index: &HashMap<String, u32>,
) -> Result<Value, HandlerError> {
    collect_component_styles_inner(
        protocol,
        roots,
        Some(StyleInventoryView {
            bits: style_inventory,
            index: style_resource_index,
            chunks_are_indexed: true,
        }),
    )
}

pub(crate) struct BorrowedComponentStyleDelta<'a> {
    strategy: webui_protocol::CssStrategy,
    resources: Vec<BorrowedStyleResource<'a>>,
    closures: Vec<BorrowedStyleClosure<'a>>,
    ordered: Vec<&'a str>,
}

struct BorrowedStyleResource<'a> {
    name: &'a str,
    strategy: webui_protocol::CssStrategy,
    resource: Option<&'a str>,
    members: Option<(&'a CompactProtocol, &'a [StrId])>,
}

#[cfg(feature = "serde-json")]
struct BorrowedMemberTags<'a> {
    protocol: &'a CompactProtocol,
    ids: &'a [StrId],
}

#[cfg(feature = "serde-json")]
impl Serialize for BorrowedMemberTags<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.ids.len()))?;
        for &id in self.ids {
            seq.serialize_element(self.protocol.str(id))?;
        }
        seq.end()
    }
}

struct BorrowedStyleClosure<'a> {
    root: &'a str,
    start: usize,
    end: usize,
}

impl<'a> BorrowedComponentStyleDelta<'a> {
    fn empty(strategy: webui_protocol::CssStrategy) -> Self {
        Self {
            strategy,
            resources: Vec::new(),
            closures: Vec::new(),
            ordered: Vec::new(),
        }
    }

    pub(crate) fn resource_names(&self) -> impl Iterator<Item = &str> {
        self.resources.iter().map(|resource| resource.name)
    }

    /// Whether the delta registers at least one new style resource.
    pub(crate) fn has_resources(&self) -> bool {
        !self.resources.is_empty()
    }

    /// Whether the delta carries no style resources or closures.
    pub(crate) fn is_empty(&self) -> bool {
        self.resources.is_empty() && self.closures.is_empty()
    }

    pub(crate) fn refer_to_inline_sources(
        &mut self,
        sources: &[u8],
        style_resource_index: &HashMap<String, u32>,
    ) {
        if sources.is_empty() {
            return;
        }
        for resource in &mut self.resources {
            if resource.strategy == CssStrategy::Style
                && resource.resource.is_some()
                && style_resource_index
                    .get(resource.name)
                    .is_some_and(|&index| has_component(sources, index))
            {
                resource.resource = None;
            }
        }
    }

    /// The `href` of every link resource the delta registers, in the order
    /// its serialized closures first name them.
    #[cfg(feature = "packs")]
    pub(crate) fn link_hrefs(&self) -> Vec<&'a str> {
        if self.resources.is_empty() {
            return Vec::new();
        }
        let mut listed = vec![false; self.resources.len()];
        let mut hrefs = Vec::with_capacity(self.resources.len());
        for closure in &self.closures {
            for name in &self.ordered[closure.start..closure.end] {
                // Resources are sorted by their unique names.
                let Ok(index) = self
                    .resources
                    .binary_search_by(|resource| resource.name.cmp(name))
                else {
                    continue;
                };
                if !std::mem::replace(&mut listed[index], true)
                    && self.resources[index].strategy == webui_protocol::CssStrategy::Link
                {
                    if let Some(href) = self.resources[index].resource {
                        hrefs.push(href);
                    }
                }
            }
        }
        hrefs
    }
}

impl BorrowedComponentStyleDelta<'_> {
    /// Serialize this component style delta directly as canonical compact JSON
    /// into `out` without `serde::Serialize` monomorphization.
    pub(crate) fn write_json(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(br#"{"closures":{"#);
        for (idx, closure) in self.closures.iter().enumerate() {
            if idx > 0 {
                out.push(b',');
            }
            write_json_str(out, closure.root);
            out.extend_from_slice(b":[");
            for (item_idx, &name) in self.ordered[closure.start..closure.end].iter().enumerate() {
                if item_idx > 0 {
                    out.push(b',');
                }
                write_json_str(out, name);
            }
            out.push(b']');
        }
        out.extend_from_slice(br#"},"resources":{"#);
        for (idx, resource) in self.resources.iter().enumerate() {
            if idx > 0 {
                out.push(b',');
            }
            write_json_str(out, resource.name);
            out.push(b':');
            write_borrowed_style_resource_json(out, resource);
        }
        out.extend_from_slice(br#"},"strategy":"#);
        write_json_str(out, self.strategy.wire_name());
        out.extend_from_slice(br#","version":1}"#);
    }

    #[cfg(feature = "serde-json")]
    fn to_serde_value(&self) -> Value {
        let mut closures = Map::with_capacity(self.closures.len());
        for closure in &self.closures {
            closures.insert(
                closure.root.to_owned(),
                Value::Array(
                    self.ordered[closure.start..closure.end]
                        .iter()
                        .map(|&name| Value::String(name.to_owned()))
                        .collect(),
                ),
            );
        }
        let mut resources = Map::with_capacity(self.resources.len());
        for resource in &self.resources {
            let mut entry = Map::with_capacity(4);
            let value = match resource.resource {
                Some(s) => Value::String(s.to_owned()),
                None => Value::Null,
            };
            match resource.strategy {
                CssStrategy::Link => {
                    entry.insert("href".into(), value);
                    entry.insert("kind".into(), Value::String("link".into()));
                }
                CssStrategy::Style => {
                    entry.insert("css".into(), value);
                    entry.insert("kind".into(), Value::String("style".into()));
                }
                CssStrategy::Module => {
                    entry.insert("css".into(), value);
                    entry.insert("kind".into(), Value::String("module".into()));
                }
            }
            if let Some((proto, members)) = resource.members {
                entry.insert(
                    "members".into(),
                    Value::Array(
                        members
                            .iter()
                            .map(|&id| Value::String(proto.str(id).to_owned()))
                            .collect(),
                    ),
                );
            }
            if resource.strategy == CssStrategy::Module {
                entry.insert("specifier".into(), Value::String(resource.name.to_owned()));
            }
            resources.insert(resource.name.to_owned(), Value::Object(entry));
        }
        let mut payload = Map::with_capacity(4);
        payload.insert("closures".into(), Value::Object(closures));
        payload.insert("resources".into(), Value::Object(resources));
        payload.insert(
            "strategy".into(),
            Value::String(self.strategy.wire_name().to_owned()),
        );
        payload.insert("version".into(), Value::from(1));
        Value::Object(payload)
    }
}

fn write_borrowed_style_resource_json(out: &mut Vec<u8>, resource: &BorrowedStyleResource<'_>) {
    out.push(b'{');
    match resource.strategy {
        CssStrategy::Link => {
            out.extend_from_slice(br#""href":"#);
            write_opt_json_str(out, resource.resource);
            out.extend_from_slice(br#","kind":"link""#);
        }
        CssStrategy::Style => {
            out.extend_from_slice(br#""css":"#);
            write_opt_json_str(out, resource.resource);
            out.extend_from_slice(br#","kind":"style""#);
        }
        CssStrategy::Module => {
            out.extend_from_slice(br#""css":"#);
            write_opt_json_str(out, resource.resource);
            out.extend_from_slice(br#","kind":"module""#);
        }
    }
    if let Some((proto, members)) = resource.members {
        out.extend_from_slice(br#","members":["#);
        for (idx, &member) in members.iter().enumerate() {
            if idx > 0 {
                out.push(b',');
            }
            write_json_str(out, proto.str(member));
        }
        out.push(b']');
    }
    if resource.strategy == CssStrategy::Module {
        out.extend_from_slice(br#","specifier":"#);
        write_json_str(out, resource.name);
    }
    out.push(b'}');
}

#[inline]
fn write_opt_json_str(out: &mut Vec<u8>, value: Option<&str>) {
    match value {
        Some(s) => write_json_str(out, s),
        None => out.extend_from_slice(b"null"),
    }
}

#[cfg(feature = "serde-json")]
impl Serialize for BorrowedComponentStyleDelta<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut payload = serializer.serialize_map(Some(4))?;
        payload.serialize_entry(
            "closures",
            &BorrowedStyleClosures {
                closures: &self.closures,
                ordered: &self.ordered,
            },
        )?;
        payload.serialize_entry(
            "resources",
            &BorrowedStyleResources {
                resources: &self.resources,
            },
        )?;
        payload.serialize_entry("strategy", self.strategy.wire_name())?;
        payload.serialize_entry("version", &1)?;
        payload.end()
    }
}

#[cfg(feature = "serde-json")]
struct BorrowedStyleResources<'a> {
    resources: &'a [BorrowedStyleResource<'a>],
}

#[cfg(feature = "serde-json")]
impl Serialize for BorrowedStyleResources<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut resources = serializer.serialize_map(Some(self.resources.len()))?;
        for resource in self.resources {
            resources.serialize_entry(resource.name, &BorrowedStyleResourceValue { resource })?;
        }
        resources.end()
    }
}

#[cfg(feature = "serde-json")]
struct BorrowedStyleResourceValue<'a> {
    resource: &'a BorrowedStyleResource<'a>,
}

#[cfg(feature = "serde-json")]
impl Serialize for BorrowedStyleResourceValue<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let strategy = self.resource.strategy;
        let field_count = match (strategy, self.resource.members.is_some()) {
            (webui_protocol::CssStrategy::Module, true) => 4,
            (webui_protocol::CssStrategy::Module, false) | (_, true) => 3,
            (_, false) => 2,
        };
        let mut resource = serializer.serialize_map(Some(field_count))?;
        match strategy {
            webui_protocol::CssStrategy::Link => {
                resource.serialize_entry("href", &self.resource.resource)?;
                resource.serialize_entry("kind", "link")?;
                if let Some((protocol, ids)) = self.resource.members {
                    resource.serialize_entry("members", &BorrowedMemberTags { protocol, ids })?;
                }
            }
            webui_protocol::CssStrategy::Style => {
                resource.serialize_entry("css", &self.resource.resource)?;
                resource.serialize_entry("kind", "style")?;
                if let Some((protocol, ids)) = self.resource.members {
                    resource.serialize_entry("members", &BorrowedMemberTags { protocol, ids })?;
                }
            }
            webui_protocol::CssStrategy::Module => {
                resource.serialize_entry("css", &self.resource.resource)?;
                resource.serialize_entry("kind", "module")?;
                if let Some((protocol, ids)) = self.resource.members {
                    resource.serialize_entry("members", &BorrowedMemberTags { protocol, ids })?;
                }
                resource.serialize_entry("specifier", self.resource.name)?;
            }
        }
        resource.end()
    }
}

#[cfg(feature = "serde-json")]
struct BorrowedStyleClosures<'a> {
    closures: &'a [BorrowedStyleClosure<'a>],
    ordered: &'a [&'a str],
}

#[cfg(feature = "serde-json")]
impl Serialize for BorrowedStyleClosures<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut closures = serializer.serialize_map(Some(self.closures.len()))?;
        for closure in self.closures {
            closures.serialize_entry(closure.root, &self.ordered[closure.start..closure.end])?;
        }
        closures.end()
    }
}

pub(crate) fn collect_borrowed_component_style_delta<'a>(
    protocol: &'a CompactProtocol,
    roots: impl IntoIterator<Item = &'a str>,
    style_inventory: &[u8],
    style_resource_index: &HashMap<String, u32>,
    chunk_index: &HashMap<String, u32>,
) -> Result<BorrowedComponentStyleDelta<'a>, HandlerError> {
    if protocol.style_closures.is_empty() {
        if protocol
            .components
            .iter()
            .any(|c| protocol.component_style_resource(c).0.is_some())
        {
            return Err(HandlerError::Invariant(
                "component style closure metadata is required by this protocol".to_string(),
            ));
        }
        return Ok(BorrowedComponentStyleDelta::empty(protocol.css_strategy));
    }

    let mut seen_roots = HashSet::new();
    let roots: Vec<&str> = roots
        .into_iter()
        .filter(|root| is_style_root(protocol, root))
        .filter(|root| seen_roots.insert(*root))
        .collect();
    collect_style_delta(
        protocol,
        roots,
        style_inventory,
        style_resource_index,
        chunk_index,
    )
}

// Share the closure walk across buffered, streaming and partial root iterators.
fn collect_style_delta<'a>(
    protocol: &'a CompactProtocol,
    roots: Vec<&'a str>,
    style_inventory: &[u8],
    style_resource_index: &HashMap<String, u32>,
    chunk_index: &HashMap<String, u32>,
) -> Result<BorrowedComponentStyleDelta<'a>, HandlerError> {
    if roots.is_empty() {
        return Ok(BorrowedComponentStyleDelta::empty(protocol.css_strategy));
    }
    let client_inventory = StyleInventoryView {
        bits: style_inventory,
        index: style_resource_index,
        chunks_are_indexed: true,
    };
    let covered_components = covered_components(protocol, &roots, Some(client_inventory));
    let unit_capacity = roots
        .iter()
        .filter_map(|root| protocol.style_closure(root))
        .map(CompactProtocol::style_closure_unit_count)
        .sum();
    let mut resources = Vec::with_capacity(unit_capacity);
    let mut closures = Vec::with_capacity(roots.len());
    let mut ordered = Vec::with_capacity(unit_capacity);
    let mut emitted = HashSet::with_capacity(unit_capacity);
    let mut serialized_resources = HashSet::with_capacity(unit_capacity);

    for root in roots {
        let Some(closure) = protocol.style_closure(root) else {
            if protocol.named_root(root).is_none() && protocol.component_by_tag(root).is_none() {
                continue;
            }
            return Err(HandlerError::Invariant(format!(
                "component style closure metadata is missing root `{root}`"
            )));
        };
        let closure_tags = protocol.style_closure_tags(closure);
        if closure.chunks_len == 0
            && !closure_tags.is_empty()
            && closure_tags
                .iter()
                .all(|&tag_id| covered_components.contains(protocol.str(tag_id)))
        {
            continue;
        }

        let start = ordered.len();
        emitted.clear();
        let unit_count = CompactProtocol::style_closure_unit_count(closure);
        for position in 0..unit_count {
            let Some(unit) = protocol.style_closure_unit(closure, chunk_index, position) else {
                continue;
            };
            let name = unit.name;
            let resource = unit.resource.ok_or_else(|| match unit.chunk {
                Some(index) => HandlerError::Invariant(format!(
                    "component style closure `{root}` references missing style chunk {index}"
                )),
                None => HandlerError::Invariant(format!(
                    "component style closure `{root}` references missing resource `{name}`"
                )),
            })?;
            if !emitted.insert(name) {
                continue;
            }

            let (client_has_it, members) = match unit.chunk {
                Some(index) => (
                    client_inventory.contains_chunk(name),
                    protocol.style_chunk_members(index),
                ),
                None => (client_inventory.contains_component(name), None),
            };
            if !client_has_it && serialized_resources.insert(name) {
                resources.push(BorrowedStyleResource {
                    name,
                    strategy: unit.strategy,
                    resource: Some(resource),
                    members: members.filter(|m| m.len() > 1).map(|m| (protocol, m)),
                });
            }
            ordered.push(name);
        }
        closures.push(BorrowedStyleClosure {
            root,
            start,
            end: ordered.len(),
        });
    }

    crate::small_sort::sort_by_key(&mut resources, |resource| resource.name);
    crate::small_sort::sort_by_key(&mut closures, |closure| closure.root);
    Ok(BorrowedComponentStyleDelta {
        strategy: protocol.css_strategy,
        resources,
        closures,
        ordered,
    })
}

fn is_style_root(protocol: &CompactProtocol, root: &str) -> bool {
    protocol.client_fragment(root).is_none_or(|fragment| {
        fragment.entry
            && protocol
                .style_closure(root)
                .is_none_or(|closure| closure.tags_len > 0)
    })
}

#[cfg(all(test, feature = "serde-json"))]
fn collect_component_styles_for_inventory<'a>(
    protocol: &CompactProtocol,
    roots: impl IntoIterator<Item = &'a str>,
    component_inventory: &[u8],
    component_index: &HashMap<String, u32>,
) -> Result<Value, HandlerError> {
    collect_component_styles_inner(
        protocol,
        roots,
        Some(StyleInventoryView {
            bits: component_inventory,
            index: component_index,
            chunks_are_indexed: false,
        }),
    )
}

#[cfg(all(test, feature = "serde-json"))]
fn collect_component_styles_inner<'a>(
    protocol: &CompactProtocol,
    roots: impl IntoIterator<Item = &'a str>,
    client_inventory: Option<StyleInventoryView<'_>>,
) -> Result<Value, HandlerError> {
    if protocol.style_closures.is_empty() {
        if protocol
            .components
            .iter()
            .any(|c| protocol.component_style_resource(c).0.is_some())
        {
            return Err(HandlerError::Invariant(
                "component style closure metadata is required by this protocol".to_string(),
            ));
        }
        return Ok(component_styles_payload(
            protocol.css_strategy,
            serde_json::Map::new(),
            serde_json::Map::new(),
        ));
    }

    let mut resources = serde_json::Map::new();
    let mut closures = serde_json::Map::new();
    let mut seen_roots = HashSet::new();
    let roots: Vec<&str> = roots
        .into_iter()
        .filter(|root| seen_roots.insert(*root))
        .collect();
    let covered_components = covered_components(protocol, &roots, client_inventory);
    let chunk_index = protocol.style_chunk_index();
    let mut emitted = HashSet::new();

    for root in roots {
        let Some(closure) = protocol.style_closure(root) else {
            if protocol.named_root(root).is_none() && protocol.component_by_tag(root).is_none() {
                continue;
            }
            return Err(HandlerError::Invariant(format!(
                "component style closure metadata is missing root `{root}`"
            )));
        };
        let closure_tags = protocol.style_closure_tags(closure);
        if closure.chunks_len == 0
            && !closure_tags.is_empty()
            && closure_tags
                .iter()
                .all(|&tag_id| covered_components.contains(protocol.str(tag_id)))
        {
            continue;
        }
        let unit_count = CompactProtocol::style_closure_unit_count(closure);
        let mut ordered = Vec::with_capacity(unit_count);
        emitted.clear();
        for position in 0..unit_count {
            let Some(unit) = protocol.style_closure_unit(closure, &chunk_index, position) else {
                continue;
            };
            let name = unit.name;
            let resource = unit.resource.ok_or_else(|| match unit.chunk {
                Some(index) => HandlerError::Invariant(format!(
                    "component style closure `{root}` references missing style chunk {index}"
                )),
                None => HandlerError::Invariant(format!(
                    "component style closure `{root}` references missing resource `{name}`"
                )),
            })?;
            let (client_has_it, members) = match unit.chunk {
                Some(index) => (
                    client_inventory.is_some_and(|inventory| inventory.contains_chunk(name)),
                    protocol.style_chunk_members(index),
                ),
                None => (
                    client_inventory.is_some_and(|inventory| inventory.contains_component(name)),
                    None,
                ),
            };
            if !emitted.insert(name) {
                continue;
            }
            if !client_has_it && !resources.contains_key(name) {
                let mut entry = serde_json::Map::new();
                match unit.strategy {
                    webui_protocol::CssStrategy::Link => {
                        entry.insert("kind".into(), Value::String("link".into()));
                        entry.insert("href".into(), Value::String(resource.to_owned()));
                    }
                    webui_protocol::CssStrategy::Style => {
                        entry.insert("kind".into(), Value::String("style".into()));
                        entry.insert("css".into(), Value::String(resource.to_owned()));
                    }
                    webui_protocol::CssStrategy::Module => {
                        entry.insert("kind".into(), Value::String("module".into()));
                        entry.insert("specifier".into(), Value::String(name.to_owned()));
                        entry.insert("css".into(), Value::String(resource.to_owned()));
                    }
                }
                if let Some(members) = members.filter(|members| members.len() > 1) {
                    entry.insert(
                        "members".into(),
                        Value::Array(
                            members
                                .iter()
                                .map(|&id| Value::String(protocol.str(id).to_owned()))
                                .collect(),
                        ),
                    );
                }
                entry.sort_keys();
                resources.insert(name.to_owned(), Value::Object(entry));
            }
            ordered.push(Value::String(name.to_owned()));
        }
        closures.insert(root.to_owned(), Value::Array(ordered));
    }

    Ok(component_styles_payload(
        protocol.css_strategy,
        resources,
        closures,
    ))
}

fn covered_components<'a>(
    protocol: &'a CompactProtocol,
    roots: &[&str],
    inventory: Option<StyleInventoryView<'_>>,
) -> HashSet<&'a str> {
    let mut covered = HashSet::new();
    if roots.is_empty() || protocol.style_chunks.is_empty() {
        return covered;
    }
    for root in roots {
        let Some(closure) = protocol.style_closure(root) else {
            continue;
        };
        for &index in protocol.style_closure_chunks(closure) {
            if let Some(members) = protocol.style_chunk_members(index) {
                covered.extend(members.iter().map(|&id| protocol.str(id)));
            }
        }
    }

    if let Some(inventory) = inventory {
        for (idx, chunk) in protocol.style_chunks.iter().enumerate() {
            if inventory.contains_chunk(protocol.str(chunk.name)) {
                if let Ok(u) = u32::try_from(idx) {
                    if let Some(members) = protocol.style_chunk_members(u) {
                        covered.extend(members.iter().map(|&id| protocol.str(id)));
                    }
                }
            }
        }
    }
    covered
}

#[cfg(all(test, feature = "serde-json"))]
fn component_styles_payload(
    strategy: webui_protocol::CssStrategy,
    mut resources: serde_json::Map<String, Value>,
    mut closures: serde_json::Map<String, Value>,
) -> Value {
    resources.sort_keys();
    closures.sort_keys();
    let strategy = strategy.wire_name();
    let mut payload = serde_json::Map::new();
    payload.insert("closures".into(), Value::Object(closures));
    payload.insert("resources".into(), Value::Object(resources));
    payload.insert("strategy".into(), Value::String(strategy.into()));
    payload.insert("version".into(), Value::from(1));
    Value::Object(payload)
}

#[cfg(test)]
impl ProtocolIndex {
    /// Build a protocol index from a compiled protocol.
    #[must_use]
    pub(crate) fn new(protocol: &CompactProtocol) -> Self {
        Self {
            component_index: build_component_index(protocol),
            style_resource_index: build_style_resource_index(protocol),
            style_chunk_index: protocol.style_chunk_index_owned(),
            route_index: CompiledRouteIndex::new(protocol),
        }
    }

    fn request_index(&mut self) -> RequestProtocolIndex<'_> {
        RequestProtocolIndex {
            style_resource_index: if self.style_resource_index.is_empty() {
                &self.component_index
            } else {
                &self.style_resource_index
            },
            style_chunk_index: &self.style_chunk_index,
            route_index: &self.route_index,
            active_lazy: None,
            #[cfg(feature = "shards")]
            resident: None,
        }
    }
}

struct RequestProtocolIndex<'a> {
    style_resource_index: &'a HashMap<String, u32>,
    style_chunk_index: &'a HashMap<String, u32>,
    route_index: &'a CompiledRouteIndex,
    active_lazy: Option<&'a crate::lazy::LazySelection<'a>>,
    #[cfg(feature = "shards")]
    resident: Option<&'a crate::shards::store::ResidentSnapshot>,
}

impl<'a> RequestProtocolIndex<'a> {
    #[inline]
    fn resolve_slot<'p>(
        &self,
        protocol: &'p CompactProtocol,
        slot: FragId,
    ) -> Result<Option<(&'p webui_protocol::CompactBodyBlock, usize)>, HandlerError>
    where
        'a: 'p,
    {
        #[cfg(feature = "shards")]
        return crate::resolve_slot_body(protocol, self.resident, slot);
        #[cfg(not(feature = "shards"))]
        crate::resolve_slot_body(protocol, slot)
    }

    #[inline]
    fn lookup_slot(&self, protocol: &CompactProtocol, id: &str) -> FragId {
        #[cfg(feature = "shards")]
        if let Some(res) = self.resident {
            return res.directory.slot(id).map_or(FragId::NONE, FragId);
        }
        protocol.named_root(id).unwrap_or(FragId::NONE)
    }

    #[inline]
    fn slot_name<'p>(&self, protocol: &'p CompactProtocol, slot: FragId) -> Option<&'p str>
    where
        'a: 'p,
    {
        #[cfg(feature = "shards")]
        return crate::resolve_slot_name(protocol, self.resident, slot);
        #[cfg(not(feature = "shards"))]
        crate::resolve_slot_name(protocol, slot)
    }
}

// ── Component Inventory ─────────────────────────────────────────────────

pub(crate) enum BoundaryDeclarationIndex {
    Dense(Box<[Option<BoundaryDeclaration>]>),
    // Sorted by `declaration_id` so sparse hand-crafted IDs avoid pulling in
    // `HashMap<u32, BoundaryDeclaration>` while keeping O(log N) lookup.
    Sparse(Box<[(u32, BoundaryDeclaration)]>),
}

impl BoundaryDeclarationIndex {
    #[inline]
    fn get(&self, declaration_id: u32) -> Option<&BoundaryDeclaration> {
        match self {
            Self::Dense(table) => table.get(declaration_id as usize)?.as_ref(),
            Self::Sparse(entries) => {
                let idx = entries
                    .binary_search_by_key(&declaration_id, |(id, _)| *id)
                    .ok()?;
                Some(&entries[idx].1)
            }
        }
    }
}

/// Intern the owner, authored name, and static DPU streaming fast-path flags
/// of every boundary declaration into a declaration-ID index.
///
/// Compiler-emitted dense IDs (`0..N`) use a flat slice for zero-hash lookup;
/// sparse hand-crafted IDs fall back to a sorted slice sized by entry count so
/// loading a sparse declaration never reserves space proportional to the largest ID.
fn build_boundary_declarations(
    protocol: &CompactProtocol,
    uses_link_strategy: bool,
) -> BoundaryDeclarationIndex {
    let entry_count = protocol.boundaries.len();
    if entry_count == 0 {
        return BoundaryDeclarationIndex::Dense(Box::new([]));
    }
    let max_id = protocol
        .boundaries
        .iter()
        .map(|b| b.declaration_id as usize)
        .max()
        .unwrap_or(0);
    let use_dense = max_id < entry_count.saturating_mul(2).max(16);
    let mut dense = if use_dense {
        (0..=max_id).map(|_| None).collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut sparse = if use_dense {
        Vec::new()
    } else {
        Vec::with_capacity(entry_count)
    };
    for slot in 0..protocol.body.slot_count() {
        let ops = protocol.body.slot_ops(slot);
        for (start_idx, &op) in ops.iter().enumerate() {
            let CompactOp::Boundary { idx, end_offset } = op else {
                continue;
            };
            let boundary = protocol.boundaries[idx as usize];
            let end_idx = (end_offset as usize).min(ops.len());
            let body_slice = ops.get(start_idx + 1..end_idx).unwrap_or(&[]);
            let (may_emit_link, hydration_class) =
                analyze_boundary_body(protocol, uses_link_strategy, body_slice);
            let entry = BoundaryDeclaration {
                owner: Arc::from(protocol.str(boundary.owner_name)),
                name: Arc::from(protocol.str(boundary.name)),
                may_emit_link,
                hydration_class,
            };
            if use_dense {
                dense[boundary.declaration_id as usize] = Some(entry);
            } else if let Some(slot) = sparse
                .iter_mut()
                .find(|(id, _)| *id == boundary.declaration_id)
            {
                slot.1 = entry;
            } else {
                sparse.push((boundary.declaration_id, entry));
            }
        }
    }
    if use_dense {
        BoundaryDeclarationIndex::Dense(dense.into_boxed_slice())
    } else {
        crate::small_sort::sort_by_key(&mut sparse, |(id, _)| *id);
        BoundaryDeclarationIndex::Sparse(sparse.into_boxed_slice())
    }
}

pub(crate) fn analyze_boundary_body(
    protocol: &CompactProtocol,
    uses_link_strategy: bool,
    direct_body: &[CompactOp],
) -> (bool, BoundaryHydrationClass) {
    let mut may_emit_link = false;
    let mut direct_component = false;
    let mut any_interactive = false;
    let mut visited: HashSet<FragId> = HashSet::new();
    let mut work: Vec<&[CompactOp]> = vec![direct_body];
    let mut is_direct = true;

    while let Some(slice) = work.pop() {
        for &op in slice {
            match op {
                CompactOp::Raw(id) => {
                    if !may_emit_link
                        && crate::streaming::preload_hoist::may_contain_link_tag(protocol.str(id))
                    {
                        may_emit_link = true;
                    }
                }
                CompactOp::Signal { value, flags } => {
                    if (flags & SIGNAL_FLAG_RAW) != 0
                        && !protocol.str(value).starts_with("}}}webui:")
                    {
                        may_emit_link = true;
                    }
                }
                CompactOp::Component { target, comp, .. } => {
                    any_interactive = true;
                    if is_direct {
                        direct_component = true;
                    }
                    if uses_link_strategy {
                        let comp_link = protocol.component(comp).is_some_and(|c| {
                            protocol.component_css_strategy(c) == CssStrategy::Link
                                && !c.css_href.is_empty()
                        });
                        let closure_link = protocol
                            .slot_name(target)
                            .and_then(|tag| protocol.style_closure(tag))
                            .is_some_and(|c| {
                                protocol.style_closure_tags(c).iter().any(|&tid| {
                                    protocol
                                        .component_by_tag(protocol.str(tid))
                                        .map_or(protocol.css_strategy, |cc| {
                                            protocol.component_css_strategy(cc)
                                        })
                                        == CssStrategy::Link
                                }) || protocol.style_closure_chunks(c).iter().any(|&idx| {
                                    protocol.style_chunks.get(idx as usize).is_some_and(|ch| {
                                        protocol.style_chunk_css_strategy(ch) == CssStrategy::Link
                                    })
                                })
                            });
                        if comp_link || closure_link {
                            may_emit_link = true;
                        }
                    }
                    if visited.insert(target) {
                        work.push(protocol.body.slot_ops(target.0 as usize));
                    }
                }
                CompactOp::ForLoop(fl_idx) => {
                    let fl = protocol.body.for_loops[fl_idx as usize];
                    if fl.virtual_config != u32::MAX {
                        any_interactive = true;
                    }
                    if visited.insert(fl.target) {
                        work.push(protocol.body.slot_ops(fl.target.0 as usize));
                    }
                }
                CompactOp::IfCond { target, .. } => {
                    if visited.insert(target) {
                        work.push(protocol.body.slot_ops(target.0 as usize));
                    }
                }
                CompactOp::Route(route_idx) => {
                    any_interactive = true;
                    if uses_link_strategy {
                        may_emit_link = true;
                    }
                    let mut route_stack: Vec<u32> = vec![route_idx];
                    while let Some(r_idx) = route_stack.pop() {
                        let Some(r) = protocol.routes.get(r_idx as usize) else {
                            continue;
                        };
                        for slot in [r.target_frag, r.content_frag] {
                            if !slot.is_none() && visited.insert(slot) {
                                work.push(protocol.body.slot_ops(slot.0 as usize));
                            }
                        }
                        for name_id in [r.pending_component, r.error_component] {
                            if !name_id.is_empty() {
                                if let Some(slot) = protocol.named_root(protocol.str(name_id)) {
                                    if visited.insert(slot) {
                                        work.push(protocol.body.slot_ops(slot.0 as usize));
                                    }
                                }
                            }
                        }
                        route_stack.extend_from_slice(protocol.route_child_indices(r));
                    }
                }
                CompactOp::Outlet { .. } => {
                    any_interactive = true;
                    if uses_link_strategy {
                        may_emit_link = true;
                    }
                }
                _ => {}
            }
        }
        is_direct = false;
    }

    let class = if !any_interactive {
        BoundaryHydrationClass::StaticScriptless
    } else if direct_component {
        BoundaryHydrationClass::StaticInteractive
    } else {
        BoundaryHydrationClass::Conditional
    };
    (may_emit_link, class)
}

pub(crate) fn build_component_index(protocol: &CompactProtocol) -> HashMap<String, u32> {
    let mut sorted: Vec<&str> = protocol
        .named_roots
        .iter()
        .map(|&(sid, _)| protocol.str(sid))
        .filter(|key| key.contains('-'))
        .chain(
            protocol
                .client_fragments
                .iter()
                .map(|cf| protocol.str(cf.id)),
        )
        .collect();
    crate::small_sort::sort(&mut sorted);
    sorted.dedup();
    let mut index = HashMap::with_capacity(sorted.len());
    for (i, name) in sorted.into_iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let idx = i as u32;
        index.insert(name.to_owned(), idx);
    }
    index
}

#[cfg(any(test, all(feature = "compiler-ir", feature = "serde-json")))]
fn has_style_only_inlined_components(protocol: &CompactProtocol) -> bool {
    protocol.components.iter().any(|component| {
        protocol.component_style_resource(component).0.is_some()
            && protocol.named_root(protocol.str(component.tag)).is_none()
    })
}

#[cfg(any(test, all(feature = "compiler-ir", feature = "serde-json")))]
pub(crate) fn build_style_resource_index(protocol: &CompactProtocol) -> HashMap<String, u32> {
    build_style_resource_index_with_inlined(protocol, has_style_only_inlined_components(protocol))
}

fn build_style_resource_index_with_inlined(
    protocol: &CompactProtocol,
    has_style_only_inlined: bool,
) -> HashMap<String, u32> {
    if protocol.style_chunks.is_empty() && !has_style_only_inlined {
        return HashMap::new();
    }
    let mut sorted: Vec<&str> = protocol
        .components
        .iter()
        .filter(|c| protocol.component_style_resource(c).0.is_some())
        .map(|c| protocol.str(c.tag))
        .chain(protocol.style_chunks.iter().map(|ch| protocol.str(ch.name)))
        .collect();
    crate::small_sort::sort(&mut sorted);
    sorted.dedup();
    let mut index = HashMap::with_capacity(sorted.len());
    for (position, name) in sorted.into_iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let position = position as u32;
        index.insert(name.to_owned(), position);
    }
    index
}

const CSS_STRATEGY_BIT_LINK: u8 = 1 << 0;
const CSS_STRATEGY_BIT_STYLE: u8 = 1 << 1;
const CSS_STRATEGY_BIT_MODULE: u8 = 1 << 2;

pub(crate) fn css_strategy_bit(strategy: CssStrategy) -> u8 {
    match strategy {
        CssStrategy::Link => CSS_STRATEGY_BIT_LINK,
        CssStrategy::Style => CSS_STRATEGY_BIT_STYLE,
        CssStrategy::Module => CSS_STRATEGY_BIT_MODULE,
    }
}

#[inline]
pub(crate) fn css_strategy_mask_has(mask: u8, strategy: CssStrategy) -> bool {
    mask & css_strategy_bit(strategy) != 0
}

struct ProtocolStyleScan<'a> {
    css_strategy_mask: u8,
    has_style_only_inlined: bool,
    style_resources_requiring_escape: HashSet<String>,
    ineligible_names: Vec<&'a str>,
}

#[inline]
fn scan_inline_css_resource<'a>(
    name: &'a str,
    css: &str,
    escape: &mut HashSet<String>,
    ineligible: &mut Vec<&'a str>,
) {
    if css.is_empty() {
        return;
    }
    let needs_escape = crate::html_encode::style_text_needs_escape(css);
    if needs_escape {
        escape.insert(name.to_string());
    }
    // HTML raw-text parsing normalizes CR to LF and replaces NUL with U+FFFD,
    // and `write_style_text` escapes `</style`. Keep catalog text for those.
    if needs_escape || memchr2(b'\r', 0, css.as_bytes()).is_some() {
        ineligible.push(name);
    }
}

fn scan_protocol_styles(
    protocol: &CompactProtocol,
    has_component_asset_preloads: bool,
) -> ProtocolStyleScan<'_> {
    scan_protocol_styles_with_declared(protocol, has_component_asset_preloads, |tag| {
        protocol.named_root(tag).is_some()
    })
}

fn scan_protocol_styles_with_declared(
    protocol: &CompactProtocol,
    has_component_asset_preloads: bool,
    has_declared_fragment: impl Fn(&str) -> bool,
) -> ProtocolStyleScan<'_> {
    let mut css_strategy_mask = css_strategy_bit(protocol.css_strategy);
    if has_component_asset_preloads {
        css_strategy_mask |= CSS_STRATEGY_BIT_LINK;
    }
    let mut has_style_only_inlined = false;
    let mut style_resources_requiring_escape = HashSet::new();
    let mut ineligible_names = Vec::new();
    for component in &protocol.components {
        let tag = protocol.str(component.tag);
        let (resource, strategy) = protocol.component_style_resource(component);
        css_strategy_mask |= css_strategy_bit(strategy);
        if !has_style_only_inlined && resource.is_some() && !has_declared_fragment(tag) {
            has_style_only_inlined = true;
        }
        if strategy != CssStrategy::Link {
            scan_inline_css_resource(
                tag,
                protocol.str(component.css),
                &mut style_resources_requiring_escape,
                &mut ineligible_names,
            );
        }
    }
    for chunk in &protocol.style_chunks {
        let strategy = protocol.style_chunk_css_strategy(chunk);
        css_strategy_mask |= css_strategy_bit(strategy);
        if strategy != CssStrategy::Link {
            scan_inline_css_resource(
                protocol.str(chunk.name),
                protocol.str(chunk.css),
                &mut style_resources_requiring_escape,
                &mut ineligible_names,
            );
        }
    }
    ProtocolStyleScan {
        css_strategy_mask,
        has_style_only_inlined,
        style_resources_requiring_escape,
        ineligible_names,
    }
}

#[cfg(any(test, all(feature = "compiler-ir", feature = "serde-json")))]
pub(crate) fn build_style_escape_and_ineligible_resources(
    protocol: &CompactProtocol,
    style_resource_index: &HashMap<String, u32>,
) -> (HashSet<String>, Box<[u8]>) {
    let mut escape = HashSet::new();
    let mut ineligible_names = Vec::new();
    for component in &protocol.components {
        scan_inline_css_resource(
            protocol.str(component.tag),
            protocol.str(component.css),
            &mut escape,
            &mut ineligible_names,
        );
    }
    for chunk in &protocol.style_chunks {
        scan_inline_css_resource(
            protocol.str(chunk.name),
            protocol.str(chunk.css),
            &mut escape,
            &mut ineligible_names,
        );
    }
    let mut ineligible = Vec::new();
    for name in ineligible_names {
        if let Some(&index) = style_resource_index.get(name) {
            set_component(&mut ineligible, index);
        }
    }
    (escape, ineligible.into_boxed_slice())
}

/// Maximum total string bytes retained for prepared Shadow markup per protocol.
const PREPARED_SHADOW_STYLE_LIMIT: usize = 64 * 1024;

/// Static markup for a single unbundled Shadow stylesheet.
pub(crate) struct PreparedShadowStyle {
    pub(crate) component_index: u32,
    pub(crate) style_resource_index: u32,
    pub(crate) strategy: CssStrategy,
    pub(crate) inline_source_eligible: bool,
    pub(crate) tag: Box<str>,
    markup: Box<str>,
    style: std::ops::Range<usize>,
}

impl PreparedShadowStyle {
    pub(crate) fn style_html(&self) -> &str {
        &self.markup[self.style.clone()]
    }

    pub(crate) fn static_link_body(&self) -> Option<&str> {
        (self.style.len() != self.markup.len()).then_some(&self.markup)
    }
}

fn validate_body_shadow_style_hooks<'a>(
    catalog: &CompactProtocol,
    body: &webui_protocol::CompactBodyBlock,
    resolve_local_name: impl Fn(usize) -> Option<&'a str>,
) -> Option<String> {
    for local_slot in 0..body.slot_count() {
        let slot_name = resolve_local_name(local_slot);
        let ops = body.slot_ops(local_slot);
        let mut own_hook_count = 0usize;
        for &op in ops {
            let CompactOp::Signal { value, flags } = op else {
                continue;
            };
            let Some(root) = crate::structural_signal_value(body.str(value), flags)
                .and_then(|v| v.strip_prefix("shadow_styles:"))
            else {
                continue;
            };
            let fragment_id = slot_name.unwrap_or("");
            let Some(component) = catalog.component_by_tag(fragment_id) else {
                return Some(format!(
                    "Shadow style hook `{root}` references unknown component `{fragment_id}`"
                ));
            };
            if root != fragment_id || !component.uses_shadow_dom() {
                return Some(format!(
                    "Shadow style hook `{root}` does not match component fragment `{fragment_id}`"
                ));
            }
            own_hook_count += 1;
        }
        if let Some(tag) = slot_name {
            if let Some(component) = catalog.component_by_tag(tag) {
                if component.uses_shadow_dom() {
                    if catalog.style_closure(tag).is_none() {
                        return Some(format!(
                            "component style closure metadata is missing Shadow root `{tag}`"
                        ));
                    }
                    if own_hook_count == 0 {
                        return Some(format!(
                            "Shadow component `{tag}` is missing its compiler style insertion hook"
                        ));
                    }
                    if own_hook_count > 1 {
                        return Some(format!(
                            "Shadow component `{tag}` emitted more than one style insertion hook"
                        ));
                    }
                }
            }
        }
    }
    None
}

#[cfg(feature = "shards")]
pub(crate) fn validate_shard_shadow_style_hooks(
    catalog: &CompactProtocol,
    body: &webui_protocol::CompactBodyBlock,
    global_slots: &[u32],
    directory: &crate::shards::ShardDirectory,
) -> Option<String> {
    if catalog.style_closures.is_empty() {
        return None;
    }
    validate_body_shadow_style_hooks(catalog, body, |local_slot| {
        let global_slot = *global_slots.get(local_slot)?;
        directory.slot_name(FragId(global_slot))
    })
}

struct ShadowStylePrepContext<'a> {
    component_index: &'a HashMap<String, u32>,
    style_resource_index: &'a HashMap<String, u32>,
    style_resources_requiring_escape: &'a HashSet<String>,
    inline_style_source_ineligible: &'a [u8],
    #[cfg(feature = "shards")]
    shard_directory: Option<&'a crate::shards::ShardDirectory>,
}

pub(crate) fn prepared_shadow_style_slot(
    styles: &[PreparedShadowStyle],
    index: u32,
) -> Option<u16> {
    let slot = styles
        .binary_search_by_key(&index, |style| style.component_index)
        .ok()?;
    u16::try_from(slot).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn build_comp_to_shadow_style_slot(
    comp_to_component_index: &[u32],
    prepared_shadow_styles: &[PreparedShadowStyle],
) -> Box<[u16]> {
    if prepared_shadow_styles.is_empty() {
        return Box::default();
    }
    comp_to_component_index
        .iter()
        .map(|&idx| {
            if idx == u32::MAX {
                return u16::MAX;
            }
            prepared_shadow_style_slot(prepared_shadow_styles, idx).unwrap_or(u16::MAX)
        })
        .collect()
}

fn static_link_shell<'a>(
    protocol: &'a CompactProtocol,
    tag: &str,
    #[cfg(feature = "shards")] shard_dir: Option<&crate::shards::ShardDirectory>,
) -> Option<(&'a str, &'a str)> {
    let local_slot = {
        #[cfg(feature = "shards")]
        if let Some(dir) = shard_dir {
            let global = dir.slot(tag)?;
            let loc = dir.locations.get(global as usize)?;
            if loc.owner != 0 {
                return None;
            }
            loc.local_slot as usize
        } else {
            protocol.named_root(tag)?.0 as usize
        }
        #[cfg(not(feature = "shards"))]
        {
            protocol.named_root(tag)?.0 as usize
        }
    };
    let [CompactOp::Raw(open), CompactOp::Signal { value, flags }, CompactOp::Raw(close)] =
        protocol.body.slot_ops(local_slot)
    else {
        return None;
    };
    (crate::structural_signal_value(protocol.str(*value), *flags)?
        .strip_prefix("shadow_styles:")?
        == tag)
        .then_some((protocol.str(*open), protocol.str(*close)))
}

/// Prepare the tag for roots that own their entire unbundled closure.
fn prepare_shadow_styles(
    protocol: &CompactProtocol,
    ctx: &ShadowStylePrepContext<'_>,
) -> Box<[PreparedShadowStyle]> {
    let component_index = ctx.component_index;
    let style_resource_index = ctx.style_resource_index;
    let style_resources_requiring_escape = ctx.style_resources_requiring_escape;
    let inline_style_source_ineligible = ctx.inline_style_source_ineligible;
    let mut budget = PREPARED_SHADOW_STYLE_LIMIT;
    let mut prepared = Vec::new();
    for component in &protocol.components {
        let tag = protocol.str(component.tag);
        let Some(&index) = component_index.get(tag) else {
            continue;
        };
        if !component.uses_shadow_dom() {
            continue;
        }
        let strategy = protocol.component_css_strategy(component);
        let Some(closure) = protocol.style_closure(tag) else {
            continue;
        };
        let [owner_id] = protocol.style_closure_tags(closure) else {
            continue;
        };
        if closure.chunks_len > 0 || protocol.str(*owner_id) != tag {
            continue;
        }
        let (resource, base) = match strategy {
            CssStrategy::Link if !component.css_href.is_empty() => {
                let href = protocol.str(component.css_href);
                let base = (!protocol.asset_base.is_empty() && crate::is_base_relative(href))
                    .then_some(protocol.asset_base.as_ref());
                (href, base)
            }
            CssStrategy::Style
                if !component.css.is_empty() && !style_resources_requiring_escape.contains(tag) =>
            {
                (protocol.str(component.css), None)
            }
            _ => continue,
        };
        let estimate = 80 + tag.len() + resource.len() + base.map_or(0, str::len);
        let Some(html_budget) = budget.checked_sub(tag.len()) else {
            return Box::default();
        };
        if estimate > html_budget {
            return Box::default();
        }
        let (open, close) = if strategy == CssStrategy::Link {
            #[cfg(feature = "shards")]
            let shell = static_link_shell(protocol, tag, ctx.shard_directory);
            #[cfg(not(feature = "shards"))]
            let shell = static_link_shell(protocol, tag);
            shell
                .filter(|(open, close)| open.len() + close.len() <= html_budget - estimate)
                .unwrap_or_default()
        } else {
            ("", "")
        };
        let mut html = String::with_capacity(estimate + open.len() + close.len());
        html.push_str(open);
        let start = html.len();
        if strategy == CssStrategy::Link {
            crate::append_component_style_link_to_string(&mut html, base, resource, tag);
        } else {
            html.push_str("<style data-webui-resource=\"");
            crate::append_escaped_to_string(&mut html, tag);
            html.push_str("\" data-webui-strategy=\"style\">");
            html.push_str(resource);
            html.push_str("</style>");
        }
        let style = start..html.len();
        html.push_str(close);
        let Some(remaining) = html_budget.checked_sub(html.len()) else {
            return Box::default();
        };
        budget = remaining;
        let resource_index = style_resource_index.get(tag).copied().unwrap_or(index);
        let inline_source_eligible = strategy == CssStrategy::Style
            && !has_component(inline_style_source_ineligible, resource_index);
        prepared.push(PreparedShadowStyle {
            component_index: index,
            style_resource_index: resource_index,
            strategy,
            inline_source_eligible,
            tag: Box::from(tag),
            markup: html.into_boxed_str(),
            style,
        });
    }
    crate::small_sort::sort_by_key(&mut prepared, |style| style.component_index);
    prepared.into_boxed_slice()
}

/// Startup-built direct component dependency graph used by streaming
/// checkpoints. Route-free component surfaces walk integer indexes on the
/// request path; only route-dependent surfaces need the more expensive
/// request-aware fragment traversal.
///
/// The same table interns each component's compiled hydration projection as a
/// run of key IDs. IDs are assigned in lexicographic order, so a checkpoint
/// collects its projection by concatenating integer runs and sorting integers —
/// no per-checkpoint component-name hash, no string sort, and no borrowed-string
/// scratch that would have to be rebuilt on every semantic step.
pub(crate) struct ComponentReachabilityIndex {
    names: Vec<String>,
    dependencies: Vec<Box<[u32]>>,
    route_dependent: Vec<bool>,
    state_keys: Vec<Box<str>>,
    hydration_key_ids: Vec<u32>,
    hydration_runs: Vec<HydrationRun>,
}

/// One component's interned hydration projection.
///
/// `len == FULL_STATE_RUN` marks a compiled surface that is not expressible as
/// a key allowlist, which forces the whole record to full state exactly as the
/// name-based collector did.
#[derive(Clone, Copy)]
struct HydrationRun {
    start: u32,
    len: u32,
}

impl HydrationRun {
    const FULL_STATE: Self = Self {
        start: 0,
        len: u32::MAX,
    };

    const fn requires_full_state(self) -> bool {
        self.len == u32::MAX
    }
}

impl ComponentReachabilityIndex {
    fn new(protocol: &CompactProtocol, component_index: &HashMap<String, u32>) -> Self {
        let mut names: Vec<String> = component_index.keys().cloned().collect();
        crate::small_sort::sort(&mut names);

        let mut dependencies = Vec::with_capacity(names.len());
        let mut route_dependent = Vec::with_capacity(names.len());
        for name in &names {
            let (direct, has_route) =
                collect_direct_component_dependencies(protocol, name, component_index);
            dependencies.push(direct.into_boxed_slice());
            route_dependent.push(has_route);
        }
        propagate_route_dependencies(&dependencies, &mut route_dependent);
        let (state_keys, hydration_key_ids, hydration_runs) =
            intern_hydration_projections(protocol, &names);

        Self {
            names,
            dependencies,
            route_dependent,
            state_keys,
            hydration_key_ids,
            hydration_runs,
        }
    }

    #[cfg(feature = "shards")]
    fn new_from_directory(
        protocol: &CompactProtocol,
        dir: &crate::shards::ShardDirectory,
        component_index: &HashMap<String, u32>,
    ) -> Self {
        let mut names: Vec<String> = component_index.keys().cloned().collect();
        crate::small_sort::sort(&mut names);

        let mut dependencies = Vec::with_capacity(names.len());
        let mut route_dependent = Vec::with_capacity(names.len());
        for name in &names {
            let (direct, has_route) = collect_direct_component_dependencies_from_directory(
                protocol,
                dir,
                name,
                component_index,
            );
            dependencies.push(direct.into_boxed_slice());
            route_dependent.push(has_route);
        }
        propagate_route_dependencies(&dependencies, &mut route_dependent);
        let (state_keys, hydration_key_ids, hydration_runs) =
            intern_hydration_projections(protocol, &names);

        Self {
            names,
            dependencies,
            route_dependent,
            state_keys,
            hydration_key_ids,
            hydration_runs,
        }
    }

    pub(crate) fn name(&self, index: u32) -> Option<&str> {
        self.names.get(index as usize).map(String::as_str)
    }

    pub(crate) fn dependencies(&self, index: u32) -> Option<&[u32]> {
        self.dependencies.get(index as usize).map(Box::as_ref)
    }

    pub(crate) fn is_route_dependent(&self, index: u32) -> Option<bool> {
        self.route_dependent.get(index as usize).copied()
    }

    pub(crate) fn requires_expansion(&self, index: u32) -> Option<bool> {
        Some(self.is_route_dependent(index)? || !self.dependencies.get(index as usize)?.is_empty())
    }

    /// Resolve one interned hydration key ID.
    pub(crate) fn hydration_key(&self, id: u32) -> Option<&str> {
        self.state_keys.get(id as usize).map(Box::as_ref)
    }

    pub(crate) fn state_key_id(&self, key: &str) -> Option<u32> {
        let index = self
            .state_keys
            .binary_search_by(|name| name.as_ref().cmp(key))
            .ok()?;
        u32::try_from(index).ok()
    }

    /// Append one component's hydration key IDs to `ids`.
    ///
    /// Returns `true` when the component's compiled surface requires full
    /// state, in which case `ids` is meaningless for this record.
    pub(crate) fn extend_hydration_keys(&self, index: u32, ids: &mut Vec<u32>) -> bool {
        let Some(run) = self.hydration_runs.get(index as usize).copied() else {
            return true;
        };
        if run.requires_full_state() {
            return true;
        }
        let start = run.start as usize;
        let end = start.saturating_add(run.len as usize);
        match self.hydration_key_ids.get(start..end) {
            Some(run) => ids.extend_from_slice(run),
            None => return true,
        }
        false
    }
}

/// Intern every component's compiled hydration projection into lexicographic
/// key IDs plus one flat run per component.
fn intern_hydration_projections(
    protocol: &CompactProtocol,
    names: &[String],
) -> (Vec<Box<str>>, Vec<u32>, Vec<HydrationRun>) {
    let mut distinct: Vec<&str> = Vec::new();
    distinct.extend(protocol.component_keys.iter().map(|&id| protocol.str(id)));
    distinct.extend(
        protocol
            .client_frag_state_keys
            .iter()
            .map(|&id| protocol.str(id)),
    );
    distinct.extend(
        protocol
            .hydration_reads
            .roots
            .iter()
            .map(|r| protocol.str(r.key)),
    );
    crate::small_sort::sort(&mut distinct);
    distinct.dedup();
    let keys: Vec<Box<str>> = distinct.iter().map(|key| Box::from(*key)).collect();

    let mut key_ids = Vec::new();
    let mut runs = Vec::with_capacity(names.len());
    let mut owner_runs: Vec<(&str, HydrationRun)> = Vec::new();
    for name in names {
        let owner = protocol
            .client_fragment(name)
            .map_or(name.as_str(), |data| protocol.str(data.owner));
        if let Ok(pos) = owner_runs.binary_search_by(|(k, _)| (*k).cmp(owner)) {
            runs.push(owner_runs[pos].1);
            continue;
        }
        let Some(component) = protocol.component_by_tag(owner) else {
            runs.push(HydrationRun::FULL_STATE);
            continue;
        };
        let mode = component.hydration_mode();
        let component_keys = protocol.component_hydration_keys(component);
        let projects_keys = mode == StateProjectionMode::Keys
            || (mode == StateProjectionMode::None && !component_keys.is_empty());
        if mode == StateProjectionMode::All {
            runs.push(HydrationRun::FULL_STATE);
            continue;
        }
        let start = key_ids.len();
        if projects_keys {
            for &key_id in component_keys {
                let key = protocol.str(key_id);
                if let Ok(position) = distinct.binary_search(&key) {
                    if let Ok(id) = u32::try_from(position) {
                        key_ids.push(id);
                    }
                }
            }
        }
        let run = match (u32::try_from(start), u32::try_from(key_ids.len() - start)) {
            (Ok(start), Ok(len)) if len != u32::MAX => HydrationRun { start, len },
            _ => HydrationRun::FULL_STATE,
        };
        if let Err(pos) = owner_runs.binary_search_by(|(k, _)| (*k).cmp(owner)) {
            owner_runs.insert(pos, (owner, run));
        }
        runs.push(run);
    }
    (keys, key_ids, runs)
}

enum ComponentDependencyWork {
    Fragment(FragId),
    Component(u32),
}

fn collect_direct_component_dependencies(
    protocol: &CompactProtocol,
    root: &str,
    component_index: &HashMap<String, u32>,
) -> (Vec<u32>, bool) {
    let mut work = Vec::new();
    if let Some(slot) = protocol.named_root(root) {
        work.push(ComponentDependencyWork::Fragment(slot));
    }
    let mut visited_fragments = HashSet::new();
    let mut seen_components: Vec<u32> = Vec::new();
    let mut dependencies = Vec::new();
    let mut has_route = false;
    if let Some(fragment) = protocol.client_fragment(root) {
        for &dep_id in protocol.client_fragment_deps(fragment) {
            if let Some(&index) = component_index.get(protocol.str(dep_id)) {
                if let Err(pos) = seen_components.binary_search(&index) {
                    seen_components.insert(pos, index);
                    dependencies.push(index);
                }
            }
        }
    }

    while let Some(item) = work.pop() {
        match item {
            ComponentDependencyWork::Component(index) => {
                if let Err(pos) = seen_components.binary_search(&index) {
                    seen_components.insert(pos, index);
                    dependencies.push(index);
                }
            }
            ComponentDependencyWork::Fragment(slot) => {
                if !visited_fragments.insert(slot) {
                    continue;
                }
                for &op in protocol.body.slot_ops(slot.0 as usize).iter().rev() {
                    match op {
                        CompactOp::Component { target, .. } => {
                            if let Some(name) = protocol.slot_name(target) {
                                if let Some(&index) = component_index.get(name) {
                                    work.push(ComponentDependencyWork::Component(index));
                                }
                            }
                        }
                        CompactOp::ForLoop(fl_idx) => {
                            let fl = protocol.body.for_loops[fl_idx as usize];
                            work.push(ComponentDependencyWork::Fragment(fl.target));
                        }
                        CompactOp::IfCond { target, lazy, .. } if !lazy => {
                            work.push(ComponentDependencyWork::Fragment(target));
                        }
                        CompactOp::Attribute { operand, flags, .. }
                            if (flags & ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
                        {
                            work.push(ComponentDependencyWork::Fragment(FragId(operand)));
                        }
                        CompactOp::AttributeExt(idx) => {
                            let ext = protocol.body.attr_ext[idx as usize];
                            if !ext.template.is_none() {
                                work.push(ComponentDependencyWork::Fragment(ext.template));
                            }
                        }
                        CompactOp::Route(_) => has_route = true,
                        _ => {}
                    }
                }
            }
        }
    }

    (dependencies, has_route)
}

#[cfg(feature = "shards")]
fn collect_direct_component_dependencies_from_directory(
    protocol: &CompactProtocol,
    dir: &crate::shards::ShardDirectory,
    root: &str,
    component_index: &HashMap<String, u32>,
) -> (Vec<u32>, bool) {
    let mut dependencies = Vec::new();
    let mut seen_components = HashSet::new();
    let mut visited_slots = HashSet::new();
    let mut has_route = false;
    let mut work: Vec<u32> = Vec::new();

    if let Some(fragment) = protocol.client_fragment(root) {
        for &dep_id in protocol.client_fragment_deps(fragment) {
            let dependency = protocol.str(dep_id);
            if let Some(&index) = component_index.get(dependency) {
                if seen_components.insert(index) {
                    dependencies.push(index);
                }
            }
        }
    }
    if let Some(root_slot) = dir.slot(root) {
        work.push(root_slot);
    }

    while let Some(slot) = work.pop() {
        if !visited_slots.insert(slot) {
            continue;
        }
        for &[_, kind_u32, operand] in dir.edges(slot).iter().rev() {
            let kind =
                webui_protocol::ShardEdgeKind::try_from(i32::try_from(kind_u32).unwrap_or(0))
                    .unwrap_or(webui_protocol::ShardEdgeKind::Unspecified);
            match kind {
                webui_protocol::ShardEdgeKind::Component => {
                    if let Some(tag) = dir.fragment_ids.get(operand as usize) {
                        if let Some(&index) = component_index.get(tag.as_ref()) {
                            if seen_components.insert(index) {
                                dependencies.push(index);
                            }
                        }
                    }
                }
                webui_protocol::ShardEdgeKind::For
                | webui_protocol::ShardEdgeKind::If
                | webui_protocol::ShardEdgeKind::Attribute => {
                    work.push(operand);
                }
                webui_protocol::ShardEdgeKind::Route => has_route = true,
                _ => {}
            }
        }
    }

    (dependencies, has_route)
}

fn propagate_route_dependencies(dependencies: &[Box<[u32]>], route_dependent: &mut [bool]) {
    let mut reverse = vec![Vec::new(); dependencies.len()];
    for (parent, children) in dependencies.iter().enumerate() {
        for &child in children.iter() {
            if let Some(parents) = reverse.get_mut(child as usize) {
                #[allow(clippy::cast_possible_truncation)]
                parents.push(parent as u32);
            }
        }
    }

    let mut pending = Vec::new();
    for (index, &depends_on_route) in route_dependent.iter().enumerate() {
        if depends_on_route {
            #[allow(clippy::cast_possible_truncation)]
            pending.push(index as u32);
        }
    }
    while let Some(index) = pending.pop() {
        let Some(parents) = reverse.get(index as usize) else {
            continue;
        };
        for &parent in parents {
            let Some(depends_on_route) = route_dependent.get_mut(parent as usize) else {
                continue;
            };
            if !*depends_on_route {
                *depends_on_route = true;
                pending.push(parent);
            }
        }
    }
}

/// Check if a component's bit is set in the inventory bitfield.
pub(crate) fn has_component(inventory: &[u8], index: u32) -> bool {
    let byte_idx = (index / 8) as usize;
    let bit_idx = index % 8;
    byte_idx < inventory.len() && inventory[byte_idx] & (1 << bit_idx) != 0
}

/// Set a component's bit in the inventory bitfield.
pub(crate) fn set_component(inventory: &mut Vec<u8>, index: u32) {
    let byte_idx = (index / 8) as usize;
    let bit_idx = index % 8;
    if byte_idx >= inventory.len() {
        inventory.resize(byte_idx + 1, 0);
    }
    inventory[byte_idx] |= 1 << bit_idx;
}

/// Resolve an optional client template inventory supplied on [`crate::RenderOptions`]
/// or [`crate::streaming::SessionOptions`].
///
/// Accepts two formats:
/// - **Build-guarded token (`"<build_id>:<hex>"`):** Recommended for all
///   HTTP-derived cookies or headers. When `protocol_build_id` is empty, `<build_id>`
///   does not match `protocol_build_id` (for example right after a deployment), or
///   `<hex>` is malformed, returns an empty `Vec` so the response degrades
///   gracefully to a cold render instead of failing the page.
/// - **Raw hex bitset (`"<hex>"`):** For trusted in-process callers; validated
///   strictly with [`parse_inventory`], matching [`Protocol::render_partial`].
pub fn resolve_client_inventory(
    protocol_build_id: &str,
    raw: Option<&str>,
) -> Result<Vec<u8>, HandlerError> {
    let Some(raw) = raw.filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    if let Some((bid, hex)) = raw.rsplit_once(':') {
        if protocol_build_id.is_empty() || bid != protocol_build_id {
            return Ok(Vec::new());
        }
        return Ok(parse_inventory(hex).unwrap_or_default());
    }
    parse_inventory(raw)
}

/// Bitwise-OR `extra` into `target`, growing `target` only for non-zero bytes
/// so trailing zero bytes never bloat the encoded hex string.
pub(crate) fn merge_inventory_bytes(target: &mut Vec<u8>, extra: &[u8]) {
    for (idx, &byte) in extra.iter().enumerate() {
        if byte == 0 {
            continue;
        }
        if idx >= target.len() {
            target.resize(idx + 1, 0);
        }
        target[idx] |= byte;
    }
}

/// Every component tag reachable from `entry` or any `<route>` without crossing
/// `<if lazy>`.
#[cfg(feature = "compiler-ir")]
#[must_use]
pub fn non_lazy_components<'a>(protocol: &'a WebUIProtocol, entry: &str) -> HashSet<&'a str> {
    use webui_protocol::web_ui_fragment::Fragment;
    let mut components = HashSet::new();
    let Some((entry_key, _)) = protocol.fragments.get_key_value(entry) else {
        return components;
    };
    let mut visited = HashSet::new();
    let mut pending = vec![entry_key.as_str()];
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
                    components.insert(component.fragment_id.as_str());
                    pending.push(&component.fragment_id);
                }
                Some(Fragment::ForLoop(repeat)) => pending.push(&repeat.fragment_id),
                Some(Fragment::IfCond(condition)) if !condition.lazy => {
                    pending.push(&condition.fragment_id);
                }
                Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
                    pending.push(&attribute.template);
                }
                Some(Fragment::Route(route)) => {
                    let mut routes = vec![route.as_ref()];
                    while let Some(r) = routes.pop() {
                        for candidate in [
                            r.fragment_id.as_str(),
                            r.pending_component.as_str(),
                            r.error_component.as_str(),
                        ] {
                            if !candidate.is_empty() {
                                if protocol.fragments.contains_key(candidate) {
                                    components.insert(candidate);
                                }
                                pending.push(candidate);
                            }
                        }
                        if !r.content_fragment_id.is_empty() {
                            pending.push(r.content_fragment_id.as_str());
                        }
                        routes.extend(r.children.iter());
                    }
                }
                _ => {}
            }
        }
    }
    components
}

/// Parse a hex-encoded inventory string into bytes.
///
/// Returns an error if the hex string has odd length or contains non-hex characters.
pub fn parse_inventory(hex: &str) -> Result<Vec<u8>, HandlerError> {
    if hex.is_empty() {
        return Ok(Vec::new());
    }
    if !hex.len().is_multiple_of(2) {
        return Err(HandlerError::Protocol(
            webui_protocol::ProtocolError::Validation(format!(
                "inventory hex has odd length: {}",
                hex.len()
            )),
        ));
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let mut chars = hex.bytes();
    while let (Some(hi), Some(lo)) = (chars.next(), chars.next()) {
        let h = route_matcher::hex_val(hi).ok_or_else(|| {
            HandlerError::Protocol(webui_protocol::ProtocolError::Validation(format!(
                "invalid hex digit in inventory: {:#04x}",
                hi
            )))
        })?;
        let l = route_matcher::hex_val(lo).ok_or_else(|| {
            HandlerError::Protocol(webui_protocol::ProtocolError::Validation(format!(
                "invalid hex digit in inventory: {:#04x}",
                lo
            )))
        })?;
        bytes.push((h << 4) | l);
    }
    Ok(bytes)
}

/// Encode an inventory bitfield as a hex string.
pub fn encode_inventory(inv: &[u8]) -> String {
    let mut encoded = String::with_capacity(inv.len() * 2);
    encode_inventory_into(inv, &mut encoded);
    encoded
}

pub(crate) fn encode_inventory_into(inv: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.clear();
    out.reserve(inv.len() * 2);
    for byte in inv {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
}

pub(crate) fn borrowed_style_inventory_into(
    styles: &BorrowedComponentStyleDelta<'_>,
    index: &HashMap<String, u32>,
    bits_scratch: &mut Vec<u8>,
    hex_scratch: &mut String,
) -> Result<(), HandlerError> {
    bits_scratch.clear();
    for name in styles.resource_names() {
        let slot = index.get(name).ok_or_else(|| {
            HandlerError::Invariant(format!("style resource '{name}' has no inventory index"))
        })?;
        set_component(bits_scratch, *slot);
    }
    encode_inventory_into(bits_scratch, hex_scratch);
    Ok(())
}

pub(crate) fn borrowed_style_inventory(
    styles: &BorrowedComponentStyleDelta<'_>,
    index: &HashMap<String, u32>,
) -> Result<String, HandlerError> {
    let mut bits = Vec::new();
    let mut hex = String::new();
    borrowed_style_inventory_into(styles, index, &mut bits, &mut hex)?;
    Ok(hex)
}

/// Walk the protocol fragment graph from `entry_id` and return the names of
/// all components the route needs that are NOT in the client's inventory.
///
/// Returns `(needed_names, updated_inventory_hex)`.
#[cfg(feature = "compiler-ir")]
pub fn get_needed_components(
    protocol: &WebUIProtocol,
    entry_id: &str,
    inventory_hex: &str,
    component_index: &HashMap<String, u32>,
) -> Result<(Vec<String>, String), HandlerError> {
    let compact = CompactProtocol::from_ir(protocol).map_err(HandlerError::Protocol)?;
    let route_index = CompiledRouteIndex::new(&compact);
    let component_names =
        collect_inventoryable_components(&compact, entry_id, None, true, &route_index);
    filter_needed_components(&component_names, inventory_hex, component_index)
}

#[cfg(test)]
pub(crate) fn get_needed_components_for_request(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: &str,
    inventory_hex: &str,
    indexes: (&HashMap<String, u32>, &CompiledRouteIndex),
) -> Result<(Vec<String>, String), HandlerError> {
    let (component_index, route_index) = indexes;
    let component_names = collect_inventoryable_components(
        protocol,
        entry_id,
        Some(request_path),
        false,
        route_index,
    );
    filter_needed_components(&component_names, inventory_hex, component_index)
}

fn serialize_partial_response(
    response: &PartialResponseBody<'_>,
    state_json: &str,
    state_selection: &NavigationState<'_>,
) -> Result<String, HandlerError> {
    let state = select_raw_state(state_json, state_selection)?;
    event_json::serialize(response, state, state_selection.events.as_ref())
}

fn validate_json(json: &str) -> Result<(), HandlerError> {
    raw_json::validate_json(json).map_err(|error| invalid_state_json(&error.to_string()))
}

#[cfg(feature = "serde-json")]
struct PartialResponseWithState<State> {
    response: Map<String, Value>,
    state: State,
}

#[cfg(feature = "serde-json")]
impl<State: Serialize> Serialize for PartialResponseWithState<State> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut map = serializer.serialize_map(Some(self.response.len().saturating_add(1)))?;
        for (key, value) in &self.response {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry("state", &self.state)?;
        map.end()
    }
}

// Every span has passed the same syntax, depth, Unicode and number checks.
enum SelectedRawState<'de> {
    Full(&'de str),
    Keys(Vec<(Cow<'de, str>, &'de str)>),
}

fn select_raw_state<'de>(
    state_json: &'de str,
    selection: &NavigationState<'_>,
) -> Result<SelectedRawState<'de>, HandlerError> {
    let state_keys = match &selection.whole {
        StateSelection::Full => {
            if !contains_reserved_state_key(state_json) {
                validate_json(state_json)?;
                return Ok(SelectedRawState::Full(state_json.trim_ascii()));
            }
            None
        }
        StateSelection::Keys(keys) => Some(keys.as_slice()),
        #[cfg(feature = "serde-json")]
        StateSelection::BorrowedKeys(keys) => Some(*keys),
        // Key-ID projections are produced only by the streaming continuation,
        // which serializes through `write_selected_state` and never reaches
        // partial navigation's raw-JSON projection.
        StateSelection::KeyBoxed(_)
        | StateSelection::KeyIds(_)
        | StateSelection::FullExceptKeyIds(_) => {
            return Err(unexpected_key_id_selection());
        }
    };
    let mut entries: Vec<(Cow<'de, str>, &'de str)> =
        Vec::with_capacity(state_keys.map_or(0, |keys| keys.len()));
    let mut reserved = None;
    raw_json::visit_object(state_json, |key, raw| {
        if key == crate::STATE_INJECT_KEY {
            reserved = Some(raw);
            return;
        }
        if let Some(keys) = state_keys {
            if keys.binary_search(&key.as_ref()).is_err()
                && !selection
                    .events
                    .as_ref()
                    .is_some_and(|events| events.contains(&key))
            {
                return;
            }
            if let Some((_, value)) = entries.iter_mut().find(|(name, _)| *name == key) {
                *value = raw;
                return;
            }
        }
        entries.push((key, raw));
    })
    .map_err(|error| invalid_state_json(&error.to_string()))?;
    // Check only the discarded metadata span, not the entire response state.
    if let Some(metadata) = reserved {
        let mut has_pack = false;
        raw_json::visit_object(metadata, |key, _| {
            has_pack |= key == crate::i18n::I18N_MEMBER
        })
        .map_err(|error| invalid_state_json(&error.to_string()))?;
        if has_pack {
            return Err(crate::i18n::state_pack_error());
        }
    }
    if state_keys.is_some() {
        crate::small_sort::sort_by(&mut entries, |left, right| left.0.cmp(&right.0));
    }
    Ok(SelectedRawState::Keys(entries))
}

/// Detect literal or Unicode-escaped spellings of the top-level reserved key.
///
/// The fast candidate scan preserves the common no-match path. Structural
/// depth is checked only when a candidate exists, so nested application keys
/// do not force full-state reserialization.
fn contains_reserved_state_key(state_json: &str) -> bool {
    let bytes = state_json.as_bytes();
    let mut search_start = 0;
    while let Some(relative_index) = memchr2(b'$', b'\\', &bytes[search_start..]) {
        let candidate = search_start + relative_index;
        if candidate > 0
            && bytes[candidate - 1] == b'"'
            && matches_reserved_state_key(bytes, candidate)
        {
            return contains_top_level_reserved_state_key(bytes);
        }
        search_start = candidate + 1;
    }
    false
}

fn contains_top_level_reserved_state_key(bytes: &[u8]) -> bool {
    let Some(mut cursor) = bytes.iter().position(|byte| !byte.is_ascii_whitespace()) else {
        return false;
    };
    if bytes[cursor] != b'{' {
        return false;
    }

    cursor += 1;
    let mut depth = 1;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'"' => {
                if depth == 1 && matches_reserved_state_key(bytes, cursor + 1) {
                    return true;
                }
                cursor = skip_json_string(bytes, cursor + 1);
            }
            b'{' | b'[' => {
                depth += 1;
                cursor += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return false;
                }
                cursor += 1;
            }
            _ => cursor += 1,
        }
    }
    false
}

fn skip_json_string(bytes: &[u8], mut cursor: usize) -> usize {
    while let Some(relative_index) = memchr2(b'"', b'\\', &bytes[cursor..]) {
        cursor += relative_index;
        if bytes[cursor] == b'"' {
            return cursor + 1;
        }
        cursor = (cursor + 2).min(bytes.len());
    }
    bytes.len()
}

fn matches_reserved_state_key(bytes: &[u8], mut cursor: usize) -> bool {
    for expected in crate::STATE_INJECT_KEY.bytes() {
        if bytes.get(cursor).is_some_and(|byte| *byte == expected) {
            cursor += 1;
        } else if matches_unicode_escape(bytes, cursor, expected) {
            cursor += 6;
        } else {
            return false;
        }
    }

    if bytes.get(cursor) != Some(&b'"') {
        return false;
    }
    cursor += 1;
    while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
        cursor += 1;
    }
    bytes.get(cursor) == Some(&b':')
}

fn matches_unicode_escape(bytes: &[u8], cursor: usize, expected: u8) -> bool {
    let Some(escape) = bytes.get(cursor..cursor.saturating_add(6)) else {
        return false;
    };
    escape[..4] == *b"\\u00"
        && decode_hex_nibble(escape[4]).is_some_and(|high| {
            decode_hex_nibble(escape[5]).is_some_and(|low| (high << 4) | low == expected)
        })
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cold]
#[inline(never)]
fn invalid_state_json(message: &str) -> HandlerError {
    HandlerError::InvalidState(message.to_string())
}

#[cold]
#[inline(never)]
fn unexpected_key_id_selection() -> HandlerError {
    HandlerError::Invariant(
        "streaming hydration key-ID projection reached partial navigation".to_string(),
    )
}

#[cold]
#[inline(never)]
fn partial_serialize_error(message: &str) -> HandlerError {
    HandlerError::Rendering(format!("failed to serialize partial response: {message}"))
}

/// Collect request-reachable components in deterministic first-discovery order.
#[cfg_attr(feature = "shards", allow(dead_code))]
pub(crate) fn collect_reachable_component_order_for_request(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: &str,
    route_index: &CompiledRouteIndex,
) -> Vec<String> {
    collect_inventoryable_components(protocol, entry_id, Some(request_path), false, route_index)
}

#[cfg_attr(feature = "shards", allow(dead_code))]
pub(crate) fn collect_reachable_with_lazy<'protocol>(
    protocol: &'protocol CompactProtocol,
    entry_id: &'protocol str,
    request_path: &str,
    route_index: &CompiledRouteIndex,
    active: Option<&crate::lazy::LazySelection<'protocol>>,
) -> Vec<String> {
    let mut arena = RouteBaseArena::new();
    let Some(slot) = protocol.named_root(entry_id) else {
        return Vec::new();
    };
    collect_inventoryable_components_from_stack(
        protocol,
        ComponentWalk {
            request_path: Some(request_path),
            active_lazy: active,
            #[cfg(feature = "shards")]
            resident: None,
        },
        route_index,
        vec![QueuedFragment {
            slot,
            name: Some(entry_id),
            inventoryable: false,
            route_base: RouteBaseArena::ROOT,
        }],
        &mut arena,
    )
}

#[cfg(feature = "shards")]
pub(crate) fn collect_reachable_with_lazy_and_resident<'protocol>(
    protocol: &'protocol CompactProtocol,
    target: (&'protocol str, &str),
    route_index: &CompiledRouteIndex,
    active: Option<&crate::lazy::LazySelection<'protocol>>,
    resident: Option<&'protocol crate::shards::store::ResidentSnapshot>,
) -> Vec<String> {
    let (entry_id, request_path) = target;
    let slot = resident.map_or_else(
        || protocol.named_root(entry_id).unwrap_or(FragId::NONE),
        |r| r.directory.slot(entry_id).map_or(FragId::NONE, FragId),
    );
    let mut arena = RouteBaseArena::new();
    collect_inventoryable_components_from_stack(
        protocol,
        ComponentWalk {
            request_path: Some(request_path),
            active_lazy: active,
            resident,
        },
        route_index,
        vec![QueuedFragment {
            slot,
            name: Some(entry_id),
            inventoryable: false,
            route_base: RouteBaseArena::ROOT,
        }],
        &mut arena,
    )
}

/// Filter components against the client's inventory bitfield using sequential indices.
/// Zero collisions — each component has a unique bit.
///
/// Expects `component_names` to already be unique. Input order is preserved
/// in the returned `needed` vector (no alphabetical re-sort), so downstream
/// `<head>` CSS `<link>` emission follows document/traversal order. The
/// updated inventory hex is order-independent (bits are keyed by `index`).
///
/// Returns the missing component names and the updated inventory hex string.
pub fn filter_needed_components(
    component_names: &[String],
    inventory_hex: &str,
    index: &HashMap<String, u32>,
) -> Result<(Vec<String>, String), HandlerError> {
    let filtered = filter_components_with_inventory(component_names, inventory_hex, index)?;
    Ok((filtered.needed, filtered.updated_inventory))
}

struct FilteredComponents {
    needed: Vec<String>,
    updated_inventory: String,
}

fn filter_components_with_inventory(
    component_names: &[String],
    inventory_hex: &str,
    index: &HashMap<String, u32>,
) -> Result<FilteredComponents, HandlerError> {
    let client_inv = parse_inventory(inventory_hex)?;
    let mut updated_inv = client_inv.clone();

    let mut needed = Vec::with_capacity(component_names.len());
    for name in component_names {
        if let Some(&idx) = index.get(name.as_str()) {
            if !has_component(&client_inv, idx) {
                needed.push(name.clone());
            }
            set_component(&mut updated_inv, idx);
        } else {
            // Component exists in the fragment graph but has no index entry
            // (no protocol.components record). It can't be tracked in the
            // bitfield, so we must always send it.
            needed.push(name.clone());
        }
    }

    Ok(FilteredComponents {
        needed,
        updated_inventory: encode_inventory(&updated_inv),
    })
}

fn has_template_payload(component: &CompactComponent) -> bool {
    component.has_client_template() || !component.template.is_empty()
}

#[derive(Debug)]
/// Interning arena for the route-base paths produced during a graph walk.
///
/// A walk queues one entry per graph edge but descends through only a handful
/// of nested route levels, so every queued fragment used to carry its own
/// `String` copy of a path shared by many siblings. Storing each distinct base
/// once and referencing it by index makes [`QueuedFragment`] `Copy` and removes
/// a heap allocation per queued edge.
struct RouteBaseArena {
    bases: Vec<String>,
}

impl RouteBaseArena {
    /// Index of the implicit `/` root base, present in every arena.
    const ROOT: u32 = 0;

    fn new() -> Self {
        Self {
            bases: vec!["/".to_string()],
        }
    }

    /// Position of `base` when it has already been interned.
    ///
    /// The linear scan is deliberate: route nesting is shallow (a handful of
    /// levels), so scanning beats hashing and keeps the arena allocation-free
    /// after the first sighting of each level.
    fn find(&self, base: &str) -> Option<u32> {
        // Arena length is bounded by route nesting depth.
        #[allow(clippy::cast_possible_truncation)]
        self.bases
            .iter()
            .position(|known| known == base)
            .map(|position| position as u32)
    }

    #[allow(clippy::cast_possible_truncation)]
    fn push(&mut self, base: String) -> u32 {
        let id = self.bases.len() as u32;
        self.bases.push(base);
        id
    }

    /// Intern a borrowed `base`, reusing an existing slot when already known.
    ///
    /// Use [`Self::intern_owned`] when the caller already owns the path, so a
    /// first sighting moves it instead of copying it.
    fn intern(&mut self, base: &str) -> u32 {
        match self.find(base) {
            Some(id) => id,
            None => self.push(base.to_string()),
        }
    }

    /// Intern an owned `base`, moving it in on first sighting.
    ///
    /// `route_matcher::compute_route_base` already returns an owned `String`,
    /// so taking it by value keeps a newly discovered level to the one
    /// allocation the caller had to make anyway.
    fn intern_owned(&mut self, base: String) -> u32 {
        match self.find(&base) {
            Some(id) => id,
            None => self.push(base),
        }
    }

    fn get(&self, id: u32) -> &str {
        self.bases.get(id as usize).map_or("/", String::as_str)
    }
}

#[derive(Clone, Copy)]
struct QueuedFragment<'protocol> {
    slot: FragId,
    name: Option<&'protocol str>,
    inventoryable: bool,
    route_base: u32,
}

type VisitedKey = (FragId, Option<u32>);

#[inline]
fn mark_fragment_visited(
    visited: &mut Vec<VisitedKey>,
    queued: &QueuedFragment<'_>,
    route_sensitive: bool,
) -> bool {
    let key = (queued.slot, route_sensitive.then_some(queued.route_base));
    match visited.binary_search(&key) {
        Ok(_) => false,
        Err(pos) => {
            visited.insert(pos, key);
            true
        }
    }
}

struct ChildWalkCtx<'protocol, 'call> {
    request_path: &'call str,
    protocol: &'protocol CompactProtocol,
    route_index: &'call CompiledRouteIndex,
}

#[cfg_attr(feature = "shards", allow(dead_code))]
pub(crate) fn collect_inventoryable_components<'protocol>(
    protocol: &'protocol CompactProtocol,
    entry_id: &'protocol str,
    request_path: Option<&str>,
    root_inventoryable: bool,
    route_index: &CompiledRouteIndex,
) -> Vec<String> {
    let mut arena = RouteBaseArena::new();
    let slot = protocol.named_root(entry_id).unwrap_or(FragId::NONE);
    let stack = vec![QueuedFragment {
        slot,
        name: Some(entry_id),
        inventoryable: root_inventoryable,
        route_base: RouteBaseArena::ROOT,
    }];
    collect_inventoryable_components_from_stack(
        protocol,
        ComponentWalk {
            request_path,
            active_lazy: None,
            #[cfg(feature = "shards")]
            resident: None,
        },
        route_index,
        stack,
        &mut arena,
    )
}

/// Collect the transitive client component surface rooted in this checkpoint's
/// rendered tags. Conditional and empty-repeat branches are followed
/// conservatively so a later client-side state change already has its metadata.
///
/// Roots arrive as startup-built component indexes so the caller's capture stays
/// free of any protocol borrow; names are resolved here, on the uncommon
/// request-aware path that already converts every root to an owned string.
#[cfg_attr(feature = "shards", allow(dead_code))]
pub(crate) fn collect_reachable_components_from_roots<'protocol>(
    protocol: &'protocol CompactProtocol,
    roots: &[(u32, Option<Box<str>>)],
    reachability: &'protocol ComponentReachabilityIndex,
    request_path: &str,
    route_index: &CompiledRouteIndex,
) -> Vec<String> {
    let mut arena = RouteBaseArena::new();
    let mut stack = Vec::with_capacity(roots.len());
    for (root, route_base) in roots.iter().rev() {
        let Some(name) = reachability.name(*root) else {
            continue;
        };
        let route_base = match route_base.as_deref() {
            Some(base) => arena.intern(base),
            None => RouteBaseArena::ROOT,
        };
        stack.push(QueuedFragment {
            slot: protocol.named_root(name).unwrap_or(FragId::NONE),
            name: Some(name),
            inventoryable: true,
            route_base,
        });
    }
    collect_inventoryable_components_from_stack(
        protocol,
        ComponentWalk {
            request_path: Some(request_path),
            active_lazy: None,
            #[cfg(feature = "shards")]
            resident: None,
        },
        route_index,
        stack,
        &mut arena,
    )
}

#[cfg(feature = "shards")]
pub(crate) fn collect_reachable_components_from_roots_with_resident<'protocol>(
    target: (
        &'protocol CompactProtocol,
        Option<&'protocol crate::shards::store::ResidentSnapshot>,
    ),
    roots: &[(u32, Option<Box<str>>)],
    reachability: &'protocol ComponentReachabilityIndex,
    request_path: &str,
    route_index: &CompiledRouteIndex,
) -> Vec<String> {
    let (protocol, resident) = target;
    let mut arena = RouteBaseArena::new();
    let mut stack = Vec::with_capacity(roots.len());
    for (root, route_base) in roots.iter().rev() {
        let Some(name) = reachability.name(*root) else {
            continue;
        };
        let route_base = match route_base.as_deref() {
            Some(base) => arena.intern(base),
            None => RouteBaseArena::ROOT,
        };
        let slot = resident.map_or_else(
            || protocol.named_root(name).unwrap_or(FragId::NONE),
            |r| r.directory.slot(name).map_or(FragId::NONE, FragId),
        );
        stack.push(QueuedFragment {
            slot,
            name: Some(name),
            inventoryable: true,
            route_base,
        });
    }
    collect_inventoryable_components_from_stack(
        protocol,
        ComponentWalk {
            request_path: Some(request_path),
            active_lazy: None,
            resident,
        },
        route_index,
        stack,
        &mut arena,
    )
}

struct ComponentWalk<'request, 'protocol> {
    request_path: Option<&'request str>,
    active_lazy: Option<&'request crate::lazy::LazySelection<'protocol>>,
    #[cfg(feature = "shards")]
    resident: Option<&'protocol crate::shards::store::ResidentSnapshot>,
}

fn collect_inventoryable_components_from_stack<'protocol>(
    protocol: &'protocol CompactProtocol,
    walk: ComponentWalk<'_, 'protocol>,
    route_index: &CompiledRouteIndex,
    mut stack: Vec<QueuedFragment<'protocol>>,
    arena: &mut RouteBaseArena,
) -> Vec<String> {
    let request_path = walk.request_path;
    let mut visited_fragments = Vec::new();
    let mut visited_client_frags: HashSet<&str> = HashSet::new();
    let route_sensitive = request_path.is_some();
    let mut seen_components = HashSet::new();
    let has_client_fragments = !protocol.client_fragments.is_empty();
    let mut component_ids: Vec<String> = Vec::new();
    while let Some(queued) = stack.pop() {
        #[cfg(feature = "shards")]
        let name = queued
            .name
            .or_else(|| crate::resolve_slot_name(protocol, walk.resident, queued.slot));
        #[cfg(not(feature = "shards"))]
        let name = queued.name.or_else(|| protocol.slot_name(queued.slot));
        if let Some(id) = name.filter(|s| !s.is_empty()) {
            if (queued.inventoryable
                || (has_client_fragments && protocol.client_fragment(id).is_some()))
                && seen_components.insert(id)
            {
                component_ids.push(id.to_owned());
            }
            if has_client_fragments && visited_client_frags.insert(id) {
                if let Some(fragment) = protocol.client_fragment(id) {
                    for &dep_id in protocol.client_fragment_deps(fragment).iter().rev() {
                        let dep = protocol.str(dep_id);
                        stack.push(QueuedFragment {
                            slot: protocol.named_root(dep).unwrap_or(FragId::NONE),
                            name: Some(dep),
                            inventoryable: true,
                            route_base: queued.route_base,
                        });
                    }
                }
            }
        }

        if queued.slot.is_none()
            || !mark_fragment_visited(&mut visited_fragments, &queued, route_sensitive)
        {
            continue;
        }
        #[cfg(feature = "shards")]
        let resolved = crate::resolve_slot_body(protocol, walk.resident, queued.slot)
            .ok()
            .flatten();
        #[cfg(not(feature = "shards"))]
        let resolved = crate::resolve_slot_body(protocol, queued.slot)
            .ok()
            .flatten();
        let Some((body, local_slot)) = resolved else {
            continue;
        };

        let ops = body.slot_ops(local_slot);
        let matched_route = request_path.and_then(|path| {
            route_renderer::find_best_route_match(
                protocol,
                ops,
                path,
                arena.get(queued.route_base),
                route_index,
            )
        });

        for (frag_idx, &op) in ops.iter().enumerate().rev() {
            match op {
                CompactOp::Component { target, .. } => {
                    #[cfg(feature = "shards")]
                    let name = crate::resolve_slot_name(protocol, walk.resident, target);
                    #[cfg(not(feature = "shards"))]
                    let name = crate::resolve_slot_name(protocol, target);
                    stack.push(QueuedFragment {
                        slot: target,
                        name,
                        inventoryable: true,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::ForLoop(fl_idx) => {
                    let fl = body.for_loops[fl_idx as usize];
                    stack.push(QueuedFragment {
                        slot: fl.target,
                        name: None,
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::IfCond { target, lazy, .. }
                    if !lazy
                        || walk.active_lazy.is_some_and(|active| {
                            #[cfg(feature = "shards")]
                            let n = crate::resolve_slot_name(protocol, walk.resident, target);
                            #[cfg(not(feature = "shards"))]
                            let n = crate::resolve_slot_name(protocol, target);
                            n.is_some_and(|n| active.contains(n))
                        }) =>
                {
                    #[cfg(feature = "shards")]
                    let name = crate::resolve_slot_name(protocol, walk.resident, target);
                    #[cfg(not(feature = "shards"))]
                    let name = crate::resolve_slot_name(protocol, target);
                    stack.push(QueuedFragment {
                        slot: target,
                        name,
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::Attribute { operand, flags, .. }
                    if (flags & ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
                {
                    stack.push(QueuedFragment {
                        slot: FragId(operand),
                        name: None,
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::AttributeExt(idx) => {
                    let ext = body.attr_ext[idx as usize];
                    if !ext.template.is_none() {
                        stack.push(QueuedFragment {
                            slot: ext.template,
                            name: None,
                            inventoryable: false,
                            route_base: queued.route_base,
                        });
                    }
                }
                CompactOp::Route(route_idx) => {
                    let Some(route_frag) = protocol.routes.get(route_idx as usize) else {
                        continue;
                    };
                    let is_selected = matched_route
                        .as_ref()
                        .is_some_and(|(best_idx, _)| *best_idx == frag_idx);
                    if is_selected && !route_frag.content_frag.is_none() {
                        #[cfg(feature = "shards")]
                        let content_name = crate::resolve_slot_name(
                            protocol,
                            walk.resident,
                            route_frag.content_frag,
                        );
                        #[cfg(not(feature = "shards"))]
                        let content_name = protocol.slot_name(route_frag.content_frag);
                        stack.push(QueuedFragment {
                            slot: route_frag.content_frag,
                            name: content_name,
                            inventoryable: false,
                            route_base: queued.route_base,
                        });
                    }
                    if is_selected && !route_frag.target_frag.is_none() {
                        let child_route_base = match (&matched_route, request_path) {
                            (Some((_, rm)), Some(path)) => arena.intern_owned(
                                route_matcher::compute_route_base(path, rm.consumed_segments),
                            ),
                            _ => queued.route_base,
                        };
                        let comp_name = protocol.str(route_frag.target_name);
                        stack.push(QueuedFragment {
                            slot: route_frag.target_frag,
                            name: Some(comp_name),
                            inventoryable: protocol
                                .component_by_tag(comp_name)
                                .is_some_and(has_template_payload),
                            route_base: child_route_base,
                        });

                        collect_route_boundary_components(
                            &[route_idx],
                            child_route_base,
                            protocol,
                            &mut stack,
                        );

                        let kids = protocol.route_child_indices(route_frag);
                        if !kids.is_empty() {
                            if let Some(path) = request_path {
                                walk_route_children(
                                    kids,
                                    child_route_base,
                                    &mut stack,
                                    arena,
                                    &ChildWalkCtx {
                                        request_path: path,
                                        protocol,
                                        route_index,
                                    },
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    component_ids
}

fn select_best_child_route(
    protocol: &CompactProtocol,
    children: &[u32],
    request_path: &str,
    route_base: &str,
    route_index: &CompiledRouteIndex,
) -> Option<(usize, route_matcher::RouteMatch)> {
    let request_segments = route_matcher::split_request_path(request_path);
    let mut best: Option<(usize, route_matcher::RouteMatch)> = None;
    for (idx, &route_idx) in children.iter().enumerate() {
        let Some(child) = protocol.routes.get(route_idx as usize) else {
            continue;
        };
        if let Some(m) = route_matcher::match_route_indexed_with_segments(
            route_index,
            protocol.str(child.path),
            route_base,
            &request_segments,
            child.exact(),
        ) {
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

fn walk_route_children<'protocol>(
    children: &'protocol [u32],
    route_base: u32,
    stack: &mut Vec<QueuedFragment<'protocol>>,
    arena: &mut RouteBaseArena,
    ctx: &ChildWalkCtx<'protocol, '_>,
) {
    let mut current = children;
    let mut base = route_base;

    loop {
        let matched = select_best_child_route(
            ctx.protocol,
            current,
            ctx.request_path,
            arena.get(base),
            ctx.route_index,
        );
        let Some((idx, rm)) = matched else {
            break;
        };
        let Some(&route_idx) = current.get(idx) else {
            break;
        };
        let Some(matched) = ctx.protocol.routes.get(route_idx as usize) else {
            break;
        };
        if matched.target_frag.is_none() {
            break;
        }

        let child_base = if rm.consumed_segments > 0 {
            arena.intern_owned(route_matcher::compute_route_base(
                ctx.request_path,
                rm.consumed_segments,
            ))
        } else {
            base
        };

        let comp_name = ctx.protocol.str(matched.target_name);
        stack.push(QueuedFragment {
            slot: matched.target_frag,
            name: Some(comp_name),
            inventoryable: ctx
                .protocol
                .component_by_tag(comp_name)
                .is_some_and(has_template_payload),
            route_base: child_base,
        });

        for sid in [matched.pending_component, matched.error_component] {
            if !sid.is_empty() {
                let cname = ctx.protocol.str(sid);
                stack.push(QueuedFragment {
                    slot: ctx.protocol.named_root(cname).unwrap_or(FragId::NONE),
                    name: Some(cname),
                    inventoryable: ctx
                        .protocol
                        .component_by_tag(cname)
                        .is_some_and(has_template_payload),
                    route_base: child_base,
                });
            }
        }

        let kids = ctx.protocol.route_child_indices(matched);
        if kids.is_empty() {
            break;
        }
        current = kids;
        base = child_base;
    }
}

fn collect_route_boundary_components<'protocol>(
    routes: &[u32],
    route_base: u32,
    protocol: &'protocol CompactProtocol,
    stack: &mut Vec<QueuedFragment<'protocol>>,
) {
    let mut remaining: Vec<u32> = routes.to_vec();
    while let Some(route_idx) = remaining.pop() {
        let Some(route) = protocol.routes.get(route_idx as usize) else {
            continue;
        };
        for sid in [route.pending_component, route.error_component] {
            if sid.is_empty() {
                continue;
            }
            let cname = protocol.str(sid);
            stack.push(QueuedFragment {
                slot: protocol.named_root(cname).unwrap_or(FragId::NONE),
                name: Some(cname),
                inventoryable: protocol
                    .component_by_tag(cname)
                    .is_some_and(has_template_payload),
                route_base,
            });
        }
        remaining.extend_from_slice(protocol.route_child_indices(route));
    }
}

pub fn collect_nested_route_params(
    protocol: &Protocol,
    entry_id: &str,
    request_path: &str,
) -> HashMap<String, String> {
    let route_index = protocol.route_index();
    let protocol = protocol.protocol();
    let mut all_params = HashMap::new();
    let Some(entry_slot) = protocol.named_root(entry_id) else {
        return all_params;
    };
    let mut visited_fragments = Vec::new();
    let mut arena = RouteBaseArena::new();
    let mut stack = vec![QueuedFragment {
        slot: entry_slot,
        name: Some(entry_id),
        inventoryable: false,
        route_base: RouteBaseArena::ROOT,
    }];

    while let Some(queued) = stack.pop() {
        if queued.slot.is_none() || !mark_fragment_visited(&mut visited_fragments, &queued, true) {
            continue;
        }

        let ops = protocol.body.slot_ops(queued.slot.0 as usize);
        let matched_route = route_renderer::find_best_route_match(
            protocol,
            ops,
            request_path,
            arena.get(queued.route_base),
            route_index,
        );

        for (frag_idx, &op) in ops.iter().enumerate() {
            match op {
                CompactOp::Component { target, .. } | CompactOp::IfCond { target, .. } => {
                    stack.push(QueuedFragment {
                        slot: target,
                        name: None,
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::ForLoop(fl_idx) => {
                    let fl = protocol.body.for_loops[fl_idx as usize];
                    stack.push(QueuedFragment {
                        slot: fl.target,
                        name: None,
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::Route(route_idx) => {
                    let Some(route_frag) = protocol.routes.get(route_idx as usize) else {
                        continue;
                    };
                    let is_selected = matched_route
                        .as_ref()
                        .is_some_and(|(best_idx, _)| *best_idx == frag_idx);
                    if is_selected && !route_frag.target_frag.is_none() {
                        if let Some((_, ref rm)) = matched_route {
                            for (name, value) in &rm.params {
                                all_params.insert(name.clone(), value.clone());
                            }
                            let child_route_base =
                                arena.intern_owned(route_matcher::compute_route_base(
                                    request_path,
                                    rm.consumed_segments,
                                ));
                            stack.push(QueuedFragment {
                                slot: route_frag.target_frag,
                                name: None,
                                inventoryable: false,
                                route_base: child_route_base,
                            });
                            collect_params_from_children(
                                protocol.route_child_indices(route_frag),
                                arena.get(child_route_base),
                                &mut all_params,
                                &ChildWalkCtx {
                                    request_path,
                                    protocol,
                                    route_index,
                                },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    all_params
}

fn collect_params_from_children(
    children: &[u32],
    route_base: &str,
    all_params: &mut HashMap<String, String>,
    ctx: &ChildWalkCtx<'_, '_>,
) {
    let mut current = children;
    let mut base = route_base.to_string();

    while let Some((idx, rm)) = select_best_child_route(
        ctx.protocol,
        current,
        ctx.request_path,
        &base,
        ctx.route_index,
    ) {
        all_params.extend(rm.params);
        let matched = &ctx.protocol.routes[current[idx] as usize];
        let kids = ctx.protocol.route_child_indices(matched);
        if kids.is_empty() {
            break;
        }
        if rm.consumed_segments > 0 {
            base = route_matcher::compute_route_base(ctx.request_path, rm.consumed_segments);
        }
        current = kids;
    }
}

// ── Partial Response ────────────────────────────────────────────────

/// Resolve `{param}` placeholders in a list of tag templates.
///
/// Replaces `{paramName}` with the actual value from `params`.
/// Tags without placeholders are returned as-is. Missing params
/// result in the placeholder being left unresolved (defensive).
pub(crate) fn resolve_tag_templates(
    templates: &[String],
    params: &HashMap<String, String>,
) -> Vec<String> {
    let mut resolved = Vec::with_capacity(templates.len());
    for template in templates {
        if !template.contains('{') {
            resolved.push(template.clone());
            continue;
        }
        let mut result = String::with_capacity(template.len());
        let mut rest = template.as_str();
        while let Some(open) = rest.find('{') {
            result.push_str(&rest[..open]);
            rest = &rest[open + 1..];
            if let Some(close) = rest.find('}') {
                let name = &rest[..close];
                if let Some(value) = params.get(name) {
                    result.push_str(value);
                } else {
                    result.push('{');
                    result.push_str(name);
                    result.push('}');
                }
                rest = &rest[close + 1..];
            } else {
                result.push('{');
            }
        }
        result.push_str(rest);
        resolved.push(result);
    }
    resolved
}

/// Single-pass graph walk that collects both inventoryable component names
/// and the matched route chain. Eliminates the duplicate graph traversal
/// that previously existed in `render_partial`.
fn route_chain_entry_from_compact(
    protocol: &CompactProtocol,
    route: &CompactRoute,
    params: HashMap<String, String>,
) -> RouteChainEntry {
    RouteChainEntry {
        component: protocol.str(route.target_name).to_owned(),
        path: protocol.str(route.path).to_owned(),
        params,
        exact: route.exact(),
        allowed_query: protocol.str(route.allowed_query).to_owned(),
        keep_alive: route.keep_alive(),
        cache_tags: protocol
            .route_cache_tags(route)
            .iter()
            .map(|&id| protocol.str(id).to_owned())
            .collect(),
        invalidates: protocol
            .route_invalidates(route)
            .iter()
            .map(|&id| protocol.str(id).to_owned())
            .collect(),
        pending_component: protocol.str(route.pending_component).to_owned(),
        error_component: protocol.str(route.error_component).to_owned(),
    }
}

fn collect_inventory_and_chain<'a>(
    protocol: &'a CompactProtocol,
    entry_id: &'a str,
    request_path: &str,
    index: &mut RequestProtocolIndex<'a>,
) -> Result<(Vec<String>, Vec<RouteChainEntry>), HandlerError> {
    let mut visited_fragments = Vec::new();
    let mut seen_components = HashSet::new();
    let has_client_fragments = !protocol.client_fragments.is_empty();
    let mut component_ids: Vec<String> = Vec::new();
    let mut chain = Vec::new();
    let mut arena = RouteBaseArena::new();
    let mut visited_client_frags: HashSet<&str> = HashSet::new();
    let mut stack = vec![QueuedFragment {
        slot: index.lookup_slot(protocol, entry_id),
        name: Some(entry_id),
        inventoryable: false,
        route_base: RouteBaseArena::ROOT,
    }];

    while let Some(queued) = stack.pop() {
        let name = queued
            .name
            .or_else(|| index.slot_name(protocol, queued.slot));
        if let Some(id) = name.filter(|s| !s.is_empty()) {
            if (queued.inventoryable
                || (has_client_fragments && protocol.client_fragment(id).is_some()))
                && seen_components.insert(id)
            {
                component_ids.push(id.to_owned());
            }
            if has_client_fragments && visited_client_frags.insert(id) {
                if let Some(fragment) = protocol.client_fragment(id) {
                    for &dep_id in protocol.client_fragment_deps(fragment) {
                        let dep = protocol.str(dep_id);
                        stack.push(QueuedFragment {
                            slot: index.lookup_slot(protocol, dep),
                            name: Some(dep),
                            inventoryable: true,
                            route_base: queued.route_base,
                        });
                    }
                }
            }
        }

        if queued.slot.is_none() || !mark_fragment_visited(&mut visited_fragments, &queued, true) {
            continue;
        }
        let Some((body, local_slot)) = index.resolve_slot(protocol, queued.slot)? else {
            continue;
        };

        let ops = body.slot_ops(local_slot);
        let matched_route = route_renderer::find_best_route_match(
            protocol,
            ops,
            request_path,
            arena.get(queued.route_base),
            index.route_index,
        );

        for (frag_idx, &op) in ops.iter().enumerate() {
            match op {
                CompactOp::Component { target, .. } => {
                    stack.push(QueuedFragment {
                        slot: target,
                        name: index.slot_name(protocol, target),
                        inventoryable: true,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::ForLoop(fl_idx) => {
                    let fl = body.for_loops[fl_idx as usize];
                    stack.push(QueuedFragment {
                        slot: fl.target,
                        name: None,
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::IfCond { target, lazy, .. }
                    if !lazy
                        || index.active_lazy.is_some_and(|active| {
                            index
                                .slot_name(protocol, target)
                                .is_some_and(|n| active.contains(n))
                        }) =>
                {
                    stack.push(QueuedFragment {
                        slot: target,
                        name: index.slot_name(protocol, target),
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::Attribute { operand, flags, .. }
                    if (flags & ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
                {
                    stack.push(QueuedFragment {
                        slot: FragId(operand),
                        name: None,
                        inventoryable: false,
                        route_base: queued.route_base,
                    });
                }
                CompactOp::AttributeExt(idx) => {
                    let ext = body.attr_ext[idx as usize];
                    if !ext.template.is_none() {
                        stack.push(QueuedFragment {
                            slot: ext.template,
                            name: None,
                            inventoryable: false,
                            route_base: queued.route_base,
                        });
                    }
                }
                CompactOp::Route(route_idx) => {
                    let Some(route_frag) = protocol.routes.get(route_idx as usize) else {
                        continue;
                    };
                    let is_selected = matched_route
                        .as_ref()
                        .is_some_and(|(best_idx, _)| *best_idx == frag_idx);
                    if is_selected && !route_frag.content_frag.is_none() {
                        stack.push(QueuedFragment {
                            slot: route_frag.content_frag,
                            name: index.slot_name(protocol, route_frag.content_frag),
                            inventoryable: false,
                            route_base: queued.route_base,
                        });
                    }
                    if is_selected && !route_frag.target_frag.is_none() {
                        if let Some((_, ref rm)) = matched_route {
                            chain.push(route_chain_entry_from_compact(
                                protocol,
                                route_frag,
                                rm.params.clone(),
                            ));
                            let child_route_base =
                                arena.intern_owned(route_matcher::compute_route_base(
                                    request_path,
                                    rm.consumed_segments,
                                ));
                            let comp_name = protocol.str(route_frag.target_name);
                            stack.push(QueuedFragment {
                                slot: route_frag.target_frag,
                                name: Some(comp_name),
                                inventoryable: protocol
                                    .component_by_tag(comp_name)
                                    .is_some_and(has_template_payload),
                                route_base: child_route_base,
                            });
                            collect_route_boundary_components(
                                &[route_idx],
                                child_route_base,
                                protocol,
                                &mut stack,
                            );
                            let kids = protocol.route_child_indices(route_frag);
                            if !kids.is_empty() {
                                walk_children_for_inventory_and_chain(
                                    kids,
                                    child_route_base,
                                    ChainWalkSinks {
                                        stack: &mut stack,
                                        chain: &mut chain,
                                        arena: &mut arena,
                                    },
                                    &ChildWalkCtx {
                                        request_path,
                                        protocol,
                                        route_index: index.route_index,
                                    },
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok((component_ids, chain))
}

struct ChainWalkSinks<'walk, 'protocol> {
    stack: &'walk mut Vec<QueuedFragment<'protocol>>,
    chain: &'walk mut Vec<RouteChainEntry>,
    arena: &'walk mut RouteBaseArena,
}

fn walk_children_for_inventory_and_chain<'protocol>(
    children: &'protocol [u32],
    route_base: u32,
    sinks: ChainWalkSinks<'_, 'protocol>,
    ctx: &ChildWalkCtx<'protocol, '_>,
) {
    let ChainWalkSinks {
        stack,
        chain,
        arena,
    } = sinks;
    let mut current = children;
    let mut base = route_base;

    loop {
        let matched = select_best_child_route(
            ctx.protocol,
            current,
            ctx.request_path,
            arena.get(base),
            ctx.route_index,
        );
        let Some((idx, rm)) = matched else {
            break;
        };
        let Some(&route_idx) = current.get(idx) else {
            break;
        };
        let Some(matched) = ctx.protocol.routes.get(route_idx as usize) else {
            break;
        };
        if matched.target_frag.is_none() {
            break;
        }

        let child_base = if rm.consumed_segments > 0 {
            arena.intern_owned(route_matcher::compute_route_base(
                ctx.request_path,
                rm.consumed_segments,
            ))
        } else {
            base
        };

        chain.push(route_chain_entry_from_compact(
            ctx.protocol,
            matched,
            rm.params,
        ));
        let comp_name = ctx.protocol.str(matched.target_name);
        stack.push(QueuedFragment {
            slot: matched.target_frag,
            name: Some(comp_name),
            inventoryable: ctx
                .protocol
                .component_by_tag(comp_name)
                .is_some_and(has_template_payload),
            route_base: child_base,
        });

        let kids = ctx.protocol.route_child_indices(matched);
        if kids.is_empty() {
            break;
        }
        current = kids;
        base = child_base;
    }
}

/// Produce state-free partial-navigation metadata for NDJSON chunk 1.
///
/// Returns the matched route chain, templates, inventory, and cache tags.
/// State is intentionally excluded so a streaming host can send it later.
/// Use [`render_partial`] for a complete JSON response.
///
/// Returns a `serde_json::Value` object with fields:
/// - `componentStyles`: versioned tree-local resources and ordered closures
/// - `templates`: client template metadata keyed by component tag (inventory-filtered)
/// - `inventory`: updated hex bitmask
/// - `path`: the request path
/// - `chain`: matched route chain array
/// - `cacheTags`: resolved cache tags from the full route chain (union of all levels)
#[cfg(test)]
fn render_partial_metadata(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: &str,
    inventory_hex: &str,
    index: &mut ProtocolIndex,
) -> Result<Value, HandlerError> {
    let mut request_index = index.request_index();
    render_partial_indexed(
        protocol,
        entry_id,
        request_path,
        inventory_hex,
        &mut request_index,
    )
}

#[cfg(all(test, feature = "serde-json"))]
fn render_partial(
    protocol: &CompactProtocol,
    state: Value,
    entry_id: &str,
    request_path: &str,
    inventory_hex: &str,
) -> Result<Value, HandlerError> {
    let mut index = ProtocolIndex::new(protocol);
    let mut request_index = index.request_index();
    let (response, state_selection, _) = render_partial_indexed_with_state(
        protocol,
        entry_id,
        request_path,
        inventory_hex,
        &mut request_index,
    )?;
    let mut response = response.into_serde_map();
    response.insert("state".into(), select_owned_state(state, &state_selection)?);
    Ok(Value::Object(response))
}

#[cfg(all(test, feature = "serde-json"))]
fn render_partial_indexed<'a>(
    protocol: &'a CompactProtocol,
    entry_id: &'a str,
    request_path: &'a str,
    inventory_hex: &str,
    index: &mut RequestProtocolIndex<'a>,
) -> Result<Value, HandlerError> {
    render_partial_indexed_with_state(protocol, entry_id, request_path, inventory_hex, index)
        .map(|(response, _, _)| Value::Object(response.into_serde_map()))
}

struct NavigationState<'a> {
    whole: StateSelection<'a>,
    events: Option<ReadSelection<'a>>,
}

pub(super) struct PartialResponseBody<'a> {
    build_id: &'a str,
    style_inventory: String,
    component_styles: BorrowedComponentStyleDelta<'a>,
    templates: Vec<(&'a str, &'a str)>,
    static_hosts: Vec<&'a str>,
    path: &'a str,
    chain: Vec<RouteChainEntry>,
    cache_tags: Vec<String>,
}

impl PartialResponseBody<'_> {
    /// Emit all non-`state` fields followed by trailing commas so the caller
    /// appends `"state":...}` directly into the same output buffer.
    pub(super) fn write_fields_json(&self, out: &mut Vec<u8>) {
        if crate::serde_json_preserves_order() {
            self.write_build_id(out);
            self.write_style_inventory(out);
            self.write_component_styles(out);
            self.write_templates(out);
            self.write_static_hosts(out);
            self.write_path(out);
            self.write_chain(out);
            self.write_cache_tags(out);
        } else {
            self.write_build_id(out);
            self.write_cache_tags(out);
            self.write_chain(out);
            self.write_component_styles(out);
            self.write_path(out);
            self.write_static_hosts(out);
            self.write_style_inventory(out);
            self.write_templates(out);
        }
    }

    fn write_build_id(&self, out: &mut Vec<u8>) {
        if !self.build_id.is_empty() {
            out.extend_from_slice(br#""buildId":"#);
            write_json_str(out, self.build_id);
            out.push(b',');
        }
    }

    fn write_style_inventory(&self, out: &mut Vec<u8>) {
        if !self.build_id.is_empty() || !self.style_inventory.is_empty() {
            out.extend_from_slice(br#""styleInventory":"#);
            write_json_str(out, &self.style_inventory);
            out.push(b',');
        }
    }

    fn write_component_styles(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(br#""componentStyles":"#);
        self.component_styles.write_json(out);
        out.push(b',');
    }

    fn write_templates(&self, out: &mut Vec<u8>) {
        if !self.templates.is_empty() {
            out.extend_from_slice(br#""templates":{"#);
            for (idx, &(tag, html)) in self.templates.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_json_str(out, tag);
                out.push(b':');
                write_json_str(out, html);
            }
            out.extend_from_slice(b"},");
        }
    }

    fn write_static_hosts(&self, out: &mut Vec<u8>) {
        if !self.static_hosts.is_empty() {
            out.extend_from_slice(br#""staticHosts":["#);
            for (idx, host) in self.static_hosts.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_json_str(out, host);
            }
            out.extend_from_slice(b"],");
        }
    }

    fn write_path(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(br#""path":"#);
        write_json_str(out, self.path);
        out.push(b',');
    }

    fn write_chain(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(br#""chain":["#);
        for (idx, entry) in self.chain.iter().enumerate() {
            if idx > 0 {
                out.push(b',');
            }
            entry.write_json(out);
        }
        out.extend_from_slice(b"],");
    }

    fn write_cache_tags(&self, out: &mut Vec<u8>) {
        if !self.cache_tags.is_empty() {
            out.extend_from_slice(br#""cacheTags":["#);
            for (idx, tag) in self.cache_tags.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_json_str(out, tag);
            }
            out.extend_from_slice(b"],");
        }
    }

    #[cfg(feature = "serde-json")]
    fn into_serde_map(self) -> Map<String, Value> {
        let mut result = Map::with_capacity(8);
        if !self.build_id.is_empty() {
            result.insert("buildId".into(), Value::String(self.build_id.to_owned()));
        }
        if !self.build_id.is_empty() || !self.style_inventory.is_empty() {
            result.insert("styleInventory".into(), Value::String(self.style_inventory));
        }
        result.insert(
            "componentStyles".into(),
            self.component_styles.to_serde_value(),
        );
        if !self.templates.is_empty() {
            let mut tmpl = Map::with_capacity(self.templates.len());
            for (tag, html) in self.templates {
                tmpl.insert(tag.to_owned(), Value::String(html.to_owned()));
            }
            result.insert("templates".into(), Value::Object(tmpl));
        }
        if !self.static_hosts.is_empty() {
            result.insert(
                "staticHosts".into(),
                Value::Array(
                    self.static_hosts
                        .into_iter()
                        .map(|s| Value::String(s.to_owned()))
                        .collect(),
                ),
            );
        }
        result.insert("path".into(), Value::String(self.path.to_owned()));
        result.insert(
            "chain".into(),
            Value::Array(self.chain.iter().map(RouteChainEntry::to_json).collect()),
        );
        if !self.cache_tags.is_empty() {
            result.insert(
                "cacheTags".into(),
                Value::Array(self.cache_tags.into_iter().map(Value::String).collect()),
            );
        }
        result
    }
}

fn render_partial_indexed_with_state<'a>(
    protocol: &'a CompactProtocol,
    entry_id: &'a str,
    request_path: &'a str,
    inventory_hex: &str,
    index: &mut RequestProtocolIndex<'a>,
) -> Result<(PartialResponseBody<'a>, NavigationState<'a>, bool), HandlerError> {
    // Single-pass walk: collect both inventory components and route chain.
    let (component_ids, mut chain) =
        collect_inventory_and_chain(protocol, entry_id, request_path, index)?;
    let matched = route_chain_matches(&chain, request_path);
    let tags = component_ids.iter().map(String::as_str);
    let whole = crate::collect_navigation_state(protocol, tags.clone());
    let events = match whole.key_view() {
        Some(keys) => hydration_reads::select(protocol, tags, keys, false)?,
        None => None,
    };
    let state_selection = NavigationState { whole, events };

    let client_style_inventory = resolve_client_inventory(
        &protocol.build_id,
        if inventory_hex.is_empty() {
            None
        } else {
            Some(inventory_hex)
        },
    )?;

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

    let assets =
        collect_component_assets(protocol, &component_ids, &client_style_inventory, index)?;
    let style_inv = borrowed_style_inventory(&assets.component_styles, index.style_resource_index)?;

    let cache_tags = if all_resolved_tags.is_empty() {
        Vec::new()
    } else {
        let mut seen = HashSet::new();
        all_resolved_tags
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .collect()
    };

    Ok((
        PartialResponseBody {
            build_id: protocol.build_id.as_ref(),
            style_inventory: style_inv,
            component_styles: assets.component_styles,
            templates: assets.templates,
            static_hosts: assets.static_hosts,
            path: request_path,
            chain,
            cache_tags,
        },
        state_selection,
        matched,
    ))
}

/// Maximum number of HTTP `Link` preload hints emitted on a partial response.
#[cfg(feature = "serde-json")]
const MAX_PARTIAL_PRELOAD_HINTS: usize = 16;

/// Asset base resolved for a prepared partial navigation.
#[cfg(feature = "serde-json")]
enum PartialAssetBase {
    /// Request-effective base (validated `$webui.assetBase` override, else build default).
    Effective(Option<String>),
    /// Request supplied an invalid `$webui.assetBase`; omit preload `Link` hints.
    InvalidRequestOverride,
}

/// A serializable navigation response with projected state and route-match status.
///
/// Returned by [`Protocol::prepare_partial`]. Its JSON representation preserves
/// the complete partial-navigation schema; the match status is not serialized.
#[cfg(feature = "serde-json")]
#[must_use]
pub struct PartialNavigation {
    response: PartialResponseWithState<Value>,
    matched: bool,
    asset_base: PartialAssetBase,
}

#[cfg(feature = "serde-json")]
impl serde::Serialize for PartialNavigation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.response.serialize(serializer)
    }
}

#[cfg(feature = "serde-json")]
impl PartialNavigation {
    /// Whether the request matched an application route rather than only its shell.
    #[must_use]
    pub fn is_match(&self) -> bool {
        self.matched
    }

    /// Effective asset base for this response (`$webui.assetBase` override, else
    /// the protocol's build default), or `None` when unset or invalid.
    #[must_use]
    pub fn asset_base(&self) -> Option<&str> {
        match &self.asset_base {
            PartialAssetBase::Effective(base) => base.as_deref(),
            PartialAssetBase::InvalidRequestOverride => None,
        }
    }

    /// Build a bounded HTTP `Link` header value (`<href>; rel=preload; as=style`)
    /// for delta Link-strategy stylesheets introduced by this partial response.
    ///
    /// Returns `None` when the partial carries no Link stylesheets (for example
    /// under `style`/`module` CSS or when the client's inventory already covers
    /// all route styles), when the request supplied an invalid `$webui.assetBase`,
    /// or when the effective base cannot anchor base-relative paths (RFC 8288
    /// resolves relative `Link` targets against the response URL rather than
    /// `<base href>`, so unanchored relative bases like `static/` are omitted).
    /// Unsafe hrefs are skipped and output is capped at 16 hints.
    #[must_use]
    pub fn preload_link_header(&self, asset_base: Option<&str>) -> Option<String> {
        let effective = match &self.asset_base {
            PartialAssetBase::Effective(base) => base.as_deref(),
            PartialAssetBase::InvalidRequestOverride => return None,
        };
        let styles = self.response.response.get("componentStyles")?.as_object()?;
        if styles.get("strategy")?.as_str() != Some("link") {
            return None;
        }
        let resources = styles.get("resources")?.as_object()?;
        if resources.is_empty() {
            return None;
        }
        let base = asset_base
            .filter(|value| !value.is_empty())
            .or(effective)
            .filter(|value| is_safe_link_header_uri(value) && is_anchored_link_uri(value));
        let mut header = String::new();
        let mut count = 0usize;
        for resource in resources.values() {
            if count >= MAX_PARTIAL_PRELOAD_HINTS {
                break;
            }
            let Some(href) = resource
                .as_object()
                .filter(|obj| obj.get("kind").and_then(Value::as_str) == Some("link"))
                .and_then(|obj| obj.get("href"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if href.is_empty() || !is_safe_link_header_uri(href) {
                continue;
            }
            let relative = crate::is_base_relative(href);
            if relative && base.is_none() {
                continue;
            }
            if !relative && !is_anchored_link_uri(href) {
                continue;
            }
            if count > 0 {
                header.push_str(", ");
            }
            header.push('<');
            push_partial_link_href(&mut header, base, href);
            header.push_str(">; rel=preload; as=style");
            count += 1;
        }
        if count == 0 {
            None
        } else {
            Some(header)
        }
    }
}

#[cfg(feature = "serde-json")]
fn is_safe_link_header_uri(value: &str) -> bool {
    value.bytes().all(|byte| {
        (0x21..=0x7E).contains(&byte)
            && !matches!(byte, b'<' | b'>' | b';' | b',' | b'"' | b'\'' | b'\\')
    })
}

#[cfg(feature = "serde-json")]
fn is_anchored_link_uri(value: &str) -> bool {
    (value.starts_with('/') && !value.starts_with("//"))
        || value.starts_with("https://")
        || value.starts_with("http://")
}

#[cfg(feature = "serde-json")]
fn push_partial_link_href(out: &mut String, base: Option<&str>, href: &str) {
    if let Some(base) = base.filter(|_| crate::is_base_relative(href)) {
        out.push_str(base);
        if !base.ends_with('/') {
            out.push('/');
        }
    }
    out.push_str(href);
}

pub(crate) fn route_chain_matches(chain: &[RouteChainEntry], request_path: &str) -> bool {
    if request_path
        .split_once('?')
        .map_or(request_path, |(path, _)| path)
        == "/"
    {
        return !chain.is_empty();
    }
    match chain {
        [] => false,
        [only] => only.path != "/",
        _ => true,
    }
}

#[cfg(feature = "serde-json")]
fn select_owned_state(
    state: Value,
    selection: &NavigationState<'_>,
) -> Result<Value, HandlerError> {
    let state_keys = match &selection.whole {
        StateSelection::Full => {
            let mut state = state;
            if let Value::Object(state) = &mut state {
                state.remove(crate::STATE_INJECT_KEY);
            }
            return Ok(state);
        }
        StateSelection::Keys(keys) => keys.as_slice(),
        StateSelection::BorrowedKeys(keys) => *keys,
        // Streaming's key-ID projection never reaches partial navigation.
        StateSelection::KeyBoxed(_)
        | StateSelection::KeyIds(_)
        | StateSelection::FullExceptKeyIds(_) => {
            return Err(unexpected_key_id_selection());
        }
    };
    let Value::Object(mut source) = state else {
        return Ok(Value::Object(Map::new()));
    };
    let mut projected = Map::with_capacity(state_keys.len().min(source.len()));
    for &key in state_keys {
        if key == crate::STATE_INJECT_KEY {
            continue;
        }
        if let Some(value) = source.remove(key) {
            projected.insert(key.to_owned(), value);
        }
    }
    if let Some(events) = &selection.events {
        events.take_present(&mut source, &mut projected)?;
    }
    Ok(Value::Object(projected))
}

/// Produce a JSON response for a POST mutation action.
///
/// Walks the matched route chain, resolves `invalidates` tag templates
/// with actual param values, and returns them alongside the application
/// state. Host servers call this for `POST` requests to route paths.
///
/// Returns a `serde_json::Value` object with fields:
/// - `state`: the application state passed through
/// - `invalidateTags`: resolved invalidation tags from the matched leaf route
/// - `path`: the request path
#[cfg(test)]
fn render_action_response(
    protocol: &CompactProtocol,
    state: Value,
    entry_id: &str,
    request_path: &str,
    index: &mut ProtocolIndex,
) -> Value {
    let mut request_index = index.request_index();
    render_action_response_indexed(protocol, state, entry_id, request_path, &mut request_index)
}

#[cfg(test)]
fn render_action_response_indexed(
    protocol: &CompactProtocol,
    state: Value,
    entry_id: &str,
    request_path: &str,
    index: &mut RequestProtocolIndex<'_>,
) -> Value {
    let chain = collect_route_chain(protocol, entry_id, request_path, index.route_index);

    let mut accumulated_params: HashMap<String, String> = HashMap::new();
    let mut all_invalidates: Vec<String> = Vec::new();

    for entry in &chain {
        for (k, v) in &entry.params {
            accumulated_params.insert(k.clone(), v.clone());
        }
        let resolved = resolve_tag_templates(&entry.invalidates, &accumulated_params);
        all_invalidates.extend(resolved);
    }

    let mut seen = HashSet::new();
    let deduped: Vec<Value> = all_invalidates
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .map(Value::String)
        .collect();

    let mut result = serde_json::Map::with_capacity(3);
    result.insert("state".into(), state);
    result.insert("invalidateTags".into(), Value::Array(deduped));
    result.insert("path".into(), Value::String(request_path.to_string()));
    Value::Object(result)
}

/// Shared helper: collect style metadata, FAST legacy templates, and scriptless static-host tags.
fn collect_component_assets<'a>(
    protocol: &'a CompactProtocol,
    tags: &[String],
    client_style_inventory: &[u8],
    index: &RequestProtocolIndex<'_>,
) -> Result<ComponentAssets<'a>, HandlerError> {
    let borrowed_tags: Vec<&'a str> = tags
        .iter()
        .filter_map(|tag| {
            protocol
                .component_by_tag(tag)
                .map(|c| protocol.str(c.tag))
                .or_else(|| protocol.style_closure(tag).map(|c| protocol.str(c.root)))
                .or_else(|| protocol.client_fragment(tag).map(|c| protocol.str(c.id)))
                .or_else(|| {
                    protocol
                        .named_root(tag)
                        .and_then(|slot| protocol.slot_name(slot))
                })
        })
        .collect();
    let component_styles = collect_borrowed_component_style_delta(
        protocol,
        borrowed_tags.iter().copied(),
        client_style_inventory,
        index.style_resource_index,
        index.style_chunk_index,
    )?;
    let mut templates = Vec::new();
    let mut static_hosts = Vec::new();

    // Sort for deterministic output (reproducible responses, cache keys)
    let mut sorted_tags = borrowed_tags;
    crate::small_sort::sort(&mut sorted_tags);

    for tag in sorted_tags {
        let Some(payload) = protocol.client_template(tag) else {
            continue;
        };
        if payload.has_webui_template {
            if payload.is_template_host {
                static_hosts.push(tag);
            }
            continue;
        }
        if !payload.legacy_html.is_empty() {
            templates.push((tag, payload.legacy_html));
        }
    }

    Ok(ComponentAssets {
        component_styles,
        templates,
        static_hosts,
    })
}

// ── Route Chain ─────────────────────────────────────────────────────

/// A single entry in the matched route chain, one per nesting level.
#[derive(Debug, Clone)]
pub struct RouteChainEntry {
    /// Component tag name for this route level.
    pub component: String,
    /// The route path pattern (as declared in the template).
    pub path: String,
    /// Bound route parameters at this level.
    pub params: HashMap<String, String>,
    /// Whether this route requires an exact match.
    pub exact: bool,
    /// Comma-separated allowlist of query parameters forwarded as attributes.
    pub allowed_query: String,
    /// When true, the router keeps the component alive across navigations.
    pub keep_alive: bool,
    /// Cache tag templates from the proto (e.g. `["thread:{threadId}", "inbox"]`).
    pub cache_tags: Vec<String>,
    /// Invalidation tag templates from the proto.
    pub invalidates: Vec<String>,
    /// Component tag name for pending/loading UI.
    pub pending_component: String,
    /// Component tag name for error boundary UI.
    pub error_component: String,
}

pub(crate) struct RouteChainPlan {
    pub(crate) entries: Vec<RouteChainEntry>,
    pub(crate) document_style_targets: Vec<bool>,
}

impl RouteChainEntry {
    /// Serialize this entry directly as canonical compact JSON bytes into `out`
    /// with keys in deterministic alphabetical order.
    pub(crate) fn write_json(&self, out: &mut Vec<u8>) {
        out.push(b'{');
        if !self.allowed_query.is_empty() {
            out.extend_from_slice(br#""allowedQuery":"#);
            write_json_str(out, &self.allowed_query);
            out.push(b',');
        }
        out.extend_from_slice(br#""component":"#);
        write_json_str(out, &self.component);
        if !self.error_component.is_empty() {
            out.extend_from_slice(br#","errorComponent":"#);
            write_json_str(out, &self.error_component);
        }
        if self.exact {
            out.extend_from_slice(br#","exact":true"#);
        }
        if !self.invalidates.is_empty() {
            out.extend_from_slice(br#","invalidates":["#);
            for (idx, item) in self.invalidates.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_json_str(out, item);
            }
            out.push(b']');
        }
        if self.keep_alive {
            out.extend_from_slice(br#","keepAlive":true"#);
        }
        if !self.params.is_empty() {
            let mut pairs: Vec<(&str, &str)> = self
                .params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            crate::small_sort::sort_by_key(&mut pairs, |(k, _)| *k);
            out.extend_from_slice(br#","params":{"#);
            for (idx, &(k, v)) in pairs.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_json_str(out, k);
                out.push(b':');
                write_json_str(out, v);
            }
            out.push(b'}');
        }
        out.extend_from_slice(br#","path":"#);
        write_json_str(out, &self.path);
        if !self.pending_component.is_empty() {
            out.extend_from_slice(br#","pendingComponent":"#);
            write_json_str(out, &self.pending_component);
        }
        out.push(b'}');
    }

    /// Serialize this entry to a JSON value ready for inclusion in a partial response.
    #[cfg(feature = "serde-json")]
    #[must_use]
    pub fn to_json(&self) -> Value {
        // Insert keys in alphabetical order so output stays byte-identical
        // whether or not `serde_json/preserve_order` is enabled in the workspace.
        let mut obj = serde_json::Map::with_capacity(9);
        if !self.allowed_query.is_empty() {
            obj.insert(
                "allowedQuery".into(),
                Value::String(self.allowed_query.clone()),
            );
        }
        obj.insert("component".into(), Value::String(self.component.clone()));
        if !self.error_component.is_empty() {
            obj.insert(
                "errorComponent".into(),
                Value::String(self.error_component.clone()),
            );
        }
        if self.exact {
            obj.insert("exact".into(), Value::Bool(true));
        }
        if !self.invalidates.is_empty() {
            obj.insert(
                "invalidates".into(),
                Value::Array(
                    self.invalidates
                        .iter()
                        .map(|s| Value::String(s.clone()))
                        .collect(),
                ),
            );
        }
        if self.keep_alive {
            obj.insert("keepAlive".into(), Value::Bool(true));
        }
        if !self.params.is_empty() {
            let mut pairs: Vec<(&String, &String)> = self.params.iter().collect();
            crate::small_sort::sort_by_key(&mut pairs, |(k, _)| k.as_str());
            let mut params_obj = serde_json::Map::with_capacity(pairs.len());
            for (k, v) in pairs {
                params_obj.insert(k.clone(), Value::String(v.clone()));
            }
            obj.insert("params".into(), Value::Object(params_obj));
        }
        obj.insert("path".into(), Value::String(self.path.clone()));
        if !self.pending_component.is_empty() {
            obj.insert(
                "pendingComponent".into(),
                Value::String(self.pending_component.clone()),
            );
        }
        Value::Object(obj)
    }
}

/// Collect the matched route chain for a request path.
///
/// Walks the fragment graph from `entry_id`, follows the matched route at
/// each nesting level, and returns a chain entry per matched level.
#[cfg(test)]
pub(crate) fn collect_route_chain(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: &str,
    route_index: &CompiledRouteIndex,
) -> Vec<RouteChainEntry> {
    collect_route_chain_plan(protocol, entry_id, request_path, route_index).entries
}

struct RouteChainWork {
    slot: FragId,
    route_base: String,
    targets_document: bool,
}

pub(crate) fn collect_route_chain_plan(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: &str,
    route_index: &CompiledRouteIndex,
) -> RouteChainPlan {
    #[cfg(feature = "shards")]
    return collect_route_chain_plan_with_resident(
        protocol,
        entry_id,
        request_path,
        route_index,
        None,
    );
    #[cfg(not(feature = "shards"))]
    collect_route_chain_plan_inner(protocol, entry_id, request_path, route_index)
}

#[cfg(feature = "shards")]
pub(crate) fn collect_route_chain_plan_with_resident(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: &str,
    route_index: &CompiledRouteIndex,
    resident: Option<&crate::shards::store::ResidentSnapshot>,
) -> RouteChainPlan {
    collect_route_chain_plan_inner(protocol, entry_id, request_path, route_index, resident)
}

fn collect_route_chain_plan_inner(
    protocol: &CompactProtocol,
    entry_id: &str,
    request_path: &str,
    route_index: &CompiledRouteIndex,
    #[cfg(feature = "shards")] resident: Option<&crate::shards::store::ResidentSnapshot>,
) -> RouteChainPlan {
    let mut chain = Vec::new();
    let mut document_style_targets = Vec::new();
    #[cfg(feature = "shards")]
    let entry_slot = if let Some(res) = resident {
        res.directory.slot(entry_id).map(FragId)
    } else {
        protocol.named_root(entry_id)
    };
    #[cfg(not(feature = "shards"))]
    let entry_slot = protocol.named_root(entry_id);
    let Some(entry_slot) = entry_slot else {
        return RouteChainPlan {
            entries: chain,
            document_style_targets,
        };
    };
    let mut visited_fragments: Vec<(FragId, String)> = Vec::new();
    let mut stack = vec![RouteChainWork {
        slot: entry_slot,
        route_base: "/".to_string(),
        targets_document: !protocol.component_uses_shadow_dom(entry_id),
    }];

    while let Some(queued) = stack.pop() {
        if queued.slot.is_none() {
            continue;
        }
        match visited_fragments.binary_search_by(|(slot, base)| {
            slot.cmp(&queued.slot)
                .then_with(|| base.as_str().cmp(queued.route_base.as_str()))
        }) {
            Ok(_) => continue,
            Err(pos) => visited_fragments.insert(pos, (queued.slot, queued.route_base.clone())),
        }

        #[cfg(feature = "shards")]
        let resolved = crate::resolve_slot_body(protocol, resident, queued.slot)
            .ok()
            .flatten();
        #[cfg(not(feature = "shards"))]
        let resolved = crate::resolve_slot_body(protocol, queued.slot)
            .ok()
            .flatten();
        let Some((body, local_slot)) = resolved else {
            continue;
        };
        let ops = body.slot_ops(local_slot);

        let matched_route = route_renderer::find_best_route_match(
            protocol,
            ops,
            request_path,
            &queued.route_base,
            route_index,
        );

        for (frag_idx, &op) in ops.iter().enumerate() {
            match op {
                CompactOp::Component { target, comp, .. } => {
                    let uses_shadow = protocol
                        .component(comp)
                        .is_some_and(|c| c.uses_shadow_dom());
                    stack.push(RouteChainWork {
                        slot: target,
                        route_base: queued.route_base.clone(),
                        targets_document: queued.targets_document && !uses_shadow,
                    });
                }
                CompactOp::ForLoop(fl_idx) => {
                    let fl = body.for_loops[fl_idx as usize];
                    stack.push(RouteChainWork {
                        slot: fl.target,
                        route_base: queued.route_base.clone(),
                        targets_document: queued.targets_document,
                    });
                }
                CompactOp::IfCond { target, .. } => {
                    stack.push(RouteChainWork {
                        slot: target,
                        route_base: queued.route_base.clone(),
                        targets_document: queued.targets_document,
                    });
                }
                CompactOp::Route(route_idx) => {
                    let Some(route_frag) = protocol.routes.get(route_idx as usize) else {
                        continue;
                    };
                    let is_selected = matched_route
                        .as_ref()
                        .is_some_and(|(best_idx, _)| *best_idx == frag_idx);
                    if is_selected && !route_frag.target_frag.is_none() {
                        if let Some((_, ref rm)) = matched_route {
                            let comp_name = protocol.str(route_frag.target_name);
                            let targets_document = queued.targets_document
                                && !protocol.component_uses_shadow_dom(comp_name);
                            chain.push(route_chain_entry_from_compact(
                                protocol,
                                route_frag,
                                rm.params.clone(),
                            ));
                            document_style_targets.push(targets_document);

                            let child_route_base = route_matcher::compute_route_base(
                                request_path,
                                rm.consumed_segments,
                            );

                            stack.push(RouteChainWork {
                                slot: route_frag.target_frag,
                                route_base: child_route_base.clone(),
                                targets_document,
                            });

                            let mut output = RouteChainOutput {
                                entries: &mut chain,
                                document_style_targets: &mut document_style_targets,
                            };
                            collect_chain_from_children(
                                protocol.route_child_indices(route_frag),
                                &child_route_base,
                                targets_document,
                                &mut output,
                                &mut ChildWalkCtx {
                                    request_path,
                                    protocol,
                                    route_index,
                                },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    RouteChainPlan {
        entries: chain,
        document_style_targets,
    }
}

struct RouteChainOutput<'a> {
    entries: &'a mut Vec<RouteChainEntry>,
    document_style_targets: &'a mut Vec<bool>,
}

fn collect_chain_from_children(
    children: &[u32],
    route_base: &str,
    targets_document: bool,
    output: &mut RouteChainOutput<'_>,
    ctx: &mut ChildWalkCtx<'_, '_>,
) {
    let mut pending: Vec<(&[u32], String, bool)> =
        vec![(children, route_base.to_string(), targets_document)];

    while let Some((current, base, current_targets_document)) = pending.pop() {
        if let Some((idx, rm)) = select_best_child_route(
            ctx.protocol,
            current,
            ctx.request_path,
            &base,
            ctx.route_index,
        ) {
            let matched = &ctx.protocol.routes[current[idx] as usize];
            let comp_name = ctx.protocol.str(matched.target_name);
            let matched_targets_document =
                current_targets_document && !ctx.protocol.component_uses_shadow_dom(comp_name);
            output.entries.push(route_chain_entry_from_compact(
                ctx.protocol,
                matched,
                rm.params,
            ));
            output.document_style_targets.push(matched_targets_document);
            let kids = ctx.protocol.route_child_indices(matched);
            if !kids.is_empty() {
                let child_base = if rm.consumed_segments > 0 {
                    route_matcher::compute_route_base(ctx.request_path, rm.consumed_segments)
                } else {
                    base
                };
                pending.push((kids, child_base, matched_targets_document));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use webui_protocol::{FragmentList, WebUIFragment, WebUiFragmentRoute};

    #[test]
    fn protocol_caches_inline_style_resources_requiring_escape() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.set_css_strategy(CssStrategy::Style);
        protocol.components.insert(
            "safe-card".to_string(),
            webui_protocol::ComponentData {
                css: ".safe{color:green}".to_string(),
                ..Default::default()
            },
        );
        protocol.components.insert(
            "unsafe-card".to_string(),
            webui_protocol::ComponentData {
                css: ".unsafe{content:'</StYlE>'}".to_string(),
                ..Default::default()
            },
        );
        protocol.style_chunks.push(webui_protocol::StyleChunk {
            name: "_chunk-safe-card-2".to_string(),
            css: ".safe{color:green}.other{color:blue}".to_string(),
            ..Default::default()
        });
        protocol.style_chunks.push(webui_protocol::StyleChunk {
            name: "_chunk-unsafe-card-2".to_string(),
            css: ".unsafe{content:'</style>'}.other{color:blue}".to_string(),
            ..Default::default()
        });

        let prepared = Protocol::new(protocol);
        let resources = prepared.style_resources_requiring_escape();

        assert_eq!(resources.len(), 2);
        assert!(resources.contains("unsafe-card"));
        assert!(resources.contains("_chunk-unsafe-card-2"));
    }

    #[test]
    fn protocol_decodes_once_and_exposes_tokens() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Prepared</p>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::with_tokens(fragments, vec!["colorBrand".to_string()]);
        let bytes = protocol.to_bytes().unwrap();
        let prepared = Protocol::from_bytes(&bytes).unwrap();

        assert!(prepared.protocol().named_root("index.html").is_some());
        assert_eq!(prepared.tokens(), ["colorBrand"]);
    }

    #[test]
    fn runtime_json_validation_rejects_malformed_and_non_finite_literals() {
        for (json, valid) in [
            (r#"{"h":"<p>Body</p>","v":8}"#, true),
            ("", false),
            (r#"{"h":"<p>Body</p>","v":8"#, false),
            (r#"{"h":"<p>Body</p>","v":8} trailing"#, false),
            (r#"{"h":"<p>Body</p>","v":1e9999}"#, false),
            (r#"{"h":"<p>Body</p>","v":[{"nested":-1e9999}]}"#, false),
            (r#"{"h":"<p>Body</p>","v":"1e9999"}"#, true),
            (
                r#"{"h":"<p>Body</p>","v":{"$serde_json::private::Number":"1e9999"}}"#,
                true,
            ),
            (r#"{"h":"<p>Body</p>","v":"\uD800"}"#, false),
            (r#"{"h":"<p>Body</p>","v":"\u+041"}"#, false),
            (r#"{"h":"<p>Body</p>","v":"\uD83D\uDE00"}"#, true),
        ] {
            assert_eq!(
                validate_json(json).is_ok(),
                valid,
                "validation mismatch for {json:?}"
            );
        }
    }

    #[test]
    fn protocol_trusts_build_template_metadata_without_eager_parsing() {
        let mut document = WebUIProtocol::default();
        document.components.insert(
            "app-shell".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        document.client_fragments.insert(
            "app-shell::lazy:@0".to_string(),
            webui_protocol::ClientFragmentData {
                owner: "app-shell".to_string(),
                entry: true,
                ..Default::default()
            },
        );

        let prepared = Protocol::new(document);
        assert!(prepared.ensure_style_metadata().is_ok());
    }

    #[test]
    fn continuation_state_plans_memoize_per_entry_without_locking() {
        // Every response for a route-free entry must share the same prepared
        // plan through the slot table: no lock, no hash, and no per-response
        // rebuild.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>plan</p>")],
                contains_boundary: false,
            },
        );
        let prepared = Protocol::new(WebUIProtocol::new(fragments));

        let first = prepared.continuation_state_plan("index.html", "/").unwrap();
        let second = prepared
            .continuation_state_plan("index.html", "/any/path")
            .unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "a memoized plan must be shared, not rebuilt"
        );
        // The table reserves one cell per compiled record, so the cell must stay
        // small enough that a large protocol's lazy table is a rounding error.
        let cell = std::mem::size_of::<OnceLock<EntryContinuationPlan>>();
        assert!(
            cell <= 40,
            "continuation plan memo cell grew to {cell} bytes"
        );

        let barrier = Arc::new(Barrier::new(4));
        let address = Arc::as_ptr(&first).addr();
        thread::scope(|scope| {
            for _ in 0..4 {
                let barrier = Arc::clone(&barrier);
                let prepared = &prepared;
                scope.spawn(move || {
                    barrier.wait();
                    let plan = prepared.continuation_state_plan("index.html", "/").unwrap();
                    assert_eq!(
                        Arc::as_ptr(&plan).addr(),
                        address,
                        "concurrent responses must share one initialization"
                    );
                });
            }
        });
    }

    #[test]
    fn continuation_state_plans_replay_captured_failures() {
        // A malformed entry is diagnosed identically on every response, and an
        // unknown entry still reports the missing record rather than a slot.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("missing-card")],
                contains_boundary: false,
            },
        );
        let prepared = Protocol::new(WebUIProtocol::new(fragments));

        for _ in 0..2 {
            match prepared.continuation_state_plan("index.html", "/").err() {
                Some(HandlerError::MissingFragment(id)) => assert_eq!(id, "missing-card"),
                other => panic!("expected a replayable missing-record failure, got {other:?}"),
            }
        }
        match prepared.continuation_state_plan("absent.html", "/").err() {
            Some(HandlerError::MissingFragment(id)) => assert_eq!(id, "absent.html"),
            other => panic!("expected a missing-entry diagnostic, got {other:?}"),
        }
    }

    #[test]
    fn component_reachability_interns_hydration_projections() {
        // Streaming records collect their projection from component indexes, so
        // the interned runs must reproduce the compiled per-component surface
        // in lexicographic ID order.
        let mut fragments = HashMap::new();
        fragments.insert("keyed-card".to_string(), FragmentList::default());
        fragments.insert("all-card".to_string(), FragmentList::default());
        fragments.insert("bare-card".to_string(), FragmentList::default());
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "keyed-card".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["zebra".to_string(), "alpha".to_string()],
                ..Default::default()
            },
        );
        protocol.components.insert(
            "all-card".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::All as i32,
                ..Default::default()
            },
        );
        let prepared = Protocol::new(protocol);
        let index = prepared.component_reachability();
        let component = prepared.component_index();

        let mut ids = Vec::new();
        assert!(
            !index.extend_hydration_keys(component["keyed-card"], &mut ids),
            "a keyed surface projects keys"
        );
        crate::small_sort::sort(&mut ids);
        let keys: Vec<&str> = ids
            .iter()
            .filter_map(|id| index.hydration_key(*id))
            .collect();
        assert_eq!(
            keys,
            ["alpha", "zebra"],
            "sorted IDs must be lexicographically sorted keys"
        );

        let mut ids = Vec::new();
        assert!(
            index.extend_hydration_keys(component["all-card"], &mut ids),
            "an ALL surface forces full state"
        );
        assert!(
            index.extend_hydration_keys(component["bare-card"], &mut ids),
            "a component without compiled metadata forces full state"
        );
    }

    #[test]
    fn protocol_retains_only_serialized_component_asset_styles() {
        let mut protocol = WebUIProtocol::default();
        protocol.component_asset_style_preloads =
            vec![webui_protocol::ComponentAssetStylePreload {
                root: "lazy-panel".to_string(),
                style_hrefs: vec!["/lazy-panel.css".to_string()],
            }];

        let prepared = Protocol::new(protocol);

        assert!(prepared.protocol().asset_style_preloads.is_empty());
        assert_eq!(
            prepared.component_asset_style_manifest().unwrap(),
            r#"{"lazy-panel":["/lazy-panel.css"]}"#
        );
        assert!(prepared.component_asset_style_links().is_empty());
        assert!(prepared.component_asset_style_hrefs().is_empty());
    }

    #[test]
    fn protocol_precomputes_deduplicated_light_component_asset_styles() {
        let mut protocol = WebUIProtocol::default();
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for root in ["lazy-panel", "secondary-panel"] {
            protocol.components.insert(
                root.to_string(),
                webui_protocol::ComponentData {
                    uses_shadow_dom: false,
                    ..Default::default()
                },
            );
        }
        protocol.component_asset_style_preloads = vec![
            webui_protocol::ComponentAssetStylePreload {
                root: "lazy-panel".to_string(),
                style_hrefs: vec![
                    "/lazy-panel.css".to_string(),
                    "/shared.css?theme=a&mode=\"dark\"".to_string(),
                ],
            },
            webui_protocol::ComponentAssetStylePreload {
                root: "secondary-panel".to_string(),
                style_hrefs: vec![
                    "/secondary-panel.css".to_string(),
                    "/shared.css?theme=a&mode=\"dark\"".to_string(),
                ],
            },
        ];

        let prepared = Protocol::new(protocol);

        assert!(prepared.protocol().asset_style_preloads.is_empty());
        assert!(prepared
            .component_asset_style_manifest()
            .unwrap()
            .is_empty());
        assert_eq!(
            prepared.component_asset_style_links(),
            concat!(
                r#"<link rel="stylesheet" href="/lazy-panel.css">"#,
                r#"<link rel="stylesheet" href="/shared.css?theme=a&amp;mode=&quot;dark&quot;">"#,
                r#"<link rel="stylesheet" href="/secondary-panel.css">"#,
            )
        );
        assert_eq!(
            prepared.component_asset_style_hrefs(),
            [
                "/lazy-panel.css",
                "/shared.css?theme=a&mode=\"dark\"",
                "/secondary-panel.css",
            ]
        );
    }

    #[test]
    fn protocol_partial_supports_concurrent_metadata_reads() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route("/", "home-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "home-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Home</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "home-page".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );

        let prepared = Arc::new(Protocol::new(protocol));
        let barrier = Arc::new(Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let prepared = Arc::clone(&prepared);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..50 {
                        let response = prepared
                            .render_partial_metadata("index.html", "/", "")
                            .unwrap();
                        assert_eq!(response["chain"][0]["component"], "home-page");
                        assert!(response.get("templates").is_none());
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }
    }

    fn prepared_partial_protocol(hydration_keys: &[&str]) -> Protocol {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route("/", "home-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "home-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Home</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "home-page".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: webui_protocol::StateProjectionMode::Keys as i32,
                hydration_keys: hydration_keys
                    .iter()
                    .map(|key| (*key).to_string())
                    .collect(),
                navigation_mode: Some(webui_protocol::StateProjectionMode::Keys as i32),
                navigation_keys: hydration_keys
                    .iter()
                    .map(|key| (*key).to_string())
                    .collect(),
                ..Default::default()
            },
        );
        Protocol::new(protocol)
    }

    fn prepared_full_state_partial_protocol() -> Protocol {
        let mut protocol = prepared_partial_protocol(&[]).protocol().to_ir();
        if let Some(component) = protocol.components.get_mut("home-page") {
            component.navigation_mode = Some(webui_protocol::StateProjectionMode::All as i32);
            component.navigation_keys.clear();
        }
        Protocol::new(protocol)
    }

    #[test]
    fn partial_state_serialization_preserves_validated_raw_json() {
        let prepared = prepared_partial_protocol(&["value"]);
        let output = prepared
            .render_partial_json(
                r#"{"serverOnly":"drop","value":1e2}"#,
                "index.html",
                "/",
                "",
            )
            .unwrap();
        assert!(output.contains(r#""state":{"value":1e2}"#));
        assert!(!output.contains("serverOnly"));

        let parsed: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(parsed["state"]["value"], 100.0);
    }

    #[test]
    fn partial_state_projection_strips_reserved_inject_key() {
        let prepared = prepared_partial_protocol(&[crate::STATE_INJECT_KEY, "value"]);
        let output = prepared
            .render_partial_json(
                r#"{"$webui":{"bodyEnd":"<script>secret</script>"},"serverOnly":"drop","value":1}"#,
                "index.html",
                "/",
                "",
            )
            .unwrap();
        let parsed: Value = serde_json::from_str(&output).unwrap();

        assert_eq!(parsed["state"], serde_json::json!({"value": 1}));
        assert!(!output.contains("<script>secret</script>"), "{output}");
    }

    #[test]
    fn parsed_partial_state_moves_selected_values_into_response() {
        let prepared = prepared_partial_protocol(&[crate::STATE_INJECT_KEY, "value"]);
        let output = prepared
            .render_partial(
                serde_json::json!({
                    "$webui": {"bodyEnd": "<script>secret</script>"},
                    "serverOnly": ["large", "discarded", "value"],
                    "value": {"nested": "kept"}
                }),
                "index.html",
                "/",
                "",
            )
            .unwrap();
        let parsed: Value = serde_json::from_str(&output).unwrap();

        assert_eq!(
            parsed["state"],
            serde_json::json!({"value": {"nested": "kept"}})
        );
        assert!(!output.contains("serverOnly"));
        assert!(!output.contains("<script>secret</script>"), "{output}");
    }

    #[test]
    fn uncertain_partial_surface_preserves_complete_raw_state() {
        let prepared = prepared_full_state_partial_protocol();
        let output = prepared
            .render_partial_json(
                r#"{"serverOnly":"keep","value":1e2}"#,
                "index.html",
                "/",
                "",
            )
            .unwrap();
        assert!(output.contains(r#""state":{"serverOnly":"keep","value":1e2}"#));
    }

    #[test]
    fn uncertain_partial_surface_strips_escaped_reserved_inject_key() {
        let prepared = prepared_full_state_partial_protocol();
        for state in [
            r#"{"\u0024webui":{"bodyEnd":"<script>secret</script>"},"serverOnly":"keep","value":1}"#,
            r#"{"$\u0077\u0065\u0062\u0075\u0069":{"bodyEnd":"<script>secret</script>"},"serverOnly":"keep","value":1}"#,
        ] {
            let output = prepared
                .render_partial_json(state, "index.html", "/", "")
                .unwrap();
            let parsed: Value = serde_json::from_str(&output).unwrap();

            assert_eq!(
                parsed["state"],
                serde_json::json!({"serverOnly": "keep", "value": 1})
            );
            assert!(!output.contains("<script>secret</script>"), "{output}");
        }
    }

    #[test]
    fn parsed_full_partial_state_strips_reserved_inject_key() {
        let prepared = prepared_full_state_partial_protocol();
        let output = prepared
            .render_partial(
                serde_json::json!({
                    "$webui": {"bodyEnd": "<script>secret</script>"},
                    "serverOnly": "keep",
                    "value": 1
                }),
                "index.html",
                "/",
                "",
            )
            .unwrap();
        let parsed: Value = serde_json::from_str(&output).unwrap();

        assert_eq!(
            parsed["state"],
            serde_json::json!({"serverOnly": "keep", "value": 1})
        );
        assert!(!output.contains("<script>secret</script>"), "{output}");
    }

    #[test]
    fn uncertain_partial_surface_preserves_nested_reserved_key_bytes() {
        let prepared = prepared_full_state_partial_protocol();
        let output = prepared
            .render_partial_json(
                r#"{"outer": { "$webui": {"bodyEnd": "application data"} }, "value": 1e2}"#,
                "index.html",
                "/",
                "",
            )
            .unwrap();

        assert!(
            output.contains(
                r#""state":{"outer": { "$webui": {"bodyEnd": "application data"} }, "value": 1e2}"#
            ),
            "{output}"
        );
    }

    #[test]
    fn partial_state_serialization_rejects_invalid_json() {
        let prepared = prepared_partial_protocol(&[]);
        let error = prepared
            .render_partial_json(r#"{"broken":"#, "index.html", "/", "")
            .expect_err("invalid state JSON must fail");
        assert!(
            matches!(error, HandlerError::InvalidState(_)),
            "host bindings classify caller state errors by variant, got {error:?}"
        );
        assert!(error.to_string().contains("invalid state JSON"));
    }

    #[test]
    fn partial_state_serialization_emits_empty_state_without_client_components() {
        let prepared = Protocol::new(WebUIProtocol::default());
        let output = prepared
            .render_partial_json(r#"{"serverOnly":"drop"}"#, "index.html", "/", "")
            .unwrap();
        let parsed: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(parsed["state"], serde_json::json!({}));
    }

    #[test]
    fn partial_state_serialization_validates_selected_and_skipped_numbers() {
        let prepared = prepared_partial_protocol(&["value"]);
        for state in [r#"{"value":1e9999}"#, r#"{"serverOnly":1e9999,"value":1}"#] {
            let error = prepared
                .render_partial_json(state, "index.html", "/", "")
                .expect_err("out-of-range state numbers must fail");
            assert!(
                matches!(error, HandlerError::InvalidState(_)),
                "host bindings classify caller state errors by variant, got {error:?}"
            );
            assert!(error.to_string().contains("invalid state JSON"));
        }
    }

    #[test]
    fn partial_state_serialization_uses_last_duplicate_and_decodes_keys() {
        let prepared = prepared_partial_protocol(&["value"]);
        let output = prepared
            .render_partial_json(r#"{"value":1,"va\u006cue":2}"#, "index.html", "/", "")
            .unwrap();
        let parsed: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(parsed["state"], serde_json::json!({"value": 2}));
    }

    #[test]
    fn partial_state_borrows_values_and_validates_the_entire_document() {
        let prepared = prepared_partial_protocol(&["b", "a"]);
        let full = prepared_full_state_partial_protocol();
        let json = r#"  { "b": 0, "unused":[{},null], "a": "},\"[", "\u0062": { "n": 1e2 } } "#;
        let result = prepared
            .render_partial_json(json, "index.html", "/", "")
            .unwrap();
        assert!(
            result.contains(r#""state":{"a":"},\"[","b":{ "n": 1e2 }}"#),
            "{result}"
        );

        for input in [
            r#"{"a":0,}"#,
            r#"{"a":1} null"#,
            r#"{"a":1,"\uD800":0}"#,
            r#"{"a":1,"unused":[0,]}"#,
            r#"{"a":1,"unused":{"b":"\u+041"}}"#,
            r#"{"a":1,"unused":[1e999]}"#,
            r#"{"$webui":false,"a":01}"#,
        ] {
            for protocol in [&prepared, &full] {
                assert!(
                    matches!(
                        protocol.render_partial_json(input, "index.html", "/", ""),
                        Err(HandlerError::InvalidState(_))
                    ),
                    "{input}"
                );
            }
        }
    }

    #[test]
    fn parsed_partial_state_projects_without_cloning_server_only_values() {
        let prepared = prepared_partial_protocol(&["value"]);
        let response = render_partial(
            prepared.protocol(),
            serde_json::json!({"serverOnly": [1, 2, 3], "value": "kept"}),
            "index.html",
            "/",
            "",
        )
        .unwrap();
        assert_eq!(response["state"], serde_json::json!({"value": "kept"}));
    }

    #[test]
    fn uncertain_partial_surface_preserves_complete_parsed_state() {
        let prepared = prepared_full_state_partial_protocol();
        let state = serde_json::json!({"serverOnly": [1, 2, 3], "value": "kept"});
        let response =
            render_partial(prepared.protocol(), state.clone(), "index.html", "/", "").unwrap();
        assert_eq!(response["state"], state);
    }

    #[test]
    fn partial_state_validation_matches_finite_number_limits() {
        for json in [
            r#"{"value":1e9999}"#,
            r#"{"value":-1e9999}"#,
            r#"{"value":1e308}"#,
            r#"{"value":1E+309}"#,
            r#"{"value":1e-9999}"#,
            r#"{"value":0e9999}"#,
            r#"{"value":1e0000309}"#,
            r#"{"value":0.1e309}"#,
            r#"{"value":1.7976931348623157e308}"#,
            r#"{"value":18446744073709551615}"#,
            r#"{"value":18446744073709551616}"#,
        ] {
            assert_eq!(
                validate_json(json).is_ok(),
                serde_json::from_str::<HashMap<String, f64>>(json).is_ok(),
                "validation mismatch for {json}"
            );
        }
    }

    #[test]
    fn raw_json_validation_checks_long_numbers_at_every_block_alignment() {
        for length in [62, 63, 126, 127, 128, 254, 255, 308, 309, 400] {
            let digits = "9".repeat(length);
            for number in [
                digits.clone(),
                format!("-{digits}"),
                format!("{digits}e99"),
                format!("{digits}e-300"),
                format!("0.{digits}E+300"),
            ] {
                let expected = serde_json::from_str::<f64>(&number).is_ok();
                for padding in 0..128 {
                    let json = format!("[{}{number}]", " ".repeat(padding));
                    assert_eq!(
                        validate_json(&json).is_ok(),
                        expected,
                        "validation mismatch for {number} after {padding} spaces"
                    );
                }
            }
        }
    }

    #[test]
    fn partial_state_validation_checks_selected_and_skipped_escaped_strings() {
        let prepared = prepared_partial_protocol(&["value"]);
        for (literal, valid) in [
            (r#""\uD800""#, false),
            (r#""\uDC00""#, false),
            (r#""\uD800\u0041""#, false),
            (r#""\uD800\\uDC00""#, false),
            (r#""\uD83D\uDE00""#, true),
            (r#""\\uD800""#, true),
            (r#""1e9999\"\\\u0041""#, true),
            (r#"{"$serde_json::private::Number":"1e9999"}"#, true),
        ] {
            for key in ["value", "serverOnly"] {
                let json = format!(r#"{{"{key}":{literal}}}"#);
                let result = prepared.render_partial_json(&json, "index.html", "/", "");
                assert_eq!(result.is_ok(), valid, "validation mismatch for {json}");
                if valid && key == "value" {
                    assert!(result.unwrap().contains(literal), "{json}");
                }
            }
        }
    }

    #[test]
    fn test_parse_encode_inventory_roundtrip() {
        let original = vec![0xABu8, 0xCD, 0xEF, 0x01];
        let hex = encode_inventory(&original);
        let decoded = parse_inventory(&hex).unwrap();
        assert_eq!(original, decoded);
    }

    #[test]
    fn test_parse_inventory_empty() {
        let result = parse_inventory("").unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_parse_inventory_rejects_odd_length() {
        let result = parse_inventory("abc");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_inventory_rejects_invalid_hex() {
        let result = parse_inventory("zz");
        assert!(result.is_err());
    }

    #[test]
    fn test_bitfield_set_and_check() {
        let mut inv = vec![0u8; 4];
        set_component(&mut inv, 0);
        set_component(&mut inv, 7);
        set_component(&mut inv, 8);
        set_component(&mut inv, 15);
        assert!(has_component(&inv, 0));
        assert!(has_component(&inv, 7));
        assert!(has_component(&inv, 8));
        assert!(has_component(&inv, 15));
        assert!(!has_component(&inv, 1));
        assert!(!has_component(&inv, 9));
    }

    #[test]
    fn test_filter_needed_components_no_false_positives() {
        // With sequential indices, no two components share a bit
        let mut index = HashMap::new();
        index.insert("email-message".to_string(), 0);
        index.insert("o-button".to_string(), 1);
        index.insert("o-avatar".to_string(), 2);

        let names = vec!["email-message".to_string(), "o-button".to_string()];

        // Only o-button (index 1) is loaded — bit 1 set
        let mut inv = vec![0u8; 1];
        set_component(&mut inv, 1); // o-button
        let inv_hex = encode_inventory(&inv);

        let (needed, _) = filter_needed_components(&names, &inv_hex, &index).unwrap();
        assert_eq!(needed.len(), 1);
        assert!(
            needed.contains(&"email-message".to_string()),
            "email-message must be needed: {needed:?}"
        );
    }

    #[test]
    fn test_cyclic_client_fragment_deps_terminate() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("frag-a")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "frag-a".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>A</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "frag-a".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        protocol.components.insert(
            "frag-b".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        protocol.client_fragments.insert(
            "frag-a".to_string(),
            webui_protocol::ClientFragmentData {
                owner: "frag-a".to_string(),
                dependencies: vec!["frag-a".to_string(), "frag-b".to_string()],
                entry: true,
                ..Default::default()
            },
        );
        protocol.client_fragments.insert(
            "frag-b".to_string(),
            webui_protocol::ClientFragmentData {
                owner: "frag-b".to_string(),
                dependencies: vec!["frag-a".to_string()],
                entry: false,
                ..Default::default()
            },
        );
        let prepared = Protocol::new(protocol);
        let reachable = collect_reachable_component_order_for_request(
            prepared.protocol(),
            "index.html",
            "/",
            prepared.route_index(),
        );
        assert!(reachable.contains(&"frag-a".to_string()));
        assert!(reachable.contains(&"frag-b".to_string()));
    }

    #[test]
    fn test_get_needed_components_skips_inventory() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("card")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol
            .components
            .entry("app-shell".to_string())
            .or_default()
            .template = "<t></t>".to_string();
        protocol
            .components
            .entry("my-card".to_string())
            .or_default()
            .template = "<t></t>".to_string();

        let compact = CompactProtocol::from_ir(&protocol).unwrap();
        let comp_index = build_component_index(&compact);
        let (_needed, inv_hex) =
            get_needed_components(&protocol, "app-shell", "", &comp_index).unwrap();
        let (needed2, _) =
            get_needed_components(&protocol, "app-shell", &inv_hex, &comp_index).unwrap();
        assert!(needed2.is_empty());
    }

    #[test]
    fn test_get_needed_components_skips_control_fragments() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        webui_protocol::ConditionExpr::identifier("showNav"),
                        "if-shell",
                    ),
                    WebUIFragment::for_loop("item", "items", "for-items"),
                    WebUIFragment::attribute_template("title", "attr-title"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-category-nav")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "for-items".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-product-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-title".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("Products")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-category-nav".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<nav></nav>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-product-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<article></article>")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        let compact = CompactProtocol::from_ir(&protocol).unwrap();
        let comp_index = build_component_index(&compact);
        let needed: HashSet<String> =
            get_needed_components(&protocol, "app-shell", "", &comp_index)
                .unwrap()
                .0
                .into_iter()
                .collect();

        assert!(needed.contains("app-shell"));
        assert!(needed.contains("mp-category-nav"));
        assert!(needed.contains("mp-product-card"));
        assert!(!needed.contains("if-shell"));
        assert!(!needed.contains("for-items"));
        assert!(!needed.contains("attr-title"));
    }

    #[test]
    fn test_get_needed_components_for_request_includes_shell_and_matched_route_chain() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-app")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-app".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("mp-category-nav"),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/search/:category".into(),
                        fragment_id: "mp-search-page".into(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/product/:handle".into(),
                        fragment_id: "mp-product-page".into(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-category-nav".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<nav></nav>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-search-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-product-grid")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-product-grid".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>grid</div>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-product-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-product-detail")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-product-detail".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>detail</div>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol
            .components
            .entry("mp-search-page".to_string())
            .or_default()
            .template = "<mp-search-page></mp-search-page>".to_string();
        protocol
            .components
            .entry("mp-product-page".to_string())
            .or_default()
            .template = "<mp-product-page></mp-product-page>".to_string();

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let comp_index = build_component_index(&protocol);
        let (needed, _inv) = get_needed_components_for_request(
            &protocol,
            "index.html",
            "/search/shirts",
            "",
            (&comp_index, &CompiledRouteIndex::new(&protocol)),
        )
        .unwrap();
        let needed: HashSet<String> = needed.into_iter().collect();

        assert!(needed.contains("mp-app"));
        assert!(needed.contains("mp-category-nav"));
        assert!(needed.contains("mp-search-page"));
        assert!(needed.contains("mp-product-grid"));
        assert!(!needed.contains("mp-product-page"));
        assert!(!needed.contains("mp-product-detail"));
    }

    #[test]
    fn test_get_needed_components_for_request_follows_nested_route_chain() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-app")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-app".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/account/*rest".into(),
                    fragment_id: "mp-account-shell".into(),
                    exact: false,
                    keep_alive: false,
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-account-shell".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("mp-account-nav"),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/account/profile".into(),
                        fragment_id: "mp-profile-page".into(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/account/orders/:id".into(),
                        fragment_id: "mp-order-page".into(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-account-nav".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<nav></nav>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-profile-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<profile></profile>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-order-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-order-detail")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-order-detail".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<detail></detail>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol
            .components
            .entry("mp-account-shell".to_string())
            .or_default()
            .template = "<mp-account-shell></mp-account-shell>".to_string();
        protocol
            .components
            .entry("mp-profile-page".to_string())
            .or_default()
            .template = "<mp-profile-page></mp-profile-page>".to_string();
        protocol
            .components
            .entry("mp-order-page".to_string())
            .or_default()
            .template = "<mp-order-page></mp-order-page>".to_string();

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let comp_index = build_component_index(&protocol);
        let (needed, _inv) = get_needed_components_for_request(
            &protocol,
            "index.html",
            "/account/orders/42",
            "",
            (&comp_index, &CompiledRouteIndex::new(&protocol)),
        )
        .unwrap();
        let needed: HashSet<String> = needed.into_iter().collect();

        assert!(needed.contains("mp-app"));
        assert!(needed.contains("mp-account-shell"));
        assert!(needed.contains("mp-account-nav"));
        assert!(needed.contains("mp-order-page"));
        assert!(needed.contains("mp-order-detail"));
        assert!(!needed.contains("mp-profile-page"));
    }

    #[test]
    fn test_get_needed_components_for_request_over_ships_if_and_loop_within_matched_route() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-app")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-app".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/search".into(),
                    fragment_id: "mp-search-page".into(),
                    exact: true,
                    keep_alive: false,
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-search-page".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        webui_protocol::ConditionExpr::identifier("showFilters"),
                        "if-filters",
                    ),
                    WebUIFragment::for_loop("item", "items", "item-loop"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-filters".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-filter-panel")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "item-loop".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-item-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-filter-panel".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<filters></filters>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-item-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<item></item>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol
            .components
            .entry("mp-search-page".to_string())
            .or_default()
            .template = "<mp-search-page></mp-search-page>".to_string();

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let comp_index = build_component_index(&protocol);
        let (needed, _inv) = get_needed_components_for_request(
            &protocol,
            "index.html",
            "/search",
            "",
            (&comp_index, &CompiledRouteIndex::new(&protocol)),
        )
        .unwrap();
        let needed: HashSet<String> = needed.into_iter().collect();

        assert!(needed.contains("mp-app"));
        assert!(needed.contains("mp-search-page"));
        assert!(needed.contains("mp-filter-panel"));
        assert!(needed.contains("mp-item-card"));
    }

    #[test]
    fn test_get_needed_components_for_request_respects_inventory() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-app")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-app".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/search".into(),
                    fragment_id: "mp-search-page".into(),
                    exact: true,
                    keep_alive: false,
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-search-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-product-grid")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-product-grid".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<grid></grid>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        for name in ["mp-app", "mp-search-page", "mp-product-grid"] {
            protocol
                .components
                .entry(name.to_string())
                .or_default()
                .template = format!("<f-template id=\"{name}\"></f-template>");
        }

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let comp_index = build_component_index(&protocol);
        let route_index = CompiledRouteIndex::new(&protocol);
        let (_needed, inventory) = get_needed_components_for_request(
            &protocol,
            "index.html",
            "/search",
            "",
            (&comp_index, &route_index),
        )
        .unwrap();
        let (needed_again, _) = get_needed_components_for_request(
            &protocol,
            "index.html",
            "/search",
            &inventory,
            (&comp_index, &route_index),
        )
        .unwrap();
        assert!(needed_again.is_empty());
    }

    #[test]
    fn test_inventory_includes_boundary_components_for_unmatched_sibling_routes() {
        // Regression: pending/error components for routes that are NOT in the
        // matched chain at the current request path must still be inventoried.
        // The client renders pending UI before a sibling route's partial
        // resolves and error UI when it fails, so neither can be delivered by
        // the target route's own fetch — both must already be on the client.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "route-shell".into(),
                    children: vec![
                        WebUiFragmentRoute {
                            path: "slow".into(),
                            fragment_id: "page-slow".into(),
                            exact: true,
                            pending_component: "loading-skeleton".into(),
                            ..Default::default()
                        },
                        WebUiFragmentRoute {
                            path: "failing".into(),
                            fragment_id: "page-failing".into(),
                            exact: true,
                            error_component: "error-display".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        for id in [
            "route-shell",
            "page-slow",
            "page-failing",
            "loading-skeleton",
            "error-display",
        ] {
            fragments.insert(
                id.to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<x></x>")],
                    contains_boundary: false,
                },
            );
        }

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        for id in [
            "route-shell",
            "page-slow",
            "page-failing",
            "loading-skeleton",
            "error-display",
        ] {
            protocol
                .components
                .entry(id.to_string())
                .or_default()
                .template = format!("<f-template id=\"{id}\"></f-template>");
        }

        // Request the root path: neither "slow" nor "failing" is in the matched chain.
        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let reachable = collect_reachable_component_order_for_request(
            &protocol,
            "index.html",
            "/",
            &CompiledRouteIndex::new(&protocol),
        );
        assert!(
            reachable.iter().any(|name| name == "loading-skeleton"),
            "pending component of an unmatched sibling route must be inventoried: {reachable:?}"
        );
        assert!(
            reachable.iter().any(|name| name == "error-display"),
            "error component of an unmatched sibling route must be inventoried: {reachable:?}"
        );
    }

    #[test]
    fn component_reachability_propagates_route_dependency_to_parent() {
        let protocol = WebUIProtocol::new(HashMap::from([
            (
                "comp-a".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::component("comp-b")],
                    contains_boundary: false,
                },
            ),
            (
                "comp-b".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::route("/", "page-a")],
                    contains_boundary: false,
                },
            ),
            (
                "page-a".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>page</p>")],
                    contains_boundary: false,
                },
            ),
        ]));
        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let component_index = build_component_index(&protocol);
        let reachability = ComponentReachabilityIndex::new(&protocol, &component_index);

        assert_eq!(
            reachability.is_route_dependent(component_index["comp-a"]),
            Some(true)
        );
        assert_eq!(
            reachability.is_route_dependent(component_index["comp-b"]),
            Some(true)
        );
        assert_eq!(
            reachability.is_route_dependent(component_index["page-a"]),
            Some(false)
        );
    }

    #[test]
    fn request_reachability_visits_reused_route_component_at_each_base() {
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "shared-shell".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::route("details", "detail-page")],
                    contains_boundary: false,
                },
            ),
            (
                "detail-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Detail</p>")],
                    contains_boundary: false,
                },
            ),
        ]));
        for tag in ["shared-shell", "detail-page"] {
            protocol
                .components
                .entry(tag.to_string())
                .or_default()
                .template = "<template></template>".to_string();
        }
        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let route_index = CompiledRouteIndex::new(&protocol);
        let handler_protocol = Protocol::from_compact(protocol.clone());
        let reachability = handler_protocol.component_reachability();
        let shell = handler_protocol.component_index()["shared-shell"];
        let roots = [
            (shell, Some(Box::from("/other"))),
            (shell, Some(Box::from("/account"))),
        ];

        let reachable = collect_reachable_components_from_roots(
            &protocol,
            &roots,
            reachability,
            "/account/details",
            &route_index,
        );

        assert!(
            reachable.iter().any(|tag| tag == "detail-page"),
            "the second route base must not be hidden by fragment-id deduplication: {reachable:?}"
        );
    }

    #[test]
    fn component_reachability_index_is_lazy() {
        let protocol = Protocol::new(WebUIProtocol::new(HashMap::from([(
            "comp-a".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>leaf</p>")],
                contains_boundary: false,
            },
        )])));

        assert!(protocol.component_reachability.get().is_none());
        assert_eq!(
            protocol
                .component_reachability()
                .is_route_dependent(protocol.component_index["comp-a"]),
            Some(false)
        );
        assert!(protocol.component_reachability.get().is_some());
    }

    #[test]
    fn test_render_partial_carries_module_css_in_component_styles() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        let component = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        component.has_client_template = true;
        component.css = ".page{color:red}".to_string();
        protocol.populate_style_closures(&["index.html"]);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let partial =
            render_partial_metadata(&protocol, "index.html", "/", "", &mut index).unwrap();
        assert_eq!(partial["componentStyles"]["version"], 1);
        assert_eq!(partial["componentStyles"]["strategy"], "module");
        assert_eq!(
            partial["componentStyles"]["resources"]["my-page"],
            serde_json::json!({
                "kind": "module",
                "specifier": "my-page",
                "css": ".page{color:red}"
            })
        );
        assert_eq!(
            partial["componentStyles"]["closures"]["my-page"],
            serde_json::json!(["my-page"])
        );

        assert!(
            partial.get("templates").is_none(),
            "AOT-only partials must not emit interpreted template JSON"
        );
        assert!(
            partial.get("inventory").is_none(),
            "AOT-only partials must not emit legacy template inventory"
        );

        let style_inv = partial["styleInventory"].as_str().expect("styleInventory");
        let repeated =
            render_partial_metadata(&protocol, "index.html", "/", style_inv, &mut index).unwrap();
        assert!(repeated.get("templates").is_none());
        assert_eq!(
            repeated["componentStyles"]["resources"],
            serde_json::json!({}),
            "inventoried style definitions must not be retransmitted"
        );
        assert_eq!(
            repeated["componentStyles"]["closures"]["my-page"],
            serde_json::json!(["my-page"]),
            "closure mapping is retained so components attach already-loaded resources"
        );
    }

    #[test]
    fn styled_protocol_without_closures_is_rejected() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::component("legacy-page")],
                    contains_boundary: false,
                },
            ),
            (
                "legacy-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Legacy</p>")],
                    contains_boundary: false,
                },
            ),
        ]);
        protocol.components.insert(
            "legacy-page".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                css: ".legacy{display:block}".to_string(),
                ..Default::default()
            },
        );
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let error = render_partial_metadata(&protocol, "index.html", "/", "", &mut index)
            .expect_err("styled protocols require closure metadata");
        assert!(error
            .to_string()
            .contains("component style closure metadata is required"));
    }

    #[test]
    fn test_render_partial_link_strategy_uses_component_styles() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        let component = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        component.has_client_template = true;
        component.css_href = "my-page.css".to_string();
        // css is empty — Link strategy stores href, not content
        protocol.populate_style_closures(&["index.html"]);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let partial =
            render_partial_metadata(&protocol, "index.html", "/", "", &mut index).unwrap();
        assert!(partial.get("templates").is_none());
        assert_eq!(
            partial["componentStyles"]["resources"]["my-page"],
            serde_json::json!({"kind": "link", "href": "my-page.css"})
        );
    }

    #[test]
    fn test_render_partial_style_strategy_uses_component_styles() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        let component = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        component.has_client_template = true;
        component.css = ".p{color:red}".to_string();
        protocol.populate_style_closures(&["index.html"]);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let partial =
            render_partial_metadata(&protocol, "index.html", "/", "", &mut index).unwrap();
        assert!(partial.get("templates").is_none());
        assert_eq!(
            partial["componentStyles"]["resources"]["my-page"],
            serde_json::json!({"kind": "style", "css": ".p{color:red}"})
        );
    }

    #[test]
    fn test_render_partial_emits_empty_component_styles_for_no_css_components() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        let component = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        component.has_client_template = true;
        // No CSS — simulates Link or Style mode

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let partial =
            render_partial_metadata(&protocol, "index.html", "/", "", &mut index).unwrap();
        assert_eq!(
            partial["componentStyles"]["resources"],
            serde_json::json!({})
        );
        assert_eq!(
            partial["componentStyles"]["closures"],
            serde_json::json!({})
        );
    }

    #[test]
    fn test_render_partial_filters_styles_with_template_inventory() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        let component = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        component.has_client_template = true;
        component.css = ".page{color:red}".to_string();
        protocol.populate_style_closures(&["index.html"]);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        // First call to establish styleInventory
        let partial1 =
            render_partial_metadata(&protocol, "index.html", "/", "", &mut index).unwrap();
        let inv = partial1["styleInventory"].as_str().unwrap_or_default();
        assert!(!inv.is_empty());

        let partial2 =
            render_partial_metadata(&protocol, "index.html", "/", inv, &mut index).unwrap();
        assert!(partial2.get("templates").is_none());
        assert_eq!(
            partial2["componentStyles"]["resources"],
            serde_json::json!({})
        );
        assert_eq!(
            partial2["componentStyles"]["closures"]["my-page"],
            serde_json::json!(["my-page"])
        );
    }

    #[test]
    fn component_style_delta_sends_missing_and_reuses_registered_closure_resources() {
        let mut protocol = WebUIProtocol::default();
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        for tag in ["page-b", "shared-card"] {
            protocol.fragments.insert(
                tag.to_string(),
                FragmentList {
                    fragments: Vec::new(),
                    contains_boundary: false,
                },
            );
            protocol.components.insert(
                tag.to_string(),
                webui_protocol::ComponentData {
                    css: format!(".{tag}{{display:block}}"),
                    ..Default::default()
                },
            );
        }
        protocol.style_closures.insert(
            "page-b".to_string(),
            webui_protocol::ComponentStyleClosure {
                component_tags: vec!["page-b".to_string(), "shared-card".to_string()],
                style_chunks: Vec::new(),
            },
        );
        protocol.style_closures.insert(
            "shared-card".to_string(),
            webui_protocol::ComponentStyleClosure {
                component_tags: vec!["shared-card".to_string()],
                style_chunks: Vec::new(),
            },
        );
        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let index = ProtocolIndex::new(&protocol);

        let first_styles = collect_component_styles_for_inventory(
            &protocol,
            ["page-b"],
            &[],
            &index.component_index,
        )
        .unwrap();
        assert!(first_styles["resources"]["page-b"].is_object());
        assert!(
            first_styles["resources"]["shared-card"].is_object(),
            "a missing closure dependency must be sent with its new root"
        );

        let mut shared_inv = Vec::new();
        set_component(&mut shared_inv, index.component_index["shared-card"]);
        let page_styles = collect_component_styles_for_inventory(
            &protocol,
            ["page-b"],
            &shared_inv,
            &index.component_index,
        )
        .unwrap();
        assert_eq!(
            page_styles["closures"]["page-b"],
            serde_json::json!(["page-b", "shared-card"])
        );
        assert!(page_styles["resources"]["page-b"].is_object());
        assert!(
            page_styles["resources"].get("shared-card").is_none(),
            "a resource already covered by inventory must not be retransmitted"
        );
    }

    #[test]
    fn bundled_style_metadata_tracks_chunks_independently_and_covers_members() {
        let mut protocol = WebUIProtocol::default();
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        for tag in ["a-card", "b-card"] {
            protocol
                .fragments
                .insert(tag.to_string(), FragmentList::default());
            protocol.components.insert(
                tag.to_string(),
                webui_protocol::ComponentData {
                    css: format!(".{tag}{{display:block}}"),
                    ..Default::default()
                },
            );
            protocol.style_closures.insert(
                tag.to_string(),
                webui_protocol::ComponentStyleClosure {
                    component_tags: vec![tag.to_string()],
                    style_chunks: Vec::new(),
                },
            );
        }
        protocol
            .fragments
            .insert("index.html".to_string(), FragmentList::default());
        protocol.style_closures.insert(
            "index.html".to_string(),
            webui_protocol::ComponentStyleClosure {
                component_tags: vec!["a-card".to_string(), "b-card".to_string()],
                style_chunks: vec![0],
            },
        );
        protocol.style_chunks.push(webui_protocol::StyleChunk {
            name: "_chunk-a-card-2".to_string(),
            css: ".a-card{display:block}\n.b-card{display:block}".to_string(),
            css_href: String::new(),
            component_tags: vec!["a-card".to_string(), "b-card".to_string()],
            css_strategy: None,
        });

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let initial =
            collect_component_styles(&protocol, ["index.html", "a-card", "b-card"]).unwrap();
        assert_eq!(
            initial["resources"]["_chunk-a-card-2"]["members"],
            serde_json::json!(["a-card", "b-card"])
        );
        assert_eq!(
            initial["closures"],
            serde_json::json!({ "index.html": ["_chunk-a-card-2"] }),
            "member closures already covered by the requested tree must not duplicate CSS"
        );
        assert_eq!(
            initial["resources"].as_object().map(serde_json::Map::len),
            Some(1)
        );

        let component_index = build_component_index(&protocol);
        let mut component_inventory = vec![0u8; component_index.len().div_ceil(8)];
        for index in component_index.values() {
            set_component(&mut component_inventory, *index);
        }
        let from_component_inventory = collect_component_styles_for_inventory(
            &protocol,
            ["index.html"],
            &component_inventory,
            &component_index,
        )
        .unwrap();
        assert!(
            from_component_inventory["resources"]["_chunk-a-card-2"].is_object(),
            "component-template bits do not prove that the client registered a chunk"
        );

        let style_index = build_style_resource_index(&protocol);
        let mut style_inventory = vec![0u8; style_index.len().div_ceil(8)];
        set_component(&mut style_inventory, style_index["_chunk-a-card-2"]);
        let from_style_inventory = collect_component_style_delta(
            &protocol,
            ["index.html"],
            &style_inventory,
            &style_index,
        )
        .unwrap();
        assert_eq!(
            from_style_inventory["resources"],
            serde_json::json!({}),
            "the exact style-resource inventory should suppress a registered chunk"
        );
        let chunk_index = protocol.style_chunk_index_owned();
        let borrowed = collect_borrowed_component_style_delta(
            &protocol,
            ["index.html"],
            &style_inventory,
            &style_index,
            &chunk_index,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&borrowed).unwrap(),
            serde_json::to_string(&from_style_inventory).unwrap(),
            "the borrowed streaming serializer must preserve the canonical style payload bytes"
        );

        let mut streamed = collect_borrowed_component_style_delta(
            &protocol,
            ["index.html", "a-card", "b-card"],
            &[],
            &style_index,
            &chunk_index,
        )
        .unwrap();
        let inventory = borrowed_style_inventory(&streamed, &style_index).unwrap();
        let chunk_idx = style_index["_chunk-a-card-2"];
        let mut inline_sources = vec![0u8; style_index.len().div_ceil(8)];
        set_component(&mut inline_sources, chunk_idx);
        streamed.refer_to_inline_sources(&inline_sources, &style_index);
        let payload = serde_json::to_value(&streamed).unwrap();
        assert_eq!(
            payload["resources"],
            serde_json::json!({
                "_chunk-a-card-2": { "kind": "style", "css": null, "members": ["a-card", "b-card"] }
            })
        );
        assert_eq!(payload["closures"], initial["closures"]);
        assert_eq!(
            borrowed_style_inventory(&streamed, &style_index).unwrap(),
            inventory
        );
    }

    #[test]
    fn streamed_style_sources_keep_full_text_when_html_normalizes_it() {
        for css in [
            "/* windows\r\nnewline */.card{color:red}",
            ".card{content:'\0'}",
        ] {
            let mut delta = BorrowedComponentStyleDelta {
                strategy: CssStrategy::Style,
                resources: vec![BorrowedStyleResource {
                    name: "test-card",
                    strategy: CssStrategy::Style,
                    resource: Some(css),
                    members: None,
                }],
                closures: Vec::new(),
                ordered: Vec::new(),
            };
            let style_index = HashMap::from([("test-card".to_string(), 0)]);
            delta.refer_to_inline_sources(&[0], &style_index);
            let payload = serde_json::to_value(delta).unwrap();
            assert_eq!(payload["resources"]["test-card"]["css"], css);
        }
    }

    #[test]
    fn borrowed_streaming_style_payload_matches_owned_for_every_strategy() {
        for strategy in [
            webui_protocol::CssStrategy::Link,
            webui_protocol::CssStrategy::Style,
            webui_protocol::CssStrategy::Module,
        ] {
            let mut protocol = WebUIProtocol::default();
            protocol.set_css_strategy(strategy);
            protocol
                .fragments
                .insert("index.html".to_string(), FragmentList::default());
            protocol.components.insert(
                "a-card".to_string(),
                webui_protocol::ComponentData {
                    css: ".a-card{display:block}".to_string(),
                    css_href: "/a-card.css".to_string(),
                    ..Default::default()
                },
            );
            protocol.style_closures.insert(
                "index.html".to_string(),
                webui_protocol::ComponentStyleClosure {
                    component_tags: vec!["a-card".to_string()],
                    style_chunks: Vec::new(),
                },
            );

            let protocol = CompactProtocol::from_ir(&protocol).unwrap();
            let style_index = build_component_index(&protocol);
            let style_inventory = vec![0u8; style_index.len().div_ceil(8)];
            let owned = collect_component_style_delta(
                &protocol,
                ["index.html"],
                &style_inventory,
                &style_index,
            )
            .unwrap();
            let chunk_index = protocol.style_chunk_index_owned();
            let borrowed = collect_borrowed_component_style_delta(
                &protocol,
                ["index.html"],
                &style_inventory,
                &style_index,
                &chunk_index,
            )
            .unwrap();

            assert_eq!(
                serde_json::to_string(&borrowed).unwrap(),
                serde_json::to_string(&owned).unwrap(),
                "borrowed payload differs for {strategy:?}"
            );
        }
    }

    /// A closure that lists members must still deliver the chunk that ships
    /// them.
    ///
    /// Only closures the bundler treated as roots carry `style_chunks`; a plain
    /// Light component keeps its member list. Delivering those members verbatim
    /// re-ships bytes the covering chunk already contains, and leaves the
    /// closure correct only if some other closure installs the chunk first.
    /// Resolving each member through the chunk index removes both problems.
    #[test]
    fn member_closures_deliver_the_chunk_that_covers_them() {
        let mut protocol = WebUIProtocol::default();
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        for tag in ["a-card", "b-card"] {
            protocol
                .fragments
                .insert(tag.to_string(), FragmentList::default());
            protocol.components.insert(
                tag.to_string(),
                webui_protocol::ComponentData {
                    css: format!(".{tag}{{display:block}}"),
                    ..Default::default()
                },
            );
        }
        protocol
            .fragments
            .insert("lazy-panel".to_string(), FragmentList::default());
        // Not a bundler root, so it keeps its member list.
        protocol.style_closures.insert(
            "lazy-panel".to_string(),
            webui_protocol::ComponentStyleClosure {
                component_tags: vec!["a-card".to_string(), "b-card".to_string()],
                style_chunks: Vec::new(),
            },
        );
        protocol.style_chunks.push(webui_protocol::StyleChunk {
            name: "_chunk-a-card-2".to_string(),
            css: ".a-card{display:block}\n.b-card{display:block}".to_string(),
            css_href: String::new(),
            component_tags: vec!["a-card".to_string(), "b-card".to_string()],
            css_strategy: None,
        });

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let styles = collect_component_styles(&protocol, ["lazy-panel"]).unwrap();
        assert_eq!(
            styles["closures"],
            serde_json::json!({ "lazy-panel": ["_chunk-a-card-2"] }),
            "both members resolve to one chunk, named once"
        );
        assert_eq!(
            styles["resources"].as_object().map(serde_json::Map::len),
            Some(1),
            "the per-member stylesheets the chunk already contains are not re-shipped"
        );
        assert!(
            styles["resources"]["_chunk-a-card-2"].is_object(),
            "the closure carries the chunk itself, not a dependency on another closure"
        );

        let handler = Protocol::from_compact(protocol);
        let index = handler.request_index();
        let roots = ["lazy-panel".to_owned()];
        let assets = collect_component_assets(handler.protocol(), &roots, &[], &index).unwrap();
        assert_eq!(assets.component_styles.to_serde_value(), styles);
        let mut known = Vec::new();
        set_component(&mut known, index.style_resource_index["_chunk-a-card-2"]);
        let delta = collect_component_assets(handler.protocol(), &roots, &known, &index).unwrap();
        assert!(!delta.component_styles.has_resources());
    }

    /// A member with no covering chunk still delivers its own stylesheet.
    #[test]
    fn member_closures_fall_back_when_no_chunk_covers_them() {
        let mut protocol = WebUIProtocol::default();
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        for tag in ["a-card", "solo-card"] {
            protocol
                .fragments
                .insert(tag.to_string(), FragmentList::default());
            protocol.components.insert(
                tag.to_string(),
                webui_protocol::ComponentData {
                    css: format!(".{tag}{{display:block}}"),
                    ..Default::default()
                },
            );
        }
        protocol
            .fragments
            .insert("lazy-panel".to_string(), FragmentList::default());
        protocol.style_closures.insert(
            "lazy-panel".to_string(),
            webui_protocol::ComponentStyleClosure {
                component_tags: vec!["a-card".to_string(), "solo-card".to_string()],
                style_chunks: Vec::new(),
            },
        );
        protocol.style_chunks.push(webui_protocol::StyleChunk {
            name: "_chunk-a-card-1".to_string(),
            css: ".a-card{display:block}".to_string(),
            css_href: String::new(),
            component_tags: vec!["a-card".to_string()],
            css_strategy: None,
        });

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let styles = collect_component_styles(&protocol, ["lazy-panel"]).unwrap();
        assert_eq!(
            styles["closures"],
            serde_json::json!({ "lazy-panel": ["_chunk-a-card-1", "solo-card"] }),
            "cascade order is preserved across the chunked and unchunked members"
        );
        assert!(styles["resources"]["solo-card"].is_object());
    }

    #[test]
    fn test_non_route_siblings_included_in_needed_components() {
        // Reproduces the commerce app layout: mp-app has both route children
        // (via outlet) AND non-route sibling components (mp-cart-panel, mp-footer).
        // All siblings must be in the needed set so their module CSS definitions
        // are emitted in <head> during SSR.
        let mut fragments = HashMap::new();

        // Entry → app-shell component
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("app-shell")],
                contains_boundary: false,
            },
        );

        // app-shell has: navbar (component), route (outlet), cart-panel (component)
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("my-navbar"),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/about".into(),
                        fragment_id: "page-about".into(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                    WebUIFragment::component("cart-panel"),
                ],

                contains_boundary: false,
            },
        );

        // Leaf fragments
        fragments.insert(
            "my-navbar".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<nav/>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "page-about".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<h1>About</h1>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "cart-panel".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<aside>Cart</aside>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        for name in ["app-shell", "my-navbar", "page-about", "cart-panel"] {
            let comp = protocol.components.entry(name.to_string()).or_default();
            comp.has_client_template = true;
            comp.css = format!(".{name}{{display:block}}");
        }

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let comp_index = build_component_index(&protocol);
        let (needed, _inv) = get_needed_components_for_request(
            &protocol,
            "index.html",
            "/about",
            "",
            (&comp_index, &CompiledRouteIndex::new(&protocol)),
        )
        .unwrap();

        assert!(
            needed.contains(&"app-shell".to_string()),
            "app-shell should be needed: {needed:?}"
        );
        assert!(
            needed.contains(&"my-navbar".to_string()),
            "my-navbar (non-route sibling) should be needed: {needed:?}"
        );
        assert!(
            needed.contains(&"page-about".to_string()),
            "page-about (active route) should be needed: {needed:?}"
        );
        assert!(
            needed.contains(&"cart-panel".to_string()),
            "cart-panel (non-route sibling) should be needed: {needed:?}"
        );
    }

    // ── RouteChainEntry.to_json + allowed_query tests ────────────────

    #[test]
    fn test_chain_entry_to_json_includes_allowed_query() {
        let entry = RouteChainEntry {
            component: "compose-page".into(),
            path: "compose".into(),
            params: HashMap::new(),
            exact: true,
            allowed_query: "action,to,subject".into(),
            keep_alive: false,
            cache_tags: Vec::new(),
            invalidates: Vec::new(),
            pending_component: String::new(),
            error_component: String::new(),
        };
        let json = entry.to_json();
        assert_eq!(json["allowedQuery"], "action,to,subject");
    }

    #[test]
    fn test_chain_entry_to_json_omits_empty_allowed_query() {
        let entry = RouteChainEntry {
            component: "home-page".into(),
            path: "/".into(),
            params: HashMap::new(),
            exact: true,
            allowed_query: String::new(),
            keep_alive: false,
            cache_tags: Vec::new(),
            invalidates: Vec::new(),
            pending_component: String::new(),
            error_component: String::new(),
        };
        let json = entry.to_json();
        assert!(
            json.get("allowedQuery").is_none(),
            "empty allowed_query should not appear in JSON"
        );
    }

    #[test]
    fn test_collect_route_chain_carries_allowed_query() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    exact: false,
                    children: vec![WebUiFragmentRoute {
                        path: "compose".into(),
                        fragment_id: "compose-page".into(),
                        exact: true,
                        allowed_query: "action,to".into(),
                        keep_alive: false,
                        ..Default::default()
                    }],
                    keep_alive: false,
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<h1>App</h1>"), WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "compose-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Compose</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol
            .components
            .entry("app-shell".into())
            .or_default()
            .css_href = "/app-shell.css".into();
        protocol
            .components
            .entry("compose-page".into())
            .or_default()
            .has_client_template = true;

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let chain = collect_route_chain(
            &protocol,
            "index.html",
            "/compose",
            &CompiledRouteIndex::new(&protocol),
        );
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].component, "app-shell");
        assert!(chain[0].allowed_query.is_empty());
        assert_eq!(chain[1].component, "compose-page");
        assert_eq!(chain[1].allowed_query, "action,to");
    }

    #[test]
    fn scriptless_partial_uses_navigation_keys_without_bootstrap_keys() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/items".into(),
                    fragment_id: "items-page".into(),
                    exact: true,
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "items-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Items</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "items-page".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                navigation_mode: Some(webui_protocol::StateProjectionMode::Keys as i32),
                navigation_keys: vec!["items".into(), "title".into()],
                ..Default::default()
            },
        );

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let partial = render_partial(
            &protocol,
            serde_json::json!({
                "items": [1, 2],
                "serverOnly": "secret",
                "title": "Catalog",
            }),
            "index.html",
            "/items",
            "",
        )
        .unwrap();

        assert_eq!(
            partial["state"],
            serde_json::json!({
                "items": [1, 2],
                "title": "Catalog",
            })
        );
    }

    #[test]
    fn partial_requires_explicit_navigation_keys() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("authored-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "authored-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Card</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "authored-card".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: webui_protocol::StateProjectionMode::Keys as i32,
                hydration_keys: vec!["title".into()],
                navigation_mode: Some(webui_protocol::StateProjectionMode::None as i32),
                ..Default::default()
            },
        );

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let partial = render_partial(
            &protocol,
            serde_json::json!({
                "serverOnly": "secret",
                "title": "Authored",
            }),
            "index.html",
            "/",
            "",
        )
        .unwrap();

        assert_eq!(partial["state"], serde_json::json!({}));
    }

    #[test]
    fn prepared_navigation_projects_owned_state_and_reports_matches() {
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "index.html".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/items".into(),
                        fragment_id: "items-page".into(),
                        exact: true,
                        ..Default::default()
                    })],
                    ..Default::default()
                },
            ),
            (
                "items-page".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Items</p>")],
                    ..Default::default()
                },
            ),
        ]));
        protocol.components.insert(
            "items-page".into(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                navigation_mode: Some(StateProjectionMode::Keys as i32),
                navigation_keys: vec!["serverDerived".into(), "title".into()],
                ..Default::default()
            },
        );
        let protocol = Protocol::new(protocol);
        let state = serde_json::json!({
            "serverDerived": [1, 2],
            "title": "Catalog",
            "serverOnly": [3, 4],
            "$webui": {"bodyEnd": "<script>host only</script>"}
        });
        let pointer = state["serverDerived"].as_array().unwrap().as_ptr();
        assert!(protocol.matches_route("index.html", "/items"));
        assert!(!protocol.matches_route("index.html", "/missing"));
        let partial = protocol
            .prepare_partial(state, "index.html", "/items", "")
            .unwrap();
        assert!(partial.is_match());
        assert_eq!(
            partial.response.state["serverDerived"]
                .as_array()
                .unwrap()
                .as_ptr(),
            pointer
        );
        let wire = serde_json::to_value(partial).unwrap();
        assert_eq!(
            wire["state"],
            serde_json::json!({"serverDerived": [1, 2], "title": "Catalog"})
        );
        assert_eq!(wire["path"], "/items");
        assert_eq!(wire["chain"][0]["component"], "items-page");
        assert!(wire.get("matched").is_none());
        let missing = protocol
            .prepare_partial(Value::Null, "index.html", "/missing", "")
            .unwrap();
        assert!(!missing.is_match());
    }

    #[test]
    fn prepared_navigation_matches_owned_and_raw_string_responses() {
        let protocol = prepared_partial_protocol(&["value"]);
        let state = serde_json::json!({
            "value": {"label": "片", "count": 42},
            "unused": ["discarded"],
            "$webui": {"headEnd": "<meta name=\"host-only\">"}
        });
        let prepared = protocol
            .prepare_partial(state.clone(), "index.html", "/", "")
            .unwrap();
        let bytes = serde_json::to_vec(&prepared).unwrap();
        assert_eq!(
            bytes,
            protocol
                .render_partial(state.clone(), "index.html", "/", "")
                .unwrap()
                .into_bytes()
        );
        assert_eq!(
            bytes,
            protocol
                .render_partial_json(&state.to_string(), "index.html", "/", "")
                .unwrap()
                .into_bytes()
        );
    }

    #[test]
    fn prepared_navigation_filters_reserved_state_when_projection_is_unknown() {
        let protocol = prepared_full_state_partial_protocol();
        let response = protocol
            .prepare_partial(
                serde_json::json!({
                    "value": 1,
                    "dynamicField": [2, 3],
                    "$webui": {"bodyEnd": "<script>host only</script>"}
                }),
                "index.html",
                "/",
                "",
            )
            .unwrap();
        let wire = serde_json::to_value(response).unwrap();
        assert_eq!(
            wire["state"],
            serde_json::json!({"value": 1, "dynamicField": [2, 3]})
        );
    }

    #[test]
    fn partial_navigation_keeps_style_paths_relative_to_the_asset_base() {
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "index.html".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/items".into(),
                        fragment_id: "items-page".into(),
                        exact: true,
                        ..Default::default()
                    })],
                    ..Default::default()
                },
            ),
            (
                "items-page".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Items</p>")],
                    ..Default::default()
                },
            ),
        ]));
        protocol.set_css_strategy(CssStrategy::Link);
        protocol.components.insert(
            "items-page".into(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                css_href: "items-page.css".into(),
                ..Default::default()
            },
        );
        protocol.asset_base = "https://cdn.example.com/default/".into();
        protocol.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(protocol);

        let json = protocol
            .render_partial(
                serde_json::json!({"$webui": {"assetBase": "https://cdn.example.com/b42/"}}),
                "index.html",
                "/items",
                "",
            )
            .unwrap();

        // The browser resolves partial paths against the document's base.
        assert!(json.contains(r#""items-page.css""#), "{json}");
        assert!(!json.contains("cdn.example.com"), "{json}");
        assert!(!json.contains("assetBase"), "{json}");
    }

    #[test]
    fn partial_navigation_preload_link_header_emits_bounded_safe_delta_styles() {
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "index.html".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/items".into(),
                        fragment_id: "items-page".into(),
                        exact: true,
                        ..Default::default()
                    })],
                    ..Default::default()
                },
            ),
            (
                "items-page".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Items</p>")],
                    ..Default::default()
                },
            ),
        ]));
        protocol.set_css_strategy(CssStrategy::Link);
        protocol.components.insert(
            "items-page".into(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                css_href: "items-page.css".into(),
                ..Default::default()
            },
        );
        protocol.asset_base = "/static/".into();
        protocol.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(protocol);

        let cold = protocol
            .prepare_partial(serde_json::json!({}), "index.html", "/items", "")
            .unwrap();
        assert_eq!(
            cold.preload_link_header(None).as_deref(),
            Some("</static/items-page.css>; rel=preload; as=style")
        );
        assert_eq!(
            cold.preload_link_header(Some("https://cdn.example.com/v2"))
                .as_deref(),
            Some("<https://cdn.example.com/v2/items-page.css>; rel=preload; as=style")
        );

        // Request-level `$webui.assetBase` overrides the protocol build-time base.
        let request_override = protocol
            .prepare_partial(
                serde_json::json!({"$webui": {"assetBase": "https://cdn.example.com/req/"}}),
                "index.html",
                "/items",
                "",
            )
            .unwrap();
        assert_eq!(
            request_override.asset_base(),
            Some("https://cdn.example.com/req/")
        );
        assert_eq!(
            request_override.preload_link_header(None).as_deref(),
            Some("<https://cdn.example.com/req/items-page.css>; rel=preload; as=style")
        );

        // An invalid `$webui.assetBase` omits preload hints instead of falling back to a stale base.
        let invalid_override = protocol
            .prepare_partial(
                serde_json::json!({"$webui": {"assetBase": "javascript:alert(1)"}}),
                "index.html",
                "/items",
                "",
            )
            .unwrap();
        assert_eq!(invalid_override.asset_base(), None);
        assert_eq!(invalid_override.preload_link_header(None), None);
        assert_eq!(invalid_override.preload_link_header(Some("/static/")), None);

        // An unanchored relative base (like `static/`) cannot be resolved safely against
        // arbitrary nested response URLs (e.g. `/users/42`), so the Link hint is omitted.
        let relative_override = protocol
            .prepare_partial(
                serde_json::json!({"$webui": {"assetBase": "static/"}}),
                "index.html",
                "/items",
                "",
            )
            .unwrap();
        assert_eq!(relative_override.asset_base(), Some("static/"));
        assert_eq!(relative_override.preload_link_header(None), None);
        assert_eq!(cold.preload_link_header(Some("static/")), None);
        assert_eq!(
            relative_override
                .preload_link_header(Some("/static/"))
                .as_deref(),
            Some("</static/items-page.css>; rel=preload; as=style")
        );

        let cold_json = serde_json::to_value(&cold).unwrap();
        let inv = cold_json["styleInventory"].as_str().unwrap();
        let warm = protocol
            .prepare_partial(serde_json::json!({}), "index.html", "/items", inv)
            .unwrap();
        assert_eq!(warm.preload_link_header(None), None);
    }

    #[test]
    fn partial_navigation_preload_link_header_rejects_unsafe_uris_and_non_link_strategies() {
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "index.html".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/bad".into(),
                        fragment_id: "bad-page".into(),
                        exact: true,
                        ..Default::default()
                    })],
                    ..Default::default()
                },
            ),
            (
                "bad-page".into(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Bad</p>")],
                    ..Default::default()
                },
            ),
        ]));
        protocol.set_css_strategy(CssStrategy::Link);
        protocol.components.insert(
            "bad-page".into(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                css_href: "bad.css>; rel=evil\r\nX-Injected: 1".into(),
                ..Default::default()
            },
        );
        protocol.populate_style_closures(&["index.html"]);
        let link_proto = Protocol::new(protocol.clone());
        let nav = link_proto
            .prepare_partial(serde_json::json!({}), "index.html", "/bad", "")
            .unwrap();
        assert_eq!(nav.preload_link_header(Some("/")), None);

        protocol.set_css_strategy(CssStrategy::Style);
        protocol
            .components
            .get_mut("bad-page")
            .unwrap()
            .css_href
            .clear();
        protocol.components.get_mut("bad-page").unwrap().css = "p { color: red; }".into();
        let style_proto = Protocol::new(protocol);
        let style_nav = style_proto
            .prepare_partial(serde_json::json!({}), "index.html", "/bad", "")
            .unwrap();
        assert_eq!(style_nav.preload_link_header(Some("/")), None);
    }

    #[test]
    fn prepared_navigation_keeps_state_for_resident_templates() {
        let protocol = prepared_partial_protocol(&["value"]);
        let first = protocol
            .prepare_partial(Value::Null, "index.html", "/", "")
            .unwrap();
        let first = serde_json::to_value(first).unwrap();
        let response = protocol
            .prepare_partial(
                serde_json::json!({"value": "updated", "unused": "drop"}),
                "index.html",
                "/",
                first
                    .get("styleInventory")
                    .and_then(Value::as_str)
                    .unwrap_or("01"),
            )
            .unwrap();
        let wire = serde_json::to_value(response).unwrap();
        assert!(wire.get("templates").is_none());
        assert_eq!(wire["state"], serde_json::json!({"value": "updated"}));
    }

    #[test]
    fn fully_static_scriptless_partial_emits_empty_state() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("static-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "static-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Static</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "static-card".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                navigation_mode: Some(webui_protocol::StateProjectionMode::None as i32),
                ..Default::default()
            },
        );

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let partial = render_partial(
            &protocol,
            serde_json::json!({ "serverOnly": "secret" }),
            "index.html",
            "/",
            "",
        )
        .unwrap();

        assert_eq!(partial["state"], serde_json::json!({}));
    }

    #[test]
    fn test_render_partial_includes_sibling_boundary_templates() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    exact: false,
                    children: vec![
                        WebUiFragmentRoute {
                            path: "inbox".into(),
                            fragment_id: "inbox-page".into(),
                            exact: true,
                            pending_component: "inbox-loading".into(),
                            ..Default::default()
                        },
                        WebUiFragmentRoute {
                            path: "settings".into(),
                            fragment_id: "settings-page".into(),
                            exact: true,
                            pending_component: "settings-loading".into(),
                            error_component: "settings-error".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );

        for name in [
            "app-shell",
            "inbox-page",
            "inbox-loading",
            "settings-page",
            "settings-loading",
            "settings-error",
        ] {
            fragments.insert(
                name.to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw(format!("<p>{name}</p>"))],
                    contains_boundary: false,
                },
            );
        }

        let mut protocol = WebUIProtocol::new(fragments);
        for name in [
            "app-shell",
            "inbox-page",
            "inbox-loading",
            "settings-page",
            "settings-loading",
            "settings-error",
        ] {
            let component = protocol.components.entry(name.to_string()).or_default();
            component.is_template_host = true;
            component.has_client_template = true;
        }

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let partial =
            render_partial_metadata(&protocol, "index.html", "/inbox", "", &mut index).unwrap();
        assert!(partial.get("templates").is_none());
        let static_hosts = partial["staticHosts"].as_array().unwrap();

        assert!(
            static_hosts.iter().any(|v| v == "settings-loading"),
            "sibling pending staticHost should be included for route transitions: {partial}"
        );
        assert!(
            static_hosts.iter().any(|v| v == "settings-error"),
            "sibling error staticHost should be included for failed route transitions: {partial}"
        );
        let chain = partial["chain"].as_array().unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0]["component"], "app-shell");
        assert_eq!(chain[1]["component"], "inbox-page");
    }

    // ── resolve_tag_templates tests ──────────────────────────────────

    #[test]
    fn test_resolve_tag_templates_multiple_params() {
        let tags = vec!["folder:{folderId}:user:{userId}".to_string()];
        let mut params = HashMap::new();
        params.insert("folderId".to_string(), "drafts".to_string());
        params.insert("userId".to_string(), "abc".to_string());
        let resolved = resolve_tag_templates(&tags, &params);
        assert_eq!(resolved, vec!["folder:drafts:user:abc"]);
    }

    #[test]
    fn test_resolve_tag_templates_missing_param_left_unresolved() {
        let tags = vec!["thread:{threadId}".to_string()];
        let params = HashMap::new();
        let resolved = resolve_tag_templates(&tags, &params);
        assert_eq!(resolved, vec!["thread:{threadId}"]);
    }

    // ── Chain entry to_json with new fields ───────────────────────

    #[test]
    fn test_chain_entry_to_json_includes_new_fields() {
        let entry = RouteChainEntry {
            component: "mail-thread".into(),
            path: "email/:threadId".into(),
            params: {
                let mut p = HashMap::new();
                p.insert("threadId".to_string(), "42".to_string());
                p
            },
            exact: true,
            allowed_query: String::new(),
            keep_alive: false,
            cache_tags: vec!["thread:42".to_string()],
            invalidates: vec!["inbox".to_string(), "counts".to_string()],
            pending_component: "mail-skeleton".into(),
            error_component: "error-page".into(),
        };
        let json = entry.to_json();
        assert_eq!(json["pendingComponent"], "mail-skeleton");
        assert_eq!(json["errorComponent"], "error-page");
        let inv = json["invalidates"].as_array().unwrap();
        assert_eq!(inv.len(), 2);
        assert_eq!(inv[0], "inbox");
        assert_eq!(inv[1], "counts");
    }

    #[test]
    fn test_chain_entry_to_json_omits_empty_new_fields() {
        let entry = RouteChainEntry {
            component: "home-page".into(),
            path: "/".into(),
            params: HashMap::new(),
            exact: true,
            allowed_query: String::new(),
            keep_alive: false,
            cache_tags: Vec::new(),
            invalidates: Vec::new(),
            pending_component: String::new(),
            error_component: String::new(),
        };
        let json = entry.to_json();
        assert!(json.get("pendingComponent").is_none());
        assert!(json.get("errorComponent").is_none());
        assert!(json.get("invalidates").is_none());
    }

    // ── render_partial with cache tags ────────────────────────────

    #[test]
    fn test_render_partial_includes_resolved_cache_tags() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    exact: false,
                    children: vec![WebUiFragmentRoute {
                        path: "email/:threadId".into(),
                        fragment_id: "mail-thread".into(),
                        exact: true,
                        cache_tags: vec!["thread:{threadId}".to_string(), "inbox".to_string()],
                        ..Default::default()
                    }],
                    cache_tags: vec!["folders".to_string()],
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<h1>App</h1>"), WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mail-thread".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Thread</p>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let partial =
            render_partial_metadata(&protocol, "index.html", "/email/42", "", &mut index).unwrap();
        let tags = partial["cacheTags"].as_array().unwrap();
        let tag_strings: Vec<&str> = tags.iter().map(|v| v.as_str().unwrap()).collect();
        assert!(
            tag_strings.contains(&"folders"),
            "should contain parent tags"
        );
        assert!(
            tag_strings.contains(&"thread:42"),
            "should resolve threadId param to 42"
        );
        assert!(tag_strings.contains(&"inbox"), "should contain static tags");
    }

    // ── render_action_response tests ─────────────────────────────

    #[test]
    fn test_render_action_response_returns_resolved_invalidation_tags() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    exact: false,
                    children: vec![WebUiFragmentRoute {
                        path: "compose".into(),
                        fragment_id: "compose-page".into(),
                        exact: true,
                        invalidates: vec![
                            "inbox".to_string(),
                            "sent".to_string(),
                            "counts".to_string(),
                        ],
                        ..Default::default()
                    }],
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<h1>App</h1>"), WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "compose-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Compose</p>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let result = render_action_response(
            &protocol,
            serde_json::json!({"ok": true}),
            "index.html",
            "/compose",
            &mut index,
        );

        let tags = result["invalidateTags"].as_array().unwrap();
        let tag_strings: Vec<&str> = tags.iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(tag_strings, vec!["inbox", "sent", "counts"]);
        assert_eq!(result["state"]["ok"], true);
    }

    #[test]
    fn test_render_action_response_resolves_param_placeholders() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    exact: false,
                    children: vec![WebUiFragmentRoute {
                        path: "email/:threadId/reply".into(),
                        fragment_id: "reply-page".into(),
                        exact: true,
                        invalidates: vec!["thread:{threadId}".to_string(), "inbox".to_string()],
                        ..Default::default()
                    }],
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<h1>App</h1>"), WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "reply-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Reply</p>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);

        let protocol = CompactProtocol::from_ir(&protocol).unwrap();
        let mut index = ProtocolIndex::new(&protocol);
        let result = render_action_response(
            &protocol,
            serde_json::json!({}),
            "index.html",
            "/email/42/reply",
            &mut index,
        );

        let tags = result["invalidateTags"].as_array().unwrap();
        let tag_strings: Vec<&str> = tags.iter().map(|v| v.as_str().unwrap()).collect();
        assert!(tag_strings.contains(&"thread:42"));
        assert!(tag_strings.contains(&"inbox"));
    }

    #[test]
    fn protocol_new_detects_link_strategy_from_component_asset_style_preloads() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head><title>App</title>"),
                    WebUIFragment::signal(
                        format!("{}head_end", crate::STRUCTURAL_SIGNAL_PREFIX),
                        true,
                    ),
                    WebUIFragment::raw("</head><body><p>Hi</p></body></html>"),
                ],
                contains_boundary: false,
            },
        );
        let mut raw = WebUIProtocol::new(fragments);
        raw.set_css_strategy(webui_protocol::CssStrategy::Style);
        raw.component_asset_style_preloads
            .push(webui_protocol::ComponentAssetStylePreload {
                root: "remote-widget".to_string(),
                style_hrefs: vec!["remote-widget.css".to_string()],
            });

        let protocol = Protocol::new(raw);
        assert!(
            css_strategy_mask_has(protocol.css_strategy_mask, CssStrategy::Link),
            "Protocol::new must set CSS_STRATEGY_BIT_LINK for component_asset_style_preloads"
        );
        assert!(
            protocol
                .component_asset_style_manifest
                .as_deref()
                .is_ok_and(|m| m.contains("remote-widget.css")),
            "expected remote-widget.css in component_asset_style_manifest: {:?}",
            protocol.component_asset_style_manifest
        );

        let handler = crate::WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut html = String::new();
        let mut out = crate::aot_runtime::StringSink(&mut html);
        handler
            .render(
                &protocol,
                &serde_json::json!({}),
                &crate::RenderOptions::new("index.html", "/"),
                &mut out,
            )
            .expect("render");
        assert!(
            html.contains("remote-widget.css"),
            "expected component asset stylesheet preload metadata in rendered HTML: {html}"
        );
    }
}
