// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-copy HTML scanner and mini DOM-like walker.
//!
//! This module intentionally does not build a DOM tree. It exposes borrowed
//! element/comment/text ranges so callers get a clean traversal API without
//! giving up the single-pass scanner performance.
//! It is not a browser-conformance parser; semantic validation in `HtmlParser`
//! rejects malformed input for WebUI's build-time template subset.

use std::ops::Range;

/// HTML attribute parsed from an opening tag.
#[derive(Debug, Clone)]
pub(crate) struct Attr<'a> {
    pub name: &'a str,
    pub value: Option<&'a str>,
    pub raw: &'a str,
    pub raw_range: Range<usize>,
}

/// Iterator over attributes in an opening tag.
#[derive(Debug, Clone)]
pub(crate) struct Attrs<'a> {
    input: &'a str,
    cursor: usize,
    attrs_end: usize,
}

/// HTML tag parsed from the start of a source slice.
#[derive(Debug)]
pub(crate) struct Tag<'a> {
    source: &'a str,
    pub name: &'a str,
    attrs_start: usize,
    attrs_end: usize,
    pub close: usize,
    pub self_closing: bool,
    pub closing: bool,
}

impl<'a> Tag<'a> {
    #[inline]
    pub(crate) fn raw_attrs(&self) -> &'a str {
        &self.source[self.attrs_start..self.attrs_end]
    }

    #[inline]
    pub(crate) fn attrs(&self) -> Attrs<'a> {
        Attrs {
            input: self.source,
            cursor: self.attrs_start,
            attrs_end: self.attrs_end,
        }
    }

    #[inline]
    pub(crate) fn attr(&self, name: &str) -> Option<&'a str> {
        self.attrs()
            .find(|attr| attr.name == name)
            .and_then(|attr| attr.value)
    }

    #[inline]
    pub(crate) fn has_attr(&self, name: &str) -> bool {
        self.attrs().any(|attr| attr.name == name)
    }
}

/// A parsed element event with source ranges for its opening tag, body, and
/// optional closing tag.
#[derive(Debug)]
pub(crate) struct Element<'a> {
    pub(crate) source: &'a str,
    pub(crate) start: usize,
    pub(crate) tag: Tag<'a>,
    pub(crate) content_start: usize,
    pub(crate) content_end: usize,
    pub(crate) close_end: usize,
}

impl<'a> Element<'a> {
    #[inline]
    pub(crate) fn source(&self) -> &'a str {
        self.source
    }

    #[inline]
    pub(crate) fn name(&self) -> &'a str {
        self.tag.name
    }

    #[inline]
    pub(crate) fn attrs(&self) -> Attrs<'a> {
        self.tag.attrs()
    }

    #[inline]
    pub(crate) fn attr(&self, name: &str) -> Option<&'a str> {
        self.tag.attr(name)
    }

    #[inline]
    pub(crate) fn has_attr(&self, name: &str) -> bool {
        self.tag.has_attr(name)
    }

    #[inline]
    pub(crate) fn opening(&self) -> &'a str {
        &self.source[self.start..self.content_start]
    }

    #[inline]
    pub(crate) fn self_closing(&self) -> bool {
        self.tag.self_closing
    }

    #[inline]
    pub(crate) fn inner(&self) -> Range<usize> {
        self.content_start..self.content_end
    }

    #[inline]
    pub(crate) fn content_end(&self) -> usize {
        self.content_end
    }

    #[inline]
    pub(crate) fn close_end(&self) -> usize {
        self.close_end
    }

    #[inline]
    pub(crate) fn is_void(&self) -> bool {
        is_void_element(self.tag.name)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn children(&self) -> Walker<'a> {
        Walker::new_range(self.source, self.content_start, self.content_end)
    }
}

