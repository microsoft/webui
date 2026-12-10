// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs;

use webui::{build, BuildOptions, CssStrategy, DomStrategy, LightCssScope, Plugin};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn at_scope_wraps_light_components_with_donut_limits_preserves_shadow_and_survives_minification_and_bundling(
) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("parent-panel"))?;
    fs::create_dir_all(root.join("leaf-badge"))?;
    fs::create_dir_all(root.join("shadow-chip"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body><parent-panel></parent-panel></body></html>",
    )?;
    fs::write(
        root.join("parent-panel/parent-panel.html"),
        "<section class=\"panel\"><h2>{{title}}</h2>\
         <for each=\"b in badges\"><leaf-badge text=\"{{b}}\"></leaf-badge></for>\
         <shadow-chip></shadow-chip></section>",
    )?;
    fs::write(
        root.join("parent-panel/parent-panel.css"),
        ".panel { padding: 12px 12px; color: navy; }\n\
         @keyframes fade { from { opacity: 0; } to { opacity: 1; } }\n\
         .title { animation: fade 1s; }\n",
    )?;
    fs::write(
        root.join("leaf-badge/leaf-badge.html"),
        "<span class=\"badge\">{{text}}</span>",
    )?;
    fs::write(
        root.join("leaf-badge/leaf-badge.css"),
        ".badge { color: crimson; padding: 4px 4px; }\n",
    )?;
    fs::write(
        root.join("shadow-chip/shadow-chip.html"),
        "<template shadowrootmode=\"open\"><b class=\"chip\">chip</b></template>",
    )?;
    fs::write(
        root.join("shadow-chip/shadow-chip.css"),
        ":host { display: inline-flex; } .chip { color: teal; }\n",
    )?;

    // 1. Default LightCssScope::Global leaves Light DOM CSS unwrapped.
    let global = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Style,
        minify: true,
        ..Default::default()
    })?;
    assert!(
        !global.protocol.components["parent-panel"]
            .css
            .contains("@scope"),
        "default Light DOM must remain global"
    );

    // 2. Opt-in LightCssScope::AtScope wraps Light components and survives Pass 2 minification.
    let scoped = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Style,
        light_css_scope: LightCssScope::AtScope,
        minify: true,
        ..Default::default()
    })?;
    let parent_css = &scoped.protocol.components["parent-panel"].css;
    assert!(
        parent_css.contains("@keyframes fade{"),
        "@keyframes must hoist outside @scope: {parent_css}"
    );
    assert!(
        parent_css.contains("@scope(parent-panel) to (leaf-badge,shadow-chip){"),
        "parent Light component must use donut @scope to exact child tags: {parent_css}"
    );
    assert!(
        parent_css.contains("padding:12px"),
        "Pass 2 minification must optimize rules inside @scope: {parent_css}"
    );

    let leaf_css = &scoped.protocol.components["leaf-badge"].css;
    assert_eq!(
        leaf_css, "@scope(leaf-badge){.badge{color:crimson;padding:4px}}",
        "leaf Light component must omit `to (...)`"
    );

    let shadow_css = &scoped.protocol.components["shadow-chip"].css;
    assert!(
        !shadow_css.contains("@scope"),
        "authored Shadow DOM component must not be wrapped in @scope: {shadow_css}"
    );

    // 3. Composes cleanly with --css-bundle in Link mode.
    let bundled = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Link,
        css_bundle: true,
        light_css_scope: LightCssScope::AtScope,
        minify: true,
        ..Default::default()
    })?;
    let combined_files: String = bundled
        .css_files
        .iter()
        .map(|(_, content)| content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined_files.contains("@scope(parent-panel) to (leaf-badge,shadow-chip){"),
        "bundled Link chunk must preserve parent @scope: {combined_files}"
    );
    assert!(
        combined_files.contains("@scope(leaf-badge){"),
        "bundled Link chunk must preserve leaf @scope: {combined_files}"
    );

    Ok(())
}
