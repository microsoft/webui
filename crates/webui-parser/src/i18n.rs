// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Typed `{{@key ...}}` compiler grammar and shared scanner helpers.
//!
//! Shared between the SSR parser (`lib.rs`, `handlebars_parser.rs`,
//! `inline_light_dom`) and the WebUI client metadata plugin (`plugin/webui.rs`).
//! All scanning is strictly iterative, linear-time, and regex-free.

use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue, MAX_MESSAGE_ARGS};

use crate::diagnostic::{codes, Diagnostic};
use crate::{is_valid_binding_path, ParserError, Result};

/// Maximum accepted byte length of a single `{{@...}}` marker body.
const MAX_MESSAGE_EXPR_BYTES: usize = 4096;

/// Human-readable list of allowed inert text attributes for diagnostics.
pub(crate) const ALLOWED_ATTRIBUTES_HELP: &str =
    "`title`, `aria-label`, `aria-description`, `placeholder`, `alt`, or `label`";

/// Return `true` when `name` is an inert text attribute that may contain
/// `{{@...}}` localized message markers.
#[must_use]
pub(crate) fn allowed_attribute(name: &str) -> bool {
    match name.len() {
        3 => name.eq_ignore_ascii_case("alt"),
        5 => name.eq_ignore_ascii_case("title") || name.eq_ignore_ascii_case("label"),
        10 => name.eq_ignore_ascii_case("aria-label"),
        11 => name.eq_ignore_ascii_case("placeholder"),
        16 => name.eq_ignore_ascii_case("aria-description"),
        _ => false,
    }
}

/// Find the byte offset of the first `}` of the closing `}}` for a double-brace
/// binding starting at `start` (the byte position immediately AFTER `{{`).
///
/// Respects single-quoted (`'...'`) and double-quoted (`"..."`) string literals
/// with backslash escapes so `}}` inside a quoted literal does not prematurely
/// terminate the binding.
#[must_use]
pub(crate) fn binding_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                if i + 1 < bytes.len() {
                    i += 2;
                } else {
                    return None;
                }
            } else if b == q {
                quote = None;
                i += 1;
            } else {
                i += 1;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
        } else if b == b'}' && bytes.get(i + 1) == Some(&b'}') {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

/// Fast zero-allocation check for whether `text` contains any `{{@...}}` or
/// `{{{@...}}}` localized message marker prefix.
#[must_use]
pub(crate) fn contains_message_marker(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(rel) = text[cursor..].find("{{") else {
            return false;
        };
        let mut i = cursor + rel + 2;
        while i < bytes.len() && bytes[i] == b'{' {
            i += 1;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'@') {
            return true;
        }
        cursor = i;
    }
    false
}

