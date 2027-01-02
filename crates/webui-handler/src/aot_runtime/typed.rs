// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-erasure typed value emission and comparison helpers for opt-in
//! `Codegen::with_typed_entry` AOT Rust SSR renderers.

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use crate::{HandlerError, ResponseWriter, Result, StateRef, StateSource};

pub use webui_state::{
    field_key_hash, FieldProbe, FieldTag, IntoFallbackStateRef, IterProbe, LengthProbe,
    PresentProbe, TypedAbsent, TypedAbsentFallback, TypedDynRef, TypedEither, TypedField,
    TypedFieldFallback, TypedFieldLookup, TypedIterLookup, TypedIterOutcome, TypedIterable,
    TypedLength, TypedLengthFallback, TypedLengthLookup, TypedMaybe, TypedPresence,
    TypedPresentKeep, TypedStateFieldFallback, TypedStateIterFallback, TypedStateLengthFallback,
};

/// Monomorphic value rendering & expression trait for typed AOT state fields.
///
/// Eliminates the 24-byte `StateRef` enum and 12-variant tag dispatch on every
/// signal, attribute, and condition evaluation.
pub trait AotTypedValue: Copy {
    /// Compile-time guarantee that this value is always present (non-null / non-absent),
    /// enabling adjacent attribute delimiter coalescing (`"\" next=\""`).
    const ALWAYS_PRESENT: bool = true;

    /// Write HTML-escaped text for `{{expr}}`.
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()>;

    /// Write raw unescaped text for `{{{expr}}}`.
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()>;

    /// Write a dynamic attribute with pre-baked prefix `" name=\""` and closing `'"'`.
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()>;

    /// Write a dynamic `value` attribute preserving `\r` as `&#13;`.
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()>;

    /// Append raw unescaped string representation (for template attributes passed as props).
    fn append_to_string(self, out: &mut String);

    /// WebUI truthiness evaluation.
    #[must_use]
    fn is_truthy(self) -> bool;

    /// Equality against a string literal (`Option::None` when absent).
    #[inline]
    #[must_use]
    fn eq_str(self, _rhs: &str) -> Option<bool> {
        Some(false)
    }

    /// Equality against a boolean literal.
    #[inline]
    #[must_use]
    fn eq_bool(self, _rhs: bool) -> Option<bool> {
        Some(false)
    }

    /// Equality against an `i64` literal.
    #[inline]
    #[must_use]
    fn eq_i64(self, _rhs: i64) -> Option<bool> {
        Some(false)
    }

    /// Equality against a `u64` literal.
    ///
    /// Delegates through [`Self::as_opt_state_ref`] by default so custom numeric
    /// implementations exposing a [`StateRef`] preserve exact `u64` equality
    /// without overriding this method, while types without one return `Some(false)`.
    #[inline]
    #[must_use]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        Some(
            self.as_opt_state_ref()
                .is_some_and(|v| super::eq_u64(v, rhs)),
        )
    }

    /// Equality against a finite `f64` literal.
    #[inline]
    #[must_use]
    fn eq_f64(self, _rhs: f64) -> Option<bool> {
        Some(false)
    }

    /// Ordered numeric comparison against a compile-time `i64` literal.
    #[inline]
    fn cmp_ordered_i64(self, _rhs: i64, _op: super::OrderedOp) -> Result<Option<bool>> {
        Err(HandlerError::Evaluation(
            "Type error: Cannot convert to number".to_owned(),
        ))
    }

    /// Ordered numeric comparison against a compile-time `f64` literal.
    #[inline]
    fn cmp_ordered_f64(self, _rhs: f64, _op: super::OrderedOp) -> Result<Option<bool>> {
        Err(HandlerError::Evaluation(
            "Type error: Cannot convert to number".to_owned(),
        ))
    }

    /// Convert to `Option<StateRef>` on cold fallback boundaries (e.g. path-vs-path predicates).
    #[inline]
    #[must_use]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        None
    }
}

impl AotTypedValue for TypedAbsent {
    const ALWAYS_PRESENT: bool = false;

    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, _out: &mut W) -> Result<()> {
        Ok(())
    }

    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, _out: &mut W) -> Result<()> {
        Ok(())
    }

    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        _out: &mut W,
        _prefix: &str,
    ) -> Result<()> {
        Ok(())
    }

    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, _out: &mut W) -> Result<()> {
        Ok(())
    }

    #[inline(always)]
    fn append_to_string(self, _out: &mut String) {}

    #[inline(always)]
    fn is_truthy(self) -> bool {
        false
    }

    #[inline(always)]
    fn eq_str(self, _rhs: &str) -> Option<bool> {
        None
    }

    #[inline(always)]
    fn eq_bool(self, _rhs: bool) -> Option<bool> {
        None
    }

    #[inline(always)]
    fn eq_i64(self, _rhs: i64) -> Option<bool> {
        None
    }

    #[inline(always)]
    fn eq_u64(self, _rhs: u64) -> Option<bool> {
        None
    }

    #[inline(always)]
    fn eq_f64(self, _rhs: f64) -> Option<bool> {
        None
    }

    #[inline(always)]
    fn cmp_ordered_i64(self, _rhs: i64, _op: super::OrderedOp) -> Result<Option<bool>> {
        Ok(None)
    }

    #[inline(always)]
    fn cmp_ordered_f64(self, _rhs: f64, _op: super::OrderedOp) -> Result<Option<bool>> {
        Ok(None)
    }
}

impl AotTypedValue for &str {
    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        out.write_escaped(self)
    }

    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        out.write(self)
    }

    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        out.write_prefixed_escaped_attribute(prefix, self)
    }

    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_dynamic_value_attr(out, StateRef::str(self))
    }

    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        out.push_str(self);
    }

    #[inline(always)]
    fn is_truthy(self) -> bool {
        !self.is_empty()
    }

    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        Some(self == rhs)
    }

    #[inline]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        super::cmp_ordered_i64(StateRef::str(self), rhs, op).map(Some)
    }

    #[inline]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        super::cmp_ordered_f64(StateRef::str(self), rhs, op).map(Some)
    }

    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::str(self))
    }
}

impl AotTypedValue for &String {
    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        out.write_escaped(self.as_str())
    }

    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        out.write(self.as_str())
    }

    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        out.write_prefixed_escaped_attribute(prefix, self.as_str())
    }

    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.as_str().write_value_attr(out)
    }

    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        out.push_str(self.as_str());
    }

    #[inline(always)]
    fn is_truthy(self) -> bool {
        !self.is_empty()
    }

    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        Some(self.as_str() == rhs)
    }

    #[inline]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        self.as_str().cmp_ordered_i64(rhs, op)
    }

    #[inline]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        self.as_str().cmp_ordered_f64(rhs, op)
    }

    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::str(self.as_str()))
    }
}

impl AotTypedValue for &Cow<'_, str> {
    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.as_ref().write_escaped(out)
    }

    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.as_ref().write_raw(out)
    }

    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        self.as_ref().write_prefixed_attr(out, prefix)
    }

    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.as_ref().write_value_attr(out)
    }

    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        out.push_str(self.as_ref());
    }

    #[inline(always)]
    fn is_truthy(self) -> bool {
        !self.is_empty()
    }

    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        Some(self.as_ref() == rhs)
    }

    #[inline]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        self.as_ref().cmp_ordered_i64(rhs, op)
    }

    #[inline]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        self.as_ref().cmp_ordered_f64(rhs, op)
    }

    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::str(self.as_ref()))
    }
}