/// Streaming HTML event.
#[derive(Debug)]
pub(crate) enum Event<'a> {
    Text(&'a str),
    Comment(Range<usize>),
    Declaration(Range<usize>),
    ClosingTag(Range<usize>),
    Element(Element<'a>),
}

/// Iterative scanner over a source range.
#[derive(Debug)]
pub(crate) struct Walker<'a> {
    source: &'a str,
    cursor: usize,
    end: usize,
    namespace: crate::plugin::webui::MarkupNamespace,
}

impl<'a> Walker<'a> {
    #[cfg(test)]
    pub(crate) fn new(source: &'a str) -> Self {
        Self::new_range(source, 0, source.len())
    }

    #[inline]
    pub(crate) fn new_range(source: &'a str, start: usize, end: usize) -> Self {
        Self::new_range_in_namespace(
            source,
            start,
            end,
            crate::plugin::webui::MarkupNamespace::Html,
        )
    }

    #[inline]
    pub(crate) fn new_range_in_namespace(
        source: &'a str,
        start: usize,
        end: usize,
        namespace: crate::plugin::webui::MarkupNamespace,
    ) -> Self {
        Self {
            source,
            cursor: start,
            end,
            namespace,
        }
    }
}

impl<'a> Iterator for Walker<'a> {
    type Item = Event<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor < self.end {
            let start = self.cursor;
            let remaining = &self.source[start..self.end];

            if remaining.starts_with("<!--") {
                let close = find_comment_close(remaining).unwrap_or(remaining.len());
                self.cursor += close;
                return Some(Event::Comment(start..start + close));
            }

            if !self.namespace.is_html_context() && remaining.starts_with("<![CDATA[") {
                let close = webui_protocol::html_scan::find_cdata_end(remaining.as_bytes(), 9);
                self.cursor += close;
                return Some(Event::Declaration(start..start + close));
            }

            if remaining.starts_with("<!") {
                let close = find_declaration_close(remaining).unwrap_or(remaining.len());
                self.cursor += close;
                return Some(Event::Declaration(start..start + close));
            }

            if remaining.starts_with('<') {
                if let Some(tag) = parse_tag(remaining) {
                    if tag.closing {
                        self.cursor += tag.close + 1;
                        return Some(Event::ClosingTag(start..start + tag.close + 1));
                    }

                    let content_start = start + tag.close + 1;
                    let is_html = self.namespace.is_html_context();
                    let (content_end, close_end) = if tag.self_closing
                        || (is_html && is_void_element(tag.name))
                    {
                        (content_start, content_start)
                    } else if is_html && is_raw_text_element(tag.name) {
                        if tag.name.eq_ignore_ascii_case("plaintext") {
                            (self.end, self.end)
                        } else if let Some((close_start, close_end)) =
                            find_raw_text_tag_bounds(remaining, tag.name, tag.close + 1)
                        {
                            (start + close_start, start + close_end)
                        } else {
                            (self.end, self.end)
                        }
                    } else {
                        let child_ns =
                            if matches!(tag.name, "if" | "for" | "outlet" | "boundary" | "route") {
                                self.namespace
                            } else {
                                self.namespace.child_for_element(
                                    tag.name,
                                    tag.attrs().map(|attr| (attr.name, attr.value)),
                                )
                            };
                        if let Some((close_start, close_end)) = find_matching_end_in_namespace(
                            remaining,
                            tag.name,
                            tag.close + 1,
                            child_ns,
                        ) {
                            (start + close_start, start + close_end)
                        } else {
                            (self.end, self.end)
                        }
                    };

                    self.cursor = close_end.max(content_start);
                    return Some(Event::Element(Element {
                        source: self.source,
                        start,
                        tag,
                        content_start,
                        content_end,
                        close_end,
                    }));
                }
            }

            let next = remaining.find('<').unwrap_or(remaining.len());
            let text_end = if next == 0 {
                remaining.chars().next()?.len_utf8()
            } else {
                next
            };

            self.cursor += text_end;
            return Some(Event::Text(&remaining[..text_end]));
        }

