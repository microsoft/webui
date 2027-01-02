// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// FFI tests exercise unsafe C ABI functions.
#![allow(unsafe_code)]
#![allow(clippy::disallowed_methods)]

//! Integration tests for the webui-ffi C ABI.
//!
//! These tests call every `#[no_mangle] extern "C"` function through the
//! Rust linkage to verify correctness. The same functions are exported as
//! C symbols for Go, C#, and Python consumers.

use std::collections::HashMap;
use std::ffi::{c_void, CStr, CString};

// Re-use the crate's public C API functions directly.
// Because we added "lib" to crate-type, Rust integration tests can link
// against the rlib and call the `pub extern "C"` functions.
use webui_ffi::{
    webui_free, webui_handler_create, webui_handler_create_with_plugin, webui_handler_destroy,
    webui_handler_render, webui_handler_render_with_locale, webui_handler_render_with_options,
    webui_handler_set_nonce, webui_last_error, webui_locale_pack_create, webui_locale_pack_destroy,
    webui_protocol_create, webui_protocol_destroy, webui_protocol_render_partial,
    webui_protocol_render_partial_with_locale, webui_protocol_tokens, webui_render_bytes,
    webui_render_free, webui_render_options_t, webui_streaming_session_advance,
    webui_streaming_session_create, webui_streaming_session_create_with_locale,
    webui_streaming_session_deferred_count, webui_streaming_session_destroy,
    webui_streaming_session_resume, webui_streaming_session_resume_current,
    webui_streaming_session_start, webui_streaming_session_update, webui_streaming_step_view_t,
    WEBUI_BOUNDARY_KEY_NONE, WEBUI_BOUNDARY_KEY_NUMBER, WEBUI_BOUNDARY_KEY_STRING,
    WEBUI_BOUNDARY_MODE_FINAL, WEBUI_BOUNDARY_MODE_UPDATABLE,
};
use webui_protocol::{
    FragmentList, InitialStateStrategy, StateProjectionMode, WebUIFragment, WebUIProtocol,
    WebUiFragmentRoute,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn structural_fragment(value: &str) -> WebUIFragment {
    let mut token = String::with_capacity("}}}webui:".len() + value.len());
    token.push_str("}}}webui:");
    token.push_str(value);
    WebUIFragment::signal(token, true)
}

/// Retrieve the last error as a Rust String, or `None`.
unsafe fn last_error_string() -> Option<String> {
    let ptr = webui_last_error();
    if ptr.is_null() {
        None
    } else {
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }
}

unsafe fn prepare_protocol(bytes: &[u8]) -> *mut c_void {
    let prepared = webui_protocol_create(bytes.as_ptr(), bytes.len());
    assert!(
        !prepared.is_null(),
        "protocol preparation failed: {}",
        last_error_string().unwrap_or_else(|| "<none>".to_string())
    );
    prepared
}

unsafe fn read_protocol_tokens(bytes: &[u8]) -> String {
    let prepared = prepare_protocol(bytes);
    let ptr = webui_protocol_tokens(prepared);
    assert!(!ptr.is_null(), "protocol token extraction failed");
    let tokens = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    webui_free(ptr);
    webui_protocol_destroy(prepared);
    tokens
}

unsafe fn take_rendered_document(result: *mut c_void) -> String {
    let mut len = 0;
    // SAFETY: The caller supplies a live result, and len is writable.
    let bytes = unsafe { webui_render_bytes(result, &mut len) };
    assert!(
        !bytes.is_null(),
        "{}",
        last_error_string().unwrap_or_default()
    );
    // SAFETY: The accessor returned len readable bytes owned by result.
    let document = unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec();
    // SAFETY: The document was copied and no result borrows remain.
    unsafe { webui_render_free(result) };
    String::from_utf8(document).expect("rendered document is UTF-8")
}

#[derive(Clone, Copy)]
struct SharedRenderHandle(*mut c_void);
impl SharedRenderHandle {
    fn as_ptr(self) -> *mut c_void {
        self.0
    }
}
// SAFETY: Only live, read-only handler, protocol and locale handles are shared.
// All workers join before their owner changes or destroys a handle.
unsafe impl Send for SharedRenderHandle {}

fn localized_protocol(build_id: &str) -> Vec<u8> {
    use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue};
    use webui_protocol::web_ui_fragment::Fragment;

    let message = WebUIFragment {
        fragment: Some(Fragment::Message(Box::new(MessageUse {
            key: "greeting".into(),
            args: vec![MessageArg {
                name: "name".into(),
                value: MessageValue::Path("name".into()),
            }],
            slot: 0,
        }))),
    };
    let mut ir = WebUIProtocol::new(HashMap::from([(
        "index.html".into(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                structural_fragment("head_start"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body>"),
                WebUIFragment::boundary(0, "index.html", "greeting", None),
                WebUIFragment::raw("<p>"),
                message,
                WebUIFragment::raw("</p>"),
                WebUIFragment::boundary_end(0),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: true,
        },
    )]));
    ir.build_id = build_id.into();
    ir.to_bytes().unwrap()
}

#[test]
fn locale_pack_concurrent_renders_keep_wording_and_request_metadata_separate() {
    let bytes = localized_protocol("same");
    // SAFETY: All pointers are live for each call. Scoped workers join before destruction.
    unsafe {
        let handler = SharedRenderHandle(webui_handler_create());
        let protocol = SharedRenderHandle(prepare_protocol(&bytes));
        let make_pack = |tag, text| {
            let input =
                format!(r#"{{"id":"same","locale":"{tag}","messages":[["{text} ",0,"!"]]}}"#);
            let pack = webui_locale_pack_create(protocol.as_ptr(), input.as_ptr(), input.len());
            assert!(!pack.is_null(), "{:?}", last_error_string());
            SharedRenderHandle(pack)
        };
        let en = make_pack("en", "Hello");
        let fr = make_pack("fr", "Bonjour");
        std::thread::scope(|scope| {
            for (pack, text) in [(en, "Hello"), (fr, "Bonjour"), (en, "Hello")] {
                scope.spawn(move || {
                    let options = webui_render_options_t {
                        entry_id: c"index.html".as_ptr(),
                        request_path: c"/".as_ptr(),
                        nonce: c"request-nonce".as_ptr(),
                    };
                    let data = c"{\"name\":\"<&>\",\"$webui\":{\"bodyEnd\":\"<!--end-->\"}}";
                    let doc = webui_handler_render_with_locale(
                        handler.as_ptr(),
                        protocol.as_ptr(),
                        pack.as_ptr(),
                        data.as_ptr(),
                        &options,
                    );
                    assert!(!doc.is_null(), "{:?}", last_error_string());
                    let html = take_rendered_document(doc);
                    assert!(
                        html.contains(&format!("<p>{text} &lt;&amp;&gt;!</p>")),
                        "{html}"
                    );
                    assert!(
                        html.contains("request-nonce") && html.contains("<!--end-->"),
                        "{html}"
                    );
                    let partial = webui_protocol_render_partial_with_locale(
                        protocol.as_ptr(),
                        pack.as_ptr(),
                        data.as_ptr(),
                        &options,
                        c"".as_ptr(),
                    );
                    assert!(!partial.is_null(), "{:?}", last_error_string());
                    let json = CStr::from_ptr(partial).to_str().unwrap();
                    assert!(!json.contains(text) && !json.contains("$webui"));
                    webui_free(partial);
                });
            }
        });
        webui_locale_pack_destroy(en.as_ptr());
        webui_locale_pack_destroy(fr.as_ptr());
        webui_protocol_destroy(protocol.as_ptr());
        webui_handler_destroy(handler.as_ptr());
    }
}

#[test]
fn locale_pack_stream_and_result_outlive_their_input_handles() {
    let bytes = localized_protocol("build");
    let input = br#"{"id":"build","locale":"en","messages":[["Hi ",0,"!"]]}"#;
    // SAFETY: The result owns its bytes and the session owns all references after creation.
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&bytes);
        let pack = webui_locale_pack_create(protocol, input.as_ptr(), input.len());
        assert!(!pack.is_null());
        let options = webui_render_options_t {
            entry_id: c"index.html".as_ptr(),
            request_path: c"/".as_ptr(),
            nonce: std::ptr::null(),
        };
        let result = webui_handler_render_with_locale(
            handler,
            protocol,
            pack,
            c"{\"name\":\"Ada\"}".as_ptr(),
            &options,
        );
        assert!(!result.is_null());
        let session = webui_streaming_session_create_with_locale(
            handler,
            protocol,
            pack,
            options.entry_id,
            options.request_path,
        );
        assert!(!session.is_null());
        webui_locale_pack_destroy(pack);
        webui_handler_destroy(handler);
        webui_protocol_destroy(protocol);
        assert!(take_rendered_document(result).contains("<p>Hi Ada!</p>"));
        let mut step = empty_step_view();
        assert!(webui_streaming_session_start(
            session,
            c"{}".as_ptr(),
            &mut step
        ));
        assert!(step.has_boundary);
        let boundary = step.boundary_instance_id;
        let patch = c"{\"name\":\"Max\",\"$webui\":{\"i18n\":{\"id\":\"stale\"}}}";
        assert!(!webui_streaming_session_resume(
            session,
            boundary,
            patch.as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step
        ));
        assert!(last_error_string().unwrap().contains("$webui.i18n"));
        assert!(webui_streaming_session_resume(
            session,
            boundary,
            c"{\"name\":\"Max\"}".as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step
        ));
        assert!(step_bytes(&step).contains("<p>Hi Max!</p>"));
        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(step.done);
        webui_streaming_session_destroy(session);
    }
}

