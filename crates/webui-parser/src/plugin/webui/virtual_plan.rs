// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time `VirtualPlanV1` lowering, ancestor resolution, and JSON emission.

use std::fmt::Write as _;

use webui_protocol::{ConditionExpr, VirtualAnchor, VirtualContainerKind, VirtualMode};

use super::{
    condition_plan, emit_js_event_args, emit_js_string, parse_marker_index, EventArg,
    FragmentElement, FragmentNode,
};
use crate::virtual_repeat::{
    invalid_host_container_error, missing_scroll_root_ancestor_error, missing_table_cols_error,
    ParsedVirtualAttrs, VirtualBodyAnalysis, VirtualColumns, VirtualScrollRoot,
};
use crate::Result;

pub(super) const VIRTUAL_PLAN_VERSION: u8 = 1;
pub(super) const FLAG_PURE_FLAT_ROW: u8 = 1;
pub(super) const FLAG_NEEDS_RAIL: u8 = 2;
pub(super) const FLAG_HAS_STICKY: u8 = 4;
pub(super) const FLAG_IS_ARIA_GRID: u8 = 8;

#[derive(Clone, Debug)]
pub(super) enum ResolvedScrollRoot {
    Parent,
    Window,
    PendingId(String),
    Ancestor(usize),
}

#[derive(Clone, Debug)]
pub(super) struct CompiledVirtualPlan {
    pub(super) repeat_index: usize,
    pub(super) mode: VirtualMode,
    pub(super) row_size: f64,
    pub(super) scroll_root: ResolvedScrollRoot,
    pub(super) anchor: VirtualAnchor,
    pub(super) container_kind: VirtualContainerKind,
    pub(super) table_cols: u32,
    pub(super) row_table_cols: u32,
    pub(super) column_size: Option<f64>,
    pub(super) columns: Option<VirtualColumns>,
    pub(super) count_path: Option<String>,
    pub(super) start_path: Option<String>,
    pub(super) range_handler: Option<(String, Vec<EventArg>)>,
    pub(super) overscan: Option<u32>,
    pub(super) sticky_condition: Option<ConditionExpr>,
    pub(super) flags: u8,
}

impl CompiledVirtualPlan {
    pub(super) fn from_parsed(
        repeat_index: usize,
        attrs: &ParsedVirtualAttrs,
        analysis: &VirtualBodyAnalysis,
        range_handler: Option<(String, Vec<EventArg>)>,
    ) -> Self {
        let mut flags = 0u8;
        if analysis.pure_flat_row {
            flags |= FLAG_PURE_FLAT_ROW;
        }
        if attrs.is_sparse() {
            flags |= FLAG_NEEDS_RAIL;
        }
        if analysis.sticky_condition.is_some() {
            flags |= FLAG_HAS_STICKY;
        }
        let scroll_root = match &attrs.scroll_root {
            VirtualScrollRoot::Parent => ResolvedScrollRoot::Parent,
            VirtualScrollRoot::Window => ResolvedScrollRoot::Window,
            VirtualScrollRoot::AncestorId(id) => ResolvedScrollRoot::PendingId(id.clone()),
        };
        let container_kind = if attrs.is_grid() {
            VirtualContainerKind::VirtualContainerGrid2d
        } else {
            VirtualContainerKind::VirtualContainerBlock
        };
        Self {
            repeat_index,
            mode: attrs.mode,
            row_size: attrs.row_size,
            scroll_root,
            anchor: attrs.anchor,
            container_kind,
            table_cols: 0,
            row_table_cols: analysis.row_table_cols,
            column_size: attrs.column_size,
            columns: attrs.columns.clone(),
            count_path: attrs.count_path.clone(),
            start_path: attrs.start_path.clone(),
            range_handler,
            overscan: attrs.overscan,
            sticky_condition: analysis.sticky_condition.clone(),
            flags,
        }
    }
}

struct AncestorFrame<'a> {
    element_index: usize,
    tag_name: &'a str,
    static_id: Option<&'a str>,
    static_role: Option<&'a str>,
    table_cols: u32,
}

enum WalkStep<'a> {
    Enter(&'a FragmentNode),
    Exit,
}

