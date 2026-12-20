// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use webui_css::{minify_css, CssMinifyOptions};

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let opts = CssMinifyOptions::default();
    let once = minify_css(input, opts);
    let twice = minify_css(&once, opts);
    let thrice = minify_css(&twice, opts);
    assert_eq!(twice, thrice, "CSS minifier failed to converge");
});
