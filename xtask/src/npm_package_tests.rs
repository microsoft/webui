// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Host npm tarball validation and offline consumer smoke test (`cargo xtask test-npm-package`).
//!
//! Reuses host CLI, Press sidecar, and Node addon binaries already built on disk
//! (for example after `cargo build --workspace` + `cargo xtask build-examples` in CI),
//! temporarily stages them into `packages/webui-<host>` and `packages/webui-press-<host>`
//! with deterministic restoration on exit, packs the four npm tarballs, validates
//! archive integrity, and exercises an offline consumer with `node` removed from `PATH`.

#[path = "npm_package_tests/consumer.rs"]
mod consumer;
#[path = "npm_package_tests/manifests.rs"]
mod manifests;
#[cfg(test)]
#[path = "npm_package_tests/tests.rs"]
mod tests;

use crate::node_addons::{self, Addons};
use crate::publish::{detect_host_triple, press_cli_binary, PlatformEntry, PLATFORMS};
use crate::util::{build_command, run_command_quiet};
use crate::version;
use consumer::{pack_and_validate, verify_fresh_consumer};
use manifests::{validate_platform_manifests, StagedPackageGuard};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Options {
    prebuilt: bool,
}

#[derive(Debug)]
struct HostArtifacts {
    cli: PathBuf,
    press_cli: PathBuf,
    addons: Addons,
}

pub(crate) fn run(args: &[String]) -> ExitCode {
    match parse_args(args).and_then(run_with_options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "  {} npm package tests failed: {error}",
                console::style("✘").red().bold()
            );
            ExitCode::FAILURE
        }
    }
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    match args {
        [] => Ok(Options { prebuilt: false }),
        [flag] if flag == "--prebuilt" => Ok(Options { prebuilt: true }),
        _ => Err("Usage: cargo xtask test-npm-package [--prebuilt]".to_string()),
    }
}

