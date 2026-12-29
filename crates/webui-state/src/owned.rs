// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compact owned JSON state value (`OwnedValue` / `OwnedObject`) backed by
//! flat `Vec` storage instead of `BTreeMap<String, serde_json::Value>`.

use crate::json_writer::write_state_ref_json;
use crate::serde_json_preserves_order;
use crate::source::{
    float_equals_i64, float_equals_u64, StateArrayRef, StateKind, StateObject, StateRef,
    StateSource,
};
use crate::tape::{with_thread_local_tape, TapeError};

/// Compact finite JSON number representation independent of `serde_json::Number`.
#[derive(Clone, Debug)]
pub enum OwnedNumber {
    Int(i64),
    Uint(u64),
    Float(f64),
}

impl OwnedNumber {
    /// Construct from a finite `f64`, returning `None` for `NaN`/`±Infinity`.
    #[must_use]
    #[inline]
    pub fn from_f64(value: f64) -> Option<Self> {
        value.is_finite().then_some(Self::Float(value))
    }

    /// Return this number as `f64`.
    #[must_use]
    #[inline]
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Int(i) => Some(i as f64),
            Self::Uint(u) => Some(u as f64),
            Self::Float(f) => Some(f),
        }
    }

    /// Return this number as `i64` if representable without loss.
    #[must_use]
    #[inline]
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int(i) => Some(i),
            Self::Uint(u) => i64::try_from(u).ok(),
            Self::Float(_) => None,
        }
    }

    /// Return this number as `u64` if representable without loss.
    #[must_use]
    #[inline]
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::Uint(u) => Some(u),
            Self::Int(i) => u64::try_from(i).ok(),
            Self::Float(_) => None,
        }
    }

    /// Append canonical JSON bytes for this number into `out`.
    #[inline]
    pub fn write_json(&self, out: &mut Vec<u8>) {
        match *self {
            Self::Int(i) => crate::json_writer::write_json_i64(out, i),
            Self::Uint(u) => crate::json_writer::write_json_u64(out, u),
            Self::Float(f) => crate::json_writer::write_json_f64(out, f),
        }
    }
}

impl PartialEq for OwnedNumber {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (&Self::Int(a), &Self::Int(b)) => a == b,
            (&Self::Uint(a), &Self::Uint(b)) => a == b,
            (&Self::Int(a), &Self::Uint(b)) | (&Self::Uint(b), &Self::Int(a)) => {
                u64::try_from(a).is_ok_and(|u| u == b)
            }
            (&Self::Float(a), &Self::Float(b)) => a.to_bits() == b.to_bits(),
            _ => false,
        }
    }
}

impl Eq for OwnedNumber {}

impl std::hash::Hash for OwnedNumber {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match *self {
            Self::Int(i) if i >= 0 => {
                0u8.hash(state);
                i.cast_unsigned().hash(state);
            }
            Self::Int(i) => {
                1u8.hash(state);
                i.hash(state);
            }
            Self::Uint(u) => {
                0u8.hash(state);
                u.hash(state);
            }
            Self::Float(f) => {
                2u8.hash(state);
                f.to_bits().hash(state);
            }
        }
    }
}

impl std::fmt::Display for OwnedNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut buf = Vec::with_capacity(32);
        self.write_json(&mut buf);
        f.write_str(std::str::from_utf8(&buf).unwrap_or("0"))
    }
}

impl From<i32> for OwnedNumber {
    #[inline]
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<i64> for OwnedNumber {
    #[inline]
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u32> for OwnedNumber {
    #[inline]
    fn from(v: u32) -> Self {
        Self::Uint(u64::from(v))
    }
}

impl From<u64> for OwnedNumber {
    #[inline]
    fn from(v: u64) -> Self {
        Self::Uint(v)
    }
}

impl From<usize> for OwnedNumber {
    #[inline]
    fn from(v: usize) -> Self {
        Self::Uint(v as u64)
    }
}

/// Threshold below which [`OwnedObject`] scans keys linearly.
const LINEAR_SCAN_MAX: usize = 12;

/// Compact owned JSON value independent of `serde_json::Value`.
///
/// Objects store entries in a contiguous `Vec<(Box<str>, OwnedValue)>` kept in
/// canonical sorted order (or insertion order when `serde_json/preserve_order`
/// is active), avoiding `BTreeMap` code-size and per-node allocation overhead.
#[derive(Clone, Debug, Default)]
pub enum OwnedValue {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(Box<str>),
    Array(Vec<OwnedValue>),
    Object(OwnedObject),
}

impl PartialEq for OwnedValue {
    fn eq(&self, other: &Self) -> bool {
        self.as_state_ref().value_equals(other.as_state_ref())
    }
}

/// Owned JSON object backed by a contiguous `Vec<(Box<str>, OwnedValue)>`.
#[derive(Clone, Debug, Default)]
pub struct OwnedObject {
    entries: Vec<(Box<str>, OwnedValue)>,
    sorted: bool,
}

impl PartialEq for OwnedObject {
    fn eq(&self, other: &Self) -> bool {
        self.as_state_ref().value_equals(other.as_state_ref())
    }
}

impl OwnedObject {
    /// Construct an empty owned object.
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            sorted: true,
        }
    }

