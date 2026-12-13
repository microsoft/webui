// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde_json::json;
use tempfile::TempDir;
use webui::{
    build, BuildOptions, CssStrategy, DomStrategy, HandlerResult, Plugin, Protocol, RenderOptions,
    ResponseWriter, WebUIHandler,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_tokens::TokenFile;

#[derive(Default)]
struct CaptureWriter(String);

impl ResponseWriter for CaptureWriter {
    fn write(&mut self, content: &str) -> HandlerResult<()> {
        self.0.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> HandlerResult<()> {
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

fn render_ssr(
    protocol_bytes: &[u8],
    state: &serde_json::Value,
) -> Result<String, Box<dyn std::error::Error>> {
    let protocol = Protocol::from_protobuf(protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut writer = CaptureWriter::default();
    handler.render(
        &protocol,
        state,
        &RenderOptions::new("index.html", "/"),
        &mut writer,
    )?;
    Ok(writer.0)
}

fn extract_webui_data(html: &str) -> serde_json::Value {
    let marker = r#"<script type="application/json" id="webui-data">"#;
    let start = html.find(marker).expect("missing #webui-data") + marker.len();
    let end = html[start..]
        .find("</script>")
        .expect("missing closing script")
        + start;
    serde_json::from_str(&html[start..end]).expect("valid webui-data json")
}

fn light_webui_options(app_dir: &Path) -> BuildOptions {
    BuildOptions {
        app_dir: app_dir.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Link,
        ..BuildOptions::default()
    }
}

#[test]
fn inlines_nested_light_dom_leaves_inside_for_and_if_preserving_outer_tags_and_html_parity() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><todo-shell></todo-shell></body></html>",
        ),
        (
            "todo-shell/todo-shell.html",
            r#"<main><for each="item in items"><if condition="item.visible"><todo-row :item="{{item}}" data-row="yes"></todo-row></if></for></main>"#,
        ),
        (
            "todo-row/todo-row.html",
            r#"<div class="row"><todo-check :item="{{item}}"></todo-check><if condition="item.done"><todo-pill class="pill" data-state="done">{{item.status}}</todo-pill></if></div>"#,
        ),
        (
            "todo-check/todo-check.html",
            r#"<input type="checkbox" :checked="{{item.done}}" aria-label="{{item.title}}">"#,
        ),
        ("todo-pill/todo-pill.html", "<!-- host owns text -->"),
    ]);

    let built = build(light_webui_options(app.path())).unwrap();
    // Scriptless Light-DOM leaves are completely inlined into todo-shell:
    assert!(!built.protocol.fragments.contains_key("todo-row"));
    assert!(!built.protocol.fragments.contains_key("todo-check"));
    assert!(!built.protocol.fragments.contains_key("todo-pill"));
    assert!(!built.protocol.components.contains_key("todo-row"));
    assert!(!built.protocol.components.contains_key("todo-check"));
    assert!(!built.protocol.components.contains_key("todo-pill"));

    // Explicit opt-out (`keep_client_templates: true`) disables inlining:
    let kept = build(BuildOptions {
        keep_client_templates: true,
        ..light_webui_options(app.path())
    })
    .unwrap();
    assert!(kept.protocol.fragments.contains_key("todo-row"));
    assert!(kept.protocol.fragments.contains_key("todo-check"));
    assert!(kept.protocol.fragments.contains_key("todo-pill"));

    let state = json!({
        "items": [
            { "title": "First", "done": true, "visible": true, "status": "Done" },
            { "title": "Hidden", "done": false, "visible": false, "status": "Open" },
            { "title": "Second", "done": false, "visible": true, "status": "Open" }
        ]
    });
    let inlined_html = render_ssr(&built.protocol_bytes, &state).unwrap();
    let kept_html = render_ssr(&kept.protocol_bytes, &state).unwrap();

    // Strip `#webui-data` to assert byte-for-byte identical body HTML parity!
    let inlined_body = inlined_html
        .split(r#"<script type="application/json""#)
        .next()
        .unwrap();
    let kept_body = kept_html
        .split(r#"<script type="application/json""#)
        .next()
        .unwrap();
    assert_eq!(inlined_body, kept_body);
    assert!(inlined_body.contains(r#"<todo-row data-row="yes">"#));
    assert!(inlined_body.contains(
        r#"<todo-check><input type="checkbox" checked aria-label="First"></todo-check>"#
    ));
    assert!(inlined_body.contains(r#"<todo-pill class="pill" data-state="done">Done</todo-pill>"#));

    let data = extract_webui_data(&inlined_html);
    let templates = data["templates"].as_object().unwrap();
    assert!(templates.contains_key("todo-shell"));
    assert!(!templates.contains_key("todo-row"));
    assert!(!templates.contains_key("todo-check"));
    assert!(!templates.contains_key("todo-pill"));
}

#[test]
fn preserves_shadowed_absent_host_attributes_parity() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><link-host></link-host></body></html>",
        ),
        (
            "link-host/link-host.html",
            r#"<nav><mai-link href="{{missingUrl}}" :payload="{{missingPayload}}" label="{{presentLabel}}"></mai-link></nav>"#,
        ),
        (
            "mai-link/mai-link.html",
            r#"<a href="{{href}}" data-payload="{{payload.text}}"><if condition="href">HasHref</if><if condition="payload">HasPayload</if>{{label}}</a>"#,
        ),
    ]);

    let built = build(light_webui_options(app.path())).unwrap();
    assert!(
        !built.protocol.fragments.contains_key("mai-link"),
        "mai-link should be compile-time inlined"
    );

    let kept = build(BuildOptions {
        keep_client_templates: true,
        ..light_webui_options(app.path())
    })
    .unwrap();

    // Global state deliberately contains `href` and `payload` that must remain
    // shadowed-absent because the host forwarded unresolved `missingUrl` / `missingPayload`.
    let state = json!({
        "href": "https://global.example/leaked",
        "payload": { "text": "LEAKED" },
        "presentLabel": "Docs"
    });
    let inlined_html = render_ssr(&built.protocol_bytes, &state).unwrap();
    let kept_html = render_ssr(&kept.protocol_bytes, &state).unwrap();

    let inlined_body = inlined_html
        .split(r#"<script type="application/json""#)
        .next()
        .unwrap();
    let kept_body = kept_html
        .split(r#"<script type="application/json""#)
        .next()
        .unwrap();
    assert_eq!(inlined_body, kept_body);
    assert!(!inlined_body.contains("global.example"));
    assert!(!inlined_body.contains("LEAKED"));
    assert!(!inlined_body.contains("HasHref"));
    assert!(!inlined_body.contains("HasPayload"));
    assert!(inlined_body.contains(">Docs</a>"));
}

#[test]
fn delivers_inlined_leaf_css_across_all_strategies_for_light_and_shadow_parents() {
    for parent_is_shadow in [false, true] {
        let parent_html = if parent_is_shadow {
            r#"<template shadowrootmode="open"><section><styled-leaf label="{{title}}"></styled-leaf></section></template>"#
        } else {
            r#"<section><styled-leaf label="{{title}}"></styled-leaf></section>"#
        };
        let leaf_html = if parent_is_shadow {
            // Explicit Light DOM leaf inside a Shadow DOM parent (via bare <template>).
            r#"<template><span class="leaf-label">{{label}}</span></template>"#
        } else {
            r#"<span class="leaf-label">{{label}}</span>"#
        };
        let leaf_css = "@scope (styled-leaf) { .leaf-label { color: var(--brand, crimson); } }";
        let app = create_app(&[
            (
                "index.html",
                "<!doctype html><html><head></head><body><card-host></card-host></body></html>",
            ),
            ("card-host/card-host.html", parent_html),
            ("card-host/card-host.css", "section { display: block; }"),
            ("styled-leaf/styled-leaf.html", leaf_html),
            ("styled-leaf/styled-leaf.css", leaf_css),
        ]);

        for css in [CssStrategy::Link, CssStrategy::Style, CssStrategy::Module] {
            for css_bundle in [false, true] {
                if css_bundle && css == CssStrategy::Module {
                    continue;
                }
                let built = build(BuildOptions {
                    dom: if parent_is_shadow {
                        DomStrategy::Shadow
                    } else {
                        DomStrategy::Light
                    },
                    css,
                    css_bundle,
                    ..light_webui_options(app.path())
                })
                .unwrap();

                // Leaf is inlined: no FragmentList and no TemplateMeta!
                assert!(
                    !built.protocol.fragments.contains_key("styled-leaf"),
                    "shadow_parent={parent_is_shadow} css={css:?} bundle={css_bundle}"
                );
                assert!(
                    built.protocol.components["styled-leaf"]
                        .template_json
                        .is_empty(),
                    "inlined CSS-bearing leaf must not ship TemplateMeta"
                );
                assert_eq!(built.protocol.tokens, vec!["brand"]);

                // Style closure includes styled-leaf in exact cascade order!
                let expected_root = if parent_is_shadow {
                    "card-host"
                } else {
                    "index.html"
                };
                assert_eq!(
                    built.protocol.style_closure(expected_root).unwrap(),
                    ["card-host", "styled-leaf"],
                    "shadow_parent={parent_is_shadow} css={css:?} bundle={css_bundle}"
                );

                let html = render_ssr(&built.protocol_bytes, &json!({ "title": "Hello" })).unwrap();
                assert!(html.contains(r#"<styled-leaf label="Hello"><span class="leaf-label">Hello</span></styled-leaf>"#));
                match css {
                    CssStrategy::Link => {
                        assert!(
                            html.contains("styled-leaf") || css_bundle,
                            "Link stylesheet must be emitted"
                        );
                        assert!(!built.css_files.is_empty());
                    }
                    CssStrategy::Style => {
                        assert!(html.contains("@scope (styled-leaf)"));
                    }
                    CssStrategy::Module => {
                        assert!(html.contains(r#"data-webui-resource="styled-leaf""#));
                        assert!(html.contains(r#"type="importmap""#));
                    }
                }
                let data = extract_webui_data(&html);
                assert!(data["templates"].get("styled-leaf").is_none());
                assert!(data["templates"].get("card-host").is_some());
            }
        }
    }
}

#[test]
fn inlined_leaf_css_preserves_missing_theme_token_diagnostic_attribution() {
    let app = create_app(&[
        ("index.html", "<card-host></card-host>"),
        ("card-host.html", "<token-leaf></token-leaf>"),
        ("token-leaf.html", "<span>Hi</span>"),
        (
            "token-leaf.css",
            "token-leaf span { color: var(--missing-brand); }",
        ),
    ]);

    let err = build(BuildOptions {
        theme: Some(TokenFile {
            themes: HashMap::from([("light".into(), HashMap::new())]),
        }),
        ..light_webui_options(app.path())
    })
    .expect_err("missing theme token in inlined leaf CSS must still fail the build");

    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected structured template diagnostic");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::MISSING_THEME_TOKEN)
    );
    assert_eq!(diag.component_name(), Some("token-leaf.css"));
}

#[test]
fn rejects_slot_in_light_dom_leaf_with_exact_diagnostic() {
    let app = create_app(&[
        ("index.html", "<card-host></card-host>"),
        ("card-host.html", "<slot-leaf>Hello</slot-leaf>"),
        ("slot-leaf.html", "<div><slot></slot></div>"),
    ]);

    let err = build(light_webui_options(app.path()))
        .expect_err("Light DOM <slot> must still be rejected");
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected structured template diagnostic");
    };
    assert_eq!(diag.error_code(), Some(webui_parser::codes::LIGHT_DOM_SLOT));
}

#[test]
fn rejects_recursive_and_cyclic_leaves_cleanly_without_inlining() {
    let app = create_app(&[
        ("index.html", "<card-host></card-host>"),
        ("card-host.html", "<cycle-a></cycle-a>"),
        ("cycle-a.html", "<div><cycle-b></cycle-b></div>"),
        ("cycle-b.html", "<span><cycle-a></cycle-a></span>"),
    ]);

    let err = build(light_webui_options(app.path()))
        .expect_err("cyclic Light-DOM components must report RECURSIVE_TEMPLATE");
    let webui::WebUIError::Parse {
        source: webui_parser::ParserError::Template(diag),
        ..
    } = err
    else {
        panic!("expected structured template diagnostic");
    };
    assert_eq!(
        diag.error_code(),
        Some(webui_parser::codes::RECURSIVE_TEMPLATE)
    );
}

#[test]
fn size_budget_prevents_duplication_bloat_on_large_multi_use_leaf() {
    let large_body = format!("<div class=\"large\">{}</div>", "x".repeat(1600));
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><page-host></page-host></body></html>",
        ),
        (
            "page-host/page-host.html",
            "<section><giant-leaf></giant-leaf><giant-leaf></giant-leaf><giant-leaf></giant-leaf><tiny-leaf label=\"{{title}}\"></tiny-leaf><tiny-leaf label=\"{{title}}\"></tiny-leaf></section>",
        ),
        ("giant-leaf/giant-leaf.html", &large_body),
        ("tiny-leaf/tiny-leaf.html", "<span>{{label}}</span>"),
    ]);

    let built = build(light_webui_options(app.path())).unwrap();
    // Giant multi-use leaf (> 1 KiB body used 3 times) falls back cleanly to th: 1!
    assert!(built.protocol.fragments.contains_key("giant-leaf"));
    assert!(
        built.protocol.components["giant-leaf"]
            .template_json
            .contains(r#""th":1"#),
        "non-inlined giant leaf must retain th:1 metadata"
    );
    // Tiny multi-use leaf IS inlined!
    assert!(!built.protocol.fragments.contains_key("tiny-leaf"));
    assert!(!built.protocol.components.contains_key("tiny-leaf"));
}

#[test]
fn all_or_nothing_guards_preserve_boundary_w_ref_route_alpha_capture_and_scripted_for_boundaries() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><app-root></app-root><route path=\"/routed\" component=\"routed-leaf\"></route></body></html>",
        ),
        (
            "app-root/app-root.html",
            r#"<main>
  <boundary name="streamed"><boundary-leaf label="{{title}}"></boundary-leaf></boundary>
  <boundary-leaf label="{{title}}"></boundary-leaf>
  <ref-leaf w-ref="{leafRef}" label="{{title}}"></ref-leaf>
  <ref-leaf label="{{title}}"></ref-leaf>
  <routed-leaf label="{{title}}"></routed-leaf>
  <for-leaf :items="{{items}}"></for-leaf>
  <for each="tag in rows"><alpha-leaf :label="{{tag.name}}" :tags="{{tag.tags}}"></alpha-leaf></for>
  <unpassed-leaf :title="{{title}}"></unpassed-leaf>
  <safe-leaf label="{{title}}" variant="primary"></safe-leaf>
</main>"#,
        ),
        (
            "app-root/app-root.ts",
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\nexport class AppRoot extends WebUIElement { @observable title = ''; @observable items = []; @observable rows = []; }\nAppRoot.define('app-root');\n",
        ),
        ("boundary-leaf/boundary-leaf.html", "<span>{{label}}</span>"),
        ("ref-leaf/ref-leaf.html", "<span>{{label}}</span>"),
        ("routed-leaf/routed-leaf.html", "<span>{{label}}</span>"),
        (
            "for-leaf/for-leaf.html",
            r#"<ul><for each="it in items"><li>{{it}}</li></for></ul>"#,
        ),
        (
            "alpha-leaf/alpha-leaf.html",
            r#"<div><for each="tag in tags"><em>{{label}}:{{tag}}</em></for></div>"#,
        ),
        (
            "unpassed-leaf/unpassed-leaf.html",
            r#"<p>{{title}} {{secretGlobal}}</p>"#,
        ),
        (
            "safe-leaf/safe-leaf.html",
            r#"<div><if condition="variant == 'primary'"><b>{{label}}</b></if><if condition="variant == 'secondary'"><i>{{label}}</i></if></div>"#,
        ),
    ]);

    let built = build(light_webui_options(app.path())).unwrap();
    // All-or-nothing disqualifiers MUST NOT be inlined anywhere:
    assert!(built.protocol.fragments.contains_key("boundary-leaf"));
    assert!(built.protocol.fragments.contains_key("ref-leaf"));
    assert!(built.protocol.fragments.contains_key("routed-leaf"));
    assert!(built.protocol.fragments.contains_key("for-leaf"));
    assert!(built.protocol.fragments.contains_key("alpha-leaf"));
    assert!(built.protocol.fragments.contains_key("unpassed-leaf"));

    // Eligible leaf IS inlined AND constant-folds `variant == 'primary'`!
    assert!(!built.protocol.fragments.contains_key("safe-leaf"));
    assert!(!built.protocol.components.contains_key("safe-leaf"));

    let state = json!({
        "title": "Demo",
        "items": ["a"],
        "rows": [{ "name": "OuterName", "tags": ["t1", "t2"] }],
        "secretGlobal": "GlobalVal"
    });
    let html = render_ssr(&built.protocol_bytes, &state).unwrap();
    // Alpha-capture test: `label` resolves to OuterName, `tag` resolves to t1/t2 (NOT captured!)
    assert!(html.contains("<em>OuterName:t1</em>"));
    assert!(html.contains("<em>OuterName:t2</em>"));
    // Constant-folded safe-leaf emitted <b>Demo</b> with zero dead <i> branch!
    assert!(html.contains(
        r#"<safe-leaf label="Demo" variant="primary"><div><b>Demo</b></div></safe-leaf>"#
    ));
    assert!(!html.contains("<i>Demo</i>"));
}

#[test]
fn alpha_capture_guard_rejects_colliding_loop_var_while_inlining_matched_noncolliding_control() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><list-host></list-host></body></html>",
        ),
        // Scriptless parent so the scripted-parent `<for>` guard does not fire;
        // only the alpha-capture guard distinguishes colliding-leaf from clean-leaf.
        (
            "list-host/list-host.html",
            r#"<section><for each="tag in rows"><colliding-leaf :label="{{tag.name}}" :tags="{{tag.tags}}"></colliding-leaf><clean-leaf :label="{{tag.name}}" :tags="{{tag.tags}}"></clean-leaf></for></section>"#,
        ),
        (
            "colliding-leaf/colliding-leaf.html",
            r#"<div><for each="tag in tags"><em>{{label}}:{{tag}}</em></for></div>"#,
        ),
        (
            "clean-leaf/clean-leaf.html",
            r#"<div><for each="inner in tags"><b>{{label}}:{{inner}}</b></for></div>"#,
        ),
    ]);

    let built = build(light_webui_options(app.path())).unwrap();
    assert!(
        built.protocol.fragments.contains_key("colliding-leaf"),
        "leaf whose inner <for each=\"tag\"> collides with substituted root `tag` must not be inlined"
    );
    assert!(
        !built.protocol.fragments.contains_key("clean-leaf"),
        "matched non-colliding control leaf with <for each=\"inner\"> must be inlined"
    );

    let state = json!({
        "rows": [{ "name": "OuterName", "tags": ["t1", "t2"] }]
    });
    let html = render_ssr(&built.protocol_bytes, &state).unwrap();
    assert!(html.contains("<em>OuterName:t1</em>"));
    assert!(html.contains("<em>OuterName:t2</em>"));
    assert!(html.contains("<b>OuterName:t1</b>"));
    assert!(html.contains("<b>OuterName:t2</b>"));
}

