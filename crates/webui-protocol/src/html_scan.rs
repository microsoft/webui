// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Shared, zero-allocation HTML5 byte scanner primitives.
//!
//! Used by both `webui-parser` and `webui-handler` so compile-time parsing and
//! streaming preload hoisting share identical HTML5 tag-open, comment,
//! attribute, and raw-text scanning rules (WHATWG HTML §13.2.5).

/// Parsed HTML opening or closing tag slice borrowing from the source string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HtmlTag<'a> {
    /// Tag name slice (starts with an ASCII letter per HTML5 §13.2.5.6).
    pub name: &'a str,
    /// Raw attribute slice between the tag name and the closing `>` / `/>`.
    pub attrs: &'a str,
    /// True for closing tags (`</name>`).
    pub closing: bool,
    /// True when an opening tag ends with `/` before `>`.
    pub self_closing: bool,
    /// Byte index of `>` in the source string.
    pub close: usize,
    /// Byte index immediately after `>` (`close + 1`).
    pub end: usize,
}

/// One parsed HTML attribute borrowing from the tag's attribute slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HtmlAttr<'a> {
    /// Attribute name.
    pub name: &'a str,
    /// Unquoted attribute value (`None` for boolean attributes without `=`).
    pub value: Option<&'a str>,
}

/// Zero-allocation iterator over HTML attributes in a tag's attribute slice.
pub struct HtmlAttrs<'a> {
    input: &'a str,
    cursor: usize,
}

impl<'a> HtmlAttrs<'a> {
    /// Create a new attribute iterator over `attrs`.
    #[inline]
    #[must_use]
    pub const fn new(attrs: &'a str) -> Self {
        Self {
            input: attrs,
            cursor: 0,
        }
    }
}

impl<'a> Iterator for HtmlAttrs<'a> {
    type Item = HtmlAttr<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.input.as_bytes();
        while self.cursor < bytes.len()
            && (bytes[self.cursor].is_ascii_whitespace()
                || bytes[self.cursor] == b'/'
                || bytes[self.cursor] == b'=')
        {
            self.cursor += 1;
        }
        if self.cursor >= bytes.len() {
            return None;
        }
        let name_start = self.cursor;
        while self.cursor < bytes.len()
            && !bytes[self.cursor].is_ascii_whitespace()
            && bytes[self.cursor] != b'='
            && bytes[self.cursor] != b'/'
        {
            self.cursor += 1;
        }
        let name = &self.input[name_start..self.cursor];
        while self.cursor < bytes.len() && bytes[self.cursor].is_ascii_whitespace() {
            self.cursor += 1;
        }
        let value = if self.cursor < bytes.len() && bytes[self.cursor] == b'=' {
            self.cursor += 1;
            while self.cursor < bytes.len() && bytes[self.cursor].is_ascii_whitespace() {
                self.cursor += 1;
            }
            if self.cursor >= bytes.len() {
                Some("")
            } else if bytes[self.cursor] == b'"' || bytes[self.cursor] == b'\'' {
                let quote = bytes[self.cursor];
                self.cursor += 1;
                let val_start = self.cursor;
                let val_end = memchr::memchr(quote, &bytes[val_start..])
                    .map_or(bytes.len(), |rel| val_start + rel);
                self.cursor = if val_end < bytes.len() {
                    val_end + 1
                } else {
                    bytes.len()
                };
                Some(&self.input[val_start..val_end])
            } else {
                let val_start = self.cursor;
                while self.cursor < bytes.len() && !bytes[self.cursor].is_ascii_whitespace() {
                    self.cursor += 1;
                }
                Some(&self.input[val_start..self.cursor])
            }
        } else {
            None
        };
        Some(HtmlAttr { name, value })
    }
}

/// Find the byte index of the unquoted `>` that closes a tag starting at `start`.
#[inline]
#[must_use]
pub fn find_tag_close(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while pos < bytes.len() {
        let rel = memchr::memchr3(b'>', b'"', b'\'', &bytes[pos..])?;
        let idx = pos + rel;
        let b = bytes[idx];
        if b == b'>' {
            return Some(idx);
        }
        let next = memchr::memchr(b, &bytes[idx + 1..])?;
        pos = idx + 1 + next + 1;
    }
    None
}

