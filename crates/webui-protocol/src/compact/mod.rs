// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compact `WUP2` binary wire format and flat runtime arena.
//!
//! Replaces Protobuf 3 nested messages and per-string heap allocations with:
//! - A single contiguous UTF-8 [`StringPool`] (`Box<str>` + `Box<[u32]>`).
//! - Dense numeric [`FragId`] / [`CompId`] slot indices (zero synthetic `if-*`/`for-*`/`attr-*` keys).
//! - A single flat 12-byte [`CompactOp`] arena (`Copy`, zero `Box`, zero `String`).
//! - Single-register short-circuiting condition bytecode (`cond_tape`).
//! - Flat CSR catalog tables for components, routes, boundaries, style closures,
//!   style chunks, client fragments, and hydration read plans.

pub mod cond_bytecode;
pub(crate) mod decode;
pub(crate) mod decode_tables;
#[cfg(feature = "compiler-ir")]
pub(crate) mod encode;
#[cfg(feature = "compiler-ir")]
pub(crate) mod encode_tables;
#[cfg(feature = "compiler-ir")]
pub mod raw_dedup;
pub mod shards;
pub mod string_pool;
#[cfg(feature = "compiler-ir")]
pub(crate) mod to_ir;
pub(crate) mod varint;
#[cfg(all(test, feature = "compiler-ir"))]
mod wire_tests;

pub use cond_bytecode::CondId;
pub use string_pool::{StrId, StringPool};

use crate::enums::{
    ComponentWorkPolicy, CssStrategy, InitialStateStrategy, StateProjectionMode, VirtualAnchor,
    VirtualContainerKind, VirtualMode,
};
use crate::i18n::MessageArgKind;

/// Monolithic `WUP2` binary magic header (leading `0x00` rejects v1 readers).
pub const PROTOCOL_V2_MAGIC: [u8; 8] = *b"\x00WUPR002";
/// Route-split `WUP2` shell magic header (Step 3 composition).
pub const PROTOCOL_SHELL_V2_MAGIC: [u8; 8] = *b"\x00WUSHL02";
/// Route-split `WUP2` shard magic header (Step 3 composition).
pub const PROTOCOL_SHARD_V2_MAGIC: [u8; 8] = *b"\x00WUSHD02";
/// Current `WUP2` binary format version for monolithic `WUPR002` and shard `WUSHD02`.
pub const PROTOCOL_V2_VERSION: u16 = 4;
/// Current `WUP2` binary format version for route-split shell `WUSHL02`.
pub const PROTOCOL_SHELL_V2_VERSION: u16 = 6;

// ── Section IDs (strictly ascending in WUP2 streams) ────────────────────
pub(crate) const SEC_HEADER: u8 = 0x01;
pub(crate) const SEC_BODY_BLOCK: u8 = 0x02;
pub(crate) const SEC_NAMED_ROOTS: u8 = 0x03;
pub(crate) const SEC_COMPONENTS: u8 = 0x04;
pub(crate) const SEC_ROUTES: u8 = 0x05;
pub(crate) const SEC_BOUNDARIES: u8 = 0x06;
pub(crate) const SEC_TOKENS: u8 = 0x07;
pub(crate) const SEC_MODULE_PRELOADS: u8 = 0x08;
pub(crate) const SEC_STYLE_CLOSURES: u8 = 0x09;
pub(crate) const SEC_STYLE_CHUNKS: u8 = 0x0A;
pub(crate) const SEC_CLIENT_FRAGS: u8 = 0x0B;
pub(crate) const SEC_HYDRATION_READS: u8 = 0x0C;
pub(crate) const SEC_ASSET_STYLE_PRELOADS: u8 = 0x0D;
pub(crate) const SEC_SHARD_HEADER: u8 = 0x10;
pub(crate) const SEC_SHELL_META: u8 = 0x11;

// ── `op_tape` opcodes ───────────────────────────────────────────────────
pub(crate) const OP_RAW: u8 = 0x01;
pub(crate) const OP_SIGNAL_BASE: u8 = 0x02; // 0x02..=0x05 (bits: raw=1, raw_text=2)
pub(crate) const OP_COMPONENT: u8 = 0x06;
pub(crate) const OP_COMPONENT_STYLE_SRC: u8 = 0x07;
pub(crate) const OP_FOR: u8 = 0x08;
pub(crate) const OP_FOR_VIRTUAL: u8 = 0x09;
pub(crate) const OP_IF: u8 = 0x0A;
pub(crate) const OP_IF_LAZY: u8 = 0x0B;
pub(crate) const OP_PLUGIN: u8 = 0x0D;
pub(crate) const OP_ROUTE: u8 = 0x0E;
pub(crate) const OP_OUTLET: u8 = 0x0F;
pub(crate) const OP_OUTLET_STYLE_SRC: u8 = 0x10;
pub(crate) const OP_BOUNDARY: u8 = 0x11;
pub(crate) const OP_BOUNDARY_END: u8 = 0x12;
pub(crate) const OP_MESSAGE: u8 = 0x13;
// 01xxxxxx carries the high six bits of a 14-bit raw string ID.
pub(crate) const OP_RAW_SHORT: u8 = 0x40;
pub(crate) const OP_RAW_SHORT_MAX: u8 = 0x7f;
#[cfg(feature = "compiler-ir")]
pub(crate) const SHORT_RAW_LIMIT: u32 = 1 << 14;
// 1xxxxxxx carries the seven attribute flag and operand-presence bits.
pub(crate) const OP_ATTR: u8 = 0x80;

// ── Message argument kind wire tags (`OP_MESSAGE`) ──────────────────────
pub(crate) const MSG_ARG_KIND_PATH: u8 = 0;
pub(crate) const MSG_ARG_KIND_TEXT: u8 = 1;
pub(crate) const MSG_ARG_KIND_NUMBER: u8 = 2;

// ── Per-slot precomputed flags (`CompactBodyBlock.slot_flags`) ──────────
pub const SLOT_FLAG_CONTAINS_BOUNDARY: u8 = 1 << 0;
pub const SLOT_FLAG_HAS_ROUTES: u8 = 1 << 1;
pub const SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR: u8 = 1 << 2;
/// Sentinel slot emitted only for dangling target IDs in malformed/test protocols
/// so runtime reports `MissingFragment(exact_name)` and `to_ir()` stays lossless.
pub const SLOT_FLAG_MISSING: u8 = 1 << 3;
/// Precomputed bit indicating this slot has an entry in `CompactProtocol.named_roots`
/// so `slot_name(slot)` rejects unnamed `<if>`/`<for>` slots in O(1) without scanning.
pub const SLOT_FLAG_NAMED: u8 = 1 << 4;
pub(crate) const SLOT_FLAGS_WIRE_MASK: u8 = SLOT_FLAG_CONTAINS_BOUNDARY
    | SLOT_FLAG_HAS_ROUTES
    | SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR
    | SLOT_FLAG_MISSING
    | SLOT_FLAG_NAMED;

// ── Signal flags (`CompactOp::Signal.flags`) ────────────────────────────
pub const SIGNAL_FLAG_RAW: u8 = 1 << 0;
pub const SIGNAL_FLAG_RAW_TEXT_CONTEXT: u8 = 1 << 1;

// ── Attribute flags (`CompactOp::Attribute.flags` & wire) ───────────────
pub const ATTR_FLAG_COMPLEX: u8 = 1 << 0;
pub const ATTR_FLAG_START: u8 = 1 << 1;
pub const ATTR_FLAG_SKIP: u8 = 1 << 2;
pub const ATTR_FLAG_RAW_VALUE: u8 = 1 << 3;
// In wire `OP_ATTR`: bits 4..=6 are presence bits (has_value, has_template, has_cond).
pub(crate) const ATTR_WIRE_HAS_VALUE: u8 = 1 << 4;
pub(crate) const ATTR_WIRE_HAS_TEMPLATE: u8 = 1 << 5;
pub(crate) const ATTR_WIRE_HAS_COND: u8 = 1 << 6;
// In memory `CompactOp::Attribute.flags`: bits 4..=5 encode the sole operand kind.
pub const ATTR_KIND_MASK: u8 = 0b0011_0000;
pub const ATTR_KIND_EMPTY: u8 = 0 << 4;
pub const ATTR_KIND_VALUE: u8 = 1 << 4;
pub const ATTR_KIND_TEMPLATE: u8 = 2 << 4;
pub const ATTR_KIND_COND: u8 = 3 << 4;

