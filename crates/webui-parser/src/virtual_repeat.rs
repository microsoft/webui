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
use crate::html_parser::{self as html, find_matching_end, find_tag_close, parse_tag, Tag};
use crate::{Diagnostic, ParserError, Result};

/// Maximum allowed explicit `virtual-overscan` value.
pub(crate) const MAX_VIRTUAL_OVERSCAN: u32 = 64;

/// Static virtualizer base stylesheet emitted once only when a build contains
/// at least one virtualized `<for>`.
pub const VIRTUAL_BASE_CSS: &str = concat!(
    "[data-wv-spacer]{display:block;block-size:0;margin:0;padding:0;border:0;",
    "list-style:none;pointer-events:none;user-select:none;contain:strict}",
    "tr[data-wv-spacer]{display:table-row;contain:none}",
    "tr[data-wv-spacer]>td{padding:0;border:0;line-height:0}",
    "[data-wv-spacer^=\"grid-\"]{grid-column:1 / -1}",
    "[data-wv-sticky]{position:sticky;inset-block-start:0;z-index:1}",
    ":has(>[data-wv-spacer]){overflow-anchor:none}",
    "table:has(>tbody>tr[data-wv-spacer]){table-layout:fixed}",
);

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
    pub(crate) scroll_root: VirtualScrollRoot,
    pub(crate) anchor: VirtualAnchor,
    pub(crate) column_size: Option<f64>,
    pub(crate) columns: Option<VirtualColumns>,
    pub(crate) count_path: Option<String>,
    pub(crate) start_path: Option<String>,
    pub(crate) range_handler_raw: Option<String>,
    pub(crate) overscan: Option<u32>,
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
    pub(crate) table_cols: u32,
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
    let (base_mode, row_size) = resolve_sizing(owner, raw.row_size, raw.estimate_size)?;
    let scroll_root = resolve_scroll_root(owner, raw.scroll_root)?;
    let anchor = resolve_anchor(owner, raw.anchor)?;
    let (count_path, start_path, range_handler_raw) =
        resolve_sparse(owner, raw.count, raw.start, raw.range)?;
    let (column_size, columns) = resolve_grid(owner, base_mode, raw.column_size, raw.columns)?;
    let overscan = resolve_overscan(owner, raw.overscan)?;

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
        scroll_root,
        anchor,
        column_size,
        columns,
        count_path,
        start_path,
        range_handler_raw,
        overscan,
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
            name if name.starts_with("virtual-") => {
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
) -> Result<(VirtualMode, f64)> {
    match (row_size, estimate_size) {
        (Some(_), Some(_)) => Err(conflicting_sizing_error(owner).into()),
        (None, None) => Err(missing_sizing_error(owner).into()),
        (Some(raw), None) => Ok((
            VirtualMode::Fixed,
            parse_positive_px(owner, "virtual-row-size", raw)?,
        )),
        (None, Some(raw)) => Ok((
            VirtualMode::Measured,
            parse_positive_px(owner, "virtual-estimate-size", raw)?,
        )),
    }
}