#[test]
fn locale_pack_rejects_invalid_bytes_handles_conflicts_and_build_mismatches() {
    use std::ptr::{null, null_mut};
    let input = br#"{"id":"build","locale":"en","messages":[["Hi ",0,"!"]]}"#;
    // SAFETY: Invalid inputs use the API's checked NULL and size cases. All other
    // pointers reference live handles or readable arrays of the declared length.
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&localized_protocol("build"));
        let other = prepare_protocol(&localized_protocol("other"));
        assert!(webui_locale_pack_create(null(), input.as_ptr(), input.len()).is_null());
        assert!(webui_locale_pack_create(protocol, null(), input.len()).is_null());
        assert!(webui_locale_pack_create(protocol, input.as_ptr(), usize::MAX).is_null());
        for bytes in [b"".as_slice(), b"\xff", b"{", b"{}", b"null"] {
            assert!(webui_locale_pack_create(protocol, bytes.as_ptr(), bytes.len()).is_null());
            assert!(last_error_string().is_some());
        }
        assert!(webui_locale_pack_create(other, input.as_ptr(), input.len()).is_null());
        let pack = webui_locale_pack_create(protocol, input.as_ptr(), input.len());
        assert!(!pack.is_null());
        assert!(webui_last_error().is_null());
        let options = webui_render_options_t {
            entry_id: c"index.html".as_ptr(),
            request_path: c"/".as_ptr(),
            nonce: null(),
        };
        for (p, locale) in [(other, pack), (protocol, null_mut())] {
            assert!(
                webui_handler_render_with_locale(handler, p, locale, c"{}".as_ptr(), &options)
                    .is_null()
            );
            assert!(last_error_string().is_some());
            assert!(webui_protocol_render_partial_with_locale(
                p,
                locale,
                c"{}".as_ptr(),
                &options,
                c"".as_ptr()
            )
            .is_null());
            assert!(webui_streaming_session_create_with_locale(
                handler,
                p,
                locale,
                options.entry_id,
                options.request_path
            )
            .is_null());
        }
        let duplicate = c"{\"$webui\":{\"i18n\":null}}";
        assert!(
            webui_handler_render_with_options(handler, protocol, c"{}".as_ptr(), &options)
                .is_null()
        );
        assert!(last_error_string()
            .unwrap()
            .contains("prepared server locale"));
        assert!(webui_protocol_render_partial(
            protocol,
            c"{}".as_ptr(),
            options.entry_id,
            options.request_path,
            c"".as_ptr()
        )
        .is_null());
        assert!(webui_streaming_session_create(
            handler,
            protocol,
            options.entry_id,
            options.request_path
        )
        .is_null());
        assert!(webui_handler_render_with_locale(
            handler,
            protocol,
            pack,
            duplicate.as_ptr(),
            &options
        )
        .is_null());
        assert!(last_error_string().unwrap().contains("$webui.i18n"));
        assert!(
            webui_handler_render_with_locale(handler, protocol, pack, c"{}".as_ptr(), null())
                .is_null()
        );
        webui_locale_pack_destroy(null_mut());
        webui_locale_pack_destroy(pack);
        webui_protocol_destroy(other);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

// ---------------------------------------------------------------------------
// Tests: handler lifecycle
// ---------------------------------------------------------------------------

#[test]
fn handler_create_and_destroy() {
    unsafe {
        let handler = webui_handler_create();
        assert!(!handler.is_null());
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_destroy_null_is_safe() {
    unsafe {
        webui_handler_destroy(std::ptr::null_mut()); // should not crash
    }
}

#[test]
fn handler_render_null_args_returns_null() {
    unsafe {
        let handler = webui_handler_create();
        let c_json = CString::new("{}").expect("static string");

        let c_entry = CString::new("index.html").expect("static string");
        let c_request_path = CString::new("/").expect("static string");
        // null protocol data
        let ptr = webui_handler_render(
            handler,
            std::ptr::null(),
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_request_path.as_ptr(),
        );
        assert!(ptr.is_null());
        assert!(last_error_string().is_some());

        webui_handler_destroy(handler);
    }
}

#[test]
fn render_partial_returns_templates_inventory_and_chain() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::component("mp-app")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "mp-app".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::component("mp-category-nav"),
                WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/search/:category".to_string(),
                    fragment_id: "mp-search-page".to_string(),
                    exact: true,
                    keep_alive: false,
                    ..Default::default()
                }),
                WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/product/:handle".to_string(),
                    fragment_id: "mp-product-page".to_string(),
                    exact: true,
                    keep_alive: false,
                    ..Default::default()
                }),
            ],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "mp-category-nav".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<nav></nav>")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "mp-search-page".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::component("mp-product-grid")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "mp-product-grid".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<grid></grid>")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "mp-product-page".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::component("mp-product-detail")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "mp-product-detail".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<detail></detail>")],
            contains_boundary: false,
        },
    );

    let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol
        .components
        .entry("mp-app".to_string())
        .or_default()
        .template = "<f-template id=app></f-template>".to_string();
    protocol
        .components
        .entry("mp-search-page".to_string())
        .or_default()
        .template = "<f-template id=search></f-template>".to_string();
    let search_page = protocol
        .components
        .entry("mp-search-page".to_string())
        .or_default();
    search_page.hydration_mode = StateProjectionMode::Keys as i32;
    search_page.hydration_keys = vec!["query".to_string()];
    search_page.navigation_mode = Some(StateProjectionMode::Keys as i32);
    search_page.navigation_keys = vec!["query".to_string()];
    protocol
        .components
        .entry("mp-product-grid".to_string())
        .or_default()
        .template = "<f-template id=grid></f-template>".to_string();
    protocol
        .components
        .entry("mp-category-nav".to_string())
        .or_default()
        .template = "<f-template id=nav></f-template>".to_string();

    let protocol_bytes = protocol
        .to_bytes()
        .expect("protocol should serialize for ffi test");

    unsafe {
        let c_entry = CString::new("index.html").expect("static string");
        let c_state = CString::new(r#"{"query":"shirts"}"#).expect("static string");
        let c_request_path = CString::new("/search/shirts").expect("static string");
        let c_inventory = CString::new("").expect("static string");
        let prepared = prepare_protocol(&protocol_bytes);

        let ptr = webui_protocol_render_partial(
            prepared,
            c_state.as_ptr(),
            c_entry.as_ptr(),
            c_request_path.as_ptr(),
            c_inventory.as_ptr(),
        );
        assert!(
            !ptr.is_null(),
            "webui_protocol_render_partial returned NULL: {}",
            last_error_string().unwrap_or_else(|| "<none>".to_string())
        );

        let json = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        webui_free(ptr);
        webui_protocol_destroy(prepared);

        let value: serde_json::Value =
            serde_json::from_str(&json).expect("ffi response should be valid json");

        // State is at top level (caller adds it), not per-entry in chain
        assert!(
            value.get("state").is_some(),
            "partial response should contain top-level 'state' field"
        );
        assert!(value["state"].is_object(), "state should be an object");
        assert_eq!(
            value["state"]["query"].as_str(),
            Some("shirts"),
            "state should contain the passed-in data"
        );

        // Legacy FAST templates (`<f-template>`) are still emitted in `templates`,
        // while interpreted component template `inventory` is no longer emitted.
        assert!(
            value["templates"].is_object(),
            "FAST legacy templates should still be returned as an object"
        );
        assert!(
            value.get("inventory").is_none(),
            "AOT-only partial response must not contain 'inventory' field"
        );
        assert!(
            value.get("componentStyles").is_some(),
            "partial response should contain 'componentStyles' field"
        );

        assert!(
            value.get("path").is_some(),
            "partial response should contain 'path' field"
        );
        assert_eq!(
            value["path"].as_str(),
            Some("/search/shirts"),
            "path should match the request path"
        );

        assert!(
            value.get("chain").is_some(),
            "partial response should contain 'chain' field"
        );
        assert!(value["chain"].is_array(), "chain should be an array");
        let chain = value["chain"].as_array().expect("chain should be an array");
        assert!(!chain.is_empty(), "chain should contain at least one entry");

        // Verify chain entry structure
        let first = &chain[0];
        assert!(
            first.get("component").is_some(),
            "chain entry should have 'component' field"
        );
        assert!(
            first.get("path").is_some(),
            "chain entry should have 'path' field"
        );
    }
}

// ---------------------------------------------------------------------------
// Tests: webui_free
// ---------------------------------------------------------------------------

#[test]
fn free_string_null_is_safe() {
    unsafe {
        webui_free(std::ptr::null_mut()); // should not crash
    }
}

// ---------------------------------------------------------------------------
// Tests: webui_protocol_tokens
// ---------------------------------------------------------------------------

#[test]
fn protocol_tokens_empty_vec_returns_empty_string() {
    // Include a fragment to exercise encoding a renderable protocol.
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<p>hello</p>")],
            contains_boundary: false,
        },
    );
    let protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
    let bytes = protocol.to_bytes().expect("serialize");
    assert!(!bytes.is_empty(), "WUP2 encoding should be non-empty");

    unsafe {
        assert_eq!(read_protocol_tokens(&bytes), "");
    }
}

#[test]
fn protocol_tokens_single_token() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<p>hello</p>")],
            contains_boundary: false,
        },
    );
    let protocol = WebUIProtocol::with_tokens(fragments, vec!["colorBrandBackground".to_string()]);
    let bytes = protocol.to_bytes().expect("serialize");

    unsafe {
        assert_eq!(read_protocol_tokens(&bytes), "colorBrandBackground");
    }
}

#[test]
fn protocol_tokens_multiple_tokens_newline_delimited() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<p>hello</p>")],
            contains_boundary: false,
        },
    );
    let protocol = WebUIProtocol::with_tokens(
        fragments,
        vec![
            "colorBrandBackground".to_string(),
            "fontSizeBase300".to_string(),
            "spacingHorizontalM".to_string(),
        ],
    );
    let bytes = protocol.to_bytes().expect("serialize");

    unsafe {
        let result = read_protocol_tokens(&bytes);
        assert_eq!(
            result,
            "colorBrandBackground\nfontSizeBase300\nspacingHorizontalM"
        );
    }
}

