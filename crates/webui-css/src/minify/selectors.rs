// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Spec-safe selector reductions and canonical selector-list normalization.

use crate::scan::{css_escape_end, ident_end, next_char_boundary, quoted_end};

use std::borrow::Cow;

/// Apply safe selector reductions and canonical comma-list deduplication/sorting.
pub(super) fn optimize_selector<'a>(
    selector: &'a str,
    in_keyframes: bool,
    sort_lists: bool,
) -> Cow<'a, str> {
    if in_keyframes {
        return Cow::Owned(optimize_keyframe_selector(selector, sort_lists));
    }
    if !selector_needs_rewrite(selector, sort_lists) {
        return Cow::Borrowed(selector);
    }
    let reduced = reduce_selector_tokens(selector, sort_lists);
    if !sort_lists || !reduced.contains(',') {
        return Cow::Owned(reduced);
    }
    Cow::Owned(canonicalize_selector_list(&reduced))
}

fn selector_needs_rewrite(selector: &str, sort_lists: bool) -> bool {
    let bytes = selector.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if sort_lists && b == b',' {
            return true;
        }
        if b == b':' {
            // Check `::` (legacy pseudo or uppercase) or `:is(` / `:where(` / uppercase pseudo.
            if bytes.get(i + 1) == Some(&b':') {
                return true;
            }
            if let Some(&next) = bytes.get(i + 1) {
                if next.is_ascii_uppercase() || matches!(next, b'i' | b'I' | b'w' | b'W') {
                    return true;
                }
            }
        }
    }
    false
}

/// Optimize `@keyframes` selector list: `from` -> `0%`, `100%` -> `to`.
fn optimize_keyframe_selector(selector: &str, sort_lists: bool) -> String {
    let mut parts: Vec<&str> = split_top_level(selector, b',')
        .into_iter()
        .map(|part| {
            let trimmed = part.trim();
            if trimmed.eq_ignore_ascii_case("from") {
                "0%"
            } else if trimmed == "100%" {
                "to"
            } else {
                trimmed
            }
        })
        .collect();
    if sort_lists && parts.len() > 1 {
        parts.sort_unstable();
        parts.dedup();
    }
    parts.join(",")
}

/// Whether a selector contains a pseudo-class or pseudo-element outside the
/// universally supported allowlist, which could cause older browsers to reject
/// an entire comma-separated selector list if merged with another rule.
pub(super) fn has_unmergeable_selector_pseudo(selector: &str) -> bool {
    !all_pseudos_satisfy(selector, is_merge_safe_pseudo)
}

fn matches_ci(name: &str, allowed: &[&str]) -> bool {
    name.is_ascii() && allowed.iter().any(|c| name.eq_ignore_ascii_case(c))
}

/// Positive allowlist of well-established baseline pseudos that are safe to
/// merge into a comma-separated selector list (`sel1,sel2{...}`). Any modern,
/// vendor-prefixed, non-ASCII, or unknown pseudo (such as `:popover-open`,
/// `:has()`, `:state()`, `::-webkit-*`) is excluded by default.
fn is_merge_safe_pseudo(name: &str, is_double: bool) -> bool {
    if is_double {
        return matches_ci(
            name,
            &[
                "before",
                "after",
                "first-line",
                "first-letter",
                "placeholder",
                "selection",
                "slotted",
                "part",
                "marker",
            ],
        );
    }
    matches_ci(
        name,
        &[
            "hover",
            "active",
            "focus",
            "focus-within",
            "focus-visible",
            "visited",
            "link",
            "any-link",
            "target",
            "enabled",
            "disabled",
            "checked",
            "indeterminate",
            "required",
            "optional",
            "valid",
            "invalid",
            "in-range",
            "out-of-range",
            "read-only",
            "read-write",
            "placeholder-shown",
            "default",
            "empty",
            "root",
            "first-child",
            "last-child",
            "only-child",
            "first-of-type",
            "last-of-type",
            "only-of-type",
            "nth-child",
            "nth-last-child",
            "nth-of-type",
            "nth-last-of-type",
            "not",
            "is",
            "where",
            "lang",
            "scope",
            "host",
            "before",
            "after",
            "first-line",
            "first-letter",
        ],
    )
}

