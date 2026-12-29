// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative RFC 8259 JSON parser writing directly into a flat [`TapeArena`].

#[cfg(feature = "serde-json")]
use super::OBJ_BINARY_SEARCH_SLOTS;
use super::{
    hash_key_bytes, TapeArena, TapeError, TapeKind, TapeMember, TapeNode, TapeObjectHeader,
    EMPTY_INDEX_SLOT, KEY_ESCAPED_FLAG, LINEAR_OBJECT_MAX, MAX_HASH_PROBES, MAX_TAPE_INPUT_LEN,
    NODE_NON_COMPACT, OBJ_BINARY_SEARCH_MEMBERS, OBJ_HAS_RAW_DUPLICATES, OBJ_HAS_WEBUI_KEY,
};
use crate::serde_json_preserves_order;

/// Maximum JSON container nesting depth (matches `serde_json`'s default 127-container limit;
/// the 128th opening container is rejected).
const MAX_NESTING_DEPTH: usize = 127;

/// Lookup table flagging bytes that terminate the fast unescaped string loop:
/// ASCII control characters (`0x00..=0x1F`), `"` (`0x22`), and `\` (`0x5C`).
const STRING_STOP: [bool; 256] = {
    let mut table = [false; 256];
    let mut byte = 0usize;
    while byte < 0x20 {
        table[byte] = true;
        byte += 1;
    }
    table[b'"' as usize] = true;
    table[b'\\' as usize] = true;
    table
};

#[derive(Default)]
pub(crate) struct ParseScratch {
    frames: Vec<ParseFrame>,
    members: Vec<TapeMember>,
    children: Vec<u32>,
}

impl ParseScratch {
    pub(crate) const fn new() -> Self {
        Self {
            frames: Vec::new(),
            members: Vec::new(),
            children: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.frames.clear();
        self.members.clear();
        self.children.clear();
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.frames.capacity() * std::mem::size_of::<ParseFrame>()
            + self.members.capacity() * std::mem::size_of::<TapeMember>()
            + self.children.capacity() * std::mem::size_of::<u32>()
    }
}

enum AfterValue {
    ExpectValue,
    ClosedContainer(u32),
}

enum ParseFrame {
    Array {
        node_index: u32,
        children_mark: usize,
        non_compact: bool,
    },
    Object {
        node_index: u32,
        header_index: u32,
        members_mark: usize,
        pending_key: Option<(u32, u32)>,
        prev_key: Option<(u32, u32)>,
        seen_mask: u128,
        dup_mask: u128,
        keys_sorted: bool,
        has_webui_key: bool,
        non_compact: bool,
    },
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    preserve_order: bool,
    arena: &'a mut TapeArena,
    scratch: &'a mut ParseScratch,
}

/// Decode a quoted RFC 8259 JSON string literal (including leading and trailing `"`).
pub fn unescape_json_string(raw_with_quotes: &str) -> Result<String, TapeError> {
    let bytes = raw_with_quotes.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' {
        return Err(unexpected_token(0, "expected JSON string"));
    }
    let content_start = 1;
    let first_stop = scan_plain_string(bytes, content_start);
    match bytes.get(first_stop).copied() {
        Some(b'"') if first_stop + 1 == bytes.len() => {
            Ok(raw_with_quotes[content_start..first_stop].to_owned())
        }
        Some(b'"') => Err(trailing_characters(first_stop + 1)),
        Some(b'\\') => {
            let mut out = String::with_capacity(raw_with_quotes.len().saturating_sub(2));
            out.push_str(&raw_with_quotes[content_start..first_stop]);
            let mut cursor = first_stop;
            loop {
                cursor += 1;
                let Some(&esc) = bytes.get(cursor) else {
                    return Err(unexpected_eof(cursor));
                };
                match esc {
                    b'"' => {
                        out.push('"');
                        cursor += 1;
                    }
                    b'\\' => {
                        out.push('\\');
                        cursor += 1;
                    }
                    b'/' => {
                        out.push('/');
                        cursor += 1;
                    }
                    b'b' => {
                        out.push('\x08');
                        cursor += 1;
                    }
                    b'f' => {
                        out.push('\x0c');
                        cursor += 1;
                    }
                    b'n' => {
                        out.push('\n');
                        cursor += 1;
                    }
                    b'r' => {
                        out.push('\r');
                        cursor += 1;
                    }
                    b't' => {
                        out.push('\t');
                        cursor += 1;
                    }
                    b'u' => {
                        let (ch, next) = decode_unicode_escape(bytes, cursor)?;
                        out.push(ch);
                        cursor = next;
                    }
                    _ => return Err(invalid_escape(cursor)),
                }
                let next_stop = scan_plain_string(bytes, cursor);
                if next_stop > cursor {
                    out.push_str(&raw_with_quotes[cursor..next_stop]);
                }
                match bytes.get(next_stop).copied() {
                    Some(b'"') if next_stop + 1 == bytes.len() => return Ok(out),
                    Some(b'"') => return Err(trailing_characters(next_stop + 1)),
                    Some(b'\\') => cursor = next_stop,
                    Some(_) => return Err(control_char_error(next_stop)),
                    None => return Err(unexpected_eof(next_stop)),
                }
            }
        }
        Some(_) => Err(control_char_error(first_stop)),
        None => Err(unexpected_eof(first_stop)),
    }
}

