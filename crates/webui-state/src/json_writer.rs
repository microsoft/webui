// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compact, zero-dependency JSON byte writer for `StateRef` and runtime payloads.
//!
//! Produces exact RFC 8259 / `serde_json`-canonical compact JSON directly into
//! a `&mut Vec<u8>` without `serde::Serialize` monomorphization or `itoa`.

use crate::source::{format_i64_bytes, format_u64_bytes, StateArrayRef, StateKind, StateRef};

const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";

/// Append a JSON-quoted, RFC 8259 escaped string to `out`.
#[inline]
pub fn write_json_str(out: &mut Vec<u8>, value: &str) {
    out.push(b'"');
    let bytes = value.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: &[u8] = match b {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            0x08 => b"\\b",
            0x0c => b"\\f",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x00..=0x1f => b"",
            _ => continue,
        };
        if i > start {
            out.extend_from_slice(&bytes[start..i]);
        }
        if !esc.is_empty() {
            out.extend_from_slice(esc);
        } else {
            out.extend_from_slice(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                LOWER_HEX[usize::from(b >> 4)],
                LOWER_HEX[usize::from(b & 0x0f)],
            ]);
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
    Object {
        entries: Vec<(&'a str, Option<&'a str>, StateRef<'a>)>,
        index: usize,
    },
}

/// Iteratively serialize any [`StateRef`] as canonical compact JSON into `out`.
///
/// Tape-backed subtrees bypass generic traversal via [`StateRef::write_tape_canonical_json_bytes`],
/// copying validated raw JSON slices directly.
pub fn write_state_ref_json(out: &mut Vec<u8>, root: StateRef<'_>) {
    let mut stack: Vec<WriteFrame<'_>> = Vec::new();
    push_state_value(out, root, &mut stack);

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
                            push_state_value(out, item, &mut stack);
                        }
                    } else {
                        out.extend_from_slice(b"null");
                    }
                } else {
                    out.push(b']');
                    stack.pop();
                }
            }
            WriteFrame::Object { entries, index } => {
                if let Some(&(key, raw, value)) = entries.get(*index) {
                    let cur = *index;
                    *index += 1;
                    if cur > 0 {
                        out.push(b',');
                    }
                    write_json_str(out, key);
                    out.push(b':');
                    if let Some(raw) = raw {
                        out.extend_from_slice(raw.as_bytes());
                    } else {
                        push_state_value(out, value, &mut stack);
                    }
                } else {
                    out.push(b'}');
                    stack.pop();
                }
            }
        }
    }
}

#[inline]
fn push_state_value<'a>(out: &mut Vec<u8>, value: StateRef<'a>, stack: &mut Vec<WriteFrame<'a>>) {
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
            let len = arr.len();
            if len == 0 {
                out.extend_from_slice(b"[]");
            } else {
                out.push(b'[');
                stack.push(WriteFrame::Array { arr, index: 0, len });
            }
        }
        StateKind::Object(obj) => {
            let len = obj.len();
            if len == 0 {
                out.extend_from_slice(b"{}");
            } else {
                let mut entries = Vec::with_capacity(len);
                if !obj.for_each_entry_with_raw(&mut |key, raw, val| {
                    entries.push((key, raw, val));
                }) {
                    obj.for_each_entry(&mut |key, val| entries.push((key, None, val)));
                }
                out.push(b'{');
                stack.push(WriteFrame::Object { entries, index: 0 });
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
        assert_eq!(
            crate::unescape_json_string(r#""a\nb\t\"\\\/\u0041\ud83d\ude42""#).unwrap(),
            "a\nb\t\"\\/A🙂"
        );
        assert!(crate::unescape_json_string(r#""unterminated"#).is_err());
        assert!(crate::unescape_json_string(r#""\ud800""#).is_err());
    }
}
