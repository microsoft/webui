// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{fmt, mem, ops::Range, sync::Arc};

use webui_protocol::i18n::{
    cardinal_index, exact_form, valid_locale, CardinalRules, MAX_MESSAGE_ARGS, MAX_PLURAL_FORMS,
};
use webui_state::{JsonTapeBuf, StateKind, StateObjectRef, StateRef};

use super::{MessageSink, Part};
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
    #[must_use = "pass the prepared locale to the document's render options"]
    pub fn prepare_locale_pack(&self, json: &str) -> Result<PreparedLocalePack> {
        PreparedLocalePack::from_slots(self.build_id(), json, self.server_message_masks()?)
    }

    #[inline]
    pub(crate) fn check_locale(&self, pack: Option<&PreparedLocalePack>) -> Result<()> {
        if let Some(pack) = pack {
            return pack.check_build(self.build_id());
        }
        if !self.protocol().body.messages.is_empty() {
            return Err(super::missing_pack_error(self.build_id()));
        }
        #[cfg(feature = "shards")]
        if self
            .sharded_store()
            .is_some_and(|store| !store.message_masks.is_empty())
        {
            return Err(super::missing_pack_error(self.build_id()));
        }
        Ok(())
    }
}

impl PreparedLocalePack {
    /// Prepare against the live-operand table emitted by the AOT compiler.
    #[doc(hidden)]
    pub fn from_slots(build_id: &str, json: &str, masks: &[u16]) -> Result<Self> {
        if build_id.is_empty() {
            return Err(missing_build_id());
        }
        let mut scratch = JsonTapeBuf::new();
        let tape = scratch.parse(json).map_err(invalid_pack_json)?;
        let (locale, messages) = super::read_pack(tape.root(), build_id)?;
        if !valid_locale(locale) {
            return Err(super::invalid_pack_field_error(
                "locale",
                "language[-Script][-REGION]",
            ));
        }
        let len = messages.len();
        if len != masks.len() {
            return Err(slot_count_error(masks.len(), len));
        }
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
        for (index, &mask) in masks.iter().enumerate() {
            let slot = u32::try_from(index).map_err(|_| pack_too_large())?;
            let raw = messages
                .get(index)
                .ok_or_else(|| super::missing_slot_error(slot, len))?;
            let plan = match raw.kind() {
                StateKind::Str(text) => Slot::Value(Phrase::Literal(storage.literal(text)?)),
                _ if mask == 0 => return Err(expected_literal(slot)),
                StateKind::Object(forms) => storage.plural(forms, slot, mask)?,
                _ => Slot::Value(storage.phrase(raw, slot, mask)?),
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
        if forms.len() > MAX_PLURAL_FORMS + 1 {
            return Err(too_many_forms(slot));
        }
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
        crate::small_sort::sort_by_key(&mut self.exact[first..], |&(n, _)| n);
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

    #[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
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
fn slot_count_error(expected: usize, actual: usize) -> HandlerError {
    HandlerError::InvalidState(if actual < expected {
        format!("server locale pack is missing slot {actual}; supply all {expected} slots from the matching manifest")
    } else {
        format!(
            "server locale pack has {actual} slots; expected {expected} from the matching manifest"
        )
    })
}

#[cold]
#[inline(never)]
fn expected_literal(slot: u32) -> HandlerError {
    HandlerError::InvalidState(format!("expected a static string at message slot {slot}; fold literal operands when compiling the catalog"))
}

#[cold]
#[inline(never)]
fn too_many_forms(slot: u32) -> HandlerError {
    HandlerError::InvalidState(format!(
        "message slot {slot} exceeds {MAX_PLURAL_FORMS} plural forms; split the message"
    ))
}

#[cold]
#[inline(never)]
fn invalid_form(slot: u32) -> HandlerError {
    HandlerError::InvalidState(format!("invalid plural branch in message slot {slot}; use a cardinal category or an exact form such as `=0`"))
}
