// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Programmatic API for the WebUI build-time rendering framework.
//!
//! This crate provides the core build, render, and inspection APIs
//! that power the `webui` CLI, Node.js bindings, and WASM module.
//!
//! # Example
//!
//! ```rust,no_run
//! use webui::{build, BuildOptions};
//! use std::path::PathBuf;
//!
//! let result = build(BuildOptions {
//!     app_dir: PathBuf::from("./src"),
//!     ..BuildOptions::default()
//! }).unwrap();
//!
//! println!("Built {} fragments in {:?}", result.stats.fragment_count, result.stats.duration);
//! ```

mod attr_dedup;
pub mod capabilities;
mod chunk_groups;
mod chunking;
pub mod component_asset_output;
mod component_assets;
mod defined_tags;
mod error;
mod external_projection;
mod i18n;
mod lazy_defeats;
mod lazy_report;
mod lazy_scripts;
mod module_preload;
mod prepared_build;
mod projection;
pub mod protocol_shards;
pub mod runtime_features;
pub mod server;
mod source_projection;
pub mod streaming;
mod style_bundle;

pub use capabilities::{
    derive_required_capabilities, verify_retained_client_modules, verify_retained_runtime_features,
    RequiredCapabilities, RequiredStyleCapability,
};
pub use chunk_groups::{ChunkGroup, ChunkGroupComponent, ChunkGroupKind};
pub use component_assets::{render_component_assets, ComponentAssetFile, ComponentAssetGraph};
pub use error::WebUIError;
pub use external_projection::{compile_projection, ExternalProjection, ExternalProjectionError};
pub use i18n::{compile_locale, I18nManifest, I18N_MANIFEST_FILE};
pub use lazy_scripts::{GeneratedDeclaration, GeneratedModule, GeneratedSidecar};
pub use prepared_build::{prepare_build, PreparedBuild};
pub use protocol_shards::{
    partition_protocol, write_protocol_shards, OfflineRouteRecipe, ProtocolArtifact,
    ProtocolShardArtifact, ProtocolShardGroup, ProtocolShardOptions, ProtocolShardSharedStrategy,
    ProtocolShardsOutput, ProtocolShardsReport, RouteShardHint, DEFAULT_PROTOCOL_SHARDS_DIR,
};
pub use runtime_features::{
    derive_runtime_features, derive_runtime_features_for_entry, refine_runtime_features_for_source,
    runtime_defines, source_may_create_client_elements, FEATURE_ALL, FEATURE_CLIENT_MOUNT,
    FEATURE_CONDITIONS, FEATURE_FOR, FEATURE_FORMS, FEATURE_HYDRATE, FEATURE_LAZY,
    FEATURE_RAW_HTML, FEATURE_STREAMING, FEATURE_WORK_POLICY,
};
pub use source_projection::FULL_STATE_WARNING;
pub use webui_handler::lazy_packs::{
    LazyPackFile, LazyScript, LazyTrigger, LAZY_SCRIPTS_DECLARATION, LAZY_SCRIPTS_MODULE,
    PACK_OUTPUT_DIR,
};
pub use webui_parser::codes::LAZY_STATIC_IMPORT_DEFEAT;
pub use webui_parser::codes::NATIVE_CONTROL_ATTRIBUTE;
pub use webui_parser::codes::UNSUPPORTED_CONDITION_OPERATORS;
pub use webui_parser::component_modules::validate_component_module;
#[cfg(feature = "cli")]
#[doc(hidden)]
pub use webui_protocol::i18n::valid_locale as is_valid_i18n_locale;
pub use webui_protocol::{validate_asset_base, AssetBaseError, AssetBaseProblem};

#[cfg(test)]
extern crate self as webui;

// Re-export core types from downstream crates
pub use style_bundle::{CssBundleTier, CssManifest, CssManifestChunk};
pub use webui_codegen_js::{
    emit as emit_js_ssr, emit_client as emit_js_client,
    emit_declaration as emit_js_ssr_declaration, emit_from_bytes as emit_js_ssr_from_bytes,
    CodegenError, JsClientFile, JsClientOptions, JsClientOutput, JsSsrOptions, JsSsrPlugin,
    AOT_ENTRY_MODULE_PATH, AOT_ROUTES_MODULE_PATH, DEFAULT_CLIENT_ENTRY,
    DEFAULT_CLIENT_RUNTIME_SPECIFIER,
};
#[doc(hidden)]
pub use webui_handler::aot_runtime;
pub use webui_handler::route_handler::{
    encode_inventory, get_needed_components, parse_inventory, resolve_client_inventory,
};
#[doc(hidden)]
pub use webui_handler::serde_json_preserves_order;
pub use webui_handler::Result as HandlerResult;
pub use webui_handler::WebUIStateFacade as WebUIState;
pub use webui_handler::{
    collect_get_route_patterns, plugin::HandlerPlugin, render_mpa_head_tags,
    with_thread_local_tape, write_mpa_head_tags, BoundaryDescriptor, BoundaryInstanceId,
    BoundaryKey, BoundaryMode, FlushWriter, HandlerError, JsonTape, JsonTapeBuf,
    MpaNavigationConfig, OwnedJsonTape, PreparedLocalePack, Protocol, RenderOptions,
    ResponseWriter, SessionOptions, SpanInstanceId, SpeculationAction, SpeculationEagerness,
    StateArrayRef, StateKind, StateObject, StateObjectRef, StateRef, StateSeq, StateSource,
    StreamStatus, StreamStep, StreamingResponse, StreamingSession, StreamingState, TapeError,
    WebUIHandler,
};
#[doc(hidden)]
pub use webui_handler::{
    FieldTag, TypedAbsent, TypedField, TypedIterOutcome, TypedIterable, TypedLength, TypedMaybe,
};
pub use webui_parser::plugin::{ComponentTemplateArtifact, StateSurface};
pub use webui_parser::CssStrategy;
pub use webui_parser::DomStrategy;
pub use webui_parser::LegalComments;
pub use webui_parser::ParserError;
pub use webui_parser::ParserOptions;
pub use webui_parser::Plugin;
pub use webui_parser::DEFAULT_CSS_FILE_NAME_TEMPLATE;
pub use webui_parser::{
    compute_specificity, lower_cascade_layers, lower_cascade_layers_detailed, minify_css,
    minify_css_into, CommentRetention, CssMinifyOptions, LayerLowerError, LayerLowerOptions,
    LoweredCss, SelectorSpecificity,
};
pub use webui_parser::{
    AssetFileNameTemplate, AssetFileNameTemplateError, DEFAULT_ASSET_FILE_NAME_TEMPLATE,
};
pub use webui_parser::{CssFallbackChain, CssTokenAnalysis};
pub use webui_parser::{Diagnostic, Severity};
pub use webui_protocol::{StyleClosureOrder, WebUIProtocol};
pub use webui_tokens::{load_token_file, resolve_theme_path, TokenFile};

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use webui_discovery::{DiscoveryPlugin, FastDiscoveryPlugin, WebUIDiscoveryPlugin};
use webui_parser::plugin::fast_v2::FastV2ParserPlugin;
use webui_parser::plugin::fast_v3::FastV3ParserPlugin;
use webui_parser::plugin::webui::WebUIParserPlugin;
use webui_parser::plugin::ParserPluginArtifacts;
use webui_parser::HtmlParser;

/// Projection metadata validated once for reuse across many protocol builds.
#[derive(Debug, Clone)]
pub struct PreparedProjectionManifests {
    snapshot: std::sync::Arc<projection::ProjectionSnapshot>,
}

#[derive(Debug)]
enum ProjectionBarrierState {
    Waiting,
    Ready(PreparedProjectionManifests),
    Failed(String),
}

/// A reusable projection source that waits for an orchestrated client build.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct PendingProjectionManifests {
    state: std::sync::Arc<(std::sync::Mutex<ProjectionBarrierState>, std::sync::Condvar)>,
}

/// Completes a pending projection source exactly once.
#[doc(hidden)]
pub struct ProjectionManifestCompleter {
    state: std::sync::Arc<(std::sync::Mutex<ProjectionBarrierState>, std::sync::Condvar)>,
    completed: bool,
}

/// One projection manifest supplied to a build.
#[derive(Debug, Clone)]
pub enum ProjectionManifestSource {
    /// Read and validate a manifest from disk.
    Path(std::path::PathBuf),
    /// Validate an already parsed/transported manifest JSON object.
    ///
    /// `manifest_path` is its logical disk location and anchors the manifest's
    /// relative `root` plus stale input/output checks.
    Inline {
        /// Logical path the manifest would occupy on disk.
        manifest_path: std::path::PathBuf,
        /// Canonical manifest JSON.
        json: String,
    },
    /// Reuse metadata that has already passed schema, hash, merge, and stale
    /// validation.
    Prepared(PreparedProjectionManifests),
    /// Wait for an orchestrator to validate the completed client bundle.
    #[doc(hidden)]
    Pending(PendingProjectionManifests),
}

impl From<std::path::PathBuf> for ProjectionManifestSource {
    fn from(path: std::path::PathBuf) -> Self {
        Self::Path(path)
    }
}

/// Validate and merge projection sources once for repeated builds.
///
/// This is intended for orchestrators such as `webui-press` that build many
/// page protocols against one completed client bundle.
pub fn prepare_projection_manifests(
    sources: &[ProjectionManifestSource],
) -> Result<PreparedProjectionManifests, WebUIError> {
    let snapshot = projection::load_and_merge(sources)?
        .unwrap_or_else(|| std::sync::Arc::new(projection::ProjectionSnapshot::default()));
    Ok(PreparedProjectionManifests { snapshot })
}

/// Resolve preload hints for compiler-generated entries using exact output
/// identities and host-provided served URLs.
///
/// This is an internal orchestration hook for hosts such as `webui-press`.
/// Resolution consumes the manifest's pre-sorted closures and performs no
/// graph traversal or sorting.
#[doc(hidden)]
#[must_use]
pub fn resolve_generated_module_preloads(
    projection: &PreparedProjectionManifests,
    existing_hrefs: &[String],
    entry_outputs: &[&Path],
    output_urls: &std::collections::BTreeMap<std::path::PathBuf, String>,
) -> (Vec<String>, Vec<Diagnostic>) {
    let mut resolved = module_preload::resolve_exact(
        &projection.snapshot.entry_closures,
        existing_hrefs,
        entry_outputs,
        output_urls,
    );
    (
        std::mem::take(&mut resolved.hrefs),
        std::mem::take(&mut resolved.warnings),
    )
}

/// Return the exact physical outputs needed to map generated preload URLs.
#[doc(hidden)]
#[must_use]
pub fn generated_module_preload_outputs(
    projection: &PreparedProjectionManifests,
    entry_outputs: &[&Path],
) -> Vec<std::path::PathBuf> {
    module_preload::exact_output_identities(&projection.snapshot.entry_closures, entry_outputs)
}

/// Create a pending projection source and its one-shot completer.
#[doc(hidden)]
#[must_use]
pub fn projection_manifest_barrier() -> (ProjectionManifestSource, ProjectionManifestCompleter) {
    let state = std::sync::Arc::new((
        std::sync::Mutex::new(ProjectionBarrierState::Waiting),
        std::sync::Condvar::new(),
    ));
    (
        ProjectionManifestSource::Pending(PendingProjectionManifests {
            state: std::sync::Arc::clone(&state),
        }),
        ProjectionManifestCompleter {
            state,
            completed: false,
        },
    )
}

impl PendingProjectionManifests {
    fn wait(&self) -> Result<PreparedProjectionManifests, WebUIError> {
        let (lock, ready) = self.state.as_ref();
        let mut state = lock.lock().map_err(|_| {
            WebUIError::InvalidBuildOptions("projection synchronization lock poisoned".to_string())
        })?;
        loop {
            match &*state {
                ProjectionBarrierState::Waiting => {
                    state = ready.wait(state).map_err(|_| {
                        WebUIError::InvalidBuildOptions(
                            "projection synchronization lock poisoned".to_string(),
                        )
                    })?;
                }
                ProjectionBarrierState::Ready(projection) => {
                    return Ok(projection.clone());
                }
                ProjectionBarrierState::Failed(message) => {
                    return Err(WebUIError::InvalidBuildOptions(message.clone()));
                }
            }
        }
    }
}

impl ProjectionManifestCompleter {
    /// Wake waiting builds with validated metadata or a producer failure.
    pub fn complete(mut self, result: std::result::Result<PreparedProjectionManifests, String>) {
        let (lock, ready) = self.state.as_ref();
        if let Ok(mut state) = lock.lock() {
            *state = match result {
                Ok(projection) => ProjectionBarrierState::Ready(projection),
                Err(message) => ProjectionBarrierState::Failed(message),
            };
            self.completed = true;
            ready.notify_all();
        }
    }
}

impl Drop for ProjectionManifestCompleter {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let (lock, ready) = self.state.as_ref();
        if let Ok(mut state) = lock.lock() {
            *state = ProjectionBarrierState::Failed(
                "projection producer terminated before completing metadata".to_string(),
            );
            ready.notify_all();
        }
    }
}

/// Options for building a WebUI application.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    /// Path to the application folder containing templates.
    pub app_dir: std::path::PathBuf,
    /// Entry HTML file name (e.g., `"index.html"`).
    pub entry: String,
    /// CSS delivery strategy for component stylesheets.
    pub css: CssStrategy,
    /// Fallback DOM strategy for components without an authored Shadow root.
    pub dom: DomStrategy,
    /// Whether to merge component stylesheets into bundled chunks.
    ///
    /// Composes with [`BuildOptions::css`] instead of replacing it: bundling
    /// decides how stylesheets are grouped, the strategy decides how they reach
    /// the page. Stylesheets reached from more than one CSS tree are split into
    /// their own chunk so they are downloaded and cached once.
    pub css_bundle: bool,
    /// Declarative named CSS bundle tiers evaluated in declaration order.
    ///
    /// Setting a non-empty tier list enables CSS bundling automatically.
    pub css_bundle_tiers: Vec<CssBundleTier>,
    /// Prune standalone per-component Link CSS files that are completely
    /// absorbed into bundled chunks (default: `true`).
    ///
    /// Set to `false` to retain standalone fallback files alongside bundled
    /// chunks. Files referenced by [`BuildOptions::component_asset_roots`] are
    /// always retained.
    pub prune_standalone_css: bool,
    /// Cascade order used when constructing Light-DOM style closures.
    ///
    /// Defaults to [`StyleClosureOrder::PreOrder`]. Set to
    /// [`StyleClosureOrder::PostOrder`] to emit shared leaves/primitives before
    /// enclosing components so higher-level components naturally override them
    /// in Light DOM without relying on `@layer`.
    pub css_order: StyleClosureOrder,
    /// Opt-in build-time CSS `@layer` lowering order (lowest to highest
    /// priority).
    ///
    /// When non-empty, `@layer` statements and blocks are validated against
    /// this order, sorted by `(layer_rank, specificity, source_order)`, and
    /// lowered via `:where(...)` so zero `@layer` blocks ship to the browser.
    pub lower_cascade_layers: Vec<String>,
    /// Framework plugin to load.
    pub plugin: Option<Plugin>,
    /// Additional component sources (npm packages or local paths).
    pub components: Vec<String>,
    /// Additional root components to compile for static component asset emission.
    ///
    /// These roots are parsed into the protocol so their templates, styles, and
    /// dependency closures can be emitted later, but they are not connected to
    /// the entry fragment and therefore are not rendered during initial SSR.
    pub component_asset_roots: Vec<String>,
    /// Whether to produce [`BuildResult::metafile`].
    ///
    /// The metafile describes the component asset graph in esbuild's
    /// `inputs`/`outputs` format and lists every lazy-region pack with its
    /// region, owner, trigger, raw and brotli sizes, hash, scripts, and
    /// [`LazyPackFile::stylesheets`]. It is produced only when the build emits
    /// component assets or lazy packs. Brotli sizes are measured, at quality
    /// 11, only when this is set.
    pub metafile: bool,
    /// Emitted Link-mode CSS filename template using `[name]`, `[hash]`, and `[ext]`.
    pub css_file_name_template: String,
    /// Default public URL or path for the output directory, ending in `/`.
    ///
    /// Build output stays base-relative either way: stylesheet hrefs are
    /// emitted file names and lazy pack paths are under [`PACK_OUTPUT_DIR`].
    /// The base is stored in the protocol; the handler prefixes compiler-emitted
    /// stylesheet links with it and passes it to the browser, in a
    /// `<meta name="webui-asset-base">` tag and the bootstrap data. Module
    /// preload hints keep their paths, because they name the application's own
    /// scripts. A request can override the base with the reserved
    /// `$webui.assetBase` state member. Validated by [`validate_asset_base`].
    pub asset_base: Option<String>,
    /// Module specifiers for custom elements, keyed by tag.
    ///
    /// The generated [`LAZY_SCRIPTS_MODULE`] imports a scripted component that
    /// a lazy region introduces from its discovered `.ts` or `.js` sibling. A
    /// mapping overrides that module, or supplies one for packages without a
    /// usable sibling; it is written verbatim, so use a package specifier or a
    /// path relative to [`BuildOptions::modules_out`]. Tags must be custom
    /// element names and specifiers must not contain whitespace, quotes, or
    /// backslashes. A mapping for a tag no component uses is a warning.
    pub component_modules: BTreeMap<String, String>,
    /// Directory that receives generated modules for the application bundler:
    /// component asset inputs, [`LAZY_SCRIPTS_MODULE`], and its
    /// [`LAZY_SCRIPTS_DECLARATION`].
    ///
    /// Relative module specifiers in the generated module start here.
    /// [`build`] writes nothing, so when this is `None` they are relative to
    /// [`BuildOptions::app_dir`]. [`build_to_disk`] defaults it to its output
    /// directory. Relative paths resolve against the current directory.
    pub modules_out: Option<PathBuf>,
    /// Legal comment preservation strategy.
    pub legal_comments: LegalComments,
    /// Minify component `.css` files and inline `<style>` tags during build.
    pub minify: bool,
    /// Optional loaded design-token theme used to validate discovered CSS tokens.
    ///
    /// When present, every discovered CSS token that remains unresolved after
    /// local and ancestor CSS definitions are removed must exist in every theme,
    /// unless the `var()` usage supplies a literal CSS fallback (e.g.
    /// `var(--x, 16px)`), which provides its own value. Missing required tokens
    /// fail the build as parser diagnostics.
    pub theme: Option<TokenFile>,
    /// Optional browser-build proof. By default the WebUI plugin
    /// derives state surfaces directly from discovered component source.
    ///
    /// When non-empty, every manifest is loaded, hash-validated against the
    /// files it declares, merged by component tag, and used to narrow each
    /// scripted component that is actually compiled into the protocol down to
    /// an exact hydration/navigation key surface. Every such scripted
    /// component must have exactly one manifest entry, or the build fails
    /// with [`WebUIError::Projection`] (`PROJ-B001`). Supplying manifests with
    /// a `plugin` other than [`Plugin::WebUI`] fails the build immediately
    /// (`PROJ-B002`): only the WebUI plugin produces protocol fields
    /// compatible with per-component key encoding.
    ///
    /// Manifests are read only at build time. The runtime handler never
    /// opens a manifest file; the compiled protocol is fully self-contained.
    pub projection_manifests: Vec<ProjectionManifestSource>,
    /// Keep root `TemplateMeta.h` static HTML in initial `#webui-data` and
    /// streaming checkpoints even for components proven SSR-only.
    ///
    /// Opt-out for hosts that imperatively instantiate SSR-only components via
    /// `document.createElement()` on the client.
    pub keep_client_templates: bool,
    /// Optional runtime import specifier override for emitted split AOT client
    /// ES modules (defaults to [`DEFAULT_CLIENT_RUNTIME_SPECIFIER`]).
    pub js_client_runtime_specifier: Option<String>,
    /// Optional opt-in route-split protocol sharding configuration.
    ///
    /// When `Some`, emits a versioned `ProtocolShell`, independently loadable
    /// `ProtocolShard` binaries, and `shards.json` alongside monolithic
    /// `protocol.bin` from the exact same finalized protocol.
    pub protocol_shards: Option<ProtocolShardOptions>,
}

impl BuildOptions {
    /// Whether CSS bundling is enabled via [`Self::css_bundle`] or declarative
    /// [`Self::css_bundle_tiers`].
    #[must_use]
    pub fn is_css_bundle_enabled(&self) -> bool {
        self.css_bundle || !self.css_bundle_tiers.is_empty()
    }
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            app_dir: std::path::PathBuf::from("."),
            entry: "index.html".to_string(),
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            css_bundle_tiers: Vec::new(),
            prune_standalone_css: true,
            css_order: StyleClosureOrder::PreOrder,
            lower_cascade_layers: Vec::new(),
            plugin: None,
            components: Vec::new(),
            component_asset_roots: Vec::new(),
            metafile: false,
            css_file_name_template: DEFAULT_CSS_FILE_NAME_TEMPLATE.to_string(),
            asset_base: None,
            component_modules: BTreeMap::new(),
            modules_out: None,
            legal_comments: LegalComments::default(),
            minify: false,
            theme: None,
            projection_manifests: Vec::new(),
            keep_client_templates: false,
            js_client_runtime_specifier: None,
            protocol_shards: None,
        }
    }
}

/// Statistics about a completed build.
#[derive(Debug, Clone)]
pub struct BuildStats {
    /// Total wall-clock build time.
    pub duration: std::time::Duration,
    /// Total number of protocol fragments.
    pub fragment_count: usize,
    /// Number of registered components.
    pub component_count: usize,
    /// Number of CSS files produced.
    pub css_file_count: usize,
    /// Size of the serialized protocol in bytes.
    pub protocol_size_bytes: usize,
    /// Number of unique CSS tokens discovered.
    pub token_count: usize,
}

/// Result of a successful build.
#[derive(Debug)]
pub struct BuildResult {
    /// The compiled WebUI protocol.
    pub protocol: WebUIProtocol,
    /// Serialized WUP2 protocol bytes.
    pub protocol_bytes: Vec<u8>,
    /// Language-neutral resource contracts for [`compile_locale`], only for
    /// templates with localization markers.
    pub i18n_manifest: Option<I18nManifest>,
    /// Component CSS files: `(filename, content)` — only components referenced in the protocol.
    pub css_files: Vec<(String, String)>,
    /// Structured manifest mapping logical CSS resources, bundled chunks, and
    /// per-root closures to their emitted content-hashed filenames.
    pub css_manifest: CssManifest,
    /// Static component asset files: `(filename, ESM module content)`.
    ///
    /// Populated when [`BuildOptions::component_asset_roots`] is non-empty.
    pub component_asset_files: Vec<ComponentAssetFile>,
    /// Build metafile JSON, when [`BuildOptions::metafile`] is set and the
    /// build emits component assets or lazy packs.
    ///
    /// Top-level `inputs` and `outputs` describe the component asset graph in
    /// esbuild's format; `lazyPacks` lists every lazy-region pack, sorted by
    /// path.
    pub metafile: Option<String>,
    /// Immutable lazy-region template packs, written under [`PACK_OUTPUT_DIR`].
    pub lazy_pack_files: Vec<LazyPackFile>,
    /// Generated [`LAZY_SCRIPTS_MODULE`], present when the build has lazy
    /// regions, with its [`LAZY_SCRIPTS_DECLARATION`] in
    /// [`GeneratedModule::declaration`].
    ///
    /// It registers a dynamic import for each scripted component a region
    /// introduces. Write both files to [`BuildOptions::modules_out`] and import
    /// the module from the application entry through the bundler.
    pub lazy_scripts_module: Option<GeneratedModule>,
    /// Bundler-agnostic route and lazy-pack component groups derived from the
    /// compiled fragment graph without crossing `<if lazy>` boundaries.
    pub chunk_groups: Vec<ChunkGroup>,
    /// Derived browser runtime feature bitmask (`__WEBUI_FEATURES__`) for
    /// dead-code elimination in client bundlers.
    pub runtime_features: u32,
    /// Exact opt-in browser runtime capabilities required by this protocol.
    pub required_capabilities: RequiredCapabilities,
    /// Split AOT JavaScript ESM client module graph (`aot/entry.client.mjs`,
    /// `aot/components/<tag>.client.mjs`, `aot/styles/<id>.client.mjs`,
    /// optional `aot/lazy/*.client.mjs`, and optional `aot/routes/*.client.mjs`).
    /// Emitted automatically whenever `plugin == Some(Plugin::WebUI)`.
    pub js_client_output: Option<JsClientOutput>,
    /// Component client template payloads.
    /// Includes templates for all components encountered during parsing,
    /// including route-referenced components.
    pub component_templates: Vec<ComponentTemplateArtifact>,
    /// Finalized build-time template metadata JSON for lazy `<if lazy>` client
    /// fragments, kept in memory for build-time inspection after `template_json`
    /// is stripped from `protocol` / `protocol.bin`. Never serialized.
    pub(crate) client_fragment_templates: BTreeMap<String, String>,
    /// Non-fatal build advisories as warning-severity [`Diagnostic`]s.
    ///
    /// Includes parser advisories and CSS token warnings. Carries the same
    /// structured location/snippet/`help:` data as errors; the entry point
    /// decides how to present (and color) them.
    pub warnings: Vec<Diagnostic>,
    /// Emitted route-split protocol shell, shard binaries, and `shards.json`
    /// manifest when [`BuildOptions::protocol_shards`] was enabled.
    pub protocol_shards: Option<ProtocolShardsOutput>,
    /// Build statistics.
    pub stats: BuildStats,
}

impl BuildResult {
    /// Look up the finalized build-time client template metadata JSON for `id`
    /// (component tag or lazy fragment ID).
    ///
    /// For `--plugin webui`, `template_json` is stripped out of `protocol` /
    /// `protocol.bin` once AOT client JS is emitted; this accessor reads the
    /// in-memory `component_templates` build artifact.
    #[must_use]
    pub fn component_template_json(&self, id: &str) -> Option<&str> {
        self.component_templates
            .iter()
            .find(|artifact| artifact.tag_name == id && !artifact.template_json.is_empty())
            .map(|artifact| artifact.template_json.as_str())
            .or_else(|| self.client_fragment_templates.get(id).map(String::as_str))
    }
}

/// Reject an invalid build-default asset base before any build work.
#[cold]
#[inline(never)]
fn invalid_asset_base_option(error: AssetBaseError) -> WebUIError {
    WebUIError::InvalidBuildOptions(error.to_string())
}

/// Build a WebUI application from an app directory.
///
/// Parses templates, discovers components, and produces a compiled protocol
/// with build statistics. Nothing is written to disk; module specifiers in
/// [`BuildResult::lazy_scripts_module`] are relative to
/// [`BuildOptions::modules_out`], or to [`BuildOptions::app_dir`] without one.
///
/// # Errors
///
/// Returns [`WebUIError`] if the app directory is invalid, templates fail
/// to parse, theme tokens are incomplete, a component module mapping is
/// invalid, or the protocol cannot be serialized.
#[must_use = "BuildResult contains the compiled protocol and statistics"]
pub fn build(options: BuildOptions) -> Result<BuildResult, WebUIError> {
    prepared_build::prepare_build_for_build(options)?.finish(Vec::new())
}

/// Build a WebUI application and write output files to disk.
///
/// Writes `protocol.bin`, any external CSS files, and lazy-region packs to
/// `out_dir`, and static component assets, [`LAZY_SCRIPTS_MODULE`], and
/// [`LAZY_SCRIPTS_DECLARATION`] to [`BuildOptions::modules_out`], which
/// defaults to `out_dir`.
/// Creates the directories if they do not exist. Component dependencies
/// publish before roots, unchanged generated modules keep their modification
/// times, and existing files outside the current build are left alone.
///
/// # Errors
///
/// Returns [`WebUIError`] on build failure or if output files cannot be written.
pub fn build_to_disk(mut options: BuildOptions, out_dir: &Path) -> Result<BuildStats, WebUIError> {
    let modules_dir = options
        .modules_out
        .get_or_insert_with(|| out_dir.to_path_buf())
        .clone();
    let result = build(options)?;
    validate_output_file_names(OsStr::new("protocol.bin"), &result)?;

    fs::create_dir_all(out_dir).map_err(|source| WebUIError::Io {
        context: format!("Failed to create {}", out_dir.display()),
        source,
    })?;

    fs::write(out_dir.join("protocol.bin"), &result.protocol_bytes).map_err(|source| {
        WebUIError::Io {
            context: format!("Failed to write protocol.bin to {}", out_dir.display()),
            source,
        }
    })?;
    if let Some(manifest) = &result.i18n_manifest {
        manifest.write_to(out_dir)?;
    }

    for (name, content) in &result.css_files {
        fs::write(out_dir.join(name), content).map_err(|source| WebUIError::Io {
            context: format!("Failed to write {name} to {}", out_dir.display()),
            source,
        })?;
    }
    if !result.component_asset_files.is_empty() || result.lazy_scripts_module.is_some() {
        component_asset_output::publish_modules_with(
            &modules_dir,
            &result.component_asset_files,
            result.lazy_scripts_module.as_slice(),
            || Ok(()),
        )?;
    }
    if let Some(client_out) = result.js_client_output.as_ref() {
        write_js_client_files(&modules_dir, client_out)?;
    }
    write_lazy_packs(out_dir, &result.lazy_pack_files)?;
    if let Some(shards) = result.protocol_shards.as_ref() {
        write_protocol_shards(out_dir, shards)?;
    }

    Ok(result.stats)
}

/// Write split AOT JavaScript ESM client modules (`aot/*.client.mjs` + `.d.mts`)
/// into `modules_dir`, creating parent directories and preserving modification
/// times for unchanged files.
///
/// # Errors
///
/// Returns [`WebUIError::Io`] when a directory or file cannot be written.
pub fn write_js_client_files(
    modules_dir: &Path,
    output: &JsClientOutput,
) -> Result<(), WebUIError> {
    for file in &output.files {
        let dest = modules_dir.join(&file.path);
        if fs::read(&dest).is_ok_and(|existing| existing == file.content.as_bytes()) {
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|source| WebUIError::Io {
                context: format!("Failed to create {}", parent.display()),
                source,
            })?;
        }
        fs::write(&dest, &file.content).map_err(|source| WebUIError::Io {
            context: format!("Failed to write {}", dest.display()),
            source,
        })?;
    }
    Ok(())
}

/// Write content-addressed lazy-region packs under [`PACK_OUTPUT_DIR`].
///
/// Existing packs are left in place so documents from an earlier deployment
/// can still load the packs they reference.
///
/// # Errors
///
/// Returns [`WebUIError::Io`] when the pack directory or a file cannot be written.
pub fn write_lazy_packs(out_dir: &Path, packs: &[LazyPackFile]) -> Result<(), WebUIError> {
    if packs.is_empty() {
        return Ok(());
    }
    let directory = out_dir.join(PACK_OUTPUT_DIR);
    fs::create_dir_all(&directory).map_err(|source| WebUIError::Io {
        context: format!("Failed to create {}", directory.display()),
        source,
    })?;
    for pack in packs {
        let path = directory.join(&pack.file_name);
        if fs::read(&path).is_ok_and(|existing| existing == pack.content.as_bytes()) {
            continue;
        }
        fs::write(&path, &pack.content).map_err(|source| WebUIError::Io {
            context: format!("Failed to write lazy pack {}", path.display()),
            source,
        })?;
    }
    Ok(())
}

/// Inspect a compiled WebUI protocol file and return its JSON representation.
pub fn inspect(protocol_path: &Path) -> Result<String, WebUIError> {
    let bytes = fs::read(protocol_path).map_err(|source| WebUIError::Io {
        context: format!("Failed to read {}", protocol_path.display()),
        source,
    })?;
    inspect_bytes(&bytes)
}

/// Inspect raw protocol bytes and return their JSON representation.
pub fn inspect_bytes(protocol_bytes: &[u8]) -> Result<String, WebUIError> {
    let protocol = WebUIProtocol::from_bytes(protocol_bytes)?;
    protocol
        .to_json_pretty()
        .map_err(|e| WebUIError::Serialization(e.to_string()))
}

