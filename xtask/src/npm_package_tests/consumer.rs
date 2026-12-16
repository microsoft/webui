// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::node_addons;
use crate::publish::{press_cli_binary, PlatformEntry};
use crate::util::{build_command, run_command_quiet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::Command;

pub(super) struct PackedTarballs {
    pub(super) version: String,
    pub(super) webui: String,
    pub(super) webui_platform: String,
    pub(super) press: String,
    pub(super) press_platform: String,
}

pub(super) fn pack_and_validate(
    root: &Path,
    platform: &PlatformEntry,
    version: &str,
    tarballs_dir: &Path,
) -> Result<PackedTarballs, String> {
    let dest = tarballs_dir.to_string_lossy();
    for pkg in [
        "webui",
        platform.npm_package,
        "webui-press",
        platform.press_npm_package,
    ] {
        let pkg_dir = root.join("packages").join(pkg);
        run_command_quiet(
            "pnpm",
            &["pack", "--pack-destination", dest.as_ref()],
            Some(&pkg_dir),
        )
        .map_err(|error| format!("pnpm pack failed for packages/{pkg}: {error}"))?;
    }

    let tarballs = PackedTarballs {
        version: version.to_string(),
        webui: format!("microsoft-webui-{version}.tgz"),
        webui_platform: format!("microsoft-{}-{version}.tgz", platform.npm_package),
        press: format!("microsoft-webui-press-{version}.tgz"),
        press_platform: format!("microsoft-{}-{version}.tgz", platform.press_npm_package),
    };

    let validator = root.join("scripts/validate-node-packages.mjs");
    let platform_archive = tarballs_dir.join(&tarballs.webui_platform);
    let mut validate = build_command(
        "node",
        &[
            validator.to_string_lossy().as_ref(),
            platform_archive.to_string_lossy().as_ref(),
        ],
    );
    validate.current_dir(root);
    node_addons::run_checked(&mut validate, "validate-node-packages.mjs")?;

    verify_press_tarball(
        tarballs_dir,
        &tarballs.press_platform,
        &format!("package/bin/{}", press_cli_binary(platform)),
    )?;
    Ok(tarballs)
}

fn verify_press_tarball(
    tarballs_dir: &Path,
    archive_name: &str,
    expected_entry: &str,
) -> Result<(), String> {
    let rel_archive = format!("./{archive_name}");
    let mut tar = Command::new("tar");
    tar.args(["-tzf", &rel_archive]).current_dir(tarballs_dir);
    let output = node_addons::run_checked(&mut tar, "inspect packed press platform archive")?;
    let listing = String::from_utf8_lossy(&output.stdout);
    for required in ["package/package.json", "package/LICENSE", expected_entry] {
        if !listing.lines().any(|line| line.trim() == required) {
            return Err(format!(
                "{archive_name} is missing required entry {required}"
            ));
        }
    }
    Ok(())
}

pub(super) fn verify_fresh_consumer(
    root: &Path,
    platform: &PlatformEntry,
    tarballs: &PackedTarballs,
    consumer_dir: &Path,
    empty_path_dir: &Path,
) -> Result<(), String> {
    fs::write(consumer_dir.join("package.json"), "{\"private\":true}\n")
        .map_err(|error| format!("failed to write consumer package.json: {error}"))?;

    let specs = [
        format!("../tarballs/{}", tarballs.webui),
        format!("../tarballs/{}", tarballs.webui_platform),
        format!("../tarballs/{}", tarballs.press),
        format!("../tarballs/{}", tarballs.press_platform),
    ];
    run_command_quiet(
        "npm",
        &[
            "install",
            "--offline",
            "--omit=optional",
            "--no-audit",
            "--no-fund",
            &specs[0],
            &specs[1],
            &specs[2],
            &specs[3],
        ],
        Some(consumer_dir),
    )
    .map_err(|error| format!("offline consumer npm install failed: {error}"))?;

    let smoke_script = root.join("scripts/test-node-package.mjs");
    let mut node_smoke = build_command("node", &[smoke_script.to_string_lossy().as_ref()]);
    node_smoke.current_dir(consumer_dir);
    node_addons::run_checked(&mut node_smoke, "test-node-package.mjs")?;

    verify_node_free_cli(platform, &tarballs.version, consumer_dir, empty_path_dir)
}

fn verify_node_free_cli(
    platform: &PlatformEntry,
    version: &str,
    consumer_dir: &Path,
    empty_path_dir: &Path,
) -> Result<(), String> {
    #[cfg(windows)]
    let pwsh_exe = which::which("pwsh").ok();

    let isolated_path = node_free_path(empty_path_dir)?;
    assert_node_absent_from_path(consumer_dir, &isolated_path)?;

    let direct_cli = consumer_dir
        .join("node_modules/@microsoft/webui/bin")
        .join(platform.cli_binary);
    let mut direct = Command::new(&direct_cli);
    direct.args(["press", "--version"]);
    apply_isolated_cli_env(&mut direct, consumer_dir, &isolated_path);
    assert_press_version(&mut direct, "direct native CLI", version)?;

    #[cfg(not(windows))]
    {
        let bin_shim = consumer_dir.join("node_modules/.bin/webui");
        let mut shim = Command::new(&bin_shim);
        shim.args(["press", "--version"]);
        apply_isolated_cli_env(&mut shim, consumer_dir, &isolated_path);
        assert_press_version(&mut shim, "node_modules/.bin/webui shim", version)?;
    }

    #[cfg(windows)]
    {
        let mut cmd_shim = Command::new("cmd");
        cmd_shim.args([
            "/d",
            "/c",
            r".\node_modules\.bin\webui.cmd",
            "press",
            "--version",
        ]);
        apply_isolated_cli_env(&mut cmd_shim, consumer_dir, &isolated_path);
        assert_press_version(&mut cmd_shim, "cmd.exe webui.cmd shim", version)?;

        if let Some(pwsh) = pwsh_exe {
            let mut pwsh_shim = Command::new(pwsh);
            pwsh_shim.args([
                "-NoProfile",
                "-Command",
                "& ./node_modules/.bin/webui.cmd press --version; exit $LASTEXITCODE",
            ]);
            apply_isolated_cli_env(&mut pwsh_shim, consumer_dir, &isolated_path);
            assert_press_version(&mut pwsh_shim, "pwsh webui.cmd shim", version)?;
        }
    }
    Ok(())
}

fn assert_press_version(command: &mut Command, label: &str, version: &str) -> Result<(), String> {
    let output = node_addons::run_checked(command, label)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.contains(version) {
        return Err(format!(
            "{label} did not report expected version {version}: {stdout}"
        ));
    }
    Ok(())
}

fn apply_isolated_cli_env(command: &mut Command, consumer_dir: &Path, isolated_path: &OsStr) {
    command
        .current_dir(consumer_dir)
        .env("PATH", isolated_path)
        .env_remove("WEBUI_BINARY_PATH")
        .env_remove("WEBUI_PRESS_BINARY_PATH")
        .env_remove("WEBUI_ADDON_PATH")
        .env_remove("WEBUI_BUILD_ADDON_PATH");
}

pub(super) fn node_free_path(empty_path_dir: &Path) -> Result<OsString, String> {
    #[cfg(windows)]
    {
        let _ = empty_path_dir;
        let system_root =
            std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
        let root_path = PathBuf::from(&system_root);
        std::env::join_paths([root_path.join("System32"), root_path])
            .map_err(|error| format!("failed to join Windows system PATH: {error}"))
    }
    #[cfg(not(windows))]
    {
        if !Path::new("/usr/bin/node").exists() && !Path::new("/bin/node").exists() {
            Ok(OsString::from("/usr/bin:/bin"))
        } else {
            Ok(empty_path_dir.as_os_str().to_os_string())
        }
    }
}

pub(super) fn assert_node_absent_from_path(
    cwd: &Path,
    isolated_path: &OsStr,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        // Use `which_in` rather than `Command::new("node")` because Win32 `CreateProcessW`
        // resolves bare executable names against the *parent* process's PATH, not the child's.
        if let Ok(found) = which::which_in("node", Some(isolated_path), cwd) {
            return Err(format!(
                "node is still reachable on isolated PATH at {}",
                found.display()
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        for dir in std::env::split_paths(isolated_path) {
            let search_dir = if dir.as_os_str().is_empty() {
                cwd.to_path_buf()
            } else if dir.is_relative() {
                cwd.join(dir)
            } else {
                dir
            };
            let candidate = search_dir.join("node");
            if candidate.is_file()
                && fs::metadata(&candidate).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
            {
                return Err(format!(
                    "node is still reachable on isolated PATH at {}",
                    candidate.display()
                ));
            }
        }
        Ok(())
    }
}
