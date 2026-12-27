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
    assert!(data.get("templates").is_none());
    assert!(built.protocol.components.contains_key("todo-shell"));
    assert!(!built.protocol.components.contains_key("todo-row"));
    assert!(!built.protocol.components.contains_key("todo-check"));
    assert!(!built.protocol.components.contains_key("todo-pill"));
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
            r#"<a href="{{href}}" data-payload="{{payload}}"><if condition="href">HasHref</if><if condition="payload">HasPayload</if>{{label}}</a>"#,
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

fn extract_stylesheet_hrefs(html_region: &str) -> Vec<String> {
    let mut hrefs = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = html_region[cursor..].find("<link") {
        let start = cursor + rel;
        let Some(end_rel) = html_region[start..].find('>') else {
            break;
        };
        let tag = &html_region[start..=start + end_rel];
        cursor = start + end_rel + 1;
        if !tag.contains(r#"rel="stylesheet""#) {
            continue;
        }
        if let Some(href_pos) = tag.find(r#"href=""#) {
            let value_start = href_pos + r#"href=""#.len();
            if let Some(value_end) = tag[value_start..].find('"') {
                hrefs.push(tag[value_start..value_start + value_end].to_string());
            }
        }
    }
    hrefs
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
                        let applying_region = if parent_is_shadow {
                            let start = html
                                .find(r#"<template shadowrootmode="open">"#)
                                .expect("shadow root template must exist");
                            let end = html[start..]
                                .find("</template>")
                                .expect("shadow root closing tag must exist")
                                + start;
                            &html[start..end]
                        } else {
                            let start = html.find("<head>").expect("document <head> must exist");
                            let end = html[start..]
                                .find("</head>")
                                .expect("document </head> must exist")
                                + start;
                            &html[start..end]
                        };
                        let linked_hrefs = extract_stylesheet_hrefs(applying_region);
                        assert!(
                            !linked_hrefs.is_empty(),
                            "expected applying rel=\"stylesheet\" link (shadow={parent_is_shadow}, bundle={css_bundle}): {applying_region}"
                        );
                        let css_by_name: HashMap<&str, &str> = built
                            .css_files
                            .iter()
                            .map(|(name, content)| (name.as_str(), content.as_str()))
                            .collect();
                        let combined_linked_css: String = linked_hrefs
                            .iter()
                            .map(|href| {
                                let filename =
                                    href.trim_start_matches("./").trim_start_matches('/');
                                *css_by_name.get(filename).unwrap_or_else(|| {
                                    panic!(
                                        "linked stylesheet '{href}' missing from built.css_files: {:?}",
                                        css_by_name.keys().collect::<Vec<_>>()
                                    )
                                })
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        let parent_pos = combined_linked_css
                            .find("section { display: block; }")
                            .expect("applying linked CSS must include parent rule");
                        let leaf_pos = combined_linked_css
                            .find("@scope (styled-leaf)")
                            .expect("applying linked CSS must include inlined leaf rule");
                        assert!(
                            parent_pos < leaf_pos,
                            "parent rule must precede inlined leaf rule in linked cascade order"
                        );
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
                assert!(data.get("templates").is_none());
                assert!(!built.protocol.fragments.contains_key("styled-leaf"));
                assert!(built.protocol.components["styled-leaf"]
                    .template_json
                    .is_empty());
                assert!(built.protocol.components.contains_key("card-host"));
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
        built.protocol.components["giant-leaf"].is_template_host
            && built.protocol.components["giant-leaf"]
                .template_json
                .is_empty(),
        "non-inlined giant leaf must retain is_template_host flag with dead template_json stripped"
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
    // Constant-folded safe-leaf emitted <b>Demo</b> and kept the compiled false
    // branch as an empty conditional marker (matching non-inlined `<if>`).
    assert!(html.contains(
        r#"<safe-leaf label="Demo" variant="primary"><div><b>Demo</b><!--wc--><!--/wc--></div></safe-leaf>"#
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
fn prepare_build_inlines_pure_leaves_and_preserves_shared_or_late_manifest_classes() {
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };

    // 1. Pure scriptless leaf in `prepare_build()` -> inlined!
    let pure_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><page-host></page-host></body></html>",
        ),
        (
            "page-host/page-host.html",
            r#"<main><pure-leaf label="{{title}}"></pure-leaf></main>"#,
        ),
        (
            "pure-leaf/pure-leaf.html",
            r#"<span class="shared">{{label}}</span>"#,
        ),
        ("pure-leaf/pure-leaf.css", ".shared { color: navy; }"),
    ]);
    let pure_built = webui::prepare_build(light_webui_options(pure_app.path()))
        .unwrap()
        .finish(Vec::new())
        .unwrap();
    assert!(
        !pure_built.protocol.fragments.contains_key("pure-leaf"),
        "prepare_build() must inline pure scriptless Light-DOM leaves"
    );
    assert_eq!(
        pure_built.protocol.style_closure("index.html").unwrap(),
        ["pure-leaf"]
    );

    // 2. Non-sibling shared.ts inside app_dir calling SharedLeaf.define('shared-leaf') -> retained!
    let local_shared_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><page-host></page-host></body></html>",
        ),
        (
            "page-host/page-host.html",
            r#"<main><shared-leaf label="{{title}}"></shared-leaf></main>"#,
        ),
        (
            "shared.ts",
            "class SharedLeaf extends HTMLElement { static define(_t: string) {} }\nSharedLeaf.define('shared-leaf');\n",
        ),
        (
            "shared-leaf/shared-leaf.html",
            r#"<span class="shared">{{label}}</span>"#,
        ),
        ("shared-leaf/shared-leaf.css", ".shared { color: navy; }"),
    ]);
    let local_shared_built = webui::prepare_build(light_webui_options(local_shared_app.path()))
        .unwrap()
        .finish(Vec::new())
        .unwrap();
    assert!(
        local_shared_built
            .protocol
            .fragments
            .contains_key("shared-leaf"),
        "local shared.ts define('shared-leaf') must retain standalone template"
    );
    assert!(local_shared_built.protocol.components["shared-leaf"].has_client_template);
    assert!(local_shared_built.protocol.components["shared-leaf"]
        .template_json
        .is_empty());

    // 3. Late manifest supplied only to finish(...) claiming shared-leaf -> dematerialized cleanly!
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
        r#"<span class="shared">{{label}}</span>"#,
    )
    .unwrap();
    fs::write(
        app_dir.join("shared-leaf/shared-leaf.css"),
        ".shared { color: navy; }",
    )
    .unwrap();
    let ext_ts = b"export {};";
    let out_js = b"bundle-bytes";
    fs::write(late_root.path().join("external-shared.ts"), ext_ts).unwrap();
    fs::write(late_root.path().join("bundle.js"), out_js).unwrap();

    // Control finish with no late manifest proves `shared-leaf` was inlined at prepare_build().
    let control = webui::prepare_build(light_webui_options(&app_dir))
        .unwrap()
        .finish(Vec::new())
        .unwrap();
    assert!(
        !control.protocol.fragments.contains_key("shared-leaf"),
        "shared-leaf must be inlined during prepare_build() before late manifest arrives"
    );

    let prepared = webui::prepare_build(light_webui_options(&app_dir)).unwrap();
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
        inputs: std::collections::BTreeMap::from([("external-shared.ts".to_string(), sha(ext_ts))]),
        outputs: std::collections::BTreeMap::from([("bundle.js".to_string(), sha(out_js))]),
        components: std::collections::BTreeMap::from([(
            "shared-leaf".to_string(),
            ProjectionComponent {
                module: "external-shared.ts".to_string(),
                outputs: vec!["bundle.js".to_string()],
                hydration_keys: Vec::new(),
                navigation_keys: Vec::new(),
                attr_properties: std::collections::BTreeMap::new(),
            },
        )]),
        entry_closures: std::collections::BTreeMap::new(),
    };
    manifest.build_id = manifest.compute_build_id();
    let built = prepared
        .finish(vec![webui::ProjectionManifestSource::Inline {
            manifest_path: late_root.path().join("projection.json"),
            json: serde_json::to_string(&manifest).unwrap(),
        }])
        .unwrap();
    assert!(
        built.protocol.fragments.contains_key("shared-leaf"),
        "late manifest claiming shared-leaf at finish() must dematerialize standalone template"
    );
    assert!(
        built.protocol.components["shared-leaf"].has_client_template
            && built.protocol.components["shared-leaf"]
                .template_json
                .is_empty(),
        "late manifest claiming shared-leaf must retain compiled WebUI template flag with dead template_json stripped"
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

#[test]
fn boolean_binding_and_compound_condition_semantics_preserve_ssr_parity() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><cond-host></cond-host></body></html>",
        ),
        (
            "cond-host/cond-host.html",
            concat!(
                "<main>",
                r#"<bool-leaf ?active="{{count == 1}}"></bool-leaf>"#,
                r#"<cmp-leaf :count="{{count}}" ?show="{{show}}"></cmp-leaf>"#,
                r#"<or-leaf variant="yes"></or-leaf>"#,
                r#"<quote-leaf status="a&quot;b" :expected="{{expected}}"></quote-leaf>"#,
                "</main>",
            ),
        ),
        (
            "bool-leaf/bool-leaf.html",
            r#"<if condition="!active"><span class="inactive">off</span></if>"#,
        ),
        (
            "cmp-leaf/cmp-leaf.html",
            r#"<if condition="count > 0 && show"><button ?disabled="{{count > 0}}">go</button></if>"#,
        ),
        (
            "or-leaf/or-leaf.html",
            r#"<if condition="missingX == 'a' || variant == 'yes'"><span class="or-hit">hit</span></if>"#,
        ),
        (
            "quote-leaf/quote-leaf.html",
            r#"<if condition="status == expected"><span class="q">ok</span></if>"#,
        ),
    ]);

    let inlined = webui::build(light_webui_options(app.path())).unwrap();
    let mut base_opts = light_webui_options(app.path());
    base_opts.keep_client_templates = true;
    let baseline = webui::build(base_opts).unwrap();

    // `cmp-leaf` (with `>` and `&&`) inlines cleanly; `bool-leaf` (predicate
    // boolean binding), `or-leaf` (predicate || true), and `quote-leaf` (literal
    // containing `"` in condition) conservatively fall back.
    assert!(
        !inlined.protocol.fragments.contains_key("cmp-leaf"),
        "cmp-leaf with `>` and `&&` must inline without breaking condition parsing"
    );
    assert!(
        inlined.protocol.fragments.contains_key("bool-leaf"),
        "predicate ?active binding must not inline across evaluation boundary"
    );
    assert!(
        inlined.protocol.fragments.contains_key("or-leaf"),
        "predicate || true fold must not drop missing-operand error semantics"
    );
    assert!(
        inlined.protocol.fragments.contains_key("quote-leaf"),
        "serialized condition containing '\"' must fall back cleanly"
    );

    for state in [
        json!({ "show": true, "expected": "a\"b" }),
        json!({ "count": 2, "show": true, "expected": "other" }),
        json!({ "count": 1, "show": false, "expected": "a\"b" }),
        json!({ "count": 0, "show": true, "missingX": "a", "expected": "other" }),
    ] {
        let html_inlined = render_ssr(&inlined.protocol_bytes, &state).unwrap();
        let html_baseline = render_ssr(&baseline.protocol_bytes, &state).unwrap();
        assert_eq!(
            strip_webui_data(&html_inlined),
            strip_webui_data(&html_baseline),
            "SSR parity failed for state {state}"
        );
    }
}

