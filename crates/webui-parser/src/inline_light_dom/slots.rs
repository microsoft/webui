// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time Light DOM `<slot>` scanning and call-site child distribution.
//!
//! All HTML scans and child projections are iterative (zero recursion, zero
//! regex) and preserve strict lexical scope isolation: caller slotted children
//! remain in the caller's scope while `<slot>` fallback markup is rewritten in
//! the callee's prop scope.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

use crate::diagnostic::{codes, Diagnostic};
use crate::html_parser::{Element, Event, Walker};
use crate::plugin::webui::MarkupNamespace;
use crate::{HtmlParser, ParserError, Result};

/// Summary of static `<slot>` declarations inside one Light DOM template.
#[derive(Debug, Default, Clone)]
pub(crate) struct SlotCatalog {
    pub(crate) has_any: bool,
    pub(crate) has_default: bool,
    pub(crate) named: BTreeSet<String>,
}

/// Distributed call-site children and their exact relative stylesheet sites.
#[derive(Debug, Default)]
pub(crate) struct CallSiteSlots {
    pub(crate) default_html: Option<String>,
    pub(crate) default_styles: Vec<(usize, String)>,
    pub(crate) named_html: HashMap<String, String>,
    pub(crate) named_styles: HashMap<String, Vec<(usize, String)>>,
}

/// Authored source location context for call-site slot diagnostics.
#[derive(Clone, Copy)]
pub(crate) struct SlotDiagContext<'a> {
    pub(crate) caller_tag: &'a str,
    pub(crate) callee_tag: &'a str,
    pub(crate) caller_source: &'a str,
    pub(crate) call_site_offset: usize,
}

/// Scan `body_html` for `<slot>` elements and validate static Light DOM slot rules.
pub(crate) fn scan_slots(
    component_tag: &str,
    body_html: &str,
    authored_source: Option<&str>,
) -> Result<SlotCatalog> {
    if !contains_ascii_case_insensitive(body_html, b"<slot") {
        return Ok(SlotCatalog::default());
    }

    enum Op {
        Range(Range<usize>, MarkupNamespace),
        ExitLoop,
        ExitSlot,
    }

    let mut catalog = SlotCatalog::default();
    let mut loop_depth = 0usize;
    let mut slot_depth = 0usize;
    let mut slot_ordinal = 0usize;
    let mut ops = vec![Op::Range(0..body_html.len(), MarkupNamespace::Html)];

    while let Some(op) = ops.pop() {
        match op {
            Op::ExitLoop => {
                loop_depth = loop_depth.saturating_sub(1);
            }
            Op::ExitSlot => {
                slot_depth = slot_depth.saturating_sub(1);
            }
            Op::Range(range, ns) => {
                for event in Walker::new_range_in_namespace(body_html, range.start, range.end, ns) {
                    let Event::Element(el) = event else {
                        continue;
                    };
                    let tail = el.close_end()..range.end;
                    if !tail.is_empty() {
                        ops.push(Op::Range(tail, ns));
                    }
                    if el.name() == "for" {
                        if !el.self_closing() {
                            ops.push(Op::ExitLoop);
                            ops.push(Op::Range(el.inner(), ns));
                            loop_depth += 1;
                        }
                        break;
                    }
                    if el.name().eq_ignore_ascii_case("slot") {
                        if slot_depth > 0 {
                            let (diag_src, diag_off) = resolve_slot_diagnostic_site(
                                body_html,
                                authored_source,
                                el.start,
                                slot_ordinal,
                            );
                            return Err(invalid_light_slot_error(
                                component_tag,
                                diag_src,
                                diag_off,
                                "nested `<slot>` inside `<slot>` fallback content is not supported",
                                "move the nested `<slot>` outside the outer `<slot>` fallback or compose separate named slots",
                            ));
                        }
                        validate_and_record_slot(
                            component_tag,
                            (body_html, authored_source),
                            &el,
                            (loop_depth, slot_ordinal),
                            &mut catalog,
                        )?;
                        slot_ordinal += 1;
                        if !el.self_closing() {
                            let inner = el.inner();
                            if !inner.is_empty() {
                                ops.push(Op::ExitSlot);
                                ops.push(Op::Range(inner, ns));
                                slot_depth += 1;
                            }
                        }
                        break;
                    }
                    if !el.self_closing()
                        && !(ns.is_html_context() && (el.is_void() || is_raw_text_tag(el.name())))
                    {
                        let inner = el.inner();
                        if !inner.is_empty() {
                            let child_ns = ns.child_for_element(
                                el.name(),
                                el.attrs().map(|a| (a.name, a.value)),
                            );
                            ops.push(Op::Range(inner, child_ns));
                        }
                    }
                    break;
                }
            }
        }
    }

    Ok(catalog)
}

