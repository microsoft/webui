// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time per-component CSS delivery strategy overrides authored directly
//! in `<tag>.html`.
//!
//! Supported top-level placeholders (or direct children of a sole root
//! `<template>` wrapper):
//! - `<link rel="stylesheet">` or `<link rel="stylesheet" href="./<tag>.css">`
//!   (or `href="<tag>.css"`) opts the component into [`CssStrategy::Link`].
//! - Empty `<style></style>` (whitespace-only body, no attributes) opts the
//!   component into [`CssStrategy::Style`].
//!
//! Any other `<link>` (different `rel`, external/other `href`, extra
//! attributes) or non-empty `<style>...</style>` is left untouched as literal
//! author markup.

use crate::diagnostic::{codes, Diagnostic};
use crate::html_parser::{
    find_comment_close, find_declaration_close, find_raw_text_end, is_raw_text_element,
    is_void_element, parse_tag, Tag,
};
use crate::{CssStrategy, ParserError, Result};

/// Parsed CSS delivery strategy override and the byte range to strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CssOverrideMatch {
    pub(crate) strategy: CssStrategy,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

#[derive(Clone, Copy)]
struct TopLevelScan {
    found: Option<CssOverrideMatch>,
    sole_template_inner: Option<(usize, usize)>,
}

/// Detect and validate an optional per-component CSS strategy placeholder in
/// `html`. Returns `Ok(None)` when no placeholder is present.
pub(crate) fn find_component_css_override(
    tag_name: &str,
    html: &str,
    has_paired_css: bool,
) -> Result<Option<CssOverrideMatch>> {
    if !may_contain_override_tag(html.as_bytes()) {
        return Ok(None);
    }

    let root = scan_range_for_override(tag_name, html, 0, html.len())?;
    let found = if root.found.is_some() {
        root.found
    } else if let Some((inner_start, inner_end)) = root.sole_template_inner {
        scan_range_for_override(tag_name, html, inner_start, inner_end)?.found
    } else {
        None
    };

    if let Some(matched) = found {
        if !has_paired_css {
            return Err(missing_css_diagnostic(tag_name, html, matched));
        }
    }

    Ok(found)
}

/// Remove the matched placeholder from `html`, collapsing its own blank line
/// when it sits alone on a line so rendered output stays identical to omitting
/// the placeholder.
#[must_use]
pub(crate) fn strip_css_override(html: &str, matched: CssOverrideMatch) -> String {
    let (cut_start, cut_end) = line_aware_cut_bounds(html, matched.start, matched.end);
    let mut out = String::with_capacity(html.len().saturating_sub(cut_end - cut_start));
    out.push_str(&html[..cut_start]);
    out.push_str(&html[cut_end..]);
    out
}

fn line_aware_cut_bounds(html: &str, start: usize, end: usize) -> (usize, usize) {
    let bytes = html.as_bytes();
    let mut line_start = start;
    while line_start > 0 && matches!(bytes[line_start - 1], b' ' | b'\t') {
        line_start -= 1;
    }
    let at_line_start = line_start == 0 || bytes[line_start - 1] == b'\n';

    let mut line_end = end;
    while line_end < bytes.len() && matches!(bytes[line_end], b' ' | b'\t') {
        line_end += 1;
    }
    if at_line_start && line_end < bytes.len() && bytes[line_end] == b'\r' {
        line_end += 1;
    }
    if at_line_start && line_end < bytes.len() && bytes[line_end] == b'\n' {
        return (line_start, line_end + 1);
    }
    if at_line_start && line_end == bytes.len() {
        return (line_start, line_end);
    }
    (start, end)
}

