// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};
use webui_protocol::projection_manifest::sha256_bytes;

use super::{compile_projection, INPUT_LIMIT, MODULE_LIMIT};

const FRAMEWORK: &str = "@microsoft/webui-framework";
const COUNTER_SOURCE: &str =
    "import { WebUIElement, observable } from '@microsoft/webui-framework';
export class Counter extends WebUIElement { @observable count = 0; }
Counter.define('app-counter');";
const BUNDLE_SOURCE: &str = "export const bundle = true;";

fn fixture() -> Result<(tempfile::TempDir, Value), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("dist"))?;
    fs::write(root.join("counter.ts"), COUNTER_SOURCE)?;
    fs::write(root.join("dist/index.js"), BUNDLE_SOURCE)?;
    let input = json!({
        "schema": "webui.projection-input/v1",
        "project": root,
        "manifestPath": "dist/proof.json",
        "adapter": { "name": "fixture", "bundler": "fixture@1.0.0" },
        "entries": ["counter.ts"],
        "modules": [{
            "id": "counter.ts",
            "hash": sha256_bytes(COUNTER_SOURCE.as_bytes()),
            "imports": [{
                "specifier": FRAMEWORK,
                "external": true,
                "packageName": FRAMEWORK
            }]
        }],
        "outputs": [{
            "path": "dist/index.js",
            "hash": sha256_bytes(BUNDLE_SOURCE.as_bytes()),
            "modules": ["counter.ts"]
        }]
    });
    Ok((temp, input))
}

fn assert_err_code(input: &Value, expected: &str) {
    let Err(error) = compile_projection(&input.to_string()) else {
        panic!("expected {expected} failure for {input}");
    };
    let message = error.to_string();
    assert!(
        message.contains(expected),
        "expected {expected} in {message:?}"
    );
}

#[test]
fn rejects_unsupported_schema_empty_sets_and_duplicates() -> Result<(), Box<dyn std::error::Error>>
{
    let (_temp, base) = fixture()?;

    let mut bad_schema = base.clone();
    bad_schema["schema"] = json!("webui.projection-input/v2");
    assert_err_code(&bad_schema, "PROJ-E001");

    for field in ["entries", "modules", "outputs"] {
        let mut empty = base.clone();
        empty[field] = json!([]);
        assert_err_code(&empty, "PROJ-E001");
    }

    let mut duplicate_entry = base.clone();
    duplicate_entry["entries"] = json!(["counter.ts", "counter.ts"]);
    assert_err_code(&duplicate_entry, "PROJ-E001");

    let mut duplicate_module = base.clone();
    let module = duplicate_module["modules"][0].clone();
    duplicate_module["modules"] = json!([module.clone(), module]);
    assert_err_code(&duplicate_module, "PROJ-E001");

    let mut duplicate_output = base.clone();
    let output = duplicate_output["outputs"][0].clone();
    duplicate_output["outputs"] = json!([output.clone(), output]);
    assert_err_code(&duplicate_output, "PROJ-E001");

    let mut unknown_member = base;
    unknown_member["outputs"][0]["modules"] = json!(["missing.ts"]);
    assert_err_code(&unknown_member, "PROJ-E001");
    Ok(())
}

