// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Windowed SSR rendering, host-valid inert spacers, nonce-scoped spacer CSS,
//! and `VirtualSeedV1` bootstrap payloads for virtualized `<for>` loops.

use std::fmt::Write as _;

use webui_protocol::compact::{CompactForLoop, CompactVirtualConfig};
use webui_protocol::{CondId, VirtualAnchor, VirtualContainerKind, VirtualMode, VIRTUAL_BASE_CSS};

use crate::{
    resolve_borrowed_collection, resolve_value_from_sources, HandlerError, LocalValueSources,
    LoopBinding, ResponseWriter, Result, ScopeEntry, WebUIHandler, WebUIProcessContext,
};
use webui_state::{write_json_f64, write_json_u64, OwnedValue, StateArrayRef, StateKind, StateRef};

/// Default maximum rows emitted during resident 1D windowed SSR.
pub(crate) const DEFAULT_SSR_WINDOW_ROWS: usize = 40;

/// Default maximum rows/columns emitted during 2D uniform grid windowed SSR.
pub(crate) const DEFAULT_SSR_GRID_ROWS: usize = 12;
pub(crate) const DEFAULT_SSR_GRID_COLS: usize = 12;

/// Schema version matching `VirtualSeedV1` in `@microsoft/webui-framework`.
pub(crate) const VIRTUAL_SEED_VERSION: u8 = 1;

/// Named request specification for rendering a virtualized `<for>` loop.
pub(crate) struct VirtualForSpec<'protocol> {
    pub(crate) for_loop: CompactForLoop,
    pub(crate) config: &'protocol CompactVirtualConfig,
}

struct VirtualSpacerSpec<'a> {
    kind: VirtualContainerKind,
    role_token: &'a str,
    table_cols: u32,
    seed_id: Option<u32>,
    forced_spacer_id: Option<u32>,
}

struct GridSsrStyleIds {
    start_spacer_id: u32,
    end_spacer_id: Option<u32>,
    seed_id: u32,
}

struct VirtualRenderPlan<'a> {
    window: &'a ComputedVirtualWindow,
    container_kind: VirtualContainerKind,
    seed_id: u32,
    sticky_index: Option<usize>,
}

struct StickySearchSpec<'a> {
    item_name: &'a str,
    condition: CondId,
    before_index: usize,
}

enum VirtualItemSource<'state> {
    Borrowed(StateArrayRef<'state>),
    Owned(Vec<OwnedValue>),
}

impl VirtualItemSource<'_> {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Borrowed(slice) => slice.len(),
            Self::Owned(vec) => vec.len(),
        }
    }
}

/// Additive SSR hydration seed emitted in `#webui-data` under `"virtualSeeds"`
/// only when a response actually renders at least one virtualized `<for>`.
#[derive(Clone, Debug)]
pub(crate) struct VirtualSeedV1 {
    pub(crate) v: u8,
    pub(crate) id: u32,
    pub(crate) start: usize,
    pub(crate) count: usize,
    pub(crate) total: usize,
    pub(crate) top_px: f64,
    pub(crate) bottom_px: f64,
    pub(crate) grid: Option<(usize, usize, usize, f64, f64)>,
    pub(crate) sticky_index: Option<usize>,
}

