// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use std::sync::Arc;

use libfuzzer_sys::fuzz_target;
use serde_json::json;
use webui_handler::{BoundaryMode, Protocol, SessionOptions, StreamingSession, WebUIHandler};
use webui_parser::HtmlParser;
use webui_protocol::WebUIProtocol;

fuzz_target!(|data: &[u8]| {
    let Ok(raw_html) = std::str::from_utf8(data) else {
        return;
    };
    let entry = r#"<!doctype html><html><head></head><body><boundary name="b"><fallback><p>wait</p></fallback>{{{payload}}}</boundary></body></html>"#;
    let mut parser = HtmlParser::new();
    if parser.parse("index.html", entry).is_err() {
        return;
    }
    let proto = Arc::new(Protocol::new(WebUIProtocol::new(
        parser.into_fragment_records(),
    )));
    let handler = Arc::new(WebUIHandler::new());
    let Ok(mut session) = StreamingSession::new(handler, proto, SessionOptions::new("index.html", "/"))
    else {
        return;
    };
    let Ok(start) = session.start(json!({})) else {
        return;
    };
    let Some(desc) = start.boundary else {
        return;
    };
    // Defer out-of-order so resume exercises DPU preload hoisting over arbitrary raw HTML payloads.
    if session.advance().is_err() {
        return;
    }
    let _ = session.resume(desc.instance_id, json!({ "payload": raw_html }), BoundaryMode::Final);
    let _ = session.advance();
});