fn validate_and_record_slot(
    component_tag: &str,
    (body_html, authored_source): (&str, Option<&str>),
    el: &Element<'_>,
    (loop_depth, slot_ordinal): (usize, usize),
    catalog: &mut SlotCatalog,
) -> Result<()> {
    let (diag_src, diag_off) =
        resolve_slot_diagnostic_site(body_html, authored_source, el.start, slot_ordinal);
    if loop_depth > 0 {
        return Err(invalid_light_slot_error(
            component_tag,
            diag_src,
            diag_off,
            "Light DOM `<slot>` cannot appear inside `<for>`",
            "move `<slot>` outside `<for>` or project the repeated list from the caller",
        ));
    }

    let mut slot_name: Option<String> = None;
    for attr in el.attrs() {
        let base = attr.name.trim_prefix([':', '?']);
        if !base.eq_ignore_ascii_case("name") || attr.name != base {
            return Err(invalid_light_slot_error(
                component_tag,
                diag_src,
                diag_off,
                &format!(
                    "unsupported attribute `{}` on Light DOM `<slot>`",
                    attr.name
                ),
                "Light DOM `<slot>` supports only a static `name=\"...\"` attribute",
            ));
        }
        let Some(raw_val) = attr.value else {
            return Err(invalid_light_slot_error(
                component_tag,
                diag_src,
                diag_off,
                "Light DOM `<slot name>` requires a non-empty static name",
                "specify a static name such as `<slot name=\"header\"></slot>` or omit `name` for the default slot",
            ));
        };
        if HtmlParser::contains_handlebars(raw_val) {
            return Err(invalid_light_slot_error(
                component_tag,
                diag_src,
                diag_off,
                "Light DOM `<slot name>` must be a static string, not a dynamic binding",
                "replace `name=\"{{...}}\"` with static named `<slot>`s gated by `<if>`",
            ));
        }
        let decoded = html_escape::decode_html_entities(raw_val).into_owned();
        if decoded.is_empty() {
            return Err(invalid_light_slot_error(
                component_tag,
                diag_src,
                diag_off,
                "Light DOM `<slot name>` cannot be empty",
                "omit `name` for the default `<slot>`, or provide a non-empty slot name",
            ));
        }
        slot_name = Some(decoded);
    }

    catalog.has_any = true;
    match slot_name {
        None => {
            if catalog.has_default {
                return Err(duplicate_light_slot_error(
                    component_tag,
                    diag_src,
                    diag_off,
                    "default",
                ));
            }
            catalog.has_default = true;
        }
        Some(name) => {
            if !catalog.named.insert(name.clone()) {
                return Err(duplicate_light_slot_error(
                    component_tag,
                    diag_src,
                    diag_off,
                    &name,
                ));
            }
        }
    }
    Ok(())
}

