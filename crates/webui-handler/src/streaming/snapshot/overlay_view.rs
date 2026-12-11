// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Read-only `StateObject` view over a base `JsonTape` plus sparse top-level overrides.

use webui_state::{serde_json_preserves_order, JsonTape, StateObject, StateObjectRef, StateRef};

use super::overlay::{OverlayValue, TapeOverride};

enum OverrideValueView<'a> {
    Json(&'a serde_json::Value),
    Tape(JsonTape<'a>),
}

struct TapeOverrideView<'a> {
    key: &'a str,
    value: OverrideValueView<'a>,
}

impl TapeOverrideView<'_> {
    #[inline]
    fn as_state_ref(&self) -> Option<StateRef<'_>> {
        match &self.value {
            OverrideValueView::Json(value) => Some(StateRef::from_json_value(value)),
            OverrideValueView::Tape(tape) => {
                tape.root().as_object().and_then(|obj| obj.get(self.key))
            }
        }
    }

    #[inline]
    fn as_state_ref_with_raw(&self) -> Option<(StateRef<'_>, Option<&str>)> {
        match &self.value {
            OverrideValueView::Json(value) => Some((StateRef::from_json_value(value), None)),
            OverrideValueView::Tape(tape) => tape
                .root()
                .as_object()
                .and_then(|obj| obj.get_with_raw(self.key)),
        }
    }
}

pub(crate) struct TapeOverlayView<'a> {
    base: JsonTape<'a>,
    overrides: Vec<TapeOverrideView<'a>>,
    extra_keys: &'a [usize],
}

impl<'a> TapeOverlayView<'a> {
    pub(super) fn new(
        base: JsonTape<'a>,
        overrides: &'a [TapeOverride],
        extra_keys: &'a [usize],
    ) -> Self {
        let mut views = Vec::with_capacity(overrides.len());
        for entry in overrides {
            views.push(TapeOverrideView {
                key: entry.key.as_ref(),
                value: match &entry.value {
                    OverlayValue::Json(value) => OverrideValueView::Json(value),
                    OverlayValue::Tape(tape) => OverrideValueView::Tape(tape.as_tape()),
                },
            });
        }
        Self {
            base,
            overrides: views,
            extra_keys,
        }
    }

    #[inline]
    fn base_object(&self) -> Option<StateObjectRef<'_>> {
        self.base.root().as_object()
    }

    #[inline]
    fn find_override(&self, key: &str) -> Option<&TapeOverrideView<'a>> {
        self.overrides.iter().find(|entry| entry.key == key)
    }

    fn sorted_entry_at<'b>(
        &'b self,
        base_obj: StateObjectRef<'b>,
        target: usize,
    ) -> Option<(&'b str, StateRef<'b>)> {
        let base_len = base_obj.len();
        let mut base_pos = 0usize;
        let mut extra_pos = 0usize;
        let mut seen = 0usize;
        while base_pos < base_len || extra_pos < self.extra_keys.len() {
            let extra_entry = self
                .extra_keys
                .get(extra_pos)
                .and_then(|&i| self.overrides.get(i));
            let take_extra = match (base_obj.entry_at(base_pos), extra_entry) {
                (Some((bk, _)), Some(extra)) => extra.key < bk,
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (None, None) => return None,
            };
            if take_extra {
                let extra = extra_entry?;
                if seen == target {
                    return extra.as_state_ref().map(|v| (extra.key, v));
                }
                extra_pos += 1;
            } else {
                if seen == target {
                    let (key, base_val) = base_obj.entry_at(base_pos)?;
                    let val = self
                        .find_override(key)
                        .and_then(TapeOverrideView::as_state_ref)
                        .unwrap_or(base_val);
                    return Some((key, val));
                }
                base_pos += 1;
            }
            seen += 1;
        }
        None
    }

    fn for_each_sorted_entry<'b>(
        &'b self,
        base_obj: StateObjectRef<'b>,
        visitor: &mut dyn FnMut(&'b str, StateRef<'b>),
    ) {
        let mut extra_pos = 0usize;
        base_obj.for_each_entry(&mut |key, base_val| {
            while extra_pos < self.extra_keys.len() {
                let Some(extra) = self.overrides.get(self.extra_keys[extra_pos]) else {
                    extra_pos += 1;
                    continue;
                };
                if extra.key < key {
                    if let Some(val) = extra.as_state_ref() {
                        visitor(extra.key, val);
                    }
                    extra_pos += 1;
                } else {
                    break;
                }
            }
            let val = self
                .find_override(key)
                .and_then(TapeOverrideView::as_state_ref)
                .unwrap_or(base_val);
            visitor(key, val);
        });
        while extra_pos < self.extra_keys.len() {
            if let Some(extra) = self.overrides.get(self.extra_keys[extra_pos]) {
                if let Some(val) = extra.as_state_ref() {
                    visitor(extra.key, val);
                }
            }
            extra_pos += 1;
        }
    }
}

impl StateObject for TapeOverlayView<'_> {
    fn state_len(&self) -> usize {
        self.base_object().map_or(0, StateObjectRef::len) + self.extra_keys.len()
    }

    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        if let Some(entry) = self.find_override(key) {
            return entry.as_state_ref();
        }
        self.base_object().and_then(|obj| obj.get(key))
    }

    fn state_get_with_raw(&self, key: &str) -> Option<(StateRef<'_>, Option<&str>)> {
        if let Some(entry) = self.find_override(key) {
            return entry.as_state_ref_with_raw();
        }
        self.base_object().and_then(|obj| obj.get_with_raw(key))
    }

    fn state_contains_key(&self, key: &str) -> bool {
        self.find_override(key).is_some()
            || self.base_object().is_some_and(|obj| obj.contains_key(key))
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        let Some(base_obj) = self.base_object() else {
            let &override_idx = self.extra_keys.get(index)?;
            let entry = self.overrides.get(override_idx)?;
            return entry.as_state_ref().map(|v| (entry.key, v));
        };
        if self.extra_keys.is_empty() || serde_json_preserves_order() {
            let base_len = base_obj.len();
            if index < base_len {
                let (key, base_val) = base_obj.entry_at(index)?;
                let val = self
                    .find_override(key)
                    .and_then(TapeOverrideView::as_state_ref)
                    .unwrap_or(base_val);
                return Some((key, val));
            }
            let &override_idx = self.extra_keys.get(index - base_len)?;
            let entry = self.overrides.get(override_idx)?;
            return entry.as_state_ref().map(|v| (entry.key, v));
        }
        self.sorted_entry_at(base_obj, index)
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        let Some(base_obj) = self.base_object() else {
            for &override_idx in self.extra_keys {
                if let Some(entry) = self.overrides.get(override_idx) {
                    if let Some(val) = entry.as_state_ref() {
                        visitor(entry.key, val);
                    }
                }
            }
            return;
        };
        if self.extra_keys.is_empty() || serde_json_preserves_order() {
            base_obj.for_each_entry(&mut |key, base_val| {
                let val = self
                    .find_override(key)
                    .and_then(TapeOverrideView::as_state_ref)
                    .unwrap_or(base_val);
                visitor(key, val);
            });
            for &override_idx in self.extra_keys {
                if let Some(entry) = self.overrides.get(override_idx) {
                    if let Some(val) = entry.as_state_ref() {
                        visitor(entry.key, val);
                    }
                }
            }
            return;
        }
        self.for_each_sorted_entry(base_obj, visitor);
    }
}
