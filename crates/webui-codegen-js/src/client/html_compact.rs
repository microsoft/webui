// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Safe WHATWG HTML5 compaction for build-time emitted client `h:` template strings.
//!
//! Performs deterministic, zero-regex, single-pass start-tag compaction:
//! - Omits quotes on WHATWG §13.2.5.37-safe non-empty attribute values (never
//!   unquoting values ending with `/` to avoid self-closing ambiguity).
//! - Omits `=""` on empty attribute values (DOM-identical per HTML5 §13.2.5.33).
//! - Omits redundant ` /` on HTML-namespace void tags (`<input ... />` -> `<input ...>`),
//!   preserving `/>` (or ` />` after an unquoted attr) on foreign `<svg>`/`<math>` tags.
//! - Copies comments, declarations, and HTML rawtext/RCDATA elements verbatim.

use std::borrow::Cow;

use webui_protocol::html_scan::is_void_element;

/// Initial markup namespace for a standalone template block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HtmlStartNs {
    Html,
    Svg,
    Math,
    /// Direct child context of a non-HTML MathML `<annotation-xml>` element,
    /// where WHATWG HTML5 §13.2.6 dispatches a direct `<svg>` start tag using
    /// HTML rules (entering `Svg`) while all other tags remain in MathML.
    MathAnnotationXml,
    MathTextIntegration,
    /// Block is mounted in multiple incompatible namespaces or an unknown
    /// foreign context; skip compaction conservatively.
    Ambiguous,
}

#[derive(Clone, Copy)]
struct ParsedAttr<'a> {
    name: &'a str,
    value: Option<&'a str>,
}

/// Compact static client template HTML (HTML namespace) while preserving 100% HTML5 DOM parity.
#[must_use]
pub fn compact_client_html(html: &str) -> Cow<'_, str> {
    compact_client_html_in_ns(html, HtmlStartNs::Html)
}

