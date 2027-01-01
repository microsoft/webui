// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

pub(super) mod output_paths;

use anyhow::{Context, Result};
use clap::Args;
use expand_tilde::expand_tilde;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::common::*;
use crate::utils::error::CliError;
use crate::utils::output;
use output_paths::OutputPathSet;

use super::component_asset_output;

#[derive(Args)]
pub struct BuildArgs {
    #[command(flatten)]
    pub app_args: AppArgs,

    /// Output destination. Either a folder (e.g. `./dist`) or a `.bin` file path
    /// (e.g. `./dist/app1.bin`). When a `.bin` file path is given, the protocol
    /// is written with that filename and CSS files are emitted next to it.
    #[arg(long)]
    pub out: PathBuf,

    /// Comma-separated root component tags to generate as application bundler inputs
    #[arg(long, value_delimiter = ',', value_name = "TAGS")]
    pub emit_component_assets: Vec<String>,

    /// Directory for generated modules consumed by the application bundler:
    /// component asset inputs, lazy.webui.js, and its declaration. Defaults to
    /// the --out directory.
    #[arg(long, value_name = "DIR")]
    pub modules_out: Option<PathBuf>,

    /// Write a build metafile: the component asset graph in esbuild's format
    /// and a cost report for every lazy-region pack. Written when the build
    /// emits component assets or lazy packs.
    #[arg(long, value_name = "PATH")]
    pub metafile: Option<PathBuf>,

    /// Design token theme to validate against: a JSON file path or npm package name.
    /// Missing unresolved CSS tokens fail the build.
    #[arg(long)]
    pub theme: Option<String>,

    /// Emit an ahead-of-time JavaScript ESM SSR module (`<protocol>.ssr.mjs` and
    /// `<protocol>.ssr.d.mts`) alongside the compiled protocol. Zero `eval`,
    /// zero native addon required; runs on Node, Bun, Deno, and edge runtimes.
    #[arg(long)]
    pub emit_js_ssr: bool,

    /// Emit opt-in route-split protocol shards (`shell.<hash>.bin`,
    /// `shard.<group>.<hash>.bin`, `shards.json`) alongside monolithic
    /// `protocol.bin`. Optional mode: `auto` (default, `common` shard) or
    /// `shell-shared` (promote shared components to shell).
    #[arg(long, num_args = 0..=1, default_missing_value = "auto", value_name = "MODE")]
    pub protocol_shards: Option<String>,

    /// Path to a JSON configuration file describing explicit route-split
    /// protocol shard groups, shared strategy, and offline precache routes.
    #[arg(long, value_name = "PATH")]
    pub protocol_shard_config: Option<PathBuf>,

    /// Output-relative directory for emitted protocol shards (default: `protocol-shards`).
    /// Requires `--protocol-shards` or `--protocol-shard-config`.
    #[arg(long, value_name = "DIR")]
    pub protocol_shards_dir: Option<String>,
}

fn resolve_protocol_shard_options(args: &BuildArgs) -> Result<Option<webui::ProtocolShardOptions>> {
    if args.protocol_shards.is_some() && args.protocol_shard_config.is_some() {
        anyhow::bail!(
            "cannot combine `--protocol-shards` with `--protocol-shard-config`.\nhelp: Pass either `--protocol-shards[=auto|shell-shared]` for automatic partitioning or `--protocol-shard-config <path>` for explicit group config."
        );
    }
    let mut opts = if let Some(ref config_path) = args.protocol_shard_config {
        let expanded = expand_tilde(config_path).with_context(|| {
            format!(
                "Failed to expand shard config path: {}",
                config_path.display()
            )
        })?;
        let text = fs::read_to_string(expanded.as_ref()).with_context(|| {
            format!(
                "Failed to read protocol shard config '{}'",
                expanded.display()
            )
        })?;
        let parsed: webui::ProtocolShardOptions =
            serde_json::from_str(&text).with_context(|| {
                format!(
                    "Failed to parse protocol shard config '{}'",
                    expanded.display()
                )
            })?;
        Some(parsed)
    } else if let Some(ref mode) = args.protocol_shards {
        let shared_strategy = match mode.as_str() {
            "auto" | "common" => webui::ProtocolShardSharedStrategy::CommonShard,
            "shell-shared" | "shell" => webui::ProtocolShardSharedStrategy::Shell,
            other => {
                anyhow::bail!(
                    "unknown `--protocol-shards` mode '{other}'.\nhelp: Use `--protocol-shards`, `--protocol-shards=auto`, or `--protocol-shards=shell-shared`."
                );
            }
        };
        Some(webui::ProtocolShardOptions {
            shared_strategy,
            ..webui::ProtocolShardOptions::default()
        })
    } else {
        None
    };

    if let Some(ref dir) = args.protocol_shards_dir {
        let Some(ref mut shard_opts) = opts else {
            anyhow::bail!(
                "`--protocol-shards-dir` requires `--protocol-shards` or `--protocol-shard-config`."
            );
        };
        shard_opts.out_dir = dir.clone();
    }
    Ok(opts)
}

/// Derive `(module_filename, declaration_filename)` for `--emit-js-ssr` from the
/// protocol filename (e.g. `protocol.bin` -> `protocol.ssr.mjs` + `protocol.ssr.d.mts`).
fn js_ssr_output_names(protocol_name: &std::ffi::OsStr) -> (OsString, OsString) {
    let stem = Path::new(protocol_name)
        .file_stem()
        .unwrap_or_else(|| std::ffi::OsStr::new("protocol"));
    let mut module_name = stem.to_os_string();
    module_name.push(".ssr.mjs");
    let mut decl_name = stem.to_os_string();
    decl_name.push(".ssr.d.mts");
    (module_name, decl_name)
}

fn resolve_js_ssr_plugin(plugin: Option<Plugin>) -> Result<webui::JsSsrPlugin> {
    match plugin {
        None => Ok(webui::JsSsrPlugin::None),
        Some(Plugin::WebUI) => Ok(webui::JsSsrPlugin::WebUI),
        Some(other) => anyhow::bail!(
            "--emit-js-ssr is supported for plain SSR and `--plugin webui`, not `--plugin {other}`.\nhelp: Omit --emit-js-ssr or build with `--plugin webui`."
        ),
    }
}

/// Resolve the `--out` argument into `(output_directory, protocol_filename)`.
///
/// If `out` ends with a `.bin` extension, it is treated as a full file path:
/// the parent becomes the output directory (or `.` if none) and the file name
/// becomes the protocol filename. Otherwise `out` is treated as a directory and
/// the default `protocol.bin` filename is used.
///
/// The filename is kept as an `OsString` so non-UTF8 paths round-trip unchanged.
fn resolve_out(out: &Path) -> (PathBuf, OsString) {
    if out.extension().and_then(|e| e.to_str()) == Some("bin") {
        let name = out
            .file_name()
            .map(OsString::from)
            .unwrap_or_else(|| OsString::from("protocol.bin"));
        let dir = match out.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        (dir, name)
    } else {
        (out.to_path_buf(), OsString::from("protocol.bin"))
    }
}

struct OutputValidation<'a> {
    out_dir: &'a Path,
    modules_out: &'a Path,
    protocol_name: &'a std::ffi::OsStr,
    js_ssr_names: Option<&'a (OsString, OsString)>,
    js_client_output: Option<&'a webui::JsClientOutput>,
    metafile: Option<&'a Path>,
}

