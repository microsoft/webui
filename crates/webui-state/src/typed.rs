// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Monomorphic compile-time typed field access for opt-in AOT Rust SSR.
//!
//! `#[derive(WebUIState)]` automatically implements [`TypedField`] for every
//! exposed struct field using the deterministic 64-bit FNV-1a hash of the
//! template key name ([`field_key_hash`]). Combined with [`TypedFieldFallback`]
//! autoref dispatch, AOT generated renderers resolve present fields directly to
//! typed Rust references (`&String`, `&u64`, `&Vec<T>`, `&Option<T>`) with zero
//! `StateRef` boxing or `&dyn StateObject` vtable overhead, while absent fields
//! resolve at compile time to [`TypedAbsent`] (zero-sized no-op).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::Arc;

use crate::{StateArrayRef, StateRef, StateSource};

/// Compute the deterministic 64-bit FNV-1a hash of a WebUI template field key.
#[doc(hidden)]
#[inline]
#[must_use]
pub const fn field_key_hash(key: &str) -> u64 {
    let bytes = key.as_bytes();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    hash
}

/// Zero-sized compile-time key tag passed to [`TypedField::webui_typed_field`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FieldTag<const KEY_HASH: u64>;

/// Zero-sized marker returned at compile time when a typed struct does not
/// declare a referenced template field.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TypedAbsent;

/// Runtime presence wrapper distinguishing a **missing path** (`Absent`, e.g.
/// traversing through `Option::None` or `.length` on a non-array) from a
/// **present JSON `null`** (`&Option<T>` holding `None`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypedMaybe<T> {
    /// Value resolved to a present typed value.
    Present(T),
    /// Path did not resolve (missing/absent, not JSON `null`).
    Absent,
}

/// Runtime fallback union returned when a maybe-absent primary projection falls
/// back to a root projection of a potentially different concrete Rust type.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypedEither<A, B> {
    /// Primary projection was present.
    Left(A),
    /// Primary projection was absent; fallback projection was evaluated.
    Right(B),
}

/// Dynamic key-lookup result for map-like fields (`HashMap`, `BTreeMap`,
/// `serde_json::Value`, `serde_json::Map`) embedded inside a typed struct.
///
/// `None` represents a missing key (absent), while `Some(StateRef::null())`
/// represents a present JSON `null`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct TypedDynRef<'a>(pub Option<StateRef<'a>>);

/// Zero-cost wrapper baking `KEY_HASH` into the receiver type so Rust method
/// resolution separates by-value [`TypedFieldLookup`] (step 1, present field)
/// from by-ref [`TypedFieldFallback`] (step 2, absent field) in stable Rust.
#[doc(hidden)]
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct FieldProbe<T, const KEY_HASH: u64>(pub T);

/// Compile-time typed field projection implemented by `#[derive(WebUIState)]`
/// for `&'a Struct`, and dynamically for map/`serde_json::Value` containers.
#[doc(hidden)]
pub trait TypedField<'a, const KEY_HASH: u64>: Copy {
    /// Concrete borrowed field type returned directly without `StateRef` wrapping.
    type Output: Copy;

    /// Project the field directly by reference. Concrete structs ignore `key`;
    /// dynamic maps use `key` for runtime lookup.
    #[must_use]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output;
}

/// By-value fallback conversion to `Option<StateRef<'a>>` used by
/// [`TypedEitherFieldFallback`] when only one branch of a heterogeneous
/// [`TypedEither`] exposes a requested field.
#[doc(hidden)]
pub trait IntoFallbackStateRef<'a>: Copy {
    #[must_use]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>>;
}

impl<'a, S: StateSource + ?Sized> IntoFallbackStateRef<'a> for &'a S {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        Some(self.as_state_ref())
    }
}

impl<'a> IntoFallbackStateRef<'a> for TypedAbsent {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        None
    }
}

impl<'a> IntoFallbackStateRef<'a> for TypedDynRef<'a> {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        self.0
    }
}

impl<'a, T: IntoFallbackStateRef<'a>> IntoFallbackStateRef<'a> for TypedMaybe<T> {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        match self {
            TypedMaybe::Present(inner) => inner.into_fallback_state_ref(),
            TypedMaybe::Absent => None,
        }
    }
}

impl<'a, A: IntoFallbackStateRef<'a>, B: IntoFallbackStateRef<'a>> IntoFallbackStateRef<'a>
    for TypedEither<A, B>
{
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        match self {
            TypedEither::Left(a) => a.into_fallback_state_ref(),
            TypedEither::Right(b) => b.into_fallback_state_ref(),
        }
    }
}

impl<'a> IntoFallbackStateRef<'a> for bool {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        Some(StateRef::bool(self))
    }
}

impl<'a> IntoFallbackStateRef<'a> for u64 {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        Some(StateRef::uint(self))
    }
}

impl<'a> IntoFallbackStateRef<'a> for i64 {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        Some(StateRef::int(self))
    }
}

impl<'a> IntoFallbackStateRef<'a> for f64 {
    #[inline(always)]
    fn into_fallback_state_ref(self) -> Option<StateRef<'a>> {
        Some(StateRef::float(self))
    }
}

/// Step-1 method-resolution adapter (`self` on `&FieldProbe`) for statically
/// present typed fields.
#[doc(hidden)]
pub trait TypedFieldLookup<'a>: Copy {
    /// Concrete borrowed field type returned directly without `StateRef` wrapping.
    type Output: Copy;

    /// Project the field directly by reference.
    #[must_use]
    fn webui_typed_field(self, key: &str) -> Self::Output;
}

