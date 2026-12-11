// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time browser runtime feature bitmask derivation (`__WEBUI_FEATURES__`).
//!
//! Derives a conservative bitmask from a compiled [`WebUIProtocol`] so bundlers
//! (Rolldown in `webui app build`, or Vite/Rollup/esbuild via
//! `createRuntimeDefines()`) can dead-code-eliminate unused CSS strategy
//! engines, `$whenRendered()` tracking, `<for>` repeat reconciliation, raw HTML
//! range patching, client template cloning, streaming hooks, and dormant static
//! hosts without changing application code.
//!
//! Bit positions MUST stay synchronized with
//! `packages/webui-framework/src/features.ts` and `packages/webui/src/chunks.ts`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use webui_parser::plugin::ComponentTemplateArtifact;
use webui_protocol::{web_ui_fragment::Fragment, CssStrategy, WebUIFragmentRoute, WebUIProtocol};

/// Document / Light DOM `<link>` stylesheet installation and `documentLinks`.
pub const FEATURE_CSS_LIGHT_LINK: u32 = 1 << 0;
/// Shadow DOM `<link>` promotion, FOUC guards, ResourceTiming, and template link staging.
pub const FEATURE_CSS_SHADOW_LINK: u32 = 1 << 1;
/// Inline `<style>` harvesting, capture-before-remove, and shared `CSSStyleSheet` promotion.
pub const FEATURE_CSS_STYLE: u32 = 1 << 2;
/// CSS Modules import-map installation and `import(..., { with: { type: 'css' } })`.
pub const FEATURE_CSS_MODULE: u32 = 1 << 3;
/// `$whenRendered()` render-completion observer and `FinalizationRegistry` tracking.
pub const FEATURE_RENDER_COMPLETION: u32 = 1 << 4;
/// `<for>` repeat hydration, updates, and keyed/positional reconciliation (`element/diff.ts`).
pub const FEATURE_FOR: u32 = 1 << 5;
/// `{{{...}}}` raw HTML `Range` hydration and patching.
pub const FEATURE_RAW_HTML: u32 = 1 << 6;
/// Client-side template cloning and wiring (`$wire`, `createStagingRoot`, `template-content.ts`).
pub const FEATURE_CLIENT_MOUNT: u32 = 1 << 7;
/// Progressive streaming deferral and boundary activation hooks (`streaming-mode.ts`).
pub const FEATURE_STREAMING: u32 = 1 << 8;
/// Compiler-owned dormant `StaticTemplateHost` registration (`static-host.ts`).
pub const FEATURE_STATIC_HOSTS: u32 = 1 << 9;
/// `<if>` conditional blocks and compiled condition evaluation (`template-conditions.ts`).
pub const FEATURE_CONDITIONS: u32 = 1 << 10;

/// Bitmask enabling every built-in browser runtime feature.
pub const FEATURE_ALL: u32 = FEATURE_CSS_LIGHT_LINK
    | FEATURE_CSS_SHADOW_LINK
    | FEATURE_CSS_STYLE
    | FEATURE_CSS_MODULE
    | FEATURE_RENDER_COMPLETION
    | FEATURE_FOR
    | FEATURE_RAW_HTML
    | FEATURE_CLIENT_MOUNT
    | FEATURE_STREAMING
    | FEATURE_STATIC_HOSTS
    | FEATURE_CONDITIONS;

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
}

