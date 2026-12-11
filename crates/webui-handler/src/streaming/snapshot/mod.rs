// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Retained continuation snapshot supporting `serde_json::Value` and immutable `OwnedJsonTape`.

#[cfg(feature = "streaming-tape")]
mod overlay;
#[cfg(feature = "streaming-tape")]
mod overlay_view;
#[cfg(all(test, feature = "streaming-tape"))]
mod tests;

use serde_json::{Map, Value};
use webui_state::StateRef;
#[cfg(feature = "streaming-tape")]
use webui_state::{JsonTape, OwnedJsonTape};

#[cfg(feature = "streaming-tape")]
use self::overlay::{event_root_unchanged, TapeSessionState};
#[cfg(feature = "streaming-tape")]
use self::overlay_view::TapeOverlayView;
use super::session::StreamingState;
use super::state::{overlay_full_state, overlay_full_state_owned, overlay_selected_state};
use super::vm::ContinuationStatePlan;
use crate::hydration_reads::SnapshotInput;
use crate::{HandlerError, Result};

/// Retained top-level state for a progressive streaming session.
///
/// Existing Rust callers supplying `Value` / `&Value` stay on [`Self::Json`].
/// Callers supplying an immutable [`OwnedJsonTape`] retain the tape by `Arc`
/// without cloning its subtrees and record only changed top-level keys in a
/// sparse overlay.
pub(crate) enum SessionState {
    Json(Value),
    #[cfg(feature = "streaming-tape")]
    Tape(TapeSessionState),
}

impl SessionState {
    pub(crate) fn empty() -> Self {
        Self::Json(Value::Object(Map::new()))
    }