impl<'a, const KEY_HASH: u64, T: TypedField<'a, KEY_HASH>> TypedFieldLookup<'a>
    for &FieldProbe<T, KEY_HASH>
{
    type Output = T::Output;

    #[inline(always)]
    fn webui_typed_field(self, key: &str) -> Self::Output {
        TypedField::webui_typed_field(self.0, FieldTag::<KEY_HASH>, key)
    }
}

/// Step-2 method-resolution adapter (`&self` on `&FieldProbe<T, KEY_HASH>`)
/// backed by [`IntoFallbackStateRef`] (`StateSource`).
///
/// Handles any `StateSource` field without a concrete `TypedField` impl —
/// including `OwnedJsonTape`, `JsonTape<'_>`, `StateRef<'_>`, hand-written
/// `StateObject` implementations, private fields on `pub` derived structs, and
/// heterogeneous `TypedEither` branches — without silently discarding keys.
#[doc(hidden)]
pub trait TypedStateFieldFallback<'a> {
    #[must_use]
    fn webui_typed_field(&self, key: &str) -> TypedDynRef<'a>;
}

impl<'a, T: IntoFallbackStateRef<'a>, const KEY_HASH: u64> TypedStateFieldFallback<'a>
    for &FieldProbe<T, KEY_HASH>
{
    #[inline]
    fn webui_typed_field(&self, key: &str) -> TypedDynRef<'a> {
        let val = self.0.into_fallback_state_ref();
        TypedDynRef(val.and_then(|v| v.as_object()).and_then(|o| o.get(key)))
    }
}

/// Step-3 autoref fallback (deref to `FieldProbe`) for non-`StateSource` types
/// without a declared field.
#[doc(hidden)]
pub trait TypedFieldFallback: Copy {
    /// Return [`TypedAbsent`] for an undeclared field.
    #[inline(always)]
    #[must_use]
    fn webui_typed_field(self, _key: &str) -> TypedAbsent {
        TypedAbsent
    }
}

impl<T: Copy, const KEY_HASH: u64> TypedFieldFallback for FieldProbe<T, KEY_HASH> {}

/// Zero-cost wrapper separating absent/maybe-absent projections (step 1, invoke
/// fallback when absent) from statically-present projections (step 2, keep primary).
#[doc(hidden)]
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct PresentProbe<T>(pub T);

/// Runtime presence check used by [`PresentProbe`] to distinguish genuinely
/// present values (including JSON `null` in `&Option<T>`) from nested missing
/// paths (`TypedAbsent`, `TypedMaybe::Absent`, `TypedDynRef(None)`).
#[doc(hidden)]
pub trait TypedPresence {
    /// Returns `true` if this value resolved to a present state value (including `null`),
    /// or `false` if the path was absent/missing.
    #[must_use]
    fn is_typed_present(&self) -> bool {
        true
    }
}

impl TypedPresence for TypedAbsent {
    #[inline(always)]
    fn is_typed_present(&self) -> bool {
        false
    }
}

impl<T: TypedPresence> TypedPresence for TypedMaybe<T> {
    #[inline(always)]
    fn is_typed_present(&self) -> bool {
        match self {
            TypedMaybe::Present(inner) => inner.is_typed_present(),
            TypedMaybe::Absent => false,
        }
    }
}

impl<A: TypedPresence, B: TypedPresence> TypedPresence for TypedEither<A, B> {
    #[inline(always)]
    fn is_typed_present(&self) -> bool {
        match self {
            TypedEither::Left(a) => a.is_typed_present(),
            TypedEither::Right(b) => b.is_typed_present(),
        }
    }
}

impl TypedPresence for TypedDynRef<'_> {
    #[inline(always)]
    fn is_typed_present(&self) -> bool {
        self.0.is_some()
    }
}

impl<T: ?Sized> TypedPresence for &T {}
impl TypedPresence for bool {}
impl TypedPresence for u64 {}
impl TypedPresence for i64 {}
impl TypedPresence for f64 {}

/// Step-1 adapter for [`TypedAbsent`], [`TypedMaybe`], [`TypedEither`], and [`TypedDynRef`].
#[doc(hidden)]
pub trait TypedAbsentFallback<F, R>: Copy {
    /// Concrete output type after applying fallback semantics.
    type Output: Copy;

    /// Return primary value if present, otherwise evaluate `fallback()`.
    #[must_use]
    fn webui_or_fallback(self, fallback: F) -> Self::Output;
}

impl<F: FnOnce() -> R, R: Copy> TypedAbsentFallback<F, R> for PresentProbe<TypedAbsent> {
    type Output = R;

    #[inline(always)]
    fn webui_or_fallback(self, fallback: F) -> R {
        fallback()
    }
}

impl<T: Copy + TypedPresence, F: FnOnce() -> R, R: Copy> TypedAbsentFallback<F, R>
    for PresentProbe<TypedMaybe<T>>
{
    type Output = TypedEither<T, R>;

    #[inline(always)]
    fn webui_or_fallback(self, fallback: F) -> TypedEither<T, R> {
        match self.0 {
            TypedMaybe::Present(v) if v.is_typed_present() => TypedEither::Left(v),
            _ => TypedEither::Right(fallback()),
        }
    }
}

impl<A: Copy + TypedPresence, B: Copy + TypedPresence, F: FnOnce() -> R, R: Copy>
    TypedAbsentFallback<F, R> for PresentProbe<TypedEither<A, B>>
{
    type Output = TypedEither<TypedEither<A, B>, R>;

    #[inline(always)]
    fn webui_or_fallback(self, fallback: F) -> Self::Output {
        if self.0.is_typed_present() {
            TypedEither::Left(self.0)
        } else {
            TypedEither::Right(fallback())
        }
    }
}

