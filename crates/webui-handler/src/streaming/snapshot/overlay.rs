// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Sparse top-level overlay over an immutable `Arc<OwnedJsonTape>`.

use std::sync::{Arc, Weak};

#[cfg(feature = "serde-json")]
use serde_json::Value;
use webui_state::{
    serde_json_preserves_order, JsonTape, OwnedJsonTape, OwnedValue, StateObjectRef, StateRef,
    StateSource,
};

use super::overlay_view::TapeOverlayView;
use super::project::{classify_tape_projection, project_tape_to_owned, TapeProjectionPlan};
use super::SessionStateView;
use crate::hydration_reads::FrozenEventRoot;
#[cfg(feature = "serde-json")]
use crate::hydration_reads::SnapshotInput;
use crate::streaming::session::SessionStateInput;
use crate::streaming::state_ref::ChangedStateKeys;
use crate::streaming::vm::ContinuationStatePlan;
use crate::{HandlerError, Result};

/// Minimum raw JSON byte length for storing a single overridden key as its own
/// standalone `OwnedJsonTape` rather than materializing a `serde_json::Value`.
const STANDALONE_VALUE_TAPE_MIN_BYTES: usize = 2048;

/// Maximum override count searched linearly before building a sorted index.
const LINEAR_OVERRIDE_MAX: usize = 16;

pub(super) struct BaseFilter {
    pub(super) plan: Arc<ContinuationStatePlan>,
    pub(super) visible_len: usize,
}

pub(crate) struct TapeSessionState {
    pub(super) base: Arc<OwnedJsonTape>,
    /// Non-owning identity of the unprojected source tape from which `base` was
    /// projected, enabling O(1) reuse when the caller passes the same prepared
    /// `Arc` again without keeping unprojected buffers alive once dropped.
    base_source: Option<Weak<OwnedJsonTape>>,
    /// When `Some`, `base` retains a root object with bounded unprojected slack
    /// (`<= 64 KiB` and `<= 20%` of retained bytes) and ONLY keys permitted by
    /// `plan.allows_whole_key()` are visible from `base`.
    pub(super) base_filter: Option<BaseFilter>,
    pub(super) overrides: Vec<TapeOverride>,
    /// Lazy sorted index of `overrides` positions populated once
    /// `overrides.len() > LINEAR_OVERRIDE_MAX` so wide-object overlays stay
    /// O(log N) per lookup without cloning keys or pulling in `HashMap<Box<str>, usize>`.
    pub(super) override_index: Option<Vec<usize>>,
    /// Indices into `overrides` for keys absent from the visible `base`, kept
    /// sorted when `!serde_json_preserves_order()` so iteration matches
    /// `serde_json::Map`.
    pub(super) extra_keys: Vec<usize>,
}

pub(super) struct TapeOverride {
    pub(super) key: Box<str>,
    /// `None` is a transient tombstone set during a multi-key overlay pass so
    /// reverting an override back to `base` stays O(1) and compacts in one
    /// linear `retain` pass before any view is observed.
    pub(super) value: Option<OverlayValue>,
}

impl TapeOverride {
    #[inline]
    pub(super) fn as_state_ref(&self) -> Option<StateRef<'_>> {
        match self.value.as_ref()? {
            OverlayValue::Owned(value) => Some(value.as_state_ref()),
            OverlayValue::SingleKeyTape(tape) => {
                tape.root().as_object().and_then(|obj| obj.get(&self.key))
            }
            OverlayValue::ValueTape(tape) => Some(tape.root()),
        }
    }

    #[inline]
    pub(super) fn as_state_ref_with_raw(&self) -> Option<(StateRef<'_>, Option<&str>)> {
        match self.value.as_ref()? {
            OverlayValue::Owned(value) => Some((value.as_state_ref(), None)),
            OverlayValue::SingleKeyTape(tape) => tape
                .root()
                .as_object()
                .and_then(|obj| obj.get_with_raw(&self.key)),
            OverlayValue::ValueTape(tape) => Some((tape.root(), tape.root_compact_raw_json())),
        }
    }
}

pub(super) enum OverlayValue {
    Owned(OwnedValue),
    /// Single-key incoming tape whose sole root member is `TapeOverride::key`.
    SingleKeyTape(Arc<OwnedJsonTape>),
    /// Standalone tape whose root is the overridden value itself (pins no sibling keys).
    ValueTape(OwnedJsonTape),
}

#[derive(Default)]
struct OverrideBatch {
    added: bool,
    removed: bool,
}

