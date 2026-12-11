// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Sparse top-level overlay over an immutable `Arc<OwnedJsonTape>`.

use std::sync::Arc;

use serde_json::Value;
use webui_state::{serde_json_preserves_order, OwnedJsonTape, StateRef};

use super::overlay_view::TapeOverlayView;
use super::SessionStateView;
use crate::hydration_reads::{FrozenEventRoot, SnapshotInput};
use crate::streaming::session::StreamingState;
use crate::streaming::vm::ContinuationStatePlan;

pub(crate) struct TapeSessionState {
    base: Arc<OwnedJsonTape>,
    overrides: Vec<TapeOverride>,
    /// Indices into `overrides` for keys absent from `base`, kept sorted when
    /// `!serde_json_preserves_order()` so iteration matches `serde_json::Map`.
    extra_keys: Vec<usize>,
}

pub(super) struct TapeOverride {
    pub(super) key: Box<str>,
    pub(super) value: OverlayValue,
}

pub(super) enum OverlayValue {
    Json(Value),
    Tape(Arc<OwnedJsonTape>),
}

impl TapeSessionState {
    pub(super) fn new(base: Arc<OwnedJsonTape>) -> Self {
        Self {
            base,
            overrides: Vec::new(),
            extra_keys: Vec::new(),
        }
    }