#[test]
fn rejects_artifact_collisions_and_non_canonical_paths() -> Result<(), Box<dyn std::error::Error>> {
    let (temp, base) = fixture()?;

    let mut manifest_collides_module = base.clone();
    manifest_collides_module["manifestPath"] = json!("counter.ts");
    assert_err_code(&manifest_collides_module, "PROJ-E001");

    let mut manifest_collides_output = base.clone();
    manifest_collides_output["manifestPath"] = json!("dist/index.js");
    assert_err_code(&manifest_collides_output, "PROJ-E001");

    let mut output_collides_module = base.clone();
    output_collides_module["outputs"][0]["path"] = json!("counter.ts");
    assert_err_code(&output_collides_module, "PROJ-E001");

    for bad_path in ["../escape.json", "dist/../proof.json", "C:/proof.json", ""] {
        let mut bad_manifest = base.clone();
        bad_manifest["manifestPath"] = json!(bad_path);
        assert_err_code(&bad_manifest, "PROJ-E001");
    }

    let mut missing_parent = base.clone();
    missing_parent["manifestPath"] = json!("missing-dir/proof.json");
    assert_err_code(&missing_parent, "PROJ-M001");

    let mut missing_project = base.clone();
    missing_project["project"] = json!(temp.path().join("does-not-exist"));
    assert_err_code(&missing_project, "PROJ-M001");

    let mut missing_output = base.clone();
    missing_output["outputs"][0]["path"] = json!("dist/missing.js");
    assert_err_code(&missing_output, "PROJ-M001");

    let mut dir_manifest = base;
    fs::create_dir(temp.path().join("dist/proof-dir"))?;
    dir_manifest["manifestPath"] = json!("dist/proof-dir");
    assert_err_code(&dir_manifest, "PROJ-E001");
    Ok(())
}

#[test]
fn rejects_virtual_physical_and_hash_violations() -> Result<(), Box<dyn std::error::Error>> {
    let (_temp, base) = fixture()?;

    let mut physical_with_source = base.clone();
    physical_with_source["modules"][0]["source"] = json!("export {};");
    assert_err_code(&physical_with_source, "PROJ-E001");

    let mut physical_without_hash = base.clone();
    physical_without_hash["modules"][0]
        .as_object_mut()
        .ok_or("module object")?
        .remove("hash");
    assert_err_code(&physical_without_hash, "PROJ-E001");

    let mut bad_hash_format = base.clone();
    bad_hash_format["modules"][0]["hash"] = json!("sha256:NOTHEX");
    assert_err_code(&bad_hash_format, "PROJ-E001");

    let mut virtual_with_hash = base.clone();
    virtual_with_hash["modules"] = json!([
        base["modules"][0].clone(),
        { "id": "\0virtual-entry", "hash": sha256_bytes(b"x") }
    ]);
    assert_err_code(&virtual_with_hash, "PROJ-E001");

    let mut empty_virtual = base.clone();
    empty_virtual["modules"] = json!([
        base["modules"][0].clone(),
        { "id": "\0", "source": "export {};" }
    ]);
    assert_err_code(&empty_virtual, "PROJ-E001");

    let mut valid_virtual = base.clone();
    valid_virtual["entries"] = json!(["\0entry"]);
    valid_virtual["modules"] = json!([
        {
            "id": "\0entry",
            "source": "import './counter.js';",
            "imports": [{ "specifier": "./counter.js", "resolved": "counter.ts" }]
        },
        base["modules"][0].clone()
    ]);
    valid_virtual["outputs"][0]["modules"] = json!(["\0entry", "counter.ts"]);
    let proof = compile_projection(&valid_virtual.to_string())?;
    assert!(proof.manifest.components.contains_key("app-counter"));

    let mut stale_input = base.clone();
    stale_input["modules"][0]["hash"] = json!(sha256_bytes(b"different"));
    assert_err_code(&stale_input, "PROJ-M003");

    let mut stale_output = base;
    stale_output["outputs"][0]["hash"] = json!(sha256_bytes(b"different"));
    assert_err_code(&stale_output, "PROJ-M004");
    Ok(())
}

#[test]
fn scopes_registration_discovery_and_diagnostics_to_retained_modules(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("dist"))?;
    let card = "import { WebUIElement, observable } from '@microsoft/webui-framework';
export class Card extends WebUIElement { @observable count = 0; }";
    let register = "import { Card } from './card.js'; Card.define('app-card');";
    let dead_dup = "import { Card } from './card.js';
