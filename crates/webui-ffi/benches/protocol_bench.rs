// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(unsafe_code)]

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use std::collections::HashMap;
use std::ffi::CString;
use std::hint::black_box;
use webui_ffi::{
    webui_free, webui_handler_create, webui_handler_destroy, webui_handler_render,
    webui_handler_render_with_locale, webui_handler_render_with_options, webui_locale_pack_create,
    webui_locale_pack_destroy, webui_protocol_create, webui_protocol_destroy,
    webui_protocol_render_partial, webui_render_bytes, webui_render_free, webui_render_options_t,
};
use webui_protocol::{
    ComponentData, FragmentList, InitialStateStrategy, StateProjectionMode, WebUIFragment,
    WebUIProtocol,
};

fn build_protocol(component_count: usize) -> Vec<u8> {
    let mut fragments = HashMap::with_capacity(component_count + 1);
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<main>ready</main>")],
            contains_boundary: false,
        },
    );

    let mut protocol = WebUIProtocol::new(fragments);
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.reserve(component_count);
    for index in 0..component_count {
        let name = format!("bench-component-{index:04}");
        protocol.fragments.insert(
            name.clone(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>component</div>")],
                contains_boundary: false,
            },
        );
        protocol.components.insert(
            name,
            ComponentData {
                has_client_template: true,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["title".to_string(), "items".to_string()],
                ..Default::default()
            },
        );
    }
    protocol.tokens = (0..128)
        .map(|index| format!("colorBenchToken{index:03}"))
        .collect();
    protocol
        .to_bytes()
        .unwrap_or_else(|error| panic!("benchmark protocol encode failed: {error}"))
}

fn c_string(value: &str) -> CString {
    CString::new(value)
        .unwrap_or_else(|error| panic!("benchmark string contains an interior NUL: {error}"))
}