    pub(super) fn view(&self) -> SessionStateView<'_> {
        if self.overrides.is_empty() {
            return SessionStateView::TapeDirect(self.base.as_tape());
        }
        SessionStateView::TapeOverlay(Box::new(TapeOverlayView::new(
            self.base.as_tape(),
            &self.overrides,
            &self.extra_keys,
        )))
    }

    pub(super) fn overlay(
        &mut self,
        state: StreamingState<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> bool {
        match state {
            StreamingState::Tape(tape) => self.overlay_tape(tape, plan, route_callback),
            StreamingState::Borrowed(value) => {
                self.overlay_json(SnapshotInput::Borrowed(value), plan, route_callback)
            }
            StreamingState::Owned(mut value) => {
                self.overlay_json(SnapshotInput::Owned(&mut value), plan, route_callback)
            }
        }
    }

    fn current_matches(&self, key: &str, incoming: StateRef<'_>) -> bool {
        if let Some(entry) = self.overrides.iter().find(|e| e.key.as_ref() == key) {
            return override_matches(entry, incoming);
        }
        let base_tape = self.base.as_tape();
        base_tape
            .root()
            .as_object()
            .and_then(|obj| obj.get(key))
            .is_some_and(|current| current.json_equals(incoming))
    }

    fn current_event_unchanged(
        &self,
        root: &FrozenEventRoot,
        incoming: StateRef<'_>,
        route_callback: bool,
    ) -> bool {
        let key = root.key.as_ref();
        if let Some(entry) = self.overrides.iter().find(|e| e.key.as_ref() == key) {
            return override_event_unchanged(entry, root, incoming, route_callback);
        }
        let base_tape = self.base.as_tape();
        base_tape
            .root()
            .as_object()
            .and_then(|obj| obj.get(key))
            .is_some_and(|current| event_root_unchanged(root, incoming, current, route_callback))
    }

    fn overlay_tape(
        &mut self,
        incoming: Arc<OwnedJsonTape>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> bool {
        if incoming.as_tape().root().as_object().is_none() {
            return false;
        }
        if self.base.as_tape().root().as_object().is_none() {
            if plan.requires_full_state {
                self.base = incoming;
                self.overrides.clear();
                self.extra_keys.clear();
                return true;
            }
            return false;
        }
        if Arc::ptr_eq(&self.base, &incoming) || self.base.raw_json() == incoming.raw_json() {
            return self.revert_overrides_to_base(plan, route_callback);
        }
        if plan.requires_full_state {
            return self.overlay_full_tape(&incoming);
        }
        self.overlay_selected_tape(&incoming, plan, route_callback)
    }

    /// O(|overrides|) fast path when the caller resumes with the exact base `Arc<OwnedJsonTape>`.
    fn revert_overrides_to_base(
        &mut self,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> bool {
        if self.overrides.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut removed = false;
        let mut index = 0;
        while index < self.overrides.len() {
            match self.base_revert_action(&self.overrides[index], plan, route_callback) {
                RevertAction::Keep => index += 1,
                RevertAction::RemoveUnchanged => {
                    self.overrides.remove(index);
                    removed = true;
                }
                RevertAction::RemoveChanged => {
                    self.overrides.remove(index);
                    removed = true;
                    changed = true;
                }
            }
        }
        if removed {
            self.rebuild_extra_keys();
        }
        changed
    }

    fn base_revert_action(
        &self,
        entry: &TapeOverride,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> RevertAction {
        let base_tape = self.base.as_tape();
        let Some(base_val) = base_tape
            .root()
            .as_object()
            .and_then(|obj| obj.get(&entry.key))
        else {
            return RevertAction::Keep;
        };
        if plan.requires_full_state || plan.keys.iter().any(|k| k.as_ref() == entry.key.as_ref()) {
            return if override_matches(entry, base_val) {
                RevertAction::RemoveUnchanged
            } else {
                RevertAction::RemoveChanged
            };
        }
        if let Some(root) = plan
            .events
            .iter()
            .find(|r| r.key.as_ref() == entry.key.as_ref())
        {
            return if override_event_unchanged(entry, root, base_val, route_callback) {
                RevertAction::RemoveUnchanged
            } else {
                RevertAction::RemoveChanged
            };
        }
        RevertAction::Keep
    }

    fn overlay_full_tape(&mut self, incoming: &Arc<OwnedJsonTape>) -> bool {
        let incoming_tape = incoming.as_tape();
        let Some(incoming_obj) = incoming_tape.root().as_object() else {
            return false;
        };
        let mut changed = false;
        let mut keys_modified = false;
        for index in 0..incoming_obj.len() {
            let Some((key, incoming_val)) = incoming_obj.entry_at(index) else {
                continue;
            };
            if self.current_matches(key, incoming_val) {
                continue;
            }
            changed = true;
            keys_modified |= self.apply_tape_key(key, incoming_val, incoming);
        }
        if keys_modified {
            self.rebuild_extra_keys();
        }
        changed
    }

    fn overlay_selected_tape(
        &mut self,
        incoming: &Arc<OwnedJsonTape>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> bool {
        let incoming_tape = incoming.as_tape();
        let Some(incoming_obj) = incoming_tape.root().as_object() else {
            return false;
        };
        let mut changed = false;
        let mut keys_modified = false;
        for key in &plan.keys {
            let Some(incoming_val) = incoming_obj.get(key.as_ref()) else {
                continue;
            };
            if self.current_matches(key.as_ref(), incoming_val) {
                continue;
            }
            changed = true;
            keys_modified |= self.apply_tape_key(key.as_ref(), incoming_val, incoming);
        }
        for root in &plan.events {
            let Some(incoming_val) = incoming_obj.get(root.key.as_ref()) else {
                continue;
            };
            if self.current_event_unchanged(root, incoming_val, route_callback) {
                continue;
            }
            changed = true;
            keys_modified |= self.apply_tape_key(root.key.as_ref(), incoming_val, incoming);
        }
        if keys_modified {
            self.rebuild_extra_keys();
        }
        changed
    }

    fn apply_tape_key(
        &mut self,
        key: &str,
        incoming_val: StateRef<'_>,
        incoming: &Arc<OwnedJsonTape>,
    ) -> bool {
        let matches_base = {
            let base_tape = self.base.as_tape();
            base_tape
                .root()
                .as_object()
                .and_then(|obj| obj.get(key))
                .is_some_and(|base_val| base_val.json_equals(incoming_val))
        };
        if matches_base {
            if let Some(pos) = self.overrides.iter().position(|e| e.key.as_ref() == key) {
                self.overrides.remove(pos);
                return true;
            }
            return false;
        }
        if let Some(entry) = self.overrides.iter_mut().find(|e| e.key.as_ref() == key) {
            entry.value = OverlayValue::Tape(Arc::clone(incoming));
            return false;
        }
        self.overrides.push(TapeOverride {
            key: Box::from(key),
            value: OverlayValue::Tape(Arc::clone(incoming)),
        });
        true
    }

    fn overlay_json(
        &mut self,
        mut input: SnapshotInput<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> bool {
        if !input.value().is_object() {
            return false;
        }
        if plan.requires_full_state {
            return self.overlay_full_json(input);
        }
        let mut changed = false;
        let mut keys_modified = false;
        for key in &plan.keys {
            let Some(child) = input.reborrow().child(key.as_ref()) else {
                continue;
            };
            let incoming_ref = StateRef::from_json_value(child.value());
            if self.current_matches(key.as_ref(), incoming_ref) {
                continue;
            }
            changed = true;
            keys_modified |= self.apply_json_key(key.as_ref(), child.into_owned());
        }
        for root in &plan.events {
            let Some(child) = input.reborrow().child(root.key.as_ref()) else {
                continue;
            };
            let incoming_ref = StateRef::from_json_value(child.value());
            if self.current_event_unchanged(root, incoming_ref, route_callback) {
                continue;
            }
            changed = true;
            let value = if route_callback || root.is_whole() {
                child.into_owned()
            } else {
                root.snapshot(child)
            };
            keys_modified |= self.apply_json_key(root.key.as_ref(), value);
        }
        if keys_modified {
            self.rebuild_extra_keys();
        }
        changed
    }

    fn overlay_full_json(&mut self, input: SnapshotInput<'_>) -> bool {
        let mut changed = false;
        let mut keys_modified = false;
        match input {
            SnapshotInput::Borrowed(Value::Object(source)) => {
                for (key, value) in source {
                    let incoming_ref = StateRef::from_json_value(value);
                    if self.current_matches(key, incoming_ref) {
                        continue;
                    }
                    changed = true;
                    keys_modified |= self.apply_json_key(key, value.clone());
                }
            }
            SnapshotInput::Owned(Value::Object(source)) => {
                for (key, value) in std::mem::take(source) {
                    let incoming_ref = StateRef::from_json_value(&value);
                    if self.current_matches(&key, incoming_ref) {
                        continue;
                    }
                    changed = true;
                    keys_modified |= self.apply_json_key(&key, value);
                }
            }
            _ => return false,
        }
        if keys_modified {
            self.rebuild_extra_keys();
        }
        changed
    }

    fn apply_json_key(&mut self, key: &str, value: Value) -> bool {
        let matches_base = {
            let incoming_ref = StateRef::from_json_value(&value);
            let base_tape = self.base.as_tape();
            base_tape
                .root()
                .as_object()
                .and_then(|obj| obj.get(key))
                .is_some_and(|base_val| base_val.json_equals(incoming_ref))
        };
        if matches_base {
            if let Some(pos) = self.overrides.iter().position(|e| e.key.as_ref() == key) {
                self.overrides.remove(pos);
                return true;
            }
            return false;
        }
        if let Some(entry) = self.overrides.iter_mut().find(|e| e.key.as_ref() == key) {
            entry.value = OverlayValue::Json(value);
            return false;
        }
        self.overrides.push(TapeOverride {
            key: Box::from(key),
            value: OverlayValue::Json(value),
        });
        true
    }

    fn rebuild_extra_keys(&mut self) {
        self.extra_keys.clear();
        let base_tape = self.base.as_tape();
        let base_obj = base_tape.root().as_object();
        for (index, entry) in self.overrides.iter().enumerate() {
            if !base_obj.is_some_and(|obj| obj.contains_key(&entry.key)) {
                self.extra_keys.push(index);
            }
        }
        if !serde_json_preserves_order() && self.extra_keys.len() > 1 {
            let overrides = &self.overrides;
            self.extra_keys
                .sort_unstable_by(|&a, &b| overrides[a].key.cmp(&overrides[b].key));
        }
    }
}

enum RevertAction {
    Keep,
    RemoveUnchanged,
    RemoveChanged,
}

#[inline]
fn override_matches(entry: &TapeOverride, target: StateRef<'_>) -> bool {
    match &entry.value {
        OverlayValue::Json(value) => StateRef::from_json_value(value).json_equals(target),
        OverlayValue::Tape(tape) => {
            let view = tape.as_tape();
            view.root()
                .as_object()
                .and_then(|obj| obj.get(&entry.key))
                .is_some_and(|current| current.json_equals(target))
        }
    }
}

#[inline]
fn override_event_unchanged(
    entry: &TapeOverride,
    root: &FrozenEventRoot,
    incoming: StateRef<'_>,
    route_callback: bool,
) -> bool {
    match &entry.value {
        OverlayValue::Json(value) => event_root_unchanged(
            root,
            incoming,
            StateRef::from_json_value(value),
            route_callback,
        ),
        OverlayValue::Tape(tape) => {
            let view = tape.as_tape();
            view.root()
                .as_object()
                .and_then(|obj| obj.get(&entry.key))
                .is_some_and(|current| {
                    event_root_unchanged(root, incoming, current, route_callback)
                })
        }
    }
}

#[inline]
pub(super) fn event_root_unchanged(
    root: &FrozenEventRoot,
    incoming: StateRef<'_>,
    current: StateRef<'_>,
    route_callback: bool,
) -> bool {
    if route_callback || root.is_whole() {
        incoming.json_equals(current)
    } else {
        root.unchanged_state_ref(incoming, current)
    }
}
