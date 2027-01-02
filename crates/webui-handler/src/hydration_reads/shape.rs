// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashSet;

use webui_protocol::compact::{CompactReadField, CompactReadPath};
use webui_protocol::CompactProtocol;
use webui_state::{
    write_json_str, write_json_u64, write_state_ref_json, StateArrayRef, StateKind, StateObjectRef,
    StateRef,
};

use super::{compact_string_length, invalid_plan, scope_is_active, ReadSelection, Selector};
use crate::{write_script_safe_json_str, HandlerError, KeyView, ResponseWriter, Result};

impl<'a> Selector<'a> {
    fn at(self, node: u32) -> Self {
        Self { node, ..self }
    }

    #[inline]
    fn global_node_id(self) -> u32 {
        self.plan.nodes_start.wrapping_add(self.node)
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

    #[cfg(feature = "serde-json")]
    pub(crate) fn write_partial_json(
        &self,
        scratch: &mut Vec<u8>,
        state: StateRef<'_>,
        whole: KeyView<'_>,
    ) -> Result<()> {
        self.write_json_ordered(scratch, state, whole, crate::serde_json_preserves_order())
    }

    /// Project one validated top-level event-read root directly into `out`,
    /// preserving verbatim raw JSON leaf spellings and whole repeat collections.
    ///
    /// Performs a single O(bytes) cursor pass over `raw` bounded by compiled
    /// read slots (`O(compiled_paths)` scratch), reusing one key-decoding
    /// scratch buffer and counting `.length` without allocating for large
    /// escaped strings.
    ///
    /// Returns `Ok(true)` when `key` was projected as an event-read root, or
    /// `Ok(false)` when `key` is not in this narrow selection.
    pub(crate) fn write_single_event_root_raw(
        &self,
        key: &str,
        raw: &str,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        let Some(selectors) = self.get_root(key) else {
            return Ok(false);
        };
        let mut expander = ScopeExpander {
            protocol: self.protocol,
            active_lazy: self.active_lazy.as_ref(),
            verbatim_events: true,
            todo: Vec::new(),
            seen: HashSet::new(),
        };
        expander
            .todo
            .extend(selectors.iter().copied().map(Read::scope));
        let (full, _) = expander.expand(0)?;
        if full || expander.todo.is_empty() {
            out.extend_from_slice(raw.as_bytes());
            return Ok(true);
        }
        let mut slots = vec![RawSlot::root(0..expander.todo.len())];
        scan_raw_slots(
            self.protocol,
            raw,
            (&mut slots, &mut expander.todo),
            self.can_compact_strings(key),
        )?;
        emit_raw_slots(&slots, out)?;
        Ok(true)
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
            expander: ScopeExpander {
                protocol: self.protocol,
                active_lazy: self.active_lazy.as_ref(),
                verbatim_events: false,
                todo: Vec::new(),
                seen: HashSet::new(),
            },
            output: scratch,
            compact_lengths: false,
            frames: Vec::new(),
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
                        write_state_ref_json(walk.output, value);
                    }
                }
            }
            for &(name, ref selectors) in &self.roots {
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
                    .is_some_and(|name| narrow.peek().is_none_or(|(key, _)| name <= key))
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
                        write_state_ref_json(walk.output, value);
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

fn write_string_length_json(out: &mut Vec<u8>, length: usize) {
    out.extend_from_slice(br#"{"length":"#);
    write_json_u64(out, length as u64);
    out.push(b'}');
}

struct ScopeExpander<'a, 'o> {
    protocol: &'a CompactProtocol,
    active_lazy: Option<&'o HashSet<&'a str>>,
    verbatim_events: bool,
    todo: Vec<Read<'a>>,
    seen: HashSet<u32>,
}

impl<'a> ScopeExpander<'a, '_> {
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
        let hr = &self.protocol.hydration_reads;
        let node = hr
            .plan_nodes(selector.plan)
            .get(selector.node as usize)
            .ok_or_else(invalid_plan)?;
        if !self.seen.insert(selector.global_node_id()) {
            return Ok(());
        }
        self.todo.extend(hr.node_values(node).iter().map(|value| {
            Read::new(
                hr.path_fields(value),
                if value.truthy && !self.verbatim_events {
                    Action::Truthy
                } else {
                    Action::Value
                },
            )
        }));
        self.todo.extend(hr.node_repeats(node).iter().map(|edge| {
            Read::new(
                hr.repeat_fields(edge),
                if self.verbatim_events {
                    Action::Value
                } else {
                    Action::Items(selector.at(edge.item))
                },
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
}

struct RawFieldEntry<'a> {
    key: &'a str,
    reads_start: usize,
    reads_end: usize,
    is_whole: bool,
    child: usize,
}

struct RawIndexEntry {
    index: usize,
    reads_start: usize,
    reads_end: usize,
    is_whole: bool,
    child: usize,
}

struct RawSlot<'a, 's> {
    fields: Vec<RawFieldEntry<'a>>,
    indices: Vec<RawIndexEntry>,
    max_encoded_key: usize,
    reads_start: usize,
    reads_end: usize,
    depth: u16,
    is_whole: bool,
    fields_built: bool,
    indices_built: bool,
    remaining: usize,
    value: RawShape<'s>,
}

impl<'a> RawSlot<'a, '_> {
    fn root(reads: std::ops::Range<usize>) -> Self {
        Self::child(reads, 0, false)
    }

    fn child(reads: std::ops::Range<usize>, depth: u16, is_whole: bool) -> Self {
        Self {
            fields: Vec::new(),
            indices: Vec::new(),
            max_encoded_key: 0,
            reads_start: reads.start,
            reads_end: reads.end,
            depth,
            is_whole,
            fields_built: false,
            indices_built: false,
            remaining: 0,
            value: RawShape::Missing,
        }
    }

    #[inline]
    fn find_field_entry(&self, key: &str) -> Option<usize> {
        self.fields
            .binary_search_by(|entry| entry.key.cmp(key))
            .ok()
    }

    #[inline]
    fn find_index_entry(&self, index: usize) -> Option<usize> {
        self.indices
            .binary_search_by_key(&index, |entry| entry.index)
            .ok()
    }
}

/// Resolve (and lazily allocate on first visit) the child `RawSlot` for
/// `slots[parent].fields[entry_idx]`. Absent keys in JSON never allocate a
/// `RawSlot`.
fn get_or_alloc_field_child<'a, 's>(
    slots: &mut Vec<RawSlot<'a, 's>>,
    parent: usize,
    entry_idx: usize,
) -> usize {
    let existing = slots[parent].fields[entry_idx].child;
    if existing != 0 {
        return existing;
    }
    let next_depth = slots[parent].depth.saturating_add(1);
    let entry = &slots[parent].fields[entry_idx];
    let reads = entry.reads_start..entry.reads_end;
    let is_whole = entry.is_whole;
    let child_id = slots.len();
    slots.push(RawSlot::child(reads, next_depth, is_whole));
    slots[parent].fields[entry_idx].child = child_id;
    child_id
}

/// Resolve (and lazily allocate on first visit) the child `RawSlot` for
/// `slots[parent].indices[entry_idx]`. Absent array elements never allocate a
/// `RawSlot`.
fn get_or_alloc_index_child<'a, 's>(
    slots: &mut Vec<RawSlot<'a, 's>>,
    parent: usize,
    entry_idx: usize,
) -> usize {
    let existing = slots[parent].indices[entry_idx].child;
    if existing != 0 {
        return existing;
    }
    let next_depth = slots[parent].depth.saturating_add(1);
    let entry = &slots[parent].indices[entry_idx];
    let reads = entry.reads_start..entry.reads_end;
    let is_whole = entry.is_whole;
    let child_id = slots.len();
    slots.push(RawSlot::child(reads, next_depth, is_whole));
    slots[parent].indices[entry_idx].child = child_id;
    child_id
}

#[inline]
fn read_head_at<'a>(
    protocol: &'a CompactProtocol,
    read: Read<'a>,
    depth: usize,
) -> Option<&'a str> {
    read.path.get(depth).map(|field| protocol.str(field.key))
}

#[inline]
fn read_array_slot_at(read: Read<'_>, depth: usize) -> usize {
    read.path.get(depth).map_or(0, |field| {
        field
            .array_index_opt()
            .map_or(usize::MAX, |index| (index as usize).saturating_add(1))
    })
}

#[inline]
fn read_is_length_at(protocol: &CompactProtocol, read: Read<'_>, depth: usize) -> bool {
    read.path
        .get(depth..)
        .is_some_and(|rest| is_length_read(protocol, rest))
        && matches!(read.action, Action::Value | Action::Truthy)
}

#[derive(Default, Clone, Copy)]
enum RawShape<'s> {
    #[default]
    Missing,
    Leaf(&'s str),
    StringLength(usize),
    Object,
    Array(usize),
}

/// Return a range in `todo` safe to sort in-place for `slots[id]`.
///
/// The first container kind seen at `id` partitions `todo[reads_start..reads_end]`
/// strictly in-place with zero copies across all nesting depths. Only if a
/// duplicate JSON key switches `id` between `{` and `[` do we clone that
/// subslice once so unexpanded sibling slots from the other container kind keep
/// their original subranges intact.
fn prepare_slot_range<'a>(
    slot: &RawSlot<'a, '_>,
    other_built: bool,
    todo: &mut Vec<Read<'a>>,
) -> (usize, usize) {
    let start = slot.reads_start;
    let end = slot.reads_end;
    if !other_built || start == end {
        return (start, end);
    }
    let copy_start = todo.len();
    todo.extend_from_within(start..end);
    (copy_start, todo.len())
}

