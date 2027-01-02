// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

pub mod json_writer;
mod owned;
mod patched;
#[doc(hidden)]
pub mod small_sort;
mod source;
mod tape;
mod typed;

#[cfg(feature = "serde-json")]
use std::borrow::Cow;
#[cfg(feature = "serde-json")]
use std::sync::LazyLock;

#[cfg(feature = "serde-json")]
use serde_json::Value;

pub use json_writer::{
    write_json_bool, write_json_f64, write_json_i64, write_json_str, write_json_u64,
    write_state_ref_json,
};
pub use owned::{OwnedNumber, OwnedObject, OwnedValue};
pub use patched::PatchedStateObject;
pub use source::{
    float_equals_i64, float_equals_u64, format_i64_bytes, format_u64_bytes, StateArrayIter,
    StateArrayRef, StateKind, StateObject, StateObjectRef, StateRef, StateSeq, StateSource,
};
#[doc(hidden)]
pub use tape::LINEAR_OBJECT_MAX as TAPE_LINEAR_OBJECT_MAX;
pub use tape::{
    decoded_json_string_len, unescape_json_string, unescape_json_string_into,
    with_thread_local_tape, JsonTape, JsonTapeBuf, OwnedJsonTape, TapeError,
    MAX_RETAINED_TAPE_BYTES,
};
#[doc(hidden)]
pub use typed::{
    field_key_hash, FieldProbe, FieldTag, IntoFallbackStateRef, IterProbe, LengthProbe,
    PresentProbe, TypedAbsent, TypedAbsentFallback, TypedDynRef, TypedEither, TypedField,
    TypedFieldFallback, TypedFieldLookup, TypedIterLookup, TypedIterOutcome, TypedIterable,
    TypedLength, TypedLengthFallback, TypedLengthLookup, TypedMaybe, TypedPresence,
    TypedPresentKeep, TypedStateFieldFallback, TypedStateIterFallback, TypedStateLengthFallback,
};
#[cfg(feature = "derive")]
pub use webui_state_derive::WebUIState;

#[cfg(feature = "derive")]
#[doc(hidden)]
pub mod __derive {
    pub use webui_state_derive::{WebUIStateFacade, WebUIStateHandler};
}

/// Returns whether the active `serde_json::Map` preserves insertion order
/// (`serde_json/preserve_order` enabled via Cargo feature unification) rather
/// than sorting keys lexicographically.
#[must_use]
#[inline]
#[cfg(feature = "serde-json")]
pub fn serde_json_preserves_order() -> bool {
    static PRESERVES: LazyLock<bool> = LazyLock::new(|| {
        let mut map = serde_json::Map::new();
        map.insert("b".to_string(), Value::Null);
        map.insert("a".to_string(), Value::Null);
        map.keys().next().is_some_and(|k| k == "b")
    });
    *PRESERVES
}

/// Without `serde-json`, objects always use canonical lexicographical key order
/// (allowing LLVM to constant-fold and eliminate preserve-order code paths).
#[must_use]
#[inline]
#[cfg(not(feature = "serde-json"))]
pub const fn serde_json_preserves_order() -> bool {
    false
}

#[cfg(feature = "serde-json")]
use source::json_object_member;
use source::StateRefRepr;
#[cfg(all(test, feature = "serde-json"))]
use source::LINEAR_MEMBER_LOOKUP_MAX;

/// Finds a value in any [`StateSource`] by dotted path, returning a zero-copy
/// [`StateRef`] with zero heap allocations (including for synthetic `.length`).
#[must_use]
#[inline]
pub fn find_state_by_dotted_path<'a, S: StateSource + ?Sized>(
    path: &str,
    state: &'a S,
) -> Option<StateRef<'a>> {
    find_in_state_ref(path, state.as_state_ref())
}

/// Finds a value starting from a [`StateRef`] by dotted path without allocating.
///
/// Dispatches once on the backing container representation so `serde_json::Value`
/// paths stay on `&Value` (8 bytes) and `JsonTape` paths stay on `u32` node indices
/// (4 bytes) across all path segments, converting to `StateRef` only once at the leaf.
#[must_use]
#[inline]
pub fn find_in_state_ref<'a>(path: &str, current: StateRef<'a>) -> Option<StateRef<'a>> {
    match current.0 {
        #[cfg(feature = "serde-json")]
        StateRefRepr::JsonObject(map) => find_in_json_map(path, map),
        StateRefRepr::TapeObject(obj) => obj.lookup_dotted_path(path),
        StateRefRepr::DynObject(obj) => find_in_dyn_object(path, obj),
        #[cfg(feature = "serde-json")]
        StateRefRepr::JsonArray(arr) => {
            (path.split('.').next() == Some("length")).then(|| StateRef::uint(arr.len() as u64))
        }
        StateRefRepr::TapeArray(arr) => {
            (path.split('.').next() == Some("length")).then(|| StateRef::uint(arr.len() as u64))
        }
        StateRefRepr::DynArray(arr) => (path.split('.').next() == Some("length"))
            .then(|| StateRef::uint(arr.state_len() as u64)),
        StateRefRepr::Str(s) => {
            (path.split('.').next() == Some("length")).then(|| StateRef::uint(s.len() as u64))
        }
        _ => None,
    }
}

