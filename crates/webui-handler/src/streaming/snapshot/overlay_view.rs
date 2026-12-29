// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-allocation read-only `StateObject` view over a `TapeSessionState`.

use webui_state::{serde_json_preserves_order, StateObject, StateObjectRef, StateRef};

use super::overlay::{TapeOverride, TapeSessionState};

pub(crate) struct TapeOverlayView<'a> {
    state: &'a TapeSessionState,
}

impl<'a> TapeOverlayView<'a> {
    #[inline]
    pub(super) const fn new(state: &'a TapeSessionState) -> Self {
        Self { state }
    }

    #[inline]
    fn base_object(&self) -> Option<StateObjectRef<'a>> {
        self.state.base.root().as_object()
    }

    #[inline]
    fn base_allows_key(&self, key: &str) -> bool {
        match self.state.base_allowed_keys.as_deref() {
            None => true,
            Some(allowed) => allowed.binary_search_by(|k| k.as_ref().cmp(key)).is_ok(),
        }
    }

    #[inline]
    fn find_override(&self, key: &str) -> Option<&'a TapeOverride> {
        if let Some(index) = self.state.override_index.as_ref() {
            let slot = index
                .binary_search_by(|&pos| self.state.overrides[pos].key.as_ref().cmp(key))
                .ok()?;
            return self.state.overrides.get(index[slot]);
        }
        self.state
            .overrides
            .iter()
            .find(|entry| entry.key.as_ref() == key)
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
                .state
                .extra_keys
                .get(extra_pos)
                .and_then(|&i| self.state.overrides.get(i));
            let take_extra = match (next_base, extra_entry) {
                (Some((bk, _)), Some(extra)) => extra.key.as_ref() < bk,
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (None, None) => return None,
            };
            if take_extra {
                let extra = extra_entry?;
                if seen == target {
                    return extra.as_state_ref().map(|v| (extra.key.as_ref(), v));
                }
                extra_pos += 1;
            } else {
                let (key, base_val) = next_base?;
                if seen == target {
                    let val = self
                        .find_override(key)
                        .and_then(TapeOverride::as_state_ref)
                        .unwrap_or(base_val);
                    return Some((key, val));
                }
                base_pos += 1;
            }
            seen += 1;
        }
    }

    fn emit_extra_entry<'b>(
        &'b self,
        override_idx: usize,
        visitor: &mut dyn FnMut(&'b str, StateRef<'b>),
    ) {
        if let Some(entry) = self.state.overrides.get(override_idx) {
            if let Some(val) = entry.as_state_ref() {
                visitor(entry.key.as_ref(), val);
            }
        }
    }

    fn emit_extra_entry_with_raw<'b>(
        &'b self,
        override_idx: usize,
        visitor: &mut dyn FnMut(&'b str, Option<&'b str>, StateRef<'b>),
    ) {
        if let Some(entry) = self.state.overrides.get(override_idx) {
            if let Some((val, raw)) = entry.as_state_ref_with_raw() {
                visitor(entry.key.as_ref(), raw, val);
            }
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
            while let Some(extra) = self
                .state
                .extra_keys
                .get(extra_pos)
                .and_then(|&i| self.state.overrides.get(i))
            {
                if extra.key.as_ref() >= key {
                    break;
                }
                if let Some(val) = extra.as_state_ref() {
                    visitor(extra.key.as_ref(), val);
                }
                extra_pos += 1;
            }
            let val = self
                .find_override(key)
                .and_then(TapeOverride::as_state_ref)
                .unwrap_or(base_val);
            visitor(key, val);
        });
        for &override_idx in &self.state.extra_keys[extra_pos..] {
            self.emit_extra_entry(override_idx, visitor);
        }
    }

    fn for_each_sorted_entry_with_raw<'b>(
        &'b self,
        base_obj: StateObjectRef<'b>,
        visitor: &mut dyn FnMut(&'b str, Option<&'b str>, StateRef<'b>),
    ) {
        let mut extra_pos = 0usize;
        base_obj.for_each_entry_with_raw(&mut |key, base_raw, base_val| {
            if !self.base_allows_key(key) {
                return;
            }
            while let Some(extra) = self
                .state
                .extra_keys
                .get(extra_pos)
                .and_then(|&i| self.state.overrides.get(i))
            {
                if extra.key.as_ref() >= key {
                    break;
                }
                if let Some((val, raw)) = extra.as_state_ref_with_raw() {
                    visitor(extra.key.as_ref(), raw, val);
                }
                extra_pos += 1;
            }
            if let Some((val, raw)) = self
                .find_override(key)
                .and_then(TapeOverride::as_state_ref_with_raw)
            {
                visitor(key, raw, val);
            } else {
                visitor(key, base_raw, base_val);
            }
        });
        for &override_idx in &self.state.extra_keys[extra_pos..] {
            self.emit_extra_entry_with_raw(override_idx, visitor);
        }
    }
}

