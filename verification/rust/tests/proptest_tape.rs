// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use proptest::prelude::*;
use serde_json::{Map, Number, Value};
use webui_state::{find_state_by_dotted_path, JsonTapeBuf, StateSource};

fn arb_key() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("__proto__".to_string()),
        Just("0".to_string()),
        Just("2".to_string()),
        Just("10".to_string()),
        Just("length".to_string()),
        Just("a".to_string()),
        Just("z".to_string()),
        Just("k\"ey".to_string()),
        Just("café".to_string()),
        Just("🦀".to_string()),
        "[a-zA-Z_][a-zA-Z0-9_]{0,8}",
    ]
}

fn arb_string() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("hello".to_string()),
        Just("line\n\"quote\"\\slash/</script>".to_string()),
        Just("A\u{1F642}\u{00E9}\u{20AC}".to_string()),
        Just("0".to_string()),
        Just("-42.5".to_string()),
        ".{0,40}",
    ]
}

fn arb_json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-1_000_000i64..=1_000_000i64).prop_map(|n| Value::Number(Number::from(n))),
        (0u64..=1_000_000u64).prop_map(|n| Value::Number(Number::from(n))),
        (-1000.0f64..1000.0f64)
            .prop_filter("finite", |f| f.is_finite())
            .prop_filter_map("json float", |f| Number::from_f64(f).map(Value::Number)),
        arb_string().prop_map(Value::String),
    ];

    leaf.prop_recursive(3, 48, 8, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::vec((arb_key(), inner), 0..8).prop_map(|entries| {
                let mut map = Map::new();
                for (k, v) in entries {
                    map.insert(k, v);
                }
                Value::Object(map)
            }),
        ]
    })
}

fn arb_root_object() -> impl Strategy<Value = Value> {
    prop::collection::vec((arb_key(), arb_json_value()), 0..24).prop_map(|entries| {
        let mut map = Map::new();
        for (k, v) in entries {
            map.insert(k, v);
        }
        Value::Object(map)
    })
}

proptest! {
    #[test]
    fn json_tape_matches_serde_value_semantics(root in arb_root_object()) {
        let raw = match serde_json::to_string(&root) {
            Ok(s) => s,
            Err(err) => return Err(TestCaseError::fail(format!("serialize failed: {err}"))),
        };

        let mut buf = JsonTapeBuf::new();
        let tape = match buf.parse(&raw) {
            Ok(t) => t,
            Err(err) => return Err(TestCaseError::fail(format!("tape parse failed: {err} on {raw}"))),
        };

        let val_ref = root.as_state_ref();
        let tape_ref = tape.as_state_ref();
        prop_assert_eq!(tape_ref.is_truthy(), val_ref.is_truthy());
        prop_assert!(tape_ref.json_equals(val_ref));
        prop_assert!(val_ref.json_equals(tape_ref));

        // Canonical JSON output must match serde_json serialization of the tape byte-for-byte,
        // and re-parsing the canonical bytes into a second JsonTape must yield an equal state tree.
        let mut canonical = Vec::new();
        let wrote = match tape.root().write_tape_canonical_json(&mut canonical) {
            Ok(ok) => ok,
            Err(err) => return Err(TestCaseError::fail(format!("canonical write failed: {err}"))),
        };
        prop_assert!(wrote);
        let canonical_str = match std::str::from_utf8(&canonical) {
            Ok(s) => s,
            Err(err) => return Err(TestCaseError::fail(format!("non-utf8 canonical json: {err}"))),
        };
        let expected_canonical = match serde_json::to_string(&tape.as_state_ref()) {
            Ok(s) => s,
            Err(err) => return Err(TestCaseError::fail(format!("tape serde serialize failed: {err}"))),
        };
        prop_assert_eq!(canonical_str, expected_canonical.as_str());

        let mut reparse_buf = JsonTapeBuf::new();
        let reparsed_tape = match reparse_buf.parse(canonical_str) {
            Ok(t) => t,
            Err(err) => return Err(TestCaseError::fail(format!("canonical json invalid: {err}: {canonical_str}"))),
        };
        prop_assert!(reparsed_tape.as_state_ref().json_equals(tape_ref));

        // Dotted-path lookups and UTF-8 `.length` must match identically across all top-level keys.
        if let Some(obj) = root.as_object() {
            for (k, v) in obj {
                if k.contains('.') || k.is_empty() {
                    continue;
                }
                let expected = find_state_by_dotted_path(k, &root);
                let actual = find_state_by_dotted_path(k, &tape);
                prop_assert_eq!(actual.is_some(), expected.is_some(), "key={}", k);
                if let (Some(a), Some(e)) = (actual, expected) {
                    prop_assert!(a.json_equals(e), "value mismatch for key={}", k);
                    prop_assert_eq!(a.is_truthy(), e.is_truthy(), "truthy mismatch for key={}", k);
                }

                // Check `.length` synthetic path for strings and arrays.
                let len_path = format!("{k}.length");
                let expected_len = find_state_by_dotted_path(&len_path, &root);
                let actual_len = find_state_by_dotted_path(&len_path, &tape);
                prop_assert_eq!(actual_len.is_some(), expected_len.is_some(), "path={}", len_path);
                if let (Some(a), Some(e)) = (actual_len, expected_len) {
                    prop_assert!(a.json_equals(e), "length mismatch for path={}", len_path);
                }
                if let Value::String(s) = v {
                    if let Some(a) = actual_len {
                        prop_assert_eq!(a.as_u64(), Some(s.len() as u64), "string .length must equal UTF-8 byte len");
                    }
                }
            }
        }
    }

    #[test]
    fn json_tape_never_panics_on_arbitrary_input(raw in "\\PC{0,120}") {
        let mut buf = JsonTapeBuf::new();
        let tape_res = buf.parse(&raw);
        let serde_res = serde_json::from_str::<Value>(&raw);
        // Whenever both succeed, their equality and truthiness must agree.
        if let (Ok(tape), Ok(val)) = (tape_res, serde_res) {
            prop_assert_eq!(tape.as_state_ref().is_truthy(), val.as_state_ref().is_truthy());
            prop_assert!(tape.as_state_ref().json_equals(val.as_state_ref()));
        }
    }
}