impl AotTypedValue for bool {
    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        out.write(if self { "true" } else { "false" })
    }

    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        out.write(if self { "true" } else { "false" })
    }

    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        out.write_prefixed_attribute(prefix, if self { "true" } else { "false" })
    }

    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.write_prefixed_attr(out, " value=\"")
    }

    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        out.push_str(if self { "true" } else { "false" });
    }

    #[inline(always)]
    fn is_truthy(self) -> bool {
        self
    }

    #[inline(always)]
    fn eq_bool(self, rhs: bool) -> Option<bool> {
        Some(self == rhs)
    }

    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        Ok(Some(super::cmp_int_against_i64(i64::from(self), rhs, op)))
    }

    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        Ok(Some(super::apply_ordered_op(
            if self { 1.0 } else { 0.0 },
            rhs,
            op,
        )))
    }

    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::bool(*self))
    }
}

impl AotTypedValue for &bool {
    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_escaped(out)
    }
    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_raw(out)
    }
    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        (*self).write_prefixed_attr(out, prefix)
    }
    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_value_attr(out)
    }
    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        (*self).append_to_string(out);
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        *self
    }
    #[inline(always)]
    fn eq_bool(self, rhs: bool) -> Option<bool> {
        Some(*self == rhs)
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        (*self).cmp_ordered_i64(rhs, op)
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        (*self).cmp_ordered_f64(rhs, op)
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::bool(**self))
    }
}

macro_rules! impl_typed_unsigned {
    ($($ty:ty),* $(,)?) => {
        $(
            impl AotTypedValue for $ty {
                #[inline(always)]
                fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    out.write_u64(self as u64)
                }

                #[inline(always)]
                fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    out.write_u64(self as u64)
                }

                #[inline(always)]
                fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
                    self,
                    out: &mut W,
                    prefix: &str,
                ) -> Result<()> {
                    out.reserve(prefix.len() + 21);
                    out.write(prefix)?;
                    out.write_u64(self as u64)?;
                    out.write("\"")
                }

                #[inline(always)]
                fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    self.write_prefixed_attr(out, " value=\"")
                }

                #[inline(always)]
                fn append_to_string(self, out: &mut String) {
                    let mut buf = [0u8; 20];
                    if let Ok(s) = std::str::from_utf8(webui_state::format_u64_bytes(self as u64, &mut buf)) {
                        out.push_str(s);
                    }
                }

                #[inline(always)]
                fn is_truthy(self) -> bool {
                    self != 0
                }

                #[inline(always)]
                fn eq_i64(self, rhs: i64) -> Option<bool> {
                    Some(u64::try_from(rhs).is_ok_and(|r| (self as u64) == r))
                }

                #[inline(always)]
                fn eq_u64(self, rhs: u64) -> Option<bool> {
                    Some((self as u64) == rhs)
                }

                #[inline(always)]
                fn eq_f64(self, rhs: f64) -> Option<bool> {
                    Some(webui_state::float_equals_u64(rhs, self as u64))
                }

                #[inline(always)]
                fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
                    Ok(Some(super::cmp_uint_against_i64(self as u64, rhs, op)))
                }

                #[inline(always)]
                fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
                    Ok(Some(super::apply_ordered_op(self as f64, rhs, op)))
                }

                #[inline(always)]
                fn as_opt_state_ref(&self) -> Option<StateRef<'_>>
                {
                    Some(StateRef::uint(*self as u64))
                }
            }

            impl AotTypedValue for &$ty {
                #[inline(always)]
                fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (*self).write_escaped(out)
                }
                #[inline(always)]
                fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (*self).write_raw(out)
                }
                #[inline(always)]
                fn write_prefixed_attr<W: ResponseWriter + ?Sized>(self, out: &mut W, prefix: &str) -> Result<()> {
                    (*self).write_prefixed_attr(out, prefix)
                }
                #[inline(always)]
                fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (*self).write_value_attr(out)
                }
                #[inline(always)]
                fn append_to_string(self, out: &mut String) {
                    (*self).append_to_string(out);
                }
                #[inline(always)]
                fn is_truthy(self) -> bool {
                    (*self).is_truthy()
                }
                #[inline(always)]
                fn eq_i64(self, rhs: i64) -> Option<bool> {
                    (*self).eq_i64(rhs)
                }
                #[inline(always)]
                fn eq_u64(self, rhs: u64) -> Option<bool> {
                    (*self).eq_u64(rhs)
                }
                #[inline(always)]
                fn eq_f64(self, rhs: f64) -> Option<bool> {
                    (*self).eq_f64(rhs)
                }
                #[inline(always)]
                fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
                    (*self).cmp_ordered_i64(rhs, op)
                }
                #[inline(always)]
                fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
                    (*self).cmp_ordered_f64(rhs, op)
                }
                #[inline(always)]
                fn as_opt_state_ref(&self) -> Option<StateRef<'_>>
                {
                    (**self).as_opt_state_ref()
                }
            }
        )*
    };
}

impl_typed_unsigned!(u8, u16, u32, u64, usize);

macro_rules! impl_typed_signed {
    ($($ty:ty),* $(,)?) => {
        $(
            impl AotTypedValue for $ty {
                #[inline(always)]
                fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    out.write_i64(self as i64)
                }

                #[inline(always)]
                fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    out.write_i64(self as i64)
                }

                #[inline(always)]
                fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
                    self,
                    out: &mut W,
                    prefix: &str,
                ) -> Result<()> {
                    out.reserve(prefix.len() + 22);
                    out.write(prefix)?;
                    out.write_i64(self as i64)?;
                    out.write("\"")
                }

                #[inline(always)]
                fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    self.write_prefixed_attr(out, " value=\"")
                }

                #[inline(always)]
                fn append_to_string(self, out: &mut String) {
                    let mut buf = [0u8; 21];
                    if let Ok(s) = std::str::from_utf8(webui_state::format_i64_bytes(self as i64, &mut buf)) {
                        out.push_str(s);
                    }
                }

                #[inline(always)]
                fn is_truthy(self) -> bool {
                    self != 0
                }

                #[inline(always)]
                fn eq_i64(self, rhs: i64) -> Option<bool> {
                    Some((self as i64) == rhs)
                }

                #[inline(always)]
                fn eq_u64(self, rhs: u64) -> Option<bool> {
                    Some(u64::try_from(self as i64).is_ok_and(|l| l == rhs))
                }

                #[inline(always)]
                fn eq_f64(self, rhs: f64) -> Option<bool> {
                    Some(webui_state::float_equals_i64(rhs, self as i64))
                }

                #[inline(always)]
                fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
                    Ok(Some(super::cmp_int_against_i64(self as i64, rhs, op)))
                }

                #[inline(always)]
                fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
                    Ok(Some(super::apply_ordered_op(self as f64, rhs, op)))
                }

                #[inline(always)]
                fn as_opt_state_ref(&self) -> Option<StateRef<'_>>
                {
                    Some(StateRef::int(*self as i64))
                }
            }

            impl AotTypedValue for &$ty {
                #[inline(always)]
                fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (*self).write_escaped(out)
                }
                #[inline(always)]
                fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (*self).write_raw(out)
                }
                #[inline(always)]
                fn write_prefixed_attr<W: ResponseWriter + ?Sized>(self, out: &mut W, prefix: &str) -> Result<()> {
                    (*self).write_prefixed_attr(out, prefix)
                }
                #[inline(always)]
                fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (*self).write_value_attr(out)
                }
                #[inline(always)]
                fn append_to_string(self, out: &mut String) {
                    (*self).append_to_string(out);
                }
                #[inline(always)]
                fn is_truthy(self) -> bool {
                    (*self).is_truthy()
                }
                #[inline(always)]
                fn eq_i64(self, rhs: i64) -> Option<bool> {
                    (*self).eq_i64(rhs)
                }
                #[inline(always)]
                fn eq_u64(self, rhs: u64) -> Option<bool> {
                    (*self).eq_u64(rhs)
                }
                #[inline(always)]
                fn eq_f64(self, rhs: f64) -> Option<bool> {
                    (*self).eq_f64(rhs)
                }
                #[inline(always)]
                fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
                    (*self).cmp_ordered_i64(rhs, op)
                }
                #[inline(always)]
                fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
                    (*self).cmp_ordered_f64(rhs, op)
                }
                #[inline(always)]
                fn as_opt_state_ref(&self) -> Option<StateRef<'_>>
                {
                    (**self).as_opt_state_ref()
                }
            }
        )*
    };
}