/// Partition direct children at a component call site into default and named
/// slots, remapping any nested child fragment stylesheet sites to their exact
/// relative byte offsets inside each slot bucket.
pub(crate) fn distribute_call_site_children(
    diag: SlotDiagContext<'_>,
    (inner_html, initial_ns): (&str, MarkupNamespace),
    inner_styles: &[(usize, String)],
    catalog: &SlotCatalog,
    require_all_slotted: bool,
) -> Result<CallSiteSlots> {
    if inner_html.is_empty() {
        return Ok(CallSiteSlots::default());
    }

    let mut default_buf = String::new();
    let mut default_styles: Vec<(usize, String)> = Vec::new();
    let mut has_non_ws_default = false;
    let mut named_html: HashMap<String, String> = HashMap::new();
    let mut named_styles: HashMap<String, Vec<(usize, String)>> = HashMap::new();
    let mut style_cursor = 0usize;
    let mut pos = 0usize;

    for event in Walker::new_range_in_namespace(inner_html, 0, inner_html.len(), initial_ns) {
        match event {
            Event::Comment(r) => {
                collect_styles_in_range(
                    inner_styles,
                    &mut style_cursor,
                    r.end,
                    default_buf.len(),
                    &mut default_styles,
                );
                pos = r.end;
            }
            Event::Declaration(r) | Event::ClosingTag(r) => {
                let base = default_buf.len();
                remap_styles_in_span(
                    inner_styles,
                    &mut style_cursor,
                    r.start..r.end,
                    base,
                    &mut default_styles,
                );
                default_buf.push_str(&inner_html[r.clone()]);
                has_non_ws_default = true;
                pos = r.end;
            }
            Event::Text(text) => {
                let t_start = pos;
                let t_end = t_start + text.len();
                let base = default_buf.len();
                remap_styles_in_span(
                    inner_styles,
                    &mut style_cursor,
                    t_start..t_end,
                    base,
                    &mut default_styles,
                );
                default_buf.push_str(text);
                if !text.is_empty() && !crate::is_formatting_whitespace(text) {
                    has_non_ws_default = true;
                }
                pos = t_end;
            }
            Event::Element(el) => {
                distribute_child_element(
                    diag,
                    inner_html,
                    &el,
                    catalog,
                    &mut DistributionState {
                        inner_styles,
                        style_cursor: &mut style_cursor,
                        default_buf: &mut default_buf,
                        default_styles: &mut default_styles,
                        has_non_ws_default: &mut has_non_ws_default,
                        named_html: &mut named_html,
                        named_styles: &mut named_styles,
                    },
                )?;
                pos = el.close_end();
            }
        }
    }
    collect_styles_in_range(
        inner_styles,
        &mut style_cursor,
        usize::MAX,
        default_buf.len(),
        &mut default_styles,
    );

    let default_html = if has_non_ws_default {
        if require_all_slotted && !catalog.has_default {
            return Err(unslotted_light_content_error(diag));
        }
        Some(default_buf)
    } else {
        None
    };

    Ok(CallSiteSlots {
        default_html,
        default_styles,
        named_html,
        named_styles,
    })
}

struct DistributionState<'a> {
    inner_styles: &'a [(usize, String)],
    style_cursor: &'a mut usize,
    default_buf: &'a mut String,
    default_styles: &'a mut Vec<(usize, String)>,
    has_non_ws_default: &'a mut bool,
    named_html: &'a mut HashMap<String, String>,
    named_styles: &'a mut HashMap<String, Vec<(usize, String)>>,
}

