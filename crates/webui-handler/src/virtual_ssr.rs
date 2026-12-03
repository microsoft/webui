// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Windowed SSR rendering, host-valid inert spacers, nonce-scoped spacer CSS,
//! and `VirtualSeedV1` bootstrap payloads for virtualized `<for>` loops.

use std::fmt::Write as _;

use serde::Serialize;
use serde_json::Value;
use webui_protocol::{VirtualAnchor, VirtualContainerKind, VirtualMode, VirtualRepeatConfig};

use crate::{ResponseWriter, Result};

/// Default maximum rows emitted during resident 1D windowed SSR.
pub(crate) const DEFAULT_SSR_WINDOW_ROWS: usize = 40;

/// Default maximum rows/columns emitted during 2D uniform grid windowed SSR.
pub(crate) const DEFAULT_SSR_GRID_ROWS: usize = 12;
pub(crate) const DEFAULT_SSR_GRID_COLS: usize = 12;

/// Static virtualizer base rules emitted inside a ShadowRoot that renders a
/// virtualized `<for>` so inert spacers, sticky headings, fixed tables, and
/// `overflow-anchor: none` apply on first paint under strict CSP.
pub(crate) const SHADOW_VIRTUAL_BASE_CSS: &str = concat!(
    "[data-wv-spacer]{display:block;block-size:0;margin:0;padding:0;border:0;",
    "list-style:none;pointer-events:none;user-select:none;contain:strict}",
    "tr[data-wv-spacer]{display:table-row;contain:none}",
    "tr[data-wv-spacer]>td{padding:0;border:0;line-height:0}",
    "[data-wv-spacer^=\"grid-\"]{grid-column:1 / -1}",
    "[data-wv-sticky]{position:sticky;inset-block-start:0;z-index:1}",
    ":has(>[data-wv-spacer]){overflow-anchor:none}",
    "table:has(>tbody>tr[data-wv-spacer]){table-layout:fixed}",
);

/// Schema version matching `VirtualSeedV1` in `@microsoft/webui-framework`.
pub(crate) const VIRTUAL_SEED_VERSION: u8 = 1;

/// Additive SSR hydration seed emitted in `#webui-data` under `"virtualSeeds"`
/// only when a response actually renders at least one virtualized `<for>`.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct VirtualSeedV1 {
    pub(crate) v: u8,
    pub(crate) start: usize,
    pub(crate) count: usize,
    pub(crate) total: usize,
    #[serde(rename = "topPx")]
    pub(crate) top_px: f64,
    #[serde(rename = "bottomPx")]
    pub(crate) bottom_px: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) grid: Option<(usize, usize, usize, f64, f64)>,
    #[serde(rename = "stickyIndex", skip_serializing_if = "Option::is_none")]
    pub(crate) sticky_index: Option<usize>,
}

/// Request-local virtualization SSR state on [`crate::WebUIProcessContext`].
///
/// Allocates nothing for ordinary responses without virtualized `<for>` loops.
#[derive(Default)]
pub(crate) struct VirtualSsrState {
    pub(crate) seeds: Vec<VirtualSeedV1>,
    next_spacer_id: u32,
    light_style_rules: String,
    shadow_style_stack: Vec<String>,
}

impl VirtualSsrState {
    pub(crate) fn alloc_spacer_id(&mut self) -> u32 {
        let id = self.next_spacer_id;
        self.next_spacer_id = self.next_spacer_id.wrapping_add(1);
        id
    }

    pub(crate) fn push_shadow_root(&mut self) {
        self.shadow_style_stack.push(String::new());
    }

    pub(crate) fn pop_shadow_root_styles(&mut self) -> Option<String> {
        self.shadow_style_stack.pop()
    }

    pub(crate) fn trim_shadow_stack(&mut self, max_len: usize) {
        if self.shadow_style_stack.len() > max_len {
            self.shadow_style_stack.truncate(max_len);
        }
    }

    pub(crate) fn active_style_buffer(&mut self) -> &mut String {
        if let Some(shadow_buf) = self.shadow_style_stack.last_mut() {
            shadow_buf
        } else {
            &mut self.light_style_rules
        }
    }

    pub(crate) fn append_spacer_height_rule(
        &mut self,
        kind: VirtualContainerKind,
        spacer_id: u32,
        px: f64,
    ) {
        if px <= 0.0 {
            return;
        }
        let buf = self.active_style_buffer();
        if kind == VirtualContainerKind::VirtualContainerTableBody {
            let _ = write!(buf, "[data-wv-s=\"{spacer_id}\"]>td{{block-size:");
        } else {
            let _ = write!(buf, "[data-wv-s=\"{spacer_id}\"]{{block-size:");
        }
        write_css_px(buf, px);
        buf.push_str("px}");
    }