// ── Route flags ─────────────────────────────────────────────────────────
pub const ROUTE_FLAG_EXACT: u8 = 1 << 0;
pub const ROUTE_FLAG_KEEP_ALIVE: u8 = 1 << 1;
pub const ROUTE_FLAG_STREAMING_STYLE_SOURCE: u8 = 1 << 2;

// ── Boundary flags ──────────────────────────────────────────────────────
pub const BOUNDARY_FLAG_MAY_REPEAT: u8 = 1 << 0;
pub const BOUNDARY_FLAG_DEFERRABLE: u8 = 1 << 1;

/// Dense fragment slot index (`0..slot_count`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FragId(pub u32);

impl FragId {
    /// Sentinel for an absent fragment reference.
    pub const NONE: Self = Self(u32::MAX);

    #[inline]
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }
}

/// Dense component catalog index (`0..components.len()`, sorted by tag name).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CompId(pub u32);

impl CompId {
    /// Sentinel for a fragment target without a `ComponentData` entry.
    pub const NONE: Self = Self(u32::MAX);

    #[inline]
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }
}

/// Flat 12-byte `Copy` fragment instruction stored in a single contiguous arena.
///
/// Zero `Box`, zero `String`, zero `Vec`; identical 12-byte layout on both
/// 32-bit (`wasm32`) and 64-bit native targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactOp {
    Raw(StrId),
    Signal {
        value: StrId,
        flags: u8,
    },
    Component {
        target: FragId,
        comp: CompId,
        streaming_style_source: bool,
    },
    ForLoop(u32),
    IfCond {
        cond: CondId,
        target: FragId,
        lazy: bool,
    },
    Attribute {
        name: StrId,
        operand: u32,
        flags: u8,
    },
    AttributeExt(u32),
    Plugin {
        start: u32,
        len: u32,
    },
    Route(u32),
    Outlet {
        streaming_style_source: bool,
    },
    Boundary {
        idx: u32,
        end_offset: u32,
    },
    BoundaryEnd(u32),
    /// Index into `CompactBodyBlock.messages`.
    Message(u32),
}

// Hard layout invariant on both wasm32 and 64-bit native targets.
const _: () = assert!(std::mem::size_of::<CompactOp>() == 12);

/// Side-table record for localized messages (`CompactOp::Message(idx)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactMessage {
    pub slot: u32,
    pub key: StrId,
    pub args_start: u32,
    pub args_len: u32,
}

/// Side-table argument record for a [`CompactMessage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactMessageArg {
    pub name: StrId,
    pub kind: MessageArgKind,
    pub value: StrId,
}

/// Side-table record for `<for>` loops (`CompactOp::ForLoop(idx)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactForLoop {
    pub item: StrId,
    pub collection: StrId,
    pub target: FragId,
    /// Index into `CompactBodyBlock.virtual_configs`, or `u32::MAX` for ordinary loops.
    pub virtual_config: u32,
}

/// Rare multi-operand attribute fallback (`CompactOp::AttributeExt(idx)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAttrExt {
    pub name: StrId,
    pub value: StrId,
    pub template: FragId,
    pub cond: CondId,
    pub flags: u8,
}

/// Compact virtualized `<for>` configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompactVirtualConfig {
    pub mode: VirtualMode,
    pub anchor: VirtualAnchor,
    pub container_kind: VirtualContainerKind,
    pub is_aria_grid: bool,
    pub row_size: f64,
    pub column_size: f64,
    pub table_cols: u32,
    pub columns_literal: u32,
    pub columns_path: StrId,
    pub count_path: StrId,
    pub start_path: StrId,
    pub sticky_condition: CondId,
    pub row_unit: StrId,
    pub column_unit: StrId,
    pub ssr_window_rows: Option<u32>,
}

/// Reusable self-contained compact fragment-body arena.
///
/// Shared identically by monolithic [`CompactProtocol`], Step 3 `ProtocolShellV2`
/// (shell bodies), and every `ProtocolShardV2` (local string/cond pools freed on
/// shard eviction in ~8 allocator frees).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CompactBodyBlock {
    pub strings: StringPool,
    /// For raw attribute `StrId(1..=K)`, `prop_name_overrides[id - 1]` gives
    /// its precomputed camelCase component prop `StrId`.
    pub prop_name_overrides: Box<[StrId]>,
    /// Length `local_slot_count + 1` (empty when `local_slot_count == 0`).
    pub slot_offsets: Box<[u32]>,
    pub slot_flags: Box<[u8]>,
    pub ops: Box<[CompactOp]>,
    pub for_loops: Box<[CompactForLoop]>,
    pub attr_ext: Box<[CompactAttrExt]>,
    pub messages: Box<[CompactMessage]>,
    pub message_args: Box<[CompactMessageArg]>,
    pub cond_tape: Box<[u8]>,
    /// Length `cond_count + 1` (empty when `cond_count == 0`).
    pub cond_offsets: Box<[u32]>,
    pub plugin_blob: Box<[u8]>,
    pub virtual_configs: Box<[CompactVirtualConfig]>,
}

impl CompactBodyBlock {
    /// Number of fragment slots stored in this block.
    #[inline]
    #[must_use]
    pub fn slot_count(&self) -> usize {
        self.slot_offsets.len().saturating_sub(1)
    }

    /// Borrow the flat [`CompactOp`] slice for `local_slot`.
    #[inline]
    #[must_use]
    pub fn slot_ops(&self, local_slot: usize) -> &[CompactOp] {
        let (Some(&start), Some(&end)) = (
            self.slot_offsets.get(local_slot),
            self.slot_offsets.get(local_slot + 1),
        ) else {
            return &[];
        };
        self.ops.get(start as usize..end as usize).unwrap_or(&[])
    }

    /// Borrow precomputed flags for `local_slot`.
    #[inline]
    #[must_use]
    pub fn slot_flags(&self, local_slot: usize) -> u8 {
        self.slot_flags.get(local_slot).copied().unwrap_or(0)
    }

    /// Resolve a string from this block's local [`StringPool`].
    #[inline]
    #[must_use]
    pub fn str(&self, id: StrId) -> &str {
        self.strings.get(id)
    }

    /// O(1) precomputed camelCase component prop name for an attribute `name`.
    #[inline]
    #[must_use]
    pub fn prop_name(&self, raw_name: StrId) -> &str {
        let id = if raw_name.0 != 0 && (raw_name.0 as usize) <= self.prop_name_overrides.len() {
            self.prop_name_overrides[(raw_name.0 - 1) as usize]
        } else {
            raw_name
        };
        self.strings.get(id)
    }

    /// Borrow the validated condition bytecode slice for `cond`.
    #[inline]
    #[must_use]
    pub fn cond_slice(&self, cond: CondId) -> Option<&[u8]> {
        if cond.is_none() {
            return None;
        }
        let idx = cond.0 as usize;
        let start = *self.cond_offsets.get(idx)? as usize;
        let end = *self.cond_offsets.get(idx + 1)? as usize;
        self.cond_tape.get(start..end)
    }

    /// Borrow opaque plugin bytes for a `CompactOp::Plugin` entry.
    #[inline]
    #[must_use]
    pub fn plugin_bytes(&self, start: u32, len: u32) -> &[u8] {
        let s = start as usize;
        let e = s.saturating_add(len as usize);
        self.plugin_blob.get(s..e).unwrap_or(&[])
    }

    /// Borrow the argument slice for a [`CompactMessage`] entry.
    #[inline]
    #[must_use]
    pub fn message_args(&self, message: &CompactMessage) -> &[CompactMessageArg] {
        let s = message.args_start as usize;
        let e = s.saturating_add(message.args_len as usize);
        self.message_args.get(s..e).unwrap_or(&[])
    }

    pub(crate) fn message_live_mask(&self, message: &CompactMessage) -> crate::Result<u16> {
        const _: () = assert!(crate::i18n::MAX_MESSAGE_ARGS <= u16::BITS as usize);
        let args_len = message.args_len as usize;
        if args_len > crate::i18n::MAX_MESSAGE_ARGS {
            return Err(message_mask_error(format!(
                "message slot {} has {args_len} args (max {})",
                message.slot,
                crate::i18n::MAX_MESSAGE_ARGS
            )));
        }
        let start = message.args_start as usize;
        let end = start.checked_add(args_len).ok_or_else(|| {
            message_mask_error(format!("message slot {} args span overflow", message.slot))
        })?;
        let args = self.message_args.get(start..end).ok_or_else(|| {
            message_mask_error(format!("message slot {} args out of range", message.slot))
        })?;
        let mut mask = 0u16;
        for (idx, arg) in args.iter().enumerate() {
            if arg.kind == MessageArgKind::Path {
                mask |= 1u16 << idx;
            }
        }
        Ok(mask)
    }