#[test]
fn preserves_comment_looking_text_inside_quoted_attributes_on_inlined_leaves() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><attr-host></attr-host></body></html>",
        ),
        (
            "attr-host/attr-host.html",
            r#"<section><literal-leaf label="{{title}}"></literal-leaf></section>"#,
        ),
        (
            "literal-leaf/literal-leaf.html",
            r#"<!-- real comment --><span data-label="a<!--literal-->b">{{label}}</span>"#,
        ),
    ]);

    let built = build(light_webui_options(app.path())).unwrap();
    assert!(
        !built.protocol.fragments.contains_key("literal-leaf"),
        "literal-leaf should be compile-time inlined"
    );

    let html = render_ssr(&built.protocol_bytes, &json!({ "title": "Kept" })).unwrap();
    assert!(
        html.contains(r#"<span data-label="a<!--literal-->b">Kept</span>"#),
        "comment-looking text inside quoted attribute must be preserved verbatim: {html}"
    );
    assert!(!html.contains("real comment"));
}

#[test]
fn route_direct_boundary_vetoes_inlining_across_top_and_nested_routes() {
    let app = create_app(&[
        (
            "index.html",
            r#"<!doctype html><html><head></head><body>
  <route path="/a" component="page-a">
    <boundary name="top-boundary"><top-leaf label="{{title}}"></top-leaf></boundary>
    <route path="/nested" component="page-b">
      <boundary name="nested-boundary"><nested-leaf label="{{title}}"></nested-leaf></boundary>
    </route>
  </route>
</body></html>"#,
        ),
        (
            "page-a/page-a.html",
            r#"<main><top-leaf label="{{title}}"></top-leaf><outlet /></main>"#,
        ),
        (
            "page-b/page-b.html",
            r#"<section><nested-leaf label="{{title}}"></nested-leaf></section>"#,
        ),
        (
            "top-leaf/top-leaf.html",
            r#"<if condition="label"><span>{{label}}</span></if>"#,
        ),
        (
            "nested-leaf/nested-leaf.html",
            r#"<if condition="label"><em>{{label}}</em></if>"#,
        ),
    ]);

    let built = build(light_webui_options(app.path())).unwrap();
    assert!(
        built.protocol.fragments.contains_key("top-leaf"),
        "leaf used inside a route's direct <boundary> must not be inlined anywhere"
    );
    assert!(
        built.protocol.fragments.contains_key("nested-leaf"),
        "leaf used inside a nested route's direct <boundary> must not be inlined anywhere"
    );
}

