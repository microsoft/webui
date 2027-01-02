// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Minimal HTML entity encoding for safe embedding of dynamic values.
//!
//! A focused, zero-dependency implementation that covers the six characters
//! needed for XSS prevention in HTML text and attribute contexts.

use std::borrow::Cow;

use crate::{ResponseWriter, Result};

/// Characters escaped and their replacements:
///
/// * `&` → `&amp;`
/// * `<` → `&lt;`
/// * `>` → `&gt;`
/// * `"` → `&quot;`
/// * `'` → `&#x27;`
/// * `/` → `&#x2F;`
///
/// Returns [`Cow::Borrowed`] when the input contains no characters that need
/// escaping (zero-allocation fast path).
pub fn encode_safe(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();

    // Fast path: 8-byte unrolled LUT scan for the first byte that needs escaping.
    let Some(pos) = find_first_escape(bytes) else {
        return Cow::Borrowed(input);
    };

    // Slow path: size the output exactly, since URL-like values grow by five
    // bytes per `/` and would otherwise reallocate partway through.
    let extra: usize = bytes[pos..].iter().map(|&b| escaped_extra_len(b)).sum();
    let mut out = String::with_capacity(input.len() + extra);
    append_escaped_chunks_from(input, pos, EscapeTarget::String(&mut out));

    Cow::Owned(out)
}

/// 256-byte lookup table mapping the 6 HTML-escaped ASCII bytes to non-zero
/// replacement codes (`0` = safe byte). Outperforms SWAR on real-world strings
/// containing spaces, digits, hyphens, and dots where `(b & 0xC0) == 0`.
const ESCAPE_LUT: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'&' as usize] = 1;
    table[b'<' as usize] = 2;
    table[b'>' as usize] = 3;
    table[b'"' as usize] = 4;
    table[b'\'' as usize] = 5;
    table[b'/' as usize] = 6;
    table
};

#[inline(always)]
fn find_first_escape(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0usize;
    let (chunks, tail) = bytes.as_chunks::<8>();
    for c in chunks {
        if (ESCAPE_LUT[usize::from(c[0])]
            | ESCAPE_LUT[usize::from(c[1])]
            | ESCAPE_LUT[usize::from(c[2])]
            | ESCAPE_LUT[usize::from(c[3])]
            | ESCAPE_LUT[usize::from(c[4])]
            | ESCAPE_LUT[usize::from(c[5])]
            | ESCAPE_LUT[usize::from(c[6])]
            | ESCAPE_LUT[usize::from(c[7])])
            != 0
        {
            for (i, &b) in c.iter().enumerate() {
                if ESCAPE_LUT[usize::from(b)] != 0 {
                    return Some(offset + i);
                }
            }
        }
        offset += 8;
    }
    for (i, &b) in tail.iter().enumerate() {
        if ESCAPE_LUT[usize::from(b)] != 0 {
            return Some(offset + i);
        }
    }
    None
}

#[inline]
const fn escaped_replacement(byte: u8) -> Option<&'static str> {
    match byte {
        b'&' => Some("&amp;"),
        b'<' => Some("&lt;"),
        b'>' => Some("&gt;"),
        b'"' => Some("&quot;"),
        b'\'' => Some("&#x27;"),
        b'/' => Some("&#x2F;"),
        _ => None,
    }
}

#[inline]
const fn replacement_for_code(code: u8) -> &'static str {
    match code {
        1 => "&amp;",
        2 => "&lt;",
        3 => "&gt;",
        4 => "&quot;",
        5 => "&#x27;",
        _ => "&#x2F;",
    }
}