    // The two passes borrow the same immutable monolithic or split build.
    pub(crate) fn message_masks_from_bodies<'a, I>(bodies: I) -> crate::Result<Box<[u16]>>
    where
        I: IntoIterator<Item = &'a Self>,
        I::IntoIter: Clone,
    {
        let iter = bodies.into_iter();
        let mut total_sites = 0usize;
        let mut max_slot = 0u32;
        for body in iter.clone() {
            total_sites = total_sites
                .checked_add(body.messages.len())
                .ok_or_else(|| {
                    message_mask_error("message site count overflows usize".to_string())
                })?;
            for message in &body.messages {
                if message.slot > max_slot {
                    max_slot = message.slot;
                }
            }
        }
        if total_sites == 0 {
            return Ok(Box::default());
        }
        let max_slot_usize = usize::try_from(max_slot).map_err(|_| {
            message_mask_error(format!(
                "message slot index {max_slot} overflows table length"
            ))
        })?;
        // In a dense 0..len table, every slot has at least one site, so len <= total_sites.
        if max_slot_usize >= total_sites {
            return Err(message_mask_error(format!(
                "sparse message slots: max slot {max_slot} >= total message sites {total_sites}"
            )));
        }
        let len = max_slot_usize + 1;
        let mut masks = vec![0u16; len];
        let mut seen = vec![0u64; len.div_ceil(64)];
        let mut unique_slots = 0usize;

        for body in iter {
            for message in &body.messages {
                let slot = message.slot as usize;
                let mask = body.message_live_mask(message)?;
                let word = &mut seen[slot >> 6];
                let bit = 1u64 << (slot & 63);
                if (*word & bit) != 0 {
                    let prev = masks[slot];
                    if prev != mask {
                        return Err(message_mask_error(format!(
                            "conflicting live-operand masks for message slot {}: 0x{prev:04x} vs 0x{mask:04x}",
                            message.slot
                        )));
                    }
                } else {
                    *word |= bit;
                    masks[slot] = mask;
                    unique_slots += 1;
                }
            }
        }
        if unique_slots != len {
            return Err(message_mask_error(format!(
                "sparse message slots: found {unique_slots} unique slot(s) for range 0..{len}"
            )));
        }
        Ok(masks.into_boxed_slice())
    }

    /// Derive the live-operand masks for a monolithic build. Each bit marks
    /// a state path at that original argument position. All uses of a slot
    /// must agree, and slot indices must be dense and zero-based.
    #[must_use = "validate the locale against the server slot contract"]
    pub fn message_masks(&self) -> crate::Result<Box<[u16]>> {
        Self::message_masks_from_bodies(std::iter::once(self))
    }
}

#[cold]
#[inline(never)]
fn message_mask_error(message: String) -> crate::ProtocolError {
    crate::ProtocolError::Validation(message)
}

/// Dense component catalog entry (sorted by `tag`; index == [`CompId`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactComponent {
    pub tag: StrId,
    pub template: StrId,
    pub css: StrId,
    pub css_href: StrId,
    /// Packed 14-bit component metadata flags:
    /// - bits 0..=1: `hydration_mode` (0=None, 1=Keys, 2=All)
    /// - bits 2..=3: `navigation_mode` (0=Unset, 1=None, 2=Keys, 3=All)
    /// - bit 4: `uses_shadow_dom`
    /// - bits 5..=7: `work_policy` (0..=4)
    /// - bit 8: `ssr_only_html`
    /// - bit 9: `inert_ssr_only`
    /// - bits 10..=11: `css_strategy` (0=Inherit, 1=Link, 2=Style, 3=Module)
    /// - bit 12: `is_template_host`
    /// - bit 13: `has_client_template`
    pub flags: u16,
    pub hydration_keys_start: u32,
    pub hydration_keys_len: u32,
    pub navigation_keys_start: u32,
    pub navigation_keys_len: u32,
}

impl CompactComponent {
    #[inline]
    #[must_use]
    pub const fn hydration_mode(self) -> StateProjectionMode {
        match self.flags & 0b11 {
            1 => StateProjectionMode::Keys,
            2 => StateProjectionMode::All,
            _ => StateProjectionMode::None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn navigation_mode_opt(self) -> Option<StateProjectionMode> {
        match (self.flags >> 2) & 0b11 {
            1 => Some(StateProjectionMode::None),
            2 => Some(StateProjectionMode::Keys),
            3 => Some(StateProjectionMode::All),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn uses_shadow_dom(self) -> bool {
        (self.flags & (1 << 4)) != 0
    }

    #[inline]
    #[must_use]
    pub const fn work_policy(self) -> ComponentWorkPolicy {
        match (self.flags >> 5) & 0b111 {
            1 => ComponentWorkPolicy::LazyHydration,
            2 => ComponentWorkPolicy::LazyRender,
            3 => ComponentWorkPolicy::Interaction,
            4 => ComponentWorkPolicy::LazyRenderInteraction,
            _ => ComponentWorkPolicy::Eager,
        }
    }

    #[inline]
    #[must_use]
    pub const fn ssr_only_html(self) -> bool {
        (self.flags & (1 << 8)) != 0
    }

    #[inline]
    #[must_use]
    pub const fn inert_ssr_only(self) -> bool {
        (self.flags & (1 << 9)) != 0
    }

    #[inline]
    #[must_use]
    pub const fn css_strategy_override(self) -> Option<CssStrategy> {
        match (self.flags >> 10) & 0b11 {
            1 => Some(CssStrategy::Link),
            2 => Some(CssStrategy::Style),
            3 => Some(CssStrategy::Module),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_template_host(self) -> bool {
        (self.flags & (1 << 12)) != 0
    }

    #[inline]
    #[must_use]
    pub const fn has_client_template(self) -> bool {
        (self.flags & (1 << 13)) != 0
    }
}

/// Flat route declaration record (children linked via `children_start..children_start+children_len`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactRoute {
    pub path: StrId,
    pub target_frag: FragId,
    pub target_name: StrId,
    pub content_frag: FragId,
    pub allowed_query: StrId,
    pub pending_component: StrId,
    pub error_component: StrId,
    pub flags: u8,
    /// Indices into `CompactProtocol.route_children` holding direct child route indices.
    pub children_start: u32,
    pub children_len: u32,
    pub cache_tags_start: u32,
    pub cache_tags_len: u32,
    pub invalidates_start: u32,
    pub invalidates_len: u32,
}

impl CompactRoute {
    #[inline]
    #[must_use]
    pub const fn exact(self) -> bool {
        (self.flags & ROUTE_FLAG_EXACT) != 0
    }
    #[inline]
    #[must_use]
    pub const fn keep_alive(self) -> bool {
        (self.flags & ROUTE_FLAG_KEEP_ALIVE) != 0
    }
    #[inline]
    #[must_use]
    pub const fn streaming_style_source(self) -> bool {
        (self.flags & ROUTE_FLAG_STREAMING_STYLE_SOURCE) != 0
    }
}

/// Flat streaming boundary declaration record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactBoundary {
    pub declaration_id: u32,
    pub owner_frag: FragId,
    pub owner_name: StrId,
    pub fallback_frag: FragId,
    pub name: StrId,
    pub key: StrId,
    pub flags: u8,
}

impl CompactBoundary {
    #[inline]
    #[must_use]
    pub const fn may_repeat(self) -> bool {
        (self.flags & BOUNDARY_FLAG_MAY_REPEAT) != 0
    }
    #[inline]
    #[must_use]
    pub const fn deferrable(self) -> bool {
        (self.flags & BOUNDARY_FLAG_DEFERRABLE) != 0
    }
}

/// Flat style closure entry (sorted by `root` string).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactStyleClosure {
    pub root: StrId,
    pub tags_start: u32,
    pub tags_len: u32,
    pub chunks_start: u32,
    pub chunks_len: u32,
}

/// Flat bundled style chunk record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactStyleChunk {
    pub name: StrId,
    pub css: StrId,
    pub css_href: StrId,
    pub css_strategy: Option<CssStrategy>,
    pub tags_start: u32,
    pub tags_len: u32,
}

/// Flat client fragment metadata record (sorted by `id` string).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactClientFragment {
    pub id: StrId,
    pub owner: StrId,
    pub entry: bool,
    pub state_mode: Option<StateProjectionMode>,
    pub deps_start: u32,
    pub deps_len: u32,
    /// Slice into deduplicated `client_frag_state_keys` pool.
    pub state_keys_start: u32,
    pub state_keys_len: u32,
}

/// Flat component-asset style preload record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAssetStylePreload {
    pub root: StrId,
    pub hrefs_start: u32,
    pub hrefs_len: u32,
}

