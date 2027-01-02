// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Deterministic PR regression replay of all committed `fuzz/corpus/` seeds.
//!
//! Ensures every fuzz seed (and any future minimized crash reproducer checked
//! into `fuzz/corpus/<target>/`) is automatically replayed during `cargo test`
//! without requiring `cargo-fuzz` or `libfuzzer-sys` on the developer machine.

#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use webui::{emit_js_client, JsClientOptions};
use webui_codegen_js::client::compact_client_html;
use webui_css::{minify_css, CssMinifyOptions};
use webui_handler::{BoundaryMode, Protocol, SessionOptions, StreamingSession, WebUIHandler};
use webui_parser::{ComponentRegistration, HtmlParser};
use webui_protocol::{html_scan, ComponentData, WebUIProtocol};
use webui_state::{JsonTapeBuf, StateSource};

fn corpus_files(target: &str) -> Vec<Vec<u8>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("fuzz")
        .join("corpus")
        .join(target);
    let mut inputs = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                inputs.push(fs::read(&path).expect("read fuzz seed"));
            }
        }
    }
    inputs
}

#[test]
fn replay_fuzz_parser_html_corpus() {
    let seeds = corpus_files("fuzz_parser_html");
    assert!(!seeds.is_empty(), "expected parser fuzz seeds");
    for data in seeds {
        if let Ok(input) = std::str::from_utf8(&data) {
            let mut parser = HtmlParser::new();
            let _ = parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new("fuzz-card", input, None, true));
            if input.contains("<fuzz-label") {
                let _ =
                    parser
                        .component_registry_mut()
                        .register_component(ComponentRegistration::new(
                            "fuzz-label",
                            "<template w-inline>{{@size label.length}}</template>",
                            None,
                            false,
                        ));
            }
            let _ = parser.parse("index.html", input);
        }
    }
}

#[test]
fn replay_fuzz_protocol_decode_corpus() {
    use webui_protocol::compact::shards::CompactShard;
    use webui_protocol::CompactProtocol;

    let mut seeds = corpus_files("fuzz_protocol_decode");
    assert!(!seeds.is_empty(), "expected protocol_decode fuzz seeds");
    // Exercise empty, legacy v1 bytes, malformed varints, and adversarial WUP2 headers/sections.
    seeds.push(vec![]);
    seeds.push(vec![0xff, 0xff, 0xff, 0xff, 0x0f]);
    seeds.push(vec![0x0a, 0x99, 0x01, 0x00]);
    // Valid magic + wrong version (99)
    seeds.push(b"\x00WUPR002\x63\x00\x00\x00".to_vec());
    let current_header = |tail: &[u8]| {
        let mut data = webui_protocol::PROTOCOL_V2_MAGIC.to_vec();
        data.extend_from_slice(&webui_protocol::PROTOCOL_V2_VERSION.to_le_bytes());
        data.extend_from_slice(tail);
        data
    };
    // Valid magic + non-zero flags
    seeds.push(current_header(b"\x01\x00"));
    // Valid magic + duplicate section IDs (0x01 with valid 4-byte SEC_HEADER payload, then 0x01 again)
    let dup_sec = current_header(b"\x00\x00\x01\x04\x00\x00\x00\x00\x01\x04\x00\x00\x00\x00");
    let dup_err = CompactProtocol::from_bytes(&dup_sec)
        .expect_err("duplicate section IDs must fail")
        .to_string();
    assert!(
        dup_err.contains("out of order or duplicated"),
        "expected InvalidSectionOrder, got: {dup_err}"
    );
    seeds.push(dup_sec);
    // Valid magic + descending section IDs (0x07 valid empty SEC_TOKENS, then 0x01 SEC_HEADER)
    let desc_sec = current_header(b"\x00\x00\x07\x01\x00\x01\x04\x00\x00\x00\x00");
    let desc_err = CompactProtocol::from_bytes(&desc_sec)
        .expect_err("descending section IDs must fail")
        .to_string();
    assert!(
        desc_err.contains("out of order or duplicated"),
        "expected InvalidSectionOrder, got: {desc_err}"
    );
    seeds.push(desc_sec);
    // Valid magic + allocation-bomb section length (u32::MAX varint)
    seeds.push(current_header(b"\x00\x00\x01\xff\xff\xff\xff\x0f"));
    // Valid magic + invalid UTF-8 string pool in SEC_BODY_BLOCK (0x02)
    seeds.push(current_header(b"\x00\x00\x02\x06\x01\x02\xff\xfe\x00\x00"));
    for data in seeds {
        if let Ok(compact) = CompactProtocol::from_bytes(&data) {
            let _ = compact.body.message_masks();
            let _ = compact.to_ir();
        }
        let _ = webui_protocol::shards::decode_protocol_shell(&data);
        let _ = CompactShard::from_bytes(&data);
        let _ = Protocol::from_bytes(&data);
    }
}