        None
    }
}

/// Returns the first non-comment content after leading whitespace and HTML
/// comments, together with its byte offset in the source.
#[inline]
pub(crate) fn leading_content(source: &str) -> (&str, usize) {
    let mut offset = 0usize;
    loop {
        let remaining = &source[offset..];
        let trimmed = remaining.trim_start();
        offset += remaining.len() - trimmed.len();

        if !trimmed.starts_with("<!--") {
            return (trimmed, offset);
        }

        let Some(comment_end) = find_comment_close(trimmed) else {
            return (trimmed, offset);
        };
        offset += comment_end;
    }
}

/// Return the byte index of the `>` that closes an HTML tag, ignoring quoted
/// attribute values. Returns `None` if the tag is unterminated.
#[inline]
pub(crate) fn find_tag_close(input: &str) -> Option<usize> {
    webui_protocol::html_scan::find_tag_close(input.as_bytes(), 0)
}

/// Parse the first tag in `input`.
#[inline]
pub(crate) fn parse_tag(input: &str) -> Option<Tag<'_>> {
    if !input.starts_with('<') || input.starts_with("<!--") || input.starts_with("<!") {
        return None;
    }

    let close = find_tag_close(input)?;
    let bytes = input.as_bytes();
    let mut cursor = 1usize;
    let closing = bytes.get(cursor) == Some(&b'/');
    if closing {
        cursor += 1;
    }

    while cursor < close && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }

    let name_start = cursor;
    while cursor < close
        && !bytes[cursor].is_ascii_whitespace()
        && bytes[cursor] != b'/'
        && bytes[cursor] != b'>'
    {
        cursor += 1;
    }
    if name_start == cursor {
        return None;
    }
    let name = &input[name_start..cursor];

    let self_closing = !closing && tag_is_self_closing(input, close);
    let attrs_end = if self_closing {
        input[..close].trim_end().len().saturating_sub(1)
    } else {
        close
    };
    let (attrs_start, attrs_end) = if closing {
        (cursor, cursor)
    } else {
        (cursor, attrs_end)
    };

    Some(Tag {
        source: input,
        name,
        attrs_start,
        attrs_end,
        close,
        self_closing,
        closing,
    })
}

/// Return the name of the first opening or self-closing tag in `input`.
#[inline]
pub(crate) fn opening_tag_name(input: &str) -> Option<&str> {
    let tag = parse_tag(input)?;
    (!tag.closing).then_some(tag.name)
}

/// Check whether `input` starts with an opening `<name` tag, matched with the
/// ASCII case-insensitivity HTML tag names use.
#[inline]
pub(crate) fn starts_with_html_tag_name(input: &str, name: &str) -> bool {
    opening_tag_name(input).is_some_and(|tag_name| tag_name.eq_ignore_ascii_case(name))
}

/// Return the content and closing-tag byte ranges for a `<style>` element that
/// starts at the beginning of `input`.
#[inline]
pub(crate) fn style_element_bounds(input: &str) -> Option<(usize, usize, usize)> {
    let tag = parse_tag(input)?;
    if tag.closing || !tag.name.eq_ignore_ascii_case("style") {
        return None;
    }

    let content_start = tag.close + 1;
    let (close_start, close_end) = find_matching_end(input, tag.name, content_start)?;
    Some((content_start, close_start, close_end))
}

/// Find the matching closing tag for an element body that starts at
/// `content_start`. Returns `(close_start, close_end)`.
#[inline]
pub(crate) fn find_matching_end(
    input: &str,
    tag_name: &str,
    content_start: usize,
) -> Option<(usize, usize)> {
    let mut depth = 1usize;
    let mut index = content_start;

    while index < input.len() {
        let relative = input[index..].find('<')?;
        index += relative;

        if input[index..].starts_with("<!--") {
            index += find_comment_close(&input[index..]).unwrap_or(input.len() - index);
            continue;
        }

        let Some(tag) = parse_tag(&input[index..]) else {
            index += 1;
            continue;
        };

        if tag.name.eq_ignore_ascii_case(tag_name) {
            if tag.closing {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((index, index + tag.close + 1));
                }
            } else if !tag.self_closing && !is_void_element(tag.name) {
                depth += 1;
            }
        }

        index += tag.close + 1;
    }

    None
}

