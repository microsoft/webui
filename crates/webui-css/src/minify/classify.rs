// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Token classification, numeric scanning, merge detection, and lookahead
//! helpers for [`super::minify_css`].

use super::TokenKind;
use crate::scan::{
    block_comment_end, css_escape_end, css_identifier_eq, find_css_line_comment_end, ident_end,
    is_css_line_comment_start, is_ident_start_byte, quoted_end, unquoted_url_end,
};

#[derive(Clone, Copy)]
pub(super) struct NumberParts {
    pub(super) int_start: usize,
    pub(super) int_end: usize,
    pub(super) frac_start: usize,
    pub(super) frac_end: usize,
    pub(super) has_exp: bool,
    pub(super) unit_start: usize,
    pub(super) end: usize,
}

pub(super) fn scan_number_parts(bytes: &[u8], start: usize) -> NumberParts {
    let mut i = start;
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_end = i;

    let (frac_start, frac_end) =
        if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i += 1;
            let fs = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            (fs, i)
        } else {
            (i, i)
        };

    let mut has_exp = false;
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut exp_i = i + 1;
        if matches!(bytes.get(exp_i), Some(b'+' | b'-')) {
            exp_i += 1;
        }
        if bytes.get(exp_i).is_some_and(u8::is_ascii_digit) {
            has_exp = true;
            i = exp_i + 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }

    let unit_start = i;
    let end = if bytes.get(i) == Some(&b'%') {
        i + 1
    } else if starts_unit_ident(bytes, i) {
        ident_end(bytes, i, bytes.len())
    } else {
        i
    };

    NumberParts {
        int_start,
        int_end,
        frac_start,
        frac_end,
        has_exp,
        unit_start,
        end,
    }
}

fn starts_unit_ident(bytes: &[u8], index: usize) -> bool {
    match bytes.get(index) {
        Some(b'-') => bytes
            .get(index + 1)
            .is_some_and(|b| is_ident_start_byte(*b)),
        Some(b) => is_ident_start_byte(*b),
        None => false,
    }
}

pub(super) fn tokens_would_merge(
    prev: TokenKind,
    prev_byte: u8,
    next: TokenKind,
    next_byte: u8,
) -> bool {
    if prev == TokenKind::Slash && matches!(next_byte, b'*' | b'/') {
        return true;
    }
    if prev == TokenKind::Ident && next == TokenKind::OpenParen {
        return true;
    }
    match prev {
        TokenKind::Ident | TokenKind::AtKeyword | TokenKind::Hash | TokenKind::Dimension => {
            matches!(
                next,
                TokenKind::Ident | TokenKind::Url | TokenKind::Number | TokenKind::Dimension
            ) && !matches!(next_byte, b'.' | b'+')
                || (next == TokenKind::PlusMinus && next_byte == b'-')
        }
        TokenKind::Number => {
            matches!(
                next,
                TokenKind::Ident
                    | TokenKind::Url
                    | TokenKind::Number
                    | TokenKind::Dimension
                    | TokenKind::Dot
            ) || next_byte == b'%'
        }
        TokenKind::PlusMinus if prev_byte == b'-' => {
            matches!(
                next,
                TokenKind::Ident
                    | TokenKind::Url
                    | TokenKind::Number
                    | TokenKind::Dimension
                    | TokenKind::Dot
            ) || matches!(next_byte, b'-' | b'>')
        }
        TokenKind::PlusMinus if prev_byte == b'+' => {
            matches!(
                next,
                TokenKind::Number | TokenKind::Dimension | TokenKind::Dot
            )
        }
        TokenKind::Dot => matches!(next, TokenKind::Number | TokenKind::Dimension),
        TokenKind::Other if matches!(prev_byte, b'@' | b'#') => {
            matches!(
                next,
                TokenKind::Ident | TokenKind::Url | TokenKind::Number | TokenKind::Dimension
            ) || next_byte == b'-'
        }
        _ => false,
    }
}

pub(super) fn is_declaration_start(source: &str, start: usize, allow_line_comments: bool) -> bool {
    let bytes = source.as_bytes();
    if !bytes.get(start).is_some_and(|b| is_ident_start_byte(*b)) {
        return false;
    }
    let name_end = ident_end(bytes, start, bytes.len());
    let colon = skip_lookahead_trivia(source, name_end, allow_line_comments);
    if bytes.get(colon) != Some(&b':') || bytes.get(colon + 1) == Some(&b':') {
        return false;
    }

    let mut i = colon + 1;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'/' if allow_line_comments && is_css_line_comment_start(source, i) => {
                i = find_css_line_comment_end(source, i + 2);
            }
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b'u' | b'U' if paren_depth == 0 && bracket_depth == 0 => {
                if let Some(url_end) = unquoted_url_end(bytes, i) {
                    i = url_end;
                } else {
                    i = ident_end(bytes, i, bytes.len());
                }
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b';' | b'}' if paren_depth == 0 && bracket_depth == 0 => return true,
            b'{' if paren_depth == 0 && bracket_depth == 0 => return false,
            _ => i += 1,
        }
    }
    true
}

pub(super) fn skip_lookahead_trivia(
    source: &str,
    mut index: usize,
    allow_line_comments: bool,
) -> usize {
    let bytes = source.as_bytes();
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
        } else if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = block_comment_end(source, index);
        } else if allow_line_comments
            && bytes[index] == b'/'
            && is_css_line_comment_start(source, index)
        {
            index = find_css_line_comment_end(source, index + 2);
        } else {
            break;
        }
    }
    index
}

