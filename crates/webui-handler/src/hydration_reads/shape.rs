// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashSet;

use serde::{
    ser::{SerializeMap, SerializeSeq},
    Serialize, Serializer,
};
use serde_json::Value;
use webui_protocol::compact::{CompactReadField, CompactReadPath, CompactReadPlan};
use webui_protocol::CompactProtocol;
use webui_state::{StateArrayRef, StateKind, StateObjectRef, StateRef};

use super::{compact_string_length, invalid_plan, scope_is_active, ReadSelection, Selector};
use crate::{write_script_safe_json_str, HandlerError, KeyView, ResponseWriter, Result};

impl<'a> Selector<'a> {
    fn at(self, node: u32) -> Self {
        Self { node, ..self }
    }

    fn identity(self) -> (*const CompactReadPlan, u32) {
        (std::ptr::from_ref(self.plan), self.node)
    }
}

impl<'a> ReadSelection<'a> {
    pub(crate) fn write(
        &self,
        writer: &mut dyn ResponseWriter,
        scratch: &mut Vec<u8>,
        state: StateRef<'_>,
        whole: KeyView<'_>,
    ) -> Result<()> {
        if state.as_object().is_none() {
            return writer.write("{}");
        }
        self.write_json(scratch, state, whole)?;
        let json = std::str::from_utf8(scratch).map_err(json_utf8_error)?;
        write_script_safe_json_str(writer, json)
    }

    pub(crate) fn write_json(
        &self,
        scratch: &mut Vec<u8>,
        state: StateRef<'_>,
        whole: KeyView<'_>,
    ) -> Result<()> {
        self.write_json_ordered(scratch, state, whole, false)
    }

    pub(crate) fn write_partial_json(
        &self,
        scratch: &mut Vec<u8>,
        state: StateRef<'_>,
        whole: KeyView<'_>,
    ) -> Result<()> {
        self.write_json_ordered(scratch, state, whole, crate::serde_json_preserves_order())
    }