#[cfg(feature = "serde-json")]
#[inline]
fn find_in_json_map<'a>(
    path: &str,
    map: &'a serde_json::Map<String, Value>,
) -> Option<StateRef<'a>> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut current: &Value = json_object_member(map, first)?;
    for part in parts {
        match current {
            Value::Object(inner) => {
                current = json_object_member(inner, part)?;
            }
            Value::Array(arr) if part == "length" => {
                return Some(StateRef::uint(arr.len() as u64));
            }
            Value::String(s) if part == "length" => {
                return Some(StateRef::uint(s.len() as u64));
            }
            _ => return None,
        }
    }
    Some(StateRef::from_json_value(current))
}

#[inline]
fn find_in_dyn_object<'a>(path: &str, obj: &'a dyn StateObject) -> Option<StateRef<'a>> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut current = obj.state_get(first)?;
    for part in parts {
        match current.0 {
            StateRefRepr::DynObject(inner) => current = inner.state_get(part)?,
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonObject(map) => {
                current = StateRef::from_json_value(json_object_member(map, part)?);
            }
            StateRefRepr::TapeObject(tape_obj) => current = tape_obj.get(part)?,
            StateRefRepr::DynArray(arr) if part == "length" => {
                return Some(StateRef::uint(arr.state_len() as u64));
            }
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonArray(arr) if part == "length" => {
                return Some(StateRef::uint(arr.len() as u64));
            }
            StateRefRepr::TapeArray(arr) if part == "length" => {
                return Some(StateRef::uint(arr.len() as u64));
            }
            StateRefRepr::Str(s) if part == "length" => {
                return Some(StateRef::uint(s.len() as u64));
            }
            _ => return None,
        }
    }
    Some(current)
}

/// Finds a value in a JSON object by dotted path and returns a borrowed value when possible.
///
/// Most lookups borrow directly from `state`. Synthetic values such as array
/// and string `.length` are returned as owned values because they do not exist
/// in the source JSON tree.
#[cfg(feature = "serde-json")]
#[must_use]
pub fn find_value_by_dotted_path_ref<'a>(path: &str, state: &'a Value) -> Option<Cow<'a, Value>> {
    let mut current_value: &Value = state;

    for part in path.split('.') {
        match current_value {
            Value::Object(map) => {
                current_value = json_object_member(map, part)?;
            }
            Value::Array(arr) if part == "length" => {
                return Some(Cow::Owned(Value::Number(serde_json::Number::from(
                    arr.len(),
                ))));
            }
            Value::String(s) if part == "length" => {
                return Some(Cow::Owned(Value::Number(serde_json::Number::from(s.len()))));
            }
            _ => return None,
        }
    }

    Some(Cow::Borrowed(current_value))
}

/// Finds a value in a JSON object by dotted path and returns an owned value.
///
/// Prefer [`find_value_by_dotted_path_ref`] in render-time hot paths so state
/// values can be borrowed without cloning.
#[cfg(feature = "serde-json")]
#[must_use]
pub fn find_value_by_dotted_path(path: &str, state: &Value) -> Option<Value> {
    find_value_by_dotted_path_ref(path, state).map(Cow::into_owned)
}

#[cfg(all(test, feature = "serde-json"))]
mod tests {
    use super::*;
    use webui_test_utils::test_json;

    #[test]
    fn test_find_value_by_dotted_path() {
        // Create a JSON object
        let data = test_json!({
            "name": {
                "first": "John",
                "last": "Doe"
            },
            "favorite": {
                "categories": {
                    "movies": ["The Matrix", "The Godfather"],
                    "music": ["Jazz", "Blues"]
                }
            },
            "age": 30
        });

        // Test a successful path
        let value = find_value_by_dotted_path("name.first", &data);
        assert_eq!(
            value,
            Some(Value::String("John".to_string())),
            "Failed to get string."
        );

        // Test a path that leads to single string
        let value = find_value_by_dotted_path("age", &data);
        assert_eq!(
            value,
            Some(Value::Number(serde_json::Number::from(30))),
            "Failed to get number."
        );

        // Test a path that leads to an array
        let value = find_value_by_dotted_path("favorite.categories.music", &data);
        assert_eq!(
            value,
            Some(Value::Array(vec![
                Value::String("Jazz".to_string()),
                Value::String("Blues".to_string())
            ])),
            "Failed to get array."
        );

        // Test a non-existent path
        let value = find_value_by_dotted_path("name.middle", &data);
        assert_eq!(value, None, "Failed to handle non-existent path.");

        // Test a path that leads to a non-object value
        let value = find_value_by_dotted_path("age.years", &data);
        assert_eq!(
            value, None,
            "Failed to handle path that leads to a non-object value."
        );

        // Get length of array.
        let value = find_value_by_dotted_path("favorite.categories.music.length", &data);
        assert_eq!(
            value,
            Some(Value::Number(serde_json::Number::from(2))),
            "Failed to get length of array."
        );
    }

    #[test]
    fn test_empty_string_path() {
        let data = test_json!({ "key": "value" });
        let value = find_value_by_dotted_path("", &data);
        assert_eq!(value, None);
    }

