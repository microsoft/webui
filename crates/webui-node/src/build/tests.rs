// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;
use std::collections::{BTreeMap, HashMap};
use webui_protocol::projection_manifest::{
    ProjectionAdapter, ProjectionComponent, ProjectionManifest, ProjectionProducer, PRODUCER_NAME,
    SCHEMA_ID,
};
use webui_protocol::WebUIProtocol;

fn inspect(protocol_data: Buffer) -> Result<String, webui::WebUIError> {
    webui::inspect_bytes(&protocol_data)
}

fn projection_manifest_json() -> String {
    const EMPTY_SHA256: &str =
        "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "0.0.18".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "test".to_string(),
            bundler: "test@1.0.0".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: format!("sha256:{}", "1".repeat(64)),
        build_id: String::new(),
        inputs: BTreeMap::from([("demo-card.ts".to_string(), EMPTY_SHA256.to_string())]),
        outputs: BTreeMap::from([("bundle.js".to_string(), EMPTY_SHA256.to_string())]),
        components: BTreeMap::from([(
            "demo-card".to_string(),
            ProjectionComponent {
                module: "demo-card.ts".to_string(),
                outputs: vec!["bundle.js".to_string()],
                hydration_keys: vec!["name".to_string()],
                navigation_keys: vec!["label".to_string(), "name".to_string()],
                ..Default::default()
            },
        )]),
        entry_closures: BTreeMap::new(),
    };
    manifest.build_id = manifest.compute_build_id();
    serde_json::to_string(&manifest).unwrap()
}

fn projection_build_options(app_dir: &std::path::Path) -> JsBuildOptions {
    JsBuildOptions {
        app_dir: app_dir.to_string_lossy().to_string(),
        entry: None,
        css: None,
        dom: None,
        css_bundle: None,
        plugin: Some("webui".to_string()),
        components: None,
        component_asset_roots: None,
        metafile: None,
        css_file_name_template: None,
        asset_base: None,
        component_modules: None,
        modules_out: None,
        legal_comments: None,

        minify: None,
        theme: None,
        projection_manifests: None,
        projection_manifest_objects: None,
        keep_client_templates: None,
        ..Default::default()
    }
}

#[test]
fn prepared_build_retains_snapshot_and_rejects_reuse() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(dir.path().join("index.html"), "<h1>Retained</h1>")?;
    let mut prepared = prepare_build(projection_build_options(dir.path()))?;
    assert!(prepared.lazy_scripts_module()?.is_none());
    assert!(prepared.component_asset_files()?.is_empty());
    assert!(prepared.lazy_pack_files()?.is_empty());
    prepared.write_modules()?;
    std::fs::write(dir.path().join("index.html"), "<h1>Changed</h1>")?;
    let finish_options = JsFinishBuildOptions::default;
    let result = prepared.finish(finish_options())?;
    let json = inspect(result.protocol)?;
    assert!(json.contains("Retained"));
    assert!(!json.contains("Changed"));
    assert!(prepared.lazy_scripts_module().is_err());
    assert!(prepared.component_asset_files().is_err());
    assert!(prepared.lazy_pack_files().is_err());
    assert!(prepared.write_modules().is_err());
    let error = prepared
        .finish(finish_options())
        .err()
        .ok_or("prepared build was consumed twice")?;
    assert_eq!(error.status, napi::Status::GenericFailure);
    assert!(error.reason.contains("already been consumed"));
    Ok(())
}

#[test]
fn prepared_build_validates_projection_and_consumes_failed_finish(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(dir.path().join("index.html"), "<demo-card></demo-card>")?;
    std::fs::write(dir.path().join("demo-card.html"), "<p>{{name}}</p>")?;
    std::fs::write(dir.path().join("demo-card.ts"), "")?;
    std::fs::write(dir.path().join("bundle.js"), "")?;
    let options = || JsFinishBuildOptions {
        projection_manifests: None,
        projection_manifest_objects: Some(vec![JsProjectionManifest {
            path: dir
                .path()
                .join("projection.json")
                .to_string_lossy()
                .to_string(),
            json: projection_manifest_json(),
        }]),
        ..Default::default()
    };

    let mut prepared = prepare_build(projection_build_options(dir.path()))?;
    let result = prepared.finish(options())?;
    let protocol = WebUIProtocol::from_bytes(&result.protocol)?;
    assert_eq!(protocol.components["demo-card"].hydration_keys, ["name"]);
    assert_eq!(
        protocol.components["demo-card"].navigation_keys,
        ["label", "name"]
    );

    let mut stale = prepare_build(projection_build_options(dir.path()))?;
    std::fs::write(dir.path().join("bundle.js"), "changed")?;
    let error = stale
        .finish(options())
        .err()
        .ok_or("stale projection was accepted")?;
    assert!(error.reason.contains("PROJ-"), "{error}");
    assert!(stale.lazy_pack_files().is_err());
    assert!(stale.finish(options()).is_err());
    Ok(())
}