/// Find `(close_start, close_end)` for an HTML rawtext/RCDATA element whose
/// content starts at `content_start`. Returns `None` if no closing tag exists.
#[inline]
pub(crate) fn find_raw_text_tag_bounds(
    input: &str,
    tag_name: &str,
    content_start: usize,
) -> Option<(usize, usize)> {
    webui_protocol::html_scan::find_raw_text_close_bounds(input.as_bytes(), content_start, tag_name)
}

/// Find the matching closing tag for an HTML-context element body starting at
/// `content_start`, skipping nested HTML rawtext/RCDATA bodies and respecting
/// HTML `<template>` scope barriers (WHATWG §13.2.6.4.18) so literal closing
/// tags inside `<textarea>`/`<script>`/`<template>` never prematurely close an
/// outer element.
#[inline]
pub(crate) fn find_matching_end_in_html(
    input: &str,
    tag_name: &str,
    content_start: usize,
) -> Option<(usize, usize)> {
    let child_ns =
        crate::plugin::webui::MarkupNamespace::Html.child_for_element(tag_name, std::iter::empty());
    find_matching_end_in_namespace(input, tag_name, content_start, child_ns)
}

/// Find the matching closing tag for an element whose body begins in
/// `initial_namespace` at `content_start`.
pub(crate) fn find_matching_end_in_namespace(
    input: &str,
    tag_name: &str,
    content_start: usize,
    initial_namespace: crate::plugin::webui::MarkupNamespace,
) -> Option<(usize, usize)> {
    use crate::plugin::webui::{ForeignNamespaceStack, MarkupNamespace};

    let mut depth = 1usize;
    let mut index = content_start;
    let mut namespaces = ForeignNamespaceStack::new(initial_namespace);
    let searching_template = tag_name.eq_ignore_ascii_case("template");
    // Each HTML `<template>` opens a fresh HTML namespace context and isolates
    // end tags inside it from outer elements (WHATWG §13.2.6.4.18).
    let mut template_scopes: Vec<(ForeignNamespaceStack<'_>, usize)> = Vec::new();
    let mut foreign_template_depth = 0usize;
    let bytes = input.as_bytes();

    while index < input.len() {
        let relative = input[index..].find('<')?;
        index += relative;

        if input[index..].starts_with("<!--") {
            index += find_comment_close(&input[index..]).unwrap_or(input.len() - index);
            continue;
        }

        if !namespaces.is_html_context() && input[index..].starts_with("<![CDATA[") {
            index = webui_protocol::html_scan::find_cdata_end(bytes, index + 9);
            continue;
        }

        if input[index..].starts_with("<!") {
            index += find_declaration_close(&input[index..]).unwrap_or(input.len() - index);
            continue;
        }

        let Some(tag) = parse_tag(&input[index..]) else {
            index += 1;
            continue;
        };

        let tag_end = index + tag.close + 1;
        if tag.closing {
            if !template_scopes.is_empty() {
                if tag.name.eq_ignore_ascii_case("template") {
                    if foreign_template_depth > 0 && !namespaces.is_html_context() {
                        foreign_template_depth -= 1;
                        namespaces.exit_tag(tag.name);
                    } else if let Some((outer_ns, outer_foreign_depth)) = template_scopes.pop() {
                        namespaces = outer_ns;
                        foreign_template_depth = outer_foreign_depth;
                    }
                } else {
                    namespaces.exit_tag(tag.name);
                }
                index = tag_end;
                continue;
            }
            if tag.name.eq_ignore_ascii_case(tag_name) {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((index, tag_end));
                }
            }
            namespaces.exit_tag(tag.name);
            index = tag_end;
            continue;
        }

        let is_html = namespaces.is_html_context();
        if !searching_template && !tag.self_closing && tag.name.eq_ignore_ascii_case("template") {
            if is_html {
                let outer_ns = std::mem::replace(
                    &mut namespaces,
                    ForeignNamespaceStack::new(MarkupNamespace::Html),
                );
                template_scopes.push((outer_ns, foreign_template_depth));
                foreign_template_depth = 0;
                index = tag_end;
                continue;
            } else if !template_scopes.is_empty() {
                foreign_template_depth += 1;
            }
        }

        if template_scopes.is_empty()
            && tag.name.eq_ignore_ascii_case(tag_name)
            && !tag.self_closing
            && !(is_html && is_void_element(tag.name))
        {
            depth += 1;
        }

        if !tag.self_closing
            && is_html
            && is_raw_text_element(tag.name)
            && !tag.name.eq_ignore_ascii_case("plaintext")
        {
            index = webui_protocol::html_scan::find_raw_text_close(bytes, tag_end, tag.name);
            continue;
        }

        if !matches!(tag.name, "if" | "for" | "outlet" | "boundary" | "route") {
            namespaces.enter_tag(&tag);
        }
        index = tag_end;
    }

    None
}

