// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Owned JavaScript values returned by or supplied to the compiler addon.

use std::collections::HashMap;

use napi::bindgen_prelude::{Buffer, Either};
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

/// One declarative CSS bundle tier.
#[derive(Default, Clone)]
#[napi(object)]
pub struct JsCssBundleTier {
    /// Stable tier name used to name the emitted chunk (`_tier-<name>`).
    pub name: String,
    /// Closure roots whose stylesheets belong to this tier.
    pub roots: Option<Vec<String>>,
    /// Explicit component tags to include in this tier.
    pub components: Option<Vec<String>>,
    /// Optional consuming-root allowlist for exclusive tier absorption.
    pub exclusive_to: Option<Vec<String>>,
}

/// Declarative multi-tier CSS bundling options.
#[derive(Default, Clone)]
#[napi(object)]
pub struct JsCssBundleOptions {
    /// Declarative named tiers evaluated in declaration order.
    pub tiers: Option<Vec<JsCssBundleTier>>,
    /// Prune superseded standalone per-component CSS files (default: `true`).
    pub prune_standalone: Option<bool>,
}

/// One bundled CSS chunk entry in [`JsCssManifest`].
#[napi(object)]
pub struct JsCssManifestChunk {
    /// Emitted Link-mode filename, or empty string for inline `Style` chunks.
    pub href: String,
    /// Ordered component tags merged into this chunk (in cascade order).
    pub members: Vec<String>,
    /// Declarative tier name if produced by a tier, or `None` otherwise.
    pub tier: Option<String>,
}

/// Structured manifest mapping logical CSS resources, bundled chunks, and
/// per-root closures to their emitted content-hashed CSS assets.
#[napi(object)]
pub struct JsCssManifest {
    /// Logical resource name (component tag or chunk name) -> emitted filename.
    pub logical_to_hashed: HashMap<String, String>,
    /// Bundled style chunks keyed by chunk name.
    pub chunks: HashMap<String, JsCssManifestChunk>,
    /// Ordered emitted stylesheet filenames (or logical resource names in
    /// inline Style/Module builds) per CSS tree root.
    pub route_closures: HashMap<String, Vec<String>>,
}

/// Explicit route-group assignment for opt-in protocol sharding.
#[derive(Default, Clone)]
#[napi(object)]
pub struct JsProtocolShardGroup {
    /// Unique lowercase ASCII shard slug (`shell`, `common`, `overlays` reserved).
    pub name: String,
    /// Route path prefixes assigned to this shard group.
    pub prefixes: Vec<String>,
    /// Optional explicit `<if lazy>` fragment IDs assigned to this group.
    pub lazy_regions: Option<Vec<String>>,
}

/// Opt-in build-time route-split protocol sharding configuration.
#[derive(Default, Clone)]
#[napi(object)]
pub struct JsProtocolShardOptions {
    /// Explicit route-group rules. When omitted, auto-partitions top-level route segments.
    pub route_groups: Option<Vec<JsProtocolShardGroup>>,
    /// Multi-group shared component strategy: `"common"` (default) or `"shell"`.
    pub shared_strategy: Option<String>,
    /// Split non-route shell `<if lazy>` overlays into an on-demand `overlays` shard (default: `true`).
    pub split_lazy_overlays: Option<bool>,
    /// Exact paths precompiled into `shards.json`'s `offlineRoutes` disk-precache recipes.
    pub offline_routes: Option<Vec<String>>,
    /// Output-relative POSIX subdirectory (default: `"protocol-shards"`).
    pub out_dir: Option<String>,
}

/// One emitted binary protocol shell artifact.
#[napi(object)]
pub struct JsProtocolArtifact {
    /// Output-root-relative POSIX path (e.g. `"protocol-shards/shell.<32-hex>.bin"`).
    pub href: String,
    /// Full `"mmh3-128:<32-hex>"` integrity digest of `bytes`.
    pub content_hash: String,
    /// Exact byte length of `bytes`.
    pub byte_length: u32,
    /// Complete binary payload including magic prefix.
    pub bytes: Buffer,
}

/// One independently loadable route-split protocol shard artifact.
#[napi(object)]
pub struct JsProtocolShardArtifact {
    /// Dense 1-based shard ID (`0` is reserved for shell).
    pub id: u32,
    /// Stable shard slug (e.g. `"common"`, `"mail"`, `"overlays"`).
    pub name: String,
    /// Output-root-relative POSIX path.
    pub href: String,
    /// Full `"mmh3-128:<32-hex>"` integrity digest of `bytes`.
    pub content_hash: String,
    /// Exact byte length of `bytes`.
    pub byte_length: u32,
    /// Prerequisite shard IDs in topological dependency order.
    pub depends_on: Vec<u32>,
    /// Number of fragment records owned by this shard.
    pub record_count: u32,
    /// Complete binary payload including magic prefix.
    pub bytes: Buffer,
}

