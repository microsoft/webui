// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Immutable server locale pack resolution and message formatting.
//!
//! Prepared packs and reserved `$webui.i18n` state share the same slot evaluator.
//! Neither source is part of the state sent to clients.

#[cfg(feature = "prepared-locale")]
mod prepared;
#[cfg(feature = "prepared-locale")]
pub use prepared::PreparedLocalePack;

use webui_protocol::i18n::{CardinalRules, MessageArgKind, MAX_COUNT, MAX_MESSAGE_ARGS};
use webui_protocol::CompactBodyBlock;
use webui_state::{format_u64_bytes, StateArrayRef, StateKind, StateObjectRef, StateRef};

use crate::{HandlerError, ResponseWriter, Result, STATE_INJECT_KEY};

pub(crate) const I18N_MEMBER: &str = "i18n";

/// A document's fixed locale input. A frozen null pins the absence of a pack.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum LocalePackSource<'a> {
    Frozen(StateRef<'a>),
    #[cfg(feature = "prepared-locale")]
    Prepared(&'a PreparedLocalePack),
}

/// Validated, borrowed handle to a server locale pack for one render.
///
/// Resolved lazily on the first localized message and cached in the render
/// context so loops never re-validate `$webui.i18n` or re-parse the locale tag.
#[derive(Clone, Copy)]
pub struct ResolvedLocalePack<'state> {
    locale: &'state str,
    rules: Option<CardinalRules>,
    messages: Messages<'state>,
}