fn validate_output_file_names(
    layout: &OutputValidation<'_>,
    result: &webui::BuildResult,
) -> Result<()> {
    let out_dir = layout.out_dir;
    let modules_out = layout.modules_out;
    let mut paths = OutputPathSet::with_capacity(
        6 + result.css_files.len()
            + result.component_asset_files.len()
            + layout.js_client_output.map_or(0, |c| c.files.len())
            + usize::from(layout.metafile.is_some()),
    );
    paths.insert(&out_dir.join(layout.protocol_name))?;
    if result.i18n_manifest.is_some() && !paths.insert(&out_dir.join(webui::I18N_MANIFEST_FILE))? {
        anyhow::bail!(
            "generated i18n manifest '{}' collides with another build output.",
            webui::I18N_MANIFEST_FILE
        );
    }
    if let Some((module_name, decl_name)) = layout.js_ssr_names {
        for name in [module_name, decl_name] {
            if !paths.insert(&out_dir.join(name))? {
                anyhow::bail!(
                    "generated JS SSR output '{}' collides with another build output.",
                    Path::new(name).display()
                );
            }
        }
    }
    if let Some(client_out) = layout.js_client_output {
        for file in &client_out.files {
            if !paths.insert(&modules_out.join(&file.path))? {
                anyhow::bail!(
                    "generated JS client output '{}' collides with another build output.",
                    file.path
                );
            }
        }
    }
    for (name, _) in &result.css_files {
        if !paths.insert(&out_dir.join(name))? {
            anyhow::bail!(
                "output filename collision for '{}'. Adjust --asset-file-name-template to include [ext] or another unique asset-type segment.",
                name
            );
        }
    }
    for file in &result.component_asset_files {
        if !paths.insert(&modules_out.join(&file.name))? {
            anyhow::bail!(
                "output filename collision for '{}'. Adjust --asset-file-name-template to include [ext] or another unique asset-type segment.",
                file.name
            );
        }
    }
    if let Some(module) = &result.lazy_scripts_module {
        for (name, _) in module.files() {
            if !paths.insert(&modules_out.join(name))? {
                anyhow::bail!(
                    "generated module '{}' collides with another build output. Choose another --modules-out directory.",
                    name
                );
            }
        }
    }
    let pack_dir = out_dir.join(webui::PACK_OUTPUT_DIR);
    for pack in &result.lazy_pack_files {
        if !paths.insert(&pack_dir.join(&pack.file_name))? {
            anyhow::bail!(
                "lazy pack '{}' collides with another build output. Move that output out of {}.",
                pack.file_name,
                pack_dir.display()
            );
        }
    }
    if let Some(shards) = result.protocol_shards.as_ref() {
        let shards_dir = out_dir.join(&shards.out_dir);
        for file_name in std::iter::once(shards.shell.file_name.as_str())
            .chain(std::iter::once("shards.json"))
            .chain(shards.shards.iter().map(|s| s.file_name.as_str()))
        {
            if !paths.insert(&shards_dir.join(file_name))? {
                anyhow::bail!(
                    "protocol shard output '{}/{}' collides with another build output.",
                    shards.out_dir,
                    file_name
                );
            }
        }
    }
    if let Some(metafile) = layout.metafile {
        component_asset_output::validate_metafile_path(
            modules_out,
            metafile,
            &result.component_asset_files,
        )?;
        if !paths.insert(metafile)? {
            anyhow::bail!(
                "metafile output '{}' collides with another build output. Choose a distinct --metafile path.",
                metafile.display()
            );
        }
    }
    Ok(())
}

pub fn execute(args: &BuildArgs) -> Result<()> {
    run(args).inspect_err(|err| {
        output::error(err);
        if let Some(cli_err) = err.chain().find_map(|c| c.downcast_ref::<CliError>()) {
            output::hint(cli_err.hint());
        }
        eprintln!();
    })
}

