// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative CSS Selectors Level 4 specificity calculation and `:where(...)`
//! wrapping for build-time `@layer` lowering.
//!
//! Zero recursion, zero regex.

use crate::scan::{
    block_comment_end, css_escape_end, css_identifier_eq, ident_end, is_ident_start_byte,
    next_char_boundary, pseudo_name, quoted_end,
};

/// CSS Selectors Level 4 specificity triple `(id, class/attr/pseudo-class, type/pseudo-element)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SelectorSpecificity {
    /// `#id` selector count.
    pub ids: u32,
    /// `.class`, `[attr]`, and pseudo-class count.
    pub classes: u32,
    /// Type selector and pseudo-element count.
    pub types: u32,
}

impl SelectorSpecificity {
    #[inline]
    fn add_assign(&mut self, other: Self) {
        self.ids = self.ids.saturating_add(other.ids);
        self.classes = self.classes.saturating_add(other.classes);
        self.types = self.types.saturating_add(other.types);
    }
}

/// Split a selector list at top-level commas, respecting quotes, comments,
/// escapes, parentheses, and attribute brackets.
pub(super) fn split_selector_list(selector: &str) -> Vec<&str> {
    let bytes = selector.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(selector, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(selector, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren_depth += 1;
                i += 1;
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
            b',' if paren_depth == 0 && bracket_depth == 0 => {
                let piece = selector[start..i].trim();
                if !piece.is_empty() {
                    parts.push(piece);
                }
                i += 1;
                start = i;
            }
            _ => i = next_char_boundary(selector, i),
        }
    }
    let tail = selector[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

enum SpecTask<'a> {
    EvalComplex(&'a str),
    PushZeroAndEval(&'a str),
    ReduceMax(usize),
}

/// Compute CSS Selectors Level 4 specificity for one complex selector
/// iteratively using an explicit task stack.
#[must_use]
pub fn compute_specificity(selector: &str) -> SelectorSpecificity {
    let mut values = vec![SelectorSpecificity::default()];
    let mut tasks = vec![SpecTask::EvalComplex(selector)];

    while let Some(task) = tasks.pop() {
        match task {
            SpecTask::PushZeroAndEval(slice) => {
                values.push(SelectorSpecificity::default());
                eval_complex_selector(slice, &mut values, &mut tasks);
            }
            SpecTask::EvalComplex(slice) => {
                eval_complex_selector(slice, &mut values, &mut tasks);
            }
            SpecTask::ReduceMax(count) => {
                let mut best = SelectorSpecificity::default();
                for _ in 0..count {
                    if let Some(candidate) = values.pop() {
                        if candidate > best {
                            best = candidate;
                        }
                    }
                }
                if let Some(parent) = values.last_mut() {
                    parent.add_assign(best);
                }
            }
        }
    }

    values.pop().unwrap_or_default()
}

fn eval_complex_selector<'a>(
    selector: &'a str,
    values: &mut [SelectorSpecificity],
    tasks: &mut Vec<SpecTask<'a>>,
) {
    let bytes = selector.as_bytes();
    let mut local = SelectorSpecificity::default();
    let mut nested_lists: Vec<&'a str> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b if b.is_ascii_whitespace() => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(selector, i),
            b'>' | b'+' | b'~' | b'|' | b'&' => i += 1,
            b'*' => {
                i += 1;
                if bytes.get(i) == Some(&b'|') {
                    i += 1;
                }
            }
            b'#' => {
                let end = ident_end(bytes, i + 1, bytes.len());
                if end > i + 1 {
                    local.ids = local.ids.saturating_add(1);
                }
                i = end.max(i + 1);
            }
            b'.' => {
                let end = ident_end(bytes, i + 1, bytes.len());
                if end > i + 1 {
                    local.classes = local.classes.saturating_add(1);
                }
                i = end.max(i + 1);
            }
            b'[' => {
                local.classes = local.classes.saturating_add(1);
                i = skip_bracketed(selector, i);
            }
            b':' => {
                i = scan_pseudo_specificity(selector, i, &mut local, &mut nested_lists);
            }
            b if is_ident_start_byte(b) => {
                let end = ident_end(bytes, i, bytes.len());
                if bytes.get(end) == Some(&b'|') {
                    // Namespace prefix (`svg|path`): do not count prefix itself.
                    i = end + 1;
                } else {
                    local.types = local.types.saturating_add(1);
                    i = end;
                }
            }
            _ => i = next_char_boundary(selector, i),
        }
    }

    if let Some(current) = values.last_mut() {
        current.add_assign(local);
    }

    for inner in nested_lists {
        let alts = split_selector_list(inner);
        if alts.is_empty() {
            continue;
        }
        tasks.push(SpecTask::ReduceMax(alts.len()));
        for alt in alts {
            tasks.push(SpecTask::PushZeroAndEval(alt));
        }
    }
}

