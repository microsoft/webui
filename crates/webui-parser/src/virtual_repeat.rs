// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time validation, static proofs, and lowering for virtualized `<for>` loops.
//!
//! All scanners in this module are strictly iterative (no recursion, no regex)
//! and construct diagnostics on cold paths.

use std::ops::Range;

use webui_protocol::{
    ConditionExpr, VirtualAnchor, VirtualContainerKind, VirtualMode, VirtualRepeatConfig,
};

use crate::condition_parser::ConditionParser;
use crate::diagnostic::codes;
use crate::html_parser::{self as html, parse_tag, Tag};
use crate::{Diagnostic, ParserError, Result};

/// Maximum allowed explicit `virtual-overscan` value.
pub(crate) const MAX_VIRTUAL_OVERSCAN: u32 = 64;

/// Maximum allowed explicit `virtual-ssr-count` value.
pub(crate) const MAX_VIRTUAL_SSR_COUNT: u32 = 1000;

/// Canonical static virtualizer base stylesheet re-exported from `webui-protocol`.
pub use webui_protocol::VIRTUAL_BASE_CSS;

/// Scroll-root specification authored on `<for virtual-scroll-root="...">`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VirtualScrollRoot {
    Parent,
    Window,
    AncestorId(String),
}

/// Column count authored on `<for virtual-columns="...">`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VirtualColumns {
    Literal(u32),
    Path(String),
}

/// Validated `virtual-*` attributes and `@virtual-range` parsed from `<for>`.
#[derive(Clone, Debug)]
pub(crate) struct ParsedVirtualAttrs {
    pub(crate) mode: VirtualMode,
    pub(crate) row_size: f64,
    /// CSS length unit for `row_size` (`""` means `"px"`).
    pub(crate) row_unit: String,
    pub(crate) scroll_root: VirtualScrollRoot,
    pub(crate) anchor: VirtualAnchor,
    pub(crate) column_size: Option<f64>,
    /// CSS length unit for `column_size` (`None` or `""` means `"px"`).
    pub(crate) column_unit: Option<String>,
    pub(crate) columns: Option<VirtualColumns>,
    pub(crate) count_path: Option<String>,
    pub(crate) start_path: Option<String>,
    pub(crate) range_handler_raw: Option<String>,
    pub(crate) overscan: Option<u32>,
    pub(crate) ssr_window_rows: Option<u32>,
}

impl ParsedVirtualAttrs {
    #[inline]
    pub(crate) fn is_sparse(&self) -> bool {
        self.count_path.is_some()
    }

    #[inline]
    pub(crate) fn is_grid(&self) -> bool {
        self.mode == VirtualMode::Grid
    }
}

/// Static proofs extracted from a virtualized `<for>` body.
#[derive(Clone, Debug)]
pub(crate) struct VirtualBodyAnalysis {
    pub(crate) key_path: String,
    pub(crate) key_attr_ranges: Vec<Range<usize>>,
    pub(crate) sticky_attr_ranges: Vec<Range<usize>>,
    pub(crate) sticky_condition: Option<ConditionExpr>,
    pub(crate) pure_flat_row: bool,
    pub(crate) row_table_cols: u32,
}

/// Enclosing element metadata needed to classify host containers and ancestors.
#[derive(Clone, Debug)]
pub(crate) struct OpenElementInfo {
    pub(crate) tag_name: String,
    pub(crate) static_id: Option<String>,
    pub(crate) static_role: Option<String>,
    pub(crate) table_inner_range: Option<Range<usize>>,
}

/// Returns true when `lower_tag` cannot host virtualized `<for>` spacers or rows directly.
#[inline]
pub(crate) fn is_unsupported_virtual_parent(lower_tag: &str) -> bool {
    matches!(
        lower_tag,
        "select"
            | "optgroup"
            | "colgroup"
            | "svg"
            | "math"
            | "table"
            | "thead"
            | "tfoot"
            | "tr"
            | "caption"
            | "template"
    )
}

#[inline]
fn has_virtual_sizing_attr(tag: &Tag<'_>) -> bool {
    tag.attrs()
        .any(|attr| matches!(attr.name, "virtual-row-size" | "virtual-estimate-size"))
}

/// Returns true when `inner_html` contains a direct child virtualized `<for>`
/// (descending transparently through `<if>` and `<boundary>` directive wrappers only).
pub(crate) fn has_direct_virtual_for(inner_html: &str) -> bool {
    if !inner_html.contains("virtual-") {
        return false;
    }
    let mut pending: Vec<Range<usize>> = Vec::new();
    let mut range = 0..inner_html.len();
    loop {
        for event in html::Walker::new_range(inner_html, range.start, range.end) {
            let html::Event::Element(el) = event else {
                continue;
            };
            if el.name() == "for" && has_virtual_sizing_attr(&el.tag) {
                return true;
            }
            if matches!(el.name(), "if" | "boundary") {
                pending.push(el.inner());
            }
        }
        let Some(next) = pending.pop() else {
            return false;
        };
        range = next;
    }
}

/// Returns true when `table_inner_html` contains a direct `<tbody>` child
/// (optionally wrapped in `<if>` or `<boundary>`) that directly hosts a virtualized `<for>`.
pub(crate) fn has_virtual_table_body(table_inner_html: &str) -> bool {
    if !table_inner_html.contains("virtual-") {
        return false;
    }
    let mut pending: Vec<Range<usize>> = Vec::new();
    let mut range = 0..table_inner_html.len();
    loop {
        for event in html::Walker::new_range(table_inner_html, range.start, range.end) {
            let html::Event::Element(el) = event else {
                continue;
            };
            if el.name().eq_ignore_ascii_case("tbody")
                && has_direct_virtual_for(&table_inner_html[el.inner()])
            {
                return true;
            }
            if matches!(el.name(), "if" | "boundary") {
                pending.push(el.inner());
            }
        }
        let Some(next) = pending.pop() else {
            return false;
        };
        range = next;
    }
}

/// Returns true when a Light DOM component template places a virtualized `<for>`
/// directly under the component host element (unwrapped or inside a sole bare
/// `<template>`).
pub(crate) fn light_component_has_root_virtual_for(html_content: &str) -> bool {
    if !html_content.contains("virtual-") {
        return false;
    }
    let mut sole_template: Option<Range<usize>> = None;
    let mut element_count = 0usize;
    for event in html::Walker::new_range(html_content, 0, html_content.len()) {
        if let html::Event::Element(el) = event {
            element_count += 1;
            if element_count == 1
                && el.name().eq_ignore_ascii_case("template")
                && !el
                    .attrs()
                    .any(|attr| attr.name.eq_ignore_ascii_case("shadowrootmode"))
            {
                sole_template = Some(el.inner());
            } else {
                sole_template = None;
            }
        }
    }
    if element_count == 1 {
        if let Some(inner) = sole_template {
            return has_direct_virtual_for(&html_content[inner]);
        }
    }
    has_direct_virtual_for(html_content)
}

#[derive(Default)]
struct RawVirtualAttrs<'a> {
    saw_any: bool,
    row_size: Option<Option<&'a str>>,
    estimate_size: Option<Option<&'a str>>,
    scroll_root: Option<Option<&'a str>>,
    anchor: Option<Option<&'a str>>,
    count: Option<Option<&'a str>>,
    start: Option<Option<&'a str>>,
    range: Option<Option<&'a str>>,
    column_size: Option<Option<&'a str>>,
    columns: Option<Option<&'a str>>,
    overscan: Option<Option<&'a str>>,
    ssr_count: Option<Option<&'a str>>,
    unknown: Option<&'a str>,
}

/// Parse and validate `virtual-*` attributes and `@virtual-range` on `<for>`.
///
/// Returns `Ok(None)` when the `<for>` has no virtualization attributes at all.
pub(crate) fn parse_virtual_for_attrs(
    owner: &str,
    tag: &Tag<'_>,
) -> Result<Option<ParsedVirtualAttrs>> {
    let raw = collect_raw_virtual_attrs(tag);
    if !raw.saw_any {
        return Ok(None);
    }
    if let Some(unknown) = raw.unknown {
        return Err(unknown_virtual_attr_error(owner, unknown).into());
    }
    let (base_mode, row_size, row_unit) = resolve_sizing(owner, raw.row_size, raw.estimate_size)?;
    let scroll_root = resolve_scroll_root(owner, raw.scroll_root)?;
    let anchor = resolve_anchor(owner, raw.anchor)?;
    let (count_path, start_path, range_handler_raw) =
        resolve_sparse(owner, raw.count, raw.start, raw.range)?;
    let (column_size, column_unit, columns) =
        resolve_grid(owner, base_mode, raw.column_size, raw.columns)?;
    let overscan = resolve_overscan(owner, raw.overscan)?;
    let ssr_window_rows = resolve_ssr_count(owner, raw.ssr_count)?;

    let mode = if column_size.is_some() {
        if anchor == VirtualAnchor::End {
            return Err(invalid_anchor_error(
                owner,
                "end",
                "virtual-anchor=\"end\" is supported only on 1D virtualized lists, not 2D grids",
            )
            .into());
        }
        VirtualMode::Grid
    } else {
        base_mode
    };

    Ok(Some(ParsedVirtualAttrs {
        mode,
        row_size,
        row_unit,
        scroll_root,
        anchor,
        column_size,
        column_unit,
        columns,
        count_path,
        start_path,
        range_handler_raw,
        overscan,
        ssr_window_rows,
    }))
}

fn collect_raw_virtual_attrs<'a>(tag: &Tag<'a>) -> RawVirtualAttrs<'a> {
    let mut raw = RawVirtualAttrs::default();
    for attr in tag.attrs() {
        match attr.name {
            "virtual-row-size" => {
                raw.saw_any = true;
                raw.row_size = Some(attr.value);
            }
            "virtual-estimate-size" => {
                raw.saw_any = true;
                raw.estimate_size = Some(attr.value);
            }
            "virtual-scroll-root" => {
                raw.saw_any = true;
                raw.scroll_root = Some(attr.value);
            }
            "virtual-anchor" => {
                raw.saw_any = true;
                raw.anchor = Some(attr.value);
            }
            "virtual-count" => {
                raw.saw_any = true;
                raw.count = Some(attr.value);
            }
            "virtual-start" => {
                raw.saw_any = true;
                raw.start = Some(attr.value);
            }
            "@virtual-range" => {
                raw.saw_any = true;
                raw.range = Some(attr.value);
            }
            "virtual-column-size" => {
                raw.saw_any = true;
                raw.column_size = Some(attr.value);
            }
            "virtual-columns" => {
                raw.saw_any = true;
                raw.columns = Some(attr.value);
            }
            "virtual-overscan" => {
                raw.saw_any = true;
                raw.overscan = Some(attr.value);
            }
            "virtual-ssr-count" => {
                raw.saw_any = true;
                raw.ssr_count = Some(attr.value);
            }
            name if name.starts_with("virtual-") || name.starts_with("@virtual-") => {
                raw.saw_any = true;
                if raw.unknown.is_none() {
                    raw.unknown = Some(name);
                }
            }
            _ => {}
        }
    }
    raw
}

