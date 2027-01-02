// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{
    build_protocol_inner, chunk_groups, component_assets, invalid_asset_base_option, lazy_defeats,
    lazy_report, lazy_scripts, module_preload, projection, runtime_features, source_projection,
    validate_asset_base, BuildOptions, BuildResult, BuildStats, ChunkGroup, ComponentAssetFile,
    CssManifest, GeneratedModule, LazyPackFile, Plugin, ProjectionManifestSource, RawBuildOutput,
    RequiredCapabilities, WebUIError,
};

/// A compiled application retained while its generated modules are bundled.
///
/// Preparation owns the template/CSS snapshot; finishing consumes it without
/// rediscovery or recompilation. No protocol bytes are published before finishing.
#[must_use]
pub struct PreparedBuild {
    options: BuildOptions,
    raw: RawBuildOutput,
    lazy_pack_files: Vec<LazyPackFile>,
    lazy_scripts_module: Option<GeneratedModule>,
    chunk_groups: Vec<ChunkGroup>,
    js_client_output: Option<crate::JsClientOutput>,
    runtime_features: u32,
    duration: Duration,
}

/// Compile once and expose projection-independent inputs for the client bundler.
///
/// Write the generated module and component assets, bundle the client, then
/// call [`PreparedBuild::finish`], optionally with managed-bundle proof.
///
/// Local `.define('tag')` registrations are pre-scanned before template
/// compilation so pure Light-DOM scriptless leaves inline in a single pass,
/// while late projection manifests claiming an inlined tag deterministically
/// dematerialize that tag during `finish()`.
pub fn prepare_build(options: BuildOptions) -> Result<PreparedBuild, WebUIError> {
    prepare_build_inner(options, true, true)
}

/// Internal entry used by one-shot [`crate::build`] where every projection
/// manifest is supplied up front (unless a [`ProjectionManifestSource::Pending`]
/// barrier is present).
pub(crate) fn prepare_build_for_build(options: BuildOptions) -> Result<PreparedBuild, WebUIError> {
    let has_pending = options
        .projection_manifests
        .iter()
        .any(|source| matches!(source, ProjectionManifestSource::Pending(_)));
    let has_manifests = !options.projection_manifests.is_empty();
    prepare_build_inner(options, has_pending, has_manifests)
}

struct PreparedArtifacts {
    lazy_pack_files: Vec<LazyPackFile>,
    lazy_scripts_module: Option<GeneratedModule>,
    chunk_groups: Vec<ChunkGroup>,
}

fn derive_prepared_artifacts(
    options: &BuildOptions,
    raw: &mut RawBuildOutput,
) -> Result<PreparedArtifacts, WebUIError> {
    let mut lazy_pack_files =
        webui_handler::lazy_packs::emit(&raw.protocol, &mut raw.template_jsons)?;
    let (startup, lazy_only_owners) = if lazy_pack_files.is_empty() {
        (HashSet::new(), std::collections::BTreeSet::new())
    } else {
        let startup = webui_handler::lazy_packs::startup_components(&raw.protocol, &options.entry);
        let non_lazy = lazy_defeats::non_lazy_template_components(&raw.protocol, &options.entry);
        let asset_roots: HashSet<&str> = options
            .component_asset_roots
            .iter()
            .map(String::as_str)
            .collect();
        let owners: std::collections::BTreeSet<String> = lazy_pack_files
            .iter()
            .filter(|pack| !pack.is_shared_chunk())
            .map(|pack| pack.owner.as_str())
            .filter(|owner| !non_lazy.contains(owner) && !asset_roots.contains(owner))
            .map(str::to_owned)
            .collect();
        (startup, owners)
    };
    let owner_refs: std::collections::BTreeSet<&str> =
        lazy_only_owners.iter().map(String::as_str).collect();
    let modules_dir = options.modules_out.as_deref().unwrap_or(&options.app_dir);
    let lazy_scripts_module = lazy_scripts::resolve(
        &mut lazy_pack_files,
        &lazy_scripts::ScriptSources {
            scripts: &raw.component_scripts,
            mappings: &options.component_modules,
            modules_dir,
            startup: &startup,
            lazy_only_owners: &owner_refs,
        },
        &mut raw.warnings,
    )?;
    lazy_defeats::detect_source_defeats(
        &lazy_defeats::SourceDefeatInput {
            protocol: &raw.protocol,
            entry: &options.entry,
            app_dir: &options.app_dir,
            modules_dir,
            packs: &lazy_pack_files,
            component_scripts: &raw.component_scripts,
            component_modules: &options.component_modules,
            module_entry_srcs: &raw.all_module_entry_srcs,
        },
        &mut raw.warnings,
    );
    let chunk_groups = chunk_groups::derive_chunk_groups(&chunk_groups::ChunkGroupInput {
        protocol: &raw.protocol,
        entry: &options.entry,
        modules_dir,
        packs: &lazy_pack_files,
        component_scripts: &raw.component_scripts,
        component_modules: &options.component_modules,
    });
    Ok(PreparedArtifacts {
        lazy_pack_files,
        lazy_scripts_module,
        chunk_groups,
    })
}