#[test]
fn test_build_accepts_projection_paths_and_inline_objects() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<demo-card></demo-card>").unwrap();
    std::fs::write(dir.path().join("demo-card.html"), "<p>{{name}}</p>").unwrap();
    std::fs::write(dir.path().join("demo-card.ts"), "").unwrap();
    std::fs::write(dir.path().join("bundle.js"), "").unwrap();
    let manifest_path = dir.path().join("projection.json");
    let json = projection_manifest_json();
    std::fs::write(&manifest_path, &json).unwrap();

    let mut path_options = projection_build_options(dir.path());
    path_options.projection_manifests = Some(vec![manifest_path.to_string_lossy().to_string()]);
    let path_result = build(path_options).unwrap();
    let path_protocol = WebUIProtocol::from_bytes(&path_result.protocol).unwrap();
    assert_eq!(
        path_protocol.components["demo-card"].hydration_keys,
        ["name"]
    );

    std::fs::remove_file(&manifest_path).unwrap();
    let mut inline_options = projection_build_options(dir.path());
    inline_options.projection_manifest_objects = Some(vec![JsProjectionManifest {
        path: manifest_path.to_string_lossy().to_string(),
        json,
    }]);
    let inline_result = build(inline_options).unwrap();
    let inline_protocol = WebUIProtocol::from_bytes(&inline_result.protocol).unwrap();
    assert_eq!(
        inline_protocol.components["demo-card"].navigation_keys,
        ["label", "name"]
    );
}

#[test]
fn test_build_simple_app() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<h1>Hello</h1>").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };

    let result = build(options).unwrap();
    assert!(!result.protocol.is_empty());
    assert!(result.stats.fragment_count > 0);
    assert!(result.stats.protocol_size_bytes > 0);
    assert!(result.stats.duration_ms >= 0.0);
}

#[test]
fn test_build_with_custom_entry() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("page.html"), "<p>Custom</p>").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        entry: Some("page.html".to_string()),
        ..Default::default()
    };

    let result = build(options).unwrap();
    assert!(!result.protocol.is_empty());
}

#[test]
fn test_build_without_i18n_omits_manifest_and_compile_locale_works() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<h1>Plain</h1>").unwrap();

    let result = build(JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    })
    .unwrap();
    assert!(result.i18n_manifest_json.is_none());

    let mut prepared = prepare_build(JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    })
    .unwrap();
    let finished = prepared.finish(JsFinishBuildOptions::default()).unwrap();
    assert!(finished.i18n_manifest_json.is_none());

    let manifest = serde_json::json!({
        "server": {
            "id": format!("sha256:{}", "a".repeat(64)),
            "messages": [{ "key": "hello", "args": [], "slot": 0 }]
        },
        "client": {}
    });
    let compiled_json = compile_locale(
        manifest.to_string(),
        "en".to_string(),
        r#"{"hello":"Hello"}"#.to_string(),
    )
    .unwrap();
    let compiled: serde_json::Value = serde_json::from_str(&compiled_json).unwrap();
    assert_eq!(compiled["server"]["locale"], "en");
    assert_eq!(compiled["server"]["messages"][0], "Hello");
    assert!(compile_locale("{bad".into(), "en".into(), "{}".into()).is_err());
    assert!(compile_locale(manifest.to_string(), "en".into(), "{bad".into()).is_err());
}

#[test]
fn test_build_missing_app_dir() {
    let options = JsBuildOptions {
        app_dir: "/nonexistent/path".to_string(),
        ..Default::default()
    };

    let result = build(options);
    assert!(result.is_err());
}

#[test]
fn test_build_invalid_css() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<h1>Hello</h1>").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        css: Some("bogus".to_string()),
        ..Default::default()
    };

    let result = build(options);
    assert!(result.is_err());
}

