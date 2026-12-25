// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Owned JavaScript values returned by or supplied to the compiler addon.

use std::collections::HashMap;

use napi::bindgen_prelude::Buffer;
use napi_derive::napi;

/// Build statistics returned from the build function.
#[napi(object)]
pub struct JsBuildStats {
    /// Build duration in milliseconds.
    pub duration_ms: f64,
    /// Total number of protocol fragments.
    pub fragment_count: u32,
    /// Number of registered components.
    pub component_count: u32,
    /// Number of CSS files produced.
    pub css_file_count: u32,
    /// Size of the serialized protocol in bytes.
    pub protocol_size_bytes: u32,
    /// Number of unique CSS tokens discovered.
    pub token_count: u32,
}

/// Exact opt-in browser runtime capabilities required by a compiled protocol.
#[napi(object)]
pub struct JsRequiredCapabilities {
    /// Primary required stylesheet runtime strategy (`"link"`, `"light-link"`,
    /// `"style"`, or `"module"`), or `None` when no client CSS runtime is
    /// required.
    pub styles: Option<String>,
    /// All required stylesheet runtime strategies in deterministic order.
    pub style_strategies: Vec<String>,
    /// Whether `startRuntime({ staticHosts })` is required for dynamically
    /// instantiated dormant scriptless custom-element hosts.
    pub static_hosts: bool,
    /// Whether `startStreaming(...)` is required for progressive streaming
    /// hydration.
    pub streaming: bool,
    /// Whether `startStreaming({ spans: streamingSpans })` is required for
    /// component-owned `<boundary>` spans.
    pub streaming_spans: bool,
    /// Whether `startStreaming({ styles: streamingStyles })` is required for
    /// inline `<style>` resolution inside streamed boundaries.
    pub streaming_styles: bool,
    /// Whether `startStreaming({ staticHosts: streamingStaticHosts(...) })` is
    /// required for dormant scriptless hosts inside streamed boundaries.
    pub streaming_static_hosts: bool,
}

/// Result of a successful build operation.
#[napi(object)]
pub struct JsBuildResult {
    /// Serialized protocol (protobuf binary).
    pub protocol: Buffer,
    /// CSS files as alternating [filename, content, filename, content, ...].
    pub css_files: Vec<String>,
    /// Static component asset files as alternating [filename, content, filename, content, ...].
    pub component_asset_files: Vec<String>,
    /// Lazy-region packs; publish each under `_webui/packs/` in the build output.
    pub lazy_pack_files: Vec<JsLazyPackFile>,
    /// Generated `lazy.webui.js` and its `lazy.webui.d.ts`, present when the
    /// build has lazy regions.
    pub lazy_scripts_module: Option<JsGeneratedModule>,
    /// Bundler-agnostic route and lazy-pack component chunk groups.
    pub chunk_groups: Vec<JsChunkGroup>,
    /// Derived browser runtime feature bitmask (`__WEBUI_FEATURES__`) for
    /// dead-code elimination in client bundlers.
    pub runtime_features: u32,
    /// Exact opt-in browser runtime capabilities required by this protocol.
    pub required_capabilities: JsRequiredCapabilities,
    /// Build metafile JSON when requested and the build emits component assets
    /// or lazy packs.
    pub metafile: Option<String>,
    /// Ahead-of-time JavaScript ESM SSR module source (`*.ssr.mjs`) when
    /// `emitJsSsr: true` was requested.
    pub js_ssr: Option<String>,
    /// Static TypeScript declaration source (`*.ssr.d.mts`) accompanying
    /// `js_ssr` when `emitJsSsr: true` was requested.
    pub js_ssr_declaration: Option<String>,
    /// Ahead-of-time JavaScript ESM client template module source
    /// (`*.client.mjs`) when `emitJsClient: true` was requested.
    pub js_client: Option<String>,
    /// Static TypeScript declaration source (`*.client.d.mts`) accompanying
    /// `js_client` when `emitJsClient: true` was requested.
    pub js_client_declaration: Option<String>,
    /// Non-fatal build advisories (plain text), e.g. CSS tokens used only with a
    /// literal `var()` fallback and absent from every theme.
    pub warnings: Vec<String>,
    /// Build statistics.
    pub stats: JsBuildStats,
}