fn prepare_build_inner(
    options: BuildOptions,
    allow_late_manifests: bool,
    emit_client_now: bool,
) -> Result<PreparedBuild, WebUIError> {
    let started = Instant::now();
    if let Some(base) = options.asset_base.as_deref() {
        validate_asset_base(base).map_err(invalid_asset_base_option)?;
    }
    lazy_scripts::validate_mappings(&options.component_modules)?;
    let mut raw = build_protocol_inner(&options, allow_late_manifests)?;
    // Pack payloads and generated imports do not depend on state projection.
    let PreparedArtifacts {
        lazy_pack_files,
        lazy_scripts_module,
        chunk_groups,
    } = derive_prepared_artifacts(&options, &mut raw)?;
    let js_client_output = if emit_client_now {
        emit_default_js_client(&options, &raw, &lazy_pack_files)?
    } else {
        None
    };
    let runtime_features = raw.runtime_features;
    Ok(PreparedBuild {
        options,
        raw,
        lazy_pack_files,
        lazy_scripts_module,
        chunk_groups,
        js_client_output,
        runtime_features,
        duration: started.elapsed(),
    })
}

fn adjust_specifier_for_aot_subdir(specifier: &str) -> String {
    if let Some(rest) = specifier.strip_prefix("./") {
        format!("../{rest}")
    } else if specifier.starts_with("../") {
        format!("../{specifier}")
    } else {
        specifier.to_owned()
    }
}

fn emit_default_js_client(
    options: &BuildOptions,
    raw: &RawBuildOutput,
    lazy_pack_files: &[LazyPackFile],
) -> Result<Option<crate::JsClientOutput>, WebUIError> {
    if options.plugin != Some(Plugin::WebUI) {
        return Ok(None);
    }
    let runtime_specifier = options
        .js_client_runtime_specifier
        .clone()
        .unwrap_or_else(|| crate::DEFAULT_CLIENT_RUNTIME_SPECIFIER.to_string());
    let mut lazy_scripts: std::collections::BTreeMap<String, Vec<(String, String)>> =
        std::collections::BTreeMap::new();
    if options.modules_out.is_some() {
        for pack in lazy_pack_files {
            if pack.is_shared_chunk() || pack.scripts.is_empty() {
                continue;
            }
            let mut entries: Vec<(String, String)> = pack
                .scripts
                .iter()
                .map(|s| (s.tag.clone(), adjust_specifier_for_aot_subdir(&s.specifier)))
                .collect();
            entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            entries.dedup_by(|a, b| a.0 == b.0);
            lazy_scripts.insert(pack.region.clone(), entries);
        }
    }
    let client_options = crate::JsClientOptions {
        entry: options.entry.clone(),
        runtime_specifier,
        lazy_scripts,
        minify: options.minify,
    };
    let output = if let Some(asset_proto) = raw.unpruned_asset_protocol.as_ref() {
        // Merge asset-only roots (and their transitive deps/styles) onto a clone
        // of the entry protocol so emitted `aot/components/<tag>.client.mjs`
        // modules carry the main build's client identity prefix, lazy
        // `client_fragments`, and `asset_base` while `protocol.bin` remains
        // pruned to the SSR entry closure.
        let mut merged = raw.protocol.clone();
        if merged.build_id.is_empty() {
            merged.build_id = raw.protocol.client_build_id()?;
        }
        for (tag, comp) in &asset_proto.components {
            merged
                .components
                .entry(tag.clone())
                .or_insert_with(|| comp.clone());
        }
        for (name, frags) in &asset_proto.fragments {
            merged
                .fragments
                .entry(name.clone())
                .or_insert_with(|| frags.clone());
        }
        for (name, closure) in &asset_proto.style_closures {
            merged
                .style_closures
                .entry(name.clone())
                .or_insert_with(|| {
                    let mut cloned = closure.clone();
                    // Asset-only closures were snapshotted before `retain_entry_protocol`
                    // renumbered `protocol.style_chunks` and before standalone-CSS pruning
                    // dropped asset-only chunk files. Clear stale chunk indices so AOT
                    // delivery resolves per-component stylesheets kept via
                    // `referenced_style_hrefs`.
                    cloned.style_chunks.clear();
                    cloned
                });
        }
        crate::emit_js_client(&merged, &raw.template_jsons, &client_options)
    } else if raw.protocol.build_id.is_empty() {
        let mut with_id = raw.protocol.clone();
        with_id.build_id = raw.protocol.client_build_id()?;
        crate::emit_js_client(&with_id, &raw.template_jsons, &client_options)
    } else {
        crate::emit_js_client(&raw.protocol, &raw.template_jsons, &client_options)
    }
    .map_err(|err| WebUIError::JsClientCodegen(Box::new(err)))?;
    Ok(Some(output))
}

impl PreparedBuild {
    /// Derived browser runtime feature bitmask (`__WEBUI_FEATURES__`) for
    /// dead-code elimination in client bundlers.
    #[must_use]
    pub fn runtime_features(&self) -> u32 {
        self.runtime_features
    }

    /// Exact opt-in browser runtime capabilities required by the compiled
    /// protocol.
    #[must_use]
    pub fn required_capabilities(&self) -> &RequiredCapabilities {
        &self.raw.required_capabilities
    }

