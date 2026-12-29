// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! `WUSHD02` shard-envelope primitives sharing [`CompactBodyBlock`] for Step 3
//! route-split protocol sharding composition.
//!
//! Each shard owns its own local [`super::StringPool`], flat 12-byte
//! [`super::CompactOp`] arena, and short-circuiting condition bytecode tape, so
//! evicting a shard releases 100% of its strings and ops in ~8 frees while
//! preserving global [`super::FragId`] / [`super::CompId`] stability.

use super::decode::{check_header, decode_body_block};
#[cfg(feature = "compiler-ir")]
use super::encode::encode_body_block;
use super::varint::{read_len_bytes, read_len_str, read_u32_vec, read_u8, read_varint, WupError};
#[cfg(feature = "compiler-ir")]
use super::varint::{write_bytes_with_len, write_section, write_u32_slice, write_varint};
#[cfg(feature = "compiler-ir")]
use super::PROTOCOL_V2_VERSION;
use super::{CompactBodyBlock, PROTOCOL_SHARD_V2_MAGIC, SEC_BODY_BLOCK, SEC_SHARD_HEADER};
use crate::{ProtocolError, Result};

/// Self-contained compact `WUSHD02` route shard payload.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactShard {
    pub build_id: Box<str>,
    pub shard_id: u32,
    pub name: Box<str>,
    pub depends_on: Box<[u32]>,
    /// Maps `local_slot` (`0..body.slot_count()`) to its global [`super::FragId`].
    pub global_slots: Box<[u32]>,
    pub body: CompactBodyBlock,
}

impl CompactShard {
    /// Encode this shard into deterministic `WUSHD02` binary bytes.
    #[cfg(feature = "compiler-ir")]
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        encode_shard_v2(self)
            .map_err(|e| ProtocolError::Validation(format!("WUSHD02 encode error: {e}")))
    }

    /// Decode and locally validate a `WUSHD02` shard binary.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let mut cursor = check_header(bytes, &PROTOCOL_SHARD_V2_MAGIC)?;
        decode_shard_v2(&mut cursor)
            .map_err(|e| ProtocolError::Validation(format!("WUSHD02 decode error: {e}")))
    }
}

#[cfg(feature = "compiler-ir")]
fn encode_shard_v2(shard: &CompactShard) -> std::result::Result<Vec<u8>, WupError> {
    if shard.global_slots.len() != shard.body.slot_count() {
        return Err(WupError::InvalidStructure);
    }
    let mut buf =
        Vec::with_capacity(shard.body.strings.blob_len() + shard.body.ops.len() * 4 + 128);
    buf.extend_from_slice(&PROTOCOL_SHARD_V2_MAGIC);
    buf.extend_from_slice(&PROTOCOL_V2_VERSION.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());

    write_section(SEC_BODY_BLOCK, &mut buf, |out| {
        encode_body_block(&shard.body, out)
    })?;
    write_section(SEC_SHARD_HEADER, &mut buf, |out| {
        write_bytes_with_len(shard.build_id.as_bytes(), out)?;
        write_varint(shard.shard_id, out);
        write_bytes_with_len(shard.name.as_bytes(), out)?;
        let dep_n = u32::try_from(shard.depends_on.len()).map_err(|_| WupError::VarintOverflow)?;
        write_varint(dep_n, out);
        write_u32_slice(&shard.depends_on, out);
        let slot_n =
            u32::try_from(shard.global_slots.len()).map_err(|_| WupError::VarintOverflow)?;
        write_varint(slot_n, out);
        write_u32_slice(&shard.global_slots, out);
        Ok(())
    })?;
    Ok(buf)
}

struct ShardHeaderFields {
    build_id: Box<str>,
    shard_id: u32,
    name: Box<str>,
    depends_on: Box<[u32]>,
    global_slots: Box<[u32]>,
}

fn decode_shard_v2(input: &mut &[u8]) -> std::result::Result<CompactShard, WupError> {
    let mut body: Option<CompactBodyBlock> = None;
    let mut header: Option<ShardHeaderFields> = None;
    let mut prev = 0u8;

    while !input.is_empty() {
        let sec = read_u8(input)?;
        if sec <= prev {
            return Err(WupError::InvalidSectionOrder);
        }
        prev = sec;
        let mut payload = read_len_bytes(input)?;
        match sec {
            SEC_BODY_BLOCK => {
                body = Some(decode_body_block(&mut payload)?);
            }
            SEC_SHARD_HEADER => {
                let build_id: Box<str> = read_len_str(&mut payload)?.into();
                let shard_id = read_varint(&mut payload)?;
                let name: Box<str> = read_len_str(&mut payload)?.into();
                let dep_n = read_varint(&mut payload)? as usize;
                let depends_on = read_u32_vec(&mut payload, dep_n)?.into_boxed_slice();
                let slot_n = read_varint(&mut payload)? as usize;
                let global_slots = read_u32_vec(&mut payload, slot_n)?.into_boxed_slice();
                header = Some(ShardHeaderFields {
                    build_id,
                    shard_id,
                    name,
                    depends_on,
                    global_slots,
                });
            }
            _ => return Err(WupError::UnknownSection),
        }
        if !payload.is_empty() {
            return Err(WupError::TrailingBytes);
        }
    }

    let (
        Some(mut body),
        Some(ShardHeaderFields {
            build_id,
            shard_id,
            name,
            depends_on,
            global_slots,
        }),
    ) = (body, header)
    else {
        return Err(WupError::InvalidStructure);
    };
    if global_slots.len() != body.slot_count() || build_id.is_empty() || name.is_empty() {
        return Err(WupError::InvalidStructure);
    }
    validate_shard_body_and_slots(&mut body, &global_slots)?;
    Ok(CompactShard {
        build_id,
        shard_id,
        name,
        depends_on,
        global_slots,
        body,
    })
}

/// Validate shard-local slot uniqueness, boundary nesting/balance (patching
/// `end_offset`), and `SLOT_FLAG_HAS_ROUTES`.
fn validate_shard_body_and_slots(
    body: &mut CompactBodyBlock,
    global_slots: &[u32],
) -> std::result::Result<(), WupError> {
    let mut seen_slots = std::collections::HashSet::with_capacity(global_slots.len());
    for &gs in global_slots {
        if !seen_slots.insert(gs) {
            return Err(WupError::InvalidStructure);
        }
    }
    let slot_count = body.slot_count();
    for slot in 0..slot_count {
        let start = body.slot_offsets[slot] as usize;
        let end = body.slot_offsets[slot + 1] as usize;
        let mut open: Option<usize> = None;
        let mut has_routes = false;
        for op_idx in start..end {
            match body.ops[op_idx] {
                super::CompactOp::Route(_) => has_routes = true,
                super::CompactOp::Boundary { .. } => {
                    if open.is_some() {
                        return Err(WupError::UnbalancedBoundary);
                    }
                    open = Some(op_idx);
                }
                super::CompactOp::BoundaryEnd(_) => {
                    let Some(open_op_idx) = open.take() else {
                        return Err(WupError::UnbalancedBoundary);
                    };
                    let local_end =
                        u32::try_from(op_idx - start).map_err(|_| WupError::VarintOverflow)?;
                    if let super::CompactOp::Boundary { end_offset, .. } =
                        &mut body.ops[open_op_idx]
                    {
                        *end_offset = local_end;
                    }
                }
                _ => {}
            }
        }
        if open.is_some() {
            return Err(WupError::UnbalancedBoundary);
        }
        if has_routes {
            body.slot_flags[slot] |= super::SLOT_FLAG_HAS_ROUTES;
        }
    }
    Ok(())
}
