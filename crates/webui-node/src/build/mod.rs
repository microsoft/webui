// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-only Node.js bindings for WebUI compilation and native client bundling.
//!
//! The runtime addon consumes the owned protocol buffers returned here without
//! loading this compiler addon or sharing opaque native handles.

use napi::bindgen_prelude::{Buffer, Either};
use napi::Error as NapiError;
use napi_derive::napi;

mod external_projection;
mod prepared_build;
mod types;

pub use external_projection::compile_projection;
pub use prepared_build::{prepare_build, JsFinishBuildOptions, JsPreparedBuild};
pub use types::{
    JsBuildOptions, JsBuildResult, JsBuildStats, JsChunkGroup, JsChunkGroupComponent,
    JsClientOptions, JsClientOutput, JsCssBundleOptions, JsCssBundleTier, JsCssManifest,
    JsCssManifestChunk, JsGeneratedDeclaration, JsGeneratedModule, JsLazyPackFile,
    JsProjectionManifest, JsRequiredCapabilities, JsSsrOptions, JsSsrOutput,
};

pub(super) struct JsEmitConfig {
    pub(super) emit_ssr: bool,
    pub(super) emit_client: bool,
    pub(super) client_runtime_specifier: Option<String>,
}

/// Build a WebUI application from an app directory.
///
/// Returns the compiled protocol bytes, CSS files, and build statistics.
#[napi]
pub fn build(options: JsBuildOptions) -> napi::Result<JsBuildResult> {
    let emit_cfg = JsEmitConfig {
        emit_ssr: options.emit_js_ssr.unwrap_or(false),
        emit_client: options.emit_js_client.unwrap_or(false),
        client_runtime_specifier: options.js_client_runtime_specifier.clone(),
    };
    let opts = build_options(options)?;
    if emit_cfg.emit_client {
        resolve_build_js_client_plugin(opts.plugin)?;
        if !opts.component_asset_roots.is_empty() {
            return Err(NapiError::from_reason(
                "Build error: emitJsClient cannot be combined with componentAssetRoots because emitted component assets use interpreted metadata. Omit emitJsClient when emitting component assets.",
            ));
        }
    }
    let entry = opts.entry.clone();
    let plugin = opts.plugin;
    let result = webui::build(opts)
        .map_err(|e| NapiError::from_reason(format!("Build error: {}", e.chain_message())))?;
    js_build_result(result, &emit_cfg, &entry, plugin)
}

/// Compile serialized `protocol.bin` bytes into a split AOT JavaScript ESM
/// client module graph (`aot/entry.client.mjs`, `aot/components/*.client.mjs`,
/// `aot/styles/*.client.mjs`, and optional `aot/routes/*.client.mjs`).
#[napi]
pub fn emit_js_client(
    protocol: Buffer,
    options: Option<JsClientOptions>,
) -> napi::Result<JsClientOutput> {
    let entry = options
        .as_ref()
        .and_then(|o| o.entry.clone())
        .unwrap_or_else(|| webui::DEFAULT_CLIENT_ENTRY.to_string());
    let runtime_specifier = options
        .and_then(|o| o.runtime_specifier)
        .unwrap_or_else(|| webui::DEFAULT_CLIENT_RUNTIME_SPECIFIER.to_string());
    let client_opts = webui::JsClientOptions {
        entry,
        runtime_specifier,
    };
    let output = webui::emit_js_client_from_protobuf(&protocol, &client_opts)
        .map_err(|e| NapiError::from_reason(format!("JS client codegen error: {e}")))?;
    let files: Vec<String> = output
        .files
        .into_iter()
        .flat_map(|f| [f.path, f.content])
        .collect();
    Ok(JsClientOutput {
        entry: output.entry,
        routes_entry: output.routes_entry,
        files,
    })
}

pub(super) fn resolve_build_js_client_plugin(plugin: Option<webui::Plugin>) -> napi::Result<()> {
    match plugin {
        Some(webui::Plugin::WebUI) => Ok(()),
        Some(other) => Err(NapiError::from_reason(format!(
            "Build error: emitJsClient requires plugin: \"webui\", not plugin: \"{other}\"."
        ))),
        None => Err(NapiError::from_reason(
            "Build error: emitJsClient requires plugin: \"webui\".",
        )),
    }
}