    /// Structured manifest mapping logical CSS resources, bundled chunks, and
    /// per-root closures to their emitted content-hashed filenames.
    #[must_use]
    pub fn css_manifest(&self) -> &CssManifest {
        &self.raw.css_manifest
    }

    /// Whether dormant static hosts are instantiated outside `<route>`
    /// containers (used by managed MPA builds without a client-side router).
    #[doc(hidden)]
    #[must_use]
    pub fn has_non_route_static_hosts(&self) -> bool {
        crate::capabilities::has_non_route_static_hosts(
            &self.raw.protocol,
            &self.raw.template_jsons,
            self.options.keep_client_templates,
        )
    }

    /// Compile-time bundler defines (`__WEBUI_DEV__ = "false"` and
    /// `__WEBUI_FEATURES__`) derived from the compiled protocol.
    ///
    /// Always emits the production `__WEBUI_DEV__ = "false"` default, which takes
    /// precedence over `ClientBuildOptions.development` because bundlers only
    /// supply `__WEBUI_DEV__` when absent. Development callers should use
    /// [`Self::runtime_defines_with_mode`] or
    /// [`Self::runtime_defines_for_source_with_mode`].
    #[must_use]
    pub fn runtime_defines(&self) -> BTreeMap<String, String> {
        runtime_features::runtime_defines(self.runtime_features)
    }

    /// Compile-time bundler defines (`__WEBUI_DEV__` and `__WEBUI_FEATURES__`)
    /// derived from the compiled protocol with explicit development mode.
    #[must_use]
    pub fn runtime_defines_with_mode(&self, development: bool) -> BTreeMap<String, String> {
        runtime_features::runtime_defines_with_mode(self.runtime_features, development)
    }

    /// Production compile-time bundler defines (`__WEBUI_DEV__ = "false"` and
    /// `__WEBUI_FEATURES__`) narrowed by bounded static inspection of authored
    /// browser scripts under `source_dir`.
    ///
    /// Development callers should use
    /// [`Self::runtime_defines_for_source_with_mode`].
    #[must_use]
    pub fn runtime_defines_for_source(&self, source_dir: &Path) -> BTreeMap<String, String> {
        self.runtime_defines_for_source_with_mode(source_dir, false)
    }

    /// Derived browser runtime feature bitmask (`__WEBUI_FEATURES__`) narrowed
    /// by bounded static inspection of authored browser scripts under `source_dir`.
    #[must_use]
    pub fn runtime_features_for_source(&self, source_dir: &Path) -> u32 {
        runtime_features::refine_runtime_features_for_source(
            &self.raw.protocol,
            self.runtime_features,
            source_dir,
        )
    }

    /// Compile-time bundler defines narrowed by `source_dir` with explicit dev mode.
    #[must_use]
    pub fn runtime_defines_for_source_with_mode(
        &self,
        source_dir: &Path,
        development: bool,
    ) -> BTreeMap<String, String> {
        let features = self.runtime_features_for_source(source_dir);
        runtime_features::runtime_defines_with_mode(features, development)
    }

    /// Generated lazy behavior imports to write before bundling the client.
    #[must_use]
    pub fn lazy_scripts_module(&self) -> Option<&GeneratedModule> {
        self.lazy_scripts_module.as_ref()
    }

    /// Projection-independent component modules to write before client bundling.
    #[must_use]
    pub fn component_asset_files(&self) -> &[ComponentAssetFile] {
        &self.raw.component_asset_files
    }

    /// Pre-projection pack metadata for inspection before bundling.
    ///
    /// Publish final pack payloads from [`BuildResult::lazy_pack_files`]
    /// returned by [`Self::finish`], which updates pack hashes and nested `lp`
    /// references when projection adds `lm` module-chunk hints.
    #[must_use]
    pub fn lazy_pack_files(&self) -> &[LazyPackFile] {
        &self.lazy_pack_files
    }

    /// Projection-independent route and lazy-pack component chunk groups for
    /// external bundlers.
    #[must_use]
    pub fn chunk_groups(&self) -> &[ChunkGroup] {
        &self.chunk_groups
    }

    /// Split AOT JavaScript ESM client module graph generated for
    /// `Plugin::WebUI` builds.
    #[must_use]
    pub fn js_client_output(&self) -> Option<&crate::JsClientOutput> {
        self.js_client_output.as_ref()
    }

    /// Atomically publish bundler inputs to `modules_out` (or `app_dir`).
    ///
    /// Uses the same collision checks, dependency-first publication, and
    /// unchanged-file handling as [`crate::build_to_disk`].
    pub fn write_modules(&self) -> Result<(), WebUIError> {
        let modules_dir = self
            .options
            .modules_out
            .as_deref()
            .unwrap_or(&self.options.app_dir);
        crate::component_asset_output::publish_modules_with(
            modules_dir,
            &self.raw.component_asset_files,
            self.lazy_scripts_module.as_slice(),
            || Ok(()),
        )?;
        if let Some(client_out) = self.js_client_output.as_ref() {
            crate::write_js_client_files(modules_dir, client_out)?;
        }
        Ok(())
    }

