// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs;

use serde_json::{json, Value};
use webui::{
    build, compile_locale, prepare_build, BuildOptions, I18nManifest, Plugin, I18N_MANIFEST_FILE,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn serve_request_preserves_prepared_locale_for_lazy_partial_selection() -> TestResult {
    use webui::server::{serve_request, ServeRequest, ServeResponse};
    use webui::{Protocol, RenderOptions, WebUIHandler};

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("index.html"),
        r#"<host-card label="{{@open}}"></host-card>"#,
    )?;
    fs::write(
        root.join("host-card.html"),
        r#"<template><if condition="label" lazy><item-details></item-details></if></template>"#,
    )?;
    fs::write(
        root.join("item-details.html"),
        r#"<template shadowrootmode="open"><b>Contents</b></template>"#,
    )?;
    fs::write(root.join("item-details.link.css"), "b { color: navy; }")?;
    let built = build(BuildOptions {
        app_dir: root.into(),
        plugin: Some(Plugin::WebUI),
        ..Default::default()
    })?;
    let manifest = built.i18n_manifest.ok_or("missing locale manifest")?;
    let protocol = Protocol::new(built.protocol);
    for (label, active) in [("", false), ("Open", true)] {
        let compiled = compile_locale(&manifest, "en", &json!({"open": label}))?;
        let pack = protocol.prepare_locale_pack(&compiled["server"].to_string())?;
        let options = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
        let req = ServeRequest::new(options, true, "");
        let ServeResponse::Json(body) =
            serve_request(&protocol, &WebUIHandler::new(), json!({}), &req)?
        else {
            return Err("expected partial".into());
        };
        assert_eq!(body.contains("item-details"), active, "{body}");
        assert!(!body.contains("messages"));
    }
    Ok(())
}

#[test]
fn scopes_follow_ownership_not_catalog_size_or_path_spelling() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("index.html"),
        "<h1>{{@page}}</h1><user-card></user-card>",
    )?;
    fs::write(
        root.join("user-card.html"),
        r#"<div title="{{@tip}}">{{@title name}}</div><b>{{@title other}}</b><i>{{@title "name"}}</i>"#,
    )?;
    fs::write(root.join("user-card.ts"), "export {};")?;
    let options = || BuildOptions {
        app_dir: root.into(),
        plugin: Some(Plugin::WebUI),
        ..Default::default()
    };
    let prepared = prepare_build(options())?;
    let built = prepared.finish(Vec::new())?;
    let manifest = built.i18n_manifest.ok_or("manifest")?;
    assert_eq!(manifest.server.id, built.protocol.build_id);
    assert_eq!(manifest.server.messages.len(), 4);
    assert_eq!(manifest.client.len(), 1);
    let scope = manifest.client.values().next().ok_or("scope")?;
    assert_eq!(scope.messages.len(), 1);
    assert_eq!(scope.messages[0].key, "title");
    assert_eq!(scope.messages[0].paths().next(), Some(""));
    assert_eq!(build(options())?.i18n_manifest.as_ref(), Some(&manifest));

    let out = tempfile::tempdir()?;
    manifest.write_to(out.path())?;
    let disk: I18nManifest =
        serde_json::from_slice(&fs::read(out.path().join(I18N_MANIFEST_FILE))?)?;
    let mut catalog = json!({"title":"File: {name}", "tip":"Fixed", "page":"SSR only"});
    for i in 0..10_000 {
        catalog[format!("extra.{i}")] = Value::from("unused");
    }
    let packs = compile_locale(&disk, "en-GB", &catalog)?;
    assert_eq!(
        packs["client"][&scope.id]["messages"],
        json!([["File: ", 0, ""]])
    );
    assert!(!packs.to_string().contains("unused"));
    assert!(!packs["client"].to_string().contains("SSR only"));
    assert!(packs["server"]["messages"]
        .as_array()
        .ok_or("messages")?
        .contains(&json!("File: name")));

    let kept = build(BuildOptions {
        keep_client_templates: true,
        ..options()
    })?
    .i18n_manifest
    .ok_or("retained manifest")?;
    let kept_scope = kept.client.values().next().ok_or("retained scope")?;
    assert_eq!(kept_scope.messages.len(), 3);
    assert_ne!(kept_scope.id, scope.id);
    let mut incompatible = disk;
    incompatible
        .client
        .values_mut()
        .next()
        .ok_or("contract")?
        .messages[0]
        .key = "tip".into();
    assert!(compile_locale(&incompatible, "en", &catalog).is_err());
    Ok(())
}