    pub(crate) fn take_light_style_rules(&mut self) -> String {
        std::mem::take(&mut self.light_style_rules)
    }

    pub(crate) fn take_seeds(&mut self) -> Vec<VirtualSeedV1> {
        std::mem::take(&mut self.seeds)
    }
}

/// Computed 1D or 2D SSR slice window.
pub(crate) struct ComputedVirtualWindow {
    /// Global 0-based start index of the rendered window.
    pub(crate) global_start: usize,
    /// Offset within the provided `items` slice corresponding to `global_start`.
    pub(crate) local_start: usize,
    /// Number of items rendered in the window (`K_ssr`).
    pub(crate) count: usize,
    /// Total logical item count (`N`).
    pub(crate) total: usize,
    pub(crate) top_px: f64,
    pub(crate) bottom_px: f64,
    /// `(col_start, col_count, total_cols, inline_start_px, inline_end_px)` for 2D grids.
    pub(crate) grid: Option<(usize, usize, usize, f64, f64)>,
}

/// Compute the bounded SSR window for resident 1D, sparse 1D, or 2D uniform grid modes.
pub(crate) fn compute_virtual_window(
    config: &VirtualRepeatConfig,
    items_len: usize,
    sparse_count: Option<usize>,
    sparse_start: Option<usize>,
    resolved_columns: Option<usize>,
) -> ComputedVirtualWindow {
    let is_sparse = !config.count_path.is_empty();
    let mode = VirtualMode::try_from(config.mode).unwrap_or(VirtualMode::Fixed);
    let anchor = VirtualAnchor::try_from(config.anchor).unwrap_or(VirtualAnchor::Start);
    let row_size = if config.row_size.is_finite() && config.row_size > 0.0 {
        config.row_size
    } else {
        1.0
    };

    if mode == VirtualMode::Grid {
        return compute_grid_window(
            config,
            items_len,
            (sparse_count, sparse_start, resolved_columns),
            row_size,
        );
    }

    if is_sparse {
        let total = sparse_count.unwrap_or(items_len);
        let global_start = sparse_start.unwrap_or(0).min(total);
        let remaining = total.saturating_sub(global_start);
        let count = items_len.min(remaining);
        let top_px = (global_start as f64) * row_size;
        let bottom_px = (total.saturating_sub(global_start + count) as f64) * row_size;
        return ComputedVirtualWindow {
            global_start,
            local_start: 0,
            count,
            total,
            top_px,
            bottom_px,
            grid: None,
        };
    }

    let total = items_len;
    let count = total.min(DEFAULT_SSR_WINDOW_ROWS);
    let global_start = if anchor == VirtualAnchor::End {
        total.saturating_sub(count)
    } else {
        0
    };
    let top_px = (global_start as f64) * row_size;
    let bottom_px = (total.saturating_sub(global_start + count) as f64) * row_size;
    ComputedVirtualWindow {
        global_start,
        local_start: global_start,
        count,
        total,
        top_px,
        bottom_px,
        grid: None,
    }
}

fn compute_grid_window(
    config: &VirtualRepeatConfig,
    items_len: usize,
    sparse_and_cols: (Option<usize>, Option<usize>, Option<usize>),
    row_size: f64,
) -> ComputedVirtualWindow {
    let (sparse_count, sparse_start, resolved_columns) = sparse_and_cols;
    let total_cols = resolved_columns
        .or_else(|| usize::try_from(config.columns_literal).ok())
        .filter(|&c| c > 0)
        .unwrap_or(1);
    let is_sparse = !config.count_path.is_empty();
    let total = if is_sparse {
        sparse_count.unwrap_or(items_len)
    } else {
        items_len
    };
    let total_rows = total.div_ceil(total_cols);
    let global_start = if is_sparse {
        sparse_start.unwrap_or(0).min(total)
    } else {
        0
    };
    let row_start = global_start / total_cols;
    let max_rows = total_rows
        .saturating_sub(row_start)
        .min(DEFAULT_SSR_GRID_ROWS);
    let col_count = total_cols.min(DEFAULT_SSR_GRID_COLS);
    let max_cells = max_rows.saturating_mul(total_cols);
    let available = if is_sparse {
        items_len.min(total.saturating_sub(global_start))
    } else {
        total.saturating_sub(global_start)
    };
    let rendered_rows = available.min(max_cells).div_ceil(total_cols).min(max_rows);
    let rendered_cells = if rendered_rows == 0 {
        0
    } else {
        // Count cells actually emitted across `[row_start..row_start+rendered_rows)` × `[0..col_count)`.
        let mut cells = 0usize;
        for r in 0..rendered_rows {
            let row_base = (row_start + r) * total_cols;
            let row_end = (row_base + col_count).min(global_start + available);
            if row_end > row_base {
                cells += row_end - row_base;
            }
        }
        cells
    };
    let top_px = (row_start as f64) * row_size;
    let bottom_rows = total_rows.saturating_sub(row_start + rendered_rows);
    let bottom_px = (bottom_rows as f64) * row_size;
    let col_size = if config.column_size.is_finite() && config.column_size > 0.0 {
        config.column_size
    } else {
        1.0
    };
    let inline_end_px = (total_cols.saturating_sub(col_count) as f64) * col_size;
    ComputedVirtualWindow {
        global_start,
        local_start: if is_sparse { 0 } else { global_start },
        count: rendered_cells,
        total,
        top_px,
        bottom_px,
        grid: Some((0, col_count, total_cols, 0.0, inline_end_px)),
    }
}

