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

struct PatchedEntry<'a> {
    key: &'a str,
    raw: Option<&'a str>,
    value: StateRef<'a>,
}

/// Two-layer top-level overlay combining an immutable `base` object with a
/// small `patch` object whose keys take precedence over `base`.
///
/// When every key in `patch` already exists in `base` (the common override case),
/// construction performs **zero heap allocations**.
pub struct PatchedStateObject<'a> {
    base: StateObjectRef<'a>,
    patch: StateObjectRef<'a>,
    /// Entries in `patch` whose keys are not present in `base`.
    /// Sorted lexicographically by key when `!serde_json_preserves_order()`.
    extra_patch_entries: Vec<PatchedEntry<'a>>,
    /// Whether at least one key in `patch` overrides an existing key in `base`.
    has_overrides: bool,
}

impl<'a> PatchedStateObject<'a> {
    /// Construct a top-level overlay where entries in `patch` override matching
    /// keys in `base` and new keys in `patch` are appended (or merged in sorted
    /// order when `!serde_json_preserves_order()`).
    #[must_use]
    pub fn new(base: StateObjectRef<'a>, patch: StateObjectRef<'a>) -> Self {
        let mut extra_patch_entries = Vec::new();
        let mut has_overrides = false;
        let mut extra_sorted = true;
        let mut prev_extra_key: Option<&'a str> = None;

        let mut push_extra = |key: &'a str, raw: Option<&'a str>, value: StateRef<'a>| {
            if let Some(prev) = prev_extra_key {
                if key < prev {
                    extra_sorted = false;
                }
            }
            prev_extra_key = Some(key);
            extra_patch_entries.push(PatchedEntry { key, raw, value });
        };

