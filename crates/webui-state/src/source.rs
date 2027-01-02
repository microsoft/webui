// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-copy borrowed state abstraction (`StateRef`, `StateSource`, `StateObject`, `StateSeq`).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::Arc;

#[cfg(feature = "serde-json")]
use serde::ser::{SerializeMap, SerializeSeq};
#[cfg(feature = "serde-json")]
use serde::{Serialize, Serializer};
#[cfg(feature = "serde-json")]
use serde_json::{Map, Number, Value};

use crate::tape::{TapeObj, TapeSeq};

/// Objects with at most this many members are searched linearly on `serde_json::Map`.
///
/// State objects reached from templates are usually small records (list items,
/// nested settings). Comparing a handful of keys is cheaper than hashing or
/// tree-walking the lookup key.
#[cfg(feature = "serde-json")]
pub(crate) const LINEAR_MEMBER_LOOKUP_MAX: usize = 8;

#[cfg(feature = "serde-json")]
#[inline]
pub(crate) fn json_object_member<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    if map.len() <= LINEAR_MEMBER_LOOKUP_MAX {
        return map
            .iter()
            .find_map(|(name, value)| (name == key).then_some(value));
    }
    map.get(key)
}

/// Borrowed, copyable view of any WebUI template state value.
///
/// `StateRef` unifies `serde_json::Value`, zero-copy borrowed [`crate::JsonTape`]
/// values, and native Rust structs (`#[derive(WebUIState)]`) behind a compact
/// 24-byte `Copy` handle with zero heap allocations.
#[derive(Clone, Copy)]
pub struct StateRef<'a>(pub(crate) StateRefRepr<'a>);

