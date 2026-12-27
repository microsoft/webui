// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use serde_json::json;
use std::hint::black_box;
use webui_state::{
    find_state_by_dotted_path, find_value_by_dotted_path, JsonTapeBuf, OwnedJsonTape,
    PatchedStateObject, StateObject, StateSource, WebUIState,
};

fn state_path_depth_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("state_path_depth");

    // Flat: 1 level
    let flat_state = json!({"name": "Alice"});
    group.bench_function("depth_1", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("name"), black_box(&flat_state)));
    });

    // Shallow: 2 levels
    let shallow_state = json!({"user": {"name": "Alice"}});
    group.bench_function("depth_2", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("user.name"), black_box(&shallow_state)));
    });

    // Medium: 3 levels (common in real apps: item.property.value)
    let medium_state = json!({"user": {"profile": {"name": "Alice"}}});
    group.bench_function("depth_3", |b| {
        b.iter(|| {
            find_value_by_dotted_path(black_box("user.profile.name"), black_box(&medium_state))
        });
    });

    // Deep: 5 levels
    let deep_state = json!({"a": {"b": {"c": {"d": {"name": "Alice"}}}}});
    group.bench_function("depth_5", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("a.b.c.d.name"), black_box(&deep_state)));
    });

    // Very deep: 8 levels
    let very_deep_state = json!({"a": {"b": {"c": {"d": {"e": {"f": {"g": {"name": "Alice"}}}}}}}});
    group.bench_function("depth_8", |b| {
        b.iter(|| {
            find_value_by_dotted_path(black_box("a.b.c.d.e.f.g.name"), black_box(&very_deep_state))
        });
    });

    group.finish();
}

fn state_value_types_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("state_value_types");

    let state = json!({
        "str_val": "hello world",
        "num_val": 42,
        "bool_val": true,
        "null_val": null,
        "arr_val": [1, 2, 3, 4, 5],
        "obj_val": {"key": "value", "nested": {"deep": true}},
    });

    // String value (most common in templates)
    group.bench_function("string", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("str_val"), black_box(&state)));
    });

    // Number value
    group.bench_function("number", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("num_val"), black_box(&state)));
    });

    // Boolean value
    group.bench_function("boolean", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("bool_val"), black_box(&state)));
    });

    // Array value (clone cost)
    group.bench_function("array", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("arr_val"), black_box(&state)));
    });

    // Object value (clone cost)
    group.bench_function("object", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("obj_val"), black_box(&state)));
    });

    group.finish();
}

fn state_length_property_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("state_length_property");

    // Array .length — common in templates for "{{items.length}} items"
    let arr_state = json!({"items": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]});
    group.bench_function("array_length", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("items.length"), black_box(&arr_state)));
    });

    // String .length
    let str_state = json!({"title": "Hello World"});
    group.bench_function("string_length", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("title.length"), black_box(&str_state)));
    });

    // Nested array .length
    let nested_state = json!({"data": {"results": [1, 2, 3]}});
    group.bench_function("nested_array_length", |b| {
        b.iter(|| {
            find_value_by_dotted_path(black_box("data.results.length"), black_box(&nested_state))
        });
    });

    group.finish();
}

fn state_missing_paths_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("state_missing_paths");

    let state = json!({
        "user": {
            "profile": {
                "name": "Alice"
            }
        }
    });

    // Miss at first level — fast return
    group.bench_function("miss_first_level", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("nonexistent"), black_box(&state)));
    });

    // Miss at second level
    group.bench_function("miss_second_level", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("user.missing"), black_box(&state)));
    });

    // Miss at third level (after successful traversal)
    group.bench_function("miss_third_level", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("user.profile.missing"), black_box(&state)));
    });

    // Path through scalar — trying to traverse into a string
    group.bench_function("through_scalar", |b| {
        b.iter(|| {
            find_value_by_dotted_path(black_box("user.profile.name.first"), black_box(&state))
        });
    });

    group.finish();
}