/// Compact static client template HTML starting in the given insertion namespace.
#[must_use]
pub(crate) fn compact_client_html_in_ns(html: &str, start_ns: HtmlStartNs) -> Cow<'_, str> {
    if start_ns == HtmlStartNs::Ambiguous || !html.contains('<') {
        return Cow::Borrowed(html);
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut ns_stack: Vec<(&str, HtmlStartNs)> = Vec::with_capacity(8);
    if start_ns != HtmlStartNs::Html {
        ns_stack.push(("", start_ns));
    }
    let mut i = 0usize;

    while i < len {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            out.push_str(&html[i..]);
            break;
        };
        if rel > 0 {
            out.push_str(&html[i..i + rel]);
            i += rel;
        }

        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            let end = find_comment_end(bytes, i + 4);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        let cur_ns = ns_stack.last().map_or(HtmlStartNs::Html, |&(_, ns)| ns);
        if i + 9 <= len
            && &bytes[i..i + 9] == b"<![CDATA["
            && matches!(
                cur_ns,
                HtmlStartNs::Svg | HtmlStartNs::Math | HtmlStartNs::MathAnnotationXml
            )
        {
            let end = find_cdata_end(bytes, i + 9);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if i + 1 < len && (bytes[i + 1] == b'!' || bytes[i + 1] == b'?') {
            let end = find_gt_end(bytes, i + 2);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if i + 1 < len && bytes[i + 1] == b'/' {
            let end = find_gt_end(bytes, i + 2);
            let close_name = extract_tag_name(html, i + 2, end);
            pop_namespace(&mut ns_stack, close_name);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }

        if i + 1 >= len || !bytes[i + 1].is_ascii_alphabetic() {
            out.push('<');
            i += 1;
            continue;
        }

        let Some((next_i, tag_name, self_closing, attrs)) = parse_start_tag(html, i) else {
            out.push('<');
            i += 1;
            continue;
        };

        let (child_ns, own_foreign) = classify_tag_namespace(cur_ns, tag_name, &attrs);
        write_compacted_start_tag(&mut out, tag_name, &attrs, self_closing, own_foreign);
        i = next_i;

        let html_void = !own_foreign && is_void_element(tag_name);
        if !self_closing && !html_void {
            if !own_foreign && is_rawtext_or_rcdata(tag_name) {
                let end = find_rawtext_end(html, i, tag_name);
                out.push_str(&html[i..end]);
                i = end;
            } else if child_ns != cur_ns
                || cur_ns != HtmlStartNs::Html
                || tag_name.eq_ignore_ascii_case("template")
            {
                ns_stack.push((tag_name, child_ns));
            }
        }
    }

    if out == html {
        Cow::Borrowed(html)
    } else {
        Cow::Owned(out)
    }
}

/// Compute the child insertion namespace for every pre-order light-DOM element
/// ordinal in `html` (`result[0]` is `start_ns` for the block root, `result[k]`
/// is the namespace of children inside the `k`-th numbered start tag).
///
/// Mirrors the template parser's ordinal numbering by leaving inert `<template>`
/// interiors unnumbered, and returns `None` when the markup has an unclosed
/// `<template>` or malformed start tag so callers fall back to `Ambiguous`.
#[must_use]
pub(crate) fn element_child_namespaces(
    html: &str,
    start_ns: HtmlStartNs,
) -> Option<Vec<HtmlStartNs>> {
    if start_ns == HtmlStartNs::Ambiguous {
        return None;
    }
    let mut elem_ns = vec![start_ns];
    if !html.contains('<') {
        return Some(elem_ns);
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    // Each stack frame is `(tag_name, child_namespace, is_html_inert_template)`.
    let mut ns_stack: Vec<(&str, HtmlStartNs, bool)> = Vec::with_capacity(8);
    if start_ns != HtmlStartNs::Html {
        ns_stack.push(("", start_ns, false));
    }
    let mut template_depth = 0usize;
    let mut i = 0usize;
    while i < len {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        i += rel;
        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            i = find_comment_end(bytes, i + 4);
            continue;
        }
        let cur_ns = ns_stack.last().map_or(HtmlStartNs::Html, |&(_, ns, _)| ns);
        if i + 9 <= len
            && &bytes[i..i + 9] == b"<![CDATA["
            && matches!(
                cur_ns,
                HtmlStartNs::Svg | HtmlStartNs::Math | HtmlStartNs::MathAnnotationXml
            )
        {
            i = find_cdata_end(bytes, i + 9);
            continue;
        }
        if i + 1 < len && (bytes[i + 1] == b'!' || bytes[i + 1] == b'?') {
            i = find_gt_end(bytes, i + 2);
            continue;
        }
        if i + 1 < len && bytes[i + 1] == b'/' {
            let end = find_gt_end(bytes, i + 2);
            let close_name = extract_tag_name(html, i + 2, end);
            if !close_name.is_empty() {
                pop_element_ns_frame(&mut ns_stack, close_name, &mut template_depth);
            }
            i = end;
            continue;
        }
        if i + 1 >= len || !bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let (next_i, tag_name, self_closing, attrs) = parse_start_tag(html, i)?;
        let (child_ns, own_foreign) = classify_tag_namespace(cur_ns, tag_name, &attrs);
        if template_depth == 0 {
            elem_ns.push(child_ns);
        }
        i = next_i;
        let html_void = !own_foreign && is_void_element(tag_name);
        let is_template = tag_name.eq_ignore_ascii_case("template");
        let is_html_template = !own_foreign && is_template;
        // HTML5 §13.2.5.40 ignores `/` on non-void HTML `<template />` start tags,
        // while foreign `<svg><template />` honors self-closing per §13.2.6.5.
        let effective_self_closing = self_closing && !is_html_template;
        if !effective_self_closing && !html_void {
            if !own_foreign && is_rawtext_or_rcdata(tag_name) {
                i = find_rawtext_end(html, i, tag_name);
            } else {
                if is_html_template {
                    template_depth += 1;
                }
                if is_template || child_ns != cur_ns || cur_ns != HtmlStartNs::Html {
                    ns_stack.push((tag_name, child_ns, is_html_template));
                }
            }
        }
    }
    (template_depth == 0).then_some(elem_ns)
}

/// Pop matching namespace frame per WHATWG HTML5 §13.2.6.4.18: non-`template`
/// end tags never cross an open HTML `<template>` scope barrier.
fn pop_element_ns_frame(
    ns_stack: &mut Vec<(&str, HtmlStartNs, bool)>,
    close_name: &str,
    template_depth: &mut usize,
) {
    let is_template_close = close_name.eq_ignore_ascii_case("template");
    let mut pos = None;
    for idx in (0..ns_stack.len()).rev() {
        let (name, _, is_html_tpl) = ns_stack[idx];
        if !name.is_empty() && name.eq_ignore_ascii_case(close_name) {
            pos = Some(idx);
            break;
        }
        if !is_template_close && is_html_tpl {
            break;
        }
    }
    if let Some(pos) = pos {
        for &(_, _, is_html_tpl) in &ns_stack[pos..] {
            if is_html_tpl {
                *template_depth -= 1;
            }
        }
        ns_stack.truncate(pos);
    }
}

fn find_comment_end(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i + 2 < len {
        if &bytes[i..i + 3] == b"-->" {
            return i + 3;
        }
        i += 1;
    }
    len
}

fn find_gt_end(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'>' {
            return i + 1;
        }
        i += 1;
    }
    len
}