#[test]
fn replay_fuzz_css_minify_corpus() {
    let seeds = corpus_files("fuzz_css_minify");
    assert!(!seeds.is_empty(), "expected css_minify fuzz seeds");
    let opts = CssMinifyOptions::default();
    for data in seeds {
        if let Ok(input) = std::str::from_utf8(&data) {
            let once = minify_css(input, opts);
            let twice = minify_css(&once, opts);
            let thrice = minify_css(&twice, opts);
            assert_eq!(
                twice, thrice,
                "CSS minifier failed to converge on fuzz seed"
            );
        }
    }
}

#[test]
fn replay_fuzz_json_tape_corpus() {
    let mut seeds = corpus_files("fuzz_json_tape");
    assert!(!seeds.is_empty(), "expected json_tape fuzz seeds");
    // Explicit escape-boundary, surrogate-pair, and malformed-string cases.
    for extra in [
        r#""""#,
        r#""\u0000\u007f\u0080\u07ff\u0800\uffff\ud83d\ude42""#,
        r#""prefix\"\\\/\b\f\n\r\tsuffix""#,
        r#""\ud800""#,
        r#""\udc00""#,
        r#""\ud83d\u0041""#,
        r#""\u123""#,
        r#""unterminated"#,
        r#""\n" "#,
    ] {
        seeds.push(extra.as_bytes().to_vec());
    }
    let mut buf = JsonTapeBuf::new();
    let mut scratch = String::new();
    // Protocol exercising raw event-read projection (`prepare_slot_range`,
    // `ensure_raw_object_fields`, `ensure_raw_array_indices`) on every valid
    // JSON corpus seed against structured `render_partial` and `write_json_ordered`.
    let event_proto = {
        use webui_protocol::{
            HydrationReadField, HydrationReadNode, HydrationReadPath, HydrationReadPlan,
            HydrationReadRoot, InitialStateStrategy, StateProjectionMode,
        };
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
                nodes: vec![HydrationReadNode {
                    values: vec![
                        HydrationReadPath {
                            path: vec![
                                HydrationReadField {
                                    key: "0".to_string(),
                                    array_index: None,
                                },
                                HydrationReadField {
                                    key: "a".to_string(),
                                    array_index: None,
                                },
                            ],
                            truthy: false,
                        },
                        HydrationReadPath {
                            path: vec![
                                HydrationReadField {
                                    key: "0".to_string(),
                                    array_index: Some(0),
                                },
                                HydrationReadField {
                                    key: "a".to_string(),
                                    array_index: None,
                                },
                                HydrationReadField {
                                    key: "x".to_string(),
                                    array_index: None,
                                },
                            ],
                            truthy: false,
                        },
                        HydrationReadPath {
                            path: vec![
                                HydrationReadField {
                                    key: "b".to_string(),
                                    array_index: None,
                                },
                                HydrationReadField {
                                    key: "length".to_string(),
                                    array_index: None,
                                },
                            ],
                            truthy: false,
                        },
                    ],
                    reads_event: true,
                    ..Default::default()
                }],
                has_lazy_edges: false,
            },
        );
        ir.populate_style_closures(&["index.html"]);
        Protocol::new(ir)
    };
    let ssr_handler = WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    for data in seeds {
        if let Ok(input) = std::str::from_utf8(&data) {
            let unescaped = webui_state::unescape_json_string(input);
            let into =
                webui_state::unescape_json_string_into(input, &mut scratch).map(str::to_owned);
            let counted = webui_state::decoded_json_string_len(input);
            assert_eq!(into, unescaped);
            assert_eq!(counted, unescaped.map(|s| s.len()));

            let tape_res = buf.parse(input);
            let serde_res = serde_json::from_str::<Value>(input);
            if let (Ok(tape), Ok(val)) = (tape_res, serde_res) {
                assert_eq!(
                    tape.as_state_ref().is_truthy(),
                    val.as_state_ref().is_truthy()
                );
                assert!(tape.as_state_ref().json_equals(val.as_state_ref()));
                let mut canonical = Vec::new();
                let _ = tape.root().write_tape_canonical_json(&mut canonical);

                let raw_partial = event_proto
                    .render_partial_json(input, "index.html", "/p", "")
                    .expect("raw partial projection on valid json seed");
                let raw_doc: Value = serde_json::from_str(&raw_partial).expect("raw partial json");

                let mut html = String::new();
                let mut sink = webui_handler::aot_runtime::StringSink(&mut html);
                ssr_handler
                    .render(
                        &event_proto,
                        &tape,
                        &webui_handler::RenderOptions::new("index.html", "/p"),
                        &mut sink,
                    )
                    .expect("ssr walk projection on valid json seed");
                let marker = r#"id="webui-data">"#;
                let s = html.find(marker).expect("#webui-data") + marker.len();
                let e = html[s..].find("</script>").expect("</script>") + s;
                let ssr_doc: Value = serde_json::from_str(&html[s..e]).expect("ssr bootstrap json");
                assert_eq!(raw_doc["state"], ssr_doc["state"]);
            }
        }
    }
}

