// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Formatting from a document's prepared locale. Only operands come from state.

mod prepared;
pub use prepared::PreparedLocalePack;

use webui_protocol::i18n::{MessageArgKind, MAX_COUNT, MAX_MESSAGE_ARGS, MAX_MESSAGE_INSERTIONS};
use webui_protocol::CompactBodyBlock;
use webui_state::{StateArrayRef, StateKind, StateObjectRef, StateRef};

use crate::{HandlerError, ResponseWriter, Result, STATE_INJECT_KEY};

pub(crate) const I18N_MEMBER: &str = "i18n";

/// Extract the checked handle for a localized renderer.
#[doc(hidden)]
#[inline]
pub fn require_locale<'a>(
    pack: Option<&'a PreparedLocalePack>,
    build_id: &str,
) -> Result<&'a PreparedLocalePack> {
    pack.ok_or_else(|| missing_pack_error(build_id))
}

/// Reject translations before projection can discard the reserved namespace.
#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
#[doc(hidden)]
#[inline]
pub fn reject_state_pack(state: StateRef<'_>) -> Result<()> {
    if let Some(metadata) = state
        .as_object()
        .filter(|root| root.has_webui_key())
        .and_then(|root| root.get(STATE_INJECT_KEY))
        .and_then(StateRef::as_object)
    {
        return reject_metadata_pack(metadata);
    }
    Ok(())
}

#[inline]
pub(crate) fn reject_metadata_pack(metadata: StateObjectRef<'_>) -> Result<()> {
    if metadata.get(I18N_MEMBER).is_some() {
        return Err(state_pack_error());
    }
    Ok(())
}

fn read_pack<'a>(value: StateRef<'a>, build_id: &str) -> Result<(&'a str, StateArrayRef<'a>)> {
    let pack = value
        .as_object()
        .ok_or_else(|| invalid_pack_kind_error(value))?;
    let id = pack
        .get("id")
        .and_then(StateRef::as_str)
        .ok_or_else(|| invalid_pack_field_error("id", "a string"))?;
    if id != build_id {
        return Err(pack_id_mismatch_error(id, build_id));
    }
    let locale = pack
        .get("locale")
        .and_then(StateRef::as_str)
        .ok_or_else(|| invalid_pack_field_error("locale", "a language tag"))?;
    let messages = pack
        .get("messages")
        .and_then(StateRef::as_array)
        .ok_or_else(|| invalid_pack_field_error("messages", "an array"))?;
    Ok((locale, messages))
}

