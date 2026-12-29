// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::borrow::Cow;
use std::fmt;
use webui_protocol::byte_scan::{find_byte as memchr, find_byte2 as memchr2};

const MAX_JSON_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum RawJsonError {
    InvalidValue,
    InvalidUnicode,
    RecursionLimit,
    UnterminatedString,
    UnexpectedEnd,
}

impl fmt::Display for RawJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidValue => "unexpected token in JSON value",
            Self::InvalidUnicode => "invalid Unicode surrogate pair",
            Self::RecursionLimit => "JSON nesting depth exceeded",
            Self::UnterminatedString => "unterminated raw JSON string",
            Self::UnexpectedEnd => "unexpected end of validated event state",
        })
    }
}

impl std::error::Error for RawJsonError {}

pub(super) type RawJsonResult<T> = std::result::Result<T, RawJsonError>;

pub(super) fn validate_json(json: &str) -> RawJsonResult<()> {
    let bytes = json.as_bytes();
    let end = scan_value(json, skip_ws(bytes, 0), 0)?;
    finish(bytes, end)
}

// Validate every member, including discarded values, as we find its bounds.
// Do not ask serde to walk a second time just to borrow the original spelling.
pub(super) fn visit_object<'a>(
    json: &'a str,
    mut visit: impl FnMut(Cow<'a, str>, &'a str),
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
    loop {
        let (after_key, start) = scan_object_key_colon(json, i)?;
        let name = &json[i + 1..after_key - 1];
        let key = if name.contains('\\') {
            Cow::Owned(
                webui_state::unescape_json_string(&json[i..after_key])
                    .map_err(|_| RawJsonError::InvalidValue)?,
            )
        } else {
            Cow::Borrowed(name)
        };
        let end = scan_value(json, start, 1)?;
        visit(key, &json[start..end]);
        i = skip_ws(bytes, end);
        match bytes.get(i) {
            Some(b',') => i = skip_ws(bytes, i + 1),
            Some(b'}') => return finish(bytes, i + 1),
            _ => return Err(invalid_value()),
        }
    }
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

// Number of decoded UTF-8 bytes in a validated, quoted string. Plain spans
// already are UTF-8; adjust the wire length only where an escape occurs.
pub(super) fn validated_string_len(quoted: &str) -> RawJsonResult<usize> {
    let raw = unquote(quoted)?;
    let mut len = raw.len();
    let mut rest = raw;
    while let Some(offset) = memchr(b'\\', rest.as_bytes()) {
        let escaped = &rest[offset + 1..];
        let (ch, consumed) = decoded_escape(escaped)?;
        len -= 1 + consumed - ch.len_utf8();
        rest = &escaped[consumed..];
    }
    Ok(len)
}

fn unquote(quoted: &str) -> RawJsonResult<&str> {
    quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(invalid_value)
}

// The leading backslash has already been consumed.
fn decoded_escape(escaped: &str) -> RawJsonResult<(char, usize)> {
    Ok(match escaped.as_bytes().first() {
        Some(b'u') => {
            let unit = unicode_unit(escaped, 1)?;
            if let Some(ch) = char::from_u32(u32::from(unit)) {
                (ch, 5)
            } else {
                let low = unicode_unit(escaped, 7)?;
                let ch = char::decode_utf16([unit, low])
                    .next()
                    .and_then(Result::ok)
                    .ok_or_else(invalid_unicode)?;
                (ch, 11)
            }
        }
        Some(b @ (b'"' | b'\\' | b'/')) => (char::from(*b), 1),
        Some(b'b') => ('\x08', 1),
        Some(b'f') => ('\x0c', 1),
        Some(b'n') => ('\n', 1),
        Some(b'r') => ('\r', 1),
        Some(b't') => ('\t', 1),
        _ => return Err(invalid_value()),
    })
}

fn string_end(bytes: &[u8], start: usize) -> RawJsonResult<usize> {
    let mut cursor = start + 1;
    while let Some(offset) = memchr2(b'"', b'\\', &bytes[cursor..]) {
        cursor += offset + 1;
        if bytes[cursor - 1] == b'"' {
            return Ok(cursor);
        }
        cursor += 1;
    }
    Err(RawJsonError::UnterminatedString)
}