    #[test]
    fn write_tape_canonical_json_matches_serde_json_on_unsorted_escaped_and_nested_inputs() {
        let inputs = [
            r#"{"z":1,"a":"hello","m":[true,false,null,-42,3.5]}"#,
            r#"{"items":[{"id":1,"title":"line\n\"quote\"","tags":["b","a"]},{"z":1e2,"a":"\u0041","k\"ey":"v/slash"}]}"#,
            r#"{"nested":{"emptyObj":{},"emptyArr":[],"wide":{"k20":20,"k01":1,"k15":15,"k02":2,"k19":19,"k03":3,"k18":18,"k04":4,"k17":17,"k05":5,"k16":16,"k06":6,"k14":14,"k07":7,"k13":13,"k08":8,"k12":12,"k09":9,"k11":11,"k10":10}}}"#,
            r#"[{"b":2,"a":1},{"d":"🦀","c":"é"}]"#,
        ];
        let mut buf = JsonTapeBuf::new();
        for raw in inputs {
            let tape = buf.parse(raw).expect("parse tape");
            let expected = serde_json::to_string(&tape.as_state_ref()).expect("serialize tape");
            let mut out = Vec::new();
            assert!(tape
                .root()
                .write_tape_canonical_json(&mut out)
                .expect("write"));
            let written = std::str::from_utf8(&out).expect("utf8");
            assert_eq!(written, expected, "input={raw}");
            let parsed_written: Value = serde_json::from_str(written).expect("valid output json");
            let parsed_raw: Value = serde_json::from_str(raw).expect("valid input json");
            assert_eq!(
                parsed_written.as_object().map(serde_json::Map::len),
                parsed_raw.as_object().map(serde_json::Map::len),
                "input={raw}"
            );
        }
    }

    #[test]
    fn test_numeric_string_token() {
        let data = test_json!({ "numeric_string": "123" });
        let value = find_value_by_dotted_path("numeric_string", &data);
        assert_eq!(value, Some(Value::String("123".to_string())));
    }

    #[test]
    fn test_length_on_empty_list() {
        let data = test_json!({ "empty_list": [] });
        let value = find_value_by_dotted_path("empty_list.length", &data);
        assert_eq!(value, Some(Value::Number(serde_json::Number::from(0))));
    }

    #[test]
    fn test_member_lookup_on_both_sides_of_linear_limit() {
        for size in [LINEAR_MEMBER_LOOKUP_MAX, LINEAR_MEMBER_LOOKUP_MAX + 1] {
            let mut map = serde_json::Map::new();
            for index in 0..size {
                map.insert(format!("key{index}"), Value::from(index));
            }
            let data = Value::Object(map);
            for index in 0..size {
                assert_eq!(
                    find_value_by_dotted_path(&format!("key{index}"), &data),
                    Some(Value::from(index)),
                    "size {size}"
                );
            }
            assert_eq!(find_value_by_dotted_path("key", &data), None, "size {size}");
        }
    }

    #[test]
    fn test_length_named_property() {
        let data = test_json!({
            "nestedlength": {
                "length": "some value"
            }
        });
        let value = find_value_by_dotted_path("nestedlength.length", &data);
        assert_eq!(value, Some(Value::String("some value".to_string())));
    }

    #[test]
    fn test_nonexistent_path_with_length() {
        let data = test_json!({ "existing": "value" });
        let value = find_value_by_dotted_path("non_existent.length", &data);
        assert_eq!(value, None);
    }

    #[test]
    fn test_length_on_string() {
        let data = test_json!({ "str_val": "hello" });
        let value = find_value_by_dotted_path("str_val.length", &data);
        assert_eq!(value, Some(Value::Number(serde_json::Number::from(5))));
    }

    #[test]
    fn test_string_length_counts_utf8_bytes() {
        for (text, bytes) in [("Name", 4), ("A\u{1f642}", 5), ("", 0)] {
            let data = test_json!({ "string_value": text });
            let value = find_value_by_dotted_path("string_value.length", &data);
            assert_eq!(value, Some(Value::Number(serde_json::Number::from(bytes))));
        }
    }

    #[test]
    fn test_digits2_integer_formatters_cover_boundaries() {
        let mut u_buf = [0u8; 20];
        let mut s_buf = [0u8; 48];
        for n in [
            0u64,
            1,
            9,
            10,
            11,
            99,
            100,
            999,
            1_000,
            9_999,
            10_000,
            999_999_999,
            u64::MAX / 2,
            u64::MAX - 1,
            u64::MAX,
        ] {
            let expected = n.to_string();
            assert_eq!(format_u64_bytes(n, &mut u_buf), expected.as_bytes());
            assert_eq!(
                StateRef::uint(n).format_plain_scalar(&mut s_buf),
                Some(expected.as_str())
            );
        }

        let mut i_buf = [0u8; 21];
        for n in [
            i64::MIN,
            i64::MIN + 1,
            -1000,
            -100,
            -99,
            -10,
            -9,
            -1,
            0,
            1,
            9,
            10,
            99,
            100,
            i64::MAX - 1,
            i64::MAX,
        ] {
            let expected = n.to_string();
            assert_eq!(format_i64_bytes(n, &mut i_buf), expected.as_bytes());
            assert_eq!(
                StateRef::int(n).format_plain_scalar(&mut s_buf),
                Some(expected.as_str())
            );
        }
    }

