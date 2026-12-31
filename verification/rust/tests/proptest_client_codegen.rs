// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property tests and malformed-metadata fuzz-seed replay for the AOT JS client
//! codegen parser, HTML scanners, layout reconstruction, and condition compiler
//! (`specs/verification.md`).

#![allow(clippy::disallowed_methods)]

use proptest::prelude::*;
use std::collections::HashMap;
use webui::{emit_js_client, JsClientOptions, WebUIProtocol};
use webui_codegen_js::client::compact_client_html;
use webui_protocol::{html_scan::is_void_element, ComponentData};

fn protocol_with_template_json(
    tag: &str,
    template_json: String,
) -> (WebUIProtocol, HashMap<String, String>) {
    let mut components = HashMap::new();
    components.insert(
        tag.to_owned(),
        ComponentData {
            has_client_template: !template_json.is_empty(),
            ..Default::default()
        },
    );
    let mut template_jsons = HashMap::new();
    template_jsons.insert(tag.to_owned(), template_json);
    (
        WebUIProtocol {
            components,
            build_id: "sha256:proptest".to_owned(),
            ..Default::default()
        },
        template_jsons,
    )
}

#[test]
fn malformed_metadata_fuzz_seeds_never_panic() {
    // Regression seeds covering out-of-range block_index, dp direct/descent slots,
    // blueprint length mismatches, negative nav ops, non-acyclic condition jumps,
    // self-closing non-void HTML, raw-text tags, and multi-byte UTF-8.
    let seeds = [
        "",
        "{}",
        r#"{"v":7,"h":"<div></div>"}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"dp":{"x":[1]}}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"dp":{"x":[-1]}}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[1,0],[0]]],"p":["x"],"dp":{"x":[1]}}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0],[0]],99,[1,0]]],"p":["x"]}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"r":[[0,"r",42,[1,0]]],"p":["rows"]}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"a":[["id",0,0]],"ag":[[1,0,5]],"p":["x"]}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"b":[{"h":"<li></li>","l":[3,1],"fs":3,"bp":[[0,-9],[0,1],[0],["a"],["b"],[0,1]]}]}"#,
        r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0,0,true,0,-1],[0,0,true,0,-1]],0,[1,0]]],"p":["x"],"b":[{"h":""}]}"#,
        r#"{"v":8,"h":"<div /><span></span>","l":[3,0,0],"tx":[[[2,0],[0]]],"p":["x"]}"#,
        r#"{"v":8,"h":"<textarea><b></textarea>","l":[3,0],"wp":1}"#,
        r#"{"v":8,"h":"<li><span>€ — 日本語</span></li>","l":[3,3,0]}"#,
        // Overflowing 64-bit slot order (`u64::MAX`)
        r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[1,0,18446744073709551615],[0]]],"p":["x"]}"#,
        // Self-referential conditional-only cycle (`b[0]` -> `b[0]`)
        r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0],[0]],0,[1,0]]],"p":["x"],"b":[{"h":"<span></span>","l":[3,1],"c":[[[[0],[0]],0,[1,0]]]}]}"#,
        // Out-of-range 32-bit layout shape & incomplete layout tree
        r#"{"v":8,"h":"<div></div>","l":[2147483648,0]}"#,
        r#"{"v":8,"h":"<div></div>","l":[5,0]}"#,
    ];

    let opts = JsClientOptions::default();
    for seed in seeds {
        let (proto, jsons) = protocol_with_template_json("fuzz-box", seed.to_owned());
        let _ = emit_js_client(&proto, &jsons, &opts);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OracleToken {
    Text(String),
    Comment(String),
    Cdata(String),
    StartTag {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    EndTag(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OracleNs {
    Html,
    Svg,
    Math,
}

fn oracle_decode_quot(val: &str) -> String {
    val.replace("&quot;", "\"")
}

fn oracle_is_rawtext(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("script")
        || tag.eq_ignore_ascii_case("style")
        || tag.eq_ignore_ascii_case("textarea")
        || tag.eq_ignore_ascii_case("title")
        || tag.eq_ignore_ascii_case("xmp")
}

fn oracle_child_ns(parent: OracleNs, tag: &str) -> OracleNs {
    match parent {
        OracleNs::Html if tag.eq_ignore_ascii_case("svg") => OracleNs::Svg,
        OracleNs::Html if tag.eq_ignore_ascii_case("math") => OracleNs::Math,
        OracleNs::Html => OracleNs::Html,
        OracleNs::Svg
            if tag.eq_ignore_ascii_case("foreignObject")
                || tag.eq_ignore_ascii_case("desc")
                || tag.eq_ignore_ascii_case("title") =>
        {
            OracleNs::Html
        }
        OracleNs::Svg => OracleNs::Svg,
        OracleNs::Math
            if tag.eq_ignore_ascii_case("mi")
                || tag.eq_ignore_ascii_case("mo")
                || tag.eq_ignore_ascii_case("mn")
                || tag.eq_ignore_ascii_case("ms")
                || tag.eq_ignore_ascii_case("mtext") =>
        {
            OracleNs::Html
        }
        OracleNs::Math => OracleNs::Math,
    }
}

/// Independent reference tokenizer for verifying that `compact_client_html`
/// preserves every tag name, `(attr_name, decoded_value)` pair, foreign
/// self-closing flag, comment, CDATA section, and rawtext/text span.
fn tokenize_html_for_oracle(html: &str) -> Vec<OracleToken> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut ns_stack: Vec<(String, OracleNs)> = Vec::new();
    let mut i = 0usize;

    while i < len {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            tokens.push(OracleToken::Text(html[i..].to_owned()));
            break;
        };
        if rel > 0 {
            tokens.push(OracleToken::Text(html[i..i + rel].to_owned()));
            i += rel;
        }
        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            let end = bytes[i + 4..]
                .windows(3)
                .position(|w| w == b"-->")
                .map_or(len, |p| i + 4 + p + 3);
            tokens.push(OracleToken::Comment(html[i..end].to_owned()));
            i = end;
            continue;
        }
        if i + 9 <= len
            && &bytes[i..i + 9] == b"<![CDATA["
            && ns_stack.last().is_some_and(|(_, ns)| *ns != OracleNs::Html)
        {
            let end = bytes[i + 9..]
                .windows(3)
                .position(|w| w == b"]]>")
                .map_or(len, |p| i + 9 + p + 3);
            tokens.push(OracleToken::Cdata(html[i..end].to_owned()));
            i = end;
            continue;
        }
        if i + 1 < len && bytes[i + 1] == b'/' {
            let end = bytes[i + 2..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(len, |p| i + 2 + p + 1);
            let close_name = html[i + 2..end.saturating_sub(1)].trim();
            if let Some(pos) = ns_stack
                .iter()
                .rposition(|(n, _)| n.eq_ignore_ascii_case(close_name))
            {
                ns_stack.truncate(pos);
            }
            tokens.push(OracleToken::EndTag(close_name.to_owned()));
            i = end;
            continue;
        }
        // Start tag
        let mut cur = i + 1;
        while cur < len
            && !bytes[cur].is_ascii_whitespace()
            && bytes[cur] != b'>'
            && bytes[cur] != b'/'
        {
            cur += 1;
        }
        let tag_name = &html[i + 1..cur];
        let mut attrs = Vec::new();
        let mut self_closing = false;
        while cur < len {
            while cur < len && bytes[cur].is_ascii_whitespace() {
                cur += 1;
            }
            if cur >= len {
                break;
            }
            if bytes[cur] == b'>' {
                cur += 1;
                break;
            }
            if bytes[cur] == b'/' && cur + 1 < len && bytes[cur + 1] == b'>' {
                self_closing = true;
                cur += 2;
                break;
            }
            let a_start = cur;
            while cur < len
                && !bytes[cur].is_ascii_whitespace()
                && bytes[cur] != b'='
                && bytes[cur] != b'>'
                && bytes[cur] != b'/'
            {
                cur += 1;
            }
            let a_name = html[a_start..cur].to_owned();
            while cur < len && bytes[cur].is_ascii_whitespace() {
                cur += 1;
            }
            let a_val = if cur < len && bytes[cur] == b'=' {
                cur += 1;
                while cur < len && bytes[cur].is_ascii_whitespace() {
                    cur += 1;
                }
                if cur < len && (bytes[cur] == b'"' || bytes[cur] == b'\'') {
                    let q = bytes[cur];
                    cur += 1;
                    let v_start = cur;
                    while cur < len && bytes[cur] != q {
                        cur += 1;
                    }
                    let raw = &html[v_start..cur];
                    if cur < len {
                        cur += 1;
                    }
                    oracle_decode_quot(raw)
                } else {
                    let v_start = cur;
                    while cur < len && !bytes[cur].is_ascii_whitespace() && bytes[cur] != b'>' {
                        cur += 1;
                    }
                    oracle_decode_quot(&html[v_start..cur])
                }
            } else {
                String::new()
            };
            attrs.push((a_name, a_val));
        }

        let parent_ns = ns_stack.last().map_or(OracleNs::Html, |(_, ns)| *ns);
        let child_ns = oracle_child_ns(parent_ns, tag_name);
        let in_foreign = parent_ns != OracleNs::Html || child_ns != OracleNs::Html;
        let normalized_self_closing = if !in_foreign && is_void_element(tag_name) {
            false
        } else {
            self_closing
        };
        tokens.push(OracleToken::StartTag {
            name: tag_name.to_owned(),
            attrs,
            self_closing: normalized_self_closing,
        });
        i = cur;

        let html_void = parent_ns == OracleNs::Html && is_void_element(tag_name);
        if !self_closing && !html_void {
            if parent_ns == OracleNs::Html && oracle_is_rawtext(tag_name) {
                let close_pat = format!("</{}", tag_name.to_ascii_lowercase());
                let lower = html[i..].to_ascii_lowercase();
                if let Some(pos) = lower.find(&close_pat) {
                    if pos > 0 {
                        tokens.push(OracleToken::Text(html[i..i + pos].to_owned()));
                    }
                    let end_gt = bytes[i + pos..]
                        .iter()
                        .position(|&b| b == b'>')
                        .map_or(len, |p| i + pos + p + 1);
                    tokens.push(OracleToken::EndTag(tag_name.to_owned()));
                    i = end_gt;
                } else {
                    tokens.push(OracleToken::Text(html[i..].to_owned()));
                    i = len;
                }
            } else if child_ns != parent_ns || parent_ns != OracleNs::Html {
                ns_stack.push((tag_name.to_owned(), child_ns));
            }
        }
    }
    tokens
}

#[derive(Debug, Clone)]
enum GenAttrVal {
    Bare,
    DoubleQuoted(String),
    SingleQuoted(String),
    UnquotedMixed(String, String),
}

fn gen_attr() -> impl Strategy<Value = (String, GenAttrVal)> {
    let name = prop::sample::select(vec![
        "class",
        "data-v",
        "href",
        "disabled",
        "aria-label",
        "viewBox",
        "d",
        "type",
    ])
    .prop_map(str::to_owned);
    let val = prop_oneof![
        Just(GenAttrVal::Bare),
        "[a-zA-Z0-9 _./:=<>'`&;#\\-]{0,28}".prop_map(GenAttrVal::DoubleQuoted),
        "[a-zA-Z0-9 _./:=<>\"`&;#\\-]{0,28}".prop_map(GenAttrVal::SingleQuoted),
        ("[a-zA-Z0-9]{1,6}", "[a-zA-Z0-9]{1,6}").prop_map(|(a, b)| GenAttrVal::UnquotedMixed(a, b)),
    ];
    (name, val)
}

fn render_gen_attrs(attrs: &[(String, GenAttrVal)]) -> String {
    let mut s = String::new();
    for (name, val) in attrs {
        s.push(' ');
        s.push_str(name);
        match val {
            GenAttrVal::Bare => {}
            GenAttrVal::DoubleQuoted(v) => {
                s.push_str("=\"");
                s.push_str(v);
                s.push('"');
            }
            GenAttrVal::SingleQuoted(v) => {
                s.push_str("='");
                s.push_str(v);
                s.push('\'');
            }
            GenAttrVal::UnquotedMixed(a, b) => {
                s.push('=');
                s.push_str(a);
                s.push('"');
                s.push_str(b);
                s.push_str("'c");
            }
        }
    }
    s
}

proptest! {
    /// Arbitrary UTF-8 HTML fragments inside valid v8 `template_json` must never
    /// panic, must never emit `eval(` or `new Function`, and must preserve valid
    /// UTF-8 output.
    #[test]
    fn arbitrary_html_and_layout_never_panics_or_emits_eval(
        html in "[a-zA-Z0-9 <>/=\"'\\n\\t€—🚀-]{0,120}",
        child_count in 0usize..6,
    ) {
        let mut layout = vec![(child_count << 1) | 1];
        layout.resize(1 + child_count, 0);
        let json = serde_json::json!({
            "v": 8,
            "h": html,
            "l": layout,
        }).to_string();
        let (proto, jsons) = protocol_with_template_json("prop-box", json);
        if let Ok(output) = emit_js_client(&proto, &jsons, &JsClientOptions::default()) {
            for file in &output.files {
                prop_assert!(!file.content.contains("eval("));
                prop_assert!(!file.content.contains("new Function"));
            }
        }
    }

    /// Out-of-range `dp` direct and negative descendant slots must always be
    /// rejected with `Err`, never panicking during emission.
    #[test]
    fn out_of_range_dp_slots_always_rejected(
        direct_slot in 1isize..64,
        neg_slot in -64isize..-1,
    ) {
        let json_direct = serde_json::json!({
            "v": 8,
            "h": "<div></div>",
            "l": [3, 1],
            "tx": [[[1, 0], [0]]],
            "p": ["x"],
            "dp": { "x": [direct_slot] },
        }).to_string();
        let (proto_direct, jsons_direct) = protocol_with_template_json("dp-box", json_direct);
        prop_assert!(emit_js_client(&proto_direct, &jsons_direct, &JsClientOptions::default()).is_err());

        let json_neg = serde_json::json!({
            "v": 8,
            "h": "<div></div>",
            "l": [3, 1],
            "dp": { "x": [neg_slot] },
        }).to_string();
        let (proto_neg, jsons_neg) = protocol_with_template_json("dp-box", json_neg);
        prop_assert!(emit_js_client(&proto_neg, &jsons_neg, &JsClientOptions::default()).is_err());
    }

    /// Valid HTML/SVG/MathML attribute combinations under both default and
    /// `--minify` modes must always emit `Ok`, never leak raw `</script`
    /// breakouts (in any ASCII casing), and never emit `eval(`.
    #[test]
    fn html5_compaction_and_minify_never_panic_or_leak_script_breakout(
        tag in prop::sample::select(vec!["div", "input", "svg", "path", "math", "textarea", "style", "a", "button"]),
        attrs in prop::collection::vec(gen_attr(), 0..5),
        self_closing in any::<bool>(),
        minify in any::<bool>(),
        script_case in prop::sample::select(vec!["</script>", "</SCRIPT>", "</ScRiPt>"]),
    ) {
        let attr_str = render_gen_attrs(&attrs);
        let close = if self_closing {
            " />".to_owned()
        } else {
            format!(">hello{script_case}</{tag}>")
        };
        let html = format!("<{tag}{attr_str} disabled=\"\"{close}");
        let json = serde_json::json!({
            "v": 8,
            "h": html,
            "l": [3, 0],
        }).to_string();
        let (proto, jsons) = protocol_with_template_json("compact-prop", json);
        let opts = JsClientOptions {
            minify,
            ..JsClientOptions::default()
        };
        let output = emit_js_client(&proto, &jsons, &opts)
            .expect("valid v8 template_json must emit cleanly");
        prop_assert!(!output.files.is_empty());
        for file in &output.files {
            prop_assert!(!file.content.contains("eval("));
            prop_assert!(!file.content.contains("new Function"));
            prop_assert!(!file.content.to_ascii_lowercase().contains("</script"));
        }
    }

    /// `compact_client_html` must preserve the parsed `(tag, attr_name, value)`
    /// sequence, foreign self-closing semantics, comments, foreign CDATA, and
    /// rawtext bodies verbatim, and must be strictly idempotent.
    #[test]
    fn compact_client_html_preserves_tokens_and_is_idempotent(
        html_attrs in prop::collection::vec(gen_attr(), 0..5),
        void_attrs in prop::collection::vec(gen_attr(), 0..4),
        svg_attrs in prop::collection::vec(gen_attr(), 0..4),
        math_attrs in prop::collection::vec(gen_attr(), 0..3),
        include_cdata in any::<bool>(),
        include_comment in any::<bool>(),
    ) {
        let mut html = String::new();
        if include_comment {
            html.push_str("<!-- <div class=\"commented\"> -->");
        }
        html.push_str("<div");
        html.push_str(&render_gen_attrs(&html_attrs));
        html.push('>');
        html.push_str("<input");
        html.push_str(&render_gen_attrs(&void_attrs));
        html.push_str(" /><svg><path");
        html.push_str(&render_gen_attrs(&svg_attrs));
        html.push_str(" /><foreignObject><input type=\"text\" disabled=\"\" /></foreignObject>");
        if include_cdata {
            html.push_str("<style><![CDATA[.a > .b {} /* </svg> <rect width=\"1\" /> */]]></style>");
        }
        html.push_str("<rect data-a=\"\" /></svg><math><mrow><mi");
        html.push_str(&render_gen_attrs(&math_attrs));
        html.push_str(">x</mi></mrow></math><textarea><div class=\"raw\"></div></textarea></div>");

        let once = compact_client_html(&html);
        let twice = compact_client_html(&once);
        prop_assert_eq!(once.as_ref(), twice.as_ref(), "compaction must be idempotent");
        prop_assert_eq!(
            tokenize_html_for_oracle(&html),
            tokenize_html_for_oracle(&once),
            "compaction must preserve parsed tag/attribute/CDATA/rawtext token sequence\ninput: {}\noutput: {}",
            html,
            once
        );
    }
}