// Delimit one value inside an already validated JSON span. The grammar has
// established matching delimiters, so even a discarded nested object only
// needs a depth counter, not a fresh serde deserializer or nesting stack.
pub(super) fn take_validated<'a>(input: &mut &'a str) -> RawJsonResult<&'a str> {
    let bytes = input.as_bytes();
    let end = match bytes.first() {
        Some(b'"') => string_end(bytes, 0)?,
        Some(b'{' | b'[') => {
            let mut depth = 1usize;
            let mut i = 1;
            while depth != 0 {
                match bytes.get(i) {
                    Some(b'"') => {
                        i = string_end(bytes, i)?;
                        continue;
                    }
                    Some(b'{' | b'[') => depth += 1,
                    Some(b'}' | b']') => depth -= 1,
                    Some(_) => {}
                    None => return Err(invalid_value()),
                }
                i += 1;
            }
            i
        }
        Some(b'-' | b'0'..=b'9' | b'n' | b't' | b'f') => bytes
            .iter()
            .position(|b| b.is_ascii_whitespace() || matches!(b, b',' | b']' | b'}'))
            .unwrap_or(bytes.len()),
        _ => return Err(invalid_value()),
    };
    let (value, rest) = input.split_at(end);
    *input = rest;
    Ok(value)
}

// Unescaped member names borrow the input. Escaped names use one buffer
// throughout the walk, bounded by the candidate compiled key's encoded size.
pub(super) fn validated_key<'a>(
    quoted: &'a str,
    scratch: &'a mut String,
) -> RawJsonResult<&'a str> {
    let raw = unquote(quoted)?;
    let Some((prefix, mut escaped)) = raw.split_once('\\') else {
        return Ok(raw);
    };
    scratch.clear();
    scratch.push_str(prefix);
    loop {
        let (ch, n) = decoded_escape(escaped)?;
        scratch.push(ch);
        let rest = &escaped[n..];
        if let Some((prefix, tail)) = rest.split_once('\\') {
            scratch.push_str(prefix);
            escaped = tail;
        } else {
            scratch.push_str(rest);
            return Ok(scratch);
        }
    }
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
        visit_object(input, |name, value| fields.push((name, value)))?;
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
    fn validated_string_byte_count_matches_serde_for_plain_and_escaped_unicode(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        for quoted in [
            r#""""#,
            r#""literal é界🙂""#,
            r#""\b\f\n\r\t\/\\\"""#,
            r#""\u0000\u007f\u0080\u07ff\u0800\uffff""#,
            r#""é\ud800\udc00界\udbff\udfff\/\u00e9𐀀""#,
            r#""\\uD83D\\uDE42\\\/""#,
        ] {
            assert_eq!(
                validated_string_len(quoted)?,
                serde_json::from_str::<String>(quoted)?.len(),
                "{quoted}"
            );
        }
        Ok(())
    }

    #[test]
    fn validated_cursor_borrows_nested_values_and_reuses_escaped_key_scratch(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let encoded = r#""\ud83d\ude42\b\f\n\r\t\/\\\"\u0069é""#;
        let value = r#"{"nested":[{},{"str":"},{\"[]\\\""}]}"#;
        let expected: String = serde_json::from_str(encoded)?;
        let mut scratch = String::new();
        assert_eq!(validated_key(encoded, &mut scratch).unwrap(), expected);
        let capacity = scratch.capacity();
        let input = format!(
            r#"{{{}"id":7}}"#,
            format!("{encoded}:{value},").repeat(4096)
        );
        validate_json(&input).unwrap();
        let mut cursor = &input[1..];
        for _ in 0..4096 {
            let key = take_validated(&mut cursor).unwrap();
            assert_eq!(validated_key(key, &mut scratch).unwrap(), expected);
            assert_eq!(scratch.capacity(), capacity);
            cursor = &cursor[1..]; // colon
            let start = cursor.as_ptr();
            let leaf = take_validated(&mut cursor).unwrap();
            assert_eq!(leaf, value);
            assert_eq!(leaf.as_ptr(), start);
            cursor = &cursor[1..]; // comma
        }
        assert_eq!(cursor, r#""id":7}"#);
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