#[test]
fn test_build_invalid_dom_strategy() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<h1>Hello</h1>").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        dom: Some("closed".to_string()),
        ..Default::default()
    };

    assert!(build(options).is_err());
}

#[test]
fn test_build_with_components_css() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<my-card>Hello</my-card>").unwrap();
    std::fs::write(dir.path().join("my-card.html"), "<div>content</div>").unwrap();
    std::fs::write(dir.path().join("my-card.css"), ".card { color: red; }").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        css: Some("link".to_string()),
        ..Default::default()
    };

    let result = build(options).unwrap();
    // css_files is flattened: [filename, content, filename, content, ...]
    assert_eq!(result.css_files.len(), 2);
    assert_eq!(result.css_files[0], "my-card.css");
    assert!(result.css_files[1].contains("color: red"));
    assert_eq!(result.stats.css_file_count, 1);
}

#[test]
fn test_build_with_theme_missing_token_errors() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<my-card></my-card>").unwrap();
    std::fs::write(dir.path().join("my-card.html"), "<div>Card</div>").unwrap();
    std::fs::write(
        dir.path().join("my-card.css"),
        ":host { --token-a: red; --foo-bar: var(--token-a, var(--token-b, var(--token-c))); }",
    )
    .unwrap();
    let theme_path = dir.path().join("theme.json");
    std::fs::write(&theme_path, r#"{"themes":{"light":{"token-b":"green"}}}"#).unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        css: Some("link".to_string()),
        theme: Some(theme_path.to_string_lossy().to_string()),
        ..Default::default()
    };

    let Err(err) = build(options) else {
        panic!("missing theme token must fail");
    };
    let message = err.to_string();
    assert!(message.contains("missing-theme-token"), "msg: {message}");
    assert!(message.contains("--token-c"), "msg: {message}");
}

#[test]
fn test_build_reports_lazy_packs_and_the_generated_scripts_module() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<app-shell></app-shell>").unwrap();
    std::fs::write(
        dir.path().join("app-shell.html"),
        r#"<if condition="open" lazy="eager"><settings-panel></settings-panel></if>"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("settings-panel.html"), "<p>Settings</p>").unwrap();
    std::fs::write(dir.path().join("settings-panel.js"), "export {};").unwrap();
    std::fs::write(dir.path().join("settings-panel.css"), "p { margin: 0; }").unwrap();

    let options = |metafile: bool, modules: Option<HashMap<String, String>>| JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        plugin: Some("webui".to_string()),
        metafile: Some(metafile),
        component_modules: modules,
        modules_out: Some(dir.path().join("generated").to_string_lossy().to_string()),
        ..Default::default()
    };

    let result = build(options(true, None)).unwrap();
    let [pack] = result.lazy_pack_files.as_slice() else {
        panic!("expected one lazy pack");
    };
    assert_eq!(pack.region, "app-shell::lazy:@0");
    assert_eq!(pack.owner, "app-shell");
    assert_eq!(pack.trigger, "eager");
    assert_eq!(pack.path, format!("_webui/packs/{}", pack.file_name));
    assert!(pack.file_name.contains(&pack.hash));
    assert_eq!(pack.bytes as usize, pack.content.len());
    assert!(pack.brotli_bytes.is_some_and(|bytes| bytes > 0));
    assert_eq!(pack.scripts, ["../settings-panel.js"]);
    assert_eq!(pack.stylesheets, ["settings-panel.css"]);
    let module = result.lazy_scripts_module.as_ref().unwrap();
    assert_eq!(module.file_name, "lazy.webui.js");
    assert!(module
        .content
        .contains(r#""settings-panel": () => import("../settings-panel.js"),"#));
    assert_eq!(module.declaration.file_name, "lazy.webui.d.ts");
    assert_eq!(
        module.declaration.content,
        concat!("// Generated by WebUI. Do not edit.\n", "export {};\n")
    );
    let metafile: serde_json::Value =
        serde_json::from_str(result.metafile.as_deref().unwrap()).unwrap();
    assert_eq!(metafile["lazyPacks"][0]["path"], pack.path.as_str());
    assert_eq!(
        metafile["lazyPacks"][0]["stylesheets"],
        serde_json::json!(["settings-panel.css"])
    );
    let mut inline = options(false, None);
    inline.css = Some("style".to_string());
    let inline = build(inline).unwrap();
    assert!(
        inline.lazy_pack_files[0].stylesheets.is_empty(),
        "style packs carry CSS text"
    );

    let mapped = build(options(
        false,
        Some(HashMap::from([(
            "settings-panel".to_string(),
            "@contoso/settings.js".to_string(),
        )])),
    ))
    .unwrap();
    assert_eq!(mapped.lazy_pack_files[0].brotli_bytes, None);
    assert_eq!(mapped.lazy_pack_files[0].scripts, ["@contoso/settings.js"]);
    assert!(mapped.metafile.is_none());

    let invalid = build(options(
        false,
        Some(HashMap::from([(
            "settings-panel".to_string(),
            "./has space.js".to_string(),
        )])),
    ));
    let Err(error) = invalid else {
        panic!("invalid component module must fail");
    };
    assert!(
        error.to_string().contains("invalid-component-module"),
        "{error}"
    );
}

#[test]
fn test_build_returns_component_asset_files() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<app-shell></app-shell>").unwrap();
    std::fs::write(dir.path().join("app-shell.html"), "<div></div>").unwrap();
    std::fs::write(dir.path().join("lazy-panel.html"), "<p>{{title}}</p>").unwrap();
    std::fs::write(dir.path().join("lazy-panel.ts"), "export {};").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        css: Some("link".to_string()),
        plugin: Some("webui".to_string()),
        component_asset_roots: Some(vec!["lazy-panel".to_string()]),
        metafile: Some(true),
        ..Default::default()
    };

    let result = build(options).unwrap();

    assert_eq!(result.component_asset_files.len(), 4);
    assert_eq!(result.component_asset_files[0], "lazy-panel.webui.js");
    assert!(result.component_asset_files[1].contains("webui-component-asset"));
    assert!(result.component_asset_files[1].contains("export default asset;"));
    assert!(!result.component_asset_files[1].contains("defineComponentAsset"));
    assert!(result.component_asset_files[2].starts_with("components/lazy-panel."));
    assert!(result.component_asset_files[2].ends_with(".webui.js"));
    assert!(result.component_asset_files[3].contains("export default asset;"));
    let metafile = result
        .metafile
        .as_deref()
        .expect("requested metafile must be returned");
    let parsed: serde_json::Value = serde_json::from_str(metafile).unwrap();
    assert!(parsed["inputs"].get("webui:component/lazy-panel").is_some());
    assert!(parsed["outputs"].get("lazy-panel.webui.js").is_some());
}

