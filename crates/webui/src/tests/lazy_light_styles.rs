// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;
use serde_json::Value;

const ROOT: &str = "app-shell::lazy:@0";
const NESTED: &str = "app-shell::lazy:@1";

#[test]
fn streaming_active_lazy_styles_precede_content_before_a_boundary() {
    use std::sync::Arc;
    use webui_handler::{SessionOptions, StreamingSession};

    let app = create_app_dir(&[
        (
            "index.html",
            "<html><head></head><body><app-shell></app-shell></body></html>",
        ),
        (
            "app-shell.html",
            r#"<if condition="open" lazy><styled-note></styled-note><boundary name="later"><p>Later</p></boundary></if>"#,
        ),
        (
            "styled-note.html",
            "<p class=\"stream-lazy-witness\">Styled</p>",
        ),
        ("styled-note.css", ".stream-lazy-witness { color: red; }"),
    ]);
    let built = build(BuildOptions {
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Style,
        css_bundle: true,
        ..default_options(app.path())
    })
    .unwrap();
    let mut session = StreamingSession::new(
        Arc::new(WebUIHandler::with_plugin(|| {
            Box::new(WebUIHydrationPlugin::new())
        })),
        Arc::new(Protocol::new(built.protocol)),
        SessionOptions::new("index.html", "/"),
    )
    .unwrap();
    let start = session.start(&serde_json::json!({ "open": true })).unwrap();
    assert!(start.boundary.is_some());
    let html = String::from_utf8(start.bytes).unwrap();
    let css = html
        .find(".stream-lazy-witness {")
        .expect("active lazy CSS in streaming shell");
    assert!(css < html.find("<styled-note").unwrap());
}

#[test]
fn unstyled_lazy_regions_do_not_deliver_empty_style_closures() {
    let app = create_app_dir(&[
        (
            "index.html",
            "<html><head></head><body><app-shell></app-shell></body></html>",
        ),
        (
            "app-shell.html",
            r#"<if condition="open" lazy><plain-note></plain-note></if>"#,
        ),
        ("plain-note.html", "<p>Note</p>"),
    ]);
    let built = build(BuildOptions {
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Style,
        css_bundle: true,
        ..default_options(app.path())
    })
    .unwrap();
    let payload: Value = serde_json::from_str(&built.lazy_pack_files[0].content).unwrap();
    assert!(payload["componentStyles"]["closures"].get(ROOT).is_none());
}

