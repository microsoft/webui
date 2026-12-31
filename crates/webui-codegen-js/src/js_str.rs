// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Safe JavaScript string literal encoding and build-time HTML/CSS/JSON escaping.

use std::fmt::Write as _;

#[inline]
fn is_close_script_at(bytes: &[u8], lt_pos: usize) -> bool {
    lt_pos + 8 <= bytes.len() && bytes[lt_pos..lt_pos + 8].eq_ignore_ascii_case(b"</script")
}

fn push_js_string_quoted(out: &mut String, input: &str, quote: u8) {
    out.push(char::from(quote));
    let bytes = input.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let esc = match b {
            b'"' if quote == b'"' => Some("\\\""),
            b'\'' if quote == b'\'' => Some("\\'"),
            b'\\' => Some("\\\\"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0x08 => Some("\\b"),
            0x0C => Some("\\f"),
            // Escape `</script` (case-insensitive) as `<\/script` so generated JS
            // can never terminate an enclosing `<script>` tag.
            b'/' if i > 0 && is_close_script_at(bytes, i - 1) => Some("\\/"),
            0x00..=0x1F => {
                if start < i {
                    out.push_str(&input[start..i]);
                }
                let _ = write!(out, "\\u{b:04x}");
                i += 1;
                start = i;
                continue;
            }
            // U+2028 (E2 80 A8) and U+2029 (E2 80 A9) break older JS parsers.
            0xE2 if i + 2 < bytes.len()
                && bytes[i + 1] == 0x80
                && matches!(bytes[i + 2], 0xA8 | 0xA9) =>
            {
                if start < i {
                    out.push_str(&input[start..i]);
                }
                if bytes[i + 2] == 0xA8 {
                    out.push_str("\\u2028");
                } else {
                    out.push_str("\\u2029");
                }
                i += 3;
                start = i;
                continue;
            }
            _ => None,
        };
        if let Some(replacement) = esc {
            if start < i {
                out.push_str(&input[start..i]);
            }
            out.push_str(replacement);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < input.len() {
        out.push_str(&input[start..]);
    }
    out.push(char::from(quote));
}

/// Append `input` as a double-quoted JavaScript string literal (`"..."`) to `out`.
///
/// Escapes quotes, backslashes, control characters, line/paragraph separators
/// (U+2028/U+2029), and `</script` sequences so the emitted ESM can even be safely
/// embedded in inline `<script>` contexts without breaking tokenization.
pub(crate) fn push_js_string(out: &mut String, input: &str) {
    push_js_string_quoted(out, input, b'"');
}

/// Append `input` as a compact JavaScript string literal, choosing single quotes (`'...'`)
/// whenever `input` contains more double quotes than single quotes (eliminating `\"`
/// escapes inside HTML template literals).
pub(crate) fn push_js_html_string(out: &mut String, input: &str) {
    let mut dq = 0usize;
    let mut sq = 0usize;
    for b in input.bytes() {
        if b == b'"' {
            dq += 1;
        } else if b == b'\'' {
            sq += 1;
        }
    }
    push_js_string_quoted(out, input, if dq > sq { b'\'' } else { b'"' });
}

/// HTML-escape the six XSS-critical characters (`& < > " ' /`), matching
/// `webui_handler::encode_safe` byte-for-byte.
pub(crate) fn push_html_escaped(out: &mut String, input: &str) {
    let bytes = input.as_bytes();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let rep = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#x27;",
            b'/' => "&#x2F;",
            _ => continue,
        };
        if start < i {
            out.push_str(&input[start..i]);
        }
        out.push_str(rep);
        start = i + 1;
    }
    if start < input.len() {
        out.push_str(&input[start..]);
    }
}

/// HTML-escape `input` using the 6-character WebUI policy.
#[must_use]
pub(crate) fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    push_html_escaped(&mut out, input);
    out
}

/// Escape `&`, `"`, `<`, `>` for component asset `<link>` hrefs, matching
/// `push_escaped_html_attribute` in `webui-handler`.
pub(crate) fn push_escaped_link_href(out: &mut String, input: &str) {
    let mut start = 0usize;
    for (i, ch) in input.char_indices() {
        let rep = match ch {
            '&' => "&amp;",
            '"' => "&quot;",
            '<' => "&lt;",
            '>' => "&gt;",
            _ => continue,
        };
        if start < i {
            out.push_str(&input[start..i]);
        }
        out.push_str(rep);
        start = i + ch.len_utf8();
    }
    if start < input.len() {
        out.push_str(&input[start..]);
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

/// Return whether CSS text contains a case-insensitive `</style` sequence.
#[must_use]
pub(crate) fn style_text_needs_escape(css: &str) -> bool {
    let bytes = css.as_bytes();
    let mut i = 0usize;
    while i + 7 <= bytes.len() {
        if is_style_end_tag(bytes, i) {
            return true;
        }
        i += 1;
    }
    false
}

/// Escape case-insensitive `</style` as `<\/style`, matching `webui-handler`.
#[must_use]
pub(crate) fn escape_style_text(css: &str) -> String {
    if !style_text_needs_escape(css) {
        return css.to_owned();
    }
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len() + 8);
    let mut start = 0usize;
    let mut i = 0usize;
    while i + 7 <= bytes.len() {
        if is_style_end_tag(bytes, i) {
            out.push_str(&css[start..=i]);
            out.push_str("\\/");
            start = i + 2;
            i += 7;
        } else {
            i += 1;
        }
    }
    out.push_str(&css[start..]);
    out
}

/// Escape `</` as `<\/` inside JSON embedded in a `<script>` tag.
#[must_use]
pub(crate) fn escape_script_json(json: &str) -> String {
    if !json.contains("</") {
        return json.to_owned();
    }
    json.replace("</", "<\\/")
}

/// Build a `data:text/css,...` URI for CSS Module importmaps, matching
/// `webui_handler::css_module::build_importmap_tag` byte-for-byte.
#[must_use]
pub(crate) fn build_css_module_data_uri(css: &str) -> String {
    let mut out = String::with_capacity("data:text/css,".len() + css.len());
    out.push_str("data:text/css,");
    for b in css.bytes() {
        let needs_encoding = matches!(
            b,
            b'%' | b'#' | b'"' | b'<' | b'>' | b' ' | b'\t' | b'\n' | b'\r'
        ) || !(0x20..0x80).contains(&b);
        if needs_encoding {
            let _ = write!(out, "%{b:02X}");
        } else {
            out.push(char::from(b));
        }
    }
    out
}

/// Check whether a string is a safe bare JavaScript identifier for property access.
#[must_use]
pub(crate) fn is_js_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
        return false;
    }
    !matches!(
        s,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
            | "let"
            | "static"
            | "await"
    )
}

/// Emit a JavaScript property access on `obj` for `key` (`.key` if safe ident, else `["key"]`).
pub(crate) fn push_prop_access(out: &mut String, obj: &str, key: &str) {
    out.push_str(obj);
    if is_js_ident(key) {
        out.push('.');
        out.push_str(key);
    } else {
        out.push('[');
        push_js_string(out, key);
        out.push(']');
    }
}

/// Emit an optional JavaScript property access on `obj` for `key` (`?.key` if safe ident, else `?.["key"]`).
pub(crate) fn push_opt_prop_access(out: &mut String, obj: &str, key: &str) {
    out.push_str(obj);
    out.push_str("?.");
    if is_js_ident(key) {
        out.push_str(key);
    } else {
        out.push('[');
        push_js_string(out, key);
        out.push(']');
    }
}