impl<'a, F: FnOnce() -> R, R: Copy> TypedAbsentFallback<F, R> for PresentProbe<TypedDynRef<'a>> {
    type Output = TypedEither<TypedDynRef<'a>, R>;

    #[inline(always)]
    fn webui_or_fallback(self, fallback: F) -> TypedEither<TypedDynRef<'a>, R> {
        if self.0 .0.is_some() {
            TypedEither::Left(self.0)
        } else {
            TypedEither::Right(fallback())
        }
    }
}

/// Step-2 adapter: when the primary projection is statically present, keep it
/// without evaluating `fallback`.
#[doc(hidden)]
pub trait TypedPresentKeep<F, R> {
    /// Concrete present primary type.
    type Output: Copy;

    /// Return the primary value directly without calling `fallback`.
    #[must_use]
    fn webui_or_fallback(&self, fallback: F) -> Self::Output;
}

impl<T: Copy, F: FnOnce() -> R, R> TypedPresentKeep<F, R> for PresentProbe<T> {
    type Output = T;

    #[inline(always)]
    fn webui_or_fallback(&self, _fallback: F) -> T {
        self.0
    }
}

/// Forward `TypedField` through `&'a Option<T>` -> [`TypedMaybe`]: when the
/// outer `Option` is `None` (`null`), any nested field path is **absent** (not `null`).
impl<'a, T, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for &'a Option<T>
where
    &'a T: TypedField<'a, KEY_HASH>,
{
    type Output = TypedMaybe<<&'a T as TypedField<'a, KEY_HASH>>::Output>;

    #[inline(always)]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output {
        match self.as_ref() {
            Some(inner) => TypedMaybe::Present(TypedField::webui_typed_field(inner, tag, key)),
            None => TypedMaybe::Absent,
        }
    }
}

impl<'a, T, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for TypedMaybe<T>
where
    T: TypedField<'a, KEY_HASH>,
{
    type Output = TypedMaybe<T::Output>;

    #[inline(always)]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output {
        match self {
            TypedMaybe::Present(inner) => {
                TypedMaybe::Present(TypedField::webui_typed_field(inner, tag, key))
            }
            TypedMaybe::Absent => TypedMaybe::Absent,
        }
    }
}

impl<'a, A, B, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for TypedEither<A, B>
where
    A: TypedField<'a, KEY_HASH>,
    B: TypedField<'a, KEY_HASH>,
{
    type Output = TypedEither<A::Output, B::Output>;

    #[inline(always)]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output {
        match self {
            TypedEither::Left(a) => TypedEither::Left(TypedField::webui_typed_field(a, tag, key)),
            TypedEither::Right(b) => TypedEither::Right(TypedField::webui_typed_field(b, tag, key)),
        }
    }
}

impl<'a, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for TypedAbsent {
    type Output = TypedAbsent;

    #[inline(always)]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, _key: &str) -> TypedAbsent {
        TypedAbsent
    }
}

impl<'a, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for u64 {
    type Output = TypedAbsent;

    #[inline(always)]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, _key: &str) -> TypedAbsent {
        TypedAbsent
    }
}

/// Forward `TypedField` through borrowed struct references (`child: &Child` -> `&&Child`).
impl<'b, T: ?Sized, const KEY_HASH: u64> TypedField<'b, KEY_HASH> for &&'b T
where
    &'b T: TypedField<'b, KEY_HASH>,
{
    type Output = <&'b T as TypedField<'b, KEY_HASH>>::Output;

    #[inline(always)]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output {
        TypedField::webui_typed_field(*self, tag, key)
    }
}

/// Forward `TypedField` through `Box`/`Arc`/`Rc` smart-pointer fields.
impl<'a, T: ?Sized, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for &'a Box<T>
where
    &'a T: TypedField<'a, KEY_HASH>,
{
    type Output = <&'a T as TypedField<'a, KEY_HASH>>::Output;

    #[inline(always)]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output {
        TypedField::webui_typed_field(&**self, tag, key)
    }
}

impl<'a, T: ?Sized, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for &'a Arc<T>
where
    &'a T: TypedField<'a, KEY_HASH>,
{
    type Output = <&'a T as TypedField<'a, KEY_HASH>>::Output;

    #[inline(always)]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output {
        TypedField::webui_typed_field(&**self, tag, key)
    }
}

impl<'a, T: ?Sized, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for &'a Rc<T>
where
    &'a T: TypedField<'a, KEY_HASH>,
{
    type Output = <&'a T as TypedField<'a, KEY_HASH>>::Output;

    #[inline(always)]
    fn webui_typed_field(self, tag: FieldTag<KEY_HASH>, key: &str) -> Self::Output {
        TypedField::webui_typed_field(&**self, tag, key)
    }
}

/// Dynamic key lookups on map-like & JSON fields inside typed structs.
impl<'a, V: StateSource, S: BuildHasher, const KEY_HASH: u64> TypedField<'a, KEY_HASH>
    for &'a HashMap<String, V, S>
{
    type Output = TypedDynRef<'a>;

    #[inline]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, key: &str) -> TypedDynRef<'a> {
        TypedDynRef(self.get(key).map(StateSource::as_state_ref))
    }
}