fn resolve_sizing(
    owner: &str,
    row_size: Option<Option<&str>>,
    estimate_size: Option<Option<&str>>,
) -> Result<(VirtualMode, f64, String)> {
    match (row_size, estimate_size) {
        (Some(_), Some(_)) => Err(conflicting_sizing_error(owner).into()),
        (None, None) => Err(missing_sizing_error(owner).into()),
        (Some(raw), None) => {
            let (value, unit) = parse_positive_css_length(owner, "virtual-row-size", raw)?;
            Ok((VirtualMode::Fixed, value, unit))
        }
        (None, Some(raw)) => {
            let (value, unit) = parse_positive_css_length(owner, "virtual-estimate-size", raw)?;
            Ok((VirtualMode::Measured, value, unit))
        }
    }
}

/// Parse a positive finite CSS length literal (bare number as `px`, or explicit
/// CSS length unit such as `px`, `rem`, `em`, `lh`, `rlh`, `ch`, `vh`, `vw`, `pt`).
///
/// Normalizes `"px"` to `""` so pixel lengths emit zero extra wire bytes.
fn parse_positive_css_length(owner: &str, attr: &str, raw: Option<&str>) -> Result<(f64, String)> {
    let text = raw.unwrap_or_default().trim();
    if text.is_empty() || text.contains("{{") {
        return Err(invalid_size_error(owner, attr, text).into());
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit {
        return Err(invalid_size_error(owner, attr, text).into());
    }
    // Consume optional scientific exponent ONLY when followed by an optional sign and digit,
    // so units starting with `e` (`em`, `ex`) are never misread as exponents.
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut exp = i + 1;
        if exp < bytes.len() && matches!(bytes[exp], b'+' | b'-') {
            exp += 1;
        }
        if exp < bytes.len() && bytes[exp].is_ascii_digit() {
            while exp < bytes.len() && bytes[exp].is_ascii_digit() {
                exp += 1;
            }
            i = exp;
        }
    }
    let num_str = &text[..i];
    let unit_raw = &text[i..];
    let value = num_str
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| invalid_size_error(owner, attr, text))?;

    if unit_raw.is_empty() {
        return Ok((value, String::new()));
    }
    if !unit_raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(invalid_size_error(owner, attr, text).into());
    }
    let lower = unit_raw.to_ascii_lowercase();
    if lower == "px" {
        return Ok((value, String::new()));
    }
    if is_supported_css_length_unit(&lower) {
        return Ok((value, lower));
    }
    Err(invalid_size_error(owner, attr, text).into())
}

#[inline]
fn is_supported_css_length_unit(unit: &str) -> bool {
    matches!(
        unit,
        "rem"
            | "em"
            | "lh"
            | "rlh"
            | "ch"
            | "ex"
            | "cap"
            | "ic"
            | "vw"
            | "vh"
            | "dvw"
            | "dvh"
            | "svw"
            | "svh"
            | "lvw"
            | "lvh"
            | "vi"
            | "vb"
            | "vmin"
            | "vmax"
            | "pt"
            | "pc"
            | "in"
            | "cm"
            | "mm"
            | "q"
    )
}

fn resolve_scroll_root(owner: &str, raw: Option<Option<&str>>) -> Result<VirtualScrollRoot> {
    let Some(value) = raw else {
        return Ok(VirtualScrollRoot::Parent);
    };
    let text = value.unwrap_or_default().trim();
    if text == "window" {
        return Ok(VirtualScrollRoot::Window);
    }
    if let Some(id) = text.strip_prefix('#') {
        if !id.is_empty() && !id.contains("{{") && is_valid_static_id(id) {
            return Ok(VirtualScrollRoot::AncestorId(id.to_string()));
        }
    }
    Err(invalid_scroll_root_error(owner, text).into())
}

fn is_valid_static_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}

fn resolve_anchor(owner: &str, raw: Option<Option<&str>>) -> Result<VirtualAnchor> {
    let Some(value) = raw else {
        return Ok(VirtualAnchor::Start);
    };
    match value.unwrap_or_default().trim() {
        "start" => Ok(VirtualAnchor::Start),
        "end" => Ok(VirtualAnchor::End),
        other => Err(invalid_anchor_error(
            owner,
            other,
            "use virtual-anchor=\"start\" (default) or virtual-anchor=\"end\"",
        )
        .into()),
    }
}

fn resolve_sparse(
    owner: &str,
    count: Option<Option<&str>>,
    start: Option<Option<&str>>,
    range: Option<Option<&str>>,
) -> Result<(Option<String>, Option<String>, Option<String>)> {
    if count.is_none() && start.is_none() && range.is_none() {
        return Ok((None, None, None));
    }
    let (Some(count_raw), Some(start_raw), Some(range_raw)) = (count, start, range) else {
        return Err(invalid_sparse_error(
            owner,
            "sparse virtualization requires virtual-count, virtual-start, and @virtual-range together",
        )
        .into());
    };
    let count_path = parse_braced_path(count_raw.unwrap_or_default()).ok_or_else(|| {
        invalid_sparse_error(
            owner,
            "virtual-count must be a state path like virtual-count=\"{{total}}\"",
        )
    })?;
    let start_path = parse_braced_path(start_raw.unwrap_or_default()).ok_or_else(|| {
        invalid_sparse_error(
            owner,
            "virtual-start must be a state path like virtual-start=\"{{offset}}\"",
        )
    })?;
    let range_text = range_raw.unwrap_or_default().trim();
    if range_text.is_empty() {
        return Err(invalid_sparse_error(
            owner,
            "@virtual-range requires an event handler such as @virtual-range=\"{onRange(e)}\"",
        )
        .into());
    }
    Ok((
        Some(count_path.to_string()),
        Some(start_path.to_string()),
        Some(range_text.to_string()),
    ))
}

fn resolve_grid(
    owner: &str,
    base_mode: VirtualMode,
    column_size: Option<Option<&str>>,
    columns: Option<Option<&str>>,
) -> Result<(Option<f64>, Option<String>, Option<VirtualColumns>)> {
    match (column_size, columns) {
        (None, None) => Ok((None, None, None)),
        (Some(_), None) | (None, Some(_)) => Err(invalid_grid_error(
            owner,
            "2D uniform grids require both virtual-column-size and virtual-columns",
        )
        .into()),
        (Some(col_size_raw), Some(cols_raw)) => {
            if base_mode != VirtualMode::Fixed {
                return Err(invalid_grid_error(
                    owner,
                    "2D uniform grids require virtual-row-size (cannot be combined with virtual-estimate-size)",
                )
                .into());
            }
            let (col_val, col_unit) =
                parse_positive_css_length(owner, "virtual-column-size", col_size_raw)?;
            let cols = parse_virtual_columns(owner, cols_raw.unwrap_or_default())?;
            Ok((
                Some(col_val),
                (!col_unit.is_empty()).then_some(col_unit),
                Some(cols),
            ))
        }
    }
}

fn parse_virtual_columns(owner: &str, raw: &str) -> Result<VirtualColumns> {
    let trimmed = raw.trim();
    if let Some(path) = parse_braced_path(trimmed) {
        return Ok(VirtualColumns::Path(path.to_string()));
    }
    if let Ok(lit) = trimmed.parse::<u32>() {
        if lit > 0 {
            return Ok(VirtualColumns::Literal(lit));
        }
    }
    Err(invalid_grid_error(
        owner,
        "virtual-columns must be a positive integer literal or state path like virtual-columns=\"{{columns}}\"",
    )
    .into())
}

fn resolve_overscan(owner: &str, raw: Option<Option<&str>>) -> Result<Option<u32>> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let text = value.unwrap_or_default().trim();
    let parsed = text
        .parse::<u32>()
        .ok()
        .filter(|value| *value <= MAX_VIRTUAL_OVERSCAN);
    parsed
        .map(Some)
        .ok_or_else(|| invalid_overscan_error(owner, text).into())
}

fn resolve_ssr_count(owner: &str, raw: Option<Option<&str>>) -> Result<Option<u32>> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let text = value.unwrap_or_default().trim();
    let parsed = (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse::<u32>().ok())
        .flatten()
        .filter(|value| *value <= MAX_VIRTUAL_SSR_COUNT);
    parsed
        .map(Some)
        .ok_or_else(|| invalid_ssr_count_error(owner, text).into())
}

pub(crate) fn parse_braced_path(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let inner = trimmed.strip_prefix("{{")?.strip_suffix("}}")?.trim();
    if inner.is_empty() || inner.starts_with('{') || inner.ends_with('}') {
        return None;
    }
    is_valid_dotted_path(inner).then_some(inner)
}

fn is_valid_dotted_path(path: &str) -> bool {
    let mut has_segment = false;
    for segment in path.split('.') {
        if segment.is_empty() {
            return false;
        }
        let mut bytes = segment.bytes();
        let Some(first) = bytes.next() else {
            return false;
        };
        if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
            return false;
        }
        if !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$') {
            return false;
        }
        has_segment = true;
    }
    has_segment
}