fn run_with_options(options: Options) -> Result<(), String> {
    let raw_root = std::env::current_dir().map_err(|error| error.to_string())?;
    let root = strip_windows_verbatim(&raw_root);
    let version = version::read_version()?;

    validate_platform_manifests(&root, &version)?;

    let host_triple = detect_host_triple();
    let platform = PLATFORMS
        .iter()
        .find(|entry| entry.triple == host_triple)
        .ok_or_else(|| format!("unsupported host target triple: {host_triple}"))?;

    eprintln!(
        "\n{} Validating npm packages and offline consumer for {}",
        console::style("▸").cyan().bold(),
        console::style(platform.platform_suffix).bold(),
    );

    let artifacts = resolve_host_artifacts(&root, platform, options.prebuilt)?;
    ensure_webui_js_package(&root, &artifacts.cli, options.prebuilt)?;

    let temp = tempfile::Builder::new()
        .prefix("webui-npm-package-test-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let backup_dir = temp.path().join("backups");
    let tarballs_dir = temp.path().join("tarballs");
    let consumer_dir = temp.path().join("consumer");
    let empty_path_dir = temp.path().join("empty-path");
    for dir in [&backup_dir, &tarballs_dir, &consumer_dir, &empty_path_dir] {
        fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }

    let tarballs = {
        let mut guard = StagedPackageGuard::new();
        stage_host_packages(&root, platform, &artifacts, &backup_dir, &mut guard)?;
        pack_and_validate(&root, platform, &version, &tarballs_dir)?
    };

    verify_fresh_consumer(&root, platform, &tarballs, &consumer_dir, &empty_path_dir)?;

    eprintln!(
        "  {} Verified packed npm tarballs and Node-free CLI consumer ({})",
        console::style("✔").green(),
        console::style(platform.platform_suffix).bold(),
    );
    Ok(())
}

fn resolve_host_artifacts(
    root: &Path,
    platform: &PlatformEntry,
    prebuilt: bool,
) -> Result<HostArtifacts, String> {
    let raw_target_dir = node_addons::target_directory(root)?;
    let target_dir = strip_windows_verbatim(&raw_target_dir);

    let mut cli = find_host_binary(&target_dir, platform.triple, platform.cli_binary);
    let mut press_cli = find_host_binary(&target_dir, platform.triple, press_cli_binary(platform));
    if cli.is_none() || press_cli.is_none() {
        if prebuilt {
            return Err(format!(
                "missing prebuilt host executables under {} (cli={}, press={}); \
                 run `cargo build -p microsoft-webui-cli -p microsoft-webui-press` first or omit `--prebuilt`",
                target_dir.display(),
                cli.is_some(),
                press_cli.is_some(),
            ));
        }
        run_command_quiet(
            "cargo",
            &[
                "build",
                "--locked",
                "-p",
                "microsoft-webui-cli",
                "-p",
                "microsoft-webui-press",
            ],
            Some(root),
        )
        .map_err(|error| format!("failed to build CLI binaries: {error}"))?;
        cli = find_host_binary(&target_dir, platform.triple, platform.cli_binary);
        press_cli = find_host_binary(&target_dir, platform.triple, press_cli_binary(platform));
    }

    let addons = match find_host_addons(&target_dir, platform) {
        Some(addons) => addons,
        None if prebuilt => {
            return Err(format!(
                "missing prebuilt Node addons ({}) under {} and {}/node-build; \
                 run `cargo xtask build-node-addons` first or omit `--prebuilt`",
                platform.node_addon,
                target_dir.display(),
                target_dir.display(),
            ));
        }
        None => node_addons::build_for(root, false, None)?,
    };

    Ok(HostArtifacts {
        cli: cli.ok_or_else(|| format!("missing built {}", platform.cli_binary))?,
        press_cli: press_cli
            .ok_or_else(|| format!("missing built {}", press_cli_binary(platform)))?,
        addons,
    })
}

fn find_host_binary(target_dir: &Path, triple: &str, binary_name: &str) -> Option<PathBuf> {
    let candidates = [
        target_dir.join("release").join(binary_name),
        target_dir.join("debug").join(binary_name),
        target_dir.join(triple).join("release").join(binary_name),
        target_dir.join(triple).join("debug").join(binary_name),
    ];
    candidates
        .iter()
        .filter(|path| path.is_file())
        .max_by_key(|path| file_mtime(path))
        .cloned()
}

fn find_host_addons(target_dir: &Path, platform: &PlatformEntry) -> Option<Addons> {
    let addon = platform.node_addon;
    let builder_root = target_dir.join("node-build");
    let pairs = [
        (
            target_dir.join("release").join(addon),
            builder_root.join("release").join(addon),
        ),
        (
            target_dir.join("debug").join(addon),
            builder_root.join("debug").join(addon),
        ),
        (
            target_dir.join(platform.triple).join("release").join(addon),
            builder_root
                .join(platform.triple)
                .join("release")
                .join(addon),
        ),
        (
            target_dir.join(platform.triple).join("debug").join(addon),
            builder_root.join(platform.triple).join("debug").join(addon),
        ),
    ];

    pairs
        .into_iter()
        .filter(|(runtime, builder)| runtime.is_file() && builder.is_file())
        .max_by_key(|(runtime, builder)| file_mtime(runtime).min(file_mtime(builder)))
        .map(|(runtime, builder)| Addons { runtime, builder })
}

fn file_mtime(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn ensure_webui_js_package(root: &Path, cli: &Path, prebuilt: bool) -> Result<(), String> {
    let webui_dir = root.join("packages/webui");
    let dist_ready = ["index.js", "build.js", "install.js"]
        .iter()
        .all(|name| webui_dir.join("dist").join(name).is_file());
    if !dist_ready {
        if prebuilt {
            return Err("missing prebuilt packages/webui/dist/*.js; \
                 run `pnpm --filter @microsoft/webui build` first or omit `--prebuilt`"
                .to_string());
        }
        run_command_quiet(
            "pnpm",
            &["--filter", "@microsoft/webui", "build"],
            Some(root),
        )
        .map_err(|error| format!("failed to build @microsoft/webui: {error}"))?;
    }

    let mut install = build_command("node", &["dist/install.js"]);
    install
        .current_dir(&webui_dir)
        .env("WEBUI_BINARY_PATH", cli);
    node_addons::run_checked(&mut install, "sync @microsoft/webui native CLI shim")?;
    Ok(())
}

fn stage_host_packages(
    root: &Path,
    platform: &PlatformEntry,
    artifacts: &HostArtifacts,
    backup_dir: &Path,
    guard: &mut StagedPackageGuard,
) -> Result<(), String> {
    let webui_pkg = root.join("packages").join(platform.npm_package);
    let press_pkg = root.join("packages").join(platform.press_npm_package);
    guard.stage_file(
        &artifacts.cli,
        webui_pkg.join("bin").join(platform.cli_binary),
        backup_dir,
        true,
    )?;
    guard.stage_file(
        &artifacts.addons.runtime,
        webui_pkg.join("webui.node"),
        backup_dir,
        false,
    )?;
    guard.stage_file(
        &artifacts.addons.builder,
        webui_pkg.join("webui-build.node"),
        backup_dir,
        false,
    )?;
    guard.stage_file(
        &artifacts.press_cli,
        press_pkg.join("bin").join(press_cli_binary(platform)),
        backup_dir,
        true,
    )
}

fn strip_windows_verbatim(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(stripped) = text.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}