fn extract_tag_name(html: &str, start: usize, end: usize) -> &str {
    let bytes = html.as_bytes();
    let mut cur = start;
    while cur < end && !bytes[cur].is_ascii_whitespace() && bytes[cur] != b'>' && bytes[cur] != b'/'
    {
        cur += 1;
    }
    &html[start..cur]
}

fn pop_namespace(stack: &mut Vec<(&str, HtmlStartNs)>, close_name: &str) {
    if close_name.is_empty() {
        return;
    }
    if let Some(pos) = stack
        .iter()
        .rposition(|&(name, _)| !name.is_empty() && name.eq_ignore_ascii_case(close_name))
    {
        stack.truncate(pos);
    }
}

/// Returns `(child_namespace, own_element_is_foreign)` per WHATWG HTML5 foreign
/// content rules (including MathML text integration points and entity-decoded
/// first `encoding` attribute on `<annotation-xml>`).
fn classify_tag_namespace(
    parent: HtmlStartNs,
    tag: &str,
    attrs: &[ParsedAttr<'_>],
) -> (HtmlStartNs, bool) {
    match parent {
        HtmlStartNs::Html | HtmlStartNs::Ambiguous => {
            if tag.eq_ignore_ascii_case("svg") {
                (HtmlStartNs::Svg, true)
            } else if tag.eq_ignore_ascii_case("math") {
                (HtmlStartNs::Math, true)
            } else {
                (HtmlStartNs::Html, false)
            }
        }
        HtmlStartNs::Svg => {
            if tag.eq_ignore_ascii_case("foreignObject")
                || tag.eq_ignore_ascii_case("desc")
                || tag.eq_ignore_ascii_case("title")
            {
                (HtmlStartNs::Html, true)
            } else {
                (HtmlStartNs::Svg, true)
            }
        }
        HtmlStartNs::Math | HtmlStartNs::MathAnnotationXml => {
            if parent == HtmlStartNs::MathAnnotationXml && tag.eq_ignore_ascii_case("svg") {
                return (HtmlStartNs::Svg, true);
            }
            let is_text_integration = tag.eq_ignore_ascii_case("mi")
                || tag.eq_ignore_ascii_case("mo")
                || tag.eq_ignore_ascii_case("mn")
                || tag.eq_ignore_ascii_case("ms")
                || tag.eq_ignore_ascii_case("mtext");
            if is_text_integration {
                (HtmlStartNs::MathTextIntegration, true)
            } else if tag.eq_ignore_ascii_case("annotation-xml") {
                if first_encoding_is_html(attrs) {
                    (HtmlStartNs::Html, true)
                } else {
                    (HtmlStartNs::MathAnnotationXml, true)
                }
            } else {
                (HtmlStartNs::Math, true)
            }
        }
        HtmlStartNs::MathTextIntegration => {
            if tag.eq_ignore_ascii_case("mglyph") || tag.eq_ignore_ascii_case("malignmark") {
                (HtmlStartNs::Math, true)
            } else if tag.eq_ignore_ascii_case("svg") {
                (HtmlStartNs::Svg, true)
            } else if tag.eq_ignore_ascii_case("math") {
                (HtmlStartNs::Math, true)
            } else {
                (HtmlStartNs::Html, false)
            }
        }
    }
}

/// HTML5 §13.2.5.33 first-attribute semantics + entity-aware `text/html` /
/// `application/xhtml+xml` matching for MathML `<annotation-xml encoding="...">`.
fn first_encoding_is_html(attrs: &[ParsedAttr<'_>]) -> bool {
    let Some(first) = attrs
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("encoding"))
    else {
        return false;
    };
    let Some(value) = first.value else {
        return false;
    };
    if !value.as_bytes().contains(&b'&') {
        return value.eq_ignore_ascii_case("text/html")
            || value.eq_ignore_ascii_case("application/xhtml+xml");
    }
    is_html_annotation_encoding_entities(value)
}

#[cold]
#[inline(never)]
fn is_html_annotation_encoding_entities(encoding: &str) -> bool {
    const MAX_LEN: usize = "application/xhtml+xml".len();
    let bytes = encoding.as_bytes();
    let mut decoded = [0u8; MAX_LEN];
    let mut out_len = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if out_len >= MAX_LEN {
            return false;
        }
        let byte = if bytes[i] == b'&' {
            let Some((ch, next)) = decode_ascii_encoding_ref(bytes, i) else {
                return false;
            };
            i = next;
            ch
        } else {
            let b = bytes[i];
            if !b.is_ascii() {
                return false;
            }
            i += 1;
            b
        };
        decoded[out_len] = byte.to_ascii_lowercase();
        out_len += 1;
    }

    let value = &decoded[..out_len];
    value == b"text/html" || value == b"application/xhtml+xml"
}