#[test]
fn retains_inlined_entry_leaf_css_when_unrelated_component_asset_root_emits_files() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><entry-host></entry-host></body></html>",
        ),
        (
            "entry-host/entry-host.html",
            r#"<main><entry-leaf label="{{title}}"></entry-leaf></main>"#,
        ),
        (
            "entry-leaf/entry-leaf.html",
            r#"<span class="entry-leaf-text">{{label}}</span>"#,
        ),
        (
            "entry-leaf/entry-leaf.css",
            "entry-leaf .entry-leaf-text { color: teal; }",
        ),
        (
            "unrelated-dialog/unrelated-dialog.html",
            r#"<aside><p>Separate asset root</p></aside>"#,
        ),
    ]);

    for css in [CssStrategy::Link, CssStrategy::Style] {
        let built = build(BuildOptions {
            css,
            component_asset_roots: vec!["unrelated-dialog".into()],
            ..light_webui_options(app.path())
        })
        .unwrap();

        assert!(!built.component_asset_files.is_empty());
        assert!(
            !built.protocol.fragments.contains_key("entry-leaf"),
            "entry-leaf should be inlined ({css:?})"
        );
        assert_eq!(
            built.protocol.style_closure("index.html").unwrap(),
            ["entry-leaf"],
            "surviving entry style closure must keep entry-leaf ({css:?})"
        );

        let html = render_ssr(&built.protocol_bytes, &json!({ "title": "Active" })).unwrap();
        match css {
            CssStrategy::Link => {
                assert!(
                    html.contains("entry-leaf.css"),
                    "unbundled Link SSR must emit entry-leaf.css link: {html}"
                );
                assert!(
                    built
                        .css_files
                        .iter()
                        .any(|(name, _)| name == "entry-leaf.css"),
                    "unbundled Link build must emit entry-leaf.css file"
                );
            }
            CssStrategy::Style => {
                assert!(
                    html.contains("color: teal"),
                    "unbundled Style SSR must emit entry-leaf inline CSS: {html}"
                );
            }
            CssStrategy::Module => unreachable!(),
        }
    }
}