/// Retained in-memory template/component snapshot from initial discovery so
/// late projection-manifest collision replanning in `PreparedBuild::finish`
/// never re-reads mutated or removed files from disk.
#[derive(Clone)]
pub(crate) struct PreparedSources {
    pub(crate) entry_html: String,
    pub(crate) components: Vec<PreparedComponentSource>,
    pub(crate) scanned_local_owned: Vec<String>,
    pub(crate) local_scan_error: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedComponentSource {
    pub(crate) tag_name: String,
    pub(crate) source: String,
    pub(crate) html_content: String,
    pub(crate) css_content: Option<String>,
    pub(crate) css_strategy: Option<webui_parser::CssStrategy>,
    pub(crate) is_client_owned: bool,
    pub(crate) script_path: Option<PathBuf>,
}

/// Internal intermediate build output before stats are computed.
struct RawBuildOutput {
    protocol: WebUIProtocol,
    server_messages: webui_protocol::i18n::MessageScope,
    /// Build-time compiled template metadata JSON keyed by component tag and
    /// lazy fragment ID. Kept in memory for AOT JS client codegen, lazy-pack
    /// emission, and build-time inspection; never serialized into `protocol.bin`.
    template_jsons: std::collections::HashMap<String, String>,
    /// Unpruned protocol snapshot retained only when `--emit-component-assets`
    /// roots are configured so AOT client codegen emits `aot/components/<tag>.client.mjs`
    /// for asset-only roots with the main protocol's `buildId` while keeping
    /// `protocol.bin` pruned to the SSR entry closure.
    unpruned_asset_protocol: Option<WebUIProtocol>,
    css_files: Vec<(String, String)>,
    css_manifest: CssManifest,
    component_asset_files: Vec<ComponentAssetFile>,
    /// Component asset half of the metafile, when requested and assets exist.
    asset_metafile: Option<component_assets::AssetGraphMetafile>,
    /// Source modules selected by discovery for compiled client components.
    component_scripts: lazy_scripts::ComponentScripts,
    component_templates: Vec<ComponentTemplateArtifact>,
    runtime_features: u32,
    required_capabilities: RequiredCapabilities,
    warnings: Vec<Diagnostic>,
    fragment_count: usize,
    component_count: usize,
    token_count: usize,
    module_entry_srcs: Vec<String>,
    all_module_entry_srcs: Vec<String>,
    inlined_leaf_tags: HashSet<String>,
    inlined_fragment_tags: HashSet<String>,
    ownership_scan_error: Option<String>,
    retained_sources: Option<PreparedSources>,
    /// Validated projection snapshot and physical artifact inventory loaded
    /// before template parsing so compile-time inlining and finalization
    /// always share one ownership snapshot while still re-checking artifact
    /// bytes at finalization.
    preloaded_projection: Option<projection::PreloadedProjection>,
}

struct InliningSetup {
    preloaded: Option<projection::PreloadedProjection>,
    scanned_local_owned: Vec<String>,
    local_scan_error: Option<String>,
    ownership_scan_error: Option<String>,
}

#[cold]
#[inline(never)]
pub(crate) fn unverified_inline_fragment_ownership_error(
    tags: &HashSet<String>,
    reason: &str,
) -> WebUIError {
    let mut sorted: Vec<&str> = tags.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    WebUIError::InvalidBuildOptions(format!(
        "cannot verify scriptless ownership for `<template w-inline>` fragment(s) ({}) because ownership scanning was incomplete ({reason}); supply a projection manifest from your bundler, or resolve the reported dynamic registration/loader, missing package entry, or unmapped script URL",
        sorted.join(", ")
    ))
}

fn configure_inlining_and_preload_projection(
    parser: &mut HtmlParser,
    options: &BuildOptions,
    allow_late_manifests: bool,
    extra_client_owned: &[String],
    retained_scan: Option<(&[String], Option<&str>)>,
) -> Result<InliningSetup, WebUIError> {
    // Pending barriers only block preparation-time inlining; during `finish()`
    // replanning (`retained_scan.is_some()`), all manifests have already been
    // resolved into `extra_client_owned`.
    let has_pending_barrier = retained_scan.is_none()
        && options
            .projection_manifests
            .iter()
            .any(|source| matches!(source, ProjectionManifestSource::Pending(_)));
    // Split `prepare_build()` defers loading `projection_manifests` until
    // `finish()` because the bundler may not have written or updated those
    // manifest paths yet. One-shot `build()` (`!allow_late_manifests`) still
    // preloads them up front to share one validated snapshot.
    let preloaded = if retained_scan.is_none()
        && !allow_late_manifests
        && options.plugin == Some(Plugin::WebUI)
        && !has_pending_barrier
        && !options.projection_manifests.is_empty()
    {
        projection::load_and_merge_preloaded(&options.projection_manifests)?
    } else {
        None
    };

    let mut external_client_owned: Vec<String> = preloaded
        .as_ref()
        .map(|loaded| loaded.snapshot.components.keys().cloned().collect())
        .unwrap_or_default();
    external_client_owned.extend(options.component_modules.keys().cloned());
    external_client_owned.extend(extra_client_owned.iter().cloned());

    // Scan local JS/TS modules for non-sibling `.define('tag')` registrations
    // whenever no complete up-front projection manifest is pinned, so both
    // split `prepare_build()` leaf inlining and one-shot `<template w-inline>`
    // script-ownership checks see shared-module classes. When replanning from
    // retained sources after a late-manifest collision, union the originally
    // scanned local tags with `extra_client_owned` rather than dropping them.
    let (scanned_local_owned, local_scan_error) =
        if let Some((saved_tags, saved_err)) = retained_scan {
            external_client_owned.extend(saved_tags.iter().cloned());
            (saved_tags.to_vec(), saved_err.map(str::to_owned))
        } else if options.plugin == Some(Plugin::WebUI) && preloaded.is_none() {
            let scan_ctx = defined_tags::ScanContext {
                app_dir: &options.app_dir,
                entry: &options.entry,
                component_sources: &options.components,
                modules_out: options.modules_out.as_deref(),
                component_asset_roots: &options.component_asset_roots,
                component_modules: &options.component_modules,
                asset_base: options.asset_base.as_deref(),
            };
            match defined_tags::scan_local_defined_tags(&scan_ctx) {
                Ok(local_defined) => {
                    external_client_owned.extend(local_defined.iter().cloned());
                    (local_defined, None)
                }
                Err(reason) => (Vec::new(), Some(reason)),
            }
        } else {
            (Vec::new(), None)
        };

    let ownership_scan_error = if preloaded.is_some() {
        None
    } else {
        local_scan_error.clone()
    };
    let can_inline_leaves = options.plugin == Some(Plugin::WebUI)
        && !options.keep_client_templates
        && !has_pending_barrier
        && ownership_scan_error.is_none();

    if !external_client_owned.is_empty() {
        external_client_owned.sort_unstable();
        external_client_owned.dedup();
        parser.set_external_client_owned_tags(external_client_owned);
    }
    parser.set_allow_late_manifests(allow_late_manifests);
    parser.set_inline_scriptless_light_dom(can_inline_leaves);
    Ok(InliningSetup {
        preloaded,
        scanned_local_owned,
        local_scan_error,
        ownership_scan_error,
    })
}

/// Internal build logic shared by `build()` and `prepare_build()`.
fn build_protocol_inner(
    options: &BuildOptions,
    allow_late_manifests: bool,
) -> Result<RawBuildOutput, WebUIError> {
    build_protocol_inner_with_sources(options, allow_late_manifests, &[], None)
}

pub(crate) fn build_protocol_from_retained_sources(
    options: &BuildOptions,
    allow_late_manifests: bool,
    extra_client_owned: &[String],
    retained: PreparedSources,
) -> Result<RawBuildOutput, WebUIError> {
    build_protocol_inner_with_sources(
        options,
        allow_late_manifests,
        extra_client_owned,
        Some(retained),
    )
}

fn build_protocol_inner_with_sources(
    options: &BuildOptions,
    allow_late_manifests: bool,
    extra_client_owned: &[String],
    retained_input: Option<PreparedSources>,
) -> Result<RawBuildOutput, WebUIError> {
    let projection_enabled = !options.projection_manifests.is_empty();
    if projection_enabled && options.plugin != Some(Plugin::WebUI) {
        return Err(projection::incompatible_plugin_error());
    }
    if !options.component_asset_roots.is_empty() && options.plugin != Some(Plugin::WebUI) {
        return Err(WebUIError::InvalidBuildOptions(
            "component assets require --plugin webui because generated entries use the WebUI Framework registration runtime"
                .to_string(),
        ));
    }
    if options.is_css_bundle_enabled() && options.css == CssStrategy::Module {
        return Err(css_bundle_module_error());
    }
    let parser_options = ParserOptions::try_new(
        options.css,
        options.dom,
        &options.css_file_name_template,
        options.legal_comments,
    )
    .map_err(|e| WebUIError::InvalidBuildOptions(e.to_string()))?
    .with_minify(options.minify);
    let css_link_options = parser_options.css_link_options.clone();

    let mut parser = match options.plugin {
        Some(Plugin::Fast | Plugin::FastV2) => {
            HtmlParser::with_plugin_options(Box::new(FastV2ParserPlugin::new()), parser_options)
        }
        Some(Plugin::FastV3) => {
            HtmlParser::with_plugin_options(Box::new(FastV3ParserPlugin::new()), parser_options)
        }
        Some(Plugin::WebUI) => {
            HtmlParser::with_plugin_options(Box::new(WebUIParserPlugin::new()), parser_options)
        }
        None => HtmlParser::with_options(parser_options),
    };
    if !options.component_asset_roots.is_empty() {
        parser.set_component_asset_roots(&options.component_asset_roots);
    }
    let retained_scan = retained_input.as_ref().map(|snapshot| {
        (
            snapshot.scanned_local_owned.as_slice(),
            snapshot.local_scan_error.as_deref(),
        )
    });
    let InliningSetup {
        preloaded: preloaded_projection,
        scanned_local_owned,
        local_scan_error,
        ownership_scan_error,
    } = configure_inlining_and_preload_projection(
        &mut parser,
        options,
        allow_late_manifests,
        extra_client_owned,
        retained_scan,
    )?;
    let discovery_plugin: Box<dyn DiscoveryPlugin> = match options.plugin {
        Some(Plugin::Fast | Plugin::FastV2 | Plugin::FastV3) => {
            Box::new(FastDiscoveryPlugin::new())
        }
        Some(Plugin::WebUI) | None => Box::new(WebUIDiscoveryPlugin::new()),
    };

    let (html_content, retained_sources) = if let Some(snapshot) = retained_input {
        for component in &snapshot.components {
            parser
                .component_registry_mut()
                .register_component_with_css_strategy(
                    webui_parser::ComponentRegistration {
                        tag_name: &component.tag_name,
                        html_content: &component.html_content,
                        css_content: component.css_content.as_deref(),
                        is_client_owned: component.is_client_owned,
                        script_path: component.script_path.as_deref(),
                    },
                    component.css_strategy,
                )
                .map_err(|source| WebUIError::ComponentRegistration {
                    context: format!(
                        "Failed to register component '{}' from {}",
                        component.tag_name, component.source
                    ),
                    source,
                })?;
        }
        (snapshot.entry_html.clone(), Some(snapshot))
    } else {
        let mut captured_components: Vec<PreparedComponentSource> = Vec::new();
        let app_components =
            discovery_plugin
                .discover_local(&options.app_dir)
                .map_err(|error| {
                    WebUIError::ComponentDiscovery(format!(
                        "Failed to discover components from {}: {error}",
                        options.app_dir.display()
                    ))
                })?;
        for component in &app_components {
            let css_strategy = component.css_strategy.map(from_discovery_css_strategy);
            parser
                .component_registry_mut()
                .register_component_with_css_strategy(
                    webui_parser::ComponentRegistration {
                        tag_name: &component.tag_name,
                        html_content: &component.html_content,
                        css_content: component.css_content.as_deref(),
                        is_client_owned: component.is_client_owned,
                        script_path: component.script_path.as_deref(),
                    },
                    css_strategy,
                )
                .map_err(|source| WebUIError::ComponentRegistration {
                    context: format!(
                        "Failed to register component '{}' from {}",
                        component.tag_name, component.source
                    ),
                    source,
                })?;
            if allow_late_manifests {
                captured_components.push(PreparedComponentSource {
                    tag_name: component.tag_name.clone(),
                    source: component.source.clone(),
                    html_content: component.html_content.clone(),
                    css_content: component.css_content.clone(),
                    css_strategy,
                    is_client_owned: component.is_client_owned,
                    script_path: component.script_path.clone(),
                });
            }
        }

        // Discover and register external component sources
        for source in &options.components {
            let result = webui_discovery::discover_source_with_plugin(
                source,
                &options.app_dir,
                discovery_plugin.as_ref(),
            )
            .map_err(|e| {
                WebUIError::ComponentDiscovery(format!(
                    "Failed to discover components from {source}: {e}"
                ))
            })?;
            for comp in &result.components {
                let css_strategy = comp.css_strategy.map(from_discovery_css_strategy);
                parser
                    .component_registry_mut()
                    .register_component_with_css_strategy(
                        webui_parser::ComponentRegistration {
                            tag_name: &comp.tag_name,
                            html_content: &comp.html_content,
                            css_content: comp.css_content.as_deref(),
                            is_client_owned: comp.is_client_owned,
                            script_path: comp.script_path.as_deref(),
                        },
                        css_strategy,
                    )
                    .map_err(|source| WebUIError::ComponentRegistration {
                        context: format!(
                            "Failed to register component '{}' from {}",
                            comp.tag_name, comp.source
                        ),
                        source,
                    })?;
                if allow_late_manifests {
                    captured_components.push(PreparedComponentSource {
                        tag_name: comp.tag_name.clone(),
                        source: comp.source.clone(),
                        html_content: comp.html_content.clone(),
                        css_content: comp.css_content.clone(),
                        css_strategy,
                        is_client_owned: comp.is_client_owned,
                        script_path: comp.script_path.clone(),
                    });
                }
            }
        }

        let entry_path = options.app_dir.join(&options.entry);
        let entry_html = fs::read_to_string(&entry_path).map_err(|source| WebUIError::Io {
            context: format!("Failed to read {}", entry_path.display()),
            source,
        })?;
        let retained = allow_late_manifests.then(|| PreparedSources {
            entry_html: entry_html.clone(),
            components: captured_components,
            scanned_local_owned,
            local_scan_error,
        });
        (entry_html, retained)
    };

    let component_count = parser.component_registry().len();

    if options.css == CssStrategy::Link
        || parser
            .component_registry()
            .has_css_strategy_override(CssStrategy::Link)
    {
        css_link_options
            .validate()
            .map_err(|e| WebUIError::InvalidBuildOptions(e.to_string()))?;
    }

    parser
        .parse(&options.entry, &html_content)
        .map_err(|source| WebUIError::Parse {
            context: format!("Failed to parse {}", options.entry),
            source,
        })?;

    // Read before synthetic asset roots parse because module entry sources are
    // entry-local. Boundary declarations live in the fragment graph itself.
    let module_entry_srcs = parser.module_entry_srcs().to_vec();
    let all_module_entry_srcs = parser.all_module_entry_srcs().to_vec();

    let synthetic_asset_fragments =
        parse_component_asset_roots(&mut parser, &options.component_asset_roots)?;

    let mut component_render_css = parser.component_registry().render_policy_css(
        parser
            .component_registry()
            .get_all()
            .filter(|component| parser.has_fragment(&component.tag_name))
            .map(|component| component.tag_name.as_str()),
    );
    if parser.has_virtual_repeat() {
        component_render_css.push_str(webui_parser::VIRTUAL_BASE_CSS);
    }
    let css_snapshot: Vec<(String, String, Option<CssStrategy>)> = parser
        .component_registry()
        .get_all()
        .filter(|component| {
            parser.has_fragment(&component.tag_name)
                || parser.is_inlined_style_component(&component.tag_name)
        })
        .filter_map(|component| {
            let override_strategy = parser
                .component_registry()
                .css_strategy_override(&component.tag_name);
            component
                .css_content
                .as_ref()
                .map(|css| (component.tag_name.clone(), css.clone(), override_strategy))
        })
        .collect();
    let inlined_style_deps = parser.inlined_style_deps().clone();
    let inlined_style_tags: HashSet<String> = css_snapshot
        .iter()
        .filter(|(tag, _, _)| parser.is_inlined_style_component(tag))
        .map(|(tag, _, _)| tag.clone())
        .collect();
    let component_shadow_dom_usage: Vec<(String, bool)> = parser
        .component_shadow_dom_usage()
        .map(|(tag_name, uses_shadow_dom)| (tag_name.to_string(), uses_shadow_dom))
        .collect();
    let component_work_policies: Vec<(String, u8)> = parser
        .component_work_policies()
        .map(|(tag_name, policy)| (tag_name.to_string(), policy))
        .collect();

    // Collect CSS token analysis before consuming the parser.
    let token_analysis = parser.token_analysis();
    let mut warnings: Vec<Diagnostic> = parser.take_warnings();
    if let Some(theme) = options.theme.as_ref() {
        token_analysis
            .validate_theme_tokens(theme)
            .map_err(|source| WebUIError::Parse {
                context: "Failed to validate theme tokens".to_string(),
                source,
            })?;
        // Advisory: a token used only as `var(--x, <literal>)` and absent from
        // every theme is often a misspelling. The literal keeps the build green,
        // so this is a warning (with a "did you mean …?" suggestion), not an
        // error.
        warnings.extend(token_analysis.theme_token_warnings(theme));
    }
    let token_count = token_analysis.protocol_tokens.len();

    let component_templates =
        match parser
            .take_plugin_artifacts()
            .map_err(|source| WebUIError::Parse {
                context: format!(
                    "Failed to compile component templates for {}",
                    options.entry
                ),
                source,
            })? {
            ParserPluginArtifacts::None => Vec::new(),
            ParserPluginArtifacts::ComponentTemplates(templates) => templates,
        };
    lazy_scripts::unknown_mapping_warnings(
        parser.component_registry(),
        &options.component_modules,
        &mut warnings,
    );
    let component_scripts = if options.plugin == Some(Plugin::WebUI) {
        lazy_scripts::capture(parser.component_registry(), |tag| parser.has_fragment(tag))
    } else {
        lazy_scripts::ComponentScripts::new()
    };
    let inlined_leaf_tags: HashSet<String> =
        parser.committed_inlined_leaves().into_iter().collect();
    let inlined_fragment_tags: HashSet<String> =
        parser.inline_fragment_tags().into_iter().collect();
    if !allow_late_manifests && !inlined_fragment_tags.is_empty() {
        if let Some(reason) = ownership_scan_error.as_deref() {
            return Err(unverified_inline_fragment_ownership_error(
                &inlined_fragment_tags,
                reason,
            ));
        }
    }
    // Build protocol (consumes parser)
    let mut fragment_records = parser.into_fragment_records();
    for fragment_id in synthetic_asset_fragments {
        fragment_records.remove(&fragment_id);
    }
    let mut protocol = WebUIProtocol::with_tokens(fragment_records, token_analysis.protocol_tokens);
    protocol.initial_state_strategy = webui_protocol::InitialStateStrategy::Full as i32;

    // Record CSS delivery and per-component Shadow DOM ownership.
    let to_proto_css_strategy = |strategy: CssStrategy| match strategy {
        CssStrategy::Link => webui_protocol::CssStrategy::Link,
        CssStrategy::Style => webui_protocol::CssStrategy::Style,
        CssStrategy::Module => webui_protocol::CssStrategy::Module,
    };
    protocol.set_css_strategy(to_proto_css_strategy(options.css));
    for (tag_name, uses_shadow_dom) in component_shadow_dom_usage {
        if !protocol.fragments.contains_key(&tag_name) {
            continue;
        }
        protocol
            .components
            .entry(tag_name)
            .or_default()
            .uses_shadow_dom = uses_shadow_dom;
    }
    for (tag_name, work_policy) in component_work_policies {
        if protocol.fragments.contains_key(&tag_name) {
            protocol.components.entry(tag_name).or_default().work_policy = i32::from(work_policy);
        }
    }
    protocol.component_render_css = component_render_css;

    // Process component CSS in a single pass: retain compiled Style/Module CSS,
    // set Link-strategy css_href, and collect external CSS files.
    let bundle_enabled = options.is_css_bundle_enabled();
    let minify_opts = css_minify_options_for(options);
    let mut css_files: Vec<(String, String)> = Vec::new();
    let mut emitted_names: HashSet<String> = HashSet::new();
    let mut bundle_inputs: Vec<(String, String)> = Vec::new();
    let mut layered_components: HashSet<String> = HashSet::new();
    for (tag, raw_css, override_strategy) in css_snapshot {
        if !protocol.fragments.contains_key(&tag) && !inlined_style_tags.contains(&tag) {
            continue;
        }
        if bundle_enabled {
            bundle_inputs.push((tag.clone(), raw_css.clone()));
        }
        let css = if options.lower_cascade_layers.is_empty() {
            raw_css
        } else {
            let lowered = lower_cascade_layers_detailed(
                &raw_css,
                &LayerLowerOptions {
                    layers: &options.lower_cascade_layers,
                },
            )
            .map_err(|err| layer_lower_component_error(&tag, &err))?;
            if lowered.had_layered_rules {
                layered_components.insert(tag.clone());
            }
            match lowered.css {
                std::borrow::Cow::Borrowed(_) => raw_css,
                std::borrow::Cow::Owned(rewritten) => match minify_opts {
                    Some(opts) => minify_css(&rewritten, opts),
                    None => rewritten,
                },
            }
        };
        let effective = override_strategy.unwrap_or(options.css);
        let override_i32 =
            (effective != options.css).then(|| to_proto_css_strategy(effective) as i32);
        if effective != CssStrategy::Link {
            let entry = protocol.components.entry(tag).or_default();
            if override_i32.is_some() {
                entry.css_strategy = override_i32;
            }
            entry.css = css;
        } else {
            let resolved = css_link_options.resolve(&tag, &css);
            if !emitted_names.insert(resolved.filename.clone()) {
                return Err(WebUIError::InvalidBuildOptions(format!(
                    "CSS filename collision for Link strategy: '{}'. Adjust the asset filename template to include [name] or another unique component-specific segment.",
                    resolved.filename
                )));
            }
            // The file name is also the href: a path relative to the asset base.
            let entry = protocol.components.entry(tag).or_default();
            if override_i32.is_some() {
                entry.css_strategy = override_i32;
            }
            entry.css_href = resolved.filename.clone();
            css_files.push((resolved.filename, css));
        }
    }

    // CSS order is load-bearing, so compute this independently from the sorted
    // component-asset reachability sets.
    protocol.populate_style_closures_with_inlined_and_order(
        &[options.entry.as_str()],
        &inlined_style_deps,
        options.css_order,
    );

    let mut chunk_tiers = std::collections::HashMap::new();
    if bundle_enabled {
        // Chunks are planned from the closures above, so this has to run after
        // them and after per-component resources exist to plan over.
        let by_tag = bundle_inputs
            .iter()
            .map(|(tag, css)| (tag.as_str(), css.as_str()))
            .collect();
        let bundle_cfg = style_bundle::BundleStyleConfig {
            entry: options.entry.as_str(),
            tiers: &options.css_bundle_tiers,
            lower_cascade_layers: &options.lower_cascade_layers,
            minify_options: minify_opts,
        };
        let bundle_output = style_bundle::bundle_style_chunks(
            &mut protocol,
            &by_tag,
            &css_link_options,
            &bundle_cfg,
        )?;
        chunk_tiers = bundle_output.chunk_tiers;
        for (filename, css) in bundle_output.files {
            if emitted_names.insert(filename.clone()) {
                css_files.push((filename, css));
                continue;
            }
            // A single-component chunk resolves to that component's own
            // filename and bytes, so the file is already written.
            let identical = css_files
                .iter()
                .any(|(name, existing)| *name == filename && *existing == css);
            if !identical {
                return Err(WebUIError::InvalidBuildOptions(format!(
                    "CSS filename collision between bundled chunk '{filename}' and a component stylesheet of the same name. Adjust the asset filename template to include [hash] or another unique segment."
                )));
            }
        }
    } else if !layered_components.is_empty() {
        style_bundle::validate_lowered_layer_scope(
            &protocol,
            options.entry.as_str(),
            &layered_components,
        )?;
    }

    // Store compiled client template flags in the protocol and keep the
    // build-time template metadata JSON in memory for AOT JS client codegen
    // and build-time analysis. Scriptless templates retain navigation metadata
    // but contribute no initial hydration state.
    let mut template_jsons: std::collections::HashMap<String, String> =
        std::collections::HashMap::with_capacity(component_templates.len());
    for artifact in &component_templates {
        let component = protocol
            .components
            .entry(artifact.tag_name.clone())
            .or_default();
        component.template = artifact.template.clone();
        component.is_template_host = artifact.template_json.contains(r#""th":1"#);
        component.has_client_template = !artifact.template_json.is_empty();
        if !artifact.template_json.is_empty() {
            template_jsons.insert(artifact.tag_name.clone(), artifact.template_json.clone());
        }
        let (hydration_mode, hydration_keys) = encode_state_surface(&artifact.hydration);
        component.hydration_mode = hydration_mode;
        component.hydration_keys = hydration_keys;
        let (navigation_mode, navigation_keys) = encode_state_surface(&artifact.navigation);
        component.navigation_mode = Some(navigation_mode);
        component.navigation_keys = navigation_keys;
        for fragment in &artifact.lazy_templates {
            protocol
                .client_fragments
                .insert(fragment.id.clone(), fragment.data.clone());
            if !fragment.template_json.is_empty() {
                template_jsons.insert(fragment.id.clone(), fragment.template_json.clone());
            }
        }
    }

    let (mut component_asset_graph, asset_metafile) = component_assets::render_graph(
        &protocol,
        &template_jsons,
        &options.entry,
        &options.component_asset_roots,
        options.metafile,
    )?;

    // Classify SSR-only / inert components and derive runtime features on the
    // unpruned protocol BEFORE `retain_entry_protocol` strips asset-only closures,
    // so external components shared with `--emit-component-assets` roots keep
    // their root `h` and asset-only `<for>`/raw/Shadow CSS features stay enabled.
    let ssr_only_tags = webui_parser::compute_ssr_only_html_components(
        &protocol,
        &template_jsons,
        &options.entry,
        &options.component_asset_roots,
        options.keep_client_templates,
    );
    let has_streaming = protocol
        .fragments
        .values()
        .any(|list| list.contains_boundary);
    let scripted_tags: std::collections::HashSet<&str> = component_templates
        .iter()
        .filter(|artifact| artifact.is_scripted)
        .map(|artifact| artifact.tag_name.as_str())
        .collect();
    let style_closures = &protocol.style_closures;
    for (tag, component) in &mut protocol.components {
        component.ssr_only_html = ssr_only_tags.contains(tag);
        let style_closure_empty = style_closures.get(tag).is_none_or(|closure| {
            closure.component_tags.is_empty() && closure.style_chunks.is_empty()
        });
        let template_json = template_jsons.get(tag).map_or("", String::as_str);
        component.inert_ssr_only = !has_streaming
            && component.ssr_only_html
            && !scripted_tags.contains(tag.as_str())
            && !component.uses_shadow_dom
            && component.css.is_empty()
            && component.css_href.is_empty()
            && style_closure_empty
            && component.hydration_mode == webui_protocol::StateProjectionMode::None as i32
            && component.navigation_mode == Some(webui_protocol::StateProjectionMode::None as i32)
            && runtime_features::is_inert_static_scriptless_json(template_json);
    }
    let mut derived_runtime_features = runtime_features::derive_runtime_features_for_entry(
        &protocol,
        Some(&options.entry),
        &component_templates,
        !component_asset_graph.files.is_empty(),
    );
    if options.keep_client_templates {
        derived_runtime_features |= runtime_features::FEATURE_CLIENT_MOUNT;
    }

    let required_capabilities = capabilities::derive_required_capabilities_with_client_owned(
        &protocol,
        &template_jsons,
        options.keep_client_templates,
        extra_client_owned,
    );

    let unpruned_asset_protocol =
        if !options.component_asset_roots.is_empty() && options.plugin == Some(Plugin::WebUI) {
            Some(protocol.clone())
        } else {
            None
        };

    component_asset_graph.retain_entry_protocol(&mut protocol)?;
    // Component assets have their own client-only slots. Freeze the server
    // slots before either the prepared client prefix or the full build ID.
    let server_messages = protocol.assign_message_slots()?;
    if bundle_enabled && options.prune_standalone_css {
        style_bundle::prune_superseded_standalone_css(
            &protocol,
            &mut css_files,
            &component_asset_graph.referenced_style_hrefs,
        );
    }
    let css_manifest =
        style_bundle::build_css_manifest(&protocol, &options.entry, &css_files, &chunk_tiers);
    let fragment_count = protocol
        .fragments
        .values()
        .map(|fragments| fragments.fragments.len())
        .sum();
    let component_asset_files = component_asset_graph.files;
    validate_generated_file_names(&css_files, &component_asset_files)?;

    Ok(RawBuildOutput {
        protocol,
        server_messages,
        template_jsons,
        unpruned_asset_protocol,
        css_files,
        css_manifest,
        component_asset_files,
        asset_metafile,
        component_scripts,
        component_templates,
        runtime_features: derived_runtime_features,
        required_capabilities,
        warnings,
        fragment_count,
        component_count,
        token_count,
        module_entry_srcs,
        all_module_entry_srcs,
        inlined_leaf_tags,
        inlined_fragment_tags,
        ownership_scan_error,
        retained_sources,
        preloaded_projection,
    })
}

fn encode_state_surface(surface: &StateSurface) -> (i32, Vec<String>) {
    match surface {
        StateSurface::None => (webui_protocol::StateProjectionMode::None as i32, Vec::new()),
        StateSurface::Keys(keys) => (
            webui_protocol::StateProjectionMode::Keys as i32,
            keys.clone(),
        ),
        StateSurface::All => (webui_protocol::StateProjectionMode::All as i32, Vec::new()),
    }
}

fn parse_component_asset_roots(
    parser: &mut HtmlParser,
    roots: &[String],
) -> Result<Vec<String>, WebUIError> {
    let mut synthetic_fragments = Vec::with_capacity(roots.len());
    for (index, root) in roots.iter().enumerate() {
        let root = root.trim();
        if parser.has_fragment(root) {
            continue;
        }
        // Compile the requested lazy root without connecting it to the entry
        // graph, so it can be emitted as a static asset but stays out of SSR.
        let mut synthetic = String::with_capacity(root.len() * 2 + 5);
        synthetic.push('<');
        synthetic.push_str(root);
        synthetic.push_str("></");
        synthetic.push_str(root);
        synthetic.push('>');

        let fragment_id = format!("__webui_asset_root_{index}");
        parser
            .parse(&fragment_id, &synthetic)
            .map_err(|source| WebUIError::Parse {
                context: format!("Failed to parse component asset root <{root}>"),
                source,
            })?;
        synthetic_fragments.push(fragment_id);
    }
    Ok(synthetic_fragments)
}

fn validate_generated_file_names(
    css_files: &[(String, String)],
    component_asset_files: &[ComponentAssetFile],
) -> Result<(), WebUIError> {
    let mut names = HashSet::with_capacity(css_files.len() + component_asset_files.len());
    for (name, _) in css_files {
        names.insert(name.as_str());
    }
    for file in component_asset_files {
        if !names.insert(file.name.as_str()) {
            return Err(WebUIError::InvalidBuildOptions(format!(
                "output filename collision for '{}'. Adjust the asset filename template to include [ext] or another unique asset-type segment.",
                file.name
            )));
        }
    }
    Ok(())
}

fn validate_output_file_names(
    protocol_name: &OsStr,
    result: &BuildResult,
) -> Result<(), WebUIError> {
    let mut names =
        HashSet::with_capacity(2 + result.css_files.len() + result.component_asset_files.len());
    names.insert(protocol_name.to_os_string());
    if result.i18n_manifest.is_some() && !names.insert(OsString::from(I18N_MANIFEST_FILE)) {
        return Err(output_file_collision_error(OsStr::new(I18N_MANIFEST_FILE)));
    }
    for (name, _) in &result.css_files {
        let file_name = OsString::from(name);
        if !names.insert(file_name.clone()) {
            return Err(output_file_collision_error(&file_name));
        }
    }
    let modules = result
        .component_asset_files
        .iter()
        .map(|file| file.name.as_str())
        .chain(
            result
                .lazy_scripts_module
                .iter()
                .flat_map(|module| module.files().map(|(name, _)| name)),
        );
    for name in modules {
        let file_name = OsString::from(name);
        if !names.insert(file_name.clone()) {
            return Err(output_file_collision_error(&file_name));
        }
    }
    if let Some(shards) = result.protocol_shards.as_ref() {
        let manifest_href = format!("{}/shards.json", shards.out_dir);
        for href in std::iter::once(shards.shell.href.as_str())
            .chain(std::iter::once(manifest_href.as_str()))
            .chain(shards.shards.iter().map(|s| s.href.as_str()))
        {
            let file_name = OsString::from(href);
            if !names.insert(file_name.clone()) {
                return Err(output_file_collision_error(&file_name));
            }
        }
    }
    Ok(())
}

fn output_file_collision_error(name: &OsStr) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "output filename collision for '{}'. Adjust the asset filename template to include [ext] or another unique asset-type segment.",
        name.to_string_lossy()
    ))
}

fn from_discovery_css_strategy(strategy: webui_discovery::CssStrategy) -> CssStrategy {
    match strategy {
        webui_discovery::CssStrategy::Link => CssStrategy::Link,
        webui_discovery::CssStrategy::Style => CssStrategy::Style,
        webui_discovery::CssStrategy::Module => CssStrategy::Module,
    }
}

fn css_minify_options_for(options: &BuildOptions) -> Option<CssMinifyOptions> {
    if !options.minify {
        return None;
    }
    Some(CssMinifyOptions {
        preserve_legal_comments: options.legal_comments == LegalComments::Inline,
        allow_line_comments: true,
        ..CssMinifyOptions::default()
    })
}

#[cold]
#[inline(never)]
fn layer_lower_component_error(tag: &str, err: &LayerLowerError) -> WebUIError {
    WebUIError::InvalidBuildOptions(format!(
        "Failed to lower CSS @layer in component <{tag}>: {err}"
    ))
}