impl_typed_signed!(i8, i16, i32, i64, isize);

impl AotTypedValue for f64 {
    #[inline]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_signal_escaped(out, StateRef::float(self))
    }
    #[inline]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_signal_raw(out, StateRef::float(self))
    }
    #[inline]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        super::write_prefixed_dynamic_attr(out, prefix, StateRef::float(self))
    }
    #[inline]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_dynamic_value_attr(out, StateRef::float(self))
    }
    #[inline]
    fn append_to_string(self, out: &mut String) {
        super::append_signal_to_string(out, StateRef::float(self));
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        self.is_finite() && self != 0.0
    }
    #[inline(always)]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        Some(webui_state::float_equals_i64(self, rhs))
    }
    #[inline(always)]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        Some(webui_state::float_equals_u64(self, rhs))
    }
    #[inline(always)]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        Some(self.is_finite() && self == rhs)
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        super::cmp_ordered_i64(StateRef::float(self), rhs, op).map(Some)
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        super::cmp_ordered_f64(StateRef::float(self), rhs, op).map(Some)
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::float(*self))
    }
}

impl AotTypedValue for &f64 {
    #[inline]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_escaped(out)
    }
    #[inline]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_raw(out)
    }
    #[inline]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        (*self).write_prefixed_attr(out, prefix)
    }
    #[inline]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_value_attr(out)
    }
    #[inline]
    fn append_to_string(self, out: &mut String) {
        (*self).append_to_string(out);
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        (*self).is_truthy()
    }
    #[inline(always)]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        (*self).eq_i64(rhs)
    }
    #[inline(always)]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        (*self).eq_u64(rhs)
    }
    #[inline(always)]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        (*self).eq_f64(rhs)
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        (*self).cmp_ordered_i64(rhs, op)
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        (*self).cmp_ordered_f64(rhs, op)
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        (**self).as_opt_state_ref()
    }
}

impl AotTypedValue for &f32 {
    #[inline]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        f64::from(*self).write_escaped(out)
    }
    #[inline]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        f64::from(*self).write_raw(out)
    }
    #[inline]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        f64::from(*self).write_prefixed_attr(out, prefix)
    }
    #[inline]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        f64::from(*self).write_value_attr(out)
    }
    #[inline]
    fn append_to_string(self, out: &mut String) {
        f64::from(*self).append_to_string(out);
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        f64::from(*self).is_truthy()
    }
    #[inline(always)]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        f64::from(*self).eq_i64(rhs)
    }
    #[inline(always)]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        f64::from(*self).eq_u64(rhs)
    }
    #[inline(always)]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        f64::from(*self).eq_f64(rhs)
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        f64::from(*self).cmp_ordered_i64(rhs, op)
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        f64::from(*self).cmp_ordered_f64(rhs, op)
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::float(f64::from(**self)))
    }
}

impl<T: AotTypedValue> AotTypedValue for Option<T> {
    const ALWAYS_PRESENT: bool = false;

    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            Some(v) => v.write_escaped(out),
            None => Ok(()),
        }
    }
    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            Some(v) => v.write_raw(out),
            None => Ok(()),
        }
    }
    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        match self {
            Some(v) => v.write_prefixed_attr(out, prefix),
            None => Ok(()),
        }
    }
    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            Some(v) => v.write_value_attr(out),
            None => Ok(()),
        }
    }
    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        if let Some(v) = self {
            v.append_to_string(out);
        }
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        self.is_some_and(AotTypedValue::is_truthy)
    }
    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        self.and_then(|v| v.eq_str(rhs))
    }
    #[inline(always)]
    fn eq_bool(self, rhs: bool) -> Option<bool> {
        self.and_then(|v| v.eq_bool(rhs))
    }
    #[inline(always)]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        self.and_then(|v| v.eq_i64(rhs))
    }
    #[inline(always)]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        self.and_then(|v| v.eq_u64(rhs))
    }
    #[inline(always)]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        self.and_then(|v| v.eq_f64(rhs))
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            Some(v) => v.cmp_ordered_i64(rhs, op),
            None => Ok(None),
        }
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            Some(v) => v.cmp_ordered_f64(rhs, op),
            None => Ok(None),
        }
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        self.as_ref().and_then(AotTypedValue::as_opt_state_ref)
    }
}

impl<'b, T: StateSource> AotTypedValue for &'b Option<T>
where
    &'b T: AotTypedValue,
{
    const ALWAYS_PRESENT: bool = false;

    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            Some(v) => v.write_escaped(out),
            None => out.write("null"),
        }
    }
    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            Some(v) => v.write_raw(out),
            None => out.write("null"),
        }
    }
    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        match self {
            Some(v) => v.write_prefixed_attr(out, prefix),
            None => Ok(()),
        }
    }
    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            Some(v) => v.write_value_attr(out),
            None => Ok(()),
        }
    }
    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        match self {
            Some(v) => v.append_to_string(out),
            None => out.push_str("null"),
        }
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        self.as_ref().is_some_and(AotTypedValue::is_truthy)
    }
    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        Some(self.as_ref().and_then(|v| v.eq_str(rhs)) == Some(true))
    }
    #[inline(always)]
    fn eq_bool(self, rhs: bool) -> Option<bool> {
        Some(self.as_ref().and_then(|v| v.eq_bool(rhs)) == Some(true))
    }
    #[inline(always)]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        Some(self.as_ref().and_then(|v| v.eq_i64(rhs)) == Some(true))
    }
    #[inline(always)]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        Some(self.as_ref().and_then(|v| v.eq_u64(rhs)) == Some(true))
    }
    #[inline(always)]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        Some(self.as_ref().and_then(|v| v.eq_f64(rhs)) == Some(true))
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            Some(v) => v.cmp_ordered_i64(rhs, op),
            None => super::cmp_ordered_i64(StateRef::null(), rhs, op).map(Some),
        }
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            Some(v) => v.cmp_ordered_f64(rhs, op),
            None => super::cmp_ordered_f64(StateRef::null(), rhs, op).map(Some),
        }
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        match *self {
            Some(v) => Some(v.as_state_ref()),
            None => Some(StateRef::null()),
        }
    }
}

