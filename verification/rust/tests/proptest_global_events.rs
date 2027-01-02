// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property tests verifying `@window:*` and `@document:*` prefix disambiguation,
//! `.capture`/`.passive` modifier validation, placement rules, and SSR/client
//! metadata parity across generated inputs.

#![allow(clippy::disallowed_methods)]

use proptest::prelude::*;
use webui_parser::plugin::webui::WebUIParserPlugin;
use webui_parser::plugin::ParserPluginArtifacts;
use webui_parser::{ComponentRegistration, HtmlParser, ParserError};

fn compile_component(
    html: &str,
    scripted: bool,
) -> Result<serde_json::Value, Option<&'static str>> {
    let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new("prop-ge", html, None, scripted))
        .map_err(err_code)?;
    parser
        .parse("index.html", "<prop-ge></prop-ge>")
        .map_err(err_code)?;
    let artifacts = parser.take_plugin_artifacts().map_err(err_code)?;
    let ParserPluginArtifacts::ComponentTemplates(templates) = artifacts else {
        panic!("expected WebUI component templates");
    };
    let artifact = templates
        .into_iter()
        .find(|t| t.tag_name == "prop-ge")
        .expect("prop-ge artifact");
    Ok(serde_json::from_str(&artifact.template_json).expect("valid template json"))
}

fn err_code(err: ParserError) -> Option<&'static str> {
    match err {
        ParserError::Template(diag) => diag.error_code(),
        _ => None,
    }
}

fn arb_dom_event() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-z][a-z0-9-]{0,12}",
        ("[a-z]{1,6}", "[a-z]{1,6}").prop_map(|(a, b)| format!("{a}:{b}")),
    ]
}

fn arb_valid_modifiers() -> impl Strategy<Value = (&'static str, u64)> {
    prop_oneof![
        Just(("", 0)),
        Just((".capture", 1)),
        Just((".passive", 2)),
        Just((".capture.passive", 3)),
        Just((".passive.capture", 3)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn exact_global_prefixes_map_to_expected_sentinels_across_placements(
        is_window in any::<bool>(),
        event in arb_dom_event(),
        (mods, expected_flags) in arb_valid_modifiers(),
        placement in 0u8..3,
    ) {
        let prefix = if is_window { "window" } else { "document" };
        let expected_target: i64 = if is_window { -3 } else { -2 };
        let attr = format!("@{prefix}:{event}{mods}=\"{{onEv(e)}}\"");
        let html = match placement {
            0 => format!("<template {attr}><div>ok</div></template>"),
            1 => format!("<if condition=\"open\" {attr}><div>ok</div></if>"),
            _ => format!("<div {attr}>ok</div>"),
        };

        let meta = compile_component(&html, true).expect("valid global event must compile");
        let section = if placement == 1 {
            &meta["b"][0]
        } else {
            &meta
        };
        let eg = section["eg"].as_array().expect("expected eg array");
        prop_assert_eq!(eg.len(), 1);
        prop_assert_eq!(eg[0][0].as_str(), Some(event.as_str()));
        prop_assert_eq!(eg[0][1][0][0].as_str(), Some("onEv"));
        prop_assert_eq!(eg[0][1][0][2].as_i64(), Some(expected_target));
        let flags = eg[0].get(2).and_then(|v| v.as_u64()).unwrap_or(0);
        prop_assert_eq!(flags, expected_flags);
        // SSR/client static HTML must never leak `@window:` or `@document:`.
        let h = section["h"].as_str().unwrap_or("");
        prop_assert!(!h.contains("@window:") && !h.contains("@document:"));
    }

    #[test]
    fn non_global_colon_prefixes_never_collide_with_global_targets(
        prefix in prop_oneof![
            Just("cart".to_string()),
            Just("windows".to_string()),
            Just("documents".to_string()),
            Just("my:window".to_string()),
            Just("app:document".to_string()),
            "[a-z]{1,6}".prop_filter("not exact window/document", |s| s != "window" && s != "document"),
        ],
        event in "[a-z][a-z0-9-]{0,10}",
        (mods, expected_flags) in arb_valid_modifiers(),
        on_root in any::<bool>(),
    ) {
        let full_event = format!("{prefix}:{event}");
        let html = if on_root {
            format!("<template @{full_event}{mods}=\"{{onCustom(e)}}\"><div>ok</div></template>")
        } else {
            format!("<button @{full_event}{mods}=\"{{onCustom(e)}}\">ok</button>")
        };
        let meta = compile_component(&html, true).expect("custom colon event must compile");
        if on_root {
            let re = meta["re"].as_array().expect("expected root re");
            prop_assert_eq!(re[0][0].as_str(), Some(full_event.as_str()));
            let flags = re[0].get(3).and_then(|v| v.as_u64()).unwrap_or(0);
            prop_assert_eq!(flags, expected_flags);
        } else {
            let eg = meta["eg"].as_array().expect("expected local eg");
            prop_assert_eq!(eg[0][0].as_str(), Some(full_event.as_str()));
            prop_assert_eq!(eg[0][1][0][2].as_i64(), Some(1));
        }
    }

    #[test]
    fn invalid_modifiers_empty_names_and_disallowed_placements_fail_with_stable_codes(
        is_window in any::<bool>(),
        bad_mod in "[a-z]{1,8}".prop_filter("not capture/passive", |s| s != "capture" && s != "passive"),
    ) {
        let prefix = if is_window { "window" } else { "document" };

        // Empty event name -> invalid-global-event
        let empty_html = format!("<template @{prefix}:=\"{{go()}}\"><div></div></template>");
        prop_assert_eq!(compile_component(&empty_html, true).unwrap_err(), Some("invalid-global-event"));

        // Unknown modifier -> invalid-event-modifier
        let bad_mod_html = format!("<if condition=\"open\" @{prefix}:resize.{bad_mod}=\"{{go()}}\"><div></div></if>");
        prop_assert_eq!(compile_component(&bad_mod_html, true).unwrap_err(), Some("invalid-event-modifier"));

        // Duplicate modifier -> invalid-event-modifier
        let dup_mod_html = format!("<template @{prefix}:resize.capture.capture=\"{{go()}}\"><div></div></template>");
        prop_assert_eq!(compile_component(&dup_mod_html, true).unwrap_err(), Some("invalid-event-modifier"));

        // Disallowed on <for> -> invalid-global-event
        let for_html = format!("<for each=\"x in xs\" @{prefix}:resize=\"{{go()}}\"><div>{{{{x}}}}</div></for>");
        prop_assert_eq!(compile_component(&for_html, true).unwrap_err(), Some("invalid-global-event"));

        // Disallowed in scriptless component -> scriptless-event-handler
        let scriptless_html = format!("<template @{prefix}:resize=\"{{go()}}\"><div></div></template>");
        prop_assert_eq!(compile_component(&scriptless_html, false).unwrap_err(), Some("scriptless-event-handler"));
    }
}