/// Classify the host container from the open-element stack and verify that
/// `virtual-scroll-root="#id"` resolves to a static ancestor.
pub(crate) fn classify_container_and_scroll_root(
    owner: &str,
    attrs: &ParsedVirtualAttrs,
    open_elements: &[OpenElementInfo],
    source: &str,
    row_table_cols: u32,
) -> Result<(VirtualContainerKind, u32, bool)> {
    if let VirtualScrollRoot::AncestorId(target_id) = &attrs.scroll_root {
        let found = open_elements
            .iter()
            .any(|el| el.static_id.as_deref() == Some(target_id.as_str()));
        if !found {
            return Err(missing_scroll_root_ancestor_error(owner, target_id).into());
        }
    }

    let parent = open_elements.last();
    let parent_tag = parent.map(|el| el.tag_name.as_str()).unwrap_or("");
    let parent_role = parent.and_then(|el| el.static_role.as_deref());
    let lower = parent_tag.to_ascii_lowercase();

    if is_unsupported_virtual_parent(lower.as_str()) {
        return Err(invalid_host_container_error(owner, parent_tag).into());
    }

    if attrs.is_grid() {
        if lower == "tbody" {
            return Err(invalid_host_container_error(owner, parent_tag).into());
        }
        let is_aria_grid = matches!(parent_role, Some("grid" | "treegrid"));
        return Ok((
            VirtualContainerKind::VirtualContainerGrid2d,
            0,
            is_aria_grid,
        ));
    }

    match lower.as_str() {
        "ul" | "ol" | "menu" => Ok((VirtualContainerKind::VirtualContainerList, 0, false)),
        "tbody" => {
            let table_cols = open_elements
                .iter()
                .rev()
                .find(|el| el.tag_name.eq_ignore_ascii_case("table"))
                .and_then(|el| el.table_inner_range.as_ref())
                .map(|range| count_table_header_cols(&source[range.clone()]))
                .unwrap_or(0);
            let cols = if table_cols > 0 {
                table_cols
            } else {
                row_table_cols
            };
            if cols == 0 {
                return Err(missing_table_cols_error(owner).into());
            }
            Ok((VirtualContainerKind::VirtualContainerTableBody, cols, false))
        }
        _ => Ok((VirtualContainerKind::VirtualContainerBlock, 0, false)),
    }
}

#[derive(Default)]
struct RootScanAcc {
    key_path: Option<String>,
    key_ranges: Vec<Range<usize>>,
    missing_branch_key: bool,
    sticky_ranges: Vec<Range<usize>>,
    sticky_condition: Option<ConditionExpr>,
    branch_conditions: Vec<Option<ConditionExpr>>,
}

/// Context for analyzing a virtualized `<for>` body.
pub(crate) struct VirtualBodyContext<'a> {
    pub(crate) container_kind: VirtualContainerKind,
    pub(crate) attrs: &'a ParsedVirtualAttrs,
    pub(crate) for_key_path: Option<&'a str>,
}

/// Iteratively analyze a virtualized `<for>` body for required `key`, optional
/// `virtual-sticky`, `PURE_FLAT_ROW` eligibility, and table row column count.
pub(crate) fn analyze_virtual_body(
    owner: &str,
    item_var: &str,
    body: &str,
    ctx: &VirtualBodyContext<'_>,
) -> Result<VirtualBodyAnalysis> {
    let VirtualBodyContext {
        container_kind,
        attrs,
        for_key_path,
    } = *ctx;
    let mut acc = RootScanAcc::default();
    scan_top_level_row_roots(owner, item_var, body, &mut acc)?;

    if acc.branch_conditions.len() >= 2
        && !crate::virtual_branch::branches_are_mutually_exclusive(&acc.branch_conditions)
    {
        return Err(non_exclusive_virtual_branches_error(owner).into());
    }

    let key_path = if let Some(fk) = for_key_path {
        if !acc.key_ranges.is_empty() {
            return Err(duplicate_virtual_key_error(owner).into());
        }
        fk.to_owned()
    } else if acc.missing_branch_key {
        return Err(missing_virtual_key_error(owner, item_var).into());
    } else {
        let Some(kp) = acc.key_path else {
            return Err(missing_virtual_key_error(owner, item_var).into());
        };
        kp
    };

    let has_nested_sticky = has_nested_virtual_sticky(body, &acc.sticky_ranges);
    if has_nested_sticky
        || (!acc.sticky_ranges.is_empty()
            && (attrs.is_grid()
                || attrs.is_sparse()
                || !matches!(
                    container_kind,
                    VirtualContainerKind::VirtualContainerBlock
                        | VirtualContainerKind::VirtualContainerList
                )))
    {
        return Err(invalid_virtual_sticky_error(owner).into());
    }
    if !acc.sticky_ranges.is_empty() && acc.sticky_condition.is_none() {
        return Err(invalid_virtual_sticky_error(owner).into());
    }

    let pure_flat_row = prove_pure_flat_row(body);
    let row_table_cols = count_first_tr_cells(body);

    Ok(VirtualBodyAnalysis {
        key_path,
        key_attr_ranges: acc.key_ranges,
        sticky_attr_ranges: acc.sticky_ranges,
        sticky_condition: acc.sticky_condition,
        pure_flat_row,
        row_table_cols,
    })
}

fn scan_top_level_row_roots(
    owner: &str,
    item_var: &str,
    body: &str,
    acc: &mut RootScanAcc,
) -> Result<()> {
    let mut saw_direct_root = false;
    let mut saw_if_branch = false;
    for event in html::Walker::new_range(body, 0, body.len()) {
        match event {
            html::Event::Comment(_) | html::Event::Declaration(_) => {}
            html::Event::Text(text) => {
                if !text.trim().is_empty() {
                    return Err(invalid_virtual_body_error(owner).into());
                }
            }
            html::Event::ClosingTag(_) => {
                return Err(invalid_virtual_body_error(owner).into());
            }
            html::Event::Element(el) => {
                let name = el.name();
                if name == "if" {
                    if saw_direct_root {
                        return Err(invalid_virtual_body_error(owner).into());
                    }
                    saw_if_branch = true;
                    let parsed_cond = el.attr("condition").and_then(|raw| {
                        ConditionParser::new()
                            .parse(crate::strip_condition_braces(raw))
                            .ok()
                    });
                    acc.branch_conditions.push(parsed_cond.clone());
                    scan_single_branch_root(owner, item_var, &el, parsed_cond.as_ref(), acc)?;
                } else if matches!(name, "for" | "outlet") {
                    return Err(invalid_virtual_nesting_error(owner).into());
                } else {
                    if saw_direct_root || saw_if_branch {
                        return Err(invalid_virtual_body_error(owner).into());
                    }
                    saw_direct_root = true;
                    inspect_root_element_tag((owner, item_var), &el.tag, el.start, None, acc)?;
                }
            }
        }
    }
    Ok(())
}

fn scan_single_branch_root(
    owner: &str,
    item_var: &str,
    if_el: &html::Element<'_>,
    branch_condition: Option<&ConditionExpr>,
    acc: &mut RootScanAcc,
) -> Result<()> {
    let mut saw_branch_el = false;
    let inner = if_el.inner();
    for event in html::Walker::new_range(if_el.source(), inner.start, inner.end) {
        match event {
            html::Event::Comment(_) | html::Event::Declaration(_) => {}
            html::Event::Text(text) => {
                if !text.trim().is_empty() {
                    return Err(invalid_virtual_body_error(owner).into());
                }
            }
            html::Event::ClosingTag(_) => {
                return Err(invalid_virtual_body_error(owner).into());
            }
            html::Event::Element(child) => {
                if matches!(child.name(), "if" | "for" | "outlet") {
                    return Err(invalid_virtual_nesting_error(owner).into());
                }
                if saw_branch_el {
                    return Err(invalid_virtual_body_error(owner).into());
                }
                saw_branch_el = true;
                inspect_root_element_tag(
                    (owner, item_var),
                    &child.tag,
                    child.start,
                    Some(branch_condition),
                    acc,
                )?;
            }
        }
    }
    Ok(())
}

fn inspect_root_element_tag(
    (owner, item_var): (&str, &str),
    tag: &Tag<'_>,
    tag_offset: usize,
    branch_condition: Option<Option<&ConditionExpr>>,
    acc: &mut RootScanAcc,
) -> Result<()> {
    let mut found_key = None;
    for attr in tag.attrs() {
        if attr.name == "key" {
            let parsed = parse_relative_item_key(owner, item_var, attr.value.unwrap_or_default())?;
            if let Some(existing) = acc.key_path.as_deref() {
                if existing != parsed {
                    return Err(mismatched_virtual_branch_key_error(owner, item_var).into());
                }
            } else {
                acc.key_path = Some(parsed);
            }
            found_key =
                Some((tag_offset + attr.raw_range.start)..(tag_offset + attr.raw_range.end));
        } else if attr.name == "virtual-sticky" {
            acc.sticky_ranges
                .push((tag_offset + attr.raw_range.start)..(tag_offset + attr.raw_range.end));
            if let Some(Some(expr)) = branch_condition {
                acc.sticky_condition = Some(expr.clone());
            }
        }
    }
    if let Some(range) = found_key {
        acc.key_ranges.push(range);
    } else if branch_condition.is_some() {
        acc.missing_branch_key = true;
    }
    Ok(())
}

fn parse_relative_item_key(owner: &str, item_var: &str, raw: &str) -> Result<String> {
    crate::parse_relative_repeat_key_expr(owner, item_var, raw)
}

fn has_nested_virtual_sticky(body: &str, allowed_ranges: &[Range<usize>]) -> bool {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if body[i..].starts_with("<!--") {
            let Some(end) = body[i..].find("-->") else {
                break;
            };
            i += end + 3;
            continue;
        }
        let Some(tag) = parse_tag(&body[i..]) else {
            i += 1;
            continue;
        };
        if !tag.closing {
            for attr in tag.attrs() {
                if attr.name == "virtual-sticky" {
                    let abs_start = i + attr.raw_range.start;
                    if !allowed_ranges.iter().any(|r| r.start == abs_start) {
                        return true;
                    }
                }
            }
        }
        i += tag.close + 1;
    }
    false
}

/// Statically prove whether a row body qualifies for `PURE_FLAT_ROW` ordered
/// head-to-tail DOM node reuse.
pub(crate) fn prove_pure_flat_row(body: &str) -> bool {
    if body.contains("{{{") {
        return false;
    }
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut saw_element = false;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if body[i..].starts_with("<!--") {
            let Some(end) = body[i..].find("-->") else {
                return false;
            };
            i += end + 3;
            continue;
        }
        let Some(tag) = parse_tag(&body[i..]) else {
            return false;
        };
        if !tag.closing {
            saw_element = true;
            if !is_pure_flat_tag(&tag) {
                return false;
            }
        }
        i += tag.close + 1;
    }
    saw_element
}

