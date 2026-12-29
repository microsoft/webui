// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Minimal zero-dependency Protobuf 3 wire encoder and decoder.
//!
//! Preserves 100% wire compatibility with `proto/webui.proto` while eliminating
//! `prost`, `prost-derive`, `bytes`, and their transitive crates from all
//! runtime bindings (FFI, Node, WASM).

use std::collections::HashMap;
use std::fmt;

/// Maximum nested message/group depth accepted during decode (DoS guard).
/// Matches Protobuf's standard 100-level recursion limit so deeply nested
/// compiled condition trees (e.g. 32+ nested negations) round-trip cleanly.
pub(crate) const MAX_RECURSION_DEPTH: u8 = 100;

/// Wire types defined by the Protocol Buffers binary wire specification.
pub(crate) const WIRE_VARINT: u8 = 0;
pub(crate) const WIRE_64BIT: u8 = 1;
pub(crate) const WIRE_LEN: u8 = 2;
pub(crate) const WIRE_START_GROUP: u8 = 3;
pub(crate) const WIRE_END_GROUP: u8 = 4;
pub(crate) const WIRE_32BIT: u8 = 5;

/// Compact 1-byte wire-level decoding error so `Result<T, WireError>` stays
/// register-sized across every hot decode helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum WireError {
    RecursionLimit,
    GroupRecursionLimit,
    UnexpectedEofVarint,
    VarintOverflow,
    VarintTooLong,
    InvalidTag,
    ExpectedLenDelimited,
    LengthOverflow,
    UnexpectedEofLen,
    InvalidUtf8,
    ExpectedVarintBool,
    ExpectedVarintU32,
    ExpectedVarintI32,
    ExpectedFixed64,
    UnexpectedEofDouble,
    ExpectedPackedOrVarintU32,
    UnexpectedEofFixed64Skip,
    UnexpectedEofFixed32Skip,
    UnexpectedEndGroup,
    MismatchedEndGroup,
    InvalidWireType,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::RecursionLimit => "protobuf recursion limit exceeded",
            Self::GroupRecursionLimit => "protobuf group recursion limit exceeded",
            Self::UnexpectedEofVarint => "unexpected EOF reading varint",
            Self::VarintOverflow => "varint overflow",
            Self::VarintTooLong => "varint exceeds 10 bytes",
            Self::InvalidTag => "invalid protobuf field tag",
            Self::ExpectedLenDelimited => "expected length-delimited wire type",
            Self::LengthOverflow => "length exceeds address space",
            Self::UnexpectedEofLen => "unexpected EOF reading length-delimited field",
            Self::InvalidUtf8 => "invalid UTF-8 in string field",
            Self::ExpectedVarintBool => "expected varint wire type for bool",
            Self::ExpectedVarintU32 => "expected varint wire type for uint32",
            Self::ExpectedVarintI32 => "expected varint wire type for enum/int32",
            Self::ExpectedFixed64 => "expected 64-bit wire type for double",
            Self::UnexpectedEofDouble => "unexpected EOF reading double",
            Self::ExpectedPackedOrVarintU32 => {
                "expected packed or varint wire type for repeated uint32"
            }
            Self::UnexpectedEofFixed64Skip => "unexpected EOF skipping 64-bit field",
            Self::UnexpectedEofFixed32Skip => "unexpected EOF skipping 32-bit field",
            Self::UnexpectedEndGroup => "unexpected end-group wire type",
            Self::MismatchedEndGroup => "end-group tag does not match opening start-group tag",
            Self::InvalidWireType => "invalid protobuf wire type",
        };
        f.write_str(msg)
    }
}

/// Public Protobuf 3 binary encoding and decoding interface for all protocol
/// messages and submessages (replaces `prost::Message`).
pub trait ProtobufMessage: Sized {
    /// Encode this message into Protobuf 3 binary wire bytes.
    #[must_use]
    fn encode_to_vec(&self) -> Vec<u8>;

    /// Decode a message from Protobuf 3 binary wire bytes.
    fn decode_from_slice(bytes: &[u8]) -> crate::Result<Self>;
}

