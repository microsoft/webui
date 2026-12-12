// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::cargo_artifacts::{self, Kind};
use crate::util::build_command;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) struct BuiltNativeTestArtifacts {
    pub(crate) cli: PathBuf,
    pub(crate) library: PathBuf,
}

pub(crate) fn build_native_test_artifacts(suite: &str) -> Result<BuiltNativeTestArtifacts, String> {
    let output = build_command(
        "cargo",
        &[
            "build",
            "--locked",
            "-p",
            "microsoft-webui-cli",
            "-p",
            "microsoft-webui-ffi",
            "--message-format=json-render-diagnostics",
        ],
    )
    .output()
    .map_err(|error| format!("cannot build {suite} test native artifacts: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{suite} native artifact build failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let cli = cargo_artifacts::find(&output.stdout, "webui", Kind::Executable)?;
    let library = cargo_artifacts::find(&output.stdout, "webui_ffi", Kind::Cdylib)?;
    Ok(BuiltNativeTestArtifacts { cli, library })
}

pub(crate) fn stage_and_verify_standalone_sdk(
    workspace: &Path,
    staging: &Path,
    sdk_dir: &Path,
    cli: &Path,
    library_dir: &Path,
) -> Result<(), String> {
    let header = staging.join("crates/webui-ffi/include");
    fs::create_dir_all(&header).map_err(|error| error.to_string())?;
    for (source, destination) in [
        (workspace.join("Cargo.toml"), staging.join("Cargo.toml")),
        (workspace.join("LICENSE"), staging.join("LICENSE")),
        (
            workspace.join("crates/webui-ffi/include/webui_ffi.h"),
            header.join("webui_ffi.h"),
        ),
    ] {
        fs::copy(source, destination).map_err(|error| error.to_string())?;
    }
    let archive = crate::publish::stage_sdk_archive(
        staging,
        &crate::publish::detect_host_triple(),
        library_dir,
    )?;
    fs::create_dir_all(sdk_dir).map_err(|error| error.to_string())?;
    checked(
        Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(sdk_dir),
        "extract standalone SDK",
    )?;
    checked(
        Command::new(cli)
            .args(["--format", "json", "sdk", "check"])
            .env("WEBUI_SDK_DIR", sdk_dir)
            .env("PATH", ""),
        "validate genuine standalone SDK without Node or npm",
    )
}

pub(crate) fn checked(command: &mut Command, label: &str) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("cannot run {label}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}