Card.define('app-card');
const dynamicTag = 'dyn-' + Math.random();
Card.define(dynamicTag);";
    let entry = "import './card.js'; import './register.js'; import './dead-dup.js';";
    for (file, text) in [
        ("card.ts", card),
        ("register.ts", register),
        ("dead-dup.ts", dead_dup),
        ("entry.ts", entry),
        ("dist/index.js", BUNDLE_SOURCE),
    ] {
        fs::write(root.join(file), text)?;
    }
    let build_input = |retained: &[&str]| {
        json!({
            "schema": "webui.projection-input/v1",
            "project": root,
            "manifestPath": "dist/proof.json",
            "adapter": { "name": "fixture", "bundler": "fixture@1.0.0" },
            "entries": ["entry.ts"],
            "modules": [
                {
                    "id": "entry.ts",
                    "hash": sha256_bytes(entry.as_bytes()),
                    "imports": [
                        { "specifier": "./card.js", "resolved": "card.ts" },
                        { "specifier": "./register.js", "resolved": "register.ts" },
                        { "specifier": "./dead-dup.js", "resolved": "dead-dup.ts" }
                    ]
                },
                {
                    "id": "card.ts",
                    "hash": sha256_bytes(card.as_bytes()),
                    "imports": [{
                        "specifier": FRAMEWORK,
                        "external": true,
                        "packageName": FRAMEWORK
                    }]
                },
                {
                    "id": "register.ts",
                    "hash": sha256_bytes(register.as_bytes()),
                    "imports": [{ "specifier": "./card.js", "resolved": "card.ts" }]
                },
                {
                    "id": "dead-dup.ts",
                    "hash": sha256_bytes(dead_dup.as_bytes()),
                    "imports": [{ "specifier": "./card.js", "resolved": "card.ts" }]
                }
            ],
            "outputs": [{
                "path": "dist/index.js",
                "hash": sha256_bytes(BUNDLE_SOURCE.as_bytes()),
                "modules": retained
            }]
        })
    };

    // Retaining only the class definition while dropping its registration module
    // must not claim false component coverage.
    let dropped_registration =
        compile_projection(&build_input(&["entry.ts", "card.ts"]).to_string())?;
    assert!(
        !dropped_registration
            .manifest
            .components
            .contains_key("app-card"),
        "dropped registration module must not produce coverage"
    );

    // Retaining the valid registration while dropping a module containing duplicate
    // and dynamic-tag registrations must succeed and prove the component.
    let valid_registration =
        compile_projection(&build_input(&["entry.ts", "card.ts", "register.ts"]).to_string())?;
    let surface = valid_registration
        .manifest
        .components
        .get("app-card")
        .ok_or("expected app-card component")?;
    assert_eq!(surface.module, "card.ts");
    assert_eq!(surface.outputs, ["dist/index.js"]);
    assert_eq!(surface.hydration_keys, ["count"]);
    Ok(())
}

#[test]
fn rejects_oversized_json_and_virtual_sources() -> Result<(), Box<dyn std::error::Error>> {
    let oversized_json = " ".repeat(INPUT_LIMIT + 1);
    let Err(error) = compile_projection(&oversized_json) else {
        panic!("expected PROJ-E001 for oversized input JSON");
    };
    assert!(error.to_string().contains("PROJ-E001"), "{error}");

    let (_temp, mut base) = fixture()?;
    base["modules"] = json!([
        base["modules"][0].clone(),
        { "id": "\0huge", "source": "a".repeat(MODULE_LIMIT + 1) }
    ]);
    assert_err_code(&base, "PROJ-E001");
    Ok(())
}

#[test]
fn rejects_redirected_symlink_paths() -> Result<(), Box<dyn std::error::Error>> {
    let (temp, mut base) = fixture()?;
    let outside = tempfile::tempdir()?;
    let link_dir = temp.path().join("linked");
    if symlink_dir(outside.path(), &link_dir).is_err() {
        return Ok(());
    }
    base["manifestPath"] = json!("linked/proof.json");
    assert_err_code(&base, "PROJ-E001");
    Ok(())
}

fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)
    }
}