pub(crate) fn parse_into(
    input: &str,
    arena: &mut TapeArena,
    scratch: &mut ParseScratch,
) -> Result<(), TapeError> {
    if input.len() > MAX_TAPE_INPUT_LEN {
        return Err(input_too_large(input.len()));
    }
    arena.clear();
    scratch.clear();
    arena.reserve_for_input(input.len());

    let mut parser = Parser {
        input,
        bytes: input.as_bytes(),
        pos: 0,
        preserve_order: serde_json_preserves_order(),
        arena,
        scratch,
    };
    parser.parse_root()
}

impl Parser<'_> {
    /// Strictly iterative RFC 8259 parser loop (O(1) Rust call stack depth).
    fn parse_root(&mut self) -> Result<(), TapeError> {
        let _ = self.skip_ws();
        loop {
            let Some(mut node) = self.parse_value_non_recursive()? else {
                // Non-empty container opened (with first object key already parsed if object).
                continue;
            };
            // Attach completed value and iteratively unwind any closing containers.
            loop {
                if self.scratch.frames.is_empty() {
                    let _ = self.skip_ws();
                    if self.pos != self.bytes.len() {
                        return Err(trailing_characters(self.pos));
                    }
                    return Ok(());
                }
                self.attach_value(node);
                match self.advance_after_value()? {
                    AfterValue::ExpectValue => break,
                    AfterValue::ClosedContainer(closed) => node = closed,
                }
            }
        }
    }

    #[inline]
    fn advance_after_value(&mut self) -> Result<AfterValue, TapeError> {
        let ws = self.skip_ws();
        let Some(byte) = self.bytes.get(self.pos).copied() else {
            return Err(unexpected_eof(self.pos));
        };
        let Some(frame) = self.scratch.frames.last_mut() else {
            return Err(unexpected_eof(self.pos));
        };
        if ws {
            mark_frame_non_compact(frame);
        }
        match frame {
            ParseFrame::Array { .. } => {
                if byte == b']' {
                    self.pos += 1;
                    return Ok(AfterValue::ClosedContainer(self.close_array()));
                }
                if byte != b',' {
                    return Err(unexpected_token(self.pos, "expected ',' or ']' in array"));
                }
                self.pos += 1;
                if self.skip_ws() {
                    if let Some(top) = self.scratch.frames.last_mut() {
                        mark_frame_non_compact(top);
                    }
                }
                Ok(AfterValue::ExpectValue)
            }
            ParseFrame::Object { .. } => {
                if byte == b'}' {
                    self.pos += 1;
                    return Ok(AfterValue::ClosedContainer(self.close_object()));
                }
                if byte != b',' {
                    return Err(unexpected_token(self.pos, "expected ',' or '}' in object"));
                }
                self.pos += 1;
                self.parse_object_key_and_colon()?;
                Ok(AfterValue::ExpectValue)
            }
        }
    }

    #[inline]
    fn attach_value(&mut self, node_index: u32) {
        let child_non_compact = self
            .arena
            .nodes
            .get(node_index as usize)
            .is_some_and(|n| (n.raw_end_and_flags & NODE_NON_COMPACT) != 0);
        let Some(frame) = self.scratch.frames.last_mut() else {
            return;
        };
        if child_non_compact {
            mark_frame_non_compact(frame);
        }
        match frame {
            ParseFrame::Array { .. } => {
                self.scratch.children.push(node_index);
            }
            ParseFrame::Object { pending_key, .. } => {
                if let Some((key_start, key_len_and_flag)) = pending_key.take() {
                    self.scratch.members.push(TapeMember {
                        key_start,
                        key_len_and_flag,
                        value_node: node_index,
                    });
                }
            }
        }
    }

    /// Parse a single JSON value without recursing into nested containers.
    ///
    /// Returns `Ok(Some(node_idx))` for scalars and empty containers (`[]`, `{}`),
    /// or `Ok(None)` when a non-empty container was opened and pushed onto `frames`.
    #[inline]
    fn parse_value_non_recursive(&mut self) -> Result<Option<u32>, TapeError> {
        let start = self.pos;
        let Some(&byte) = self.bytes.get(start) else {
            return Err(unexpected_eof(start));
        };
        match byte {
            b'"' => self.parse_string_node().map(Some),
            b'{' => self.open_object(start),
            b'[' => self.open_array(start),
            b't' => self.parse_true(start).map(Some),
            b'f' => self.parse_false(start).map(Some),
            b'n' => self.parse_null(start).map(Some),
            b'-' | b'0'..=b'9' => self.parse_number(start).map(Some),
            _ => Err(unexpected_token(start, "expected JSON value")),
        }
    }

    fn open_array(&mut self, start: usize) -> Result<Option<u32>, TapeError> {
        if self.scratch.frames.len() >= MAX_NESTING_DEPTH {
            return Err(nesting_limit_exceeded());
        }
        self.pos += 1;
        let ws = self.skip_ws();
        let node_index = self.push_node(TapeNode {
            raw_start: to_u32(start),
            raw_end_and_flags: 0,
            kind: TapeKind::Array { start: 0, len: 0 },
        });
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            let flags = if ws { NODE_NON_COMPACT } else { 0 };
            self.arena.nodes[node_index as usize].raw_end_and_flags = to_u32(self.pos) | flags;
            return Ok(Some(node_index));
        }
        let children_mark = self.scratch.children.len();
        self.scratch.frames.push(ParseFrame::Array {
            node_index,
            children_mark,
            non_compact: ws,
        });
        Ok(None)
    }

    fn open_object(&mut self, start: usize) -> Result<Option<u32>, TapeError> {
        if self.scratch.frames.len() >= MAX_NESTING_DEPTH {
            return Err(nesting_limit_exceeded());
        }
        self.pos += 1;
        let ws = self.skip_ws();
        let header_index = to_u32(self.arena.objects.len());
        let node_index = self.push_node(TapeNode {
            raw_start: to_u32(start),
            raw_end_and_flags: 0,
            kind: TapeKind::Object(header_index),
        });
        self.arena.objects.push(TapeObjectHeader {
            node_index,
            members_start: 0,
            len: 0,
            index_start: 0,
            index_mask_and_flags: 0,
        });
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            let flags = if ws { NODE_NON_COMPACT } else { 0 };
            self.arena.nodes[node_index as usize].raw_end_and_flags = to_u32(self.pos) | flags;
            return Ok(Some(node_index));
        }
        let members_mark = self.scratch.members.len();
        self.scratch.frames.push(ParseFrame::Object {
            node_index,
            header_index,
            members_mark,
            pending_key: None,
            prev_key: None,
            seen_mask: 0,
            dup_mask: 0,
            keys_sorted: true,
            has_webui_key: false,
            non_compact: ws,
        });
        self.parse_object_key_and_colon()?;
        Ok(None)
    }

    /// Parse `"key" :` for the top `ParseFrame::Object` without descending into its value.
    #[inline]
    fn parse_object_key_and_colon(&mut self) -> Result<(), TapeError> {
        let ws_key = self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(unexpected_token(self.pos, "expected string key in object"));
        }
        let (key_start, key_len_and_flag, key_canonical) = self.parse_string_raw()?;
        let ws_colon = self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b':') {
            return Err(unexpected_token(self.pos, "expected ':' after object key"));
        }
        self.pos += 1;
        let ws_val = self.skip_ws();

        let key_slice = key_slice_from_raw(
            self.input,
            &self.arena.unescaped,
            key_start,
            key_len_and_flag,
        );
        let key_bit = 1u128 << (quick_key_signature(key_slice.as_bytes()) & 127);
        let is_webui = key_slice.len() == 6 && key_slice == "$webui";

        if let Some(ParseFrame::Object {
            pending_key,
            prev_key,
            seen_mask,
            dup_mask,
            keys_sorted,
            has_webui_key,
            non_compact,
            ..
        }) = self.scratch.frames.last_mut()
        {
            if !self.preserve_order && *keys_sorted {
                if let Some((prev_start, prev_len_flag)) = *prev_key {
                    let prev_slice = key_slice_from_raw(
                        self.input,
                        &self.arena.unescaped,
                        prev_start,
                        prev_len_flag,
                    );
                    if prev_slice > key_slice {
                        *keys_sorted = false;
                        *non_compact = true;
                    }
                }
            }
            *prev_key = Some((key_start, key_len_and_flag));
            *dup_mask |= *seen_mask & key_bit;
            *seen_mask |= key_bit;
            *has_webui_key |= is_webui;
            if ws_key || ws_colon || ws_val || !key_canonical {
                *non_compact = true;
            }
            *pending_key = Some((key_start, key_len_and_flag));
        }
        Ok(())
    }

    fn close_array(&mut self) -> u32 {
        let Some(ParseFrame::Array {
            node_index,
            children_mark,
            non_compact,
        }) = self.scratch.frames.pop()
        else {
            return 0;
        };
        let slice = &self.scratch.children[children_mark..];
        let start = to_u32(self.arena.children.len());
        let len = to_u32(slice.len());
        self.arena.children.extend_from_slice(slice);
        self.scratch.children.truncate(children_mark);

        let flags = if non_compact { NODE_NON_COMPACT } else { 0 };
        let node = &mut self.arena.nodes[node_index as usize];
        node.raw_end_and_flags = to_u32(self.pos) | flags;
        node.kind = TapeKind::Array { start, len };
        node_index
    }

    fn close_object(&mut self) -> u32 {
        let Some(ParseFrame::Object {
            node_index,
            header_index,
            members_mark,
            dup_mask,
            keys_sorted,
            has_webui_key,
            mut non_compact,
            ..
        }) = self.scratch.frames.pop()
        else {
            return 0;
        };
        let raw_count = self.scratch.members.len() - members_mark;
        let members_start = to_u32(self.arena.members.len());
        let (final_len, index_start, index_flags, had_duplicates) =
            if raw_count <= LINEAR_OBJECT_MAX {
                self.finalize_small_object(members_mark, dup_mask, keys_sorted)
            } else {
                self.finalize_large_object(members_mark, dup_mask, keys_sorted)
            };
        self.scratch.members.truncate(members_mark);

        if had_duplicates || (!self.preserve_order && !keys_sorted) {
            non_compact = true;
        }
        let mut header_flags = index_flags;
        if has_webui_key {
            header_flags |= OBJ_HAS_WEBUI_KEY;
        }
        if had_duplicates {
            header_flags |= OBJ_HAS_RAW_DUPLICATES;
        }
        let header = &mut self.arena.objects[header_index as usize];
        header.members_start = members_start;
        header.len = final_len;
        header.index_start = index_start;
        header.index_mask_and_flags = header_flags;

        let node_flags = if non_compact { NODE_NON_COMPACT } else { 0 };
        self.arena.nodes[node_index as usize].raw_end_and_flags = to_u32(self.pos) | node_flags;
        node_index
    }

    fn finalize_small_object(
        &mut self,
        members_mark: usize,
        dup_mask: u128,
        keys_sorted: bool,
    ) -> (u32, u32, u32, bool) {
        let start = self.arena.members.len();
        let mut had_duplicates = false;
        let input = self.input;
        let unescaped = self.arena.unescaped.as_str();
        let slice = &self.scratch.members[members_mark..];

        if dup_mask == 0 {
            self.arena.members.extend_from_slice(slice);
        } else {
            for &candidate in slice {
                let cand_key = candidate.key_str(input, unescaped);
                let bit = 1u128 << (quick_key_signature(cand_key.as_bytes()) & 127);
                if (dup_mask & bit) != 0 {
                    let cand_len = candidate.key_len();
                    if let Some(existing) = self.arena.members[start..].iter_mut().find(|m| {
                        m.key_len() == cand_len && m.key_str(input, unescaped) == cand_key
                    }) {
                        existing.value_node = candidate.value_node;
                        had_duplicates = true;
                        continue;
                    }
                }
                self.arena.members.push(candidate);
            }
        }

        if !self.preserve_order && !keys_sorted {
            sort_small_members(&mut self.arena.members[start..], input, unescaped);
        }

        let final_len = to_u32(self.arena.members.len() - start);
        (final_len, 0, 0, had_duplicates)
    }

    fn finalize_large_object(
        &mut self,
        members_mark: usize,
        dup_mask: u128,
        keys_sorted: bool,
    ) -> (u32, u32, u32, bool) {
        if !serde_json_preserves_order() {
            return self.finalize_large_object_sorted(members_mark, dup_mask, keys_sorted);
        }
        #[cfg(feature = "serde-json")]
        {
            self.finalize_large_object_preserve_order(members_mark)
        }
        #[cfg(not(feature = "serde-json"))]
        {
            self.finalize_large_object_sorted(members_mark, dup_mask, keys_sorted)
        }
    }

    fn finalize_large_object_sorted(
        &mut self,
        members_mark: usize,
        dup_mask: u128,
        keys_sorted: bool,
    ) -> (u32, u32, u32, bool) {
        let members_start = self.arena.members.len();
        let input = self.input;
        let unescaped = self.arena.unescaped.as_str();
        let mut had_duplicates = false;

        if keys_sorted && dup_mask == 0 {
            self.arena
                .members
                .extend_from_slice(&self.scratch.members[members_mark..]);
        } else {
            let slice = &mut self.scratch.members[members_mark..];
            // Stable sort preserves input order for duplicate keys so the last occurrence wins.
            crate::small_sort::sort_by(slice, |a, b| {
                a.key_str(input, unescaped).cmp(b.key_str(input, unescaped))
            });
            for &candidate in slice.iter() {
                if let Some(last) = self.arena.members[members_start..].last_mut() {
                    if last.key_len() == candidate.key_len()
                        && last.key_str(input, unescaped) == candidate.key_str(input, unescaped)
                    {
                        last.value_node = candidate.value_node;
                        had_duplicates = true;
                        continue;
                    }
                }
                self.arena.members.push(candidate);
            }
        }

        let final_len = self.arena.members.len() - members_start;
        if let Some((index_start, mask)) = self.try_build_hash_index(members_start, final_len) {
            (to_u32(final_len), index_start, mask, had_duplicates)
        } else {
            (
                to_u32(final_len),
                0,
                OBJ_BINARY_SEARCH_MEMBERS,
                had_duplicates,
            )
        }
    }

    #[cfg(feature = "serde-json")]
    fn finalize_large_object_preserve_order(
        &mut self,
        members_mark: usize,
    ) -> (u32, u32, u32, bool) {
        let members_start = self.arena.members.len();
        let raw_len = self.scratch.members.len() - members_mark;
        let table_len = (raw_len.saturating_mul(2)).next_power_of_two();
        let mask = table_len - 1;
        let index_start = self.arena.index_slots.len();
        self.arena
            .index_slots
            .resize(index_start + table_len, EMPTY_INDEX_SLOT);

        let mut had_duplicates = false;
        let mut probe_overflow = false;
        let input = self.input;
        let unescaped = self.arena.unescaped.as_str();

        for idx in members_mark..self.scratch.members.len() {
            let candidate = self.scratch.members[idx];
            let cand_key = candidate.key_str(input, unescaped);
            let mut slot = (hash_key_bytes(cand_key.as_bytes()) as usize) & mask;
            let mut inserted = false;
            for _ in 0..=MAX_HASH_PROBES {
                let entry = self.arena.index_slots[index_start + slot];
                if entry == EMPTY_INDEX_SLOT {
                    let local_idx = to_u32(self.arena.members.len() - members_start);
                    self.arena.index_slots[index_start + slot] = local_idx;
                    self.arena.members.push(candidate);
                    inserted = true;
                    break;
                }
                let existing = &mut self.arena.members[members_start + entry as usize];
                if existing.key_len() == cand_key.len()
                    && existing.key_str(input, unescaped) == cand_key
                {
                    existing.value_node = candidate.value_node;
                    had_duplicates = true;
                    inserted = true;
                    break;
                }
                slot = (slot + 1) & mask;
            }
            if !inserted {
                probe_overflow = true;
                break;
            }
        }

        if !probe_overflow {
            let final_len = to_u32(self.arena.members.len() - members_start);
            return (final_len, to_u32(index_start), to_u32(mask), had_duplicates);
        }

        // Roll back partial hash table and deduplicate in O(N log N) while preserving order.
        self.arena.members.truncate(members_start);
        self.arena.index_slots.truncate(index_start);
        self.finalize_large_object_preserve_order_sorted_slots(members_mark)
    }

    #[cold]
    #[inline(never)]
    #[cfg(feature = "serde-json")]
    fn finalize_large_object_preserve_order_sorted_slots(
        &mut self,
        members_mark: usize,
    ) -> (u32, u32, u32, bool) {
        let members_start = self.arena.members.len();
        let input = self.input;
        let unescaped = self.arena.unescaped.as_str();
        let raw = &self.scratch.members[members_mark..];
        let mut order: Vec<usize> = (0..raw.len()).collect();
        crate::small_sort::sort_by(&mut order, |&a, &b| {
            raw[a]
                .key_str(input, unescaped)
                .cmp(raw[b].key_str(input, unescaped))
                .then_with(|| a.cmp(&b))
        });

        let mut deduped: Vec<(usize, TapeMember)> = Vec::with_capacity(raw.len());
        let mut had_duplicates = false;
        for pos in order {
            let candidate = raw[pos];
            if let Some((_, last_member)) = deduped.last_mut() {
                if last_member.key_len() == candidate.key_len()
                    && last_member.key_str(input, unescaped) == candidate.key_str(input, unescaped)
                {
                    last_member.value_node = candidate.value_node;
                    had_duplicates = true;
                    continue;
                }
            }
            deduped.push((pos, candidate));
        }

        // Restore original first-occurrence insertion order in `arena.members`.
        crate::small_sort::sort_unstable_by_key(&mut deduped, |&(first_pos, _)| first_pos);
        for (_, member) in &deduped {
            self.arena.members.push(*member);
        }

        // Build sorted index slots for O(log N) lookup.
        let final_len = deduped.len();
        let index_start = self.arena.index_slots.len();
        for i in 0..final_len {
            self.arena.index_slots.push(to_u32(i));
        }
        let members = &self.arena.members[members_start..members_start + final_len];
        crate::small_sort::sort_unstable_by(
            &mut self.arena.index_slots[index_start..index_start + final_len],
            |&a, &b| {
                members[a as usize]
                    .key_str(input, unescaped)
                    .cmp(members[b as usize].key_str(input, unescaped))
            },
        );

        (
            to_u32(final_len),
            to_u32(index_start),
            OBJ_BINARY_SEARCH_SLOTS,
            had_duplicates,
        )
    }

    fn try_build_hash_index(
        &mut self,
        members_start: usize,
        final_len: usize,
    ) -> Option<(u32, u32)> {
        let table_len = (final_len.saturating_mul(2)).next_power_of_two();
        let mask = table_len - 1;
        let index_start = self.arena.index_slots.len();
        self.arena
            .index_slots
            .resize(index_start + table_len, EMPTY_INDEX_SLOT);

        let input = self.input;
        let unescaped = self.arena.unescaped.as_str();
        for local_idx in 0..final_len {
            let key = self.arena.members[members_start + local_idx].key_str(input, unescaped);
            let mut slot = (hash_key_bytes(key.as_bytes()) as usize) & mask;
            let mut placed = false;
            for _ in 0..=MAX_HASH_PROBES {
                if self.arena.index_slots[index_start + slot] == EMPTY_INDEX_SLOT {
                    self.arena.index_slots[index_start + slot] = to_u32(local_idx);
                    placed = true;
                    break;
                }
                slot = (slot + 1) & mask;
            }
            if !placed {
                self.arena.index_slots.truncate(index_start);
                return None;
            }
        }
        Some((to_u32(index_start), to_u32(mask)))
    }

    #[inline]
    fn push_node(&mut self, node: TapeNode) -> u32 {
        let index = to_u32(self.arena.nodes.len());
        self.arena.nodes.push(node);
        index
    }

    /// Skip RFC 8259 JSON whitespace (`' '`, `'\t'`, `'\n'`, `'\r'`).
    /// Returns `true` if at least one whitespace byte was skipped.
    #[inline]
    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while let Some(&byte) = self.bytes.get(self.pos) {
            if matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.pos != start
    }

    #[inline]
    fn parse_true(&mut self, start: usize) -> Result<u32, TapeError> {
        if self.bytes.get(start..start + 4) == Some(b"true") {
            self.pos = start + 4;
            Ok(self.push_node(TapeNode {
                raw_start: to_u32(start),
                raw_end_and_flags: to_u32(self.pos),
                kind: TapeKind::Bool(true),
            }))
        } else {
            Err(unexpected_token(start, "invalid literal"))
        }
    }

    #[inline]
    fn parse_false(&mut self, start: usize) -> Result<u32, TapeError> {
        if self.bytes.get(start..start + 5) == Some(b"false") {
            self.pos = start + 5;
            Ok(self.push_node(TapeNode {
                raw_start: to_u32(start),
                raw_end_and_flags: to_u32(self.pos),
                kind: TapeKind::Bool(false),
            }))
        } else {
            Err(unexpected_token(start, "invalid literal"))
        }
    }

    #[inline]
    fn parse_null(&mut self, start: usize) -> Result<u32, TapeError> {
        if self.bytes.get(start..start + 4) == Some(b"null") {
            self.pos = start + 4;
            Ok(self.push_node(TapeNode {
                raw_start: to_u32(start),
                raw_end_and_flags: to_u32(self.pos),
                kind: TapeKind::Null,
            }))
        } else {
            Err(unexpected_token(start, "invalid literal"))
        }
    }

    #[inline]
    fn parse_string_node(&mut self) -> Result<u32, TapeError> {
        let raw_start = self.pos;
        let (start, len_and_flag, canonical) = self.parse_string_raw()?;
        let raw_end = self.pos;
        let kind = if (len_and_flag & KEY_ESCAPED_FLAG) != 0 {
            TapeKind::EscapedStr {
                start,
                len: len_and_flag & !KEY_ESCAPED_FLAG,
            }
        } else {
            TapeKind::BorrowedStr
        };
        let flags = if canonical { 0 } else { NODE_NON_COMPACT };
        Ok(self.push_node(TapeNode {
            raw_start: to_u32(raw_start),
            raw_end_and_flags: to_u32(raw_end) | flags,
            kind,
        }))
    }

    /// Parse a JSON string starting at `self.bytes[self.pos] == b'"'`.
    ///
    /// Returns `(offset, len_and_flag, is_canonical)` pointing into `self.input` (zero-copy)
    /// or into `self.arena.unescaped` (with [`KEY_ESCAPED_FLAG`] set).
    #[inline]
    fn parse_string_raw(&mut self) -> Result<(u32, u32, bool), TapeError> {
        self.pos += 1;
        let content_start = self.pos;
        let stop = scan_plain_string(self.bytes, content_start);
        match self.bytes.get(stop).copied() {
            Some(b'"') => {
                self.pos = stop + 1;
                Ok((to_u32(content_start), to_u32(stop - content_start), true))
            }
            Some(b'\\') => self.parse_escaped_string(content_start, stop),
            Some(_) => Err(control_char_error(stop)),
            None => Err(unexpected_eof(stop)),
        }
    }

    #[cold]
    fn parse_escaped_string(
        &mut self,
        content_start: usize,
        first_backslash: usize,
    ) -> Result<(u32, u32, bool), TapeError> {
        let out_start = self.arena.unescaped.len();
        self.arena
            .unescaped
            .push_str(&self.input[content_start..first_backslash]);
        let mut cursor = first_backslash;
        let mut canonical = true;
        loop {
            cursor += 1; // skip '\\'
            let Some(&esc) = self.bytes.get(cursor) else {
                return Err(unexpected_eof(cursor));
            };
            match esc {
                b'"' => {
                    self.arena.unescaped.push('"');
                    cursor += 1;
                }
                b'\\' => {
                    self.arena.unescaped.push('\\');
                    cursor += 1;
                }
                b'/' => {
                    // `serde_json` serializes `/` without escaping, so `\/` is non-canonical.
                    canonical = false;
                    self.arena.unescaped.push('/');
                    cursor += 1;
                }
                b'b' => {
                    self.arena.unescaped.push('\x08');
                    cursor += 1;
                }
                b'f' => {
                    self.arena.unescaped.push('\x0c');
                    cursor += 1;
                }
                b'n' => {
                    self.arena.unescaped.push('\n');
                    cursor += 1;
                }
                b'r' => {
                    self.arena.unescaped.push('\r');
                    cursor += 1;
                }
                b't' => {
                    self.arena.unescaped.push('\t');
                    cursor += 1;
                }
                b'u' => {
                    // `\uXXXX` escapes (e.g. `\u0041`) are generally normalized by `serde_json`.
                    canonical = false;
                    let (ch, next) = decode_unicode_escape(self.bytes, cursor)?;
                    self.arena.unescaped.push(ch);
                    cursor = next;
                }
                _ => return Err(invalid_escape(cursor)),
            }

            let next_stop = scan_plain_string(self.bytes, cursor);
            if next_stop > cursor {
                self.arena
                    .unescaped
                    .push_str(&self.input[cursor..next_stop]);
            }
            match self.bytes.get(next_stop).copied() {
                Some(b'"') => {
                    self.pos = next_stop + 1;
                    let len = self.arena.unescaped.len() - out_start;
                    return Ok((to_u32(out_start), to_u32(len) | KEY_ESCAPED_FLAG, canonical));
                }
                Some(b'\\') => {
                    cursor = next_stop;
                }
                Some(_) => return Err(control_char_error(next_stop)),
                None => return Err(unexpected_eof(next_stop)),
            }
        }
    }

    fn parse_number(&mut self, start: usize) -> Result<u32, TapeError> {
        let mut cursor = start;
        let negative = if self.bytes.get(cursor) == Some(&b'-') {
            cursor += 1;
            true
        } else {
            false
        };

        let int_start = cursor;
        let Some(&first_digit) = self.bytes.get(cursor) else {
            return Err(invalid_number(start));
        };
        let mut acc: u64 = 0;
        let mut overflow = false;
        if first_digit == b'0' {
            cursor += 1;
            if self.bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                return Err(invalid_number(cursor));
            }
        } else if first_digit.is_ascii_digit() {
            while let Some(&digit) = self.bytes.get(cursor) {
                if !digit.is_ascii_digit() {
                    break;
                }
                let d = u64::from(digit - b'0');
                match acc.checked_mul(10).and_then(|v| v.checked_add(d)) {
                    Some(next) => acc = next,
                    None => overflow = true,
                }
                cursor += 1;
            }
        } else {
            return Err(invalid_number(cursor));
        }

        let mut is_float = false;
        if self.bytes.get(cursor) == Some(&b'.') {
            is_float = true;
            cursor += 1;
            let frac_start = cursor;
            while self.bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                cursor += 1;
            }
            if cursor == frac_start {
                return Err(invalid_number(cursor));
            }
        }

        if self
            .bytes
            .get(cursor)
            .is_some_and(|b| matches!(b, b'e' | b'E'))
        {
            is_float = true;
            cursor += 1;
            if self
                .bytes
                .get(cursor)
                .is_some_and(|b| matches!(b, b'+' | b'-'))
            {
                cursor += 1;
            }
            let exp_start = cursor;
            while self.bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                cursor += 1;
            }
            if cursor == exp_start {
                return Err(invalid_number(cursor));
            }
        }

        let _ = int_start;
        self.pos = cursor;
        let kind = classify_number(
            self.input,
            start..cursor,
            NumberFlags {
                negative,
                is_float,
                overflow,
                acc,
            },
        )?;
        let flags = match kind {
            TapeKind::Float(f) => {
                let mut buf = [0u8; 48];
                if crate::source::format_f64_stack(f, &mut buf) == Some(&self.input[start..cursor])
                {
                    0
                } else {
                    NODE_NON_COMPACT
                }
            }
            _ => 0,
        };
        Ok(self.push_node(TapeNode {
            raw_start: to_u32(start),
            raw_end_and_flags: to_u32(cursor) | flags,
            kind,
        }))
    }
}

