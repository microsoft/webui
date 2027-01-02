// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use proptest::prelude::*;
use serde_json::json;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    append_escaped_to_bytes, append_escaped_to_string, define_string_response_writer, encode_safe,
    JsonTapeBuf, Protocol, RenderOptions, WebUIHandler,
};
use webui_parser::{ComponentRegistration, HtmlParser};
use webui_protocol::{
    ComponentData, HydrationReadField, HydrationReadNode, HydrationReadPath, HydrationReadPlan,
    HydrationReadRoot, HydrationReadScope, InitialStateStrategy, StateProjectionMode,
    WebUIProtocol,
};

define_string_response_writer!(PropStringWriter, content);

fn render_path(protocol: &Protocol, path: &str) -> Result<String, String> {
    let handler = WebUIHandler::new();
    let state = json!({});
    let mut writer = PropStringWriter::with_capacity(256);
    handler
        .render(
            protocol,
            &state,
            &RenderOptions::new("index.html", path),
            &mut writer,
        )
        .map_err(|err| format!("render failed: {err}"))?;
    Ok(writer.content)
}

/// Naive byte-by-byte reference HTML escaper matching WebUI's 6-byte escape table.
fn naive_html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            '/' => out.push_str("&#x2F;"),
            _ => out.push(ch),
        }
    }
    out
}

fn arb_html_like_string() -> impl Strategy<Value = String> {
    let chunk = prop_oneof![
        Just("&"),
        Just("<"),
        Just(">"),
        Just("\""),
        Just("'"),
        Just("/"),
        Just("abcdefgh"),
        Just("0123456789"),
        Just("🦀é€"),
        Just("</script>"),
        Just("<!--wc-->"),
        Just(" "),
        Just("\r\n"),
    ];
    prop::collection::vec(chunk, 0..24).prop_map(|parts| parts.concat())
}

fn arb_segment() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9-]{0,7}"
}

