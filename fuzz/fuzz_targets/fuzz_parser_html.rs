// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use webui_parser::{ComponentRegistration, HtmlParser};

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let mut parser = HtmlParser::new();
    let _ = parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new("fuzz-card", input, None, true));
    if input.contains("<fuzz-label") {
        let _ = parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "fuzz-label",
                "<template w-inline>{{@size label.length}}</template>",
                None,
                false,
            ));
    }
    let _ = parser.parse("index.html", input);
});
