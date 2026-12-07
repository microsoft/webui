// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Stage A declaration-value optimizations: color shortening, static
//! `color-mix(in srgb, ...)` folding, time unit shortening, `linear-gradient`
//! compaction, box/pair shorthand collapsing, `font-weight`/`flex`/`transition`
//! reductions, safe `url("...")` unquoting, and quote normalization.

use super::classify::{is_math_fn, is_preserve_units_fn, is_var_fn, scan_number_parts};
use super::colors::{shorten_hex_literal, shorten_named_color, try_shorten_color_fn};
use super::props::{accepts_color_value, contains_ascii_ci, is_box_shorthand, is_pair_shorthand};
use super::selectors::split_top_level;
use crate::scan::{
    block_comment_end, css_escape_end, ident_end, is_ident_start_byte, next_char_boundary,
    quoted_end, unquoted_url_end,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ValueParenKind {
    Normal,
    ColorFn,
    GradientFn { repeating: bool },
    ColorContextFn,
    MathOrVar,
    UrlFn,
}

struct ValueParenFrame {
    kind: ValueParenKind,
    fn_start: usize,
    fn_name_end: usize,
    content_start: usize,
}

use std::borrow::Cow;

/// Optimize a standard (non-custom) CSS declaration value (already Pass-1
/// minified, without `!important`).
///
/// `in_property_rule` suppresses time/unit rewrites inside `@property`.
pub(super) fn optimize_declaration_value<'a>(
    prop: &str,
    value: &'a str,
    in_property_rule: bool,
    shorten_colors: bool,
) -> Cow<'a, str> {
    if value.is_empty() {
        return Cow::Borrowed("");
    }
    let prop_accepts_color = accepts_color_value(prop);
    let pass: Cow<'a, str> = if needs_token_rewrite(value, prop_accepts_color && shorten_colors) {
        Cow::Owned(rewrite_value_tokens(
            value,
            prop_accepts_color,
            in_property_rule,
            shorten_colors,
        ))
    } else {
        Cow::Borrowed(value)
    };
    if !has_whole_property_opt(prop) {
        return pass;
    }
    if contains_ascii_ci(&pass, "var(") || contains_ascii_ci(&pass, "env(") || pass.contains("/*") {
        return pass;
    }
    match pass {
        Cow::Borrowed(s) => {
            let opt = optimize_whole_property_value(prop, s.to_string(), shorten_colors);
            if opt == s {
                Cow::Borrowed(s)
            } else {
                Cow::Owned(opt)
            }
        }
        Cow::Owned(s) => Cow::Owned(optimize_whole_property_value(prop, s, shorten_colors)),
    }
}

fn has_whole_property_opt(prop: &str) -> bool {
    matches!(
        prop,
        "background" | "font-weight" | "flex" | "transition" | "border-radius"
    ) || is_box_shorthand(prop)
        || is_pair_shorthand(prop)
}