fn decode_ascii_encoding_ref(bytes: &[u8], start: usize) -> Option<(u8, usize)> {
    if bytes.get(start + 1) == Some(&b'#') {
        let (radix, mut cur) = match bytes.get(start + 2) {
            Some(b'x' | b'X') => (16u32, start + 3),
            _ => (10u32, start + 2),
        };
        let digit_start = cur;
        let mut code = 0u32;
        while let Some(&b) = bytes.get(cur) {
            let digit = match b {
                b'0'..=b'9' => u32::from(b - b'0'),
                b'a'..=b'f' if radix == 16 => u32::from(b - b'a' + 10),
                b'A'..=b'F' if radix == 16 => u32::from(b - b'A' + 10),
                _ => break,
            };
            code = code.saturating_mul(radix).saturating_add(digit);
            cur += 1;
        }
        if cur == digit_start || code == 0 || code > 0x7F {
            return None;
        }
        if bytes.get(cur) == Some(&b';') {
            cur += 1;
        }
        return Some((u8::try_from(code).ok()?, cur));
    }
    // HTML5 defines zero named character references for ASCII letters [a-zA-Z];
    // the only ASCII punctuation characters in `text/html` and
    // `application/xhtml+xml` are `/` (`&sol;`) and `+` (`&plus;`).
    if bytes[start..].starts_with(b"&sol;") {
        return Some((b'/', start + 5));
    }
    if bytes[start..].starts_with(b"&plus;") {
        return Some((b'+', start + 6));
    }
    None
}

fn is_rawtext_or_rcdata(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("script")
        || tag.eq_ignore_ascii_case("style")
        || tag.eq_ignore_ascii_case("textarea")
        || tag.eq_ignore_ascii_case("title")
        || tag.eq_ignore_ascii_case("xmp")
        || tag.eq_ignore_ascii_case("iframe")
        || tag.eq_ignore_ascii_case("noembed")
        || tag.eq_ignore_ascii_case("noframes")
        || tag.eq_ignore_ascii_case("noscript")
        || tag.eq_ignore_ascii_case("plaintext")
}

fn find_rawtext_end(html: &str, start: usize, tag: &str) -> usize {
    if tag.eq_ignore_ascii_case("plaintext") {
        return html.len();
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    let tlen = tag.len();
    let mut i = start;
    while i + 2 + tlen < len {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tlen].eq_ignore_ascii_case(tag.as_bytes())
        {
            let after = bytes[i + 2 + tlen];
            if after == b'>' || after == b'/' || after.is_ascii_whitespace() {
                return find_gt_end(bytes, i + 2 + tlen);
            }
        }
        i += 1;
    }
    len
}