impl PreparedLocalePack {
    // Only a missing selector can be pending during speculative lazy style
    // planning. Do not disguise malformed programs or invalid supplied counts.
    #[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
    pub(super) fn pending_count(
        &self,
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
    #[doc(hidden)]
    #[inline]
    pub fn write_escaped<W: ResponseWriter + ?Sized>(
        &self,
        slot: u32,
        args: &[Option<StateRef<'_>>],
        writer: &mut W,
    ) -> Result<()> {
        self.program(slot)?
            .render(slot, args, &mut EscapedWriterSink(writer))
    }

    /// Append plain text to an AOT attribute or forwarded property buffer.
    /// The enclosing attribute writer performs HTML escaping once.
    #[cfg(any(feature = "serde-json", test))]
    #[doc(hidden)]
    #[inline]
    pub fn append_raw(
        &self,
        slot: u32,
        args: &[Option<StateRef<'_>>],
        out: &mut String,
    ) -> Result<()> {
        self.program(slot)?
            .render(slot, args, &mut RawStringSink(out))
    }

    /// Append a speculative AOT attribute part, returning `false` only for a
    /// pending selector. Invalid supplied values are still render errors.
    #[cfg(feature = "serde-json")]
    #[doc(hidden)]
    pub fn append_if_ready(
        &self,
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
        program.render(slot, args, &mut RawStringSink(out))?;
        Ok(true)
    }

    // Labels, including folded calls, skip the operand table. The common
    // single-path case also avoids clearing storage for the other 15 operands.
    pub(super) fn render_compact<'v>(
        &self,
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
                return program.render(slot, &[resolve(body.str(arg.value))], sink);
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
        program.render(slot, args, sink)
    }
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
    if len.is_multiple_of(2) || len > 2 * MAX_MESSAGE_INSERTIONS + 1 {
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

#[cold]
#[inline(never)]
pub(crate) fn state_pack_error() -> HandlerError {
    HandlerError::InvalidState(format!(
        "remove `{STATE_INJECT_KEY}.{I18N_MEMBER}` from state; prepare the compiled server locale pack separately and pass it in the render options"
    ))
}

#[cold]
#[inline(never)]
fn missing_pack_error(build_id: &str) -> HandlerError {
    HandlerError::InvalidState(format!(
        "missing prepared server locale pack for build `{build_id}`. Prepare server.json for this build and pass the handle in the render options"
    ))
}

#[cold]
#[inline(never)]
fn invalid_pack_kind_error(value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "expected a compiled server locale pack object, found {}",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn invalid_pack_field_error(field: &str, expected: &str) -> HandlerError {
    HandlerError::InvalidState(format!("server locale pack `{field}` must be {expected}"))
}

#[cold]
#[inline(never)]
fn pack_id_mismatch_error(actual: &str, expected: &str) -> HandlerError {
    HandlerError::InvalidState(format!(
        "server locale pack id `{actual}` does not match protocol build_id `{expected}`; regenerate the pack from the matching manifest"
    ))
}

#[cold]
#[inline(never)]
fn missing_slot_error(slot: u32, len: usize) -> HandlerError {
    HandlerError::InvalidState(format!(
        "server locale pack is missing slot {slot} (pack has {len} slots)"
    ))
}

#[cold]
#[inline(never)]
fn invalid_program_kind_error(slot: u32, value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "server locale pack `messages[{slot}]` must be a string, parts array, or plural object, found {}",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn invalid_parts_length_error(slot: u32, len: usize) -> HandlerError {
    HandlerError::InvalidState(format!(
        "server locale pack `messages[{slot}]` parts array must have odd length and at most {MAX_MESSAGE_INSERTIONS} insertions, found {len} parts"
    ))
}

#[cold]
#[inline(never)]
fn invalid_parts_literal_error(slot: u32, index: usize, value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "server locale pack `messages[{slot}][{index}]` must be a literal string, found {}",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn invalid_arg_index_error(slot: u32, value: StateRef<'_>) -> HandlerError {
    HandlerError::InvalidState(format!(
        "server locale pack `messages[{slot}]` has invalid argument index ({})",
        value.kind_name()
    ))
}

#[cold]
#[inline(never)]
fn arg_index_out_of_range_error(slot: u32, index: usize, arg_len: usize) -> HandlerError {
    HandlerError::InvalidState(format!(
        "server locale pack `messages[{slot}]` references argument index {index}, but only {arg_len} arguments are available"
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
        "server locale pack `messages[{slot}]` plural object is missing selector field `n`"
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
        "server locale pack `messages[{slot}]` plural object is missing mandatory `other` branch"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_state::JsonTapeBuf;

    fn format_message(
        pack: &PreparedLocalePack,
        slot: u32,
        args: &[Option<StateRef<'_>>],
    ) -> Result<String> {
        let mut out = String::new();
        pack.append_raw(slot, args, &mut out)?;
        Ok(out)
    }

    #[cfg(feature = "serde-json")]
    #[test]
    fn lazy_selection_waits_only_for_the_missing_count() -> Result<()> {
        let pack = PreparedLocalePack::from_slots(
            "b",
            r#"{"id":"b","locale":"en","messages":[{"n":0,"other":"ready"}]}"#,
            &[1],
        )?;
        let mut text = String::new();
        assert!(!pack.append_if_ready(0, &[None], &mut text)?);
        assert!(pack
            .append_if_ready(0, &[Some(StateRef::null())], &mut text)
            .is_err());
        assert!(text.is_empty());
        assert!(pack.append_if_ready(0, &[Some(StateRef::uint(2))], &mut text)?);
        assert_eq!(text, "ready");
        Ok(())
    }

    #[test]
    fn integral_floats_match_browser_cardinal_display() -> Result<()> {
        let pack = PreparedLocalePack::from_slots(
            "b",
            r#"{"id":"b","locale":"en","messages":[
                {"n":0,"=0":["",0," empty"],"one":["",0," item"],"other":["",0," items"]}
            ]}"#,
            &[1],
        )?;
        for (value, expected) in [(-0.0, "0 empty"), (1.0, "1 item"), (2.0, "2 items")] {
            assert_eq!(
                format_message(&pack, 0, &[Some(StateRef::float(value))])?,
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn number_substitutions_match_browser_notation_thresholds() -> Result<()> {
        let pack = PreparedLocalePack::from_slots(
            "b",
            r#"{"id":"b","locale":"en","messages":[["",0,""]]}"#,
            &[1],
        )?;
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
                format_message(&pack, 0, &[Some(StateRef::float(value))])?,
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn format_message_static_parts_and_plural_via_tape() -> Result<()> {
        let pack = PreparedLocalePack::from_slots(
            "build-1",
            r#"{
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
            }"#,
            &[0, 3, 1],
        )?;
        assert_eq!(format_message(&pack, 0, &[])?, "Static <label>");
        assert_eq!(
            format_message(
                &pack,
                1,
                &[Some(StateRef::str("first")), Some(StateRef::uint(42))]
            )?,
            "42 / first (42)"
        );
        for (n, expected) in [(0, "No files"), (1, "1 file"), (5, "5 files")] {
            assert_eq!(
                format_message(&pack, 2, &[Some(StateRef::uint(n))])?,
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn format_message_exact_match_takes_precedence_over_cldr() -> Result<()> {
        let pack = PreparedLocalePack::from_slots(
            "b1",
            r#"{"id":"b1","locale":"en","messages":[
                {"n":0,"=1":"Exactly one","one":"CLDR one","other":"Many"}
            ]}"#,
            &[1],
        )?;
        assert_eq!(
            format_message(&pack, 0, &[Some(StateRef::uint(1))])?,
            "Exactly one"
        );
        Ok(())
    }

    #[test]
    fn format_message_rejects_missing_mismatched_and_malformed_packs() {
        assert!(require_locale(None, "b1").is_err());
        for input in [
            r#"{}"#,
            r#"{"id":"other","locale":"en","messages":["Hi"]}"#,
            r#"{"id":"b1","locale":"en","messages":[["even", 0]]}"#,
            r#"{"id":"b1","locale":"en","messages":[["a", 2, "b"]]}"#,
        ] {
            assert!(matches!(
                PreparedLocalePack::from_slots("b1", input, &[1]),
                Err(HandlerError::InvalidState(_))
            ));
        }
    }

    #[test]
    fn format_message_rejects_invalid_operands_without_coercion() -> Result<()> {
        let pack = PreparedLocalePack::from_slots(
            "b1",
            r#"{"id":"b1","locale":"en","messages":[
                ["Hi ",0,"!"], {"n":0,"one":"1","other":"many"}
            ]}"#,
            &[1, 1],
        )?;
        let mut buf = JsonTapeBuf::new();
        let tape = buf
            .parse(r#"{"obj":{"a":1},"arr":[1,2]}"#)
            .map_err(|e| HandlerError::InvalidState(e.to_string()))?;
        let root = tape.root();
        for key in ["obj", "arr"] {
            assert!(matches!(
                format_message(&pack, 0, &[root.get(key)]),
                Err(HandlerError::TypeError(_))
            ));
        }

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
                format_message(&pack, 1, &[bad]),
                Err(HandlerError::TypeError(_))
            ));
        }
        Ok(())
    }
}
