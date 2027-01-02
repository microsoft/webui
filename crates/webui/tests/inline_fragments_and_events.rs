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
    build, emit_js_ssr_from_bytes, prepare_build, BuildOptions, CssStrategy, DomStrategy,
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
    let protocol = Protocol::from_bytes(protocol_bytes).unwrap();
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

fn component_meta(built: &webui::BuildResult, tag: &str) -> Value {
    serde_json::from_str(
        built
            .component_template_json(tag)
            .expect("build-time template artifact"),
    )
    .unwrap()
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
    assert!(!built.protocol.components["ui-button"].has_client_template);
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

    // 6. `#webui-data` carries 0 interpreted `templates`, and `toolbar-view` protocol metadata wires `w-ref` + `@click($event)` on `<button>`!
    let data = extract_webui_data_json(&html);
    assert!(data.get("templates").is_none());
    let toolbar_meta = component_meta(&built, "toolbar-view");
    let toolbar_json = serde_json::to_string(&toolbar_meta).unwrap();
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
    assert!(data.get("templates").is_none());
    let meta_str = built
        .component_template_json("form-shell")
        .expect("build-time template artifact");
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
    assert!(data.get("templates").is_none());
    let row_list_meta = component_meta(&built, "row-list");
    let re = &row_list_meta["re"];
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
    assert!(row_list_meta.get("eg").is_none());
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

    let js_code = emit_js_ssr_from_bytes(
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

#[test]
fn review_regressions_escaping_conditions_events_capture_and_budgets() {
    // 1. Mixed-quote style merging escapes quotes without truncating attribute
    // 2. Mixed prop escapes quotes in attrs & HTML tags in text
    // 3. Static numeric/boolean predicate folding matches webui-expressions
    // 4. Inner fragment @event args rewrite callee props & isolate omitted props to null
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><test-host></test-host></body></html>",
        ),
        (
            "test-host/test-host.html",
            concat!(
                r#"<ui-box style='background-image: url("hero.png")' label='Say "<b>{{who}}</b>"' count="20" itemid="{{row.id}}"></ui-box>"#,
            ),
        ),
        (
            "test-host/test-host.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class TestHost extends WebUIElement {\n",
                "  @observable who = 'Ada';\n",
                "  @observable row = { id: 'r-9' };\n",
                "  @observable secret = 'NO_LEAK';\n",
                "  select(_a: unknown, _b: unknown): void {}\n",
                "}\n",
                "TestHost.define('test-host');\n",
            ),
        ),
        (
            "ui-box/ui-box.html",
            concat!(
                "<template w-inline>",
                r#"<div style="display: block" title="{{label}}" @click="{select(itemid, secret)}">"#,
                r#"<span class="txt">{{label}}</span>"#,
                r#"<if condition="count > 10"><em class="gt">big</em></if>"#,
                r#"<if condition="count != 20"><em class="ne">str-ne-int</em></if>"#,
                "</div>",
                "</template>",
            ),
        ),
    ]);

    let built = build(light_options(app.path())).unwrap();
    let html = render_rust_ssr(
        &built.protocol_bytes,
        &json!({ "who": "Ada", "row": { "id": "r-9" }, "secret": "NO_LEAK" }),
    );
    let body = strip_webui_data(&html);
    assert!(
        body.contains(r#"style="display: block; background-image: url(&quot;hero.png&quot;)""#),
        "merged style must escape quotes: {body}"
    );
    assert!(
        body.contains(r#"title="Say &quot;&lt;b&gt;Ada&lt;&#x2F;b&gt;&quot;""#),
        "mixed prop in attr must escape quotes/tags: {body}"
    );
    assert!(
        body.contains(r#"<span class="txt">Say "&lt;b&gt;Ada&lt;/b&gt;"</span>"#),
        "mixed prop in text must escape HTML tags: {body}"
    );
    assert!(
        body.contains(r#"<em class="gt">big</em>"#),
        "20 > 10 must be true: {body}"
    );
    assert!(
        body.contains(r#"<em class="ne">str-ne-int</em>"#),
        "\"20\" != 20 must be true per json_equals: {body}"
    );
    let data = extract_webui_data_json(&html);
    assert!(data.get("templates").is_none());
    let eg = serde_json::to_string(&component_meta(&built, "test-host")["eg"]).unwrap();
    assert!(
        eg.contains(r#"["select",[["p","row.id"],["z"]],"#),
        "inner @event args must rewrite itemid->row.id and isolate omitted secret->null: {eg}"
    );

    let assert_template_code = |res: Result<webui::BuildResult, webui::WebUIError>, code: &str| {
        let err = res.expect_err("expected template error");
        match err {
            webui::WebUIError::Parse {
                source: webui_parser::ParserError::Template(diag),
                ..
            } => assert_eq!(
                diag.error_code(),
                Some(code),
                "unexpected diagnostic: {diag}"
            ),
            other => panic!("expected ParserError::Template({code}), got: {other}"),
        }
    };

    // 5. Pure-dynamic mixed template in `<if condition="label">` is rejected
    let bad_mixed_cond = create_app(&[
        ("index.html", "<x-host></x-host>"),
        ("x-host.html", r#"<ui-cond label="{{a}}{{b}}"></ui-cond>"#),
        (
            "ui-cond.html",
            r#"<template w-inline><if condition="label"><span>ok</span></if></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(bad_mixed_cond.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 6. `<for virtual-count>` and `<if lazy>` inside `<template w-inline>` are rejected
    let bad_for = create_app(&[
        ("index.html", "<x-host></x-host>"),
        ("x-host.html", r#"<ui-list :items="{{items}}"></ui-list>"#),
        (
            "ui-list.html",
            r#"<template w-inline><for each="x in items" virtual-row-size="40"><li>{{x}}</li></for></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(bad_for.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    let bad_lazy_if = create_app(&[
        ("index.html", "<x-host></x-host>"),
        ("x-host.html", r#"<ui-gate :open="{{open}}"></ui-gate>"#),
        (
            "ui-gate.html",
            r#"<template w-inline><if condition="open" lazy="intent"><span>hi</span></if></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(bad_lazy_if.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 7. Alpha-capture check catches mixed prop & passthrough attrs colliding with fragment `<for>` var
    let bad_capture = create_app(&[
        ("index.html", "<x-host></x-host>"),
        (
            "x-host.html",
            r#"<ui-loop :xs="{{rows}}" label="Hi {{item.name}}"></ui-loop>"#,
        ),
        (
            "ui-loop.html",
            r#"<template w-inline><for each="item in xs"><span>{{label}}</span></for></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(bad_capture.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 8. Deeply nested fragment calls (>32) fail cleanly without stack overflow
    let mut nested = String::from("leaf");
    for _ in 0..40 {
        nested = format!("<ui-wrap>{nested}</ui-wrap>");
    }
    let deep_app = create_app(&[
        ("index.html", &nested),
        (
            "ui-wrap.html",
            "<template w-inline><div><slot></slot></div></template>",
        ),
    ]);
    assert_template_code(
        build(light_options(deep_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 9. Untouched >256 KiB template mentioning fragment name in plain text builds cleanly
    let mut big_page = String::with_capacity(270 * 1024);
    big_page.push_str("<!doctype html><html><body><p>Mentions ui-wrap in prose: ");
    for _ in 0..270_000 {
        big_page.push('a');
    }
    big_page.push_str("</p></body></html>");
    let big_app = create_app(&[
        ("index.html", &big_page),
        (
            "ui-wrap.html",
            "<template w-inline><div><slot></slot></div></template>",
        ),
    ]);
    assert!(build(light_options(big_app.path())).is_ok());
}

#[test]
fn review_regressions_css_cascade_event_order_and_ownership() {
    // 1. CSS cascade order: outer fragment CSS -> inner fragment before slot CSS -> slotted child fragment CSS,
    //    plus text-leading nested fragment CSS, plus `#762` leaf preceding a CSS-bearing `w-inline` fragment!
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><cascade-host></cascade-host></body></html>",
        ),
        (
            "cascade-host/cascade-host.html",
            "<plain-leaf></plain-leaf><outer-shell><slot-child></slot-child></outer-shell>",
        ),
        ("plain-leaf/plain-leaf.html", "<span>Leaf content that shifts offsets significantly</span>"),
        ("plain-leaf/plain-leaf.css", "plain-leaf { color: red; }"),
        (
            "outer-shell/outer-shell.html",
            "<template w-inline><section><before-slot></before-slot><div class=\"body\"><slot></slot></div></section></template>",
        ),
        ("outer-shell/outer-shell.css", "section { display: block; }"),
        (
            "before-slot/before-slot.html",
            "<template w-inline>Leading text <b>before</b></template>",
        ),
        ("before-slot/before-slot.css", "b { font-weight: 700; }"),
        (
            "slot-child/slot-child.html",
            "<template w-inline><i>slotted</i></template>",
        ),
        ("slot-child/slot-child.css", "i { font-style: italic; }"),
    ]);

    let built = build(light_options(app.path())).unwrap();
    assert_eq!(
        built.protocol.style_closure("index.html").unwrap(),
        ["plain-leaf", "outer-shell", "before-slot", "slot-child"],
        "CSS cascade order must preserve leaf -> outer -> text-leading inner -> slotted child"
    );

    // 2. Event listener registration order preserved on same element across different flags!
    let ev_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><ev-order></ev-order></body></html>",
        ),
        (
            "ev-order/ev-order.html",
            r#"<div><a @click.passive="{early()}">A</a><button @click="{first()}" @click.passive="{second()}">B</button></div>"#,
        ),
        (
            "ev-order/ev-order.ts",
            "import { WebUIElement } from '@microsoft/webui-framework';\nexport class EvOrder extends WebUIElement { early(){} first(){} second(){} }\nEvOrder.define('ev-order');\n",
        ),
    ]);
    let ev_built = build(light_options(ev_app.path())).unwrap();
    let ev_html = render_rust_ssr(&ev_built.protocol_bytes, &json!({}));
    let ev_data = extract_webui_data_json(&ev_html);
    assert!(ev_data.get("templates").is_none());
    let ev_order_meta = component_meta(&ev_built, "ev-order");
    let groups = ev_order_meta["eg"].as_array().unwrap();
    let first_pos = groups
        .iter()
        .position(|g| serde_json::to_string(g).unwrap().contains("first"))
        .unwrap();
    let second_pos = groups
        .iter()
        .position(|g| serde_json::to_string(g).unwrap().contains("second"))
        .unwrap();
    assert!(
        first_pos < second_pos,
        "source event registration order on same element must be preserved: {groups:?}"
    );

    // 3. One-shot `build()` rejects `<template w-inline>` when a non-sibling `.cjs` function registers it
    let cjs_app = create_app(&[
        ("index.html", "<ui-chip></ui-chip>"),
        (
            "ui-chip/ui-chip.html",
            "<template w-inline><span>Chip</span></template>",
        ),
        (
            "register.cjs",
            "function init() { Chip.define('ui-chip'); }\ninit();\n",
        ),
    ]);
    let err = build(light_options(cjs_app.path())).unwrap_err();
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

    // 4. `prepare_build()` late-manifest collision replans from retained snapshot even if HTML changes on disk!
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };
    let late_root = TempDir::new().unwrap();
    let app_dir = late_root.path().join("web");
    fs::create_dir_all(app_dir.join("page-host")).unwrap();
    fs::create_dir_all(app_dir.join("shared-leaf")).unwrap();
    fs::write(
        app_dir.join("index.html"),
        "<!doctype html><html><head></head><body><page-host></page-host></body></html>",
    )
    .unwrap();
    fs::write(
        app_dir.join("page-host/page-host.html"),
        r#"<main><shared-leaf label="{{title}}"></shared-leaf></main>"#,
    )
    .unwrap();
    fs::write(
        app_dir.join("shared-leaf/shared-leaf.html"),
        r#"<span class="orig">{{label}}</span>"#,
    )
    .unwrap();
    let ext_ts = b"export {};";
    let out_js = b"bundle-bytes";
    fs::write(late_root.path().join("ext.ts"), ext_ts).unwrap();
    fs::write(late_root.path().join("out.js"), out_js).unwrap();

    // Control finish with no late manifest proves `shared-leaf` was inlined at prepare_build().
    let control = prepare_build(light_options(&app_dir))
        .unwrap()
        .finish(Vec::new())
        .unwrap();
    assert!(
        !control.protocol.fragments.contains_key("shared-leaf"),
        "shared-leaf must be inlined at prepare_build() before late manifest collision"
    );

    let prepared = prepare_build(light_options(&app_dir)).unwrap();
    // Mutate HTML on disk AFTER prepare_build() — finish() must use the retained snapshot!
    fs::remove_file(app_dir.join("shared-leaf/shared-leaf.html")).unwrap();

    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.1".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "test".to_string(),
            bundler: "test@1".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: sha(b"analysis"),
        build_id: String::new(),
        inputs: std::collections::BTreeMap::from([("ext.ts".to_string(), sha(ext_ts))]),
        outputs: std::collections::BTreeMap::from([("out.js".to_string(), sha(out_js))]),
        components: std::collections::BTreeMap::from([(
            "shared-leaf".to_string(),
            ProjectionComponent {
                module: "ext.ts".to_string(),
                outputs: vec!["out.js".to_string()],
                hydration_keys: vec!["label".to_string()],
                navigation_keys: vec!["label".to_string()],
                attr_properties: std::collections::BTreeMap::new(),
            },
        )]),
        entry_closures: std::collections::BTreeMap::new(),
    };
    manifest.build_id = manifest.compute_build_id();
    let finished = prepared
        .finish(vec![webui::ProjectionManifestSource::Inline {
            manifest_path: late_root.path().join("projection.json"),
            json: serde_json::to_string(&manifest).unwrap(),
        }])
        .unwrap();
    assert!(finished.protocol.fragments.contains_key("shared-leaf"));
    assert_eq!(
        finished.protocol.components["shared-leaf"].hydration_keys,
        vec!["label".to_string()]
    );
    let rendered = render_rust_ssr(&finished.protocol_bytes, &json!({ "title": "Kept" }));
    assert!(rendered.contains(r#"<span class="orig">Kept</span>"#));
}

#[test]
fn round2_regressions_fragments_slots_events_styles_and_ownership() {
    let assert_template_code = |res: Result<webui::BuildResult, webui::WebUIError>, code: &str| {
        let err = res.expect_err("expected template error");
        match err {
            webui::WebUIError::Parse {
                source: webui_parser::ParserError::Template(diag),
                ..
            } => {
                assert_eq!(
                    diag.error_code(),
                    Some(code),
                    "unexpected diagnostic: {diag}"
                );
                diag
            }
            other => panic!("expected ParserError::Template({code}), got: {other}"),
        }
    };

    // 1. Incremental size budget rejects huge repeated static prop before OOM allocation
    let big_prop = "x".repeat(64 * 1024);
    let repeated_refs = "{{p}}".repeat(20);
    let budget_app = create_app(&[
        ("index.html", "<b-host></b-host>"),
        (
            "b-host.html",
            &format!(r#"<big-frag p="{big_prop}"></big-frag>"#),
        ),
        (
            "big-frag.html",
            &format!("<template w-inline><div>{repeated_refs}</div></template>"),
        ),
    ]);
    assert_template_code(
        build(light_options(budget_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 2. Compound condition `fallible_pred || static_true` fails closed instead of changing missing-value semantics
    let compound_app = create_app(&[
        ("index.html", "<c-host></c-host>"),
        (
            "c-host.html",
            r#"<cmp-frag :n="{{n}}" always="true"></cmp-frag>"#,
        ),
        (
            "cmp-frag.html",
            r#"<template w-inline><if condition="n > 5 || always"><span>yes</span></if></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(compound_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 3. Nested `<template @click><template><span>inert</span></template></template>` preserves inner `<template>` in SSR and client `h`
    let nested_tpl_app = create_app(&[
        ("index.html", "<!doctype html><html><body><nest-host></nest-host></body></html>"),
        (
            "nest-host/nest-host.html",
            r#"<template @click="{go($event)}"><template><span>inert</span></template></template>"#,
        ),
        (
            "nest-host/nest-host.ts",
            "export class NestHost extends WebUIElement { go() {} }\nNestHost.define('nest-host');\n",
        ),
    ]);
    let mut nested_opts = light_options(nested_tpl_app.path());
    nested_opts.keep_client_templates = true;
    let nested_built = build(nested_opts).unwrap();
    let nested_html = render_rust_ssr(&nested_built.protocol_bytes, &json!({}));
    let nested_body = strip_webui_data(&nested_html);
    assert!(
        nested_body.contains("<template><span>inert</span></template>"),
        "{nested_body}"
    );
    let nested_data = extract_webui_data_json(&nested_html);
    assert!(nested_data.get("templates").is_none());
    let nest_meta = component_meta(&nested_built, "nest-host");
    assert_eq!(
        nest_meta["h"].as_str(),
        Some("<template><span>inert</span></template>")
    );
    assert!(nest_meta["re"].as_array().is_some_and(|a| !a.is_empty()));

    // 4. Case-insensitive `<template W-INLINE>`, multi-root slotted child fragment, static-vs-static predicate,
    //    escaped literal braces (`&#123;&#123;secret&#125;&#125;`), event-arg quote/amp/backslash round-trip,
    //    and empty-body CSS-bearing `w-inline` fragment inside `<div>` and `<if>`!
    let combo_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><combo-host></combo-host></body></html>",
        ),
        (
            "combo-host/combo-host.html",
            concat!(
                r#"<outer-card><multi-badge slot="header"></multi-badge>"#,
                r#"<eq-frag left="same" right="same"></eq-frag>"#,
                r#"<eq-frag left="a" right="b"></eq-frag>"#,
                r#"<brace-frag label="&#123;&#123;secret&#125;&#125;"></brace-frag>"#,
                r#"<ev-frag label='Say "Hi" &amp; \bye'></ev-frag>"#,
                r#"<div><empty-css></empty-css></div>"#,
                r#"<if condition="showExtra"><if-css></if-css></if>"#,
                r#"</outer-card>"#,
            ),
        ),
        (
            "combo-host/combo-host.ts",
            "export class ComboHost extends WebUIElement { choose(_v: string) {} }\nComboHost.define('combo-host');\n",
        ),
        (
            "outer-card/outer-card.html",
            r#"<template W-INLINE><section><header><slot name="header"></slot></header><div><slot></slot></div></section></template>"#,
        ),
        (
            "multi-badge/multi-badge.html",
            "<template w-inline><b>One</b><i>Two</i></template>",
        ),
        (
            "eq-frag/eq-frag.html",
            r#"<template w-inline><if condition="left == right"><em class="eq">matched</em></if></template>"#,
        ),
        (
            "brace-frag/brace-frag.html",
            r#"<template w-inline><code class="lit">{{label}}</code></template>"#,
        ),
        (
            "ev-frag/ev-frag.html",
            r#"<template w-inline><button @click="{choose(label)}">Run</button></template>"#,
        ),
        ("empty-css/empty-css.html", "<template w-inline></template>"),
        ("empty-css/empty-css.css", ".empty-hit { color: red; }"),
        ("if-css/if-css.html", "<template w-inline></template>"),
        ("if-css/if-css.css", ".if-hit { color: blue; }"),
    ]);
    let combo_built = build(light_options(combo_app.path())).unwrap();
    let combo_html = render_rust_ssr(
        &combo_built.protocol_bytes,
        &json!({ "secret": "LEAKED", "showExtra": true }),
    );
    let combo_body = strip_webui_data(&combo_html);
    assert!(
        combo_body.contains("<header><b>One</b><i>Two</i></header>"),
        "{combo_body}"
    );
    assert_eq!(
        combo_body.matches(r#"<em class="eq">matched</em>"#).count(),
        1,
        "{combo_body}"
    );
    assert!(
        !combo_body.contains("LEAKED"),
        "decoded literal braces must never become a binding: {combo_body}"
    );
    assert!(
        combo_body.contains(r#"<code class="lit">&#123;{secret}}</code>"#),
        "{combo_body}"
    );
    assert!(
        combo_html.contains("empty-css"),
        "empty-body CSS fragment must keep its stylesheet: {combo_html}"
    );
    assert!(
        combo_html.contains("if-css"),
        "empty-body CSS fragment inside <if> must keep its stylesheet: {combo_html}"
    );
    let combo_data = extract_webui_data_json(&combo_html);
    assert!(combo_data.get("templates").is_none());
    let combo_meta = component_meta(&combo_built, "combo-host");
    let combo_eg = &combo_meta["eg"];
    assert_eq!(
        combo_eg[0][1][0][1][0],
        json!(["s", r#"Say "Hi" & \bye"#]),
        "static prop string in @event arg must round-trip quotes, &, and backslash: {combo_eg}"
    );

    // 5. Slot call-site diagnostic maps back to authored line number past leading comments and `<template @click>`
    let diag_app = create_app(&[
        ("index.html", "<d-host></d-host>"),
        (
            "d-host/d-host.html",
            "<!-- line 1 comment -->\n<!-- line 2 comment -->\n<template @click=\"{go()}\">\n  <slot-card><span slot=\"hdr\">Bad</span></slot-card>\n</template>\n",
        ),
        (
            "slot-card/slot-card.html",
            r#"<template w-inline><div><slot name="header"></slot><slot></slot></div></template>"#,
        ),
    ]);
    let diag = assert_template_code(
        build(light_options(diag_app.path())),
        webui_parser::codes::UNKNOWN_SLOT_NAME,
    );
    let diag_text = diag.to_string();
    assert!(
        diag_text.contains(":4:"),
        "unknown-slot-name diagnostic should point at authored line 4: {diag_text}"
    );

    // 6. Dynamic `.define(TAG)` fails closed for BOTH one-shot leaf inlining and `<template w-inline>` (no manifest)
    let dyn_leaf_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><p-host></p-host></body></html>",
        ),
        (
            "p-host/p-host.html",
            r#"<dyn-leaf label="{{v}}"></dyn-leaf>"#,
        ),
        ("dyn-leaf/dyn-leaf.html", "<span>{{label}}</span>"),
        (
            "register.ts",
            "const TAG = 'dyn-leaf'; DynLeaf.define(TAG);\n",
        ),
    ]);
    let dyn_leaf_built = build(light_options(dyn_leaf_app.path())).unwrap();
    assert!(
        dyn_leaf_built.protocol.fragments.contains_key("dyn-leaf"),
        "dynamic `.define(TAG)` must disable leaf inlining fail-closed even in one-shot build()"
    );

    let dyn_frag_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><p-host></p-host></body></html>",
        ),
        ("p-host/p-host.html", "<dyn-frag></dyn-frag>"),
        (
            "dyn-frag/dyn-frag.html",
            "<template w-inline><span>x</span></template>",
        ),
        (
            "register.ts",
            "const TAG = 'dyn-frag'; DynFrag.define(TAG);\n",
        ),
    ]);
    assert!(
        matches!(
            build(light_options(dyn_frag_app.path())),
            Err(webui::WebUIError::InvalidBuildOptions(_))
        ),
        "dynamic `.define(TAG)` without projection manifest must reject unverified `<template w-inline>`"
    );

    // 7. Late-manifest collision replanning preserves originally scanned local `.define('local-leaf')`
    //    AND fails closed when dematerialization widens `__WEBUI_FEATURES__`!
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };
    let retain_root = TempDir::new().unwrap();
    let app_dir = retain_root.path().join("web");
    fs::create_dir_all(app_dir.join("p-host")).unwrap();
    fs::create_dir_all(app_dir.join("local-leaf")).unwrap();
    fs::create_dir_all(app_dir.join("ext-leaf")).unwrap();
    fs::write(
        app_dir.join("index.html"),
        "<!doctype html><html><body><p-host></p-host></body></html>",
    )
    .unwrap();
    fs::write(
        app_dir.join("p-host/p-host.html"),
        r#"<main><local-leaf label="{{a}}"></local-leaf><ext-leaf label="{{b}}"></ext-leaf></main>"#,
    )
    .unwrap();
    fs::write(
        app_dir.join("local-leaf/local-leaf.html"),
        "<em>{{label}}</em>",
    )
    .unwrap();
    fs::write(app_dir.join("ext-leaf/ext-leaf.html"), "<b>{{label}}</b>").unwrap();
    fs::write(
        app_dir.join("shared.ts"),
        "LocalLeaf.define('local-leaf');\n",
    )
    .unwrap();
    let ext_ts = b"export {};";
    let out_js = b"bundle";
    fs::write(retain_root.path().join("ext.ts"), ext_ts).unwrap();
    fs::write(retain_root.path().join("out.js"), out_js).unwrap();

    let prepared = prepare_build(light_options(&app_dir)).unwrap();
    // Delete shared.ts on disk before finish() to prove retained scanned tags are preserved!
    fs::remove_file(app_dir.join("shared.ts")).unwrap();
    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.1".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "test".to_string(),
            bundler: "test@1".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: sha(b"analysis"),
        build_id: String::new(),
        inputs: std::collections::BTreeMap::from([("ext.ts".to_string(), sha(ext_ts))]),
        outputs: std::collections::BTreeMap::from([("out.js".to_string(), sha(out_js))]),
        components: std::collections::BTreeMap::from([(
            "ext-leaf".to_string(),
            ProjectionComponent {
                module: "ext.ts".to_string(),
                outputs: vec!["out.js".to_string()],
                hydration_keys: Vec::new(),
                navigation_keys: Vec::new(),
                attr_properties: std::collections::BTreeMap::new(),
            },
        )]),
        entry_closures: std::collections::BTreeMap::new(),
    };
    manifest.build_id = manifest.compute_build_id();
    let finished = prepared
        .finish(vec![webui::ProjectionManifestSource::Inline {
            manifest_path: retain_root.path().join("projection.json"),
            json: serde_json::to_string(&manifest).unwrap(),
        }])
        .unwrap();
    assert!(finished.protocol.fragments.contains_key("ext-leaf"));
    assert!(
        finished.protocol.fragments.contains_key("local-leaf"),
        "replanning on late collision must preserve originally scanned local `.define('local-leaf')`"
    );

    // 8. Late-manifest collision that widens `__WEBUI_FEATURES__` (adds `FEATURE_CONDITIONS`) fails closed!
    let widen_root = TempDir::new().unwrap();
    let w_dir = widen_root.path().join("web");
    fs::create_dir_all(w_dir.join("p-host")).unwrap();
    fs::create_dir_all(w_dir.join("cond-leaf")).unwrap();
    fs::write(
        w_dir.join("index.html"),
        "<!doctype html><html><body><p-host></p-host></body></html>",
    )
    .unwrap();
    fs::write(
        w_dir.join("p-host/p-host.html"),
        r#"<cond-leaf show="true" label="{{a}}"></cond-leaf>"#,
    )
    .unwrap();
    fs::write(
        w_dir.join("cond-leaf/cond-leaf.html"),
        r#"<if condition="show"><span>{{label}}</span></if>"#,
    )
    .unwrap();
    fs::write(widen_root.path().join("ext.ts"), ext_ts).unwrap();
    fs::write(widen_root.path().join("out.js"), out_js).unwrap();
    let w_prepared = prepare_build(light_options(&w_dir)).unwrap();
    assert_eq!(w_prepared.runtime_features() & webui::FEATURE_CONDITIONS, 0);
    let mut w_manifest = manifest.clone();
    w_manifest.components.clear();
    w_manifest.components.insert(
        "cond-leaf".to_string(),
        ProjectionComponent {
            module: "ext.ts".to_string(),
            outputs: vec!["out.js".to_string()],
            hydration_keys: Vec::new(),
            navigation_keys: Vec::new(),
            attr_properties: std::collections::BTreeMap::new(),
        },
    );
    w_manifest.build_id = w_manifest.compute_build_id();
    let widen_err = w_prepared
        .finish(vec![webui::ProjectionManifestSource::Inline {
            manifest_path: widen_root.path().join("projection.json"),
            json: serde_json::to_string(&w_manifest).unwrap(),
        }])
        .expect_err("widening __WEBUI_FEATURES__ on late collision must fail closed");
    assert!(
        matches!(widen_err, webui::WebUIError::InvalidBuildOptions(_)),
        "expected InvalidBuildOptions, got: {widen_err}"
    );
}

#[test]
fn round3_regressions_conditions_slots_raw_text_budgets_and_pending_replan() {
    let assert_template_code = |res: Result<webui::BuildResult, webui::WebUIError>, code: &str| {
        let err = res.expect_err("expected template error");
        match err {
            webui::WebUIError::Parse {
                source: webui_parser::ParserError::Template(diag),
                ..
            } => {
                assert_eq!(
                    diag.error_code(),
                    Some(code),
                    "unexpected diagnostic: {diag}"
                );
                diag
            }
            other => panic!("expected ParserError::Template({code}), got: {other}"),
        }
    };

    // 1. Spliced compound `?prop` creating mixed `&&`/`||` fails at compile time (not SSR!)
    let mixed_op_app = create_app(&[
        ("index.html", "<m-host></m-host>"),
        (
            "m-host.html",
            r#"<gate-frag :x="{{x}}" ?open="{{a || b}}"></gate-frag>"#,
        ),
        (
            "gate-frag.html",
            r#"<template w-inline><if condition="x && open"><span>yes</span></if></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(mixed_op_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 2. Uppercase `<slot NAME="title">`, canonical numeric literal (`+5`, `.5`) in ordered predicate,
    //    and raw-text `<style>` with tag-like text inside `<template w-inline>` all work cleanly!
    let ok_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><ok-host></ok-host></body></html>",
        ),
        (
            "ok-host/ok-host.html",
            concat!(
                r#"<title-card><h1 slot="title">Hello</h1></title-card>"#,
                r#"<num-gate limit="+5" :count="{{c1}}"></num-gate>"#,
                r#"<num-gate limit=".5" :count="{{c2}}"></num-gate>"#,
                r#"<raw-style-frag></raw-style-frag>"#,
            ),
        ),
        (
            "title-card/title-card.html",
            r#"<template w-inline><article><slot NAME="title">Default</slot></article></template>"#,
        ),
        (
            "num-gate/num-gate.html",
            r#"<template w-inline><if condition="limit > count"><b class="ok">pass</b></if></template>"#,
        ),
        (
            "raw-style-frag/raw-style-frag.html",
            r#"<template w-inline><style>.a::before { content: "</div>"; }</style><i>styled</i></template>"#,
        ),
    ]);
    let ok_built = build(light_options(ok_app.path())).unwrap();
    let ok_html = render_rust_ssr(&ok_built.protocol_bytes, &json!({ "c1": 3, "c2": 0.25 }));
    let ok_body = strip_webui_data(&ok_html);
    assert!(
        ok_body.contains("<article><h1>Hello</h1></article>"),
        "{ok_body}"
    );
    assert_eq!(
        ok_body.matches(r#"<b class="ok">pass</b>"#).count(),
        2,
        "{ok_body}"
    );
    assert!(ok_body.contains(r#"content: "</div>""#), "{ok_body}");

    // 3. 175 KiB static markup nested 3 levels deep inside slotted fragments succeeds (charged once, not 3x!)
    let large_body = "a".repeat(175 * 1024);
    let nested_slot_app = create_app(&[
        (
            "index.html",
            &format!(
                "<!doctype html><html><body><l-a><l-b><l-c><p>{large_body}</p></l-c></l-b></l-a></body></html>"
            ),
        ),
        ("l-a.html", "<template w-inline><div class=\"a\"><slot></slot></div></template>"),
        ("l-b.html", "<template w-inline><div class=\"b\"><slot></slot></div></template>"),
        ("l-c.html", "<template w-inline><div class=\"c\"><slot></slot></div></template>"),
    ]);
    assert!(build(light_options(nested_slot_app.path())).is_ok());

    // 4. Nested `<slot>` inside `<slot>` fallback is rejected at declaration time
    let nested_slot_decl = create_app(&[
        ("index.html", "<ns-host></ns-host>"),
        ("ns-host.html", "<bad-slot></bad-slot>"),
        (
            "bad-slot.html",
            r#"<template w-inline><slot name="icon"><slot name="badge"></slot></slot></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(nested_slot_decl.path())),
        webui_parser::codes::INVALID_LIGHT_SLOT,
    );

    // 5. Static prop in raw `{{{html}}}` is rejected so caller markup cannot inject WebUI directives
    let raw_static_app = create_app(&[
        ("index.html", "<r-host></r-host>"),
        (
            "r-host.html",
            r#"<raw-frag html="&lt;if condition=&quot;secret&quot;&gt;leak&lt;/if&gt;"></raw-frag>"#,
        ),
        (
            "raw-frag.html",
            "<template w-inline><div>{{{html}}}</div></template>",
        ),
    ]);
    assert_template_code(
        build(light_options(raw_static_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 6. Forwarded prop resolving to reserved event token `e` in inner `@event` arg is rejected
    let reserved_ev_app = create_app(&[
        ("index.html", "<e-host></e-host>"),
        (
            "e-host/e-host.html",
            r#"<for each="e in entries"><ev-btn label="{{e}}"></ev-btn></for>"#,
        ),
        (
            "e-host/e-host.ts",
            "export class EHost extends WebUIElement { choose(_v: unknown) {} }\nEHost.define('e-host');\n",
        ),
        (
            "ev-btn/ev-btn.html",
            r#"<template w-inline><button @click="{choose(label)}">Go</button></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(reserved_ev_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 7. Direct offset-0 self-reference inside hostless `<template w-inline>` is caught as `recursive-template`
    let self_ref_app = create_app(&[
        ("index.html", "<self-frag></self-frag>"),
        (
            "self-frag.html",
            "<template w-inline><self-frag></self-frag></template>",
        ),
    ]);
    assert_template_code(
        build(light_options(self_ref_app.path())),
        webui_parser::codes::RECURSIVE_TEMPLATE,
    );

    // 8. Pending manifest supplied to finish() keeps unrelated eligible leaves inlined during replanning
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };
    let pend_root = TempDir::new().unwrap();
    let p_dir = pend_root.path().join("web");
    fs::create_dir_all(p_dir.join("p-host")).unwrap();
    fs::create_dir_all(p_dir.join("keep-leaf")).unwrap();
    fs::create_dir_all(p_dir.join("ext-leaf")).unwrap();
    fs::write(
        p_dir.join("index.html"),
        "<!doctype html><html><body><p-host></p-host></body></html>",
    )
    .unwrap();
    fs::write(
        p_dir.join("p-host/p-host.html"),
        r#"<main><keep-leaf label="{{a}}"></keep-leaf><ext-leaf label="{{b}}"></ext-leaf></main>"#,
    )
    .unwrap();
    fs::write(p_dir.join("keep-leaf/keep-leaf.html"), "<em>{{label}}</em>").unwrap();
    fs::write(p_dir.join("ext-leaf/ext-leaf.html"), "<b>{{label}}</b>").unwrap();
    let ext_ts = b"export {};";
    let out_js = b"bundle";
    fs::write(pend_root.path().join("ext.ts"), ext_ts).unwrap();
    fs::write(pend_root.path().join("out.js"), out_js).unwrap();
    let prepared = prepare_build(light_options(&p_dir)).unwrap();
    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.1".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "test".to_string(),
            bundler: "test@1".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: sha(b"analysis"),
        build_id: String::new(),
        inputs: std::collections::BTreeMap::from([("ext.ts".to_string(), sha(ext_ts))]),
        outputs: std::collections::BTreeMap::from([("out.js".to_string(), sha(out_js))]),
        components: std::collections::BTreeMap::from([(
            "ext-leaf".to_string(),
            ProjectionComponent {
                module: "ext.ts".to_string(),
                outputs: vec!["out.js".to_string()],
                hydration_keys: Vec::new(),
                navigation_keys: Vec::new(),
                attr_properties: std::collections::BTreeMap::new(),
            },
        )]),
        entry_closures: std::collections::BTreeMap::new(),
    };
    manifest.build_id = manifest.compute_build_id();
    let manifest_path = pend_root.path().join("projection.json");
    fs::write(&manifest_path, serde_json::to_string(&manifest).unwrap()).unwrap();
    let prepared_manifests =
        webui::prepare_projection_manifests(&[webui::ProjectionManifestSource::Path(
            manifest_path,
        )])
        .unwrap();
    let (pending_source, completer) = webui::projection_manifest_barrier();
    completer.complete(Ok(prepared_manifests));
    let finished = prepared.finish(vec![pending_source]).unwrap();
    assert!(finished.protocol.fragments.contains_key("ext-leaf"));
    assert!(
        !finished.protocol.fragments.contains_key("keep-leaf"),
        "Pending manifest resolved in finish() must keep unrelated eligible leaves inlined"
    );
}

#[test]
fn round4_regressions_mixed_braces_inline_style_missing_preds_events_and_split_defer() {
    let assert_template_code = |res: Result<webui::BuildResult, webui::WebUIError>, code: &str| {
        let err = res.expect_err("expected template error");
        match err {
            webui::WebUIError::Parse {
                source: webui_parser::ParserError::Template(diag),
                ..
            } => {
                assert_eq!(
                    diag.error_code(),
                    Some(code),
                    "unexpected diagnostic: {diag}"
                );
                diag
            }
            other => panic!("expected ParserError::Template({code}), got: {other}"),
        }
    };

    // 1. Mixed prop `&#123;{{who}}&#125;` must escape the trailing `{` so it NEVER becomes raw `{{{who}}}`!
    let brace_mix_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><bm-host></bm-host></body></html>",
        ),
        (
            "bm-host.html",
            r#"<bm-frag label="&#123;{{who}}&#125;"></bm-frag>"#,
        ),
        (
            "bm-frag.html",
            "<template w-inline><p>{{label}}</p></template>",
        ),
    ]);
    let brace_mix_built = build(light_options(brace_mix_app.path())).unwrap();
    let brace_mix_html = render_rust_ssr(
        &brace_mix_built.protocol_bytes,
        &json!({ "who": "<b>x</b>" }),
    );
    let brace_mix_body = strip_webui_data(&brace_mix_html);
    assert!(
        !brace_mix_body.contains("<b>x</b>")
            && brace_mix_body.contains("&#123;&lt;b&gt;x&lt;&#x2F;b&gt;}"),
        "mixed prop leading literal brace must not turn {{who}} into raw HTML: {brace_mix_body}"
    );

    // 2. Inline `<style>:host { ... }</style>` inside `<template w-inline>` is validated as Light DOM CSS!
    let inline_style_app = create_app(&[
        ("index.html", "<st-host></st-host>"),
        ("st-host.html", "<bad-style></bad-style>"),
        (
            "bad-style.html",
            "<template w-inline><style>:host { color: red; }</style><span>x</span></template>",
        ),
    ]);
    assert_template_code(
        build(light_options(inline_style_app.path())),
        webui_parser::codes::UNSUPPORTED_LIGHT_CSS,
    );

    // 3. Omitted prop forwarded to nested custom element `<detail-view payload="{{payload}}">` is rejected!
    let nested_ce_app = create_app(&[
        ("index.html", "<nc-host></nc-host>"),
        ("nc-host.html", "<wrap-frag></wrap-frag>"),
        (
            "wrap-frag.html",
            r#"<template w-inline><detail-view payload="{{payload}}"></detail-view></template>"#,
        ),
        ("detail-view.html", "<span>{{payload}}</span>"),
    ]);
    assert_template_code(
        build(light_options(nested_ce_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 4. Omitted comparison operand `missing > 5 || enabled` preserves `MissingValue` failure (does NOT evaluate to `enabled`!)
    let missing_pred_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><mp-host></mp-host></body></html>",
        ),
        (
            "mp-host.html",
            r#"<mp-frag :enabled="{{enabled}}"></mp-frag>"#,
        ),
        (
            "mp-frag.html",
            r#"<template w-inline><if condition="missing > 5 || enabled"><b>WRONG</b></if></template>"#,
        ),
    ]);
    let mp_built = build(light_options(missing_pred_app.path())).unwrap();
    let mp_html = render_rust_ssr(&mp_built.protocol_bytes, &json!({ "enabled": true }));
    assert!(
        !strip_webui_data(&mp_html).contains("WRONG"),
        "missing > 5 || enabled must fail on missing left operand instead of rendering true branch: {mp_html}"
    );

    // 5. Entity-encoded `@click="{choose(&quot;fixed&quot;)}"`, root `<template @click = "{go(e)}">` with spaces around `=`,
    //    and `(target, event)` grouping that does not split different event types!
    let ev_app = create_app(&[
        ("index.html", "<!doctype html><html><body><ev4-host></ev4-host></body></html>"),
        (
            "ev4-host/ev4-host.html",
            concat!(
                r#"<template @click = "{go($event)}">"#,
                r#"<ev4-frag></ev4-frag>"#,
                r#"<button @click="{a()}" @focus="{b()}">1</button>"#,
                r#"<button @focus="{c()}" @click="{d()}">2</button>"#,
                r#"</template>"#,
            ),
        ),
        (
            "ev4-host/ev4-host.ts",
            "export class Ev4Host extends WebUIElement { go() {} choose(_s: string) {} a() {} b() {} c() {} d() {} }\nEv4Host.define('ev4-host');\n",
        ),
        (
            "ev4-frag/ev4-frag.html",
            r#"<template w-inline><button @click="{choose(&quot;fixed&quot;)}">Fix</button></template>"#,
        ),
    ]);
    let ev_built = build(light_options(ev_app.path())).unwrap();
    let ev_html = render_rust_ssr(&ev_built.protocol_bytes, &json!({}));
    let ev_data = extract_webui_data_json(&ev_html);
    assert!(ev_data.get("templates").is_none());
    let ev_meta = component_meta(&ev_built, "ev4-host");
    assert_eq!(
        ev_meta["re"].as_array().map(Vec::len),
        Some(1),
        "root @click = \"...\" must emit re: {ev_meta}"
    );
    let eg = ev_meta["eg"].as_array().unwrap();
    assert_eq!(
        eg.len(),
        2,
        "unmodified click/focus across two buttons must stay in 2 groups: {ev_meta}"
    );
    assert_eq!(
        eg[0][1][0][1][0],
        json!(["s", "fixed"]),
        "entity-encoded string arg must stay a string literal: {ev_meta}"
    );

    // 6. `@click.capture.capture` and `@.capture` must NOT suggest `did you mean .capture?`
    let dup_mod_app = create_app(&[
        ("index.html", "<dm-host></dm-host>"),
        (
            "dm-host/dm-host.html",
            r#"<button @click.capture.capture="{go()}">x</button>"#,
        ),
        (
            "dm-host/dm-host.ts",
            "export class DmHost extends WebUIElement { go() {} }\nDmHost.define('dm-host');\n",
        ),
    ]);
    let dup_diag = assert_template_code(
        build(light_options(dup_mod_app.path())),
        webui_parser::codes::INVALID_EVENT_MODIFIER,
    );
    assert!(!dup_diag.to_string().contains("did you mean"), "{dup_diag}");

    // 7. Split `prepare_build()` defers loading an absent `projection_manifests` path until `finish()`!
    let defer_root = TempDir::new().unwrap();
    let d_dir = defer_root.path().join("web");
    fs::create_dir_all(d_dir.join("d-host")).unwrap();
    fs::write(
        d_dir.join("index.html"),
        "<!doctype html><html><body><d-host></d-host></body></html>",
    )
    .unwrap();
    fs::write(d_dir.join("d-host/d-host.html"), "<p>ok</p>").unwrap();
    let future_manifest_path = defer_root.path().join("future-projection.json");
    let mut d_opts = light_options(&d_dir);
    d_opts.projection_manifests = vec![webui::ProjectionManifestSource::Path(
        future_manifest_path.clone(),
    )];
    // Must succeed in `prepare_build()` even though `future-projection.json` does not exist on disk yet!
    let d_prepared = prepare_build(d_opts).unwrap();
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionManifest, ProjectionProducer,
        PRODUCER_NAME, SCHEMA_ID,
    };
    let mut empty_manifest = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.1".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "test".to_string(),
            bundler: "test@1".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: sha(b"empty"),
        build_id: String::new(),
        inputs: std::collections::BTreeMap::new(),
        outputs: std::collections::BTreeMap::new(),
        components: std::collections::BTreeMap::new(),
        entry_closures: std::collections::BTreeMap::new(),
    };
    empty_manifest.build_id = empty_manifest.compute_build_id();
    fs::write(
        &future_manifest_path,
        serde_json::to_string(&empty_manifest).unwrap(),
    )
    .unwrap();
    assert!(d_prepared.finish(Vec::new()).is_ok());

    // 8. Empty-body CSS fragment inside `<if lazy>` followed by an inlined leaf stays in the lazy closure (not eager!)
    let lazy_empty_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><le-host></le-host></body></html>",
        ),
        (
            "le-host/le-host.html",
            r#"<if condition="open" lazy="intent"><empty-lazy></empty-lazy></if><plain-leaf label="hi"></plain-leaf>"#,
        ),
        (
            "le-host/le-host.ts",
            "export class LeHost extends WebUIElement {}\nLeHost.define('le-host');\n",
        ),
        (
            "empty-lazy/empty-lazy.html",
            "<template w-inline></template>",
        ),
        ("empty-lazy/empty-lazy.css", ".lazy-only { color: purple; }"),
        ("plain-leaf/plain-leaf.html", "<span>{{label}}</span>"),
    ]);
    let le_built = build(light_options(lazy_empty_app.path())).unwrap();
    let le_closed_html = render_rust_ssr(&le_built.protocol_bytes, &json!({ "open": false }));
    assert!(
        !strip_webui_data(&le_closed_html).contains("empty-lazy"),
        "empty-body CSS fragment inside <if lazy> must NOT emit eager <link> when open=false: {le_closed_html}"
    );
    let le_data = extract_webui_data_json(&le_closed_html);
    assert!(le_data.get("templates").is_none());
    assert_eq!(le_data["componentStyles"]["closures"]["le-host"], json!([]));
    assert_eq!(
        component_meta(&le_built, "le-host")["lc"]["le-host::lazy:@0"],
        json!(["empty-lazy.css"])
    );

    // 9. SVG `<title>{{label}}</title>` inside `<template w-inline>` rewrites passed prop and isolates omitted prop!
    let svg_title_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><svg-host></svg-host></body></html>",
        ),
        (
            "svg-host.html",
            r#"<icon-frag label="Save"></icon-frag><icon-frag></icon-frag>"#,
        ),
        (
            "icon-frag.html",
            "<template w-inline><svg><title>{{label}}</title></svg></template>",
        ),
    ]);
    let svg_built = build(light_options(svg_title_app.path())).unwrap();
    let svg_html = render_rust_ssr(&svg_built.protocol_bytes, &json!({ "label": "LEAKED" }));
    let svg_body = strip_webui_data(&svg_html);
    assert!(
        svg_body.contains("<svg><title>Save</title></svg><svg><title></title></svg>"),
        "{svg_body}"
    );
    assert!(!svg_body.contains("LEAKED"), "{svg_body}");

    // 10. Late-manifest collision inside a lazy region rejects when prepared lazy pack hashes would change!
    let lazy_col_root = TempDir::new().unwrap();
    let lc_dir = lazy_col_root.path().join("web");
    fs::create_dir_all(lc_dir.join("lc-host")).unwrap();
    fs::create_dir_all(lc_dir.join("lc-leaf")).unwrap();
    fs::write(
        lc_dir.join("index.html"),
        "<!doctype html><html><body><lc-host></lc-host></body></html>",
    )
    .unwrap();
    fs::write(
        lc_dir.join("lc-host/lc-host.html"),
        r#"<if condition="open" lazy="intent"><lc-leaf label="{{v}}"></lc-leaf></if>"#,
    )
    .unwrap();
    fs::write(
        lc_dir.join("lc-host/lc-host.ts"),
        "export class LcHost extends WebUIElement {}\nLcHost.define('lc-host');\n",
    )
    .unwrap();
    fs::write(
        lc_dir.join("lc-leaf/lc-leaf.html"),
        "<span>{{label}}</span>",
    )
    .unwrap();
    let lc_ext_ts = b"export {};";
    let lc_out_js = b"bundle";
    fs::write(lazy_col_root.path().join("ext.ts"), lc_ext_ts).unwrap();
    fs::write(lazy_col_root.path().join("out.js"), lc_out_js).unwrap();
    let lc_prepared = prepare_build(light_options(&lc_dir)).unwrap();
    assert!(!lc_prepared.lazy_pack_files().is_empty());
    let mut lc_manifest = empty_manifest.clone();
    lc_manifest
        .inputs
        .insert("ext.ts".to_string(), sha(lc_ext_ts));
    lc_manifest
        .outputs
        .insert("out.js".to_string(), sha(lc_out_js));
    lc_manifest.components.insert(
        "lc-leaf".to_string(),
        webui_protocol::projection_manifest::ProjectionComponent {
            module: "ext.ts".to_string(),
            outputs: vec!["out.js".to_string()],
            hydration_keys: vec!["label".to_string()],
            navigation_keys: vec!["label".to_string()],
            attr_properties: std::collections::BTreeMap::new(),
        },
    );
    lc_manifest.build_id = lc_manifest.compute_build_id();
    let lc_err = lc_prepared
        .finish(vec![webui::ProjectionManifestSource::Inline {
            manifest_path: lazy_col_root.path().join("projection.json"),
            json: serde_json::to_string(&lc_manifest).unwrap(),
        }])
        .expect_err("changing already-prepared lazy pack files on late collision must fail closed");
    assert!(
        matches!(lc_err, webui::WebUIError::InvalidBuildOptions(_)),
        "{lc_err}"
    );

    // 11. Slotted `{` + `{{value}}` + `}` must NOT merge into raw HTML `{{{content}}}`!
    let slot_brace_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><sb-host></sb-host></body></html>",
        ),
        (
            "sb-host.html",
            r#"<sb-frag :value="{{content}}"><template slot="before">{</template><template slot="after">}</template></sb-frag>"#,
        ),
        (
            "sb-frag.html",
            r#"<template w-inline><p><slot name="before"></slot>{{value}}<slot name="after"></slot></p></template>"#,
        ),
    ]);
    let sb_built = build(light_options(slot_brace_app.path())).unwrap();
    let sb_html = render_rust_ssr(&sb_built.protocol_bytes, &json!({ "content": "<b>x</b>" }));
    let sb_body = strip_webui_data(&sb_html);
    assert!(
        !sb_body.contains("<b>x</b>") && sb_body.contains("&#123;&lt;b&gt;x&lt;&#x2F;b&gt;}"),
        "slotted literal braces must never turn {{value}} into raw HTML: {sb_body}"
    );

    // 12. Negated `?prop` carrying a fallible comparison predicate is rejected to preserve evaluated-boolean boundary!
    let bool_pred_app = create_app(&[
        ("index.html", "<bp-host></bp-host>"),
        (
            "bp-host.html",
            r#"<bp-frag ?active="{{count == 1}}"></bp-frag>"#,
        ),
        (
            "bp-frag.html",
            r#"<template w-inline><if condition="!active">off</if></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(bool_pred_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 13. Invalid static numeric operand (`limit="abc"`) in `limit > 5 || enabled` aborts compound condition (does not render `enabled`!)
    let bad_num_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><bn-host></bn-host></body></html>",
        ),
        (
            "bn-host.html",
            r#"<bn-frag limit="abc" :enabled="{{enabled}}"></bn-frag>"#,
        ),
        (
            "bn-frag.html",
            r#"<template w-inline><if condition="limit > 5 || enabled"><b>WRONG</b></if></template>"#,
        ),
    ]);
    let bn_built = build(light_options(bad_num_app.path())).unwrap();
    let bn_html = render_rust_ssr(&bn_built.protocol_bytes, &json!({ "enabled": true }));
    assert!(!strip_webui_data(&bn_html).contains("WRONG"), "{bn_html}");

    // 14. Invalid fragment `@event` argument expressions (`count + 1`, `other()`) fail with `invalid-event-handler` (never silently become `null`)!
    let bad_ev_arg_app = create_app(&[
        ("index.html", "<bea-host></bea-host>"),
        ("bea-host/bea-host.html", "<bea-frag></bea-frag>"),
        (
            "bea-host/bea-host.ts",
            "export class BeaHost extends WebUIElement { choose(_v: unknown) {} }\nBeaHost.define('bea-host');\n",
        ),
        (
            "bea-frag/bea-frag.html",
            r#"<template w-inline><button @click="{choose(count + 1)}">Bad</button></template>"#,
        ),
    ]);
    assert_template_code(
        build(light_options(bad_ev_arg_app.path())),
        webui_parser::codes::INVALID_EVENT_HANDLER,
    );

    // 15. Inline space inside `<sp-frag> </sp-frag>` supplies default slot content instead of falling back!
    let ws_slot_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><ws-host></ws-host></body></html>",
        ),
        ("ws-host.html", "<sp-frag> </sp-frag>"),
        (
            "sp-frag.html",
            "<template w-inline><span><slot>FALLBACK</slot></span></template>",
        ),
    ]);
    let ws_built = build(light_options(ws_slot_app.path())).unwrap();
    let ws_html = render_rust_ssr(&ws_built.protocol_bytes, &json!({}));
    assert!(
        !strip_webui_data(&ws_html).contains("FALLBACK"),
        "{ws_html}"
    );

    // 16. `{{...}}` inside opaque `<style>` in `<template w-inline>` is rejected so caller state cannot leak!
    let opaque_binding_app = create_app(&[
        ("index.html", "<ob-host></ob-host>"),
        ("ob-host.html", r#"<ob-frag tone="red"></ob-frag>"#),
        (
            "ob-frag.html",
            "<template w-inline><div><style>.x { color: {{tone}}; }</style><span>x</span></div></template>",
        ),
    ]);
    assert_template_code(
        build(light_options(opaque_binding_app.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 17. `{<text-frag value="{{content}}"></text-frag>}` must NOT merge into raw HTML `{{{content}}}`!
    let splice_brace_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><spb-host></spb-host></body></html>",
        ),
        (
            "spb-host.html",
            r#"<p>{<txt-frag value="{{content}}"></txt-frag>}</p>"#,
        ),
        ("txt-frag.html", "<template w-inline>{{value}}</template>"),
    ]);
    let spb_built = build(light_options(splice_brace_app.path())).unwrap();
    let spb_html = render_rust_ssr(&spb_built.protocol_bytes, &json!({ "content": "<b>x</b>" }));
    let spb_body = strip_webui_data(&spb_html);
    assert!(
        !spb_body.contains("<b>x</b>") && spb_body.contains("&#123;&lt;b&gt;x&lt;&#x2F;b&gt;}"),
        "caller brace + fragment binding must not merge into raw HTML: {spb_body}"
    );

    // 18. Non-colliding manifest-owned component emits identical metadata with and without an unrelated leaf collision!
    let par_root = TempDir::new().unwrap();
    let par_dir = par_root.path().join("web");
    fs::create_dir_all(par_dir.join("par-host")).unwrap();
    fs::create_dir_all(par_dir.join("known-comp")).unwrap();
    fs::create_dir_all(par_dir.join("other-leaf")).unwrap();
    fs::write(
        par_dir.join("index.html"),
        "<!doctype html><html><body><par-host></par-host></body></html>",
    )
    .unwrap();
    fs::write(
        par_dir.join("par-host/par-host.html"),
        r#"<known-comp label="{{a}}"></known-comp><other-leaf label="{{b}}"></other-leaf>"#,
    )
    .unwrap();
    fs::write(
        par_dir.join("known-comp/known-comp.html"),
        "<em>{{label}}</em>",
    )
    .unwrap();
    fs::write(
        par_dir.join("other-leaf/other-leaf.html"),
        "<b>{{label}}</b>",
    )
    .unwrap();
    fs::write(par_dir.join("reg.ts"), "KnownComp.define('known-comp');\n").unwrap();
    fs::write(par_root.path().join("ext.ts"), lc_ext_ts).unwrap();
    fs::write(par_root.path().join("out.js"), lc_out_js).unwrap();
    let mut no_col_manifest = empty_manifest.clone();
    no_col_manifest
        .inputs
        .insert("ext.ts".to_string(), sha(lc_ext_ts));
    no_col_manifest
        .outputs
        .insert("out.js".to_string(), sha(lc_out_js));
    no_col_manifest.components.insert(
        "known-comp".to_string(),
        webui_protocol::projection_manifest::ProjectionComponent {
            module: "ext.ts".to_string(),
            outputs: vec!["out.js".to_string()],
            hydration_keys: vec!["label".to_string()],
            navigation_keys: vec!["label".to_string()],
            attr_properties: std::collections::BTreeMap::new(),
        },
    );
    no_col_manifest.build_id = no_col_manifest.compute_build_id();
    let no_col_built = prepare_build(light_options(&par_dir))
        .unwrap()
        .finish(vec![webui::ProjectionManifestSource::Inline {
            manifest_path: par_root.path().join("p1.json"),
            json: serde_json::to_string(&no_col_manifest).unwrap(),
        }])
        .unwrap();

    let mut with_col_manifest = no_col_manifest;
    with_col_manifest.components.insert(
        "other-leaf".to_string(),
        webui_protocol::projection_manifest::ProjectionComponent {
            module: "ext.ts".to_string(),
            outputs: vec!["out.js".to_string()],
            hydration_keys: vec!["label".to_string()],
            navigation_keys: vec!["label".to_string()],
            attr_properties: std::collections::BTreeMap::new(),
        },
    );
    with_col_manifest.build_id = with_col_manifest.compute_build_id();
    let with_col_built = prepare_build(light_options(&par_dir))
        .unwrap()
        .finish(vec![webui::ProjectionManifestSource::Inline {
            manifest_path: par_root.path().join("p2.json"),
            json: serde_json::to_string(&with_col_manifest).unwrap(),
        }])
        .unwrap();
    assert_eq!(
        no_col_built.component_template_json("known-comp"),
        with_col_built.component_template_json("known-comp")
    );
    assert_eq!(
        no_col_built.protocol.components["known-comp"].hydration_keys,
        with_col_built.protocol.components["known-comp"].hydration_keys
    );
}

#[test]
fn w_inline_ignores_colocated_test_spec_and_declaration_files() {
    let root = TempDir::new().unwrap();
    let app_dir = root.path().join("src");
    fs::create_dir_all(app_dir.join("ui-badge")).unwrap();
    fs::create_dir_all(app_dir.join("__tests__")).unwrap();

    fs::write(
        app_dir.join("index.html"),
        "<!doctype html><html><body><ui-badge label=\"New\">Hi</ui-badge></body></html>",
    )
    .unwrap();
    fs::write(
        app_dir.join("ui-badge/ui-badge.html"),
        "<template w-inline=\"host\"><span class=\"badge\">{{label}}<slot></slot></span></template>",
    )
    .unwrap();
    // Co-located unit test importing a relative helper outside `app_dir` that
    // does not resolve on disk, plus a spec file, declaration file, and `__tests__`
    // dynamic mock registration. None of these are browser runtime modules.
    fs::write(
        app_dir.join("ui-badge/ui-badge.test.ts"),
        "import { renderFixture } from '../../../test-helpers/missing-alias';\nconst mockTag = 'mock-badge';\ncustomElements.define(mockTag, class extends HTMLElement {});\nvoid renderFixture;\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("ui-badge/ui-badge.spec.ts"),
        "import '../../../test-helpers/spec-setup';\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("ui-badge/ui-badge.d.ts"),
        "export declare const badgeVersion: string;\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("__tests__/harness.ts"),
        "import '../../test-helpers/env';\nconst dyn = 'test-el';\ncustomElements.define(dyn, class extends HTMLElement {});\n",
    )
    .unwrap();

    let built = build(light_options(&app_dir)).unwrap();
    assert!(!built.protocol.fragments.contains_key("ui-badge"));
    let html = render_rust_ssr(&built.protocol_bytes, &json!({}));
    assert!(html.contains("<ui-badge"), "{html}");
    assert!(html.contains("New"), "{html}");

    let split_built = prepare_build(light_options(&app_dir))
        .unwrap()
        .finish(Vec::new())
        .unwrap();
    assert!(!split_built.protocol.fragments.contains_key("ui-badge"));
}

#[test]
fn w_inline_scans_resolved_npm_package_components_and_preserves_soundness() {
    let root = TempDir::new().unwrap();
    let app_dir = root.path().join("app");
    let pkg_dir = root.path().join("node_modules/@scope/ui-kit");
    fs::create_dir_all(app_dir.join("app-badge")).unwrap();
    fs::create_dir_all(pkg_dir.join("components/kit-button")).unwrap();
    fs::create_dir_all(pkg_dir.join("components/kit-pill")).unwrap();
    fs::create_dir_all(pkg_dir.join("dist")).unwrap();

    fs::write(
        pkg_dir.join("package.json"),
        r#"{
  "name": "@scope/ui-kit",
  "exports": {
    ".": {
      "types": "./dist/index.d.ts",
      "import": "./dist/index.js"
    }
  },
  "webui": { "components": ["./components"] }
}"#,
    )
    .unwrap();
    fs::write(
        pkg_dir.join("components/kit-button/kit-button.html"),
        "<button class=\"kit-btn\">{{label}}</button>",
    )
    .unwrap();
    fs::write(
        pkg_dir.join("components/kit-button/kit-button.ts"),
        "export class KitButton extends HTMLElement { static define(_t: string) {} }\nKitButton.define('kit-button');\n",
    )
    .unwrap();
    fs::write(
        pkg_dir.join("components/kit-button/kit-button.test.ts"),
        "import '../../../nonexistent-test-setup';\n",
    )
    .unwrap();
    fs::write(
        pkg_dir.join("components/kit-pill/kit-pill.html"),
        "<template w-inline=\"host\"><em><slot></slot></em></template>",
    )
    .unwrap();
    fs::write(
        pkg_dir.join("dist/index.js"),
        "export class KitButton extends HTMLElement { static define(_t) {} }\nKitButton.define('kit-button');\n",
    )
    .unwrap();
    fs::write(
        pkg_dir.join("dist/index.d.ts"),
        "export declare class KitButton extends HTMLElement {}\n",
    )
    .unwrap();

    fs::write(
        app_dir.join("index.html"),
        "<!doctype html><html><body><app-badge>Local</app-badge><kit-pill>Pkg</kit-pill><kit-button label=\"Go\"></kit-button></body></html>",
    )
    .unwrap();
    fs::write(
        app_dir.join("app-badge/app-badge.html"),
        "<template w-inline=\"host\"><b><slot></slot></b></template>",
    )
    .unwrap();

    let mut opts = light_options(&app_dir);
    opts.components = vec!["@scope/ui-kit".to_string()];

    let built = build(opts.clone()).unwrap();
    assert!(!built.protocol.fragments.contains_key("app-badge"));
    assert!(!built.protocol.fragments.contains_key("kit-pill"));
    assert!(built.protocol.fragments.contains_key("kit-button"));

    let split_built = prepare_build(opts.clone())
        .unwrap()
        .finish(Vec::new())
        .unwrap();
    assert!(!split_built.protocol.fragments.contains_key("app-badge"));
    assert!(!split_built.protocol.fragments.contains_key("kit-pill"));

    // Negative soundness check: if the package's exported dist/index.js actually
    // registers `<kit-pill>` via `.define('kit-pill')`, build MUST reject it
    // with `INLINE_FRAGMENT_WITH_SCRIPT`.
    fs::write(
        pkg_dir.join("dist/index.js"),
        "export class KitButton extends HTMLElement { static define(_t) {} }\nKitButton.define('kit-button');\nKitButton.define('kit-pill');\n",
    )
    .unwrap();
    let err = build(opts).unwrap_err();
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected INLINE_FRAGMENT_WITH_SCRIPT diagnostic, got: {err}");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::INLINE_FRAGMENT_WITH_SCRIPT)
    );
}

#[test]
fn inline_fragment_const_false_dce_indeterminate_and_dynamic_type_value() {
    let dir = TempDir::new().unwrap();
    let app_dir = dir.path();
    fs::create_dir_all(app_dir.join("dead-badge")).unwrap();
    fs::create_dir_all(app_dir.join("live-badge")).unwrap();
    fs::create_dir_all(app_dir.join("ui-button")).unwrap();
    fs::create_dir_all(app_dir.join("ui-check")).unwrap();
    fs::create_dir_all(app_dir.join("ui-input")).unwrap();
    fs::create_dir_all(app_dir.join("my-form")).unwrap();
    fs::create_dir_all(app_dir.join("my-toolbar")).unwrap();

    fs::write(
        app_dir.join("index.html"),
        "<!doctype html><html><head></head><body><my-form></my-form><my-toolbar></my-toolbar></body></html>",
    )
    .unwrap();

    fs::write(
        app_dir.join("dead-badge/dead-badge.html"),
        "<template w-inline><span class=\"dead\">Dead</span></template>",
    )
    .unwrap();
    fs::write(
        app_dir.join("dead-badge/dead-badge.css"),
        ".dead { color: red; }",
    )
    .unwrap();
    fs::write(
        app_dir.join("live-badge/live-badge.html"),
        "<template w-inline><span class=\"live\">Live</span></template>",
    )
    .unwrap();
    fs::write(
        app_dir.join("live-badge/live-badge.css"),
        ".live { color: green; }",
    )
    .unwrap();

    // `ui-button` has optional branches that fold to Const(false) / Const(true) at callsites.
    fs::write(
        app_dir.join("ui-button/ui-button.html"),
        concat!(
            "<template w-inline=\"host\">",
            "<button>",
            "<if condition=\"hasDead\"><dead-badge></dead-badge></if>",
            "<if condition=\"variant == 'danger'\"><dead-badge></dead-badge></if>",
            "<if condition=\"hasLive\"><live-badge></live-badge></if>",
            "<slot></slot>",
            "</button>",
            "</template>",
        ),
    )
    .unwrap();

    // Scriptless `w-inline="host"` checkbox supporting `:indeterminate`.
    fs::write(
        app_dir.join("ui-check/ui-check.html"),
        concat!(
            "<template w-inline=\"host\">",
            "<input type=\"checkbox\" :checked=\"{{checked}}\" :indeterminate=\"{{indeterminate}}\" />",
            "</template>",
        ),
    )
    .unwrap();

    // Scriptless `w-inline="host"` input supporting dynamic `type` with `:value`.
    fs::write(
        app_dir.join("ui-input/ui-input.html"),
        "<template w-inline=\"host\"><input type=\"{{kind}}\" :value=\"{{val}}\" /></template>",
    )
    .unwrap();

    // Scripted caller exercising DCE, `:indeterminate` (path, condition, bare, omitted), and dynamic-type `:value`.
    fs::write(
        app_dir.join("my-form/my-form.html"),
        concat!(
            "<template>",
            "<ui-button variant=\"primary\" has-live>Save</ui-button>",
            "<ui-check :checked=\"{{done}}\" :indeterminate=\"{{mixed}}\"></ui-check>",
            "<ui-check :checked=\"{{done}}\" :indeterminate=\"{{selectedCount > 0}}\"></ui-check>",
            "<ui-check indeterminate></ui-check>",
            "<ui-check :checked=\"{{done}}\"></ui-check>",
            "<ui-input kind=\"{{inputKind}}\" :val=\"{{query}}\"></ui-input>",
            "</template>",
        ),
    )
    .unwrap();
    fs::write(
        app_dir.join("my-form/my-form.ts"),
        concat!(
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
            "export class MyForm extends WebUIElement {\n",
            "  @observable done = false;\n",
            "  @observable mixed = false;\n",
            "  @observable selectedCount = 0;\n",
            "  @observable inputKind = 'text';\n",
            "  @observable query = '';\n",
            "}\n",
            "MyForm.define('my-form');\n",
        ),
    )
    .unwrap();

    // Scriptless caller omitting `indeterminate` must compile with zero `scriptless-client-property` error.
    fs::write(
        app_dir.join("my-toolbar/my-toolbar.html"),
        concat!(
            "<template>",
            "<ui-button variant=\"primary\">Action</ui-button>",
            "<ui-check :checked=\"{{done}}\"></ui-check>",
            "</template>",
        ),
    )
    .unwrap();

    let built = build(light_options(app_dir)).unwrap();
    let form_meta = built
        .component_template_json("my-form")
        .expect("build-time template artifact");
    assert!(
        !form_meta.contains("[7,0,false]"),
        "constant-false branches and omitted native boolean props must be DCE'd: {form_meta}"
    );
    assert!(
        !form_meta.contains(r#""c":"#),
        "no conditional blocks should remain when all <if> branches fold statically: {form_meta}"
    );
    assert!(
        form_meta.contains(r#"["indeterminate",6,"#),
        "scripted caller of w-inline=\"host\" must emit primed :indeterminate binding: {form_meta}"
    );
    assert!(
        form_meta.contains(r#"["value",4,"#),
        "dynamic-type :value must emit live native string property binding: {form_meta}"
    );

    // Dead branch's nested `<dead-badge>` CSS must NOT enter the entry style closure,
    // while surviving `<live-badge>` CSS MUST be present.
    let closure = &built.protocol.style_closures["index.html"].component_tags;
    assert!(
        closure.iter().any(|t| t == "live-badge"),
        "surviving live-badge CSS must be in closure: {closure:?}"
    );
    assert!(
        !closure.iter().any(|t| t == "dead-badge"),
        "dead-badge CSS inside Const(false) branch must not leak into closure: {closure:?}"
    );

    // Scriptless caller's metadata has zero `[7,0,false]` and zero `:indeterminate`.
    let toolbar_meta = built
        .component_template_json("my-toolbar")
        .expect("build-time template artifact");
    assert!(
        !toolbar_meta.contains("[7,0,false]") && !toolbar_meta.contains("indeterminate"),
        "scriptless caller omitting indeterminate must not emit dead bindings: {toolbar_meta}"
    );

    // SSR renders live branch, omits dead branch, and emits dynamic type + value attributes.
    let html = render_rust_ssr(
        &built.protocol_bytes,
        &serde_json::json!({
            "done": true,
            "mixed": true,
            "selectedCount": 2,
            "inputKind": "password",
            "query": "hunter2"
        }),
    );
    assert!(html.contains("<span class=\"live\">Live</span>"), "{html}");
    assert!(!html.contains("class=\"dead\""), "{html}");
    assert!(
        html.contains(r#"<input type="password" value="hunter2""#),
        "SSR must render dynamic type and :value default attribute: {html}"
    );
}

#[test]
fn global_events_build_ssr_aot_codegen_and_unsupported_context_diagnostics() {
    fn assert_code<T: std::fmt::Debug>(
        result: std::result::Result<T, webui::WebUIError>,
        expected: &str,
    ) {
        let err = result.expect_err("expected build failure");
        let webui::WebUIError::Parse {
            source: webui_parser::ParserError::Template(diag),
            ..
        } = err
        else {
            panic!("expected template diagnostic `{expected}`, got: {err}");
        };
        assert_eq!(diag.error_code(), Some(expected), "{diag}");
    }

    // 1. Full build with Light root `<template @window:* @document:*>`, `<if @document:*>`,
    //    empty `<if @window:*>`, custom `@cart:updated`, and AOT JS module verification.
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><ge-panel></ge-panel></body></html>",
        ),
        (
            "ge-panel/ge-panel.html",
            concat!(
                "<template @window:resize.passive=\"{onResize(e)}\" @document:visibilitychange=\"{onVis()}\">",
                "<button @cart:updated=\"{onCart(e)}\">Cart</button>",
                "<if condition=\"open\" @document:keydown.capture=\"{onKey(e)}\" @document:click=\"{onOutside(e)}\">",
                "<div class=\"menu\">Menu</div>",
                "</if>",
                "<if condition=\"track\" @window:blur=\"{onBlur()}\"></if>",
                "<if condition=\"lazyTrack\" lazy @window:focus=\"{onFocus()}\"></if>",
                "<if condition=\"textTrack\" @window:scroll=\"{onScroll()}\">{{status}}</if>",
                "</template>",
            ),
        ),
        (
            "ge-panel/ge-panel.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class GePanel extends WebUIElement {\n",
                "  @observable open = false;\n",
                "  @observable track = false;\n",
                "  @observable lazyTrack = false;\n",
                "  @observable textTrack = false;\n",
                "  @observable status = '';\n",
                "  onResize(_e: Event) {}\n",
                "  onVis() {}\n",
                "  onCart(_e: Event) {}\n",
                "  onKey(_e: Event) {}\n",
                "  onOutside(_e: Event) {}\n",
                "  onBlur() {}\n",
                "  onFocus() {}\n",
                "  onScroll() {}\n",
                "}\n",
                "GePanel.define('ge-panel');\n",
            ),
        ),
    ]);
    let built = build(light_options(app.path())).expect("global events app must build");

    // SSR HTML must never leak @window:* / @document:* / @cart:* attributes.
    let ssr_html = render_rust_ssr(
        &built.protocol_bytes,
        &json!({ "open": true, "track": true, "lazyTrack": true, "textTrack": true, "status": "" }),
    );
    let body = strip_webui_data(&ssr_html);
    assert!(!body.contains("@window:"), "SSR leaked @window: {body}");
    assert!(!body.contains("@document:"), "SSR leaked @document: {body}");
    assert!(!body.contains("@cart:"), "SSR leaked @cart: {body}");
    assert!(body.contains("<div class=\"menu\">Menu</div>"), "{body}");

    // Generated AOT client JS encodes -3 (window) and -2 (document) in `_evs` tables.
    let client_js: String = built
        .js_client_output
        .as_ref()
        .expect("AOT JS client output")
        .files
        .iter()
        .map(|f| f.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        client_js.contains("-3,\"resize\",\"onResize\""),
        "expected -3 window:resize in AOT client JS: {client_js}"
    );
    assert!(
        client_js.contains("-2,\"visibilitychange\",\"onVis\""),
        "expected -2 document:visibilitychange in AOT client JS: {client_js}"
    );
    assert!(
        client_js.contains("-2,\"keydown\",\"onKey\""),
        "expected -2 <if> document:keydown in AOT client JS: {client_js}"
    );
    assert!(
        client_js.contains("1,\"cart:updated\",\"onCart\""),
        "expected untouched local @cart:updated on target 1: {client_js}"
    );
    assert!(
        client_js.contains("_ah(()=>{"),
        "expected _ah hydration prime for empty <if @window:blur>: {client_js}"
    );
    assert!(
        client_js.contains("\"ge-panel::lazy:@0\",true"),
        "expected _ah prime for empty lazy <if @window:focus>: {client_js}"
    );
    assert!(
        client_js.contains("_t(_r(h,\"textTrack\"))"),
        "expected _ah prime for text-only <if @window:scroll>: {client_js}"
    );

    // 1b. `<xmp>` inside `<template w-inline>` is opaque raw text and must NOT reject apparent global events!
    let xmp_inline = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><xmp-doc></xmp-doc></body></html>",
        ),
        (
            "xmp-doc.html",
            r#"<template w-inline><xmp><div @window:resize="{onResize()}">literal</div></xmp></template>"#,
        ),
    ]);
    let xmp_built = build(light_options(xmp_inline.path()))
        .expect("<xmp> raw text containing @window: inside <template w-inline> must be allowed");
    let xmp_html = render_rust_ssr(&xmp_built.protocol_bytes, &json!({}));
    assert!(strip_webui_data(&xmp_html).contains("<xmp>"), "{xmp_html}");

    // 1c. Empty-translation localized `<if condition="open" @window:resize="{onResize()}">{{@label}}</if>`
    //     plus `!missing` and `present || missing` empty global `<if>` branches compile and prime cleanly.
    let edge_primes = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><ep-host></ep-host></body></html>",
        ),
        (
            "ep-host/ep-host.html",
            concat!(
                "<if condition=\"!missing\" @window:resize=\"{onNeg()}\"></if>",
                "<if condition=\"present || missing\" @window:blur=\"{onOr()}\"></if>",
                "<if condition=\"open\" @window:focus=\"{onI18n()}\">{{@label}}</if>",
            ),
        ),
        (
            "ep-host/ep-host.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class EpHost extends WebUIElement {\n",
                "  @observable open = true;\n",
                "  @observable present = true;\n",
                "  onNeg() {}\n",
                "  onOr() {}\n",
                "  onI18n() {}\n",
                "}\n",
                "EpHost.define('ep-host');\n",
            ),
        ),
    ]);
    let ep_built = build(light_options(edge_primes.path())).expect("edge prime build");
    let ep_js: String = ep_built
        .js_client_output
        .as_ref()
        .expect("js client output")
        .files
        .iter()
        .map(|f| f.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(ep_js.contains("!_t(_r(h,\"missing\"))"), "{ep_js}");
    assert!(
        ep_js.contains("_t(_r(h,\"present\"))||_t(_r(h,\"missing\"))"),
        "{ep_js}"
    );
    assert!(ep_js.contains("if(_t(_r(h,\"open\")))_cond("), "{ep_js}");

    // 1d. Async `<if lazy>` body with raw HTML + descendant `<if @window:resize>` (no direct global
    //     event on the lazy root) must emit `_dv` try/catch guards in both `_m0_r` and `_y0_r`.
    let lazy_raw = create_app(&[
        (
            "index.html",
            "<!doctype html><html><body><lr-host></lr-host></body></html>",
        ),
        (
            "lr-host/lr-host.html",
            concat!(
                r#"<if condition="show" lazy>"#,
                r#"<div class="raw">{{{rawHtml}}}</div>"#,
                r#"<if condition="inner" @window:resize="{onResize()}"><span>live</span></if>"#,
                r#"<span w-ref="{afterRef}">ok</span>"#,
                r#"</if>"#,
            ),
        ),
        (
            "lr-host/lr-host.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class LrHost extends WebUIElement {\n",
                "  @observable show = true;\n",
                "  @observable inner = true;\n",
                "  @observable rawHtml = '<b>hi</b>';\n",
                "  afterRef?: HTMLElement;\n",
                "  onResize() {}\n",
                "}\n",
                "LrHost.define('lr-host');\n",
            ),
        ),
    ]);
    let lr_built = build(light_options(lazy_raw.path())).expect("lazy raw-HTML global build");
    let lazy_js = lr_built
        .js_client_output
        .as_ref()
        .expect("js client output")
        .files
        .iter()
        .find(|f| f.path.contains("lazy") && f.content.contains("function _m0_r("))
        .expect("lazy chunk file with _m0_r")
        .content
        .as_str();
    let m_idx = lazy_js.find("function _m0_r(").expect("lazy raw _m0_r");
    let y_idx = lazy_js.find("function _y0_r(").expect("lazy raw _y0_r");
    let p_idx = lazy_js.find("function _p0_r(").expect("lazy raw _p0_r");
    assert!(
        lazy_js[m_idx..y_idx].contains("}catch(_e){_dv(h,v,false);throw _e;}"),
        "lazy raw _m0_r must guard descendant global listeners: {}",
        &lazy_js[m_idx..y_idx]
    );
    assert!(
        lazy_js[y_idx..p_idx].contains("}catch(_e){_dv(h,v,false);throw _e;}"),
        "lazy raw _y0_r must guard descendant global listeners: {}",
        &lazy_js[y_idx..p_idx]
    );

    // 2. Reject `@window:*` / `@document:*` inside `<template w-inline>` body (on element & on `<if>`),
    //    even if the inline fragment is never invoked by any caller.
    let w_inline_el = create_app(&[
        ("index.html", "<p>ok</p>"),
        (
            "bad-frag/bad-frag.html",
            r#"<template w-inline><div @window:resize="{onResize()}">x</div></template>"#,
        ),
    ]);
    assert_code(
        build(light_options(w_inline_el.path())),
        webui_parser::codes::INVALID_GLOBAL_EVENT,
    );

    let w_inline_if = create_app(&[
        ("index.html", "<p>ok</p>"),
        (
            "bad-if-frag/bad-if-frag.html",
            r#"<template w-inline><if condition="open" @document:keydown="{onKey(e)}"><span>x</span></if></template>"#,
        ),
    ]);
    assert_code(
        build(light_options(w_inline_if.path())),
        webui_parser::codes::INVALID_GLOBAL_EVENT,
    );

    // 3. Reject `@window:*` / `@document:*` passed on a `<template w-inline>` callsite.
    let w_inline_call = create_app(&[
        ("index.html", "<ge-caller></ge-caller>"),
        (
            "ge-caller/ge-caller.html",
            r#"<ok-frag @window:resize="{onResize()}"></ok-frag>"#,
        ),
        (
            "ge-caller/ge-caller.ts",
            "export class GeCaller extends WebUIElement { onResize() {} }\nGeCaller.define('ge-caller');\n",
        ),
        (
            "ok-frag/ok-frag.html",
            "<template w-inline><button>ok</button></template>",
        ),
    ]);
    assert_code(
        build(light_options(w_inline_call.path())),
        webui_parser::codes::INVALID_GLOBAL_EVENT,
    );

    // 4. Reject `@window:*` / `@document:*` on `<template w-inline>` wrapper itself.
    let w_inline_root = create_app(&[
        ("index.html", "<p>ok</p>"),
        (
            "root-frag/root-frag.html",
            r#"<template w-inline @window:resize="{onResize()}"><span>x</span></template>"#,
        ),
    ]);
    assert_code(
        build(light_options(w_inline_root.path())),
        webui_parser::codes::INVALID_INLINE_FRAGMENT,
    );

    // 5. Reject `<if @window:*>` directly on an entry page (`index.html`).
    let page_if = create_app(&[(
        "index.html",
        r#"<!doctype html><html><body><if condition="open" @window:resize="{onResize()}">x</if></body></html>"#,
    )]);
    assert_code(
        build(light_options(page_if.path())),
        webui_parser::codes::INVALID_GLOBAL_EVENT,
    );

    // 6. Reject `<for @window:*>` directly on `<for>`.
    let for_global = create_app(&[
        ("index.html", "<gf-host></gf-host>"),
        (
            "gf-host/gf-host.html",
            r#"<for each="item in items" @document:keydown="{onKey(e)}"><div>{{item}}</div></for>"#,
        ),
        (
            "gf-host/gf-host.ts",
            "export class GfHost extends WebUIElement { onKey() {} }\nGfHost.define('gf-host');\n",
        ),
    ]);
    assert_code(
        build(light_options(for_global.path())),
        webui_parser::codes::INVALID_GLOBAL_EVENT,
    );
}
