// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use webui_handler::Protocol;
use webui_protocol::WebUIProtocol;

fuzz_target!(|data: &[u8]| {
    if let Ok(proto) = WebUIProtocol::from_protobuf(data) {
        let _ = Protocol::new(proto);
    }
    let _ = Protocol::from_protobuf(data);
});