#[derive(Clone, Copy)]
enum Messages<'a> {
    State(StateArrayRef<'a>),
    #[cfg(feature = "prepared-locale")]
    Prepared(&'a PreparedLocalePack),
}

#[derive(Clone, Copy)]
enum Program<'a> {
    State(StateRef<'a>),
    #[cfg(feature = "prepared-locale")]
    Prepared(prepared::Invocation<'a>),
}

impl<'a> Program<'a> {
    #[inline]
    fn literal(self) -> Option<&'a str> {
        match self {
            Self::State(value) => value.as_str(),
            #[cfg(feature = "prepared-locale")]
            Self::Prepared(program) => program.literal(),
        }
    }

    #[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
    fn selector(self, slot: u32, arg_len: usize) -> Result<Option<usize>> {
        match self {
            Self::State(value) => value
                .as_object()
                .map(|p| selector_index(p, slot, arg_len))
                .transpose(),
            #[cfg(feature = "prepared-locale")]
            Self::Prepared(program) => program.selector(slot, arg_len),
        }
    }
}

impl<'state> ResolvedLocalePack<'state> {
    /// Resolve and validate `$webui.i18n` against the protocol's final `build_id`.
    pub fn resolve(state: StateRef<'state>, build_id: &str) -> Result<Self> {
        Self::resolve_pack(Self::source(state), build_id)
    }

    pub(super) fn source(state: StateRef<'state>) -> Option<StateRef<'state>> {
        state
            .as_object()
            .filter(|root| root.has_webui_key())
            .and_then(|root| root.get(STATE_INJECT_KEY))
            .and_then(StateRef::as_object)
            .and_then(|webui| webui.get(I18N_MEMBER))
    }

    pub(super) fn reject_duplicate(state: StateRef<'state>) -> Result<()> {
        if Self::source(state).is_some() {
            return Err(conflicting_inputs());
        }
        Ok(())
    }

    /// Resolve the document's fixed locale before consulting request state.
    pub fn from_input(
        state: StateRef<'state>,
        pinned: Option<LocalePackSource<'state>>,
        build_id: &str,
    ) -> Result<Self> {
        Self::for_selection(state, pinned, build_id)?.ok_or_else(|| missing_pack_error(build_id))
    }

    /// Resolve an optional pack for speculative lazy selection. A pinned null
    /// means the initial render had no pack, even if a later overlay has one.
    pub fn for_selection(
        state: StateRef<'state>,
        pinned: Option<LocalePackSource<'state>>,
        build_id: &str,
    ) -> Result<Option<Self>> {
        let source = match pinned {
            #[cfg(feature = "prepared-locale")]
            Some(LocalePackSource::Prepared(pack)) => return pack.view(build_id).map(Some),
            Some(LocalePackSource::Frozen(source)) => Some(source),
            None => Self::source(state),
        };
        if source.is_none_or(StateRef::is_null) {
            return Ok(None);
        }
        Self::resolve_pack(source, build_id).map(Some)
    }

    /// Validate a pre-extracted `$webui.i18n` value against `build_id`.
    pub fn resolve_pack(pack_val: Option<StateRef<'state>>, build_id: &str) -> Result<Self> {
        let (locale, messages) = Self::read_pack(pack_val, build_id)?;
        Ok(Self {
            locale,
            rules: CardinalRules::for_locale(locale),
            messages: Messages::State(messages),
        })
    }

    fn read_pack(
        pack_val: Option<StateRef<'state>>,
        build_id: &str,
    ) -> Result<(&'state str, StateArrayRef<'state>)> {
        let Some(pack_val) = pack_val else {
            return Err(missing_pack_error(build_id));
        };
        if pack_val.is_null() {
            return Err(missing_pack_error(build_id));
        }
        let Some(pack) = pack_val.as_object() else {
            return Err(invalid_pack_kind_error(pack_val));
        };

        let Some(id) = pack.get("id").and_then(StateRef::as_str) else {
            return Err(invalid_pack_field_error("id", "a string"));
        };
        if id != build_id {
            return Err(pack_id_mismatch_error(id, build_id));
        }

        let Some(locale) = pack
            .get("locale")
            .and_then(StateRef::as_str)
            .filter(|tag| !tag.is_empty())
        else {
            return Err(invalid_pack_field_error("locale", "a non-empty string"));
        };

        let Some(messages) = pack.get("messages").and_then(StateRef::as_array) else {
            return Err(invalid_pack_field_error("messages", "an array"));
        };

        Ok((locale, messages))
    }

    /// Look up the compiled program for `slot`.
    #[inline]
    fn program(self, slot: u32) -> Result<Program<'state>> {
        match self.messages {
            Messages::State(messages) => messages
                .get(slot as usize)
                .map(Program::State)
                .ok_or_else(|| missing_slot_error(slot, messages.len())),
            #[cfg(feature = "prepared-locale")]
            Messages::Prepared(pack) => pack.program(slot).map(Program::Prepared),
        }
    }

    // Only a missing selector can be pending during speculative lazy style
    // planning. Do not disguise malformed programs or invalid supplied counts.
    #[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
    pub(super) fn pending_count(
        self,
        body: &CompactBodyBlock,
        index: u32,
        missing: impl FnOnce(&str) -> bool,
    ) -> Result<bool> {
        let msg = body
            .messages
            .get(index as usize)
            .ok_or_else(|| crate::missing_message_record_error(index))?;
        let args = body.message_args(msg);
        let Some(index) = self.program(msg.slot)?.selector(msg.slot, args.len())? else {
            return Ok(false);
        };
        let arg = &args[index];
        Ok(arg.kind == MessageArgKind::Path && missing(body.str(arg.value)))
    }

    /// Write an AOT message directly to its HTML sink. No intermediate label
    /// or per-row argument vector is allocated.
    #[cfg(feature = "serde-json")]
    #[inline]
    pub fn write_escaped<W: ResponseWriter + ?Sized>(
        self,
        slot: u32,
        args: &[Option<StateRef<'_>>],
        writer: &mut W,
    ) -> Result<()> {
        self.eval_program(
            self.program(slot)?,
            slot,
            args,
            &mut EscapedWriterSink(writer),
        )
    }

    /// Append plain text to an AOT attribute or forwarded property buffer.
    /// The enclosing attribute writer performs HTML escaping once.
    #[cfg(feature = "serde-json")]
    #[inline]
    pub fn append_raw(
        self,
        slot: u32,
        args: &[Option<StateRef<'_>>],
        out: &mut String,
    ) -> Result<()> {
        self.eval_program(self.program(slot)?, slot, args, &mut RawStringSink(out))
    }

    /// Append a speculative AOT attribute part, returning `false` only for a
    /// pending selector. Invalid supplied values are still render errors.
    #[cfg(feature = "serde-json")]
    pub fn append_if_ready(
        self,
        slot: u32,
        args: &[Option<StateRef<'_>>],
        out: &mut String,
    ) -> Result<bool> {
        let program = self.program(slot)?;
        if let Some(index) = program.selector(slot, args.len())? {
            if args[index].is_none() {
                return Ok(false);
            }
        }
        self.eval_program(program, slot, args, &mut RawStringSink(out))?;
        Ok(true)
    }

    // Labels, including folded calls, skip the operand table. The common
    // single-path case also avoids clearing storage for the other 15 operands.
    pub(super) fn render_compact<'v>(
        self,
        body: &CompactBodyBlock,
        index: u32,
        resolve: impl Fn(&str) -> Option<StateRef<'v>>,
        sink: &mut impl MessageSink,
    ) -> Result<()> {
        let message = body
            .messages
            .get(index as usize)
            .ok_or_else(|| crate::missing_message_record_error(index))?;
        let slot = message.slot;
        let program = self.program(slot)?;
        if let Some(text) = program.literal() {
            return sink.write_text(text);
        }
        let operands = body.message_args(message);
        if let [arg] = operands {
            if arg.kind == MessageArgKind::Path {
                return self.eval_program(program, slot, &[resolve(body.str(arg.value))], sink);
            }
        }
        let mut args = [None; MAX_MESSAGE_ARGS];
        let args = args
            .get_mut(..operands.len())
            .ok_or_else(|| crate::too_many_message_args_error(slot, operands.len()))?;
        for (value, arg) in args.iter_mut().zip(operands) {
            if arg.kind == MessageArgKind::Path {
                *value = resolve(body.str(arg.value));
            }
        }
        self.eval_program(program, slot, args, sink)
    }

    fn eval_program(
        self,
        program: Program<'state>,
        slot: u32,
        args: &[Option<StateRef<'_>>],
        sink: &mut impl MessageSink,
    ) -> Result<()> {
        let value = match program {
            Program::State(value) => value,
            #[cfg(feature = "prepared-locale")]
            Program::Prepared(plan) => return plan.render(slot, args, sink),
        };
        match value.kind() {
            StateKind::Str(text) => sink.write_text(text),
            StateKind::Array(parts) => eval_parts(parts, slot, args, sink),
            StateKind::Object(plural) => {
                let branch = self.select_plural_branch(plural, slot, args)?;
                match branch.kind() {
                    StateKind::Str(text) => sink.write_text(text),
                    StateKind::Array(parts) => eval_parts(parts, slot, args, sink),
                    _ => Err(invalid_plural_branch_error(slot, branch)),
                }
            }
            _ => Err(invalid_program_kind_error(slot, value)),
        }
    }

    fn select_plural_branch(
        self,
        plural: StateObjectRef<'state>,
        slot: u32,
        args: &[Option<StateRef<'_>>],
    ) -> Result<StateRef<'state>> {
        let selector_idx = selector_index(plural, slot, args.len())?;
        let count = parse_plural_count(args[selector_idx], slot, selector_idx)?;

        // Exact `=N` match always takes precedence over CLDR cardinal categories.
        let mut exact_buf = [0u8; 21];
        let exact_key = format_exact_key(count, &mut exact_buf)?;
        if let Some(branch) = plural.get(exact_key) {
            return Ok(branch);
        }

        let Some(rules) = self.rules else {
            return Err(unsupported_locale_error(self.locale, slot));
        };
        let category = rules.select(count);
        if let Some(branch) = plural.get(category) {
            return Ok(branch);
        }

        plural
            .get("other")
            .ok_or_else(|| missing_plural_other_error(slot))
    }
}

#[cfg(test)]
fn format_message(
    state: StateRef<'_>,
    build_id: &str,
    slot: u32,
    args: &[Option<StateRef<'_>>],
) -> Result<String> {
    let pack = ResolvedLocalePack::resolve(state, build_id)?;
    let program = pack.program(slot)?;
    let mut out = String::new();
    pack.eval_program(program, slot, args, &mut RawStringSink(&mut out))?;
    Ok(out)
}

pub(super) trait MessageSink {
    fn write_text(&mut self, text: &str) -> Result<()>;

    /// Plain JSON scalars (numbers and booleans) never contain HTML-special bytes.
    #[inline]
    fn write_plain_scalar(&mut self, text: &str) -> Result<()> {
        self.write_text(text)
    }
}

pub(super) struct EscapedWriterSink<'a, W: ?Sized>(pub(super) &'a mut W);

impl<W: ResponseWriter + ?Sized> MessageSink for EscapedWriterSink<'_, W> {
    #[inline]
    fn write_text(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.0.write_escaped(text)
    }

    #[inline]
    fn write_plain_scalar(&mut self, text: &str) -> Result<()> {
        self.0.write(text)
    }
}

pub(super) struct RawStringSink<'a>(pub(super) &'a mut String);

impl MessageSink for RawStringSink<'_> {
    #[inline]
    fn write_text(&mut self, text: &str) -> Result<()> {
        self.0.push_str(text);
        Ok(())
    }
}

fn eval_parts(
    parts: StateArrayRef<'_>,
    slot: u32,
    args: &[Option<StateRef<'_>>],
    sink: &mut impl MessageSink,
) -> Result<()> {
    visit_parts(parts, slot, args.len(), |part| match part {
        Part::Text(text) => sink.write_text(text),
        Part::Argument(index) => write_scalar_arg(args[index], slot, index, sink),
    })
}

enum Part<'a> {
    Text(&'a str),
    Argument(usize),
}

#[inline]
fn visit_parts(
    parts: StateArrayRef<'_>,
    slot: u32,
    arg_len: usize,
    mut visit: impl FnMut(Part<'_>) -> Result<()>,
) -> Result<()> {
    let len = parts.len();
    if len.is_multiple_of(2) {
        return Err(invalid_parts_length_error(slot, len));
    }
    for index in 0..len {
        let Some(elem) = parts.get(index) else {
            return Err(invalid_parts_length_error(slot, len));
        };
        if index.is_multiple_of(2) {
            let Some(lit) = elem.as_str() else {
                return Err(invalid_parts_literal_error(slot, index, elem));
            };
            if !lit.is_empty() {
                visit(Part::Text(lit))?;
            }
        } else {
            visit(Part::Argument(parse_arg_index(elem, slot, arg_len)?))?;
        }
    }
    Ok(())
}

fn write_scalar_arg(
    arg: Option<StateRef<'_>>,
    slot: u32,
    arg_idx: usize,
    sink: &mut impl MessageSink,
) -> Result<()> {
    let Some(val) = arg else {
        return Ok(());
    };
    match val.kind() {
        StateKind::Null => Ok(()),
        StateKind::Str(text) => {
            if !text.is_empty() {
                sink.write_text(text)?;
            }
            Ok(())
        }
        StateKind::Bool(_) | StateKind::Int(_) | StateKind::Uint(_) => {
            let mut buf = [0u8; 48];
            let rendered = val
                .format_plain_scalar(&mut buf)
                .ok_or_else(|| non_scalar_arg_error(slot, arg_idx, val))?;
            sink.write_plain_scalar(rendered)
        }
        StateKind::Float(_) => {
            let mut buf = [0u8; 48];
            let rendered = val
                .format_plain_scalar(&mut buf)
                .ok_or_else(|| non_scalar_arg_error(slot, arg_idx, val))?;
            write_message_float(rendered, sink)
        }
        StateKind::Array(_) | StateKind::Object(_) => Err(non_scalar_arg_error(slot, arg_idx, val)),
    }
}

// Preserve the JSON formatter's shortest digits, but use JS Number.toString's
// decimal interval for display. Do not change the serialized state itself.
#[cold]
fn write_message_float(text: &str, sink: &mut impl MessageSink) -> Result<()> {
    let Some((mantissa, exponent)) = text.split_once('e') else {
        let text = text.strip_suffix(".0").unwrap_or(text);
        return sink.write_plain_scalar(if text == "-0" { "0" } else { text });
    };
    let Ok(power @ -6..=20) = exponent.parse::<i8>() else {
        return sink.write_plain_scalar(text);
    };

    // A finite f64 has at most 17 significant digits, so the longest result
    // is a sign, "0.00000" and 17 digits. Trailing zeros are already filled.
    let mut decimal = [b'0'; 25];
    let digits = mantissa.trim_start_matches('-');
    let sign = mantissa.len() - digits.len();
    if sign != 0 {
        decimal[0] = b'-';
    }
    let places = usize::from(power.unsigned_abs()) + 1;
    let mut end = sign;
    if power < 0 {
        decimal[end + 1] = b'.';
        end += places;
    }
    for (index, digit) in digits.bytes().filter(|&b| b != b'.').enumerate() {
        if power >= 0 && index == places {
            decimal[end] = b'.';
            end += 1;
        }
        decimal[end] = digit;
        end += 1;
    }
    let len = end.max(sign + places);
    let plain = std::str::from_utf8(&decimal[..len])
        .map_err(|_| HandlerError::Invariant("invalid decimal number formatting".into()))?;
    sink.write_plain_scalar(plain)
}

fn selector_index(plural: StateObjectRef<'_>, slot: u32, arg_len: usize) -> Result<usize> {
    let selector = plural
        .get("n")
        .ok_or_else(|| missing_plural_selector_error(slot))?;
    parse_arg_index(selector, slot, arg_len)
}

fn parse_arg_index(val: StateRef<'_>, slot: u32, arg_len: usize) -> Result<usize> {
    let idx = match val.kind() {
        StateKind::Uint(u) => usize::try_from(u).ok(),
        StateKind::Int(i) if i >= 0 => usize::try_from(i).ok(),
        StateKind::Float(f) if f.is_finite() && f >= 0.0 && f.fract() == 0.0 => {
            (0..MAX_MESSAGE_ARGS).find(|&candidate| f == candidate as f64)
        }
        _ => None,
    };
    match idx {
        Some(index) if index < arg_len && index < MAX_MESSAGE_ARGS => Ok(index),
        Some(index) => Err(arg_index_out_of_range_error(slot, index, arg_len)),
        None => Err(invalid_arg_index_error(slot, val)),
    }
}

fn parse_plural_count(arg: Option<StateRef<'_>>, slot: u32, arg_idx: usize) -> Result<u64> {
    let Some(val) = arg else {
        return Err(invalid_plural_count_error(slot, arg_idx, "missing"));
    };
    match val.kind() {
        StateKind::Uint(u) if u <= MAX_COUNT => Ok(u),
        StateKind::Int(i) if i >= 0 => {
            let Ok(u) = u64::try_from(i) else {
                return Err(invalid_plural_count_error(
                    slot,
                    arg_idx,
                    "out-of-range integer",
                ));
            };
            if u <= MAX_COUNT {
                Ok(u)
            } else {
                Err(invalid_plural_count_error(slot, arg_idx, "unsafe integer"))
            }
        }
        StateKind::Float(f)
            if f.is_finite() && (0.0..=(MAX_COUNT as f64)).contains(&f) && f.fract() == 0.0 =>
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let u = f as u64;
            Ok(u)
        }
        _ => Err(invalid_plural_count_error(slot, arg_idx, val.kind_name())),
    }
}

#[inline]
fn format_exact_key(count: u64, buf: &mut [u8; 21]) -> Result<&str> {
    let mut digits_buf = [0u8; 20];
    let digits = format_u64_bytes(count, &mut digits_buf);
    buf[0] = b'=';
    let end = 1 + digits.len();
    buf[1..end].copy_from_slice(digits);
    // `=` and ASCII decimal digits are always valid UTF-8.
    std::str::from_utf8(&buf[..end])
        .map_err(|_| HandlerError::Invariant("invalid decimal count formatting".into()))
}

#[cold]
#[inline(never)]
pub(crate) fn conflicting_inputs() -> HandlerError {
    HandlerError::InvalidState(format!(
        "remove `{STATE_INJECT_KEY}.{I18N_MEMBER}` from initial state when using a prepared locale pack"
    ))
}

#[cold]
#[inline(never)]
fn missing_pack_error(build_id: &str) -> HandlerError {
    HandlerError::InvalidState(format!(
        "missing server locale pack in `{STATE_INJECT_KEY}.{I18N_MEMBER}` for build `{build_id}`. Pass the compiled server pack via state.`{STATE_INJECT_KEY}.{I18N_MEMBER}`"
    ))
}

#[cold]
#[inline(never)]
fn invalid_pack_kind_error(value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}` must be a locale pack object, found {}",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn invalid_pack_field_error(field: &str, expected: &str) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.{field}` must be {expected}"
    ))
}

