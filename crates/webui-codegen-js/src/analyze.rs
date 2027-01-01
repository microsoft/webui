// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time protocol validation, indexing, and static analysis for AOT JS SSR.

use std::collections::{BTreeMap, HashMap, HashSet};

use webui_protocol::i18n::{MessageUse, MessageValue, MAX_MESSAGE_ARGS};
use webui_protocol::{
    condition_expr, web_ui_fragment::Fragment, ComponentAssetStylePreload, ComponentWorkPolicy,
    ConditionExpr, CssStrategy, InitialStateStrategy, StateProjectionMode, WebUIFragment,
    WebUIFragmentAttribute, WebUIProtocol,
};

use crate::js_str::{
    build_css_module_data_uri, escape_script_json, escape_style_text, html_escape,
    push_escaped_link_href, style_text_needs_escape,
};
use crate::{CodegenError, JsSsrOptions, JsSsrPlugin};

/// Compiler-owned structural signal prefix matching `webui_handler::STRUCTURAL_SIGNAL_PREFIX`.
pub(crate) const STRUCTURAL_SIGNAL_PREFIX: &str = "}}}webui:";

/// Extract the logical structural token from a raw signal, if any.
#[must_use]
pub(crate) fn structural_signal_value(
    signal: &webui_protocol::WebUIFragmentSignal,
) -> Option<&str> {
    if !signal.raw {
        return None;
    }
    signal.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX)
}

/// Compute the canonical camelCase component prop name for an attribute fragment,
/// matching `component_attr_source` + `push_component_attr_name` in `webui-handler`.
#[must_use]
pub(crate) fn component_prop_name(attribute: &WebUIFragmentAttribute) -> String {
    let takes_complex_branch = attribute.condition_tree.is_none()
        && attribute.template.is_empty()
        && !attribute.value.is_empty()
        && !attribute.raw_value
        && attribute.complex;
    let source = if takes_complex_branch {
        attribute.name.strip_prefix(':').unwrap_or(&attribute.name)
    } else {
        attribute.name.as_str()
    };
    let stripped = source.strip_prefix(':').unwrap_or(source);
    webui_protocol::attrs::attribute_to_camel(stripped)
}

/// Whether `href` is relative to the build/request asset base, matching
/// `webui_handler::is_base_relative`.
#[must_use]
pub(crate) fn is_base_relative(href: &str) -> bool {
    !href.starts_with('/')
        && href
            .find([':', '/'])
            .is_none_or(|end| href.as_bytes()[end] == b'/')
}

/// Find the byte end of a leading HTML doctype declaration, matching
/// `webui_handler::doctype_prefix_end`.
#[must_use]
pub(crate) fn doctype_prefix_end(raw: &str) -> Option<usize> {
    const PREFIX: &[u8] = b"<!doctype";

    let bytes = raw.as_bytes();
    let mut cursor = usize::from(bytes.starts_with(b"\xEF\xBB\xBF")) * 3;
    while bytes
        .get(cursor)
        .is_some_and(|byte| byte.is_ascii_whitespace())
    {
        cursor += 1;
    }

    let prefix_end = cursor.checked_add(PREFIX.len())?;
    if !bytes.get(cursor..prefix_end)?.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let separator = *bytes.get(prefix_end)?;
    if separator != b'>' && !separator.is_ascii_whitespace() {
        return None;
    }

    let mut quote = None;
    for (offset, byte) in bytes[prefix_end..].iter().copied().enumerate() {
        match quote {
            Some(active) if byte == active => quote = None,
            Some(_) => {}
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if byte == b'>' => return Some(prefix_end + offset + 1),
            None => {}
        }
    }
    None
}

/// Feature flags detected during build-time protocol scan so unused runtime
/// helpers are omitted from the emitted ESM.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct FeatureFlags {
    pub(crate) has_predicates: bool,
    pub(crate) has_value_attr: bool,
    pub(crate) has_routes: bool,
    pub(crate) has_boundaries: bool,
    pub(crate) has_deferrable_boundaries: bool,
    pub(crate) has_virtual: bool,
    pub(crate) has_lazy_if: bool,
    pub(crate) has_hydration_reads: bool,
    pub(crate) has_style_closures: bool,
    pub(crate) has_component_assets: bool,
    pub(crate) has_raw_bindings: bool,
    pub(crate) has_string_length: bool,
    pub(crate) has_style_escaping: bool,
    pub(crate) has_style_only_inlined: bool,
    pub(crate) has_messages: bool,
    pub(crate) has_message_paths: bool,
}

/// Precomputed per-component metadata needed by codegen.
pub(crate) struct PreparedComponent<'a> {
    pub(crate) uses_shadow_dom: bool,
    pub(crate) is_interaction: bool,
    pub(crate) inert_ssr_only: bool,
    pub(crate) style_only_inlined: bool,
    pub(crate) css_strategy: CssStrategy,
    pub(crate) css_href: &'a str,
    pub(crate) escaped_css: String,
    pub(crate) css_needs_escape: bool,
    pub(crate) inline_source_ineligible: bool,
    pub(crate) module_data_uri: Option<String>,
    /// True when this component was compiled by the WebUI plugin (AOT client JS).
    pub(crate) has_client_template: bool,
    /// True when this component is a scriptless static template host (`"th":1`).
    pub(crate) is_template_host: bool,
    pub(crate) legacy_template: &'a str,
    pub(crate) hydration_mode: StateProjectionMode,
    pub(crate) hydration_keys: &'a [String],
    pub(crate) navigation_mode: Option<StateProjectionMode>,
    pub(crate) navigation_keys: &'a [String],
}

/// Precomputed style chunk metadata.
pub(crate) struct PreparedStyleChunk<'a> {
    pub(crate) name: &'a str,
    pub(crate) css_strategy: CssStrategy,
    pub(crate) css_href: &'a str,
    pub(crate) escaped_css: String,
    pub(crate) css_needs_escape: bool,
    pub(crate) inline_source_ineligible: bool,
    pub(crate) members: &'a [String],
}