/// Return the end byte after a named element in `namespace`, accepting
/// self-closing and paired forms.
#[inline]
pub(crate) fn find_element_end_in_namespace(
    input: &str,
    tag_name: &str,
    namespace: crate::plugin::webui::MarkupNamespace,
) -> Option<usize> {
    let tag = parse_tag(input)?;
    if tag.closing || tag.name != tag_name {
        return None;
    }

    let content_start = tag.close + 1;
    if tag.self_closing {
        return Some(content_start);
    }

    find_matching_end_in_namespace(input, tag_name, content_start, namespace)
        .map(|(_, close_end)| close_end)
}

/// Return the end byte after a named element, accepting self-closing and paired forms.
///
/// The opening tag name is matched case-sensitively for WebUI directives. Paired
/// elements include their matching closing tag in the consumed range.
#[inline]
pub(crate) fn find_element_end(input: &str, tag_name: &str) -> Option<usize> {
    let tag = parse_tag(input)?;
    if tag.closing || tag.name != tag_name {
        return None;
    }

    let content_start = tag.close + 1;
    if tag.self_closing {
        return Some(content_start);
    }

    find_matching_end(input, tag_name, content_start).map(|(_, close_end)| close_end)
}

/// Return the end byte after an HTML comment starting at the beginning of
/// `input`.
#[inline]
pub(crate) fn find_comment_close(input: &str) -> Option<usize> {
    input.find("-->").map(|close| close + 3)
}

/// Return the end byte after a doctype/declaration starting at the beginning of
/// `input`.
#[inline]
pub(crate) fn find_declaration_close(input: &str) -> Option<usize> {
    find_tag_close(input).map(|close| close + 1)
}

/// Return true for HTML void elements that do not require end tags.
///
/// Tag names are compared ASCII-case-insensitively, matching the HTML
/// specification and the rest of the scanner (e.g. [`find_matching_end`] and
/// [`style_element_bounds`]), so `<BR>` and `<img>` are both recognized as
/// void. Without this, an uppercase void tag would be treated as an open
/// element and swallow the remainder of the document as its body.
#[inline]
pub(crate) fn is_void_element(tag_name: &str) -> bool {
    webui_protocol::html_scan::is_void_element(tag_name)
}

#[inline]
fn tag_is_self_closing(input: &str, close: usize) -> bool {
    input[..close].trim_end().ends_with('/')
}