#[test]
fn test_build_legal_comments_none_strips_legal_css() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<my-card>Hello</my-card>").unwrap();
    std::fs::write(
        dir.path().join("my-card.html"),
        r#"<template shadowrootmode="open"><div>content</div></template>"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("my-card.css"),
        "/*! @license MIT */ .card { color: red; }",
    )
    .unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        css: Some("link".to_string()),
        legal_comments: Some("none".to_string()),
        ..Default::default()
    };

    let result = build(options).unwrap();
    assert_eq!(result.css_files[1], " .card { color: red; }");
}

#[test]
fn test_build_invalid_legal_comments() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<h1>Hello</h1>").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        legal_comments: Some("linked".to_string()),
        ..Default::default()
    };

    let result = build(options);
    assert!(result.is_err());
}

#[test]
fn test_build_with_unwrapped_component_defaults_to_shadow() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<my-card>Hi</my-card>").unwrap();
    std::fs::write(dir.path().join("my-card.html"), "<div>content</div>").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };

    let result = build(options).unwrap();
    let json = inspect(result.protocol).unwrap();
    assert!(json.contains("shadowrootmode"));
}

#[test]
fn test_build_with_light_dom_omits_generated_shadow_root() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<my-card>Hi</my-card>").unwrap();
    std::fs::write(dir.path().join("my-card.html"), "<div>content</div>").unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        dom: Some("light".to_string()),
        ..Default::default()
    };

    let result = build(options).unwrap();
    let json = inspect(result.protocol).unwrap();
    assert!(!json.contains("shadowrootmode"));
}

#[test]
fn test_build_with_authored_shadow_dom_preserves_shadow_root_template() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<my-card>Hi</my-card>").unwrap();
    std::fs::write(
        dir.path().join("my-card.html"),
        r#"<template shadowrootmode="open"><div><slot></slot></div></template>"#,
    )
    .unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };

    let result = build(options).unwrap();
    let json = inspect(result.protocol).unwrap();
    assert!(
        json.contains("shadowrootmode"),
        "authored Shadow DOM wrapper should be preserved, got: {json}"
    );
}