impl<'a, V: StateSource, S: BuildHasher, const KEY_HASH: u64> TypedField<'a, KEY_HASH>
    for &'a HashMap<&'a str, V, S>
{
    type Output = TypedDynRef<'a>;

    #[inline]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, key: &str) -> TypedDynRef<'a> {
        TypedDynRef(self.get(key).map(StateSource::as_state_ref))
    }
}

impl<'a, V: StateSource, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for &'a BTreeMap<String, V> {
    type Output = TypedDynRef<'a>;

    #[inline]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, key: &str) -> TypedDynRef<'a> {
        TypedDynRef(self.get(key).map(StateSource::as_state_ref))
    }
}

impl<'a, V: StateSource, const KEY_HASH: u64> TypedField<'a, KEY_HASH>
    for &'a BTreeMap<&'a str, V>
{
    type Output = TypedDynRef<'a>;

    #[inline]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, key: &str) -> TypedDynRef<'a> {
        TypedDynRef(self.get(key).map(StateSource::as_state_ref))
    }
}

impl<'a, const KEY_HASH: u64> TypedField<'a, KEY_HASH>
    for &'a serde_json::Map<String, serde_json::Value>
{
    type Output = TypedDynRef<'a>;

    #[inline]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, key: &str) -> TypedDynRef<'a> {
        TypedDynRef(self.get(key).map(StateSource::as_state_ref))
    }
}

impl<'a, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for &'a serde_json::Value {
    type Output = TypedDynRef<'a>;

    #[inline]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, key: &str) -> TypedDynRef<'a> {
        TypedDynRef(
            self.as_object()
                .and_then(|m| m.get(key))
                .map(StateSource::as_state_ref),
        )
    }
}

impl<'a, const KEY_HASH: u64> TypedField<'a, KEY_HASH> for TypedDynRef<'a> {
    type Output = TypedDynRef<'a>;

    #[inline]
    fn webui_typed_field(self, _tag: FieldTag<KEY_HASH>, key: &str) -> TypedDynRef<'a> {
        TypedDynRef(self.0.and_then(|v| v.as_object()).and_then(|o| o.get(key)))
    }
}

/// Outcome of attempting to iterate a typed value in `<for>`.
#[doc(hidden)]
pub enum TypedIterOutcome<I> {
    /// Value is an array/slice yielding items via `I`.
    Array(I),
    /// Path is absent/missing — render zero iterations.
    Absent,
    /// Value is present but not an array (scalar, object, or JSON `null`) —
    /// return `collection_not_array`.
    NotArray,
}

/// Monomorphic `<for>` collection adapter over typed Rust slices/vectors,
/// `Option<Vec<T>>`, `TypedMaybe`, `TypedEither`, `TypedDynRef`, scalars,
/// and [`TypedAbsent`].
#[doc(hidden)]
pub trait TypedIterable<'a>: Copy {
    type Item: Copy;
    type Iter: ExactSizeIterator<Item = Self::Item>;

    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter>;
}

/// Iterator over a [`StateArrayRef`] yielding [`TypedDynRef`] items.
#[doc(hidden)]
pub struct TypedDynIter<'a> {
    arr: StateArrayRef<'a>,
    idx: usize,
    len: usize,
}

impl<'a> Iterator for TypedDynIter<'a> {
    type Item = TypedDynRef<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.idx >= self.len {
            return None;
        }
        let i = self.idx;
        self.idx += 1;
        Some(TypedDynRef(self.arr.get(i)))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len.saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for TypedDynIter<'_> {}

/// Iterator adapter over [`TypedEither`] collections.
#[doc(hidden)]
pub enum TypedEitherIter<A, B> {
    Left(A),
    Right(B),
}

impl<A, B> Iterator for TypedEitherIter<A, B>
where
    A: ExactSizeIterator,
    B: ExactSizeIterator,
{
    type Item = TypedEither<A::Item, B::Item>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Left(a) => a.next().map(TypedEither::Left),
            Self::Right(b) => b.next().map(TypedEither::Right),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Left(a) => a.size_hint(),
            Self::Right(b) => b.size_hint(),
        }
    }
}

impl<A, B> ExactSizeIterator for TypedEitherIter<A, B>
where
    A: ExactSizeIterator,
    B: ExactSizeIterator,
{
}

impl<'a, T> TypedIterable<'a> for &'a [T] {
    type Item = &'a T;
    type Iter = std::slice::Iter<'a, T>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::Array(self.iter())
    }
}

impl<'b, T> TypedIterable<'b> for &&'b [T] {
    type Item = &'b T;
    type Iter = std::slice::Iter<'b, T>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::Array((*self).iter())
    }
}

impl<'a, T> TypedIterable<'a> for &'a Vec<T> {
    type Item = &'a T;
    type Iter = std::slice::Iter<'a, T>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::Array(self.iter())
    }
}

impl<'b, T> TypedIterable<'b> for &&'b Vec<T> {
    type Item = &'b T;
    type Iter = std::slice::Iter<'b, T>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::Array((*self).iter())
    }
}

impl<'a, T: ?Sized> TypedIterable<'a> for &'a Box<T>
where
    &'a T: TypedIterable<'a>,
{
    type Item = <&'a T as TypedIterable<'a>>::Item;
    type Iter = <&'a T as TypedIterable<'a>>::Iter;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        (&**self).into_typed_iter()
    }
}

impl<'a, T: ?Sized> TypedIterable<'a> for &'a Arc<T>
where
    &'a T: TypedIterable<'a>,
{
    type Item = <&'a T as TypedIterable<'a>>::Item;
    type Iter = <&'a T as TypedIterable<'a>>::Iter;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        (&**self).into_typed_iter()
    }
}