        #[cfg(feature = "serde-json")]
        let handled_json_patch = if let Some(patch_map) = patch.as_json_map() {
            for (key, value) in patch_map {
                let key = key.as_str();
                if base.contains_key(key) {
                    has_overrides = true;
                } else {
                    push_extra(key, None, StateRef::from_json_value(value));
                }
            }
            true
        } else {
            false
        };
        #[cfg(not(feature = "serde-json"))]
        let handled_json_patch = false;
        if handled_json_patch {
            // Already populated from serde_json::Map above.
        } else if patch.is_tape() && patch.len() <= crate::TAPE_LINEAR_OBJECT_MAX {
            // Small tape patches have O(1) slice-backed `entry_at`; looping directly
            // avoids `dyn FnMut` indirect calls on tiny override-only patches.
            for index in 0..patch.len() {
                if let Some((key, value)) = patch.entry_at(index) {
                    if base.contains_key(key) {
                        has_overrides = true;
                    } else {
                        push_extra(key, patch.get_compact_raw_json(key), value);
                    }
                }
            }
        } else {
            let mut collect = |key: &'a str, raw: Option<&'a str>, value: StateRef<'a>| {
                if base.contains_key(key) {
                    has_overrides = true;
                } else {
                    push_extra(key, raw, value);
                }
            };
            if !patch.for_each_entry_with_raw(&mut collect) {
                patch.for_each_entry(&mut |key, value| collect(key, None, value));
            }
        }

        if extra_patch_entries.len() > 1 && !extra_sorted && !serde_json_preserves_order() {
            crate::small_sort::sort_unstable_by(&mut extra_patch_entries, |a, b| a.key.cmp(b.key));
        }

        Self {
            base,
            patch,
            extra_patch_entries,
            has_overrides,
        }
    }

    #[inline]
    fn override_or(&self, key: &str, base_val: StateRef<'a>) -> StateRef<'a> {
        if self.has_overrides {
            self.patch.get(key).unwrap_or(base_val)
        } else {
            base_val
        }
    }

    fn pick_merged_entry(&self, bi: usize, ei: usize) -> Option<(&'a str, StateRef<'a>)> {
        let extras = self.extra_patch_entries.as_slice();
        if bi == self.base.len() {
            return extras.get(ei).map(|e| (e.key, e.value));
        }
        let (base_key, base_val) = self.base.entry_at(bi)?;
        if let Some(extra) = extras.get(ei) {
            if extra.key < base_key {
                return Some((extra.key, extra.value));
            }
        }
        Some((base_key, self.override_or(base_key, base_val)))
    }

    /// O(log(min(B, E))) k-th merged entry lookup for tape-backed bases whose
    /// members are guaranteed sorted when `!serde_json_preserves_order()`.
    fn sorted_tape_entry_at(&self, index: usize) -> Option<(&'a str, StateRef<'a>)> {
        let base_len = self.base.len();
        let extras = self.extra_patch_entries.as_slice();
        let extra_len = extras.len();
        let mut lo = index.saturating_sub(base_len);
        let mut hi = index.min(extra_len);
        while lo <= hi {
            let ei = lo + (hi - lo) / 2;
            let bi = index - ei;
            if ei < extra_len && bi > 0 {
                let prev_base_key = self.base.entry_at(bi - 1).map_or("", |(k, _)| k);
                if extras[ei].key < prev_base_key {
                    lo = ei + 1;
                    continue;
                }
            }
            if ei > 0 && bi < base_len {
                let cur_base_key = self.base.entry_at(bi).map_or("", |(k, _)| k);
                if cur_base_key < extras[ei - 1].key {
                    hi = ei - 1;
                    continue;
                }
            }
            return self.pick_merged_entry(bi, ei);
        }
        None
    }

    #[cfg(feature = "serde-json")]
    fn sorted_json_entry_at(
        &self,
        map: &'a serde_json::Map<String, serde_json::Value>,
        index: usize,
    ) -> Option<(&'a str, StateRef<'a>)> {
        let extras = self.extra_patch_entries.as_slice();
        let mut ei = 0usize;
        let mut pos = 0usize;
        for (base_key, base_val) in map {
            let key = base_key.as_str();
            while ei < extras.len() && extras[ei].key < key {
                if pos == index {
                    return Some((extras[ei].key, extras[ei].value));
                }
                ei += 1;
                pos += 1;
            }
            if pos == index {
                return Some((
                    key,
                    self.override_or(key, StateRef::from_json_value(base_val)),
                ));
            }
            pos += 1;
        }
        index
            .checked_sub(pos)
            .and_then(|off| ei.checked_add(off))
            .and_then(|i| extras.get(i))
            .map(|e| (e.key, e.value))
    }

    fn sorted_dyn_entry_at(&self, index: usize) -> Option<(&'a str, StateRef<'a>)> {
        let extras = self.extra_patch_entries.as_slice();
        let mut ei = 0usize;
        let mut pos = 0usize;
        let mut found = None;
        self.base.for_each_entry(&mut |key, base_val| {
            if found.is_some() {
                return;
            }
            while ei < extras.len() && extras[ei].key < key {
                if pos == index {
                    found = Some((extras[ei].key, extras[ei].value));
                    return;
                }
                ei += 1;
                pos += 1;
            }
            if pos == index {
                found = Some((key, self.override_or(key, base_val)));
                return;
            }
            pos += 1;
        });
        if found.is_some() {
            return found;
        }
        index
            .checked_sub(pos)
            .and_then(|off| ei.checked_add(off))
            .and_then(|i| extras.get(i))
            .map(|e| (e.key, e.value))
    }
}

impl StateSource for PatchedStateObject<'_> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_object(self)
    }
}