fn parse_positive_px(owner: &str, attr: &str, raw: Option<&str>) -> Result<f64> {
    let text = raw.unwrap_or_default().trim();
    if text.is_empty() || text.contains("{{") {
        return Err(invalid_size_error(owner, attr, text).into());
    }
    let parsed = text
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0);
    parsed.ok_or_else(|| invalid_size_error(owner, attr, text).into())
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
) -> Result<(Option<f64>, Option<VirtualColumns>)> {
    match (column_size, columns) {
        (None, None) => Ok((None, None)),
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
            let col_px = parse_positive_px(owner, "virtual-column-size", col_size_raw)?;
            let cols = parse_virtual_columns(owner, cols_raw.unwrap_or_default())?;
            Ok((Some(col_px), Some(cols)))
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

    if matches!(
        parent_tag.to_ascii_lowercase().as_str(),
        "select" | "optgroup" | "colgroup" | "svg" | "math"
    ) {
        return Err(invalid_host_container_error(owner, parent_tag).into());
    }

    if attrs.is_grid() {
        if parent_tag.eq_ignore_ascii_case("tbody") {
            return Err(invalid_host_container_error(owner, parent_tag).into());
        }
        let is_aria_grid = matches!(parent_role, Some("grid" | "treegrid"));
        return Ok((
            VirtualContainerKind::VirtualContainerGrid2d,
            0,
            is_aria_grid,
        ));
    }

    let lower = parent_tag.to_ascii_lowercase();
    match lower.as_str() {
        "ul" | "ol" | "menu" => Ok((VirtualContainerKind::VirtualContainerList, 0, false)),
        "tbody" => {
            let table_cols = open_elements
                .iter()
                .rev()
                .find(|el| el.tag_name.eq_ignore_ascii_case("table"))
                .map(|el| el.table_cols)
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
    sticky_ranges: Vec<Range<usize>>,
    sticky_condition: Option<ConditionExpr>,
}

/// Iteratively analyze a virtualized `<for>` body for required `key`, optional
/// `virtual-sticky`, `PURE_FLAT_ROW` eligibility, and table row column count.
pub(crate) fn analyze_virtual_body(
    owner: &str,
    item_var: &str,
    body: &str,
    container_kind: VirtualContainerKind,
    is_grid: bool,
) -> Result<VirtualBodyAnalysis> {
    let mut acc = RootScanAcc::default();
    scan_top_level_row_roots(owner, item_var, body, &mut acc)?;

    let Some(key_path) = acc.key_path else {
        return Err(missing_virtual_key_error(owner, item_var).into());
    };

    let has_nested_sticky = has_nested_virtual_sticky(body, &acc.sticky_ranges);
    if has_nested_sticky
        || (!acc.sticky_ranges.is_empty()
            && (is_grid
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
    let mut cursor = 0usize;
    let mut saw_concrete_root = false;
    while cursor < body.len() {
        cursor = skip_trivia(body, cursor);
        if cursor >= body.len() {
            break;
        }
        let Some(tag) = parse_tag(&body[cursor..]) else {
            break;
        };
        if tag.closing {
            break;
        }
        if tag.name == "if" {
            let cond_raw = tag.attr("condition").unwrap_or_default();
            let body_start = cursor + tag.close + 1;
            let Some((rel_end, rel_close_end)) =
                find_matching_end(&body[cursor..], "if", tag.close + 1)
            else {
                break;
            };
            let branch_end = cursor + rel_end;
            let mut branch_cursor = skip_trivia(body, body_start);
            if branch_cursor < branch_end {
                if let Some(child_tag) = parse_tag(&body[branch_cursor..branch_end]) {
                    if !child_tag.closing && !matches!(child_tag.name, "if" | "for" | "outlet") {
                        inspect_root_element_tag(
                            (owner, item_var),
                            &child_tag,
                            branch_cursor,
                            Some(cond_raw),
                            acc,
                        )?;
                        saw_concrete_root = true;
                    }
                }
            }
            branch_cursor = cursor + rel_close_end;
            cursor = branch_cursor;
            continue;
        }
        if matches!(tag.name, "for" | "outlet") {
            return Err(invalid_virtual_nesting_error(owner).into());
        }
        if !saw_concrete_root {
            inspect_root_element_tag((owner, item_var), &tag, cursor, None, acc)?;
        }
        break;
    }
    Ok(())
}

fn inspect_root_element_tag(
    (owner, item_var): (&str, &str),
    tag: &Tag<'_>,
    tag_offset: usize,
    branch_condition: Option<&str>,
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
            if let Some(cond_str) = branch_condition {
                if let Ok(expr) = ConditionParser::new().parse(cond_str) {
                    acc.sticky_condition = Some(expr);
                }
            }
        }
    }
    if let Some(range) = found_key {
        acc.key_ranges.push(range);
    } else if branch_condition.is_some() {
        return Err(missing_virtual_key_error(owner, item_var).into());
    }
    Ok(())
}

fn parse_relative_item_key(owner: &str, item_var: &str, raw: &str) -> Result<String> {
    let Some(inner) = parse_braced_path(raw) else {
        return Err(invalid_virtual_key_error(owner, item_var, raw).into());
    };
    if inner == item_var {
        return Ok(String::new());
    }
    let Some(rest) = inner
        .strip_prefix(item_var)
        .and_then(|s| s.strip_prefix('.'))
    else {
        return Err(invalid_virtual_key_error(owner, item_var, raw).into());
    };
    if rest.is_empty() || !is_valid_dotted_path(rest) {
        return Err(invalid_virtual_key_error(owner, item_var, raw).into());
    }
    Ok(rest.to_string())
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

/// Count direct `<td>`/`<th>` cells inside the first `<tr>` in `body` (or `<thead>`).
pub(crate) fn count_first_tr_cells(html: &str) -> u32 {
    let bytes = html.as_bytes();
    let mut i = 0usize;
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
        if !in_tr {
            if !tag.closing && tag.name.eq_ignore_ascii_case("tr") {
                in_tr = true;
            }
        } else if tag.closing && tag.name.eq_ignore_ascii_case("tr") {
            break;
        } else if !tag.closing
            && (tag.name.eq_ignore_ascii_case("td") || tag.name.eq_ignore_ascii_case("th"))
        {
            let span = tag
                .attr("colspan")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(1);
            cols = cols.saturating_add(span);
        }
        i += tag.close + 1;
    }
    cols
}

/// Count columns from `<colgroup>` or `<thead>` inside a `<table>` body slice.
pub(crate) fn count_table_header_cols(table_inner: &str) -> u32 {
    let from_tr = count_first_tr_cells(table_inner);
    if from_tr > 0 {
        return from_tr;
    }
    let bytes = table_inner.as_bytes();
    let mut i = 0usize;
    let mut cols = 0u32;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(tag) = parse_tag(&table_inner[i..]) else {
            i += 1;
            continue;
        };
        if !tag.closing && tag.name.eq_ignore_ascii_case("col") {
            let span = tag
                .attr("span")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(1);
            cols = cols.saturating_add(span);
        }
        i += tag.close + 1;
    }
    cols
}

fn skip_trivia(input: &str, mut cursor: usize) -> usize {
    while cursor < input.len() {
        let rest = &input[cursor..];
        let trimmed = rest.trim_start();
        cursor += rest.len().saturating_sub(trimmed.len());
        let current = &input[cursor..];
        if current.starts_with("<!--") {
            let Some(end) = current.find("-->") else {
                return input.len();
            };
            cursor += end + 3;
        } else if current.starts_with("<!") {
            let Some(end) = find_tag_close(current) else {
                return input.len();
            };
            cursor += end + 1;
        } else {
            break;
        }
    }
    cursor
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
        overscan: attrs.overscan.unwrap_or(0),
        has_overscan: attrs.overscan.is_some(),
        sticky_condition: analysis.sticky_condition.clone(),
        pure_flat_row: analysis.pure_flat_row,
        needs_rail: attrs.is_sparse(),
        key_path: analysis.key_path.clone(),
        has_key: true,
        is_aria_grid,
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
        .code(codes::MISSING_VIRTUAL_SIZING)
        .component(owner)
        .element("for")
        .snippet(name)
        .help("supported attributes are virtual-row-size, virtual-estimate-size, virtual-scroll-root, virtual-anchor, virtual-count, virtual-start, @virtual-range, virtual-column-size, virtual-columns, and virtual-overscan")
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
            "provide a positive finite CSS pixel number, e.g. {attr}=\"48\""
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
            "add key=\"{{{{{item_var}.id}}}}\" to the first concrete element rendered inside <for>"
        ))
}