struct NumberFlags {
    negative: bool,
    is_float: bool,
    overflow: bool,
    acc: u64,
}

fn classify_number(
    input: &str,
    range: std::ops::Range<usize>,
    flags: NumberFlags,
) -> Result<TapeKind, TapeError> {
    if !flags.is_float && !flags.overflow {
        if flags.negative {
            if flags.acc == 0 {
                // Match serde_json: `-0` parses as `Float(-0.0)`.
                return Ok(TapeKind::Float(-0.0));
            }
            if flags.acc <= i64::MIN.unsigned_abs() {
                // Exact two's-complement conversion covering `i64::MIN`.
                #[expect(
                    clippy::cast_possible_wrap,
                    reason = "acc is bounded by 1..=i64::MIN.unsigned_abs()"
                )]
                let signed = (0u64.wrapping_sub(flags.acc)) as i64;
                return Ok(TapeKind::Int(signed));
            }
        } else {
            return Ok(TapeKind::Uint(flags.acc));
        }
    }
    let slice = &input[range.clone()];
    let value: f64 = slice.parse().map_err(|_| invalid_number(range.start))?;
    if !value.is_finite() {
        return Err(number_out_of_range(range.start));
    }
    Ok(TapeKind::Float(value))
}

fn sort_small_members(members: &mut [TapeMember], input: &str, unescaped: &str) {
    for i in 1..members.len() {
        let current = members[i];
        let current_key = current.key_str(input, unescaped);
        let mut j = i;
        while j > 0 && members[j - 1].key_str(input, unescaped) > current_key {
            members[j] = members[j - 1];
            j -= 1;
        }
        members[j] = current;
    }
}