#[test]
fn whitespace_call_site_children_static_newlines_and_mixed_attr_entities_preserve_parity() {
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><ws-host></ws-host></body></html>",
        ),
        (
            "ws-host/ws-host.html",
            concat!(
                "<main>",
                "<space-leaf></space-leaf>",
                "<sep-leaf> </sep-leaf>B",
                r#"<nl-leaf label="&#10;"></nl-leaf>"#,
                r#"<ent-leaf title="A &amp; {{name}}" label="X &amp; Y" who="{{name}}"></ent-leaf>"#,
                "</main>",
            ),
        ),
        ("space-leaf/space-leaf.html", "<template> </template>"),
        (
            "sep-leaf/sep-leaf.html",
            "<template><span>A</span></template>",
        ),
        (
            "nl-leaf/nl-leaf.html",
            "<template><span>{{label}}</span></template>",
        ),
        (
            "ent-leaf/ent-leaf.html",
            r#"<template><span aria-label="{{label}} &amp; {{who}}">{{label}}</span></template>"#,
        ),
    ]);

    let inlined = webui::build(light_webui_options(app.path())).unwrap();
    let mut base_opts = light_webui_options(app.path());
    base_opts.keep_client_templates = true;
    let baseline = webui::build(base_opts).unwrap();

    assert!(!inlined.protocol.fragments.contains_key("space-leaf"));
    assert!(!inlined.protocol.fragments.contains_key("sep-leaf"));
    assert!(!inlined.protocol.fragments.contains_key("ent-leaf"));
    assert!(
        inlined.protocol.fragments.contains_key("nl-leaf"),
        "static prop newline in text position must not fold into formatting whitespace"
    );

    let state = json!({ "name": "Alice & Bob" });
    let html_inlined = render_ssr(&inlined.protocol_bytes, &state).unwrap();
    let html_baseline = render_ssr(&baseline.protocol_bytes, &state).unwrap();
    assert_eq!(
        strip_webui_data(&html_inlined),
        strip_webui_data(&html_baseline)
    );
    assert!(html_inlined.contains("<space-leaf> </space-leaf>"));
    assert!(html_inlined.contains("<sep-leaf><span>A</span> </sep-leaf>B"));
    assert!(html_inlined.contains("<span>\n</span>"));
    assert!(html_inlined.contains(r#"title="A &amp; Alice &amp; Bob""#));
    assert!(html_inlined.contains(r#"aria-label="X &amp; Y &amp; Alice &amp; Bob""#));
}

#[test]
fn if_validation_false_branch_css_custom_bool_shadowing_and_dotted_fallback_preserve_parity() {
    // 1. Invalid `<if>` attribute inside an eligible leaf must still report error.
    let bad_if_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><bad-if-host></bad-if-host></body></html>",
        ),
        (
            "bad-if-host/bad-if-host.html",
            "<bad-if-leaf></bad-if-leaf>",
        ),
        (
            "bad-if-leaf/bad-if-leaf.html",
            r#"<if condition="show" id="bad"><span>nope</span></if>"#,
        ),
    ]);
    let err = webui::build(light_webui_options(bad_if_app.path()))
        .unwrap_err()
        .chain_message();
    assert!(
        err.contains("id"),
        "expected invalid <if> attribute error: {err}"
    );

    // 2. False branch CSS preservation, custom `?active` shadowing, and dotted fallback.
    let app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><sem-host></sem-host></body></html>",
        ),
        (
            "sem-host/sem-host.html",
            concat!(
                "<main>",
                r#"<false-branch-leaf variant="secondary"></false-branch-leaf>"#,
                r#"<bool-wrap-leaf variant="secondary"></bool-wrap-leaf>"#,
                r#"<dotted-leaf :item="{{record}}"></dotted-leaf>"#,
                "</main>",
            ),
        ),
        (
            "false-branch-leaf/false-branch-leaf.html",
            r#"<if condition="variant == 'primary'"><branch-styled></branch-styled></if>"#,
        ),
        ("branch-styled/branch-styled.html", "<p>styled</p>"),
        (
            "branch-styled/branch-styled.css",
            "branch-styled { color: teal; }",
        ),
        (
            "bool-wrap-leaf/bool-wrap-leaf.html",
            r#"<scripted-child ?active="{{variant == 'primary'}}"></scripted-child>"#,
        ),
        (
            "scripted-child/scripted-child.html",
            r#"<if condition="active"><span class="is-active">ON</span></if>"#,
        ),
        ("scripted-child/scripted-child.ts", "export {};"),
        (
            "dotted-leaf/dotted-leaf.html",
            r#"<span class="dotted">{{item.name}}</span>"#,
        ),
    ]);

    let inlined = webui::build(light_webui_options(app.path())).unwrap();
    let mut base_opts = light_webui_options(app.path());
    base_opts.keep_client_templates = true;
    let baseline = webui::build(base_opts).unwrap();

    // Statically false branch retains `branch-styled`'s CSS in style closures.
    assert!(
        inlined
            .protocol
            .style_closures
            .get("index.html")
            .is_some_and(|c| c.component_tags.iter().any(|t| t == "branch-styled")),
        "false <if> branch must still contribute child CSS to style_closures"
    );
    assert!(inlined.protocol.fragments.contains_key("bool-wrap-leaf"));
    assert!(inlined.protocol.fragments.contains_key("dotted-leaf"));

    let state = json!({
        "active": true,
        "record": {},
        "item": { "name": "global" }
    });
    let html_inlined = render_ssr(&inlined.protocol_bytes, &state).unwrap();
    let html_baseline = render_ssr(&baseline.protocol_bytes, &state).unwrap();
    let body_inlined = strip_webui_data(&html_inlined);
    let body_baseline = strip_webui_data(&html_baseline);
    assert_eq!(body_inlined, body_baseline);
    assert!(!body_inlined.contains("is-active"));
    assert!(body_inlined.contains(r#"<span class="dotted">global</span>"#));
}

#[test]
fn post_substitution_aggregate_budget_and_css_token_definition_scope_guards() {
    // 1. Small leaf duplicated across 10 parents with 2 KiB static prop must be rejected.
    let big_label = "x".repeat(2048);
    let mut files: Vec<(String, String)> = Vec::new();
    let mut entry_body = String::new();
    for i in 0..10 {
        let parent = format!("budget-parent-{i}");
        entry_body.push_str(&format!("<{parent}></{parent}>"));
        files.push((
            format!("{parent}/{parent}.html"),
            format!(r#"<div><dup-leaf label="{big_label}"></dup-leaf></div>"#),
        ));
    }
    files.push((
        "index.html".to_string(),
        format!("<!doctype html><html><head></head><body>{entry_body}</body></html>"),
    ));
    files.push((
        "dup-leaf/dup-leaf.html".to_string(),
        "<span>{{label}}{{label}}</span>".to_string(),
    ));
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let budget_app = create_app(&refs);
    let built_budget = webui::build(light_webui_options(budget_app.path())).unwrap();
    assert!(
        built_budget.protocol.fragments.contains_key("dup-leaf"),
        "post-substitution aggregate growth budget must reject small leaf inflated by large static props"
    );

    // 2. Outer leaf defining `--brand` wrapping inner leaf using `var(--brand)` keeps
    // outer leaf materialized so token-definition ancestry scope is preserved.
    let token_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><tok-host></tok-host></body></html>",
        ),
        ("tok-host/tok-host.html", "<outer-tok></outer-tok>"),
        ("outer-tok/outer-tok.html", "<inner-tok></inner-tok>"),
        ("outer-tok/outer-tok.css", ":root { --brand: #005fb8; }"),
        ("inner-tok/inner-tok.html", "<span>hi</span>"),
        (
            "inner-tok/inner-tok.css",
            "inner-tok { color: var(--brand); }",
        ),
    ]);
    let mut token_opts = light_webui_options(token_app.path());
    token_opts.theme = Some(TokenFile {
        themes: HashMap::from([("light".into(), HashMap::new())]),
    });
    let built_tok = webui::build(token_opts).unwrap();
    assert!(
        built_tok.protocol.fragments.contains_key("outer-tok"),
        "component defining CSS custom properties must stay materialized"
    );
    assert!(
        !built_tok.protocol.fragments.contains_key("inner-tok"),
        "pure CSS consumer leaf without definitions can still inline"
    );
}

