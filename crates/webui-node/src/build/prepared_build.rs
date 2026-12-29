// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use napi::bindgen_prelude::Either;
use napi::Error;
use napi_derive::napi;

use super::{
    build_options, convert_protocol_shard_options, js_build_result, js_chunk_group,
    js_css_manifest, js_required_capabilities, projection_sources, JsBuildOptions, JsBuildResult,
    JsChunkGroup, JsCssManifest, JsEmitConfig, JsGeneratedModule, JsLazyPackFile,
    JsProjectionManifest, JsProtocolShardOptions, JsRequiredCapabilities,
};

/// Completed client manifests for a retained compilation.
#[derive(Default)]
#[napi(object)]
pub struct JsFinishBuildOptions {
    /// Filesystem paths of completed projection manifests.
    pub projection_manifests: Option<Vec<String>>,
    /// Inline manifests with their logical filesystem paths.
    pub projection_manifest_objects: Option<Vec<JsProjectionManifest>>,
    /// Emit an ahead-of-time JavaScript ESM SSR module (`jsSsr` and
    /// `jsSsrDeclaration`) directly from the finalized protocol in memory.
    pub emit_js_ssr: Option<bool>,
    /// Override route-split protocol sharding configuration at finalization.
    pub protocol_shards: Option<Either<bool, JsProtocolShardOptions>>,
}

/// A single-use native compilation retained during client bundling.
#[napi(js_name = "PreparedBuild")]
pub struct JsPreparedBuild {
    inner: Option<webui::PreparedBuild>,
    entry: String,
    plugin: Option<webui::Plugin>,
    emit_js_ssr: bool,
}

/// Compile the application once before bundling its generated client inputs.
#[napi]
pub fn prepare_build(options: JsBuildOptions) -> napi::Result<JsPreparedBuild> {
    let emit_ssr = options.emit_js_ssr.unwrap_or(false);
    let opts = build_options(options)?;
    if emit_ssr {
        super::resolve_build_js_ssr_plugin(opts.plugin)?;
    }
    let entry = opts.entry.clone();
    let plugin = opts.plugin;
    let inner =
        webui::prepare_build(opts).map_err(|error| Error::from_reason(error.chain_message()))?;
    Ok(JsPreparedBuild {
        inner: Some(inner),
        entry,
        plugin,
        emit_js_ssr: emit_ssr,
    })
}

#[napi]
impl JsPreparedBuild {
    /// Generated lazy behavior imports, when the application contains lazy regions.
    #[napi(getter)]
    pub fn lazy_scripts_module(&self) -> napi::Result<Option<JsGeneratedModule>> {
        Ok(self
            .active()?
            .lazy_scripts_module()
            .cloned()
            .map(super::js_generated_module))
    }

    /// Component modules as alternating [filename, content, ...] bundler inputs.
    #[napi(getter)]
    pub fn component_asset_files(&self) -> napi::Result<Vec<String>> {
        Ok(self
            .active()?
            .component_asset_files()
            .iter()
            .flat_map(|file| [file.name.clone(), file.content.clone()])
            .collect())
    }

    /// Projection-independent template packs and their region metadata.
    #[napi(getter)]
    pub fn lazy_pack_files(&self) -> napi::Result<Vec<JsLazyPackFile>> {
        Ok(self
            .active()?
            .lazy_pack_files()
            .iter()
            .cloned()
            .map(super::js_lazy_pack_file)
            .collect())
    }

    /// Projection-independent route and lazy-pack component chunk groups for
    /// external bundlers.
    #[napi(getter)]
    pub fn chunk_groups(&self) -> napi::Result<Vec<JsChunkGroup>> {
        Ok(self
            .active()?
            .chunk_groups()
            .iter()
            .cloned()
            .map(js_chunk_group)
            .collect())
    }

    /// Derived browser runtime feature bitmask (`__WEBUI_FEATURES__`) for
    /// dead-code elimination in client bundlers.
    #[napi(getter)]
    pub fn runtime_features(&self) -> napi::Result<u32> {
        Ok(self.active()?.runtime_features())
    }