/// Lazily populate `slots[id].fields` when runtime JSON presents an `{...}`
/// object at `id`. Partitions `todo[start..end]` in-place by decoded key at
/// `depth` so child slots hold disjoint subranges with zero per-level `Read`
/// copies and zero `Vec::insert` shifts.
fn ensure_raw_object_fields<'a, 's>(
    protocol: &'a CompactProtocol,
    slots: &mut [RawSlot<'a, 's>],
    todo: &mut Vec<Read<'a>>,
    id: usize,
) {
    if slots[id].fields_built {
        return;
    }
    let other_built = slots[id].indices_built;
    let depth = usize::from(slots[id].depth);
    slots[id].fields_built = true;
    let (start, end) = prepare_slot_range(&slots[id], other_built, todo);
    if start == end {
        return;
    }
    crate::small_sort::sort_by_key(&mut todo[start..end], |read| {
        read_head_at(protocol, *read, depth)
    });
    let next_depth = depth + 1;
    let mut fields = Vec::new();
    let mut max_encoded_key = 0usize;
    let mut i = start;
    while i < end {
        let head = read_head_at(protocol, todo[i], depth);
        let run_len = todo[i..end].partition_point(|r| read_head_at(protocol, *r, depth) == head);
        if let Some(name) = head {
            max_encoded_key = max_encoded_key.max(name.len().saturating_mul(6).saturating_add(2));
            let is_whole = todo[i..i + run_len]
                .iter()
                .any(|r| r.path.len() <= next_depth);
            let (rs, re) = if is_whole { (0, 0) } else { (i, i + run_len) };
            fields.push(RawFieldEntry {
                key: name,
                reads_start: rs,
                reads_end: re,
                is_whole,
                child: 0,
            });
        }
        i += run_len;
    }
    slots[id].fields = fields;
    slots[id].max_encoded_key = max_encoded_key;
}