fn state_large_object_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("state_large_object");

    // Build a state with many top-level keys
    let mut obj = serde_json::Map::with_capacity(100);
    for idx in 0..100 {
        obj.insert(format!("key_{idx}"), json!(format!("value_{idx}")));
    }
    // Add the target key at the end
    obj.insert("target".to_string(), json!("found"));
    let large_state = serde_json::Value::Object(obj);

    // Lookup early key
    group.bench_function("early_key", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("key_0"), black_box(&large_state)));
    });

    // Lookup late key
    group.bench_function("late_key", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("target"), black_box(&large_state)));
    });

    // Lookup middle key
    group.bench_function("middle_key", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("key_50"), black_box(&large_state)));
    });

    // Missing key in large object
    group.bench_function("missing_key", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("nonexistent"), black_box(&large_state)));
    });

    group.finish();
}

fn state_loop_simulation_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("state_loop_simulation");

    // Simulate what the handler does in a for-loop: repeated lookups on per-item state
    let items: Vec<serde_json::Value> = (0..100)
        .map(|i| {
            json!({
                "id": i,
                "name": format!("Item {i}"),
                "enabled": i % 2 == 0
            })
        })
        .collect();

    // Simulate looking up item.name for each item (like the handler does)
    group.bench_with_input(BenchmarkId::new("item_lookup", 100), &items, |b, items| {
        b.iter(|| {
            for item in items.iter() {
                let _ = find_value_by_dotted_path(black_box("name"), black_box(item));
            }
        });
    });

    // Simulate looking up nested property per item
    let nested_items: Vec<serde_json::Value> = (0..100)
        .map(|i| {
            json!({
                "data": {
                    "label": format!("Label {i}")
                }
            })
        })
        .collect();

    group.bench_with_input(
        BenchmarkId::new("nested_item_lookup", 100),
        &nested_items,
        |b, items| {
            b.iter(|| {
                for item in items.iter() {
                    let _ = find_value_by_dotted_path(black_box("data.label"), black_box(item));
                }
            });
        },
    );

    group.finish();
}

#[derive(WebUIState)]
struct BenchProfile {
    name: &'static str,
}

#[derive(WebUIState)]
struct BenchUser {
    profile: BenchProfile,
}

#[derive(WebUIState)]
struct BenchRoot {
    user: BenchUser,
    items: Vec<i64>,
}