fn distribute_child_element(
    diag: SlotDiagContext<'_>,
    inner_html: &str,
    el: &Element<'_>,
    catalog: &SlotCatalog,
    state: &mut DistributionState<'_>,
) -> Result<()> {
    let mut slot_attr = None;
    for attr in el.attrs() {
        let base = attr.name.trim_prefix([':', '?']);
        if base.eq_ignore_ascii_case("slot") {
            if attr.name != base || attr.value.is_some_and(HtmlParser::contains_handlebars) {
                return Err(invalid_light_slot_error(
                    diag.caller_tag,
                    diag.caller_source,
                    diag.call_site_offset,
                    "Light DOM `slot` attribute on projected child must be a static string",
                    "use a static `slot=\"name\"` attribute",
                ));
            }
            slot_attr = Some((attr.raw_range.clone(), attr.value.unwrap_or_default()));
            break;
        }
    }

    let Some((raw_range, raw_name)) = slot_attr else {
        let base = state.default_buf.len();
        remap_styles_in_span(
            state.inner_styles,
            state.style_cursor,
            el.start..el.close_end(),
            base,
            state.default_styles,
        );
        state
            .default_buf
            .push_str(&inner_html[el.start..el.close_end()]);
        *state.has_non_ws_default = true;
        return Ok(());
    };

    let decoded = html_escape::decode_html_entities(raw_name).into_owned();
    let (projected, offset_mode) = strip_slot_attr_or_unwrap_template(inner_html, el, raw_range);
    if decoded.is_empty() {
        let base = state.default_buf.len();
        remap_slotted_element_styles(
            state.inner_styles,
            state.style_cursor,
            el,
            offset_mode,
            (base, state.default_styles),
        );
        state.default_buf.push_str(&projected);
        *state.has_non_ws_default = true;
        return Ok(());
    }

    if !catalog.named.contains(&decoded) {
        return Err(unknown_slot_name_error(diag, &decoded, &catalog.named));
    }

    let entry = state.named_html.entry(decoded.clone()).or_default();
    let base = entry.len();
    let style_entry = state.named_styles.entry(decoded).or_default();
    remap_slotted_element_styles(
        state.inner_styles,
        state.style_cursor,
        el,
        offset_mode,
        (base, style_entry),
    );
    entry.push_str(&projected);
    Ok(())
}

enum SlotOffsetMode {
    UnwrappedTemplate { inner_start: usize },
    StrippedAttr { attr_end_abs: usize, removed: usize },
}

fn strip_slot_attr_or_unwrap_template(
    source: &str,
    el: &Element<'_>,
    attr_raw_range: Range<usize>,
) -> (String, SlotOffsetMode) {
    if el.name().eq_ignore_ascii_case("template") && el.attrs().count() == 1 {
        return (
            source[el.inner()].to_string(),
            SlotOffsetMode::UnwrappedTemplate {
                inner_start: el.content_start,
            },
        );
    }
    let opening = el.opening();
    let mut attr_start = attr_raw_range.start;
    while attr_start > 0 && opening.as_bytes()[attr_start - 1].is_ascii_whitespace() {
        attr_start -= 1;
    }
    let removed = attr_raw_range.end - attr_start;
    let mut out = String::with_capacity(el.close_end() - el.start);
    out.push_str(&opening[..attr_start]);
    out.push_str(&opening[attr_raw_range.end..]);
    out.push_str(&source[el.content_start..el.close_end()]);
    (
        out,
        SlotOffsetMode::StrippedAttr {
            attr_end_abs: el.start + attr_raw_range.end,
            removed,
        },
    )
}

fn collect_styles_in_range(
    styles: &[(usize, String)],
    cursor: &mut usize,
    up_to: usize,
    dest_offset: usize,
    out: &mut Vec<(usize, String)>,
) {
    while *cursor < styles.len() && styles[*cursor].0 < up_to {
        out.push((dest_offset, styles[*cursor].1.clone()));
        *cursor += 1;
    }
}

fn remap_styles_in_span(
    styles: &[(usize, String)],
    cursor: &mut usize,
    span: Range<usize>,
    dest_base: usize,
    out: &mut Vec<(usize, String)>,
) {
    while *cursor < styles.len() && styles[*cursor].0 < span.end {
        let (off, ref tag) = styles[*cursor];
        let rel = off.saturating_sub(span.start);
        out.push((dest_base + rel, tag.clone()));
        *cursor += 1;
    }
}

