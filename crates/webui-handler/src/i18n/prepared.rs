// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{fmt, mem, ops::Range, sync::Arc};

use webui_protocol::i18n::{
    cardinal_index, exact_form, valid_locale, CardinalRules, MessageArgKind, MAX_MESSAGE_ARGS,
};
use webui_protocol::CompactBodyBlock;
use webui_state::{JsonTapeBuf, StateKind, StateObjectRef, StateRef};

use super::{MessageSink, Messages, Part, ResolvedLocalePack};
use crate::{HandlerError, Protocol, Result};

/// Immutable server translations shared by renders of one protocol build.
///
/// Cloning shares the backing storage. Cache by build, release, full locale
/// and wording variant, never by locale alone.
#[derive(Clone)]
pub struct PreparedLocalePack(Arc<Storage>);

impl fmt::Debug for PreparedLocalePack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedLocalePack")
            .field("build_id", &self.0.build_id)
            .field("locale", &self.0.locale)
            .field("slots", &self.0.slots.len())
            .finish()
    }
}

// A single allocation per column, not per message, form or insertion. All
// ranges are produced here from actual buffer boundaries, never read off wire.
struct Storage {
    build_id: Box<str>,
    locale: Box<str>,
    rules: Option<CardinalRules>,
    slots: Vec<Slot>,
    text: String,
    parts: Vec<Op>,
    plurals: Vec<Plural>,
    exact: Vec<(u64, Phrase)>,
}

#[derive(Clone, Copy)]
struct Span {
    start: u32,
    end: u32,
}

impl Span {
    fn new(start: usize, end: usize) -> Result<Self> {
        Ok(Self {
            start: u32::try_from(start).map_err(|_| pack_too_large())?,
            end: u32::try_from(end).map_err(|_| pack_too_large())?,
        })
    }

    fn range(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

#[derive(Clone, Copy)]
enum Slot {
    Value(Phrase),
    Plural(u32),
}

#[derive(Clone, Copy)]
enum Phrase {
    Literal(Span),
    Pattern(Span),
}

enum Op {
    Literal(Span),
    Argument(u8),
}

struct Plural {
    selector: usize,
    categories: [Phrase; 6],
    exact: Range<usize>,
}

impl Protocol {
    /// Prepare a compiled server pack (the contents of `server.json`, not state).
    /// Slot numbers are global across shards; loading a pack needs no route shards.
    pub fn prepare_locale_pack(&self, json: &str) -> Result<PreparedLocalePack> {
        PreparedLocalePack::parse(self.build_id(), json, Some(&self.protocol().body))
    }
}

impl PreparedLocalePack {
    /// Prepare the compiled `server.json` for a generated Rust renderer's `build_id()`.
    /// With a loaded protocol, prefer [`Protocol::prepare_locale_pack`].
    pub fn from_json(build_id: &str, json: &str) -> Result<Self> {
        Self::parse(build_id, json, None)
    }

    fn parse(build_id: &str, json: &str, body: Option<&CompactBodyBlock>) -> Result<Self> {
        if build_id.is_empty() {
            return Err(missing_build_id());
        }
        let mut scratch = JsonTapeBuf::new();
        let tape = scratch.parse(json).map_err(invalid_pack_json)?;
        let (locale, messages) = ResolvedLocalePack::read_pack(Some(tape.root()), build_id)?;
        if !valid_locale(locale) {
            return Err(super::invalid_pack_field_error(
                "locale",
                "language[-Script][-REGION]",
            ));
        }
        let len = messages.len();
        let allowed = body.map(|body| allowed_arguments(body, len)).transpose()?;
        let mut storage = Storage {
            build_id: build_id.into(),
            locale: locale.into(),
            rules: CardinalRules::for_locale(locale),
            slots: Vec::with_capacity(len),
            text: String::with_capacity(json.len()),
            parts: Vec::new(),
            plurals: Vec::new(),
            exact: Vec::new(),
        };
        for index in 0..len {
            let slot = u32::try_from(index).map_err(|_| pack_too_large())?;
            let raw = messages
                .get(index)
                .ok_or_else(|| super::missing_slot_error(slot, len))?;
            let mask = allowed.as_ref().map_or(u16::MAX, |args| args[index]);
            let plan = match raw.as_object() {
                Some(forms) => storage.plural(forms, slot, mask)?,
                None => Slot::Value(storage.phrase(raw, slot, mask)?),
            };
            storage.slots.push(plan);
        }
        storage.text.shrink_to_fit();
        storage.parts.shrink_to_fit();
        storage.plurals.shrink_to_fit();
        storage.exact.shrink_to_fit();
        Ok(Self(Arc::new(storage)))
    }

    /// Estimated native heap storage, counted once across all clones.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        let s = &self.0;
        mem::size_of::<Storage>()
            + s.build_id.len()
            + s.locale.len()
            + s.text.capacity()
            + s.slots.capacity() * mem::size_of::<Slot>()
            + s.parts.capacity() * mem::size_of::<Op>()
            + s.plurals.capacity() * mem::size_of::<Plural>()
            + s.exact.capacity() * mem::size_of::<(u64, Phrase)>()
    }

    pub(super) fn view(&self, build_id: &str) -> Result<ResolvedLocalePack<'_>> {
        self.check_build(build_id)?;
        Ok(ResolvedLocalePack {
            locale: &self.0.locale,
            rules: self.0.rules,
            messages: Messages::Prepared(self),
        })
    }

