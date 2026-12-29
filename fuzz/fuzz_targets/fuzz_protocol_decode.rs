// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use webui_handler::Protocol;
use webui_protocol::compact::shards::CompactShard;
use webui_protocol::CompactProtocol;

fuzz_target!(|data: &[u8]| {
    if let Ok(compact) = CompactProtocol::from_bytes(data) {
        let _ = compact.to_ir();
    }
    let _ = CompactShard::from_bytes(data);
    let _ = Protocol::from_protobuf(data);
});