impl VirtualSeedV1 {
    pub(crate) fn write_json(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(br#"{"v":"#);
        write_json_u64(out, u64::from(self.v));
        out.extend_from_slice(br#","id":"#);
        write_json_u64(out, u64::from(self.id));
        out.extend_from_slice(br#","start":"#);
        write_json_u64(out, self.start as u64);
        out.extend_from_slice(br#","count":"#);
        write_json_u64(out, self.count as u64);
        out.extend_from_slice(br#","total":"#);
        write_json_u64(out, self.total as u64);
        out.extend_from_slice(br#","topPx":"#);
        write_json_f64(out, self.top_px);
        out.extend_from_slice(br#","bottomPx":"#);
        write_json_f64(out, self.bottom_px);
        if let Some((a, b, c, d, e)) = self.grid {
            out.extend_from_slice(br#","grid":["#);
            write_json_u64(out, a as u64);
            out.push(b',');
            write_json_u64(out, b as u64);
            out.push(b',');
            write_json_u64(out, c as u64);
            out.push(b',');
            write_json_f64(out, d);
            out.push(b',');
            write_json_f64(out, e);
            out.push(b']');
        }
        if let Some(sticky_index) = self.sticky_index {
            out.extend_from_slice(br#","stickyIndex":"#);
            write_json_u64(out, sticky_index as u64);
        }
        out.push(b'}');
    }
}

/// Request-local virtualization SSR state on [`crate::WebUIProcessContext`].
///
/// Allocates nothing for ordinary responses without virtualized `<for>` loops.
#[derive(Default)]
pub(crate) struct VirtualSsrState {
    pub(crate) seeds: Vec<VirtualSeedV1>,
    next_spacer_id: u32,
    next_seed_id: u32,
    light_style_rules: String,
    shadow_style_stack: Vec<(bool, String)>,
}

impl VirtualSsrState {
    pub(crate) fn alloc_spacer_id(&mut self) -> u32 {
        let id = self.next_spacer_id;
        self.next_spacer_id = self.next_spacer_id.wrapping_add(1);
        id
    }

    pub(crate) fn alloc_seed_id(&mut self) -> u32 {
        let id = self.next_seed_id;
        self.next_seed_id = self.next_seed_id.wrapping_add(1);
        id
    }

    pub(crate) fn push_shadow_root(&mut self) {
        self.shadow_style_stack.push((false, String::new()));
    }

    pub(crate) fn mark_active_shadow_virtual(&mut self) {
        if let Some((has_virtual, _)) = self.shadow_style_stack.last_mut() {
            *has_virtual = true;
        }
    }

    pub(crate) fn pop_shadow_root_styles(&mut self) -> Option<(bool, String)> {
        self.shadow_style_stack.pop()
    }

    pub(crate) fn trim_shadow_stack(&mut self, max_len: usize) {
        if self.shadow_style_stack.len() > max_len {
            self.shadow_style_stack.truncate(max_len);
        }
    }

    pub(crate) fn active_style_buffer(&mut self) -> &mut String {
        if let Some((has_virtual, shadow_buf)) = self.shadow_style_stack.last_mut() {
            *has_virtual = true;
            shadow_buf
        } else {
            &mut self.light_style_rules
        }
    }

    pub(crate) fn append_spacer_height_rule(
        &mut self,
        kind: VirtualContainerKind,
        spacer_id: u32,
        amount: f64,
        unit: &str,
    ) {
        if amount <= 0.0 {
            return;
        }
        let css_unit = css_length_unit(unit);
        let buf = self.active_style_buffer();
        if kind == VirtualContainerKind::VirtualContainerTableBody {
            let _ = write!(buf, "[data-wv-s=\"{spacer_id}\"]>td{{block-size:");
        } else {
            let _ = write!(buf, "[data-wv-s=\"{spacer_id}\"]{{block-size:");
        }
        write_css_num(buf, amount);
        buf.push_str(css_unit);
        buf.push('}');
    }

    fn append_grid_ssr_styles(
        &mut self,
        ids: GridSsrStyleIds,
        body: &webui_protocol::CompactBodyBlock,
        config: &CompactVirtualConfig,
        window: &ComputedVirtualWindow,
    ) {
        let Some((col_start, col_count, total_cols, inline_start, inline_end)) = window.grid else {
            return;
        };
        let row_size = positive_px(config.row_size);
        let col_size = positive_px(config.column_size);
        let row_unit = css_length_unit(body.str(config.row_unit));
        let col_unit = css_length_unit(body.str(config.column_unit));
        let full_inline = (total_cols as f64) * col_size;

        let buf = self.active_style_buffer();
        let _ = write!(buf, "[data-wv-s=\"{}\"]{{inline-size:", ids.start_spacer_id);
        write_css_num(buf, full_inline);
        buf.push_str(col_unit);
        if !config.is_aria_grid {
            buf.push_str(";grid-row-start:1");
        }
        if window.top_px > 0.0 {
            buf.push_str(";block-size:");
            write_css_num(buf, window.top_px);
            buf.push_str(row_unit);
        }
        buf.push('}');

        if config.is_aria_grid {
            append_aria_grid_ssr_styles(
                buf,
                ids.seed_id,
                (col_count, row_size, col_size, inline_start),
                (row_unit, col_unit),
            );
        } else {
            append_flat_grid_ssr_styles(
                buf,
                ids,
                window,
                (col_start, col_count, total_cols, inline_start, inline_end),
                (row_size, col_size, row_unit, col_unit),
            );
        }
    }

    fn append_aria_grid_partial_row_rule(
        &mut self,
        seed_id: u32,
        row_idx: usize,
        lead_cols: usize,
    ) {
        if lead_cols == 0 {
            return;
        }
        let track = lead_cols + 1;
        let buf = self.active_style_buffer();
        let _ = write!(
            buf,
            "[data-wv-gr=\"{seed_id}\"][data-wv-row=\"{row_idx}\"]>:first-child{{grid-column-start:{track}}}"
        );
    }

    pub(crate) fn take_light_style_rules(&mut self) -> String {
        std::mem::take(&mut self.light_style_rules)
    }

    pub(crate) fn take_seeds(&mut self) -> Vec<VirtualSeedV1> {
        std::mem::take(&mut self.seeds)
    }

    #[inline]
    pub(crate) fn has_seeds(&self) -> bool {
        !self.seeds.is_empty()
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
    /// Clamped available slice count from `global_start` (`<= total - global_start`).
    pub(crate) available: usize,
    pub(crate) top_px: f64,
    pub(crate) bottom_px: f64,
    /// Number of rendered grid row tracks (`0` for 1D lists or empty grids).
    pub(crate) rendered_rows: usize,
    /// `(col_start, col_count, total_cols, inline_start_px, inline_end_px)` for 2D grids.
    pub(crate) grid: Option<(usize, usize, usize, f64, f64)>,
}

fn append_aria_grid_ssr_styles(
    buf: &mut String,
    seed_id: u32,
    dims: (usize, f64, f64, f64),
    units: (&str, &str),
) {
    let (col_count, row_size, col_size, inline_start) = dims;
    let (row_unit, col_unit) = units;
    let cols = col_count.max(1);
    let visible_inline = (cols as f64) * col_size;
    let _ = write!(
        buf,
        "[data-wv-gr=\"{seed_id}\"]{{display:grid;grid-template-columns:repeat({cols},"
    );
    write_css_num(buf, col_size);
    buf.push_str(col_unit);
    buf.push_str(");inline-size:");
    write_css_num(buf, visible_inline);
    buf.push_str(col_unit);
    buf.push_str(";block-size:");
    write_css_num(buf, row_size);
    buf.push_str(row_unit);
    if inline_start > 0.0 {
        buf.push_str(";margin-inline-start:");
        write_css_num(buf, inline_start);
        buf.push_str(col_unit);
    }
    buf.push('}');
}

fn append_flat_grid_ssr_styles(
    buf: &mut String,
    ids: GridSsrStyleIds,
    window: &ComputedVirtualWindow,
    cols_meta: (usize, usize, usize, f64, f64),
    sizes: (f64, f64, &str, &str),
) {
    let (col_start, col_count, total_cols, inline_start, inline_end) = cols_meta;
    let (row_size, col_size, row_unit, col_unit) = sizes;
    let cols = col_count.max(1);
    let rendered_rows = window.rendered_rows;
    let start_id = ids.start_spacer_id;

    let _ = write!(
        buf,
        "[data-wv-list]:has(>[data-wv-s=\"{start_id}\"]){{display:grid;grid-template-columns:"
    );
    if inline_start > 0.0 {
        write_css_num(buf, inline_start);
        buf.push_str(col_unit);
        buf.push(' ');
    }
    let _ = write!(buf, "repeat({cols},");
    write_css_num(buf, col_size);
    buf.push_str(col_unit);
    buf.push(')');
    if inline_end > 0.0 {
        buf.push(' ');
        write_css_num(buf, inline_end);
        buf.push_str(col_unit);
    }
    buf.push_str(";grid-template-rows:auto ");
    if rendered_rows > 0 {
        let _ = write!(buf, "repeat({rendered_rows},");
        write_css_num(buf, row_size);
        buf.push_str(row_unit);
        buf.push_str(") ");
    }
    buf.push_str("auto}");

    if let Some(end_id) = ids.end_spacer_id {
        let end_track = rendered_rows + 2;
        let _ = write!(buf, "[data-wv-s=\"{end_id}\"]{{grid-row-start:{end_track}");
        if window.bottom_px > 0.0 {
            buf.push_str(";block-size:");
            write_css_num(buf, window.bottom_px);
            buf.push_str(row_unit);
        }
        buf.push('}');
    }

    if window.count == 0 {
        return;
    }
    let first_row_col = window.global_start % total_cols.max(1);
    let lead_cols = first_row_col.saturating_sub(col_start);
    let base_track = if inline_start > 0.0 { 2 } else { 1 };
    if lead_cols > 0 || base_track > 1 {
        let start_track = base_track + lead_cols;
        let _ = write!(
            buf,
            "[data-wv-s=\"{start_id}\"]+*{{grid-row-start:2;grid-column-start:{start_track}}}"
        );
    }
    if rendered_rows > 1 && (inline_start > 0.0 || inline_end > 0.0) {
        if let Some(end_id) = ids.end_spacer_id {
            let next_row_start = if lead_cols == 0 {
                1
            } else {
                cols.saturating_sub(lead_cols) + 1
            };
            let _ = write!(
                buf,
                ":nth-child({cols}n+{next_row_start} of [data-wv-s=\"{start_id}\"]~:not([data-wv-spacer])):has(~[data-wv-s=\"{end_id}\"]){{grid-column-start:{base_track}}}"
            );
        }
    }
}

#[inline]
fn positive_px(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

#[inline]
fn resolved_ssr_window_rows(config: &CompactVirtualConfig) -> Option<usize> {
    config
        .ssr_window_rows
        .map(|rows| usize::try_from(rows).unwrap_or(usize::MAX))
}

/// Compute the bounded SSR window for resident 1D, sparse 1D, or 2D uniform grid modes.
pub(crate) fn compute_virtual_window(
    config: &CompactVirtualConfig,
    items_len: usize,
    sparse_count: Option<usize>,
    sparse_start: Option<usize>,
    resolved_columns: Option<usize>,
) -> ComputedVirtualWindow {
    let is_sparse = !config.count_path.is_empty();
    let mode = config.mode;
    let anchor = config.anchor;
    let row_size = positive_px(config.row_size);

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
        let mut count = items_len.min(remaining);
        if let Some(cap) = resolved_ssr_window_rows(config) {
            count = count.min(cap);
        }
        let top_px = (global_start as f64) * row_size;
        let bottom_px = (total.saturating_sub(global_start + count) as f64) * row_size;
        return ComputedVirtualWindow {
            global_start,
            local_start: 0,
            count,
            total,
            available: count,
            top_px,
            bottom_px,
            rendered_rows: 0,
            grid: None,
        };
    }

    let window_cap = resolved_ssr_window_rows(config).unwrap_or(DEFAULT_SSR_WINDOW_ROWS);
    let total = items_len;
    let count = total.min(window_cap);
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
        available: total.saturating_sub(global_start),
        top_px,
        bottom_px,
        rendered_rows: 0,
        grid: None,
    }
}

fn compute_grid_window(
    config: &CompactVirtualConfig,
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
    let remaining_logical = total.saturating_sub(global_start);
    let available = if is_sparse {
        items_len.min(remaining_logical)
    } else {
        remaining_logical
    };
    let col_count = total_cols.min(DEFAULT_SSR_GRID_COLS);
    let col_start = if is_sparse && available > 0 {
        let first_col = global_start % total_cols;
        if first_col < col_count {
            0
        } else {
            first_col.min(total_cols.saturating_sub(col_count))
        }
    } else {
        0
    };
    let col_end = col_start + col_count;
    let row_start = global_start / total_cols;
    let slice_end = global_start.saturating_add(available);
    let max_grid_rows = resolved_ssr_window_rows(config).unwrap_or(DEFAULT_SSR_GRID_ROWS);
    let row_end = if available == 0 || max_grid_rows == 0 {
        row_start
    } else {
        slice_end
            .div_ceil(total_cols)
            .min(row_start.saturating_add(max_grid_rows))
            .min(total_rows)
    };
    let mut rendered_cells = 0usize;
    for row_idx in row_start..row_end {
        let (cell_start, cell_end) = grid_row_intersection(
            row_idx,
            (col_start, col_end, total_cols),
            (global_start, slice_end),
        );
        rendered_cells += cell_end.saturating_sub(cell_start);
    }

    let top_px = (row_start as f64) * row_size;
    let bottom_px = (total_rows.saturating_sub(row_end) as f64) * row_size;
    let col_size = positive_px(config.column_size);
    let inline_start_px = (col_start as f64) * col_size;
    let inline_end_px = (total_cols.saturating_sub(col_end) as f64) * col_size;

    ComputedVirtualWindow {
        global_start,
        local_start: if is_sparse { 0 } else { global_start },
        count: rendered_cells,
        total,
        available,
        top_px,
        bottom_px,
        rendered_rows: row_end.saturating_sub(row_start),
        grid: Some((
            col_start,
            col_count,
            total_cols,
            inline_start_px,
            inline_end_px,
        )),
    }
}

/// Global item-index range `[start, end)` rendered for `row_idx` inside the
/// visible columns `[col_start, col_end)` intersected with `[slice_start, slice_end)`.
#[inline]
fn grid_row_intersection(
    row_idx: usize,
    cols: (usize, usize, usize),
    slice_bounds: (usize, usize),
) -> (usize, usize) {
    let (col_start, col_end, total_cols) = cols;
    let (slice_start, slice_end) = slice_bounds;
    let row_base = row_idx.saturating_mul(total_cols);
    let start = row_base.saturating_add(col_start).max(slice_start);
    let end = row_base.saturating_add(col_end).min(slice_end);
    (start, end)
}

impl WebUIHandler {
    pub(crate) fn process_virtual_for_loop<'protocol, 'state>(
        &self,
        spec: VirtualForSpec<'protocol>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        let collection = context.body.str(spec.for_loop.collection);
        let source = if let Some(items) = resolve_borrowed_collection(
            collection,
            &context.loop_vars,
            context.visible_loop_scope,
            LocalValueSources {
                owned: &context.local_vars,
                borrowed: &context.local_borrowed_vars,
            },
            context.state,
        ) {
            VirtualItemSource::Borrowed(items)
        } else {
            let items = match self.resolve_value_owned(collection, context) {
                Some(OwnedValue::Array(arr)) => arr,
                Some(_) => {
                    return Err(HandlerError::TypeError(format!(
                        "Collection '{collection}' is not an array"
                    )));
                }
                None => Vec::new(),
            };
            VirtualItemSource::Owned(items)
        };
        self.render_virtual_items(spec, source, context)
    }

    fn resolve_virtual_usize(
        &self,
        path: &str,
        context: &WebUIProcessContext<'_, '_, '_>,
    ) -> Option<usize> {
        if path.is_empty() {
            return None;
        }
        let resolved = resolve_value_from_sources(
            path,
            &context.loop_vars,
            context.visible_loop_scope,
            LocalValueSources {
                owned: &context.local_vars,
                borrowed: &context.local_borrowed_vars,
            },
            context.state,
        );
        state_ref_to_usize(resolved)
    }

    fn render_virtual_items<'protocol, 'state>(
        &self,
        spec: VirtualForSpec<'protocol>,
        mut source: VirtualItemSource<'state>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        context.virtual_ssr.mark_active_shadow_virtual();
        let vcfg = spec.config;
        let body = context.body;
        let sparse_count = self.resolve_virtual_usize(body.str(vcfg.count_path), context);
        let sparse_start = self.resolve_virtual_usize(body.str(vcfg.start_path), context);
        let resolved_columns = self.resolve_virtual_usize(body.str(vcfg.columns_path), context);
        let window = compute_virtual_window(
            vcfg,
            source.len(),
            sparse_count,
            sparse_start,
            resolved_columns,
        );
        let container_kind = vcfg.container_kind;
        let is_grid = container_kind == VirtualContainerKind::VirtualContainerGrid2d;
        let seed_id = context.virtual_ssr.alloc_seed_id();
        let item_name = body.str(spec.for_loop.item);

        let saved_value = context.local_vars.remove(item_name);
        let saved_borrowed = context.local_borrowed_vars.remove(item_name);
        let saved_scope = context.visible_loop_scope;
        let installed_owned_slot =
            matches!(source, VirtualItemSource::Owned(_)) && source.len() > 0;
        if installed_owned_slot {
            context
                .local_vars
                .insert(item_name.to_string(), ScopeEntry::Present(OwnedValue::Null));
        }

        let sticky_result = if vcfg.count_path.is_empty()
            && !is_grid
            && window.global_start > 0
            && window.count > 0
        {
            self.find_preceding_sticky_index(
                StickySearchSpec {
                    item_name,
                    condition: vcfg.sticky_condition,
                    before_index: window.global_start,
                },
                &mut source,
                context,
            )
        } else {
            Ok(None)
        };

        let render_result = match sticky_result {
            Ok(sticky_index) => self
                .render_virtual_body(
                    &spec,
                    &mut source,
                    &VirtualRenderPlan {
                        window: &window,
                        container_kind,
                        seed_id,
                        sticky_index,
                    },
                    context,
                )
                .map(|()| sticky_index),
            Err(err) => Err(err),
        };

        if installed_owned_slot {
            context.local_vars.remove(item_name);
        }
        if let Some(val) = saved_value {
            context.local_vars.insert(item_name.to_string(), val);
        }
        if let Some(val) = saved_borrowed {
            context.local_borrowed_vars.insert(item_name, val);
        }
        context.visible_loop_scope = saved_scope;

        let sticky_index = render_result?;
        context.virtual_ssr.seeds.push(VirtualSeedV1 {
            v: VIRTUAL_SEED_VERSION,
            id: seed_id,
            start: window.global_start,
            count: window.count,
            total: window.total,
            top_px: window.top_px,
            bottom_px: window.bottom_px,
            grid: window.grid,
            sticky_index,
        });
        Ok(())
    }

    fn render_virtual_body<'protocol, 'state>(
        &self,
        spec: &VirtualForSpec<'protocol>,
        source: &mut VirtualItemSource<'state>,
        plan: &VirtualRenderPlan<'_>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        let window = plan.window;
        let container_kind = plan.container_kind;
        let seed_id = plan.seed_id;
        let sticky_index = plan.sticky_index;
        let is_grid = container_kind == VirtualContainerKind::VirtualContainerGrid2d;
        let start_token = if is_grid { "grid-start" } else { "start" };
        let end_token = if is_grid { "grid-end" } else { "end" };

        let mut id_buf = [0u8; 16];
        let for_name = if context.plugin.is_some() {
            crate::plugin_fragment_id(
                context.protocol,
                #[cfg(feature = "shards")]
                context.resident_shards,
                spec.for_loop.target,
                &mut id_buf,
            )
        } else {
            ""
        };
        let row_unit = context.body.str(spec.config.row_unit);

        if let Some(plugin) = &mut context.plugin {
            plugin.on_for_start(for_name, context.writer)?;
        }

        let mut flat_grid_end_id = None;
        if let Some(s_idx) = sticky_index {
            let before_amt = (s_idx as f64) * spec.config.row_size;
            let gap_amt =
                (window.global_start.saturating_sub(s_idx + 1) as f64) * spec.config.row_size;
            self.emit_virtual_spacer(
                VirtualSpacerSpec {
                    kind: container_kind,
                    role_token: start_token,
                    table_cols: spec.config.table_cols,
                    seed_id: Some(seed_id),
                    forced_spacer_id: None,
                },
                (before_amt, row_unit),
                context,
            )?;
            context.writer.write("<!--wvs-->")?;
            self.render_virtual_item_at(spec, source, s_idx, context)?;
            context.writer.write("<!--/wvs-->")?;
            self.emit_virtual_spacer(
                VirtualSpacerSpec {
                    kind: container_kind,
                    role_token: "gap",
                    table_cols: spec.config.table_cols,
                    seed_id: None,
                    forced_spacer_id: None,
                },
                (gap_amt, row_unit),
                context,
            )?;
        } else if is_grid {
            let start_id = context.virtual_ssr.alloc_spacer_id();
            if !spec.config.is_aria_grid {
                flat_grid_end_id = Some(context.virtual_ssr.alloc_spacer_id());
            }
            context.virtual_ssr.append_grid_ssr_styles(
                GridSsrStyleIds {
                    start_spacer_id: start_id,
                    end_spacer_id: flat_grid_end_id,
                    seed_id,
                },
                context.body,
                spec.config,
                window,
            );
            write_virtual_spacer(
                context.writer,
                VirtualSpacerSpec {
                    kind: container_kind,
                    role_token: start_token,
                    table_cols: spec.config.table_cols,
                    seed_id: Some(seed_id),
                    forced_spacer_id: Some(start_id),
                },
            )?;
        } else {
            self.emit_virtual_spacer(
                VirtualSpacerSpec {
                    kind: container_kind,
                    role_token: start_token,
                    table_cols: spec.config.table_cols,
                    seed_id: Some(seed_id),
                    forced_spacer_id: None,
                },
                (window.top_px, row_unit),
                context,
            )?;
        }

        if window.grid.is_some() {
            self.render_virtual_grid_items(spec, source, plan, context)?;
        } else {
            for j in 0..window.count {
                if let Some(plugin) = &mut context.plugin {
                    plugin.on_repeat_item_start(j, context.writer)?;
                    plugin.push_scope();
                }
                let res =
                    self.render_virtual_item_at(spec, source, window.local_start + j, context);
                if let Some(plugin) = &mut context.plugin {
                    plugin.pop_scope();
                    plugin.on_repeat_item_end(j, context.writer)?;
                }
                res?;
            }
        }

        if let Some(end_id) = flat_grid_end_id {
            write_virtual_spacer(
                context.writer,
                VirtualSpacerSpec {
                    kind: container_kind,
                    role_token: end_token,
                    table_cols: spec.config.table_cols,
                    seed_id: None,
                    forced_spacer_id: Some(end_id),
                },
            )?;
        } else {
            self.emit_virtual_spacer(
                VirtualSpacerSpec {
                    kind: container_kind,
                    role_token: end_token,
                    table_cols: spec.config.table_cols,
                    seed_id: None,
                    forced_spacer_id: None,
                },
                (window.bottom_px, row_unit),
                context,
            )?;
        }

        if let Some(plugin) = &mut context.plugin {
            plugin.on_for_end(for_name, context.writer)?;
        }
        Ok(())
    }

    fn render_virtual_grid_items<'protocol, 'state>(
        &self,
        spec: &VirtualForSpec<'protocol>,
        source: &mut VirtualItemSource<'state>,
        plan: &VirtualRenderPlan<'_>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        let window = plan.window;
        let seed_id = plan.seed_id;
        let Some((col_start, col_count, total_cols, _, _)) = window.grid else {
            return Ok(());
        };
        if window.available == 0 {
            return Ok(());
        }
        let col_end = col_start + col_count;
        let row_start = window.global_start / total_cols;
        let slice_end = window.global_start.saturating_add(window.available);
        let row_end = row_start.saturating_add(window.rendered_rows);
        let mut emitted = 0usize;

        for row_idx in row_start..row_end {
            let (cell_start, cell_end) = grid_row_intersection(
                row_idx,
                (col_start, col_end, total_cols),
                (window.global_start, slice_end),
            );
            if spec.config.is_aria_grid {
                let lead_cols = cell_start.saturating_sub(row_idx * total_cols + col_start);
                if cell_end > cell_start && lead_cols > 0 {
                    context
                        .virtual_ssr
                        .append_aria_grid_partial_row_rule(seed_id, row_idx, lead_cols);
                }
                write_aria_row_open(context.writer, row_idx, seed_id)?;
            }
            for global_idx in cell_start..cell_end {
                let local_idx = window.local_start + (global_idx - window.global_start);
                if local_idx >= source.len() {
                    break;
                }
                if let Some(plugin) = &mut context.plugin {
                    plugin.on_repeat_item_start(emitted, context.writer)?;
                    plugin.push_scope();
                }
                let res = self.render_virtual_item_at(spec, source, local_idx, context);
                if let Some(plugin) = &mut context.plugin {
                    plugin.pop_scope();
                    plugin.on_repeat_item_end(emitted, context.writer)?;
                }
                res?;
                emitted += 1;
            }
            if spec.config.is_aria_grid {
                context.writer.write("</div>")?;
            }
        }
        Ok(())
    }

    fn render_virtual_item_at<'protocol, 'state>(
        &self,
        spec: &VirtualForSpec<'protocol>,
        source: &mut VirtualItemSource<'state>,
        index: usize,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        let item_name = context.body.str(spec.for_loop.item);
        match source {
            VirtualItemSource::Borrowed(items) => {
                let Some(item) = items.get(index) else {
                    return Ok(());
                };
                let saved_scope = context.visible_loop_scope;
                context.loop_vars.push(LoopBinding {
                    name: item_name,
                    value: item,
                });
                context.visible_loop_scope.end = context.loop_vars.len();
                let res = self.process_fragment_slot(spec.for_loop.target, context);
                context.loop_vars.pop();
                context.visible_loop_scope = saved_scope;
                res
            }
            VirtualItemSource::Owned(items) => {
                if let Some(slot) = context.local_vars.get_mut(item_name) {
                    *slot = ScopeEntry::Present(std::mem::take(&mut items[index]));
                }
                self.process_fragment_slot(spec.for_loop.target, context)
            }
        }
    }

    fn find_preceding_sticky_index<'protocol, 'state>(
        &self,
        search: StickySearchSpec<'protocol>,
        source: &mut VirtualItemSource<'state>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<Option<usize>> {
        if search.condition.is_none() {
            return Ok(None);
        }
        let cond = search.condition;
        let item_name = search.item_name;
        let limit = search.before_index.min(source.len());
        match source {
            VirtualItemSource::Borrowed(items) => {
                let saved_scope = context.visible_loop_scope;
                for idx in (0..limit).rev() {
                    let Some(item) = items.get(idx) else {
                        continue;
                    };
                    context.loop_vars.push(LoopBinding {
                        name: item_name,
                        value: item,
                    });
                    context.visible_loop_scope.end = context.loop_vars.len();
                    let matched = self.evaluate_condition(cond, context);
                    context.loop_vars.pop();
                    context.visible_loop_scope = saved_scope;
                    if matched? {
                        return Ok(Some(idx));
                    }
                }
                Ok(None)
            }
            VirtualItemSource::Owned(items) => {
                for idx in (0..limit).rev() {
                    if let Some(slot) = context.local_vars.get_mut(item_name) {
                        *slot = ScopeEntry::Present(std::mem::take(&mut items[idx]));
                    }
                    let matched = self.evaluate_condition(cond, context);
                    if let Some(ScopeEntry::Present(value)) = context.local_vars.get_mut(item_name)
                    {
                        items[idx] = std::mem::take(value);
                    }
                    if matched? {
                        return Ok(Some(idx));
                    }
                }
                Ok(None)
            }
        }
    }

    fn emit_virtual_spacer(
        &self,
        mut spec: VirtualSpacerSpec<'_>,
        extent: (f64, &str),
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let (amount, unit) = extent;
        if spec.forced_spacer_id.is_none() && amount > 0.0 {
            let id = context.virtual_ssr.alloc_spacer_id();
            context
                .virtual_ssr
                .append_spacer_height_rule(spec.kind, id, amount, unit);
            spec.forced_spacer_id = Some(id);
        }
        write_virtual_spacer(context.writer, spec)
    }
}

fn write_aria_row_open(
    writer: &mut dyn ResponseWriter,
    row_idx: usize,
    seed_id: u32,
) -> Result<()> {
    let mut num_buf = [0u8; 24];
    writer.write("<div role=\"row\" aria-rowindex=\"")?;
    writer.write(format_usize(row_idx + 1, &mut num_buf))?;
    writer.write("\" data-wv-row=\"")?;
    writer.write(format_usize(row_idx, &mut num_buf))?;
    writer.write("\" data-wv-gr=\"")?;
    writer.write(format_u32(seed_id, &mut num_buf))?;
    writer.write("\">")
}

/// Write a single host-valid inert `aria-hidden` spacer element into `writer`.
fn write_virtual_spacer(
    writer: &mut dyn ResponseWriter,
    spec: VirtualSpacerSpec<'_>,
) -> Result<()> {
    let tag = match spec.kind {
        VirtualContainerKind::VirtualContainerList => "li",
        VirtualContainerKind::VirtualContainerTableBody => "tr",
        VirtualContainerKind::VirtualContainerBlock
        | VirtualContainerKind::VirtualContainerGrid2d => "div",
    };
    writer.write("<")?;
    writer.write(tag)?;
    writer.write(" aria-hidden=\"true\" role=\"presentation\" data-wv-spacer=\"")?;
    writer.write(spec.role_token)?;
    writer.write("\"")?;
    let mut id_buf = [0u8; 24];
    if let Some(seed_id) = spec.seed_id {
        writer.write(" data-wv-seed=\"")?;
        writer.write(format_u32(seed_id, &mut id_buf))?;
        writer.write("\"")?;
    }
    if let Some(id) = spec.forced_spacer_id {
        writer.write(" data-wv-s=\"")?;
        writer.write(format_u32(id, &mut id_buf))?;
        writer.write("\"")?;
    }
    writer.write(">")?;
    if spec.kind == VirtualContainerKind::VirtualContainerTableBody {
        writer.write("<td colspan=\"")?;
        let col_str = format_u32(spec.table_cols.max(1), &mut id_buf);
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
        writer.write(VIRTUAL_BASE_CSS)?;
    }
    writer.write(rules)?;
    writer.write("</style>")
}

/// Extract a non-negative integer count/offset from a [`StateRef`].
pub(crate) fn state_ref_to_usize(value: Option<StateRef<'_>>) -> Option<usize> {
    match value?.kind() {
        StateKind::Uint(v) => usize::try_from(v).ok(),
        StateKind::Int(v) => usize::try_from(v).ok(),
        StateKind::Float(f) if f.is_finite() && f >= 0.0 => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                Some(f.floor() as usize)
            }
        }
        StateKind::Str(s) => s.trim_ascii().parse::<usize>().ok(),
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

#[inline]
fn css_length_unit(unit: &str) -> &str {
    if unit.is_empty() {
        "px"
    } else {
        unit
    }
}

fn write_css_num(out: &mut String, value: f64) {
    let mut num_buf = [0u8; 20];
    if value.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&value) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let int_val = value as u64;
        let bytes = webui_state::format_u64_bytes(int_val, &mut num_buf);
        out.push_str(std::str::from_utf8(bytes).unwrap_or("0"));
        return;
    }
    if value.is_finite() && (-9_007_199_254_740.0..=9_007_199_254_740.0).contains(&value) {
        let neg = value < 0.0;
        let scaled = (value.abs() * 1000.0).round();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let millis = scaled as u64;
        if neg && millis > 0 {
            out.push('-');
        }
        let whole = millis / 1000;
        let frac = millis % 1000;
        let bytes = webui_state::format_u64_bytes(whole, &mut num_buf);
        out.push_str(std::str::from_utf8(bytes).unwrap_or("0"));
        if frac != 0 {
            out.push('.');
            let d1 = b'0' + (frac / 100) as u8;
            let d2 = b'0' + ((frac / 10) % 10) as u8;
            let d3 = b'0' + (frac % 10) as u8;
            out.push(char::from(d1));
            if d2 != b'0' || d3 != b'0' {
                out.push(char::from(d2));
                if d3 != b'0' {
                    out.push(char::from(d3));
                }
            }
        }
        return;
    }
    let mut scalar = [0u8; 48];
    if let Some(text) = StateRef::float(value).format_plain_scalar(&mut scalar) {
        out.push_str(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn write_css_num_formats_integers_and_trimmed_decimals() {
        let fmt = |v: f64| {
            let mut s = String::new();
            write_css_num(&mut s, v);
            s
        };
        assert_eq!(fmt(0.0), "0");
        assert_eq!(fmt(42.0), "42");
        assert_eq!(fmt(2.75), "2.75");
        assert_eq!(fmt(2.5), "2.5");
        assert_eq!(fmt(1.125), "1.125");
        assert_eq!(fmt(1.9999), "2");
        assert_eq!(fmt(0.0001), "0");
        assert_eq!(fmt(-0.0001), "0");
        assert_eq!(fmt(-3.25), "-3.25");
    }
    use crate::{RenderOptions, WebUIHandler};
    use std::collections::HashMap;
    use webui_protocol::{
        ConditionExpr, FragmentList, VirtualRepeatConfig, WebUIFragment, WebUIProtocol,
    };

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

    fn render_html(
        protocol: &WebUIProtocol,
        state: &serde_json::Value,
        opts: &RenderOptions<'_>,
    ) -> String {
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
        assert!(html.contains("data-wv-spacer=\"start\" data-wv-seed=\"0\""));
        assert!(html.contains("data-wv-spacer=\"end\""));
        assert!(html.contains(&format!(
            "nonce=\"{nonce}\">[data-wv-s=\"0\"]{{block-size:20240px}}</style>"
        )));
        assert!(html.contains("\"virtualSeeds\":[{\"v\":1,\"id\":0,\"start\":0,\"count\":40,\"total\":500,\"topPx\":0.0,\"bottomPx\":20240.0}]"));
    }

    #[test]
    fn plain_ssr_without_hydration_plugin_still_emits_spacer_css() {
        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 40.0,
            anchor: VirtualAnchor::Start as i32,
            container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
            ..Default::default()
        };
        let protocol = make_entry_with_for(
            "<div class=\"list\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(vcfg)),
            vec![
                WebUIFragment::raw("<div class=\"row\">"),
                WebUIFragment::signal("item.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let items: Vec<Value> = (0..100).map(|i| serde_json::json!({ "id": i })).collect();
        let state = serde_json::json!({ "items": items });
        let handler = WebUIHandler::new();
        let mut out = StringSink(String::new());
        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut out,
            )
            .expect("plain SSR ok");
        assert!(
            out.0
                .contains("[data-wv-s=\"0\"]{block-size:2400px}</style>"),
            "plain SSR without plugin must emit spacer CSS: {}",
            out.0
        );
    }

    #[test]
    fn resident_end_anchored_with_sticky_renders_tail_and_preceding_header() {
        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Measured as i32,
            row_size: 40.0,
            anchor: VirtualAnchor::End as i32,
            container_kind: VirtualContainerKind::VirtualContainerList as i32,
            sticky_condition: Some(ConditionExpr::identifier("item.isHeader")),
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
        assert!(html.contains("\"id\":0,\"start\":60,\"count\":40,\"total\":100"));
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

        assert!(html.contains("<tr aria-hidden=\"true\" role=\"presentation\" data-wv-spacer=\"start\" data-wv-seed=\"0\" data-wv-s=\"0\"><td colspan=\"3\"></td></tr>"));
        assert!(html.contains("<td>500000</td>"));
        assert!(html.contains("<td>500019</td>"));
        assert!(html.contains("\"id\":0,\"start\":500000,\"count\":20,\"total\":10000000"));
    }

    #[test]
    fn grid_2d_aria_renders_bounded_rows_grid_layout_css_and_clamps_sparse_total() {
        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Grid as i32,
            row_size: 80.0,
            column_size: 100.0,
            columns_literal: 20,
            container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
            is_aria_grid: true,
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
        assert!(
            html.contains("[data-wv-gr=\"0\"]{display:grid;grid-template-columns:repeat(12,100px);inline-size:1200px;block-size:80px}"),
            "{html}"
        );
        assert!(
            html.contains("[data-wv-s=\"0\"]{inline-size:2000px}"),
            "{html}"
        );

        // Sparse grid declaring total=3 with 100 supplied cells must emit ONLY 3 cells.
        let clamped_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Grid as i32,
            row_size: 80.0,
            column_size: 100.0,
            columns_literal: 20,
            count_path: "total".to_string(),
            start_path: "offset".to_string(),
            container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
            is_aria_grid: true,
            ..Default::default()
        };
        let clamped_proto = make_entry_with_for(
            "<div role=\"grid\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("cell", "cells", "for-0", Some(clamped_cfg)),
            vec![
                WebUIFragment::raw("<div role=\"gridcell\">"),
                WebUIFragment::signal("cell.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let hundred: Vec<Value> = (0..100).map(|i| serde_json::json!({ "id": i })).collect();
        let clamped_html = render_html(
            &clamped_proto,
            &serde_json::json!({ "total": 3, "offset": 0, "cells": hundred }),
            &RenderOptions::new("index.html", "/"),
        );
        assert_eq!(clamped_html.matches("role=\"gridcell\"").count(), 3);
        assert!(clamped_html.contains("\"count\":3,\"total\":3"));

        // Sparse grid starting mid-row (totalCols=20, virtual-start=25 -> row 1, col 5).
        let mid_slice: Vec<Value> = (25..65).map(|i| serde_json::json!({ "id": i })).collect();
        let mid_html = render_html(
            &clamped_proto,
            &serde_json::json!({ "total": 200, "offset": 25, "cells": mid_slice }),
            &RenderOptions::new("index.html", "/"),
        );
        assert!(mid_html.contains("data-wv-row=\"1\""));
        assert!(
            mid_html.contains(
                "[data-wv-gr=\"0\"][data-wv-row=\"1\"]>:first-child{grid-column-start:6}"
            ),
            "{mid_html}"
        );
        assert!(mid_html.contains("<div role=\"gridcell\">25</div>"));
        assert!(mid_html.contains("<div role=\"gridcell\">31</div>"));
        assert!(!mid_html.contains("<div role=\"gridcell\">32</div>"));
        assert!(mid_html.contains("<div role=\"gridcell\">40</div>"));
    }

    #[test]
    fn streaming_checkpoint_flushes_light_spacer_css_before_end_marker() {
        use crate::{FlushWriter, Protocol};
        use webui_protocol::WebUiFragmentBoundary;

        struct FlushSink(String);
        impl ResponseWriter for FlushSink {
            fn write(&mut self, data: &str) -> Result<()> {
                self.0.push_str(data);
                Ok(())
            }
            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }
        impl FlushWriter for FlushSink {
            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let vcfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 40.0,
            anchor: VirtualAnchor::Start as i32,
            container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
            ..Default::default()
        };
        let mut map = HashMap::new();
        map.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head>"),
                    WebUIFragment::signal("}}}webui:head_start", true),
                    WebUIFragment::signal("}}}webui:head_end", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::signal("}}}webui:body_start", true),
                    WebUIFragment {
                        fragment: Some(webui_protocol::web_ui_fragment::Fragment::Boundary(
                            Box::new(WebUiFragmentBoundary {
                                declaration_id: 0,
                                owner_fragment_id: "index.html".to_string(),
                                name: "feed".to_string(),
                                key: None,
                                may_repeat: false,
                                fallback_fragment_id: String::new(),
                                deferrable: true,
                            }),
                        )),
                    },
                    WebUIFragment::raw("<div class=\"list\">"),
                    WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(vcfg)),
                    WebUIFragment::raw("</div>"),
                    WebUIFragment::boundary_end(0),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: true,
            },
        );
        map.insert(
            "for-0".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div class=\"row\">"),
                    WebUIFragment::signal("item.id", false),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        let prepared = Protocol::new(WebUIProtocol::new(map));
        let items: Vec<Value> = (0..100).map(|i| serde_json::json!({ "id": i })).collect();
        let state = serde_json::json!({ "items": items });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut sink = FlushSink(String::new());
        let opts = RenderOptions::new("index.html", "/");
        handler
            .render_streaming(&prepared, &state, &opts, &mut sink)
            .expect("streaming ok");
        let style_pos = sink
            .0
            .find("[data-wv-s=\"0\"]{block-size:2400px}</style>")
            .expect("streamed boundary must emit spacer CSS");
        let end_marker_pos = sink
            .0
            .find("<!--/wb:0--><script")
            .expect("boundary end marker must stay immediately adjacent to checkpoint script");
        assert!(
            style_pos < end_marker_pos,
            "spacer CSS must be flushed inside the boundary before <!--/wb:0-->: {}",
            sink.0
        );
    }

    #[test]
    fn non_pixel_css_units_emit_native_unit_spacer_and_grid_ssr_css() {
        let rem_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 2.75,
            row_unit: "rem".to_string(),
            anchor: VirtualAnchor::Start as i32,
            container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
            ..Default::default()
        };
        let protocol = make_entry_with_for(
            "<div class=\"list\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(rem_cfg)),
            vec![
                WebUIFragment::raw("<div class=\"row\">"),
                WebUIFragment::signal("item.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let items: Vec<Value> = (0..500).map(|i| serde_json::json!({ "id": i })).collect();
        let html = render_html(
            &protocol,
            &serde_json::json!({ "items": items }),
            &RenderOptions::new("index.html", "/"),
        );
        // 460 remaining rows * 2.75rem = 1265rem
        assert!(
            html.contains("[data-wv-s=\"0\"]{block-size:1265rem}"),
            "expected native rem spacer rule: {html}"
        );

        let grid_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Grid as i32,
            row_size: 2.5,
            row_unit: "em".to_string(),
            column_size: 8.5,
            column_unit: "rem".to_string(),
            columns_literal: 20,
            container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
            is_aria_grid: true,
            ..Default::default()
        };
        let grid_proto = make_entry_with_for(
            "<div role=\"grid\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("cell", "cells", "for-0", Some(grid_cfg)),
            vec![
                WebUIFragment::raw("<div role=\"gridcell\">"),
                WebUIFragment::signal("cell.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let grid_html = render_html(
            &grid_proto,
            &serde_json::json!({ "items": [], "cells": items }),
            &RenderOptions::new("index.html", "/"),
        );
        assert!(
            grid_html.contains("[data-wv-s=\"0\"]{inline-size:170rem}"),
            "expected rem inline-size on grid start spacer: {grid_html}"
        );
        assert!(
            grid_html.contains(
                "grid-template-columns:repeat(12,8.5rem);inline-size:102rem;block-size:2.5em"
            ),
            "expected rem/em tracks on ARIA grid rows: {grid_html}"
        );
    }

    #[test]
    fn non_aria_grid_ssr_uses_auto_spacer_tracks_and_explicit_row_starts() {
        // 1. Resident non-ARIA 2D grid at global_start = 0 (20 cols, 1000 cells -> 50 rows).
        let flat_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Grid as i32,
            row_size: 80.0,
            column_size: 100.0,
            columns_literal: 20,
            container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
            is_aria_grid: false,
            ..Default::default()
        };
        let protocol = make_entry_with_for(
            "<div class=\"flat-grid\" data-wv-list>",
            "</div>",
            WebUIFragment::for_loop_with_virtual("cell", "cells", "for-0", Some(flat_cfg)),
            vec![
                WebUIFragment::raw("<div class=\"cell\">"),
                WebUIFragment::signal("cell.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let cells: Vec<Value> = (0..1000).map(|i| serde_json::json!({ "id": i })).collect();
        let html = render_html(
            &protocol,
            &serde_json::json!({ "cells": cells }),
            &RenderOptions::new("index.html", "/"),
        );
        assert!(
            !html.contains("grid-auto-rows"),
            "must not lock spacer track with grid-auto-rows: {html}"
        );
        assert!(
            html.contains("[data-wv-s=\"0\"]{inline-size:2000px;grid-row-start:1}"),
            "{html}"
        );
        assert!(
            html.contains(
                "[data-wv-list]:has(>[data-wv-s=\"0\"]){display:grid;grid-template-columns:repeat(12,100px) 800px;grid-template-rows:auto repeat(12,80px) auto}"
            ),
            "{html}"
        );
        // 50 total rows - 12 rendered rows = 38 remaining * 80px = 3040px on row track 14.
        assert!(
            html.contains("[data-wv-s=\"1\"]{grid-row-start:14;block-size:3040px}"),
            "{html}"
        );
        assert!(
            html.contains(
                ":nth-child(12n+1 of [data-wv-s=\"0\"]~:not([data-wv-spacer])):has(~[data-wv-s=\"1\"]){grid-column-start:1}"
            ),
            "{html}"
        );
        assert!(
            html.contains("data-wv-spacer=\"grid-end\" data-wv-s=\"1\""),
            "{html}"
        );

        // 2. Sparse non-ARIA 2D grid at nonzero window (totalCols=20, global_start=200 -> row 10, top_px=800px).
        let sparse_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Grid as i32,
            row_size: 80.0,
            column_size: 100.0,
            columns_literal: 20,
            count_path: "total".to_string(),
            start_path: "offset".to_string(),
            container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
            is_aria_grid: false,
            ..Default::default()
        };
        let sparse_proto = make_entry_with_for(
            "<div class=\"flat-grid\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("cell", "cells", "for-0", Some(sparse_cfg)),
            vec![
                WebUIFragment::raw("<div class=\"cell\">"),
                WebUIFragment::signal("cell.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let slice: Vec<Value> = (200..260).map(|i| serde_json::json!({ "id": i })).collect();
        let sparse_html = render_html(
            &sparse_proto,
            &serde_json::json!({ "total": 1000, "offset": 200, "cells": slice }),
            &RenderOptions::new("index.html", "/"),
        );
        // 3 rendered rows (200..260), row_start = 10 -> top_px = 800px, bottom = (50-13)*80 = 2960px.
        assert!(
            sparse_html.contains(
                "[data-wv-s=\"0\"]{inline-size:2000px;grid-row-start:1;block-size:800px}"
            ),
            "{sparse_html}"
        );
        assert!(
            sparse_html.contains(
                "grid-template-columns:repeat(12,100px) 800px;grid-template-rows:auto repeat(3,80px) auto"
            ),
            "{sparse_html}"
        );
        assert!(
            sparse_html.contains("[data-wv-s=\"1\"]{grid-row-start:5;block-size:2960px}"),
            "{sparse_html}"
        );

        // 3. Sparse non-ARIA 2D grid starting mid-row with inline_start > 0 (offset=215 -> row 10, col 15; col_start=8).
        let mid_slice: Vec<Value> = (215..260).map(|i| serde_json::json!({ "id": i })).collect();
        let mid_html = render_html(
            &sparse_proto,
            &serde_json::json!({ "total": 1000, "offset": 215, "cells": mid_slice }),
            &RenderOptions::new("index.html", "/"),
        );
        assert!(
            mid_html.contains(
                "grid-template-columns:800px repeat(12,100px);grid-template-rows:auto repeat(3,80px) auto"
            ),
            "{mid_html}"
        );
        assert!(
            mid_html.contains("[data-wv-s=\"0\"]+*{grid-row-start:2;grid-column-start:9}"),
            "{mid_html}"
        );
        assert!(
            mid_html.contains(
                ":nth-child(12n+6 of [data-wv-s=\"0\"]~:not([data-wv-spacer])):has(~[data-wv-s=\"1\"]){grid-column-start:2}"
            ),
            "{mid_html}"
        );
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

    #[test]
    fn route_mounted_light_host_direct_virtual_component_emits_data_wv_list() {
        let mut map = HashMap::new();
        map.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head>"),
                    WebUIFragment::signal("}}}webui:head_end", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::route("/grid", "light-grid"),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        let grid_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Grid as i32,
            row_size: 40.0,
            column_size: 100.0,
            columns_literal: 10,
            container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
            is_aria_grid: false,
            ..Default::default()
        };
        map.insert(
            "light-grid".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop_with_virtual(
                    "cell",
                    "cells",
                    "for-0",
                    Some(grid_cfg),
                )],
                contains_boundary: false,
            },
        );
        map.insert(
            "for-0".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div class=\"cell\">"),
                    WebUIFragment::signal("cell.id", false),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(map);
        let cells: Vec<Value> = (0..20).map(|i| serde_json::json!({ "id": i })).collect();
        let html = render_html(
            &protocol,
            &serde_json::json!({ "cells": cells }),
            &RenderOptions::new("index.html", "/grid"),
        );
        assert!(
            html.contains("<light-grid data-wv-list>"),
            "route-synthesized host-direct Light DOM virtual component must emit data-wv-list: {html}"
        );
        assert!(
            html.contains("[data-wv-list]:has(>[data-wv-s=\"0\"])"),
            "flat 2D grid SSR rule must target [data-wv-list]: {html}"
        );

        // A routed Light DOM component whose virtual <for> lives inside a wrapper with
        // dynamic attributes (`raw("<ul") + Attribute + raw(">")`) must NOT put
        // `data-wv-list` on the route host itself.
        let mut wrapped_map = HashMap::new();
        wrapped_map.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head>"),
                    WebUIFragment::signal("}}}webui:head_end", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::route("/wrapped", "wrapped-list"),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        let list_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 40.0,
            container_kind: VirtualContainerKind::VirtualContainerList as i32,
            ..Default::default()
        };
        wrapped_map.insert(
            "wrapped-list".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<ul"),
                    WebUIFragment::attribute("class", "listClass"),
                    WebUIFragment::raw(" data-id=\""),
                    WebUIFragment::signal("listId", false),
                    WebUIFragment::raw("\" data-wv-list>"),
                    WebUIFragment::for_loop_with_virtual("cell", "cells", "for-0", Some(list_cfg)),
                    WebUIFragment::raw("</ul>"),
                ],
                contains_boundary: false,
            },
        );
        wrapped_map.insert(
            "for-0".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<li>"),
                    WebUIFragment::signal("cell.id", false),
                    WebUIFragment::raw("</li>"),
                ],
                contains_boundary: false,
            },
        );
        let wrapped_proto = WebUIProtocol::new(wrapped_map);
        let wrapped_html = render_html(
            &wrapped_proto,
            &serde_json::json!({ "listClass": "items", "listId": "main", "cells": cells }),
            &RenderOptions::new("index.html", "/wrapped"),
        );
        assert!(
            wrapped_html.contains("<wrapped-list><ul class=\"items\" data-id=\"main\" data-wv-list>"),
            "dynamic-attr wrapper inside routed Light DOM component must not mark route host: {wrapped_html}"
        );
        assert!(
            !wrapped_html.contains("<wrapped-list data-wv-list>"),
            "route host must not receive data-wv-list when virtual <for> is wrapped: {wrapped_html}"
        );
    }

    #[test]
    fn ssr_window_rows_caps_resident_1d_and_folds_remainder_into_bottom_px() {
        let make_proto = |ssr_window_rows: Option<u32>| {
            let vcfg = VirtualRepeatConfig {
                mode: VirtualMode::Fixed as i32,
                row_size: 44.0,
                anchor: VirtualAnchor::Start as i32,
                container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
                ssr_window_rows,
                ..Default::default()
            };
            make_entry_with_for(
                "<div class=\"list\">",
                "</div>",
                WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(vcfg)),
                vec![
                    WebUIFragment::raw("<div class=\"row\">"),
                    WebUIFragment::signal("item.label", false),
                    WebUIFragment::raw("</div>"),
                ],
            )
        };

        let items: Vec<Value> = (0..500)
            .map(|i| serde_json::json!({ "id": i, "label": format!("Item {i}") }))
            .collect();
        let state = serde_json::json!({ "items": items });
        let opts = RenderOptions::new("index.html", "/");

        let default_html = render_html(&make_proto(None), &state, &opts);
        let capped_html = render_html(&make_proto(Some(16)), &state, &opts);
        let zero_html = render_html(&make_proto(Some(0)), &state, &opts);

        assert_eq!(default_html.matches("class=\"row\"").count(), 40);
        assert_eq!(capped_html.matches("class=\"row\"").count(), 16);
        assert_eq!(zero_html.matches("class=\"row\"").count(), 0);
        assert!(
            capped_html.len() < default_html.len(),
            "capped SSR HTML must be smaller than default 40-row SSR"
        );

        // 16 rendered rows + 484 trailing rows * 44px = 21296px bottom spacer (total = 22000px).
        assert!(
            capped_html.contains("block-size:21296px"),
            "capped bottom spacer must preserve full 22000px scroll extent: {capped_html}"
        );
        assert!(
            capped_html
                .contains(r#""start":0,"count":16,"total":500,"topPx":0.0,"bottomPx":21296.0"#),
            "capped VirtualSeedV1 mismatch: {capped_html}"
        );
        assert!(capped_html.contains("Item 15"));
        assert!(!capped_html.contains("Item 16</div>"));

        // 0 rendered rows -> full 500 * 44px = 22000px folded into bottom spacer, spacers + seed kept intact.
        assert!(zero_html.contains("data-wv-spacer=\"start\""));
        assert!(zero_html.contains("data-wv-spacer=\"end\""));
        assert!(zero_html.contains("data-wv-seed=\"0\""));
        assert!(
            zero_html.contains("block-size:22000px"),
            "zero-row SSR must preserve full 22000px scroll extent: {zero_html}"
        );
        assert!(
            zero_html.contains(r#""start":0,"count":0,"total":500,"topPx":0.0,"bottomPx":22000.0"#),
            "zero-row VirtualSeedV1 mismatch: {zero_html}"
        );

        // Cap larger than collection length renders all items with 0 bottomPx.
        let small_state = serde_json::json!({
            "items": (0..12).map(|i| serde_json::json!({ "id": i, "label": format!("Small {i}") })).collect::<Vec<_>>()
        });
        let small_html = render_html(&make_proto(Some(100)), &small_state, &opts);
        assert_eq!(small_html.matches("class=\"row\"").count(), 12);
        assert!(
            small_html.contains(r#""start":0,"count":12,"total":12,"topPx":0.0,"bottomPx":0.0"#),
            "small list VirtualSeedV1 mismatch: {small_html}"
        );
    }

    #[test]
    fn ssr_window_rows_caps_end_anchored_sparse_and_2d_grid_with_exact_scroll_extent() {
        // 1. End-anchored resident list with sticky headers: Some(10) renders tail 10 + sticky;
        //    Some(0) renders 0 rows and 0 sticky headers with full topPx = 100 * 50 = 5000px.
        let make_end_proto = |ssr_window_rows: Option<u32>| {
            let vcfg = VirtualRepeatConfig {
                mode: VirtualMode::Fixed as i32,
                row_size: 50.0,
                anchor: VirtualAnchor::End as i32,
                container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
                sticky_condition: Some(ConditionExpr::identifier("item.isHeader")),
                ssr_window_rows,
                ..Default::default()
            };
            make_entry_with_for(
                "<div class=\"chat\">",
                "</div>",
                WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(vcfg)),
                vec![
                    WebUIFragment::raw("<div class=\"msg\">"),
                    WebUIFragment::signal("item.label", false),
                    WebUIFragment::raw("</div>"),
                ],
            )
        };
        let end_items: Vec<Value> = (0..100)
            .map(|i| {
                serde_json::json!({
                    "id": i,
                    "isHeader": i % 25 == 0,
                    "label": format!("Msg {i}")
                })
            })
            .collect();
        let end_state = serde_json::json!({ "items": end_items });
        let opts = RenderOptions::new("index.html", "/");

        let end_capped = render_html(&make_end_proto(Some(10)), &end_state, &opts);
        // 10 window rows + 1 preceding sticky header (index 75) = 11 .msg nodes.
        assert_eq!(end_capped.matches("class=\"msg\"").count(), 11);
        assert!(end_capped.contains("<!--wvs--><div class=\"msg\">Msg 75</div><!--/wvs-->"));
        assert!(
            end_capped.contains(
                r#""start":90,"count":10,"total":100,"topPx":4500.0,"bottomPx":0.0,"stickyIndex":75"#
            ),
            "end-anchored capped seed mismatch: {end_capped}"
        );

        let end_zero = render_html(&make_end_proto(Some(0)), &end_state, &opts);
        assert_eq!(end_zero.matches("class=\"msg\"").count(), 0);
        assert!(!end_zero.contains("<!--wvs-->"));
        assert!(end_zero.contains("block-size:5000px"));
        assert!(
            end_zero.contains(r#""start":100,"count":0,"total":100,"topPx":5000.0,"bottomPx":0.0"#),
            "end-anchored zero seed mismatch: {end_zero}"
        );

        // 2. Sparse 1D mode with explicit cap shrinks emitted rows and folds excess into bottomPx.
        let sparse_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 30.0,
            anchor: VirtualAnchor::Start as i32,
            container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
            count_path: "totalRows".to_string(),
            start_path: "windowStart".to_string(),
            ssr_window_rows: Some(8),
            ..Default::default()
        };
        let sparse_proto = make_entry_with_for(
            "<div class=\"sparse\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("row", "rows", "for-0", Some(sparse_cfg)),
            vec![
                WebUIFragment::raw("<div class=\"srow\">"),
                WebUIFragment::signal("row.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let sparse_rows: Vec<Value> = (100..150).map(|i| serde_json::json!({ "id": i })).collect();
        let sparse_html = render_html(
            &sparse_proto,
            &serde_json::json!({ "totalRows": 1000, "windowStart": 100, "rows": sparse_rows }),
            &opts,
        );
        assert_eq!(sparse_html.matches("class=\"srow\"").count(), 8);
        // topPx = 100 * 30 = 3000; bottomPx = (1000 - 108) * 30 = 26760.
        assert!(
            sparse_html.contains(
                r#""start":100,"count":8,"total":1000,"topPx":3000.0,"bottomPx":26760.0"#
            ),
            "sparse capped seed mismatch: {sparse_html}"
        );

        // 3. 2D uniform grid (both ARIA and flat) respects ssr_window_rows as row-track cap.
        for is_aria in [true, false] {
            let make_grid = |cap: u32| {
                let grid_cfg = VirtualRepeatConfig {
                    mode: VirtualMode::Grid as i32,
                    row_size: 50.0,
                    column_size: 80.0,
                    columns_literal: 10,
                    container_kind: VirtualContainerKind::VirtualContainerGrid2d as i32,
                    is_aria_grid: is_aria,
                    ssr_window_rows: Some(cap),
                    ..Default::default()
                };
                make_entry_with_for(
                    "<div class=\"grid\" data-wv-list>",
                    "</div>",
                    WebUIFragment::for_loop_with_virtual("cell", "cells", "for-0", Some(grid_cfg)),
                    vec![
                        WebUIFragment::raw("<div class=\"gcell\">"),
                        WebUIFragment::signal("cell.id", false),
                        WebUIFragment::raw("</div>"),
                    ],
                )
            };
            let cells: Vec<Value> = (0..200).map(|i| serde_json::json!({ "id": i })).collect();
            let grid_state = serde_json::json!({ "cells": cells });

            let grid3 = render_html(&make_grid(3), &grid_state, &opts);
            // 3 rows * 10 cols = 30 cells; 17 remaining rows * 50px = 850px bottom spacer.
            assert_eq!(grid3.matches("class=\"gcell\"").count(), 30);
            assert!(
                grid3.contains(r#""start":0,"count":30,"total":200,"topPx":0.0,"bottomPx":850.0"#),
                "grid cap=3 seed mismatch (is_aria={is_aria}): {grid3}"
            );
            assert!(grid3.contains("block-size:850px"));

            let grid0 = render_html(&make_grid(0), &grid_state, &opts);
            // 0 rows -> 0 cells; 20 total rows * 50px = 1000px bottom spacer.
            assert_eq!(grid0.matches("class=\"gcell\"").count(), 0);
            assert!(
                grid0.contains(r#""start":0,"count":0,"total":200,"topPx":0.0,"bottomPx":1000.0"#),
                "grid cap=0 seed mismatch (is_aria={is_aria}): {grid0}"
            );
            assert!(grid0.contains("block-size:1000px"));
        }

        // 4. Non-pixel CSS length units (`rem`) preserve exact unit spacer height when capped.
        let rem_cfg = VirtualRepeatConfig {
            mode: VirtualMode::Fixed as i32,
            row_size: 2.5,
            row_unit: "rem".to_string(),
            container_kind: VirtualContainerKind::VirtualContainerBlock as i32,
            ssr_window_rows: Some(10),
            ..Default::default()
        };
        let rem_proto = make_entry_with_for(
            "<div class=\"rem\">",
            "</div>",
            WebUIFragment::for_loop_with_virtual("item", "items", "for-0", Some(rem_cfg)),
            vec![
                WebUIFragment::raw("<div class=\"rrow\">"),
                WebUIFragment::signal("item.id", false),
                WebUIFragment::raw("</div>"),
            ],
        );
        let rem_items: Vec<Value> = (0..50).map(|i| serde_json::json!({ "id": i })).collect();
        let rem_html = render_html(
            &rem_proto,
            &serde_json::json!({ "items": rem_items }),
            &opts,
        );
        assert_eq!(rem_html.matches("class=\"rrow\"").count(), 10);
        // 40 remaining rows * 2.5rem = 100rem.
        assert!(
            rem_html.contains("block-size:100rem"),
            "capped rem spacer mismatch: {rem_html}"
        );
    }
}
