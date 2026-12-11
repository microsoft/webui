// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Read-only `StateObject` view over a base `JsonTape` plus sparse top-level overrides.

use webui_state::{serde_json_preserves_order, JsonTape, StateObject, StateObjectRef, StateRef};

use super::overlay::{OverlayValue, TapeOverride};

enum OverrideValueView<'a> {
    Json(&'a serde_json::Value),
    SingleKeyTape(JsonTape<'a>),
    ValueTape(JsonTape<'a>),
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
            OverrideValueView::SingleKeyTape(tape) => {
                tape.root().as_object().and_then(|obj| obj.get(self.key))
            }
            OverrideValueView::ValueTape(tape) => Some(tape.root()),
        }
    }

    #[inline]
    fn as_state_ref_with_raw(&self) -> Option<(StateRef<'_>, Option<&str>)> {
        match &self.value {
            OverrideValueView::Json(value) => Some((StateRef::from_json_value(value), None)),
            OverrideValueView::SingleKeyTape(tape) => tape
                .root()
                .as_object()
                .and_then(|obj| obj.get_with_raw(self.key)),
            OverrideValueView::ValueTape(tape) => Some((tape.root(), tape.root_compact_raw_json())),
        }
    }
}

pub(crate) struct TapeOverlayView<'a> {
    base: JsonTape<'a>,
    base_allowed_keys: Option<&'a [Box<str>]>,
    overrides: Vec<TapeOverrideView<'a>>,
    extra_keys: &'a [usize],
}

impl<'a> TapeOverlayView<'a> {
    pub(super) fn new(
        base: JsonTape<'a>,
        base_allowed_keys: Option<&'a [Box<str>]>,
        overrides: &'a [TapeOverride],
        extra_keys: &'a [usize],
    ) -> Self {
        let mut views = Vec::with_capacity(overrides.len());
        for entry in overrides {
            views.push(TapeOverrideView {
                key: entry.key.as_ref(),
                value: match &entry.value {
                    OverlayValue::Json(value) => OverrideValueView::Json(value),
                    OverlayValue::SingleKeyTape(tape) => {
                        OverrideValueView::SingleKeyTape(tape.as_tape())
                    }
                    OverlayValue::ValueTape(tape) => OverrideValueView::ValueTape(tape.as_tape()),
                },
            });
        }
        Self {
            base,
            base_allowed_keys,
            overrides: views,
            extra_keys,
        }
    }

    #[inline]
    fn base_object(&self) -> Option<StateObjectRef<'_>> {
        self.base.root().as_object()
    }

    #[inline]
    fn base_allows_key(&self, key: &str) -> bool {
        match self.base_allowed_keys {
            None => true,
            Some(allowed) => allowed.binary_search_by(|k| k.as_ref().cmp(key)).is_ok(),
        }
    }

    #[inline]
    fn find_override(&self, key: &str) -> Option<&TapeOverrideView<'a>> {
        self.overrides.iter().find(|entry| entry.key == key)
    }

    fn next_visible_base_entry<'b>(
        &self,
        base_obj: StateObjectRef<'b>,
        base_pos: &mut usize,
    ) -> Option<(&'b str, StateRef<'b>)> {
        let base_len = base_obj.len();
        while *base_pos < base_len {
            let (key, val) = base_obj.entry_at(*base_pos)?;
            if self.base_allows_key(key) {
                return Some((key, val));
            }
            *base_pos += 1;
        }
        None
    }

    fn sorted_entry_at<'b>(
        &'b self,
        base_obj: StateObjectRef<'b>,
        target: usize,
    ) -> Option<(&'b str, StateRef<'b>)> {
        let mut base_pos = 0usize;
        let mut extra_pos = 0usize;
        let mut seen = 0usize;
        loop {
            let next_base = self.next_visible_base_entry(base_obj, &mut base_pos);
            let extra_entry = self
                .extra_keys
                .get(extra_pos)
                .and_then(|&i| self.overrides.get(i));
            let take_extra = match (next_base, extra_entry) {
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
                let (key, base_val) = next_base?;
                if seen == target {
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
    }

    fn for_each_sorted_entry<'b>(
        &'b self,
        base_obj: StateObjectRef<'b>,
        visitor: &mut dyn FnMut(&'b str, StateRef<'b>),
    ) {
        let mut extra_pos = 0usize;
        base_obj.for_each_entry(&mut |key, base_val| {
            if !self.base_allows_key(key) {
                return;
            }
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
        let base_len = match self.base_allowed_keys {
            Some(allowed) => allowed.len(),
            None => self.base_object().map_or(0, StateObjectRef::len),
        };
        base_len + self.extra_keys.len()
    }

    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        if let Some(entry) = self.find_override(key) {
            return entry.as_state_ref();
        }
        if !self.base_allows_key(key) {
            return None;
        }
        self.base_object().and_then(|obj| obj.get(key))
    }

    fn state_get_with_raw(&self, key: &str) -> Option<(StateRef<'_>, Option<&str>)> {
        if let Some(entry) = self.find_override(key) {
            return entry.as_state_ref_with_raw();
        }
        if !self.base_allows_key(key) {
            return None;
        }
        self.base_object().and_then(|obj| obj.get_with_raw(key))
    }

    fn state_contains_key(&self, key: &str) -> bool {
        if self.find_override(key).is_some() {
            return true;
        }
        match self.base_allowed_keys {
            Some(allowed) => allowed.binary_search_by(|k| k.as_ref().cmp(key)).is_ok(),
            None => self.base_object().is_some_and(|obj| obj.contains_key(key)),
        }
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        let Some(base_obj) = self.base_object() else {
            let &override_idx = self.extra_keys.get(index)?;
            let entry = self.overrides.get(override_idx)?;
            return entry.as_state_ref().map(|v| (entry.key, v));
        };
        if self.base_allowed_keys.is_none()
            && (self.extra_keys.is_empty() || serde_json_preserves_order())
        {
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
                if !self.base_allows_key(key) {
                    return;
                }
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