/// Parse an HTML5 opening or closing tag beginning at `start` (`html[start] == '<'`).
///
/// Enforces WHATWG HTML §13.2.5.6: the first byte of a tag name must be an
/// ASCII letter (`A-Z` / `a-z`), so prose like `<10%` or `<3` is never
/// misinterpreted as a tag start.
#[inline]
#[must_use]
pub fn parse_html_tag(html: &str, start: usize) -> Option<HtmlTag<'_>> {
    let bytes = html.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut cursor = start + 1;
    let closing = bytes.get(cursor) == Some(&b'/');
    if closing {
        cursor += 1;
    }
    if !bytes.get(cursor).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let name_start = cursor;
    cursor += 1;
    while cursor < bytes.len()
        && !bytes[cursor].is_ascii_whitespace()
        && bytes[cursor] != b'/'
        && bytes[cursor] != b'>'
    {
        cursor += 1;
    }
    let name = &html[name_start..cursor];
    let close = find_tag_close(bytes, cursor)?;
    let self_closing = !closing && has_self_closing_slash(bytes, cursor, close);
    let attrs = if closing {
        ""
    } else if self_closing {
        &html[cursor..close - 1]
    } else {
        &html[cursor..close]
    };
    Some(HtmlTag {
        name,
        attrs,
        closing,
        self_closing,
        close,
        end: close + 1,
    })
}

/// Return true only when `bytes[close - 1] == b'/'` is a real HTML5 self-closing
/// solidus immediately before `>` and outside any quoted or unquoted attribute
/// value (so `href=styles/theme/>` and `href=styles/theme/ >` keep their `/`).
#[inline]
fn has_self_closing_slash(bytes: &[u8], attr_start: usize, close: usize) -> bool {
    if close <= attr_start || bytes[close - 1] != b'/' {
        return false;
    }
    #[derive(Clone, Copy)]
    enum State {
        BeforeName,
        Name,
        AfterName,
        BeforeVal,
        Quoted(u8),
        UnquotedVal,
    }
    let mut state = State::BeforeName;
    for &b in &bytes[attr_start..close - 1] {
        state = match state {
            State::BeforeName => {
                if b.is_ascii_whitespace() || b == b'/' {
                    State::BeforeName
                } else {
                    State::Name
                }
            }
            State::Name => {
                if b == b'=' {
                    State::BeforeVal
                } else if b.is_ascii_whitespace() {
                    State::AfterName
                } else if b == b'/' {
                    State::BeforeName
                } else {
                    State::Name
                }
            }
            State::AfterName => {
                if b == b'=' {
                    State::BeforeVal
                } else if b.is_ascii_whitespace() || b == b'/' {
                    State::BeforeName
                } else {
                    State::Name
                }
            }
            State::BeforeVal => {
                if b.is_ascii_whitespace() {
                    State::BeforeVal
                } else if b == b'"' || b == b'\'' {
                    State::Quoted(b)
                } else {
                    State::UnquotedVal
                }
            }
            State::Quoted(q) => {
                if b == q {
                    State::BeforeName
                } else {
                    State::Quoted(q)
                }
            }
            State::UnquotedVal => {
                if b.is_ascii_whitespace() {
                    State::BeforeName
                } else {
                    State::UnquotedVal
                }
            }
        };
    }
    !matches!(
        state,
        State::BeforeVal | State::Quoted(_) | State::UnquotedVal
    )
}

/// Find the byte index immediately after `-->` starting at `after_open`.
#[inline]
#[must_use]
pub fn find_comment_end(bytes: &[u8], after_open: usize) -> usize {
    let mut cursor = after_open;
    while cursor + 2 < bytes.len() {
        let Some(rel) = memchr::memchr(b'-', &bytes[cursor..bytes.len() - 2]) else {
            break;
        };
        let pos = cursor + rel;
        if bytes[pos + 1] == b'-' && bytes[pos + 2] == b'>' {
            return pos + 3;
        }
        cursor = pos + 1;
    }
    bytes.len()
}

/// Find the byte index immediately after `]]>` starting at `after_open`.
#[inline]
#[must_use]
pub fn find_cdata_end(bytes: &[u8], after_open: usize) -> usize {
    let mut cursor = after_open;
    while cursor + 2 < bytes.len() {
        let Some(rel) = memchr::memchr(b']', &bytes[cursor..bytes.len() - 2]) else {
            break;
        };
        let pos = cursor + rel;
        if bytes[pos + 1] == b']' && bytes[pos + 2] == b'>' {
            return pos + 3;
        }
        cursor = pos + 1;
    }
    bytes.len()
}

