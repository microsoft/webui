// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Strict byte-for-byte differential parity test suite comparing AOT generated
//! Rust SSR modules against runtime `webui-handler`.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use serde_json::json;
use webui_codegen_rust_parity as fx;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    BoundaryMode, FlushWriter, HandlerError, JsonTapeBuf, MpaNavigationConfig, Protocol,
    RenderOptions, ResponseWriter, StateSource, WebUIHandler,
};

fn test_nonce(seed: u64) -> String {
    format!(
        "{:016x}",
        RandomState::new().hash_one((std::process::id(), seed))
    )
}

struct VecWriter {
    buf: Vec<u8>,
}

impl VecWriter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(8192),
        }
    }
}

impl ResponseWriter for VecWriter {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.buf.extend_from_slice(content.as_bytes());
        Ok(())
    }

    webui_handler::bytes_response_writer_methods!(buf);

    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

impl FlushWriter for VecWriter {
    fn flush(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

fn render_runtime<S: StateSource + ?Sized>(
    proto_bytes: &[u8],
    with_plugin: bool,
    state: &S,
    options: &RenderOptions<'_>,
) -> webui_handler::Result<Vec<u8>> {
    let proto = Protocol::from_bytes(proto_bytes)?;
    let handler = if with_plugin {
        WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()))
    } else {
        WebUIHandler::new()
    };
    let mut writer = VecWriter::new();
    handler.render(&proto, state, options, &mut writer)?;
    Ok(writer.buf)
}

