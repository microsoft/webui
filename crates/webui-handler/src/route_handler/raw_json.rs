// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::borrow::Cow;
use std::fmt;

const MAX_JSON_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum RawJsonError {
    InvalidValue,
    InvalidUnicode,
    RecursionLimit,
}

impl fmt::Display for RawJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidValue => "unexpected token in JSON value",
            Self::InvalidUnicode => "invalid Unicode surrogate pair",
            Self::RecursionLimit => "JSON nesting depth exceeded",
        })
    }
}

impl std::error::Error for RawJsonError {}

pub(crate) type RawJsonResult<T> = std::result::Result<T, RawJsonError>;

pub(super) fn validate_json(json: &str) -> RawJsonResult<()> {
    let bytes = json.as_bytes();
    let end = scan_value(json, skip_ws(bytes, 0), 0)?;
    finish(bytes, end)
}

/// Borrowed or scratch-decoded JSON object key handed to `visit_object`
/// callbacks so discarded escaped keys reuse one scratch buffer without
/// per-member heap allocations.
pub(crate) enum RawKey<'a, 'b> {
    Borrowed(&'a str),
    Decoded(&'b str),
}

impl<'a> RawKey<'a, '_> {
    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Decoded(s) => s,
        }
    }

    #[inline]
    pub(crate) fn into_cow(self) -> Cow<'a, str> {
        match self {
            Self::Borrowed(s) => Cow::Borrowed(s),
            Self::Decoded(s) => Cow::Owned(s.to_owned()),
        }
    }
}

// Validate every member, including discarded values, as we find its bounds.
// Do not ask serde to walk a second time just to borrow the original spelling.
pub(crate) fn visit_object<'a>(
    json: &'a str,
    mut visit: impl FnMut(RawKey<'a, '_>, &'a str),
) -> RawJsonResult<()> {
    let bytes = json.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return validate_json(json);
    }
    i = skip_ws(bytes, i + 1);
    if bytes.get(i) == Some(&b'}') {
        return finish(bytes, i + 1);
    }
    let mut key_scratch = String::new();
    loop {
        let (after_key, start) = scan_object_key_colon(json, i)?;
        let end = scan_value(json, start, 1)?;
        let name = &json[i + 1..after_key - 1];
        let key = if name.contains('\\') {
            let decoded =
                webui_state::unescape_json_string_into(&json[i..after_key], &mut key_scratch)
                    .map_err(|_| RawJsonError::InvalidValue)?;
            RawKey::Decoded(decoded)
        } else {
            RawKey::Borrowed(name)
        };
        visit(key, &json[start..end]);
        i = skip_ws(bytes, end);
        match bytes.get(i) {
            Some(b',') => i = skip_ws(bytes, i + 1),
            Some(b'}') => return finish(bytes, i + 1),
            _ => return Err(invalid_value()),
        }
    }
}

#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
#[inline]
pub(crate) fn skip_ws_str(input: &str) -> &str {
    &input[skip_ws(input.as_bytes(), 0)..]
}

#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
#[inline]
pub(crate) fn take_value<'a>(input: &mut &'a str) -> RawJsonResult<&'a str> {
    let bytes = input.as_bytes();
    let start = skip_ws(bytes, 0);
    let end = scan_value(input, start, 0)?;
    let span = &input[start..end];
    *input = &input[end..];
    Ok(span)
}

#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
#[inline]
pub(crate) fn take_string<'a>(input: &mut &'a str) -> RawJsonResult<&'a str> {
    let bytes = input.as_bytes();
    let start = skip_ws(bytes, 0);
    if bytes.get(start) != Some(&b'"') {
        return Err(invalid_value());
    }
    let end = scan_string(input, start)?;
    let span = &input[start..end];
    *input = &input[end..];
    Ok(span)
}

fn finish(bytes: &[u8], end: usize) -> RawJsonResult<()> {
    if skip_ws(bytes, end) != bytes.len() {
        return Err(invalid_value());
    }
    Ok(())
}