#[test]
fn low_level_parser_is_opt_in_multi_entry_dematerializes_and_diagnostics_keep_exact_locations() {
    // 1. Low-level `HtmlParser::with_plugin_options(WebUIParserPlugin)` defaults to opt-in (false).
    let mut default_parser = webui_parser::HtmlParser::with_plugin_options(
        Box::new(webui_parser::plugin::webui::WebUIParserPlugin::new()),
        webui_parser::ParserOptions {
            css_strategy: CssStrategy::Style,
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        },
    );
    default_parser
        .component_registry_mut()
        .register_component(webui_parser::ComponentRegistration {
            tag_name: "p-host",
            html_content: r#"<p-leaf label="{{x}}"></p-leaf>"#,
            css_content: None,
            is_client_owned: false,
            script_path: None,
        })
        .unwrap();
    default_parser
        .component_registry_mut()
        .register_component(webui_parser::ComponentRegistration {
            tag_name: "p-leaf",
            html_content: "<span>{{label}}</span>",
            css_content: Some("p-leaf { color: green; }"),
            is_client_owned: false,
            script_path: None,
        })
        .unwrap();
    default_parser
        .parse("index.html", "<p-host></p-host>")
        .unwrap();
    assert!(
        default_parser.has_fragment("p-leaf"),
        "low-level HtmlParser must leave Light-DOM inlining opt-in so callers do not drop leaf CSS"
    );

    // 2. Multi-entry parse on an opted-in parser dematerializes previously inlined leaves cleanly.
    let mut multi = webui_parser::HtmlParser::with_plugin_options(
        Box::new(webui_parser::plugin::webui::WebUIParserPlugin::new()),
        webui_parser::ParserOptions {
            css_strategy: CssStrategy::Style,
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        },
    );
    multi.set_inline_scriptless_light_dom(true);
    multi
        .component_registry_mut()
        .register_component(webui_parser::ComponentRegistration {
            tag_name: "parent-card",
            html_content: r#"<div><tiny-leaf label="{{x}}"></tiny-leaf></div>"#,
            css_content: None,
            is_client_owned: false,
            script_path: None,
        })
        .unwrap();
    multi
        .component_registry_mut()
        .register_component(webui_parser::ComponentRegistration {
            tag_name: "tiny-leaf",
            html_content: "<span>{{label}}</span>",
            css_content: Some("tiny-leaf { color: purple; }"),
            is_client_owned: false,
            script_path: None,
        })
        .unwrap();
    multi
        .parse("page1.html", "<parent-card></parent-card>")
        .unwrap();
    assert!(
        !multi.has_fragment("tiny-leaf"),
        "page1 alone inlines tiny-leaf into parent-card"
    );
    multi
        .parse(
            "page2.html",
            r#"<parent-card></parent-card><tiny-leaf label="top"></tiny-leaf>"#,
        )
        .unwrap();
    assert!(
        multi.has_fragment("tiny-leaf"),
        "page2 top-level use materializes tiny-leaf"
    );
    assert!(
        !multi.is_inlined_style_component("tiny-leaf"),
        "materialized tiny-leaf must no longer be marked style-only inlined"
    );
    let records = multi.into_fragment_records();
    let parent_has_component_ref = records["parent-card"].fragments.iter().any(|f| {
        matches!(
            f.fragment.as_ref(),
            Some(webui_protocol::web_ui_fragment::Fragment::Component(c))
                if c.fragment_id == "tiny-leaf"
        )
    });
    assert!(
        parent_has_component_ref,
        "cached parent-card must be rebuilt with a Component(tiny-leaf) directive when page2 materializes tiny-leaf"
    );

    // 3. Diagnostics retain exact authored component owner & line numbers despite inlining.
    let parent_err_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><err-parent></err-parent></body></html>",
        ),
        (
            "err-parent/err-parent.html",
            "<ok-leaf></ok-leaf>\n<p>line2</p>\n<if><span>missing cond on line 3</span></if>",
        ),
        (
            "ok-leaf/ok-leaf.html",
            "<div>\n<span>a</span>\n<span>b</span>\n<span>c</span>\n</div>",
        ),
    ]);
    let parent_err = webui::build(light_webui_options(parent_err_app.path()))
        .unwrap_err()
        .chain_message();
    assert!(
        parent_err.contains("err-parent:3:"),
        "parent error after multi-line inlined leaf must keep exact line 3: {parent_err}"
    );

    let leaf_err_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><good-parent></good-parent></body></html>",
        ),
        ("good-parent/good-parent.html", "<typo-leaf></typo-leaf>"),
        (
            "typo-leaf/typo-leaf.html",
            "<div><good-paren></good-paren></div>",
        ),
    ]);
    let leaf_err = webui::build(light_webui_options(leaf_err_app.path()))
        .unwrap_err()
        .chain_message();
    assert!(
        leaf_err.contains("typo-leaf"),
        "error inside inlined leaf must be attributed to typo-leaf, not good-parent: {leaf_err}"
    );

    let plugin_err_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><ref-parent></ref-parent></body></html>",
        ),
        (
            "ref-parent/ref-parent.html",
            "<ok-leaf></ok-leaf>\n<p>line2</p>\n<for each=\"x in items\" key=\"x.id\"><li>{{x}}</li></for>",
        ),
        ("ref-parent/ref-parent.ts", "export {};"),
        (
            "ok-leaf/ok-leaf.html",
            "<div>\n<span>a</span>\n<span>b</span>\n<span>c</span>\n</div>",
        ),
    ]);
    let plugin_err = webui::build(light_webui_options(plugin_err_app.path()))
        .unwrap_err()
        .chain_message();
    assert!(
        plugin_err.contains("ref-parent:3:"),
        "plugin error after multi-line inlined leaf must keep exact line 3: {plugin_err}"
    );
}