/// Complete analyzed protocol ready for JS code emission.
pub(crate) struct AnalyzedProtocol<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) default_entry: String,
    pub(crate) hydration: bool,
    pub(crate) css_strategy: CssStrategy,
    pub(crate) uses_link: bool,
    pub(crate) uses_style: bool,
    pub(crate) uses_module: bool,
    pub(crate) flags: FeatureFlags,
    /// One live-operand bitmask per server slot, in manifest order.
    pub(crate) message_slots: BTreeMap<u32, u16>,
    /// Sorted fragment IDs; position is the numeric fragment slot `_f0`, `_f1`, ...
    pub(crate) fragment_ids: Vec<&'a str>,
    pub(crate) fragment_slots: HashMap<&'a str, usize>,
    /// Fragments eligible to be inlined directly into their single `<if>` or `<for>` callsite.
    pub(crate) inline_fragments: HashSet<&'a str>,
    /// Template-attribute-only sub-fragments (inlined directly into attribute expressions).
    pub(crate) template_attr_fragments: HashSet<&'a str>,
    /// `<fallback>` fragment trees rendered without hydration markers during `advance()` deferral.
    pub(crate) plain_ssr_fragments: HashSet<&'a str>,
    /// Per-fragment top-level state root keys read during SSR (for route-scoped streaming state pruning).
    pub(crate) fragment_read_roots: HashMap<&'a str, Vec<&'a str>>,
    /// Component/client-fragment tag -> deterministic bit index (matches `build_component_index`).
    pub(crate) component_index: BTreeMap<&'a str, u32>,
    /// Style resource name -> deterministic bit index (matches `build_style_resource_index` fallback).
    pub(crate) style_resource_index: BTreeMap<&'a str, u32>,
    /// Component tag -> covering chunk index (empty unless CSS bundling enabled).
    pub(crate) style_chunk_index: HashMap<&'a str, u32>,
    /// Precomputed component records keyed by tag name (deterministic BTree order).
    pub(crate) components: BTreeMap<&'a str, PreparedComponent<'a>>,
    /// Precomputed style chunks in protocol order.
    pub(crate) style_chunks: Vec<PreparedStyleChunk<'a>>,
    /// Component asset preloads partitioned into Shadow manifest + Light document links.
    pub(crate) shadow_asset_manifest: String,
    pub(crate) light_asset_hrefs: Vec<String>,
    pub(crate) light_asset_links_html: String,
    /// Precomputed static Shadow style HTML (no nonce, no runtime assetBase override, non-streaming)
    /// keyed by component tag -> `(html, resource_bit_index, inline_source_eligible)`.
    pub(crate) prepared_shadow_styles: HashMap<&'a str, (String, u32, bool)>,
    /// Boundary declarations keyed by `declaration_id` -> `(owner, name)`.
    pub(crate) boundary_declarations: BTreeMap<u32, (&'a str, &'a str)>,
    /// `<for>` loop fragment IDs whose iterations flush buffered HTML into `ctx.bw`.
    pub(crate) bw_flush_loops: HashSet<&'a str>,
    /// Fragment IDs that may write directly into `ctx.bw` when rendering to bytes.
    pub(crate) bw_flushing_fragments: HashSet<&'a str>,
    /// Component tags whose template fragment list is empty and has no CSS/module side effects.
    pub(crate) empty_components: HashSet<&'a str>,
}

impl<'a> AnalyzedProtocol<'a> {
    pub(crate) fn build(
        protocol: &'a WebUIProtocol,
        options: &JsSsrOptions,
    ) -> Result<Self, CodegenError> {
        validate_protocol(protocol)?;

        let hydration = matches!(options.plugin, JsSsrPlugin::WebUI);
        let css_strategy = protocol.css_strategy();
        let uses_link = protocol.uses_css_strategy(CssStrategy::Link);
        let uses_style = protocol.uses_css_strategy(CssStrategy::Style);
        let uses_module = protocol.uses_css_strategy(CssStrategy::Module);

        let mut fragment_ids: Vec<&'a str> =
            protocol.fragments.keys().map(String::as_str).collect();
        fragment_ids.sort_unstable();
        let mut fragment_slots = HashMap::with_capacity(fragment_ids.len());
        for (slot, &id) in fragment_ids.iter().enumerate() {
            fragment_slots.insert(id, slot);
        }

        let component_index = build_component_index(protocol);
        let raw_style_index = build_style_resource_index(protocol);
        let style_resource_index = if raw_style_index.is_empty() {
            component_index.clone()
        } else {
            raw_style_index
        };
        let style_chunk_index = protocol.style_chunk_index();

        let (mut flags, message_slots) = scan_features(protocol)?;
        let components = build_prepared_components(protocol, &mut flags);
        let style_chunks = build_prepared_style_chunks(protocol, &mut flags);
        let (shadow_asset_manifest, light_asset_hrefs, light_asset_links_html) =
            build_component_asset_preloads(protocol, uses_link)?;
        let prepared_shadow_styles =
            build_prepared_shadow_styles(protocol, &components, &style_resource_index);
        let boundary_declarations = collect_boundary_declarations(protocol);
        let inline_fragments = compute_inline_fragments(protocol, &options.default_entry);
        let template_attr_fragments =
            collect_template_attr_only_fragments(protocol, &options.default_entry);
        let plain_ssr_fragments = collect_plain_ssr_fragments(protocol);
        let fragment_read_roots = collect_fragment_read_roots(protocol);
        let (bw_flush_loops, bw_flushing_fragments) =
            compute_bw_flushing(protocol, &options.default_entry);
        let empty_components = compute_empty_components(protocol, &components);

        Ok(Self {
            protocol,
            default_entry: options.default_entry.clone(),
            hydration,
            css_strategy,
            uses_link,
            uses_style,
            uses_module,
            flags,
            message_slots,
            fragment_ids,
            fragment_slots,
            inline_fragments,
            template_attr_fragments,
            plain_ssr_fragments,
            fragment_read_roots,
            component_index,
            style_resource_index,
            style_chunk_index,
            components,
            style_chunks,
            shadow_asset_manifest,
            light_asset_hrefs,
            light_asset_links_html,
            prepared_shadow_styles,
            boundary_declarations,
            bw_flush_loops,
            bw_flushing_fragments,
            empty_components,
        })
    }

    #[must_use]
    pub(crate) fn estimated_source_bytes(&self) -> usize {
        let frag_bytes: usize = self
            .protocol
            .fragments
            .values()
            .map(|list| {
                list.fragments
                    .iter()
                    .map(|f| match f.fragment.as_ref() {
                        Some(Fragment::Raw(r)) => r.value.len() + 12,
                        _ => 48,
                    })
                    .sum::<usize>()
            })
            .sum();
        let comp_bytes: usize = self
            .protocol
            .components
            .values()
            .map(|c| c.css.len() + c.template.len() + 64)
            .sum();
        frag_bytes + comp_bytes
    }

    #[must_use]
    pub(crate) fn component_owns_css_tree(&self, tag: &str) -> bool {
        !self.protocol.style_closures.is_empty()
            && self
                .components
                .get(tag)
                .is_some_and(|component| component.uses_shadow_dom)
    }