    #[inline]
    pub(super) fn program(&self, slot: u32) -> Result<Invocation<'_>> {
        let data = &self.0;
        let op = data
            .slots
            .get(slot as usize)
            .ok_or_else(|| super::missing_slot_error(slot, data.slots.len()))?;
        Ok(Invocation { data, op })
    }

    pub(crate) fn check_build(&self, build_id: &str) -> Result<()> {
        let id = self.0.build_id.as_ref();
        if id != build_id {
            return Err(super::pack_id_mismatch_error(id, build_id));
        }
        Ok(())
    }
}

// One transient mask per slot, not per use. Unloaded shards still check
// operands at evaluation; literals were folded and cannot be read at runtime.
fn allowed_arguments(body: &CompactBodyBlock, len: usize) -> Result<Vec<u16>> {
    const _: () = assert!(MAX_MESSAGE_ARGS <= u16::BITS as usize);
    let mut masks = vec![u16::MAX; len];
    for message in &body.messages {
        let mask = masks
            .get_mut(message.slot as usize)
            .ok_or_else(|| super::missing_slot_error(message.slot, len))?;
        let args = body.message_args(message);
        if args.len() > MAX_MESSAGE_ARGS {
            return Err(crate::too_many_message_args_error(message.slot, args.len()));
        }
        let mut paths = 0;
        for (index, arg) in args.iter().enumerate() {
            if arg.kind == MessageArgKind::Path {
                paths |= 1 << index;
            }
        }
        *mask &= paths;
    }
    Ok(masks)
}

impl Storage {
    fn literal(&mut self, text: &str) -> Result<Span> {
        let start = self.text.len();
        self.text.push_str(text);
        Span::new(start, self.text.len())
    }

    fn phrase(&mut self, program: StateRef<'_>, slot: u32, allowed: u16) -> Result<Phrase> {
        let parts = match program.kind() {
            StateKind::Str(text) => return self.literal(text).map(Phrase::Literal),
            StateKind::Array(parts) => parts,
            _ => return Err(super::invalid_program_kind_error(slot, program)),
        };
        let start = self.parts.len();
        super::visit_parts(parts, slot, MAX_MESSAGE_ARGS, |part| {
            let op = match part {
                Part::Text(text) => Op::Literal(self.literal(text)?),
                Part::Argument(index) => {
                    check_argument(allowed, slot, index)?;
                    Op::Argument(u8::try_from(index).map_err(|_| invalid_argument(slot, index))?)
                }
            };
            self.parts.push(op);
            Ok(())
        })?;
        Span::new(start, self.parts.len()).map(Phrase::Pattern)
    }

