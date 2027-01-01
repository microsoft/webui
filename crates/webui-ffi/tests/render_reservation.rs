// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Calls the C ABI and installs a counting global allocator.
#![allow(unsafe_code)]
#![allow(clippy::disallowed_methods)]

//! Output-buffer reservation tests for the webui-ffi render entry points.
//!
//! These live in their own test binary because they install a global
//! allocator that counts the bytes each thread requests.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{CStr, CString};

use webui_ffi::{
    webui_handler_create, webui_handler_destroy, webui_handler_render,
    webui_handler_render_with_locale, webui_last_error, webui_locale_pack_create,
    webui_locale_pack_destroy, webui_protocol_create, webui_protocol_destroy, webui_render_bytes,
    webui_render_free, webui_render_options_t,
};
use webui_protocol::{FragmentList, WebUIFragment, WebUIProtocol};

thread_local! {
    // Per-thread, so tests running in parallel don't skew each other.
    static REQUESTED_BYTES: Cell<usize> = const { Cell::new(0) };
}

fn count_request(bytes: usize) {
    // `try_with` skips the count during thread teardown instead of panicking.
    let _ = REQUESTED_BYTES.try_with(|total| total.set(total.get().saturating_add(bytes)));
}

fn requested_bytes() -> usize {
    REQUESTED_BYTES.with(Cell::get)
}

struct CountingAllocator;

// SAFETY: Every call forwards unchanged to `System`; counting only touches a
// const-initialized thread-local `Cell`, which never allocates.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_request(layout.size());
        // SAFETY: The caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_request(layout.size());
        // SAFETY: The caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count_request(new_size);
        // SAFETY: The caller upholds `GlobalAlloc::realloc`'s contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: The caller upholds `GlobalAlloc::dealloc`'s contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

unsafe fn last_error_string() -> String {
    let ptr = webui_last_error();
    if ptr.is_null() {
        "<none>".to_string()
    } else {
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

fn build_text_protocol() -> Vec<u8> {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><body><p>"),
                WebUIFragment::signal("text", false),
                WebUIFragment::raw("</p></body></html>"),
            ],
            contains_boundary: false,
        },
    );
    WebUIProtocol::new(fragments)
        .to_bytes()
        .expect("serialize test protocol")
}

#[test]
fn warm_render_allocation_is_independent_of_unvisited_locale_slots() {
    use webui_protocol::i18n::MessageUse;
    use webui_protocol::web_ui_fragment::Fragment;
    let mut ir = WebUIProtocol::new(HashMap::from([(
        "index.html".into(),
        FragmentList {
            fragments: vec![WebUIFragment {
                fragment: Some(Fragment::Message(Box::new(MessageUse {
                    key: "title".into(),
                    ..Default::default()
                }))),
            }],
            ..Default::default()
        },
    )]));
    ir.build_id = "same".into();
    let options = webui_render_options_t {
        entry_id: c"index.html".as_ptr(),
        request_path: c"/".as_ptr(),
        nonce: std::ptr::null(),
    };
    // SAFETY: Each call borrows live, immutable handles and byte ranges.
    // The document is released before its inputs, after the final read.
    unsafe {
        let handler = webui_handler_create();
        assert!(!handler.is_null());
        let mut measure = |slots: usize| {
            // Only slot 0 is visible, but every server slot must have a real site.
            let other = (1..slots)
                .map(|slot| WebUIFragment {
                    fragment: Some(Fragment::Message(Box::new(MessageUse {
                        key: format!("label{slot}"),
                        slot: u32::try_from(slot).unwrap(),
                        args: Vec::new(),
                    }))),
                })
                .collect();
            ir.fragments.insert(
                "other".into(),
                FragmentList {
                    fragments: other,
                    ..Default::default()
                },
            );
            let bytes = ir.to_bytes().unwrap();
            let protocol = webui_protocol_create(bytes.as_ptr(), bytes.len());
            assert!(!protocol.is_null());
            let input =
                serde_json::json!({"id":"same","locale":"en","messages":vec!["Inbox";slots]})
                    .to_string();
            let pack = webui_locale_pack_create(protocol, input.as_ptr(), input.len());
            assert!(!pack.is_null());
            let mut measured = 0;
            // The allocation hint needs two completed documents before it stabilizes.
            for _ in 0..3 {
                let before = requested_bytes();
                let rendered = webui_handler_render_with_locale(
                    handler,
                    protocol,
                    pack,
                    c"{}".as_ptr(),
                    &options,
                );
                measured = requested_bytes() - before;
                let mut len = 0;
                assert!(!rendered.is_null());
                let data = webui_render_bytes(rendered, &mut len);
                assert!(!data.is_null());
                assert_eq!(std::slice::from_raw_parts(data, len), b"Inbox");
                webui_render_free(rendered);
            }
            webui_locale_pack_destroy(pack);
            webui_protocol_destroy(protocol);
            measured
        };
        let small = measure(1);
        let large = measure(10_000);
        assert_eq!(large, small);
        assert!(large < 8192, "warm render requested {large} bytes");
        webui_handler_destroy(handler);
    }
}

#[test]
fn unknown_entry_does_not_reserve_previous_render_size() {
    const LARGE_TEXT: usize = 1 << 20;
    let protocol = build_text_protocol();
    let entry = CString::new("index.html").expect("static string");
    let missing = CString::new("missing.html").expect("static string");
    let path = CString::new("/").expect("static string");
    let large_state = CString::new(format!(r#"{{"text":"{}"}}"#, "x".repeat(LARGE_TEXT)))
        .expect("state should not contain NUL");
    let small_state = CString::new(r#"{"text":"x"}"#).expect("static string");

    unsafe {
        let handler = webui_handler_create();
        let prepared = webui_protocol_create(protocol.as_ptr(), protocol.len());
        assert!(!prepared.is_null(), "{}", last_error_string());

        // Two large successes teach the protocol's capacity hint a large size.
        for _ in 0..2 {
            let result = webui_handler_render(
                handler,
                prepared,
                large_state.as_ptr(),
                entry.as_ptr(),
                path.as_ptr(),
            );
            assert!(!result.is_null(), "{}", last_error_string());
            webui_render_free(result);
        }

        // Failures don't update the hint, so every attempt would reserve it.
        for attempt in 0..3 {
            let before = requested_bytes();
            let result = webui_handler_render(
                handler,
                prepared,
                small_state.as_ptr(),
                missing.as_ptr(),
                path.as_ptr(),
            );
            let requested = requested_bytes() - before;
            assert!(result.is_null());
            let error = last_error_string();
            assert!(error.contains("missing.html"), "unexpected error: {error}");
            assert!(
                requested < LARGE_TEXT / 16,
                "missing-entry attempt {attempt} requested {requested} bytes"
            );
        }

        // A known entry still renders after the failures.
        let result = webui_handler_render(
            handler,
            prepared,
            large_state.as_ptr(),
            entry.as_ptr(),
            path.as_ptr(),
        );
        assert!(!result.is_null(), "{}", last_error_string());
        webui_render_free(result);

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}
