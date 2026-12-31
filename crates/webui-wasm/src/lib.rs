// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! WebAssembly bindings for the WebUI framework.
//!
//! This crate can be built as three WASM variants:
//! - **handler** - render pre-built protocol bytes with state.
//! - **parser** - build protocol bytes from virtual files.
//! - **all** - parser plus handler exports for playground-style live preview.

mod error;

#[cfg(all(not(feature = "handler-core"), not(feature = "parser")))]
compile_error!("microsoft-webui-wasm requires at least one of the `handler`, `handler-lite`, `handler-core`, or `parser` features");

#[cfg(feature = "handler-core")]
mod handler;
#[cfg(feature = "parser")]
mod parser;

#[cfg(feature = "handler-core")]
pub use handler::Protocol;
#[cfg(feature = "all")]
pub use parser::build_app;
#[cfg(feature = "parser")]
pub use parser::build_protocol;

#[cfg(all(test, feature = "handler", feature = "parser"))]
mod tests {
    use super::*;
    use crate::error::WasmError;
    use std::collections::HashMap;
    use webui_protocol::WebUIProtocol;

    fn render_files_for_test(
        files: &HashMap<String, String>,
        state_json: &str,
        entry: &str,
        request_path: &str,
    ) -> Result<String, WasmError> {
        let protocol = parser::parse_to_protocol(files, entry, &[])?;
        handler::render_protocol_to_string(&protocol, state_json, entry, request_path, None)
    }