    /// Construct an empty owned object with preallocated capacity.
    #[must_use]
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            sorted: true,
        }
    }

    /// Number of key-value entries in this object.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if this object has no entries.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Borrow all `(key, value)` pairs in canonical order.
    #[must_use]
    #[inline]
    pub fn entries(&self) -> &[(Box<str>, OwnedValue)] {
        &self.entries
    }

    /// Mutably borrow all `(key, value)` pairs.
    #[must_use]
    #[inline]
    pub fn entries_mut(&mut self) -> &mut Vec<(Box<str>, OwnedValue)> {
        &mut self.entries
    }

    /// Look up the index of `key`.
    #[inline]
    fn find_index(&self, key: &str) -> Option<usize> {
        if self.entries.len() <= LINEAR_SCAN_MAX || !self.sorted {
            return self.entries.iter().position(|(k, _)| k.as_ref() == key);
        }
        self.entries
            .binary_search_by(|(k, _)| k.as_ref().cmp(key))
            .ok()
    }

    /// Look up a value by key.
    #[must_use]
    #[inline]
    pub fn get(&self, key: &str) -> Option<&OwnedValue> {
        let idx = self.find_index(key)?;
        self.entries.get(idx).map(|(_, v)| v)
    }

    /// Mutably look up a value by key.
    #[must_use]
    #[inline]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut OwnedValue> {
        let idx = self.find_index(key)?;
        self.entries.get_mut(idx).map(|(_, v)| v)
    }

    /// Returns `true` when `key` is present.
    #[must_use]
    #[inline]
    pub fn contains_key(&self, key: &str) -> bool {
        self.find_index(key).is_some()
    }

    /// Insert or replace `key` with `value`, maintaining sorted order unless
    /// `serde_json_preserves_order()` is active.
    pub fn insert(&mut self, key: impl Into<Box<str>>, value: OwnedValue) -> Option<OwnedValue> {
        let key: Box<str> = key.into();
        if serde_json_preserves_order() {
            if let Some(idx) = self
                .entries
                .iter()
                .position(|(k, _)| k.as_ref() == key.as_ref())
            {
                return Some(std::mem::replace(&mut self.entries[idx].1, value));
            }
            if let Some((last_k, _)) = self.entries.last() {
                if key.as_ref() < last_k.as_ref() {
                    self.sorted = false;
                }
            }
            self.entries.push((key, value));
            return None;
        }
        match self
            .entries
            .binary_search_by(|(k, _)| k.as_ref().cmp(key.as_ref()))
        {
            Ok(idx) => Some(std::mem::replace(&mut self.entries[idx].1, value)),
            Err(idx) => {
                self.entries.insert(idx, (key, value));
                None
            }
        }
    }

    /// Remove and return the value associated with `key`, if present.
    pub fn remove(&mut self, key: &str) -> Option<OwnedValue> {
        let idx = self.find_index(key)?;
        Some(self.entries.remove(idx).1)
    }

    /// Iterate over `(key, value)` pairs.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (&str, &OwnedValue)> {
        self.entries.iter().map(|(k, v)| (k.as_ref(), v))
    }

    /// Consume into an iterator of `(Box<str>, OwnedValue)`.
    #[inline]
    pub fn into_entries(self) -> Vec<(Box<str>, OwnedValue)> {
        self.entries
    }
}

impl StateObject for OwnedObject {
    #[inline]
    fn state_len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        self.get(key).map(StateSource::as_state_ref)
    }

    #[inline]
    fn state_contains_key(&self, key: &str) -> bool {
        self.contains_key(key)
    }

    #[inline]
    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        self.entries
            .get(index)
            .map(|(k, v)| (k.as_ref(), v.as_state_ref()))
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        for (k, v) in &self.entries {
            visitor(k.as_ref(), v.as_state_ref());
        }
    }
}

