// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Safe JavaScript string literal encoding and build-time HTML/CSS/JSON escaping.

use std::fmt::Write as _;

/// Append `input` as a double-quoted JavaScript string literal (`"..."`) to `out`.
///
/// Escapes quotes, backslashes, control characters, line/paragraph separators
/// (U+2028/U+2029), and `</` sequences so the emitted ESM can even be safely
/// embedded in inline `<script>` contexts without breaking tokenization.
pub(crate) fn push_js_string(out: &mut String, input: &str) {
    out.push('"');
    let bytes = input.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let esc = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0x08 => Some("\\b"),
            0x0C => Some("\\f"),
            // Escape `</` as `<\/` so generated JS never contains `</script>`.
            b'/' if i > 0 && bytes[i - 1] == b'<' => Some("\\/"),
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
    out.push('"');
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

/// Canonicalize a JSON string with alphabetically sorted object keys at every
/// depth (iteratively, no recursion), matching standalone `serde_json` (`BTreeMap`)
/// serialization used by `@microsoft/webui` for `renderPartial` / `renderComponentTemplates`.
pub(crate) fn canonicalize_json_sorted(json: &str) -> Result<String, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    let mut out = String::with_capacity(json.len());
    enum Op<'a> {
        Val(&'a serde_json::Value),
        Lit(&'static str),
        Key(&'a str),
    }
    let mut stack = vec![Op::Val(&value)];
    while let Some(op) = stack.pop() {
        match op {
            Op::Lit(s) => out.push_str(s),
            Op::Key(k) => {
                if let Ok(encoded) = serde_json::to_string(k) {
                    out.push_str(&encoded);
                }
                out.push(':');
            }
            Op::Val(v) => match v {
                serde_json::Value::Null => out.push_str("null"),
                serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                serde_json::Value::Number(n) => {
                    if let Ok(s) = serde_json::to_string(n) {
                        out.push_str(&s);
                    }
                }
                serde_json::Value::String(s) => {
                    if let Ok(encoded) = serde_json::to_string(s) {
                        out.push_str(&encoded);
                    }
                }
                serde_json::Value::Array(arr) => {
                    out.push('[');
                    stack.push(Op::Lit("]"));
                    for (i, item) in arr.iter().enumerate().rev() {
                        stack.push(Op::Val(item));
                        if i > 0 {
                            stack.push(Op::Lit(","));
                        }
                    }
                }
                serde_json::Value::Object(map) => {
                    out.push('{');
                    stack.push(Op::Lit("}"));
                    let mut entries: Vec<(&str, &serde_json::Value)> =
                        map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                    entries.sort_unstable_by_key(|&(k, _)| k);
                    for (i, (k, val)) in entries.into_iter().enumerate().rev() {
                        stack.push(Op::Val(val));
                        stack.push(Op::Key(k));
                        if i > 0 {
                            stack.push(Op::Lit(","));
                        }
                    }
                }
            },
        }
    }
    Ok(out)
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

/// Replace top-level `"h":"..."` with `""` and append `,"se":1`, matching
/// `write_elided_template_json` in `webui-handler` byte-for-byte.
#[must_use]
pub(crate) fn elide_template_root_html(json: &str) -> String {
    let trimmed = json.trim_end();
    if let (Some((val_start, val_end)), true) =
        (find_top_level_h_value_span(trimmed), trimmed.ends_with('}'))
    {
        if val_start < val_end {
            let mut out = String::with_capacity(trimmed.len() - (val_end - val_start) + 7);
            out.push_str(&trimmed[..val_start]);
            out.push_str(&trimmed[val_end..trimmed.len() - 1]);
            out.push_str(",\"se\":1}");
            return out;
        }
    }
    json.to_owned()
}

fn find_top_level_h_value_span(json: &str) -> Option<(usize, usize)> {
    let bytes = json.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= len || bytes[i] != b'{' {
        return None;
    }
    i += 1;
    let mut depth = 1usize;
    let mut expecting_key = true;

    while i < len {
        match bytes[i] {
            b'"' => {
                let key_start = i + 1;
                i = scan_json_str_end(bytes, i)?;
                let key_end = i - 1;
                if depth == 1 && expecting_key {
                    let is_h = key_end == key_start + 1 && bytes[key_start] == b'h';
                    while i < len && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < len && bytes[i] == b':' {
                        i += 1;
                        while i < len && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if is_h && i < len && bytes[i] == b'"' {
                            let val_start = i + 1;
                            let after_quote = scan_json_str_end(bytes, i)?;
                            return Some((val_start, after_quote - 1));
                        }
                    }
                    expecting_key = false;
                }
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            b',' if depth == 1 => {
                expecting_key = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn scan_json_str_end(bytes: &[u8], open_quote: usize) -> Option<usize> {
    let mut i = open_quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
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