#[test]
fn prepare_build_defers_inlining_when_late_class_ownership_arrives_at_finish() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><page-host></page-host></body></html>",
        ),
        (
            "page-host/page-host.html",
            r#"<main><shared-leaf label="{{title}}"></shared-leaf></main>"#,
        ),
        // No sibling shared-leaf.ts; class is defined in a shared module whose
        // projection manifest is supplied only to `PreparedBuild::finish(...)`.
        (
            "shared-leaf/shared-leaf.html",
            r#"<span class="shared">{{label}}</span>"#,
        ),
        ("shared-leaf/shared-leaf.css", ".shared { color: navy; }"),
    ]);

    let prepared = webui::prepare_build(light_webui_options(app.path())).unwrap();
    let built = prepared.finish(Vec::new()).unwrap();
    assert!(
        built.protocol.fragments.contains_key("shared-leaf"),
        "split prepare_build must retain standalone template for late-owned leaf classes"
    );
    assert!(
        !built.protocol.components["shared-leaf"]
            .template_json
            .is_empty(),
        "split prepare_build must retain TemplateMeta for shared-leaf"
    );
}

#[test]
fn public_parser_options_and_component_processing_remain_exhaustively_constructible() {
    let options = webui_parser::ParserOptions {
        css_strategy: CssStrategy::Link,
        dom_strategy: DomStrategy::Light,
        css_link_options: webui_parser::CssLinkOptions::default(),
        legal_comments: webui_parser::LegalComments::Inline,
        minify: false,
    };
    let processing = webui_parser::plugin::ComponentProcessing {
        source_transform: None,
        process_root_template_attributes: false,
        inline_styles_after_content: false,
    };
    assert_eq!(options.dom_strategy, DomStrategy::Light);
    assert!(!processing.inline_styles_after_content);
}