/// Options for standalone AOT JavaScript ESM SSR emission from `protocol.bin`.
#[derive(Default)]
#[napi(object)]
pub struct JsSsrOptions {
    /// Default entry fragment ID used when callers omit `options.entry`
    /// (defaults to `"index.html"`).
    pub default_entry: Option<String>,
    /// Handler plugin semantics compiled into the generated module:
    /// `"webui"` (default) or `"none"`.
    pub plugin: Option<String>,
}

/// Self-contained AOT JavaScript ESM SSR module and its TypeScript declaration.
#[napi(object)]
pub struct JsSsrOutput {
    /// Generated ESM SSR module source (`*.ssr.mjs`).
    pub code: String,
    /// Static TypeScript declaration source (`*.ssr.d.mts`).
    pub declaration: String,
}

/// Options for standalone AOT JavaScript ESM client template emission from `protocol.bin`.
#[derive(Default)]
#[napi(object)]
pub struct JsClientOptions {
    /// ESM import specifier for the thin AOT client runtime
    /// (defaults to `"@microsoft/webui-framework/aot-runtime.js"`).
    pub runtime_specifier: Option<String>,
}

/// Generated AOT JavaScript ESM client template module and its TypeScript declaration.
#[napi(object)]
pub struct JsClientOutput {
    /// Generated ESM client module source (`*.client.mjs`).
    pub code: String,
    /// Static TypeScript declaration source (`*.client.d.mts`).
    pub declaration: String,
}

/// One lazy-region template pack and its cost report.
#[napi(object)]
pub struct JsLazyPackFile {
    /// Content-addressed file name inside `_webui/packs/`.
    pub file_name: String,
    /// JSON pack content.
    pub content: String,
    /// Path relative to the asset base: `_webui/packs/<fileName>`.
    pub path: String,
    /// Region identity, `<owner>::lazy:@<n>`.
    pub region: String,
    /// Component whose template declares the region.
    pub owner: String,
    /// Prefetch trigger: `intent`, `idle`, `eager`, or `demand`.
    pub trigger: String,
    /// Content hash from the file name.
    pub hash: String,
    /// Size of `content` in bytes.
    pub bytes: u32,
    /// Brotli size at quality 11, present when `metafile` is requested.
    pub brotli_bytes: Option<u32>,
    /// Module specifiers of the scripted components the region introduces.
    pub scripts: Vec<String>,
    /// Stylesheet paths, relative to the asset base, that the pack registers
    /// in a Link build; empty in Style and Module builds.
    pub stylesheets: Vec<String>,
    /// Shared component-only pack paths referenced via `"shared"`.
    pub shared_packs: Vec<String>,
    /// Bundled JS module chunk URLs for `assets-only` / `compile` lazy prefetch.
    pub module_chunks: Vec<String>,
}

/// A co-bundled per-owner lazy script registration sidecar (`lazy.<owner>.webui.js`).
#[napi(object)]
pub struct JsGeneratedSidecar {
    /// File name to write in the generated-modules directory.
    pub file_name: String,
    /// JavaScript module source.
    pub content: String,
}

/// A generated ES module for the application bundler.
#[napi(object)]
pub struct JsGeneratedModule {
    /// File name to write in the generated-modules directory.
    pub file_name: String,
    /// JavaScript module source.
    pub content: String,
    /// TypeScript declarations to write next to the module.
    pub declaration: JsGeneratedDeclaration,
    /// Co-imported per-owner sidecar modules (`lazy.<owner>.webui.js`).
    pub sidecars: Vec<JsGeneratedSidecar>,
}

/// TypeScript declarations for a generated module, such as `lazy.webui.d.ts`.
#[napi(object)]
pub struct JsGeneratedDeclaration {
    /// File name to write in the generated-modules directory.
    pub file_name: String,
    /// TypeScript declaration source.
    pub content: String,
}

/// One scripted component module belonging to a [`JsChunkGroup`].
#[napi(object)]
pub struct JsChunkGroupComponent {
    /// Custom element tag name.
    pub tag: String,
    /// Portable specifier relative to `modulesOut` (or `appDir`), or explicit
    /// `componentModules` override specifier.
    pub module: String,
    /// Canonical local filesystem path using `/` separators, when local.
    pub file: Option<String>,
}