#[derive(Clone, Copy)]
pub(crate) enum StateRefRepr<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(&'a str),
    /// Borrowed `serde_json::Value::Array`.
    #[cfg(feature = "serde-json")]
    JsonArray(&'a [Value]),
    /// Borrowed `serde_json::Value::Object`.
    #[cfg(feature = "serde-json")]
    JsonObject(&'a Map<String, Value>),
    TapeArray(TapeSeq<'a>),
    TapeObject(TapeObj<'a>),
    DynArray(&'a dyn StateSeq),
    DynObject(&'a dyn StateObject),
}

/// Public classification of a [`StateRef`] value.
#[derive(Clone, Copy)]
pub enum StateKind<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(&'a str),
    Array(StateArrayRef<'a>),
    Object(StateObjectRef<'a>),
}

/// Borrowed, copyable handle to an array/sequence in a state tree.
#[derive(Clone, Copy)]
pub struct StateArrayRef<'a>(pub(crate) StateArrayRepr<'a>);

#[derive(Clone, Copy)]
pub(crate) enum StateArrayRepr<'a> {
    #[cfg(feature = "serde-json")]
    Json(&'a [Value]),
    Tape(TapeSeq<'a>),
    Dyn(&'a dyn StateSeq),
}

/// Borrowed, copyable handle to an object/map in a state tree.
#[derive(Clone, Copy)]
pub struct StateObjectRef<'a>(pub(crate) StateObjectRepr<'a>);

#[derive(Clone, Copy)]
pub(crate) enum StateObjectRepr<'a> {
    #[cfg(feature = "serde-json")]
    Json(&'a Map<String, Value>),
    Tape(TapeObj<'a>),
    Dyn(&'a dyn StateObject),
}

/// Trait implemented by any value that can be read by WebUI templates and expressions
/// without converting into `serde_json::Value`.
pub trait StateSource {
    /// Borrow this value as a zero-copy [`StateRef`].
    #[must_use]
    fn as_state_ref(&self) -> StateRef<'_>;

    /// Borrow the underlying [`serde_json::Value`] directly when this source
    /// already is a `serde_json::Value`, avoiding cloning for legacy `&Value` hooks.
    #[cfg(feature = "serde-json")]
    #[must_use]
    #[inline]
    fn as_json_value(&self) -> Option<&Value> {
        None
    }
}

/// Trait implemented by map-like or struct-like state objects (`#[derive(WebUIState)]`).
///
/// Method names use the `state_` prefix so importing this trait never shadows
/// inherent or deref methods such as `.get()` or `.len()` on standard library
/// collections (`Vec`, `Box<[T]>`, `BTreeMap`, `HashMap`).
pub trait StateObject {
    /// Number of fields/entries exposed by this object.
    #[must_use]
    fn state_len(&self) -> usize;

    /// Returns `true` when this object exposes no fields/entries.
    #[must_use]
    fn state_is_empty(&self) -> bool {
        self.state_len() == 0
    }

    /// Look up a field/entry by exact key name.
    #[must_use]
    fn state_get(&self, key: &str) -> Option<StateRef<'_>>;

    /// Look up a field/entry along with its compact validated raw JSON span when available.
    ///
    /// # Contract
    ///
    /// When returning `Some((_, Some(raw)))`, `raw` **must** be a valid, compact
    /// RFC 8259 JSON value with no unescaped control characters, duplicate object
    /// keys, or non-canonical syntax. Consumers such as `webui-handler` emit `raw`
    /// verbatim into `<script id="webui-data">` after HTML script-boundary escaping
    /// only. Implementations that cannot uphold this invariant must return `None`
    /// for the raw span so callers fall back to `serde_json` serialization.
    #[must_use]
    fn state_get_with_raw(&self, key: &str) -> Option<(StateRef<'_>, Option<&str>)> {
        self.state_get(key).map(|value| (value, None))
    }

    /// Returns `true` when this object can yield compact validated raw JSON spans
    /// via [`Self::state_get_with_raw`] and [`Self::state_for_each_entry_with_raw`].
    #[must_use]
    fn state_supports_raw_json(&self) -> bool {
        false
    }

    /// Visit every `(key, compact_raw_value_opt, value)` entry in order without heap allocation.
    ///
    /// Any `Some(raw)` yielded to `visitor` must uphold the same compact RFC 8259
    /// JSON contract as [`Self::state_get_with_raw`].
    fn state_for_each_entry_with_raw<'a>(
        &'a self,
        visitor: &mut dyn FnMut(&'a str, Option<&'a str>, StateRef<'a>),
    ) {
        self.state_for_each_entry(&mut |key, value| visitor(key, None, value));
    }

    /// Returns `true` when `key` is present on this object.
    #[must_use]
    fn state_contains_key(&self, key: &str) -> bool {
        self.state_get(key).is_some()
    }

    /// Access the `index`-th `(key, value)` pair for deterministic iterative traversal.
    #[must_use]
    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)>;

    /// Visit every `(key, value)` entry in order without heap allocation.
    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        for index in 0..self.state_len() {
            if let Some((key, value)) = self.state_entry_at(index) {
                visitor(key, value);
            }
        }
    }
}

/// Trait implemented by slice-like or sequence-like state collections.
///
/// Method names use the `state_` prefix so importing this trait never shadows
/// inherent or deref methods such as `.get()` or `.len()` on `Box<[T]>` or `Vec<T>`.
pub trait StateSeq {
    /// Number of elements in the sequence.
    #[must_use]
    fn state_len(&self) -> usize;

    /// Returns `true` when the sequence has no elements.
    #[must_use]
    fn state_is_empty(&self) -> bool {
        self.state_len() == 0
    }

    /// Borrow the element at `index`, if in bounds.
    #[must_use]
    fn state_get(&self, index: usize) -> Option<StateRef<'_>>;
}

impl<'a> StateRef<'a> {
    /// Construct a `null` state reference.
    #[must_use]
    #[inline]
    pub const fn null() -> Self {
        Self(StateRefRepr::Null)
    }

    /// Construct a boolean state reference.
    #[must_use]
    #[inline]
    pub const fn bool(value: bool) -> Self {
        Self(StateRefRepr::Bool(value))
    }

    /// Construct a signed 64-bit integer state reference.
    #[must_use]
    #[inline]
    pub const fn int(value: i64) -> Self {
        Self(StateRefRepr::Int(value))
    }

    /// Construct an unsigned 64-bit integer state reference.
    #[must_use]
    #[inline]
    pub const fn uint(value: u64) -> Self {
        Self(StateRefRepr::Uint(value))
    }

    /// Construct a floating-point state reference.
    ///
    /// Non-finite values (`NaN`, `±Infinity`) map to [`StateRef::null`],
    /// matching JSON serialization semantics.
    #[must_use]
    #[inline]
    pub fn float(value: f64) -> Self {
        if value.is_finite() {
            Self(StateRefRepr::Float(value))
        } else {
            Self(StateRefRepr::Null)
        }
    }

    /// Construct a borrowed UTF-8 string state reference.
    #[must_use]
    #[inline]
    pub const fn str(value: &'a str) -> Self {
        Self(StateRefRepr::Str(value))
    }

    /// Construct a borrowed array state reference from any [`StateSeq`].
    #[must_use]
    #[inline]
    pub fn from_array(seq: &'a dyn StateSeq) -> Self {
        Self(StateRefRepr::DynArray(seq))
    }

    /// Construct a borrowed object state reference from any [`StateObject`].
    #[must_use]
    #[inline]
    pub fn from_object(obj: &'a dyn StateObject) -> Self {
        Self(StateRefRepr::DynObject(obj))
    }

    /// Wrap a [`StateArrayRef`] into a [`StateRef`].
    #[must_use]
    #[inline]
    pub fn from_array_ref(array: StateArrayRef<'a>) -> Self {
        match array.0 {
            #[cfg(feature = "serde-json")]
            StateArrayRepr::Json(slice) => Self(StateRefRepr::JsonArray(slice)),
            StateArrayRepr::Tape(seq) => Self(StateRefRepr::TapeArray(seq)),
            StateArrayRepr::Dyn(seq) => Self(StateRefRepr::DynArray(seq)),
        }
    }

    /// Wrap a [`StateObjectRef`] into a [`StateRef`].
    #[must_use]
    #[inline]
    pub fn from_object_ref(object: StateObjectRef<'a>) -> Self {
        match object.0 {
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => Self(StateRefRepr::JsonObject(map)),
            StateObjectRepr::Tape(obj) => Self(StateRefRepr::TapeObject(obj)),
            StateObjectRepr::Dyn(obj) => Self(StateRefRepr::DynObject(obj)),
        }
    }

    /// Construct a [`StateRef`] directly from a [`serde_json::Value`].
    #[cfg(feature = "serde-json")]
    #[must_use]
    #[inline]
    pub fn from_json_value(value: &'a Value) -> Self {
        match value {
            Value::Null => Self(StateRefRepr::Null),
            Value::Bool(b) => Self(StateRefRepr::Bool(*b)),
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    Self(StateRefRepr::Uint(u))
                } else if let Some(i) = n.as_i64() {
                    Self(StateRefRepr::Int(i))
                } else if let Some(f) = n.as_f64() {
                    Self::float(f)
                } else {
                    Self(StateRefRepr::Null)
                }
            }
            Value::String(s) => Self(StateRefRepr::Str(s.as_str())),
            Value::Array(arr) => Self(StateRefRepr::JsonArray(arr.as_slice())),
            Value::Object(map) => Self(StateRefRepr::JsonObject(map)),
        }
    }

    #[inline]
    pub(crate) const fn from_tape_array(seq: TapeSeq<'a>) -> Self {
        Self(StateRefRepr::TapeArray(seq))
    }

    #[inline]
    pub(crate) const fn from_tape_object(obj: TapeObj<'a>) -> Self {
        Self(StateRefRepr::TapeObject(obj))
    }

    /// Classify this state reference into its public [`StateKind`].
    #[must_use]
    #[inline]
    pub fn kind(self) -> StateKind<'a> {
        match self.0 {
            StateRefRepr::Null => StateKind::Null,
            StateRefRepr::Bool(b) => StateKind::Bool(b),
            StateRefRepr::Int(i) => StateKind::Int(i),
            StateRefRepr::Uint(u) => StateKind::Uint(u),
            StateRefRepr::Float(f) => StateKind::Float(f),
            StateRefRepr::Str(s) => StateKind::Str(s),
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonArray(s) => StateKind::Array(StateArrayRef(StateArrayRepr::Json(s))),
            StateRefRepr::TapeArray(s) => StateKind::Array(StateArrayRef(StateArrayRepr::Tape(s))),
            StateRefRepr::DynArray(s) => StateKind::Array(StateArrayRef(StateArrayRepr::Dyn(s))),
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonObject(m) => {
                StateKind::Object(StateObjectRef(StateObjectRepr::Json(m)))
            }
            StateRefRepr::TapeObject(o) => {
                StateKind::Object(StateObjectRef(StateObjectRepr::Tape(o)))
            }
            StateRefRepr::DynObject(o) => {
                StateKind::Object(StateObjectRef(StateObjectRepr::Dyn(o)))
            }
        }
    }

    /// Returns `true` if this value is `null`.
    #[must_use]
    #[inline]
    pub fn is_null(self) -> bool {
        matches!(self.0, StateRefRepr::Null)
    }

    /// Returns the boolean value if this is a boolean.
    #[must_use]
    #[inline]
    pub fn as_bool(self) -> Option<bool> {
        match self.0 {
            StateRefRepr::Bool(b) => Some(b),
            _ => None,
        }
    }

    /// Returns the borrowed string slice if this is a string.
    #[must_use]
    #[inline]
    pub fn as_str(self) -> Option<&'a str> {
        match self.0 {
            StateRefRepr::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the integer as `i64` if representable without loss.
    #[must_use]
    #[inline]
    pub fn as_i64(self) -> Option<i64> {
        match self.0 {
            StateRefRepr::Int(i) => Some(i),
            StateRefRepr::Uint(u) => i64::try_from(u).ok(),
            _ => None,
        }
    }

    /// Returns the integer as `u64` if representable without loss.
    #[must_use]
    #[inline]
    pub fn as_u64(self) -> Option<u64> {
        match self.0 {
            StateRefRepr::Uint(u) => Some(u),
            StateRefRepr::Int(i) => u64::try_from(i).ok(),
            _ => None,
        }
    }

    /// Returns a static human-readable type name for diagnostics without
    /// pulling in `core::fmt::Debug` / `core::unicode` formatting tables.
    #[must_use]
    #[inline]
    pub fn kind_name(self) -> &'static str {
        match self.0 {
            StateRefRepr::Null => "null",
            StateRefRepr::Bool(_) => "boolean",
            StateRefRepr::Int(_) | StateRefRepr::Uint(_) | StateRefRepr::Float(_) => "number",
            StateRefRepr::Str(_) => "string",
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonArray(_) => "array",
            StateRefRepr::TapeArray(_) | StateRefRepr::DynArray(_) => "array",
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonObject(_) => "object",
            StateRefRepr::TapeObject(_) | StateRefRepr::DynObject(_) => "object",
        }
    }

    /// Returns the numeric value as `f64` if this is a number.
    #[must_use]
    #[inline]
    pub fn as_f64(self) -> Option<f64> {
        match self.0 {
            StateRefRepr::Int(i) => Some(i as f64),
            StateRefRepr::Uint(u) => Some(u as f64),
            StateRefRepr::Float(f) => Some(f),
            _ => None,
        }
    }

    /// Returns a [`StateArrayRef`] handle if this value is an array.
    #[must_use]
    #[inline]
    pub fn as_array(self) -> Option<StateArrayRef<'a>> {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonArray(s) => Some(StateArrayRef(StateArrayRepr::Json(s))),
            StateRefRepr::TapeArray(s) => Some(StateArrayRef(StateArrayRepr::Tape(s))),
            StateRefRepr::DynArray(s) => Some(StateArrayRef(StateArrayRepr::Dyn(s))),
            _ => None,
        }
    }

    /// Returns a [`StateObjectRef`] handle if this value is an object.
    #[must_use]
    #[inline]
    pub fn as_object(self) -> Option<StateObjectRef<'a>> {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonObject(m) => Some(StateObjectRef(StateObjectRepr::Json(m))),
            StateRefRepr::TapeObject(o) => Some(StateObjectRef(StateObjectRepr::Tape(o))),
            StateRefRepr::DynObject(o) => Some(StateObjectRef(StateObjectRepr::Dyn(o))),
            _ => None,
        }
    }

    /// Evaluates WebUI truthiness semantics for conditions.
    ///
    /// Empty strings, arrays, objects, `null`, `false`, and numeric zero are falsy;
    /// all other values are truthy.
    #[must_use]
    #[inline]
    pub fn is_truthy(self) -> bool {
        match self.0 {
            StateRefRepr::Null => false,
            StateRefRepr::Bool(b) => b,
            StateRefRepr::Int(i) => i != 0,
            StateRefRepr::Uint(u) => u != 0,
            StateRefRepr::Float(f) => f != 0.0,
            StateRefRepr::Str(s) => !s.is_empty(),
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonArray(s) => !s.is_empty(),
            StateRefRepr::TapeArray(s) => !s.is_empty(),
            StateRefRepr::DynArray(s) => !s.state_is_empty(),
            #[cfg(feature = "serde-json")]
            StateRefRepr::JsonObject(m) => !m.is_empty(),
            StateRefRepr::TapeObject(o) => !o.is_empty(),
            StateRefRepr::DynObject(o) => !o.state_is_empty(),
        }
    }

    /// Append canonical JSON bytes for a tape-backed array or object directly
    /// into `out`, copying validated raw slices for every canonical leaf/subtree.
    /// Returns `true` if handled by the tape fast path, or `false` if this value
    /// is not tape-backed.
    pub fn write_tape_canonical_json_bytes(self, out: &mut Vec<u8>) -> bool {
        match self.0 {
            StateRefRepr::TapeArray(seq) => {
                seq.write_canonical_json_into(out);
                true
            }
            StateRefRepr::TapeObject(obj) => {
                obj.write_canonical_json_into(out);
                true
            }
            _ => false,
        }
    }

    /// Append canonical `serde_json`-compatible JSON bytes for a tape-backed
    /// array or object directly into `out`, copying validated raw slices for
    /// every canonical leaf/subtree. Returns `Ok(true)` if handled by the tape
    /// fast path, or `Ok(false)` if this value is not tape-backed.
    #[cfg(feature = "serde-json")]
    pub fn write_tape_canonical_json(
        self,
        out: &mut Vec<u8>,
    ) -> std::result::Result<bool, serde_json::Error> {
        Ok(self.write_tape_canonical_json_bytes(out))
    }

    /// Returns a compact, validated raw JSON span when backed directly by a
    /// [`crate::JsonTape`] container with no duplicate keys or formatting whitespace.
    #[must_use]
    #[inline]
    pub fn compact_raw_json(self) -> Option<&'a str> {
        match self.0 {
            StateRefRepr::TapeArray(seq) => seq.compact_raw_json(),
            StateRefRepr::TapeObject(obj) => obj.compact_raw_json(),
            _ => None,
        }
    }

    /// Look up a direct child member if this value is an object.
    #[must_use]
    #[inline]
    pub fn get(self, key: &str) -> Option<StateRef<'a>> {
        self.as_object()?.get(key)
    }

    /// Materialize this borrowed value into an owned [`crate::OwnedValue`] iteratively.
    #[must_use]
    pub fn to_owned_value(self) -> crate::OwnedValue {
        crate::OwnedValue::from_state_ref(self)
    }

    /// Materialize this borrowed value into an owned [`serde_json::Value`] iteratively.
    #[cfg(feature = "serde-json")]
    #[must_use]
    pub fn to_value(self) -> Value {
        let mut stack = Vec::new();
        let Some(mut completed) = enter_to_value(self, &mut stack) else {
            return drain_to_value_stack(stack);
        };
        if stack.is_empty() {
            return completed;
        }
        // Unreachable because enter_to_value only pushes when returning None,
        // but preserve totality without unwrap.
        completed = Value::Null;
        completed
    }

    /// Format a plain JSON scalar (`null`, `bool`, `int`, `uint`, `float`) into
    /// a stack buffer without heap allocation or HTML escaping.
    ///
    /// Returns `None` for strings, arrays, and objects.
    #[inline]
    pub fn format_plain_scalar(self, buf: &mut [u8; 48]) -> Option<&str> {
        match self.0 {
            StateRefRepr::Bool(true) => Some("true"),
            StateRefRepr::Bool(false) => Some("false"),
            StateRefRepr::Null => Some("null"),
            StateRefRepr::Uint(u) => Some(format_u64_stack(u, buf)),
            StateRefRepr::Int(i) => Some(format_i64_stack(i, buf)),
            StateRefRepr::Float(f) => format_f64_stack(f, buf),
            _ => None,
        }
    }

    /// Compare two state values using exact JSON equality semantics iteratively.
    ///
    /// Top-level numeric equality compares integers and finite floats without
    /// rounding 64-bit integers through `f64`, while nested containers follow
    /// `serde_json::Value::eq` (no integer/float coercion).
    #[must_use]
    #[inline]
    pub fn json_equals(self, other: StateRef<'_>) -> bool {
        if let Some(result) = shallow_equals::<true>(self, other) {
            return result;
        }
        deep_equals(self, other)
    }

    /// Compare two state values using exact `serde_json::Value` equality semantics.
    ///
    /// Unlike [`Self::json_equals`], integer and floating-point representations do
    /// not coerce even at top level (`1 != 1.0`), matching `serde_json::Value::eq`.
    #[must_use]
    #[inline]
    pub fn value_equals(self, other: StateRef<'_>) -> bool {
        if let Some(result) = strict_shallow_equals::<true>(self, other) {
            return result;
        }
        deep_equals(self, other)
    }
}

