// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Spec-exact CSS color parsing, shortening, and static `color-mix(in srgb, ...)`
//! constant folding.

use super::props::contains_ascii_ci;
use super::selectors::split_top_level;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rgba {
    pub(super) r: u8,
    pub(super) g: u8,
    pub(super) b: u8,
    pub(super) a: u8,
}

impl Rgba {
    const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

/// Format an `Rgba` color into its shortest spec-equivalent CSS representation
/// (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, or a strictly shorter standard
/// named color such as `red`, `tan`, `gold`, `navy`, `teal`, `gray`).
pub(super) fn format_shortest_color(c: Rgba) -> String {
    let hex = format_shortest_hex(c);
    if c.a == 255 {
        if let Some(name) = shorter_named_color(c.r, c.g, c.b) {
            if name.len() < hex.len() {
                return name.to_string();
            }
        }
    }
    hex
}

pub(super) fn format_shortest_hex(c: Rgba) -> String {
    let r_dup = (c.r >> 4) == (c.r & 0x0f);
    let g_dup = (c.g >> 4) == (c.g & 0x0f);
    let b_dup = (c.b >> 4) == (c.b & 0x0f);
    let a_dup = (c.a >> 4) == (c.a & 0x0f);

    let mut out = String::with_capacity(9);
    out.push('#');
    if c.a == 255 {
        if r_dup && g_dup && b_dup {
            push_hex_nibble(&mut out, c.r & 0x0f);
            push_hex_nibble(&mut out, c.g & 0x0f);
            push_hex_nibble(&mut out, c.b & 0x0f);
        } else {
            push_hex_byte(&mut out, c.r);
            push_hex_byte(&mut out, c.g);
            push_hex_byte(&mut out, c.b);
        }
    } else if r_dup && g_dup && b_dup && a_dup {
        push_hex_nibble(&mut out, c.r & 0x0f);
        push_hex_nibble(&mut out, c.g & 0x0f);
        push_hex_nibble(&mut out, c.b & 0x0f);
        push_hex_nibble(&mut out, c.a & 0x0f);
    } else {
        push_hex_byte(&mut out, c.r);
        push_hex_byte(&mut out, c.g);
        push_hex_byte(&mut out, c.b);
        push_hex_byte(&mut out, c.a);
    }
    out
}

fn push_hex_nibble(out: &mut String, nibble: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(nibble & 0x0f)]));
}

fn push_hex_byte(out: &mut String, byte: u8) {
    push_hex_nibble(out, byte >> 4);
    push_hex_nibble(out, byte & 0x0f);
}

/// Strictly shorter CSS named colors (length < 7, or length 3 for `#f00` -> `red`).
fn shorter_named_color(r: u8, g: u8, b: u8) -> Option<&'static str> {
    match (r, g, b) {
        (0xff, 0x00, 0x00) => Some("red"),
        (0xd2, 0xb4, 0x8c) => Some("tan"),
        (0xff, 0xd7, 0x00) => Some("gold"),
        (0x80, 0x80, 0x80) => Some("gray"),
        (0x00, 0x00, 0x80) => Some("navy"),
        (0xcd, 0x85, 0x3f) => Some("peru"),
        (0xff, 0xc0, 0xcb) => Some("pink"),
        (0xdd, 0xa0, 0xdd) => Some("plum"),
        (0xff, 0xfa, 0xfa) => Some("snow"),
        (0x00, 0x80, 0x80) => Some("teal"),
        (0xf0, 0xff, 0xff) => Some("azure"),
        (0xf5, 0xf5, 0xdc) => Some("beige"),
        (0xa5, 0x2a, 0x2a) => Some("brown"),
        (0xff, 0x7f, 0x50) => Some("coral"),
        (0x00, 0x80, 0x00) => Some("green"),
        (0xff, 0xff, 0xf0) => Some("ivory"),
        (0xf0, 0xe6, 0x8c) => Some("khaki"),
        (0xfa, 0xf0, 0xe6) => Some("linen"),
        (0x80, 0x80, 0x00) => Some("olive"),
        (0xf5, 0xde, 0xb3) => Some("wheat"),
        (0xff, 0xe4, 0xc4) => Some("bisque"),
        (0x4b, 0x00, 0x82) => Some("indigo"),
        (0x80, 0x00, 0x00) => Some("maroon"),
        (0xff, 0xa5, 0x00) => Some("orange"),
        (0xda, 0x70, 0xd6) => Some("orchid"),
        (0x80, 0x00, 0x80) => Some("purple"),
        (0xfa, 0x80, 0x72) => Some("salmon"),
        (0xa0, 0x52, 0x2d) => Some("sienna"),
        (0xc0, 0xc0, 0xc0) => Some("silver"),
        (0xff, 0x63, 0x47) => Some("tomato"),
        (0xee, 0x82, 0xee) => Some("violet"),
        _ => None,
    }
}