/// Compile serialized `protocol.bin` bytes into a self-contained AOT JavaScript
/// ESM SSR module (`*.ssr.mjs`) and its TypeScript declaration (`*.ssr.d.mts`).
#[napi]
pub fn emit_js_ssr(protocol: Buffer, options: Option<JsSsrOptions>) -> napi::Result<JsSsrOutput> {
    let default_entry = options
        .as_ref()
        .and_then(|o| o.default_entry.clone())
        .unwrap_or_else(|| "index.html".to_string());
    let plugin = match options.as_ref().and_then(|o| o.plugin.as_deref()) {
        None | Some("webui") => webui::JsSsrPlugin::WebUI,
        Some("none" | "") => webui::JsSsrPlugin::None,
        Some(other) => {
            return Err(NapiError::from_reason(format!(
                "Invalid JS SSR plugin '{other}': expected \"webui\" or \"none\"."
            )));
        }
    };
    let code = webui::emit_js_ssr_from_protobuf(
        &protocol,
        &webui::JsSsrOptions {
            default_entry,
            plugin,
        },
    )
    .map_err(|e| NapiError::from_reason(format!("JS SSR codegen error: {e}")))?;
    Ok(JsSsrOutput {
        code,
        declaration: webui::emit_js_ssr_declaration().to_string(),
    })
}

pub(super) fn resolve_build_js_ssr_plugin(
    plugin: Option<webui::Plugin>,
) -> napi::Result<webui::JsSsrPlugin> {
    match plugin {
        None => Ok(webui::JsSsrPlugin::None),
        Some(webui::Plugin::WebUI) => Ok(webui::JsSsrPlugin::WebUI),
        Some(other) => Err(NapiError::from_reason(format!(
            "Build error: emitJsSsr is supported for plain SSR and plugin: \"webui\", not plugin: \"{other}\"."
        ))),
    }
}

fn build_options(options: JsBuildOptions) -> napi::Result<webui::BuildOptions> {
    let css = options
        .css
        .map(|s| s.parse::<webui::CssStrategy>())
        .transpose()
        .map_err(NapiError::from_reason)?
        .unwrap_or_default();
    let dom = options
        .dom
        .map(|value| value.parse::<webui::DomStrategy>())
        .transpose()
        .map_err(NapiError::from_reason)?
        .unwrap_or_default();

    let plugin = options
        .plugin
        .map(|s| s.parse::<webui::Plugin>())
        .transpose()
        .map_err(NapiError::from_reason)?;

    let legal_comments = options
        .legal_comments
        .map(|s| s.parse::<webui::LegalComments>())
        .transpose()
        .map_err(NapiError::from_reason)?
        .unwrap_or_default();

    let app_dir = std::path::PathBuf::from(&options.app_dir);
    let theme = options
        .theme
        .as_deref()
        .map(|theme| load_theme(theme, &app_dir))
        .transpose()?;
    let projection_manifests = projection_sources(
        options.projection_manifests,
        options.projection_manifest_objects,
    );

    let css_order = options
        .css_order
        .map(|s| s.parse::<webui::StyleClosureOrder>())
        .transpose()
        .map_err(NapiError::from_reason)?
        .unwrap_or_default();

    let (css_bundle, css_bundle_tiers, prune_standalone_css) = match options.css_bundle {
        None => (false, Vec::new(), true),
        Some(Either::A(enabled)) => (enabled, Vec::new(), true),
        Some(Either::B(bundle_opts)) => {
            let tiers = bundle_opts
                .tiers
                .unwrap_or_default()
                .into_iter()
                .map(|tier| webui::CssBundleTier {
                    name: tier.name,
                    roots: tier.roots.unwrap_or_default(),
                    components: tier.components.unwrap_or_default(),
                    exclusive_to: tier.exclusive_to.unwrap_or_default(),
                })
                .collect();
            (true, tiers, bundle_opts.prune_standalone.unwrap_or(true))
        }
    };

    let build_options = webui::BuildOptions {
        app_dir,
        entry: options.entry.unwrap_or_else(|| "index.html".to_string()),
        css,
        dom,
        css_bundle,
        css_bundle_tiers,
        prune_standalone_css,
        css_order,
        lower_cascade_layers: options.lower_cascade_layers.unwrap_or_default(),
        plugin,
        components: options.components.unwrap_or_default(),
        component_asset_roots: options.component_asset_roots.unwrap_or_default(),
        metafile: options.metafile.unwrap_or(false),
        css_file_name_template: options
            .css_file_name_template
            .unwrap_or_else(|| webui::DEFAULT_CSS_FILE_NAME_TEMPLATE.to_string()),
        asset_base: options.asset_base,
        component_modules: options
            .component_modules
            .unwrap_or_default()
            .into_iter()
            .collect(),
        modules_out: options.modules_out.map(std::path::PathBuf::from),
        legal_comments,
        minify: options.minify.unwrap_or(false),
        theme,
        projection_manifests,
        keep_client_templates: options.keep_client_templates.unwrap_or(false),
    };

    Ok(build_options)
}

