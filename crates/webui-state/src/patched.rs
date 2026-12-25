// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-copy two-layer top-level state overlay (`PatchedStateObject`).
//!
//! Overlays a small per-request patch object (for example a thread-local
//! [`crate::JsonTape`] containing dynamic request keys) on top of an immutable
//! base object (for example a shared [`crate::OwnedJsonTape`]) without cloning
//! or re-parsing the base tree, while preserving compact raw JSON spans from
//! both layers for `#webui-data` serialization.

use crate::serde_json_preserves_order;
use crate::source::{StateObject, StateObjectRef, StateRef, StateSource};

/// Two-layer top-level overlay combining an immutable `base` object with a
/// small `patch` object whose keys take precedence over `base`.
///
/// When every key in `patch` already exists in `base` (the common override case),
/// construction performs **zero heap allocations**.
pub struct PatchedStateObject<'a> {
    base: StateObjectRef<'a>,
    patch: StateObjectRef<'a>,
    /// Indices into `patch` for keys not present in `base`.
    extra_patch_indices: Vec<usize>,
    /// Deterministic entry schedule `(from_patch, index)` used only when
    /// `!serde_json_preserves_order()` and `extra_patch_indices` is non-empty.
    merged_order: Vec<(bool, usize)>,
}

impl<'a> PatchedStateObject<'a> {
    /// Construct a top-level overlay where entries in `patch` override matching
    /// keys in `base` and new keys in `patch` are appended (or merged in sorted
    /// order when `!serde_json_preserves_order()`).
    #[must_use]
    pub fn new(base: StateObjectRef<'a>, patch: StateObjectRef<'a>) -> Self {
        let mut extra_patch_indices = Vec::new();
        for index in 0..patch.len() {
            if let Some((key, _)) = patch.entry_at(index) {
                if !base.contains_key(key) {
                    extra_patch_indices.push(index);
                }
            }
        }

        let merged_order = if !extra_patch_indices.is_empty() && !serde_json_preserves_order() {
            if extra_patch_indices.len() > 1 {
                crate::small_sort::sort_unstable_by(&mut extra_patch_indices, |&a, &b| {
                    let ka = patch.entry_at(a).map_or("", |(k, _)| k);
                    let kb = patch.entry_at(b).map_or("", |(k, _)| k);
                    ka.cmp(kb)
                });
            }
            build_sorted_schedule(base, patch, &extra_patch_indices)
        } else {
            Vec::new()
        };

        Self {
            base,
            patch,
            extra_patch_indices,
            merged_order,
        }
    }
}

fn build_sorted_schedule(
    base: StateObjectRef<'_>,
    patch: StateObjectRef<'_>,
    extra_patch_indices: &[usize],
) -> Vec<(bool, usize)> {
    let base_len = base.len();
    let mut schedule = Vec::with_capacity(base_len + extra_patch_indices.len());
    let mut bi = 0usize;
    let mut ei = 0usize;
    while bi < base_len || ei < extra_patch_indices.len() {
        let take_extra = ei < extra_patch_indices.len()
            && (bi == base_len || {
                let bk = base.entry_at(bi).map_or("", |(k, _)| k);
                let ek = patch
                    .entry_at(extra_patch_indices[ei])
                    .map_or("", |(k, _)| k);
                ek < bk
            });
        if take_extra {
            schedule.push((true, extra_patch_indices[ei]));
            ei += 1;
        } else {
            schedule.push((false, bi));
            bi += 1;
        }
    }
    schedule
}

impl StateSource for PatchedStateObject<'_> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_object(self)
    }
}