const DIGITS2: &[u8; 200] = b"00010203040506070809\
10111213141516171819\
20212223242526272829\
30313233343536373839\
40414243444546474849\
50515253545556575859\
60616263646566676869\
70717273747576777879\
80818283848586878889\
90919293949596979899";

// Share the digit loop across JSON, text and attribute writers in WASM.
#[cfg_attr(target_arch = "wasm32", inline(never))]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn write_u64_digits_tail(mut value: u64, buf: &mut [u8]) -> usize {
    let mut pos = buf.len();
    while value >= 100 {
        let rem = (value % 100) as usize * 2;
        value /= 100;
        pos -= 2;
        buf[pos..pos + 2].copy_from_slice(&DIGITS2[rem..rem + 2]);
    }
    if value >= 10 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "value is strictly less than 100"
        )]
        let rem = (value as usize) * 2;
        pos -= 2;
        buf[pos..pos + 2].copy_from_slice(&DIGITS2[rem..rem + 2]);
    } else {
        pos -= 1;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "value is strictly less than 10"
        )]
        {
            buf[pos] = b'0' + (value as u8);
        }
    }
    pos
}

/// Format an unsigned 64-bit integer into ASCII decimal bytes in a 20-byte stack buffer
/// using a 2-digit lookup table (halving integer divisions, zero UTF-8 scan for byte sinks).
#[doc(hidden)]
#[inline]
#[must_use]
pub fn format_u64_bytes(value: u64, buf: &mut [u8; 20]) -> &[u8] {
    let pos = write_u64_digits_tail(value, buf);
    &buf[pos..]
}

