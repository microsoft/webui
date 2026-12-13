// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

//! Hybrid DPU out-of-order streaming integration tests.

use std::sync::Arc;

use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{BoundaryMode, Protocol, SessionOptions, StreamingSession, WebUIHandler};
use webui_parser::plugin::webui::WebUIParserPlugin;
use webui_parser::{ComponentRegistration, CssStrategy, DomStrategy, HtmlParser, ParserOptions};
use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode, WebUIProtocol};
use webui_test_utils::test_json;

fn document(body: &str) -> String {
    format!("<!doctype html><html><head></head><body>{body}</body></html>")
}

fn build_protocol(
    entry_html: &str,
    components: &[(&str, &str, Option<&str>, bool)],
    options: ParserOptions,
) -> Arc<Protocol> {
    let mut parser =
        HtmlParser::with_plugin_options(Box::new(WebUIParserPlugin::new()), options.clone());
    for &(tag, html, css, scripted) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, html, css, scripted))
            .unwrap();
    }
    parser.parse("index.html", entry_html).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(match options.css_strategy {
        CssStrategy::Link => webui_protocol::CssStrategy::Link,
        CssStrategy::Style => webui_protocol::CssStrategy::Style,
        CssStrategy::Module => webui_protocol::CssStrategy::Module,
    });
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.build_id = "dpu-test-build".into();
    for &(tag, _, css, _) in components {
        let uses_shadow_dom = options.dom_strategy == DomStrategy::Shadow;
        let css_str = css.unwrap_or("");
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: if options.css_strategy == CssStrategy::Link {
                    String::new()
                } else {
                    css_str.to_string()
                },
                css_href: if options.css_strategy == CssStrategy::Link && !css_str.is_empty() {
                    format!("/{tag}.css")
                } else {
                    String::new()
                },
                template_json: r#"{"v":8,"h":"<div></div>"}"#.to_string(),
                uses_shadow_dom,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["title".to_string(), "count".to_string()],
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    Arc::new(Protocol::new(protocol))
}

fn new_session(protocol: Arc<Protocol>, nonce: Option<&str>) -> StreamingSession {
    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));
    let mut opts = SessionOptions::new("index.html", "/");
    opts.nonce = nonce.map(str::to_owned);
    StreamingSession::new(handler, protocol, opts).unwrap()
}