    #[must_use]
    pub(crate) fn uses_component_projection(&self) -> bool {
        self.protocol.initial_state_strategy == InitialStateStrategy::Components as i32
    }
}

fn validate_protocol(protocol: &WebUIProtocol) -> Result<(), CodegenError> {
    protocol.validate()?;
    validate_supported_features(protocol)?;

    if protocol.style_closures.is_empty() {
        let requires_closures = protocol.components.iter().any(|(tag, component)| {
            protocol.component_style_resource(tag).is_some() || component.uses_shadow_dom
        });
        if requires_closures {
            return Err(CodegenError::InvalidProtocol(
                "component style closure metadata is required by this protocol".to_owned(),
            ));
        }
        return Ok(());
    }

    let mut seen = HashSet::new();
    for (root, closure) in &protocol.style_closures {
        seen.clear();
        for tag in &closure.component_tags {
            if !seen.insert(tag.as_str()) {
                return Err(CodegenError::InvalidProtocol(format!(
                    "component style closure `{root}` contains duplicate resource `{tag}`"
                )));
            }
            if protocol.component_style_resource(tag).is_none() {
                return Err(CodegenError::InvalidProtocol(format!(
                    "component style closure `{root}` references missing resource `{tag}`"
                )));
            }
        }
    }

    for (tag, component) in &protocol.components {
        if !component.uses_shadow_dom {
            continue;
        }
        let Some(fragments) = protocol.fragments.get(tag) else {
            continue;
        };
        if !protocol.style_closures.contains_key(tag) {
            return Err(CodegenError::InvalidProtocol(format!(
                "component style closure metadata is missing Shadow root `{tag}`"
            )));
        }
        let hook_count = fragments
            .fragments
            .iter()
            .filter(|fragment| {
                matches!(
                    fragment.fragment.as_ref(),
                    Some(Fragment::Signal(signal))
                        if structural_signal_value(signal)
                            .and_then(|v| v.strip_prefix("shadow_styles:"))
                            == Some(tag.as_str())
                )
            })
            .count();
        if hook_count == 0 {
            return Err(CodegenError::InvalidProtocol(format!(
                "Shadow component `{tag}` is missing its compiler style insertion hook"
            )));
        }
        if hook_count > 1 {
            return Err(CodegenError::InvalidProtocol(format!(
                "Shadow component `{tag}` emitted more than one style insertion hook"
            )));
        }
    }

    Ok(())
}

/// Resolve a compiled fragment ID (including nested `if_N`, `for_N`, `route_*`,
/// `fallback_*`, or lazy `owner::lazy:@N` sub-fragments) back to its owning
/// component (`component <my-header>`) or entry template (`template \`index.html\``).
#[cold]
#[inline(never)]
#[must_use]
pub(crate) fn describe_fragment_owner(protocol: &WebUIProtocol, frag_id: &str) -> String {
    if let Some(cf) = protocol.client_fragments.get(frag_id) {
        if !cf.owner.is_empty() {
            return if protocol.components.contains_key(&cf.owner) {
                format!("component <{}> (lazy fragment `{frag_id}`)", cf.owner)
            } else {
                format!("template `{}` (lazy fragment `{frag_id}`)", cf.owner)
            };
        }
    }

    // Build child -> parent map iteratively across protocol fragments (deterministic sorted order).
    let mut sorted_ids: Vec<&str> = protocol.fragments.keys().map(String::as_str).collect();
    sorted_ids.sort_unstable();
    let mut parent_of: HashMap<&str, &str> = HashMap::new();
    for &pid in &sorted_ids {
        let Some(list) = protocol.fragments.get(pid) else {
            continue;
        };
        let mut route_stack: Vec<&webui_protocol::WebUiFragmentRoute> = Vec::new();
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::IfCond(ic)) if ic.fragment_id != pid => {
                    parent_of.entry(ic.fragment_id.as_str()).or_insert(pid);
                }
                Some(Fragment::ForLoop(fl)) if fl.fragment_id != pid => {
                    parent_of.entry(fl.fragment_id.as_str()).or_insert(pid);
                }
                Some(Fragment::Attribute(a)) if !a.template.is_empty() && a.template != pid => {
                    parent_of.entry(a.template.as_str()).or_insert(pid);
                }
                Some(Fragment::Boundary(b))
                    if !b.fallback_fragment_id.is_empty() && b.fallback_fragment_id != pid =>
                {
                    parent_of
                        .entry(b.fallback_fragment_id.as_str())
                        .or_insert(pid);
                }
                Some(Fragment::Route(r)) => route_stack.push(r),
                _ => {}
            }
        }
        while let Some(r) = route_stack.pop() {
            if !r.content_fragment_id.is_empty() && r.content_fragment_id != pid {
                parent_of
                    .entry(r.content_fragment_id.as_str())
                    .or_insert(pid);
            }
            for child in &r.children {
                route_stack.push(child);
            }
        }
    }

    let mut root = frag_id;
    let mut seen = HashSet::new();
    while !protocol.components.contains_key(root) {
        if !seen.insert(root) {
            break;
        }
        if let Some(cf) = protocol.client_fragments.get(root) {
            if !cf.owner.is_empty() {
                root = cf.owner.as_str();
                continue;
            }
        }
        let Some(&parent) = parent_of.get(root) else {
            break;
        };
        root = parent;
    }

    if protocol.components.contains_key(root) {
        if root == frag_id {
            format!("component <{root}>")
        } else {
            format!("component <{root}> (fragment `{frag_id}`)")
        }
    } else if root == frag_id {
        format!("template `{root}`")
    } else {
        format!("template `{root}` (fragment `{frag_id}`)")
    }
}