fn scan_pseudo_specificity<'a>(
    selector: &'a str,
    start: usize,
    local: &mut SelectorSpecificity,
    nested_lists: &mut Vec<&'a str>,
) -> usize {
    let bytes = selector.as_bytes();
    let Some(pseudo) = pseudo_name(selector, start) else {
        return start + 1;
    };
    let raw_name = &selector[pseudo.name.clone()];
    let mut after = pseudo.name.end;
    let inner = if bytes.get(after) == Some(&b'(') {
        let end = skip_parens(selector, after);
        let content_end = if end > after + 1 && bytes.get(end - 1) == Some(&b')') {
            end - 1
        } else {
            end
        };
        let slice = &selector[after + 1..content_end];
        after = end;
        Some(slice)
    } else {
        None
    };

    let is_legacy_element =
        !pseudo.is_element && inner.is_none() && is_legacy_pseudo_element_name(raw_name);
    if pseudo.is_element || is_legacy_element {
        local.types = local.types.saturating_add(1);
        if pseudo.is_element && css_identifier_eq(raw_name, "slotted") {
            if let Some(arg) = inner {
                nested_lists.push(arg);
            }
        }
        return after;
    }

    if css_identifier_eq(raw_name, "where") {
        // `:where(...)` contributes (0, 0, 0).
        return after;
    }
    if css_identifier_eq(raw_name, "is")
        || css_identifier_eq(raw_name, "not")
        || css_identifier_eq(raw_name, "has")
    {
        if let Some(arg) = inner {
            nested_lists.push(arg);
        }
        return after;
    }

    local.classes = local.classes.saturating_add(1);
    if css_identifier_eq(raw_name, "host") || css_identifier_eq(raw_name, "host-context") {
        if let Some(arg) = inner {
            nested_lists.push(arg);
        }
    } else if css_identifier_eq(raw_name, "nth-child")
        || css_identifier_eq(raw_name, "nth-last-child")
    {
        if let Some(arg) = inner {
            if let Some(of_selector) = extract_nth_of_selector(arg) {
                nested_lists.push(of_selector);
            }
        }
    }
    after
}

/// Extract `S` from an `:nth-child(An+B of S)` argument slice, if present.
fn extract_nth_of_selector(arg: &str) -> Option<&str> {
    let bytes = arg.as_bytes();
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(arg, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(arg, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren_depth += 1;
                i += 1;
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
            b if paren_depth == 0
                && bracket_depth == 0
                && is_ident_start_byte(b)
                && (i == 0 || bytes[i - 1].is_ascii_whitespace()) =>
            {
                let end = ident_end(bytes, i, bytes.len());
                if css_identifier_eq(&arg[i..end], "of")
                    && bytes.get(end).is_some_and(u8::is_ascii_whitespace)
                {
                    let rest = arg[end..].trim();
                    return (!rest.is_empty()).then_some(rest);
                }
                i = end;
            }
            _ => i = next_char_boundary(arg, i),
        }
    }
    None
}

