// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use webui_dev_server::browser_build::{build, ClientBuildOptions, SourceMap};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn copy_framework_src(src_pkg: &Path, dst_pkg: &Path) -> TestResult {
    fs::create_dir_all(dst_pkg.join("src"))?;
    let pkg_json = fs::read_to_string(src_pkg.join("package.json"))?;
    let mut rewritten = String::with_capacity(pkg_json.len());
    for line in pkg_json.lines() {
        if let Some(idx) = line.find("./dist/") {
            let (head, tail) = line.split_at(idx);
            rewritten.push_str(head);
            rewritten.push_str(
                &tail
                    .replace("./dist/", "./src/")
                    .replace(".d.ts\"", ".ts\"")
                    .replace(".js\"", ".ts\""),
            );
        } else {
            rewritten.push_str(line);
        }
        rewritten.push('\n');
    }
    fs::write(dst_pkg.join("package.json"), rewritten)?;

    let mut stack = vec![(src_pkg.join("src"), dst_pkg.join("src"))];
    while let Some((src_dir, dst_dir)) = stack.pop() {
        fs::create_dir_all(&dst_dir)?;
        for entry in fs::read_dir(&src_dir)? {
            let entry = entry?;
            let path = entry.path();
            let target = dst_dir.join(entry.file_name());
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                stack.push((path, target));
            } else if file_type.is_file() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.ends_with(".ts") && !name.ends_with(".test.ts") {
                    fs::copy(&path, &target)?;
                }
            }
        }
    }
    Ok(())
}

fn setup_project() -> Result<(tempfile::TempDir, PathBuf), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let repo_framework = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("packages")
        .join("webui-framework");
    copy_framework_src(&repo_framework, &root.join("framework"))?;
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"experimentalDecorators":true,"useDefineForClassFields":false}}"#,
    )?;
    fs::write(
        root.join("index.ts"),
        "import { WebUIElement } from '@microsoft/webui-framework';\n\
         import { startRuntime } from '@microsoft/webui-framework/runtime.js';\n\
         export class Counter extends WebUIElement {}\n\
         Counter.define('my-counter');\n\
         startRuntime();\n",
    )?;
    Ok((temp, root))
}