/// Shorten a named CSS color when a strictly shorter hex form exists
/// (`white` -> `#fff`, `black` -> `#000`, `transparent` -> `#0000`, etc.).
pub(super) fn shorten_named_color(ident: &str) -> Option<&'static str> {
    if ident.eq_ignore_ascii_case("white") {
        return Some("#fff");
    }
    if ident.eq_ignore_ascii_case("black") {
        return Some("#000");
    }
    if ident.eq_ignore_ascii_case("transparent") {
        return Some("#0000");
    }
    if ident.eq_ignore_ascii_case("yellow") {
        return Some("#ff0");
    }
    if ident.eq_ignore_ascii_case("fuchsia") || ident.eq_ignore_ascii_case("magenta") {
        return Some("#f0f");
    }
    if ident.eq_ignore_ascii_case("rebeccapurple") {
        return Some("#639");
    }
    if ident.len() < 8 {
        return None;
    }
    LONG_NAMED_COLORS
        .iter()
        .find(|(name, _)| ident.eq_ignore_ascii_case(name))
        .map(|(_, hex)| *hex)
}

/// Parse a static sRGB CSS color (hex, `rgb`/`rgba`, `hsl`/`hsla`, or named color).
pub(super) fn parse_static_color(input: &str) -> Option<Rgba> {
    let s = input.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    if let Some(inner) = strip_fn(s, "rgb").or_else(|| strip_fn(s, "rgba")) {
        return parse_rgb_fn(inner);
    }
    if let Some(inner) = strip_fn(s, "hsl").or_else(|| strip_fn(s, "hsla")) {
        return parse_hsl_fn(inner);
    }
    parse_named_color(s)
}

/// Try to shorten an `rgb(...)` / `rgba(...)` / `hsl(...)` / `hsla(...)` or
/// static `color-mix(in srgb, ...)` functional color expression.
pub(super) fn try_shorten_color_fn(fn_name: &str, inner: &str) -> Option<String> {
    if fn_name.eq_ignore_ascii_case("rgb") || fn_name.eq_ignore_ascii_case("rgba") {
        return parse_rgb_fn(inner).map(format_shortest_color);
    }
    if fn_name.eq_ignore_ascii_case("hsl") || fn_name.eq_ignore_ascii_case("hsla") {
        return parse_hsl_fn(inner).map(format_shortest_color);
    }
    if fn_name.eq_ignore_ascii_case("color-mix") {
        return fold_static_color_mix_srgb(inner).map(format_shortest_color);
    }
    None
}

/// Try to shorten a hex literal token (e.g. `#ff0000` -> `red`, `#aabbcc` -> `#abc`).
pub(super) fn shorten_hex_literal(hex_digits: &str) -> Option<String> {
    parse_hex(hex_digits).map(format_shortest_color)
}

fn strip_fn<'a>(input: &'a str, name: &str) -> Option<&'a str> {
    if input.len() <= name.len() + 2 {
        return None;
    }
    let bytes = input.as_bytes();
    if bytes[name.len()] != b'(' || bytes[bytes.len() - 1] != b')' {
        return None;
    }
    if !input[..name.len()].eq_ignore_ascii_case(name) {
        return None;
    }
    Some(&input[name.len() + 1..input.len() - 1])
}

