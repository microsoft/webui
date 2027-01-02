// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property tests verifying HTML vs. foreign `<template>` inertness,
//! self-closing HTML `<template />` rejection, rawtext/RCDATA isolation,
//! and sibling element ordinal preservation across generated templates.

#![allow(clippy::disallowed_methods)]

use proptest::prelude::*;
use webui_parser::plugin::webui::WebUIParserPlugin;
use webui_parser::plugin::ParserPluginArtifacts;
use webui_parser::{ComponentRegistration, HtmlParser, ParserError};

fn compile_component(html: &str) -> Result<serde_json::Value, Option<&'static str>> {
    let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new("prop-tpl", html, None, true))
        .map_err(err_code)?;
    parser
        .parse("index.html", "<prop-tpl></prop-tpl>")
        .map_err(err_code)?;
    let artifacts = parser.take_plugin_artifacts().map_err(err_code)?;
    let ParserPluginArtifacts::ComponentTemplates(templates) = artifacts else {
        panic!("expected WebUI component templates");
    };
    let artifact = templates
        .into_iter()
        .find(|t| t.tag_name == "prop-tpl")
        .expect("prop-tpl artifact");
    Ok(serde_json::from_str(&artifact.template_json).expect("valid template json"))
}

fn err_code(err: ParserError) -> Option<&'static str> {
    match err {
        ParserError::Template(diag) => diag.error_code(),
        _ => None,
    }
}

fn arb_static_inner() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("<span>Static</span>".to_string()),
        Just("<div><template><b>Deep</b></template><i>Ok</i></div>".to_string()),
        Just("<textarea><!--note--></template><if condition=\"x\">lit</if></textarea>".to_string()),
        Just("<svg><template><path /></template></svg>".to_string()),
        Just("<p>A</p><p>B</p><p>C</p>".to_string()),
    ]
}

fn arb_dynamic_inner() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just(r#"<span class="{{cls}}">Hi</span>"#),
        Just(r#"<button ?disabled="{{flag}}">Go</button>"#),
        Just(r#"<input :value="{{val}}" />"#),
        Just(r#"<p>{{text}}</p>"#),
        Just(r#"<p>{{{rawHtml}}}</p>"#),
        Just(r#"<button @click="{onClick()}">Go</button>"#),
        Just(r#"<button @window:resize="{onResize()}">Go</button>"#),
        Just(r#"<div w-ref="{box}">Hi</div>"#),
        Just(r#"<if condition="show"><em>Hi</em></if>"#),
        Just(r#"<for each="item in items"><li>{{item}}</li></for>"#),
        Just(r#"<style media="{{m}}">p{color:red}</style>"#),
        Just(r#"<style>.a{color:{{c}}}</style>"#),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn static_inert_templates_never_shift_sibling_ordinals(
        before_count in 0usize..4,
        tpl_inners in prop::collection::vec(arb_static_inner(), 1..4),
        after_count in 0usize..3,
    ) {
        let mut html = String::from("<template><div>");
        for i in 0..before_count {
            html.push_str(&format!("<b data-b=\"{i}\"></b>"));
        }
        for inner in &tpl_inners {
            html.push_str("<template>");
            html.push_str(inner);
            html.push_str("</template>");
        }
        for i in 0..after_count {
            html.push_str(&format!("<em data-a=\"{i}\"></em>"));
        }
        html.push_str(r#"<section class="{{sibCls}}">{{sibText}}</section></div></template>"#);

        let meta = compile_component(&html).expect("static inert templates must compile");
        let expected_section_ordinal = 1 + before_count + tpl_inners.len() + after_count + 1;
        let layout_len = meta["l"].as_array().expect("layout array").len();
        prop_assert_eq!(layout_len, expected_section_ordinal + 1);
        prop_assert_eq!(meta["ag"][0][0].as_u64(), Some(expected_section_ordinal as u64));
        prop_assert_eq!(meta["tx"][0][0][0].as_u64(), Some(expected_section_ordinal as u64));
    }

    #[test]
    fn dynamic_constructs_inside_html_inert_template_always_fail_with_inert_template_binding(
        dyn_inner in arb_dynamic_inner(),
        nest_depth in 1usize..4,
        use_shadow_root in any::<bool>(),
    ) {
        let mut body = String::from("<div>");
        for _ in 0..nest_depth {
            body.push_str("<template>");
        }
        body.push_str(dyn_inner);
        for _ in 0..nest_depth {
            body.push_str("</template>");
        }
        body.push_str("</div>");
        let html = if use_shadow_root {
            format!("<template shadowrootmode=\"open\">{body}</template>")
        } else {
            format!("<template>{body}</template>")
        };
        let err = compile_component(&html).expect_err("dynamic binding in inert template must fail");
        prop_assert_eq!(err, Some("inert-template-binding"));
    }

    #[test]
    fn foreign_svg_template_children_remain_live_and_accurately_numbered(
        extra_rects in 0usize..4,
        self_closing_first in any::<bool>(),
    ) {
        let mut svg = String::from("<template><svg>");
        if self_closing_first {
            svg.push_str("<template />");
        }
        svg.push_str("<template>");
        for _ in 0..extra_rects {
            svg.push_str("<rect />");
        }
        svg.push_str(r#"<rect class="{{rcls}}" /></template><circle class="{{ccls}}" /></svg></template>"#);

        let meta = compile_component(&svg).expect("foreign <svg><template> must compile");
        let base = 1 + usize::from(self_closing_first); // svg=1, optional <template/>=2
        let rect_ord = base + 1 + extra_rects + 1;
        let circle_ord = rect_ord + 1;
        prop_assert_eq!(meta["ag"][0][0].as_u64(), Some(rect_ord as u64));
        prop_assert_eq!(meta["ag"][1][0].as_u64(), Some(circle_ord as u64));
    }

    #[test]
    fn html_self_closing_template_is_always_rejected(
        trailing in prop_oneof![
            Just(""),
            Just("<span>ok</span>"),
            Just(r#"<span class="{{x}}"></span>"#),
        ],
    ) {
        let html = format!("<template><div><template />{trailing}</div></template>");
        let err = compile_component(&html).expect_err("HTML <template /> must fail");
        prop_assert_eq!(err, Some("unclosed-html-tag"));
    }
}
