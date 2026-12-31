// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative static DOM layout reconstruction and HTML scanners for AOT client
//! codegen unrolled slot walks.

/// Static element tree reconstructed iteratively from `CompiledSSRLayout`.
#[derive(Debug, Clone)]
pub(crate) struct LayoutTree {
    /// For element index `i` (`1..len`), its parent element index (`0` = root).
    pub(crate) parent_of: Vec<usize>,
    /// For element index `i` (`1..len`), its previous element sibling index (`0` = first child).
    pub(crate) prev_sib_of: Vec<usize>,
}

impl LayoutTree {
    /// Reconstruct parent/sibling relationships iteratively from `l`.
    #[must_use]
    pub(crate) fn from_ssr_layout(layout: &[usize]) -> Option<Self> {
        if layout.is_empty() {
            return None;
        }
        let n = layout.len();
        let mut parent_of = vec![0usize; n];
        let mut prev_sib_of = vec![0usize; n];
        let mut last_child_of = vec![0usize; n];
        // Stack frames: (parent_idx, remaining_direct_children).
        let mut stack: Vec<(usize, usize)> = Vec::with_capacity(16);
        let root_children = layout[0] >> 1;
        if root_children > 0 {
            stack.push((0, root_children));
        }

        for (idx, &shape) in layout.iter().enumerate().skip(1) {
            let (parent_idx, rem) = stack.last_mut()?;
            let p = *parent_idx;
            *rem -= 1;
            if *rem == 0 {
                stack.pop();
            }
            parent_of[idx] = p;
            prev_sib_of[idx] = last_child_of[p];
            last_child_of[p] = idx;
            let child_count = shape >> 1;
            if child_count > 0 {
                stack.push((idx, child_count));
            }
        }

        if !stack.is_empty() {
            return None;
        }

        Some(Self {
            parent_of,
            prev_sib_of,
        })
    }
}

/// Deterministic ASCII check: whether `html` may contain a custom element (`-` in tag
/// name) or a customized built-in (`is=` attribute).
#[must_use]
pub(crate) fn html_may_have_custom_elements(html: &str) -> bool {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let start = i + 1;
        if start >= len || bytes[start] == b'/' || bytes[start] == b'!' || bytes[start] == b'?' {
            i += 1;
            continue;
        }
        let mut name_end = start;
        let mut has_dash = false;
        while name_end < len
            && !bytes[name_end].is_ascii_whitespace()
            && bytes[name_end] != b'>'
            && bytes[name_end] != b'/'
        {
            if bytes[name_end] == b'-' {
                has_dash = true;
            }
            name_end += 1;
        }
        if has_dash {
            return true;
        }
        let mut cursor = name_end;
        let mut quote: Option<u8> = None;
        while cursor < len {
            let b = bytes[cursor];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                cursor += 1;
                continue;
            }
            if b == b'"' || b == b'\'' {
                quote = Some(b);
                cursor += 1;
                continue;
            }
            if b == b'>' {
                cursor += 1;
                break;
            }
            if cursor > name_end
                && bytes[cursor - 1].is_ascii_whitespace()
                && cursor + 2 <= len
                && bytes[cursor].eq_ignore_ascii_case(&b'i')
                && bytes[cursor + 1].eq_ignore_ascii_case(&b's')
                && (cursor + 2 == len
                    || bytes[cursor + 2] == b'='
                    || bytes[cursor + 2].is_ascii_whitespace()
                    || bytes[cursor + 2] == b'>'
                    || bytes[cursor + 2] == b'/')
            {
                return true;
            }
            cursor += 1;
        }
        i = cursor;
    }
    false
}

use webui_protocol::html_scan::is_void_element as is_html_void_tag;

fn is_p_auto_closing_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "search"
            | "section"
            | "table"
            | "ul"
    )
}

