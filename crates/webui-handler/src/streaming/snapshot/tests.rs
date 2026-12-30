// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use std::sync::Arc;

use serde_json::{json, Value};
use webui_parser::{ComponentRegistration, HtmlParser};
use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode, WebUIProtocol};
use webui_state::OwnedJsonTape;

use super::overlay::TapeSessionState;
use super::{SessionState, SessionStateView};
use crate::streaming::session::{SessionStateInput, StreamingState};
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
            is_template_host: artifact.template_json.contains(r#""th":1"#),
            has_client_template: !artifact.template_json.is_empty(),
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
    assert_eq!(
        std::mem::size_of::<SessionState>(),
        std::mem::size_of::<Value>(),
        "SessionState::Tape must stay boxed so Json sessions pay zero extra stack size"
    );
    assert!(
        std::mem::size_of::<SessionStateView<'_>>() <= 16,
        "SessionStateView must stay a compact 2-word tagged reference"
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
        let b0 = stream.start_tape(Arc::clone(&base_tape))?.boundary.unwrap();
        stream.resume_tape(b0.instance_id, Arc::clone(&base_tape), BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume_tape(
            b1.instance_id,
            Arc::clone(&weather_tape),
            BoundaryMode::Final,
        )?;
        let b2 = stream.advance()?.boundary.unwrap();
        stream.resume_tape(b2.instance_id, Arc::clone(&base_tape), BoundaryMode::Final)?;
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
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    assert!(state
        .overlay(SessionStateInput::Tape(extra), &plan)
        .unwrap());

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
    let single_key =
        Arc::new(OwnedJsonTape::parse_str(r#"{"b":{"y":3}}"#).expect("single-key tape"));
    let large_val = format!(r#"{{"payload":"{}"}}"#, "z".repeat(2500));
    let multi_key_json = format!(r#"{{"c":{large_val},"d":5}}"#);
    let multi_key = Arc::new(OwnedJsonTape::parse_str(&multi_key_json).expect("multi-key tape"));
    let multi_weak = Arc::downgrade(&multi_key);

    let mut state = TapeSessionState::new(base);
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    assert!(state
        .overlay(SessionStateInput::Tape(single_key), &plan)
        .unwrap());
    assert!(state
        .overlay(SessionStateInput::Tape(multi_key), &plan)
        .unwrap());
    // Multi-key incoming tape must not be pinned by the overlay.
    assert!(multi_weak.upgrade().is_none());

    let view = state.view();
    let obj = view.as_state_ref().as_object().unwrap();
    assert_eq!(obj.get_compact_raw_json("a"), Some(r#"{"x":1}"#));
    assert_eq!(obj.get_compact_raw_json("b"), Some(r#"{"y":3}"#));
    assert_eq!(obj.get_compact_raw_json("c"), Some(large_val.as_str()));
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
    let a = stream.start_tape(Arc::clone(&s1))?.boundary.unwrap();
    stream.resume_current(a.instance_id, BoundaryMode::Final)?;
    let b = stream.advance()?.boundary.unwrap();
    stream.resume_tape(b.instance_id, s2, BoundaryMode::Final)?;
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
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });

    assert!(state
        .overlay(SessionStateInput::Tape(patched), &plan)
        .unwrap());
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
    assert!(state
        .overlay(SessionStateInput::Tape(distinct_same), &plan)
        .unwrap());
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
    assert!(!state.overlay(SessionStateInput::Tape(base), &plan).unwrap());
}

#[test]
fn tape_projection_drops_unprojected_keys_and_unread_event_siblings() -> Result<()> {
    let protocol = build_event_protocol(
        concat!(
            "<html><head></head><body>",
            r#"<boundary name="a"><state-island></state-island></boundary>"#,
            r#"<boundary name="b"><state-island></state-island></boundary>"#,
            "</body></html>",
        ),
        r#"<p>{{shown}}</p><button @click="{open(selection.id)}">Go</button>"#,
    );
    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");
    let raw_json = json!({
        "shown": "hello",
        "secret": "do-not-retain-or-emit",
        "selection": { "id": 7, "privateToken": "drop-me" }
    });
    let tape = Arc::new(OwnedJsonTape::from_string(raw_json.to_string()).unwrap());
    let weak_source = Arc::downgrade(&tape);

    let mut value_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut value_sink)?;
        let a = stream.start(&raw_json)?.boundary.unwrap();
        stream.resume(a.instance_id, &raw_json, BoundaryMode::Final)?;
        let b = stream.advance()?.boundary.unwrap();
        stream.resume_current(b.instance_id, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    let mut tape_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut tape_sink)?;
        let a = stream.start_tape(tape)?.boundary.unwrap();
        // Original unprojected Arc was projected and dropped immediately.
        assert!(weak_source.upgrade().is_none());
        stream.resume_current(a.instance_id, BoundaryMode::Final)?;
        let b = stream.advance()?.boundary.unwrap();
        stream.resume_current(b.instance_id, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    assert_eq!(tape_sink.0, value_sink.0);
    assert!(!tape_sink.0.contains("do-not-retain-or-emit"));
    assert!(!tape_sink.0.contains("drop-me"));
    Ok(())
}

#[test]
fn non_object_tape_base_normalizes_on_json_and_tape_object_overlay() {
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    let null_tape = Arc::new(OwnedJsonTape::parse_str("null").unwrap());

    let mut state = SessionState::empty();
    state
        .init(SessionStateInput::Tape(Arc::clone(&null_tape)), &plan)
        .unwrap();
    let empty_obj = json!({});
    // Matches `overlay_full_state`: normalizing `null` -> `{}` reports changed=true.
    assert!(state
        .overlay(SessionStateInput::Borrowed(&empty_obj), &plan)
        .unwrap());
    assert_eq!(state.view().as_state_ref().to_value(), json!({}));

    let mut state2 = SessionState::empty();
    state2
        .init(SessionStateInput::Tape(null_tape), &plan)
        .unwrap();
    let patch_a = json!({"a": 1});
    assert!(state2
        .overlay(SessionStateInput::Borrowed(&patch_a), &plan)
        .unwrap());
    let patch_b = Arc::new(OwnedJsonTape::parse_str(r#"{"b":2}"#).unwrap());
    assert!(state2
        .overlay(SessionStateInput::Tape(patch_b), &plan)
        .unwrap());
    assert_eq!(
        state2.view().as_state_ref().to_value(),
        json!({"a": 1, "b": 2})
    );
}

#[test]
fn tape_value_equals_distinguishes_int_and_float_across_overlays() {
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    let int_tape = Arc::new(OwnedJsonTape::parse_str(r#"{"n":1}"#).unwrap());
    let float_tape = Arc::new(OwnedJsonTape::parse_str(r#"{"n":1.0}"#).unwrap());

    let mut tape_state = SessionState::empty();
    tape_state
        .init(SessionStateInput::Tape(Arc::clone(&int_tape)), &plan)
        .unwrap();
    assert!(tape_state
        .overlay(SessionStateInput::Tape(Arc::clone(&float_tape)), &plan,)
        .unwrap());
    assert!(!tape_state
        .overlay(SessionStateInput::Tape(Arc::clone(&float_tape)), &plan,)
        .unwrap());
    let int_json = json!({"n": 1});
    assert!(tape_state
        .overlay(SessionStateInput::Borrowed(&int_json), &plan)
        .unwrap());

    let mut json_state = SessionState::empty();
    json_state
        .init(SessionStateInput::Borrowed(&int_json), &plan)
        .unwrap();
    assert!(json_state
        .overlay(SessionStateInput::Tape(float_tape), &plan)
        .unwrap());
}

#[test]
fn tape_overlay_rebases_superseding_full_resumes_without_pinning_prior_tapes() {
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    let s1 = Arc::new(OwnedJsonTape::parse_str(r#"{"a":1,"b":2}"#).unwrap());
    let s2 = Arc::new(OwnedJsonTape::parse_str(r#"{"a":10,"b":20}"#).unwrap());
    let s3 = Arc::new(OwnedJsonTape::parse_str(r#"{"a":100,"b":200}"#).unwrap());
    let w1 = Arc::downgrade(&s1);
    let w2 = Arc::downgrade(&s2);

    let mut state = SessionState::empty();
    state.init(SessionStateInput::Tape(s1), &plan).unwrap();
    assert!(state.overlay(SessionStateInput::Tape(s2), &plan).unwrap());
    assert!(
        w1.upgrade().is_none(),
        "s1 must be dropped after rebase onto s2"
    );
    assert!(state.overlay(SessionStateInput::Tape(s3), &plan).unwrap());
    assert!(
        w2.upgrade().is_none(),
        "s2 must be dropped after rebase onto s3"
    );
    assert_eq!(
        state.view().as_state_ref().to_value(),
        json!({"a": 100, "b": 200})
    );
}

#[test]
fn unreadable_scalar_event_root_stays_unchanged_on_resume() -> Result<()> {
    let protocol = build_event_protocol(
        concat!(
            "<html><head></head><body>",
            r#"<boundary name="a"><state-island></state-island></boundary>"#,
            r#"<boundary name="b"><state-island></state-island></boundary>"#,
            "</body></html>",
        ),
        r#"<button @click="{open(user.name)}">Go</button>"#,
    );
    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");
    let raw = json!({"user": false});

    let mut value_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut value_sink)?;
        let a = stream.start(&raw)?.boundary.unwrap();
        stream.resume(a.instance_id, &raw, BoundaryMode::Final)?;
        let b = stream.advance()?.boundary.unwrap();
        stream.resume(b.instance_id, &raw, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    let tape1 = Arc::new(OwnedJsonTape::from_string(raw.to_string()).unwrap());
    let tape2 = Arc::new(OwnedJsonTape::from_string(raw.to_string()).unwrap());
    let mut tape_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut tape_sink)?;
        let a = stream.start_tape(tape1)?.boundary.unwrap();
        stream.resume_tape(a.instance_id, tape2, BoundaryMode::Final)?;
        let b = stream.advance()?.boundary.unwrap();
        stream.resume_current(b.instance_id, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    assert_eq!(tape_sink.0, value_sink.0);
    assert!(
        tape_sink.0.contains(r#""stateRef":0"#),
        "unreadable scalar event root must stay unchanged on resume: {}",
        tape_sink.0
    );
    Ok(())
}

#[test]
fn filtered_base_hides_small_unprojected_keys_and_supports_overrides_and_reuse() {
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: false,
        has_route_host: false,
        keys: Box::new([Box::from("feed"), Box::from("header"), Box::from("weather")]),
        events: Box::new([]),
    });
    let large_feed = "x".repeat(12 * 1024);
    let initial = json!({
        "pageTitle": "Shell only",
        "secret": "hidden-scalar",
        "feed": large_feed,
        "weather": "cloudy",
    });
    let base_tape = Arc::new(OwnedJsonTape::from_string(initial.to_string()).unwrap());
    let mut state = SessionState::empty();
    state
        .init(SessionStateInput::Tape(Arc::clone(&base_tape)), &plan)
        .unwrap();

    // Small unprojected keys are retained zero-copy (<= 4 KiB and <= 20%) so
    // the base Arc is reused without re-parsing the large projected payload,
    // while the view strictly hides every unprojected key. Under
    // `serde_json/preserve_order`, projection materializes to match plan key
    // insertion order.
    let preserves_order = webui_state::serde_json_preserves_order();
    if preserves_order {
        assert!(!Arc::ptr_eq(
            state.retained_base_tape().unwrap(),
            &base_tape
        ));
    } else {
        assert!(Arc::ptr_eq(state.retained_base_tape().unwrap(), &base_tape));
    }
    {
        let view = state.view();
        let obj = view.as_state_ref().as_object().unwrap();
        assert_eq!(obj.len(), 2);
        assert!(obj.get("pageTitle").is_none());
        assert!(obj.get("secret").is_none());
        assert!(!obj.contains_key("pageTitle"));
        assert!(!obj.contains_key("secret"));
        assert!(obj.contains_key("feed"));
        assert_eq!(obj.get("weather").unwrap().to_value(), json!("cloudy"));
        let mut keys = Vec::new();
        obj.for_each_entry(&mut |k, _| keys.push(k.to_string()));
        assert_eq!(keys, vec!["feed", "weather"]);
        assert_eq!(obj.entry_at(0).unwrap().0, "feed");
        assert_eq!(obj.entry_at(1).unwrap().0, "weather");
        assert!(obj.entry_at(2).is_none());
    }

    // Adding an extra projected key ("header") and updating "weather" keeps
    // expected key order and preserves hidden keys as absent.
    let patch = json!({ "header": "Morning", "weather": "sunny", "secret": "still-hidden" });
    let patch_tape = Arc::new(OwnedJsonTape::from_string(patch.to_string()).unwrap());
    assert!(state
        .overlay(SessionStateInput::Tape(patch_tape), &plan)
        .unwrap());
    {
        let view = state.view();
        let obj = view.as_state_ref().as_object().unwrap();
        assert_eq!(obj.len(), 3);
        assert!(obj.get("secret").is_none());
        let expected_keys = if preserves_order {
            vec!["feed", "weather", "header"]
        } else {
            vec!["feed", "header", "weather"]
        };
        let mut keys = Vec::new();
        obj.for_each_entry(&mut |k, _| keys.push(k.to_string()));
        assert_eq!(keys, expected_keys);
        assert_eq!(obj.entry_at(0).unwrap().0, expected_keys[0]);
        assert_eq!(obj.entry_at(1).unwrap().0, expected_keys[1]);
        assert_eq!(obj.entry_at(2).unwrap().0, expected_keys[2]);
        assert_eq!(obj.get("weather").unwrap().to_value(), json!("sunny"));
    }

    // Re-passing the base tape reverts "weather" to "cloudy" and preserves the
    // omitted extra key "header" while keeping "pageTitle"/"secret" hidden.
    assert!(state
        .overlay(SessionStateInput::Tape(Arc::clone(&base_tape)), &plan,)
        .unwrap());
    {
        let view = state.view();
        let obj = view.as_state_ref().as_object().unwrap();
        assert_eq!(obj.len(), 3);
        assert!(obj.get("pageTitle").is_none());
        assert_eq!(obj.get("header").unwrap().to_value(), json!("Morning"));
        assert_eq!(obj.get("weather").unwrap().to_value(), json!("cloudy"));
    }

    // A disproportionate (> 20%) unprojected payload still materializes and
    // drops the unprojected source tape immediately.
    let big_unread = "z".repeat(8 * 1024);
    let oversized = json!({
        "feed": large_feed,
        "unreadBlob": big_unread,
    });
    let oversized_tape = Arc::new(OwnedJsonTape::from_string(oversized.to_string()).unwrap());
    let weak = Arc::downgrade(&oversized_tape);
    let mut materialized = SessionState::empty();
    materialized
        .init(SessionStateInput::Tape(oversized_tape), &plan)
        .unwrap();
    assert!(
        weak.upgrade().is_none(),
        "oversized unprojected payload must be materialized and dropped"
    );

    // Multi-route sibling state (~16 KiB unprojected alongside ~88 KiB projected,
    // <= 20% and <= 64 KiB) stays zero-copy while strictly hiding sibling keys.
    let active_route_feed = "a".repeat(88 * 1024);
    let sibling_route_blob = "s".repeat(16 * 1024);
    let multi_route = json!({
        "feed": active_route_feed,
        "siblingRoute": sibling_route_blob,
    });
    let multi_route_tape = Arc::new(OwnedJsonTape::from_string(multi_route.to_string()).unwrap());
    let mut multi_state = SessionState::empty();
    multi_state
        .init(
            SessionStateInput::Tape(Arc::clone(&multi_route_tape)),
            &plan,
        )
        .unwrap();
    if !preserves_order {
        assert!(
            Arc::ptr_eq(multi_state.retained_base_tape().unwrap(), &multi_route_tape),
            "route-scoped <=20% <=64 KiB sibling state should stay zero-copy"
        );
    }
    let multi_view = multi_state.view();
    let multi_obj = multi_view.as_state_ref().as_object().unwrap();
    assert_eq!(multi_obj.len(), 1);
    assert!(multi_obj.get("siblingRoute").is_none());
    assert!(!multi_obj.contains_key("siblingRoute"));
    assert!(multi_obj.contains_key("feed"));

    // An unprojected payload exceeding the 64 KiB absolute ceiling materializes
    // even when projected bytes are >= 4x larger.
    let huge_feed = "h".repeat(300 * 1024);
    let huge_unread = "u".repeat(70 * 1024);
    let above_cap = json!({
        "feed": huge_feed,
        "unreadBlob": huge_unread,
    });
    let above_cap_tape = Arc::new(OwnedJsonTape::from_string(above_cap.to_string()).unwrap());
    let weak_cap = Arc::downgrade(&above_cap_tape);
    let mut capped = SessionState::empty();
    capped
        .init(SessionStateInput::Tape(above_cap_tape), &plan)
        .unwrap();
    assert!(
        weak_cap.upgrade().is_none(),
        "unprojected payload > 64 KiB must materialize and drop immediately"
    );
}

#[test]
fn streaming_state_enum_remains_two_variants_with_streaming_tape_enabled() {
    let val = json!({});
    let state = StreamingState::Borrowed(&val);
    let matched = match state {
        StreamingState::Borrowed(_) => true,
        StreamingState::Owned(_) => false,
    };
    assert!(matched);
}

#[test]
fn wide_overlay_hash_index_handles_insert_update_and_revert() {
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    let mut base_map = serde_json::Map::new();
    for i in 0..64 {
        base_map.insert(format!("k{i:03}"), json!(i));
    }
    let base_tape =
        Arc::new(OwnedJsonTape::from_string(Value::Object(base_map.clone()).to_string()).unwrap());

    let mut state = SessionState::empty();
    state
        .init(SessionStateInput::Tape(Arc::clone(&base_tape)), &plan)
        .unwrap();

    // Override 40 existing keys and add 30 extra keys (crosses LINEAR_OVERRIDE_MAX = 16).
    let mut patch_map = serde_json::Map::new();
    for i in 0..40 {
        patch_map.insert(format!("k{i:03}"), json!(i + 1000));
    }
    for i in 64..94 {
        patch_map.insert(format!("k{i:03}"), json!(i));
    }
    let patch_val = Value::Object(patch_map);
    assert!(state
        .overlay(SessionStateInput::Borrowed(&patch_val), &plan)
        .unwrap());

    let mut expected = base_map.clone();
    for (k, v) in patch_val.as_object().unwrap() {
        expected.insert(k.clone(), v.clone());
    }
    assert_eq!(
        state.view().as_state_ref().to_value(),
        Value::Object(expected.clone())
    );

    // Revert 25 overridden keys back to base while updating 10 others in one batch.
    let mut second_patch = serde_json::Map::new();
    for i in 0..25 {
        second_patch.insert(format!("k{i:03}"), json!(i));
    }
    for i in 25..35 {
        second_patch.insert(format!("k{i:03}"), json!(i + 2000));
    }
    let second_val = Value::Object(second_patch);
    assert!(state
        .overlay(SessionStateInput::Borrowed(&second_val), &plan)
        .unwrap());
    for (k, v) in second_val.as_object().unwrap() {
        expected.insert(k.clone(), v.clone());
    }
    assert_eq!(
        state.view().as_state_ref().to_value(),
        Value::Object(expected)
    );

    // Re-passing the base tape reverts all base keys and preserves extra keys.
    assert!(state
        .overlay(SessionStateInput::Tape(Arc::clone(&base_tape)), &plan,)
        .unwrap());
    let mut after_base_revert = base_map;
    for i in 64..94 {
        after_base_revert.insert(format!("k{i:03}"), json!(i));
    }
    assert_eq!(
        state.view().as_state_ref().to_value(),
        Value::Object(after_base_revert)
    );
}

#[test]
fn tape_overlay_supports_raw_json_for_unchanged_base_and_tape_overrides() {
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    let base_tape =
        Arc::new(OwnedJsonTape::parse_str(r#"{"feed":[1,2,3],"title":"Base"}"#).unwrap());
    let override_tape =
        Arc::new(OwnedJsonTape::parse_str(r#"{"weather":{"city":"Seattle","temp":62}}"#).unwrap());
    let mut state = SessionState::empty();
    state
        .init(SessionStateInput::Tape(base_tape), &plan)
        .unwrap();
    assert!(state
        .overlay(SessionStateInput::Tape(override_tape), &plan)
        .unwrap());

    let view = state.view();
    let obj = view.as_state_ref().as_object().unwrap();
    assert!(obj.supports_raw_json());
    let mut seen = Vec::new();
    obj.for_each_entry_with_raw(&mut |key, raw, _| {
        seen.push((key.to_string(), raw.map(str::to_string)));
    });
    assert_eq!(
        seen,
        vec![
            ("feed".to_string(), Some("[1,2,3]".to_string())),
            ("title".to_string(), Some("\"Base\"".to_string())),
            (
                "weather".to_string(),
                Some(r#"{"city":"Seattle","temp":62}"#.to_string())
            ),
        ]
    );
}

struct FailingSink {
    fail_on_write: Arc<std::sync::atomic::AtomicBool>,
    output: String,
}

impl ResponseWriter for FailingSink {
    fn write(&mut self, content: &str) -> Result<()> {
        if self
            .fail_on_write
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(crate::HandlerError::Io(std::io::Error::other(
                "simulated write failure",
            )));
        }
        self.output.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> Result<()> {
        Ok(())
    }
}

impl crate::FlushWriter for FailingSink {
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn build_full_state_protocol(entry: &str, template: &str) -> Protocol {
    use webui_parser::plugin::{webui::WebUIParserPlugin, ParserPluginArtifacts};

    let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new(
            "full-island",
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
            is_template_host: artifact.template_json.contains(r#""th":1"#),
            has_client_template: !artifact.template_json.is_empty(),
            hydration_mode: StateProjectionMode::All as i32,
            ..Default::default()
        };
        document.components.insert(artifact.tag_name, data);
    }
    document.populate_style_closures(&["index.html"]);
    Protocol::new(document)
}

#[test]
fn numeric_int_to_float_update_renders_updated_html_in_streaming_response() -> Result<()> {
    let entry = concat!(
        "<html><head></head><body>",
        r#"<boundary name="a"><full-island></full-island></boundary>"#,
        r#"<boundary name="b"><full-island></full-island></boundary>"#,
        "</body></html>",
    );
    let template = "<p>{{price}}</p><p>{{neg}}</p>";
    let protocols = [
        build_full_state_protocol(entry, template),
        build_event_protocol(&entry.replace("full-island", "state-island"), template),
    ];

    let start_raw = r#"{"price":1,"neg":-1}"#;
    let float_raw = r#"{"price":1.0,"neg":-1.0}"#;
    let start_val: Value = serde_json::from_str(start_raw).unwrap();
    let float_val: Value = serde_json::from_str(float_raw).unwrap();

    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");

    for protocol in &protocols {
        let mut value_sink = StringSink::default();
        {
            let mut stream = handler.stream_response(protocol, &options, &mut value_sink)?;
            let a = stream.start(&start_val)?.boundary.unwrap();
            stream.resume(a.instance_id, &float_val, BoundaryMode::Final)?;
            let b = stream.advance()?.boundary.unwrap();
            stream.resume(b.instance_id, &start_val, BoundaryMode::Final)?;
            assert!(stream.advance()?.done);
        }

        let start_tape = Arc::new(OwnedJsonTape::parse_str(start_raw).unwrap());
        let float_tape = Arc::new(OwnedJsonTape::parse_str(float_raw).unwrap());
        let mut tape_sink = StringSink::default();
        {
            let mut stream = handler.stream_response(protocol, &options, &mut tape_sink)?;
            let a = stream
                .start_tape(Arc::clone(&start_tape))?
                .boundary
                .unwrap();
            stream.resume_tape(a.instance_id, float_tape, BoundaryMode::Final)?;
            let b = stream.advance()?.boundary.unwrap();
            stream.resume_tape(b.instance_id, start_tape, BoundaryMode::Final)?;
            assert!(stream.advance()?.done);
        }

        assert_eq!(tape_sink.0, value_sink.0);
        assert!(tape_sink.0.contains("<p>1.0</p>"), "{}", tape_sink.0);
        assert!(tape_sink.0.contains("<p>-1.0</p>"), "{}", tape_sink.0);
        assert!(tape_sink.0.contains("<p>1</p>"), "{}", tape_sink.0);
        assert!(tape_sink.0.contains("<p>-1</p>"), "{}", tape_sink.0);
    }
    Ok(())
}

#[test]
fn non_object_number_tape_base_preserves_json_overrides_across_tape_resume_and_empty_object(
) -> Result<()> {
    let plan = Arc::new(ContinuationStatePlan {
        requires_full_state: true,
        has_route_host: false,
        keys: Box::new([]),
        events: Box::new([]),
    });
    let num_tape = Arc::new(OwnedJsonTape::parse_str("123").unwrap());

    // start(Tape(123)) -> resume(&json!({})) must transition to {} and report changed=true.
    let mut empty_case = SessionState::empty();
    empty_case.init(SessionStateInput::Tape(Arc::clone(&num_tape)), &plan)?;
    let empty_obj = json!({});
    assert!(empty_case.overlay(SessionStateInput::Borrowed(&empty_obj), &plan)?);
    assert_eq!(empty_case.view().as_state_ref().to_value(), json!({}));

    // End-to-end full-state streaming: start(Tape(123)) -> resume(json({"a":"x"})) -> resume(Tape({"b":"y"}))
    // must keep "a":"x" instead of clearing overrides when transitioning off a non-object base.
    let protocol = build_full_state_protocol(
        concat!(
            "<html><head></head><body>",
            r#"<boundary name="b0"><full-island></full-island></boundary>"#,
            r#"<boundary name="b1"><full-island></full-island></boundary>"#,
            "</body></html>",
        ),
        "<p>{{a}}|{{b}}</p>",
    );
    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");
    let base_val = json!(123);
    let patch_a = json!({"a": "x"});
    let patch_b_val = json!({"b": "y"});
    let patch_b_tape = Arc::new(OwnedJsonTape::parse_str(r#"{"b":"y"}"#).unwrap());

    let mut value_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut value_sink)?;
        let b0 = stream.start(&base_val)?.boundary.unwrap();
        stream.resume(b0.instance_id, &patch_a, BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume(b1.instance_id, &patch_b_val, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    let mut tape_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut tape_sink)?;
        let b0 = stream.start_tape(num_tape)?.boundary.unwrap();
        stream.resume(b0.instance_id, &patch_a, BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume_tape(b1.instance_id, patch_b_tape, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    assert_eq!(tape_sink.0, value_sink.0);
    assert!(
        tape_sink.0.contains("<p>x|y</p>"),
        "prior JSON override 'a' must survive subsequent tape overlay: {}",
        tape_sink.0
    );
    Ok(())
}

#[test]
fn nested_scalar_intermediate_event_path_preserves_state_ref_and_tracks_terminal_str_length(
) -> Result<()> {
    let entry = concat!(
        "<html><head></head><body>",
        r#"<boundary name="b0"><state-island></state-island></boundary>"#,
        r#"<boundary name="b1"><state-island></state-island></boundary>"#,
        r#"<boundary name="b2"><state-island></state-island></boundary>"#,
        "</body></html>",
    );
    let protocol = build_event_protocol(
        entry,
        r#"<button @click="{open(selection.a.b)}">Go</button>"#,
    );
    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");

    let s0 = json!({"selection": {"a": 42}, "other": 1});
    let s1 = json!({"selection": {"a": 42}, "other": 2});
    let s2 = json!({"selection": {"a": false}, "other": 3});
    let s3 = json!({"selection": {"a": null}, "other": 4});

    let mut value_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut value_sink)?;
        let b0 = stream.start(&s0)?.boundary.unwrap();
        stream.resume(b0.instance_id, &s1, BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume(b1.instance_id, &s2, BoundaryMode::Final)?;
        let b2 = stream.advance()?.boundary.unwrap();
        stream.resume(b2.instance_id, &s3, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    let t0 = Arc::new(OwnedJsonTape::from_string(s0.to_string()).unwrap());
    let t1 = Arc::new(OwnedJsonTape::from_string(s1.to_string()).unwrap());
    let t2 = Arc::new(OwnedJsonTape::from_string(s2.to_string()).unwrap());
    let t3 = Arc::new(OwnedJsonTape::from_string(s3.to_string()).unwrap());
    let w1 = Arc::downgrade(&t1);
    let w2 = Arc::downgrade(&t2);
    let w3 = Arc::downgrade(&t3);

    let mut tape_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&protocol, &options, &mut tape_sink)?;
        let b0 = stream.start_tape(t0)?.boundary.unwrap();
        stream.resume_tape(b0.instance_id, t1, BoundaryMode::Final)?;
        assert!(
            w1.upgrade().is_none(),
            "unchanged scalar intermediate must not pin incoming tape"
        );
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume_tape(b1.instance_id, t2, BoundaryMode::Final)?;
        assert!(w2.upgrade().is_none());
        let b2 = stream.advance()?.boundary.unwrap();
        stream.resume_tape(b2.instance_id, t3, BoundaryMode::Final)?;
        assert!(w3.upgrade().is_none());
        assert!(stream.advance()?.done);
    }

    assert_eq!(tape_sink.0, value_sink.0);
    assert!(
        tape_sink.0.contains(r#""stateRef":0"#) && tape_sink.0.contains(r#""stateRef":1"#),
        "subsequent boundaries with non-container scalar intermediates must chain stateRef without re-emitting state: {}",
        tape_sink.0
    );
    assert_eq!(
        tape_sink.0.matches(r#""state":"#).count(),
        1,
        "only the first boundary should emit inline state: {}",
        tape_sink.0
    );

    // Terminal `.length` on a String scalar MUST detect length changes rather than treating
    // the string as an unreadable intermediate scalar.
    let len_protocol = build_event_protocol(
        concat!(
            "<html><head></head><body>",
            r#"<boundary name="b0"><state-island></state-island></boundary>"#,
            r#"<boundary name="b1"><state-island></state-island></boundary>"#,
            "</body></html>",
        ),
        r#"<button @click="{open(selection.a.length)}">Go</button>"#,
    );
    let len0 = json!({"selection": {"a": "abc"}});
    let len1 = json!({"selection": {"a": "abcd"}});

    let mut len_val_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&len_protocol, &options, &mut len_val_sink)?;
        let b0 = stream.start(&len0)?.boundary.unwrap();
        stream.resume(b0.instance_id, &len0, BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume(b1.instance_id, &len1, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    let lt0 = Arc::new(OwnedJsonTape::from_string(len0.to_string()).unwrap());
    let lt1 = Arc::new(OwnedJsonTape::from_string(len1.to_string()).unwrap());
    let mut len_tape_sink = StringSink::default();
    {
        let mut stream = handler.stream_response(&len_protocol, &options, &mut len_tape_sink)?;
        let b0 = stream.start_tape(Arc::clone(&lt0))?.boundary.unwrap();
        stream.resume_tape(b0.instance_id, lt0, BoundaryMode::Final)?;
        let b1 = stream.advance()?.boundary.unwrap();
        stream.resume_tape(b1.instance_id, lt1, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
    }

    assert_eq!(len_tape_sink.0, len_val_sink.0);
    assert!(
        !len_tape_sink.0.contains(r#""stateRef":0"#),
        "changed terminal .length string must emit fresh state rather than stateRef=0: {}",
        len_tape_sink.0
    );
    Ok(())
}

#[test]
fn overlay_selected_tape_projects_narrow_event_roots_and_avoids_multi_resume_pinning() -> Result<()>
{
    let mut entry = String::from("<html><head></head><body>");
    for i in 0..32 {
        entry.push_str(&format!(
            r#"<boundary name="b{i}"><state-island></state-island></boundary>"#
        ));
    }
    entry.push_str("</body></html>");

    let protocol = build_event_protocol(
        &entry,
        r#"<p>{{shown}}</p><button @click="{open(selection.id)}">Go</button>"#,
    );
    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");
    let big_sibling = "u".repeat(8 * 1024);

    let initial = json!({
        "shown": "init",
        "selection": { "id": 0, "unreadSibling": big_sibling },
        "extraKey": "drop-me"
    });
    let base_tape = Arc::new(OwnedJsonTape::from_string(initial.to_string()).unwrap());

    let mut sink = StringSink::default();
    let mut stream = handler.stream_response(&protocol, &options, &mut sink)?;
    let mut next_boundary = stream.start_tape(base_tape)?.boundary;
    let mut weak_resumes = Vec::new();

    for i in 0..32 {
        let b = next_boundary.take().unwrap();
        let payload = json!({
            "shown": format!("step-{i}"),
            "selection": { "id": i + 1, "unreadSibling": format!("secret-{i}-{big_sibling}") },
            format!("unused_{i}"): "x".repeat(4096),
        });
        let resume_tape = Arc::new(OwnedJsonTape::from_string(payload.to_string()).unwrap());
        weak_resumes.push(Arc::downgrade(&resume_tape));
        stream.resume_tape(b.instance_id, resume_tape, BoundaryMode::Final)?;
        let status = stream.advance()?;
        next_boundary = status.boundary;
        if i == 31 {
            assert!(status.done);
        }
    }

    for (i, weak) in weak_resumes.iter().enumerate() {
        assert!(
            weak.upgrade().is_none(),
            "resume tape #{i} must not remain pinned after narrow projection"
        );
    }
    assert!(sink.0.contains("<p>step-31</p>"));
    assert!(!sink.0.contains("unreadSibling"));
    assert!(!sink.0.contains("secret-"));
    Ok(())
}

#[test]
fn streaming_session_releases_frozen_state_on_done_and_error() -> Result<()> {
    let protocol = build_streaming_protocol(concat!(
        "<html><head></head><body>",
        r#"<boundary name="a"><p>{{msg}}</p></boundary>"#,
        "</body></html>",
    ));
    let handler = WebUIHandler::new();
    let options = RenderOptions::new("index.html", "/");
    let tape = Arc::new(OwnedJsonTape::parse_str(r#"{"msg":"hello"}"#).unwrap());

    // Release on completion while session is still alive.
    let mut sink = StringSink::default();
    let mut stream = handler.stream_response(&protocol, &options, &mut sink)?;
    let b = stream.start_tape(Arc::clone(&tape))?.boundary.unwrap();
    assert!(Arc::strong_count(&tape) >= 2);
    stream.resume_current(b.instance_id, BoundaryMode::Final)?;
    assert!(stream.advance()?.done);
    assert_eq!(
        Arc::strong_count(&tape),
        1,
        "completed session must release its retained base tape before drop"
    );
    drop(stream);

    // Release on terminal failure while session is still alive.
    let fail_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut fail_sink = FailingSink {
        fail_on_write: Arc::clone(&fail_flag),
        output: String::new(),
    };
    let mut fail_stream = handler.stream_response(&protocol, &options, &mut fail_sink)?;
    let b = fail_stream.start_tape(Arc::clone(&tape))?.boundary.unwrap();
    assert!(Arc::strong_count(&tape) >= 2);
    // Simulate a transport write error mid-resume (terminal error sets `failed = true`).
    fail_flag.store(true, std::sync::atomic::Ordering::Relaxed);
    let err = fail_stream.resume_current(b.instance_id, BoundaryMode::Final);
    assert!(err.is_err());
    assert_eq!(
        Arc::strong_count(&tape),
        1,
        "failed session must release its retained base tape before drop"
    );
    drop(fail_stream);
    Ok(())
}

#[test]
fn dense_plan_small_patch_parity_across_json_and_tape_paths() -> Result<()> {
    // Build a dense route plan (>2,000 whole keys + narrow event read root
    // `selection`, strictly interleaved with whole keys `a_first`..`k1999`
    // before it and `shown`/`z_tail` after it) so every incoming-first fast
    // path (<= linear cutoff, > linear cutoff indexed, compact and formatted
    // tapes) matches the plan-ordered reference identically in values,
    // change tracking, raw-byte accounting, and serialized key order.
    let mut protocol = build_event_protocol(
        concat!(
            "<html><head></head><body>",
            r#"<boundary name="a"><state-island></state-island></boundary>"#,
            "</body></html>",
        ),
        r#"<p>{{shown}}</p><button @click="{open(selection.id)}">Go</button>"#,
    );
    let mut raw = protocol.protocol().to_ir();
    if let Some(comp) = raw.components.get_mut("state-island") {
        comp.hydration_mode = webui_protocol::StateProjectionMode::Keys as i32;
        comp.hydration_keys = (0..2_048)
            .map(|i| format!("k{i:04}"))
            .chain(
                ["a_first", "shown", "z_tail"]
                    .into_iter()
                    .map(str::to_string),
            )
            .collect();
    }
    protocol = Protocol::new(raw);
    let plan = protocol.continuation_state_plan("index.html", "/")?;
    assert!(plan.keys.len() > 2_000);
    assert_eq!(plan.events.len(), 1);
    assert_eq!(plan.events[0].key.as_ref(), "selection");

    // Build a ~100-key patch (96 keys: > TAPE_LINEAR_OBJECT_MAX and below the
    // indexed-tape crossover) containing a whitespace-formatted nested object
    // under whole projected key `z_tail` so both the indexed-tape scan and
    // the noncompact `get_raw_json` fallback are exercised.
    let mut indexed_patch = serde_json::Map::new();
    for i in 0..80 {
        indexed_patch.insert(format!("unproj_{i:02}"), json!(i));
    }
    for i in 0..14 {
        indexed_patch.insert(format!("k{i:04}"), json!(format!("batch-{i}")));
    }
    indexed_patch.insert("a_first".to_string(), json!("alpha"));
    indexed_patch.insert(
        "z_tail".to_string(),
        json!({
            "nested": { "title": "formatted payload", "items": [1, 2, 3] },
            "pad": "p".repeat(512),
        }),
    );
    assert_eq!(indexed_patch.len(), 96);
    assert!(plan.prefer_incoming_scan_for_tape(indexed_patch.len()));
    assert!(indexed_patch.len() > webui_state::TAPE_LINEAR_OBJECT_MAX);

    let mut expected_batch_keys: Vec<String> = (0..14).map(|i| format!("k{i:04}")).collect();
    expected_batch_keys.push("a_first".to_string());
    expected_batch_keys.push("z_tail".to_string());
    expected_batch_keys.sort();

    let initial = json!({
        "z_tail": { "nested": { "title": "init" } },
        "shown": "init",
        "k0042": "forty-two",
        "selection": { "id": 1, "secret": "drop-me" },
        "unprojected": "never-kept",
    });
    let steps: Vec<(Value, bool, Vec<String>)> = vec![
        (json!({}), false, vec![]),
        (json!({ "unprojected": "ignored" }), false, vec![]),
        (
            json!({ "shown": "init", "selection": { "id": 1, "secret": "changed-ignored" } }),
            false,
            vec![],
        ),
        (
            json!({ "shown": "updated", "k1999": 7, "unprojected": 99 }),
            true,
            vec!["k1999".to_string(), "shown".to_string()],
        ),
        (
            json!({ "selection": { "id": 2, "secret": "still-dropped" } }),
            true,
            vec!["selection".to_string()],
        ),
        (Value::Object(indexed_patch), true, expected_batch_keys),
        (json!("non-object"), false, vec![]),
    ];

    let mut expected_map = serde_json::Map::new();
    expected_map.insert("a_first".to_string(), json!("alpha"));
    for i in 0..14 {
        expected_map.insert(format!("k{i:04}"), json!(format!("batch-{i}")));
    }
    expected_map.insert("k0042".to_string(), json!("forty-two"));
    expected_map.insert("k1999".to_string(), json!(7));
    expected_map.insert("selection".to_string(), json!({ "id": 2 }));
    expected_map.insert("shown".to_string(), json!("updated"));
    expected_map.insert(
        "z_tail".to_string(),
        json!({
            "nested": { "title": "formatted payload", "items": [1, 2, 3] },
            "pad": "p".repeat(512),
        }),
    );
    let expected_final = Value::Object(expected_map);
    let expected_sorted_keys: Vec<String> = expected_final
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();

    // Assert every mode against the independent `expected_final` oracle and
    // verify identical key insertion order and serialized JSON across all 6
    // modes and both compact and whitespace-formatted tapes.
    let mut reference_serialized: Option<String> = None;
    let mut reference_key_order: Option<Vec<String>> = None;

    for formatted in [false, true] {
        let encode = |v: &Value| -> String {
            if formatted {
                serde_json::to_string_pretty(v).unwrap()
            } else {
                v.to_string()
            }
        };

        // 0: Json(Borrowed), 1: Json(Owned), 2: Json + Tape/BorrowedTape,
        // 3: Tape + Tape, 4: Tape + BorrowedTape, 5: Tape + Json(Borrowed/Owned)
        for mode in 0..6u8 {
            let mut state = SessionState::empty();
            let initial_tape = Arc::new(OwnedJsonTape::from_string(encode(&initial)).unwrap());
            match mode {
                0 | 2 => state.init(SessionStateInput::Borrowed(&initial), &plan)?,
                1 => state.init(SessionStateInput::Owned(initial.clone()), &plan)?,
                3 | 5 => state.init(SessionStateInput::Tape(Arc::clone(&initial_tape)), &plan)?,
                4 => state.init(
                    SessionStateInput::BorrowedTape(initial_tape.as_tape()),
                    &plan,
                )?,
                _ => unreachable!(),
            }

            for (step_idx, (patch, expected_changed, expected_keys)) in steps.iter().enumerate() {
                let mut changed_keys = crate::streaming::state_ref::ChangedStateKeys::default();
                let patch_tape = Arc::new(OwnedJsonTape::from_string(encode(patch)).unwrap());
                let changed = match mode {
                    0 => state.overlay_tracking(
                        SessionStateInput::Borrowed(patch),
                        &plan,
                        &mut changed_keys,
                    )?,
                    1 => state.overlay_tracking(
                        SessionStateInput::Owned(patch.clone()),
                        &plan,
                        &mut changed_keys,
                    )?,
                    2 => {
                        if step_idx % 2 == 0 {
                            state.overlay_tracking(
                                SessionStateInput::Tape(Arc::clone(&patch_tape)),
                                &plan,
                                &mut changed_keys,
                            )?
                        } else {
                            state.overlay_tracking(
                                SessionStateInput::BorrowedTape(patch_tape.as_tape()),
                                &plan,
                                &mut changed_keys,
                            )?
                        }
                    }
                    3 => state.overlay_tracking(
                        SessionStateInput::Tape(Arc::clone(&patch_tape)),
                        &plan,
                        &mut changed_keys,
                    )?,
                    4 => state.overlay_tracking(
                        SessionStateInput::BorrowedTape(patch_tape.as_tape()),
                        &plan,
                        &mut changed_keys,
                    )?,
                    5 => {
                        if step_idx % 2 == 0 {
                            state.overlay_tracking(
                                SessionStateInput::Borrowed(patch),
                                &plan,
                                &mut changed_keys,
                            )?
                        } else {
                            state.overlay_tracking(
                                SessionStateInput::Owned(patch.clone()),
                                &plan,
                                &mut changed_keys,
                            )?
                        }
                    }
                    _ => unreachable!(),
                };
                assert_eq!(
                    changed, *expected_changed,
                    "formatted={formatted} mode={mode} step={step_idx} changed mismatch"
                );
                changed_keys.sort_keys();
                let got_keys: Vec<&str> = changed_keys.keys().iter().map(Box::as_ref).collect();
                let expected_refs: Vec<&str> = expected_keys.iter().map(String::as_str).collect();
                assert_eq!(
                    got_keys, expected_refs,
                    "formatted={formatted} mode={mode} step={step_idx} changed_keys mismatch"
                );
            }

            let view = state.view();
            let obj = view.as_state_ref().as_object().unwrap();
            let mut key_order = Vec::with_capacity(obj.len());
            obj.for_each_entry(&mut |k, _| key_order.push(k.to_string()));
            let value = view.as_state_ref().to_value();
            let serialized = serde_json::to_string(&view.as_state_ref()).unwrap();

            assert!(obj.get("unprojected").is_none());
            assert!(obj.get("unproj_00").is_none());
            assert_eq!(
                value, expected_final,
                "formatted={formatted} mode={mode} final snapshot value mismatch"
            );
            if !webui_state::serde_json_preserves_order() {
                assert_eq!(
                    key_order, expected_sorted_keys,
                    "formatted={formatted} mode={mode} sorted key order mismatch"
                );
            }

            if let Some(ref ref_order) = reference_key_order {
                assert_eq!(
                    &key_order, ref_order,
                    "formatted={formatted} mode={mode} key insertion order mismatch"
                );
                assert_eq!(
                    &serialized,
                    reference_serialized.as_ref().unwrap(),
                    "formatted={formatted} mode={mode} serialized JSON order mismatch"
                );
            } else {
                reference_key_order = Some(key_order);
                reference_serialized = Some(serialized);
            }
        }
    }

    // Verify raw-byte accounting on a large whitespace-formatted nested value
    // under a whole projected key in an indexed (~96-key) BorrowedTape patch:
    // the base exceeds the 2,048-byte rebase threshold and every visible base
    // key is present in the patch, so `should_rebase_borrowed` replaces the
    // retained base tape ONLY when `compact_raw: None` falls back to
    // `get_raw_json`.
    let large_base_val = json!({
        "shown": "a",
        "k0042": "b",
        "z_tail": { "nested": { "blob": "a".repeat(3_000) } },
    });
    let large_base = Arc::new(OwnedJsonTape::from_string(large_base_val.to_string()).unwrap());
    assert!(large_base.raw_json().len() > 2_048);

    let mut big_patch = serde_json::Map::new();
    big_patch.insert("k0042".to_string(), json!("b"));
    big_patch.insert("shown".to_string(), json!("a"));
    big_patch.insert(
        "z_tail".to_string(),
        json!({ "nested": { "blob": "x".repeat(3_000) } }),
    );
    for i in 0..93 {
        big_patch.insert(format!("unproj_{i:02}"), json!(i));
    }
    assert_eq!(big_patch.len(), 96);
    assert!(plan.prefer_incoming_scan_for_tape(big_patch.len()));
    let big_patch_val = Value::Object(big_patch);

    for formatted in [false, true] {
        let mut tape_state = SessionState::empty();
        tape_state.init(SessionStateInput::Tape(Arc::clone(&large_base)), &plan)?;
        let base_before = Arc::clone(tape_state.retained_base_tape().unwrap());
        let encoded = if formatted {
            serde_json::to_string_pretty(&big_patch_val).unwrap()
        } else {
            big_patch_val.to_string()
        };
        let patch_tape = OwnedJsonTape::from_string(encoded).unwrap();
        assert!(tape_state.overlay(SessionStateInput::BorrowedTape(patch_tape.as_tape()), &plan)?);
        let base_after = tape_state.retained_base_tape().unwrap();
        assert!(
            !Arc::ptr_eq(&base_before, base_after),
            "formatted={formatted}: changed_raw_bytes accounting must trigger BorrowedTape rebase"
        );
        assert_eq!(
            tape_state.view().as_state_ref().to_value()["z_tail"]["nested"]["blob"],
            json!("x".repeat(3_000))
        );
    }
    Ok(())
}