impl<'a, T: ?Sized> TypedIterable<'a> for &'a Rc<T>
where
    &'a T: TypedIterable<'a>,
{
    type Item = <&'a T as TypedIterable<'a>>::Item;
    type Iter = <&'a T as TypedIterable<'a>>::Iter;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        (&**self).into_typed_iter()
    }
}

impl<'a, T, const N: usize> TypedIterable<'a> for &'a [T; N] {
    type Item = &'a T;
    type Iter = std::slice::Iter<'a, T>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::Array(self.iter())
    }
}

impl<'b, T, const N: usize> TypedIterable<'b> for &&'b [T; N] {
    type Item = &'b T;
    type Iter = std::slice::Iter<'b, T>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::Array((*self).iter())
    }
}

impl<'a, T> TypedIterable<'a> for &'a Option<T>
where
    &'a T: TypedIterable<'a>,
{
    type Item = <&'a T as TypedIterable<'a>>::Item;
    type Iter = <&'a T as TypedIterable<'a>>::Iter;

    /// A present struct field of type `Option<T>` holding `None` encodes JSON
    /// `null`, which WebUI treats as a non-array error (distinct from a missing
    /// path, which yields 0 iterations).
    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        match self {
            Some(inner) => inner.into_typed_iter(),
            None => TypedIterOutcome::NotArray,
        }
    }
}

impl<'a, T> TypedIterable<'a> for TypedMaybe<T>
where
    T: TypedIterable<'a>,
{
    type Item = T::Item;
    type Iter = T::Iter;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        match self {
            TypedMaybe::Present(inner) => inner.into_typed_iter(),
            TypedMaybe::Absent => TypedIterOutcome::Absent,
        }
    }
}

impl<'a, A, B> TypedIterable<'a> for TypedEither<A, B>
where
    A: TypedIterable<'a>,
    B: TypedIterable<'a>,
{
    type Item = TypedEither<A::Item, B::Item>;
    type Iter = TypedEitherIter<A::Iter, B::Iter>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        match self {
            TypedEither::Left(a) => match a.into_typed_iter() {
                TypedIterOutcome::Array(it) => TypedIterOutcome::Array(TypedEitherIter::Left(it)),
                TypedIterOutcome::Absent => TypedIterOutcome::Absent,
                TypedIterOutcome::NotArray => TypedIterOutcome::NotArray,
            },
            TypedEither::Right(b) => match b.into_typed_iter() {
                TypedIterOutcome::Array(it) => TypedIterOutcome::Array(TypedEitherIter::Right(it)),
                TypedIterOutcome::Absent => TypedIterOutcome::Absent,
                TypedIterOutcome::NotArray => TypedIterOutcome::NotArray,
            },
        }
    }
}

impl<'a> TypedIterable<'a> for &'a serde_json::Value {
    type Item = &'a serde_json::Value;
    type Iter = std::slice::Iter<'a, serde_json::Value>;

    #[inline]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        match self.as_array() {
            Some(arr) => TypedIterOutcome::Array(arr.iter()),
            None => TypedIterOutcome::NotArray,
        }
    }
}

impl<'a> TypedIterable<'a> for TypedDynRef<'a> {
    type Item = TypedDynRef<'a>;
    type Iter = TypedDynIter<'a>;

    #[inline]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        let Some(v) = self.0 else {
            return TypedIterOutcome::Absent;
        };
        match v.as_array() {
            Some(arr) => TypedIterOutcome::Array(TypedDynIter {
                arr,
                idx: 0,
                len: arr.len(),
            }),
            None => TypedIterOutcome::NotArray,
        }
    }
}

impl<'a, K, V, S> TypedIterable<'a> for &'a HashMap<K, V, S> {
    type Item = TypedAbsent;
    type Iter = std::iter::Empty<TypedAbsent>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::NotArray
    }
}

impl<'a, K, V> TypedIterable<'a> for &'a BTreeMap<K, V> {
    type Item = TypedAbsent;
    type Iter = std::iter::Empty<TypedAbsent>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::NotArray
    }
}

impl<'a> TypedIterable<'a> for &'a serde_json::Map<String, serde_json::Value> {
    type Item = TypedAbsent;
    type Iter = std::iter::Empty<TypedAbsent>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::NotArray
    }
}

impl<'a> TypedIterable<'a> for TypedAbsent {
    type Item = TypedAbsent;
    type Iter = std::iter::Empty<TypedAbsent>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::Absent
    }
}

macro_rules! impl_non_iterable_scalar {
    ($($ty:ty),* $(,)?) => {
        $(
            impl<'a> TypedIterable<'a> for &'a $ty {
                type Item = TypedAbsent;
                type Iter = std::iter::Empty<TypedAbsent>;

                #[inline(always)]
                fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
                    TypedIterOutcome::NotArray
                }
            }
        )*
    };
}

impl_non_iterable_scalar!(
    bool,
    i8,
    i16,
    i32,
    i64,
    isize,
    u8,
    u16,
    u32,
    u64,
    usize,
    f32,
    f64,
    str,
    String,
    Cow<'a, str>,
);

impl<'a> TypedIterable<'a> for u64 {
    type Item = TypedAbsent;
    type Iter = std::iter::Empty<TypedAbsent>;

    #[inline(always)]
    fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        TypedIterOutcome::NotArray
    }
}

/// Zero-cost wrapper separating concrete [`TypedIterable`] collections (step 1)
/// from dynamic [`IntoFallbackStateRef`] (`StateSource`) values such as
/// `OwnedJsonTape`, `JsonTape`, `StateRef`, and custom `StateSeq` types (step 2).
#[doc(hidden)]
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct IterProbe<T>(pub T);