/// Derive the compile-time `__WEBUI_FEATURES__` bitmask from a compiled protocol.
///
/// Always includes [`FEATURE_RENDER_COMPLETION`] conservatively because user
/// scripts outside the protocol may call `$whenRendered()`. Call
/// [`refine_runtime_features_for_source`] when the full project browser source
/// directory is available (for example during `webui app build`).
#[must_use]
pub fn derive_runtime_features(
    protocol: &WebUIProtocol,
    components: &[ComponentTemplateArtifact],
    has_component_assets: bool,
) -> u32 {
    let scan = scan_protocol(protocol);
    let has_lazy = !protocol.client_fragments.is_empty();
    let has_assets = has_component_assets || !protocol.component_asset_style_preloads.is_empty();
    let has_preserved_client_template = protocol
        .components
        .values()
        .any(|c| !c.template_json.is_empty() && !c.ssr_only_html);
    let needs_client_mount = scan.has_for
        || scan.has_conditions
        || scan.has_routes
        || has_lazy
        || has_assets
        || has_preserved_client_template;

    let mut mask = css_feature_bits(protocol, needs_client_mount);
    mask |= FEATURE_RENDER_COMPLETION;

    if scan.has_for {
        mask |= FEATURE_FOR;
    }
    if scan.has_raw_html {
        mask |= FEATURE_RAW_HTML;
    }
    if scan.has_conditions {
        mask |= FEATURE_CONDITIONS;
    }
    if scan.has_streaming {
        mask |= FEATURE_STREAMING;
    }
    if needs_client_mount {
        mask |= FEATURE_CLIENT_MOUNT;
    }
    let has_active_static_host = components.iter().any(|component| {
        if component.is_scripted {
            return false;
        }
        !protocol
            .components
            .get(&component.tag_name)
            .is_some_and(|c| c.inert_ssr_only)
    });
    if scan.has_routes || has_active_static_host {
        mask |= FEATURE_STATIC_HOSTS;
    }
    if scan.has_virtual || has_lazy {
        mask |= FEATURE_RENDER_COMPLETION | FEATURE_CLIENT_MOUNT;
    }
    mask
}

/// Conservatively report whether authored browser scripts under `source_dir`
/// may instantiate custom elements imperatively (`createElement` /
/// `defineComponentAsset`), so callers like `webui app build` can preserve
/// client template HTML (`keep_client_templates = true`) before compilation.
#[must_use]
pub fn source_may_create_client_elements(source_dir: &Path) -> bool {
    scan_source_scripts(source_dir).is_none_or(|summary| summary.has_client_create)
}

/// Narrow a protocol-derived bitmask using bounded static inspection of authored
/// browser scripts in `source_dir` (for example `web/` in `webui app build`).
///
/// Clears [`FEATURE_RENDER_COMPLETION`] only when neither the protocol (lazy
/// packs / virtualized `<for>`) nor any scanned script references
/// `$whenRendered` / `whenRendered` and no external non-WebUI package import
/// could call it indirectly. Conservatively preserves bits on I/O errors or
/// oversized projects.
#[must_use]
pub fn refine_runtime_features_for_source(
    protocol: &WebUIProtocol,
    features: u32,
    source_dir: &Path,
) -> u32 {
    let mut mask = features;
    let scan = scan_protocol(protocol);
    let requires_completion = scan.has_virtual || !protocol.client_fragments.is_empty();
    let Some(summary) = scan_source_scripts(source_dir) else {
        return mask
            | FEATURE_RENDER_COMPLETION
            | FEATURE_CLIENT_MOUNT
            | css_feature_bits(protocol, true);
    };

    if summary.has_streaming_import {
        mask |= FEATURE_STREAMING;
    }
    if summary.has_router_import || summary.has_client_create || summary.has_lazy_or_virtual_import
    {
        mask |= FEATURE_CLIENT_MOUNT | css_feature_bits(protocol, true);
    }
    if summary.has_router_import {
        mask |= FEATURE_STATIC_HOSTS;
    }
    if !requires_completion
        && !summary.has_when_rendered
        && !summary.has_lazy_or_virtual_import
        && !summary.has_unknown_external_import
    {
        mask &= !FEATURE_RENDER_COMPLETION;
    }
    mask
}

/// Convert a derived feature bitmask into a Rolldown/esbuild define map.
#[must_use]
pub fn runtime_defines(features: u32) -> BTreeMap<String, String> {
    BTreeMap::from([("__WEBUI_FEATURES__".to_string(), features.to_string())])
}