#[tokio::test]
async fn rolldown_dead_code_eliminates_unused_runtime_features_via_define() -> TestResult {
    let (_temp, root) = setup_project()?;

    let full = build(ClientBuildOptions {
        project: root.clone(),
        entries: BTreeMap::from([("index".into(), "index.ts".into())]),
        out_dir: ".webui/stage-full".into(),
        framework: Some("framework".into()),
        development: false,
        minify: true,
        sourcemap: SourceMap::None,
        ..Default::default()
    })
    .await?;

    let island = build(ClientBuildOptions {
        project: root.clone(),
        entries: BTreeMap::from([("index".into(), "index.ts".into())]),
        out_dir: ".webui/stage-island".into(),
        framework: Some("framework".into()),
        development: false,
        minify: true,
        sourcemap: SourceMap::None,
        // SSR-only island: FEATURE_HYDRATE (64) only, no client-mount / for / if / raw / streaming / forms.
        defines: BTreeMap::from([("__WEBUI_FEATURES__".into(), "64".into())]),
        ..Default::default()
    })
    .await?;

    let client_only = build(ClientBuildOptions {
        project: root.clone(),
        entries: BTreeMap::from([("index".into(), "index.ts".into())]),
        out_dir: ".webui/stage-client-only".into(),
        framework: Some("framework".into()),
        development: false,
        minify: true,
        sourcemap: SourceMap::None,
        // Pure client-mount: FEATURE_CLIENT_MOUNT (4) only, FEATURE_HYDRATE = 0.
        defines: BTreeMap::from([("__WEBUI_FEATURES__".into(), "4".into())]),
        ..Default::default()
    })
    .await?;

    let full_bytes: usize = full.files.values().map(Vec::len).sum();
    let island_bytes: usize = island.files.values().map(Vec::len).sum();
    let client_only_bytes: usize = client_only.files.values().map(Vec::len).sum();
    assert!(
        island_bytes * 100 < full_bytes * 90,
        "expected SSR-only __WEBUI_FEATURES__=64 ({island_bytes} B) to cut >10% from default bare startRuntime ({full_bytes} B)"
    );
    assert!(
        client_only_bytes < island_bytes,
        "expected pure client-mount __WEBUI_FEATURES__=4 ({client_only_bytes} B) to eliminate SSR hydration paths from SSR-only __WEBUI_FEATURES__=64 ({island_bytes} B)"
    );
    assert!(
        client_only_bytes * 100 < full_bytes * 85,
        "expected pure client-mount __WEBUI_FEATURES__=4 ({client_only_bytes} B) to cut >15% from default bare startRuntime ({full_bytes} B)"
    );

    let full_js: String = full
        .files
        .values()
        .map(|bytes| String::from_utf8_lossy(bytes))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !full_js.contains("type:\"css\""),
        "bare startRuntime() must exclude CSS module loader without defines"
    );
    assert!(
        !full_js.contains("FinalizationRegistry"),
        "bare startRuntime() must exclude render-completion.ts without defines"
    );

    let island_js: String = island
        .files
        .values()
        .map(|bytes| String::from_utf8_lossy(bytes))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !island_js.contains("moveBefore"),
        "repeat LIS reconciliation must be tree-shaken out when FEATURE_FOR is cleared"
    );

    let retained_modules = |membership: &BTreeMap<PathBuf, Vec<String>>| -> Vec<String> {
        membership
            .values()
            .flatten()
            .map(|p| p.replace('\\', "/"))
            .collect()
    };
    let full_modules = retained_modules(&full.membership);
    assert!(
        full_modules
            .iter()
            .any(|p| p.ends_with("/element.ts") || p.ends_with("/element.js")),
        "positive control: default runtime must retain element"
    );
    assert!(
        full_modules.iter().any(|p| {
            p.ends_with("lazy-hydration-contract.ts") || p.ends_with("lazy-hydration-contract.js")
        }),
        "positive control: default runtime must retain lazy-hydration-contract"
    );
    assert!(
        full_modules
            .iter()
            .any(|p| p.ends_with("streaming-mode.ts") || p.ends_with("streaming-mode.js")),
        "positive control: default runtime must retain streaming-mode"
    );

    let island_modules = retained_modules(&island.membership);
    assert!(
        island_modules
            .iter()
            .any(|p| p.ends_with("/element.ts") || p.ends_with("/element.js")),
        "positive control: SSR-only island (FEATURE_HYDRATE=64) must retain element"
    );
    assert!(
        !island_modules
            .iter()
            .any(|p| p.ends_with("form-preservation.ts") || p.ends_with("form-preservation.js")),
        "form-preservation must be tree-shaken out when FEATURE_FORMS is cleared"
    );
    assert!(
        !island_modules.iter().any(|p| {
            p.ends_with("lazy-hydration-contract.ts") || p.ends_with("lazy-hydration-contract.js")
        }),
        "lazy-hydration-contract must be tree-shaken out when FEATURE_WORK_POLICY is cleared"
    );
    assert!(
        !island_modules
            .iter()
            .any(|p| p.ends_with("streaming-mode.ts") || p.ends_with("streaming-mode.js")),
        "streaming-mode must be tree-shaken out when FEATURE_STREAMING is cleared"
    );

    let client_only_modules = retained_modules(&client_only.membership);
    assert!(
        client_only_modules
            .iter()
            .any(|p| p.ends_with("/element.ts") || p.ends_with("/element.js")),
        "positive control: client-only build (FEATURE_CLIENT_MOUNT=4) must retain element"
    );
    assert!(
        !client_only_modules
            .iter()
            .any(|p| p.ends_with("element/markers.ts") || p.ends_with("element/markers.js")),
        "SSR marker scanner (element/markers) must be tree-shaken out when FEATURE_HYDRATE is cleared"
    );
    assert!(
        !client_only_modules
            .iter()
            .any(|p| p.ends_with("form-preservation.ts") || p.ends_with("form-preservation.js")),
        "form-preservation must be tree-shaken out when FEATURE_FORMS is cleared"
    );
    assert!(
        !client_only_modules.iter().any(|p| {
            p.ends_with("lazy-hydration-contract.ts") || p.ends_with("lazy-hydration-contract.js")
        }),
        "lazy-hydration-contract must be tree-shaken out when FEATURE_WORK_POLICY is cleared"
    );
    assert!(
        !client_only_modules
            .iter()
            .any(|p| p.ends_with("streaming-mode.ts") || p.ends_with("streaming-mode.js")),
        "streaming-mode must be tree-shaken out when FEATURE_STREAMING is cleared"
    );

    let client_only_js: String = client_only
        .files
        .values()
        .map(|bytes| String::from_utf8_lossy(bytes))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !client_only_js.contains("moveBefore"),
        "repeat LIS reconciliation must be tree-shaken out when FEATURE_FOR is cleared"
    );
    Ok(())
}