    fn write_json_ordered(
        &self,
        scratch: &mut Vec<u8>,
        state: StateRef<'_>,
        whole: KeyView<'_>,
        whole_before_narrow: bool,
    ) -> Result<()> {
        scratch.clear();
        let Some(source) = state.as_object() else {
            scratch.extend_from_slice(b"{}");
            return Ok(());
        };
        let mut walk = Walk {
            protocol: self.protocol,
            output: scratch,
            active_lazy: self.active_lazy.as_ref(),
            compact_lengths: false,
            todo: Vec::new(),
            frames: Vec::new(),
            seen: HashSet::new(),
        };
        walk.output.push(b'{');
        let mut first = true;
        if whole_before_narrow {
            // Mirrors `select_owned_state` under `serde_json/preserve_order`:
            // whole navigation keys are inserted first (in sorted order), then
            // narrow event-read roots follow (in sorted order).
            for name in whole.iter() {
                if name == crate::STATE_INJECT_KEY {
                    continue;
                }
                if let Some((value, raw)) = source.get_with_raw(name) {
                    write_field(walk.output, &mut first, name)?;
                    if let Some(raw) = raw {
                        walk.output.extend_from_slice(raw.as_bytes());
                    } else {
                        json(walk.output, &value)?;
                    }
                }
            }
            for (&name, selectors) in &self.roots {
                if name == crate::STATE_INJECT_KEY {
                    continue;
                }
                if let Some((value, raw)) = source.get_with_raw(name) {
                    write_field(walk.output, &mut first, name)?;
                    walk.compact_lengths = self.can_compact_strings(name);
                    walk.write_value(value, raw, selectors.as_slice())?;
                }
            }
        } else {
            let mut all = whole.iter().peekable();
            let mut narrow = self.roots.iter().peekable();
            while all.peek().is_some() || narrow.peek().is_some() {
                let (name, selectors) = if all
                    .peek()
                    .is_some_and(|name| narrow.peek().is_none_or(|(key, _)| name <= *key))
                {
                    (all.next().ok_or_else(invalid_plan)?, None)
                } else {
                    let (name, selectors) = narrow.next().ok_or_else(invalid_plan)?;
                    (*name, Some(selectors.as_slice()))
                };
                if name == crate::STATE_INJECT_KEY {
                    continue;
                }
                if let Some((value, raw)) = source.get_with_raw(name) {
                    write_field(walk.output, &mut first, name)?;
                    if let Some(selectors) = selectors {
                        walk.compact_lengths = self.can_compact_strings(name);
                        walk.write_value(value, raw, selectors)?;
                    } else if let Some(raw) = raw {
                        walk.output.extend_from_slice(raw.as_bytes());
                    } else {
                        json(walk.output, &value)?;
                    }
                }
            }
        }
        walk.output.push(b'}');
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Value,
    Truthy,
    Scope(Selector<'a>),
    Items(Selector<'a>),
}

#[derive(Clone, Copy)]
struct Read<'a> {
    path: &'a [CompactReadField],
    action: Action<'a>,
}

impl<'a> Read<'a> {
    fn new(path: &'a [CompactReadField], action: Action<'a>) -> Self {
        Self { path, action }
    }

    fn scope(selector: Selector<'a>) -> Self {
        Self::new(&[], Action::Scope(selector))
    }

    fn head(self, protocol: &'a CompactProtocol) -> Option<&'a str> {
        self.path.first().map(|field| protocol.str(field.key))
    }

    fn array_slot(self) -> usize {
        self.path.first().map_or(0, |field| {
            field
                .array_index_opt()
                .map_or(usize::MAX, |index| (index as usize).saturating_add(1))
        })
    }

    fn child(self) -> Self {
        Self::new(&self.path[1..], self.action)
    }

    fn reads_length(&self, protocol: &CompactProtocol) -> bool {
        is_length_read(protocol, self.path) && matches!(self.action, Action::Value | Action::Truthy)
    }
}

struct StringLength {
    length: usize,
}

impl Serialize for StringLength {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("StringLength", 1)?;
        state.serialize_field("length", &self.length)?;
        state.end()
    }
}

struct Walk<'a, 's, 'o> {
    protocol: &'a CompactProtocol,
    output: &'o mut Vec<u8>,
    active_lazy: Option<&'o HashSet<&'a str>>,
    compact_lengths: bool,
    todo: Vec<Read<'a>>,
    frames: Vec<Frame<'s>>,
    seen: HashSet<(*const CompactReadPlan, u32)>,
}

impl<'a, 's> Walk<'a, 's, '_> {
    fn write_value(
        &mut self,
        source: StateRef<'s>,
        raw: Option<&'s str>,
        selectors: &[Selector<'a>],
    ) -> Result<()> {
        self.todo.extend(selectors.iter().copied().map(Read::scope));
        self.descend(source, raw, 0)?;
        while let Some(frame) = self.frames.last_mut() {
            let start = self.todo.len();
            if let Some((child, child_raw)) =
                frame.next(self.protocol, &mut self.todo, self.output)?
            {
                self.descend(child, child_raw, start)?;
            } else {
                frame.close(self.output);
                self.todo.truncate(frame.start);
                self.frames.pop();
            }
        }
        Ok(())
    }

    fn expand(&mut self, start: usize) -> Result<(bool, bool)> {
        self.seen.clear();
        let mut truthy = false;
        let mut cursor = start;
        let mut kept = start;
        while let Some(read) = self.todo.get(cursor).copied() {
            cursor += 1;
            if read.path.is_empty() {
                match read.action {
                    Action::Value => return Ok((true, truthy)),
                    Action::Truthy => {
                        truthy = true;
                        continue;
                    }
                    Action::Scope(selector) => {
                        self.expand_scope(selector)?;
                        continue;
                    }
                    Action::Items(_) => {}
                }
            }
            self.todo[kept] = read;
            kept += 1;
        }
        self.todo.truncate(kept);
        Ok((false, truthy))
    }

    fn expand_scope(&mut self, selector: Selector<'a>) -> Result<()> {
        if !self.seen.insert(selector.identity()) {
            return Ok(());
        }
        let hr = &self.protocol.hydration_reads;
        let node = hr
            .plan_nodes(selector.plan)
            .get(selector.node as usize)
            .ok_or_else(invalid_plan)?;
        self.todo.extend(hr.node_values(node).iter().map(|value| {
            Read::new(
                hr.path_fields(value),
                if value.truthy {
                    Action::Truthy
                } else {
                    Action::Value
                },
            )
        }));
        self.todo.extend(hr.node_repeats(node).iter().map(|edge| {
            Read::new(
                hr.repeat_fields(edge),
                Action::Items(selector.at(edge.item)),
            )
        }));
        self.todo.extend(
            hr.node_scopes(node)
                .iter()
                .filter(|edge| scope_is_active(self.protocol, edge, self.active_lazy))
                .map(|edge| Read::scope(selector.at(edge.node))),
        );
        Ok(())
    }

    fn descend(&mut self, value: StateRef<'s>, raw: Option<&'s str>, start: usize) -> Result<()> {
        let (full, truthy) = self.expand(start)?;
        if full {
            self.todo.truncate(start);
            if let Some(raw) = raw.or_else(|| value.compact_raw_json()) {
                self.output.extend_from_slice(raw.as_bytes());
                return Ok(());
            }
            return json(self.output, &value);
        }
        let protocol = self.protocol;
        let reads = &mut self.todo[start..];
        let kind = match value.kind() {
            StateKind::Object(obj) => {
                crate::small_sort::sort_by_key(reads, |read| read.head(protocol));
                self.output.push(b'{');
                FrameKind::Object {
                    obj,
                    cursor: start,
                    first: true,
                    truthy,
                }
            }
            StateKind::Array(items) => {
                if let Some(fields) = flat_item_fields(protocol, reads, items)? {
                    self.todo.truncate(start);
                    return json(
                        self.output,
                        &FlatItems {
                            protocol,
                            items,
                            fields,
                            compact_lengths: self.compact_lengths && fields.len() == 1,
                        },
                    );
                }
                crate::small_sort::sort_by_key(reads, |read| read.array_slot());
                let each_end = start + reads.partition_point(|read| read.path.is_empty());
                self.output.push(b'[');
                FrameKind::Array {
                    items,
                    each_end,
                    cursor: each_end,
                    index: 0,
                }
            }
            StateKind::Str(text) if !truthy && reads.iter().any(|r| r.reads_length(protocol)) => {
                let compact = self.compact_lengths
                    && compact_string_length(text.len())
                    && reads.iter().all(|r| r.reads_length(protocol));
                self.todo.truncate(start);
                return if compact {
                    json(self.output, &StringLength { length: text.len() })
                } else if let Some(raw) = raw {
                    self.output.extend_from_slice(raw.as_bytes());
                    Ok(())
                } else {
                    json(self.output, text)
                };
            }
            _ => {
                self.todo.truncate(start);
                if truthy {
                    if let Some(raw) = raw {
                        self.output.extend_from_slice(raw.as_bytes());
                        return Ok(());
                    }
                    return json(self.output, &value);
                }
                return json(self.output, &Value::Null);
            }
        };
        self.frames.push(Frame { start, kind });
        Ok(())
    }
}

fn is_length_read(protocol: &CompactProtocol, path: &[CompactReadField]) -> bool {
    matches!(path, [field] if protocol.str(field.key) == "length")
}

fn flat_item_fields<'a>(
    protocol: &'a CompactProtocol,
    reads: &[Read<'a>],
    items: StateArrayRef<'_>,
) -> Result<Option<&'a [CompactReadPath]>> {
    let [read] = reads else {
        return Ok(None);
    };
    let Action::Items(selector) = read.action else {
        return Ok(None);
    };
    if !read.path.is_empty() {
        return Ok(None);
    }
    let hr = &protocol.hydration_reads;
    let node = hr
        .plan_nodes(selector.plan)
        .get(selector.node as usize)
        .ok_or_else(invalid_plan)?;
    let values = hr.node_values(node);
    Ok((node.scopes_len == 0
        && node.reps_len == 0
        && values
            .iter()
            .all(|read| !read.truthy && read.fields_len == 1)
        && items.iter().all(|item| item.as_array().is_none()))
    .then_some(values))
}