#[test]
fn direct_for_key_works_in_inlined_light_leaves_and_w_inline_fragments_and_rejects_invalid_keys() {
    let valid_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><key-shell></key-shell><key-host></key-host></body></html>",
        ),
        (
            "key-shell/key-shell.html",
            "<section><key-leaf></key-leaf><extra-attr-leaf></extra-attr-leaf></section>",
        ),
        (
            "key-host/key-host.html",
            "<div><key-frag list=\"{{items}}\"></key-frag></div>",
        ),
        ("key-host/key-host.ts", "export {};"),
        (
            "key-leaf/key-leaf.html",
            "<ul><for each=\"item in items\" key=\"{{item.id}}\"><li>{{item.name}}</li></for></ul>",
        ),
        (
            "extra-attr-leaf/extra-attr-leaf.html",
            "<ul><for each=\"item in items\" data-extra=\"1\"><li>{{item.name}}</li></for></ul>",
        ),
        (
            "key-frag/key-frag.html",
            "<template w-inline><dl><for each=\"entry in list\" key=\"{{entry.id}}\"><dt>{{entry.name}}</dt><dd>{{entry.id}}</dd></for></dl></template>",
        ),
    ]);
    let built =
        build(light_webui_options(valid_app.path())).expect("valid direct <for key> should build");
    let html = render_ssr(
        &built.protocol_bytes,
        &json!({ "items": [{ "id": "a", "name": "Alpha" }] }),
    )
    .expect("render");
    let data = extract_webui_data(&html);
    assert!(data.get("templates").is_none());
    let comps = &built.protocol.components;
    assert!(
        !comps.contains_key("key-leaf"),
        "scriptless leaf with valid direct <for key> must be inlined into scriptless parent"
    );
    assert!(
        comps.contains_key("extra-attr-leaf"),
        "leaf with unsupported extra <for> attribute must NOT be inlined"
    );
    assert!(
        !comps.contains_key("key-frag"),
        "w-inline fragment with valid direct <for key> must be inlined"
    );
    let shell_meta = built.component_template_json("key-shell").unwrap();
    assert!(
        shell_meta.contains(r#""id""#),
        "inlined leaf repeat metadata must retain key path `id`: {shell_meta}"
    );
    let host_meta = built.component_template_json("key-host").unwrap();
    assert!(
        host_meta.contains(r#""id""#),
        "inlined w-inline repeat metadata must retain key path `id`: {host_meta}"
    );

    // Invalid direct key inside a leaf must not bypass validation via inlining.
    let bad_key_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><bad-host></bad-host></body></html>",
        ),
        ("bad-host/bad-host.html", "<bad-leaf></bad-leaf>"),
        (
            "bad-leaf/bad-leaf.html",
            "<for each=\"item in items\" key=\"{{other.id}}\"><li>{{item.name}}</li></for>",
        ),
    ]);
    let bad_err = build(light_webui_options(bad_key_app.path()))
        .unwrap_err()
        .chain_message();
    assert!(
        bad_err.contains("invalid repeat key") || bad_err.contains("invalid-for-key"),
        "invalid <for key> inside leaf must fail build: {bad_err}"
    );

    // Unsupported extra attribute on `<for>` in `<template w-inline>` must be rejected.
    let bad_attr_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head></head><body><attr-host></attr-host></body></html>",
        ),
        (
            "attr-host/attr-host.html",
            "<attr-frag list=\"{{items}}\"></attr-frag>",
        ),
        ("attr-host/attr-host.ts", "export {};"),
        (
            "attr-frag/attr-frag.html",
            "<template w-inline><for each=\"entry in list\" foo=\"bar\"><span>{{entry.name}}</span></for></template>",
        ),
    ]);
    let attr_err = build(light_webui_options(bad_attr_app.path()))
        .unwrap_err()
        .chain_message();
    assert!(
        attr_err.contains("not supported inside `<template w-inline>`"),
        "unsupported <for> attribute in w-inline must fail: {attr_err}"
    );
}