/// Strict allowlist of universally baseline CSS pseudos that never rely on
/// `:is(...)`'s forgiving selector list behavior.
fn is_baseline_unwrap_safe_pseudo(name: &str, is_double: bool) -> bool {
    if is_double {
        return matches_ci(
            name,
            &[
                "before",
                "after",
                "first-line",
                "first-letter",
                "placeholder",
                "selection",
            ],
        );
    }
    matches_ci(
        name,
        &[
            "hover",
            "active",
            "focus",
            "focus-within",
            "focus-visible",
            "visited",
            "link",
            "any-link",
            "target",
            "enabled",
            "disabled",
            "checked",
            "indeterminate",
            "required",
            "optional",
            "valid",
            "invalid",
            "read-only",
            "read-write",
            "placeholder-shown",
            "empty",
            "root",
            "first-child",
            "last-child",
            "only-child",
            "first-of-type",
            "last-of-type",
            "only-of-type",
            "nth-child",
            "nth-last-child",
            "nth-of-type",
            "nth-last-of-type",
            "not",
            "lang",
            "before",
            "after",
            "first-line",
            "first-letter",
        ],
    )
}

fn has_only_baseline_pseudos(selector: &str) -> bool {
    all_pseudos_satisfy(selector, is_baseline_unwrap_safe_pseudo)
}

fn all_pseudos_satisfy(selector: &str, predicate: fn(&str, bool) -> bool) -> bool {
    let bytes = selector.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(selector, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b':' => {
                let is_double = bytes.get(i + 1) == Some(&b':');
                let name_start = i + 1 + usize::from(is_double);
                let name_end = ident_end(bytes, name_start, bytes.len());
                let name = &selector[name_start..name_end];
                if !predicate(name, is_double) {
                    return false;
                }
                i = name_end.max(i + 1);
            }
            _ => i = next_char_boundary(selector, i),
        }
    }
    true
}

#[derive(Clone, Copy)]
enum SelectorFrameKind {
    Is,
    Where,
    Other,
}

struct SelectorFrame {
    kind: SelectorFrameKind,
    /// Start of the `:is(` prefix in `out` (for unwrapping) or content start.
    prefix_start: usize,
    content_start: usize,
    prev_out_byte: Option<u8>,
}

fn reduce_selector_tokens(selector: &str, sort_lists: bool) -> String {
    let bytes = selector.as_bytes();
    let mut out = String::with_capacity(selector.len());
    let mut frames: Vec<SelectorFrame> = Vec::with_capacity(4);
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let end = quoted_end(selector, i);
                out.push_str(&selector[i..end]);
                i = end;
            }
            b'\\' => {
                let end = css_escape_end(bytes, i, bytes.len());
                out.push_str(&selector[i..end]);
                i = end;
            }
            b'(' => {
                let content_start = out.len() + 1;
                frames.push(SelectorFrame {
                    kind: SelectorFrameKind::Other,
                    prefix_start: out.len(),
                    content_start,
                    prev_out_byte: out.as_bytes().last().copied(),
                });
                out.push('(');
                i += 1;
            }
            b')' => {
                close_selector_frame(&mut frames, &mut out, sort_lists);
                i += 1;
            }
            b':' => {
                if let Some(next_i) = try_reduce_pseudo(selector, i, &mut out, &mut frames) {
                    i = next_i;
                } else {
                    out.push(':');
                    i += 1;
                }
            }
            _ => {
                let next = next_char_boundary(selector, i);
                out.push_str(&selector[i..next]);
                i = next;
            }
        }
    }
    out
}

fn close_selector_frame(frames: &mut Vec<SelectorFrame>, out: &mut String, sort_lists: bool) {
    let Some(frame) = frames.pop() else {
        out.push(')');
        return;
    };
    match frame.kind {
        SelectorFrameKind::Other => out.push(')'),
        SelectorFrameKind::Is => {
            if can_unwrap_single_is(&out[frame.content_start..], frame.prev_out_byte) {
                // Replace `:is(<inner>` with `<inner>` in place (no `)`).
                let inner_len = out.len() - frame.content_start;
                let inner_copy = out[frame.content_start..].to_string();
                out.truncate(frame.prefix_start);
                out.reserve(inner_len);
                out.push_str(&inner_copy);
            } else {
                if sort_lists {
                    let canonical = canonicalize_selector_list(&out[frame.content_start..]);
                    out.truncate(frame.content_start);
                    out.push_str(&canonical);
                }
                out.push(')');
            }
        }
        SelectorFrameKind::Where => {
            if sort_lists {
                let canonical = canonicalize_selector_list(&out[frame.content_start..]);
                out.truncate(frame.content_start);
                out.push_str(&canonical);
            }
            out.push(')');
        }
    }
}

