// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs;
use std::path::Path;

use crate::util::{run_command_quiet, workspace_root};

#[path = "../../crates/webui-cli/resources/build_support.rs"]
mod resources;

pub(crate) fn stage(root: &Path) -> Result<(), String> {
    let cli = root.join("crates/webui-cli");
    let assets = cli.join("assets");
    if assets.exists() {
        fs::remove_dir_all(&assets).map_err(|error| error.to_string())?;
    }
    resources::stage_for_build(
        &cli,
        &assets,
        &crate::version::workspace_package_version(root)?,
    )
    .map_err(|error| format!("cannot stage native CLI resources: {error}"))?;
    Ok(())
}

pub(crate) fn package_check() -> Result<(), String> {
    let root = workspace_root()?;
    stage(&root)?;
    run_command_quiet(
        "cargo",
        &[
            "package",
            "-p",
            "microsoft-webui*",
            "--no-verify",
            "--locked",
            "--allow-dirty",
        ],
        None,
    )
    .map_err(|error| format!("cargo package failed: {error}"))
}