#[cold]
#[inline(never)]
fn pack_id_mismatch_error(actual: &str, expected: &str) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.id` (`{actual}`) does not match protocol build_id (`{expected}`)"
    ))
}

#[cold]
#[inline(never)]
fn missing_slot_error(slot: u32, len: usize) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages` is missing slot {slot} (pack has {len} slots)"
    ))
}

#[cold]
#[inline(never)]
fn invalid_program_kind_error(slot: u32, value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}]` must be a string, parts array, or plural object, found {}",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn invalid_parts_length_error(slot: u32, len: usize) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}]` parts array must have odd length, found {len}"
    ))
}

#[cold]
#[inline(never)]
fn invalid_parts_literal_error(slot: u32, index: usize, value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}][{index}]` must be a literal string, found {}",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn invalid_arg_index_error(slot: u32, value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}]` has invalid argument index ({})",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn arg_index_out_of_range_error(slot: u32, index: usize, arg_len: usize) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}]` references argument index {index}, but only {arg_len} arguments are available"
    ))
}

#[cold]
#[inline(never)]
fn non_scalar_arg_error(slot: u32, arg_idx: usize, value: StateRef<'_>) -> HandlerError {
    HandlerError::TypeError(format!(
        "localized message slot {slot} argument {arg_idx} must be a scalar, found {}",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn missing_plural_selector_error(slot: u32) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}]` plural object is missing selector field `n`"
    ))
}

#[cold]
#[inline(never)]
fn invalid_plural_count_error(slot: u32, arg_idx: usize, found: &str) -> HandlerError {
    HandlerError::TypeError(format!(
        "localized plural message slot {slot} selector argument {arg_idx} must be a nonnegative safe integer (0..={MAX_COUNT}), found {found}"
    ))
}

#[cold]
#[inline(never)]
fn unsupported_locale_error(locale: &str, slot: u32) -> HandlerError {
    HandlerError::InvalidState(format!(
        "unsupported locale `{locale}` for plural message slot {slot}"
    ))
}

#[cold]
#[inline(never)]
fn missing_plural_other_error(slot: u32) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}]` plural object is missing mandatory `other` branch"
    ))
}