fn validate_supported_features(protocol: &WebUIProtocol) -> Result<(), CodegenError> {
    let mut sorted_ids: Vec<&str> = protocol.fragments.keys().map(String::as_str).collect();
    sorted_ids.sort_unstable();
    for owner_id in sorted_ids {
        let Some(list) = protocol.fragments.get(owner_id) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::IfCond(if_cond)) if if_cond.lazy => {
                    let owner = describe_fragment_owner(protocol, owner_id);
                    return Err(CodegenError::UnsupportedFeature(format!(
                        "lazy conditional `<if lazy>` in {owner} (target `{}`) is not yet supported \
                         by the AOT JS SSR backend; use the native `webui-handler` / `@microsoft/webui` \
                         runtime for protocols with lazy regions",
                        if_cond.fragment_id
                    )));
                }
                Some(Fragment::ForLoop(for_loop)) if for_loop.virtual_config.is_some() => {
                    let owner = describe_fragment_owner(protocol, owner_id);
                    return Err(CodegenError::UnsupportedFeature(format!(
                        "virtualized `<for each=\"{} in {}\">` repeat in {owner} (target `{}`) is \
                         not yet supported by the AOT JS SSR backend; use the native `webui-handler` \
                         / `@microsoft/webui` runtime for protocols with virtual repeats",
                        for_loop.item, for_loop.collection, for_loop.fragment_id
                    )));
                }
                Some(Fragment::Message(msg)) if msg.args.len() > MAX_MESSAGE_ARGS => {
                    let owner = describe_fragment_owner(protocol, owner_id);
                    return Err(CodegenError::InvalidProtocol(format!(
                        "message `@{}` in {owner} has {} arguments, exceeding the maximum of {}",
                        msg.key,
                        msg.args.len(),
                        MAX_MESSAGE_ARGS
                    )));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn build_component_index<'a>(protocol: &'a WebUIProtocol) -> BTreeMap<&'a str, u32> {
    let mut sorted: Vec<&'a str> = protocol
        .fragments
        .keys()
        .filter(|key| key.contains('-'))
        .chain(protocol.client_fragments.keys())
        .map(String::as_str)
        .collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut map = BTreeMap::new();
    for (i, name) in sorted.into_iter().enumerate() {
        if let Ok(idx) = u32::try_from(i) {
            map.insert(name, idx);
        }
    }
    map
}

fn has_style_only_inlined_components(protocol: &WebUIProtocol) -> bool {
    protocol.components.keys().any(|tag| {
        !protocol.fragments.contains_key(tag) && protocol.component_style_resource(tag).is_some()
    })
}

fn build_style_resource_index<'a>(protocol: &'a WebUIProtocol) -> BTreeMap<&'a str, u32> {
    if protocol.style_chunks.is_empty() && !has_style_only_inlined_components(protocol) {
        return BTreeMap::new();
    }
    let mut sorted: Vec<&'a str> = protocol
        .components
        .keys()
        .filter(|tag| protocol.component_style_resource(tag).is_some())
        .map(String::as_str)
        .chain(protocol.style_chunks.iter().map(|c| c.name.as_str()))
        .collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut map = BTreeMap::new();
    for (i, name) in sorted.into_iter().enumerate() {
        if let Ok(idx) = u32::try_from(i) {
            map.insert(name, idx);
        }
    }
    map
}

fn path_mentions_length(path: &str) -> bool {
    path.split('.').any(|seg| seg == "length")
}

fn scan_condition_features(condition: &ConditionExpr, flags: &mut FeatureFlags) {
    let mut stack = vec![condition];
    while let Some(node) = stack.pop() {
        match node.expr.as_ref() {
            Some(condition_expr::Expr::Predicate(pred)) => {
                flags.has_predicates = true;
                if path_mentions_length(&pred.left) || path_mentions_length(&pred.right) {
                    flags.has_string_length = true;
                }
            }
            Some(condition_expr::Expr::Identifier(id)) => {
                if path_mentions_length(&id.value) {
                    flags.has_string_length = true;
                }
            }
            Some(condition_expr::Expr::Not(not)) => {
                if let Some(inner) = not.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Some(condition_expr::Expr::Compound(c)) => {
                if let Some(right) = c.right.as_deref() {
                    stack.push(right);
                }
                if let Some(left) = c.left.as_deref() {
                    stack.push(left);
                }
            }
            None => {}
        }
    }
}

fn scan_message_features(
    message: &MessageUse,
    flags: &mut FeatureFlags,
    slots: &mut BTreeMap<u32, u16>,
) -> Result<(), CodegenError> {
    const _: () = assert!(MAX_MESSAGE_ARGS <= u16::BITS as usize);
    let mut live = 0u16;
    for (index, arg) in message.args.iter().enumerate() {
        if let MessageValue::Path(path) = &arg.value {
            live |= 1 << index;
            flags.has_string_length |= path_mentions_length(path);
        }
    }
    // Different lexical paths may share a slot, not different live positions.
    if *slots.entry(message.slot).or_insert(live) != live {
        return Err(CodegenError::InvalidProtocol(format!(
            "inconsistent live arguments for message slot {}; rebuild the application",
            message.slot
        )));
    }
    flags.has_messages = true;
    flags.has_message_paths |= live != 0;
    Ok(())
}

fn scan_features(
    protocol: &WebUIProtocol,
) -> Result<(FeatureFlags, BTreeMap<u32, u16>), CodegenError> {
    // Never allocate a dense array by an unchecked slot ID.
    let mut slots = BTreeMap::new();
    let mut flags = FeatureFlags {
        has_hydration_reads: !protocol.hydration_reads.is_empty(),
        has_style_closures: !protocol.style_closures.is_empty(),
        has_component_assets: !protocol.component_asset_style_preloads.is_empty(),
        has_style_only_inlined: has_style_only_inlined_components(protocol),
        ..FeatureFlags::default()
    };

    for list in protocol.fragments.values() {
        if list.contains_boundary {
            flags.has_boundaries = true;
        }
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Route(_)) => flags.has_routes = true,
                Some(Fragment::Boundary(b)) => {
                    flags.has_boundaries = true;
                    if b.deferrable {
                        flags.has_deferrable_boundaries = true;
                    }
                    if let Some(raw_key) = b.key.as_deref() {
                        let key_path = raw_key
                            .trim()
                            .strip_prefix("{{")
                            .and_then(|s| s.strip_suffix("}}"))
                            .unwrap_or(raw_key)
                            .trim();
                        if path_mentions_length(key_path) {
                            flags.has_string_length = true;
                        }
                    }
                }
                Some(Fragment::ForLoop(for_loop)) => {
                    if for_loop.virtual_config.is_some() {
                        flags.has_virtual = true;
                    }
                    if path_mentions_length(&for_loop.collection) {
                        flags.has_string_length = true;
                    }
                }
                Some(Fragment::IfCond(if_cond)) => {
                    if if_cond.lazy {
                        flags.has_lazy_if = true;
                    }
                    if let Some(cond) = if_cond.condition.as_ref() {
                        scan_condition_features(cond, &mut flags);
                    }
                }
                Some(Fragment::Attribute(attr)) => {
                    if let Some(cond) = attr.condition_tree.as_ref() {
                        scan_condition_features(cond, &mut flags);
                    }
                    if !attr.raw_value && attr.template.is_empty() {
                        if !attr.complex && attr.name == "value" {
                            flags.has_value_attr = true;
                        }
                        if path_mentions_length(&attr.value) {
                            flags.has_string_length = true;
                        }
                    }
                }
                Some(Fragment::Signal(sig)) if structural_signal_value(sig).is_none() => {
                    if sig.raw && !sig.raw_text_context {
                        flags.has_raw_bindings = true;
                    }
                    if path_mentions_length(&sig.value) {
                        flags.has_string_length = true;
                    }
                }
                Some(Fragment::Message(msg)) => {
                    scan_message_features(msg, &mut flags, &mut slots)?;
                }
                _ => {}
            }
        }
    }

    if slots
        .last_key_value()
        .is_some_and(|(&last, _)| last as usize != slots.len() - 1)
    {
        return Err(CodegenError::InvalidProtocol(
            "message slots must be dense and zero-based; rebuild the application".into(),
        ));
    }
    Ok((flags, slots))
}