#[test]
fn replay_fuzz_html_scan_corpus() {
    let seeds = corpus_files("fuzz_html_scan");
    assert!(!seeds.is_empty(), "expected html_scan fuzz seeds");
    for data in seeds {
        let _ = html_scan::find_tag_close(&data, 0);
        let _ = html_scan::find_comment_end(&data, 0);
        let _ = html_scan::find_cdata_end(&data, 0);
        for tag in ["script", "style", "textarea", "title", "xmp"] {
            let end = html_scan::find_raw_text_close(&data, 0, tag);
            assert!(end <= data.len());
        }
        if let Ok(text) = std::str::from_utf8(&data) {
            let _ = html_scan::parse_html_tag(text, 0);
        }
    }
}

#[test]
fn replay_fuzz_preload_hoist_corpus() {
    let seeds = corpus_files("fuzz_preload_hoist");
    assert!(!seeds.is_empty(), "expected preload_hoist fuzz seeds");
    let entry = r#"<!doctype html><html><head></head><body><boundary name="b"><fallback><p>wait</p></fallback>{{{payload}}}</boundary></body></html>"#;
    let mut parser = HtmlParser::new();
    parser.parse("index.html", entry).expect("parse entry");
    let proto = Arc::new(Protocol::new(WebUIProtocol::new(
        parser.into_fragment_records(),
    )));
    let handler = Arc::new(WebUIHandler::new());

    for data in seeds {
        if let Ok(raw_html) = std::str::from_utf8(&data) {
            let mut session = StreamingSession::new(
                Arc::clone(&handler),
                Arc::clone(&proto),
                SessionOptions::new("index.html", "/"),
            )
            .expect("session");
            let start = session.start(json!({})).expect("start");
            let desc = start.boundary.expect("boundary");
            session.advance().expect("defer");
            let _ = session.resume(
                desc.instance_id,
                json!({ "payload": raw_html }),
                BoundaryMode::Final,
            );
            let _ = session.advance();
        }
    }
}

#[test]
fn replay_fuzz_client_codegen_corpus() {
    let seeds = corpus_files("fuzz_client_codegen");
    assert!(!seeds.is_empty(), "expected client_codegen fuzz seeds");
    let opts = JsClientOptions::default();
    for data in seeds {
        if let Ok(template_json) = std::str::from_utf8(&data) {
            let mut components = HashMap::new();
            components.insert(
                "fuzz-box".to_owned(),
                ComponentData {
                    has_client_template: !template_json.is_empty(),
                    ..Default::default()
                },
            );
            let template_jsons = HashMap::from([("fuzz-box".to_owned(), template_json.to_owned())]);
            let proto = WebUIProtocol {
                components,
                build_id: "sha256:fuzz".to_owned(),
                ..Default::default()
            };
            if let Ok(output) = emit_js_client(&proto, &template_jsons, &opts) {
                for file in &output.files {
                    assert!(
                        !file.content.contains("eval(") && !file.content.contains("new Function"),
                        "AOT client codegen emitted forbidden dynamic code on fuzz seed"
                    );
                    assert!(
                        !file.content.to_ascii_lowercase().contains("</script"),
                        "AOT client codegen leaked raw </script breakout on fuzz seed"
                    );
                }
            }
            if let Ok(val) = serde_json::from_str::<Value>(template_json) {
                let mut htmls = Vec::new();
                if let Some(h) = val.get("h").and_then(Value::as_str) {
                    htmls.push(h);
                }
                if let Some(blocks) = val.get("b").and_then(Value::as_array) {
                    for b in blocks {
                        if let Some(h) = b.get("h").and_then(Value::as_str) {
                            htmls.push(h);
                        }
                    }
                }
                for h in htmls {
                    let once = compact_client_html(h);
                    let twice = compact_client_html(&once);
                    assert_eq!(
                        once, twice,
                        "compact_client_html failed idempotency on fuzz seed: {h}"
                    );
                }
            }
        }
    }
}