fn protocol_bench(c: &mut Criterion) {
    let state = c_string(r#"{"title":"Protocol benchmark","items":[]}"#);
    let entry = c_string("index.html");
    let path = c_string("/");
    let inventory = c_string("");

    let handler = webui_handler_create();
    assert!(!handler.is_null(), "handler creation failed");

    let mut group = c.benchmark_group("ffi_protocol_startup");
    for component_count in [100, 1_000] {
        let protocol = build_protocol(component_count);
        // SAFETY: protocol points to protocol.len() initialized bytes.
        let prepared = unsafe { webui_protocol_create(protocol.as_ptr(), protocol.len()) };
        assert!(!prepared.is_null(), "protocol preparation failed");

        group.bench_function(
            format!("full_prepare_each_render/{component_count}_components"),
            |b| {
                b.iter(|| {
                    // SAFETY: protocol points to protocol.len() initialized bytes.
                    let request_protocol =
                        unsafe { webui_protocol_create(protocol.as_ptr(), protocol.len()) };
                    assert!(!request_protocol.is_null(), "protocol preparation failed");
                    // SAFETY: All opaque and string pointers remain valid for the call.
                    let output = unsafe {
                        webui_handler_render(
                            handler,
                            request_protocol,
                            state.as_ptr(),
                            entry.as_ptr(),
                            path.as_ptr(),
                        )
                    };
                    assert!(!output.is_null(), "full render failed");
                    black_box(output);
                    // SAFETY: output was allocated by webui_handler_render.
                    unsafe { webui_render_free(output) };
                    // SAFETY: request_protocol is live and no longer borrowed.
                    unsafe { webui_protocol_destroy(request_protocol) };
                });
            },
        );
        group.bench_function(format!("full_reused/{component_count}_components"), |b| {
            b.iter(|| {
                // SAFETY: All opaque and string pointers remain valid for the call.
                let output = unsafe {
                    webui_handler_render(
                        handler,
                        prepared,
                        state.as_ptr(),
                        entry.as_ptr(),
                        path.as_ptr(),
                    )
                };
                assert!(!output.is_null(), "prepared full render failed");
                black_box(output);
                // SAFETY: output was allocated by webui_handler_render.
                unsafe { webui_render_free(output) };
            });
        });
        group.bench_function(
            format!("partial_prepare_each_render/{component_count}_components"),
            |b| {
                b.iter(|| {
                    // SAFETY: protocol points to protocol.len() initialized bytes.
                    let request_protocol =
                        unsafe { webui_protocol_create(protocol.as_ptr(), protocol.len()) };
                    assert!(!request_protocol.is_null(), "protocol preparation failed");
                    // SAFETY: All opaque and string pointers remain valid for the call.
                    let output = unsafe {
                        webui_protocol_render_partial(
                            request_protocol,
                            state.as_ptr(),
                            entry.as_ptr(),
                            path.as_ptr(),
                            inventory.as_ptr(),
                        )
                    };
                    assert!(!output.is_null(), "partial render failed");
                    black_box(output);
                    // SAFETY: output was allocated by webui_protocol_render_partial.
                    unsafe { webui_free(output) };
                    // SAFETY: request_protocol is live and no longer borrowed.
                    unsafe { webui_protocol_destroy(request_protocol) };
                });
            },
        );
        group.bench_function(
            format!("partial_reused/{component_count}_components"),
            |b| {
                b.iter(|| {
                    // SAFETY: All opaque and string pointers remain valid for the call.
                    let output = unsafe {
                        webui_protocol_render_partial(
                            prepared,
                            state.as_ptr(),
                            entry.as_ptr(),
                            path.as_ptr(),
                            inventory.as_ptr(),
                        )
                    };
                    assert!(!output.is_null(), "prepared partial render failed");
                    black_box(output);
                    // SAFETY: output was allocated by webui_protocol_render_partial.
                    unsafe { webui_free(output) };
                });
            },
        );

        // SAFETY: The prepared handle is live and its benchmark closures are complete.
        unsafe { webui_protocol_destroy(prepared) };
    }
    group.finish();

    // SAFETY: The handler is live and no benchmark closure can use it now.
    unsafe {
        webui_handler_destroy(handler);
    }
}

fn locale_fixture(slots: u32, visible: u32) -> (Vec<u8>, String, CString) {
    use webui_protocol::i18n::MessageUse;
    use webui_protocol::web_ui_fragment::Fragment;

    let mut protocol = WebUIProtocol {
        build_id: "bench".into(),
        ..Default::default()
    };
    let mut labels = Vec::with_capacity(slots as usize);
    for (name, range) in [("index.html", 0..visible), ("other", visible..slots)] {
        let mut fragments = Vec::new();
        for slot in range {
            labels.push(format!("New review request awaiting action {slot:05}"));
            fragments.push(WebUIFragment::raw("<p>"));
            fragments.push(WebUIFragment {
                fragment: Some(Fragment::Message(Box::new(MessageUse {
                    key: format!("label{slot}"),
                    args: Vec::new(),
                    slot,
                }))),
            });
            fragments.push(WebUIFragment::raw("</p>"));
        }
        protocol.fragments.insert(
            name.into(),
            FragmentList {
                fragments,
                ..Default::default()
            },
        );
    }
    let pack = serde_json::json!({"id":"bench", "locale":"en", "messages":labels}).to_string();
    let request = c_string(&format!(r#"{{"count":3,"$webui":{{"i18n":{pack}}}}}"#));
    (
        protocol
            .to_bytes()
            .unwrap_or_else(|e| panic!("locale fixture: {e}")),
        pack,
        request,
    )
}

fn prepared_locale_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("ffi_locale");
    let options = webui_render_options_t {
        entry_id: c"index.html".as_ptr(),
        request_path: c"/".as_ptr(),
        nonce: std::ptr::null(),
    };
    let state = c"{\"count\":3}";
    let handler = webui_handler_create();
    assert!(!handler.is_null());
    for (slots, visible) in [(25, 25), (13_683, 160)] {
        let (bytes, pack, complete) = locale_fixture(slots, visible);
        // SAFETY: Inputs live through all synchronous operations; each handle
        // is released once after its last borrow, including each render result.
        unsafe {
            let protocol = webui_protocol_create(bytes.as_ptr(), bytes.len());
            assert!(!protocol.is_null());
            let prepare = || {
                let locale = webui_locale_pack_create(protocol, pack.as_ptr(), pack.len());
                assert!(!locale.is_null());
                locale
            };
            let locale = prepare();
            let inline = || {
                webui_handler_render_with_options(handler, protocol, complete.as_ptr(), &options)
            };
            let prepared = || {
                webui_handler_render_with_locale(
                    handler,
                    protocol,
                    locale,
                    state.as_ptr(),
                    &options,
                )
            };
            let output = |result: *mut webui_ffi::webui_render_t| {
                assert!(!result.is_null());
                let mut len = 0;
                let ptr = webui_render_bytes(result, &mut len);
                assert!(!ptr.is_null());
                let html = std::slice::from_raw_parts(ptr, len).to_vec();
                webui_render_free(result);
                html
            };
            let expected = output(inline());
            assert!(!expected.is_empty());
            assert_eq!(output(prepared()), expected);
            group.throughput(Throughput::Bytes(pack.len() as u64));
            group.bench_function(format!("prepare/{slots}"), |b| {
                b.iter(|| webui_locale_pack_destroy(black_box(prepare())));
            });
            group.throughput(Throughput::Bytes(expected.len() as u64));
            group.bench_function(format!("inline/{slots}"), |b| {
                b.iter(|| {
                    let result = inline();
                    assert!(!result.is_null());
                    webui_render_free(black_box(result));
                });
            });
            group.bench_function(format!("prepared/{slots}"), |b| {
                b.iter(|| {
                    let result = prepared();
                    assert!(!result.is_null());
                    webui_render_free(black_box(result));
                });
            });
            webui_locale_pack_destroy(locale);
            webui_protocol_destroy(protocol);
        }
    }
    // SAFETY: All synchronous renders above have completed.
    unsafe { webui_handler_destroy(handler) };
    group.finish();
}

criterion_group!(benches, protocol_bench, prepared_locale_bench);
criterion_main!(benches);
