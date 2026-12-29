// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! WASM playground build task.
//!
//! Builds the `webui-wasm` crate to WebAssembly via `wasm-pack` and writes
//! handler, parser, and combined bundles into the documentation public assets.

use crate::util::{ensure_cargo_install, ensure_rustup_target};
use std::fs;
use std::path::Path;
use std::process::Command;

pub(crate) const WASM_OUTPUT_DIR: &str = "docs/.webui-press/public/wasm";

/// Files emitted by `wasm-pack` for the handler-only bundle.
pub(crate) const HANDLER_OUTPUT_FILES: &[&str] = &[
    "webui_wasm_handler.js",
    "webui_wasm_handler_bg.wasm",
    "webui_wasm_handler.d.ts",
    "webui_wasm_handler_bg.wasm.d.ts",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WasmVariant {
    label: &'static str,
    out_dir: &'static str,
    out_name: &'static str,
    features: &'static str,
}

const HANDLER_VARIANT: WasmVariant = WasmVariant {
    label: "handler",
    out_dir: "handler",
    out_name: "webui_wasm_handler",
    features: "handler",
};

const WASM_VARIANTS: &[WasmVariant] = &[
    WasmVariant {
        label: "all",
        out_dir: "all",
        out_name: "webui_wasm_all",
        features: "all",
    },
    HANDLER_VARIANT,
    WasmVariant {
        label: "parser",
        out_dir: "parser",
        out_name: "webui_wasm_parser",
        features: "parser",
    },
];

/// Build all webui-wasm packages (`all`, `handler`, `parser`) for docs and release artifacts.
pub fn run() -> Result<(), String> {
    let crate_dir = Path::new("crates/webui-wasm");
    let out_dir = Path::new(WASM_OUTPUT_DIR);

    prepare_wasm_toolchain()?;

    if out_dir.exists() {
        fs::remove_dir_all(out_dir)
            .map_err(|e| format!("Failed to clean {}: {}", out_dir.display(), e))?;
    }

    for variant in WASM_VARIANTS {
        build_variant(crate_dir, out_dir, variant)?;
    }

    // Verify independently selectable handler feature subsets compile for wasm32.
    for subset in [
        "handler-core",
        "handler-lite",
        "handler-streaming",
        "handler-partial",
        "handler-shards",
    ] {
        check_wasm_subset(subset)?;
    }

    Ok(())
}

fn check_wasm_subset(features: &str) -> Result<(), String> {
    let output = Command::new("cargo")
        .args([
            "check",
            "-p",
            "microsoft-webui-wasm",
            "--target",
            "wasm32-unknown-unknown",
            "--no-default-features",
            "--features",
            features,
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| format!("cargo check failed to start for {features}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "wasm32 feature-subset check failed for `{features}`:\n{stderr}"
        ));
    }
    Ok(())
}

/// Build only the `handler` webui-wasm package without disturbing sibling variants.
pub fn run_handler() -> Result<(), String> {
    let crate_dir = Path::new("crates/webui-wasm");
    let out_dir = Path::new(WASM_OUTPUT_DIR);
    let handler_out_dir = out_dir.join(HANDLER_VARIANT.out_dir);

    prepare_wasm_toolchain()?;

    if handler_out_dir.exists() {
        fs::remove_dir_all(&handler_out_dir)
            .map_err(|e| format!("Failed to clean {}: {}", handler_out_dir.display(), e))?;
    }

    build_variant(crate_dir, out_dir, &HANDLER_VARIANT)
}

fn prepare_wasm_toolchain() -> Result<(), String> {
    ensure_cargo_install("wasm-pack", "wasm-pack")?;
    ensure_rustup_target("wasm32-unknown-unknown")
}

fn build_variant(crate_dir: &Path, out_root: &Path, variant: &WasmVariant) -> Result<(), String> {
    let variant_out_dir = out_root.join(variant.out_dir);
    let out_dir_arg = format!("../../{}", variant_out_dir.display());

    let mut cmd = Command::new("wasm-pack");
    cmd.args([
        "build",
        &crate_dir.display().to_string(),
        "--profile",
        "wasm-release",
        "--no-opt",
        "--target",
        "web",
        "--out-dir",
        &out_dir_arg,
        "--out-name",
        variant.out_name,
        "--no-default-features",
        "--features",
        variant.features,
    ]);

    // Suppress wasm-pack's verbose output — show only on failure
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    let output = cmd
        .output()
        .map_err(|e| format!("wasm-pack failed to start: {}", e))?;
    if !output.status.success() {
        let mut msg = String::new();
        if let Ok(s) = String::from_utf8(output.stdout) {
            msg.push_str(&s);
        }
        if let Ok(s) = String::from_utf8(output.stderr) {
            msg.push_str(&s);
        }
        return Err(format!("wasm-pack failed for {}:\n{msg}", variant.label));
    }

    // 5. Remove wasm-pack generated .gitignore
    let gitignore = variant_out_dir.join(".gitignore");
    if gitignore.exists() {
        let _ = fs::remove_file(&gitignore);
    }

    // 6. Verify and report
    let size_kb = verify_variant_output(&variant_out_dir, variant.out_name)?;
    eprintln!(
        "  {} [{}] Output: {}",
        console::style("✔").green(),
        console::style(variant.label).bold(),
        console::style(variant_out_dir.display()).bold()
    );
    eprintln!(
        "  {} [{}] Size:   {}",
        console::style("✔").green(),
        console::style(variant.label).bold(),
        console::style(format!("{} KB", size_kb)).bold()
    );

    Ok(())
}

fn verify_variant_output(variant_out_dir: &Path, out_name: &str) -> Result<u64, String> {
    let wasm_path = variant_out_dir.join(format!("{out_name}_bg.wasm"));
    let meta = fs::metadata(&wasm_path)
        .map_err(|e| format!("missing expected WASM output {}: {e}", wasm_path.display()))?;
    let js_path = variant_out_dir.join(format!("{out_name}.js"));
    let js_content = fs::read_to_string(&js_path).map_err(|e| {
        format!(
            "missing expected WASM JS wrapper {}: {e}",
            js_path.display()
        )
    })?;
    if js_content.contains("from 'env'") {
        return Err(format!(
            "unexpected ambient `from 'env'` import in {}; check wasm32 dependencies for host-only imports",
            js_path.display()
        ));
    }
    Ok(meta.len() / 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_build_includes_handler_variant() {
        assert_eq!(WASM_VARIANTS.len(), 3);
        assert!(WASM_VARIANTS.contains(&HANDLER_VARIANT));
        assert_eq!(HANDLER_VARIANT.label, "handler");
        assert_eq!(HANDLER_VARIANT.features, "handler");
        assert_eq!(HANDLER_VARIANT.out_name, "webui_wasm_handler");
    }

    #[test]
    fn handler_output_files_match_variant_name() {
        for file in HANDLER_OUTPUT_FILES {
            assert!(
                file.starts_with(HANDLER_VARIANT.out_name),
                "unexpected handler output file: {file}"
            );
        }
    }

    #[test]
    fn verify_variant_output_accepts_valid_bundle() {
        let dir = tempfile::tempdir().ok();
        assert!(dir.is_some());
        if let Some(dir) = dir {
            assert!(fs::write(dir.path().join("webui_wasm_all_bg.wasm"), vec![0u8; 2048]).is_ok());
            assert!(fs::write(
                dir.path().join("webui_wasm_all.js"),
                "export function init() {}\n"
            )
            .is_ok());
            assert_eq!(verify_variant_output(dir.path(), "webui_wasm_all"), Ok(2));
        }
    }

    #[test]
    fn verify_variant_output_rejects_missing_js_or_env_import() {
        let dir = tempfile::tempdir().ok();
        assert!(dir.is_some());
        if let Some(dir) = dir {
            assert!(fs::write(dir.path().join("webui_wasm_all_bg.wasm"), b"wasm").is_ok());
            let missing_js = verify_variant_output(dir.path(), "webui_wasm_all");
            assert!(missing_js.is_err());

            assert!(fs::write(
                dir.path().join("webui_wasm_all.js"),
                "import * as env from 'env';\n"
            )
            .is_ok());
            let env_import = verify_variant_output(dir.path(), "webui_wasm_all");
            assert!(env_import.is_err());
        }
    }
}
