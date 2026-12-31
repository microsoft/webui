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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ns {
    Html,
    Svg,
    Math,
}

#[derive(Clone, Copy)]
struct ParsedAttr<'a> {
    name: &'a str,
    value: Option<&'a str>,
}

/// Compact static client template HTML while preserving 100% HTML5 DOM parity.
#[must_use]
pub(crate) fn compact_client_html(html: &str) -> Cow<'_, str> {
    if !html.contains('<') {
        return Cow::Borrowed(html);
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut ns_stack: Vec<(&str, Ns)> = Vec::with_capacity(8);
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
        if i + 9 <= len
            && &bytes[i..i + 9] == b"<![CDATA["
            && ns_stack.last().is_some_and(|&(_, ns)| ns != Ns::Html)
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

        let parent_ns = ns_stack.last().map_or(Ns::Html, |&(_, ns)| ns);
        let child_ns = child_namespace(parent_ns, tag_name, &attrs);
        let in_foreign = parent_ns != Ns::Html || child_ns != Ns::Html;

        write_compacted_start_tag(&mut out, tag_name, &attrs, self_closing, in_foreign);
        i = next_i;

        let html_void = parent_ns == Ns::Html && is_void_element(tag_name);
        if !self_closing && !html_void {
            if parent_ns == Ns::Html && is_rawtext_or_rcdata(tag_name) {
                let end = find_rawtext_end(html, i, tag_name);
                out.push_str(&html[i..end]);
                i = end;
            } else if child_ns != parent_ns || parent_ns != Ns::Html {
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

fn pop_namespace(stack: &mut Vec<(&str, Ns)>, close_name: &str) {
    if let Some(pos) = stack
        .iter()
        .rposition(|&(name, _)| name.eq_ignore_ascii_case(close_name))
    {
        stack.truncate(pos);
    }
}

fn child_namespace(parent: Ns, tag: &str, attrs: &[ParsedAttr<'_>]) -> Ns {
    match parent {
        Ns::Html => {
            if tag.eq_ignore_ascii_case("svg") {
                Ns::Svg
            } else if tag.eq_ignore_ascii_case("math") {
                Ns::Math
            } else {
                Ns::Html
            }
        }
        Ns::Svg => {
            if tag.eq_ignore_ascii_case("foreignObject")
                || tag.eq_ignore_ascii_case("desc")
                || tag.eq_ignore_ascii_case("title")
            {
                Ns::Html
            } else {
                Ns::Svg
            }
        }
        Ns::Math => {
            let is_text_integration = tag.eq_ignore_ascii_case("mi")
                || tag.eq_ignore_ascii_case("mo")
                || tag.eq_ignore_ascii_case("mn")
                || tag.eq_ignore_ascii_case("ms")
                || tag.eq_ignore_ascii_case("mtext");
            let is_html_annotation = tag.eq_ignore_ascii_case("annotation-xml")
                && attrs.iter().any(|a| {
                    a.name.eq_ignore_ascii_case("encoding")
                        && a.value.is_some_and(|v| {
                            v.eq_ignore_ascii_case("text/html")
                                || v.eq_ignore_ascii_case("application/xhtml+xml")
                        })
                });
            if is_text_integration || is_html_annotation {
                Ns::Html
            } else {
                Ns::Math
            }
        }
    }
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