fn remap_slotted_element_styles(
    styles: &[(usize, String)],
    cursor: &mut usize,
    el: &Element<'_>,
    mode: SlotOffsetMode,
    (dest_base, out): (usize, &mut Vec<(usize, String)>),
) {
    while *cursor < styles.len() && styles[*cursor].0 < el.close_end() {
        let (off, ref tag) = styles[*cursor];
        let rel = match mode {
            SlotOffsetMode::UnwrappedTemplate { inner_start } => off.saturating_sub(inner_start),
            SlotOffsetMode::StrippedAttr {
                attr_end_abs,
                removed,
            } => {
                let raw_rel = off.saturating_sub(el.start);
                if off >= attr_end_abs {
                    raw_rel.saturating_sub(removed)
                } else {
                    raw_rel
                }
            }
        };
        out.push((dest_base + rel, tag.clone()));
        *cursor += 1;
    }
}

/// Check that `slotted_html` does not reference any identifier in `callee_loop_vars`.
pub(crate) fn check_slotted_no_loop_capture(
    slotted_html: &str,
    callee_loop_vars: &[String],
    condition_parser: &crate::ConditionParser,
) -> bool {
    if callee_loop_vars.is_empty() || slotted_html.is_empty() {
        return true;
    }
    let Some(roots) = super::rewrite::collect_free_roots(slotted_html, condition_parser) else {
        return false;
    };
    !callee_loop_vars.iter().any(|v| roots.contains(v))
}

fn resolve_slot_diagnostic_site<'a>(
    body_html: &'a str,
    authored_source: Option<&'a str>,
    body_offset: usize,
    slot_ordinal: usize,
) -> (&'a str, usize) {
    let Some(authored) = authored_source else {
        return (body_html, body_offset);
    };
    let mut stack = Vec::with_capacity(8);
    stack.push((0..authored.len(), MarkupNamespace::Html));
    let mut seen = 0usize;
    while let Some((range, ns)) = stack.pop() {
        for event in Walker::new_range_in_namespace(authored, range.start, range.end, ns) {
            let Event::Element(el) = event else {
                continue;
            };
            let tail = el.close_end()..range.end;
            if !tail.is_empty() {
                stack.push((tail, ns));
            }
            if el.name().eq_ignore_ascii_case("slot") {
                if seen == slot_ordinal {
                    return (authored, el.start);
                }
                seen += 1;
                break;
            }
            if !el.self_closing()
                && !(ns.is_html_context() && (el.is_void() || is_raw_text_tag(el.name())))
            {
                let inner = el.inner();
                if !inner.is_empty() {
                    let child_ns =
                        ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                    stack.push((inner, child_ns));
                }
            }
            break;
        }
    }
    (body_html, body_offset)
}

/// Map the `call_ordinal`-th `<callee_tag>` call site back to the caller's
/// authored source so `unknown-slot-name` and `unslotted-light-content` report
/// authored line/column/snippet offsets even after comment stripping or root
/// `<template>` unwrapping.
pub(crate) fn resolve_call_site_diagnostic_site<'a>(
    caller_source: &'a str,
    authored_source: Option<&'a str>,
    callee_tag: &str,
    fallback_offset: usize,
    call_ordinal: usize,
) -> (&'a str, usize) {
    let Some(authored) = authored_source else {
        return (caller_source, fallback_offset);
    };
    let mut stack = Vec::with_capacity(8);
    stack.push((0..authored.len(), MarkupNamespace::Html));
    let mut seen = 0usize;
    while let Some((range, ns)) = stack.pop() {
        for event in Walker::new_range_in_namespace(authored, range.start, range.end, ns) {
            let Event::Element(el) = event else {
                continue;
            };
            let tail = el.close_end()..range.end;
            if !tail.is_empty() {
                stack.push((tail, ns));
            }
            if el.name().eq_ignore_ascii_case(callee_tag) {
                if seen == call_ordinal {
                    return (authored, el.start);
                }
                seen += 1;
            }
            if !el.self_closing()
                && !(ns.is_html_context() && (el.is_void() || is_raw_text_tag(el.name())))
            {
                let inner = el.inner();
                if !inner.is_empty() {
                    let child_ns =
                        ns.child_for_element(el.name(), el.attrs().map(|a| (a.name, a.value)));
                    stack.push((inner, child_ns));
                }
            }
            break;
        }
    }
    (caller_source, fallback_offset)
}