/// Flat CSR storage for all `HydrationReadPlan` graphs across the protocol.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CompactHydrationReads {
    pub plans: Box<[CompactReadPlan]>,
    pub roots: Box<[CompactReadRoot]>,
    pub nodes: Box<[CompactReadNode]>,
    pub paths: Box<[CompactReadPath]>,
    pub repeats: Box<[CompactReadRepeat]>,
    pub scopes: Box<[CompactReadScope]>,
    pub fields: Box<[CompactReadField]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReadPlan {
    pub owner: CompId,
    pub roots_start: u32,
    pub roots_len: u32,
    pub nodes_start: u32,
    pub nodes_len: u32,
    pub has_lazy_edges: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReadRoot {
    pub key: StrId,
    pub node: u32,
    pub reaches_event: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReadNode {
    pub vals_start: u32,
    pub vals_len: u32,
    pub reps_start: u32,
    pub reps_len: u32,
    pub scopes_start: u32,
    pub scopes_len: u32,
    pub reads_event: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReadPath {
    pub fields_start: u32,
    pub fields_len: u32,
    pub truthy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReadRepeat {
    pub fields_start: u32,
    pub fields_len: u32,
    pub item: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReadScope {
    pub node: u32,
    pub lazy_fragment: StrId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReadField {
    pub key: StrId,
    /// `u32::MAX` represents `None`.
    pub array_index: u32,
}

impl CompactReadField {
    #[inline]
    #[must_use]
    pub const fn array_index_opt(self) -> Option<u32> {
        if self.array_index == u32::MAX {
            None
        } else {
            Some(self.array_index)
        }
    }
}

impl CompactHydrationReads {
    #[inline]
    #[must_use]
    pub fn plan_roots(&self, plan: &CompactReadPlan) -> &[CompactReadRoot] {
        let s = plan.roots_start as usize;
        let e = s.saturating_add(plan.roots_len as usize);
        self.roots.get(s..e).unwrap_or(&[])
    }

    #[inline]
    #[must_use]
    pub fn plan_nodes(&self, plan: &CompactReadPlan) -> &[CompactReadNode] {
        let s = plan.nodes_start as usize;
        let e = s.saturating_add(plan.nodes_len as usize);
        self.nodes.get(s..e).unwrap_or(&[])
    }

    #[inline]
    #[must_use]
    pub fn node_values(&self, node: &CompactReadNode) -> &[CompactReadPath] {
        let s = node.vals_start as usize;
        let e = s.saturating_add(node.vals_len as usize);
        self.paths.get(s..e).unwrap_or(&[])
    }

    #[inline]
    #[must_use]
    pub fn node_repeats(&self, node: &CompactReadNode) -> &[CompactReadRepeat] {
        let s = node.reps_start as usize;
        let e = s.saturating_add(node.reps_len as usize);
        self.repeats.get(s..e).unwrap_or(&[])
    }

    #[inline]
    #[must_use]
    pub fn node_scopes(&self, node: &CompactReadNode) -> &[CompactReadScope] {
        let s = node.scopes_start as usize;
        let e = s.saturating_add(node.scopes_len as usize);
        self.scopes.get(s..e).unwrap_or(&[])
    }

    #[inline]
    #[must_use]
    pub fn path_fields(&self, path: &CompactReadPath) -> &[CompactReadField] {
        let s = path.fields_start as usize;
        let e = s.saturating_add(path.fields_len as usize);
        self.fields.get(s..e).unwrap_or(&[])
    }

    #[inline]
    #[must_use]
    pub fn repeat_fields(&self, rep: &CompactReadRepeat) -> &[CompactReadField] {
        let s = rep.fields_start as usize;
        let e = s.saturating_add(rep.fields_len as usize);
        self.fields.get(s..e).unwrap_or(&[])
    }
}

/// Immutable, compact `WUP2` protocol representation owned directly by
/// `webui-handler::Protocol` at runtime (~25 total heap allocations).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CompactProtocol {
    pub build_id: Box<str>,
    pub asset_base: Box<str>,
    pub css_strategy: CssStrategy,
    pub initial_state_strategy: InitialStateStrategy,
    pub component_render_css: StrId,

    pub body: CompactBodyBlock,

    /// Sorted by resolved string name; maps externally named roots (entries,
    /// component tags, lazy regions) to their dense [`FragId`].
    pub named_roots: Box<[(StrId, FragId)]>,

    /// Sorted by resolved tag name; index == [`CompId`].
    pub components: Box<[CompactComponent]>,
    pub component_keys: Box<[StrId]>,

    pub routes: Box<[CompactRoute]>,
    pub route_children: Box<[u32]>,
    pub route_tags: Box<[StrId]>,

    pub boundaries: Box<[CompactBoundary]>,

    pub tokens: Box<[StrId]>,
    pub module_preloads: Box<[StrId]>,

    /// Sorted by resolved root string name.
    pub style_closures: Box<[CompactStyleClosure]>,
    pub style_closure_tags: Box<[StrId]>,
    pub style_closure_chunks: Box<[u32]>,

    pub style_chunks: Box<[CompactStyleChunk]>,
    pub style_chunk_tags: Box<[StrId]>,

    /// Sorted by resolved `id` string name.
    pub client_fragments: Box<[CompactClientFragment]>,
    pub client_frag_deps: Box<[StrId]>,
    pub client_frag_state_keys: Box<[StrId]>,

    pub hydration_reads: CompactHydrationReads,

    pub asset_style_preloads: Box<[CompactAssetStylePreload]>,
    pub asset_style_hrefs: Box<[StrId]>,
}

impl CompactProtocol {
    /// Resolve a string from the protocol's shared [`StringPool`].
    #[inline]
    #[must_use]
    pub fn str(&self, id: StrId) -> &str {
        self.body.strings.get(id)
    }

    /// Look up an exact named root entry in `SEC_NAMED_ROOTS` in O(log N)
    /// without consulting `body.slot_flags` or synthetic `~f` fallbacks.
    #[inline]
    #[must_use]
    pub fn named_root_exact(&self, name: &str) -> Option<FragId> {
        let strings = &self.body.strings;
        self.named_roots
            .binary_search_by(|(sid, _)| strings.get(*sid).cmp(name))
            .ok()
            .map(|idx| self.named_roots[idx].1)
    }

    /// Look up a named fragment root (entry, component tag, or lazy fragment) in O(log N),
    /// falling back to canonical synthetic slot IDs (`~f{slot:06}`) emitted by `to_ir()`.
    #[inline]
    #[must_use]
    pub fn named_root(&self, name: &str) -> Option<FragId> {
        if let Some(slot) = self.named_root_exact(name) {
            return ((self.body.slot_flags(slot.0 as usize) & SLOT_FLAG_MISSING) == 0)
                .then_some(slot);
        }
        parse_synthetic_slot_id(name, self.body.slot_count()).filter(|&slot| {
            (self.body.slot_flags(slot.0 as usize) & SLOT_FLAG_MISSING) == 0
                && self.slot_name(slot).is_none()
        })
    }

    /// Look up a component's dense [`CompId`] by tag name in O(log N).
    #[inline]
    #[must_use]
    pub fn component_id(&self, tag: &str) -> Option<CompId> {
        let strings = &self.body.strings;
        self.components
            .binary_search_by(|c| strings.get(c.tag).cmp(tag))
            .ok()
            .and_then(|idx| u32::try_from(idx).ok())
            .map(CompId)
    }

    /// Borrow a [`CompactComponent`] by tag name in O(log N).
    #[inline]
    #[must_use]
    pub fn component_by_tag(&self, tag: &str) -> Option<&CompactComponent> {
        let id = self.component_id(tag)?;
        self.components.get(id.0 as usize)
    }

    /// Borrow a [`CompactComponent`] by dense [`CompId`] in O(1).
    #[inline]
    #[must_use]
    pub fn component(&self, id: CompId) -> Option<&CompactComponent> {
        if id.is_none() {
            return None;
        }
        self.components.get(id.0 as usize)
    }

    /// Borrow `hydration_keys` slice for `comp`.
    #[inline]
    #[must_use]
    pub fn component_hydration_keys(&self, comp: &CompactComponent) -> &[StrId] {
        let s = comp.hydration_keys_start as usize;
        let e = s.saturating_add(comp.hydration_keys_len as usize);
        self.component_keys.get(s..e).unwrap_or(&[])
    }

    /// Borrow `navigation_keys` slice for `comp`.
    #[inline]
    #[must_use]
    pub fn component_navigation_keys(&self, comp: &CompactComponent) -> &[StrId] {
        let s = comp.navigation_keys_start as usize;
        let e = s.saturating_add(comp.navigation_keys_len as usize);
        self.component_keys.get(s..e).unwrap_or(&[])
    }

    /// Return the effective [`CssStrategy`] for `comp`.
    #[inline]
    #[must_use]
    pub fn component_css_strategy(&self, comp: &CompactComponent) -> CssStrategy {
        comp.css_strategy_override().unwrap_or(self.css_strategy)
    }

    /// Return the style resource string and effective strategy for `comp`.
    #[inline]
    #[must_use]
    pub fn component_style_resource<'a>(
        &'a self,
        comp: &CompactComponent,
    ) -> (Option<&'a str>, CssStrategy) {
        let strategy = self.component_css_strategy(comp);
        let id = match strategy {
            CssStrategy::Link => comp.css_href,
            CssStrategy::Style | CssStrategy::Module => comp.css,
        };
        let res = (!id.is_empty()).then(|| self.str(id));
        (res, strategy)
    }

    /// Look up a [`CompactStyleClosure`] by root name in O(log N).
    #[inline]
    #[must_use]
    pub fn style_closure(&self, root: &str) -> Option<&CompactStyleClosure> {
        let strings = &self.body.strings;
        self.style_closures
            .binary_search_by(|c| strings.get(c.root).cmp(root))
            .ok()
            .map(|idx| &self.style_closures[idx])
    }

    /// Borrow component-tag `StrId`s for `closure`.
    #[inline]
    #[must_use]
    pub fn style_closure_tags(&self, closure: &CompactStyleClosure) -> &[StrId] {
        let s = closure.tags_start as usize;
        let e = s.saturating_add(closure.tags_len as usize);
        self.style_closure_tags.get(s..e).unwrap_or(&[])
    }

    /// Borrow bundled chunk indices for `closure`.
    #[inline]
    #[must_use]
    pub fn style_closure_chunks(&self, closure: &CompactStyleClosure) -> &[u32] {
        let s = closure.chunks_start as usize;
        let e = s.saturating_add(closure.chunks_len as usize);
        self.style_closure_chunks.get(s..e).unwrap_or(&[])
    }

    /// Look up a [`CompactClientFragment`] by ID in O(log N).
    #[inline]
    #[must_use]
    pub fn client_fragment(&self, id: &str) -> Option<&CompactClientFragment> {
        let strings = &self.body.strings;
        self.client_fragments
            .binary_search_by(|f| strings.get(f.id).cmp(id))
            .ok()
            .map(|idx| &self.client_fragments[idx])
    }

    /// Borrow dependencies for `frag`.
    #[inline]
    #[must_use]
    pub fn client_fragment_deps(&self, frag: &CompactClientFragment) -> &[StrId] {
        let s = frag.deps_start as usize;
        let e = s.saturating_add(frag.deps_len as usize);
        self.client_frag_deps.get(s..e).unwrap_or(&[])
    }

    /// Borrow state keys for `frag`.
    #[inline]
    #[must_use]
    pub fn client_fragment_state_keys(&self, frag: &CompactClientFragment) -> &[StrId] {
        let s = frag.state_keys_start as usize;
        let e = s.saturating_add(frag.state_keys_len as usize);
        self.client_frag_state_keys.get(s..e).unwrap_or(&[])
    }

    /// Look up a [`CompactReadPlan`] by owner [`CompId`] in O(log N).
    #[inline]
    #[must_use]
    pub fn hydration_read_plan(&self, owner: CompId) -> Option<&CompactReadPlan> {
        self.hydration_reads
            .plans
            .binary_search_by_key(&owner, |p| p.owner)
            .ok()
            .map(|idx| &self.hydration_reads.plans[idx])
    }

    /// Borrow direct child route indices for `route`.
    #[inline]
    #[must_use]
    pub fn route_child_indices(&self, route: &CompactRoute) -> &[u32] {
        let s = route.children_start as usize;
        let e = s.saturating_add(route.children_len as usize);
        self.route_children.get(s..e).unwrap_or(&[])
    }

    /// Borrow cache-tag `StrId`s for `route`.
    #[inline]
    #[must_use]
    pub fn route_cache_tags(&self, route: &CompactRoute) -> &[StrId] {
        let s = route.cache_tags_start as usize;
        let e = s.saturating_add(route.cache_tags_len as usize);
        self.route_tags.get(s..e).unwrap_or(&[])
    }

    /// Look up the authored string name of a global named-root slot without consulting
    /// `body.slot_flags` (usable by both monolithic and sharded protocols).
    #[must_use]
    pub fn named_slot_name(&self, slot: FragId, contiguous: bool) -> Option<&str> {
        if slot.is_none() {
            return None;
        }
        if let Some(&(sid, fid)) = self.named_roots.get(slot.0 as usize) {
            if fid == slot {
                return Some(self.body.strings.get(sid));
            }
        }
        if contiguous {
            return None;
        }
        self.named_roots
            .iter()
            .find(|(_, fid)| *fid == slot)
            .map(|(sid, _)| self.body.strings.get(*sid))
    }

    /// Look up the authored string name of a fragment slot in O(1) for both named
    /// canonical slots and unnamed synthetic slots.
    #[inline]
    #[must_use]
    pub fn slot_name(&self, slot: FragId) -> Option<&str> {
        if (self.body.slot_flags(slot.0 as usize) & SLOT_FLAG_NAMED) == 0 {
            return None;
        }
        self.named_slot_name(slot, false)
    }

    /// Return whether a component authored a declarative Shadow DOM root.
    #[inline]
    #[must_use]
    pub fn component_uses_shadow_dom(&self, tag: &str) -> bool {
        self.component_by_tag(tag)
            .is_some_and(|c| c.uses_shadow_dom())
    }

    /// Borrow a client template payload without assigning a component host to it.
    #[must_use]
    pub fn client_template(&self, id: &str) -> Option<crate::ClientTemplatePayload<'_>> {
        if let Some(c) = self.component_by_tag(id) {
            return Some(crate::ClientTemplatePayload {
                id: self.str(c.tag),
                legacy_html: self.str(c.template),
                has_webui_template: c.has_client_template(),
                is_template_host: c.is_template_host(),
            });
        }
        self.client_fragment(id)
            .map(|cf| crate::ClientTemplatePayload {
                id: self.str(cf.id),
                legacy_html: "",
                has_webui_template: true,
                is_template_host: false,
            })
    }

    /// Return the effective [`CssStrategy`] for a bundled style chunk.
    #[inline]
    #[must_use]
    pub fn style_chunk_css_strategy(&self, chunk: &CompactStyleChunk) -> CssStrategy {
        chunk.css_strategy.unwrap_or(self.css_strategy)
    }

    /// Return whether the protocol default, any component/chunk, or any asset preload uses `strategy`.
    #[must_use]
    pub fn uses_css_strategy(&self, strategy: CssStrategy) -> bool {
        self.css_strategy == strategy
            || (strategy == CssStrategy::Link && !self.asset_style_preloads.is_empty())
            || self
                .components
                .iter()
                .any(|c| self.component_css_strategy(c) == strategy)
            || self
                .style_chunks
                .iter()
                .any(|c| self.style_chunk_css_strategy(c) == strategy)
    }

    /// Return the stored style resource and effective strategy for a component tag.
    #[inline]
    #[must_use]
    pub fn component_style_resource_with_strategy(&self, tag: &str) -> Option<(&str, CssStrategy)> {
        let comp = self.component_by_tag(tag)?;
        let (res, strategy) = self.component_style_resource(comp);
        res.map(|r| (r, strategy))
    }

    /// Return the stored style resource for a component tag.
    #[inline]
    #[must_use]
    pub fn component_style_resource_by_tag(&self, tag: &str) -> Option<&str> {
        let comp = self.component_by_tag(tag)?;
        self.component_style_resource(comp).0
    }

    /// Borrow the component-tag `StrId` slice for a bundled style chunk.
    #[inline]
    #[must_use]
    pub fn style_chunk_members(&self, chunk: u32) -> Option<&[StrId]> {
        let ch = self.style_chunks.get(chunk as usize)?;
        let s = ch.tags_start as usize;
        let e = s.saturating_add(ch.tags_len as usize);
        self.style_chunk_tags.get(s..e)
    }

    /// Map every component whose stylesheet a bundled chunk covers to that chunk's index.
    #[must_use]
    pub fn style_chunk_index(&self) -> std::collections::HashMap<&str, u32> {
        let mut index = std::collections::HashMap::new();
        for (pos, chunk) in self.style_chunks.iter().enumerate() {
            let Ok(pos_u32) = u32::try_from(pos) else {
                break;
            };
            let s = chunk.tags_start as usize;
            let e = s.saturating_add(chunk.tags_len as usize);
            let members = self.style_chunk_tags.get(s..e).unwrap_or(&[]);
            index.reserve(members.len());
            for &tag_id in members {
                index.insert(self.str(tag_id), pos_u32);
            }
        }
        index
    }

    /// Owned version of [`Self::style_chunk_index`] for once-per-protocol caching on `Protocol`.
    #[must_use]
    pub fn style_chunk_index_owned(&self) -> std::collections::HashMap<String, u32> {
        let mut index = std::collections::HashMap::new();
        for (pos, chunk) in self.style_chunks.iter().enumerate() {
            let Ok(pos_u32) = u32::try_from(pos) else {
                break;
            };
            let s = chunk.tags_start as usize;
            let e = s.saturating_add(chunk.tags_len as usize);
            let members = self.style_chunk_tags.get(s..e).unwrap_or(&[]);
            index.reserve(members.len());
            for &tag_id in members {
                index.insert(self.str(tag_id).to_owned(), pos_u32);
            }
        }
        index
    }

    /// Number of delivery units `closure` walks in cascade order.
    #[inline]
    #[must_use]
    pub const fn style_closure_unit_count(closure: &CompactStyleClosure) -> usize {
        if closure.chunks_len == 0 {
            closure.tags_len as usize
        } else {
            closure.chunks_len as usize
        }
    }

    /// Resolve one position of `closure` to the resource that delivers it.
    #[must_use]
    pub fn style_closure_unit<'a, S>(
        &'a self,
        closure: &CompactStyleClosure,
        chunk_index: &std::collections::HashMap<S, u32>,
        position: usize,
    ) -> Option<crate::StyleClosureUnit<'a>>
    where
        S: std::borrow::Borrow<str> + Eq + std::hash::Hash,
    {
        let chunks = self.style_closure_chunks(closure);
        let chunk_idx = if chunks.is_empty() {
            let tags = self.style_closure_tags(closure);
            let &tag_id = tags.get(position)?;
            let tag = self.str(tag_id);
            let fallback = || {
                let (resource, strategy) = self.component_by_tag(tag).map_or_else(
                    || (None, self.css_strategy),
                    |c| self.component_style_resource(c),
                );
                Some(crate::StyleClosureUnit {
                    name: tag,
                    resource,
                    chunk: None,
                    strategy,
                })
            };
            let Some(&idx) = chunk_index.get(tag) else {
                return fallback();
            };
            let Some(members) = self.style_chunk_members(idx) else {
                return fallback();
            };
            let Some(member_pos) = members.iter().position(|&m| self.str(m) == tag) else {
                return fallback();
            };
            let Some(start) = position.checked_sub(member_pos) else {
                return fallback();
            };
            let Some(end) = start.checked_add(members.len()) else {
                return fallback();
            };
            if tags.get(start..end) != Some(members) {
                return fallback();
            }
            idx
        } else {
            *chunks.get(position)?
        };
        let record = self.style_chunks.get(chunk_idx as usize)?;
        let strategy = self.style_chunk_css_strategy(record);
        let res_id = match strategy {
            CssStrategy::Link => record.css_href,
            CssStrategy::Style | CssStrategy::Module => record.css,
        };
        Some(crate::StyleClosureUnit {
            name: self.str(record.name),
            resource: (!res_id.is_empty()).then(|| self.str(res_id)),
            chunk: Some(chunk_idx),
            strategy,
        })
    }

    /// Borrow invalidation-tag `StrId`s for `route`.
    #[inline]
    #[must_use]
    pub fn route_invalidates(&self, route: &CompactRoute) -> &[StrId] {
        let s = route.invalidates_start as usize;
        let e = s.saturating_add(route.invalidates_len as usize);
        self.route_tags.get(s..e).unwrap_or(&[])
    }
}

/// Parse a canonical synthetic slot ID (`~f{slot:06}`) generated by `to_ir()`.
#[inline]
fn parse_synthetic_slot_id(name: &str, slot_count: usize) -> Option<FragId> {
    let digits = name.strip_prefix("~f")?;
    if digits.len() < 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: u32 = digits.parse().ok()?;
    // Enforce canonical zero-padded representation (`~f000001`, not `~f0000001`).
    if digits.len() > 6 && digits.starts_with('0') {
        return None;
    }
    ((idx as usize) < slot_count).then_some(FragId(idx))
}

#[cfg(all(test, feature = "compiler-ir"))]
mod hydration_reads_roundtrip_tests {
    use super::*;
    use crate::{
        HydrationReadField, HydrationReadNode, HydrationReadPath, HydrationReadPlan,
        HydrationReadRepeat, WebUIProtocol,
    };

    fn field(key: &str) -> HydrationReadField {
        HydrationReadField {
            key: key.to_string(),
            array_index: None,
        }
    }

    #[test]
    fn multi_node_hydration_reads_with_paths_and_repeats_roundtrip_exact() {
        let mut proto = WebUIProtocol::default();
        proto
            .components
            .insert("items-panel".to_string(), crate::ComponentData::default());
        proto.hydration_reads.insert(
            "items-panel".to_string(),
            HydrationReadPlan {
                nodes: vec![
                    HydrationReadNode {
                        values: vec![HydrationReadPath {
                            path: vec![field("title")],
                            truthy: false,
                        }],
                        repeats: vec![HydrationReadRepeat {
                            collection: vec![field("items")],
                            item: 1,
                        }],
                        ..Default::default()
                    },
                    HydrationReadNode {
                        values: vec![
                            HydrationReadPath {
                                path: vec![field("id")],
                                truthy: false,
                            },
                            HydrationReadPath {
                                path: vec![field("meta"), field("label")],
                                truthy: true,
                            },
                        ],
                        repeats: vec![HydrationReadRepeat {
                            collection: vec![field("tags")],
                            item: 2,
                        }],
                        ..Default::default()
                    },
                    HydrationReadNode {
                        values: vec![HydrationReadPath {
                            path: vec![field("name")],
                            truthy: false,
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        let bytes = proto.to_bytes().expect("encode WUP2");
        let compact = CompactProtocol::from_bytes(&bytes).expect("decode WUP2");
        assert_eq!(compact.hydration_reads.plans.len(), 1);
        let roundtripped = compact.to_ir();
        assert_eq!(roundtripped.hydration_reads, proto.hydration_reads);
    }
}

#[cfg(all(test, feature = "compiler-ir"))]
mod message_wire_tests {
    use super::*;
    use crate::i18n::{MessageArg, MessageUse, MessageValue, MAX_MESSAGE_ARGS};
    use crate::ir::web_ui_fragment::Fragment;
    use crate::{
        FragmentList, WebUIProtocol, WebUiFragment, WebUiFragmentAttribute, WebUiFragmentRaw,
    };
    use std::collections::HashMap;

    fn msg_frag(key: &str, slot: u32, args: Vec<MessageArg>) -> WebUiFragment {
        WebUiFragment {
            fragment: Some(Fragment::Message(Box::new(MessageUse {
                key: key.to_string(),
                args,
                slot,
            }))),
        }
    }

    /// Build a minimal valid `WUP2` monolithic binary with a single slot
    /// containing `op_count` ops encoded in `op_tape`, backed by `strings`.
    fn craft_single_slot_wup2(strings: &[&str], op_count: u32, op_tape: &[u8]) -> Vec<u8> {
        use super::varint::{write_bytes_with_len, write_section, write_varint};

        let mut spb = super::string_pool::StringPoolBuilder::default();
        for s in strings {
            spb.count(s);
        }
        let (pool, _, _) = spb.finish().expect("pool");

        let mut buf = Vec::new();
        buf.extend_from_slice(&PROTOCOL_V2_MAGIC);
        buf.extend_from_slice(&PROTOCOL_V2_VERSION.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());

        write_section(SEC_HEADER, &mut buf, |out| {
            out.push(0); // gflags
            write_bytes_with_len(b"", out)?; // build_id
            write_bytes_with_len(b"", out)?; // asset_base
            write_varint(0, out); // component_render_css
            Ok(())
        })
        .expect("header");

        write_section(SEC_BODY_BLOCK, &mut buf, |out| {
            pool.encode(out)?;
            write_varint(0, out); // prop_name_overrides
            write_varint(1, out); // slot_count
            write_varint(op_count, out); // slot 0 op count
            out.push(0); // slot 0 flags
            let (codes, operands) = op_tape.split_at(op_tape.len().min(op_count as usize));
            out.extend_from_slice(codes);
            write_bytes_with_len(operands, out)?;
            write_varint(0, out); // cond_count
            write_bytes_with_len(&[], out)?; // plugin_blob
            write_varint(0, out); // vcfg_count
            Ok(())
        })
        .expect("body");

        buf
    }

    #[test]
    fn message_roundtrip_idempotent_all_operand_kinds_and_attr_template() {
        assert_eq!(std::mem::size_of::<CompactOp>(), 12);

        let max_args: Vec<MessageArg> = (0..MAX_MESSAGE_ARGS)
            .map(|i| MessageArg {
                name: format!("a{i:02}"),
                value: match i % 3 {
                    0 => MessageValue::Path(format!("item.f{i}")),
                    1 => MessageValue::Text(format!("lit-{i}")),
                    _ => MessageValue::Number(format!("{i}")),
                },
            })
            .collect();

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    msg_frag("greeting", 0, vec![]),
                    msg_frag(
                        "downloads.remove",
                        1,
                        vec![MessageArg {
                            name: String::new(),
                            value: MessageValue::Path("item.name".to_string()),
                        }],
                    ),
                    msg_frag(
                        "empty.text",
                        2,
                        vec![MessageArg {
                            name: String::new(),
                            value: MessageValue::Text(String::new()),
                        }],
                    ),
                    msg_frag(
                        "files.count",
                        3,
                        vec![MessageArg {
                            name: String::new(),
                            value: MessageValue::Number("2".to_string()),
                        }],
                    ),
                    msg_frag(
                        "results.summary",
                        4,
                        vec![
                            MessageArg {
                                name: "count".to_string(),
                                value: MessageValue::Path("state.total".to_string()),
                            },
                            MessageArg {
                                name: "delta".to_string(),
                                value: MessageValue::Number("-3.14e+2".to_string()),
                            },
                            MessageArg {
                                name: "label".to_string(),
                                value: MessageValue::Text("café 日本語 🎉".to_string()),
                            },
                        ],
                    ),
                    msg_frag("max.args", 5, max_args),
                    WebUiFragment {
                        fragment: Some(Fragment::Attribute(Box::new(WebUiFragmentAttribute {
                            name: "aria-label".to_string(),
                            template: "attr-0".to_string(),
                            ..Default::default()
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-0".to_string(),
            FragmentList {
                fragments: vec![
                    WebUiFragment {
                        fragment: Some(Fragment::Raw(WebUiFragmentRaw {
                            value: "prefix ".to_string(),
                        })),
                    },
                    msg_frag(
                        "attr.tip",
                        6,
                        vec![MessageArg {
                            name: "who".to_string(),
                            value: MessageValue::Path("user.name".to_string()),
                        }],
                    ),
                ],
                contains_boundary: false,
            },
        );

        let ir = WebUIProtocol::new(fragments);
        let bytes1 = ir.to_bytes().expect("encode 1");
        let decoded1 = CompactProtocol::from_bytes(&bytes1).expect("decode 1");

        // Verify flat side tables and accessor.
        assert_eq!(decoded1.body.messages.len(), 7);
        assert_eq!(decoded1.body.message_args.len(), 1 + 1 + 1 + 3 + 16 + 1);

        let root_slot = decoded1.named_root("index.html").expect("index.html");
        let root_ops = decoded1.body.slot_ops(root_slot.0 as usize);
        let CompactOp::Message(m4_idx) = root_ops[4] else {
            panic!("expected CompactOp::Message at op 4");
        };
        let m4 = decoded1.body.messages[m4_idx as usize];
        assert_eq!(m4.slot, 4);
        assert_eq!(decoded1.str(m4.key), "results.summary");
        let m4_args = decoded1.body.message_args(&m4);
        assert_eq!(m4_args.len(), 3);
        assert_eq!(m4_args[0].kind, MessageArgKind::Path);
        assert_eq!(decoded1.str(m4_args[0].name), "count");
        assert_eq!(decoded1.str(m4_args[0].value), "state.total");
        assert_eq!(m4_args[1].kind, MessageArgKind::Number);
        assert_eq!(decoded1.str(m4_args[1].value), "-3.14e+2");
        assert_eq!(m4_args[2].kind, MessageArgKind::Text);
        assert_eq!(decoded1.str(m4_args[2].value), "café 日本語 🎉");

        // Lossless encode -> decode -> to_ir -> encode byte-idempotency.
        let reinflated = decoded1.to_ir();
        let bytes2 = reinflated.to_bytes().expect("encode 2");
        assert_eq!(bytes1, bytes2);
        let decoded2 = CompactProtocol::from_bytes(&bytes2).expect("decode 2");
        assert_eq!(decoded1, decoded2);
    }

    #[test]
    fn non_i18n_protocol_has_empty_message_tables_and_rejects_old_headers() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUiFragment::raw("<h1>Hello</h1>")],
                contains_boundary: false,
            },
        );
        let ir = WebUIProtocol::new(fragments);
        let mut bytes = ir.to_bytes().expect("encode");
        assert_eq!(u16::from_le_bytes([bytes[8], bytes[9]]), 4);

        let decoded = CompactProtocol::from_bytes(&bytes).expect("decode");
        assert!(decoded.body.messages.is_empty());
        assert!(decoded.body.message_args.is_empty());

        for stale in [2u16, 3] {
            bytes[8..10].copy_from_slice(&stale.to_le_bytes());
            let err = CompactProtocol::from_bytes(&bytes).unwrap_err().to_string();
            assert!(err.contains(&format!("version {stale}")) && err.contains("webui build"));
        }
    }

    #[test]
    fn encoder_rejects_invalid_message_ir() {
        // 1. Exceeding MAX_MESSAGE_ARGS (17 args).
        let too_many: Vec<MessageArg> = (0..=MAX_MESSAGE_ARGS)
            .map(|i| MessageArg {
                name: format!("k{i}"),
                value: MessageValue::Number(format!("{i}")),
            })
            .collect();
        let mut frags = HashMap::new();
        frags.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![msg_frag("too.many", 0, too_many)],
                contains_boundary: false,
            },
        );
        assert!(CompactProtocol::from_ir(&WebUIProtocol::new(frags)).is_err());

        // 2. Empty message key.
        let mut frags = HashMap::new();
        frags.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![msg_frag("", 0, vec![])],
                contains_boundary: false,
            },
        );
        assert!(CompactProtocol::from_ir(&WebUIProtocol::new(frags)).is_err());

        // 3. Multi-arg message with empty arg name.
        let mut frags = HashMap::new();
        frags.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![msg_frag(
                    "bad.multi",
                    0,
                    vec![
                        MessageArg {
                            name: "a".to_string(),
                            value: MessageValue::Text("x".to_string()),
                        },
                        MessageArg {
                            name: String::new(),
                            value: MessageValue::Text("y".to_string()),
                        },
                    ],
                )],
                contains_boundary: false,
            },
        );
        assert!(CompactProtocol::from_ir(&WebUIProtocol::new(frags)).is_err());
    }

    #[test]
    fn decoder_rejects_adversarial_message_wire_payloads() {
        use super::varint::write_varint;

        // Baseline valid OP_MESSAGE: slot=0, key=StrId(1), args_len=1, (Path, StrId(0), StrId(1))
        let mut valid_tape = vec![OP_MESSAGE];
        write_varint(0, &mut valid_tape);
        write_varint(1, &mut valid_tape);
        write_varint(1, &mut valid_tape);
        valid_tape.push(MSG_ARG_KIND_PATH);
        write_varint(0, &mut valid_tape);
        write_varint(1, &mut valid_tape);
        let valid_wup = craft_single_slot_wup2(&["k"], 1, &valid_tape);
        assert!(CompactProtocol::from_bytes(&valid_wup).is_ok());

        // 1. Every truncation of valid_tape must fail cleanly.
        for cut in 0..valid_tape.len() {
            let truncated = craft_single_slot_wup2(&["k"], 1, &valid_tape[..cut]);
            assert!(
                CompactProtocol::from_bytes(&truncated).is_err(),
                "expected truncation at {cut} to fail"
            );
        }

        // 2. Empty key (StrId(0)).
        let mut tape = vec![OP_MESSAGE, 0, 0, 0];
        assert!(CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &tape)).is_err());

        // 3. Out-of-bounds key StrId(2) when pool has only 1 string.
        tape = vec![OP_MESSAGE, 0, 2, 0];
        assert!(CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &tape)).is_err());

        // 4. args_len == MAX_MESSAGE_ARGS + 1 (17).
        let over_max_len = u32::try_from(MAX_MESSAGE_ARGS + 1).unwrap_or(u32::MAX);
        let mut over_max = vec![OP_MESSAGE, 0, 1];
        write_varint(over_max_len, &mut over_max);
        for _ in 0..=MAX_MESSAGE_ARGS {
            over_max.extend_from_slice(&[MSG_ARG_KIND_TEXT, 1, 1]);
        }
        assert!(
            CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &over_max)).is_err()
        );

        // 5. Forged huge args_len varint (u32::MAX) must fail without OOM.
        let mut huge_args = vec![OP_MESSAGE, 0, 1];
        write_varint(u32::MAX, &mut huge_args);
        assert!(
            CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &huge_args)).is_err()
        );

        // 6. Invalid operand kind tag (3 and 0xff).
        for bad_kind in [3u8, 0xff] {
            let bad = vec![OP_MESSAGE, 0, 1, 1, bad_kind, 0, 1];
            assert!(
                CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &bad)).is_err(),
                "expected kind {bad_kind} to fail"
            );
        }

        // 7. Out-of-bounds arg name and arg value StrIds.
        let bad_name = vec![OP_MESSAGE, 0, 1, 1, MSG_ARG_KIND_PATH, 9, 1];
        assert!(
            CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &bad_name)).is_err()
        );
        let bad_val = vec![OP_MESSAGE, 0, 1, 1, MSG_ARG_KIND_TEXT, 1, 9];
        assert!(CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &bad_val)).is_err());

        // 8. Multi-arg message with unnamed arg (StrId(0)).
        let bad_multi = vec![
            OP_MESSAGE,
            0,
            1,
            2,
            MSG_ARG_KIND_TEXT,
            1,
            1,
            MSG_ARG_KIND_TEXT,
            0,
            1,
        ];
        assert!(
            CompactProtocol::from_bytes(&craft_single_slot_wup2(&["k"], 1, &bad_multi)).is_err()
        );

        // 9. Invalid UTF-8 in StringPool backing a message key.
        let mut bad_utf8 = craft_single_slot_wup2(&["hello"], 1, &valid_tape);
        let pos = bad_utf8
            .windows(5)
            .position(|w| w == b"hello")
            .expect("find string blob");
        bad_utf8[pos] = 0xff;
        assert!(CompactProtocol::from_bytes(&bad_utf8).is_err());
    }

    #[test]
    fn decoder_rejects_noncanonical_zero_length_string_pool_entries() {
        use super::varint::{write_bytes_with_len, write_section, write_varint};

        let craft_raw_pool_wup2 = |raw_pool: &[u8], op_tape: &[u8]| -> Vec<u8> {
            let mut buf = Vec::new();
            buf.extend_from_slice(&PROTOCOL_V2_MAGIC);
            buf.extend_from_slice(&PROTOCOL_V2_VERSION.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            write_section(SEC_HEADER, &mut buf, |out| {
                out.push(0);
                write_bytes_with_len(b"", out)?;
                write_bytes_with_len(b"", out)?;
                write_varint(0, out);
                Ok(())
            })
            .expect("header");
            write_section(SEC_BODY_BLOCK, &mut buf, |out| {
                out.extend_from_slice(raw_pool);
                write_varint(0, out); // prop_name_overrides
                write_varint(1, out); // slot_count
                write_varint(1, out); // slot 0 op count
                out.push(0); // slot 0 flags
                out.push(op_tape[0]);
                write_bytes_with_len(&op_tape[1..], out)?;
                write_varint(0, out); // cond_count
                write_bytes_with_len(&[], out)?; // plugin_blob
                write_varint(0, out); // vcfg_count
                Ok(())
            })
            .expect("body");
            buf
        };

        // A zero size selects sparse encoding; fewer bytes than entries fails before lengths.
        assert!(StringPool::decode(&mut &[1, 0, 0][..]).is_err());
        assert!(StringPool::decode(&mut &[2, 1, b'k', 1, 0][..]).is_err());

        // Both plain pools have two bytes and lengths summing to two. Only the
        // second pool gives a numbered entry (StrId(2)) a zero length.
        let valid = [2, 2, b'k', b'y', 1, 1];
        let empty_second = [2, 2, b'k', b'y', 2, 0];
        assert_eq!(
            StringPool::decode(&mut &empty_second[..]),
            Err(super::varint::WupError::InvalidStructure)
        );
        let key_tape = [OP_MESSAGE, 0, 2, 0];
        let multi_arg_smuggled_empty_name = [
            OP_MESSAGE,
            0,
            1, // key = StrId(1)
            2, // args_len = 2
            MSG_ARG_KIND_TEXT,
            1, // arg0.name
            1, // arg0.value
            MSG_ARG_KIND_TEXT,
            2, // arg1.name = StrId(2)
            1, // arg1.value
        ];
        for tape in [&key_tape[..], &multi_arg_smuggled_empty_name[..]] {
            assert!(CompactProtocol::from_bytes(&craft_raw_pool_wup2(&valid, tape)).is_ok());
            assert!(
                CompactProtocol::from_bytes(&craft_raw_pool_wup2(&empty_second, tape)).is_err()
            );
        }
    }
}