impl<'s> StateObject for PatchedStateObject<'s> {
    #[inline]
    fn state_len(&self) -> usize {
        self.base.len() + self.extra_patch_entries.len()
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
        if index >= self.state_len() {
            return None;
        }
        if self.extra_patch_entries.is_empty() || serde_json_preserves_order() {
            let base_len = self.base.len();
            return if index < base_len {
                let (key, base_val) = self.base.entry_at(index)?;
                Some((key, self.override_or(key, base_val)))
            } else {
                let extra = self.extra_patch_entries.get(index - base_len)?;
                Some((extra.key, extra.value))
            };
        }
        if self.base.is_tape() {
            return self.sorted_tape_entry_at(index);
        }
        #[cfg(feature = "serde-json")]
        if let Some(map) = self.base.as_json_map() {
            return self.sorted_json_entry_at(map, index);
        }
        self.sorted_dyn_entry_at(index)
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        let merge_sorted = !self.extra_patch_entries.is_empty() && !serde_json_preserves_order();
        let extras = self.extra_patch_entries.as_slice();
        let mut ei = 0usize;
        self.base.for_each_entry(&mut |key, base_val| {
            if merge_sorted {
                while ei < extras.len() && extras[ei].key < key {
                    visitor(extras[ei].key, extras[ei].value);
                    ei += 1;
                }
            }
            visitor(key, self.override_or(key, base_val));
        });
        for extra in &extras[ei..] {
            visitor(extra.key, extra.value);
        }
    }

    fn state_for_each_entry_with_raw<'a>(
        &'a self,
        visitor: &mut dyn FnMut(&'a str, Option<&'a str>, StateRef<'a>),
    ) {
        let merge_sorted = !self.extra_patch_entries.is_empty() && !serde_json_preserves_order();
        let extras = self.extra_patch_entries.as_slice();
        let mut ei = 0usize;
        let mut emit_base = |key: &'s str, base_raw: Option<&'s str>, base_val: StateRef<'s>| {
            if merge_sorted {
                while ei < extras.len() && extras[ei].key < key {
                    let extra = &extras[ei];
                    visitor(extra.key, extra.raw, extra.value);
                    ei += 1;
                }
            }
            if self.has_overrides {
                if let Some((pval, praw)) = self.patch.get_with_raw(key) {
                    visitor(key, praw, pval);
                    return;
                }
            }
            visitor(key, base_raw, base_val);
        };
        if !self.base.for_each_entry_with_raw(&mut emit_base) {
            self.base.for_each_entry(&mut |key, base_val| {
                emit_base(key, None, base_val);
            });
        }
        for extra in &extras[ei..] {
            visitor(extra.key, extra.raw, extra.value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{find_state_by_dotted_path, JsonTapeBuf, OwnedJsonTape};
    use serde_json::{json, Map, Value};

    struct UnsortedDynObject {
        entries: Vec<(String, Value)>,
    }

    impl StateSource for UnsortedDynObject {
        fn as_state_ref(&self) -> StateRef<'_> {
            StateRef::from_object(self)
        }
    }

    impl StateObject for UnsortedDynObject {
        fn state_len(&self) -> usize {
            self.entries.len()
        }

        fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
            self.entries
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| StateRef::from_json_value(v))
        }

        fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
            self.entries
                .get(index)
                .map(|(k, v)| (k.as_str(), StateRef::from_json_value(v)))
        }

        fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
            for (k, v) in &self.entries {
                visitor(k.as_str(), StateRef::from_json_value(v));
            }
        }
    }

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

        assert!(patched.extra_patch_entries.is_empty());
        assert!(patched.has_overrides);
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

    #[test]
    fn patched_state_handles_empty_base_empty_patch_and_null_overrides() {
        let empty = json!({});
        let nonempty = json!({"a": 1, "b": {"nested": true}});
        let null_patch = json!({"a": null, "c": null});

        // Empty patch over non-empty base.
        let p1 = PatchedStateObject::new(
            nonempty.as_state_ref().as_object().expect("base"),
            empty.as_state_ref().as_object().expect("patch"),
        );
        assert_eq!(p1.state_len(), 2);
        assert!(p1.extra_patch_entries.is_empty());
        assert!(!p1.has_overrides);
        assert_eq!(p1.state_get("a").and_then(StateRef::as_i64), Some(1));

        // Non-empty patch over empty base (no overrides).
        let p2 = PatchedStateObject::new(
            empty.as_state_ref().as_object().expect("base"),
            nonempty.as_state_ref().as_object().expect("patch"),
        );
        assert_eq!(p2.state_len(), 2);
        assert!(!p2.has_overrides);
        assert_eq!(p2.state_entry_at(0).map(|(k, _)| k), Some("a"));
        assert_eq!(p2.state_entry_at(1).map(|(k, _)| k), Some("b"));
        assert!(p2.state_entry_at(2).is_none());

        // Null override replaces non-null base value while remaining present.
        let p3 = PatchedStateObject::new(
            nonempty.as_state_ref().as_object().expect("base"),
            null_patch.as_state_ref().as_object().expect("patch"),
        );
        assert_eq!(p3.state_len(), 3);
        assert!(p3.state_contains_key("a"));
        assert!(p3.state_get("a").is_some_and(StateRef::is_null));
        assert!(p3.state_contains_key("c"));
        assert!(p3.state_get("c").is_some_and(StateRef::is_null));
        assert_eq!(
            serde_json::to_value(p3.as_state_ref()).expect("serialize"),
            json!({"a": null, "b": {"nested": true}, "c": null})
        );
    }

    #[test]
    fn patched_state_handles_duplicate_json_keys_in_base_and_patch() {
        let base = OwnedJsonTape::parse_str(r#"{"a":1,"b":2,"a":10}"#).expect("base tape");
        let patch = OwnedJsonTape::parse_str(r#"{"b":20,"c":3,"b":200,"c":30}"#).expect("patch");
        let base_t = base.as_tape();
        let patch_t = patch.as_tape();
        let patched = PatchedStateObject::new(
            base_t.root().as_object().expect("base"),
            patch_t.root().as_object().expect("patch"),
        );

        assert_eq!(patched.state_len(), 3);
        assert_eq!(patched.state_get("a").and_then(StateRef::as_i64), Some(10));
        assert_eq!(patched.state_get("b").and_then(StateRef::as_i64), Some(200));
        assert_eq!(patched.state_get("c").and_then(StateRef::as_i64), Some(30));

        let mut raw_entries = Vec::new();
        patched.state_for_each_entry_with_raw(&mut |k, raw, v| {
            raw_entries.push((k.to_owned(), raw.map(str::to_owned), v.to_value()));
        });
        assert_eq!(
            raw_entries,
            vec![
                ("a".to_owned(), Some("10".to_owned()), json!(10)),
                ("b".to_owned(), Some("200".to_owned()), json!(200)),
                ("c".to_owned(), Some("30".to_owned()), json!(30)),
            ]
        );
    }

    #[test]
    fn patched_state_json_base_with_tape_patch_preserves_all_entries_in_raw_visit() {
        let base_val = json!({"a": 1, "b": "base_b", "d": 4});
        let patch_tape = OwnedJsonTape::parse_str(r#"{"b":"patch_b","c":3}"#).expect("patch tape");
        let patch_t = patch_tape.as_tape();
        let patched = PatchedStateObject::new(
            base_val.as_state_ref().as_object().expect("base"),
            patch_t.root().as_object().expect("patch"),
        );

        assert!(patched.state_supports_raw_json());
        let mut entries = Vec::new();
        patched.state_for_each_entry_with_raw(&mut |k, raw, v| {
            entries.push((k.to_owned(), raw.map(str::to_owned), v.to_value()));
        });
        let expected = if serde_json_preserves_order() {
            vec![
                ("a".to_owned(), None, json!(1)),
                (
                    "b".to_owned(),
                    Some("\"patch_b\"".to_owned()),
                    json!("patch_b"),
                ),
                ("d".to_owned(), None, json!(4)),
                ("c".to_owned(), Some("3".to_owned()), json!(3)),
            ]
        } else {
            vec![
                ("a".to_owned(), None, json!(1)),
                (
                    "b".to_owned(),
                    Some("\"patch_b\"".to_owned()),
                    json!("patch_b"),
                ),
                ("c".to_owned(), Some("3".to_owned()), json!(3)),
                ("d".to_owned(), None, json!(4)),
            ]
        };
        assert_eq!(entries, expected);
    }

    #[test]
    fn patched_state_unsorted_dyn_objects_and_nested_overlay_parity() {
        let base_dyn = UnsortedDynObject {
            entries: vec![
                ("m".to_owned(), json!(1)),
                ("b".to_owned(), json!(2)),
                ("z".to_owned(), json!(3)),
            ],
        };
        let patch_dyn = UnsortedDynObject {
            entries: vec![
                ("y".to_owned(), json!(4)),
                ("a".to_owned(), json!(5)),
                ("b".to_owned(), json!(20)),
            ],
        };
        let layer1 = PatchedStateObject::new(
            base_dyn.as_state_ref().as_object().expect("base"),
            patch_dyn.as_state_ref().as_object().expect("patch"),
        );

        let mut visited = Vec::new();
        layer1.state_for_each_entry(&mut |k, v| visited.push((k.to_owned(), v.to_value())));
        let by_index: Vec<(String, Value)> = (0..layer1.state_len())
            .map(|i| {
                let (k, v) = layer1.state_entry_at(i).expect("entry_at in bounds");
                (k.to_owned(), v.to_value())
            })
            .collect();
        assert_eq!(visited, by_index);
        assert!(layer1.state_entry_at(layer1.state_len()).is_none());

        // Nest a second PatchedStateObject on top of layer1.
        let patch2 = json!({"a": 50, "c": 99});
        let layer2 = PatchedStateObject::new(
            layer1.as_state_ref().as_object().expect("layer1"),
            patch2.as_state_ref().as_object().expect("patch2"),
        );
        assert_eq!(layer2.state_len(), 6);
        assert_eq!(layer2.state_get("a").and_then(StateRef::as_i64), Some(50));
        assert_eq!(layer2.state_get("b").and_then(StateRef::as_i64), Some(20));
        assert_eq!(layer2.state_get("c").and_then(StateRef::as_i64), Some(99));
        assert_eq!(layer2.state_get("z").and_then(StateRef::as_i64), Some(3));
    }

    #[test]
    fn patched_state_large_object_full_parity_across_json_and_tape() {
        const BASE_N: usize = 600;
        const OVERRIDE_N: usize = 200;
        const EXTRA_N: usize = 250;

        let mut base_map = Map::with_capacity(BASE_N);
        let mut expected_map = Map::with_capacity(BASE_N + EXTRA_N);
        for i in 0..BASE_N {
            let key = format!("k_{:04}", i * 2);
            let val = json!({"id": i, "src": "base"});
            base_map.insert(key.clone(), val.clone());
            expected_map.insert(key, val);
        }

        let mut patch_map = Map::with_capacity(OVERRIDE_N + EXTRA_N);
        for i in 0..OVERRIDE_N {
            let key = format!("k_{:04}", i * 6);
            let val = json!({"id": i, "src": "patch"});
            patch_map.insert(key.clone(), val.clone());
            expected_map.insert(key, val);
        }
        for i in 0..EXTRA_N {
            // Interleave new keys before, between, and after base keys.
            let key = if i < 20 {
                format!("a_{i:04}")
            } else if i < 220 {
                format!("k_{:04}", i * 2 + 1)
            } else {
                format!("z_{i:04}")
            };
            let val = json!(i);
            patch_map.insert(key.clone(), val.clone());
            expected_map.insert(key, val);
        }

        let base_val = Value::Object(base_map);
        let patch_val = Value::Object(patch_map);
        let expected_entries: Vec<(String, Value)> = expected_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let base_tape =
            OwnedJsonTape::parse_str(&serde_json::to_string(&base_val).expect("ser base"))
                .expect("base tape");
        let patch_tape =
            OwnedJsonTape::parse_str(&serde_json::to_string(&patch_val).expect("ser patch"))
                .expect("patch tape");
        let base_t = base_tape.as_tape();
        let patch_t = patch_tape.as_tape();

        let pairs = [
            (
                base_val.as_state_ref().as_object().expect("json base"),
                patch_val.as_state_ref().as_object().expect("json patch"),
            ),
            (
                base_t.root().as_object().expect("tape base"),
                patch_t.root().as_object().expect("tape patch"),
            ),
            (
                base_val.as_state_ref().as_object().expect("json base"),
                patch_t.root().as_object().expect("tape patch"),
            ),
            (
                base_t.root().as_object().expect("tape base"),
                patch_val.as_state_ref().as_object().expect("json patch"),
            ),
        ];

        for (base_obj, patch_obj) in pairs {
            let patched = PatchedStateObject::new(base_obj, patch_obj);
            assert_eq!(patched.state_len(), expected_entries.len());

            let mut via_iter = Vec::with_capacity(expected_entries.len());
            patched.state_for_each_entry(&mut |k, v| via_iter.push((k.to_owned(), v.to_value())));
            assert_eq!(via_iter, expected_entries);

            let mut via_raw = Vec::with_capacity(expected_entries.len());
            patched.state_for_each_entry_with_raw(&mut |k, raw, v| {
                if let Some(raw_json) = raw {
                    let parsed: Value = serde_json::from_str(raw_json).expect("valid compact raw");
                    assert_eq!(parsed, v.to_value());
                }
                via_raw.push((k.to_owned(), v.to_value()));
            });
            assert_eq!(via_raw, expected_entries);

            for (idx, (exp_k, exp_v)) in expected_entries.iter().enumerate() {
                let (got_k, got_v) = patched.state_entry_at(idx).expect("entry_at in bounds");
                assert_eq!(got_k, exp_k.as_str(), "key mismatch at index {idx}");
                assert_eq!(got_v.to_value(), *exp_v, "val mismatch at index {idx}");
                assert!(patched.state_contains_key(exp_k));
                assert_eq!(
                    patched.state_get(exp_k).map(StateRef::to_value),
                    Some(exp_v.clone())
                );
            }
            assert!(patched.state_entry_at(expected_entries.len()).is_none());
            assert!(!patched.state_contains_key("definitely_missing_key"));
        }
    }

    #[test]
    fn patched_state_new_and_for_each_never_call_entry_at() {
        use std::cell::Cell;

        struct CountingObject {
            map: Map<String, Value>,
            entry_at_calls: Cell<usize>,
        }

        impl StateSource for CountingObject {
            fn as_state_ref(&self) -> StateRef<'_> {
                StateRef::from_object(self)
            }
        }

        impl StateObject for CountingObject {
            fn state_len(&self) -> usize {
                self.map.len()
            }

            fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
                self.map.get(key).map(StateRef::from_json_value)
            }

            fn state_contains_key(&self, key: &str) -> bool {
                self.map.contains_key(key)
            }

            fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
                self.entry_at_calls.set(self.entry_at_calls.get() + 1);
                self.map
                    .iter()
                    .nth(index)
                    .map(|(k, v)| (k.as_str(), StateRef::from_json_value(v)))
            }

            fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
                for (k, v) in &self.map {
                    visitor(k.as_str(), StateRef::from_json_value(v));
                }
            }
        }

        let mut base_map = Map::new();
        for i in 0..100 {
            base_map.insert(format!("k_{i:03}"), json!(i));
        }
        let mut patch_map = Map::new();
        for i in 0..30 {
            patch_map.insert(format!("k_{i:03}"), json!(i + 1000));
            patch_map.insert(format!("z_{i:03}"), json!(i));
        }

        let base = CountingObject {
            map: base_map,
            entry_at_calls: Cell::new(0),
        };
        let patch = CountingObject {
            map: patch_map,
            entry_at_calls: Cell::new(0),
        };

        let patched = PatchedStateObject::new(
            base.as_state_ref().as_object().expect("base"),
            patch.as_state_ref().as_object().expect("patch"),
        );
        let mut visited = 0usize;
        patched.state_for_each_entry(&mut |_, _| visited += 1);
        assert_eq!(visited, 130);

        let mut visited_raw = 0usize;
        patched.state_for_each_entry_with_raw(&mut |_, _, _| visited_raw += 1);
        assert_eq!(visited_raw, 130);

        assert_eq!(
            base.entry_at_calls.get(),
            0,
            "PatchedStateObject::new and for_each must not call base.entry_at"
        );
        assert_eq!(
            patch.entry_at_calls.get(),
            0,
            "PatchedStateObject::new and for_each must not call patch.entry_at"
        );
    }
}
