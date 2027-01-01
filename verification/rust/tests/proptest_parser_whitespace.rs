// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property tests verifying SSR (`HtmlParser`) and compiled client template
//! (`WebUIParserPlugin`) whitespace preservation parity across preserving and
//! non-preserving elements, nested directives, and shared named `<for id>`.

#![allow(clippy::disallowed_methods)]

use proptest::prelude::*;
use webui_parser::plugin::webui::WebUIParserPlugin;
use webui_parser::plugin::ParserPluginArtifacts;
use webui_parser::{ComponentRegistration, HandlebarsParser, HtmlParser};
use webui_protocol::web_ui_fragment::Fragment;
use webui_protocol::FragmentList;

const PRESERVING_TAGS: &[&str] = &["pre", "listing", "textarea", "xmp"];
const ORDINARY_TAGS: &[&str] = &["div", "section", "article"];

fn arb_ws() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("\n"),
        Just("\r\n"),
        Just("\n  "),
        Just(" \n\t"),
        Just(" "),
        Just("\t"),
        Just(""),
    ]
}

fn arb_preserving_tag() -> impl Strategy<Value = &'static str> {
    prop::sample::select(PRESERVING_TAGS)
}

fn arb_ordinary_tag() -> impl Strategy<Value = &'static str> {
    prop::sample::select(ORDINARY_TAGS)
}

fn ssr_raw_for(records: &std::collections::HashMap<String, FragmentList>, id: &str) -> String {
    records[id]
        .fragments
        .iter()
        .filter_map(|f| match f.fragment.as_ref() {
            Some(Fragment::Raw(r)) => Some(r.value.as_str()),
            _ => None,
        })
        .collect()
}

fn compiled_json(
    html: &str,
) -> (
    std::collections::HashMap<String, FragmentList>,
    serde_json::Value,
) {
    let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new("prop-ws", html, None, true))
        .expect("register component");
    parser
        .parse("entry", "<prop-ws></prop-ws>")
        .expect("parse component");
    let ParserPluginArtifacts::ComponentTemplates(templates) =
        parser.take_plugin_artifacts().expect("plugin artifacts")
    else {
        panic!("expected component templates");
    };
    let artifact = templates
        .into_iter()
        .find(|a| a.tag_name == "prop-ws")
        .expect("prop-ws artifact");
    let meta: serde_json::Value = serde_json::from_str(&artifact.template_json)
        .expect("valid compiled template metadata JSON");
    (parser.into_fragment_records(), meta)
}

