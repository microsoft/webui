// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Versioned `WUP2` binary envelopes (`\x00WUSHL02` / `\x00WUSHD02`),
//! deterministic serialization, SHA-256 integrity verification, and strict
//! structural validation for opt-in route-split protocol sharding.

#[cfg(feature = "compiler-ir")]
use std::collections::HashMap;
use std::collections::HashSet;

use sha2::{Digest, Sha256};

use crate::compact::decode::{
    check_header_version, decode_protocol_sections, validate_cross_section_refs_with_bound,
};
#[cfg(feature = "compiler-ir")]
use crate::compact::encode::{encode_protocol_sections, lower_sharded_protocol};
use crate::compact::varint::{
    read_bytes, read_len_str, read_u32_vec, read_u8, read_varint, WupError,
};
#[cfg(feature = "compiler-ir")]
use crate::compact::varint::{write_bytes_with_len, write_section, write_u32_slice, write_varint};
#[cfg(feature = "compiler-ir")]
use crate::compact::SEC_SHELL_META;
use crate::compact::{
    CompactBodyBlock, CompactOp, CompactProtocol, ATTR_KIND_MASK, ATTR_KIND_TEMPLATE,
    PROTOCOL_SHARD_V2_MAGIC, PROTOCOL_SHELL_V2_MAGIC, PROTOCOL_SHELL_V2_VERSION,
    SLOT_FLAG_CONTAINS_BOUNDARY,
};
use crate::{ProtocolError, Result};

/// Current wire schema version for [`ProtocolShell`].
pub const PROTOCOL_SHARD_SCHEMA_VERSION: u32 = PROTOCOL_SHELL_V2_VERSION as u32;

/// Fixed 8-byte magic prefix for `shell.<64-hex>.bin` (`WUSHL02`).
pub const PROTOCOL_SHELL_MAGIC: [u8; 8] = PROTOCOL_SHELL_V2_MAGIC;

/// Fixed 8-byte magic prefix for `shard.<name>.<64-hex>.bin` (`WUSHD02`).
pub const PROTOCOL_SHARD_MAGIC: [u8; 8] = PROTOCOL_SHARD_V2_MAGIC;

/// Fragment record directly or transitively reaches `<if lazy>`.
pub const SHARD_FLAG_HAS_LAZY: u32 = 1 << 0;
/// Fragment record directly or transitively reaches `<outlet />`.
pub const SHARD_FLAG_HAS_OUTLET: u32 = 1 << 1;
/// Fragment record directly or transitively reaches a `<boundary>`.
pub const SHARD_FLAG_CONTAINS_BOUNDARY: u32 = 1 << 2;
/// Light-DOM component fragment directly hosts a root-level virtual `<for>`.
pub const SHARD_FLAG_ROOT_VIRTUAL_REPEAT: u32 = 1 << 3;
/// Fragment record can statically reach at least one `<route>`.
pub const SHARD_FLAG_REACHES_ROUTE: u32 = 1 << 4;
/// Fragment record directly contains a `<route>` operation.
pub const SHARD_FLAG_HAS_DIRECT_ROUTE: u32 = 1 << 5;
/// Bitmask of all recognized `ShardFragmentInfo.flags` bits.
pub const SHARD_FLAGS_KNOWN_MASK: u32 = SHARD_FLAG_HAS_LAZY
    | SHARD_FLAG_HAS_OUTLET
    | SHARD_FLAG_CONTAINS_BOUNDARY
    | SHARD_FLAG_ROOT_VIRTUAL_REPEAT
    | SHARD_FLAG_REACHES_ROUTE
    | SHARD_FLAG_HAS_DIRECT_ROUTE;

const SHELL_FLAG_HAS_VIRTUAL_REPEATS: u8 = 1 << 0;
const SHELL_FLAG_MISPLACED_STREAMING_ROOT: u8 = 1 << 1;
const SHELL_FLAGS_KNOWN_MASK: u8 =
    SHELL_FLAG_HAS_VIRTUAL_REPEATS | SHELL_FLAG_MISPLACED_STREAMING_ROOT;

/// Self-contained `WUSHD02` shard payload (`CompactShard`).
pub type ProtocolShard = crate::compact::shards::CompactShard;

/// Directed edge kind recorded in [`ShardFragmentInfo::edge_words`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ShardEdgeKind {
    Unspecified = 0,
    Component = 1,
    If = 2,
    LazyIf = 3,
    For = 4,
    Attribute = 5,
    Route = 6,
    Outlet = 7,
    BoundaryFallback = 8,
}

impl TryFrom<i32> for ShardEdgeKind {
    type Error = ();

    fn try_from(value: i32) -> std::result::Result<Self, ()> {
        match value {
            0 => Ok(Self::Unspecified),
            1 => Ok(Self::Component),
            2 => Ok(Self::If),
            3 => Ok(Self::LazyIf),
            4 => Ok(Self::For),
            5 => Ok(Self::Attribute),
            6 => Ok(Self::Route),
            7 => Ok(Self::Outlet),
            8 => Ok(Self::BoundaryFallback),
            _ => Err(()),
        }
    }
}

/// Precomputed streaming boundary hydration classification in [`ShardBoundaryInfo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ShardBoundaryClass {
    StaticScriptless = 0,
    StaticInteractive = 1,
    Conditional = 2,
}

impl TryFrom<i32> for ShardBoundaryClass {
    type Error = ();

    fn try_from(value: i32) -> std::result::Result<Self, ()> {
        match value {
            0 => Ok(Self::StaticScriptless),
            1 => Ok(Self::StaticInteractive),
            2 => Ok(Self::Conditional),
            _ => Err(()),
        }
    }
}

/// Descriptor for one independently loadable `WUSHD02` shard binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolShardDescriptor {
    pub shard_id: u32,
    pub name: String,
    pub href: String,
    pub content_hash: String,
    pub byte_length: u32,
    pub depends_on: Vec<u32>,
    pub record_count: u32,
}

/// Precomputed global streaming boundary summary stored in [`ProtocolShell`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShardBoundaryInfo {
    pub declaration_id: u32,
    pub record_slot: u32,
    pub owner_slot: u32,
    pub name: String,
    pub may_emit_link: bool,
    pub hydration_class: i32,
}

/// Global fragment directory entry stored in [`ProtocolShell`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShardFragmentInfo {
    pub fragment_id: String,
    pub owner_shard: u32,
    pub local_slot: u32,
    pub edge_words: Vec<u32>,
    pub flags: u32,
    pub fragment_count: u32,
}

/// Decoded `WUSHL02` global protocol shell containing the compact catalog,
/// shell-owned fragment [`CompactBodyBlock`] (inside `catalog.body`), global
/// routes (`catalog.routes`), global boundaries (`catalog.boundaries`), shard
/// descriptors, and the global fragment directory.
#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolShell {
    pub schema_version: u32,
    pub catalog: CompactProtocol,
    pub entry_id: String,
    pub shell_global_slots: Vec<u32>,
    pub directory: Vec<ShardFragmentInfo>,
    pub shards: Vec<ProtocolShardDescriptor>,
    pub boundaries: Vec<ShardBoundaryInfo>,
    pub has_virtual_repeats: bool,
    pub misplaced_streaming_root_openings: bool,
    /// Flat table of live-operand masks indexed by globally assigned server
    /// message slot (`bit i == 1` iff arg `i` is `Path`; `0` for static labels).
    pub message_masks: Box<[u16]>,
}

/// Compute `"sha256:<64-lowercase-hex>"` over `bytes`.
#[must_use]
pub fn sha256_prefixed(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    crate::build_hash::format_sha256(digest.as_slice())
}

/// Compute lowercase 64-char hex SHA-256 over `bytes` (for content-addressed filenames).
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let prefixed = sha256_prefixed(bytes);
    prefixed
        .strip_prefix("sha256:")
        .unwrap_or(prefixed.as_str())
        .to_owned()
}

/// Result of build-time sharded IR lowering.
#[cfg(feature = "compiler-ir")]
pub struct LoweredShardedIr {
    /// Shell [`CompactProtocol`] (global catalog + routes + boundaries + shell body).
    pub catalog: CompactProtocol,
    /// Global slot IDs corresponding to `catalog.body` local slots `0..N`.
    pub shell_global_slots: Vec<u32>,
    /// Per non-shell shard (`shard_id - 1`) `(global_slots, CompactBodyBlock)`.
    pub shard_bodies: Vec<(Vec<u32>, CompactBodyBlock)>,
    /// Maps `(global_slot, op_pos)` of every `Fragment::Route` to its root index in `catalog.routes`.
    pub route_idx_by_pos: HashMap<(usize, usize), u32>,
    /// Flat dense live-operand masks across shell + all shard bodies, indexed by server slot.
    pub message_masks: Box<[u16]>,
}

/// Lower a finalized monolithic [`crate::WebUIProtocol`] into a shell
/// [`CompactProtocol`] and per-shard [`CompactBodyBlock`]s preserving global
/// `FragId`, `CompId`, `Route`, and `Boundary` indices.
///
/// # Preconditions
/// `sorted_ids` must list every fragment ID in `ir.fragments` in the two-group
/// `WUSHL02` v6 layout: named roots (`ir.named_root_ids_with_entry(None)`)
/// strictly sorted in ascending lexicographic order in dense slots
/// `0..named_roots.len()`, followed by all remaining unnamed synthetic fragment
/// IDs strictly sorted in ascending lexicographic order.
#[cfg(feature = "compiler-ir")]
pub fn lower_sharded_ir(
    ir: &crate::WebUIProtocol,
    sorted_ids: &[String],
    owner_shard_id: &[u32],
    shard_count: usize,
) -> Result<LoweredShardedIr> {
    lower_sharded_ir_with_entry(ir, sorted_ids, owner_shard_id, shard_count, None)
}

/// Optional inputs for [`lower_sharded_ir_with_overrides`].
#[cfg(feature = "compiler-ir")]
#[derive(Debug, Default, Clone, Copy)]
pub struct ShardedLowerOptions<'a> {
    /// Entry fragment ID that must remain in `SEC_NAMED_ROOTS` even when
    /// targeted by an incoming edge.
    pub entry_id: Option<&'a str>,
    /// Optional per-slot [`crate::FragmentList`] overrides (for example
    /// shard-coalesced `Raw` lists) substituted without cloning the protocol.
    pub fragment_overrides: Option<&'a HashMap<String, crate::FragmentList>>,
}

/// Like [`lower_sharded_ir`], additionally ensuring `entry_id` is retained in
/// `SEC_NAMED_ROOTS` even if it has an incoming fragment edge.
///
/// # Preconditions
/// `sorted_ids` must place `ir.named_root_ids_with_entry(entry_id)` first in
/// strictly ascending lexicographic order (`0..named_roots.len()`), followed by
/// all remaining unnamed synthetic fragment IDs in strictly ascending order.
#[cfg(feature = "compiler-ir")]
pub fn lower_sharded_ir_with_entry(
    ir: &crate::WebUIProtocol,
    sorted_ids: &[String],
    owner_shard_id: &[u32],
    shard_count: usize,
    entry_id: Option<&str>,
) -> Result<LoweredShardedIr> {
    lower_sharded_ir_with_overrides(
        ir,
        sorted_ids,
        owner_shard_id,
        shard_count,
        ShardedLowerOptions {
            entry_id,
            fragment_overrides: None,
        },
    )
}

/// Like [`lower_sharded_ir_with_entry`], accepting [`ShardedLowerOptions`] to
/// supply an explicit `entry_id` and/or per-slot [`crate::FragmentList`]
/// overrides without cloning `ir`.
#[cfg(feature = "compiler-ir")]
pub fn lower_sharded_ir_with_overrides(
    ir: &crate::WebUIProtocol,
    sorted_ids: &[String],
    owner_shard_id: &[u32],
    shard_count: usize,
    options: ShardedLowerOptions<'_>,
) -> Result<LoweredShardedIr> {
    validate_sorted_ids_layout(ir, sorted_ids, options.entry_id)?;
    let lowered = lower_sharded_protocol(
        ir,
        sorted_ids,
        owner_shard_id,
        shard_count,
        (options.entry_id, options.fragment_overrides),
    )
    .map_err(|e| shard_validation_error(format!("WUSHL02 lower error: {e}")))?;
    let message_masks = CompactBodyBlock::message_masks_from_bodies(
        std::iter::once(&lowered.catalog.body)
            .chain(lowered.shard_bodies.iter().map(|(_, body)| body)),
    )?;
    Ok(LoweredShardedIr {
        catalog: lowered.catalog,
        shell_global_slots: lowered.shell_global_slots,
        shard_bodies: lowered.shard_bodies,
        route_idx_by_pos: lowered.route_idx_by_pos,
        message_masks,
    })
}