/// Lazily populate `slots[id].indices` when runtime JSON presents a `[...]`
/// array at `id`. Partitions `todo[start..end]` in-place by numeric array slot
/// at `depth`, keeping object-only reads (`array_index: None`) strictly separate
/// from array-index coverage with zero per-level `Read` copies.
fn ensure_raw_array_indices<'a, 's>(
    slots: &mut [RawSlot<'a, 's>],
    todo: &mut Vec<Read<'a>>,
    id: usize,
) {
    if slots[id].indices_built {
        return;
    }
    let other_built = slots[id].fields_built;
    let depth = usize::from(slots[id].depth);
    slots[id].indices_built = true;
    let (start, end) = prepare_slot_range(&slots[id], other_built, todo);
    if start == end {
        return;
    }
    crate::small_sort::sort_by_key(&mut todo[start..end], |read| {
        read_array_slot_at(*read, depth)
    });
    let next_depth = depth + 1;
    let mut indices = Vec::new();
    let mut i = start;
    while i < end {
        let slot_key = read_array_slot_at(todo[i], depth);
        if slot_key == usize::MAX {
            break;
        }
        let run_len = todo[i..end].partition_point(|r| read_array_slot_at(*r, depth) == slot_key);
        if let Some(idx) = todo[i].path.get(depth).and_then(|f| f.array_index_opt()) {
            let is_whole = todo[i..i + run_len]
                .iter()
                .any(|r| r.path.len() <= next_depth);
            let (rs, re) = if is_whole { (0, 0) } else { (i, i + run_len) };
            indices.push(RawIndexEntry {
                index: idx as usize,
                reads_start: rs,
                reads_end: re,
                is_whole,
                child: 0,
            });
        }
        i += run_len;
    }
    slots[id].indices = indices;
}