fn try_reduce_pseudo(
    selector: &str,
    start: usize,
    out: &mut String,
    frames: &mut Vec<SelectorFrame>,
) -> Option<usize> {
    let bytes = selector.as_bytes();
    let is_double = bytes.get(start + 1) == Some(&b':');
    let name_start = start + 1 + usize::from(is_double);
    if name_start >= bytes.len() {
        return None;
    }
    let name_end = ident_end(bytes, name_start, bytes.len());
    if name_end == name_start {
        return None;
    }
    let name = &selector[name_start..name_end];

    // Legacy CSS2 pseudo-elements: `::before` -> `:before`, etc.
    if is_double && is_legacy_single_colon_pseudo(name) && bytes.get(name_end) != Some(&b'(') {
        out.push(':');
        push_ascii_lower(out, name);
        return Some(name_end);
    }

    // Track `:is(` and `:where(` frames iteratively for safe unwrapping / sorting.
    if !is_double && bytes.get(name_end) == Some(&b'(') {
        if name.eq_ignore_ascii_case("is") {
            let prefix_start = out.len();
            let prev_out_byte = out.as_bytes().last().copied();
            out.push_str(":is(");
            frames.push(SelectorFrame {
                kind: SelectorFrameKind::Is,
                prefix_start,
                content_start: out.len(),
                prev_out_byte,
            });
            return Some(name_end + 1);
        }
        if name.eq_ignore_ascii_case("where") {
            let prefix_start = out.len();
            let prev_out_byte = out.as_bytes().last().copied();
            out.push_str(":where(");
            frames.push(SelectorFrame {
                kind: SelectorFrameKind::Where,
                prefix_start,
                content_start: out.len(),
                prev_out_byte,
            });
            return Some(name_end + 1);
        }
    }

    // Lowercase standard ASCII pseudo-class / pseudo-element names.
    if !name.contains('\\') && name.is_ascii() {
        out.push(':');
        if is_double {
            out.push(':');
        }
        push_ascii_lower(out, name);
        return Some(name_end);
    }

    None
}

fn is_legacy_single_colon_pseudo(name: &str) -> bool {
    name.eq_ignore_ascii_case("before")
        || name.eq_ignore_ascii_case("after")
        || name.eq_ignore_ascii_case("first-line")
        || name.eq_ignore_ascii_case("first-letter")
}

/// Whether `:is(<inner>)` can be safely replaced with `<inner>` without changing
/// specificity, forgiving behavior, or tokenization.
fn can_unwrap_single_is(inner: &str, prev_out_byte: Option<u8>) -> bool {
    if inner.is_empty()
        || has_unmergeable_selector_pseudo(inner)
        || !has_only_baseline_pseudos(inner)
    {
        return false;
    }
    // Must be a single simple/compound selector with no top-level commas or combinators.
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut brack = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(inner, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                brack += 1;
                i += 1;
            }
            b']' => {
                brack = brack.saturating_sub(1);
                i += 1;
            }
            b',' | b' ' | b'>' | b'+' | b'~' | b'&' if paren == 0 && brack == 0 => {
                return false;
            }
            _ => i += 1,
        }
    }
    if paren != 0 || brack != 0 {
        return false;
    }

    // Never merge a type selector onto a preceding selector token (e.g. `a:is(div)`).
    let first = bytes[0];
    let starts_compound_punct = matches!(first, b'.' | b'#' | b'[' | b':');
    let prev_is_boundary = matches!(
        prev_out_byte,
        None | Some(b'(' | b',' | b' ' | b'>' | b'+' | b'~')
    );
    starts_compound_punct || prev_is_boundary
}

pub(super) fn canonicalize_selector_list(selector: &str) -> String {
    if !selector.contains(',') {
        return selector.to_string();
    }
    let mut parts = split_top_level(selector, b',');
    if parts.len() <= 1 {
        return selector.to_string();
    }
    parts.sort_unstable();
    parts.dedup();
    parts.join(",")
}

/// Split `input` on top-level occurrences of `delim` (outside quotes, escapes,
/// `(...)`, and `[...]`).
pub(super) fn split_top_level(input: &str, delim: u8) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut brack = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(input, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                brack += 1;
                i += 1;
            }
            b']' => {
                brack = brack.saturating_sub(1);
                i += 1;
            }
            b if b == delim && paren == 0 && brack == 0 => {
                parts.push(&input[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    parts.push(&input[start..]);
    parts
}

pub(super) fn push_ascii_lower(out: &mut String, s: &str) {
    for b in s.bytes() {
        out.push(char::from(b.to_ascii_lowercase()));
    }
}
