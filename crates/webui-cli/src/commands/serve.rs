// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

mod component_assets;
mod host;
mod streaming_api;

use actix_web::body::BoxBody;
use actix_web::dev::Service;
use actix_web::dev::{ServiceFactory, ServiceRequest, ServiceResponse};
use actix_web::{web, App, HttpRequest, HttpResponse, HttpServer};
use anyhow::{bail, Context, Result};
use clap::Args;
use expand_tilde::expand_tilde;
use futures_util::future::Either;
use mime_guess::from_path;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_stream::StreamExt;
use webui::streaming::StreamingWriter;
use webui::{Diagnostic, Protocol, WebUIHandler};

use super::build::output_paths;
use super::component_asset_output;
use super::metafile;
use webui_dev_server::shutdown::{self, Control, Mode};
use webui_dev_server::{spawn_watcher, sse_handler, LiveReload, WatchConfig};
use webui_handler::plugin::fast_v2::FastV2HydrationPlugin;
use webui_handler::plugin::fast_v3::FastV3HydrationPlugin;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{encode_safe, RenderOptions, ResponseWriter};
#[cfg(test)]
use webui_protocol::WebUIProtocol;

use super::common::*;
use crate::utils::error::CliError;
use crate::utils::output;
#[cfg(test)]
use metafile::temp_directory as metafile_temp_directory;
use metafile::write_atomic;

webui_handler::define_string_response_writer!(MemoryWriter, buf);

#[derive(Args)]
pub struct ServeArgs {
    #[command(flatten)]
    pub app_args: AppArgs,

    /// Nonzero port to bind the development server to
    #[arg(long, default_value_t = 3000, value_parser = clap::value_parser!(u16).range(1..))]
    pub port: u16,

    /// Additional exact Host authority to accept (repeatable). Use a hostname,
    /// or hostname:port when a reverse proxy forwards a different port.
    #[arg(long = "allowed-host", value_name = "HOST[:PORT]")]
    pub allowed_hosts: Vec<String>,

    /// Path to the JSON state file used for rendering
    #[arg(long)]
    pub state: Option<PathBuf>,

    /// Optional directory to serve static assets from at /*
    #[arg(long)]
    pub servedir: Option<PathBuf>,

    /// Enable file watching + HMR (disabled by default)
    #[arg(long)]
    pub watch: bool,

    /// Opt in to supervised shutdown with this grace period in seconds.
    /// A second stop request forces termination sooner.
    #[arg(long, value_name = "SECONDS")]
    pub shutdown_timeout: Option<NonZeroU64>,

    /// Port of the user's API server to proxy route requests to. Encoded path
    /// and query bytes are forwarded unchanged, except the entry route: `/` and
    /// `/index.html` both resolve backend state at `/` (query preserved).
    #[arg(long)]
    pub api_port: Option<u16>,

    /// Design token theme: a path to a JSON file or an npm package name
    /// (e.g., `@microsoft/webui-examples-theme`). Resolved from node_modules
    /// when the value doesn't point to a file on disk. Missing unresolved CSS
    /// tokens fail the build.
    #[arg(long)]
    pub theme: Option<String>,

    /// Comma-separated root component tags to generate as application bundler
    /// inputs, matching `webui build --emit-component-assets`. Their templates
    /// and CSS are parsed and validated (theme tokens, HTML) on every build,
    /// even though they are not part of the initial SSR tree, so authoring
    /// errors in lazily loaded components surface in the dev server. The
    /// stable root modules are served from memory; immutable dependencies are
    /// read from disk.
    #[arg(long, value_delimiter = ',', value_name = "TAGS")]
    pub emit_component_assets: Vec<String>,

    /// Directory refreshed after each successful build with generated modules
    /// for the application bundler: component asset inputs, lazy.webui.js,
    /// and its declaration. In watch mode, it cannot equal or contain a watched
    /// source path.
    #[arg(long, value_name = "DIR")]
    pub modules_out: Option<PathBuf>,

    /// Write a build metafile after each successful build: the component asset
    /// graph in esbuild's format and a cost report for every lazy-region pack
    #[arg(long, value_name = "PATH")]
    pub metafile: Option<PathBuf>,

    /// Base path for sub-path deployment (e.g., `/commerce/`).
    /// Emits a `<base href>` tag and makes asset paths relative so the
    /// app can be served behind a reverse proxy under a sub-path.
    #[arg(long)]
    pub base_path: Option<String>,
}

/// Resolved paths for `webui serve`.
#[derive(Clone)]
struct ServePaths {
    app_dir: PathBuf,
    state_file: Option<PathBuf>,
    serve_dir: Option<PathBuf>,
    modules_out: Option<PathBuf>,
    metafile: Option<PathBuf>,
}

impl ServePaths {
    fn from_args(args: &ServeArgs) -> Result<Self> {
        let app_input = expand_tilde(&args.app_args.app)
            .with_context(|| format!("Failed to expand app path: {}", args.app_args.app.display()))?
            .into_owned();

        let app_dir = app_input
            .canonicalize()
            .map_err(|_| CliError::AppFolderNotFound {
                path: args.app_args.app.display().to_string(),
            })?;

        let state_file = match &args.state {
            Some(state_path) => {
                let state_input = expand_tilde(state_path)
                    .with_context(|| {
                        format!("Failed to expand state path: {}", state_path.display())
                    })?
                    .into_owned();

                let canonical =
                    state_input
                        .canonicalize()
                        .map_err(|_| CliError::StateFileNotFound {
                            path: state_path.display().to_string(),
                        })?;

                if !canonical.is_file() {
                    return Err(anyhow::anyhow!(
                        "State path must be a file: {}",
                        canonical.display()
                    ));
                }
                Some(canonical)
            }
            None => None,
        };

        let serve_dir = match &args.servedir {
            Some(serve_arg) => {
                let serve_input = expand_tilde(serve_arg)
                    .with_context(|| {
                        format!(
                            "Failed to expand serve directory path: {}",
                            serve_arg.display()
                        )
                    })?
                    .into_owned();

                let canonical =
                    serve_input
                        .canonicalize()
                        .map_err(|_| CliError::ServeDirNotFound {
                            path: serve_arg.display().to_string(),
                        })?;

                if !canonical.is_dir() {
                    return Err(anyhow::anyhow!(
                        "Serve directory path must be a directory: {}",
                        canonical.display()
                    ));
                }

                Some(canonical)
            }
            None => None,
        };

        if !app_dir.is_dir() {
            return Err(anyhow::anyhow!(
                "App path must be a directory: {}",
                app_dir.display()
            ));
        }

        let metafile = args
            .metafile
            .as_deref()
            .map(expand_tilde)
            .transpose()
            .with_context(|| "Failed to expand metafile path")?
            .map(std::borrow::Cow::into_owned)
            .map(|path| {
                if path.is_absolute() {
                    Ok(path)
                } else {
                    std::env::current_dir().map(|current| current.join(path))
                }
            })
            .transpose()?;
        let modules_out = args
            .modules_out
            .as_deref()
            .map(expand_tilde)
            .transpose()
            .with_context(|| "Failed to expand generated modules path")?
            .map(std::borrow::Cow::into_owned)
            .map(|path| {
                if path.is_absolute() {
                    Ok(path)
                } else {
                    std::env::current_dir().map(|current| current.join(path))
                }
            })
            .transpose()?;

        Ok(Self {
            app_dir,
            state_file,
            serve_dir,
            modules_out,
            metafile,
        })
    }

    fn watch_paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.app_dir.clone()];

        if let Some(state_file) = &self.state_file {
            paths.push(state_file.clone());
        }

        // Note: `serve_dir` (e.g. `./dist`) is intentionally NOT watched.
        // It is the destination for client bundles that other tools
        // (esbuild, pnpm, E2E harness) write to, and re-reading those
        // writes back through HMR causes spurious page reloads while
        // tests are running. The dev server only needs to react to
        // source changes under `app_dir` and to `state_file`.

        paths
    }
}

/// Thread-safe shared state: the rendered HTML for serving.
struct SharedState {
    rendered_html: String,
    css_files: HashMap<String, String>,
    /// Current generated root entries. Immutable dependencies are served from
    /// the publication directory rather than retained in this map.
    component_assets: HashMap<String, String>,
    /// Lazy-region packs keyed by their `_webui/packs/<file>` request path.
    lazy_packs: HashMap<String, String>,
    protocol: Option<Arc<Protocol>>,
    state_data: Option<Arc<Value>>,
    token_css: Option<Arc<HashMap<String, String>>>,
    rebuild_error: Option<String>,
    /// Entry fragment ID used for rendering (e.g., "index.html").
    entry: String,
}

/// SSE endpoint path. Root-relative so the script works under any
/// `<base href>` and across sub-path deployments.
const HMR_ENDPOINT: &str = "/__webui/livereload";

/// Environment variable that, when set to a non-empty / non-"0" value,
/// suppresses `--watch` mode at runtime. Used by `xtask e2e` so that
/// shared `start:server` package.json scripts (which include `--watch`
/// for dev) don't enable filesystem watching during E2E test runs,
/// where spurious rebuilds reload the page mid-test.
const WATCH_DISABLE_ENV: &str = "WEBUI_NO_WATCH";

/// Matches AWC's default buffered response-body limit.
const MAX_BUFFERED_API_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Matches AWC's default request timeout for bounded API responses.
const API_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

fn watch_disabled_by_env() -> bool {
    match std::env::var(WATCH_DISABLE_ENV) {
        Ok(v) => !v.is_empty() && v != "0",
        Err(_) => false,
    }
}

/// How the dev server can host the `--asset-base` a build declares.
#[derive(Debug, PartialEq, Eq)]
enum DevAssetBase {
    /// The server root, where build outputs are already served.
    Root,
    /// A path on this server: build outputs are also served under this
    /// request-path prefix, such as `static/`.
    Prefix(String),
    /// A URL for another host, or a path that leaves the server root.
    Unhosted,
}

/// Classify a validated asset base. Relative paths resolve from the server
/// root, where the dev server serves its documents.
fn dev_asset_base(base: &str) -> DevAssetBase {
    if base
        .find(':')
        .is_some_and(|colon| !base[..colon].contains('/'))
    {
        return DevAssetBase::Unhosted;
    }
    let mut path = base.trim_start_matches('/');
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    if path.is_empty() {
        return DevAssetBase::Root;
    }
    if path.split('/').any(|segment| segment == "..") {
        return DevAssetBase::Unhosted;
    }
    DevAssetBase::Prefix(path.to_string())
}

#[cold]
#[inline(never)]
fn unhosted_asset_base_hint(base: &str) -> String {
    format!(
        "The dev server cannot host --asset-base {base}, so rendered stylesheet links and the browser load assets from there. Build outputs are still served at their usual paths; pass a path such as --asset-base /static/ to serve them locally under that prefix."
    )
}

pub fn execute(args: &ServeArgs) -> Result<i32> {
    execute_mode(args).inspect_err(|err| {
        output::error(err);
        if let Some(cli_err) = err.chain().find_map(|c| c.downcast_ref::<CliError>()) {
            output::hint(cli_err.hint());
        }
        eprintln!();
    })
}

fn execute_mode(args: &ServeArgs) -> Result<i32> {
    // Containment must precede initial builds, output writes, and watcher setup.
    match shutdown::prepare(args.shutdown_timeout)? {
        Mode::Direct => run(args, None).map(|()| 0),
        Mode::Child(control) => run(args, Some(control)).map(|()| shutdown::JOINED_EXIT_CODE),
        Mode::Supervisor(code) => Ok(code),
    }
}

fn run(args: &ServeArgs, control: Option<Control>) -> Result<()> {
    let host_policy = host::HostPolicy::new(args.port, &args.allowed_hosts)?;
    let paths = ServePaths::from_args(args)?;
    let api = build_api_context(args.api_port)?;
    // Allow E2E / CI runs to suppress watch mode without editing the
    // package.json `start:server` script that devs share.
    let watch_enabled = args.watch && !watch_disabled_by_env();
    let watch_paths = if watch_enabled {
        let mut watch_paths = paths.watch_paths();
        watch_paths.extend(webui_discovery::collect_watch_paths(
            &args.app_args.components,
            &paths.app_dir,
        ));
        validate_modules_out_watch_root(paths.modules_out.as_deref(), &watch_paths)?;
        Some(watch_paths)
    } else {
        None
    };
    let livereload: Option<LiveReload> = if watch_enabled {
        Some(LiveReload::new(HMR_ENDPOINT))
    } else {
        None
    };

    let token_file = args
        .theme
        .as_deref()
        .map(|theme| load_theme(theme, &paths.app_dir))
        .transpose()?;

    let render_config = RenderConfig {
        app_args: args.app_args.clone(),
        app_dir: paths.app_dir.clone(),
        state_file: paths.state_file.clone(),
        token_file,
        component_asset_roots: args.emit_component_assets.clone(),
        modules_out: paths.modules_out.clone(),
        publishes_lazy_scripts: paths.modules_out.is_some(),
        metafile: paths.metafile.clone(),
        base_path: args.base_path.clone(),
    };

    output::header("WebUI Dev Server");
    output::field("App", &paths.app_dir.display());
    match &paths.state_file {
        Some(f) => output::field("State", &f.display()),
        None => output::field("State", &"(none)"),
    }
    match &paths.serve_dir {
        Some(serve_dir) => output::field("ServeDir", &serve_dir.display()),
        None => output::field("ServeDir", &"(disabled)"),
    }
    if let Some(ref theme) = args.theme {
        output::field("Theme", theme);
    } else {
        output::field("Theme", &"(none)");
    }
    output::field("Entry", &args.app_args.entry);
    output::field("Port", &args.port);
    output::field("CSS", &args.app_args.css);
    output::field("DOM", &args.app_args.dom);
    if !args.emit_component_assets.is_empty() {
        output::field("Component assets", &args.emit_component_assets.join(", "));
    }
    if let Some(ref modules_out) = paths.modules_out {
        output::field("Generated modules", &modules_out.display());
    }
    if let Some(ref metafile) = paths.metafile {
        output::field("Metafile", &metafile.display());
    }
    if let Some(api_port) = args.api_port {
        output::field("API Port", &api_port);
    }
    if let Some(ref asset_base) = args.app_args.asset_base {
        output::field("Asset base", asset_base);
    }
    if watch_enabled {
        output::field("HMR", &format!("enabled (SSE {HMR_ENDPOINT})"));
    } else if args.watch {
        output::field("HMR", &"disabled (WEBUI_NO_WATCH)");
    } else {
        output::field("HMR", &"disabled (pass --watch to enable)");
    }
    let asset_prefix = match args.app_args.asset_base.as_deref().map(dev_asset_base) {
        Some(DevAssetBase::Prefix(prefix)) => Some(prefix),
        Some(DevAssetBase::Unhosted) => {
            output::hint(&unhosted_asset_base_hint(
                args.app_args.asset_base.as_deref().unwrap_or_default(),
            ));
            None
        }
        Some(DevAssetBase::Root) | None => None,
    };
    eprintln!();

    ensure_local_port_available(args.port)?;

    // Initial build + render
    let temporary_component_assets =
        if !render_config.component_asset_roots.is_empty() && render_config.modules_out.is_none() {
            Some(component_assets::TemporaryComponentAssets::create()?)
        } else {
            None
        };
    let mut render_config = render_config;
    if let Some(directory) = &temporary_component_assets {
        render_config.modules_out = Some(directory.0.clone());
    }
    let component_assets_dir = render_config.modules_out.clone();
    let initial_result = build_and_render(&render_config, livereload.as_ref())?;
    output::success("Initial build and render complete");
    if initial_result.has_lazy_scripts && !render_config.publishes_lazy_scripts {
        output::hint(
            "This app has lazy regions. Pass --modules-out <DIR> to write lazy.webui.js for your bundler, and import it from your entry module.",
        );
    }
    for advisory in &initial_result.warnings {
        output::warning_diagnostic(advisory);
    }

    let state = Arc::new(Mutex::new(SharedState {
        rendered_html: initial_result.html,
        css_files: initial_result.css_files,
        component_assets: initial_result.component_assets,
        lazy_packs: initial_result.lazy_packs,
        protocol: Some(initial_result.protocol),
        state_data: Some(Arc::new(initial_result.state_data)),
        token_css: initial_result.token_css.map(Arc::new),
        rebuild_error: None,
        entry: args.app_args.entry.clone(),
    }));

    // Keep both the watcher and rebuild worker alive until the server stops.
    // We store them in an `Option` so that the
    // `--watch=false` branch is a no-op.
    let watcher_handle =
        if let (Some(active_lr), Some(watch_paths_list)) = (&livereload, watch_paths) {
            let handle = start_file_watcher(WatcherConfig {
                watch_paths: watch_paths_list,
                projection_manifests: args.app_args.projection_manifests.clone(),
                state: Arc::clone(&state),
                render_config,
                livereload: active_lr.clone(),
                // Seed dedup with warnings already shown above (keyed by the plain
                // diagnostic body), so the first rebuild does not re-print them.
                initial_warnings: initial_result.warnings.iter().map(|d| d.body()).collect(),
            })?;
            output::success("File watcher started");
            Some(handle)
        } else {
            None
        };

    let addr = format!("127.0.0.1:{}", args.port);
    let bind_addr = addr.clone();
    let server_port = args.port;

    output::field("URL", &format!("http://{addr}/"));
    output::finish("Server is running \u{2014} press Ctrl+C to stop");

    let server_context = web::Data::new(ServerContext {
        state,
        livereload: livereload.clone(),
        assets_dir: paths.serve_dir,
        component_assets_dir,
        api,
        plugin: args.app_args.plugin,
        base_path: args.base_path.clone(),
        asset_prefix,
        // Pool sized for typical concurrent renders × channel capacity.
        // 256 buffers × 5 KiB ≈ 1.25 MiB peak pool memory — bounded.
        chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
            256,
            StreamingWriter::CHUNK_TARGET + 1024,
        )),
    });
    let lr_data = livereload.map(web::Data::new);

    let server_result = actix_web::rt::System::new()
        .block_on(async move {
            let mut server = HttpServer::new(move || {
                serve_app(server_context.clone(), lr_data.clone(), host_policy.clone())
            });
            if control.is_some() {
                server = server.disable_signals();
            }
            let server = server
                .bind(&bind_addr)
                .map_err(|error| map_bind_error(server_port, &bind_addr, error))?
                .run();
            match control {
                Some(control) => control.serve(server).await.map_err(anyhow::Error::from),
                None => server.await.map_err(|error| anyhow::anyhow!("{error}")),
            }
        })
        .with_context(|| format!("Failed to start actix-web server on {addr}"));

    if let Some((watcher, worker)) = watcher_handle {
        drop(watcher);
        worker.shutdown()?;
    }
    server_result?;
    Ok(())
}