/// Step-1 adapter (`self` on `&IterProbe`) for concrete [`TypedIterable`] collections.
#[doc(hidden)]
pub trait TypedIterLookup<'a>: Copy {
    type Item: Copy;
    type Iter: ExactSizeIterator<Item = Self::Item>;

    fn webui_typed_iter(self) -> TypedIterOutcome<Self::Iter>;
}

impl<'a, T: TypedIterable<'a>> TypedIterLookup<'a> for &IterProbe<T> {
    type Item = T::Item;
    type Iter = T::Iter;

    #[inline(always)]
    fn webui_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
        self.0.into_typed_iter()
    }
}

/// Step-2 fallback (`&self` on `&IterProbe`) iterating any dynamic [`StateSource`]
/// array (`OwnedJsonTape`, `JsonTape`, `StateRef`, custom `StateSeq`).
#[doc(hidden)]
pub trait TypedStateIterFallback<'a> {
    fn webui_typed_iter(&self) -> TypedIterOutcome<TypedDynIter<'a>>;
}

impl<'a, T: IntoFallbackStateRef<'a>> TypedStateIterFallback<'a> for &IterProbe<T> {
    #[inline]
    fn webui_typed_iter(&self) -> TypedIterOutcome<TypedDynIter<'a>> {
        let Some(v) = self.0.into_fallback_state_ref() else {
            return TypedIterOutcome::Absent;
        };
        match v.as_array() {
            Some(arr) => TypedIterOutcome::Array(TypedDynIter {
                arr,
                idx: 0,
                len: arr.len(),
            }),
            None => TypedIterOutcome::NotArray,
        }
    }
}

/// Zero-cost wrapper separating concrete [`TypedLength`] types (step 1),
/// dynamic [`IntoFallbackStateRef`] (`StateSource`) values (step 2), and
/// non-state scalars without synthetic `.length` (step 3, [`TypedMaybe::Absent`]).
#[doc(hidden)]
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct LengthProbe<T>(pub T);

/// Synthesize `.length` for typed strings, slices, vectors, and JSON arrays/strings.
#[doc(hidden)]
pub trait TypedLength: Copy {
    #[must_use]
    fn typed_length(self) -> TypedMaybe<u64>;
}

/// Step-1 adapter (`self` on `&LengthProbe`) for types implementing [`TypedLength`].
#[doc(hidden)]
pub trait TypedLengthLookup: Copy {
    #[must_use]
    fn webui_typed_length(self) -> TypedMaybe<u64>;
}

impl<T: TypedLength> TypedLengthLookup for &LengthProbe<T> {
    #[inline(always)]
    fn webui_typed_length(self) -> TypedMaybe<u64> {
        self.0.typed_length()
    }
}

/// Step-2 adapter (`&self` on `&LengthProbe`) synthesizing `.length` for any
/// dynamic [`StateSource`] array or string (`OwnedJsonTape`, `JsonTape`, `StateRef`,
/// custom `StateSeq`).
#[doc(hidden)]
pub trait TypedStateLengthFallback {
    #[must_use]
    fn webui_typed_length(&self) -> TypedMaybe<u64>;
}

impl<'a, T: IntoFallbackStateRef<'a>> TypedStateLengthFallback for &LengthProbe<T> {
    #[inline]
    fn webui_typed_length(&self) -> TypedMaybe<u64> {
        let Some(v) = self.0.into_fallback_state_ref() else {
            return TypedMaybe::Absent;
        };
        if let Some(arr) = v.as_array() {
            TypedMaybe::Present(arr.len() as u64)
        } else if let Some(s) = v.as_str() {
            TypedMaybe::Present(s.len() as u64)
        } else {
            TypedMaybe::Absent
        }
    }
}

/// Step-3 fallback (deref to `LengthProbe`) returning [`TypedMaybe::Absent`]
/// for non-`StateSource` types without synthetic `.length`.
#[doc(hidden)]
pub trait TypedLengthFallback: Copy {
    #[inline(always)]
    #[must_use]
    fn webui_typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Absent
    }
}

impl<T: Copy> TypedLengthFallback for LengthProbe<T> {}

impl TypedLength for &str {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present(self.len() as u64)
    }
}

impl TypedLength for &String {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present(self.len() as u64)
    }
}

impl TypedLength for &Cow<'_, str> {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present(self.len() as u64)
    }
}

impl TypedLength for &&str {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present((*self).len() as u64)
    }
}

impl TypedLength for &&String {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present((*self).len() as u64)
    }
}

impl TypedLength for &&Cow<'_, str> {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present((*self).len() as u64)
    }
}

impl<T> TypedLength for &[T] {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present(self.len() as u64)
    }
}

impl<T> TypedLength for &&[T] {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present((*self).len() as u64)
    }
}

impl<T> TypedLength for &Vec<T> {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present(self.len() as u64)
    }
}

impl<T> TypedLength for &&Vec<T> {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present((*self).len() as u64)
    }
}

impl<'a, T: ?Sized> TypedLength for &'a Box<T>
where
    &'a T: TypedLength,
{
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        (&**self).typed_length()
    }
}

impl<'a, T: ?Sized> TypedLength for &'a Arc<T>
where
    &'a T: TypedLength,
{
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        (&**self).typed_length()
    }
}

impl<'a, T: ?Sized> TypedLength for &'a Rc<T>
where
    &'a T: TypedLength,
{
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        (&**self).typed_length()
    }
}