fn parse_start_tag(html: &str, start: usize) -> Option<(usize, &str, bool, Vec<ParsedAttr<'_>>)> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let name_start = start + 1;
    let mut i = name_start;
    while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }
    let tag_name = &html[name_start..i];
    if tag_name.is_empty() {
        return None;
    }

    let mut attrs: Vec<ParsedAttr<'_>> = Vec::new();
    let mut self_closing = false;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return None;
        }
        if bytes[i] == b'>' {
            return Some((i + 1, tag_name, self_closing, attrs));
        }
        if bytes[i] == b'/' {
            if i + 1 < len && bytes[i + 1] == b'>' {
                self_closing = true;
                return Some((i + 2, tag_name, self_closing, attrs));
            }
            // Stray `/` inside start tag — bail out conservatively.
            return None;
        }

        let attr_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == attr_start {
            return None;
        }
        let attr_name = &html[attr_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                return None;
            }
            let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                let vs = i + 1;
                i += 1;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                if i >= len {
                    return None;
                }
                let slice = &html[vs..i];
                i += 1;
                slice
            } else {
                let vs = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                &html[vs..i]
            };
            attrs.push(ParsedAttr {
                name: attr_name,
                value: Some(val),
            });
        } else {
            attrs.push(ParsedAttr {
                name: attr_name,
                value: None,
            });
        }
    }
    None
}

/// WHATWG HTML5 §13.2.5.37 unquoted attribute value safety check.
///
/// Rejects empty values, trailing `/` (avoids self-closing ambiguity in foreign
/// tags and scanners), ASCII control/whitespace bytes, and the 6 forbidden
/// unquoted value characters (`"`, `'`, `=`, `<`, `>`, `` ` ``).
#[must_use]
pub(crate) fn is_safe_unquoted_html5_attr(val: &str) -> bool {
    if val.is_empty() || val.ends_with('/') {
        return false;
    }
    val.bytes().all(|b| {
        !b.is_ascii_control()
            && !matches!(
                b,
                b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'
            )
    })
}