fn serve_app(
    context: web::Data<ServerContext>,
    livereload: Option<web::Data<LiveReload>>,
    host_policy: host::HostPolicy,
) -> App<
    impl ServiceFactory<
        ServiceRequest,
        Config = (),
        Response = ServiceResponse<BoxBody>,
        Error = actix_web::Error,
        InitError = (),
    >,
> {
    let has_api_proxy = context.api.is_some();
    let mut app = App::new()
        .wrap_fn(move |req, service| {
            if host_policy.allows(req.request()) {
                Either::Left(service.call(req))
            } else {
                Either::Right(std::future::ready(Ok(req.into_response(
                    HttpResponse::BadRequest().body("Invalid Host header"),
                ))))
            }
        })
        .app_data(context)
        .route("/", web::get().to(handle_index))
        .route("/index.html", web::get().to(handle_index));

    if let Some(lr) = livereload {
        app = app
            .app_data(lr)
            .route(HMR_ENDPOINT, web::get().to(sse_handler));
    }

    if has_api_proxy {
        app = app.route("/api/{tail:.*}", web::route().to(handle_api_proxy));
    }

    app.route(
        "/_webui/templates",
        web::get().to(handle_component_templates),
    )
    .route("/{tail:.*}", web::get().to(handle_asset))
    .default_service(web::route().to(handle_not_found))
}

fn ensure_local_port_available(port: u16) -> Result<()> {
    let bind_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let listener = TcpListener::bind(bind_addr)
        .map_err(|error| map_bind_error(port, &bind_addr.to_string(), error))?;
    drop(listener);
    Ok(())
}

fn map_bind_error(port: u16, bind_addr: &str, error: std::io::Error) -> anyhow::Error {
    if error.kind() == ErrorKind::AddrInUse {
        return CliError::PortInUse { port }.into();
    }

    anyhow::anyhow!("Failed to bind to {bind_addr}: {error}")
}

#[derive(Clone)]
struct RenderConfig {
    app_args: AppArgs,
    app_dir: PathBuf,
    state_file: Option<PathBuf>,
    /// Loaded theme file used to validate and resolve tokens on each build.
    token_file: Option<webui::TokenFile>,
    /// Root component tags emitted as static assets (`--emit-component-assets`).
    /// Parsed and validated on every build so their authoring errors surface in
    /// the dev server, even though they are not part of the initial SSR tree.
    component_asset_roots: Vec<String>,
    /// Generated module directory refreshed after each successful build:
    /// `--modules-out`, or a server-owned directory for component assets.
    modules_out: Option<PathBuf>,
    /// Whether `modules_out` is the developer's `--modules-out`, which also
    /// receives `lazy.webui.js` for the application bundler.
    publishes_lazy_scripts: bool,
    /// Atomic metafile destination updated only after a successful build and render.
    metafile: Option<PathBuf>,
    /// Base path for sub-path deployment (e.g., `/commerce/`).
    base_path: Option<String>,
}

/// Result of a build-and-render cycle.
struct BuildRenderResult {
    html: String,
    css_files: HashMap<String, String>,
    /// Static component assets (`<tag>.webui.js`) keyed by filename.
    component_assets: HashMap<String, String>,
    /// Lazy-region packs keyed by their `_webui/packs/<file>` request path.
    lazy_packs: HashMap<String, String>,
    /// Whether the build generated `lazy.webui.js`, because it has lazy regions.
    has_lazy_scripts: bool,
    protocol: Arc<Protocol>,
    state_data: Value,
    token_css: Option<HashMap<String, String>>,
    /// Non-fatal build advisories (warning-severity diagnostics) to frame under
    /// the rebuild line.
    warnings: Vec<Diagnostic>,
}

/// Build the protocol from app templates and render with explicit state data.
fn build_and_render(
    config: &RenderConfig,
    livereload: Option<&LiveReload>,
) -> Result<BuildRenderResult> {
    let mut build_options = config.app_args.to_build_options(&config.app_dir)?;
    build_options.theme = config.token_file.clone();
    // Parse and validate the static-asset roots too, so theme-token / HTML
    // errors in lazily loaded components (which are not in the SSR tree) fail
    // the dev build instead of being silently skipped.
    build_options.component_asset_roots = config.component_asset_roots.clone();
    build_options.metafile = config.metafile.is_some();
    // Specifiers in lazy.webui.js are relative to the directory it is written
    // to; a server-owned component asset directory never receives it.
    if config.publishes_lazy_scripts {
        build_options.modules_out = config.modules_out.clone();
    }
    let build_result = webui::build(build_options).with_context(|| "Build failed")?;
    let token_css = match config.token_file.as_ref() {
        Some(token_file) => Some(
            webui_tokens::resolve_tokens(&build_result.protocol.tokens, token_file)
                .with_context(|| "Token resolution failed")?
                .css,
        ),
        None => None,
    };

    let mut state: Value = match &config.state_file {
        Some(path) => {
            let json = fs::read_to_string(path)
                .with_context(|| format!("Failed to read {}", path.display()))?;
            serde_json::from_str(&json)
                .with_context(|| format!("Failed to parse state JSON from {}", path.display()))?
        }
        None => Value::Object(serde_json::Map::new()),
    };

    // Inject resolved token CSS into state
    if let Some(ref token_css) = token_css {
        webui_tokens::inject_token_css(&mut state, token_css);
    }

    // Inject basePath into state so templates can use {{basePath}}.
    // Default to "/" when no --base-path is set — relative CSS paths
    // like "foo.css" need <base href="/"> to resolve correctly on
    // nested routes (e.g., /contacts/123 → /foo.css, not /contacts/foo.css).
    if let Value::Object(ref mut map) = state {
        let bp = config.base_path.as_deref().unwrap_or("/").to_string();
        map.insert("basePath".into(), Value::String(bp));
    }

    let protocol = Arc::new(Protocol::new(build_result.protocol));

    // Render to memory
    let mut writer = MemoryWriter::with_capacity(4096);
    let handler = create_handler(config.app_args.plugin);
    handler.render(
        &protocol,
        &state,
        &RenderOptions::new(&config.app_args.entry, "/"),
        &mut writer,
    )?;

    let output = writer.buf;
    let html = match livereload {
        Some(lr) => lr.inject(&output),
        None => output,
    };

    validate_component_asset_metafile_paths(
        config.modules_out.as_deref(),
        config.metafile.as_deref(),
        &build_result.component_asset_files,
    )?;
    let write_metafile = || -> Result<()> {
        match (&config.metafile, &build_result.metafile) {
            (Some(path), Some(metafile)) => write_atomic(path, metafile),
            _ => Ok(()),
        }
    };
    let lazy_scripts = if config.publishes_lazy_scripts {
        build_result.lazy_scripts_module.as_slice()
    } else {
        &[]
    };
    if let Some(output_dir) = &config.modules_out {
        let client_out = config
            .publishes_lazy_scripts
            .then_some(build_result.js_client_output.as_ref())
            .flatten();
        component_asset_output::publish_with(
            output_dir,
            &build_result.component_asset_files,
            lazy_scripts,
            || {
                if let Some(client_out) = client_out {
                    webui::write_js_client_files(output_dir, client_out).with_context(|| {
                        format!(
                            "Failed to write split AOT client modules to {}",
                            output_dir.display()
                        )
                    })?;
                }
                write_metafile()
            },
        )?;
    } else {
        write_metafile()?;
    }
    let has_lazy_scripts = build_result.lazy_scripts_module.is_some();

    let css_map: HashMap<String, String> = build_result.css_files.into_iter().collect();
    let component_assets: HashMap<String, String> = build_result
        .component_asset_files
        .into_iter()
        .filter(|file| !file.name.starts_with("components/") || config.modules_out.is_none())
        .map(|file| (file.name, file.content))
        .collect();
    let lazy_packs: HashMap<String, String> = build_result
        .lazy_pack_files
        .into_iter()
        .map(|pack| {
            let mut path =
                String::with_capacity(webui::PACK_OUTPUT_DIR.len() + pack.file_name.len() + 1);
            path.push_str(webui::PACK_OUTPUT_DIR);
            path.push('/');
            path.push_str(&pack.file_name);
            (path, pack.content)
        })
        .collect();

    Ok(BuildRenderResult {
        html,
        css_files: css_map,
        component_assets,
        lazy_packs,
        has_lazy_scripts,
        protocol,
        state_data: state,
        token_css,
        warnings: build_result.warnings,
    })
}

fn watcher_ignore_paths(
    metafile: Option<&std::path::Path>,
    modules_out: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let mut ignore = webui_dev_server::default_ignore_paths();
    if let Ok(out_dir) = std::env::current_dir() {
        ignore.push(out_dir.join("dist"));
    }
    if let Some(metafile) = metafile {
        ignore.extend(metafile::watch_ignore_paths(metafile));
    }
    if let Some(modules_out) = modules_out {
        ignore.extend(component_asset_output::watch_ignore_paths(modules_out));
    }
    ignore
}

fn validate_modules_out_watch_root(
    modules_out: Option<&std::path::Path>,
    watch_paths: &[PathBuf],
) -> Result<()> {
    let Some(modules_out) = modules_out else {
        return Ok(());
    };
    for watch_path in watch_paths {
        if output_paths::path_contains(modules_out, watch_path)? {
            bail!(
                "Generated modules directory {} cannot equal or contain watched source path {}.\nhelp: Choose a dedicated generated subdirectory inside the app, such as --modules-out .webui.",
                modules_out.display(),
                watch_path.display()
            );
        }
    }
    Ok(())
}

fn validate_component_asset_metafile_paths(
    modules_out: Option<&std::path::Path>,
    metafile: Option<&std::path::Path>,
    files: &[webui::ComponentAssetFile],
) -> Result<()> {
    let (Some(modules_out), Some(metafile)) = (modules_out, metafile) else {
        return Ok(());
    };
    component_asset_output::validate_metafile_path(modules_out, metafile, files)
}

fn create_handler(plugin: Option<Plugin>) -> WebUIHandler {
    match plugin {
        Some(Plugin::Fast | Plugin::FastV2) => {
            WebUIHandler::with_plugin(|| Box::new(FastV2HydrationPlugin::new()))
        }
        Some(Plugin::FastV3) => {
            WebUIHandler::with_plugin(|| Box::new(FastV3HydrationPlugin::new()))
        }
        Some(Plugin::WebUI) => WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new())),
        None => WebUIHandler::new(),
    }
}

fn rebuild_error_response(message: &str, livereload: Option<&LiveReload>) -> HttpResponse {
    if let Some(livereload) = livereload {
        let escaped = encode_safe(message);
        let script = livereload.client_script();
        let mut body = String::with_capacity(message.len() + script.len() + 160);
        body.push_str("<!doctype html><html><head><meta charset=\"utf-8\"><title>");
        body.push_str(
            "WebUI rebuild failed</title></head><body><h1>WebUI rebuild failed</h1><pre>",
        );
        body.push_str(&escaped);
        body.push_str("</pre>");
        body.push_str(script);
        body.push_str("</body></html>");
        return HttpResponse::InternalServerError()
            .content_type("text/html; charset=utf-8")
            .body(body);
    }

    let mut body = String::with_capacity(message.len() + 22);
    body.push_str("WebUI rebuild failed\n\n");
    body.push_str(message);
    HttpResponse::InternalServerError()
        .content_type("text/plain; charset=utf-8")
        .body(body)
}

fn rebuild_error_json_response(message: &str) -> HttpResponse {
    let escaped = match serde_json::to_string(message) {
        Ok(value) => value,
        Err(_) => "\"WebUI rebuild failed\"".to_string(),
    };
    let mut body = String::with_capacity(escaped.len() + 11);
    body.push_str("{\"error\":");
    body.push_str(&escaped);
    body.push('}');
    HttpResponse::InternalServerError()
        .content_type("application/json")
        .body(body)
}

// ── Route handlers ──────────────────────────────────────────────────────

struct ServerContext {
    state: Arc<Mutex<SharedState>>,
    livereload: Option<LiveReload>,
    assets_dir: Option<PathBuf>,
    component_assets_dir: Option<PathBuf>,
    api: Option<ApiContext>,
    plugin: Option<Plugin>,
    /// Base path for sub-path deployment.
    base_path: Option<String>,
    /// Request-path prefix, such as `static/`, under which build outputs are
    /// also served because `--asset-base` names a path on this server.
    asset_prefix: Option<String>,
    /// Shared chunk-buffer pool. One pool per server; recycled across
    /// every streaming render so steady-state RPS does not allocate
    /// fresh chunk buffers per flush.
    chunk_pool: Arc<webui::streaming::ChunkPool>,
}

