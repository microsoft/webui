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

    // Fast path: SWAR 8-byte scan for the first byte that needs escaping.
    let Some(pos) = find_first_escape(bytes) else {
        return Cow::Borrowed(input);
    };

    // Slow path: size the output exactly, since URL-like values grow by five
    // bytes per `/` and would otherwise reallocate partway through.
    let extra: usize = bytes[pos..].iter().map(|&b| escaped_extra_len(b)).sum();
    let mut out = String::with_capacity(input.len() + extra);
    out.push_str(&input[..pos]);

    let mut start = pos;
    let mut i = pos;
    while i < bytes.len() {
        let Some(rel) = find_first_escape(&bytes[i..]) else {
            break;
        };
        let index = i + rel;
        if let Some(replacement) = escaped_replacement(bytes[index]) {
            if start < index {
                out.push_str(&input[start..index]);
            }
            out.push_str(replacement);
            start = index + 1;
        }
        i = index + 1;
    }
    // Flush any remaining unescaped tail.
    if start < input.len() {
        out.push_str(&input[start..]);
    }

    Cow::Owned(out)
}

/// Bitmask covering the 6 HTML-escaped ASCII bytes (`"`, `&`, `'`, `/`, `<`, `>`),
/// all of which are strictly `< 64`.
const ESCAPE_MASK: u64 = (1u64 << b'"')
    | (1u64 << b'&')
    | (1u64 << b'\'')
    | (1u64 << b'/')
    | (1u64 << b'<')
    | (1u64 << b'>');

#[inline(always)]
const fn needs_escape(byte: u8) -> bool {
    byte < 64 && ((ESCAPE_MASK >> byte) & 1) != 0
}

#[inline(always)]
const fn has_zero_byte(x: u64) -> bool {
    (x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080) != 0
}

#[inline(always)]
const fn word_has_escape(w: u64) -> bool {
    // All 6 escaped bytes have `(b & 0xC0) == 0`; if every byte in the 8-byte
    // word has bit 6 or bit 7 set (ASCII letters, '_', non-ASCII UTF-8), skip immediately.
    if !has_zero_byte(w & 0xC0C0_C0C0_C0C0_C0C0) {
        return false;
    }
    has_zero_byte(w ^ 0x2626_2626_2626_2626) // '&'
        | has_zero_byte(w ^ 0x3C3C_3C3C_3C3C_3C3C) // '<'
        | has_zero_byte(w ^ 0x3E3E_3E3E_3E3E_3E3E) // '>'
        | has_zero_byte(w ^ 0x2222_2222_2222_2222) // '"'
        | has_zero_byte(w ^ 0x2727_2727_2727_2727) // '\''
        | has_zero_byte(w ^ 0x2F2F_2F2F_2F2F_2F2F) // '/'
}

#[inline]
fn find_first_escape(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0usize;
    let (chunks, tail) = bytes.as_chunks::<8>();
    for chunk in chunks {
        if word_has_escape(u64::from_ne_bytes(*chunk)) {
            for (i, &b) in chunk.iter().enumerate() {
                if needs_escape(b) {
                    return Some(offset + i);
                }
            }
        }
        offset += 8;
    }
    for (i, &b) in tail.iter().enumerate() {
        if needs_escape(b) {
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
fn escaped_chunks_from(input: &str, first: usize, mut append: impl FnMut(&str)) {
    let bytes = input.as_bytes();
    if first > 0 {
        append(&input[..first]);
    }
    let mut start = first;
    let mut i = first;
    while i < bytes.len() {
        let Some(rel) = find_first_escape(&bytes[i..]) else {
            break;
        };
        let index = i + rel;
        if let Some(replacement) = escaped_replacement(bytes[index]) {
            if start < index {
                append(&input[start..index]);
            }
            append(replacement);
            start = index + 1;
        }
        i = index + 1;
    }
    if start < input.len() {
        append(&input[start..]);
    }
}

#[cold]
#[inline(never)]
fn append_escaped_to_string_slow(output: &mut String, input: &str, first: usize) {
    output.reserve(input.len() + 8);
    escaped_chunks_from(input, first, |chunk| output.push_str(chunk));
}

#[cold]
#[inline(never)]
fn append_escaped_to_bytes_slow(output: &mut Vec<u8>, input: &str, first: usize) {
    output.reserve(input.len() + 8);
    escaped_chunks_from(input, first, |chunk| {
        output.extend_from_slice(chunk.as_bytes())
    });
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
    if memchr::memchr(b'\r', value.as_bytes()).is_none() {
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
    let bytes = css.as_bytes();
    let mut index = 0usize;
    while index + 7 <= bytes.len() {
        if is_style_end_tag(bytes, index) {
            return true;
        }
        index += 1;
    }
    false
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
    }

    impl ResponseWriter for StyleWriter {
        fn write(&mut self, content: &str) -> Result<()> {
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
        write_value_attribute(&mut writer, "\ré<&\"'/\r\nω\r")?;
        assert_eq!(
            writer.output,
            " value=\"&#13;é&lt;&amp;&quot;&#x27;&#x2F;&#13;\nω&#13;\""
        );
        Ok(())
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

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves that the 64-bit SWAR fast-path `word_has_escape(w)` is
    /// mathematically equivalent to scanning all 8 bytes with `needs_escape`
    /// across every possible 64-bit word (`2^64` inputs).
    #[kani::proof]
    fn verify_word_has_escape_matches_naive_across_all_u64() {
        let word: u64 = kani::any();
        let bytes = word.to_ne_bytes();
        let naive = bytes.iter().any(|&b| needs_escape(b));
        assert_eq!(word_has_escape(word), naive);
    }

    /// Proves that `find_first_escape` returns the exact same index as a naive
    /// linear scan for all slices up to 24 bytes (covering multi-chunk SWAR
    /// words and every possible 0..7 byte tail alignment).
    #[kani::proof]
    #[kani::unwind(26)]
    fn verify_find_first_escape_matches_naive_up_to_24_bytes() {
        let buf: [u8; 24] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let slice = &buf[..len];
        let naive = slice.iter().position(|&b| needs_escape(b));
        assert_eq!(find_first_escape(slice), naive);
    }

    /// Proves `escaped_replacement(b).is_some() == needs_escape(b)` for all 256 byte values.
    #[kani::proof]
    fn verify_needs_escape_matches_replacement_table() {
        let byte: u8 = kani::any();
        assert_eq!(needs_escape(byte), escaped_replacement(byte).is_some());
    }
}
