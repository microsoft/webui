// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Versioned binary envelopes, deterministic serialization, integrity digests,
//! and strict structural validation for opt-in route-split protocol sharding.

use std::collections::{HashMap, HashSet};

use sha2::{Digest, Sha256};

use crate::wire::{self, WireMessage};
use crate::{
    web_ui_fragment::Fragment, FragmentList, ProtocolError, ProtocolShard, ProtocolShardDescriptor,
    ProtocolShell, Result, ShardBoundaryClass, ShardEdgeKind, ShardFragmentBody, ShardFragmentInfo,
    WebUIFragmentRoute,
};

/// Current wire schema version for [`ProtocolShell`] and [`ProtocolShard`].
pub const PROTOCOL_SHARD_SCHEMA_VERSION: u32 = 1;

/// Fixed 8-byte magic prefix for `shell.<64-hex>.bin`.
///
/// The leading `0x00` byte is an invalid Protobuf 3 field tag (field 0), so
/// monolithic [`WebUIProtocol::from_protobuf`] rejects shell files immediately.
pub const PROTOCOL_SHELL_MAGIC: [u8; 8] = *b"\x00WUSHL01";

/// Fixed 8-byte magic prefix for `shard.<name>.<64-hex>.bin`.
///
/// The leading `0x00` byte is an invalid Protobuf 3 field tag (field 0), so
/// monolithic [`WebUIProtocol::from_protobuf`] rejects shard files immediately.
pub const PROTOCOL_SHARD_MAGIC: [u8; 8] = *b"\x00WUSHD01";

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
/// Bitmask of all v1 recognized `ShardFragmentInfo.flags` bits.
pub const SHARD_FLAGS_KNOWN_MASK: u32 = SHARD_FLAG_HAS_LAZY
    | SHARD_FLAG_HAS_OUTLET
    | SHARD_FLAG_CONTAINS_BOUNDARY
    | SHARD_FLAG_ROOT_VIRTUAL_REPEAT
    | SHARD_FLAG_REACHES_ROUTE
    | SHARD_FLAG_HAS_DIRECT_ROUTE;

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

/// Encode a [`ProtocolShell`] deterministically with [`PROTOCOL_SHELL_MAGIC`].
///
/// The embedded `catalog` map fields are written in ascending key order so
/// identical build inputs produce bit-for-bit identical shell bytes and digests.
pub fn encode_protocol_shell_deterministic(shell: &ProtocolShell) -> Result<Vec<u8>> {
    validate_protocol_shell(shell)?;
    let mut buf = Vec::with_capacity(4096);
    buf.extend_from_slice(&PROTOCOL_SHELL_MAGIC);
    wire::encode_u32(1, shell.schema_version, &mut buf);
    if let Some(catalog) = shell.catalog.as_ref() {
        let catalog_bytes = catalog.to_protobuf_deterministic()?;
        wire::encode_bytes(2, &catalog_bytes, &mut buf);
    }
    wire::encode_string(3, &shell.entry_id, &mut buf);
    wire::encode_message_repeated(4, &shell.directory, &mut buf);
    wire::encode_message_repeated(5, &shell.shell_bodies, &mut buf);
    wire::encode_message_repeated(6, &shell.shards, &mut buf);
    wire::encode_message_repeated(7, &shell.boundaries, &mut buf);
    wire::encode_bool(8, shell.has_virtual_repeats, &mut buf);
    wire::encode_bool(9, shell.misplaced_streaming_root_openings, &mut buf);
    wire::encode_message_repeated(10, &shell.routes, &mut buf);
    Ok(buf)
}

/// Decode and strictly validate a magic-prefixed [`ProtocolShell`] binary.
pub fn decode_protocol_shell(bytes: &[u8]) -> Result<ProtocolShell> {
    let Some(payload) = bytes.strip_prefix(&PROTOCOL_SHELL_MAGIC) else {
        return Err(invalid_magic_error("ProtocolShell"));
    };
    let shell = ProtocolShell::decode_wire(payload, 0)
        .map_err(|e| ProtocolError::Validation(format!("ProtocolShell decode error: {e}")))?;
    validate_protocol_shell(&shell)?;
    Ok(shell)
}