fn run(args: &BuildArgs) -> Result<()> {
    let app_input = expand_tilde(&args.app_args.app)
        .with_context(|| format!("Failed to expand app path: {}", args.app_args.app.display()))?
        .into_owned();
    let out = expand_tilde(&args.out)
        .with_context(|| format!("Failed to expand output path: {}", args.out.display()))?
        .into_owned();
    let metafile = args
        .metafile
        .as_deref()
        .map(expand_tilde)
        .transpose()
        .with_context(|| "Failed to expand metafile path")?
        .map(std::borrow::Cow::into_owned);
    let modules_out = args
        .modules_out
        .as_deref()
        .map(expand_tilde)
        .transpose()
        .with_context(|| "Failed to expand generated modules path")?
        .map(std::borrow::Cow::into_owned);

    let app = app_input
        .canonicalize()
        .map_err(|_| CliError::AppFolderNotFound {
            path: args.app_args.app.display().to_string(),
        })?;

    let entry_path = app.join(&args.app_args.entry);
    if !entry_path.is_file() {
        return Err(CliError::EntryReadFailed {
            path: entry_path.display().to_string(),
        }
        .into());
    }

    let (out_dir, protocol_name) = resolve_out(&out);
    let modules_out = modules_out.as_deref().unwrap_or(&out_dir);
    let protocol_path = out_dir.join(&protocol_name);

    output::header("WebUI Build");
    output::field("App", &app.display());
    output::field("Entry", &args.app_args.entry);
    output::field("Output", &protocol_path.display());
    output::field("CSS", &args.app_args.css);
    output::field("DOM", &args.app_args.dom);
    if let Some(ref plugin_name) = args.app_args.plugin {
        output::field("Plugin", plugin_name);
    }
    if !args.app_args.components.is_empty() {
        output::field("Components", &args.app_args.components.join(", "));
    }
    if !args.emit_component_assets.is_empty() {
        output::field("Component assets", &args.emit_component_assets.join(", "));
    }
    if args.modules_out.is_some() || !args.emit_component_assets.is_empty() {
        output::field("Generated modules", &modules_out.display());
    }
    if let Some(ref metafile) = metafile {
        output::field("Metafile", &metafile.display());
    }
    if let Some(ref theme) = args.theme {
        output::field("Theme", theme);
    }
    if let Some(ref asset_base) = args.app_args.asset_base {
        output::field("Asset base", asset_base);
    }
    eprintln!();

    let js_ssr_plugin = args
        .emit_js_ssr
        .then(|| resolve_js_ssr_plugin(args.app_args.plugin))
        .transpose()?;
    let js_ssr_names = args
        .emit_js_ssr
        .then(|| js_ssr_output_names(&protocol_name));

    let mut build_options = args.app_args.to_build_options(&app)?;
    build_options.component_asset_roots = args.emit_component_assets.clone();
    build_options.metafile = metafile.is_some();
    build_options.modules_out = Some(modules_out.to_path_buf());
    build_options.protocol_shards = resolve_protocol_shard_options(args)?;
    build_options.theme = args
        .theme
        .as_deref()
        .map(|theme| load_theme(theme, &app))
        .transpose()?;
    let result = webui::build(build_options).with_context(|| "Build failed")?;
    let js_ssr_module = match js_ssr_plugin {
        Some(plugin) => Some(
            webui::JsSsrModule::from_bytes(
                &result.protocol_bytes,
                &webui::JsSsrOptions {
                    default_entry: args.app_args.entry.clone(),
                    plugin,
                },
            )
            .with_context(|| "Failed to emit AOT JS SSR module")?,
        ),
        None => None,
    };
    let js_client_output = result.js_client_output.as_ref();
    validate_output_file_names(
        &OutputValidation {
            out_dir: &out_dir,
            modules_out,
            protocol_name: &protocol_name,
            js_ssr_names: js_ssr_names.as_ref(),
            js_client_output,
            metafile: metafile.as_deref(),
        },
        &result,
    )?;

    fs::create_dir_all(&out_dir)
        .with_context(|| format!("Failed to create {}", out_dir.display()))?;
    fs::write(&protocol_path, &result.protocol_bytes)
        .with_context(|| format!("Failed to write {}", protocol_path.display()))?;
    if let Some(manifest) = result.i18n_manifest.as_ref() {
        manifest.write_to(&out_dir).with_context(|| {
            format!(
                "Failed to write {} to {}",
                webui::I18N_MANIFEST_FILE,
                out_dir.display()
            )
        })?;
    }
    if let (Some((module_name, decl_name)), Some(module)) = (&js_ssr_names, &js_ssr_module) {
        fs::write(out_dir.join(module_name), &module.code).with_context(|| {
            format!(
                "Failed to write {} to {}",
                Path::new(module_name).display(),
                out_dir.display()
            )
        })?;
        fs::write(out_dir.join(decl_name), &module.declaration).with_context(|| {
            format!(
                "Failed to write {} to {}",
                Path::new(decl_name).display(),
                out_dir.display()
            )
        })?;
    }
    if let Some(client_out) = js_client_output {
        webui::write_js_client_files(modules_out, client_out).with_context(|| {
            format!(
                "Failed to write AOT client modules to {}",
                modules_out.display()
            )
        })?;
    }
    for (name, content) in &result.css_files {
        fs::write(out_dir.join(name), content)
            .with_context(|| format!("Failed to write {name} to {}", out_dir.display()))?;
    }
    webui::write_lazy_packs(&out_dir, &result.lazy_pack_files)
        .with_context(|| "Failed to write lazy-region packs")?;
    if let Some(shards) = result.protocol_shards.as_ref() {
        webui::write_protocol_shards(&out_dir, shards)
            .with_context(|| "Failed to write route-split protocol shards")?;
    }
    let metafile_written = metafile.is_some() && result.metafile.is_some();
    let write_metafile = || -> Result<()> {
        match (&metafile, &result.metafile) {
            (Some(path), Some(content)) => super::metafile::write_atomic(path, content),
            _ => Ok(()),
        }
    };
    if result.component_asset_files.is_empty() && result.lazy_scripts_module.is_none() {
        write_metafile()?;
    } else {
        component_asset_output::publish_with(
            modules_out,
            &result.component_asset_files,
            result.lazy_scripts_module.as_slice(),
            write_metafile,
        )?;
    }
    let stats = result.stats;

    output::success(&format!(
        "Registered {} component{}",
        console::style(stats.component_count).bold(),
        if stats.component_count == 1 { "" } else { "s" }
    ));

    output::success(&format!(
        "Parsed {} ({} fragment{})",
        console::style(&args.app_args.entry).bold(),
        console::style(stats.fragment_count).bold(),
        if stats.fragment_count == 1 { "" } else { "s" }
    ));

    if stats.token_count > 0 {
        output::success(&format!(
            "Discovered {} CSS token{}",
            console::style(stats.token_count).bold(),
            if stats.token_count == 1 { "" } else { "s" }
        ));
    }

    if !result.component_asset_files.is_empty() {
        output::success(&format!(
            "Emitted {} component asset{}",
            console::style(result.component_asset_files.len()).bold(),
            if result.component_asset_files.len() == 1 {
                ""
            } else {
                "s"
            }
        ));
    }

    if !result.lazy_pack_files.is_empty() {
        output::success(&format!(
            "Emitted {} lazy pack{} to {}",
            console::style(result.lazy_pack_files.len()).bold(),
            if result.lazy_pack_files.len() == 1 {
                ""
            } else {
                "s"
            },
            console::style(webui::PACK_OUTPUT_DIR).bold()
        ));
    }

    if let Some(module) = &result.lazy_scripts_module {
        let supporting = module.files().count().saturating_sub(1);
        output::success(&format!(
            "Wrote {} and {} supporting files to {}",
            console::style(&module.file_name).bold(),
            console::style(supporting).bold(),
            console::style(modules_out.display()).bold()
        ));
    }

    if let Some(shards) = result.protocol_shards.as_ref() {
        output::success(&format!(
            "Emitted protocol shell ({} B) + {} shard{} to {}",
            console::style(shards.shell.byte_length).bold(),
            console::style(shards.shards.len()).bold(),
            if shards.shards.len() == 1 { "" } else { "s" },
            console::style(&shards.out_dir).bold()
        ));
    }

    if metafile.is_some() && !metafile_written {
        output::hint("No component assets or lazy packs to report; the metafile was not written");
    }

    let files_written = 1
        + stats.css_file_count
        + result.component_asset_files.len()
        + result.lazy_pack_files.len()
        + result
            .lazy_scripts_module
            .iter()
            .map(|module| module.files().count())
            .sum::<usize>()
        + usize::from(metafile_written)
        + usize::from(result.i18n_manifest.is_some())
        + if js_ssr_names.is_some() { 2 } else { 0 }
        + js_client_output.map_or(0, |c| c.files.len());
    output::success(&format!(
        "Wrote {}",
        console::style(Path::new(&protocol_name).display()).bold()
    ));
    if result.i18n_manifest.is_some() {
        output::success(&format!(
            "Wrote {}",
            console::style(webui::I18N_MANIFEST_FILE).bold()
        ));
    }
    if let Some((module_name, decl_name)) = &js_ssr_names {
        output::success(&format!(
            "Wrote {} and {}",
            console::style(Path::new(module_name).display()).bold(),
            console::style(Path::new(decl_name).display()).bold()
        ));
    }
    if let Some(client_out) = js_client_output {
        output::success(&format!(
            "Wrote {} ({} split AOT client files) to {}",
            console::style(&client_out.entry).bold(),
            console::style(client_out.files.len()).bold(),
            console::style(modules_out.display()).bold()
        ));
    }

    for advisory in &result.warnings {
        output::warning_diagnostic(advisory);
    }

    output::finish(&format!(
        "Build complete ({} file{} written) {}",
        console::style(files_written).bold(),
        if files_written == 1 { "" } else { "s" },
        console::style(format!("in {:.0?}", stats.duration)).dim(),
    ));

    Ok(())
}