#[inline]
fn mark_frame_non_compact(frame: &mut ParseFrame) {
    match frame {
        ParseFrame::Array { non_compact, .. } | ParseFrame::Object { non_compact, .. } => {
            *non_compact = true;
        }
    }
}

#[inline]
fn to_u32(value: usize) -> u32 {
    // Callers validate input length <= MAX_TAPE_INPUT_LEN (<= i32::MAX), so all
    // offsets, node counts, and lengths fit cleanly inside u32.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "tape inputs and capacities are bounded by MAX_TAPE_INPUT_LEN"
    )]
    {
        value as u32
    }
}

#[inline]
fn key_slice_from_raw<'a>(
    input: &'a str,
    unescaped: &'a str,
    key_start: u32,
    key_len_and_flag: u32,
) -> &'a str {
    let start = key_start as usize;
    let len = (key_len_and_flag & !KEY_ESCAPED_FLAG) as usize;
    let src = if (key_len_and_flag & KEY_ESCAPED_FLAG) != 0 {
        unescaped
    } else {
        input
    };
    src.get(start..start + len).unwrap_or("")
}

#[inline]
fn quick_key_signature(bytes: &[u8]) -> u32 {
    let len = to_u32(bytes.len());
    let first = u32::from(bytes.first().copied().unwrap_or(0));
    let last = u32::from(bytes.last().copied().unwrap_or(0));
    let mid = u32::from(bytes.get(bytes.len() / 2).copied().unwrap_or(0));
    (len.wrapping_mul(31)) ^ first ^ (last.wrapping_shl(8)) ^ (mid.wrapping_shl(16))
}