fn css_feature_bits(protocol: &WebUIProtocol, needs_client_mount: bool) -> u32 {
    let has_component_css = !protocol.style_closures.is_empty()
        || !protocol.style_chunks.is_empty()
        || protocol
            .components
            .values()
            .any(|c| !c.css.is_empty() || !c.css_href.is_empty());
    let has_template_link = protocol_has_template_link(protocol);

    if !has_component_css && !has_template_link {
        return 0;
    }

    let strategy = CssStrategy::try_from(protocol.css_strategy).unwrap_or(CssStrategy::Link);
    let has_shadow = protocol.components.values().any(|c| c.uses_shadow_dom);

    // For proven SSR-only Light DOM pages using Link or inline Style CSS (including
    // `@scope` Light DOM), the server already emits every stylesheet into `<head>`.
    // When no component can be mounted client-side, the browser owns styling with
    // zero bytes of client CSS runtime.
    let all_components_proven_ssr_only = !needs_client_mount
        && !has_shadow
        && !has_template_link
        && protocol.components.values().any(|c| c.ssr_only_html)
        && protocol
            .components
            .values()
            .all(|c| c.template_json.is_empty() || c.ssr_only_html);

    let mut bits = match strategy {
        CssStrategy::Link => {
            if all_components_proven_ssr_only {
                0
            } else if has_shadow || has_template_link {
                FEATURE_CSS_LIGHT_LINK | FEATURE_CSS_SHADOW_LINK
            } else {
                FEATURE_CSS_LIGHT_LINK
            }
        }
        CssStrategy::Style => {
            if all_components_proven_ssr_only {
                0
            } else {
                let mut b = FEATURE_CSS_STYLE;
                if has_template_link {
                    b |= FEATURE_CSS_SHADOW_LINK;
                }
                b
            }
        }
        CssStrategy::Module => {
            let mut b = FEATURE_CSS_MODULE;
            if has_template_link {
                b |= FEATURE_CSS_SHADOW_LINK;
            }
            b
        }
    };
    if !has_component_css && has_template_link {
        bits = FEATURE_CSS_SHADOW_LINK;
    }
    bits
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

fn protocol_has_template_link(protocol: &WebUIProtocol) -> bool {
    protocol
        .components
        .values()
        .any(|c| contains_ascii_tag_case_insensitive(&c.template_json, b"<link"))
        || protocol
            .client_fragments
            .values()
            .any(|f| contains_ascii_tag_case_insensitive(&f.template_json, b"<link"))
}

fn contains_ascii_tag_case_insensitive(haystack: &str, needle_lower: &[u8]) -> bool {
    let bytes = haystack.as_bytes();
    if bytes.len() < needle_lower.len() {
        return false;
    }
    let last = bytes.len() - needle_lower.len();
    for start in 0..=last {
        if bytes[start] == needle_lower[0]
            && bytes[start..start + needle_lower.len()]
                .iter()
                .zip(needle_lower.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return true;
        }
    }
    false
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
                Some(Fragment::Signal(sig)) if sig.raw && !sig.raw_text_context => {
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
    has_when_rendered: bool,
    has_client_create: bool,
    has_streaming_import: bool,
    has_router_import: bool,
    has_lazy_or_virtual_import: bool,
    has_unknown_external_import: bool,
}

fn scan_source_scripts(root: &Path) -> Option<SourceScanSummary> {
    let mut summary = SourceScanSummary::default();
    let mut dirs = vec![root.to_path_buf()];
    let mut scanned_files = 0_usize;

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
            inspect_script_text(&text, &mut summary);
        }
    }

    Some(summary)
}

fn is_script_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "mts")
    )
}

fn inspect_script_text(text: &str, summary: &mut SourceScanSummary) {
    if text.contains("whenRendered") {
        summary.has_when_rendered = true;
    }
    if text.contains("createElement") || text.contains("defineComponentAsset") {
        summary.has_client_create = true;
    }
    if text.contains("@microsoft/webui-framework/streaming") {
        summary.has_streaming_import = true;
    }
    if text.contains("@microsoft/webui-delivery") {
        summary.has_router_import = true;
    }
    if text.contains("@microsoft/webui-framework/lazy")
        || text.contains("@microsoft/webui-framework/virtual/")
        || text.contains("lazy.webui")
    {
        summary.has_lazy_or_virtual_import = true;
    }
    scan_external_specifiers(text, summary);
}

