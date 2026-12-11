// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Sparse top-level overlay over an immutable `Arc<OwnedJsonTape>`.

use std::sync::{Arc, Weak};

use serde_json::Value;
use webui_state::{serde_json_preserves_order, JsonTape, OwnedJsonTape, StateObjectRef, StateRef};

use super::overlay_view::TapeOverlayView;
use super::project::{classify_tape_projection, project_tape_to_owned, TapeProjectionPlan};
use super::SessionStateView;
use crate::hydration_reads::{FrozenEventRoot, SnapshotInput};
use crate::streaming::session::SessionStateInput;
use crate::streaming::vm::ContinuationStatePlan;
use crate::{HandlerError, Result};

/// Minimum raw JSON byte length for storing a single overridden key as its own
/// standalone `OwnedJsonTape` rather than materializing a `serde_json::Value`.
const STANDALONE_VALUE_TAPE_MIN_BYTES: usize = 2048;

pub(crate) struct TapeSessionState {
    base: Arc<OwnedJsonTape>,
    /// Non-owning identity of the unprojected source tape from which `base` was
    /// projected, enabling O(1) reuse when the caller passes the same prepared
    /// `Arc` again without keeping unprojected buffers alive once dropped.
    base_source: Option<Weak<OwnedJsonTape>>,
    /// When `Some`, `base` retains a root object with tiny unprojected slack
    /// (`<= 4 KiB` and `<= 20%` of retained bytes) and ONLY these sorted keys
    /// are visible from `base`.
    base_allowed_keys: Option<Box<[Box<str>]>>,
    overrides: Vec<TapeOverride>,
    /// Indices into `overrides` for keys absent from the visible `base`, kept
    /// sorted when `!serde_json_preserves_order()` so iteration matches
    /// `serde_json::Map`.
    extra_keys: Vec<usize>,
}

pub(super) struct TapeOverride {
    pub(super) key: Box<str>,
    pub(super) value: OverlayValue,
}

pub(super) enum OverlayValue {
    Json(Value),
    /// Single-key incoming tape whose sole root member is `TapeOverride::key`.
    SingleKeyTape(Arc<OwnedJsonTape>),
    /// Standalone tape whose root is the overridden value itself (pins no sibling keys).
    ValueTape(OwnedJsonTape),
}

impl TapeSessionState {
    pub(super) fn new(base: Arc<OwnedJsonTape>) -> Self {
        Self {
            base,
            base_source: None,
            base_allowed_keys: None,
            overrides: Vec::new(),
            extra_keys: Vec::new(),
        }
    }

    pub(super) fn with_allowed_keys(
        base: Arc<OwnedJsonTape>,
        allowed_keys: Box<[Box<str>]>,
    ) -> Self {
        Self {
            base,
            base_source: None,
            base_allowed_keys: Some(allowed_keys),
            overrides: Vec::new(),
            extra_keys: Vec::new(),
        }
    }

    pub(super) fn with_source(base: Arc<OwnedJsonTape>, source: Weak<OwnedJsonTape>) -> Self {
        Self {
            base,
            base_source: Some(source),
            base_allowed_keys: None,
            overrides: Vec::new(),
            extra_keys: Vec::new(),
        }
    }

    #[inline]
    fn base_allows_key(&self, key: &str) -> bool {
        match self.base_allowed_keys.as_deref() {
            None => true,
            Some(allowed) => allowed.binary_search_by(|k| k.as_ref().cmp(key)).is_ok(),
        }
    }

    #[inline]
    fn base_get<'a>(&self, base_tape: &'a JsonTape<'a>, key: &str) -> Option<StateRef<'a>> {
        if !self.base_allows_key(key) {
            return None;
        }
        base_tape.root().as_object().and_then(|obj| obj.get(key))
    }

    #[inline]
    fn base_contains_visible_key(&self, base_obj: Option<StateObjectRef<'_>>, key: &str) -> bool {
        match self.base_allowed_keys.as_deref() {
            Some(allowed) => allowed.binary_search_by(|k| k.as_ref().cmp(key)).is_ok(),
            None => base_obj.is_some_and(|obj| obj.contains_key(key)),
        }
    }