fn is_pure_flat_tag(tag: &Tag<'_>) -> bool {
    let name = tag.name;
    if name.contains('-') {
        return false;
    }
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "if" | "for"
            | "outlet"
            | "boundary"
            | "route"
            | "input"
            | "textarea"
            | "select"
            | "button"
            | "details"
            | "dialog"
            | "audio"
            | "video"
            | "iframe"
            | "object"
            | "embed"
            | "canvas"
            | "slot"
    ) {
        return false;
    }
    let is_anchor = name.eq_ignore_ascii_case("a");
    for attr in tag.attrs() {
        if attr.name.starts_with('@')
            || attr.name.starts_with(':')
            || attr.name == "w-ref"
            || attr.name == "virtual-sticky"
            || attr.name.eq_ignore_ascii_case("contenteditable")
            || attr.name.eq_ignore_ascii_case("popover")
            || attr.name.eq_ignore_ascii_case("popovertarget")
            || attr.name.eq_ignore_ascii_case("tabindex")
            || (is_anchor && attr.name.eq_ignore_ascii_case("href"))
        {
            return false;
        }
    }
    true
}

#[inline]
fn update_table_scan_skip_depth(tag: &Tag<'_>, skip_for: bool, skip_depth: &mut u32) -> bool {
    let is_skip = tag.name.eq_ignore_ascii_case("table")
        || tag.name.eq_ignore_ascii_case("template")
        || (skip_for && tag.name.eq_ignore_ascii_case("for"));
    if is_skip {
        if tag.closing {
            *skip_depth = skip_depth.saturating_sub(1);
        } else if !tag.self_closing {
            *skip_depth = skip_depth.saturating_add(1);
        }
        return true;
    }
    *skip_depth > 0
}

#[inline]
fn parse_positive_u32_attr(tag: &Tag<'_>, name: &str) -> u32 {
    tag.attr(name)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(1)
}

fn count_first_tr_cells_impl(html: &str, skip_for: bool) -> u32 {
    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut skip_depth = 0u32;
    let mut in_tr = false;
    let mut cols = 0u32;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with("<!--") {
            let Some(end) = html[i..].find("-->") else {
                break;
            };
            i += end + 3;
            continue;
        }
        let Some(tag) = parse_tag(&html[i..]) else {
            i += 1;
            continue;
        };
        i += tag.close + 1;
        if update_table_scan_skip_depth(&tag, skip_for, &mut skip_depth) {
            continue;
        }
        if !in_tr {
            if !tag.closing && !tag.self_closing && tag.name.eq_ignore_ascii_case("tr") {
                in_tr = true;
            }
        } else if tag.name.eq_ignore_ascii_case("tr") {
            if cols > 0 {
                break;
            }
            in_tr = !tag.closing && !tag.self_closing;
        } else if !tag.closing
            && (tag.name.eq_ignore_ascii_case("td") || tag.name.eq_ignore_ascii_case("th"))
        {
            cols = cols.saturating_add(parse_positive_u32_attr(&tag, "colspan"));
        }
    }
    cols
}

/// Count direct `<td>`/`<th>` cells inside the first non-empty outer `<tr>` in
/// `html`, skipping nested `<table>` and `<template>` subtrees.
pub(crate) fn count_first_tr_cells(html: &str) -> u32 {
    count_first_tr_cells_impl(html, false)
}

/// Count columns from static `<thead>`/row cells or `<colgroup>` inside a
/// `<table>` body slice, skipping nested `<table>`, `<template>`, and `<for>`.
pub(crate) fn count_table_header_cols(table_inner: &str) -> u32 {
    let from_tr = count_first_tr_cells_impl(table_inner, true);
    if from_tr > 0 {
        return from_tr;
    }
    let bytes = table_inner.as_bytes();
    let mut i = 0usize;
    let mut skip_depth = 0u32;
    let mut cols = 0u32;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if table_inner[i..].starts_with("<!--") {
            let Some(end) = table_inner[i..].find("-->") else {
                break;
            };
            i += end + 3;
            continue;
        }
        let Some(tag) = parse_tag(&table_inner[i..]) else {
            i += 1;
            continue;
        };
        i += tag.close + 1;
        if update_table_scan_skip_depth(&tag, true, &mut skip_depth) {
            continue;
        }
        if !tag.closing && tag.name.eq_ignore_ascii_case("col") {
            cols = cols.saturating_add(parse_positive_u32_attr(&tag, "span"));
        }
    }
    cols
}

/// Build the protobuf [`VirtualRepeatConfig`] carried on `WebUIFragmentFor`.
pub(crate) fn build_virtual_proto_config(
    attrs: &ParsedVirtualAttrs,
    analysis: &VirtualBodyAnalysis,
    container_kind: VirtualContainerKind,
    table_cols: u32,
    is_aria_grid: bool,
) -> VirtualRepeatConfig {
    let (columns_path, columns_literal) = match &attrs.columns {
        Some(VirtualColumns::Path(path)) => (path.clone(), 0),
        Some(VirtualColumns::Literal(lit)) => (String::new(), *lit),
        None => (String::new(), 0),
    };
    VirtualRepeatConfig {
        mode: attrs.mode as i32,
        row_size: attrs.row_size,
        anchor: attrs.anchor as i32,
        container_kind: container_kind as i32,
        table_cols,
        column_size: attrs.column_size.unwrap_or(0.0),
        columns_path,
        columns_literal,
        count_path: attrs.count_path.clone().unwrap_or_default(),
        start_path: attrs.start_path.clone().unwrap_or_default(),
        sticky_condition: analysis.sticky_condition.clone(),
        is_aria_grid,
        row_unit: attrs.row_unit.clone(),
        column_unit: attrs.column_unit.clone().unwrap_or_default(),
        ssr_window_rows: attrs.ssr_window_rows,
    }
}

/// Locate a parser error onto the opening `<for>` element when it has no position yet.
pub(crate) fn locate_virtual_error(error: ParserError, element: &html::Element<'_>) -> ParserError {
    match error {
        ParserError::Template(diag) if diag.position_line_column().is_none() => {
            (*diag).at_offset(element.source(), element.start).into()
        }
        other => other,
    }
}

// ── Cold diagnostic constructors ────────────────────────────────────

#[cold]
#[inline(never)]
fn conflicting_sizing_error(owner: &str) -> Diagnostic {
    Diagnostic::error("conflicting virtual sizing attributes on <for>")
        .code(codes::CONFLICTING_VIRTUAL_SIZING)
        .component(owner)
        .element("for")
        .help("use either virtual-row-size=\"<px>\" for fixed rows or virtual-estimate-size=\"<px>\" for measured rows, not both")
}

#[cold]
#[inline(never)]
fn missing_sizing_error(owner: &str) -> Diagnostic {
    Diagnostic::error("virtualized <for> is missing a sizing attribute")
        .code(codes::MISSING_VIRTUAL_SIZING)
        .component(owner)
        .element("for")
        .help("add virtual-row-size=\"<px>\" (fixed height) or virtual-estimate-size=\"<px>\" (measured variable height)")
}

#[cold]
#[inline(never)]
fn unknown_virtual_attr_error(owner: &str, name: &str) -> Diagnostic {
    Diagnostic::error(format!("unknown virtualization attribute '{name}' on <for>"))
        .code(codes::UNKNOWN_VIRTUAL_ATTRIBUTE)
        .component(owner)
        .element("for")
        .snippet(name)
        .help("supported attributes are virtual-row-size, virtual-estimate-size, virtual-scroll-root, virtual-anchor, virtual-count, virtual-start, @virtual-range, virtual-column-size, virtual-columns, virtual-overscan, and virtual-ssr-count")
}

#[cold]
#[inline(never)]
fn invalid_size_error(owner: &str, attr: &str, value: &str) -> Diagnostic {
    Diagnostic::error(format!("invalid {attr} value on <for>"))
        .code(codes::INVALID_VIRTUAL_SIZE)
        .component(owner)
        .element("for")
        .snippet(value)
        .help(format!(
            "provide a positive finite CSS length (bare px number or unit like px, rem, em, lh, vh), e.g. {attr}=\"48\" or {attr}=\"3rem\""
        ))
}

#[cold]
#[inline(never)]
pub(crate) fn missing_virtual_key_error(owner: &str, item_var: &str) -> Diagnostic {
    Diagnostic::error("virtualized <for> requires an explicit key attribute")
        .code(codes::MISSING_VIRTUAL_KEY)
        .component(owner)
        .element("for")
        .help(format!(
            "add key=\"{{{{{item_var}.id}}}}\" to <for> or to its row root element (not both)"
        ))
}

#[cold]
#[inline(never)]
fn mismatched_virtual_branch_key_error(owner: &str, item_var: &str) -> Diagnostic {
    Diagnostic::error("top-level <if> branches inside a virtualized <for> must use the same key expression")
        .code(codes::MISSING_VIRTUAL_KEY)
        .component(owner)
        .element("for")
        .help(format!("move key=\"{{{{{item_var}.id}}}}\" onto <for>, or use the same key expression on every top-level branch inside <for>"))
}

#[cold]
#[inline(never)]
fn duplicate_virtual_key_error(owner: &str) -> Diagnostic {
    Diagnostic::error("duplicate repeat key on virtualized <for> and child element")
        .code(codes::INVALID_FOR_KEY)
        .component(owner)
        .element("for")
        .snippet("key")
        .help("specify key on <for> or on its row element, not both")
}

#[cold]
#[inline(never)]
fn invalid_scroll_root_error(owner: &str, value: &str) -> Diagnostic {
    Diagnostic::error("invalid virtual-scroll-root attribute on <for>")
        .code(codes::INVALID_VIRTUAL_SCROLL_ROOT)
        .component(owner)
        .element("for")
        .snippet(value)
        .help("omit virtual-scroll-root for the immediate parent, or pass virtual-scroll-root=\"#ancestor-id\" or virtual-scroll-root=\"window\"")
}

#[cold]
#[inline(never)]
pub(crate) fn missing_scroll_root_ancestor_error(owner: &str, id: &str) -> Diagnostic {
    Diagnostic::error(format!("virtual-scroll-root=\"#{id}\" does not match a static ancestor element"))
        .code(codes::INVALID_VIRTUAL_SCROLL_ROOT)
        .component(owner)
        .element("for")
        .snippet(format!("#{id}"))
        .help(format!("add id=\"{id}\" to an enclosing ancestor element in the same template, or omit virtual-scroll-root to use the immediate parent"))
}