fn needs_token_rewrite(value: &str, check_named_colors: bool) -> bool {
    let bytes = value.as_bytes();
    let mut paren_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'#' | b'\'' => return true,
            b'(' => {
                paren_depth += 1;
                if i >= 3 && has_rewritable_fn_prefix(&bytes[..i]) {
                    return true;
                }
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
            }
            b'm' | b'M'
                if i > 0
                    && bytes[i - 1].is_ascii_digit()
                    && bytes.get(i + 1).is_some_and(|n| matches!(n, b's' | b'S')) =>
            {
                return true;
            }
            b if check_named_colors && paren_depth == 0 && b.is_ascii_alphabetic() => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                    i += 1;
                }
                if bytes.get(i) != Some(&b'(') && shorten_named_color(&value[start..i]).is_some() {
                    return true;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn has_rewritable_fn_prefix(prefix: &[u8]) -> bool {
    ends_with_ci(prefix, b"rgb")
        || ends_with_ci(prefix, b"rgba")
        || ends_with_ci(prefix, b"hsl")
        || ends_with_ci(prefix, b"hsla")
        || ends_with_ci(prefix, b"color-mix")
        || ends_with_ci(prefix, b"gradient")
        || ends_with_ci(prefix, b"url")
        || ends_with_ci(prefix, b"light-dark")
        || ends_with_ci(prefix, b"drop-shadow")
}

fn ends_with_ci(haystack: &[u8], suffix: &[u8]) -> bool {
    haystack.len() >= suffix.len()
        && haystack[haystack.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn rewrite_value_tokens(
    value: &str,
    prop_accepts_color: bool,
    in_property_rule: bool,
    shorten_colors: bool,
) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut frames: Vec<ValueParenFrame> = Vec::with_capacity(6);
    let mut i = 0usize;

    let color_mode = if !shorten_colors {
        NamedColorMode::Off
    } else if prop_accepts_color {
        NamedColorMode::PropAndFn
    } else {
        NamedColorMode::FnOnly
    };

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let end = quoted_end(value, i);
                emit_normalized_quote(&value[i..end], &mut out);
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = block_comment_end(value, i);
                out.push_str(&value[i..end]);
                i = end;
            }
            b'\\' => {
                let end = css_escape_end(bytes, i, bytes.len());
                out.push_str(&value[i..end]);
                i = end;
            }
            b'(' => {
                let start = out.len();
                out.push('(');
                let kind = if frames.iter().any(|f| f.kind == ValueParenKind::MathOrVar) {
                    ValueParenKind::MathOrVar
                } else {
                    ValueParenKind::Normal
                };
                frames.push(ValueParenFrame {
                    kind,
                    fn_start: start,
                    fn_name_end: start,
                    content_start: out.len(),
                });
                i += 1;
            }
            b')' => {
                close_value_frame(&mut frames, &mut out, shorten_colors);
                i += 1;
            }
            b'#' => {
                let end = ident_end(bytes, i + 1, bytes.len());
                let hex = &value[i + 1..end];
                if shorten_colors {
                    if let Some(short) = shorten_hex_literal(hex) {
                        out.push_str(&short);
                        i = end;
                        continue;
                    }
                }
                out.push_str(&value[i..end]);
                i = end;
            }
            b'0'..=b'9' => {
                i = emit_value_number(value, i, in_property_rule, &frames, &mut out);
            }
            b'.' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                i = emit_value_number(value, i, in_property_rule, &frames, &mut out);
            }
            b'+' | b'-'
                if bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
                    || (bytes.get(i + 1) == Some(&b'.')
                        && bytes.get(i + 2).is_some_and(u8::is_ascii_digit)) =>
            {
                i = emit_value_number(value, i, in_property_rule, &frames, &mut out);
            }
            b'-' if bytes.get(i + 1).is_some_and(|b| is_ident_start_byte(*b)) => {
                i = emit_value_ident_or_fn(value, i, color_mode, &mut frames, &mut out);
            }
            b if is_ident_start_byte(b) && b != b'-' => {
                i = emit_value_ident_or_fn(value, i, color_mode, &mut frames, &mut out);
            }
            _ => {
                let next = next_char_boundary(value, i);
                out.push_str(&value[i..next]);
                i = next;
            }
        }
    }

    out
}