#[test]
fn inlined_light_dom_leaves_honor_per_component_css_strategy_overrides() {
    // 1. Inlined Light-DOM leaf with `.link.css` inside a parent component under `--css style`
    let style_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head><title>Inlined</title></head><body><leaf-host></leaf-host></body></html>",
        ),
        (
            "leaf-host/leaf-host.html",
            "<section><link-leaf></link-leaf></section>",
        ),
        ("leaf-host/leaf-host.ts", "export {};"),
        ("leaf-host/leaf-host.css", "section { display: block; }"),
        (
            "link-leaf/link-leaf.html",
            "<span class=\"ll\">Inline Link</span>",
        ),
        ("link-leaf/link-leaf.link.css", ".ll { color: teal; }"),
    ]);
    let mut style_opts = light_webui_options(style_app.path());
    style_opts.css = CssStrategy::Style;
    let style_build = build(style_opts).expect("build inlined light leaf with .link.css");
    assert!(
        !style_build.protocol.fragments.contains_key("link-leaf"),
        "link-leaf fragment should be compile-time inlined into leaf-host"
    );
    assert!(
        style_build
            .css_files
            .iter()
            .any(|(name, css)| name.contains("link-leaf") && css.contains(".ll")),
        "inlined .link.css leaf must emit a CSS file: {:?}",
        style_build.css_files
    );
    let style_html = render_ssr(&style_build.protocol_bytes, &json!({})).expect("render style");
    assert!(
        style_html.contains("Inline Link"),
        "inlined leaf markup must render: {style_html}"
    );
    assert!(
        style_html.contains(r#"<link rel="stylesheet""#) && style_html.contains("link-leaf"),
        "inlined .link.css leaf must emit a <link rel=\"stylesheet\"> in <head>: {style_html}"
    );
    assert!(
        style_html.contains("section { display: block; }"),
        "host default .css must still emit inline <style>: {style_html}"
    );

    // 2. Inlined Light-DOM leaves with `.style.css` and `.module.css` under `--css link`
    let link_app = create_app(&[
        (
            "index.html",
            "<!doctype html><html><head><title>Inlined</title></head><body><leaf-host></leaf-host></body></html>",
        ),
        (
            "leaf-host/leaf-host.html",
            "<section><style-leaf></style-leaf><mod-leaf></mod-leaf></section>",
        ),
        ("leaf-host/leaf-host.ts", "export {};"),
        ("leaf-host/leaf-host.css", "section { display: block; }"),
        (
            "style-leaf/style-leaf.html",
            "<em class=\"sl\">Inline Style</em>",
        ),
        (
            "style-leaf/style-leaf.style.css",
            ".sl { color: crimson; }",
        ),
        (
            "mod-leaf/mod-leaf.html",
            "<strong class=\"ml\">Inline Mod</strong>",
        ),
        (
            "mod-leaf/mod-leaf.module.css",
            ".ml { color: purple; }",
        ),
    ]);
    let mut link_opts = light_webui_options(link_app.path());
    link_opts.css = CssStrategy::Link;
    let link_build =
        build(link_opts).expect("build inlined light leaves with .style.css/.module.css");
    assert!(
        !link_build.protocol.fragments.contains_key("style-leaf")
            && !link_build.protocol.fragments.contains_key("mod-leaf"),
        "style-leaf and mod-leaf fragments should be compile-time inlined into leaf-host"
    );
    let link_html = render_ssr(&link_build.protocol_bytes, &json!({})).expect("render link");
    assert!(
        link_html.contains("Inline Style") && link_html.contains("Inline Mod"),
        "inlined override leaves must render: {link_html}"
    );
    assert!(
        link_html.contains(r#"<link rel="stylesheet""#) && link_html.contains("leaf-host"),
        "host default .css must still emit <link rel=\"stylesheet\">: {link_html}"
    );
    assert!(
        link_html.contains(".sl { color: crimson; }") || link_html.contains(".sl{color:crimson}"),
        "inlined .style.css leaf must emit inline <style>: {link_html}"
    );
    assert!(
        link_html.contains(".ml { color: purple; }") || link_html.contains(".ml{color:purple}"),
        "inlined .module.css leaf must emit inline <style> SSR sheet: {link_html}"
    );
}
