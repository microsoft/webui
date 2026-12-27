// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

//! Progressive streaming protocol integration coverage.

use std::sync::Arc;

use webui_handler::{
    BoundaryInstanceId, BoundaryKey, BoundaryMode, FlushWriter, HandlerError, Protocol,
    RenderOptions, ResponseWriter, SessionOptions, StreamingSession, WebUIHandler,
};
use webui_parser::{ComponentRegistration, HtmlParser, ParserOptions};
use webui_protocol::{
    ComponentData, CssStrategy, InitialStateStrategy, StateProjectionMode, WebUIProtocol,
};
use webui_test_utils::test_json;

fn parsed_protocol(entry: &str, components: &[(&str, &str)]) -> Arc<Protocol> {
    Arc::new(Protocol::new(parsed_protocol_data(entry, components)))
}

fn parsed_protocol_data(entry: &str, components: &[(&str, &str)]) -> WebUIProtocol {
    let mut parser = HtmlParser::new();
    for (tag, template) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, None, true))
            .unwrap();
    }
    parser.parse("index.html", entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    for (tag, _) in components {
        protocol.components.insert(
            (*tag).to_string(),
            ComponentData {
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol
}

fn new_session(protocol: Arc<Protocol>, path: &str) -> StreamingSession {
    StreamingSession::new(
        Arc::new(WebUIHandler::new()),
        protocol,
        SessionOptions::new("index.html", path),
    )
    .unwrap()
}

fn document(body: &str) -> String {
    format!("<html><head></head><body>{body}</body></html>")
}

#[test]
fn component_local_boundary_suspends_and_emits_span_contract() {
    let protocol = parsed_protocol(
        &document(r#"<shell-card title="frozen"></shell-card>"#),
        &[
            (
                "shell-card",
                concat!(
                    "<section>",
                    r#"<boundary name="inside"><child-box label="{{title}}"></child-box></boundary>"#,
                    "<footer>tail</footer></section>",
                ),
            ),
            ("child-box", "<span>{{label}}</span>"),
        ],
    );
    let mut session = new_session(protocol, "/");

    let start = session.start(&test_json!({})).unwrap();
    let boundary = start.boundary.unwrap();
    assert_eq!(boundary.name.as_ref(), "inside");
    assert_eq!(boundary.owner.as_ref(), "shell-card");
    let shell = String::from_utf8(start.bytes).unwrap();
    assert!(shell.contains(r#"<!--ws:0--><shell-card title="frozen" data-ws data-ws-span="0">"#));
    assert!(!shell.contains("<!--wb:0-->"));

    let committed = session
        .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    assert!(!committed.done && committed.boundary.is_none());
    let html = String::from_utf8(committed.bytes).unwrap();
    assert!(html.contains(r#"<!--wb:0--><child-box label="frozen" data-ws data-ws-enclosing="0">"#));
    assert!(html.contains(r#"<!--/wb:0--><script type="application/json" data-webui-boundary>[0,0,0,{"declarationId":0,"enclosingSpanInstanceId":0"#));
    // The committed step stops at its checkpoint: the component tail and the
    // span completion that follow belong to the next step.
    assert!(!html.contains("<footer>tail</footer>"));
    assert!(!html.contains("<!--/ws:0-->"));

    let end = session.advance().unwrap();
    assert!(end.done);
    let tail = String::from_utf8(end.bytes).unwrap();
    assert!(tail.contains("<footer>tail</footer>"));
    assert!(tail.contains(
        r#"</shell-card><!--/ws:0--><script type="application/json" data-webui-boundary>[1,3,0,"#
    ));
    assert!(tail.contains("[2,4,0,{}]"));
    assert!(tail.contains("</script><webui-hydrate></webui-hydrate>"));
}

#[test]
fn span_completion_reuses_the_exact_prior_full_state() {
    let protocol = parsed_protocol(
        &document("<shell-card></shell-card>"),
        &[
            (
                "shell-card",
                r#"<boundary name="inside"><child-box></child-box></boundary><tail-box></tail-box>"#,
            ),
            ("child-box", "<span>child</span>"),
            ("tail-box", "<footer>tail</footer>"),
        ],
    );
    let mut session = new_session(protocol, "/");
    let state = test_json!({
        "large": "the-state-value-must-appear-only-once",
        "nested": { "count": 42 }
    });

    let start = session.start(state).unwrap();
    let boundary = start.boundary.unwrap();
    let committed = session
        .resume_current(boundary.instance_id, BoundaryMode::Updatable)
        .unwrap();
    let update = session
        .update(
            boundary.instance_id,
            &test_json!({ "nested": { "count": 43 } }),
        )
        .unwrap();
    let completed = session.advance().unwrap();
    assert!(completed.done);

    let html = String::from_utf8([committed.bytes, update, completed.bytes].concat()).unwrap();
    assert_eq!(
        html.matches("the-state-value-must-appear-only-once")
            .count(),
        1,
        "the span must reference rather than reserialize its parent's full state"
    );
    assert!(
        html.contains(r#"[2,3,0,{"componentStyles":"#) && html.contains(r#""stateRef":0"#),
        "the span completion must carry a backward reference: {html}"
    );
    assert!(
        html.contains(r#""closures":{"shell-card":[],"tail-box":[]}"#),
        "boundary-free descendants after the checkpoint must stay in the span capture: {html}"
    );
    assert!(!html.contains(r#""inventory""#), "{html}");
}

#[test]
fn span_completion_reuses_a_subset_and_serializes_only_its_delta() {
    let mut protocol = parsed_protocol_data(
        &document("<shell-card></shell-card>"),
        &[
            (
                "shell-card",
                r#"<boundary name="inside"><child-box></child-box></boundary><footer>tail</footer>"#,
            ),
            ("child-box", "<span>child</span>"),
        ],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "shell-card".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["todos".to_string(), "toolbar".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    protocol.components.insert(
        "child-box".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["todos".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    let mut session = new_session(Arc::new(Protocol::new(protocol)), "/");
    let start = session
        .start(test_json!({
            "todos": "large-shared-state",
            "toolbar": "ready"
        }))
        .unwrap();
    let boundary = start.boundary.unwrap();
    let committed = session
        .resume(
            boundary.instance_id,
            test_json!({ "todos": "large-shared-state" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let completed = session.advance().unwrap();

    let html = String::from_utf8([committed.bytes, completed.bytes].concat()).unwrap();
    assert_eq!(
        html.matches("large-shared-state").count(),
        1,
        "the shared projection must be serialized only once"
    );
    assert!(html.contains(r#""state":{"todos":"large-shared-state"}"#));
    assert!(html.contains(r#""stateRef":0,"stateDelta":{"toolbar":"ready"}"#));
}

#[test]
fn changed_resume_state_starts_a_new_reference_base() {
    let mut protocol = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="first"><child-box></child-box></boundary>"#,
            r#"<boundary name="second"><child-box></child-box></boundary>"#,
        )),
        &[("child-box", "<span>child</span>")],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "child-box".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["todos".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    let mut session = new_session(Arc::new(Protocol::new(protocol)), "/");
    let first = session
        .start(test_json!({ "todos": "first" }))
        .unwrap()
        .boundary
        .unwrap();
    session
        .resume_current(first.instance_id, BoundaryMode::Final)
        .unwrap();
    let second = session.advance().unwrap().boundary.unwrap();
    let committed = session
        .resume(
            second.instance_id,
            test_json!({ "todos": "second" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let html = String::from_utf8(committed.bytes).unwrap();

    assert!(html.contains(r#""state":{"todos":"second"}"#));
    assert!(
        !html.contains("stateRef"),
        "a state revision must not reference an older projection"
    );
}

#[test]
fn unchanged_owned_resume_preserves_the_reference_base() {
    for strategy in [InitialStateStrategy::Full, InitialStateStrategy::Components] {
        let mut protocol = parsed_protocol_data(
            &document(concat!(
                r#"<boundary name="first"><child-box></child-box></boundary>"#,
                r#"<boundary name="second"><child-box></child-box></boundary>"#,
            )),
            &[("child-box", "<span>{{todos}}</span>")],
        );
        protocol.initial_state_strategy = strategy as i32;
        protocol.components.insert(
            "child-box".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["todos".to_string()],
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
        let state = test_json!({ "todos": "large-shared-state" });
        let mut session = new_session(Arc::new(Protocol::new(protocol)), "/");
        let first = session.start(state.clone()).unwrap().boundary.unwrap();
        let first_commit = session
            .resume(first.instance_id, state.clone(), BoundaryMode::Final)
            .unwrap();
        let second = session.advance().unwrap().boundary.unwrap();
        let second_commit = session
            .resume(second.instance_id, state, BoundaryMode::Final)
            .unwrap();
        let html = String::from_utf8([first_commit.bytes, second_commit.bytes].concat()).unwrap();

        assert_eq!(
            html.matches(r#""state":{"todos":"large-shared-state"}"#)
                .count(),
            1,
            "unchanged projected state must be serialized once"
        );
        assert!(
            html.contains(r#""stateRef":"#),
            "the unchanged second resume must reference the first projection: {html}"
        );
    }
}

#[test]
fn native_attribute_does_not_leak_into_next_streamed_component() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="probe">"#,
            r#"<div title="{{nativeTitle}}"></div>"#,
            "<leaf-box></leaf-box>",
            "</boundary>",
        )),
        &[("leaf-box", "<span>{{title}}</span>")],
    );
    let mut session = new_session(protocol, "/");

    let state = test_json!({ "nativeTitle": "native", "title": "global" });
    let start = session.start(&state).unwrap();
    let boundary = start.boundary.unwrap();
    let committed = session
        .resume(boundary.instance_id, &state, BoundaryMode::Final)
        .unwrap();
    let html = String::from_utf8(committed.bytes).unwrap();
    assert!(
        html.contains(r#"<div title="native">"#),
        "native attribute should still render: {html}"
    );
    assert!(
        html.contains("<span>global</span>"),
        "component must resolve `title` from global state, not the leaked native attribute: {html}"
    );
    assert!(
        !html.contains("<span>native</span>"),
        "native attribute leaked into component state: {html}"
    );
}

#[test]
fn resume_writes_only_the_committed_boundary_and_advance_writes_the_tail() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="search"><p>results</p></boundary>"#,
            "<footer>tail</footer>",
        )),
        &[],
    );
    let mut session = new_session(protocol, "/");

    let start = session.start(&test_json!({})).unwrap();
    let boundary = start.boundary.unwrap();
    assert_eq!(boundary.name.as_ref(), "search");

    let committed = session
        .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    assert!(!committed.done && committed.boundary.is_none());
    let bytes = String::from_utf8(committed.bytes).unwrap();
    // Exact segment: the occurrence markers, its body, its record, and nothing
    // past the record's hydration sentinel.
    assert!(bytes.starts_with("<!--wb:0--><p>results</p><!--/wb:0--><script"));
    assert!(bytes.ends_with("<webui-hydrate></webui-hydrate>"));
    assert!(!bytes.contains("<footer>tail</footer>"));
    assert!(!bytes.contains("[1,4,0,{}]"));

    let tail = session.advance().unwrap();
    assert!(tail.done);
    let tail = String::from_utf8(tail.bytes).unwrap();
    assert!(tail.starts_with("<footer>tail</footer>"));
    assert!(tail.contains("[1,4,0,{}]"));
    assert!(!tail.contains("<!--wb:0-->"));
}

#[test]
fn multiple_boundaries_alternate_descriptor_commit_and_advance() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="first"><p>1</p></boundary>"#,
            "<hr>",
            r#"<boundary name="second"><p>2</p></boundary>"#,
            "<footer>tail</footer>",
        )),
        &[],
    );
    let mut session = new_session(protocol, "/");

    let start = session.start(&test_json!({})).unwrap();
    let first = start.boundary.clone().unwrap();
    assert_eq!(first.instance_id.raw(), 0);

    let committed = session
        .resume(first.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    assert!(committed.boundary.is_none() && !committed.done);

    let between = session.advance().unwrap();
    let second = between.boundary.clone().unwrap();
    assert_eq!(second.instance_id.raw(), 1);
    let between = String::from_utf8(between.bytes).unwrap();
    assert!(between.starts_with("<hr>"), "{between}");
    assert!(!between.contains("<!--wb:1-->"));

    let committed = session
        .resume(second.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    assert!(committed.boundary.is_none() && !committed.done);
    assert!(String::from_utf8(committed.bytes)
        .unwrap()
        .contains("<!--wb:1--><p>2</p><!--/wb:1-->"));

    let end = session.advance().unwrap();
    assert!(end.done && end.boundary.is_none());
    assert!(String::from_utf8(end.bytes)
        .unwrap()
        .contains("<footer>tail</footer>"));
    assert!(session.is_done());
}

#[test]
fn inline_style_sources_require_reachable_placement_and_unpublished_styles() {
    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    const CSS: &str = "p{color:rebeccapurple}";
    const ESCAPED_CSS: &str = r#"p::before{content:"</STYLE>"}"#;
    let components = [
        ("hidden-wrap", "<hidden-leaf></hidden-leaf>", CSS),
        ("hidden-leaf", "<p>Hidden</p>", CSS),
        ("live-card", "<p>Shown</p>", CSS),
        ("escaped-card", "<p>Escaped</p>", ESCAPED_CSS),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry = document(concat!(
        r#"<boundary name="first"><template id="sample"><hidden-wrap></hidden-wrap></template>"#,
        "<live-card></live-card><live-card></live-card><escaped-card></escaped-card></boundary>",
        r#"<boundary name="second"><live-card></live-card></boundary>"#,
    ));
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.build_id = "inline-style-inventory-test".into();

    let mut session = new_session(Arc::new(Protocol::new(protocol)), "/");
    let state = test_json!({});
    let first = session.start(&state).unwrap().boundary.unwrap();
    let first = session
        .resume(first.instance_id, &state, BoundaryMode::Final)
        .unwrap();
    let html = String::from_utf8(first.bytes).unwrap();
    let live_style = r#"<style data-webui-resource="live-card" data-webui-strategy="style""#;
    assert_eq!(html.matches(live_style).count(), 2);
    assert!(html
        .split_once(live_style)
        .unwrap()
        .1
        .starts_with(" data-ws-style>"));
    assert_eq!(html.matches(" data-ws-style").count(), 1, "{html}");
    assert!(html.contains(r"<\/STYLE>"));

    let checkpoint_payload = |html: &str| {
        let (_, payload) = html.split_once(" data-webui-boundary>").unwrap();
        let (json, _) = payload.split_once("</script>").unwrap();
        let mut record: serde_json::Value = serde_json::from_str(json).unwrap();
        record[3].take()
    };
    let payload = checkpoint_payload(&html);
    assert_eq!(payload["styleInventory"], "0f");
    let styles = &payload["componentStyles"]["resources"];
    assert_eq!(
        styles["live-card"],
        test_json!({ "kind": "style", "css": null })
    );
    assert_eq!(styles["hidden-wrap"]["css"], CSS);
    assert_eq!(styles["hidden-leaf"]["css"], CSS);
    assert_eq!(styles["escaped-card"]["css"], ESCAPED_CSS);

    let second = session.advance().unwrap().boundary.unwrap();
    let second = session
        .resume(second.instance_id, &state, BoundaryMode::Final)
        .unwrap();
    let html = String::from_utf8(second.bytes).unwrap();
    assert!(html.contains(live_style));
    assert!(!html.contains(" data-ws-style"));
    assert!(checkpoint_payload(&html)["componentStyles"]["resources"]
        .get("live-card")
        .is_none());
    assert!(session.advance().unwrap().done);
}

#[test]
fn out_of_order_steps_are_rejected_without_poisoning() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="first"><p>1</p></boundary>"#,
            r#"<boundary name="second"><p>2</p></boundary>"#,
        )),
        &[],
    );
    let mut session = new_session(protocol, "/");

    // advance before start is an ordering error, and writes nothing.
    assert!(session
        .advance()
        .unwrap_err()
        .to_string()
        .contains("start must be called before this operation"));

    let first = session.start(&test_json!({})).unwrap().boundary.unwrap();
    // Resuming the wrong instance ID is rejected without poisoning.
    assert!(session
        .resume(
            BoundaryInstanceId::from_raw(99),
            &test_json!({}),
            BoundaryMode::Final,
        )
        .unwrap_err()
        .to_string()
        .contains("stale or does not match"));

    let committed = session
        .resume(first.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    assert!(committed.boundary.is_none());

    // Resuming again before advancing is rejected, and the response stays
    // usable: the very next advance still produces the second descriptor.
    assert!(session
        .resume(first.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap_err()
        .to_string()
        .contains("has not been advanced past"));
    let second = session.advance().unwrap().boundary.unwrap();
    assert_eq!(second.instance_id.raw(), 1);
    assert!(session
        .resume(second.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    assert!(session.advance().unwrap().done);
    assert!(session
        .advance()
        .unwrap_err()
        .to_string()
        .contains("already completed"));
}

#[test]
fn boundary_in_repeat_is_rejected_at_build_time() {
    let mut parser = HtmlParser::new();
    let error = parser
        .parse(
            "index.html",
            &document(
                r#"<for each="item in items"><boundary name="row" key="{{item.id}}"><p>{{item.label}}</p></boundary></for>"#,
            ),
        )
        .expect_err("a boundary inside a repeat must be rejected before render");
    assert!(
        error.to_string().contains("<for>"),
        "the diagnostic must name the repeat: {error}"
    );
}

#[test]
fn boundary_free_repeat_renders_atomically_inside_one_boundary() {
    // The whole finite list is one atomic checkpoint: it renders in the commit
    // step and leaves no resumable repeat state behind.
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="feed"><for each="item in items"><p>{{item.label}}</p></for></boundary>"#,
            "<footer>tail</footer>",
        )),
        &[],
    );
    let mut session = new_session(protocol, "/");
    let state = test_json!({ "items": [{ "label": "a" }, { "label": "b" }, { "label": "c" }] });

    let boundary = session.start(&state).unwrap().boundary.unwrap();
    let committed = session
        .resume(boundary.instance_id, &state, BoundaryMode::Final)
        .unwrap();
    assert!(committed.boundary.is_none() && !committed.done);
    let html = String::from_utf8(committed.bytes).unwrap();
    assert!(html.contains("<p>a</p><p>b</p><p>c</p>"), "{html}");
    assert!(!html.contains("<footer>tail</footer>"));

    let end = session.advance().unwrap();
    assert!(end.done);
    assert!(String::from_utf8(end.bytes)
        .unwrap()
        .contains("<footer>tail</footer>"));
}

#[test]
fn nested_repeats_and_components_inside_a_boundary_keep_loop_locals_and_capture() {
    // Nested repeats exercise the frame-driven walk (no recursion) and a
    // component inside a repeat body must still land in the enclosing
    // checkpoint's capture, so its template arrives with that record.
    let protocol = parsed_protocol(
        &document(
            r#"<boundary name="grid"><for each="row in rows"><section>{{row.name}}<for each="cell in row.cells"><cell-box label="{{cell}}" owner="{{row.name}}"></cell-box></for></section></for></boundary>"#,
        ),
        &[("cell-box", "<span>{{owner}}:{{label}}</span>")],
    );
    let mut session = new_session(protocol, "/");
    let state = test_json!({
        "rows": [
            { "name": "r1", "cells": ["a", "b"] },
            { "name": "r2", "cells": ["c"] }
        ]
    });

    let boundary = session.start(&state).unwrap().boundary.unwrap();
    let html = String::from_utf8(
        session
            .resume(boundary.instance_id, &state, BoundaryMode::Final)
            .unwrap()
            .bytes,
    )
    .unwrap();
    // The outer loop local stays visible inside the inner loop body, and the
    // inner local does not leak between rows.
    assert!(html.contains("<span>r1:a</span>"), "{html}");
    assert!(html.contains("<span>r1:b</span>"), "{html}");
    assert!(html.contains("<span>r2:c</span>"), "{html}");
    assert_eq!(html.matches("<span>").count(), 3);
    // The repeated component is captured by the enclosing checkpoint's closure metadata.
    assert!(
        html.contains(r#""closures":{"cell-box":[],"index.html":[]}"#),
        "{html}"
    );
    assert!(!html.contains(r#""inventory""#), "{html}");
    assert!(session.advance().unwrap().done);
}

#[test]
fn keyed_component_boundary_returns_gapless_descriptors_and_rejects_duplicates() {
    // `<for>` can no longer repeat a declaration, but two static callsites of a
    // boundary-bearing component still can, so keys stay live.
    let protocol = parsed_protocol(
        &document(
            r#"<row-item row-id="{{first}}"></row-item><row-item row-id="{{second}}"></row-item>"#,
        ),
        &[(
            "row-item",
            r#"<boundary name="row" key="{{rowId}}"><p>{{rowId}}</p></boundary>"#,
        )],
    );
    let mut session = new_session(Arc::clone(&protocol), "/");
    let state = test_json!({ "first": 10, "second": 20 });

    let first = session.start(&state).unwrap().boundary.unwrap();
    assert_eq!(first.instance_id.raw(), 0);
    assert_eq!(first.key, Some(BoundaryKey::Number(10.into())));
    assert!(session
        .resume(first.instance_id, &state, BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());

    let second = session.advance().unwrap().boundary.unwrap();
    assert_eq!(second.instance_id.raw(), 1);
    assert_eq!(second.key, Some(BoundaryKey::Number(20.into())));
    assert!(session
        .resume(second.instance_id, &state, BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    assert!(session.advance().unwrap().done);

    let mut duplicate = new_session(protocol, "/");
    let duplicate_state = test_json!({ "first": 7, "second": 7 });
    let first = duplicate.start(&duplicate_state).unwrap().boundary.unwrap();
    assert!(duplicate
        .resume(first.instance_id, &duplicate_state, BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    let error = duplicate.advance().unwrap_err();
    assert!(error.to_string().contains("duplicate key"));
    assert!(duplicate
        .advance()
        .unwrap_err()
        .to_string()
        .contains("poisoned"));
}

#[test]
fn resume_overlays_boundary_state_on_frozen_parent_and_lexical_locals() {
    let protocol = parsed_protocol(
        &document(r#"<row-item label="local"></row-item>"#),
        &[(
            "row-item",
            r#"<boundary name="row"><p>{{label}}/{{global}}</p></boundary>"#,
        )],
    );
    let mut session = new_session(protocol, "/");
    let first = session
        .start(&test_json!({ "global": "frozen" }))
        .unwrap()
        .boundary
        .unwrap();
    let committed = session
        .resume(
            first.instance_id,
            &test_json!({ "global": "boundary" }),
            BoundaryMode::Final,
        )
        .unwrap();
    assert!(String::from_utf8(committed.bytes)
        .unwrap()
        .contains("<p>local/boundary</p>"));
    assert!(session.advance().unwrap().done);
}

#[test]
fn false_if_discovers_no_occurrence_and_boundary_free_start_completes() {
    let protocol = parsed_protocol(
        &document(
            r#"<if condition="show"><boundary name="hidden"><p>no</p></boundary></if><p>done</p>"#,
        ),
        &[],
    );
    let mut session = new_session(protocol, "/");
    let step = session.start(&test_json!({ "show": false })).unwrap();

    assert!(step.done);
    assert!(step.boundary.is_none());
    let html = String::from_utf8(step.bytes).unwrap();
    assert!(!html.contains("<!--wb:"));
    assert!(html.contains("<p>done</p>"));
    assert!(html.contains("[0,4,0,{}]"));
}

#[test]
fn component_false_if_emits_generated_span_without_occurrence() {
    let protocol = parsed_protocol(
        &document(r#"<conditional-card show="{{show}}"></conditional-card>"#),
        &[(
            "conditional-card",
            r#"<if condition="show"><boundary name="ready"><p>yes</p></boundary></if>"#,
        )],
    );
    let mut hidden = new_session(Arc::clone(&protocol), "/");
    let hidden = hidden.start(&test_json!({ "show": false })).unwrap();
    assert!(hidden.done);
    let hidden_html = String::from_utf8(hidden.bytes).unwrap();
    assert!(!hidden_html.contains("<!--wb:"));
    assert!(hidden_html.contains("<!--ws:0--><conditional-card"));
    assert!(hidden_html.contains(r#"data-ws data-ws-span="0">"#));
    assert!(hidden_html.contains(
        r#"</conditional-card><!--/ws:0--><script type="application/json" data-webui-boundary>[0,3,0,"#
    ));
    assert!(hidden_html.contains("[1,4,0,{}]"));

    let mut shown = new_session(protocol, "/");
    let shown = shown.start(&test_json!({ "show": true })).unwrap();
    assert!(shown.boundary.is_some());
    assert!(String::from_utf8(shown.bytes)
        .unwrap()
        .contains("<!--ws:0--><conditional-card"));
}

#[test]
fn route_content_boundary_occurs_only_for_selected_route() {
    let entry = document(concat!(
        r#"<route path="/home" component="home-page"><boundary name="home-ready"><p>home</p></boundary></route>"#,
        r#"<route path="/about" component="about-page"><boundary name="about-ready"><p>about</p></boundary></route>"#,
    ));
    let protocol = parsed_protocol(
        &entry,
        &[
            ("home-page", "<h1>Home</h1>"),
            ("about-page", "<h1>About</h1>"),
        ],
    );

    let home = new_session(Arc::clone(&protocol), "/home")
        .start(&test_json!({}))
        .unwrap()
        .boundary
        .unwrap();
    assert_eq!(home.name.as_ref(), "home-ready");
    let about = new_session(Arc::clone(&protocol), "/about")
        .start(&test_json!({}))
        .unwrap()
        .boundary
        .unwrap();
    assert_eq!(about.name.as_ref(), "about-ready");

    let mut ordinary = StringWriter::default();
    WebUIHandler::new()
        .render(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/home"),
            &mut ordinary,
        )
        .unwrap();
    assert!(ordinary.output.contains("<p>home</p>"));
    assert!(!ordinary.output.contains("<p>about</p>"));
}

#[test]
fn selected_route_component_can_suspend_inside_generated_host() {
    let protocol = parsed_protocol(
        &document(r#"<route path="/" component="route-page"></route>"#),
        &[(
            "route-page",
            r#"<boundary name="route-body"><p>ready</p></boundary>"#,
        )],
    );
    let mut session = new_session(protocol, "/");
    let start = session.start(&test_json!({})).unwrap();
    assert_eq!(start.boundary.as_ref().unwrap().name.as_ref(), "route-body");
    assert!(String::from_utf8(start.bytes)
        .unwrap()
        .contains(r#"<!--ws:0--><route-page data-ws data-ws-span="0">"#));
}

#[test]
fn boundary_free_component_descends_owned_nested_routes() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<route path="/" component="route-shell">"#,
            r#"<route path="sections/:sectionId" component="section-page">"#,
            r#"<route path="topics/:topicId" component="topic-page">"#,
            r#"<route path="lessons/:lessonId" component="lesson-page"></route>"#,
            "</route></route></route>",
        )),
        &[
            (
                "route-shell",
                concat!(
                    "<layout-shell></layout-shell>",
                    r#"<boundary name="ready"><p>ready</p></boundary>"#,
                ),
            ),
            ("layout-shell", "<main><outlet /></main>"),
            (
                "section-page",
                "<h2>Section</h2><section><outlet /></section>",
            ),
            ("topic-page", "<h3>Topic</h3><article><outlet /></article>"),
            ("lesson-page", "<p>Lesson</p>"),
        ],
    );
    let mut session = new_session(protocol, "/sections/alpha/topics/beta/lessons/gamma");

    let start = session.start(&test_json!({})).unwrap();

    assert_eq!(start.boundary.as_ref().unwrap().name.as_ref(), "ready");
    let html = String::from_utf8(start.bytes).unwrap();
    let section = html.find("<h2>Section</h2>").unwrap();
    let topic = html.find("<h3>Topic</h3>").unwrap();
    let lesson = html.find("<p>Lesson</p>").unwrap();
    assert!(section < topic && topic < lesson, "{html}");
    assert!(html.contains(r#"<webui-route path="sections/:sectionId""#));
    assert!(html.contains(r#"<webui-route path="topics/:topicId""#));
    assert!(html.contains(r#"<webui-route path="lessons/:lessonId""#));
}

#[test]
fn selected_route_component_hydration_keys_survive_frozen_state() {
    let entry = document(concat!(
        r#"<route path="/selected" component="selected-page"></route>"#,
        r#"<route path="/inactive" component="inactive-page"></route>"#,
    ));
    let mut protocol = parsed_protocol_data(
        &entry,
        &[
            (
                "selected-page",
                r#"<boundary name="selected-ready"><p>selected</p></boundary>"#,
            ),
            ("inactive-page", "<p>inactive</p>"),
        ],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "selected-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["selectedHydration".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    protocol.components.insert(
        "inactive-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["inactiveHydration".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );

    let mut session = new_session(Arc::new(Protocol::new(protocol)), "/selected");
    let start = session
        .start(&test_json!({
            "selectedHydration": "frozen",
            "inactiveHydration": "do-not-send"
        }))
        .unwrap();
    let boundary = start.boundary.unwrap();
    let committed = session
        .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    let end = session.advance().unwrap();
    assert!(end.done);
    // The route host's own hydration state rides its span-completion record,
    // which the advance step writes after the boundary checkpoint.
    let html = String::from_utf8([committed.bytes, end.bytes].concat()).unwrap();
    assert!(html.contains(r#""state":{"selectedHydration":"frozen"}"#));
    assert!(!html.contains("inactiveHydration"));
}

#[test]
fn route_component_all_projection_keeps_full_state_for_resume() {
    let mut protocol = parsed_protocol_data(
        &document(r#"<route path="/" component="route-page"></route>"#),
        &[(
            "route-page",
            r#"<boundary name="route-ready"><p>ready</p></boundary>"#,
        )],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "route-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::All as i32,
            uses_shadow_dom: true,
            ..Default::default()
        },
    );

    let mut session = new_session(Arc::new(Protocol::new(protocol)), "/");
    let start = session
        .start(&test_json!({ "opaqueRuntimeState": "frozen" }))
        .unwrap();
    let boundary = start.boundary.unwrap();
    let committed = session
        .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    let end = session.advance().unwrap();
    assert!(end.done);
    assert!(String::from_utf8([committed.bytes, end.bytes].concat())
        .unwrap()
        .contains(r#""opaqueRuntimeState":"frozen""#));
}

#[test]
fn route_component_full_strategy_keeps_fast_state_for_resume() {
    let protocol = parsed_protocol(
        &document(r#"<route path="/" component="route-page"></route>"#),
        &[(
            "route-page",
            r#"<boundary name="route-ready"><p>ready</p></boundary>"#,
        )],
    );
    let mut session = new_session(protocol, "/");
    let start = session
        .start(&test_json!({ "fastRuntimeState": "frozen" }))
        .unwrap();
    let boundary = start.boundary.unwrap();
    let committed = session
        .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    assert!(String::from_utf8(committed.bytes)
        .unwrap()
        .contains(r#""fastRuntimeState":"frozen""#));
    assert!(session.advance().unwrap().done);
}

#[test]
fn generated_route_false_if_emits_span_without_boundary_occurrence() {
    let protocol = parsed_protocol(
        &document(r#"<route path="/" component="route-page"></route>"#),
        &[(
            "route-page",
            r#"<if condition="show"><boundary name="route-ready"><p>ready</p></boundary></if>"#,
        )],
    );
    let mut session = new_session(protocol, "/");
    let completed = session.start(&test_json!({ "show": false })).unwrap();
    assert!(completed.done);
    assert!(completed.boundary.is_none());
    let html = String::from_utf8(completed.bytes).unwrap();
    assert!(!html.contains("<!--wb:"));
    assert!(html.contains(r#"<!--ws:0--><route-page data-ws data-ws-span="0">"#));
    assert!(html.contains("</route-page><!--/ws:0-->"));
    assert!(html.contains(r#"<script type="application/json" data-webui-boundary>[0,3,0,"#));
    assert!(html.contains("[1,4,0,{}]"));
}

#[test]
fn generated_route_without_boundary_or_enclosing_range_is_rejected() {
    let protocol = parsed_protocol(
        &document(r#"<route path="/" component="plain-page"></route>"#),
        &[("plain-page", "<p>plain</p>")],
    );
    let error = new_session(protocol, "/")
        .start(&test_json!({}))
        .unwrap_err();
    assert!(matches!(error, HandlerError::StreamingBoundary(_)));
    assert!(error
        .to_string()
        .contains("component host has no boundary or generated component span"));
}

#[test]
fn nested_component_spans_are_outer_first_and_complete_inner_first() {
    let protocol = parsed_protocol(
        &document("<outer-card></outer-card>"),
        &[
            ("outer-card", "<main><inner-card></inner-card></main>"),
            (
                "inner-card",
                r#"<boundary name="ready"><leaf-card></leaf-card></boundary>"#,
            ),
            ("leaf-card", "<span>leaf</span>"),
        ],
    );
    let mut session = new_session(protocol, "/");
    let start = session.start(&test_json!({})).unwrap();
    let shell = String::from_utf8(start.bytes).unwrap();
    let outer = shell.find("<!--ws:0-->").unwrap();
    let inner = shell.find("<!--ws:1-->").unwrap();
    assert!(outer < inner);

    let boundary = start.boundary.unwrap();
    let committed = session
        .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    let commit = String::from_utf8(committed.bytes).unwrap();
    assert!(commit.contains(r#""enclosingSpanInstanceId":1"#));

    let end = session.advance().unwrap();
    assert!(end.done);
    let html = String::from_utf8(end.bytes).unwrap();
    let inner_end = html.find("<!--/ws:1-->").unwrap();
    let outer_end = html.find("<!--/ws:0-->").unwrap();
    assert!(inner_end < outer_end);
    assert!(html[inner_end..].contains("[1,3,1,"));
    assert!(html[outer_end..].contains("[2,3,0,"));
}

#[test]
fn update_targets_one_runtime_instance() {
    let protocol = parsed_protocol(
        &document(r#"<boundary name="live"><p>{{count}}</p></boundary>"#),
        &[],
    );
    let mut session = new_session(protocol, "/");
    let boundary = session
        .start(&test_json!({ "count": 1 }))
        .unwrap()
        .boundary
        .unwrap();
    let committed = session
        .resume(
            boundary.instance_id,
            &test_json!({ "count": 1 }),
            BoundaryMode::Updatable,
        )
        .unwrap();
    assert!(!committed.done);
    // An update lands between the commit and the tail: the response is still
    // open, so the host can revise the occurrence it just wrote.
    let update = String::from_utf8(
        session
            .update(boundary.instance_id, &test_json!({ "count": 2 }))
            .unwrap(),
    )
    .unwrap();
    assert!(update.contains("[1,2,0,{\"count\":2}]"));

    assert!(session.advance().unwrap().done);
    assert!(session
        .update(boundary.instance_id, &test_json!({ "count": 3 }))
        .unwrap_err()
        .to_string()
        .contains("already completed"));
}

#[test]
fn update_before_terminal_targets_the_runtime_occurrence() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="live"><p>{{count}}</p></boundary>"#,
            r#"<boundary name="later"><p>later</p></boundary>"#,
        )),
        &[],
    );
    let mut session = new_session(protocol, "/");
    let first = session
        .start(&test_json!({ "count": 1 }))
        .unwrap()
        .boundary
        .unwrap();
    assert!(session
        .resume(
            first.instance_id,
            &test_json!({ "count": 1 }),
            BoundaryMode::Updatable,
        )
        .unwrap()
        .boundary
        .is_none());
    let second = session.advance().unwrap().boundary.unwrap();
    let update = String::from_utf8(
        session
            .update(first.instance_id, &test_json!({ "count": 2 }))
            .unwrap(),
    )
    .unwrap();
    assert!(update.contains("[1,2,0,{\"count\":2}]"));
    assert!(session
        .resume(second.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    assert!(session.advance().unwrap().done);
}

#[test]
fn update_rejects_final_and_uncommitted_occurrences_without_poisoning() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="first"><p>first</p></boundary>"#,
            r#"<boundary name="second"><p>second</p></boundary>"#,
        )),
        &[],
    );
    let mut session = new_session(protocol, "/");
    let first = session.start(&test_json!({})).unwrap().boundary.unwrap();
    assert!(session
        .resume(first.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    let second = session.advance().unwrap().boundary.unwrap();
    assert!(session
        .update(first.instance_id, &test_json!({}))
        .unwrap_err()
        .to_string()
        .contains("committed as final"));
    assert!(session
        .update(second.instance_id, &test_json!({}))
        .unwrap_err()
        .to_string()
        .contains("has not committed"));
    assert!(session
        .resume(second.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    assert!(session.advance().unwrap().done);
}

#[test]
fn wrong_resume_id_is_recoverable_but_render_failure_poisons() {
    let protocol = parsed_protocol(
        &document(r#"<boundary name="ready"><p>ok</p></boundary>"#),
        &[],
    );
    let mut session = new_session(protocol, "/");
    let pending = session.start(&test_json!({})).unwrap().boundary.unwrap();
    assert!(session
        .resume(
            BoundaryInstanceId::from_raw(99),
            &test_json!({}),
            BoundaryMode::Final,
        )
        .unwrap_err()
        .to_string()
        .contains("stale"));
    assert!(session
        .resume(pending.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    assert!(session.advance().unwrap().done);

    let protocol = parsed_protocol(
        &document(
            r#"<boundary name="broken"><for each="item in bad"><p>{{item}}</p></for></boundary>"#,
        ),
        &[],
    );
    let mut broken = new_session(protocol, "/");
    let pending = broken
        .start(&test_json!({ "bad": {} }))
        .unwrap()
        .boundary
        .unwrap();
    assert!(matches!(
        broken.resume(
            pending.instance_id,
            &test_json!({ "bad": {} }),
            BoundaryMode::Final
        ),
        Err(HandlerError::TypeError(_))
    ));
    assert!(broken
        .resume(pending.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap_err()
        .to_string()
        .contains("poisoned"));
}

#[test]
fn ordinary_render_transparently_renders_boundary_body() {
    let protocol = parsed_protocol(
        &document(r#"<boundary name="ready"><strong>{{label}}</strong></boundary>"#),
        &[],
    );
    let mut writer = StringWriter::default();
    WebUIHandler::new()
        .render(
            &protocol,
            &test_json!({ "label": "ordinary" }),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    // The body is inline between the tape markers, so ordinary rendering must
    // emit it exactly once and skip both markers.
    assert_eq!(
        writer.output.matches("<strong>ordinary</strong>").count(),
        1
    );
    assert!(!writer.output.contains("<!--wb:"));
    assert!(!writer.output.contains("<!--/wb:"));
}

#[test]
fn adjacent_boundaries_do_not_flush_the_same_position_twice() {
    let protocol = parsed_protocol(
        &document(
            r#"<boundary name="first"><p>1</p></boundary><boundary name="second"><p>2</p></boundary>"#,
        ),
        &[],
    );
    let handler = WebUIHandler::new();
    let mut writer = FlushStringWriter::default();
    handler
        .render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    assert!(
        writer
            .flush_positions
            .windows(2)
            .all(|pair| pair[0] < pair[1]),
        "every flush must release bytes the previous flush did not: {:?}",
        writer.flush_positions
    );
    // One-shot `render_streaming` coalesces the shell prefix into the first
    // boundary commit: one checkpoint flush per boundary plus terminal.
    assert_eq!(writer.flushes, 3);
}

#[test]
fn deferred_boundary_reuses_earlier_non_empty_state_ref_across_empty_record() {
    let mut doc = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="deferred-first" defer><card-b></card-b></boundary>"#,
            r#"<boundary name="inline-heavy"><card-a></card-a></boundary>"#,
            r#"<boundary name="inline-empty"><static-nav></static-nav></boundary>"#,
        )),
        &[
            ("static-nav", "<nav>Home</nav>"),
            ("card-a", "<section>{{shared}} {{onlyA}}</section>"),
            ("card-b", "<aside>{{shared}} {{onlyB}}</aside>"),
        ],
    );
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    for (name, keys) in [
        ("static-nav", vec![]),
        ("card-a", vec!["onlyA", "shared"]),
        ("card-b", vec!["onlyB", "shared"]),
    ] {
        if let Some(c) = doc.components.get_mut(name) {
            c.hydration_mode = StateProjectionMode::Keys as i32;
            c.hydration_keys = keys.into_iter().map(str::to_string).collect();
        }
    }
    let protocol = Protocol::new(doc);
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let big_shared = "x".repeat(1024);
    let state = test_json!({ "shared": big_shared, "onlyA": "a", "onlyB": "b" });
    let mut writer = FlushStringWriter::default();
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    // Defer boundary 0 (`card-b`), commit boundary 1 (`card-a`, seq 0, sends `shared`),
    // commit boundary 2 (`static-nav`, seq 1, empty `{}`), advance to body_end, then
    // resume deferred boundary 0 (`card-b`, seq 2) — must reference seq 0 (`stateRef: 0`)
    // across the intervening empty record instead of duplicating `shared`!
    let s0 = response.start(&state).unwrap();
    let b0 = s0.boundary.unwrap().instance_id;
    let s1 = response.advance().unwrap();
    let b1 = s1.boundary.unwrap().instance_id;
    response.resume_current(b1, BoundaryMode::Final).unwrap();
    let s2 = response.advance().unwrap();
    let b2 = s2.boundary.unwrap().instance_id;
    response.resume_current(b2, BoundaryMode::Final).unwrap();
    response.advance().unwrap();
    response.resume_current(b0, BoundaryMode::Final).unwrap();
    response.advance().unwrap();

    assert_eq!(
        writer.output.matches(&big_shared).count(),
        // Rendered HTML in card-a + rendered HTML in card-b + ONE serialized JSON copy (not two!)
        3,
        "deferred boundary duplicated shared state instead of using stateRef"
    );
    assert!(
        writer.output.contains(r#""stateRef":0"#),
        "expected deferred boundary to emit stateRef:0 across empty intervening record: {}",
        writer.output
    );
}

#[test]
fn subsequent_checkpoint_with_only_already_sent_style_closure_omits_style_inventory() {
    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    const LEAF_CSS: &str = ".leaf{color:navy}";
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new(
            "shared-leaf",
            "<template><span class=\"leaf\">leaf</span></template>",
            Some(LEAF_CSS),
            false,
        ))
        .unwrap();
    for host in ["box-a", "box-b"] {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                host,
                r#"<template shadowrootmode="open"><shared-leaf></shared-leaf></template>"#,
                None,
                true,
            ))
            .unwrap();
    }
    let entry = document(concat!(
        r#"<boundary name="first"><box-a></box-a></boundary>"#,
        r#"<boundary name="second"><box-b></box-b></boundary>"#,
    ));
    parser.parse("index.html", &entry).unwrap();
    let mut doc = WebUIProtocol::new(parser.into_fragment_records());
    doc.set_css_strategy(CssStrategy::Style);
    doc.components.insert(
        "shared-leaf".to_string(),
        ComponentData {
            css: LEAF_CSS.to_string(),
            uses_shadow_dom: false,
            ..Default::default()
        },
    );
    for host in ["box-a", "box-b"] {
        doc.components.insert(
            host.to_string(),
            ComponentData {
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    doc.populate_style_closures(&["index.html"]);
    doc.build_id = "sha256:test-style-closure".to_string();
    let protocol = Protocol::new(doc);
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut writer = FlushStringWriter::default();
    handler
        .render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

    let records: Vec<serde_json::Value> = writer
        .output
        .split(" data-webui-boundary>")
        .skip(1)
        .map(|tail| {
            let (json, _) = tail.split_once("</script>").unwrap();
            serde_json::from_str(json).unwrap()
        })
        .collect();
    assert_eq!(records.len(), 3, "expected 2 checkpoints + terminal");
    assert!(records[0][3].get("styleInventory").is_some());
    assert!(
        records[1][3]["componentStyles"]["closures"]
            .get("box-b")
            .is_some(),
        "second checkpoint must still carry box-b's style closure"
    );
    assert!(
        records[1][3]["componentStyles"]["resources"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty),
        "shared-leaf resource was already sent in first checkpoint"
    );
    assert!(
        records[1][3].get("styleInventory").is_none(),
        "second checkpoint with no new style resources must omit styleInventory: {}",
        records[1][3]
    );
}

#[test]
fn empty_initial_full_state_record_does_not_become_state_ref_base() {
    let mut doc = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="first"><card-a></card-a></boundary>"#,
            r#"<boundary name="second"><card-b></card-b></boundary>"#,
        )),
        &[
            ("card-a", "<section>{{a}}</section>"),
            ("card-b", "<aside>{{b}}</aside>"),
        ],
    );
    doc.initial_state_strategy = InitialStateStrategy::Full as i32;
    let protocol = Protocol::new(doc);
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut writer = FlushStringWriter::default();
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let s0 = response.start(&test_json!({})).unwrap();
    response
        .resume_current(s0.boundary.unwrap().instance_id, BoundaryMode::Final)
        .unwrap();
    let s1 = response.advance().unwrap();
    response
        .resume(
            s1.boundary.unwrap().instance_id,
            &test_json!({ "b": "hello" }),
            BoundaryMode::Final,
        )
        .unwrap();
    response.advance().unwrap();

    let records: Vec<serde_json::Value> = writer
        .output
        .split(" data-webui-boundary>")
        .skip(1)
        .map(|tail| {
            let (json, _) = tail.split_once("</script>").unwrap();
            serde_json::from_str(json).unwrap()
        })
        .collect();
    assert_eq!(records[0][3]["state"], test_json!({}));
    assert!(
        records[1][3].get("stateRef").is_none(),
        "empty initial record must not become a stateRef base: {}",
        records[1][3]
    );
    assert_eq!(records[1][3]["state"], test_json!({ "b": "hello" }));
}

#[test]
fn template_attribute_pieces_stay_inside_their_semantic_checkpoint() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="ready"><a title="before/{{value}}/after">ready</a></boundary>"#,
            "<footer>tail</footer>",
        )),
        &[],
    );
    let value = "é<&\"'/";
    let state = test_json!({ "value": value });
    let handler = WebUIHandler::new();
    let mut writer = FlushStringWriter::default();
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let first = response.start(&state).unwrap();
    let boundary = first.boundary.unwrap();
    response
        .resume_current(boundary.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(response.advance().unwrap().done);
    drop(response);

    let expected = format!(
        r#"<a title="{}">ready</a>"#,
        webui_handler::encode_safe(&format!("before/{value}/after"))
    );
    assert_eq!(writer.flushes, 3);
    assert!(writer
        .flush_positions
        .windows(2)
        .all(|pair| pair[0] < pair[1]));
    let prefix = writer.flush_positions[0];
    let checkpoint = writer.flush_positions[1];
    assert!(!writer.output[..prefix].contains("<a title="));
    assert!(writer.output[prefix..checkpoint].contains(&expected));
    assert!(writer.output[..checkpoint].ends_with("<webui-hydrate></webui-hydrate>"));
    assert!(writer.output[checkpoint..].starts_with("<footer>tail</footer>"));
    assert!(writer.ended);
}

#[test]
fn streaming_reuses_json_and_attribute_storage_from_large_to_small() {
    let mut data = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="first"><a title="prefix/{{value}}/suffix">first</a></boundary>"#,
            r#"<boundary name="second"><a title="prefix/{{value}}/suffix">second</a></boundary>"#,
            "<footer>tail</footer>",
        )),
        &[],
    );
    data.initial_state_strategy = InitialStateStrategy::Full as i32;
    let protocol = Arc::new(Protocol::new(data));
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let large = "é<&\"'/</script>".repeat(1024);
    let small = "small-é<&\"'/";
    let mut writer = FlushStringWriter::default();
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let first = response
        .start(test_json!({ "value": "initial" }))
        .unwrap()
        .boundary
        .unwrap();
    response
        .resume(
            first.instance_id,
            &test_json!({ "value": large }),
            BoundaryMode::Final,
        )
        .unwrap();
    let second = response.advance().unwrap().boundary.unwrap();
    response
        .resume(
            second.instance_id,
            &test_json!({ "value": small }),
            BoundaryMode::Final,
        )
        .unwrap();
    assert!(response.advance().unwrap().done);
    drop(response);

    for (value, label) in [(&*large, "first"), (small, "second")] {
        let attribute = webui_handler::encode_safe(&format!("prefix/{value}/suffix")).into_owned();
        assert!(writer
            .output
            .contains(&format!(r#"<a title="{attribute}">{label}</a>"#)));
        let literal = serde_json::to_string(value).unwrap();
        let found = writer
            .output
            .split(r#"<script type="application/json" data-webui-boundary>"#)
            .skip(1)
            .any(|script| {
                let (json, _) = script.split_once("</script>").unwrap();
                let record: serde_json::Value = serde_json::from_str(json).unwrap();
                record.to_string().contains(&literal)
            });
        assert!(found, "checkpoint state lost the {label} value");
    }
    assert_eq!(writer.flushes, 4);
    assert!(writer
        .flush_positions
        .windows(2)
        .all(|pair| pair[0] < pair[1]));
    assert!(writer.ended);
}

#[test]
fn borrowed_api_flushes_each_returned_semantic_step() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="ready"><p>ok</p></boundary>"#,
            "<footer>tail</footer>",
        )),
        &[],
    );
    let handler = WebUIHandler::new();
    let mut writer = FlushStringWriter::default();
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let first = response.start(&test_json!({})).unwrap();
    let boundary = first.boundary.unwrap();
    assert!(response
        .resume_current(boundary.instance_id, BoundaryMode::Final)
        .unwrap()
        .boundary
        .is_none());
    assert!(response.advance().unwrap().done);
    drop(response);

    // Prefix, checkpoint, terminal: three flushes, each releasing new bytes,
    // and the checkpoint flush lands exactly where the occurrence's record
    // ends — before any tail byte.
    assert_eq!(writer.flushes, 3);
    assert!(writer.flush_positions.windows(2).all(|p| p[0] < p[1]));
    let checkpoint = writer.flush_positions[1];
    assert!(writer.output[..checkpoint].ends_with("<webui-hydrate></webui-hydrate>"));
    assert!(!writer.output[..checkpoint].contains("<footer>tail</footer>"));
    assert!(writer.output[checkpoint..].starts_with("<footer>tail</footer>"));
    assert!(writer.ended);
}

#[test]
fn borrowed_api_moves_owned_state_without_losing_the_async_pause() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="first"><p>{{value}}</p></boundary>"#,
            r#"<boundary name="second"><p>{{value}}</p></boundary>"#,
        )),
        &[],
    );
    let handler = WebUIHandler::new();
    let mut writer = FlushStringWriter::default();
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

    let first = response
        .start(test_json!({ "value": "initial" }))
        .unwrap()
        .boundary
        .unwrap();
    let committed = response
        .resume(
            first.instance_id,
            test_json!({ "value": "resolved" }),
            BoundaryMode::Final,
        )
        .unwrap();
    assert!(committed.boundary.is_none() && !committed.done);

    let second = response.advance().unwrap().boundary.unwrap();
    let committed = response
        .resume_current(second.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(committed.boundary.is_none() && !committed.done);
    assert!(response.advance().unwrap().done);
    drop(response);

    assert!(writer.output.contains("<p>resolved</p>"));
    assert_eq!(writer.flushes, 4);
}

#[test]
fn borrowed_and_owned_sessions_produce_identical_step_segments() {
    let entry = document(concat!(
        r#"<boundary name="first"><p>1</p></boundary>"#,
        "<hr>",
        r#"<boundary name="second"><p>2</p></boundary>"#,
        "<footer>tail</footer>",
    ));
    let protocol = parsed_protocol(&entry, &[]);
    let handler = WebUIHandler::new();

    let mut owned = new_session(Arc::clone(&protocol), "/");
    let mut segments: Vec<String> = Vec::new();
    let mut step = owned.start(&test_json!({})).unwrap();
    segments.push(String::from_utf8(step.bytes.clone()).unwrap());
    while !step.done {
        step = match step.boundary.as_ref() {
            Some(boundary) => owned
                .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
                .unwrap(),
            None => owned.advance().unwrap(),
        };
        segments.push(String::from_utf8(step.bytes.clone()).unwrap());
    }

    let mut writer = FlushStringWriter::default();
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let mut status = response.start(&test_json!({})).unwrap();
    while !status.done {
        status = match status.boundary.as_ref() {
            Some(boundary) => response
                .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
                .unwrap(),
            None => response.advance().unwrap(),
        };
    }
    drop(response);

    assert_eq!(
        segments.concat(),
        writer.output,
        "owned steps must reassemble into the borrowed byte stream"
    );
    // Every non-empty owned step is one flushed segment, so the borrowed
    // writer's flush positions are exactly the owned step offsets.
    let mut offsets = Vec::new();
    let mut position = 0usize;
    for segment in &segments {
        position += segment.len();
        if !segment.is_empty() {
            offsets.push(position);
        }
    }
    assert_eq!(offsets, writer.flush_positions);
}

#[test]
fn borrowed_disconnect_poisons_the_response() {
    let protocol = parsed_protocol(
        &document(r#"<boundary name="ready"><p>ok</p></boundary>"#),
        &[],
    );
    let handler = WebUIHandler::new();
    let mut writer = DisconnectWriter;
    let mut response = handler
        .stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    assert!(matches!(
        response.start(&test_json!({})),
        Err(HandlerError::ClientDisconnected)
    ));
    assert!(response
        .start(&test_json!({}))
        .unwrap_err()
        .to_string()
        .contains("poisoned"));
}

#[test]
fn buffered_style_strategy_references_inline_style_sources() {
    const LIVE_CSS: &str = ":host{display:block}.probe{color:rgb(31,41,59)}";
    const HIDDEN_CSS: &str = ":host{display:block}.probe{color:rgb(70,80,90)}";
    const ESCAPED_CSS: &str = ".x::after{content:\"</STYLE>\"}";

    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    let components = [
        ("live-card", "<span class=\"probe\">ok</span>", LIVE_CSS),
        (
            "hidden-card",
            "<span class=\"probe\">hidden</span>",
            HIDDEN_CSS,
        ),
        ("escaped-card", "<span class=\"x\">esc</span>", ESCAPED_CSS),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry = document(concat!(
        "<live-card></live-card><live-card></live-card>",
        "<escaped-card></escaped-card>",
        "<if condition=\"showHidden\"><hidden-card></hidden-card></if>",
    ));
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.initial_state_strategy = InitialStateStrategy::Full as i32;
    protocol.build_id = "buffered-inline-style-test".into();

    let protocol = Protocol::new(protocol);
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut writer = StringWriter::default();
    handler
        .render(
            &protocol,
            &test_json!({ "showHidden": false }),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let html = writer.output;

    // Buffered SSR uses the existing data-webui-resource/data-webui-strategy attributes
    // without emitting data-ws-style.
    let live_style = r#"<style data-webui-resource="live-card" data-webui-strategy="style">"#;
    assert_eq!(html.matches(live_style).count(), 2, "{html}");
    assert!(
        !html.contains("data-ws-style"),
        "buffered SSR should not emit data-ws-style: {html}"
    );

    let (_, data_tail) = html
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .unwrap();
    let (data_json, _) = data_tail.split_once("</script>").unwrap();
    let data: serde_json::Value = serde_json::from_str(data_json).unwrap();
    let resources = &data["componentStyles"]["resources"];
    assert_eq!(
        resources["live-card"],
        test_json!({ "kind": "style", "css": null }),
        "buffered SSR should not duplicate rendered Shadow DOM CSS in #webui-data"
    );
    assert_eq!(resources["hidden-card"]["css"], HIDDEN_CSS);
    assert_eq!(resources["escaped-card"]["css"], ESCAPED_CSS);
}

#[test]
fn buffered_light_dom_style_strategy_references_inline_style_sources() {
    const LIGHT_CSS: &str = ".light-probe{color:rgb(10,20,30)}";
    const HIDDEN_CSS: &str = ".hidden-probe{color:rgb(70,80,90)}";

    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        dom_strategy: webui_parser::DomStrategy::Light,
        ..Default::default()
    });
    let components = [
        (
            "light-card",
            "<span class=\"light-probe\">light</span>",
            LIGHT_CSS,
        ),
        (
            "hidden-light",
            "<span class=\"hidden-probe\">hidden</span>",
            HIDDEN_CSS,
        ),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry = document(concat!(
        "<light-card></light-card><light-card></light-card>",
        "<if condition=\"showHidden\"><hidden-light></hidden-light></if>",
    ));
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: false,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.initial_state_strategy = InitialStateStrategy::Full as i32;
    protocol.build_id = "buffered-light-inline-style-test".into();

    let protocol = Protocol::new(protocol);
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut writer = StringWriter::default();
    handler
        .render(
            &protocol,
            &test_json!({ "showHidden": false }),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let html = writer.output;

    assert!(
        html.contains(r#"<style data-webui-resource="light-card" data-webui-strategy="style">"#),
        "expected Light DOM head style in buffered HTML: {html}"
    );
    assert!(
        !html.contains("data-ws-style"),
        "buffered Light DOM SSR should not emit data-ws-style: {html}"
    );
    let (_, data_tail) = html
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .unwrap();
    let (data_json, _) = data_tail.split_once("</script>").unwrap();
    let data: serde_json::Value = serde_json::from_str(data_json).unwrap();
    let resources = &data["componentStyles"]["resources"];
    assert_eq!(
        resources["light-card"],
        test_json!({ "kind": "style", "css": null }),
        "buffered Light DOM SSR should not duplicate rendered CSS in #webui-data"
    );
    assert!(
        html.contains(r#"<style data-webui-resource="hidden-light" data-webui-strategy="style">"#),
        "expected reachable Light DOM head style in buffered HTML: {html}"
    );
    assert_eq!(
        resources["hidden-light"],
        test_json!({ "kind": "style", "css": null }),
        "Light DOM styles emitted in <head> should not be duplicated in #webui-data"
    );
}

#[test]
fn streaming_style_strategy_references_inline_style_sources_for_parent_spans() {
    const PAGE_CSS: &str = ":host{display:block;color:rgb(10,20,30)}";
    const CARD_CSS: &str = ":host{display:block}.probe{color:rgb(31,41,59)}";
    const HIDDEN_CSS: &str = ":host{display:block}.probe{color:rgb(70,80,90)}";

    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    let components = [
        (
            "audit-page",
            concat!(
                r#"<boundary name="first"><audit-card></audit-card></boundary>"#,
                r#"<boundary name="second"><if condition="showHidden"><audit-hidden></audit-hidden></if></boundary>"#,
            ),
            PAGE_CSS,
        ),
        ("audit-card", "<span class=\"probe\">ok</span>", CARD_CSS),
        (
            "audit-hidden",
            "<span class=\"probe\">hidden</span>",
            HIDDEN_CSS,
        ),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry = document("<audit-page></audit-page>");
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.build_id = "streaming-span-inline-style-test".into();

    let mut session = new_session(Arc::new(Protocol::new(protocol)), "/");
    let state = test_json!({ "showHidden": false });
    let mut streamed = String::new();
    let mut step = session.start(&state).unwrap();
    streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    while !step.done {
        let b = step.boundary.unwrap();
        let resumed = session
            .resume(b.instance_id, &test_json!({}), BoundaryMode::Final)
            .unwrap();
        streamed.push_str(&String::from_utf8(resumed.bytes).unwrap());
        if resumed.done {
            break;
        }
        step = session.advance().unwrap();
        streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    }

    assert!(
        streamed.contains(
            r#"<style data-webui-resource="audit-page" data-webui-strategy="style" data-ws-style>"#
        ),
        "expected parent span style to carry data-ws-style: {streamed}"
    );
    assert!(
        streamed.contains(
            r#"<style data-webui-resource="audit-card" data-webui-strategy="style" data-ws-style>"#
        ),
        "expected boundary child style to carry data-ws-style: {streamed}"
    );

    // Extract boundary 0 and span 0 checkpoints.
    let checkpoints: Vec<serde_json::Value> = streamed
        .split(" data-webui-boundary>")
        .skip(1)
        .map(|part| {
            let (json, _) = part.split_once("</script>").unwrap();
            serde_json::from_str(json).unwrap()
        })
        .collect();
    let boundary_0 = &checkpoints[0][3]["componentStyles"]["resources"];
    assert_eq!(
        boundary_0["audit-card"],
        test_json!({ "kind": "style", "css": null })
    );
    let span_0 = &checkpoints[2][3]["componentStyles"]["resources"];
    assert_eq!(
        span_0["audit-page"],
        test_json!({ "kind": "style", "css": null }),
        "streaming span checkpoint should not duplicate parent span CSS"
    );
    assert_eq!(span_0["audit-hidden"]["css"], HIDDEN_CSS);
}

#[test]
fn buffered_style_strategy_dedups_slotted_and_routed_shadow_dom() {
    const SHELL_CSS: &str = ":host{display:block}.shell{padding:4px}";
    const SLOTTED_CSS: &str = ":host{display:block}.slot-item{color:rgb(11,22,33)}";
    const ROUTE_CSS: &str = ":host{display:block}.route-item{color:rgb(44,55,66)}";

    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    let components = [
        (
            "outer-shell",
            "<div class=\"shell\"><slot></slot></div>",
            SHELL_CSS,
        ),
        (
            "slotted-card",
            "<span class=\"slot-item\">slot</span>",
            SLOTTED_CSS,
        ),
        (
            "home-view",
            "<span class=\"route-item\">home</span>",
            ROUTE_CSS,
        ),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry = document(concat!(
        "<outer-shell><slotted-card></slotted-card></outer-shell>",
        r#"<route path="/" component="home-view" exact />"#,
    ));
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.initial_state_strategy = InitialStateStrategy::Full as i32;
    protocol.build_id = "buffered-slotted-routed-test".into();

    let protocol = Protocol::new(protocol);
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut writer = StringWriter::default();
    handler
        .render(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let html = writer.output;
    assert!(!html.contains("data-ws-style"), "{html}");

    let (_, data_tail) = html
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .unwrap();
    let (data_json, _) = data_tail.split_once("</script>").unwrap();
    let data: serde_json::Value = serde_json::from_str(data_json).unwrap();
    let resources = &data["componentStyles"]["resources"];
    assert_eq!(
        resources["outer-shell"],
        test_json!({ "kind": "style", "css": null })
    );
    assert_eq!(
        resources["slotted-card"],
        test_json!({ "kind": "style", "css": null })
    );
    assert_eq!(
        resources["home-view"],
        test_json!({ "kind": "style", "css": null })
    );
}

#[test]
fn style_strategy_preserves_crlf_and_nul_css_without_inline_source() {
    const CRLF_CSS: &str = ".crlf{\r\ncolor:red\r\n}";
    const NUL_CSS: &str = ".nul{content:\"\0\"}";

    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    let components = [
        ("crlf-card", "<span class=\"crlf\">crlf</span>", CRLF_CSS),
        ("nul-card", "<span class=\"nul\">nul</span>", NUL_CSS),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry =
        document(r#"<boundary name="b"><crlf-card></crlf-card><nul-card></nul-card></boundary>"#);
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.initial_state_strategy = InitialStateStrategy::Full as i32;
    protocol.build_id = "crlf-nul-style-test".into();
    let protocol = Arc::new(Protocol::new(protocol));

    // Buffered SSR keeps verbatim CSS in #webui-data.
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut writer = StringWriter::default();
    handler
        .render(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let buffered_html = writer.output;
    assert!(!buffered_html.contains("data-ws-style"), "{buffered_html}");
    let (_, data_tail) = buffered_html
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .unwrap();
    let (data_json, _) = data_tail.split_once("</script>").unwrap();
    let data: serde_json::Value = serde_json::from_str(data_json).unwrap();
    assert_eq!(
        data["componentStyles"]["resources"]["crlf-card"]["css"],
        CRLF_CSS
    );
    assert_eq!(
        data["componentStyles"]["resources"]["nul-card"]["css"],
        NUL_CSS
    );

    // Streaming SSR emits no orphaned data-ws-style and preserves verbatim CSS.
    let mut session = new_session(protocol, "/");
    let mut streamed = String::new();
    let mut step = session.start(&test_json!({})).unwrap();
    streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    while !step.done {
        let b = step.boundary.unwrap();
        let resumed = session
            .resume(b.instance_id, &test_json!({}), BoundaryMode::Final)
            .unwrap();
        streamed.push_str(&String::from_utf8(resumed.bytes).unwrap());
        if resumed.done {
            break;
        }
        step = session.advance().unwrap();
        streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    }
    assert!(
        !streamed.contains("data-ws-style"),
        "ineligible CRLF/NUL styles must not emit orphaned data-ws-style: {streamed}"
    );
    let (_, cp_tail) = streamed.split_once(" data-webui-boundary>").unwrap();
    let (cp_json, _) = cp_tail.split_once("</script>").unwrap();
    let cp: serde_json::Value = serde_json::from_str(cp_json).unwrap();
    assert_eq!(
        cp[3]["componentStyles"]["resources"]["crlf-card"]["css"],
        CRLF_CSS
    );
    assert_eq!(
        cp[3]["componentStyles"]["resources"]["nul-card"]["css"],
        NUL_CSS
    );
}

#[test]
fn buffered_fragment_without_body_end_emits_no_data_ws_style() {
    const CARD_CSS: &str = ":host{display:block}.frag{color:rgb(1,2,3)}";
    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new(
            "frag-card",
            "<span class=\"frag\">ok</span>",
            Some(CARD_CSS),
            true,
        ))
        .unwrap();
    parser
        .parse("frag.html", "<frag-card></frag-card>")
        .unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    protocol.components.insert(
        "frag-card".into(),
        ComponentData {
            css: CARD_CSS.into(),
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    protocol.populate_style_closures(&["frag.html"]);
    let protocol = Protocol::new(protocol);
    let handler = WebUIHandler::new();
    let mut writer = StringWriter::default();
    handler
        .render(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("frag.html", "/"),
            &mut writer,
        )
        .unwrap();
    assert!(
        !writer.output.contains("data-ws-style"),
        "{}",
        writer.output
    );
    assert!(
        writer
            .output
            .contains(r#"<style data-webui-resource="frag-card" data-webui-strategy="style">"#),
        "{}",
        writer.output
    );
}

#[test]
fn buffered_opaque_routes_and_noscript_slotted_children_retain_full_css() {
    const ROUTE_CSS: &str = ":host{display:block}.route-probe{color:rgb(11,22,33)}";
    const HOST_CSS: &str = ":host{display:block}.host-probe{color:rgb(44,55,66)}";
    const SLOTTED_CSS: &str = ":host{display:block}.slotted-probe{color:rgb(77,88,99)}";

    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    let components = [
        (
            "route-card",
            "<span class=\"route-probe\">route</span>",
            ROUTE_CSS,
        ),
        (
            "slot-host",
            "<div class=\"host-probe\"><slot></slot></div>",
            HOST_CSS,
        ),
        (
            "slotted-card",
            "<span class=\"slotted-probe\">slot</span>",
            SLOTTED_CSS,
        ),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry = document(concat!(
        r#"<template id="inert"><route path="/" component="route-card"></route></template>"#,
        "<noscript><slot-host><slotted-card></slotted-card></slot-host></noscript>",
    ));
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.initial_state_strategy = InitialStateStrategy::Full as i32;
    protocol.build_id = "buffered-opaque-route-noscript-test".into();
    let protocol = Protocol::new(protocol);
    let handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut writer = StringWriter::default();
    handler
        .render(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

    let html = &writer.output;
    let (_, after) = html
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .expect("bootstrap JSON");
    let (json, _) = after.split_once("</script>").unwrap();
    let payload: serde_json::Value = serde_json::from_str(json).unwrap();
    let resources = &payload["componentStyles"]["resources"];
    assert_eq!(
        resources["route-card"]["css"],
        serde_json::json!(ROUTE_CSS),
        "route inside <template> must retain full CSS in bootstrap"
    );
    assert_eq!(
        resources["slot-host"]["css"],
        serde_json::json!(HOST_CSS),
        "host inside <noscript> must retain full CSS in bootstrap"
    );
    assert_eq!(
        resources["slotted-card"]["css"],
        serde_json::json!(SLOTTED_CSS),
        "slotted child inside <noscript> must retain full CSS in bootstrap"
    );
}

#[test]
fn streaming_open_span_and_nested_boundary_emit_single_inline_style_source() {
    const PAGE_CSS: &str = ":host{display:block}";
    const SHARED_CSS: &str = ":host{display:block}.shared{color:rgb(12,34,56)}";

    let mut parser = HtmlParser::with_options(ParserOptions {
        css_strategy: webui_parser::CssStrategy::Style,
        ..Default::default()
    });
    let components = [
        (
            "span-page",
            concat!(
                "<shared-card></shared-card>",
                r#"<boundary name="inner"><shared-card></shared-card></boundary>"#,
            ),
            PAGE_CSS,
        ),
        (
            "shared-card",
            "<span class=\"shared\">ok</span>",
            SHARED_CSS,
        ),
    ];
    for (tag, template, css) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, Some(css), true))
            .unwrap();
    }
    let entry = document("<span-page></span-page>");
    parser.parse("index.html", &entry).unwrap();
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.set_css_strategy(CssStrategy::Style);
    for (tag, _, css) in components {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: css.to_string(),
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    protocol.build_id = "streaming-cross-span-style-dedup".into();

    let mut session = new_session(Arc::new(Protocol::new(protocol)), "/");
    let mut streamed = String::new();
    let mut step = session.start(&test_json!({})).unwrap();
    streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    while !step.done {
        let b = step.boundary.unwrap();
        let resumed = session
            .resume(b.instance_id, &test_json!({}), BoundaryMode::Final)
            .unwrap();
        streamed.push_str(&String::from_utf8(resumed.bytes).unwrap());
        if resumed.done {
            break;
        }
        step = session.advance().unwrap();
        streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    }

    let marker =
        r#"<style data-webui-resource="shared-card" data-webui-strategy="style" data-ws-style>"#;
    assert_eq!(
        streamed.matches(marker).count(),
        1,
        "shared-card rendered in an open span and nested boundary must emit data-ws-style only once: {streamed}"
    );
}

#[test]
fn streaming_missing_host_binding_forwards_as_shadowed_absent_across_boundary() {
    let protocol = parsed_protocol(
        &document(
            r#"<outer-link href="{{missingUrl}}" download="{{missingDownload}}"></outer-link>"#,
        ),
        &[
            (
                "outer-link",
                concat!(
                    "<section>",
                    r#"<boundary name="inside">"#,
                    r#"<inner-link href="{{href}}" download="{{download}}"></inner-link>"#,
                    "</boundary>",
                    r#"<p><a href="{{href}}">{{href}}</a></p>"#,
                    "</section>",
                ),
            ),
            (
                "inner-link",
                concat!(
                    r#"<a href="{{href}}" download="{{download}}">{{href}}</a>"#,
                    r#"<if condition="href">YES</if>"#,
                    r#"<if condition="!href">NO</if>"#,
                    r#"<if condition="href == ''">EQ_EMPTY</if>"#,
                ),
            ),
        ],
    );

    let run_streaming = |start_state: &serde_json::Value, resume_state: &serde_json::Value| {
        let mut session = new_session(Arc::clone(&protocol), "/");
        let mut html = String::new();
        let mut step = session.start(start_state).unwrap();
        html.push_str(&String::from_utf8(step.bytes).unwrap());
        while !step.done {
            let boundary = step.boundary.unwrap();
            let committed = session
                .resume(boundary.instance_id, resume_state, BoundaryMode::Final)
                .unwrap();
            html.push_str(&String::from_utf8(committed.bytes).unwrap());
            if committed.done {
                break;
            }
            step = session.advance().unwrap();
            html.push_str(&String::from_utf8(step.bytes).unwrap());
        }
        html
    };

    // Missing parent bindings must stay shadowed-absent across boundary suspension
    // even when both start and resumed global state provide colliding `href`/`download`.
    let html_missing = run_streaming(
        &test_json!({
            "href": "https://global.example",
            "download": "global.txt"
        }),
        &test_json!({
            "href": "https://resumed.example",
            "download": "resumed.txt"
        }),
    );
    assert!(
        !html_missing.contains("href="),
        "missing host binding must omit href across boundary: {html_missing}"
    );
    assert!(
        !html_missing.contains("download="),
        "missing host binding must omit download across boundary: {html_missing}"
    );
    assert!(
        html_missing.contains(concat!(
            r#"<outer-link data-ws data-ws-span="0"><template shadowrootmode="open"><section>"#,
            r#"<!--wb:0--><inner-link data-ws data-ws-enclosing="0"><template shadowrootmode="open">"#,
            "<a></a>NO",
            "</template></inner-link><!--/wb:0-->",
        )),
        "missing host binding must shadow outer/resumed global state across boundary: {html_missing}"
    );
    assert!(
        !html_missing.contains("YES") && !html_missing.contains("EQ_EMPTY"),
        "child inside boundary must see missing (not empty string or truthy): {html_missing}"
    );
    assert!(
        html_missing.contains("<p><a></a></p>"),
        "post-boundary outer template must also retain shadowed-absent: {html_missing}"
    );

    // Explicit `""` still forwards and renders empty attributes + EQ_EMPTY.
    let html_empty = run_streaming(
        &test_json!({"missingUrl": "", "missingDownload": ""}),
        &test_json!({}),
    );
    assert!(
        html_empty.contains(r#"<outer-link href="" download="" "#),
        "explicit empty string must remain on host: {html_empty}"
    );
    assert!(
        html_empty.contains(r#"<a href="" download=""></a>NOEQ_EMPTY"#),
        "explicit empty string must forward to inner link: {html_empty}"
    );

    // Explicit `0` and `false` remain rendered; explicit `null` omits attributes and prints "null".
    let html_falsy = run_streaming(
        &test_json!({"missingUrl": 0, "missingDownload": false}),
        &test_json!({}),
    );
    assert!(
        html_falsy.contains(r#"<a href="0" download="false">0</a>NO"#),
        "explicit 0 and false must forward unchanged: {html_falsy}"
    );

    let html_null = run_streaming(
        &test_json!({"missingUrl": null, "missingDownload": null}),
        &test_json!({}),
    );
    assert!(
        !html_null.contains("href=") && !html_null.contains("download="),
        "explicit null must omit attributes: {html_null}"
    );
    assert!(
        html_null.contains("<a>null</a>NO"),
        "explicit null must preserve text formatting: {html_null}"
    );
}

#[test]
fn streaming_boundary_free_missing_host_binding_parity() {
    let protocol = parsed_protocol(
        &document(concat!(
            r#"<boundary name="slot">"#,
            r#"<mai-link href="{{missingUrl}}" download="{{missingDownload}}"></mai-link>"#,
            "</boundary>",
        )),
        &[(
            "mai-link",
            r#"<a href="{{href}}" download="{{download}}">{{href}}</a><if condition="!href">ACTION</if>"#,
        )],
    );

    let mut session = new_session(Arc::clone(&protocol), "/");
    let mut streamed = String::new();
    let mut step = session
        .start(&test_json!({"href": "https://global.example"}))
        .unwrap();
    streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    while !step.done {
        let boundary = step.boundary.unwrap();
        let committed = session
            .resume(
                boundary.instance_id,
                &test_json!({"href": "https://global.example"}),
                BoundaryMode::Final,
            )
            .unwrap();
        streamed.push_str(&String::from_utf8(committed.bytes).unwrap());
        if committed.done {
            break;
        }
        step = session.advance().unwrap();
        streamed.push_str(&String::from_utf8(step.bytes).unwrap());
    }
    assert!(
        !streamed.contains("href=") && !streamed.contains("download="),
        "boundary-free component in streaming mode must omit unresolved attrs: {streamed}"
    );
    assert!(
        streamed.contains("<a></a>ACTION"),
        "boundary-free component in streaming mode must render empty text and falsy condition: {streamed}"
    );
}

#[cfg(feature = "streaming-tape")]
#[test]
fn streaming_boundary_and_span_with_narrow_event_reads_dedup_shared_state() {
    use webui_parser::plugin::{webui::WebUIParserPlugin, ParserPluginArtifacts};

    let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
    let components = [
        (
            "todo-app",
            concat!(
                "<header><h1>{{title}}</h1></header>",
                r#"<boundary name="list"><todo-list></todo-list></boundary>"#,
                r#"<footer><button @click="{clearCompleted(meta.actionId)}">Clear</button></footer>"#,
            ),
        ),
        (
            "todo-list",
            r#"<ul><for each="todo in todos"><li @click="{toggle(todo.id)}">{{todo.title}}</li></for></ul>"#,
        ),
    ];
    for (tag, template) in components {
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(tag, template, None, true))
            .unwrap();
    }
    parser
        .parse("index.html", &document("<todo-app></todo-app>"))
        .unwrap();
    let ParserPluginArtifacts::ComponentTemplates(templates) =
        parser.take_plugin_artifacts().unwrap()
    else {
        panic!("expected WebUI component templates");
    };
    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    for artifact in templates {
        let hydration_keys = match artifact.tag_name.as_str() {
            "todo-app" => vec!["todos".to_string(), "title".to_string()],
            "todo-list" => vec!["todos".to_string()],
            _ => Vec::new(),
        };
        if let Some(reads) = artifact.hydration_reads {
            protocol
                .hydration_reads
                .insert(artifact.tag_name.clone(), reads);
        }
        protocol.components.insert(
            artifact.tag_name,
            ComponentData {
                uses_shadow_dom: artifact.uses_shadow_dom,
                is_template_host: artifact.template_json.contains(r#""th":1"#),
                has_client_template: !artifact.template_json.is_empty(),
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys,
                ..Default::default()
            },
        );
    }
    protocol.populate_style_closures(&["index.html"]);
    let protocol = Arc::new(Protocol::new(protocol));

    let todos: Vec<serde_json::Value> = (0..100)
        .map(|i| {
            test_json!({
                "id": i,
                "title": format!("Task #{i}: {}", "x".repeat(780)),
                "completed": i % 3 == 0
            })
        })
        .collect();
    let state = test_json!({
        "todos": todos,
        "title": "Todo Benchmark",
        "meta": { "actionId": "clear-all", "unused": "y".repeat(4096) }
    });

    let run = |use_tape: bool| {
        let handler = Arc::new(WebUIHandler::with_plugin(|| {
            Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
        }));
        let mut session = StreamingSession::new(
            handler,
            Arc::clone(&protocol),
            SessionOptions::new("index.html", "/"),
        )
        .unwrap();
        let mut out = String::new();
        let start = if use_tape {
            let tape =
                Arc::new(webui_handler::OwnedJsonTape::from_string(state.to_string()).unwrap());
            session.start_tape(tape).unwrap()
        } else {
            session.start(&state).unwrap()
        };
        out.push_str(&String::from_utf8(start.bytes).unwrap());
        let b = start.boundary.unwrap();
        let committed = session
            .resume_current(b.instance_id, BoundaryMode::Final)
            .unwrap();
        out.push_str(&String::from_utf8(committed.bytes).unwrap());
        let tail = session.advance().unwrap();
        assert!(tail.done);
        out.push_str(&String::from_utf8(tail.bytes).unwrap());
        out
    };

    let html_value = run(false);
    let html_tape = run(true);
    assert_eq!(
        html_value, html_tape,
        "Value and OwnedJsonTape must emit identical bytes"
    );

    let records: Vec<serde_json::Value> = html_value
        .split(" data-webui-boundary>")
        .skip(1)
        .map(|part| {
            let (json, _) = part.split_once("</script>").unwrap();
            serde_json::from_str(json).unwrap()
        })
        .collect();
    assert_eq!(records.len(), 3, "boundary + span + terminal");
    assert_eq!(
        html_value.matches("Task #0: ").count(),
        2,
        "1 SSR DOM copy + 1 JSON state copy (never duplicated in span)"
    );
    assert_eq!(records[1][3]["stateRef"], 0);
    assert!(records[1][3].get("state").is_none());
    assert_eq!(
        records[1][3]["stateDelta"],
        test_json!({
            "meta": { "actionId": "clear-all" },
            "title": "Todo Benchmark"
        })
    );
}

#[test]
fn streaming_overlapping_sibling_boundaries_dedup_large_shared_keys_and_respect_cost_gate() {
    let mut protocol = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="above"><header-list></header-list></boundary>"#,
            r#"<boundary name="below"><footer-list></footer-list></boundary>"#,
        )),
        &[
            ("header-list", "<div>{{header}}</div>"),
            ("footer-list", "<div>{{footer}}</div>"),
        ],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "header-list".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["header".to_string(), "todos".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    protocol.components.insert(
        "footer-list".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["footer".to_string(), "todos".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    let protocol = Arc::new(Protocol::new(protocol));

    // Case 1: large shared key (todos ~80 KB) + tiny extra key (header ~16 B) -> reuses stateRef.
    let large_shared = test_json!({
        "header": "Top Header",
        "footer": "Bottom Footer",
        "todos": "t".repeat(80 * 1024),
    });
    let mut session = new_session(Arc::clone(&protocol), "/");
    let b0 = session.start(&large_shared).unwrap().boundary.unwrap();
    let c0 = session
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    let b1 = session.advance().unwrap().boundary.unwrap();
    let c1 = session
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(session.advance().unwrap().done);
    let html_shared = String::from_utf8([c0.bytes, c1.bytes].concat()).unwrap();
    assert_eq!(
        html_shared.matches(&"t".repeat(1024)).count(),
        80,
        "80 KB shared key must be serialized only once across overlapping sibling boundaries"
    );
    assert!(html_shared.contains(r#""stateRef":0,"stateDelta":{"footer":"Bottom Footer"}"#));

    // Case 2: huge unused extra key (header ~80 KB) + tiny shared key (todos ~10 B) -> does NOT retain 80 KB unused key.
    let large_extra = test_json!({
        "header": "h".repeat(80 * 1024),
        "footer": "Bottom Footer",
        "todos": "tiny",
    });
    let mut session2 = new_session(Arc::clone(&protocol), "/");
    let b0 = session2.start(&large_extra).unwrap().boundary.unwrap();
    let _c0 = session2
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    let b1 = session2.advance().unwrap().boundary.unwrap();
    let c1 = session2
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(session2.advance().unwrap().done);
    let second_html = String::from_utf8(c1.bytes).unwrap();
    assert!(
        !second_html.contains("stateRef"),
        "cost gate must emit fresh state rather than pinning an 80 KB unused key: {second_html}"
    );
    assert!(second_html.contains(r#""state":{"footer":"Bottom Footer","todos":"tiny"}"#));

    // Case 3: Value-backed extra key whose large payload appears AFTER index 4 in an array
    // must not be underpriced by prefix sampling — must fall back to fresh state.
    let mut tail_heavy = vec![
        test_json!(1),
        test_json!(2),
        test_json!(3),
        test_json!(4),
        test_json!("h".repeat(16 * 1024)),
    ];
    tail_heavy.push(test_json!(6));
    let tail_heavy_state = test_json!({
        "header": tail_heavy,
        "footer": "Bottom Footer",
        "todos": "t".repeat(1024),
    });
    let mut session3 = new_session(Arc::clone(&protocol), "/");
    let b0 = session3.start(&tail_heavy_state).unwrap().boundary.unwrap();
    let _c0 = session3
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    let b1 = session3.advance().unwrap().boundary.unwrap();
    let c1 = session3
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(session3.advance().unwrap().done);
    let third_html = String::from_utf8(c1.bytes).unwrap();
    assert!(
        !third_html.contains("stateRef"),
        "tail-heavy array in extra key must not be underpriced on Value path: {third_html}"
    );

    // Case 4: Value-backed extra key exceeding the traversal visit cap conservatively
    // falls back to fresh state rather than assuming incomplete retained cost is small.
    let wide_extra: Vec<serde_json::Value> = (0..1_500).map(|i| test_json!(i)).collect();
    let wide_extra_state = test_json!({
        "header": wide_extra,
        "footer": "Bottom Footer",
        "todos": "t".repeat(20 * 1024),
    });
    let mut session4 = new_session(protocol, "/");
    let b0 = session4.start(&wide_extra_state).unwrap().boundary.unwrap();
    let _c0 = session4
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    let b1 = session4.advance().unwrap().boundary.unwrap();
    let c1 = session4
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(session4.advance().unwrap().done);
    let fourth_html = String::from_utf8(c1.bytes).unwrap();
    assert!(
        !fourth_html.contains("stateRef"),
        "incomplete extra-key traversal on Value path must conservatively fall back to fresh state: {fourth_html}"
    );
}

#[test]
fn streaming_partial_resume_emits_only_changed_key_delta_and_reuses_unchanged_state() {
    for strategy in [InitialStateStrategy::Full, InitialStateStrategy::Components] {
        let mut protocol = parsed_protocol_data(
            &document(concat!(
                r#"<boundary name="first"><list-view></list-view></boundary>"#,
                r#"<boundary name="second"><list-view></list-view></boundary>"#,
            )),
            &[("list-view", "<span>{{phase}}</span>")],
        );
        protocol.initial_state_strategy = strategy as i32;
        protocol.components.insert(
            "list-view".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["phase".to_string(), "todos".to_string()],
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
        let protocol = Arc::new(Protocol::new(protocol));
        let initial = test_json!({
            "phase": "above",
            "todos": "payload-".repeat(10_000),
        });
        let patch = test_json!({ "phase": "below" });

        let run_value = || {
            let mut session = new_session(Arc::clone(&protocol), "/");
            let b0 = session.start(&initial).unwrap().boundary.unwrap();
            let c0 = session
                .resume_current(b0.instance_id, BoundaryMode::Final)
                .unwrap();
            let b1 = session.advance().unwrap().boundary.unwrap();
            let c1 = session
                .resume(b1.instance_id, &patch, BoundaryMode::Final)
                .unwrap();
            assert!(session.advance().unwrap().done);
            String::from_utf8([c0.bytes, c1.bytes].concat()).unwrap()
        };

        let html_val = run_value();
        #[cfg(feature = "streaming-tape")]
        {
            let mut session = new_session(Arc::clone(&protocol), "/");
            let tape0 =
                Arc::new(webui_handler::OwnedJsonTape::from_string(initial.to_string()).unwrap());
            let b0 = session.start_tape(tape0).unwrap().boundary.unwrap();
            let c0 = session
                .resume_current(b0.instance_id, BoundaryMode::Final)
                .unwrap();
            let b1 = session.advance().unwrap().boundary.unwrap();
            let tape1 =
                Arc::new(webui_handler::OwnedJsonTape::from_string(patch.to_string()).unwrap());
            let c1 = session
                .resume_tape(b1.instance_id, tape1, BoundaryMode::Final)
                .unwrap();
            assert!(session.advance().unwrap().done);
            let html_tape = String::from_utf8([c0.bytes, c1.bytes].concat()).unwrap();
            assert_eq!(html_val, html_tape);
        }
        assert_eq!(
            html_val.matches("payload-").count(),
            10_000,
            "unchanged 80 KB todos key must be serialized only once across partial resume"
        );
        assert!(
            html_val.contains(r#""stateRef":0,"stateDelta":{"phase":"below"}"#),
            "second boundary must emit stateRef with only the changed key delta: {html_val}"
        );
    }
}

#[test]
fn streaming_full_to_projected_reuses_state_ref_when_shared_dominates() {
    let mut protocol = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="first"><full-card></full-card></boundary>"#,
            r#"<boundary name="second"><narrow-card></narrow-card></boundary>"#,
        )),
        &[
            ("full-card", "<div>full</div>"),
            ("narrow-card", "<div>narrow</div>"),
        ],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "full-card".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::All as i32,
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    protocol.components.insert(
        "narrow-card".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["todos".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    let protocol = Arc::new(Protocol::new(protocol));
    let state = test_json!({
        "todos": "z".repeat(4096),
        "title": "App"
    });
    let mut session = new_session(protocol, "/");
    let b0 = session.start(&state).unwrap().boundary.unwrap();
    let c0 = session
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .unwrap();
    let b1 = session.advance().unwrap().boundary.unwrap();
    let c1 = session
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(session.advance().unwrap().done);
    let html = String::from_utf8([c0.bytes, c1.bytes].concat()).unwrap();
    assert_eq!(html.matches(&"z".repeat(1024)).count(), 4);
    assert!(html.contains(r#""stateRef":0}"#));
}

#[test]
fn multi_route_entry_exceeding_union_key_cap_streams_matched_route() {
    // 70 routes * 60 distinct top-level keys = 4,200 keys across the entry's
    // static route union (> MAX_FROZEN_STATE_KEYS = 4,096), while each
    // individual matched route uses only 60 keys.
    const ROUTE_COUNT: usize = 70;
    const KEYS_PER_ROUTE: usize = 60;

    let mut routes_html = String::new();
    let mut component_sources: Vec<(String, String)> = Vec::with_capacity(ROUTE_COUNT);
    for route_idx in 0..ROUTE_COUNT {
        routes_html.push_str(&format!(
            r#"<route path="/route-{route_idx}" component="route-page-{route_idx}"></route>"#
        ));
        let mut body = String::from(r#"<boundary name="ready"><section>"#);
        for key_idx in 0..KEYS_PER_ROUTE {
            body.push_str(&format!("<span>{{{{r{route_idx}_k{key_idx}}}}}</span>"));
        }
        body.push_str("</section></boundary>");
        component_sources.push((format!("route-page-{route_idx}"), body));
    }
    let component_refs: Vec<(&str, &str)> = component_sources
        .iter()
        .map(|(tag, html)| (tag.as_str(), html.as_str()))
        .collect();
    let mut protocol = parsed_protocol_data(&document(&routes_html), &component_refs);
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    for route_idx in 0..ROUTE_COUNT {
        protocol.components.insert(
            format!("route-page-{route_idx}"),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec![format!("r{route_idx}_k0")],
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }

    let protocol = Arc::new(Protocol::new(protocol));
    let mut session = new_session(protocol, "/route-7");
    let state = test_json!({
        "r7_k0": "matched-value",
        "r0_k0": "unmatched-value"
    });
    let start = session.start(&state).unwrap();
    let boundary = start
        .boundary
        .expect("matched route boundary should suspend");
    let committed = session
        .resume(boundary.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    let end = session.advance().unwrap();
    assert!(end.done);
    let html = String::from_utf8([committed.bytes, end.bytes].concat()).unwrap();
    assert!(html.contains("<span>matched-value</span>"));
    assert!(html.contains(r#""state":{"r7_k0":"matched-value"}"#));
    assert!(!html.contains("unmatched-value"));
}

#[test]
fn single_matched_route_between_1024_and_4096_keys_streams_cleanly() {
    // A dense matched route with >1,024 and <=4,096 distinct top-level keys
    // (such as many client-local `@observable` hydration keys) now succeeds.
    const DENSE_KEYS: usize = 2_048;

    let mut protocol = parsed_protocol_data(
        &document(r#"<route path="/dense" component="dense-page"></route>"#),
        &[(
            "dense-page",
            r#"<boundary name="ready"><p>{{dense_k0}}</p><p>{{dense_k2047}}</p></boundary>"#,
        )],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "dense-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: (0..DENSE_KEYS).map(|i| format!("dense_k{i}")).collect(),
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    let protocol = Arc::new(Protocol::new(protocol));
    let mut session = new_session(protocol, "/dense");
    let start = session
        .start(&test_json!({
            "dense_k0": "shell-val",
            "unprojected": "drop-me"
        }))
        .unwrap();
    let boundary = start.boundary.expect("dense route boundary should suspend");
    let committed = session
        .resume(
            boundary.instance_id,
            &test_json!({ "dense_k2047": "resumed-val" }),
            BoundaryMode::Final,
        )
        .unwrap();
    let end = session.advance().unwrap();
    assert!(end.done);
    let html = String::from_utf8([committed.bytes, end.bytes].concat()).unwrap();
    assert!(html.contains("<p>shell-val</p><p>resumed-val</p>"));
    assert!(!html.contains("drop-me"));
}

#[test]
fn single_matched_route_exceeding_key_cap_still_fails_with_limit_error() {
    const OVER_CAP_KEYS: usize = 4_100;
    let mut body = String::from(r#"<boundary name="ready"><section>"#);
    for key_idx in 0..OVER_CAP_KEYS {
        body.push_str(&format!("<span>{{{{wide_k{key_idx}}}}}</span>"));
    }
    body.push_str("</section></boundary>");

    let mut protocol = parsed_protocol_data(
        &document(concat!(
            r#"<route path="/wide" component="wide-page"></route>"#,
            r#"<route path="/small" component="small-page"></route>"#,
        )),
        &[
            ("wide-page", &body),
            (
                "small-page",
                r#"<boundary name="small"><p>{{smallKey}}</p></boundary>"#,
            ),
        ],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    for tag in ["wide-page", "small-page"] {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    let protocol = Arc::new(Protocol::new(protocol));

    // Matched `/small` succeeds despite sibling `/wide` exceeding the cap.
    let mut small_session = new_session(Arc::clone(&protocol), "/small");
    let b = small_session
        .start(&test_json!({ "smallKey": "ok" }))
        .unwrap()
        .boundary
        .unwrap();
    let c = small_session
        .resume_current(b.instance_id, BoundaryMode::Final)
        .unwrap();
    assert!(small_session.advance().unwrap().done);
    assert!(String::from_utf8(c.bytes).unwrap().contains("<p>ok</p>"));

    // Matched `/wide` still enforces MAX_FROZEN_STATE_KEYS.
    let err = StreamingSession::new(
        Arc::new(WebUIHandler::new()),
        protocol,
        SessionOptions::new("index.html", "/wide"),
    )
    .err()
    .expect("a single route over 4,096 keys must still fail");
    assert!(
        err.to_string().contains("exceeds 4096 top-level keys"),
        "unexpected error: {err}"
    );
}

#[cfg(feature = "fast-plugins")]
#[test]
fn state_reading_route_plugin_preserves_unmatched_sibling_scalars_on_matched_host() {
    let mut protocol = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="gate"><p>shell</p></boundary>"#,
            r#"<route path="/alpha" component="alpha-page"></route>"#,
            r#"<route path="/beta" component="beta-page"></route>"#,
        )),
        &[
            (
                "alpha-page",
                r#"<boundary name="a"><p>{{alphaKey}}</p></boundary>"#,
            ),
            (
                "beta-page",
                r#"<boundary name="b"><p>{{theme}}</p></boundary>"#,
            ),
        ],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "alpha-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["alphaKey".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    protocol.components.insert(
        "beta-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["theme".to_string()],
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    let protocol = Arc::new(Protocol::new(protocol));
    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::fast_v2::FastV2HydrationPlugin::new())
    }));
    let mut session = StreamingSession::new(
        handler,
        protocol,
        SessionOptions::new("index.html", "/alpha"),
    )
    .unwrap();
    let start = session
        .start(&test_json!({ "alphaKey": "v1", "theme": "dark" }))
        .unwrap();
    let gate = start.boundary.unwrap();
    let c0 = session
        .resume_current(gate.instance_id, BoundaryMode::Final)
        .unwrap();
    let adv0 = session.advance().unwrap();
    let a = adv0.boundary.unwrap();
    let c1 = session
        .resume_current(a.instance_id, BoundaryMode::Final)
        .unwrap();
    let end = session.advance().unwrap();
    assert!(end.done);
    let html = String::from_utf8([start.bytes, c0.bytes, adv0.bytes, c1.bytes, end.bytes].concat())
        .unwrap();
    assert!(
        html.contains(r#"theme="dark""#),
        "state-reading route plugin must still receive scalar `theme` on matched host: {html}"
    );
    assert!(html.contains(r#"alpha-key="v1""#));
}

#[test]
fn outlet_absolute_root_child_preserves_parent_base_in_both_cache_warm_orders() {
    let build_protocol = |boundary_in_leaf: bool| {
        let leaf_body = if boundary_in_leaf {
            r#"<boundary name="leaf-b"><p>{{leafKey}}</p></boundary>"#
        } else {
            "<p>{{leafKey}}</p>"
        };
        let other_body = if boundary_in_leaf {
            r#"<boundary name="other-b"><p>{{otherKey}}</p></boundary>"#
        } else {
            "<p>{{otherKey}}</p>"
        };
        let route_tree = concat!(
            r#"<route path="/p" component="parent-shell">"#,
            r#"<route path="/" component="root-shell">"#,
            r#"<route path="leaf" component="leaf-page"></route>"#,
            r#"<route path="other" component="other-page"></route>"#,
            r#"</route></route>"#,
        );
        let entry = if boundary_in_leaf {
            document(route_tree)
        } else {
            document(&format!(
                r#"<boundary name="shell">{route_tree}</boundary>"#
            ))
        };
        let parent_tpl = if boundary_in_leaf {
            r#"<boundary name="parent-b"><p>p</p></boundary><section><outlet></outlet></section>"#
        } else {
            "<section><outlet></outlet></section>"
        };
        let root_tpl = if boundary_in_leaf {
            r#"<boundary name="root-b"><p>r</p></boundary><main><outlet></outlet></main>"#
        } else {
            "<main><outlet></outlet></main>"
        };
        let mut protocol = parsed_protocol_data(
            &entry,
            &[
                ("parent-shell", parent_tpl),
                ("root-shell", root_tpl),
                ("leaf-page", leaf_body),
                ("other-page", other_body),
            ],
        );
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        for (tag, keys) in [
            ("parent-shell", vec![]),
            ("root-shell", vec![]),
            ("leaf-page", vec!["leafKey".to_string()]),
            ("other-page", vec!["otherKey".to_string()]),
        ] {
            protocol.components.insert(
                tag.to_string(),
                ComponentData {
                    hydration_mode: if keys.is_empty() {
                        StateProjectionMode::None as i32
                    } else {
                        StateProjectionMode::Keys as i32
                    },
                    hydration_keys: keys,
                    uses_shadow_dom: true,
                    ..Default::default()
                },
            );
        }
        Arc::new(Protocol::new(protocol))
    };

    let run_path = |protocol: &Arc<Protocol>, path: &str| {
        let mut session = new_session(Arc::clone(protocol), path);
        let state = test_json!({ "leafKey": "LEAF_VAL", "otherKey": "OTHER_VAL" });
        let mut out = Vec::new();
        let mut step = session.start(&state).unwrap();
        out.extend_from_slice(&step.bytes);
        while !step.done {
            let b = step.boundary.unwrap();
            let resumed = session
                .resume_current(b.instance_id, BoundaryMode::Final)
                .unwrap();
            out.extend_from_slice(&resumed.bytes);
            step = session.advance().unwrap();
            out.extend_from_slice(&step.bytes);
        }
        String::from_utf8(out).unwrap()
    };

    for boundary_in_leaf in [false, true] {
        // Warm `/p/leaf` first, then `/p/other`.
        let p_ab = build_protocol(boundary_in_leaf);
        let html_leaf = run_path(&p_ab, "/p/leaf");
        let html_other = run_path(&p_ab, "/p/other");
        assert!(
            html_leaf.contains("<p>LEAF_VAL</p>"),
            "leaf missing on /p/leaf (boundary_in_leaf={boundary_in_leaf}): {html_leaf}"
        );
        assert!(
            html_leaf.contains(r#""component":"leaf-page""#),
            "checkpoint route chain missing leaf-page on /p/leaf (boundary_in_leaf={boundary_in_leaf}): {html_leaf}"
        );
        assert!(
            html_other.contains("<p>OTHER_VAL</p>"),
            "other missing on /p/other after warming /p/leaf (boundary_in_leaf={boundary_in_leaf}): {html_other}"
        );
        assert!(
            html_other.contains(r#""component":"other-page""#),
            "checkpoint route chain missing other-page on /p/other (boundary_in_leaf={boundary_in_leaf}): {html_other}"
        );

        // Warm `/p/other` first, then `/p/leaf`.
        let p_ba = build_protocol(boundary_in_leaf);
        let html_other_rev = run_path(&p_ba, "/p/other");
        let html_leaf_rev = run_path(&p_ba, "/p/leaf");
        assert!(
            html_other_rev.contains("<p>OTHER_VAL</p>"),
            "other missing on /p/other (boundary_in_leaf={boundary_in_leaf}): {html_other_rev}"
        );
        assert!(
            html_other_rev.contains(r#""component":"other-page""#),
            "checkpoint route chain missing other-page on /p/other rev (boundary_in_leaf={boundary_in_leaf}): {html_other_rev}"
        );
        assert!(
            html_leaf_rev.contains("<p>LEAF_VAL</p>"),
            "leaf missing on /p/leaf after warming /p/other (boundary_in_leaf={boundary_in_leaf}): {html_leaf_rev}"
        );
        assert!(
            html_leaf_rev.contains(r#""component":"leaf-page""#),
            "checkpoint route chain missing leaf-page on /p/leaf rev (boundary_in_leaf={boundary_in_leaf}): {html_leaf_rev}"
        );
    }
}

#[test]
fn streaming_resume_retains_virtual_sticky_condition_global_key() {
    let mut protocol = parsed_protocol_data(
        &document(concat!(
            r#"<boundary name="list"><for each="row in rows">"#,
            r#"<div class="row">{{row.label}}</div>"#,
            r#"</for></boundary>"#,
        )),
        &[],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    let for_frag = protocol
        .fragments
        .get_mut("index.html")
        .unwrap()
        .fragments
        .iter_mut()
        .find_map(|f| match f.fragment.as_mut() {
            Some(webui_protocol::web_ui_fragment::Fragment::ForLoop(fl)) => Some(fl),
            _ => None,
        })
        .unwrap();
    for_frag.virtual_config = Some(Box::new(webui_protocol::VirtualRepeatConfig {
        mode: webui_protocol::VirtualMode::Measured as i32,
        row_size: 40.0,
        anchor: webui_protocol::VirtualAnchor::End as i32,
        container_kind: webui_protocol::VirtualContainerKind::VirtualContainerList as i32,
        sticky_condition: Some(webui_protocol::ConditionExpr::compound(
            webui_protocol::ConditionExpr::identifier("pinHeaders"),
            webui_protocol::LogicalOperator::And,
            webui_protocol::ConditionExpr::identifier("row.isHeader"),
        )),
        ..Default::default()
    }));
    let protocol = Arc::new(Protocol::new(protocol));
    let mut session = new_session(protocol, "/");
    let rows: Vec<serde_json::Value> = (0..100)
        .map(|i| {
            test_json!({
                "label": if i == 50 { "Header A".to_string() } else { format!("Item {i}") },
                "isHeader": i == 50
            })
        })
        .collect();
    let state = test_json!({
        "pinHeaders": true,
        "rows": rows
    });
    let start = session.start(&state).unwrap();
    let b = start.boundary.unwrap();
    // Resume with empty patch: `pinHeaders` (only referenced by `sticky_condition`)
    // must survive in frozen state so end-anchored virtual SSR renders the sticky header.
    let committed = session
        .resume(b.instance_id, &test_json!({}), BoundaryMode::Final)
        .unwrap();
    let end = session.advance().unwrap();
    assert!(end.done);
    let html = String::from_utf8([committed.bytes, end.bytes].concat()).unwrap();
    assert!(
        html.contains("Header A"),
        "sticky header driven by global `pinHeaders` must survive frozen state across resume: {html}"
    );
}

#[test]
fn prepare_partial_preserves_outlet_base_for_active_lazy_region_under_absolute_root() {
    let entry = document(concat!(
        r#"<route path="/p" component="parent-shell">"#,
        r#"<route path="/" component="root-shell">"#,
        r#"<route path="leaf" component="leaf-page"></route>"#,
        r#"</route></route>"#,
    ));
    let mut protocol = parsed_protocol_data(
        &entry,
        &[
            ("parent-shell", "<section><outlet></outlet></section>"),
            ("root-shell", "<main><outlet></outlet></main>"),
            (
                "leaf-page",
                r#"<if condition="showLazy" lazy><lazy-card></lazy-card></if>"#,
            ),
            ("lazy-card", "<p>{{lazySecret}}</p>"),
        ],
    );
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    for (tag, keys) in [
        ("parent-shell", vec![]),
        ("root-shell", vec![]),
        ("leaf-page", vec!["showLazy".to_string()]),
        ("lazy-card", vec!["lazySecret".to_string()]),
    ] {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                has_client_template: true,
                hydration_mode: if keys.is_empty() {
                    StateProjectionMode::None as i32
                } else {
                    StateProjectionMode::Keys as i32
                },
                hydration_keys: keys,
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
    }
    let protocol = Protocol::new(protocol);
    let json = protocol
        .render_partial(
            test_json!({ "showLazy": true, "lazySecret": "visible-secret" }),
            "index.html",
            "/p/leaf",
            "",
        )
        .unwrap();
    assert!(
        json.contains(r#""component":"leaf-page""#),
        "partial chain must include leaf-page: {json}"
    );
    assert!(
        json.contains(r#""lazy-card""#),
        "active lazy region under /p -> / -> leaf must include lazy-card template: {json}"
    );
    assert!(
        json.contains("visible-secret"),
        "active lazy region under /p -> / -> leaf must project lazySecret state: {json}"
    );
}

#[test]
fn fixed_entry_plan_and_name_table_are_absent() {
    let route_handler = include_str!("../src/route_handler.rs");
    let streaming_module = include_str!("../src/streaming/mod.rs");
    assert!(!route_handler.contains("streaming_boundaries"));
    assert!(!route_handler.contains("StreamingEntryPlan"));
    assert!(!streaming_module.contains("StreamingEntryPlan"));
}

#[derive(Default)]
struct StringWriter {
    output: String,
}

impl ResponseWriter for StringWriter {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.output.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct FlushStringWriter {
    output: String,
    flushes: usize,
    flush_positions: Vec<usize>,
    ended: bool,
}

impl ResponseWriter for FlushStringWriter {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.output.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> webui_handler::Result<()> {
        self.ended = true;
        Ok(())
    }
}

impl FlushWriter for FlushStringWriter {
    fn flush(&mut self) -> webui_handler::Result<()> {
        self.flushes += 1;
        self.flush_positions.push(self.output.len());
        Ok(())
    }
}

struct DisconnectWriter;

impl ResponseWriter for DisconnectWriter {
    fn write(&mut self, _content: &str) -> webui_handler::Result<()> {
        Ok(())
    }

    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

impl FlushWriter for DisconnectWriter {
    fn flush(&mut self) -> webui_handler::Result<()> {
        Err(HandlerError::ClientDisconnected)
    }
}