#[derive(Clone, Copy)]
struct TapeDiffEntry<'a> {
    object: StateObjectRef<'a>,
    compact_raw: Option<&'a str>,
    value: StateRef<'a>,
}

#[derive(Clone, Copy)]
struct TapeKeySource<'a> {
    value: StateRef<'a>,
    object: StateObjectRef<'a>,
    tape: Option<&'a Arc<OwnedJsonTape>>,
}

impl TapeSessionState {
    pub(super) fn new(base: Arc<OwnedJsonTape>) -> Self {
        Self {
            base,
            base_source: None,
            base_filter: None,
            overrides: Vec::new(),
            override_index: None,
            extra_keys: Vec::new(),
        }
    }

    pub(super) fn with_plan_filter(
        base: Arc<OwnedJsonTape>,
        plan: Arc<ContinuationStatePlan>,
        visible_len: usize,
    ) -> Self {
        Self {
            base,
            base_source: None,
            base_filter: Some(BaseFilter { plan, visible_len }),
            overrides: Vec::new(),
            override_index: None,
            extra_keys: Vec::new(),
        }
    }

    pub(super) fn with_source(base: Arc<OwnedJsonTape>, source: Weak<OwnedJsonTape>) -> Self {
        Self {
            base,
            base_source: Some(source),
            base_filter: None,
            overrides: Vec::new(),
            override_index: None,
            extra_keys: Vec::new(),
        }
    }

    #[inline]
    fn base_allows_key(&self, key: &str) -> bool {
        base_allows_key(self.base_filter.as_ref(), key)
    }