impl<T: StateSource> AotTypedValue for &Vec<T> {
    #[inline]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_signal_escaped(out, self.as_state_ref())
    }
    #[inline]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_signal_raw(out, self.as_state_ref())
    }
    #[inline]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        super::write_prefixed_dynamic_attr(out, prefix, self.as_state_ref())
    }
    #[inline]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_dynamic_value_attr(out, self.as_state_ref())
    }
    #[inline]
    fn append_to_string(self, out: &mut String) {
        super::append_signal_to_string(out, self.as_state_ref());
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        !self.is_empty()
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(self.as_state_ref())
    }
}

impl<T: StateSource> AotTypedValue for &[T] {
    #[inline]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_signal_escaped(out, (&self).as_state_ref())
    }
    #[inline]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_signal_raw(out, (&self).as_state_ref())
    }
    #[inline]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        super::write_prefixed_dynamic_attr(out, prefix, (&self).as_state_ref())
    }
    #[inline]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        super::write_dynamic_value_attr(out, (&self).as_state_ref())
    }
    #[inline]
    fn append_to_string(self, out: &mut String) {
        super::append_signal_to_string(out, (&self).as_state_ref());
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        !self.is_empty()
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(self.as_state_ref())
    }
}

impl<T: AotTypedValue> AotTypedValue for TypedMaybe<T> {
    const ALWAYS_PRESENT: bool = false;

    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            TypedMaybe::Present(v) => v.write_escaped(out),
            TypedMaybe::Absent => Ok(()),
        }
    }
    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            TypedMaybe::Present(v) => v.write_raw(out),
            TypedMaybe::Absent => Ok(()),
        }
    }
    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        match self {
            TypedMaybe::Present(v) => v.write_prefixed_attr(out, prefix),
            TypedMaybe::Absent => Ok(()),
        }
    }
    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            TypedMaybe::Present(v) => v.write_value_attr(out),
            TypedMaybe::Absent => Ok(()),
        }
    }
    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        if let TypedMaybe::Present(v) = self {
            v.append_to_string(out);
        }
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        match self {
            TypedMaybe::Present(v) => v.is_truthy(),
            TypedMaybe::Absent => false,
        }
    }
    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        match self {
            TypedMaybe::Present(v) => v.eq_str(rhs),
            TypedMaybe::Absent => None,
        }
    }
    #[inline(always)]
    fn eq_bool(self, rhs: bool) -> Option<bool> {
        match self {
            TypedMaybe::Present(v) => v.eq_bool(rhs),
            TypedMaybe::Absent => None,
        }
    }
    #[inline(always)]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        match self {
            TypedMaybe::Present(v) => v.eq_i64(rhs),
            TypedMaybe::Absent => None,
        }
    }
    #[inline(always)]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        match self {
            TypedMaybe::Present(v) => v.eq_u64(rhs),
            TypedMaybe::Absent => None,
        }
    }
    #[inline(always)]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        match self {
            TypedMaybe::Present(v) => v.eq_f64(rhs),
            TypedMaybe::Absent => None,
        }
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            TypedMaybe::Present(v) => v.cmp_ordered_i64(rhs, op),
            TypedMaybe::Absent => Ok(None),
        }
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            TypedMaybe::Present(v) => v.cmp_ordered_f64(rhs, op),
            TypedMaybe::Absent => Ok(None),
        }
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        match self {
            TypedMaybe::Present(v) => v.as_opt_state_ref(),
            TypedMaybe::Absent => None,
        }
    }
}

impl<A: AotTypedValue, B: AotTypedValue> AotTypedValue for TypedEither<A, B> {
    const ALWAYS_PRESENT: bool = A::ALWAYS_PRESENT && B::ALWAYS_PRESENT;

    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            TypedEither::Left(a) => a.write_escaped(out),
            TypedEither::Right(b) => b.write_escaped(out),
        }
    }
    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            TypedEither::Left(a) => a.write_raw(out),
            TypedEither::Right(b) => b.write_raw(out),
        }
    }
    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        match self {
            TypedEither::Left(a) => a.write_prefixed_attr(out, prefix),
            TypedEither::Right(b) => b.write_prefixed_attr(out, prefix),
        }
    }
    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self {
            TypedEither::Left(a) => a.write_value_attr(out),
            TypedEither::Right(b) => b.write_value_attr(out),
        }
    }
    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        match self {
            TypedEither::Left(a) => a.append_to_string(out),
            TypedEither::Right(b) => b.append_to_string(out),
        }
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        match self {
            TypedEither::Left(a) => a.is_truthy(),
            TypedEither::Right(b) => b.is_truthy(),
        }
    }
    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        match self {
            TypedEither::Left(a) => a.eq_str(rhs),
            TypedEither::Right(b) => b.eq_str(rhs),
        }
    }
    #[inline(always)]
    fn eq_bool(self, rhs: bool) -> Option<bool> {
        match self {
            TypedEither::Left(a) => a.eq_bool(rhs),
            TypedEither::Right(b) => b.eq_bool(rhs),
        }
    }
    #[inline(always)]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        match self {
            TypedEither::Left(a) => a.eq_i64(rhs),
            TypedEither::Right(b) => b.eq_i64(rhs),
        }
    }
    #[inline(always)]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        match self {
            TypedEither::Left(a) => a.eq_u64(rhs),
            TypedEither::Right(b) => b.eq_u64(rhs),
        }
    }
    #[inline(always)]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        match self {
            TypedEither::Left(a) => a.eq_f64(rhs),
            TypedEither::Right(b) => b.eq_f64(rhs),
        }
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            TypedEither::Left(a) => a.cmp_ordered_i64(rhs, op),
            TypedEither::Right(b) => b.cmp_ordered_i64(rhs, op),
        }
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self {
            TypedEither::Left(a) => a.cmp_ordered_f64(rhs, op),
            TypedEither::Right(b) => b.cmp_ordered_f64(rhs, op),
        }
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        match self {
            TypedEither::Left(a) => a.as_opt_state_ref(),
            TypedEither::Right(b) => b.as_opt_state_ref(),
        }
    }
}

impl AotTypedValue for TypedDynRef<'_> {
    const ALWAYS_PRESENT: bool = false;

    #[inline]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self.0 {
            Some(v) => super::write_signal_escaped(out, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self.0 {
            Some(v) => super::write_signal_raw(out, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        match self.0 {
            Some(v) => super::write_prefixed_dynamic_attr(out, prefix, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        match self.0 {
            Some(v) => super::write_dynamic_value_attr(out, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn append_to_string(self, out: &mut String) {
        if let Some(v) = self.0 {
            super::append_signal_to_string(out, v);
        }
    }
    #[inline]
    fn is_truthy(self) -> bool {
        self.0.is_some_and(StateRef::is_truthy)
    }
    #[inline]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        self.0.map(|v| super::eq_str(v, rhs))
    }
    #[inline]
    fn eq_bool(self, rhs: bool) -> Option<bool> {
        self.0.map(|v| super::eq_bool(v, rhs))
    }
    #[inline]
    fn eq_i64(self, rhs: i64) -> Option<bool> {
        self.0.map(|v| super::eq_i64(v, rhs))
    }
    #[inline]
    fn eq_u64(self, rhs: u64) -> Option<bool> {
        self.0.map(|v| super::eq_u64(v, rhs))
    }
    #[inline]
    fn eq_f64(self, rhs: f64) -> Option<bool> {
        self.0.map(|v| super::eq_f64(v, rhs))
    }
    #[inline]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self.0 {
            Some(v) => super::cmp_ordered_i64(v, rhs, op).map(Some),
            None => Ok(None),
        }
    }
    #[inline]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self.0 {
            Some(v) => super::cmp_ordered_f64(v, rhs, op).map(Some),
            None => Ok(None),
        }
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        self.0
    }
}

/// Fallback conversion to `Option<StateRef<'_>>` preserving absence (`None`)
/// versus JSON `null` (`Some(StateRef::null())`) across `&S: StateSource`,
/// `TypedMaybe`, `TypedEither`, `TypedDynRef`, and `TypedAbsent`.
pub trait TypedStateFallback {
    /// Borrow as `Some(StateRef)` when present, or `None` when absent.
    #[must_use]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>>;
}

impl<S: StateSource + ?Sized> TypedStateFallback for &S {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        Some((*self).as_state_ref())
    }
}