    pub(crate) fn view(&self) -> SessionStateView<'_> {
        match self {
            Self::Json(value) => SessionStateView::Json(value),
            #[cfg(feature = "streaming-tape")]
            Self::Tape(tape_state) => tape_state.view(),
        }
    }

    #[cfg(test)]
    #[allow(clippy::panic)]
    pub(crate) fn as_json(&self) -> &Value {
        match self {
            Self::Json(value) => value,
            #[cfg(feature = "streaming-tape")]
            Self::Tape(_) => panic!("expected Json session state in test"),
        }
    }

    pub(crate) fn init(
        &mut self,
        state: StreamingState<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> Result<()> {
        match state {
            #[cfg(feature = "streaming-tape")]
            StreamingState::Tape(tape) => {
                let is_object = tape.as_tape().root().as_object().is_some();
                if plan.requires_full_state || is_object {
                    *self = Self::Tape(TapeSessionState::new(tape));
                } else {
                    *self = Self::empty();
                }
                Ok(())
            }
            StreamingState::Borrowed(value) => {
                if plan.requires_full_state {
                    *self = Self::Json(value.clone());
                    Ok(())
                } else {
                    let mut frozen = Value::Object(Map::new());
                    overlay_selected_json(
                        &mut frozen,
                        SnapshotInput::Borrowed(value),
                        plan,
                        route_callback,
                    )?;
                    *self = Self::Json(frozen);
                    Ok(())
                }
            }
            StreamingState::Owned(mut value) => {
                if plan.requires_full_state {
                    *self = Self::Json(value);
                    Ok(())
                } else {
                    let mut frozen = Value::Object(Map::new());
                    overlay_selected_json(
                        &mut frozen,
                        SnapshotInput::Owned(&mut value),
                        plan,
                        route_callback,
                    )?;
                    *self = Self::Json(frozen);
                    Ok(())
                }
            }
        }
    }

    pub(crate) fn overlay(
        &mut self,
        state: StreamingState<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> Result<bool> {
        match self {
            #[cfg(feature = "streaming-tape")]
            Self::Tape(tape_state) => Ok(tape_state.overlay(state, plan, route_callback)),
            Self::Json(frozen) => overlay_into_json(frozen, state, plan, route_callback),
        }
    }
}

fn overlay_into_json(
    frozen: &mut Value,
    state: StreamingState<'_>,
    plan: &ContinuationStatePlan,
    route_callback: bool,
) -> Result<bool> {
    match state {
        StreamingState::Borrowed(value) => {
            if plan.requires_full_state {
                Ok(overlay_full_state(frozen, value))
            } else {
                overlay_selected_json(frozen, SnapshotInput::Borrowed(value), plan, route_callback)
            }
        }
        StreamingState::Owned(mut value) => {
            if plan.requires_full_state {
                Ok(overlay_full_state_owned(frozen, value))
            } else {
                overlay_selected_json(
                    frozen,
                    SnapshotInput::Owned(&mut value),
                    plan,
                    route_callback,
                )
            }
        }
        #[cfg(feature = "streaming-tape")]
        StreamingState::Tape(tape) => overlay_tape_into_json(frozen, &tape, plan, route_callback),
    }
}

fn overlay_selected_json(
    frozen: &mut Value,
    source: SnapshotInput<'_>,
    plan: &ContinuationStatePlan,
    route_callback: bool,
) -> Result<bool> {
    let target = frozen
        .as_object_mut()
        .ok_or_else(non_object_snapshot_error)?;
    Ok(overlay_selected_state(target, source, plan, route_callback))
}

/// Compact borrowed view of [`SessionState`] for a single streaming step.
///
/// The uncommon overlay variant is boxed so the common `Json` and `TapeDirect`
/// paths keep `run_step`'s stack frame small and allocation-free.
pub(crate) enum SessionStateView<'a> {
    Json(&'a Value),
    #[cfg(feature = "streaming-tape")]
    TapeDirect(JsonTape<'a>),
    #[cfg(feature = "streaming-tape")]
    TapeOverlay(Box<TapeOverlayView<'a>>),
}

impl SessionStateView<'_> {
    #[inline]
    pub(crate) fn as_state_ref(&self) -> StateRef<'_> {
        match self {
            Self::Json(value) => StateRef::from_json_value(value),
            #[cfg(feature = "streaming-tape")]
            Self::TapeDirect(tape) => tape.root(),
            #[cfg(feature = "streaming-tape")]
            Self::TapeOverlay(overlay) => StateRef::from_object(overlay.as_ref()),
        }
    }

    #[inline]
    pub(crate) fn as_json_value(&self) -> Option<&Value> {
        match self {
            Self::Json(value) => Some(value),
            #[cfg(feature = "streaming-tape")]
            Self::TapeDirect(_) | Self::TapeOverlay(_) => None,
        }
    }
}

#[cfg(feature = "streaming-tape")]
fn overlay_tape_into_json(
    frozen: &mut Value,
    tape: &OwnedJsonTape,
    plan: &ContinuationStatePlan,
    route_callback: bool,
) -> Result<bool> {
    let tape_view = tape.as_tape();
    let Some(source) = tape_view.root().as_object() else {
        return Ok(false);
    };
    if plan.requires_full_state {
        return Ok(overlay_full_tape_into_json(frozen, source));
    }
    let target = frozen
        .as_object_mut()
        .ok_or_else(non_object_snapshot_error)?;
    let mut changed = false;
    for key in &plan.keys {
        let Some(incoming) = source.get(key.as_ref()) else {
            continue;
        };
        let same = target
            .get(key.as_ref())
            .is_some_and(|slot| StateRef::from_json_value(slot).json_equals(incoming));
        if !same {
            target.insert(key.to_string(), incoming.to_value());
            changed = true;
        }
    }
    for root in &plan.events {
        let Some(incoming) = source.get(root.key.as_ref()) else {
            continue;
        };
        let same = target.get(root.key.as_ref()).is_some_and(|slot| {
            event_root_unchanged(
                root,
                incoming,
                StateRef::from_json_value(slot),
                route_callback,
            )
        });
        if !same {
            let mut materialized = incoming.to_value();
            let projected = if route_callback || root.is_whole() {
                materialized
            } else {
                root.snapshot(SnapshotInput::Owned(&mut materialized))
            };
            target.insert(root.key.to_string(), projected);
            changed = true;
        }
    }
    Ok(changed)
}

#[cfg(feature = "streaming-tape")]
fn overlay_full_tape_into_json(
    frozen: &mut Value,
    source: webui_state::StateObjectRef<'_>,
) -> bool {
    let mut changed = false;
    if !frozen.is_object() {
        *frozen = Value::Object(Map::new());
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
            .is_some_and(|slot| StateRef::from_json_value(slot).json_equals(incoming));
        if !same {
            target.insert(key.to_owned(), incoming.to_value());
            changed = true;
        }
    }
    changed
}

#[cold]
#[inline(never)]
fn non_object_snapshot_error() -> HandlerError {
    HandlerError::Invariant("selected continuation snapshot is not an object".to_owned())
}
