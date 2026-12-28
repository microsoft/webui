// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time browser runtime feature bitmask derivation (`__WEBUI_FEATURES__`).
//!
//! Derives a conservative 7-bit template-engine bitmask from a compiled
//! [`WebUIProtocol`] so bundlers (Rolldown in `webui app build`, or
//! Vite/Rollup/esbuild via `createRuntimeDefines()`) can dead-code-eliminate
//! unused `<for>` repeat reconciliation, `{{{...}}}` raw HTML range patching,
//! client template cloning (`$wire`), streaming hooks, `<if>` condition
//! evaluation, pre-hydration form preservation, and SSR hydration adoption
//! (`$hydrate`, `element/markers.ts`, `template-layout.ts`) inside
//! `TemplateElement`.
//!
//! CSS strategies (`linkStyles`, `lightLinkStyles`, `inlineStyles`,
//! `moduleStyles`), dormant static hosts (`staticHosts`), and render completion
//! (`renderCompletion`) are pure-ESM opt-in options on `startRuntime(...)` and
//! require no bundler defines to tree-shake.
//!
//! Bit positions MUST stay synchronized with
//! `packages/webui-framework/src/features.ts` and `packages/webui/src/runtime-defines.ts`.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use webui_parser::plugin::ComponentTemplateArtifact;
use webui_protocol::{
    web_ui_fragment::Fragment, ComponentWorkPolicy, WebUIFragmentRoute, WebUIProtocol,
};

/// `<for>` repeat hydration, updates, and keyed/positional reconciliation (`element/diff.ts`).
pub const FEATURE_FOR: u32 = 1 << 0;
/// `{{{...}}}` raw HTML `Range` hydration and patching.
pub const FEATURE_RAW_HTML: u32 = 1 << 1;
/// Client-side template cloning and wiring (`$wire`, `createStagingRoot`, `template-content.ts`).
pub const FEATURE_CLIENT_MOUNT: u32 = 1 << 2;
/// Progressive streaming deferral and boundary activation hooks (`streaming-mode.ts`).
pub const FEATURE_STREAMING: u32 = 1 << 3;
/// `<if>` conditional blocks and compiled condition evaluation (`template-conditions.ts`).
pub const FEATURE_CONDITIONS: u32 = 1 << 4;
/// Build-time flagged pre-hydration form edit and caret selection preservation.
pub const FEATURE_FORMS: u32 = 1 << 5;
/// SSR markup hydration and marker-based DOM adoption (`$hydrate`, `element/markers.ts`, `template-layout.ts`).
pub const FEATURE_HYDRATE: u32 = 1 << 6;
/// `<if lazy>` on-demand dynamic region loading hooks (`lazySlots`, `loadAotLazyBlock`).
pub const FEATURE_LAZY: u32 = 1 << 7;
/// `w-hydrate` / `w-render` deferred hydration work-policy hooks (`lazy-hydration-contract.ts`).
pub const FEATURE_WORK_POLICY: u32 = 1 << 8;

/// Bitmask enabling every built-in template-engine feature.
pub const FEATURE_ALL: u32 = FEATURE_FOR
    | FEATURE_RAW_HTML
    | FEATURE_CLIENT_MOUNT
    | FEATURE_STREAMING
    | FEATURE_CONDITIONS
    | FEATURE_FORMS
    | FEATURE_HYDRATE
    | FEATURE_LAZY
    | FEATURE_WORK_POLICY;

const MAX_SCAN_FILES: usize = 2_048;
const MAX_SCAN_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Default)]
struct ProtocolScan {
    has_for: bool,
    has_virtual: bool,
    has_raw_html: bool,
    has_conditions: bool,
    has_streaming: bool,
    has_routes: bool,
    has_work_policy_markup: bool,
}

/// Derive the compile-time `__WEBUI_FEATURES__` bitmask from a compiled protocol.
#[must_use]
pub fn derive_runtime_features(
    protocol: &WebUIProtocol,
    components: &[ComponentTemplateArtifact],
    has_component_assets: bool,
) -> u32 {
    derive_runtime_features_for_entry(protocol, None, components, has_component_assets)
}

/// Derive the compile-time `__WEBUI_FEATURES__` bitmask for a specific SSR entry
/// fragment.
///
/// Fails closed (keeps [`FEATURE_HYDRATE`] enabled) whenever SSR hydration is
/// possible — omitting [`FEATURE_HYDRATE`] only when `protocol` proves the SSR
/// entry document renders zero components, routes, or streaming boundaries.
#[must_use]
pub fn derive_runtime_features_for_entry(
    protocol: &WebUIProtocol,
    entry: Option<&str>,
    components: &[ComponentTemplateArtifact],
    has_component_assets: bool,
) -> u32 {
    let mut jsons = Vec::with_capacity(components.len());
    for component in components {
        if !component.template_json.is_empty() {
            jsons.push(component.template_json.as_str());
        }
        for fragment in &component.lazy_templates {
            if !fragment.template_json.is_empty() {
                jsons.push(fragment.template_json.as_str());
            }
        }
    }
    let has_lazy_artifact = components.iter().any(|c| !c.lazy_templates.is_empty());
    derive_runtime_features_inner(
        protocol,
        entry,
        &jsons,
        has_lazy_artifact,
        has_component_assets,
    )
}