#[inline]
fn has_zero_byte(x: u64) -> bool {
    (x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080) != 0
}

#[inline]
fn has_string_special(word: u64) -> bool {
    let has_ctrl = (word.wrapping_sub(0x2020_2020_2020_2020) & !word & 0x8080_8080_8080_8080) != 0;
    let has_quote = has_zero_byte(word ^ 0x2222_2222_2222_2222);
    let has_backslash = has_zero_byte(word ^ 0x5C5C_5C5C_5C5C_5C5C);
    has_ctrl | has_quote | has_backslash
}

/// Scan forward from `start` until `"`, `\`, an ASCII control char (`< 0x20`), or EOF.
#[inline]
fn scan_plain_string(bytes: &[u8], start: usize) -> usize {
    let mut cursor = start;
    if let Some(rest) = bytes.get(start..) {
        let (chunks, _) = rest.as_chunks::<8>();
        for chunk in chunks {
            if has_string_special(u64::from_ne_bytes(*chunk)) {
                break;
            }
            cursor += 8;
        }
    }
    while let Some(&byte) = bytes.get(cursor) {
        if STRING_STOP[byte as usize] {
            return cursor;
        }
        cursor += 1;
    }
    cursor
}

fn decode_unicode_escape(bytes: &[u8], u_pos: usize) -> Result<(char, usize), TapeError> {
    let code = parse_hex4(bytes, u_pos + 1)?;
    let next = u_pos + 5;
    if (0xD800..=0xDBFF).contains(&code) {
        if bytes.get(next..next + 2) != Some(b"\\u") {
            return Err(invalid_unicode(u_pos));
        }
        let low = parse_hex4(bytes, next + 2)?;
        if !(0xDC00..=0xDFFF).contains(&low) {
            return Err(invalid_unicode(next));
        }
        let combined = 0x1_0000 + ((u32::from(code - 0xD800) << 10) | u32::from(low - 0xDC00));
        let ch = char::from_u32(combined).ok_or_else(|| invalid_unicode(u_pos))?;
        Ok((ch, next + 6))
    } else if (0xDC00..=0xDFFF).contains(&code) {
        Err(invalid_unicode(u_pos))
    } else {
        let ch = char::from_u32(u32::from(code)).ok_or_else(|| invalid_unicode(u_pos))?;
        Ok((ch, next))
    }
}

