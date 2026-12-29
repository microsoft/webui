// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Preload scanner hoisting for out-of-order `<template for="wb{id}">` patches.
//!
//! Blink's `HTMLPreloadScanner` skips the contents of `<template for>`, so
//! `<link rel="preload">`, `<link rel="modulepreload">`, and CSS `<link>` tags
//! inside a deferred boundary would miss early speculative fetching.
//!
//! This module performs a single iterative, regex-free forward pass over a
//! deferred boundary's rendered HTML:
//! - Document-scope `<link rel="preload">` and `<link rel="modulepreload">`
//!   hints (which do not apply CSS cascade) are hoisted verbatim immediately
//!   before `<template for="wb{id}">` without altering their `nonce` attribute.
//! - Document-scope and Shadow-DOM `<link rel="stylesheet" href="...">` tags
//!   **stay in place** inside `<template for="wb{id}">` so document CSS
//!   cascade order and Shadow DOM scoping are preserved byte-for-byte, while a
//!   deduplicated `<link rel="preload" as="style" href="...">` hint (copying
//!   fetch attributes such as `crossorigin`, `integrity`, `referrerpolicy`,
//!   `fetchpriority`, and `media`) is hoisted immediately before
//!   `<template for="wb{id}">`. The response CSP `nonce` is attached only to
//!   trusted compiler-generated style resources (`data-webui-resource`), never
//!   to authored links.
//! - `<link>` tags inside comments, raw-text/RCDATA elements (including
//!   `<noscript>`), or inert `<template>` elements are untouched.

use std::ops::Range;

use webui_protocol::html_scan::{
    find_cdata_end, find_comment_end, find_raw_text_close, is_raw_text_element, parse_html_tag,
    ForeignNamespaceStack, HtmlAttrs,
};

use crate::{ResponseWriter, Result};