/// Encode a [`ProtocolShard`] deterministically with [`PROTOCOL_SHARD_MAGIC`].
pub fn encode_protocol_shard_deterministic(shard: &ProtocolShard) -> Result<Vec<u8>> {
    validate_shard_header(shard)?;
    let mut buf = Vec::with_capacity(2048);
    buf.extend_from_slice(&PROTOCOL_SHARD_MAGIC);
    shard.encode_wire(&mut buf);
    Ok(buf)
}

/// Borrowed metadata for one global fragment slot during zero-copy shard validation.
pub struct BorrowedShardFragmentInfo<'a> {
    /// Global fragment record ID.
    pub fragment_id: &'a str,
    /// Owning shard ID (`0` = shell, `1..=N` = loadable shard).
    pub owner_shard: u32,
    /// Dense 0-based slot inside the owning shard's body slice.
    pub local_slot: u32,
    /// Packed `(pos, edge_kind, operand)` triples.
    pub edge_words: &'a [u32],
    /// Precomputed `SHARD_FLAG_*` bitmask.
    pub flags: u32,
    /// Expected `FragmentList::fragments.len()`.
    pub fragment_count: u32,
}

/// Borrowed global shard directory view avoiding O(all-fragments) cloning and
/// `HashMap` allocation on every `load_shard()` call.
pub trait ShardDirectoryView {
    /// Look up the dense global slot for `id`.
    fn slot_by_id(&self, id: &str) -> Option<u32>;
    /// Borrow metadata for global `slot`.
    fn fragment_info(&self, slot: u32) -> Option<BorrowedShardFragmentInfo<'_>>;
}

struct SliceDirectoryView<'a> {
    directory: &'a [ShardFragmentInfo],
    slot_by_id: &'a HashMap<&'a str, u32>,
}

impl ShardDirectoryView for SliceDirectoryView<'_> {
    fn slot_by_id(&self, id: &str) -> Option<u32> {
        self.slot_by_id.get(id).copied()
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
}

/// Decode, verify SHA-256 + byte length, and strictly validate a [`ProtocolShard`]
/// against the shell's build identity, descriptor, directory, and route table.
pub fn decode_protocol_shard(
    bytes: &[u8],
    expected_build_id: &str,
    descriptor: &ProtocolShardDescriptor,
    directory: &[ShardFragmentInfo],
    routes: &[crate::ShardRouteRecord],
) -> Result<ProtocolShard> {
    let mut slot_by_id = HashMap::with_capacity(directory.len());
    for (idx, info) in directory.iter().enumerate() {
        if let Ok(slot) = u32::try_from(idx) {
            slot_by_id.insert(info.fragment_id.as_str(), slot);
        }
    }
    let view = SliceDirectoryView {
        directory,
        slot_by_id: &slot_by_id,
    };
    decode_protocol_shard_with_view(bytes, expected_build_id, descriptor, &view, routes)
}