#[test]
fn lazy_style_roots_preserve_shared_eager_and_nested_delivery() {
    let app = create_app_dir(&[
        (
            "index.html",
            "<html><head></head><body><app-shell></app-shell></body></html>",
        ),
        (
            "app-shell.html",
            concat!(
                "<shared-badge></shared-badge>",
                r#"<if condition="open" lazy><z-base></z-base><shared-badge></shared-badge><a-override></a-override>"#,
                r#"<if condition="nested" lazy><nested-only></nested-only></if></if>"#,
                r#"<if condition="ordinary"><ordinary-only></ordinary-only></if>"#,
            ),
        ),
        ("shared-badge.html", "<span>Shared</span>"),
        ("shared-badge.css", ".shared-style { color: blue; }"),
        ("z-base.html", "<p>Base</p>"),
        ("z-base.css", ".lazy-order { color: red; }"),
        ("a-override.html", "<p>Override</p>"),
        ("a-override.css", ".lazy-order { color: green; }"),
        ("nested-only.html", "<p>Nested</p>"),
        ("nested-only.css", ".nested-style { color: purple; }"),
        ("ordinary-only.html", "<p>Ordinary</p>"),
        ("ordinary-only.css", ".ordinary-style { color: black; }"),
    ]);
    for css in [CssStrategy::Link, CssStrategy::Style, CssStrategy::Module] {
        for bundled in [false, true] {
            if bundled && css == CssStrategy::Module {
                continue;
            }
            let built = build(BuildOptions {
                plugin: Some(Plugin::WebUI),
                dom: DomStrategy::Light,
                css,
                css_bundle: bundled,
                ..default_options(app.path())
            })
            .unwrap();
            assert_eq!(
                built.protocol.style_closure("index.html").unwrap(),
                ["shared-badge", "ordinary-only"]
            );
            assert_eq!(
                built.protocol.style_closure(ROOT).unwrap(),
                ["z-base", "shared-badge", "a-override"]
            );
            assert_eq!(
                built.protocol.style_closure(NESTED).unwrap(),
                ["nested-only"]
            );
            let pack = built
                .lazy_pack_files
                .iter()
                .find(|pack| pack.region == ROOT)
                .unwrap();
            let payload: Value = serde_json::from_str(&pack.content).unwrap();
            let resources = payload["componentStyles"]["resources"].to_string();
            assert!(!resources.contains("shared-style"));
            assert!(!resources.contains("shared-badge.css"));
            assert!(!resources.contains("nested-style"));
            assert!(!resources.contains("nested-only.css"));
            assert!(payload["componentStyles"]["closures"].get(ROOT).is_some());

            let protocol = Protocol::new(built.protocol);
            let inactive: Value = serde_json::from_str(
                &protocol
                    .render_partial(
                        serde_json::json!({ "open": false, "nested": false }),
                        "index.html",
                        "/",
                        "",
                    )
                    .unwrap(),
            )
            .unwrap();
            let activated: Value = serde_json::from_str(
                &protocol
                    .render_partial(
                        serde_json::json!({ "open": true, "nested": false }),
                        "index.html",
                        "/",
                        inactive["styleInventory"].as_str().unwrap_or_default(),
                    )
                    .unwrap(),
            )
            .unwrap();
            let styles = &activated["componentStyles"];
            let closure = styles["closures"][ROOT].as_array().unwrap();
            let resources = styles["resources"].as_object().unwrap();
            assert!(resources.contains_key(closure[0].as_str().unwrap()));
            let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
            let mut writer = StringWriter { buf: String::new() };
            handler
                .render(
                    &protocol,
                    &serde_json::json!({ "open": true, "nested": false }),
                    &RenderOptions::new("index.html", "/").with_nonce("synthetic-style-nonce"),
                    &mut writer,
                )
                .unwrap();
            let html = writer.buf;
            let witness = if css == CssStrategy::Link {
                "z-base.css"
            } else {
                "color: red"
            };
            let override_witness = if css == CssStrategy::Link {
                "a-override.css"
            } else {
                "color: green"
            };
            // Both before markup and in source order, not alphabetical tag order.
            let rendered = html.split("<z-base").next().unwrap();
            if css != CssStrategy::Link {
                assert!(rendered.contains(r#"<style nonce="synthetic-style-nonce""#));
                assert!(!rendered.contains("<style data-webui-resource"));
            }
            if !bundled || css != CssStrategy::Link {
                assert!(rendered.find(witness).unwrap() < rendered.find(override_witness).unwrap());
            }
            if css == CssStrategy::Style {
                assert_eq!(rendered.matches(".shared-style").count(), 1);
                assert_eq!(rendered.matches(".lazy-order").count(), 2);
            }
            assert!(!html.contains(".nested-style"));

            let cold: Value = serde_json::from_str(
                &protocol
                    .render_partial(
                        serde_json::json!({ "open": true, "nested": false }),
                        "index.html",
                        "/",
                        "",
                    )
                    .unwrap(),
            )
            .unwrap();
            let warm: Value = serde_json::from_str(
                &protocol
                    .render_partial(
                        serde_json::json!({ "open": true, "nested": false }),
                        "index.html",
                        "/",
                        cold["styleInventory"].as_str().unwrap(),
                    )
                    .unwrap(),
            )
            .unwrap();
            assert!(warm.get("templates").is_none());
            assert_eq!(warm["componentStyles"]["resources"], serde_json::json!({}));
        }
    }
}