/// Parse a trimmed `{{@...}}` marker body (starting with `@`, WITHOUT braces)
/// into a canonical [`MessageUse`] with named arguments sorted by name.
pub(crate) fn parse_marker(expr: &str) -> Result<MessageUse> {
    let trimmed = expr.trim();
    if trimmed.len() > MAX_MESSAGE_EXPR_BYTES {
        return Err(invalid_marker_error(
            trimmed,
            "localized message expression exceeds maximum length",
            "shorten the message marker or move long literal text into the locale catalog",
        ));
    }
    let Some(rest) = trimmed.strip_prefix('@') else {
        return Err(invalid_marker_error(
            trimmed,
            "localized message marker must start with `@`",
            "write `{{@key}}` or `{{@namespace.key arg}}`",
        ));
    };

    let (key, mut pos) = scan_key(trimmed, rest)?;
    let bytes = rest.as_bytes();
    let mut args: Vec<MessageArg> = Vec::new();
    let mut has_named = false;
    let mut has_positional = false;

    while pos < bytes.len() {
        pos = skip_ascii_ws(bytes, pos);
        if pos >= bytes.len() {
            break;
        }
        if args.len() >= MAX_MESSAGE_ARGS {
            return Err(invalid_marker_error(
                trimmed,
                format!("localized message has more than {MAX_MESSAGE_ARGS} arguments"),
                "reduce the number of message arguments to at most 16",
            ));
        }

        let (arg, next_pos) = scan_argument(trimmed, rest, pos)?;
        if arg.name.is_empty() {
            if has_named {
                return Err(invalid_marker_error(
                    trimmed,
                    "cannot mix positional and named arguments in a localized message",
                    "use either one positional argument (`{{@key value}}`) or all named arguments (`{{@key a=x b=y}}`)",
                ));
            }
            if has_positional {
                return Err(invalid_marker_error(
                    trimmed,
                    "localized messages accept at most one positional argument",
                    "use named arguments for multiple values, e.g. `{{@results count=n query=term}}`",
                ));
            }
            has_positional = true;
        } else {
            if has_positional {
                return Err(invalid_marker_error(
                    trimmed,
                    "cannot mix positional and named arguments in a localized message",
                    "use either one positional argument (`{{@key value}}`) or all named arguments (`{{@key a=x b=y}}`)",
                ));
            }
            has_named = true;
        }

        args.push(arg);
        pos = next_pos;
    }

    if has_named {
        args.sort_by(|a, b| a.name.cmp(&b.name));
        for pair in args.windows(2) {
            if pair[0].name == pair[1].name {
                return Err(invalid_marker_error(
                    trimmed,
                    format!("duplicate message argument `{}`", pair[0].name),
                    "pass each named argument only once",
                ));
            }
        }
    }

    Ok(MessageUse {
        key: key.to_string(),
        args,
        slot: 0,
    })
}

/// Format a [`MessageUse`] back into `{{@key ...}}` source syntax, choosing
/// string literal quotes that do not conflict with an enclosing HTML attribute
/// quote (`Some('"')` uses single quotes; `Some('\'')` or `None` uses double
/// quotes).
pub(crate) fn format_marker_for_quote(
    msg: &MessageUse,
    attr_quote: Option<char>,
    out: &mut String,
) {
    let quote = match attr_quote {
        Some('"') => '\'',
        _ => '"',
    };
    out.push_str("{{@");
    out.push_str(&msg.key);
    for arg in &msg.args {
        out.push(' ');
        if !arg.name.is_empty() {
            out.push_str(&arg.name);
            out.push('=');
        }
        match &arg.value {
            MessageValue::Path(path) => out.push_str(path),
            MessageValue::Number(num) => out.push_str(num),
            MessageValue::Text(text) => push_quoted_literal(text, quote, attr_quote, out),
        }
    }
    out.push_str("}}");
}

fn push_quoted_literal(text: &str, quote: char, attr_quote: Option<char>, out: &mut String) {
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '"' if attr_quote == Some('"') => out.push_str("\\u0022"),
            '\'' if attr_quote == Some('\'') => out.push_str("\\u0027"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
}

#[inline]
fn skip_ascii_ws(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    pos
}

fn scan_key<'a>(full_expr: &str, rest: &'a str) -> Result<(&'a str, usize)> {
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return Err(invalid_marker_error(
            full_expr,
            "localized message marker is missing a key",
            "write `{{@key}}` or `{{@namespace.key}}`",
        ));
    }
    if bytes[0] == b'"' || bytes[0] == b'\'' {
        return Err(invalid_marker_error(
            full_expr,
            "localized message key must be unquoted",
            "write `{{@key}}` without quotes around the key name",
        ));
    }
    let mut end = 0usize;
    while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
        end += 1;
    }
    let key = &rest[..end];
    if !is_valid_message_key(key) {
        return Err(invalid_marker_error(
            full_expr,
            format!("invalid localized message key `{key}`"),
            "keys must be unquoted dot-separated identifiers like `title` or `downloads.remove`",
        ));
    }
    Ok((key, end))
}