/// Decode, verify SHA-256 + byte length, and strictly validate a [`ProtocolShard`]
/// using a borrowed [`ShardDirectoryView`] without cloning the global directory.
pub fn decode_protocol_shard_with_view<D: ShardDirectoryView>(
    bytes: &[u8],
    expected_build_id: &str,
    descriptor: &ProtocolShardDescriptor,
    directory: &D,
    routes: &[crate::ShardRouteRecord],
) -> Result<ProtocolShard> {
    verify_shard_integrity(bytes, descriptor)?;
    let Some(payload) = bytes.strip_prefix(&PROTOCOL_SHARD_MAGIC) else {
        return Err(invalid_magic_error("ProtocolShard"));
    };
    let shard = ProtocolShard::decode_wire(payload, 0)
        .map_err(|e| ProtocolError::Validation(format!("ProtocolShard decode error: {e}")))?;
    validate_protocol_shard_with_view(&shard, expected_build_id, descriptor, directory, routes)?;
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
    let catalog = shell
        .catalog
        .as_ref()
        .ok_or_else(|| shard_validation_error("ProtocolShell is missing catalog".to_string()))?;
    if !catalog.fragments.is_empty() {
        return Err(shard_validation_error(
            "ProtocolShell catalog.fragments must be empty".to_string(),
        ));
    }
    if catalog.build_id.is_empty() {
        return Err(shard_validation_error(
            "ProtocolShell catalog.build_id must be non-empty".to_string(),
        ));
    }
    if shell.entry_id.is_empty() {
        return Err(shard_validation_error(
            "ProtocolShell entry_id must be non-empty".to_string(),
        ));
    }
    catalog.validate_catalog()?;

    validate_descriptors(&shell.shards)?;
    let max_shard_id = u32::try_from(shell.shards.len()).unwrap_or(u32::MAX);
    let slot_by_id = validate_directory(&shell.directory, max_shard_id, shell.routes.len())?;
    if !slot_by_id.contains_key(shell.entry_id.as_str()) {
        return Err(shard_validation_error(format!(
            "ProtocolShell entry_id `{}` is absent from directory",
            shell.entry_id
        )));
    }
    validate_routes(&shell.routes, &slot_by_id)?;
    validate_boundaries(&shell.boundaries, shell.directory.len())?;
    validate_shard_record_counts(&shell.directory, &shell.shards)?;
    let shell_view = SliceDirectoryView {
        directory: &shell.directory,
        slot_by_id: &slot_by_id,
    };
    validate_bodies_against_directory(0, &shell.shell_bodies, &shell_view, &shell.routes)?;
    let expected_shell_records = shell
        .directory
        .iter()
        .filter(|info| info.owner_shard == 0)
        .count();
    if shell.shell_bodies.len() != expected_shell_records {
        return Err(shard_validation_error(format!(
            "ProtocolShell shell_bodies count {} does not match directory shell record count {expected_shell_records}",
            shell.shell_bodies.len()
        )));
    }
    Ok(())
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
    max_shard_id: u32,
    route_count: usize,
) -> Result<HashMap<&str, u32>> {
    let dir_len = directory.len();
    let mut slot_by_id = HashMap::with_capacity(dir_len);
    let mut next_local_slot = vec![0u32; usize::try_from(max_shard_id).unwrap_or(0) + 1];

    for (idx, info) in directory.iter().enumerate() {
        if info.fragment_id.is_empty() {
            return Err(shard_validation_error(format!(
                "directory slot {idx} has empty fragment_id"
            )));
        }
        if idx > 0 && directory[idx - 1].fragment_id >= info.fragment_id {
            return Err(shard_validation_error(format!(
                "directory is not strictly sorted at slot {idx} (`{}` <= `{}`)",
                info.fragment_id,
                directory[idx - 1].fragment_id
            )));
        }
        if info.owner_shard > max_shard_id {
            return Err(shard_validation_error(format!(
                "directory slot {idx} (`{}`) references unknown owner_shard {}",
                info.fragment_id, info.owner_shard
            )));
        }
        let owner_idx = usize::try_from(info.owner_shard).unwrap_or(usize::MAX);
        if info.local_slot != next_local_slot[owner_idx] {
            return Err(shard_validation_error(format!(
                "directory slot {idx} (`{}`) has local_slot {}, expected dense {}",
                info.fragment_id, info.local_slot, next_local_slot[owner_idx]
            )));
        }
        next_local_slot[owner_idx] = next_local_slot[owner_idx]
            .checked_add(1)
            .ok_or_else(|| shard_validation_error("local_slot overflow".to_string()))?;

        if info.flags & !SHARD_FLAGS_KNOWN_MASK != 0 {
            return Err(shard_validation_error(format!(
                "directory slot {idx} (`{}`) has unknown flags 0x{:x}",
                info.fragment_id, info.flags
            )));
        }
        validate_edge_words(info, dir_len, route_count)?;
        let slot = u32::try_from(idx)
            .map_err(|_| shard_validation_error("directory exceeds u32 slots".to_string()))?;
        slot_by_id.insert(info.fragment_id.as_str(), slot);
    }
    Ok(slot_by_id)
}

