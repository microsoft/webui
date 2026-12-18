// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

//! Hybrid DPU out-of-order streaming integration tests.

use std::sync::Arc;

use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    BoundaryInstanceId, BoundaryMode, HandlerError, Protocol, SessionOptions, StreamingSession,
    WebUIHandler,
};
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
fn light_dom_component_boundary_supports_both_inline_and_deferred_out_of_order() {
    let protocol = build_protocol(
        &document(r#"<light-shell greeting="Hello"></light-shell>"#),
        &[
            (
                "light-shell",
                r#"<div class="shell"><boundary name="slot" defer><fallback><div class="skel">wait</div></fallback><leaf-card></leaf-card><span>{{greeting}}</span></boundary></div>"#,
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

    // 1. Inline resume still works with zero `<template for>` overhead:
    {
        let mut session = new_session(Arc::clone(&protocol), None);
        let s0 = session.start(&test_json!({})).unwrap();
        let b0 = s0.boundary.unwrap();
        assert!(b0.deferrable);
        let r0 = session
            .resume(
                b0.instance_id,
                &test_json!({ "title": "Leaf" }),
                BoundaryMode::Final,
            )
            .unwrap();
        let r0_html = utf8(&r0.bytes);
        assert!(
            r0_html.contains(
                r#"<leaf-card data-ws data-ws-enclosing="0"><em>Leaf</em></leaf-card><span>Hello</span>"#
            ),
            "{r0_html}"
        );
        assert!(
            r0_html.contains(r#""enclosingSpanInstanceId":0"#),
            "{r0_html}"
        );
        assert!(!r0_html.contains("<!--/ws:0-->"), "{r0_html}");
        let done = session.advance().unwrap();
        assert!(done.done);
        let done_html = utf8(&done.bytes);
        assert!(done_html.contains("<!--/ws:0-->"), "{done_html}");
        assert!(done_html.contains("[1,3,0,"), "{done_html}");
        assert!(!done_html.contains("pendingDeferred"), "{done_html}");
    }

    // 2. Out-of-order defer emits fallback, marks pendingDeferred on owner span, and patches at body_end:
    {
        let mut session = new_session(protocol, None);
        let s0 = session.start(&test_json!({})).unwrap();
        let b0 = s0.boundary.unwrap();
        assert!(b0.deferrable);

        let s1 = session.advance().unwrap();
        assert!(!s1.done);
        assert!(s1.boundary.is_none());
        let s1_html = utf8(&s1.bytes);
        assert!(
            s1_html.contains(r#"<?start name="wb0"><div class="skel">wait</div><?end>"#),
            "{s1_html}"
        );
        assert!(s1_html.contains("<!--/ws:0-->"), "{s1_html}");
        assert!(
            s1_html.contains(r#""pendingDeferred":1"#),
            "owner span must declare pendingDeferred=1: {s1_html}"
        );

        let p0 = session
            .resume(
                b0.instance_id,
                &test_json!({ "title": "Deferred Leaf" }),
                BoundaryMode::Final,
            )
            .unwrap();
        let p0_html = utf8(&p0.bytes);
        assert!(
            p0_html.contains(
                r#"<template for="wb0"><!--wb:0--><leaf-card data-ws data-ws-enclosing="0"><em>Deferred Leaf</em></leaf-card><span>Hello</span><!--/wb:0-->"#
            ),
            "{p0_html}"
        );
        assert!(
            p0_html.contains(r#""enclosingSpanInstanceId":0"#),
            "{p0_html}"
        );
        assert!(session.advance().unwrap().done);
    }
}

#[test]
fn routed_light_dom_shell_hydrates_early_while_outlet_child_defers_b_c_a() {
    let protocol = build_protocol(
        &document(concat!(
            r#"<route path="/" component="app-shell">"#,
            r#"<route path="/" component="home-page" exact></route>"#,
            r#"<route path="/about" component="about-page" exact></route>"#,
            "</route>",
        )),
        &[
            (
                "app-shell",
                r#"<div class="shell"><header>{{title}}</header><main><outlet /></main></div>"#,
                None,
                true,
            ),
            (
                "home-page",
                concat!(
                    "<section>",
                    r#"<boundary name="slot-a" defer><fallback><p>Loading A</p></fallback><widget-a></widget-a></boundary>"#,
                    r#"<boundary name="slot-b" defer><fallback><p>Loading B</p></fallback><widget-b></widget-b></boundary>"#,
                    r#"<boundary name="slot-c" defer><fallback><p>Loading C</p></fallback><div class="plain">{{title}}</div></boundary>"#,
                    "</section>",
                ),
                None,
                true,
            ),
            ("about-page", "<article>About</article>", None, true),
            ("widget-a", "<p>A:{{title}}</p>", None, true),
            ("widget-b", "<p>B:{{count}}</p>", None, true),
        ],
        ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        },
    );

    // 1. `/` route: app-shell closes with NO pendingDeferred while home-page parks 3 deferred boundaries.
    let mut session = new_session(Arc::clone(&protocol), None);
    let s0 = session.start(&test_json!({ "title": "Shell" })).unwrap();
    let b_a = s0.boundary.expect("slot-a");
    assert_eq!(b_a.name.as_ref(), "slot-a");
    assert!(b_a.deferrable);
    let s0_html = utf8(&s0.bytes);
    assert!(
        s0_html.contains(r#"<!--ws:0--><app-shell data-ws data-ws-span="0">"#),
        "{s0_html}"
    );
    assert!(
        s0_html.contains(r#"<!--ws:1--><home-page data-ws data-ws-span="1">"#),
        "{s0_html}"
    );

    let s1 = session.advance().unwrap();
    let b_b = s1.boundary.expect("slot-b");
    assert_eq!(b_b.name.as_ref(), "slot-b");
    assert!(b_b.deferrable);

    let s2 = session.advance().unwrap();
    let b_c = s2.boundary.expect("slot-c");
    assert_eq!(b_c.name.as_ref(), "slot-c");
    assert!(b_c.deferrable);

    let s3 = session.advance().unwrap();
    assert!(!s3.done);
    assert!(s3.boundary.is_none());
    assert_eq!(session.deferred_count(), 3);
    let s3_html = utf8(&s3.bytes);
    // home-page (span 1) closes with pendingDeferred: 3
    assert!(s3_html.contains("<!--/ws:1-->"), "{s3_html}");
    assert!(s3_html.contains(r#"[0,3,1,"#), "{s3_html}");
    assert!(s3_html.contains(r#""pendingDeferred":3"#), "{s3_html}");
    // app-shell (span 0) closes IMMEDIATELY after with NO pendingDeferred so it hydrates early!
    let shell_span_pos = s3_html.find("[1,3,0,").expect("app-shell span completion");
    assert!(
        !s3_html[shell_span_pos..].contains("pendingDeferred"),
        "app-shell must not carry pendingDeferred: {}",
        &s3_html[shell_span_pos..]
    );

    // Resolve out-of-order: B -> C -> A
    let pb = session
        .resume(
            b_b.instance_id,
            &test_json!({ "count": 42 }),
            BoundaryMode::Final,
        )
        .unwrap();
    let pb_html = utf8(&pb.bytes);
    assert!(pb_html.contains(r#"<template for="wb1"><!--wb:1--><widget-b data-ws data-ws-enclosing="1"><p>B:42</p></widget-b><!--/wb:1-->"#), "{pb_html}");
    assert!(
        pb_html.contains(r#""enclosingSpanInstanceId":1"#),
        "{pb_html}"
    );

    // C has no inner custom elements, yet stays interactive because enclosingSpanInstanceId=1 parks home-page.
    let pc = session
        .resume(
            b_c.instance_id,
            &test_json!({ "title": "Loaded C" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let pc_html = utf8(&pc.bytes);
    assert!(
        pc_html.contains(
            r#"<template for="wb2"><!--wb:2--><div class="plain">Loaded C</div><!--/wb:2-->"#
        ),
        "{pc_html}"
    );
    assert!(
        pc_html.contains(r#""enclosingSpanInstanceId":1"#),
        "{pc_html}"
    );
    assert!(
        pc_html.contains(r#""title":"Loaded C""#),
        "owner state must project for component-owned plain HTML deferred slot: {pc_html}"
    );

    let pa = session
        .resume(
            b_a.instance_id,
            &test_json!({ "title": "Loaded A" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let pa_html = utf8(&pa.bytes);
    assert!(pa_html.contains(r#"<template for="wb0"><!--wb:0--><widget-a data-ws data-ws-enclosing="1"><p>A:Loaded A</p></widget-a><!--/wb:0-->"#), "{pa_html}");
    assert!(
        pa_html.contains(r#""enclosingSpanInstanceId":1"#),
        "{pa_html}"
    );

    let done = session.advance().unwrap();
    assert!(done.done);

    // 2. `/about` route (no boundaries under app-shell's outlet): streams cleanly with zero-occurrence span!
    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));
    let mut about_session = StreamingSession::new(
        handler,
        protocol,
        SessionOptions::new("index.html", "/about"),
    )
    .unwrap();
    let about_step = about_session
        .start(&test_json!({ "title": "About" }))
        .unwrap();
    assert!(about_step.done);
    let about_html = utf8(&about_step.bytes);
    assert!(
        about_html.contains("<about-page data-ws><article>About</article></about-page>"),
        "{about_html}"
    );
    assert!(about_html.contains("[0,3,0,"), "{about_html}");
    assert!(about_html.contains("[1,4,0,{}]"), "{about_html}");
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

#[test]
fn update_rejects_out_of_range_instance_ids_without_panicking() {
    let protocol = build_protocol(
        &document(r#"<boundary name="slot"><p>{{msg}}</p></boundary>"#),
        &[],
        ParserOptions::default(),
    );
    let mut session = new_session(protocol, None);
    let s0 = session.start(&test_json!({ "msg": "hi" })).unwrap();
    let b0 = s0.boundary.unwrap();
    session
        .resume(
            b0.instance_id,
            &test_json!({ "msg": "hi" }),
            BoundaryMode::Updatable,
        )
        .unwrap();

    for bad_id in [512u32, 999, u32::MAX] {
        let err = session
            .update(
                BoundaryInstanceId::from_raw(bad_id),
                &test_json!({ "msg": "next" }),
            )
            .expect_err("out-of-range instance ID must fail fallibly");
        assert!(
            matches!(err, HandlerError::StreamingBoundary(_)),
            "expected StreamingBoundary error for {bad_id}, got {err:?}"
        );
    }
}

#[test]
fn sparse_declaration_id_and_braced_boundary_key_stream_cleanly() {
    use std::collections::HashMap;
    use webui_protocol::{FragmentList, WebUIFragment};

    let sparse_decl_0 = 1_000_000u32;
    let sparse_decl_1 = 1_000_001u32;
    let mut b0_frag = WebUIFragment::boundary(
        sparse_decl_0,
        "index.html",
        "sparse-first",
        Some("{{ first_key.id }}".to_string()),
    );
    let mut b1_frag = WebUIFragment::boundary(
        sparse_decl_1,
        "index.html",
        "sparse-second",
        Some("{{ second_key.id }}".to_string()),
    );
    if let Some(webui_protocol::web_ui_fragment::Fragment::Boundary(ref mut b)) = b0_frag.fragment {
        b.deferrable = true;
    }
    if let Some(webui_protocol::web_ui_fragment::Fragment::Boundary(ref mut b)) = b1_frag.fragment {
        b.deferrable = true;
    }
    let structural = |name: &str| WebUIFragment::signal(format!("}}}}}}webui:{name}"), true);
    let fragments = HashMap::from([(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<!doctype html><html><head>"),
                structural("head_start"),
                structural("head_end"),
                WebUIFragment::raw("</head><body>"),
                structural("body_start"),
                b0_frag,
                WebUIFragment::raw("<p>first</p>"),
                WebUIFragment::boundary_end(sparse_decl_0),
                b1_frag,
                WebUIFragment::raw("<p>second</p>"),
                WebUIFragment::boundary_end(sparse_decl_1),
                structural("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: true,
        },
    )]);
    let mut proto = WebUIProtocol::new(fragments);
    proto.build_id = "sparse-test".into();
    let encoded = proto.to_protobuf().expect("sparse protocol encodes");
    let protocol = Arc::new(Protocol::from_protobuf(&encoded).expect("sparse protocol validates"));

    let mut session = new_session(protocol, None);
    let s0 = session
        .start(&test_json!({
            "first_key": { "id": "row-42" },
            "second_key": { "id": "row-99" },
            "unused": "dropped"
        }))
        .unwrap();
    let b0 = s0.boundary.expect("first boundary discovered");
    assert_eq!(b0.declaration_id, sparse_decl_0);
    assert_eq!(
        b0.key,
        Some(webui_handler::BoundaryKey::String("row-42".into()))
    );

    // Deferring b0 advances into b1 using ONLY the projected state snapshot;
    // `second_key` is retained exclusively because ContinuationStatePlan
    // normalized `{{ second_key.id }}` to top-level key `second_key`.
    let s1 = session.advance().unwrap();
    assert!(utf8(&s1.bytes).contains(r#"<?marker name="wb0">"#));
    let b1 = s1.boundary.expect("second boundary discovered");
    assert_eq!(b1.declaration_id, sparse_decl_1);
    assert_eq!(
        b1.key,
        Some(webui_handler::BoundaryKey::String("row-99".into()))
    );

    let s2 = session.advance().unwrap();
    assert!(utf8(&s2.bytes).contains(r#"<?marker name="wb1">"#));
    let p1 = session
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(utf8(&p1.bytes).contains("<p>second</p>"));
    let p0 = session
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(utf8(&p0.bytes).contains("<p>first</p>"));
    assert!(session.advance().unwrap().done);
}

#[test]
fn late_deferred_boundary_after_many_inline_commits_works_cleanly() {
    let mut body = String::new();
    for i in 0..32 {
        body.push_str(&format!(r#"<boundary name="b{i}"><p>{i}</p></boundary>"#));
    }
    let protocol = build_protocol(&document(&body), &[], ParserOptions::default());
    let mut session = new_session(protocol, None);

    let mut step = session.start(&test_json!({})).unwrap();
    for _ in 0..31 {
        let b = step.boundary.expect("inline boundary");
        session
            .resume_current(b.instance_id, BoundaryMode::Final)
            .unwrap();
        step = session.advance().unwrap();
    }
    let late = step.boundary.expect("late boundary 31");
    assert_eq!(late.instance_id.raw(), 31);
    let shell_end = session.advance().unwrap();
    assert!(utf8(&shell_end.bytes).contains(r#"<?marker name="wb31">"#));
    assert_eq!(session.deferred_count(), 1);
    let patch = session
        .resume_current(late.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(
        utf8(&patch.bytes).contains(r#"<template for="wb31"><p>31</p></template>"#),
        "{}",
        utf8(&patch.bytes)
    );
    assert_eq!(session.deferred_count(), 0);
    assert!(session.advance().unwrap().done);
}

#[test]
fn deferred_resume_preserves_foreign_cdata_and_hoists_after_html_bogus_cdata() {
    let protocol = build_protocol(
        &document(concat!(
            r#"<boundary name="foreign">{{{foreignRaw}}}</boundary>"#,
            r#"<boundary name="html">{{{htmlRaw}}}</boundary>"#,
        )),
        &[],
        ParserOptions::default(),
    );

    let mut session = new_session(protocol, None);
    let s0 = session.start(&test_json!({})).unwrap();
    let b0 = s0.boundary.expect("foreign boundary");
    let s1 = session.advance().unwrap();
    let b1 = s1.boundary.expect("html boundary");
    let s2 = session.advance().unwrap();
    assert!(!s2.done && s2.boundary.is_none());

    // Foreign CDATA directly inside <svg><foreignObject> must stay verbatim
    // inside <template for="wb0"> without hoisting or removing its text.
    let foreign_payload = r#"<svg><foreignObject><![CDATA[keep><link rel="preload" as="script" href="/foreign-cdata.js">]]></foreignObject></svg>"#;
    let p0 = session
        .resume(
            b0.instance_id,
            &test_json!({ "foreignRaw": foreign_payload }),
            BoundaryMode::Final,
        )
        .unwrap();
    let p0_html = utf8(&p0.bytes);
    assert!(
        p0_html.starts_with(r#"<template for="wb0">"#),
        "foreign CDATA must not hoist links ahead of <template>: {p0_html}"
    );
    assert!(
        p0_html.contains(foreign_payload),
        "foreign CDATA bytes must stay intact inside deferred patch: {p0_html}"
    );

    // True HTML treats `<![CDATA[...>` as a bogus comment ending at the first
    // `>`, so a following `<link rel="preload">` is hoisted before `<template>`.
    let html_payload = r#"<div><![CDATA[bogus><link rel="preload" as="script" href="/html-after-bogus.js">]]></div>"#;
    let p1 = session
        .resume(
            b1.instance_id,
            &test_json!({ "htmlRaw": html_payload }),
            BoundaryMode::Final,
        )
        .unwrap();
    let p1_html = utf8(&p1.bytes);
    let hoisted_tag = r#"<link rel="preload" as="script" href="/html-after-bogus.js">"#;
    assert!(
        p1_html.starts_with(&format!(r#"{hoisted_tag}<template for="wb1">"#)),
        "HTML bogus-comment CDATA must hoist following preload link ahead of <template>: {p1_html}"
    );
    assert!(
        p1_html.contains(r#"<div><![CDATA[bogus>]]></div>"#),
        "hoisted link should be moved out of deferred template body: {p1_html}"
    );

    assert!(session.advance().unwrap().done);
}

#[test]
fn deferred_resume_preserves_double_escaped_script_and_hoists_following_links() {
    let protocol = build_protocol(
        &document(r#"<boundary name="s">{{{rawScript}}}</boundary>"#),
        &[],
        ParserOptions::default(),
    );

    let mut session = new_session(protocol, None);
    let s0 = session.start(&test_json!({})).unwrap();
    let b0 = s0.boundary.expect("script boundary");
    let s1 = session.advance().unwrap();
    assert!(!s1.done && s1.boundary.is_none());

    let script_body = concat!(
        r#"<script><!-- <script>var s = 1;</script>"#,
        r#"<link rel="preload" as="script" href="/inside-double-escaped.js"> --> </script>"#,
    );
    let outside_link = r#"<link rel="preload" as="script" href="/outside-script.js">"#;
    let payload = format!("{script_body}{outside_link}");

    let patch = session
        .resume(
            b0.instance_id,
            &test_json!({ "rawScript": payload }),
            BoundaryMode::Final,
        )
        .unwrap();
    let patch_html = utf8(&patch.bytes);
    assert!(
        patch_html.starts_with(&format!(r#"{outside_link}<template for="wb0">"#)),
        "link after real </script> must hoist ahead of <template>: {patch_html}"
    );
    assert!(
        patch_html.contains(script_body),
        "double-escaped <script> body and its literal <link> must remain verbatim: {patch_html}"
    );
    assert!(
        !patch_html
            .starts_with(r#"<link rel="preload" as="script" href="/inside-double-escaped.js">"#),
        "literal <link> inside double-escaped <script> must not be hoisted: {patch_html}"
    );

    assert!(session.advance().unwrap().done);
}

#[test]
fn deferred_resume_hoists_link_override_under_style_default() {
    let options = ParserOptions {
        css_strategy: CssStrategy::Style,
        dom_strategy: DomStrategy::Shadow,
        ..Default::default()
    };
    let mut parser =
        HtmlParser::with_plugin_options(Box::new(WebUIParserPlugin::new()), options.clone());
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new(
            "link-panel",
            r#"<template shadowrootmode="open"><div class="lp">{{title}}</div></template>"#,
            Some(".lp { color: teal; }"),
            false,
        ))
        .unwrap();
    parser
        .parse(
            "index.html",
            &document(
                r#"<main><boundary name="hero" defer><link-panel></link-panel></boundary></main>"#,
            ),
        )
        .unwrap();
    let mut raw = WebUIProtocol::new(parser.into_fragment_records());
    raw.set_css_strategy(webui_protocol::CssStrategy::Style);
    raw.initial_state_strategy = InitialStateStrategy::Components as i32;
    raw.build_id = "dpu-mixed-link-override".into();
    raw.components.insert(
        "link-panel".to_string(),
        ComponentData {
            css: String::new(),
            css_href: "/link-panel.css".to_string(),
            css_strategy: Some(webui_protocol::CssStrategy::Link as i32),
            template_json: r#"{"v":8,"h":"<div class=\"lp\"></div>"}"#.to_string(),
            uses_shadow_dom: true,
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["title".to_string()],
            ..Default::default()
        },
    );
    raw.populate_style_closures(&["index.html"]);

    let protocol = Arc::new(Protocol::new(raw));
    let mut session = new_session(protocol, None);

    let s0 = session.start(&test_json!({})).unwrap();
    let b0 = s0.boundary.expect("deferred hero boundary");
    let s1 = session.advance().unwrap();
    assert!(!s1.done && s1.boundary.is_none());

    let patch = session
        .resume(
            b0.instance_id,
            &test_json!({ "title": "Hoisted Link" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let patch_html = utf8(&patch.bytes);
    assert!(
        patch_html.starts_with(
            r#"<link rel="preload" as="style" href="&#x2F;link-panel.css"><template for="wb0">"#
        ) || patch_html.starts_with(
            r#"<link rel="preload" as="style" href="/link-panel.css"><template for="wb0">"#
        ),
        "expected .link.css override inside <boundary defer> under --css style to hoist preload ahead of <template for=\"wb0\">: {patch_html}"
    );
    assert!(
        patch_html.contains("Hoisted Link"),
        "deferred patch should render bound content: {patch_html}"
    );
    assert!(session.advance().unwrap().done);
}
