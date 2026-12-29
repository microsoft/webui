// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Project a validated raw value without materializing its unused siblings.
// Slots are bounded by the compiled paths, not by the number of JSON members
// (including duplicates). Whole leaves keep their original JSON spelling.
use super::{
    invalid_state_json, partial_serialize_error, raw_json, HandlerError, PartialResponseBody,
    ReadSelection, SelectedRawState,
};
use crate::hydration_reads::ReadFieldView;
use raw_json::{RawJsonError, RawJsonResult as Result};
use webui_protocol::CompactProtocol;
use webui_state::{write_json_str, write_json_u64};

// Write into the final response buffer: even a whole object/string selected
// deep inside an event argument needs no intermediate JSON string or Value.
pub(super) fn serialize(
    response: &PartialResponseBody<'_>,
    state: SelectedRawState<'_>,
    events: Option<&ReadSelection<'_>>,
) -> std::result::Result<String, HandlerError> {
    let mut out = Vec::with_capacity(512);
    out.push(b'{');
    response.write_fields_json(&mut out);
    out.extend_from_slice(br#""state":"#);
    let entries = match state {
        SelectedRawState::Full(raw) => {
            out.extend_from_slice(raw.as_bytes());
            out.push(b'}');
            return String::from_utf8(out)
                .map_err(|error| partial_serialize_error(&error.to_string()));
        }
        SelectedRawState::Keys(entries) => entries,
    };
    out.push(b'{');
    for (i, (key, raw)) in entries.into_iter().enumerate() {
        if i != 0 {
            out.push(b',');
        }
        write_json_str(&mut out, &key);
        out.push(b':');
        match events
            .map(|reads| reads.paths_for(&key).map(|plan| (reads.protocol, plan)))
            .transpose()?
            .and_then(|(proto, plan)| plan.map(|p| (proto, p)))
        {
            Some((proto, plan)) if !plan.paths.is_empty() => {
                project(
                    Some(proto),
                    raw,
                    &plan.paths,
                    plan.compact_lengths,
                    &mut out,
                )
                .map_err(|error| invalid_state_json(&error.to_string()))?;
            }
            _ => out.extend_from_slice(raw.as_bytes()),
        }
    }
    out.extend_from_slice(b"}}");
    String::from_utf8(out).map_err(|error| partial_serialize_error(&error.to_string()))
}

#[derive(Default)]
struct Slot<'plan, 'de> {
    // Sorted by key (typically < 16 fields); avoids BTreeMap<&str, usize> bloat.
    fields: Vec<(&'plan str, usize)>,
    max_encoded_key: usize,
    // Sorted by index (typically < 8 indices); avoids BTreeMap<usize, usize> bloat.
    indices: Vec<(usize, usize)>,
    // Remaining input at the last occurrence. A child seen before a duplicate
    // of its parent is stale, even if the new parent omits that child.
    remaining: usize,
    value: Shape<'de>,
}

impl<'plan> Slot<'plan, '_> {
    #[inline]
    fn get_field(&self, key: &str) -> Option<usize> {
        self.fields
            .binary_search_by(|&(k, _)| k.cmp(key))
            .ok()
            .map(|pos| self.fields[pos].1)
    }

    #[inline]
    fn field_or_insert(&mut self, key: &'plan str, next: usize) -> usize {
        match self.fields.binary_search_by(|&(k, _)| k.cmp(key)) {
            Ok(pos) => self.fields[pos].1,
            Err(pos) => {
                self.fields.insert(pos, (key, next));
                next
            }
        }
    }

    #[inline]
    fn get_index(&self, index: usize) -> Option<usize> {
        self.indices
            .binary_search_by_key(&index, |&(k, _)| k)
            .ok()
            .map(|pos| self.indices[pos].1)
    }

    #[inline]
    fn insert_index(&mut self, index: usize, child: usize) {
        match self.indices.binary_search_by_key(&index, |&(k, _)| k) {
            Ok(pos) => self.indices[pos].1 = child,
            Err(pos) => self.indices.insert(pos, (index, child)),
        }
    }
}

#[derive(Default)]
enum Shape<'de> {
    #[default]
    Missing,
    Leaf(&'de str),
    StringLength(usize),
    Object,
    Array(usize),
}

fn project<'plan, F: ReadFieldView>(
    protocol: Option<&'plan CompactProtocol>,
    raw: &str,
    paths: &[&'plan [F]],
    compact: bool,
    out: &mut Vec<u8>,
) -> Result<()> {
    let mut slots = vec![Slot::default()];
    for &path in paths {
        let mut parent = 0;
        for field in path {
            let key = field.key(protocol);
            let next = slots.len();
            // Even a Unicode-escaped key takes at most six bytes per original
            // UTF-8 byte. Don't decode an arbitrarily large discarded key.
            slots[parent].max_encoded_key = slots[parent]
                .max_encoded_key
                .max(key.len().saturating_mul(6).saturating_add(2));
            let child = slots[parent].field_or_insert(key, next);
            if let Some(i) = field.array_index() {
                slots[parent].insert_index(i as usize, child);
            }
            if child == next {
                slots.push(Slot::default());
            }
            parent = child;
        }
    }
    scan(raw, &mut slots, compact)?;
    emit(&slots, out)
}

// Only descend into selected containers. Skipped values and whole leaves
// remain borrowed spans, and their strings are never decoded.
fn scan<'de>(mut input: &'de str, slots: &mut [Slot<'_, 'de>], compact: bool) -> Result<()> {
    let mut stack = Vec::new();
    let mut key_scratch = String::new();
    let mut selected = Some(0);
    loop {
        if let Some(id) = selected {
            slots[id].remaining = input.len();
            let byte = *input.as_bytes().first().ok_or_else(unexpected_end)?;
            match byte {
                b'{' | b'[' if !slots[id].fields.is_empty() => {
                    slots[id].value = if byte == b'{' {
                        Shape::Object
                    } else {
                        Shape::Array(0)
                    };
                    input = &input[1..];
                    stack.push(id);
                }
                _ => {
                    let value = raw_json::take_validated(&mut input)?;
                    slots[id].value = scalar_shape(value, slots, id, compact)?;
                }
            }
        } else {
            raw_json::take_validated(&mut input)?;
        }
        loop {
            let Some(&parent) = stack.last() else {
                return Ok(());
            };
            // The top-level raw selector already validated the entire JSON
            // grammar and literals. Here punctuation only delimits our walk.
            input = input.trim_start_matches([' ', '\r', '\n', '\t', ',']);
            if input.starts_with(['}', ']']) {
                input = &input[1..];
                stack.pop();
                continue;
            }
            selected = match &mut slots[parent].value {
                Shape::Object => {
                    let key = raw_json::take_validated(&mut input)?;
                    input = input.trim_start_matches([' ', '\r', '\n', '\t', ':']);
                    if key.len() > slots[parent].max_encoded_key {
                        None
                    } else {
                        let key = raw_json::validated_key(key, &mut key_scratch)?;
                        slots[parent].get_field(key)
                    }
                }
                Shape::Array(len) => {
                    let index = *len;
                    *len += 1;
                    slots[parent].get_index(index)
                }
                _ => return Err(unexpected_end()),
            };
            break;
        }
    }
}