fn emit_normalized_quote(quoted: &str, out: &mut String) {
    let bytes = quoted.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'' {
        let inner = &quoted[1..quoted.len() - 1];
        if !inner.contains('"') && !inner.contains('\\') {
            out.push('"');
            out.push_str(inner);
            out.push('"');
            return;
        }
    }
    out.push_str(quoted);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NamedColorMode {
    Off,
    FnOnly,
    PropAndFn,
}

fn emit_value_ident_or_fn(
    value: &str,
    start: usize,
    color_mode: NamedColorMode,
    frames: &mut Vec<ValueParenFrame>,
    out: &mut String,
) -> usize {
    let bytes = value.as_bytes();
    if let Some(url_end) = unquoted_url_end(bytes, start) {
        out.push_str(&value[start..url_end]);
        return url_end;
    }
    let end = ident_end(bytes, start, bytes.len());
    let ident = &value[start..end];

    if bytes.get(end) == Some(&b'(') {
        let fn_start = out.len();
        out.push_str(ident);
        let fn_name_end = out.len();
        out.push('(');
        let content_start = out.len();
        let kind = classify_value_fn(ident);
        frames.push(ValueParenFrame {
            kind,
            fn_start,
            fn_name_end,
            content_start,
        });
        return end + 1;
    }

    let in_color_context = match color_mode {
        NamedColorMode::Off => false,
        NamedColorMode::FnOnly => in_color_fn_context(frames),
        NamedColorMode::PropAndFn => true,
    };
    let inside_var_or_math = frames.iter().any(|f| f.kind == ValueParenKind::MathOrVar);
    if in_color_context && !inside_var_or_math {
        if let Some(short) = shorten_named_color(ident) {
            out.push_str(short);
            return end;
        }
    }

    out.push_str(ident);
    end
}

fn classify_value_fn(ident: &str) -> ValueParenKind {
    if ident.eq_ignore_ascii_case("url") {
        return ValueParenKind::UrlFn;
    }
    if is_var_fn(ident) || is_math_fn(ident) || is_preserve_units_fn(ident) {
        return ValueParenKind::MathOrVar;
    }
    if ident.eq_ignore_ascii_case("rgb")
        || ident.eq_ignore_ascii_case("rgba")
        || ident.eq_ignore_ascii_case("hsl")
        || ident.eq_ignore_ascii_case("hsla")
        || ident.eq_ignore_ascii_case("color-mix")
    {
        return ValueParenKind::ColorFn;
    }
    if ident.eq_ignore_ascii_case("linear-gradient") {
        return ValueParenKind::GradientFn { repeating: false };
    }
    if ident.eq_ignore_ascii_case("repeating-linear-gradient") {
        return ValueParenKind::GradientFn { repeating: true };
    }
    if ident.eq_ignore_ascii_case("radial-gradient")
        || ident.eq_ignore_ascii_case("repeating-radial-gradient")
        || ident.eq_ignore_ascii_case("conic-gradient")
        || ident.eq_ignore_ascii_case("repeating-conic-gradient")
        || ident.eq_ignore_ascii_case("light-dark")
        || ident.eq_ignore_ascii_case("drop-shadow")
    {
        return ValueParenKind::ColorContextFn;
    }
    ValueParenKind::Normal
}

fn in_color_fn_context(frames: &[ValueParenFrame]) -> bool {
    frames.iter().rev().any(|f| {
        matches!(
            f.kind,
            ValueParenKind::ColorFn
                | ValueParenKind::GradientFn { .. }
                | ValueParenKind::ColorContextFn
        )
    })
}

fn close_value_frame(frames: &mut Vec<ValueParenFrame>, out: &mut String, shorten_colors: bool) {
    let Some(frame) = frames.pop() else {
        out.push(')');
        return;
    };
    match frame.kind {
        ValueParenKind::UrlFn => {
            if let Some(unquoted) = try_unquote_url_arg(&out[frame.content_start..]) {
                let copy = unquoted.to_string();
                out.truncate(frame.content_start);
                out.push_str(&copy);
            }
            out.push(')');
        }
        ValueParenKind::ColorFn if shorten_colors => {
            let fn_name = &out[frame.fn_start..frame.fn_name_end];
            let inner = &out[frame.content_start..];
            if let Some(short) = try_shorten_color_fn(fn_name, inner) {
                out.truncate(frame.fn_start);
                out.push_str(&short);
                return;
            }
            out.push(')');
        }
        ValueParenKind::GradientFn { repeating } => {
            let optimized = optimize_linear_gradient(&out[frame.content_start..], repeating);
            out.truncate(frame.content_start);
            out.push_str(&optimized);
            out.push(')');
        }
        _ => out.push(')'),
    }
}

/// Safely unquote a sole quoted string argument inside `url("...")` when the
/// URL body needs no quotes in CSS Syntax Level 3.
fn try_unquote_url_arg(arg: &str) -> Option<&str> {
    let bytes = arg.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let quote = bytes[0];
    if !matches!(quote, b'"' | b'\'') || bytes[bytes.len() - 1] != quote {
        return None;
    }
    // Ensure there is only a single string token (no URL modifiers like `layer`).
    if quoted_end(arg, 0) != bytes.len() {
        return None;
    }
    let inner = &arg[1..arg.len() - 1];
    let safe = inner
        .bytes()
        .all(|b| b > 0x20 && b != 0x7f && !matches!(b, b'"' | b'\'' | b'(' | b')' | b'\\'));
    safe.then_some(inner)
}

fn emit_value_number(
    value: &str,
    start: usize,
    in_property_rule: bool,
    frames: &[ValueParenFrame],
    out: &mut String,
) -> usize {
    let parts = scan_number_parts(value.as_bytes(), start);
    let token = &value[start..parts.end];
    let in_protected =
        in_property_rule || frames.iter().any(|f| f.kind == ValueParenKind::MathOrVar);

    if !in_protected && !parts.has_exp && parts.unit_start < parts.end {
        let unit = &value[parts.unit_start..parts.end];
        if unit.eq_ignore_ascii_case("ms") {
            if let Some(short_s) = shorten_ms_to_seconds(&value[start..parts.unit_start], token) {
                out.push_str(&short_s);
                return parts.end;
            }
        }
    }

    out.push_str(token);
    parts.end
}

/// Convert `Nms` to `s` when strictly shorter (`100ms`->`.1s`, `150ms`->`.15s`,
/// `1000ms`->`1s`, `0ms`->`0s`). Uses exact decimal digit shifting (no float drift!).
fn shorten_ms_to_seconds(num_str: &str, full_token: &str) -> Option<String> {
    let (sign, rest) = if let Some(r) = num_str.strip_prefix('-') {
        ("-", r)
    } else if let Some(r) = num_str.strip_prefix('+') {
        ("", r)
    } else {
        ("", num_str)
    };
    let (int_part, frac_part) = rest.split_once('.').unwrap_or((rest, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if int_part.bytes().all(|b| b == b'0') && frac_part.bytes().all(|b| b == b'0') {
        let candidate = format!("{sign}0s");
        return (candidate.len() < full_token.len()).then_some(candidate);
    }

    // Shift decimal point left by 3 digits: exact base-10 arithmetic.
    let mut digits = String::with_capacity(int_part.len() + frac_part.len() + 3);
    let int_trimmed = int_part.trim_start_matches('0');
    digits.push_str(int_trimmed);
    let int_len = digits.len();
    digits.push_str(frac_part);

    let mut out = String::with_capacity(digits.len() + 4);
    out.push_str(sign);
    if int_len > 3 {
        let split = int_len - 3;
        out.push_str(&digits[..split]);
        let frac = digits[split..].trim_end_matches('0');
        if !frac.is_empty() {
            out.push('.');
            out.push_str(frac);
        }
    } else {
        let leading_zeros = 3 - int_len;
        let mut frac = String::with_capacity(leading_zeros + digits.len());
        for _ in 0..leading_zeros {
            frac.push('0');
        }
        frac.push_str(&digits);
        let trimmed = frac.trim_end_matches('0');
        if trimmed.is_empty() {
            out.push('0');
        } else {
            out.push('.');
            out.push_str(trimmed);
        }
    }
    out.push('s');
    (out.len() < full_token.len()).then_some(out)
}

/// Compact `linear-gradient(...)` / `repeating-linear-gradient(...)` arguments.
fn optimize_linear_gradient(inner: &str, repeating: bool) -> String {
    let mut parts: Vec<String> = split_top_level(inner, b',')
        .into_iter()
        .map(|p| p.trim().to_string())
        .collect();
    if parts.len() < 2 {
        return inner.to_string();
    }

    // Simplify direction first argument if present.
    let first = parts[0].as_str();
    let has_direction =
        if first.eq_ignore_ascii_case("to bottom") || first.eq_ignore_ascii_case("180deg") {
            parts.remove(0);
            false
        } else if first.eq_ignore_ascii_case("to top") || first.eq_ignore_ascii_case("360deg") {
            parts[0] = "0deg".to_string();
            true
        } else if first.eq_ignore_ascii_case("to right") {
            parts[0] = "90deg".to_string();
            true
        } else if first.eq_ignore_ascii_case("to left") {
            parts[0] = "270deg".to_string();
            true
        } else {
            first.len() >= 3
                && (first[..3].eq_ignore_ascii_case("to ")
                    || first.ends_with("deg")
                    || first.ends_with("rad")
                    || first.ends_with("grad")
                    || first.ends_with("turn")
                    || first.starts_with("in "))
        };

    if !repeating {
        let first_stop_idx = usize::from(has_direction);
        if parts.len() > first_stop_idx + 1 {
            strip_gradient_edge_stop(&mut parts[first_stop_idx], "0%");
            if let Some(last) = parts.last_mut() {
                strip_gradient_edge_stop(last, "100%");
            }
        }
    }

    parts.join(",")
}

/// Remove a redundant single trailing stop position (`0%` on first stop or
/// `100%` on last stop) when the stop is a concrete `[color, pos]` pair.
fn strip_gradient_edge_stop(stop: &mut String, expected_pos: &str) {
    if contains_ascii_ci(stop, "var(") || contains_ascii_ci(stop, "calc(") {
        return;
    }
    let tokens: Vec<&str> = split_top_level(stop, b' ')
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() == 2 && tokens[1] == expected_pos {
        let color = tokens[0].to_string();
        *stop = color;
    }
}

fn optimize_whole_property_value(prop: &str, value: String, shorten_colors: bool) -> String {
    if prop == "background"
        && shorten_colors
        && (value.eq_ignore_ascii_case("transparent")
            || value.eq_ignore_ascii_case("none")
            || value == "#0000")
    {
        return "0 0".to_string();
    }
    if prop == "font-weight" {
        if value.eq_ignore_ascii_case("normal") {
            return "400".to_string();
        }
        if value.eq_ignore_ascii_case("bold") {
            return "700".to_string();
        }
    }
    if prop == "flex" {
        return optimize_flex_value(value);
    }
    if prop == "transition" {
        return optimize_transition_value(&value);
    }
    if prop == "border-radius" {
        return collapse_border_radius(&value);
    }
    if is_box_shorthand(prop) {
        return collapse_box_tokens(&value);
    }
    if is_pair_shorthand(prop) {
        return collapse_pair_tokens(&value);
    }
    value
}

fn optimize_flex_value(value: String) -> String {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    match tokens.as_slice() {
        ["1", "1", "auto"] => "auto".to_string(),
        ["0", "0", "auto"] => "none".to_string(),
        ["0", "1", "auto"] => "initial".to_string(),
        ["1", "1", "0%"] | ["1", "1", "0px"] | ["1", "1", "0"] => "1".to_string(),
        _ => value,
    }
}

fn optimize_transition_value(value: &str) -> String {
    let items = split_top_level(value, b',');
    let mut out = String::with_capacity(value.len());
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let tokens: Vec<&str> = split_top_level(item.trim(), b' ')
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.len() <= 1 {
            out.push_str(item.trim());
            continue;
        }
        let mut kept: Vec<&str> = Vec::with_capacity(tokens.len());
        let mut time_count = 0usize;
        for &tok in &tokens {
            if is_time_token(tok) {
                time_count += 1;
            }
            if tok.eq_ignore_ascii_case("ease") {
                continue;
            }
            kept.push(tok);
        }
        // Drop redundant `all` when a duration is present (e.g. `all .2s` -> `.2s`).
        if time_count >= 1 && kept.len() > 1 {
            kept.retain(|tok| !tok.eq_ignore_ascii_case("all"));
        }
        // Drop trailing `0s` delay when preceded by an explicit duration.
        if time_count == 2 && kept.len() > 1 && kept.last().is_some_and(|t| *t == "0s") {
            kept.pop();
        }
        if kept.is_empty() {
            out.push_str(item.trim());
        } else {
            out.push_str(&kept.join(" "));
        }
    }
    out
}

fn is_time_token(token: &str) -> bool {
    let Some(first) = token.as_bytes().first() else {
        return false;
    };
    if !(first.is_ascii_digit() || matches!(first, b'.' | b'+' | b'-')) {
        return false;
    }
    let parts = scan_number_parts(token.as_bytes(), 0);
    if parts.end != token.len() || parts.unit_start >= parts.end {
        return false;
    }
    let unit = &token[parts.unit_start..parts.end];
    unit.eq_ignore_ascii_case("s") || unit.eq_ignore_ascii_case("ms")
}

/// Collapse 4 -> 3 -> 2 -> 1 box shorthand values (`a b a b` -> `a b`, `0 0 0 0` -> `0`).
pub(super) fn collapse_box_tokens(value: &str) -> String {
    let tokens: Vec<&str> = split_top_level(value, b' ')
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect();
    if !(2..=4).contains(&tokens.len()) {
        return value.to_string();
    }
    let mut v = tokens;
    if v.len() == 4 && v[3] == v[1] {
        v.pop();
    }
    if v.len() == 3 && v[2] == v[0] {
        v.pop();
    }
    if v.len() == 2 && v[1] == v[0] {
        v.pop();
    }
    v.join(" ")
}

fn collapse_pair_tokens(value: &str) -> String {
    let tokens: Vec<&str> = split_top_level(value, b' ')
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() == 2 && tokens[0] == tokens[1] {
        return tokens[0].to_string();
    }
    value.to_string()
}

fn collapse_border_radius(value: &str) -> String {
    let halves = split_top_level(value, b'/');
    if halves.len() == 1 {
        return collapse_box_tokens(value);
    }
    if halves.len() == 2 {
        let h = collapse_box_tokens(halves[0].trim());
        let v = collapse_box_tokens(halves[1].trim());
        if h == v {
            return h;
        }
        return format!("{h}/{v}");
    }
    value.to_string()
}