    #[test]
    fn test_array_index_not_resolved() {
        let data = test_json!({
            "foo": {
                "bar": [10, 20, 30]
            }
        });
        let value = find_value_by_dotted_path("foo.bar.0", &data);
        assert_eq!(value, None);
    }

    #[test]
    fn test_negative_array_index_not_resolved() {
        let data = test_json!({
            "foo": {
                "bar": [10, 20, 30]
            }
        });
        let value = find_value_by_dotted_path("foo.bar.-1", &data);
        assert_eq!(value, None);
    }

    #[test]
    fn test_numeric_property_on_object() {
        let data = test_json!({
            "foo": {
                "barObj": {
                    "0": "not an array"
                }
            }
        });
        let value = find_value_by_dotted_path("foo.barObj.0", &data);
        assert_eq!(value, Some(Value::String("not an array".to_string())));
    }

    #[test]
    fn test_property_value_zero() {
        let data = test_json!({
            "foo": {
                "zero": 0
            }
        });
        let value = find_value_by_dotted_path("foo.zero", &data);
        assert_eq!(value, Some(Value::Number(serde_json::Number::from(0))));
    }

    #[test]
    fn test_property_value_false() {
        let data = test_json!({
            "foo": {
                "isFalse": false
            }
        });
        let value = find_value_by_dotted_path("foo.isFalse", &data);
        assert_eq!(value, Some(Value::Bool(false)));
    }

    #[test]
    fn test_property_value_empty_string() {
        let data = test_json!({
            "foo": {
                "empty": ""
            }
        });
        let value = find_value_by_dotted_path("foo.empty", &data);
        assert_eq!(value, Some(Value::String("".to_string())));
    }

    #[test]
    fn test_deeply_nested_property() {
        let data = test_json!({
            "a": {
                "b": {
                    "c": {
                        "d": {
                            "e": {
                                "f": 42
                            }
                        }
                    }
                }
            }
        });
        let value = find_value_by_dotted_path("a.b.c.d.e.f", &data);
        assert_eq!(value, Some(Value::Number(serde_json::Number::from(42))));
    }

    #[test]
    fn test_property_with_special_char() {
        let data = test_json!({
            "foo": {
                "$bar": 123
            }
        });
        let value = find_value_by_dotted_path("foo.$bar", &data);
        assert_eq!(value, Some(Value::Number(serde_json::Number::from(123))));
    }

    #[test]
    fn test_property_named_tostring() {
        let data = test_json!({
            "foo": {
                "toString": "stringify"
            }
        });
        let value = find_value_by_dotted_path("foo.toString", &data);
        assert_eq!(value, Some(Value::String("stringify".to_string())));
    }

    #[test]
    fn test_intermediate_property_not_found() {
        let data = test_json!({
            "foo": {
                "bar": "baz"
            }
        });
        let value = find_value_by_dotted_path("foo.undefinedMid.baz", &data);
        assert_eq!(value, None);
    }

    #[test]
    fn test_string_in_deeply_nested_path() {
        let data = test_json!({
            "first": {
                "second": {
                    "third": {
                        "data": "deep_string"
                    }
                }
            }
        });
        let value = find_value_by_dotted_path("first.second.third.data", &data);
        assert_eq!(value, Some(Value::String("deep_string".to_string())));
    }

    #[test]
    fn test_double_value_directly() {
        let data = test_json!({ "double_value": 1.23 });
        let value = find_value_by_dotted_path("double_value", &data);
        assert_eq!(
            value,
            Some(Value::Number(serde_json::Number::from_f64(1.23).unwrap()))
        );
    }

    #[test]
    fn test_ref_lookup_borrows_existing_value() {
        let data = test_json!({
            "user": {
                "name": "Alice"
            }
        });
        let value = find_value_by_dotted_path_ref("user.name", &data).expect("value");
        let expected = data
            .get("user")
            .and_then(|user| user.get("name"))
            .expect("expected value");

        assert!(matches!(value, std::borrow::Cow::Borrowed(_)));
        assert!(std::ptr::eq(value.as_ref(), expected));
    }

    #[test]
    fn test_ref_lookup_owns_synthetic_length() {
        let data = test_json!({ "items": [1, 2, 3] });
        let value = find_value_by_dotted_path_ref("items.length", &data).expect("value");

        assert!(matches!(value, std::borrow::Cow::Owned(_)));
        assert_eq!(value.as_ref(), &Value::Number(serde_json::Number::from(3)));
    }