fn scan_value(json: &str, mut i: usize, outer_depth: usize) -> RawJsonResult<usize> {
    let bytes = json.as_bytes();
    let mut stack = ContainerStack {
        bits: [0; 2],
        depth: outer_depth,
    };

    loop {
        match bytes.get(i) {
            Some(&b'"') => i = scan_string(json, i)?,
            Some(&b'{') => {
                stack.push(true)?;
                i = skip_ws(bytes, i + 1);
                if bytes.get(i) == Some(&b'}') {
                    stack.pop();
                    i += 1;
                } else {
                    i = scan_object_key_colon(json, i)?.1;
                    continue;
                }
            }
            Some(&b'[') => {
                stack.push(false)?;
                i = skip_ws(bytes, i + 1);
                if bytes.get(i) == Some(&b']') {
                    stack.pop();
                    i += 1;
                } else {
                    continue;
                }
            }
            Some(&b'-' | b'0'..=b'9') => i = scan_number(json, i)?,
            Some(&b't') if bytes.get(i..i + 4) == Some(b"true") => i += 4,
            Some(&b'f') if bytes.get(i..i + 5) == Some(b"false") => i += 5,
            Some(&b'n') if bytes.get(i..i + 4) == Some(b"null") => i += 4,
            _ => return Err(invalid_value()),
        }

        loop {
            let Some(is_obj) = stack.top(outer_depth) else {
                return Ok(i);
            };
            i = skip_ws(bytes, i);
            match bytes.get(i) {
                Some(&b',') => {
                    i = skip_ws(bytes, i + 1);
                    if is_obj {
                        i = scan_object_key_colon(json, i)?.1;
                    }
                    break;
                }
                Some(&b'}') if is_obj => {
                    stack.pop();
                    i += 1;
                }
                Some(&b']') if !is_obj => {
                    stack.pop();
                    i += 1;
                }
                _ => return Err(invalid_value()),
            }
        }
    }
}

struct ContainerStack {
    bits: [u64; 2],
    depth: usize,
}

impl ContainerStack {
    #[inline]
    fn push(&mut self, is_object: bool) -> RawJsonResult<()> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(recursion_limit_exceeded());
        }
        let word = self.depth >> 6;
        let mask = 1u64 << (self.depth & 63);
        if is_object {
            self.bits[word] |= mask;
        } else {
            self.bits[word] &= !mask;
        }
        self.depth += 1;
        Ok(())
    }

    #[inline]
    fn top(&self, outer_depth: usize) -> Option<bool> {
        if self.depth == outer_depth {
            return None;
        }
        let idx = self.depth.checked_sub(1)?;
        Some((self.bits[idx >> 6] & (1u64 << (idx & 63))) != 0)
    }

    #[inline]
    fn pop(&mut self) {
        self.depth -= 1;
    }
}

#[inline]
fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while let Some(&b) = bytes.get(i) {
        if !matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            break;
        }
        i += 1;
    }
    i
}

#[inline]
fn scan_object_key_colon(json: &str, start: usize) -> RawJsonResult<(usize, usize)> {
    let bytes = json.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return Err(invalid_value());
    }
    let after_key = scan_string(json, start)?;
    let colon = skip_ws(bytes, after_key);
    if bytes.get(colon) != Some(&b':') {
        return Err(invalid_value());
    }
    Ok((after_key, skip_ws(bytes, colon + 1)))
}

/// Byte lookup table marking bytes that terminate a plain JSON string span
/// (`0x00..=0x1F` unescaped control chars, `"` closing quote, `\` escape).
const STRING_STOP: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut b = 0usize;
    while b < 0x20 {
        table[b] = 1;
        b += 1;
    }
    table[b'"' as usize] = 1;
    table[b'\\' as usize] = 1;
    table
};

#[inline]
fn scan_string(json: &str, start: usize) -> RawJsonResult<usize> {
    let bytes = json.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    while i < len {
        while i < len && STRING_STOP[usize::from(bytes[i])] == 0 {
            i += 1;
        }
        if i >= len {
            return Err(invalid_value());
        }
        match bytes[i] {
            b'"' => return Ok(i + 1),
            b'\\' => i = validate_escape(json, i + 1)?,
            _ => return Err(invalid_value()),
        }
    }
    Err(invalid_value())
}

#[inline]
fn validate_escape(json: &str, pos: usize) -> RawJsonResult<usize> {
    let bytes = json.as_bytes();
    match bytes.get(pos) {
        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => Ok(pos + 1),
        Some(b'u') => {
            let unit = unicode_unit(json, pos + 1)?;
            let mut next = pos + 5;
            match unit {
                0xD800..=0xDBFF => {
                    if bytes.get(next..next + 2) != Some(b"\\u")
                        || !matches!(unicode_unit(json, next + 2)?, 0xDC00..=0xDFFF)
                    {
                        return Err(invalid_unicode());
                    }
                    next += 6;
                }
                0xDC00..=0xDFFF => return Err(invalid_unicode()),
                _ => {}
            }
            Ok(next)
        }
        _ => Err(invalid_value()),
    }
}