impl<T: WireMessage> ProtobufMessage for T {
    #[inline]
    fn encode_to_vec(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        self.encode_wire(&mut buf);
        buf
    }

    #[inline]
    fn decode_from_slice(bytes: &[u8]) -> crate::Result<Self> {
        Self::decode_wire(bytes, 0)
            .map_err(|e| crate::ProtocolError::Validation(format!("Protobuf decode error: {e}")))
    }
}

/// Trait implemented by every protocol message struct.
pub(crate) trait WireMessage: Default {
    /// Encode this message's fields directly onto `buf`.
    fn encode_wire(&self, buf: &mut Vec<u8>);

    /// Merge one decoded field `(tag, wire_type)` from `input` into `self`.
    fn merge_field(
        &mut self,
        tag: u32,
        wire_type: u8,
        input: &mut &[u8],
        depth: u8,
    ) -> Result<(), WireError>;

    /// Decode a complete message from `input`.
    #[inline]
    fn decode_wire(mut input: &[u8], depth: u8) -> Result<Self, WireError> {
        let mut msg = Self::default();
        msg.merge_wire(&mut input, depth)?;
        Ok(msg)
    }

    /// Merge all fields remaining in `input` into `self`.
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    #[cfg_attr(target_arch = "wasm32", inline(never))]
    fn merge_wire(&mut self, input: &mut &[u8], depth: u8) -> Result<(), WireError> {
        if depth > MAX_RECURSION_DEPTH {
            return Err(WireError::RecursionLimit);
        }
        while !input.is_empty() {
            let (tag, wire_type) = read_tag(input)?;
            self.merge_field(tag, wire_type, input, depth)?;
        }
        Ok(())
    }
}

// ── Encoding primitives ────────────────────────────────────────────

#[inline]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn encode_varint(mut value: u64, buf: &mut Vec<u8>) {
    loop {
        if value < 0x80 {
            buf.push(value as u8);
            return;
        }
        buf.push(((value as u8) & 0x7f) | 0x80);
        value >>= 7;
    }
}

#[inline]
pub(crate) fn encode_key(tag: u32, wire_type: u8, buf: &mut Vec<u8>) {
    encode_varint((u64::from(tag) << 3) | u64::from(wire_type), buf);
}

#[inline]
const fn varint_len(mut value: u64) -> usize {
    let mut n = 1;
    while value >= 0x80 {
        value >>= 7;
        n += 1;
    }
    n
}

/// Encode a length-delimited payload in a single pass with zero intermediate `Vec`.
/// Reserves 1 byte for the length varint and shifts only when payload >= 128 bytes.
#[inline]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn encode_len_delimited(
    tag: u32,
    buf: &mut Vec<u8>,
    write_body: impl FnOnce(&mut Vec<u8>),
) {
    encode_key(tag, WIRE_LEN, buf);
    let len_pos = buf.len();
    buf.push(0);
    let body_start = buf.len();
    write_body(buf);
    let body_len = buf.len() - body_start;
    let vlen = varint_len(body_len as u64);
    if vlen == 1 {
        buf[len_pos] = body_len as u8;
    } else {
        let extra = vlen - 1;
        buf.resize(buf.len() + extra, 0);
        buf.copy_within(body_start..body_start + body_len, body_start + extra);
        let mut v = body_len as u64;
        let mut pos = len_pos;
        loop {
            if v < 0x80 {
                buf[pos] = v as u8;
                break;
            }
            buf[pos] = ((v as u8) & 0x7f) | 0x80;
            v >>= 7;
            pos += 1;
        }
    }
}

pub(crate) fn encode_string(tag: u32, value: &str, buf: &mut Vec<u8>) {
    if !value.is_empty() {
        encode_string_always(tag, value, buf);
    }
}

pub(crate) fn encode_string_opt(tag: u32, value: &Option<String>, buf: &mut Vec<u8>) {
    if let Some(s) = value {
        encode_string_always(tag, s, buf);
    }
}