impl StateSource for OwnedObject {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_object(self)
    }
}

impl OwnedValue {
    /// Parse a JSON string into an [`OwnedValue`] via [`crate::JsonTape`].
    pub fn from_json_str(input: &str) -> Result<Self, TapeError> {
        with_thread_local_tape(input, |tape| tape.root().to_owned_value())
    }

    /// Materialize any [`StateRef`] into an [`OwnedValue`] iteratively.
    #[must_use]
    pub fn from_state_ref(value: StateRef<'_>) -> Self {
        let mut stack = Vec::new();
        let Some(completed) = enter_to_owned(value, &mut stack) else {
            return drain_to_owned_stack(stack);
        };
        if stack.is_empty() {
            return completed;
        }
        Self::Null
    }

    /// Serialize this value as compact canonical JSON bytes into `out`.
    #[inline]
    pub fn write_json_into(&self, out: &mut Vec<u8>) {
        write_state_ref_json(out, self.as_state_ref());
    }

    /// Serialize this value as a compact canonical JSON string.
    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut buf = Vec::new();
        self.write_json_into(&mut buf);
        String::from_utf8(buf).unwrap_or_default()
    }

    /// Borrow the underlying string if this is [`OwnedValue::Str`].
    #[must_use]
    #[inline]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    /// Return `f64` if this is a numeric value.
    #[must_use]
    #[inline]
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Int(i) => Some(i as f64),
            Self::Uint(u) => Some(u as f64),
            Self::Float(f) => Some(f),
            _ => None,
        }
    }

    /// Borrow the underlying object if this is [`OwnedValue::Object`].
    #[must_use]
    #[inline]
    pub fn as_object(&self) -> Option<&OwnedObject> {
        match self {
            Self::Object(obj) => Some(obj),
            _ => None,
        }
    }

    /// Mutably borrow the underlying object if this is [`OwnedValue::Object`].
    #[must_use]
    #[inline]
    pub fn as_object_mut(&mut self) -> Option<&mut OwnedObject> {
        match self {
            Self::Object(obj) => Some(obj),
            _ => None,
        }
    }

    /// Borrow the underlying array slice if this is [`OwnedValue::Array`].
    #[must_use]
    #[inline]
    pub fn as_array(&self) -> Option<&[OwnedValue]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    /// Mutably borrow the underlying array if this is [`OwnedValue::Array`].
    #[must_use]
    #[inline]
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<OwnedValue>> {
        match self {
            Self::Array(arr) => Some(arr),
            _ => None,
        }
    }

    /// Look up a member by key if this is an object.
    #[must_use]
    #[inline]
    pub fn get(&self, key: &str) -> Option<&OwnedValue> {
        self.as_object()?.get(key)
    }

    /// Convert to `serde_json::Value` when the `serde-json` feature is enabled.
    #[cfg(feature = "serde-json")]
    #[must_use]
    pub fn to_serde_value(&self) -> serde_json::Value {
        self.as_state_ref().to_value()
    }

    /// Construct from a borrowed `serde_json::Value` when `serde-json` is enabled.
    #[cfg(feature = "serde-json")]
    #[must_use]
    pub fn from_serde_value(value: &serde_json::Value) -> Self {
        Self::from_state_ref(StateRef::from_json_value(value))
    }

    /// Compare two numeric representations without losing 64-bit integer precision.
    #[must_use]
    #[inline]
    pub fn numeric_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (&Self::Int(a), &Self::Int(b)) => a == b,
            (&Self::Uint(a), &Self::Uint(b)) => a == b,
            (&Self::Int(a), &Self::Uint(b)) | (&Self::Uint(b), &Self::Int(a)) => {
                u64::try_from(a).is_ok_and(|u| u == b)
            }
            (&Self::Float(a), &Self::Float(b)) => a == b,
            (&Self::Float(f), &Self::Int(i)) | (&Self::Int(i), &Self::Float(f)) => {
                float_equals_i64(f, i)
            }
            (&Self::Float(f), &Self::Uint(u)) | (&Self::Uint(u), &Self::Float(f)) => {
                float_equals_u64(f, u)
            }
            _ => false,
        }
    }
}

impl StateSource for OwnedValue {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        match self {
            Self::Null => StateRef::null(),
            Self::Bool(b) => StateRef::bool(*b),
            Self::Int(i) => StateRef::int(*i),
            Self::Uint(u) => StateRef::uint(*u),
            Self::Float(f) => StateRef::float(*f),
            Self::Str(s) => StateRef::str(s.as_ref()),
            Self::Array(arr) => StateRef::from_array(arr),
            Self::Object(obj) => StateRef::from_object(obj),
        }
    }
}