    #[test]
    fn state_ref_is_compact_and_copy() {
        assert_eq!(std::mem::size_of::<StateRef<'_>>(), 24);
        assert_eq!(std::mem::size_of::<Option<StateRef<'_>>>(), 24);
    }

    #[test]
    fn tape_matches_serde_json_on_numbers_strings_and_escapes() {
        let inputs = [
            "null",
            "true",
            "false",
            "0",
            "-0",
            "42",
            "-42",
            "9223372036854775807",
            "-9223372036854775808",
            "18446744073709551615",
            "18446744073709551616",
            "1.25",
            "-0.5e-3",
            "1e20",
            r#""plain ascii string longer than eight bytes!""#,
            r#""hello\n\"world\"\\\/\b\f\r\t\u0041\ud83d\ude42""#,
            r#"{"a":1,"b":[true,false,null,"x",{"nested":"ok"}]}"#,
            r#"{"emoji":"A\ud83d\ude42"}"#,
        ];
        let mut buf = JsonTapeBuf::new();
        for json in inputs {
            let expected: Value = serde_json::from_str(json).expect("valid serde_json fixture");
            let tape = buf.parse(json).expect("valid tape fixture");
            assert!(
                tape.root().json_equals(expected.as_state_ref()),
                "json_equals mismatch for {json}"
            );
            assert!(
                tape.root()
                    .to_value()
                    .as_state_ref()
                    .json_equals(expected.as_state_ref()),
                "to_value mismatch for {json}"
            );
            let reparsed: Value =
                serde_json::from_str(&serde_json::to_string(&tape.root()).expect("serialize tape"))
                    .expect("reparse serialized tape");
            assert!(
                reparsed.as_state_ref().json_equals(expected.as_state_ref()),
                "serialization round-trip mismatch for {json}"
            );
        }
    }

    #[test]
    fn tape_zero_copy_borrows_unescaped_strings_and_tracks_compact_spans() {
        let compact = r#"{"items":[1,2,3],"user":{"bio":"escaped\nline","name":"Alice"}}"#;
        let mut buf = JsonTapeBuf::new();
        let tape = buf.parse(compact).expect("parse compact");

        let name = find_state_by_dotted_path("user.name", &tape)
            .and_then(StateRef::as_str)
            .expect("name");
        assert_eq!(name, "Alice");
        // Verify pointer borrows straight out of `compact`.
        let base = compact.as_ptr() as usize;
        let end = base + compact.len();
        let ptr = name.as_ptr() as usize;
        assert!(
            ptr >= base && ptr < end,
            "unescaped string must borrow input"
        );

        let bio = find_state_by_dotted_path("user.bio", &tape)
            .and_then(StateRef::as_str)
            .expect("bio");
        assert_eq!(bio, "escaped\nline");

        assert_eq!(tape.root().compact_raw_json(), Some(compact));
        let root_obj = tape.root().as_object().expect("root object");
        assert_eq!(root_obj.get_compact_raw_json("items"), Some("[1,2,3]"));
        assert!(!root_obj.has_webui_key());

        let unsorted = r#"{"user":{"name":"Alice","bio":"escaped\nline"},"items":[1,2,3]}"#;
        let tape_unsorted = buf.parse(unsorted).expect("parse unsorted");
        if serde_json_preserves_order() {
            assert_eq!(tape_unsorted.root().compact_raw_json(), Some(unsorted));
        } else {
            assert_eq!(tape_unsorted.root().compact_raw_json(), None);
        }

        let pretty = "{\n  \"user\": { \"name\": \"Alice\" }\n}";
        let tape_pretty = buf.parse(pretty).expect("parse pretty");
        assert_eq!(tape_pretty.root().compact_raw_json(), None);
        assert_eq!(
            find_state_by_dotted_path("user.name", &tape_pretty).and_then(StateRef::as_str),
            Some("Alice")
        );
    }

    #[test]
    fn tape_handles_duplicate_keys_last_wins_for_small_and_large_objects() {
        let mut buf = JsonTapeBuf::new();

        // Small object (linear scan)
        let small = r#"{"a":1,"b":2,"a":3,"$webui":{"headEnd":"<!--x-->"}}"#;
        let tape = buf.parse(small).expect("parse small dup");
        let obj = tape.root().as_object().expect("obj");
        assert_eq!(obj.len(), 3);
        assert!(obj.has_webui_key());
        assert_eq!(obj.compact_raw_json(), None);
        assert_eq!(obj.get("a").and_then(StateRef::as_u64), Some(3));
        assert_eq!(obj.get("b").and_then(StateRef::as_u64), Some(2));

        // Large object (indexed hash table > 16 members)
        let mut entries = Vec::new();
        for i in 0..40 {
            entries.push(format!(r#""key_{i}":{i}"#));
        }
        entries.push(r#""key_5":500"#.to_string());
        entries.push(r#""key_39":3900"#.to_string());
        let large = format!("{{{}}}", entries.join(","));
        let tape_large = buf.parse(&large).expect("parse large dup");
        let obj_large = tape_large.root().as_object().expect("large obj");
        assert_eq!(obj_large.len(), 40);
        assert_eq!(obj_large.compact_raw_json(), None);
        assert_eq!(obj_large.get("key_5").and_then(StateRef::as_u64), Some(500));
        assert_eq!(
            obj_large.get("key_39").and_then(StateRef::as_u64),
            Some(3900)
        );
        assert_eq!(obj_large.get("key_20").and_then(StateRef::as_u64), Some(20));
        assert!(obj_large.get("missing").is_none());
    }

    #[test]
    fn tape_rejects_malformed_json_and_deep_nesting() {
        let invalid = [
            "",
            "   ",
            "{",
            "[1,]",
            r#"{"a":1,}"#,
            r#"{"a" 1}"#,
            "[1 2]",
            "01",
            "-01",
            "1.",
            "1e",
            "1e+",
            "1e309",
            "-1e309",
            "\"unterminated",
            "\"bad\nnewline\"",
            "\"bad\\x20\"",
            "\"\\uD800\"",
            "\"\\uDC00\"",
            "\"\\uD800\\u0041\"",
            "{} trailing",
            "tru",
            "fals",
            "nul",
        ];
        let mut buf = JsonTapeBuf::new();
        for bad in invalid {
            assert!(buf.parse(bad).is_err(), "expected error for {bad:?}");
        }

        let too_deep = format!("{}{}", "[".repeat(128), "]".repeat(128));
        assert!(serde_json::from_str::<Value>(&too_deep).is_err());
        assert!(matches!(
            buf.parse(&too_deep),
            Err(TapeError::NestingLimitExceeded { limit: 127 })
        ));
        let ok_deep = format!("{}{}", "[".repeat(127), "]".repeat(127));
        assert!(serde_json::from_str::<Value>(&ok_deep).is_ok());
        assert!(buf.parse(&ok_deep).is_ok());
    }

    #[test]
    fn tape_compact_raw_json_requires_canonical_serde_json_output() {
        let non_canonical_cases = [
            (r#"{"a":1e2}"#, r#"{"a":100.0}"#),
            (r#"{"a":-0}"#, r#"{"a":-0.0}"#),
            (r#"{"a":1.50}"#, r#"{"a":1.5}"#),
            (r#"{"a":"a\/b"}"#, r#"{"a":"a/b"}"#),
            (r#"{"a":"\u0041"}"#, r#"{"a":"A"}"#),
            (r#"{"\u0061":1}"#, r#"{"a":1}"#),
            (r#"{"a":[1e2]}"#, r#"{"a":[100.0]}"#),
            (r#"{"a":1,"a":2}"#, r#"{"a":2}"#),
            (r#"{"a": 1}"#, r#"{"a":1}"#),
            (r#"{"a":[ ]}"#, r#"{"a":[]}"#),
        ];
        let mut buf = JsonTapeBuf::new();
        for (json, expected_canonical) in non_canonical_cases {
            let tape = buf.parse(json).expect("valid JSON");
            let obj = tape.as_state_ref().as_object().expect("root object");
            assert!(
                obj.compact_raw_json().is_none(),
                "non-canonical JSON must not expose compact raw span: {json}"
            );
            assert_eq!(
                serde_json::to_string(&tape.as_state_ref()).expect("tape serialize"),
                expected_canonical,
                "serialized tape output must match canonical serde_json for {json}"
            );
        }

        // Canonical compact JSON retains the zero-copy raw span fast path.
        let canonical = r#"{"a":12.5,"b":"hello\n\"world\"","c":[1,-2,true,null]}"#;
        let tape = buf.parse(canonical).expect("valid canonical JSON");
        assert_eq!(
            tape.as_state_ref()
                .as_object()
                .and_then(StateObjectRef::compact_raw_json),
            Some(canonical)
        );
    }

    #[test]
    fn tape_large_single_string_does_not_over_reserve_arena() {
        let payload = format!("\"{}\"", "a".repeat(4 * 1024 * 1024));
        let mut buf = JsonTapeBuf::new();
        let tape = buf.parse(&payload).expect("parse huge string");
        assert_eq!(
            tape.as_state_ref().as_str().map(str::len),
            Some(4 * 1024 * 1024)
        );
        assert!(
            buf.retained_bytes() < 256 * 1024,
            "single huge string should not reserve megabytes of unused tape arena (got {} bytes)",
            buf.retained_bytes()
        );
    }

    #[test]
    fn tape_key_order_and_large_object_dedup_match_serde_json() {
        // Unsorted large object with duplicate keys (> LINEAR_OBJECT_MAX).
        let mut parts = Vec::with_capacity(64);
        for i in (0..40usize).rev() {
            parts.push(format!(r#""k_{i:02}":{i}"#));
        }
        parts.push(r#""k_05":500"#.to_string());
        parts.push(r#""k_39":3900"#.to_string());
        let json = format!("{{{}}}", parts.join(","));

        let expected: Value = serde_json::from_str(&json).expect("serde_json parse");
        let mut buf = JsonTapeBuf::new();
        let tape = buf.parse(&json).expect("tape parse");

        let expected_keys: Vec<&str> = expected
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        let mut tape_keys = Vec::new();
        tape.as_state_ref()
            .as_object()
            .expect("tape object")
            .for_each_entry(&mut |k, _| tape_keys.push(k));

        assert_eq!(tape_keys, expected_keys);
        assert_eq!(tape.as_state_ref().to_value(), expected);
        assert_eq!(
            serde_json::to_string(&tape.as_state_ref()).expect("tape json"),
            serde_json::to_string(&expected).expect("value json")
        );
        for (k, v) in expected.as_object().expect("object") {
            assert_eq!(
                tape.as_state_ref().get(k).map(StateRef::to_value).as_ref(),
                Some(v)
            );
        }
    }

    #[test]
    fn with_thread_local_tape_supports_reentrancy_and_shrinks_after_error() {
        let huge = format!(
            "[{}]",
            std::iter::repeat_n("1", 400_000)
                .collect::<Vec<_>>()
                .join(",")
        );
        let outcome: Result<(), &'static str> = with_thread_local_tape(&huge, |outer| {
            assert_eq!(
                outer.as_state_ref().as_array().map(|a| a.len()),
                Some(400_000)
            );
            let inner_val = with_thread_local_tape(r#"{"nested":"ok"}"#, |inner| {
                inner
                    .as_state_ref()
                    .get("nested")
                    .and_then(StateRef::as_str)
                    .map(str::to_owned)
            })
            .expect("re-entrant parse should succeed");
            assert_eq!(inner_val.as_deref(), Some("ok"));
            Err("render error")
        })
        .expect("outer parse should succeed");
        assert_eq!(outcome, Err("render error"));
    }

    #[test]
    fn tape_utf8_string_length_and_array_length_match_value() {
        let json = r#"{"text":"A🙂","items":[10,20,30]}"#;
        let mut buf = JsonTapeBuf::new();
        let tape = buf.parse(json).expect("parse");
        assert_eq!(
            find_state_by_dotted_path("text.length", &tape).and_then(StateRef::as_u64),
            Some(5)
        );
        assert_eq!(
            find_state_by_dotted_path("items.length", &tape).and_then(StateRef::as_u64),
            Some(3)
        );
    }

    #[test]
    fn owned_tape_and_buf_shrink_if_oversized() {
        let json = r#"{"title":"Cached","count":7}"#;
        let owned = OwnedJsonTape::from_string(json.to_string()).expect("owned");
        let tape = owned.as_tape();
        assert_eq!(
            find_state_by_dotted_path("title", &tape).and_then(StateRef::as_str),
            Some("Cached")
        );
        // Direct OwnedJsonTape StateSource / root() must match as_tape().root().
        #[cfg(feature = "owned-tape-ref")]
        {
            assert!(owned.root().value_equals(tape.root()));
            assert_eq!(owned.root_compact_raw_json(), tape.root_compact_raw_json());
            assert_eq!(
                find_state_by_dotted_path("title", &owned).and_then(StateRef::as_str),
                Some("Cached")
            );
            let obj = owned.root().as_object().expect("owned root object");
            let borrowed_obj = tape.root().as_object().expect("borrowed root object");
            assert!(obj.supports_raw_json());
            let mut owned_entries = Vec::new();
            obj.for_each_entry_with_raw(&mut |k, raw, _| {
                owned_entries.push((k.to_string(), raw.map(str::to_string)));
            });
            let mut borrowed_entries = Vec::new();
            borrowed_obj.for_each_entry_with_raw(&mut |k, raw, _| {
                borrowed_entries.push((k.to_string(), raw.map(str::to_string)));
            });
            assert_eq!(owned_entries, borrowed_entries);
            owned_entries.sort();
            assert_eq!(
                owned_entries,
                vec![
                    ("count".to_string(), Some("7".to_string())),
                    ("title".to_string(), Some("\"Cached\"".to_string())),
                ]
            );
        }
        assert!(owned.heap_bytes() >= json.len());

        let mut buf = JsonTapeBuf::new();
        let huge = format!(
            "[{}]",
            std::iter::repeat_n("1", 400_000)
                .collect::<Vec<_>>()
                .join(",")
        );
        let _ = buf.parse(&huge).expect("parse huge");
        assert!(buf.retained_bytes() > MAX_RETAINED_TAPE_BYTES);
        buf.shrink_if_oversized();
        assert_eq!(buf.retained_bytes(), 0);
    }

    #[test]
    fn state_ref_numeric_equality_preserves_int_float_precision() {
        let exact_2_53_plus_1: u64 = 9_007_199_254_740_993;
        let float_2_53: f64 = 9_007_199_254_740_992.0;
        assert!(!StateRef::uint(exact_2_53_plus_1).json_equals(StateRef::float(float_2_53)));
        assert!(StateRef::uint(9_007_199_254_740_992).json_equals(StateRef::float(float_2_53)));
        assert!(StateRef::int(42).json_equals(StateRef::float(42.0)));
        assert!(StateRef::uint(0).json_equals(StateRef::float(-0.0)));
        assert!(!StateRef::int(-1).json_equals(StateRef::uint(1)));
        assert!(!StateRef::uint(u64::MAX).json_equals(StateRef::float(18446744073709551616.0)));
    }

    #[test]
    fn large_map_equality_and_to_value_work_across_json_btree_and_tape() {
        let mut left_map = serde_json::Map::with_capacity(500);
        let mut right_map = serde_json::Map::with_capacity(500);
        let mut btree = std::collections::BTreeMap::new();
        for index in 0..500usize {
            let key = format!("field_{index:04}");
            left_map.insert(key.clone(), Value::from(index));
            right_map.insert(key.clone(), Value::from(index));
            btree.insert(key, index);
        }
        let left_val = Value::Object(left_map);
        let mut right_val = Value::Object(right_map);
        let json = serde_json::to_string(&left_val).expect("serialize large object");
        let mut tape_buf = JsonTapeBuf::new();
        let tape = tape_buf.parse(&json).expect("parse large object");

        assert!(left_val
            .as_state_ref()
            .json_equals(right_val.as_state_ref()));
        assert!(left_val.as_state_ref().json_equals(btree.as_state_ref()));
        assert!(btree.as_state_ref().json_equals(tape.as_state_ref()));
        assert_eq!(btree.as_state_ref().to_value(), left_val);

        if let Some(obj) = right_val.as_object_mut() {
            obj.insert("field_0499".to_string(), Value::from(9999));
        }
        assert!(!left_val
            .as_state_ref()
            .json_equals(right_val.as_state_ref()));
        assert!(!btree.as_state_ref().json_equals(right_val.as_state_ref()));
    }

    #[test]
    fn hashmap_state_object_visits_entries_in_deterministic_sorted_order() {
        use std::collections::HashMap;

        // Small maps (stack-sorted fast path, <= 16 entries)
        let small_keys = ["zeta", "myValue", "my-value", "alpha", "beta"];
        let mut expected_small = small_keys.to_vec();
        expected_small.sort_unstable();

        for reverse in [false, true] {
            let mut str_map: HashMap<&str, usize> = HashMap::new();
            let mut owned_map: HashMap<String, usize> = HashMap::new();
            let iter: Box<dyn Iterator<Item = (usize, &&str)>> = if reverse {
                Box::new(small_keys.iter().enumerate().rev())
            } else {
                Box::new(small_keys.iter().enumerate())
            };
            for (idx, &key) in iter {
                str_map.insert(key, idx);
                owned_map.insert(key.to_string(), idx);
            }

            for obj in [
                str_map.as_state_ref().as_object().expect("str map obj"),
                owned_map.as_state_ref().as_object().expect("owned map obj"),
            ] {
                let mut visited = Vec::new();
                obj.for_each_entry(&mut |k, _| visited.push(k));
                assert_eq!(visited, expected_small);
                for (i, &expected_key) in expected_small.iter().enumerate() {
                    assert_eq!(obj.entry_at(i).map(|(k, _)| k), Some(expected_key));
                }
                assert!(obj.entry_at(expected_small.len()).is_none());
            }
        }

        // Large maps (heap-sorted path, > 16 entries)
        let mut large_owned: HashMap<String, usize> = HashMap::new();
        let mut expected_large = Vec::with_capacity(40);
        for i in (0..40usize).rev() {
            let key = format!("k_{i:02}");
            large_owned.insert(key.clone(), i);
            expected_large.push(key);
        }
        expected_large.sort_unstable();

        let large_str: HashMap<&str, usize> =
            large_owned.iter().map(|(k, &v)| (k.as_str(), v)).collect();

        for obj in [
            large_owned.as_state_ref().as_object().expect("large owned"),
            large_str.as_state_ref().as_object().expect("large str"),
        ] {
            let mut visited = Vec::new();
            obj.for_each_entry(&mut |k, _| visited.push(k.to_string()));
            assert_eq!(visited, expected_large);
            assert_eq!(
                obj.entry_at(0).map(|(k, _)| k),
                Some(expected_large[0].as_str())
            );
            assert_eq!(
                obj.entry_at(25).map(|(k, _)| k),
                Some(expected_large[25].as_str())
            );
            assert_eq!(
                obj.entry_at(39).map(|(k, _)| k),
                Some(expected_large[39].as_str())
            );
            assert!(obj.entry_at(40).is_none());
        }
    }

    #[test]
    fn state_ref_value_equals_matches_serde_json_and_handles_deep_nesting() {
        assert!(!StateRef::int(1).value_equals(StateRef::float(1.0)));
        assert!(!StateRef::uint(0).value_equals(StateRef::float(0.0)));
        assert!(StateRef::int(1).value_equals(StateRef::uint(1)));
        assert!(StateRef::float(1.0).value_equals(StateRef::float(1.0)));

        let mut left = String::new();
        let mut right = String::new();
        let depth = 64usize;
        for _ in 0..depth {
            left.push_str(r#"{"n":"#);
            right.push_str(r#"{"n":"#);
        }
        left.push('1');
        right.push_str("1.0");
        for _ in 0..depth {
            left.push('}');
            right.push('}');
        }

        let mut buf_a = JsonTapeBuf::new();
        let mut buf_b = JsonTapeBuf::new();
        let tape_a = buf_a.parse(&left).expect("parse left");
        let tape_b = buf_b.parse(&right).expect("parse right");

        // Top-level `json_equals` coerces 1 == 1.0, whereas `value_equals`
        // matches `serde_json::Value::eq` everywhere and nested containers are
        // strict under both.
        assert!(StateRef::int(1).json_equals(StateRef::float(1.0)));
        assert!(!tape_a.as_state_ref().json_equals(tape_b.as_state_ref()));
        assert!(!tape_a.as_state_ref().value_equals(tape_b.as_state_ref()));
        assert!(tape_a.as_state_ref().value_equals(tape_a.as_state_ref()));

        let val_a: Value = serde_json::from_str(&left).expect("json left");
        let val_b: Value = serde_json::from_str(&right).expect("json right");
        assert!(tape_a.as_state_ref().value_equals(val_a.as_state_ref()));
        assert!(!tape_a.as_state_ref().value_equals(val_b.as_state_ref()));
    }
}
