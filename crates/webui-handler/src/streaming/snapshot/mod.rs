// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Retained continuation snapshot supporting `serde_json::Value` and immutable `OwnedJsonTape`.

#[cfg(feature = "streaming-tape")]
mod overlay;
#[cfg(feature = "streaming-tape")]
mod overlay_view;
#[cfg(feature = "streaming-tape")]
mod project;
#[cfg(all(test, feature = "streaming-tape"))]
mod tests;

use std::sync::Arc;

#[cfg(feature = "serde-json")]
use serde_json::{Map, Value};
#[cfg(feature = "streaming-tape")]
use webui_state::{JsonTape, OwnedJsonTape};
use webui_state::{StateObject, StateRef};

#[cfg(all(feature = "streaming-tape", feature = "serde-json"))]
use self::overlay::event_root_unchanged;
#[cfg(feature = "streaming-tape")]
use self::overlay::TapeSessionState;
#[cfg(feature = "streaming-tape")]
use self::overlay_view::TapeOverlayView;
#[cfg(feature = "streaming-tape")]
use self::project::{classify_tape_projection, project_tape_to_owned, TapeProjectionPlan};
use super::session::SessionStateInput;
#[cfg(feature = "serde-json")]
use super::state::{overlay_full_state, overlay_full_state_owned, overlay_selected_state};
use super::state_ref::ChangedStateKeys;
use super::vm::ContinuationStatePlan;
#[cfg(feature = "serde-json")]
use crate::hydration_reads::SnapshotInput;
#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
use crate::HandlerError;
use crate::Result;

struct EmptySessionObject;

impl StateObject for EmptySessionObject {
    #[inline]
    fn state_len(&self) -> usize {
        0
    }

    #[inline]
    fn state_get(&self, _key: &str) -> Option<StateRef<'_>> {
        None
    }

    #[inline]
    fn state_entry_at(&self, _index: usize) -> Option<(&str, StateRef<'_>)> {
        None
    }
}

static EMPTY_SESSION_OBJECT: EmptySessionObject = EmptySessionObject;

/// Retained top-level state for a progressive streaming session.
///
/// Existing Rust callers supplying `Value` / `&Value` stay on [`Self::Json`].
/// Callers supplying an immutable [`OwnedJsonTape`] retain the tape by `Arc`
/// without cloning its subtrees and record only changed top-level keys in a
/// sparse overlay.
pub(crate) enum SessionState {
    Empty,
    #[cfg(feature = "serde-json")]
    Json(Value),
    #[cfg(feature = "streaming-tape")]
    Tape(Box<TapeSessionState>),
}

impl SessionState {
    pub(crate) fn empty() -> Self {
        Self::Empty
    }