#[cfg(feature = "compiler-ir")]
fn validate_sorted_ids_layout(
    ir: &crate::WebUIProtocol,
    sorted_ids: &[String],
    entry_id: Option<&str>,
) -> Result<()> {
    let named_set = ir.named_root_ids_with_entry(entry_id);
    if sorted_ids.len() != ir.fragments.len() {
        return Err(shard_validation_error(format!(
            "sorted_ids length {} does not match protocol fragment count {}; pass named roots first then unnamed slots",
            sorted_ids.len(),
            ir.fragments.len()
        )));
    }
    let named_count = named_set.len();
    for (idx, id) in sorted_ids.iter().enumerate() {
        if !ir.fragments.contains_key(id.as_str()) {
            return Err(shard_validation_error(format!(
                "sorted_ids[{idx}] (`{id}`) does not exist in protocol fragments"
            )));
        }
        let is_named = named_set.contains(id.as_str());
        if idx < named_count {
            if !is_named {
                return Err(shard_validation_error(format!(
                    "sorted_ids[{idx}] (`{id}`) is unnamed, but slots 0..{named_count} must contain only named roots sorted ascending before unnamed slots"
                )));
            }
            if idx > 0 && sorted_ids[idx - 1].as_str() >= id.as_str() {
                return Err(shard_validation_error(format!(
                    "sorted_ids named roots must be strictly ascending (`{}` >= `{id}` at slot {idx})",
                    sorted_ids[idx - 1]
                )));
            }
        } else {
            if is_named {
                return Err(shard_validation_error(format!(
                    "sorted_ids[{idx}] (`{id}`) is a named root, but all named roots must appear in dense slots 0..{named_count}"
                )));
            }
            if idx > named_count && sorted_ids[idx - 1].as_str() >= id.as_str() {
                return Err(shard_validation_error(format!(
                    "sorted_ids unnamed slots must be strictly ascending (`{}` >= `{id}` at slot {idx})",
                    sorted_ids[idx - 1]
                )));
            }
        }
    }
    Ok(())
}

/// Encode a [`ProtocolShell`] deterministically with [`PROTOCOL_SHELL_MAGIC`].
#[cfg(feature = "compiler-ir")]
pub fn encode_protocol_shell_deterministic(shell: &ProtocolShell) -> Result<Vec<u8>> {
    validate_protocol_shell(shell)?;
    encode_shell_v2(shell).map_err(|e| shard_validation_error(format!("WUSHL02 encode error: {e}")))
}

/// Measure deterministic `WUP2` catalog section size (excluding `SEC_SHELL_META`)
/// and shell body block size for build-time budget reporting.
#[cfg(feature = "compiler-ir")]
pub fn measure_shell_section_bytes(shell: &ProtocolShell) -> Result<(usize, usize)> {
    let mut body_buf = Vec::new();
    crate::compact::encode::encode_body_block(&shell.catalog.body, &mut body_buf)
        .map_err(|e| shard_validation_error(format!("WUSHL02 measure error: {e}")))?;
    let mut sections_buf = Vec::new();
    encode_protocol_sections(&shell.catalog, &mut sections_buf)
        .map_err(|e| shard_validation_error(format!("WUSHL02 measure error: {e}")))?;
    let bodies_bytes = body_buf.len();
    let catalog_bytes = sections_buf.len().saturating_sub(bodies_bytes);
    Ok((catalog_bytes, bodies_bytes))
}

#[cfg(feature = "compiler-ir")]
fn encode_shell_v2(shell: &ProtocolShell) -> std::result::Result<Vec<u8>, WupError> {
    let mut buf = Vec::with_capacity(
        shell.catalog.body.strings.blob_len() + shell.catalog.body.ops.len() * 4 + 1024,
    );
    buf.extend_from_slice(&PROTOCOL_SHELL_MAGIC);
    buf.extend_from_slice(&PROTOCOL_SHELL_V2_VERSION.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());

    encode_protocol_sections(&shell.catalog, &mut buf)?;
    write_section(SEC_SHELL_META, &mut buf, |out| {
        encode_shell_meta(shell, out)
    })?;
    Ok(buf)
}

#[cfg(feature = "compiler-ir")]
fn encode_shell_meta(
    shell: &ProtocolShell,
    out: &mut Vec<u8>,
) -> std::result::Result<(), WupError> {
    let mut sflags = 0u8;
    if shell.has_virtual_repeats {
        sflags |= SHELL_FLAG_HAS_VIRTUAL_REPEATS;
    }
    if shell.misplaced_streaming_root_openings {
        sflags |= SHELL_FLAG_MISPLACED_STREAMING_ROOT;
    }
    out.push(sflags);

    let entry_slot = shell
        .catalog
        .named_root_exact(&shell.entry_id)
        .ok_or(WupError::InvalidStructure)?;
    write_varint(entry_slot.0, out);

    let shard_len = u32::try_from(shell.shards.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(shard_len, out);
    for desc in &shell.shards {
        write_bytes_with_len(desc.name.as_bytes(), out)?;
        write_bytes_with_len(desc.href.as_bytes(), out)?;
        write_bytes_with_len(desc.content_hash.as_bytes(), out)?;
        write_varint(desc.byte_length, out);
        write_varint(desc.record_count, out);
        let dep_n = u32::try_from(desc.depends_on.len()).map_err(|_| WupError::VarintOverflow)?;
        write_varint(dep_n, out);
        write_u32_slice(&desc.depends_on, out);
    }

    encode_directory_meta(&shell.directory, out)?;

    let b_len = u32::try_from(shell.boundaries.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(b_len, out);
    for b in &shell.boundaries {
        write_varint(b.declaration_id, out);
        write_varint(b.record_slot, out);
        write_varint(b.owner_slot, out);
        write_bytes_with_len(b.name.as_bytes(), out)?;
        let cls = u8::try_from(b.hydration_class).map_err(|_| WupError::InvalidFlag)?;
        out.push((cls & 0x03) | if b.may_emit_link { 0x04 } else { 0 });
    }

    let mask_len =
        u32::try_from(shell.message_masks.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(mask_len, out);
    for &mask in &shell.message_masks {
        write_varint(u32::from(mask), out);
    }
    Ok(())
}

const EDGE_KIND_BITS: u32 = 3;
const EDGE_KIND_MASK: u32 = (1 << EDGE_KIND_BITS) - 1;
/// Maximum `ShardEdgeKind` discriminant representable in the 3-bit `(kind - 1)` wire slot.
const MAX_PACKED_EDGE_KIND: u32 = 1 << EDGE_KIND_BITS;

const _: () = assert!(
    ShardEdgeKind::BoundaryFallback as u32 <= MAX_PACKED_EDGE_KIND,
    "ShardEdgeKind discriminant exceeds 3-bit SEC_SHELL_META edge_kind encoding"
);

#[cfg(feature = "compiler-ir")]
fn encode_directory_meta(
    directory: &[ShardFragmentInfo],
    out: &mut Vec<u8>,
) -> std::result::Result<(), WupError> {
    let dir_len = u32::try_from(directory.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(dir_len, out);
    for info in directory {
        write_varint(info.owner_shard, out);
    }
    for info in directory {
        let flags = u8::try_from(info.flags).map_err(|_| WupError::InvalidFlag)?;
        out.push(flags);
    }
    for info in directory {
        write_varint(info.fragment_count, out);
    }
    for info in directory {
        if !info.edge_words.len().is_multiple_of(3) {
            return Err(WupError::InvalidStructure);
        }
        let edge_count =
            u32::try_from(info.edge_words.len() / 3).map_err(|_| WupError::VarintOverflow)?;
        write_varint(edge_count, out);
    }
    for info in directory {
        let mut prev_pos = 0u32;
        for chunk in info.edge_words.as_chunks::<3>().0 {
            let pos = chunk[0];
            let kind = chunk[1];
            let operand = chunk[2];
            if kind == 0 || kind > MAX_PACKED_EDGE_KIND || pos < prev_pos {
                return Err(WupError::InvalidStructure);
            }
            let delta = pos - prev_pos;
            prev_pos = pos;
            let packed = delta
                .checked_mul(MAX_PACKED_EDGE_KIND)
                .map(|shifted| shifted | (kind - 1))
                .ok_or(WupError::VarintOverflow)?;
            write_varint(packed, out);
            if kind != ShardEdgeKind::Outlet as u32 {
                write_varint(operand, out);
            }
        }
    }
    Ok(())
}

struct ShellMetaFields {
    schema_version: u32,
    entry_id: String,
    shell_global_slots: Vec<u32>,
    shards: Vec<ProtocolShardDescriptor>,
    directory: Vec<ShardFragmentInfo>,
    boundaries: Vec<ShardBoundaryInfo>,
    has_virtual_repeats: bool,
    misplaced_streaming_root_openings: bool,
    message_masks: Box<[u16]>,
}

fn decode_shell_meta(
    input: &mut &[u8],
    catalog: &CompactProtocol,
) -> std::result::Result<ShellMetaFields, WupError> {
    let sflags = read_u8(input)?;
    if (sflags & !SHELL_FLAGS_KNOWN_MASK) != 0 {
        return Err(WupError::InvalidFlag);
    }
    let entry_slot = read_varint(input)?;

    let shard_len = read_varint(input)? as usize;
    if shard_len.saturating_mul(6) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut shards = Vec::with_capacity(shard_len);
    for idx in 0..shard_len {
        let shard_id = u32::try_from(idx + 1).map_err(|_| WupError::VarintOverflow)?;
        let name = read_len_str(input)?.to_owned();
        let href = read_len_str(input)?.to_owned();
        let content_hash = read_len_str(input)?.to_owned();
        let byte_length = read_varint(input)?;
        let record_count = read_varint(input)?;
        let dep_n = read_varint(input)? as usize;
        let depends_on = read_u32_vec(input, dep_n)?;
        shards.push(ProtocolShardDescriptor {
            shard_id,
            name,
            href,
            content_hash,
            byte_length,
            depends_on,
            record_count,
        });
    }

    let (directory, shell_global_slots) = decode_directory_meta(input, catalog, shard_len)?;
    let entry_info = directory
        .get(entry_slot as usize)
        .ok_or(WupError::OutOfBoundsId)?;
    if entry_info.fragment_id.is_empty() {
        return Err(WupError::InvalidStructure);
    }
    let entry_id = entry_info.fragment_id.clone();

    let b_len = read_varint(input)? as usize;
    if b_len.saturating_mul(5) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut boundaries = Vec::with_capacity(b_len);
    for _ in 0..b_len {
        let declaration_id = read_varint(input)?;
        let record_slot = read_varint(input)?;
        let owner_slot = read_varint(input)?;
        let name = read_len_str(input)?.to_owned();
        let bflags = read_u8(input)?;
        if (bflags & !0x07) != 0 {
            return Err(WupError::InvalidFlag);
        }
        boundaries.push(ShardBoundaryInfo {
            declaration_id,
            record_slot,
            owner_slot,
            name,
            may_emit_link: (bflags & 0x04) != 0,
            hydration_class: i32::from(bflags & 0x03),
        });
    }

    let mask_len = read_varint(input)? as usize;
    if mask_len > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut message_masks = Vec::with_capacity(mask_len);
    for _ in 0..mask_len {
        let raw = read_varint(input)?;
        let mask = u16::try_from(raw).map_err(|_| WupError::VarintOverflow)?;
        message_masks.push(mask);
    }

    Ok(ShellMetaFields {
        schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
        entry_id,
        shell_global_slots,
        shards,
        directory,
        boundaries,
        has_virtual_repeats: (sflags & SHELL_FLAG_HAS_VIRTUAL_REPEATS) != 0,
        misplaced_streaming_root_openings: (sflags & SHELL_FLAG_MISPLACED_STREAMING_ROOT) != 0,
        message_masks: message_masks.into_boxed_slice(),
    })
}

fn decode_directory_meta(
    input: &mut &[u8],
    catalog: &CompactProtocol,
    shard_len: usize,
) -> std::result::Result<(Vec<ShardFragmentInfo>, Vec<u32>), WupError> {
    let dir_len = read_varint(input)? as usize;
    // Each directory slot encodes at least 1 byte each for owner, flags, fragment_count, edge_count.
    if dir_len.saturating_mul(4) > input.len()
        || dir_len > (isize::MAX as usize) / size_of::<ShardFragmentInfo>()
    {
        return Err(WupError::UnexpectedEof);
    }
    let max_shard_id = u32::try_from(shard_len).map_err(|_| WupError::VarintOverflow)?;
    let mut next_local = vec![0u32; shard_len + 1];
    let mut shell_global_slots = Vec::new();
    let mut directory = Vec::with_capacity(dir_len);

    for slot in 0..dir_len {
        let owner = read_varint(input)?;
        if owner > max_shard_id {
            return Err(WupError::OutOfBoundsId);
        }
        let local_slot = next_local[owner as usize];
        next_local[owner as usize] = local_slot.checked_add(1).ok_or(WupError::VarintOverflow)?;
        if owner == 0 {
            shell_global_slots.push(u32::try_from(slot).map_err(|_| WupError::VarintOverflow)?);
        }
        directory.push(ShardFragmentInfo {
            fragment_id: String::new(),
            owner_shard: owner,
            local_slot,
            edge_words: Vec::new(),
            flags: 0,
            fragment_count: 0,
        });
    }

    let flags_bytes = read_bytes(input, dir_len)?;
    for (info, &flag) in directory.iter_mut().zip(flags_bytes) {
        info.flags = u32::from(flag);
    }
    for info in &mut directory {
        info.fragment_count = read_varint(input)?;
    }
    let edge_counts = read_u32_vec(input, dir_len)?;
    for (info, edge_count) in directory.iter_mut().zip(edge_counts) {
        info.edge_words = decode_packed_edges(input, edge_count as usize)?;
    }

    if catalog.named_roots.len() > dir_len {
        return Err(WupError::OutOfBoundsId);
    }
    for (idx, &(name_id, slot)) in catalog.named_roots.iter().enumerate() {
        let name = catalog.str(name_id);
        if name.is_empty() || slot.0 as usize != idx {
            return Err(WupError::InvalidStructure);
        }
        directory[idx].fragment_id = name.to_owned();
    }

    Ok((directory, shell_global_slots))
}

fn decode_packed_edges(
    input: &mut &[u8],
    edge_count: usize,
) -> std::result::Result<Vec<u32>, WupError> {
    if edge_count == 0 {
        return Ok(Vec::new());
    }
    if edge_count > input.len() || edge_count > (isize::MAX as usize) / (3 * size_of::<u32>()) {
        return Err(WupError::UnexpectedEof);
    }
    let mut edge_words = Vec::with_capacity(edge_count * 3);
    let mut prev_pos = 0u32;
    for _ in 0..edge_count {
        let packed = read_varint(input)?;
        let kind = (packed & EDGE_KIND_MASK) + 1;
        let pos = prev_pos
            .checked_add(packed >> EDGE_KIND_BITS)
            .ok_or(WupError::VarintOverflow)?;
        prev_pos = pos;
        let operand = if kind == ShardEdgeKind::Outlet as u32 {
            0
        } else {
            read_varint(input)?
        };
        edge_words.push(pos);
        edge_words.push(kind);
        edge_words.push(operand);
    }
    Ok(edge_words)
}

/// Decode and strictly validate a `WUSHL02` [`ProtocolShell`] binary.
pub fn decode_protocol_shell(bytes: &[u8]) -> Result<ProtocolShell> {
    let cursor = check_header_version(bytes, &PROTOCOL_SHELL_MAGIC, PROTOCOL_SHELL_V2_VERSION)?;
    let decode_error = |e| shard_validation_error(format!("ProtocolShell decode error: {e}"));
    let (mut catalog, meta) = decode_protocol_sections(cursor, true).map_err(decode_error)?;
    let mut payload = meta.ok_or_else(|| {
        shard_validation_error("ProtocolShell is missing SEC_SHELL_META section".to_string())
    })?;
    let meta = decode_shell_meta(&mut payload, &catalog).map_err(decode_error)?;
    if !payload.is_empty() {
        return Err(decode_error(WupError::TrailingBytes));
    }
    validate_cross_section_refs_with_bound(&mut catalog, meta.directory.len(), true)
        .map_err(decode_error)?;

    let shell = ProtocolShell {
        schema_version: meta.schema_version,
        catalog,
        entry_id: meta.entry_id,
        shell_global_slots: meta.shell_global_slots,
        directory: meta.directory,
        shards: meta.shards,
        boundaries: meta.boundaries,
        has_virtual_repeats: meta.has_virtual_repeats,
        misplaced_streaming_root_openings: meta.misplaced_streaming_root_openings,
        message_masks: meta.message_masks,
    };
    validate_protocol_shell(&shell)?;
    Ok(shell)
}

/// Encode a [`ProtocolShard`] deterministically with [`PROTOCOL_SHARD_MAGIC`].
#[cfg(feature = "compiler-ir")]
pub fn encode_protocol_shard_deterministic(shard: &ProtocolShard) -> Result<Vec<u8>> {
    validate_shard_header(shard)?;
    shard.to_bytes()
}

/// Borrowed metadata for one global fragment slot during zero-copy shard validation.
pub struct BorrowedShardFragmentInfo<'a> {
    /// Global fragment record ID.
    pub fragment_id: &'a str,
    /// Owning shard ID (`0` = shell, `1..=N` = loadable shard).
    pub owner_shard: u32,
    /// Dense 0-based slot inside the owning shard's body block.
    pub local_slot: u32,
    /// Packed `(pos, edge_kind, operand)` triples.
    pub edge_words: &'a [u32],
    /// Precomputed `SHARD_FLAG_*` bitmask.
    pub flags: u32,
    /// Expected number of `CompactOp`s in the fragment body.
    pub fragment_count: u32,
}

/// Borrowed global shard directory view avoiding O(all-fragments) cloning and
/// `HashMap` allocation on every `load_shard()` call.
pub trait ShardDirectoryView {
    /// Total number of global fragment slots in the shell directory.
    fn len(&self) -> usize;
    /// Whether the directory has zero entries.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Look up the dense global slot for `id`.
    fn slot_by_id(&self, id: &str) -> Option<u32>;
    /// Borrow metadata for global `slot`.
    fn fragment_info(&self, slot: u32) -> Option<BorrowedShardFragmentInfo<'_>>;
    /// Borrow the shell's flat table of live-operand masks indexed by global server message slot.
    fn message_masks(&self) -> &[u16];
}

struct SliceDirectoryView<'a> {
    catalog: &'a CompactProtocol,
    directory: &'a [ShardFragmentInfo],
    message_masks: &'a [u16],
}

impl ShardDirectoryView for SliceDirectoryView<'_> {
    fn len(&self) -> usize {
        self.directory.len()
    }

    fn slot_by_id(&self, id: &str) -> Option<u32> {
        // Externally addressable roots live in sorted `catalog.named_roots`.
        self.catalog.named_root_exact(id).map(|slot| slot.0)
    }

    fn fragment_info(&self, slot: u32) -> Option<BorrowedShardFragmentInfo<'_>> {
        let info = self.directory.get(usize::try_from(slot).ok()?)?;
        Some(BorrowedShardFragmentInfo {
            fragment_id: info.fragment_id.as_str(),
            owner_shard: info.owner_shard,
            local_slot: info.local_slot,
            edge_words: &info.edge_words,
            flags: info.flags,
            fragment_count: info.fragment_count,
        })
    }

    fn message_masks(&self) -> &[u16] {
        self.message_masks
    }
}