fn is_valid_message_key(key: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    for (idx, segment) in key.split('.').enumerate() {
        let bytes = segment.as_bytes();
        let Some(&first) = bytes.first() else {
            return false;
        };
        let valid_first = if idx == 0 {
            first.is_ascii_alphabetic() || first == b'_'
        } else {
            first.is_ascii_alphanumeric() || first == b'_'
        };
        if !valid_first {
            return false;
        }
        if !bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return false;
        }
    }
    true
}

fn is_valid_arg_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

fn scan_argument(full_expr: &str, rest: &str, start: usize) -> Result<(MessageArg, usize)> {
    let bytes = rest.as_bytes();
    if bytes[start] == b'"' || bytes[start] == b'\'' {
        let (text, next_pos) = scan_quoted_string(full_expr, rest, start)?;
        return Ok((
            MessageArg {
                name: String::new(),
                value: MessageValue::Text(text),
            },
            next_pos,
        ));
    }

    let mut pos = start;
    while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'=' {
        pos += 1;
    }

    if pos < bytes.len() && bytes[pos] == b'=' {
        let name = &rest[start..pos];
        if !is_valid_arg_name(name) {
            return Err(invalid_marker_error(
                full_expr,
                format!("invalid message argument name `{name}`"),
                "use an identifier like `count=n` or `query=term` with no spaces around `=`",
            ));
        }
        let val_start = pos + 1;
        if val_start >= bytes.len() || bytes[val_start].is_ascii_whitespace() {
            return Err(invalid_marker_error(
                full_expr,
                format!("missing value for message argument `{name}`"),
                format!("provide a path, quoted string, or number after `{name}=`"),
            ));
        }
        let (value, next_pos) = scan_value(full_expr, rest, val_start)?;
        Ok((
            MessageArg {
                name: name.to_string(),
                value,
            },
            next_pos,
        ))
    } else {
        let token = &rest[start..pos];
        let value = parse_unquoted_value(full_expr, token)?;
        Ok((
            MessageArg {
                name: String::new(),
                value,
            },
            pos,
        ))
    }
}

fn scan_value(full_expr: &str, rest: &str, start: usize) -> Result<(MessageValue, usize)> {
    let bytes = rest.as_bytes();
    if bytes[start] == b'"' || bytes[start] == b'\'' {
        let (text, next_pos) = scan_quoted_string(full_expr, rest, start)?;
        return Ok((MessageValue::Text(text), next_pos));
    }
    let mut end = start;
    while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
        end += 1;
    }
    let token = &rest[start..end];
    let value = parse_unquoted_value(full_expr, token)?;
    Ok((value, end))
}

fn scan_quoted_string(full_expr: &str, rest: &str, start: usize) -> Result<(String, usize)> {
    let bytes = rest.as_bytes();
    let quote = bytes[start];
    let mut out = String::new();
    let mut i = start + 1;
    let mut seg_start = i;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            out.push_str(&rest[seg_start..i]);
            i = decode_escape(full_expr, rest, i + 1, &mut out)?;
            seg_start = i;
        } else if b == quote {
            out.push_str(&rest[seg_start..i]);
            let after = i + 1;
            if after < bytes.len() && !bytes[after].is_ascii_whitespace() {
                return Err(invalid_marker_error(
                    full_expr,
                    "unexpected characters after quoted message argument",
                    "separate arguments with whitespace",
                ));
            }
            return Ok((out, after));
        } else {
            i += 1;
        }
    }

    Err(invalid_marker_error(
        full_expr,
        "unterminated quoted string in localized message",
        "close the string literal with a matching quote",
    ))
}

