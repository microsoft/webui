// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Projection of tape-backed inputs onto a `ContinuationStatePlan`.

use std::sync::Arc;

use webui_state::{serde_json_preserves_order, OwnedJsonTape, StateObjectRef};

use crate::streaming::vm::ContinuationStatePlan;
use crate::{HandlerError, Result};

/// Maximum unprojected bytes retained in a zero-copy filtered base tape when
/// projected bytes are at least four times larger (`<= 20%` unprojected slack)
/// and no narrow event roots require field trimming. Larger or disproportionate
/// unprojected payloads are materialized into a trimmed projected tape so unread
/// data is dropped immediately.
///
/// Sized at 64 KiB so route-scoped multi-route payloads (e.g., ~10–20 KiB of
/// sibling-route state alongside ~80+ KiB of active-route state) stay zero-copy
/// without pinning oversized blobs across async awaits.
const MAX_RETAINED_UNPROJECTED_BYTES: usize = 64 * 1024;

pub(super) enum TapeProjectionPlan {
    /// Every key in `source` is already permitted by `plan` (no unprojected
    /// keys and no narrow event roots needing trimming).
    Exact,
    /// `source` has no narrow event roots needing trimming, and unprojected
    /// slack is bounded (`<= 64 KiB` and `<= 20%` of retained payload): retain
    /// the tape zero-copy and hide unprojected keys via `plan` without
    /// allocating a per-key allowlist.
    Filtered { visible_len: usize },
    /// Materialize a trimmed projected `OwnedJsonTape` and drop the original.
    Materialize,
}

/// Classify how `source` should be retained under a `!requires_full_state` plan.
pub(super) fn classify_tape_projection(
    source: StateObjectRef<'_>,
    total_bytes: usize,
    plan: &ContinuationStatePlan,
) -> TapeProjectionPlan {
    if serde_json_preserves_order() {
        return TapeProjectionPlan::Materialize;
    }
    let mut has_unprojected = false;
    let mut has_narrow_event = false;
    let mut visible_len = 0usize;
    let mut projected_bytes = 2usize;

    let mut visit = |key: &str, compact_raw: Option<&str>| {
        if has_narrow_event {
            return;
        }
        if plan.contains_key(key) {
            visible_len += 1;
            let raw_len = compact_raw
                .or_else(|| source.get_raw_json(key))
                .map_or(0, str::len);
            projected_bytes = projected_bytes.saturating_add(key.len() + 3 + raw_len);
            return;
        }
        if let Some(root) = plan.find_event(key) {
            if root.is_whole() {
                visible_len += 1;
                let raw_len = compact_raw
                    .or_else(|| source.get_raw_json(key))
                    .map_or(0, str::len);
                projected_bytes = projected_bytes.saturating_add(key.len() + 3 + raw_len);
            } else {
                has_narrow_event = true;
            }
            return;
        }
        has_unprojected = true;
    };
    if !source.for_each_tape_entry(&mut |key, raw, _| visit(key, raw)) {
        source.for_each_entry(&mut |key, _| visit(key, None));
    }

    if has_narrow_event {
        return TapeProjectionPlan::Materialize;
    }
    if !has_unprojected {
        return TapeProjectionPlan::Exact;
    }
    if visible_len == 0 {
        return TapeProjectionPlan::Materialize;
    }

    let unprojected_bytes = total_bytes.saturating_sub(projected_bytes);
    if unprojected_bytes > MAX_RETAINED_UNPROJECTED_BYTES
        || projected_bytes < unprojected_bytes.saturating_mul(4)
    {
        return TapeProjectionPlan::Materialize;
    }

    TapeProjectionPlan::Filtered { visible_len }
}

enum ProjectedEntry<'a> {
    Raw(&'a str, &'a str),
    Owned(&'a str, String),
}

impl<'a> ProjectedEntry<'a> {
    #[inline]
    fn key(&self) -> &'a str {
        match self {
            Self::Raw(key, _) | Self::Owned(key, _) => key,
        }
    }
}

fn push_whole_projected_entry<'a>(
    entries: &mut Vec<ProjectedEntry<'a>>,
    approx_bytes: &mut usize,
    key: &'a str,
    raw: Option<&'a str>,
    val: webui_state::StateRef<'a>,
) -> Result<()> {
    if let Some(raw) = raw {
        *approx_bytes = approx_bytes.saturating_add(key.len() + raw.len() + 4);
        entries.push(ProjectedEntry::Raw(key, raw));
        return Ok(());
    }
    let mut buf = Vec::new();
    webui_state::write_state_ref_json(&mut buf, val);
    let serialized = String::from_utf8(buf).map_err(projection_utf8_error)?;
    *approx_bytes = approx_bytes.saturating_add(key.len() + serialized.len() + 4);
    entries.push(ProjectedEntry::Owned(key, serialized));
    Ok(())
}