/// Decode, verify SHA-256 + byte length, and strictly validate a [`ProtocolShard`]
/// against the shell's build identity, descriptor, directory, catalog bounds,
/// and global message live-operand masks.
pub fn decode_protocol_shard(
    bytes: &[u8],
    shell: &ProtocolShell,
    descriptor: &ProtocolShardDescriptor,
) -> Result<ProtocolShard> {
    let view = SliceDirectoryView {
        catalog: &shell.catalog,
        directory: &shell.directory,
        message_masks: &shell.message_masks,
    };
    decode_protocol_shard_with_view(
        bytes,
        &shell.catalog.build_id,
        descriptor,
        &view,
        &shell.catalog,
    )
}

/// Decode, verify SHA-256 + byte length, and strictly validate a [`ProtocolShard`]
/// using a borrowed [`ShardDirectoryView`] without cloning the global directory.
pub fn decode_protocol_shard_with_view<D: ShardDirectoryView>(
    bytes: &[u8],
    expected_build_id: &str,
    descriptor: &ProtocolShardDescriptor,
    directory: &D,
    catalog: &CompactProtocol,
) -> Result<ProtocolShard> {
    verify_shard_integrity(bytes, descriptor)?;
    let shard = ProtocolShard::from_bytes(bytes)?;
    validate_protocol_shard_with_view(&shard, expected_build_id, descriptor, directory, catalog)?;
    Ok(shard)
}

/// Verify byte length and exact SHA-256 digest of a raw shard binary against its
/// descriptor before decoding.
pub fn verify_shard_integrity(bytes: &[u8], descriptor: &ProtocolShardDescriptor) -> Result<()> {
    let expected_len = usize::try_from(descriptor.byte_length).unwrap_or(usize::MAX);
    if bytes.len() != expected_len {
        return Err(shard_validation_error(format!(
            "shard {} (`{}`) byte length mismatch: expected {} bytes, got {}",
            descriptor.shard_id,
            descriptor.name,
            descriptor.byte_length,
            bytes.len()
        )));
    }
    let actual_hash = sha256_prefixed(bytes);
    if actual_hash != descriptor.content_hash {
        return Err(shard_validation_error(format!(
            "shard {} (`{}`) digest mismatch: expected {}, got {actual_hash}",
            descriptor.shard_id, descriptor.name, descriptor.content_hash
        )));
    }
    Ok(())
}

/// Validate all structural invariants of a [`ProtocolShell`].
pub fn validate_protocol_shell(shell: &ProtocolShell) -> Result<()> {
    if shell.schema_version != PROTOCOL_SHARD_SCHEMA_VERSION {
        return Err(shard_validation_error(format!(
            "unsupported ProtocolShell schema_version {} (expected {PROTOCOL_SHARD_SCHEMA_VERSION})",
            shell.schema_version
        )));
    }
    if shell.catalog.build_id.is_empty() {
        return Err(shard_validation_error(
            "ProtocolShell catalog.build_id must be non-empty".to_string(),
        ));
    }
    if shell.entry_id.is_empty() {
        return Err(shard_validation_error(
            "ProtocolShell entry_id must be non-empty".to_string(),
        ));
    }

    validate_descriptors(&shell.shards)?;
    let max_shard_id = u32::try_from(shell.shards.len()).unwrap_or(u32::MAX);
    validate_directory(&shell.directory, &shell.catalog, max_shard_id)?;
    let shell_view = SliceDirectoryView {
        catalog: &shell.catalog,
        directory: &shell.directory,
        message_masks: &shell.message_masks,
    };
    if shell_view.slot_by_id(&shell.entry_id).is_none() {
        return Err(shard_validation_error(format!(
            "ProtocolShell entry_id `{}` is absent from named_roots",
            shell.entry_id
        )));
    }
    validate_boundaries(&shell.boundaries, shell.directory.len(), &shell.catalog)?;
    validate_shard_record_counts(&shell.directory, &shell.shards)?;

    let expected_shell_records = shell
        .directory
        .iter()
        .filter(|info| info.owner_shard == 0)
        .count();
    if shell.shell_global_slots.len() != expected_shell_records
        || shell.catalog.body.slot_count() != expected_shell_records
    {
        return Err(shard_validation_error(format!(
            "ProtocolShell shell_bodies count {} (global_slots {}) does not match directory shell record count {expected_shell_records}",
            shell.catalog.body.slot_count(),
            shell.shell_global_slots.len(),
        )));
    }
    validate_body_block_against_directory(
        0,
        &shell.shell_global_slots,
        &shell.catalog.body,
        &shell_view,
        &shell.catalog,
    )
}