fn build_prepared_components<'a>(
    protocol: &'a WebUIProtocol,
    flags: &mut FeatureFlags,
) -> BTreeMap<&'a str, PreparedComponent<'a>> {
    let mut map = BTreeMap::new();
    for (tag, comp) in &protocol.components {
        let comp_strategy = protocol.component_data_css_strategy(comp);
        let css_needs_escape =
            comp_strategy != CssStrategy::Link && style_text_needs_escape(&comp.css);
        if css_needs_escape {
            flags.has_style_escaping = true;
        }
        let inline_source_ineligible =
            css_needs_escape || comp.css.as_bytes().iter().any(|&b| b == b'\r' || b == 0);
        let escaped_css = if comp_strategy != CssStrategy::Link {
            escape_style_text(&comp.css)
        } else {
            String::new()
        };
        let module_data_uri = (comp_strategy == CssStrategy::Module && !comp.css.is_empty())
            .then(|| build_css_module_data_uri(&comp.css));
        let has_client_template = comp.has_webui_template();
        let is_template_host = comp.is_static_template_host();
        let is_interaction = matches!(
            ComponentWorkPolicy::try_from(comp.work_policy).ok(),
            Some(ComponentWorkPolicy::Interaction | ComponentWorkPolicy::LazyRenderInteraction)
        );
        let hydration_mode =
            StateProjectionMode::try_from(comp.hydration_mode).unwrap_or(StateProjectionMode::All);
        let navigation_mode = comp
            .navigation_mode
            .map(|m| StateProjectionMode::try_from(m).unwrap_or(StateProjectionMode::All));
        map.insert(
            tag.as_str(),
            PreparedComponent {
                uses_shadow_dom: comp.uses_shadow_dom,
                is_interaction,
                inert_ssr_only: comp.inert_ssr_only,
                style_only_inlined: !protocol.fragments.contains_key(tag),
                css_strategy: comp_strategy,
                css_href: comp.css_href.as_str(),
                escaped_css,
                css_needs_escape,
                inline_source_ineligible,
                module_data_uri,
                has_client_template,
                is_template_host,
                legacy_template: comp.template.as_str(),
                hydration_mode,
                hydration_keys: comp.hydration_keys.as_slice(),
                navigation_mode,
                navigation_keys: comp.navigation_keys.as_slice(),
            },
        );
    }
    map
}

fn build_prepared_style_chunks<'a>(
    protocol: &'a WebUIProtocol,
    flags: &mut FeatureFlags,
) -> Vec<PreparedStyleChunk<'a>> {
    protocol
        .style_chunks
        .iter()
        .map(|chunk| {
            let chunk_strategy = protocol.style_chunk_css_strategy(chunk);
            let css_needs_escape =
                chunk_strategy != CssStrategy::Link && style_text_needs_escape(&chunk.css);
            if css_needs_escape {
                flags.has_style_escaping = true;
            }
            let inline_source_ineligible =
                css_needs_escape || chunk.css.as_bytes().iter().any(|&b| b == b'\r' || b == 0);
            let escaped_css = if chunk_strategy != CssStrategy::Link {
                escape_style_text(&chunk.css)
            } else {
                String::new()
            };
            PreparedStyleChunk {
                name: chunk.name.as_str(),
                css_strategy: chunk_strategy,
                css_href: chunk.css_href.as_str(),
                escaped_css,
                css_needs_escape,
                inline_source_ineligible,
                members: chunk.component_tags.as_slice(),
            }
        })
        .collect()
}

fn build_component_asset_preloads(
    protocol: &WebUIProtocol,
    uses_link: bool,
) -> Result<(String, Vec<String>, String), CodegenError> {
    if !uses_link || protocol.component_asset_style_preloads.is_empty() {
        return Ok((String::new(), Vec::new(), String::new()));
    }

    let mut shadow: Vec<&ComponentAssetStylePreload> = Vec::new();
    let mut light: Vec<&ComponentAssetStylePreload> = Vec::new();
    for preload in &protocol.component_asset_style_preloads {
        if protocol
            .components
            .get(&preload.root)
            .is_some_and(|c| !c.uses_shadow_dom)
        {
            light.push(preload);
        } else {
            shadow.push(preload);
        }
    }

    let manifest = if shadow.is_empty() {
        String::new()
    } else {
        let mut map = serde_json::Map::with_capacity(shadow.len());
        for entry in shadow {
            map.insert(
                entry.root.clone(),
                serde_json::Value::Array(
                    entry
                        .style_hrefs
                        .iter()
                        .cloned()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
        }
        let raw = serde_json::to_string(&serde_json::Value::Object(map))
            .map_err(|e| CodegenError::Serialization(e.to_string()))?;
        escape_script_json(&raw)
    };

    let mut seen = HashSet::new();
    let mut hrefs = Vec::new();
    let mut links = String::new();
    for entry in light {
        for href in &entry.style_hrefs {
            if seen.insert(href.as_str()) {
                hrefs.push(href.clone());
                links.push_str("<link rel=\"stylesheet\" href=\"");
                push_escaped_link_href(&mut links, href);
                links.push_str("\">");
            }
        }
    }

    Ok((manifest, hrefs, links))
}

fn build_prepared_shadow_styles<'a>(
    protocol: &'a WebUIProtocol,
    components: &BTreeMap<&'a str, PreparedComponent<'a>>,
    style_resource_index: &BTreeMap<&'a str, u32>,
) -> HashMap<&'a str, (String, u32, bool)> {
    let mut prepared = HashMap::new();
    if !protocol.style_chunks.is_empty() {
        return prepared;
    }
    for (&tag, comp) in components {
        if !comp.uses_shadow_dom {
            continue;
        }
        let Some(closure) = protocol.style_closures.get(tag) else {
            continue;
        };
        let [owner] = closure.component_tags.as_slice() else {
            continue;
        };
        if !closure.style_chunks.is_empty() || owner != tag {
            continue;
        }
        let Some(&resource_index) = style_resource_index.get(tag) else {
            continue;
        };
        match comp.css_strategy {
            CssStrategy::Link if !comp.css_href.is_empty() => {
                let mut html = String::with_capacity(80 + tag.len() + comp.css_href.len());
                html.push_str("<link rel=\"stylesheet\" href=\"");
                if !protocol.asset_base.is_empty() && is_base_relative(comp.css_href) {
                    html.push_str(&html_escape(&protocol.asset_base));
                }
                html.push_str(&html_escape(comp.css_href));
                html.push_str("\" data-webui-resource=\"");
                html.push_str(&html_escape(tag));
                html.push_str("\" data-webui-strategy=\"link\">");
                prepared.insert(tag, (html, resource_index, false));
            }
            CssStrategy::Style if !comp.escaped_css.is_empty() && !comp.css_needs_escape => {
                let mut html = String::with_capacity(80 + tag.len() + comp.escaped_css.len());
                html.push_str("<style data-webui-resource=\"");
                html.push_str(&html_escape(tag));
                html.push_str("\" data-webui-strategy=\"style\">");
                html.push_str(&comp.escaped_css);
                html.push_str("</style>");
                prepared.insert(tag, (html, resource_index, !comp.inline_source_ineligible));
            }
            _ => {}
        }
    }
    prepared
}