pub(crate) fn encode_string_always(tag: u32, value: &str, buf: &mut Vec<u8>) {
    encode_key(tag, WIRE_LEN, buf);
    encode_varint(value.len() as u64, buf);
    buf.extend_from_slice(value.as_bytes());
}

pub(crate) fn encode_string_repeated(tag: u32, values: &[String], buf: &mut Vec<u8>) {
    for v in values {
        encode_string_always(tag, v, buf);
    }
}

pub(crate) fn encode_bytes(tag: u32, value: &[u8], buf: &mut Vec<u8>) {
    if !value.is_empty() {
        encode_key(tag, WIRE_LEN, buf);
        encode_varint(value.len() as u64, buf);
        buf.extend_from_slice(value);
    }
}

pub(crate) fn encode_bool(tag: u32, value: bool, buf: &mut Vec<u8>) {
    if value {
        encode_key(tag, WIRE_VARINT, buf);
        buf.push(1);
    }
}

pub(crate) fn encode_u32(tag: u32, value: u32, buf: &mut Vec<u8>) {
    if value != 0 {
        encode_key(tag, WIRE_VARINT, buf);
        encode_varint(u64::from(value), buf);
    }
}

pub(crate) fn encode_u32_opt(tag: u32, value: Option<u32>, buf: &mut Vec<u8>) {
    if let Some(v) = value {
        encode_key(tag, WIRE_VARINT, buf);
        encode_varint(u64::from(v), buf);
    }
}

pub(crate) fn encode_u32_packed(tag: u32, values: &[u32], buf: &mut Vec<u8>) {
    if values.is_empty() {
        return;
    }
    encode_len_delimited(tag, buf, |out| {
        for &v in values {
            encode_varint(u64::from(v), out);
        }
    });
}

pub(crate) fn encode_i32(tag: u32, value: i32, buf: &mut Vec<u8>) {
    if value != 0 {
        encode_key(tag, WIRE_VARINT, buf);
        // Protobuf encodes negative int32/enum as 10-byte sign-extended 64-bit two's complement.
        #[allow(clippy::cast_sign_loss)]
        encode_varint(i64::from(value) as u64, buf);
    }
}

pub(crate) fn encode_i32_opt(tag: u32, value: Option<i32>, buf: &mut Vec<u8>) {
    if let Some(v) = value {
        encode_key(tag, WIRE_VARINT, buf);
        #[allow(clippy::cast_sign_loss)]
        encode_varint(i64::from(v) as u64, buf);
    }
}

pub(crate) fn encode_f64(tag: u32, value: f64, buf: &mut Vec<u8>) {
    if value.to_bits() != 0 {
        encode_key(tag, WIRE_64BIT, buf);
        buf.extend_from_slice(&value.to_le_bytes());
    }
}

pub(crate) fn encode_message<M: WireMessage>(tag: u32, msg: &M, buf: &mut Vec<u8>) {
    encode_len_delimited(tag, buf, |out| msg.encode_wire(out));
}

pub(crate) fn encode_message_opt<M: WireMessage>(tag: u32, msg: &Option<M>, buf: &mut Vec<u8>) {
    if let Some(m) = msg {
        encode_message(tag, m, buf);
    }
}

pub(crate) fn encode_message_boxed_opt<M: WireMessage>(
    tag: u32,
    msg: &Option<Box<M>>,
    buf: &mut Vec<u8>,
) {
    if let Some(m) = msg {
        encode_message(tag, m.as_ref(), buf);
    }
}

pub(crate) fn encode_message_repeated<M: WireMessage>(tag: u32, msgs: &[M], buf: &mut Vec<u8>) {
    for m in msgs {
        encode_message(tag, m, buf);
    }
}

pub(crate) fn encode_string_message_map<V: WireMessage>(
    tag: u32,
    map: &HashMap<String, V>,
    buf: &mut Vec<u8>,
) {
    for (k, v) in map {
        encode_map_entry(tag, k, v, buf);
    }
}

pub(crate) fn encode_sorted_string_message_map<V: WireMessage>(
    tag: u32,
    map: &HashMap<String, V>,
    buf: &mut Vec<u8>,
) {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_unstable();
    for key in keys {
        if let Some(value) = map.get(key) {
            encode_map_entry(tag, key, value, buf);
        }
    }
}