/// Byte-level shell and shard breakdown report returned alongside `protocolShards`.
#[napi(object)]
pub struct JsProtocolShardsReport {
    pub monolithic_bytes: u32,
    pub shell_bytes: u32,
    pub shell_catalog_bytes: u32,
    pub shell_directory_bytes: u32,
    pub shell_bodies_bytes: u32,
    pub total_shard_bytes: u32,
    pub shard_sizes: HashMap<String, u32>,
}

/// Emitted route-split protocol shell, shard binaries, and `shards.json` manifest.
#[napi(object)]
pub struct JsProtocolShardsOutput {
    /// Validated output-relative POSIX subdirectory.
    pub out_dir: String,
    /// Global shell envelope artifact.
    pub shell: JsProtocolArtifact,
    /// Independently loadable shard binaries ordered by `id`.
    pub shards: Vec<JsProtocolShardArtifact>,
    /// Deterministic JSON content for `<outDir>/shards.json`.
    pub manifest_json: String,
    /// Byte-level shell/shard size breakdown report.
    pub report: JsProtocolShardsReport,
}

/// Result of a successful build operation.
#[napi(object)]
pub struct JsBuildResult {
    /// Serialized WUP2 protocol.
    pub protocol: Buffer,
    /// CSS files as alternating [filename, content, filename, content, ...].
    pub css_files: Vec<String>,
    /// Structured manifest mapping logical CSS resources, chunks, and closures
    /// to emitted filenames.
    pub css_manifest: JsCssManifest,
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
    /// TypeScript declarations (`*.ssr.d.mts`) matching the generated
    /// `js_ssr` module when `emitJsSsr: true` was requested.
    pub js_ssr_declaration: Option<String>,
    /// Startup entry module path (`"aot/entry.client.mjs"`) for `--plugin webui` builds.
    pub js_client_entry: Option<String>,
    /// Dynamic route-loader module path (`"aot/routes.client.mjs"`) for routed `--plugin webui` builds.
    pub js_client_routes_entry: Option<String>,
    /// Map from normalized route pattern to the ordered, deduplicated list of
    /// `aot/routes/<slug>.client.mjs` paths loaded for that route, encoded as
    /// `[[route_pattern, module_path_0, ...], ...]`.
    pub js_client_route_modules: Option<Vec<Vec<String>>>,
    /// Split AOT client ESM files and declarations as alternating
    /// `[path, content, path, content, ...]` for `--plugin webui` builds.
    pub js_client_files: Option<Vec<String>>,
    /// Non-fatal build advisories (plain text), e.g. CSS tokens used only with a
    /// literal `var()` fallback and absent from every theme.
    pub warnings: Vec<String>,
    /// Opt-in route-split protocol shell, shard binaries, and `shards.json` manifest.
    pub protocol_shards: Option<JsProtocolShardsOutput>,
    /// Serialized `webui::I18nManifest` JSON when the build contains `{{@key}}`
    /// localized messages, or `None` for non-localized builds.
    #[napi(js_name = "i18nManifestJson")]
    pub i18n_manifest_json: Option<String>,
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
    /// TypeScript declaration source (`*.ssr.d.mts`) for this server graph.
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
    /// Merge component stylesheets into shared bundled chunks, or configure
    /// declarative multi-tier bundling and standalone CSS pruning.
    ///
    /// Composes with `css`: bundling decides how stylesheets are grouped, `css`
    /// decides how they reach the page.
    pub css_bundle: Option<Either<bool, JsCssBundleOptions>>,
    /// Light-DOM style closure cascade order: `"pre-order"` (default) or
    /// `"post-order"` (dependencies before dependents).
    pub css_order: Option<String>,
    /// Opt-in build-time CSS `@layer` lowering order (lowest to highest
    /// priority). Sorts layered rules by declared layer order and specificity,
    /// and lowers selectors via `:where(...)`.
    pub lower_cascade_layers: Option<Vec<String>>,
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
    /// Optional runtime import specifier override for emitted split AOT client
    /// ES modules (defaults to `"@microsoft/webui-framework/aot-runtime.js"`).
    pub js_client_runtime_specifier: Option<String>,
    /// Emit opt-in route-split protocol shards (`shell.<hash>.bin`,
    /// `shard.<name>.<hash>.bin`, `shards.json`) alongside monolithic `protocol.bin`.
    pub protocol_shards: Option<Either<bool, JsProtocolShardOptions>>,
}