fn collect_boundary_declarations(protocol: &WebUIProtocol) -> BTreeMap<u32, (&str, &str)> {
    let mut declarations = BTreeMap::new();
    for list in protocol.fragments.values() {
        for frag in &list.fragments {
            if let Some(Fragment::Boundary(b)) = frag.fragment.as_ref() {
                declarations.insert(
                    b.declaration_id,
                    (b.owner_fragment_id.as_str(), b.name.as_str()),
                );
            }
        }
    }
    declarations
}

/// Identify single-use, non-recursive `<if>` / `<for>` sub-fragments that can be
/// inlined directly into their enclosing JS function for maximum V8/JSC throughput.
fn compute_inline_fragments<'a>(
    protocol: &'a WebUIProtocol,
    default_entry: &str,
) -> HashSet<&'a str> {
    let mut ref_counts: HashMap<&'a str, usize> = HashMap::new();
    let mut non_inlinable: HashSet<&'a str> = HashSet::new();

    for (id, list) in &protocol.fragments {
        if id == default_entry
            || protocol.components.contains_key(id)
            || protocol.client_fragments.contains_key(id)
            || list.contains_boundary
            || fragment_list_has_routes(&list.fragments)
            || list
                .fragments
                .iter()
                .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::Outlet(_))))
        {
            non_inlinable.insert(id.as_str());
        }
        let mut route_stack: Vec<&webui_protocol::WebUiFragmentRoute> = Vec::new();
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(c)) => {
                    non_inlinable.insert(c.fragment_id.as_str());
                    *ref_counts.entry(c.fragment_id.as_str()).or_insert(0) += 1;
                }
                Some(Fragment::ForLoop(f)) => {
                    *ref_counts.entry(f.fragment_id.as_str()).or_insert(0) += 1;
                    // Virtual loops render via helper callback; keep as standalone function.
                    if f.virtual_config.is_some() {
                        non_inlinable.insert(f.fragment_id.as_str());
                    }
                    // Self-referencing loop cannot be inlined.
                    if f.fragment_id == *id {
                        non_inlinable.insert(f.fragment_id.as_str());
                    }
                }
                Some(Fragment::IfCond(i)) => {
                    *ref_counts.entry(i.fragment_id.as_str()).or_insert(0) += 1;
                    if i.fragment_id == *id {
                        non_inlinable.insert(i.fragment_id.as_str());
                    }
                }
                Some(Fragment::Attribute(a)) if !a.template.is_empty() => {
                    non_inlinable.insert(a.template.as_str());
                    *ref_counts.entry(a.template.as_str()).or_insert(0) += 1;
                }
                Some(Fragment::Boundary(b)) if !b.fallback_fragment_id.is_empty() => {
                    non_inlinable.insert(b.fallback_fragment_id.as_str());
                    *ref_counts
                        .entry(b.fallback_fragment_id.as_str())
                        .or_insert(0) += 1;
                }
                Some(Fragment::Route(r)) => {
                    route_stack.push(r);
                }
                _ => {}
            }
        }
        while let Some(r) = route_stack.pop() {
            if !r.fragment_id.is_empty() {
                non_inlinable.insert(r.fragment_id.as_str());
            }
            if !r.content_fragment_id.is_empty() {
                non_inlinable.insert(r.content_fragment_id.as_str());
            }
            for child in &r.children {
                route_stack.push(child);
            }
        }
    }

    // Also exclude any fragment participating in a multi-hop cycle (e.g. mutual
    // recursive `<for>`), detected iteratively.
    let mut candidates: HashSet<&'a str> = ref_counts
        .into_iter()
        .filter(|&(id, count)| {
            count == 1 && !non_inlinable.contains(id) && protocol.fragments.contains_key(id)
        })
        .map(|(id, _)| id)
        .collect();

    let mut cyclic = Vec::new();
    for &start in &candidates {
        if reaches_self(protocol, start) {
            cyclic.push(start);
        }
    }
    for id in cyclic {
        candidates.remove(id);
    }

    candidates
}

fn reaches_self(protocol: &WebUIProtocol, start: &str) -> bool {
    let mut visited = HashSet::new();
    let mut stack = vec![start];
    while let Some(curr) = stack.pop() {
        let Some(list) = protocol.fragments.get(curr) else {
            continue;
        };
        for frag in &list.fragments {
            let next = match frag.fragment.as_ref() {
                Some(Fragment::ForLoop(f)) => Some(f.fragment_id.as_str()),
                Some(Fragment::IfCond(i)) => Some(i.fragment_id.as_str()),
                Some(Fragment::Component(c)) => Some(c.fragment_id.as_str()),
                _ => None,
            };
            let Some(target) = next else { continue };
            if target == start {
                return true;
            }
            if visited.insert(target) {
                stack.push(target);
            }
        }
    }
    false
}

