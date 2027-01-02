// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(unsafe_code, clippy::disallowed_methods)]

//! Integration test compiled against `webui_handler` without `cfg(test)` on
//! the library crate so feature-gated omissions cannot be masked.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use webui_handler::Protocol;
use webui_protocol::{
    ComponentData, FragmentList, HydrationReadField, HydrationReadNode, HydrationReadPath,
    HydrationReadPlan, HydrationReadRoot, InitialStateStrategy, StateProjectionMode, WebUIFragment,
    WebUIProtocol,
};

struct CountingAlloc;

static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static TEST_SERIAL: Mutex<()> = Mutex::new(());

// SAFETY: Delegates all allocation/deallocation directly to `std::alloc::System`
// while recording requested byte counts in an atomic counter for regression
// testing.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: Caller upholds `GlobalAlloc::alloc` layout invariants.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` layout invariants.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        // SAFETY: Caller upholds `GlobalAlloc::realloc` invariants.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` invariants.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[test]
fn partial_navigation_preserves_custom_non_webui_template_payloads() {
    let _guard = TEST_SERIAL.lock().unwrap();
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::route("/custom", "custom-view")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "custom-view".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<div>custom</div>")],
            contains_boundary: false,
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.components.insert(
        "custom-view".to_string(),
        ComponentData {
            template: "<custom-tpl>hello</custom-tpl>".to_string(),
            has_client_template: false,
            ..Default::default()
        },
    );

    let bytes = ir.to_bytes().expect("encode WUP2");
    let protocol = Protocol::from_bytes(&bytes).expect("decode WUP2");
    let json = protocol
        .render_partial_json("{}", "index.html", "/custom", "")
        .expect("render partial json");
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid partial json");
    assert_eq!(
        parsed["templates"]["custom-view"],
        serde_json::Value::String("<custom-tpl>hello</custom-tpl>".to_string()),
        "custom non-WebUI plugin templates must remain in partial responses even without fast-plugins: {json}"
    );
}

#[test]
fn partial_navigation_event_projection_skips_large_discarded_sibling_without_tape_alloc() {
    let _guard = TEST_SERIAL.lock().unwrap();
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::route("/item", "item-card")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "item-card".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<div>item</div>")],
            contains_boundary: false,
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.initial_state_strategy = InitialStateStrategy::Components as i32;
    ir.components.insert(
        "item-card".to_string(),
        ComponentData {
            has_client_template: true,
            hydration_mode: StateProjectionMode::None as i32,
            navigation_mode: Some(StateProjectionMode::None as i32),
            ..Default::default()
        },
    );
    ir.hydration_reads.insert(
        "item-card".to_string(),
        HydrationReadPlan {
            roots: vec![HydrationReadRoot {
                key: "msg".to_string(),
                node: 0,
                reaches_event: true,
            }],
            nodes: vec![HydrationReadNode {
                values: vec![HydrationReadPath {
                    path: vec![HydrationReadField {
                        key: "id".to_string(),
                        array_index: None,
                    }],
                    truthy: false,
                }],
                reads_event: true,
                ..Default::default()
            }],
            has_lazy_edges: false,
        },
    );

    let bytes = ir.to_bytes().expect("encode WUP2");
    let protocol = Protocol::from_bytes(&bytes).expect("decode WUP2");

    // Build a >256 KiB discarded sibling under `msg.unused`.
    let mut state_json = String::with_capacity(300 * 1024);
    state_json.push_str(r#"{"msg":{"id":42e0,"unused":["#);
    for i in 0..8_000 {
        if i > 0 {
            state_json.push(',');
        }
        state_json.push_str(r#"{"k":[1,2,3,"discarded_payload"]}"#);
    }
    state_json.push_str("]}}");
    assert!(state_json.len() > 256 * 1024);

    // Warm protocol caches before measuring steady-state per-request allocations.
    let warm = protocol
        .render_partial_json(&state_json, "index.html", "/item", "")
        .expect("warm render");
    assert!(warm.contains(r#""msg":{"id":42e0}"#), "unexpected: {warm}");

    ALLOC_BYTES.store(0, Ordering::SeqCst);
    let out = protocol
        .render_partial_json(&state_json, "index.html", "/item", "")
        .expect("measured render");
    let allocated = ALLOC_BYTES.load(Ordering::SeqCst);
    assert!(out.contains(r#""msg":{"id":42e0}"#), "unexpected: {out}");
    assert!(
        allocated < 32 * 1024,
        "narrow event projection must skip >256 KiB discarded sibling without materializing tape nodes (allocated {allocated} B)"
    );
}