fn state_source_comparison_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("state_source_comparison");

    let json_str = r#"{"user":{"profile":{"name":"Alice"}},"items":[1,2,3,4,5,6,7,8,9,10]}"#;
    let value: serde_json::Value = serde_json::from_str(json_str).expect("valid json");
    let owned_tape = OwnedJsonTape::parse_str(json_str).expect("valid tape");
    let tape = owned_tape.as_tape();
    let typed = BenchRoot {
        user: BenchUser {
            profile: BenchProfile { name: "Alice" },
        },
        items: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
    };

    group.bench_function("depth3_value_owned", |b| {
        b.iter(|| find_value_by_dotted_path(black_box("user.profile.name"), black_box(&value)));
    });
    group.bench_function("depth3_value_state_ref", |b| {
        b.iter(|| find_state_by_dotted_path(black_box("user.profile.name"), black_box(&value)));
    });
    group.bench_function("depth3_tape_state_ref", |b| {
        b.iter(|| find_state_by_dotted_path(black_box("user.profile.name"), black_box(&tape)));
    });
    group.bench_function("depth3_derived_struct", |b| {
        b.iter(|| find_state_by_dotted_path(black_box("user.profile.name"), black_box(&typed)));
    });

    group.bench_function("length_value_state_ref", |b| {
        b.iter(|| find_state_by_dotted_path(black_box("items.length"), black_box(&value)));
    });
    group.bench_function("length_tape_state_ref", |b| {
        b.iter(|| find_state_by_dotted_path(black_box("items.length"), black_box(&tape)));
    });
    group.bench_function("length_derived_struct", |b| {
        b.iter(|| find_state_by_dotted_path(black_box("items.length"), black_box(&typed)));
    });

    // Large JSON parse comparison (~70 KB, 100 contacts-like objects)
    let large_items: Vec<serde_json::Value> = (0..100)
        .map(|i| {
            json!({
                "id": i,
                "firstName": "Sarah",
                "lastName": "Chen",
                "email": format!("sarah.chen.{i}@example.com"),
                "phone": "+1 (555) 111-2222",
                "company": "Contoso Ltd",
                "group": "Work",
                "favorite": i % 3 == 0,
                "initials": "SC",
                "avatarColor": "#4A90D9",
                "notes": format!("Contact note for record {i}"),
                "address": "100 Main St, Seattle, WA 98101"
            })
        })
        .collect();
    let large_json = serde_json::to_string(&json!({ "contacts": large_items })).expect("serialize");

    group.bench_function("parse_100_records_serde_value", |b| {
        b.iter(|| {
            let v: serde_json::Value =
                serde_json::from_str(black_box(&large_json)).expect("parse value");
            black_box(v);
        });
    });
    group.bench_function("parse_100_records_json_tape_reuse", |b| {
        let mut buf = JsonTapeBuf::new();
        b.iter(|| {
            let t = buf.parse(black_box(&large_json)).expect("parse tape");
            black_box(t);
        });
    });

    group.finish();
}

fn build_keyed_json_map(prefix: &str, count: usize, start: usize) -> serde_json::Value {
    let mut map = serde_json::Map::with_capacity(count);
    for i in start..start + count {
        map.insert(format!("{prefix}_{i:04}"), json!(i));
    }
    serde_json::Value::Object(map)
}