struct FlatItems<'a> {
    protocol: &'a CompactProtocol,
    items: StateArrayRef<'a>,
    fields: &'a [CompactReadPath],
    compact_lengths: bool,
}

impl Serialize for FlatItems<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.items.len()))?;
        let hr = &self.protocol.hydration_reads;
        let keep_strings = self
            .fields
            .iter()
            .any(|read| is_length_read(self.protocol, hr.path_fields(read)));
        for item in self.items.iter() {
            seq.serialize_element(&FlatFields {
                protocol: self.protocol,
                item,
                fields: self.fields,
                keep_strings,
                compact_lengths: self.compact_lengths,
            })?;
        }
        seq.end()
    }
}

struct FlatFields<'a> {
    protocol: &'a CompactProtocol,
    item: StateRef<'a>,
    fields: &'a [CompactReadPath],
    keep_strings: bool,
    compact_lengths: bool,
}

impl Serialize for FlatFields<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let item = match self.item.kind() {
            StateKind::Object(item) => item,
            StateKind::Str(text) if self.keep_strings => {
                return if self.compact_lengths && compact_string_length(text.len()) {
                    StringLength { length: text.len() }.serialize(serializer)
                } else {
                    serializer.serialize_str(text)
                };
            }
            _ => return serializer.serialize_none(),
        };
        let hr = &self.protocol.hydration_reads;
        let mut map = serializer.serialize_map(None)?;
        for read in self.fields {
            let field = self.protocol.str(hr.path_fields(read)[0].key);
            if let Some(value) = item.get(field) {
                map.serialize_entry(field, &value)?;
            }
        }
        map.end()
    }
}

