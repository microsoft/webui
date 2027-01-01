// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use proptest::prelude::*;
use serde_json::json;
use webui_handler::{
    append_escaped_to_bytes, append_escaped_to_string, define_string_response_writer, encode_safe,
    Protocol, RenderOptions, WebUIHandler,
};
use webui_parser::{ComponentRegistration, HtmlParser};
use webui_protocol::{ComponentData, WebUIProtocol};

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
}