/// Standalone build function for testing without CLI args.
#[cfg(test)]
pub fn build(app: &std::path::Path, out: &std::path::Path, entry: &str) -> Result<()> {
    run(&BuildArgs {
        app_args: AppArgs {
            app: app.to_path_buf(),
            entry: entry.to_string(),
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: None,
            components: Vec::new(),
            projection_manifests: Vec::new(),
            asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
            asset_base: None,
            component_modules: Vec::new(),
            legal_comments: LegalComments::Inline,

            minify: false,
            keep_client_templates: false,
        },
        out: out.to_path_buf(),
        emit_component_assets: Vec::new(),
        modules_out: None,
        metafile: None,
        theme: None,
        emit_js_ssr: false,
        protocol_shards: None,
        protocol_shard_config: None,
        protocol_shards_dir: None,
    })
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;
    use webui_protocol::web_ui_fragment::Fragment;
    use webui_protocol::WebUIProtocol;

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

    fn component_payload_path(output: &Path, tag: &str) -> PathBuf {
        let prefix = format!("{tag}.");
        fs::read_dir(output.join("components"))
            .unwrap()
            .find_map(|entry| {
                let path = entry.unwrap().path();
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(&prefix))
                    .then_some(path)
            })
            .unwrap()
    }

    #[test]
    fn test_build_with_component_css() {
        let app_dir = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            ("my-card.html", "<div>content</div>"),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let out_dir = TempDir::new().unwrap();

        build(app_dir.path(), out_dir.path(), "index.html").unwrap();

        assert!(out_dir.path().join("protocol.bin").exists());
        let css_path = out_dir.path().join("my-card.css");
        assert!(css_path.exists());
        let css = fs::read_to_string(&css_path).unwrap();
        assert!(css.contains("color: red"));
    }

    #[test]
    fn test_build_with_inline_css_skips_css_files() {
        let app_dir = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let out_dir = TempDir::new().unwrap();

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Style,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        assert!(out_dir.path().join("protocol.bin").exists());
        // Inline mode should NOT write external CSS files
        assert!(!out_dir.path().join("my-card.css").exists());
    }

    fn asset_base_build_args(app: &Path, out: &Path, asset_base: &str) -> BuildArgs {
        BuildArgs {
            app_args: AppArgs {
                app: app.to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: Some(asset_base.to_string()),
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out.to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        }
    }

    #[test]
    fn test_build_stores_the_asset_base_and_keeps_output_paths_relative() {
        let app_dir = create_app_dir(&[
            ("index.html", "<my-card>Hello</my-card>"),
            (
                "my-card.html",
                r#"<p>Card</p><if condition="open" lazy><p>Details</p></if>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let out_dir = TempDir::new().unwrap();

        run(&asset_base_build_args(
            app_dir.path(),
            out_dir.path(),
            "https://cdn.example.com/b123/",
        ))
        .unwrap();

        let bytes = fs::read(out_dir.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert_eq!(protocol.asset_base, "https://cdn.example.com/b123/");
        assert_eq!(protocol.components["my-card"].css_href, "my-card.css");
        assert!(out_dir.path().join("my-card.css").exists());
        assert!(protocol.components["my-card"].has_client_template);
        let aot_card =
            fs::read_to_string(out_dir.path().join("aot/components/my-card.client.mjs")).unwrap();
        assert!(aot_card.contains("../lazy/my-card-lazy-0.client.mjs"));
        assert!(!aot_card.contains("cdn.example.com"));

        let error = run(&asset_base_build_args(
            app_dir.path(),
            out_dir.path(),
            "https://cdn.example.com/b123",
        ))
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("invalid asset base"),
            "{error:#}"
        );
    }

    #[test]
    fn test_build_emits_static_component_assets() {
        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", r#"<div w-ref="{slot}"></div>"#),
            (
                "mail-thread.html",
                r#"<if condition="hasMessages"><mail-message title="{{title}}"></mail-message></if>"#,
            ),
            ("mail-thread.ts", "export {};"),
            ("mail-message.html", "<p>{{title}}</p>"),
            ("mail-message.ts", "export {};"),
        ]);
        let out_dir = TempDir::new().unwrap();
        let asset_dir = TempDir::new().unwrap();

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: vec!["mail-thread".to_string()],
            modules_out: Some(asset_dir.path().to_path_buf()),
            metafile: Some(out_dir.path().join("component-assets.meta.json")),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        let asset_path = asset_dir.path().join("mail-thread.webui.js");
        assert!(asset_path.exists());
        assert!(!out_dir.path().join("mail-thread.webui.js").exists());

        let bytes = fs::read(out_dir.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();
        let index_fragments = &protocol.fragments["index.html"].fragments;
        assert!(
            !index_fragments.iter().any(|fragment| matches!(
                fragment.fragment.as_ref(),
                Some(Fragment::Component(component)) if component.fragment_id == "mail-thread"
            )),
            "mail-thread must not be reachable from the SSR entry fragment"
        );

        let asset = fs::read_to_string(asset_path).unwrap();
        assert!(asset.contains(r#""type":"webui-component-asset""#));
        assert!(asset.contains(r#""version":4"#));
        assert!(asset.contains(r#""componentStyles":{"version":1"#));
        assert!(asset.contains(r#""root":"mail-thread""#));
        assert!(!asset.contains(r#""plugin""#));
        assert!(!asset.contains(r#""inventory""#));
        assert!(!asset.contains(r#""components":"#));
        let message_path = component_payload_path(asset_dir.path(), "mail-message");
        let thread_path = component_payload_path(asset_dir.path(), "mail-thread");
        assert!(asset.contains(message_path.file_name().unwrap().to_str().unwrap()));
        assert!(asset.contains(thread_path.file_name().unwrap().to_str().unwrap()));
        assert!(!asset.contains(r#""templates":{"mail-message":"#));
        assert!(asset.contains("export default asset;"));
        let thread = fs::read_to_string(thread_path).unwrap();
        assert!(thread.contains(r#""c":[[["#));
        assert!(!thread.contains("templateFunctions"));

        let metafile =
            fs::read_to_string(out_dir.path().join("component-assets.meta.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&metafile).unwrap();
        assert!(value["outputs"].get("mail-thread.webui.js").is_some());
    }

    #[test]
    fn test_build_namespaces_component_payloads_from_root_entries() {
        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("component-mail-card.html", "<mail-card></mail-card>"),
            ("mail-card.html", "<p>Card</p>"),
        ]);
        let out_dir = TempDir::new().unwrap();
        let asset_dir = TempDir::new().unwrap();
        let metafile = out_dir.path().join("component-assets.meta.json");

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: vec!["component-mail-card".to_string()],
            modules_out: Some(asset_dir.path().to_path_buf()),
            metafile: Some(metafile.clone()),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        let root =
            fs::read_to_string(asset_dir.path().join("component-mail-card.webui.js")).unwrap();
        let card_path = component_payload_path(asset_dir.path(), "mail-card");
        let root_payload_path = component_payload_path(asset_dir.path(), "component-mail-card");
        assert!(root.contains(card_path.file_name().unwrap().to_str().unwrap()));
        assert!(root.contains(root_payload_path.file_name().unwrap().to_str().unwrap()));

        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(metafile).unwrap()).unwrap();
        assert!(value["outputs"]
            .get("component-mail-card.webui.js")
            .is_some());
        let card_output = format!(
            "components/{}",
            card_path.file_name().unwrap().to_string_lossy()
        );
        assert!(value["outputs"].get(&card_output).is_some());
    }

    #[test]
    fn test_build_rejects_duplicate_component_assets_before_writing() {
        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("mail-thread.html", "<p>Mail</p>"),
        ]);
        let out_dir = TempDir::new().unwrap();

        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: vec!["mail-thread".to_string(), "mail-thread".to_string()],
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        assert!(result.is_err());
        assert!(!out_dir.path().join("protocol.bin").exists());
    }

    #[test]
    fn test_build_rejects_metafile_output_collision_before_writing() {
        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
        ]);
        let out_dir = TempDir::new().unwrap();
        let collision = out_dir.path().join("lazy-panel.webui.js");

        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: vec!["lazy-panel".to_string()],
            modules_out: None,
            metafile: Some(collision.clone()),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        assert!(result.is_err());
        assert!(!out_dir.path().join("protocol.bin").exists());
        assert!(!collision.exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_build_rejects_metafile_collision_through_output_symlink() {
        use std::os::unix::fs::symlink;

        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
        ]);
        let root = TempDir::new().unwrap();
        let real_out = root.path().join("dist");
        let linked_out = root.path().join("dist-link");
        fs::create_dir(&real_out).unwrap();
        symlink(&real_out, &linked_out).unwrap();

        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: linked_out,
            emit_component_assets: vec!["lazy-panel".to_string()],
            modules_out: None,
            metafile: Some(real_out.join("protocol.bin")),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        assert!(result.is_err());
        assert!(!real_out.join("protocol.bin").exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_build_resolves_parent_segments_after_symlinks_for_collisions() {
        use std::os::unix::fs::symlink;

        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
        ]);
        let root = TempDir::new().unwrap();
        let target = root.path().join("target");
        let nested = target.join("nested");
        let linked = root.path().join("linked");
        fs::create_dir_all(&nested).unwrap();
        symlink(&nested, &linked).unwrap();

        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: linked.join(".."),
            emit_component_assets: vec!["lazy-panel".to_string()],
            modules_out: None,
            metafile: Some(target.join("protocol.bin")),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        assert!(result.is_err());
        assert!(!target.join("protocol.bin").exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_build_resolves_dangling_output_symlinks_for_collisions() {
        use std::os::unix::fs::symlink;

        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
        ]);
        let root = TempDir::new().unwrap();
        let out = root.path().join("dist");
        let metafile_alias = root.path().join("metafile-alias");
        fs::create_dir(&out).unwrap();
        symlink(out.join("protocol.bin"), &metafile_alias).unwrap();

        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out,
            emit_component_assets: vec!["lazy-panel".to_string()],
            modules_out: None,
            metafile: Some(metafile_alias),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        assert!(result.is_err());
    }

    #[test]
    fn test_build_rejects_metafile_collision_through_hard_link() {
        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Lazy</p>"),
        ]);
        let root = TempDir::new().unwrap();
        let out = root.path().join("dist");
        let protocol = out.join("protocol.bin");
        let metafile = root.path().join("component-assets.meta.json");
        fs::create_dir(&out).unwrap();
        fs::write(&protocol, "original protocol").unwrap();
        fs::hard_link(&protocol, &metafile).unwrap();

        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out,
            emit_component_assets: vec!["lazy-panel".to_string()],
            modules_out: None,
            metafile: Some(metafile),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(protocol).unwrap(), "original protocol");
    }

    #[test]
    fn test_build_skips_metafile_without_component_assets_or_lazy_packs() {
        let app_dir = create_app_dir(&[("index.html", "<p>Entry</p>")]);
        let out_dir = TempDir::new().unwrap();

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: Some(out_dir.path().join("meta.json")),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        assert!(out_dir.path().join("protocol.bin").exists());
        assert!(!out_dir.path().join("meta.json").exists());
        assert!(!out_dir.path().join(webui::LAZY_SCRIPTS_MODULE).exists());
        assert!(!out_dir
            .path()
            .join(webui::LAZY_SCRIPTS_DECLARATION)
            .exists());
    }

    fn lazy_build_args(app: &Path, out: &Path) -> BuildArgs {
        BuildArgs {
            app_args: AppArgs {
                app: app.to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out.to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        }
    }

    fn lazy_app() -> TempDir {
        create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><app-shell></app-shell></body></html>",
            ),
            (
                "app-shell.html",
                r#"<if condition="open" lazy="idle"><settings-panel></settings-panel></if>"#,
            ),
            ("settings-panel/settings-panel.html", "<p>Settings</p>"),
            ("settings-panel/settings-panel.ts", "export {};"),
            ("settings-panel/settings-panel.css", "p { margin: 0; }"),
        ])
    }

    #[test]
    fn test_build_writes_lazy_scripts_module_beside_the_output_by_default() {
        let app_dir = lazy_app();
        let out_dir = TempDir::new().unwrap();
        run(&lazy_build_args(app_dir.path(), out_dir.path())).unwrap();

        let module_path = out_dir.path().join(webui::LAZY_SCRIPTS_MODULE);
        let module = fs::read_to_string(&module_path).unwrap();
        assert!(module.contains("_rls({"));
        assert!(!out_dir.path().join("lazy-regions.webui.js").exists());
        let (_, import) = module
            .split_once("\"settings-panel\": () => import(\"")
            .unwrap();
        let (specifier, _) = import.split_once('"').unwrap();
        // Relative to the output directory, with `/` separators on every platform.
        assert!(specifier.starts_with("../"), "{specifier}");
        assert!(
            specifier.ends_with("/settings-panel/settings-panel.ts"),
            "{specifier}"
        );
        assert!(!specifier.contains('\\'), "{specifier}");

        let modified = fs::metadata(&module_path).unwrap().modified().unwrap();
        let declaration_path = out_dir.path().join(webui::LAZY_SCRIPTS_DECLARATION);
        assert_eq!(
            fs::read_to_string(&declaration_path).unwrap(),
            webui_handler::lazy_packs::LAZY_SCRIPTS_DECLARATION_SOURCE
        );
        let declared = fs::metadata(&declaration_path).unwrap().modified().unwrap();
        run(&lazy_build_args(app_dir.path(), out_dir.path())).unwrap();
        assert_eq!(
            fs::metadata(&module_path).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(
            fs::metadata(&declaration_path).unwrap().modified().unwrap(),
            declared
        );
    }

    #[test]
    fn test_build_writes_lazy_scripts_module_and_pack_report_to_requested_paths() {
        let app_dir = lazy_app();
        let out_dir = TempDir::new().unwrap();
        let modules_dir = app_dir.path().join(".webui");
        let metafile = out_dir.path().join("build.meta.json");
        let mut args = lazy_build_args(app_dir.path(), out_dir.path());
        args.modules_out = Some(modules_dir.clone());
        args.metafile = Some(metafile.clone());
        args.app_args.component_modules = vec![(
            "settings-panel".to_string(),
            "@contoso/settings/panel.js".to_string(),
        )];
        run(&args).unwrap();

        assert!(!out_dir.path().join(webui::LAZY_SCRIPTS_MODULE).exists());
        assert!(!out_dir
            .path()
            .join(webui::LAZY_SCRIPTS_DECLARATION)
            .exists());
        assert!(modules_dir.join(webui::LAZY_SCRIPTS_DECLARATION).is_file());
        let module = fs::read_to_string(modules_dir.join(webui::LAZY_SCRIPTS_MODULE)).unwrap();
        assert!(
            module.contains(r#""settings-panel": () => import("@contoso/settings/panel.js"),"#),
            "{module}"
        );

        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&metafile).unwrap()).unwrap();
        assert_eq!(report["inputs"], serde_json::json!({}));
        let packs = report["lazyPacks"].as_array().unwrap();
        assert_eq!(packs.len(), 1);
        let pack = &packs[0];
        assert_eq!(pack["region"], "app-shell::lazy:@0");
        assert_eq!(pack["owner"], "app-shell");
        assert_eq!(pack["trigger"], "idle");
        assert_eq!(
            pack["scripts"],
            serde_json::json!(["@contoso/settings/panel.js"])
        );
        let path = pack["path"].as_str().unwrap();
        let written = fs::read(out_dir.path().join(path)).unwrap();
        assert_eq!(pack["bytes"], written.len());
        assert!(pack["brotliBytes"].as_u64().unwrap() > 0);
        assert!(path.contains(pack["hash"].as_str().unwrap()));
        // Everything a region loads besides its scripts is in the build output.
        assert_eq!(
            pack["stylesheets"],
            serde_json::json!(["settings-panel.css"])
        );
        assert!(out_dir.path().join("settings-panel.css").is_file());
    }

    #[test]
    fn modules_out_replaces_component_assets_out_and_metafile_stands_alone() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            build: BuildArgs,
        }

        let parsed = Cli::try_parse_from([
            "webui",
            "./src",
            "--out",
            "./dist",
            "--modules-out",
            "./.webui",
            "--metafile",
            "./dist/meta.json",
        ])
        .unwrap();
        assert_eq!(parsed.build.modules_out, Some(PathBuf::from("./.webui")));
        assert_eq!(
            parsed.build.metafile,
            Some(PathBuf::from("./dist/meta.json"))
        );
        assert!(Cli::try_parse_from([
            "webui",
            "./src",
            "--out",
            "./dist",
            "--component-assets-out",
            "./.webui",
        ])
        .is_err());
    }

    #[test]
    fn test_build_rejects_fast_component_assets() {
        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("fast-card.html", "<p>{{title}}</p>"),
        ]);
        let out_dir = TempDir::new().unwrap();

        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::FastV3),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: vec!["fast-card".to_string()],
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        let error = result.unwrap_err();
        assert!(format!("{error:#}").contains("component assets require --plugin webui"));
        assert!(!out_dir.path().join("fast-card.webui.js").exists());
    }

    #[test]
    fn test_build_keeps_component_input_filenames_stable() {
        let app_dir = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("mail-thread.html", "<p>{{title}}</p>"),
            ("mail-thread.ts", "export {};"),
        ]);
        let out_dir = TempDir::new().unwrap();

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: "[name]-[hash].[ext]".to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: vec!["mail-thread".to_string()],
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        let asset_names: Vec<String> = fs::read_dir(out_dir.path())
            .unwrap()
            .filter_map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.ends_with(".webui.js") {
                    Some(name.into_owned())
                } else {
                    None
                }
            })
            .collect();

        assert_eq!(asset_names, ["mail-thread.webui.js"]);
        assert!(component_payload_path(out_dir.path(), "mail-thread").is_file());
    }

    #[test]
    fn test_build_missing_index_html() {
        let app_dir = create_app_dir(&[("other.html", "<h1>Not index</h1>")]);
        let out_dir = TempDir::new().unwrap();

        let result = build(app_dir.path(), out_dir.path(), "index.html");
        assert!(result.is_err());
        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("Failed to read"));
    }

    #[test]
    fn test_build_missing_app_folder() {
        let out_dir = TempDir::new().unwrap();
        let result = build(Path::new("/nonexistent/path"), out_dir.path(), "index.html");
        assert!(result.is_err());
    }

    #[test]
    fn test_build_creates_output_dir() {
        let app_dir = create_app_dir(&[("index.html", "<h1>Hello</h1>")]);
        let out_dir = TempDir::new().unwrap();
        let nested_out = out_dir.path().join("nested").join("output");

        build(app_dir.path(), &nested_out, "index.html").unwrap();

        assert!(nested_out.join("protocol.bin").exists());
    }

    #[test]
    fn test_build_hello_world_example() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let app_dir = manifest_dir.join("../../examples/app/hello-world/src");
        let out_dir = TempDir::new().unwrap();

        build(&app_dir, out_dir.path(), "index.html").unwrap();

        let bytes = fs::read(out_dir.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();
        let index = &protocol.fragments["index.html"].fragments;

        assert!(index
            .iter()
            .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::ForLoop(fl)) if fl.collection == "people")));
        assert!(index
            .iter()
            .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::IfCond(_)))));
        assert!(index.iter().any(
            |f| matches!(f.fragment.as_ref(), Some(Fragment::Signal(s)) if s.value == "raw_description" && s.raw)
        ));
    }

    #[test]
    fn test_build_custom_entry_file() {
        let app_dir = create_app_dir(&[("page.html", "<h1>Custom Entry</h1>")]);
        let out_dir = TempDir::new().unwrap();

        build(app_dir.path(), out_dir.path(), "page.html").unwrap();

        let bytes = fs::read(out_dir.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert!(protocol.fragments.contains_key("page.html"));
        assert!(!protocol.fragments.contains_key("index.html"));
    }

    #[test]
    fn test_build_with_components_local_path() {
        // App directory with an entry that uses an external component
        let app_dir = create_app_dir(&[("index.html", "<ext-card>Hello</ext-card>")]);

        // External component directory (separate from app)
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

        let out_dir = TempDir::new().unwrap();
        let ext_path = ext_dir.path().to_string_lossy().to_string();

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: vec![ext_path],
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        // protocol.bin should exist
        assert!(out_dir.path().join("protocol.bin").exists());
        // External component CSS should be emitted
        let css_path = out_dir.path().join("ext-card.css");
        assert!(css_path.exists());
        let css = fs::read_to_string(&css_path).unwrap();
        assert!(css.contains("border"));
    }

    #[test]
    fn test_build_with_components_npm_package() {
        // Create a mock project with node_modules alongside app dir
        let project_dir = TempDir::new().unwrap();
        let nm = project_dir.path().join("node_modules");
        let pkg_dir = nm.join("test-widget");
        fs::create_dir_all(pkg_dir.join("components")).unwrap();

        // Create the npm package files
        fs::write(
            pkg_dir.join("components/test-widget.html"),
            r#"<template shadowrootmode="open"><button><slot></slot></button></template>"#,
        )
        .unwrap();
        fs::write(
            pkg_dir.join("components/test-widget.css"),
            ".btn { padding: 4px; }",
        )
        .unwrap();

        let pkg_json = serde_json::json!({
            "name": "test-widget",
            "version": "1.0.0"
        });
        fs::write(
            pkg_dir.join("package.json"),
            serde_json::to_string(&pkg_json).unwrap(),
        )
        .unwrap();

        // Create app directory under project_dir (node_modules found via upward walk)
        let app_dir = project_dir.path().join("src");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(
            app_dir.join("index.html"),
            "<test-widget>Click me</test-widget>",
        )
        .unwrap();

        let out_dir = TempDir::new().unwrap();

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir,
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: vec!["test-widget".to_string()],
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        assert!(out_dir.path().join("protocol.bin").exists());
        let css_path = out_dir.path().join("test-widget.css");
        assert!(css_path.exists());
        let css = fs::read_to_string(&css_path).unwrap();
        assert!(css.contains("padding"));
    }

    #[test]
    fn test_build_with_components_npm_scoped() {
        // Create a mock scoped npm package
        let project_dir = TempDir::new().unwrap();
        let nm = project_dir.path().join("node_modules");
        let scope_dir = nm.join("@myui");
        fs::create_dir_all(&scope_dir).unwrap();

        // Create two sub-packages under the scope
        for (sub, tag, html) in &[
            (
                "btn",
                "myui-btn",
                r#"<template shadowrootmode="open"><button><slot></slot></button></template>"#,
            ),
            (
                "txt",
                "myui-txt",
                r#"<template shadowrootmode="open"><span><slot></slot></span></template>"#,
            ),
        ] {
            let pkg_dir = scope_dir.join(sub);
            fs::create_dir_all(pkg_dir.join("components")).unwrap();

            fs::write(pkg_dir.join("components").join(format!("{tag}.html")), html).unwrap();

            let pkg_json = serde_json::json!({
                "name": format!("@myui/{sub}"),
                "version": "1.0.0"
            });
            fs::write(
                pkg_dir.join("package.json"),
                serde_json::to_string(&pkg_json).unwrap(),
            )
            .unwrap();
        }

        // App under project_dir
        let app_dir = project_dir.path().join("src");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(
            app_dir.join("index.html"),
            "<myui-btn>Go</myui-btn><myui-txt>Hi</myui-txt>",
        )
        .unwrap();

        let out_dir = TempDir::new().unwrap();

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir,
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: vec!["@myui".to_string()],
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        let bytes = fs::read(out_dir.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert!(protocol.fragments.contains_key("myui-btn"));
        assert!(protocol.fragments.contains_key("myui-txt"));
    }

    #[test]
    fn test_build_protocol_includes_tokens_from_components() {
        let app_dir = create_app_dir(&[
            ("index.html", "<my-btn></my-btn>"),
            ("my-btn.html", "<button>Button</button>"),
            (
                "my-btn.css",
                ".btn { color: var(--text-color); padding: var(--spacing-m); }",
            ),
        ]);
        let out_dir = TempDir::new().unwrap();

        build(app_dir.path(), out_dir.path(), "index.html").unwrap();

        let bytes = fs::read(out_dir.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();

        assert_eq!(protocol.tokens, vec!["spacing-m", "text-color"]);
    }

    #[test]
    fn test_build_theme_missing_token_fails() {
        let app_dir = create_app_dir(&[
            ("index.html", "<my-btn></my-btn>"),
            (
                "my-btn.html",
                r#"<template shadowrootmode="open"><button><slot></slot></button></template>"#,
            ),
            (
                "my-btn.css",
                ":host { --token-a: red; --foo-bar: var(--token-a, var(--token-b, var(--token-c))); }",
            ),
            ("theme.json", r#"{"themes":{"light":{"token-b":"green"}}}"#),
        ]);
        let out_dir = TempDir::new().unwrap();
        let result = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: Some(
                app_dir
                    .path()
                    .join("theme.json")
                    .to_string_lossy()
                    .to_string(),
            ),
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        });

        let err = result.expect_err("missing theme token must fail");
        let message = format!("{err:#}");
        assert!(message.contains("missing-theme-token"), "msg: {message}");
        assert!(message.contains("--token-c"), "msg: {message}");
        assert!(!out_dir.path().join("protocol.bin").exists());
    }

    #[test]
    fn test_build_custom_protocol_name() {
        let app_dir = create_app_dir(&[
            ("index.html", "<my-card>Hi</my-card>"),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
            ),
            ("my-card.css", ".card { color: red; }"),
        ]);
        let out_dir = TempDir::new().unwrap();
        let custom_path = out_dir.path().join("app1.bin");

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            out: custom_path.clone(),
            emit_component_assets: Vec::new(),
            modules_out: None,
            metafile: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        // Protocol is written under the requested filename, not protocol.bin.
        assert!(custom_path.exists());
        assert!(!out_dir.path().join("protocol.bin").exists());

        // The bytes are a valid protocol.
        let bytes = fs::read(&custom_path).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert!(protocol.fragments.contains_key("index.html"));

        // CSS files are emitted next to the renamed protocol.
        assert!(out_dir.path().join("my-card.css").exists());
    }

    #[test]
    fn test_resolve_out_bin_file_no_parent() {
        let (dir, name) = resolve_out(Path::new("app1.bin"));
        assert_eq!(dir, PathBuf::from("."));
        assert_eq!(name, "app1.bin");
    }

    #[test]
    fn test_build_protocol_excludes_entry_defined_tokens() {
        let html = r#"<style>
            :root { --text-color: #333; --spacing-m: 12px; }
            body { color: var(--text-color); }
        </style>
        <my-btn></my-btn>"#;
        let app_dir = create_app_dir(&[
            ("index.html", html),
            ("my-btn.html", "<button>Button</button>"),
            (
                "my-btn.css",
                ".btn { color: var(--text-color); margin: var(--spacing-m); }",
            ),
        ]);
        let out_dir = TempDir::new().unwrap();

        build(app_dir.path(), out_dir.path(), "index.html").unwrap();

        let bytes = fs::read(out_dir.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&bytes).unwrap();

        // Both tokens are defined in entry :root — should not be in protocol
        assert!(
            protocol.tokens.is_empty(),
            "Entry-defined tokens should be excluded: {:?}",
            protocol.tokens
        );
    }

    #[test]
    fn test_build_minify_flag_minifies_component_css_and_inline_styles() {
        let app_dir = create_app_dir(&[
            (
                "index.html",
                "<html><head><style>/* strip */ body { margin: 0px 0.5rem; }</style></head><body><my-card>Hi</my-card></body></html>",
            ),
            (
                "my-card.html",
                r#"<template shadowrootmode="open"><div class="card"><slot></slot></div></template>"#,
            ),
            (
                "my-card.css",
                "/*! @license MIT */\n/* drop */\n:host([size=\"small\"]) {\n  padding: 0px 0.5rem;\n  color: #aabbcc;\n}\n",
            ),
        ]);

        // Link mode with hashed filename
        let link_out = TempDir::new().unwrap();
        let link_args = BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: "[name]-[hash].[ext]".to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,
                minify: true,
                keep_client_templates: false,
            },
            out: link_out.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            metafile: None,
            modules_out: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        };
        execute(&link_args).unwrap();

        let protocol_bytes = fs::read(link_out.path().join("protocol.bin")).unwrap();
        let protocol = WebUIProtocol::from_bytes(&protocol_bytes).unwrap();
        let href = &protocol.components.get("my-card").unwrap().css_href;
        assert!(href.starts_with("my-card-") && href.ends_with(".css"));
        let emitted_css = fs::read_to_string(link_out.path().join(href)).unwrap();
        assert_eq!(
            emitted_css,
            "/*! @license MIT */:host([size=small]){color:#abc;padding:0 .5rem}"
        );
        let entry_raw: String = protocol
            .fragments
            .get("index.html")
            .unwrap()
            .fragments
            .iter()
            .filter_map(|f| match &f.fragment {
                Some(webui_protocol::web_ui_fragment::Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            entry_raw.contains("<style>body{margin:0 .5rem}</style>"),
            "expected minified inline style in protocol: {entry_raw}"
        );

        // Style mode with LegalComments::None
        let style_out = TempDir::new().unwrap();
        let style_args = BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Style,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::None,
                minify: true,
                keep_client_templates: false,
            },
            out: style_out.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            metafile: None,
            modules_out: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        };
        execute(&style_args).unwrap();
        let style_proto =
            WebUIProtocol::from_bytes(&fs::read(style_out.path().join("protocol.bin")).unwrap())
                .unwrap();
        assert_eq!(
            style_proto.components.get("my-card").unwrap().css,
            ":host([size=small]){color:#abc;padding:0 .5rem}"
        );

        // Module mode
        let module_out = TempDir::new().unwrap();
        let module_args = BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Module,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: None,
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::None,
                minify: true,
                keep_client_templates: false,
            },
            out: module_out.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            metafile: None,
            modules_out: None,
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        };
        execute(&module_args).unwrap();
        let module_proto =
            WebUIProtocol::from_bytes(&fs::read(module_out.path().join("protocol.bin")).unwrap())
                .unwrap();
        assert_eq!(
            module_proto.components.get("my-card").unwrap().css,
            ":host([size=small]){color:#abc;padding:0 .5rem}"
        );
    }

    #[test]
    fn test_build_emit_js_ssr_writes_esm_and_declaration() {
        let app_dir = create_app_dir(&[
            (
                "index.html",
                "<!DOCTYPE html><html><head><title>{{title}}</title></head><body><my-card label=\"{{label}}\"></my-card></body></html>",
            ),
            ("my-card.html", "<div class=\"card\">{{label}}</div>"),
            ("my-card.css", ".card { color: blue; }"),
        ]);
        let out_dir = TempDir::new().unwrap();

        let args = BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Style,
                dom: DomStrategy::Light,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,
                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            metafile: None,
            modules_out: None,
            theme: None,
            emit_js_ssr: true,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        };
        run(&args).unwrap();

        let mjs_path = out_dir.path().join("protocol.ssr.mjs");
        let dmts_path = out_dir.path().join("protocol.ssr.d.mts");
        assert!(mjs_path.exists());
        assert!(dmts_path.exists());
        assert!(!out_dir.path().join("protocol.ssr.d.ts").exists());
        let mjs = fs::read_to_string(&mjs_path).unwrap();
        assert!(mjs.contains("export function render("));
        assert!(mjs.contains("export function streamResponse("));
        assert!(mjs.contains("export function renderPartial("));
        assert!(!mjs.contains("new Function("));
        assert!(!mjs.contains("eval("));
        assert!(!mjs.contains("prepareLocalePack"));
        assert!(!fs::read_to_string(&dmts_path).unwrap().contains("Locale"));

        // Custom .bin output path derives matching .ssr.mjs/.ssr.d.mts stem.
        let custom_out = TempDir::new().unwrap();
        let custom_args = BuildArgs {
            out: custom_out.path().join("custom-app.bin"),
            ..args
        };
        run(&custom_args).unwrap();
        assert!(custom_out.path().join("custom-app.bin").exists());
        assert!(custom_out.path().join("custom-app.ssr.mjs").exists());
        assert!(custom_out.path().join("custom-app.ssr.d.mts").exists());
        assert!(!custom_out.path().join("custom-app.ssr.d.ts").exists());

        // Verify TypeScript resolves both default and custom `.ssr.mjs` imports under strict NodeNext.
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        let tsc_script = workspace_root.join("packages/webui/node_modules/typescript/bin/tsc");
        assert!(
            tsc_script.exists(),
            "workspace TypeScript compiler missing at {}",
            tsc_script.display()
        );
        let ts_check_dir = TempDir::new().unwrap();
        fs::copy(
            out_dir.path().join("protocol.ssr.mjs"),
            ts_check_dir.path().join("protocol.ssr.mjs"),
        )
        .unwrap();
        fs::copy(
            out_dir.path().join("protocol.ssr.d.mts"),
            ts_check_dir.path().join("protocol.ssr.d.mts"),
        )
        .unwrap();
        fs::copy(
            custom_out.path().join("custom-app.ssr.mjs"),
            ts_check_dir.path().join("custom-app.ssr.mjs"),
        )
        .unwrap();
        fs::copy(
            custom_out.path().join("custom-app.ssr.d.mts"),
            ts_check_dir.path().join("custom-app.ssr.d.mts"),
        )
        .unwrap();
        fs::write(
            app_dir.path().join("index.html"),
            "<html><head></head><body>{{@hello name}}</body></html>",
        )
        .unwrap();
        run(&BuildArgs {
            out: ts_check_dir.path().join("localized.bin"),
            ..custom_args
        })
        .unwrap();
        fs::copy(
            ts_check_dir.path().join("localized.ssr.d.mts"),
            ts_check_dir.path().join("other.ssr.d.mts"),
        )
        .unwrap();
        let linked = std::process::Command::new("node")
            .current_dir(ts_check_dir.path())
            .args([
                "--input-type=module",
                "--eval",
                r#"import * as plain from './protocol.ssr.mjs';
import { prepareLocalePack } from './localized.ssr.mjs';
import assert from 'node:assert/strict';
assert.equal('prepareLocalePack' in plain, false);
assert.equal(typeof prepareLocalePack, 'function');"#,
            ])
            .output()
            .expect("link emitted SSR modules");
        assert!(
            linked.status.success(),
            "ESM linking failed: {}",
            String::from_utf8_lossy(&linked.stderr)
        );
        fs::write(
            ts_check_dir.path().join("package.json"),
            r#"{"type":"module"}"#,
        )
        .unwrap();
        fs::write(
            ts_check_dir.path().join("tsconfig.json"),
            r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "NodeNext",
    "moduleResolution": "NodeNext",
    "strict": true,
    "noEmit": true
  },
  "include": ["check.ts"]
}"#,
        )
        .unwrap();
        fs::write(
            ts_check_dir.path().join("check.ts"),
            r#"import {
  render,
  renderToBytes,
  streamResponse,
  renderPartial,
  tokens,
  type RenderOptions,
  type StreamOptions,
  type StreamStep,
  type StreamingSession,
} from "./protocol.ssr.mjs";
import { render as renderCustom } from "./custom-app.ssr.mjs";
import * as localized from "./localized.ssr.mjs";
import { prepareLocalePack, type PreparedLocalePack } from "./localized.ssr.mjs";
import { render as otherRender } from "./other.ssr.mjs";
// @ts-expect-error A plain module has no named locale preparation export.
import { prepareLocalePack as plainPrepare } from "./protocol.ssr.mjs";
// @ts-expect-error The private type brand has no corresponding runtime export.
import { preparedLocalePackBrand } from "./localized.ssr.mjs";