/// One bundler-agnostic group of co-loaded WebUI component modules.
#[napi(object)]
pub struct JsChunkGroup {
    /// Stable, unique, filesystem-safe group name.
    pub name: String,
    /// Delivery boundary category: `"entry"`, `"route"`, `"shared"`, `"lazy"`, or `"lazy-shared"`.
    pub kind: String,
    /// Delivery roots consuming this group (`"entry:..."`, `"route:..."`, `"lazy:..."`).
    pub consumers: Vec<String>,
    /// Route paths consuming this group, when any.
    pub routes: Vec<String>,
    /// Lazy region identities consuming this group, when any.
    pub regions: Vec<String>,
    /// Scripted component modules belonging to this group.
    pub components: Vec<JsChunkGroupComponent>,
}

/// Inline projection manifest transported through N-API.
#[napi(object)]
pub struct JsProjectionManifest {
    /// Logical manifest path used to resolve `root` and stale file checks.
    pub path: String,
    /// Canonical manifest JSON.
    pub json: String,
}

/// Build options for the webui build API.
#[derive(Default)]
#[napi(object)]
pub struct JsBuildOptions {
    /// Path to the application folder containing templates.
    pub app_dir: String,
    /// Entry HTML file name (defaults to "index.html").
    pub entry: Option<String>,
    /// CSS mode: "link" (default), "style", or "module".
    pub css: Option<String>,
    /// Fallback DOM strategy: "shadow" (default) or "light".
    pub dom: Option<String>,
    /// Merge component stylesheets into shared bundled chunks.
    ///
    /// Composes with `css`: bundling decides how stylesheets are grouped, `css`
    /// decides how they reach the page.
    pub css_bundle: Option<bool>,
    /// Plugin identifier: "webui", "fast-v3", "fast-v2", or "fast".
    pub plugin: Option<String>,
    /// Additional component sources (npm packages or local paths).
    pub components: Option<Vec<String>>,
    /// Root component tags emitted as static `.webui.js` ESM assets.
    pub component_asset_roots: Option<Vec<String>>,
    /// Generate and return the build metafile: the component asset graph and
    /// the lazy-region pack report.
    pub metafile: Option<bool>,
    /// Link-mode CSS filename template using [name], [hash], [ext].
    pub css_file_name_template: Option<String>,
    /// Public URL or path ending in "/" that maps to the output directory.
    /// Requests override it with the `$webui.assetBase` state member.
    pub asset_base: Option<String>,
    /// Module specifiers for custom elements without a usable sibling module,
    /// keyed by tag; written verbatim in `lazy.webui.js`.
    pub component_modules: Option<HashMap<String, String>>,
    /// Directory the generated modules will be written to. Relative module
    /// specifiers in `lazy.webui.js` start here; defaults to `appDir`.
    pub modules_out: Option<String>,
    /// Legal comment handling: "inline" (default) or "none".
    pub legal_comments: Option<String>,
    /// Minify component `.css` files and inline `<style>` tags during build.
    pub minify: Option<bool>,
    /// Design token theme: a JSON file path or npm package name.
    pub theme: Option<String>,
    /// Projection manifest paths.
    pub projection_manifests: Option<Vec<String>>,
    /// Inline manifest objects with their logical paths.
    pub projection_manifest_objects: Option<Vec<JsProjectionManifest>>,
    /// Preserve root `TemplateMeta.h` static HTML in initial `#webui-data`
    /// even for components proven SSR-only.
    pub keep_client_templates: Option<bool>,
    /// Emit an ahead-of-time JavaScript ESM SSR module (`jsSsr` and
    /// `jsSsrDeclaration`) directly from the compiled protocol in memory.
    pub emit_js_ssr: Option<bool>,
    /// Emit an ahead-of-time JavaScript ESM client template module (`jsClient`
    /// and `jsClientDeclaration`) directly from the compiled protocol in memory.
    pub emit_js_client: Option<bool>,
    /// Optional runtime import specifier override for `emitJsClient`
    /// (defaults to `"@microsoft/webui-framework/aot-runtime.js"`).
    pub js_client_runtime_specifier: Option<String>,
}