    fn matches_source_arc(&mut self, incoming: &Arc<OwnedJsonTape>) -> bool {
        let Some(weak) = self.base_source.as_ref() else {
            return false;
        };
        if std::ptr::eq(weak.as_ptr(), Arc::as_ptr(incoming)) {
            return true;
        }
        if weak.strong_count() == 0 {
            self.base_source = None;
        }
        false
    }

    pub(super) fn base_is_non_object(&self) -> bool {
        self.base.as_tape().root().as_object().is_none()
    }

    pub(super) fn retained_base_tape(&self) -> &Arc<OwnedJsonTape> {
        &self.base
    }

    pub(super) fn view(&self) -> SessionStateView<'_> {
        if self.overrides.is_empty() && self.base_allowed_keys.is_none() {
            return SessionStateView::TapeDirect(self.base.as_tape());
        }
        SessionStateView::TapeOverlay(Box::new(TapeOverlayView::new(
            self.base.as_tape(),
            self.base_allowed_keys.as_deref(),
            &self.overrides,
            &self.extra_keys,
        )))
    }

    pub(super) fn overlay(
        &mut self,
        state: SessionStateInput<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> Result<bool> {
        match state {
            SessionStateInput::Tape(tape) => self.overlay_tape(tape, plan, route_callback),
            SessionStateInput::BorrowedTape(tape) => {
                self.overlay_borrowed_tape(tape, plan, route_callback)
            }
            SessionStateInput::Borrowed(value) => {
                Ok(self.overlay_json(SnapshotInput::Borrowed(value), plan, route_callback))
            }
            SessionStateInput::Owned(mut value) => {
                Ok(self.overlay_json(SnapshotInput::Owned(&mut value), plan, route_callback))
            }
        }
    }

    fn current_matches(&self, key: &str, incoming: StateRef<'_>) -> bool {
        if let Some(entry) = self.overrides.iter().find(|e| e.key.as_ref() == key) {
            return override_matches(entry, incoming);
        }
        let base_tape = self.base.as_tape();
        self.base_get(&base_tape, key)
            .is_some_and(|current| current.value_equals(incoming))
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
        self.base_get(&base_tape, key)
            .is_some_and(|current| event_root_unchanged(root, incoming, current, route_callback))
    }

    fn overlay_tape(
        &mut self,
        incoming: Arc<OwnedJsonTape>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> Result<bool> {
        if incoming.as_tape().root().as_object().is_none() {
            return Ok(false);
        }
        if Arc::ptr_eq(&self.base, &incoming)
            || self.matches_source_arc(&incoming)
            || self.base.raw_json() == incoming.raw_json()
        {
            return Ok(self.revert_overrides_to_base(plan, route_callback));
        }
        if plan.requires_full_state {
            return Ok(self.overlay_full_tape_arc(&incoming));
        }
        self.overlay_selected_tape_arc(&incoming, plan, route_callback)
    }

    fn overlay_borrowed_tape(
        &mut self,
        incoming: JsonTape<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> Result<bool> {
        let Some(incoming_obj) = incoming.root().as_object() else {
            return Ok(false);
        };
        if self.base.raw_json() == incoming.raw_json() {
            return Ok(self.revert_overrides_to_base(plan, route_callback));
        }
        if plan.requires_full_state {
            return self.overlay_full_borrowed_tape(incoming, incoming_obj);
        }
        self.overlay_selected_borrowed_tape(incoming_obj, plan, route_callback)
    }

    /// O(|overrides|) fast path when the caller resumes with the exact base tape.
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
        let Some(base_val) = self.base_get(&base_tape, &entry.key) else {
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

    /// Returns `true` when replacing `self.base` with `incoming_obj` preserves all
    /// visible base keys and key iteration order without losing omitted extra keys.
    fn can_rebase_onto(&self, incoming_obj: StateObjectRef<'_>) -> bool {
        if let Some(allowed) = self.base_allowed_keys.as_deref() {
            return allowed
                .iter()
                .all(|key| incoming_obj.contains_key(key.as_ref()));
        }
        let base_tape = self.base.as_tape();
        let Some(base_obj) = base_tape.root().as_object() else {
            return false;
        };
        if incoming_obj.len() < base_obj.len() {
            return false;
        }
        if serde_json_preserves_order() {
            if !self.extra_keys.is_empty() {
                return false;
            }
            for index in 0..base_obj.len() {
                let Some((base_key, _)) = base_obj.entry_at(index) else {
                    return false;
                };
                let Some((incoming_key, _)) = incoming_obj.entry_at(index) else {
                    return false;
                };
                if base_key != incoming_key {
                    return false;
                }
            }
            return true;
        }
        for index in 0..base_obj.len() {
            let Some((base_key, _)) = base_obj.entry_at(index) else {
                return false;
            };
            if !incoming_obj.contains_key(base_key) {
                return false;
            }
        }
        true
    }

    fn rebase_onto_arc(
        &mut self,
        incoming: &Arc<OwnedJsonTape>,
        incoming_obj: StateObjectRef<'_>,
        allowed_keys: Option<Box<[Box<str>]>>,
    ) {
        self.overrides.retain(|entry| {
            let in_new_base = match allowed_keys.as_deref() {
                None => incoming_obj.contains_key(entry.key.as_ref()),
                Some(allowed) => allowed
                    .binary_search_by(|k| k.as_ref().cmp(entry.key.as_ref()))
                    .is_ok(),
            };
            !in_new_base
        });
        self.base = Arc::clone(incoming);
        self.base_source = None;
        self.base_allowed_keys = allowed_keys;
        self.rebuild_extra_keys();
    }

    fn overlay_full_tape_arc(&mut self, incoming: &Arc<OwnedJsonTape>) -> bool {
        let incoming_tape = incoming.as_tape();
        let Some(incoming_obj) = incoming_tape.root().as_object() else {
            return false;
        };
        if self.can_rebase_onto(incoming_obj) {
            let mut changed = false;
            for index in 0..incoming_obj.len() {
                let Some((key, incoming_val)) = incoming_obj.entry_at(index) else {
                    continue;
                };
                if !self.current_matches(key, incoming_val) {
                    changed = true;
                    break;
                }
            }
            if changed || !self.overrides.is_empty() {
                self.rebase_onto_arc(incoming, incoming_obj, None);
            }
            return changed;
        }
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
            keys_modified |= self.apply_tape_key(key, incoming_val, incoming_obj, Some(incoming));
        }
        if keys_modified {
            self.rebuild_extra_keys();
        }
        changed
    }

    fn overlay_full_borrowed_tape(
        &mut self,
        incoming: JsonTape<'_>,
        incoming_obj: StateObjectRef<'_>,
    ) -> Result<bool> {
        let mut changed = false;
        let mut changed_raw_bytes = 0usize;
        for index in 0..incoming_obj.len() {
            let Some((key, incoming_val)) = incoming_obj.entry_at(index) else {
                continue;
            };
            if !self.current_matches(key, incoming_val) {
                changed = true;
                changed_raw_bytes = changed_raw_bytes
                    .saturating_add(incoming_obj.get_raw_json(key).map_or(0, str::len));
            }
        }
        if !changed {
            return Ok(false);
        }
        if self.can_rebase_onto(incoming_obj)
            && should_rebase_borrowed(self.base.raw_json().len(), changed_raw_bytes)
        {
            let new_base =
                Arc::new(OwnedJsonTape::parse_str(incoming.raw_json()).map_err(rebase_tape_error)?);
            self.rebase_onto_arc(&new_base, incoming_obj, None);
            return Ok(true);
        }
        let mut keys_modified = false;
        for index in 0..incoming_obj.len() {
            let Some((key, incoming_val)) = incoming_obj.entry_at(index) else {
                continue;
            };
            if self.current_matches(key, incoming_val) {
                continue;
            }
            keys_modified |= self.apply_tape_key(key, incoming_val, incoming_obj, None);
        }
        if keys_modified {
            self.rebuild_extra_keys();
        }
        Ok(true)
    }

    fn overlay_selected_tape_arc(
        &mut self,
        incoming: &Arc<OwnedJsonTape>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> Result<bool> {
        let incoming_tape = incoming.as_tape();
        let Some(incoming_obj) = incoming_tape.root().as_object() else {
            return Ok(false);
        };
        let (changed, changed_raw_bytes) =
            self.selected_tape_diff_bytes(incoming_obj, plan, route_callback);
        let projection = classify_tape_projection(
            incoming_obj,
            incoming.raw_json().len(),
            plan,
            route_callback,
        );
        if self.can_rebase_onto(incoming_obj) {
            match projection {
                TapeProjectionPlan::Exact => {
                    if changed || !self.overrides.is_empty() {
                        self.rebase_onto_arc(incoming, incoming_obj, None);
                    }
                    return Ok(changed);
                }
                TapeProjectionPlan::Filtered { allowed_keys } => {
                    if changed || !self.overrides.is_empty() {
                        self.rebase_onto_arc(incoming, incoming_obj, Some(allowed_keys));
                    }
                    return Ok(changed);
                }
                TapeProjectionPlan::Materialize => {}
            }
        }
        if !changed {
            return Ok(false);
        }
        if should_rebase_borrowed(self.base.raw_json().len(), changed_raw_bytes)
            && self.can_rebase_onto(incoming_obj)
        {
            if let Some(projected) = project_tape_to_owned(incoming_obj, plan, route_callback)? {
                let projected_tape = projected.as_tape();
                if let Some(projected_obj) = projected_tape.root().as_object() {
                    if self.can_rebase_onto(projected_obj) {
                        self.rebase_onto_arc(&projected, projected_obj, None);
                        self.base_source = Some(Arc::downgrade(incoming));
                        return Ok(true);
                    }
                }
            }
        }
        Ok(self.apply_selected_tape_changes(incoming_obj, Some(incoming), plan, route_callback))
    }

    fn overlay_selected_borrowed_tape(
        &mut self,
        incoming_obj: StateObjectRef<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> Result<bool> {
        let (changed, changed_raw_bytes) =
            self.selected_tape_diff_bytes(incoming_obj, plan, route_callback);
        if !changed {
            return Ok(false);
        }
        if should_rebase_borrowed(self.base.raw_json().len(), changed_raw_bytes)
            && self.can_rebase_onto(incoming_obj)
        {
            if let Some(projected) = project_tape_to_owned(incoming_obj, plan, route_callback)? {
                let projected_tape = projected.as_tape();
                if let Some(projected_obj) = projected_tape.root().as_object() {
                    if self.can_rebase_onto(projected_obj) {
                        self.rebase_onto_arc(&projected, projected_obj, None);
                        return Ok(true);
                    }
                }
            }
        }
        Ok(self.apply_selected_tape_changes(incoming_obj, None, plan, route_callback))
    }

    fn selected_tape_diff_bytes(
        &self,
        incoming_obj: StateObjectRef<'_>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> (bool, usize) {
        let mut changed = false;
        let mut changed_raw_bytes = 0usize;
        for key in &plan.keys {
            let Some(incoming_val) = incoming_obj.get(key.as_ref()) else {
                continue;
            };
            if !self.current_matches(key.as_ref(), incoming_val) {
                changed = true;
                changed_raw_bytes = changed_raw_bytes
                    .saturating_add(incoming_obj.get_raw_json(key.as_ref()).map_or(0, str::len));
            }
        }
        for root in &plan.events {
            let Some(incoming_val) = incoming_obj.get(root.key.as_ref()) else {
                continue;
            };
            if !self.current_event_unchanged(root, incoming_val, route_callback) {
                changed = true;
                if route_callback || root.is_whole() {
                    changed_raw_bytes = changed_raw_bytes.saturating_add(
                        incoming_obj
                            .get_raw_json(root.key.as_ref())
                            .map_or(0, str::len),
                    );
                }
            }
        }
        (changed, changed_raw_bytes)
    }

    fn apply_selected_tape_changes(
        &mut self,
        incoming_obj: StateObjectRef<'_>,
        incoming_arc: Option<&Arc<OwnedJsonTape>>,
        plan: &ContinuationStatePlan,
        route_callback: bool,
    ) -> bool {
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
            keys_modified |=
                self.apply_tape_key(key.as_ref(), incoming_val, incoming_obj, incoming_arc);
        }
        for root in &plan.events {
            let Some(incoming_val) = incoming_obj.get(root.key.as_ref()) else {
                continue;
            };
            if self.current_event_unchanged(root, incoming_val, route_callback) {
                continue;
            }
            changed = true;
            if route_callback || root.is_whole() {
                keys_modified |= self.apply_tape_key(
                    root.key.as_ref(),
                    incoming_val,
                    incoming_obj,
                    incoming_arc,
                );
            } else {
                let projected = root.snapshot_state_ref(incoming_val);
                keys_modified |= self.apply_json_key(root.key.as_ref(), projected);
            }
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
        incoming_obj: StateObjectRef<'_>,
        incoming_arc: Option<&Arc<OwnedJsonTape>>,
    ) -> bool {
        let matches_base = {
            let base_tape = self.base.as_tape();
            self.base_get(&base_tape, key)
                .is_some_and(|base_val| base_val.value_equals(incoming_val))
        };
        if matches_base {
            if let Some(pos) = self.overrides.iter().position(|e| e.key.as_ref() == key) {
                self.overrides.remove(pos);
                return true;
            }
            return false;
        }
        let value = build_standalone_overlay_value(key, incoming_val, incoming_obj, incoming_arc);
        if let Some(entry) = self.overrides.iter_mut().find(|e| e.key.as_ref() == key) {
            entry.value = value;
            return false;
        }
        self.overrides.push(TapeOverride {
            key: Box::from(key),
            value,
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
            self.base_get(&base_tape, key)
                .is_some_and(|base_val| base_val.value_equals(incoming_ref))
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
            if !self.base_contains_visible_key(base_obj, &entry.key) {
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

/// Build an override value that never retains unrelated sibling keys from `incoming_obj`.
fn build_standalone_overlay_value(
    key: &str,
    incoming_val: StateRef<'_>,
    incoming_obj: StateObjectRef<'_>,
    incoming_arc: Option<&Arc<OwnedJsonTape>>,
) -> OverlayValue {
    if let Some(arc) = incoming_arc {
        if incoming_obj.len() == 1 {
            return OverlayValue::SingleKeyTape(Arc::clone(arc));
        }
    }
    if let Some(raw) = incoming_obj.get_raw_json(key) {
        if raw.len() > STANDALONE_VALUE_TAPE_MIN_BYTES {
            if let Ok(value_tape) = OwnedJsonTape::parse_str(raw) {
                return OverlayValue::ValueTape(value_tape);
            }
        }
    }
    OverlayValue::Json(incoming_val.to_value())
}

#[inline]
fn should_rebase_borrowed(base_bytes: usize, changed_raw_bytes: usize) -> bool {
    base_bytes > STANDALONE_VALUE_TAPE_MIN_BYTES && changed_raw_bytes >= base_bytes / 2
}

#[cold]
#[inline(never)]
fn rebase_tape_error(error: webui_state::TapeError) -> HandlerError {
    HandlerError::Invariant(format!("failed to rebase streaming state tape: {error}"))
}

enum RevertAction {
    Keep,
    RemoveUnchanged,
    RemoveChanged,
}

#[inline]
fn override_matches(entry: &TapeOverride, target: StateRef<'_>) -> bool {
    match &entry.value {
        OverlayValue::Json(value) => StateRef::from_json_value(value).value_equals(target),
        OverlayValue::SingleKeyTape(tape) => {
            let view = tape.as_tape();
            view.root()
                .as_object()
                .and_then(|obj| obj.get(&entry.key))
                .is_some_and(|current| current.value_equals(target))
        }
        OverlayValue::ValueTape(tape) => tape.as_tape().root().value_equals(target),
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
        OverlayValue::SingleKeyTape(tape) => {
            let view = tape.as_tape();
            view.root()
                .as_object()
                .and_then(|obj| obj.get(&entry.key))
                .is_some_and(|current| {
                    event_root_unchanged(root, incoming, current, route_callback)
                })
        }
        OverlayValue::ValueTape(tape) => {
            event_root_unchanged(root, incoming, tape.as_tape().root(), route_callback)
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
        incoming.value_equals(current)
    } else {
        root.unchanged_state_ref(incoming, current)
    }
}