    /// Finalize the retained compilation, overriding [`BuildOptions::protocol_shards`]
    /// for late shard configuration before serializing artifacts.
    pub fn finish_with_protocol_shards(
        mut self,
        projection_manifests: Vec<ProjectionManifestSource>,
        protocol_shards: Option<Option<crate::ProtocolShardOptions>>,
    ) -> Result<BuildResult, WebUIError> {
        if let Some(override_opts) = protocol_shards {
            self.options.protocol_shards = override_opts;
        }
        self.finish(projection_manifests)
    }

    /// Finalize the retained compilation, deriving WebUI state from source if
    /// no managed bundle proof was supplied.
    ///
    /// These sources are merged with any supplied in the preparation options.
    /// Validation retains the one-shot build's input/output hashes and coverage
    /// checks. Final identity and protocol serialization happen only afterward.
    pub fn finish(
        mut self,
        projection_manifests: Vec<ProjectionManifestSource>,
    ) -> Result<BuildResult, WebUIError> {
        let started = Instant::now();
        if !projection_manifests.is_empty() {
            self.raw.preloaded_projection = None;
        }
        self.options
            .projection_manifests
            .extend(projection_manifests);
        self.dematerialize_late_manifest_leaves_if_needed()?;
        let attr_properties =
            apply_projection(&mut self.raw, &self.options, &mut self.lazy_pack_files)?;
        let ds_changed = webui_parser::plugin::webui::finalize_descendant_state(
            &mut self.raw.protocol,
            &mut self.raw.template_jsons,
            &mut self.raw.component_templates,
        )
        .map_err(|source| WebUIError::Parse {
            context: "Failed to finalize descendant state metadata".to_string(),
            source,
        })?;
        let module_chunks: std::collections::HashMap<String, Vec<String>> = self
            .lazy_pack_files
            .iter()
            .filter(|pack| !pack.is_shared_chunk() && !pack.module_chunks.is_empty())
            .map(|pack| (pack.region.clone(), pack.module_chunks.clone()))
            .collect();
        if !module_chunks.is_empty() || (ds_changed && !self.lazy_pack_files.is_empty()) {
            let mut scripts_by_region: std::collections::HashMap<
                String,
                Vec<webui_handler::lazy_packs::LazyScript>,
            > = self
                .lazy_pack_files
                .drain(..)
                .filter(|pack| !pack.is_shared_chunk())
                .map(|pack| (pack.region, pack.scripts))
                .collect();
            self.lazy_pack_files = webui_handler::lazy_packs::emit_with_module_chunks(
                &self.raw.protocol,
                &mut self.raw.template_jsons,
                &module_chunks,
            )?;
            for pack in &mut self.lazy_pack_files {
                if let Some(scripts) = scripts_by_region.remove(&pack.region) {
                    pack.scripts = scripts;
                }
            }
        }
        finalize_hydration_reads(&mut self.raw);
        // Prune always-serialized `@attr` keys AFTER `finalize_hydration_reads`
        // so reactive read seeds retain the full authored `@attr` surface (e.g.
        // an `@attr` toggling an `<if>` branch keeps that branch's template-only
        // reads in initial state).
        crate::attr_dedup::prune_always_reflected_attr_keys(
            &mut self.raw.protocol,
            &attr_properties,
            &self.options.component_asset_roots,
        );
        inherit_fragment_state(&mut self.raw);
        self.raw.protocol.deduplicate_raw_fragments();
        self.raw.fragment_count = self
            .raw
            .protocol
            .fragments
            .values()
            .map(|fragments| fragments.fragments.len())
            .sum();
        self.raw.protocol.asset_base = self.options.asset_base.take().unwrap_or_default();
        self.raw.protocol.assign_build_id()?;
        let mut js_client_output = if let Some(prepared) = self.js_client_output.take() {
            Some(prepared)
        } else {
            emit_default_js_client(&self.options, &self.raw, &self.lazy_pack_files)?
        };
        let i18n_manifest = crate::I18nManifest::from_build(
            &self.raw.protocol.build_id,
            self.raw.server_messages,
            js_client_output.as_mut(),
        );
        let mut client_fragment_templates = std::collections::BTreeMap::new();
        if self.options.plugin == Some(Plugin::WebUI) {
            // Sync in-memory build artifacts (`component_templates` / `client_fragment_templates`)
            // with finalized post-projection metadata (e.g. `ds`, `lc`) for build-time inspection.
            for artifact in &mut self.raw.component_templates {
                if let Some(json) = self.raw.template_jsons.get(&artifact.tag_name) {
                    if !json.is_empty() {
                        artifact.template_json.clone_from(json);
                    }
                }
            }
            for id in self.raw.protocol.client_fragments.keys() {
                if let Some(json) = self.raw.template_jsons.remove(id) {
                    if !json.is_empty() {
                        client_fragment_templates.insert(id.clone(), json);
                    }
                }
            }
        }
        let protocol_bytes = self.raw.protocol.to_bytes()?;
        let protocol_shards = self
            .options
            .protocol_shards
            .as_ref()
            .map(|shard_opts| {
                crate::protocol_shards::partition_protocol(
                    &self.raw.protocol,
                    &self.options.entry,
                    protocol_bytes.len(),
                    shard_opts,
                )
            })
            .transpose()?;
        let metafile = if self.options.metafile
            && (self.raw.asset_metafile.is_some()
                || !self.lazy_pack_files.is_empty()
                || !self.chunk_groups.is_empty())
        {
            lazy_report::measure(&mut self.lazy_pack_files)?;
            Some(component_assets::render_metafile(
                self.raw.asset_metafile.as_ref(),
                &self.lazy_pack_files,
                &self.chunk_groups,
                self.runtime_features,
            )?)
        } else {
            None
        };
        let stats = BuildStats {
            duration: self.duration + started.elapsed(),
            fragment_count: self.raw.fragment_count,
            component_count: self.raw.component_count,
            css_file_count: self.raw.css_files.len(),
            protocol_size_bytes: protocol_bytes.len(),
            token_count: self.raw.token_count,
        };
        Ok(BuildResult {
            protocol: self.raw.protocol,
            protocol_bytes,
            i18n_manifest,
            css_files: self.raw.css_files,
            css_manifest: self.raw.css_manifest,
            component_asset_files: self.raw.component_asset_files,
            metafile,
            lazy_pack_files: self.lazy_pack_files,
            lazy_scripts_module: self.lazy_scripts_module,
            chunk_groups: self.chunk_groups,
            runtime_features: self.runtime_features,
            required_capabilities: self.raw.required_capabilities,
            js_client_output,
            component_templates: self.raw.component_templates,
            client_fragment_templates,
            warnings: self.raw.warnings,
            protocol_shards,
            stats,
        })
    }

