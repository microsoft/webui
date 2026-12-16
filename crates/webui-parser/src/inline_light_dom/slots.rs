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
use crate::{HtmlParser, ParserError, Result};

/// Summary of static `<slot>` declarations inside one Light DOM template.
#[derive(Debug, Default, Clone)]
pub(crate) struct SlotCatalog {
    pub(crate) has_any: bool,
    pub(crate) has_default: bool,
    pub(crate) named: BTreeSet<String>,
}

/// Distributed call-site children keyed by slot target.
#[derive(Debug, Default)]
pub(crate) struct CallSiteSlots {
    pub(crate) default_html: Option<String>,
    pub(crate) named_html: HashMap<String, String>,
}

/// Scan `body_html` for `<slot>` elements and validate static Light DOM slot rules.
pub(crate) fn scan_slots(component_tag: &str, body_html: &str) -> Result<SlotCatalog> {
    if !contains_ascii_case_insensitive(body_html, b"<slot") {
        return Ok(SlotCatalog::default());
    }

    enum Op {
        Range(Range<usize>),
        ExitLoop,
    }

    let mut catalog = SlotCatalog::default();
    let mut loop_depth = 0usize;
    let mut ops = vec![Op::Range(0..body_html.len())];

    while let Some(op) = ops.pop() {
        match op {
            Op::ExitLoop => {
                loop_depth = loop_depth.saturating_sub(1);
            }
            Op::Range(range) => {
                for event in Walker::new_range(body_html, range.start, range.end) {
                    let Event::Element(el) = event else {
                        continue;
                    };
                    let tail = el.close_end()..range.end;
                    if !tail.is_empty() {
                        ops.push(Op::Range(tail));
                    }
                    if el.name() == "for" {
                        if !el.self_closing() {
                            ops.push(Op::ExitLoop);
                            ops.push(Op::Range(el.inner()));
                            loop_depth += 1;
                        }
                        break;
                    }
                    if el.name().eq_ignore_ascii_case("slot") {
                        validate_and_record_slot(
                            component_tag,
                            body_html,
                            &el,
                            loop_depth,
                            &mut catalog,
                        )?;
                        break;
                    }
                    if !el.self_closing() && !el.is_void() && !is_raw_text_tag(el.name()) {
                        let inner = el.inner();
                        if !inner.is_empty() {
                            ops.push(Op::Range(inner));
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
    source: &str,
    el: &Element<'_>,
    loop_depth: usize,
    catalog: &mut SlotCatalog,
) -> Result<()> {
    if loop_depth > 0 {
        return Err(invalid_light_slot_error(
            component_tag,
            source,
            el.start,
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
                source,
                el.start + attr.raw_range.start,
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
                source,
                el.start + attr.raw_range.start,
                "Light DOM `<slot name>` requires a non-empty static name",
                "specify a static name such as `<slot name=\"header\"></slot>` or omit `name` for the default slot",
            ));
        };
        if HtmlParser::contains_handlebars(raw_val) {
            return Err(invalid_light_slot_error(
                component_tag,
                source,
                el.start + attr.raw_range.start,
                "Light DOM `<slot name>` must be a static string, not a dynamic binding",
                "replace `name=\"{{...}}\"` with static named `<slot>`s gated by `<if>`",
            ));
        }
        let decoded = html_escape::decode_html_entities(raw_val).into_owned();
        if decoded.is_empty() {
            return Err(invalid_light_slot_error(
                component_tag,
                source,
                el.start + attr.raw_range.start,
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
                    source,
                    el.start,
                    "default",
                ));
            }
            catalog.has_default = true;
        }
        Some(name) => {
            if !catalog.named.insert(name.clone()) {
                return Err(duplicate_light_slot_error(
                    component_tag,
                    source,
                    el.start,
                    &name,
                ));
            }
        }
    }
    Ok(())
}

/// Partition direct children at a component call site into default and named slots.
pub(crate) fn distribute_call_site_children(
    caller_tag: &str,
    callee_tag: &str,
    inner_html: &str,
    catalog: &SlotCatalog,
    require_all_slotted: bool,
) -> Result<CallSiteSlots> {
    if inner_html.is_empty() {
        return Ok(CallSiteSlots::default());
    }

    let mut default_buf = String::new();
    let mut has_non_ws_default = false;
    let mut named_html: HashMap<String, String> = HashMap::new();

    for event in Walker::new_range(inner_html, 0, inner_html.len()) {
        match event {
            Event::Comment(_) => {}
            Event::Declaration(r) | Event::ClosingTag(r) => {
                default_buf.push_str(&inner_html[r]);
                has_non_ws_default = true;
            }
            Event::Text(text) => {
                default_buf.push_str(text);
                if !text.trim().is_empty() {
                    has_non_ws_default = true;
                }
            }
            Event::Element(el) => {
                distribute_child_element(
                    (caller_tag, callee_tag),
                    inner_html,
                    &el,
                    catalog,
                    (&mut default_buf, &mut has_non_ws_default, &mut named_html),
                )?;
            }
        }
    }

    let default_html = if has_non_ws_default {
        if require_all_slotted && !catalog.has_default {
            return Err(unslotted_light_content_error(caller_tag, callee_tag));
        }
        Some(default_buf)
    } else {
        None
    };

    Ok(CallSiteSlots {
        default_html,
        named_html,
    })
}

fn distribute_child_element(
    (caller_tag, callee_tag): (&str, &str),
    inner_html: &str,
    el: &Element<'_>,
    catalog: &SlotCatalog,
    (default_buf, has_non_ws_default, named_html): (
        &mut String,
        &mut bool,
        &mut HashMap<String, String>,
    ),
) -> Result<()> {
    let mut slot_attr = None;
    for attr in el.attrs() {
        let base = attr.name.trim_prefix([':', '?']);
        if base.eq_ignore_ascii_case("slot") {
            if attr.name != base || attr.value.is_some_and(HtmlParser::contains_handlebars) {
                return Err(invalid_light_slot_error(
                    caller_tag,
                    inner_html,
                    el.start + attr.raw_range.start,
                    "Light DOM `slot` attribute on projected child must be a static string",
                    "use a static `slot=\"name\"` attribute",
                ));
            }
            slot_attr = Some((attr.raw_range.clone(), attr.value.unwrap_or_default()));
            break;
        }
    }

    let Some((raw_range, raw_name)) = slot_attr else {
        default_buf.push_str(&inner_html[el.start..el.close_end()]);
        *has_non_ws_default = true;
        return Ok(());
    };

    let decoded = html_escape::decode_html_entities(raw_name).into_owned();
    let projected = strip_slot_attr_or_unwrap_template(inner_html, el, raw_range);
    if decoded.is_empty() {
        default_buf.push_str(&projected);
        *has_non_ws_default = true;
        return Ok(());
    }

    if !catalog.named.contains(&decoded) {
        return Err(unknown_slot_name_error(
            caller_tag,
            callee_tag,
            &decoded,
            &catalog.named,
        ));
    }

    named_html.entry(decoded).or_default().push_str(&projected);
    Ok(())
}

fn strip_slot_attr_or_unwrap_template(
    source: &str,
    el: &Element<'_>,
    attr_raw_range: Range<usize>,
) -> String {
    if el.name().eq_ignore_ascii_case("template") && el.attrs().count() == 1 {
        return source[el.inner()].to_string();
    }
    let opening = el.opening();
    let mut attr_start = attr_raw_range.start;
    while attr_start > 0 && opening.as_bytes()[attr_start - 1].is_ascii_whitespace() {
        attr_start -= 1;
    }
    let mut out = String::with_capacity(el.close_end() - el.start);
    out.push_str(&opening[..attr_start]);
    out.push_str(&opening[attr_raw_range.end..]);
    out.push_str(&source[el.content_start..el.close_end()]);
    out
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

fn contains_ascii_case_insensitive(haystack: &str, needle_lower: &[u8]) -> bool {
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
        .help("declare at most one `<slot>` per slot name in a Light DOM template")
        .into()
}

#[cold]
#[inline(never)]
fn unknown_slot_name_error(
    caller_tag: &str,
    callee_tag: &str,
    slot_name: &str,
    available: &BTreeSet<String>,
) -> ParserError {
    let mut help = if available.is_empty() {
        format!("<{callee_tag}> defines no named `<slot name=\"...\">` targets")
    } else {
        let list: Vec<&str> = available.iter().map(String::as_str).collect();
        format!(
            "available named slots on <{callee_tag}>: {}",
            list.join(", ")
        )
    };
    if let Some(suggestion) =
        crate::suggest::closest_match(slot_name, available.iter().map(String::as_str))
    {
        help = format!("did you mean `slot=\"{suggestion}\"`? {help}");
    }
    Diagnostic::error(format!(
        "unknown slot `{slot_name}` passed to <{callee_tag}>"
    ))
    .code(codes::UNKNOWN_SLOT_NAME)
    .component(caller_tag)
    .element(callee_tag)
    .snippet(format!("slot=\"{slot_name}\""))
    .help(help)
    .into()
}

#[cold]
#[inline(never)]
fn unslotted_light_content_error(caller_tag: &str, callee_tag: &str) -> ParserError {
    Diagnostic::error(format!(
        "<{callee_tag}> has no default `<slot>` to receive child content"
    ))
    .code(codes::UNSLOTTED_LIGHT_CONTENT)
    .component(caller_tag)
    .element(callee_tag)
    .help(format!(
        "add `<slot></slot>` inside `{callee_tag}.html` or move children into a named `slot=\"...\"`"
    ))
    .into()
}