impl TypedStateFallback for bool {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::bool(*self))
    }
}

impl TypedStateFallback for u64 {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::uint(*self))
    }
}

impl TypedStateFallback for i64 {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::int(*self))
    }
}

impl TypedStateFallback for f64 {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::float(*self))
    }
}

impl TypedStateFallback for TypedAbsent {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        None
    }
}

impl TypedStateFallback for TypedDynRef<'_> {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        self.0
    }
}

impl<T: TypedStateFallback> TypedStateFallback for TypedMaybe<T> {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        match self {
            TypedMaybe::Present(inner) => inner.as_fallback_state_ref(),
            TypedMaybe::Absent => None,
        }
    }
}

impl<A: TypedStateFallback, B: TypedStateFallback> TypedStateFallback for TypedEither<A, B> {
    #[inline(always)]
    fn as_fallback_state_ref(&self) -> Option<StateRef<'_>> {
        match self {
            TypedEither::Left(a) => a.as_fallback_state_ref(),
            TypedEither::Right(b) => b.as_fallback_state_ref(),
        }
    }
}

macro_rules! impl_typed_smart_ptr_value {
    ($($ptr:ident),* $(,)?) => {
        $(
            impl<'a, T: StateSource + ?Sized> AotTypedValue for &'a $ptr<T>
            where
                &'a T: AotTypedValue,
            {
                const ALWAYS_PRESENT: bool = <&'a T as AotTypedValue>::ALWAYS_PRESENT;

                #[inline(always)]
                fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (&**self).write_escaped(out)
                }
                #[inline(always)]
                fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (&**self).write_raw(out)
                }
                #[inline(always)]
                fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
                    self,
                    out: &mut W,
                    prefix: &str,
                ) -> Result<()> {
                    (&**self).write_prefixed_attr(out, prefix)
                }
                #[inline(always)]
                fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                    (&**self).write_value_attr(out)
                }
                #[inline(always)]
                fn append_to_string(self, out: &mut String) {
                    (&**self).append_to_string(out);
                }
                #[inline(always)]
                fn is_truthy(self) -> bool {
                    (&**self).is_truthy()
                }
                #[inline(always)]
                fn eq_str(self, rhs: &str) -> Option<bool> {
                    (&**self).eq_str(rhs)
                }
                #[inline(always)]
                fn eq_bool(self, rhs: bool) -> Option<bool> {
                    (&**self).eq_bool(rhs)
                }
                #[inline(always)]
                fn eq_i64(self, rhs: i64) -> Option<bool> {
                    (&**self).eq_i64(rhs)
                }
                #[inline(always)]
                fn eq_u64(self, rhs: u64) -> Option<bool> {
                    (&**self).eq_u64(rhs)
                }
                #[inline(always)]
                fn eq_f64(self, rhs: f64) -> Option<bool> {
                    (&**self).eq_f64(rhs)
                }
                #[inline(always)]
                fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
                    (&**self).cmp_ordered_i64(rhs, op)
                }
                #[inline(always)]
                fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
                    (&**self).cmp_ordered_f64(rhs, op)
                }
                #[inline(always)]
                fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
                    Some(StateSource::as_state_ref(&***self))
                }
            }
        )*
    };
}

impl_typed_smart_ptr_value!(Box, Arc, Rc);

impl<'a, T> AotTypedValue for &&'a [T]
where
    &'a [T]: AotTypedValue,
{
    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_escaped(out)
    }
    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_raw(out)
    }
    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        (*self).write_prefixed_attr(out, prefix)
    }
    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_value_attr(out)
    }
    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        (*self).append_to_string(out);
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        (*self).is_truthy()
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        (*self).as_opt_state_ref()
    }
}

impl AotTypedValue for &&str {
    #[inline(always)]
    fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_escaped(out)
    }
    #[inline(always)]
    fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_raw(out)
    }
    #[inline(always)]
    fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        (*self).write_prefixed_attr(out, prefix)
    }
    #[inline(always)]
    fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        (*self).write_value_attr(out)
    }
    #[inline(always)]
    fn append_to_string(self, out: &mut String) {
        (*self).append_to_string(out);
    }
    #[inline(always)]
    fn is_truthy(self) -> bool {
        (*self).is_truthy()
    }
    #[inline(always)]
    fn eq_str(self, rhs: &str) -> Option<bool> {
        (*self).eq_str(rhs)
    }
    #[inline(always)]
    fn cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        (*self).cmp_ordered_i64(rhs, op)
    }
    #[inline(always)]
    fn cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        (*self).cmp_ordered_f64(rhs, op)
    }
    #[inline(always)]
    fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
        Some(StateRef::str(self))
    }
}

/// Zero-cost autoref wrapper preferring direct [`AotTypedValue`] fast paths
/// (step 1) and falling back to [`StateSource`] (step 2) for nested
/// `#[derive(WebUIState)]` structs, maps, and `serde_json::Value` fields.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct ValueProbe<T>(pub T);

/// Step-1 direct monomorphic value operations for [`AotTypedValue`] types.
pub trait TypedValueFast: Copy {
    fn webui_write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()>;
    fn webui_write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()>;
    fn webui_write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()>;
    fn webui_write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()>;
    fn webui_append_to_string(self, out: &mut String);
    #[must_use]
    fn webui_is_truthy(self) -> bool;
    #[must_use]
    fn webui_eq_str(self, rhs: &str) -> Option<bool>;
    #[must_use]
    fn webui_eq_bool(self, rhs: bool) -> Option<bool>;
    #[must_use]
    fn webui_eq_i64(self, rhs: i64) -> Option<bool>;
    #[must_use]
    fn webui_eq_u64(self, rhs: u64) -> Option<bool>;
    #[must_use]
    fn webui_eq_f64(self, rhs: f64) -> Option<bool>;
    fn webui_cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>>;
    fn webui_cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>>;
    fn webui_with_state_ref<R>(self, f: impl FnOnce(Option<StateRef<'_>>) -> R) -> R;
}

impl<V: AotTypedValue> TypedValueFast for ValueProbe<V> {
    #[inline(always)]
    fn webui_write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.0.write_escaped(out)
    }
    #[inline(always)]
    fn webui_write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.0.write_raw(out)
    }
    #[inline(always)]
    fn webui_write_prefixed_attr<W: ResponseWriter + ?Sized>(
        self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        self.0.write_prefixed_attr(out, prefix)
    }
    #[inline(always)]
    fn webui_write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
        self.0.write_value_attr(out)
    }
    #[inline(always)]
    fn webui_append_to_string(self, out: &mut String) {
        self.0.append_to_string(out);
    }
    #[inline(always)]
    fn webui_is_truthy(self) -> bool {
        self.0.is_truthy()
    }
    #[inline(always)]
    fn webui_eq_str(self, rhs: &str) -> Option<bool> {
        self.0.eq_str(rhs)
    }
    #[inline(always)]
    fn webui_eq_bool(self, rhs: bool) -> Option<bool> {
        self.0.eq_bool(rhs)
    }
    #[inline(always)]
    fn webui_eq_i64(self, rhs: i64) -> Option<bool> {
        self.0.eq_i64(rhs)
    }
    #[inline(always)]
    fn webui_eq_u64(self, rhs: u64) -> Option<bool> {
        self.0.eq_u64(rhs)
    }
    #[inline(always)]
    fn webui_eq_f64(self, rhs: f64) -> Option<bool> {
        self.0.eq_f64(rhs)
    }
    #[inline(always)]
    fn webui_cmp_ordered_i64(self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        self.0.cmp_ordered_i64(rhs, op)
    }
    #[inline(always)]
    fn webui_cmp_ordered_f64(self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        self.0.cmp_ordered_f64(rhs, op)
    }
    #[inline(always)]
    fn webui_with_state_ref<R>(self, f: impl FnOnce(Option<StateRef<'_>>) -> R) -> R {
        f(self.0.as_opt_state_ref())
    }
}