const opts: RenderOptions = { requestPath: "/", nonce: "n" };
const html: string = render({ msg: "hi" }, opts);
const bytes: Uint8Array = renderToBytes('{"msg":"hi"}', opts);
const streamOpts: StreamOptions = { entry: "index.html" };
const session: StreamingSession = streamResponse(streamOpts);
const step: StreamStep = session.start({ msg: "hi" });
const partial: string = renderPartial({ msg: "hi" }, "index.html", "/", "");
const toks: string[] = tokens();
const customHtml: string = renderCustom({ msg: "hi" });
void [html, bytes, step, partial, toks, customHtml];

const server = { id: "build", locale: "en", messages: [["Hello ", 0, "!"]] } as const;
const localePack: PreparedLocalePack = prepareLocalePack(server);
const request = { name: "Ada" };
localized.render(request, { localePack });
localized.renderToBytes(request, { localePack: prepareLocalePack(JSON.stringify(server)) });
localized.renderStreaming(request, chunk => void chunk, { localePack });
localized.streamResponse({ localePack }).start(request);
localized.renderPartial(request, undefined, "/", "", { localePack });
// @ts-expect-error Plain render options do not take a locale pack.
render(request, { localePack });
// @ts-expect-error Plain stream options do not take a locale pack.
streamResponse({ localePack });
// @ts-expect-error Plain partials do not have a locale parameter.
renderPartial(request, undefined, "/", "", { localePack });
// @ts-expect-error Localized options require a prepared handle, not the release input.
localized.render(request, { localePack: server });
// @ts-expect-error Each generated module owns its handle brand.
otherRender(request, { localePack });
// @ts-expect-error A localized render cannot omit options.
localized.render(request);
// @ts-expect-error Passing other render options does not replace localePack.
localized.renderToBytes(request, { nonce: "n" });
// @ts-expect-error One-shot streaming also requires a pack.
localized.renderStreaming(request, () => {});
// @ts-expect-error A streaming session must bind its locale at creation.
localized.streamResponse();
// @ts-expect-error Localized partials require the fifth argument.
localized.renderPartial(request, undefined, "/", "");
"#,
        )
        .unwrap();
        let tsc_out = std::process::Command::new("node")
            .arg(&tsc_script)
            .arg("--noEmit")
            .arg("-p")
            .arg(ts_check_dir.path().join("tsconfig.json"))
            .output()
            .expect("spawn node tsc");
        assert!(
            tsc_out.status.success(),
            "strict NodeNext tsc check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&tsc_out.stdout),
            String::from_utf8_lossy(&tsc_out.stderr)
        );
    }

    #[test]
    fn test_build_emit_js_ssr_rejects_unsupported_plugin() {
        let app_dir = create_app_dir(&[("index.html", "<div>{{msg}}</div>")]);
        let out_dir = TempDir::new().unwrap();
        let err = run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
                dom: DomStrategy::Shadow,
                css_bundle: false,
                plugin: Some(Plugin::FastV3),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,
                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().to_path_buf(),
            emit_component_assets: Vec::new(),
            metafile: None,
            modules_out: None,
            theme: None,
            emit_js_ssr: true,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap_err();
        assert!(
            err.to_string().contains("--emit-js-ssr"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_build_emit_js_client_writes_esm_and_declaration() {
        let app_dir = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            (
                "my-card.html",
                r#"<template><div class="card"><h1>{{title}}</h1><for each="item in items" key="{{item.id}}"><span>{{item.name}}</span></for></div></template>"#,
            ),
            ("my-card.ts", "export class MyCard {}"),
        ]);
        let out_dir = TempDir::new().unwrap();
        let modules_dir = out_dir.path().join("gen");

        run(&BuildArgs {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Style,
                dom: DomStrategy::Light,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                components: Vec::new(),
                projection_manifests: Vec::new(),
                asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                asset_base: None,
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,
                minify: false,
                keep_client_templates: false,
            },
            out: out_dir.path().join("app.bin"),
            emit_component_assets: Vec::new(),
            metafile: None,
            modules_out: Some(modules_dir.clone()),
            theme: None,
            emit_js_ssr: false,
            protocol_shards: None,
            protocol_shard_config: None,
            protocol_shards_dir: None,
        })
        .unwrap();

        let entry_mjs = modules_dir.join("aot/entry.client.mjs");
        let entry_dmts = modules_dir.join("aot/entry.client.d.mts");
        let comp_mjs = modules_dir.join("aot/components/my-card.client.mjs");
        let comp_dmts = modules_dir.join("aot/components/my-card.client.d.mts");
        assert!(
            entry_mjs.exists(),
            "expected aot/entry.client.mjs in --modules-out"
        );
        assert!(
            entry_dmts.exists(),
            "expected aot/entry.client.d.mts in --modules-out"
        );
        assert!(
            comp_mjs.exists(),
            "expected aot/components/my-card.client.mjs in --modules-out"
        );
        assert!(
            comp_dmts.exists(),
            "expected aot/components/my-card.client.d.mts in --modules-out"
        );
        let entry_code = fs::read_to_string(&entry_mjs).unwrap();
        assert!(entry_code.contains("_r1(\"my-card\""));
        assert!(entry_code.contains("export function registerAotClient()"));
        let comp_code = fs::read_to_string(&comp_mjs).unwrap();
        assert!(comp_code.contains("_o.name"));
        assert!(!comp_code.contains("eval("));
        let decl = fs::read_to_string(&entry_dmts).unwrap();
        assert!(decl.contains("export function registerAotClient(): void;"));
    }

    #[test]
    fn test_build_skips_js_client_without_webui_plugin() {
        let app_dir = create_app_dir(&[("index.html", "<div>{{msg}}</div>")]);
        for plugin in [None, Some(Plugin::FastV3)] {
            let out_dir = TempDir::new().unwrap();
            run(&BuildArgs {
                app_args: AppArgs {
                    app: app_dir.path().to_path_buf(),
                    entry: "index.html".to_string(),
                    css: CssStrategy::Link,
                    dom: DomStrategy::Shadow,
                    css_bundle: false,
                    plugin,
                    components: Vec::new(),
                    projection_manifests: Vec::new(),
                    asset_file_name_template: DEFAULT_ASSET_FILE_NAME_TEMPLATE.to_string(),
                    asset_base: None,
                    component_modules: Vec::new(),
                    legal_comments: LegalComments::Inline,
                    minify: false,
                    keep_client_templates: false,
                },
                out: out_dir.path().to_path_buf(),
                emit_component_assets: Vec::new(),
                metafile: None,
                modules_out: None,
                theme: None,
                emit_js_ssr: false,
                protocol_shards: None,
                protocol_shard_config: None,
                protocol_shards_dir: None,
            })
            .unwrap();
            assert!(
                !out_dir.path().join("aot").exists(),
                "expected no aot/ output for plugin {plugin:?}"
            );
        }
    }
}
