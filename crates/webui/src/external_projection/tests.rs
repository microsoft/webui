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
    if link_dir_or_junction(outside.path(), &link_dir).is_err() {
        return Ok(());
    }
    base["manifestPath"] = json!("linked/proof.json");
    assert_err_code(&base, "PROJ-E001");
    Ok(())
}

#[test]
fn accepts_symlinked_node_modules_root_and_pnpm_virtual_store(
) -> Result<(), Box<dyn std::error::Error>> {
    let workspace = tempfile::tempdir()?;
    let project = workspace.path().join("worktree");
    let shared_nm = workspace.path().join("shared").join("node_modules");
    fs::create_dir_all(project.join("dist"))?;
    fs::create_dir_all(shared_nm.join("plain-pkg"))?;
    fs::create_dir_all(shared_nm.join(".pnpm/@acme+card@1.0.0/node_modules/@acme/card/dist"))?;
    fs::create_dir_all(shared_nm.join("@acme"))?;

    let plain_src = "export const version = 1;";
    let card_src = "import { WebUIElement, observable } from '@microsoft/webui-framework';
export class Card extends WebUIElement { @observable title = ''; }
Card.define('acme-card');";
    let entry_src = "import 'plain-pkg'; import '@acme/card';";

    fs::write(shared_nm.join("plain-pkg/index.js"), plain_src)?;
    fs::write(
        shared_nm.join(".pnpm/@acme+card@1.0.0/node_modules/@acme/card/dist/card.js"),
        card_src,
    )?;
    fs::write(project.join("entry.ts"), entry_src)?;
    fs::write(project.join("dist/index.js"), BUNDLE_SOURCE)?;

    link_dir_or_junction(&shared_nm, &project.join("node_modules"))?;
    link_dir_or_junction(
        &shared_nm.join(".pnpm/@acme+card@1.0.0/node_modules/@acme/card"),
        &shared_nm.join("@acme/card"),
    )?;

    let input = json!({
        "schema": "webui.projection-input/v1",
        "project": project,
        "manifestPath": "dist/proof.json",
        "adapter": { "name": "fixture", "bundler": "fixture@1.0.0" },
        "entries": ["entry.ts"],
        "modules": [
            {
                "id": "entry.ts",
                "hash": sha256_bytes(entry_src.as_bytes()),
                "imports": [
                    { "specifier": "plain-pkg", "resolved": "node_modules/plain-pkg/index.js" },
                    { "specifier": "@acme/card", "resolved": "node_modules/@acme/card/dist/card.js" }
                ]
            },
            {
                "id": "node_modules/plain-pkg/index.js",
                "hash": sha256_bytes(plain_src.as_bytes()),
                "packageName": "plain-pkg"
            },
            {
                "id": "node_modules/@acme/card/dist/card.js",
                "hash": sha256_bytes(card_src.as_bytes()),
                "packageName": "@acme/card",
                "imports": [{
                    "specifier": FRAMEWORK,
                    "external": true,
                    "packageName": FRAMEWORK
                }]
            }
        ],
        "outputs": [{
            "path": "dist/index.js",
            "hash": sha256_bytes(BUNDLE_SOURCE.as_bytes()),
            "modules": [
                "entry.ts",
                "node_modules/plain-pkg/index.js",
                "node_modules/@acme/card/dist/card.js"
            ]
        }]
    });

    let proof = compile_projection(&input.to_string())?;
    let surface = proof
        .manifest
        .components
        .get("acme-card")
        .ok_or("expected acme-card component from symlinked node_modules")?;
    assert_eq!(surface.module, "node_modules/@acme/card/dist/card.js");
    assert_eq!(surface.hydration_keys, ["title"]);

    // Round-trip the produced manifest through the build consumer (inline + disk + revalidation).
    let manifest_json = serde_json::to_string(&proof.manifest)?;
    let inline_loaded =
        crate::projection::load_and_merge_preloaded(&[crate::ProjectionManifestSource::Inline {
            manifest_path: proof.manifest_path.clone(),
            json: manifest_json.clone(),
        }])?
        .ok_or("expected inline loaded projection")?;
    inline_loaded.revalidate_artifacts()?;
    assert!(inline_loaded.snapshot.components.contains_key("acme-card"));

    fs::write(&proof.manifest_path, &manifest_json)?;
    let disk_loaded =
        crate::projection::load_and_merge_preloaded(&[crate::ProjectionManifestSource::Path(
            proof.manifest_path.clone(),
        )])?
        .ok_or("expected disk loaded projection")?;
    disk_loaded.revalidate_artifacts()?;
    assert_eq!(
        disk_loaded.snapshot.components["acme-card"].hydration_keys,
        ["title"]
    );
    fs::remove_file(&proof.manifest_path)?;

    // Consumer must still reject symlinked node_modules outputs escaping the project root.
    fs::write(shared_nm.join("out.js"), BUNDLE_SOURCE)?;
    let mut bad_output_manifest = proof.manifest.clone();
    bad_output_manifest.outputs.insert(
        "node_modules/out.js".into(),
        sha256_bytes(BUNDLE_SOURCE.as_bytes()),
    );
    bad_output_manifest.build_id = bad_output_manifest.compute_build_id();
    let bad_output_err =
        crate::projection::load_and_merge_preloaded(&[crate::ProjectionManifestSource::Inline {
            manifest_path: proof.manifest_path.clone(),
            json: serde_json::to_string(&bad_output_manifest)?,
        }])
        .expect_err("consumer must reject out-of-project symlinked node_modules output");
    assert!(
        bad_output_err.to_string().contains("PROJ-S003"),
        "expected PROJ-S003, got {bad_output_err}"
    );

    // Producer must also reject symlinked outputs and manifests.
    let mut symlinked_output = input.clone();
    symlinked_output["outputs"][0]["path"] = json!("node_modules/out.js");
    assert_err_code(&symlinked_output, "PROJ-E001");

    let mut symlinked_manifest = input;
    symlinked_manifest["manifestPath"] = json!("node_modules/proof.json");
    assert_err_code(&symlinked_manifest, "PROJ-E001");
    Ok(())
}

