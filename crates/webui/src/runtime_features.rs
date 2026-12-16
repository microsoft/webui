// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time browser runtime feature bitmask derivation (`__WEBUI_FEATURES__`).
//!
//! Derives a conservative 5-bit template-engine bitmask from a compiled
//! [`WebUIProtocol`] so bundlers (Rolldown in `webui app build`, or
//! Vite/Rollup/esbuild via `createRuntimeDefines()`) can dead-code-eliminate
//! unused `<for>` repeat reconciliation, `{{{...}}}` raw HTML range patching,
//! client template cloning (`$wire`), streaming hooks, and `<if>` condition
//! evaluation inside `TemplateElement`.
//!
//! CSS strategies (`linkStyles`, `lightLinkStyles`, `inlineStyles`,
//! `moduleStyles`), dormant static hosts (`staticHosts`), and render completion
//! (`renderCompletion`) are pure-ESM opt-in options on `startRuntime(...)` and
//! require no bundler defines to tree-shake.
//!
//! Bit positions MUST stay synchronized with
//! `packages/webui-framework/src/features.ts` and `packages/webui/src/runtime-defines.ts`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use webui_parser::plugin::ComponentTemplateArtifact;
use webui_protocol::{web_ui_fragment::Fragment, WebUIFragmentRoute, WebUIProtocol};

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

/// Bitmask enabling every built-in template-engine feature.
pub const FEATURE_ALL: u32 = FEATURE_FOR
    | FEATURE_RAW_HTML
    | FEATURE_CLIENT_MOUNT
    | FEATURE_STREAMING
    | FEATURE_CONDITIONS
    | FEATURE_FORMS;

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
#[must_use]
pub fn derive_runtime_features(
    protocol: &WebUIProtocol,
    _components: &[ComponentTemplateArtifact],
    has_component_assets: bool,
) -> u32 {
    let scan = scan_protocol(protocol);
    let has_lazy = !protocol.client_fragments.is_empty();
    let has_assets = has_component_assets || !protocol.component_asset_style_preloads.is_empty();
    let has_preserved_client_template = protocol
        .components
        .values()
        .any(|c| !c.template_json.is_empty() && !c.ssr_only_html);
    let has_forms = protocol
        .components
        .values()
        .any(|c| c.template_json.contains(r#""fc":1"#))
        || protocol
            .client_fragments
            .values()
            .any(|f| f.template_json.contains(r#""fc":1"#))
        || _components
            .iter()
            .any(|c| c.template_json.contains(r#""fc":1"#));
    let needs_client_mount = scan.has_for
        || scan.has_conditions
        || scan.has_routes
        || scan.has_virtual
        || has_lazy
        || has_assets
        || has_preserved_client_template;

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
/// Conservatively enables [`FEATURE_CLIENT_MOUNT`] and [`FEATURE_FORMS`] on
/// I/O errors or oversized projects, and enables feature bits for imperative
/// `createElement` / `defineComponentAsset` calls, router, streaming, form, or
/// lazy/virtual imports.
#[must_use]
pub fn refine_runtime_features_for_source(
    _protocol: &WebUIProtocol,
    features: u32,
    source_dir: &Path,
) -> u32 {
    let mut mask = features;
    let Some(summary) = scan_source_scripts(source_dir) else {
        return mask | FEATURE_CLIENT_MOUNT | FEATURE_FORMS;
    };

    if summary.has_streaming_import {
        mask |= FEATURE_STREAMING;
    }
    if summary.has_form_import {
        mask |= FEATURE_FORMS;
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
    has_router_import: bool,
    has_lazy_or_virtual_import: bool,
    has_form_import: bool,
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
    if text.contains("@microsoft/webui-framework/form") {
        summary.has_form_import = true;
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
    fn simple_ssr_only_island_has_zero_template_feature_bits() {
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
        assert_eq!(features, 0);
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
        protocol.components.insert(
            "my-form".into(),
            ComponentData {
                template_json: r#"{"v":8,"h":"<input>","fc":1}"#.into(),
                ..Default::default()
            },
        );
        let features = derive_runtime_features(&protocol, &[], false);
        assert_eq!(features, FEATURE_ALL);
    }

    #[test]
    fn form_flag_enables_feature_forms_only_when_present() {
        let mut protocol = WebUIProtocol::default();
        protocol.components.insert(
            "my-form".into(),
            ComponentData {
                ssr_only_html: true,
                template_json: r#"{"v":8,"h":"<input>","fc":1}"#.into(),
                ..Default::default()
            },
        );
        assert_eq!(
            derive_runtime_features(&protocol, &[], false),
            FEATURE_FORMS
        );
    }

    #[test]
    fn source_refinement_retains_forms_when_source_scan_cannot_complete() {
        let protocol = WebUIProtocol::default();
        let missing = Path::new("definitely-missing-source-dir-for-runtime-features-test");
        let refined = refine_runtime_features_for_source(&protocol, 0, missing);
        assert_eq!(refined, FEATURE_CLIENT_MOUNT | FEATURE_FORMS);
    }

    #[test]
    fn source_refinement_enables_client_mount_for_imperative_create_element(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut protocol = WebUIProtocol::default();
        protocol.components = HashMap::from([(
            "my-banner".into(),
            ComponentData {
                ssr_only_html: true,
                template_json: r#"{"v":8,"h":"<header>Banner</header>","th":1}"#.into(),
                ..Default::default()
            },
        )]);
        let features = derive_runtime_features(&protocol, &[], false);
        assert_eq!(features, 0);

        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("index.ts"),
            "document.body.appendChild(document.createElement('my-banner'));\n",
        )?;
        let refined = refine_runtime_features_for_source(&protocol, features, dir.path());
        assert_eq!(refined, FEATURE_CLIENT_MOUNT);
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
            Some("63")
        );
    }
}