fn projection_sources(
    paths: Option<Vec<String>>,
    objects: Option<Vec<JsProjectionManifest>>,
) -> Vec<webui::ProjectionManifestSource> {
    let mut sources: Vec<webui::ProjectionManifestSource> = paths
        .unwrap_or_default()
        .into_iter()
        .map(std::path::PathBuf::from)
        .map(Into::into)
        .collect();
    sources.extend(objects.unwrap_or_default().into_iter().map(|manifest| {
        webui::ProjectionManifestSource::Inline {
            manifest_path: manifest.path.into(),
            json: manifest.json,
        }
    }));
    sources
}

#[allow(clippy::cast_possible_truncation)] // stats are bounded by component/file counts
pub(super) fn js_build_result(
    result: webui::BuildResult,
    emit_cfg: &JsEmitConfig,
    default_entry: &str,
    plugin: Option<webui::Plugin>,
) -> napi::Result<JsBuildResult> {
    let (js_ssr, js_ssr_declaration) = if emit_cfg.emit_ssr {
        let ssr_plugin = resolve_build_js_ssr_plugin(plugin)?;
        let code = webui::emit_js_ssr(
            &result.protocol,
            &webui::JsSsrOptions {
                default_entry: default_entry.to_string(),
                plugin: ssr_plugin,
            },
        )
        .map_err(|e| NapiError::from_reason(format!("JS SSR codegen error: {e}")))?;
        (
            Some(code),
            Some(webui::emit_js_ssr_declaration().to_string()),
        )
    } else {
        (None, None)
    };

    let (js_client_entry, js_client_routes_entry, js_client_files) = if emit_cfg.emit_client {
        resolve_build_js_client_plugin(plugin)?;
        if !result.component_asset_files.is_empty() {
            return Err(NapiError::from_reason(
                "Build error: emitJsClient cannot be combined with componentAssetRoots because emitted component assets use interpreted metadata. Omit emitJsClient when emitting component assets.",
            ));
        }
        let runtime_specifier = emit_cfg
            .client_runtime_specifier
            .clone()
            .unwrap_or_else(|| webui::DEFAULT_CLIENT_RUNTIME_SPECIFIER.to_string());
        let client_opts = webui::JsClientOptions {
            entry: default_entry.to_string(),
            runtime_specifier,
        };
        let output = webui::emit_js_client(&result.protocol, &client_opts)
            .map_err(|e| NapiError::from_reason(format!("JS client codegen error: {e}")))?;
        let files: Vec<String> = output
            .files
            .into_iter()
            .flat_map(|f| [f.path, f.content])
            .collect();
        (Some(output.entry), output.routes_entry, Some(files))
    } else {
        (None, None, None)
    };

    // Flatten css_files into alternating [filename, content, ...] for JS interop
    let css_files: Vec<String> = result
        .css_files
        .into_iter()
        .flat_map(|(name, content)| [name, content])
        .collect();
    let component_asset_files: Vec<String> = result
        .component_asset_files
        .into_iter()
        .flat_map(|file| [file.name, file.content])
        .collect();
    let lazy_pack_files: Vec<JsLazyPackFile> = result
        .lazy_pack_files
        .into_iter()
        .map(js_lazy_pack_file)
        .collect();
    let chunk_groups: Vec<JsChunkGroup> = result
        .chunk_groups
        .into_iter()
        .map(js_chunk_group)
        .collect();
    let required_capabilities = js_required_capabilities(&result.required_capabilities);
    let css_manifest = js_css_manifest(&result.css_manifest);
    let warnings: Vec<String> = result.warnings.iter().map(|d| d.to_string()).collect();

    Ok(JsBuildResult {
        protocol: Buffer::from(result.protocol_bytes),
        css_files,
        css_manifest,
        component_asset_files,
        lazy_pack_files,
        lazy_scripts_module: result.lazy_scripts_module.map(js_generated_module),
        chunk_groups,
        runtime_features: result.runtime_features,
        required_capabilities,
        metafile: result.metafile,
        js_ssr,
        js_ssr_declaration,
        js_client_entry,
        js_client_routes_entry,
        js_client_files,
        warnings,
        stats: JsBuildStats {
            duration_ms: result.stats.duration.as_secs_f64() * 1000.0,
            fragment_count: result.stats.fragment_count as u32,
            component_count: result.stats.component_count as u32,
            css_file_count: result.stats.css_file_count as u32,
            protocol_size_bytes: result.stats.protocol_size_bytes as u32,
            token_count: result.stats.token_count as u32,
        },
    })
}