#[test]
fn accepts_workspace_and_ancestor_node_modules_package_symlinks(
) -> Result<(), Box<dyn std::error::Error>> {
    let monorepo = tempfile::tempdir()?;
    let root = monorepo.path();
    let app = root.join("apps/web");
    let local_pkg = app.join("packages/shared-ui");
    let ancestor_pkg = root.join("node_modules/.pnpm/dep@1.0.0/node_modules/dep");
    fs::create_dir_all(app.join("dist"))?;
    fs::create_dir_all(app.join("node_modules/@acme"))?;
    fs::create_dir_all(&local_pkg)?;
    fs::create_dir_all(&ancestor_pkg)?;

    let local_src = "import { WebUIElement, observable } from '@microsoft/webui-framework';
export class Badge extends WebUIElement { @observable label = ''; }
Badge.define('acme-badge');";
    let dep_src = "export const helper = () => 42;";
    let entry_src = "import '@acme/shared-ui'; import 'dep';";

    fs::write(local_pkg.join("index.js"), local_src)?;
    fs::write(ancestor_pkg.join("index.js"), dep_src)?;
    fs::write(app.join("entry.ts"), entry_src)?;
    fs::write(app.join("dist/index.js"), BUNDLE_SOURCE)?;

    let nested_pkg_dir = app.join("packages/sub-app/node_modules");
    fs::create_dir_all(&nested_pkg_dir)?;
    let nested_target = app.join("packages/nested-lib");
    fs::create_dir_all(&nested_target)?;
    let nested_src = "export const nested = true;";
    fs::write(nested_target.join("index.js"), nested_src)?;

    link_dir_or_junction(&local_pkg, &app.join("node_modules/@acme/shared-ui"))?;
    link_dir_or_junction(&ancestor_pkg, &app.join("node_modules/dep"))?;
    link_dir_or_junction(&nested_target, &nested_pkg_dir.join("nested-lib"))?;

    let input = json!({
        "schema": "webui.projection-input/v1",
        "project": app,
        "manifestPath": "dist/proof.json",
        "adapter": { "name": "fixture", "bundler": "fixture@1.0.0" },
        "entries": ["entry.ts"],
        "modules": [
            {
                "id": "entry.ts",
                "hash": sha256_bytes(entry_src.as_bytes()),
                "imports": [
                    { "specifier": "@acme/shared-ui", "resolved": "node_modules/@acme/shared-ui/index.js" },
                    { "specifier": "dep", "resolved": "node_modules/dep/index.js" },
                    { "specifier": "nested-lib", "resolved": "packages/sub-app/node_modules/nested-lib/index.js" }
                ]
            },
            {
                "id": "node_modules/@acme/shared-ui/index.js",
                "hash": sha256_bytes(local_src.as_bytes()),
                "packageName": "@acme/shared-ui",
                "imports": [{
                    "specifier": FRAMEWORK,
                    "external": true,
                    "packageName": FRAMEWORK
                }]
            },
            {
                "id": "node_modules/dep/index.js",
                "hash": sha256_bytes(dep_src.as_bytes()),
                "packageName": "dep"
            },
            {
                "id": "packages/sub-app/node_modules/nested-lib/index.js",
                "hash": sha256_bytes(nested_src.as_bytes()),
                "packageName": "nested-lib"
            }
        ],
        "outputs": [{
            "path": "dist/index.js",
            "hash": sha256_bytes(BUNDLE_SOURCE.as_bytes()),
            "modules": [
                "entry.ts",
                "node_modules/@acme/shared-ui/index.js",
                "node_modules/dep/index.js",
                "packages/sub-app/node_modules/nested-lib/index.js"
            ]
        }]
    });

    let proof = compile_projection(&input.to_string())?;
    assert!(proof.manifest.components.contains_key("acme-badge"));

    // Round-trip workspace + ancestor + nested node_modules symlinks through the build consumer.
    let manifest_json = serde_json::to_string(&proof.manifest)?;
    fs::write(&proof.manifest_path, &manifest_json)?;
    let loaded =
        crate::projection::load_and_merge_preloaded(&[crate::ProjectionManifestSource::Path(
            proof.manifest_path.clone(),
        )])?
        .ok_or("expected loaded projection")?;
    loaded.revalidate_artifacts()?;
    assert!(loaded.snapshot.components.contains_key("acme-badge"));
    fs::remove_file(&proof.manifest_path)?;

    // Aliasing the same canonical file via both its real path and workspace symlink must fail.
    let mut aliased = input;
    aliased["modules"]
        .as_array_mut()
        .ok_or("modules array")?
        .push(json!({
            "id": "packages/shared-ui/index.js",
            "hash": sha256_bytes(local_src.as_bytes()),
            "imports": [{
                "specifier": FRAMEWORK,
                "external": true,
                "packageName": FRAMEWORK
            }]
        }));
    assert_err_code(&aliased, "PROJ-E001");
    Ok(())
}

