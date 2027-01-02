// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Minimal zero-dependency LEB128 varint and byte-slice primitives for `WUP2`.

use std::fmt;

/// Compact 1-byte decode error so `Result<T, WupError>` stays register-sized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum WupError {
    UnexpectedEof,
    VarintOverflow,
    InvalidUtf8,
    InvalidCharBoundary,
    InvalidSectionOrder,
    UnknownSection,
    TrailingBytes,
    InvalidOpcode,
    OutOfBoundsId,
    InvalidFlag,
    InvalidJump,
    InvalidCondition,
    InvalidRouteTree,
    UnbalancedBoundary,
    InvalidStructure,
}

impl fmt::Display for WupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::UnexpectedEof => "unexpected end of WUP2 stream",
            Self::VarintOverflow => "varint exceeds u32 range",
            Self::InvalidUtf8 => "invalid UTF-8 in WUP2 string pool",
            Self::InvalidCharBoundary => "string pool offset is not a UTF-8 char boundary",
            Self::InvalidSectionOrder => "WUP2 sections are out of order or duplicated",
            Self::UnknownSection => "unknown WUP2 section ID",
            Self::TrailingBytes => "unexpected trailing bytes in WUP2 section",
            Self::InvalidOpcode => "invalid opcode in WUP2 bytecode tape",
            Self::OutOfBoundsId => "out-of-bounds table index in WUP2 payload",
            Self::InvalidFlag => "invalid enum or flag value in WUP2 payload",
            Self::InvalidJump => "out-of-bounds or misaligned jump in condition bytecode",
            Self::InvalidCondition => "malformed condition bytecode stream",
            Self::InvalidRouteTree => "malformed flat route table",
            Self::UnbalancedBoundary => "unbalanced streaming boundary markers",
            Self::InvalidStructure => "inconsistent table lengths or invariants in WUP2 payload",
        };
        f.write_str(msg)
    }
}

#[cfg(feature = "compiler-ir")]
#[inline]
pub(crate) fn write_varint(mut value: u32, buf: &mut Vec<u8>) {
    loop {
        if value < 0x80 {
            buf.push(u8::try_from(value).unwrap_or(0));
            return;
        }
        buf.push((u8::try_from(value & 0x7f).unwrap_or(0)) | 0x80);
        value >>= 7;
    }
}

#[cfg(feature = "compiler-ir")]
#[inline]
pub(crate) fn varint_size(mut value: u32) -> usize {
    let mut n = 1;
    while value >= 0x80 {
        value >>= 7;
        n += 1;
    }
    n
}

#[cfg(feature = "compiler-ir")]
#[inline]
pub(crate) fn write_u32_slice(values: &[u32], buf: &mut Vec<u8>) {
    for &v in values {
        write_varint(v, buf);
    }
}

#[cfg(feature = "compiler-ir")]
#[inline]
pub(crate) fn write_bytes_with_len(bytes: &[u8], buf: &mut Vec<u8>) -> Result<(), WupError> {
    let len = u32::try_from(bytes.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(len, buf);
    buf.extend_from_slice(bytes);
    Ok(())
}

#[cfg(feature = "compiler-ir")]
#[inline]
pub(crate) fn write_f64(value: f64, buf: &mut Vec<u8>) {
    buf.extend_from_slice(&value.to_le_bytes());
}

#[inline]
pub(crate) fn read_u8(input: &mut &[u8]) -> Result<u8, WupError> {
    let (&byte, rest) = input.split_first().ok_or(WupError::UnexpectedEof)?;
    *input = rest;
    Ok(byte)
}

#[inline]
pub(crate) fn read_varint(input: &mut &[u8]) -> Result<u32, WupError> {
    let (&first, rest) = input.split_first().ok_or(WupError::UnexpectedEof)?;
    if first < 0x80 {
        *input = rest;
        return Ok(u32::from(first));
    }
    let (&second, tail) = rest.split_first().ok_or(WupError::UnexpectedEof)?;
    let low = u32::from(first & 0x7f) | (u32::from(second & 0x7f) << 7);
    if second < 0x80 {
        *input = tail;
        return Ok(low);
    }
    read_varint_slow(low, tail, input)
}

#[inline(never)]
fn read_varint_slow<'a>(
    mut result: u32,
    mut rest: &'a [u8],
    input: &mut &'a [u8],
) -> Result<u32, WupError> {
    let mut shift = 14u32;
    loop {
        let (&b, next) = rest.split_first().ok_or(WupError::UnexpectedEof)?;
        rest = next;
        if shift == 28 && b > 0x0f {
            return Err(WupError::VarintOverflow);
        }
        result |= u32::from(b & 0x7f) << shift;
        if b < 0x80 {
            *input = rest;
            return Ok(result);
        }
        shift += 7;
    }
}