fn decode_escape(full_expr: &str, rest: &str, pos: usize, out: &mut String) -> Result<usize> {
    let bytes = rest.as_bytes();
    let Some(&esc) = bytes.get(pos) else {
        return Err(invalid_marker_error(
            full_expr,
            "unterminated escape sequence in localized message",
            "complete the escape sequence and close the string literal",
        ));
    };
    match esc {
        b'\\' => {
            out.push('\\');
            Ok(pos + 1)
        }
        b'"' => {
            out.push('"');
            Ok(pos + 1)
        }
        b'\'' => {
            out.push('\'');
            Ok(pos + 1)
        }
        b'n' => {
            out.push('\n');
            Ok(pos + 1)
        }
        b'r' => {
            out.push('\r');
            Ok(pos + 1)
        }
        b't' => {
            out.push('\t');
            Ok(pos + 1)
        }
        b'u' => {
            let Some(hex) = rest.get(pos + 1..pos + 5) else {
                return Err(invalid_marker_error(
                    full_expr,
                    "incomplete `\\u` escape in localized message",
                    "use four hexadecimal digits like `\\u00a0`",
                ));
            };
            let code = u32::from_str_radix(hex, 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| {
                    invalid_marker_error(
                        full_expr,
                        format!("invalid `\\u{hex}` escape in localized message"),
                        "use a valid four-digit Unicode scalar escape like `\\u00a0`",
                    )
                })?;
            out.push(code);
            Ok(pos + 5)
        }
        _ => {
            let bad = rest[pos..].chars().next().unwrap_or(esc as char);
            Err(invalid_marker_error(
                full_expr,
                format!("unsupported escape sequence `\\{bad}` in localized message"),
                "supported escapes are `\\\\`, `\\\"`, `\\'`, `\\n`, `\\r`, `\\t`, and `\\uXXXX`",
            ))
        }
    }
}

fn parse_unquoted_value(full_expr: &str, token: &str) -> Result<MessageValue> {
    let bytes = token.as_bytes();
    let Some(&first) = bytes.first() else {
        return Err(invalid_marker_error(
            full_expr,
            "empty argument value in localized message",
            "pass a state path, quoted string, or number",
        ));
    };
    if first.is_ascii_digit() || first == b'-' {
        if is_valid_number_literal(token) {
            return Ok(MessageValue::Number(token.to_string()));
        }
        return Err(invalid_marker_error(
            full_expr,
            format!("invalid numeric argument `{token}` in localized message"),
            "use a decimal number like `2` or `3.5`, or quote literal text like `\"2px\"`",
        ));
    }
    if is_valid_binding_path(token) {
        return Ok(MessageValue::Path(token.to_string()));
    }
    Err(invalid_marker_error(
        full_expr,
        format!("invalid argument `{token}` in localized message"),
        "pass a dotted state path (e.g. `item.name`), a quoted literal (e.g. `\"foo\"`), or a number (e.g. `2`)",
    ))
}