#[test]
fn inline_string_lengths_fold_as_numeric_plural_operands() -> TestResult {
    use webui::server::{serve_request, ServeRequest, ServeResponse};
    use webui::{DomStrategy, Protocol, RenderOptions, WebUIHandler};

    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("index.html"),
        r#"<size-tag label="caf&#233;"></size-tag><size-tag label="a"></size-tag><size-tag label=""></size-tag>"#,
    )?;
    fs::write(
        dir.path().join("size-tag.html"),
        r#"<template w-inline><span>{{@bytes label.length}}</span></template>"#,
    )?;
    let built = build(BuildOptions {
        app_dir: dir.path().into(),
        dom: DomStrategy::Light,
        ..Default::default()
    })?;
    let manifest = built.i18n_manifest.ok_or("missing inline messages")?;
    let compiled = compile_locale(
        &manifest,
        "en",
        &json!({"bytes":{"=0":"empty","one":"{count} byte","other":"{count} bytes"}}),
    )?;
    let protocol = Protocol::new(built.protocol);
    let pack = protocol.prepare_locale_pack(&compiled["server"].to_string())?;
    let options = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
    let request = ServeRequest::new(options, false, "");
    let ServeResponse::Html(html) = serve_request(
        &protocol,
        &WebUIHandler::new(),
        json!({"label":"caller"}),
        &request,
    )?
    else {
        return Err("expected inline HTML".into());
    };
    assert_eq!(
        html,
        "<span>5 bytes</span><span>1 byte</span><span>empty</span>"
    );
    Ok(())
}

#[test]
fn release_linker_folds_constants_but_never_chooses_a_branch_from_initial_state() -> TestResult {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("index.html"),
        r#"{{@total count=21 term=query}} / {{@total term="x{y}" count=n}} / {{@empty}}"#,
    )?;
    let manifest = build(BuildOptions {
        app_dir: dir.path().into(),
        ..Default::default()
    })?
    .i18n_manifest
    .ok_or("plain SSR contract")?;
    let catalog = json!({
        "empty":"",
        "total": {"=0":"none", "one":"{term} {{one}}", "other":"{count} / {term} / {term}"}
    });
    let en = compile_locale(&manifest, "en-US", &catalog)?;
    let ru = compile_locale(&manifest, "ru", &catalog)?;
    assert_eq!(en["client"], json!({}));
    let programs = en["server"]["messages"].as_array().ok_or("programs")?;
    assert!(programs.contains(&json!("")));
    assert!(programs.contains(&json!(["21 / ", 1, " / ", 1, ""])));
    assert!(programs.contains(&json!({
        "n":0,"=0":"none","one":"x{y} {one}","other":["",0," / x{y} / x{y}"]
    })));
    assert!(ru["server"]["messages"]
        .as_array()
        .ok_or("ru")?
        .contains(&json!(["", 1, " {one}"])));
    Ok(())
}

#[test]
fn folded_plurals_validate_unused_forms_without_retaining_their_expansions() -> TestResult {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("index.html"),
        r#"{{@files count=1.0 q="constant"}} {{@files count=-0 q="constant"}}"#,
    )?;
    let manifest = build(BuildOptions {
        app_dir: dir.path().into(),
        ..Default::default()
    })?
    .i18n_manifest
    .ok_or("contract")?;
    let mut catalog = json!({"files": {
        "=0":"{count} empty", "one":"{count} item", "other":"{q}".repeat(1024)
    }});
    let packs = compile_locale(&manifest, "en", &catalog)?;
    assert_eq!(packs["server"]["messages"], json!(["0 empty", "1 item"]));
    catalog["files"]["other"] = json!("{unknown}");
    assert!(compile_locale(&manifest, "en", &catalog).is_err());
    Ok(())
}

#[test]
fn incomplete_or_ambiguous_catalogs_fail_before_publication() -> TestResult {
    let dir = tempfile::tempdir()?;
    let compile = |html: &str| -> Result<I18nManifest, Box<dyn std::error::Error>> {
        fs::write(dir.path().join("index.html"), html)?;
        build(BuildOptions {
            app_dir: dir.path().into(),
            ..Default::default()
        })?
        .i18n_manifest
        .ok_or_else(|| "missing contract".into())
    };
    let manifest = compile("{{@files count}}")?;
    for bad in [
        json!({}),
        json!({"files":"{x} {y}"}),
        json!({"files":"{bad"}),
        json!({"files":"unused"}),
        json!({"files":{"one":"file"}}),
        json!({"files":{"invalid":"", "other":""}}),
        json!({"files":{"=01":"", "other":""}}),
        json!({"files":{"=9007199254740992":"", "other":""}}),
        json!({"files":{"other":{"one":"nested"}}}),
    ] {
        let Err(err) = compile_locale(&manifest, "en", &bad) else {
            return Err(format!("accepted invalid catalog {bad}").into());
        };
        let message = err.chain_message();
        assert!(
            message.contains("invalid-i18n-catalog") && message.contains("help:"),
            "{message}"
        );
    }
    let plural = json!({"files":{"other":"{count}"}});
    for locale in ["en", "zh-Hant-TW", "es-419", "sr-Latn"] {
        compile_locale(&manifest, locale, &plural)?;
    }
    for value in ["\"1\"", "-1", "2.5", "9007199254740992"] {
        let html = format!("{{{{@files {value}}}}}");
        assert!(
            compile_locale(&compile(&html)?, "en", &plural).is_err(),
            "{value}"
        );
    }
    for locale in ["", "../en", "en-US-US", "en_XX", "zz"] {
        assert!(
            compile_locale(&manifest, locale, &plural).is_err(),
            "{locale}"
        );
    }
    Ok(())
}