fn auto_close_class(tag: &str) -> u8 {
    if tag.eq_ignore_ascii_case("a") {
        1
    } else if tag.eq_ignore_ascii_case("button") {
        2
    } else if tag.eq_ignore_ascii_case("li") {
        3
    } else if tag.eq_ignore_ascii_case("dd") || tag.eq_ignore_ascii_case("dt") {
        4
    } else if tag.len() == 2
        && tag.as_bytes()[0].eq_ignore_ascii_case(&b'h')
        && matches!(tag.as_bytes()[1], b'1'..=b'6')
    {
        5
    } else if tag.eq_ignore_ascii_case("form") {
        6
    } else if tag.eq_ignore_ascii_case("nobr") {
        7
    } else {
        0
    }
}

/// Deterministic ASCII check: whether `html` parses into the exact element tree
/// described by `layout` without HTML parser foster-parenting, auto-closing,
/// self-closing non-void ambiguity, or foreign namespaces.
#[must_use]
pub(crate) fn can_unroll_mount_html(html: &str, layout: &[usize]) -> bool {
    if layout.len() <= 1 {
        return true;
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut start_tags = 0usize;
    let mut open_tags: Vec<(&str, u8)> = Vec::new();
    let mut open_mask: u8 = 0;
    let mut open_p_depth: usize = 0;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            i += 4;
            while i + 2 < len && &bytes[i..i + 3] != b"-->" {
                i += 1;
            }
            i = (i + 3).min(len);
            continue;
        }
        if i + 1 < len && bytes[i + 1] == b'/' {
            let start = i + 2;
            let mut end = start;
            while end < len && !bytes[end].is_ascii_whitespace() && bytes[end] != b'>' {
                end += 1;
            }
            let close_tag = &html[start..end];
            if let Some(pos) = open_tags
                .iter()
                .rposition(|(name, _)| name.eq_ignore_ascii_case(close_tag))
            {
                for (name, cls) in open_tags.drain(pos..) {
                    if cls != 0 {
                        open_mask &= !(1u8 << cls);
                    }
                    if name.eq_ignore_ascii_case("p") {
                        open_p_depth = open_p_depth.saturating_sub(1);
                    }
                }
            }
            while end < len && bytes[end] != b'>' {
                end += 1;
            }
            i = (end + 1).min(len);
            continue;
        }
        let start = i + 1;
        if start >= len || !bytes[start].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut end = start;
        while end < len
            && !bytes[end].is_ascii_whitespace()
            && bytes[end] != b'>'
            && bytes[end] != b'/'
        {
            end += 1;
        }
        let tag = &html[start..end];
        if tag.eq_ignore_ascii_case("svg")
            || tag.eq_ignore_ascii_case("math")
            || tag.eq_ignore_ascii_case("template")
            || tag.eq_ignore_ascii_case("noscript")
            || tag.eq_ignore_ascii_case("script")
            || tag.eq_ignore_ascii_case("style")
            || tag.eq_ignore_ascii_case("textarea")
            || tag.eq_ignore_ascii_case("title")
            || tag.eq_ignore_ascii_case("table")
            || tag.eq_ignore_ascii_case("select")
            || tag.eq_ignore_ascii_case("optgroup")
            || tag.eq_ignore_ascii_case("option")
            || tag.eq_ignore_ascii_case("colgroup")
            || tag.eq_ignore_ascii_case("rb")
            || tag.eq_ignore_ascii_case("rt")
            || tag.eq_ignore_ascii_case("rtc")
            || tag.eq_ignore_ascii_case("rp")
            || tag.eq_ignore_ascii_case("outlet")
        {
            return false;
        }
        if open_p_depth > 0 && is_p_auto_closing_tag(tag) {
            return false;
        }
        let cls = auto_close_class(tag);
        if cls != 0 && (open_mask & (1u8 << cls)) != 0 {
            return false;
        }
        start_tags += 1;
        let mut cursor = end;
        let mut quote: Option<u8> = None;
        let mut last_non_ws = 0u8;
        while cursor < len {
            let b = bytes[cursor];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
                last_non_ws = b;
            } else if b == b'>' {
                if last_non_ws == b'/' && !is_html_void_tag(tag) {
                    return false;
                }
                cursor += 1;
                break;
            } else if !b.is_ascii_whitespace() {
                last_non_ws = b;
            }
            cursor += 1;
        }
        if !is_html_void_tag(tag) {
            if cls != 0 {
                open_mask |= 1u8 << cls;
            }
            if tag.eq_ignore_ascii_case("p") {
                open_p_depth += 1;
            }
            open_tags.push((tag, cls));
        }
        i = cursor;
    }
    start_tags == layout.len() - 1
}

