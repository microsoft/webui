// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use serde_json::json;
use sha2::{Digest, Sha256};
use webui_protocol::projection_manifest::{
    ProjectionAdapter, ProjectionComponent, ProjectionManifest, ProjectionProducer, PRODUCER_NAME,
    SCHEMA_ID,
};
use webui_protocol::{StateProjectionMode, WebUIProtocol};

#[test]
fn supplied_v1_proof_takes_precedence_over_source_projection() -> Result<()> {
    let app = tempfile::tempdir()?;
    let root = app.path();
    let component = "status-card";
    let base = "import { WebUIElement } from '@microsoft/webui-framework';
                export class StatusCard extends WebUIElement {}";
    let module = "import { StatusCard } from './status-card.js';
                  import { observable } from '@microsoft/webui-framework';
                  class LiveCard extends StatusCard { @observable online = false; }
                  LiveCard.define('status-card');";
    let bundle = "import { WebUIElement, observable } from '@microsoft/webui-framework';
                  class StatusCard extends WebUIElement {}
                  class LiveCard extends StatusCard {
                    constructor() { super(); this.online = false; }
                  }
                  observable(LiveCard.prototype, 'online');
                  LiveCard.define('status-card');";
    fs::create_dir(root.join("dist"))?;
    for (path, contents) in [
        ("index.html", "<status-card></status-card>"),
        ("status-card.html", "<p>{{message}}</p>"),
        ("status-card.ts", base),
        ("entry.ts", module),
        ("dist/index.js", bundle),
    ] {
        fs::write(root.join(path), contents)?;
    }

    let automatic = compile(root, &[])?;
    assert_eq!(
        automatic.components[component].hydration_mode(),
        StateProjectionMode::All
    );

    // Independent producer fixture: the browser registers a subclass outside
    // the discovered template sibling. No managed browser build is involved.
    let entry_hash = hash(module);
    let base_hash = hash(base);
    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.into(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.into(),
            version: "1.0.0".into(),
        },
        adapter: ProjectionAdapter {
            name: "fixture".into(),
            bundler: "fixture@1.0.0".into(),
        },
        root: "..".into(),
        analysis_hash: fixture_analysis_hash(&entry_hash, &base_hash),
        build_id: String::new(),
        inputs: BTreeMap::from([
            ("entry.ts".into(), entry_hash),
            ("status-card.ts".into(), base_hash),
        ]),
        outputs: BTreeMap::from([("dist/index.js".into(), hash(bundle))]),
        components: BTreeMap::from([(
            component.into(),
            ProjectionComponent {
                module: "entry.ts".into(),
                outputs: vec!["dist/index.js".into()],
                hydration_keys: vec!["online".into()],
                navigation_keys: vec!["online".into()],
                ..Default::default()
            },
        )]),
        entry_closures: BTreeMap::new(),
    };
    manifest.build_id = manifest.compute_build_id();
    let external = webui::compile_projection(
        &json!({
            "schema": "webui.projection-input/v1",
            "project": root,
            "manifestPath": "dist/site-projection.json",
            "adapter": manifest.adapter,
            "entries": ["entry.ts"],
            "modules": [
                { "id": "entry.ts", "hash": manifest.inputs["entry.ts"], "imports": [
                    { "specifier": "./status-card.js", "resolved": "status-card.ts" },
                    { "specifier": "@microsoft/webui-framework", "external": true,
                      "packageName": "@microsoft/webui-framework" }
                ] },
                { "id": "status-card.ts", "hash": manifest.inputs["status-card.ts"], "imports": [
                    { "specifier": "@microsoft/webui-framework", "external": true,
                      "packageName": "@microsoft/webui-framework" }
                ] }
            ],
            "outputs": [{
                "path": "dist/index.js", "hash": manifest.outputs["dist/index.js"],
                "modules": ["status-card.ts", "entry.ts"]
            }]
        })
        .to_string(),
    )?;
    assert_eq!(external.manifest.analysis_hash, manifest.analysis_hash);
    assert_eq!(
        serde_json::to_value(&external.manifest.components)?,
        serde_json::to_value(&manifest.components)?
    );
    assert!(
        !external.manifest_path.exists(),
        "proof must not publish files"
    );
    fs::write(
        external.manifest_path,
        serde_json::to_vec(&external.manifest)?,
    )?;

    let proved = compile(
        root,
        &["--projection-manifest", "dist/site-projection.json"],
    )?;
    let surface = &proved.components[component];
    assert_eq!(surface.hydration_mode(), StateProjectionMode::Keys);
    assert_eq!(surface.hydration_keys, ["online"]);
    assert_eq!(surface.navigation_mode(), StateProjectionMode::Keys);
    assert_eq!(surface.navigation_keys, ["message", "online"]);
    assert_eq!(fs::read_to_string(root.join("dist/index.js"))?, bundle);
    Ok(())
}

fn fixture_analysis_hash(entry: &str, base: &str) -> String {
    let framework = "@microsoft/webui-framework";
    let mut records = String::new();
    let mut record = |label: &str, fields: &[&str]| {
        records.push_str(label);
        for field in fields {
            let _ = write!(records, "{}:{field}", field.len());
        }
        records.push('\n');
    };
    record("entries", &["1"]);
    record("entry", &["entry.ts"]);
    record("modules", &["2"]);
    record(
        "module",
        &[
            "entry.ts",
            "file",
            "",
            entry,
            "2",
            "./status-card.js",
            "status-card.ts",
            "internal",
            "static",
            "",
            framework,
            "",
            "external",
            "static",
            framework,
        ],
    );
    record(
        "module",
        &[
            "status-card.ts",
            "file",
            "",
            base,
            "1",
            framework,
            "",
            "external",
            "static",
            framework,
        ],
    );
    record("memberships", &["1"]);
    record(
        "membership",
        &["dist/index.js", "2", "entry.ts", "status-card.ts"],
    );
    hash(&records)
}

fn hash(text: &str) -> String {
    let mut hash = String::with_capacity(71);
    hash.push_str("sha256:");
    for byte in Sha256::digest(text.as_bytes()) {
        let _ = write!(hash, "{byte:02x}");
    }
    hash
}

fn compile(root: &Path, proof: &[&str]) -> Result<WebUIProtocol> {
    let output = Command::new(env!("CARGO_BIN_EXE_webui"))
        .current_dir(root)
        .args([
            "--format",
            "json",
            "build",
            "--plugin=webui",
            "--out",
            "dist",
        ])
        .args(proof)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    if !proof.is_empty() {
        assert!(
            output.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    Ok(WebUIProtocol::from_protobuf(&fs::read(
        root.join("dist/protocol.bin"),
    )?)?)
}