    #[test]
    fn test_simple_render() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<h1>Hello, {{name}}!</h1>".to_string(),
        );

        let result = render_files_for_test(&files, r#"{"name": "WebUI"}"#, "index.html", "/");
        assert_eq!(result.unwrap(), "<h1>Hello, WebUI!</h1>");
    }

    #[test]
    fn localized_build_requires_manifest_and_uses_distinct_server_slots() {
        let files = HashMap::from([(
            "index.html".to_owned(),
            "<p>{{@second}} / {{@first}} / {{@second}}</p>".to_owned(),
        )]);
        let err = parser::build_protocol_inner(&files, "index.html", &[]).unwrap_err();
        assert!(err.to_string().contains("buildApp"));
        let app = parser::build_app_inner_for_test(&files, "index.html", false).unwrap();
        let protocol = WebUIProtocol::from_bytes(&app.protocol).unwrap();
        assert_eq!(app.server_messages.id, protocol.build_id);
        assert_eq!(app.server_messages.messages.len(), 2);
        assert_eq!(app.server_messages.messages[0].key, "first");
        let state = serde_json::json!({
            "$webui": { "i18n": {
                "id": protocol.build_id, "locale": "de", "messages": ["eins", "zwei"]
            }}
        });
        let html = handler::render_protocol_to_string(
            &protocol,
            &state.to_string(),
            "index.html",
            "/",
            None,
        )
        .unwrap();
        assert_eq!(html, "<p>zwei / eins / zwei</p>");
    }

    #[test]
    fn test_missing_entry_file() {
        let files = HashMap::new();
        let result = render_files_for_test(&files, "{}", "index.html", "/");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("not found"), "Unexpected error: {}", err);
    }

    #[test]
    fn test_build_protocol_surfaces_invalid_w_ref() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<my-card>Hi</my-card>".to_string(),
        );
        files.insert(
            "my-card.html".to_string(),
            r#"<div><input w-ref="myInput" /></div>"#.to_string(),
        );

        let result = parser::build_protocol_inner(&files, "index.html", &[]);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("invalid w-ref binding"),
            "Unexpected error: {err}"
        );
        assert!(
            err.contains("component <my-card> · element <input>"),
            "Unexpected error: {err}"
        );
    }

    #[test]
    fn test_render_files_surfaces_invalid_event_handler() {
        let mut files = HashMap::new();
        files.insert("index.html".to_string(), "<my-btn>x</my-btn>".to_string());
        files.insert(
            "my-btn.html".to_string(),
            r#"<div><button @click="e.preventDefault()">x</button></div>"#.to_string(),
        );

        let result = render_files_for_test(&files, "{}", "index.html", "/");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("invalid @click handler"),
            "Unexpected error: {err}"
        );
        assert!(
            err.contains("component <my-btn> · element <button>"),
            "Unexpected error: {err}"
        );
    }

    #[test]
    fn test_with_component() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<my-card>World</my-card>".to_string(),
        );
        files.insert(
            "my-card.html".to_string(),
            "<template shadowrootmode=\"open\"><div class=\"card\"><slot></slot></div></template>"
                .to_string(),
        );

        let result = render_files_for_test(&files, "{}", "index.html", "/");
        assert!(result.is_ok(), "Render failed: {:?}", result);
        let html = result.as_deref().unwrap_or("");
        assert!(html.contains("card"), "Expected card class in: {}", html);
    }

    #[test]
    fn test_with_for_loop() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<for each=\"item in items\">{{item.name}}, </for>".to_string(),
        );

        let state = r#"{"items": [{"name": "A"}, {"name": "B"}]}"#;
        let result = render_files_for_test(&files, state, "index.html", "/");
        assert!(result.is_ok(), "Render failed: {:?}", result);
        let html = result.as_deref().unwrap_or("");
        assert!(html.contains("A"), "Expected 'A' in: {}", html);
        assert!(html.contains("B"), "Expected 'B' in: {}", html);
    }

    #[test]
    fn test_with_if_condition() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<if condition=\"show\">Visible</if>".to_string(),
        );

        let result_true = render_files_for_test(&files, r#"{"show": true}"#, "index.html", "/");
        assert_eq!(result_true.unwrap(), "Visible");

        let result_false = render_files_for_test(&files, r#"{"show": false}"#, "index.html", "/");
        assert_eq!(result_false.unwrap(), "");
    }

    #[test]
    fn test_invalid_state_json() {
        let mut files = HashMap::new();
        files.insert("index.html".to_string(), "<p>Hi</p>".to_string());

        let result = render_files_for_test(&files, "not json", "index.html", "/");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("State JSON error"),
            "Unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_component_with_css() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<my-card>Content</my-card>".to_string(),
        );
        files.insert(
            "my-card.html".to_string(),
            "<template shadowrootmode=\"open\"><p><slot></slot></p></template>".to_string(),
        );
        files.insert("my-card.css".to_string(), "p { color: red; }".to_string());

        let result = render_files_for_test(&files, "{}", "index.html", "/");
        assert!(result.is_ok(), "Render failed: {:?}", result);
        let html = result.as_deref().unwrap_or("");
        assert!(
            html.contains(
                r#"<style data-webui-resource="my-card" data-webui-strategy="style">p { color: red; }</style>"#,
            ),
            "Expected inline <style> tag in: {}",
            html
        );
        assert!(
            !html.contains("<link"),
            "Should not have external <link> tag in: {}",
            html
        );
    }

    #[test]
    fn test_raw_signal() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<div>{{{raw_html}}}</div>".to_string(),
        );

        let result =
            render_files_for_test(&files, r#"{"raw_html": "<b>bold</b>"}"#, "index.html", "/");
        assert!(result.is_ok(), "Render failed: {:?}", result);
        let html = result.as_deref().unwrap_or("");
        assert!(
            html.contains("<b>bold</b>"),
            "Expected raw HTML in: {}",
            html
        );
    }

    #[test]
    fn test_static_html_passthrough() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<h1>Static</h1><p>Content</p>".to_string(),
        );

        let result = render_files_for_test(&files, "{}", "index.html", "/");
        assert_eq!(result.unwrap(), "<h1>Static</h1><p>Content</p>");
    }

    #[test]
    fn test_protocol_tokens_empty() {
        let protocol = WebUIProtocol::new(HashMap::new());
        let bytes = protocol.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert!(decoded.tokens.is_empty());
    }

    #[test]
    fn test_protocol_tokens_preserves_order() {
        let tokens = vec!["zeta".to_string(), "alpha".to_string(), "zeta".to_string()];
        let protocol = WebUIProtocol::with_tokens(HashMap::new(), tokens.clone());
        let bytes = protocol.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.tokens, tokens);
    }

    #[test]
    fn test_build_app_minify_option_minifies_css_and_inline_styles() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<style>/* c */ body { margin: 0px 0.5rem; }</style><mini-card>Hi</mini-card>"
                .to_string(),
        );
        files.insert(
            "mini-card.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert(
            "mini-card.css".to_string(),
            "/* c */ :host([size=\"small\"]) { color: #aabbcc; }".to_string(),
        );

        let unminified = parser::build_app_inner_for_test(&files, "index.html", false).unwrap();
        let unminified_proto = WebUIProtocol::from_bytes(&unminified.protocol).unwrap();
        assert!(unminified_proto
            .components
            .get("mini-card")
            .unwrap()
            .css
            .contains("color: #aabbcc;"));

        let minified = parser::build_app_inner_for_test(&files, "index.html", true).unwrap();
        let minified_proto = WebUIProtocol::from_bytes(&minified.protocol).unwrap();
        assert_eq!(
            minified_proto.components.get("mini-card").unwrap().css,
            ":host([size=small]){color:#abc}"
        );
        let rendered =
            handler::render_protocol_to_string(&minified_proto, "{}", "index.html", "/", None)
                .unwrap();
        assert!(
            rendered.contains("<style>body{margin:0 .5rem}</style>"),
            "expected minified inline style, got: {rendered}"
        );
    }

    #[test]
    fn test_component_css_strategy_override_filenames_and_edge_cases() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<nav-link>A</nav-link><style-card>B</style-card><mod-card>C</mod-card><bare-card>D</bare-card>"
                .to_string(),
        );
        // Tag ending in -link with plain .css must inherit default (Style), not Link
        files.insert(
            "nav-link.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert("nav-link.css".to_string(), "a { color: blue; }".to_string());

        // Explicit .style.css override
        files.insert(
            "style-card.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert(
            "style-card.style.css".to_string(),
            "p { color: green; }".to_string(),
        );

        // Explicit .module.css override
        files.insert(
            "mod-card.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert(
            "mod-card.module.css".to_string(),
            "p { color: purple; }".to_string(),
        );

        // Non-matching auxiliary / chained / uppercase-strategy suffixes must be ignored
        files.insert(
            "bare-card.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert("bare-card.inline.css".to_string(), "p {}".to_string());
        files.insert("bare-card.link.style.css".to_string(), "p {}".to_string());
        files.insert("bare-card.Style.css".to_string(), "p {}".to_string());
        files.insert(".link.css".to_string(), "p {}".to_string());

        let protocol = parser::parse_to_protocol(&files, "index.html", &[]).unwrap();
        assert_eq!(
            protocol.component_css_strategy("nav-link"),
            webui_protocol::CssStrategy::Style
        );
        assert_eq!(
            protocol.component_css_strategy("style-card"),
            webui_protocol::CssStrategy::Style
        );
        assert_eq!(
            protocol.component_css_strategy("mod-card"),
            webui_protocol::CssStrategy::Module
        );
        assert!(protocol.components["bare-card"].css.is_empty());
        assert!(protocol.components["bare-card"].css_href.is_empty());

        let html =
            handler::render_protocol_to_string(&protocol, "{}", "index.html", "/", None).unwrap();
        assert!(html.contains(r#"<style data-webui-resource="nav-link" data-webui-strategy="style">a { color: blue; }</style>"#));
        assert!(html.contains(r#"<style data-webui-resource="style-card" data-webui-strategy="style">p { color: green; }</style>"#));
        assert!(html.contains(r#"<style data-webui-resource="mod-card" data-webui-strategy="module">p { color: purple; }</style>"#));
    }

    #[test]
    fn test_component_link_css_override_is_rejected_in_wasm() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<link-card>B</link-card>".to_string(),
        );
        files.insert(
            "link-card.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert(
            "link-card.link.css".to_string(),
            "p { color: green; }".to_string(),
        );

        let err = parser::parse_to_protocol(&files, "index.html", &[])
            .expect_err("expected .link.css to be rejected in WASM builds");
        let msg = err.to_string();
        assert!(
            msg.contains("link-card.link.css") && msg.contains("external CSS files"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn test_component_conflicting_css_strategy_filenames_fail() {
        for pair in [
            ("my-card.css", "my-card.style.css"),
            ("my-card.css", "my-card.module.css"),
            ("my-card.style.css", "my-card.module.css"),
        ] {
            let mut files = HashMap::new();
            files.insert(
                "index.html".to_string(),
                "<my-card>Hi</my-card>".to_string(),
            );
            files.insert(
                "my-card.html".to_string(),
                r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
            );
            files.insert(pair.0.to_string(), "p { color: red; }".to_string());
            files.insert(pair.1.to_string(), "p { color: blue; }".to_string());

            let err = parser::parse_to_protocol(&files, "index.html", &[])
                .expect_err(&format!("expected conflict for {pair:?}"));
            let msg = err.to_string();
            assert!(
                msg.contains("my-card")
                    && msg.contains("multiple stylesheet files")
                    && msg.contains(pair.0)
                    && msg.contains(pair.1),
                "unexpected error for {pair:?}: {msg}"
            );
        }
    }

    #[test]
    fn test_ambiguous_dual_owner_stylesheet_fails_in_wasm() {
        let mut files = HashMap::new();
        files.insert(
            "index.html".to_string(),
            "<my-card>Hi</my-card>".to_string(),
        );
        files.insert(
            "my-card.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert(
            "my-card.style.html".to_string(),
            r#"<template shadowrootmode="open"><slot></slot></template>"#.to_string(),
        );
        files.insert(
            "my-card.style.css".to_string(),
            "p { color: red; }".to_string(),
        );

        let err = parser::parse_to_protocol(&files, "index.html", &[])
            .expect_err("expected dual-owner stylesheet to fail");
        let msg = err.to_string();
        assert!(
            msg.contains("my-card.style.css") && msg.contains("ambiguous"),
            "unexpected error: {msg}"
        );
    }
}