enum EscapeTarget<'a> {
    String(&'a mut String),
    Bytes(&'a mut Vec<u8>),
    #[cfg(test)]
    Callback(&'a mut dyn FnMut(&str)),
}

impl EscapeTarget<'_> {
    #[inline]
    fn push_str(&mut self, chunk: &str) {
        match self {
            Self::String(out) => out.push_str(chunk),
            Self::Bytes(out) => out.extend_from_slice(chunk.as_bytes()),
            #[cfg(test)]
            Self::Callback(cb) => cb(chunk),
        }
    }
}

#[cold]
#[inline(never)]
fn append_escaped_chunks_from(input: &str, first: usize, mut target: EscapeTarget<'_>) {
    let bytes = input.as_bytes();
    if first > 0 {
        target.push_str(&input[..first]);
    }
    // `first` is already known to be an escape byte — emit it directly without re-scanning.
    let first_code = ESCAPE_LUT[usize::from(bytes[first])];
    if first_code != 0 {
        target.push_str(replacement_for_code(first_code));
    }
    let mut start = first + 1;
    let mut i = first + 1;
    while i < bytes.len() {
        let Some(rel) = find_first_escape(&bytes[i..]) else {
            break;
        };
        let index = i + rel;
        let code = ESCAPE_LUT[usize::from(bytes[index])];
        if code != 0 {
            if start < index {
                target.push_str(&input[start..index]);
            }
            target.push_str(replacement_for_code(code));
            start = index + 1;
        }
        i = index + 1;
    }
    if start < input.len() {
        target.push_str(&input[start..]);
    }
}

#[cold]
#[inline(never)]
fn append_escaped_to_string_slow(output: &mut String, input: &str, first: usize) {
    output.reserve(input.len() + 8);
    append_escaped_chunks_from(input, first, EscapeTarget::String(output));
}

#[cold]
#[inline(never)]
fn append_escaped_to_bytes_slow(output: &mut Vec<u8>, input: &str, first: usize) {
    output.reserve(input.len() + 8);
    append_escaped_chunks_from(input, first, EscapeTarget::Bytes(output));
}

/// Append HTML-escaped text directly to a string using [`crate::encode_safe`]'s entity rules.
#[doc(hidden)]
#[inline]
pub fn append_escaped_to_string(output: &mut String, input: &str) {
    match find_first_escape(input.as_bytes()) {
        None => output.push_str(input),
        Some(first) => append_escaped_to_string_slow(output, input, first),
    }
}

/// Append an HTML double-quoted URL attribute value (`&`, `"`, `<`, `>`)
/// directly to a string without escaping `/` path separators.
#[inline]
pub(crate) fn append_escaped_href_to_string(output: &mut String, input: &str) {
    let bytes = input.as_bytes();
    let Some(first) = bytes
        .iter()
        .position(|&b| matches!(b, b'&' | b'"' | b'<' | b'>'))
    else {
        output.push_str(input);
        return;
    };
    output.push_str(&input[..first]);
    let mut start = first;
    for (offset, &byte) in bytes[first..].iter().enumerate() {
        let entity = match byte {
            b'&' => "&amp;",
            b'"' => "&quot;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            _ => continue,
        };
        let index = first + offset;
        if start < index {
            output.push_str(&input[start..index]);
        }
        output.push_str(entity);
        start = index + 1;
    }
    if start < input.len() {
        output.push_str(&input[start..]);
    }
}

/// Append HTML-escaped text directly to a byte buffer using [`crate::encode_safe`]'s entity rules.
#[doc(hidden)]
#[inline]
pub fn append_escaped_to_bytes(output: &mut Vec<u8>, input: &str) {
    match find_first_escape(input.as_bytes()) {
        None => output.extend_from_slice(input.as_bytes()),
        Some(first) => append_escaped_to_bytes_slow(output, input, first),
    }
}

/// Emit a form value without losing carriage returns during HTML parsing.
pub(crate) fn write_value_attribute(writer: &mut dyn ResponseWriter, value: &str) -> Result<()> {
    if webui_protocol::byte_scan::find_byte(b'\r', value.as_bytes()).is_none() {
        return writer.write_escaped_attribute("value", value);
    }
    write_value_with_carriage_returns(writer, value)
}

#[cold]
#[inline(never)]
fn write_value_with_carriage_returns(writer: &mut dyn ResponseWriter, value: &str) -> Result<()> {
    writer.write(" value=\"")?;
    let mut start = 0;
    for (index, &byte) in value.as_bytes().iter().enumerate() {
        let replacement = if byte == b'\r' {
            "&#13;"
        } else if let Some(replacement) = escaped_replacement(byte) {
            replacement
        } else {
            continue;
        };
        if start < index {
            writer.write(&value[start..index])?;
        }
        writer.write(replacement)?;
        start = index + 1;
    }
    if start < value.len() {
        writer.write(&value[start..])?;
    }
    writer.write("\"")
}

/// Bytes [`encode_safe`] adds when it replaces `b` with its entity.
#[inline]
const fn escaped_extra_len(b: u8) -> usize {
    match b {
        b'&' => 4,
        b'<' | b'>' => 3,
        b'"' | b'\'' | b'/' => 5,
        _ => 0,
    }
}

#[inline]
fn is_style_end_tag(bytes: &[u8], index: usize) -> bool {
    bytes[index] == b'<'
        && bytes[index + 1] == b'/'
        && bytes[index + 2].eq_ignore_ascii_case(&b's')
        && bytes[index + 3].eq_ignore_ascii_case(&b't')
        && bytes[index + 4].eq_ignore_ascii_case(&b'y')
        && bytes[index + 5].eq_ignore_ascii_case(&b'l')
        && bytes[index + 6].eq_ignore_ascii_case(&b'e')
}

/// Return whether CSS needs escaping before it is written into a `<style>`.
pub(crate) fn style_text_needs_escape(css: &str) -> bool {
    css.as_bytes()
        .windows(7)
        .any(|window| is_style_end_tag(window, 0))
}

/// Write CSS into an HTML `<style>` raw-text element without allowing an
/// authored, case-insensitive `</style` sequence to terminate the element.
///
/// Escaping only the slash (`<\/style`) preserves the CSS string value and
/// keeps the ordinary path allocation-free.
pub(crate) fn write_style_text(writer: &mut dyn ResponseWriter, css: &str) -> Result<()> {
    let bytes = css.as_bytes();
    let mut chunk_start = 0usize;
    let mut index = 0usize;
    while index + 7 <= bytes.len() {
        if is_style_end_tag(bytes, index) {
            writer.write(&css[chunk_start..index + 1])?;
            writer.write("\\/")?;
            chunk_start = index + 2;
            index += 7;
        } else {
            index += 1;
        }
    }
    writer.write(&css[chunk_start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_append_preserves_existing_content_and_encoding() {
        let ascii: String = (0..=127).map(char::from).collect();
        for input in ["", "plain text", "&<>\"'/", "&amp;", "é水🙂/", &ascii] {
            let expected = format!("prefix{}", encode_safe(input));
            let mut text = String::from("prefix");
            let mut bytes = b"prefix".to_vec();
            append_escaped_to_string(&mut text, input);
            append_escaped_to_bytes(&mut bytes, input);
            assert_eq!(text, expected);
            assert_eq!(bytes, expected.as_bytes());
        }
    }

    #[derive(Default)]
    struct StyleWriter {
        output: String,
        writes: usize,
        empty_writes: usize,
    }

    impl ResponseWriter for StyleWriter {
        fn write(&mut self, content: &str) -> Result<()> {
            if content.is_empty() {
                self.empty_writes += 1;
            }
            self.output.push_str(content);
            self.writes += 1;
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn value_attribute_preserves_carriage_returns_and_escapes() -> Result<()> {
        let mut writer = StyleWriter::default();
        write_value_attribute(&mut writer, "\ré<>&\"'/\r\nω\r")?;
        assert_eq!(
            writer.output,
            " value=\"&#13;é&lt;&gt;&amp;&quot;&#x27;&#x2F;&#13;\nω&#13;\""
        );
        assert_eq!(
            writer.empty_writes, 0,
            "escaped value writer must not emit redundant empty chunks"
        );
        Ok(())
    }

    #[test]
    fn find_first_escape_detects_duplicate_escapes_in_same_8_byte_chunk() {
        // Two identical escape bytes in the same 8-byte chunk cancel under XOR
        // and would be missed if bitwise OR were mutated to XOR.
        for i in 0..8 {
            for j in (i + 1)..8 {
                let mut buf = [b'a'; 8];
                buf[i] = b'&';
                buf[j] = b'&';
                assert_eq!(
                    find_first_escape(&buf),
                    Some(i),
                    "pair ({i}, {j}) in 8-byte chunk"
                );
            }
        }
    }

    #[test]
    fn escaped_chunks_from_never_emits_empty_chunks() {
        for (input, expected) in [
            ("&", "&amp;"),
            ("&&", "&amp;&amp;"),
            ("a&b", "a&amp;b"),
            ("&a&", "&amp;a&amp;"),
            ("prefix<middle>suffix", "prefix&lt;middle&gt;suffix"),
        ] {
            let first = find_first_escape(input.as_bytes()).expect("contains escape");
            let mut out = String::new();
            let mut cb = |chunk: &str| {
                assert!(!chunk.is_empty(), "empty chunk emitted for input {input:?}");
                out.push_str(chunk);
            };
            append_escaped_chunks_from(input, first, EscapeTarget::Callback(&mut cb));
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn append_escaped_href_preserves_slashes_and_escapes_attr_delimiters() {
        for (input, expected) in [
            ("/plain/path", "/plain/path"),
            ("/a?x=1&y=2", "/a?x=1&amp;y=2"),
            ("/a\"b<c>d/e", "/a&quot;b&lt;c&gt;d/e"),
            ("&\"<>tail", "&amp;&quot;&lt;&gt;tail"),
            ("lead&", "lead&amp;"),
        ] {
            let mut out = String::from("href=");
            append_escaped_href_to_string(&mut out, input);
            assert_eq!(out, format!("href={expected}"), "input={input:?}");
        }
    }

    #[test]
    fn escaped_extra_len_matches_entity_growth() {
        assert_eq!(escaped_extra_len(b'&'), "&amp;".len() - 1);
        assert_eq!(escaped_extra_len(b'<'), "&lt;".len() - 1);
        assert_eq!(escaped_extra_len(b'>'), "&gt;".len() - 1);
        assert_eq!(escaped_extra_len(b'"'), "&quot;".len() - 1);
        assert_eq!(escaped_extra_len(b'\''), "&#x27;".len() - 1);
        assert_eq!(escaped_extra_len(b'/'), "&#x2F;".len() - 1);
        assert_eq!(escaped_extra_len(b'a'), 0);
    }

    #[test]
    fn no_escaping_returns_borrowed() {
        let input = "Hello World 123";
        let result = encode_safe(input);
        assert!(matches!(result, Cow::Borrowed(_)));
        assert_eq!(result, "Hello World 123");
    }

    #[test]
    fn empty_string_returns_borrowed() {
        let result = encode_safe("");
        assert!(matches!(result, Cow::Borrowed(_)));
        assert_eq!(result, "");
    }

    #[test]
    fn preserves_unicode() {
        assert_eq!(encode_safe("こんにちは"), "こんにちは");
        assert!(matches!(encode_safe("こんにちは"), Cow::Borrowed(_)));
    }

    #[test]
    fn mixed_unicode_and_special() {
        assert_eq!(encode_safe("日本語&テスト"), "日本語&amp;テスト");
    }

    #[test]
    fn escapes_at_start() {
        assert_eq!(encode_safe("&start"), "&amp;start");
    }

    #[test]
    fn escapes_at_end() {
        assert_eq!(encode_safe("end&"), "end&amp;");
    }

    #[test]
    fn multiple_consecutive_escapes() {
        assert_eq!(encode_safe("&&"), "&amp;&amp;");
    }

    #[test]
    fn realistic_xss_attempt() {
        assert_eq!(
            encode_safe("<script>alert('xss')</script>"),
            "&lt;script&gt;alert(&#x27;xss&#x27;)&lt;&#x2F;script&gt;"
        );
    }

    #[test]
    fn escapes_all_known_special_chars() {
        // Verify all six special characters are escaped correctly.
        let test_cases = [
            ("", ""),
            ("hello", "hello"),
            ("&", "&amp;"),
            ("<", "&lt;"),
            (">", "&gt;"),
            ("\"", "&quot;"),
            ("'", "&#x27;"),
            ("/", "&#x2F;"),
            ("a&b<c>d\"e'f/g", "a&amp;b&lt;c&gt;d&quot;e&#x27;f&#x2F;g"),
        ];
        for (input, expected) in test_cases {
            assert_eq!(encode_safe(input), expected, "Failed for input: {input:?}");
        }
    }

    #[test]
    fn lut_scan_handles_every_offset_across_8_byte_chunks_and_utf8() {
        for (ch, entity) in [
            ('&', "&amp;"),
            ('<', "&lt;"),
            ('>', "&gt;"),
            ('"', "&quot;"),
            ('\'', "&#x27;"),
            ('/', "&#x2F;"),
        ] {
            for prefix_len in 0..=17 {
                // Mix ASCII digits/spaces/hyphens that previously missed SWAR's 0xC0 early-out.
                let prefix: String = "01-3 5.789-a c.e12".chars().take(prefix_len).collect();
                let input = format!("{prefix}{ch}tail-99{ch}");
                let expected = format!("{prefix}{entity}tail-99{entity}");
                assert_eq!(encode_safe(&input), expected, "prefix_len={prefix_len}");
                let mut s = String::new();
                let mut b = Vec::new();
                append_escaped_to_string(&mut s, &input);
                append_escaped_to_bytes(&mut b, &input);
                assert_eq!(s, expected);
                assert_eq!(b, expected.as_bytes());
            }
        }
        // Multi-byte UTF-8 straddling an 8-byte chunk boundary followed by an escape.
        let utf8 = "abcdef\u{1F642}gh/ij";
        let expected = "abcdef\u{1F642}gh&#x2F;ij";
        assert_eq!(encode_safe(utf8), expected);
    }

    #[test]
    fn style_text_preserves_normal_bytes_in_one_write() {
        let mut writer = StyleWriter::default();
        write_style_text(&mut writer, ".card{content:'normal / style'}").unwrap();
        assert_eq!(writer.output, ".card{content:'normal / style'}");
        assert_eq!(writer.writes, 1);
    }

    #[test]
    fn style_text_escapes_mixed_case_end_tags() {
        let mut writer = StyleWriter::default();
        write_style_text(
            &mut writer,
            ".a{content:'</style>'}.b{content:'</StYlE attr>'}",
        )
        .unwrap();
        assert_eq!(
            writer.output,
            ".a{content:'<\\/style>'}.b{content:'<\\/StYlE attr>'}"
        );
    }

    #[test]
    fn style_text_escape_detection_matches_writer() {
        let cases = [
            ("", false),
            ("</styl", false),
            ("< /style", false),
            ("<\\/style", false),
            ("</style", true),
            ("prefix</STYLE>suffix", true),
            ("a</StYlE attr>b", true),
        ];

        for (css, expected) in cases {
            assert_eq!(
                style_text_needs_escape(css),
                expected,
                "unexpected detection for {css:?}"
            );

            let mut writer = StyleWriter::default();
            write_style_text(&mut writer, css).unwrap();
            assert_eq!(
                writer.output != css,
                expected,
                "writer and detector diverged for {css:?}"
            );
        }
    }
}