fn validate_descriptors(shards: &[ProtocolShardDescriptor]) -> Result<()> {
    let mut seen_names = HashSet::with_capacity(shards.len());
    for (idx, desc) in shards.iter().enumerate() {
        let expected_id = u32::try_from(idx + 1)
            .map_err(|_| shard_validation_error("shard count exceeds u32".to_string()))?;
        if desc.shard_id != expected_id {
            return Err(shard_validation_error(format!(
                "shard descriptor at index {idx} has shard_id {}, expected dense {expected_id}",
                desc.shard_id
            )));
        }
        if desc.name.is_empty() || !seen_names.insert(desc.name.as_str()) {
            return Err(shard_validation_error(format!(
                "invalid or duplicate shard name `{}`",
                desc.name
            )));
        }
        if desc.href.is_empty() || desc.href.starts_with('/') || desc.href.contains("..") {
            return Err(shard_validation_error(format!(
                "invalid relative shard href `{}`",
                desc.href
            )));
        }
        if !desc.content_hash.starts_with("sha256:") || desc.content_hash.len() != 71 {
            return Err(shard_validation_error(format!(
                "invalid shard content_hash `{}`",
                desc.content_hash
            )));
        }
        if desc.byte_length == 0 || desc.record_count == 0 {
            return Err(shard_validation_error(format!(
                "shard {} (`{}`) must have non-zero byte_length and record_count",
                desc.shard_id, desc.name
            )));
        }
        let mut prev_dep = 0u32;
        for &dep in &desc.depends_on {
            if dep == 0 || dep >= desc.shard_id || dep <= prev_dep {
                return Err(shard_validation_error(format!(
                    "shard {} (`{}`) has invalid or non-topological dependency {dep}",
                    desc.shard_id, desc.name
                )));
            }
            prev_dep = dep;
        }
    }
    Ok(())
}

fn validate_directory(
    directory: &[ShardFragmentInfo],
    catalog: &CompactProtocol,
    max_shard_id: u32,
) -> Result<()> {
    let dir_len = directory.len();
    let route_count = catalog.routes.len();
    u32::try_from(dir_len)
        .map_err(|_| shard_validation_error("directory exceeds u32 slots".to_string()))?;
    let mut next_local_slot = vec![0u32; usize::try_from(max_shard_id).unwrap_or(0) + 1];

    for (idx, info) in directory.iter().enumerate() {
        if info.owner_shard > max_shard_id {
            return Err(shard_validation_error(format!(
                "directory slot {idx} (`{}`) references unknown owner_shard {}",
                slot_label(idx, &info.fragment_id),
                info.owner_shard
            )));
        }
        let owner_idx = usize::try_from(info.owner_shard).unwrap_or(usize::MAX);
        if info.local_slot != next_local_slot[owner_idx] {
            return Err(shard_validation_error(format!(
                "directory slot {idx} (`{}`) has local_slot {}, expected dense {}",
                slot_label(idx, &info.fragment_id),
                info.local_slot,
                next_local_slot[owner_idx]
            )));
        }
        next_local_slot[owner_idx] = next_local_slot[owner_idx]
            .checked_add(1)
            .ok_or_else(|| shard_validation_error("local_slot overflow".to_string()))?;

        if info.flags & !SHARD_FLAGS_KNOWN_MASK != 0 {
            return Err(shard_validation_error(format!(
                "directory slot {idx} (`{}`) has unknown flags 0x{:x}",
                slot_label(idx, &info.fragment_id),
                info.flags
            )));
        }
        validate_edge_words(idx, info, dir_len, route_count)?;
    }

    if catalog.named_roots.len() > dir_len {
        return Err(shard_validation_error(
            "named_roots count exceeds directory length".to_string(),
        ));
    }
    let mut prev_name: Option<&str> = None;
    for (idx, &(name_id, slot)) in catalog.named_roots.iter().enumerate() {
        let name = catalog.str(name_id);
        let valid = catalog.body.strings.contains(name_id)
            && !name.is_empty()
            && slot.0 as usize == idx
            && prev_name.is_none_or(|prev| prev < name)
            && directory[idx].fragment_id == name;
        prev_name = Some(name);
        if !valid {
            return Err(shard_validation_error(format!(
                "invalid named root `{name}` (slot {}) at directory slot {idx}: WUSHL02 v6 requires valid non-empty pooled IDs sorted strictly ascending in dense slots 0..{} before unnamed slots and matching directory[{idx}].fragment_id (`{}`)",
                slot.0,
                catalog.named_roots.len(),
                directory[idx].fragment_id
            )));
        }
    }
    for (idx, info) in directory.iter().enumerate().skip(catalog.named_roots.len()) {
        if !info.fragment_id.is_empty() {
            return Err(shard_validation_error(format!(
                "unnamed directory slot {idx} has unexpected fragment_id `{}`",
                info.fragment_id
            )));
        }
    }
    Ok(())
}