/// Write a single host-valid inert `aria-hidden` spacer element into `writer`.
pub(crate) fn write_virtual_spacer(
    writer: &mut dyn ResponseWriter,
    kind: VirtualContainerKind,
    role_token: &str,
    table_cols: u32,
    spacer_id: Option<u32>,
) -> Result<()> {
    let tag = match kind {
        VirtualContainerKind::VirtualContainerList => "li",
        VirtualContainerKind::VirtualContainerTableBody => "tr",
        VirtualContainerKind::VirtualContainerBlock
        | VirtualContainerKind::VirtualContainerGrid2d => "div",
    };
    writer.write("<")?;
    writer.write(tag)?;
    writer.write(" aria-hidden=\"true\" role=\"presentation\" data-wv-spacer=\"")?;
    writer.write(role_token)?;
    writer.write("\"")?;
    if let Some(id) = spacer_id {
        let mut id_buf = [0u8; 24];
        let id_str = format_u32(id, &mut id_buf);
        writer.write(" data-wv-s=\"")?;
        writer.write(id_str)?;
        writer.write("\"")?;
    }
    writer.write(">")?;
    if kind == VirtualContainerKind::VirtualContainerTableBody {
        writer.write("<td colspan=\"")?;
        let mut col_buf = [0u8; 24];
        let col_str = format_u32(table_cols.max(1), &mut col_buf);
        writer.write(col_str)?;
        writer.write("\"></td>")?;
    }
    writer.write("</")?;
    writer.write(tag)?;
    writer.write(">")
}

/// Emit a nonce-bearing `<style>` carrying SSR spacer heights (and optional
/// ShadowRoot base rules) skipped automatically by `buildSSRIndex`.
pub(crate) fn write_virtual_ssr_style_tag(
    writer: &mut dyn ResponseWriter,
    nonce: Option<&str>,
    include_shadow_base: bool,
    rules: &str,
) -> Result<()> {
    if !include_shadow_base && rules.is_empty() {
        return Ok(());
    }
    writer
        .write("<style data-webui-resource=\"webui-virtual-ssr\" data-webui-strategy=\"style\"")?;
    if let Some(nonce) = nonce {
        writer.write(" nonce=\"")?;
        writer.write(&crate::html_encode::encode_safe(nonce))?;
        writer.write("\"")?;
    }
    writer.write(">")?;
    if include_shadow_base {
        writer.write(SHADOW_VIRTUAL_BASE_CSS)?;
    }
    writer.write(rules)?;
    writer.write("</style>")
}

/// Extract a non-negative integer count/offset from a JSON value.
pub(crate) fn json_to_usize(value: Option<&Value>) -> Option<usize> {
    match value? {
        Value::Number(num) => num
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .or_else(|| {
                num.as_f64()
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .map(|f| {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        {
                            f.floor() as usize
                        }
                    })
            }),
        Value::String(s) => s.trim().parse::<usize>().ok(),
        _ => None,
    }
}

pub(crate) fn format_usize(mut value: usize, buf: &mut [u8; 24]) -> &str {
    if value == 0 {
        buf[0] = b'0';
        return std::str::from_utf8(&buf[..1]).unwrap_or("0");
    }
    let mut pos = buf.len();
    while value > 0 {
        pos -= 1;
        buf[pos] = b'0' + u8::try_from(value % 10).unwrap_or(0);
        value /= 10;
    }
    std::str::from_utf8(&buf[pos..]).unwrap_or("0")
}