pub(crate) fn derive_runtime_features_from_template_jsons(
    protocol: &WebUIProtocol,
    entry: Option<&str>,
    template_jsons: &std::collections::HashMap<String, String>,
    has_component_assets: bool,
) -> u32 {
    let jsons: Vec<&str> = template_jsons.values().map(String::as_str).collect();
    derive_runtime_features_inner(protocol, entry, &jsons, false, has_component_assets)
}

fn derive_runtime_features_inner(
    protocol: &WebUIProtocol,
    entry: Option<&str>,
    template_jsons: &[&str],
    has_lazy_artifact: bool,
    has_component_assets: bool,
) -> u32 {
    let scan = scan_protocol(protocol);
    let has_lazy = !protocol.client_fragments.is_empty() || has_lazy_artifact;
    let has_work_policy = scan.has_work_policy_markup
        || !protocol.component_render_css.is_empty()
        || protocol
            .components
            .values()
            .any(|c| c.work_policy() != ComponentWorkPolicy::Eager)
        || template_jsons.iter().any(|json| json.contains(r#""wp":"#));
    let has_assets = has_component_assets || !protocol.component_asset_style_preloads.is_empty();
    let has_preserved_client_template = protocol
        .components
        .values()
        .any(|c| c.has_client_template && !c.ssr_only_html);
    let has_forms = template_jsons.iter().any(|json| json.contains(r#""fc":1"#));
    let needs_client_mount = scan.has_for
        || scan.has_conditions
        || scan.has_routes
        || scan.has_virtual
        || has_lazy
        || has_assets
        || has_preserved_client_template;
    let needs_hydrate = scan.has_streaming
        || scan.has_routes
        || has_work_policy
        || protocol_may_hydrate_ssr(protocol, entry, template_jsons, has_assets);

    let mut mask = 0_u32;
    if scan.has_for {
        mask |= FEATURE_FOR;
    }
    if scan.has_raw_html {
        mask |= FEATURE_RAW_HTML;
    }
    if needs_client_mount {
        mask |= FEATURE_CLIENT_MOUNT;
    }
    if scan.has_streaming {
        mask |= FEATURE_STREAMING;
    }
    if scan.has_conditions {
        mask |= FEATURE_CONDITIONS;
    }
    if has_forms {
        mask |= FEATURE_FORMS;
    }
    if needs_hydrate {
        mask |= FEATURE_HYDRATE;
    }
    if has_lazy {
        mask |= FEATURE_LAZY;
    }
    if has_work_policy {
        mask |= FEATURE_WORK_POLICY;
    }
    mask
}

/// Return `true` when `html` contains an opening tag for a hyphenated custom
/// element (`<` followed by an ASCII letter and `-` before any ASCII whitespace
/// or `>`, `/`, `=`, `<` delimiter), deterministically without regex.
fn raw_html_may_contain_custom_element(html: &str) -> bool {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1].is_ascii_alphabetic() {
            let mut j = i + 2;
            while j < bytes.len() {
                let b = bytes[j];
                if b == b'-' {
                    return true;
                }
                if b.is_ascii_whitespace() || b == b'>' || b == b'/' || b == b'=' || b == b'<' {
                    break;
                }
                j += 1;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    false
}

/// Conservatively return `true` unless `protocol` proves the SSR entry renders
/// zero custom elements, routes, or streaming boundaries.
fn protocol_may_hydrate_ssr(
    protocol: &WebUIProtocol,
    entry: Option<&str>,
    template_jsons: &[&str],
    has_assets: bool,
) -> bool {
    if protocol.fragments.is_empty() || protocol.components.is_empty() {
        return true;
    }
    if protocol.components.values().any(|c| c.ssr_only_html)
        || template_jsons
            .iter()
            .any(|json| json.contains(r#""clonable":true"#))
    {
        return true;
    }
    // Non-asset builds with registered components always retain FEATURE_HYDRATE.
    if !has_assets {
        return true;
    }

    let mut stack: Vec<&str> = match entry {
        Some(entry_id) => {
            if !protocol.fragments.contains_key(entry_id) {
                return true;
            }
            vec![entry_id]
        }
        None => {
            let roots: Vec<&str> = protocol
                .fragments
                .keys()
                .map(String::as_str)
                .filter(|key| !protocol.components.contains_key(*key) && !key.contains("::"))
                .collect();
            if roots.is_empty() {
                return true;
            }
            roots
        }
    };

    let mut visited: HashSet<&str> = HashSet::with_capacity(stack.len());
    while let Some(fragment_id) = stack.pop() {
        if !visited.insert(fragment_id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(fragment_id) else {
            return true;
        };
        if list.contains_boundary {
            return true;
        }
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(
                    Fragment::Component(_)
                    | Fragment::Route(_)
                    | Fragment::Boundary(_)
                    | Fragment::Outlet(_)
                    | Fragment::Plugin(_),
                ) => {
                    return true;
                }
                Some(Fragment::Signal(sig)) if sig.raw && !sig.value.starts_with("}}}webui:") => {
                    return true;
                }
                Some(Fragment::Raw(raw)) if raw_html_may_contain_custom_element(&raw.value) => {
                    return true;
                }
                Some(Fragment::IfCond(cond)) => {
                    stack.push(cond.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(fl)) => {
                    stack.push(fl.fragment_id.as_str());
                }
                _ => {}
            }
        }
    }

    // Component-asset build whose compiled entry graph renders no custom
    // elements, routes, streaming boundaries, or raw custom-element markup.
    false
}

/// Conservatively report whether authored browser scripts under `source_dir`
/// may instantiate custom elements imperatively (`createElement` /
/// `defineComponentAsset`), so callers like `webui app build` can preserve
/// client template HTML (`keep_client_templates = true`) before compilation.
#[must_use]
pub fn source_may_create_client_elements(source_dir: &Path) -> bool {
    scan_source_scripts(source_dir, false).is_none_or(|summary| summary.has_client_create)
}

/// Narrow a protocol-derived bitmask using bounded static inspection of authored
/// browser scripts in `source_dir` (for example `web/` in `webui app build`).
///
/// Conservatively enables [`FEATURE_CLIENT_MOUNT`], [`FEATURE_STREAMING`],
/// [`FEATURE_FORMS`], and [`FEATURE_HYDRATE`] on I/O errors, oversized projects,
/// or uninspectable imports, and enables feature bits for imperative
/// `createElement` / `defineComponentAsset` calls, router, streaming, hydration,
/// form, or lazy/virtual imports.
#[must_use]
pub fn refine_runtime_features_for_source(
    _protocol: &WebUIProtocol,
    features: u32,
    source_dir: &Path,
) -> u32 {
    const FALLBACK_BITS: u32 = FEATURE_CLIENT_MOUNT
        | FEATURE_STREAMING
        | FEATURE_FORMS
        | FEATURE_HYDRATE
        | FEATURE_LAZY
        | FEATURE_WORK_POLICY;
    let mut mask = features;
    let Some(summary) = scan_source_scripts(source_dir, true) else {
        return mask | FALLBACK_BITS;
    };

    if summary.has_uninspectable_imports {
        mask |= FALLBACK_BITS;
    }
    if summary.has_streaming_import {
        mask |= FEATURE_STREAMING | FEATURE_HYDRATE;
    }
    if summary.has_hydration_import {
        mask |= FEATURE_HYDRATE;
    }
    if summary.has_work_policy_import {
        mask |= FEATURE_HYDRATE | FEATURE_WORK_POLICY;
    }
    if summary.has_form_import {
        mask |= FEATURE_FORMS;
    }
    if summary.has_lazy_region_import {
        mask |= FEATURE_CLIENT_MOUNT | FEATURE_CONDITIONS | FEATURE_LAZY;
    }
    if summary.has_router_import || summary.has_client_create || summary.has_lazy_or_virtual_import
    {
        mask |= FEATURE_CLIENT_MOUNT;
    }
    mask
}

/// Convert a derived feature bitmask into a production Rolldown/esbuild define map.
///
/// Always inserts `"__WEBUI_DEV__": "false"`, which overrides
/// `ClientBuildOptions.development` because bundlers only default `__WEBUI_DEV__`
/// when absent. Use [`runtime_defines_with_mode`] for development builds.
#[must_use]
pub fn runtime_defines(features: u32) -> BTreeMap<String, String> {
    runtime_defines_with_mode(features, false)
}

/// Convert a derived feature bitmask and development flag into a bundler define map.
#[must_use]
pub fn runtime_defines_with_mode(features: u32, development: bool) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("__WEBUI_DEV__".to_string(), development.to_string()),
        ("__WEBUI_FEATURES__".to_string(), features.to_string()),
    ])
}

pub(crate) fn is_inert_static_scriptless_json(json: &str) -> bool {
    json.contains(r#""th":1"#)
        && !json.contains(r#""tx":"#)
        && !json.contains(r#""a":"#)
        && !json.contains(r#""c":"#)
        && !json.contains(r#""r":"#)
        && !json.contains(r#""eg":"#)
        && !json.contains(r#""re":"#)
        && !json.contains(r#""rf":"#)
        && !json.contains(r#""b":"#)
        && !json.contains(r#""lp":"#)
        && !json.contains(r#""wp":"#)
        && !json.contains(r#""tr":"#)
        && !json.contains(r#""dp":"#)
}

fn scan_protocol(protocol: &WebUIProtocol) -> ProtocolScan {
    let mut scan = ProtocolScan::default();
    for list in protocol.fragments.values() {
        if list.contains_boundary {
            scan.has_streaming = true;
        }
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::ForLoop(fl)) => {
                    scan.has_for = true;
                    if fl.virtual_config.is_some() {
                        scan.has_virtual = true;
                    }
                }
                Some(Fragment::Signal(sig))
                    if sig.raw && !sig.raw_text_context && !sig.value.starts_with("}}}webui:") =>
                {
                    scan.has_raw_html = true;
                }
                Some(Fragment::IfCond(_)) => {
                    scan.has_conditions = true;
                }
                Some(Fragment::Attribute(attr)) if attr.condition_tree.is_some() => {
                    scan.has_conditions = true;
                }
                Some(Fragment::Boundary(_)) => {
                    scan.has_streaming = true;
                }
                Some(Fragment::Raw(raw))
                    if !scan.has_work_policy_markup
                        && (raw.value.contains("w-hydrate") || raw.value.contains("w-render")) =>
                {
                    scan.has_work_policy_markup = true;
                }
                Some(Fragment::Route(route)) => {
                    scan.has_routes = true;
                    scan_route_tree(route, &mut scan);
                }
                _ => {}
            }
        }
    }
    scan
}

fn scan_route_tree(root: &WebUIFragmentRoute, scan: &mut ProtocolScan) {
    let mut stack = vec![root];
    while let Some(route) = stack.pop() {
        scan.has_routes = true;
        for child in &route.children {
            stack.push(child);
        }
    }
}

#[derive(Default)]
struct SourceScanSummary {
    has_client_create: bool,
    has_streaming_import: bool,
    has_hydration_import: bool,
    has_work_policy_import: bool,
    has_router_import: bool,
    has_lazy_or_virtual_import: bool,
    has_lazy_region_import: bool,
    has_form_import: bool,
    has_uninspectable_imports: bool,
}

fn scan_source_scripts(root: &Path, parse_imports: bool) -> Option<SourceScanSummary> {
    let mut summary = SourceScanSummary::default();
    let mut dirs = vec![root.to_path_buf()];
    let mut scanned_files = 0_usize;
    let mut scanner = parse_imports.then(webui_projection::StaticImportScanner::new);

    while let Some(dir) = dirs.pop() {
        let entries = fs::read_dir(&dir).ok()?;
        for entry in entries {
            let entry = entry.ok()?;
            let path = entry.path();
            let file_type = entry.file_type().ok()?;
            if file_type.is_symlink() {
                return None;
            }
            if file_type.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.') && name != "node_modules" && name != "dist" {
                    dirs.push(path);
                }
                continue;
            }
            if !file_type.is_file() || !is_script_path(&path) {
                continue;
            }
            scanned_files += 1;
            if scanned_files > MAX_SCAN_FILES {
                return None;
            }
            let metadata = fs::metadata(&path).ok()?;
            if metadata.len() > MAX_SCAN_FILE_BYTES {
                return None;
            }
            let text = fs::read_to_string(&path).ok()?;
            inspect_script_text(root, scanner.as_mut(), &path, &text, &mut summary);
        }
    }

    Some(summary)
}

fn is_script_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "mts" | "cjs" | "cts")
    )
}

fn relative_specifier_is_unscanned(root: &Path, owner_dir: Option<&Path>, specifier: &str) -> bool {
    let Some(rel_dir) = owner_dir.and_then(|dir| dir.strip_prefix(root).ok()) else {
        return true;
    };
    let mut parts: Vec<std::borrow::Cow<'_, str>> = rel_dir
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    for segment in specifier.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return true;
                }
            }
            seg => parts.push(std::borrow::Cow::Borrowed(seg)),
        }
    }
    parts
        .iter()
        .any(|seg| seg.starts_with('.') || seg == "node_modules" || seg == "dist")
}

fn apply_source_specifier(specifier: &str, summary: &mut SourceScanSummary) {
    if specifier.starts_with("@microsoft/webui-framework/streaming") {
        summary.has_streaming_import = true;
    }
    if specifier.starts_with("@microsoft/webui-framework/hydration")
        || specifier.starts_with("@microsoft/webui-framework/island-delegation")
    {
        summary.has_hydration_import = true;
    }
    if specifier.starts_with("@microsoft/webui-framework/lazy-hydration")
        || specifier.starts_with("@microsoft/webui-framework/interaction-hydration")
    {
        summary.has_hydration_import = true;
        summary.has_work_policy_import = true;
    }
    if specifier == "@microsoft/webui-delivery"
        || specifier.starts_with("@microsoft/webui-delivery/")
    {
        summary.has_router_import = true;
    }
    if specifier.starts_with("@microsoft/webui-framework/lazy") {
        summary.has_lazy_or_virtual_import = true;
        if !specifier.starts_with("@microsoft/webui-framework/lazy-hydration") {
            summary.has_lazy_region_import = true;
        }
    }
    if specifier.starts_with("@microsoft/webui-framework/virtual")
        || specifier.starts_with("@microsoft/webui-framework/aot-virtual")
    {
        summary.has_lazy_or_virtual_import = true;
    }
    if specifier.starts_with("@microsoft/webui-framework/form")
        || specifier.starts_with("@microsoft/webui-framework/aot-form")
    {
        summary.has_form_import = true;
    }
}

fn has_escaped_identifier(text: &str) -> bool {
    if !text.contains("\\u") {
        return false;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => return true,
            b'\'' | b'"' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = bytes[i + 2..]
                    .windows(2)
                    .position(|w| w == b"*/")
                    .map_or(bytes.len(), |pos| i + 2 + pos + 2);
            }
            b'\\' if bytes.get(i + 1) == Some(&b'u') => return true,
            _ => i += 1,
        }
    }
    false
}

fn inspect_script_text(
    root: &Path,
    scanner: Option<&mut webui_projection::StaticImportScanner>,
    path: &Path,
    text: &str,
    summary: &mut SourceScanSummary,
) {
    if text.contains("createElement") || text.contains("defineComponentAsset") {
        summary.has_client_create = true;
    }
    if text.contains("lazy.webui")
        || text.contains("aot/lazy")
        || text.contains("loadLazyAotRegion")
    {
        summary.has_lazy_or_virtual_import = true;
        summary.has_lazy_region_import = true;
    }
    if text.contains("w-hydrate") || text.contains("w-render") {
        summary.has_work_policy_import = true;
    }
    let Some(scanner) = scanner else {
        return;
    };
    if has_escaped_identifier(text) {
        summary.has_uninspectable_imports = true;
    }
    let mut defined_tags = Vec::new();
    match scanner.scan_ownership(path, text, &mut defined_tags) {
        Some(specifiers) => {
            let owner_dir = path.parent();
            for specifier in &specifiers {
                if specifier.starts_with('.') {
                    if relative_specifier_is_unscanned(root, owner_dir, specifier) {
                        summary.has_uninspectable_imports = true;
                    }
                } else if specifier.starts_with('/') || Path::new(specifier).is_absolute() {
                    summary.has_uninspectable_imports = true;
                } else {
                    apply_source_specifier(specifier, summary);
                }
            }
        }
        None => {
            summary.has_uninspectable_imports = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{
        ComponentData, FragmentList, WebUIFragment, WebUIFragmentFor, WebUIFragmentIf,
        WebUIFragmentSignal,
    };

    #[test]
    fn simple_ssr_only_island_has_hydrate_bit_only() {
        let protocol = WebUIProtocol::default();
        let components = vec![ComponentTemplateArtifact {
            tag_name: "my-counter".into(),
            template: String::new(),
            template_json: r#"{"v":8,"h":"<button></button>"}"#.into(),
            hydration: webui_parser::plugin::StateSurface::None,
            navigation: webui_parser::plugin::StateSurface::None,
            template_roots: Vec::new(),
            hydration_reads: None,
            reactive_read_triggers: None,
            is_scripted: true,
            uses_shadow_dom: false,
            lazy_templates: Vec::new(),
        }];
        let features = derive_runtime_features(&protocol, &components, false);
        assert_eq!(features, FEATURE_HYDRATE);
    }

    #[test]
    fn pure_client_mount_entry_without_ssr_components_omits_feature_hydrate() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("<div id=\"app\"></div>")],
            },
        );
        protocol.components.insert(
            "my-widget".into(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        let features = derive_runtime_features_for_entry(&protocol, Some("index.html"), &[], true);
        assert_eq!(features, FEATURE_CLIENT_MOUNT);
        assert_eq!(features & FEATURE_HYDRATE, 0);

        // Client-only asset with fc:1 retains FEATURE_FORMS so later { hydrate: true } preserves it.
        protocol.components.insert(
            "my-form-asset".into(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        let form_components = vec![ComponentTemplateArtifact {
            tag_name: "my-form-asset".into(),
            template: String::new(),
            template_json: r#"{"v":8,"h":"<input>","fc":1}"#.into(),
            hydration: webui_parser::plugin::StateSurface::None,
            navigation: webui_parser::plugin::StateSurface::None,
            template_roots: Vec::new(),
            hydration_reads: None,
            reactive_read_triggers: None,
            is_scripted: true,
            uses_shadow_dom: false,
            lazy_templates: Vec::new(),
        }];
        let with_form = derive_runtime_features_for_entry(
            &protocol,
            Some("index.html"),
            &form_components,
            true,
        );
        assert_eq!(with_form, FEATURE_CLIENT_MOUNT | FEATURE_FORMS);
    }

    #[test]
    fn entry_reaching_component_inside_if_retains_feature_hydrate() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::IfCond(Box::new(WebUIFragmentIf {
                        condition: None,
                        fragment_id: "index.html::if:0".into(),
                        lazy: false,
                    }))),
                }],
            },
        );
        protocol.fragments.insert(
            "index.html::if:0".into(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Component(
                        webui_protocol::WebUIFragmentComponent {
                            fragment_id: "my-widget".into(),
                            ..Default::default()
                        },
                    )),
                }],
            },
        );
        protocol.components.insert(
            "my-widget".into(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        let features = derive_runtime_features_for_entry(&protocol, Some("index.html"), &[], true);
        assert_ne!(features & FEATURE_HYDRATE, 0);
    }

    #[test]
    fn raw_html_signal_or_unregistered_custom_element_retains_feature_hydrate() {
        for raw_text_context in [false, true] {
            let mut raw_sig = WebUIProtocol::default();
            raw_sig.fragments.insert(
                "index.html".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Signal(WebUIFragmentSignal {
                            value: "bodyHtml".into(),
                            raw: true,
                            raw_text_context,
                        })),
                    }],
                },
            );
            raw_sig.components.insert(
                "my-widget".into(),
                ComponentData {
                    has_client_template: true,
                    ..Default::default()
                },
            );
            assert_ne!(
                derive_runtime_features_for_entry(&raw_sig, Some("index.html"), &[], true)
                    & FEATURE_HYDRATE,
                0
            );
        }

        for snippet in [
            "<div><ext-widget>Hi</ext-widget></div>",
            "<div><foo_bar-baz>Hi</foo_bar-baz></div>",
            "<div><foo.bar-baz>Hi</foo.bar-baz></div>",
            "<div><café-card>Hi</café-card></div>",
        ] {
            let mut ext_ce = WebUIProtocol::default();
            ext_ce.fragments.insert(
                "index.html".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![WebUIFragment::raw(snippet)],
                },
            );
            ext_ce.components.insert(
                "my-widget".into(),
                ComponentData {
                    has_client_template: true,
                    ..Default::default()
                },
            );
            assert_ne!(
                derive_runtime_features_for_entry(&ext_ce, Some("index.html"), &[], true)
                    & FEATURE_HYDRATE,
                0,
                "expected FEATURE_HYDRATE for raw snippet {snippet}"
            );
        }
    }

    #[test]
    fn for_if_raw_and_boundary_fragments_set_exact_feature_bits() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                contains_boundary: true,
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "x".into(),
                            collection: "xs".into(),
                            fragment_id: "b0".into(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::IfCond(Box::new(WebUIFragmentIf {
                            condition: None,
                            fragment_id: "b1".into(),
                            lazy: false,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::Signal(WebUIFragmentSignal {
                            value: "html".into(),
                            raw: true,
                            raw_text_context: false,
                        })),
                    },
                ],
            },
        );
        protocol.components.insert(
            "my-form".into(),
            ComponentData {
                has_client_template: true,
                work_policy: ComponentWorkPolicy::LazyHydration as i32,
                ..Default::default()
            },
        );
        protocol.client_fragments.insert(
            "my-form::lazy:@0".into(),
            webui_protocol::ClientFragmentData::default(),
        );
        let components = vec![ComponentTemplateArtifact {
            tag_name: "my-form".into(),
            template: String::new(),
            template_json: r#"{"v":8,"h":"<input>","fc":1,"wp":1}"#.into(),
            hydration: webui_parser::plugin::StateSurface::None,
            navigation: webui_parser::plugin::StateSurface::None,
            template_roots: Vec::new(),
            hydration_reads: None,
            reactive_read_triggers: None,
            is_scripted: true,
            uses_shadow_dom: false,
            lazy_templates: Vec::new(),
        }];
        let features = derive_runtime_features(&protocol, &components, false);
        assert_eq!(features, FEATURE_ALL);
    }

    #[test]
    fn lazy_and_work_policy_bits_stay_off_when_unused() {
        let mut protocol = WebUIProtocol::default();
        protocol.components.insert(
            "my-card".into(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        let features = derive_runtime_features(&protocol, &[], false);
        assert_eq!(features & FEATURE_LAZY, 0);
        assert_eq!(features & FEATURE_WORK_POLICY, 0);
    }

    #[test]
    fn form_flag_enables_feature_forms_only_when_present() {
        let mut protocol = WebUIProtocol::default();
        protocol.components.insert(
            "my-form".into(),
            ComponentData {
                ssr_only_html: true,
                has_client_template: true,
                ..Default::default()
            },
        );
        let components = vec![ComponentTemplateArtifact {
            tag_name: "my-form".into(),
            template: String::new(),
            template_json: r#"{"v":8,"h":"<input>","fc":1}"#.into(),
            hydration: webui_parser::plugin::StateSurface::None,
            navigation: webui_parser::plugin::StateSurface::None,
            template_roots: Vec::new(),
            hydration_reads: None,
            reactive_read_triggers: None,
            is_scripted: true,
            uses_shadow_dom: false,
            lazy_templates: Vec::new(),
        }];
        assert_eq!(
            derive_runtime_features(&protocol, &components, false),
            FEATURE_FORMS | FEATURE_HYDRATE
        );
    }

    #[test]
    fn source_refinement_retains_forms_and_hydrate_when_source_scan_cannot_complete() {
        let protocol = WebUIProtocol::default();
        let missing = Path::new("definitely-missing-source-dir-for-runtime-features-test");
        let refined = refine_runtime_features_for_source(&protocol, 0, missing);
        assert_eq!(
            refined,
            FEATURE_CLIENT_MOUNT
                | FEATURE_STREAMING
                | FEATURE_FORMS
                | FEATURE_HYDRATE
                | FEATURE_LAZY
                | FEATURE_WORK_POLICY
        );
    }

    #[test]
    fn source_refinement_enables_client_mount_for_imperative_create_element(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut protocol = WebUIProtocol::default();
        protocol.components = HashMap::from([(
            "my-banner".into(),
            ComponentData {
                ssr_only_html: true,
                is_template_host: true,
                has_client_template: true,
                ..Default::default()
            },
        )]);
        let features = derive_runtime_features(&protocol, &[], false);
        assert_eq!(features, FEATURE_HYDRATE);

        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("index.ts"),
            "document.body.appendChild(document.createElement('my-banner'));\n",
        )?;
        let refined = refine_runtime_features_for_source(&protocol, features, dir.path());
        assert_eq!(refined, FEATURE_CLIENT_MOUNT | FEATURE_HYDRATE);
        assert!(source_may_create_client_elements(dir.path()));
        Ok(())
    }

    #[test]
    fn runtime_defines_emit_webui_dev_false_by_default_and_respect_dev_mode() {
        let prod = runtime_defines(FEATURE_FOR | FEATURE_CONDITIONS);
        assert_eq!(prod.get("__WEBUI_DEV__").map(String::as_str), Some("false"));
        assert_eq!(
            prod.get("__WEBUI_FEATURES__").map(String::as_str),
            Some("17")
        );

        let dev = runtime_defines_with_mode(FEATURE_ALL, true);
        assert_eq!(dev.get("__WEBUI_DEV__").map(String::as_str), Some("true"));
        assert_eq!(
            dev.get("__WEBUI_FEATURES__").map(String::as_str),
            Some("511")
        );
    }

    #[test]
    fn source_refinement_enables_hydrate_for_streaming_and_all_hydration_imports(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let protocol = WebUIProtocol::default();

        let streaming_dir = tempfile::tempdir()?;
        fs::write(
            streaming_dir.path().join("stream.ts"),
            "import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';\nstartStreaming();\n",
        )?;
        assert_eq!(
            refine_runtime_features_for_source(&protocol, 0, streaming_dir.path()),
            FEATURE_STREAMING | FEATURE_HYDRATE
        );

        for (specifier, expected) in [
            ("@microsoft/webui-framework/hydration", FEATURE_HYDRATE),
            (
                "@microsoft/webui-framework/lazy-hydration",
                FEATURE_HYDRATE | FEATURE_CLIENT_MOUNT | FEATURE_WORK_POLICY,
            ),
            (
                "@microsoft/webui-framework/interaction-hydration",
                FEATURE_HYDRATE | FEATURE_WORK_POLICY,
            ),
            (
                "@microsoft/webui-framework/island-delegation",
                FEATURE_HYDRATE,
            ),
        ] {
            let dir = tempfile::tempdir()?;
            fs::write(
                dir.path().join("entry.ts"),
                format!("import '{specifier}';\n"),
            )?;
            assert_eq!(
                refine_runtime_features_for_source(&protocol, 0, dir.path()),
                expected,
                "unexpected mask for {specifier}"
            );
        }

        for ext in ["cjs", "cts"] {
            let dir = tempfile::tempdir()?;
            fs::write(
                dir.path().join(format!("entry.{ext}")),
                "const h = require('@microsoft/webui-framework/hydration.js');\nmodule.exports = h;\n",
            )?;
            assert_eq!(
                refine_runtime_features_for_source(&protocol, 0, dir.path()),
                FEATURE_HYDRATE,
                "expected FEATURE_HYDRATE for .{ext} CommonJS hydration require"
            );
        }

        // Unicode-escaped hydration specifier is decoded by StaticImportScanner.
        let escaped_dir = tempfile::tempdir()?;
        fs::write(
            escaped_dir.path().join("escaped.ts"),
            "import '@microsoft/webui-framework/\\u0068ydration.js';\n",
        )?;
        assert_eq!(
            refine_runtime_features_for_source(&protocol, 0, escaped_dir.path()),
            FEATURE_HYDRATE
        );

        // Mixed static streaming import + dynamic `import(expr)` retains FEATURE_STREAMING
        // without falsely marking client element creation when no createElement call exists.
        let mixed_dir = tempfile::tempdir()?;
        fs::write(
            mixed_dir.path().join("mixed.ts"),
            "import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';\nexport const load = (p: string) => import(p);\nstartStreaming();\n",
        )?;
        assert_eq!(
            refine_runtime_features_for_source(&protocol, 0, mixed_dir.path()),
            FEATURE_CLIENT_MOUNT
                | FEATURE_STREAMING
                | FEATURE_FORMS
                | FEATURE_HYDRATE
                | FEATURE_LAZY
                | FEATURE_WORK_POLICY
        );
        assert!(!source_may_create_client_elements(mixed_dir.path()));

        // Relative imports staying inside `source_dir` keep mask narrow, while
        // relative imports escaping `source_dir` (`../shared/boot.ts`) retain fallback bits.
        let nested_dir = tempfile::tempdir()?;
        fs::create_dir_all(nested_dir.path().join("pages"))?;
        fs::create_dir_all(nested_dir.path().join("utils"))?;
        fs::write(
            nested_dir.path().join("utils/helper.ts"),
            "export const x = 1;\n",
        )?;
        fs::write(
            nested_dir.path().join("pages/home.ts"),
            "import { x } from '../utils/helper.ts';\nexport const y = x;\n",
        )?;
        assert_eq!(
            refine_runtime_features_for_source(&protocol, 0, nested_dir.path()),
            0
        );

        for unscanned_specifier in [
            "../shared/boot.ts",
            "./dist/boot.js",
            "./.generated/boot.ts",
            "/abs/shared/boot.js",
        ] {
            let escape_dir = tempfile::tempdir()?;
            fs::write(
                escape_dir.path().join("index.ts"),
                format!("import '{unscanned_specifier}';\n"),
            )?;
            assert_eq!(
                refine_runtime_features_for_source(&protocol, 0, escape_dir.path()),
                FEATURE_CLIENT_MOUNT
                    | FEATURE_STREAMING
                    | FEATURE_FORMS
                    | FEATURE_HYDRATE
                    | FEATURE_LAZY
                    | FEATURE_WORK_POLICY,
                "expected fallback bits for unscanned import {unscanned_specifier}"
            );
        }

        // Escaped CommonJS `requ\u0069re(...)` identifier fails closed to fallback bits.
        let escaped_req_dir = tempfile::tempdir()?;
        fs::write(
            escaped_req_dir.path().join("boot.cjs"),
            "const s = requ\\u0069re('@microsoft/webui-framework/streaming-runtime.js');\nmodule.exports = s;\n",
        )?;
        assert_eq!(
            refine_runtime_features_for_source(&protocol, 0, escaped_req_dir.path()),
            FEATURE_CLIENT_MOUNT
                | FEATURE_STREAMING
                | FEATURE_FORMS
                | FEATURE_HYDRATE
                | FEATURE_LAZY
                | FEATURE_WORK_POLICY
        );
        Ok(())
    }

    #[test]
    fn clonable_shadow_component_retains_feature_hydrate() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Raw(webui_protocol::WebUIFragmentRaw {
                        value: "<div id=\"app\"></div>".into(),
                    })),
                }],
                contains_boundary: false,
            },
        );
        protocol.components.insert(
            "clonable-card".into(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        let components = vec![ComponentTemplateArtifact {
            tag_name: "clonable-card".into(),
            template: String::new(),
            template_json: r#"{"v":8,"h":"<p></p>","sd":{"mode":"open","clonable":true}}"#.into(),
            hydration: webui_parser::plugin::StateSurface::None,
            navigation: webui_parser::plugin::StateSurface::None,
            template_roots: Vec::new(),
            hydration_reads: None,
            reactive_read_triggers: None,
            is_scripted: true,
            uses_shadow_dom: true,
            lazy_templates: Vec::new(),
        }];
        let features =
            derive_runtime_features_for_entry(&protocol, Some("index.html"), &components, true);
        assert_ne!(features & FEATURE_HYDRATE, 0);
    }
}