impl From<bool> for OwnedValue {
    #[inline]
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for OwnedValue {
    #[inline]
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u64> for OwnedValue {
    #[inline]
    fn from(v: u64) -> Self {
        Self::Uint(v)
    }
}

impl From<usize> for OwnedValue {
    #[inline]
    fn from(v: usize) -> Self {
        Self::Uint(v as u64)
    }
}

impl From<f64> for OwnedValue {
    #[inline]
    fn from(v: f64) -> Self {
        if v.is_finite() {
            Self::Float(v)
        } else {
            Self::Null
        }
    }
}

impl From<String> for OwnedValue {
    #[inline]
    fn from(v: String) -> Self {
        Self::Str(v.into_boxed_str())
    }
}

impl From<&str> for OwnedValue {
    #[inline]
    fn from(v: &str) -> Self {
        Self::Str(Box::from(v))
    }
}

impl From<Box<str>> for OwnedValue {
    #[inline]
    fn from(v: Box<str>) -> Self {
        Self::Str(v)
    }
}

impl From<Vec<OwnedValue>> for OwnedValue {
    #[inline]
    fn from(v: Vec<OwnedValue>) -> Self {
        Self::Array(v)
    }
}

impl From<OwnedObject> for OwnedValue {
    #[inline]
    fn from(v: OwnedObject) -> Self {
        Self::Object(v)
    }
}

enum OwnedBuildFrame<'a> {
    Array {
        arr: StateArrayRef<'a>,
        index: usize,
        out: Vec<OwnedValue>,
    },
    Object {
        entries: Vec<(&'a str, StateRef<'a>)>,
        index: usize,
        pending_key: Option<&'a str>,
        out: OwnedObject,
    },
}

fn enter_to_owned<'a>(
    value: StateRef<'a>,
    stack: &mut Vec<OwnedBuildFrame<'a>>,
) -> Option<OwnedValue> {
    match value.kind() {
        StateKind::Null => Some(OwnedValue::Null),
        StateKind::Bool(b) => Some(OwnedValue::Bool(b)),
        StateKind::Int(i) => Some(OwnedValue::Int(i)),
        StateKind::Uint(u) => Some(OwnedValue::Uint(u)),
        StateKind::Float(f) => Some(OwnedValue::from(f)),
        StateKind::Str(s) => Some(OwnedValue::Str(Box::from(s))),
        StateKind::Array(arr) => {
            stack.push(OwnedBuildFrame::Array {
                arr,
                index: 0,
                out: Vec::with_capacity(arr.len()),
            });
            None
        }
        StateKind::Object(obj) => {
            let len = obj.len();
            let mut entries = Vec::with_capacity(len);
            obj.for_each_entry(&mut |k, v| entries.push((k, v)));
            stack.push(OwnedBuildFrame::Object {
                entries,
                index: 0,
                pending_key: None,
                out: OwnedObject::with_capacity(len),
            });
            None
        }
    }
}

fn drain_to_owned_stack(mut stack: Vec<OwnedBuildFrame<'_>>) -> OwnedValue {
    let mut completed: Option<OwnedValue> = None;
    while let Some(top) = stack.last_mut() {
        if let Some(val) = completed.take() {
            match top {
                OwnedBuildFrame::Array { out, .. } => out.push(val),
                OwnedBuildFrame::Object {
                    pending_key, out, ..
                } => {
                    if let Some(key) = pending_key.take() {
                        out.insert(key, val);
                    }
                }
            }
        }
        match top {
            OwnedBuildFrame::Array { arr, index, .. } => {
                if let Some(item) = arr.get(*index) {
                    *index += 1;
                    completed = enter_to_owned(item, &mut stack);
                } else if let Some(OwnedBuildFrame::Array { out, .. }) = stack.pop() {
                    completed = Some(OwnedValue::Array(out));
                }
            }
            OwnedBuildFrame::Object {
                entries,
                index,
                pending_key,
                ..
            } => {
                if let Some(&(key, val)) = entries.get(*index) {
                    *index += 1;
                    *pending_key = Some(key);
                    completed = enter_to_owned(val, &mut stack);
                } else if let Some(OwnedBuildFrame::Object { out, .. }) = stack.pop() {
                    completed = Some(OwnedValue::Object(out));
                }
            }
        }
    }
    completed.unwrap_or(OwnedValue::Null)
}