/// Step-2 fallback for nested `#[derive(WebUIState)]` structs, maps, and other
/// [`StateSource`] types not covered by [`AotTypedValue`].
pub trait TypedValueStateFallback {
    fn webui_write_escaped<W: ResponseWriter + ?Sized>(&self, out: &mut W) -> Result<()>;
    fn webui_write_raw<W: ResponseWriter + ?Sized>(&self, out: &mut W) -> Result<()>;
    fn webui_write_prefixed_attr<W: ResponseWriter + ?Sized>(
        &self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()>;
    fn webui_write_value_attr<W: ResponseWriter + ?Sized>(&self, out: &mut W) -> Result<()>;
    fn webui_append_to_string(&self, out: &mut String);
    #[must_use]
    fn webui_is_truthy(&self) -> bool;
    #[must_use]
    fn webui_eq_str(&self, rhs: &str) -> Option<bool>;
    #[must_use]
    fn webui_eq_bool(&self, rhs: bool) -> Option<bool>;
    #[must_use]
    fn webui_eq_i64(&self, rhs: i64) -> Option<bool>;
    #[must_use]
    fn webui_eq_u64(&self, rhs: u64) -> Option<bool>;
    #[must_use]
    fn webui_eq_f64(&self, rhs: f64) -> Option<bool>;
    fn webui_cmp_ordered_i64(&self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>>;
    fn webui_cmp_ordered_f64(&self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>>;
    fn webui_with_state_ref<R>(&self, f: impl FnOnce(Option<StateRef<'_>>) -> R) -> R;
}

impl<S: TypedStateFallback> TypedValueStateFallback for ValueProbe<S> {
    #[inline]
    fn webui_write_escaped<W: ResponseWriter + ?Sized>(&self, out: &mut W) -> Result<()> {
        match self.0.as_fallback_state_ref() {
            Some(v) => super::write_signal_escaped(out, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn webui_write_raw<W: ResponseWriter + ?Sized>(&self, out: &mut W) -> Result<()> {
        match self.0.as_fallback_state_ref() {
            Some(v) => super::write_signal_raw(out, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn webui_write_prefixed_attr<W: ResponseWriter + ?Sized>(
        &self,
        out: &mut W,
        prefix: &str,
    ) -> Result<()> {
        match self.0.as_fallback_state_ref() {
            Some(v) => super::write_prefixed_dynamic_attr(out, prefix, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn webui_write_value_attr<W: ResponseWriter + ?Sized>(&self, out: &mut W) -> Result<()> {
        match self.0.as_fallback_state_ref() {
            Some(v) => super::write_dynamic_value_attr(out, v),
            None => Ok(()),
        }
    }
    #[inline]
    fn webui_append_to_string(&self, out: &mut String) {
        if let Some(v) = self.0.as_fallback_state_ref() {
            super::append_signal_to_string(out, v);
        }
    }
    #[inline]
    fn webui_is_truthy(&self) -> bool {
        self.0
            .as_fallback_state_ref()
            .is_some_and(StateRef::is_truthy)
    }
    #[inline]
    fn webui_eq_str(&self, rhs: &str) -> Option<bool> {
        self.0
            .as_fallback_state_ref()
            .map(|v| super::eq_str(v, rhs))
    }
    #[inline]
    fn webui_eq_bool(&self, rhs: bool) -> Option<bool> {
        self.0
            .as_fallback_state_ref()
            .map(|v| super::eq_bool(v, rhs))
    }
    #[inline]
    fn webui_eq_i64(&self, rhs: i64) -> Option<bool> {
        self.0
            .as_fallback_state_ref()
            .map(|v| super::eq_i64(v, rhs))
    }
    #[inline]
    fn webui_eq_u64(&self, rhs: u64) -> Option<bool> {
        self.0
            .as_fallback_state_ref()
            .map(|v| super::eq_u64(v, rhs))
    }
    #[inline]
    fn webui_eq_f64(&self, rhs: f64) -> Option<bool> {
        self.0
            .as_fallback_state_ref()
            .map(|v| super::eq_f64(v, rhs))
    }
    #[inline]
    fn webui_cmp_ordered_i64(&self, rhs: i64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self.0.as_fallback_state_ref() {
            Some(v) => super::cmp_ordered_i64(v, rhs, op).map(Some),
            None => Ok(None),
        }
    }
    #[inline]
    fn webui_cmp_ordered_f64(&self, rhs: f64, op: super::OrderedOp) -> Result<Option<bool>> {
        match self.0.as_fallback_state_ref() {
            Some(v) => super::cmp_ordered_f64(v, rhs, op).map(Some),
            None => Ok(None),
        }
    }
    #[inline]
    fn webui_with_state_ref<R>(&self, f: impl FnOnce(Option<StateRef<'_>>) -> R) -> R {
        f(self.0.as_fallback_state_ref())
    }
}

/// Convert a typed expression into a borrowed [`super::PropValue`] when calling
/// a non-inlined child component.
pub trait TypedIntoPropValue<'a> {
    /// Produce `PropValue::Absent` for [`TypedAbsent`] or `PropValue::Value`
    /// borrowing the underlying state value.
    #[must_use]
    fn into_prop_value(self) -> super::PropValue<'a>;
}

impl<'a> TypedIntoPropValue<'a> for TypedAbsent {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        super::PropValue::Absent
    }
}

impl<'a, S: StateSource + ?Sized> TypedIntoPropValue<'a> for &'a S {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        super::PropValue::Value(self.as_state_ref())
    }
}

impl<'a, T: TypedIntoPropValue<'a>> TypedIntoPropValue<'a> for Option<T> {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        match self {
            Some(v) => v.into_prop_value(),
            None => super::PropValue::Value(StateRef::null()),
        }
    }
}

impl<'a, T: TypedIntoPropValue<'a>> TypedIntoPropValue<'a> for TypedMaybe<T> {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        match self {
            TypedMaybe::Present(v) => v.into_prop_value(),
            TypedMaybe::Absent => super::PropValue::Absent,
        }
    }
}

impl<'a, A: TypedIntoPropValue<'a>, B: TypedIntoPropValue<'a>> TypedIntoPropValue<'a>
    for TypedEither<A, B>
{
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        match self {
            TypedEither::Left(a) => a.into_prop_value(),
            TypedEither::Right(b) => b.into_prop_value(),
        }
    }
}

impl<'a> TypedIntoPropValue<'a> for TypedDynRef<'a> {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        match self.0 {
            Some(v) => super::PropValue::Value(v),
            None => super::PropValue::Absent,
        }
    }
}

impl<'a> TypedIntoPropValue<'a> for bool {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        super::PropValue::Value(StateRef::bool(self))
    }
}