#[test]
fn test_build_rejects_invalid_shadow_wrapper() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<my-card></my-card>").unwrap();
    std::fs::write(
        dir.path().join("my-card.html"),
        r#"<template shadowrootmode="closed"><p>invalid</p></template>"#,
    )
    .unwrap();

    let options = JsBuildOptions {
        app_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };

    let result = build(options);
    assert!(result.is_err());
}

#[test]
fn build_minify_option_minifies_css_files_and_inline_styles(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("index.html"),
        "<html><head><style>/* c */ body { margin: 0px 0.5rem; }</style></head><body><mini-card>Hi</mini-card></body></html>",
    )?;
    std::fs::write(
        dir.path().join("mini-card.html"),
        r#"<template shadowrootmode="open"><slot></slot></template>"#,
    )?;
    std::fs::write(
        dir.path().join("mini-card.css"),
        "/* c */ :host([size=\"small\"]) { color: #aabbcc; padding: 0px 0.5rem; }",
    )?;

    let mut options = projection_build_options(dir.path());
    options.minify = Some(true);
    let result = build(options)?;

    assert_eq!(result.css_files.len(), 2);
    assert_eq!(
        result.css_files[1],
        ":host([size=small]){color:#abc;padding:0 .5rem}"
    );
    let json = inspect(result.protocol)?;
    assert!(
        json.contains("<style>body{margin:0 .5rem}</style>"),
        "expected minified inline style in protocol JSON: {json}"
    );
    Ok(())
}

#[test]
fn prepared_build_and_build_expose_chunk_groups_and_lazy_defeat_warnings() {
    let dir = tempfile::TempDir::new().unwrap();
    let write = |rel: &str, content: &str| {
        let full = dir.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content).unwrap();
    };
    write(
        "index.html",
        r#"<app-shell></app-shell><route path="/chats" component="chats-page" exact />"#,
    );
    write("app-shell/app-shell.html", "<outlet />");
    write(
        "app-shell/app-shell.ts",
        "import { WebUIElement } from '@microsoft/webui-framework'; class A extends WebUIElement {} A.define('app-shell');",
    );
    write(
        "chats-page/chats-page.html",
        r#"<chat-row></chat-row><if condition="open" lazy><emoji-picker></emoji-picker></if>"#,
    );
    write(
        "chats-page/chats-page.ts",
        "import '../emoji-picker/emoji-picker';\nimport { WebUIElement, observable } from '@microsoft/webui-framework'; class C extends WebUIElement { @observable open = false; } C.define('chats-page');",
    );
    write("chat-row/chat-row.html", "<div>Row</div>");
    write(
        "chat-row/chat-row.ts",
        "import { WebUIElement } from '@microsoft/webui-framework'; class R extends WebUIElement {} R.define('chat-row');",
    );
    write("emoji-picker/emoji-picker.html", "<div>Emoji</div>");
    write(
        "emoji-picker/emoji-picker.ts",
        "import { WebUIElement } from '@microsoft/webui-framework'; class E extends WebUIElement {} E.define('emoji-picker');",
    );

    let mut prepared = prepare_build(projection_build_options(dir.path())).unwrap();
    let prepared_groups = prepared.chunk_groups().unwrap();
    let names: Vec<&str> = prepared_groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["entry", "route-chats", "lazy-chats-page-0"]);

    let result = prepared.finish(JsFinishBuildOptions::default()).unwrap();
    assert_eq!(result.chunk_groups.len(), 3);
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("lazy-static-import-defeat") && w.contains("<emoji-picker>")),
        "expected lazy-static-import-defeat warning: {:?}",
        result.warnings
    );
}