impl StateObject for PatchedStateObject<'_> {
    #[inline]
    fn state_len(&self) -> usize {
        self.base.len() + self.extra_patch_indices.len()
    }

    #[inline]
    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        self.patch.get(key).or_else(|| self.base.get(key))
    }

    #[inline]
    fn state_get_with_raw(&self, key: &str) -> Option<(StateRef<'_>, Option<&str>)> {
        self.patch
            .get_with_raw(key)
            .or_else(|| self.base.get_with_raw(key))
    }

    #[inline]
    fn state_supports_raw_json(&self) -> bool {
        self.base.supports_raw_json() || self.patch.supports_raw_json()
    }

    #[inline]
    fn state_contains_key(&self, key: &str) -> bool {
        self.patch.contains_key(key) || self.base.contains_key(key)
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        if !self.merged_order.is_empty() {
            let &(from_patch, idx) = self.merged_order.get(index)?;
            return if from_patch {
                self.patch.entry_at(idx)
            } else {
                let (key, base_val) = self.base.entry_at(idx)?;
                Some((key, self.patch.get(key).unwrap_or(base_val)))
            };
        }
        let base_len = self.base.len();
        if index < base_len {
            let (key, base_val) = self.base.entry_at(index)?;
            Some((key, self.patch.get(key).unwrap_or(base_val)))
        } else {
            let &patch_idx = self.extra_patch_indices.get(index - base_len)?;
            self.patch.entry_at(patch_idx)
        }
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        if !self.merged_order.is_empty() {
            for &(from_patch, idx) in &self.merged_order {
                if from_patch {
                    if let Some((key, val)) = self.patch.entry_at(idx) {
                        visitor(key, val);
                    }
                } else if let Some((key, base_val)) = self.base.entry_at(idx) {
                    visitor(key, self.patch.get(key).unwrap_or(base_val));
                }
            }
            return;
        }
        self.base.for_each_entry(&mut |key, base_val| {
            visitor(key, self.patch.get(key).unwrap_or(base_val));
        });
        for &patch_idx in &self.extra_patch_indices {
            if let Some((key, val)) = self.patch.entry_at(patch_idx) {
                visitor(key, val);
            }
        }
    }

    fn state_for_each_entry_with_raw<'a>(
        &'a self,
        visitor: &mut dyn FnMut(&'a str, Option<&'a str>, StateRef<'a>),
    ) {
        if !self.merged_order.is_empty() {
            for &(from_patch, idx) in &self.merged_order {
                if from_patch {
                    if let Some((key, val)) = self.patch.entry_at(idx) {
                        visitor(key, self.patch.get_compact_raw_json(key), val);
                    }
                } else if let Some((key, base_val)) = self.base.entry_at(idx) {
                    if let Some((pval, praw)) = self.patch.get_with_raw(key) {
                        visitor(key, praw, pval);
                    } else {
                        visitor(key, self.base.get_compact_raw_json(key), base_val);
                    }
                }
            }
            return;
        }
        self.base
            .for_each_entry_with_raw(&mut |key, base_raw, base_val| {
                if let Some((pval, praw)) = self.patch.get_with_raw(key) {
                    visitor(key, praw, pval);
                } else {
                    visitor(key, base_raw, base_val);
                }
            });
        for &patch_idx in &self.extra_patch_indices {
            if let Some((key, val)) = self.patch.entry_at(patch_idx) {
                visitor(key, self.patch.get_compact_raw_json(key), val);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{find_state_by_dotted_path, JsonTapeBuf, OwnedJsonTape};
    use serde_json::{json, Value};

    #[test]
    fn patched_state_overrides_and_adds_keys_with_raw_json() {
        let base =
            OwnedJsonTape::parse_str(r#"{"a":1,"b":{"x":"old"},"d":[1,2]}"#).expect("base tape");
        let mut patch_buf = JsonTapeBuf::new();
        let patch = patch_buf
            .parse(r#"{"b":{"x":"new"},"c":"added"}"#)
            .expect("patch tape");
        let base_tape = base.as_tape();
        let base_obj = base_tape.root().as_object().expect("base obj");
        let patch_obj = patch.root().as_object().expect("patch obj");
        let patched = PatchedStateObject::new(base_obj, patch_obj);

        assert_eq!(patched.state_len(), 4);
        assert_eq!(
            find_state_by_dotted_path("a", &patched).and_then(StateRef::as_i64),
            Some(1)
        );
        assert_eq!(
            find_state_by_dotted_path("b.x", &patched).and_then(StateRef::as_str),
            Some("new")
        );
        assert_eq!(
            find_state_by_dotted_path("c", &patched).and_then(StateRef::as_str),
            Some("added")
        );
        assert_eq!(
            find_state_by_dotted_path("d.length", &patched).and_then(StateRef::as_u64),
            Some(2)
        );

        let serialized: Value =
            serde_json::to_value(patched.as_state_ref()).expect("serialize patched");
        assert_eq!(
            serialized,
            json!({"a": 1, "b": {"x": "new"}, "c": "added", "d": [1, 2]})
        );
    }

    #[test]
    fn patched_state_override_only_path_preserves_order_and_raw_spans() {
        let base =
            OwnedJsonTape::parse_str(r#"{"items":[1,2,3],"title":"Base"}"#).expect("base tape");
        let mut patch_buf = JsonTapeBuf::new();
        let patch = patch_buf
            .parse(r#"{"title":"Updated"}"#)
            .expect("patch tape");
        let base_tape = base.as_tape();
        let base_obj = base_tape.root().as_object().expect("base obj");
        let patch_obj = patch.root().as_object().expect("patch obj");
        let patched = PatchedStateObject::new(base_obj, patch_obj);

        assert!(patched.extra_patch_indices.is_empty());
        assert!(patched.merged_order.is_empty());
        let mut entries = Vec::new();
        patched.state_for_each_entry_with_raw(&mut |k, raw, _| {
            entries.push((k.to_owned(), raw.map(str::to_owned)));
        });
        assert_eq!(
            entries,
            vec![
                ("items".to_owned(), Some("[1,2,3]".to_owned())),
                ("title".to_owned(), Some("\"Updated\"".to_owned())),
            ]
        );
    }
}