fn is_known_safe_specifier(specifier: &str) -> bool {
    specifier.starts_with('.')
        || specifier.starts_with('/')
        || specifier.starts_with('#')
        || specifier.starts_with("@microsoft/webui-framework")
        || specifier.starts_with("@microsoft/webui-delivery")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingModuleStmt {
    None,
    Import,
    ExportReexport,
}

fn scan_external_specifiers(text: &str, summary: &mut SourceScanSummary) {
    let mut state = PendingModuleStmt::None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            continue;
        }
        // Check inline dynamic `import(...)` anywhere on the line.
        if let Some(pos) = trimmed.find("import(") {
            let valid_boundary = pos == 0
                || !trimmed.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && trimmed.as_bytes()[pos - 1] != b'_'
                    && trimmed.as_bytes()[pos - 1] != b'.';
            if valid_boundary {
                let after = &trimmed[pos + "import(".len()..];
                if !extract_quoted_specifier(after).is_some_and(is_known_safe_specifier) {
                    summary.has_unknown_external_import = true;
                    return;
                }
            }
        }

        if state == PendingModuleStmt::None {
            if is_import_statement_start(trimmed) {
                state = PendingModuleStmt::Import;
            } else if is_export_reexport_start(trimmed) {
                state = PendingModuleStmt::ExportReexport;
            } else {
                continue;
            }
        }

        if let Some(specifier) = extract_module_specifier(trimmed, state) {
            if !is_known_safe_specifier(specifier) {
                summary.has_unknown_external_import = true;
                return;
            }
            state = PendingModuleStmt::None;
        } else if trimmed.contains(';') {
            if state == PendingModuleStmt::Import {
                // Unresolved `import` statement (e.g. non-literal or malformed): stay conservative.
                summary.has_unknown_external_import = true;
                return;
            }
            // Local `export { a, b };` without `from` is not an external import.
            state = PendingModuleStmt::None;
        }
    }
    if state != PendingModuleStmt::None {
        // Unterminated import/re-export statement: stay conservative.
        summary.has_unknown_external_import = true;
    }
}

fn is_import_statement_start(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("import") else {
        return false;
    };
    matches!(
        rest.as_bytes().first(),
        Some(b' ' | b'\t' | b'{' | b'*' | b'\'' | b'"')
    )
}

fn is_export_reexport_start(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("export") else {
        return false;
    };
    let rest = rest.trim_start();
    rest.starts_with('{') || rest.starts_with('*')
}

fn extract_module_specifier(line: &str, state: PendingModuleStmt) -> Option<&str> {
    if let Some(idx) = find_from_keyword(line) {
        return extract_quoted_specifier(&line[idx + 4..]);
    }
    // Side-effect import (`import 'pkg'` / `import "pkg"`) has no `from` keyword.
    if state == PendingModuleStmt::Import {
        if let Some(rest) = line.strip_prefix("import") {
            let rest = rest.trim_start();
            if rest.starts_with('\'') || rest.starts_with('"') {
                return extract_quoted_specifier(rest);
            }
        }
    }
    None
}