#[test]
fn build_prepared_build_and_emit_js_ssr_produce_identical_modules() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("index.html"),
        "<!DOCTYPE html><html><head><title>{{title}}</title></head><body><demo-card></demo-card></body></html>",
    )
    .unwrap();
    std::fs::write(dir.path().join("demo-card.html"), "<p>{{name}}</p>").unwrap();

    let mut build_opts = projection_build_options(dir.path());
    build_opts.emit_js_ssr = Some(true);
    let built = build(build_opts).unwrap();
    let code = built.js_ssr.as_deref().expect("build js_ssr");
    let decl = built
        .js_ssr_declaration
        .as_deref()
        .expect("build js_ssr_declaration");
    assert!(code.contains("export function render("));
    assert!(decl.contains("export function render("));
    assert!(!decl.contains("Locale"));

    let standalone = emit_js_ssr(built.protocol, None).unwrap();
    assert_eq!(standalone.code, code);
    assert_eq!(standalone.declaration, decl);

    let mut prep_opts = projection_build_options(dir.path());
    prep_opts.emit_js_ssr = Some(true);
    let mut prepared = prepare_build(prep_opts).unwrap();
    let finished = prepared.finish(JsFinishBuildOptions::default()).unwrap();
    assert_eq!(finished.js_ssr.as_deref(), Some(code));
    assert_eq!(finished.js_ssr_declaration.as_deref(), Some(decl));

    // Also support enabling emitJsSsr at finish() time when omitted in prepareBuild().
    let mut prepared2 = prepare_build(projection_build_options(dir.path())).unwrap();
    let finished2 = prepared2
        .finish(JsFinishBuildOptions {
            emit_js_ssr: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(finished2.js_ssr.as_deref(), Some(code));

    // Reject unsupported FAST plugin cleanly.
    let mut fast_opts = projection_build_options(dir.path());
    fast_opts.plugin = Some("fast".to_string());
    fast_opts.emit_js_ssr = Some(true);
    let err = build(fast_opts).err().expect("fast emit_js_ssr must fail");
    assert!(err.reason.contains("emitJsSsr"), "{err}");
}

#[test]
fn localized_js_ssr_pairs_declarations_for_all_build_paths() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("index.html"), "<p>{{@greeting name}}</p>").unwrap();
    let mut opts = projection_build_options(dir.path());
    opts.emit_js_ssr = Some(true);
    let built = build(opts).unwrap();
    let standalone = emit_js_ssr(built.protocol, None).unwrap();
    let mut prepared = prepare_build(projection_build_options(dir.path())).unwrap();
    let finished = prepared
        .finish(JsFinishBuildOptions {
            emit_js_ssr: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert!(standalone
        .code
        .contains("export function prepareLocalePack("));
    assert!(standalone
        .declaration
        .contains("export function prepareLocalePack("));
    assert!(standalone
        .declaration
        .contains("localePack: PreparedLocalePack;"));
    assert_eq!(built.js_ssr.as_ref(), Some(&standalone.code));
    assert_eq!(
        built.js_ssr_declaration.as_ref(),
        Some(&standalone.declaration)
    );
    assert_eq!(finished.js_ssr, built.js_ssr);
    assert_eq!(finished.js_ssr_declaration, built.js_ssr_declaration);
}

#[test]
fn build_and_prepared_build_expose_required_capabilities() -> Result<(), Box<dyn std::error::Error>>
{
    // 1. Light DOM SSR-only link app -> styles: None, static_hosts: false, streaming: false.
    let ssr_dir = tempfile::TempDir::new()?;
    std::fs::write(
        ssr_dir.path().join("index.html"),
        "<!DOCTYPE html><html><head></head><body><ssr-banner></ssr-banner></body></html>",
    )?;
    std::fs::write(
        ssr_dir.path().join("ssr-banner.html"),
        "<template><header>{{title}}</header></template>",
    )?;
    std::fs::write(
        ssr_dir.path().join("ssr-banner.css"),
        "ssr-banner header { color: navy; }",
    )?;
    let mut ssr_opts = projection_build_options(ssr_dir.path());
    ssr_opts.css = Some("link".to_string());
    ssr_opts.dom = Some("light".to_string());
    let mut ssr_prepared = prepare_build(ssr_opts)?;
    let ssr_caps = ssr_prepared.required_capabilities()?;
    assert_eq!(ssr_caps.styles, None);
    assert!(!ssr_caps.static_hosts);
    assert!(!ssr_caps.streaming);
    let ssr_result = ssr_prepared.finish(JsFinishBuildOptions::default())?;
    assert_eq!(ssr_result.required_capabilities.styles, None);
    assert!(ssr_prepared.required_capabilities().is_err());

    // 2. Shadow DOM --css link + scriptless component inside <if> -> styles: "link", static_hosts: true.
    let shadow_dir = tempfile::TempDir::new()?;
    std::fs::write(
        shadow_dir.path().join("index.html"),
        "<!DOCTYPE html><html><body><if condition=\"open\"><alert-card></alert-card></if></body></html>",
    )?;
    std::fs::write(
        shadow_dir.path().join("alert-card.html"),
        r#"<template shadowrootmode="open"><p>{{message}}</p></template>"#,
    )?;
    std::fs::write(
        shadow_dir.path().join("alert-card.css"),
        ":host { display: block; }",
    )?;
    let mut shadow_opts = projection_build_options(shadow_dir.path());
    shadow_opts.css = Some("link".to_string());
    let shadow_res = build(shadow_opts)?;
    assert_eq!(
        shadow_res.required_capabilities.styles.as_deref(),
        Some("link")
    );
    assert!(shadow_res.required_capabilities.static_hosts);
    assert!(!shadow_res.required_capabilities.streaming);

    // 3. Component-owned <boundary> + --css style + scriptless static host -> all streaming flags true.
    let stream_dir = tempfile::TempDir::new()?;
    std::fs::write(
        stream_dir.path().join("index.html"),
        "<!DOCTYPE html><html><body><page-shell></page-shell></body></html>",
    )?;
    std::fs::write(
        stream_dir.path().join("page-shell.html"),
        r#"<template><main><boundary name="panel"><detail-panel></detail-panel></boundary></main></template>"#,
    )?;
    std::fs::write(
        stream_dir.path().join("page-shell.ts"),
        "import { WebUIElement } from '@microsoft/webui-framework'; class P extends WebUIElement {} P.define('page-shell');",
    )?;
    std::fs::write(
        stream_dir.path().join("detail-panel.html"),
        "<template><section class=\"panel\">{{summary}}</section></template>",
    )?;
    std::fs::write(
        stream_dir.path().join("detail-panel.css"),
        ".panel { padding: 12px; }",
    )?;
    let mut stream_opts = projection_build_options(stream_dir.path());
    stream_opts.css = Some("style".to_string());
    stream_opts.dom = Some("light".to_string());
    let stream_res = build(stream_opts)?;
    assert!(stream_res.required_capabilities.streaming);
    assert!(stream_res.required_capabilities.streaming_spans);
    assert!(stream_res.required_capabilities.streaming_styles);
    assert!(stream_res.required_capabilities.streaming_static_hosts);
    Ok(())
}

#[test]
fn build_prepared_build_and_standalone_emit_js_client_match_by_default(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(dir.path().join("index.html"), "<item-list></item-list>")?;
    std::fs::write(
        dir.path().join("item-list.html"),
        "<template><for each=\"row in rows\" key=\"{{row.id}}\"><li>{{row.label}}</li></for></template>",
    )?;
    std::fs::write(dir.path().join("item-list.ts"), "export {};")?;

    let built = build(projection_build_options(dir.path()))?;
    let entry_path = built
        .js_client_entry
        .as_deref()
        .ok_or("missing default js_client_entry from build({ plugin: 'webui' })")?;
    assert_eq!(entry_path, webui::AOT_ENTRY_MODULE_PATH);
    let in_memory = built
        .js_client_files
        .as_ref()
        .ok_or("missing default js_client_files from build({ plugin: 'webui' })")?;
    fn find_file<'a>(files: &'a [String], target: &str) -> Option<&'a str> {
        files
            .chunks_exact(2)
            .find(|pair| pair[0] == target)
            .map(|pair| pair[1].as_str())
    }
    let entry_src =
        find_file(in_memory, "aot/entry.client.mjs").ok_or("missing entry.client.mjs")?;
    let entry_decl =
        find_file(in_memory, "aot/entry.client.d.mts").ok_or("missing entry.client.d.mts")?;
    let comp_src = find_file(in_memory, "aot/components/item-list.client.mjs")
        .ok_or("missing item-list.client.mjs")?;
    assert!(comp_src.contains("_o.label"));
    assert!(entry_src.contains("_r1(\"item-list\""));
    assert!(entry_src.contains("export function registerAotClient()"));
    assert!(entry_decl.contains("registerAotClient"));

    // protocol.bin retains boolean `has_client_template` (template_json is not serialized in WUP2).
    let decoded = WebUIProtocol::from_bytes(&built.protocol)?;
    assert!(decoded.components["item-list"].has_client_template);

    // PreparedBuild exposes split AOT client files before bundling and emits identical output on finish().
    let mut prepared = prepare_build(projection_build_options(dir.path()))?;
    assert_eq!(prepared.js_client_entry()?.as_deref(), Some(entry_path));
    assert!(prepared.js_client_files()?.is_some());
    let finished = prepared.finish(JsFinishBuildOptions::default())?;
    assert_eq!(finished.js_client_entry.as_deref(), Some(entry_path));
    assert_eq!(finished.js_client_files.as_ref(), Some(in_memory));

    // Plain SSR builds (plugin: None) omit AOT client modules cleanly.
    let mut plain_opts = projection_build_options(dir.path());
    plain_opts.plugin = None;
    let plain = build(plain_opts)?;
    assert!(plain.js_client_entry.is_none());
    assert!(plain.js_client_files.is_none());
    Ok(())
}