#[inline]
pub(crate) fn read_bytes<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8], WupError> {
    if input.len() < len {
        return Err(WupError::UnexpectedEof);
    }
    let (head, tail) = input.split_at(len);
    *input = tail;
    Ok(head)
}

#[inline]
pub(crate) fn read_len_bytes<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], WupError> {
    let len = read_varint(input)? as usize;
    read_bytes(input, len)
}

#[inline]
pub(crate) fn read_len_str<'a>(input: &mut &'a [u8]) -> Result<&'a str, WupError> {
    let bytes = read_len_bytes(input)?;
    std::str::from_utf8(bytes).map_err(|_| WupError::InvalidUtf8)
}

#[inline]
pub(crate) fn read_f64(input: &mut &[u8]) -> Result<f64, WupError> {
    let bytes = read_bytes(input, 8)?;
    let arr: [u8; 8] = bytes.try_into().map_err(|_| WupError::UnexpectedEof)?;
    Ok(f64::from_le_bytes(arr))
}

// Accumulate wire lengths directly into the retained offsets. Only fragment
// slots can be empty; strings and condition programs must consume bytes.
pub(super) fn read_offsets(
    input: &mut &[u8],
    count: usize,
    allow_empty: bool,
) -> Result<(Box<[u32]>, usize), WupError> {
    if count == 0 {
        return Ok((Box::default(), 0));
    }
    if count > input.len() || count >= (isize::MAX as usize) / size_of::<u32>() {
        return Err(WupError::UnexpectedEof);
    }
    let mut offsets = Vec::with_capacity(count + 1);
    let mut total = 0u32;
    offsets.push(total);
    for _ in 0..count {
        let len = read_varint(input)?;
        if len == 0 && !allow_empty {
            return Err(WupError::InvalidStructure);
        }
        total = total.checked_add(len).ok_or(WupError::VarintOverflow)?;
        offsets.push(total);
    }
    Ok((offsets.into_boxed_slice(), total as usize))
}

/// Read `count` LEB128 `u32` values into a pre-sized `Vec<u32>`.
/// Caps reservation by `input.len()` so a forged `count` cannot OOM.
pub(crate) fn read_u32_vec(input: &mut &[u8], count: usize) -> Result<Vec<u32>, WupError> {
    if count > input.len() || count > (isize::MAX as usize) / size_of::<u32>() {
        return Err(WupError::UnexpectedEof);
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_varint(input)?);
    }
    Ok(out)
}

/// Write a single `WUP2` section `[section_id: u8][len: varint][payload]`.
#[cfg(feature = "compiler-ir")]
pub(crate) fn write_section(
    section_id: u8,
    buf: &mut Vec<u8>,
    write_payload: impl FnOnce(&mut Vec<u8>) -> Result<(), WupError>,
) -> Result<(), WupError> {
    buf.push(section_id);
    let len_pos = buf.len();
    buf.push(0);
    let body_start = buf.len();
    write_payload(buf)?;
    let body_len = u32::try_from(buf.len() - body_start).map_err(|_| WupError::VarintOverflow)?;
    let vlen = varint_size(body_len);
    if vlen == 1 {
        buf[len_pos] = u8::try_from(body_len).unwrap_or(0);
    } else {
        let extra = vlen - 1;
        let payload_len = buf.len() - body_start;
        buf.resize(buf.len() + extra, 0);
        buf.copy_within(body_start..body_start + payload_len, body_start + extra);
        let mut v = body_len;
        let mut pos = len_pos;
        loop {
            if v < 0x80 {
                buf[pos] = u8::try_from(v).unwrap_or(0);
                break;
            }
            buf[pos] = (u8::try_from(v & 0x7f).unwrap_or(0)) | 0x80;
            v >>= 7;
            pos += 1;
        }
    }
    Ok(())
}