fn validate_edge_words(
    slot: usize,
    info: &ShardFragmentInfo,
    dir_len: usize,
    route_count: usize,
) -> Result<()> {
    if !info.edge_words.len().is_multiple_of(3) {
        return Err(shard_validation_error(format!(
            "directory `{}` edge_words length {} is not a multiple of 3",
            slot_label(slot, &info.fragment_id),
            info.edge_words.len()
        )));
    }
    let mut prev_pos: Option<u32> = None;
    for chunk in info.edge_words.as_chunks::<3>().0 {
        let pos = chunk[0];
        let kind_raw = i32::try_from(chunk[1]).unwrap_or(-1);
        let operand = chunk[2];
        if pos >= info.fragment_count {
            return Err(shard_validation_error(format!(
                "directory `{}` edge position {pos} >= fragment_count {}",
                slot_label(slot, &info.fragment_id),
                info.fragment_count
            )));
        }
        if let Some(prev) = prev_pos {
            if pos < prev {
                return Err(shard_validation_error(format!(
                    "directory `{}` edge positions are not non-decreasing ({pos} < {prev})",
                    slot_label(slot, &info.fragment_id)
                )));
            }
        }
        prev_pos = Some(pos);
        let kind = ShardEdgeKind::try_from(kind_raw).map_err(|_| {
            shard_validation_error(format!(
                "directory `{}` has unknown edge kind {kind_raw}",
                slot_label(slot, &info.fragment_id)
            ))
        })?;
        match kind {
            ShardEdgeKind::Unspecified => {
                return Err(shard_validation_error(format!(
                    "directory `{}` has SHARD_EDGE_UNSPECIFIED",
                    slot_label(slot, &info.fragment_id)
                )));
            }
            ShardEdgeKind::Component
            | ShardEdgeKind::If
            | ShardEdgeKind::LazyIf
            | ShardEdgeKind::For
            | ShardEdgeKind::Attribute
            | ShardEdgeKind::BoundaryFallback => {
                if usize::try_from(operand).unwrap_or(usize::MAX) >= dir_len {
                    return Err(shard_validation_error(format!(
                        "directory `{}` edge target slot {operand} out of range (dir_len={dir_len})",
                        slot_label(slot, &info.fragment_id)
                    )));
                }
            }
            ShardEdgeKind::Route => {
                if usize::try_from(operand).unwrap_or(usize::MAX) >= route_count {
                    return Err(shard_validation_error(format!(
                        "directory `{}` route index {operand} out of range (routes={route_count})",
                        slot_label(slot, &info.fragment_id)
                    )));
                }
            }
            ShardEdgeKind::Outlet => {
                if operand != 0 {
                    return Err(shard_validation_error(format!(
                        "directory `{}` outlet edge operand must be 0, got {operand}",
                        slot_label(slot, &info.fragment_id)
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate_boundaries(
    boundaries: &[ShardBoundaryInfo],
    dir_len: usize,
    catalog: &CompactProtocol,
) -> Result<()> {
    let mut seen_ids = HashSet::with_capacity(boundaries.len().max(catalog.boundaries.len()));
    for cat_boundary in &catalog.boundaries {
        if !seen_ids.insert(cat_boundary.declaration_id) {
            return Err(shard_validation_error(format!(
                "duplicate catalog boundary declaration_id {}",
                cat_boundary.declaration_id
            )));
        }
    }
    seen_ids.clear();

    let mut seen_owner_names = HashSet::with_capacity(boundaries.len());
    for (idx, info) in boundaries.iter().enumerate() {
        if !seen_ids.insert(info.declaration_id) {
            return Err(shard_validation_error(format!(
                "duplicate boundary declaration_id {}",
                info.declaration_id
            )));
        }
        let owner_idx = usize::try_from(info.owner_slot).unwrap_or(usize::MAX);
        if usize::try_from(info.record_slot).unwrap_or(usize::MAX) >= dir_len
            || owner_idx >= dir_len
        {
            return Err(shard_validation_error(format!(
                "boundary declaration {} slot out of range",
                info.declaration_id
            )));
        }
        let Some(&(owner_name_id, _)) = catalog.named_roots.get(owner_idx) else {
            return Err(shard_validation_error(format!(
                "boundary declaration {} owner_slot {} must reference a named root (named_roots={})",
                info.declaration_id,
                info.owner_slot,
                catalog.named_roots.len()
            )));
        };
        let cat_boundary = catalog
            .boundaries
            .get(idx)
            .filter(|b| b.declaration_id == info.declaration_id)
            .or_else(|| {
                catalog
                    .boundaries
                    .iter()
                    .find(|b| b.declaration_id == info.declaration_id)
            })
            .ok_or_else(|| {
                shard_validation_error(format!(
                    "boundary declaration {} is missing from shell catalog boundaries",
                    info.declaration_id
                ))
            })?;
        if cat_boundary.owner_frag.0 != info.owner_slot
            || catalog.str(cat_boundary.owner_name) != catalog.str(owner_name_id)
            || catalog.str(cat_boundary.name) != info.name
        {
            return Err(shard_validation_error(format!(
                "boundary declaration {} summary (owner_slot={}, name=`{}`) mismatches catalog boundary (owner_frag={}, owner_name=`{}`, name=`{}`)",
                info.declaration_id,
                info.owner_slot,
                info.name,
                cat_boundary.owner_frag.0,
                catalog.str(cat_boundary.owner_name),
                catalog.str(cat_boundary.name)
            )));
        }
        if info.name.trim().is_empty() || !seen_owner_names.insert((info.owner_slot, &info.name)) {
            return Err(shard_validation_error(format!(
                "invalid or duplicate boundary name `{}` for owner slot {}",
                info.name, info.owner_slot
            )));
        }
        match ShardBoundaryClass::try_from(info.hydration_class) {
            Ok(
                ShardBoundaryClass::StaticScriptless
                | ShardBoundaryClass::StaticInteractive
                | ShardBoundaryClass::Conditional,
            ) => {}
            _ => {
                return Err(shard_validation_error(format!(
                    "invalid boundary hydration_class {} for declaration {}",
                    info.hydration_class, info.declaration_id
                )));
            }
        }
    }
    Ok(())
}

fn validate_shard_record_counts(
    directory: &[ShardFragmentInfo],
    shards: &[ProtocolShardDescriptor],
) -> Result<()> {
    let mut counts = vec![0u32; shards.len() + 1];
    for info in directory {
        let idx = usize::try_from(info.owner_shard).unwrap_or(0);
        counts[idx] = counts[idx]
            .checked_add(1)
            .ok_or_else(|| shard_validation_error("shard record count overflow".to_string()))?;
    }
    for desc in shards {
        let idx = usize::try_from(desc.shard_id).unwrap_or(0);
        if counts[idx] != desc.record_count {
            return Err(shard_validation_error(format!(
                "shard {} (`{}`) descriptor record_count {} != directory count {}",
                desc.shard_id, desc.name, desc.record_count, counts[idx]
            )));
        }
    }
    Ok(())
}

fn validate_shard_header(shard: &ProtocolShard) -> Result<()> {
    if shard.build_id.is_empty() || shard.shard_id == 0 || shard.name.is_empty() {
        return Err(shard_validation_error(
            "ProtocolShard requires non-empty build_id, non-zero shard_id, and non-empty name"
                .to_string(),
        ));
    }
    Ok(())
}

/// Strictly validate a decoded [`ProtocolShard`] against a borrowed [`ShardDirectoryView`].
pub fn validate_protocol_shard_with_view<D: ShardDirectoryView>(
    shard: &ProtocolShard,
    expected_build_id: &str,
    descriptor: &ProtocolShardDescriptor,
    directory: &D,
    catalog: &CompactProtocol,
) -> Result<()> {
    validate_shard_header(shard)?;
    if shard.build_id.as_ref() != expected_build_id {
        return Err(shard_validation_error(format!(
            "shard {} build_id mismatch: expected `{expected_build_id}`, got `{}`",
            descriptor.shard_id, shard.build_id
        )));
    }
    if shard.shard_id != descriptor.shard_id || shard.name.as_ref() != descriptor.name.as_str() {
        return Err(shard_validation_error(format!(
            "shard identity mismatch: expected {} (`{}`), got {} (`{}`)",
            descriptor.shard_id, descriptor.name, shard.shard_id, shard.name
        )));
    }
    if shard.depends_on.as_ref() != descriptor.depends_on.as_slice() {
        return Err(shard_validation_error(format!(
            "shard {} (`{}`) depends_on mismatch against shell descriptor",
            shard.shard_id, shard.name
        )));
    }
    let expected_records = usize::try_from(descriptor.record_count).unwrap_or(usize::MAX);
    if shard.body.slot_count() != expected_records || shard.global_slots.len() != expected_records {
        return Err(shard_validation_error(format!(
            "shard {} (`{}`) body count {} != descriptor record_count {}",
            shard.shard_id,
            shard.name,
            shard.body.slot_count(),
            descriptor.record_count
        )));
    }
    validate_body_block_against_directory(
        shard.shard_id,
        &shard.global_slots,
        &shard.body,
        directory,
        catalog,
    )
}

fn validate_body_block_against_directory<D: ShardDirectoryView>(
    owner_shard: u32,
    global_slots: &[u32],
    body: &CompactBodyBlock,
    directory: &D,
    catalog: &CompactProtocol,
) -> Result<()> {
    validate_body_messages_against_masks(owner_shard, body, directory.message_masks())?;
    let dir_len = directory.len();
    let mut prev_global: Option<u32> = None;
    for (local_idx, &global_slot) in global_slots.iter().enumerate() {
        let expected_local = u32::try_from(local_idx)
            .map_err(|_| shard_validation_error("local_slot overflow".to_string()))?;
        if let Some(prev) = prev_global {
            if global_slot <= prev {
                return Err(shard_validation_error(format!(
                    "shard {owner_shard} bodies are not strictly ordered by global_slot ({global_slot} <= {prev})"
                )));
            }
        }
        prev_global = Some(global_slot);
        let info = directory.fragment_info(global_slot).ok_or_else(|| {
            shard_validation_error(format!(
                "shard {owner_shard} body global_slot {global_slot} out of directory range"
            ))
        })?;
        if info.owner_shard != owner_shard || info.local_slot != expected_local {
            return Err(shard_validation_error(format!(
                "shard {owner_shard} body global_slot {global_slot} (`{}`) ownership/local_slot mismatch",
                slot_label(global_slot as usize, info.fragment_id)
            )));
        }
        validate_single_compact_slot(global_slot, &info, body, (local_idx, dir_len), catalog)?;
    }
    Ok(())
}

fn validate_single_compact_slot(
    global_slot: u32,
    info: &BorrowedShardFragmentInfo<'_>,
    body: &CompactBodyBlock,
    (local_slot, dir_len): (usize, usize),
    catalog: &CompactProtocol,
) -> Result<()> {
    let slot_idx = global_slot as usize;
    let ops = body.slot_ops(local_slot);
    let expected_count = usize::try_from(info.fragment_count).unwrap_or(usize::MAX);
    if ops.len() != expected_count {
        return Err(shard_validation_error(format!(
            "fragment `{}` body length {} != directory fragment_count {}",
            slot_label(slot_idx, info.fragment_id),
            ops.len(),
            info.fragment_count
        )));
    }
    let dir_contains_boundary = (info.flags & SHARD_FLAG_CONTAINS_BOUNDARY) != 0;
    let body_contains_boundary =
        (body.slot_flags.get(local_slot).copied().unwrap_or(0) & SLOT_FLAG_CONTAINS_BOUNDARY) != 0;
    if body_contains_boundary != dir_contains_boundary {
        return Err(shard_validation_error(format!(
            "fragment `{}` contains_boundary mismatch with directory flags",
            slot_label(slot_idx, info.fragment_id)
        )));
    }

    let comp_count = catalog.components.len();
    let route_count = catalog.routes.len();
    let boundary_count = catalog.boundaries.len();
    let mut open_boundary: Option<u32> = None;
    let mut cursor = BodyEdgeCursor {
        slot: slot_idx,
        info,
        offset: 0,
    };

    for (pos, &op) in ops.iter().enumerate() {
        let pos_u32 = u32::try_from(pos)
            .map_err(|_| shard_validation_error("fragment index exceeds u32".to_string()))?;
        match op {
            CompactOp::Component { target, comp, .. } => {
                if !comp.is_none() && (comp.0 as usize) >= comp_count {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` references out-of-range CompId {}",
                        slot_label(slot_idx, info.fragment_id),
                        comp.0
                    )));
                }
                cursor.expect_operand(pos_u32, ShardEdgeKind::Component, target.0, dir_len)?;
            }
            CompactOp::IfCond { target, lazy, .. } => {
                let kind = if lazy {
                    ShardEdgeKind::LazyIf
                } else {
                    ShardEdgeKind::If
                };
                cursor.expect_operand(pos_u32, kind, target.0, dir_len)?;
            }
            CompactOp::ForLoop(fl_idx) => {
                let fl = body.for_loops.get(fl_idx as usize).ok_or_else(|| {
                    shard_validation_error(format!(
                        "fragment `{}` bad for_loop idx",
                        slot_label(slot_idx, info.fragment_id)
                    ))
                })?;
                cursor.expect_operand(pos_u32, ShardEdgeKind::For, fl.target.0, dir_len)?;
            }
            CompactOp::Attribute { operand, flags, .. }
                if (flags & ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
            {
                cursor.expect_operand(pos_u32, ShardEdgeKind::Attribute, operand, dir_len)?;
            }
            CompactOp::AttributeExt(ext_idx) => {
                let ext = body.attr_ext.get(ext_idx as usize).ok_or_else(|| {
                    shard_validation_error(format!(
                        "fragment `{}` bad attr_ext idx",
                        slot_label(slot_idx, info.fragment_id)
                    ))
                })?;
                if !ext.template.is_none() {
                    cursor.expect_operand(
                        pos_u32,
                        ShardEdgeKind::Attribute,
                        ext.template.0,
                        dir_len,
                    )?;
                }
            }
            CompactOp::Route(r_idx) => {
                cursor.expect_operand(pos_u32, ShardEdgeKind::Route, r_idx, route_count)?;
            }
            CompactOp::Outlet { .. } => {
                let operand = cursor.next_operand(pos_u32, ShardEdgeKind::Outlet)?;
                if operand != 0 {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` outlet edge operand must be 0",
                        slot_label(slot_idx, info.fragment_id)
                    )));
                }
            }
            CompactOp::Boundary { idx, .. } => {
                let b = catalog.boundaries.get(idx as usize).ok_or_else(|| {
                    shard_validation_error(format!(
                        "fragment `{}` boundary idx {idx} >= {boundary_count}",
                        slot_label(slot_idx, info.fragment_id)
                    ))
                })?;
                if open_boundary.is_some() {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` has nested/unbalanced boundary {}",
                        slot_label(slot_idx, info.fragment_id),
                        b.declaration_id
                    )));
                }
                open_boundary = Some(b.declaration_id);
                if !b.fallback_frag.is_none() {
                    cursor.expect_operand(
                        pos_u32,
                        ShardEdgeKind::BoundaryFallback,
                        b.fallback_frag.0,
                        dir_len,
                    )?;
                }
            }
            CompactOp::BoundaryEnd(decl_id) => match open_boundary.take() {
                Some(open_id) if open_id == decl_id => {}
                _ => {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` has unbalanced boundary_end {decl_id}",
                        slot_label(slot_idx, info.fragment_id)
                    )));
                }
            },
            CompactOp::Message(msg_idx) if (msg_idx as usize) >= body.messages.len() => {
                return Err(shard_validation_error(format!(
                    "fragment `{}` bad message idx {msg_idx}",
                    slot_label(slot_idx, info.fragment_id)
                )));
            }
            _ => {}
        }
    }
    if let Some(open_id) = open_boundary {
        return Err(shard_validation_error(format!(
            "fragment `{}` has unterminated boundary {open_id}",
            slot_label(slot_idx, info.fragment_id)
        )));
    }
    if cursor.offset != info.edge_words.len() {
        return Err(shard_validation_error(format!(
            "fragment `{}` has trailing unconsumed directory edges ({} != {})",
            slot_label(slot_idx, info.fragment_id),
            cursor.offset,
            info.edge_words.len()
        )));
    }
    Ok(())
}

fn validate_body_messages_against_masks(
    owner_shard: u32,
    body: &CompactBodyBlock,
    message_masks: &[u16],
) -> Result<()> {
    for (msg_idx, msg) in body.messages.iter().enumerate() {
        validate_single_compact_message(owner_shard, body, msg_idx, msg, message_masks)?;
    }
    Ok(())
}

fn validate_single_compact_message(
    owner_shard: u32,
    body: &CompactBodyBlock,
    msg_idx: usize,
    msg: &crate::compact::CompactMessage,
    message_masks: &[u16],
) -> Result<()> {
    if msg.key.is_empty() || !body.strings.contains(msg.key) {
        return Err(shard_validation_error(format!(
            "shard {owner_shard} message {msg_idx} has invalid key StrId"
        )));
    }
    let actual_mask = body.message_live_mask(msg)?;
    for arg in body.message_args(msg) {
        if !body.strings.contains(arg.name) || !body.strings.contains(arg.value) {
            return Err(shard_validation_error(format!(
                "shard {owner_shard} message {msg_idx} arg has out-of-range StrId"
            )));
        }
        if msg.args_len > 1 && arg.name.is_empty() {
            return Err(shard_validation_error(format!(
                "shard {owner_shard} message {msg_idx} has unnamed arg in multi-arg call"
            )));
        }
    }
    let expected_mask = message_masks
        .get(msg.slot as usize)
        .copied()
        .ok_or_else(|| {
            shard_validation_error(format!(
                "shard {owner_shard} message {msg_idx} slot {} out of shell message_masks range (len={})",
                msg.slot,
                message_masks.len()
            ))
        })?;
    if actual_mask != expected_mask {
        return Err(shard_validation_error(format!(
            "shard {owner_shard} message {msg_idx} slot {} live-operand mask mismatch: shell expects 0x{expected_mask:04x}, body has 0x{actual_mask:04x}",
            msg.slot
        )));
    }
    Ok(())
}

struct BodyEdgeCursor<'a> {
    slot: usize,
    info: &'a BorrowedShardFragmentInfo<'a>,
    offset: usize,
}

impl BodyEdgeCursor<'_> {
    fn expect_operand(
        &mut self,
        pos: u32,
        kind: ShardEdgeKind,
        body_operand: u32,
        upper_bound: usize,
    ) -> Result<()> {
        if (body_operand as usize) >= upper_bound {
            return Err(shard_validation_error(format!(
                "fragment `{}` edge operand {body_operand} out of range (bound={upper_bound})",
                slot_label(self.slot, self.info.fragment_id)
            )));
        }
        let dir_operand = self.next_operand(pos, kind)?;
        if dir_operand != body_operand {
            return Err(shard_validation_error(format!(
                "fragment `{}` edge at pos {pos} target mismatch: directory has {dir_operand}, body has {body_operand}",
                slot_label(self.slot, self.info.fragment_id)
            )));
        }
        Ok(())
    }

    fn next_operand(&mut self, pos: u32, expected_kind: ShardEdgeKind) -> Result<u32> {
        let Some(slice) = self.info.edge_words.get(self.offset..self.offset + 3) else {
            return Err(shard_validation_error(format!(
                "fragment `{}` body has edge at pos {pos} missing from shell directory",
                slot_label(self.slot, self.info.fragment_id)
            )));
        };
        self.offset += 3;
        let kind_u32 = u32::try_from(expected_kind as i32).unwrap_or(0);
        if slice[0] != pos || slice[1] != kind_u32 {
            return Err(shard_validation_error(format!(
                "fragment `{}` edge mismatch at pos {pos}: directory has (pos={}, kind={}), body has (pos={pos}, kind={kind_u32})",
                slot_label(self.slot, self.info.fragment_id),
                slice[0],
                slice[1]
            )));
        }
        Ok(slice[2])
    }
}