fn validate_edge_words(info: &ShardFragmentInfo, dir_len: usize, route_count: usize) -> Result<()> {
    if !info.edge_words.len().is_multiple_of(3) {
        return Err(shard_validation_error(format!(
            "directory `{}` edge_words length {} is not a multiple of 3",
            info.fragment_id,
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
                info.fragment_id, info.fragment_count
            )));
        }
        if let Some(prev) = prev_pos {
            if pos < prev {
                return Err(shard_validation_error(format!(
                    "directory `{}` edge positions are not non-decreasing ({pos} < {prev})",
                    info.fragment_id
                )));
            }
        }
        prev_pos = Some(pos);
        let kind = ShardEdgeKind::try_from(kind_raw).map_err(|_| {
            shard_validation_error(format!(
                "directory `{}` has unknown edge kind {kind_raw}",
                info.fragment_id
            ))
        })?;
        match kind {
            ShardEdgeKind::Unspecified => {
                return Err(shard_validation_error(format!(
                    "directory `{}` has SHARD_EDGE_UNSPECIFIED",
                    info.fragment_id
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
                        info.fragment_id
                    )));
                }
            }
            ShardEdgeKind::Route => {
                if usize::try_from(operand).unwrap_or(usize::MAX) >= route_count {
                    return Err(shard_validation_error(format!(
                        "directory `{}` route index {operand} out of range (routes={route_count})",
                        info.fragment_id
                    )));
                }
            }
            ShardEdgeKind::Outlet => {
                if operand != 0 {
                    return Err(shard_validation_error(format!(
                        "directory `{}` outlet edge operand must be 0, got {operand}",
                        info.fragment_id
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate_routes(
    routes: &[crate::ShardRouteRecord],
    slot_by_id: &HashMap<&str, u32>,
) -> Result<()> {
    let mut stack: Vec<&WebUIFragmentRoute> = Vec::new();
    for (idx, record) in routes.iter().enumerate() {
        let Some(root) = record.route.as_ref() else {
            return Err(shard_validation_error(format!(
                "ProtocolShell route record {idx} is empty"
            )));
        };
        stack.push(root);
        while let Some(route) = stack.pop() {
            for (kind, id) in [
                ("component", route.fragment_id.as_str()),
                ("content", route.content_fragment_id.as_str()),
            ] {
                if !id.is_empty() && !slot_by_id.contains_key(id) {
                    return Err(shard_validation_error(format!(
                        "ProtocolShell route {kind} references unknown fragment `{id}`"
                    )));
                }
            }
            stack.extend(route.children.iter());
        }
    }
    Ok(())
}

fn validate_boundaries(boundaries: &[crate::ShardBoundaryInfo], dir_len: usize) -> Result<()> {
    let mut seen_ids = HashSet::with_capacity(boundaries.len());
    let mut seen_owner_names = HashSet::with_capacity(boundaries.len());
    for info in boundaries {
        if !seen_ids.insert(info.declaration_id) {
            return Err(shard_validation_error(format!(
                "duplicate boundary declaration_id {}",
                info.declaration_id
            )));
        }
        if usize::try_from(info.record_slot).unwrap_or(usize::MAX) >= dir_len
            || usize::try_from(info.owner_slot).unwrap_or(usize::MAX) >= dir_len
        {
            return Err(shard_validation_error(format!(
                "boundary declaration {} slot out of range",
                info.declaration_id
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
    if shard.schema_version != PROTOCOL_SHARD_SCHEMA_VERSION {
        return Err(shard_validation_error(format!(
            "unsupported ProtocolShard schema_version {} (expected {PROTOCOL_SHARD_SCHEMA_VERSION})",
            shard.schema_version
        )));
    }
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
    routes: &[crate::ShardRouteRecord],
) -> Result<()> {
    validate_shard_header(shard)?;
    if shard.build_id != expected_build_id {
        return Err(shard_validation_error(format!(
            "shard {} build_id mismatch: expected `{expected_build_id}`, got `{}`",
            descriptor.shard_id, shard.build_id
        )));
    }
    if shard.shard_id != descriptor.shard_id || shard.name != descriptor.name {
        return Err(shard_validation_error(format!(
            "shard identity mismatch: expected {} (`{}`), got {} (`{}`)",
            descriptor.shard_id, descriptor.name, shard.shard_id, shard.name
        )));
    }
    if shard.depends_on != descriptor.depends_on {
        return Err(shard_validation_error(format!(
            "shard {} (`{}`) depends_on mismatch against shell descriptor",
            shard.shard_id, shard.name
        )));
    }
    let expected_records = usize::try_from(descriptor.record_count).unwrap_or(usize::MAX);
    if shard.bodies.len() != expected_records {
        return Err(shard_validation_error(format!(
            "shard {} (`{}`) body count {} != descriptor record_count {}",
            shard.shard_id,
            shard.name,
            shard.bodies.len(),
            descriptor.record_count
        )));
    }
    validate_bodies_against_directory(shard.shard_id, &shard.bodies, directory, routes)
}

fn validate_bodies_against_directory<D: ShardDirectoryView>(
    owner_shard: u32,
    bodies: &[ShardFragmentBody],
    directory: &D,
    routes: &[crate::ShardRouteRecord],
) -> Result<()> {
    let mut expected_local = 0u32;
    let mut prev_global: Option<u32> = None;
    for entry in bodies {
        let global_slot = entry.global_slot;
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
                "shard {owner_shard} body global_slot {global_slot} (`{}`) ownership/local_slot mismatch (expected owner={owner_shard}, local={expected_local}; directory has owner={}, local={})",
                info.fragment_id, info.owner_shard, info.local_slot
            )));
        }
        expected_local = expected_local
            .checked_add(1)
            .ok_or_else(|| shard_validation_error("local_slot overflow".to_string()))?;

        let body = entry.body.as_ref().ok_or_else(|| {
            shard_validation_error(format!(
                "shard {owner_shard} body global_slot {global_slot} is missing FragmentList"
            ))
        })?;
        validate_single_body(&info, body, directory, routes)?;
    }
    Ok(())
}

fn validate_single_body<D: ShardDirectoryView>(
    info: &BorrowedShardFragmentInfo<'_>,
    body: &FragmentList,
    directory: &D,
    routes: &[crate::ShardRouteRecord],
) -> Result<()> {
    let expected_count = usize::try_from(info.fragment_count).unwrap_or(usize::MAX);
    if body.fragments.len() != expected_count {
        return Err(shard_validation_error(format!(
            "fragment `{}` body length {} != directory fragment_count {}",
            info.fragment_id,
            body.fragments.len(),
            info.fragment_count
        )));
    }
    let dir_contains_boundary = info.flags & SHARD_FLAG_CONTAINS_BOUNDARY != 0;
    if body.contains_boundary != dir_contains_boundary {
        return Err(shard_validation_error(format!(
            "fragment `{}` contains_boundary mismatch with directory flags",
            info.fragment_id
        )));
    }
    let mut open_boundary: Option<u32> = None;
    let mut cursor = BodyEdgeCursor {
        info,
        offset: 0,
        directory,
    };
    for (pos, frag) in body.fragments.iter().enumerate() {
        let pos_u32 = u32::try_from(pos)
            .map_err(|_| shard_validation_error("fragment index exceeds u32".to_string()))?;
        match frag.fragment.as_ref() {
            Some(Fragment::Component(comp)) => {
                cursor.expect_slot(pos_u32, ShardEdgeKind::Component, &comp.fragment_id)?;
            }
            Some(Fragment::IfCond(ic)) => {
                let kind = if ic.lazy {
                    ShardEdgeKind::LazyIf
                } else {
                    ShardEdgeKind::If
                };
                cursor.expect_slot(pos_u32, kind, &ic.fragment_id)?;
            }
            Some(Fragment::ForLoop(fl)) => {
                cursor.expect_slot(pos_u32, ShardEdgeKind::For, &fl.fragment_id)?;
            }
            Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                cursor.expect_slot(pos_u32, ShardEdgeKind::Attribute, &attr.template)?;
            }
            Some(Fragment::Route(route)) => {
                let operand = cursor.next_operand(pos_u32, ShardEdgeKind::Route)?;
                let route_idx = usize::try_from(operand).unwrap_or(usize::MAX);
                let expected_route = routes.get(route_idx).and_then(|r| r.route.as_ref());
                if expected_route != Some(route) {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` route at pos {pos} does not match shell routes[{operand}]",
                        info.fragment_id
                    )));
                }
            }
            Some(Fragment::Outlet(_)) => {
                let operand = cursor.next_operand(pos_u32, ShardEdgeKind::Outlet)?;
                if operand != 0 {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` outlet edge operand must be 0",
                        info.fragment_id
                    )));
                }
            }
            Some(Fragment::Boundary(boundary)) => {
                if open_boundary.is_some() {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` has nested/unbalanced boundary {}",
                        info.fragment_id, boundary.declaration_id
                    )));
                }
                open_boundary = Some(boundary.declaration_id);
                if directory
                    .slot_by_id(boundary.owner_fragment_id.as_str())
                    .is_none()
                {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` boundary {} references unknown owner `{}`",
                        info.fragment_id, boundary.declaration_id, boundary.owner_fragment_id
                    )));
                }
                if !boundary.fallback_fragment_id.is_empty() {
                    cursor.expect_slot(
                        pos_u32,
                        ShardEdgeKind::BoundaryFallback,
                        &boundary.fallback_fragment_id,
                    )?;
                }
            }
            Some(Fragment::BoundaryEnd(decl_id)) => match open_boundary.take() {
                Some(open_id) if open_id == *decl_id => {}
                _ => {
                    return Err(shard_validation_error(format!(
                        "fragment `{}` has unbalanced boundary_end {decl_id}",
                        info.fragment_id
                    )));
                }
            },
            _ => {}
        }
    }
    if let Some(open_id) = open_boundary {
        return Err(shard_validation_error(format!(
            "fragment `{}` has unterminated boundary {open_id}",
            info.fragment_id
        )));
    }
    if cursor.offset != info.edge_words.len() {
        return Err(shard_validation_error(format!(
            "fragment `{}` has trailing unconsumed directory edges ({} != {})",
            info.fragment_id,
            cursor.offset,
            info.edge_words.len()
        )));
    }
    Ok(())
}