fn utf8(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn out_of_order_defer_with_fallback_and_marker_resolves_in_reverse_order() {
    let protocol = build_protocol(
        &document(concat!(
            "<header>Shell</header>",
            r#"<boundary name="slow-hero"><fallback><div class="skel">{{loadingText}}</div></fallback><hero-card></hero-card></boundary>"#,
            "<main>Middle</main>",
            r#"<boundary name="fast-recs"><recs-card></recs-card></boundary>"#,
            "<footer>Foot</footer>",
        )),
        &[
            ("hero-card", "<h2>{{title}}</h2>", None, true),
            ("recs-card", "<p>{{count}}</p>", None, true),
        ],
        ParserOptions::default(),
    );

    let mut session = new_session(protocol, Some("n-123"));
    let s0 = session
        .start(&test_json!({ "loadingText": "Loading hero..." }))
        .unwrap();
    let b0 = s0.boundary.expect("first boundary");
    assert_eq!(b0.instance_id.raw(), 0);
    assert!(b0.deferrable);
    assert!(utf8(&s0.bytes).contains("<header>Shell</header>"));

    // Defer b0 via advance() -> emits <?start name="wb0">...<?end> and discovers b1.
    let s1 = session.advance().unwrap();
    let b1 = s1.boundary.expect("second boundary");
    assert_eq!(b1.instance_id.raw(), 1);
    assert!(b1.deferrable);
    assert_eq!(session.deferred_count(), 1);
    let s1_html = utf8(&s1.bytes);
    assert!(
        s1_html.contains(
            r#"<?start name="wb0"><div class="skel">Loading hero...</div><?end><main>Middle</main>"#
        ),
        "unexpected s1: {s1_html}"
    );

    // Resuming b0 before reaching body_end fails cleanly without poisoning.
    assert!(session
        .resume(b0.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap_err()
        .to_string()
        .contains("before the shell reaches body_end"));

    // Defer b1 via advance() -> emits <?marker name="wb1"> and flushes to body_end.
    let s2 = session.advance().unwrap();
    assert!(!s2.done);
    assert!(s2.boundary.is_none());
    assert_eq!(session.deferred_count(), 2);
    let s2_html = utf8(&s2.bytes);
    assert!(
        s2_html.contains(r#"<?marker name="wb1"><footer>Foot</footer>"#),
        "unexpected s2: {s2_html}"
    );
    assert!(!s2_html.contains("</body>"));

    // Advancing while deferred boundaries remain fails cleanly without poisoning.
    assert!(session
        .advance()
        .unwrap_err()
        .to_string()
        .contains("2 deferred boundary occurrence(s)"));

    // Resolve b1 FIRST (out of order!) as Final.
    let p1 = session
        .resume(
            b1.instance_id,
            &test_json!({ "count": 7 }),
            BoundaryMode::Final,
        )
        .unwrap();
    assert!(!p1.done);
    assert_eq!(session.deferred_count(), 1);
    let p1_html = utf8(&p1.bytes);
    assert!(
        p1_html.starts_with(r#"<template for="wb1"><!--wb:1-->"#),
        "{p1_html}"
    );
    assert!(p1_html.contains("<p>7</p>"), "{p1_html}");
    assert!(
        p1_html.contains(r#"<!--/wb:1--><script type="application/json" data-webui-boundary nonce="n-123">[0,0,1,"#),
        "{p1_html}"
    );
    assert!(
        p1_html.ends_with("<webui-hydrate></webui-hydrate></template>\n"),
        "{p1_html}"
    );

    // Resolve b0 SECOND as Updatable, then push a state update to b0!
    let p0 = session
        .resume(
            b0.instance_id,
            &test_json!({ "title": "Hero Ready" }),
            BoundaryMode::Updatable,
        )
        .unwrap();
    assert!(!p0.done);
    assert_eq!(session.deferred_count(), 0);
    let p0_html = utf8(&p0.bytes);
    assert!(
        p0_html.starts_with(r#"<template for="wb0"><!--wb:0-->"#),
        "{p0_html}"
    );
    assert!(p0_html.contains("<h2>Hero Ready</h2>"), "{p0_html}");
    assert!(
        p0_html.contains(r#"<!--/wb:0--><script type="application/json" data-webui-boundary nonce="n-123">[1,1,0,"#),
        "{p0_html}"
    );
    assert!(
        p0_html.ends_with("<webui-hydrate></webui-hydrate></template>\n"),
        "{p0_html}"
    );

    let upd = session
        .update(b0.instance_id, &test_json!({ "title": "Hero Updated" }))
        .unwrap();
    let upd_html = utf8(&upd);
    assert!(
        upd_html.contains(
            r#"[2,2,0,{"title":"Hero Updated"}]</script><webui-hydrate></webui-hydrate>"#
        ),
        "{upd_html}"
    );

    // Final advance emits terminal [3,4,0,{}] and closes </body></html>.
    let done = session.advance().unwrap();
    assert!(done.done);
    let done_html = utf8(&done.bytes);
    assert!(
        done_html.contains(r#"[3,4,0,{}]</script><webui-hydrate></webui-hydrate></body></html>"#),
        "{done_html}"
    );
}

#[test]
fn hybrid_in_order_and_out_of_order_in_same_response_plus_scriptless_patch() {
    let protocol = build_protocol(
        &document(concat!(
            r#"<boundary name="fast-inline"><hero-card></hero-card></boundary>"#,
            r#"<boundary name="slow-static"><fallback><span>wait</span></fallback><article><p>{{articleBody}}</p></article></boundary>"#,
            r#"<boundary name="fast-inline-2"><hero-card></hero-card></boundary>"#,
        )),
        &[("hero-card", "<b>{{title}}</b>", None, true)],
        ParserOptions::default(),
    );

    let mut session = new_session(protocol, None);
    let s0 = session.start(&test_json!({ "title": "First" })).unwrap();
    let b0 = s0.boundary.unwrap();

    // Commit b0 IN-ORDER inline (zero <template for>!).
    let r0 = session
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    let r0_html = utf8(&r0.bytes);
    assert!(!r0_html.contains("<template for="), "{r0_html}");
    assert!(r0_html.starts_with("<!--wb:0-->"), "{r0_html}");
    assert!(r0_html.contains("[0,0,0,"), "{r0_html}");

    // Advance to b1 and DEFER b1 via advance().
    let s1 = session.advance().unwrap();
    let b1 = s1.boundary.unwrap();
    assert_eq!(b1.instance_id.raw(), 1);
    let s2 = session.advance().unwrap();
    assert!(utf8(&s2.bytes).contains(r#"<?start name="wb1"><span>wait</span><?end>"#));
    let b2 = s2.boundary.unwrap();
    assert_eq!(b2.instance_id.raw(), 2);

    // Commit b2 IN-ORDER inline!
    let r2 = session
        .resume(
            b2.instance_id,
            &test_json!({ "title": "Third" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let r2_html = utf8(&r2.bytes);
    assert!(!r2_html.contains("<template for="), "{r2_html}");
    assert!(r2_html.contains("[1,0,2,"), "{r2_html}");

    // Advance to body_end (pauses because b1 is still deferred).
    let at_end = session.advance().unwrap();
    assert!(!at_end.done);
    assert!(at_end.boundary.is_none());

    // Resolve scriptless pure-HTML b1 -> omits <!--wb:1-->, <script>, and <webui-hydrate>!
    let p1 = session
        .resume(
            b1.instance_id,
            &test_json!({ "articleBody": "Pure HTML" }),
            BoundaryMode::Final,
        )
        .unwrap();
    assert_eq!(
        utf8(&p1.bytes),
        "<template for=\"wb1\"><article><p>Pure HTML</p></article></template>\n"
    );

    // Final advance emits monotonic sequence 2 for terminal.
    let done = session.advance().unwrap();
    assert!(done.done);
    assert!(utf8(&done.bytes).contains("[2,4,0,{}]"));
}

#[test]
fn preload_scanner_hoisting_moves_links_before_template_for_with_nonce() {
    let protocol = build_protocol(
        &document(concat!(
            r#"<boundary name="media">"#,
            r#"<link rel="preload" as="image" href="{{heroImg}}">"#,
            r#"<link rel="modulepreload" href="/charts.js">"#,
            r#"<link rel="stylesheet" href="/extra.css">"#,
            r#"<noscript><link rel="stylesheet" href="/nojs.css"></noscript>"#,
            r#"<media-card></media-card>"#,
            "</boundary>",
        )),
        &[(
            "media-card",
            "<div>{{title}}</div>",
            Some(":host{color:blue}"),
            true,
        )],
        ParserOptions {
            css_strategy: CssStrategy::Link,
            dom_strategy: DomStrategy::Shadow,
            ..Default::default()
        },
    );

    let mut session = new_session(protocol, Some("csp-99"));
    let s0 = session.start(&test_json!({})).unwrap();
    let b0 = s0.boundary.unwrap();
    let s1 = session.advance().unwrap();
    assert!(!s1.done);
    assert!(s1.boundary.is_none());

    let p0 = session
        .resume(
            b0.instance_id,
            &test_json!({ "heroImg": "/hero.webp", "title": "Loaded" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let html = utf8(&p0.bytes);
    let tpl_pos = html.find(r#"<template for="wb0">"#).expect("template for");
    let before = &html[..tpl_pos];
    let inside = &html[tpl_pos..];

    assert!(
        before.contains(r#"<link rel="preload" as="image" href="&#x2F;hero.webp">"#),
        "authored image preload must be hoisted without adding the response nonce: {before}"
    );
    assert!(
        before.contains(r#"<link rel="modulepreload" href="/charts.js">"#),
        "authored modulepreload must be hoisted without adding the response nonce: {before}"
    );
    assert!(
        before.contains(r#"<link rel="preload" as="style" href="/extra.css">"#),
        "authored document stylesheet must hoist a preload hint without adding the response nonce: {before}"
    );
    assert!(
        !before.contains(r#"href="/extra.css" nonce="csp-99""#)
            && !before.contains(r#"href="&#x2F;hero.webp" nonce="csp-99""#),
        "authored links must never receive the response CSP nonce: {before}"
    );
    assert!(
        !before.contains("/nojs.css"),
        "stylesheet inside <noscript> must stay inert and not be hoisted: {before}"
    );
    assert!(
        before.contains(
            r#"<link rel="preload" as="style" href="&#x2F;media-card.css" nonce="csp-99">"#
        ),
        "generated shadow stylesheet preload must be hoisted with the response nonce: {before}"
    );
    assert!(
        inside.contains(r#"<link rel="stylesheet" href="/extra.css">"#),
        "document stylesheet must stay inside <template for> to preserve CSS cascade order: {inside}"
    );
    assert!(
        inside.contains(r#"<noscript><link rel="stylesheet" href="/nojs.css"></noscript>"#),
        "noscript stylesheet link must remain intact inside <template for>: {inside}"
    );
    assert!(
        inside.contains(r#"<link rel="stylesheet" href="&#x2F;media-card.css" data-webui-resource="media-card" data-webui-strategy="link">"#),
        "shadow stylesheet itself must stay inside <template shadowrootmode>: {inside}"
    );
    assert!(
        !inside.contains("hero.webp") && !inside.contains("/charts.js"),
        "hoisted preload hints must not be duplicated inside <template for>: {inside}"
    );
    assert!(session.advance().unwrap().done);
}

#[test]
fn shadow_dom_boundary_rejects_defer_at_runtime_without_poisoning() {
    let protocol = build_protocol(
        &document("<shadow-shell></shadow-shell>"),
        &[(
            "shadow-shell",
            r#"<section><boundary name="inner"><p>{{title}}</p></boundary></section>"#,
            None,
            true,
        )],
        ParserOptions::default(),
    );

    let mut session = new_session(protocol, None);
    let s0 = session.start(&test_json!({ "title": "OK" })).unwrap();
    let b0 = s0.boundary.unwrap();
    assert!(!b0.deferrable);

    let err = session
        .advance()
        .expect_err("deferring a ShadowRoot boundary must fail");
    assert!(err.to_string().contains("ShadowRoot"), "{err}");

    // Session is NOT poisoned: host can still resume in-order!
    let r0 = session
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(utf8(&r0.bytes).contains("<p>OK</p>"));
    assert!(session.advance().unwrap().done);
}

#[test]
fn light_dom_component_boundary_stays_inline_so_owner_hydrates_after_body() {
    let protocol = build_protocol(
        &document(r#"<light-shell greeting="Hello"></light-shell>"#),
        &[
            (
                "light-shell",
                r#"<div class="shell"><boundary name="slot"><leaf-card></leaf-card><span>{{greeting}}</span></boundary></div>"#,
                None,
                true,
            ),
            ("leaf-card", "<em>{{title}}</em>", None, true),
        ],
        ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        },
    );

    let mut session = new_session(protocol, None);
    let s0 = session.start(&test_json!({})).unwrap();
    let b0 = s0.boundary.unwrap();
    assert!(
        !b0.deferrable,
        "boundary inside a Light DOM component span must stay on the inline-resume path"
    );

    // Attempting to defer rejects cleanly without poisoning the session.
    let err = session
        .advance()
        .expect_err("deferring a boundary inside an open Light DOM component span must fail");
    assert!(err.to_string().contains("component span"), "{err}");

    // Resuming inline commits the boundary body BEFORE the enclosing owner span closes.
    let r0 = session
        .resume(
            b0.instance_id,
            &test_json!({ "title": "Leaf" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let r0_html = utf8(&r0.bytes);
    assert!(
        r0_html.contains(r#"<leaf-card data-ws data-ws-enclosing="0"><em>Leaf</em></leaf-card><span>Hello</span>"#),
        "{r0_html}"
    );
    assert!(
        r0_html.contains(r#""enclosingSpanInstanceId":0"#),
        "{r0_html}"
    );
    assert!(!r0_html.contains("<!--/ws:0-->"), "{r0_html}");

    // Advancing now closes the owner span after its boundary DOM is in place.
    let done = session.advance().unwrap();
    assert!(done.done);
    let done_html = utf8(&done.bytes);
    assert!(done_html.contains("<!--/ws:0-->"), "{done_html}");
    assert!(done_html.contains("[1,3,0,"), "{done_html}");
}

#[test]
fn light_dom_component_inside_entry_boundary_defers_and_patches_out_of_order() {
    let protocol = build_protocol(
        &document(
            r#"<boundary name="slot"><fallback>...</fallback><light-card greeting="{{greeting}}"></light-card></boundary>"#,
        ),
        &[("light-card", "<em>{{greeting}}: {{title}}</em>", None, true)],
        ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        },
    );

    let mut session = new_session(protocol, None);
    let s0 = session.start(&test_json!({ "greeting": "Hello" })).unwrap();
    let b0 = s0.boundary.unwrap();
    assert!(b0.deferrable);
    let s1 = session.advance().unwrap();
    assert!(!s1.done);
    assert!(s1.boundary.is_none());
    assert!(utf8(&s1.bytes).contains(r#"<?start name="wb0">...<?end>"#));

    let p0 = session
        .resume(
            b0.instance_id,
            &test_json!({ "title": "Leaf" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let p0_html = utf8(&p0.bytes);
    assert!(
        p0_html.contains(r#"<template for="wb0"><!--wb:0--><light-card greeting="Hello" data-ws><em>Hello: Leaf</em></light-card><!--/wb:0-->"#),
        "{p0_html}"
    );
    assert!(!p0_html.contains("enclosingSpanInstanceId"), "{p0_html}");
    assert!(session.advance().unwrap().done);
}