/// Wrap a single complex selector in `:where(...)` while preserving any
/// trailing pseudo-element outside `:where(...)` (per CSS Selectors Level 4,
/// pseudo-elements are invalid inside `:where()`).
pub(super) fn wrap_selector_in_where(selector: &str, out: &mut String) {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return;
    }
    let pseudo_pos = find_top_level_pseudo_element(trimmed);
    let (prefix, has_descendant_space, suffix) = match pseudo_pos {
        Some(pos) => {
            let raw_prefix = &trimmed[..pos];
            let has_space = raw_prefix
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_whitespace);
            (raw_prefix.trim_end(), has_space, &trimmed[pos..])
        }
        None => (trimmed, false, ""),
    };

    if prefix.is_empty() || contains_top_level_host_pseudo(prefix) {
        // Pure pseudo-element selectors (`::selection`, `::backdrop`) and
        // Shadow-DOM `:host` / `:host-context` selectors cannot be placed
        // inside `:where(...)` per CSS Selectors / Scoping specs.
        out.push_str(trimmed);
        return;
    }
    if prefix
        .as_bytes()
        .last()
        .is_some_and(|b| matches!(b, b'>' | b'+' | b'~'))
    {
        // Trailing combinator before a pseudo-element (`a > ::before`):
        // preserve combinator semantics via explicit universal target.
        out.push_str(":where(");
        out.push_str(prefix);
        out.push_str(" *)");
        out.push_str(suffix);
        return;
    }
    if has_descendant_space {
        // `div ::before` means `div *::before`, NOT `div::before`.
        out.push_str(":where(");
        out.push_str(prefix);
        out.push_str(" *)");
        out.push_str(suffix);
        return;
    }
    if is_already_single_where(prefix) {
        out.push_str(prefix);
        out.push_str(suffix);
        return;
    }

    out.push_str(":where(");
    out.push_str(prefix);
    out.push(')');
    out.push_str(suffix);
}

fn find_top_level_pseudo_element(selector: &str) -> Option<usize> {
    let bytes = selector.as_bytes();
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(selector, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(selector, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren_depth += 1;
                i += 1;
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
            b':' if paren_depth == 0 && bracket_depth == 0 => {
                if let Some(pseudo) = pseudo_name(selector, i) {
                    let raw = &selector[pseudo.name.clone()];
                    let has_paren = bytes.get(pseudo.name.end) == Some(&b'(');
                    if pseudo.is_element || (!has_paren && is_legacy_pseudo_element_name(raw)) {
                        return Some(i);
                    }
                    i = pseudo.name.end;
                } else {
                    i += 1;
                }
            }
            _ => i = next_char_boundary(selector, i),
        }
    }
    None
}

fn contains_top_level_host_pseudo(selector: &str) -> bool {
    let bytes = selector.as_bytes();
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(selector, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(selector, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren_depth += 1;
                i += 1;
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
            b':' if paren_depth == 0 && bracket_depth == 0 => {
                if let Some(pseudo) = pseudo_name(selector, i) {
                    let raw = &selector[pseudo.name.clone()];
                    if !pseudo.is_element
                        && (css_identifier_eq(raw, "host")
                            || css_identifier_eq(raw, "host-context"))
                    {
                        return true;
                    }
                    i = pseudo.name.end;
                } else {
                    i += 1;
                }
            }
            _ => i = next_char_boundary(selector, i),
        }
    }
    false
}

fn is_already_single_where(selector: &str) -> bool {
    let bytes = selector.as_bytes();
    if bytes.first() != Some(&b':') {
        return false;
    }
    let Some(pseudo) = pseudo_name(selector, 0) else {
        return false;
    };
    if pseudo.is_element
        || !css_identifier_eq(&selector[pseudo.name.clone()], "where")
        || bytes.get(pseudo.name.end) != Some(&b'(')
    {
        return false;
    }
    skip_parens(selector, pseudo.name.end) == bytes.len()
}

fn is_legacy_pseudo_element_name(name: &str) -> bool {
    css_identifier_eq(name, "before")
        || css_identifier_eq(name, "after")
        || css_identifier_eq(name, "first-line")
        || css_identifier_eq(name, "first-letter")
}

pub(super) fn skip_parens(source: &str, open_pos: usize) -> usize {
    let bytes = source.as_bytes();
    let mut i = open_pos + 1;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
            }
            _ => i = next_char_boundary(source, i),
        }
    }
    i
}

pub(super) fn skip_bracketed(source: &str, open_pos: usize) -> usize {
    let bytes = source.as_bytes();
    let mut i = open_pos + 1;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
            }
            _ => i = next_char_boundary(source, i),
        }
    }
    i
}