#[test]
fn build_and_prepare_build_support_css_order_layer_lowering_tiers_and_manifest(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("index.html"),
        "<app-shell></app-shell><route path=\"/\" component=\"home-view\"></route>",
    )?;
    std::fs::write(dir.path().join("app-shell.html"), "<ui-btn></ui-btn>")?;
    std::fs::write(dir.path().join("app-shell.css"), ".btn { color: black; }")?;
    std::fs::write(
        dir.path().join("ui-btn.html"),
        "<button class=\"btn\">ok</button>",
    )?;
    std::fs::write(
        dir.path().join("ui-btn.css"),
        "@layer atoms { .btn.primary { color: blue; } .btn { color: gray; } }",
    )?;
    std::fs::write(
        dir.path().join("home-view.html"),
        "<ui-btn></ui-btn><home-panel></home-panel>",
    )?;
    std::fs::write(
        dir.path().join("home-view.css"),
        ".home { display: block; }",
    )?;
    std::fs::write(dir.path().join("home-panel.html"), "<section></section>")?;
    std::fs::write(
        dir.path().join("home-panel.css"),
        ".panel { padding: 8px; }",
    )?;

    let mut opts = projection_build_options(dir.path());
    opts.dom = Some("light".to_string());
    opts.css = Some("link".to_string());
    opts.css_file_name_template = Some("[name].[hash].webui.[ext]".to_string());
    opts.css_order = Some("post-order".to_string());
    opts.lower_cascade_layers = Some(vec!["atoms".to_string()]);
    opts.css_bundle = Some(Either::B(JsCssBundleOptions {
        tiers: Some(vec![
            JsCssBundleTier {
                name: "shell".to_string(),
                roots: Some(vec!["index.html".to_string()]),
                ..Default::default()
            },
            JsCssBundleTier {
                name: "home".to_string(),
                roots: Some(vec!["home-view".to_string()]),
                ..Default::default()
            },
        ]),
        prune_standalone: Some(true),
    }));

    let mut prepared = prepare_build(opts)?;
    let pre_manifest = prepared.css_manifest()?;
    assert!(pre_manifest.chunks.contains_key("_tier-shell"));
    assert!(pre_manifest.chunks.contains_key("_tier-home"));

    let built = prepared.finish(JsFinishBuildOptions::default())?;
    let shell_chunk = &built.css_manifest.chunks["_tier-shell"];
    assert_eq!(shell_chunk.tier.as_deref(), Some("shell"));
    assert_eq!(shell_chunk.members, ["ui-btn", "app-shell"]);

    let home_chunk = &built.css_manifest.chunks["_tier-home"];
    assert_eq!(home_chunk.tier.as_deref(), Some("home"));
    assert_eq!(home_chunk.members, ["home-panel", "home-view"]);

    // Verify emitted CSS files contain only the two tier chunks (standalone pruned)
    // and zero `@layer` rules remain.
    let emitted_names: Vec<&str> = built
        .css_files
        .chunks_exact(2)
        .map(|pair| pair[0].as_str())
        .collect();
    assert_eq!(emitted_names.len(), 2, "{emitted_names:?}");
    for pair in built.css_files.chunks_exact(2) {
        assert!(!pair[1].contains("@layer"), "{}", pair[1]);
    }
    assert_eq!(
        built.css_manifest.logical_to_hashed["ui-btn"],
        shell_chunk.href
    );
    assert_eq!(
        built.css_manifest.route_closures["home-view"],
        vec![shell_chunk.href.clone(), home_chunk.href.clone()]
    );
    Ok(())
}