#[cold]
#[inline(never)]
fn css_bundle_module_error() -> WebUIError {
    WebUIError::InvalidBuildOptions(
        "CSS bundling is not supported with the Module strategy. Module builds already inline every stylesheet as a data URI, so there are no requests to merge, and their import-map specifiers are resolved per component before chunks exist. Use --css link (or --css style) with --css-bundle, or drop --css-bundle.".to_string(),
    )
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use tempfile::TempDir;
    use webui_handler::plugin::webui::WebUIHydrationPlugin;
    use webui_protocol::web_ui_fragment::Fragment;

    struct StringWriter {
        buf: String,
    }

    impl ResponseWriter for StringWriter {
        fn write(&mut self, content: &str) -> webui_handler::Result<()> {
            self.buf.push_str(content);
            Ok(())
        }

        fn end(&mut self) -> webui_handler::Result<()> {
            Ok(())
        }
    }

    impl webui_handler::FlushWriter for StringWriter {
        fn flush(&mut self) -> webui_handler::Result<()> {
            Ok(())
        }
    }

    fn create_app_dir(files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (name, content) in files {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, content).unwrap();
        }
        dir
    }

    fn default_options(app_dir: &Path) -> BuildOptions {
        BuildOptions {
            app_dir: app_dir.to_path_buf(),
            ..BuildOptions::default()
        }
    }

    fn component_payload<'a>(files: &'a [ComponentAssetFile], tag: &str) -> &'a ComponentAssetFile {
        let mut prefix = String::with_capacity(tag.len() + 12);
        prefix.push_str("components/");
        prefix.push_str(tag);
        prefix.push('.');
        files
            .iter()
            .find(|file| file.name.starts_with(&prefix))
            .unwrap()
    }

    fn light_options(app_dir: &Path) -> BuildOptions {
        BuildOptions {
            dom: DomStrategy::Light,
            ..default_options(app_dir)
        }
    }

    mod fast;
    mod lazy_light_styles;
    mod lazy_modules;
    mod lazy_stylesheets;

    #[test]
    fn lazy_ui_is_compiled_but_omitted_until_its_initial_condition_is_true() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><app-shell></app-shell></body></html>",
            ),
            (
                "app-shell.html",
                r#"<dialog><if condition="showSettings" lazy><settings-panel></settings-panel></if></dialog>"#,
            ),
            (
                "settings-panel.html",
                "<h2>Lazy settings content</h2><settings-child></settings-child>",
            ),
            ("settings-panel.css", "h2 { color: red; }"),
            ("settings-child.html", "<p>Nested settings content</p>"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).expect("compiled lazy UI");
        assert!(built.protocol.fragments.contains_key("settings-panel"));
        assert!(built.protocol.components.contains_key("settings-child"));
        let protocol = Protocol::new(built.protocol);
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        for shown in [false, true] {
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &serde_json::json!({ "showSettings": shown }),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .expect("render lazy condition");
            assert_eq!(
                writer.buf.contains("Lazy settings content"),
                shown,
                "inactive metadata must not embed the lazy body: {}",
                writer.buf
            );
            assert_eq!(writer.buf.contains("Nested settings content"), shown);
            assert!(
                !writer.buf.contains(r#""templates":"#),
                "AOT-only SSR must not embed interpreted templates JSON: {}",
                writer.buf
            );
            assert_eq!(writer.buf.contains(r#"href="settings-panel.css""#), shown);
            assert_eq!(writer.buf.contains(r#""href":"settings-panel.css""#), shown);
            let head = writer.buf.split("</head>").next().expect("document head");
            assert_eq!(head.contains("settings-panel.css"), shown);
        }
    }

    #[test]
    fn lazy_if_keeps_inline_bodies_hostless_and_preserves_dom_mode() {
        for dom in [DomStrategy::Shadow, DomStrategy::Light] {
            let app = create_app_dir(&[
                (
                    "index.html",
                    "<html><head></head><body><app-shell></app-shell></body></html>",
                ),
                (
                    "app-shell.html",
                    concat!(
                        "<h1>Shell</h1><dialog>",
                        r#"<if condition="show" lazy>"#,
                        "<h2>Inline lazy settings</h2><p>{{subtitle}}</p>",
                        r#"<if condition="loaded"><strong>{{detail}}</strong></if>"#,
                        r#"<for each="item in items"><button @click="{pick(item.id)}">{{item.label}}</button></for>"#,
                        r#"<if condition="advanced" lazy="idle"><em>Advanced lazy settings</em></if>"#,
                        "</if></dialog>",
                    ),
                ),
                ("app-shell.ts", "export {};"),
            ]);
            let mut options = default_options(app.path());
            options.plugin = Some(Plugin::WebUI);
            options.dom = dom;
            let built = build(options).expect("arbitrary lazy body");
            assert_eq!(
                built.protocol.components.len(),
                1,
                "a lazy body must not become a component"
            );
            let root = "app-shell::lazy:@0";
            let nested = "app-shell::lazy:@1";
            assert!(built.protocol.fragments.contains_key(root));
            assert!(built.protocol.client_fragments[root].entry);
            assert_eq!(built.protocol.client_fragments[root].owner, "app-shell");
            assert!(!built.protocol.client_fragments[root]
                .dependencies
                .iter()
                .any(|id| id == nested));
            let owner: serde_json::Value =
                serde_json::from_str(built.component_template_json("app-shell").unwrap()).unwrap();
            let region: serde_json::Value =
                serde_json::from_str(built.component_template_json(root).unwrap()).unwrap();
            assert_eq!(owner["c"][0][3], 4, "bare lazy loads only on activation");
            let nested_entry = region["c"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry[1] == nested)
                .unwrap();
            assert_eq!(nested_entry[3], 2, "nested regions keep their own trigger");
            assert!(owner["lp"].get(nested).is_none());
            assert_eq!(built.lazy_pack_files.len(), 2);
            // Nested packs are referenced by their parent region, not the owner.
            for path in [&owner["lp"][root], &region["lp"][nested]] {
                let name = path
                    .as_str()
                    .unwrap()
                    .strip_prefix("_webui/packs/")
                    .unwrap();
                assert!(built
                    .lazy_pack_files
                    .iter()
                    .any(|pack| pack.file_name == name));
            }
            assert!(!built
                .component_template_json("app-shell")
                .unwrap()
                .contains("Inline lazy settings"));
            assert!(!built
                .component_template_json("app-shell")
                .unwrap()
                .contains("pick"));
            assert!(built.protocol.fragments["app-shell"].fragments.iter().any(|fragment| {
                matches!(fragment.fragment.as_ref(), Some(Fragment::IfCond(condition)) if condition.lazy && condition.fragment_id == root)
            }));
            let protocol = Protocol::new(built.protocol);
            let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
            for (shown, advanced) in [(false, false), (true, false), (true, true)] {
                let state = serde_json::json!({
                    "show": shown, "advanced": advanced, "loaded": true,
                    "subtitle": "Current", "detail": "Detail", "items": [{"id":1,"label":"First"}],
                });
                let mut writer = StringWriter { buf: String::new() };
                handler
                    .render(
                        &protocol,
                        &state,
                        &RenderOptions::new("index.html", "/"),
                        &mut writer,
                    )
                    .unwrap();
                assert_eq!(writer.buf.contains("Inline lazy settings"), shown);
                assert_eq!(writer.buf.contains("Advanced lazy settings"), advanced);
                assert!(
                    !writer.buf.contains("<app-shell::"),
                    "fragment resources have no element host"
                );
            }
        }
    }

    #[test]
    fn lazy_named_repeat_reuses_the_owners_eager_block_table() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><app-shell></app-shell></body></html>",
            ),
            (
                "app-shell.html",
                concat!(
                    r#"<for id="shared" each="item in outsideItems" />"#,
                    r#"<if condition="show" lazy>"#,
                    r#"<for id="shared" each="item in items"><span>{{item.label}}</span></for>"#,
                    "</if>",
                ),
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let owner: serde_json::Value =
            serde_json::from_str(built.component_template_json("app-shell").unwrap()).unwrap();
        let region: serde_json::Value =
            serde_json::from_str(built.component_template_json("app-shell::lazy:@0").unwrap())
                .unwrap();
        assert_eq!(owner["b"].as_array().unwrap().len(), 1);
        assert_eq!(region["r"][0][2], 0);
        assert_eq!(region["o"], "app-shell");
    }

    #[test]
    fn lazy_resource_selection_preserves_props_and_loop_shadowing() {
        let app = create_app_dir(&[
            ("index.html", "<html><head></head><body><scope-owner :item=\"{{fallback}}\"></scope-owner></body></html>"),
            ("scope-owner.html", concat!(
                r#"<for each="item in items"><if condition="item.expanded" lazy><p>Visible row payload</p></if></for>"#,
                r#"<if condition="item.expanded" lazy="demand"><p>Outside payload</p></if>"#,
            )),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let protocol = Protocol::new(build(options).unwrap().protocol);
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        for (rows, fallback, expected_row, expected_outside) in [
            (vec![false, false], true, false, true),
            (vec![false, true], false, true, false),
        ] {
            let state = serde_json::json!({
                "items": rows.into_iter().map(|expanded| serde_json::json!({ "expanded": expanded })).collect::<Vec<_>>(),
                "fallback": { "expanded": fallback },
            });
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            assert_eq!(writer.buf.contains("Visible row payload"), expected_row);
            assert_eq!(writer.buf.contains("Outside payload"), expected_outside);
        }
    }

    #[test]
    fn lazy_authoring_errors_have_stable_codes_and_actionable_help() {
        for (template, code, help) in [
            (
                r#"<if condition="show" lazy="yes"><p>Body</p></if>"#,
                webui_parser::codes::INVALID_LAZY_ATTRIBUTE,
                "activation only",
            ),
            (
                r#"<if condition="show" lazy="idel"><p>Body</p></if>"#,
                webui_parser::codes::INVALID_LAZY_ATTRIBUTE,
                "did you mean lazy=\"idle\"",
            ),
            (
                r#"<if condition="show" lazy id="settings"><p>Body</p></if>"#,
                webui_parser::codes::INVALID_IF_ATTRIBUTE,
                "remove id",
            ),
        ] {
            let app = create_app_dir(&[
                ("index.html", "<app-owner></app-owner>"),
                ("app-owner.html", template),
            ]);
            let mut options = default_options(app.path());
            options.plugin = Some(Plugin::WebUI);
            let error = build(options).err().expect("invalid lazy authoring");
            let message = error.chain_message();
            assert!(message.contains(code), "{message}");
            assert!(message.contains(help), "{message}");
        }
    }

    #[test]
    fn lazy_packs_are_content_addressed_and_referenced_by_final_metadata() {
        let files = [
            (
                "index.html",
                "<html><head></head><body><app-shell></app-shell></body></html>",
            ),
            (
                "app-shell.html",
                concat!(
                    "<shared-badge></shared-badge><dialog>",
                    r#"<if condition="open" lazy><settings-form></settings-form>"#,
                    r#"<if condition="advanced" lazy="demand"><p>Deep settings</p></if></if>"#,
                    "</dialog>",
                ),
            ),
            (
                "settings-form.html",
                "<form><shared-badge></shared-badge><input></form>",
            ),
            ("settings-form.css", "form { display: grid; }"),
            ("shared-badge.html", "<span>Badge</span>"),
        ];
        let build_packs = || {
            let app = create_app_dir(&files);
            let mut options = default_options(app.path());
            options.plugin = Some(Plugin::WebUI);
            options.css = CssStrategy::Style;
            build(options).unwrap()
        };
        let built = build_packs();
        let root = "app-shell::lazy:@0";
        let nested = "app-shell::lazy:@1";
        assert_eq!(built.lazy_pack_files.len(), 2);
        for pack in &built.lazy_pack_files {
            let digest = Sha256::digest(pack.content.as_bytes());
            let mut hex = String::new();
            for byte in &digest[..8] {
                hex.push_str(&format!("{byte:02x}"));
            }
            assert_eq!(pack.file_name, format!("app-shell.{hex}.json"));
        }
        let owner: serde_json::Value =
            serde_json::from_str(built.component_template_json("app-shell").unwrap()).unwrap();
        let url = owner["lp"][root].as_str().unwrap();
        let outer = built
            .lazy_pack_files
            .iter()
            .find(|pack| url.ends_with(&pack.file_name))
            .unwrap();
        let pack: serde_json::Value = serde_json::from_str(&outer.content).unwrap();
        assert_eq!(pack["type"], "webui-pack");
        assert_eq!(pack["fragment"], root);
        assert!(pack["templates"].get("settings-form").is_some());
        assert!(
            pack["templates"].get("shared-badge").is_none(),
            "owned by app-shell"
        );
        assert!(pack["templates"].get(nested).is_none());
        assert!(pack["componentStyles"]["resources"]
            .get("settings-form")
            .is_some());
        let region = &pack["templates"][root];
        let nested_entry = region["c"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry[1] == nested)
            .unwrap();
        assert_eq!(nested_entry[3], 4, "demand");
        assert!(built.lazy_pack_files.iter().any(|pack| {
            region["lp"][nested]
                .as_str()
                .unwrap()
                .ends_with(&pack.file_name)
        }));
        assert!(!built.protocol.build_id.is_empty());

        let rebuilt = build_packs();
        assert_eq!(rebuilt.lazy_pack_files, built.lazy_pack_files);
        assert_eq!(rebuilt.protocol.build_id, built.protocol.build_id);
    }

    #[test]
    fn asset_base_is_validated_and_kept_out_of_build_output() {
        let app = create_app_dir(&[
            ("index.html", "<app-owner></app-owner>"),
            (
                "app-owner.html",
                r#"<if condition="show" lazy><p>Body</p></if>"#,
            ),
            ("app-owner.css", "p { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let without = build(options.clone()).unwrap();
        options.asset_base = Some("https://cdn.example.com/app/".into());
        let built = build(options.clone()).unwrap();

        assert_eq!(built.protocol.asset_base, "https://cdn.example.com/app/");
        assert!(without.protocol.asset_base.is_empty());
        // Every emitted path is relative to the base, so the output only
        // differs by the stored default and the identity that covers it.
        assert_eq!(built.lazy_pack_files, without.lazy_pack_files);
        assert_eq!(built.css_files, without.css_files);
        assert_ne!(built.protocol.build_id, without.protocol.build_id);
        let owner: serde_json::Value =
            serde_json::from_str(built.component_template_json("app-owner").unwrap()).unwrap();
        assert_eq!(
            owner["lp"]["app-owner::lazy:@0"],
            format!("_webui/packs/{}", built.lazy_pack_files[0].file_name)
        );
        assert_eq!(
            built.protocol.components["app-owner"].css_href,
            "app-owner.css"
        );
        for pack in &built.lazy_pack_files {
            assert!(
                !pack.content.contains("cdn.example.com"),
                "{}",
                pack.content
            );
        }
        let decoded = WebUIProtocol::from_bytes(&built.protocol_bytes).unwrap();
        assert_eq!(decoded.asset_base, "https://cdn.example.com/app/");

        for invalid in [
            "packs",
            "https://cdn.example.com/app",
            "//cdn.example.com/",
            "a b/",
        ] {
            options.asset_base = Some(invalid.into());
            let error = build(options.clone()).expect_err("invalid asset base");
            assert!(
                matches!(error, WebUIError::InvalidBuildOptions(_)),
                "{error}"
            );
            assert!(
                error.chain_message().contains("invalid asset base"),
                "{error}"
            );
        }
    }

    #[test]
    fn build_to_disk_publishes_lazy_packs() {
        let app = create_app_dir(&[
            ("index.html", "<app-owner></app-owner>"),
            (
                "app-owner.html",
                r#"<if condition="show" lazy="idle"><p>Body</p></if>"#,
            ),
        ]);
        let out = TempDir::new().unwrap();
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        build_to_disk(options.clone(), out.path()).unwrap();
        let packs = build(options).unwrap().lazy_pack_files;
        assert_eq!(packs.len(), 1);
        let written =
            fs::read_to_string(out.path().join(PACK_OUTPUT_DIR).join(&packs[0].file_name)).unwrap();
        assert_eq!(written, packs[0].content);
    }

    #[test]
    fn if_attributes_are_validated_against_the_current_contract() {
        for plugin in [None, Some(Plugin::WebUI)] {
            for attributes in [
                "defer",
                "async",
                "lazy unknown",
                "id=\"body\"",
                "class=\"panel\"",
                "data-condition=\"ignored\"",
            ] {
                let template =
                    format!("<h1>Owner</h1>\n<if condition=\"show\" {attributes}><p>Body</p></if>");
                let app = create_app_dir(&[
                    ("index.html", "<app-owner></app-owner>"),
                    ("app-owner.html", &template),
                ]);
                let mut options = default_options(app.path());
                options.plugin = plugin;
                let error = build(options).err().expect("invalid attribute must fail");
                let message = error.chain_message();
                assert!(
                    message.contains(webui_parser::codes::INVALID_IF_ATTRIBUTE),
                    "{message}"
                );
                let help = if attributes.starts_with("id=") {
                    "remove id"
                } else {
                    "use condition and an optional lazy"
                };
                assert!(message.contains(help), "{message}");
                assert!(message.contains("app-owner"), "{message}");
            }
        }
    }

    #[test]
    fn ordinary_and_lazy_components_use_one_compiled_ref_format() {
        for lazy in ["", " lazy"] {
            let template = format!(
                "<input w-ref=\"{{rootInput}}\"><if condition=\"show\"{lazy}><button w-ref=\"{{action}}\">Action</button></if>"
            );
            let app = create_app_dir(&[
                ("index.html", "<app-owner></app-owner>"),
                ("app-owner.html", &template),
                ("app-owner.ts", "export {};"),
            ]);
            let mut options = default_options(app.path());
            options.plugin = Some(Plugin::WebUI);
            let built = build(options).unwrap();
            let metadata: serde_json::Value =
                serde_json::from_str(built.component_template_json("app-owner").unwrap()).unwrap();
            assert_eq!(metadata["v"], 8);
            assert_eq!(metadata["rf"], serde_json::json!([["rootInput", 1]]));
            assert_eq!(metadata["l"], serde_json::json!([3, 1]));
            let block = if lazy.is_empty() {
                metadata["b"][0].clone()
            } else {
                serde_json::from_str(built.component_template_json("app-owner::lazy:@0").unwrap())
                    .unwrap()
            };
            assert_eq!(block["rf"], serde_json::json!([["action", 1]]));
            assert_eq!(block["l"], serde_json::json!([3, 1]));
        }
    }

    #[test]
    fn static_only_assets_reject_protocol_backed_lazy_bodies() {
        let app = create_app_dir(&[
            ("index.html", "<app-owner></app-owner>"),
            (
                "app-owner.html",
                r#"<if condition="show" lazy><p>Body</p></if>"#,
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["app-owner".into()];
        let error = build(options)
            .err()
            .expect("incompatible asset delivery mode");
        let message = error.chain_message();
        assert!(message.contains(webui_parser::codes::COMPONENT_ASSETS_WITH_LAZY));
        assert!(
            message.contains("lazy regions cannot be used inside static component assets"),
            "{message}"
        );
        assert!(message.contains("<if lazy>"), "{message}");
        assert!(!message.contains("inventory API"), "{message}");
    }

    #[test]
    fn progressive_checkpoints_deliver_active_hostless_body_resources() {
        let app = create_app_dir(&[
            ("index.html", "<html><head><script type=\"module\" async src=\"./index.js\"></script></head><body><stream-owner></stream-owner></body></html>"),
            ("stream-owner.html", r#"<boundary name="region"><if condition="shown" lazy><p>Streamed inline body</p><for each="item in items"><span>{{item}}</span></for></if></boundary>"#),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let protocol = Protocol::new(build(options).unwrap().protocol);
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        for shown in [false, true] {
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render_streaming(
                    &protocol,
                    &serde_json::json!({"shown": shown, "items": ["one"]}),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            assert_eq!(writer.buf.contains("Streamed inline body"), shown);
            assert!(!writer.buf.contains(r#""templates":"#));
        }
    }

    #[test]
    fn light_build_uses_light_unless_component_authors_shadow() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<my-card></my-card><shadow-card></shadow-card>",
            ),
            ("my-card.html", "<p>content</p>"),
            (
                "shadow-card.html",
                r#"<template shadowrootmode="open"><p>shadow</p></template>"#,
            ),
        ]);

        let result = build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            dom: DomStrategy::Light,
            ..BuildOptions::default()
        })
        .unwrap();
        assert!(!result.protocol.component_uses_shadow_dom("my-card"));
        assert!(result.protocol.component_uses_shadow_dom("shadow-card"));
        let light_html: String = result.protocol.fragments["my-card"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(!light_html.contains("shadowrootmode"));

        let shadow_html: String = result.protocol.fragments["shadow-card"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(shadow_html.contains(r#"<template shadowrootmode="open">"#));
    }

    #[test]
    fn build_defaults_unwrapped_components_to_shadow() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<p>content</p>"),
        ]);

        let result = build(default_options(app.path())).unwrap();
        assert!(result.protocol.component_uses_shadow_dom("my-card"));
        let html: String = result.protocol.fragments["my-card"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(html.contains(r#"<template shadowrootmode="open">"#));
    }

    #[test]
    fn build_rejects_slot_in_unwrapped_light_component() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div><slot></slot></div>"),
        ]);

        let error = build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            dom: DomStrategy::Light,
            ..BuildOptions::default()
        })
        .expect_err("unwrapped Light DOM slot must fail the build");

        assert!(
            error.chain_message().contains("[light-dom-slot]"),
            "unexpected build error: {}",
            error.chain_message()
        );
    }

    #[test]
    fn retained_build_finalizes_projection_without_recompiling_templates_or_css() {
        let app = create_app_dir(&[
            ("index.html", "<app-owner></app-owner>"),
            (
                "app-owner.html",
                r#"<if condition="open" lazy><p>{{serverOnly}}</p></if>"#,
            ),
            ("app-owner.ts", "export {};"),
            ("app-owner.css", ":host { display: block; }"),
        ]);
        let options = || BuildOptions {
            app_dir: app.path().to_path_buf(),
            plugin: Some(Plugin::WebUI),
            modules_out: Some(app.path().join(".webui")),
            ..BuildOptions::default()
        };
        let prepared = prepare_build(options()).unwrap();
        let generated = prepared.lazy_scripts_module().unwrap().clone();
        let packs = prepared.lazy_pack_files().to_vec();
        assert!(prepared.component_asset_files().is_empty());
        prepared.write_modules().unwrap();
        let module = app.path().join(".webui/lazy.webui.js");
        let modified = fs::metadata(&module).unwrap().modified().unwrap();
        prepared.write_modules().unwrap();
        assert_eq!(fs::metadata(module).unwrap().modified().unwrap(), modified);

        let manifest_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("app-owner.ts", "source")],
            &[("app-owner.js", "output")],
            &[(
                "app-owner",
                "app-owner.ts",
                &["app-owner.js"],
                &["open"],
                &["open"],
            )],
        );
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut complete_options = options();
        complete_options.projection_manifests = vec![manifest.clone().into()];
        let expected = build(complete_options).unwrap();
        for name in ["index.html", "app-owner.html", "app-owner.css"] {
            fs::remove_file(app.path().join(name)).unwrap();
        }
        let actual = prepared.finish(vec![manifest.into()]).unwrap();
        assert_eq!(
            serde_json::to_value(&actual.protocol).unwrap(),
            serde_json::to_value(&expected.protocol).unwrap(),
        );
        assert_eq!(actual.css_files, expected.css_files);
        assert_eq!(actual.lazy_scripts_module, Some(generated));
        assert_eq!(actual.lazy_pack_files, packs);
        assert_eq!(
            actual.protocol.components["app-owner"].hydration_keys,
            ["open"]
        );
        assert_eq!(
            actual.protocol.client_fragments["app-owner::lazy:@0"].state_keys,
            ["open", "serverOnly"],
        );
    }

    #[test]
    fn retained_build_publishes_component_inputs_and_projects_by_default() {
        let app = create_app_dir(&[
            ("index.html", "<p>Entry</p>"),
            ("asset-card.html", "<p>{{title}}</p>"),
        ]);
        let prepared = prepare_build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            plugin: Some(Plugin::WebUI),
            modules_out: Some(app.path().join(".webui")),
            component_asset_roots: vec!["asset-card".into()],
            ..BuildOptions::default()
        })
        .unwrap();
        assert!(prepared.lazy_scripts_module().is_none());
        assert!(prepared.lazy_pack_files().is_empty());
        assert!(!prepared.component_asset_files().is_empty());
        prepared.write_modules().unwrap();
        for file in prepared.component_asset_files() {
            assert_eq!(
                fs::read_to_string(app.path().join(".webui").join(&file.name)).unwrap(),
                file.content
            );
        }
        fs::remove_file(app.path().join("index.html")).unwrap();
        let result = prepared.finish(Vec::new()).unwrap();
        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );
    }

    #[test]
    fn retained_build_validates_late_manifest_coverage_and_stale_outputs() {
        let app = create_app_dir(&[
            ("index.html", "<app-owner></app-owner>"),
            ("app-owner.html", "<p>{{title}}</p>"),
            ("app-owner.ts", "export {};"),
        ]);
        for stale in [false, true] {
            let prepared = prepare_build(BuildOptions {
                app_dir: app.path().to_path_buf(),
                plugin: Some(Plugin::WebUI),
                ..BuildOptions::default()
            })
            .unwrap();
            let components = [(
                "app-owner",
                "app-owner.ts",
                &["app-owner.js"][..],
                &["title"][..],
                &["title"][..],
            )];
            let json = projection::test_support::build_valid_manifest_json(
                app.path(),
                &[("app-owner.ts", "source")],
                &[("app-owner.js", "output")],
                if stale { &components } else { &[] },
            );
            let manifest =
                projection::test_support::write_manifest(app.path(), "projection.json", &json);
            if stale {
                fs::write(app.path().join("app-owner.js"), "changed after bundle").unwrap();
            }
            let error = prepared
                .finish(vec![manifest.into()])
                .err()
                .unwrap()
                .chain_message();
            assert!(
                error.contains(if stale { "PROJ-M004" } else { "PROJ-B001" }),
                "{error}"
            );
        }
    }

    #[test]
    fn pending_projection_unblocks_after_template_compilation() {
        let app = create_app_dir(&[("index.html", "<h1>Hello</h1>")]);
        let (source, completer) = projection_manifest_barrier();
        let options = BuildOptions {
            app_dir: app.path().to_path_buf(),
            plugin: Some(Plugin::WebUI),
            projection_manifests: vec![source],
            ..BuildOptions::default()
        };
        let handle = std::thread::spawn(move || build(options));
        let prepared = prepare_projection_manifests(&[]).unwrap();
        completer.complete(Ok(prepared));
        let result = handle.join().unwrap().unwrap();
        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );
    }

    #[test]
    fn streaming_entry_projects_without_a_manifest() {
        let app = create_app_dir(&[(
            "index.html",
            concat!(
                "<html><body>",
                r#"<boundary name="a"><p>{{one}}</p></boundary>"#,
                r#"<boundary name="b"><p>{{two}}</p></boundary>"#,
                "</body></html>",
            ),
        )]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);

        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );
        let boundary_names = |protocol: &WebUIProtocol| {
            protocol.fragments["index.html"]
                .fragments
                .iter()
                .filter_map(|fragment| match fragment.fragment.as_ref() {
                    Some(webui_protocol::web_ui_fragment::Fragment::Boundary(boundary)) => {
                        Some(boundary.name.clone())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(boundary_names(&result.protocol), ["a", "b"]);
        let decoded = WebUIProtocol::from_bytes(&result.protocol_bytes).unwrap();
        assert_eq!(boundary_names(&decoded), ["a", "b"]);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }

    #[test]
    fn streaming_entry_with_projection_manifest_does_not_warn() {
        let app = create_app_dir(&[(
            "index.html",
            concat!(
                "<html><body>",
                r#"<boundary name="a"><p>{{one}}</p></boundary>"#,
                "</body></html>",
            ),
        )]);
        let manifest_json =
            projection::test_support::build_valid_manifest_json(app.path(), &[], &[], &[]);
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest.into()];

        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );
        assert!(
            !result
                .warnings
                .iter()
                .any(|diag| diag.error_code() == Some(FULL_STATE_WARNING)),
            "a projected streaming build must not warn"
        );
    }

    #[test]
    fn source_projection_does_not_warn_for_scriptless_entries() {
        let app = create_app_dir(&[("index.html", "<html><body><p>{{one}}</p></body></html>")]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);

        let result = build(options).unwrap();

        assert!(
            !result
                .warnings
                .iter()
                .any(|diag| diag.error_code() == Some(FULL_STATE_WARNING)),
            "a non-streaming build must not warn about projection"
        );
    }

    #[test]
    fn test_build_keeps_scriptless_component_dormant_until_client_use() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><body><demo-card></demo-card></body></html>",
            ),
            ("demo-card.html", "<p>{{name}} {{serverTitle}}</p>"),
        ]);
        // An empty manifest fragment (no scripted components exist in this
        // app, so strict coverage trivially passes) still turns on
        // `InitialStateStrategy::Components`, letting scriptless components'
        // Rust-derived dormant surface (`None` hydration) take effect.
        let manifest_json =
            projection::test_support::build_valid_manifest_json(app.path(), &[], &[], &[]);
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest.into()];
        let result = build(options).unwrap();
        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );

        assert!(result
            .component_templates
            .iter()
            .any(|template| template.tag_name == "demo-card"));
        let component = result
            .protocol
            .components
            .get("demo-card")
            .expect("scriptless component metadata should be retained");
        assert!(component.hydration_keys.is_empty());
        assert_eq!(component.navigation_keys, ["name", "serverTitle"]);
        assert!(component.is_template_host);
        assert!(component.has_client_template);

        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let state = serde_json::json!({ "name": "Server rendered" });
        let protocol = Protocol::new(result.protocol.clone());
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        assert!(writer.buf.contains("Server rendered"));
        assert!(writer.buf.contains(r#""state":{}"#));
        assert!(writer.buf.contains(r#""staticHosts":["demo-card"]"#));
        assert!(!writer.buf.contains(r#""templates":"#));
    }

    #[test]
    fn test_build_treats_sibling_component_script_as_scripted() {
        let app = create_app_dir(&[
            ("index.html", "<demo-card></demo-card>"),
            (
                "demo-card.html",
                r#"<button @click="{onClick()}">{{name}}</button>"#,
            ),
            (
                "demo-card.ts",
                "import { WebUIElement } from '@microsoft/webui-framework';\n\
                 class DemoCard extends WebUIElement { onClick() {} }\n\
                 DemoCard.define('demo-card');",
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let result = build(options).unwrap();

        let template = result
            .component_templates
            .iter()
            .find(|template| template.tag_name == "demo-card")
            .unwrap();
        assert!(template.template_json.contains(r#""eg":[["click""#));
    }

    #[test]
    fn test_build_populates_component_hydration_keys_from_managed_proof() {
        let app = create_app_dir(&[
            ("index.html", "<demo-card></demo-card>"),
            ("demo-card.html", "<p>{{name}}</p>"),
            (
                "demo-card.ts",
                "import { WebUIElement, attr, observable } from '@microsoft/webui-framework';\n\
                 class DemoCard extends WebUIElement {\n\
                 @observable name = '';\n\
                 @attr({ attribute: 'cta-href' }) ctaHref = '/x';\n\
                 @observable count = 0;\n\
                 }\n\
                 DemoCard.define('demo-card');",
            ),
        ]);
        // A managed browser build proves the final source and output even
        // when the same-named source cannot establish a surface on its own.
        let manifest_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("demo-card.ts", "source")],
            &[("demo-card.js", "output")],
            &[(
                "demo-card",
                "demo-card.ts",
                &["demo-card.js"],
                &["count", "ctaHref", "name"],
                &["count", "ctaHref", "name"],
            )],
        );
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest.into()];
        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );
        let component = result.protocol.components.get("demo-card").unwrap();
        assert_eq!(
            component.hydration_mode,
            webui_protocol::StateProjectionMode::Keys as i32
        );
        assert_eq!(component.hydration_keys, vec!["count", "ctaHref", "name"]);
        assert_eq!(
            component.navigation_mode,
            Some(webui_protocol::StateProjectionMode::Keys as i32)
        );
        assert_eq!(component.navigation_keys, vec!["count", "ctaHref", "name"]);
    }

    #[test]
    fn test_build_projects_indeterminate_state_and_rejects_scriptless_indeterminate() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><tri-check></tri-check></body></html>",
            ),
            (
                "tri-check.html",
                concat!(
                    r#"<input type="checkbox" :checked="{{done}}" :indeterminate="{{mixed}}" />"#,
                    r#"<p>{{serverLabel}}</p>"#,
                ),
            ),
            (
                "tri-check.ts",
                "import { WebUIElement } from '@microsoft/webui-framework';
                 class TriCheck extends WebUIElement {}
                 TriCheck.define('tri-check');",
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        assert!(built.protocol.hydration_reads.contains_key("tri-check"));

        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let protocol = Protocol::new(built.protocol);
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &protocol,
                &serde_json::json!({
                    "done": false,
                    "mixed": true,
                    "serverLabel": "Select all",
                    "unused": "omitted",
                }),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        assert!(writer.buf.contains("Select all"));
        assert!(
            writer.buf.contains(r#""state":{"mixed":true}"#),
            "expected projected indeterminate state in {}",
            writer.buf
        );

        let scriptless = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><static-check></static-check></body></html>",
            ),
            (
                "static-check.html",
                r#"<input type="checkbox" :indeterminate="{{mixed}}" />"#,
            ),
        ]);
        let mut scriptless_opts = default_options(scriptless.path());
        scriptless_opts.plugin = Some(Plugin::WebUI);
        let err = build(scriptless_opts).expect_err("scriptless :indeterminate must fail");
        let WebUIError::Parse {
            source: webui_parser::ParserError::Template(diag),
            ..
        } = &err
        else {
            panic!("expected structured template diagnostic, got: {err:?}");
        };
        assert_eq!(
            diag.error_code(),
            Some(webui_parser::codes::SCRIPTLESS_CLIENT_PROPERTY),
            "unexpected diagnostic: {diag}"
        );
    }

    #[test]
    fn test_build_unions_template_event_state_with_empty_script_projection() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><demo-card></demo-card></body></html>",
            ),
            (
                "demo-card.html",
                concat!(
                    "<p>{{serverTitle}}</p>",
                    r#"<button @click="{open(selection.id)}">Selection</button>"#,
                    r#"<for each="project in shell.nav.canvas_projects">"#,
                    r#"<button @click="{open(project.id)}">Project</button></for>"#,
                    r#"<button @click="{open(shell.title.length)}">Length</button>"#,
                    r#"<button @click="{open(shell.full.length, shell.full)}">Full value</button>"#,
                    r#"<for each="name in shell.names">"#,
                    r#"<button @click="{open(name.length)}">Name length</button></for>"#,
                ),
            ),
            (
                "demo-card.ts",
                "import { WebUIElement } from '@microsoft/webui-framework';
                 class DemoCard extends WebUIElement { open() {} }
                 DemoCard.define('demo-card');",
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let automatic = build(options.clone()).unwrap();
        let automatic_component = &automatic.protocol.components["demo-card"];
        assert_eq!(
            automatic_component.hydration_mode(),
            webui_protocol::StateProjectionMode::None
        );
        assert_eq!(
            automatic_component.navigation_keys,
            ["serverTitle", "shell"]
        );
        assert!(automatic.protocol.hydration_reads.contains_key("demo-card"));
        let json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("demo-card.ts", "source")],
            &[("demo-card.js", "output")],
            &[("demo-card", "demo-card.ts", &["demo-card.js"], &[], &[])],
        );
        let manifest =
            projection::test_support::write_manifest(app.path(), "projection.json", &json);
        options.projection_manifests = vec![manifest.into()];
        let result = build(options).unwrap();
        assert_eq!(
            automatic.protocol.hydration_reads,
            result.protocol.hydration_reads
        );
        let component = &result.protocol.components["demo-card"];
        assert!(component.hydration_keys.is_empty());
        assert_eq!(component.navigation_keys, ["serverTitle", "shell"]);

        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let protocol = Protocol::new(result.protocol);
        let render = |state: &serde_json::Value| {
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    state,
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            writer.buf
        };
        let state = serde_json::json!({
            "serverTitle": "Already rendered",
            "selection": {"id": "target"},
            "shell": {
                "names": ["Alpha", "Beta"],
                "nav": {"canvas_projects": [{"id": "canvas-1"}]},
                "title": "Example",
            }
        });
        let small = render(&state);
        assert!(small.contains("Already rendered"));
        assert!(small.contains(
            r#""state":{"selection":{"id":"target"},"shell":{"names":["Alpha","Beta"],"nav":{"canvas_projects":[{"id":"canvas-1"}]},"title":"Example"}}"#
        ));
        let mut long = state.clone();
        let text = "a🌍".repeat(2048);
        long["shell"]["title"] = serde_json::Value::String(text.clone());
        long["shell"]["names"] = serde_json::json!(["short", text]);
        let compact = render(&long);
        assert!(!compact.contains(&text));
        assert!(compact.contains(r#""title":{"length":10240}"#));
        assert!(compact.contains(r#""names":["short",{"length":10240}]"#));
        long["shell"]["full"] = serde_json::Value::String(text.clone());
        assert!(render(&long).contains(&format!(r#""full":"{text}""#)));
        let unused = serde_json::Value::String("x".repeat(128 * 1024));
        let mut extra = state;
        extra["shell"]["unused"] = unused.clone();
        extra["shell"]["nav"]["unused"] = unused.clone();
        extra["shell"]["nav"]["canvas_projects"][0]["unused"] = unused;
        assert!(render(&extra) == small, "unused state changed the response");

        // Navigation already needed the whole repeated shell. Only selection
        // is new to navigation: the event requires its id, not its siblings.
        extra["selection"]["unused"] = serde_json::Value::String("y".repeat(128 * 1024));
        let raw = protocol
            .render_partial_json(&extra.to_string(), "index.html", "/", "")
            .unwrap();
        let partial: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(
            partial["state"]["selection"] == serde_json::json!({"id": "target"}),
            "event-only selection returned {} bytes",
            partial["state"]["selection"].to_string().len()
        );
        assert_eq!(partial["state"]["shell"], extra["shell"]);
        let owned = protocol
            .render_partial(extra.clone(), "index.html", "/", "")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&owned).unwrap(),
            partial
        );
        let prepared = protocol
            .prepare_partial(extra, "index.html", "/", "")
            .unwrap();
        assert_eq!(serde_json::to_value(prepared).unwrap(), partial);
    }

    #[test]
    fn event_only_navigation_uses_the_reachable_shape_with_no_whole_keys() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    r#"<route path="/choose" component="action-card" exact />"#,
                    r#"<route path="/read" component="read-card" exact />"#,
                ),
            ),
            (
                "action-card.html",
                concat!(
                    r#"<template shadowrootmode="open" @click="{choose(shell.id, shell.rows.1.id, "#,
                    r#"shell.rows.3, shell.text.length, whole, whole.id, missing.id, $webui)}">"#,
                    "<button>Choose</button></template>",
                ),
            ),
            ("action-card.ts", "export {};"),
            ("read-card.html", "<p>{{shell.title}}</p>"),
        ]);
        let manifest = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("action-card.ts", "source")],
            &[("app.js", "output")],
            &[("action-card", "action-card.ts", &["app.js"], &[], &[])],
        );
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![projection::test_support::write_manifest(
            app.path(),
            "projection.json",
            &manifest,
        )
        .into()];
        let build = build(options).unwrap();
        assert!(build.protocol.components["action-card"]
            .navigation_keys
            .is_empty());
        let protocol = Protocol::from_bytes(&build.protocol_bytes).unwrap();
        let input = r#"{
          "shell":{"id":0}, "s\u0068ell":{
            "id":1,"\u0069d":2,
            "rows":[0,{"id":"old"},2,3,4], "rows":[0,{"unused":1},2,{"whole":true},4],
            "text":"a🌍","unused":"drop"
          }, "whole":{ "n":1e2 }, "$webui":{"private":true}
        }"#;
        let state: serde_json::Value = serde_json::from_str(input).unwrap();
        let expected = serde_json::json!({
            "shell":{"id":2,"rows":[null,{},null,{"whole":true},null],"text":"a🌍"},
            "whole":state["whole"]
        });
        let partial = |input, path, inv| {
            let json = protocol
                .render_partial_json(input, "index.html", path, inv)
                .unwrap();
            serde_json::from_str::<serde_json::Value>(&json).unwrap()
        };
        let first = partial(input, "/choose", "");
        assert_eq!(first["state"], expected);
        assert!(first.get("templates").is_none());
        let cached = partial(
            input,
            "/choose",
            first["styleInventory"].as_str().unwrap_or_default(),
        );
        assert!(cached.get("templates").is_none());
        assert_eq!(cached["state"], expected);
        let owned = protocol
            .prepare_partial(state.clone(), "index.html", "/choose", "")
            .unwrap();
        assert!(owned.is_match());
        assert_eq!(serde_json::to_value(owned).unwrap()["state"], expected);
        assert_eq!(
            partial(input, "/read", "")["state"],
            serde_json::json!({"shell":state["shell"]})
        );
        assert!(protocol
            .render_partial_json(input, "index.html", "/choose", "")
            .unwrap()
            .contains(r#""whole":{ "n":1e2 }"#));
        for (input, expected) in [
            (
                r#"{"shell":{"text":{"length":0,"other":1}}}"#,
                serde_json::json!({"shell":{"text":{"length":0}}}),
            ),
            (
                r#"{"shell":{"text":null,"rows":"invalid"}}"#,
                serde_json::json!({"shell":{"text":null,"rows":null}}),
            ),
            (r#"{"shell":"invalid"}"#, serde_json::json!({"shell":null})),
            ("[]", serde_json::json!({})),
        ] {
            assert_eq!(partial(input, "/choose", "")["state"], expected);
            let owned = protocol
                .prepare_partial(
                    serde_json::from_str(input).unwrap(),
                    "index.html",
                    "/choose",
                    "",
                )
                .unwrap();
            assert_eq!(serde_json::to_value(owned).unwrap()["state"], expected);
        }
        for invalid in [
            r#"{"shell":{"id":1,"ignored":"\uD800"}}"#,
            r#"{"shell":{"rows":[1e9999]},"shell":{}}"#,
            r#"{"unselected": [}"#,
        ] {
            assert!(matches!(
                protocol.render_partial_json(invalid, "index.html", "/choose", ""),
                Err(webui_handler::HandlerError::InvalidState(_))
            ));
        }
    }

    #[test]
    fn narrow_hydration_preserves_shared_reads_and_only_active_lazy_state() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><action-card></action-card><read-card></read-card><other-card></other-card></body></html>",
            ),
            (
                "action-card.html",
                concat!(
                    r#"<button @click="{open(shell.action.id, options, body.length)}">Action</button>"#,
                    r#"<if condition="show" lazy><button @click="{open(preview.id, body)}">{{shell.preview.label}}</button></if>"#,
                ),
            ),
            ("action-card.ts", "export {};"),
            ("read-card.html", "<b>{{shell.shared.title}}</b>"),
            ("other-card.html", "<p>{{unrelated.title}}</p>"),
        ]);
        let json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("action-card.ts", "source")],
            &[("action-card.js", "output")],
            &[(
                "action-card",
                "action-card.ts",
                &["action-card.js"],
                &["options"],
                &["options"],
            )],
        );
        let manifest =
            projection::test_support::write_manifest(app.path(), "projection.json", &json);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest.into()];
        let build = build(options).unwrap();
        assert!(!build.protocol.hydration_reads.contains_key("read-card"));
        assert!(!build.protocol.hydration_reads.contains_key("other-card"));
        let protocol = Protocol::from_bytes(&build.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let render = |show| {
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &serde_json::json!({
                        "show": show,
                        "options": {"authored": {"whole": true}},
                        "shell": {
                            "action": {"id": "a", "debug": "unused"},
                            "shared": {"title": "Visible", "debug": "unused"},
                            "preview": {"label": "Preview", "debug": "unused"}
                        },
                        "preview": {"id": "p", "debug": "unused"}
                    }),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            writer.buf
        };
        let closed = render(false);
        assert!(closed.contains("<b>Visible</b>"));
        assert!(closed.contains(
            r#""state":{"options":{"authored":{"whole":true}},"shell":{"action":{"id":"a"}}}"#
        ));
        let open = render(true);
        assert!(open.contains("Preview"));
        assert!(open.contains(
            r#""state":{"options":{"authored":{"whole":true}},"preview":{"id":"p"},"shell":{"action":{"id":"a"}}}"#
        ));
        for show in [false, true] {
            let text = "note".repeat(1024);
            let state = serde_json::json!({
                "show":show, "options":{"authored":"whole"}, "shell":{"action":{"id":"a"},"unused":"whole"},
                "preview":{"id":"p","unused":"drop"}, "body": text
            });
            let mut page = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", "/"),
                    &mut page,
                )
                .unwrap();
            assert!(page.buf.contains(&format!(r#""body":"{text}""#)));
            let json = protocol
                .render_partial_json(&state.to_string(), "index.html", "/", "")
                .unwrap();
            let partial: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(partial["state"]["options"], state["options"]);
            assert_eq!(partial["state"]["shell"], state["shell"]);
            assert_eq!(partial["state"]["body"], state["body"]);
            assert_eq!(
                partial["state"].get("preview"),
                show.then(|| serde_json::json!({"id":"p"})).as_ref()
            );
        }
    }

    #[test]
    fn narrow_streaming_projection_applies_to_checkpoints_and_updates() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    r#"<boundary name="first"><action-card></action-card></boundary>"#,
                    r#"<boundary name="second"><action-card></action-card></boundary>"#,
                    r#"<boundary name="third"><other-card></other-card></boundary>"#,
                    "</body></html>",
                ),
            ),
            (
                "action-card.html",
                r#"<button @click="{open(shell.nav.target.id)}">Open</button>"#,
            ),
            ("action-card.ts", "export {};"),
            (
                "other-card.html",
                r#"<button @click="{open(shell.nav.other.id)}">Other</button>"#,
            ),
            ("other-card.ts", "export {};"),
        ]);
        let json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[
                ("action-card.ts", "source"),
                ("other-card.ts", "other-source"),
            ],
            &[
                ("action-card.js", "output"),
                ("other-card.js", "other-output"),
            ],
            &[
                (
                    "action-card",
                    "action-card.ts",
                    &["action-card.js"],
                    &[],
                    &[],
                ),
                ("other-card", "other-card.ts", &["other-card.js"], &[], &[]),
            ],
        );
        let manifest =
            projection::test_support::write_manifest(app.path(), "projection.json", &json);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest.into()];
        let build = build(options).unwrap();
        let protocol = Protocol::from_bytes(&build.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let render = |unused: &str| {
            let mut writer = StringWriter { buf: String::new() };
            let opts = RenderOptions::new("index.html", "/");
            {
                let mut stream = handler
                    .stream_response(&protocol, &opts, &mut writer)
                    .unwrap();
                let first = stream
                    .start(serde_json::json!({"shell": {
                        "nav": {"target": {"id": "first", "unused": unused}, "other": {"id": "third"}},
                        "unused": unused
                    }}))
                    .unwrap()
                    .boundary
                    .unwrap();
                stream
                    .resume_current(first.instance_id, webui_handler::BoundaryMode::Updatable)
                    .unwrap();
                stream
                    .update(
                        first.instance_id,
                        &serde_json::json!({"shell": {
                            "nav": {"target": {"id": "updated", "unused": unused}}
                        }}),
                    )
                    .unwrap();
                let second = stream.advance().unwrap().boundary.unwrap();
                stream
                    .resume_current(second.instance_id, webui_handler::BoundaryMode::Final)
                    .unwrap();
                let third = stream.advance().unwrap().boundary.unwrap();
                stream
                    .resume_current(third.instance_id, webui_handler::BoundaryMode::Final)
                    .unwrap();
                assert!(stream.advance().unwrap().done);
            }
            writer.buf
        };
        let small = render("");
        let large = render(&"x".repeat(128 * 1024));
        assert!(large == small, "unused state changed the streamed response");
        let state = r#"{"shell":{"nav":{"target":{"id":"first"}}}}"#;
        assert_eq!(small.matches(&format!(r#""state":{state}"#)).count(), 1);
        assert!(small.contains(r#"[1,2,0,{"shell":{"nav":{"target":{"id":"updated"}}}}]"#));
        assert_eq!(small.matches(r#""stateRef":0"#).count(), 1);
        assert!(small.contains(r#""state":{"shell":{"nav":{"other":{"id":"third"}}}}"#));
    }

    #[test]
    fn reactive_conditional_and_repeat_branches_project_template_only_paths_narrowly() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    "<header-bar></header-bar>",
                    "<scripted-banner></scripted-banner>",
                    "<fixture-card></fixture-card>",
                    "</body></html>",
                ),
            ),
            (
                "header-bar.html",
                "<header>{{strings.headerTitle}}</header>",
            ),
            (
                "scripted-banner.html",
                "<section><h2>{{strings.bannerTitle}}</h2><span>{{badge}}</span></section>",
            ),
            (
                "scripted-banner.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class ScriptedBanner extends WebUIElement {\n",
                    "  @observable badge = '';\n",
                    "}\n",
                    "ScriptedBanner.define('scripted-banner');\n",
                ),
            ),
            (
                "fixture-card.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<h1>{{strings.pageTitle}}</h1>"#,
                    r#"<p>{{strings.footer}}</p>"#,
                    r#"<p>{{pageTitle}}</p>"#,
                    r#"<if condition="serverOnly"><span>{{strings.serverOnly}} {{serverOnlyLabel}}</span></if>"#,
                    r#"<for each="row in strings.staticList"><span>{{row.name}}</span></for>"#,
                    r#"<for each="row in serverRows"><span>{{row.summary}}</span></for>"#,
                    r#"<if condition="visible"><button aria-label="{{strings.close}}">Close</button></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "fixture-card.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class FixtureCard extends WebUIElement {\n",
                    "  @observable visible!: boolean;\n",
                    "}\n",
                    "FixtureCard.define('fixture-card');\n",
                ),
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let automatic = build(options.clone()).unwrap();

        let manifest_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[
                ("fixture-card.ts", "source"),
                ("scripted-banner.ts", "banner-source"),
            ],
            &[
                ("fixture-card.js", "output"),
                ("scripted-banner.js", "banner-output"),
            ],
            &[
                (
                    "fixture-card",
                    "fixture-card.ts",
                    &["fixture-card.js"],
                    &["visible"],
                    &["visible"],
                ),
                (
                    "scripted-banner",
                    "scripted-banner.ts",
                    &["scripted-banner.js"],
                    &["badge"],
                    &["badge"],
                ),
            ],
        );
        let manifest =
            projection::test_support::write_manifest(app.path(), "projection.json", &manifest_json);
        options.projection_manifests = vec![manifest.into()];
        let managed = build(options).unwrap();
        assert_eq!(
            automatic.protocol.hydration_reads,
            managed.protocol.hydration_reads
        );
        assert!(!automatic
            .protocol
            .hydration_reads
            .contains_key("header-bar"));
        assert!(!automatic
            .protocol
            .hydration_reads
            .contains_key("scripted-banner"));

        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let extract_state = |html: &str| -> serde_json::Value {
            let marker = r#"<script type="application/json" id="webui-data">"#;
            let start = html.find(marker).unwrap() + marker.len();
            let end = html[start..].find("</script>").unwrap();
            let bootstrap: serde_json::Value =
                serde_json::from_str(&html[start..start + end]).unwrap();
            bootstrap["state"].clone()
        };

        for visible in [false, true] {
            let state = serde_json::json!({
                "badge": "New",
                "visible": visible,
                "pageTitle": "Static SSR Title",
                "serverOnly": false,
                "serverOnlyLabel": "Never toggles on client",
                "serverRows": [{"summary": "SSR only row"}],
                "strings": {
                    "headerTitle": "Static Header",
                    "bannerTitle": "Static Banner",
                    "pageTitle": "Static Card Heading",
                    "footer": "Static Card Footer",
                    "serverOnly": "Static Conditional Text",
                    "staticList": [{"name": "Static Row"}],
                    "close": "Localized Close",
                    "unused": "Must stay excluded from bootstrap",
                },
                "unrelated": "Also excluded",
            });

            for built in [&automatic, &managed] {
                let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
                let mut writer = StringWriter { buf: String::new() };
                handler
                    .render(
                        &protocol,
                        &state,
                        &RenderOptions::new("index.html", "/"),
                        &mut writer,
                    )
                    .unwrap();
                assert!(writer.buf.contains("Static Header"));
                assert!(writer.buf.contains("Static Banner"));
                assert!(writer.buf.contains("Static Card Heading"));
                assert!(writer.buf.contains("Static Row"));
                assert_eq!(
                    extract_state(&writer.buf),
                    serde_json::json!({
                        "badge": "New",
                        "visible": visible,
                        "strings": { "close": "Localized Close" }
                    })
                );
            }
        }
    }

    #[test]
    fn strict_leaf_pruning_keeps_only_mixed_sibling_and_guards_string_length_conflicts() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><mixed-card></mixed-card><reader-card></reader-card></body></html>",
            ),
            (
                "mixed-card.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<h1>{{strings.title}}</h1>"#,
                    r#"<p>{{strings.prefix}}: {{count}}</p>"#,
                    r#"<button @click="{open(sameComp.length, crossComp.length)}">Click</button>"#,
                    r#"<b>{{sameComp}}</b>"#,
                    r#"<if condition="visible"><span>{{strings.longLabel.length}}</span></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "mixed-card.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class MixedCard extends WebUIElement {\n",
                    "  @observable count = 0;\n",
                    "  @observable visible = false;\n",
                    "  open() {}\n",
                    "}\n",
                    "MixedCard.define('mixed-card');\n",
                ),
            ),
            ("reader-card.html", "<p>{{crossComp}}</p>"),
            (
                "reader-card.ts",
                concat!(
                    "import { WebUIElement } from '@microsoft/webui-framework';\n",
                    "export class ReaderCard extends WebUIElement {}\n",
                    "ReaderCard.define('reader-card');\n",
                ),
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let long_text = "x".repeat(2048);
        let state = serde_json::json!({
            "count": 3,
            "visible": false,
            "sameComp": long_text,
            "crossComp": long_text,
            "strings": {
                "title": "Static title must be pruned",
                "prefix": "Items",
                "longLabel": long_text,
                "unused": "Drop",
            },
        });
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        let marker = r#"<script type="application/json" id="webui-data">"#;
        let start = writer.buf.find(marker).unwrap() + marker.len();
        let end = writer.buf[start..].find("</script>").unwrap();
        let bootstrap: serde_json::Value =
            serde_json::from_str(&writer.buf[start..start + end]).unwrap();
        assert_eq!(
            bootstrap["state"],
            serde_json::json!({
                "count": 3,
                "visible": false,
                "sameComp": long_text,
                "crossComp": long_text,
                "strings": {
                    "prefix": "Items",
                    "longLabel": { "length": 2048 },
                },
            })
        );
    }

    #[test]
    fn reactive_projection_handles_compound_conditions_repeats_mixed_bindings_lazy_and_parents() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    "<reactive-shell></reactive-shell>",
                    "</body></html>",
                ),
            ),
            (
                "reactive-shell.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<h1>{{staticHeading}}</h1>"#,
                    r#"<p>{{mixed.prefix}}: {{count}}</p>"#,
                    r#"<if condition="visible && flags.canClose">"#,
                    r#"<for each="entry in nestedRows"><span>{{entry.label}} {{strings.nested}}</span></for>"#,
                    r#"<if condition="showInnerLazy" lazy><p>{{lazyOnly.text}}</p></if>"#,
                    r#"</if>"#,
                    r#"<for each="item in items">"#,
                    r#"<button aria-label="{{strings.remove}}">{{item.name}}</button>"#,
                    r#"</for>"#,
                    r#"<for each="row in staticRows">"#,
                    r#"<if condition="showDetails"><span aria-label="{{strings.details}}">{{row.detail}}</span></if>"#,
                    r#"</for>"#,
                    r#"<if condition="showLazy" lazy><button aria-label="{{lazyStrings.open}}">Open</button></if>"#,
                    r#"<child-panel :cart-items="{{items}}"></child-panel>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "reactive-shell.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class ReactiveShell extends WebUIElement {\n",
                    "  @observable count = 0;\n",
                    "  @observable visible = false;\n",
                    "  @observable items: Array<{ name: string }> = [];\n",
                    "  @observable showDetails = false;\n",
                    "  @observable showLazy = false;\n",
                    "}\n",
                    "ReactiveShell.define('reactive-shell');\n",
                ),
            ),
            (
                "child-panel.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<if condition="cartItems.length"><button aria-label="{{childStrings.checkout}}">Go</button></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "child-panel.ts",
                concat!(
                    "import { WebUIElement } from '@microsoft/webui-framework';\n",
                    "export class ChildPanel extends WebUIElement {}\n",
                    "ChildPanel.define('child-panel');\n",
                ),
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));

        let extract_state = |show_lazy: bool, show_inner_lazy: bool| -> serde_json::Value {
            let state = serde_json::json!({
                "staticHeading": "Omit me",
                "count": 1,
                "visible": false,
                "items": [{"name": "Ada"}],
                "showDetails": false,
                "showLazy": show_lazy,
                "showInnerLazy": show_inner_lazy,
                "mixed": { "prefix": "Total", "unused": "drop" },
                "flags": { "canClose": true, "unused": "drop" },
                "nestedRows": [{"label": "Row 1", "unused": "drop"}],
                "staticRows": [{"detail": "Secret detail", "unused": "drop"}],
                "strings": {
                    "nested": "Nested",
                    "remove": "Remove",
                    "details": "Details",
                    "unused": "drop",
                },
                "lazyOnly": { "text": "Inner lazy text", "unused": "drop" },
                "lazyStrings": { "open": "Lazy open", "unused": "drop" },
                "childStrings": { "checkout": "Checkout", "unused": "drop" },
            });
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            let marker = r#"<script type="application/json" id="webui-data">"#;
            let start = writer.buf.find(marker).unwrap() + marker.len();
            let end = writer.buf[start..].find("</script>").unwrap();
            let bootstrap: serde_json::Value =
                serde_json::from_str(&writer.buf[start..start + end]).unwrap();
            bootstrap["state"].clone()
        };

        // Inactive lazy regions must not pull lazyStrings or lazyOnly into initial bootstrap.
        let closed = extract_state(false, false);
        assert_eq!(
            closed,
            serde_json::json!({
                "childStrings": { "checkout": "Checkout" },
                "count": 1,
                "flags": { "canClose": true },
                "items": [{"name": "Ada"}],
                "mixed": { "prefix": "Total" },
                "nestedRows": [{"label": "Row 1"}],
                "showDetails": false,
                "showInnerLazy": false,
                "showLazy": false,
                "staticRows": [{"detail": "Secret detail"}],
                "strings": {
                    "details": "Details",
                    "nested": "Nested",
                    "remove": "Remove",
                },
                "visible": false,
            })
        );

        // When the top-level lazy region is active on SSR, its narrow read is included.
        let open = extract_state(true, false);
        assert_eq!(
            open["lazyStrings"],
            serde_json::json!({ "open": "Lazy open" })
        );
        assert!(open.get("lazyOnly").is_none());
        assert!(open.get("staticHeading").is_none());
    }

    #[test]
    fn reactive_streaming_checkpoint_projects_inactive_conditional_strings_narrowly() {
        let app = create_app_dir(&[
            (
                "index.html",
                r#"<html><head></head><body><boundary name="panel"><fixture-card></fixture-card></boundary></body></html>"#,
            ),
            (
                "fixture-card.html",
                r#"<template shadowrootmode="open"><if condition="visible"><button aria-label="{{strings.close}}">Close</button></if></template>"#,
            ),
            (
                "fixture-card.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class FixtureCard extends WebUIElement {\n",
                    "  @observable visible!: boolean;\n",
                    "}\n",
                    "FixtureCard.define('fixture-card');\n",
                ),
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let mut writer = StringWriter { buf: String::new() };
        let opts = RenderOptions::new("index.html", "/");
        {
            let mut stream = handler
                .stream_response(&protocol, &opts, &mut writer)
                .unwrap();
            let boundary = stream
                .start(serde_json::json!({
                    "visible": false,
                    "strings": { "close": "Localized Close", "unused": "Drop" },
                    "unrelated": "Drop",
                }))
                .unwrap()
                .boundary
                .unwrap();
            stream
                .resume_current(boundary.instance_id, webui_handler::BoundaryMode::Final)
                .unwrap();
            assert!(stream.advance().unwrap().done);
        }
        assert!(writer
            .buf
            .contains(r#""state":{"strings":{"close":"Localized Close"},"visible":false}"#));
        assert!(!writer.buf.contains("Drop"));
    }

    #[test]
    fn mountable_descendants_project_free_reads_and_respect_bound_props_and_lazy_gates() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    r#"<route path="/" component="modal-host"></route>"#,
                    r#"<route path="/static" component="confirm-dialog"></route>"#,
                    "</body></html>",
                ),
            ),
            (
                "modal-host.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<if condition="visible"><wrapper-box></wrapper-box></if>"#,
                    r#"<if condition="showLazy" lazy><lazy-dialog></lazy-dialog></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "modal-host.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class ModalHost extends WebUIElement {\n",
                    "  @observable visible = false;\n",
                    "  @observable showLazy = false;\n",
                    "}\n",
                    "ModalHost.define('modal-host');\n",
                ),
            ),
            (
                "wrapper-box.html",
                r#"<template shadowrootmode="open"><confirm-dialog label="Custom"></confirm-dialog></template>"#,
            ),
            (
                "confirm-dialog.html",
                r#"<template shadowrootmode="open"><button aria-label="{{strings.confirm}}">{{label}}</button></template>"#,
            ),
            (
                "lazy-dialog.html",
                r#"<template shadowrootmode="open"><p>{{lazyStrings.open}}</p></template>"#,
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();

        let modal_meta = built.component_template_json("modal-host").unwrap();
        let wrapper_meta = built.component_template_json("wrapper-box").unwrap();
        assert!(
            modal_meta.contains(r#""ds":["lazyStrings","strings"]"#)
                || modal_meta.contains(r#""ds":["strings","lazyStrings"]"#),
            "modal-host template_json should capture descendant roots: {modal_meta}"
        );
        assert!(
            wrapper_meta.contains(r#""ds":["strings"]"#),
            "wrapper-box template_json should capture free child roots (excluding bound label): {wrapper_meta}"
        );

        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let extract = |route: &str, show_lazy: bool| -> serde_json::Value {
            let state = serde_json::json!({
                "visible": false,
                "showLazy": show_lazy,
                "label": "Global Label Must Stay Excluded",
                "strings": { "confirm": "Are you sure?", "unused": "Drop" },
                "lazyStrings": { "open": "Lazy Opened", "unused": "Drop" },
            });
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", route),
                    &mut writer,
                )
                .unwrap();
            let marker = r#"<script type="application/json" id="webui-data">"#;
            let start = writer.buf.find(marker).unwrap() + marker.len();
            let end = writer.buf[start..].find("</script>").unwrap();
            let bootstrap: serde_json::Value =
                serde_json::from_str(&writer.buf[start..start + end]).unwrap();
            bootstrap["state"].clone()
        };

        // Dynamic route with closed lazy: includes strings.confirm only, drops bound label & lazyStrings.
        assert_eq!(
            extract("/", false),
            serde_json::json!({
                "visible": false,
                "showLazy": false,
                "strings": { "confirm": "Are you sure?" },
            })
        );
        // Dynamic route with open lazy: also projects lazyStrings.open narrowly.
        assert_eq!(
            extract("/", true),
            serde_json::json!({
                "visible": false,
                "showLazy": true,
                "strings": { "confirm": "Are you sure?" },
                "lazyStrings": { "open": "Lazy Opened" },
            })
        );
        // Static-only route rendering <confirm-dialog> directly: zero bootstrap state!
        assert_eq!(extract("/static", false), serde_json::json!({}));
    }

    #[test]
    fn shared_named_repeat_and_multi_callsite_children_never_drop_needed_reads() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    r#"<route path="/" component="home-page"></route>"#,
                    r#"<route path="/page-b" component="badge-chip"></route>"#,
                    "</body></html>",
                ),
            ),
            (
                "home-page.html",
                "<repeat-host></repeat-host><parent-a></parent-a>",
            ),
            (
                "repeat-host.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<for id="row-tpl" each="row in liveRows"><if condition="visible"><span>{{row.title}}</span></if></for>"#,
                    r#"<for id="row-tpl" each="row in archivedRows" />"#,
                    r#"</template>"#,
                ),
            ),
            (
                "repeat-host.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class RepeatHost extends WebUIElement {\n",
                    "  @observable visible = false;\n",
                    "  @observable liveRows: Array<{ title: string }> = [];\n",
                    "}\n",
                    "RepeatHost.define('repeat-host');\n",
                ),
            ),
            (
                "parent-a.html",
                r#"<template shadowrootmode="open"><badge-chip open="{{isOpen}}"></badge-chip></template>"#,
            ),
            (
                "parent-a.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class ParentA extends WebUIElement {\n",
                    "  @observable isOpen = false;\n",
                    "}\n",
                    "ParentA.define('parent-a');\n",
                ),
            ),
            (
                "badge-chip.html",
                r#"<template shadowrootmode="open"><if condition="open"><span>{{strings.tip}}</span></if></template>"#,
            ),
            (
                "badge-chip.ts",
                concat!(
                    "import { WebUIElement } from '@microsoft/webui-framework';\n",
                    "export class BadgeChip extends WebUIElement {}\n",
                    "BadgeChip.define('badge-chip');\n",
                ),
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));

        let extract = |route: &str| -> serde_json::Value {
            let state = serde_json::json!({
                "visible": false,
                "isOpen": false,
                "open": true,
                "liveRows": [{ "title": "Live", "extra": "keep-whole" }],
                "archivedRows": [{ "title": "Archived", "unused": "drop" }],
                "strings": { "tip": "Helpful tip", "unused": "drop" },
            });
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", route),
                    &mut writer,
                )
                .unwrap();
            let marker = r#"<script type="application/json" id="webui-data">"#;
            let start = writer.buf.find(marker).unwrap() + marker.len();
            let end = writer.buf[start..].find("</script>").unwrap();
            let bootstrap: serde_json::Value =
                serde_json::from_str(&writer.buf[start..start + end]).unwrap();
            bootstrap["state"].clone()
        };

        let index_state = extract("/");
        assert_eq!(
            index_state["archivedRows"],
            serde_json::json!([{ "title": "Archived" }])
        );
        assert_eq!(
            index_state["liveRows"],
            serde_json::json!([{ "title": "Live", "extra": "keep-whole" }])
        );

        // Callsite 2 (/page-b) has no parent-a, so badge-chip must receive BOTH `open` and `strings.tip`.
        let page_b_state = extract("/page-b");
        assert_eq!(
            page_b_state,
            serde_json::json!({
                "open": true,
                "strings": { "tip": "Helpful tip" },
            })
        );
    }

    #[test]
    fn cross_component_nested_length_and_complex_prop_guards_never_bloat_unrelated_routes() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    r#"<route path="/both" component="both-page"></route>"#,
                    r#"<route path="/len-only" component="len-reader"></route>"#,
                    r#"<route path="/static-only" component="static-viewer"></route>"#,
                    r#"<route path="/prop-unselected" component="static-prop-host"></route>"#,
                    "</body></html>",
                ),
            ),
            (
                "both-page.html",
                "<len-reader></len-reader><static-viewer></static-viewer><prop-host></prop-host>",
            ),
            (
                "len-reader.html",
                r#"<template shadowrootmode="open"><if condition="visible"><span>{{copy.body.length}}</span></if></template>"#,
            ),
            (
                "len-reader.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class LenReader extends WebUIElement {\n",
                    "  @observable visible = false;\n",
                    "}\n",
                    "LenReader.define('len-reader');\n",
                ),
            ),
            ("static-viewer.html", "<p>{{copy.body}}</p>"),
            (
                "prop-host.html",
                r#"<template shadowrootmode="open"><user-card :user="{{profile}}"></user-card><button @click="{pick(profile.id)}">Pick</button></template>"#,
            ),
            (
                "prop-host.ts",
                concat!(
                    "import { WebUIElement } from '@microsoft/webui-framework';\n",
                    "export class PropHost extends WebUIElement { pick() {} }\n",
                    "PropHost.define('prop-host');\n",
                ),
            ),
            (
                "static-prop-host.html",
                r#"<template shadowrootmode="open"><user-card :user="{{otherProfile}}"></user-card></template>"#,
            ),
            (
                "static-prop-host.ts",
                concat!(
                    "import { WebUIElement } from '@microsoft/webui-framework';\n",
                    "export class StaticPropHost extends WebUIElement {}\n",
                    "StaticPropHost.define('static-prop-host');\n",
                ),
            ),
            ("user-card.html", "<p>{{user.name}}</p>"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let long_body = "x".repeat(2048);

        let extract = |route: &str| -> serde_json::Value {
            let state = serde_json::json!({
                "visible": false,
                "copy": { "body": long_body, "unused": "drop" },
                "profile": { "id": 7, "name": "Ada" },
                "otherProfile": { "id": 9, "name": "Grace" },
            });
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", route),
                    &mut writer,
                )
                .unwrap();
            let marker = r#"<script type="application/json" id="webui-data">"#;
            let start = writer.buf.find(marker).unwrap() + marker.len();
            let end = writer.buf[start..].find("</script>").unwrap();
            let bootstrap: serde_json::Value =
                serde_json::from_str(&writer.buf[start..start + end]).unwrap();
            bootstrap["state"].clone()
        };

        // Co-resident route keeps full copy.body string AND full profile object (no partial leak).
        assert_eq!(
            extract("/both"),
            serde_json::json!({
                "visible": false,
                "copy": { "body": long_body },
                "profile": { "id": 7, "name": "Ada" },
            })
        );
        // Length-only route compacts copy.body to { length: 2048 }.
        assert_eq!(
            extract("/len-only"),
            serde_json::json!({
                "visible": false,
                "copy": { "body": { "length": 2048 } },
            })
        );
        // Static-viewer-only route does NOT select copy (0 bytes!).
        assert_eq!(extract("/static-only"), serde_json::json!({}));
        // Unselected :user prop route does NOT select otherProfile (0 bytes!).
        assert_eq!(extract("/prop-unselected"), serde_json::json!({}));
    }

    #[test]
    fn shared_lazy_repeat_preserves_all_alternative_lazy_gates_for_descendants() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><dual-lazy></dual-lazy></body></html>",
            ),
            (
                "dual-lazy.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<if condition="showA" lazy><for id="shared-row" each="row in rows"><confirm-dialog /></for></if>"#,
                    r#"<if condition="showB" lazy><for id="shared-row" each="row in rows" /></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "dual-lazy.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class DualLazy extends WebUIElement {\n",
                    "  @observable showA = false;\n",
                    "  @observable showB = false;\n",
                    "}\n",
                    "DualLazy.define('dual-lazy');\n",
                ),
            ),
            (
                "confirm-dialog.html",
                r#"<template shadowrootmode="open"><button aria-label="{{strings.confirm}}">OK</button></template>"#,
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();
        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));

        let extract = |show_a: bool, show_b: bool| -> serde_json::Value {
            let state = serde_json::json!({
                "showA": show_a,
                "showB": show_b,
                "rows": [{ "id": 1 }],
                "strings": { "confirm": "Localized Confirm", "unused": "Drop" },
            });
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            let marker = r#"<script type="application/json" id="webui-data">"#;
            let start = writer.buf.find(marker).unwrap() + marker.len();
            let end = writer.buf[start..].find("</script>").unwrap();
            let bootstrap: serde_json::Value =
                serde_json::from_str(&writer.buf[start..start + end]).unwrap();
            bootstrap["state"].clone()
        };

        assert!(extract(false, false).get("strings").is_none());
        assert_eq!(
            extract(true, false)["strings"],
            serde_json::json!({ "confirm": "Localized Confirm" })
        );
        assert_eq!(
            extract(false, true)["strings"],
            serde_json::json!({ "confirm": "Localized Confirm" })
        );
    }

    #[test]
    fn nested_lazy_descendants_preserve_ancestor_ds_without_selecting_closed_lazy_reads() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><outer-host></outer-host></body></html>",
            ),
            (
                "outer-host.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<if condition="visible"><span>{{shared.eager}}</span><middle-box></middle-box></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "outer-host.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class OuterHost extends WebUIElement {\n",
                    "  @observable visible = false;\n",
                    "}\n",
                    "OuterHost.define('outer-host');\n",
                ),
            ),
            (
                "middle-box.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<if condition="showInner" lazy><inner-lazy></inner-lazy></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "inner-lazy.html",
                r#"<template shadowrootmode="open"><button aria-label="{{shared.lazy}}">{{lazyOnly.text}}</button></template>"#,
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();

        let outer_meta = built.component_template_json("outer-host").unwrap();
        let middle_meta = built.component_template_json("middle-box").unwrap();
        assert!(
            outer_meta.contains(r#""ds":["lazyOnly","shared","showInner"]"#),
            "outer-host must forward nested lazy descendant roots: {outer_meta}"
        );
        assert!(
            middle_meta.contains(r#""ds":["lazyOnly","shared"]"#),
            "middle-box must forward lazy child roots: {middle_meta}"
        );

        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let extract = |visible: bool, show_inner: bool| -> serde_json::Value {
            let state = serde_json::json!({
                "visible": visible,
                "showInner": show_inner,
                "shared": { "eager": "Eager", "lazy": "Lazy", "unused": "Drop" },
                "lazyOnly": { "text": "Only when open", "unused": "Drop" },
            });
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            let marker = r#"<script type="application/json" id="webui-data">"#;
            let start = writer.buf.find(marker).unwrap() + marker.len();
            let end = writer.buf[start..].find("</script>").unwrap();
            let bootstrap: serde_json::Value =
                serde_json::from_str(&writer.buf[start..start + end]).unwrap();
            bootstrap["state"].clone()
        };

        // Closed lazy gate: outer-host keeps only eager `shared.eager` + `showInner`, never `shared.lazy` or `lazyOnly`.
        assert_eq!(
            extract(false, false),
            serde_json::json!({
                "visible": false,
                "showInner": false,
                "shared": { "eager": "Eager" },
            })
        );
        // Outer <if> closed even with showInner=true: middle-box lazy region is not active on SSR.
        assert_eq!(
            extract(false, true),
            serde_json::json!({
                "visible": false,
                "showInner": true,
                "shared": { "eager": "Eager" },
            })
        );
        // Both outer <if> and nested <if lazy> open on SSR: nested lazy leaves are projected narrowly.
        assert_eq!(
            extract(true, true),
            serde_json::json!({
                "visible": true,
                "showInner": true,
                "shared": { "eager": "Eager", "lazy": "Lazy" },
                "lazyOnly": { "text": "Only when open" },
            })
        );
    }

    #[test]
    fn scriptless_child_triggered_by_parent_projects_template_reads_and_forwarding_stays_consistent(
    ) {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><host-shell></host-shell></body></html>",
            ),
            (
                "host-shell.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<scriptless-tip :open="{{visible}}"></scriptless-tip>"#,
                    r#"<if condition="visible"><wrapper-a></wrapper-a><panel-x :strings="{{localStrings}}"></panel-x></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "host-shell.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class HostShell extends WebUIElement {\n",
                    "  @observable visible = false;\n",
                    "  @observable localStrings = { heading: 'Local' };\n",
                    "}\n",
                    "HostShell.define('host-shell');\n",
                ),
            ),
            (
                "scriptless-tip.html",
                r#"<template shadowrootmode="open"><if condition="open"><button aria-label="{{tipStrings.tip}}">Tip</button></if></template>"#,
            ),
            (
                "wrapper-a.html",
                r#"<template shadowrootmode="open"><wrapper-b></wrapper-b></template>"#,
            ),
            (
                "wrapper-b.html",
                r#"<template shadowrootmode="open"><scripted-leaf></scripted-leaf></template>"#,
            ),
            (
                "scripted-leaf.html",
                r#"<template shadowrootmode="open"><span>{{leafStrings.label}}</span></template>"#,
            ),
            (
                "scripted-leaf.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class ScriptedLeaf extends WebUIElement {\n",
                    "  @observable jsOnlySecret = '';\n",
                    "}\n",
                    "ScriptedLeaf.define('scripted-leaf');\n",
                ),
            ),
            (
                "panel-x.html",
                r#"<template shadowrootmode="open"><h3>{{strings.heading}}</h3><grand-leaf></grand-leaf></template>"#,
            ),
            (
                "grand-leaf.html",
                r#"<template shadowrootmode="open"><button aria-label="{{strings.ok}}">OK</button></template>"#,
            ),
            (
                "asset-shell.html",
                r#"<template shadowrootmode="open"><if condition="visible"><wrapper-a></wrapper-a></if></template>"#,
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["asset-shell".to_string()];
        let prepared = prepare_build(options).unwrap();
        let asset_text: String = prepared
            .component_asset_files()
            .iter()
            .map(|f| f.content.as_str())
            .collect();
        let built = prepared.finish(Vec::new()).unwrap();

        // Proven exact projection narrows host-shell, wrapper-a, and wrapper-b
        // from wildcard ds:1 to exact scoped descendant key lists, while
        // pre-projection standalone component assets stay conservatively ds:1.
        assert!(
            built
                .component_template_json("host-shell")
                .unwrap()
                .contains(r#""ds":["jsOnlySecret","leafStrings","strings"]"#),
            "expected scoped ds on host-shell: {}",
            built.component_template_json("host-shell").unwrap()
        );
        for tag in ["wrapper-a", "wrapper-b"] {
            assert!(
                built
                    .component_template_json(tag)
                    .unwrap()
                    .contains(r#""ds":["jsOnlySecret","leafStrings"]"#),
                "expected scoped ds on {tag}: {}",
                built.component_template_json(tag).unwrap()
            );
        }
        assert!(
            asset_text.contains(r#""ds":1"#),
            "prepared component asset modules must keep conservative ds:1 before projection: {asset_text}"
        );
        // Binding :strings on panel-x must NOT suppress grand-leaf's free global `strings` root.
        assert!(
            built
                .component_template_json("panel-x")
                .unwrap()
                .contains(r#""ds":["strings"]"#),
            "panel-x must forward global strings to grand-leaf: {}",
            built.component_template_json("panel-x").unwrap()
        );

        let protocol = Protocol::from_bytes(&built.protocol_bytes).unwrap();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let state = serde_json::json!({
            "visible": false,
            "localStrings": { "heading": "Local" },
            "jsOnlySecret": "from-server",
            "tipStrings": { "tip": "Helpful tip", "unused": "Drop" },
            "leafStrings": { "label": "Leaf Label", "unused": "Drop" },
            "strings": { "heading": "Global Heading", "ok": "Global OK", "unused": "Drop" },
        });
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        let marker = r#"<script type="application/json" id="webui-data">"#;
        let start = writer.buf.find(marker).unwrap() + marker.len();
        let end = writer.buf[start..].find("</script>").unwrap();
        let bootstrap: serde_json::Value =
            serde_json::from_str(&writer.buf[start..start + end]).unwrap();
        assert_eq!(
            bootstrap["state"],
            serde_json::json!({
                "visible": false,
                "localStrings": { "heading": "Local" },
                "jsOnlySecret": "from-server",
                "tipStrings": { "tip": "Helpful tip" },
                "leafStrings": { "label": "Leaf Label" },
                "strings": { "ok": "Global OK" },
            })
        );
    }

    #[test]
    fn scoped_ds_isolates_unrelated_keys_and_falls_back_only_for_all_mode_descendants() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><shell-host></shell-host><fallback-host></fallback-host></body></html>",
            ),
            (
                "shell-host.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<h1>{{view.title}}</h1>"#,
                    r#"<if condition="showScoped"><scoped-child></scoped-child></if>"#,
                    r#"<if lazy condition="showLazy"><lazy-scripted></lazy-scripted></if>"#,
                    r#"<if condition="showEmpty"><empty-scripted></empty-scripted></if>"#,
                    r#"</template>"#,
                ),
            ),
            (
                "shell-host.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class ShellHost extends WebUIElement {\n",
                    "  @observable view = { title: 'Shell' };\n",
                    "  @observable showScoped = false;\n",
                    "  @observable showLazy = false;\n",
                    "  @observable showEmpty = false;\n",
                    "}\n",
                    "ShellHost.define('shell-host');\n",
                ),
            ),
            (
                "scoped-child.html",
                r#"<template shadowrootmode="open"><span>{{childLabel}}</span></template>"#,
            ),
            (
                "scoped-child.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class ScopedChild extends WebUIElement {\n",
                    "  @observable childSecret = '';\n",
                    "}\n",
                    "ScopedChild.define('scoped-child');\n",
                ),
            ),
            (
                "lazy-scripted.html",
                r#"<template shadowrootmode="open"><span>{{lazyTitle}}</span></template>"#,
            ),
            (
                "lazy-scripted.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class LazyScripted extends WebUIElement {\n",
                    "  @observable lazyToken = '';\n",
                    "}\n",
                    "LazyScripted.define('lazy-scripted');\n",
                ),
            ),
            (
                "empty-scripted.html",
                r#"<template shadowrootmode="open"><button @click="{ping()}">Ping</button></template>"#,
            ),
            (
                "empty-scripted.ts",
                concat!(
                    "import { WebUIElement } from '@microsoft/webui-framework';\n",
                    "export class EmptyScripted extends WebUIElement {\n",
                    "  ping() {}\n",
                    "}\n",
                    "EmptyScripted.define('empty-scripted');\n",
                ),
            ),
            (
                "fallback-host.html",
                r#"<template shadowrootmode="open"><if condition="showUnproven"><unproven-child></unproven-child></if></template>"#,
            ),
            (
                "fallback-host.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class FallbackHost extends WebUIElement {\n",
                    "  @observable showUnproven = false;\n",
                    "}\n",
                    "FallbackHost.define('fallback-host');\n",
                ),
            ),
            (
                "unproven-child.html",
                r#"<template shadowrootmode="open"><span>{{msg}}</span></template>"#,
            ),
            (
                "unproven-child.ts",
                concat!(
                    "import { Base } from '@app/unresolved';\n",
                    "import { observable } from '@microsoft/webui-framework';\n",
                    "class UnprovenChild extends Base {\n",
                    "  @observable msg = '';\n",
                    "}\n",
                    "UnprovenChild.define('unproven-child');\n",
                ),
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let built = build(options).unwrap();

        let shell_json = built.component_template_json("shell-host").unwrap();
        assert!(
            shell_json.contains(r#""ds":["childLabel","childSecret","lazyTitle","lazyToken"]"#),
            "shell-host must receive scoped ds without unrelated `view` or wildcard ds:1: {shell_json}"
        );
        assert!(
            !shell_json.contains(r#""ds":1"#),
            "shell-host must not emit wildcard ds:1: {shell_json}"
        );
        assert_eq!(
            shell_json.matches(r#""lp":"#).count(),
            1,
            "rewriting ds and re-emitting lazy packs must keep exactly one lp entry: {shell_json}"
        );
        assert!(
            !built
                .component_template_json("empty-scripted")
                .unwrap()
                .contains(r#""ds""#),
            "leaf without mountable children must not emit ds"
        );
        assert!(
            built
                .component_template_json("fallback-host")
                .unwrap()
                .contains(r#""ds":1"#),
            "host with All-mode unproven descendant must fall back to ds:1: {}",
            built.component_template_json("fallback-host").unwrap()
        );
    }

    #[test]
    fn test_build_unresolved_component_base_falls_back_to_full_state() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><body><demo-card></demo-card></body></html>",
            ),
            ("demo-card.html", "<p>{{name}}</p>"),
            (
                "demo-card.ts",
                "import { Base } from '@app/shared';\n\
                 import { observable } from '@microsoft/webui-framework';\n\
                 class DemoCard extends Base {\n\
                 @observable name = '';\n\
                 }\n\
                 DemoCard.define('demo-card');",
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );
        assert!(result.warnings.iter().any(|warning| {
            warning.error_code() == Some(FULL_STATE_WARNING)
                && warning.title().contains("PROJ-C005")
        }));
        let component = result.protocol.components.get("demo-card").unwrap();
        assert_eq!(
            component.hydration_mode,
            webui_protocol::StateProjectionMode::All as i32
        );
        assert!(component.hydration_keys.is_empty());
        assert_eq!(
            component.navigation_mode,
            Some(webui_protocol::StateProjectionMode::All as i32)
        );

        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let state = serde_json::json!({ "name": "Visible", "other": 1 });
        let protocol = Protocol::new(result.protocol.clone());
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        assert!(writer.buf.contains("Visible"));
        // Full-state fallback serializes the entire supplied state object,
        // not a narrowed key subset.
        assert!(writer
            .buf
            .contains(r#""state":{"name":"Visible","other":1}"#));
    }

    #[test]
    fn test_build_rejects_scriptless_event_component() {
        let app = create_app_dir(&[
            ("index.html", "<demo-card></demo-card>"),
            (
                "demo-card.html",
                r#"<button @click="{onClick()}">Click</button>"#,
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let err = build(options).expect_err("scriptless events should fail");

        let message = err.chain_message();
        assert!(
            message.contains("scriptless-event-handler"),
            "msg: {message}"
        );
    }

    #[test]
    fn test_build_returns_actionable_error_for_invalid_w_ref() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            ("my-card.html", r#"<div><input w-ref="myInput" /></div>"#),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);

        // Authoring mistakes are returned (not panicked) so every consumer —
        // CLI, Node, FFI, WASM — can surface the message its own way.
        let Err(err) = build(options) else {
            panic!("non-braced w-ref must fail the build");
        };
        let msg = err.chain_message();
        assert!(msg.contains("invalid w-ref binding"), "msg: {msg}");
        assert!(
            msg.contains("component <my-card> · element <input>"),
            "msg: {msg}"
        );
        assert!(msg.contains("help:"), "msg: {msg}");
    }

    #[test]
    fn test_build_returns_actionable_error_for_invalid_event_handler() {
        let app = create_app_dir(&[
            ("index.html", "<my-btn>x</my-btn>"),
            (
                "my-btn.html",
                r#"<div><button @click="e.preventDefault()">x</button></div>"#,
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);

        let Err(err) = build(options) else {
            panic!("invalid @event handler must fail the build");
        };
        let msg = err.chain_message();
        assert!(msg.contains("invalid @click handler"), "msg: {msg}");
        assert!(
            msg.contains("component <my-btn> · element <button>"),
            "msg: {msg}"
        );
    }

    #[test]
    fn test_error_chain_message_has_no_duplicate_source() {
        let err = WebUIError::Parse {
            context: "Failed to parse index.html".to_string(),
            source: webui_parser::ParserError::Directive("Invalid for each: x".to_string()),
        };
        // Each layer's Display describes only its own level — the source is not
        // embedded — so anyhow's `{:#}` / chain walks never repeat it.
        assert_eq!(err.to_string(), "Failed to parse index.html");
        // The flat message includes the source exactly once (no repetition).
        assert_eq!(
            err.chain_message(),
            "Failed to parse index.html: Directive error: Invalid for each: x"
        );
    }

    #[test]
    fn named_for_builds_recursive_component_assets_and_styles() {
        for (css, expected_tokens) in [
            (":root { --accent: red; }", &[][..]),
            ("tree-view { --accent: red; }", &["accent"][..]),
        ] {
            let app = create_app_dir(&[
                ("index.html", "<tree-view></tree-view>"),
                (
                    "tree-view.html",
                    r#"<for id="tree-item" each="child in items"><span>{{child.name}}</span><token-leaf></token-leaf><for id="tree-item" each="child in child.children" /></for>"#,
                ),
                ("tree-view.css", css),
                ("token-leaf.html", "<b>leaf</b>"),
                ("token-leaf.css", "b { color: var(--accent); }"),
            ]);
            let result = build(BuildOptions {
                plugin: Some(Plugin::WebUI),
                css_bundle: true,
                component_asset_roots: vec!["tree-view".to_string()],
                ..light_options(app.path())
            })
            .unwrap();
            assert_eq!(result.protocol.tokens, expected_tokens, "{css}");
            assert!(!result.component_asset_files.is_empty());
            assert_eq!(
                result.protocol.style_closures["tree-view"].component_tags,
                ["tree-view", "token-leaf"]
            );
            let meta: serde_json::Value =
                serde_json::from_str(result.component_template_json("tree-view").unwrap()).unwrap();
            let blocks = meta["b"].as_array().unwrap();
            assert_eq!(
                blocks.len(),
                1,
                "recursive depth does not expand compiled metadata"
            );
            assert_eq!(meta["r"][0][2], blocks[0]["r"][0][2]);
            assert!(result.protocol_bytes.len() < 16_384);
        }
    }

    #[test]
    fn light_css_bytes_align_across_link_style_and_module() {
        let authored = " \n.ready{color:red}\n ";
        let expected = authored;

        for strategy in [CssStrategy::Link, CssStrategy::Style, CssStrategy::Module] {
            let app = create_app_dir(&[
                ("index.html", "<my-card></my-card>"),
                ("my-card.html", "<p>content</p>"),
                ("my-card.css", authored),
            ]);
            let mut options = light_options(app.path());
            options.css = strategy;
            if strategy == CssStrategy::Link {
                options.css_file_name_template = "[name]-[hash].[ext]".to_string();
            }
            let result = build(options).unwrap();

            let actual = match strategy {
                CssStrategy::Link => {
                    let expected_name =
                        webui_parser::CssLinkOptions::try_new("[name]-[hash].[ext]".to_string())
                            .unwrap()
                            .resolve("my-card", expected)
                            .filename;
                    assert_eq!(result.css_files[0].0, expected_name);
                    result.css_files[0].1.clone()
                }
                CssStrategy::Module => result.protocol.components["my-card"].css.clone(),
                CssStrategy::Style => {
                    assert_eq!(result.protocol.components["my-card"].css, expected);
                    result.protocol.components["my-card"].css.clone()
                }
            };
            assert_eq!(actual, expected, "mismatch for {strategy:?}");
            if strategy != CssStrategy::Link {
                assert_eq!(
                    result.protocol.component_style_resource("my-card"),
                    Some(expected)
                );
            }
            assert_eq!(
                result
                    .protocol
                    .style_closure("index.html")
                    .expect("entry closure"),
                ["my-card"],
                "Light CSS must be installed by the Document closure"
            );

            let protocol = Protocol::new(result.protocol.clone());
            let mut writer = StringWriter { buf: String::new() };
            WebUIHandler::new()
                .render(
                    &protocol,
                    &serde_json::json!({}),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            match strategy {
                CssStrategy::Link => {
                    let href = &result.protocol.components["my-card"].css_href;
                    assert!(writer.buf.contains(&format!(
                        r#"<link rel="stylesheet" href="{href}" data-webui-resource="my-card" data-webui-strategy="link">"#
                    )));
                }
                CssStrategy::Style | CssStrategy::Module => {
                    let kind = if strategy == CssStrategy::Module {
                        "module"
                    } else {
                        "style"
                    };
                    assert!(writer.buf.contains(&format!(
                        r#"<style data-webui-resource="my-card" data-webui-strategy="{kind}">{expected}</style>"#
                    )));
                }
            }
        }
    }

    #[test]
    fn build_precomputes_style_closures_with_authored_shadow_cut() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<light-card></light-card><shadow-card><after-card></after-card></shadow-card>",
            ),
            ("light-card.html", "<nested-card></nested-card>"),
            ("light-card.css", ".light{}"),
            (
                "shadow-card.html",
                r#"<template shadowrootmode="open"><nested-card></nested-card></template>"#,
            ),
            ("shadow-card.css", ".shadow{}"),
            ("nested-card.html", "<span>nested</span>"),
            ("nested-card.css", ".nested{}"),
            ("after-card.html", "<span>after</span>"),
            ("after-card.css", ".after{}"),
        ]);
        let mut options = light_options(app.path());
        options.css = CssStrategy::Style;
        let result = build(options).unwrap();

        assert_eq!(
            result
                .protocol
                .style_closure("index.html")
                .expect("entry closure"),
            ["light-card", "nested-card", "after-card"]
        );
        assert_eq!(
            result
                .protocol
                .style_closure("shadow-card")
                .expect("Shadow closure"),
            ["shadow-card", "nested-card"]
        );
    }

    /// A fixture that exercises both bundling outcomes at once: two components
    /// used only by the entry merge, and one reached from a second CSS tree is
    /// split out so neither tree over-delivers.
    fn bundling_app() -> tempfile::TempDir {
        create_app_dir(&[
            (
                "index.html",
                "<a-card></a-card><b-card></b-card><shared-card></shared-card>\
                 <shadow-card></shadow-card>",
            ),
            ("a-card.html", "<span>a</span>"),
            ("a-card.css", ".a{color:red}"),
            ("b-card.html", "<span>b</span>"),
            ("b-card.css", ".b{color:green}"),
            ("shared-card.html", "<span>shared</span>"),
            ("shared-card.css", ".shared{color:blue}"),
            (
                "shadow-card.html",
                r#"<template shadowrootmode="open"><shared-card></shared-card></template>"#,
            ),
            ("shadow-card.css", ".shadow{color:black}"),
        ])
    }

    #[test]
    fn bundling_merges_entry_local_styles_and_splits_shared_ones() {
        let app = bundling_app();
        let mut options = light_options(app.path());
        options.css = CssStrategy::Style;
        options.css_bundle = true;
        let result = build(options).unwrap();

        let members: Vec<&[String]> = result
            .protocol
            .style_chunks
            .iter()
            .map(|chunk| chunk.component_tags.as_slice())
            .collect();
        assert!(
            members.contains(&["a-card".to_string(), "b-card".to_string()].as_slice()),
            "entry-local components should merge: {members:?}"
        );
        assert!(
            members.contains(&["shared-card".to_string()].as_slice()),
            "a component reached from two CSS trees must stay alone: {members:?}"
        );

        // The shared chunk is the same index in both trees, so it is fetched and
        // cached once.
        let entry = result.protocol.style_closure_chunks("index.html").unwrap();
        let shadow = result.protocol.style_closure_chunks("shadow-card").unwrap();
        let shared = entry
            .iter()
            .find(|index| shadow.contains(index))
            .expect("both trees should share a chunk");
        assert_eq!(
            result.protocol.style_chunk_members(*shared).unwrap(),
            ["shared-card"]
        );
    }

    #[test]
    fn bundling_is_off_by_default_and_leaves_the_protocol_unchanged() {
        let app = bundling_app();
        let mut options = default_options(app.path());
        options.css = CssStrategy::Style;
        let result = build(options).unwrap();

        assert!(result.protocol.style_chunks.is_empty());
        for closure in result.protocol.style_closures.values() {
            assert!(closure.style_chunks.is_empty());
        }
    }

    #[test]
    fn bundling_link_prunes_superseded_standalone_files_by_default_and_allows_opt_out() {
        let app = bundling_app();
        let mut options = light_options(app.path());
        options.css_bundle = true;
        let pruned = build(options).unwrap();

        let pruned_names: Vec<&str> = pruned
            .css_files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        for chunk in &pruned.protocol.style_chunks {
            assert!(!chunk.css_href.is_empty(), "Link chunks need an href");
            assert!(
                pruned_names.contains(&chunk.css_href.as_str()),
                "every rendered chunk needs an emitted file: {pruned_names:?}"
            );
            assert!(
                chunk.css.is_empty(),
                "Link chunks ship their CSS as a file, not inline"
            );
        }
        // `a-card` and `b-card` are absorbed into `_chunk-a-card-2`, so their
        // dead standalone files are pruned by default.
        assert!(
            !pruned_names.contains(&"a-card.css") && !pruned_names.contains(&"b-card.css"),
            "superseded standalone files must be pruned by default: {pruned_names:?}"
        );
        // Single-member chunks (`shared-card`, `shadow-card`) remain emitted.
        assert!(
            pruned_names.contains(&"shared-card.css") && pruned_names.contains(&"shadow-card.css"),
            "single-member chunks must stay emitted: {pruned_names:?}"
        );

        // Opting out retains standalone fallback files alongside chunks.
        let mut keep_options = light_options(app.path());
        keep_options.css_bundle = true;
        keep_options.prune_standalone_css = false;
        let kept = build(keep_options).unwrap();
        let kept_names: Vec<&str> = kept
            .css_files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        for (tag, component) in &kept.protocol.components {
            if component.css_href.is_empty() {
                continue;
            }
            assert!(
                kept_names.contains(&component.css_href.as_str()),
                "`{tag}` fallback file should be retained when prune_standalone_css=false: {kept_names:?}"
            );
        }
    }

    #[test]
    fn bundling_link_chunks_take_the_asset_base_only_when_rendered() {
        let app = bundling_app();
        let mut options = light_options(app.path());
        options.css_bundle = true;
        options.asset_base = Some("https://cdn.example.com/app/".to_string());
        let result = build(options).unwrap();

        assert!(!result.protocol.style_chunks.is_empty());
        for chunk in &result.protocol.style_chunks {
            assert!(
                result
                    .css_files
                    .iter()
                    .any(|(name, _)| *name == chunk.css_href),
                "chunk hrefs are emitted file names: {}",
                chunk.css_href
            );
        }

        let protocol = Protocol::new(result.protocol.clone());
        let mut writer = StringWriter { buf: String::new() };
        WebUIHandler::new()
            .render(
                &protocol,
                &serde_json::json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        let escaped_base = webui_handler::encode_safe("https://cdn.example.com/app/");
        let opening = r#"<link rel="stylesheet" href=""#;
        let hrefs: Vec<&str> = writer
            .buf
            .match_indices(opening)
            .map(|(index, _)| &writer.buf[index + opening.len()..])
            .collect();
        assert!(!hrefs.is_empty(), "{}", writer.buf);
        for href in &hrefs {
            assert!(href.starts_with(escaped_base.as_ref()), "{}", writer.buf);
        }
        assert!(
            result.protocol.style_chunks.iter().any(|chunk| writer
                .buf
                .contains(&format!("{escaped_base}{}", chunk.css_href))),
            "a bundled chunk link must be rendered with the base: {}",
            writer.buf
        );
    }

    #[test]
    fn post_order_css_order_emits_atoms_before_enclosing_components_in_ssr() {
        let app = create_app_dir(&[
            ("index.html", "<page-shell></page-shell>"),
            ("page-shell.html", "<action-card></action-card>"),
            ("page-shell.css", ".btn { color: black; }"),
            ("action-card.html", "<ui-button></ui-button>"),
            ("action-card.css", ".btn { color: navy; }"),
            ("ui-button.html", "<button class=\"btn\">ok</button>"),
            ("ui-button.css", ".btn { color: gray; }"),
        ]);

        let mut options = light_options(app.path());
        options.css = CssStrategy::Link;
        options.css_order = StyleClosureOrder::PostOrder;
        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.style_closure("index.html").unwrap(),
            ["ui-button", "action-card", "page-shell"]
        );
        let html = render_html(&result.protocol, "/");
        let resources = emitted_resources(&html);
        assert_eq!(resources, ["ui-button", "action-card", "page-shell"]);
    }

    #[test]
    fn lower_cascade_layers_removes_at_layer_in_standalone_and_bundled_builds() {
        let app = create_app_dir(&[
            ("index.html", "<ui-button></ui-button><feature-card></feature-card>"),
            ("ui-button.html", "<button class=\"btn\">ok</button>"),
            (
                "ui-button.css",
                "@layer reset, atoms; @layer atoms { .btn.primary { color: blue; } .btn { color: gray; } } @layer reset { * { box-sizing: border-box; } }",
            ),
            ("feature-card.html", "<div class=\"btn\">card</div>"),
            ("feature-card.css", ".btn { color: green; }"),
        ]);

        for (bundle_enabled, minify) in [(false, false), (true, false), (true, true)] {
            let mut options = light_options(app.path());
            options.css = CssStrategy::Link;
            options.css_bundle = bundle_enabled;
            options.minify = minify;
            options.lower_cascade_layers = vec!["reset".to_string(), "atoms".to_string()];
            let result = build(options).unwrap();

            assert!(!result.css_files.is_empty());
            for (name, css) in &result.css_files {
                assert!(
                    !css.contains("@layer"),
                    "emitted `{name}` must not contain @layer: {css}"
                );
            }
            let combined: String = result
                .css_files
                .iter()
                .map(|(_, css)| css.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let reset_pos = combined.find(":where(*)").unwrap();
            let btn_pos = combined.find(":where(.btn)").unwrap();
            let primary_pos = combined.find(":where(.btn.primary)").unwrap();
            assert!(reset_pos < btn_pos && btn_pos < primary_pos, "{combined}");
            assert!(
                combined.contains(".btn{") || combined.contains(".btn {"),
                "{combined}"
            );
        }
    }

    #[test]
    fn lower_cascade_layers_rejects_cross_file_layers_in_same_tree_and_allows_isolated_shadow() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<atom-a></atom-a><atom-b></atom-b><shadow-box></shadow-box>",
            ),
            ("atom-a.html", "<button class=\"btn primary\">a</button>"),
            (
                "atom-a.css",
                "@layer atoms { .btn.primary { color: blue; } }",
            ),
            ("atom-b.html", "<span class=\"btn\">b</span>"),
            (
                "atom-b.css",
                "@layer reset { * { color: black; } } @layer atoms { .btn { color: gray; } }",
            ),
            (
                "shadow-box.html",
                "<template shadowrootmode=\"open\"><slot></slot></template>",
            ),
            (
                "shadow-box.css",
                "@layer atoms { :host(.dark) { display: block; } } :host { display: flex; }",
            ),
        ]);

        let mut unbundled = light_options(app.path());
        unbundled.css = CssStrategy::Link;
        unbundled.lower_cascade_layers = vec!["reset".to_string(), "atoms".to_string()];
        let err = build(unbundled).expect_err("unbundled cross-file @layer must fail");
        assert!(
            err.to_string().contains("atom-a") && err.to_string().contains("atom-b"),
            "{err}"
        );

        let mut bundled = light_options(app.path());
        bundled.css = CssStrategy::Link;
        bundled.css_bundle = true;
        bundled.lower_cascade_layers = vec!["reset".to_string(), "atoms".to_string()];
        let result = build(bundled).expect("single Document chunk + isolated ShadowRoot must pass");
        let shadow_css = result
            .css_files
            .iter()
            .find(|(name, _)| name == "shadow-box.css")
            .map(|(_, css)| css.as_str())
            .expect("shadow-box.css");
        assert!(
            shadow_css.contains(":host(:where(.dark))")
                && shadow_css.contains(":host { display: flex; }"),
            "{shadow_css}"
        );
    }

    #[test]
    fn lower_cascade_layers_rejects_empty_entry_route_navigation_inversion() {
        // Entry has no styled components; `/a` loads only unlayered styles and
        // `/b` introduces lowered `@layer` rules. Client navigation `/a` -> `/b`
        // would append `/b`'s `:where(...)` sheet after `/a`'s unlayered sheet.
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    r#"<route path="/a" component="route-a"></route>"#,
                    r#"<route path="/b" component="route-b"></route>"#,
                    "</body></html>",
                ),
            ),
            ("route-a.html", "<div>a</div>"),
            ("route-a.css", "* { box-sizing: border-box; }"),
            ("route-b.html", "<div>b</div>"),
            (
                "route-b.css",
                "@layer reset { * { box-sizing: content-box; } }",
            ),
        ]);

        let mut opts = light_options(app.path());
        opts.css = CssStrategy::Link;
        opts.lower_cascade_layers = vec!["reset".to_string()];
        let err =
            build(opts).expect_err("empty entry with unlayered /a and layered /b must fail build");
        assert!(
            err.to_string().contains("route-a") && err.to_string().contains("route-b"),
            "{err}"
        );
    }

    #[test]
    fn lower_cascade_layers_rejects_nested_light_route_through_shadow_outlet_child() {
        // Entry has unlayered `entry-bar`. An unstyled Light layout route
        // renders `<outlet>` inside an unstyled Shadow child, and the nested
        // Light route has lowered `@layer` rules. Because SSR
        // `emit_active_route_styles` emits the nested Light route into Document
        // `<head>` after `entry-bar`, the build must reject this setup.
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    "<entry-bar></entry-bar>",
                    r#"<route path="/app" component="light-layout">"#,
                    r#"<route path="/child" component="nested-page"></route>"#,
                    r#"</route>"#,
                    "</body></html>",
                ),
            ),
            ("entry-bar.html", "<header>bar</header>"),
            ("entry-bar.css", "* { box-sizing: border-box; }"),
            ("light-layout.html", "<shadow-frame></shadow-frame>"),
            (
                "shadow-frame.html",
                "<template shadowrootmode=\"open\"><outlet></outlet></template>",
            ),
            ("nested-page.html", "<section>child</section>"),
            (
                "nested-page.css",
                "@layer reset { * { box-sizing: content-box; } }",
            ),
        ]);

        let mut opts = light_options(app.path());
        opts.css = CssStrategy::Link;
        opts.lower_cascade_layers = vec!["reset".to_string()];
        let err = build(opts).expect_err(
            "nested Light route emitting into Document head after unlayered entry must fail",
        );
        assert!(
            err.to_string().contains("Document Light-DOM CSS tree")
                && err.to_string().contains("nested-page")
                && err.to_string().contains("entry-bar"),
            "{err}"
        );
    }

    #[test]
    fn lower_cascade_layers_rejects_layered_lazy_in_route_boundary_content_inside_shadow() {
        // Shadow component has unlayered owner CSS `[shadow-host]` and a
        // `<route>` whose `<boundary>` content (`route.content_fragment_id`)
        // contains `<if lazy>` with lowered `@layer` rules. That lazy body
        // installs into `ShadowRoot <shadow-host>` after `shadow-host`, so
        // the build must reject it.
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><shadow-host></shadow-host></body></html>",
            ),
            (
                "shadow-host.html",
                concat!(
                    r#"<template shadowrootmode="open">"#,
                    r#"<route path="/" component="route-body">"#,
                    r#"<boundary name="route-slot"><if condition="open" lazy><lazy-layered></lazy-layered></if></boundary>"#,
                    r#"</route>"#,
                    r#"</template>"#,
                ),
            ),
            ("shadow-host.css", "* { box-sizing: border-box; }"),
            ("route-body.html", "<div>body</div>"),
            ("lazy-layered.html", "<span>lazy</span>"),
            (
                "lazy-layered.css",
                "@layer reset { * { box-sizing: content-box; } }",
            ),
        ]);

        let mut opts = light_options(app.path());
        opts.plugin = Some(Plugin::WebUI);
        opts.css = CssStrategy::Link;
        opts.lower_cascade_layers = vec!["reset".to_string()];
        let err = build(opts).expect_err(
            "layered <if lazy> in route <boundary> content inside unlayered ShadowRoot must fail",
        );
        assert!(
            err.to_string().contains("ShadowRoot <shadow-host>")
                && err.to_string().contains("lazy-layered")
                && err.to_string().contains("shadow-host"),
            "{err}"
        );
    }

    #[test]
    fn declarative_tiers_prune_standalone_emit_manifest_and_dedup_partial_inventory() {
        let app = create_app_dir(&[
            (
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    "<app-header></app-header>",
                    r#"<route path="/" component="home-page"></route>"#,
                    r#"<route path="/settings" component="settings-page"></route>"#,
                    "</body></html>",
                ),
            ),
            (
                "app-header.html",
                "<ui-button></ui-button><ui-icon></ui-icon>",
            ),
            ("app-header.css", ".header{display:flex}"),
            ("ui-button.html", "<button>b</button>"),
            ("ui-button.css", ".btn{padding:4px}"),
            ("ui-icon.html", "<i></i>"),
            ("ui-icon.css", ".icon{width:16px}"),
            (
                "home-page.html",
                "<ui-button></ui-button><home-list></home-list><home-card></home-card>",
            ),
            ("home-page.css", ".home{display:grid}"),
            ("home-list.html", "<ul></ul>"),
            ("home-list.css", ".list{margin:0}"),
            ("home-card.html", "<ui-icon></ui-icon><div>card</div>"),
            ("home-card.css", ".card{border:1px solid #ccc}"),
            (
                "settings-page.html",
                "<ui-button></ui-button><settings-form></settings-form>",
            ),
            ("settings-page.css", ".settings{padding:8px}"),
            ("settings-form.html", "<form></form>"),
            ("settings-form.css", ".form{gap:8px}"),
        ]);

        let mut options = light_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.css = CssStrategy::Link;
        options.css_order = StyleClosureOrder::PostOrder;
        options.css_file_name_template = "[name].[hash].webui.[ext]".to_string();
        options.css_bundle_tiers = vec![
            CssBundleTier {
                name: "shell".to_string(),
                roots: vec!["index.html".to_string()],
                ..Default::default()
            },
            CssBundleTier {
                name: "home-frame0".to_string(),
                roots: vec!["home-page".to_string()],
                ..Default::default()
            },
        ];

        let prepared = prepare_build(options).unwrap();
        let pre_manifest = prepared.css_manifest().clone();
        let result = prepared.finish(Vec::new()).unwrap();
        assert_eq!(result.css_manifest, pre_manifest);

        let emitted: HashSet<&str> = result
            .css_files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();

        // Superseded standalone files absorbed into `_tier-shell` and `_tier-home-frame0` are pruned.
        for absorbed in [
            "ui-button.",
            "ui-icon.",
            "app-header.",
            "home-list.",
            "home-card.",
            "home-page.",
        ] {
            assert!(
                !emitted.iter().any(|name| name.starts_with(absorbed)),
                "absorbed standalone `{absorbed}*` should be pruned: {emitted:?}"
            );
        }

        // Manifest records both tiers with content-hashed filenames present in `css_files`.
        let shell_chunk = &result.css_manifest.chunks["_tier-shell"];
        assert_eq!(shell_chunk.tier.as_deref(), Some("shell"));
        assert_eq!(shell_chunk.members, ["ui-button", "ui-icon", "app-header"]);
        assert!(emitted.contains(shell_chunk.href.as_str()));

        let home_chunk = &result.css_manifest.chunks["_tier-home-frame0"];
        assert_eq!(home_chunk.tier.as_deref(), Some("home-frame0"));
        assert_eq!(home_chunk.members, ["home-list", "home-card", "home-page"]);
        assert!(emitted.contains(home_chunk.href.as_str()));

        // Absorbed component tags resolve to their covering tier's hashed asset.
        assert_eq!(
            result.css_manifest.logical_to_hashed["ui-button"],
            shell_chunk.href
        );
        assert_eq!(
            result.css_manifest.logical_to_hashed["home-card"],
            home_chunk.href
        );

        // Route closures map each root to its exact emitted hashed CSS links.
        assert_eq!(
            result.css_manifest.route_closures["index.html"],
            vec![shell_chunk.href.clone()]
        );
        assert_eq!(
            result.css_manifest.route_closures["home-page"],
            vec![shell_chunk.href.clone(), home_chunk.href.clone()]
        );

        // Cold Frame-0 SSR emits exactly 2 stylesheet links: shell + home-frame0.
        let html = render_html(&result.protocol, "/");
        let links = linked_stylesheets(&html);
        assert_eq!(
            links,
            vec![shell_chunk.href.as_str(), home_chunk.href.as_str()]
        );

        // Cold partial navigation emits `styleInventory` and a compact 2-tier
        // `preload_link_header` (not 6 standalone component stylesheets).
        let runtime_protocol = Protocol::from_bytes(&result.protocol_bytes).unwrap();
        let cold_nav = runtime_protocol
            .prepare_partial(serde_json::json!({}), "index.html", "/", "")
            .unwrap();
        let cold_json = serde_json::to_value(&cold_nav).unwrap();
        let style_inv = cold_json["styleInventory"].as_str().unwrap_or("");
        assert!(
            !style_inv.is_empty(),
            "cold partial should carry styleInventory"
        );
        let cold_preload = cold_nav.preload_link_header(Some("/static/")).unwrap();
        assert!(
            cold_preload.contains(&format!(
                "</static/{}>; rel=preload; as=style",
                shell_chunk.href
            )),
            "preload header should include shell tier: {cold_preload}"
        );
        assert!(
            cold_preload.contains(&format!(
                "</static/{}>; rel=preload; as=style",
                home_chunk.href
            )),
            "preload header should include home tier: {cold_preload}"
        );
        assert_eq!(
            cold_preload.matches("rel=preload; as=style").count(),
            2,
            "cold partial preload header should list only the 2 tier chunks: {cold_preload}"
        );

        // Rendering `/settings` with the client's `styleInventory` already
        // covering `_tier-shell` suppresses `_tier-shell` from `#webui-data`
        // `componentStyles.resources`.
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let mut writer = StringWriter { buf: String::new() };
        let build_qualified = format!("{}:{style_inv}", result.protocol.build_id);
        let render_opts =
            RenderOptions::new("index.html", "/settings").with_style_inventory(&build_qualified);
        handler
            .render(
                &runtime_protocol,
                &serde_json::json!({}),
                &render_opts,
                &mut writer,
            )
            .unwrap();
        let marker = r#"<script type="application/json" id="webui-data">"#;
        let start = writer.buf.find(marker).unwrap() + marker.len();
        let end = writer.buf[start..].find("</script>").unwrap();
        let bootstrap: serde_json::Value =
            serde_json::from_str(&writer.buf[start..start + end]).unwrap();
        let delta_resources = bootstrap["componentStyles"]["resources"]
            .as_object()
            .unwrap();
        assert!(
            !delta_resources.contains_key("_tier-shell"),
            "already-loaded shell tier must be deduplicated by styleInventory: {delta_resources:?}"
        );
    }

    #[test]
    fn bundling_keeps_component_files_when_component_assets_need_them() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<a-card></a-card><b-card></b-card><shared-card></shared-card>",
            ),
            ("a-card.html", "<span>a</span>"),
            ("a-card.css", ".a{color:red}"),
            ("b-card.html", "<span>b</span>"),
            ("b-card.css", ".b{color:green}"),
            ("shared-card.html", "<span>shared</span>"),
            ("shared-card.css", ".shared{color:blue}"),
            ("lazy-panel.html", "<a-card></a-card><p>lazy</p>"),
            ("lazy-panel.css", ".lazy{color:gray}"),
            ("lazy-panel.ts", "export {};"),
        ]);
        let mut options = light_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.css_bundle = true;
        options.component_asset_roots = vec!["lazy-panel".to_string()];
        let result = build(options).unwrap();

        let names: Vec<&str> = result
            .css_files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert!(
            names.iter().any(|name| name.starts_with("lazy-panel")),
            "static assets fetch a component's own stylesheet: {names:?}"
        );
        assert!(
            names.iter().any(|name| name.starts_with("_chunk-")),
            "bundled chunks are still emitted: {names:?}"
        );
        assert!(
            result.component_asset_files[0]
                .content
                .contains(r#""a-card":{"kind":"link","href":"a-card.css"}"#),
            "a deferred CSS tree needs the exact external component resource even when the entry Document uses a bundle: {}",
            result.component_asset_files[0].content
        );
    }

    /// Render a built protocol and return the emitted HTML.
    fn render_html(protocol: &WebUIProtocol, route: &str) -> String {
        let protocol = Protocol::new(protocol.clone());
        let mut writer = StringWriter { buf: String::new() };
        WebUIHandler::new()
            .render(
                &protocol,
                &serde_json::json!({}),
                &RenderOptions::new("index.html", route),
                &mut writer,
            )
            .unwrap();
        writer.buf
    }

    /// Every stylesheet URL the rendered page tells the browser to fetch.
    fn linked_stylesheets(html: &str) -> Vec<&str> {
        let mut hrefs = Vec::new();
        let mut rest = html;
        while let Some(start) = rest.find("href=\"") {
            rest = &rest[start + "href=\"".len()..];
            let Some(end) = rest.find('"') else { break };
            let href = &rest[..end];
            if href.ends_with(".css") {
                hrefs.push(href);
            }
            rest = &rest[end..];
        }
        hrefs
    }

    /// The `data-webui-resource` values in emitted order.
    fn emitted_resources(html: &str) -> Vec<&str> {
        let mut resources = Vec::new();
        let mut rest = html;
        while let Some(start) = rest.find("data-webui-resource=\"") {
            rest = &rest[start + "data-webui-resource=\"".len()..];
            match rest.find('"') {
                Some(end) => {
                    resources.push(&rest[..end]);
                    rest = &rest[end..];
                }
                None => break,
            }
        }
        resources
    }

    #[test]
    fn bundled_rendering_emits_one_resource_per_chunk() {
        for strategy in [CssStrategy::Link, CssStrategy::Style] {
            let app = bundling_app();
            let mut options = light_options(app.path());
            options.css = strategy;
            options.css_bundle = true;
            let result = build(options).unwrap();

            let html = render_html(&result.protocol, "/");
            let resources = emitted_resources(&html);
            assert!(
                resources.contains(&"_chunk-a-card-2"),
                "{strategy:?} should deliver the merged chunk once: {resources:?}"
            );
            assert!(
                !resources.contains(&"a-card") && !resources.contains(&"b-card"),
                "{strategy:?} must not also deliver merged members: {resources:?}"
            );
        }
    }

    #[test]
    fn bundling_never_merges_an_authored_shadow_stylesheet() {
        // `shadow-card` sits between two Light components that share its exact
        // consumer set, so ordering alone would let all three merge.
        let app = create_app_dir(&[
            (
                "index.html",
                "<a-card></a-card><shadow-card></shadow-card><b-card></b-card>",
            ),
            ("a-card.html", "<span>a</span>"),
            ("a-card.css", ".a{color:red}"),
            ("b-card.html", "<span>b</span>"),
            ("b-card.css", ".b{color:green}"),
            (
                "shadow-card.html",
                r#"<template shadowrootmode="open"><span>s</span></template>"#,
            ),
            ("shadow-card.css", ".shadow{color:black}"),
        ]);
        let mut options = light_options(app.path());
        options.css = CssStrategy::Style;
        options.css_bundle = true;
        let result = build(options).unwrap();

        let chunk = result
            .protocol
            .style_chunks
            .iter()
            .find(|chunk| chunk.component_tags.iter().any(|tag| tag == "shadow-card"))
            .expect("shadow-card is styled, so it belongs to a chunk");
        // A single-member chunk is named after its member and carries its exact
        // bytes, which is what keeps the parse-time `css_href` and
        // `shadowrootadoptedstylesheets` references valid under bundling.
        assert_eq!(
            chunk.component_tags,
            vec!["shadow-card".to_string()],
            "an authored-Shadow stylesheet must stay in a chunk of its own"
        );
        assert_eq!(chunk.name, "shadow-card");
        assert_eq!(
            chunk.css, result.protocol.components["shadow-card"].css,
            "its chunk must carry the component's own bytes unchanged"
        );
    }

    #[test]
    fn bundling_never_links_a_stylesheet_the_build_did_not_write() {
        // The rendered page is the contract: every stylesheet URL the browser is
        // told to fetch — document links and declarative Shadow roots alike —
        // must name a file the bundled build actually emitted.
        let app = bundling_app();
        let mut options = light_options(app.path());
        options.css = CssStrategy::Link;
        options.css_bundle = true;
        let result = build(options).unwrap();

        let emitted: HashSet<&str> = result
            .css_files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        let html = render_html(&result.protocol, "/");
        let linked = linked_stylesheets(&html);
        assert!(
            !linked.is_empty(),
            "the page should link at least one stylesheet: {html}"
        );
        for href in &linked {
            let name = href.rsplit('/').next().unwrap_or(href);
            assert!(
                emitted.contains(name),
                "page links `{href}`, which the bundled build did not write: {emitted:?}"
            );
        }
    }

    #[test]
    fn bundling_is_rejected_for_the_module_strategy() {
        let app = bundling_app();
        let mut options = light_options(app.path());
        options.css = CssStrategy::Module;
        options.css_bundle = true;

        let Err(WebUIError::InvalidBuildOptions(message)) = build(options) else {
            panic!("Module builds resolve import-map specifiers per component");
        };
        assert!(
            message.contains("--css link"),
            "the error should name a strategy that works: {message}"
        );
    }

    #[test]
    fn bundled_rendering_delivers_the_same_css_in_the_same_order() {
        // Style mode inlines the CSS, so the rendered document carries the whole
        // cascade and the two builds can be compared rule for rule.
        let extract = |html: &str| -> Vec<String> {
            let mut blocks = Vec::new();
            let mut rest = html;
            while let Some(start) = rest.find("data-webui-strategy=\"style\">") {
                rest = &rest[start + "data-webui-strategy=\"style\">".len()..];
                match rest.find("</style>") {
                    Some(end) => {
                        blocks.push(rest[..end].to_string());
                        rest = &rest[end..];
                    }
                    None => break,
                }
            }
            blocks
        };

        let mut plan = Vec::new();
        for bundle in [false, true] {
            let app = bundling_app();
            let mut options = light_options(app.path());
            options.css = CssStrategy::Style;
            options.css_bundle = bundle;
            let result = build(options).unwrap();
            let html = render_html(&result.protocol, "/");
            plan.push(extract(&html).join("\n"));
        }

        assert_eq!(
            plan[1], plan[0],
            "bundling must not change the delivered cascade"
        );
        assert!(!plan[0].is_empty(), "fixture must deliver CSS");
    }

    #[test]
    fn bundled_rendering_never_repeats_a_chunk_across_css_trees() {
        let app = bundling_app();
        let mut options = light_options(app.path());
        options.css = CssStrategy::Style;
        options.css_bundle = true;
        let result = build(options).unwrap();

        let html = render_html(&result.protocol, "/");
        let resources = emitted_resources(&html);
        // `shared-card` is reached by the document tree and by `shadow-card`'s
        // ShadowRoot. Each tree scopes styles separately, so it is delivered once
        // per tree and never twice within one.
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for resource in &resources {
            *counts.entry(*resource).or_insert(0) += 1;
        }
        let shadow_start = html
            .find(r#"<template shadowrootmode="open""#)
            .expect("declarative Shadow root");
        let document_resources = emitted_resources(&html[..shadow_start]);
        let mut document_counts: HashMap<&str, usize> = HashMap::new();
        for resource in &document_resources {
            *document_counts.entry(*resource).or_insert(0) += 1;
        }
        for (resource, count) in &document_counts {
            assert_eq!(
                *count, 1,
                "`{resource}` was delivered {count} times in the document tree: {resources:?}"
            );
        }
    }

    #[test]
    fn authored_shadow_css_bytes_are_not_lowered_or_trimmed() {
        let authored =
            " \n:host(.ready){color:red}:host-context(body){color:blue}::slotted(*){color:green}\n ";

        for strategy in [CssStrategy::Link, CssStrategy::Style, CssStrategy::Module] {
            let app = create_app_dir(&[
                ("index.html", "<my-card></my-card>"),
                (
                    "my-card.html",
                    r#"<template shadowrootmode="open"><p>content</p></template>"#,
                ),
                ("my-card.css", authored),
            ]);
            let mut options = default_options(app.path());
            options.css = strategy;
            let result = build(options).unwrap();

            match strategy {
                CssStrategy::Link => assert_eq!(result.css_files[0].1, authored),
                CssStrategy::Style | CssStrategy::Module => {
                    assert_eq!(result.protocol.components["my-card"].css, authored);
                    assert_eq!(
                        result.protocol.component_style_resource("my-card"),
                        Some(authored)
                    );
                }
            }
            assert_eq!(
                result
                    .protocol
                    .style_closure("my-card")
                    .expect("component closure"),
                ["my-card"],
                "the authored Shadow root owns its exact CSS resource"
            );

            let protocol = Protocol::new(result.protocol.clone());
            let mut writer = StringWriter { buf: String::new() };
            WebUIHandler::new()
                .render(
                    &protocol,
                    &serde_json::json!({}),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            match strategy {
                CssStrategy::Link => {
                    let href = &result.protocol.components["my-card"].css_href;
                    assert!(writer.buf.contains(&format!(
                        r#"<template shadowrootmode="open"><link rel="stylesheet" href="{href}" data-webui-resource="my-card" data-webui-strategy="link">"#
                    )));
                }
                CssStrategy::Style | CssStrategy::Module => {
                    let kind = if strategy == CssStrategy::Module {
                        "module"
                    } else {
                        "style"
                    };
                    assert!(writer.buf.contains(&format!(
                        r#"<style data-webui-resource="my-card" data-webui-strategy="{kind}">{authored}</style>"#
                    )));
                    let template_start = writer
                        .buf
                        .find(r#"<template shadowrootmode="open""#)
                        .expect("declarative Shadow root");
                    let style_start = writer
                        .buf
                        .find(&format!(
                            r#"<style data-webui-resource="my-card" data-webui-strategy="{kind}">"#
                        ))
                        .expect("tree-local style");
                    let content_start = writer.buf.find("<p>content</p>").expect("component body");
                    assert!(template_start < style_start && style_start < content_start);
                }
            }
        }
    }

    #[test]
    fn test_build_strips_non_legal_css_comments_from_output_file() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            (
                "my-card.css",
                "/* remove var(--ignored) */ .card { color: var(--textColor); }",
            ),
        ]);
        let result = build(default_options(app.path())).unwrap();

        assert_eq!(result.css_files[0].1, " .card { color: var(--textColor); }");
        assert_eq!(result.protocol.tokens, vec!["textColor"]);
    }

    #[test]
    fn test_build_preserves_legal_css_comments_by_default() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            (
                "my-card.css",
                "/*! @license MIT */ .card { color: red; } /* remove */",
            ),
        ]);
        let result = build(default_options(app.path())).unwrap();

        assert_eq!(
            result.css_files[0].1,
            "/*! @license MIT */ .card { color: red; } "
        );
    }

    #[test]
    fn test_build_legal_comments_none_strips_legal_css_comments() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", "/*! @license MIT */ .card { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.legal_comments = LegalComments::None;
        let result = build(options).unwrap();

        assert_eq!(result.css_files[0].1, " .card { color: red; }");
    }

    #[test]
    fn test_build_minify_link_style_module_bundle_and_inline_style() {
        let index_html = concat!(
            "<!doctype html><html><head>",
            "<style>/* strip */ body { margin: 0px 0.5rem; color: /*{{accent}}*/; }</style>",
            "</head><body><my-card>Hello</my-card><my-badge>New</my-badge></body></html>"
        );
        let card_html =
            r#"<template shadowrootmode="open"><div class="card"><slot></slot></div></template>"#;
        let card_css = "/*! @license MIT */\n/* strip */\n:host([size=\"small\"]) {\n  padding: 0px 0.5rem;\n  color: #aabbcc;\n}\n";
        let badge_html = r#"<span class="badge"><slot></slot></span>"#;
        let badge_css = "/* strip */\n.badge {\n  margin: 0px;\n  opacity: 0.5;\n}\n";

        let app = create_app_dir(&[
            ("index.html", index_html),
            ("my-card.html", card_html),
            ("my-card.css", card_css),
            ("my-badge.html", badge_html),
            ("my-badge.css", badge_css),
        ]);

        // 1. Link mode with hashed filenames: hashes and bytes reflect minified CSS.
        let mut unminified_link_opts = default_options(app.path());
        unminified_link_opts.css_file_name_template = "[name]-[hash].[ext]".to_string();
        let unminified_link = build(unminified_link_opts).unwrap();

        let mut link_opts = default_options(app.path());
        link_opts.css_file_name_template = "[name]-[hash].[ext]".to_string();
        link_opts.minify = true;
        let minified_link = build(link_opts).unwrap();

        let (card_file, card_out) = minified_link
            .css_files
            .iter()
            .find(|(name, _)| name.starts_with("my-card-"))
            .expect("my-card css file");
        assert_eq!(
            card_out,
            "/*! @license MIT */:host([size=small]){color:#abc;padding:0 .5rem}"
        );
        let unminified_card_file = unminified_link
            .css_files
            .iter()
            .find(|(name, _)| name.starts_with("my-card-"))
            .map(|(name, _)| name.as_str())
            .expect("unminified my-card css file");
        assert_ne!(
            card_file.as_str(),
            unminified_card_file,
            "hashed filename must reflect minified CSS bytes"
        );
        assert_eq!(
            minified_link
                .protocol
                .components
                .get("my-card")
                .map(|c| c.css_href.as_str()),
            Some(card_file.as_str())
        );

        // Verify SSR inline <style> was minified and kept its signal binding.
        let protocol = Protocol::new(minified_link.protocol.clone());
        let mut writer = StringWriter { buf: String::new() };
        WebUIHandler::new()
            .render(
                &protocol,
                &serde_json::json!({"accent": "teal"}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        let rendered = writer.buf;
        assert!(
            rendered.contains("<style>body{color:teal;margin:0 .5rem}</style>"),
            "expected minified inline style in SSR output, got:\n{rendered}"
        );

        // 2. Style mode: protocol carries minified CSS.
        let mut style_opts = default_options(app.path());
        style_opts.css = CssStrategy::Style;
        style_opts.legal_comments = LegalComments::None;
        style_opts.minify = true;
        let minified_style = build(style_opts).unwrap();
        assert_eq!(
            minified_style
                .protocol
                .components
                .get("my-card")
                .map(|c| c.css.as_str()),
            Some(":host([size=small]){color:#abc;padding:0 .5rem}")
        );

        // 3. Module mode: CSS is minified before module delivery.
        let mut module_opts = default_options(app.path());
        module_opts.css = CssStrategy::Module;
        module_opts.legal_comments = LegalComments::None;
        module_opts.minify = true;
        let minified_module = build(module_opts).unwrap();
        assert_eq!(
            minified_module
                .protocol
                .components
                .get("my-card")
                .map(|c| c.css.as_str()),
            Some(":host([size=small]){color:#abc;padding:0 .5rem}")
        );

        // 4. Bundled Light CSS (`--css-bundle` + `--minify`): chunks concatenate minified CSS.
        let light_app = create_app_dir(&[
            ("index.html", "<my-a></my-a><my-b></my-b>"),
            ("my-a.html", "<div class=\"a\">A</div>"),
            ("my-a.css", "/* a */ .a { padding: 0.5rem; }"),
            ("my-b.html", "<div class=\"b\">B</div>"),
            ("my-b.css", "/* b */ .b { margin: 0px; }"),
        ]);
        let mut bundle_opts = light_options(light_app.path());
        bundle_opts.css = CssStrategy::Link;
        bundle_opts.css_bundle = true;
        bundle_opts.css_file_name_template = "[name]-[hash].[ext]".to_string();
        bundle_opts.minify = true;
        let bundled = build(bundle_opts).unwrap();
        assert_eq!(bundled.protocol.style_chunks.len(), 1);
        let chunk_href = &bundled.protocol.style_chunks[0].css_href;
        let chunk_css = bundled
            .css_files
            .iter()
            .find(|(name, _)| name == chunk_href)
            .map(|(_, css)| css.as_str())
            .expect("bundled chunk css file");
        assert_eq!(chunk_css, ".a{padding:.5rem}\n.b{margin:0}");
    }

    #[test]
    fn test_build_with_css_hashed_filename_template() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.css_file_name_template = "[name]-[hash].[ext]".to_string();
        let result = build(options).unwrap();

        assert_eq!(result.css_files.len(), 1);
        let generated = &result.css_files[0].0;
        assert!(generated.starts_with("my-card-"));
        assert!(generated.ends_with(".css"));
        assert_eq!(generated.len(), "my-card-".len() + 8 + ".css".len());
        assert_eq!(
            result
                .protocol
                .components
                .get("my-card")
                .map(|c| c.css_href.as_str()),
            Some(generated.as_str())
        );
    }

    #[test]
    fn test_asset_base_prefixes_handler_links_but_not_payload_resources() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><my-card>Hello</my-card></body></html>",
            ),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.css_file_name_template = "[name]-[hash].[ext]".to_string();
        options.asset_base = Some("https://cdn.example.com/assets/".to_string());
        let result = build(options).unwrap();

        let filename = &result.css_files[0].0;
        assert_eq!(
            result.protocol.component_style_resource("my-card"),
            Some(filename.as_str())
        );
        assert_eq!(
            result
                .protocol
                .style_closure("my-card")
                .expect("component closure"),
            ["my-card"]
        );

        let handler = WebUIHandler::new();
        let protocol = Protocol::new(result.protocol.clone());
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &protocol,
                &serde_json::json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        let prefixed = format!("https://cdn.example.com/assets/{filename}");
        assert!(
            writer.buf.contains(&format!(
                r#"<link rel="stylesheet" href="{}" data-webui-resource="my-card" data-webui-strategy="link">"#,
                prefixed.replace('/', "&#x2F;")
            )),
            "handler Shadow-root resource should use the asset base: {}",
            writer.buf
        );
        assert_eq!(
            result.protocol.component_style_resource("my-card"),
            Some(filename.as_str())
        );
    }

    #[test]
    fn test_asset_base_keeps_webui_template_style_free() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
            ("my-card.ts", "export {};"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.css_file_name_template = "[name]-[hash].[ext]".to_string();
        options.asset_base = Some("https://cdn.example.com/assets/".to_string());
        let result = build(options).unwrap();

        let filename = &result.css_files[0].0;
        let template = result
            .component_template_json("my-card")
            .expect("build-time template artifact");
        assert_eq!(
            result.protocol.component_style_resource("my-card"),
            Some(filename.as_str())
        );
        assert!(
            !template.contains(filename.as_str()) && !template.contains("cdn.example.com"),
            "WebUI templates must not duplicate handler-owned CSS links: {template}"
        );
    }

    #[test]
    fn test_invalid_css_template_is_rejected() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.css_file_name_template = "[name]-[bogus].[ext]".to_string();
        let result = build(options);

        assert!(matches!(result, Err(WebUIError::InvalidBuildOptions(_))));
    }

    #[test]
    fn test_css_filename_collision_is_rejected() {
        let app = create_app_dir(&[
            ("index.html", "<card-a>A</card-a><card-b>B</card-b>"),
            (
                "card-a.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("card-a.css", ".x { color: red; }"),
            (
                "card-b.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("card-b.css", ".x { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.css_file_name_template = "[hash].[ext]".to_string();
        let result = build(options);

        assert!(matches!(result, Err(WebUIError::InvalidBuildOptions(_))));
    }

    #[test]
    fn test_build_returns_static_component_asset_files() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            (
                "lazy-panel.html",
                r#"<if condition="ready"><p>{{title}}</p></if>"#,
            ),
            ("lazy-panel.ts", "export {};"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["lazy-panel".to_string()];

        let result = build(options).unwrap();

        assert_eq!(result.component_asset_files.len(), 2);
        assert_eq!(result.component_asset_files[0].name, "lazy-panel.webui.js");
        assert!(result.component_asset_files[0]
            .content
            .contains(r#""type":"webui-component-asset""#));
        assert!(result.component_asset_files[0]
            .content
            .contains(r#""version":4"#));
        assert!(result.component_asset_files[0]
            .content
            .contains(r#""root":"lazy-panel""#));
        assert!(result.component_asset_files[1]
            .content
            .contains(r#""c":[[["#));
        assert!(!result.component_asset_files[1]
            .content
            .contains("templateFunctions"));
        let root = &result.component_asset_files[0].content;
        let payload = &result.component_asset_files[1].content;
        for field in ["kind", "components", "requiredComponents"] {
            assert!(!root.contains(&format!("\"{field}\":")));
            assert!(!payload.contains(&format!("\"{field}\":")));
        }
        for field in ["type", "version\":4", "externalComponents", "imports"] {
            assert!(!payload.contains(&format!("\"{field}")));
        }
        assert!(!root.contains("\"templates\":"));
        assert!(!result.protocol.fragments.contains_key("lazy-panel"));
        assert!(
            !result
                .protocol
                .fragments
                .keys()
                .any(|key| key.starts_with("__webui_asset_root_")),
            "synthetic asset root fragments must not be serialized"
        );
    }

    #[test]
    fn component_assets_emit_enhanced_style_catalog_for_all_strategies() {
        for (strategy, kind) in [
            (CssStrategy::Link, "link"),
            (CssStrategy::Style, "style"),
            (CssStrategy::Module, "module"),
        ] {
            let app = create_app_dir(&[
                ("index.html", "<app-shell></app-shell>"),
                ("app-shell.html", "<p>Entry</p>"),
                ("lazy-panel.html", "<p>Lazy</p>"),
                ("lazy-panel.css", ".lazy{color:red}"),
            ]);
            let mut options = default_options(app.path());
            options.plugin = Some(Plugin::WebUI);
            options.css = strategy;
            options.component_asset_roots = vec!["lazy-panel".to_string()];

            let result = build(options).unwrap();
            let root = &result.component_asset_files[0].content;
            let component = &result.component_asset_files[1].content;
            assert!(root.contains(r#""version":4"#));
            assert!(component.contains(&format!(
                r#""componentStyles":{{"version":1,"strategy":"{kind}""#
            )));
            assert!(component.contains(&format!(r#""lazy-panel":{{"kind":"{kind}""#)));
            assert!(component.contains(r#""closures":{"lazy-panel":["lazy-panel"]}"#));
            if strategy == CssStrategy::Module {
                assert!(component
                    .contains(r#""lazy-panel":{"kind":"module","specifier":"lazy-panel","css":"#,));
            }
            if strategy == CssStrategy::Link {
                assert!(component.contains(r#""href":"lazy-panel.css""#));
                assert!(!component.contains("import.meta.url"));
            }
        }
    }

    #[test]
    fn test_build_emits_semantic_component_modules_and_keeps_them_out_of_protocol() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<entry-badge></entry-badge>"),
            ("entry-badge.html", "<span>Entry</span>"),
            ("entry-badge.css", ":host { display: inline-block; }"),
            (
                "lazy-panel.html",
                "<entry-badge></entry-badge><shared-detail></shared-detail><panel-only></panel-only>",
            ),
            (
                "secondary-panel.html",
                "<entry-badge></entry-badge><shared-detail></shared-detail><secondary-only></secondary-only>",
            ),
            ("shared-detail.html", "<p>Shared</p>"),
            ("shared-detail.css", ":host { display: block; }"),
            ("lazy-panel.css", ":host { color: green; }"),
            ("secondary-panel.css", ":host { color: blue; }"),
            ("panel-only.html", "<p>Panel</p>"),
            ("secondary-only.html", "<p>Secondary</p>"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots =
            vec!["lazy-panel".to_string(), "secondary-panel".to_string()];

        let result = build(options).unwrap();

        for tag in [
            "lazy-panel",
            "secondary-panel",
            "shared-detail",
            "panel-only",
            "secondary-only",
        ] {
            assert!(
                !result.protocol.fragments.contains_key(tag),
                "asset-only fragment <{tag}> must not be serialized"
            );
            assert!(
                !result.protocol.components.contains_key(tag),
                "asset-only component <{tag}> must not be serialized"
            );
        }

        assert!(result.protocol.fragments.contains_key("app-shell"));
        assert!(result.protocol.components.contains_key("entry-badge"));
        assert_eq!(
            result.protocol.component_asset_style_preloads,
            vec![
                webui_protocol::ComponentAssetStylePreload {
                    root: "lazy-panel".to_string(),
                    style_hrefs: vec![
                        "lazy-panel.css".to_string(),
                        "shared-detail.css".to_string(),
                    ],
                },
                webui_protocol::ComponentAssetStylePreload {
                    root: "secondary-panel".to_string(),
                    style_hrefs: vec![
                        "secondary-panel.css".to_string(),
                        "shared-detail.css".to_string(),
                    ],
                },
            ]
        );

        assert_eq!(result.component_asset_files.len(), 7);
        assert_eq!(result.component_asset_files[0].name, "lazy-panel.webui.js");
        assert_eq!(
            result.component_asset_files[1].name,
            "secondary-panel.webui.js"
        );
        let lazy = &result.component_asset_files[0].content;
        assert!(lazy.contains(r#""version":4"#));
        assert!(lazy.contains(r#""root":"lazy-panel""#));
        assert!(lazy.contains(r#""externalComponents":["entry-badge"]"#));
        assert!(lazy.contains(r#""entry-badge":{"kind":"link","href":"entry-badge.css"}"#));
        assert!(!lazy.contains(
            r#""entry-badge":{"kind":"link","href":new URL("entry-badge.css",import.meta.url).href}"#
        ));
        for tag in ["lazy-panel", "panel-only", "shared-detail"] {
            let payload = component_payload(&result.component_asset_files, tag);
            assert!(lazy.contains(&payload.name));
        }
        assert!(!lazy.contains("@microsoft/webui-framework/component-asset-runtime.js"));
        assert!(!lazy.contains("export const preload"));
        assert!(!lazy.contains("export const create"));
        assert!(!lazy.contains(r#""templates":{"entry-badge":"#));
        assert!(!lazy.contains(r#""templates":{"shared-detail":"#));

        let shared = component_payload(&result.component_asset_files, "shared-detail");
        assert!(!shared.content.contains(r#""kind":"component""#));
        assert!(shared.content.contains(r#""templates":{"shared-detail":"#));
        assert!(shared.content.contains(r#""href":"shared-detail.css""#));
        assert!(!shared.content.contains("import.meta.url"));
    }

    #[test]
    fn build_to_disk_preserves_noop_inputs_and_leaves_older_payloads() {
        let app = create_app_dir(&[
            ("index.html", "<main>Entry</main>"),
            ("lazy-panel.html", "<p>Initial</p>"),
        ]);
        let out = tempfile::tempdir().unwrap();
        let options = || {
            let mut options = default_options(app.path());
            options.plugin = Some(Plugin::WebUI);
            options.component_asset_roots = vec!["lazy-panel".to_string()];
            options
        };
        build_to_disk(options(), out.path()).unwrap();
        let root = out.path().join("lazy-panel.webui.js");
        let before = fs::metadata(&root).unwrap().modified().unwrap();
        build_to_disk(options(), out.path()).unwrap();
        assert_eq!(before, fs::metadata(&root).unwrap().modified().unwrap());

        for generation in 0..5 {
            fs::write(
                app.path().join("lazy-panel.html"),
                format!("<p>{generation}</p>"),
            )
            .unwrap();
            build_to_disk(options(), out.path()).unwrap();
        }
        assert_eq!(
            fs::read_dir(out.path().join("components")).unwrap().count(),
            6
        );
    }

    #[test]
    fn test_component_asset_graph_is_root_order_independent_with_stable_imports() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<p>Entry</p>"),
            ("root-a.html", "<shared-detail></shared-detail>"),
            ("root-b.html", "<shared-detail></shared-detail>"),
            ("shared-detail.html", "<p>Shared</p>"),
        ]);
        let build_files = |roots: Vec<String>| {
            let mut options = default_options(app.path());
            options.plugin = Some(Plugin::WebUI);
            options.component_asset_roots = roots;
            options.css_file_name_template = "[name]-[hash].[ext]".to_string();
            build(options).unwrap().component_asset_files
        };

        let forward = build_files(vec!["root-a".to_string(), "root-b".to_string()]);
        let reverse = build_files(vec!["root-b".to_string(), "root-a".to_string()]);

        assert_eq!(forward, reverse);
        let shared_name = &component_payload(&forward, "shared-detail").name;
        assert!(forward[0].content.contains(shared_name));
        assert!(forward[1].content.contains(shared_name));
    }

    #[test]
    fn test_component_asset_style_preloads_use_final_css_hrefs() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<p>Entry</p>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
            ("lazy-panel.css", ":host { display: block; }"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["lazy-panel".to_string()];
        options.css_file_name_template = "[name]-[hash].[ext]".to_string();
        options.asset_base = Some("https://cdn.example.com/webui/".to_string());

        let result = build(options).unwrap();
        let preload = &result.protocol.component_asset_style_preloads[0];

        assert_eq!(preload.root, "lazy-panel");
        assert_eq!(preload.style_hrefs.len(), 1);
        assert_eq!(preload.style_hrefs[0], result.css_files[0].0);
        assert!(preload.style_hrefs[0].starts_with("lazy-panel-"));
        assert!(preload.style_hrefs[0].ends_with(".css"));
    }

    #[test]
    fn test_light_component_asset_styles_are_retained_for_document_links() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<p>Entry</p>"),
            ("z-lazy-panel.html", "<a-lazy-child></a-lazy-child>"),
            ("z-lazy-panel.css", ".z-lazy-panel { display: block; }"),
            ("a-lazy-child.html", "<p>Child</p>"),
            ("a-lazy-child.css", ".a-lazy-child { color: green; }"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.dom = DomStrategy::Light;
        options.component_asset_roots = vec!["z-lazy-panel".to_string()];

        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.component_asset_style_preloads,
            vec![webui_protocol::ComponentAssetStylePreload {
                root: "z-lazy-panel".to_string(),
                style_hrefs: vec![
                    "z-lazy-panel.css".to_string(),
                    "a-lazy-child.css".to_string(),
                ],
            }]
        );
    }

    #[test]
    fn test_metafile_describes_static_import_graph() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<p>Entry</p>"),
            ("root-a.html", "<shared-detail></shared-detail>"),
            ("root-b.html", "<shared-detail></shared-detail>"),
            ("shared-detail.html", "<p>Shared</p>"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["root-a".to_string(), "root-b".to_string()];
        options.metafile = true;

        let result = build(options).unwrap();
        let metafile = result.metafile.as_deref().unwrap();
        let value: serde_json::Value = serde_json::from_str(metafile).unwrap();
        assert!(value["inputs"]
            .get("webui:component/shared-detail")
            .is_some());
        assert_eq!(
            value["outputs"]["root-a.webui.js"]["entryPoint"],
            "webui:component/root-a"
        );
        let shared = component_payload(&result.component_asset_files, "shared-detail");
        assert_eq!(
            value["outputs"]["root-a.webui.js"]["imports"][1]["path"],
            shared.name
        );
        assert_eq!(
            value["outputs"]["root-a.webui.js"]["imports"][1]["kind"],
            "import-statement"
        );
        assert_eq!(
            value["inputs"]["webui:component/root-a"]["imports"][0]["kind"],
            "import-statement"
        );
        assert_eq!(
            value["outputs"]["root-a.webui.js"]["exports"],
            serde_json::json!(["default"])
        );
        assert_eq!(
            value["outputs"][&shared.name]["bytes"],
            shared.content.len()
        );
        assert_eq!(value["lazyPacks"], serde_json::json!([]));
    }

    #[test]
    fn test_component_assets_reject_routes_with_stable_diagnostic() {
        let app = create_app_dir(&[
            (
                "index.html",
                r#"<route path="/" component="app-shell" exact />"#,
            ),
            ("app-shell.html", "<p>Entry</p>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["lazy-panel".to_string()];

        let error = build(options).unwrap_err();
        match error {
            WebUIError::ComponentAssets(diagnostic) => {
                assert_eq!(
                    diagnostic.error_code(),
                    Some(webui_parser::codes::COMPONENT_ASSETS_WITH_ROUTES)
                );
                assert!(diagnostic.help_text().is_some());
            }
            other => panic!("expected route diagnostic, received {other}"),
        }
    }

    #[test]
    fn test_component_asset_input_name_is_independent_from_css_template() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
            ("lazy-panel.css", ".panel { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["lazy-panel".to_string()];
        options.css_file_name_template = "[name]".to_string();

        let result = build(options).unwrap();

        assert!(result
            .component_asset_files
            .iter()
            .any(|file| file.name == "lazy-panel.webui.js"));
        assert!(result
            .css_files
            .iter()
            .any(|(name, _)| name == "lazy-panel"));
    }

    #[test]
    fn test_build_to_disk_rejects_protocol_name_collision_before_writing() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
            ("lazy-panel.css", ".panel { color: red; }"),
        ]);
        let out = TempDir::new().unwrap();
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["lazy-panel".to_string()];
        options.css_file_name_template = "protocol.bin".to_string();

        let result = build_to_disk(options, out.path());

        assert!(matches!(result, Err(WebUIError::InvalidBuildOptions(_))));
        assert!(!out.path().join("protocol.bin").exists());
    }

    #[test]
    fn test_css_href_set_for_light_dom_link_strategy() {
        let app = create_app_dir(&[
            ("index.html", "<has-css>A</has-css><no-css>B</no-css>"),
            ("has-css.html", "<p>styled</p>"),
            ("has-css.css", ".yes { color: green; }"),
            ("no-css.html", "<p>plain</p>"),
        ]);
        let options = default_options(app.path());
        let result = build(options).unwrap();

        let href = result
            .protocol
            .components
            .get("has-css")
            .map(|c| c.css_href.as_str())
            .unwrap_or("");
        assert_eq!(
            href, "has-css.css",
            "Light×Link component with CSS should have css_href"
        );

        let no_href = result
            .protocol
            .components
            .get("no-css")
            .map(|c| c.css_href.as_str())
            .unwrap_or("");
        assert!(
            no_href.is_empty(),
            "Component without CSS should have empty css_href"
        );
    }

    #[test]
    fn test_authored_shadow_under_light_matches_ssr_protocol_and_webui_metadata() {
        let app = create_app_dir(&[
            ("index.html", "<shadow-card>projected</shadow-card>"),
            (
                "shadow-card.html",
                "<!-- lead --><template shadowrootmode=\"open\"><slot></slot></template><!-- tail -->",
            ),
        ]);
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        let result = build(options).unwrap();

        assert!(result.protocol.component_uses_shadow_dom("shadow-card"));
        assert!(result
            .component_template_json("shadow-card")
            .unwrap()
            .contains("\"sd\":1"));

        let component_html: String = result.protocol.fragments["shadow-card"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            component_html,
            "<template shadowrootmode=\"open\"><slot></slot></template>"
        );
        let entry_html: String = result.protocol.fragments["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(!entry_html.contains("data-wl"));
    }

    #[test]
    fn test_css_href_empty_for_module_strategy() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>A</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><p><slot></slot></p></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.css = CssStrategy::Module;
        let result = build(options).unwrap();

        let href = result
            .protocol
            .components
            .get("my-card")
            .map(|c| c.css_href.as_str())
            .unwrap_or("");
        assert!(href.is_empty(), "Module-strategy should not set css_href");
        assert!(
            !result.protocol.components["my-card"].css.is_empty(),
            "Module-strategy should still populate css content"
        );
    }

    #[test]
    fn test_build_to_disk_creates_nested_output_dir() {
        let app = create_app_dir(&[("index.html", "<h1>Hello</h1>")]);
        let out = TempDir::new().unwrap();
        let nested = out.path().join("nested").join("output");

        let stats = build_to_disk(default_options(app.path()), &nested).unwrap();
        assert!(nested.join("protocol.bin").exists());
        assert!(stats.fragment_count > 0);
    }

    #[test]
    fn test_build_missing_entry() {
        let app = create_app_dir(&[("other.html", "<h1>Not index</h1>")]);
        let result = build(default_options(app.path()));

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, WebUIError::Io { .. }));
    }

    #[test]
    fn test_build_module_css() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let mut options = default_options(app.path());
        options.css = CssStrategy::Module;

        let result = build(options).unwrap();
        // Module mode emits <script type="importmap"> data URIs — no external CSS files
        assert!(result.css_files.is_empty());
        assert_eq!(result.stats.css_file_count, 0);
        assert!(result.stats.fragment_count > 0);
    }

    #[test]
    fn test_build_custom_entry() {
        let app = create_app_dir(&[("page.html", "<h1>Custom</h1>")]);
        let mut options = default_options(app.path());
        options.entry = "page.html".to_string();

        let result = build(options).unwrap();
        assert!(result.protocol.fragments.contains_key("page.html"));
        assert!(!result.protocol.fragments.contains_key("index.html"));
    }

    #[test]
    fn test_inspect_bytes_invalid() {
        let result = inspect_bytes(b"not a WebUI protocol");
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), WebUIError::Protocol(_)));
    }

    #[test]
    fn test_inspect_file() {
        let app = create_app_dir(&[("index.html", "<h1>Hello</h1>")]);
        let out = TempDir::new().unwrap();
        build_to_disk(default_options(app.path()), out.path()).unwrap();

        let json_str = inspect(&out.path().join("protocol.bin")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert!(parsed["fragments"]["index.html"]["fragments"].is_array());
    }

    #[test]
    fn test_inspect_missing_file() {
        let result = inspect(Path::new("/nonexistent/protocol.bin"));
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), WebUIError::Io { .. }));
    }

    #[test]
    fn test_build_with_components_local_path() {
        let app = create_app_dir(&[("index.html", "<ext-card>Hello</ext-card>")]);
        let ext_dir = TempDir::new().unwrap();
        fs::write(
            ext_dir.path().join("ext-card.html"),
            r#"<template shadowrootmode="open"><div class="card"><slot></slot></div></template>"#,
        )
        .unwrap();
        fs::write(
            ext_dir.path().join("ext-card.css"),
            ".card { border: 1px solid #ccc; }",
        )
        .unwrap();

        let mut options = default_options(app.path());
        options.components = vec![ext_dir.path().to_string_lossy().to_string()];

        let result = build(options).unwrap();
        assert!(result.protocol.fragments.contains_key("index.html"));
        assert_eq!(result.css_files.len(), 1);
        assert!(result.css_files[0].1.contains("border"));
    }

    #[test]
    fn test_build_with_scriptless_component_path_emits_dormant_template() {
        let app = create_app_dir(&[("index.html", "<ext-card></ext-card>")]);
        let ext_dir = TempDir::new().unwrap();
        fs::write(ext_dir.path().join("ext-card.html"), "<p>{{title}}</p>").unwrap();

        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.components = vec![ext_dir.path().to_string_lossy().to_string()];

        let result = build(options).unwrap();
        assert!(result
            .component_templates
            .iter()
            .any(|template| template.tag_name == "ext-card"));
        let component = result
            .protocol
            .components
            .get("ext-card")
            .expect("external scriptless component metadata should be retained");
        assert!(component.hydration_keys.is_empty());
        assert_eq!(component.navigation_keys, ["title"]);
        assert!(component.is_template_host);
        assert!(component.has_client_template);
    }

    #[test]
    fn test_build_rejects_projection_manifest_with_non_webui_plugin() {
        let app = create_app_dir(&[
            ("index.html", "<demo-card></demo-card>"),
            ("demo-card.html", "<p>{{name}}</p>"),
            ("demo-card.ts", "export {};"),
        ]);
        let manifest_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("demo-card.ts", "export {};")],
            &[("projection-bundle.js", "output")],
            &[(
                "demo-card",
                "demo-card.ts",
                &["projection-bundle.js"],
                &["name"],
                &["name"],
            )],
        );
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut options = default_options(app.path());
        // No plugin selected: default/FAST builds are incompatible with
        // projection manifests (`PROJ-B002`).
        options.projection_manifests = vec![manifest.into()];
        let err = build(options).expect_err("non-WebUI plugin + manifest should be rejected");
        assert!(
            err.chain_message().contains("PROJ-B002"),
            "msg: {}",
            err.chain_message()
        );
    }

    #[test]
    fn test_build_rejects_missing_scripted_component_coverage() {
        let app = create_app_dir(&[
            ("index.html", "<demo-card></demo-card>"),
            ("demo-card.html", "<p>{{name}}</p>"),
            ("demo-card.ts", "export {};"),
        ]);
        // Manifest is valid but never mentions `demo-card`, the only
        // compiled scripted component in this build.
        let manifest_json =
            projection::test_support::build_valid_manifest_json(app.path(), &[], &[], &[]);
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest.into()];
        let err = build(options).expect_err("missing coverage should fail the build");
        let message = err.chain_message();
        assert!(message.contains("PROJ-B001"), "msg: {message}");
        assert!(message.contains("demo-card"), "msg: {message}");
    }

    #[test]
    fn test_build_allows_unused_discovered_scripted_component_without_coverage() {
        let app = create_app_dir(&[
            ("index.html", "<demo-card></demo-card>"),
            ("demo-card.html", "<p>{{name}}</p>"),
            ("demo-card.ts", "export {};"),
            // `unused-card` is a scripted component discovered on disk but
            // never referenced from `index.html`, so it is not compiled
            // into the protocol and does not require manifest coverage.
            ("unused-card.html", "<p>{{title}}</p>"),
            ("unused-card.ts", "export {};"),
        ]);
        let manifest_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("demo-card.ts", "export {};")],
            &[("projection-bundle.js", "output")],
            &[(
                "demo-card",
                "demo-card.ts",
                &["projection-bundle.js"],
                &["name"],
                &["name"],
            )],
        );
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest.into()];
        let result = build(options).unwrap();

        assert!(!result.protocol.fragments.contains_key("unused-card"));
        let component = result.protocol.components.get("demo-card").unwrap();
        assert_eq!(component.hydration_keys, vec!["name"]);
    }

    #[test]
    fn test_build_allows_asset_only_scripted_component_without_projection_coverage() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<p>Entry</p>"),
            ("lazy-panel.html", "<p>{{title}}</p>"),
            ("lazy-panel.ts", "export {};"),
        ]);
        let manifest_json =
            projection::test_support::build_valid_manifest_json(app.path(), &[], &[], &[]);
        let manifest = projection::test_support::write_manifest(
            app.path(),
            "webui-projection.json",
            &manifest_json,
        );
        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.component_asset_roots = vec!["lazy-panel".to_string()];
        options.projection_manifests = vec![manifest.into()];

        let result = build(options).unwrap();

        assert_eq!(result.component_asset_files.len(), 2);
        assert!(!result.protocol.fragments.contains_key("lazy-panel"));
        assert!(!result.protocol.components.contains_key("lazy-panel"));
    }

    #[test]
    fn test_build_merges_multiple_projection_manifest_fragments() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><body><card-a></card-a><card-b></card-b></body></html>",
            ),
            ("card-a.html", "<p>{{alpha}}</p>"),
            ("card-a.ts", "export {};"),
            ("card-b.html", "<p>{{beta}}</p>"),
            ("card-b.ts", "export {};"),
        ]);
        let json_a = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("card-a.ts", "export {};")],
            &[("card-a.js", "output-a")],
            &[(
                "card-a",
                "card-a.ts",
                &["card-a.js"],
                &["alpha"],
                &["alpha"],
            )],
        );
        let manifest_a =
            projection::test_support::write_manifest(app.path(), "fragment-a.json", &json_a);
        let json_b = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("card-b.ts", "export {};")],
            &[("card-b.js", "output-b")],
            &[("card-b", "card-b.ts", &["card-b.js"], &["beta"], &["beta"])],
        );
        let manifest_b =
            projection::test_support::write_manifest(app.path(), "fragment-b.json", &json_b);

        let mut options = default_options(app.path());
        options.plugin = Some(Plugin::WebUI);
        options.projection_manifests = vec![manifest_a.into(), manifest_b.into()];
        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.initial_state_strategy,
            webui_protocol::InitialStateStrategy::Components as i32
        );
        let card_a = result.protocol.components.get("card-a").unwrap();
        assert_eq!(card_a.hydration_keys, vec!["alpha"]);
        let card_b = result.protocol.components.get("card-b").unwrap();
        assert_eq!(card_b.hydration_keys, vec!["beta"]);
    }

    #[test]
    fn test_build_hello_world_example() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let app_dir = manifest_dir.join("../../examples/app/hello-world/src");

        let result = build(BuildOptions {
            app_dir,
            entry: "index.html".to_string(),
            ..BuildOptions::default()
        })
        .unwrap();

        let index = &result.protocol.fragments["index.html"].fragments;
        assert!(index.iter().any(
            |f| matches!(f.fragment.as_ref(), Some(Fragment::ForLoop(fl)) if fl.collection == "people")
        ));
        assert!(index
            .iter()
            .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::IfCond(_)))));
    }

    // ── Security tests ───────────────────────────────────────────────

    #[test]
    fn test_build_to_disk_css_stays_in_output_dir() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let out = TempDir::new().unwrap();

        build_to_disk(default_options(app.path()), out.path()).unwrap();

        // Verify CSS file is written inside out_dir
        let css_path = out.path().join("my-card.css");
        assert!(css_path.exists());
        let canonical = css_path.canonicalize().unwrap();
        let out_canonical = out.path().canonicalize().unwrap();
        assert!(
            canonical.starts_with(&out_canonical),
            "CSS file escaped output directory"
        );
    }

    // ── Performance / edge case tests ────────────────────────────────

    #[test]
    fn test_build_empty_html() {
        let app = create_app_dir(&[("index.html", "")]);
        let result = build(default_options(app.path())).unwrap();

        assert!(result.protocol.fragments.contains_key("index.html"));
        assert_eq!(result.stats.fragment_count, 0);
        assert!(result.stats.protocol_size_bytes > 0);
    }

    #[test]
    fn test_build_to_disk_inline_mode_no_css_files() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let out = TempDir::new().unwrap();
        let mut options = default_options(app.path());
        options.css = CssStrategy::Style;

        let stats = build_to_disk(options, out.path()).unwrap();

        assert!(out.path().join("protocol.bin").exists());
        assert!(!out.path().join("my-card.css").exists());
        assert_eq!(stats.css_file_count, 0);
    }

    #[test]
    fn test_build_multiple_components_css() {
        let app = create_app_dir(&[
            ("index.html", "<card-a>A</card-a><card-b>B</card-b>"),
            (
                "card-a.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("card-a.css", ".a { color: red; }"),
            (
                "card-b.html",
                r#"<template shadowrootmode="open"><span><slot></slot></span></template>"#,
            ),
            ("card-b.css", ".b { color: blue; }"),
        ]);
        let result = build(default_options(app.path())).unwrap();

        assert_eq!(result.css_files.len(), 2);
        assert_eq!(result.stats.css_file_count, 2);
        let filenames: Vec<&str> = result.css_files.iter().map(|(n, _)| n.as_str()).collect();
        assert!(filenames.contains(&"card-a.css"));
        assert!(filenames.contains(&"card-b.css"));
    }

    #[test]
    fn test_build_unused_component_css_not_emitted() {
        // card-b is registered but not referenced in index.html
        let app = create_app_dir(&[
            ("index.html", "<card-a>A</card-a>"),
            (
                "card-a.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("card-a.css", ".a { color: red; }"),
            (
                "card-b.html",
                r#"<template shadowrootmode="open"><span><slot></slot></span></template>"#,
            ),
            ("card-b.css", ".b { color: blue; }"),
        ]);
        let result = build(default_options(app.path())).unwrap();

        assert_eq!(result.css_files.len(), 1);
        assert_eq!(result.css_files[0].0, "card-a.css");
    }

    #[test]
    fn test_build_unused_component_render_policy_not_emitted() {
        let app = create_app_dir(&[
            ("index.html", "<card-a>A</card-a>"),
            (
                "card-a.html",
                r#"<template w-render="lazy" w-reserve-block-size="10px"><div>a</div></template>"#,
            ),
            (
                "card-b.html",
                r#"<template w-render="lazy" w-reserve-block-size="20px"><div>b</div></template>"#,
            ),
        ]);
        let result = build(default_options(app.path())).unwrap();

        assert!(result.protocol.component_render_css.contains("card-a"));
        assert!(!result.protocol.component_render_css.contains("card-b"));
    }

    #[test]
    fn test_build_persists_interaction_work_policy() {
        let app = create_app_dir(&[
            ("index.html", "<interaction-shell></interaction-shell>"),
            (
                "interaction-shell.html",
                r#"<template w-hydrate="interaction"><button>Open</button></template>"#,
            ),
            (
                "interaction-shell.ts",
                "customElements.define('interaction-shell', class extends HTMLElement {});",
            ),
        ]);
        for plugin in [Plugin::WebUI, Plugin::FastV3] {
            let is_webui = matches!(plugin, Plugin::WebUI);
            let mut options = default_options(app.path());
            options.plugin = Some(plugin);
            let result = build(options).expect("interaction policy build");
            let component = &result.protocol.components["interaction-shell"];
            assert_eq!(
                component.work_policy,
                webui_protocol::ComponentWorkPolicy::Interaction as i32
            );
            if is_webui {
                assert!(result
                    .component_template_json("interaction-shell")
                    .unwrap()
                    .contains(r#""wp":3"#));
            }
        }
    }

    #[test]
    fn test_build_persists_combined_render_interaction_policy() {
        let app = create_app_dir(&[
            ("index.html", "<interaction-panel></interaction-panel>"),
            (
                "interaction-panel.html",
                concat!(
                    r#"<template w-render="lazy" w-reserve-block-size="18rem" "#,
                    r#"w-hydrate="interaction"><button>Open</button></template>"#,
                ),
            ),
            (
                "interaction-panel.ts",
                "customElements.define('interaction-panel', class extends HTMLElement {});",
            ),
        ]);
        for plugin in [Plugin::WebUI, Plugin::FastV3] {
            let is_webui = matches!(plugin, Plugin::WebUI);
            let mut options = default_options(app.path());
            options.plugin = Some(plugin);
            let result = build(options).expect("combined interaction policy build");
            let component = &result.protocol.components["interaction-panel"];
            assert_eq!(
                component.work_policy,
                webui_protocol::ComponentWorkPolicy::LazyRenderInteraction as i32
            );
            assert!(result
                .protocol
                .component_render_css
                .contains("interaction-panel"));
            if is_webui {
                assert!(result
                    .component_template_json("interaction-panel")
                    .unwrap()
                    .contains(r#""wp":4"#));
            }
        }
    }

    #[test]
    fn test_inspect_roundtrip_preserves_content() {
        let app = create_app_dir(&[("index.html", "<h1>{{title}}</h1>")]);
        let result = build(default_options(app.path())).unwrap();

        let json_str = inspect_bytes(&result.protocol_bytes).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();

        let fragments = &parsed["fragments"]["index.html"]["fragments"];
        assert!(fragments.is_array());
        assert!(!fragments.as_array().unwrap().is_empty());
    }

    #[test]
    fn test_build_nonexistent_app_dir() {
        let options = BuildOptions {
            app_dir: PathBuf::from("/nonexistent/path/that/does/not/exist"),
            ..BuildOptions::default()
        };
        let result = build(options);
        assert!(result.is_err());
    }

    #[test]
    fn test_build_allows_fallback_chain_when_all_theme_tokens_exist() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            (
                "my-card.css",
                ":host { color: var(--token-a, var(--token-b, var(--token-c))); }",
            ),
        ]);
        let mut options = default_options(app.path());
        options.theme = Some(TokenFile {
            themes: HashMap::from([(
                "light".to_string(),
                HashMap::from([
                    ("token-a".to_string(), "red".to_string()),
                    ("token-b".to_string(), "blue".to_string()),
                    ("token-c".to_string(), "green".to_string()),
                ]),
            )]),
        });

        let result = build(options).expect("all fallback tokens are defined");
        assert!(result.protocol.tokens.contains(&"token-a".to_string()));
        assert!(result.protocol.tokens.contains(&"token-b".to_string()));
        assert!(result.protocol.tokens.contains(&"token-c".to_string()));
    }

    #[test]
    fn test_build_allows_literal_fallback_token_absent_from_theme() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.css", ":host { color: var(--brand, #000); }"),
        ]);
        let mut options = default_options(app.path());
        options.theme = Some(TokenFile {
            themes: HashMap::from([("light".to_string(), HashMap::new())]),
        });

        // The CSS literal fallback (`#000`) means `--brand` is not required from
        // the theme, so the build must succeed — but the token is still hoisted
        // so the runtime resolves it when a theme provides it.
        let result = build(options).expect("literal fallback should not fail the build");
        assert!(result.protocol.tokens.contains(&"brand".to_string()));
        // `--brand` is absent from every theme and only used with a literal
        // fallback, so it is surfaced as a non-fatal typo advisory.
        assert_eq!(result.warnings.len(), 1, "warnings: {:?}", result.warnings);
        assert!(result.warnings[0].body().contains("--brand"));
    }

    #[test]
    fn test_build_ancestor_inline_style_definition_after_comment_satisfies_descendant() {
        // `--foo-bar` is defined in the entry's inline <style> after a signal
        // comment and consumed inside a component. Custom properties inherit
        // through Shadow DOM, so the ancestor definition must satisfy the
        // descendant and the token must not be required from the theme.
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head><style>:root {\n  /*{{{tokens.light}}}*/\n  --foo-bar: 100px;\n}</style></head><body><my-card></my-card></body></html>",
            ),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.css", ":host { padding: var(--foo-bar); }"),
        ]);
        let mut options = default_options(app.path());
        options.theme = Some(TokenFile {
            themes: HashMap::from([("light".to_string(), HashMap::new())]),
        });

        let result = build(options)
            .expect("ancestor inline-style definition (after a comment) should satisfy the child");
        assert!(
            !result.protocol.tokens.contains(&"foo-bar".to_string()),
            "ancestor-defined token should not be hoisted: {:?}",
            result.protocol.tokens
        );
    }

    #[test]
    fn test_build_without_theme_produces_no_warnings() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.css", ":host { color: var(--brand, #000); }"),
        ]);
        let result = build(default_options(app.path())).unwrap();
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn test_build_warns_for_multiple_outlets_in_route_component() {
        let app = create_app_dir(&[
            (
                "index.html",
                r#"<route path="/" component="app-shell"><route path="child" component="child-page" exact /></route>"#,
            ),
            (
                "app-shell.html",
                r#"<main><outlet /></main><aside><outlet /></aside>"#,
            ),
            ("child-page.html", "<p>Child</p>"),
        ]);

        let result = build(default_options(app.path())).unwrap();
        assert_eq!(result.warnings.len(), 1, "warnings: {:?}", result.warnings);
        let warning = &result.warnings[0];
        assert_eq!(warning.severity(), Severity::Warning);
        assert_eq!(
            warning.error_code(),
            Some(webui_parser::codes::MULTIPLE_OUTLETS)
        );
        assert_eq!(warning.component_name(), Some("app-shell"));
        assert!(warning.help_text().is_some());
    }

    #[test]
    fn test_build_warns_for_outlets_across_component_templates() {
        let app = create_app_dir(&[
            (
                "index.html",
                r#"<route path="/" component="app-shell"><route path="child" component="child-page" exact /></route>"#,
            ),
            (
                "app-shell.html",
                r#"<nested-layout></nested-layout><aside><outlet /></aside>"#,
            ),
            ("nested-layout.html", "<main><outlet /></main>"),
            ("child-page.html", "<p>Matched child</p>"),
        ]);

        let result = build(default_options(app.path())).unwrap();
        let html = render_html(&result.protocol, "/child");
        assert_eq!(html.matches("<p>Matched child</p>").count(), 1, "{html}");
        assert!(html.contains("<aside></aside>"), "{html}");
        assert_eq!(result.warnings.len(), 1, "warnings: {:?}", result.warnings);
        assert_eq!(
            result.warnings[0].error_code(),
            Some(webui_parser::codes::MULTIPLE_OUTLETS)
        );
        assert_eq!(result.warnings[0].component_name(), Some("app-shell"));
    }

    #[test]
    fn test_build_excludes_tokens_defined_by_ancestor_component_css() {
        let app = create_app_dir(&[
            ("index.html", "<component-a></component-a>"),
            ("component-a.html", "<component-b></component-b>"),
            ("component-a.css", ":host { --brand-color: red; }"),
            ("component-b.html", "<div>Child</div>"),
            ("component-b.css", ":host { color: var(--brand-color); }"),
        ]);
        let mut options = default_options(app.path());
        options.theme = Some(TokenFile {
            themes: HashMap::from([("light".to_string(), HashMap::new())]),
        });

        let result =
            build(options).expect("ancestor component custom property should satisfy child");
        assert!(
            !result.protocol.tokens.contains(&"brand-color".to_string()),
            "ancestor-defined token should not be exposed: {:?}",
            result.protocol.tokens
        );
    }

    #[test]
    fn test_build_scoped_parent_overrides_preserve_theme_defaults() {
        for selector in [
            ".green",
            ":host([split]) plain-control",
            ":host([active])",
            "@media (width > 10000px) { :host",
            "@supports (display: unknown) { :host",
            "@container (width > 10000px) { :host",
        ] {
            let mut css = format!("{selector} {{ --brand: var(--green); }}");
            if selector.starts_with('@') {
                css.push('}');
            }
            let app = create_app_dir(&[
                ("index.html", "<layout-container></layout-container>"),
                (
                    "layout-container.html",
                    "<plain-control></plain-control><div class=\"green\"><plain-control></plain-control></div>",
                ),
                ("layout-container.css", &css),
                ("plain-control.html", "<button>Primary</button>"),
                ("plain-control.css", "button { color: var(--brand); }"),
            ]);
            let mut options = default_options(app.path());
            options.theme = Some(TokenFile {
                themes: HashMap::from([(
                    "light".to_string(),
                    HashMap::from([
                        ("brand".to_string(), "black".to_string()),
                        ("green".to_string(), "green".to_string()),
                    ]),
                )]),
            });
            let result = build(options).expect("scoped overrides should build");
            assert_eq!(result.protocol.tokens, ["brand", "green"], "{selector}");

            let mut options = default_options(app.path());
            options.theme = Some(TokenFile {
                themes: HashMap::from([(
                    "light".to_string(),
                    HashMap::from([("green".to_string(), "green".to_string())]),
                )]),
            });
            let error = build(options).expect_err("uncovered child still requires --brand");
            assert!(error.chain_message().contains("missing-theme-token"));
        }
    }

    #[test]
    fn test_build_scoped_inline_overrides_preserve_theme_defaults() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<style>.green { --brand: var(--green); }</style><plain-control></plain-control><div class=\"green\"><plain-control></plain-control></div>",
            ),
            ("plain-control.html", "<button>Primary</button>"),
            ("plain-control.css", "button { color: var(--brand); }"),
        ]);
        let result = build(default_options(app.path())).expect("build");
        assert_eq!(result.protocol.tokens, ["brand", "green"]);
    }

    #[test]
    fn test_build_does_not_use_sibling_component_definitions_for_theme_validation() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<component-a></component-a><component-b></component-b>",
            ),
            ("component-a.html", "<div>A</div>"),
            ("component-a.css", ":host { --brand-color: red; }"),
            ("component-b.html", "<div>B</div>"),
            ("component-b.css", ":host { color: var(--brand-color); }"),
        ]);
        let mut options = default_options(app.path());
        options.theme = Some(TokenFile {
            themes: HashMap::from([("light".to_string(), HashMap::new())]),
        });

        let Err(err) = build(options) else {
            panic!("sibling custom property must not satisfy component-b");
        };
        let message = err.chain_message();
        assert!(message.contains("missing theme token"), "msg: {message}");
        assert!(message.contains("missing-theme-token"), "msg: {message}");
        assert!(message.contains("--brand-color"), "msg: {message}");
    }

    #[test]
    fn test_build_rejects_missing_theme_token_after_local_definition_filter() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            (
                "my-card.css",
                ":host { --token-a: red; --foo-bar: var(--token-a, var(--token-b, var(--token-c))); }",
            ),
        ]);
        let mut options = default_options(app.path());
        options.theme = Some(TokenFile {
            themes: HashMap::from([(
                "light".to_string(),
                HashMap::from([("token-b".to_string(), "green".to_string())]),
            )]),
        });

        let Err(err) = build(options) else {
            panic!("missing --token-c in the theme must fail the build");
        };
        let message = err.chain_message();
        assert!(message.contains("missing-theme-token"), "msg: {message}");
        assert!(message.contains("--token-c"), "msg: {message}");
        // The error demands the missing `--token-c`, never the locally-defined
        // `--token-a` (which only appears in the source snippet as context).
        assert!(!message.contains("add --token-a"), "msg: {message}");
    }

    mod package_discovery {
        use super::*;

        type TestResult = Result<(), Box<dyn std::error::Error>>;

        fn write(root: &Path, name: &str, content: &str) -> TestResult {
            let path = root.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, content)?;
            Ok(())
        }

        fn package_fixture(package: &Path, catalog: Option<&str>) -> TestResult {
            let mut metadata = serde_json::json!({
                "name": "@fixture/catalog", "customElements": "custom-elements.json"
            });
            if let Some(catalog) = catalog {
                metadata["webui"] = serde_json::json!({"components": [catalog]});
            }
            write(package, "package.json", &metadata.to_string())?;
            let catalog = package.join(catalog.unwrap_or("components"));
            write(&catalog, "fixture-card.html", "<p>Package component</p>")?;
            write(&catalog, "fixture-card.css", "p { color: blue; }")?;
            write(
                &catalog,
                "fixture-card.v2.html",
                "<span>Dotted component</span>",
            )?;
            write(
                package,
                "custom-elements.json",
                r#"{"modules":[{"path":"dist/manifest-card.js","declarations":[{"name":"ManifestCard","tagName":"manifest-card"}]}]}"#,
            )?;
            write(package, "dist/manifest-card.js", "export {};")?;
            write(
                package,
                "dist/manifest-card.template-webui.html",
                r#"<f-template name="manifest-card"><template><p>Manifest component</p></template></f-template>"#,
            )?;
            for report in [
                "test_results/coverage/lcov-report/core/initial-state.ts.html",
                "test_results/coverage/lcov-report/initial-state.ts.html",
            ] {
                write(
                    package,
                    report,
                    "<!doctype html><html><body>Generated coverage report</body></html>",
                )?;
            }
            Ok(())
        }

        fn assert_build(root: &Path, plugin: Option<Plugin>) -> TestResult {
            let manifest = matches!(plugin, Some(Plugin::FastV2 | Plugin::FastV3));
            let app = root.join("app/src");
            write(&app, "app-local.html", "<span>App component</span>")?;
            write(
                &app,
                "index.html",
                "<app-local></app-local><fixture-card></fixture-card><fixture-card.v2></fixture-card.v2><manifest-card></manifest-card>",
            )?;
            let options = BuildOptions {
                app_dir: app,
                components: vec!["@fixture/catalog".to_string()],
                plugin,
                css: CssStrategy::Style,
                ..BuildOptions::default()
            };
            for _ in 0..2 {
                let result = build(options.clone())?;
                assert_eq!(result.stats.component_count, if manifest { 4 } else { 3 });
                assert!(!result.protocol.fragments.contains_key("initial-state.ts"));
                let mut writer = StringWriter { buf: String::new() };
                WebUIHandler::new().render(
                    &Protocol::new(result.protocol),
                    &serde_json::json!({}),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )?;
                for text in ["App component", "Package component", "Dotted component"] {
                    assert!(writer.buf.contains(text), "Missing rendered {text}");
                }
                assert!(writer.buf.contains("color: blue"));
                assert!(!writer.buf.contains("Generated coverage report"));
                assert_eq!(writer.buf.contains("Manifest component"), manifest);
            }
            Ok(())
        }

        #[test]
        fn package_build_excludes_reports_for_default_and_explicit_catalogs() -> TestResult {
            for (plugin, catalog) in [
                (None, None),
                (Some(Plugin::WebUI), Some("./src/components")),
                (Some(Plugin::FastV2), None),
                (Some(Plugin::FastV3), Some("./src/components")),
            ] {
                let root = tempfile::tempdir()?;
                package_fixture(&root.path().join("node_modules/@fixture/catalog"), catalog)?;
                assert_build(root.path(), plugin)?;
            }
            Ok(())
        }

        #[cfg(unix)]
        #[test]
        fn symlinked_workspace_package_build_excludes_generated_reports() -> TestResult {
            let root = tempfile::tempdir()?;
            let package = root.path().join("packages/catalog");
            package_fixture(&package, Some("./src/components"))?;
            fs::create_dir_all(root.path().join("node_modules/@fixture"))?;
            std::os::unix::fs::symlink(
                &package,
                root.path().join("node_modules/@fixture/catalog"),
            )?;
            assert_build(root.path(), Some(Plugin::FastV3))
        }

        #[test]
        fn distinct_files_and_overlapping_roots_preserve_duplicate_errors() -> TestResult {
            for (roots, second_file) in [
                (["./a", "./b"], Some("b/fixture-card.html")),
                (["./a", "./a"], None),
                (["./", "./a"], None),
                (["./a", "./"], None),
            ] {
                let root = tempfile::tempdir()?;
                let package = root.path().join("node_modules/@fixture/catalog");
                write(
                    &package,
                    "package.json",
                    &serde_json::json!({"webui":{"components":roots}}).to_string(),
                )?;
                write(&package, "a/fixture-card.html", "<p>First</p>")?;
                if let Some(path) = second_file {
                    write(&package, path, "<p>Second</p>")?;
                }
                let app = root.path().join("app");
                write(&app, "index.html", "<fixture-card></fixture-card>")?;
                let error = build(BuildOptions {
                    app_dir: app,
                    components: vec!["@fixture/catalog".to_string()],
                    ..BuildOptions::default()
                })
                .expect_err("Duplicate component names must remain errors");
                let message = error.chain_message();
                assert!(message.contains("fixture-card"), "{message}");
                assert!(message.contains("already registered"), "{message}");
            }
            Ok(())
        }
    }

    #[test]
    fn test_build_to_disk_returns_accurate_stats() {
        let app = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card><p>{{name}}</p>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let out = TempDir::new().unwrap();

        let stats = build_to_disk(default_options(app.path()), out.path()).unwrap();

        assert!(stats.fragment_count > 0);
        assert_eq!(stats.css_file_count, 1);
        assert!(stats.component_count > 0);
        assert!(stats.protocol_size_bytes > 0);
        assert!(!stats.duration.is_zero());
    }

    #[test]
    fn test_build_css_strategy_override_filenames_and_emitted_names() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<nav-link></nav-link><nav-link-badge></nav-link-badge><my-card></my-card><app-module></app-module>",
            ),
            ("nav-link.html", "<a>Link</a>"),
            ("nav-link.css", "a { color: blue; }"),
            ("nav-link-badge.html", "<span>B</span>"),
            ("nav-link-badge.link.css", "span { color: teal; }"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.style.css", ".card { color: red; }"),
            ("my-card.tokens.css", ":root { --token: 1; }"),
            ("app-module.html", "<p>M</p>"),
            ("app-module.module.css", "p { color: purple; }"),
        ]);

        // Default Style: nav-link inherits Style, nav-link-badge overrides to Link (emits
        // nav-link-badge.css, NOT nav-link-badge.link.css), my-card matches default Style
        // (no per-component override stored), app-module overrides to Module.
        let mut options = default_options(app.path());
        options.css = CssStrategy::Style;
        options.css_file_name_template = "[name]-[hash].[ext]".to_string();
        let result = build(options).unwrap();

        assert_eq!(
            result.protocol.component_css_strategy("nav-link"),
            webui_protocol::CssStrategy::Style
        );
        assert_eq!(result.protocol.components["nav-link"].css_strategy, None);
        assert_eq!(
            result.protocol.component_css_strategy("nav-link-badge"),
            webui_protocol::CssStrategy::Link
        );
        assert_eq!(result.css_files.len(), 1);
        let emitted_name = &result.css_files[0].0;
        assert!(
            emitted_name.starts_with("nav-link-badge-")
                && !emitted_name.contains(".link")
                && emitted_name.ends_with(".css"),
            "emitted stylesheet should use component tag name, not `.link`: {emitted_name}"
        );
        assert_eq!(
            result.protocol.components["nav-link-badge"].css_href,
            *emitted_name
        );
        assert_eq!(
            result.protocol.component_css_strategy("my-card"),
            webui_protocol::CssStrategy::Style
        );
        assert_eq!(result.protocol.components["my-card"].css_strategy, None);
        assert_eq!(
            result.protocol.component_css_strategy("app-module"),
            webui_protocol::CssStrategy::Module
        );
    }

    #[test]
    fn test_build_rejects_conflicting_component_stylesheet_filenames() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.css", ".a { color: red; }"),
            ("my-card.link.css", ".b { color: blue; }"),
        ]);

        let err = build(default_options(app.path()))
            .expect_err("conflicting component stylesheets must fail build");
        let message = err.chain_message();
        assert!(
            message.contains("my-card")
                && message.contains("my-card.css")
                && message.contains("my-card.link.css"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn test_build_defers_css_filename_template_validation_until_link_is_used() {
        // Non-Link default without any `.link.css` override does not fail on unused filename template.
        let style_only = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let mut opts = default_options(style_only.path());
        opts.css = CssStrategy::Style;
        opts.css_file_name_template = "[name]-[bogus].[ext]".to_string();
        build(opts).expect("unused Link filename template should be ignored under --css style");

        // Adding a `.link.css` override activates Link filename template validation as InvalidBuildOptions.
        let with_link_override = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.link.css", ".card { color: blue; }"),
        ]);
        let mut override_opts = default_options(with_link_override.path());
        override_opts.css = CssStrategy::Style;
        override_opts.css_file_name_template = "[name]-[bogus].[ext]".to_string();
        let err = build(override_opts).expect_err(
            "invalid Link filename template must fail when a .link.css override exists",
        );
        assert!(
            matches!(err, WebUIError::InvalidBuildOptions(_)),
            "expected InvalidBuildOptions, got {err:?}"
        );
    }

    #[test]
    fn test_build_css_bundle_separates_mixed_per_component_strategies() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<link-a></link-a><link-b></link-b><style-a></style-a><style-b></style-b><mod-a></mod-a>",
            ),
            ("link-a.html", "<template><p>A</p></template>"),
            ("link-a.css", ".la { color: red; }"),
            ("link-b.html", "<template><p>B</p></template>"),
            ("link-b.css", ".lb { color: orange; }"),
            ("style-a.html", "<template><p>C</p></template>"),
            ("style-a.style.css", ".sa { color: green; }"),
            ("style-b.html", "<template><p>D</p></template>"),
            ("style-b.style.css", ".sb { color: blue; }"),
            ("mod-a.html", "<template><p>E</p></template>"),
            ("mod-a.module.css", ".ma { color: purple; }"),
        ]);
        let mut opts = default_options(app.path());
        opts.css = CssStrategy::Link;
        opts.css_bundle = true;
        opts.plugin = Some(Plugin::WebUI);

        let result = build(opts).expect("mixed css_bundle build should succeed");
        let protocol = &result.protocol;

        let mut link_chunks = 0_usize;
        let mut style_chunks = 0_usize;
        let mut module_chunks = 0_usize;
        for chunk in &protocol.style_chunks {
            match protocol.style_chunk_css_strategy(chunk) {
                webui_protocol::CssStrategy::Link => {
                    link_chunks += 1;
                    assert!(!chunk.css_href.is_empty());
                    assert!(chunk.css.is_empty());
                    assert_eq!(chunk.component_tags, vec!["link-a", "link-b"]);
                }
                webui_protocol::CssStrategy::Style => {
                    style_chunks += 1;
                    assert!(!chunk.css.is_empty());
                    assert!(chunk.css_href.is_empty());
                    assert_eq!(chunk.component_tags, vec!["style-a", "style-b"]);
                }
                webui_protocol::CssStrategy::Module => {
                    module_chunks += 1;
                    assert!(!chunk.css.is_empty());
                    assert!(chunk.css_href.is_empty());
                    assert_eq!(
                        chunk.component_tags,
                        vec!["mod-a"],
                        "module-strategy overrides must remain isolated in single-component chunks"
                    );
                }
            }
        }
        assert_eq!(link_chunks, 1, "expected one merged Link chunk");
        assert_eq!(style_chunks, 1, "expected one merged Style chunk");
        assert_eq!(module_chunks, 1, "expected one isolated Module chunk");
        assert_eq!(
            protocol.component_css_strategy("mod-a"),
            webui_protocol::CssStrategy::Module
        );
        assert!(
            !protocol.components["mod-a"].css.is_empty(),
            "module override should stay as an unbundled component stylesheet"
        );
    }

    #[test]
    fn test_mixed_css_strategies_ssr_streaming_and_js_ssr_parity() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<!doctype html><html><head></head><body>\
                 <nav-link></nav-link>\
                 <boundary name=\"details\"><detail-card></detail-card></boundary>\
                 <mod-chip></mod-chip>\
                 </body></html>",
            ),
            ("nav-link.html", "<nav>Nav</nav>"),
            ("nav-link.css", "nav { color: navy; }"),
            ("detail-card.html", "<section>Detail</section>"),
            ("detail-card.style.css", "section { color: crimson; }"),
            ("mod-chip.html", "<span>Chip</span>"),
            ("mod-chip.module.css", "span { color: purple; }"),
        ]);
        let mut opts = default_options(app.path());
        opts.css = CssStrategy::Link;
        opts.plugin = Some(Plugin::WebUI);

        let result = build(opts).expect("mixed strategy build should succeed");
        assert_eq!(
            result.required_capabilities.style_strategies,
            vec![
                RequiredStyleCapability::Link,
                RequiredStyleCapability::Style,
                RequiredStyleCapability::Module,
            ]
        );
        assert!(result.required_capabilities.streaming);
        assert!(result.required_capabilities.streaming_styles);

        // Buffered SSR emits <link> for nav-link and inline <style> for detail-card & mod-chip.
        let protocol = Protocol::new(result.protocol.clone());
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &protocol,
                &serde_json::json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .expect("buffered render");
        let html = writer.buf;
        assert!(
            html.contains(&result.protocol.components["nav-link"].css_href),
            "buffered SSR should emit <link> href for nav-link: {html}"
        );
        assert!(
            html.contains("section { color: crimson; }"),
            "buffered SSR should emit inline <style> for detail-card.style.css: {html}"
        );
        assert!(
            html.contains("span { color: purple; }"),
            "buffered SSR should emit inline <style> for mod-chip.module.css: {html}"
        );
        assert!(
            html.contains(r#""kind":"style""#) && html.contains(r#""kind":"module""#),
            "style catalog should record per-resource kind for overrides: {html}"
        );

        // AOT JS SSR codegen also embeds mixed per-component CSS delivery without failing.
        let js_ssr = emit_js_ssr(
            &result.protocol,
            &JsSsrOptions {
                default_entry: "index.html".to_string(),
                plugin: JsSsrPlugin::WebUI,
            },
        )
        .expect("AOT JS SSR emission should succeed for mixed strategies");
        assert!(js_ssr.contains(&result.protocol.components["nav-link"].css_href));
        assert!(js_ssr.contains("section { color: crimson; }"));
        assert!(js_ssr.contains("span { color: purple; }"));
    }

    #[test]
    fn mixed_strategy_lazy_packs_preserve_link_preloads_and_override_kinds() {
        // 1. `.link.css` override inside `<if lazy>` under `--css style` must emit a
        //    preload entry in the lazy pack's `Meta.lc` and mark Link capability.
        let style_app = create_app_dir(&[
            (
                "index.html",
                r#"<!doctype html><html><head><title>Lazy Link</title></head><body><lazy-host></lazy-host></body></html>"#,
            ),
            (
                "lazy-host/lazy-host.html",
                r#"<template shadowrootmode="open"><if condition="open" lazy><lazy-linked></lazy-linked></if></template>"#,
            ),
            ("lazy-host/lazy-host.css", ".host { display: block; }"),
            (
                "lazy-linked/lazy-linked.html",
                r#"<template shadowrootmode="open"><p class="ll">Linked Lazy</p></template>"#,
            ),
            ("lazy-linked/lazy-linked.link.css", ".ll { color: teal; }"),
        ]);
        let mut style_opts = default_options(style_app.path());
        style_opts.plugin = Some(Plugin::WebUI);
        style_opts.css = CssStrategy::Style;
        let style_result = build(style_opts).expect("build lazy .link.css under --css style");

        assert!(
            style_result
                .css_files
                .iter()
                .any(|(name, _)| name.contains("lazy-linked") && name.ends_with(".css")),
            "expected emitted CSS file for lazy-linked.link.css"
        );
        assert!(
            style_result
                .required_capabilities
                .style_strategies
                .contains(&RequiredStyleCapability::Link),
            "lazy .link.css inside Shadow host must require Shadow Link capability: {:?}",
            style_result.required_capabilities.style_strategies
        );
        let href = &style_result.protocol.components["lazy-linked"].css_href;
        assert!(!href.is_empty(), "lazy-linked must have css_href");
        let owner_template = style_result.component_template_json("lazy-host").unwrap();
        let all_style_packs: String = style_result
            .lazy_pack_files
            .iter()
            .map(|p| p.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            owner_template.contains(r#""lc""#) && owner_template.contains(href),
            "lazy owner metadata must embed Meta.lc preload for {href}, template: {owner_template}"
        );
        assert!(
            all_style_packs.contains(href),
            "lazy pack must include link resource {href}, packs: {all_style_packs}"
        );

        // 2. `.style.css` and `.module.css` overrides inside `<if lazy>` under `--css link`.
        let link_app = create_app_dir(&[
            (
                "index.html",
                r#"<!doctype html><html><head><title>Lazy Overrides</title></head><body><lazy-host></lazy-host></body></html>"#,
            ),
            (
                "lazy-host/lazy-host.html",
                r#"<template shadowrootmode="open"><if condition="open" lazy><lazy-styled></lazy-styled><lazy-mod></lazy-mod></if></template>"#,
            ),
            ("lazy-host/lazy-host.css", ".host { display: block; }"),
            (
                "lazy-styled/lazy-styled.html",
                r#"<template shadowrootmode="open"><p class="ls">Styled</p></template>"#,
            ),
            (
                "lazy-styled/lazy-styled.style.css",
                ".ls { color: crimson; }",
            ),
            (
                "lazy-mod/lazy-mod.html",
                r#"<template shadowrootmode="open"><p class="lm">Mod</p></template>"#,
            ),
            ("lazy-mod/lazy-mod.module.css", ".lm { color: purple; }"),
        ]);
        let mut link_opts = default_options(link_app.path());
        link_opts.plugin = Some(Plugin::WebUI);
        link_opts.css = CssStrategy::Link;
        let link_result =
            build(link_opts).expect("build lazy .style.css/.module.css under --css link");

        assert!(
            link_result
                .required_capabilities
                .style_strategies
                .contains(&RequiredStyleCapability::Style)
                && link_result
                    .required_capabilities
                    .style_strategies
                    .contains(&RequiredStyleCapability::Module)
                && link_result
                    .required_capabilities
                    .style_strategies
                    .contains(&RequiredStyleCapability::Link),
            "expected Link + Style + Module capabilities, got {:?}",
            link_result.required_capabilities.style_strategies
        );
        let all_packs_js: String = link_result
            .lazy_pack_files
            .iter()
            .map(|p| p.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all_packs_js.contains(".ls { color: crimson; }")
                || all_packs_js.contains(".ls{color:crimson}"),
            "lazy pack must carry .style.css override CSS: {all_packs_js}"
        );
        assert!(
            all_packs_js.contains(".lm { color: purple; }")
                || all_packs_js.contains(".lm{color:purple}"),
            "lazy pack must carry .module.css override CSS: {all_packs_js}"
        );
        assert!(
            all_packs_js.contains(r#""kind":"style""#)
                && all_packs_js.contains(r#""kind":"module""#),
            "lazy pack style catalog must record per-resource override kinds: {all_packs_js}"
        );
    }

    #[test]
    fn mixed_strategy_standalone_component_assets_preserve_capabilities_and_preloads() {
        // 1. Standalone `.webui.js` component asset with `.link.css` under `--css style`
        //    (not referenced from entry HTML, so `retain_entry_protocol` prunes its ComponentData).
        let style_app = create_app_dir(&[
            (
                "index.html",
                r#"<!doctype html><html><head><title>Entry</title></head><body><entry-box></entry-box></body></html>"#,
            ),
            (
                "entry-box/entry-box.html",
                r#"<template shadowrootmode="open"><p>Entry</p></template>"#,
            ),
            ("entry-box/entry-box.css", "p { margin: 0; }"),
            (
                "remote-card/remote-card.html",
                r#"<template shadowrootmode="open"><article>Remote</article></template>"#,
            ),
            (
                "remote-card/remote-card.link.css",
                "article { color: navy; }",
            ),
        ]);
        let mut style_opts = default_options(style_app.path());
        style_opts.plugin = Some(Plugin::WebUI);
        style_opts.css = CssStrategy::Style;
        style_opts.component_asset_roots = vec!["remote-card".to_string()];

        let style_result = build(style_opts).expect("build standalone .link.css asset");
        assert!(
            !style_result
                .protocol
                .component_asset_style_preloads
                .is_empty(),
            "expected component_asset_style_preloads for remote-card.link.css"
        );
        assert!(
            style_result
                .protocol
                .uses_css_strategy(webui_protocol::CssStrategy::Link),
            "uses_css_strategy(Link) must be true for component_asset_style_preloads under --css style"
        );
        assert!(
            style_result
                .required_capabilities
                .style_strategies
                .contains(&RequiredStyleCapability::Link)
                && style_result
                    .required_capabilities
                    .style_strategies
                    .contains(&RequiredStyleCapability::Style),
            "required_capabilities must retain Link + Style even after entry protocol pruning: {:?}",
            style_result.required_capabilities.style_strategies
        );

        let rt_proto = Protocol::new(style_result.protocol.clone());
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let mut writer = StringWriter { buf: String::new() };
        handler
            .render(
                &rt_proto,
                &serde_json::json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .expect("render entry with component asset preload");
        assert!(
            writer.buf.contains(r#""remote-card":["remote-card.css"]"#),
            "Protocol::new() must emit component asset style manifest for Shadow .link.css override: {}",
            writer.buf
        );
        let remote_js = &style_result.component_asset_files[1].content;
        assert!(
            remote_js.contains(r#""remote-card":{"kind":"link","href":"remote-card.css""#),
            "emitted .webui.js must declare link resource for remote-card: {remote_js}"
        );

        // 2. Standalone `.webui.js` component assets with `.style.css` and `.module.css`
        //    under `--css link`: required_capabilities must include Style + Module even after
        //    entry protocol pruning, and emitted `.webui.js` must carry the override kinds.
        let link_app = create_app_dir(&[
            (
                "index.html",
                r#"<!doctype html><html><head><title>Entry</title></head><body><entry-box></entry-box></body></html>"#,
            ),
            (
                "entry-box/entry-box.html",
                r#"<template shadowrootmode="open"><p>Entry</p></template>"#,
            ),
            ("entry-box/entry-box.css", "p { margin: 0; }"),
            (
                "remote-style/remote-style.html",
                r#"<template shadowrootmode="open"><div>S</div></template>"#,
            ),
            (
                "remote-style/remote-style.style.css",
                "div { color: crimson; }",
            ),
            (
                "remote-mod/remote-mod.html",
                r#"<template shadowrootmode="open"><span>M</span></template>"#,
            ),
            (
                "remote-mod/remote-mod.module.css",
                "span { color: purple; }",
            ),
        ]);
        let mut link_opts = default_options(link_app.path());
        link_opts.plugin = Some(Plugin::WebUI);
        link_opts.css = CssStrategy::Link;
        link_opts.component_asset_roots =
            vec!["remote-style".to_string(), "remote-mod".to_string()];

        let link_result = build(link_opts).expect("build standalone .style.css/.module.css assets");
        assert!(
            link_result
                .required_capabilities
                .style_strategies
                .contains(&RequiredStyleCapability::Style)
                && link_result
                    .required_capabilities
                    .style_strategies
                    .contains(&RequiredStyleCapability::Module)
                && link_result
                    .required_capabilities
                    .style_strategies
                    .contains(&RequiredStyleCapability::Link),
            "required_capabilities must capture pruned asset .style.css/.module.css overrides: {:?}",
            link_result.required_capabilities.style_strategies
        );
        let all_assets: String = link_result
            .component_asset_files
            .iter()
            .map(|f| f.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all_assets.contains(r#""remote-style":{"kind":"style""#)
                && all_assets.contains(r#""remote-mod":{"kind":"module""#),
            "emitted .webui.js assets must record per-resource override kinds: {all_assets}"
        );
    }
}
