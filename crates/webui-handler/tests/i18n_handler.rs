// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

//! Focused integration tests for Rust interpreted handler i18n SSR, streaming,
//! sharded rendering, attribute templates, component prop forwarding, and
//! `format_message`.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{json, Value};
use webui_handler::aot_runtime::PreparedLocalePack;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    BoundaryMode, FlushWriter, HandlerError, JsonTapeBuf, OwnedJsonTape, PatchedStateObject,
    Protocol, RenderOptions, ResponseWriter, SessionOptions, StateRef, StreamingSession,
    WebUIHandler,
};
use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue, MAX_COUNT};
use webui_protocol::web_ui_fragment::Fragment;
use webui_protocol::{
    ComponentData, FragmentList, InitialStateStrategy, StateProjectionMode, WebUIFragment,
    WebUIProtocol, WebUiFragmentAttribute, WebUiFragmentBoundary,
};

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

impl FlushWriter for StringWriter {
    fn flush(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

fn msg_frag(key: &str, slot: u32, args: Vec<MessageArg>) -> WebUIFragment {
    WebUIFragment {
        fragment: Some(Fragment::Message(Box::new(MessageUse {
            key: key.to_string(),
            args,
            slot,
        }))),
    }
}

fn path_arg(name: &str, path: &str) -> MessageArg {
    MessageArg {
        name: name.to_string(),
        value: MessageValue::Path(path.to_string()),
    }
}

fn text_arg(name: &str, text: &str) -> MessageArg {
    MessageArg {
        name: name.to_string(),
        value: MessageValue::Text(text.to_string()),
    }
}

fn render_html(
    handler: &WebUIHandler,
    protocol: &Protocol,
    state: &Value,
) -> webui_handler::Result<String> {
    let mut writer = StringWriter(String::new());
    handler.render(
        protocol,
        state,
        &RenderOptions::new("index.html", "/"),
        &mut writer,
    )?;
    Ok(writer.0)
}

fn format_message(
    pack: &PreparedLocalePack,
    slot: u32,
    args: &[Option<StateRef<'_>>],
) -> webui_handler::Result<String> {
    let mut text = String::new();
    pack.append_raw(slot, args, &mut text)?;
    Ok(text)
}

#[test]
fn aot_reexport_and_cldr_plurals_work() {
    let server = json!({
        "id": "build-ru",
        "locale": "ru",
        "messages": [
            {
                "n": 0,
                "=0": "Нет файлов",
                "one": ["", 0, " файл"],
                "few": ["", 0, " файла"],
                "many": ["", 0, " файлов"],
                "other": ["", 0, " файла (other)"]
            },
            ["Constant folded: ", 0, " / ", 2, ""]
        ]
    });
    let pack = PreparedLocalePack::from_slots("build-ru", &server.to_string(), &[1, 5]).unwrap();
    let mut writer = StringWriter(String::new());
    for (count, expected) in [
        (0, "Нет файлов"),
        (1, "1 файл"),
        (2, "2 файла"),
        (5, "5 файлов"),
    ] {
        writer.0.clear();
        pack.write_escaped(0, &[Some(StateRef::uint(count))], &mut writer)
            .unwrap();
        assert_eq!(writer.0, expected);
    }
    // Constant slot 1 is passed as None and never read; slots 0 and 2 are read.
    assert_eq!(
        format_message(
            &pack,
            1,
            &[Some(StateRef::bool(true)), None, Some(StateRef::float(3.5))],
        )
        .unwrap(),
        "Constant folded: true / 3.5"
    );
}

#[test]
fn format_message_rejects_malformed_plurals_and_unknown_locale() {
    // Invalid branches and unsupported cardinal languages are rejected
    // before any count is known, even if one exact case would have worked.
    for json in [
        r#"{"id":"b1","locale":"en","messages":[{"n":0,"one":"1"}]}"#,
        r#"{"id":"b1","locale":"en","messages":[{"n":0,"other":{"n":0,"other":"nested"}}]}"#,
        r#"{"id":"b1","locale":"zz-ZZ","messages":[{"n":0,"=0":"Zero","other":"Other"}]}"#,
    ] {
        assert!(matches!(
            PreparedLocalePack::from_slots("b1", json, &[1]),
            Err(HandlerError::InvalidState(_))
        ));
    }
    let valid_pack = PreparedLocalePack::from_slots(
        "b1",
        r#"{"id":"b1","locale":"en","messages":[{"n":0,"one":"1","other":"many"}]}"#,
        &[1],
    )
    .unwrap();
    for bad in [
        None,
        Some(StateRef::null()),
        Some(StateRef::str("1")),
        Some(StateRef::str("0")),
        Some(StateRef::int(-1)),
        Some(StateRef::float(2.25)),
        Some(StateRef::uint(MAX_COUNT + 1)),
    ] {
        assert!(matches!(
            format_message(&valid_pack, 0, &[bad]),
            Err(HandlerError::TypeError(_))
        ));
    }
}

#[test]
fn ssr_renders_text_loops_attrs_forwarded_props_and_escapes_once() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                WebUIFragment::signal("}}}webui:head_end", true),
                WebUIFragment::raw("</head><body><h1>"),
                msg_frag("title", 0, vec![]),
                WebUIFragment::raw("</h1><ul>"),
                WebUIFragment::for_loop("item", "items", "row-tpl"),
                WebUIFragment::raw("</ul><badge-card"),
                WebUIFragment {
                    fragment: Some(Fragment::Attribute(Box::new(WebUiFragmentAttribute {
                        name: "label".to_string(),
                        template: "badge-label-tpl".to_string(),
                        attr_start: true,
                        ..Default::default()
                    }))),
                },
                WebUIFragment::raw(">"),
                WebUIFragment::component("badge-card"),
                WebUIFragment::raw("</badge-card>"),
                WebUIFragment::signal("}}}webui:body_end", true),
                WebUIFragment::raw("</body></html>"),
            ],
            ..Default::default()
        },
    );
    fragments.insert(
        "row-tpl".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<li"),
                WebUIFragment::attribute_template("title", "row-title-tpl"),
                WebUIFragment::raw(">"),
                msg_frag(
                    "row.summary",
                    1,
                    vec![
                        path_arg("count", "item.count"),
                        path_arg("name", "item.name"),
                        text_arg("tag", "fixed"),
                    ],
                ),
                WebUIFragment::raw("</li>"),
            ],
            ..Default::default()
        },
    );
    fragments.insert(
        "row-title-tpl".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("Tip: "),
                msg_frag("row.tip", 2, vec![path_arg("", "item.name")]),
                WebUIFragment::raw(" ("),
                WebUIFragment::signal("code", false),
                WebUIFragment::raw(")"),
            ],
            ..Default::default()
        },
    );
    fragments.insert(
        "badge-label-tpl".to_string(),
        FragmentList {
            fragments: vec![msg_frag("badge", 3, vec![path_arg("", "user.name")])],
            ..Default::default()
        },
    );
    fragments.insert(
        "badge-card".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<span>"),
                WebUIFragment::signal("label", false),
                WebUIFragment::raw("</span><em>"),
                msg_frag("card.echo", 2, vec![path_arg("", "label")]),
                WebUIFragment::raw("</em>"),
            ],
            ..Default::default()
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.build_id = "sha256:test-build-id".to_string();
    ir.initial_state_strategy = InitialStateStrategy::Full.into();
    ir.components.insert(
        "badge-card".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys.into(),
            hydration_keys: vec!["$webui".to_string(), "code".to_string()],
            ..Default::default()
        },
    );
    let protocol = Protocol::new(ir);
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));

    let state = json!({
        "code": "X&Y",
        "user": { "name": "<b>Ada</b>" },
        "items": [
            { "name": "a&b", "count": 0 },
            { "name": "<c>", "count": 1 }
        ],
    });
    let server = json!({
        "id": "sha256:test-build-id",
        "locale": "en",
        "messages": [
            "Downloads & <Archive>",
            {
                "n": 0,
                "=0": ["Empty: ", 1, " [fixed]"],
                "one": ["One: ", 1, " (", 0, ")"],
                "other": ["Many: ", 1, " (", 0, ")"]
            },
            ["Remove \"", 0, "\""],
            ["Hello ", 0, "!"]
        ]
    });
    let pack = protocol.prepare_locale_pack(&server.to_string()).unwrap();
    let options = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
    let mut writer = StringWriter(String::new());
    handler
        .render(&protocol, &state, &options, &mut writer)
        .unwrap();
    let html = writer.0;

    // Static message escaped once (raw rendering forbidden).
    assert!(
        html.contains("<h1>Downloads &amp; &lt;Archive&gt;</h1>"),
        "{html}"
    );

    // Loop lexical scope + plural + mixed attribute template escaped once.
    assert!(
        html.contains(
            r#"<li title="Tip: Remove &quot;a&amp;b&quot; (X&amp;Y)">Empty: a&amp;b [fixed]</li>"#
        ),
        "{html}"
    );
    assert!(
        html.contains(
            r#"<li title="Tip: Remove &quot;&lt;c&gt;&quot; (X&amp;Y)">One: &lt;c&gt; (1)</li>"#
        ),
        "{html}"
    );

    // Forwarded component prop escaped once on host attr AND once inside child (no double escaping).
    assert!(
        html.contains(
            r#"<badge-card label="Hello &lt;b&gt;Ada&lt;&#x2F;b&gt;!"><span>Hello &lt;b&gt;Ada&lt;&#x2F;b&gt;!</span><em>Remove &quot;Hello &lt;b&gt;Ada&lt;&#x2F;b&gt;!&quot;</em></badge-card>"#
        ),
        "{html}"
    );

    // The prepared pack must not leak into bootstrap `#webui-data`.
    assert!(!html.contains("$webui"), "bootstrap leaked $webui: {html}");
    assert!(
        !html.contains("\"i18n\""),
        "bootstrap leaked server locale pack: {html}"
    );

    // Serde-free JsonTape rendering produces identical HTML.
    let raw_json = state.to_string();
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf.parse(&raw_json).unwrap();
    let mut tape_writer = StringWriter(String::new());
    handler
        .render(&protocol, &tape, &options, &mut tape_writer)
        .unwrap();
    assert_eq!(tape_writer.0, html);

    // Layer request data over a shared base without ever putting the catalog
    // in either object, including when the patch replaces the host metadata.
    let patch = json!({"user":{"name":"Grace"}, "$webui":{"bodyEnd":"<!--tail-->"}});
    let layers = PatchedStateObject::new(
        tape.root().as_object().unwrap(),
        StateRef::from_json_value(&patch).as_object().unwrap(),
    );
    let mut layered = StringWriter(String::new());
    handler
        .render(&protocol, &layers, &options, &mut layered)
        .unwrap();
    assert!(layered.0.contains("Hello Grace!"));
    assert!(layered.0.contains("<!--tail-->"));
    assert!(layered.0.contains("Empty: a&amp;b [fixed]"));
    assert!(!layered.0.contains("\"messages\""));

    {
        let mut request = state.clone();
        let mut prepared = StringWriter(String::new());
        let partial = protocol
            .render_partial_with_options(request.clone(), &options)
            .unwrap();
        assert!(protocol
            .render_partial(state.clone(), "index.html", "/", "")
            .is_err());
        assert_eq!(
            partial,
            protocol
                .render_partial_json_with_options(&request.to_string(), &options)
                .unwrap()
        );
        assert!(!partial.contains("Archive"));

        prepared.0.clear();
        request["$webui"] = json!({"bodyEnd": "<!--per request-->"});
        handler
            .render(&protocol, &request, &options, &mut prepared)
            .unwrap();
        assert!(prepared.0.contains("<!--per request-->"));
        assert!(prepared.0.contains("Downloads &amp; &lt;Archive&gt;"));
        assert!(!prepared.0.contains("\"$webui\""));

        prepared.0.clear();
        let legacy = json!({"$webui": {"i18n": server}});
        assert!(render_html(&handler, &protocol, &legacy).is_err());
        assert!(handler
            .render(&protocol, &legacy, &options, &mut prepared)
            .is_err());
        assert!(prepared.0.is_empty());
        assert!(protocol
            .prepare_partial_with_options(legacy, &options)
            .is_err());
        assert!(protocol
            .render_partial_json_with_options(r#"{"\u0024webui":{"i18\u006e":null}}"#, &options)
            .is_err());
        let metadata = protocol
            .render_partial_json_with_options(
                r#"{"$webui":{"bodyEnd":"<!--trusted-->"},"nested":{"$webui":{"i18n":true}}}"#,
                &options,
            )
            .unwrap();
        assert!(!metadata.contains("trusted"));
        assert!(metadata.contains(r#""nested":{"$webui":{"i18n":true}}"#));
    }

    // Missing pack fails with typed InvalidState.
    let no_pack = json!({ "code": "X", "user": { "name": "Ada" }, "items": [] });
    assert!(matches!(
        render_html(&handler, &protocol, &no_pack),
        Err(HandlerError::InvalidState(_))
    ));

    // Mismatched build_id fails with typed InvalidState.
    assert!(matches!(
        protocol.prepare_locale_pack(r#"{"id":"wrong","locale":"en","messages":["A"]}"#),
        Err(HandlerError::InvalidState(_))
    ));
}

#[test]
fn prepared_pack_rejects_incompatible_input_before_any_output() {
    fn shareable<T: Send + Sync>() {}
    shareable::<webui_handler::PreparedLocalePack>();
    let mut ir = WebUIProtocol::new(HashMap::from([(
        "index.html".into(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<p>"), msg_frag("greeting", 0, vec![])],
            ..Default::default()
        },
    )]));
    ir.build_id = "new".into();
    let protocol = Arc::new(Protocol::new(ir));
    for invalid in [
        "{",
        r#"{"id":"old","locale":"en","messages":["test"]}"#,
        r#"{"id":"new","locale":"en_US","messages":["test"]}"#,
        r#"{"id":"new","locale":"en","messages":[]}"#,
        r#"{"id":"new","locale":"en","messages":["A","unexpected"]}"#,
        r#"{"id":"new","locale":"en","messages":[["not folded"]]}"#,
        r#"{"id":"new","locale":"en","messages":[["x",0]]}"#,
        r#"{"id":"new","locale":"en","messages":[["x",16,""]]}"#,
        r#"{"id":"new","locale":"en","messages":[["x",0,""]]}"#,
        r#"{"id":"new","locale":"en","messages":[{"n":0,"one":"1"}]}"#,
        r#"{"id":"new","locale":"en","messages":[{"n":0,"other":"ok","=01":"bad"}]}"#,
        r#"{"id":"new","locale":"en","messages":[{"n":0,"other":"ok","one":{}}]}"#,
    ] {
        assert!(
            matches!(
                protocol.prepare_locale_pack(invalid),
                Err(HandlerError::InvalidState(_))
            ),
            "{invalid}"
        );
    }
    let previous = PreparedLocalePack::from_slots(
        "old",
        r#"{"id":"old","locale":"en","messages":["previous"]}"#,
        &[0],
    )
    .unwrap();
    let options = RenderOptions::new("index.html", "/").with_locale_pack(&previous);
    let handler = Arc::new(WebUIHandler::new());
    let mut output = StringWriter(String::new());
    let missing = RenderOptions::new("index.html", "/");
    assert!(handler
        .render(&protocol, &json!({}), &missing, &mut output)
        .is_err());
    assert!(output.0.is_empty());
    assert!(protocol
        .render_partial_json("{}", "index.html", "/", "")
        .is_err());
    assert!(StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&protocol),
        SessionOptions::new("index.html", "/")
    )
    .is_err());
    assert!(handler
        .render(&protocol, &json!({}), &options, &mut output)
        .is_err());
    assert!(output.0.is_empty());
    assert!(protocol
        .render_partial_json_with_options("{}", &options)
        .is_err());
    assert!(StreamingSession::new(
        handler,
        protocol,
        SessionOptions::new("index.html", "/").with_locale_pack(&previous)
    )
    .is_err());
}

#[test]
fn prepared_storage_drops_the_source_and_validates_unselected_branches() {
    let programs: Vec<_> = (0..10_000)
        .map(|i| match i % 10 {
            0 => json!({"n": 0, "one": "one", "other": ["", 0, " items"]}),
            1 => json!(["Hello ", 0, "!"]),
            _ => json!(format!("Show matching item {i}")),
        })
        .collect();
    let mut input = json!({"id":"test", "locale":"en", "messages":programs});
    let raw = input.to_string();
    let tape = OwnedJsonTape::parse_str(&raw).unwrap();
    let masks = vec![1; 10_000];
    let pack = PreparedLocalePack::from_slots("test", &raw, &masks).unwrap();
    assert!(pack.heap_bytes() < tape.heap_bytes() * 3 / 4);
    input["unused"] = json!("x".repeat(1 << 20));
    let large = PreparedLocalePack::from_slots("test", &input.to_string(), &masks).unwrap();
    assert_eq!(large.heap_bytes(), pack.heap_bytes());
    for invalid in [
        json!({"n":0,"one":"1"}),
        json!({"n":0,"other":"ok","=01":"bad"}),
        json!({"n":0,"other":"ok","few":["before",16,""]}),
        json!({"n":0,"other":"ok","one":{"n":0,"other":"nested"}}),
    ] {
        let json = json!({"id":"test","locale":"en","messages":[invalid]}).to_string();
        assert!(PreparedLocalePack::from_slots("test", &json, &[1]).is_err());
    }
}

#[test]
fn prepared_pack_enforces_release_limits_even_on_unused_plural_forms() {
    let prepare = |program: &Value| {
        let raw = json!({"id":"b", "locale":"en", "messages":[program]}).to_string();
        PreparedLocalePack::from_slots("b", &raw, &[1])
    };
    let mut parts = vec![json!("")];
    for _ in 0..1024 {
        parts.extend([json!(0), json!("")]);
    }
    let mut program = json!({"n":0,"one":parts,"other":"many"});
    assert!(prepare(&program).is_ok());
    program["one"]
        .as_array_mut()
        .unwrap()
        .extend([json!(0), json!("")]);
    assert!(prepare(&program).is_err());

    program = json!({"n":0,"other":"many"});
    for count in 0..255 {
        program[format!("={count}")] = json!("exact");
    }
    assert!(prepare(&program).is_ok());
    program["=255"] = json!("too many");
    assert!(prepare(&program).is_err());
}

#[test]
fn nonlocalized_render_and_partial_state_do_not_require_or_leak_pack() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<p>"),
                WebUIFragment::signal("title", false),
                WebUIFragment::raw("</p>"),
            ],
            ..Default::default()
        },
    );
    let mut ir = WebUIProtocol::new(fragments);
    ir.build_id = "sha256:plain".to_string();
    let protocol = Protocol::new(ir);
    let handler = WebUIHandler::new();

    let html = render_html(&handler, &protocol, &json!({ "title": "Plain" })).unwrap();
    assert_eq!(html, "<p>Plain</p>");
    let invalid = json!({"$webui":{"i18n": null}});
    assert!(render_html(&handler, &protocol, &invalid).is_err());
    assert!(protocol
        .render_partial_json(&invalid.to_string(), "index.html", "/", "")
        .is_err());
    assert!(protocol
        .render_partial(invalid, "index.html", "/", "")
        .is_err());
}