    fn dematerialize_late_manifest_leaves_if_needed(&mut self) -> Result<(), WebUIError> {
        if self.options.plugin != Some(Plugin::WebUI) || self.raw.preloaded_projection.is_some() {
            return Ok(());
        }
        if self.options.projection_manifests.is_empty() {
            if !self.raw.inlined_fragment_tags.is_empty() {
                if let Some(reason) = self.raw.ownership_scan_error.as_deref() {
                    return Err(crate::unverified_inline_fragment_ownership_error(
                        &self.raw.inlined_fragment_tags,
                        reason,
                    ));
                }
            }
            return Ok(());
        }
        // Resolve all manifest sources (including `Pending` barriers) so both
        // explicit `<template w-inline>` fragments and auto-inlined leaves are
        // checked against final bundle class ownership.
        let preloaded = projection::load_and_merge_preloaded(&self.options.projection_manifests)?;
        let Some(loaded) = preloaded else {
            if !self.raw.inlined_fragment_tags.is_empty() {
                if let Some(reason) = self.raw.ownership_scan_error.as_deref() {
                    return Err(crate::unverified_inline_fragment_ownership_error(
                        &self.raw.inlined_fragment_tags,
                        reason,
                    ));
                }
            }
            return Ok(());
        };
        if let Some(frag_tag) = loaded
            .snapshot
            .components
            .keys()
            .find(|tag| self.raw.inlined_fragment_tags.contains(*tag))
        {
            return Err(WebUIError::Parse {
                context: format!("Failed to finalize {}", self.options.entry),
                source: webui_parser::Diagnostic::error(format!(
                    "`<template w-inline>` fragment <{frag_tag}> cannot have a client script"
                ))
                .code(webui_parser::codes::INLINE_FRAGMENT_WITH_SCRIPT)
                .component(frag_tag)
                .help(format!(
                    "remove the client class registration for <{frag_tag}> to keep it a zero-runtime hostless fragment, or drop `w-inline` to use a custom element host"
                ))
                .into(),
            });
        }
        let mut colliding_leaves: Vec<String> = loaded
            .snapshot
            .components
            .keys()
            .filter(|tag| self.raw.inlined_leaf_tags.contains(*tag))
            .cloned()
            .collect();
        if !colliding_leaves.is_empty() {
            colliding_leaves.sort_unstable();
            let prev_runtime_features = self.runtime_features;
            let prev_capabilities = self.raw.required_capabilities.clone();
            let late_owned: Vec<String> = loaded.snapshot.components.keys().cloned().collect();
            let retained = self.raw.retained_sources.take().ok_or_else(|| {
                WebUIError::InvalidBuildOptions(
                    "missing retained preparation sources for late-manifest leaf dematerialization"
                        .to_string(),
                )
            })?;
            // Keep `allow_late_manifests = true` so component-asset descendants
            // stay materialized and generated `.webui.js` inputs remain stable.
            self.raw = crate::build_protocol_from_retained_sources(
                &self.options,
                true,
                &late_owned,
                retained,
            )?;
            self.js_client_output = None;
            let widened = self.raw.runtime_features & !prev_runtime_features;
            if widened != 0 {
                return Err(WebUIError::InvalidBuildOptions(format!(
                    "late projection manifest dematerialized inlined Light DOM component(s) ({}) that require additional runtime feature bits (0x{widened:x}) absent from `prepared.runtime_defines()` (0x{prev_runtime_features:x}); declare those components in `component_modules`, pass the projection manifest before bundling, or set `keep_client_templates: true`",
                    colliding_leaves.join(", ")
                )));
            }
            if capabilities_widened(&prev_capabilities, &self.raw.required_capabilities) {
                return Err(WebUIError::InvalidBuildOptions(format!(
                    "late projection manifest dematerialized inlined Light DOM component(s) ({}) that require additional runtime capabilities ({:?}) absent from `prepared.required_capabilities()` ({prev_capabilities:?}); declare those components in `component_modules`, pass the projection manifest before bundling, or set `keep_client_templates: true`",
                    colliding_leaves.join(", "),
                    self.raw.required_capabilities,
                )));
            }
            self.raw.preloaded_projection = Some(loaded);
            let PreparedArtifacts {
                lazy_pack_files,
                lazy_scripts_module,
                chunk_groups,
            } = derive_prepared_artifacts(&self.options, &mut self.raw)?;
            let packs_changed = !self.lazy_pack_files.is_empty()
                && lazy_pack_files
                    .iter()
                    .map(|p| (&p.file_name, &p.content))
                    .ne(self
                        .lazy_pack_files
                        .iter()
                        .map(|p| (&p.file_name, &p.content)));
            if packs_changed {
                return Err(WebUIError::InvalidBuildOptions(format!(
                    "late projection manifest dematerialized inlined Light DOM component(s) ({}) inside a lazy region, changing already-prepared lazy pack files; declare those components in `component_modules`, pass the projection manifest before bundling, or set `keep_client_templates: true`",
                    colliding_leaves.join(", ")
                )));
            }
            self.lazy_pack_files = lazy_pack_files;
            self.lazy_scripts_module = lazy_scripts_module;
            self.chunk_groups = chunk_groups;
            self.runtime_features = self.raw.runtime_features;
        } else {
            let mut fresh = loaded;
            fresh.mark_freshly_validated();
            self.raw.preloaded_projection = Some(fresh);
        }
        Ok(())
    }
}