/// Identify `<for>` loops and fragments that flush buffered chunks into `ctx.bw`
/// during byte-oriented rendering (`renderToBytes` and `streamResponse`) to avoid
/// flattening huge V8 ConsStrings or promoting ASCII sections to TwoByte.
fn compute_bw_flushing<'a>(
    protocol: &'a WebUIProtocol,
    default_entry: &str,
) -> (HashSet<&'a str>, HashSet<&'a str>) {
    let mut flush_loops: HashSet<&'a str> = HashSet::new();
    let mut flushing: HashSet<&'a str> = HashSet::new();

    // First pass: mark loops whose body contains a component call (or nested loop)
    // or that belong to a non-component entry fragment, plus fragments with routes/outlets/body_end.
    for (id, list) in &protocol.fragments {
        let is_entry_like = id == default_entry || !protocol.components.contains_key(id);
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Route(_)) | Some(Fragment::Outlet(_)) => {
                    flushing.insert(id.as_str());
                }
                Some(Fragment::Signal(sig))
                    if matches!(structural_signal_value(sig), Some("head_end" | "body_end")) =>
                {
                    flushing.insert(id.as_str());
                }
                Some(Fragment::ForLoop(fl))
                    if is_entry_like
                        || fragment_subtree_has_component(protocol, &fl.fragment_id) =>
                {
                    flush_loops.insert(fl.fragment_id.as_str());
                    flushing.insert(id.as_str());
                }
                _ => {}
            }
        }
    }

    // Iterative fixed-point propagation: any fragment calling a flushing target is also flushing.
    let mut changed = true;
    while changed {
        changed = false;
        for (id, list) in &protocol.fragments {
            if flushing.contains(id.as_str()) {
                continue;
            }
            let calls_flushing = list
                .fragments
                .iter()
                .any(|frag| match frag.fragment.as_ref() {
                    Some(Fragment::Component(c)) => flushing.contains(c.fragment_id.as_str()),
                    Some(Fragment::IfCond(ic)) => flushing.contains(ic.fragment_id.as_str()),
                    Some(Fragment::ForLoop(fl)) => flushing.contains(fl.fragment_id.as_str()),
                    _ => false,
                });
            if calls_flushing {
                flushing.insert(id.as_str());
                changed = true;
            }
        }
    }

    (flush_loops, flushing)
}

fn fragment_subtree_has_component(protocol: &WebUIProtocol, start: &str) -> bool {
    let mut visited = HashSet::new();
    let mut stack = vec![start];
    while let Some(curr) = stack.pop() {
        if !visited.insert(curr) {
            continue;
        }
        let Some(list) = protocol.fragments.get(curr) else {
            continue;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(_)) => return true,
                Some(Fragment::IfCond(ic)) => stack.push(ic.fragment_id.as_str()),
                Some(Fragment::ForLoop(fl)) => stack.push(fl.fragment_id.as_str()),
                _ => {}
            }
        }
    }
    false
}

/// Components whose fragment list is completely empty and that have no Shadow CSS
/// tree or CSS Module side effects can have their callsite elided completely.
fn compute_empty_components<'a>(
    protocol: &'a WebUIProtocol,
    components: &BTreeMap<&'a str, PreparedComponent<'a>>,
) -> HashSet<&'a str> {
    let has_closures = !protocol.style_closures.is_empty();
    let mut empty = HashSet::new();
    for (&tag, comp) in components {
        if has_closures && comp.uses_shadow_dom {
            continue;
        }
        if comp.css_strategy == CssStrategy::Module {
            continue;
        }
        if protocol
            .fragments
            .get(tag)
            .is_some_and(|list| list.fragments.is_empty())
        {
            empty.insert(tag);
        }
    }
    empty
}

/// Identify fragments that are ONLY referenced as `Attribute.template` targets
/// (and never as entry, component, `<if>`, `<for>`, or `<route>` targets).
fn collect_template_attr_only_fragments<'a>(
    protocol: &'a WebUIProtocol,
    default_entry: &str,
) -> HashSet<&'a str> {
    let mut attr_targets: HashSet<&'a str> = HashSet::new();
    let mut other_targets: HashSet<&'a str> = HashSet::new();

    for (id, list) in &protocol.fragments {
        if protocol.components.contains_key(id) || protocol.client_fragments.contains_key(id) {
            other_targets.insert(id.as_str());
        }
        let mut route_stack: Vec<&webui_protocol::WebUiFragmentRoute> = Vec::new();
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Attribute(a)) if !a.template.is_empty() => {
                    attr_targets.insert(a.template.as_str());
                }
                Some(Fragment::Component(c)) => {
                    other_targets.insert(c.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(f)) => {
                    other_targets.insert(f.fragment_id.as_str());
                }
                Some(Fragment::IfCond(ic)) => {
                    other_targets.insert(ic.fragment_id.as_str());
                }
                Some(Fragment::Boundary(b)) if !b.fallback_fragment_id.is_empty() => {
                    other_targets.insert(b.fallback_fragment_id.as_str());
                }
                Some(Fragment::Route(r)) => route_stack.push(r),
                _ => {}
            }
        }
        while let Some(r) = route_stack.pop() {
            if !r.fragment_id.is_empty() {
                other_targets.insert(r.fragment_id.as_str());
            }
            if !r.content_fragment_id.is_empty() {
                other_targets.insert(r.content_fragment_id.as_str());
            }
            for child in &r.children {
                route_stack.push(child);
            }
        }
    }

    attr_targets
        .into_iter()
        .filter(|&id| id != default_entry && !other_targets.contains(id))
        .collect()
}

/// Collect `<fallback>` fragment trees so they render as transient plain HTML
/// without hydration markers (`<!--wc-->`, `<!--wr-->`, `<!--wi-->`, `<!--wN-->`),
/// matching `ContinuationVm::defer_pending` (`context.plugin.take()`).
fn collect_plain_ssr_fragments(protocol: &WebUIProtocol) -> HashSet<&str> {
    let mut set: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = Vec::new();
    for list in protocol.fragments.values() {
        for frag in &list.fragments {
            if let Some(Fragment::Boundary(b)) = frag.fragment.as_ref() {
                if !b.fallback_fragment_id.is_empty() && set.insert(b.fallback_fragment_id.as_str())
                {
                    stack.push(b.fallback_fragment_id.as_str());
                }
            }
        }
    }
    while let Some(curr) = stack.pop() {
        let Some(list) = protocol.fragments.get(curr) else {
            continue;
        };
        for frag in &list.fragments {
            let child = match frag.fragment.as_ref() {
                Some(Fragment::IfCond(ic)) => Some(ic.fragment_id.as_str()),
                Some(Fragment::ForLoop(fl)) => Some(fl.fragment_id.as_str()),
                _ => None,
            };
            if let Some(id) = child {
                if set.insert(id) {
                    stack.push(id);
                }
            }
        }
    }
    set
}

fn add_read_root_path<'a>(roots: &mut BTreeMap<&'a str, ()>, path: &'a str) {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "true" || trimmed == "false" {
        return;
    }
    if let Some(first) = trimmed.split('.').next() {
        if !first.is_empty() {
            roots.insert(first, ());
        }
    }
}

