// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use std::collections::HashMap;
use webui_codegen_js::{emit_client, JsClientOptions};
use webui_protocol::{ComponentData, WebUIProtocol};

fuzz_target!(|data: &[u8]| {
    let opts = JsClientOptions::default();

    if let Ok(template_json) = std::str::from_utf8(data) {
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
        let _ = emit_client(&proto, &template_jsons, &opts);
    }
});