struct Frame<'s> {
    start: usize,
    kind: FrameKind<'s>,
}

enum FrameKind<'s> {
    Object {
        obj: StateObjectRef<'s>,
        cursor: usize,
        first: bool,
        truthy: bool,
    },
    Array {
        items: StateArrayRef<'s>,
        each_end: usize,
        cursor: usize,
        index: usize,
    },
}

impl<'s> Frame<'s> {
    fn next(
        &mut self,
        protocol: &CompactProtocol,
        todo: &mut Vec<Read<'_>>,
        out: &mut Vec<u8>,
    ) -> Result<Option<(StateRef<'s>, Option<&'s str>)>> {
        match &mut self.kind {
            FrameKind::Object {
                obj, cursor, first, ..
            } => next_field(protocol, *obj, (cursor, first), todo, out),
            FrameKind::Array {
                items,
                each_end,
                cursor,
                index,
            } => next_item(*items, self.start..*each_end, cursor, index, (todo, out)),
        }
    }

    fn close(&self, out: &mut Vec<u8>) {
        match self.kind {
            FrameKind::Object {
                obj, first, truthy, ..
            } => {
                if truthy && first && !obj.is_empty() {
                    out.extend_from_slice(br#""":null"#);
                }
                out.push(b'}');
            }
            FrameKind::Array { .. } => out.push(b']'),
        }
    }
}

fn next_field<'s>(
    protocol: &CompactProtocol,
    obj: StateObjectRef<'s>,
    state: (&mut usize, &mut bool),
    todo: &mut Vec<Read<'_>>,
    out: &mut Vec<u8>,
) -> Result<Option<(StateRef<'s>, Option<&'s str>)>> {
    let (cursor, first) = state;
    let end = todo.len();
    while *cursor < end {
        let start = *cursor;
        let head = todo[start].head(protocol);
        *cursor += todo[start..end].partition_point(|read| read.head(protocol) == head);
        let Some(head) = head else {
            continue;
        };
        if let Some(entry) = obj.get_with_raw(head) {
            write_field(out, first, head)?;
            for i in start..*cursor {
                todo.push(todo[i].child());
            }
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

fn next_item<'s>(
    items: StateArrayRef<'s>,
    each: std::ops::Range<usize>,
    cursor: &mut usize,
    index: &mut usize,
    (todo, out): (&mut Vec<Read<'_>>, &mut Vec<u8>),
) -> Result<Option<(StateRef<'s>, Option<&'s str>)>> {
    let end = todo.len();
    while let Some(entry) = items.get_with_raw(*index) {
        if *index != 0 {
            out.push(b',');
        }
        let key = *index + 1;
        *index += 1;
        let start = *cursor;
        *cursor += todo[start..end].partition_point(|read| read.array_slot() == key);
        if each.is_empty() && start == *cursor {
            out.extend_from_slice(b"null");
            continue;
        }
        for i in each {
            let Action::Items(selector) = todo[i].action else {
                return Err(invalid_plan());
            };
            todo.push(Read::scope(selector));
        }
        for i in start..*cursor {
            todo.push(todo[i].child());
        }
        return Ok(Some(entry));
    }
    Ok(None)
}

fn write_field(out: &mut Vec<u8>, first: &mut bool, name: &str) -> Result<()> {
    if !std::mem::replace(first, false) {
        out.push(b',');
    }
    json(out, name)?;
    out.push(b':');
    Ok(())
}

fn json(out: &mut Vec<u8>, value: &(impl Serialize + ?Sized)) -> Result<()> {
    serde_json::to_writer(out, value).map_err(json_writer_error)
}

#[cold]
#[inline(never)]
fn json_writer_error(error: serde_json::Error) -> HandlerError {
    HandlerError::Rendering(format!("failed to serialize hydration state: {error}"))
}

#[cold]
#[inline(never)]
fn json_utf8_error(error: std::str::Utf8Error) -> HandlerError {
    HandlerError::Rendering(format!("invalid hydration state UTF-8: {error}"))
}