/// Iteratively walk `nodes` in pre-order to resolve every virtual repeat's
/// container classification, table `colspan`, and `#id` ancestor index.
pub(super) fn finalize_virtual_plans(
    component: &str,
    nodes: &[FragmentNode],
    plans: &mut [CompiledVirtualPlan],
) -> Result<()> {
    if plans.is_empty() {
        return Ok(());
    }
    let mut stack: Vec<WalkStep<'_>> = nodes.iter().rev().map(WalkStep::Enter).collect();
    let mut ancestors: Vec<AncestorFrame<'_>> = Vec::new();
    let mut element_cursor = 0usize;

    while let Some(step) = stack.pop() {
        match step {
            WalkStep::Exit => {
                ancestors.pop();
            }
            WalkStep::Enter(FragmentNode::Element(element)) => {
                element_cursor += 1;
                let frame = build_ancestor_frame(element_cursor, element);
                ancestors.push(frame);
                stack.push(WalkStep::Exit);
                if !element.tag_name.eq_ignore_ascii_case("template") {
                    for child in element.children.iter().rev() {
                        stack.push(WalkStep::Enter(child));
                    }
                }
            }
            WalkStep::Enter(FragmentNode::Comment(data)) => {
                if let Some(repeat_idx) = parse_marker_index(data, "r:") {
                    if let Some(plan) = plans.iter_mut().find(|p| p.repeat_index == repeat_idx) {
                        resolve_plan_context(component, plan, &ancestors)?;
                    }
                }
            }
            WalkStep::Enter(_) => {}
        }
    }
    Ok(())
}

fn build_ancestor_frame<'a>(
    element_index: usize,
    element: &'a FragmentElement,
) -> AncestorFrame<'a> {
    let static_id = element
        .attrs
        .iter()
        .find(|attr| attr.name == "id")
        .and_then(|attr| attr.value.as_deref())
        .filter(|value| !value.is_empty());
    let static_role = element
        .attrs
        .iter()
        .find(|attr| attr.name == "role")
        .and_then(|attr| attr.value.as_deref())
        .filter(|value| !value.is_empty());
    let table_cols = if element.tag_name.eq_ignore_ascii_case("table") {
        count_fragment_table_cols(&element.children)
    } else {
        0
    };
    AncestorFrame {
        element_index,
        tag_name: &element.tag_name,
        static_id,
        static_role,
        table_cols,
    }
}

fn count_fragment_table_cols(children: &[FragmentNode]) -> u32 {
    let mut pending: Vec<&FragmentNode> = children.iter().rev().collect();
    let mut col_span_sum = 0u32;
    while let Some(node) = pending.pop() {
        let FragmentNode::Element(el) = node else {
            continue;
        };
        if el.tag_name.eq_ignore_ascii_case("tr") {
            let mut tr_cols = 0u32;
            for cell in &el.children {
                if let FragmentNode::Element(cell_el) = cell {
                    if cell_el.tag_name.eq_ignore_ascii_case("td")
                        || cell_el.tag_name.eq_ignore_ascii_case("th")
                    {
                        let span = attr_positive_u32(cell_el, "colspan").unwrap_or(1);
                        tr_cols = tr_cols.saturating_add(span);
                    }
                }
            }
            if tr_cols > 0 {
                return tr_cols;
            }
        } else if el.tag_name.eq_ignore_ascii_case("col") {
            col_span_sum = col_span_sum.saturating_add(attr_positive_u32(el, "span").unwrap_or(1));
        } else {
            pending.extend(el.children.iter().rev());
        }
    }
    col_span_sum
}

fn attr_positive_u32(element: &FragmentElement, name: &str) -> Option<u32> {
    element
        .attrs
        .iter()
        .find(|attr| attr.name.eq_ignore_ascii_case(name))
        .and_then(|attr| attr.value.as_deref())
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|&value| value > 0)
}