// ---------------------------------------------------------------------------
// Tests: webui_handler_set_nonce
// ---------------------------------------------------------------------------

/// Build a minimal protocol that will produce a `<script>` tag when rendered.
/// Includes head_end (for nonce meta) and body_end (for consolidated script)
/// signals. Requires a plugin-enabled handler to trigger the body_end path.
fn build_protocol_with_body_end() -> Vec<u8> {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body>"),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: false,
        },
    );
    let protocol = WebUIProtocol {
        fragments,
        ..Default::default()
    };
    protocol.to_bytes().expect("serialize test protocol")
}

/// The reserved `$webui` state channel must work end-to-end through the
/// existing `webui_handler_render` symbol: hosts get boundary injection with
/// no new per-string C API, and the reserved key never leaks into the
/// hydration payload.
#[test]
fn state_inject_channel_needs_no_new_render_symbol() {
    let proto_bytes = build_protocol_with_body_end();

    unsafe {
        let handler = webui_handler_create();
        let prepared = prepare_protocol(&proto_bytes);

        let c_json = CString::new(
            r#"{"$webui":{"headEnd":"<meta name='he'>","bodyEnd":"<script>be</script>"}}"#,
        )
        .expect("static string");
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        let ptr = webui_handler_render(
            handler,
            prepared,
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_path.as_ptr(),
        );
        assert!(
            !ptr.is_null(),
            "render returned NULL: {}",
            last_error_string().unwrap_or_else(|| "<none>".to_string())
        );
        let result = take_rendered_document(ptr);

        let head_end = result.find("<meta name='he'>").expect("headEnd missing");
        let head_close = result.find("</head>").expect("</head> missing");
        let body_end = result.find("<script>be</script>").expect("bodyEnd missing");
        let body_close = result.find("</body>").expect("</body> missing");
        assert!(head_end < head_close, "headEnd misplaced:\n{result}");
        assert!(body_end < body_close, "bodyEnd misplaced:\n{result}");
        assert!(
            !result.contains("$webui"),
            "reserved key must never reach the hydration payload:\n{result}"
        );

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

/// A malformed `$webui` value is inert rather than an error, and the
/// reserved key is still stripped from the hydration payload.
#[test]
fn malformed_state_inject_is_inert() {
    let proto_bytes = build_protocol_with_body_end();

    unsafe {
        let handler = webui_handler_create();
        let prepared = prepare_protocol(&proto_bytes);

        let c_json = CString::new(r#"{"$webui":"not-an-object"}"#).expect("static string");
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        let ptr = webui_handler_render(
            handler,
            prepared,
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_path.as_ptr(),
        );
        assert!(!ptr.is_null());
        let result = take_rendered_document(ptr);

        assert!(!result.contains("not-an-object"), "got:\n{result}");
        assert!(!result.contains("$webui"), "got:\n{result}");

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_set_nonce_applies_to_render() {
    let proto_bytes = build_protocol_with_body_end();

    unsafe {
        let plugin_id = CString::new("webui").expect("static string");
        let handler = webui_handler_create_with_plugin(plugin_id.as_ptr());
        let prepared = prepare_protocol(&proto_bytes);

        // Set a nonce
        let nonce_val = CString::new("Ep7tTOr+HyRkByAPXxZ9ag==").expect("static string");
        webui_handler_set_nonce(handler, nonce_val.as_ptr());

        let c_json = CString::new("{}").expect("static string");
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        let ptr = webui_handler_render(
            handler,
            prepared,
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_path.as_ptr(),
        );
        assert!(
            !ptr.is_null(),
            "render returned NULL: {}",
            last_error_string().unwrap_or_else(|| "<none>".to_string())
        );

        let result = take_rendered_document(ptr);

        // Verify the script tag has the nonce attribute
        assert!(
            result.contains(r#"nonce="Ep7tTOr+HyRkByAPXxZ9ag==""#),
            "rendered HTML should contain nonce attribute on <script>, got:\n{result}"
        );

        // Verify the meta tag is emitted for the client router
        assert!(
            result.contains(r#"<meta name="webui-nonce" content="Ep7tTOr+HyRkByAPXxZ9ag==""#),
            "rendered HTML should contain nonce meta tag, got:\n{result}"
        );

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_render_request_nonce_overrides_without_changing_shared_configuration() {
    let mut protocol =
        WebUIProtocol::from_bytes(&build_protocol_with_body_end()).expect("test protocol");
    protocol.module_preloads = vec!["/app.js".to_owned()];
    let bytes = protocol.to_bytes().expect("serialize protocol");
    // SAFETY: All handles and C strings remain live through each call and are
    // released exactly once after rendering.
    unsafe {
        let plugin = CString::new("webui").expect("plugin");
        let handler = webui_handler_create_with_plugin(plugin.as_ptr());
        let prepared = prepare_protocol(&bytes);
        let configured = CString::new("configured-nonce").expect("nonce");
        webui_handler_set_nonce(handler, configured.as_ptr());
        let data = CString::new("{}").expect("state");
        let entry = CString::new("index.html").expect("entry");
        let path = CString::new("/").expect("path");
        for nonce in ["first-response", "second-response", "", "configured-nonce"] {
            let nonce_c = CString::new(nonce).expect("nonce");
            let options = webui_render_options_t {
                entry_id: entry.as_ptr(),
                request_path: path.as_ptr(),
                nonce: if nonce == "configured-nonce" {
                    std::ptr::null()
                } else {
                    nonce_c.as_ptr()
                },
            };
            let result =
                webui_handler_render_with_options(handler, prepared, data.as_ptr(), &options);
            assert!(!result.is_null(), "{:?}", last_error_string());
            let html = take_rendered_document(result);
            if nonce.is_empty() {
                assert!(!html.contains("nonce="), "{html}");
                assert!(!html.contains("webui-nonce"), "{html}");
            } else {
                assert!(
                    html.contains(&format!(
                        r#"<link rel="modulepreload" href="/app.js" nonce="{nonce}">"#
                    )),
                    "{html}"
                );
                assert!(
                    html.contains(&format!(r#"<meta name="webui-nonce" content="{nonce}">"#)),
                    "{html}"
                );
            }
        }
        let legacy = webui_handler_render(
            handler,
            prepared,
            data.as_ptr(),
            entry.as_ptr(),
            path.as_ptr(),
        );
        assert!(!legacy.is_null());
        assert!(take_rendered_document(legacy).contains(r#"nonce="configured-nonce""#));
        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_render_request_options_reject_nulls_and_invalid_nonce_utf8() {
    let bytes = build_protocol_with_body_end();
    // SAFETY: All non-null handles and strings are live and correctly terminated.
    unsafe {
        let handler = webui_handler_create();
        let prepared = prepare_protocol(&bytes);
        let data = CString::new("{}").expect("state");
        let entry = CString::new("index.html").expect("entry");
        let path = CString::new("/").expect("path");
        assert!(webui_handler_render_with_options(
            handler,
            prepared,
            data.as_ptr(),
            std::ptr::null(),
        )
        .is_null());
        assert!(last_error_string().is_some());
        let bad_nonce = [0xff_u8, 0];
        let mut options = webui_render_options_t {
            entry_id: entry.as_ptr(),
            request_path: path.as_ptr(),
            nonce: bad_nonce.as_ptr().cast(),
        };
        assert!(
            webui_handler_render_with_options(handler, prepared, data.as_ptr(), &options).is_null()
        );
        assert!(last_error_string()
            .expect("diagnostic")
            .contains("UTF-8 in nonce"));
        options.nonce = std::ptr::null();
        options.entry_id = std::ptr::null();
        assert!(
            webui_handler_render_with_options(handler, prepared, data.as_ptr(), &options).is_null()
        );
        assert!(last_error_string()
            .expect("diagnostic")
            .contains("entry_id"));
        options.entry_id = entry.as_ptr();
        options.request_path = std::ptr::null();
        assert!(
            webui_handler_render_with_options(handler, prepared, data.as_ptr(), &options).is_null()
        );
        assert!(last_error_string()
            .expect("diagnostic")
            .contains("request_path"));
        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_render_without_nonce_has_no_nonce_attribute() {
    let proto_bytes = build_protocol_with_body_end();

    unsafe {
        let plugin_id = CString::new("webui").expect("static string");
        let handler = webui_handler_create_with_plugin(plugin_id.as_ptr());
        let prepared = prepare_protocol(&proto_bytes);

        let c_json = CString::new("{}").expect("static string");
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        let ptr = webui_handler_render(
            handler,
            prepared,
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_path.as_ptr(),
        );
        assert!(
            !ptr.is_null(),
            "render returned NULL: {}",
            last_error_string().unwrap_or_else(|| "<none>".to_string())
        );

        let result = take_rendered_document(ptr);

        // Script tag should NOT have a nonce attribute
        assert!(
            !result.contains("nonce="),
            "rendered HTML without set_nonce should not have nonce attribute, got:\n{result}"
        );

        // No meta nonce tag either
        assert!(
            !result.contains("webui-nonce"),
            "rendered HTML without set_nonce should not have nonce meta, got:\n{result}"
        );

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_set_nonce_null_clears_nonce() {
    let proto_bytes = build_protocol_with_body_end();

    unsafe {
        let plugin_id = CString::new("webui").expect("static string");
        let handler = webui_handler_create_with_plugin(plugin_id.as_ptr());
        let prepared = prepare_protocol(&proto_bytes);

        // Set a nonce
        let nonce_val = CString::new("test-nonce-123").expect("static string");
        webui_handler_set_nonce(handler, nonce_val.as_ptr());

        // Clear it by passing NULL
        webui_handler_set_nonce(handler, std::ptr::null());

        let c_json = CString::new("{}").expect("static string");
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        let ptr = webui_handler_render(
            handler,
            prepared,
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_path.as_ptr(),
        );
        assert!(!ptr.is_null());

        let result = take_rendered_document(ptr);

        // Nonce should be cleared — no nonce in output
        assert!(
            !result.contains("nonce="),
            "after clearing nonce with NULL, output should not contain nonce, got:\n{result}"
        );

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_set_nonce_null_handler_sets_error() {
    unsafe {
        let nonce_val = CString::new("some-nonce").expect("static string");
        webui_handler_set_nonce(std::ptr::null_mut(), nonce_val.as_ptr());

        let err = last_error_string();
        assert!(err.is_some(), "should set error for null handler_ptr");
        assert!(err.unwrap().contains("null"), "error should mention null");
    }
}

#[test]
fn protocol_tokens_preserves_order_and_duplicates() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<p>hello</p>")],
            contains_boundary: false,
        },
    );
    let protocol = WebUIProtocol::with_tokens(
        fragments,
        vec!["zeta".to_string(), "alpha".to_string(), "zeta".to_string()],
    );
    let bytes = protocol.to_bytes().expect("serialize");

    unsafe {
        assert_eq!(read_protocol_tokens(&bytes), "zeta\nalpha\nzeta");
    }
}

#[test]
fn protocol_tokens_null_handle_returns_null() {
    unsafe {
        let ptr = webui_protocol_tokens(std::ptr::null());
        assert!(ptr.is_null());
        let err = last_error_string().expect("error should be set for null input");
        assert!(
            err.contains("null"),
            "error should mention null, got: {err}"
        );
    }
}

#[test]
fn protocol_tokens_empty_wup2_returns_empty_string_and_zero_length_fails_cleanly() {
    // A non-null pointer with len 0 lacks the 12-byte WUP2 magic header and must fail cleanly.
    let dummy: u8 = 0;
    unsafe {
        let rejected = webui_protocol_create(&dummy as *const u8, 0);
        assert!(rejected.is_null(), "zero-length bytes lack WUP2 header");
        let err = last_error_string().expect("error should be set for zero-length input");
        assert!(
            err.contains("WUP2") || err.contains("webui build"),
            "expected actionable WUP2 rebuild error, got: {err}"
        );
    }

    // A valid empty WUP2 protocol has zero tokens and returns an empty string.
    let empty_bytes = WebUIProtocol::default()
        .to_bytes()
        .expect("encode empty WUP2 protocol");
    unsafe {
        let prepared = webui_protocol_create(empty_bytes.as_ptr(), empty_bytes.len());
        assert!(!prepared.is_null());
        let ptr = webui_protocol_tokens(prepared);
        assert!(
            !ptr.is_null(),
            "empty WUP2 protocol should succeed, not return null"
        );
        let result = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        assert_eq!(result, "");
        webui_free(ptr);
        webui_protocol_destroy(prepared);
    }
}

#[test]
fn protocol_create_invalid_wup2_returns_null() {
    let garbage: &[u8] = &[0xFF, 0xFE, 0xFD];
    unsafe {
        let prepared = webui_protocol_create(garbage.as_ptr(), garbage.len());
        assert!(prepared.is_null());
        let err = last_error_string().expect("error should be set for invalid WUP2 bytes");
        assert!(
            err.contains("failed to decode WUP2 protocol"),
            "error should identify the expected protocol format, got: {err}"
        );
    }
}

// ---------------------------------------------------------------------------
// Tests: projected hydration state through the C ABI render path
// ---------------------------------------------------------------------------

/// Like [`build_protocol_with_body_end`] but attaches a reachable authored
/// component hydration keys, so the emitted state is projected to that set.
fn build_protocol_with_hydration_keys(hydration_keys: &[&str]) -> Vec<u8> {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body>"),
                WebUIFragment::component("client-card"),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "client-card".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<p>client</p>")],
            contains_boundary: false,
        },
    );
    let mut protocol = WebUIProtocol::new(fragments);
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    protocol.components.insert(
        "client-card".to_string(),
        webui_protocol::ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: hydration_keys
                .iter()
                .map(|key| (*key).to_string())
                .collect(),
            ..Default::default()
        },
    );
    protocol.to_bytes().expect("serialize test protocol")
}

#[test]
fn handler_render_projects_state_to_component_hydration_keys() {
    let proto_bytes = build_protocol_with_hydration_keys(&["kept"]);

    unsafe {
        let plugin_id = CString::new("webui").expect("static string");
        let handler = webui_handler_create_with_plugin(plugin_id.as_ptr());
        let prepared = prepare_protocol(&proto_bytes);

        let c_json =
            CString::new(r#"{"kept":"KEPT_VALUE_FFI","dropped":"DROPPED_VALUE_FFI"}"#).unwrap();
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        let ptr = webui_handler_render(
            handler,
            prepared,
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_path.as_ptr(),
        );
        assert!(
            !ptr.is_null(),
            "render returned NULL: {}",
            last_error_string().unwrap_or_else(|| "<none>".to_string())
        );

        let result = take_rendered_document(ptr);
        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);

        // Only the hydratable key reaches the bootstrap state block...
        assert!(
            result.contains(r#""kept":"KEPT_VALUE_FFI""#),
            "hydratable key missing from bootstrap state:\n{result}"
        );
        // ...the non-hydratable key is projected out entirely.
        assert!(
            !result.contains("DROPPED_VALUE_FFI"),
            "server-only value leaked into render:\n{result}"
        );
        assert!(
            !result.contains("dropped"),
            "server-only key name leaked into render:\n{result}"
        );
    }
}

#[test]
fn handler_render_emits_module_preloads_through_the_c_abi() {
    // The compiler resolves hrefs and puts the finished list in the protocol,
    // so every host gets boundary-aware preloading with no host-side code.
    // This asserts that claim across the FFI boundary, order intact.
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body>"),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: false,
        },
    );
    let mut protocol = WebUIProtocol::new(fragments);
    protocol.module_preloads = vec!["/chunk-big.js".to_string(), "/chunk-small.js".to_string()];
    let proto_bytes = protocol.to_bytes().expect("serialize test protocol");

    unsafe {
        let plugin_id = CString::new("webui").expect("static string");
        let handler = webui_handler_create_with_plugin(plugin_id.as_ptr());
        let prepared = prepare_protocol(&proto_bytes);

        let c_json = CString::new("{}").expect("static string");
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        let ptr = webui_handler_render(
            handler,
            prepared,
            c_json.as_ptr(),
            c_entry.as_ptr(),
            c_path.as_ptr(),
        );
        assert!(
            !ptr.is_null(),
            "render returned NULL: {}",
            last_error_string().unwrap_or_else(|| "<none>".to_string())
        );

        let result = take_rendered_document(ptr);
        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);

        let head_end = result.find("</head>").expect("</head> missing");
        assert!(
            result[..head_end].contains(
                r#"<link rel="modulepreload" href="/chunk-big.js"><link rel="modulepreload" href="/chunk-small.js">"#
            ),
            "module preloads missing or reordered in <head>:\n{result}"
        );
    }
}

#[test]
fn protocol_supports_repeated_full_renders() {
    let proto_bytes = build_protocol_with_hydration_keys(&["kept"]);

    unsafe {
        let plugin_id = CString::new("webui").expect("static string");
        let handler = webui_handler_create_with_plugin(plugin_id.as_ptr());
        let prepared = webui_protocol_create(proto_bytes.as_ptr(), proto_bytes.len());
        assert!(
            !prepared.is_null(),
            "protocol preparation failed: {}",
            last_error_string().unwrap_or_else(|| "<none>".to_string())
        );

        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");
        for expected in ["FIRST_LOADED", "SECOND_LOADED"] {
            let state = CString::new(format!(r#"{{"kept":"{expected}","dropped":"SECRET"}}"#))
                .expect("state should not contain NUL");
            let ptr = webui_handler_render(
                handler,
                prepared,
                state.as_ptr(),
                c_entry.as_ptr(),
                c_path.as_ptr(),
            );
            assert!(
                !ptr.is_null(),
                "prepared render failed: {}",
                last_error_string().unwrap_or_else(|| "<none>".to_string())
            );
            let rendered = take_rendered_document(ptr);
            assert!(rendered.contains(expected));
            assert!(!rendered.contains("SECRET"));
        }

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_render_preserves_exact_bytes_as_output_size_changes() {
    let proto_bytes = WebUIProtocol::new(HashMap::from([(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::signal("kept", false)],
            contains_boundary: false,
        },
    )]))
    .to_bytes()
    .expect("serialize test protocol");

    unsafe {
        let handler = webui_handler_create();
        let prepared = prepare_protocol(&proto_bytes);
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        // Each render reserves its buffer from recent render sizes, so
        // shrinking and regrowing output must still produce identical bytes.
        for payload_len in [64 * 1024, 16, 64 * 1024, 0] {
            let payload = "é".repeat(payload_len);
            let state = CString::new(format!(r#"{{"kept":"{payload}"}}"#))
                .expect("state should not contain NUL");

            let result = webui_handler_render(
                handler,
                prepared,
                state.as_ptr(),
                c_entry.as_ptr(),
                c_path.as_ptr(),
            );
            assert!(
                !result.is_null(),
                "render_result failed: {}",
                last_error_string().unwrap_or_else(|| "<none>".to_string())
            );
            assert!(webui_render_bytes(result, std::ptr::null_mut()).is_null());
            let mut out_len = 0usize;
            let bytes = webui_render_bytes(result, &mut out_len);
            assert!(!bytes.is_null());
            let owned = std::slice::from_raw_parts(bytes, out_len).to_vec();
            webui_render_free(result);

            assert_eq!(owned, payload.as_bytes());
        }

        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);
    }
}

#[test]
fn handler_render_result_preserves_nul_and_outlives_its_inputs() {
    let proto_bytes = WebUIProtocol::new(HashMap::from([(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::signal("text", false)],
            contains_boundary: false,
        },
    )]))
    .to_bytes()
    .expect("serialize test protocol");

    // SAFETY: All input pointers stay live through render; the result owns its bytes.
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let state = CString::new(r#"{"text":"é\u0000after"}"#).unwrap();
        let entry = CString::new("index.html").unwrap();
        let path = CString::new("/").unwrap();
        let result = webui_handler_render(
            handler,
            protocol,
            state.as_ptr(),
            entry.as_ptr(),
            path.as_ptr(),
        );
        assert!(!result.is_null());
        let mut len = 0;
        let bytes = webui_render_bytes(result, &mut len);
        assert!(!bytes.is_null());
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
        assert_eq!(
            std::slice::from_raw_parts(bytes, len),
            "é\0after".as_bytes()
        );
        assert_eq!(take_rendered_document(result), "é\0after");
    }
}

#[test]
fn render_result_rejects_null_arguments() {
    unsafe {
        let handler = webui_handler_create();
        let proto_bytes = build_protocol_with_body_end();
        let protocol = prepare_protocol(&proto_bytes);
        let c_json = CString::new("{}").expect("static string");
        let c_entry = CString::new("index.html").expect("static string");
        let c_path = CString::new("/").expect("static string");

        for (handler, protocol, state, entry, path) in [
            (
                std::ptr::null_mut(),
                protocol,
                c_json.as_ptr(),
                c_entry.as_ptr(),
                c_path.as_ptr(),
            ),
            (
                handler,
                std::ptr::null_mut(),
                c_json.as_ptr(),
                c_entry.as_ptr(),
                c_path.as_ptr(),
            ),
            (
                handler,
                protocol,
                std::ptr::null(),
                c_entry.as_ptr(),
                c_path.as_ptr(),
            ),
            (
                handler,
                protocol,
                c_json.as_ptr(),
                std::ptr::null(),
                c_path.as_ptr(),
            ),
            (
                handler,
                protocol,
                c_json.as_ptr(),
                c_entry.as_ptr(),
                std::ptr::null(),
            ),
        ] {
            let result = webui_handler_render(handler, protocol, state, entry, path);
            assert!(result.is_null());
            assert!(last_error_string().is_some());
        }

        let invalid_utf8 = [0xffu8, 0];
        let invalid_state = CString::new("NOT JSON").unwrap();
        for state in [invalid_utf8.as_ptr().cast(), invalid_state.as_ptr()] {
            assert!(webui_handler_render(
                handler,
                protocol,
                state,
                c_entry.as_ptr(),
                c_path.as_ptr()
            )
            .is_null());
            assert!(last_error_string().is_some());
        }

        let mut out_len = 7usize;
        assert!(webui_render_bytes(std::ptr::null(), &mut out_len).is_null());
        assert!(last_error_string().is_some());
        assert_eq!(out_len, 7);

        webui_render_free(std::ptr::null_mut());
        assert!(last_error_string().is_none());

        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn protocol_exposes_tokens() {
    let protocol = WebUIProtocol::with_tokens(
        HashMap::new(),
        vec!["alpha".to_string(), "beta".to_string()],
    );
    let bytes = protocol.to_bytes().expect("serialize protocol");

    unsafe {
        let prepared = webui_protocol_create(bytes.as_ptr(), bytes.len());
        assert!(!prepared.is_null());

        let ptr = webui_protocol_tokens(prepared);
        assert!(!ptr.is_null());
        let tokens = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        webui_free(ptr);
        webui_protocol_destroy(prepared);

        assert_eq!(tokens, "alpha\nbeta");
    }
}

#[test]
fn protocol_destroy_null_is_safe() {
    unsafe {
        webui_protocol_destroy(std::ptr::null_mut());
    }
}

// ---------------------------------------------------------------------------
// Tests: host-driven streaming sessions
// ---------------------------------------------------------------------------

/// Build two static sibling declarations with string and number keys.
fn build_streaming_protocol() -> Vec<u8> {
    let fragments = HashMap::from([(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<!DOCTYPE html><html><head>"),
                structural_fragment("head_start"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body>"),
                structural_fragment("body_start"),
                WebUIFragment::boundary(
                    41,
                    "index.html",
                    "string-row",
                    Some("string_key".to_string()),
                ),
                WebUIFragment::raw("<p id=\"first\">"),
                WebUIFragment::signal("first_label", false),
                WebUIFragment::raw("/"),
                WebUIFragment::signal("count", false),
                WebUIFragment::raw("</p>"),
                WebUIFragment::boundary_end(41),
                WebUIFragment::raw("<p id=\"between\">between-boundaries</p>"),
                WebUIFragment::boundary(
                    42,
                    "index.html",
                    "number-row",
                    Some("number_key".to_string()),
                ),
                WebUIFragment::raw("<p id=\"second\">"),
                WebUIFragment::signal("second_label", false),
                WebUIFragment::raw("</p>"),
                WebUIFragment::boundary_end(42),
                WebUIFragment::raw("<p id=\"tail\">tail-after-boundaries</p>"),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: true,
        },
    )]);
    WebUIProtocol::new(fragments)
        .to_bytes()
        .expect("streaming protocol must serialize")
}

fn build_unkeyed_streaming_protocol() -> Vec<u8> {
    let fragments = HashMap::from([(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<html><head>"),
                structural_fragment("head_start"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body>"),
                structural_fragment("body_start"),
                WebUIFragment::boundary(9, "index.html", "plain", None),
                WebUIFragment::raw("<p>plain</p>"),
                WebUIFragment::boundary_end(9),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: true,
        },
    )]);
    WebUIProtocol::new(fragments)
        .to_bytes()
        .expect("unkeyed streaming protocol must serialize")
}

fn build_boundary_free_protocol() -> Vec<u8> {
    WebUIProtocol::new(HashMap::from([(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<!DOCTYPE html><html><head>"),
                structural_fragment("head_start"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body>"),
                structural_fragment("body_start"),
                WebUIFragment::raw("<p>complete</p>"),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: false,
        },
    )]))
    .to_bytes()
    .expect("boundary-free protocol must serialize")
}

fn empty_step_view() -> webui_streaming_step_view_t {
    webui_streaming_step_view_t {
        bytes: std::ptr::null(),
        bytes_len: 0,
        boundary_owner: std::ptr::null(),
        boundary_owner_len: 0,
        boundary_name: std::ptr::null(),
        boundary_name_len: 0,
        boundary_key_string: std::ptr::null(),
        boundary_key_string_len: 0,
        boundary_key_number: 0.0,
        boundary_instance_id: 0,
        boundary_declaration_id: 0,
        boundary_key_type: WEBUI_BOUNDARY_KEY_NONE,
        done: false,
        has_boundary: false,
        boundary_deferrable: false,
    }
}

unsafe fn borrowed_bytes_string(ptr: *const u8, len: usize) -> String {
    if len == 0 {
        return String::new();
    }
    assert!(!ptr.is_null(), "non-empty borrowed slice had null pointer");
    String::from_utf8(std::slice::from_raw_parts(ptr, len).to_vec())
        .expect("borrowed bytes must be UTF-8")
}

unsafe fn borrowed_c_str_len(ptr: *const std::os::raw::c_char, len: usize) -> String {
    borrowed_bytes_string(ptr.cast::<u8>(), len)
}

unsafe fn step_bytes(step: &webui_streaming_step_view_t) -> String {
    borrowed_bytes_string(step.bytes, step.bytes_len)
}

unsafe fn open_streaming_session(handler: *mut c_void, protocol: *mut c_void) -> *mut c_void {
    let entry = CString::new("index.html").unwrap();
    let path = CString::new("/").unwrap();
    let session = webui_streaming_session_create(handler, protocol, entry.as_ptr(), path.as_ptr());
    assert!(
        !session.is_null(),
        "session creation failed: {}",
        last_error_string().unwrap_or_else(|| "<none>".to_string())
    );
    session
}

#[test]
fn streaming_session_discovers_typed_boundaries_resumes_updates_advances_and_completes() {
    let proto_bytes = build_streaming_protocol();
    unsafe {
        let handler = webui_handler_create_with_plugin(CString::new("webui").unwrap().as_ptr());
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);
        let state = CString::new(
            r#"{"string_key":"alpha\u0000omega","number_key":7,"first_label":"first","second_label":"second","count":1}"#,
        )
        .unwrap();

        let mut step = empty_step_view();
        assert!(webui_streaming_session_start(
            session,
            state.as_ptr(),
            &mut step
        ));
        assert!(!step.done);
        assert!(last_error_string().is_none());
        assert!(step.has_boundary);
        let first_id = step.boundary_instance_id;
        assert_eq!(first_id, 0);
        assert_eq!(step.boundary_declaration_id, 41);
        assert_eq!(step.boundary_key_type, WEBUI_BOUNDARY_KEY_STRING);
        assert_eq!(
            borrowed_c_str_len(step.boundary_owner, step.boundary_owner_len),
            "index.html"
        );
        assert_eq!(
            borrowed_c_str_len(step.boundary_name, step.boundary_name_len),
            "string-row"
        );
        assert_eq!(
            borrowed_c_str_len(step.boundary_key_string, step.boundary_key_string_len),
            "alpha\0omega"
        );

        let mut document = step_bytes(&step);
        assert!(!document.contains("id=\"first\""), "start step: {document}");

        assert!(webui_streaming_session_resume(
            session,
            first_id,
            state.as_ptr(),
            WEBUI_BOUNDARY_MODE_UPDATABLE,
            &mut step,
        ));
        assert!(!step.done);
        assert!(!step.has_boundary);
        assert!(last_error_string().is_none());
        let first_bytes = step_bytes(&step);
        assert!(
            first_bytes.contains("id=\"first\""),
            "resume step: {first_bytes}"
        );
        assert!(
            first_bytes.contains("first/1"),
            "resume step: {first_bytes}"
        );
        assert!(
            !first_bytes.contains("between-boundaries"),
            "resume included parent bytes: {first_bytes}"
        );
        assert!(
            !first_bytes.contains("id=\"second\""),
            "resume included the next occurrence: {first_bytes}"
        );
        assert!(
            !first_bytes.contains("tail-after-boundaries"),
            "resume included document tail: {first_bytes}"
        );
        document.push_str(&first_bytes);

        let patch = CString::new(r#"{"count":2}"#).unwrap();
        let mut untouched_ptr: *const u8 = std::ptr::null();
        let mut untouched_len = usize::MAX;
        assert!(!webui_streaming_session_update(
            session,
            first_id,
            std::ptr::null(),
            &mut untouched_ptr,
            &mut untouched_len
        ));
        assert_eq!(untouched_len, usize::MAX);
        assert!(last_error_string()
            .unwrap_or_default()
            .contains("patch_json"));
        assert!(!webui_streaming_session_update(
            session,
            first_id,
            patch.as_ptr(),
            &mut untouched_ptr,
            std::ptr::null_mut()
        ));
        assert!(last_error_string().unwrap_or_default().contains("out_len"));

        let mut update_ptr: *const u8 = std::ptr::null();
        let mut update_len = usize::MAX;
        assert!(webui_streaming_session_update(
            session,
            first_id,
            patch.as_ptr(),
            &mut update_ptr,
            &mut update_len
        ));
        let update = borrowed_bytes_string(update_ptr, update_len);
        assert!(update.contains(r#""count":2"#), "update: {update}");
        document.push_str(&update);

        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(!step.done);
        assert!(step.has_boundary);
        assert!(last_error_string().is_none());
        let between_bytes = step_bytes(&step);
        assert!(
            between_bytes.contains("between-boundaries"),
            "advance step: {between_bytes}"
        );
        assert!(
            !between_bytes.contains("id=\"second\""),
            "advance included pending occurrence: {between_bytes}"
        );
        assert!(
            !between_bytes.contains("tail-after-boundaries"),
            "advance included document tail: {between_bytes}"
        );
        document.push_str(&between_bytes);

        let second_id = step.boundary_instance_id;
        assert_eq!(second_id, 1);
        assert_eq!(step.boundary_declaration_id, 42);
        assert_eq!(step.boundary_key_type, WEBUI_BOUNDARY_KEY_NUMBER);
        assert_eq!(
            borrowed_c_str_len(step.boundary_name, step.boundary_name_len),
            "number-row"
        );
        assert_eq!(step.boundary_key_number, 7.0);

        assert!(webui_streaming_session_resume(
            session,
            second_id,
            state.as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        assert!(!step.done);
        assert!(!step.has_boundary);
        let second_bytes = step_bytes(&step);
        assert!(
            second_bytes.contains("id=\"second\""),
            "resume step: {second_bytes}"
        );
        assert!(
            second_bytes.contains("second"),
            "resume step: {second_bytes}"
        );
        assert!(
            !second_bytes.contains("tail-after-boundaries"),
            "resume included document tail: {second_bytes}"
        );
        assert!(
            !second_bytes.contains("</html>"),
            "resume completed the document: {second_bytes}"
        );
        document.push_str(&second_bytes);

        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(step.done);
        assert!(!step.has_boundary);
        assert!(last_error_string().is_none());
        let tail_bytes = step_bytes(&step);
        assert!(
            tail_bytes.contains("tail-after-boundaries"),
            "final advance step: {tail_bytes}"
        );
        assert!(
            tail_bytes.contains("</html>"),
            "final advance step: {tail_bytes}"
        );
        document.push_str(&tail_bytes);

        assert!(document.starts_with("<!DOCTYPE html>"));
        assert!(document.contains("first"));
        assert!(document.contains("second"));
        assert!(document.contains("</html>"));

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_step_rejects_null_output_pointer() {
    let proto_bytes = build_unkeyed_streaming_protocol();
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);

        let empty = CString::new("{}").unwrap();
        assert!(!webui_streaming_session_start(
            session,
            empty.as_ptr(),
            std::ptr::null_mut()
        ));
        assert!(last_error_string().unwrap_or_default().contains("out_step"));
        assert!(!webui_streaming_session_advance(
            session,
            std::ptr::null_mut()
        ));
        assert!(last_error_string().unwrap_or_default().contains("out_step"));

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_step_reports_an_unkeyed_boundary_unambiguously() {
    let proto_bytes = build_unkeyed_streaming_protocol();
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);

        let empty = CString::new("{}").unwrap();
        let mut step = empty_step_view();
        assert!(webui_streaming_session_start(
            session,
            empty.as_ptr(),
            &mut step
        ));
        assert!(step.has_boundary);
        assert_eq!(step.boundary_key_type, WEBUI_BOUNDARY_KEY_NONE);
        assert!(step.boundary_key_string.is_null());
        assert_eq!(step.boundary_key_string_len, 0);
        assert_eq!(step.boundary_key_number, 0.0);

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_session_rejects_out_of_order_calls_without_poisoning() {
    let proto_bytes = build_unkeyed_streaming_protocol();
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);

        let empty = CString::new("{}").unwrap();
        let mut step = empty_step_view();
        assert!(webui_streaming_session_start(
            session,
            empty.as_ptr(),
            &mut step
        ));
        let instance_id = step.boundary_instance_id;
        assert!(!step.boundary_deferrable);

        assert!(!webui_streaming_session_resume(
            session,
            instance_id,
            std::ptr::null(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        assert!(last_error_string()
            .unwrap_or_default()
            .contains("state_json"));

        assert!(!webui_streaming_session_resume(
            session,
            99,
            empty.as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        let error = last_error_string().unwrap_or_default();
        assert!(error.contains("stale"), "error: {error}");

        assert!(webui_streaming_session_resume(
            session,
            instance_id,
            empty.as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        assert!(!step.done);
        assert!(!step.has_boundary);

        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(step.done);
        assert!(!step.has_boundary);
        assert!(last_error_string().is_none());

        assert!(!webui_streaming_session_start(
            session,
            empty.as_ptr(),
            &mut step
        ));
        let error = last_error_string().unwrap_or_default();
        assert!(
            error.contains("completed") || error.contains("started"),
            "error: {error}"
        );
        assert!(!webui_streaming_session_advance(session, &mut step));
        assert!(last_error_string()
            .unwrap_or_default()
            .contains("completed"));

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_session_boundary_free_start_completes() {
    let proto_bytes = build_boundary_free_protocol();
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);

        let empty = CString::new("{}").unwrap();
        let mut step = empty_step_view();
        assert!(webui_streaming_session_start(
            session,
            empty.as_ptr(),
            &mut step
        ));
        assert!(step.done);
        assert!(!step.has_boundary);
        assert!(step.boundary_owner.is_null());
        assert!(step.boundary_name.is_null());
        let html = step_bytes(&step);
        assert!(html.contains("<p>complete</p>"));

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_session_rejects_invalid_state_json() {
    let proto_bytes = build_unkeyed_streaming_protocol();
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);
        let mut step = empty_step_view();

        assert!(!webui_streaming_session_start(
            session,
            std::ptr::null(),
            &mut step
        ));
        assert!(last_error_string()
            .unwrap_or_default()
            .contains("state_json"));

        let broken = CString::new("{not json").unwrap();
        assert!(!webui_streaming_session_start(
            session,
            broken.as_ptr(),
            &mut step
        ));
        let error = last_error_string().unwrap_or_default();
        assert!(error.contains("state_json"), "error: {error}");

        let empty = CString::new("{}").unwrap();
        assert!(webui_streaming_session_start(
            session,
            empty.as_ptr(),
            &mut step
        ));
        assert!(last_error_string().is_none());

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_session_null_arguments_are_safe() {
    unsafe {
        let empty = CString::new("{}").unwrap();
        let mut step = empty_step_view();
        let mut out_bytes: *const u8 = std::ptr::null();
        let mut len = usize::MAX;

        assert!(webui_streaming_session_create(
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null()
        )
        .is_null());
        assert!(!webui_streaming_session_start(
            std::ptr::null_mut(),
            empty.as_ptr(),
            &mut step
        ));
        assert!(!webui_streaming_session_advance(
            std::ptr::null_mut(),
            &mut step
        ));
        assert!(last_error_string()
            .unwrap_or_default()
            .contains("session_ptr"));
        assert!(!webui_streaming_session_resume(
            std::ptr::null_mut(),
            0,
            empty.as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        assert!(!webui_streaming_session_resume_current(
            std::ptr::null_mut(),
            0,
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        assert!(!webui_streaming_session_update(
            std::ptr::null_mut(),
            0,
            empty.as_ptr(),
            &mut out_bytes,
            &mut len
        ));
        assert!(!webui_streaming_session_update(
            std::ptr::null_mut(),
            0,
            empty.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut()
        ));
        assert!(last_error_string().is_some());

        webui_streaming_session_destroy(std::ptr::null_mut());

        let proto_bytes = build_unkeyed_streaming_protocol();
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);
        assert!(webui_streaming_session_start(
            session,
            empty.as_ptr(),
            &mut step
        ));
        assert!(!webui_streaming_session_resume(
            session,
            0,
            empty.as_ptr(),
            99,
            &mut step
        ));
        assert!(last_error_string()
            .unwrap_or_default()
            .contains("invalid boundary mode"));
        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_session_applies_the_handler_nonce() {
    let proto_bytes = build_unkeyed_streaming_protocol();
    unsafe {
        let handler = webui_handler_create_with_plugin(CString::new("webui").unwrap().as_ptr());
        webui_handler_set_nonce(handler, CString::new("abc123").unwrap().as_ptr());
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);

        let empty = CString::new("{}").unwrap();
        let mut step = empty_step_view();
        assert!(webui_streaming_session_start(
            session,
            empty.as_ptr(),
            &mut step
        ));
        let instance_id = step.boundary_instance_id;
        let mut document = step_bytes(&step);

        assert!(webui_streaming_session_resume(
            session,
            instance_id,
            empty.as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        assert!(!step.done);
        assert!(!step.has_boundary);
        document.push_str(&step_bytes(&step));

        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(step.done);
        document.push_str(&step_bytes(&step));

        assert!(document.contains("abc123"), "document: {document}");

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn streaming_session_defers_and_resumes_out_of_order_across_ffi() {
    use webui_protocol::{web_ui_fragment::Fragment, WebUiFragmentBoundary};

    let fragments = HashMap::from([
        (
            "boundary_fallback_0".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("wait0")],
                contains_boundary: false,
            },
        ),
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head>"),
                    structural_fragment("head_start"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    structural_fragment("body_start"),
                    WebUIFragment {
                        fragment: Some(Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                            declaration_id: 0,
                            owner_fragment_id: "index.html".to_string(),
                            name: "first".to_string(),
                            key: None,
                            may_repeat: false,
                            fallback_fragment_id: "boundary_fallback_0".to_string(),
                            deferrable: true,
                        }))),
                    },
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("a", false),
                    WebUIFragment::raw("</p>"),
                    WebUIFragment::boundary_end(0),
                    WebUIFragment {
                        fragment: Some(Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                            declaration_id: 1,
                            owner_fragment_id: "index.html".to_string(),
                            name: "second".to_string(),
                            key: None,
                            may_repeat: false,
                            fallback_fragment_id: String::new(),
                            deferrable: true,
                        }))),
                    },
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("b", false),
                    WebUIFragment::raw("</p>"),
                    WebUIFragment::boundary_end(1),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: true,
            },
        ),
    ]);
    let proto_bytes = WebUIProtocol::new(fragments)
        .to_bytes()
        .expect("dpu protocol must serialize");
    unsafe {
        let handler = webui_handler_create();
        let protocol = prepare_protocol(&proto_bytes);
        let session = open_streaming_session(handler, protocol);
        let initial = CString::new(r#"{"a":"alpha","b":"beta"}"#).unwrap();
        let mut step = empty_step_view();

        assert!(webui_streaming_session_start(
            session,
            initial.as_ptr(),
            &mut step
        ));
        let id0 = step.boundary_instance_id;
        assert!(step.boundary_deferrable);

        // Defer boundary 0 via advance() -> discovers boundary 1.
        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(step_bytes(&step).contains(r#"<?start name="wb0">wait0<?end>"#));
        assert_eq!(webui_streaming_session_deferred_count(session), 1);
        let id1 = step.boundary_instance_id;

        // Defer boundary 1 -> flushes to body_end.
        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(!step.done);
        assert!(!step.has_boundary);
        assert!(step_bytes(&step).contains(r#"<?marker name="wb1">"#));
        assert_eq!(webui_streaming_session_deferred_count(session), 2);

        // Resume boundary 1 first via resume_current(), then boundary 0 via resume().
        assert!(webui_streaming_session_resume_current(
            session,
            id1,
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step
        ));
        assert!(step_bytes(&step).contains(r#"<template for="wb1"><p>beta</p></template>"#));
        assert_eq!(webui_streaming_session_deferred_count(session), 1);

        let override_a = CString::new(r#"{"a":"ALPHA"}"#).unwrap();
        assert!(webui_streaming_session_resume(
            session,
            id0,
            override_a.as_ptr(),
            WEBUI_BOUNDARY_MODE_FINAL,
            &mut step,
        ));
        assert!(step_bytes(&step).contains(r#"<template for="wb0"><p>ALPHA</p></template>"#));
        assert_eq!(webui_streaming_session_deferred_count(session), 0);

        assert!(webui_streaming_session_advance(session, &mut step));
        assert!(step.done);

        webui_streaming_session_destroy(session);
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn virtual_repeat_ssr_matches_rust_handler_byte_for_byte_across_ffi() {
    use webui_protocol::{VirtualAnchor, VirtualContainerKind, VirtualMode, VirtualRepeatConfig};

    let vcfg = VirtualRepeatConfig {
        mode: VirtualMode::Fixed as i32,
        row_size: 44.0,
        anchor: VirtualAnchor::Start as i32,
        container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
        count_path: "total".to_string(),
        start_path: "offset".to_string(),
        ..Default::default()
    };
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<!doctype html><html><head>"),
                structural_fragment("head_end"),
                WebUIFragment::raw("</head><body><div class=\"list\">"),
                WebUIFragment::for_loop_with_virtual("row", "rows", "for-0", Some(vcfg)),
                WebUIFragment::raw("</div>"),
                structural_fragment("body_end"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "for-0".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<div class=\"item\">"),
                WebUIFragment::signal("row.name", false),
                WebUIFragment::raw("</div>"),
            ],
            contains_boundary: false,
        },
    );
    let protocol = WebUIProtocol::new(fragments);
    let proto_bytes = protocol.to_bytes().unwrap();
    let state_json = r#"{"total":100000,"offset":250,"rows":[{"id":250,"name":"Row 250"},{"id":251,"name":"Row 251"}]}"#;

    let mut rust_out = String::new();
    struct Sink<'a>(&'a mut String);
    impl webui_handler::ResponseWriter for Sink<'_> {
        fn write(&mut self, data: &str) -> webui_handler::Result<()> {
            self.0.push_str(data);
            Ok(())
        }
        fn end(&mut self) -> webui_handler::Result<()> {
            Ok(())
        }
    }
    let state_val: serde_json::Value = serde_json::from_str(state_json).unwrap();
    let rust_handler = webui_handler::WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let nonce_str = {
        use std::collections::hash_map::RandomState;
        use std::hash::BuildHasher;
        format!("{:016x}", RandomState::new().hash_one(std::process::id()))
    };
    let prepared_rust = webui_handler::Protocol::from_bytes(&proto_bytes).unwrap();
    rust_handler
        .render(
            &prepared_rust,
            &state_val,
            &webui_handler::RenderOptions::new("index.html", "/").with_nonce(&nonce_str),
            &mut Sink(&mut rust_out),
        )
        .unwrap();

    unsafe {
        let plugin = CString::new("webui").unwrap();
        let handler = webui_handler_create_with_plugin(plugin.as_ptr());
        assert!(!handler.is_null());
        let nonce = CString::new(nonce_str.as_str()).unwrap();
        webui_handler_set_nonce(handler, nonce.as_ptr());
        let prepared = prepare_protocol(&proto_bytes);
        let state_c = CString::new(state_json).unwrap();
        let entry_c = CString::new("index.html").unwrap();
        let path_c = CString::new("/").unwrap();
        let render_ptr = webui_handler_render(
            handler,
            prepared,
            state_c.as_ptr(),
            entry_c.as_ptr(),
            path_c.as_ptr(),
        );
        assert!(
            !render_ptr.is_null(),
            "FFI render failed: {}",
            last_error_string().unwrap_or_default()
        );
        let ffi_out = take_rendered_document(render_ptr);
        webui_protocol_destroy(prepared);
        webui_handler_destroy(handler);

        assert_eq!(ffi_out, rust_out);
        assert!(ffi_out.contains("data-wv-spacer=\"start\" data-wv-seed=\"0\""));
        assert!(ffi_out.contains("Row 250</div>"));
        assert!(ffi_out.contains(
            "\"virtualSeeds\":[{\"v\":1,\"id\":0,\"start\":250,\"count\":2,\"total\":100000"
        ));
        assert!(ffi_out.contains(&format!("nonce=\"{nonce_str}\"")));
    }
}

#[test]
fn last_error_is_isolated_across_concurrent_threads() {
    use std::sync::{Arc, Barrier};

    let set_barrier = Arc::new(Barrier::new(4));
    let read_barrier = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|tid| {
            let set_b = Arc::clone(&set_barrier);
            let read_b = Arc::clone(&read_barrier);
            std::thread::spawn(move || unsafe {
                // Trigger an error on this thread with a thread-unique invalid plugin name.
                let bad_plugin = CString::new(format!("nonexistent-plugin-{tid}")).unwrap();
                let ptr = webui_handler_create_with_plugin(bad_plugin.as_ptr());

                // Synchronize so all 4 threads hold distinct errors simultaneously before any reads.
                set_b.wait();
                let err = last_error_string();

                // Synchronize again before any thread runs a subsequent FFI call so no worker
                // can panic between barriers and deadlock the others.
                read_b.wait();
                let ok_handler = webui_handler_create();
                let created_ok = !ok_handler.is_null();
                if created_ok {
                    webui_handler_destroy(ok_handler);
                }
                if !ptr.is_null() {
                    webui_handler_destroy(ptr);
                }
                (tid, ptr.is_null(), err, created_ok)
            })
        })
        .collect();

    for handle in handles {
        let (tid, bad_was_null, err, created_ok) = handle.join().expect("thread panicked");
        assert!(bad_was_null, "thread {tid} unexpectedly created handler");
        let err = err.unwrap_or_else(|| panic!("thread {tid} expected thread-local error"));
        assert!(
            err.contains(&format!("nonexistent-plugin-{tid}")),
            "thread {tid} observed wrong thread-local error: {err}"
        );
        assert!(created_ok, "thread {tid} failed subsequent valid FFI call");
    }
}

#[test]
fn shared_protocol_and_handler_support_concurrent_renders_before_destroy() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<p>"),
                WebUIFragment::signal("msg", false),
                WebUIFragment::raw("</p>"),
            ],
            contains_boundary: false,
        },
    );
    let proto_bytes = WebUIProtocol::new(fragments).to_bytes().unwrap();

    unsafe {
        let handler = webui_handler_create();
        assert!(!handler.is_null());
        let protocol = prepare_protocol(&proto_bytes);
        let handler_ptr = SharedRenderHandle(handler);
        let protocol_ptr = SharedRenderHandle(protocol);

        let workers: Vec<_> = (0..4)
            .map(|worker| {
                std::thread::spawn(move || {
                    let h = handler_ptr.as_ptr();
                    let p = protocol_ptr.as_ptr();
                    let entry_c = CString::new("index.html").unwrap();
                    let path_c = CString::new("/").unwrap();
                    for iter in 0..8 {
                        let msg = format!("w{worker}-i{iter}");
                        let state_c = CString::new(format!(r#"{{"msg":"{msg}"}}"#)).unwrap();
                        let res = webui_handler_render(
                            h,
                            p,
                            state_c.as_ptr(),
                            entry_c.as_ptr(),
                            path_c.as_ptr(),
                        );
                        assert!(
                            !res.is_null(),
                            "concurrent FFI render failed: {}",
                            last_error_string().unwrap_or_default()
                        );
                        let html = take_rendered_document(res);
                        assert_eq!(html, format!("<p>{msg}</p>"));
                    }
                })
            })
            .collect();

        for w in workers {
            w.join().expect("worker thread panicked");
        }
        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}

#[test]
fn invalid_utf8_c_strings_are_rejected_without_ub() {
    let invalid_utf8: [u8; 3] = [0xFF, 0xFE, 0x00];
    let bad_ptr = invalid_utf8.as_ptr() as *const std::os::raw::c_char;
    unsafe {
        let bad_handler = webui_handler_create_with_plugin(bad_ptr);
        assert!(bad_handler.is_null());
        assert!(last_error_string().is_some());

        let handler = webui_handler_create();
        assert!(!handler.is_null());
        webui_handler_set_nonce(handler, bad_ptr);
        assert!(last_error_string().is_some());
        webui_handler_destroy(handler);
    }
}

#[test]
fn sharded_protocol_create_load_render_evict_and_null_guards() {
    use webui_ffi::{
        webui_protocol_create_from_shell, webui_protocol_evict_shard, webui_protocol_load_shard,
        webui_protocol_missing_shards_for_route,
    };
    use webui_protocol::shards::{
        encode_protocol_shard_deterministic, encode_protocol_shell_deterministic, lower_sharded_ir,
        shard_hash_hex, shard_hash_prefixed, PROTOCOL_SHARD_SCHEMA_VERSION,
        SHARD_FLAG_HAS_DIRECT_ROUTE, SHARD_FLAG_REACHES_ROUTE,
    };
    use webui_protocol::{
        web_ui_fragment::Fragment, ProtocolShard, ProtocolShardDescriptor, ProtocolShell,
        ShardEdgeKind, ShardFragmentInfo, WebUIFragmentRoute,
    };

    let route = WebUIFragmentRoute {
        path: "/mail".to_string(),
        fragment_id: "mail-page".to_string(),
        ..Default::default()
    };
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment {
                fragment: Some(Fragment::Route(Box::new(route))),
            }],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "mail-page".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<main>Mail FFI</main>")],
            contains_boundary: false,
        },
    );
    let mut ir = WebUIProtocol::new(fragments);
    ir.build_id =
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    let sorted_ids = vec!["index.html".to_string(), "mail-page".to_string()];
    let owners = vec![0u32, 1u32];
    let mut lowered = lower_sharded_ir(&ir, &sorted_ids, &owners, 1).expect("lower");
    let (mail_slots, mail_body) = lowered.shard_bodies.remove(0);

    let shard = ProtocolShard {
        build_id: ir.build_id.as_str().into(),
        shard_id: 1,
        name: "mail".into(),
        depends_on: Box::default(),
        global_slots: mail_slots.into_boxed_slice(),
        body: mail_body,
    };
    let shard_bytes = encode_protocol_shard_deterministic(&shard).expect("encode shard");
    let route_idx = lowered.route_idx_by_pos[&(0, 0)];
    let shell = ProtocolShell {
        schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
        message_masks: lowered.message_masks,
        catalog: lowered.catalog,
        entry_id: "index.html".to_string(),
        shell_global_slots: lowered.shell_global_slots,
        directory: vec![
            ShardFragmentInfo {
                fragment_id: "index.html".to_string(),
                owner_shard: 0,
                local_slot: 0,
                edge_words: vec![0, ShardEdgeKind::Route as u32, route_idx],
                flags: SHARD_FLAG_REACHES_ROUTE | SHARD_FLAG_HAS_DIRECT_ROUTE,
                fragment_count: 1,
            },
            ShardFragmentInfo {
                fragment_id: "mail-page".to_string(),
                owner_shard: 1,
                local_slot: 0,
                edge_words: Vec::new(),
                flags: 0,
                fragment_count: 1,
            },
        ],
        shards: vec![ProtocolShardDescriptor {
            shard_id: 1,
            name: "mail".to_string(),
            href: format!(
                "protocol-shards/shard.mail.{}.bin",
                shard_hash_hex(&shard_bytes)
            ),
            content_hash: shard_hash_prefixed(&shard_bytes),
            byte_length: u32::try_from(shard_bytes.len()).expect("len"),
            depends_on: Vec::new(),
            record_count: 1,
        }],
        boundaries: Vec::new(),
        has_virtual_repeats: false,
        misplaced_streaming_root_openings: false,
    };
    let shell_bytes = encode_protocol_shell_deterministic(&shell).expect("encode shell");

    unsafe {
        // Null guards must fail cleanly without panicking.
        assert!(webui_protocol_create_from_shell(std::ptr::null(), 0).is_null());
        assert_eq!(
            webui_protocol_load_shard(std::ptr::null(), 1, std::ptr::null(), 0),
            -1
        );
        assert_eq!(webui_protocol_evict_shard(std::ptr::null(), 1), -1);
        assert!(webui_protocol_missing_shards_for_route(
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0
        )
        .is_null());

        let protocol = webui_protocol_create_from_shell(shell_bytes.as_ptr(), shell_bytes.len());
        assert!(
            !protocol.is_null(),
            "shell load failed: {:?}",
            last_error_string()
        );
        let handler = webui_handler_create();
        let entry = CString::new("index.html").unwrap();
        let path = CString::new("/mail").unwrap();
        let state = CString::new("{}").unwrap();

        // Missing shards reports shard 1 ("mail") before load.
        let missing_ptr =
            webui_protocol_missing_shards_for_route(protocol, entry.as_ptr(), path.as_ptr(), 0);
        assert!(!missing_ptr.is_null());
        let missing_json = CStr::from_ptr(missing_ptr).to_str().unwrap().to_string();
        webui_free(missing_ptr);
        assert!(missing_json.contains("\"name\":\"mail\""), "{missing_json}");

        // Render before load fails explicitly.
        assert!(webui_handler_render(
            handler,
            protocol,
            state.as_ptr(),
            entry.as_ptr(),
            path.as_ptr()
        )
        .is_null());

        // Tampered shard payload must be rejected by 128-bit integrity check before loading.
        let mut tampered_shard = shard_bytes.clone();
        let last_idx = tampered_shard.len() - 1;
        tampered_shard[last_idx] ^= 0xff;
        assert_eq!(
            webui_protocol_load_shard(protocol, 1, tampered_shard.as_ptr(), tampered_shard.len()),
            -1
        );
        assert!(
            last_error_string()
                .unwrap_or_default()
                .contains("digest mismatch"),
            "expected digest mismatch error"
        );

        // Load shard 1 -> missing becomes empty -> render succeeds!
        assert_eq!(
            webui_protocol_load_shard(protocol, 1, shard_bytes.as_ptr(), shard_bytes.len()),
            0
        );

        // Resident fast-path must STILL verify supplied bytes (rejecting truncated/tampered input).
        assert_eq!(
            webui_protocol_load_shard(protocol, 1, tampered_shard.as_ptr(), tampered_shard.len()),
            -1
        );
        assert_eq!(
            webui_protocol_load_shard(protocol, 1, shard_bytes.as_ptr(), shard_bytes.len() - 1),
            -1
        );
        // Valid idempotent reload still succeeds.
        assert_eq!(
            webui_protocol_load_shard(protocol, 1, shard_bytes.as_ptr(), shard_bytes.len()),
            0
        );
        let missing_after =
            webui_protocol_missing_shards_for_route(protocol, entry.as_ptr(), path.as_ptr(), 0);
        assert_eq!(CStr::from_ptr(missing_after).to_str().unwrap(), "[]");
        webui_free(missing_after);

        let rendered = webui_handler_render(
            handler,
            protocol,
            state.as_ptr(),
            entry.as_ptr(),
            path.as_ptr(),
        );
        assert!(!rendered.is_null());
        let html = take_rendered_document(rendered);
        assert!(html.contains("<main>Mail FFI</main>"), "{html}");

        // Evict shard 1 -> returns 1 (evicted), shell 0 returns 0.
        assert_eq!(webui_protocol_evict_shard(protocol, 0), 0);
        assert_eq!(webui_protocol_evict_shard(protocol, 1), 1);
        assert_eq!(webui_protocol_evict_shard(protocol, 1), 0);

        webui_protocol_destroy(protocol);
        webui_handler_destroy(handler);
    }
}
