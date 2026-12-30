// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property tests and malformed-metadata fuzz-seed replay for the AOT JS client
//! codegen parser, HTML scanners, layout reconstruction, and condition compiler
//! (`specs/verification.md`).

#![allow(clippy::disallowed_methods)]

use proptest::prelude::*;
use std::collections::HashMap;
use webui::{emit_js_client, JsClientOptions, WebUIProtocol};
use webui_protocol::ComponentData;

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

    /// Arbitrary HTML/SVG/MathML attribute combinations under both default and
    /// `--minify` modes must never panic, never leak raw `</script` breakouts,
    /// and never emit `eval(`.
    #[test]
    fn html5_compaction_and_minify_never_panic_or_leak_script_breakout(
        tag in prop::sample::select(vec!["div", "input", "svg", "path", "math", "textarea", "style", "a", "button"]),
        attr_val in "[a-zA-Z0-9 _./:=<>\"'`&;#\\-\\n\\t]{0,40}",
        self_closing in any::<bool>(),
        minify in any::<bool>(),
    ) {
        let close = if self_closing { " />" } else { ">hello</script></div>" };
        let html = format!("<{tag} data-v=\"{attr_val}\" disabled=\"\"{close}");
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
        if let Ok(output) = emit_js_client(&proto, &jsons, &opts) {
            for file in &output.files {
                prop_assert!(!file.content.contains("eval("));
                prop_assert!(!file.content.to_ascii_lowercase().contains("</script"));
            }
        }
    }
}