#[inline]
fn push_event_projected_entry<'a>(
    entries: &mut Vec<ProjectedEntry<'a>>,
    approx_bytes: &mut usize,
    root: &'a crate::hydration_reads::FrozenEventRoot,
    raw: Option<&'a str>,
    val: webui_state::StateRef<'a>,
) -> Result<()> {
    let key = root.key.as_ref();
    if root.is_whole() {
        return push_whole_projected_entry(entries, approx_bytes, key, raw, val);
    }
    let projected = root.snapshot_state_ref_owned(val);
    let serialized = projected.to_json_string();
    *approx_bytes = approx_bytes.saturating_add(key.len() + serialized.len() + 4);
    entries.push(ProjectedEntry::Owned(key, serialized));
    Ok(())
}

/// Build a compact `OwnedJsonTape` containing only keys projected by `plan`.
///
/// Copies raw JSON slices directly for whole keys and whole event roots, and
/// serializes only the read fields for narrow event roots. Returns `Ok(None)`
/// when no projected keys exist in `source`.
pub(super) fn project_tape_to_owned<'a>(
    source: StateObjectRef<'a>,
    plan: &'a ContinuationStatePlan,
) -> Result<Option<Arc<OwnedJsonTape>>> {
    let source_len = source.len();
    let plan_len = plan.total_key_count();
    if source_len == 0 || plan_len == 0 {
        return Ok(None);
    }
    let mut entries: Vec<ProjectedEntry<'a>> = Vec::with_capacity(source_len.min(plan_len));
    let mut approx_bytes = 2usize;

    if !serde_json_preserves_order() && plan.prefer_incoming_scan_for_tape(source_len) {
        let mut error: Option<HandlerError> = None;
        let mut visit =
            |key: &'a str, compact_raw: Option<&'a str>, val: webui_state::StateRef<'a>| {
                if error.is_some() {
                    return;
                }
                let result = if plan.contains_key(key) {
                    let raw = compact_raw.or_else(|| source.get_raw_json(key));
                    push_whole_projected_entry(&mut entries, &mut approx_bytes, key, raw, val)
                } else if let Some(root) = plan.find_event(key) {
                    let raw = if root.is_whole() {
                        compact_raw.or_else(|| source.get_raw_json(key))
                    } else {
                        None
                    };
                    push_event_projected_entry(&mut entries, &mut approx_bytes, root, raw, val)
                } else {
                    Ok(())
                };
                if let Err(err) = result {
                    error = Some(err);
                }
            };
        if !source.for_each_tape_entry(&mut visit) {
            source.for_each_entry(&mut |key, val| visit(key, None, val));
        }
        if let Some(err) = error {
            return Err(err);
        }
        if entries.len() > 1 {
            crate::small_sort::sort_by(&mut entries, |a, b| a.key().cmp(b.key()));
        }
    } else {
        for key in &plan.keys {
            if let Some(raw) = source.get_raw_json(key.as_ref()) {
                approx_bytes = approx_bytes.saturating_add(key.len() + raw.len() + 4);
                entries.push(ProjectedEntry::Raw(key.as_ref(), raw));
            } else if let Some(val) = source.get(key.as_ref()) {
                push_whole_projected_entry(
                    &mut entries,
                    &mut approx_bytes,
                    key.as_ref(),
                    None,
                    val,
                )?;
            }
        }

        for root in &plan.events {
            if plan.contains_key(root.key.as_ref()) {
                continue;
            }
            let Some(incoming) = source.get(root.key.as_ref()) else {
                continue;
            };
            let raw = if root.is_whole() {
                source.get_raw_json(root.key.as_ref())
            } else {
                None
            };
            push_event_projected_entry(&mut entries, &mut approx_bytes, root, raw, incoming)?;
        }
    }

    if entries.is_empty() {
        return Ok(None);
    }

    let mut json = String::with_capacity(approx_bytes);
    json.push('{');
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        match entry {
            ProjectedEntry::Raw(key, raw) => {
                push_json_key(&mut json, key)?;
                json.push(':');
                json.push_str(raw);
            }
            ProjectedEntry::Owned(key, serialized) => {
                push_json_key(&mut json, key)?;
                json.push(':');
                json.push_str(serialized);
            }
        }
    }
    json.push('}');

    let tape = OwnedJsonTape::from_string(json).map_err(projection_tape_error)?;
    Ok(Some(Arc::new(tape)))
}

fn push_json_key(out: &mut String, key: &str) -> Result<()> {
    if key
        .bytes()
        .all(|b| b >= 0x20 && b != b'"' && b != b'\\' && b < 0x7f)
    {
        out.push('"');
        out.push_str(key);
        out.push('"');
        return Ok(());
    }
    let mut buf = Vec::with_capacity(key.len() + 8);
    webui_state::write_json_str(&mut buf, key);
    let escaped = std::str::from_utf8(&buf).map_err(projection_str_utf8_error)?;
    out.push_str(escaped);
    Ok(())
}

#[cold]
#[inline(never)]
fn projection_utf8_error(error: std::string::FromUtf8Error) -> HandlerError {
    HandlerError::Invariant(format!("failed to serialize projected state: {error}"))
}

#[cold]
#[inline(never)]
fn projection_str_utf8_error(error: std::str::Utf8Error) -> HandlerError {
    HandlerError::Invariant(format!("failed to serialize projected state: {error}"))
}

#[cold]
#[inline(never)]
fn projection_tape_error(error: webui_state::TapeError) -> HandlerError {
    HandlerError::Invariant(format!("failed to parse projected state tape: {error}"))
}