#[test]
fn streaming_projects_message_paths_and_pins_the_prepared_locale() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                WebUIFragment::signal("}}}webui:head_start", true),
                WebUIFragment::signal("}}}webui:head_end", true),
                WebUIFragment::raw("</head><body><header>"),
                msg_frag("header", 0, vec![]),
                WebUIFragment::raw("</header>"),
                WebUIFragment {
                    fragment: Some(Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                        declaration_id: 0,
                        name: "body".to_string(),
                        owner_fragment_id: "index.html".to_string(),
                        deferrable: true,
                        ..Default::default()
                    }))),
                },
                WebUIFragment::raw("<p"),
                WebUIFragment::attribute_template("title", "attr-msg-tpl"),
                WebUIFragment::raw(">"),
                msg_frag("greet", 1, vec![path_arg("", "projectedUser.name")]),
                WebUIFragment::raw("</p>"),
                WebUIFragment::boundary_end(0),
                WebUIFragment::signal("}}}webui:body_end", true),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: true,
        },
    );
    fragments.insert(
        "attr-msg-tpl".to_string(),
        FragmentList {
            fragments: vec![msg_frag("tip", 2, vec![path_arg("", "projectedTip")])],
            ..Default::default()
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.build_id = "sha256:stream-i18n".to_string();
    // Components strategy exercises continuation state projection!
    ir.initial_state_strategy = InitialStateStrategy::Components.into();
    let protocol = Arc::new(Protocol::new(ir));
    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));

    let initial_state = json!({
        "projectedUser": { "name": "Initial" },
        "projectedTip": "Hint",
        "unreferenced": "should-not-matter"
    });
    let pack = protocol
        .prepare_locale_pack(
            r#"{
        "id":"sha256:stream-i18n","locale":"en",
        "messages":["Shell Title", ["Welcome ",0,"!"], ["Tip: ",0,""]]
    }"#,
        )
        .unwrap();
    let mut out = StringWriter(String::new());
    {
        let options = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
        let mut borrowed = handler
            .stream_response(&protocol, &options, &mut out)
            .unwrap();
        let id = borrowed
            .start(&initial_state)
            .unwrap()
            .boundary
            .unwrap()
            .instance_id;
        borrowed.resume_current(id, BoundaryMode::Final).unwrap();
        assert!(borrowed.advance().unwrap().done);
    }
    assert!(out
        .0
        .contains(r#"<p title="Tip: Hint">Welcome Initial!</p>"#));
    assert!(!out.0.contains("\"messages\""));

    let mut session = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&protocol),
        SessionOptions::new("index.html", "/").with_locale_pack(&pack),
    )
    .unwrap();
    assert!(session.start(json!({"$webui":{"i18n":null}})).is_err());
    let start = session.start(&initial_state).unwrap();
    let boundary = start.boundary.unwrap();
    let start_html = String::from_utf8(start.bytes).unwrap();
    assert!(
        start_html.contains("<header>Shell Title</header>"),
        "{start_html}"
    );
    assert!(!start_html.contains("$webui"), "{start_html}");

    let hostile_resume = json!({
        "projectedUser": { "name": "Resumed" },
        "$webui": {
            "i18n": {
                "id": "sha256:stream-i18n",
                "locale": "fr",
                "messages": ["Hijacked", ["Bonjour ", 0], ["Astuce: ", 0]]
            }
        }
    });
    assert!(session
        .resume(boundary.instance_id, &hostile_resume, BoundaryMode::Final)
        .is_err());
    let patch = json!({"projectedUser":{"name":"Resumed"}});
    let resumed = session
        .resume(boundary.instance_id, &patch, BoundaryMode::Final)
        .unwrap();
    let resumed_html = String::from_utf8(resumed.bytes).unwrap();
    assert!(
        resumed_html.contains(r#"<p title="Tip: Hint">Welcome Resumed!</p>"#),
        "prepared pack and projected keys must be preserved: {resumed_html}"
    );
    assert!(!resumed_html.contains("Bonjour"), "{resumed_html}");
    assert!(!resumed_html.contains("$webui"), "{resumed_html}");

    let tail = session.advance().unwrap();
    assert!(tail.done);
    let tail_html = String::from_utf8(tail.bytes).unwrap();
    assert!(!tail_html.contains("$webui"), "{tail_html}");

    // The host cache can evict the pack while a tape-backed stream is open.
    drop(session);
    let mut tape_session = StreamingSession::new(
        handler,
        protocol,
        SessionOptions::new("index.html", "/").with_locale_pack(&pack),
    )
    .unwrap();
    drop(pack);
    let init_tape = Arc::new(OwnedJsonTape::from_string(initial_state.to_string()).unwrap());
    let hostile_tape = Arc::new(OwnedJsonTape::from_string(hostile_resume.to_string()).unwrap());
    let t_start = tape_session.start_tape(init_tape).unwrap();
    assert_eq!(String::from_utf8(t_start.bytes).unwrap(), start_html);
    let t_boundary = t_start.boundary.unwrap();
    assert!(tape_session
        .resume_tape(t_boundary.instance_id, hostile_tape, BoundaryMode::Final)
        .is_err());
    let clean_tape = Arc::new(OwnedJsonTape::from_string(patch.to_string()).unwrap());
    let t_resumed = tape_session
        .resume_tape(t_boundary.instance_id, clean_tape, BoundaryMode::Updatable)
        .unwrap();
    let t_html = String::from_utf8(t_resumed.bytes).unwrap();
    assert!(
        t_html.contains(r#"<p title="Tip: Hint">Welcome Resumed!</p>"#),
        "tape streaming must preserve the prepared locale: {t_html}"
    );
    assert!(!t_html.contains("Bonjour"), "{t_html}");
    assert!(tape_session
        .update(t_boundary.instance_id, &hostile_resume)
        .is_err());
    assert!(tape_session.advance().unwrap().done);
}

#[cfg(feature = "shards")]
#[test]
fn sharded_ssr_resolves_shard_messages_against_shell_build_id() {
    use webui_protocol::shards::{
        encode_protocol_shard_deterministic, encode_protocol_shell_deterministic, lower_sharded_ir,
        sha256_prefixed, ProtocolShard, ProtocolShardDescriptor, ProtocolShell, ShardFragmentInfo,
        PROTOCOL_SHARD_SCHEMA_VERSION,
    };

    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<main>"),
                WebUIFragment::route("/mail", "mail-view"),
                WebUIFragment::raw("</main>"),
            ],
            ..Default::default()
        },
    );
    fragments.insert(
        "mail-view".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<section"),
                WebUIFragment::attribute_template("aria-label", "mail-aria-tpl"),
                WebUIFragment::raw(">"),
                msg_frag("mail.count", 0, vec![path_arg("", "unread")]),
                WebUIFragment::raw("</section>"),
            ],
            ..Default::default()
        },
    );
    fragments.insert(
        "mail-aria-tpl".to_string(),
        FragmentList {
            fragments: vec![msg_frag("mail.aria", 1, vec![])],
            ..Default::default()
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.build_id = "sha256:sharded-build".to_string();

    let facts = webui_handler::shards::extract_global_shell_facts(&ir);
    // Assign `index.html` to shell (0) and `mail-view` + `mail-aria-tpl` to shard 1.
    let owner_shard_id: Vec<u32> = facts
        .sorted_ids
        .iter()
        .map(|id| if id == "index.html" { 0 } else { 1 })
        .collect();
    let lowered = lower_sharded_ir(&ir, &facts.sorted_ids, &owner_shard_id, 1).unwrap();
    let (shard1_global_slots, shard1_body) = lowered.shard_bodies.into_iter().next().unwrap();

    let shard_bytes = encode_protocol_shard_deterministic(&ProtocolShard {
        shard_id: 1,
        name: "mail".into(),
        build_id: ir.build_id.clone().into(),
        depends_on: Box::default(),
        global_slots: shard1_global_slots.clone().into(),
        body: shard1_body,
    })
    .unwrap();

    let aria_slot = u32::try_from(
        facts
            .sorted_ids
            .iter()
            .position(|id| id == "mail-aria-tpl")
            .unwrap(),
    )
    .unwrap();
    let mut directory = Vec::with_capacity(facts.sorted_ids.len());
    let mut shell_local = 0u32;
    let mut shard_local = 0u32;
    for (slot, id) in facts.sorted_ids.iter().enumerate() {
        let owner = owner_shard_id[slot];
        let local_slot = if owner == 0 {
            let l = shell_local;
            shell_local += 1;
            l
        } else {
            let l = shard_local;
            shard_local += 1;
            l
        };
        let edge_words = if id == "index.html" {
            let route_idx = lowered.route_idx_by_pos[&(slot, 1)];
            vec![1, webui_protocol::ShardEdgeKind::Route as u32, route_idx]
        } else if id == "mail-view" {
            vec![
                1,
                webui_protocol::ShardEdgeKind::Attribute as u32,
                aria_slot,
            ]
        } else {
            Vec::new()
        };
        let named_set = ir.named_root_ids();
        directory.push(ShardFragmentInfo {
            fragment_id: if named_set.contains(id.as_str()) {
                id.clone()
            } else {
                String::new()
            },
            owner_shard: owner,
            local_slot,
            edge_words,
            flags: facts.slot_flags[slot],
            fragment_count: u32::try_from(ir.fragments[id].fragments.len()).unwrap(),
        });
    }

    let shell_bytes = encode_protocol_shell_deterministic(&ProtocolShell {
        schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
        message_masks: lowered.message_masks,
        catalog: lowered.catalog,
        entry_id: "index.html".to_string(),
        shell_global_slots: lowered.shell_global_slots,
        directory,
        shards: vec![ProtocolShardDescriptor {
            shard_id: 1,
            name: "mail".to_string(),
            href: "shards/mail.wushd".to_string(),
            content_hash: sha256_prefixed(&shard_bytes),
            byte_length: u32::try_from(shard_bytes.len()).unwrap(),
            depends_on: Vec::new(),
            record_count: u32::try_from(shard1_global_slots.len()).unwrap(),
        }],
        boundaries: facts.boundaries,
        has_virtual_repeats: facts.has_virtual_repeats,
        misplaced_streaming_root_openings: facts.misplaced_streaming_root_openings,
    })
    .unwrap();

    let protocol = Arc::new(Protocol::from_shell_bytes(&shell_bytes).unwrap());
    assert!(protocol.is_sharded());

    let handler = WebUIHandler::new();
    let state = json!({"unread": 3});
    // No message resides in this shell. Unloaded route contracts must still
    // reject missing slots and operand references on static labels.
    for bad in [r#"["one"]"#, r#"["one",["",0,""]]"#] {
        let json = format!(r#"{{"id":"sha256:sharded-build","locale":"en","messages":{bad}}}"#);
        assert!(protocol.prepare_locale_pack(&json).is_err());
    }
    let locale = protocol
        .prepare_locale_pack(
            r#"{
            "id":"sha256:sharded-build", "locale":"en",
            "messages":[{"n":0,"one":"1 unread","other":["",0," unread"]},"Mailbox & <Inbox>"]
        }"#,
        )
        .unwrap();
    protocol.load_shard(1, &shard_bytes).unwrap();
    let mut writer = StringWriter(String::new());
    handler
        .render(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/mail").with_locale_pack(&locale),
            &mut writer,
        )
        .unwrap();
    assert_eq!(
        writer.0,
        r#"<main><webui-route path="/mail" component="mail-view" data-ri="0" active><mail-view><section aria-label="Mailbox &amp; &lt;Inbox&gt;">3 unread</section></mail-view></webui-route></main>"#
    );
    {
        let route = protocol
            .prepare_shard_route(
                "index.html",
                "/mail",
                webui_handler::ShardPlanMode::Buffered,
            )
            .unwrap();
        let options = RenderOptions::new("index.html", "/mail").with_locale_pack(&locale);
        let mut prepared = StringWriter(String::new());
        route
            .render_with(&handler, &json!({"unread":3}), &options, &mut prepared)
            .unwrap();
        assert_eq!(prepared.0, writer.0);
        let projected = route
            .render_partial_with_options(json!({"unread":3}), &options)
            .unwrap();
        assert!(route.render_partial(state, "").is_err());
        assert!(!projected.contains("Mailbox"));
        assert_eq!(
            projected,
            route
                .render_partial_json_with_options(r#"{"unread":3}"#, &options)
                .unwrap()
        );
    }
}

#[test]
fn streaming_and_partial_lazy_css_defer_only_the_missing_operand() {
    use webui_protocol::{ConditionExpr, CssStrategy};

    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                WebUIFragment::signal("}}}webui:head_start", true),
                WebUIFragment::signal("}}}webui:head_end", true),
                WebUIFragment::raw("</head><body>"),
                WebUIFragment {
                    fragment: Some(Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                        declaration_id: 0,
                        name: "panel".to_string(),
                        owner_fragment_id: "index.html".to_string(),
                        deferrable: true,
                        ..Default::default()
                    }))),
                },
                WebUIFragment::raw("<x-panel"),
                WebUIFragment {
                    fragment: Some(Fragment::Attribute(Box::new(WebUiFragmentAttribute {
                        name: "label".to_string(),
                        template: "panel-label-tpl".to_string(),
                        attr_start: true,
                        ..Default::default()
                    }))),
                },
                WebUIFragment::signal("}}}webui:streaming_root:x-panel", true),
                WebUIFragment::raw(">"),
                WebUIFragment::component("x-panel"),
                WebUIFragment::raw("</x-panel>"),
                WebUIFragment::boundary_end(0),
                WebUIFragment::signal("}}}webui:body_end", true),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: true,
        },
    );
    fragments.insert(
        "panel-label-tpl".to_string(),
        FragmentList {
            fragments: vec![msg_frag("files", 0, vec![path_arg("", "n")])],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "x-panel".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::lazy_if(ConditionExpr::identifier("open"), "lazy-panel-branch"),
                WebUIFragment::raw("<span>"),
                WebUIFragment::signal("label", false),
                WebUIFragment::raw("</span>"),
            ],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "lazy-panel-branch".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<lazy-child"),
                WebUIFragment::signal("}}}webui:streaming_root:lazy-child", true),
                WebUIFragment::raw(">"),
                WebUIFragment::component("lazy-child"),
                WebUIFragment::raw("</lazy-child>"),
            ],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "lazy-child".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<b>ok</b>")],
            contains_boundary: false,
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.build_id = "sha256:lazy-i18n".to_string();
    ir.css_strategy = CssStrategy::Link.into();
    ir.components.insert(
        "x-panel".to_string(),
        ComponentData {
            css_href: "styles/x-panel.css".to_string(),
            ..Default::default()
        },
    );
    ir.components.insert(
        "lazy-child".to_string(),
        ComponentData {
            css_href: "styles/lazy-child.css".to_string(),
            ..Default::default()
        },
    );
    ir.populate_style_closures(&["index.html", "lazy-panel-branch"]);
    let protocol = Arc::new(Protocol::new(ir));
    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));

    let state = json!({"open":true});
    let pack = protocol
        .prepare_locale_pack(
            r#"{
        "id":"sha256:lazy-i18n", "locale":"en",
        "messages":[{"n":0,"one":"1 file","other":["",0," files"]}]
    }"#,
        )
        .unwrap();

    // 1. Streaming `start()` with pack + `open: true` and NO `n` yet must succeed
    //    (speculative head CSS preload must not fail before the boundary resumes).
    let mut session = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&protocol),
        SessionOptions::new("index.html", "/").with_locale_pack(&pack),
    )
    .unwrap();
    let start = session.start(&state).unwrap();
    let boundary = start.boundary.unwrap();
    let start_html = String::from_utf8(start.bytes).unwrap();
    assert!(
        start_html.contains("styles&#x2F;x-panel.css"),
        "head should emit linked panel CSS without failing on deferred message: {start_html}"
    );

    let resumed = session
        .resume(boundary.instance_id, json!({ "n": 3 }), BoundaryMode::Final)
        .unwrap();
    let resumed_html = String::from_utf8(resumed.bytes).unwrap();
    assert!(
        resumed_html.contains(r#"<x-panel label="3 files" data-ws>"#),
        "{resumed_html}"
    );
    assert!(
        resumed_html.contains("<span>3 files</span>"),
        "{resumed_html}"
    );

    // 2. Authoritative SSR still reports missing/invalid `n` when resuming the boundary.
    let mut bad_session = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&protocol),
        SessionOptions::new("index.html", "/").with_locale_pack(&pack),
    )
    .unwrap();
    let bad_start = bad_session.start(&state).unwrap();
    let bad_boundary = bad_start.boundary.unwrap();
    assert!(matches!(
        bad_session.resume(bad_boundary.instance_id, json!({}), BoundaryMode::Final),
        Err(HandlerError::TypeError(_))
    ));

    // 3. Partial selection uses the same pack but does not require the future count.
    let options = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
    let partial = protocol
        .prepare_partial_with_options(state.clone(), &options)
        .unwrap();
    let partial_json = serde_json::to_string(&partial).unwrap();
    assert!(
        partial_json.contains("styles/lazy-child.css"),
        "partial navigation should select active lazy CSS: {partial_json}"
    );
    assert_eq!(
        protocol
            .render_partial_json_with_options(&state.to_string(), &options)
            .unwrap(),
        partial_json
    );
    assert!(matches!(
        protocol.prepare_partial(state, "index.html", "/", ""),
        Err(HandlerError::InvalidState(_))
    ));
}