impl<T, const N: usize> TypedLength for &[T; N] {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present(N as u64)
    }
}

impl<T, const N: usize> TypedLength for &&[T; N] {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Present(N as u64)
    }
}

impl TypedLength for u64 {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Absent
    }
}

impl TypedLength for i64 {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Absent
    }
}

impl TypedLength for f64 {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Absent
    }
}

impl TypedLength for bool {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Absent
    }
}

impl<'a, T> TypedLength for &'a Option<T>
where
    &'a T: TypedLength,
{
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        match self.as_ref() {
            Some(v) => v.typed_length(),
            None => TypedMaybe::Absent,
        }
    }
}

impl<T: TypedLength> TypedLength for TypedMaybe<T> {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        match self {
            TypedMaybe::Present(v) => v.typed_length(),
            TypedMaybe::Absent => TypedMaybe::Absent,
        }
    }
}

impl<A: TypedLength, B: TypedLength> TypedLength for TypedEither<A, B> {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        match self {
            TypedEither::Left(a) => a.typed_length(),
            TypedEither::Right(b) => b.typed_length(),
        }
    }
}

impl TypedLength for &serde_json::Value {
    #[inline]
    fn typed_length(self) -> TypedMaybe<u64> {
        if let Some(arr) = self.as_array() {
            TypedMaybe::Present(arr.len() as u64)
        } else if let Some(s) = self.as_str() {
            TypedMaybe::Present(s.len() as u64)
        } else {
            TypedMaybe::Absent
        }
    }
}

impl TypedLength for TypedDynRef<'_> {
    #[inline]
    fn typed_length(self) -> TypedMaybe<u64> {
        let Some(v) = self.0 else {
            return TypedMaybe::Absent;
        };
        if let Some(arr) = v.as_array() {
            TypedMaybe::Present(arr.len() as u64)
        } else if let Some(s) = v.as_str() {
            TypedMaybe::Present(s.len() as u64)
        } else {
            TypedMaybe::Absent
        }
    }
}