pub(super) fn hex_pair_eq(a: u8, b: u8) -> bool {
    a.eq_ignore_ascii_case(&b)
}

pub(super) fn is_plain_css_ident(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    let valid_start = first.is_ascii_alphabetic()
        || first == b'_'
        || (first == b'-'
            && bytes
                .get(1)
                .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'-')));
    valid_start
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn matches_any_ascii_ci(value: &str, candidates: &[&str]) -> bool {
    candidates
        .iter()
        .any(|candidate| value.eq_ignore_ascii_case(candidate))
}

fn matches_any_css_ident(value: &str, candidates: &[&str]) -> bool {
    candidates
        .iter()
        .any(|candidate| css_identifier_eq(value, candidate))
}

pub(super) fn is_var_fn(name: &str) -> bool {
    name.eq_ignore_ascii_case("var")
}

pub(super) fn is_math_fn(name: &str) -> bool {
    const MATH_FNS: &[&str] = &[
        "calc",
        "min",
        "max",
        "clamp",
        "round",
        "mod",
        "rem",
        "sin",
        "cos",
        "tan",
        "asin",
        "acos",
        "atan",
        "atan2",
        "pow",
        "sqrt",
        "hypot",
        "log",
        "exp",
        "abs",
        "sign",
        "-webkit-calc",
        "-moz-calc",
    ];
    matches!(name.len(), 3..=12) && matches_any_ascii_ci(name, MATH_FNS)
}

pub(super) fn is_preserve_units_fn(name: &str) -> bool {
    const FNS: &[&str] = &["env", "attr", "anchor", "anchor-size"];
    matches_any_ascii_ci(name, FNS)
}

/// CSS functions whose direct numeric arguments unambiguously accept `<length>`
/// (so stripping `0px` -> `0` never turns an invalid token into a valid number).
pub(super) fn is_length_fn(name: &str) -> bool {
    const FNS: &[&str] = &[
        "translate",
        "translatex",
        "translatey",
        "translatez",
        "translate3d",
        "perspective",
        "blur",
        "drop-shadow",
        "inset",
        "rect",
        "xywh",
        "circle",
        "ellipse",
        "polygon",
        "linear-gradient",
        "repeating-linear-gradient",
        "radial-gradient",
        "repeating-radial-gradient",
        "-webkit-linear-gradient",
        "-webkit-radial-gradient",
        "minmax",
        "fit-content",
    ];
    matches_any_ascii_ci(name, FNS)
}

pub(super) fn is_nth_fn(name: &str) -> bool {
    const FNS: &[&str] = &[
        "nth-child",
        "nth-last-child",
        "nth-of-type",
        "nth-last-of-type",
        "nth-col",
        "nth-last-col",
    ];
    matches_any_ascii_ci(name, FNS)
}

pub(super) fn is_selector_fn(name: &str) -> bool {
    const FNS: &[&str] = &[
        "host",
        "slotted",
        "is",
        "not",
        "has",
        "where",
        "host-context",
        "matches",
        "-webkit-any",
        "-moz-any",
        "cue",
        "cue-region",
        "past",
        "current",
        "future",
    ];
    matches_any_ascii_ci(name, FNS)
}

pub(super) fn is_keyframes_at_rule(name: &str) -> bool {
    const RULES: &[&str] = &[
        "keyframes",
        "-webkit-keyframes",
        "-moz-keyframes",
        "-o-keyframes",
    ];
    matches_any_css_ident(name, RULES)
}

pub(super) fn is_declarations_only_at_rule(name: &str) -> bool {
    const RULES: &[&str] = &[
        "font-face",
        "position-try",
        "counter-style",
        "font-palette-values",
    ];
    matches_any_css_ident(name, RULES)
}

pub(super) fn is_conditional_group_at_rule(name: &str) -> bool {
    const RULES: &[&str] = &[
        "media",
        "supports",
        "container",
        "layer",
        "document",
        "-moz-document",
    ];
    matches_any_css_ident(name, RULES)
}

pub(super) fn is_css_length_unit(unit: &str) -> bool {
    const LEN_2: &[&str] = &[
        "px", "em", "pt", "pc", "in", "cm", "mm", "ex", "ch", "ic", "lh", "vw", "vh", "vi", "vb",
    ];
    const LEN_3: &[&str] = &[
        "rem", "rex", "cap", "rch", "ric", "rlh", "svw", "svh", "svi", "svb", "lvw", "lvh", "lvi",
        "lvb", "dvw", "dvh", "dvi", "dvb", "cqw", "cqh", "cqi", "cqb",
    ];
    const LEN_4: &[&str] = &["vmin", "vmax", "rcap"];
    const LEN_5: &[&str] = &[
        "svmin", "svmax", "lvmin", "lvmax", "dvmin", "dvmax", "cqmin", "cqmax",
    ];
    match unit.len() {
        1 => unit.eq_ignore_ascii_case("q"),
        2 => matches_any_ascii_ci(unit, LEN_2),
        3 => matches_any_ascii_ci(unit, LEN_3),
        4 => matches_any_ascii_ci(unit, LEN_4),
        5 => matches_any_ascii_ci(unit, LEN_5),
        _ => false,
    }
}
