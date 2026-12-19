// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use serde_json::Value;
use webui_state::{JsonTapeBuf, StateSource};

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let mut buf = JsonTapeBuf::new();
    let tape_res = buf.parse(input);
    let serde_res = serde_json::from_str::<Value>(input);
    if let (Ok(tape), Ok(val)) = (tape_res, serde_res) {
        assert_eq!(tape.as_state_ref().is_truthy(), val.as_state_ref().is_truthy());
        assert!(tape.as_state_ref().json_equals(val.as_state_ref()));
        let mut canonical = Vec::new();
        let _ = tape.root().write_tape_canonical_json(&mut canonical);
    }
});