    /// Startup entry module path (`"aot/entry.client.mjs"`) for `plugin: "webui"` builds.
    #[napi(getter)]
    pub fn js_client_entry(&self) -> napi::Result<Option<String>> {
        Ok(self
            .active()?
            .js_client_output()
            .map(|out| out.entry.clone()))
    }

    /// Dynamic route-loader module path (`"aot/routes.client.mjs"`) when routes exist.
    #[napi(getter)]
    pub fn js_client_routes_entry(&self) -> napi::Result<Option<String>> {
        Ok(self
            .active()?
            .js_client_output()
            .and_then(|out| out.routes_entry.clone()))
    }

    /// Map from normalized route pattern to the ordered, deduplicated list of
    /// `aot/routes/<slug>.client.mjs` paths loaded for that route, encoded as
    /// `[[route_pattern, module_path_0, ...], ...]`.
    #[napi(getter)]
    pub fn js_client_route_modules(&self) -> napi::Result<Option<Vec<Vec<String>>>> {
        Ok(self.active()?.js_client_output().and_then(|out| {
            (!out.route_modules.is_empty()).then(|| {
                out.route_modules
                    .iter()
                    .map(|(k, mods)| {
                        let mut entry = Vec::with_capacity(1 + mods.len());
                        entry.push(k.clone());
                        entry.extend(mods.iter().cloned());
                        entry
                    })
                    .collect()
            })
        }))
    }

    /// Split AOT client ESM files and `.d.mts` declarations as alternating
    /// `[path, content, ...]`.
    #[napi(getter)]
    pub fn js_client_files(&self) -> napi::Result<Option<Vec<String>>> {
        Ok(self.active()?.js_client_output().map(|out| {
            out.files
                .iter()
                .flat_map(|f| [f.path.clone(), f.content.clone()])
                .collect()
        }))
    }

    /// Exact opt-in browser runtime capabilities required by this protocol.
    #[napi]
    pub fn required_capabilities(&self) -> napi::Result<JsRequiredCapabilities> {
        Ok(js_required_capabilities(
            self.active()?.required_capabilities(),
        ))
    }

    /// Structured manifest mapping logical CSS resources, bundled chunks, and
    /// per-root closures to emitted filenames.
    #[napi(getter)]
    pub fn css_manifest(&self) -> napi::Result<JsCssManifest> {
        Ok(js_css_manifest(self.active()?.css_manifest()))
    }

    /// Publish generated bundler inputs using the compiler's transactional writer.
    #[napi]
    pub fn write_modules(&self) -> napi::Result<()> {
        self.active()?
            .write_modules()
            .map_err(|error| Error::from_reason(error.chain_message()))
    }

    /// Consume this compilation, validate the client manifests, and serialize it.
    #[napi]
    pub fn finish(&mut self, options: JsFinishBuildOptions) -> napi::Result<JsBuildResult> {
        let emit_cfg = JsEmitConfig {
            emit_ssr: options.emit_js_ssr.unwrap_or(self.emit_js_ssr),
        };
        if emit_cfg.emit_ssr {
            super::resolve_build_js_ssr_plugin(self.plugin)?;
        }
        let sources = projection_sources(
            options.projection_manifests,
            options.projection_manifest_objects,
        );
        let shard_override = convert_protocol_shard_options(options.protocol_shards)?;
        let result = self
            .inner
            .take()
            .ok_or_else(finished)?
            .finish_with_protocol_shards(sources, shard_override)
            .map_err(|error| Error::from_reason(error.chain_message()))?;
        js_build_result(result, &emit_cfg, &self.entry, self.plugin)
    }
}

impl JsPreparedBuild {
    fn active(&self) -> napi::Result<&webui::PreparedBuild> {
        self.inner.as_ref().ok_or_else(finished)
    }
}

#[cold]
#[inline(never)]
fn finished() -> Error {
    Error::from_reason(
        "Prepared build has already been consumed. Call prepareBuild() for a new compilation.",
    )
}
