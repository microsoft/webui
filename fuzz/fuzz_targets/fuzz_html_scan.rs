// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![no_main]

use libfuzzer_sys::fuzz_target;
use webui_protocol::html_scan;

fuzz_target!(|data: &[u8]| {
    let _ = html_scan::find_tag_close(data, 0);
    let _ = html_scan::find_comment_end(data, 0);
    let _ = html_scan::find_cdata_end(data, 0);
    for tag in ["script", "style", "textarea", "title", "xmp"] {
        let end = html_scan::find_raw_text_close(data, 0, tag);
        assert!(end <= data.len());
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = html_scan::parse_html_tag(text, 0);
    }
});