fn scan_raw_slots<'a, 's>(
    protocol: &'a CompactProtocol,
    mut input: &'s str,
    work: (&mut Vec<RawSlot<'a, 's>>, &mut Vec<Read<'a>>),
    compact: bool,
) -> Result<()> {
    use crate::route_handler::raw_json;

    let (slots, todo) = work;
    let mut stack: Vec<usize> = Vec::new();
    let mut key_scratch = String::new();
    let mut selected = Some(0usize);
    loop {
        input = raw_json::skip_ws_str(input);
        if let Some(id) = selected {
            slots[id].remaining = input.len();
            let byte = *input.as_bytes().first().ok_or_else(invalid_raw_end)?;
            if slots[id].is_whole {
                let value = raw_json::take_value(&mut input)
                    .map_err(|e| crate::route_handler::invalid_state_json(&e.to_string()))?;
                slots[id].value = RawShape::Leaf(value);
            } else {
                match byte {
                    b'{' => {
                        ensure_raw_object_fields(protocol, slots, todo, id);
                        slots[id].value = RawShape::Object;
                        input = &input[1..];
                        stack.push(id);
                    }
                    b'[' => {
                        ensure_raw_array_indices(slots, todo, id);
                        slots[id].value = RawShape::Array(0);
                        input = &input[1..];
                        stack.push(id);
                    }
                    _ => {
                        let value = raw_json::take_value(&mut input).map_err(|e| {
                            crate::route_handler::invalid_state_json(&e.to_string())
                        })?;
                        slots[id].value =
                            raw_scalar_shape(protocol, value, &slots[id], todo, compact)?;
                    }
                }
            }
        } else {
            raw_json::take_value(&mut input)
                .map_err(|e| crate::route_handler::invalid_state_json(&e.to_string()))?;
        }
        match advance_raw_container(&mut input, &mut stack, slots, &mut key_scratch)? {
            Some(next) => selected = next,
            None => {
                if !raw_json::skip_ws_str(input).is_empty() {
                    return Err(invalid_raw_end());
                }
                return Ok(());
            }
        }
    }
}

fn advance_raw_container<'a, 's>(
    input: &mut &str,
    stack: &mut Vec<usize>,
    slots: &mut Vec<RawSlot<'a, 's>>,
    key_scratch: &mut String,
) -> Result<Option<Option<usize>>> {
    use crate::route_handler::raw_json;

    loop {
        let Some(&parent) = stack.last() else {
            return Ok(None);
        };
        *input = raw_json::skip_ws_str(input);
        match input.as_bytes().first().copied() {
            Some(b'}') if matches!(slots[parent].value, RawShape::Object) => {
                *input = &input[1..];
                stack.pop();
                continue;
            }
            Some(b']') if matches!(slots[parent].value, RawShape::Array(_)) => {
                *input = &input[1..];
                stack.pop();
                continue;
            }
            Some(b',') => {
                *input = raw_json::skip_ws_str(&input[1..]);
            }
            _ => {}
        }
        let next = match &mut slots[parent].value {
            RawShape::Object => {
                let key_tok = raw_json::take_string(input)
                    .map_err(|e| crate::route_handler::invalid_state_json(&e.to_string()))?;
                *input = raw_json::skip_ws_str(input);
                if !input.starts_with(':') {
                    return Err(invalid_raw_end());
                }
                *input = &input[1..];
                if key_tok.len() > slots[parent].max_encoded_key {
                    None
                } else {
                    let key = webui_state::unescape_json_string_into(key_tok, key_scratch)
                        .map_err(|e| crate::route_handler::invalid_state_json(&e.to_string()))?;
                    slots[parent]
                        .find_field_entry(key)
                        .map(|entry_idx| get_or_alloc_field_child(slots, parent, entry_idx))
                }
            }
            RawShape::Array(len) => {
                let index = *len;
                *len += 1;
                slots[parent]
                    .find_index_entry(index)
                    .map(|entry_idx| get_or_alloc_index_child(slots, parent, entry_idx))
            }
            _ => return Err(invalid_raw_end()),
        };
        return Ok(Some(next));
    }
}

fn raw_scalar_shape<'a, 's>(
    protocol: &'a CompactProtocol,
    raw: &'s str,
    slot: &RawSlot<'a, 's>,
    todo: &[Read<'a>],
    compact: bool,
) -> Result<RawShape<'s>> {
    let depth = usize::from(slot.depth);
    let reads = &todo[slot.reads_start..slot.reads_end];
    if raw.starts_with('"') && reads.iter().any(|r| read_is_length_at(protocol, *r, depth)) {
        if compact
            && reads.iter().all(|r| read_is_length_at(protocol, *r, depth))
            && compact_string_length(raw.len().saturating_sub(2))
        {
            let len = webui_state::decoded_json_string_len(raw)
                .map_err(|e| crate::route_handler::invalid_state_json(&e.to_string()))?;
            if compact_string_length(len) {
                return Ok(RawShape::StringLength(len));
            }
        }
        return Ok(RawShape::Leaf(raw));
    }
    Ok(RawShape::Leaf("null"))
}

enum RawWrite<'a> {
    Node(usize),
    Field(&'a str),
    Close(u8),
    Nulls(usize),
}

fn emit_raw_slots(slots: &[RawSlot<'_, '_>], out: &mut Vec<u8>) -> Result<()> {
    let mut stack = vec![RawWrite::Node(0)];
    while let Some(write) = stack.pop() {
        match write {
            RawWrite::Close(byte) => {
                if out.last() == Some(&b',') {
                    out.pop();
                }
                out.extend_from_slice(&[byte, b',']);
            }
            RawWrite::Field(key) => {
                write_json_str(out, key);
                out.push(b':');
            }
            RawWrite::Nulls(count) => {
                for _ in 0..count {
                    out.extend_from_slice(b"null,");
                }
            }
            RawWrite::Node(id) => {
                let slot = &slots[id];
                let present = |child: usize| {
                    slots[child].remaining != 0 && slots[child].remaining < slot.remaining
                };
                match slot.value {
                    RawShape::Leaf(raw) => {
                        out.extend_from_slice(raw.as_bytes());
                        out.push(b',');
                    }
                    RawShape::StringLength(len) => {
                        write_string_length_json(out, len);
                        out.push(b',');
                    }
                    RawShape::Missing => return Err(invalid_raw_end()),
                    RawShape::Object => {
                        out.push(b'{');
                        stack.push(RawWrite::Close(b'}'));
                        for entry in slot
                            .fields
                            .iter()
                            .rev()
                            .filter(|entry| entry.child != 0 && present(entry.child))
                        {
                            stack.push(RawWrite::Node(entry.child));
                            stack.push(RawWrite::Field(entry.key));
                        }
                    }
                    RawShape::Array(len) => {
                        out.push(b'[');
                        stack.push(RawWrite::Close(b']'));
                        let mut end = len;
                        let bound = slot.indices.partition_point(|entry| entry.index < len);
                        for entry in slot.indices[..bound]
                            .iter()
                            .rev()
                            .filter(|entry| entry.child != 0 && present(entry.child))
                        {
                            stack.push(RawWrite::Nulls(end - entry.index - 1));
                            stack.push(RawWrite::Node(entry.child));
                            end = entry.index;
                        }
                        stack.push(RawWrite::Nulls(end));
                    }
                }
            }
        }
    }
    out.pop();
    Ok(())
}

#[cold]
#[inline(never)]
fn invalid_raw_end() -> HandlerError {
    crate::route_handler::invalid_state_json("unexpected token in JSON value")
}

struct Walk<'a, 's, 'o> {
    expander: ScopeExpander<'a, 'o>,
    output: &'o mut Vec<u8>,
    compact_lengths: bool,
    frames: Vec<Frame<'s>>,
}