#[test]
fn rejects_adversarial_symlink_escapes_around_node_modules(
) -> Result<(), Box<dyn std::error::Error>> {
    let (temp, base) = fixture()?;
    let project = temp.path();
    let outside = tempfile::tempdir()?;
    let secret = "export const secret = true;";
    fs::write(outside.path().join("secret.js"), secret)?;
    fs::create_dir_all(outside.path().join("node_modules/pkg"))?;
    fs::write(outside.path().join("node_modules/pkg/index.js"), secret)?;

    fs::create_dir_all(project.join("node_modules"))?;
    link_dir_or_junction(outside.path(), &project.join("node_modules/escape-pkg"))?;
    link_dir_or_junction(outside.path(), &project.join("linked"))?;
    link_dir_or_junction(project, &project.join("node_modules/self-loop"))?;

    // 1. Package symlink inside node_modules pointing outside workspace/node_modules boundary.
    let mut outside_pkg = base.clone();
    outside_pkg["modules"] = json!([
        base["modules"][0].clone(),
        {
            "id": "node_modules/escape-pkg/secret.js",
            "hash": sha256_bytes(secret.as_bytes())
        }
    ]);
    assert_err_code(&outside_pkg, "PROJ-E001");

    // 2. Non-node_modules symlink pointing outside project.
    let mut non_nm_link = base.clone();
    non_nm_link["modules"] = json!([
        base["modules"][0].clone(),
        {
            "id": "linked/secret.js",
            "hash": sha256_bytes(secret.as_bytes())
        }
    ]);
    assert_err_code(&non_nm_link, "PROJ-E001");

    // 3. Symlink BEFORE a nested `node_modules` directory.
    let mut pre_nm_link = base.clone();
    pre_nm_link["modules"] = json!([
        base["modules"][0].clone(),
        {
            "id": "linked/node_modules/pkg/index.js",
            "hash": sha256_bytes(secret.as_bytes())
        }
    ]);
    assert_err_code(&pre_nm_link, "PROJ-E001");

    // 4. Degenerate self-loop symlink `node_modules/self-loop -> project`.
    let mut self_loop = base.clone();
    self_loop["modules"] = json!([
        {
            "id": "node_modules/self-loop/counter.ts",
            "hash": sha256_bytes(COUNTER_SOURCE.as_bytes()),
            "imports": [{
                "specifier": FRAMEWORK,
                "external": true,
                "packageName": FRAMEWORK
            }]
        }
    ]);
    self_loop["entries"] = json!(["node_modules/self-loop/counter.ts"]);
    self_loop["outputs"][0]["modules"] = json!(["node_modules/self-loop/counter.ts"]);
    assert_err_code(&self_loop, "PROJ-E001");

    // 5. Explicit `..` traversal under `node_modules/`.
    let mut traversal = base.clone();
    traversal["modules"] = json!([
        base["modules"][0].clone(),
        {
            "id": "node_modules/../counter.ts",
            "hash": sha256_bytes(COUNTER_SOURCE.as_bytes())
        }
    ]);
    assert_err_code(&traversal, "PROJ-E001");

    // 6. File-level symlink escape inside a valid pnpm package directory.
    let pnpm_pkg = project.join("node_modules/.pnpm/good@1.0.0/node_modules/good");
    fs::create_dir_all(&pnpm_pkg)?;
    link_dir_or_junction(&pnpm_pkg, &project.join("node_modules/good"))?;
    link_dir_or_junction(outside.path(), &pnpm_pkg.join("sub"))?;
    let mut inner_escape = base.clone();
    inner_escape["modules"] = json!([
        inner_escape["modules"][0].clone(),
        {
            "id": "node_modules/good/sub/secret.js",
            "hash": sha256_bytes(secret.as_bytes())
        }
    ]);
    assert_err_code(&inner_escape, "PROJ-E001");

    // 7. Consumer rejects escaped node_modules package targets with PROJ-S003.
    let valid_proof = compile_projection(&base.to_string())?;
    for escaped_key in [
        "node_modules/escape-pkg/secret.js",
        "node_modules/good/sub/secret.js",
        "linked/secret.js",
    ] {
        let mut tampered = valid_proof.manifest.clone();
        tampered
            .inputs
            .insert(escaped_key.into(), sha256_bytes(secret.as_bytes()));
        tampered.build_id = tampered.compute_build_id();
        let err = crate::projection::load_and_merge_preloaded(&[
            crate::ProjectionManifestSource::Inline {
                manifest_path: valid_proof.manifest_path.clone(),
                json: serde_json::to_string(&tampered)?,
            },
        ])
        .expect_err("consumer must reject escaped symlink target");
        assert!(
            err.to_string().contains("PROJ-S003"),
            "expected PROJ-S003 for {escaped_key:?}, got {err}"
        );
    }

    // 8. Root node_modules symlink pointing to an ancestor of project must be rejected.
    let ancestor_ws = tempfile::tempdir()?;
    let nested_project = ancestor_ws.path().join("app");
    fs::create_dir_all(nested_project.join("dist"))?;
    fs::write(ancestor_ws.path().join("outside.js"), secret)?;
    fs::write(nested_project.join("counter.ts"), COUNTER_SOURCE)?;
    fs::write(nested_project.join("dist/index.js"), BUNDLE_SOURCE)?;
    link_dir_or_junction(ancestor_ws.path(), &nested_project.join("node_modules"))?;
    let mut ancestor_nm = base;
    ancestor_nm["project"] = json!(nested_project);
    ancestor_nm["modules"] = json!([
        ancestor_nm["modules"][0].clone(),
        {
            "id": "node_modules/outside.js",
            "hash": sha256_bytes(secret.as_bytes())
        }
    ]);
    assert_err_code(&ancestor_nm, "PROJ-E001");
    Ok(())
}

fn link_dir_or_junction(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return Ok(());
        }
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()?
            .status;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "could not create symlink or junction",
            ))
        }
    }
}
