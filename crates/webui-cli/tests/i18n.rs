// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

type TestResult = Result<(), Box<dyn Error>>;

fn compile(root: &Path, locale: &str) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_webui"))
        .current_dir(root)
        .args([
            "--format=json",
            "i18n",
            "--locale",
            locale,
            "--manifest",
            "manifest.json",
            "--catalog",
            "catalog.json",
            "--out",
            "out",
        ])
        .output()
}

fn assert_data_error(output: Output, code: &str) -> TestResult {
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(error["code"], code, "{error}");
    assert!(
        error["help"].as_str().is_some_and(|s| !s.is_empty()),
        "{error}"
    );
    Ok(())
}

#[test]
fn malformed_locale_fails_before_reading_catalog_or_manifest() -> TestResult {
    let dir = tempfile::tempdir()?;
    for locale in ["en_US", "en-US-extra", "en-Latn-1234"] {
        assert_data_error(compile(dir.path(), locale)?, "i18n-invalid-locale")?;
    }
    Ok(())
}

#[test]
fn incompatible_manifests_have_stable_json_diagnostics() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(root.join("catalog.json"), r#"{"hello":"Hello"}"#)?;
    let id = format!("sha256:{}", "a".repeat(64));
    let mut manifest = serde_json::json!({
        "server": {"id": id, "messages": [{"key":"hello", "slot":1, "args":[]}]},
        "client": {}
    });
    fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    assert_data_error(compile(root, "es-419")?, "i18n-invalid-manifest")?;
    manifest["server"]["messages"][0]["slot"] = 0.into();
    manifest["client"][format!("sha256:{}", "b".repeat(64))] = manifest["server"].clone();
    fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    assert_data_error(compile(root, "zh-Hant-TW")?, "i18n-invalid-manifest")?;
    assert!(!root.join("out").exists());
    Ok(())
}
