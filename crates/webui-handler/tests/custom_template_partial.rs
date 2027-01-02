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
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static TEST_SERIAL: Mutex<()> = Mutex::new(());

// SAFETY: Delegates all allocation/deallocation directly to `std::alloc::System`
// while recording requested byte counts and allocation counts in atomic counters
// for regression testing.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: Caller upholds `GlobalAlloc::alloc` layout invariants.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` layout invariants.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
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

#[test]
fn partial_navigation_reuses_key_scratch_for_many_short_escaped_sibling_keys() {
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

    // 4,000 short escaped discarded sibling keys (`"\u0078"` = "x", well within max_encoded_key).
    let mut state_json = String::with_capacity(64 * 1024);
    state_json.push_str(r#"{"msg":{"#);
    for _ in 0..4_000 {
        state_json.push_str(r#""\u0078":0,"#);
    }
    state_json.push_str(r#""id":99}}"#);

    let warm = protocol
        .render_partial_json(&state_json, "index.html", "/item", "")
        .expect("warm render");
    assert!(warm.contains(r#""msg":{"id":99}"#), "unexpected: {warm}");

    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    let out = protocol
        .render_partial_json(&state_json, "index.html", "/item", "")
        .expect("measured render");
    let count = ALLOC_COUNT.load(Ordering::SeqCst);
    let allocated = ALLOC_BYTES.load(Ordering::SeqCst);
    assert!(out.contains(r#""msg":{"id":99}"#), "unexpected: {out}");
    assert!(
        count < 128 && allocated < 32 * 1024,
        "4,000 short escaped sibling keys must reuse key_scratch instead of allocating per key (count={count}, bytes={allocated})"
    );
}

#[test]
fn partial_navigation_counts_long_escaped_string_length_without_allocating_copy() {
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
                        key: "length".to_string(),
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

    // >256 KiB escaped string containing surrogate pairs (24,000 * 12 = 288 KiB encoded -> 96,000 UTF-8 bytes).
    let mut state_json = String::with_capacity(300 * 1024);
    state_json.push_str(r#"{"msg":""#);
    for _ in 0..24_000 {
        state_json.push_str(r#"\ud83d\ude42"#);
    }
    state_json.push_str(r#""}"#);
    assert!(state_json.len() > 256 * 1024);

    let warm = protocol
        .render_partial_json(&state_json, "index.html", "/item", "")
        .expect("warm render");
    assert!(
        warm.contains(r#""msg":{"length":96000}"#),
        "unexpected: {warm}"
    );

    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    let out = protocol
        .render_partial_json(&state_json, "index.html", "/item", "")
        .expect("measured render");
    let allocated = ALLOC_BYTES.load(Ordering::SeqCst);
    assert!(
        out.contains(r#""msg":{"length":96000}"#),
        "unexpected: {out}"
    );
    assert!(
        allocated < 32 * 1024,
        "sole .length read on >256 KiB escaped string must count bytes without allocating an unescaped copy (allocated {allocated} B)"
    );
}

#[test]
fn partial_navigation_deep_nested_object_and_indexed_array_single_pass() {
    let _guard = TEST_SERIAL.lock().unwrap();
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::route("/deep", "deep-card")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "deep-card".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<div>deep</div>")],
            contains_boundary: false,
        },
    );

    // 32-level alternating object/indexed-array path (`n.1.n.1...id`) wrapping a
    // large discarded sibling at the deepest level.
    let depth = 16usize;
    let mut path = Vec::with_capacity(depth * 2 + 1);
    for _ in 0..depth {
        path.push(HydrationReadField {
            key: "n".to_string(),
            array_index: None,
        });
        path.push(HydrationReadField {
            key: "1".to_string(),
            array_index: Some(1),
        });
    }
    path.push(HydrationReadField {
        key: "id".to_string(),
        array_index: None,
    });

    let mut ir = WebUIProtocol::new(fragments);
    ir.initial_state_strategy = InitialStateStrategy::Components as i32;
    ir.components.insert(
        "deep-card".to_string(),
        ComponentData {
            has_client_template: true,
            hydration_mode: StateProjectionMode::None as i32,
            navigation_mode: Some(StateProjectionMode::None as i32),
            ..Default::default()
        },
    );
    ir.hydration_reads.insert(
        "deep-card".to_string(),
        HydrationReadPlan {
            roots: vec![HydrationReadRoot {
                key: "msg".to_string(),
                node: 0,
                reaches_event: true,
            }],
            nodes: vec![HydrationReadNode {
                values: vec![HydrationReadPath {
                    path,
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

    let mut state_json = String::with_capacity(300 * 1024);
    state_json.push_str(r#"{"msg":"#);
    for _ in 0..depth {
        state_json.push_str(r#"{"n":[0,"#);
    }
    state_json.push_str(r#"{"id":7e1,"unused":["#);
    for i in 0..4_000 {
        if i > 0 {
            state_json.push(',');
        }
        state_json.push_str(r#"{"k":[1,2,3,"discarded"]}"#);
    }
    state_json.push_str("]}");
    for _ in 0..depth {
        state_json.push_str(r#",2]}"#);
    }
    state_json.push('}');

    let mut expected_msg = String::new();
    for _ in 0..depth {
        expected_msg.push_str(r#"{"n":[null,"#);
    }
    expected_msg.push_str(r#"{"id":7e1}"#);
    for _ in 0..depth {
        expected_msg.push_str(",null]}");
    }

    let warm = protocol
        .render_partial_json(&state_json, "index.html", "/deep", "")
        .expect("warm render");
    assert!(warm.contains(&expected_msg), "unexpected: {warm}");

    ALLOC_BYTES.store(0, Ordering::SeqCst);
    let out = protocol
        .render_partial_json(&state_json, "index.html", "/deep", "")
        .expect("measured render");
    let allocated = ALLOC_BYTES.load(Ordering::SeqCst);
    assert!(out.contains(&expected_msg), "unexpected: {out}");
    assert!(
        allocated < 32 * 1024,
        "deep 32-level object/array projection must scan in one pass with bounded scratch (allocated {allocated} B)"
    );
}

#[test]
fn partial_navigation_skips_covered_descendant_slots_on_overlapping_reads() {
    let _guard = TEST_SERIAL.lock().unwrap();
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::route("/overlap", "overlap-card")],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "overlap-card".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<div>overlap</div>")],
            contains_boundary: false,
        },
    );

    // 4,096 descendant reads (`msg.a.f0` .. `msg.a.f4095`) followed by whole-field
    // read (`msg.a`). Sorting shorter paths first ensures only 2 slots (`root`, `a`)
    // are allocated instead of 4,098.
    let mut values = Vec::with_capacity(4_097);
    for i in 0..4_096 {
        values.push(HydrationReadPath {
            path: vec![
                HydrationReadField {
                    key: "a".to_string(),
                    array_index: None,
                },
                HydrationReadField {
                    key: format!("f{i}"),
                    array_index: None,
                },
            ],
            truthy: false,
        });
    }
    values.push(HydrationReadPath {
        path: vec![HydrationReadField {
            key: "a".to_string(),
            array_index: None,
        }],
        truthy: false,
    });

    let mut ir = WebUIProtocol::new(fragments);
    ir.initial_state_strategy = InitialStateStrategy::Components as i32;
    ir.components.insert(
        "overlap-card".to_string(),
        ComponentData {
            has_client_template: true,
            hydration_mode: StateProjectionMode::None as i32,
            navigation_mode: Some(StateProjectionMode::None as i32),
            ..Default::default()
        },
    );
    ir.hydration_reads.insert(
        "overlap-card".to_string(),
        HydrationReadPlan {
            roots: vec![HydrationReadRoot {
                key: "msg".to_string(),
                node: 0,
                reaches_event: true,
            }],
            nodes: vec![HydrationReadNode {
                values,
                reads_event: true,
                ..Default::default()
            }],
            has_lazy_edges: false,
        },
    );

    let bytes = ir.to_bytes().expect("encode WUP2");
    let protocol = Protocol::from_bytes(&bytes).expect("decode WUP2");
    let state_json = r#"{"msg":{"a":{"f0":1e2,"f1":2},"drop":[1,2,3]}}"#;

    let warm = protocol
        .render_partial_json(state_json, "index.html", "/overlap", "")
        .expect("warm render");
    assert!(
        warm.contains(r#""msg":{"a":{"f0":1e2,"f1":2}}"#),
        "unexpected: {warm}"
    );

    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    let out = protocol
        .render_partial_json(state_json, "index.html", "/overlap", "")
        .expect("measured render");
    let count = ALLOC_COUNT.load(Ordering::SeqCst);
    let allocated = ALLOC_BYTES.load(Ordering::SeqCst);
    assert!(
        out.contains(r#""msg":{"a":{"f0":1e2,"f1":2}}"#),
        "unexpected: {out}"
    );
    // 4,098 RawSlots + their parent field table would allocate >1 MiB; with
    // prefix-first sorting only 2 RawSlots exist alongside the flat `todo`
    // buffer (~164 KiB for 4,097 Reads), keeping total allocations tiny.
    assert!(
        count < 64 && allocated < 224 * 1024,
        "whole-field parent read must skip allocating 4,096 covered descendant slots (count={count}, allocated={allocated} B)"
    );
}

#[test]
fn partial_navigation_deep_shared_ancestors_do_not_copy_reads_per_level() {
    let _guard = TEST_SERIAL.lock().unwrap();
    for use_arrays in [false, true] {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route("/deepwide", "deepwide-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "deepwide-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>deepwide</div>")],
                contains_boundary: false,
            },
        );

        // 4,096 reads sharing 64 object or indexed-array ancestors. Without
        // in-place subrange partitioning, retaining per-level copies allocates
        // 65 * 4,096 = 266,240 Reads (>10 MiB). With in-place partitioning,
        // `todo` stays at 4,096 Reads across all 64 levels.
        let depth = 64usize;
        let mut values = Vec::with_capacity(4_096);
        for i in 0..4_096 {
            let mut path = Vec::with_capacity(depth + 1);
            for d in 0..depth {
                if use_arrays {
                    path.push(HydrationReadField {
                        key: "0".to_string(),
                        array_index: Some(0),
                    });
                } else {
                    path.push(HydrationReadField {
                        key: format!("l{d}"),
                        array_index: None,
                    });
                }
            }
            path.push(HydrationReadField {
                key: format!("f{i}"),
                array_index: None,
            });
            values.push(HydrationReadPath {
                path,
                truthy: false,
            });
        }

        let mut ir = WebUIProtocol::new(fragments);
        ir.initial_state_strategy = InitialStateStrategy::Components as i32;
        ir.components.insert(
            "deepwide-card".to_string(),
            ComponentData {
                has_client_template: true,
                hydration_mode: StateProjectionMode::None as i32,
                navigation_mode: Some(StateProjectionMode::None as i32),
                ..Default::default()
            },
        );
        ir.hydration_reads.insert(
            "deepwide-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes: vec![HydrationReadNode {
                    values,
                    reads_event: true,
                    ..Default::default()
                }],
                has_lazy_edges: false,
            },
        );

        let bytes = ir.to_bytes().expect("encode WUP2");
        let protocol = Protocol::from_bytes(&bytes).expect("decode WUP2");

        let mut state_json = String::new();
        state_json.push_str(r#"{"msg":"#);
        for d in 0..depth {
            if use_arrays {
                state_json.push('[');
            } else {
                state_json.push_str(&format!(r#"{{"l{d}":"#));
            }
        }
        state_json.push_str(r#"{"f0":42,"drop":1}"#);
        for _ in 0..depth {
            state_json.push(if use_arrays { ']' } else { '}' });
        }
        state_json.push('}');

        let warm = protocol
            .render_partial_json(&state_json, "index.html", "/deepwide", "")
            .expect("warm render");
        assert!(warm.contains(r#"{"f0":42}"#), "unexpected: {warm}");

        ALLOC_BYTES.store(0, Ordering::SeqCst);
        let out = protocol
            .render_partial_json(&state_json, "index.html", "/deepwide", "")
            .expect("measured render");
        let allocated = ALLOC_BYTES.load(Ordering::SeqCst);
        assert!(out.contains(r#"{"f0":42}"#), "unexpected: {out}");
        assert!(
            allocated < 1024 * 1024,
            "64 shared {} ancestors over 4,096 reads must partition in-place without per-level copies or eager absent-leaf slots (allocated {allocated} B)",
            if use_arrays { "array" } else { "object" }
        );
    }
}