fn line_snippet_at(source: &str, offset: usize) -> String {
    let clamped = offset.min(source.len());
    let start = source[..clamped].rfind('\n').map_or(0, |n| n + 1);
    let end = source[clamped..]
        .find('\n')
        .map_or(source.len(), |n| clamped + n);
    let line = source[start..end].trim();
    if line.chars().count() > 80 {
        let truncated: String = line.chars().take(80).collect();
        format!("{truncated}…")
    } else {
        line.to_string()
    }
}

pub(crate) fn contains_ascii_case_insensitive(haystack: &str, needle_lower: &[u8]) -> bool {
    let bytes = haystack.as_bytes();
    if bytes.len() < needle_lower.len() {
        return false;
    }
    bytes
        .windows(needle_lower.len())
        .any(|win| win.eq_ignore_ascii_case(needle_lower))
}

fn is_raw_text_tag(name: &str) -> bool {
    name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("textarea")
        || name.eq_ignore_ascii_case("title")
}

#[cold]
#[inline(never)]
fn invalid_light_slot_error(
    component: &str,
    source: &str,
    offset: usize,
    title: &str,
    help: &str,
) -> ParserError {
    Diagnostic::error(title)
        .code(codes::INVALID_LIGHT_SLOT)
        .component(component)
        .element("slot")
        .at_offset(source, offset)
        .snippet(line_snippet_at(source, offset))
        .help(help)
        .into()
}

#[cold]
#[inline(never)]
fn duplicate_light_slot_error(
    component: &str,
    source: &str,
    offset: usize,
    name: &str,
) -> ParserError {
    Diagnostic::error(format!("duplicate Light DOM `<slot>` for `{name}`"))
        .code(codes::DUPLICATE_LIGHT_SLOT)
        .component(component)
        .element("slot")
        .at_offset(source, offset)
        .snippet(line_snippet_at(source, offset))
        .help("declare at most one `<slot>` per slot name in a Light DOM template")
        .into()
}

#[cold]
#[inline(never)]
fn unknown_slot_name_error(
    diag: SlotDiagContext<'_>,
    slot_name: &str,
    available: &BTreeSet<String>,
) -> ParserError {
    let mut help = if available.is_empty() {
        format!(
            "<{}> defines no named `<slot name=\"...\">` targets",
            diag.callee_tag
        )
    } else {
        let list: Vec<&str> = available.iter().map(String::as_str).collect();
        format!(
            "available named slots on <{}>: {}",
            diag.callee_tag,
            list.join(", ")
        )
    };
    if let Some(suggestion) =
        crate::suggest::closest_match(slot_name, available.iter().map(String::as_str))
    {
        help = format!("did you mean `slot=\"{suggestion}\"`? {help}");
    }
    Diagnostic::error(format!(
        "unknown slot `{slot_name}` passed to <{}>",
        diag.callee_tag
    ))
    .code(codes::UNKNOWN_SLOT_NAME)
    .component(diag.caller_tag)
    .element(diag.callee_tag)
    .at_offset(diag.caller_source, diag.call_site_offset)
    .snippet(format!("slot=\"{slot_name}\""))
    .help(help)
    .into()
}

#[cold]
#[inline(never)]
fn unslotted_light_content_error(diag: SlotDiagContext<'_>) -> ParserError {
    Diagnostic::error(format!(
        "<{}> has no default `<slot>` to receive child content",
        diag.callee_tag
    ))
    .code(codes::UNSLOTTED_LIGHT_CONTENT)
    .component(diag.caller_tag)
    .element(diag.callee_tag)
    .at_offset(diag.caller_source, diag.call_site_offset)
    .snippet(line_snippet_at(diag.caller_source, diag.call_site_offset))
    .help(format!(
        "add `<slot></slot>` inside `{}.html` or move children into a named `slot=\"...\"`",
        diag.callee_tag
    ))
    .into()
}