#[cold]
#[inline(never)]
fn invalid_plural_branch_error(slot: u32, value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{I18N_MEMBER}.messages[{slot}]` plural branch must be a string or parts array, found {}",
        value.kind_name()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_state::{JsonTapeBuf, StateSource};

    fn with_tape<T>(json: &str, f: impl FnOnce(StateRef<'_>) -> T) -> T {
        let mut buf = JsonTapeBuf::new();
        let tape = match buf.parse(json) {
            Ok(tape) => tape,
            Err(error) => panic!("test JSON should parse: {error}"),
        };
        f(tape.as_state_ref())
    }

    #[cfg(feature = "serde-json")]
    #[test]
    fn lazy_selection_pins_the_initial_pack_including_absence() -> Result<()> {
        with_tape(
            r#"{"$webui":{"i18n":{"id":"stale"}},"initial":{"id":"b","locale":"en","messages":[{"n":0,"other":"ready"}]}}"#,
            |state| {
                assert!(ResolvedLocalePack::for_selection(state, None, "b").is_err());
                assert!(ResolvedLocalePack::for_selection(
                    state,
                    Some(LocalePackSource::Frozen(StateRef::null())),
                    "b"
                )?
                .is_none());
                let Some(pack) = ResolvedLocalePack::for_selection(
                    state,
                    state.get("initial").map(LocalePackSource::Frozen),
                    "b",
                )?
                else {
                    panic!("expected pinned pack");
                };
                let mut text = String::new();
                assert!(!pack.append_if_ready(0, &[None], &mut text)?);
                assert!(text.is_empty());
                assert!(pack.append_if_ready(0, &[Some(StateRef::uint(2))], &mut text)?);
                assert_eq!(text, "ready");
                Ok(())
            },
        )
    }

    #[test]
    fn integral_floats_match_browser_cardinal_display() -> Result<()> {
        with_tape(
            r#"{"$webui":{"i18n":{"id":"b","locale":"en","messages":[
                {"n":0,"=0":["",0," empty"],"one":["",0," item"],"other":["",0," items"]}
            ]}}}"#,
            |state| {
                for (value, expected) in [(-0.0, "0 empty"), (1.0, "1 item"), (2.0, "2 items")] {
                    assert_eq!(
                        format_message(state, "b", 0, &[Some(StateRef::float(value))])?,
                        expected
                    );
                }
                Ok(())
            },
        )
    }

    #[test]
    fn number_substitutions_match_browser_notation_thresholds() -> Result<()> {
        with_tape(
            r#"{"$webui":{"i18n":{"id":"b","locale":"en","messages":[["",0,""]]}}}"#,
            |state| {
                for (value, expected) in [
                    (1e-7, "1e-7"),
                    (1e-6, "0.000001"),
                    (-1.23e-6, "-0.00000123"),
                    (1e-5, "0.00001"),
                    (1.0000000000000002e16, "10000000000000002"),
                    (-1.23456789e20, "-123456789000000000000"),
                    (1e21, "1e+21"),
                ] {
                    assert_eq!(
                        format_message(state, "b", 0, &[Some(StateRef::float(value))])?,
                        expected
                    );
                }
                Ok(())
            },
        )
    }

    #[test]
    fn format_message_static_parts_and_plural_via_tape() -> Result<()> {
        with_tape(
            r#"{
                "$webui": {
                    "i18n": {
                        "id": "build-1",
                        "locale": "en-US",
                        "messages": [
                            "Static <label>",
                            ["", 1, " / ", 0, " (", 1, ")"],
                            {
                                "n": 0,
                                "=0": "No files",
                                "one": ["", 0, " file"],
                                "other": ["", 0, " files"]
                            }
                        ]
                    }
                }
            }"#,
            |state| {
                assert_eq!(format_message(state, "build-1", 0, &[])?, "Static <label>");
                assert_eq!(
                    format_message(
                        state,
                        "build-1",
                        1,
                        &[Some(StateRef::str("first")), Some(StateRef::uint(42))],
                    )?,
                    "42 / first (42)"
                );
                assert_eq!(
                    format_message(state, "build-1", 2, &[Some(StateRef::uint(0))])?,
                    "No files"
                );
                assert_eq!(
                    format_message(state, "build-1", 2, &[Some(StateRef::uint(1))])?,
                    "1 file"
                );
                assert_eq!(
                    format_message(state, "build-1", 2, &[Some(StateRef::uint(5))])?,
                    "5 files"
                );
                Ok(())
            },
        )
    }

    #[test]
    fn format_message_exact_match_takes_precedence_over_cldr() -> Result<()> {
        with_tape(
            r#"{
                "$webui": {
                    "i18n": {
                        "id": "b1",
                        "locale": "en",
                        "messages": [
                            {
                                "n": 0,
                                "=1": "Exactly one",
                                "one": "CLDR one",
                                "other": "Many"
                            }
                        ]
                    }
                }
            }"#,
            |state| {
                let msg = format_message(state, "b1", 0, &[Some(StateRef::uint(1))])?;
                assert_eq!(msg, "Exactly one");
                Ok(())
            },
        )
    }

    #[test]
    fn format_message_rejects_missing_mismatched_and_malformed_packs() {
        with_tape(r#"{}"#, |state| {
            assert!(matches!(
                format_message(state, "b1", 0, &[]),
                Err(HandlerError::InvalidState(_))
            ));
        });

        with_tape(
            r#"{"$webui":{"i18n":{"id":"other","locale":"en","messages":["Hi"]}}}"#,
            |state| {
                assert!(matches!(
                    format_message(state, "b1", 0, &[]),
                    Err(HandlerError::InvalidState(_))
                ));
            },
        );

        with_tape(
            r#"{"$webui":{"i18n":{"id":"b1","locale":"en","messages":[["even", 0]]}}}"#,
            |state| {
                assert!(matches!(
                    format_message(state, "b1", 0, &[Some(StateRef::uint(1))]),
                    Err(HandlerError::InvalidState(_))
                ));
            },
        );

        with_tape(
            r#"{"$webui":{"i18n":{"id":"b1","locale":"en","messages":[["a", 2, "b"]]}}}"#,
            |state| {
                assert!(matches!(
                    format_message(state, "b1", 0, &[Some(StateRef::uint(1))]),
                    Err(HandlerError::InvalidState(_))
                ));
            },
        );
    }

    #[test]
    fn format_message_rejects_invalid_operands_without_coercion() {
        with_tape(
            r#"{
                "$webui": {
                    "i18n": {
                        "id": "b1",
                        "locale": "en",
                        "messages": [
                            ["Hi ", 0, "!"],
                            { "n": 0, "one": "1", "other": "many" }
                        ]
                    }
                },
                "obj": { "a": 1 },
                "arr": [1, 2]
            }"#,
            |state| {
                let Some(root) = state.as_object() else {
                    panic!("expected root object");
                };

                // Non-scalar text operands are rejected.
                assert!(matches!(
                    format_message(state, "b1", 0, &[root.get("obj")]),
                    Err(HandlerError::TypeError(_))
                ));
                assert!(matches!(
                    format_message(state, "b1", 0, &[root.get("arr")]),
                    Err(HandlerError::TypeError(_))
                ));

                // Plural count never coerces strings, rejects null, missing, negative, fractional, unsafe.
                for bad in [
                    None,
                    Some(StateRef::null()),
                    Some(StateRef::str("1")),
                    Some(StateRef::str("0")),
                    Some(StateRef::bool(true)),
                    Some(StateRef::int(-1)),
                    Some(StateRef::float(1.5)),
                    Some(StateRef::uint(MAX_COUNT + 1)),
                    root.get("obj"),
                    root.get("arr"),
                ] {
                    assert!(matches!(
                        format_message(state, "b1", 1, &[bad]),
                        Err(HandlerError::TypeError(_))
                    ));
                }
            },
        );
    }
}