fn encode_map_entry<V: WireMessage>(tag: u32, key: &str, value: &V, buf: &mut Vec<u8>) {
    encode_len_delimited(tag, buf, |out| {
        encode_string(1, key, out);
        encode_message(2, value, out);
    });
}

// ── Decoding primitives ────────────────────────────────────────────

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_varint(input: &mut &[u8]) -> Result<u64, WireError> {
    let bytes = *input;
    let Some(&b0) = bytes.first() else {
        return Err(WireError::UnexpectedEofVarint);
    };
    if b0 < 0x80 {
        *input = &bytes[1..];
        return Ok(u64::from(b0));
    }
    if let Some(&b1) = bytes.get(1) {
        if b1 < 0x80 {
            *input = &bytes[2..];
            return Ok(u64::from(b0 & 0x7f) | (u64::from(b1) << 7));
        }
    }
    read_varint_slow(input)
}

#[cold]
#[inline(never)]
fn read_varint_slow(input: &mut &[u8]) -> Result<u64, WireError> {
    let bytes = *input;
    let mut value = 0u64;
    let mut shift = 0u32;
    let max = bytes.len().min(10);
    for (i, &b) in bytes[..max].iter().enumerate() {
        if i == 9 && b > 1 {
            return Err(WireError::VarintOverflow);
        }
        value |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            *input = &bytes[i + 1..];
            return Ok(value);
        }
        shift += 7;
    }
    Err(if bytes.len() < 10 {
        WireError::UnexpectedEofVarint
    } else {
        WireError::VarintTooLong
    })
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_tag(input: &mut &[u8]) -> Result<(u32, u8), WireError> {
    let key = read_varint(input)?;
    // Protobuf field keys are 32-bit unsigned integers (29-bit field number + 3-bit wire type).
    if key > u64::from(u32::MAX) {
        return Err(WireError::InvalidTag);
    }
    let wire_type = (key & 0x07) as u8;
    #[allow(clippy::cast_possible_truncation)]
    let tag = (key >> 3) as u32;
    if tag == 0 {
        return Err(WireError::InvalidTag);
    }
    Ok((tag, wire_type))
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_len_slice<'a>(
    wire_type: u8,
    input: &mut &'a [u8],
) -> Result<&'a [u8], WireError> {
    if wire_type != WIRE_LEN {
        return Err(WireError::ExpectedLenDelimited);
    }
    let len_u64 = read_varint(input)?;
    let len = usize::try_from(len_u64).map_err(|_| WireError::LengthOverflow)?;
    let Some((head, tail)) = input.split_at_checked(len) else {
        return Err(WireError::UnexpectedEofLen);
    };
    *input = tail;
    Ok(head)
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_string(wire_type: u8, input: &mut &[u8]) -> Result<String, WireError> {
    let slice = read_len_slice(wire_type, input)?;
    let s = std::str::from_utf8(slice).map_err(|_| WireError::InvalidUtf8)?;
    Ok(s.to_owned())
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_bytes(wire_type: u8, input: &mut &[u8]) -> Result<Vec<u8>, WireError> {
    let slice = read_len_slice(wire_type, input)?;
    Ok(slice.to_vec())
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_bool(wire_type: u8, input: &mut &[u8]) -> Result<bool, WireError> {
    if wire_type != WIRE_VARINT {
        return Err(WireError::ExpectedVarintBool);
    }
    Ok(read_varint(input)? != 0)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_u32(wire_type: u8, input: &mut &[u8]) -> Result<u32, WireError> {
    if wire_type != WIRE_VARINT {
        return Err(WireError::ExpectedVarintU32);
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(read_varint(input)? as u32)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_i32(wire_type: u8, input: &mut &[u8]) -> Result<i32, WireError> {
    if wire_type != WIRE_VARINT {
        return Err(WireError::ExpectedVarintI32);
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(read_varint(input)? as i32)
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn read_f64(wire_type: u8, input: &mut &[u8]) -> Result<f64, WireError> {
    if wire_type != WIRE_64BIT {
        return Err(WireError::ExpectedFixed64);
    }
    let Some((head, tail)) = input.split_at_checked(8) else {
        return Err(WireError::UnexpectedEofDouble);
    };
    *input = tail;
    let mut arr = [0u8; 8];
    arr.copy_from_slice(head);
    Ok(f64::from_le_bytes(arr))
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn merge_u32_repeated(
    wire_type: u8,
    input: &mut &[u8],
    out: &mut Vec<u32>,
) -> Result<(), WireError> {
    if wire_type == WIRE_LEN {
        let mut sub = read_len_slice(wire_type, input)?;
        while !sub.is_empty() {
            #[allow(clippy::cast_possible_truncation)]
            out.push(read_varint(&mut sub)? as u32);
        }
        Ok(())
    } else if wire_type == WIRE_VARINT {
        out.push(read_u32(wire_type, input)?);
        Ok(())
    } else {
        Err(WireError::ExpectedPackedOrVarintU32)
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn merge_message_field<M: WireMessage>(
    wire_type: u8,
    input: &mut &[u8],
    slot: &mut Option<M>,
    depth: u8,
) -> Result<(), WireError> {
    let mut sub = read_len_slice(wire_type, input)?;
    slot.get_or_insert_with(M::default)
        .merge_wire(&mut sub, depth + 1)
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn merge_message_boxed_field<M: WireMessage>(
    wire_type: u8,
    input: &mut &[u8],
    slot: &mut Option<Box<M>>,
    depth: u8,
) -> Result<(), WireError> {
    let mut sub = read_len_slice(wire_type, input)?;
    slot.get_or_insert_with(|| Box::new(M::default()))
        .merge_wire(&mut sub, depth + 1)
}

/// Count length-delimited top-level occurrences of tags `< N` in a single pass
/// so root maps/vecs can pre-reserve exact capacity without repeated rehashing.
/// Stops early on malformed input; the real decode pass reports the error.
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn count_len_fields_array<const N: usize>(mut input: &[u8]) -> [usize; N] {
    let mut counts = [0usize; N];
    while !input.is_empty() {
        let Ok((tag, wire_type)) = read_tag(&mut input) else {
            break;
        };
        match wire_type {
            WIRE_LEN => {
                if read_len_slice(WIRE_LEN, &mut input).is_err() {
                    break;
                }
                if let Some(slot) = counts.get_mut(tag as usize) {
                    *slot += 1;
                }
            }
            WIRE_VARINT => {
                if read_varint(&mut input).is_err() {
                    break;
                }
            }
            WIRE_64BIT => {
                let Some((_, tail)) = input.split_at_checked(8) else {
                    break;
                };
                input = tail;
            }
            WIRE_32BIT => {
                let Some((_, tail)) = input.split_at_checked(4) else {
                    break;
                };
                input = tail;
            }
            _ => break,
        }
    }
    counts
}

/// Count length-delimited occurrences of `target_tag` in a sub-message slice so
/// repeated-message fields can reserve exact capacity without power-of-two growth.
/// Stops early on any malformed input; the real decode pass reports the error.
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn count_len_fields(mut input: &[u8], target_tag: u32) -> usize {
    let mut count = 0usize;
    while !input.is_empty() {
        let Ok((tag, wire_type)) = read_tag(&mut input) else {
            break;
        };
        match wire_type {
            WIRE_LEN => {
                if read_len_slice(WIRE_LEN, &mut input).is_err() {
                    break;
                }
                if tag == target_tag {
                    count += 1;
                }
            }
            WIRE_VARINT => {
                if read_varint(&mut input).is_err() {
                    break;
                }
            }
            WIRE_64BIT => {
                let Some((_, tail)) = input.split_at_checked(8) else {
                    break;
                };
                input = tail;
            }
            WIRE_32BIT => {
                let Some((_, tail)) = input.split_at_checked(4) else {
                    break;
                };
                input = tail;
            }
            _ => break,
        }
    }
    count
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn merge_message_repeated<M: WireMessage>(
    wire_type: u8,
    input: &mut &[u8],
    out: &mut Vec<M>,
    depth: u8,
) -> Result<(), WireError> {
    let mut sub = read_len_slice(wire_type, input)?;
    out.push(M::default());
    if let Some(slot) = out.last_mut() {
        slot.merge_wire(&mut sub, depth + 1)?;
    }
    Ok(())
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn merge_string_message_map<V: WireMessage>(
    wire_type: u8,
    input: &mut &[u8],
    map: &mut HashMap<String, V>,
    depth: u8,
) -> Result<(), WireError> {
    let sub = read_len_slice(wire_type, input)?;
    if depth + 1 > MAX_RECURSION_DEPTH {
        return Err(WireError::RecursionLimit);
    }
    if let Some((key, mut vsub)) = try_read_fast_map_entry(sub)? {
        let entry = map.entry(key).or_default();
        *entry = V::default();
        if vsub.is_empty() {
            return Ok(());
        }
        return entry.merge_wire(&mut vsub, depth + 2);
    }
    let (key, value_slices) = read_slow_map_entry(sub, depth)?;
    let mut value = V::default();
    for mut vsub in value_slices {
        value.merge_wire(&mut vsub, depth + 2)?;
    }
    map.insert(key, value);
    Ok(())
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn try_read_fast_map_entry(mut sub: &[u8]) -> Result<Option<(String, &[u8])>, WireError> {
    if let Ok((1, wt1)) = read_tag(&mut sub) {
        let key = read_string(wt1, &mut sub)?;
        if sub.is_empty() {
            return Ok(Some((key, &[])));
        }
        if let Ok((2, wt2)) = read_tag(&mut sub) {
            let vsub = read_len_slice(wt2, &mut sub)?;
            if sub.is_empty() {
                return Ok(Some((key, vsub)));
            }
        }
    }
    Ok(None)
}

#[cold]
#[inline(never)]
fn read_slow_map_entry(mut sub: &[u8], depth: u8) -> Result<(String, Vec<&[u8]>), WireError> {
    let mut key = String::new();
    let mut value_slices = Vec::new();
    while !sub.is_empty() {
        let (field_tag, field_wt) = read_tag(&mut sub)?;
        match field_tag {
            1 => key = read_string(field_wt, &mut sub)?,
            2 => value_slices.push(read_len_slice(field_wt, &mut sub)?),
            _ => skip_field(field_tag, field_wt, &mut sub, depth + 1)?,
        }
    }
    Ok((key, value_slices))
}

/// Skip an unknown protobuf field iteratively (zero recursion; bounded group
/// nesting with strict start/end group tag matching).
#[cold]
#[inline(never)]
pub(crate) fn skip_field(
    tag: u32,
    wire_type: u8,
    input: &mut &[u8],
    depth: u8,
) -> Result<(), WireError> {
    let mut group_stack = [0u32; MAX_RECURSION_DEPTH as usize];
    let mut group_depth = 0usize;
    let mut current_tag = tag;
    let mut current_wt = wire_type;
    loop {
        match current_wt {
            WIRE_VARINT => {
                let _ = read_varint(input)?;
            }
            WIRE_64BIT => {
                if input.len() < 8 {
                    return Err(WireError::UnexpectedEofFixed64Skip);
                }
                *input = &input[8..];
            }
            WIRE_LEN => {
                let _ = read_len_slice(WIRE_LEN, input)?;
            }
            WIRE_32BIT => {
                if input.len() < 4 {
                    return Err(WireError::UnexpectedEofFixed32Skip);
                }
                *input = &input[4..];
            }
            WIRE_START_GROUP => {
                let total_depth = usize::from(depth) + group_depth + 1;
                if total_depth > usize::from(MAX_RECURSION_DEPTH) {
                    return Err(WireError::GroupRecursionLimit);
                }
                group_stack[group_depth] = current_tag;
                group_depth += 1;
            }
            WIRE_END_GROUP => {
                if group_depth == 0 {
                    return Err(WireError::UnexpectedEndGroup);
                }
                group_depth -= 1;
                if group_stack[group_depth] != current_tag {
                    return Err(WireError::MismatchedEndGroup);
                }
            }
            _ => return Err(WireError::InvalidWireType),
        }
        if group_depth == 0 {
            return Ok(());
        }
        let (next_tag, next_wt) = read_tag(input)?;
        current_tag = next_tag;
        current_wt = next_wt;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrips_boundaries() {
        for v in [0u64, 1, 127, 128, 16383, 16384, u32::MAX as u64, u64::MAX] {
            let mut buf = Vec::new();
            encode_varint(v, &mut buf);
            let mut slice = buf.as_slice();
            assert_eq!(read_varint(&mut slice).expect("decode"), v);
            assert!(slice.is_empty());
        }
    }

    #[test]
    fn len_delimited_handles_short_and_long_payloads() {
        for len in [0usize, 1, 127, 128, 300, 20_000] {
            let mut buf = Vec::new();
            encode_len_delimited(5, &mut buf, |out| out.resize(out.len() + len, b'x'));
            let mut slice = buf.as_slice();
            let (tag, wt) = read_tag(&mut slice).expect("tag");
            assert_eq!((tag, wt), (5, WIRE_LEN));
            let body = read_len_slice(wt, &mut slice).expect("body");
            assert_eq!(body.len(), len);
            assert!(slice.is_empty());
        }
    }

    #[test]
    fn packed_and_unpacked_u32_both_decode() {
        let mut packed = Vec::new();
        encode_u32_packed(3, &[10, 200, 3000], &mut packed);
        let mut slice = packed.as_slice();
        let (tag, wt) = read_tag(&mut slice).expect("tag");
        assert_eq!((tag, wt), (3, WIRE_LEN));
        let mut out = Vec::new();
        merge_u32_repeated(wt, &mut slice, &mut out).expect("packed");
        assert_eq!(out, vec![10, 200, 3000]);

        let mut unpacked = Vec::new();
        encode_u32(3, 42, &mut unpacked);
        let mut s2 = unpacked.as_slice();
        let (_, wt2) = read_tag(&mut s2).expect("tag2");
        merge_u32_repeated(wt2, &mut s2, &mut out).expect("unpacked");
        assert_eq!(out, vec![10, 200, 3000, 42]);
    }

    #[test]
    fn read_tag_rejects_field_numbers_above_29_bits() {
        // 80 80 80 80 10 = varint 2^32 (field number 2^29, wire type 0)
        let mut input: &[u8] = &[0x80, 0x80, 0x80, 0x80, 0x10, 0x00];
        assert_eq!(read_tag(&mut input), Err(WireError::InvalidTag));

        // Maximum valid 29-bit field number: (1 << 29) - 1 = 536_870_911, wire type 0
        let mut valid_buf = Vec::new();
        encode_key((1 << 29) - 1, WIRE_VARINT, &mut valid_buf);
        let mut valid_slice = valid_buf.as_slice();
        assert_eq!(read_tag(&mut valid_slice), Ok(((1 << 29) - 1, WIRE_VARINT)));
    }

    #[test]
    fn skip_field_rejects_mismatched_group_tags_and_accepts_matched_nested_groups() {
        // 8b 01 = start group 17, 94 01 = end group 18 -> must reject
        let mut mismatched: &[u8] = &[0x8b, 0x01, 0x94, 0x01];
        let (tag, wt) = read_tag(&mut mismatched).expect("start group 17");
        assert_eq!(
            skip_field(tag, wt, &mut mismatched, 0),
            Err(WireError::MismatchedEndGroup)
        );

        // Matched nested groups: start 17, start 18, varint field 1 = 5, end 18, end 17
        let mut matched: &[u8] = &[0x8b, 0x01, 0x93, 0x01, 0x08, 0x05, 0x94, 0x01, 0x8c, 0x01];
        let (tag, wt) = read_tag(&mut matched).expect("start group 17");
        assert_eq!(skip_field(tag, wt, &mut matched, 0), Ok(()));
        assert!(matched.is_empty());
    }
}