/// Format a signed 64-bit integer into ASCII decimal bytes in a 21-byte stack buffer.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn format_i64_bytes(value: i64, buf: &mut [u8; 21]) -> &[u8] {
    let mut pos = write_u64_digits_tail(value.unsigned_abs(), buf);
    if value < 0 {
        pos -= 1;
        buf[pos] = b'-';
    }
    &buf[pos..]
}

#[inline]
fn format_u64_stack(value: u64, buf: &mut [u8; 48]) -> &str {
    let pos = write_u64_digits_tail(value, buf);
    std::str::from_utf8(&buf[pos..]).unwrap_or("0")
}

#[inline]
fn format_i64_stack(value: i64, buf: &mut [u8; 48]) -> &str {
    let mut pos = write_u64_digits_tail(value.unsigned_abs(), buf);
    if value < 0 {
        pos -= 1;
        buf[pos] = b'-';
    }
    std::str::from_utf8(&buf[pos..]).unwrap_or("0")
}

#[cold]
#[inline(never)]
pub(crate) fn format_f64_stack(value: f64, buf: &mut [u8; 48]) -> Option<&str> {
    if !value.is_finite() {
        return None;
    }
    let mut zbuf = zmij::Buffer::new();
    let formatted = zbuf.format_finite(value);
    let bytes = formatted.as_bytes();
    let dst = buf.get_mut(..bytes.len())?;
    dst.copy_from_slice(bytes);
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

#[cold]
#[inline(never)]
fn deep_equals<'l, 'r>(left: StateRef<'l>, right: StateRef<'r>) -> bool {
    let mut worklist: Vec<(StateRef<'l>, StateRef<'r>)> = Vec::with_capacity(8);
    worklist.push((left, right));
    while let Some((left, right)) = worklist.pop() {
        match (left.kind(), right.kind()) {
            (StateKind::Array(a), StateKind::Array(b)) => {
                if a.len() != b.len() {
                    return false;
                }
                for index in 0..a.len() {
                    match (a.get(index), b.get(index)) {
                        (Some(lv), Some(rv)) => match strict_shallow_equals::<false>(lv, rv) {
                            Some(true) => {}
                            Some(false) => return false,
                            None => worklist.push((lv, rv)),
                        },
                        _ => return false,
                    }
                }
            }
            (StateKind::Object(a), StateKind::Object(b)) => {
                if a.len() != b.len() {
                    return false;
                }
                let mut all_matched = true;
                a.for_each_entry(&mut |key, lv| {
                    if !all_matched {
                        return;
                    }
                    let Some(rv) = b.get(key) else {
                        all_matched = false;
                        return;
                    };
                    match strict_shallow_equals::<false>(lv, rv) {
                        Some(true) => {}
                        Some(false) => all_matched = false,
                        None => worklist.push((lv, rv)),
                    }
                });
                if !all_matched {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

#[cfg(feature = "serde-json")]
enum BuildFrame<'a> {
    Array {
        arr: StateArrayRef<'a>,
        index: usize,
        out: Vec<Value>,
    },
    TapeObject {
        obj: TapeObj<'a>,
        index: usize,
        pending_key: Option<&'a str>,
        out: Map<String, Value>,
    },
    DynObject {
        entries: Vec<(&'a str, StateRef<'a>)>,
        index: usize,
        pending_key: Option<&'a str>,
        out: Map<String, Value>,
    },
}

#[cfg(feature = "serde-json")]
fn enter_to_value<'a>(value: StateRef<'a>, stack: &mut Vec<BuildFrame<'a>>) -> Option<Value> {
    match value.0 {
        StateRefRepr::Null => Some(Value::Null),
        StateRefRepr::Bool(b) => Some(Value::Bool(b)),
        StateRefRepr::Int(i) => Some(Value::Number(Number::from(i))),
        StateRefRepr::Uint(u) => Some(Value::Number(Number::from(u))),
        StateRefRepr::Float(f) => Some(Number::from_f64(f).map_or(Value::Null, Value::Number)),
        StateRefRepr::Str(s) => Some(Value::String(s.to_owned())),
        StateRefRepr::JsonArray(slice) => Some(Value::Array(slice.to_vec())),
        StateRefRepr::JsonObject(map) => Some(Value::Object(map.clone())),
        StateRefRepr::TapeArray(seq) => {
            stack.push(BuildFrame::Array {
                arr: StateArrayRef(StateArrayRepr::Tape(seq)),
                index: 0,
                out: Vec::with_capacity(seq.len()),
            });
            None
        }
        StateRefRepr::DynArray(seq) => {
            stack.push(BuildFrame::Array {
                arr: StateArrayRef(StateArrayRepr::Dyn(seq)),
                index: 0,
                out: Vec::with_capacity(seq.state_len()),
            });
            None
        }
        StateRefRepr::TapeObject(obj) => {
            stack.push(BuildFrame::TapeObject {
                obj,
                index: 0,
                pending_key: None,
                out: Map::with_capacity(obj.len()),
            });
            None
        }
        StateRefRepr::DynObject(obj) => {
            let len = obj.state_len();
            let mut entries = Vec::with_capacity(len);
            obj.state_for_each_entry(&mut |key, val| entries.push((key, val)));
            stack.push(BuildFrame::DynObject {
                entries,
                index: 0,
                pending_key: None,
                out: Map::with_capacity(len),
            });
            None
        }
    }
}

#[cfg(feature = "serde-json")]
fn drain_to_value_stack(mut stack: Vec<BuildFrame<'_>>) -> Value {
    let mut completed: Option<Value> = None;
    while let Some(top) = stack.last_mut() {
        if let Some(val) = completed.take() {
            match top {
                BuildFrame::Array { out, .. } => out.push(val),
                BuildFrame::TapeObject {
                    pending_key, out, ..
                }
                | BuildFrame::DynObject {
                    pending_key, out, ..
                } => {
                    if let Some(key) = pending_key.take() {
                        out.insert(key.to_owned(), val);
                    }
                }
            }
        }
        match top {
            BuildFrame::Array { arr, index, .. } => {
                if let Some(item) = arr.get(*index) {
                    *index += 1;
                    completed = enter_to_value(item, &mut stack);
                } else if let Some(BuildFrame::Array { out, .. }) = stack.pop() {
                    completed = Some(Value::Array(out));
                }
            }
            BuildFrame::TapeObject {
                obj,
                index,
                pending_key,
                ..
            } => {
                if let Some((key, val)) = obj.entry_at(*index) {
                    *index += 1;
                    *pending_key = Some(key);
                    completed = enter_to_value(val, &mut stack);
                } else if let Some(BuildFrame::TapeObject { out, .. }) = stack.pop() {
                    completed = Some(Value::Object(out));
                }
            }
            BuildFrame::DynObject {
                entries,
                index,
                pending_key,
                ..
            } => {
                if let Some(&(key, val)) = entries.get(*index) {
                    *index += 1;
                    *pending_key = Some(key);
                    completed = enter_to_value(val, &mut stack);
                } else if let Some(BuildFrame::DynObject { out, .. }) = stack.pop() {
                    completed = Some(Value::Object(out));
                }
            }
        }
    }
    completed.unwrap_or(Value::Null)
}

/// Structural equality matching `serde_json::Value::eq`.
///
/// Integers and floats do not coerce (`1 != 1.0`, `[1] != [1.0]`,
/// `{"a": 1} != {"a": 1.0}`). When `ALLOW_RAW_SCAN` is `true` (top-level calls),
/// identical tape container slices short-circuit in a single byte comparison;
/// nested calls (`ALLOW_RAW_SCAN = false`) only check pointer identity so a
/// deep mismatch cannot rescan raw JSON `O(depth * payload)`.
#[inline]
fn strict_shallow_equals<const ALLOW_RAW_SCAN: bool>(
    left: StateRef<'_>,
    right: StateRef<'_>,
) -> Option<bool> {
    match (left.0, right.0) {
        (StateRefRepr::Null, StateRefRepr::Null) => Some(true),
        (StateRefRepr::Bool(a), StateRefRepr::Bool(b)) => Some(a == b),
        (StateRefRepr::Str(a), StateRefRepr::Str(b)) => Some(a == b),
        (StateRefRepr::Int(a), StateRefRepr::Int(b)) => Some(a == b),
        (StateRefRepr::Uint(a), StateRefRepr::Uint(b)) => Some(a == b),
        (StateRefRepr::Int(a), StateRefRepr::Uint(b))
        | (StateRefRepr::Uint(b), StateRefRepr::Int(a)) => {
            Some(u64::try_from(a).is_ok_and(|u| u == b))
        }
        (StateRefRepr::Float(a), StateRefRepr::Float(b)) => Some(a == b),
        (StateRefRepr::TapeArray(a), StateRefRepr::TapeArray(b)) => {
            if tape_raw_eq::<ALLOW_RAW_SCAN>(a.raw_json(), b.raw_json()) {
                Some(true)
            } else {
                None
            }
        }
        (StateRefRepr::TapeObject(a), StateRefRepr::TapeObject(b)) => {
            if tape_raw_eq::<ALLOW_RAW_SCAN>(a.raw_json(), b.raw_json()) {
                Some(true)
            } else {
                None
            }
        }
        (a, b) if a.is_array_repr() && b.is_array_repr() => None,
        (a, b) if a.is_object_repr() && b.is_object_repr() => None,
        _ => Some(false),
    }
}

impl StateRefRepr<'_> {
    #[inline]
    fn is_array_repr(self) -> bool {
        match self {
            #[cfg(feature = "serde-json")]
            Self::JsonArray(_) => true,
            Self::TapeArray(_) | Self::DynArray(_) => true,
            _ => false,
        }
    }

    #[inline]
    fn is_object_repr(self) -> bool {
        match self {
            #[cfg(feature = "serde-json")]
            Self::JsonObject(_) => true,
            Self::TapeObject(_) | Self::DynObject(_) => true,
            _ => false,
        }
    }
}

#[inline]
fn tape_raw_eq<const ALLOW_RAW_SCAN: bool>(left: Option<&str>, right: Option<&str>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    if left.len() != right.len() {
        return false;
    }
    if std::ptr::eq(left.as_ptr(), right.as_ptr()) {
        return true;
    }
    ALLOW_RAW_SCAN && left == right
}

#[inline]
fn shallow_equals<const ALLOW_RAW_SCAN: bool>(
    left: StateRef<'_>,
    right: StateRef<'_>,
) -> Option<bool> {
    match (left.0, right.0) {
        (StateRefRepr::Float(f), StateRefRepr::Int(i))
        | (StateRefRepr::Int(i), StateRefRepr::Float(f)) => Some(float_equals_i64(f, i)),
        (StateRefRepr::Float(f), StateRefRepr::Uint(u))
        | (StateRefRepr::Uint(u), StateRefRepr::Float(f)) => Some(float_equals_u64(f, u)),
        _ => strict_shallow_equals::<ALLOW_RAW_SCAN>(left, right),
    }
}

/// Compare a finite `f64` against an `i64` using exact JSON numeric equality.
#[must_use]
#[inline]
pub fn float_equals_i64(value: f64, integer: i64) -> bool {
    if !value.is_finite() || value.fract() != 0.0 {
        return false;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "non-finite and fractional values are rejected first"
    )]
    let as_i128 = value as i128;
    as_i128 == i128::from(integer)
}

/// Compare a finite `f64` against a `u64` using exact JSON numeric equality.
#[must_use]
#[inline]
pub fn float_equals_u64(value: f64, integer: u64) -> bool {
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 {
        return false;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "non-finite, fractional, and negative values are rejected first"
    )]
    let as_u128 = value as u128;
    as_u128 == u128::from(integer)
}

impl fmt::Debug for StateRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            StateKind::Null => f.write_str("Null"),
            StateKind::Bool(b) => f.debug_tuple("Bool").field(&b).finish(),
            StateKind::Int(i) => f.debug_tuple("Int").field(&i).finish(),
            StateKind::Uint(u) => f.debug_tuple("Uint").field(&u).finish(),
            StateKind::Float(v) => f.debug_tuple("Float").field(&v).finish(),
            StateKind::Str(s) => f.debug_tuple("Str").field(&s).finish(),
            StateKind::Array(a) => f.debug_tuple("Array").field(&a.len()).finish(),
            StateKind::Object(o) => f.debug_tuple("Object").field(&o.len()).finish(),
        }
    }
}