fn capabilities_widened(prev: &RequiredCapabilities, next: &RequiredCapabilities) -> bool {
    let RequiredCapabilities {
        styles: next_styles,
        style_strategies: next_style_strategies,
        static_hosts: next_static_hosts,
        streaming: next_streaming,
        streaming_spans: next_streaming_spans,
        streaming_styles: next_streaming_styles,
        streaming_static_hosts: next_streaming_static_hosts,
    } = next;
    let prev_styles: &[crate::RequiredStyleCapability] = if !prev.style_strategies.is_empty() {
        &prev.style_strategies
    } else {
        prev.styles.as_slice()
    };
    let next_required_styles: &[crate::RequiredStyleCapability] =
        if !next_style_strategies.is_empty() {
            next_style_strategies
        } else {
            next_styles.as_slice()
        };
    let styles_widened = next_required_styles.iter().any(|needed| {
        !prev_styles.contains(needed)
            && !(*needed == crate::RequiredStyleCapability::LightLink
                && prev_styles.contains(&crate::RequiredStyleCapability::Link))
    });
    styles_widened
        || (*next_static_hosts && !prev.static_hosts)
        || (*next_streaming && !prev.streaming)
        || (*next_streaming_spans && !prev.streaming_spans)
        || (*next_streaming_styles && !prev.streaming_styles)
        || (*next_streaming_static_hosts && !prev.streaming_static_hosts)
}

fn apply_projection(
    raw: &mut RawBuildOutput,
    options: &BuildOptions,
    lazy_pack_files: &mut [LazyPackFile],
) -> Result<BTreeMap<String, BTreeMap<String, String>>, WebUIError> {
    if options.plugin != Some(Plugin::WebUI) {
        return if options.projection_manifests.is_empty() {
            Ok(BTreeMap::new())
        } else {
            Err(projection::incompatible_plugin_error())
        };
    }
    raw.protocol.initial_state_strategy = webui_protocol::InitialStateStrategy::Components as i32;
    let merged = match raw.preloaded_projection.take() {
        Some(preloaded) => {
            preloaded.revalidate_artifacts()?;
            Some(preloaded.snapshot)
        }
        None => projection::load_and_merge(&options.projection_manifests)?,
    };
    let Some(merged) = merged else {
        let attr_properties = source_projection::apply(raw, options);
        return Ok(attr_properties);
    };
    let scripted_tags: Vec<&str> = raw
        .component_templates
        .iter()
        .filter(|artifact| {
            artifact.is_scripted && raw.protocol.fragments.contains_key(&artifact.tag_name)
        })
        .map(|artifact| artifact.tag_name.as_str())
        .collect();
    projection::validate_coverage(&merged.components, &scripted_tags)?;
    let mut attr_properties = BTreeMap::new();
    for artifact in &raw.component_templates {
        let Some(entry) = merged.components.get(&artifact.tag_name) else {
            continue;
        };
        let Some(component) = raw.protocol.components.get_mut(&artifact.tag_name) else {
            continue;
        };
        component.hydration_mode = webui_protocol::StateProjectionMode::Keys as i32;
        component.hydration_keys.clone_from(&entry.hydration_keys);
        component.navigation_mode = Some(webui_protocol::StateProjectionMode::Keys as i32);
        component.navigation_keys =
            projection::union_keys(&entry.navigation_keys, &artifact.template_roots);
        if !entry.attr_properties.is_empty() {
            attr_properties.insert(artifact.tag_name.clone(), entry.attr_properties.clone());
        }
    }
    let mut preloads = module_preload::resolve(&merged.entry_closures, &raw.module_entry_srcs);
    raw.protocol.module_preloads = preloads.hrefs;
    raw.warnings.append(&mut preloads.warnings);
    if merged.uses_lazy_prefetch {
        module_preload::resolve_lazy_pack_chunks(
            &merged,
            &raw.module_entry_srcs,
            lazy_pack_files,
            &mut raw.warnings,
        );
    }
    lazy_defeats::detect_manifest_defeats(
        &lazy_defeats::ManifestDefeatInput {
            protocol: &raw.protocol,
            entry: &options.entry,
            module_entry_srcs: &raw.all_module_entry_srcs,
            packs: lazy_pack_files,
            snapshot: &merged,
        },
        &mut raw.warnings,
    );
    Ok(attr_properties)
}