pub(super) fn js_css_manifest(manifest: &webui::CssManifest) -> JsCssManifest {
    JsCssManifest {
        logical_to_hashed: manifest
            .logical_to_hashed
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        chunks: manifest
            .chunks
            .iter()
            .map(|(name, chunk)| {
                (
                    name.clone(),
                    JsCssManifestChunk {
                        href: chunk.href.clone(),
                        members: chunk.members.clone(),
                        tier: chunk.tier.clone(),
                    },
                )
            })
            .collect(),
        route_closures: manifest
            .route_closures
            .iter()
            .map(|(root, closures)| (root.clone(), closures.clone()))
            .collect(),
    }
}

pub(super) fn js_required_capabilities(
    caps: &webui::RequiredCapabilities,
) -> JsRequiredCapabilities {
    JsRequiredCapabilities {
        styles: caps.styles.map(|style| style.as_str().to_string()),
        style_strategies: caps
            .style_strategies
            .iter()
            .map(|style| style.as_str().to_string())
            .collect(),
        static_hosts: caps.static_hosts,
        streaming: caps.streaming,
        streaming_spans: caps.streaming_spans,
        streaming_styles: caps.streaming_styles,
        streaming_static_hosts: caps.streaming_static_hosts,
    }
}

pub(super) fn js_chunk_group(group: webui::ChunkGroup) -> JsChunkGroup {
    JsChunkGroup {
        name: group.name,
        kind: group.kind.as_str().to_string(),
        consumers: group.consumers,
        routes: group.routes,
        regions: group.regions,
        components: group
            .components
            .into_iter()
            .map(|component| JsChunkGroupComponent {
                tag: component.tag,
                module: component.module,
                file: component.file,
            })
            .collect(),
    }
}

pub(super) fn js_generated_module(module: webui::GeneratedModule) -> JsGeneratedModule {
    JsGeneratedModule {
        file_name: module.file_name,
        content: module.content,
        declaration: JsGeneratedDeclaration {
            file_name: module.declaration.file_name,
            content: module.declaration.content,
        },
        sidecars: module
            .sidecars
            .into_iter()
            .map(|sidecar| types::JsGeneratedSidecar {
                file_name: sidecar.file_name,
                content: sidecar.content,
            })
            .collect(),
    }
}

fn js_lazy_pack_file(pack: webui::LazyPackFile) -> JsLazyPackFile {
    let path = pack.path();
    let hash = pack.hash().to_string();
    let to_u32 = |bytes: usize| u32::try_from(bytes).unwrap_or(u32::MAX);
    JsLazyPackFile {
        bytes: to_u32(pack.bytes()),
        brotli_bytes: pack.brotli_bytes.map(to_u32),
        scripts: pack
            .scripts
            .into_iter()
            .map(|script| script.specifier)
            .collect(),
        stylesheets: pack.stylesheets,
        shared_packs: pack.shared_packs,
        module_chunks: pack.module_chunks,
        trigger: pack.trigger.as_str().to_string(),
        file_name: pack.file_name,
        content: pack.content,
        path,
        region: pack.region,
        owner: pack.owner,
        hash,
    }
}

fn load_theme(theme: &str, search_root: &std::path::Path) -> napi::Result<webui::TokenFile> {
    let resolved = webui::resolve_theme_path(theme, search_root)
        .map_err(|e| NapiError::from_reason(format!("Theme resolution error: {e}")))?;
    webui::load_token_file(&resolved).map_err(|e| {
        NapiError::from_reason(format!("Theme load error for {}: {e}", resolved.display()))
    })
}

#[cfg(test)]
mod tests;