#[test]
fn streaming_tape_rebase_releases_superseded_large_tape_and_preserves_pack() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                WebUIFragment::signal("}}}webui:head_start", true),
                WebUIFragment::signal("}}}webui:head_end", true),
                WebUIFragment::raw("</head><body><header>"),
                msg_frag("header", 0, vec![]),
                WebUIFragment::raw("</header>"),
                WebUIFragment {
                    fragment: Some(Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                        declaration_id: 0,
                        name: "body".to_string(),
                        owner_fragment_id: "index.html".to_string(),
                        deferrable: true,
                        ..Default::default()
                    }))),
                },
                WebUIFragment::raw("<p>"),
                msg_frag("greet", 1, vec![path_arg("", "name")]),
                WebUIFragment::raw("</p>"),
                WebUIFragment::boundary_end(0),
                WebUIFragment::signal("}}}webui:body_end", true),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: true,
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.build_id = "sha256:rebase-i18n".to_string();
    ir.initial_state_strategy = InitialStateStrategy::Full.into();
    let protocol = Arc::new(Protocol::new(ir));
    let handler = Arc::new(WebUIHandler::new());

    let pack = protocol
        .prepare_locale_pack(
            r#"{
        "id":"sha256:rebase-i18n","locale":"en",
        "messages":["Shell Title",["Hello ",0,"!"]]
    }"#,
        )
        .unwrap();
    let big_payload = "x".repeat(64 * 1024);
    let initial_json = json!({
        "name": "Initial",
        "rows": [big_payload]
    })
    .to_string();
    let init_tape = Arc::new(OwnedJsonTape::from_string(initial_json).unwrap());
    let weak_init = Arc::downgrade(&init_tape);

    let mut session = StreamingSession::new(
        handler,
        protocol,
        SessionOptions::new("index.html", "/").with_locale_pack(&pack),
    )
    .unwrap();
    let start = session.start_tape(init_tape).unwrap();
    let boundary = start.boundary.unwrap();
    assert!(
        weak_init.upgrade().is_some(),
        "initial tape should still be active before rebase"
    );

    // Resume with a tiny new tape updating `rows: []` and `$webui.bodyEnd`
    // (preserving mutable non-i18n `$webui` behavior while rebasing base tape).
    let resume_json = json!({
        "name": "Resumed",
        "rows": [],
        "$webui": {
            "bodyEnd": "<!--resumed-tail-->"
        }
    })
    .to_string();
    let resume_tape = Arc::new(OwnedJsonTape::from_string(resume_json).unwrap());
    let resumed = session
        .resume_tape(boundary.instance_id, resume_tape, BoundaryMode::Final)
        .unwrap();

    // Superseded 64 KiB initial tape must be completely released, not pinned!
    assert!(
        weak_init.upgrade().is_none(),
        "superseded large initial tape must not remain pinned by translations"
    );

    let resumed_html = String::from_utf8(resumed.bytes).unwrap();
    assert!(
        resumed_html.contains("<p>Hello Resumed!</p>"),
        "the prepared pack must still render after rebase: {resumed_html}"
    );

    let tail = session.advance().unwrap();
    assert!(tail.done);
    let tail_html = String::from_utf8(tail.bytes).unwrap();
    assert!(
        tail_html.contains("<!--resumed-tail-->"),
        "non-i18n $webui.bodyEnd update must be preserved: {tail_html}"
    );
}