#[cold]
#[inline(never)]
fn slot_label(slot: usize, id: &str) -> std::borrow::Cow<'_, str> {
    if id.is_empty() {
        std::borrow::Cow::Owned(format!("~f{slot:06}"))
    } else {
        std::borrow::Cow::Borrowed(id)
    }
}

#[cold]
#[inline(never)]
fn shard_validation_error(message: String) -> ProtocolError {
    ProtocolError::Validation(message)
}

#[cfg(all(test, feature = "compiler-ir"))]
mod tests {
    use super::*;
    use crate::{FragmentList, WebUIFragment, WebUIFragmentRoute, WebUIProtocol};

    fn sample_shell_and_shard() -> (ProtocolShell, Vec<u8>, ProtocolShard, Vec<u8>) {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(crate::web_ui_fragment::Fragment::Route(Box::new(
                        WebUIFragmentRoute {
                            path: "/mail".to_string(),
                            fragment_id: "mail-page".to_string(),
                            ..Default::default()
                        },
                    ))),
                }],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mail-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<main>Mail</main>")],
                contains_boundary: false,
            },
        );
        let mut ir = WebUIProtocol::new(fragments);
        ir.build_id =
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();

        let sorted_ids = vec!["index.html".to_string(), "mail-page".to_string()];
        let owners = vec![0u32, 1u32];
        let mut lowered = lower_sharded_ir(&ir, &sorted_ids, &owners, 1).expect("lower");
        let (mail_slots, mail_body) = lowered.shard_bodies.remove(0);

        let shard = ProtocolShard {
            build_id: ir.build_id.as_str().into(),
            shard_id: 1,
            name: "mail".into(),
            depends_on: Box::default(),
            global_slots: mail_slots.into_boxed_slice(),
            body: mail_body,
        };
        let shard_bytes = encode_protocol_shard_deterministic(&shard).expect("encode shard");
        let shard_hash = sha256_prefixed(&shard_bytes);

        let route_idx = lowered.route_idx_by_pos[&(0, 0)];
        let shell = ProtocolShell {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            catalog: lowered.catalog,
            entry_id: "index.html".to_string(),
            shell_global_slots: lowered.shell_global_slots,
            directory: vec![
                ShardFragmentInfo {
                    fragment_id: "index.html".to_string(),
                    owner_shard: 0,
                    local_slot: 0,
                    edge_words: vec![0, ShardEdgeKind::Route as u32, route_idx],
                    flags: SHARD_FLAG_REACHES_ROUTE | SHARD_FLAG_HAS_DIRECT_ROUTE,
                    fragment_count: 1,
                },
                ShardFragmentInfo {
                    fragment_id: "mail-page".to_string(),
                    owner_shard: 1,
                    local_slot: 0,
                    edge_words: Vec::new(),
                    flags: 0,
                    fragment_count: 1,
                },
            ],
            shards: vec![ProtocolShardDescriptor {
                shard_id: 1,
                name: "mail".to_string(),
                href: format!(
                    "protocol-shards/shard.mail.{}.bin",
                    sha256_hex(&shard_bytes)
                ),
                content_hash: shard_hash,
                byte_length: u32::try_from(shard_bytes.len()).expect("len"),
                depends_on: Vec::new(),
                record_count: 1,
            }],
            boundaries: Vec::new(),
            has_virtual_repeats: false,
            misplaced_streaming_root_openings: false,
            message_masks: lowered.message_masks,
        };
        let shell_bytes = encode_protocol_shell_deterministic(&shell).expect("encode shell");
        (shell, shell_bytes, shard, shard_bytes)
    }

    #[test]
    fn shell_entry_lookup_requires_a_sorted_unique_directory_and_exact_match() {
        let (mut shell, ..) = sample_shell_and_shard();
        shell.entry_id = "mail-page".into();
        assert!(validate_protocol_shell(&shell).is_ok());
        shell.entry_id = "mail".into();
        assert!(validate_protocol_shell(&shell).is_err());
        shell.entry_id = "index.html".into();
        shell.directory[1].fragment_id = "index.html".into();
        assert!(validate_protocol_shell(&shell).is_err());
        shell.directory[1].fragment_id = "earlier".into();
        assert!(validate_protocol_shell(&shell).is_err());

        // Unsorted `catalog.named_roots` must fail validation.
        let (mut unsorted, ..) = sample_shell_and_shard();
        unsorted.catalog.named_roots.reverse();
        assert!(validate_protocol_shell(&unsorted).is_err());

        // Empty named root (`StrId::EMPTY`) must fail validation.
        let (mut empty_root, ..) = sample_shell_and_shard();
        empty_root.catalog.named_roots[0].0 = crate::StrId::EMPTY;
        empty_root.directory[0].fragment_id.clear();
        assert!(validate_protocol_shell(&empty_root).is_err());

        // Out-of-range nonzero `StrId` in `named_roots` must also fail validation.
        let (mut oob_root, ..) = sample_shell_and_shard();
        oob_root.catalog.named_roots[0].0 = crate::StrId(9999);
        oob_root.directory[0].fragment_id.clear();
        assert!(validate_protocol_shell(&oob_root).is_err());

        // Non-contiguous `named_roots` slot index must fail validation.
        let (mut non_dense, ..) = sample_shell_and_shard();
        non_dense.directory.insert(
            0,
            ShardFragmentInfo {
                fragment_id: String::new(),
                owner_shard: 1,
                local_slot: 0,
                edge_words: Vec::new(),
                flags: 0,
                fragment_count: 1,
            },
        );
        non_dense.directory[2].local_slot = 1;
        non_dense.catalog.named_roots[0].1 = crate::FragId(1);
        non_dense.catalog.named_roots[1].1 = crate::FragId(2);
        assert!(validate_protocol_shell(&non_dense).is_err());

        // Non-empty `fragment_id` on an unnamed directory slot must fail validation.
        let (mut unnamed_nonempty, ..) = sample_shell_and_shard();
        unnamed_nonempty.directory.push(ShardFragmentInfo {
            fragment_id: "synthetic-if-0".into(),
            owner_shard: 1,
            local_slot: 1,
            edge_words: Vec::new(),
            flags: 0,
            fragment_count: 1,
        });
        assert!(validate_protocol_shell(&unnamed_nonempty).is_err());

        // Edge delta >= 2^29 must fail with VarintOverflow rather than silently truncating.
        let overflow_dir = vec![ShardFragmentInfo {
            fragment_id: "index.html".into(),
            owner_shard: 0,
            local_slot: 0,
            edge_words: vec![1u32 << 29, ShardEdgeKind::Outlet as u32, 0],
            flags: 0,
            fragment_count: (1u32 << 29) + 1,
        }];
        let mut out = Vec::new();
        assert_eq!(
            encode_directory_meta(&overflow_dir, &mut out),
            Err(WupError::VarintOverflow)
        );

        // Unnamed slot diagnostics must use `~f{slot:06}` instead of an empty `` label.
        let bad_unnamed_dir = vec![ShardFragmentInfo {
            fragment_id: String::new(),
            owner_shard: 0,
            local_slot: 0,
            edge_words: vec![9, ShardEdgeKind::Outlet as u32, 0],
            flags: 0,
            fragment_count: 1,
        }];
        let err = validate_edge_words(42, &bad_unnamed_dir[0], 1, 0)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("~f000042"),
            "unnamed slot diagnostic must include ~f{{slot:06}}, got: {err}"
        );
    }

    #[test]
    fn shell_and_shard_roundtrip_and_monolith_rejects_magic_envelopes() {
        let (shell, shell_bytes, shard, shard_bytes) = sample_shell_and_shard();

        // Monolithic decoder MUST reject shell & shard magic envelopes immediately.
        assert!(CompactProtocol::from_bytes(&shell_bytes).is_err());
        assert!(CompactProtocol::from_bytes(&shard_bytes).is_err());

        let decoded_shell = decode_protocol_shell(&shell_bytes).expect("decode shell");
        assert_eq!(decoded_shell, shell);

        let decoded_shard =
            decode_protocol_shard(&shard_bytes, &decoded_shell, &decoded_shell.shards[0])
                .expect("decode shard");
        assert_eq!(decoded_shard, shard);
    }

    #[test]
    fn shell_metadata_is_required_exclusive_and_fully_consumed() -> std::result::Result<(), WupError>
    {
        let (shell, mut valid, ..) = sample_shell_and_shard();
        let mut bytes = valid[..12].to_vec();
        encode_protocol_sections(&shell.catalog, &mut bytes)?;
        assert!(decode_protocol_shell(&bytes).is_err());
        write_section(SEC_SHELL_META, &mut bytes, |payload| {
            encode_shell_meta(&shell, payload)?;
            payload.push(0);
            Ok(())
        })?;
        assert!(decode_protocol_shell(&bytes).is_err());
        valid.extend_from_slice(&[SEC_SHELL_META, 0]);
        assert!(decode_protocol_shell(&valid).is_err());
        let mut mono = Vec::new();
        encode_protocol_sections(&CompactProtocol::default(), &mut mono)?;
        mono.extend_from_slice(&[SEC_SHELL_META, 0]);
        assert!(matches!(
            decode_protocol_sections(&mono, false),
            Err(WupError::UnknownSection)
        ));
        Ok(())
    }

    #[test]
    fn tampered_shard_digest_and_mismatched_edges_are_rejected() {
        let (shell, _, _, mut shard_bytes) = sample_shell_and_shard();

        // Flip a payload byte -> SHA-256 verification fails.
        let last = shard_bytes.len() - 1;
        shard_bytes[last] ^= 0xff;
        assert!(decode_protocol_shard(&shard_bytes, &shell, &shell.shards[0]).is_err());
    }

    #[test]
    fn non_topological_shard_dependencies_are_rejected() {
        let (mut shell, _, _, _) = sample_shell_and_shard();
        shell.shards[0].depends_on.push(1); // self-cycle
        assert!(validate_protocol_shell(&shell).is_err());
    }

    #[test]
    fn shell_and_shard_message_local_pools_roundtrip_and_validate() {
        use crate::i18n::{MessageArg, MessageArgKind, MessageUse, MessageValue, MAX_MESSAGE_ARGS};

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                            MessageUse {
                                key: "shell.title".to_string(),
                                args: vec![MessageArg {
                                    name: String::new(),
                                    value: MessageValue::Text("WebUI".to_string()),
                                }],
                                slot: 0,
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(crate::web_ui_fragment::Fragment::Route(Box::new(
                            WebUIFragmentRoute {
                                path: "/mail".to_string(),
                                fragment_id: "mail-page".to_string(),
                                ..Default::default()
                            },
                        ))),
                    },
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mail-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                        MessageUse {
                            key: "mail.unread".to_string(),
                            args: vec![
                                MessageArg {
                                    name: "count".to_string(),
                                    value: MessageValue::Path("inbox.unread".to_string()),
                                },
                                MessageArg {
                                    name: "limit".to_string(),
                                    value: MessageValue::Number("99".to_string()),
                                },
                            ],
                            slot: 1,
                        },
                    ))),
                }],
                contains_boundary: false,
            },
        );
        let mut ir = WebUIProtocol::new(fragments);
        ir.build_id =
            "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string();

        let sorted_ids = vec!["index.html".to_string(), "mail-page".to_string()];
        let owners = vec![0u32, 1u32];
        let mut lowered = lower_sharded_ir(&ir, &sorted_ids, &owners, 1).expect("lower");
        let (mail_slots, mail_body) = lowered.shard_bodies.remove(0);

        let shard = ProtocolShard {
            build_id: ir.build_id.as_str().into(),
            shard_id: 1,
            name: "mail".into(),
            depends_on: Box::default(),
            global_slots: mail_slots.into_boxed_slice(),
            body: mail_body,
        };
        let shard_bytes = encode_protocol_shard_deterministic(&shard).expect("encode shard");
        let shard_hash = sha256_prefixed(&shard_bytes);

        let route_idx = lowered.route_idx_by_pos[&(0, 1)];
        let shell = ProtocolShell {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            catalog: lowered.catalog,
            entry_id: "index.html".to_string(),
            shell_global_slots: lowered.shell_global_slots,
            directory: vec![
                ShardFragmentInfo {
                    fragment_id: "index.html".to_string(),
                    owner_shard: 0,
                    local_slot: 0,
                    edge_words: vec![1, ShardEdgeKind::Route as u32, route_idx],
                    flags: SHARD_FLAG_REACHES_ROUTE | SHARD_FLAG_HAS_DIRECT_ROUTE,
                    fragment_count: 2,
                },
                ShardFragmentInfo {
                    fragment_id: "mail-page".to_string(),
                    owner_shard: 1,
                    local_slot: 0,
                    edge_words: Vec::new(),
                    flags: 0,
                    fragment_count: 1,
                },
            ],
            shards: vec![ProtocolShardDescriptor {
                shard_id: 1,
                name: "mail".to_string(),
                href: format!(
                    "protocol-shards/shard.mail.{}.bin",
                    sha256_hex(&shard_bytes)
                ),
                content_hash: shard_hash,
                byte_length: u32::try_from(shard_bytes.len()).expect("len"),
                depends_on: Vec::new(),
                record_count: 1,
            }],
            boundaries: Vec::new(),
            has_virtual_repeats: false,
            misplaced_streaming_root_openings: false,
            message_masks: lowered.message_masks,
        };
        let shell_bytes = encode_protocol_shell_deterministic(&shell).expect("encode shell");

        let decoded_shell = decode_protocol_shell(&shell_bytes).expect("decode shell");
        assert_eq!(decoded_shell.message_masks.as_ref(), &[0u16, 0b01u16]);
        assert_eq!(decoded_shell.catalog.body.messages.len(), 1);
        let shell_msg = decoded_shell.catalog.body.messages[0];
        assert_eq!(decoded_shell.catalog.str(shell_msg.key), "shell.title");
        assert_eq!(decoded_shell.catalog.body.message_args(&shell_msg).len(), 1);

        // Bypass encoder validation: shell.title has a literal operand, not a live path.
        let mut bad_shell = shell;
        bad_shell.message_masks[shell_msg.slot as usize] = 1;
        let bad_bytes = encode_shell_v2(&bad_shell).expect("encode mismatched shell");
        assert!(matches!(
            decode_protocol_shell(&bad_bytes),
            Err(ProtocolError::Validation(_))
        ));

        let decoded_shard =
            decode_protocol_shard(&shard_bytes, &decoded_shell, &decoded_shell.shards[0])
                .expect("decode shard");
        assert_eq!(decoded_shard.body.messages.len(), 1);
        let shard_msg = decoded_shard.body.messages[0];
        assert_eq!(shard_msg.slot, 1);
        assert_eq!(decoded_shard.body.str(shard_msg.key), "mail.unread");
        let shard_args = decoded_shard.body.message_args(&shard_msg);
        assert_eq!(shard_args.len(), 2);
        assert_eq!(shard_args[0].kind, MessageArgKind::Path);
        assert_eq!(decoded_shard.body.str(shard_args[0].value), "inbox.unread");
        assert_eq!(shard_args[1].kind, MessageArgKind::Number);
        assert_eq!(decoded_shard.body.str(shard_args[1].value), "99");

        // In-memory shard validation rejects corrupted message side-table entries.
        let view = SliceDirectoryView {
            catalog: &decoded_shell.catalog,
            directory: &decoded_shell.directory,
            message_masks: &decoded_shell.message_masks,
        };
        let mut bad_shard = decoded_shard.clone();
        bad_shard.body.messages[0].args_len =
            u32::try_from(MAX_MESSAGE_ARGS + 1).unwrap_or(u32::MAX);
        assert!(validate_protocol_shard_with_view(
            &bad_shard,
            &decoded_shell.catalog.build_id,
            &decoded_shell.shards[0],
            &view,
            &decoded_shell.catalog,
        )
        .is_err());

        let mut bad_idx_shard = decoded_shard.clone();
        bad_idx_shard.body.ops[0] = CompactOp::Message(99);
        assert!(validate_protocol_shard_with_view(
            &bad_idx_shard,
            &decoded_shell.catalog.build_id,
            &decoded_shell.shards[0],
            &view,
            &decoded_shell.catalog,
        )
        .is_err());

        // Shard admission must reject a message slot out of shell.message_masks range.
        let mut bad_slot_shard = decoded_shard.clone();
        bad_slot_shard.body.messages[0].slot = 2;
        assert!(validate_protocol_shard_with_view(
            &bad_slot_shard,
            &decoded_shell.catalog.build_id,
            &decoded_shell.shards[0],
            &view,
            &decoded_shell.catalog,
        )
        .is_err());

        // Shard admission must reject a live-operand mask mismatch against shell.message_masks.
        let mut bad_mask_shard = decoded_shard;
        bad_mask_shard.body.message_args[1].kind = MessageArgKind::Path;
        assert!(validate_protocol_shard_with_view(
            &bad_mask_shard,
            &decoded_shell.catalog.build_id,
            &decoded_shell.shards[0],
            &view,
            &decoded_shell.catalog,
        )
        .is_err());
    }

    #[test]
    fn shell_carries_unresolved_route_only_message_masks_and_rejects_v3_and_corrupt_masks() {
        use crate::i18n::{MessageArg, MessageUse, MessageValue};

        // Shell has NO messages at all; route-only shard owns slots 0 (static) and 1 (path at bit 1).
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(crate::web_ui_fragment::Fragment::Route(Box::new(
                        WebUIFragmentRoute {
                            path: "/mail".to_string(),
                            fragment_id: "mail-page".to_string(),
                            ..Default::default()
                        },
                    ))),
                }],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mail-page".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                            MessageUse {
                                key: "mail.static".to_string(),
                                args: vec![MessageArg {
                                    name: String::new(),
                                    value: MessageValue::Text("Inbox".to_string()),
                                }],
                                slot: 0,
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                            MessageUse {
                                key: "mail.summary".to_string(),
                                args: vec![
                                    MessageArg {
                                        name: "a".to_string(),
                                        value: MessageValue::Number("1".to_string()),
                                    },
                                    MessageArg {
                                        name: "b".to_string(),
                                        value: MessageValue::Path("user.name".to_string()),
                                    },
                                ],
                                slot: 1,
                            },
                        ))),
                    },
                ],
                contains_boundary: false,
            },
        );
        let mut ir = WebUIProtocol::new(fragments);
        ir.build_id =
            "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string();

        let sorted_ids = vec!["index.html".to_string(), "mail-page".to_string()];
        let owners = vec![0u32, 1u32];
        let mut lowered = lower_sharded_ir(&ir, &sorted_ids, &owners, 1).expect("lower");
        assert_eq!(lowered.message_masks.as_ref(), &[0u16, 0b10u16]);
        let (mail_slots, mail_body) = lowered.shard_bodies.remove(0);

        let shard = ProtocolShard {
            build_id: ir.build_id.as_str().into(),
            shard_id: 1,
            name: "mail".into(),
            depends_on: Box::default(),
            global_slots: mail_slots.into_boxed_slice(),
            body: mail_body,
        };
        let shard_bytes = encode_protocol_shard_deterministic(&shard).expect("encode shard");
        let shard_hash = sha256_prefixed(&shard_bytes);
        let route_idx = lowered.route_idx_by_pos[&(0, 0)];

        let shell = ProtocolShell {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            catalog: lowered.catalog,
            entry_id: "index.html".to_string(),
            shell_global_slots: lowered.shell_global_slots,
            directory: vec![
                ShardFragmentInfo {
                    fragment_id: "index.html".to_string(),
                    owner_shard: 0,
                    local_slot: 0,
                    edge_words: vec![0, ShardEdgeKind::Route as u32, route_idx],
                    flags: SHARD_FLAG_REACHES_ROUTE | SHARD_FLAG_HAS_DIRECT_ROUTE,
                    fragment_count: 1,
                },
                ShardFragmentInfo {
                    fragment_id: "mail-page".to_string(),
                    owner_shard: 1,
                    local_slot: 0,
                    edge_words: Vec::new(),
                    flags: 0,
                    fragment_count: 2,
                },
            ],
            shards: vec![ProtocolShardDescriptor {
                shard_id: 1,
                name: "mail".to_string(),
                href: format!(
                    "protocol-shards/shard.mail.{}.bin",
                    sha256_hex(&shard_bytes)
                ),
                content_hash: shard_hash,
                byte_length: u32::try_from(shard_bytes.len()).expect("len"),
                depends_on: Vec::new(),
                record_count: 1,
            }],
            boundaries: Vec::new(),
            has_virtual_repeats: false,
            misplaced_streaming_root_openings: false,
            message_masks: lowered.message_masks,
        };
        let shell_bytes = encode_protocol_shell_deterministic(&shell).expect("encode shell");
        assert_eq!(
            u16::from_le_bytes([shell_bytes[8], shell_bytes[9]]),
            PROTOCOL_SHELL_V2_VERSION
        );

        // Decoded shell exposes route-only masks before any shard is loaded.
        let decoded_shell = decode_protocol_shell(&shell_bytes).expect("decode shell");
        assert!(decoded_shell.catalog.body.messages.is_empty());
        assert_eq!(decoded_shell.message_masks.as_ref(), &[0u16, 0b10u16]);

        for stale in [3u16, 4, 5] {
            let mut stale_shell = shell_bytes.clone();
            stale_shell[8..10].copy_from_slice(&stale.to_le_bytes());
            let err = decode_protocol_shell(&stale_shell).unwrap_err().to_string();
            assert!(err.contains(&format!("version {stale}")) && err.contains("webui build"));
        }

        // Corrupt shell meta: forged huge message_masks count must fail without OOM.
        let mut forged = Vec::new();
        forged.extend_from_slice(&PROTOCOL_SHELL_MAGIC);
        forged.extend_from_slice(&PROTOCOL_SHELL_V2_VERSION.to_le_bytes());
        forged.extend_from_slice(&0u16.to_le_bytes());
        encode_protocol_sections(&shell.catalog, &mut forged).expect("sections");
        let mut bad_meta = Vec::new();
        encode_shell_meta(&shell, &mut bad_meta).expect("meta");
        // Strip the trailing `[2, 0, 2]` (len=2, masks=[0, 2]) and replace with forged huge len.
        let tail_start = bad_meta.len() - 3;
        bad_meta.truncate(tail_start);
        write_varint(u32::MAX, &mut bad_meta);
        write_section(SEC_SHELL_META, &mut forged, |out| {
            out.extend_from_slice(&bad_meta);
            Ok(())
        })
        .expect("write bad meta");
        assert!(decode_protocol_shell(&forged).is_err());

        // Corrupt shell meta: mask value > u16::MAX must be rejected.
        let mut over_u16 = Vec::new();
        over_u16.extend_from_slice(&PROTOCOL_SHELL_MAGIC);
        over_u16.extend_from_slice(&PROTOCOL_SHELL_V2_VERSION.to_le_bytes());
        over_u16.extend_from_slice(&0u16.to_le_bytes());
        encode_protocol_sections(&shell.catalog, &mut over_u16).expect("sections");
        let mut over_meta = Vec::new();
        encode_shell_meta(&shell, &mut over_meta).expect("meta");
        over_meta.truncate(tail_start);
        write_varint(1, &mut over_meta);
        write_varint(u32::from(u16::MAX) + 1, &mut over_meta);
        write_section(SEC_SHELL_META, &mut over_u16, |out| {
            out.extend_from_slice(&over_meta);
            Ok(())
        })
        .expect("write over_u16 meta");
        assert!(decode_protocol_shell(&over_u16).is_err());

        // Shard admission rejects a route message whose slot is absent from the shell table.
        let mut bad_shell = shell;
        bad_shell.message_masks = Box::from([0u16]); // drops slot 1
        assert!(decode_protocol_shard(&shard_bytes, &bad_shell, &bad_shell.shards[0]).is_err());
    }

    #[test]
    fn lower_sharded_ir_rejects_sparse_and_conflicting_message_slots() {
        use crate::i18n::{MessageArg, MessageUse, MessageValue};

        // Sparse slots: slot 0 in shell, slot 2 in shard (gap at slot 1).
        let mut sparse_frags = HashMap::new();
        sparse_frags.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                        MessageUse {
                            key: "k0".to_string(),
                            args: vec![],
                            slot: 0,
                        },
                    ))),
                }],
                contains_boundary: false,
            },
        );
        sparse_frags.insert(
            "mail-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                        MessageUse {
                            key: "k2".to_string(),
                            args: vec![],
                            slot: 2,
                        },
                    ))),
                }],
                contains_boundary: false,
            },
        );
        let sparse_ir = WebUIProtocol::new(sparse_frags);
        let sorted_ids = vec!["index.html".to_string(), "mail-page".to_string()];
        let owners = vec![0u32, 1u32];
        assert!(lower_sharded_ir(&sparse_ir, &sorted_ids, &owners, 1).is_err());

        // Conflicting live masks on slot 0 between shell (static) and shard (path).
        let mut conflict_frags = HashMap::new();
        conflict_frags.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                        MessageUse {
                            key: "k0".to_string(),
                            args: vec![MessageArg {
                                name: String::new(),
                                value: MessageValue::Text("static".to_string()),
                            }],
                            slot: 0,
                        },
                    ))),
                }],
                contains_boundary: false,
            },
        );
        conflict_frags.insert(
            "mail-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(crate::web_ui_fragment::Fragment::Message(Box::new(
                        MessageUse {
                            key: "k0".to_string(),
                            args: vec![MessageArg {
                                name: String::new(),
                                value: MessageValue::Path("user.name".to_string()),
                            }],
                            slot: 0,
                        },
                    ))),
                }],
                contains_boundary: false,
            },
        );
        let conflict_ir = WebUIProtocol::new(conflict_frags);
        assert!(lower_sharded_ir(&conflict_ir, &sorted_ids, &owners, 1).is_err());
    }

    #[test]
    fn lower_sharded_ir_rejects_non_named_roots_first_sorted_ids() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "z-root".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    crate::ConditionExpr::identifier("ok"),
                    "a-unnamed",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "a-unnamed".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>child</p>")],
                contains_boundary: false,
            },
        );
        let ir = WebUIProtocol::new(fragments);
        // Globally lexicographic order puts unnamed `a-unnamed` before named `z-root` — must fail.
        let bad_order = vec!["a-unnamed".to_string(), "z-root".to_string()];
        let Err(err) = lower_sharded_ir(&ir, &bad_order, &[0, 0], 0) else {
            panic!("unnamed slot before named root must be rejected");
        };
        let err = err.to_string();
        assert!(
            err.contains("named roots"),
            "error should explain named-roots-first precondition, got: {err}"
        );

        // Correct two-group order succeeds.
        let good_order = vec!["z-root".to_string(), "a-unnamed".to_string()];
        assert!(lower_sharded_ir(&ir, &good_order, &[0, 0], 0).is_ok());
    }

    #[test]
    fn decode_shell_meta_rejects_malformed_columnar_wire_inputs() {
        let (shell, _, _, _) = sample_shell_and_shard();
        let wrap_shell = |catalog: &CompactProtocol, meta_bytes: &[u8]| -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&PROTOCOL_SHELL_MAGIC);
            out.extend_from_slice(&PROTOCOL_SHELL_V2_VERSION.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            encode_protocol_sections(catalog, &mut out).expect("sections");
            write_section(SEC_SHELL_META, &mut out, |buf| {
                buf.extend_from_slice(meta_bytes);
                Ok(())
            })
            .expect("meta section");
            out
        };

        // 1. Oversized dir_len (allocation bomb).
        let mut oversized_dir = Vec::new();
        oversized_dir.push(0); // sflags
        write_varint(0, &mut oversized_dir); // entry_slot
        write_varint(0, &mut oversized_dir); // shard_len = 0
        write_varint(u32::MAX, &mut oversized_dir); // forged dir_len
        assert!(decode_protocol_shell(&wrap_shell(&shell.catalog, &oversized_dir)).is_err());

        // 2. Oversized edge_count (allocation bomb).
        let mut oversized_edges = Vec::new();
        oversized_edges.push(0); // sflags
        write_varint(0, &mut oversized_edges); // entry_slot
        write_varint(0, &mut oversized_edges); // shard_len = 0
        write_varint(2, &mut oversized_edges); // dir_len = 2
        write_varint(0, &mut oversized_edges); // owner[0]
        write_varint(0, &mut oversized_edges); // owner[1]
        oversized_edges.extend_from_slice(&[0, 0]); // flags[0..2]
        write_varint(1, &mut oversized_edges); // frag_count[0]
        write_varint(1, &mut oversized_edges); // frag_count[1]
        write_varint(u32::MAX, &mut oversized_edges); // forged edge_count[0]
        write_varint(0, &mut oversized_edges); // edge_count[1]
        assert!(decode_protocol_shell(&wrap_shell(&shell.catalog, &oversized_edges)).is_err());

        // 3. Unknown owner_shard (> shard_len).
        let mut bad_owner = Vec::new();
        bad_owner.push(0);
        write_varint(0, &mut bad_owner);
        write_varint(0, &mut bad_owner); // shard_len = 0 -> max owner is 0
        write_varint(2, &mut bad_owner); // dir_len = 2
        write_varint(0, &mut bad_owner);
        write_varint(5, &mut bad_owner); // unknown shard 5
        bad_owner.extend_from_slice(&[0, 0, 1, 1, 0, 0, 0, 0]);
        assert!(decode_protocol_shell(&wrap_shell(&shell.catalog, &bad_owner)).is_err());

        // 4. Out-of-range entry_slot (>= dir_len).
        let mut oob_entry = Vec::new();
        oob_entry.push(0);
        write_varint(99, &mut oob_entry); // entry_slot OOB
        write_varint(0, &mut oob_entry);
        write_varint(2, &mut oob_entry);
        write_varint(0, &mut oob_entry);
        write_varint(0, &mut oob_entry);
        oob_entry.extend_from_slice(&[0, 0, 1, 1, 0, 0, 0, 0]);
        assert!(decode_protocol_shell(&wrap_shell(&shell.catalog, &oob_entry)).is_err());

        // 5. Unnamed entry_slot (slot >= catalog.named_roots.len()).
        let mut one_root_catalog = shell.catalog.clone();
        one_root_catalog.named_roots = Box::from([shell.catalog.named_roots[0]]);
        let mut unnamed_entry = Vec::new();
        unnamed_entry.push(0);
        write_varint(1, &mut unnamed_entry); // slot 1 is unnamed when named_roots.len() == 1
        write_varint(0, &mut unnamed_entry);
        write_varint(2, &mut unnamed_entry);
        write_varint(0, &mut unnamed_entry);
        write_varint(0, &mut unnamed_entry);
        unnamed_entry.extend_from_slice(&[0, 0, 1, 1, 0, 0, 0, 0]);
        assert!(decode_protocol_shell(&wrap_shell(&one_root_catalog, &unnamed_entry)).is_err());

        // 6. Overflowing edge-position delta (prev_pos + delta > u32::MAX).
        let mut overflow_delta = Vec::new();
        overflow_delta.push(0);
        write_varint(0, &mut overflow_delta);
        write_varint(0, &mut overflow_delta);
        write_varint(2, &mut overflow_delta);
        write_varint(0, &mut overflow_delta);
        write_varint(0, &mut overflow_delta);
        overflow_delta.extend_from_slice(&[0, 0]);
        write_varint(u32::MAX, &mut overflow_delta);
        write_varint(1, &mut overflow_delta);
        write_varint(9, &mut overflow_delta); // 9 edges each adding 0x1FFF_FFFF > u32::MAX
        write_varint(0, &mut overflow_delta);
        for _ in 0..9 {
            // Outlet kind = 4 -> low 3 bits = 3; delta = 0x1FFF_FFFF -> packed = 0xFFFF_FFFB.
            write_varint(
                (0x1fff_ffffu32 << EDGE_KIND_BITS) | (ShardEdgeKind::Outlet as u32 - 1),
                &mut overflow_delta,
            );
        }
        write_varint(0, &mut overflow_delta); // boundaries
        write_varint(0, &mut overflow_delta); // message_masks
        assert!(decode_protocol_shell(&wrap_shell(&shell.catalog, &overflow_delta)).is_err());

        // 7. Non-dense named_roots slot (named_roots[0] points to slot 1 instead of slot 0).
        let mut non_dense_catalog = shell.catalog.clone();
        non_dense_catalog.named_roots =
            Box::from([(shell.catalog.named_roots[0].0, crate::compact::FragId(1))]);
        let mut valid_meta = Vec::new();
        encode_shell_meta(&shell, &mut valid_meta).expect("encode valid meta");
        assert!(decode_protocol_shell(&wrap_shell(&non_dense_catalog, &valid_meta)).is_err());
    }

    #[test]
    fn decode_protocol_shell_rejects_unnamed_or_mismatched_boundary_owner() {
        use crate::{ConditionExpr, WebUIFragmentBoundary};

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: true,
                fragments: vec![
                    WebUIFragment::if_cond(ConditionExpr::identifier("ok"), "if-0"),
                    WebUIFragment {
                        fragment: Some(crate::web_ui_fragment::Fragment::Boundary(Box::new(
                            WebUIFragmentBoundary {
                                declaration_id: 0,
                                owner_fragment_id: "index.html".to_string(),
                                name: "feed".to_string(),
                                key: None,
                                may_repeat: false,
                                deferrable: false,
                                fallback_fragment_id: String::new(),
                            },
                        ))),
                    },
                    WebUIFragment::raw("<p>hi</p>"),
                    WebUIFragment {
                        fragment: Some(crate::web_ui_fragment::Fragment::BoundaryEnd(0)),
                    },
                ],
            },
        );
        fragments.insert(
            "other-root".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("<p>other</p>")],
            },
        );
        fragments.insert(
            "if-0".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("<span>branch</span>")],
            },
        );
        let mut ir = WebUIProtocol::new(fragments);
        ir.build_id =
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();

        // Two named roots (`index.html`=0, `other-root`=1) followed by unnamed `if-0`=2.
        let sorted_ids = vec![
            "index.html".to_string(),
            "other-root".to_string(),
            "if-0".to_string(),
        ];
        let owners = vec![0u32, 0, 0];
        let lowered = lower_sharded_ir(&ir, &sorted_ids, &owners, 0).expect("lower");
        let base_shell = ProtocolShell {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            catalog: lowered.catalog,
            entry_id: "index.html".to_string(),
            shell_global_slots: lowered.shell_global_slots,
            directory: vec![
                ShardFragmentInfo {
                    fragment_id: "index.html".to_string(),
                    owner_shard: 0,
                    local_slot: 0,
                    edge_words: vec![0, ShardEdgeKind::If as u32, 2],
                    flags: SHARD_FLAG_CONTAINS_BOUNDARY,
                    fragment_count: 4,
                },
                ShardFragmentInfo {
                    fragment_id: "other-root".to_string(),
                    owner_shard: 0,
                    local_slot: 1,
                    edge_words: Vec::new(),
                    flags: 0,
                    fragment_count: 1,
                },
                ShardFragmentInfo {
                    fragment_id: String::new(),
                    owner_shard: 0,
                    local_slot: 2,
                    edge_words: Vec::new(),
                    flags: 0,
                    fragment_count: 1,
                },
            ],
            shards: Vec::new(),
            boundaries: vec![ShardBoundaryInfo {
                declaration_id: 0,
                record_slot: 0,
                owner_slot: 0,
                name: "feed".to_string(),
                may_emit_link: false,
                hydration_class: ShardBoundaryClass::StaticScriptless as i32,
            }],
            has_virtual_repeats: false,
            misplaced_streaming_root_openings: false,
            message_masks: lowered.message_masks,
        };
        let valid_bytes = encode_protocol_shell_deterministic(&base_shell).expect("valid shell");
        assert!(decode_protocol_shell(&valid_bytes).is_ok());

        // 1. Boundary summary pointing `owner_slot` to unnamed slot 2 must be rejected.
        let mut unnamed_owner = base_shell.clone();
        unnamed_owner.boundaries[0].owner_slot = 2;
        let bytes = encode_shell_v2(&unnamed_owner).expect("encode unnamed owner");
        let err = decode_protocol_shell(&bytes)
            .expect_err("unnamed boundary owner_slot must fail")
            .to_string();
        assert!(
            err.contains("named root"),
            "expected named-root rejection error, got: {err}"
        );

        // 2. Boundary summary pointing `owner_slot` to wrong named root (`other-root`=1)
        //    mismatching `catalog.boundaries[0].owner_frag=0` must be rejected.
        let mut mismatched_owner = base_shell;
        mismatched_owner.boundaries[0].owner_slot = 1;
        let bytes = encode_shell_v2(&mismatched_owner).expect("encode mismatched owner");
        let err = decode_protocol_shell(&bytes)
            .expect_err("mismatched boundary owner_slot must fail")
            .to_string();
        assert!(
            err.contains("mismatches catalog boundary"),
            "expected catalog mismatch error, got: {err}"
        );
    }
}