fn is_valid_number_literal(token: &str) -> bool {
    let rest = token.strip_prefix('-').unwrap_or(token);
    if rest.is_empty() {
        return false;
    }
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(frac) = frac_part {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    token.parse::<f64>().is_ok_and(f64::is_finite)
}

#[cold]
#[inline(never)]
fn invalid_marker_error(
    expr: &str,
    title: impl Into<String>,
    help: impl Into<String>,
) -> ParserError {
    Diagnostic::error(title)
        .code(codes::INVALID_MESSAGE_EXPRESSION)
        .snippet(format!("{{{{{expr}}}}}"))
        .help(help)
        .into()
}

/// Build a diagnostic for triple-brace `{{{@...}}}` raw message attempts.
#[cold]
#[inline(never)]
pub(crate) fn raw_message_error(expr: &str) -> ParserError {
    Diagnostic::error("raw HTML bindings are not allowed for localized messages")
        .code(codes::UNSUPPORTED_MESSAGE_CONTEXT)
        .snippet(format!("{{{{{{{expr}}}}}}}"))
        .help("use escaped double braces `{{@key}}` instead; localized messages are always plain text")
        .into()
}

/// Return a UTF-8 char-boundary-safe prefix of `text` up through the first
/// `}}` (if present), capped at `max_bytes`.
#[must_use]
pub(crate) fn bounded_snippet(text: &str, max_bytes: usize) -> &str {
    let end = text.find("}}").map_or(text.len(), |idx| idx + 2);
    &text[..text.floor_char_boundary(end.min(max_bytes))]
}

/// Build a diagnostic for a `{{@...}}` marker whose quoted string was never closed.
#[cold]
#[inline(never)]
pub(crate) fn unterminated_string_error(raw_tail: &str) -> ParserError {
    Diagnostic::error("unterminated quoted string in localized message")
        .code(codes::INVALID_MESSAGE_EXPRESSION)
        .snippet(bounded_snippet(raw_tail, 120))
        .help("close the string literal with a matching quote before `}}`")
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_end_respects_quotes_and_escapes() {
        assert_eq!(binding_end("{{name}}", 2), Some(6));
        assert_eq!(binding_end(r#"{{@title "a }} b"}}"#, 2), Some(17));
        assert_eq!(binding_end(r#"{{@title "a \" }} b"}}"#, 2), Some(20));
        assert_eq!(binding_end(r#"{{@title 'a }} b'}}"#, 2), Some(17));
        assert_eq!(binding_end(r#"{{@title 'a \' }} b'}}"#, 2), Some(20));
        assert_eq!(binding_end(r#"{{@title "unclosed}}"#, 2), None);
        assert_eq!(binding_end(r#"{{@a "x"}} {{@b "y"}}"#, 2), Some(8));
    }

    #[test]
    fn allowed_attribute_allowlist() {
        for ok in [
            "title",
            "TITLE",
            "aria-label",
            "ARIA-LABEL",
            "aria-description",
            "placeholder",
            "alt",
            "label",
        ] {
            assert!(allowed_attribute(ok), "expected `{ok}` to be allowed");
        }
        for bad in [
            "href",
            "src",
            "action",
            "onclick",
            "@click",
            "style",
            "class",
            "id",
            "value",
            "data-title",
            "aria-hidden",
            ":title",
            "?disabled",
        ] {
            assert!(!allowed_attribute(bad), "expected `{bad}` to be disallowed");
        }
    }

    #[test]
    fn parse_marker_valid_forms() {
        let simple = parse_marker("@key").expect("simple key");
        assert_eq!(simple.key, "key");
        assert!(simple.args.is_empty());
        assert_eq!(simple.slot, 0);
        assert!(simple.is_static());

        let dotted_path = parse_marker("@downloads.remove item.name").expect("dotted path");
        assert_eq!(dotted_path.key, "downloads.remove");
        assert_eq!(
            dotted_path.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Path("item.name".into()),
            }]
        );
        assert!(!dotted_path.is_static());

        let text = parse_marker(r#"@title "hello \"world\" = }}""#).expect("quoted literal");
        assert_eq!(
            text.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text(r#"hello "world" = }}"#.into()),
            }]
        );
        assert!(text.is_static());

        let single_quoted = parse_marker(r#"@title 'it\'s fine\n'"#).expect("single quoted");
        assert_eq!(
            single_quoted.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text("it's fine\n".into()),
            }]
        );

        let num = parse_marker("@files 2").expect("number");
        assert_eq!(
            num.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Number("2".into()),
            }]
        );

        let named = parse_marker("@results query=term count=n label='all = items' limit=10")
            .expect("named args");
        assert_eq!(
            named.args,
            vec![
                MessageArg {
                    name: "count".into(),
                    value: MessageValue::Path("n".into()),
                },
                MessageArg {
                    name: "label".into(),
                    value: MessageValue::Text("all = items".into()),
                },
                MessageArg {
                    name: "limit".into(),
                    value: MessageValue::Number("10".into()),
                },
                MessageArg {
                    name: "query".into(),
                    value: MessageValue::Path("term".into()),
                },
            ]
        );
        let paths: Vec<&str> = named.paths().collect();
        assert_eq!(paths, vec!["n", "term"]);
    }

    #[test]
    fn parse_marker_rejects_malformed_inputs() {
        let bad_cases = [
            "",
            "key",
            "@",
            r#"@"quoted""#,
            "@.leading",
            "@trailing.",
            "@double..dot",
            "@123bad",
            "@key a b",
            "@key a b=c",
            "@key b=c a",
            "@key a=x a=y",
            "@key a=",
            "@key =x",
            "@key a=b=c",
            r#"@key "unclosed"#,
            r#"@key "a"b"#,
            r#"@key "\q""#,
            "@key a+b",
            "@key fn()",
            "@key 1.2.3",
            "@key 2px",
            "@key -",
            "@key 1.",
        ];
        for case in bad_cases {
            let err = parse_marker(case).expect_err(&format!("expected `{case}` to fail"));
            match err {
                ParserError::Template(diag) => {
                    assert_eq!(
                        diag.error_code(),
                        Some(codes::INVALID_MESSAGE_EXPRESSION),
                        "wrong code for `{case}`"
                    );
                    assert!(diag.help_text().is_some(), "missing help for `{case}`");
                }
                other => panic!("expected Template diagnostic for `{case}`, got {other:?}"),
            }
        }
    }

    #[test]
    fn parse_marker_enforces_max_args() {
        let mut expr = String::from("@many");
        for i in 0..=MAX_MESSAGE_ARGS {
            expr.push_str(&format!(" a{i}=x"));
        }
        let err = parse_marker(&expr).expect_err("17 args should fail");
        match err {
            ParserError::Template(diag) => {
                assert_eq!(diag.error_code(), Some(codes::INVALID_MESSAGE_EXPRESSION));
            }
            other => panic!("expected Template diagnostic, got {other:?}"),
        }
    }

    #[test]
    fn unterminated_string_error_handles_multibyte_utf8_at_120_byte_cap() {
        let raw = format!("{{{{@ab \"{}\"}}}}", "é".repeat(60));
        // Remove the closing quote so it is truly unterminated and byte 120
        // lands inside a 2-byte UTF-8 character (`é`).
        let unterminated = format!("{{{{@ab \"{}{}", "é".repeat(60), "}}");
        assert!(!unterminated.is_char_boundary(120));
        let err = unterminated_string_error(&unterminated);
        match err {
            ParserError::Template(diag) => {
                assert_eq!(diag.error_code(), Some(codes::INVALID_MESSAGE_EXPRESSION));
                let snippet = diag.snippet_text().expect("snippet");
                assert!(snippet.len() <= 120);
                assert!(snippet.starts_with("{{@ab \""));
            }
            other => panic!("expected Template diagnostic, got {other:?}"),
        }
        // Bounded snippet also handles terminating multi-byte strings safely.
        assert!(bounded_snippet(&raw, 120).len() <= 120);
    }

    #[test]
    fn format_marker_for_quote_escapes_html_and_enclosing_quotes_round_trip() {
        let original = MessageUse {
            key: "hint".into(),
            args: vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text(r#"He said "OK" & it's <good> a }} b"#.into()),
            }],
            slot: 0,
        };
        for attr_quote in [None, Some('"'), Some('\'')] {
            let mut formatted = String::new();
            format_marker_for_quote(&original, attr_quote, &mut formatted);
            assert!(!formatted.contains('<'));
            assert!(!formatted.contains('>'));
            assert!(!formatted.contains('&'));
            if let Some(q) = attr_quote {
                assert!(
                    !formatted.contains(q),
                    "formatted marker must not contain enclosing quote `{q}`: {formatted}"
                );
            }
            let end = binding_end(&formatted, 2).expect("quote-aware binding_end");
            assert_eq!(end + 2, formatted.len());
            let reparsed = parse_marker(&formatted[2..end]).expect("round-trip parse");
            assert_eq!(reparsed, original);
        }
    }
}
