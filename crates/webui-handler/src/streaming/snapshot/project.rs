// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Projection of tape-backed inputs onto a `ContinuationStatePlan`.

use std::sync::Arc;

use webui_state::{serde_json_preserves_order, OwnedJsonTape, StateObjectRef};

use crate::streaming::vm::ContinuationStatePlan;
use crate::{HandlerError, Result};

/// Maximum unprojected bytes retained in a zero-copy filtered base tape when
/// projected bytes are at least four times larger and no narrow event roots
/// require field trimming. Larger unprojected payloads are materialized into a
/// trimmed projected tape so unread data is dropped immediately.
const MAX_RETAINED_UNPROJECTED_BYTES: usize = 4096;

pub(super) enum TapeProjectionPlan {
    /// Every key in `source` is already permitted by `plan` (no unprojected
    /// keys and no narrow event roots needing trimming).
    Exact,
    /// `source` has no narrow event roots needing trimming, and unprojected
    /// slack is tiny (`<= 4 KiB` and `<= 20%` of retained payload): retain the
    /// tape zero-copy and hide unprojected keys behind `allowed_keys`.
    Filtered { allowed_keys: Box<[Box<str>]> },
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

    source.for_each_entry(&mut |key, _| {
        if has_narrow_event {
            return;
        }
        if plan.contains_key(key) {
            visible_len += 1;
            projected_bytes = projected_bytes
                .saturating_add(key.len() + 3 + source.get_raw_json(key).map_or(0, str::len));
            return;
        }
        if let Some(root) = plan.find_event(key) {
            if root.is_whole() {
                visible_len += 1;
                projected_bytes = projected_bytes
                    .saturating_add(key.len() + 3 + source.get_raw_json(key).map_or(0, str::len));
            } else {
                has_narrow_event = true;
            }
            return;
        }
        has_unprojected = true;
    });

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

    let mut allowed = Vec::with_capacity(visible_len);
    source.for_each_entry(&mut |key, _| {
        let permitted =
            plan.contains_key(key) || plan.find_event(key).is_some_and(|root| root.is_whole());
        if permitted {
            allowed.push(Box::from(key));
        }
    });
    allowed.sort_unstable();
    TapeProjectionPlan::Filtered {
        allowed_keys: allowed.into_boxed_slice(),
    }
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
    let serialized = serde_json::to_string(&val).map_err(projection_serialize_error)?;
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
        let mut visit = |key: &'a str,
                         compact_raw: Option<&'a str>,
                         val: webui_state::StateRef<'a>| {
            if error.is_some() {
                return;
            }
            if plan.contains_key(key) {
                let raw = compact_raw.or_else(|| source.get_raw_json(key));
                if let Err(err) =
                    push_whole_projected_entry(&mut entries, &mut approx_bytes, key, raw, val)
                {
                    error = Some(err);
                }
            } else if let Some(root) = plan.find_event(key) {
                if root.is_whole() {
                    let raw = compact_raw.or_else(|| source.get_raw_json(key));
                    if let Err(err) =
                        push_whole_projected_entry(&mut entries, &mut approx_bytes, key, raw, val)
                    {
                        error = Some(err);
                    }
                } else {
                    let projected = root.snapshot_state_ref(val);
                    match serde_json::to_string(&projected).map_err(projection_serialize_error) {
                        Ok(serialized) => {
                            approx_bytes =
                                approx_bytes.saturating_add(key.len() + serialized.len() + 4);
                            entries.push(ProjectedEntry::Owned(key, serialized));
                        }
                        Err(err) => error = Some(err),
                    }
                }
            }
        };
        if !source.for_each_tape_entry(&mut visit) {
            source.for_each_entry(&mut |key, val| visit(key, None, val));
        }
        if let Some(err) = error {
            return Err(err);
        }
        if entries.len() > 1 {
            entries.sort_unstable_by(|a, b| a.key().cmp(b.key()));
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
            if root.is_whole() {
                let raw = source.get_raw_json(root.key.as_ref());
                push_whole_projected_entry(
                    &mut entries,
                    &mut approx_bytes,
                    root.key.as_ref(),
                    raw,
                    incoming,
                )?;
            } else {
                let projected = root.snapshot_state_ref(incoming);
                let serialized =
                    serde_json::to_string(&projected).map_err(projection_serialize_error)?;
                approx_bytes = approx_bytes.saturating_add(root.key.len() + serialized.len() + 4);
                entries.push(ProjectedEntry::Owned(root.key.as_ref(), serialized));
            }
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
    let escaped = serde_json::to_string(key).map_err(projection_serialize_error)?;
    out.push_str(&escaped);
    Ok(())
}

#[cold]
#[inline(never)]
fn projection_serialize_error(error: serde_json::Error) -> HandlerError {
    HandlerError::Invariant(format!("failed to serialize projected state: {error}"))
}

#[cold]
#[inline(never)]
fn projection_tape_error(error: webui_state::TapeError) -> HandlerError {
    HandlerError::Invariant(format!("failed to parse projected state tape: {error}"))
}