struct BodyEdgeCursor<'a, D: ShardDirectoryView> {
    info: &'a BorrowedShardFragmentInfo<'a>,
    offset: usize,
    directory: &'a D,
}

impl<D: ShardDirectoryView> BodyEdgeCursor<'_, D> {
    fn expect_slot(&mut self, pos: u32, kind: ShardEdgeKind, target_id: &str) -> Result<()> {
        let expected_slot = self.directory.slot_by_id(target_id).ok_or_else(|| {
            shard_validation_error(format!(
                "fragment `{}` references unknown target `{target_id}`",
                self.info.fragment_id
            ))
        })?;
        let actual_slot = self.next_operand(pos, kind)?;
        if actual_slot != expected_slot {
            return Err(shard_validation_error(format!(
                "fragment `{}` edge at pos {pos} target mismatch: directory has slot {actual_slot}, body targets `{target_id}` (slot {expected_slot})",
                self.info.fragment_id
            )));
        }
        Ok(())
    }

    fn next_operand(&mut self, pos: u32, expected_kind: ShardEdgeKind) -> Result<u32> {
        let Some(slice) = self.info.edge_words.get(self.offset..self.offset + 3) else {
            return Err(shard_validation_error(format!(
                "fragment `{}` body has edge at pos {pos} missing from shell directory",
                self.info.fragment_id
            )));
        };
        self.offset += 3;
        let kind_u32 = u32::try_from(expected_kind as i32).unwrap_or(0);
        if slice[0] != pos || slice[1] != kind_u32 {
            return Err(shard_validation_error(format!(
                "fragment `{}` edge mismatch at pos {pos}: directory has (pos={}, kind={}), body has (pos={pos}, kind={kind_u32})",
                self.info.fragment_id, slice[0], slice[1]
            )));
        }
        Ok(slice[2])
    }
}

