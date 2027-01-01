// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! End-to-end consumer `build.rs` + `include!` differential parity harness.
//!
//! Because Cargo does not allow a crate to list itself in `[build-dependencies]`,
//! this integration test stages an isolated Rust 2024 consumer crate under
//! `target/webui-codegen-rust-parity/` that compiles all 26 fixtures via
//! `tests/harness/build_fixtures.rs` and runs all 24 byte-for-byte parity tests
//! in `tests/harness/parity_tests.rs` offline against the workspace lockfile.

use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn workspace_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("could not resolve workspace root from CARGO_MANIFEST_DIR")?;
    Ok(strip_unc_prefix(root.canonicalize()?))
}

fn strip_unc_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(raw) = path.to_str() {
            if let Some(stripped) = raw.strip_prefix(r"\\?\") {
                return PathBuf::from(stripped);
            }
        }
    }
    path
}

fn cargo_target_dir(root: &Path) -> PathBuf {
    match env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if p.is_absolute() {
                p
            } else {
                root.join(p)
            }
        }
        None => root.join("target"),
    }
}

fn toml_path(path: &Path) -> Result<String, Box<dyn Error>> {
    Ok(serde_json::to_string(&path.to_string_lossy())?)
}

fn write_if_changed(path: &Path, content: &str) -> Result<(), Box<dyn Error>> {
    if fs::read_to_string(path)
        .ok()
        .is_some_and(|existing| existing == content)
    {
        return Ok(());
    }
    fs::write(path, content)?;
    Ok(())
}

fn stage_consumer_harness() -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    let root = workspace_root()?;
    let harness_dir = strip_unc_prefix(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/harness")
            .canonicalize()?,
    );
    let target_root = cargo_target_dir(&root);
    let staged_dir = target_root.join("webui-codegen-rust-parity");
    let nested_target = target_root.join("webui-codegen-rust-parity-target");
    fs::create_dir_all(&staged_dir)?;

    let manifest = format!(
        "[workspace]\n\n\
         [package]\n\
         name = \"webui-codegen-rust-parity\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\
         publish = false\n\
         build = {}\n\n\
         [lib]\n\
         name = \"webui_codegen_rust_parity\"\n\
         path = {}\n\n\
         [[test]]\n\
         name = \"parity_tests\"\n\
         path = {}\n\n\
         [[bench]]\n\
         name = \"aot_ssr_bench\"\n\
         path = {}\n\
         harness = false\n\n\
         [features]\n\
         preserve_order = [\"serde_json/preserve_order\"]\n\n\
         [dependencies]\n\
         microsoft-webui-handler = {{ path = {} }}\n\
         microsoft-webui-protocol = {{ path = {} }}\n\
         microsoft-webui-state = {{ path = {} }}\n\
         serde = {{ version = \"1\", features = [\"derive\"] }}\n\
         serde_json = {{ version = \"1\", features = [\"raw_value\"] }}\n\n\
         [build-dependencies]\n\
         microsoft-webui = {{ path = {} }}\n\
         microsoft-webui-codegen-rust = {{ path = {} }}\n\
         serde_json = \"1\"\n\n\
         [dev-dependencies]\n\
         criterion = \"0.8\"\n",
        toml_path(&harness_dir.join("build_fixtures.rs"))?,
        toml_path(&harness_dir.join("lib.rs"))?,
        toml_path(&harness_dir.join("parity_tests.rs"))?,
        toml_path(&harness_dir.join("aot_ssr_bench.rs"))?,
        toml_path(&root.join("crates/webui-handler"))?,
        toml_path(&root.join("crates/webui-protocol"))?,
        toml_path(&root.join("crates/webui-state"))?,
        toml_path(&root.join("crates/webui"))?,
        toml_path(&root.join("crates/webui-codegen-rust"))?,
    );
    write_if_changed(&staged_dir.join("Cargo.toml"), &manifest)?;

    // Seed Cargo.lock from the workspace lockfile so nested Cargo runs 100% offline
    // with exact locked dependency versions.
    let ws_lock = root.join("Cargo.lock");
    let staged_lock = staged_dir.join("Cargo.lock");
    let needs_lock_copy = match (fs::metadata(&ws_lock), fs::metadata(&staged_lock)) {
        (Ok(ws_m), Ok(st_m)) => ws_m
            .modified()
            .ok()
            .zip(st_m.modified().ok())
            .is_some_and(|(w, s)| w > s),
        (Ok(_), Err(_)) => true,
        _ => false,
    };
    if needs_lock_copy {
        fs::copy(&ws_lock, &staged_lock)?;
    }

    Ok((staged_dir, nested_target))
}

fn run_harness_cargo(args: &[&str]) -> Result<String, Box<dyn Error>> {
    let (staged_dir, nested_target) = stage_consumer_harness()?;
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(args)
        .current_dir(&staged_dir)
        .env("CARGO_TARGET_DIR", &nested_target)
        .stdin(Stdio::null());
    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        return Err(format!(
            "AOT consumer harness `cargo {}` failed ({}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            output.status,
            stdout,
            String::from_utf8_lossy(&output.stderr),
        )
        .into());
    }
    Ok(stdout)
}

#[test]
fn differential_parity_consumer_build_rs_suite() -> Result<(), Box<dyn Error>> {
    let mut args = vec!["test", "--test", "parity_tests"];
    if webui_handler::serde_json_preserves_order() {
        args.push("--features");
        args.push("preserve_order");
    }
    args.push("--");
    args.push("--nocapture");
    let stdout = run_harness_cargo(&args)?;
    assert!(
        stdout.contains("test result: ok.") && !stdout.contains("0 passed;"),
        "expected parity_tests to execute all differential parity tests, got:\n{stdout}"
    );
    Ok(())
}

#[test]
#[ignore = "run explicitly with --ignored to execute the release ABBA Criterion benchmark"]
fn bench_todo_100_abba() -> Result<(), Box<dyn Error>> {
    let _ = run_harness_cargo(&["bench", "--bench", "aot_ssr_bench"])?;
    Ok(())
}