fn collect_cond_read_roots<'a>(cond: &'a ConditionExpr, roots: &mut BTreeMap<&'a str, ()>) {
    let mut stack = vec![cond];
    while let Some(node) = stack.pop() {
        match node.expr.as_ref() {
            Some(condition_expr::Expr::Identifier(id)) => add_read_root_path(roots, &id.value),
            Some(condition_expr::Expr::Predicate(pred)) => {
                add_read_root_path(roots, &pred.left);
                if let webui_protocol::PredicateOperand::Path(p) =
                    webui_protocol::PredicateOperand::classify(&pred.right)
                {
                    add_read_root_path(roots, p);
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                if let Some(inner) = n.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Some(condition_expr::Expr::Compound(c)) => {
                if let Some(r) = c.right.as_deref() {
                    stack.push(r);
                }
                if let Some(l) = c.left.as_deref() {
                    stack.push(l);
                }
            }
            None => {}
        }
    }
}

fn collect_fragment_list_roots<'a>(
    fragments: &'a [WebUIFragment],
    roots: &mut BTreeMap<&'a str, ()>,
) {
    for frag in fragments {
        match frag.fragment.as_ref() {
            Some(Fragment::Signal(sig)) if structural_signal_value(sig).is_none() => {
                add_read_root_path(roots, &sig.value);
            }
            Some(Fragment::Message(msg)) => {
                for path in msg.paths() {
                    add_read_root_path(roots, path);
                }
            }
            Some(Fragment::Attribute(attr)) => {
                if let Some(cond) = attr.condition_tree.as_ref() {
                    collect_cond_read_roots(cond, roots);
                }
                if !attr.raw_value && attr.template.is_empty() && !attr.value.is_empty() {
                    add_read_root_path(roots, &attr.value);
                }
            }
            Some(Fragment::IfCond(ic)) => {
                if let Some(cond) = ic.condition.as_ref() {
                    collect_cond_read_roots(cond, roots);
                }
            }
            Some(Fragment::ForLoop(fl)) => {
                add_read_root_path(roots, &fl.collection);
                if let Some(vc) = fl.virtual_config.as_deref() {
                    if !vc.columns_path.is_empty() {
                        add_read_root_path(roots, &vc.columns_path);
                    }
                    if !vc.count_path.is_empty() {
                        add_read_root_path(roots, &vc.count_path);
                    }
                    if !vc.start_path.is_empty() {
                        add_read_root_path(roots, &vc.start_path);
                    }
                    if let Some(sc) = vc.sticky_condition.as_ref() {
                        collect_cond_read_roots(sc, roots);
                    }
                }
            }
            Some(Fragment::Boundary(b)) => {
                if let Some(raw_key) = b.key.as_deref() {
                    let trimmed = raw_key
                        .trim()
                        .strip_prefix("{{")
                        .and_then(|s| s.strip_suffix("}}"))
                        .unwrap_or(raw_key)
                        .trim();
                    add_read_root_path(roots, trimmed);
                }
            }
            _ => {}
        }
    }
}

/// Collect per-fragment top-level state root keys (including any local `<if>`,
/// `<for>`, attribute-template, and `<boundary>` fallback sub-fragments).
fn collect_fragment_read_roots<'a>(protocol: &'a WebUIProtocol) -> HashMap<&'a str, Vec<&'a str>> {
    let mut result = HashMap::with_capacity(protocol.fragments.len());
    for id in protocol.fragments.keys() {
        let mut roots: BTreeMap<&'a str, ()> = BTreeMap::new();
        let mut visited: HashSet<&'a str> = HashSet::new();
        let mut stack: Vec<&'a str> = vec![id.as_str()];
        while let Some(curr) = stack.pop() {
            if !visited.insert(curr) {
                continue;
            }
            let Some(cur_list) = protocol.fragments.get(curr) else {
                continue;
            };
            collect_fragment_list_roots(&cur_list.fragments, &mut roots);
            for frag in &cur_list.fragments {
                match frag.fragment.as_ref() {
                    Some(Fragment::IfCond(ic)) => stack.push(ic.fragment_id.as_str()),
                    Some(Fragment::ForLoop(fl)) => stack.push(fl.fragment_id.as_str()),
                    Some(Fragment::Attribute(a)) if !a.template.is_empty() => {
                        stack.push(a.template.as_str());
                    }
                    Some(Fragment::Boundary(b)) if !b.fallback_fragment_id.is_empty() => {
                        stack.push(b.fallback_fragment_id.as_str());
                    }
                    _ => {}
                }
            }
        }
        if let Some(plan) = protocol.hydration_reads.get(id) {
            for r in &plan.roots {
                roots.insert(r.key.as_str(), ());
            }
        }
        if !roots.is_empty() {
            result.insert(id.as_str(), roots.into_keys().collect());
        }
    }
    result
}

/// Collect every top-level state key that server-side template evaluation or
/// narrow `hydration_reads` shaping can inspect during a streaming session.
#[cfg(test)]
fn collect_server_read_roots<'a>(protocol: &'a WebUIProtocol) -> BTreeMap<&'a str, ()> {
    let mut roots: BTreeMap<&'a str, ()> = BTreeMap::new();
    roots.insert("$webui", ());
    for plan in protocol.hydration_reads.values() {
        for r in &plan.roots {
            roots.insert(r.key.as_str(), ());
        }
    }
    for list in protocol.fragments.values() {
        collect_fragment_list_roots(&list.fragments, &mut roots);
    }
    roots
}

/// Check whether a fragment list contains any `Route` fragment.
#[must_use]
pub(crate) fn fragment_list_has_routes(fragments: &[WebUIFragment]) -> bool {
    fragments
        .iter()
        .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::Route(_))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{FragmentList, WebUIFragment, WebUIFragmentSignal};

    #[test]
    fn collect_server_read_roots_keeps_dotted_boolean_named_keys_and_skips_bare_literals() {
        let protocol = WebUIProtocol {
            fragments: HashMap::from([(
                "index.html".to_string(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![
                        WebUIFragment {
                            fragment: Some(Fragment::Signal(WebUIFragmentSignal {
                                value: "true.label".to_string(),
                                ..Default::default()
                            })),
                        },
                        WebUIFragment {
                            fragment: Some(Fragment::Signal(WebUIFragmentSignal {
                                value: "false".to_string(),
                                ..Default::default()
                            })),
                        },
                    ],
                },
            )]),
            ..Default::default()
        };

        let roots = collect_server_read_roots(&protocol);
        assert!(roots.contains_key("true"));
        assert!(!roots.contains_key("false"));
    }
}