fn find_from_keyword(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"from" {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
            let after_ok =
                i + 4 == bytes.len() || matches!(bytes[i + 4], b' ' | b'\t' | b'\'' | b'"');
            if before_ok && after_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn extract_quoted_specifier(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'\'' || byte == b'"' {
            let start = index + 1;
            let end = bytes[start..].iter().position(|&b| b == byte)?;
            return line.get(start..start + end);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{
        ComponentData, FragmentList, WebUIFragment, WebUIFragmentFor, WebUIFragmentIf,
        WebUIFragmentSignal,
    };

    fn base_protocol(css_strategy: CssStrategy) -> WebUIProtocol {
        WebUIProtocol {
            css_strategy: css_strategy as i32,
            ..Default::default()
        }
    }

    #[test]
    fn styleless_ssr_only_island_drops_css_for_raw_conditions_streaming_and_static_hosts() {
        let protocol = base_protocol(CssStrategy::Link);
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
        assert_eq!(features, FEATURE_RENDER_COMPLETION);
    }

    #[test]
    fn light_dom_link_only_keeps_light_link_and_drops_shadow_link_style_and_module() {
        let mut protocol = base_protocol(CssStrategy::Link);
        protocol.components = HashMap::from([(
            "my-card".into(),
            ComponentData {
                css_href: "/my-card.css".into(),
                uses_shadow_dom: false,
                ..Default::default()
            },
        )]);
        let features = derive_runtime_features(&protocol, &[], false);
        assert_ne!(features & FEATURE_CSS_LIGHT_LINK, 0);
        assert_eq!(features & FEATURE_CSS_SHADOW_LINK, 0);
        assert_eq!(features & FEATURE_CSS_STYLE, 0);
        assert_eq!(features & FEATURE_CSS_MODULE, 0);
    }

    #[test]
    fn shadow_dom_link_keeps_shadow_and_light_link_only() {
        let mut protocol = base_protocol(CssStrategy::Link);
        protocol.components = HashMap::from([(
            "my-card".into(),
            ComponentData {
                css_href: "/my-card.css".into(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        )]);
        let features = derive_runtime_features(&protocol, &[], false);
        assert_ne!(features & FEATURE_CSS_LIGHT_LINK, 0);
        assert_ne!(features & FEATURE_CSS_SHADOW_LINK, 0);
        assert_eq!(features & FEATURE_CSS_STYLE, 0);
        assert_eq!(features & FEATURE_CSS_MODULE, 0);
    }

    #[test]
    fn style_and_module_strategies_select_only_their_engine() {
        let mut style_proto = base_protocol(CssStrategy::Style);
        style_proto.components.insert(
            "my-card".into(),
            ComponentData {
                css: "my-card{display:block}".into(),
                ..Default::default()
            },
        );
        let style_bits = derive_runtime_features(&style_proto, &[], false);
        assert_ne!(style_bits & FEATURE_CSS_STYLE, 0);
        assert_eq!(
            style_bits & (FEATURE_CSS_LIGHT_LINK | FEATURE_CSS_SHADOW_LINK | FEATURE_CSS_MODULE),
            0
        );

        let mut mod_proto = base_protocol(CssStrategy::Module);
        mod_proto.components.insert(
            "my-card".into(),
            ComponentData {
                css: "my-card{display:block}".into(),
                ..Default::default()
            },
        );
        let mod_bits = derive_runtime_features(&mod_proto, &[], false);
        assert_ne!(mod_bits & FEATURE_CSS_MODULE, 0);
        assert_eq!(
            mod_bits & (FEATURE_CSS_LIGHT_LINK | FEATURE_CSS_SHADOW_LINK | FEATURE_CSS_STYLE),
            0
        );
    }

    #[test]
    fn for_if_raw_and_boundary_fragments_set_exact_feature_bits() {
        let mut protocol = base_protocol(CssStrategy::Link);
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                contains_boundary: true,
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(WebUIFragmentFor {
                            item: "x".into(),
                            collection: "xs".into(),
                            fragment_id: "b0".into(),
                            virtual_config: None,
                        })),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::IfCond(WebUIFragmentIf {
                            condition: None,
                            fragment_id: "b1".into(),
                            lazy: false,
                        })),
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
        let features = derive_runtime_features(&protocol, &[], false);
        assert_ne!(features & FEATURE_FOR, 0);
        assert_ne!(features & FEATURE_CONDITIONS, 0);
        assert_ne!(features & FEATURE_RAW_HTML, 0);
        assert_ne!(features & FEATURE_CLIENT_MOUNT, 0);
        assert_ne!(features & FEATURE_STREAMING, 0);
    }

    #[test]
    fn source_refinement_drops_render_completion_when_unused_and_keeps_when_referenced(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let protocol = base_protocol(CssStrategy::Link);
        let base = derive_runtime_features(&protocol, &[], false);
        fs::write(
            dir.path().join("index.ts"),
            "import { startRuntime } from '@microsoft/webui-framework/runtime.js';\nstartRuntime();\n",
        )?;
        let refined = refine_runtime_features_for_source(&protocol, base, dir.path());
        assert_eq!(refined & FEATURE_RENDER_COMPLETION, 0);

        fs::write(
            dir.path().join("counter.ts"),
            "async function focus() { await this.$whenRendered(); }\n",
        )?;
        let with_wait = refine_runtime_features_for_source(&protocol, base, dir.path());
        assert_ne!(with_wait & FEATURE_RENDER_COMPLETION, 0);

        // Multiline external import must keep FEATURE_RENDER_COMPLETION conservatively.
        let ext_dir = tempfile::tempdir()?;
        fs::write(
            ext_dir.path().join("index.ts"),
            "import {\n  helper,\n} from 'third-party-pkg';\nexport const x = helper();\n",
        )?;
        let with_multiline_ext =
            refine_runtime_features_for_source(&protocol, base, ext_dir.path());
        assert_ne!(with_multiline_ext & FEATURE_RENDER_COMPLETION, 0);

        // Multiline framework import + local export stays safe and drops render completion.
        let safe_dir = tempfile::tempdir()?;
        fs::write(
            safe_dir.path().join("index.ts"),
            "import {\n  startRuntime,\n} from '@microsoft/webui-framework/runtime.js';\nexport {\n  startRuntime,\n};\n",
        )?;
        let with_multiline_safe =
            refine_runtime_features_for_source(&protocol, base, safe_dir.path());
        assert_eq!(with_multiline_safe & FEATURE_RENDER_COMPLETION, 0);
        Ok(())
    }

    #[test]
    fn light_dom_ssr_only_drops_client_css_to_zero_and_source_create_element_restores_it(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut protocol = base_protocol(CssStrategy::Link);
        protocol.components = HashMap::from([(
            "my-banner".into(),
            ComponentData {
                css_href: "/my-banner.css".into(),
                uses_shadow_dom: false,
                ssr_only_html: true,
                inert_ssr_only: false,
                template_json: r#"{"v":8,"h":"<header>Banner</header>","th":1}"#.into(),
                hydration_mode: webui_protocol::StateProjectionMode::None as i32,
                navigation_mode: Some(webui_protocol::StateProjectionMode::None as i32),
                ..Default::default()
            },
        )]);
        let components = vec![ComponentTemplateArtifact {
            tag_name: "my-banner".into(),
            template: String::new(),
            template_json: r#"{"v":8,"h":"<header>Banner</header>","th":1}"#.into(),
            hydration: webui_parser::plugin::StateSurface::None,
            navigation: webui_parser::plugin::StateSurface::None,
            template_roots: Vec::new(),
            hydration_reads: None,
            reactive_read_triggers: None,
            is_scripted: false,
            uses_shadow_dom: false,
            lazy_templates: Vec::new(),
        }];

        // Styled Light DOM SSR-only scriptless host drops all client CSS bits (0 B CSS runtime)
        // while keeping FEATURE_STATIC_HOSTS so StaticTemplateHost exposes $ready / claims styles.
        let features = derive_runtime_features(&protocol, &components, false);
        assert_eq!(
            features
                & (FEATURE_CSS_LIGHT_LINK
                    | FEATURE_CSS_SHADOW_LINK
                    | FEATURE_CSS_STYLE
                    | FEATURE_CSS_MODULE),
            0
        );
        assert_ne!(features & FEATURE_STATIC_HOSTS, 0);

        // When the inert scriptless Light DOM component has no CSS, FEATURE_STATIC_HOSTS drops too.
        let mut styleless = protocol.clone();
        let banner = styleless.components.get_mut("my-banner").unwrap();
        banner.css_href.clear();
        banner.inert_ssr_only = true;
        let styleless_features = derive_runtime_features(&styleless, &components, false);
        assert_eq!(
            styleless_features
                & (FEATURE_CSS_LIGHT_LINK
                    | FEATURE_CSS_SHADOW_LINK
                    | FEATURE_CSS_STYLE
                    | FEATURE_CSS_MODULE
                    | FEATURE_STATIC_HOSTS),
            0
        );

        // If a browser script imperatively calls document.createElement(), restore Light Link CSS + client mount.
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("index.ts"),
            "document.body.appendChild(document.createElement('my-banner'));\n",
        )?;
        let refined = refine_runtime_features_for_source(&protocol, features, dir.path());
        assert_ne!(refined & FEATURE_CLIENT_MOUNT, 0);
        assert_ne!(refined & FEATURE_CSS_LIGHT_LINK, 0);
        assert_eq!(refined & FEATURE_CSS_SHADOW_LINK, 0);
        Ok(())
    }
}