#[derive(Clone)]
struct ApiContext {
    port: u16,
    client: reqwest::Client,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestPaths {
    route_path: String,
    request_path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpaFallbackKind {
    None,
    Html,
    Json,
}

fn build_request_paths(relative: &str, query: &str) -> RequestPaths {
    let route_path = if relative.is_empty() {
        "/".to_string()
    } else {
        let mut path = String::with_capacity(relative.len() + 1);
        path.push('/');
        path.push_str(relative);
        path
    };

    if query.is_empty() {
        return RequestPaths {
            request_path: route_path.clone(),
            route_path,
        };
    }

    let mut request_path = String::with_capacity(route_path.len() + query.len() + 1);
    request_path.push_str(&route_path);
    request_path.push('?');
    request_path.push_str(query);

    RequestPaths {
        route_path,
        request_path,
    }
}

fn request_paths(req: &HttpRequest) -> RequestPaths {
    let uri = req.uri();
    let route_path = uri.path().to_string();
    let request_path = uri
        .path_and_query()
        .map_or_else(|| route_path.clone(), |value| value.as_str().to_string());
    RequestPaths {
        route_path,
        request_path,
    }
}

fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context(
            "Failed to initialize the HTTP client for API state and proxy requests; \
             verify the system network resolver configuration",
        )
}

fn build_api_context(api_port: Option<u16>) -> Result<Option<ApiContext>> {
    build_api_context_with(api_port, build_http_client)
}

fn build_api_context_with(
    api_port: Option<u16>,
    build_client: impl FnOnce() -> Result<reqwest::Client>,
) -> Result<Option<ApiContext>> {
    match api_port {
        Some(port) => Ok(Some(ApiContext {
            port,
            client: build_client()?,
        })),
        None => Ok(None),
    }
}

#[derive(Debug, thiserror::Error)]
enum BufferedBodyError {
    #[error("response body exceeds the {limit}-byte limit")]
    TooLarge { limit: usize },
    #[error("failed to read response body: {0}")]
    Read(#[source] reqwest::Error),
}

#[derive(Debug, thiserror::Error)]
enum ApiRequestError {
    #[error("request timed out after {timeout:?}")]
    Timeout {
        timeout: Duration,
        #[source]
        source: reqwest::Error,
    },
    #[error(transparent)]
    Request(#[from] reqwest::Error),
}

async fn send_bounded_api_request(
    request: reqwest::RequestBuilder,
    timeout: Duration,
) -> Result<reqwest::Response, ApiRequestError> {
    request.timeout(timeout).send().await.map_err(|source| {
        if source.is_timeout() {
            ApiRequestError::Timeout { timeout, source }
        } else {
            ApiRequestError::Request(source)
        }
    })
}

async fn send_api_stream_candidate(
    request: reqwest::RequestBuilder,
    timeout: Duration,
) -> Result<(reqwest::Response, tokio::time::Instant), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    match tokio::time::timeout_at(deadline, request.send()).await {
        Ok(Ok(response)) => Ok((response, deadline)),
        Ok(Err(error)) => Err(format!("API proxy error: {error}")),
        Err(_) => Err(format!(
            "API proxy error: request timed out after {timeout:?}"
        )),
    }
}

async fn read_bounded_body(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, BufferedBodyError> {
    let content_length = response
        .content_length()
        .and_then(|length| usize::try_from(length).ok());
    if content_length.is_some_and(|length| length > limit) {
        return Err(BufferedBodyError::TooLarge { limit });
    }
    let initial_capacity = content_length.unwrap_or(0);
    let mut body = Vec::with_capacity(initial_capacity);
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(BufferedBodyError::Read)?;
        if chunk.len() > limit - body.len() {
            return Err(BufferedBodyError::TooLarge { limit });
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

/// Fetch state from the user's API server for a given request path, including query parameters.
async fn fetch_api_state(
    client: &reqwest::Client,
    api_port: u16,
    path: &str,
) -> Result<Value, String> {
    fetch_api_state_with_timeout(client, api_port, path, API_RESPONSE_TIMEOUT).await
}

async fn fetch_api_state_with_timeout(
    client: &reqwest::Client,
    api_port: u16,
    path: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let url = format!("http://127.0.0.1:{api_port}{path}");
    let request = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json");
    let resp = send_bounded_api_request(request, timeout)
        .await
        .map_err(|e| format!("API proxy error: {e}"))?;
    let body = read_bounded_body(resp, MAX_BUFFERED_API_BODY_BYTES)
        .await
        .map_err(|e| format!("API body error: {e}"))?;
    let json: Value = serde_json::from_slice(&body).map_err(|e| format!("API JSON error: {e}"))?;
    // Expect { "state": { ... } }, fall back to entire response
    Ok(extract_api_state(json))
}

/// Resolve state for a request: try API proxy first, then fall back to file state.
async fn resolve_state(context: &ServerContext, request_path: &str) -> Value {
    let (mut state, token_css) = if let Some(api) = &context.api {
        match fetch_api_state(&api.client, api.port, request_path).await {
            Ok(state) => {
                let token_css = context.state.lock().ok().and_then(|s| s.token_css.clone());
                (state, token_css)
            }
            Err(e) => {
                eprintln!("  {} {e}", console::style("\u{26a0}").yellow());
                match context.state.lock() {
                    Ok(s) => (
                        s.state_data
                            .as_deref()
                            .cloned()
                            .unwrap_or_else(|| Value::Object(serde_json::Map::new())),
                        s.token_css.clone(),
                    ),
                    Err(_) => (Value::Object(serde_json::Map::new()), None),
                }
            }
        }
    } else {
        match context.state.lock() {
            Ok(s) => (
                s.state_data
                    .as_deref()
                    .cloned()
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new())),
                s.token_css.clone(),
            ),
            Err(_) => (Value::Object(serde_json::Map::new()), None),
        }
    };

    // Inject resolved token CSS into state so signals like
    // /*{{{tokens.light}}}*/ resolve at render time, regardless of
    // whether state came from a static file or the API server.
    if let Some(ref token_css) = token_css {
        webui_tokens::inject_token_css(&mut state, token_css);
    }

    // Inject basePath into state — default "/" for correct CSS resolution.
    if let Value::Object(ref mut map) = state {
        let bp = context.base_path.as_deref().unwrap_or("/").to_string();
        map.insert("basePath".into(), Value::String(bp));
    }

    state
}

/// Render a full HTML page using route matching from `route_path` and state lookup from
/// `request_path`, which may include a query string. Streams chunks via
/// [`StreamingWriter`]; when livereload is active, the dev-mode `<script>`
/// is spliced before `</body>` via `RenderOptions::with_body_inject` —
/// the handler emits it at the parser-synthesized `body_end` signal
/// boundary, with zero scan cost and no risk of false-marker mis-fire
/// on `</body>` literals appearing inside HTML comments / `srcdoc`.
async fn render_page_response(
    context: &web::Data<ServerContext>,
    route_path: &str,
    request_path: &str,
) -> HttpResponse {
    // One lock acquisition for a consistent snapshot of the rebuild status and
    // the protocol/entry it produced. Reading these separately could mix a
    // "no error" check with a protocol from a different rebuild generation.
    let (rebuild_error, protocol, entry) = match context.state.lock() {
        Ok(s) => (s.rebuild_error.clone(), s.protocol.clone(), s.entry.clone()),
        Err(_) => return HttpResponse::InternalServerError().body("Internal Server Error"),
    };

    if let Some(error) = rebuild_error.as_deref() {
        return rebuild_error_response(error, context.livereload.as_ref());
    }

    let Some(proto) = protocol else {
        return HttpResponse::InternalServerError().body("Protocol not available");
    };
    let plugin = context.plugin;
    let livereload_script: Option<Arc<str>> =
        context.livereload.as_ref().map(|lr| lr.client_script_arc());
    let route_params =
        webui_handler::route_handler::collect_nested_route_params(&proto, &entry, route_path);

    let mut state = if let Some(api) = &context.api {
        let url = format!("http://127.0.0.1:{}{request_path}", api.port);
        let request = api
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT, streaming_api::ACCEPT);
        match send_api_stream_candidate(request, API_RESPONSE_TIMEOUT).await {
            Ok((response, _))
                if streaming_api::is_stream_content_type(
                    response
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok()),
                ) =>
            {
                let status = response.status();
                if !status.is_success() {
                    // The upstream refused before writing a single record, so no
                    // boundary has reached the browser and rule 19's "never
                    // degrade a live stream to buffering" does not apply. Treat
                    // it like any other pre-stream acquisition failure and
                    // render the page from fallback state, rather than handing
                    // the browser a raw upstream error body in place of the app.
                    log_api_state_warning(&format!(
                        "API stream unavailable (HTTP {status}); rendering with fallback state"
                    ));
                    fallback_state(context)
                } else {
                    let backend = response
                        .bytes_stream()
                        .map(|chunk| chunk.map_err(|error| error.to_string()));
                    let defaults = streaming_state_defaults(context, route_params);
                    return streaming_api::render(
                        backend,
                        streaming_api::RenderConfig {
                            protocol: proto,
                            entry,
                            route_path: route_path.to_owned(),
                            plugin,
                            body_inject: livereload_script,
                            chunk_pool: Arc::clone(&context.chunk_pool),
                        },
                        defaults,
                    )
                    .await;
                }
            }
            Ok((response, deadline)) => {
                match tokio::time::timeout_at(
                    deadline,
                    read_bounded_body(response, MAX_BUFFERED_API_BODY_BYTES),
                )
                .await
                {
                    Ok(Ok(body)) => match parse_api_state(&body) {
                        Ok(state) => state,
                        Err(error) => {
                            log_api_state_warning(&error);
                            fallback_state(context)
                        }
                    },
                    Ok(Err(error)) => {
                        log_api_state_warning(&format!("API body error: {error}"));
                        fallback_state(context)
                    }
                    Err(_) => {
                        log_api_state_warning("API body error: request timed out");
                        fallback_state(context)
                    }
                }
            }
            Err(error) => {
                log_api_state_warning(&error);
                fallback_state(context)
            }
        }
    } else {
        fallback_state(context)
    };