fn finalize_hydration_reads(raw: &mut RawBuildOutput) {
    webui_parser::plugin::webui::finalize_hydration_reads(
        &mut raw.protocol,
        &mut raw.component_templates,
    );
}

fn inherit_fragment_state(raw: &mut RawBuildOutput) {
    for artifact in &raw.component_templates {
        let Some(component) = raw.protocol.components.get(&artifact.tag_name) else {
            continue;
        };
        for fragment in &artifact.lazy_templates {
            if let Some(data) = raw.protocol.client_fragments.get_mut(&fragment.id) {
                data.inherit_owner_state(component);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build, CssStrategy, DomStrategy};
    use std::fs;
    use tempfile::TempDir;

    fn create_shared_leaf_app() -> TempDir {
        let dir = TempDir::new().unwrap();
        let files = [
            ("index.html", "<host-shell></host-shell>"),
            (
                "host-shell.html",
                r#"<template><shared-leaf text="{{label}}"></shared-leaf></template>"#,
            ),
            ("host-shell.ts", "export {};"),
            (
                "shared-leaf.html",
                "<template><span>{{text}}</span></template>",
            ),
            ("shared-leaf.css", "shared-leaf { color: blue; }"),
        ];
        for (name, content) in files {
            fs::write(dir.path().join(name), content).unwrap();
        }
        dir
    }

    #[test]
    fn one_shot_path_manifest_reuses_same_snapshot_without_rereading_ownership() {
        let app = create_shared_leaf_app();
        let v1_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("host-shell.ts", "export {};")],
            &[("app.js", "bundle-v1")],
            &[(
                "host-shell",
                "host-shell.ts",
                &["app.js"],
                &["label"],
                &["label"],
            )],
        );
        let manifest_path =
            projection::test_support::write_manifest(app.path(), "webui-projection.json", &v1_json);

        let options = BuildOptions {
            app_dir: app.path().to_path_buf(),
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            projection_manifests: vec![ProjectionManifestSource::Path(manifest_path)],
            ..BuildOptions::default()
        };

        // Parse phase observes v1 (shared-leaf undeclared -> inlined).
        let prepared = prepare_build_for_build(options.clone()).unwrap();

        // Publish a new valid manifest v2 on disk referencing the exact same
        // physical bundle bytes while now declaring shared-leaf from a shared module.
        let v2_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("host-shell.ts", "export {};"), ("shared.ts", "export {};")],
            &[("app.js", "bundle-v1")],
            &[
                (
                    "host-shell",
                    "host-shell.ts",
                    &["app.js"],
                    &["fromV2"],
                    &["fromV2"],
                ),
                ("shared-leaf", "shared.ts", &["app.js"], &[], &[]),
            ],
        );
        projection::test_support::write_manifest(app.path(), "webui-projection.json", &v2_json);

        // Finalization must keep the pinned v1 snapshot rather than re-reading v2 ownership.
        let v1_result = prepared.finish(Vec::new()).unwrap();
        assert!(
            !v1_result.protocol.fragments.contains_key("shared-leaf"),
            "v1 snapshot omitted shared-leaf so it was inlined"
        );
        assert_eq!(
            v1_result.protocol.components["host-shell"].hydration_keys,
            ["label"],
            "finalization must reuse the v1 snapshot that drove inlining"
        );

        // A fresh one-shot build seeing v2 retains shared-leaf's standalone metadata.
        let v2_result = build(options).unwrap();
        assert!(
            v2_result.protocol.fragments.contains_key("shared-leaf"),
            "v2 manifest declaring shared-leaf must prevent inlining"
        );
        assert!(
            v2_result.protocol.components["shared-leaf"].has_client_template,
            "v2 manifest declaring shared-leaf must retain compiled WebUI client template flag"
        );
        assert_eq!(
            v2_result.protocol.components["host-shell"].hydration_keys,
            ["fromV2"]
        );
    }

    #[test]
    fn one_shot_path_manifest_revalidates_physical_artifacts_at_finish() {
        let app = create_shared_leaf_app();
        let v1_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("host-shell.ts", "export {};")],
            &[("app.js", "bundle-v1")],
            &[(
                "host-shell",
                "host-shell.ts",
                &["app.js"],
                &["label"],
                &["label"],
            )],
        );
        let manifest_path =
            projection::test_support::write_manifest(app.path(), "webui-projection.json", &v1_json);

        let options = BuildOptions {
            app_dir: app.path().to_path_buf(),
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            projection_manifests: vec![ProjectionManifestSource::Path(manifest_path)],
            ..BuildOptions::default()
        };

        // Case 1: Output bundle changes after preload while manifest stays unchanged -> STALE_OUTPUT.
        let prepared = prepare_build_for_build(options.clone()).unwrap();
        fs::write(app.path().join("app.js"), "bundle-v2").unwrap();
        let err = prepared.finish(Vec::new()).unwrap_err().chain_message();
        assert!(err.contains(projection::codes::STALE_OUTPUT), "{err}");

        // Case 2: Both output bundle and manifest are replaced with a valid v2
        // after preload -> finish still rejects with STALE_OUTPUT instead of
        // pairing v1 hydration keys with bundle-v2.
        fs::write(app.path().join("app.js"), "bundle-v1").unwrap();
        let prepared_replaced = prepare_build_for_build(options.clone()).unwrap();
        let v2_json = projection::test_support::build_valid_manifest_json(
            app.path(),
            &[("host-shell.ts", "export {};"), ("shared.ts", "export {};")],
            &[("app.js", "bundle-v2")],
            &[
                (
                    "host-shell",
                    "host-shell.ts",
                    &["app.js"],
                    &["fromV2"],
                    &["fromV2"],
                ),
                ("shared-leaf", "shared.ts", &["app.js"], &[], &[]),
            ],
        );
        projection::test_support::write_manifest(app.path(), "webui-projection.json", &v2_json);
        let err = prepared_replaced
            .finish(Vec::new())
            .unwrap_err()
            .chain_message();
        assert!(err.contains(projection::codes::STALE_OUTPUT), "{err}");

        // Case 3: Physical input changes after preload -> STALE_INPUT.
        let prepared_stale_in = prepare_build_for_build(options).unwrap();
        fs::write(app.path().join("host-shell.ts"), "export const x = 1;").unwrap();
        let err = prepared_stale_in
            .finish(Vec::new())
            .unwrap_err()
            .chain_message();
        assert!(err.contains(projection::codes::STALE_INPUT), "{err}");
    }

    #[test]
    fn runtime_defines_methods_emit_expected_dev_flag_and_feature_mask() {
        let app = create_shared_leaf_app();
        let options = BuildOptions {
            app_dir: app.path().to_path_buf(),
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            ..BuildOptions::default()
        };
        let prepared = prepare_build_for_build(options).unwrap();

        let prod_default = prepared.runtime_defines();
        assert_eq!(
            prod_default.get("__WEBUI_DEV__").map(String::as_str),
            Some("false")
        );
        assert!(prod_default.contains_key("__WEBUI_FEATURES__"));

        let dev_explicit = prepared.runtime_defines_with_mode(true);
        assert_eq!(
            dev_explicit.get("__WEBUI_DEV__").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            dev_explicit.get("__WEBUI_FEATURES__"),
            prod_default.get("__WEBUI_FEATURES__")
        );

        let prod_explicit = prepared.runtime_defines_with_mode(false);
        assert_eq!(
            prod_explicit.get("__WEBUI_DEV__").map(String::as_str),
            Some("false")
        );

        let source_prod_default = prepared.runtime_defines_for_source(app.path());
        assert_eq!(
            source_prod_default.get("__WEBUI_DEV__").map(String::as_str),
            Some("false")
        );
        assert!(source_prod_default.contains_key("__WEBUI_FEATURES__"));

        let source_dev = prepared.runtime_defines_for_source_with_mode(app.path(), true);
        assert_eq!(
            source_dev.get("__WEBUI_DEV__").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            source_dev.get("__WEBUI_FEATURES__"),
            source_prod_default.get("__WEBUI_FEATURES__")
        );

        let source_prod = prepared.runtime_defines_for_source_with_mode(app.path(), false);
        assert_eq!(
            source_prod.get("__WEBUI_DEV__").map(String::as_str),
            Some("false")
        );
    }

    #[test]
    fn capabilities_widened_detects_new_static_hosts_and_style_upgrades() {
        let base = RequiredCapabilities::default();
        assert!(!capabilities_widened(&base, &base));

        let with_static = RequiredCapabilities {
            static_hosts: true,
            ..base.clone()
        };
        assert!(capabilities_widened(&base, &with_static));
        assert!(!capabilities_widened(&with_static, &base));

        let link = RequiredCapabilities {
            styles: Some(crate::RequiredStyleCapability::Link),
            ..base.clone()
        };
        let light_link = RequiredCapabilities {
            styles: Some(crate::RequiredStyleCapability::LightLink),
            ..base
        };
        assert!(!capabilities_widened(&link, &light_link));
        assert!(capabilities_widened(&light_link, &link));
    }
}