fn parse_hex(hex: &str) -> Option<Rgba> {
    let b = hex.as_bytes();
    match b.len() {
        3 => Some(Rgba::rgb(hex_dup(b[0])?, hex_dup(b[1])?, hex_dup(b[2])?)),
        4 => Some(Rgba::new(
            hex_dup(b[0])?,
            hex_dup(b[1])?,
            hex_dup(b[2])?,
            hex_dup(b[3])?,
        )),
        6 => Some(Rgba::rgb(
            hex_pair(b[0], b[1])?,
            hex_pair(b[2], b[3])?,
            hex_pair(b[4], b[5])?,
        )),
        8 => Some(Rgba::new(
            hex_pair(b[0], b[1])?,
            hex_pair(b[2], b[3])?,
            hex_pair(b[4], b[5])?,
            hex_pair(b[6], b[7])?,
        )),
        _ => None,
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_dup(b: u8) -> Option<u8> {
    let n = hex_nibble(b)?;
    Some((n << 4) | n)
}

fn hex_pair(hi: u8, lo: u8) -> Option<u8> {
    Some((hex_nibble(hi)? << 4) | hex_nibble(lo)?)
}

fn has_dynamic_color_syntax(inner: &str) -> bool {
    inner.contains('(') || contains_ascii_ci(inner, "from") || contains_ascii_ci(inner, "none")
}

/// Split functional color arguments for either legacy comma syntax or CSS Color 4
/// space + optional `/ alpha` syntax. Returns `([c1, c2, c3], Option<alpha>)`.
fn split_color_components(inner: &str) -> Option<([&str; 3], Option<&str>)> {
    if has_dynamic_color_syntax(inner) {
        return None;
    }
    let trimmed = inner.trim();
    if trimmed.contains(',') {
        if trimmed.contains('/') {
            return None;
        }
        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        match parts.as_slice() {
            [a, b, c] => Some(([*a, *b, *c], None)),
            [a, b, c, alpha] => Some(([*a, *b, *c], Some(*alpha))),
            _ => None,
        }
    } else if let Some((lhs, rhs)) = trimmed.split_once('/') {
        if rhs.contains('/') {
            return None;
        }
        let parts: Vec<&str> = lhs.split_whitespace().collect();
        let alpha = rhs.trim();
        if alpha.is_empty() || alpha.contains(char::is_whitespace) {
            return None;
        }
        match parts.as_slice() {
            [a, b, c] => Some(([*a, *b, *c], Some(alpha))),
            _ => None,
        }
    } else {
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        match parts.as_slice() {
            [a, b, c] => Some(([*a, *b, *c], None)),
            _ => None,
        }
    }
}

fn parse_rgb_fn(inner: &str) -> Option<Rgba> {
    let ([rs, gs, bs], alpha_s) = split_color_components(inner)?;
    // Legacy comma syntax forbids mixing numbers and percentages in RGB.
    let is_comma = inner.contains(',');
    let r_pct = rs.ends_with('%');
    let g_pct = gs.ends_with('%');
    let b_pct = bs.ends_with('%');
    if is_comma && (r_pct != g_pct || g_pct != b_pct) {
        return None;
    }
    let r = parse_rgb_channel(rs)?;
    let g = parse_rgb_channel(gs)?;
    let b = parse_rgb_channel(bs)?;
    let a = match alpha_s {
        Some(s) => parse_alpha_channel(s)?,
        None => 255,
    };
    Some(Rgba::new(r, g, b, a))
}

fn parse_rgb_channel(token: &str) -> Option<u8> {
    if let Some(num) = token.strip_suffix('%') {
        let pct = parse_finite_f64(num)?;
        Some(round_clamp_u8((pct * 255.0) / 100.0))
    } else {
        let val = parse_finite_f64(token)?;
        Some(round_clamp_u8(val))
    }
}

fn parse_alpha_channel(token: &str) -> Option<u8> {
    if let Some(num) = token.strip_suffix('%') {
        let pct = parse_finite_f64(num)?;
        Some(round_clamp_u8((pct * 255.0) / 100.0))
    } else {
        let val = parse_finite_f64(token)?;
        Some(round_clamp_u8(val * 255.0))
    }
}

fn parse_hsl_fn(inner: &str) -> Option<Rgba> {
    let ([hs, ss, ls], alpha_s) = split_color_components(inner)?;
    let hue = parse_hue_degrees(hs)?;
    let sat = parse_percent_unit_interval(ss)?;
    let light = parse_percent_unit_interval(ls)?;
    let a = match alpha_s {
        Some(s) => parse_alpha_channel(s)?,
        None => 255,
    };
    let (r, g, b) = hsl_to_srgb(hue, sat, light);
    Some(Rgba::new(r, g, b, a))
}

fn parse_hue_degrees(token: &str) -> Option<f64> {
    let (val, scale) = if let Some(n) = strip_suffix_ci(token, "deg") {
        (parse_finite_f64(n)?, 1.0)
    } else if let Some(n) = strip_suffix_ci(token, "turn") {
        (parse_finite_f64(n)?, 360.0)
    } else if let Some(n) = strip_suffix_ci(token, "grad") {
        (parse_finite_f64(n)?, 0.9)
    } else if let Some(n) = strip_suffix_ci(token, "rad") {
        (parse_finite_f64(n)?, 180.0 / std::f64::consts::PI)
    } else {
        (parse_finite_f64(token)?, 1.0)
    };
    Some((val * scale).rem_euclid(360.0))
}

fn parse_percent_unit_interval(token: &str) -> Option<f64> {
    let num = token.strip_suffix('%')?;
    let pct = parse_finite_f64(num)?;
    Some((pct / 100.0).clamp(0.0, 1.0))
}

fn hsl_to_srgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h_prime = h / 60.0;
    let x = c * (1.0 - (h_prime.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = if h_prime < 1.0 {
        (c, x, 0.0)
    } else if h_prime < 2.0 {
        (x, c, 0.0)
    } else if h_prime < 3.0 {
        (0.0, c, x)
    } else if h_prime < 4.0 {
        (0.0, x, c)
    } else if h_prime < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c / 2.0;
    (
        round_clamp_u8((r1 + m) * 255.0),
        round_clamp_u8((g1 + m) * 255.0),
        round_clamp_u8((b1 + m) * 255.0),
    )
}

/// Fold static `color-mix(in srgb, <c1> [<p1>%], <c2> [<p2>%])` using CSS Color 5
/// premultiplied sRGB interpolation.
fn fold_static_color_mix_srgb(inner: &str) -> Option<Rgba> {
    let parts = split_top_level(inner, b',');
    if parts.len() != 3 {
        return None;
    }
    let space_tokens: Vec<&str> = parts[0].split_whitespace().collect();
    if space_tokens.len() != 2
        || !space_tokens[0].eq_ignore_ascii_case("in")
        || !space_tokens[1].eq_ignore_ascii_case("srgb")
    {
        return None;
    }

    let (c1, p1_opt) = parse_color_mix_arg(parts[1])?;
    let (c2, p2_opt) = parse_color_mix_arg(parts[2])?;

    let (p1, p2) = match (p1_opt, p2_opt) {
        (None, None) => (50.0, 50.0),
        (Some(p1), None) => (p1, 100.0 - p1),
        (None, Some(p2)) => (100.0 - p2, p2),
        (Some(p1), Some(p2)) => (p1, p2),
    };
    if p1 < 0.0 || p2 < 0.0 || p1 > 100.0 || p2 > 100.0 {
        return None;
    }
    let sum = p1 + p2;
    if sum <= 0.0 {
        return None;
    }
    let alpha_mult = if sum < 100.0 { sum / 100.0 } else { 1.0 };
    let w1 = p1 / sum;
    let w2 = p2 / sum;

    let a1 = f64::from(c1.a) / 255.0;
    let a2 = f64::from(c2.a) / 255.0;
    let a_interp = a1 * w1 + a2 * w2;
    if a_interp <= 0.0 {
        return Some(Rgba::new(0, 0, 0, 0));
    }

    let r_pre = (f64::from(c1.r) / 255.0) * a1 * w1 + (f64::from(c2.r) / 255.0) * a2 * w2;
    let g_pre = (f64::from(c1.g) / 255.0) * a1 * w1 + (f64::from(c2.g) / 255.0) * a2 * w2;
    let b_pre = (f64::from(c1.b) / 255.0) * a1 * w1 + (f64::from(c2.b) / 255.0) * a2 * w2;

    Some(Rgba::new(
        round_clamp_u8((r_pre / a_interp) * 255.0),
        round_clamp_u8((g_pre / a_interp) * 255.0),
        round_clamp_u8((b_pre / a_interp) * 255.0),
        round_clamp_u8((a_interp * alpha_mult) * 255.0),
    ))
}

fn parse_color_mix_arg(arg: &str) -> Option<(Rgba, Option<f64>)> {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split into top-level space-separated tokens (keeping `rgb(...)` intact).
    let tokens = split_top_level(trimmed, b' ');
    let tokens: Vec<&str> = tokens.into_iter().filter(|t| !t.is_empty()).collect();
    match tokens.as_slice() {
        [color] => Some((parse_static_color(color)?, None)),
        [a, b] => {
            if let Some(p) = b.strip_suffix('%').and_then(parse_finite_f64) {
                Some((parse_static_color(a)?, Some(p)))
            } else if let Some(p) = a.strip_suffix('%').and_then(parse_finite_f64) {
                Some((parse_static_color(b)?, Some(p)))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_named_color(name: &str) -> Option<Rgba> {
    if name.eq_ignore_ascii_case("transparent") {
        return Some(Rgba::new(0, 0, 0, 0));
    }
    if name.eq_ignore_ascii_case("white") {
        return Some(Rgba::rgb(255, 255, 255));
    }
    if name.eq_ignore_ascii_case("black") {
        return Some(Rgba::rgb(0, 0, 0));
    }
    if name.eq_ignore_ascii_case("red") {
        return Some(Rgba::rgb(255, 0, 0));
    }
    if name.eq_ignore_ascii_case("lime") {
        return Some(Rgba::rgb(0, 255, 0));
    }
    if name.eq_ignore_ascii_case("blue") {
        return Some(Rgba::rgb(0, 0, 255));
    }
    if name.eq_ignore_ascii_case("yellow") {
        return Some(Rgba::rgb(255, 255, 0));
    }
    if name.eq_ignore_ascii_case("cyan") || name.eq_ignore_ascii_case("aqua") {
        return Some(Rgba::rgb(0, 255, 255));
    }
    if name.eq_ignore_ascii_case("magenta") || name.eq_ignore_ascii_case("fuchsia") {
        return Some(Rgba::rgb(255, 0, 255));
    }
    if name.eq_ignore_ascii_case("gray") || name.eq_ignore_ascii_case("grey") {
        return Some(Rgba::rgb(128, 128, 128));
    }
    if name.eq_ignore_ascii_case("silver") {
        return Some(Rgba::rgb(192, 192, 192));
    }
    if name.eq_ignore_ascii_case("maroon") {
        return Some(Rgba::rgb(128, 0, 0));
    }
    if name.eq_ignore_ascii_case("olive") {
        return Some(Rgba::rgb(128, 128, 0));
    }
    if name.eq_ignore_ascii_case("green") {
        return Some(Rgba::rgb(0, 128, 0));
    }
    if name.eq_ignore_ascii_case("purple") {
        return Some(Rgba::rgb(128, 0, 128));
    }
    if name.eq_ignore_ascii_case("teal") {
        return Some(Rgba::rgb(0, 128, 128));
    }
    if name.eq_ignore_ascii_case("navy") {
        return Some(Rgba::rgb(0, 0, 128));
    }
    if name.eq_ignore_ascii_case("orange") {
        return Some(Rgba::rgb(255, 165, 0));
    }
    if name.eq_ignore_ascii_case("rebeccapurple") {
        return Some(Rgba::rgb(102, 51, 153));
    }
    LONG_NAMED_COLORS
        .iter()
        .find(|(n, _)| name.eq_ignore_ascii_case(n))
        .and_then(|(_, hex)| parse_hex(hex.trim_start_matches('#')))
}

fn parse_finite_f64(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if !is_valid_css_number(trimmed) {
        return None;
    }
    let val = trimmed.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

/// Strict CSS Syntax Level 3 `<number-token>` check (rejects trailing dots
/// like `255.` or `1.e2` that Rust's `f64::from_str` accepts).
fn is_valid_css_number(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        i = 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let has_int = i > int_start;
    let mut has_frac = false;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
        has_frac = true;
    }
    if !has_int && !has_frac {
        return false;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == bytes.len()
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn round_clamp_u8(val: f64) -> u8 {
    val.round().clamp(0.0, 255.0) as u8
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split = s.len() - suffix.len();
    if s.is_char_boundary(split) && s[split..].eq_ignore_ascii_case(suffix) {
        Some(&s[..split])
    } else {
        None
    }
}

/// CSS named colors with length >= 8 whose hex form (`#rrggbb` / `#rgb`) is
/// strictly shorter.
const LONG_NAMED_COLORS: &[(&str, &str)] = &[
    ("aliceblue", "#f0f8ff"),
    ("antiquewhite", "#faebd7"),
    ("aquamarine", "#7fffd4"),
    ("blanchedalmond", "#ffebcd"),
    ("blueviolet", "#8a2be2"),
    ("burlywood", "#deb887"),
    ("cadetblue", "#5f9ea0"),
    ("chartreuse", "#7fff00"),
    ("chocolate", "#d2691e"),
    ("cornflowerblue", "#6495ed"),
    ("cornsilk", "#fff8dc"),
    ("darkblue", "#00008b"),
    ("darkcyan", "#008b8b"),
    ("darkgoldenrod", "#b8860b"),
    ("darkgray", "#a9a9a9"),
    ("darkgreen", "#006400"),
    ("darkgrey", "#a9a9a9"),
    ("darkkhaki", "#bdb76b"),
    ("darkmagenta", "#8b008b"),
    ("darkolivegreen", "#556b2f"),
    ("darkorange", "#ff8c00"),
    ("darkorchid", "#9932cc"),
    ("darkred", "#8b0000"),
    ("darksalmon", "#e9967a"),
    ("darkseagreen", "#8fbc8f"),
    ("darkslateblue", "#483d8b"),
    ("darkslategray", "#2f4f4f"),
    ("darkslategrey", "#2f4f4f"),
    ("darkturquoise", "#00ced1"),
    ("darkviolet", "#9400d3"),
    ("deeppink", "#ff1493"),
    ("deepskyblue", "#00bfff"),
    ("dodgerblue", "#1e90ff"),
    ("firebrick", "#b22222"),
    ("floralwhite", "#fffaf0"),
    ("forestgreen", "#228b22"),
    ("gainsboro", "#dcdcdc"),
    ("ghostwhite", "#f8f8ff"),
    ("goldenrod", "#daa520"),
    ("greenyellow", "#adff2f"),
    ("honeydew", "#f0fff0"),
    ("indianred", "#cd5c5c"),
    ("lavender", "#e6e6fa"),
    ("lavenderblush", "#fff0f5"),
    ("lawngreen", "#7cfc00"),
    ("lemonchiffon", "#fffacd"),
    ("lightblue", "#add8e6"),
    ("lightcoral", "#f08080"),
    ("lightcyan", "#e0ffff"),
    ("lightgoldenrodyellow", "#fafad2"),
    ("lightgray", "#d3d3d3"),
    ("lightgreen", "#90ee90"),
    ("lightgrey", "#d3d3d3"),
    ("lightpink", "#ffb6c1"),
    ("lightsalmon", "#ffa07a"),
    ("lightseagreen", "#20b2aa"),
    ("lightskyblue", "#87cefa"),
    ("lightslategray", "#778899"),
    ("lightslategrey", "#778899"),
    ("lightsteelblue", "#b0c4de"),
    ("lightyellow", "#ffffe0"),
    ("limegreen", "#32cd32"),
    ("mediumaquamarine", "#66cdaa"),
    ("mediumblue", "#0000cd"),
    ("mediumorchid", "#ba55d3"),
    ("mediumpurple", "#9370db"),
    ("mediumseagreen", "#3cb371"),
    ("mediumslateblue", "#7b68ee"),
    ("mediumspringgreen", "#00fa9a"),
    ("mediumturquoise", "#48d1cc"),
    ("mediumvioletred", "#c71585"),
    ("midnightblue", "#191970"),
    ("mintcream", "#f5fffa"),
    ("mistyrose", "#ffe4e1"),
    ("moccasin", "#ffe4b5"),
    ("navajowhite", "#ffdead"),
    ("olivedrab", "#6b8e23"),
    ("orangered", "#ff4500"),
    ("palegoldenrod", "#eee8aa"),
    ("palegreen", "#98fb98"),
    ("paleturquoise", "#afeeee"),
    ("palevioletred", "#db7093"),
    ("papayawhip", "#ffefd5"),
    ("peachpuff", "#ffdab9"),
    ("powderblue", "#b0e0e6"),
    ("rosybrown", "#bc8f8f"),
    ("royalblue", "#4169e1"),
    ("saddlebrown", "#8b4513"),
    ("sandybrown", "#f4a460"),
    ("seagreen", "#2e8b57"),
    ("seashell", "#fff5ee"),
    ("slateblue", "#6a5acd"),
    ("slategray", "#708090"),
    ("slategrey", "#708090"),
    ("springgreen", "#00ff7f"),
    ("steelblue", "#4682b4"),
    ("turquoise", "#40e0d0"),
    ("whitesmoke", "#f5f5f5"),
    ("yellowgreen", "#9acd32"),
];
