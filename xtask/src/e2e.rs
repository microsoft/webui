// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! E2E test runner: starts example servers and runs Playwright tests in parallel.
//!
//! Usage: `cargo xtask e2e [--update-snapshots]`
//!
//! Starts all example app servers on their unique ports, waits for them to be
//! ready, then runs Playwright tests in parallel across all configured suites
//! that have Playwright configs. Reports results and cleans up servers on exit.
//!
//! Screenshot baselines are generated on CI (Ubuntu Linux). Locally, visual
//! regression tests may fail due to platform font differences — use
//! `--update-snapshots` to regenerate baselines from your environment.

use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::cargo_artifacts::{self, Kind};
use crate::node_addons;
use crate::process::{self, CapturedChild, ReservedPort};
use crate::util;

/// Maximum time to wait for all server ports to become ready.
/// Rust server binaries are prebuilt up front and launched directly (avoiding
/// Cargo lock contention), while Node/tsx API servers still compile TypeScript
/// on startup and CI runners can experience scheduling jitter.
fn port_timeout() -> Duration {
    if std::env::var_os("CI").is_some() {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(30)
    }
}

/// Rust workspace package whose executable is prebuilt once and launched
/// directly by `xtask e2e` instead of running `cargo run` concurrently.
struct PrebuiltServerPackage {
    package: &'static str,
    bin_name: &'static str,
}

const PREBUILT_SERVER_PACKAGES: &[PrebuiltServerPackage] = &[
    PrebuiltServerPackage {
        package: "microsoft-webui-cli",
        bin_name: "webui",
    },
    PrebuiltServerPackage {
        package: "marketplace-api",
        bin_name: "marketplace-api",
    },
];

/// A Playwright suite with optional long-lived server processes.
struct PlaywrightSuite {
    name: &'static str,
    dir: &'static str,
    ports: &'static [u16],
    scripts: &'static [&'static str],
    build_client: bool,
    /// Optional pnpm script to run before starting servers (e.g. "build:e2e").
    pre_script: Option<&'static str>,
    test_script: &'static str,
    update_snapshots_script: &'static str,
    /// Browsers declared in this suite's `playwright.config.ts`.
    supported_browsers: &'static [&'static str],
    /// Whether this suite's `playwright.config.ts` filters projects via `WEBUI_BROWSERS`.
    reads_browsers_env: bool,
}