    let defaults = streaming_state_defaults(context, route_params);
    defaults.apply(&mut state);
    render_buffered_page(
        streaming_api::RenderConfig {
            protocol: proto,
            entry,
            route_path: route_path.to_owned(),
            plugin,
            body_inject: livereload_script,
            chunk_pool: Arc::clone(&context.chunk_pool),
        },
        state,
    )
}

fn parse_api_state(body: &[u8]) -> Result<Value, String> {
    let json: Value =
        serde_json::from_slice(body).map_err(|error| format!("API JSON error: {error}"))?;
    Ok(extract_api_state(json))
}

fn extract_api_state(mut json: Value) -> Value {
    if let Value::Object(object) = &mut json {
        if let Some(state) = object.remove("state") {
            return state;
        }
    }
    json
}

fn fallback_state(context: &ServerContext) -> Value {
    context
        .state
        .lock()
        .ok()
        .and_then(|state| state.state_data.as_deref().cloned())
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
}

fn streaming_state_defaults(
    context: &ServerContext,
    route_params: HashMap<String, String>,
) -> streaming_api::StateDefaults {
    let token_css = context
        .state
        .lock()
        .ok()
        .and_then(|state| state.token_css.as_deref().cloned());
    streaming_api::StateDefaults::new(
        token_css,
        context.base_path.as_deref().unwrap_or("/").to_owned(),
        route_params,
    )
}

fn log_api_state_warning(message: &str) {
    eprintln!("  {} {message}", console::style("\u{26a0}").yellow());
}

fn render_buffered_page(config: streaming_api::RenderConfig, state: Value) -> HttpResponse {
    let route_path_for_log = config.route_path.clone();

    // Bounded channel: backpressure when client is slow, no unbounded
    // memory growth. Capacity is in chunks (≈ 4 KB each).
    let (tx, rx) =
        tokio::sync::mpsc::channel::<bytes::Bytes>(StreamingWriter::DEFAULT_CHANNEL_CAPACITY);
    actix_web::rt::task::spawn_blocking(move || {
        // 30 s flush deadline caps slow-loris DoS: an attacker can pin
        // a render thread for at most 30 s per chunk, then we abort
        // and free the thread.
        // Pool-acquired chunk buffers recycle across requests — steady-
        // state RPS does not allocate fresh chunk Vec per flush.
        let mut writer = StreamingWriter::new_pooled(tx, Arc::clone(&config.chunk_pool))
            .with_flush_timeout(std::time::Duration::from_secs(30));
        // Build RenderOptions with optional body_inject for livereload.
        // The handler emits the inject string at the structural
        // body_end boundary identified by the parser — zero scan cost,
        // no risk of false-marker mis-firing on `</body>` literals
        // appearing inside HTML comments / srcdoc / inline scripts.
        let opts_owner = RenderOptions::new(&config.entry, &config.route_path);
        let opts = match config.body_inject.as_deref() {
            Some(script) => opts_owner.with_body_inject(script),
            None => opts_owner,
        };
        let handler = create_handler(config.plugin);
        if let Err(e) = handler.render(&config.protocol, &state, &opts, &mut writer) {
            // Status 200 + headers are already on the wire — we cannot
            // return an HTTP error. Log the detail so ops sees it;
            // emit a fixed HTML comment so an attacker-controlled
            // error message cannot break out of the comment via `-->`.
            log::error!("render failed for {route_path_for_log}: {e}");
            let _ = ResponseWriter::write(&mut writer, "<!-- webui: render error -->");
            if let Err(flush_error) = ResponseWriter::end(&mut writer) {
                log::debug!("render stream truncated for {route_path_for_log}: {flush_error}");
            }
        }
    });

    // Zero-overhead Stream adapter (no async_stream! coroutine).
    let stream =
        tokio_stream::wrappers::ReceiverStream::new(rx).map(Ok::<bytes::Bytes, actix_web::Error>);
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        // Streaming responses with attacker-influencable timing should
        // not be cached by intermediaries; the body may be partial on
        // error paths.
        .insert_header(("Cache-Control", "no-store"))
        .streaming(stream)
}

async fn handle_index(req: HttpRequest, context: web::Data<ServerContext>) -> HttpResponse {
    // JSON partial render for client-side navigation
    if wants_json(&req) {
        let paths = build_request_paths("", req.query_string());
        return handle_json_partial(&req, &context, paths).await;
    }

    // With API proxy, render on-the-fly with fresh state
    if context.api.is_some() {
        let paths = build_request_paths("", req.query_string());
        return render_page_response(&context, &paths.route_path, &paths.request_path).await;
    }

    // Without API proxy, serve pre-rendered HTML
    let html = match context.state.lock() {
        Ok(s) => {
            if let Some(error) = s.rebuild_error.as_deref() {
                return rebuild_error_response(error, context.livereload.as_ref());
            }
            s.rendered_html.clone()
        }
        Err(_) => return HttpResponse::InternalServerError().body("Internal Server Error"),
    };

    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(html)
}

async fn handle_component_templates(
    req: HttpRequest,
    context: web::Data<ServerContext>,
) -> HttpResponse {
    let qs = req.query_string();
    let mut tags: Vec<&str> = Vec::new();
    let mut inv = String::new();
    for pair in qs.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "t" => tags.extend(v.split(',')),
                "inv" => inv = v.to_string(),
                _ => {}
            }
        }
    }
    if tags.is_empty() {
        return HttpResponse::BadRequest()
            .content_type("application/json")
            .body(r#"{"error":"missing ?t= parameter"}"#);
    }
    // Snapshot the protocol and rebuild status from one generation, then drop
    // the mutex before graph traversal and response serialization.
    let protocol = match context.state.lock() {
        Ok(state) => {
            if let Some(error) = state.rebuild_error.as_deref() {
                return rebuild_error_json_response(error);
            }
            state.protocol.clone()
        }
        Err(_) => {
            return HttpResponse::InternalServerError()
                .content_type("application/json")
                .body(r#"{"error":"lock poisoned"}"#);
        }
    };
    let Some(protocol) = protocol else {
        return HttpResponse::InternalServerError()
            .content_type("application/json")
            .body(r#"{"error":"no protocol"}"#);
    };
    let result = match protocol.render_component_templates(&tags, &inv) {
        Ok(v) => v,
        Err(e) => {
            return HttpResponse::InternalServerError()
                .content_type("application/json")
                .body(format!(r#"{{"error":"{}"}}"#, e));
        }
    };
    HttpResponse::Ok()
        .content_type("application/json")
        .json(result)
}

enum DiskAsset {
    Found(Vec<u8>),
    Missing,
    Forbidden,
}

enum DiskAssetError {
    Resolve {
        path: PathBuf,
        source: std::io::Error,
    },
    ResolveBase {
        source: std::io::Error,
    },
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
}

fn canonicalize_asset(path: PathBuf) -> Result<Option<PathBuf>, DiskAssetError> {
    match path.canonicalize() {
        Ok(canonical) => Ok(Some(canonical)),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(DiskAssetError::Resolve { path, source }),
    }
}

fn read_contained_asset(
    canonical: PathBuf,
    canonical_base: &Path,
) -> Result<DiskAsset, DiskAssetError> {
    if !canonical.starts_with(canonical_base) {
        return Ok(DiskAsset::Forbidden);
    }

    match fs::read(&canonical) {
        Ok(bytes) => Ok(DiskAsset::Found(bytes)),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(DiskAsset::Missing),
        Err(source) => Err(DiskAssetError::Read {
            path: canonical,
            source,
        }),
    }
}

fn read_component_asset(path: PathBuf, directory: &Path) -> Result<DiskAsset, DiskAssetError> {
    let Some(canonical) = canonicalize_asset(path)? else {
        return Ok(DiskAsset::Missing);
    };
    let mut canonical_base = directory
        .canonicalize()
        .map_err(|source| DiskAssetError::ResolveBase { source })?;
    canonical_base.push("components");
    read_contained_asset(canonical, &canonical_base)
}

#[cold]
#[inline(never)]
fn log_component_asset_error(error: &DiskAssetError) {
    match error {
        DiskAssetError::Resolve { path, source } => {
            log::error!(
                "Failed to resolve component asset {}: {source}",
                path.display()
            );
        }
        DiskAssetError::ResolveBase { source } => {
            log::error!("Failed to resolve component asset directory: {source}");
        }
        DiskAssetError::Read { path, source } => {
            log::error!(
                "Failed to read component asset {}: {source}",
                path.display()
            );
        }
    }
}

#[inline(never)]
async fn component_asset_response(
    relative: &str,
    context: &web::Data<ServerContext>,
) -> Option<HttpResponse> {
    let directory = context.component_assets_dir.as_ref()?;
    let path = directory.join(relative);
    let task_context = context.clone();
    // Keep resolution, containment, and reading in one blocking-pool task.
    match tokio::task::spawn_blocking(move || {
        let Some(directory) = task_context.component_assets_dir.as_deref() else {
            return Ok(DiskAsset::Missing);
        };
        read_component_asset(path, directory)
    })
    .await
    {
        Ok(Ok(DiskAsset::Found(bytes))) => Some(
            HttpResponse::Ok()
                .content_type("text/javascript; charset=utf-8")
                .body(bytes),
        ),
        Ok(Ok(DiskAsset::Forbidden)) => Some(HttpResponse::Forbidden().body("Forbidden")),
        Ok(Ok(DiskAsset::Missing)) => None,
        Ok(Err(error)) => {
            log_component_asset_error(&error);
            Some(HttpResponse::InternalServerError().body("Failed to read component asset"))
        }
        Err(error) => {
            log::error!("Component asset filesystem task failed: {error}");
            Some(HttpResponse::InternalServerError().body("Failed to read component asset"))
        }
    }
}

async fn handle_asset(
    req: HttpRequest,
    path: web::Path<String>,
    context: web::Data<ServerContext>,
) -> HttpResponse {
    let relative = path.into_inner();
    // A path `--asset-base` such as `/static/` maps build outputs under its
    // prefix as well; outputs stay reachable at their usual paths.
    let aliased = context
        .asset_prefix
        .as_deref()
        .and_then(|prefix| relative.strip_prefix(prefix))
        .filter(|rest| !rest.is_empty());

    // Check in-memory generated files first (CSS and static component assets,
    // produced by the build). These take precedence over `--servedir` so the
    // dev server always serves the freshly built output.
    for candidate in std::iter::once(relative.as_str()).chain(aliased) {
        if let Some(response) = generated_asset_response(candidate, &context).await {
            return response;
        }
    }

    let Some(assets_dir) = &context.assets_dir else {
        // No assets dir: let the Accept header decide whether this was a route
        // navigation/partial request or a missing asset fetch.
        return spa_fallback(&req, &context).await;
    };

    for candidate in std::iter::once(relative.as_str()).chain(aliased) {
        if let Some(response) = serve_dir_response(assets_dir, candidate) {
            return response;
        }
    }
    // File not found: let the Accept header decide whether this was a route
    // navigation/partial request or a missing asset fetch.
    spa_fallback(&req, &context).await
}

/// Serve a file the current build generated, if `relative` names one.
async fn generated_asset_response(
    relative: &str,
    context: &web::Data<ServerContext>,
) -> Option<HttpResponse> {
    if let Some(response) = in_memory_asset_response(relative, context) {
        return Some(response);
    }
    if relative.starts_with("components/") && relative.ends_with(".webui.js") {
        return component_asset_response(relative, context).await;
    }
    None
}

fn in_memory_asset_response(relative: &str, context: &ServerContext) -> Option<HttpResponse> {
    let s = context.state.lock().ok()?;
    if let Some(css) = s.css_files.get(relative) {
        return Some(
            HttpResponse::Ok()
                .content_type("text/css; charset=utf-8")
                .body(css.clone()),
        );
    }
    if let Some(css) = relative
        .strip_prefix("components/")
        .and_then(|name| s.css_files.get(name))
    {
        return Some(
            HttpResponse::Ok()
                .content_type("text/css; charset=utf-8")
                .body(css.clone()),
        );
    }
    if let Some(asset) = s.component_assets.get(relative) {
        // Served as a JS module: the framework loads it via dynamic
        // `import()`, which the browser rejects under a non-JS MIME type.
        return Some(
            HttpResponse::Ok()
                .content_type("text/javascript; charset=utf-8")
                .body(asset.clone()),
        );
    }
    if let Some(pack) = s.lazy_packs.get(relative) {
        // Content-addressed in production; the dev server always serves
        // the current build, so revalidate instead of caching forever.
        return Some(
            HttpResponse::Ok()
                .content_type("application/json")
                .insert_header(("Cache-Control", "no-cache"))
                .body(pack.clone()),
        );
    }
    None
}

/// Serve a `--servedir` file, or `None` when it does not exist.
fn serve_dir_response(assets_dir: &Path, relative: &str) -> Option<HttpResponse> {
    let canonical = assets_dir.join(relative).canonicalize().ok()?;
    if !canonical.starts_with(assets_dir) {
        return Some(HttpResponse::Forbidden().body("Forbidden"));
    }
    let body = fs::read(&canonical).ok()?;
    let content_type = from_path(&canonical).first_or_octet_stream();
    Some(
        HttpResponse::Ok()
            .content_type(content_type.as_ref())
            .body(body),
    )
}

/// Select the SPA fallback response explicitly accepted by the request.
///
/// Delegates to [`webui::server::negotiate_accept`] so dev-server SPA fallback
/// and custom Rust hosts share identical RFC 9110 `Accept` negotiation.
fn spa_fallback_kind(req: &HttpRequest) -> SpaFallbackKind {
    let accept = req.headers().get("accept").and_then(|v| v.to_str().ok());
    match webui::server::negotiate_accept(accept, false) {
        webui::server::AcceptKind::Json | webui::server::AcceptKind::Ndjson => {
            SpaFallbackKind::Json
        }
        webui::server::AcceptKind::Html => SpaFallbackKind::Html,
        webui::server::AcceptKind::None => SpaFallbackKind::None,
    }
}

/// Check if the request explicitly accepts JSON (for partial render).
fn wants_json(req: &HttpRequest) -> bool {
    spa_fallback_kind(req) == SpaFallbackKind::Json
}

/// SPA fallback: serve HTML or JSON partial depending on Accept header.
/// Activates for explicit document navigation or JSON partial requests.
async fn spa_fallback(req: &HttpRequest, context: &web::Data<ServerContext>) -> HttpResponse {
    let kind = spa_fallback_kind(req);
    if kind == SpaFallbackKind::None {
        return HttpResponse::NotFound().body("Not Found");
    }

    // Actix decodes `web::Path` values. Route matching and backend state
    // requests must instead receive the original encoded request target.
    let paths = request_paths(req);

    // JSON partial render: return { state, templates } for client-side navigation.
    if kind == SpaFallbackKind::Json {
        return handle_json_partial(req, context, paths).await;
    }

    render_page_response(context, &paths.route_path, &paths.request_path).await
}

/// Handle a JSON partial render request for client-side navigation.
///
/// Returns `{ state, templates, inventory, path, chain }` where:
/// - `templates` only includes f-templates the client doesn't already have
/// - `inventory` is the updated hex bitmask including the new templates
async fn handle_json_partial(
    req: &HttpRequest,
    context: &web::Data<ServerContext>,
    paths: RequestPaths,
) -> HttpResponse {
    // Clone protocol from shared state (release lock quickly)
    let (protocol, entry) = match context.state.lock() {
        Ok(s) => {
            if let Some(error) = s.rebuild_error.as_deref() {
                return rebuild_error_json_response(error);
            }
            (s.protocol.clone(), s.entry.clone())
        }
        Err(_) => {
            return HttpResponse::InternalServerError().body(r#"{"error":"Internal server error"}"#)
        }
    };

    let mut state_data = resolve_state(context, &paths.request_path).await;

    // Inject route params into state from walking the fragment graph.
    if let Value::Object(ref mut map) = state_data {
        if let Some(proto) = &protocol {
            let nested_params = webui_handler::route_handler::collect_nested_route_params(
                proto,
                &entry,
                &paths.route_path,
            );
            for (key, value) in nested_params {
                map.insert(key, Value::String(value));
            }
        }
    }

    // Get needed component templates via the handler's graph walk + inventory filter
    let client_inv_hex = req
        .headers()
        .get("x-webui-inventory")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();

    // Build the complete partial response (componentStyles, templates, inventory, path, chain)
    let (partial, preload_links) = if let Some(proto) = &protocol {
        let response =
            match proto.prepare_partial(state_data, &entry, &paths.route_path, &client_inv_hex) {
                Ok(value) => value,
                Err(error) => return partial_error_response(error),
            };
        let link_base = response
            .asset_base()
            .or(context.base_path.as_deref())
            .or(Some("/"));
        let preload_links = response.preload_link_header(link_base);
        match serde_json::to_vec(&response) {
            Ok(body) => (body, preload_links),
            Err(error) => return partial_error_response(error),
        }
    } else {
        (b"{}".to_vec(), None)
    };

    let mut http = HttpResponse::Ok();
    http.content_type("application/json");
    if let Some(link_header) = preload_links {
        http.insert_header(("Link", link_header));
    }
    http.body(partial)
}

#[cold]
#[inline(never)]
fn partial_error_response(error: impl std::fmt::Display) -> HttpResponse {
    let mut body = serde_json::Map::with_capacity(1);
    body.insert("error".into(), serde_json::Value::String(error.to_string()));
    HttpResponse::InternalServerError().json(body)
}

#[cfg(test)]
fn collect_needed_template_names(
    protocol: &WebUIProtocol,
    entry_fragment_id: &str,
    request_path: &str,
    inventory_hex: &str,
) -> (Vec<String>, String) {
    let protocol = Protocol::new(protocol.clone());
    let json = protocol
        .render_partial(
            Value::Object(serde_json::Map::new()),
            entry_fragment_id,
            request_path,
            inventory_hex,
        )
        .unwrap();
    let response: Value = serde_json::from_str(&json).unwrap();
    let names = response["templates"]
        .as_object()
        .map(|templates| templates.keys().cloned().collect())
        .unwrap_or_default();
    let inventory = response["inventory"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    (names, inventory)
}

/// Forward requests under `/api/*` to the user's API server.
async fn handle_api_proxy(
    req: HttpRequest,
    body: web::Bytes,
    context: web::Data<ServerContext>,
) -> HttpResponse {
    handle_api_proxy_with_timeout(req, body, context, API_RESPONSE_TIMEOUT).await
}

async fn handle_api_proxy_with_timeout(
    req: HttpRequest,
    body: web::Bytes,
    context: web::Data<ServerContext>,
    timeout: Duration,
) -> HttpResponse {
    let Some(api) = &context.api else {
        return HttpResponse::NotFound().body("Not Found");
    };

    let uri = req.uri();
    let path_and_query = uri
        .path_and_query()
        .map_or(uri.path(), |value| value.as_str());
    const API_URL_PREFIX: &str = "http://127.0.0.1:";
    const MAX_PORT_DIGITS: usize = 5;
    let mut url =
        String::with_capacity(API_URL_PREFIX.len() + MAX_PORT_DIGITS + path_and_query.len());
    url.push_str(API_URL_PREFIX);
    // Write the port digits straight into the reserved capacity instead of
    // allocating a temporary `String` via `to_string()` on the proxy hot path.
    use std::fmt::Write as _;
    let _ = write!(url, "{}", api.port);
    url.push_str(path_and_query);

    let method = match reqwest::Method::from_bytes(req.method().as_str().as_bytes()) {
        Ok(method) => method,
        Err(error) => {
            return HttpResponse::BadRequest().body(format!("Invalid API proxy method: {error}"));
        }
    };
    let mut proxy_req = api.client.request(method, &url);

    // Forward content-type header if present
    if let Some(ct) = req.headers().get("content-type") {
        proxy_req = proxy_req.header(reqwest::header::CONTENT_TYPE, ct.as_bytes());
    }

    let result = send_bounded_api_request(proxy_req.body(body), timeout).await;

    match result {
        Ok(resp) => {
            let status = resp.status();
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .map(|value| value.as_bytes().to_vec());
            match read_bounded_body(resp, MAX_BUFFERED_API_BODY_BYTES).await {
                Ok(response_body) => {
                    let status = match actix_web::http::StatusCode::from_u16(status.as_u16()) {
                        Ok(status) => status,
                        Err(error) => {
                            return HttpResponse::BadGateway()
                                .body(format!("Invalid API proxy status: {error}"));
                        }
                    };
                    let mut builder = HttpResponse::build(status);
                    if let Some(content_type) = content_type {
                        match actix_web::http::header::HeaderValue::from_bytes(&content_type) {
                            Ok(value) => {
                                builder
                                    .insert_header((actix_web::http::header::CONTENT_TYPE, value));
                            }
                            Err(error) => {
                                return HttpResponse::BadGateway()
                                    .body(format!("Invalid API proxy content type: {error}"));
                            }
                        }
                    }
                    builder.body(response_body)
                }
                Err(e) => HttpResponse::BadGateway().body(format!("API proxy body error: {e}")),
            }
        }
        Err(e) => HttpResponse::BadGateway().body(format!("API proxy error: {e}")),
    }
}

async fn handle_not_found() -> HttpResponse {
    HttpResponse::NotFound().body("Not Found")
}

// ── File watcher ────────────────────────────────────────────────────────

/// Filesystem-event debounce window. Editors often save in multiple
/// bursts; coalescing into one rebuild per burst feels right.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(50);

/// Configuration for the file watcher.
struct WatcherConfig {
    watch_paths: Vec<PathBuf>,
    projection_manifests: Vec<PathBuf>,
    state: Arc<Mutex<SharedState>>,
    render_config: RenderConfig,
    livereload: LiveReload,
    /// Warnings already printed by the initial build, used to seed rebuild
    /// dedup so they are not re-printed on the next rebuild.
    initial_warnings: Vec<String>,
}

/// Start a debounced filesystem watcher that rebuilds and re-renders
/// when template, data, or asset files change. Keep both returned handles
/// alive for the lifetime of the server.
fn start_file_watcher(
    config: WatcherConfig,
) -> Result<(
    webui_dev_server::WatcherHandle,
    webui_dev_server::RebuildWorker,
)> {
    let WatcherConfig {
        watch_paths,
        projection_manifests,
        state,
        render_config,
        livereload,
        initial_warnings,
    } = config;

    // The shared rebuild worker handles tick coalescing, success/error
    // reporting (rolling line + timestamps), and livereload broadcast.
    // The closure here is just the cli-specific render-and-update step.
    //
    // Rebuild advisories are deduplicated: a full-app rebuild fires on every
    // watched change, but a warning is only worth printing when it first
    // appears. `seen` holds the previous rebuild's warning set (seeded with the
    // initial build's), so editing an unrelated file does not re-spam unchanged
    // warnings. A resolved-then-reintroduced warning prints again. Errors are
    // intentionally not deduplicated — a broken build is surfaced every rebuild.
    let lr_for_inject = livereload.clone();
    let mut seen: HashSet<String> = initial_warnings.into_iter().collect();
    let state_for_rebuild = Arc::clone(&state);
    let retry_state = Arc::clone(&state);
    let metafile_ignore = render_config.metafile.clone();
    let modules_ignore = render_config.modules_out.clone();
    let worker = webui_dev_server::spawn_rebuild_worker(livereload, move || {
        let warnings =
            rebuild_and_update_state(&render_config, &lr_for_inject, &state_for_rebuild)?;
        let warnings = take_new_warnings(&mut seen, warnings);
        Ok(watch_warning_displays(warnings))
    });
    let retry_unchanged_when = Arc::new(move || {
        retry_state
            .lock()
            .is_ok_and(|state| state.rebuild_error.is_some())
    });

    let ignore = watcher_ignore_paths(metafile_ignore.as_deref(), modules_ignore.as_deref());

    let tick_tx = worker.sender();
    let watcher = spawn_watcher(
        WatchConfig {
            paths: watch_paths,
            explicit_files: projection_manifests,
            ignore,
            debounce: WATCH_DEBOUNCE,
            retry_unchanged_when: Some(retry_unchanged_when),
        },
        move |paths: Vec<std::path::PathBuf>| {
            // Forward the changed paths so the rebuild line can name the
            // triggering file. If the worker thread has already terminated,
            // ignore send errors.
            let _ = tick_tx.try_send(paths);
        },
    )?;
    Ok((watcher, worker))
}

// Keep diagnostics intact until the CLI chooses JSON or terminal presentation.
fn take_new_warnings(seen: &mut HashSet<String>, current: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    let mut current_keys = HashSet::with_capacity(current.len());
    for diag in current {
        let key = diag.body();
        if !seen.contains(&key) && !current_keys.contains(&key) {
            warnings.push(diag);
        }
        current_keys.insert(key);
    }
    *seen = current_keys;
    warnings
}

fn watch_warning_displays(warnings: Vec<Diagnostic>) -> Vec<String> {
    use crate::utils::output::{self, OutputFormat};
    if output::format() == OutputFormat::Json {
        for warning in &warnings {
            output::warning_diagnostic(warning);
        }
        Vec::new()
    } else {
        warnings
            .iter()
            .map(output::styled_diagnostic_body)
            .collect()
    }
}

fn rebuild_and_update_state(
    render_config: &RenderConfig,
    livereload: &LiveReload,
    state: &Arc<Mutex<SharedState>>,
) -> Result<Vec<Diagnostic>, webui_dev_server::RebuildError> {
    match build_and_render(render_config, Some(livereload)) {
        Ok(result) => match state.lock() {
            Ok(mut s) => {
                s.rendered_html = result.html;
                s.css_files = result.css_files;
                s.component_assets = result.component_assets;
                s.lazy_packs = result.lazy_packs;
                s.protocol = Some(result.protocol);
                s.state_data = Some(Arc::new(result.state_data));
                s.token_css = result.token_css.map(Arc::new);
                s.rebuild_error = None;
                // The rebuild worker prints these under the "rebuilt" line.
                Ok(result.warnings)
            }
            Err(_) => Err(webui_dev_server::RebuildError::plain(
                "shared state mutex poisoned".to_owned(),
            )),
        },
        Err(err) => {
            let (display, message) = crate::utils::output::build_error_renderings(&err);
            if let Ok(mut s) = state.lock() {
                s.rebuild_error = Some(message.clone());
            }
            Err(webui_dev_server::RebuildError::new(display, message))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::body::to_bytes;
    use actix_web::http::StatusCode;
    use actix_web::test as actix_test;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use webui_protocol::{
        ComponentData, FragmentList, WebUIFragment, WebUIProtocol, WebUiFragmentRoute,
    };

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

    fn test_http_client() -> reqwest::Client {
        build_http_client().unwrap()
    }

    fn test_api_context(port: u16) -> ApiContext {
        ApiContext {
            port,
            client: test_http_client(),
        }
    }

    #[test]
    fn static_server_context_does_not_build_http_client() {
        let api = build_api_context_with(None, || {
            Err(anyhow::anyhow!("HTTP client builder must not run"))
        })
        .unwrap();

        assert!(api.is_none());
    }

    fn test_server_context(api_port: u16) -> web::Data<ServerContext> {
        web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: "<html><body>ok</body></html>".to_string(),
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: HashMap::new(),
                protocol: None,
                state_data: None,
                token_css: None,
                rebuild_error: None,
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: Some(test_api_context(api_port)),
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        })
    }

    pub(super) fn test_route_context(protocol: Arc<Protocol>) -> web::Data<ServerContext> {
        web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: "<html><body>ok</body></html>".to_string(),
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: HashMap::new(),
                protocol: Some(protocol),
                state_data: Some(Arc::new(Value::Object(serde_json::Map::new()))),
                token_css: None,
                rebuild_error: None,
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: None,
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        })
    }

    fn dotted_route_protocol() -> Arc<Protocol> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/docs/:version".to_string(),
                    fragment_id: "docs-page".to_string(),
                    exact: true,
                    keep_alive: false,
                    ..Default::default()
                })],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "docs-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<main>docs</main>")],
                contains_boundary: false,
            },
        );
        Arc::new(Protocol::new(WebUIProtocol::with_tokens(
            fragments,
            Vec::new(),
        )))
    }

    fn start_request_target_server() -> (u16, actix_web::dev::ServerHandle, Arc<Mutex<Vec<String>>>)
    {
        let request_targets = Arc::new(Mutex::new(Vec::new()));
        let server_targets = Arc::clone(&request_targets);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = HttpServer::new(move || {
            let request_targets = Arc::clone(&server_targets);
            App::new().default_service(web::to(move |req: HttpRequest| {
                let request_targets = Arc::clone(&request_targets);
                async move {
                    let request_target = req.uri().path_and_query().map_or_else(
                        || req.path().to_string(),
                        |value| value.as_str().to_string(),
                    );
                    request_targets.lock().unwrap().push(request_target.clone());
                    HttpResponse::Ok().json(serde_json::json!({
                        "state": { "requestTarget": request_target }
                    }))
                }
            }))
        })
        .listen(listener)
        .unwrap()
        .run();
        let handle = server.handle();
        actix_web::rt::spawn(server);
        (port, handle, request_targets)
    }

    fn start_http_client_test_server() -> (u16, actix_web::dev::ServerHandle) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = HttpServer::new(|| {
            App::new()
                .route(
                    "/redirect",
                    web::get().to(|| async {
                        HttpResponse::Found()
                            .insert_header(("location", "/target"))
                            .finish()
                    }),
                )
                .route(
                    "/target",
                    web::get().to(|| async { HttpResponse::Ok().body("redirect followed") }),
                )
                .route(
                    "/api/redirect",
                    web::get().to(|| async {
                        HttpResponse::Found()
                            .insert_header(("location", "/api/target"))
                            .finish()
                    }),
                )
                .route(
                    "/api/target",
                    web::get().to(|| async { HttpResponse::Ok().body("redirect followed") }),
                )
                .route(
                    "/exact",
                    web::get().to(|| async {
                        let chunks = vec![
                            Ok::<_, actix_web::Error>(web::Bytes::from(vec![
                                b'a';
                                MAX_BUFFERED_API_BODY_BYTES
                                    - 1
                            ])),
                            Ok(web::Bytes::from_static(b"b")),
                        ];
                        HttpResponse::Ok().streaming(tokio_stream::iter(chunks))
                    }),
                )
                .route(
                    "/over",
                    web::get().to(|| async {
                        let chunks = vec![
                            Ok::<_, actix_web::Error>(web::Bytes::from(vec![
                                b'a';
                                MAX_BUFFERED_API_BODY_BYTES
                            ])),
                            Ok(web::Bytes::from_static(b"b")),
                        ];
                        HttpResponse::Ok().streaming(tokio_stream::iter(chunks))
                    }),
                )
                .route(
                    "/stall",
                    web::get().to(|| async { std::future::pending::<HttpResponse>().await }),
                )
                .route(
                    "/slow-stream",
                    web::get().to(|| async {
                        let (tx, rx) = tokio::sync::mpsc::channel(1);
                        actix_web::rt::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(750)).await;
                            let _ = tx
                                .send(Ok::<_, actix_web::Error>(web::Bytes::from_static(
                                    b"late stream chunk",
                                )))
                                .await;
                        });
                        HttpResponse::Ok()
                            .content_type(streaming_api::MEDIA_TYPE)
                            .streaming(tokio_stream::wrappers::ReceiverStream::new(rx))
                    }),
                )
        })
        .listen(listener)
        .unwrap()
        .run();
        let handle = server.handle();
        actix_web::rt::spawn(server);
        (port, handle)
    }

    #[actix_web::test]
    async fn test_http_client_disables_redirects() {
        let (port, handle) = start_http_client_test_server();
        let response = test_http_client()
            .get(format!("http://127.0.0.1:{port}/redirect"))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), reqwest::StatusCode::FOUND);
        assert_eq!(
            response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok()),
            Some("/target")
        );

        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn test_api_body_limit_accepts_exact_boundary_and_rejects_chunked_overflow() {
        let (port, handle) = start_http_client_test_server();
        let client = test_http_client();

        let exact_response = client
            .get(format!("http://127.0.0.1:{port}/exact"))
            .send()
            .await
            .unwrap();
        assert_eq!(exact_response.content_length(), None);
        let exact = read_bounded_body(exact_response, MAX_BUFFERED_API_BODY_BYTES)
            .await
            .unwrap();
        assert_eq!(exact.len(), MAX_BUFFERED_API_BODY_BYTES);

        let over_response = client
            .get(format!("http://127.0.0.1:{port}/over"))
            .send()
            .await
            .unwrap();
        assert_eq!(over_response.content_length(), None);
        let error = read_bounded_body(over_response, MAX_BUFFERED_API_BODY_BYTES)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            BufferedBodyError::TooLarge {
                limit: MAX_BUFFERED_API_BODY_BYTES
            }
        ));

        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn test_stalled_state_and_proxy_requests_time_out() {
        let (port, handle) = start_http_client_test_server();
        let timeout = Duration::from_millis(20);
        let client = test_http_client();

        let state_error = fetch_api_state_with_timeout(&client, port, "/stall", timeout)
            .await
            .unwrap_err();
        assert!(state_error.contains("timed out"), "{state_error}");

        let context = test_server_context(port);
        let request = actix_test::TestRequest::get()
            .uri("/stall")
            .to_http_request();
        let response =
            handle_api_proxy_with_timeout(request, web::Bytes::new(), context, timeout).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = to_bytes(response.into_body()).await.unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains("timed out"),
            "{}",
            String::from_utf8_lossy(&body)
        );

        handle.stop(false).await;
    }

    #[actix_web::test]
    async fn test_streaming_api_body_has_no_total_response_timeout() {
        let (port, handle) = start_http_client_test_server();
        let request = test_http_client()
            .get(format!("http://127.0.0.1:{port}/slow-stream"))
            .header(reqwest::header::ACCEPT, streaming_api::ACCEPT);
        let (response, _) = send_api_stream_candidate(request, Duration::from_millis(500))
            .await
            .unwrap();

        let body = read_bounded_body(response, MAX_BUFFERED_API_BODY_BYTES)
            .await
            .unwrap();
        assert_eq!(body, b"late stream chunk");

        handle.stop(true).await;
    }

    #[test]
    fn test_take_new_warnings_suppresses_repeats_and_surfaces_changes() {
        // `take_new_warnings` dedupes on each diagnostic's plain `body()` and
        // returns the diagnostic objects for the newly-appeared warnings.
        fn warn(token: &str) -> Diagnostic {
            Diagnostic::warning(format!("unthemed CSS token --{token}"))
        }
        let key = |token: &str| warn(token).body();

        // Seed with the initial build's warning (mirrors run(), keyed by body()).
        let mut seen: HashSet<String> = [key("colr-brand")].into_iter().collect();

        // Unrelated rebuild: same warning set → nothing new to print.
        assert!(take_new_warnings(&mut seen, vec![warn("colr-brand")]).is_empty());

        // A new warning appears → only the new one is surfaced.
        let new = take_new_warnings(&mut seen, vec![warn("colr-brand"), warn("colr-accent")]);
        assert_eq!(new.len(), 1);
        assert!(new[0].body().contains("--colr-accent"), "{:?}", new[0]);

        // Both persist → silent.
        assert!(
            take_new_warnings(&mut seen, vec![warn("colr-brand"), warn("colr-accent")]).is_empty()
        );

        // `colr-brand` resolved (only accent remains) → still silent (resolutions
        // aren't re-announced), but `seen` now drops it.
        assert!(take_new_warnings(&mut seen, vec![warn("colr-accent")]).is_empty());

        // `colr-brand` reintroduced → surfaced again because it left the set.
        let reintroduced =
            take_new_warnings(&mut seen, vec![warn("colr-brand"), warn("colr-accent")]);
        assert_eq!(reintroduced.len(), 1);
        assert!(
            reintroduced[0].body().contains("--colr-brand"),
            "{:?}",
            reintroduced[0]
        );
    }

    #[test]
    fn test_build_and_render_selects_fast_plugin_versions() {
        let app = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><my-card></my-card></body></html>",
            ),
            ("my-card.html", "<span>{{name}}</span>"),
            ("state.json", r#"{"name":"Alice"}"#),
        ]);

        let render = |plugin| {
            let config = RenderConfig {
                app_args: AppArgs {
                    app: app.path().to_path_buf(),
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
                app_dir: app.path().to_path_buf(),
                state_file: Some(app.path().join("state.json")),
                token_file: None,
                component_asset_roots: Vec::new(),
                modules_out: None,
                publishes_lazy_scripts: false,
                metafile: None,
                base_path: None,
            };
            build_and_render(&config, None).unwrap().html
        };

        let fast = render(Some(Plugin::Fast));
        assert!(fast.contains("<!--fe-b$$start$$0$$name$$fe-b-->"));
        assert!(!fast.contains("<!--fe:b-->"));
        assert!(fast.contains("id=\"webui-data\""));
        assert!(!fast.contains("window.__webui"));
        assert!(!fast.contains(r#""templates""#));
        assert!(!fast.contains("templateFns"));

        let fast_v2 = render(Some(Plugin::FastV2));
        assert!(fast_v2.contains("<!--fe-b$$start$$0$$name$$fe-b-->"));
        assert!(!fast_v2.contains("<!--fe:b-->"));
        assert!(fast_v2.contains("id=\"webui-data\""));
        assert!(!fast_v2.contains("window.__webui"));
        assert!(!fast_v2.contains(r#""templates""#));
        assert!(!fast_v2.contains("templateFns"));

        let fast_v3 = render(Some(Plugin::FastV3));
        assert!(fast_v3.contains("<!--fe:b-->"));
        assert!(!fast_v3.contains("<!--fe-b$$start$$"));
        assert!(fast_v3.contains("id=\"webui-data\""));
        assert!(!fast_v3.contains("window.__webui"));
        assert!(!fast_v3.contains(r#""templates""#));
        assert!(!fast_v3.contains("templateFns"));
    }

    #[test]
    fn test_build_and_render_without_watch_has_no_hmr_script() {
        let app = create_app_dir(&[("index.html", "<h1>Hello</h1>"), ("state.json", "{}")]);
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: Some(app.path().join("state.json")),
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let BuildRenderResult { html, .. } = build_and_render(&config, None).unwrap();
        assert!(!html.contains(HMR_ENDPOINT));
        assert!(!html.contains("EventSource"));
    }

    #[test]
    fn test_ensure_local_port_available_reports_port_in_use() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let error = ensure_local_port_available(port).unwrap_err();

        assert!(
            format!("{error:#}").contains(&format!("Port {port} on 127.0.0.1 is already in use"))
        );
        drop(listener);
    }

    #[test]
    fn test_build_and_render_missing_state_file() {
        let app = create_app_dir(&[("index.html", "<h1>No State</h1>")]);
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: Some(app.path().join("state.json")),
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let hmr = LiveReload::new(HMR_ENDPOINT);
        let result = build_and_render(&config, Some(&hmr));
        assert!(result.is_err());
    }

    #[test]
    fn test_build_and_render_missing_template() {
        let app = create_app_dir(&[("state.json", "{}")]);
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: Some(app.path().join("state.json")),
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let hmr = LiveReload::new(HMR_ENDPOINT);
        let result = build_and_render(&config, Some(&hmr));
        assert!(result.is_err());
    }

    #[test]
    fn test_build_request_paths_handles_root_query() {
        assert_eq!(
            build_request_paths("", "q=shirt"),
            RequestPaths {
                route_path: "/".to_string(),
                request_path: "/?q=shirt".to_string(),
            }
        );
    }

    #[test]
    fn test_collect_needed_template_names_returns_active_route_payloads() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-app")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-app".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("mp-category-nav"),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/search/:category".to_string(),
                        fragment_id: "mp-page-search".to_string(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/product/:handle".to_string(),
                        fragment_id: "mp-page-product".to_string(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-category-nav".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<nav></nav>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-page-search".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-product-grid")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-product-grid".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div></div>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-page-product".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("mp-product-detail")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mp-product-detail".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<article></article>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol
            .components
            .entry("mp-page-search".to_string())
            .or_default()
            .template = "<f-template id=search></f-template>".to_string();
        protocol
            .components
            .entry("mp-page-product".to_string())
            .or_default()
            .template = "<f-template id=product></f-template>".to_string();
        let (needed, inventory) =
            collect_needed_template_names(&protocol, "index.html", "/search/shirts", "");

        assert_eq!(needed, vec!["mp-page-search".to_string()]);
        assert!(!needed.contains(&"mp-page-product".to_string()));
        assert!(!inventory.is_empty());
    }

    #[actix_web::test]
    async fn test_fetch_api_state_preserves_query_string() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = HttpServer::new(|| {
            App::new().route(
                "/search",
                web::get().to(|query: web::Query<HashMap<String, String>>| async move {
                    HttpResponse::Ok().json(serde_json::json!({
                        "state": {
                            "query": query.get("q").cloned().unwrap_or_default(),
                            "sort": query.get("sort").cloned().unwrap_or_default(),
                        }
                    }))
                }),
            )
        })
        .listen(listener)
        .unwrap()
        .run();

        let handle = server.handle();
        actix_web::rt::spawn(server);

        let state = fetch_api_state(&test_http_client(), port, "/search?q=shirt&sort=price-desc")
            .await
            .unwrap();

        assert_eq!(state["query"], "shirt");
        assert_eq!(state["sort"], "price-desc");

        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn test_route_state_fetch_preserves_encoded_request_target() {
        let request_targets = [
            "/projects/WebUI%20Fidelity%20Fixture?filter=space%20value",
            "/reviews/WebUI/ceo%2Fbranch?filter=slash%2Fvalue",
            "/discount/100%25?filter=percent%25value",
            "/city/Montr%C3%A9al?filter=unicode%C3%A9",
        ];
        let (port, handle, captured_targets) = start_request_target_server();
        let app = actix_test::init_service(
            App::new()
                .app_data(test_server_context(port))
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;

        for request_target in request_targets {
            let response = actix_test::call_service(
                &app,
                actix_test::TestRequest::get()
                    .uri(request_target)
                    .insert_header(("accept", "application/json"))
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
        }

        let expected: Vec<String> = request_targets
            .iter()
            .map(|target| (*target).to_string())
            .collect();
        assert_eq!(*captured_targets.lock().unwrap(), expected);
        handle.stop(true).await;
    }

    fn start_stream_status_server(status: StatusCode) -> (u16, actix_web::dev::ServerHandle) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = HttpServer::new(move || {
            App::new().default_service(web::to(move || async move {
                HttpResponse::build(status)
                    .content_type("application/x-webui-stream")
                    .body("streaming render capacity is temporarily exhausted")
            }))
        })
        .listen(listener)
        .unwrap()
        .run();
        let handle = server.handle();
        actix_web::rt::spawn(server);
        (port, handle)
    }

    fn streaming_fallback_context(api_port: u16) -> web::Data<ServerContext> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(
                    "<html><body><main>fallback rendered</main></body></html>",
                )],
                contains_boundary: false,
            },
        );
        let protocol = Arc::new(Protocol::new(WebUIProtocol::with_tokens(
            fragments,
            Vec::new(),
        )));
        web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: String::new(),
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: HashMap::new(),
                protocol: Some(protocol),
                state_data: Some(Arc::new(Value::Object(serde_json::Map::new()))),
                token_css: None,
                rebuild_error: None,
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: Some(test_api_context(api_port)),
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        })
    }

    /// A streaming API that refuses the request never produced a stream, so the
    /// dev server must degrade to a buffered render exactly like it does for a
    /// connection error — not hand the browser a raw upstream error body.
    #[actix_web::test]
    async fn test_streaming_api_error_status_degrades_to_a_rendered_page() {
        for status in [
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
        ] {
            let (port, handle) = start_stream_status_server(status);
            let context = streaming_fallback_context(port);

            let response = render_page_response(&context, "/", "/").await;

            assert_eq!(
                response.status(),
                StatusCode::OK,
                "upstream {status} must not surface as the page status",
            );
            let body = to_bytes(response.into_body()).await.unwrap();
            let body = String::from_utf8_lossy(&body);
            assert!(
                body.contains("fallback rendered"),
                "upstream {status} must still render the page, got: {body}",
            );
            handle.stop(true).await;
        }
    }

    fn fallback_kind_for_accept(accept: &str) -> SpaFallbackKind {
        let req = actix_test::TestRequest::default()
            .insert_header(("accept", accept))
            .to_http_request();
        spa_fallback_kind(&req)
    }

    #[test]
    fn test_spa_fallback_kind_honors_q_weights() {
        let cases = [
            ("application/json;q=0", SpaFallbackKind::None),
            ("text/html;q=0", SpaFallbackKind::None),
            (
                "text/html;q=0.8, application/json;q=0.9",
                SpaFallbackKind::Json,
            ),
            (
                "text/html;q=0.9, application/json;q=0.8",
                SpaFallbackKind::Html,
            ),
            ("text/html;q=1, application/json;q=1", SpaFallbackKind::Json),
            ("application/json", SpaFallbackKind::Json),
            (
                "application/x-ndjson, application/json",
                SpaFallbackKind::Json,
            ),
            (
                "application/x-ndjson, application/json;q=0",
                SpaFallbackKind::None,
            ),
            ("application/x-ndjson", SpaFallbackKind::None),
            ("application/x-ndjson;q=0", SpaFallbackKind::None),
            (
                "text/html;q=0.8, application/x-ndjson;q=0.9, application/json;q=0.9",
                SpaFallbackKind::Json,
            ),
            (
                "text/html;q=0.9, application/x-ndjson;q=0.9, application/json;q=0.8",
                SpaFallbackKind::Html,
            ),
            (
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                SpaFallbackKind::Html,
            ),
            ("APPLICATION/JSON ; Q=0.5", SpaFallbackKind::Json),
            ("application/json;q=not-a-number", SpaFallbackKind::Json),
            // Out-of-range q is malformed and falls back to the default 1.0, so
            // it neither wins tie-breaking nor disables the media type.
            ("text/html;q=2, application/json;q=1", SpaFallbackKind::Json),
            ("text/html;q=-1", SpaFallbackKind::Html),
            // Quoted parameters with embedded commas must not hide q=0
            (
                r#"application/json;profile="a,b";q=0, text/html"#,
                SpaFallbackKind::Html,
            ),
            // Higher-quality wildcard text/* prevents selecting lower-quality JSON
            ("text/*;q=1, application/json;q=0.5", SpaFallbackKind::None),
            (
                "text/html;q=0, text/*;q=1, application/json;q=0.5",
                SpaFallbackKind::Json,
            ),
        ];

        for (accept, expected) in cases {
            assert_eq!(fallback_kind_for_accept(accept), expected, "{accept}");
        }
    }

    #[actix_web::test]
    async fn test_spa_fallback_allows_encoded_dot_route_parameter() {
        let request_target = "/discount/100%2E5?filter=x";
        let (port, handle, captured_targets) = start_request_target_server();
        let app = actix_test::init_service(
            App::new()
                .app_data(test_server_context(port))
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri(request_target)
                .insert_header(("accept", "application/json"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let captured = match captured_targets.lock() {
            Ok(targets) => targets.clone(),
            Err(error) => panic!("captured targets mutex poisoned: {error}"),
        };
        assert_eq!(captured, vec![request_target.to_string()]);
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn test_spa_fallback_allows_literal_dot_html_route() {
        let app = actix_test::init_service(
            App::new()
                .app_data(test_route_context(dotted_route_protocol()))
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/docs/v2.1")
                .insert_header(("accept", "text/html,application/xhtml+xml"))
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[actix_web::test]
    async fn test_spa_fallback_rejects_missing_asset_intent() {
        let app = actix_test::init_service(
            App::new()
                .app_data(test_route_context(dotted_route_protocol()))
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/missing.js")
                .insert_header(("accept", "text/javascript,*/*;q=0.1"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/users/john.doe")
                .insert_header(("accept", "*/*"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/docs/v2.1")
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[actix_web::test]
    async fn test_foreign_host_cannot_reach_server_routes_or_api_proxy() {
        let (port, handle, captured_targets) = start_request_target_server();
        let host_policy = host::HostPolicy::new(3000, &[]).unwrap();
        let app = actix_test::init_service(serve_app(
            test_server_context(port),
            Some(web::Data::new(LiveReload::new(HMR_ENDPOINT))),
            host_policy,
        ))
        .await;

        let allowed = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/healthy")
                .insert_header(("host", "play.xbox.localhost:3000"))
                .to_request(),
        )
        .await;
        assert_eq!(allowed.status(), StatusCode::OK);

        for path in [
            "/",
            "/index.html",
            "/static.css",
            "/_webui/templates",
            HMR_ENDPOINT,
            "/api/action",
        ] {
            let request = if path == "/api/action" {
                actix_test::TestRequest::post()
            } else {
                actix_test::TestRequest::get()
            };
            let response = actix_test::call_service(
                &app,
                request
                    .uri(path)
                    .insert_header(("host", "attacker.example:3000"))
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        }
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/")
                .insert_header(("host", "attacker.example:3000"))
                .insert_header(("accept", "application/json"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(*captured_targets.lock().unwrap(), ["/api/healthy"]);
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn test_api_proxy_preserves_encoded_request_target() {
        let request_targets = [
            "/api/projects/WebUI%20Fidelity%20Fixture?filter=space%20value",
            "/api/reviews/WebUI/ceo%2Fbranch?filter=slash%2Fvalue",
            "/api/discount/100%25?filter=percent%25value",
            "/api/city/Montr%C3%A9al?filter=unicode%C3%A9",
        ];
        let (port, handle, captured_targets) = start_request_target_server();
        let app = actix_test::init_service(
            App::new()
                .app_data(test_server_context(port))
                .route("/api/{tail:.*}", web::route().to(handle_api_proxy)),
        )
        .await;

        for request_target in request_targets {
            let response = actix_test::call_service(
                &app,
                actix_test::TestRequest::get()
                    .uri(request_target)
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
        }

        let expected: Vec<String> = request_targets
            .iter()
            .map(|target| (*target).to_string())
            .collect();
        assert_eq!(*captured_targets.lock().unwrap(), expected);
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn test_api_proxy_relays_redirect_status_without_following() {
        let (port, handle) = start_http_client_test_server();
        let app = actix_test::init_service(
            App::new()
                .app_data(test_server_context(port))
                .route("/api/{tail:.*}", web::route().to(handle_api_proxy)),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/api/redirect")
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::FOUND);
        handle.stop(true).await;
    }

    #[test]
    fn test_watch_paths_excludes_servedir() {
        // serve_dir is intentionally NOT watched: it is the destination
        // for client bundles written by other tools (esbuild, pnpm,
        // E2E harness). Watching it would cause spurious livereload
        // broadcasts during E2E runs.
        let dir = create_app_dir(&[("state.json", "{}"), ("public/x.css", "")]);
        let paths = ServePaths {
            app_dir: dir.path().to_path_buf(),
            state_file: Some(dir.path().join("state.json")),
            serve_dir: Some(dir.path().join("public")),
            modules_out: None,
            metafile: None,
        };
        let watched = paths.watch_paths();
        assert_eq!(watched.len(), 2);
        assert!(watched.contains(&dir.path().to_path_buf()));
        assert!(watched.contains(&dir.path().join("state.json")));
        assert!(!watched.contains(&dir.path().join("public")));
    }

    #[test]
    fn test_build_and_render_hello_world_example() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let app_dir = manifest_dir.join("../../examples/app/hello-world/src");
        let config = RenderConfig {
            app_args: AppArgs {
                app: app_dir.clone(),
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
            app_dir,
            state_file: Some(manifest_dir.join("../../examples/app/hello-world/data/state.json")),
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let lr = LiveReload::new(HMR_ENDPOINT);
        let BuildRenderResult { html, .. } = build_and_render(&config, Some(&lr)).unwrap();
        assert!(html.contains("Hello, WebUI!"));
        assert!(html.contains("Ali"));
        assert!(html.contains("Mohamed Mansour"));
        // HMR script should be injected
        assert!(html.contains(HMR_ENDPOINT));
    }

    #[actix_web::test]
    async fn test_route_precedence_over_asset_catch_all() {
        let livereload = LiveReload::new(HMR_ENDPOINT);
        let lr_endpoint = livereload.endpoint().to_string();
        let context = web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: "<html><body>ok</body></html>".to_string(),
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: HashMap::new(),
                protocol: None,
                state_data: None,
                token_css: None,
                rebuild_error: None,
                entry: "index.html".to_string(),
            })),
            livereload: Some(livereload.clone()),
            assets_dir: None,
            component_assets_dir: None,
            api: None,
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        });

        let app = actix_test::init_service(
            App::new()
                .app_data(context.clone())
                .app_data(web::Data::new(livereload))
                .route("/", web::get().to(handle_index))
                .route("/index.html", web::get().to(handle_index))
                .route(&lr_endpoint, web::get().to(sse_handler))
                .route("/{tail:.*}", web::get().to(handle_asset))
                .default_service(web::route().to(handle_not_found)),
        )
        .await;

        // SSE endpoint takes precedence over the catch-all asset route.
        let lr_response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri(HMR_ENDPOINT)
                .to_request(),
        )
        .await;
        assert_eq!(lr_response.status(), StatusCode::OK);
        let content_type = lr_response
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap_or("").to_string())
            .unwrap_or_default();
        assert!(
            content_type.starts_with("text/event-stream"),
            "expected SSE content-type, got {content_type:?}"
        );

        let index_response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/index.html")
                .to_request(),
        )
        .await;
        assert_eq!(index_response.status(), StatusCode::OK);

        let index_body = actix_test::read_body(index_response).await;
        assert_eq!(
            index_body,
            web::Bytes::from_static(b"<html><body>ok</body></html>")
        );
    }

    #[actix_web::test]
    async fn test_refresh_after_rebuild_error_reports_error_instead_of_stale_html() {
        let livereload = LiveReload::new(HMR_ENDPOINT);
        let context = web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: "<html><body>stale ok</body></html>".to_string(),
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: HashMap::new(),
                protocol: None,
                state_data: None,
                token_css: None,
                rebuild_error: Some(
                    "missing theme token [missing-theme-token]\n    --token-c".to_string(),
                ),
                entry: "index.html".to_string(),
            })),
            livereload: Some(livereload),
            assets_dir: None,
            component_assets_dir: None,
            api: None,
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        });

        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/", web::get().to(handle_index)),
        )
        .await;

        let response =
            actix_test::call_service(&app, actix_test::TestRequest::get().uri("/").to_request())
                .await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = String::from_utf8(actix_test::read_body(response).await.to_vec()).unwrap();
        assert!(body.contains("missing-theme-token"), "body: {body}");
        assert!(body.contains("--token-c"), "body: {body}");
        assert!(body.contains("EventSource"), "body: {body}");
        assert!(body.contains(HMR_ENDPOINT), "body: {body}");
        assert!(!body.contains("stale ok"), "body: {body}");
    }

    #[actix_web::test]
    async fn json_partial_http_response_matches_projected_string_api() {
        let dir = create_app_dir(&[
            ("index.html", "<route path=\"/\" component=\"home-page\" />"),
            ("home-page.html", "<p>{{name}}</p>"),
        ]);
        let built = webui::build(webui::BuildOptions {
            app_dir: dir.path().to_path_buf(),
            plugin: Some(webui::Plugin::WebUI),
            ..Default::default()
        })
        .unwrap();
        let protocol = Arc::new(Protocol::new(built.protocol));
        let state = serde_json::json!({
            "name": "Ada",
            "unused": ["not client state"],
            "$webui": {"bodyEnd": "<script>host-only</script>"}
        });
        let expected = protocol
            .render_partial(state.clone(), "index.html", "/", "")
            .unwrap();
        let context = test_route_context(protocol);
        context.state.lock().unwrap().state_data = Some(Arc::new(state));
        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/", web::get().to(handle_index)),
        )
        .await;
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/")
                .insert_header(("accept", "application/json"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = actix_test::read_body(response).await;
        assert_eq!(body.as_ref(), expected.as_bytes());
        let wire: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(wire["state"], serde_json::json!({"name": "Ada"}));
    }

    #[actix_web::test]
    async fn ndjson_accept_header_receives_buffered_json_content_type() {
        let dir = create_app_dir(&[
            ("index.html", "<route path=\"/\" component=\"home-page\" />"),
            ("home-page.html", "<p>{{name}}</p>"),
        ]);
        let built = webui::build(webui::BuildOptions {
            app_dir: dir.path().to_path_buf(),
            plugin: Some(webui::Plugin::WebUI),
            ..Default::default()
        })
        .unwrap();
        let protocol = Arc::new(Protocol::new(built.protocol));
        let context = test_route_context(protocol);
        context.state.lock().unwrap().state_data = Some(Arc::new(serde_json::json!({
            "name": "Ada"
        })));
        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/", web::get().to(handle_index)),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/")
                .insert_header(("accept", "application/x-ndjson, application/json"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            Some("application/json"),
            "buffered partial for `application/x-ndjson, application/json` must return application/json"
        );
        let body: Value = serde_json::from_slice(&actix_test::read_body(response).await)
            .expect("buffered partial should be valid JSON");
        assert_eq!(body["state"], serde_json::json!({"name": "Ada"}));

        // Explicitly forbidding application/json must not receive application/json.
        let forbidden = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/")
                .insert_header(("accept", "application/x-ndjson, application/json;q=0"))
                .to_request(),
        )
        .await;
        assert_ne!(
            forbidden
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            Some("application/json"),
            "forbidden application/json;q=0 must not receive application/json"
        );
    }

    #[actix_web::test]
    async fn component_template_http_response_matches_protocol_api() {
        let mut document = WebUIProtocol::default();
        document.components.insert(
            "first-card".to_string(),
            ComponentData {
                template: "<p>first</p>".to_string(),
                ..Default::default()
            },
        );
        document.components.insert(
            "second-card".to_string(),
            ComponentData {
                template: "<p>second</p>".to_string(),
                ..Default::default()
            },
        );
        let protocol = Arc::new(Protocol::new(document));
        let expected = protocol
            .render_component_templates(&["first-card", "second-card"], "")
            .unwrap();
        let context = test_route_context(protocol);
        let app = actix_test::init_service(App::new().app_data(context).route(
            "/_webui/templates",
            web::get().to(handle_component_templates),
        ))
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/_webui/templates?t=first-card,second-card")
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(&actix_test::read_body(response).await).unwrap();
        assert_eq!(body, expected);
    }

    #[actix_web::test]
    async fn component_template_rebuild_error_precedes_stale_protocol() {
        let protocol = Arc::new(Protocol::new(WebUIProtocol::default()));
        let context = test_route_context(protocol);
        context.state.lock().unwrap().rebuild_error = Some("template rebuild failed".to_string());
        let app = actix_test::init_service(App::new().app_data(context).route(
            "/_webui/templates",
            web::get().to(handle_component_templates),
        ))
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/_webui/templates?t=stale-card")
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body: Value = serde_json::from_slice(&actix_test::read_body(response).await).unwrap();
        assert_eq!(body["error"], "template rebuild failed");
    }

    #[test]
    fn component_template_render_releases_shared_state_lock() {
        const COMPONENT_COUNT: usize = 256;
        const TEMPLATE_BYTES: usize = 64 * 1024;

        let template = "x".repeat(TEMPLATE_BYTES);
        let mut document = WebUIProtocol::default();
        let mut query = String::from("/_webui/templates?t=");
        for index in 0..COMPONENT_COUNT {
            let tag = format!("large-card-{index}");
            if index > 0 {
                query.push(',');
            }
            query.push_str(&tag);
            document.components.insert(
                tag,
                ComponentData {
                    template: template.clone(),
                    ..Default::default()
                },
            );
        }
        let protocol = Arc::new(Protocol::new(document));
        let context = test_route_context(Arc::clone(&protocol));
        let render_context = context.clone();
        let render_thread = std::thread::spawn(move || {
            let request = actix_test::TestRequest::get().uri(&query).to_http_request();
            actix_web::rt::System::new().block_on(async move {
                handle_component_templates(request, render_context)
                    .await
                    .status()
            })
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut lock_released_during_render = false;
        while std::time::Instant::now() < deadline {
            if let Ok(_state) = context.state.try_lock() {
                if Arc::strong_count(&protocol) >= 3 {
                    lock_released_during_render = true;
                    break;
                }
            }
            std::thread::yield_now();
        }

        let status = render_thread.join().unwrap();
        assert!(
            lock_released_during_render,
            "component template rendering must not hold the rebuild-state mutex"
        );
        assert_eq!(status, StatusCode::OK);
    }

    #[actix_web::test]
    async fn partial_serialization_errors_are_valid_json() {
        let response = partial_error_response("invalid \"metadata\"\n");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = to_bytes(response.into_body()).await.unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"], "invalid \"metadata\"\n");
    }

    #[actix_web::test]
    async fn test_json_partial_rebuild_error_skips_api_state_fetch() {
        let api_hits = Arc::new(AtomicUsize::new(0));
        let api_hits_for_server = Arc::clone(&api_hits);
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = HttpServer::new(move || {
            let api_hits = Arc::clone(&api_hits_for_server);
            App::new().default_service(web::to(move || {
                let api_hits = Arc::clone(&api_hits);
                async move {
                    api_hits.fetch_add(1, Ordering::SeqCst);
                    HttpResponse::Ok()
                        .content_type("application/json")
                        .body(r#"{"state":{"name":"api"}}"#)
                }
            }))
        })
        .listen(listener)
        .unwrap()
        .run();
        let handle = server.handle();
        actix_web::rt::spawn(server);

        let context = web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: "<html><body>stale ok</body></html>".to_string(),
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: HashMap::new(),
                protocol: None,
                state_data: None,
                token_css: None,
                rebuild_error: Some(
                    "missing theme token [missing-theme-token]\n    --token-c".to_string(),
                ),
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: Some(test_api_context(port)),
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        });

        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/", web::get().to(handle_index)),
        )
        .await;
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/")
                .insert_header(("accept", "application/json"))
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = String::from_utf8(actix_test::read_body(response).await.to_vec()).unwrap();
        assert!(body.contains("missing-theme-token"), "body: {body}");
        assert_eq!(api_hits.load(Ordering::SeqCst), 0);
        handle.stop(true).await;
    }

    #[actix_web::test]
    async fn test_html_render_rebuild_error_skips_api_state_fetch() {
        // An HTML (non-JSON) request with an API proxy configured must return
        // the stored rebuild error from the single state snapshot, without
        // reaching out to the API server first.
        let api_hits = Arc::new(AtomicUsize::new(0));
        let api_hits_for_server = Arc::clone(&api_hits);
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = HttpServer::new(move || {
            let api_hits = Arc::clone(&api_hits_for_server);
            App::new().default_service(web::to(move || {
                let api_hits = Arc::clone(&api_hits);
                async move {
                    api_hits.fetch_add(1, Ordering::SeqCst);
                    HttpResponse::Ok()
                        .content_type("application/json")
                        .body(r#"{"state":{"name":"api"}}"#)
                }
            }))
        })
        .listen(listener)
        .unwrap()
        .run();
        let handle = server.handle();
        actix_web::rt::spawn(server);

        let context = web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: "<html><body>stale ok</body></html>".to_string(),
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: HashMap::new(),
                protocol: None,
                state_data: None,
                token_css: None,
                rebuild_error: Some(
                    "missing theme token [missing-theme-token]\n    --token-c".to_string(),
                ),
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: Some(test_api_context(port)),
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        });

        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/", web::get().to(handle_index)),
        )
        .await;
        let response =
            actix_test::call_service(&app, actix_test::TestRequest::get().uri("/").to_request())
                .await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = String::from_utf8(actix_test::read_body(response).await.to_vec()).unwrap();
        assert!(body.contains("missing-theme-token"), "body: {body}");
        assert!(!body.contains("stale ok"), "body: {body}");
        assert_eq!(api_hits.load(Ordering::SeqCst), 0);
        handle.stop(true).await;
    }

    #[test]
    fn test_incremental_rebuild_failure_persists_error_for_refresh() {
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            (
                "my-card.css",
                ":host { --token-a: red; --foo-bar: var(--token-a, var(--token-b, var(--token-c))); }",
            ),
        ]);
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: None,
            token_file: Some(webui::TokenFile {
                themes: HashMap::from([(
                    "light".to_string(),
                    HashMap::from([("token-b".to_string(), "green".to_string())]),
                )]),
            }),
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let state = Arc::new(Mutex::new(SharedState {
            rendered_html: "<html><body>stale ok</body></html>".to_string(),
            css_files: HashMap::new(),
            component_assets: HashMap::new(),
            lazy_packs: HashMap::new(),
            protocol: None,
            state_data: None,
            token_css: None,
            rebuild_error: None,
            entry: "index.html".to_string(),
        }));
        let livereload = LiveReload::new(HMR_ENDPOINT);

        let result = rebuild_and_update_state(&config, &livereload, &state);

        assert!(result.is_err(), "missing token should fail rebuild");
        let error = state.lock().unwrap().rebuild_error.clone().unwrap();
        assert!(error.contains("missing-theme-token"), "error: {error}");
        assert!(error.contains("--token-c"), "error: {error}");
        // The error demands the missing `--token-c`, not the locally-defined
        // `--token-a` (which appears in the source snippet only as context).
        assert!(!error.contains("add --token-a"), "error: {error}");

        std::fs::write(
            app.path().join("my-card.css"),
            ":host { --foo-bar: var(--token-b); }",
        )
        .unwrap();
        assert!(
            rebuild_and_update_state(&config, &livereload, &state).is_ok(),
            "a later valid synchronization file must recover the rebuild loop"
        );
        assert!(state.lock().unwrap().rebuild_error.is_none());
    }

    #[test]
    fn test_incremental_rebuild_returns_theme_token_warnings() {
        // A literal-fallback token absent from the theme is a non-fatal
        // advisory; the rebuild succeeds and the worker is handed the warnings
        // to print under the "rebuilt" line.
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.css", ":host { color: var(--colr-brand, #000); }"),
        ]);
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: None,
            token_file: Some(webui::TokenFile {
                themes: HashMap::from([(
                    "light".to_string(),
                    HashMap::from([("color-brand".to_string(), "#abc".to_string())]),
                )]),
            }),
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let state = Arc::new(Mutex::new(SharedState {
            rendered_html: String::new(),
            css_files: HashMap::new(),
            component_assets: HashMap::new(),
            lazy_packs: HashMap::new(),
            protocol: None,
            state_data: None,
            token_css: None,
            rebuild_error: None,
            entry: "index.html".to_string(),
        }));
        let livereload = LiveReload::new(HMR_ENDPOINT);

        let warnings = match rebuild_and_update_state(&config, &livereload, &state) {
            Ok(warnings) => warnings,
            Err(_) => panic!("literal-fallback typo must not fail the rebuild"),
        };
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert!(
            warnings[0].body().contains("--colr-brand"),
            "warning: {}",
            warnings[0].body()
        );
        assert!(
            warnings[0].body().contains("did you mean --color-brand?"),
            "warning: {}",
            warnings[0].body()
        );
        assert!(state.lock().unwrap().rebuild_error.is_none());
    }

    #[test]
    fn test_build_and_render_trusts_theme_token_dependencies() {
        // `--brand` is optional because the CSS has a literal fallback. When a
        // theme defines it, serve should inject that value as-is and trust the
        // theme instead of failing on its internal `var(--missing)` reference.
        let app = create_app_dir(&[
            ("index.html", "<my-card></my-card>"),
            ("my-card.html", "<div>Card</div>"),
            ("my-card.css", ":host { color: var(--brand, #000); }"),
        ]);
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: None,
            token_file: Some(webui::TokenFile {
                themes: HashMap::from([(
                    "light".to_string(),
                    HashMap::from([("brand".to_string(), "var(--missing)".to_string())]),
                )]),
            }),
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };

        let result = build_and_render(&config, None).unwrap();
        let token_css = result.token_css.expect("resolved token css");
        assert_eq!(token_css["light"], "--brand: var(--missing);");
        assert!(
            result.warnings.is_empty(),
            "warnings: {:?}",
            result.warnings
        );
    }

    #[actix_web::test]
    async fn test_component_asset_publication_preserves_slow_readers_and_noop_identity() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>{{title}}</p>"),
            ("lazy-panel.css", ":host { color: red; }"),
            ("lazy-panel.ts", "export {};"),
        ]);
        let generated = app.path().join(".webui");
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: None,
            token_file: None,
            component_asset_roots: vec!["lazy-panel".to_string()],
            modules_out: Some(generated.clone()),
            publishes_lazy_scripts: true,
            metafile: None,
            base_path: None,
        };
        let result = build_and_render(&config, None).unwrap();
        let asset = result
            .component_assets
            .get("lazy-panel.webui.js")
            .unwrap_or_else(|| {
                panic!(
                    "expected lazy-panel.webui.js; got {:?}",
                    result.component_assets.keys().collect::<Vec<_>>()
                )
            });
        assert!(asset.contains("webui-component-asset"), "asset: {asset}");
        assert_eq!(
            fs::read_to_string(generated.join("lazy-panel.webui.js")).unwrap(),
            *asset
        );
        assert_eq!(result.component_assets.len(), 1, "only roots stay resident");
        let payload = fs::read_dir(generated.join("components"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let payload = fs::read_to_string(payload).unwrap();
        assert!(payload.contains(r#""templates":{"lazy-panel":"#));
        assert!(!payload.contains("requiredComponents"));
        let root = generated.join("lazy-panel.webui.js");
        let before = fs::metadata(&root).unwrap().modified().unwrap();
        build_and_render(&config, None).unwrap();
        assert_eq!(before, fs::metadata(&root).unwrap().modified().unwrap());

        let payload_name = fs::read_dir(generated.join("components"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .to_string_lossy()
            .into_owned();
        let mut context = Arc::try_unwrap(test_route_context(result.protocol).into_inner())
            .ok()
            .unwrap();
        context.component_assets_dir = Some(generated.clone());
        let context = web::Data::new(context);
        let service = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;
        for generation in ["B", "C", "D"] {
            fs::write(
                app.path().join("lazy-panel.html"),
                format!("<p>{generation}</p>"),
            )
            .unwrap();
            let rebuilt = build_and_render(&config, None).unwrap();
            assert_eq!(rebuilt.component_assets.len(), 1);
            let response = actix_test::call_service(
                &service,
                actix_test::TestRequest::get()
                    .uri(&format!("/components/{payload_name}"))
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                actix_test::read_body(response).await.as_ref(),
                payload.as_bytes()
            );
        }
    }

    #[test]
    fn test_rebuilds_publish_lazy_scripts_module_only_to_modules_out() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            (
                "app-shell.html",
                r#"<if condition="open" lazy><settings-panel></settings-panel></if>"#,
            ),
            ("settings-panel.html", "<p>Settings</p>"),
            ("settings-panel.ts", "export {};"),
        ]);
        let generated = app.path().join(".webui");
        let mut config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: None,
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: Some(generated.clone()),
            publishes_lazy_scripts: true,
            metafile: Some(app.path().join("build.meta.json")),
            base_path: None,
        };
        let result = build_and_render(&config, None).unwrap();
        assert!(result.has_lazy_scripts);
        let module_path = generated.join(webui::LAZY_SCRIPTS_MODULE);
        let module = fs::read_to_string(&module_path).unwrap();
        assert!(
            module.contains(r#""settings-panel": () => import("../settings-panel.ts"),"#),
            "{module}"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(app.path().join("build.meta.json")).unwrap()).unwrap();
        assert_eq!(
            report["lazyPacks"][0]["scripts"],
            serde_json::json!(["../settings-panel.ts"])
        );

        let before = fs::metadata(&module_path).unwrap().modified().unwrap();
        let declaration_path = generated.join(webui::LAZY_SCRIPTS_DECLARATION);
        assert!(fs::read_to_string(&declaration_path)
            .unwrap()
            .contains("import '@microsoft/webui-framework/lazy.js';"));
        let declared = fs::metadata(&declaration_path).unwrap().modified().unwrap();
        assert!(!generated.join("lazy-regions.webui.js").exists());
        assert!(generated.join("aot/entry.client.mjs").is_file());
        build_and_render(&config, None).unwrap();
        assert_eq!(
            fs::metadata(&module_path).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(
            fs::metadata(&declaration_path).unwrap().modified().unwrap(),
            declared
        );

        // A watch rebuild that maps the tag rewrites the module in place.
        config.app_args.component_modules = vec![(
            "settings-panel".to_string(),
            "@contoso/settings.js".to_string(),
        )];
        build_and_render(&config, None).unwrap();
        assert!(fs::read_to_string(&module_path)
            .unwrap()
            .contains(r#"import("@contoso/settings.js")"#));
        assert_eq!(
            fs::metadata(&declaration_path).unwrap().modified().unwrap(),
            declared
        );

        // A server-owned component asset directory never receives the module.
        let owned = TempDir::new().unwrap();
        config.modules_out = Some(owned.path().to_path_buf());
        config.publishes_lazy_scripts = false;
        let result = build_and_render(&config, None).unwrap();
        assert!(result.has_lazy_scripts);
        assert!(!owned.path().join(webui::LAZY_SCRIPTS_MODULE).exists());
        assert!(!owned.path().join(webui::LAZY_SCRIPTS_DECLARATION).exists());
        assert!(!owned.path().join("aot/entry.client.mjs").exists());
    }

    #[test]
    fn test_successful_rebuild_replaces_metafile_and_failure_preserves_it() {
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>First</p>"),
        ]);
        let metafile = app.path().join("component-assets.meta.json");
        let config = RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: None,
            token_file: None,
            component_asset_roots: vec!["lazy-panel".to_string()],
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: Some(metafile.clone()),
            base_path: None,
        };

        build_and_render(&config, None).unwrap();
        let first = fs::read_to_string(&metafile).unwrap();
        fs::write(
            app.path().join("lazy-panel.html"),
            "<p>Second and larger</p>",
        )
        .unwrap();
        build_and_render(&config, None).unwrap();
        let second = fs::read_to_string(&metafile).unwrap();
        assert_ne!(first, second);

        fs::write(
            app.path().join("lazy-panel.html"),
            r#"<if condition="ready"><p>Broken</if>"#,
        )
        .unwrap();
        assert!(build_and_render(&config, None).is_err());
        assert_eq!(fs::read_to_string(&metafile).unwrap(), second);
        let modules_out = app.path().join(".webui");
        let ignored = watcher_ignore_paths(Some(&metafile), Some(&modules_out));
        assert!(ignored.contains(&metafile::watch_ignore_paths(&metafile)[1]));
        assert!(ignored.contains(&modules_out));
        assert!(!metafile_temp_directory(&metafile).exists());
        assert!(
            fs::read_dir(app.path()).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")),
            "atomic writes must not leave temporary files"
        );
    }

    #[test]
    fn test_component_asset_output_cannot_hide_watched_sources() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("app");
        fs::create_dir(&app).unwrap();

        let equal_error =
            validate_modules_out_watch_root(Some(&app), std::slice::from_ref(&app)).unwrap_err();
        assert!(equal_error
            .to_string()
            .contains("cannot equal or contain watched source path"));

        let parent_error =
            validate_modules_out_watch_root(Some(root.path()), std::slice::from_ref(&app))
                .unwrap_err();
        assert!(parent_error
            .to_string()
            .contains("cannot equal or contain watched source path"));

        validate_modules_out_watch_root(Some(&app.join(".webui")), std::slice::from_ref(&app))
            .unwrap();
    }

    #[test]
    fn test_metafile_cannot_overwrite_generated_component_asset() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join(".webui");
        fs::create_dir_all(output.join("components")).unwrap();
        let root_asset = webui::ComponentAssetFile {
            name: "lazy-panel.webui.js".to_string(),
            content: "export default {};".to_string(),
        };
        let payload_asset = webui::ComponentAssetFile {
            name: "components/lazy-panel-0000000000000000.webui.js".to_string(),
            content: "export default {};".to_string(),
        };
        let files = [root_asset, payload_asset];

        for file in &files {
            let metafile = output.join(&file.name);
            let error =
                validate_component_asset_metafile_paths(Some(&output), Some(&metafile), &files)
                    .unwrap_err();
            assert!(error
                .to_string()
                .contains("collides with generated component asset"));
        }

        let retained_root = output.join("old-panel.webui.js");
        let retained_payload = output.join("components/old-panel.0000000000000000.webui.js");
        fs::write(&retained_root, "old root").unwrap();
        fs::write(&retained_payload, "old payload").unwrap();
        for metafile in [&retained_root, &retained_payload] {
            let error =
                validate_component_asset_metafile_paths(Some(&output), Some(metafile), &files)
                    .unwrap_err();
            assert!(error
                .to_string()
                .contains("collides with generated component asset"));
        }

        validate_component_asset_metafile_paths(
            Some(&output),
            Some(&root.path().join("component-assets.meta.json")),
            &files,
        )
        .unwrap();
    }

    #[test]
    fn test_component_asset_root_css_token_error_fails_dev_build() {
        // The dev-server blind spot this feature closes: a theme-token error in
        // a lazily loaded component (absent from the SSR tree) must fail the
        // build — but only because it is an `--emit-component-assets` root.
        // Without the root, the component is discovered but never parsed, so
        // its CSS tokens are never validated (the bug). With the root, they are.
        let app = create_app_dir(&[
            ("index.html", "<app-shell></app-shell>"),
            ("app-shell.html", "<div></div>"),
            ("lazy-panel.html", "<p>Panel</p>"),
            ("lazy-panel.css", ":host { color: var(--brand-missing); }"),
        ]);
        let make_config = |roots: Vec<String>| RenderConfig {
            app_args: AppArgs {
                app: app.path().to_path_buf(),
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
            app_dir: app.path().to_path_buf(),
            state_file: None,
            token_file: Some(webui::TokenFile {
                themes: HashMap::from([(
                    "light".to_string(),
                    HashMap::from([("brand-other".to_string(), "#000".to_string())]),
                )]),
            }),
            component_asset_roots: roots,
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };

        // Not an asset root → lazy-panel is never parsed → build is green.
        assert!(
            build_and_render(&make_config(Vec::new()), None).is_ok(),
            "unreferenced non-root component must not be validated"
        );

        // As an asset root → its missing theme token fails the build.
        let err = build_and_render(&make_config(vec!["lazy-panel".to_string()]), None)
            .err()
            .expect("missing theme token in asset root must fail the build");
        let message = format!("{err:#}");
        assert!(
            message.contains("missing-theme-token"),
            "message: {message}"
        );
        assert!(message.contains("--brand-missing"), "message: {message}");
    }

    #[actix_web::test]
    async fn test_handle_asset_preserves_generated_precedence_and_application_fallback() {
        let files = create_app_dir(&[
            (
                "generated/components/shared.webui.js",
                "export default 'generated';",
            ),
            (
                "generated/escape.webui.js",
                "export default 'private generated';",
            ),
            (
                "public/components/shared.webui.js",
                "export default 'application shared';",
            ),
            (
                "public/components/application.webui.js",
                "export default 'application';",
            ),
            ("private.webui.js", "export default 'private application';"),
        ]);
        let public = files.path().join("public").canonicalize().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            files.path().join("private.webui.js"),
            public.join("components/escaped.webui.js"),
        )
        .unwrap();
        let mut context = Arc::try_unwrap(test_server_context(0).into_inner())
            .ok()
            .unwrap();
        context.assets_dir = Some(public);
        context.component_assets_dir = Some(files.path().join("generated"));
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(context))
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;

        for (path, expected) in [
            (
                "/components/application.webui.js",
                "export default 'application';",
            ),
            ("/components/shared.webui.js", "export default 'generated';"),
        ] {
            let response = actix_test::call_service(
                &app,
                actix_test::TestRequest::get().uri(path).to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert!(response
                .headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("javascript"));
            assert_eq!(
                actix_test::read_body(response).await.as_ref(),
                expected.as_bytes()
            );
        }
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/components/%2e%2e/escape.webui.js")
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        #[cfg(unix)]
        {
            let response = actix_test::call_service(
                &app,
                actix_test::TestRequest::get()
                    .uri("/components/escaped.webui.js")
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[actix_web::test]
    async fn test_handle_asset_preserves_application_bytes_mime_and_containment() {
        let files = create_app_dir(&[
            ("public/data/fixture.json", r#"{"source":"application"}"#),
            ("private.json", r#"{"source":"private"}"#),
        ]);
        let public = files.path().join("public").canonicalize().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            files.path().join("private.json"),
            public.join("escaped.json"),
        )
        .unwrap();

        let mut context = Arc::try_unwrap(test_server_context(0).into_inner())
            .ok()
            .unwrap();
        context.assets_dir = Some(public);
        context.api = None;
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(context))
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/data/fixture.json")
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/json"));
        assert_eq!(
            actix_test::read_body(response).await.as_ref(),
            br#"{"source":"application"}"#
        );

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/data/%2e%2e/%2e%2e/private.json")
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        #[cfg(unix)]
        {
            let response = actix_test::call_service(
                &app,
                actix_test::TestRequest::get()
                    .uri("/escaped.json")
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[actix_web::test]
    async fn test_handle_asset_serves_component_asset_from_memory() {
        // In-memory component assets are served with a JS MIME type (the
        // framework loads them via dynamic `import()`), taking precedence over
        // `--servedir`.
        let context = web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: String::new(),
                css_files: HashMap::from([(
                    "lazy-panel.css".to_string(),
                    ":host { color: red; }".to_string(),
                )]),
                component_assets: HashMap::from([(
                    "components/lazy-panel.webui.js".to_string(),
                    "export default {\"type\":\"webui-component-asset\"};".to_string(),
                )]),
                lazy_packs: HashMap::new(),
                protocol: None,
                state_data: None,
                token_css: None,
                rebuild_error: None,
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: None,
            plugin: None,
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        });

        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/components/lazy-panel.webui.js")
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let content_type = response
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap_or("").to_string())
            .unwrap_or_default();
        assert!(
            content_type.starts_with("text/javascript"),
            "expected JS content-type, got {content_type:?}"
        );
        let body = actix_test::read_body(response).await;
        assert!(
            body.starts_with(b"export default"),
            "unexpected asset body: {body:?}"
        );

        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri("/components/lazy-panel.css")
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            actix_test::read_body(response).await,
            ":host { color: red; }"
        );
    }

    #[actix_web::test]
    async fn test_dev_server_builds_and_serves_lazy_packs() {
        let app_dir = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><app-shell></app-shell></body></html>",
            ),
            (
                "app-shell.html",
                r#"<button>Open</button><if condition="open" lazy="idle"><p>Lazy body</p></if>"#,
            ),
            ("app-shell.ts", "export {};"),
        ]);
        let config = RenderConfig {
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
            app_dir: app_dir.path().to_path_buf(),
            state_file: None,
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let result = build_and_render(&config, None).unwrap();
        assert_eq!(result.lazy_packs.len(), 1);
        let (path, pack) = result.lazy_packs.iter().next().unwrap();
        assert!(path.starts_with("_webui/packs/app-shell."), "{path}");
        assert!(pack.starts_with(r#"{"type":"webui-pack""#), "{pack}");
        assert!(
            result
                .html
                .contains(&format!(r#""lp":{{"app-shell::lazy:@0":"{path}"}}"#)),
            "owner metadata references the pack: {}",
            result.html
        );
        assert!(!result.html.contains("Lazy body"));

        let context = web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: result.html,
                css_files: HashMap::new(),
                component_assets: HashMap::new(),
                lazy_packs: result.lazy_packs.clone(),
                protocol: Some(result.protocol),
                state_data: None,
                token_css: None,
                rebuild_error: None,
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: None,
            plugin: Some(Plugin::WebUI),
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        });
        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;
        let response = actix_test::call_service(
            &app,
            actix_test::TestRequest::get()
                .uri(&format!("/{path}"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "application/json"
        );
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-cache");
        assert_eq!(
            actix_test::read_body(response).await.as_ref(),
            pack.as_bytes()
        );
    }

    #[test]
    fn dev_asset_base_maps_paths_and_rejects_other_hosts() {
        for (base, expected) in [
            ("/static/", DevAssetBase::Prefix("static/".to_string())),
            ("static/", DevAssetBase::Prefix("static/".to_string())),
            (
                "./static/b1/",
                DevAssetBase::Prefix("static/b1/".to_string()),
            ),
            ("/", DevAssetBase::Root),
            ("./", DevAssetBase::Root),
            ("https://cdn.example.com/app/", DevAssetBase::Unhosted),
            ("http://localhost:4000/", DevAssetBase::Unhosted),
            ("../assets/", DevAssetBase::Unhosted),
        ] {
            assert_eq!(dev_asset_base(base), expected, "{base}");
        }
        let hint = unhosted_asset_base_hint("https://cdn.example.com/app/");
        assert!(hint.contains("--asset-base /static/"), "{hint}");
    }

    fn asset_prefix_context(
        asset_prefix: Option<&str>,
        servedir: &Path,
    ) -> web::Data<ServerContext> {
        web::Data::new(ServerContext {
            state: Arc::new(Mutex::new(SharedState {
                rendered_html: String::new(),
                css_files: HashMap::from([(
                    "my-card.css".to_string(),
                    ".card { color: red; }".to_string(),
                )]),
                component_assets: HashMap::from([(
                    "my-panel.webui.js".to_string(),
                    "export {};".to_string(),
                )]),
                lazy_packs: HashMap::from([(
                    "_webui/packs/app.0123456789abcdef.json".to_string(),
                    r#"{"type":"webui-pack"}"#.to_string(),
                )]),
                protocol: None,
                state_data: None,
                token_css: None,
                rebuild_error: None,
                entry: "index.html".to_string(),
            })),
            livereload: None,
            assets_dir: Some(servedir.canonicalize().unwrap()),
            component_assets_dir: None,
            api: None,
            plugin: None,
            base_path: None,
            asset_prefix: asset_prefix.map(str::to_string),
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        })
    }

    async fn asset_status(context: web::Data<ServerContext>, uri: &str) -> (StatusCode, String) {
        let app = actix_test::init_service(
            App::new()
                .app_data(context)
                .route("/{tail:.*}", web::get().to(handle_asset)),
        )
        .await;
        let response =
            actix_test::call_service(&app, actix_test::TestRequest::get().uri(uri).to_request())
                .await;
        let status = response.status();
        let body = actix_test::read_body(response).await;
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[actix_web::test]
    async fn test_path_asset_base_serves_build_outputs_under_its_prefix() {
        let servedir = create_app_dir(&[("chunk.js", "export const chunk = 1;")]);
        for uri in [
            "/my-card.css",
            "/static/my-card.css",
            "/static/my-panel.webui.js",
            "/static/_webui/packs/app.0123456789abcdef.json",
            "/static/chunk.js",
            "/_webui/packs/app.0123456789abcdef.json",
            "/chunk.js",
        ] {
            let context = asset_prefix_context(Some("static/"), servedir.path());
            let (status, body) = asset_status(context, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert!(!body.is_empty(), "{uri}");
        }

        // Without a path base, the prefix is an ordinary missing asset.
        let context = asset_prefix_context(None, servedir.path());
        let (status, _) = asset_status(context, "/static/my-card.css").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn test_dev_server_renders_with_the_asset_base() {
        let app_dir = create_app_dir(&[
            (
                "index.html",
                "<html><head></head><body><my-card></my-card></body></html>",
            ),
            ("my-card.html", "<template><p>Card</p></template>"),
            ("my-card.css", "p { color: red; }"),
        ]);
        let config = RenderConfig {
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
                asset_base: Some("/static/".to_string()),
                component_modules: Vec::new(),
                legal_comments: LegalComments::Inline,

                minify: false,
                keep_client_templates: false,
            },
            app_dir: app_dir.path().to_path_buf(),
            state_file: None,
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let result = build_and_render(&config, None).unwrap();
        assert!(
            result
                .html
                .contains(r#"<link rel="stylesheet" href="&#x2F;static&#x2F;my-card.css""#),
            "{}",
            result.html
        );
        assert!(
            result.html.contains(r#""assetBase":"/static/""#),
            "{}",
            result.html
        );
        // The served file keeps its name; the prefix maps to the build output.
        assert!(result.css_files.contains_key("my-card.css"));
    }

    #[actix_web::test]
    async fn test_partial_response_emits_link_preload_header_for_delta_css() {
        let app_dir = create_app_dir(&[
            (
                "index.html",
                r#"<!doctype html><html><head></head><body><route path="/" component="app-shell"><route path="items" component="items-page" exact /></route></body></html>"#,
            ),
            ("app-shell.html", "<main><outlet /></main>"),
            ("items-page.html", "<p>Items</p>"),
            ("items-page.css", "p { color: blue; }"),
        ]);
        let config = RenderConfig {
            app_args: AppArgs {
                app: app_dir.path().to_path_buf(),
                entry: "index.html".to_string(),
                css: CssStrategy::Link,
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
            app_dir: app_dir.path().to_path_buf(),
            state_file: None,
            token_file: None,
            component_asset_roots: Vec::new(),
            modules_out: None,
            publishes_lazy_scripts: false,
            metafile: None,
            base_path: None,
        };
        let rendered = build_and_render(&config, None).expect("build should succeed");
        let shared = Arc::new(Mutex::new(SharedState {
            rendered_html: rendered.html,
            css_files: rendered.css_files,
            component_assets: rendered.component_assets,
            lazy_packs: rendered.lazy_packs,
            protocol: Some(rendered.protocol),
            state_data: Some(Arc::new(rendered.state_data)),
            entry: "index.html".to_string(),
            token_css: rendered.token_css.map(Arc::new),
            rebuild_error: None,
        }));
        let context = web::Data::new(ServerContext {
            state: shared,
            livereload: None,
            assets_dir: None,
            component_assets_dir: None,
            api: None,
            plugin: Some(Plugin::WebUI),
            base_path: None,
            asset_prefix: None,
            chunk_pool: Arc::new(webui::streaming::ChunkPool::new(
                4,
                StreamingWriter::CHUNK_TARGET + 1024,
            )),
        });

        let req = actix_web::test::TestRequest::get()
            .uri("/items")
            .insert_header(("accept", "application/json"))
            .to_http_request();
        let resp = handle_json_partial(
            &req,
            &context,
            RequestPaths {
                route_path: "/items".to_string(),
                request_path: "/items".to_string(),
            },
        )
        .await;
        assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        let link_header = resp
            .headers()
            .get("link")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            link_header.contains("items-page.css>; rel=preload; as=style"),
            "expected Link preload header for items-page.css, got: {link_header:?}"
        );

        let body_bytes = actix_web::body::to_bytes(resp.into_body())
            .await
            .expect("body bytes");
        let parsed: serde_json::Value = serde_json::from_slice(&body_bytes).expect("valid JSON");
        let inv = parsed["inventory"].as_str().expect("inventory hex");

        let warm_req = actix_web::test::TestRequest::get()
            .uri("/items")
            .insert_header(("accept", "application/json"))
            .insert_header(("x-webui-inventory", inv))
            .to_http_request();
        let warm_resp = handle_json_partial(
            &warm_req,
            &context,
            RequestPaths {
                route_path: "/items".to_string(),
                request_path: "/items".to_string(),
            },
        )
        .await;
        assert!(
            warm_resp.headers().get("link").is_none(),
            "warm inventory should omit Link preload header"
        );
    }
}