    #[inline]
    fn base_get(&self, key: &str) -> Option<StateRef<'_>> {
        if !self.base_allows_key(key) {
            return None;
        }
        self.base.root().as_object().and_then(|obj| obj.get(key))
    }

    #[inline]
    fn base_contains_visible_key(&self, base_obj: Option<StateObjectRef<'_>>, key: &str) -> bool {
        self.base_allows_key(key) && base_obj.is_some_and(|obj| obj.contains_key(key))
    }

    #[inline]
    fn find_override_pos(&self, key: &str) -> Option<usize> {
        if let Some(index) = self.override_index.as_ref() {
            let slot = index
                .binary_search_by(|&pos| self.overrides[pos].key.as_ref().cmp(key))
                .ok()?;
            return Some(index[slot]);
        }
        self.overrides.iter().position(|e| e.key.as_ref() == key)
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
        self.base.root().as_object().is_none()
    }

    pub(super) fn retained_base_tape(&self) -> &Arc<OwnedJsonTape> {
        &self.base
    }

    pub(super) fn view(&self) -> SessionStateView<'_> {
        if self.overrides.is_empty() && self.base_filter.is_none() {
            return SessionStateView::TapeDirect(&self.base);
        }
        SessionStateView::TapeOverlay(TapeOverlayView::new(self))
    }

    #[cfg(test)]
    pub(super) fn overlay(
        &mut self,
        state: SessionStateInput<'_>,
        plan: &Arc<ContinuationStatePlan>,
    ) -> Result<bool> {
        let mut changed_keys = ChangedStateKeys::default();
        self.overlay_tracking(state, plan, &mut changed_keys)
    }

    pub(super) fn overlay_tracking(
        &mut self,
        state: SessionStateInput<'_>,
        plan: &Arc<ContinuationStatePlan>,
        changed_keys: &mut ChangedStateKeys,
    ) -> Result<bool> {
        match state {
            SessionStateInput::Tape(tape) => self.overlay_tape(tape, plan, changed_keys),
            SessionStateInput::BorrowedTape(tape) => {
                self.overlay_borrowed_tape(tape, plan, changed_keys)
            }
            #[cfg(feature = "serde-json")]
            SessionStateInput::Borrowed(value) => {
                Ok(self.overlay_json(SnapshotInput::Borrowed(value), plan, changed_keys))
            }
            #[cfg(feature = "serde-json")]
            SessionStateInput::Owned(mut value) => {
                Ok(self.overlay_json(SnapshotInput::Owned(&mut value), plan, changed_keys))
            }
        }
    }

    /// Probes the current effective value for `key` in one lookup and returns
    /// `(existing_override_pos, matches_incoming)`.
    fn probe_current_match(&self, key: &str, incoming: StateRef<'_>) -> (Option<usize>, bool) {
        if let Some(pos) = self.find_override_pos(key) {
            let entry = &self.overrides[pos];
            if entry.value.is_some() {
                return (Some(pos), override_matches(entry, incoming));
            }
            let matches = self
                .base_get(key)
                .is_some_and(|current| current.value_equals(incoming));
            return (Some(pos), matches);
        }
        let matches = self
            .base_get(key)
            .is_some_and(|current| current.value_equals(incoming));
        (None, matches)
    }

    fn current_matches(&self, key: &str, incoming: StateRef<'_>) -> bool {
        self.probe_current_match(key, incoming).1
    }

    fn probe_current_event_unchanged(
        &self,
        root: &FrozenEventRoot,
        incoming: StateRef<'_>,
    ) -> (Option<usize>, bool) {
        let key = root.key.as_ref();
        if let Some(pos) = self.find_override_pos(key) {
            let entry = &self.overrides[pos];
            if entry.value.is_some() {
                return (Some(pos), override_event_unchanged(entry, root, incoming));
            }
            let unchanged = self
                .base_get(key)
                .is_some_and(|current| event_root_unchanged(root, incoming, current));
            return (Some(pos), unchanged);
        }
        let unchanged = self
            .base_get(key)
            .is_some_and(|current| event_root_unchanged(root, incoming, current));
        (None, unchanged)
    }

    fn current_event_unchanged(&self, root: &FrozenEventRoot, incoming: StateRef<'_>) -> bool {
        self.probe_current_event_unchanged(root, incoming).1
    }

    fn overlay_tape(
        &mut self,
        incoming: Arc<OwnedJsonTape>,
        plan: &Arc<ContinuationStatePlan>,
        changed_keys: &mut ChangedStateKeys,
    ) -> Result<bool> {
        if incoming.root().as_object().is_none() {
            return Ok(false);
        }
        if Arc::ptr_eq(&self.base, &incoming)
            || self.matches_source_arc(&incoming)
            || self.base.raw_json() == incoming.raw_json()
        {
            return Ok(self.revert_overrides_to_base(plan, changed_keys));
        }
        if plan.requires_full_state {
            return Ok(self.overlay_full_tape_arc(&incoming, changed_keys));
        }
        self.overlay_selected_tape_arc(&incoming, plan, changed_keys)
    }

    fn overlay_borrowed_tape(
        &mut self,
        incoming: JsonTape<'_>,
        plan: &ContinuationStatePlan,
        changed_keys: &mut ChangedStateKeys,
    ) -> Result<bool> {
        let Some(incoming_obj) = incoming.root().as_object() else {
            return Ok(false);
        };
        if self.base.raw_json() == incoming.raw_json() {
            return Ok(self.revert_overrides_to_base(plan, changed_keys));
        }
        if plan.requires_full_state {
            return self.overlay_full_borrowed_tape(incoming, incoming_obj, changed_keys);
        }
        self.overlay_selected_borrowed_tape(incoming_obj, plan, changed_keys)
    }

    /// O(|overrides| * log(|plan|)) single-pass compaction when resuming with the exact base tape.
    fn revert_overrides_to_base(
        &mut self,
        plan: &ContinuationStatePlan,
        changed_keys: &mut ChangedStateKeys,
    ) -> bool {
        if self.overrides.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut removed = false;
        let base_obj = self.base.root().as_object();
        let base_filter = self.base_filter.as_ref();
        self.overrides.retain(|entry| {
            match base_revert_action(base_obj, base_filter, entry, plan) {
                RevertAction::Keep => true,
                RevertAction::RemoveUnchanged => {
                    removed = true;
                    false
                }
                RevertAction::RemoveChanged => {
                    changed_keys.record(&entry.key);
                    removed = true;
                    changed = true;
                    false
                }
            }
        });
        if removed {
            self.rebuild_override_index();
            self.rebuild_extra_keys();
        }
        changed
    }

    /// Returns `true` when replacing `self.base` with `incoming_obj` preserves all
    /// visible base keys and key iteration order without losing omitted extra keys.
    fn can_rebase_onto(&self, incoming_obj: StateObjectRef<'_>) -> bool {
        let Some(base_obj) = self.base.root().as_object() else {
            return false;
        };
        if let Some(filter) = self.base_filter.as_ref() {
            let mut all_present = true;
            base_obj.for_each_entry(&mut |key, _| {
                if all_present
                    && filter.plan.allows_whole_key(key)
                    && !incoming_obj.contains_key(key)
                {
                    all_present = false;
                }
            });
            return all_present;
        }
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
        base_filter: Option<BaseFilter>,
    ) {
        self.overrides.retain(|entry| {
            let in_new_base = base_allows_key(base_filter.as_ref(), entry.key.as_ref())
                && incoming_obj.contains_key(entry.key.as_ref());
            !in_new_base
        });
        self.base = Arc::clone(incoming);
        self.base_source = None;
        self.base_filter = base_filter;
        self.rebuild_override_index();
        self.rebuild_extra_keys();
    }

    fn overlay_full_tape_arc(
        &mut self,
        incoming: &Arc<OwnedJsonTape>,
        changed_keys: &mut ChangedStateKeys,
    ) -> bool {
        let Some(incoming_obj) = incoming.root().as_object() else {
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
                    changed_keys.record(key);
                    if changed_keys.is_all() {
                        break;
                    }
                }
            }
            if changed || !self.overrides.is_empty() {
                self.rebase_onto_arc(incoming, incoming_obj, None);
            }
            return changed;
        }
        let mut changed = false;
        let mut batch = OverrideBatch::default();
        for index in 0..incoming_obj.len() {
            let Some((key, incoming_val)) = incoming_obj.entry_at(index) else {
                continue;
            };
            let (existing_pos, matches) = self.probe_current_match(key, incoming_val);
            if matches {
                continue;
            }
            changed = true;
            changed_keys.record(key);
            self.apply_tape_key(
                key,
                existing_pos,
                TapeKeySource {
                    value: incoming_val,
                    object: incoming_obj,
                    tape: Some(incoming),
                },
                &mut batch,
            );
        }
        self.finalize_batch(batch);
        changed
    }

    fn overlay_full_borrowed_tape(
        &mut self,
        incoming: JsonTape<'_>,
        incoming_obj: StateObjectRef<'_>,
        changed_keys: &mut ChangedStateKeys,
    ) -> Result<bool> {
        let mut changed = false;
        let mut changed_raw_bytes = 0usize;
        for index in 0..incoming_obj.len() {
            let Some((key, incoming_val)) = incoming_obj.entry_at(index) else {
                continue;
            };
            if !self.current_matches(key, incoming_val) {
                changed = true;
                changed_keys.record(key);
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
        let mut batch = OverrideBatch::default();
        for index in 0..incoming_obj.len() {
            let Some((key, incoming_val)) = incoming_obj.entry_at(index) else {
                continue;
            };
            let (existing_pos, matches) = self.probe_current_match(key, incoming_val);
            if matches {
                continue;
            }
            self.apply_tape_key(
                key,
                existing_pos,
                TapeKeySource {
                    value: incoming_val,
                    object: incoming_obj,
                    tape: None,
                },
                &mut batch,
            );
        }
        self.finalize_batch(batch);
        Ok(true)
    }

    fn overlay_selected_tape_arc(
        &mut self,
        incoming: &Arc<OwnedJsonTape>,
        plan: &Arc<ContinuationStatePlan>,
        changed_keys: &mut ChangedStateKeys,
    ) -> Result<bool> {
        let incoming_tape = incoming.as_tape();
        let Some(incoming_obj) = incoming_tape.root().as_object() else {
            return Ok(false);
        };
        let (changed, changed_raw_bytes) =
            self.selected_tape_diff_bytes(incoming_obj, plan, changed_keys);
        let projection = classify_tape_projection(incoming_obj, incoming.raw_json().len(), plan);
        if self.can_rebase_onto(incoming_obj) {
            match projection {
                TapeProjectionPlan::Exact => {
                    if changed || !self.overrides.is_empty() {
                        self.rebase_onto_arc(incoming, incoming_obj, None);
                    }
                    return Ok(changed);
                }
                TapeProjectionPlan::Filtered { visible_len } => {
                    if changed || !self.overrides.is_empty() {
                        self.rebase_onto_arc(
                            incoming,
                            incoming_obj,
                            Some(BaseFilter {
                                plan: Arc::clone(plan),
                                visible_len,
                            }),
                        );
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
            if let Some(projected) = project_tape_to_owned(incoming_obj, plan)? {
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
        Ok(self.apply_selected_tape_changes(incoming_obj, Some(incoming), plan))
    }

    fn overlay_selected_borrowed_tape(
        &mut self,
        incoming_obj: StateObjectRef<'_>,
        plan: &ContinuationStatePlan,
        changed_keys: &mut ChangedStateKeys,
    ) -> Result<bool> {
        let (changed, changed_raw_bytes) =
            self.selected_tape_diff_bytes(incoming_obj, plan, changed_keys);
        if !changed {
            return Ok(false);
        }
        if should_rebase_borrowed(self.base.raw_json().len(), changed_raw_bytes)
            && self.can_rebase_onto(incoming_obj)
        {
            if let Some(projected) = project_tape_to_owned(incoming_obj, plan)? {
                let projected_tape = projected.as_tape();
                if let Some(projected_obj) = projected_tape.root().as_object() {
                    if self.can_rebase_onto(projected_obj) {
                        self.rebase_onto_arc(&projected, projected_obj, None);
                        return Ok(true);
                    }
                }
            }
        }
        Ok(self.apply_selected_tape_changes(incoming_obj, None, plan))
    }

    #[inline]
    fn diff_whole_tape_key(
        &self,
        key: &str,
        entry: TapeDiffEntry<'_>,
        changed_keys: &mut ChangedStateKeys,
    ) -> Option<usize> {
        if self.current_matches(key, entry.value) {
            return None;
        }
        changed_keys.record(key);
        let raw_len = entry
            .compact_raw
            .or_else(|| entry.object.get_raw_json(key))
            .map_or(0, str::len);
        Some(raw_len)
    }

    #[inline]
    fn diff_event_tape_root(
        &self,
        root: &FrozenEventRoot,
        entry: TapeDiffEntry<'_>,
        changed_keys: &mut ChangedStateKeys,
    ) -> Option<usize> {
        if self.current_event_unchanged(root, entry.value) {
            return None;
        }
        let key = root.key.as_ref();
        changed_keys.record(key);
        let raw_len = if root.is_whole() {
            entry
                .compact_raw
                .or_else(|| entry.object.get_raw_json(key))
                .map_or(0, str::len)
        } else {
            0
        };
        Some(raw_len)
    }

    fn selected_tape_diff_bytes(
        &self,
        incoming_obj: StateObjectRef<'_>,
        plan: &ContinuationStatePlan,
        changed_keys: &mut ChangedStateKeys,
    ) -> (bool, usize) {
        let incoming_len = incoming_obj.len();
        if incoming_len == 0 || plan.total_key_count() == 0 {
            return (false, 0);
        }
        let mut changed = false;
        let mut changed_raw_bytes = 0usize;
        if plan.prefer_incoming_scan_for_tape(incoming_len) {
            let mut visit = |key: &str, compact_raw: Option<&str>, incoming_val: StateRef<'_>| {
                let entry = TapeDiffEntry {
                    object: incoming_obj,
                    compact_raw,
                    value: incoming_val,
                };
                let delta = if plan.contains_key(key) {
                    self.diff_whole_tape_key(key, entry, changed_keys)
                } else if let Some(root) = plan.find_event(key) {
                    self.diff_event_tape_root(root, entry, changed_keys)
                } else {
                    None
                };
                if let Some(raw_len) = delta {
                    changed = true;
                    changed_raw_bytes = changed_raw_bytes.saturating_add(raw_len);
                }
            };
            if !incoming_obj.for_each_tape_entry(&mut visit) {
                incoming_obj.for_each_entry(&mut |key, val| visit(key, None, val));
            }
            return (changed, changed_raw_bytes);
        }
        for key in &plan.keys {
            let Some(incoming_val) = incoming_obj.get(key.as_ref()) else {
                continue;
            };
            let entry = TapeDiffEntry {
                object: incoming_obj,
                compact_raw: None,
                value: incoming_val,
            };
            if let Some(raw_len) = self.diff_whole_tape_key(key, entry, changed_keys) {
                changed = true;
                changed_raw_bytes = changed_raw_bytes.saturating_add(raw_len);
            }
        }
        for root in &plan.events {
            let Some(incoming_val) = incoming_obj.get(root.key.as_ref()) else {
                continue;
            };
            let entry = TapeDiffEntry {
                object: incoming_obj,
                compact_raw: None,
                value: incoming_val,
            };
            if let Some(raw_len) = self.diff_event_tape_root(root, entry, changed_keys) {
                changed = true;
                changed_raw_bytes = changed_raw_bytes.saturating_add(raw_len);
            }
        }
        (changed, changed_raw_bytes)
    }

    #[inline]
    fn apply_whole_tape_key(
        &mut self,
        key: &str,
        source: TapeKeySource<'_>,
        batch: &mut OverrideBatch,
    ) -> bool {
        let (existing_pos, matches) = self.probe_current_match(key, source.value);
        if matches {
            return false;
        }
        self.apply_tape_key(key, existing_pos, source, batch);
        true
    }

    #[inline]
    fn apply_event_tape_root(
        &mut self,
        root: &FrozenEventRoot,
        source: TapeKeySource<'_>,
        batch: &mut OverrideBatch,
    ) -> bool {
        let (existing_pos, unchanged) = self.probe_current_event_unchanged(root, source.value);
        if unchanged {
            return false;
        }
        let key = root.key.as_ref();
        if root.is_whole() {
            self.apply_tape_key(key, existing_pos, source, batch);
        } else {
            let projected = root.snapshot_state_ref_owned(source.value);
            self.apply_owned_key(key, existing_pos, projected, batch);
        }
        true
    }

    fn apply_owned_key(
        &mut self,
        key: &str,
        existing_pos: Option<usize>,
        owned: OwnedValue,
        batch: &mut OverrideBatch,
    ) {
        if let Some(pos) = existing_pos {
            let incoming_ref = owned.as_state_ref();
            let matches_base = self
                .base_get(key)
                .is_some_and(|base_val| base_val.value_equals(incoming_ref));
            if matches_base {
                self.overrides[pos].value = None;
                batch.removed = true;
                return;
            }
            self.overrides[pos].value = Some(OverlayValue::Owned(owned));
            return;
        }
        self.push_override(key, OverlayValue::Owned(owned), batch);
    }

    fn apply_selected_tape_changes(
        &mut self,
        incoming_obj: StateObjectRef<'_>,
        incoming_arc: Option<&Arc<OwnedJsonTape>>,
        plan: &ContinuationStatePlan,
    ) -> bool {
        let incoming_len = incoming_obj.len();
        if incoming_len == 0 || plan.total_key_count() == 0 {
            return false;
        }
        let mut changed = false;
        let mut batch = OverrideBatch::default();
        if !serde_json_preserves_order() && plan.prefer_incoming_scan_for_tape(incoming_len) {
            incoming_obj.for_each_entry(&mut |key, incoming_val| {
                let source = TapeKeySource {
                    value: incoming_val,
                    object: incoming_obj,
                    tape: incoming_arc,
                };
                let entry_changed = if plan.contains_key(key) {
                    self.apply_whole_tape_key(key, source, &mut batch)
                } else if let Some(root) = plan.find_event(key) {
                    self.apply_event_tape_root(root, source, &mut batch)
                } else {
                    false
                };
                if entry_changed {
                    changed = true;
                }
            });
            self.finalize_batch(batch);
            return changed;
        }
        for key in &plan.keys {
            let Some(incoming_val) = incoming_obj.get(key.as_ref()) else {
                continue;
            };
            let source = TapeKeySource {
                value: incoming_val,
                object: incoming_obj,
                tape: incoming_arc,
            };
            if self.apply_whole_tape_key(key, source, &mut batch) {
                changed = true;
            }
        }
        for root in &plan.events {
            let Some(incoming_val) = incoming_obj.get(root.key.as_ref()) else {
                continue;
            };
            let source = TapeKeySource {
                value: incoming_val,
                object: incoming_obj,
                tape: incoming_arc,
            };
            if self.apply_event_tape_root(root, source, &mut batch) {
                changed = true;
            }
        }
        self.finalize_batch(batch);
        changed
    }

    fn apply_tape_key(
        &mut self,
        key: &str,
        existing_pos: Option<usize>,
        source: TapeKeySource<'_>,
        batch: &mut OverrideBatch,
    ) {
        if let Some(pos) = existing_pos {
            let matches_base = self
                .base_get(key)
                .is_some_and(|base_val| base_val.value_equals(source.value));
            if matches_base {
                self.overrides[pos].value = None;
                batch.removed = true;
                return;
            }
            self.overrides[pos].value = Some(build_standalone_overlay_value(
                key,
                source.value,
                source.object,
                source.tape,
            ));
            return;
        }
        let value = build_standalone_overlay_value(key, source.value, source.object, source.tape);
        self.push_override(key, value, batch);
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    fn overlay_whole_json_key(
        &mut self,
        key: &str,
        child: SnapshotInput<'_>,
        changed_keys: &mut ChangedStateKeys,
        batch: &mut OverrideBatch,
    ) -> bool {
        let incoming_ref = StateRef::from_json_value(child.value());
        let (existing_pos, matches) = self.probe_current_match(key, incoming_ref);
        if matches {
            return false;
        }
        changed_keys.record(key);
        self.apply_json_key(key, existing_pos, child.into_owned(), batch);
        true
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    fn overlay_event_json_root(
        &mut self,
        root: &FrozenEventRoot,
        child: SnapshotInput<'_>,
        changed_keys: &mut ChangedStateKeys,
        batch: &mut OverrideBatch,
    ) -> bool {
        let incoming_ref = StateRef::from_json_value(child.value());
        let (existing_pos, unchanged) = self.probe_current_event_unchanged(root, incoming_ref);
        if unchanged {
            return false;
        }
        let key = root.key.as_ref();
        changed_keys.record(key);
        let value = if root.is_whole() {
            child.into_owned()
        } else {
            root.snapshot(child)
        };
        self.apply_json_key(key, existing_pos, value, batch);
        true
    }

    #[cfg(feature = "serde-json")]
    fn overlay_selected_json_entry(
        &mut self,
        key: &str,
        child: SnapshotInput<'_>,
        plan: &ContinuationStatePlan,
        tracking: (&mut ChangedStateKeys, &mut OverrideBatch),
    ) -> bool {
        let (changed_keys, batch) = tracking;
        if plan.contains_key(key) {
            return self.overlay_whole_json_key(key, child, changed_keys, batch);
        }
        let Some(root) = plan.find_event(key) else {
            return false;
        };
        self.overlay_event_json_root(root, child, changed_keys, batch)
    }

    #[cfg(feature = "serde-json")]
    fn overlay_json(
        &mut self,
        mut input: SnapshotInput<'_>,
        plan: &ContinuationStatePlan,
        changed_keys: &mut ChangedStateKeys,
    ) -> bool {
        let Some(source_len) = input.value().as_object().map(serde_json::Map::len) else {
            return false;
        };
        if plan.requires_full_state {
            return self.overlay_full_json(input, changed_keys);
        }
        if source_len == 0 || plan.total_key_count() == 0 {
            return false;
        }
        let mut changed = false;
        let mut batch = OverrideBatch::default();
        if !serde_json_preserves_order() && plan.prefer_incoming_scan_for_json(source_len) {
            match input {
                SnapshotInput::Borrowed(Value::Object(source)) => {
                    for (key, value) in source {
                        if self.overlay_selected_json_entry(
                            key,
                            SnapshotInput::Borrowed(value),
                            plan,
                            (changed_keys, &mut batch),
                        ) {
                            changed = true;
                        }
                    }
                }
                SnapshotInput::Owned(Value::Object(source)) => {
                    for (key, value) in source {
                        if self.overlay_selected_json_entry(
                            key,
                            SnapshotInput::Owned(value),
                            plan,
                            (changed_keys, &mut batch),
                        ) {
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
            self.finalize_batch(batch);
            return changed;
        }
        for key in &plan.keys {
            if let Some(child) = input.reborrow().child(key.as_ref()) {
                if self.overlay_whole_json_key(key, child, changed_keys, &mut batch) {
                    changed = true;
                }
            }
        }
        for root in &plan.events {
            if let Some(child) = input.reborrow().child(root.key.as_ref()) {
                if self.overlay_event_json_root(root, child, changed_keys, &mut batch) {
                    changed = true;
                }
            }
        }
        self.finalize_batch(batch);
        changed
    }

    #[cfg(feature = "serde-json")]
    fn overlay_full_json(
        &mut self,
        input: SnapshotInput<'_>,
        changed_keys: &mut ChangedStateKeys,
    ) -> bool {
        let mut changed = false;
        let mut batch = OverrideBatch::default();
        match input {
            SnapshotInput::Borrowed(Value::Object(source)) => {
                for (key, value) in source {
                    let incoming_ref = StateRef::from_json_value(value);
                    let (existing_pos, matches) = self.probe_current_match(key, incoming_ref);
                    if matches {
                        continue;
                    }
                    changed = true;
                    changed_keys.record(key);
                    self.apply_json_key(key, existing_pos, value.clone(), &mut batch);
                }
            }
            SnapshotInput::Owned(Value::Object(source)) => {
                for (key, value) in std::mem::take(source) {
                    let incoming_ref = StateRef::from_json_value(&value);
                    let (existing_pos, matches) = self.probe_current_match(&key, incoming_ref);
                    if matches {
                        continue;
                    }
                    changed = true;
                    changed_keys.record(&key);
                    self.apply_json_key(&key, existing_pos, value, &mut batch);
                }
            }
            _ => return false,
        }
        self.finalize_batch(batch);
        changed
    }

    #[cfg(feature = "serde-json")]
    fn apply_json_key(
        &mut self,
        key: &str,
        existing_pos: Option<usize>,
        value: Value,
        batch: &mut OverrideBatch,
    ) {
        let owned = OwnedValue::from_serde_value(&value);
        if let Some(pos) = existing_pos {
            let incoming_ref = owned.as_state_ref();
            let matches_base = self
                .base_get(key)
                .is_some_and(|base_val| base_val.value_equals(incoming_ref));
            if matches_base {
                self.overrides[pos].value = None;
                batch.removed = true;
                return;
            }
            self.overrides[pos].value = Some(OverlayValue::Owned(owned));
            return;
        }
        self.push_override(key, OverlayValue::Owned(owned), batch);
    }

    fn push_override(&mut self, key: &str, value: OverlayValue, batch: &mut OverrideBatch) {
        let new_index = self.overrides.len();
        self.overrides.push(TapeOverride {
            key: Box::from(key),
            value: Some(value),
        });
        if let Some(index) = self.override_index.as_mut() {
            let overrides = &self.overrides;
            if let Err(slot) = index.binary_search_by(|&pos| overrides[pos].key.as_ref().cmp(key)) {
                index.insert(slot, new_index);
            }
        } else if self.overrides.len() > LINEAR_OVERRIDE_MAX {
            self.rebuild_override_index();
        }
        batch.added = true;
    }

    fn finalize_batch(&mut self, batch: OverrideBatch) {
        if batch.removed {
            self.overrides.retain(|entry| entry.value.is_some());
            self.rebuild_override_index();
            self.rebuild_extra_keys();
        } else if batch.added {
            self.rebuild_extra_keys();
        }
    }

    fn rebuild_override_index(&mut self) {
        if self.overrides.len() <= LINEAR_OVERRIDE_MAX {
            self.override_index = None;
            return;
        }
        let mut index = self.override_index.take().unwrap_or_default();
        index.clear();
        index.extend(0..self.overrides.len());
        let overrides = &self.overrides;
        crate::small_sort::sort_by(&mut index, |&a, &b| overrides[a].key.cmp(&overrides[b].key));
        self.override_index = Some(index);
    }

    fn rebuild_extra_keys(&mut self) {
        self.extra_keys.clear();
        let base_obj = self.base.root().as_object();
        for (index, entry) in self.overrides.iter().enumerate() {
            if !self.base_contains_visible_key(base_obj, &entry.key) {
                self.extra_keys.push(index);
            }
        }
        if !serde_json_preserves_order() && self.extra_keys.len() > 1 {
            let overrides = &self.overrides;
            crate::small_sort::sort_by(&mut self.extra_keys, |&a, &b| {
                overrides[a].key.cmp(&overrides[b].key)
            });
        }
    }
}

#[inline]
fn base_allows_key(base_filter: Option<&BaseFilter>, key: &str) -> bool {
    match base_filter {
        None => true,
        Some(filter) => filter.plan.allows_whole_key(key),
    }
}

fn base_revert_action(
    base_obj: Option<StateObjectRef<'_>>,
    base_filter: Option<&BaseFilter>,
    entry: &TapeOverride,
    plan: &ContinuationStatePlan,
) -> RevertAction {
    if !base_allows_key(base_filter, &entry.key) {
        return RevertAction::Keep;
    }
    let Some(base_val) = base_obj.and_then(|obj| obj.get(&entry.key)) else {
        return RevertAction::Keep;
    };
    if plan.requires_full_state || plan.contains_key(entry.key.as_ref()) {
        return if override_matches(entry, base_val) {
            RevertAction::RemoveUnchanged
        } else {
            RevertAction::RemoveChanged
        };
    }
    if let Some(root) = plan.find_event(entry.key.as_ref()) {
        return if override_event_unchanged(entry, root, base_val) {
            RevertAction::RemoveUnchanged
        } else {
            RevertAction::RemoveChanged
        };
    }
    RevertAction::Keep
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
    OverlayValue::Owned(incoming_val.to_owned_value())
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
    entry
        .as_state_ref()
        .is_some_and(|current| current.value_equals(target))
}

#[inline]
fn override_event_unchanged(
    entry: &TapeOverride,
    root: &FrozenEventRoot,
    incoming: StateRef<'_>,
) -> bool {
    entry
        .as_state_ref()
        .is_some_and(|current| event_root_unchanged(root, incoming, current))
}

#[inline]
pub(super) fn event_root_unchanged(
    root: &FrozenEventRoot,
    incoming: StateRef<'_>,
    current: StateRef<'_>,
) -> bool {
    if root.is_whole() {
        incoming.value_equals(current)
    } else {
        root.unchanged_state_ref(incoming, current)
    }
}