impl TypedLength for TypedAbsent {
    #[inline(always)]
    fn typed_length(self) -> TypedMaybe<u64> {
        TypedMaybe::Absent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_key_hash_is_deterministic_and_distinct() {
        assert_eq!(field_key_hash("pageTitle"), field_key_hash("pageTitle"));
        assert_ne!(field_key_hash("pageTitle"), field_key_hash("page_title"));
        assert_ne!(field_key_hash("id"), field_key_hash("code"));
    }

    #[test]
    fn autoref_dispatch_prefers_present_field_over_fallback() {
        struct Sample {
            title: String,
            meta: HashMap<String, String>,
        }
        const H_TITLE: u64 = field_key_hash("title");
        const H_META: u64 = field_key_hash("meta");
        const H_NAME: u64 = field_key_hash("name");
        const H_MISSING: u64 = field_key_hash("missing");

        impl<'a> TypedField<'a, H_TITLE> for &'a Sample {
            type Output = &'a String;
            fn webui_typed_field(self, _tag: FieldTag<H_TITLE>, _key: &str) -> &'a String {
                &self.title
            }
        }
        impl<'a> TypedField<'a, H_META> for &'a Sample {
            type Output = &'a HashMap<String, String>;
            fn webui_typed_field(
                self,
                _tag: FieldTag<H_META>,
                _key: &str,
            ) -> &'a HashMap<String, String> {
                &self.meta
            }
        }

        let mut meta = HashMap::new();
        meta.insert("name".to_owned(), "webui".to_owned());
        let s = Sample {
            title: "hello".to_owned(),
            meta,
        };
        let r: &Sample = &s;
        let present: &String = (&FieldProbe::<_, H_TITLE>(r)).webui_typed_field("title");
        assert_eq!(present, "hello");
        // Missing field on a StateSource struct falls through Step 2 (`TypedDynRef(None)`),
        // while a non-StateSource struct hits Step 3 (`TypedAbsent`).
        let missing: TypedDynRef<'_> =
            (&FieldProbe::<_, H_MISSING>(r)).webui_typed_field("missing");
        assert!(missing.0.is_none());
        struct NonState;
        let non_state = NonState;
        let non_state_missing: TypedAbsent =
            (&FieldProbe::<_, H_MISSING>(&non_state)).webui_typed_field("missing");
        assert_eq!(non_state_missing, TypedAbsent);

        // Borrowed struct reference (`&&Sample`, e.g. `child: &Sample` field) forwards cleanly.
        let rr: &&Sample = &r;
        let via_ref: &String = (&FieldProbe::<_, H_TITLE>(rr)).webui_typed_field("title");
        assert_eq!(via_ref, "hello");

        // Dynamic HashMap lookup through TypedField works at runtime.
        let dyn_name: TypedDynRef<'_> =
            (&FieldProbe::<_, H_NAME>((&FieldProbe::<_, H_META>(r)).webui_typed_field("meta")))
                .webui_typed_field("name");
        assert_eq!(dyn_name.0.and_then(|v| v.as_str()), Some("webui"));

        // Non-derived StateSource (`OwnedJsonTape`, `StateRef`) resolves fields, `.length`,
        // and `<for>` iteration via the Step-2 `StateSource` fallback tier.
        let tape = crate::OwnedJsonTape::parse_str(
            r#"{"key":"from-tape","flag":true,"items":["x","y"],"str":"abcd"}"#,
        )
        .expect("parse tape");
        const H_KEY: u64 = field_key_hash("key");
        const H_FLAG: u64 = field_key_hash("flag");
        const H_ITEMS: u64 = field_key_hash("items");
        const H_STR: u64 = field_key_hash("str");
        let tape_key: TypedDynRef<'_> = (&FieldProbe::<_, H_KEY>(&tape)).webui_typed_field("key");
        assert_eq!(tape_key.0.and_then(|v| v.as_str()), Some("from-tape"));
        let tape_flag: TypedDynRef<'_> =
            (&FieldProbe::<_, H_FLAG>(&tape)).webui_typed_field("flag");
        assert_eq!(tape_flag.0.and_then(|v| v.as_bool()), Some(true));
        let tape_items: TypedDynRef<'_> =
            (&FieldProbe::<_, H_ITEMS>(&tape)).webui_typed_field("items");
        assert_eq!(
            (&LengthProbe(tape_items)).webui_typed_length(),
            TypedMaybe::Present(2)
        );
        let tape_str: TypedDynRef<'_> = (&FieldProbe::<_, H_STR>(&tape)).webui_typed_field("str");
        assert_eq!(
            (&LengthProbe(tape_str)).webui_typed_length(),
            TypedMaybe::Present(4)
        );
        let tape_arr = crate::OwnedJsonTape::parse_str(r#"[10,20,30]"#).expect("parse arr");
        assert_eq!(
            (&LengthProbe(&tape_arr)).webui_typed_length(),
            TypedMaybe::Present(3)
        );
        match (&IterProbe(&tape_arr)).webui_typed_iter() {
            TypedIterOutcome::Array(it) => assert_eq!(it.len(), 3),
            _ => panic!("expected Array outcome for OwnedJsonTape array"),
        }
        let state_ref_val = tape.as_state_ref();
        let ref_key: TypedDynRef<'_> =
            (&FieldProbe::<_, H_KEY>(&state_ref_val)).webui_typed_field("key");
        assert_eq!(ref_key.0.and_then(|v| v.as_str()), Some("from-tape"));

        // TypedEither where only one branch declares the field projects independently!
        struct OtherOnly;
        impl crate::StateObject for OtherOnly {
            fn state_len(&self) -> usize {
                0
            }
            fn state_get(&self, _key: &str) -> Option<StateRef<'_>> {
                None
            }
            fn state_entry_at(&self, _index: usize) -> Option<(&str, StateRef<'_>)> {
                None
            }
        }
        impl StateSource for OtherOnly {
            fn as_state_ref(&self) -> StateRef<'_> {
                StateRef::from_object(self)
            }
        }
        impl crate::StateObject for Sample {
            fn state_len(&self) -> usize {
                1
            }
            fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
                (key == "title").then(|| StateRef::str(&self.title))
            }
            fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
                (index == 0).then(|| ("title", StateRef::str(&self.title)))
            }
        }
        impl StateSource for Sample {
            fn as_state_ref(&self) -> StateRef<'_> {
                StateRef::from_object(self)
            }
        }
        let other = OtherOnly;
        let het_left: TypedEither<&Sample, &OtherOnly> = TypedEither::Left(r);
        let het_right: TypedEither<&Sample, &OtherOnly> = TypedEither::Right(&other);
        assert_eq!(
            (&FieldProbe::<_, H_TITLE>(het_left))
                .webui_typed_field("title")
                .0
                .and_then(|v| v.as_str()),
            Some("hello")
        );
        assert!((&FieldProbe::<_, H_TITLE>(het_right))
            .webui_typed_field("title")
            .0
            .is_none());

        // JSON object with `"length": {"name": "ok"}` projects `data.length.name` cleanly.
        let json_obj = serde_json::json!({ "length": { "name": "ok" } });
        const H_LEN: u64 = field_key_hash("length");
        let len_or_syn =
            PresentProbe((&FieldProbe::<_, H_LEN>(&json_obj)).webui_typed_field("length"))
                .webui_or_fallback(|| (&LengthProbe(&json_obj)).webui_typed_length());
        let len_name = (&FieldProbe::<_, H_NAME>(len_or_syn)).webui_typed_field("name");
        match len_name {
            TypedEither::Left(d) => assert_eq!(d.0.and_then(|v| v.as_str()), Some("ok")),
            TypedEither::Right(_) => panic!("expected Left(TypedDynRef)"),
        }

        // Scalar `.length` resolves cleanly via LengthProbe fallback to Absent,
        // and borrowed `&&Vec<T>` / `&&[T; N]` and JSON `{"length":"abc"}` -> `data.length.length` work.
        let num = 42u64;
        assert_eq!(
            (&LengthProbe(&num)).webui_typed_length(),
            TypedMaybe::Absent
        );
        assert_eq!(
            (&LengthProbe(present)).webui_typed_length(),
            TypedMaybe::Present(5)
        );
        let v = vec![1u32, 2, 3];
        let vr: &Vec<u32> = &v;
        assert_eq!(
            (&LengthProbe(&vr)).webui_typed_length(),
            TypedMaybe::Present(3)
        );
        let arr = [10u32, 20];
        let ar: &[u32; 2] = &arr;
        assert_eq!(
            (&LengthProbe(&ar)).webui_typed_length(),
            TypedMaybe::Present(2)
        );

        let json_len_str = serde_json::json!({ "length": "abc" });
        let len_str =
            PresentProbe((&FieldProbe::<_, H_LEN>(&json_len_str)).webui_typed_field("length"))
                .webui_or_fallback(|| (&LengthProbe(&json_len_str)).webui_typed_length());
        assert_eq!(
            (&LengthProbe(len_str)).webui_typed_length(),
            TypedMaybe::Present(3)
        );
    }
}