/// Return true for HTML5 void elements that do not accept end tags.
#[inline]
#[must_use]
pub fn is_void_element(tag_name: &str) -> bool {
    let bytes = tag_name.as_bytes();
    if bytes.is_empty() || bytes.len() > 6 {
        return false;
    }
    let mut buf = [0u8; 6];
    let name = &mut buf[..bytes.len()];
    name.copy_from_slice(bytes);
    name.make_ascii_lowercase();
    matches!(
        &*name,
        b"area"
            | b"base"
            | b"br"
            | b"col"
            | b"embed"
            | b"hr"
            | b"img"
            | b"input"
            | b"link"
            | b"meta"
            | b"param"
            | b"source"
            | b"track"
            | b"wbr"
    )
}

/// HTML5 markup namespace for foreign-content-aware tag scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtmlNamespace {
    Html,
    Svg,
    MathMl,
    MathMlTextIntegration,
}

impl HtmlNamespace {
    /// Return true when tags in this namespace use HTML element semantics
    /// (including MathML text integration points).
    #[inline]
    #[must_use]
    pub fn is_html_context(self) -> bool {
        matches!(self, Self::Html | Self::MathMlTextIntegration)
    }
}

/// Lightweight HTML5 foreign-content namespace stack for single-pass scanners.
///
/// Performs zero heap allocations when scanning ordinary HTML documents without
/// `<svg>` or `<math>` elements.
#[derive(Default)]
pub struct ForeignNamespaceStack<'a> {
    /// Stack of `(tag_name, child_namespace, own_element_is_foreign)`.
    frames: Vec<(&'a str, HtmlNamespace, bool)>,
}

impl<'a> ForeignNamespaceStack<'a> {
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self { frames: Vec::new() }
    }

    #[inline]
    #[must_use]
    pub fn current(&self) -> HtmlNamespace {
        self.frames
            .last()
            .map_or(HtmlNamespace::Html, |&(_, ns, _)| ns)
    }

    #[inline]
    #[must_use]
    pub fn is_html_context(&self) -> bool {
        self.current().is_html_context()
    }

    /// Return true when the current open element's own namespace is foreign
    /// (SVG or MathML), including foreign HTML/MathML text integration points
    /// such as `<svg><foreignObject>` and `<math><mtext>`.
    #[inline]
    #[must_use]
    pub fn in_foreign_element(&self) -> bool {
        self.frames
            .last()
            .is_some_and(|&(_, _, own_foreign)| own_foreign)
    }

    #[inline]
    pub fn enter_tag(&mut self, tag_name: &'a str, attrs: &str, self_closing: bool) {
        let current = self.current();
        if self_closing || (current.is_html_context() && is_void_element(tag_name)) {
            return;
        }
        let (next, own_foreign) = match current {
            HtmlNamespace::Html => {
                if tag_name.eq_ignore_ascii_case("svg") {
                    (HtmlNamespace::Svg, true)
                } else if tag_name.eq_ignore_ascii_case("math") {
                    (HtmlNamespace::MathMl, true)
                } else {
                    (HtmlNamespace::Html, false)
                }
            }
            HtmlNamespace::Svg => {
                if tag_name.eq_ignore_ascii_case("foreignobject")
                    || tag_name.eq_ignore_ascii_case("desc")
                    || tag_name.eq_ignore_ascii_case("title")
                {
                    (HtmlNamespace::Html, true)
                } else {
                    (HtmlNamespace::Svg, true)
                }
            }
            HtmlNamespace::MathMl => {
                if tag_name.eq_ignore_ascii_case("mi")
                    || tag_name.eq_ignore_ascii_case("mo")
                    || tag_name.eq_ignore_ascii_case("mn")
                    || tag_name.eq_ignore_ascii_case("ms")
                    || tag_name.eq_ignore_ascii_case("mtext")
                {
                    (HtmlNamespace::MathMlTextIntegration, true)
                } else if tag_name.eq_ignore_ascii_case("annotation-xml")
                    && is_html_annotation_xml(attrs)
                {
                    (HtmlNamespace::Html, true)
                } else {
                    (HtmlNamespace::MathMl, true)
                }
            }
            HtmlNamespace::MathMlTextIntegration => {
                if tag_name.eq_ignore_ascii_case("mglyph")
                    || tag_name.eq_ignore_ascii_case("malignmark")
                {
                    (HtmlNamespace::MathMl, true)
                } else if tag_name.eq_ignore_ascii_case("svg") {
                    (HtmlNamespace::Svg, true)
                } else if tag_name.eq_ignore_ascii_case("math") {
                    (HtmlNamespace::MathMl, true)
                } else {
                    (HtmlNamespace::Html, false)
                }
            }
        };
        if self.frames.is_empty() && !own_foreign && next == HtmlNamespace::Html {
            return;
        }
        self.frames.push((tag_name, next, own_foreign));
    }

    #[inline]
    pub fn exit_tag(&mut self, tag_name: &str) {
        if self.frames.is_empty() {
            return;
        }
        if let Some(pos) = self
            .frames
            .iter()
            .rposition(|&(open, _, _)| open.eq_ignore_ascii_case(tag_name))
        {
            self.frames.truncate(pos);
        }
    }
}