#[inline]
fn scan_number(json: &str, start: usize) -> RawJsonResult<usize> {
    let bytes = json.as_bytes();
    let mut i = start;
    if bytes.get(i) == Some(&b'-') {
        i += 1;
    }
    match bytes.get(i) {
        Some(&b'0') => i += 1,
        Some(b'1'..=b'9') => {
            i += 1;
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return Err(invalid_value()),
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return Err(invalid_value());
        }
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let mut has_exp = false;
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        has_exp = true;
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return Err(invalid_value());
        }
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if has_exp || i - start >= 309 {
        let parsed = json[start..i].parse::<f64>().map_err(|_| invalid_value())?;
        if !parsed.is_finite() {
            return Err(invalid_value());
        }
    }
    Ok(i)
}

#[cold]
#[inline(never)]
fn recursion_limit_exceeded() -> RawJsonError {
    RawJsonError::RecursionLimit
}

#[inline]
fn hex_nibble(byte: u8) -> Option<u16> {
    match byte {
        b'0'..=b'9' => Some(u16::from(byte - b'0')),
        b'a'..=b'f' => Some(u16::from(byte - b'a' + 10)),
        b'A'..=b'F' => Some(u16::from(byte - b'A' + 10)),
        _ => None,
    }
}

fn unicode_unit(json: &str, start: usize) -> RawJsonResult<u16> {
    let Some(bytes) = json.as_bytes().get(start..start + 4) else {
        return Err(invalid_unicode());
    };
    let (Some(h0), Some(h1), Some(h2), Some(h3)) = (
        hex_nibble(bytes[0]),
        hex_nibble(bytes[1]),
        hex_nibble(bytes[2]),
        hex_nibble(bytes[3]),
    ) else {
        return Err(invalid_unicode());
    };
    Ok((h0 << 12) | (h1 << 8) | (h2 << 4) | h3)
}

#[cold]
#[inline(never)]
fn invalid_value() -> RawJsonError {
    RawJsonError::InvalidValue
}

#[cold]
#[inline(never)]
fn invalid_unicode() -> RawJsonError {
    RawJsonError::InvalidUnicode
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_scan_borrows_exact_spans_and_counts_the_root_in_the_depth_limit(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let input = r#" { "label" : [ "a,b", {"n":-0.0e+5} ] , "\u0061" : true } "#;
        let mut fields = Vec::new();
        visit_object(input, |name, value| fields.push((name.into_cow(), value)))?;
        assert!(matches!(fields[0].0, Cow::Borrowed("label")));
        assert_eq!(fields[0].1, r#"[ "a,b", {"n":-0.0e+5} ]"#);
        assert_eq!(fields[1], (Cow::Borrowed("a"), "true"));
        for depth in [127, 128] {
            let json = format!(r#"{{"key":{}0{}}}"#, "[".repeat(depth), "]".repeat(depth));
            assert_eq!(visit_object(&json, |_, _| {}).is_ok(), depth == 127);
        }
        Ok(())
    }

    #[test]
    fn validate_json_enforces_rfc8259_edge_cases_and_nesting_limit() {
        for valid in [
            "null",
            "true",
            "false",
            "0",
            "-0",
            "0.5",
            "1e0",
            "1.5E-2",
            "[]",
            "{}",
            r#"{"a":[1,true,false,null,"hi\n\t\"\\\/\u0041\uD83D\uDE00",{}]}"#,
            &format!("{}0{}", "[".repeat(128), "]".repeat(128)),
        ] {
            assert!(validate_json(valid).is_ok(), "should accept {valid}");
        }
        for invalid in [
            "",
            "   ",
            "01",
            "-01",
            "+1",
            "1.",
            ".5",
            "1e",
            "1e+",
            "1e9999",
            "\"raw\nnewline\"",
            "\"raw\x00nul\"",
            "\"\\x41\"",
            "\"\\u+041\"",
            "\"\\u-041\"",
            "\"\\uD800\"",
            "\"\\uDC00\"",
            "\"\\uD800\\u0041\"",
            "[1,]",
            "{\"a\":1,}",
            "{1:2}",
            "{\"a\" 1}",
            "true false",
            "tru",
            "fals",
            "nul",
            &format!("{}0{}", "[".repeat(129), "]".repeat(129)),
        ] {
            assert!(validate_json(invalid).is_err(), "should reject {invalid}");
        }
    }
}