#[cfg(feature = "serde-json")]
impl Serialize for StateRef<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self.0 {
            StateRefRepr::Null => serializer.serialize_unit(),
            StateRefRepr::Bool(b) => serializer.serialize_bool(b),
            StateRefRepr::Int(i) => serializer.serialize_i64(i),
            StateRefRepr::Uint(u) => serializer.serialize_u64(u),
            StateRefRepr::Float(f) => serializer.serialize_f64(f),
            StateRefRepr::Str(s) => serializer.serialize_str(s),
            StateRefRepr::JsonArray(slice) => slice.serialize(serializer),
            StateRefRepr::JsonObject(map) => map.serialize(serializer),
            StateRefRepr::TapeArray(seq) => {
                serialize_array_ref(StateArrayRef(StateArrayRepr::Tape(seq)), serializer)
            }
            StateRefRepr::DynArray(seq) => {
                serialize_array_ref(StateArrayRef(StateArrayRepr::Dyn(seq)), serializer)
            }
            StateRefRepr::TapeObject(obj) => {
                serialize_object_ref(StateObjectRef(StateObjectRepr::Tape(obj)), serializer)
            }
            StateRefRepr::DynObject(obj) => {
                serialize_object_ref(StateObjectRef(StateObjectRepr::Dyn(obj)), serializer)
            }
        }
    }
}

#[cfg(feature = "serde-json")]
fn serialize_array_ref<S: Serializer>(
    array: StateArrayRef<'_>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(Some(array.len()))?;
    for index in 0..array.len() {
        if let Some(item) = array.get(index) {
            seq.serialize_element(&item)?;
        }
    }
    seq.end()
}