#[cfg(test)]
mod message_mask_tests {
    use super::*;

    fn body_with_messages(entries: &[(u32, &[MessageArgKind])]) -> CompactBodyBlock {
        let mut messages = Vec::with_capacity(entries.len());
        let mut message_args = Vec::new();
        for &(slot, kinds) in entries {
            let args_start = u32::try_from(message_args.len()).expect("args_start");
            let args_len = u32::try_from(kinds.len()).expect("args_len");
            for &kind in kinds {
                message_args.push(CompactMessageArg {
                    name: StrId(0),
                    kind,
                    value: StrId(0),
                });
            }
            messages.push(CompactMessage {
                slot,
                key: StrId(0),
                args_start,
                args_len,
            });
        }
        CompactBodyBlock {
            messages: messages.into_boxed_slice(),
            message_args: message_args.into_boxed_slice(),
            ..Default::default()
        }
    }

    #[test]
    fn derives_empty_static_and_mixed_masks_deterministically() {
        let empty = CompactBodyBlock::default();
        assert!(empty.message_masks().expect("empty").is_empty());

        let b1 = body_with_messages(&[
            (0, &[]),
            (1, &[MessageArgKind::Text, MessageArgKind::Number]),
            (
                2,
                &[
                    MessageArgKind::Path,
                    MessageArgKind::Text,
                    MessageArgKind::Path,
                ],
            ),
        ]);
        let b2 = body_with_messages(&[
            (
                2,
                &[
                    MessageArgKind::Path,
                    MessageArgKind::Number,
                    MessageArgKind::Path,
                ],
            ),
            (3, &[MessageArgKind::Path; 16]),
        ]);

        let masks_fwd = CompactBodyBlock::message_masks_from_bodies([&b1, &b2]).expect("fwd");
        let masks_rev = CompactBodyBlock::message_masks_from_bodies([&b2, &b1]).expect("rev");
        assert_eq!(masks_fwd, masks_rev);
        assert_eq!(masks_fwd.as_ref(), &[0u16, 0u16, 0b101u16, u16::MAX]);
    }