const SUITES: &[PlaywrightSuite] = &[
    PlaywrightSuite {
        name: "hello-world",
        dir: "examples/app/hello-world",
        ports: &[3000],
        scripts: &["start:server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "calculator",
        dir: "examples/app/calculator",
        ports: &[3002],
        scripts: &["start:server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "contact-book-manager",
        dir: "examples/app/contact-book-manager",
        ports: &[3003, 3013],
        scripts: &["start:api", "start:server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "commerce",
        dir: "examples/app/commerce",
        ports: &[3004],
        scripts: &["start:server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "routes",
        dir: "examples/app/routes",
        ports: &[3018, 3008],
        scripts: &["start:api", "start:server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "todo-fast",
        dir: "examples/app/todo-fast",
        ports: &[3001],
        scripts: &["start:server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "component-assets",
        dir: "examples/app/component-assets",
        ports: &[3010],
        scripts: &["start:server"],
        build_client: false,
        pre_script: Some("build"),
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "lazy-ui",
        dir: "examples/app/lazy-ui",
        ports: &[3021, 3011],
        scripts: &["start:api", "start:server"],
        build_client: false,
        pre_script: Some("build"),
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "i18n",
        dir: "examples/app/i18n",
        ports: &[3025, 3015],
        scripts: &["start:api", "start:server"],
        build_client: false,
        pre_script: Some("build"),
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "todo-webui",
        dir: "examples/app/todo-webui",
        ports: &[3006],
        scripts: &["start:server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "streaming",
        dir: "examples/app/streaming",
        ports: &[3030, 3020],
        scripts: &["start:test-api", "start:test-server"],
        build_client: true,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
    PlaywrightSuite {
        name: "streaming-out-of-order",
        dir: "examples/app/streaming-out-of-order",
        ports: &[3024],
        scripts: &["start:server"],
        build_client: false,
        pre_script: Some("build"),
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium", "firefox"],
        reads_browsers_env: true,
    },
    PlaywrightSuite {
        name: "webui-framework",
        dir: "packages/webui-framework",
        ports: &[],
        scripts: &[],
        build_client: false,
        pre_script: None,
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium", "firefox", "webkit"],
        reads_browsers_env: true,
    },
    PlaywrightSuite {
        name: "webui-delivery",
        dir: "packages/webui-delivery",
        ports: &[39102],
        scripts: &["start:server"],
        build_client: false,
        pre_script: Some("build:e2e"),
        test_script: "test",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium", "firefox", "webkit"],
        reads_browsers_env: true,
    },
    PlaywrightSuite {
        name: "webui-press",
        dir: "packages/webui-press",
        ports: &[],
        scripts: &[],
        build_client: false,
        pre_script: Some("build:e2e"),
        test_script: "test:e2e",
        update_snapshots_script: "test:update-snapshots",
        supported_browsers: &["chromium"],
        reads_browsers_env: false,
    },
];

struct TestResult {
    name: String,
    success: bool,
    output: String,
}

pub fn run(args: &[String]) -> ExitCode {
    let update_snapshots = args.iter().any(|a| a == "--update-snapshots");
    let level1 = args.iter().any(|a| a == "--level1");
    let level2 = args.iter().any(|a| a == "--level2");
    if level1 && level2 {
        eprintln!("  xtask e2e: --level1 and --level2 are mutually exclusive");
        return ExitCode::FAILURE;
    }
    if level1 {
        set_env_var("WEBUI_CONFORMANCE_LEVEL", "level1");
    } else if level2 {
        set_env_var("WEBUI_CONFORMANCE_LEVEL", "level2");
    }
    let mut requested_browsers: Option<Vec<String>> = None;
    if let Some(browsers_arg) = args.iter().find_map(|a| a.strip_prefix("--browsers=")) {
        let mut parsed = Vec::new();
        for raw in browsers_arg.split(',') {
            let entry = raw.trim().to_ascii_lowercase();
            if entry.is_empty() {
                continue;
            }
            if !matches!(entry.as_str(), "chromium" | "firefox" | "webkit") {
                eprintln!(
                    "  xtask e2e: unsupported browser '{entry}' in --browsers (expected chromium, firefox, webkit)"
                );
                return ExitCode::FAILURE;
            }
            parsed.push(entry);
        }
        if parsed.is_empty() {
            eprintln!(
                "  xtask e2e: --browsers requires at least one browser (chromium, firefox, webkit)"
            );
            return ExitCode::FAILURE;
        }
        if level2 && !parsed.iter().any(|b| b == "chromium") {
            eprintln!("  xtask e2e: --level2 requires chromium in --browsers");
            return ExitCode::FAILURE;
        }
        set_env_var("WEBUI_BROWSERS", parsed.join(","));
        requested_browsers = Some(parsed);
    }

    eprintln!("\n{} E2E tests", console::style("▸").cyan().bold());

    // E2E suites serve a static build for the duration of the run and
    // never modify source files. Disable the dev server's filesystem
    // watcher (which `start:server` enables via --watch for dev mode)
    // so spurious filesystem events on CI cannot trigger a livereload
    // and reload the browser mid-test. The CLI honors WEBUI_NO_WATCH
    // and ignores --watch when set; children inherit our env.
    set_env_var("WEBUI_NO_WATCH", "1");
    // Match `util::build_command`'s Cargo policy for any nested pre-script
    // cargo builds (such as webui-press's `build:e2e`) so prebuilt binaries
    // are not recompiled with differing incremental settings.
    set_env_var("CARGO_INCREMENTAL", "0");

    // Filter to apps that exist on disk (and honor --level1 / --level2 suite classification
    // and per-suite --browsers overlap so unsupported suites are skipped cleanly).
    let mut suites: Vec<&PlaywrightSuite> = Vec::new();
    let mut suite_project_args: HashMap<&'static str, Vec<String>> = HashMap::new();
    for suite in SUITES.iter() {
        if !Path::new(suite.dir).join("package.json").exists() {
            continue;
        }
        let matches_level = if level1 {
            matches!(
                suite.name,
                "webui-framework"
                    | "todo-webui"
                    | "hello-world"
                    | "calculator"
                    | "commerce"
                    | "todo-fast"
            )
        } else if level2 {
            matches!(
                suite.name,
                "webui-framework" | "todo-webui" | "webui-delivery"
            )
        } else {
            true
        };
        if !matches_level {
            continue;
        }
        if let Some(ref browsers) = requested_browsers {
            let overlap: Vec<&str> = suite
                .supported_browsers
                .iter()
                .copied()
                .filter(|b| browsers.iter().any(|req| req == b))
                .collect();
            if overlap.is_empty() {
                eprintln!(
                    "  {} skipping suite '{}' (supports {}; requested --browsers={})",
                    console::style("–").dim(),
                    suite.name,
                    suite.supported_browsers.join(","),
                    browsers.join(","),
                );
                continue;
            }
            if !suite.reads_browsers_env && overlap.len() < suite.supported_browsers.len() {
                let mut extra = Vec::with_capacity(overlap.len());
                for b in overlap {
                    extra.push(format!("--project={b}"));
                }
                suite_project_args.insert(suite.name, extra);
            }
        }
        suites.push(suite);
    }

    if suites.is_empty() {
        eprintln!("  No matching test suites found for the selected options");
        return ExitCode::FAILURE;
    }

    let reserved_ports = collect_reserved_ports(&suites);
    if let Err(message) = process::ensure_reserved_ports_available("e2e", &reserved_ports) {
        eprintln!("\n  {} {}", console::style("✘").red().bold(), message);
        eprintln!(
            "  {} Stop the process using the occupied port, then rerun cargo xtask e2e.",
            console::style("hint:").dim(),
        );
        eprintln!(
            "  {} Stale dev servers from previous sessions commonly occupy example ports.\n",
            console::style("hint:").dim(),
        );
        return ExitCode::FAILURE;
    }

    // Build all workspace packages so example apps and test fixtures import
    // the current runtime rather than stale dist outputs.
    eprintln!(
        "\n{} Building workspace packages...",
        console::style("▸").cyan().bold(),
    );
    match util::run_command_quiet("pnpm", &["build"], None) {
        Ok(()) => eprintln!("  {}", console::style("✔ all packages").green()),
        Err(msg) => {
            eprintln!(
                "  {} workspace build failed",
                console::style("✘").red().bold(),
            );
            eprintln!("    {msg}");
            return ExitCode::FAILURE;
        }
    }

    // Build native Rust artifacts that example servers and Node test fixtures
    // load at runtime. Without this:
    // - Framework e2e tests load stale handler or compiler addons and produce
    //   mismatched SSR output (release profile).
    // - Example servers would invoke `cargo run` concurrently and contend on
    //   Cargo's single workspace build lock (`target/.cargo-lock`).
    eprintln!(
        "\n{} Building Rust runtime artifacts...",
        console::style("▸").cyan().bold(),
    );
    match node_addons::build(true) {
        Ok(addons) => {
            // Set before starting any suite threads; all child builds, servers,
            // and tests must load these exact Cargo-reported artifacts.
            set_env_var("WEBUI_ADDON_PATH", &addons.runtime);
            set_env_var("WEBUI_BUILD_ADDON_PATH", &addons.builder);
            eprintln!("  {}", console::style("✔ Node addons (release)").green());
        }
        Err(msg) => {
            eprintln!(
                "  {} Node addons release build failed",
                console::style("✘").red().bold(),
            );
            eprintln!("    {msg}");
            return ExitCode::FAILURE;
        }
    }
    let server_binaries = match build_server_binaries() {
        Ok(binaries) => {
            if let Some(cli) = binaries.get("microsoft-webui-cli") {
                set_env_var("WEBUI_BINARY_PATH", cli);
            }
            let names: Vec<&str> = PREBUILT_SERVER_PACKAGES
                .iter()
                .map(|spec| spec.bin_name)
                .collect();
            eprintln!(
                "  {}",
                console::style(format!("✔ {} (debug)", names.join(", "))).green()
            );
            binaries
        }
        Err(msg) => {
            eprintln!(
                "  {} Rust server binary build failed",
                console::style("✘").red().bold(),
            );
            eprintln!("    {msg}");
            return ExitCode::FAILURE;
        }
    };

    // Build client JS bundles (esbuild, one-shot, no --watch)
    eprintln!(
        "\n{} Building client bundles...",
        console::style("▸").cyan().bold(),
    );
    for suite in &suites {
        if !suite.build_client {
            continue;
        }
        let dir = PathBuf::from(suite.dir);
        if !dir.join("src").join("index.ts").exists() {
            continue;
        }
        // Keep each app's native browser bundle and projection proof together.
        match util::run_command_quiet("pnpm", &["build:client"], Some(&dir)) {
            Ok(()) => {
                eprintln!("  {} {}", console::style("✔").green(), suite.name);
            }
            Err(msg) => {
                eprintln!(
                    "  {} {} — client build failed",
                    console::style("✘").red().bold(),
                    suite.name,
                );
                eprintln!("    {msg}");
                return ExitCode::FAILURE;
            }
        }
    }

    // Run pre-scripts (e.g. build:e2e for router client bundle)
    for suite in &suites {
        if let Some(script) = suite.pre_script {
            let dir = PathBuf::from(suite.dir);
            match util::run_command_quiet("pnpm", &[script], Some(&dir)) {
                Ok(()) => {
                    eprintln!(
                        "  {} {} ({})",
                        console::style("✔").green(),
                        suite.name,
                        script
                    );
                }
                Err(msg) => {
                    eprintln!(
                        "  {} {} — {} failed",
                        console::style("✘").red().bold(),
                        suite.name,
                        script,
                    );
                    eprintln!("    {msg}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    eprintln!(
        "\n{} Starting servers for {} apps...",
        console::style("▸").cyan().bold(),
        suites.len(),
    );

    // Ctrl+C handler
    let ctrlc = Arc::new(AtomicBool::new(false));
    let flag = ctrlc.clone();
    if ctrlc::set_handler(move || {
        flag.store(true, Ordering::SeqCst);
    })
    .is_err()
    {
        eprintln!("  Warning: could not set Ctrl+C handler");
    }

    // Start all servers
    let mut servers = match start_servers(&suites, &server_binaries) {
        Ok(servers) => servers,
        Err(msg) => {
            eprintln!("  {} {msg}", console::style("✘").red().bold());
            return ExitCode::FAILURE;
        }
    };

    // Wait for all ports concurrently with early-exit detection
    eprintln!(
        "\n{} Waiting for ports...",
        console::style("▸").cyan().bold(),
    );
    let mut targets: Vec<PortTarget> = suites
        .iter()
        .flat_map(|suite| {
            suite.ports.iter().map(|&port| PortTarget {
                port,
                suite: suite.name,
                ready: false,
            })
        })
        .collect();
    let timeout = port_timeout();
    match wait_for_ports(&mut targets, &mut servers, timeout, &ctrlc) {
        WaitOutcome::AllReady => {}
        WaitOutcome::Interrupted => {
            kill_servers(&mut servers);
            return ExitCode::SUCCESS;
        }
        failure => {
            report_wait_failure(failure, timeout);
            return ExitCode::FAILURE;
        }
    }

    // Run tests in parallel with progress tracking
    let total = suites.len();
    let completed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    eprintln!(
        "\n{} Running Playwright tests ({} suites in parallel)...\n",
        console::style("▸").cyan().bold(),
        total,
    );

    let handles: Vec<_> = suites
        .iter()
        .filter_map(|suite| {
            let name = suite.name.to_string();
            let dir = PathBuf::from(suite.dir);
            let test_script = if update_snapshots {
                // Skip suites that don't have an update-snapshots script.
                let pkg_path = dir.join("package.json");
                let has_update_script = std::fs::read_to_string(&pkg_path)
                    .ok()
                    .is_some_and(|json| json.contains(suite.update_snapshots_script));
                if !has_update_script {
                    let n = completed.fetch_add(1, Ordering::SeqCst) + 1;
                    let progress = console::style(format!("[{n}/{total}]")).dim();
                    eprintln!(
                        "  {} {progress} {} {}",
                        console::style("–").dim(),
                        console::style(&name).bold(),
                        console::style("(skipped, no update-snapshots script)").dim(),
                    );
                    return None;
                }
                suite.update_snapshots_script
            } else {
                suite.test_script
            };
            let done = completed.clone();
            let extra_args = suite_project_args
                .get(suite.name)
                .cloned()
                .unwrap_or_default();
            Some(thread::spawn(move || {
                let start = Instant::now();
                let (success, output) = run_test(&name, &dir, test_script, &extra_args);
                let elapsed = start.elapsed().as_secs_f64();
                let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                let icon = if success {
                    console::style("✔").green().to_string()
                } else {
                    console::style("✘").red().bold().to_string()
                };
                let progress = console::style(format!("[{n}/{total}]")).dim();
                eprintln!(
                    "  {icon} {progress} {} {}",
                    console::style(&name).bold(),
                    console::style(format!("({elapsed:.1}s)")).dim(),
                );
                TestResult {
                    name,
                    success,
                    output,
                }
            }))
        })
        .collect();

    let mut results: Vec<TestResult> = Vec::with_capacity(handles.len());
    for handle in handles {
        match handle.join() {
            Ok(result) => results.push(result),
            Err(_) => {
                results.push(TestResult {
                    name: "(thread panicked)".into(),
                    success: false,
                    output: "Test thread panicked unexpectedly".into(),
                });
            }
        }
    }

    // Print failure details
    eprintln!();
    let mut all_passed = true;
    for result in &results {
        if !result.success {
            all_passed = false;
            eprintln!(
                "  {} {} — full output:",
                console::style("✘").red().bold(),
                console::style(&result.name).bold(),
            );
            let separator = console::style("─".repeat(60)).dim();
            eprintln!("    {separator}");
            for line in result.output.lines() {
                eprintln!("    {line}");
            }
            eprintln!("    {separator}");
        }
    }

    // Cleanup servers
    kill_servers(&mut servers);

    if all_passed {
        eprintln!(
            "\n{} All E2E tests passed ({} suites)\n",
            console::style("✨").green(),
            results.len(),
        );
        ExitCode::SUCCESS
    } else {
        let failed = results.iter().filter(|r| !r.success).count();
        eprintln!(
            "\n{} {} of {} suites failed\n",
            console::style("✘").red().bold(),
            failed,
            results.len(),
        );
        ExitCode::FAILURE
    }
}

fn run_test(name: &str, dir: &Path, script: &str, extra_args: &[String]) -> (bool, String) {
    let mut args: Vec<&str> = Vec::with_capacity(extra_args.len() + 1);
    args.push(script);
    for arg in extra_args {
        args.push(arg.as_str());
    }
    let mut cmd = util::build_command("pnpm", &args);
    cmd.current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (false, format!("Failed to spawn pnpm test: {e}")),
    };

    match child.wait_with_output() {
        Ok(output) => {
            let mut combined = String::new();
            if let Ok(s) = String::from_utf8(output.stdout) {
                combined.push_str(&s);
            }
            if let Ok(s) = String::from_utf8(output.stderr) {
                combined.push_str(&s);
            }
            (output.status.success(), combined)
        }
        Err(e) => (false, format!("Failed to wait for {name}: {e}")),
    }
}

fn collect_reserved_ports(suites: &[&PlaywrightSuite]) -> Vec<ReservedPort<'static>> {
    suites
        .iter()
        .flat_map(|suite| {
            suite
                .ports
                .iter()
                .copied()
                .map(|port| ReservedPort::new(suite.name, port))
        })
        .collect()
}

struct StartedServer {
    suite: &'static str,
    script: &'static str,
    child: CapturedChild,
}

struct PortTarget {
    port: u16,
    suite: &'static str,
    ready: bool,
}

enum WaitOutcome {
    AllReady,
    Interrupted,
    ServerExited {
        label: String,
        status: String,
        output: Vec<String>,
    },
    TimedOut {
        unready: Vec<(u16, &'static str)>,
        diagnostics: Vec<(String, Vec<String>)>,
    },
}

fn build_server_binaries() -> Result<HashMap<&'static str, PathBuf>, String> {
    let mut args = Vec::with_capacity(3 + PREBUILT_SERVER_PACKAGES.len() * 2);
    args.push("build");
    args.push("--locked");
    for spec in PREBUILT_SERVER_PACKAGES {
        args.push("-p");
        args.push(spec.package);
    }
    args.push("--message-format=json-render-diagnostics");

    let mut command = util::build_command("cargo", &args);
    let output = node_addons::run_checked(&mut command, "E2E Rust server binary build")?;

    let mut binaries = HashMap::with_capacity(PREBUILT_SERVER_PACKAGES.len());
    for spec in PREBUILT_SERVER_PACKAGES {
        let path = cargo_artifacts::find(&output.stdout, spec.bin_name, Kind::Executable)?;
        if !path.is_file() {
            return Err(format!(
                "Cargo reported a {} binary that does not exist: {}",
                spec.package,
                path.display()
            ));
        }
        binaries.insert(spec.package, path);
    }
    Ok(binaries)
}

fn start_servers(
    suites: &[&PlaywrightSuite],
    binaries: &HashMap<&'static str, PathBuf>,
) -> Result<Vec<StartedServer>, String> {
    let mut servers: Vec<StartedServer> = Vec::new();
    for suite in suites {
        let dir = PathBuf::from(suite.dir);
        for &script in suite.scripts {
            let (mut command, direct_bin) = match resolve_server_command(&dir, script, binaries) {
                Ok(resolved) => resolved,
                Err(err) => {
                    kill_servers(&mut servers);
                    return Err(err);
                }
            };
            match direct_bin {
                Some(bin_name) => eprintln!(
                    "  {} {} → {} {}",
                    console::style("▸").dim(),
                    console::style(suite.name).cyan(),
                    script,
                    console::style(format!("({bin_name})")).dim(),
                ),
                None => eprintln!(
                    "  {} {} → {}",
                    console::style("▸").dim(),
                    console::style(suite.name).cyan(),
                    script,
                ),
            }
            let label = format!("{}/{}", suite.name, script);
            match process::spawn_command_captured(&label, &mut command) {
                Some(child) => servers.push(StartedServer {
                    suite: suite.name,
                    script,
                    child,
                }),
                None => {
                    kill_servers(&mut servers);
                    return Err(format!("Failed to start {script} for {}", suite.name));
                }
            }
        }
    }
    Ok(servers)
}

/// Resolve an E2E server script into a [`Command`].
///
/// When `package.json`'s script is a simple `cargo run -p <pkg> -- <args...>`
/// invocation for a prebuilt package, returns a direct invocation of the
/// compiled executable (avoiding `pnpm` and `cargo run` lock contention).
/// Returns an error if a script invokes `cargo run` for an un-prebuilt package
/// so lock contention cannot silently return.
fn resolve_server_command(
    dir: &Path,
    script: &str,
    binaries: &HashMap<&'static str, PathBuf>,
) -> Result<(Command, Option<&'static str>), String> {
    let script_text = read_package_script(dir, script)?;
    if let Some((pkg, bin_args)) = parse_cargo_run_script(&script_text) {
        let Some((&package_key, binary_path)) = binaries.get_key_value(pkg) else {
            return Err(format!(
                "Script '{script}' in {} invokes un-prebuilt Cargo package '{pkg}'; \
                 add it to PREBUILT_SERVER_PACKAGES in xtask/src/e2e.rs",
                dir.display(),
            ));
        };
        let mut cmd = Command::new(binary_path);
        cmd.args(bin_args).current_dir(dir);
        let bin_name = PREBUILT_SERVER_PACKAGES
            .iter()
            .find(|spec| spec.package == package_key)
            .map(|spec| spec.bin_name)
            .unwrap_or(package_key);
        return Ok((cmd, Some(bin_name)));
    }

    if mentions_cargo_run(&script_text) {
        return Err(format!(
            "Script '{script}' in {} invokes `cargo run` in a form xtask e2e cannot \
             launch directly without Cargo lock contention: {script_text}",
            dir.display(),
        ));
    }

    let mut cmd = util::build_command("pnpm", &[script]);
    cmd.current_dir(dir);
    Ok((cmd, None))
}

fn read_package_script(dir: &Path, script: &str) -> Result<String, String> {
    let pkg_path = dir.join("package.json");
    let content = std::fs::read_to_string(&pkg_path)
        .map_err(|err| format!("Failed to read {}: {err}", pkg_path.display()))?;
    let parsed: serde_json::Value = serde_json::from_str(&content)
        .map_err(|err| format!("Invalid JSON in {}: {err}", pkg_path.display()))?;
    parsed
        .get("scripts")
        .and_then(|scripts| scripts.get(script))
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("Script '{script}' not found in {}", pkg_path.display()))
}

fn mentions_cargo_run(script: &str) -> bool {
    let mut words = script.split_whitespace();
    while let Some(word) = words.next() {
        if word == "cargo" && words.next() == Some("run") {
            return true;
        }
    }
    false
}

/// Parse a shell-free `cargo run -p <pkg> [-- <args...>]` command into
/// `(package, args)`.
fn parse_cargo_run_script(script: &str) -> Option<(&str, Vec<&str>)> {
    if script.chars().any(is_shell_metacharacter) {
        return None;
    }
    let tokens: Vec<&str> = script.split_whitespace().collect();
    if tokens.first().copied() != Some("cargo") || tokens.get(1).copied() != Some("run") {
        return None;
    }

    let mut idx = 2;
    let mut package: Option<&str> = None;
    while idx < tokens.len() {
        match tokens[idx] {
            "--" => {
                let pkg = package?;
                return Some((pkg, tokens[idx + 1..].to_vec()));
            }
            "-p" | "--package" => {
                if package.is_some() {
                    return None;
                }
                package = tokens.get(idx + 1).copied();
                package?;
                idx += 2;
            }
            token if token.starts_with("--package=") => {
                if package.is_some() {
                    return None;
                }
                let pkg = token.strip_prefix("--package=")?;
                if pkg.is_empty() {
                    return None;
                }
                package = Some(pkg);
                idx += 1;
            }
            _ => return None,
        }
    }

    let pkg = package?;
    Some((pkg, Vec::new()))
}

fn is_shell_metacharacter(ch: char) -> bool {
    matches!(
        ch,
        '&' | '|' | ';' | '<' | '>' | '$' | '`' | '\'' | '"' | '\\' | '(' | ')' | '\n' | '\r'
    )
}

fn wait_for_ports(
    targets: &mut [PortTarget],
    servers: &mut [StartedServer],
    timeout: Duration,
    ctrlc: &AtomicBool,
) -> WaitOutcome {
    let start = Instant::now();
    let deadline = start + timeout;

    loop {
        if ctrlc.load(Ordering::SeqCst) {
            return WaitOutcome::Interrupted;
        }

        if let Some(exited) = check_for_exited_server(servers) {
            return exited;
        }

        for target in targets.iter_mut().filter(|target| !target.ready) {
            if is_port_ready(target.port) {
                target.ready = true;
                eprintln!(
                    "  {} Port {} ({}) {}",
                    console::style("✔").green(),
                    console::style(target.port).bold(),
                    console::style(target.suite).cyan(),
                    console::style(format!("({:.1}s)", start.elapsed().as_secs_f64())).dim(),
                );
            }
        }

        if targets.iter().all(|target| target.ready) {
            return WaitOutcome::AllReady;
        }

        if Instant::now() >= deadline {
            return build_timeout_outcome(targets, servers);
        }

        thread::sleep(Duration::from_millis(100));
    }
}

fn check_for_exited_server(servers: &mut [StartedServer]) -> Option<WaitOutcome> {
    let exited = find_exited_server(servers)?;
    // Shut down and boundedly drain the entire server group while the exited
    // Unix leader is still unreaped (avoiding PID-reuse signals), then read
    // its reaped status and drained output.
    kill_servers(servers);
    let (idx, peek_err) = exited;
    let server = &servers[idx];
    let status = match peek_err {
        Some(err) => format!("wait error: {err}"),
        None => match server.child.reaped_status() {
            Some(status) => format_exit_status(status),
            None => "exited".to_string(),
        },
    };
    Some(WaitOutcome::ServerExited {
        label: format!("{}/{}", server.suite, server.script),
        status,
        output: server.child.snapshot_output(),
    })
}

fn find_exited_server(servers: &mut [StartedServer]) -> Option<(usize, Option<std::io::Error>)> {
    for (idx, server) in servers.iter_mut().enumerate() {
        match server.child.peek_exited() {
            Ok(true) => return Some((idx, None)),
            Ok(false) => {}
            Err(err) => return Some((idx, Some(err))),
        }
    }
    None
}

fn build_timeout_outcome(targets: &[PortTarget], servers: &mut [StartedServer]) -> WaitOutcome {
    let unready: Vec<(u16, &'static str)> = targets
        .iter()
        .filter(|target| !target.ready)
        .map(|target| (target.port, target.suite))
        .collect();
    // Shut down all servers together and boundedly drain their pipe readers
    // first so partial unterminated lines reach EOF and are flushed before we
    // collect timeout diagnostics.
    kill_servers(servers);
    let diagnostics: Vec<(String, Vec<String>)> = servers
        .iter()
        .filter(|server| unready.iter().any(|&(_, suite)| suite == server.suite))
        .map(|server| {
            (
                format!("{}/{}", server.suite, server.script),
                server.child.snapshot_output(),
            )
        })
        .collect();
    WaitOutcome::TimedOut {
        unready,
        diagnostics,
    }
}

fn report_wait_failure(outcome: WaitOutcome, timeout: Duration) {
    match outcome {
        WaitOutcome::ServerExited {
            label,
            status,
            output,
        } => {
            eprintln!(
                "  {} Server {} exited prematurely ({})",
                console::style("✘").red().bold(),
                console::style(&label).bold(),
                status,
            );
            print_captured_output(&output);
        }
        WaitOutcome::TimedOut {
            unready,
            diagnostics,
        } => {
            let ports_list: Vec<String> = unready
                .iter()
                .map(|(port, suite)| format!("{port} ({suite})"))
                .collect();
            eprintln!(
                "  {} Ports did not become ready within {}s: {}",
                console::style("✘").red().bold(),
                timeout.as_secs(),
                ports_list.join(", "),
            );
            for (label, output) in &diagnostics {
                eprintln!(
                    "  {} {} — recent output:",
                    console::style("▸").yellow(),
                    console::style(label).bold(),
                );
                print_captured_output(output);
            }
        }
        WaitOutcome::AllReady | WaitOutcome::Interrupted => {}
    }
}

fn print_captured_output(lines: &[String]) {
    let separator = console::style("─".repeat(60)).dim();
    eprintln!("    {separator}");
    if lines.is_empty() {
        eprintln!("    {}", console::style("(no output captured)").dim());
    } else {
        for line in lines {
            eprintln!("    {line}");
        }
    }
    eprintln!("    {separator}");
}

fn format_exit_status(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => status.to_string(),
    }
}

fn is_port_ready(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
}

fn kill_servers(servers: &mut [StartedServer]) {
    let mut children: Vec<&mut CapturedChild> =
        servers.iter_mut().map(|server| &mut server.child).collect();
    process::terminate_captured_group(&mut children);
}

/// Set an environment variable on the current process. Wrapped here
/// because `std::env::set_var` is `unsafe` on newer Rust editions and
/// the workspace denies `unsafe_code`. This call is sound because
/// `xtask e2e` runs single-threaded up to the point we set it.
#[allow(unsafe_code)]
fn set_env_var(key: &str, value: impl AsRef<std::ffi::OsStr>) {
    // SAFETY: single-threaded; no other thread is reading or writing
    // process env. Children inherit the new value when spawned later.
    unsafe { std::env::set_var(key, value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn press_prepares_shared_binaries_before_servers() -> Result<(), &'static str> {
        let press = SUITES
            .iter()
            .find(|suite| suite.name == "webui-press")
            .ok_or("Press suite must be configured")?;
        assert_eq!(press.pre_script, Some("build:e2e"));
        assert_eq!(press.test_script, "test:e2e");
        Ok(())
    }

    #[test]
    fn all_suite_cargo_run_scripts_are_prebuilt() -> Result<(), Box<dyn std::error::Error>> {
        let root = util::workspace_root()?;
        let prebuilt: Vec<&str> = PREBUILT_SERVER_PACKAGES
            .iter()
            .map(|spec| spec.package)
            .collect();

        for suite in SUITES {
            let dir = root.join(suite.dir);
            for &script in suite.scripts {
                let script_text = read_package_script(&dir, script)?;
                if mentions_cargo_run(&script_text) {
                    let (pkg, _) = parse_cargo_run_script(&script_text).ok_or_else(|| {
                        format!(
                            "Suite '{}' script '{}' invokes cargo run in an unsupported form: {}",
                            suite.name, script, script_text
                        )
                    })?;
                    assert!(
                        prebuilt.contains(&pkg),
                        "Suite '{}' script '{}' invokes un-prebuilt Cargo package '{}' — \
                         add it to PREBUILT_SERVER_PACKAGES in xtask/src/e2e.rs",
                        suite.name,
                        script,
                        pkg
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn parse_cargo_run_script_handles_valid_and_shell_scripts() {
        assert_eq!(
            parse_cargo_run_script("cargo run -p marketplace-api -- --port 3004"),
            Some(("marketplace-api", vec!["--port", "3004"]))
        );
        assert_eq!(
            parse_cargo_run_script(
                "cargo run --package microsoft-webui-cli -- serve ./src --port 3000"
            ),
            Some((
                "microsoft-webui-cli",
                vec!["serve", "./src", "--port", "3000"]
            ))
        );
        assert_eq!(
            parse_cargo_run_script("cargo run --package=marketplace-api"),
            Some(("marketplace-api", Vec::new()))
        );
        assert_eq!(parse_cargo_run_script("node server/index.mjs"), None);
        assert_eq!(
            parse_cargo_run_script("cargo run -p marketplace-api --release -- --port 3004"),
            None
        );
        assert_eq!(
            parse_cargo_run_script("cargo run -p foo -- --port 3000 && echo done"),
            None
        );
    }

    #[test]
    fn resolve_server_command_uses_prebuilt_binary_and_rejects_unprebuilt_cargo_run(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("package.json"),
            r#"{
                "scripts": {
                    "start:server": "cargo run -p marketplace-api -- --port 3004",
                    "start:other": "cargo run -p unbuilt-crate -- --port 3099",
                    "start:api": "node server/index.mjs --port 3021"
                }
            }"#,
        )?;

        let binary = dir.path().join("marketplace-api-bin");
        let binaries = HashMap::from([("marketplace-api", binary.clone())]);

        let (direct_cmd, bin_name) = resolve_server_command(dir.path(), "start:server", &binaries)?;
        assert_eq!(direct_cmd.get_program(), binary.as_os_str());
        assert_eq!(
            direct_cmd.get_args().collect::<Vec<_>>(),
            vec!["--port", "3004"]
        );
        assert_eq!(bin_name, Some("marketplace-api"));

        let err = resolve_server_command(dir.path(), "start:other", &binaries)
            .err()
            .ok_or("un-prebuilt cargo run must return an error")?;
        assert!(err.contains("unbuilt-crate"));
        assert!(err.contains("PREBUILT_SERVER_PACKAGES"));

        let (node_cmd, node_bin) = resolve_server_command(dir.path(), "start:api", &binaries)?;
        assert_eq!(node_bin, None);
        assert!(node_cmd
            .get_args()
            .any(|arg| arg == std::ffi::OsStr::new("start:api")));
        Ok(())
    }

    #[test]
    fn wait_for_ports_detects_early_server_exit_with_output(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let unbound_port = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            listener.local_addr()?.port()
        };
        let mut command = util::build_command(
            "node",
            &[
                "-e",
                "console.error('fatal-startup-boom'); process.exit(42);",
            ],
        );
        let child = process::spawn_command_captured("crash-suite/start:server", &mut command)
            .ok_or("failed to spawn crashing node fixture")?;
        let mut servers = vec![StartedServer {
            suite: "crash-suite",
            script: "start:server",
            child,
        }];
        let mut targets = vec![PortTarget {
            port: unbound_port,
            suite: "crash-suite",
            ready: false,
        }];
        let ctrlc = AtomicBool::new(false);

        let started = Instant::now();
        let outcome = wait_for_ports(&mut targets, &mut servers, Duration::from_secs(30), &ctrlc);
        kill_servers(&mut servers);

        assert!(
            started.elapsed() < Duration::from_secs(10),
            "early exit should fail immediately instead of waiting out the timeout"
        );
        match outcome {
            WaitOutcome::ServerExited {
                label,
                status,
                output,
            } => {
                assert_eq!(label, "crash-suite/start:server");
                assert!(status.contains("42"), "unexpected status: {status}");
                assert!(
                    output
                        .iter()
                        .any(|line| line.contains("fatal-startup-boom")),
                    "expected captured stderr output, got: {output:?}"
                );
            }
            _ => return Err("expected WaitOutcome::ServerExited".into()),
        }
        Ok(())
    }

    fn wait_for_captured_line(
        child: &CapturedChild,
        expected: &str,
        deadline: Duration,
    ) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < deadline {
            if child
                .snapshot_output()
                .iter()
                .any(|line| line.contains(expected))
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(format!(
            "timed out waiting for captured line containing '{expected}'; captured: {:?}",
            child.snapshot_output()
        ))
    }

    #[test]
    fn wait_for_ports_reports_captured_output_on_timeout() -> Result<(), Box<dyn std::error::Error>>
    {
        let unbound_port = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            listener.local_addr()?.port()
        };
        let mut command = util::build_command(
            "node",
            &[
                "-e",
                "process.stderr.write('partial-startup-error'); console.log('still-initializing'); setTimeout(() => {}, 30000);",
            ],
        );
        let child = process::spawn_command_captured("slow-suite/start:server", &mut command)
            .ok_or("failed to spawn sleeping node fixture")?;

        // Wait for Node to emit its startup output before exercising the short
        // readiness timeout so slow CI scheduling cannot race the assertion.
        wait_for_captured_line(&child, "still-initializing", Duration::from_secs(10))?;

        let mut servers = vec![StartedServer {
            suite: "slow-suite",
            script: "start:server",
            child,
        }];
        let mut targets = vec![PortTarget {
            port: unbound_port,
            suite: "slow-suite",
            ready: false,
        }];
        let ctrlc = AtomicBool::new(false);

        let outcome = wait_for_ports(
            &mut targets,
            &mut servers,
            Duration::from_millis(150),
            &ctrlc,
        );

        match outcome {
            WaitOutcome::TimedOut {
                unready,
                diagnostics,
            } => {
                assert_eq!(unready, vec![(unbound_port, "slow-suite")]);
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(diagnostics[0].0, "slow-suite/start:server");
                assert!(
                    diagnostics[0]
                        .1
                        .iter()
                        .any(|line| line.contains("still-initializing")),
                    "expected captured complete line in timeout diagnostics, got: {:?}",
                    diagnostics[0].1
                );
                assert!(
                    diagnostics[0]
                        .1
                        .iter()
                        .any(|line| line.contains("partial-startup-error")),
                    "expected drained partial line without newline in timeout diagnostics, got: {:?}",
                    diagnostics[0].1
                );
            }
            _ => return Err("expected WaitOutcome::TimedOut".into()),
        }
        Ok(())
    }

    #[test]
    fn wait_for_ports_succeeds_when_all_ports_listen() -> Result<(), Box<dyn std::error::Error>> {
        let listener_a = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let listener_b = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port_a = listener_a.local_addr()?.port();
        let port_b = listener_b.local_addr()?.port();

        let mut command = util::build_command("node", &["-e", "setTimeout(() => {}, 30000);"]);
        let child = process::spawn_command_captured("ready-suite/start:server", &mut command)
            .ok_or("failed to spawn sleeping node fixture")?;
        let mut servers = vec![StartedServer {
            suite: "ready-suite",
            script: "start:server",
            child,
        }];
        let mut targets = vec![
            PortTarget {
                port: port_a,
                suite: "ready-suite",
                ready: false,
            },
            PortTarget {
                port: port_b,
                suite: "ready-suite",
                ready: false,
            },
        ];
        let ctrlc = AtomicBool::new(false);

        let outcome = wait_for_ports(&mut targets, &mut servers, Duration::from_secs(5), &ctrlc);
        kill_servers(&mut servers);
        drop(listener_a);
        drop(listener_b);

        assert!(matches!(outcome, WaitOutcome::AllReady));
        Ok(())
    }
}