fn write_compacted_start_tag(
    out: &mut String,
    tag_name: &str,
    attrs: &[ParsedAttr<'_>],
    self_closing: bool,
    in_foreign: bool,
) {
    out.push('<');
    out.push_str(tag_name);
    let mut last_unquoted = false;
    for attr in attrs {
        out.push(' ');
        out.push_str(attr.name);
        match attr.value {
            None => {
                last_unquoted = false;
            }
            Some("") => {
                // HTML5 §13.2.5.33: bare attribute name has value "".
                last_unquoted = false;
            }
            Some(val) if is_safe_unquoted_html5_attr(val) => {
                out.push('=');
                out.push_str(val);
                last_unquoted = true;
            }
            Some(val) => {
                if val.contains('"') && !val.contains('\'') {
                    out.push_str("='");
                    out.push_str(val);
                    out.push('\'');
                } else if val.contains('"') {
                    out.push_str("=\"");
                    for ch in val.chars() {
                        if ch == '"' {
                            out.push_str("&quot;");
                        } else {
                            out.push(ch);
                        }
                    }
                    out.push('"');
                } else {
                    out.push_str("=\"");
                    out.push_str(val);
                    out.push('"');
                }
                last_unquoted = false;
            }
        }
    }
    if self_closing {
        if !in_foreign && is_void_element(tag_name) {
            out.push('>');
        } else if last_unquoted {
            out.push_str(" />");
        } else {
            out.push_str("/>");
        }
    } else {
        out.push('>');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_safe_html5_attrs_empty_attrs_and_void_tags() {
        let input = r#"<div class="bench-row" data-empty="" aria-label="Hello world"><input type="hidden" name="id" /><a href="/">Home</a><a href="./search">Search</a></div>"#;
        let out = compact_client_html(input);
        assert_eq!(
            out,
            r#"<div class=bench-row data-empty aria-label="Hello world"><input type=hidden name=id><a href="/">Home</a><a href=./search>Search</a></div>"#
        );
    }

    #[test]
    fn preserves_svg_self_closing_and_rawtext_content() {
        let input = r#"<svg width="16" height="16" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true"><path d="M1 2" fill="none" /><use href="/icons.svg#mail"></use></svg><style>.a[x="1"]{color:red}</style>"#;
        let out = compact_client_html(input);
        assert_eq!(
            out,
            r#"<svg width=16 height=16 viewBox="0 0 20 20" fill=currentColor aria-hidden=true><path d="M1 2" fill=none /><use href=/icons.svg#mail></use></svg><style>.a[x="1"]{color:red}</style>"#
        );
    }

    #[test]
    fn handles_foreign_object_html_void_elements_and_query_urls() {
        let input = r#"<svg><foreignObject><input type="text" /></foreignObject><rect data-a="" /><a href="https://x.test/?a=1&b=2"></a></svg>"#;
        let out = compact_client_html(input);
        assert_eq!(
            out,
            r#"<svg><foreignObject><input type=text></foreignObject><rect data-a/><a href="https://x.test/?a=1&b=2"></a></svg>"#
        );
    }

    #[test]
    fn compaction_is_idempotent() {
        let samples = [
            r#"<button type="button" disabled="" class="a b" data-x="foo`bar" data-y="a<b" data-z="x=1">Ok</button>"#,
            r#"<svg viewBox="0 0 24 24"><path d="M0 0" /></svg>"#,
            r#"<textarea>a="1" <div class="foo"></textarea>"#,
            r#"<!-- <div class="commented"> --><div class="live"></div>"#,
        ];
        for s in samples {
            let once = compact_client_html(s);
            let twice = compact_client_html(&once);
            assert_eq!(once, twice, "compaction must be idempotent for: {s}");
        }
    }

    #[test]
    fn preserves_foreign_cdata_and_escapes_mixed_quote_unquoted_attrs() {
        let svg_cdata = r#"<svg><style><![CDATA[.a > .b {} /* </svg> <rect width="10" /> */]]></style><input type="text" /><rect width="5" /></svg>"#;
        assert_eq!(
            compact_client_html(svg_cdata),
            r#"<svg><style><![CDATA[.a > .b {} /* </svg> <rect width="10" /> */]]></style><input type=text /><rect width=5 /></svg>"#
        );
        let mixed = r#"<div data-x=a"b'c class="ok"></div>"#;
        assert_eq!(
            compact_client_html(mixed),
            r#"<div data-x="a&quot;b'c" class=ok></div>"#
        );
    }

    #[test]
    fn handles_entity_encoded_mathml_annotation_and_standalone_foreign_blocks() {
        // Entity-encoded MathML HTML integration point must treat `<style>` as HTML rawtext.
        let encoded_ann = r#"<math><annotation-xml encoding="text&#47;html"><style>.x::before{content:'<i class="x">'}</style></annotation-xml></math>"#;
        assert_eq!(
            compact_client_html(encoded_ann),
            r#"<math><annotation-xml encoding=text&#47;html><style>.x::before{content:'<i class="x">'}</style></annotation-xml></math>"#
        );
        let sol_ann = r#"<math><annotation-xml encoding="application&sol;xhtml&plus;xml"><style>.a{content:'<b class="y">'}</style></annotation-xml></math>"#;
        assert_eq!(
            compact_client_html(sol_ann),
            r#"<math><annotation-xml encoding=application&sol;xhtml&plus;xml><style>.a{content:'<b class="y">'}</style></annotation-xml></math>"#
        );
        // Duplicate `encoding` attrs follow HTML5 first-attribute semantics (stays MathML).
        let dup_ann = r#"<math><annotation-xml encoding="application/xml" encoding="text/html"><input data-x="a" /><marker /></annotation-xml></math>"#;
        assert_eq!(
            compact_client_html(dup_ann),
            r#"<math><annotation-xml encoding=application/xml encoding=text/html><input data-x=a /><marker/></annotation-xml></math>"#
        );
        // Standalone foreign-content block preserves self-closing `/>` on HTML void tag names.
        assert_eq!(
            compact_client_html_in_ns(r#"<input data-x="a" /><marker />"#, HtmlStartNs::Math),
            r#"<input data-x=a /><marker/>"#
        );
        // Ambiguous insertion context leaves markup untouched.
        assert_eq!(
            compact_client_html_in_ns(r#"<input data-x="a" /><marker />"#, HtmlStartNs::Ambiguous),
            r#"<input data-x="a" /><marker />"#
        );
        // Non-HTML `<annotation-xml>` transitions a direct `<svg>` child to `Svg` (both inline
        // and for standalone child blocks starting in `MathAnnotationXml`), while non-`svg`
        // children keep foreign MathML self-closing semantics.
        let ann_svg = r#"<math><annotation-xml encoding="application/xml"><svg><foreignObject><style>.x::before{content:'<i class="y">'}</style></foreignObject></svg></annotation-xml></math>"#;
        assert_eq!(
            compact_client_html(ann_svg),
            r#"<math><annotation-xml encoding=application/xml><svg><foreignObject><style>.x::before{content:'<i class="y">'}</style></foreignObject></svg></annotation-xml></math>"#
        );
        assert_eq!(
            compact_client_html_in_ns(
                r#"<svg><foreignObject><style>.x::before{content:'<i class="y">'}</style></foreignObject></svg>"#,
                HtmlStartNs::MathAnnotationXml,
            ),
            r#"<svg><foreignObject><style>.x::before{content:'<i class="y">'}</style></foreignObject></svg>"#
        );
        assert_eq!(
            compact_client_html_in_ns(
                r#"<input data-x="a" /><marker />"#,
                HtmlStartNs::MathAnnotationXml,
            ),
            r#"<input data-x=a /><marker/>"#
        );
        // Inert `<template>` interiors are unnumbered in `element_child_namespaces` so ordinals
        // after `<template>` align with `block.layout` (and unclosed `<template>` returns `None`).
        assert_eq!(
            element_child_namespaces(
                r#"<template><svg><path/></svg></template><div></div><svg></svg>"#,
                HtmlStartNs::Html,
            ),
            Some(vec![
                HtmlStartNs::Html,
                HtmlStartNs::Html,
                HtmlStartNs::Html,
                HtmlStartNs::Svg,
            ])
        );
        assert_eq!(
            element_child_namespaces(
                r#"<template><svg><path/></template><div></div>"#,
                HtmlStartNs::Html
            ),
            Some(vec![
                HtmlStartNs::Html,
                HtmlStartNs::Html,
                HtmlStartNs::Html
            ])
        );
        assert_eq!(
            element_child_namespaces(r#"<template><svg></svg>"#, HtmlStartNs::Html),
            None
        );
        // Foreign `<svg><template>` is an SVG element whose children remain live DOM,
        // and closing a foreign `</template>` inside an outer HTML `<template>` must
        // not prematurely close the outer inert HTML `<template>`.
        assert_eq!(
            element_child_namespaces(
                r#"<svg><template><rect/></template><circle/></svg>"#,
                HtmlStartNs::Html,
            ),
            Some(vec![
                HtmlStartNs::Html,
                HtmlStartNs::Svg,
                HtmlStartNs::Svg,
                HtmlStartNs::Svg,
                HtmlStartNs::Svg,
            ])
        );
        assert_eq!(
            element_child_namespaces(
                r#"<template><svg><template><path/></template></svg></template><div></div>"#,
                HtmlStartNs::Html,
            ),
            Some(vec![
                HtmlStartNs::Html,
                HtmlStartNs::Html,
                HtmlStartNs::Html,
            ])
        );
        // Non-template end tags cannot close ancestors across an open HTML `<template>` barrier,
        // and HTML `<template />` ignores `/` (leaving an unclosed template) while foreign
        // `<svg><template />` honors self-closing.
        assert_eq!(
            element_child_namespaces(
                r#"<svg><foreignObject><template><p></p></foreignObject><circle/></svg>"#,
                HtmlStartNs::Html,
            ),
            None
        );
        assert_eq!(
            element_child_namespaces(r#"<template /><div></div>"#, HtmlStartNs::Html),
            None
        );
        assert_eq!(
            element_child_namespaces(r#"<svg><template /><circle/></svg>"#, HtmlStartNs::Html,),
            Some(vec![
                HtmlStartNs::Html,
                HtmlStartNs::Svg,
                HtmlStartNs::Svg,
                HtmlStartNs::Svg,
            ])
        );
    }
}

fn find_cdata_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i + 2 < bytes.len() {
        if bytes[i] == b']' && bytes[i + 1] == b']' && bytes[i + 2] == b'>' {
            return i + 3;
        }
        i += 1;
    }
    bytes.len()
}