fn format_u32(mut value: u32, buf: &mut [u8; 24]) -> &str {
    if value == 0 {
        buf[0] = b'0';
        return std::str::from_utf8(&buf[..1]).unwrap_or("0");
    }
    let mut pos = buf.len();
    while value > 0 {
        pos -= 1;
        buf[pos] = b'0' + u8::try_from(value % 10).unwrap_or(0);
        value /= 10;
    }
    std::str::from_utf8(&buf[pos..]).unwrap_or("0")
}

fn write_css_px(out: &mut String, value: f64) {
    if value.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&value) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let int_val = value as u64;
        let _ = write!(out, "{int_val}");
    } else {
        let _ = write!(out, "{value:.3}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RenderOptions, WebUIHandler};
    use std::collections::HashMap;
    use webui_protocol::{ConditionExpr, FragmentList, WebUIFragment, WebUIProtocol};

    fn make_entry_with_for(
        open_container: &str,
        close_container: &str,
        for_frag: WebUIFragment,
        row_fragments: Vec<WebUIFragment>,
    ) -> WebUIProtocol {
        let mut map = HashMap::new();
        map.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head>"),
                    WebUIFragment::signal("}}}webui:head_end", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::raw(open_container),
                    for_frag,
                    WebUIFragment::raw(close_container),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        map.insert(
            "for-0".to_string(),
            FragmentList {
                fragments: row_fragments,
                contains_boundary: false,
            },
        );
        WebUIProtocol::new(map)
    }

    struct StringSink(String);

    impl ResponseWriter for StringSink {
        fn write(&mut self, data: &str) -> Result<()> {
            self.0.push_str(data);
            Ok(())
        }
        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn render_html(protocol: &WebUIProtocol, state: &Value, opts: &RenderOptions<'_>) -> String {
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut out = StringSink(String::new());
        handler
            .handle(protocol, state, opts, &mut out)
            .expect("render ok");
        out.0
    }

    #[test]
    fn resident_start_windowed_ssr_limits_dom_and_emits_nonce_spacer_style_and_seed() {
        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 44.0,
            anchor: VirtualAnchor::Start as i32,
            container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
            key_path: "id".to_string(),
            has_key: true,
            ..Default::default()
        };
        let protocol = make_entry_with_for(
            "<div class=\"list\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(vcfg)),
            vec![
                WebUIFragment::raw("<div class=\"row\">"),
                WebUIFragment::signal("item.label", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let items: Vec<Value> = (0..500)
            .map(|i| serde_json::json!({ "id": i, "label": format!("Row {i}") }))
            .collect();
        let state = serde_json::json!({ "items": items });
        let nonce = {
            use std::collections::hash_map::RandomState;
            use std::hash::BuildHasher;
            format!("{:016x}", RandomState::new().hash_one(std::process::id()))
        };
        let opts = RenderOptions::new("index.html", "/").with_nonce(&nonce);
        let html = render_html(&protocol, &state, &opts);

        assert_eq!(
            html.matches("class=\"row\"").count(),
            DEFAULT_SSR_WINDOW_ROWS
        );
        assert!(html.contains("Row 0</div>"));
        assert!(html.contains("Row 39</div>"));
        assert!(!html.contains("Row 40</div>"));
        assert!(html.contains("data-wv-spacer=\"start\""));
        assert!(html.contains("data-wv-spacer=\"end\""));
        assert!(html.contains(&format!(
            "nonce=\"{nonce}\">[data-wv-s=\"0\"]{{block-size:20240px}}</style>"
        )));
        assert!(html.contains("\"virtualSeeds\":[{\"v\":1,\"start\":0,\"count\":40,\"total\":500,\"topPx\":0.0,\"bottomPx\":20240.0}]"));
    }

    #[test]
    fn resident_end_anchored_with_sticky_renders_tail_and_preceding_header() {
        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Measured as i32,
            row_size: 40.0,
            anchor: VirtualAnchor::End as i32,
            container_kind: VirtualContainerKind::VirtualContainerList as i32,
            sticky_condition: Some(ConditionExpr::identifier("item.isHeader")),
            key_path: "id".to_string(),
            has_key: true,
            ..Default::default()
        };
        let protocol = make_entry_with_for(
            "<ul>",
            "</ul>",
            WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(vcfg)),
            vec![
                WebUIFragment::raw("<li>"),
                WebUIFragment::signal("item.text", false),
                WebUIFragment::raw("</li>"),
            ],
        );
        let items: Vec<Value> = (0..100)
            .map(|i| {
                serde_json::json!({
                    "id": i,
                    "isHeader": i == 50,
                    "text": if i == 50 { "Section 50".to_string() } else { format!("Msg {i}") }
                })
            })
            .collect();
        let state = serde_json::json!({ "items": items });
        let html = render_html(&protocol, &state, &RenderOptions::new("index.html", "/"));

        assert!(html.contains("<!--wvs--><li>Section 50</li><!--/wvs-->"));
        assert!(html.contains("data-wv-spacer=\"gap\""));
        assert!(html.contains("<li>Msg 60</li>"));
        assert!(html.contains("<li>Msg 99</li>"));
        assert!(!html.contains("<li>Msg 59</li>"));
        assert!(html.contains("\"start\":60,\"count\":40,\"total\":100"));
        assert!(html.contains("\"stickyIndex\":50"));
    }

    #[test]
    fn sparse_10m_dataset_renders_only_supplied_slice() {
        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 32.0,
            anchor: VirtualAnchor::Start as i32,
            container_kind: VirtualContainerKind::VirtualContainerTableBody as i32,
            table_cols: 3,
            count_path: "totalRows".to_string(),
            start_path: "windowStart".to_string(),
            needs_rail: true,
            key_path: "id".to_string(),
            has_key: true,
            ..Default::default()
        };
        let protocol = make_entry_with_for(
            "<table><tbody>",
            "</tbody></table>",
            WebUIFragment::for_loop_with_virtual("row", "windowRows", "for-0", Some(vcfg)),
            vec![
                WebUIFragment::raw("<tr><td>"),
                WebUIFragment::signal("row.id", false),
                WebUIFragment::raw("</td><td>a</td><td>b</td></tr>"),
            ],
        );
        let slice: Vec<Value> = (500_000..500_020)
            .map(|i| serde_json::json!({ "id": i }))
            .collect();
        let state = serde_json::json!({
            "totalRows": 10_000_000,
            "windowStart": 500_000,
            "windowRows": slice,
        });
        let html = render_html(&protocol, &state, &RenderOptions::new("index.html", "/"));

        assert!(html.contains("<tr aria-hidden=\"true\" role=\"presentation\" data-wv-spacer=\"start\" data-wv-s=\"0\"><td colspan=\"3\"></td></tr>"));
        assert!(html.contains("<td>500000</td>"));
        assert!(html.contains("<td>500019</td>"));
        assert!(html.contains("\"start\":500000,\"count\":20,\"total\":10000000"));
    }

    #[test]
    fn grid_2d_aria_renders_bounded_rows_and_grid_seed() {
        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Grid as i32,
            row_size: 80.0,
            column_size: 100.0,
            columns_literal: 20,
            container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
            is_aria_grid: true,
            key_path: "id".to_string(),
            has_key: true,
            ..Default::default()
        };
        let protocol = make_entry_with_for(
            "<div role=\"grid\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("cell", "cells", "for-0", Some(vcfg)),
            vec![
                WebUIFragment::raw("<div role=\"gridcell\">"),
                WebUIFragment::signal("cell.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let cells: Vec<Value> = (0..1000).map(|i| serde_json::json!({ "id": i })).collect();
        let state = serde_json::json!({ "cells": cells });
        let html = render_html(&protocol, &state, &RenderOptions::new("index.html", "/"));

        assert_eq!(html.matches("role=\"row\"").count(), DEFAULT_SSR_GRID_ROWS);
        assert_eq!(
            html.matches("role=\"gridcell\"").count(),
            DEFAULT_SSR_GRID_ROWS * DEFAULT_SSR_GRID_COLS
        );
        assert!(html.contains("\"grid\":[0,12,20,0.0,800.0]"));
    }

    #[test]
    fn ordinary_for_emits_no_virtual_seeds_or_spacers() {
        let protocol = make_entry_with_for(
            "<ul>",
            "</ul>",
            WebUIFragment::for_loop("item", "items", "for-0"),
            vec![
                WebUIFragment::raw("<li>"),
                WebUIFragment::signal("item", false),
                WebUIFragment::raw("</li>"),
            ],
        );
        let state = serde_json::json!({ "items": ["a", "b"] });
        let html = render_html(&protocol, &state, &RenderOptions::new("index.html", "/"));

        assert!(!html.contains("virtualSeeds"));
        assert!(!html.contains("data-wv-spacer"));
        assert!(!html.contains("webui-virtual-ssr"));
    }
}