#[cfg(feature = "serde-json")]
fn serialize_object_ref<S: Serializer>(
    object: StateObjectRef<'_>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(object.len()))?;
    let mut error: Option<S::Error> = None;
    object.for_each_entry(&mut |key, value| {
        if error.is_none() {
            if let Err(err) = map.serialize_entry(key, &value) {
                error = Some(err);
            }
        }
    });
    if let Some(err) = error {
        return Err(err);
    }
    map.end()
}

struct EmptyStateSeq;

impl StateSeq for EmptyStateSeq {
    #[inline]
    fn state_len(&self) -> usize {
        0
    }

    #[inline]
    fn state_get(&self, _index: usize) -> Option<StateRef<'_>> {
        None
    }
}

static EMPTY_STATE_SEQ: EmptyStateSeq = EmptyStateSeq;

impl<'a> StateArrayRef<'a> {
    /// Construct an empty borrowed array reference.
    #[must_use]
    #[inline]
    pub const fn empty() -> StateArrayRef<'static> {
        StateArrayRef(StateArrayRepr::Dyn(&EMPTY_STATE_SEQ))
    }

    /// Number of elements in the array.
    #[must_use]
    #[inline]
    pub fn len(self) -> usize {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateArrayRepr::Json(slice) => slice.len(),
            StateArrayRepr::Tape(seq) => seq.len(),
            StateArrayRepr::Dyn(seq) => seq.state_len(),
        }
    }

    /// Returns `true` when the array has no elements.
    #[must_use]
    #[inline]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Borrow the element at `index`, if in bounds.
    #[must_use]
    #[inline]
    pub fn get(self, index: usize) -> Option<StateRef<'a>> {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateArrayRepr::Json(slice) => slice.get(index).map(StateRef::from_json_value),
            StateArrayRepr::Tape(seq) => seq.get(index),
            StateArrayRepr::Dyn(seq) => seq.state_get(index),
        }
    }

    /// Borrow the element at `index` along with its compact validated raw JSON span
    /// when backed by a [`crate::JsonTape`].
    #[must_use]
    #[inline]
    pub fn get_with_raw(self, index: usize) -> Option<(StateRef<'a>, Option<&'a str>)> {
        match self.0 {
            StateArrayRepr::Tape(seq) => seq.get_with_raw(index),
            _ => self.get(index).map(|v| (v, None)),
        }
    }

    /// Borrow the element at `index` along with its verbatim validated raw JSON span
    /// when backed by a [`crate::JsonTape`].
    #[must_use]
    #[inline]
    pub fn get_with_verbatim_raw(self, index: usize) -> Option<(StateRef<'a>, Option<&'a str>)> {
        match self.0 {
            StateArrayRepr::Tape(seq) => seq.get_with_verbatim_raw(index),
            _ => self.get(index).map(|v| (v, None)),
        }
    }

    /// Returns a compact, validated raw JSON span when backed by a [`crate::JsonTape`].
    #[must_use]
    #[inline]
    pub fn compact_raw_json(self) -> Option<&'a str> {
        match self.0 {
            StateArrayRepr::Tape(seq) => seq.compact_raw_json(),
            _ => None,
        }
    }

    /// Returns the underlying `serde_json::Value` slice if backed by `serde_json`.
    #[cfg(feature = "serde-json")]
    #[must_use]
    #[inline]
    pub fn as_json_slice(self) -> Option<&'a [Value]> {
        match self.0 {
            StateArrayRepr::Json(slice) => Some(slice),
            _ => None,
        }
    }

    /// Iterate over elements of this array as [`StateRef`] values.
    #[must_use]
    #[inline]
    pub fn iter(self) -> StateArrayIter<'a> {
        StateArrayIter {
            array: self,
            index: 0,
            len: self.len(),
        }
    }
}

/// Zero-allocation iterator over a [`StateArrayRef`].
pub struct StateArrayIter<'a> {
    array: StateArrayRef<'a>,
    index: usize,
    len: usize,
}

impl<'a> Iterator for StateArrayIter<'a> {
    type Item = StateRef<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let item = self.array.get(self.index);
        self.index += 1;
        item
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.len.saturating_sub(self.index);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for StateArrayIter<'_> {}

impl<'a> StateObjectRef<'a> {
    /// Number of entries in the object.
    #[must_use]
    #[inline]
    pub fn len(self) -> usize {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => map.len(),
            StateObjectRepr::Tape(obj) => obj.len(),
            StateObjectRepr::Dyn(obj) => obj.state_len(),
        }
    }

