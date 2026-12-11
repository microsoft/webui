// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Examples build tasks.

use crate::cargo_artifacts::{self, Kind};
use crate::node_addons::{self, Addons};
use crate::util::{
    build_command, collect_child_dirs, display_name, run_command, run_command_quiet,
};
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::process::Stdio;

// ── Integration builds ──────────────────────────────────────────────────

pub struct BuildCommand {
    pub cmd: &'static str,
    pub args: &'static [&'static str],
    pub cwd: Option<&'static str>,
}

pub struct IntegrationBuild {
    pub name: &'static str,
    pub commands: &'static [BuildCommand],
    pub run_commands: &'static [BuildCommand],
}

pub const INTEGRATION_BUILDS: &[IntegrationBuild] = &[
    IntegrationBuild {
        name: "node",
        commands: &[
            BuildCommand {
                cmd: "node",
                args: &["--check", "index.js"],
                cwd: Some("examples/integration/node"),
            },
            BuildCommand {
                cmd: "node",
                args: &["--check", "streaming-server.js"],
                cwd: Some("examples/integration/node"),
            },
        ],
        run_commands: &[],
    },
    IntegrationBuild {
        name: "node-addon-bench",
        commands: &[BuildCommand {
            cmd: "node",
            args: &["--check", "bench.mjs"],
            cwd: Some("examples/integration/node-addon-bench"),
        }],
        run_commands: &[],
    },
    IntegrationBuild {
        name: "lazy-ui-bench",
        commands: &[
            BuildCommand {
                cmd: "node",
                args: &["--check", "fixture.mjs"],
                cwd: Some("examples/integration/lazy-ui-bench"),
            },
            BuildCommand {
                cmd: "node",
                args: &["--check", "bench.mjs"],
                cwd: Some("examples/integration/lazy-ui-bench"),
            },
            BuildCommand {
                cmd: "node",
                args: &["--check", "responsiveness.mjs"],
                cwd: Some("examples/integration/lazy-ui-bench"),
            },
            BuildCommand {
                cmd: "node",
                args: &["--check", "triggers.mjs"],
                cwd: Some("examples/integration/lazy-ui-bench"),
            },
            BuildCommand {
                cmd: "node",
                args: &["--check", "portal.mjs"],
                cwd: Some("examples/integration/lazy-ui-bench"),
            },
            BuildCommand {
                cmd: "node",
                args: &[
                    "--test",
                    "responsiveness.test.mjs",
                    "portal/serve.test.mjs",
                    "portal/portal.test.mjs",
                ],
                cwd: Some("examples/integration/lazy-ui-bench"),
            },
        ],
        run_commands: &[],
    },
    IntegrationBuild {
        name: "electron",
        commands: &[BuildCommand {
            cmd: "pnpm",
            args: &["run", "build"],
            cwd: Some("examples/integration/electron"),
        }],
        run_commands: &[],
    },
    IntegrationBuild {
        name: "rust",
        commands: &[BuildCommand {
            cmd: "cargo",
            args: &[
                "check",
                "--manifest-path",
                "examples/integration/rust/Cargo.toml",
            ],
            cwd: None,
        }],
        run_commands: &[],
    },
    IntegrationBuild {
        name: "tauri",
        commands: &[BuildCommand {
            cmd: "cargo",
            args: &[
                "test",
                "--manifest-path",
                "examples/integration/tauri/Cargo.toml",
                "--locked",
                "--no-default-features",
            ],
            cwd: None,
        }],
        run_commands: &[],
    },
];

fn run_integration_builds(addons: &Addons) -> Result<(), String> {
    if INTEGRATION_BUILDS.is_empty() {
        eprintln!(
            "  {} no integration build entries configured",
            console::style("•").dim()
        );
        return Ok(());
    }

    for integration in INTEGRATION_BUILDS {
        eprintln!(
            "  {} integration: {}",
            console::style("•").dim(),
            integration.name
        );
        for command in integration.commands {
            let cwd = command.cwd.map(Path::new);
            let mut child = build_command(command.cmd, command.args);
            if let Some(cwd) = cwd {
                child.current_dir(cwd);
            }
            addons.apply(&mut child);
            node_addons::run_checked(&mut child, "integration build").map_err(|message| {
                format!(
                    "integration '{}' command failed: {}",
                    integration.name, message
                )
            })?;
        }
    }

    Ok(())
}

// ── App builds ──────────────────────────────────────────────────────────

fn is_example_app_dir(app_dir: &Path) -> bool {
    app_dir.join("package.json").is_file()
}