#[cold]
#[inline(never)]
fn mismatched_virtual_branch_key_error(owner: &str, item_var: &str) -> Diagnostic {
    Diagnostic::error("top-level <if> branches inside a virtualized <for> must use the same key expression")
        .code(codes::MISSING_VIRTUAL_KEY)
        .component(owner)
        .element("for")
        .help(format!("use the same key=\"{{{{{item_var}.id}}}}\" expression on every top-level branch inside <for>"))
}

#[cold]
#[inline(never)]
fn invalid_virtual_key_error(owner: &str, item_var: &str, raw: &str) -> Diagnostic {
    Diagnostic::error("invalid repeat key expression on virtualized <for>")
        .code(codes::INVALID_FOR_KEY)
        .component(owner)
        .snippet(raw)
        .help(format!("use key=\"{{{{{item_var}}}}}\" or key=\"{{{{{item_var}.id}}}}\" rooted at '{item_var}'"))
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
pub(crate) fn invalid_virtual_sticky_error(owner: &str) -> Diagnostic {
    Diagnostic::error("invalid virtual-sticky placement")
        .code(codes::INVALID_VIRTUAL_STICKY)
        .component(owner)
        .snippet("virtual-sticky")
        .help("place virtual-sticky only on a direct-child heading element inside a conditional <if> branch of a 1D block or list virtualized <for>")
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
        assert!(meta.contains(r#""r":[["items","item",0,[1,0],"id"]]"#));
    }

    #[test]
    fn compiles_fixed_1d_list_with_pure_flat_row_proof() {
        let html = r#"<div class="list"><for each="item in items" virtual-row-size="44"><div key="{{item.id}}" class="row">{{item.title}}</div></for></div>"#;
        let mut parser = HtmlParser::new();
        parser.parse("fixed-list", html).expect("server parse ok");
        assert!(parser.has_virtual_repeat());

        let meta = generate_compiled_template("fixed-list", html).expect("client ok");
        assert!(
            meta.contains(r#""r":[["items","item",0,[1,0],"id"]]"#),
            "{meta}"
        );
        assert!(
            meta.contains(r#""vp":[{"v":1,"r":0,"m":0,"rs":44,"sr":0,"an":0,"ck":0,"fl":1}]"#),
            "{meta}"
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
        assert!(
            sticky_meta.contains(r#""sk":[[0],["row.isHeader"]]"#),
            "{sticky_meta}"
        );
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
        // invalid-virtual-size
        expect_diag_code(
            r#"<div><for each="x in xs" virtual-row-size="0"><div key="{{x.id}}">{{x.v}}</div></for></div>"#,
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
        // invalid-virtual-nesting (nested <for> and recursive <for id="...">)
        expect_diag_code(
            r#"<div><for each="g in groups"><for each="x in g.xs" virtual-row-size="40"><div key="{{x.id}}">{{x.v}}</div></for></for></div>"#,
            codes::INVALID_VIRTUAL_NESTING,
        );
        expect_diag_code(
            r#"<ul role="tree"><for id="fav-node" each="node in roots" virtual-row-size="32"><li key="{{node.id}}" role="treeitem"><span>{{node.title}}</span><if condition="node.children"><ul role="group"><for id="fav-node" each="node in node.children" /></ul></if></li></for></ul>"#,
            codes::INVALID_VIRTUAL_NESTING,
        );
        // invalid-virtual-host-container
        expect_diag_code(
            r#"<select><for each="x in xs" virtual-row-size="30"><option key="{{x.id}}">{{x.v}}</option></for></select>"#,
            codes::INVALID_VIRTUAL_HOST_CONTAINER,
        );
        // invalid-virtual-sticky outside virtual <for>
        expect_diag_code(
            r#"<h2 virtual-sticky>Header</h2>"#,
            codes::INVALID_VIRTUAL_STICKY,
        );
    }

    #[test]
    fn rejects_virtual_range_in_scriptless_component() {
        let mut parser =
            HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "sparse-list",
                r#"<div><for each="x in xs" virtual-row-size="40" virtual-count="{{total}}" virtual-start="{{offset}}" @virtual-range="{onRange(e)}"><div key="{{x.id}}">{{x.name}}</div></for></div>"#,
                None,
                false,
            ))
            .expect("register ok");
        parser
            .parse("index.html", "<sparse-list></sparse-list>")
            .expect("entry parse ok");
        let err = parser
            .take_plugin_artifacts()
            .expect_err("scriptless @virtual-range should fail during template compilation");
        let ParserError::Template(diag) = err else {
            panic!("expected template diagnostic, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_VIRTUAL_SPARSE));
    }
}
