// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::consumer::{assert_node_absent_from_path, node_free_path};
use super::manifests::{validate_platform_manifests, StagedPackageGuard};
use super::{find_host_addons, find_host_binary, parse_args, strip_windows_verbatim, Options};
use crate::publish::PLATFORMS;
use crate::util::workspace_root;
use crate::version;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

#[test]
fn parses_optional_prebuilt_flag_and_rejects_unknown_arguments() {
    assert_eq!(parse_args(&[]), Ok(Options { prebuilt: false }));
    assert_eq!(
        parse_args(&["--prebuilt".to_string()]),
        Ok(Options { prebuilt: true })
    );
    assert!(parse_args(&["--unknown".to_string()]).is_err());
    assert!(parse_args(&["--prebuilt".to_string(), "extra".to_string()]).is_err());
}

#[test]
fn all_twelve_platform_npm_manifests_match_workspace_contract() -> Result<(), String> {
    let root = workspace_root()?;
    let ver = version::read_version()?;
    validate_platform_manifests(&root, &ver)
}

#[test]
fn staged_package_guard_removes_new_files_and_restores_existing_ones(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let backup_dir = temp.path().join("backups");
    let pkg_dir = temp.path().join("packages/webui-host");
    fs::create_dir_all(&backup_dir)?;
    fs::create_dir_all(&pkg_dir)?;

    let existing = pkg_dir.join("webui.node");
    fs::write(&existing, b"original-addon-bytes")?;

    let src_cli = temp.path().join("built-webui");
    let src_addon = temp.path().join("built-addon");
    fs::write(&src_cli, b"fresh-cli-bytes")?;
    fs::write(&src_addon, b"fresh-addon-bytes")?;

    let created_cli = pkg_dir.join("bin/webui");
    {
        let mut guard = StagedPackageGuard::new();
        guard.stage_file(&src_cli, created_cli.clone(), &backup_dir, true)?;
        guard.stage_file(&src_addon, existing.clone(), &backup_dir, false)?;
        assert_eq!(fs::read(&created_cli)?, b"fresh-cli-bytes");
        assert_eq!(fs::read(&existing)?, b"fresh-addon-bytes");
    }

    assert!(!created_cli.exists(), "newly staged CLI must be removed");
    assert!(
        !pkg_dir.join("bin").exists(),
        "newly created bin/ directory must be removed"
    );
    assert_eq!(
        fs::read(&existing)?,
        b"original-addon-bytes",
        "pre-existing file must be restored byte-for-byte"
    );
    Ok(())
}

#[test]
fn resolves_prebuilt_host_binaries_and_matched_addon_pairs_without_rebuilding(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let target_dir = temp.path().join("target");
    let platform = &PLATFORMS[0];

    fs::create_dir_all(target_dir.join("debug"))?;
    fs::create_dir_all(target_dir.join("release"))?;
    fs::create_dir_all(target_dir.join("node-build/release"))?;

    let debug_cli = target_dir.join("debug").join(platform.cli_binary);
    fs::write(&debug_cli, b"debug-cli")?;
    thread::sleep(Duration::from_millis(20));
    let release_cli = target_dir.join("release").join(platform.cli_binary);
    fs::write(&release_cli, b"release-cli")?;

    assert_eq!(
        find_host_binary(&target_dir, platform.triple, platform.cli_binary),
        Some(release_cli),
    );

    // Only debug runtime exists (no debug compiler addon), while both release addons exist:
    // find_host_addons must select the complete release pair.
    fs::write(
        target_dir.join("debug").join(platform.node_addon),
        b"dbg-rt",
    )?;
    let rel_rt = target_dir.join("release").join(platform.node_addon);
    let rel_build = target_dir
        .join("node-build/release")
        .join(platform.node_addon);
    fs::write(&rel_rt, b"rel-rt")?;
    fs::write(&rel_build, b"rel-build")?;

    let resolved = find_host_addons(&target_dir, platform).ok_or("expected release addon pair")?;
    assert_eq!(resolved.runtime, rel_rt);
    assert_eq!(resolved.builder, rel_build);
    Ok(())
}

#[test]
fn isolated_node_free_path_excludes_node_executable() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let isolated = node_free_path(temp.path())?;
    assert_node_absent_from_path(temp.path(), &isolated)?;

    let fake_node_dir = temp.path().join("with-node");
    fs::create_dir_all(&fake_node_dir)?;
    #[cfg(windows)]
    let fake_node = fake_node_dir.join("node.exe");
    #[cfg(not(windows))]
    let fake_node = fake_node_dir.join("node");
    fs::write(&fake_node, b"fake")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_node, fs::Permissions::from_mode(0o755))?;
    }
    assert!(assert_node_absent_from_path(temp.path(), fake_node_dir.as_os_str()).is_err());
    Ok(())
}

#[test]
fn strips_windows_verbatim_prefixes_cleanly() {
    assert_eq!(
        strip_windows_verbatim(Path::new(r"\\?\E:\repo\webui")),
        Path::new(r"E:\repo\webui")
    );
    assert_eq!(
        strip_windows_verbatim(Path::new(r"\\?\UNC\server\share\webui")),
        Path::new(r"\\server\share\webui")
    );
    assert_eq!(
        strip_windows_verbatim(Path::new("/workspace/webui")),
        Path::new("/workspace/webui")
    );
}

#[test]
fn pr_workflow_folds_npm_package_checks_into_host_builds_and_gates_every_job(
) -> Result<(), Box<dyn std::error::Error>> {
    let workflow: serde_yaml::Value =
        serde_yaml::from_str(include_str!("../../../.github/workflows/pr.yml"))?;
    let jobs = workflow["jobs"]
        .as_mapping()
        .ok_or("pr.yml jobs must be a mapping")?;

    assert!(
        !jobs.contains_key(serde_yaml::Value::String("npm-native".to_string())),
        "redundant npm-native matrix must not exist in pr.yml"
    );

    for host_job in ["build-linux", "build-macos", "build-windows"] {
        let steps = jobs[host_job]["steps"]
            .as_sequence()
            .ok_or("host build job must have steps")?;
        let has_npm_check = steps.iter().any(|step| {
            step["run"]
                .as_str()
                .is_some_and(|cmd| cmd.contains("cargo xtask test-npm-package --prebuilt"))
        });
        assert!(
            has_npm_check,
            "{host_job} must run `cargo xtask test-npm-package --prebuilt`"
        );
    }

    let mut expected_needs: Vec<&str> = jobs
        .keys()
        .filter_map(serde_yaml::Value::as_str)
        .filter(|key| *key != "pr-checks")
        .collect();
    expected_needs.sort_unstable();

    let mut actual_needs: Vec<&str> = jobs["pr-checks"]["needs"]
        .as_sequence()
        .ok_or("pr-checks.needs must be a sequence")?
        .iter()
        .filter_map(serde_yaml::Value::as_str)
        .collect();
    actual_needs.sort_unstable();

    assert_eq!(
        actual_needs, expected_needs,
        "pr-checks.needs must gate every non-gate job in pr.yml"
    );
    Ok(())
}