fn run_app_builds(addons: &Addons, cli: &Path) -> Result<(), String> {
    use std::thread;

    let apps_root = Path::new("examples/app");
    let app_dirs: Vec<_> = collect_child_dirs(apps_root)?
        .into_iter()
        .filter(|app_dir| is_example_app_dir(app_dir))
        .collect();

    if app_dirs.is_empty() {
        eprintln!(
            "  {} no example apps found under examples/app",
            console::style("•").dim()
        );
        return Ok(());
    }

    // Build all apps in parallel — each is independent
    let handles: Vec<_> = app_dirs
        .into_iter()
        .map(|app_dir| {
            let addons = addons.clone();
            let cli = cli.to_path_buf();
            thread::spawn(move || {
                let app_name = display_name(&app_dir);
                if !has_script(&app_dir, "build") {
                    return Err(format!(
                        "app '{}' is missing a package.json build script at {}",
                        app_name,
                        app_dir.join("package.json").display()
                    ));
                }

                run_app_build_script(&app_dir, &addons, &cli)
                    .map_err(|message| format!("app '{}' build failed: {}", app_name, message))?;

                eprintln!("  {} app: {}", console::style("•").dim(), app_name);
                Ok(())
            })
        })
        .collect();

    let mut errors = Vec::new();
    for handle in handles {
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(e),
            Err(_) => errors.push("thread panicked during app build".to_string()),
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

pub fn run_example_builds() -> Result<(), String> {
    let addons = node_addons::build(true)?;
    run_integration_builds(&addons)?;
    ensure_example_wasm()?;
    ensure_example_deps()?;
    let cli = build_example_cli()?;
    run_app_builds(&addons, &cli)
}

fn build_example_cli() -> Result<std::path::PathBuf, String> {
    let mut command = build_command(
        "cargo",
        &[
            "build",
            "--locked",
            "-p",
            "microsoft-webui-cli",
            "--message-format=json-render-diagnostics",
        ],
    );
    let output = node_addons::run_checked(&mut command, "example CLI build")?;
    cargo_artifacts::find(&output.stdout, "webui", Kind::Executable)
}

/// Build the shared workspace JS packages once, before the parallel app builds.
///
/// Every example app's `build:deps` step compiles the shared packages
/// (`@microsoft/webui`, `@microsoft/webui-framework`, `@microsoft/webui-delivery`)
/// with `tsc` into their `dist/` directories. Building the apps in parallel
/// makes those `tsc` invocations race with imports of shared native SDK bindings.
///
/// Building the shared packages once here seeds their outputs and the
/// incremental `.tsbuildinfo` (the shared tsconfigs set `"incremental": true`),
/// so each per-app `build:deps` becomes a no-op emit that never rewrites the
/// shared files concurrently. Mirrors `ensure_example_wasm`: one up-front build
/// keeps `build-examples` self-contained. This is strictly less work than the
/// status quo, which ran the same shared build once per app in parallel.
fn ensure_example_deps() -> Result<(), String> {
    run_command_quiet(
        "pnpm",
        &[
            "--filter",
            "@microsoft/webui",
            "--filter",
            "@microsoft/webui-framework",
            "--filter",
            "@microsoft/webui-delivery",
            "--filter",
            "@microsoft/webui-desktop",
            "run",
            "build",
        ],
        None,
    )
    .map_err(|message| format!("shared example dependency build failed: {message}"))
}

/// Build the handler-only WASM bundle once, before the parallel app builds,
/// when it is not already present.
///
/// Example apps (e.g. `service-worker`) copy only the handler bundle during
/// their own build and otherwise spawn a nested `cargo xtask build-wasm --handler`.
/// Running that nested build inside the parallel app builds races the other
/// apps for the Cargo target-directory lock and fails in CI, where no earlier
/// step has produced the bundle. Building only the handler variant here keeps
/// `build-examples` self-contained while avoiding redundant `all` and `parser`
/// compiles that are covered by `cargo xtask build-wasm` and the dedicated WASM
/// CI job. Locally the gate builds all WASM variants in an earlier phase, so
/// this check is a no-op and adds no cost.
fn ensure_example_wasm() -> Result<(), String> {
    let handler_dir = Path::new(crate::build_wasm::WASM_OUTPUT_DIR).join("handler");
    if has_handler_wasm(&handler_dir) {
        return Ok(());
    }
    crate::build_wasm::run_handler()
}

fn has_handler_wasm(handler_dir: &Path) -> bool {
    crate::build_wasm::HANDLER_OUTPUT_FILES
        .iter()
        .all(|file| handler_dir.join(file).is_file())
}

fn run_app_build_script(app_dir: &Path, addons: &Addons, cli: &Path) -> Result<(), String> {
    let mut command = build_command("pnpm", &["run", "build"]);
    addons.apply(&mut command);
    command
        .current_dir(app_dir)
        .env("WEBUI_BINARY_PATH", cli)
        .env("CARGO_INCREMENTAL", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match command.output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => {
            let mut msg = String::new();
            if let Ok(s) = String::from_utf8(output.stdout) {
                msg.push_str(&s);
            }

            if let Ok(s) = String::from_utf8(output.stderr) {
                msg.push_str(&s);
            }
            if msg.is_empty() {
                msg = format!("exit code {}", output.status.code().unwrap_or(1));
            }
            Err(msg)
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Check whether an app package declares a non-empty npm script.
fn has_script(app_dir: &Path, script: &str) -> bool {
    let Ok(content) = fs::read_to_string(app_dir.join("package.json")) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
        return false;
    };
    value
        .get("scripts")
        .and_then(|scripts| scripts.get(script))
        .and_then(|script_value| script_value.as_str())
        .is_some_and(|script_text| !script_text.is_empty())
}

// ── Run integration with app ────────────────────────────────────────────

pub fn run_integration_app(integration: Option<&str>, app: Option<&str>) -> ExitCode {
    let (Some(integration_name), Some(app_name)) = (integration, app) else {
        eprintln!(
            "Usage: cargo xtask run <integration> <app>\n\n\
             Available integrations: {}\n\
             Available apps: {}",
            available_integrations(),
            available_apps().unwrap_or_else(|_| "(unable to list)".into()),
        );
        return ExitCode::FAILURE;
    };

    let Some(build) = find_integration(integration_name) else {
        eprintln!(
            "Unknown integration '{}'\nAvailable: {}",
            integration_name,
            available_integrations(),
        );
        return ExitCode::FAILURE;
    };

    let app_dir = Path::new("examples/app").join(app_name);
    if !app_dir.is_dir() {
        eprintln!(
            "Unknown app '{}'\nAvailable: {}",
            app_name,
            available_apps().unwrap_or_else(|_| "(unable to list)".into()),
        );
        return ExitCode::FAILURE;
    }

    eprintln!(
        "{} running {} with app {}",
        console::style("▸").cyan().bold(),
        integration_name,
        app_name
    );
    for cmd in build.run_commands {
        let mut args: Vec<&str> = cmd.args.to_vec();
        args.extend_from_slice(&["--app", app_name]);
        let cwd = cmd.cwd.map(Path::new);
        if let Err(message) = run_command(cmd.cmd, &args, cwd) {
            eprintln!("  {} {}", console::style("✘").red().bold(), message);
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}

fn find_integration(name: &str) -> Option<&'static IntegrationBuild> {
    INTEGRATION_BUILDS.iter().find(|b| b.name == name)
}

fn available_integrations() -> String {
    INTEGRATION_BUILDS
        .iter()
        .map(|b| b.name)
        .collect::<Vec<_>>()
        .join(", ")
}

fn available_apps() -> Result<String, String> {
    let dirs = collect_child_dirs(Path::new("examples/app"))?;
    let names: Vec<String> = dirs
        .iter()
        .filter(|d| is_example_app_dir(d))
        .map(|d| display_name(d))
        .collect();
    Ok(names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::{has_handler_wasm, is_example_app_dir};
    use crate::build_wasm::HANDLER_OUTPUT_FILES;
    use std::fs;

    #[test]
    fn ignores_generated_directories_without_app_manifest() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let app_dir = temp.path().join("routes-advanced");
        fs::create_dir(&app_dir)?;
        fs::create_dir(app_dir.join("dist"))?;

        assert!(!is_example_app_dir(&app_dir));
        Ok(())
    }

    #[test]
    fn treats_package_directories_as_apps() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let app_dir = temp.path().join("calculator");
        fs::create_dir(&app_dir)?;
        fs::write(app_dir.join("package.json"), "{}\n")?;

        assert!(is_example_app_dir(&app_dir));
        Ok(())
    }

    #[test]
    fn handler_wasm_check_requires_all_runtime_files() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let handler_dir = temp.path().join("handler");
        assert!(!has_handler_wasm(&handler_dir));

        fs::create_dir(&handler_dir)?;
        for file in &HANDLER_OUTPUT_FILES[..HANDLER_OUTPUT_FILES.len() - 1] {
            fs::write(handler_dir.join(file), b"content")?;
        }
        assert!(!has_handler_wasm(&handler_dir));

        let last = HANDLER_OUTPUT_FILES[HANDLER_OUTPUT_FILES.len() - 1];
        fs::write(handler_dir.join(last), b"content")?;
        assert!(has_handler_wasm(&handler_dir));
        Ok(())
    }
}