/// Fast byte check avoiding a full scan for boundaries with no `<link` tags.
#[inline]
pub(crate) fn may_contain_link_tag(html: &str) -> bool {
    let bytes = html.as_bytes();
    let mut pos = 0;
    while let Some(rel) = webui_protocol::byte_scan::find_byte(b'<', &bytes[pos..]) {
        let start = pos + rel + 1;
        if bytes.len() >= start + 4
            && bytes[start].eq_ignore_ascii_case(&b'l')
            && bytes[start + 1].eq_ignore_ascii_case(&b'i')
            && bytes[start + 2].eq_ignore_ascii_case(&b'n')
            && bytes[start + 3].eq_ignore_ascii_case(&b'k')
            && bytes
                .get(start + 4)
                .is_none_or(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
        {
            return true;
        }
        pos = start;
    }
    false
}

/// Zero-allocation stack tracking nested `<template>` shadow vs inert flags
/// up to depth 64, falling back to a `Vec` only beyond depth 64.
struct TemplateStack {
    bits: u64,
    depth: u32,
    overflow: Vec<bool>,
}

impl TemplateStack {
    const fn new() -> Self {
        Self {
            bits: 0,
            depth: 0,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, is_shadow: bool) {
        if self.depth < 64 {
            if is_shadow {
                self.bits |= 1u64 << self.depth;
            } else {
                self.bits &= !(1u64 << self.depth);
            }
        } else {
            self.overflow.push(is_shadow);
        }
        self.depth = self.depth.saturating_add(1);
    }

    #[inline]
    fn pop(&mut self) -> Option<bool> {
        if self.depth == 0 {
            return None;
        }
        self.depth -= 1;
        if self.depth < 64 {
            Some((self.bits & (1u64 << self.depth)) != 0)
        } else {
            self.overflow.pop()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StylePreloadKey<'a> {
    href: &'a str,
    media: Option<&'a str>,
    crossorigin: Option<Option<&'a str>>,
}

/// Stack-backed deduplication for up to 8 stylesheets per boundary without heap allocation.
struct StylePreloadSet<'a> {
    inline: [Option<StylePreloadKey<'a>>; 8],
    len: usize,
    overflow: Vec<StylePreloadKey<'a>>,
}

impl<'a> StylePreloadSet<'a> {
    const fn new() -> Self {
        Self {
            inline: [None; 8],
            len: 0,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn insert(&mut self, key: StylePreloadKey<'a>) -> bool {
        for slot in &self.inline[..self.len] {
            if *slot == Some(key) {
                return false;
            }
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = Some(key);
            self.len += 1;
            return true;
        }
        if self.overflow.contains(&key) {
            return false;
        }
        self.overflow.push(key);
        true
    }
}

/// Extract hoisted `<link>` hints from a deferred boundary body into
/// `hoisted_links`, recording any moved non-applying hint byte ranges in
/// `omitted_ranges`.
pub(super) fn extract_hoisted_links(
    html: &str,
    nonce: Option<&str>,
    hoisted_links: &mut String,
    omitted_ranges: &mut Vec<Range<usize>>,
) {
    hoisted_links.clear();
    omitted_ranges.clear();
    if !may_contain_link_tag(html) {
        return;
    }

    let bytes = html.as_bytes();
    let mut index = 0usize;
    let mut template_stack = TemplateStack::new();
    let mut shadow_depth = 0usize;
    let mut inert_depth = 0usize;
    let mut namespaces = ForeignNamespaceStack::new();
    let mut preloaded_styles = StylePreloadSet::new();

    while index < bytes.len() {
        let Some(rel) = webui_protocol::byte_scan::find_byte(b'<', &bytes[index..]) else {
            break;
        };
        index += rel;
        let rem = &bytes[index..];

        if rem.starts_with(b"<!--") {
            index = find_comment_end(bytes, index + 4);
            continue;
        }
        if rem.starts_with(b"<![CDATA[") && namespaces.in_foreign_element() {
            index = find_cdata_end(bytes, index + 9);
            continue;
        }
        if rem.starts_with(b"<!") || rem.starts_with(b"<?") {
            index = find_gt(bytes, index + 2);
            continue;
        }

        let Some(tag) = parse_html_tag(html, index) else {
            index += 1;
            continue;
        };

        if tag.closing {
            if namespaces.is_html_context() && tag.name.eq_ignore_ascii_case("template") {
                if let Some(is_shadow) = template_stack.pop() {
                    if is_shadow {
                        shadow_depth = shadow_depth.saturating_sub(1);
                    } else {
                        inert_depth = inert_depth.saturating_sub(1);
                    }
                }
            }
            namespaces.exit_tag(tag.name);
            index = tag.end;
            continue;
        }

        let in_html = namespaces.is_html_context();

        // HTML5 raw-text/RCDATA/opaque elements never self-close on `/>` in
        // HTML context (including SVG `<foreignObject>` / MathML HTML
        // integration points), whereas foreign tags like `<svg><title/>` parse
        // normally and close immediately on `/>`.
        if in_html && is_raw_text_element(tag.name) {
            index = find_raw_text_close(bytes, tag.end, tag.name);
            continue;
        }

        // HTML5 `<template>` never self-closes on `/>`.
        if in_html && tag.name.eq_ignore_ascii_case("template") {
            let is_shadow = has_attr_ignore_case(tag.attrs, "shadowrootmode");
            template_stack.push(is_shadow);
            if is_shadow {
                shadow_depth += 1;
            } else {
                inert_depth += 1;
            }
            namespaces.enter_tag(tag.name, tag.attrs, false);
            index = tag.end;
            continue;
        }

        if in_html && inert_depth == 0 && tag.name.eq_ignore_ascii_case("link") {
            let info = inspect_link_attrs(tag.attrs);
            if info.is_stylesheet && !info.is_alternate && !info.disabled {
                if let Some(href) = info.href.filter(|h| !h.is_empty()) {
                    let dedup_key = StylePreloadKey {
                        href,
                        media: info.media,
                        crossorigin: info.crossorigin,
                    };
                    if preloaded_styles.insert(dedup_key) {
                        write_style_preload_link(hoisted_links, &info, href, nonce);
                    }
                }
            } else if shadow_depth == 0 && info.is_preload_hint {
                hoisted_links.push_str(&html[index..tag.end]);
                omitted_ranges.push(index..tag.end);
            }
        }

        namespaces.enter_tag(tag.name, tag.attrs, tag.self_closing);
        index = tag.end;
    }
}

/// Write `html` to `writer`, skipping every sorted, non-overlapping range in
/// `omitted_ranges`.
pub(super) fn write_body_excluding_ranges<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    html: &str,
    omitted_ranges: &[Range<usize>],
) -> Result<()> {
    if omitted_ranges.is_empty() {
        return writer.write(html);
    }
    let mut cursor = 0usize;
    for range in omitted_ranges {
        if range.start > cursor {
            writer.write(&html[cursor..range.start])?;
        }
        cursor = range.end;
    }
    if cursor < html.len() {
        writer.write(&html[cursor..])?;
    }
    Ok(())
}

struct LinkAttrInfo<'a> {
    is_preload_hint: bool,
    is_stylesheet: bool,
    is_alternate: bool,
    disabled: bool,
    is_webui_resource: bool,
    href: Option<&'a str>,
    nonce: Option<&'a str>,
    crossorigin: Option<Option<&'a str>>,
    integrity: Option<&'a str>,
    referrerpolicy: Option<&'a str>,
    fetchpriority: Option<&'a str>,
    media: Option<&'a str>,
}

fn inspect_link_attrs(attrs: &str) -> LinkAttrInfo<'_> {
    let mut info = LinkAttrInfo {
        is_preload_hint: false,
        is_stylesheet: false,
        is_alternate: false,
        disabled: false,
        is_webui_resource: false,
        href: None,
        nonce: None,
        crossorigin: None,
        integrity: None,
        referrerpolicy: None,
        fetchpriority: None,
        media: None,
    };
    for attr in HtmlAttrs::new(attrs) {
        let name = attr.name;
        let value = attr.value;
        if name.eq_ignore_ascii_case("rel") {
            if let Some(rel) = value {
                for token in rel.split_ascii_whitespace() {
                    if token.eq_ignore_ascii_case("stylesheet") {
                        info.is_stylesheet = true;
                    } else if token.eq_ignore_ascii_case("alternate") {
                        info.is_alternate = true;
                    } else if token.eq_ignore_ascii_case("preload")
                        || token.eq_ignore_ascii_case("modulepreload")
                    {
                        info.is_preload_hint = true;
                    }
                }
            }
        } else if name.eq_ignore_ascii_case("href") {
            info.href = value;
        } else if name.eq_ignore_ascii_case("nonce") {
            info.nonce = value;
        } else if name.eq_ignore_ascii_case("crossorigin") {
            info.crossorigin = Some(value);
        } else if name.eq_ignore_ascii_case("integrity") {
            info.integrity = value;
        } else if name.eq_ignore_ascii_case("referrerpolicy") {
            info.referrerpolicy = value;
        } else if name.eq_ignore_ascii_case("fetchpriority") {
            info.fetchpriority = value;
        } else if name.eq_ignore_ascii_case("media") {
            info.media = value;
        } else if name.eq_ignore_ascii_case("disabled") {
            info.disabled = true;
        } else if name.eq_ignore_ascii_case("data-webui-resource") {
            info.is_webui_resource = true;
        }
    }
    info
}

fn has_attr_ignore_case(attrs: &str, target: &str) -> bool {
    HtmlAttrs::new(attrs).any(|attr| attr.name.eq_ignore_ascii_case(target))
}

/// Write ` name="value"` escaping literal `"` to `&quot;` while preserving
/// existing HTML character references from the original serialized attribute.
fn write_double_quoted_attr(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    let bytes = value.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = webui_protocol::byte_scan::find_byte(b'"', &bytes[cursor..]) {
        let idx = cursor + rel;
        out.push_str(&value[cursor..idx]);
        out.push_str("&quot;");
        cursor = idx + 1;
    }
    out.push_str(&value[cursor..]);
    out.push('"');
}

fn write_style_preload_link(
    out: &mut String,
    info: &LinkAttrInfo<'_>,
    href: &str,
    response_nonce: Option<&str>,
) {
    out.push_str("<link rel=\"preload\" as=\"style\"");
    write_double_quoted_attr(out, "href", href);
    if let Some(crossorigin) = info.crossorigin {
        match crossorigin {
            Some(val) => write_double_quoted_attr(out, "crossorigin", val),
            None => out.push_str(" crossorigin"),
        }
    }
    if let Some(integrity) = info.integrity {
        write_double_quoted_attr(out, "integrity", integrity);
    }
    if let Some(referrerpolicy) = info.referrerpolicy {
        write_double_quoted_attr(out, "referrerpolicy", referrerpolicy);
    }
    if let Some(fetchpriority) = info.fetchpriority {
        write_double_quoted_attr(out, "fetchpriority", fetchpriority);
    }
    if let Some(media) = info.media {
        write_double_quoted_attr(out, "media", media);
    }
    // Preserve an authored nonce verbatim; attach the response CSP nonce only
    // for trusted compiler-generated style resources (`data-webui-resource`).
    if let Some(authored_nonce) = info.nonce {
        write_double_quoted_attr(out, "nonce", authored_nonce);
    } else if info.is_webui_resource {
        if let Some(nonce) = response_nonce {
            out.push_str(" nonce=\"");
            crate::html_encode::append_escaped_to_string(out, nonce);
            out.push('"');
        }
    }
    out.push('>');
}

fn find_gt(bytes: &[u8], pos: usize) -> usize {
    webui_protocol::byte_scan::find_byte(b'>', &bytes[pos..])
        .map_or(bytes.len(), |rel| pos + rel + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hoists_preloads_preserves_stylesheet_cascade_and_scopes_nonce_to_generated_resources() {
        let html = concat!(
            r#"<link rel="preload" as="image" href="/hero.webp">"#,
            r#"<link rel="modulepreload" href="/chart.js" nonce="authored">"#,
            r#"<link rel="stylesheet" href="/hero.css" crossorigin="anonymous" integrity="sha384-abc" media="screen">"#,
            r#"<link rel="stylesheet" href="/gen.css" data-webui-resource="my-card">"#,
            r#"<link rel="alternate stylesheet" href="/alt.css">"#,
            r#"<link rel="icon" href="/favicon.ico">"#,
            r#"<section>body</section>"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(html, Some("req-nonce"), &mut hoisted, &mut omitted);

        assert_eq!(
            hoisted,
            concat!(
                r#"<link rel="preload" as="image" href="/hero.webp">"#,
                r#"<link rel="modulepreload" href="/chart.js" nonce="authored">"#,
                r#"<link rel="preload" as="style" href="/hero.css" crossorigin="anonymous" integrity="sha384-abc" media="screen">"#,
                r#"<link rel="preload" as="style" href="/gen.css" nonce="req-nonce">"#,
            )
        );
        struct TestWriter<'a>(&'a mut String);
        impl ResponseWriter for TestWriter<'_> {
            fn write(&mut self, content: &str) -> Result<()> {
                self.0.push_str(content);
                Ok(())
            }
            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let mut kept = String::new();
        let mut sink = TestWriter(&mut kept);
        write_body_excluding_ranges(&mut sink, html, &omitted).expect("write body");
        // Stylesheets remain in place to preserve cascade order; only preload hints move.
        assert_eq!(
            kept,
            concat!(
                r#"<link rel="stylesheet" href="/hero.css" crossorigin="anonymous" integrity="sha384-abc" media="screen">"#,
                r#"<link rel="stylesheet" href="/gen.css" data-webui-resource="my-card">"#,
                r#"<link rel="alternate stylesheet" href="/alt.css">"#,
                r#"<link rel="icon" href="/favicon.ico">"#,
                r#"<section>body</section>"#,
            )
        );
    }

    #[test]
    fn keeps_shadow_stylesheet_in_shadow_dom_and_hoists_deduped_style_preload() {
        let html = concat!(
            r#"<my-card><template shadowrootmode="open">"#,
            r#"<link rel="stylesheet" href="/card.css" data-webui-resource="my-card">"#,
            r#"<p>A</p></template></my-card>"#,
            r#"<my-card><template shadowrootmode="open">"#,
            r#"<link rel="stylesheet" href="/card.css" data-webui-resource="my-card">"#,
            r#"<p>B</p></template></my-card>"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(html, Some("n1"), &mut hoisted, &mut omitted);

        assert_eq!(
            hoisted,
            r#"<link rel="preload" as="style" href="/card.css" nonce="n1">"#
        );
        assert!(omitted.is_empty());
    }

    #[test]
    fn handles_stray_attribute_separators_and_single_quoted_double_quotes() {
        let html = concat!(
            r#"<link rel="preload" / = href="/x.js" as="script">"#,
            r#"<link rel="stylesheet" href='/assets/a"b.css' media='screen and (min-width: 600px)'>"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(html, Some("req-nonce"), &mut hoisted, &mut omitted);

        assert_eq!(
            hoisted,
            concat!(
                r#"<link rel="preload" / = href="/x.js" as="script">"#,
                r#"<link rel="preload" as="style" href="/assets/a&quot;b.css" media="screen and (min-width: 600px)">"#,
            )
        );
        assert_eq!(omitted.len(), 1);
    }

    #[test]
    fn ignores_links_inside_comments_scripts_noscript_and_inert_templates() {
        let html = concat!(
            r#"<!-- <link rel="preload" href="/comment.js"> -->"#,
            r#"<script>const x = '<link rel="stylesheet" href="/script.css">';</script>"#,
            r#"<noscript><link rel="stylesheet" href="/nojs.css"></noscript>"#,
            r#"<link rel="stylesheet" href="/live.css">"#,
            r#"<my-card><template shadowrootmode="open">"#,
            r#"<noscript><link rel="stylesheet" href="/shadow-nojs.css"></noscript>"#,
            r#"<link rel="stylesheet" href="/shadow-live.css">"#,
            r#"</template></my-card>"#,
            r#"<template id="inert"><link rel="stylesheet" href="/inert.css"></template>"#,
            r#"<p>ok</p>"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(html, None, &mut hoisted, &mut omitted);
        assert_eq!(
            hoisted,
            concat!(
                r#"<link rel="preload" as="style" href="/live.css">"#,
                r#"<link rel="preload" as="style" href="/shadow-live.css">"#,
            )
        );
        assert!(omitted.is_empty());
    }

    #[test]
    fn enforces_html5_tag_open_and_non_self_closing_raw_text_and_template() {
        let html = concat!(
            r#"<p>Save <10% on men's coats &amp; we <3 WebUI's speed!</p>"#,
            r#"<link rel="stylesheet" href="/after-prose.css">"#,
            r#"<textarea /><link rel="preload" href="/inside-textarea.js"></textarea>"#,
            r#"<script /><link rel="preload" href="/inside-script.js"></script>"#,
            r#"<template id="x" /><link rel="preload" href="/inside-template.js"></template>"#,
            r#"<link rel="stylesheet" href="/after-inert.css">"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(html, None, &mut hoisted, &mut omitted);
        assert_eq!(
            hoisted,
            concat!(
                r#"<link rel="preload" as="style" href="/after-prose.css">"#,
                r#"<link rel="preload" as="style" href="/after-inert.css">"#,
            )
        );
        assert!(
            omitted.is_empty(),
            "inert/raw-text bytes inside <textarea />/<script />/<template /> must never be omitted"
        );
    }

    #[test]
    fn preserves_unquoted_trailing_slash_and_scans_past_self_closing_svg_title() {
        let html = concat!(
            r#"<svg><title/></svg>"#,
            r#"<svg><foreignObject><textarea><link rel="preload" as="script" href="/inside-fo-textarea.js"></textarea></foreignObject></svg>"#,
            r#"<link rel=stylesheet href=styles/theme/ >"#,
            r#"<link rel=stylesheet href=styles/dir/>"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(html, None, &mut hoisted, &mut omitted);
        assert_eq!(
            hoisted,
            concat!(
                r#"<link rel="preload" as="style" href="styles/theme/">"#,
                r#"<link rel="preload" as="style" href="styles/dir/">"#,
            )
        );
        assert!(
            omitted.is_empty(),
            "literal <link rel=\"preload\"> inside <svg><foreignObject><textarea> must stay intact"
        );
    }

    #[test]
    fn preserves_foreign_cdata_and_keeps_html_bogus_comment_first_gt() {
        let foreign_html = concat!(
            r#"<svg><![CDATA[a><link rel="preload" as="script" href="/in-svg.js">]]></svg>"#,
            r#"<svg><foreignObject><![CDATA[b><link rel="preload" as="script" href="/in-fo.js">]]></foreignObject></svg>"#,
            r#"<svg><foreignObject><div><![CDATA[c><link rel="preload" as="script" href="/in-fo-div.js">]]></div><![CDATA[d><link rel="preload" as="script" href="/after-fo-div.js">]]></foreignObject></svg>"#,
            r#"<div><![CDATA[e><link rel="preload" as="script" href="/in-html.js">]]></div>"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(foreign_html, None, &mut hoisted, &mut omitted);
        assert_eq!(
            hoisted,
            concat!(
                r#"<link rel="preload" as="script" href="/in-fo-div.js">"#,
                r#"<link rel="preload" as="script" href="/in-html.js">"#,
            )
        );
        assert_eq!(omitted.len(), 2);

        // Unterminated CDATA in foreign content runs to EOF without hoisting.
        let unterminated =
            r#"<svg><foreignObject><![CDATA[x><link rel="preload" as="script" href="/eof.js">"#;
        extract_hoisted_links(unterminated, None, &mut hoisted, &mut omitted);
        assert!(hoisted.is_empty());
        assert!(omitted.is_empty());
    }

    #[test]
    fn respects_html5_script_double_escaped_state_during_preload_hoisting() {
        let html = concat!(
            r#"<script><!-- <script>var a = 1;</script><link rel="preload" as="script" href="/inside-script.js"> --> </script>"#,
            r#"<link rel="preload" as="script" href="/after-script.js">"#,
            r#"<script><!-- <script> --> </script>"#,
            r#"<link rel="preload" as="script" href="/after-dash-exit.js">"#,
            r#"<script><!--> <script> </script>"#,
            r#"<link rel="preload" as="script" href="/after-abrupt-comment.js">"#,
        );
        let mut hoisted = String::new();
        let mut omitted = Vec::new();
        extract_hoisted_links(html, None, &mut hoisted, &mut omitted);
        assert_eq!(
            hoisted,
            concat!(
                r#"<link rel="preload" as="script" href="/after-script.js">"#,
                r#"<link rel="preload" as="script" href="/after-dash-exit.js">"#,
                r#"<link rel="preload" as="script" href="/after-abrupt-comment.js">"#,
            )
        );
        assert_eq!(omitted.len(), 3);
    }
}
