// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Integration and differential parity tests for:
//! 1. `<template w-inline>` hostless fragments and `<template w-inline="host">`
//!    wrapper-preserving compile-time components with static `<slot>` /
//!    `<slot name="...">` projection, fallback slots, lexical scope isolation,
//!    and caller attribute/class/style/`@event`/`w-ref`/`key` passthrough.
//! 2. Light DOM `<template @event="{...}">` unwrapping into `TemplateMeta.re`
//!    host-root delegation + `$event` event-argument alias.
//! 3. `@event.capture` and `@event.passive` listener modifiers (compact bitflags
//!    with 0 extra bytes when omitted).
//! 4. Exact byte-for-byte SSR parity between Rust `webui-handler` and AOT JS
//!    SSR (`webui-codegen-js`).

#![allow(clippy::disallowed_methods)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use tempfile::TempDir;
use webui::{
    build, emit_js_ssr_from_protobuf, prepare_build, BuildOptions, CssStrategy, DomStrategy,
    JsSsrOptions, JsSsrPlugin, Plugin,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{Protocol, RenderOptions, ResponseWriter, WebUIHandler};

#[derive(Default)]
struct StringWriter(String);

impl ResponseWriter for StringWriter {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.0.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

fn create_app(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (rel, content) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    dir
}

fn light_options(app_dir: &Path) -> BuildOptions {
    BuildOptions {
        app_dir: app_dir.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Link,
        ..BuildOptions::default()
    }
}

fn render_rust_ssr(protocol_bytes: &[u8], state: &Value) -> String {
    let protocol = Protocol::from_protobuf(protocol_bytes).unwrap();
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut writer = StringWriter::default();
    let opts = RenderOptions::new("index.html", "/");
    handler
        .render(&protocol, state, &opts, &mut writer)
        .unwrap();
    writer.0
}

fn strip_webui_data(html: &str) -> String {
    let marker = r#"<script type="application/json" id="webui-data">"#;
    if let Some(start) = html.find(marker) {
        if let Some(end_rel) = html[start..].find("</script>") {
            let mut out = String::with_capacity(html.len());
            out.push_str(&html[..start]);
            out.push_str(&html[start + end_rel + "</script>".len()..]);
            return out;
        }
    }
    html.to_string()
}

fn extract_webui_data_json(html: &str) -> Value {
    let marker = r#"<script type="application/json" id="webui-data">"#;
    let start = html.find(marker).unwrap() + marker.len();
    let end = start + html[start..].find("</script>").unwrap();
    serde_json::from_str(&html[start..end]).unwrap()
}

#[test]
fn hostless_w_inline_fragment_projects_slots_isolates_scope_and_merges_attrs() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><toolbar-view></toolbar-view></body></html>",
        ),
        (
            "toolbar-view/toolbar-view.html",
            concat!(
                r#"<div class="toolbar">"#,
                r#"<ui-button variant="primary" type="submit" class="wide {{extraClass}}" style="min-width: 96px" aria-label="{{saveAria}}" ?disabled="{{busy}}" w-ref="{saveBtn}" @click="{onSave($event)}">"#,
                r#"<span slot="icon">{{iconGlyph}}</span>"#,
                r#"Save {{itemName}}"#,
                r#"</ui-button>"#,
                r#"<ui-button variant="ghost">"#,
                r#"</ui-button>"#,
                r#"</div>"#,
            ),
        ),
        (
            "toolbar-view/toolbar-view.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class ToolbarView extends WebUIElement {\n",
                "  @observable extraClass = '';\n",
                "  @observable saveAria = '';\n",
                "  @observable busy = false;\n",
                "  @observable iconGlyph = '';\n",
                "  @observable itemName = '';\n",
                "  // Deliberate same-named field on caller: must NEVER leak into omitted callee prop!\n",
                "  @observable badgeText = 'LEAKED_CALLER_PROP';\n",
                "  saveBtn!: HTMLButtonElement;\n",
                "  onSave(_e: Event): void {}\n",
                "}\n",
                "ToolbarView.define('toolbar-view');\n",
            ),
        ),
        (
            "ui-button/ui-button.html",
            concat!(
                "<template w-inline>",
                r#"<button type="button" class="ui-btn ui-btn--{{variant}}" style="cursor: pointer;" data-badge="{{badgeText}}">"#,
                r#"<span class="ui-btn__icon"><slot name="icon"><svg class="fallback-icon"></svg></slot></span>"#,
                r#"<span class="ui-btn__label"><slot>Default Label</slot></span>"#,
                r#"<if condition="badgeText"><em class="badge">{{badgeText}}</em></if>"#,
                "</button>",
                "</template>",
            ),
        ),
        ("ui-button/ui-button.css", ".ui-btn { display: inline-flex; }"),
    ]);

    let built = prepare_build(light_options(app.path()))
        .unwrap()
        .finish(Vec::new())
        .unwrap();

    // Zero standalone fragment or template metadata for `<ui-button>`!
    assert!(!built.protocol.fragments.contains_key("ui-button"));
    assert!(built.protocol.components["ui-button"]
        .template_json
        .is_empty());
    // Paired `.css` preserved in Document style closure!
    assert_eq!(
        built.protocol.style_closure("index.html").unwrap(),
        ["ui-button"]
    );

    let state = json!({
        "extraClass": "cta",
        "saveAria": "Save document",
        "busy": true,
        "iconGlyph": "★",
        "itemName": "Report",
        "badgeText": "LEAKED_CALLER_PROP"
    });
    let html = render_rust_ssr(&built.protocol_bytes, &state);
    let body_html = strip_webui_data(&html);

    // 1. Zero `<ui-button>` wrapper tags in rendered HTML!
    assert!(!body_html.contains("<ui-button"), "{body_html}");
    assert!(!body_html.contains("</ui-button>"), "{body_html}");
    // 2. Static default `type="button"` overridden by caller `type="submit"` on first button,
    //    preserved as `type="button"` on second button!
    assert!(body_html.contains(r#"type="submit""#), "{body_html}");
    assert!(body_html.contains(r#"type="button""#), "{body_html}");
    // 3. Merged `class` and `style`!
    assert!(
        body_html.contains(r#"class="ui-btn ui-btn--primary wide cta""#),
        "{body_html}"
    );
    assert!(
        body_html.contains(r#"style="cursor: pointer; min-width: 96px""#),
        "{body_html}"
    );
    // 4. Named slot + default slot projected in caller scope; second button uses both fallbacks!
    assert!(body_html.contains("★"), "{body_html}");
    assert!(body_html.contains("Save Report"), "{body_html}");
    assert!(
        body_html.contains(r#"<svg class="fallback-icon"></svg>"#),
        "{body_html}"
    );
    assert!(body_html.contains("Default Label"), "{body_html}");
    // 5. Strict lexical isolation: omitted `badgeText` prop on `<ui-button>` did NOT leak caller's `badgeText`!
    assert!(!body_html.contains("LEAKED_CALLER_PROP"), "{body_html}");
    assert!(!body_html.contains("data-badge="), "{body_html}");

    // 6. `#webui-data` carries 0 `ui-button` template entries and wires `w-ref` + `@click($event)` on `<button>`!
    let data = extract_webui_data_json(&html);
    assert!(data["templates"].get("ui-button").is_none());
    let toolbar_meta = &data["templates"]["toolbar-view"];
    let toolbar_json = serde_json::to_string(toolbar_meta).unwrap();
    assert!(
        toolbar_json.contains(r#""rf":[["saveBtn","#),
        "{toolbar_json}"
    );
    assert!(
        toolbar_json.contains(r#""eg":[["click",[["onSave",[["e"]],"#),
        "{toolbar_json}"
    );
}

#[test]
fn w_inline_multi_root_explicit_w_attrs_and_host_mode_slots() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><form-shell></form-shell></body></html>",
        ),
        (
            "form-shell/form-shell.html",
            concat!(
                r#"<ui-card class="elevated" data-card="main">"#,
                r#"<template slot="header"><h2>Account</h2><span>Settings</span></template>"#,
                r#"<ui-field label="Email" type="email" placeholder="you@example.com" :value="{{email}}" @input.passive="{onInput($event)}" w-ref="{emailInput}"></ui-field>"#,
                r#"</ui-card>"#,
            ),
        ),
        (
            "form-shell/form-shell.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class FormShell extends WebUIElement {\n",
                "  @observable email = '';\n",
                "  emailInput!: HTMLInputElement;\n",
                "  onInput(_e: Event): void {}\n",
                "}\n",
                "FormShell.define('form-shell');\n",
            ),
        ),
        (
            "ui-card/ui-card.html",
            concat!(
                r#"<template w-inline="host">"#,
                r#"<header class="card-hd"><slot name="header"></slot></header>"#,
                r#"<section class="card-bd"><slot></slot></section>"#,
                "</template>",
            ),
        ),
        ("ui-card/ui-card.css", "ui-card { display: block; }"),
        (
            "ui-field/ui-field.html",
            concat!(
                "<template w-inline>",
                r#"<label class="field-lbl">{{label}}</label>"#,
                r#"<input class="field-inp" type="text" w-attrs />"#,
                "</template>",
            ),
        ),
    ]);

    let built = build(light_options(app.path())).unwrap();
    assert!(!built.protocol.fragments.contains_key("ui-card"));
    assert!(!built.protocol.fragments.contains_key("ui-field"));

    let html = render_rust_ssr(
        &built.protocol_bytes,
        &json!({ "email": "ada@example.com" }),
    );
    let body = strip_webui_data(&html);

    // `w-inline="host"` preserves `<ui-card class="elevated" data-card="main">` without custom element registration!
    assert!(
        body.contains(r#"<ui-card class="elevated" data-card="main">"#),
        "{body}"
    );
    // `<template slot="header">` unwrapped cleanly into `<header class="card-hd">`!
    assert!(
        body.contains(r#"<header class="card-hd"><h2>Account</h2><span>Settings</span></header>"#),
        "{body}"
    );
    // `w-attrs` routed `type="email"`, `placeholder`, `:value`, `@input.passive`, and `w-ref` onto `<input>`!
    assert!(
        body.contains(r#"<label class="field-lbl">Email</label>"#),
        "{body}"
    );
    assert!(body.contains(r#"type="email""#), "{body}");
    assert!(body.contains(r#"value="ada@example.com""#), "{body}");
    assert!(!body.contains("w-attrs"), "{body}");

    let data = extract_webui_data_json(&html);
    let meta_str = serde_json::to_string(&data["templates"]["form-shell"]).unwrap();
    // `@input.passive` emitted flag `2` on `eg`!
    assert!(
        meta_str.contains(r#""eg":[["input",[["onInput",[["e"]],"#) && meta_str.contains("]],2]]"),
        "{meta_str}"
    );
}

#[test]
fn light_dom_root_template_events_unwrap_into_host_re_with_modifiers() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><row-list></row-list></body></html>",
        ),
        (
            "row-list/row-list.html",
            concat!(
                r#"<template @click="{handleRowClick($event)}" @focus.capture="{handleFocus($event)}" @wheel.passive="{handleWheel()}" @scroll.capture.passive="{handleScroll($event)}">"#,
                r#"<ul class="rows"><for each="item in items"><li data-id="{{item.id}}">{{item.label}}</li></for></ul>"#,
                "</template>",
            ),
        ),
        (
            "row-list/row-list.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class RowList extends WebUIElement {\n",
                "  @observable items = [];\n",
                "  handleRowClick(_e: Event): void {}\n",
                "  handleFocus(_e: Event): void {}\n",
                "  handleWheel(): void {}\n",
                "  handleScroll(_e: Event): void {}\n",
                "}\n",
                "RowList.define('row-list');\n",
            ),
        ),
    ]);

    let built = build(light_options(app.path())).unwrap();
    let rows: Vec<Value> = (0..200)
        .map(|i| json!({ "id": i, "label": format!("Row {i}") }))
        .collect();
    let html = render_rust_ssr(&built.protocol_bytes, &json!({ "items": rows }));
    let body = strip_webui_data(&html);

    // 1. Root `<template @click=...>` was UNWRAPPED in Light DOM — zero inert `<template>` tags!
    assert!(!body.contains("<template"), "{body}");
    assert!(
        !body.contains("data-ev="),
        "0 per-row event markers: {body}"
    );
    assert!(body.contains(r#"<li data-id="199">Row 199</li>"#));

    // 2. `TemplateMeta.re` carries all 4 host-root listeners with 0 extra bytes when flags == 0,
    //    and exact bitflags 1 (.capture), 2 (.passive), 3 (.capture.passive)!
    let data = extract_webui_data_json(&html);
    let re = &data["templates"]["row-list"]["re"];
    assert_eq!(
        *re,
        json!([
            ["click", "handleRowClick", [["e"]]],
            ["focus", "handleFocus", [["e"]], 1],
            ["wheel", "handleWheel", [], 2],
            ["scroll", "handleScroll", [["e"]], 3]
        ])
    );
    // Zero element-level `eg` groups!
    assert!(data["templates"]["row-list"].get("eg").is_none());
}

#[test]
fn rust_and_aot_js_ssr_produce_byte_identical_output_for_fragments_and_root_events() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><feed-view></feed-view></body></html>",
        ),
        (
            "feed-view/feed-view.html",
            concat!(
                r#"<template @click="{onItemClick($event)}">"#,
                r#"<section class="feed"><for each="post in posts">"#,
                r#"<ui-pill tone="{{post.tone}}" class="post-pill">{{post.title}}</ui-pill>"#,
                r#"</for></section></template>"#,
            ),
        ),
        (
            "feed-view/feed-view.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class FeedView extends WebUIElement {\n",
                "  @observable posts = [];\n",
                "  onItemClick(_e: Event): void {}\n",
                "}\n",
                "FeedView.define('feed-view');\n",
            ),
        ),
        (
            "ui-pill/ui-pill.html",
            r#"<template w-inline><span class="pill pill--{{tone}}"><slot>Untitled</slot></span></template>"#,
        ),
        ("ui-pill/ui-pill.css", ".pill { border-radius: 999px; }"),
    ]);

    let built = build(BuildOptions {
        css: CssStrategy::Style,
        ..light_options(app.path())
    })
    .unwrap();

    let js_code = emit_js_ssr_from_protobuf(
        &built.protocol_bytes,
        &JsSsrOptions {
            plugin: JsSsrPlugin::WebUI,
            default_entry: "index.html".into(),
        },
    )
    .unwrap();
    let mjs_path = app.path().join("protocol.ssr.mjs");
    fs::write(&mjs_path, js_code).unwrap();

    let state = json!({
        "posts": [
            { "tone": "info", "title": "First" },
            { "tone": "warn", "title": "Second <escaped>" }
        ]
    });
    let rust_html = render_rust_ssr(&built.protocol_bytes, &state);

    let runner = app.path().join("run.mjs");
    fs::write(
        &runner,
        format!(
            "import {{ render }} from './protocol.ssr.mjs';\nprocess.stdout.write(render({}, {{ entry: 'index.html', requestPath: '/' }}));\n",
            serde_json::to_string(&state).unwrap()
        ),
    )
    .unwrap();
    let out = Command::new("node")
        .arg(&runner)
        .current_dir(app.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let js_html = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        rust_html, js_html,
        "Rust SSR and AOT JS SSR must match byte-for-byte"
    );
}

#[test]
fn structured_diagnostics_reject_invalid_modifiers_slots_and_fragments() {
    // 1. Invalid event modifier with typo suggestion (`@click.captur` -> `.capture`)
    let bad_mod = create_app(&[
        ("index.html", "<x-btn></x-btn>"),
        (
            "x-btn/x-btn.html",
            r#"<button @click.captur="{go()}">Go</button>"#,
        ),
        ("x-btn/x-btn.ts", "export {};"),
    ]);
    let err = build(light_options(bad_mod.path())).unwrap_err();
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected template diagnostic: {err}");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::INVALID_EVENT_MODIFIER)
    );
    assert!(diag.help_text().unwrap().contains(".capture"));

    // 2. Mixed HTML attr + root `@click` on `<template>` -> `invalid-root-template-attribute`
    let bad_root = create_app(&[
        ("index.html", "<x-list></x-list>"),
        (
            "x-list/x-list.html",
            r#"<template data-kind="inert" @click="{go()}"><div>Body</div></template>"#,
        ),
        ("x-list/x-list.ts", "export {};"),
    ]);
    let err = build(light_options(bad_root.path())).unwrap_err();
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected template diagnostic: {err}");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::INVALID_ROOT_TEMPLATE_ATTRIBUTE)
    );

    // 3. Unknown named slot with typo suggestion (`slot="headr"` -> `slot="header"`)
    let bad_slot = create_app(&[
        ("index.html", "<x-page></x-page>"),
        (
            "x-page/x-page.html",
            r#"<ui-box><span slot="headr">Title</span></ui-box>"#,
        ),
        (
            "ui-box/ui-box.html",
            r#"<template w-inline><div><slot name="header"></slot><slot></slot></div></template>"#,
        ),
    ]);
    let err = build(light_options(bad_slot.path())).unwrap_err();
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected template diagnostic: {err}");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::UNKNOWN_SLOT_NAME)
    );
    assert!(diag.help_text().unwrap().contains("header"));

    // 4. `<template w-inline>` with a `.ts` script -> `inline-fragment-with-script`
    let bad_script = create_app(&[
        ("index.html", "<ui-chip></ui-chip>"),
        (
            "ui-chip/ui-chip.html",
            "<template w-inline><span>Chip</span></template>",
        ),
        ("ui-chip/ui-chip.ts", "export {};"),
    ]);
    let err = build(light_options(bad_script.path())).unwrap_err();
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected template diagnostic: {err}");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::INLINE_FRAGMENT_WITH_SCRIPT)
    );

    // 5. Multi-root `<template w-inline>` without `w-attrs` receiving passthrough attr -> `ambiguous-fragment-attr-target`
    let bad_multi = create_app(&[
        ("index.html", r#"<ui-pair data-extra="1"></ui-pair>"#),
        (
            "ui-pair/ui-pair.html",
            "<template w-inline><dt>Key</dt><dd>Val</dd></template>",
        ),
    ]);
    let err = build(light_options(bad_multi.path())).unwrap_err();
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected template diagnostic: {err}");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::AMBIGUOUS_FRAGMENT_ATTR_TARGET)
    );
}