proptest! {
    #[test]
    fn localized_double_binding_after_extra_open_braces(
        extra in 3usize..24,
        word in "[a-z]{1,16}",
    ) {
        let parser = HandlebarsParser::new();
        let prefix = "{".repeat(extra);
        let binding = [r#"{{@label "a }} "#, &word, r#""}}{{tail}}"#].concat();
        let ordinary = parser.parse(&binding).expect("quoted operand and trailing binding");
        let prefixed = parser.parse(&format!("{prefix}{binding}")).expect("double-brace fallback");
        prop_assert!(matches!(prefixed[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value == prefix));
        prop_assert_eq!(&prefixed[1..], ordinary.as_slice());
    }

    #[test]
    fn localized_inline_length_counts_decoded_utf8_bytes(
        parts in prop::collection::vec(prop::sample::select(vec![
            ("x", "x"), (" ", " "), ("&amp;", "&"), ("&#233;", "é"),
            ("漢", "漢"), ("&#x1F334;", "\u{1F334}"),
        ]), 0..32),
    ) {
        let mut parser = HtmlParser::new();
        parser.component_registry_mut().register_component(ComponentRegistration::new(
            "fuzz-label", "<template w-inline>{{@size label.length}}</template>", None, false,
        )).expect("register inline fragment");
        let encoded: String = parts.iter().map(|part| part.0).collect();
        let bytes: usize = parts.iter().map(|part| part.1.len()).sum();
        parser.parse("entry", &format!(r#"<fuzz-label label="{encoded}"></fuzz-label>"#))
            .expect("expand inline label");
        let records = parser.into_fragment_records();
        let message = records["entry"].fragments.iter().find_map(|f| match &f.fragment {
            Some(Fragment::Message(m)) => Some(m),
            _ => None,
        }).expect("localized label");
        prop_assert_eq!(&message.args[0].value, &webui_protocol::i18n::MessageValue::Number(bytes.to_string()));
    }

    #[test]
    fn localized_literal_delimiters_survive_both_scanners(
        pieces in prop::collection::vec(prop::sample::select(
            vec!["abc", " ", "=", "}}", "{", "\\", "\"", "\n", "é", "漢"]
        ), 0..20),
        path in "[a-z]{1,8}",
    ) {
        let literal = pieces.concat();
        let quoted = serde_json::to_string(&literal).expect("quote operand");
        let html = format!("<p>{{{{@result text={quoted} count={path}}}}}</p>");
        let (records, meta) = compiled_json(&html);
        let mut messages = records["prop-ws"].fragments.iter().filter_map(|f| {
            if let Some(Fragment::Message(message)) = &f.fragment {
                Some(message)
            } else {
                None
            }
        });
        let message = messages.next().expect("one SSR message");
        prop_assert!(messages.next().is_none());
        prop_assert_eq!(message.paths().collect::<Vec<_>>(), [path.as_str()]);
        prop_assert_eq!(&message.args[1].value, &webui_protocol::i18n::MessageValue::Text(literal));
        prop_assert_eq!(&meta["tx"][0][1][0]["m"], &serde_json::to_value(message).expect("message"));
        prop_assert_eq!(&meta["p"], &serde_json::json!([path]));
    }

    #[test]
    fn ssr_and_client_agree_on_preserving_vs_ordinary_elements(
        pres in arb_preserving_tag(),
        ord in arb_ordinary_tag(),
        ws1 in arb_ws(),
        ws2 in arb_ws(),
        ws3 in arb_ws(),
    ) {
        // Text-only child inside preserving vs ordinary element with nested `<span>`.
        let html = format!(
            "<{ord}>{ws1}<span>a</span>{ws2}<span>b</span>{ws3}</{ord}><{pres}>{ws1}<span>a</span>{ws2}<span>b</span>{ws3}</{pres}>"
        );
        let (records, meta) = compiled_json(&html);
        let client_h = meta["h"].as_str().expect("root h");
        let ssr_raw = ssr_raw_for(&records, "prop-ws");
        // Strip declarative `<template shadowrootmode="open">...</template>` wrapper from SSR raw.
        let ssr_inner = ssr_raw
            .strip_prefix("<template shadowrootmode=\"open\">")
            .and_then(|s| s.strip_suffix("</template>"))
            .unwrap_or(&ssr_raw);
        prop_assert_eq!(client_h, ssr_inner);
    }

    #[test]
    fn ssr_and_client_agree_on_extracted_if_and_shared_named_for_under_pre(
        pres in arb_preserving_tag(),
        ws_lead in arb_ws(),
        ws_mid in arb_ws(),
        ws_tail in arb_ws(),
    ) {
        let html = format!(
            concat!(
                "<div><for id=\"shared\" each=\"x in xs\">{ws_lead}<span>{{{{x}}}}</span>{ws_mid}<b>!</b>{ws_tail}</for></div>",
                "<{pres}><if condition=\"show\">{ws_lead}<em>A</em>{ws_mid}<em>B</em>{ws_tail}</if><for id=\"shared\" each=\"x in ys\" /></{pres}>",
            ),
            pres = pres,
            ws_lead = ws_lead,
            ws_mid = ws_mid,
            ws_tail = ws_tail,
        );
        let (records, meta) = compiled_json(&html);
        let blocks = meta["b"].as_array().expect("compiled blocks");
        let root_repeats = meta["r"].as_array().expect("root repeats");
        prop_assert_eq!(root_repeats.len(), 2);

        let div_client_block = root_repeats[0][2].as_u64().expect("div block idx") as usize;
        let pre_client_block = root_repeats[1][2].as_u64().expect("pre block idx") as usize;
        let div_client_h = blocks[div_client_block]["h"].as_str().expect("div block h");
        let pre_client_h = blocks[pre_client_block]["h"].as_str().expect("pre block h");

        let ssr_loops: Vec<&str> = records["prop-ws"]
            .fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::ForLoop(r)) => Some(r.fragment_id.as_str()),
                _ => None,
            })
            .collect();
        prop_assert_eq!(ssr_loops.len(), 2);
        prop_assert_eq!(div_client_h, ssr_raw_for(&records, ssr_loops[0]));
        prop_assert_eq!(pre_client_h, ssr_raw_for(&records, ssr_loops[1]));
    }
}