impl<'a> TypedIntoPropValue<'a> for i64 {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        super::PropValue::Value(StateRef::int(self))
    }
}

impl<'a> TypedIntoPropValue<'a> for f64 {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        super::PropValue::Value(StateRef::float(self))
    }
}

impl<'a> TypedIntoPropValue<'a> for u64 {
    #[inline(always)]
    fn into_prop_value(self) -> super::PropValue<'a> {
        super::PropValue::Value(StateRef::uint(self))
    }
}

/// Compare two optional `StateRef` values by equality (path-vs-path fallback).
#[inline]
#[must_use]
pub fn eq_opt_state_refs(left: Option<StateRef<'_>>, right: Option<StateRef<'_>>) -> Option<bool> {
    Some(super::eq_values(left?, right?))
}

/// Ordered comparison between two optional `StateRef` values (path-vs-path fallback).
#[inline]
pub fn cmp_opt_state_refs(
    left: Option<StateRef<'_>>,
    right: Option<StateRef<'_>>,
    op: super::OrderedOp,
) -> Result<Option<bool>> {
    let Some(l) = left else {
        return Ok(None);
    };
    let Some(r) = right else {
        return Ok(None);
    };
    super::cmp_ordered(l, r, op).map(Some)
}

/// Convert a [`TypedIterOutcome`] produced by `IterProbe` into a `<for>` result.
#[inline(always)]
pub fn typed_iter_outcome<I>(outcome: TypedIterOutcome<I>, name: &str) -> Result<Option<I>> {
    match outcome {
        TypedIterOutcome::Array(iter) => Ok(Some(iter)),
        TypedIterOutcome::Absent => Ok(None),
        TypedIterOutcome::NotArray => Err(super::collection_not_array(name)),
    }
}

/// Iterate a typed `<for>` collection, returning `collection_not_array` on scalars.
#[inline(always)]
pub fn typed_iter<'a, C: TypedIterable<'a>>(collection: C, name: &str) -> Result<Option<C::Iter>> {
    typed_iter_outcome(collection.into_typed_iter(), name)
}

