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

use crate::html_encode::encode_safe;
use crate::{ResponseWriter, Result};

/// Fast byte check avoiding a full scan for boundaries with no `<link` tags.
#[inline]
fn may_contain_link_tag(html: &str) -> bool {
    let bytes = html.as_bytes();
    let mut pos = 0;
    while let Some(rel) = memchr::memchr(b'<', &bytes[pos..]) {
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

#[derive(PartialEq, Eq)]
struct StylePreloadKey<'a> {
    href: &'a str,
    media: Option<&'a str>,
    crossorigin: Option<Option<&'a str>>,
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
    let mut template_stack: Vec<bool> = Vec::new(); // true = shadowrootmode, false = inert
    let mut shadow_depth = 0usize;
    let mut inert_depth = 0usize;
    let mut preloaded_styles: Vec<StylePreloadKey<'_>> = Vec::new();

    while index < bytes.len() {
        let Some(rel) = memchr::memchr(b'<', &bytes[index..]) else {
            break;
        };
        index += rel;
        let rem = &bytes[index..];

        if rem.starts_with(b"<!--") {
            index = find_comment_end(bytes, index + 4);
            continue;
        }
        if rem.starts_with(b"<!") || rem.starts_with(b"<?") {
            index = find_gt(bytes, index + 2);
            continue;
        }

        let Some(tag) = parse_open_or_close_tag(html, index) else {
            index += 1;
            continue;
        };

        if tag.closing {
            if tag.name.eq_ignore_ascii_case("template") {
                if let Some(is_shadow) = template_stack.pop() {
                    if is_shadow {
                        shadow_depth = shadow_depth.saturating_sub(1);
                    } else {
                        inert_depth = inert_depth.saturating_sub(1);
                    }
                }
            }
            index = tag.end;
            continue;
        }

        if is_raw_text_tag(tag.name) {
            if tag.name.eq_ignore_ascii_case("plaintext") {
                break;
            }
            if !tag.self_closing || tag.name.eq_ignore_ascii_case("noscript") {
                index = find_raw_text_close(bytes, tag.end, tag.name);
                continue;
            }
        }

        if tag.name.eq_ignore_ascii_case("template") && !tag.self_closing {
            let is_shadow = has_attr_ignore_case(tag.attrs, "shadowrootmode");
            template_stack.push(is_shadow);
            if is_shadow {
                shadow_depth += 1;
            } else {
                inert_depth += 1;
            }
            index = tag.end;
            continue;
        }

        if inert_depth == 0 && tag.name.eq_ignore_ascii_case("link") {
            let info = inspect_link_attrs(tag.attrs);
            if info.is_stylesheet && !info.is_alternate && !info.disabled {
                if let Some(href) = info.href.filter(|h| !h.is_empty()) {
                    let dedup_key = StylePreloadKey {
                        href,
                        media: info.media,
                        crossorigin: info.crossorigin,
                    };
                    if !preloaded_styles.contains(&dedup_key) {
                        preloaded_styles.push(dedup_key);
                        write_style_preload_link(hoisted_links, &info, href, nonce);
                    }
                }
            } else if shadow_depth == 0 && info.is_preload_hint {
                hoisted_links.push_str(&html[index..tag.end]);
                omitted_ranges.push(index..tag.end);
            }
        }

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

struct ParsedTag<'a> {
    name: &'a str,
    attrs: &'a str,
    closing: bool,
    self_closing: bool,
    end: usize,
}

fn parse_open_or_close_tag(html: &str, start: usize) -> Option<ParsedTag<'_>> {
    let bytes = html.as_bytes();
    let mut cursor = start + 1;
    let closing = bytes.get(cursor) == Some(&b'/');
    if closing {
        cursor += 1;
    }
    let name_start = cursor;
    while cursor < bytes.len()
        && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'-' || bytes[cursor] == b':')
    {
        cursor += 1;
    }
    if cursor == name_start {
        return None;
    }
    let name = &html[name_start..cursor];
    let attrs_start = cursor;
    let mut quote = 0u8;
    while cursor < bytes.len() {
        let b = bytes[cursor];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            let self_closing = !closing && cursor > attrs_start && bytes[cursor - 1] == b'/';
            let attrs_end = if self_closing { cursor - 1 } else { cursor };
            return Some(ParsedTag {
                name,
                attrs: &html[attrs_start..attrs_end],
                closing,
                self_closing,
                end: cursor + 1,
            });
        }
        cursor += 1;
    }
    None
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
    for_each_attr(attrs, |name, value| {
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
    });
    info
}

fn has_attr_ignore_case(attrs: &str, target: &str) -> bool {
    let mut found = false;
    for_each_attr(attrs, |name, _| {
        if name.eq_ignore_ascii_case(target) {
            found = true;
        }
    });
    found
}

fn for_each_attr<'a>(attrs: &'a str, mut visit: impl FnMut(&'a str, Option<&'a str>)) {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == name_start {
            // Skip stray `=` so every loop iteration strictly advances.
            i += 1;
            continue;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = &attrs[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                Some(val)
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                Some(&attrs[val_start..i])
            }
        } else {
            None
        };
        visit(name, value);
    }
}

/// Write ` name="value"` escaping literal `"` to `&quot;` while preserving
/// existing HTML character references from the original serialized attribute.
fn write_double_quoted_attr(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    let bytes = value.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = memchr::memchr(b'"', &bytes[cursor..]) {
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
            out.push_str(&encode_safe(nonce));
            out.push('"');
        }
    }
    out.push('>');
}

fn is_raw_text_tag(name: &str) -> bool {
    name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("textarea")
        || name.eq_ignore_ascii_case("title")
        || name.eq_ignore_ascii_case("xmp")
        || name.eq_ignore_ascii_case("iframe")
        || name.eq_ignore_ascii_case("noembed")
        || name.eq_ignore_ascii_case("noframes")
        || name.eq_ignore_ascii_case("noscript")
        || name.eq_ignore_ascii_case("plaintext")
}

fn find_comment_end(bytes: &[u8], mut pos: usize) -> usize {
    while pos + 2 < bytes.len() {
        if let Some(rel) = memchr::memchr(b'-', &bytes[pos..]) {
            let idx = pos + rel;
            if idx + 2 < bytes.len() && bytes[idx + 1] == b'-' && bytes[idx + 2] == b'>' {
                return idx + 3;
            }
            pos = idx + 1;
        } else {
            return bytes.len();
        }
    }
    bytes.len()
}

fn find_gt(bytes: &[u8], pos: usize) -> usize {
    memchr::memchr(b'>', &bytes[pos..]).map_or(bytes.len(), |rel| pos + rel + 1)
}

fn find_raw_text_close(bytes: &[u8], mut pos: usize, tag_name: &str) -> usize {
    let tag_bytes = tag_name.as_bytes();
    while let Some(rel) = memchr::memchr(b'<', &bytes[pos..]) {
        let idx = pos + rel;
        let name_start = idx + 2;
        if bytes.get(idx + 1) == Some(&b'/')
            && bytes.len() >= name_start + tag_bytes.len()
            && bytes[name_start..name_start + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
        {
            let after = name_start + tag_bytes.len();
            if bytes
                .get(after)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
            {
                return find_gt(bytes, after);
            }
        }
        pos = idx + 1;
    }
    bytes.len()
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
}