#[cold]
#[inline(never)]
fn invalid_anchor_error(owner: &str, value: &str, help: &str) -> Diagnostic {
    Diagnostic::error("invalid virtual-anchor attribute on <for>")
        .code(codes::INVALID_VIRTUAL_ANCHOR)
        .component(owner)
        .element("for")
        .snippet(value)
        .help(help)
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_sparse_error(owner: &str, help: &str) -> Diagnostic {
    Diagnostic::error("invalid sparse virtualization configuration on <for>")
        .code(codes::INVALID_VIRTUAL_SPARSE)
        .component(owner)
        .element("for")
        .help(help)
}

#[cold]
#[inline(never)]
fn invalid_grid_error(owner: &str, help: &str) -> Diagnostic {
    Diagnostic::error("invalid 2D grid virtualization configuration on <for>")
        .code(codes::INVALID_VIRTUAL_GRID)
        .component(owner)
        .element("for")
        .help(help)
}

#[cold]
#[inline(never)]
fn invalid_overscan_error(owner: &str, value: &str) -> Diagnostic {
    Diagnostic::error("invalid virtual-overscan attribute on <for>")
        .code(codes::INVALID_VIRTUAL_OVERSCAN)
        .component(owner)
        .element("for")
        .snippet(value)
        .help(format!(
            "provide an integer between 0 and {MAX_VIRTUAL_OVERSCAN}"
        ))
}

#[cold]
#[inline(never)]
fn invalid_ssr_count_error(owner: &str, value: &str) -> Diagnostic {
    Diagnostic::error("invalid virtual-ssr-count attribute on <for>")
        .code(codes::INVALID_VIRTUAL_SSR_COUNT)
        .component(owner)
        .element("for")
        .snippet(value)
        .help(format!(
            "provide a non-negative integer between 0 and {MAX_VIRTUAL_SSR_COUNT} (use 0 to emit only spacers during SSR)"
        ))
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_virtual_nesting_error(owner: &str) -> Diagnostic {
    Diagnostic::error("invalid nesting on virtualized <for>")
        .code(codes::INVALID_VIRTUAL_NESTING)
        .component(owner)
        .element("for")
        .help("a virtualized <for> cannot nest inside another <for>, use recursive id=\"...\", or contain a <boundary>")
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_host_container_error(owner: &str, tag: &str) -> Diagnostic {
    Diagnostic::error(format!("virtualized <for> cannot be placed directly inside <{tag}>"))
        .code(codes::INVALID_VIRTUAL_HOST_CONTAINER)
        .component(owner)
        .element(tag)
        .help("wrap the virtualized <for> in a block container (<div>, <section>), list (<ul>, <ol>), or <tbody> inside a <table>")
}

#[cold]
#[inline(never)]
pub(crate) fn missing_table_cols_error(owner: &str) -> Diagnostic {
    Diagnostic::error("virtualized <for> inside <tbody> requires a statically determinable column count")
        .code(codes::INVALID_VIRTUAL_HOST_CONTAINER)
        .component(owner)
        .element("tbody")
        .help("include static <thead>/<tr>/<th> columns, <colgroup><col>, or static <td> cells inside the row template so table spacers can set colspan")
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_virtual_body_error(owner: &str) -> Diagnostic {
    Diagnostic::error("virtualized <for> body must render a single root element per item")
        .code(codes::INVALID_VIRTUAL_NESTING)
        .component(owner)
        .element("for")
        .help("wrap sibling elements or text nodes inside one root element with key=\"{{item.id}}\" (or use mutually exclusive top-level <if> branches each rendering a single root element)")
}

#[cold]
#[inline(never)]
fn non_exclusive_virtual_branches_error(owner: &str) -> Diagnostic {
    Diagnostic::error("top-level <if> branches in a virtualized <for> must be provably mutually exclusive")
        .code(codes::INVALID_VIRTUAL_NESTING)
        .component(owner)
        .element("for")
        .help("use pairwise-disjoint branch conditions (for example condition=\"row.isHeader\" with condition=\"!row.isHeader\", distinct string/numeric equality values on the same path, or non-overlapping numeric bounds), or wrap them inside one single root element with key=\"{{item.id}}\"")
}

#[cold]
#[inline(never)]
pub(crate) fn page_level_virtual_error(owner: &str) -> Diagnostic {
    Diagnostic::error("virtualized <for> cannot be authored directly in a page template")
        .code(codes::INVALID_VIRTUAL_HOST_CONTAINER)
        .component(owner)
        .element("for")
        .help("move this virtualized <for> into an interactive custom element component (with a sibling .ts or .js file) so the browser runtime can activate it")
}

#[cold]
#[inline(never)]
pub(crate) fn scriptless_virtual_host_error(owner: &str) -> Diagnostic {
    Diagnostic::error("virtualized <for> requires an interactive component host")
        .code(codes::INVALID_VIRTUAL_HOST_CONTAINER)
        .component(owner)
        .element("for")
        .help("add a sibling .ts or .js component class extending WebUIElement; scriptless static hosts stay dormant and cannot activate scrolling virtualization")
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_virtual_sticky_error(owner: &str) -> Diagnostic {
    Diagnostic::error("invalid virtual-sticky placement")
        .code(codes::INVALID_VIRTUAL_STICKY)
        .component(owner)
        .snippet("virtual-sticky")
        .help("place virtual-sticky only on a direct-child heading element inside a conditional <if> branch of a resident (non-sparse) 1D block or list virtualized <for>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::webui::generate_compiled_template;
    use crate::{ComponentRegistration, HtmlParser};
    use webui_protocol::web_ui_fragment::Fragment;

    fn expect_diag_code(template: &str, expected: &str) {
        let server_err = HtmlParser::new()
            .parse("test-list", template)
            .expect_err("server parse should fail");
        let ParserError::Template(diag) = server_err else {
            panic!("expected ParserError::Template, got {server_err:?}");
        };
        assert_eq!(
            diag.error_code(),
            Some(expected),
            "server diagnostic code mismatch for template: {template}"
        );

        let client_err = generate_compiled_template("test-list", template)
            .expect_err("client metadata compile should fail");
        let ParserError::Template(client_diag) = client_err else {
            panic!("expected client ParserError::Template, got {client_err:?}");
        };
        assert_eq!(
            client_diag.error_code(),
            Some(expected),
            "client diagnostic code mismatch for template: {template}"
        );
    }

    #[test]
    fn ordinary_for_emits_no_virtual_plan_or_proto_config() {
        let html =
            r#"<ul><for each="item in items"><li key="{{item.id}}">{{item.name}}</li></for></ul>"#;
        let mut parser = HtmlParser::new();
        parser.parse("plain-list", html).expect("parse ok");
        assert!(!parser.has_virtual_repeat());
        let records = parser.into_fragment_records();
        let root = &records["plain-list"].fragments;
        let for_frag = root
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::ForLoop(fl)) => Some(fl),
                _ => None,
            })
            .expect("for fragment");
        assert!(for_frag.virtual_config.is_none());

        let meta = generate_compiled_template("plain-list", html).expect("client ok");
        assert!(!meta.contains("\"vp\":"));
        assert!(meta.contains(r#""r":[[0,"item",0,[1,0],1]]"#), "{meta}");
        assert!(
            meta.contains(r#""p":["items","id",["item","name"]]"#),
            "{meta}"
        );
    }

    #[test]
    fn compiles_fixed_1d_list_with_pure_flat_row_proof() {
        let html = r#"<div class="list"><for each="item in items" virtual-row-size="44"><div key="{{item.id}}" class="row">{{item.title}}</div></for></div>"#;
        let mut parser = HtmlParser::new();
        parser.parse("fixed-list", html).expect("server parse ok");
        assert!(parser.has_virtual_repeat());

        let meta = generate_compiled_template("fixed-list", html).expect("client ok");
        assert!(meta.contains(r#""r":[[0,"item",0,[1,0],1]]"#), "{meta}");
        assert!(
            meta.contains(r#""p":["items","id",["item","title"]]"#),
            "{meta}"
        );
        assert!(
            meta.contains(r#""vp":[{"v":1,"r":0,"m":0,"rs":44,"sr":0,"an":0,"ck":0,"fl":1}]"#),
            "{meta}"
        );

        // Explicit `px` normalizes to zero extra unit bytes; non-px CSS units emit `ru`/`cu`.
        let px_html = r#"<div class="list"><for each="item in items" virtual-row-size="44px"><div key="{{item.id}}">{{item.title}}</div></for></div>"#;
        let px_meta = generate_compiled_template("px-list", px_html).expect("px ok");
        assert!(
            px_meta.contains(r#""vp":[{"v":1,"r":0,"m":0,"rs":44,"sr":0,"an":0,"ck":0,"fl":1}]"#),
            "{px_meta}"
        );

        let rem_html = r#"<div class="list"><for each="item in items" virtual-row-size="2.75rem"><div key="{{item.id}}">{{item.title}}</div></for></div>"#;
        let rem_meta = generate_compiled_template("rem-list", rem_html).expect("rem ok");
        assert!(rem_meta.contains(r#""rs":2.75,"ru":"rem""#), "{rem_meta}");

        let em_grid = r#"<div role="grid"><for each="cell in cells" virtual-row-size="3em" virtual-column-size="8.5rem" virtual-columns="10"><div key="{{cell.id}}" role="gridcell">{{cell.label}}</div></for></div>"#;
        let em_grid_meta = generate_compiled_template("em-grid", em_grid).expect("em grid ok");
        assert!(
            em_grid_meta.contains(r#""rs":3,"ru":"em""#),
            "{em_grid_meta}"
        );
        assert!(
            em_grid_meta.contains(r#""cs":8.5,"cu":"rem""#),
            "{em_grid_meta}"
        );
    }

    #[test]
    fn compiles_virtual_ssr_count_into_proto_with_zero_client_plan_cost() {
        let base_html = r#"<div class="list"><for each="item in items" virtual-row-size="44"><div key="{{item.id}}" class="row">{{item.title}}</div></for></div>"#;
        let base_meta = generate_compiled_template("base-list", base_html).expect("base meta");

        for (attr_val, expected) in [("0", Some(0)), ("16", Some(16)), ("1000", Some(1000))] {
            let html = format!(
                r#"<div class="list"><for each="item in items" virtual-row-size="44" virtual-ssr-count="{attr_val}"><div key="{{{{item.id}}}}" class="row">{{{{item.title}}}}</div></for></div>"#
            );
            let mut parser = HtmlParser::new();
            parser.parse("capped-list", &html).expect("server parse ok");
            let records = parser.into_fragment_records();
            let for_frag = records["capped-list"]
                .fragments
                .iter()
                .find_map(|f| match f.fragment.as_ref() {
                    Some(Fragment::ForLoop(fl)) => Some(fl),
                    _ => None,
                })
                .expect("for fragment");
            let vcfg = for_frag.virtual_config.as_deref().expect("virtual config");
            assert_eq!(vcfg.ssr_window_rows, expected);

            // Server-only setting adds 0 bytes to client VirtualPlanV1 metadata.
            let capped_meta =
                generate_compiled_template("capped-list", &html).expect("client meta ok");
            assert_eq!(capped_meta, base_meta);
        }

        // Unset leaves ssr_window_rows as None.
        let mut parser = HtmlParser::new();
        parser.parse("base-list", base_html).expect("base parse ok");
        let records = parser.into_fragment_records();
        let for_frag = records["base-list"]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::ForLoop(fl)) => Some(fl),
                _ => None,
            })
            .expect("for fragment");
        assert_eq!(
            for_frag
                .virtual_config
                .as_deref()
                .and_then(|c| c.ssr_window_rows),
            None
        );
    }

    #[test]
    fn custom_element_row_is_not_marked_pure_flat() {
        let html = r#"<div class="list"><for each="item in items" virtual-row-size="44"><mail-row key="{{item.id}}" title="{{item.title}}"></mail-row></for></div>"#;
        let meta = generate_compiled_template("mail-list", html).expect("client ok");
        assert!(
            meta.contains(r#""vp":[{"v":1,"r":0,"m":0,"rs":44,"sr":0,"an":0,"ck":0,"fl":0}]"#),
            "{meta}"
        );
    }

    #[test]
    fn compiles_measured_end_anchored_sparse_with_ancestor_scroll_root() {
        let html = r##"<div id="scroller"><header>Chat</header><ul class="log"><for each="turn in windowTurns" virtual-estimate-size="96" virtual-scroll-root="#scroller" virtual-anchor="end" virtual-count="{{totalTurns}}" virtual-start="{{windowStart}}" @virtual-range="{onRange(e)}" virtual-overscan="6"><li key="{{turn.id}}">{{turn.text}}</li></for></ul></div>"##;
        let mut parser = HtmlParser::new();
        parser.parse("chat-log", html).expect("server parse ok");

        let meta = generate_compiled_template("chat-log", html).expect("client ok");
        assert!(
            meta.contains(r#""m":1,"rs":96,"sr":[1],"an":1,"ck":1,"fl":3"#),
            "{meta}"
        );
        assert!(
            meta.contains(r#""ct":"totalTurns","st":"windowStart""#),
            "{meta}"
        );
        assert!(
            meta.contains(r#""rh":["onRange",[["e"]]],"ov":6"#),
            "{meta}"
        );
    }

    #[test]
    fn compiles_table_body_and_2d_aria_grid_and_sticky_headings() {
        let table_html = r##"<div id="tscroll"><table><thead><tr><th>A</th><th>B</th><th>C</th></tr></thead><tbody><for each="row in rows" virtual-row-size="36" virtual-scroll-root="#tscroll"><tr key="{{row.id}}"><td>{{row.a}}</td><td>{{row.b}}</td><td>{{row.c}}</td></tr></for></tbody></table></div>"##;
        let table_meta = generate_compiled_template("audit-table", table_html).expect("table ok");
        assert!(
            table_meta.contains(r#""sr":[1],"an":0,"ck":2,"fl":1,"tc":3"#),
            "{table_meta}"
        );

        let grid_html = r#"<div role="grid"><for each="cell in cells" virtual-row-size="96" virtual-column-size="96" virtual-columns="{{cols}}"><div key="{{cell.id}}" role="gridcell">{{cell.label}}</div></for></div>"#;
        let grid_meta = generate_compiled_template("icon-grid", grid_html).expect("grid ok");
        assert!(
            grid_meta.contains(r#""m":2,"rs":96,"sr":0,"an":0,"ck":3,"fl":9,"cs":96,"cp":"cols""#),
            "{grid_meta}"
        );

        let sticky_html = r#"<div><for each="row in rows" virtual-row-size="44"><if condition="row.isHeader"><h2 key="{{row.id}}" virtual-sticky>{{row.title}}</h2></if><if condition="!row.isHeader"><div key="{{row.id}}">{{row.label}}</div></if></for></div>"#;
        let mut parser = HtmlParser::new();
        parser
            .parse("grouped-list", sticky_html)
            .expect("sticky server ok");
        let sticky_meta =
            generate_compiled_template("grouped-list", sticky_html).expect("sticky client ok");
        assert!(sticky_meta.contains("data-wv-sticky"), "{sticky_meta}");
        assert!(!sticky_meta.contains("virtual-sticky"), "{sticky_meta}");
        assert!(sticky_meta.contains(r#""fl":4"#), "{sticky_meta}");
        assert!(sticky_meta.contains(r#""sk":[[0],[2]]"#), "{sticky_meta}");
        assert!(
            sticky_meta.contains(r#"["row","isHeader"]"#),
            "{sticky_meta}"
        );

        // `key` authored directly on virtualized `<for>` works for both single-root
        // and multi-branch `<if>` row bodies without repeating `key` on each branch.
        let direct_key_html = r#"<div><for each="row in rows" key="{{row.id}}" virtual-row-size="44"><if condition="row.isHeader"><h2 virtual-sticky>{{row.title}}</h2></if><if condition="!row.isHeader"><div>{{row.label}}</div></if></for></div>"#;
        let mut direct_parser = HtmlParser::new();
        direct_parser
            .parse("grouped-direct-key", direct_key_html)
            .expect("virtual direct key server ok");
        let direct_meta = generate_compiled_template("grouped-direct-key", direct_key_html)
            .expect("virtual direct key client ok");
        assert!(
            direct_meta.contains(r#""r":[[0,"row",0,[1,0],1]]"#),
            "{direct_meta}"
        );
        assert!(
            direct_meta.contains(r#""p":["rows","id","#),
            "{direct_meta}"
        );
        assert!(direct_meta.contains("data-wv-sticky"), "{direct_meta}");

        // Duplicate `key` on both virtualized `<for>` and its child element fails with `invalid-for-key`.
        expect_diag_code(
            r#"<div><for each="x in xs" key="{{x.id}}" virtual-row-size="40"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_FOR_KEY,
        );
        // Virtualized key path parity: `$id` accepted, `foo-bar` and `1abc` rejected on `<for>` and child.
        let dollar_virt = generate_compiled_template(
            "virt-dollar",
            r#"<div><for each="x in xs" key="{{x.$id}}" virtual-row-size="40"><div>{{x.v}}</div></for></div>"#,
        )
        .expect("virtual direct $id key ok");
        assert!(dollar_virt.contains(r#""$id""#), "{dollar_virt}");
        for bad in ["{{x.foo-bar}}", "{{x.1abc}}"] {
            expect_diag_code(
                &format!(
                    r#"<div><for each="x in xs" key="{bad}" virtual-row-size="40"><div>{{{{x.v}}}}</div></for></div>"#
                ),
                codes::INVALID_FOR_KEY,
            );
            expect_diag_code(
                &format!(
                    r#"<div><for each="x in xs" virtual-row-size="40"><div key="{bad}">{{{{x.v}}}}</div></for></div>"#
                ),
                codes::INVALID_FOR_KEY,
            );
        }
    }

    #[test]
    fn rejects_all_invalid_virtual_configurations_with_stable_codes() {
        // conflicting-virtual-sizing
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40" virtual-estimate-size="50"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::CONFLICTING_VIRTUAL_SIZING,
        );
        // missing-virtual-sizing
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-anchor="end"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::MISSING_VIRTUAL_SIZING,
        );
        // unknown-virtual-attribute (even when a valid sizing attr is present)
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40" virtual-overscann="4"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::UNKNOWN_VIRTUAL_ATTRIBUTE,
        );
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40" @virtual-ranges="{onRange(e)}"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::UNKNOWN_VIRTUAL_ATTRIBUTE,
        );
        // invalid-virtual-size (zero, negative, percent, unknown unit)
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="0"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_SIZE,
        );
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="0rem"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_SIZE,
        );
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="50%"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_SIZE,
        );
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="3foo"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_SIZE,
        );
        // missing-virtual-key
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40"><div>{{x.v}}</div></for></div>"#,
            codes::MISSING_VIRTUAL_KEY,
        );
        // invalid-virtual-scroll-root (syntax & missing ancestor)
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40" virtual-scroll-root=".cls"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_SCROLL_ROOT,
        );
        expect_diag_code(
            r##"<div><for each="x in xs" virtual-row-size="40" virtual-scroll-root="#missing"><div key="{{x.id}}">{{x.v}}</div></for></div>"##,
            codes::INVALID_VIRTUAL_SCROLL_ROOT,
        );
        // invalid-virtual-anchor
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40" virtual-anchor="middle"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_ANCHOR,
        );
        // invalid-virtual-sparse
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40" virtual-count="{{total}}"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_SPARSE,
        );
        // invalid-virtual-grid
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-estimate-size="40" virtual-column-size="40" virtual-columns="4"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_GRID,
        );
        // invalid-virtual-overscan
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40" virtual-overscan="100"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_OVERSCAN,
        );
        // invalid-virtual-ssr-count (non-integer, negative, signed, empty, dynamic, out-of-bounds)
        for bad in [
            "",
            "   ",
            "-1",
            "+16",
            "12.5",
            "abc",
            "{{n}}",
            "1001",
            "99999999999",
        ] {
            let tpl = format!(
                r#"<div><for each="x in xs" virtual-row-size="40" virtual-ssr-count="{bad}"><div key="{{{{x.id}}}}">{{{{x.v}}}}</div></for></div>"#
            );
            expect_diag_code(&tpl, codes::INVALID_VIRTUAL_SSR_COUNT);
        }
        // virtual-ssr-count without sizing attribute -> missing-virtual-sizing
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-ssr-count="16"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
            codes::MISSING_VIRTUAL_SIZING,
        );
        // invalid-virtual-nesting (nested <for> and recursive <for id="...">)
        expect_diag_code(
            r#"<div><for each="g in groups"><for each="x in g.xs" virtual-row-size="40"><div key="{{x.id}}">{{x.v}}</div></for></for></div>"#,
            codes::INVALID_VIRTUAL_NESTING,
        );
        expect_diag_code(
            r#"<ul role="tree"><for id="fav-node" each="node in roots" virtual-row-size="32"><li key="{{node.id}}" role="treeitem"><span>{{node.title}}</span><if condition="node.children"><ul role="group"><for id="fav-node" each="node in node.children" /></ul></if></li></for></ul>"#,
            codes::INVALID_VIRTUAL_NESTING,
        );
        // invalid-virtual-host-container (select, table-only parents, shadow root, nested template)
        expect_diag_code(
            r#"<select><for each="x in xs" virtual-row-size="30"><option key="{{x.id}}">{{x.v}}</option></for></select>"#,
            codes::INVALID_VIRTUAL_HOST_CONTAINER,
        );
        expect_diag_code(
            r#"<table><thead><for each="x in xs" virtual-row-size="30"><tr key="{{x.id}}"><th>{{x.v}}</th></tr></for></thead></table>"#,
            codes::INVALID_VIRTUAL_HOST_CONTAINER,
        );
        expect_diag_code(
            r#"<table><tfoot><for each="x in xs" virtual-row-size="30"><tr key="{{x.id}}"><td>{{x.v}}</td></tr></for></tfoot></table>"#,
            codes::INVALID_VIRTUAL_HOST_CONTAINER,
        );
        expect_diag_code(
            r#"<table><tbody><tr><for each="x in xs" virtual-row-size="30"><td key="{{x.id}}">{{x.v}}</td></for></tr></tbody></table>"#,
            codes::INVALID_VIRTUAL_HOST_CONTAINER,
        );
        expect_diag_code(
            r#"<template shadowrootmode="open"><for each="x in xs" virtual-row-size="40"><div key="{{x.id}}">{{x.v}}</div></for></template>"#,
            codes::INVALID_VIRTUAL_HOST_CONTAINER,
        );
        expect_diag_code(
            r##"<div id="sc"><template><for each="x in xs" virtual-row-size="40" virtual-scroll-root="#sc"><div key="{{x.id}}">{{x.v}}</div></for></template></div>"##,
            codes::INVALID_VIRTUAL_HOST_CONTAINER,
        );
        // multi-root virtual body rejected
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="40"><div key="{{x.id}}">{{x.a}}</div><div>{{x.b}}</div></for></div>"#,
            codes::INVALID_VIRTUAL_NESTING,
        );
        // invalid-virtual-sticky outside virtual <for>
        expect_diag_code(
            r#"<h2 virtual-sticky>Header</h2>"#,
            codes::INVALID_VIRTUAL_STICKY,
        );
        // invalid-virtual-sticky in sparse mode (off-slice headings are not resident)
        expect_diag_code(
            r#"<div><for each="row in rows" virtual-row-size="40" virtual-count="{{total}}" virtual-start="{{offset}}" @virtual-range="{onRange(e)}"><if condition="row.isHeader"><h2 key="{{row.id}}" virtual-sticky>{{row.title}}</h2></if><if condition="!row.isHeader"><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            codes::INVALID_VIRTUAL_STICKY,
        );
    }

    #[test]
    fn rejects_page_level_virtual_repeat() {
        let err = HtmlParser::new()
            .parse(
                "index.html",
                r#"<html><body><div><for each="x in xs" virtual-row-size="40"><div key="{{x.id}}">{{x.v}}</div></for></div></body></html>"#,
            )
            .expect_err("page-level virtual repeat should be rejected");
        let ParserError::Template(diag) = err else {
            panic!("expected template diagnostic, got {err:?}");
        };
        assert_eq!(
            diag.error_code(),
            Some(codes::INVALID_VIRTUAL_HOST_CONTAINER)
        );
    }

    #[test]
    fn rejects_virtual_plans_in_scriptless_component_root_and_local_blocks() {
        for template in [
            r#"<div><for each="x in xs" virtual-row-size="40"><div key="{{x.id}}">{{x.name}}</div></for></div>"#,
            r#"<div><if condition="show"><for each="x in xs" virtual-row-size="40"><div key="{{x.id}}">{{x.name}}</div></for></if></div>"#,
            r#"<div><for each="x in xs" virtual-row-size="40" virtual-count="{{total}}" virtual-start="{{offset}}" @virtual-range="{onRange(e)}"><div key="{{x.id}}">{{x.name}}</div></for></div>"#,
        ] {
            let mut parser =
                HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
            parser
                .component_registry
                .register_component(ComponentRegistration::new(
                    "dormant-list",
                    template,
                    None,
                    false,
                ))
                .expect("register ok");
            parser
                .parse("index.html", "<dormant-list></dormant-list>")
                .expect("entry parse ok");
            let err = parser
                .take_plugin_artifacts()
                .expect_err("scriptless virtual component should fail during template compilation");
            let ParserError::Template(diag) = err else {
                panic!("expected template diagnostic, got {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(codes::INVALID_VIRTUAL_HOST_CONTAINER)
            );
        }
    }

    #[test]
    fn conditional_virtual_repeat_inherits_table_list_and_enclosing_scroll_root() {
        let table_cond = r##"<div id="tscroll"><table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><if condition="ready"><for each="row in rows" virtual-row-size="36" virtual-scroll-root="#tscroll"><tr key="{{row.id}}"><td>{{row.a}}</td><td>{{row.b}}</td></tr></for></if></tbody></table></div>"##;
        let table_meta = generate_compiled_template("cond-table", table_cond).expect("table ok");
        assert!(
            table_meta.contains(r#""sr":"tscroll","an":0,"ck":2,"fl":1,"tc":2"#),
            "{table_meta}"
        );

        let list_cond = r#"<ul><if condition="ready"><for each="item in items" virtual-row-size="32"><li key="{{item.id}}">{{item.name}}</li></for></if></ul>"#;
        let list_meta = generate_compiled_template("cond-list", list_cond).expect("list ok");
        assert!(list_meta.contains(r#""ck":1"#), "{list_meta}");
    }

    #[test]
    fn validates_top_level_if_branch_exclusivity_in_virtual_for() {
        let valid_cases = [
            // Boolean complement (including braced condition syntax + sticky).
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="{{row.isHeader}}"><h2 key="{{row.id}}" virtual-sticky>{{row.title}}</h2></if><if condition="{{!row.isHeader}}"><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            // 3-way discriminated union + negated conjunction fallback.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.kind == 'header'"><h2 key="{{row.id}}" virtual-sticky>{{row.title}}</h2></if><if condition="row.kind == 'divider'"><hr key="{{row.id}}" /></if><if condition="row.kind != 'header' && row.kind != 'divider'"><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            // 3-way chained boolean conjunctions.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.isHeader"><h2 key="{{row.id}}">{{row.title}}</h2></if><if condition="!row.isHeader && row.isCompact"><div key="{{row.id}}" class="c">{{row.title}}</div></if><if condition="!row.isHeader && !row.isCompact"><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            // Non-overlapping numeric bounds.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.score < 50"><div key="{{row.id}}" class="low">{{row.title}}</div></if><if condition="row.score >= 50 && row.score < 80"><div key="{{row.id}}" class="mid">{{row.title}}</div></if><if condition="row.score >= 80"><div key="{{row.id}}" class="high">{{row.title}}</div></if></for></div>"#,
            // De Morgan disjunction vs negated conjunction.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.isHeader || row.isPinned"><h2 key="{{row.id}}">{{row.title}}</h2></if><if condition="!row.isHeader && !row.isPinned"><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            // Quote normalization on == / !=.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.kind == 'header'"><h2 key="{{row.id}}">{{row.title}}</h2></if><if condition='row.kind != "header"'><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            // Swapped path-to-path ordered comparisons.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.a < row.b"><div key="{{row.id}}">lt</div></if><if condition="row.b <= row.a"><div key="{{row.id}}">ge</div></if></for></div>"#,
        ];
        for (idx, html) in valid_cases.iter().enumerate() {
            let tag = format!("valid-branches-{idx}");
            generate_compiled_template(&tag, html)
                .unwrap_or_else(|e| panic!("valid branch case {idx} failed client compile: {e}"));
            let mut parser =
                HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
            parser
                .component_registry
                .register_component(ComponentRegistration::new(&tag, *html, None, true))
                .expect("register ok");
            parser
                .parse("index.html", &format!("<{tag}></{tag}>"))
                .unwrap_or_else(|e| panic!("valid branch case {idx} failed SSR parse: {e}"));
        }

        let invalid_cases = [
            // Unrelated boolean guards (can both be true).
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.isHeader"><h2 key="{{row.id}}">{{row.title}}</h2></if><if condition="row.isPinned"><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            // Duplicate condition.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.kind == 'header'"><h2 key="{{row.id}}">{{row.title}}</h2></if><if condition="row.kind == 'header'"><div key="{{row.id}}">{{row.title}}</div></if></for></div>"#,
            // Overlapping inclusive numeric bounds (overlap at 50).
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.score <= 50"><div key="{{row.id}}">a</div></if><if condition="row.score >= 50"><div key="{{row.id}}">b</div></if></for></div>"#,
            // JS loose-equality overlapping string literals ('1' vs '01' both == 1; '' vs '0' both == 0; '0x10' vs '16' both == 16; '\u{FEFF}' vs '0' both == 0).
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.code == '1'"><div key="{{row.id}}">a</div></if><if condition="row.code == '01'"><div key="{{row.id}}">b</div></if></for></div>"#,
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.code == ''"><div key="{{row.id}}">a</div></if><if condition="row.code == '0'"><div key="{{row.id}}">b</div></if></for></div>"#,
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.code == '0x10'"><div key="{{row.id}}">a</div></if><if condition="row.code == '16'"><div key="{{row.id}}">b</div></if></for></div>"#,
            "<div><for each=\"row in rows\" virtual-row-size=\"40\"><if condition=\"row.code == '\u{FEFF}'\"><div key=\"{{row.id}}\">a</div></if><if condition=\"row.code == '0'\"><div key=\"{{row.id}}\">b</div></if></for></div>",
            "<div><for each=\"row in rows\" virtual-row-size=\"40\"><if condition=\"row.code == '\u{FEFF}1'\"><div key=\"{{row.id}}\">a</div></if><if condition=\"row.code == '1'\"><div key=\"{{row.id}}\">b</div></if></for></div>",
            // Truthy vs loose `== false` (in JS `"0"` satisfies both).
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.flag"><div key="{{row.id}}">a</div></if><if condition="row.flag == false"><div key="{{row.id}}">b</div></if></for></div>"#,
            // Partially overlapping OR (`!row.a && row.b` matches both).
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.a || row.b"><div key="{{row.id}}">a</div></if><if condition="!row.a"><div key="{{row.id}}">b</div></if></for></div>"#,
            // Exclusive pair + third overlapping branch.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.isHeader"><h2 key="{{row.id}}">h</h2></if><if condition="!row.isHeader"><div key="{{row.id}}">i</div></if><if condition="row.isSpecial"><div key="{{row.id}}">s</div></if></for></div>"#,
            // Unparseable/missing condition alongside another branch.
            r#"<div><for each="row in rows" virtual-row-size="40"><if condition="row.isHeader"><h2 key="{{row.id}}">h</h2></if><if condition=""><div key="{{row.id}}">i</div></if></for></div>"#,
        ];
        for (idx, html) in invalid_cases.iter().enumerate() {
            expect_diag_code(html, codes::INVALID_VIRTUAL_NESTING);
            // Also verify SSR parse path rejects identically.
            let tag = format!("invalid-branches-{idx}");
            let mut parser =
                HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
            parser
                .component_registry
                .register_component(ComponentRegistration::new(&tag, *html, None, true))
                .expect("register ok");
            let err = parser
                .parse("index.html", &format!("<{tag}></{tag}>"))
                .expect_err("expected SSR parse to reject non-exclusive virtual branches");
            let ParserError::Template(diag) = err else {
                panic!("case {idx}: expected template diagnostic, got {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(codes::INVALID_VIRTUAL_NESTING),
                "case {idx}: unexpected SSR diagnostic code"
            );
        }
    }

    #[test]
    fn nested_table_cells_do_not_inflate_outer_spacer_colspan() {
        let cases = [
            // Single outer <th> containing a nested <table><tr><td>...</td></tr></table> -> colspan 1.
            (
                "nested-one-col",
                r##"<div id="sc"><table><thead><tr><th><table><tr><td>inner</td></tr></table></th></tr></thead><tbody><for each="r in rows" virtual-row-size="36" virtual-scroll-root="#sc"><tr key="{{r.id}}"><td>{{r.a}}</td></tr></for></tbody></table></div>"##,
                1u32,
            ),
            // Nested table inside first <th> must not terminate outer <tr> before second <th> -> colspan 2.
            (
                "nested-two-col",
                r##"<div id="sc"><table><thead><tr><th><table><tr><td>a</td><td>b</td></tr></table></th><th>Second</th></tr></thead><tbody><for each="r in rows" virtual-row-size="36" virtual-scroll-root="#sc"><tr key="{{r.id}}"><td>{{r.a}}</td><td>{{r.b}}</td></tr></for></tbody></table></div>"##,
                2u32,
            ),
            // Nested table inside <caption> must be ignored so outer <colgroup> wins -> colspan 3.
            (
                "nested-caption-colgroup",
                r##"<div id="sc"><table><caption><table><colgroup><col span="5"></colgroup><tr><td>cap</td></tr></table></caption><colgroup><col span="3"></colgroup><tbody><for each="r in rows" virtual-row-size="36" virtual-scroll-root="#sc"><tr key="{{r.id}}"><td>{{r.a}}</td><td>{{r.b}}</td><td>{{r.c}}</td></tr></for></tbody></table></div>"##,
                3u32,
            ),
            // No <thead>/<colgroup>: row fallback must ignore nested table inside <td> -> colspan 2.
            (
                "nested-row-fallback",
                r##"<div id="sc"><table><tbody><for each="r in rows" virtual-row-size="36" virtual-scroll-root="#sc"><tr key="{{r.id}}"><td><table><tr><td>sub1</td><td>sub2</td></tr></table></td><td>{{r.b}}</td></tr></for></tbody></table></div>"##,
                2u32,
            ),
        ];

        for (name, template, expected_cols) in cases {
            let meta = generate_compiled_template(name, template).expect("client meta ok");
            let expected_tc = format!(r#""tc":{expected_cols}"#);
            assert!(
                meta.contains(&expected_tc),
                "{name}: expected {expected_tc} in client meta: {meta}"
            );

            let mut parser =
                HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
            parser
                .component_registry
                .register_component(ComponentRegistration::new(name, template, None, true))
                .expect("register ok");
            parser
                .parse("index.html", &format!("<{name}></{name}>"))
                .expect("ssr parse ok");
            let records = parser.into_fragment_records();
            let ssr_cols = records[name]
                .fragments
                .iter()
                .find_map(|frag| match frag.fragment.as_ref() {
                    Some(Fragment::ForLoop(for_frag)) => {
                        for_frag.virtual_config.as_ref().map(|v| v.table_cols)
                    }
                    _ => None,
                })
                .expect("expected virtual for fragment");
            assert_eq!(
                ssr_cols, expected_cols,
                "{name}: SSR table_cols diverged from expected {expected_cols}"
            );
        }
    }

    #[test]
    fn shadow_wrapper_with_light_virtual_child_emits_closing_virtual_style_hook() {
        let mut parser =
            HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "light-vlist",
                r#"<div class="vp"><for each="item in items" virtual-row-size="40"><div key="{{item.id}}">{{item.name}}</div></for></div>"#,
                None,
                true,
            ))
            .expect("register child");
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "shadow-host",
                r#"<template shadowrootmode="open"><section><light-vlist></light-vlist></section></template>"#,
                None,
                true,
            ))
            .expect("register shadow parent");
        parser
            .parse("index.html", "<shadow-host></shadow-host>")
            .expect("parse ok");
        let records = parser.into_fragment_records();
        let has_hook = records["shadow-host"].fragments.iter().any(|f| {
            matches!(
                f.fragment.as_ref(),
                Some(Fragment::Signal(sig)) if sig.raw && sig.value == "}}}webui:shadow_virtual_styles"
            )
        });
        assert!(
            has_hook,
            "enclosing shadow root must emit shadow_virtual_styles when build contains virtual lists"
        );
    }

    #[test]
    fn virtual_base_css_has_no_has_selectors_and_ssr_marks_containers_and_tables() {
        assert!(
            !VIRTUAL_BASE_CSS.contains(":has("),
            "VIRTUAL_BASE_CSS must not contain :has() selectors: {VIRTUAL_BASE_CSS}"
        );
        assert!(VIRTUAL_BASE_CSS.contains("[data-wv-list]{overflow-anchor:none}"));
        assert!(VIRTUAL_BASE_CSS.contains("table[data-wv-table]{table-layout:fixed}"));

        let raw_of = |records: &webui_protocol::WebUIFragmentRecords, id: &str| -> String {
            records[id]
                .fragments
                .iter()
                .filter_map(|f| match f.fragment.as_ref() {
                    Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                    _ => None,
                })
                .collect()
        };

        // 1. Direct wrapper, conditional wrapper, and ordinary non-virtual sibling.
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "v-comp",
                r#"<div class="plain"><for each="x in plain"><span key="{{x.id}}">{{x.v}}</span></for></div><div class="vp"><if condition="ready"><for each="item in items" virtual-row-size="40"><div key="{{item.id}}">{{item.v}}</div></for></if></div>"#,
            )
            .expect("parse ok");
        let records = parser.into_fragment_records();
        let raw = raw_of(&records, "v-comp");
        assert!(
            raw.contains(r#"<div class="plain">"#),
            "non-virtual container must not get data-wv-list: {raw}"
        );
        assert!(
            raw.contains(r#"<div class="vp" data-wv-list>"#),
            "virtual container must get data-wv-list in SSR: {raw}"
        );

        // 2. Table with virtualized tbody emits both data-wv-table and data-wv-list.
        let mut table_parser = HtmlParser::new();
        table_parser
            .parse(
                "v-table",
                r##"<div id="sc"><table class="t"><thead><tr><th>A</th></tr></thead><tbody><for each="r in rows" virtual-row-size="36" virtual-scroll-root="#sc"><tr key="{{r.id}}"><td>{{r.a}}</td></tr></for></tbody></table></div>"##,
            )
            .expect("table parse ok");
        let trec = table_parser.into_fragment_records();
        let traw = raw_of(&trec, "v-table");
        assert!(
            traw.contains(r#"<table class="t" data-wv-table>"#),
            "virtualized table must get data-wv-table: {traw}"
        );
        assert!(
            traw.contains(r#"<tbody data-wv-list>"#),
            "virtualized tbody must get data-wv-list: {traw}"
        );
        assert!(
            traw.contains(r#"<div id="sc">"#),
            "outer scroll root must not get data-wv-list: {traw}"
        );

        // 3. Light DOM host-direct virtual <for> marks the host tag itself.
        let mut light_parser =
            HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
        light_parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "light-direct",
                r#"<template><for each="item in items" virtual-row-size="40"><div key="{{item.id}}">{{item.v}}</div></for></template>"#,
                None,
                true,
            ))
            .expect("register ok");
        light_parser
            .parse("index.html", "<light-direct></light-direct>")
            .expect("entry parse ok");
        let lrec = light_parser.into_fragment_records();
        let entry_raw = raw_of(&lrec, "index.html");
        assert!(
            entry_raw.contains("<light-direct data-wv-list>"),
            "host-direct light virtual component must emit data-wv-list on host: {entry_raw}"
        );

        // 4. <boundary>-wrapped virtual <for> still marks its enclosing container with data-wv-list.
        let mut b_parser =
            HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
        b_parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "v-boundary",
                r#"<template><div class="bvp"><boundary name="feed"><for each="item in items" virtual-row-size="40"><div key="{{item.id}}">{{item.v}}</div></for><fallback><p>Loading</p></fallback></boundary></div></template>"#,
                None,
                true,
            ))
            .expect("register boundary component");
        b_parser
            .parse(
                "index.html",
                "<html><body><v-boundary></v-boundary></body></html>",
            )
            .expect("boundary parse ok");
        let brec = b_parser.into_fragment_records();
        let braw = raw_of(&brec, "v-boundary");
        assert!(
            braw.contains(r#"<div class="bvp" data-wv-list>"#),
            "boundary-wrapped virtual container must get data-wv-list in SSR: {braw}"
        );
    }
}