fn patched_state_object_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("patched_state_object");

    // Small/typical override-only (10 base keys, 2 overridden keys) on Json and Tape.
    let small_base_val = build_keyed_json_map("k", 10, 0);
    let small_patch_override_val = build_keyed_json_map("k", 2, 0);
    let small_base_tape =
        OwnedJsonTape::parse_str(&serde_json::to_string(&small_base_val).expect("serialize"))
            .expect("tape");
    let small_patch_override_tape = OwnedJsonTape::parse_str(
        &serde_json::to_string(&small_patch_override_val).expect("serialize"),
    )
    .expect("tape");

    group.bench_function("small_override_only/json", |b| {
        let base_obj = small_base_val.as_state_ref().as_object().expect("base obj");
        let patch_obj = small_patch_override_val
            .as_state_ref()
            .as_object()
            .expect("patch obj");
        b.iter(|| {
            let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
            black_box(patched.state_len());
        });
    });

    group.bench_function("small_override_only/tape", |b| {
        let base_t = small_base_tape.as_tape();
        let patch_t = small_patch_override_tape.as_tape();
        let base_obj = base_t.root().as_object().expect("base obj");
        let patch_obj = patch_t.root().as_object().expect("patch obj");
        b.iter(|| {
            let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
            black_box(patched.state_len());
        });
    });

    // Small/typical mixed (10 base keys, 2 override + 2 extra keys) on Json and Tape.
    let small_patch_mixed_val = json!({"k_0000": 99, "k_0001": 100, "extra_a": 1, "extra_z": 2});
    let small_patch_mixed_tape = OwnedJsonTape::parse_str(
        &serde_json::to_string(&small_patch_mixed_val).expect("serialize"),
    )
    .expect("tape");

    group.bench_function("small_mixed_new_and_iter/json", |b| {
        let base_obj = small_base_val.as_state_ref().as_object().expect("base obj");
        let patch_obj = small_patch_mixed_val
            .as_state_ref()
            .as_object()
            .expect("patch obj");
        b.iter(|| {
            let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
            let mut count = 0usize;
            patched.state_for_each_entry(&mut |k, v| {
                count += k.len() + usize::from(v.is_truthy());
            });
            black_box(count);
        });
    });

    group.bench_function("small_mixed_new_and_iter/tape", |b| {
        let base_t = small_base_tape.as_tape();
        let patch_t = small_patch_mixed_tape.as_tape();
        let base_obj = base_t.root().as_object().expect("base obj");
        let patch_obj = patch_t.root().as_object().expect("patch obj");
        b.iter(|| {
            let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
            let mut count = 0usize;
            patched.state_for_each_entry_with_raw(&mut |k, raw, _| {
                count += k.len() + raw.map_or(0, str::len);
            });
            black_box(count);
        });
    });

    // Large objects (base = 500 keys, patch = 100 override + 100 new keys) — exposes O(N^2) vs O(N).
    for &n in &[100usize, 500] {
        let base_val = build_keyed_json_map("key", n, 0);
        let mut patch_map = serde_json::Map::with_capacity(n / 2);
        for i in 0..(n / 4) {
            patch_map.insert(format!("key_{i:04}"), json!(i + 10_000));
        }
        for i in 0..(n / 4) {
            patch_map.insert(format!("added_{i:04}"), json!(i));
        }
        let patch_val = serde_json::Value::Object(patch_map);
        let base_tape =
            OwnedJsonTape::parse_str(&serde_json::to_string(&base_val).expect("serialize"))
                .expect("tape");
        let patch_tape =
            OwnedJsonTape::parse_str(&serde_json::to_string(&patch_val).expect("serialize"))
                .expect("tape");

        group.bench_with_input(BenchmarkId::new("new_only/json", n), &n, |b, _| {
            let base_obj = base_val.as_state_ref().as_object().expect("base obj");
            let patch_obj = patch_val.as_state_ref().as_object().expect("patch obj");
            b.iter(|| {
                let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
                black_box(patched.state_len());
            });
        });

        group.bench_with_input(BenchmarkId::new("new_and_iter/json", n), &n, |b, _| {
            let base_obj = base_val.as_state_ref().as_object().expect("base obj");
            let patch_obj = patch_val.as_state_ref().as_object().expect("patch obj");
            b.iter(|| {
                let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
                let mut count = 0usize;
                patched.state_for_each_entry(&mut |k, v| {
                    count += k.len() + usize::from(v.is_truthy());
                });
                black_box(count);
            });
        });

        group.bench_with_input(BenchmarkId::new("new_only/tape", n), &n, |b, _| {
            let base_t = base_tape.as_tape();
            let patch_t = patch_tape.as_tape();
            let base_obj = base_t.root().as_object().expect("base obj");
            let patch_obj = patch_t.root().as_object().expect("patch obj");
            b.iter(|| {
                let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
                black_box(patched.state_len());
            });
        });

        group.bench_with_input(BenchmarkId::new("new_and_iter_raw/tape", n), &n, |b, _| {
            let base_t = base_tape.as_tape();
            let patch_t = patch_tape.as_tape();
            let base_obj = base_t.root().as_object().expect("base obj");
            let patch_obj = patch_t.root().as_object().expect("patch obj");
            b.iter(|| {
                let patched = PatchedStateObject::new(black_box(base_obj), black_box(patch_obj));
                let mut count = 0usize;
                patched.state_for_each_entry_with_raw(&mut |k, raw, _| {
                    count += k.len() + raw.map_or(0, str::len);
                });
                black_box(count);
            });
        });
    }

    group.finish();
}

criterion_group!(
    benches,
    state_path_depth_bench,
    state_value_types_bench,
    state_length_property_bench,
    state_missing_paths_bench,
    state_large_object_bench,
    state_loop_simulation_bench,
    state_source_comparison_bench,
    patched_state_object_bench
);
criterion_main!(benches);