fn parse_hex4(bytes: &[u8], start: usize) -> Result<u16, TapeError> {
    let Some(hex) = bytes.get(start..start + 4) else {
        return Err(unexpected_eof(start));
    };
    let mut value = 0u16;
    for (offset, &byte) in hex.iter().enumerate() {
        let nibble = match byte {
            b'0'..=b'9' => u16::from(byte - b'0'),
            b'a'..=b'f' => u16::from(byte - b'a' + 10),
            b'A'..=b'F' => u16::from(byte - b'A' + 10),
            _ => return Err(invalid_unicode(start + offset)),
        };
        value = (value << 4) | nibble;
    }
    Ok(value)
}

#[cold]
#[inline(never)]
fn unexpected_eof(offset: usize) -> TapeError {
    TapeError::UnexpectedEof { offset }
}

#[cold]
#[inline(never)]
fn unexpected_token(offset: usize, detail: &'static str) -> TapeError {
    TapeError::UnexpectedToken { offset, detail }
}

#[cold]
#[inline(never)]
fn trailing_characters(offset: usize) -> TapeError {
    TapeError::TrailingCharacters { offset }
}

#[cold]
#[inline(never)]
fn control_char_error(offset: usize) -> TapeError {
    TapeError::ControlCharacterInString { offset }
}

#[cold]
#[inline(never)]
fn invalid_escape(offset: usize) -> TapeError {
    TapeError::InvalidEscape { offset }
}

#[cold]
#[inline(never)]
fn invalid_unicode(offset: usize) -> TapeError {
    TapeError::InvalidUnicodeEscape { offset }
}

#[cold]
#[inline(never)]
fn invalid_number(offset: usize) -> TapeError {
    TapeError::InvalidNumber { offset }
}

#[cold]
#[inline(never)]
fn number_out_of_range(offset: usize) -> TapeError {
    TapeError::NumberOutOfRange { offset }
}

#[cold]
#[inline(never)]
fn nesting_limit_exceeded() -> TapeError {
    TapeError::NestingLimitExceeded {
        limit: MAX_NESTING_DEPTH,
    }
}

#[cold]
#[inline(never)]
fn input_too_large(len: usize) -> TapeError {
    TapeError::InputTooLarge { len }
}