fn assert_bytes_eq(label: &str, aot: &[u8], runtime: &[u8]) {
    if aot != runtime {
        let first_diff = aot
            .iter()
            .zip(runtime.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(aot.len().min(runtime.len()));
        let start = first_diff.saturating_sub(60);
        let aot_window = &aot[start.min(aot.len())..(first_diff + 120).min(aot.len())];
        let rt_window = &runtime[start.min(runtime.len())..(first_diff + 120).min(runtime.len())];
        let aot_slice = String::from_utf8_lossy(aot_window);
        let rt_slice = String::from_utf8_lossy(rt_window);
        panic!(
            "[{label}] BYTE PARITY MISMATCH at byte {first_diff} (aot len={}, runtime len={}):\n  AOT    : {aot_slice:?}\n  RUNTIME: {rt_slice:?}",
            aot.len(),
            runtime.len(),
        );
    }
}

#[test]
fn parity_escaping_and_xss() {
    let state = json!({
        "title": "XSS <script> & \"quotes\" 'single' /slash/",
        "rawTextColor": "#ff00aa",
        "xss": "<img src=x onerror=\"alert('pwn')\"> & </script>",
        "trustedHtml": "<strong>Raw &amp; <em>trusted</em></strong>",
        "multilineCr": "line1\r\nline2\rline3<&\"'/",
        "emptyStr": "",
        "kind": "primary/wide",
        "zero": 0,
        "flag": false,
        "nullable": null,
        "unicode": "日本語 🚀 & <tag>",
    });
    let opts = RenderOptions::new("index.html", "/");

    let rt_webui = render_runtime(fx::ESCAPING_PROTO, true, &state, &opts).unwrap();
    let aot_webui = fx::escaping::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("escaping/webui", &aot_webui, &rt_webui);

    let rt_plain = render_runtime(fx::ESCAPING_PROTO, false, &state, &opts).unwrap();
    let aot_plain = fx::escaping_plain::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("escaping/plain", &aot_plain, &rt_plain);

    // Also test with JsonTape
    let json_str = serde_json::to_string(&state).unwrap();
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf.parse(&json_str).unwrap();
    let aot_tape = fx::escaping::render_to_bytes(&tape, &opts).unwrap();
    assert_bytes_eq("escaping/tape", &aot_tape, &rt_webui);
}

#[test]
fn parity_control_flow_and_nested_loops() {
    let state = json!({
        "isAdmin": true,
        "isActive": true,
        "isGuest": false,
        "isViewer": true,
        "isLocked": false,
        "count": 10,
        "status": "active",
        "score": 10.0,
        "targetScore": 10,
        "maxU64": u64::MAX,
        "aboveI64": 9_223_372_036_854_775_809_u64,
        "pow63": 9_223_372_036_854_775_808_u64,
        "title": "Hello",
        "item": { "missingOnItem": "global-fallback" },
        "groups": [
            {
                "name": "Alpha",
                "items": [
                    { "label": "One", "priority": 3 },
                    { "label": "Two", "priority": 1 }
                ]
            },
            {
                "name": "Empty",
                "items": []
            }
        ]
    });
    let opts = RenderOptions::new("index.html", "/");

    let rt_webui = render_runtime(fx::CONTROL_FLOW_PROTO, true, &state, &opts).unwrap();
    let aot_webui = fx::control_flow::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("control_flow/webui", &aot_webui, &rt_webui);
    let html_webui = std::str::from_utf8(&aot_webui).unwrap();
    assert!(html_webui.contains("U64_MAX"));
    assert!(!html_webui.contains("WRONG_POW64"));
    assert!(html_webui.contains("U64_NE"));
    assert!(html_webui.contains("ABOVE_I64"));
    assert!(!html_webui.contains("WRONG_POW63"));
    assert!(html_webui.contains("U64_LE"));
    assert!(!html_webui.contains("WRONG_U64_LT"));

    // Typed root holding OwnedJsonTape fields, private nested structs on a pub struct,
    // and Self-referencing fields must match runtime byte-for-byte.
    let typed_state = fx::ControlFlowTypedState::sample();
    let rt_typed = render_runtime(fx::CONTROL_FLOW_PROTO, true, &typed_state, &opts).unwrap();
    let aot_typed = fx::control_flow::render_to_bytes(&typed_state, &opts).unwrap();
    assert_bytes_eq("control_flow/typed_tape_and_private", &aot_typed, &rt_typed);
    let html_typed = std::str::from_utf8(&aot_typed).unwrap();
    assert!(html_typed.contains("U64_MAX"));
    assert!(!html_typed.contains("WRONG_POW63"));

    let rt_plain = render_runtime(fx::CONTROL_FLOW_PROTO, false, &state, &opts).unwrap();
    let aot_plain = fx::control_flow_plain::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("control_flow/plain", &aot_plain, &rt_plain);

    // Non-array collection TypeError parity
    let bad_state = json!({ "groups": 42 });
    let rt_err = render_runtime(fx::CONTROL_FLOW_PROTO, true, &bad_state, &opts);
    let aot_err = fx::control_flow::render_to_bytes(&bad_state, &opts);
    assert!(rt_err.is_err() && aot_err.is_err());
    assert_eq!(
        rt_err.unwrap_err().to_string(),
        aot_err.unwrap_err().to_string()
    );
}

#[test]
fn parity_dom_css_style_dedup_and_nonce() {
    let state = json!({
        "heading": "Main Title",
        "subHeading": "Sub Title",
        "cards": [
            { "title": "First", "body": "Body 1" },
            { "title": "Second", "body": "Body 2" },
            { "title": "Third", "body": "Body 3" }
        ]
    });

    // Without nonce
    let opts = RenderOptions::new("index.html", "/");
    let rt = render_runtime(fx::DOM_CSS_STYLE_PROTO, true, &state, &opts).unwrap();
    let aot = fx::dom_css_style::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("dom_css_style/default", &aot, &rt);

    // Plain (no plugin)
    let rt_plain = render_runtime(fx::DOM_CSS_STYLE_PROTO, false, &state, &opts).unwrap();
    let aot_plain = fx::dom_css_style_plain::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("dom_css_style/plain", &aot_plain, &rt_plain);

    // With CSP nonce + head/body inject
    let nonce = test_nonce(1);
    let opts_nonce = RenderOptions::new("index.html", "/")
        .with_nonce(&nonce)
        .with_head_inject("<!--head-inj-->")
        .with_body_inject("<!--body-inj-->");
    let rt_nonce = render_runtime(fx::DOM_CSS_STYLE_PROTO, true, &state, &opts_nonce).unwrap();
    let aot_nonce = fx::dom_css_style::render_to_bytes(&state, &opts_nonce).unwrap();
    assert_bytes_eq("dom_css_style/nonce+inject", &aot_nonce, &rt_nonce);
}

#[test]
fn parity_dom_css_link_bundled_and_asset_base() {
    let state = json!({
        "banner": "Welcome",
        "boxTitle": "Shadow Box"
    });
    let opts = RenderOptions::new("index.html", "/");
    let rt = render_runtime(fx::DOM_CSS_LINK_PROTO, true, &state, &opts).unwrap();
    let aot = fx::dom_css_link::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("dom_css_link/default", &aot, &rt);

    // Request-level $webui override (assetBase + headEnd + bodyStart + bodyEnd)
    let state_override = json!({
        "banner": "CDN Banner",
        "boxTitle": "CDN Box",
        "$webui": {
            "assetBase": "https://cdn.example.com/v2/",
            "headEnd": "<meta name=\"custom\" content=\"1\">",
            "bodyStart": "<!--start-->",
            "bodyEnd": "<!--end-->"
        }
    });
    let rt_ov = render_runtime(fx::DOM_CSS_LINK_PROTO, true, &state_override, &opts).unwrap();
    let aot_ov = fx::dom_css_link::render_to_bytes(&state_override, &opts).unwrap();
    assert_bytes_eq("dom_css_link/webui-override", &aot_ov, &rt_ov);

    // Invalid $webui.assetBase error parity
    let bad_base = json!({
        "banner": "Bad",
        "$webui": { "assetBase": "no-trailing-slash" }
    });
    let rt_err = render_runtime(fx::DOM_CSS_LINK_PROTO, true, &bad_base, &opts);
    let aot_err = fx::dom_css_link::render_to_bytes(&bad_base, &opts);
    assert!(rt_err.is_err() && aot_err.is_err());
}

#[test]
fn parity_dom_css_module_dedup_and_unrendered_reachable() {
    let state = json!({
        "first": "A",
        "second": "B",
        "showExtra": false,
        "note": "Hidden note"
    });
    let nonce = test_nonce(2);
    let opts = RenderOptions::new("index.html", "/").with_nonce(&nonce);
    let rt = render_runtime(fx::DOM_CSS_MODULE_PROTO, true, &state, &opts).unwrap();
    let aot = fx::dom_css_module::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("dom_css_module/hidden-extra", &aot, &rt);

    let state_shown = json!({
        "first": "A",
        "second": "B",
        "showExtra": true,
        "note": "Visible note"
    });
    let rt2 = render_runtime(fx::DOM_CSS_MODULE_PROTO, true, &state_shown, &opts).unwrap();
    let aot2 = fx::dom_css_module::render_to_bytes(&state_shown, &opts).unwrap();
    assert_bytes_eq("dom_css_module/shown-extra", &aot2, &rt2);
}

#[test]
fn parity_shadowed_absent_host_attributes_pr750() {
    // Global state defines `href` and `items` which MUST be shadowed by unresolved
    // forwarded props `href="{{missingHref}}"` and `:items="{{missingItems}}"`.
    let state = json!({
        "href": "https://global-should-be-shadowed.example",
        "items": ["global-1", "global-2"],
        "presentHref": "https://explicit.example/ok",
        "presentItems": ["child-a", "child-b"],
        "nullVal": null,
        "tag": "v1",
        "isReadOnly": "true",
        "tabIdx": 0,
        "isDisabled": true
    });
    let opts = RenderOptions::new("index.html", "/");
    let rt = render_runtime(fx::HOST_ATTRS_PROTO, true, &state, &opts).unwrap();
    let aot = fx::host_attrs::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("host_attrs/pr750", &aot, &rt);

    // Verify shadowing actually occurred!
    let html = String::from_utf8(aot).unwrap();
    assert!(
        !html.contains("global-should-be-shadowed.example"),
        "global href leaked past shadowed-absent prop!"
    );
    assert!(
        !html.contains("global-1"),
        "global items leaked past shadowed-absent :items prop!"
    );
    assert!(html.contains("https:&#x2F;&#x2F;explicit.example&#x2F;ok"));
    assert!(html.contains("child-a"));
}

#[test]
fn parity_routes_outlets_mpa_and_partials() {
    let state = json!({
        "appTitle": "Contacts App",
        "welcome": "Hello Home",
        "formTitle": "Add Contact",
        "contactName": "Ada Lovelace"
    });
    let runtime_proto = Protocol::from_bytes(fx::ROUTING_PROTO).unwrap();

    for path in [
        "/",
        "/contacts",
        "/contacts/add",
        "/contacts/42",
        "/contacts/42/extra",
        "/contacts?tab=1",
        "/missing",
    ] {
        let opts = RenderOptions::new("index.html", path);
        let rt = render_runtime(fx::ROUTING_PROTO, true, &state, &opts).unwrap();
        let aot = fx::routing::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(&format!("routing/html{path}"), &aot, &rt);

        // MPA navigation preset parity
        let mpa = MpaNavigationConfig::default();
        let mpa_nonce = test_nonce(3);
        let opts_mpa = RenderOptions::new("index.html", path)
            .with_nonce(&mpa_nonce)
            .with_mpa_navigation(&mpa);
        let rt_mpa = render_runtime(fx::ROUTING_PROTO, true, &state, &opts_mpa).unwrap();
        let aot_mpa = fx::routing::render_to_bytes(&state, &opts_mpa).unwrap();
        assert_bytes_eq(&format!("routing/mpa{path}"), &aot_mpa, &rt_mpa);

        // matches_route parity
        assert_eq!(
            fx::routing::matches_route("index.html", path),
            runtime_proto.matches_route("index.html", path),
            "matches_route mismatch on {path}"
        );

        // render_partial parity with empty & non-empty client inventories
        for inv in ["", "01", "ff"] {
            let rt_partial = runtime_proto
                .render_partial(state.clone(), "index.html", path, inv)
                .unwrap();
            let aot_partial = fx::routing::render_partial(&state, "index.html", path, inv).unwrap();
            assert_bytes_eq(
                &format!("routing/partial{path}/inv={inv}"),
                aot_partial.as_bytes(),
                rt_partial.as_bytes(),
            );
        }
    }
}

#[test]
fn parity_lazy_if_active_and_inactive() {
    for show in [false, true] {
        let state = json!({
            "title": "Lazy Page",
            "showDetails": show,
            "detail": "Loaded dynamically"
        });
        let opts = RenderOptions::new("index.html", "/");
        let rt = render_runtime(fx::LAZY_IF_PROTO, true, &state, &opts).unwrap();
        let aot = fx::lazy_if::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(&format!("lazy_if/show={show}"), &aot, &rt);
    }
}

#[test]
fn parity_streaming_boundaries_and_ordinary_render() {
    let state = json!({
        "title": "Streaming Page",
        "header": "Top Shell",
        "summary": "Deferred feed payload"
    });
    let opts = RenderOptions::new("index.html", "/");

    // 1. Ordinary render ignores boundary markers byte-for-byte
    let rt = render_runtime(fx::STREAMING_PROTO, true, &state, &opts).unwrap();
    let aot = fx::streaming::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("streaming/ordinary", &aot, &rt);

    // 2. render_streaming byte-for-byte parity
    let proto = Protocol::from_bytes(fx::STREAMING_PROTO).unwrap();
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut rt_stream = VecWriter::new();
    handler
        .render_streaming(&proto, &state, &opts, &mut rt_stream)
        .unwrap();
    let mut aot_stream = VecWriter::new();
    fx::streaming::render_streaming(&state, &opts, &mut aot_stream).unwrap();
    assert_bytes_eq(
        "streaming/render_streaming",
        &aot_stream.buf,
        &rt_stream.buf,
    );

    // 2b. render_streaming parity with JsonTape and #[derive(WebUIState)] (zero to_value clone!)
    let state_str = serde_json::to_string(&state).unwrap();
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf.parse(&state_str).unwrap();
    let mut aot_stream_tape = VecWriter::new();
    fx::streaming::render_streaming(&tape, &opts, &mut aot_stream_tape).unwrap();
    assert_bytes_eq(
        "streaming/render_streaming_tape",
        &aot_stream_tape.buf,
        &rt_stream.buf,
    );

    #[derive(webui_state::WebUIState)]
    struct StreamState {
        title: String,
        header: String,
        summary: String,
        footer: String,
    }
    let native_stream_state = StreamState {
        title: state["title"].as_str().unwrap_or("").to_owned(),
        header: state["header"].as_str().unwrap_or("").to_owned(),
        summary: state["summary"].as_str().unwrap_or("").to_owned(),
        footer: state["footer"].as_str().unwrap_or("").to_owned(),
    };
    let mut aot_stream_native = VecWriter::new();
    fx::streaming::render_streaming(&native_stream_state, &opts, &mut aot_stream_native).unwrap();
    assert_bytes_eq(
        "streaming/render_streaming_derive",
        &aot_stream_native.buf,
        &rt_stream.buf,
    );

    // 3. Host-driven stream_response session parity
    let mut rt_sess_out = VecWriter::new();
    {
        let mut s = handler
            .stream_response(&proto, &opts, &mut rt_sess_out)
            .unwrap();
        let mut step = s.start(&state).unwrap();
        while !step.done {
            step = match step.boundary.as_ref() {
                Some(b) => s
                    .resume(b.instance_id, &state, BoundaryMode::Final)
                    .unwrap(),
                None => s.advance().unwrap(),
            };
        }
    }
    let mut aot_sess_out = VecWriter::new();
    {
        let mut s = fx::streaming::stream_response(&opts, &mut aot_sess_out).unwrap();
        let mut step = s.start(&state).unwrap();
        while !step.done {
            step = match step.boundary.as_ref() {
                Some(b) => s
                    .resume(b.instance_id, &state, BoundaryMode::Final)
                    .unwrap(),
                None => s.advance().unwrap(),
            };
        }
    }
    assert_bytes_eq(
        "streaming/stream_response",
        &aot_sess_out.buf,
        &rt_sess_out.buf,
    );
}

#[test]
fn parity_todo_100_all_state_sources() {
    let native_state = fx::build_todo_state(100);
    let json_val = fx::build_todo_json_value(&native_state);
    let json_str = serde_json::to_string(&native_state).unwrap();
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf.parse(&json_str).unwrap();

    let opts = RenderOptions::new("index.html", "/");

    // WebUI hydration plugin parity across all 3 StateSources!
    let rt_val = render_runtime(fx::TODO_100_PROTO, true, &json_val, &opts).unwrap();
    let rt_tape = render_runtime(fx::TODO_100_PROTO, true, &tape, &opts).unwrap();
    let rt_native = render_runtime(fx::TODO_100_PROTO, true, &native_state, &opts).unwrap();
    let aot_val = fx::todo_100::render_to_bytes(&json_val, &opts).unwrap();
    let aot_tape = fx::todo_100::render_to_bytes(&tape, &opts).unwrap();
    // Default `render_to_bytes(&native_state)` dispatches directly to the monomorphic typed path!
    let aot_native = fx::todo_100::render_to_bytes(&native_state, &opts).unwrap();
    // Also verify the generic StateSource fallback path matches byte-for-byte.
    let aot_native_dyn = fx::todo_100::render_state_source_to_bytes(&native_state, &opts).unwrap();

    assert_bytes_eq("todo_100/rt_tape_vs_val", &rt_tape, &rt_val);
    assert_bytes_eq("todo_100/rt_native_vs_val", &rt_native, &rt_val);
    assert_bytes_eq("todo_100/aot_val_vs_rt", &aot_val, &rt_val);
    assert_bytes_eq("todo_100/aot_tape_vs_rt", &aot_tape, &rt_val);
    assert_bytes_eq("todo_100/aot_native_vs_rt", &aot_native, &rt_val);
    assert_bytes_eq("todo_100/aot_native_dyn_vs_rt", &aot_native_dyn, &rt_val);

    // Plain SSR (no plugin) parity across all 3 StateSources + default typed path!
    let rt_plain = render_runtime(fx::TODO_100_PROTO, false, &json_val, &opts).unwrap();
    let aot_plain_val = fx::todo_100_plain::render_to_bytes(&json_val, &opts).unwrap();
    let aot_plain_tape = fx::todo_100_plain::render_to_bytes(&tape, &opts).unwrap();
    let aot_plain_native = fx::todo_100_plain::render_to_bytes(&native_state, &opts).unwrap();
    let aot_plain_native_dyn =
        fx::todo_100_plain::render_state_source_to_bytes(&native_state, &opts).unwrap();
    assert_bytes_eq(
        "todo_100_plain/aot_native_dyn_vs_rt",
        &aot_plain_native_dyn,
        &rt_plain,
    );

    assert_bytes_eq("todo_100_plain/aot_val_vs_rt", &aot_plain_val, &rt_plain);
    assert_bytes_eq("todo_100_plain/aot_tape_vs_rt", &aot_plain_tape, &rt_plain);
    assert_bytes_eq(
        "todo_100_plain/aot_native_vs_rt",
        &aot_plain_native,
        &rt_plain,
    );

    // Also verify render_to_string & render_to_writer match render_to_bytes identically!
    let aot_string = fx::todo_100::render_to_string(&native_state, &opts).unwrap();
    assert_bytes_eq("todo_100/string_vs_bytes", aot_string.as_bytes(), &rt_val);
    let mut custom_writer = VecWriter::new();
    fx::todo_100::render_to_writer(&native_state, &opts, &mut custom_writer).unwrap();
    assert_bytes_eq("todo_100/writer_vs_bytes", &custom_writer.buf, &rt_val);

    // Unknown entry_id returns MissingFragment just like runtime handler.
    let bad_opts = RenderOptions::new("nonexistent.html", "/");
    let rt_missing = render_runtime(fx::TODO_100_PROTO, true, &json_val, &bad_opts);
    let aot_missing = fx::todo_100::render_to_bytes(&json_val, &bad_opts);
    assert!(rt_missing.is_err() && aot_missing.is_err());
    assert_eq!(
        rt_missing.unwrap_err().to_string(),
        aot_missing.unwrap_err().to_string()
    );

    // Tokens parity against runtime Protocol.
    let runtime_proto = Protocol::from_bytes(fx::TODO_100_PROTO).unwrap();
    let expected_tokens: Vec<&str> = runtime_proto.tokens().iter().map(String::as_str).collect();
    assert_eq!(fx::todo_100::tokens(), expected_tokens.as_slice());
}

#[test]
fn parity_render_partial_across_all_state_sources() {
    #[derive(serde::Serialize, webui_state::WebUIState)]
    #[webui(rename_all = "camelCase")]
    #[serde(rename_all = "camelCase")]
    struct RoutingState {
        app_title: String,
        welcome: String,
        form_title: String,
        contact_name: String,
    }

    let native = RoutingState {
        app_title: "Contacts App".to_owned(),
        welcome: "Hello Home".to_owned(),
        form_title: "Add Contact".to_owned(),
        contact_name: "Grace Hopper".to_owned(),
    };
    let val = serde_json::to_value(&native).unwrap();
    let json_str = serde_json::to_string(&native).unwrap();
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf.parse(&json_str).unwrap();

    let runtime_proto = Protocol::from_bytes(fx::ROUTING_PROTO).unwrap();
    for path in ["/", "/contacts/42"] {
        let rt_partial = runtime_proto
            .render_partial(val.clone(), "index.html", path, "")
            .unwrap();
        let aot_val = fx::routing::render_partial(&val, "index.html", path, "").unwrap();
        let aot_tape = fx::routing::render_partial(&tape, "index.html", path, "").unwrap();
        let aot_native = fx::routing::render_partial(&native, "index.html", path, "").unwrap();

        assert_bytes_eq(
            &format!("partial_sources/val{path}"),
            aot_val.as_bytes(),
            rt_partial.as_bytes(),
        );
        assert_bytes_eq(
            &format!("partial_sources/tape{path}"),
            aot_tape.as_bytes(),
            rt_partial.as_bytes(),
        );
        assert_bytes_eq(
            &format!("partial_sources/native{path}"),
            aot_native.as_bytes(),
            rt_partial.as_bytes(),
        );
    }
}

#[test]
fn parity_hydration_reads_static_and_routed_and_partial() {
    #[derive(serde::Serialize, webui_state::WebUIState)]
    #[webui(rename_all = "camelCase")]
    #[serde(rename_all = "camelCase")]
    struct TriCheckState {
        done: bool,
        mixed: bool,
        server_label: String,
        unrelated_secret: String,
    }

    let native = TriCheckState {
        done: false,
        mixed: true,
        server_label: "Partially selected".to_owned(),
        unrelated_secret: "must-not-be-projected".to_owned(),
    };
    let val = serde_json::to_value(&native).unwrap();
    let json_str = serde_json::to_string(&native).unwrap();
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf.parse(&json_str).unwrap();

    // 1. Route-free, lazy-free `tri-check` static bootstrap parity
    let opts = RenderOptions::new("index.html", "/");
    let rt = render_runtime(fx::TRI_CHECK_PROTO, true, &val, &opts).unwrap();
    let aot_val = fx::tri_check::render_to_bytes(&val, &opts).unwrap();
    let aot_tape = fx::tri_check::render_to_bytes(&tape, &opts).unwrap();
    let aot_native = fx::tri_check::render_to_bytes(&native, &opts).unwrap();
    assert_bytes_eq("tri_check/val", &aot_val, &rt);
    assert_bytes_eq("tri_check/tape", &aot_tape, &rt);
    assert_bytes_eq("tri_check/native", &aot_native, &rt);
    let html = String::from_utf8(aot_val).unwrap();
    assert!(
        html.contains("\"mixed\":true"),
        "expected narrow hydration read `mixed` in #webui-data: {html}"
    );
    assert!(!html.contains("must-not-be-projected"));

    // 2. Routed `tri-check` dynamic bootstrap AND `render_partial` narrow reads parity
    let routed_opts = RenderOptions::new("index.html", "/check");
    let rt_routed = render_runtime(fx::TRI_CHECK_ROUTED_PROTO, true, &val, &routed_opts).unwrap();
    let aot_routed = fx::tri_check_routed::render_to_bytes(&native, &routed_opts).unwrap();
    assert_bytes_eq("tri_check_routed/html", &aot_routed, &rt_routed);

    let rt_proto = Protocol::from_bytes(fx::TRI_CHECK_ROUTED_PROTO).unwrap();
    let rt_partial = rt_proto
        .render_partial(val.clone(), "index.html", "/check", "")
        .unwrap();
    let aot_partial_val =
        fx::tri_check_routed::render_partial(&val, "index.html", "/check", "").unwrap();
    let aot_partial_native =
        fx::tri_check_routed::render_partial(&native, "index.html", "/check", "").unwrap();
    assert_bytes_eq(
        "tri_check_routed/partial_val",
        aot_partial_val.as_bytes(),
        rt_partial.as_bytes(),
    );
    assert_bytes_eq(
        "tri_check_routed/partial_native",
        aot_partial_native.as_bytes(),
        rt_partial.as_bytes(),
    );
    assert!(aot_partial_native.contains("\"mixed\":true"));
    assert!(!aot_partial_native.contains("must-not-be-projected"));
}

#[test]
fn parity_route_boundary_content_fragment_reachability() {
    let state = json!({
        "heading": "Feed Shell",
        "msg": "Inside direct route boundary"
    });
    let opts = RenderOptions::new("index.html", "/feed");

    let rt = render_runtime(fx::ROUTE_BOUNDARY_CONTENT_PROTO, true, &state, &opts).unwrap();
    let aot = fx::route_boundary_content::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("route_boundary_content/html", &aot, &rt);

    let html = String::from_utf8(aot).unwrap();
    assert!(
        html.contains("\"rb-only-in-boundary\":{"),
        "expected rb-only-in-boundary template in #webui-data: {html}"
    );

    let rt_proto = Protocol::from_bytes(fx::ROUTE_BOUNDARY_CONTENT_PROTO).unwrap();
    let rt_partial = rt_proto
        .render_partial(state.clone(), "index.html", "/feed", "")
        .unwrap();
    let aot_partial =
        fx::route_boundary_content::render_partial(&state, "index.html", "/feed", "").unwrap();
    assert_bytes_eq(
        "route_boundary_content/cold_partial",
        aot_partial.as_bytes(),
        rt_partial.as_bytes(),
    );
    assert!(aot_partial.contains("\"rb-only-in-boundary\":{"));
}

#[test]
fn parity_shared_named_repeat_inner_loop_scope() {
    let state = json!({
        "entry": {
            "name": "root-entry-must-be-shadowed",
            "missingOnEntry": "root-fallback-ok"
        },
        "primaryGroups": [
            {
                "title": "Primary-A",
                "entries": [
                    { "name": "alpha" },
                    { "name": "beta" }
                ]
            }
        ],
        "secondaryGroups": [
            {
                "title": "Secondary-B",
                "entries": [
                    { "name": "gamma" }
                ]
            }
        ]
    });
    let opts = RenderOptions::new("index.html", "/");

    let rt = render_runtime(fx::SHARED_REPEAT_INNER_PROTO, true, &state, &opts).unwrap();
    let aot = fx::shared_repeat_inner::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("shared_repeat_inner/html", &aot, &rt);

    let html = String::from_utf8(aot).unwrap();
    assert!(html.contains("Primary-A::alpha"));
    assert!(html.contains("Primary-A::beta"));
    assert!(html.contains("Secondary-B::gamma"));
    assert!(html.contains("data-fb=\"root-fallback-ok\""));
    assert!(!html.contains("root-entry-must-be-shadowed"));
}

#[test]
fn parity_nested_lazy_descendant_hydration_reads_owner_stubs() {
    let raw_proto = webui_protocol::WebUIProtocol::from_bytes(fx::NESTED_LAZY_READS_PROTO).unwrap();
    assert!(
        raw_proto.hydration_reads.contains_key("outer-host"),
        "precondition: outer-host must have a hydration_reads plan"
    );
    assert!(
        !raw_proto.hydration_reads.contains_key("middle-box"),
        "precondition: middle-box must have no hydration_reads entry of its own"
    );
    assert!(
        raw_proto
            .client_fragments
            .values()
            .any(|f| f.entry && f.owner == "middle-box"),
        "precondition: middle-box must own an entry lazy client fragment"
    );

    let rt_proto = Protocol::from_bytes(fx::NESTED_LAZY_READS_PROTO).unwrap();
    let opts = RenderOptions::new("index.html", "/");

    for (visible, show_inner) in [(false, false), (true, false), (true, true)] {
        let state = json!({
            "visible": visible,
            "showInner": show_inner,
            "shared": {
                "eager": "eager-value",
                "lazy": "lazy-value",
                "unused": "drop-me"
            },
            "lazyOnly": {
                "text": "lazy-only-text"
            },
            "secret": "never-projected"
        });

        let rt = render_runtime(fx::NESTED_LAZY_READS_PROTO, true, &state, &opts).unwrap();
        let aot = fx::nested_lazy_reads::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(
            &format!("nested_lazy_reads/html/v={visible},s={show_inner}"),
            &aot,
            &rt,
        );
        let html = std::str::from_utf8(&aot).unwrap();
        assert!(html.contains("eager-value"));
        assert!(!html.contains("never-projected"));
        assert!(!html.contains("drop-me"));
        assert_eq!(html.contains("lazy-value"), visible && show_inner);
        assert_eq!(html.contains("lazy-only-text"), visible && show_inner);

        let rt_partial = rt_proto
            .render_partial(state.clone(), "index.html", "/", "")
            .unwrap();
        let aot_partial =
            fx::nested_lazy_reads::render_partial(&state, "index.html", "/", "").unwrap();
        assert_bytes_eq(
            &format!("nested_lazy_reads/partial/v={visible},s={show_inner}"),
            aot_partial.as_bytes(),
            rt_partial.as_bytes(),
        );
        assert!(!aot_partial.contains("never-projected"));
        assert_eq!(
            aot_partial.contains("lazy-only-text"),
            visible && show_inner
        );
        assert_eq!(aot_partial.contains("inner-lazy"), visible && show_inner);
    }
}

#[test]
fn parity_partial_lazy_discovery_prunes_ssr_only_branches() {
    let rt_proto = Protocol::from_bytes(fx::PARTIAL_LAZY_PRUNING_PROTO).unwrap();

    // 1. Matched route + open lazy gate + SSR-only sibling repeats (`rows: 0`, `pageRows: 0`):
    // both runtime and AOT skip the SSR-only repeats and produce byte-identical partial JSON.
    let ssr_only_bad_rows = json!({
        "rows": 0,
        "pageRows": 0,
        "openLazy": true,
        "lazyGroups": [{ "show": true }],
        "cardTitle": "Lazy Card",
        "groupTitle": "Group Lazy"
    });
    let rt = rt_proto
        .render_partial(ssr_only_bad_rows.clone(), "index.html", "/panel", "")
        .unwrap();
    let aot =
        fx::partial_lazy_pruning::render_partial(&ssr_only_bad_rows, "index.html", "/panel", "")
            .unwrap();
    assert_bytes_eq("partial_lazy_pruning/panel", aot.as_bytes(), rt.as_bytes());
    assert!(aot.contains("Lazy Card"));
    assert!(aot.contains("Group Lazy"));

    // 2. Non-array collection in a lazy-relevant branch (`lazyGroups: 0`) MUST error identically.
    let lazy_relevant_bad = json!({
        "rows": 0,
        "pageRows": 0,
        "openLazy": true,
        "lazyGroups": 0
    });
    let rt_err = rt_proto
        .render_partial(lazy_relevant_bad.clone(), "index.html", "/panel", "")
        .unwrap_err();
    let aot_err =
        fx::partial_lazy_pruning::render_partial(&lazy_relevant_bad, "index.html", "/panel", "")
            .unwrap_err();
    assert!(
        matches!(rt_err, HandlerError::TypeError(_))
            && matches!(aot_err, HandlerError::TypeError(_)),
        "expected TypeError from both runtime ({rt_err:?}) and AOT ({aot_err:?})"
    );

    // 3. Outlet-bearing repeat with active child routes (`/nested/leaf`):
    // - valid `shellSlots` discovers `leaf-badge` even with SSR-only `rows: 0` & `shellRows: 0`
    // - invalid `shellSlots: 0` preserves TypeError because the outlet branch is needed!
    let nested_ok = json!({
        "rows": 0,
        "shellRows": 0,
        "shellSlots": [{}],
        "leafOpen": true,
        "leafLabel": "Leaf Ready"
    });
    let rt_nested = rt_proto
        .render_partial(nested_ok.clone(), "index.html", "/nested/leaf", "")
        .unwrap();
    let aot_nested =
        fx::partial_lazy_pruning::render_partial(&nested_ok, "index.html", "/nested/leaf", "")
            .unwrap();
    assert_bytes_eq(
        "partial_lazy_pruning/nested_leaf",
        aot_nested.as_bytes(),
        rt_nested.as_bytes(),
    );
    assert!(aot_nested.contains("Leaf Ready"));

    let nested_bad_slots = json!({
        "rows": 0,
        "shellRows": 0,
        "shellSlots": 0,
        "leafOpen": true
    });
    let rt_nested_err = rt_proto
        .render_partial(nested_bad_slots.clone(), "index.html", "/nested/leaf", "")
        .unwrap_err();
    let aot_nested_err = fx::partial_lazy_pruning::render_partial(
        &nested_bad_slots,
        "index.html",
        "/nested/leaf",
        "",
    )
    .unwrap_err();
    assert!(
        matches!(rt_nested_err, HandlerError::TypeError(_))
            && matches!(aot_nested_err, HandlerError::TypeError(_)),
        "expected TypeError on active-outlet repeat from runtime ({rt_nested_err:?}) and AOT ({aot_nested_err:?})"
    );

    // 4. Route with NO child routes (`/plain` -> `plain-shell`):
    // `HAS_OUTLET`-only `plainSlots` and nested `shellSlots` repeats are pruned because `route_children` is empty!
    let plain_ok = json!({
        "rows": 0,
        "shellRows": 0,
        "shellSlots": 0,
        "plainSlots": 0
    });
    let rt_plain = rt_proto
        .render_partial(plain_ok.clone(), "index.html", "/plain", "")
        .unwrap();
    let aot_plain =
        fx::partial_lazy_pruning::render_partial(&plain_ok, "index.html", "/plain", "").unwrap();
    assert_bytes_eq(
        "partial_lazy_pruning/plain_no_children",
        aot_plain.as_bytes(),
        rt_plain.as_bytes(),
    );

    // 5. Exact per-partial traversal budget parity (either side of the 1,000,000-step cutoff):
    // - Pruned SSR-only 1,001 x 1,001 matrix + skipped `runNested: false` succeeds byte-for-byte.
    // - 499 x 499 (`~999,020` frame pops <= 1,000,000) succeeds byte-for-byte in BOTH backends.
    // - 500 x 500 (`~1,003,020` frame pops > 1,000,000) and 530 x 530 reject identically in BOTH.
    let make_matrix = |n: usize| {
        let outer: Vec<serde_json::Value> = (0..n).map(|_| json!({})).collect();
        let inner: Vec<serde_json::Value> = (0..n).map(|_| json!({ "show": false })).collect();
        (outer, inner)
    };
    let (outer_1001, inner_1001) = make_matrix(1001);
    let skipped_budget_state = json!({
        "rows": 0,
        "pageRows": 0,
        "ssrOuter": outer_1001,
        "ssrInner": inner_1001,
        "openLazy": true,
        "lazyGroups": [],
        "runNested": false,
        "lazyOuter": outer_1001,
        "lazyInner": inner_1001,
        "cardTitle": "Still Fast"
    });
    let rt_skipped = rt_proto
        .render_partial(skipped_budget_state.clone(), "index.html", "/panel", "")
        .unwrap();
    let aot_skipped =
        fx::partial_lazy_pruning::render_partial(&skipped_budget_state, "index.html", "/panel", "")
            .unwrap();
    assert_bytes_eq(
        "partial_lazy_pruning/skipped_and_ssr_large_matrix",
        aot_skipped.as_bytes(),
        rt_skipped.as_bytes(),
    );

    let (outer_499, inner_499) = make_matrix(499);
    let below_cutoff_state = json!({
        "rows": 0,
        "pageRows": 0,
        "openLazy": false,
        "lazyGroups": [],
        "runNested": true,
        "lazyOuter": outer_499,
        "lazyInner": inner_499
    });
    let rt_below = rt_proto
        .render_partial(below_cutoff_state.clone(), "index.html", "/panel", "")
        .unwrap();
    let aot_below =
        fx::partial_lazy_pruning::render_partial(&below_cutoff_state, "index.html", "/panel", "")
            .unwrap();
    assert_bytes_eq(
        "partial_lazy_pruning/below_cutoff_499x499",
        aot_below.as_bytes(),
        rt_below.as_bytes(),
    );

    for n in [500usize, 530usize] {
        let (outer, inner) = make_matrix(n);
        let exceeded_budget_state = json!({
            "rows": 0,
            "pageRows": 0,
            "openLazy": false,
            "lazyGroups": [],
            "runNested": true,
            "lazyOuter": outer,
            "lazyInner": inner
        });
        let rt_limit_err = rt_proto
            .render_partial(exceeded_budget_state.clone(), "index.html", "/panel", "")
            .unwrap_err();
        let aot_limit_err = fx::partial_lazy_pruning::render_partial(
            &exceeded_budget_state,
            "index.html",
            "/panel",
            "",
        )
        .unwrap_err();
        assert!(
            matches!(&rt_limit_err, HandlerError::Rendering(m) if m.contains("lazy-selection limit exceeded")),
            "expected runtime lazy-selection limit error for {n}x{n}, got {rt_limit_err:?}"
        );
        assert!(
            matches!(&aot_limit_err, HandlerError::Rendering(m) if m.contains("lazy-selection limit exceeded")),
            "expected AOT lazy-selection limit error for {n}x{n}, got {aot_limit_err:?}"
        );
    }
}

#[test]
fn parity_direct_subfragment_entry_dispatch() {
    let plain_state = json!({
        "kind": "primary",
        "show": true,
        "msg": "Direct subfragment OK",
        "items": [{ "name": "A" }, { "name": "B" }],
        "it": { "name": "DirectItem" }
    });

    // 1. Plain protocol (empty style_closures): every ordinary subfragment (`if`, `for`, attr
    // template) renders real HTML bytes directly and matches runtime byte-for-byte.
    let plain_proto = webui_protocol::WebUIProtocol::from_bytes(fx::PLAIN_SUBFRAGS_PROTO).unwrap();
    assert!(
        plain_proto.style_closures.is_empty(),
        "precondition: plain_subfrags must have empty style_closures"
    );
    let plain_sub_ids: Vec<&str> = plain_proto
        .fragments
        .keys()
        .map(String::as_str)
        .filter(|id| *id != "index.html")
        .collect();
    assert!(
        plain_sub_ids.len() >= 3,
        "precondition: plain_subfrags must have if, for, and attribute-template subfragments, got {plain_sub_ids:?}"
    );
    for sub_id in plain_sub_ids {
        let opts = RenderOptions::new(sub_id, "/");
        let rt = render_runtime(fx::PLAIN_SUBFRAGS_PROTO, false, &plain_state, &opts).unwrap();
        let aot = fx::plain_subfrags::render_to_bytes(&plain_state, &opts).unwrap();
        assert!(!aot.is_empty(), "subfragment {sub_id} must render content");
        assert_bytes_eq(&format!("direct_subfragment_plain/{sub_id}"), &aot, &rt);
    }

    // 2. WebUI protocol (with style_closures): every ordinary subfragment matches runtime's
    // exact result (missing-style-closure Invariant rather than MissingFragment).
    let state = json!({
        "isAdmin": true,
        "count": 3,
        "tier": "pro",
        "groups": [
            { "name": "Alpha", "items": [{ "label": "One", "active": true }] }
        ],
        "group": { "name": "DirectGroup", "items": [{ "label": "DirectItem", "active": true }] },
        "item": { "label": "Leaf", "active": true }
    });
    let webui_proto = webui_protocol::WebUIProtocol::from_bytes(fx::CONTROL_FLOW_PROTO).unwrap();
    for sub_id in webui_proto
        .fragments
        .keys()
        .map(String::as_str)
        .filter(|id| *id != "index.html")
    {
        let opts = RenderOptions::new(sub_id, "/");
        let rt = render_runtime(fx::CONTROL_FLOW_PROTO, true, &state, &opts);
        let aot = fx::control_flow::render_to_bytes(&state, &opts);
        match (rt, aot) {
            (Ok(rt_bytes), Ok(aot_bytes)) => {
                assert_bytes_eq(
                    &format!("direct_subfragment_webui/{sub_id}"),
                    &aot_bytes,
                    &rt_bytes,
                );
            }
            (Err(rt_err), Err(aot_err)) => {
                assert_eq!(
                    aot_err.to_string(),
                    rt_err.to_string(),
                    "subfragment {sub_id} error mismatch"
                );
            }
            (rt_res, aot_res) => {
                panic!("subfragment {sub_id} outcome mismatch: runtime={rt_res:?} aot={aot_res:?}")
            }
        }
    }
}

#[test]
fn parity_shared_recursive_repeat_over_prop_scope_and_lazy() {
    let rt_proto = Protocol::from_bytes(fx::SHARED_REPEAT_PROPS_PROTO).unwrap();
    let opts = RenderOptions::new("index.html", "/");

    for show_extra in [false, true] {
        let state = json!({
            "treeData": [
                {
                    "name": "root-1",
                    "children": [
                        { "name": "child-1a", "children": [{ "name": "grandchild-1a" }] },
                        { "name": "child-1b" }
                    ]
                }
            ],
            "hostLabel": "PrimaryLabel",
            "altLabel": "SecondaryLabel",
            "label": "GLOBAL-LABEL-MUST-BE-SHADOWED",
            "shadowed": "GLOBAL-SHADOW-MUST-BE-SHADOWED-BY-ABSENT-AND-VISIBLE-WHEN-UNSET",
            "showExtra": show_extra,
            "lazyNote": "NestedLazyNote"
        });

        let rt = render_runtime(fx::SHARED_REPEAT_PROPS_PROTO, true, &state, &opts).unwrap();
        let aot = fx::shared_repeat_props::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(
            &format!("shared_repeat_props/html/show={show_extra}"),
            &aot,
            &rt,
        );

        // Compiled typed-state regression test covering `render_sub_*` recursive
        // named `<for>` + lazy branch + prop forwarding on `SharedRepeatPageState`.
        let typed_state = fx::SharedRepeatPageState {
            tree_data: vec![fx::SharedTreeNode {
                name: "root-1".to_owned(),
                children: Some(vec![
                    fx::SharedTreeNode {
                        name: "child-1a".to_owned(),
                        children: Some(vec![fx::SharedTreeNode {
                            name: "grandchild-1a".to_owned(),
                            children: None,
                        }]),
                    },
                    fx::SharedTreeNode {
                        name: "child-1b".to_owned(),
                        children: None,
                    },
                ]),
            }],
            host_label: "PrimaryLabel".to_owned(),
            alt_label: "SecondaryLabel".to_owned(),
            label: "GLOBAL-LABEL-MUST-BE-SHADOWED".to_owned(),
            shadowed: "GLOBAL-SHADOW-MUST-BE-SHADOWED-BY-ABSENT-AND-VISIBLE-WHEN-UNSET".to_owned(),
            show_extra,
            lazy_note: "NestedLazyNote".to_owned(),
        };
        let rt_typed =
            render_runtime(fx::SHARED_REPEAT_PROPS_PROTO, true, &typed_state, &opts).unwrap();
        let aot_typed = fx::shared_repeat_props::render_to_bytes(&typed_state, &opts).unwrap();
        assert_bytes_eq(
            &format!("shared_repeat_props/typed/show={show_extra}"),
            &aot_typed,
            &rt_typed,
        );
        let html = std::str::from_utf8(&aot).unwrap();
        assert!(html.contains("data-label=\"PrimaryLabel\""));
        assert!(html.contains("data-label=\"SecondaryLabel\""));
        assert!(!html.contains("GLOBAL-LABEL-MUST-BE-SHADOWED"));
        assert!(html.contains("grandchild-1a"));

        let rt_partial = rt_proto
            .render_partial(state.clone(), "index.html", "/", "")
            .unwrap();
        let aot_partial =
            fx::shared_repeat_props::render_partial(&state, "index.html", "/", "").unwrap();
        assert_bytes_eq(
            &format!("shared_repeat_props/partial/show={show_extra}"),
            aot_partial.as_bytes(),
            rt_partial.as_bytes(),
        );
        assert!(aot_partial.contains("NestedLazyNote"));
    }
}

#[test]
fn parity_route_free_outlet_compiles_and_renders_empty() {
    let state = json!({});
    let opts = RenderOptions::new("index.html", "/");
    let rt = render_runtime(fx::ROUTE_FREE_OUTLET_PROTO, true, &state, &opts).unwrap();
    let aot = fx::route_free_outlet::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("route_free_outlet", &aot, &rt);
    assert!(std::str::from_utf8(&aot)
        .unwrap()
        .contains("<main><!--wo--><!--/wo--></main>"));
}

#[test]
fn parity_lazy_link_shadow_preloads_and_source_order() {
    for show_lazy in [false, true] {
        let state = json!({
            "showFirst": true,
            "showLazy": show_lazy,
            "lazyText": "Lazy Shadow Active"
        });
        let opts = RenderOptions::new("index.html", "/");
        let rt = render_runtime(fx::LAZY_LINK_SHADOW_PROTO, true, &state, &opts).unwrap();
        let aot = fx::lazy_link_shadow::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(&format!("lazy_link_shadow/show={show_lazy}"), &aot, &rt);
        let html = std::str::from_utf8(&aot).unwrap();
        let pos_a = html.find("ord-a.css").expect("ord-a preload missing");
        let pos_b = html.find("ord-b.css").expect("ord-b preload missing");
        assert!(pos_a < pos_b, "source order must place ord-a before ord-b");
        assert_eq!(
            html.contains(
                "<link rel=\"preload\" as=\"style\" href=\"&#x2F;cdn&#x2F;lazy-shadow.css\">"
            ),
            show_lazy
        );
    }
}

#[test]
fn parity_routed_lazy_preloads_nested_child_route_chain_and_client_deps() {
    let raw_proto = webui_protocol::WebUIProtocol::from_bytes(fx::ROUTED_LAZY_DEPS_PROTO).unwrap();
    assert!(
        raw_proto
            .client_fragments
            .values()
            .any(|f| !f.dependencies.is_empty()),
        "precondition: deps-host must produce client_fragments with dependencies"
    );

    let rt_proto = Protocol::from_bytes(fx::ROUTED_LAZY_DEPS_PROTO).unwrap();

    // 1. Nested child-route component (`b-panel`) declaring another `<route>` (`c-leaf`)
    // plus active lazy Shadow Link preload inside `c-leaf`.
    for show_leaf_lazy in [false, true] {
        let state = json!({
            "showLeafLazy": show_leaf_lazy,
            "leafMsg": "Deep Leaf"
        });
        let opts = RenderOptions::new("index.html", "/a/b/c");
        let rt = render_runtime(fx::ROUTED_LAZY_DEPS_PROTO, true, &state, &opts).unwrap();
        let aot = fx::routed_lazy_deps::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(
            &format!("routed_lazy_deps/abc/html/lazy={show_leaf_lazy}"),
            &aot,
            &rt,
        );
        assert_eq!(
            std::str::from_utf8(&aot)
                .unwrap()
                .contains("<link rel=\"preload\" as=\"style\" href=\"leaf-lazy-s.css\">"),
            show_leaf_lazy
        );

        let rt_partial = rt_proto
            .render_partial(state.clone(), "index.html", "/a/b/c", "")
            .unwrap();
        let aot_partial =
            fx::routed_lazy_deps::render_partial(&state, "index.html", "/a/b/c", "").unwrap();
        assert_bytes_eq(
            &format!("routed_lazy_deps/abc/partial/lazy={show_leaf_lazy}"),
            aot_partial.as_bytes(),
            rt_partial.as_bytes(),
        );
        assert!(
            aot_partial.contains("c-leaf"),
            "partial chain must include nested child-route component c-leaf"
        );
    }

    // 2. Active lazy region depending on a shared client-only fragment (`ClientFragmentData.dependencies`).
    for (open_one, open_two) in [(false, false), (true, false), (false, true), (true, true)] {
        let state = json!({
            "openOne": open_one,
            "openTwo": open_two,
            "rowsOne": [{ "label": "r1" }],
            "rowsTwo": [{ "label": "r2" }]
        });
        let opts = RenderOptions::new("index.html", "/deps");
        let rt = render_runtime(fx::ROUTED_LAZY_DEPS_PROTO, true, &state, &opts).unwrap();
        let aot = fx::routed_lazy_deps::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(
            &format!("routed_lazy_deps/deps/html/o1={open_one},o2={open_two}"),
            &aot,
            &rt,
        );

        let rt_partial = rt_proto
            .render_partial(state.clone(), "index.html", "/deps", "")
            .unwrap();
        let aot_partial =
            fx::routed_lazy_deps::render_partial(&state, "index.html", "/deps", "").unwrap();
        assert_bytes_eq(
            &format!("routed_lazy_deps/deps/partial/o1={open_one},o2={open_two}"),
            aot_partial.as_bytes(),
            rt_partial.as_bytes(),
        );
    }
}

#[test]
fn parity_routed_bundled_chunk_covered_closure_pruning() {
    let raw_proto =
        webui_protocol::WebUIProtocol::from_bytes(fx::ROUTED_BUNDLED_CHUNKS_PROTO).unwrap();
    assert!(
        !raw_proto.style_chunks.is_empty(),
        "precondition: routed_bundled_chunks must emit bundled style_chunks"
    );

    let rt_proto = Protocol::from_bytes(fx::ROUTED_BUNDLED_CHUNKS_PROTO).unwrap();
    let state = json!({});
    let opts = RenderOptions::new("index.html", "/view");

    let rt = render_runtime(fx::ROUTED_BUNDLED_CHUNKS_PROTO, true, &state, &opts).unwrap();
    let aot = fx::routed_bundled_chunks::render_to_bytes(&state, &opts).unwrap();
    assert_bytes_eq("routed_bundled_chunks/html", &aot, &rt);

    for inv in ["", "01"] {
        let rt_partial = rt_proto
            .render_partial(state.clone(), "index.html", "/view", inv)
            .unwrap();
        let aot_partial =
            fx::routed_bundled_chunks::render_partial(&state, "index.html", "/view", inv).unwrap();
        assert_bytes_eq(
            &format!("routed_bundled_chunks/partial/inv={inv}"),
            aot_partial.as_bytes(),
            rt_partial.as_bytes(),
        );
    }
}

#[test]
fn parity_headless_link_omits_reachable_shadow_preloads_while_keeping_route_preloads() {
    for show_lazy in [false, true] {
        let state = json!({
            "showLazy": show_lazy,
            "lazyText": "Headless Lazy"
        });
        for path in ["/", "/r"] {
            let opts = RenderOptions::new("index.html", path);

            // 1. Doctype-split headless Link page
            let rt_doc =
                render_runtime(fx::HEADLESS_LINK_DOCTYPE_PROTO, true, &state, &opts).unwrap();
            let aot_doc = fx::headless_link_doctype::render_to_bytes(&state, &opts).unwrap();
            assert_bytes_eq(
                &format!("headless_link_doctype/path={path},lazy={show_lazy}"),
                &aot_doc,
                &rt_doc,
            );
            let doc_html = std::str::from_utf8(&aot_doc).unwrap();
            assert!(
                !doc_html
                    .contains("<link rel=\"preload\" as=\"style\" href=\"hl-lazy-shadow.css\">"),
                "headless doctype page must not emit reachable-Shadow preload for lazy component"
            );
            assert_eq!(
                doc_html
                    .contains("<link rel=\"preload\" as=\"style\" href=\"hl-route-shadow.css\">"),
                path == "/r",
                "headless doctype page must still emit active-route Shadow preload when matched"
            );

            // 2. Bare (no doctype, no <head>) headless Link page
            let rt_bare =
                render_runtime(fx::HEADLESS_LINK_BARE_PROTO, true, &state, &opts).unwrap();
            let aot_bare = fx::headless_link_bare::render_to_bytes(&state, &opts).unwrap();
            assert_bytes_eq(
                &format!("headless_link_bare/path={path},lazy={show_lazy}"),
                &aot_bare,
                &rt_bare,
            );
            let bare_html = std::str::from_utf8(&aot_bare).unwrap();
            assert!(
                !bare_html
                    .contains("<link rel=\"preload\" as=\"style\" href=\"hb-lazy-shadow.css\">"),
                "bare headless page must not emit reachable-Shadow preload for lazy component"
            );
            assert_eq!(
                bare_html
                    .contains("<link rel=\"preload\" as=\"style\" href=\"hb-route-shadow.css\">"),
                path == "/r",
                "bare headless page must still emit active-route Shadow preload when matched"
            );
        }
    }
}

#[test]
fn parity_component_route_boundary_content_preserves_props_and_loops() {
    let rt_proto = Protocol::from_bytes(fx::COMPONENT_ROUTE_BOUNDARY_SCOPE_PROTO).unwrap();
    let rt_loop_proto = Protocol::from_bytes(fx::ROUTE_CONTENT_IN_LOOP_PROTO).unwrap();
    let opts = RenderOptions::new("index.html", "/scoped");
    let loop_opts = RenderOptions::new("index.html", "/loop-scoped");

    for (host_gate, slot_lazy) in [(false, false), (true, false), (false, true), (true, true)] {
        let state = json!({
            "hostLabel": "HostPropLabel",
            "hostGate": host_gate,
            // Same-named globals with opposite/distinct values to prove prop and loop
            // shadowing across both SSR HTML rendering and partial lazy-gate selection.
            "label": "GLOBAL-LABEL-MUST-NOT-LEAK",
            "shadowed": "GLOBAL-SHADOW-MUST-NOT-LEAK",
            "gate": !host_gate,
            "slot": { "tag": "GLOBAL-SLOT-MUST-NOT-LEAK", "showLazy": !slot_lazy },
            "slots": [
                { "tag": "slot-alpha", "showLazy": slot_lazy },
                { "tag": "slot-beta", "showLazy": false }
            ],
            "badgeText": "PropGateLazy",
            "loopBadgeText": "LoopGateLazy"
        });

        // 1. Parser-produced component `<route><boundary>` with props + Absent shadowing + lazy gate
        let rt = render_runtime(
            fx::COMPONENT_ROUTE_BOUNDARY_SCOPE_PROTO,
            true,
            &state,
            &opts,
        )
        .unwrap();
        let aot = fx::component_route_boundary_scope::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(
            &format!("component_route_boundary_scope/html/g={host_gate},l={slot_lazy}"),
            &aot,
            &rt,
        );

        let html = std::str::from_utf8(&aot).unwrap();
        let body_dom = html
            .split("<script type=\"application/json\" id=\"webui-data\"")
            .next()
            .unwrap();
        assert!(body_dom.contains("<p class=\"scoped-p\">HostPropLabel</p>"));
        assert!(body_dom.contains("HostPropLabel::slot-alpha"));
        assert!(body_dom.contains("HostPropLabel::slot-beta"));
        assert!(!body_dom.contains("GLOBAL-LABEL-MUST-NOT-LEAK"));
        assert!(!body_dom.contains("GLOBAL-SHADOW-MUST-NOT-LEAK"));
        assert!(!body_dom.contains("GLOBAL-SLOT-MUST-NOT-LEAK"));
        assert_eq!(
            body_dom.contains("<span class=\"slb\">PropGateLazy</span>"),
            host_gate
        );
        assert_eq!(
            body_dom.contains("<em class=\"sll\">LoopGateLazy</em>"),
            slot_lazy
        );

        let rt_partial = rt_proto
            .render_partial(state.clone(), "index.html", "/scoped", "")
            .unwrap();
        let aot_partial =
            fx::component_route_boundary_scope::render_partial(&state, "index.html", "/scoped", "")
                .unwrap();
        assert_bytes_eq(
            &format!("component_route_boundary_scope/partial/g={host_gate},l={slot_lazy}"),
            aot_partial.as_bytes(),
            rt_partial.as_bytes(),
        );
        assert_eq!(aot_partial.contains("scoped-lazy-badge"), host_gate);
        assert_eq!(aot_partial.contains("scoped-loop-lazy"), slot_lazy);

        // 2. `<for>` directly enclosing `<route>` with `content_fragment_id` inside a component:
        // verifies enclosing `<for>` loop variable (`slot`) AND enclosing props (`label`, `shadowed`, `gate`).
        let rt_loop =
            render_runtime(fx::ROUTE_CONTENT_IN_LOOP_PROTO, true, &state, &loop_opts).unwrap();
        let aot_loop = fx::route_content_in_loop::render_to_bytes(&state, &loop_opts).unwrap();
        assert_bytes_eq(
            &format!("route_content_in_loop/html/g={host_gate},l={slot_lazy}"),
            &aot_loop,
            &rt_loop,
        );

        let loop_html = std::str::from_utf8(&aot_loop).unwrap();
        let loop_dom = loop_html
            .split("<script type=\"application/json\" id=\"webui-data\"")
            .next()
            .unwrap();
        assert!(loop_dom.contains("<p class=\"loop-p\">HostPropLabel::slot-alpha</p>"));
        assert!(loop_dom.contains("<p class=\"loop-p\">HostPropLabel::slot-beta</p>"));
        assert!(!loop_dom.contains("GLOBAL-LABEL-MUST-NOT-LEAK"));
        assert!(!loop_dom.contains("GLOBAL-SHADOW-MUST-NOT-LEAK"));
        assert!(!loop_dom.contains("GLOBAL-SLOT-MUST-NOT-LEAK"));
        assert_eq!(
            loop_dom.contains("<span class=\"slb\">PropGateLazy</span>"),
            host_gate
        );
        assert_eq!(
            loop_dom.contains("<em class=\"sll\">LoopGateLazy</em>"),
            slot_lazy
        );

        let rt_loop_partial = rt_loop_proto
            .render_partial(state.clone(), "index.html", "/loop-scoped", "")
            .unwrap();
        let aot_loop_partial =
            fx::route_content_in_loop::render_partial(&state, "index.html", "/loop-scoped", "")
                .unwrap();
        assert_bytes_eq(
            &format!("route_content_in_loop/partial/g={host_gate},l={slot_lazy}"),
            aot_loop_partial.as_bytes(),
            rt_loop_partial.as_bytes(),
        );
        assert_eq!(aot_loop_partial.contains("scoped-lazy-badge"), host_gate);
        assert_eq!(aot_loop_partial.contains("scoped-loop-lazy"), slot_lazy);
    }
}

#[test]
fn parity_warm_inventory_and_style_inventory_static_and_routed() {
    let state = json!({
        "title": "Warm Parity",
        "items": [{ "label": "one" }],
    });
    // Route-free styled fixtures across all 3 CSS strategies (exercises static_entry_bootstraps fast path).
    for (name, proto_bytes, render_fn) in [
        (
            "dom_css_style",
            fx::DOM_CSS_STYLE_PROTO,
            fx::dom_css_style::render_to_bytes
                as fn(&serde_json::Value, &RenderOptions<'_>) -> webui_handler::Result<Vec<u8>>,
        ),
        (
            "dom_css_link",
            fx::DOM_CSS_LINK_PROTO,
            fx::dom_css_link::render_to_bytes,
        ),
        (
            "dom_css_module",
            fx::DOM_CSS_MODULE_PROTO,
            fx::dom_css_module::render_to_bytes,
        ),
    ] {
        let raw_proto = webui_protocol::WebUIProtocol::from_bytes(proto_bytes).unwrap();
        let bid = &raw_proto.build_id;
        for (inv, sinv) in [
            (Some(format!("{bid}:01")), None),
            (None, Some(format!("{bid}:01"))),
            (Some(format!("{bid}:ff")), Some(format!("{bid}:ff"))),
            (Some("stale:ff".to_string()), Some("stale:ff".to_string())),
        ] {
            let mut opts = RenderOptions::new("index.html", "/");
            if let Some(ref i) = inv {
                opts = opts.with_inventory(i);
            }
            if let Some(ref si) = sinv {
                opts = opts.with_style_inventory(si);
            }
            let rt = render_runtime(proto_bytes, true, &state, &opts).unwrap();
            let aot = render_fn(&state, &opts).unwrap();
            assert_bytes_eq(&format!("{name}/inv={inv:?},sinv={sinv:?}"), &aot, &rt);
        }
    }

    // Routed fixture (exercises dynamic write_dynamic_component_styles_filtered closure preservation).
    let routing_raw = webui_protocol::WebUIProtocol::from_bytes(fx::ROUTING_PROTO).unwrap();
    let rbid = &routing_raw.build_id;
    let rtok = format!("{rbid}:01");
    for path in ["/", "/about"] {
        let opts = RenderOptions::new("index.html", path)
            .with_inventory(&rtok)
            .with_style_inventory(&rtok);
        let rt = render_runtime(fx::ROUTING_PROTO, true, &state, &opts).unwrap();
        let aot = fx::routing::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(&format!("routing_warm/{path}"), &aot, &rt);
    }
}

#[test]
fn parity_mixed_css_strategies_render_partial_and_stream() {
    let state = json!({
        "cardTitle": "Crimson Card",
        "chipLabel": "Purple Chip",
        "navLabel": "Top Link"
    });

    // 1. Buffered `render` parity on `/` and `/detail`.
    for path in ["/", "/detail"] {
        let opts = RenderOptions::new("index.html", path);
        let rt = render_runtime(fx::MIXED_CSS_STRATEGIES_PROTO, true, &state, &opts).unwrap();
        let aot = fx::mixed_css_strategies::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(&format!("mixed_css_strategies/render{path}"), &aot, &rt);
    }

    // 2. `render_partial` parity on `/detail` (cold + warm inventory).
    let rt_proto = Protocol::from_bytes(fx::MIXED_CSS_STRATEGIES_PROTO).unwrap();
    for inv in ["", "01"] {
        let rt_partial = rt_proto
            .render_partial(state.clone(), "index.html", "/detail", inv)
            .unwrap();
        let aot_partial =
            fx::mixed_css_strategies::render_partial(&state, "index.html", "/detail", inv).unwrap();
        assert_bytes_eq(
            &format!("mixed_css_strategies/partial/inv={inv}"),
            aot_partial.as_bytes(),
            rt_partial.as_bytes(),
        );
    }

    // 3. `render_streaming` parity on `/detail`.
    let opts = RenderOptions::new("index.html", "/detail");
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut rt_stream = VecWriter::new();
    handler
        .render_streaming(&rt_proto, &state, &opts, &mut rt_stream)
        .unwrap();
    let mut aot_stream = VecWriter::new();
    fx::mixed_css_strategies::render_streaming(&state, &opts, &mut aot_stream).unwrap();
    assert_bytes_eq(
        "mixed_css_strategies/streaming",
        &aot_stream.buf,
        &rt_stream.buf,
    );
}

#[test]
fn parity_i18n_messages_static_dynamic_typed_lazy_and_streaming() {
    let rt_proto = Protocol::from_bytes(fx::I18N_MESSAGES_PROTO).unwrap();
    let pack = fx::i18n_messages::prepare_locale_pack(fx::I18N_MESSAGES_SERVER_PACK_JSON).unwrap();
    let native = rt_proto.prepare_locale_pack(fx::I18N_MESSAGES_SERVER_PACK_JSON).unwrap();
    let prepared = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
    let opts = RenderOptions::new("index.html", "/").with_locale_pack(&native);
    let mut output = Vec::new();
    let unrelated = json!({});
    let wrong = fx::routing::render_into_bytes(&unrelated, &prepared, &mut output).unwrap_err();
    let rt = render_runtime(fx::ROUTING_PROTO, true, &unrelated, &prepared).unwrap_err();
    assert_eq!(wrong.to_string(), rt.to_string());
    assert!(output.is_empty());
    let partial = fx::routing::render_partial_with_options(&unrelated, &prepared).unwrap_err();
    assert_eq!(partial.to_string(), rt.to_string());

    for (case, items, show_lazy) in [
        ("empty", vec![], false),
        (
            "one",
            vec![json!({
                "name": "report <1> & \"final\".pdf",
                "author": { "name": "Ada <Lovelace>" }
            })],
            false,
        ),
        (
            "many_lazy",
            vec![
                json!({ "name": "alpha.zip", "author": { "name": "Grace" } }),
                json!({ "name": "beta.tar", "author": { "name": "Alan" } }),
            ],
            true,
        ),
    ] {
        let state = json!({
            "searchQuery": "docs & <specs>",
            "showLazy": show_lazy,
            "total": items.len(),
            "items": items,
        });

        let rt_webui = render_runtime(fx::I18N_MESSAGES_PROTO, true, &state, &opts).unwrap();
        let aot_webui = fx::i18n_messages::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(&format!("i18n/{case}/webui"), &aot_webui, &rt_webui);

        let html = std::str::from_utf8(&aot_webui).unwrap();
        assert!(html.contains("Downloads &amp; &lt;Files&gt;"));
        assert!(html.contains("Hello World!"));
        assert!(html.contains("2 files"));
        assert!(
            !html.contains("\"$webui\""),
            "server i18n pack must never leak into #webui-data"
        );

        let rt_plain = render_runtime(fx::I18N_MESSAGES_PROTO, false, &state, &opts).unwrap();
        let aot_plain = fx::i18n_messages_plain::render_to_bytes(&state, &opts).unwrap();
        assert_bytes_eq(&format!("i18n/{case}/plain"), &aot_plain, &rt_plain);

        let json_str = serde_json::to_string(&state).unwrap();
        let mut tape_buf = JsonTapeBuf::new();
        let tape = tape_buf.parse(&json_str).unwrap();
        let aot_tape = fx::i18n_messages::render_to_bytes(&tape, &opts).unwrap();
        assert_bytes_eq(&format!("i18n/{case}/tape"), &aot_tape, &rt_webui);

        let typed_state = fx::I18nPageState {
            search_query: "docs & <specs>".to_owned(),
            show_lazy,
            total: items.len(),
            items: state["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| fx::I18nDownloadItem {
                    name: v["name"].as_str().unwrap().to_owned(),
                    author: fx::I18nAuthor {
                        name: v["author"]["name"].as_str().unwrap().to_owned(),
                    },
                })
                .collect(),
            webui: json!({}),
        };
        let rt_typed = render_runtime(fx::I18N_MESSAGES_PROTO, true, &typed_state, &opts).unwrap();
        let aot_typed = fx::i18n_messages::render_to_bytes(&typed_state, &opts).unwrap();
        assert_bytes_eq(&format!("i18n/{case}/typed"), &aot_typed, &rt_typed);

        // Streaming parity (boundary + localized AOT component).
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let mut rt_stream = VecWriter::new();
        handler
            .render_streaming(&rt_proto, &state, &opts, &mut rt_stream)
            .unwrap();
        let mut aot_stream = VecWriter::new();
        fx::i18n_messages::render_streaming(&state, &opts, &mut aot_stream).unwrap();
        assert_bytes_eq(
            &format!("i18n/{case}/streaming"),
            &aot_stream.buf,
            &rt_stream.buf,
        );
        let buffered = fx::i18n_messages::render_to_bytes(&state, &prepared).unwrap();
        assert_bytes_eq("prepared buffered", &buffered, &rt_webui);
        let mut stream = VecWriter::new();
        fx::i18n_messages::render_streaming(&state, &prepared, &mut stream).unwrap();
        assert_bytes_eq("prepared stream", &stream.buf, &rt_stream.buf);
        let typed_html = fx::i18n_messages::render_to_bytes(&typed_state, &prepared).unwrap();
        assert_bytes_eq("prepared typed", &typed_html, &rt_typed);
        let aot = fx::i18n_messages::render_partial_with_options(&state, &prepared).unwrap();
        let rt = rt_proto.render_partial_with_options(state.clone(), &opts).unwrap();
        assert_eq!(aot, rt);
        assert_eq!(rt_proto.render_partial_json_with_options(&json_str, &prepared).unwrap(), rt);
        let mut embedded = state;
        embedded["$webui"] = json!({"i18n": null});
        let rt = render_runtime(fx::I18N_MESSAGES_PROTO, true, &embedded, &prepared).unwrap_err();
        let aot = fx::i18n_messages::render_to_bytes(&embedded, &prepared).unwrap_err();
        assert_eq!(rt.to_string(), aot.to_string());
    }

    // Even partial selection must have the document's prepared locale.
    let no_pack_state = json!({
        "searchQuery": "q",
        "showLazy": true,
        "items": [],
    });
    let rt_partial = rt_proto
        .render_partial(no_pack_state.clone(), "index.html", "/", "")
        .unwrap_err();
    let aot_partial =
        fx::i18n_messages::render_partial(&no_pack_state, "index.html", "/", "").unwrap_err();
    assert_eq!(aot_partial.to_string(), rt_partial.to_string());

    let opts = RenderOptions::new("index.html", "/");
    let mut out = VecWriter::new();
    assert!(fx::i18n_messages::render_streaming(&no_pack_state, &opts, &mut out).is_err());
    assert!(out.buf.is_empty());
    let mut malformed: serde_json::Value = serde_json::from_str(fx::I18N_MESSAGES_SERVER_PACK_JSON).unwrap();
    malformed["messages"][0] = json!(["",15,""]);
    let bad = malformed.to_string();
    assert_eq!(
        rt_proto.prepare_locale_pack(&bad).unwrap_err().to_string(),
        fx::i18n_messages::prepare_locale_pack(&bad).unwrap_err().to_string(),
    );

    let bad_pack_state = json!({
        "searchQuery": "q",
        "showLazy": false,
        "items": [],
        "$webui": { "i18n": { "id": "wrong-build-id", "locale": "en", "messages": [] } },
    });
    for state in [&no_pack_state, &bad_pack_state] {
        let rt = render_runtime(fx::I18N_MESSAGES_PROTO, true, state, &opts).unwrap_err();
        let aot = fx::i18n_messages::render_to_bytes(state, &opts).unwrap_err();
        assert!(matches!(rt, HandlerError::InvalidState(_)));
        assert!(matches!(aot, HandlerError::InvalidState(_)));
        assert_eq!(aot.to_string(), rt.to_string());
    }
}

#[test]
fn parity_i18n_lazy_gate_defers_only_missing_inputs() {
    let protocol = Protocol::from_bytes(fx::I18N_MESSAGES_PROTO).unwrap();
    let pack = protocol.prepare_locale_pack(fx::I18N_MESSAGES_SERVER_PACK_JSON).unwrap();
    let opts = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
    let partial = |state: &serde_json::Value| {
        let rt = protocol.render_partial_with_options(state.clone(), &opts).unwrap();
        let aot = fx::i18n_messages::render_partial_with_options(state, &opts).unwrap();
        assert_bytes_eq("lazy message prop", aot.as_bytes(), rt.as_bytes());
        aot
    };
    // Neither the prefix nor a colliding root should activate a pending prop.
    let mut state = json!({"label": "root", "items": []});
    assert!(!partial(&state).contains("gated-detail"));
    let rt = render_runtime(fx::I18N_MESSAGES_PROTO, true, &state, &opts).unwrap_err();
    let aot = fx::i18n_messages::render_to_bytes(&state, &opts).unwrap_err();
    assert!(matches!(rt, HandlerError::TypeError(_)));
    assert!(matches!(aot, HandlerError::TypeError(_)));
    assert_eq!(aot.to_string(), rt.to_string());

    state["total"] = json!(1);
    assert!(partial(&state).contains("gated-detail"));
    for invalid in [json!({"total": null}), json!({"total": -1}), json!({"$webui": {"i18n": {"id": "stale"}}})] {
        let mut bad = state.clone();
        bad.as_object_mut().unwrap().extend(invalid.as_object().unwrap().clone());
        let rt = protocol.render_partial_with_options(bad.clone(), &opts).unwrap_err();
        let aot = fx::i18n_messages::render_partial_with_options(&bad, &opts).unwrap_err();
        assert_eq!(std::mem::discriminant(&aot), std::mem::discriminant(&rt));
        assert_eq!(aot.to_string(), rt.to_string());
    }
}