impl StateObject for TapeOverlayView<'_> {
    fn state_len(&self) -> usize {
        let base_len = match self.state.base_allowed_keys.as_deref() {
            Some(allowed) => allowed.len(),
            None => self.base_object().map_or(0, StateObjectRef::len),
        };
        base_len + self.state.extra_keys.len()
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

    fn state_supports_raw_json(&self) -> bool {
        true
    }

    fn state_contains_key(&self, key: &str) -> bool {
        if self.find_override(key).is_some() {
            return true;
        }
        match self.state.base_allowed_keys.as_deref() {
            Some(allowed) => allowed.binary_search_by(|k| k.as_ref().cmp(key)).is_ok(),
            None => self.base_object().is_some_and(|obj| obj.contains_key(key)),
        }
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        let Some(base_obj) = self.base_object() else {
            let &override_idx = self.state.extra_keys.get(index)?;
            let entry = self.state.overrides.get(override_idx)?;
            return entry.as_state_ref().map(|v| (entry.key.as_ref(), v));
        };
        if self.state.base_allowed_keys.is_none()
            && (self.state.extra_keys.is_empty() || serde_json_preserves_order())
        {
            let base_len = base_obj.len();
            if index < base_len {
                let (key, base_val) = base_obj.entry_at(index)?;
                let val = self
                    .find_override(key)
                    .and_then(TapeOverride::as_state_ref)
                    .unwrap_or(base_val);
                return Some((key, val));
            }
            let &override_idx = self.state.extra_keys.get(index - base_len)?;
            let entry = self.state.overrides.get(override_idx)?;
            return entry.as_state_ref().map(|v| (entry.key.as_ref(), v));
        }
        self.sorted_entry_at(base_obj, index)
    }

    fn state_for_each_entry<'b>(&'b self, visitor: &mut dyn FnMut(&'b str, StateRef<'b>)) {
        let Some(base_obj) = self.base_object() else {
            for &override_idx in &self.state.extra_keys {
                self.emit_extra_entry(override_idx, visitor);
            }
            return;
        };
        if self.state.extra_keys.is_empty() || serde_json_preserves_order() {
            base_obj.for_each_entry(&mut |key, base_val| {
                if !self.base_allows_key(key) {
                    return;
                }
                let val = self
                    .find_override(key)
                    .and_then(TapeOverride::as_state_ref)
                    .unwrap_or(base_val);
                visitor(key, val);
            });
            for &override_idx in &self.state.extra_keys {
                self.emit_extra_entry(override_idx, visitor);
            }
            return;
        }
        self.for_each_sorted_entry(base_obj, visitor);
    }

    fn state_for_each_entry_with_raw<'b>(
        &'b self,
        visitor: &mut dyn FnMut(&'b str, Option<&'b str>, StateRef<'b>),
    ) {
        let Some(base_obj) = self.base_object() else {
            for &override_idx in &self.state.extra_keys {
                self.emit_extra_entry_with_raw(override_idx, visitor);
            }
            return;
        };
        if self.state.extra_keys.is_empty() || serde_json_preserves_order() {
            base_obj.for_each_entry_with_raw(&mut |key, base_raw, base_val| {
                if !self.base_allows_key(key) {
                    return;
                }
                if let Some((val, raw)) = self
                    .find_override(key)
                    .and_then(TapeOverride::as_state_ref_with_raw)
                {
                    visitor(key, raw, val);
                } else {
                    visitor(key, base_raw, base_val);
                }
            });
            for &override_idx in &self.state.extra_keys {
                self.emit_extra_entry_with_raw(override_idx, visitor);
            }
            return;
        }
        self.for_each_sorted_entry_with_raw(base_obj, visitor);
    }
}