fn arb_event_key_token() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(r#""a""#.to_string()),
        Just(r#""\u0061""#.to_string()),
        Just(r#""b""#.to_string()),
        Just(r#""0""#.to_string()),
        Just(r#""\u0030""#.to_string()),
        Just(r#""1""#.to_string()),
        Just(r#""2""#.to_string()),
        Just(r#""length""#.to_string()),
        Just(r#""\u006cength""#.to_string()),
        Just(r#""x""#.to_string()),
    ]
}

fn arb_raw_event_json() -> impl Strategy<Value = String> {
    let long_plain = format!(r#""{}""#, "a".repeat(1200));
    let long_escaped = format!(r#""{}""#, r#"\ud83d\ude42"#.repeat(300));
    let leaf = prop_oneof![
        Just("null".to_string()),
        Just("true".to_string()),
        Just("false".to_string()),
        Just("0".to_string()),
        Just("42".to_string()),
        Just("1e2".to_string()),
        Just("1.0".to_string()),
        Just("-0.0".to_string()),
        Just(r#""hi""#.to_string()),
        Just(r#""\ud83d\ude42""#.to_string()),
        Just(long_plain),
        Just(long_escaped),
    ];
    leaf.prop_recursive(4, 48, 6, |inner| {
        prop_oneof![
            // Array with optional extra whitespace.
            prop::collection::vec(inner.clone(), 0..5)
                .prop_map(|items| format!("[ {} ]", items.join(" , "))),
            // Object allowing duplicate keys that may switch value kinds (`{` <-> `[` <-> scalar).
            prop::collection::vec((arb_event_key_token(), inner), 0..7).prop_map(|pairs| {
                let members: Vec<String> = pairs
                    .into_iter()
                    .map(|(k, v)| format!("{k} : {v}"))
                    .collect();
                format!("{{ {} }}", members.join(" , "))
            }),
        ]
    })
}

fn arb_read_field() -> impl Strategy<Value = HydrationReadField> {
    prop_oneof![
        Just(HydrationReadField {
            key: "a".to_string(),
            array_index: None,
        }),
        Just(HydrationReadField {
            key: "b".to_string(),
            array_index: None,
        }),
        Just(HydrationReadField {
            key: "0".to_string(),
            array_index: None,
        }),
        Just(HydrationReadField {
            key: "0".to_string(),
            array_index: Some(0),
        }),
        Just(HydrationReadField {
            key: "1".to_string(),
            array_index: None,
        }),
        Just(HydrationReadField {
            key: "1".to_string(),
            array_index: Some(1),
        }),
        Just(HydrationReadField {
            key: "2".to_string(),
            array_index: Some(2),
        }),
        Just(HydrationReadField {
            key: "length".to_string(),
            array_index: None,
        }),
    ]
}

fn arb_read_path() -> impl Strategy<Value = HydrationReadPath> {
    prop::collection::vec(arb_read_field(), 0..=4).prop_map(|path| HydrationReadPath {
        path,
        truthy: false,
    })
}

fn build_event_projection_protocol(
    node0_paths: Vec<HydrationReadPath>,
    node1_paths: Vec<HydrationReadPath>,
) -> Protocol {
    let mut parser = HtmlParser::new();
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new(
            "ev-card",
            "<div>ev</div>",
            None,
            true,
        ))
        .expect("register ev-card");
    parser
        .parse(
            "index.html",
            r#"<!doctype html><html><head></head><body><route path="/p" component="ev-card" exact></route></body></html>"#,
        )
        .expect("parse entry");

    let mut nodes = vec![HydrationReadNode {
        values: node0_paths,
        scopes: if node1_paths.is_empty() {
            Vec::new()
        } else {
            vec![HydrationReadScope {
                node: 1,
                lazy_fragment: String::new(),
            }]
        },
        reads_event: true,
        ..Default::default()
    }];
    if !node1_paths.is_empty() {
        nodes.push(HydrationReadNode {
            values: node1_paths,
            scopes: vec![HydrationReadScope {
                node: 0,
                lazy_fragment: String::new(),
            }],
            reads_event: true,
            ..Default::default()
        });
    }

    let mut ir = WebUIProtocol::new(parser.into_fragment_records());
    ir.initial_state_strategy = InitialStateStrategy::Components as i32;
    ir.components.insert(
        "ev-card".to_string(),
        ComponentData {
            has_client_template: true,
            uses_shadow_dom: true,
            hydration_mode: StateProjectionMode::None as i32,
            navigation_mode: Some(StateProjectionMode::None as i32),
            ..Default::default()
        },
    );
    ir.hydration_reads.insert(
        "ev-card".to_string(),
        HydrationReadPlan {
            roots: vec![HydrationReadRoot {
                key: "msg".to_string(),
                node: 0,
                reaches_event: true,
            }],
            nodes,
            has_lazy_edges: false,
        },
    );
    ir.populate_style_closures(&["index.html"]);
    Protocol::new(ir)
}

fn extract_webui_data_state(html: &str) -> Result<serde_json::Value, String> {
    let marker = r#"id="webui-data">"#;
    let start = html
        .find(marker)
        .ok_or_else(|| format!("missing #webui-data in HTML: {html}"))?
        + marker.len();
    let end = html[start..]
        .find("</script>")
        .ok_or_else(|| format!("missing </script> after #webui-data in HTML: {html}"))?
        + start;
    let parsed: serde_json::Value =
        serde_json::from_str(&html[start..end]).map_err(|e| format!("invalid #webui-data: {e}"))?;
    Ok(parsed["state"].clone())
}

proptest! {
    #[test]
    fn prepared_programs_match_escaped_output_and_only_reference_live_operands(
        text in arb_html_like_string(),
        suffix in arb_html_like_string(),
        live in prop::collection::vec(any::<bool>(), 16),
        arg in 0usize..16,
        count in prop_oneof![Just(0u64), Just(1), Just(2), Just(11), Just(9_007_199_254_740_991), 3..1_000_000u64],
    ) {
        use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue};
        use webui_protocol::{web_ui_fragment::Fragment, FragmentList, WebUIFragment};
        let args = live.iter().enumerate().map(|(i, &read)| MessageArg {
            name: format!("a{i:02}"),
            value: if read { MessageValue::Path("count".into()) } else { MessageValue::Number("2".into()) },
        }).collect();
        let message = |slot, args| WebUIFragment {
            fragment: Some(Fragment::Message(Box::new(MessageUse {
                key: format!("label{slot}"), args, slot,
            }))),
        };
        let mut ir = WebUIProtocol { build_id: "test".into(), ..Default::default() };
        ir.fragments.insert("index.html".into(), FragmentList {
            fragments: vec![message(0, vec![]), message(1, args), message(2, vec![])],
            ..Default::default()
        });
        let protocol = Protocol::new(ir);
        let raw = json!({"id":"test", "locale":"en", "messages":[text, {
            "n":arg, "=2":["",arg,"/",arg,""], "=11":suffix,
            "=9007199254740991":"max", "one":text, "other":["<",arg,">"]
        }, suffix]}).to_string();
        let result = protocol.prepare_locale_pack(&raw);
        prop_assert_eq!(result.is_ok(), live[arg]);
        if let Ok(pack) = result {
            let mut writer = PropStringWriter::with_capacity(256);
            let options = RenderOptions::new("index.html","/").with_locale_pack(&pack);
            WebUIHandler::new().render(&protocol, &json!({"count":count}), &options, &mut writer)
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            let value = match count {
                1 => text.clone(),
                2 => "2/2".to_owned(),
                11 => suffix.clone(),
                9_007_199_254_740_991 => "max".to_owned(),
                _ => format!("<{count}>"),
            };
            prop_assert_eq!(writer.content, naive_html_escape(&format!("{text}{value}{suffix}")));
        }
    }

    #[test]
    fn swar_html_escapers_match_naive_reference(
        prefix in "[a-z]{0,5}",
        input in prop_oneof![arb_html_like_string(), "\\PC{0,128}"],
    ) {
        let expected = naive_html_escape(&input);

        let safe = encode_safe(&input);
        prop_assert_eq!(safe.as_ref(), expected.as_str());

        let mut s_out = prefix.clone();
        append_escaped_to_string(&mut s_out, &input);
        prop_assert_eq!(&s_out[prefix.len()..], expected.as_str());

        let mut b_out = prefix.as_bytes().to_vec();
        append_escaped_to_bytes(&mut b_out, &input);
        prop_assert_eq!(&b_out[prefix.len()..], expected.as_bytes());
    }

    #[test]
    fn route_specificity_and_query_allowlist_metadata_invariants(
        seg in arb_segment(),
        extra in arb_segment(),
    ) {
        let mut parser = HtmlParser::new();
        // Declare `:id` (exact) before `*rest` (both have specificity 1; declaration order
        // breaks ties), and declare literal `/items/special` (specificity 2) LAST to prove
        // higher literal specificity always overrides declaration order.
        let entry = r#"<!doctype html><html><body>
<route path="/items/:id" component="param-view" exact query="allowed"></route>
<route path="/items/*rest" component="splat-view"></route>
<route path="/items/special" component="literal-view" exact></route>
</body></html>"#;
        let components = [
            ("param-view", "<div>PARAM</div>"),
            ("splat-view", "<div>SPLAT</div>"),
            ("literal-view", "<div>LITERAL</div>"),
        ];
        for (tag, template) in components {
            if let Err(err) = parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(tag, template, None, true))
            {
                return Err(TestCaseError::fail(format!("register {tag} failed: {err}")));
            }
        }
        if let Err(err) = parser.parse("index.html", entry) {
            return Err(TestCaseError::fail(format!("parse failed: {err}")));
        }
        let mut proto = WebUIProtocol::new(parser.into_fragment_records());
        for (tag, _) in components {
            proto.components.insert(
                tag.to_string(),
                ComponentData {
                    uses_shadow_dom: true,
                    ..Default::default()
                },
            );
        }
        proto.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(proto);

        // 1. Literal route (specificity 2) beats earlier-declared :param and *splat (specificity 1).
        let lit_html = match render_path(&protocol, "/items/special") {
            Ok(h) => h,
            Err(err) => return Err(TestCaseError::fail(err)),
        };
        prop_assert!(lit_html.contains("LITERAL"), "expected literal match, got: {}", lit_html);

        // 2. Param route matches single non-"special" segment, binds `:id` in partial chain
        //    params, and emits only the declared `allowed` query allowlist (never in DOM).
        if seg != "special" {
            let path = format!("/items/{seg}");
            let param_html = match render_path(&protocol, &path) {
                Ok(h) => h,
                Err(err) => return Err(TestCaseError::fail(err)),
            };
            prop_assert!(param_html.contains("PARAM"), "expected param match, got: {}", param_html);
            prop_assert!(
                !param_html.contains("query=\"allowed\""),
                "query allowlist belongs in chain JSON, not DOM: {}",
                param_html
            );

            let partial_raw = match protocol.render_partial(json!({}), "index.html", &path, "") {
                Ok(p) => p,
                Err(err) => return Err(TestCaseError::fail(format!("render_partial failed: {err}"))),
            };
            let partial: serde_json::Value = match serde_json::from_str(&partial_raw) {
                Ok(v) => v,
                Err(err) => return Err(TestCaseError::fail(format!("invalid partial json: {err}"))),
            };
            prop_assert_eq!(partial["chain"][0]["component"].as_str(), Some("param-view"));
            prop_assert_eq!(partial["chain"][0]["params"]["id"].as_str(), Some(seg.as_str()));
            // Behavioral query filtering is enforced by webui-delivery; here we verify
            // the handler emits the declared `allowedQuery` metadata accurately in chain JSON.
            prop_assert_eq!(partial["chain"][0]["allowedQuery"].as_str(), Some("allowed"));
        }

        // 3. Multi-segment path skips exact `:id` and matches `*rest` splat with joined rest param.
        let splat_path = format!("/items/{seg}/{extra}");
        let splat_html = match render_path(&protocol, &splat_path) {
            Ok(h) => h,
            Err(err) => return Err(TestCaseError::fail(err)),
        };
        prop_assert!(splat_html.contains("SPLAT"), "expected splat match, got: {}", splat_html);
        let splat_partial_raw = match protocol.render_partial(json!({}), "index.html", &splat_path, "") {
            Ok(p) => p,
            Err(err) => return Err(TestCaseError::fail(format!("splat partial failed: {err}"))),
        };
        let splat_partial: serde_json::Value = match serde_json::from_str(&splat_partial_raw) {
            Ok(v) => v,
            Err(err) => return Err(TestCaseError::fail(format!("invalid splat partial json: {err}"))),
        };
        prop_assert_eq!(splat_partial["chain"][0]["component"].as_str(), Some("splat-view"));
        let expected_rest = format!("{seg}/{extra}");
        prop_assert_eq!(
            splat_partial["chain"][0]["params"]["rest"].as_str(),
            Some(expected_rest.as_str())
        );
    }

    #[test]
    fn raw_event_projection_matches_structured_projections_for_nested_and_dup_kind_switch_json(
        raw_val in arb_raw_event_json(),
        node0_paths in prop::collection::vec(arb_read_path(), 0..6),
        node1_paths in prop::collection::vec(arb_read_path(), 0..4),
    ) {
        let has_any_path = !node0_paths.is_empty() || !node1_paths.is_empty();
        let protocol = build_event_projection_protocol(node0_paths, node1_paths);
        let state_json = format!(r#"{{ "msg" : {raw_val} , "drop" : [1, 2, 3] }}"#);

        // 1. Raw cursor projection (`render_partial_json` -> `write_single_event_root_raw`).
        let raw_partial = protocol
            .render_partial_json(&state_json, "index.html", "/p", "")
            .map_err(|e| TestCaseError::fail(format!("render_partial_json failed: {e}")))?;
        let raw_doc: serde_json::Value = serde_json::from_str(&raw_partial)
            .map_err(|e| TestCaseError::fail(format!("invalid raw partial json: {e}: {raw_partial}")))?;

        // 2. Structured `write_json_ordered` (`Walk` over `JsonTape`) via SSR `#webui-data`.
        // Note: an empty plan (no values/repeats at all) intentionally preserves the whole
        // root on event-only partial/frozen paths (`FrozenEventRoot::is_whole`).
        if has_any_path {
            let mut tape_buf = JsonTapeBuf::new();
            let tape = tape_buf
                .parse(&state_json)
                .map_err(|e| TestCaseError::fail(format!("tape parse failed: {e}")))?;
            let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
            let mut writer = PropStringWriter::with_capacity(512);
            handler
                .render(
                    &protocol,
                    &tape,
                    &RenderOptions::new("index.html", "/p"),
                    &mut writer,
                )
                .map_err(|e| TestCaseError::fail(format!("SSR render failed: {e}")))?;
            let walk_state = extract_webui_data_state(&writer.content)
                .map_err(TestCaseError::fail)?;
            prop_assert_eq!(
                &raw_doc["state"],
                &walk_state,
                "raw vs write_json_ordered mismatch on state_json={}\nraw={}\nwalk={}",
                state_json,
                raw_partial,
                walk_state
            );
        } else {
            let parsed_state: serde_json::Value = serde_json::from_str(&state_json)
                .map_err(|e| TestCaseError::fail(format!("serde parse failed: {e}: {state_json}")))?;
            let owned_partial = protocol
                .render_partial(parsed_state, "index.html", "/p", "")
                .map_err(|e| TestCaseError::fail(format!("render_partial failed: {e}")))?;
            let owned_doc: serde_json::Value = serde_json::from_str(&owned_partial)
                .map_err(|e| TestCaseError::fail(format!("invalid owned partial json: {e}")))?;
            prop_assert_eq!(
                &raw_doc["state"],
                &owned_doc["state"],
                "empty-plan raw vs owned mismatch on state_json={}\nraw={}\nowned={}",
                state_json,
                raw_partial,
                owned_partial
            );
        }
    }
}