fn scalar_shape<'de>(
    raw: &'de str,
    slots: &[Slot<'_, '_>],
    id: usize,
    compact: bool,
) -> Result<Shape<'de>> {
    let slot = &slots[id];
    if slot.fields.is_empty() {
        return Ok(Shape::Leaf(raw));
    }
    if raw.starts_with('"')
        && slot
            .get_field("length")
            .is_some_and(|child| slots[child].fields.is_empty())
    {
        // The encoded payload is an upper bound. Most short strings can skip
        // even the search for escapes. Always apply the policy to decoded bytes.
        if compact
            && slot.fields.len() == 1
            && crate::hydration_reads::compact_string_length(raw.len() - 2)
        {
            let len = raw_json::validated_string_len(raw)?;
            if crate::hydration_reads::compact_string_length(len) {
                return Ok(Shape::StringLength(len));
            }
        }
        return Ok(Shape::Leaf(raw));
    }
    Ok(Shape::Leaf("null"))
}

#[cold]
fn unexpected_end() -> RawJsonError {
    RawJsonError::UnexpectedEnd
}

enum Write<'a> {
    Node(usize),
    Field(&'a str),
    Close(u8),
    Nulls(usize),
}

fn emit(slots: &[Slot<'_, '_>], out: &mut Vec<u8>) -> Result<()> {
    let mut stack = vec![Write::Node(0)];
    while let Some(write) = stack.pop() {
        match write {
            Write::Close(byte) => {
                if out.last() == Some(&b',') {
                    out.pop();
                }
                out.extend_from_slice(&[byte, b',']);
            }
            Write::Field(key) => {
                write_json_str(out, key);
                out.push(b':');
            }
            Write::Nulls(count) => {
                for _ in 0..count {
                    out.extend_from_slice(b"null,");
                }
            }
            Write::Node(id) => {
                let slot = &slots[id];
                let present = |child: usize| {
                    slots[child].remaining != 0 && slots[child].remaining < slot.remaining
                };
                match slot.value {
                    Shape::Leaf(raw) => {
                        out.extend_from_slice(raw.as_bytes());
                        out.push(b',');
                    }
                    Shape::StringLength(len) => {
                        out.extend_from_slice(br#"{"length":"#);
                        write_json_u64(out, len as u64);
                        out.extend_from_slice(b"},");
                    }
                    Shape::Missing => return Err(unexpected_end()),
                    Shape::Object => {
                        out.push(b'{');
                        stack.push(Write::Close(b'}'));
                        for &(key, child) in slot
                            .fields
                            .iter()
                            .rev()
                            .filter(|(_, child)| present(*child))
                        {
                            stack.push(Write::Node(child));
                            stack.push(Write::Field(key));
                        }
                    }
                    Shape::Array(len) => {
                        out.push(b'[');
                        stack.push(Write::Close(b']'));
                        let mut end = len;
                        let bound = slot.indices.partition_point(|&(idx, _)| idx < len);
                        for &(index, child) in slot.indices[..bound]
                            .iter()
                            .rev()
                            .filter(|(_, child)| present(*child))
                        {
                            stack.push(Write::Nulls(end - index - 1));
                            stack.push(Write::Node(child));
                            end = index;
                        }
                        stack.push(Write::Nulls(end));
                    }
                }
            }
        }
    }
    out.pop(); // no trailing comma after the root
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hydration_reads::OwnedReadField;

    #[test]
    fn raw_length_compacts_decoded_bytes_only_for_a_sole_terminal_read() -> Result<()> {
        let length = OwnedReadField {
            key: "length".into(),
            array_index: None,
        };
        let other = OwnedReadField {
            key: "other".into(),
            array_index: None,
        };
        let length_path = std::slice::from_ref(&length);
        let other_path = std::slice::from_ref(&other);
        let render = |text: &str, paths: &[&[OwnedReadField]], compact| -> Result<Vec<u8>> {
            raw_json::validate_json(text)?;
            let mut out = Vec::new();
            project(None, text, paths, compact, &mut out)?;
            Ok(out)
        };
        let long = format!(r#""{}""#, r#"\ud83d\ude42"#.repeat(1024));
        assert_eq!(render(&long, &[length_path], true)?, br#"{"length":4096}"#);
        let short = format!(r#""{}""#, r#"\u0061"#.repeat(200));
        assert_eq!(render(&short, &[length_path], true)?, short.as_bytes());
        assert_eq!(
            render(&long, &[length_path, other_path], true)?,
            long.as_bytes()
        );
        assert_eq!(render(&long, &[length_path], false)?, long.as_bytes());
        Ok(())
    }
}
