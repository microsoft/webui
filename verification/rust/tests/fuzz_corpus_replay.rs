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

    // Assert the committed WUSHL02 v6 seed decodes cleanly (guards against silent wire drift)
    // and exercise crafted malformed WUSHL02 v6 SEC_SHELL_META inputs through the replay loop.
    let shell_seed_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("fuzz")
        .join("corpus")
        .join("fuzz_protocol_decode")
        .join("seed_wushl02_message_masks.bin");
    let shell_seed = fs::read(&shell_seed_path).expect("read v6 shell fuzz seed");
    let decoded_seed = webui_protocol::shards::decode_protocol_shell(&shell_seed)
        .expect("committed seed_wushl02_message_masks.bin must decode as valid WUSHL02 v6 shell");
    assert!(!decoded_seed.directory.is_empty());

    // Malformed WUSHL02 v6 shells wrapped in the valid v6 catalog prefix from
    // `seed_wushl02_message_masks.bin`, replacing only section `0x11` (`SEC_SHELL_META`)
    // so every crafted payload actually reaches `decode_shell_meta` / `decode_directory_meta` /
    // `decode_packed_edges` and triggers the expected rejection.
    let catalog_prefix = {
        let mut pos = 12usize; // 8-byte magic + 2-byte version + 2-byte flags
        let mut meta_start = None;
        while pos < shell_seed.len() {
            let sec_id = shell_seed[pos];
            if sec_id == 0x11 {
                meta_start = Some(pos);
                break;
            }
            pos += 1;
            let mut sec_len = 0usize;
            let mut shift = 0u32;
            loop {
                let b = shell_seed[pos];
                pos += 1;
                sec_len |= usize::from(b & 0x7f) << shift;
                if (b & 0x80) == 0 {
                    break;
                }
                shift += 7;
            }
            pos += sec_len;
        }
        let end = meta_start.expect("v6 shell seed must contain SEC_SHELL_META (0x11)");
        shell_seed[..end].to_vec()
    };
    let wrap_shell_meta = |meta_payload: &[u8]| {
        let mut out = catalog_prefix.clone();
        out.push(0x11); // SEC_SHELL_META
        let mut n = meta_payload.len();
        loop {
            let byte = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
        out.extend_from_slice(meta_payload);
        out
    };
    // 1. Oversized dir_len allocation bomb (sflags=0, entry_slot=0, shard_len=0, dir_len=u32::MAX)
    let bad_dir_len = wrap_shell_meta(&[0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x0f]);
    let err = webui_protocol::shards::decode_protocol_shell(&bad_dir_len)
        .expect_err("oversized dir_len must fail")
        .to_string();
    assert!(
        err.contains("unexpected end of WUP2 stream"),
        "expected UnexpectedEof on oversized dir_len, got: {err}"
    );
    seeds.push(bad_dir_len);

    // 2. Unknown owner_shard (> shard_len=0)
    let bad_owner = wrap_shell_meta(&[0x00, 0x00, 0x00, 0x02, 0x00, 0x09, 0x00, 0x00, 1, 1, 0, 0]);
    let err = webui_protocol::shards::decode_protocol_shell(&bad_owner)
        .expect_err("unknown owner_shard must fail")
        .to_string();
    assert!(
        err.contains("out-of-bounds"),
        "expected OutOfBoundsId on unknown owner_shard, got: {err}"
    );
    seeds.push(bad_owner);

    // 3. Oversized edge_count allocation bomb
    let bad_edge_cnt = wrap_shell_meta(&[
        0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 1, 1, 0xff, 0xff, 0xff, 0xff, 0x0f, 0x00,
    ]);
    let err = webui_protocol::shards::decode_protocol_shell(&bad_edge_cnt)
        .expect_err("oversized edge_count must fail")
        .to_string();
    assert!(
        err.contains("unexpected end of WUP2 stream"),
        "expected UnexpectedEof on oversized edge_count, got: {err}"
    );
    seeds.push(bad_edge_cnt);

    // 4. Truncated packed edge stream (1 edge with non-outlet kind missing operand varint)
    let bad_edge_eof =
        wrap_shell_meta(&[0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 1, 1, 1, 0, 0x00]);
    let err = webui_protocol::shards::decode_protocol_shell(&bad_edge_eof)
        .expect_err("truncated packed edge must fail")
        .to_string();
    assert!(
        err.contains("unexpected end of WUP2 stream"),
        "expected UnexpectedEof on truncated packed edge, got: {err}"
    );
    seeds.push(bad_edge_eof);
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
    let seeds = corpus_files("fuzz_json_tape");
    assert!(!seeds.is_empty(), "expected json_tape fuzz seeds");
    let mut buf = JsonTapeBuf::new();
    for data in seeds {
        if let Ok(input) = std::str::from_utf8(&data) {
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
