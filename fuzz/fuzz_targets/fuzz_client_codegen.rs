// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use std::collections::HashMap;
use webui_codegen_js::{emit_js_client, emit_js_client_from_protobuf, JsClientOptions};
use webui_protocol::{ComponentData, WebUIProtocol};

fuzz_target!(|data: &[u8]| {
    let opts = JsClientOptions::default();
    let _ = emit_js_client_from_protobuf(data, &opts);

    if let Ok(template_json) = std::str::from_utf8(data) {
        let mut components = HashMap::new();
        components.insert(
            "fuzz-box".to_owned(),
            ComponentData {
                template_json: template_json.to_owned(),
                ..Default::default()
            },
        );
        let proto = WebUIProtocol {
            components,
            build_id: "sha256:fuzz".to_owned(),
            ..Default::default()
        };
        let _ = emit_js_client(&proto, &opts);
    }
});