    /// Returns `true` when the object has no entries.
    #[must_use]
    #[inline]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Look up a member by exact key name.
    #[must_use]
    #[inline]
    pub fn get(self, key: &str) -> Option<StateRef<'a>> {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => {
                json_object_member(map, key).map(StateRef::from_json_value)
            }
            StateObjectRepr::Tape(obj) => obj.get(key),
            StateObjectRepr::Dyn(obj) => obj.state_get(key),
        }
    }

    /// Look up a member by exact key name using a reusable member-index `hint`
    /// (accelerates homogeneous [`crate::JsonTape`] arrays to O(1) slot checks
    /// while falling back seamlessly on heterogeneous or reordered objects).
    #[must_use]
    #[inline]
    pub fn get_hinted(self, key: &str, hint: &mut u32) -> Option<StateRef<'a>> {
        match self.0 {
            StateObjectRepr::Tape(obj) => obj.get_hinted(key, hint),
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => {
                json_object_member(map, key).map(StateRef::from_json_value)
            }
            StateObjectRepr::Dyn(obj) => obj.state_get(key),
        }
    }

    /// Look up a member along with its compact validated raw JSON value span when backed by a tape.
    #[must_use]
    #[inline]
    pub fn get_with_raw(self, key: &str) -> Option<(StateRef<'a>, Option<&'a str>)> {
        match self.0 {
            StateObjectRepr::Tape(obj) => obj.get_with_raw(key),
            StateObjectRepr::Dyn(obj) => obj.state_get_with_raw(key),
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => {
                json_object_member(map, key).map(|v| (StateRef::from_json_value(v), None))
            }
        }
    }

    /// Look up a member along with its verbatim validated raw JSON value span when backed by a tape.
    #[must_use]
    #[inline]
    pub fn get_with_verbatim_raw(self, key: &str) -> Option<(StateRef<'a>, Option<&'a str>)> {
        match self.0 {
            StateObjectRepr::Tape(obj) => obj.get_with_verbatim_raw(key),
            _ => self.get_with_raw(key),
        }
    }

    /// Look up a member's compact validated raw JSON value span when backed by a tape.
    #[must_use]
    #[inline]
    pub fn get_compact_raw_json(self, key: &str) -> Option<&'a str> {
        match self.0 {
            StateObjectRepr::Tape(obj) => obj.get_compact_raw_json(key),
            StateObjectRepr::Dyn(obj) => obj.state_get_with_raw(key).and_then(|(_, raw)| raw),
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(_) => None,
        }
    }

    /// Look up a member's raw JSON value slice when backed by a [`crate::JsonTape`].
    ///
    /// Unlike [`Self::get_compact_raw_json`], this returns the validated JSON slice
    /// even when the source contained formatting whitespace or duplicate keys.
    #[must_use]
    #[inline]
    pub fn get_raw_json(self, key: &str) -> Option<&'a str> {
        match self.0 {
            StateObjectRepr::Tape(obj) => obj.get_raw_json(key),
            _ => None,
        }
    }

    /// Returns `true` if `key` exists in this object.
    #[must_use]
    #[inline]
    pub fn contains_key(self, key: &str) -> bool {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => map.contains_key(key),
            StateObjectRepr::Tape(obj) => obj.contains_key(key),
            StateObjectRepr::Dyn(obj) => obj.state_contains_key(key),
        }
    }

    /// Returns `true` if this object contains the reserved `$webui` metadata key.
    ///
    /// For [`crate::JsonTape`] objects this is a single flag check (`O(1)`).
    #[must_use]
    #[inline]
    pub fn has_webui_key(self) -> bool {
        match self.0 {
            StateObjectRepr::Tape(obj) => obj.has_webui_key(),
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => map.contains_key("$webui"),
            StateObjectRepr::Dyn(obj) => obj.state_contains_key("$webui"),
        }
    }

    /// Returns a compact, validated raw JSON span for this object when backed by
    /// a [`crate::JsonTape`] with no duplicate keys or formatting whitespace.
    #[must_use]
    #[inline]
    pub fn compact_raw_json(self) -> Option<&'a str> {
        match self.0 {
            StateObjectRepr::Tape(obj) => obj.compact_raw_json(),
            _ => None,
        }
    }

    /// Returns `true` when backed by a [`crate::JsonTape`].
    #[must_use]
    #[inline]
    pub fn is_tape(self) -> bool {
        matches!(self.0, StateObjectRepr::Tape(_))
    }

    /// Returns `true` when this object can emit compact validated raw JSON spans
    /// (either a direct [`crate::JsonTape`] or a raw-JSON-capable [`StateObject`]).
    #[must_use]
    #[inline]
    pub fn supports_raw_json(self) -> bool {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(_) => false,
            StateObjectRepr::Tape(_) => true,
            StateObjectRepr::Dyn(obj) => obj.state_supports_raw_json(),
        }
    }

    /// Returns the underlying `serde_json::Map` if backed by `serde_json`.
    #[cfg(feature = "serde-json")]
    #[must_use]
    #[inline]
    pub fn as_json_map(self) -> Option<&'a Map<String, Value>> {
        match self.0 {
            StateObjectRepr::Json(map) => Some(map),
            _ => None,
        }
    }

    /// Access the `index`-th `(key, value)` entry for iterative traversal.
    #[must_use]
    pub fn entry_at(self, index: usize) -> Option<(&'a str, StateRef<'a>)> {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => map
                .iter()
                .nth(index)
                .map(|(k, v)| (k.as_str(), StateRef::from_json_value(v))),
            StateObjectRepr::Tape(obj) => obj.entry_at(index),
            StateObjectRepr::Dyn(obj) => obj.state_entry_at(index),
        }
    }

    /// Visit every `(key, value)` entry without heap allocation.
    pub fn for_each_entry(self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        match self.0 {
            #[cfg(feature = "serde-json")]
            StateObjectRepr::Json(map) => {
                for (key, value) in map {
                    visitor(key.as_str(), StateRef::from_json_value(value));
                }
            }
            StateObjectRepr::Tape(obj) => obj.for_each_entry(visitor),
            StateObjectRepr::Dyn(obj) => obj.state_for_each_entry(visitor),
        }
    }

    /// Visit every `(decoded_key, compact_raw_value_opt, value_ref)` for a tape object.
    ///
    /// Returns `true` when this object is tape-backed and the callback was invoked.
    pub fn for_each_tape_entry(
        self,
        visitor: &mut dyn FnMut(&'a str, Option<&'a str>, StateRef<'a>),
    ) -> bool {
        match self.0 {
            StateObjectRepr::Tape(obj) => {
                obj.for_each_tape_entry(visitor);
                true
            }
            _ => false,
        }
    }

    /// Visit every `(decoded_key, compact_raw_value_opt, value_ref)` when this object
    /// supports compact raw JSON spans.
    ///
    /// Returns `true` when this object supports raw JSON spans and the callback was invoked.
    pub fn for_each_entry_with_raw(
        self,
        visitor: &mut dyn FnMut(&'a str, Option<&'a str>, StateRef<'a>),
    ) -> bool {
        match self.0 {
            StateObjectRepr::Tape(obj) => {
                obj.for_each_tape_entry(visitor);
                true
            }
            StateObjectRepr::Dyn(obj) if obj.state_supports_raw_json() => {
                obj.state_for_each_entry_with_raw(visitor);
                true
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Built-in StateSource / StateObject / StateSeq implementations
// ---------------------------------------------------------------------------

#[cfg(feature = "serde-json")]
impl StateSource for Value {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_json_value(self)
    }

    #[inline]
    fn as_json_value(&self) -> Option<&Value> {
        Some(self)
    }
}

impl StateSource for StateRef<'_> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        *self
    }
}

impl StateSource for bool {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::bool(*self)
    }
}

macro_rules! impl_signed_state_source {
    ($($ty:ty),* $(,)?) => {
        $(
            impl StateSource for $ty {
                #[inline]
                fn as_state_ref(&self) -> StateRef<'_> {
                    StateRef::int(i64::from(*self))
                }
            }
        )*
    };
}

impl_signed_state_source!(i8, i16, i32, i64);

impl StateSource for isize {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::int(*self as i64)
    }
}

macro_rules! impl_unsigned_state_source {
    ($($ty:ty),* $(,)?) => {
        $(
            impl StateSource for $ty {
                #[inline]
                fn as_state_ref(&self) -> StateRef<'_> {
                    StateRef::uint(u64::from(*self))
                }
            }
        )*
    };
}

impl_unsigned_state_source!(u8, u16, u32, u64);

impl StateSource for usize {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::uint(*self as u64)
    }
}

impl StateSource for f32 {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::float(f64::from(*self))
    }
}

impl StateSource for f64 {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::float(*self)
    }
}

impl StateSource for str {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::str(self)
    }
}

impl StateSource for String {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::str(self.as_str())
    }
}

impl StateSource for Cow<'_, str> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::str(self.as_ref())
    }
}

impl<T: StateSource> StateSource for Option<T> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        match self {
            Some(value) => value.as_state_ref(),
            None => StateRef::null(),
        }
    }
}

impl<T: StateSource + ?Sized> StateSource for &T {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        (**self).as_state_ref()
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    fn as_json_value(&self) -> Option<&Value> {
        (**self).as_json_value()
    }
}

impl<T: StateSource + ?Sized> StateSource for &mut T {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        (**self).as_state_ref()
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    fn as_json_value(&self) -> Option<&Value> {
        (**self).as_json_value()
    }
}

impl<T: StateSource + ?Sized> StateSource for Box<T> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        (**self).as_state_ref()
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    fn as_json_value(&self) -> Option<&Value> {
        (**self).as_json_value()
    }
}

impl<T: StateSource + ?Sized> StateSource for Arc<T> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        (**self).as_state_ref()
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    fn as_json_value(&self) -> Option<&Value> {
        (**self).as_json_value()
    }
}

impl<T: StateSource + ?Sized> StateSource for Rc<T> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        (**self).as_state_ref()
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    fn as_json_value(&self) -> Option<&Value> {
        (**self).as_json_value()
    }
}

impl<T: StateSource> StateSeq for &[T] {
    #[inline]
    fn state_len(&self) -> usize {
        <[T]>::len(self)
    }

    #[inline]
    fn state_get(&self, index: usize) -> Option<StateRef<'_>> {
        <[T]>::get(self, index).map(StateSource::as_state_ref)
    }
}

impl<T: StateSource> StateSource for &[T] {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_array(self)
    }
}

