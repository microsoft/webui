// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compact, zero-dependency JSON byte writer for `StateRef` and runtime payloads.
//!
//! Produces exact RFC 8259 / `serde_json`-canonical compact JSON directly into
//! a `&mut Vec<u8>` without `serde::Serialize` monomorphization or `itoa`.

use crate::source::{format_i64_bytes, format_u64_bytes, StateArrayRef, StateKind, StateRef};
#[cfg(feature = "serde-json")]
use crate::source::{StateArrayRepr, StateObjectRepr, StateRefRepr};

const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";

// RFC 8259 string-escape lookup table (matching `serde_json`'s fast scanner):
// 0 = emit verbatim, `b'"'`/`b'\\'`/`b'b'`/`b'f'`/`b'n'`/`b'r'`/`b't'` = two-byte
// `\X` escape, `1` = six-byte `\u00xx` control-character escape.
const JSON_ESCAPE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 0x20 {
        table[i] = 1;
        i += 1;
    }
    table[0x08] = b'b';
    table[0x0c] = b'f';
    table[b'\n' as usize] = b'n';
    table[b'\r' as usize] = b'r';
    table[b'\t' as usize] = b't';
    table[b'"' as usize] = b'"';
    table[b'\\' as usize] = b'\\';
    table
};

/// Append a JSON-quoted, RFC 8259 escaped string to `out`.
#[inline]
pub fn write_json_str(out: &mut Vec<u8>, value: &str) {
    let bytes = value.as_bytes();
    out.reserve(bytes.len() + 2);
    out.push(b'"');
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let code = JSON_ESCAPE[b as usize];
        if code == 0 {
            continue;
        }
        if i > start {
            out.extend_from_slice(&bytes[start..i]);
        }
        if code == 1 {
            out.extend_from_slice(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                LOWER_HEX[usize::from(b >> 4)],
                LOWER_HEX[usize::from(b & 0x0f)],
            ]);
        } else {
            out.extend_from_slice(&[b'\\', code]);
        }
        start = i + 1;
    }
    if start < bytes.len() {
        out.extend_from_slice(&bytes[start..]);
    }
    out.push(b'"');
}

/// Append a JSON boolean literal (`true` or `false`) to `out`.
#[inline]
pub fn write_json_bool(out: &mut Vec<u8>, value: bool) {
    out.extend_from_slice(if value { b"true" } else { b"false" });
}

/// Append a JSON signed 64-bit integer to `out`.
#[inline]
pub fn write_json_i64(out: &mut Vec<u8>, value: i64) {
    let mut buf = [0u8; 21];
    out.extend_from_slice(format_i64_bytes(value, &mut buf));
}

/// Append a JSON unsigned 64-bit integer to `out`.
#[inline]
pub fn write_json_u64(out: &mut Vec<u8>, value: u64) {
    let mut buf = [0u8; 20];
    out.extend_from_slice(format_u64_bytes(value, &mut buf));
}

/// Append a JSON floating-point number to `out` using shortest round-trip
/// decimal formatting (`zmij`), emitting `null` for non-finite values to match
/// `serde_json` semantics.
#[inline]
pub fn write_json_f64(out: &mut Vec<u8>, value: f64) {
    if !value.is_finite() {
        out.extend_from_slice(b"null");
        return;
    }
    let mut buf = zmij::Buffer::new();
    out.extend_from_slice(buf.format_finite(value).as_bytes());
}

enum WriteFrame<'a> {
    Array {
        arr: StateArrayRef<'a>,
        index: usize,
        len: usize,
    },
    /// Slice into the single shared `entries_pool` buffer (zero per-object
    /// heap allocations).
    Object {
        start: usize,
        cursor: usize,
        end: usize,
    },
}