    #[test]
    fn rejects_sparse_malicious_and_conflicting_message_slots() {
        // Malicious huge slot index must fail without allocating proportionally.
        let huge = body_with_messages(&[(u32::MAX, &[MessageArgKind::Path])]);
        assert!(huge.message_masks().is_err());

        // Sparse slot where max_slot >= total_sites (only slot 1, missing slot 0).
        let only_one = body_with_messages(&[(1, &[])]);
        assert!(only_one.message_masks().is_err());

        // Sparse slot where max_slot < total_sites (two slot-0 sites + slot 2, missing slot 1).
        let hidden_gap = body_with_messages(&[(0, &[]), (0, &[]), (2, &[MessageArgKind::Path])]);
        assert!(hidden_gap.message_masks().is_err());

        // Conflicting live-operand masks on the same slot.
        let conflict =
            body_with_messages(&[(0, &[MessageArgKind::Text]), (0, &[MessageArgKind::Path])]);
        assert!(conflict.message_masks().is_err());

        // Corrupted args_len > MAX_MESSAGE_ARGS.
        let mut over = body_with_messages(&[(0, &[])]);
        over.messages[0].args_len = u32::try_from(crate::i18n::MAX_MESSAGE_ARGS + 1).expect("len");
        assert!(over.message_masks().is_err());
    }
}