    fn plural(&mut self, forms: StateObjectRef<'_>, slot: u32, allowed: u16) -> Result<Slot> {
        let selector = super::selector_index(forms, slot, MAX_MESSAGE_ARGS)?;
        check_argument(allowed, slot, selector)?;
        let fallback = forms
            .get("other")
            .ok_or_else(|| super::missing_plural_other_error(slot))?;
        if self.rules.is_none() {
            return Err(super::unsupported_locale_error(&self.locale, slot));
        }
        let mut categories = [self.phrase(fallback, slot, allowed)?; 6];
        let first = self.exact.len();
        for index in 0..forms.len() {
            let (key, branch) = forms.entry_at(index).ok_or_else(|| invalid_form(slot))?;
            if matches!(key, "n" | "other") {
                continue;
            }
            let phrase = self.phrase(branch, slot, allowed)?;
            if let Some(category) = cardinal_index(key) {
                categories[category] = phrase;
            } else if let Some(count) = exact_form(key) {
                self.exact.push((count, phrase));
            } else {
                return Err(invalid_form(slot));
            }
        }
        self.exact[first..].sort_unstable_by_key(|&(n, _)| n);
        let id = u32::try_from(self.plurals.len()).map_err(|_| pack_too_large())?;
        self.plurals.push(Plural {
            selector,
            categories,
            exact: first..self.exact.len(),
        });
        Ok(Slot::Plural(id))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Invocation<'a> {
    data: &'a Storage,
    op: &'a Slot,
}

impl<'a> Invocation<'a> {
    #[inline]
    pub(super) fn literal(self) -> Option<&'a str> {
        match *self.op {
            Slot::Value(Phrase::Literal(span)) => Some(&self.data.text[span.range()]),
            _ => None,
        }
    }

    pub(super) fn selector(self, slot: u32, len: usize) -> Result<Option<usize>> {
        let Slot::Plural(id) = *self.op else {
            return Ok(None);
        };
        let index = self.data.plurals[id as usize].selector;
        if index >= len {
            return Err(super::arg_index_out_of_range_error(slot, index, len));
        }
        Ok(Some(index))
    }

    fn select(self, plural: &Plural, slot: u32, args: &[Option<StateRef<'_>>]) -> Result<Phrase> {
        let index = plural.selector;
        let value = args
            .get(index)
            .ok_or_else(|| super::arg_index_out_of_range_error(slot, index, args.len()))?;
        let count = super::parse_plural_count(*value, slot, index)?;
        let exact = &self.data.exact[plural.exact.clone()];
        if let Ok(i) = exact.binary_search_by_key(&count, |&(n, _)| n) {
            return Ok(exact[i].1);
        }
        let category = self
            .data
            .rules
            .and_then(|rules| cardinal_index(rules.select(count)))
            .ok_or_else(|| super::unsupported_locale_error(&self.data.locale, slot))?;
        Ok(plural.categories[category])
    }

    pub(super) fn render(
        self,
        slot: u32,
        args: &[Option<StateRef<'_>>],
        sink: &mut impl MessageSink,
    ) -> Result<()> {
        let phrase = match *self.op {
            Slot::Value(phrase) => phrase,
            Slot::Plural(id) => self.select(&self.data.plurals[id as usize], slot, args)?,
        };
        let parts = match phrase {
            Phrase::Literal(span) => return sink.write_text(&self.data.text[span.range()]),
            Phrase::Pattern(parts) => &self.data.parts[parts.range()],
        };
        for op in parts {
            match op {
                Op::Literal(span) => sink.write_text(&self.data.text[span.range()])?,
                &Op::Argument(index) => {
                    let index = usize::from(index);
                    let arg = args.get(index).ok_or_else(|| {
                        super::arg_index_out_of_range_error(slot, index, args.len())
                    })?;
                    super::write_scalar_arg(*arg, slot, index, sink)?;
                }
            }
        }
        Ok(())
    }
}

fn check_argument(allowed: u16, slot: u32, index: usize) -> Result<()> {
    if allowed & (1 << index) == 0 {
        return Err(invalid_argument(slot, index));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn pack_too_large() -> HandlerError {
    HandlerError::InvalidState("server locale pack exceeds the 32-bit slot or text limit; split the application into smaller builds".into())
}

#[cold]
#[inline(never)]
fn invalid_argument(slot: u32, index: usize) -> HandlerError {
    HandlerError::InvalidState(format!("message slot {slot} has no live argument {index}; recompile the catalog against this build's manifest"))
}

#[cold]
#[inline(never)]
fn invalid_pack_json(error: webui_state::TapeError) -> HandlerError {
    HandlerError::InvalidState(format!(
        "invalid server locale pack JSON: {error}. Supply the compiled server.json"
    ))
}

#[cold]
#[inline(never)]
fn missing_build_id() -> HandlerError {
    HandlerError::InvalidState(
        "a prepared locale pack requires a nonempty protocol build_id; rebuild the application"
            .into(),
    )
}

#[cold]
#[inline(never)]
fn invalid_form(slot: u32) -> HandlerError {
    HandlerError::InvalidState(format!("invalid plural branch in message slot {slot}; use a cardinal category or an exact form such as `=0`"))
}