fn resolve_plan_context(
    component: &str,
    plan: &mut CompiledVirtualPlan,
    ancestors: &[AncestorFrame<'_>],
) -> Result<()> {
    if let ResolvedScrollRoot::PendingId(target_id) = &plan.scroll_root {
        let Some(found) = ancestors
            .iter()
            .rev()
            .find(|frame| frame.static_id == Some(target_id.as_str()))
        else {
            return Err(missing_scroll_root_ancestor_error(component, target_id).into());
        };
        plan.scroll_root = ResolvedScrollRoot::Ancestor(found.element_index);
    }

    let parent = ancestors.last();
    let parent_tag = parent.map(|frame| frame.tag_name).unwrap_or("");
    let parent_role = parent.and_then(|frame| frame.static_role);
    let lower = parent_tag.to_ascii_lowercase();

    if matches!(
        lower.as_str(),
        "select" | "optgroup" | "colgroup" | "svg" | "math"
    ) {
        return Err(invalid_host_container_error(component, parent_tag).into());
    }

    if plan.mode == VirtualMode::Grid {
        if lower == "tbody" {
            return Err(invalid_host_container_error(component, parent_tag).into());
        }
        plan.container_kind = VirtualContainerKind::VirtualContainerGrid2d;
        if matches!(parent_role, Some("grid" | "treegrid")) {
            plan.flags |= FLAG_IS_ARIA_GRID;
        }
        return Ok(());
    }

    match lower.as_str() {
        "ul" | "ol" | "menu" => {
            plan.container_kind = VirtualContainerKind::VirtualContainerList;
        }
        "tbody" => {
            if (plan.flags & FLAG_HAS_STICKY) != 0 {
                return Err(crate::virtual_repeat::invalid_virtual_sticky_error(component).into());
            }
            let table_cols = ancestors
                .iter()
                .rev()
                .find(|frame| frame.tag_name.eq_ignore_ascii_case("table"))
                .map(|frame| frame.table_cols)
                .unwrap_or(0);
            let cols = if table_cols > 0 {
                table_cols
            } else {
                plan.row_table_cols
            };
            if cols == 0 {
                return Err(missing_table_cols_error(component).into());
            }
            plan.container_kind = VirtualContainerKind::VirtualContainerTableBody;
            plan.table_cols = cols;
        }
        _ => {
            plan.container_kind = VirtualContainerKind::VirtualContainerBlock;
        }
    }
    Ok(())
}

/// Emit `,"vp":[...]` into `out` when `plans` is non-empty.
pub(super) fn emit_virtual_plans_json(plans: &[CompiledVirtualPlan], out: &mut String) {
    if plans.is_empty() {
        return;
    }
    out.push_str(",\"vp\":[");
    for (idx, plan) in plans.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        emit_single_plan(plan, out);
    }
    out.push(']');
}

fn emit_single_plan(plan: &CompiledVirtualPlan, out: &mut String) {
    let _ = write!(
        out,
        "{{\"v\":{VIRTUAL_PLAN_VERSION},\"r\":{},\"m\":{},\"rs\":",
        plan.repeat_index, plan.mode as i32
    );
    emit_json_f64(plan.row_size, out);
    out.push_str(",\"sr\":");
    match &plan.scroll_root {
        ResolvedScrollRoot::Parent => out.push('0'),
        ResolvedScrollRoot::Window => out.push('1'),
        ResolvedScrollRoot::Ancestor(index) => {
            let _ = write!(out, "[{index}]");
        }
        ResolvedScrollRoot::PendingId(_) => out.push('0'),
    }
    let _ = write!(
        out,
        ",\"an\":{},\"ck\":{},\"fl\":{}",
        plan.anchor as i32, plan.container_kind as i32, plan.flags
    );
    if plan.table_cols > 0 {
        let _ = write!(out, ",\"tc\":{}", plan.table_cols);
    }
    if let Some(col_size) = plan.column_size {
        out.push_str(",\"cs\":");
        emit_json_f64(col_size, out);
    }
    if let Some(cols) = &plan.columns {
        out.push_str(",\"cp\":");
        match cols {
            VirtualColumns::Literal(lit) => {
                let _ = write!(out, "{lit}");
            }
            VirtualColumns::Path(path) => emit_js_string(path, out),
        }
    }
    if let Some(ct) = &plan.count_path {
        out.push_str(",\"ct\":");
        emit_js_string(ct, out);
    }
    if let Some(st) = &plan.start_path {
        out.push_str(",\"st\":");
        emit_js_string(st, out);
    }
    if let Some((handler, args)) = &plan.range_handler {
        out.push_str(",\"rh\":[");
        emit_js_string(handler, out);
        out.push(',');
        emit_js_event_args(args, out);
        out.push(']');
    }
    if let Some(ov) = plan.overscan {
        let _ = write!(out, ",\"ov\":{ov}");
    }
    if let Some(sk) = &plan.sticky_condition {
        out.push_str(",\"sk\":");
        condition_plan::emit(sk, out);
    }
    out.push('}');
}

fn emit_json_f64(value: f64, out: &mut String) {
    if value.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&value) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let int_val = value as u64;
        let _ = write!(out, "{int_val}");
    } else {
        let _ = write!(out, "{value}");
    }
}