fn may_contain_override_tag(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if bytes[i] == b'<' {
            let rest = &bytes[i + 1..];
            if starts_with_tag(rest, b"link") || starts_with_tag(rest, b"style") {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn starts_with_tag(rest: &[u8], name: &[u8]) -> bool {
    rest.len() > name.len()
        && rest[..name.len()].eq_ignore_ascii_case(name)
        && matches!(rest[name.len()], b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/')
}

fn scan_range_for_override(
    tag_name: &str,
    html: &str,
    range_start: usize,
    range_end: usize,
) -> Result<TopLevelScan> {
    let bytes = html.as_bytes();
    let mut pos = range_start;
    let mut depth: usize = 0;
    let mut found: Option<CssOverrideMatch> = None;
    let mut top_level_elements: usize = 0;
    let mut sole_template_open_end: Option<usize> = None;
    let mut sole_template_inner: Option<(usize, usize)> = None;

    while pos < range_end {
        let Some(rel_lt) = bytes[pos..range_end].iter().position(|&b| b == b'<') else {
            break;
        };
        let tag_start = pos + rel_lt;
        let rest = &html[tag_start..range_end];

        if rest.starts_with("<!--") {
            match find_comment_close(rest) {
                Some(close) => pos = tag_start + close,
                None => break,
            }
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            match find_declaration_close(rest) {
                Some(close) => pos = tag_start + close,
                None => break,
            }
            continue;
        }
        if rest.starts_with("</") {
            let Some(close_rel) = bytes[tag_start..range_end].iter().position(|&b| b == b'>')
            else {
                break;
            };
            if depth > 0 {
                depth -= 1;
                if depth == 0 {
                    if let Some(open_end) = sole_template_open_end.take() {
                        if top_level_elements == 1 {
                            sole_template_inner = Some((open_end, tag_start));
                        }
                    }
                }
            }
            pos = tag_start + close_rel + 1;
            continue;
        }

        let Some(tag) = parse_tag(rest) else {
            pos = tag_start + 1;
            continue;
        };
        let open_end = tag_start + tag.close + 1;

        if depth == 0 {
            top_level_elements += 1;
            if top_level_elements > 1 {
                sole_template_inner = None;
                sole_template_open_end = None;
            }
        }

        if is_raw_text_element(tag.name) && !tag.self_closing {
            let raw_end = find_raw_text_end(&html[..range_end], tag.name, open_end);
            if raw_end >= range_end {
                break;
            }
            let Some(close_rel) = bytes[raw_end..range_end].iter().position(|&b| b == b'>') else {
                break;
            };
            let full_end = raw_end + close_rel + 1;
            if depth == 0 && tag.name.eq_ignore_ascii_case("style") {
                let inner = &html[open_end..raw_end];
                if is_empty_style_placeholder(&tag, inner) {
                    record_override(
                        &mut found,
                        tag_name,
                        html,
                        CssOverrideMatch {
                            strategy: CssStrategy::Style,
                            start: tag_start,
                            end: full_end,
                        },
                    )?;
                }
            }
            pos = full_end;
            continue;
        }

        if depth == 0 && is_link_override_placeholder(&tag, tag_name) {
            record_override(
                &mut found,
                tag_name,
                html,
                CssOverrideMatch {
                    strategy: CssStrategy::Link,
                    start: tag_start,
                    end: open_end,
                },
            )?;
        } else if depth == 0
            && top_level_elements == 1
            && !tag.self_closing
            && tag.name.eq_ignore_ascii_case("template")
        {
            sole_template_open_end = Some(open_end);
        }

        if !tag.self_closing && !is_void_element(tag.name) {
            depth += 1;
        }
        pos = open_end;
    }

    Ok(TopLevelScan {
        found,
        sole_template_inner,
    })
}

fn record_override(
    slot: &mut Option<CssOverrideMatch>,
    tag_name: &str,
    html: &str,
    next: CssOverrideMatch,
) -> Result<()> {
    if let Some(first) = *slot {
        return Err(duplicate_override_diagnostic(tag_name, html, first, next));
    }
    *slot = Some(next);
    Ok(())
}

fn is_empty_style_placeholder(tag: &Tag<'_>, inner: &str) -> bool {
    tag.attrs().next().is_none() && inner.trim().is_empty()
}

fn is_link_override_placeholder(tag: &Tag<'_>, component_tag: &str) -> bool {
    if !tag.name.eq_ignore_ascii_case("link") {
        return false;
    }
    let mut has_stylesheet_rel = false;
    let mut href_value: Option<&str> = None;

    for attr in tag.attrs() {
        if attr.name.eq_ignore_ascii_case("rel") {
            let Some(val) = attr.value else {
                return false;
            };
            if val
                .split_ascii_whitespace()
                .any(|tok| tok.eq_ignore_ascii_case("stylesheet"))
            {
                has_stylesheet_rel = true;
            } else {
                return false;
            }
        } else if attr.name.eq_ignore_ascii_case("href") {
            let Some(val) = attr.value else {
                return false;
            };
            if href_value.is_some() {
                return false;
            }
            href_value = Some(val.trim());
        } else {
            return false;
        }
    }

    if !has_stylesheet_rel {
        return false;
    }

    match href_value {
        None => true,
        Some(href) => matches_paired_css_href(href, component_tag),
    }
}

fn matches_paired_css_href(href: &str, component_tag: &str) -> bool {
    let trimmed = href.strip_prefix("./").unwrap_or(href);
    let Some(stem) = trimmed.strip_suffix(".css") else {
        return false;
    };
    stem == component_tag
}

#[cold]
#[inline(never)]
fn duplicate_override_diagnostic(
    tag_name: &str,
    html: &str,
    first: CssOverrideMatch,
    second: CssOverrideMatch,
) -> ParserError {
    let snippet = html[second.start..second.end].trim();
    let first_label = strategy_placeholder_label(first.strategy);
    let second_label = strategy_placeholder_label(second.strategy);
    let title = if first.strategy == second.strategy {
        format!(
            "component <{tag_name}> declares duplicate CSS strategy placeholder ({first_label})"
        )
    } else {
        format!(
            "component <{tag_name}> declares multiple CSS strategy placeholders ({first_label} and {second_label})"
        )
    };
    let diag = Diagnostic::error(title)
        .code(codes::INVALID_COMPONENT_CSS_OVERRIDE)
        .component(tag_name)
        .at_offset(html, second.start)
        .snippet(snippet)
        .help(format!(
            "keep at most one CSS strategy placeholder per component: `<link rel=\"stylesheet\">` (or `<link rel=\"stylesheet\" href=\"./{tag_name}.css\">`) for external link delivery, or empty `<style></style>` for inline delivery"
        ));
    ParserError::Template(Box::new(diag))
}

#[cold]
#[inline(never)]
fn missing_css_diagnostic(tag_name: &str, html: &str, matched: CssOverrideMatch) -> ParserError {
    let snippet = html[matched.start..matched.end].trim();
    let diag = Diagnostic::error(format!(
        "component <{tag_name}> declares a CSS strategy placeholder without a paired `{tag_name}.css` file"
    ))
    .code(codes::INVALID_COMPONENT_CSS_OVERRIDE)
    .component(tag_name)
    .at_offset(html, matched.start)
    .snippet(snippet)
    .help(format!(
        "add `{tag_name}.css` alongside `{tag_name}.html`, or remove the `{snippet}` placeholder"
    ));
    ParserError::Template(Box::new(diag))
}

#[cold]
fn strategy_placeholder_label(strategy: CssStrategy) -> &'static str {
    match strategy {
        CssStrategy::Link => "<link rel=\"stylesheet\">",
        CssStrategy::Style => "<style></style>",
        CssStrategy::Module => "module",
    }
}