impl<'a, 's> Walk<'a, 's, '_> {
    fn write_value(
        &mut self,
        source: StateRef<'s>,
        raw: Option<&'s str>,
        selectors: &[Selector<'a>],
    ) -> Result<()> {
        self.expander
            .todo
            .extend(selectors.iter().copied().map(Read::scope));
        self.descend(source, raw, 0)?;
        while let Some(frame) = self.frames.last_mut() {
            let start = self.expander.todo.len();
            if let Some((child, child_raw)) =
                frame.next(self.expander.protocol, &mut self.expander.todo, self.output)?
            {
                self.descend(child, child_raw, start)?;
            } else {
                frame.close(self.output);
                self.expander.todo.truncate(frame.start);
                self.frames.pop();
            }
        }
        Ok(())
    }

    fn descend(&mut self, value: StateRef<'s>, raw: Option<&'s str>, start: usize) -> Result<()> {
        let (full, truthy) = self.expander.expand(start)?;
        if full {
            self.expander.todo.truncate(start);
            if let Some(raw) = raw.or_else(|| value.compact_raw_json()) {
                self.output.extend_from_slice(raw.as_bytes());
                return Ok(());
            }
            write_state_ref_json(self.output, value);
            return Ok(());
        }
        let protocol = self.expander.protocol;
        let reads = &mut self.expander.todo[start..];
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
                    self.expander.todo.truncate(start);
                    write_flat_items_json(
                        self.output,
                        protocol,
                        items,
                        fields,
                        self.compact_lengths && fields.len() == 1,
                    );
                    return Ok(());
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
                self.expander.todo.truncate(start);
                if compact {
                    write_string_length_json(self.output, text.len());
                } else if let Some(raw) = raw {
                    self.output.extend_from_slice(raw.as_bytes());
                } else {
                    write_json_str(self.output, text);
                }
                return Ok(());
            }
            _ => {
                self.expander.todo.truncate(start);
                if truthy {
                    if let Some(raw) = raw {
                        self.output.extend_from_slice(raw.as_bytes());
                        return Ok(());
                    }
                    write_state_ref_json(self.output, value);
                    return Ok(());
                }
                self.output.extend_from_slice(b"null");
                return Ok(());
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

fn write_flat_items_json(
    out: &mut Vec<u8>,
    protocol: &CompactProtocol,
    items: StateArrayRef<'_>,
    fields: &[CompactReadPath],
    compact_lengths: bool,
) {
    let hr = &protocol.hydration_reads;
    let keep_strings = fields
        .iter()
        .any(|read| is_length_read(protocol, hr.path_fields(read)));
    out.push(b'[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(b',');
        }
        match item.kind() {
            StateKind::Object(obj) => {
                out.push(b'{');
                let mut first = true;
                for read in fields {
                    let field = protocol.str(hr.path_fields(read)[0].key);
                    if let Some((value, raw)) = obj.get_with_raw(field) {
                        if !std::mem::replace(&mut first, false) {
                            out.push(b',');
                        }
                        write_json_str(out, field);
                        out.push(b':');
                        if let Some(raw) = raw {
                            out.extend_from_slice(raw.as_bytes());
                        } else {
                            write_state_ref_json(out, value);
                        }
                    }
                }
                out.push(b'}');
            }
            StateKind::Str(text) if keep_strings => {
                if compact_lengths && compact_string_length(text.len()) {
                    write_string_length_json(out, text.len());
                } else {
                    write_json_str(out, text);
                }
            }
            _ => out.extend_from_slice(b"null"),
        }
    }
    out.push(b']');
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
            } => next_field(protocol, *obj, (cursor, first), (todo, out)),
            FrameKind::Array {
                items,
                each_end,
                cursor,
                index,
            } => next_item(*items, self.start..*each_end, (cursor, index), (todo, out)),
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
    work: (&mut Vec<Read<'_>>, &mut Vec<u8>),
) -> Result<Option<(StateRef<'s>, Option<&'s str>)>> {
    let (cursor, first) = state;
    let (todo, out) = work;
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
    state: (&mut usize, &mut usize),
    (todo, out): (&mut Vec<Read<'_>>, &mut Vec<u8>),
) -> Result<Option<(StateRef<'s>, Option<&'s str>)>> {
    let (cursor, index) = state;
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
    write_json_str(out, name);
    out.push(b':');
    Ok(())
}

#[cold]
#[inline(never)]
fn json_utf8_error(error: std::str::Utf8Error) -> HandlerError {
    HandlerError::Rendering(format!("invalid hydration state UTF-8: {error}"))
}

#[cfg(all(test, feature = "compiler-ir"))]
mod raw_slot_tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{
        HydrationReadField, HydrationReadNode, HydrationReadPath, HydrationReadPlan,
        HydrationReadRoot, InitialStateStrategy, StateProjectionMode, WebUIProtocol,
    };

    #[test]
    fn build_raw_slots_skips_covered_descendants_when_parent_follows() {
        let mut values = Vec::with_capacity(4_097);
        for i in 0..4_096 {
            values.push(HydrationReadPath {
                path: vec![
                    HydrationReadField {
                        key: "a".to_string(),
                        array_index: None,
                    },
                    HydrationReadField {
                        key: format!("f{i}"),
                        array_index: None,
                    },
                ],
                truthy: false,
            });
        }
        values.push(HydrationReadPath {
            path: vec![HydrationReadField {
                key: "a".to_string(),
                array_index: None,
            }],
            truthy: false,
        });
        let mut ir = WebUIProtocol::new(HashMap::new());
        ir.initial_state_strategy = InitialStateStrategy::Components as i32;
        ir.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        ir.hydration_reads.insert(
            "x-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes: vec![HydrationReadNode {
                    values,
                    reads_event: true,
                    ..Default::default()
                }],
                has_lazy_edges: false,
            },
        );
        let proto = CompactProtocol::from_ir(&ir).unwrap();
        let reads = crate::hydration_reads::select(
            &proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )
        .unwrap()
        .expect("selection");
        let selectors = reads.get_root("msg").expect("root");
        let mut expander = ScopeExpander {
            protocol: &proto,
            active_lazy: None,
            verbatim_events: true,
            todo: Vec::new(),
            seen: HashSet::new(),
        };
        expander
            .todo
            .extend(selectors.iter().copied().map(Read::scope));
        let (full, _) = expander.expand(0).unwrap();
        assert!(!full);
        let mut slots = vec![RawSlot::root(0..expander.todo.len())];
        ensure_raw_object_fields(&proto, &mut slots, &mut expander.todo, 0);
        assert_eq!(
            slots[0].fields.len(),
            1,
            "only whole parent `a` field entry should exist"
        );
        assert!(slots[0].fields[0].is_whole);
        assert_eq!(slots.len(), 1, "unvisited fields must not allocate slots");
    }

    #[test]
    fn build_raw_slots_handles_wide_mixed_depth_siblings_and_multi_digit_indices() {
        let mut values = Vec::with_capacity(4_098);
        for i in 0..2_048 {
            values.push(HydrationReadPath {
                path: vec![
                    HydrationReadField {
                        key: format!("a{i:04}"),
                        array_index: None,
                    },
                    HydrationReadField {
                        key: "id".to_string(),
                        array_index: None,
                    },
                ],
                truthy: false,
            });
            values.push(HydrationReadPath {
                path: vec![HydrationReadField {
                    key: format!("z{i:04}"),
                    array_index: None,
                }],
                truthy: false,
            });
        }
        for (k, idx) in [("10", 10), ("2", 2)] {
            values.push(HydrationReadPath {
                path: vec![
                    HydrationReadField {
                        key: "arr".to_string(),
                        array_index: None,
                    },
                    HydrationReadField {
                        key: k.to_string(),
                        array_index: Some(idx),
                    },
                ],
                truthy: false,
            });
        }
        let mut ir = WebUIProtocol::new(HashMap::new());
        ir.initial_state_strategy = InitialStateStrategy::Components as i32;
        ir.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        ir.hydration_reads.insert(
            "x-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes: vec![HydrationReadNode {
                    values,
                    reads_event: true,
                    ..Default::default()
                }],
                has_lazy_edges: false,
            },
        );
        let proto = CompactProtocol::from_ir(&ir).unwrap();
        let reads = crate::hydration_reads::select(
            &proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )
        .unwrap()
        .expect("selection");
        let selectors = reads.get_root("msg").expect("root");
        let mut expander = ScopeExpander {
            protocol: &proto,
            active_lazy: None,
            verbatim_events: true,
            todo: Vec::new(),
            seen: HashSet::new(),
        };
        expander
            .todo
            .extend(selectors.iter().copied().map(Read::scope));
        let (full, _) = expander.expand(0).unwrap();
        assert!(!full);
        let mut slots = vec![RawSlot::root(0..expander.todo.len())];
        ensure_raw_object_fields(&proto, &mut slots, &mut expander.todo, 0);
        assert_eq!(slots[0].fields.len(), 4_097);
        assert!(slots[0].fields.windows(2).all(|w| w[0].key < w[1].key));
        let arr_entry = slots[0].find_field_entry("arr").expect("arr entry");
        let arr_slot = get_or_alloc_field_child(&mut slots, 0, arr_entry);
        ensure_raw_array_indices(&mut slots, &mut expander.todo, arr_slot);
        assert_eq!(
            slots[arr_slot]
                .indices
                .iter()
                .map(|entry| entry.index)
                .collect::<Vec<_>>(),
            vec![2, 10]
        );
        assert_eq!(
            expander.todo.len(),
            4_098,
            "in-place partitioning must not copy reads into todo"
        );
    }

    #[test]
    fn projects_mixed_object_whole_and_indexed_descendant_separately() {
        let make_reads = |paths: Vec<HydrationReadPath>| {
            let mut ir = WebUIProtocol::new(HashMap::new());
            ir.initial_state_strategy = InitialStateStrategy::Components as i32;
            ir.components.insert(
                "x-card".to_string(),
                webui_protocol::ComponentData {
                    has_client_template: true,
                    hydration_mode: StateProjectionMode::None as i32,
                    ..Default::default()
                },
            );
            ir.hydration_reads.insert(
                "x-card".to_string(),
                HydrationReadPlan {
                    roots: vec![HydrationReadRoot {
                        key: "msg".to_string(),
                        node: 0,
                        reaches_event: true,
                    }],
                    nodes: vec![HydrationReadNode {
                        values: paths,
                        reads_event: true,
                        ..Default::default()
                    }],
                    has_lazy_edges: false,
                },
            );
            CompactProtocol::from_ir(&ir).unwrap()
        };

        // Depth-1: whole object field `msg.0` (`array_index: None`) combined with
        // indexed descendant `msg.0.id` (`array_index: Some(0)`).
        let proto1 = make_reads(vec![
            HydrationReadPath {
                path: vec![HydrationReadField {
                    key: "0".to_string(),
                    array_index: None,
                }],
                truthy: false,
            },
            HydrationReadPath {
                path: vec![
                    HydrationReadField {
                        key: "0".to_string(),
                        array_index: Some(0),
                    },
                    HydrationReadField {
                        key: "id".to_string(),
                        array_index: None,
                    },
                ],
                truthy: false,
            },
        ]);
        let reads1 = crate::hydration_reads::select(
            &proto1,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )
        .unwrap()
        .expect("selection");
        let mut out = Vec::new();
        reads1
            .write_single_event_root_raw("msg", r#"[{"id": 1e2, "extra": 9}, 2]"#, &mut out)
            .unwrap();
        assert_eq!(out, br#"[{"id":1e2},null]"#);
        out.clear();
        reads1
            .write_single_event_root_raw(
                "msg",
                r#"{"0": {"id": 1e2, "extra": 9}, "drop": 2}"#,
                &mut out,
            )
            .unwrap();
        assert_eq!(out, br#"{"0":{"id": 1e2, "extra": 9}}"#);

        // Depth-2: `msg.0.a` (`None`) combined with `msg[0].a.x` (`Some(0)`).
        let proto2 = make_reads(vec![
            HydrationReadPath {
                path: vec![
                    HydrationReadField {
                        key: "0".to_string(),
                        array_index: None,
                    },
                    HydrationReadField {
                        key: "a".to_string(),
                        array_index: None,
                    },
                ],
                truthy: false,
            },
            HydrationReadPath {
                path: vec![
                    HydrationReadField {
                        key: "0".to_string(),
                        array_index: Some(0),
                    },
                    HydrationReadField {
                        key: "a".to_string(),
                        array_index: None,
                    },
                    HydrationReadField {
                        key: "x".to_string(),
                        array_index: None,
                    },
                ],
                truthy: false,
            },
        ]);
        let reads2 = crate::hydration_reads::select(
            &proto2,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )
        .unwrap()
        .expect("selection");
        out.clear();
        reads2
            .write_single_event_root_raw("msg", r#"[{"a": {"x": 7, "y": 8}}]"#, &mut out)
            .unwrap();
        assert_eq!(out, br#"[{"a":{"x":7}}]"#);
        out.clear();
        reads2
            .write_single_event_root_raw("msg", r#"{"0": {"a": {"x": 7, "y": 8}}}"#, &mut out)
            .unwrap();
        assert_eq!(out, br#"{"0":{"a":{"x": 7, "y": 8}}}"#);

        // Duplicate JSON key switching container kind `{` -> `[` -> `{` must
        // keep earlier unexpanded `{` child subranges intact.
        out.clear();
        reads2
            .write_single_event_root_raw(
                "msg",
                r#"{"0": {}, "0": [{"x": 1}], "0": {"a": {"x": 9, "y": 10}}}"#,
                &mut out,
            )
            .unwrap();
        assert_eq!(out, br#"{"0":{"a":{"x": 9, "y": 10}}}"#);
    }

    #[test]
    fn build_raw_slots_registers_array_index_when_later_path_adds_index_to_existing_slot() {
        let mut ir = WebUIProtocol::new(HashMap::new());
        ir.initial_state_strategy = InitialStateStrategy::Components as i32;
        ir.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        ir.hydration_reads.insert(
            "x-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes: vec![HydrationReadNode {
                    values: vec![
                        HydrationReadPath {
                            path: vec![
                                HydrationReadField {
                                    key: "0".to_string(),
                                    array_index: None,
                                },
                                HydrationReadField {
                                    key: "id".to_string(),
                                    array_index: None,
                                },
                            ],
                            truthy: false,
                        },
                        HydrationReadPath {
                            path: vec![
                                HydrationReadField {
                                    key: "0".to_string(),
                                    array_index: Some(0),
                                },
                                HydrationReadField {
                                    key: "name".to_string(),
                                    array_index: None,
                                },
                            ],
                            truthy: false,
                        },
                    ],
                    reads_event: true,
                    ..Default::default()
                }],
                has_lazy_edges: false,
            },
        );
        let proto = CompactProtocol::from_ir(&ir).unwrap();
        let reads = crate::hydration_reads::select(
            &proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )
        .unwrap()
        .expect("selection");
        let mut out = Vec::new();
        let arr_json = r#"[{"id": 1e2, "name": "ok", "drop": 9}, {"unused": true}]"#;
        reads
            .write_single_event_root_raw("msg", arr_json, &mut out)
            .unwrap();
        assert_eq!(out, br#"[{"name":"ok"},null]"#);

        out.clear();
        let obj_json = r#"{"0": {"id": 1e2, "name": "ok", "drop": 9}, "unused": true}"#;
        reads
            .write_single_event_root_raw("msg", obj_json, &mut out)
            .unwrap();
        assert_eq!(out, br#"{"0":{"id":1e2,"name":"ok"}}"#);
    }
}