fn is_disallowed_empty_scan_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "svg"
            | "math"
            | "template"
            | "noscript"
            | "script"
            | "style"
            | "textarea"
            | "title"
            | "select"
            | "optgroup"
            | "option"
            | "colgroup"
            | "rb"
            | "rt"
            | "rtc"
            | "rp"
            | "outlet"
            | "iframe"
            | "xmp"
            | "plaintext"
    )
}

fn is_explicit_table_child(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "thead" | "tbody" | "tfoot" | "caption"
    )
}

fn scan_start_tag_attrs(bytes: &[u8], start: usize) -> Option<(usize, bool, bool)> {
    let len = bytes.len();
    let mut cursor = start;
    let mut quote: Option<u8> = None;
    let mut last_non_ws = 0u8;
    let mut has_is = false;
    while cursor < len {
        let b = bytes[cursor];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            cursor += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            last_non_ws = b;
        } else if b == b'>' {
            return Some((cursor + 1, last_non_ws == b'/', has_is));
        } else {
            if cursor > start
                && bytes[cursor - 1].is_ascii_whitespace()
                && cursor + 2 <= len
                && bytes[cursor].eq_ignore_ascii_case(&b'i')
                && bytes[cursor + 1].eq_ignore_ascii_case(&b's')
                && (cursor + 2 == len
                    || bytes[cursor + 2] == b'='
                    || bytes[cursor + 2].is_ascii_whitespace()
                    || bytes[cursor + 2] == b'>'
                    || bytes[cursor + 2] == b'/')
            {
                has_is = true;
            }
            if !b.is_ascii_whitespace() {
                last_non_ws = b;
            }
        }
        cursor += 1;
    }
    None
}

struct EmptyScanFrame<'a> {
    slot: usize,
    tag: &'a str,
    cls: u8,
    has_content: bool,
    eligible: bool,
}