fn is_html_annotation_xml(attrs: &str) -> bool {
    HtmlAttrs::new(attrs).any(|attr| {
        attr.name.eq_ignore_ascii_case("encoding")
            && attr.value.is_some_and(|v| {
                v.eq_ignore_ascii_case("text/html")
                    || v.eq_ignore_ascii_case("application/xhtml+xml")
            })
    })
}

/// Return true for HTML5 raw-text, RCDATA, and opaque elements whose bodies
/// must be scanned as text until their matching closing tag.
#[inline]
#[must_use]
pub fn is_raw_text_element(tag_name: &str) -> bool {
    let bytes = tag_name.as_bytes();
    if bytes.len() < 3 || bytes.len() > 9 {
        return false;
    }
    let mut buf = [0u8; 9];
    let name = &mut buf[..bytes.len()];
    name.copy_from_slice(bytes);
    name.make_ascii_lowercase();
    matches!(
        &*name,
        b"script"
            | b"style"
            | b"textarea"
            | b"title"
            | b"xmp"
            | b"iframe"
            | b"noembed"
            | b"noframes"
            | b"noscript"
            | b"plaintext"
    )
}

/// Find the byte index immediately after the matching closing tag of a
/// raw-text / RCDATA / opaque element. `plaintext` consumes to EOF.
#[inline]
#[must_use]
pub fn find_raw_text_close(bytes: &[u8], content_start: usize, tag_name: &str) -> usize {
    if tag_name.eq_ignore_ascii_case("plaintext") {
        return bytes.len();
    }
    let tag_bytes = tag_name.as_bytes();
    let mut cursor = content_start;
    while cursor < bytes.len() {
        let Some(rel) = memchr::memchr(b'<', &bytes[cursor..]) else {
            break;
        };
        let pos = cursor + rel;
        let name_start = pos + 2;
        let name_end = name_start + tag_bytes.len();
        if name_end < bytes.len()
            && bytes[pos + 1] == b'/'
            && bytes[name_start..name_end].eq_ignore_ascii_case(tag_bytes)
            && matches!(
                bytes[name_end],
                b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | 0x0C
            )
        {
            if let Some(gt) = find_tag_close(bytes, name_end) {
                return gt + 1;
            }
            return bytes.len();
        }
        cursor = pos + 1;
    }
    bytes.len()
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_alphabetic_tag_starts() {
        assert!(parse_html_tag("<10% on men's coats>", 0).is_none());
        assert!(parse_html_tag("<3 WebUI's speed>", 0).is_none());
        assert!(parse_html_tag("<-foo>", 0).is_none());
        assert!(parse_html_tag("<:bar>", 0).is_none());
        assert!(parse_html_tag("<!-- comment -->", 0).is_none());
        assert!(parse_html_tag("<?start name=\"wb0\">", 0).is_none());
    }

    #[test]
    fn parses_opening_closing_and_self_closing_tags() {
        let html = r#"<link rel="preload" data-x="a>b" href="/a.js" />"#;
        let tag = parse_html_tag(html, 0).expect("valid tag");
        assert_eq!(tag.name, "link");
        assert!(!tag.closing);
        assert!(tag.self_closing);
        assert_eq!(tag.end, html.len());
        let attrs: Vec<_> = HtmlAttrs::new(tag.attrs).collect();
        assert_eq!(
            attrs,
            vec![
                HtmlAttr {
                    name: "rel",
                    value: Some("preload")
                },
                HtmlAttr {
                    name: "data-x",
                    value: Some("a>b")
                },
                HtmlAttr {
                    name: "href",
                    value: Some("/a.js")
                },
            ]
        );

        let close = parse_html_tag("</my-card>", 0).expect("closing tag");
        assert!(close.closing);
        assert!(!close.self_closing);
        assert_eq!(close.name, "my-card");
    }

    #[test]
    fn finds_raw_text_close_and_comments() {
        let html = r#"<textarea />hello <link rel="preload"> </TEXTAREA>after"#;
        let tag = parse_html_tag(html, 0).unwrap();
        assert!(is_raw_text_element(tag.name));
        let end = find_raw_text_close(html.as_bytes(), tag.end, tag.name);
        assert_eq!(&html[end..], "after");

        let comment = "<!-- a -- b -->tail";
        assert_eq!(&comment[find_comment_end(comment.as_bytes(), 4)..], "tail");
    }

    #[test]
    fn preserves_trailing_slash_in_unquoted_attribute_values() {
        for html in [
            "<link rel=stylesheet href=styles/theme/ >",
            "<link rel=stylesheet href=styles/theme/>",
        ] {
            let tag = parse_html_tag(html, 0).expect("valid link tag");
            assert_eq!(tag.name, "link");
            assert!(
                !tag.self_closing,
                "unquoted attribute trailing slash must not be treated as self-closing: {html}"
            );
            let href = HtmlAttrs::new(tag.attrs)
                .find(|a| a.name == "href")
                .and_then(|a| a.value);
            assert_eq!(href, Some("styles/theme/"), "tag: {html}");
        }

        let self_closing = parse_html_tag(r#"<link rel="stylesheet" href="styles/theme/"/>"#, 0)
            .expect("quoted self-closing link");
        assert!(self_closing.self_closing);
        let href = HtmlAttrs::new(self_closing.attrs)
            .find(|a| a.name == "href")
            .and_then(|a| a.value);
        assert_eq!(href, Some("styles/theme/"));
    }

    #[test]
    fn tracks_foreign_element_own_namespace_and_cdata_end() {
        let cdata = "<![CDATA[a]]]><link>tail";
        assert_eq!(&cdata[find_cdata_end(cdata.as_bytes(), 9)..], "<link>tail");
        let unterminated = "<![CDATA[<link rel=\"preload\">";
        assert_eq!(
            find_cdata_end(unterminated.as_bytes(), 9),
            unterminated.len()
        );

        let mut ns = ForeignNamespaceStack::new();
        assert!(!ns.in_foreign_element());
        ns.enter_tag("div", "", false);
        assert!(!ns.in_foreign_element());
        assert!(ns.is_html_context());

        ns.enter_tag("svg", "", false);
        assert!(ns.in_foreign_element());
        assert!(!ns.is_html_context());

        // SVG <foreignObject> is an SVG element (foreign own namespace) whose
        // children parse as HTML.
        ns.enter_tag("foreignObject", "", false);
        assert!(ns.in_foreign_element());
        assert!(ns.is_html_context());

        // An HTML <div> inside <foreignObject> has HTML own namespace.
        ns.enter_tag("div", "", false);
        assert!(!ns.in_foreign_element());
        assert!(ns.is_html_context());
        ns.exit_tag("div");
        assert!(ns.in_foreign_element());
        assert!(ns.is_html_context());

        ns.exit_tag("foreignObject");
        ns.exit_tag("svg");
        assert!(!ns.in_foreign_element());

        ns.enter_tag("math", "", false);
        ns.enter_tag("mtext", "", false);
        assert!(ns.in_foreign_element());
        assert!(ns.is_html_context());
        ns.exit_tag("mtext");
        ns.enter_tag("annotation-xml", r#"encoding="text/html""#, false);
        assert!(ns.in_foreign_element());
        assert!(ns.is_html_context());
        ns.exit_tag("math");
        assert!(!ns.in_foreign_element());
    }
}
