// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::publish::{press_cli_binary, PLATFORMS};
use std::fs;
use std::path::{Path, PathBuf};

struct StagedEntry {
    destination: PathBuf,
    backup: Option<PathBuf>,
}

/// Restores `packages/webui-<host>` and `packages/webui-press-<host>` on drop so
/// workspace resolution in `packages/webui/src/platform.ts` never picks up stale copies.
pub(super) struct StagedPackageGuard {
    entries: Vec<StagedEntry>,
    created_dirs: Vec<PathBuf>,
}

impl StagedPackageGuard {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(4),
            created_dirs: Vec::with_capacity(2),
        }
    }

    pub(super) fn stage_file(
        &mut self,
        source: &Path,
        destination: PathBuf,
        backup_dir: &Path,
        executable: bool,
    ) -> Result<(), String> {
        if !source.is_file() {
            return Err(format!(
                "staged source binary does not exist: {}",
                source.display()
            ));
        }
        if let Some(parent) = destination.parent() {
            self.ensure_dir(parent)?;
        }
        let backup = if destination.is_file() {
            let slot = backup_dir.join(format!("backup-{}", self.entries.len()));
            fs::copy(&destination, &slot).map_err(|error| {
                format!(
                    "failed to back up existing file {}: {error}",
                    destination.display()
                )
            })?;
            Some(slot)
        } else {
            None
        };

        // Register rollback before copying or changing permissions so a partial
        // write or chmod failure still restores the backup or removes the file.
        self.entries.push(StagedEntry {
            destination,
            backup,
        });
        let Some(staged) = self.entries.last() else {
            return Err("staged entry missing after registration".to_string());
        };
        fs::copy(source, &staged.destination).map_err(|error| {
            format!(
                "failed to stage {} -> {}: {error}",
                source.display(),
                staged.destination.display()
            )
        })?;
        set_executable(&staged.destination, executable)?;
        Ok(())
    }

    fn ensure_dir(&mut self, dir: &Path) -> Result<(), String> {
        let mut missing = Vec::new();
        let mut cursor = Some(dir);
        while let Some(current) = cursor {
            if current.exists() {
                break;
            }
            missing.push(current.to_path_buf());
            cursor = current.parent();
        }
        for path in missing.into_iter().rev() {
            fs::create_dir(&path)
                .map_err(|error| format!("failed to create {}: {error}", path.display()))?;
            self.created_dirs.push(path);
        }
        Ok(())
    }
}

impl Drop for StagedPackageGuard {
    fn drop(&mut self) {
        for entry in self.entries.iter().rev() {
            if let Some(backup) = &entry.backup {
                let _ = fs::copy(backup, &entry.destination);
            } else {
                let _ = fs::remove_file(&entry.destination);
            }
        }
        for dir in self.created_dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
}

pub(super) fn validate_platform_manifests(root: &Path, version: &str) -> Result<(), String> {
    let webui_manifest = read_json(&root.join("packages/webui/package.json"))?;
    let press_manifest = read_json(&root.join("packages/webui-press/package.json"))?;

    for platform in PLATFORMS {
        let (expected_os, expected_cpu) = platform
            .platform_suffix
            .split_once('-')
            .ok_or_else(|| format!("invalid platform suffix: {}", platform.platform_suffix))?;

        let webui_pkg_name = format!("@microsoft/{}", platform.npm_package);
        require_optional_dep(
            &webui_manifest,
            "packages/webui/package.json",
            &webui_pkg_name,
        )?;
        check_platform_manifest(
            &root.join("packages").join(platform.npm_package),
            &webui_pkg_name,
            version,
            (expected_os, expected_cpu),
            &[
                &format!("bin/{}", platform.cli_binary),
                "webui.node",
                "webui-build.node",
            ],
        )?;

        let press_pkg_name = format!("@microsoft/{}", platform.press_npm_package);
        require_optional_dep(
            &press_manifest,
            "packages/webui-press/package.json",
            &press_pkg_name,
        )?;
        let press_bin = format!("bin/{}", press_cli_binary(platform));
        let press_dir = root.join("packages").join(platform.press_npm_package);
        check_platform_manifest(
            &press_dir,
            &press_pkg_name,
            version,
            (expected_os, expected_cpu),
            &[&press_bin],
        )?;
        let press_json = read_json(&press_dir.join("package.json"))?;
        if press_json["bin"]["webui-press-native"].as_str() != Some(press_bin.as_str()) {
            return Err(format!(
                "{press_pkg_name}: expected bin.webui-press-native == {press_bin}"
            ));
        }
    }
    Ok(())
}

fn require_optional_dep(
    manifest: &serde_json::Value,
    manifest_label: &str,
    dep_name: &str,
) -> Result<(), String> {
    if manifest["optionalDependencies"].get(dep_name).is_none() {
        return Err(format!(
            "{manifest_label} is missing optionalDependencies.{dep_name}"
        ));
    }
    Ok(())
}

fn check_platform_manifest(
    package_dir: &Path,
    expected_name: &str,
    expected_version: &str,
    os_cpu: (&str, &str),
    expected_files: &[&str],
) -> Result<(), String> {
    let manifest = read_json(&package_dir.join("package.json"))?;
    if manifest["name"].as_str() != Some(expected_name) {
        return Err(format!("{}: unexpected name", package_dir.display()));
    }
    if manifest["version"].as_str() != Some(expected_version) {
        return Err(format!(
            "{expected_name}: version does not match {expected_version}"
        ));
    }
    if manifest["license"].as_str() != Some("MIT") {
        return Err(format!("{expected_name}: license must be MIT"));
    }
    let (expected_os, expected_cpu) = os_cpu;
    if json_string_list(&manifest["os"]).as_deref() != Some([expected_os].as_slice()) {
        return Err(format!("{expected_name}: expected os [{expected_os}]"));
    }
    if json_string_list(&manifest["cpu"]).as_deref() != Some([expected_cpu].as_slice()) {
        return Err(format!("{expected_name}: expected cpu [{expected_cpu}]"));
    }
    if json_string_list(&manifest["files"]).as_deref() != Some(expected_files) {
        return Err(format!(
            "{expected_name}: expected files {expected_files:?}"
        ));
    }
    Ok(())
}

fn json_string_list(value: &serde_json::Value) -> Option<Vec<&str>> {
    value
        .as_array()?
        .iter()
        .map(serde_json::Value::as_str)
        .collect()
}

fn read_json(path: &Path) -> Result<serde_json::Value, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|error| format!("invalid JSON in {}: {error}", path.display()))
}

fn set_executable(path: &Path, executable: bool) -> Result<(), String> {
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path)
            .map_err(|error| format!("failed to stat {}: {error}", path.display()))?
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms)
            .map_err(|error| format!("failed to chmod {}: {error}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, executable);
    Ok(())
}