/// Evaluate `.length` on any typed value (array/slice/string), returning [`TypedMaybe<u64>`].
#[inline(always)]
#[must_use]
pub fn typed_len<T: TypedLength>(val: T) -> TypedMaybe<u64> {
    val.typed_length()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aot_runtime::BytesSink;

    struct CustomObj {
        length: u64,
        label: String,
    }

    impl crate::StateObject for CustomObj {
        fn state_len(&self) -> usize {
            2
        }
        fn state_get(&self, key: &str) -> Option<StateRef<'_>> {
            match key {
                "length" => Some(StateRef::uint(self.length)),
                "label" => Some(StateRef::str(&self.label)),
                _ => None,
            }
        }
        fn state_entry_at(&self, index: usize) -> Option<(&str, StateRef<'_>)> {
            match index {
                0 => Some(("length", StateRef::uint(self.length))),
                1 => Some(("label", StateRef::str(&self.label))),
                _ => None,
            }
        }
    }

    impl StateSource for CustomObj {
        fn as_state_ref(&self) -> StateRef<'_> {
            StateRef::from_object(self)
        }
    }

    const H_LENGTH: u64 = field_key_hash("length");
    const H_LABEL: u64 = field_key_hash("label");
    const H_MISSING: u64 = field_key_hash("missing");

    impl<'a> TypedField<'a, H_LENGTH, &'a u64> for &'a CustomObj {
        fn webui_typed_field(self, _tag: FieldTag<H_LENGTH>, _key: &str) -> &'a u64 {
            &self.length
        }
    }

    impl<'a> TypedField<'a, H_LABEL, &'a String> for &'a CustomObj {
        fn webui_typed_field(self, _tag: FieldTag<H_LABEL>, _key: &str) -> &'a String {
            &self.label
        }
    }

    impl<'a> TypedIterable<'a> for &'a CustomObj {
        type Item = TypedAbsent;
        type Iter = std::iter::Empty<TypedAbsent>;
        fn into_typed_iter(self) -> TypedIterOutcome<Self::Iter> {
            TypedIterOutcome::NotArray
        }
    }

    impl TypedLength for &CustomObj {
        fn typed_length(self) -> TypedMaybe<u64> {
            TypedMaybe::Absent
        }
    }

    #[test]
    fn value_probe_handles_scalars_options_absent_and_nested_objects() {
        let obj = CustomObj {
            length: 42,
            label: "a&b".to_owned(),
        };
        let obj_ref = &obj;

        // Nested StateSource struct fallback: truthy, non-iterable error parity.
        assert!(ValueProbe(obj_ref).webui_is_truthy());
        assert!(typed_iter(obj_ref, "obj").is_err());

        // Present JSON `null` (`&Option<Vec<u32>>` = None) returns NotArray error,
        // while missing nested path (`TypedMaybe::Absent`) returns Ok(None) (0 iters).
        let null_vec: Option<Vec<u32>> = None;
        assert!(typed_iter(&null_vec, "items").is_err());
        let absent_vec: TypedMaybe<&Vec<u32>> = TypedMaybe::Absent;
        assert!(typed_iter(absent_vec, "items").unwrap().is_none());

        // Struct `.length` field takes precedence over synthetic typed_len via PresentProbe.
        let len_val =
            PresentProbe((&FieldProbe::<_, H_LENGTH>(obj_ref)).webui_typed_field("length"))
                .webui_or_fallback(|| (&LengthProbe(obj_ref)).webui_typed_length());
        assert_eq!(*len_val, 42);

        // Missing field falls back via PresentProbe to root value.
        let fb = PresentProbe((&FieldProbe::<_, H_MISSING>(obj_ref)).webui_typed_field("missing"))
            .webui_or_fallback(|| (&FieldProbe::<_, H_LABEL>(obj_ref)).webui_typed_field("label"));
        let mut fb_missing_buf = Vec::new();
        {
            let mut sink = BytesSink(&mut fb_missing_buf);
            ValueProbe(fb).webui_write_escaped(&mut sink).unwrap();
        }
        assert_eq!(String::from_utf8(fb_missing_buf).unwrap(), "a&amp;b");

        // Optional nested path through `None` produces `TypedMaybe::Absent` (renders "",
        // falls back via PresentProbe, and converts to `PropValue::Absent`).
        let none_obj: Option<CustomObj> = None;
        let nested_absent = (&FieldProbe::<_, H_LABEL>(&none_obj)).webui_typed_field("label");
        assert!(matches!(nested_absent, TypedMaybe::Absent));
        assert!(matches!(
            TypedIntoPropValue::into_prop_value(nested_absent),
            crate::aot_runtime::PropValue::Absent
        ));
        let nested_with_fb = PresentProbe(nested_absent)
            .webui_or_fallback(|| (&FieldProbe::<_, H_LABEL>(obj_ref)).webui_typed_field("label"));
        let mut fb_buf = Vec::new();
        {
            let mut sink = BytesSink(&mut fb_buf);
            ValueProbe(nested_with_fb)
                .webui_write_escaped(&mut sink)
                .unwrap();
        }
        assert_eq!(String::from_utf8(fb_buf).unwrap(), "a&amp;b");

        // Option<T> & TypedAbsent & TypedMaybe::Absent escaping/attribute parity.
        let none_s: Option<String> = None;
        let some_s: Option<String> = Some("x<y".to_owned());
        let mut buf = Vec::new();
        {
            let mut sink = BytesSink(&mut buf);
            ValueProbe(&none_s).webui_write_escaped(&mut sink).unwrap();
            ValueProbe(&none_s)
                .webui_write_prefixed_attr(&mut sink, " data-a=\"")
                .unwrap();
            ValueProbe(&some_s)
                .webui_write_prefixed_attr(&mut sink, " data-b=\"")
                .unwrap();
            ValueProbe(TypedAbsent)
                .webui_write_escaped(&mut sink)
                .unwrap();
            ValueProbe(nested_absent)
                .webui_write_escaped(&mut sink)
                .unwrap();
            ValueProbe(TypedAbsent)
                .webui_write_prefixed_attr(&mut sink, " data-c=\"")
                .unwrap();
        }
        assert_eq!(String::from_utf8(buf).unwrap(), "null data-b=\"x&lt;y\"");

        // f64::NAN parity (never equal, not truthy).
        let nan = f64::NAN;
        assert!(!ValueProbe(&nan).webui_is_truthy());
        assert_eq!(ValueProbe(&nan).webui_eq_f64(0.0), Some(false));

        // Nested TypedMaybe<&StateSource>, TypedEither<&Obj, TypedAbsent>,
        // borrowed-key maps, smart-pointer/borrowed slices, and nested absence fallback.
        let maybe_obj: TypedMaybe<&CustomObj> = TypedMaybe::Present(obj_ref);
        assert!(ValueProbe(maybe_obj).webui_is_truthy());
        let maybe_absent_obj: TypedMaybe<&CustomObj> = TypedMaybe::Absent;
        assert!(!ValueProbe(maybe_absent_obj).webui_is_truthy());

        let either_obj: TypedEither<&CustomObj, TypedAbsent> = TypedEither::Left(obj_ref);
        assert!(ValueProbe(either_obj).webui_is_truthy());
        let projected_label = (&FieldProbe::<_, H_LABEL>(either_obj)).webui_typed_field("label");
        let mut either_buf = Vec::new();
        {
            let mut sink = BytesSink(&mut either_buf);
            ValueProbe(projected_label)
                .webui_write_escaped(&mut sink)
                .unwrap();
        }
        assert_eq!(String::from_utf8(either_buf).unwrap(), "a&amp;b");

        // Inner TypedDynRef(None) inside TypedMaybe::Present still falls back via PresentProbe.
        let mut borrowed_map: std::collections::HashMap<&str, String> =
            std::collections::HashMap::new();
        borrowed_map.insert("label", "from-map".to_owned());
        let opt_map: Option<std::collections::HashMap<&str, String>> = Some(borrowed_map);
        let missing_in_opt_map =
            (&FieldProbe::<_, H_MISSING>(&opt_map)).webui_typed_field("missing");
        let fell_back = PresentProbe(missing_in_opt_map)
            .webui_or_fallback(|| (&FieldProbe::<_, H_LABEL>(&opt_map)).webui_typed_field("label"));
        let mut map_buf = Vec::new();
        {
            let mut sink = BytesSink(&mut map_buf);
            ValueProbe(fell_back)
                .webui_write_escaped(&mut sink)
                .unwrap();
        }
        assert_eq!(String::from_utf8(map_buf).unwrap(), "from-map");

        // Borrowed slice &&[u32], Box<Vec<u32>>, and Arc<[u32]> iterate cleanly.
        let slice: &[u32] = &[1, 2, 3];
        let slice_ref: &&[u32] = &slice;
        assert_eq!(typed_iter(slice_ref, "s").unwrap().unwrap().len(), 3);
        let boxed_vec = Box::new(vec![10u32, 20]);
        assert_eq!(typed_iter(&boxed_vec, "bv").unwrap().unwrap().len(), 2);
        let arc_slice: Arc<[u32]> = Arc::from([4u32, 5, 6, 7]);
        assert_eq!(typed_iter(&arc_slice, "as").unwrap().unwrap().len(), 4);
    }

    #[test]
    fn default_eq_u64_delegates_to_exposed_state_ref_for_custom_numeric_types() {
        #[derive(Clone, Copy)]
        struct CustomFloat(f64);

        impl AotTypedValue for CustomFloat {
            fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                self.0.write_escaped(out)
            }
            fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                self.0.write_raw(out)
            }
            fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
                self,
                out: &mut W,
                prefix: &str,
            ) -> Result<()> {
                self.0.write_prefixed_attr(out, prefix)
            }
            fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                self.0.write_value_attr(out)
            }
            fn append_to_string(self, out: &mut String) {
                self.0.append_to_string(out);
            }
            fn is_truthy(self) -> bool {
                self.0.is_truthy()
            }
            fn eq_f64(self, rhs: f64) -> Option<bool> {
                self.0.eq_f64(rhs)
            }
            fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
                Some(StateRef::float(self.0))
            }
        }

        #[derive(Clone, Copy)]
        struct CustomUint(u64);

        impl AotTypedValue for CustomUint {
            fn write_escaped<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                self.0.write_escaped(out)
            }
            fn write_raw<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                self.0.write_raw(out)
            }
            fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
                self,
                out: &mut W,
                prefix: &str,
            ) -> Result<()> {
                self.0.write_prefixed_attr(out, prefix)
            }
            fn write_value_attr<W: ResponseWriter + ?Sized>(self, out: &mut W) -> Result<()> {
                self.0.write_value_attr(out)
            }
            fn append_to_string(self, out: &mut String) {
                self.0.append_to_string(out);
            }
            fn is_truthy(self) -> bool {
                self.0.is_truthy()
            }
            fn as_opt_state_ref(&self) -> Option<StateRef<'_>> {
                Some(StateRef::uint(self.0))
            }
        }

        #[derive(Clone, Copy)]
        struct NoStateRef;

        impl AotTypedValue for NoStateRef {
            fn write_escaped<W: ResponseWriter + ?Sized>(self, _out: &mut W) -> Result<()> {
                Ok(())
            }
            fn write_raw<W: ResponseWriter + ?Sized>(self, _out: &mut W) -> Result<()> {
                Ok(())
            }
            fn write_prefixed_attr<W: ResponseWriter + ?Sized>(
                self,
                _out: &mut W,
                _prefix: &str,
            ) -> Result<()> {
                Ok(())
            }
            fn write_value_attr<W: ResponseWriter + ?Sized>(self, _out: &mut W) -> Result<()> {
                Ok(())
            }
            fn append_to_string(self, _out: &mut String) {}
            fn is_truthy(self) -> bool {
                false
            }
        }

        let pow63 = CustomFloat(9_223_372_036_854_775_808.0);
        assert_eq!(
            ValueProbe(pow63).webui_eq_u64(9_223_372_036_854_775_808),
            Some(true)
        );
        assert_eq!(
            ValueProbe(pow63).webui_eq_u64(9_223_372_036_854_775_809),
            Some(false)
        );

        let max_u64 = CustomUint(u64::MAX);
        assert_eq!(ValueProbe(max_u64).webui_eq_u64(u64::MAX), Some(true));
        assert_eq!(ValueProbe(max_u64).webui_eq_u64(u64::MAX - 1), Some(false));

        assert_eq!(
            ValueProbe(NoStateRef).webui_eq_u64(9_223_372_036_854_775_808),
            Some(false)
        );
    }
}