/// Deterministically identify pre-order element indices `1..layout.len()` in `html`
/// that are guaranteed to parse with exact 1:1 layout alignment and zero child nodes
/// (no elements, no text/whitespace, no comments, and not a custom element or `<table>`).
#[must_use]
pub(crate) fn scan_empty_elements(html: &str, layout: &[usize]) -> Option<Vec<bool>> {
    if layout.len() <= 1 {
        return None;
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut is_empty = vec![false; layout.len()];
    let mut stack: Vec<EmptyScanFrame<'_>> = Vec::with_capacity(16);
    let mut open_mask: u8 = 0;
    let mut open_p_depth: usize = 0;
    let mut slot_count = 0usize;
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            if let Some(top) = stack.last_mut() {
                top.has_content = true;
            }
            continue;
        }
        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            if let Some(top) = stack.last_mut() {
                top.has_content = true;
            }
            i += 4;
            while i + 2 < len && &bytes[i..i + 3] != b"-->" {
                i += 1;
            }
            i = (i + 3).min(len);
            continue;
        }
        if i + 1 >= len || bytes[i + 1] == b'!' || bytes[i + 1] == b'?' {
            return None;
        }
        if bytes[i + 1] == b'/' {
            let start = i + 2;
            let mut end = start;
            while end < len && !bytes[end].is_ascii_whitespace() && bytes[end] != b'>' {
                end += 1;
            }
            let close_tag = &html[start..end];
            let frame = stack.pop()?;
            if !frame.tag.eq_ignore_ascii_case(close_tag) {
                return None;
            }
            if frame.cls != 0 {
                open_mask &= !(1u8 << frame.cls);
            }
            if frame.tag.eq_ignore_ascii_case("p") {
                open_p_depth = open_p_depth.saturating_sub(1);
            }
            if !frame.has_content && frame.eligible {
                is_empty[frame.slot] = true;
            }
            while end < len && bytes[end] != b'>' {
                end += 1;
            }
            if end >= len {
                return None;
            }
            i = end + 1;
            continue;
        }
        let start = i + 1;
        if !bytes[start].is_ascii_alphabetic() {
            return None;
        }
        let mut end = start;
        while end < len
            && !bytes[end].is_ascii_whitespace()
            && bytes[end] != b'>'
            && bytes[end] != b'/'
        {
            end += 1;
        }
        let tag = &html[start..end];
        if is_disallowed_empty_scan_tag(tag) {
            return None;
        }
        if let Some(parent) = stack.last_mut() {
            if parent.tag.eq_ignore_ascii_case("table") && !is_explicit_table_child(tag) {
                return None;
            }
            parent.has_content = true;
        }
        if open_p_depth > 0 && is_p_auto_closing_tag(tag) {
            return None;
        }
        let cls = auto_close_class(tag);
        if cls != 0 && (open_mask & (1u8 << cls)) != 0 {
            return None;
        }
        let (next_i, self_closing, has_is) = scan_start_tag_attrs(bytes, end)?;
        let is_void = is_html_void_tag(tag);
        if self_closing && !is_void {
            return None;
        }
        slot_count += 1;
        if slot_count >= layout.len() {
            return None;
        }
        if !is_void {
            if cls != 0 {
                open_mask |= 1u8 << cls;
            }
            if tag.eq_ignore_ascii_case("p") {
                open_p_depth += 1;
            }
            let eligible = !tag.contains('-') && !has_is && !tag.eq_ignore_ascii_case("table");
            stack.push(EmptyScanFrame {
                slot: slot_count,
                tag,
                cls,
                has_content: false,
                eligible,
            });
        }
        i = next_i;
    }

    if !stack.is_empty() || slot_count != layout.len() - 1 {
        return None;
    }
    Some(is_empty)
}

/// Identify pre-order element ordinals `1..layout.len()` in `html` that are custom
/// elements (`-` in tag name) or customized built-ins (`is=` attribute).
///
/// Returns `None` conservatively if `html` uses tags that can diverge from 1:1
/// pre-order start-tag counting (e.g., `<template>` or auto-closing tables).
#[must_use]
pub(crate) fn scan_custom_element_ordinals(html: &str, layout: &[usize]) -> Option<Vec<bool>> {
    if layout.len() <= 1 {
        return Some(vec![false; layout.len()]);
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut is_ce = vec![false; layout.len()];
    let mut slot = 0usize;
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            i += 4;
            while i + 2 < len && &bytes[i..i + 3] != b"-->" {
                i += 1;
            }
            i = (i + 3).min(len);
            continue;
        }
        if i + 1 >= len || bytes[i + 1] == b'/' || bytes[i + 1] == b'!' || bytes[i + 1] == b'?' {
            while i < len && bytes[i] != b'>' {
                i += 1;
            }
            i = (i + 1).min(len);
            continue;
        }
        let start = i + 1;
        if !bytes[start].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut end = start;
        while end < len
            && !bytes[end].is_ascii_whitespace()
            && bytes[end] != b'>'
            && bytes[end] != b'/'
        {
            end += 1;
        }
        let tag = &html[start..end];
        if tag.eq_ignore_ascii_case("template")
            || tag.eq_ignore_ascii_case("table")
            || tag.eq_ignore_ascii_case("script")
            || tag.eq_ignore_ascii_case("style")
            || tag.eq_ignore_ascii_case("textarea")
            || tag.eq_ignore_ascii_case("title")
            || tag.eq_ignore_ascii_case("noscript")
        {
            return None;
        }
        let (next_i, _, has_is) = scan_start_tag_attrs(bytes, end)?;
        slot += 1;
        if slot >= layout.len() {
            return None;
        }
        if tag.contains('-') || has_is {
            is_ce[slot] = true;
        }
        i = next_i;
    }

    (slot == layout.len() - 1).then_some(is_ce)
}