impl<T: StateSource> StateSeq for Vec<T> {
    #[inline]
    fn state_len(&self) -> usize {
        Vec::len(self)
    }

    #[inline]
    fn state_get(&self, index: usize) -> Option<StateRef<'_>> {
        self.as_slice().get(index).map(StateSource::as_state_ref)
    }
}

impl<T: StateSource> StateSource for Vec<T> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_array(self)
    }
}

impl<T: StateSource> StateSeq for Box<[T]> {
    #[inline]
    fn state_len(&self) -> usize {
        <[T]>::len(self)
    }

    #[inline]
    fn state_get(&self, index: usize) -> Option<StateRef<'_>> {
        self.as_ref().get(index).map(StateSource::as_state_ref)
    }
}

impl<T: StateSource> StateSource for Box<[T]> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_array(self)
    }
}

impl<T: StateSource> StateSeq for Arc<[T]> {
    #[inline]
    fn state_len(&self) -> usize {
        <[T]>::len(self)
    }

    #[inline]
    fn state_get(&self, index: usize) -> Option<StateRef<'_>> {
        self.as_ref().get(index).map(StateSource::as_state_ref)
    }
}

impl<T: StateSource> StateSource for Arc<[T]> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_array(self)
    }
}

impl<T: StateSource, const N: usize> StateSeq for [T; N] {
    #[inline]
    fn state_len(&self) -> usize {
        N
    }

    #[inline]
    fn state_get(&self, index: usize) -> Option<StateRef<'_>> {
        self.as_slice().get(index).map(StateSource::as_state_ref)
    }
}

impl<T: StateSource, const N: usize> StateSource for [T; N] {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_array(self)
    }
}

impl<V: StateSource> StateObject for BTreeMap<String, V> {
    #[inline]
    fn state_len(&self) -> usize {
        BTreeMap::len(self)
    }

    #[inline]
    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        BTreeMap::get(self, key).map(StateSource::as_state_ref)
    }

    #[inline]
    fn state_contains_key(&self, key: &str) -> bool {
        BTreeMap::contains_key(self, key)
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        self.iter()
            .nth(index)
            .map(|(k, v)| (k.as_str(), v.as_state_ref()))
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        for (k, v) in self {
            visitor(k.as_str(), v.as_state_ref());
        }
    }
}

impl<V: StateSource> StateSource for BTreeMap<String, V> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_object(self)
    }
}

const HASHMAP_STACK_SORT_MAX: usize = 16;

fn for_each_sorted_hashmap<'a, K, V, S>(
    map: &'a HashMap<K, V, S>,
    key_str: impl Fn(&'a K) -> &'a str,
    visitor: &mut dyn FnMut(&'a str, StateRef<'a>),
) where
    V: StateSource,
{
    let len = map.len();
    if len == 0 {
        return;
    }
    let mut iter = map.iter();
    let Some((first_k, first_v)) = iter.next() else {
        return;
    };
    if len == 1 {
        visitor(key_str(first_k), first_v.as_state_ref());
        return;
    }
    if len <= HASHMAP_STACK_SORT_MAX {
        let mut entries = [(key_str(first_k), first_v); HASHMAP_STACK_SORT_MAX];
        let mut count = 1usize;
        for (k, v) in iter {
            if count < HASHMAP_STACK_SORT_MAX {
                entries[count] = (key_str(k), v);
                count += 1;
            }
        }
        let slice = &mut entries[..count];
        crate::small_sort::sort_unstable_by_key(slice, |&(k, _)| k);
        for &(k, v) in slice.iter() {
            visitor(k, v.as_state_ref());
        }
        return;
    }
    let mut entries = Vec::with_capacity(len);
    entries.push((key_str(first_k), first_v));
    for (k, v) in iter {
        entries.push((key_str(k), v));
    }
    crate::small_sort::sort_unstable_by_key(&mut entries, |&(k, _)| k);
    for (k, v) in entries {
        visitor(k, v.as_state_ref());
    }
}

fn sorted_hashmap_entry_at<'a, K, V, S>(
    map: &'a HashMap<K, V, S>,
    index: usize,
    key_str: impl Fn(&'a K) -> &'a str,
) -> Option<(&'a str, StateRef<'a>)>
where
    V: StateSource,
{
    let len = map.len();
    if index >= len {
        return None;
    }
    let mut iter = map.iter();
    let (first_k, first_v) = iter.next()?;
    if len == 1 {
        return Some((key_str(first_k), first_v.as_state_ref()));
    }
    if len <= HASHMAP_STACK_SORT_MAX {
        let mut entries = [(key_str(first_k), first_v); HASHMAP_STACK_SORT_MAX];
        let mut count = 1usize;
        for (k, v) in iter {
            if count < HASHMAP_STACK_SORT_MAX {
                entries[count] = (key_str(k), v);
                count += 1;
            }
        }
        let slice = &mut entries[..count];
        if index >= slice.len() {
            return None;
        }
        let (_, &mut (k, v), _) = slice.select_nth_unstable_by_key(index, |&(k, _)| k);
        return Some((k, v.as_state_ref()));
    }
    let mut entries = Vec::with_capacity(len);
    entries.push((key_str(first_k), first_v));
    for (k, v) in iter {
        entries.push((key_str(k), v));
    }
    if index >= entries.len() {
        return None;
    }
    let (_, &mut (k, v), _) = entries.select_nth_unstable_by_key(index, |&(k, _)| k);
    Some((k, v.as_state_ref()))
}

impl<V: StateSource, S: BuildHasher> StateObject for HashMap<String, V, S> {
    #[inline]
    fn state_len(&self) -> usize {
        HashMap::len(self)
    }

    #[inline]
    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        HashMap::get(self, key).map(StateSource::as_state_ref)
    }

    #[inline]
    fn state_contains_key(&self, key: &str) -> bool {
        HashMap::contains_key(self, key)
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        sorted_hashmap_entry_at(self, index, String::as_str)
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        for_each_sorted_hashmap(self, String::as_str, visitor);
    }
}

impl<V: StateSource, S: BuildHasher> StateSource for HashMap<String, V, S> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_object(self)
    }
}

impl<V: StateSource> StateObject for BTreeMap<&str, V> {
    #[inline]
    fn state_len(&self) -> usize {
        BTreeMap::len(self)
    }

    #[inline]
    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        BTreeMap::get(self, key).map(StateSource::as_state_ref)
    }

    #[inline]
    fn state_contains_key(&self, key: &str) -> bool {
        BTreeMap::contains_key(self, key)
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        self.iter().nth(index).map(|(k, v)| (*k, v.as_state_ref()))
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        for (k, v) in self {
            visitor(k, v.as_state_ref());
        }
    }
}

impl<V: StateSource> StateSource for BTreeMap<&str, V> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_object(self)
    }
}

impl<V: StateSource, S: BuildHasher> StateObject for HashMap<&str, V, S> {
    #[inline]
    fn state_len(&self) -> usize {
        HashMap::len(self)
    }

    #[inline]
    fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
        HashMap::get(self, key).map(StateSource::as_state_ref)
    }

    #[inline]
    fn state_contains_key(&self, key: &str) -> bool {
        HashMap::contains_key(self, key)
    }

    fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
        sorted_hashmap_entry_at(self, index, |k| *k)
    }

    fn state_for_each_entry<'a>(&'a self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        for_each_sorted_hashmap(self, |k| *k, visitor);
    }
}

impl<V: StateSource, S: BuildHasher> StateSource for HashMap<&str, V, S> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        StateRef::from_object(self)
    }
}