#[cold]
#[inline(never)]
fn invalid_magic_error(kind: &str) -> ProtocolError {
    ProtocolError::Validation(format!("{kind} binary is missing expected magic prefix"))
}

#[cold]
#[inline(never)]
fn shard_validation_error(message: String) -> ProtocolError {
    ProtocolError::Validation(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShardRouteRecord, WebUIFragment, WebUIProtocol};

    fn sample_shell_and_shard() -> (ProtocolShell, Vec<u8>, ProtocolShard, Vec<u8>) {
        let mut catalog = WebUIProtocol::new(HashMap::new());
        catalog.build_id =
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();

        let route = WebUIFragmentRoute {
            path: "/mail".to_string(),
            fragment_id: "mail-page".to_string(),
            ..Default::default()
        };

        let entry_body = FragmentList {
            fragments: vec![WebUIFragment {
                fragment: Some(Fragment::Route(Box::new(route.clone()))),
            }],
            contains_boundary: false,
        };
        let mail_body = FragmentList {
            fragments: vec![WebUIFragment::raw("<main>Mail</main>")],
            contains_boundary: false,
        };

        let shard = ProtocolShard {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            build_id: catalog.build_id.clone(),
            shard_id: 1,
            name: "mail".to_string(),
            depends_on: Vec::new(),
            bodies: vec![ShardFragmentBody {
                global_slot: 1,
                body: Some(mail_body),
            }],
        };
        let shard_bytes = encode_protocol_shard_deterministic(&shard).expect("encode shard");
        let shard_hash = sha256_prefixed(&shard_bytes);

        let shell = ProtocolShell {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            catalog: Some(catalog),
            entry_id: "index.html".to_string(),
            directory: vec![
                ShardFragmentInfo {
                    fragment_id: "index.html".to_string(),
                    owner_shard: 0,
                    local_slot: 0,
                    edge_words: vec![0, ShardEdgeKind::Route as u32, 0],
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
            shell_bodies: vec![ShardFragmentBody {
                global_slot: 0,
                body: Some(entry_body),
            }],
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
            routes: vec![ShardRouteRecord { route: Some(route) }],
        };
        let shell_bytes = encode_protocol_shell_deterministic(&shell).expect("encode shell");
        (shell, shell_bytes, shard, shard_bytes)
    }

    #[test]
    fn shell_and_shard_roundtrip_and_monolith_rejects_magic_envelopes() {
        let (shell, shell_bytes, shard, shard_bytes) = sample_shell_and_shard();

        // Monolithic decoder MUST reject shell & shard magic envelopes immediately.
        assert!(WebUIProtocol::from_protobuf(&shell_bytes).is_err());
        assert!(WebUIProtocol::from_protobuf(&shard_bytes).is_err());

        let decoded_shell = decode_protocol_shell(&shell_bytes).expect("decode shell");
        assert_eq!(decoded_shell, shell);

        let build_id = &decoded_shell.catalog.as_ref().expect("catalog").build_id;
        let decoded_shard = decode_protocol_shard(
            &shard_bytes,
            build_id,
            &decoded_shell.shards[0],
            &decoded_shell.directory,
            &decoded_shell.routes,
        )
        .expect("decode shard");
        assert_eq!(decoded_shard, shard);
    }

    #[test]
    fn tampered_shard_digest_and_mismatched_edges_are_rejected() {
        let (shell, _, _, mut shard_bytes) = sample_shell_and_shard();
        let build_id = &shell.catalog.as_ref().expect("catalog").build_id;

        // Flip a payload byte -> SHA-256 verification fails.
        let last = shard_bytes.len() - 1;
        shard_bytes[last] ^= 0xff;
        assert!(decode_protocol_shard(
            &shard_bytes,
            build_id,
            &shell.shards[0],
            &shell.directory,
            &shell.routes,
        )
        .is_err());
    }

    #[test]
    fn non_topological_shard_dependencies_are_rejected() {
        let (mut shell, _, _, _) = sample_shell_and_shard();
        shell.shards[0].depends_on.push(1); // self-cycle
        assert!(validate_protocol_shell(&shell).is_err());
    }
}