    pub(crate) fn view(&self) -> SessionStateView<'_> {
        match self {
            Self::Empty => SessionStateView::Empty(std::marker::PhantomData),
            #[cfg(feature = "serde-json")]
            Self::Json(value) => SessionStateView::Json(value),
            #[cfg(feature = "streaming-tape")]
            Self::Tape(tape_state) => tape_state.view(),
        }
    }

    #[cfg(feature = "streaming-tape")]
    pub(crate) fn retained_base_tape(&self) -> Option<&Arc<OwnedJsonTape>> {
        match self {
            Self::Tape(tape_state) => Some(tape_state.retained_base_tape()),
            Self::Empty => None,
            #[cfg(feature = "serde-json")]
            Self::Json(_) => None,
        }
    }

    /// Move `$webui.i18n` out of an owned JSON snapshot without cloning it.
    #[cfg(feature = "serde-json")]
    pub(crate) fn take_json_i18n(&mut self) -> Option<Value> {
        let Self::Json(Value::Object(root)) = self else {
            return None;
        };
        let Value::Object(webui) = root.get_mut(crate::STATE_INJECT_KEY)? else {
            return None;
        };
        webui.remove("i18n")
    }

    #[cfg(all(test, feature = "serde-json"))]
    #[allow(clippy::panic)]
    pub(crate) fn as_json(&self) -> &Value {
        match self {
            Self::Json(value) => value,
            Self::Empty => {
                static EMPTY: std::sync::LazyLock<Value> =
                    std::sync::LazyLock::new(|| Value::Object(Map::new()));
                &EMPTY
            }
            #[cfg(feature = "streaming-tape")]
            Self::Tape(_) => panic!("expected Json session state in test"),
        }
    }

    /// True when overlaying an empty JSON object (`{}`) onto this snapshot is
    /// guaranteed to be a no-op (either already an object or an empty projected
    /// snapshot, never an unnormalized non-object root like `null`).
    #[cfg(feature = "streaming-tape")]
    #[inline]
    pub(crate) fn is_object_or_empty_projected(&self) -> bool {
        match self {
            Self::Empty => true,
            #[cfg(feature = "serde-json")]
            Self::Json(value) => value.is_object(),
            Self::Tape(tape_state) => !tape_state.base_is_non_object(),
        }
    }

    pub(crate) fn init(
        &mut self,
        state: SessionStateInput<'_>,
        #[allow(unused_variables)] plan: &Arc<ContinuationStatePlan>,
    ) -> Result<()> {
        match state {
            #[cfg(all(not(feature = "serde-json"), not(feature = "streaming-tape")))]
            SessionStateInput::Empty(_) => {
                *self = Self::Empty;
                Ok(())
            }
            #[cfg(feature = "streaming-tape")]
            SessionStateInput::Tape(tape) => self.init_tape(tape, plan),
            #[cfg(feature = "streaming-tape")]
            SessionStateInput::BorrowedTape(tape) => self.init_borrowed_tape(tape, plan),
            #[cfg(feature = "serde-json")]
            SessionStateInput::Borrowed(value) => {
                if plan.requires_full_state {
                    *self = Self::Json(value.clone());
                    Ok(())
                } else {
                    let mut frozen = Value::Object(Map::new());
                    let mut ignored = ChangedStateKeys::default();
                    overlay_selected_json(
                        &mut frozen,
                        SnapshotInput::Borrowed(value),
                        plan,
                        &mut ignored,
                    )?;
                    *self = Self::Json(frozen);
                    Ok(())
                }
            }
            #[cfg(feature = "serde-json")]
            SessionStateInput::Owned(mut value) => {
                if plan.requires_full_state {
                    *self = Self::Json(value);
                    Ok(())
                } else {
                    let mut frozen = Value::Object(Map::new());
                    let mut ignored = ChangedStateKeys::default();
                    overlay_selected_json(
                        &mut frozen,
                        SnapshotInput::Owned(&mut value),
                        plan,
                        &mut ignored,
                    )?;
                    *self = Self::Json(frozen);
                    Ok(())
                }
            }
        }
    }

    #[cfg(feature = "streaming-tape")]
    fn init_tape(
        &mut self,
        tape: Arc<OwnedJsonTape>,
        plan: &Arc<ContinuationStatePlan>,
    ) -> Result<()> {
        if plan.requires_full_state {
            *self = Self::Tape(Box::new(TapeSessionState::new(tape)));
            return Ok(());
        }
        let tape_view = tape.as_tape();
        let Some(source) = tape_view.root().as_object() else {
            *self = Self::empty();
            return Ok(());
        };
        match classify_tape_projection(source, tape.raw_json().len(), plan) {
            TapeProjectionPlan::Exact => {
                *self = Self::Tape(Box::new(TapeSessionState::new(tape)));
            }
            TapeProjectionPlan::Filtered { visible_len } => {
                *self = Self::Tape(Box::new(TapeSessionState::with_plan_filter(
                    tape,
                    Arc::clone(plan),
                    visible_len,
                )));
            }
            TapeProjectionPlan::Materialize => {
                *self = match project_tape_to_owned(source, plan)? {
                    Some(projected) => Self::Tape(Box::new(TapeSessionState::with_source(
                        projected,
                        Arc::downgrade(&tape),
                    ))),
                    None => Self::empty(),
                };
            }
        }
        Ok(())
    }

    #[cfg(feature = "streaming-tape")]
    fn init_borrowed_tape(
        &mut self,
        tape: JsonTape<'_>,
        plan: &ContinuationStatePlan,
    ) -> Result<()> {
        if plan.requires_full_state {
            let owned =
                OwnedJsonTape::parse_str(tape.raw_json()).map_err(borrowed_tape_parse_error)?;
            *self = Self::Tape(Box::new(TapeSessionState::new(Arc::new(owned))));
            return Ok(());
        }
        let Some(source) = tape.root().as_object() else {
            *self = Self::empty();
            return Ok(());
        };
        *self = match project_tape_to_owned(source, plan)? {
            Some(projected) => Self::Tape(Box::new(TapeSessionState::new(projected))),
            None => Self::empty(),
        };
        Ok(())
    }

    #[cfg(all(test, feature = "streaming-tape"))]
    pub(crate) fn overlay(
        &mut self,
        state: SessionStateInput<'_>,
        plan: &Arc<ContinuationStatePlan>,
    ) -> Result<bool> {
        let mut changed_keys = ChangedStateKeys::default();
        self.overlay_tracking(state, plan, &mut changed_keys)
    }

    pub(crate) fn overlay_tracking(
        &mut self,
        state: SessionStateInput<'_>,
        plan: &Arc<ContinuationStatePlan>,
        changed_keys: &mut ChangedStateKeys,
    ) -> Result<bool> {
        match self {
            Self::Empty => {
                let prev_empty = true;
                self.init(state, plan)?;
                let now_empty = matches!(self, Self::Empty)
                    || self
                        .view()
                        .as_state_ref()
                        .as_object()
                        .is_some_and(|o| o.is_empty());
                if prev_empty && !now_empty {
                    changed_keys.mark_all();
                    return Ok(true);
                }
                Ok(false)
            }
            #[cfg(feature = "streaming-tape")]
            Self::Tape(tape_state) => {
                if tape_state.base_is_non_object() {
                    let changed = self.overlay_non_object_tape(state, plan)?;
                    if changed {
                        changed_keys.mark_all();
                    }
                    return Ok(changed);
                }
                tape_state.overlay_tracking(state, plan, changed_keys)
            }
            #[cfg(feature = "serde-json")]
            Self::Json(frozen) => overlay_into_json(frozen, state, plan, changed_keys),
        }
    }

    #[cfg(feature = "streaming-tape")]
    fn overlay_non_object_tape(
        &mut self,
        state: SessionStateInput<'_>,
        plan: &ContinuationStatePlan,
    ) -> Result<bool> {
        if !plan.requires_full_state {
            return Ok(false);
        }
        match state {
            #[cfg(feature = "serde-json")]
            SessionStateInput::Borrowed(Value::Object(source)) => {
                *self = Self::Json(Value::Object(source.clone()));
                Ok(true)
            }
            #[cfg(feature = "serde-json")]
            SessionStateInput::Owned(Value::Object(source)) => {
                *self = Self::Json(Value::Object(source));
                Ok(true)
            }
            SessionStateInput::Tape(tape) => {
                if tape.as_tape().root().as_object().is_some() {
                    *self = Self::Tape(Box::new(TapeSessionState::new(tape)));
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            SessionStateInput::BorrowedTape(tape) => {
                let Some(obj) = tape.root().as_object() else {
                    return Ok(false);
                };
                if obj.is_empty() {
                    *self = Self::empty();
                } else {
                    let owned = OwnedJsonTape::parse_str(tape.raw_json())
                        .map_err(borrowed_tape_parse_error)?;
                    *self = Self::Tape(Box::new(TapeSessionState::new(Arc::new(owned))));
                }
                Ok(true)
            }
            #[cfg(feature = "serde-json")]
            SessionStateInput::Borrowed(_) | SessionStateInput::Owned(_) => Ok(false),
        }
    }
}

#[cfg(feature = "serde-json")]
fn overlay_into_json(
    frozen: &mut Value,
    state: SessionStateInput<'_>,
    plan: &ContinuationStatePlan,
    changed_keys: &mut ChangedStateKeys,
) -> Result<bool> {
    match state {
        SessionStateInput::Borrowed(value) => {
            if plan.requires_full_state {
                Ok(overlay_full_state(frozen, value, changed_keys))
            } else {
                overlay_selected_json(frozen, SnapshotInput::Borrowed(value), plan, changed_keys)
            }
        }
        SessionStateInput::Owned(mut value) => {
            if plan.requires_full_state {
                Ok(overlay_full_state_owned(frozen, value, changed_keys))
            } else {
                overlay_selected_json(frozen, SnapshotInput::Owned(&mut value), plan, changed_keys)
            }
        }
        #[cfg(feature = "streaming-tape")]
        SessionStateInput::Tape(tape) => {
            overlay_tape_into_json(frozen, tape.as_tape(), plan, changed_keys)
        }
        #[cfg(feature = "streaming-tape")]
        SessionStateInput::BorrowedTape(tape) => {
            overlay_tape_into_json(frozen, tape, plan, changed_keys)
        }
    }
}

#[cfg(feature = "serde-json")]
fn overlay_selected_json(
    frozen: &mut Value,
    source: SnapshotInput<'_>,
    plan: &ContinuationStatePlan,
    changed_keys: &mut ChangedStateKeys,
) -> Result<bool> {
    let target = frozen
        .as_object_mut()
        .ok_or_else(non_object_snapshot_error)?;
    Ok(overlay_selected_state(target, source, plan, changed_keys))
}

/// Zero-allocation borrowed view of [`SessionState`] for a single streaming step.
pub(crate) enum SessionStateView<'a> {
    Empty(std::marker::PhantomData<&'a ()>),
    #[cfg(feature = "serde-json")]
    Json(&'a Value),
    #[cfg(feature = "streaming-tape")]
    TapeDirect(&'a OwnedJsonTape),
    #[cfg(feature = "streaming-tape")]
    TapeOverlay(TapeOverlayView<'a>),
}

impl SessionStateView<'_> {
    #[inline]
    pub(crate) fn as_state_ref(&self) -> StateRef<'_> {
        match self {
            Self::Empty(_) => StateRef::from_object(&EMPTY_SESSION_OBJECT),
            #[cfg(feature = "serde-json")]
            Self::Json(value) => StateRef::from_json_value(value),
            #[cfg(feature = "streaming-tape")]
            Self::TapeDirect(tape) => tape.root(),
            #[cfg(feature = "streaming-tape")]
            Self::TapeOverlay(overlay) => StateRef::from_object(overlay),
        }
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    pub(crate) fn as_json_value(&self) -> Option<&Value> {
        match self {
            Self::Json(value) => Some(value),
            Self::Empty(_) => None,
            #[cfg(feature = "streaming-tape")]
            Self::TapeDirect(_) | Self::TapeOverlay(_) => None,
        }
    }
}

#[cfg(all(feature = "streaming-tape", feature = "serde-json"))]
#[inline]
fn overlay_tape_whole_key_into_json(
    target: &mut Map<String, Value>,
    key: &str,
    incoming: StateRef<'_>,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    let same = target
        .get(key)
        .is_some_and(|slot| StateRef::from_json_value(slot).value_equals(incoming));
    if !same {
        target.insert(key.to_owned(), incoming.to_value());
        changed_keys.record(key);
        return true;
    }
    false
}

#[cfg(all(feature = "streaming-tape", feature = "serde-json"))]
#[inline]
fn overlay_tape_event_root_into_json(
    target: &mut Map<String, Value>,
    root: &crate::hydration_reads::FrozenEventRoot,
    incoming: StateRef<'_>,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    let key = root.key.as_ref();
    let same = target
        .get(key)
        .is_some_and(|slot| event_root_unchanged(root, incoming, StateRef::from_json_value(slot)));
    if !same {
        let projected = if root.is_whole() {
            incoming.to_value()
        } else {
            root.snapshot_state_ref(incoming)
        };
        target.insert(key.to_owned(), projected);
        changed_keys.record(key);
        return true;
    }
    false
}

#[cfg(all(feature = "streaming-tape", feature = "serde-json"))]
fn overlay_tape_into_json(
    frozen: &mut Value,
    tape_view: JsonTape<'_>,
    plan: &ContinuationStatePlan,
    changed_keys: &mut ChangedStateKeys,
) -> Result<bool> {
    let Some(source) = tape_view.root().as_object() else {
        return Ok(false);
    };
    if plan.requires_full_state {
        return Ok(overlay_full_tape_into_json(frozen, source, changed_keys));
    }
    let target = frozen
        .as_object_mut()
        .ok_or_else(non_object_snapshot_error)?;
    let source_len = source.len();
    if source_len == 0 || plan.total_key_count() == 0 {
        return Ok(false);
    }
    let mut changed = false;
    if !crate::serde_json_preserves_order() && plan.prefer_incoming_scan_for_tape(source_len) {
        source.for_each_entry(&mut |key, incoming| {
            let entry_changed = if plan.contains_key(key) {
                overlay_tape_whole_key_into_json(target, key, incoming, changed_keys)
            } else if let Some(root) = plan.find_event(key) {
                overlay_tape_event_root_into_json(target, root, incoming, changed_keys)
            } else {
                false
            };
            if entry_changed {
                changed = true;
            }
        });
        return Ok(changed);
    }
    for key in &plan.keys {
        if let Some(incoming) = source.get(key.as_ref()) {
            if overlay_tape_whole_key_into_json(target, key, incoming, changed_keys) {
                changed = true;
            }
        }
    }
    for root in &plan.events {
        if let Some(incoming) = source.get(root.key.as_ref()) {
            if overlay_tape_event_root_into_json(target, root, incoming, changed_keys) {
                changed = true;
            }
        }
    }
    Ok(changed)
}

#[cfg(all(feature = "streaming-tape", feature = "serde-json"))]
fn overlay_full_tape_into_json(
    frozen: &mut Value,
    source: webui_state::StateObjectRef<'_>,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    let mut changed = false;
    if !frozen.is_object() {
        *frozen = Value::Object(Map::new());
        changed_keys.mark_all();
        changed = true;
    }
    let Value::Object(target) = frozen else {
        return changed;
    };
    for index in 0..source.len() {
        let Some((key, incoming)) = source.entry_at(index) else {
            continue;
        };
        let same = target
            .get(key)
            .is_some_and(|slot| StateRef::from_json_value(slot).value_equals(incoming));
        if !same {
            target.insert(key.to_owned(), incoming.to_value());
            changed_keys.record(key);
            changed = true;
        }
    }
    changed
}

#[cfg(feature = "serde-json")]
#[cold]
#[inline(never)]
fn non_object_snapshot_error() -> HandlerError {
    HandlerError::Invariant("selected continuation snapshot is not an object".to_owned())
}

#[cfg(feature = "streaming-tape")]
#[cold]
#[inline(never)]
pub(super) fn borrowed_tape_parse_error(error: webui_state::TapeError) -> HandlerError {
    HandlerError::Invariant(format!(
        "failed to materialize streaming state tape: {error}"
    ))
}