// Return true for elements whose bodies must be scanned as opaque text.
#[inline]
pub(crate) fn is_raw_text_element(tag_name: &str) -> bool {
    webui_protocol::html_scan::is_raw_text_element(tag_name)
}

// Find the end of an opaque raw-text body; `plaintext` consumes the remainder.
#[inline]
pub(crate) fn find_raw_text_end(source: &str, tag_name: &str, content_start: usize) -> usize {
    webui_protocol::html_scan::find_raw_text_close(source.as_bytes(), content_start, tag_name)
}

impl<'a> Iterator for Attrs<'a> {
    type Item = Attr<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.input.as_bytes();

        loop {
            while self.cursor < self.attrs_end && bytes[self.cursor].is_ascii_whitespace() {
                self.cursor += 1;
            }
            if self.cursor >= self.attrs_end {
                return None;
            }

            let raw_start = self.cursor;
            while self.cursor < self.attrs_end
                && !bytes[self.cursor].is_ascii_whitespace()
                && bytes[self.cursor] != b'='
                && bytes[self.cursor] != b'/'
            {
                self.cursor += 1;
            }
            if raw_start == self.cursor {
                self.cursor += 1;
                continue;
            }

            let name = &self.input[raw_start..self.cursor];
            while self.cursor < self.attrs_end && bytes[self.cursor].is_ascii_whitespace() {
                self.cursor += 1;
            }

            let mut value = None;
            if self.cursor < self.attrs_end && bytes[self.cursor] == b'=' {
                self.cursor += 1;
                while self.cursor < self.attrs_end && bytes[self.cursor].is_ascii_whitespace() {
                    self.cursor += 1;
                }
                if self.cursor < self.attrs_end
                    && (bytes[self.cursor] == b'"' || bytes[self.cursor] == b'\'')
                {
                    let quote = bytes[self.cursor];
                    self.cursor += 1;
                    let value_start = self.cursor;
                    while self.cursor < self.attrs_end && bytes[self.cursor] != quote {
                        self.cursor += 1;
                    }
                    value = Some(&self.input[value_start..self.cursor.min(self.attrs_end)]);
                    if self.cursor < self.attrs_end {
                        self.cursor += 1;
                    }
                } else {
                    let value_start = self.cursor;
                    while self.cursor < self.attrs_end && !bytes[self.cursor].is_ascii_whitespace()
                    {
                        self.cursor += 1;
                    }
                    value = Some(&self.input[value_start..self.cursor]);
                }
            }

            return Some(Attr {
                name,
                value,
                raw: self.input[raw_start..self.cursor].trim(),
                raw_range: raw_start..self.cursor,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_tag_close_simple() {
        assert_eq!(find_tag_close("<br>"), Some(3));
        assert_eq!(find_tag_close("<br/>"), Some(4));
        assert_eq!(find_tag_close("<template>"), Some(9));
        assert_eq!(find_tag_close("</div>"), Some(5));
        assert_eq!(find_tag_close("</style>"), Some(7));
        assert_eq!(find_tag_close("</outlet></main>"), Some(8));
        assert_eq!(find_tag_close("<outlet /></main>"), Some(9));
        assert_eq!(find_tag_close("<div>{{title}}</div>"), Some(4));
        assert_eq!(
            find_tag_close(r#"<template shadowrootmode="open"><div></div></template>"#),
            Some(31)
        );
    }

    #[test]
    fn find_tag_close_skips_quoted_gt() {
        assert_eq!(find_tag_close(r#"<if condition="a > b">"#), Some(21));
        assert_eq!(find_tag_close(r#"<if condition="a >= b">"#), Some(22));
        assert_eq!(find_tag_close(r#"<a x='a>b'>"#), Some(10));
    }

    #[test]
    fn find_tag_close_returns_none_for_unterminated_tag() {
        assert_eq!(find_tag_close("<div"), None);
        assert_eq!(find_tag_close(r#"<a href="unterminated>"#), None);
    }

    #[test]
    fn parse_tag_reads_attributes() {
        let tag = parse_tag(r#"<button class="a b" disabled data-x='1'>"#).unwrap();
        assert_eq!(tag.name, "button");
        assert_eq!(tag.close, 39);
        assert!(!tag.self_closing);
        let attrs: Vec<_> = tag.attrs().collect();
        assert_eq!(attrs.len(), 3);
        assert_eq!(attrs[0].name, "class");
        assert_eq!(attrs[0].value, Some("a b"));
        assert_eq!(attrs[0].raw_range, 8..19);
        assert_eq!(attrs[1].name, "disabled");
        assert_eq!(attrs[1].value, None);
        assert_eq!(attrs[2].name, "data-x");
        assert_eq!(attrs[2].value, Some("1"));
    }

    #[test]
    fn walker_yields_dom_like_events() {
        let mut walker = Walker::new("<div id=\"a\">hi</div><!--x-->");
        let Some(Event::Element(element)) = walker.next() else {
            panic!("expected element");
        };
        assert_eq!(element.name(), "div");
        assert_eq!(element.attr("id"), Some("a"));
        assert_eq!(element.inner(), 12..14);

        let mut children = element.children();
        assert!(matches!(children.next(), Some(Event::Text("hi"))));
        assert!(children.next().is_none());

        assert!(matches!(walker.next(), Some(Event::Comment(range)) if range == (20..28)));
        assert!(walker.next().is_none());
    }

    #[test]
    fn walker_preserves_unterminated_tag_as_text() {
        let mut walker = Walker::new("before <div");
        assert!(matches!(walker.next(), Some(Event::Text("before "))));
        assert!(matches!(walker.next(), Some(Event::Text("<"))));
        assert!(matches!(walker.next(), Some(Event::Text("div"))));
        assert!(walker.next().is_none());
    }

    #[test]
    fn opening_tag_name_reads_tag_name() {
        assert_eq!(
            opening_tag_name(r#"<template data-x="a>b">"#),
            Some("template")
        );
        assert_eq!(opening_tag_name("<outlet />"), Some("outlet"));
        assert_eq!(opening_tag_name("</template>"), None);
    }

    #[test]
    fn style_element_bounds_returns_content_and_closing_tag() {
        let html = "<style>.a { color: red; }</style><div></div>";
        assert_eq!(style_element_bounds(html), Some((7, 25, 33)));
    }

    #[test]
    fn find_matching_end_handles_nested_same_tag() {
        let html = "<div><div>x</div></div><p></p>";
        assert_eq!(find_matching_end(html, "div", 5), Some((17, 23)));
    }

    #[test]
    fn find_element_end_accepts_self_closing_and_paired_directives() {
        assert_eq!(find_element_end("<outlet /></main>", "outlet"), Some(10));
        assert_eq!(
            find_element_end("<outlet></outlet></main>", "outlet"),
            Some(17)
        );
        assert_eq!(
            find_element_end("<outlet-card></outlet-card>", "outlet"),
            None
        );
    }

    #[test]
    fn find_matching_end_handles_nested_for_inside_if() {
        let html = r#"<for each="category in categories">
            <if condition="category.hasItems">
                <for each="item in category.items">
                   {{item.title}}
                </for>
            </if>
        </for>"#;
        let open = find_tag_close(html).unwrap() + 1;
        assert_eq!(find_matching_end(html, "for", open), Some((218, 224)));
    }

    #[test]
    fn raw_text_bounds_template_barriers_and_plaintext_eof() {
        let ta = "<textarea>a</textareax>b</textarea>";
        assert_eq!(find_raw_text_tag_bounds(ta, "textarea", 10), Some((24, 35)));
        assert_eq!(
            find_raw_text_tag_bounds("<textarea>a</textareax>", "textarea", 10),
            None
        );

        let svg = "<svg><foreignObject><template><p>literal </svg></template></foreignObject><circle/></svg>";
        assert_eq!(
            find_matching_end_in_html(svg, "svg", 5),
            Some((svg.len() - 6, svg.len()))
        );
        let nested_foreign_tpl = "<svg><foreignObject><template><svg><template></template></svg><p>literal </svg></template></foreignObject><circle/></svg>";
        assert_eq!(
            find_matching_end_in_html(nested_foreign_tpl, "svg", 5),
            Some((nested_foreign_tpl.len() - 6, nested_foreign_tpl.len()))
        );
        let svg_cdata = "<svg><![CDATA[<foreignObject><template>]]><circle /></svg>";
        assert_eq!(
            find_matching_end_in_html(svg_cdata, "svg", 5),
            Some((svg_cdata.len() - 6, svg_cdata.len()))
        );
        let html_decl = "<div><!bogus <template>><span>ok</span></div>";
        assert_eq!(
            find_matching_end_in_html(html_decl, "div", 5),
            Some((html_decl.len() - 6, html_decl.len()))
        );

        let mut walker = Walker::new("<plaintext>a</plaintext><b>after</b>");
        let Some(Event::Element(el)) = walker.next() else {
            panic!("expected plaintext element");
        };
        assert_eq!(el.name(), "plaintext");
        assert_eq!(el.inner(), 11..36);
        assert!(
            walker.next().is_none(),
            "Walker must not expose elements after HTML <plaintext>"
        );

        let svg_plaintext = "<plaintext>literal</plaintext><circle />";
        let mut svg_walker = Walker::new_range_in_namespace(
            svg_plaintext,
            0,
            svg_plaintext.len(),
            crate::plugin::webui::MarkupNamespace::Svg,
        );
        let Some(Event::Element(svg_pt)) = svg_walker.next() else {
            panic!("expected foreign plaintext element");
        };
        assert_eq!(svg_pt.name(), "plaintext");
        assert_eq!(&svg_plaintext[svg_pt.inner()], "literal");
        let Some(Event::Element(circle)) = svg_walker.next() else {
            panic!("expected trailing <circle /> after foreign </plaintext>");
        };
        assert_eq!(circle.name(), "circle");
        assert!(svg_walker.next().is_none());

        let ta_slot = r#"<textarea><template></textarea><p slot="header">Heading</p>"#;
        let mut ta_walker = Walker::new(ta_slot);
        let Some(Event::Element(ta_el)) = ta_walker.next() else {
            panic!("expected textarea element");
        };
        assert_eq!(ta_el.name(), "textarea");
        assert_eq!(&ta_slot[ta_el.inner()], "<template>");
        let Some(Event::Element(slot_p)) = ta_walker.next() else {
            panic!("expected slotted <p> after <textarea><template></textarea>");
        };
        assert_eq!(slot_p.name(), "p");
        assert_eq!(slot_p.attr("slot"), Some("header"));
        assert!(ta_walker.next().is_none());
    }

    #[test]
    fn is_void_element_matches_case_insensitively() {
        for name in [
            "br", "BR", "Img", "IMG", "input", "INPUT", "source", "SOURCE",
        ] {
            assert!(is_void_element(name), "{name} should be void");
        }
        for name in ["div", "style", "Section", "", "sourcex", "embedded"] {
            assert!(!is_void_element(name), "{name} should not be void");
        }
    }

    #[test]
    fn walker_treats_uppercase_void_element_as_void() {
        let mut walker = Walker::new("<BR><span>after</span>");
        let Some(Event::Element(br)) = walker.next() else {
            panic!("expected void element");
        };
        assert_eq!(br.name(), "BR");
        // The void element must not swallow its siblings as body content.
        assert_eq!(br.inner(), 4..4);

        let Some(Event::Element(span)) = walker.next() else {
            panic!("expected sibling element");
        };
        assert_eq!(span.name(), "span");
        assert!(walker.next().is_none());
    }
}