/// Iteratively serialize any [`StateRef`] as canonical compact JSON into `out`.
///
/// Tape-backed subtrees bypass generic traversal via [`StateRef::write_tape_canonical_json_bytes`],
/// copying validated raw JSON slices directly. Native builds with `serde-json`
/// enabled stream `serde_json::Value` subtrees directly via `serde_json::to_writer`.
pub fn write_state_ref_json(out: &mut Vec<u8>, root: StateRef<'_>) {
    #[cfg(feature = "serde-json")]
    match root.0 {
        StateRefRepr::JsonArray(slice) => {
            let _ = serde_json::to_writer(&mut *out, slice);
            return;
        }
        StateRefRepr::JsonObject(map) => {
            let _ = serde_json::to_writer(&mut *out, map);
            return;
        }
        _ => {}
    }
    let mut stack: Vec<WriteFrame<'_>> = Vec::new();
    let mut entries_pool: Vec<(&str, Option<&str>, StateRef<'_>)> = Vec::new();
    push_state_value(out, root, &mut stack, &mut entries_pool);

    while let Some(top) = stack.last_mut() {
        match top {
            WriteFrame::Array { arr, index, len } => {
                if *index < *len {
                    let cur = *index;
                    *index += 1;
                    if cur > 0 {
                        out.push(b',');
                    }
                    if let Some((item, raw)) = arr.get_with_raw(cur) {
                        if let Some(raw) = raw {
                            out.extend_from_slice(raw.as_bytes());
                        } else {
                            push_state_value(out, item, &mut stack, &mut entries_pool);
                        }
                    } else {
                        out.extend_from_slice(b"null");
                    }
                } else {
                    out.push(b']');
                    stack.pop();
                }
            }
            WriteFrame::Object { start, cursor, end } => {
                if *cursor < *end {
                    let cur = *cursor;
                    *cursor += 1;
                    if cur > *start {
                        out.push(b',');
                    }
                    let (key, raw, value) = entries_pool[cur];
                    write_json_str(out, key);
                    out.push(b':');
                    if let Some(raw) = raw {
                        out.extend_from_slice(raw.as_bytes());
                    } else {
                        push_state_value(out, value, &mut stack, &mut entries_pool);
                    }
                } else {
                    let reset_len = *start;
                    out.push(b'}');
                    stack.pop();
                    entries_pool.truncate(reset_len);
                }
            }
        }
    }
}

#[inline]
fn push_state_value<'a>(
    out: &mut Vec<u8>,
    value: StateRef<'a>,
    stack: &mut Vec<WriteFrame<'a>>,
    entries_pool: &mut Vec<(&'a str, Option<&'a str>, StateRef<'a>)>,
) {
    #[cfg(feature = "serde-json")]
    match value.0 {
        StateRefRepr::JsonArray(slice) => {
            let _ = serde_json::to_writer(&mut *out, slice);
            return;
        }
        StateRefRepr::JsonObject(map) => {
            let _ = serde_json::to_writer(&mut *out, map);
            return;
        }
        _ => {}
    }
    if let Some(raw) = value.compact_raw_json() {
        out.extend_from_slice(raw.as_bytes());
        return;
    }
    if value.write_tape_canonical_json_bytes(out) {
        return;
    }
    match value.kind() {
        StateKind::Null => out.extend_from_slice(b"null"),
        StateKind::Bool(b) => write_json_bool(out, b),
        StateKind::Int(i) => write_json_i64(out, i),
        StateKind::Uint(u) => write_json_u64(out, u),
        StateKind::Float(f) => write_json_f64(out, f),
        StateKind::Str(s) => write_json_str(out, s),
        StateKind::Array(arr) => {
            #[cfg(feature = "serde-json")]
            if let StateArrayRepr::Json(slice) = arr.0 {
                let _ = serde_json::to_writer(&mut *out, slice);
                return;
            }
            let len = arr.len();
            if len == 0 {
                out.extend_from_slice(b"[]");
            } else {
                out.push(b'[');
                stack.push(WriteFrame::Array { arr, index: 0, len });
            }
        }
        StateKind::Object(obj) => {
            #[cfg(feature = "serde-json")]
            if let StateObjectRepr::Json(map) = obj.0 {
                let _ = serde_json::to_writer(&mut *out, map);
                return;
            }
            let len = obj.len();
            if len == 0 {
                out.extend_from_slice(b"{}");
            } else {
                let start = entries_pool.len();
                entries_pool.reserve(len);
                if !obj.for_each_entry_with_raw(&mut |key, raw, val| {
                    entries_pool.push((key, raw, val));
                }) {
                    obj.for_each_entry(&mut |key, val| entries_pool.push((key, None, val)));
                }
                let end = entries_pool.len();
                out.push(b'{');
                stack.push(WriteFrame::Object {
                    start,
                    cursor: start,
                    end,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_json_str_matches_rfc8259_escaping() {
        let mut buf = Vec::new();
        write_json_str(&mut buf, "a\"b\\c\x08\x0c\n\r\t\x00\x1f</script>é🙂");
        assert_eq!(
            std::str::from_utf8(&buf).unwrap(),
            r#""a\"b\\c\b\f\n\r\t\u0000\u001f</script>é🙂""#
        );
    }

    #[test]
    fn write_json_numbers_and_non_finite_float_parity() {
        let mut buf = Vec::new();
        write_json_i64(&mut buf, i64::MIN);
        buf.push(b',');
        write_json_u64(&mut buf, u64::MAX);
        buf.push(b',');
        write_json_f64(&mut buf, 1.5);
        buf.push(b',');
        write_json_f64(&mut buf, f64::NAN);
        buf.push(b',');
        write_json_f64(&mut buf, f64::INFINITY);
        assert_eq!(
            std::str::from_utf8(&buf).unwrap(),
            "-9223372036854775808,18446744073709551615,1.5,null,null"
        );
    }

    #[test]
    fn write_state_ref_json_roundtrips_nested_owned_values() {
        let mut inner = crate::OwnedObject::new();
        inner.insert("z", crate::OwnedValue::from(1.25_f64));
        inner.insert("a", crate::OwnedValue::from("hi\n\"there\""));
        let mut root = crate::OwnedObject::new();
        root.insert(
            "arr",
            crate::OwnedValue::Array(vec![
                crate::OwnedValue::Null,
                crate::OwnedValue::Bool(true),
                crate::OwnedValue::Int(-7),
                crate::OwnedValue::Object(inner),
            ]),
        );
        let val = crate::OwnedValue::Object(root);
        let json = val.to_json_string();
        let expected = if crate::serde_json_preserves_order() {
            r#"{"arr":[null,true,-7,{"z":1.25,"a":"hi\n\"there\""}]}"#
        } else {
            r#"{"arr":[null,true,-7,{"a":"hi\n\"there\"","z":1.25}]}"#
        };
        assert_eq!(json, expected);
        let reparsed = crate::OwnedValue::from_json_str(&json).unwrap();
        assert_eq!(reparsed, val);
    }

    #[test]
    fn owned_number_equality_and_hashing() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let a = crate::OwnedNumber::Int(42);
        let b = crate::OwnedNumber::Uint(42);
        assert_eq!(a, b);
        let hash_of = |n: &crate::OwnedNumber| {
            let mut h = DefaultHasher::new();
            n.hash(&mut h);
            h.finish()
        };
        assert_eq!(hash_of(&a), hash_of(&b));
        assert_eq!(a.to_string(), "42");
        assert!(crate::OwnedNumber::from_f64(f64::NAN).is_none());
        assert_eq!(
            crate::OwnedNumber::from_f64(2.5).unwrap().as_f64(),
            Some(2.5)
        );
    }

    #[test]
    fn unescape_json_string_handles_escapes_and_surrogates() {
        assert_eq!(crate::unescape_json_string(r#""plain""#).unwrap(), "plain");
        let complex = r#""a\nb\t\"\\\/\u0041\ud83d\ude42""#;
        let expected = "a\nb\t\"\\/A🙂";
        assert_eq!(crate::unescape_json_string(complex).unwrap(), expected);
        assert_eq!(
            crate::decoded_json_string_len(complex).unwrap(),
            expected.len()
        );
        assert_eq!(crate::decoded_json_string_len(r#""plain""#).unwrap(), 5);
        assert_eq!(crate::decoded_json_string_len(r#""""#).unwrap(), 0);
        let mut scratch = String::with_capacity(64);
        let ptr = scratch.as_ptr();
        assert_eq!(
            crate::unescape_json_string_into(r#""plain""#, &mut scratch).unwrap(),
            "plain"
        );
        assert_eq!(
            crate::unescape_json_string_into(complex, &mut scratch).unwrap(),
            expected
        );
        assert_eq!(scratch.as_ptr(), ptr);
        assert!(crate::unescape_json_string(r#""unterminated"#).is_err());
        assert!(crate::unescape_json_string(r#""\ud800""#).is_err());
        assert!(crate::decoded_json_string_len(r#""unterminated"#).is_err());
        assert!(crate::decoded_json_string_len(r#""\ud800""#).is_err());
    }

    #[test]
    fn escaped_strings_keep_byte_offsets_and_require_exact_termination() {
        use crate::{unescape_json_string, JsonTapeBuf, TapeError};

        let mut buf = JsonTapeBuf::new();
        for (raw, error) in [
            (r#""\n\q""#, TapeError::InvalidEscape { offset: 4 }),
            (
                r#""\t\ud800""#,
                TapeError::InvalidUnicodeEscape { offset: 4 },
            ),
            (
                "\"\\t\n\"",
                TapeError::ControlCharacterInString { offset: 3 },
            ),
            ("\"\\n\\", TapeError::UnexpectedEof { offset: 4 }),
            (r#""\/"x"#, TapeError::TrailingCharacters { offset: 4 }),
        ] {
            assert_eq!(unescape_json_string(raw), Err(error.clone()));
            assert_eq!(buf.parse(raw).err(), Some(error));
        }
        assert_eq!(
            unescape_json_string(r#""\n" "#),
            Err(TapeError::TrailingCharacters { offset: 4 })
        );
        assert_eq!(buf.parse(r#""\n" "#).unwrap().root().as_str(), Some("\n"));
    }
}
