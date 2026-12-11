// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use std::sync::Arc;

use serde_json::{json, Value};
use webui_parser::{ComponentRegistration, HtmlParser};
use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode, WebUIProtocol};
use webui_state::{JsonTape, OwnedJsonTape};

use super::overlay::TapeSessionState;
use super::SessionStateView;
use crate::streaming::session::StreamingState;
use crate::streaming::vm::ContinuationStatePlan;
use crate::streaming::BoundaryMode;
use crate::{Protocol, RenderOptions, ResponseWriter, Result, WebUIHandler};

#[derive(Default)]
struct StringSink(String);

impl ResponseWriter for StringSink {
    fn write(&mut self, content: &str) -> Result<()> {
        self.0.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> Result<()> {
        Ok(())
    }
}

impl crate::FlushWriter for StringSink {
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn build_streaming_protocol(html: &str) -> Protocol {
    let mut parser = HtmlParser::new();
    parser.parse("index.html", html).unwrap();
    let mut document = WebUIProtocol::new(parser.into_fragment_records());
    document.populate_style_closures(&["index.html"]);
    Protocol::new(document)
}

fn build_event_protocol(entry: &str, template: &str) -> Protocol {
    use webui_parser::plugin::{webui::WebUIParserPlugin, ParserPluginArtifacts};

    let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new(
            "state-island",
            template,
            None,
            true,
        ))
        .unwrap();
    parser.parse("index.html", entry).unwrap();
    let ParserPluginArtifacts::ComponentTemplates(templates) =
        parser.take_plugin_artifacts().unwrap()
    else {
        panic!("expected compiled WebUI template");
    };
    let mut document = WebUIProtocol::new(parser.into_fragment_records());
    document.initial_state_strategy = InitialStateStrategy::Components as i32;
    for artifact in templates {
        let data = ComponentData {
            uses_shadow_dom: artifact.uses_shadow_dom,
            template_json: artifact.template_json,
            hydration_mode: StateProjectionMode::Keys as i32,
            ..Default::default()
        };
        document
            .hydration_reads
            .insert(artifact.tag_name.clone(), artifact.hydration_reads.unwrap());
        document.components.insert(artifact.tag_name, data);
    }
    document.populate_style_closures(&["index.html"]);
    Protocol::new(document)
}

#[test]
fn session_state_view_stays_compact() {
    assert!(
        std::mem::size_of::<SessionStateView<'_>>() <= std::mem::size_of::<JsonTape<'_>>() + 16
    );
}

#[test]
fn tape_streaming_matches_value_across_reuse_overlay_and_revert() -> Result<()> {
    let protocol = build_streaming_protocol(concat!(
        "<html><head></head><body>",
        r#"<boundary name="header"><p>{{header}}</p></boundary>"#,
        r#"<boundary name="weather"><p>{{weather.city}}:{{weather.temp}}</p></boundary>"#,
        r#"<boundary name="feed"><p>{{feed.title}}/{{weather.city}}</p></boundary>"#,
        "</body></html>",
    ));
    let base_json = json!({
        "header": "Morning",
        "weather": { "city": "Fallback", "temp": 0 },
        "feed": { "title": "Top Stories" }
    });
    let weather_json = json!({
        "weather": { "city": "Seattle", "temp": 62 }
    });
    let base_tape = Arc::new(OwnedJsonTape::from_string(base_json.to_string()).unwrap());
    let weather_tape = Arc::new(OwnedJsonTape::from_string(weather_json.to_string()).unwrap());

    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");

    let mut value_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut value_sink)?;
        let b0 = stream.start(&base_json)?.boundary.unwrap();
        stream.resume(b0.instance_id, &base_json, BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume(b1.instance_id, &weather_json, BoundaryMode::Final)?;
        let b2 = stream.advance()?.boundary.unwrap();
        stream.resume(b2.instance_id, &base_json, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    let mut tape_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut tape_sink)?;
        let b0 = stream.start(Arc::clone(&base_tape))?.boundary.unwrap();
        stream.resume(b0.instance_id, Arc::clone(&base_tape), BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume(
            b1.instance_id,
            Arc::clone(&weather_tape),
            BoundaryMode::Final,
        )?;
        let b2 = stream.advance()?.boundary.unwrap();
        stream.resume(b2.instance_id, Arc::clone(&base_tape), BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    assert_eq!(tape_sink.0, value_sink.0);
    assert!(tape_sink.0.contains("<p>Seattle:62</p>"));
    assert!(tape_sink.0.contains("<p>Top Stories/Fallback</p>"));
    Ok(())
}

#[test]
fn tape_overlay_extra_keys_match_serde_json_entry_order() {
    let base =
        Arc::new(OwnedJsonTape::parse_str(r#"{"b":1,"d":2}"#).expect("base tape should parse"));
    let extra = Arc::new(
        OwnedJsonTape::parse_str(r#"{"c":3,"a":4,"b":10}"#).expect("overlay tape should parse"),
    );
    let mut state = TapeSessionState::new(base);
    let plan = ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    };
    assert!(state.overlay(StreamingState::Tape(extra), &plan, false));

    let view = state.view();
    let obj = view.as_state_ref().as_object().unwrap();
    assert_eq!(obj.len(), 4);

    let mut via_for_each = Vec::new();
    obj.for_each_entry(&mut |k, v| via_for_each.push((k.to_owned(), v.to_value())));
    let via_index: Vec<(String, Value)> = (0..obj.len())
        .map(|i| {
            let (k, v) = obj.entry_at(i).unwrap();
            (k.to_owned(), v.to_value())
        })
        .collect();
    assert_eq!(via_for_each, via_index);

    let mut expected_map = serde_json::Map::new();
    expected_map.insert("b".to_owned(), json!(10));
    expected_map.insert("d".to_owned(), json!(2));
    expected_map.insert("c".to_owned(), json!(3));
    expected_map.insert("a".to_owned(), json!(4));
    let expected: Vec<(String, Value)> = expected_map.into_iter().collect();
    assert_eq!(via_for_each, expected);
}

#[test]
fn tape_overlay_preserves_compact_raw_json_spans() {
    let base = Arc::new(
        OwnedJsonTape::parse_str(r#"{"a":{"x":1},"b":2}"#).expect("base tape should parse"),
    );
    let extra = Arc::new(
        OwnedJsonTape::parse_str(r#"{"b":{"y":3},"c":[4,5]}"#).expect("overlay tape should parse"),
    );
    let mut state = TapeSessionState::new(base);
    let plan = ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    };
    assert!(state.overlay(StreamingState::Tape(extra), &plan, false));

    let view = state.view();
    let obj = view.as_state_ref().as_object().unwrap();
    assert_eq!(obj.get_compact_raw_json("a"), Some(r#"{"x":1}"#));
    assert_eq!(obj.get_compact_raw_json("b"), Some(r#"{"y":3}"#));
    assert_eq!(obj.get_compact_raw_json("c"), Some("[4,5]"));
    assert_eq!(obj.get_compact_raw_json("missing"), None);
}

#[test]
fn tape_streaming_preserves_state_ref_on_unchanged_and_unread_event_siblings() -> Result<()> {
    let protocol = build_event_protocol(
        concat!(
            "<html><head></head><body>",
            r#"<boundary name="a"><state-island></state-island></boundary>"#,
            r#"<boundary name="b"><state-island></state-island></boundary>"#,
            "</body></html>",
        ),
        r#"<button @click="{open(selection.id, selection.text.length)}">Go</button>"#,
    );
    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");

    let long_a = "a".repeat(2048);
    let long_b = "b".repeat(2048);
    let s1 = Arc::new(
        OwnedJsonTape::from_string(
            json!({"selection":{"id":1, "text": long_a, "unused": "old"}}).to_string(),
        )
        .unwrap(),
    );
    let s2 = Arc::new(
        OwnedJsonTape::from_string(
            json!({"selection":{"id":1, "text": long_b, "unused": "new"}}).to_string(),
        )
        .unwrap(),
    );

    let mut sink = StringSink::default();
    let mut stream = handler.stream_response(&protocol, &options, &mut sink)?;
    let a = stream.start(Arc::clone(&s1))?.boundary.unwrap();
    stream.resume_current(a.instance_id, BoundaryMode::Final)?;
    let b = stream.advance()?.boundary.unwrap();
    stream.resume(b.instance_id, s2, BoundaryMode::Final)?;
    assert!(stream.advance()?.done);

    assert!(
        sink.0.contains(r#""stateRef":0"#),
        "unchanged event path + same-length string must keep stateRef=0: {}",
        sink.0
    );
    Ok(())
}

#[test]
fn tape_raw_json_fast_path_reverts_overrides_for_distinct_identical_arcs() {
    let base = Arc::new(OwnedJsonTape::parse_str(r#"{"a":[1,2,3],"b":"orig"}"#).unwrap());
    let patched = Arc::new(OwnedJsonTape::parse_str(r#"{"b":"temp"}"#).unwrap());
    let distinct_same = Arc::new(OwnedJsonTape::parse_str(r#"{"a":[1,2,3],"b":"orig"}"#).unwrap());
    let mut state = TapeSessionState::new(Arc::clone(&base));
    let plan = ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    };

    assert!(state.overlay(StreamingState::Tape(patched), &plan, false));
    assert_eq!(
        state
            .view()
            .as_state_ref()
            .as_object()
            .unwrap()
            .get("b")
            .unwrap()
            .as_str(),
        Some("temp")
    );
    // Distinct Arc with identical raw JSON must still revert the temporary override.
    assert!(state.overlay(StreamingState::Tape(distinct_same), &plan, false));
    assert_eq!(
        state
            .view()
            .as_state_ref()
            .as_object()
            .unwrap()
            .get("b")
            .unwrap()
            .as_str(),
        Some("orig")
    );
    // Re-applying identical JSON when no overrides remain reports no change.
    assert!(!state.overlay(StreamingState::Tape(base), &plan, false));
}
