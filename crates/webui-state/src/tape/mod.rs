// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Flat borrowed JSON tape (`JsonTape`, `JsonTapeBuf`, `OwnedJsonTape`).
//!
//! Parses RFC 8259 JSON into a small set of flat contiguous arrays with zero
//! `BTreeMap` allocations, zero per-string allocations for unescaped strings,
//! a single contiguous scratch buffer for escaped strings, O(1) indexed lookup
//! for large objects, and zero-re-escape raw JSON spans for `#webui-data`.

mod parser;

pub use parser::unescape_json_string;

use std::cell::RefCell;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::source::{StateRef, StateSource};

/// Maximum JSON byte length representable with 31-bit offsets + 1 flag bit.
pub(crate) const MAX_TAPE_INPUT_LEN: usize = i32::MAX as usize;

/// Objects with at most this many members use contiguous linear scan on `TapeMember`.
pub const LINEAR_OBJECT_MAX: usize = 16;

/// Maximum open-addressing probe distance before falling back to O(log N) binary search.
pub(crate) const MAX_HASH_PROBES: usize = 32;

/// Maximum input byte length used to estimate initial arena reservations.
///
/// Bounding upfront estimates prevents a single huge string payload (e.g. a 10 MB
/// string value) from pre-allocating megabytes of unused node/member/object slots;
/// genuinely large structured inputs grow geometrically as parsed.
const INITIAL_RESERVE_INPUT_CAP: usize = 64 * 1024;

/// Bit 31 of `TapeNode::raw_end_and_flags`: set when the node or a descendant
/// is not guaranteed byte-identical to `serde_json::to_string` (formatting
/// whitespace, duplicate keys, non-canonical escapes/floats, or non-canonical key order).
pub(crate) const NODE_NON_COMPACT: u32 = 1 << 31;
pub(crate) const NODE_RAW_END_MASK: u32 = !NODE_NON_COMPACT;

/// Bit 31 of `TapeMember::key_len_and_flag`: set when the key lives in `arena.unescaped`.
pub(crate) const KEY_ESCAPED_FLAG: u32 = 1 << 31;
pub(crate) const KEY_LEN_MASK: u32 = !KEY_ESCAPED_FLAG;

/// Bit 28 of `TapeObjectHeader::index_mask_and_flags`: binary-search `index_slots`
/// (stores sorted member offsets while preserving insertion order in `members`).
pub(crate) const OBJ_BINARY_SEARCH_SLOTS: u32 = 1 << 28;
/// Bit 29 of `TapeObjectHeader::index_mask_and_flags`: binary-search `members` directly.
pub(crate) const OBJ_BINARY_SEARCH_MEMBERS: u32 = 1 << 29;
/// Bit 30 of `TapeObjectHeader::index_mask_and_flags`: object contains `"$webui"`.
pub(crate) const OBJ_HAS_WEBUI_KEY: u32 = 1 << 30;
/// Bit 31 of `TapeObjectHeader::index_mask_and_flags`: raw JSON had duplicate keys.
pub(crate) const OBJ_HAS_RAW_DUPLICATES: u32 = 1 << 31;
pub(crate) const OBJ_INDEX_MASK: u32 = !(OBJ_BINARY_SEARCH_SLOTS
    | OBJ_BINARY_SEARCH_MEMBERS
    | OBJ_HAS_WEBUI_KEY
    | OBJ_HAS_RAW_DUPLICATES);

/// Sentinel for an empty slot in `TapeArena::index_slots`.
pub(crate) const EMPTY_INDEX_SLOT: u32 = u32::MAX;

/// Maximum retained capacity (in bytes) kept in a reusable [`JsonTapeBuf`]
/// after [`JsonTapeBuf::shrink_if_oversized`].
///
/// Covers large steady-state SSR payloads (~1 MiB JSON -> ~2-4 MiB flat tape)
/// while releasing memory after multi-megabyte outlier requests.
pub const MAX_RETAINED_TAPE_BYTES: usize = 8 * 1024 * 1024;

thread_local! {
    static THREAD_TAPE_BUF: RefCell<JsonTapeBuf> = const { RefCell::new(JsonTapeBuf::new()) };
}

struct ThreadTapeGuard {
    buf: JsonTapeBuf,
}

impl ThreadTapeGuard {
    fn take() -> Self {
        let buf = THREAD_TAPE_BUF.with(|cell| {
            cell.try_borrow_mut()
                .map(|mut slot| std::mem::take(&mut *slot))
                .unwrap_or_default()
        });
        Self { buf }
    }
}

impl Drop for ThreadTapeGuard {
    fn drop(&mut self) {
        self.buf.shrink_if_oversized();
        let buf = std::mem::take(&mut self.buf);
        if buf.retained_bytes() == 0 {
            return;
        }
        THREAD_TAPE_BUF.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if buf.retained_bytes() > slot.retained_bytes() {
                    *slot = buf;
                }
            }
        });
    }
}

/// Parse `input` using a re-entrancy-safe thread-local [`JsonTapeBuf`], run `f`
/// with the borrowed [`JsonTape`], and enforce [`MAX_RETAINED_TAPE_BYTES`] on
/// exit regardless of whether `f` returns an error or unwinds.
///
/// The thread-local `RefCell` is never held borrowed while `f` executes, so
/// nested/re-entrant calls (e.g. a streaming callback invoking `render`) operate
/// safely on an independent buffer without panicking.
pub fn with_thread_local_tape<R>(
    input: &str,
    f: impl FnOnce(&JsonTape<'_>) -> R,
) -> Result<R, TapeError> {
    let mut guard = ThreadTapeGuard::take();
    let tape = guard.buf.parse(input)?;
    Ok(f(&tape))
}

/// Error returned when parsing JSON into a [`JsonTape`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapeError {
    UnexpectedEof { offset: usize },
    UnexpectedToken { offset: usize, detail: &'static str },
    TrailingCharacters { offset: usize },
    ControlCharacterInString { offset: usize },
    InvalidEscape { offset: usize },
    InvalidUnicodeEscape { offset: usize },
    InvalidNumber { offset: usize },
    NumberOutOfRange { offset: usize },
    NestingLimitExceeded { limit: usize },
    InputTooLarge { len: usize },
}

impl fmt::Display for TapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { offset } => {
                write!(f, "unexpected end of JSON input at byte {offset}")
            }
            Self::UnexpectedToken { offset, detail } => {
                write!(f, "unexpected token in JSON at byte {offset}: {detail}")
            }
            Self::TrailingCharacters { offset } => {
                write!(f, "trailing characters after JSON value at byte {offset}")
            }
            Self::ControlCharacterInString { offset } => {
                write!(
                    f,
                    "unescaped control character in JSON string at byte {offset}"
                )
            }
            Self::InvalidEscape { offset } => {
                write!(f, "invalid escape sequence in JSON string at byte {offset}")
            }
            Self::InvalidUnicodeEscape { offset } => write!(
                f,
                "invalid unicode escape or surrogate pair in JSON string at byte {offset}"
            ),
            Self::InvalidNumber { offset } => {
                write!(f, "invalid JSON number at byte {offset}")
            }
            Self::NumberOutOfRange { offset } => {
                write!(f, "JSON number out of finite range at byte {offset}")
            }
            Self::NestingLimitExceeded { limit } => {
                write!(f, "JSON nesting depth exceeded maximum limit of {limit}")
            }
            Self::InputTooLarge { len } => write!(
                f,
                "JSON input length {len} exceeds maximum supported tape size"
            ),
        }
    }
}

impl std::error::Error for TapeError {}

#[derive(Clone, Copy)]
pub(crate) struct TapeNode {
    pub(crate) raw_start: u32,
    pub(crate) raw_end_and_flags: u32,
    pub(crate) kind: TapeKind,
}

impl TapeNode {
    #[inline]
    pub(crate) fn raw_json(self, input: &str) -> Option<&str> {
        let start = self.raw_start as usize;
        let end = (self.raw_end_and_flags & NODE_RAW_END_MASK) as usize;
        input.get(start..end)
    }

    #[inline]
    pub(crate) fn compact_raw_json(self, input: &str) -> Option<&str> {
        if (self.raw_end_and_flags & NODE_NON_COMPACT) == 0 {
            self.raw_json(input)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TapeKind {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    /// Unescaped JSON string: decoded text is `&input[raw_start + 1 .. raw_end - 1]`.
    BorrowedStr,
    /// Escaped JSON string: decoded text is `&arena.unescaped[start .. start + len]`.
    EscapedStr {
        start: u32,
        len: u32,
    },
    /// Array elements live in `&arena.children[start .. start + len]`.
    Array {
        start: u32,
        len: u32,
    },
    /// Object header lives at `arena.objects[header_index]`.
    Object(u32),
}

#[derive(Clone, Copy)]
pub(crate) struct TapeMember {
    pub(crate) key_start: u32,
    pub(crate) key_len_and_flag: u32,
    pub(crate) value_node: u32,
}

impl TapeMember {
    #[inline]
    pub(crate) fn key_len(self) -> usize {
        (self.key_len_and_flag & KEY_LEN_MASK) as usize
    }

    #[inline]
    pub(crate) fn key_equals_len(
        self,
        input_bytes: &[u8],
        unescaped_bytes: &[u8],
        key: &[u8],
        raw_len: u32,
    ) -> bool {
        let flag = self.key_len_and_flag;
        if (flag & KEY_LEN_MASK) != raw_len {
            return false;
        }
        let source = if flag == raw_len {
            input_bytes
        } else {
            unescaped_bytes
        };
        let start = self.key_start as usize;
        source.get(start..start + key.len()) == Some(key)
    }

    #[inline]
    pub(crate) fn key_str<'a>(self, input: &'a str, unescaped: &'a str) -> &'a str {
        let start = self.key_start as usize;
        let len = self.key_len();
        let source = if (self.key_len_and_flag & KEY_ESCAPED_FLAG) != 0 {
            unescaped
        } else {
            input
        };
        source.get(start..start + len).unwrap_or("")
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TapeObjectHeader {
    pub(crate) node_index: u32,
    pub(crate) members_start: u32,
    pub(crate) len: u32,
    pub(crate) index_start: u32,
    pub(crate) index_mask_and_flags: u32,
}

#[derive(Default)]
pub(crate) struct TapeArena {
    pub(crate) nodes: Vec<TapeNode>,
    pub(crate) members: Vec<TapeMember>,
    pub(crate) children: Vec<u32>,
    pub(crate) objects: Vec<TapeObjectHeader>,
    pub(crate) index_slots: Vec<u32>,
    pub(crate) unescaped: String,
}

impl TapeArena {
    pub(crate) const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            members: Vec::new(),
            children: Vec::new(),
            objects: Vec::new(),
            index_slots: Vec::new(),
            unescaped: String::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.members.clear();
        self.children.clear();
        self.objects.clear();
        self.index_slots.clear();
        self.unescaped.clear();
    }

    pub(crate) fn reserve_for_input(&mut self, input_len: usize) {
        let capped = input_len.min(INITIAL_RESERVE_INPUT_CAP);
        let est_nodes = (capped / 22).max(8);
        let est_members = capped / 24;
        let est_children = capped / 128;
        let est_objects = capped / 256;
        if self.nodes.capacity() < est_nodes {
            self.nodes.reserve(est_nodes - self.nodes.len());
        }
        if self.members.capacity() < est_members {
            self.members.reserve(est_members - self.members.len());
        }
        if self.children.capacity() < est_children {
            self.children.reserve(est_children - self.children.len());
        }
        if self.objects.capacity() < est_objects {
            self.objects.reserve(est_objects - self.objects.len());
        }
    }

    pub(crate) fn shrink_if_excessive(&mut self) {
        if self.nodes.capacity() > self.nodes.len().saturating_mul(2).max(64) {
            self.nodes.shrink_to_fit();
        }
        if self.members.capacity() > self.members.len().saturating_mul(2).max(64) {
            self.members.shrink_to_fit();
        }
        if self.children.capacity() > self.children.len().saturating_mul(2).max(64) {
            self.children.shrink_to_fit();
        }
        if self.objects.capacity() > self.objects.len().saturating_mul(2).max(32) {
            self.objects.shrink_to_fit();
        }
        if self.index_slots.capacity() > self.index_slots.len().saturating_mul(2).max(64) {
            self.index_slots.shrink_to_fit();
        }
        if self.unescaped.capacity() > self.unescaped.len().saturating_mul(2).max(64) {
            self.unescaped.shrink_to_fit();
        }
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.nodes.capacity() * std::mem::size_of::<TapeNode>()
            + self.members.capacity() * std::mem::size_of::<TapeMember>()
            + self.children.capacity() * std::mem::size_of::<u32>()
            + self.objects.capacity() * std::mem::size_of::<TapeObjectHeader>()
            + self.index_slots.capacity() * std::mem::size_of::<u32>()
            + self.unescaped.capacity()
    }
}

/// Reusable parser + tape buffer for steady-state zero-allocation JSON parsing.
///
/// Bindings keep one `JsonTapeBuf` per thread (or request pool), call
/// [`JsonTapeBuf::parse`] on a borrowed `&str` slice, render directly from the
/// returned [`JsonTape`], and call [`JsonTapeBuf::shrink_if_oversized`] so an
/// outlier request cannot retain unbounded capacity.
#[derive(Default)]
pub struct JsonTapeBuf {
    arena: TapeArena,
    scratch: parser::ParseScratch,
}

impl JsonTapeBuf {
    /// Create an empty reusable tape buffer (allocates nothing until first parse).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            arena: TapeArena::new(),
            scratch: parser::ParseScratch::new(),
        }
    }

    /// Parse `input` into this reusable buffer and return a borrowed [`JsonTape`].
    ///
    /// Unescaped strings borrow directly from `input`; escaped strings are decoded
    /// into a single contiguous scratch string inside `self`.
    pub fn parse<'a>(&'a mut self, input: &'a str) -> Result<JsonTape<'a>, TapeError> {
        parser::parse_into(input, &mut self.arena, &mut self.scratch)?;
        Ok(JsonTape {
            input,
            arena: &self.arena,
        })
    }

    /// Total heap bytes currently retained by this buffer's allocations.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.arena.allocated_bytes() + self.scratch.allocated_bytes()
    }

    /// Release retained capacity if it exceeds [`MAX_RETAINED_TAPE_BYTES`].
    pub fn shrink_if_oversized(&mut self) {
        if self.retained_bytes() > MAX_RETAINED_TAPE_BYTES {
            self.arena = TapeArena::default();
            self.scratch = parser::ParseScratch::default();
        }
    }
}

/// Borrowed view over a parsed flat JSON tape.
///
/// Implements [`StateSource`] so it can be passed directly to
/// `WebUIHandler::render` without allocating `serde_json::Value` or `BTreeMap`.
#[derive(Clone, Copy)]
pub struct JsonTape<'a> {
    pub(crate) input: &'a str,
    pub(crate) arena: &'a TapeArena,
}

impl<'a> JsonTape<'a> {
    /// Borrow the root JSON value as a [`StateRef`].
    #[must_use]
    #[inline]
    pub fn root(&'a self) -> StateRef<'a> {
        self.node_ref(0)
    }

    #[inline]
    pub(crate) fn node_ref(&'a self, node_index: u32) -> StateRef<'a> {
        let Some(node) = self.arena.nodes.get(node_index as usize) else {
            return StateRef::null();
        };
        match node.kind {
            TapeKind::Null => StateRef::null(),
            TapeKind::Bool(b) => StateRef::bool(b),
            TapeKind::Int(i) => StateRef::int(i),
            TapeKind::Uint(u) => StateRef::uint(u),
            TapeKind::Float(f) => StateRef::float(f),
            TapeKind::BorrowedStr => {
                let start = node.raw_start as usize + 1;
                let end = ((node.raw_end_and_flags & NODE_RAW_END_MASK) as usize).saturating_sub(1);
                StateRef::str(self.input.get(start..end).unwrap_or(""))
            }
            TapeKind::EscapedStr { start, len } => {
                let start = start as usize;
                let end = start + len as usize;
                StateRef::str(self.arena.unescaped.get(start..end).unwrap_or(""))
            }
            TapeKind::Array { .. } => {
                StateRef::from_tape_array(TapeSeq::Borrowed(self, node_index))
            }
            TapeKind::Object(header_index) => {
                StateRef::from_tape_object(TapeObj::Borrowed(self, header_index))
            }
        }
    }

    /// Borrow the exact UTF-8 JSON source text backing this tape.
    #[must_use]
    #[inline]
    pub fn raw_json(&self) -> &'a str {
        self.input
    }

    /// Borrow the root value's compact, validated raw JSON span when canonical.
    #[must_use]
    #[inline]
    pub fn root_compact_raw_json(&'a self) -> Option<&'a str> {
        self.node_compact_raw(0)
    }

    #[inline]
    pub(crate) fn node_raw(&'a self, node_index: u32) -> Option<&'a str> {
        self.arena
            .nodes
            .get(node_index as usize)?
            .raw_json(self.input)
    }

    #[inline]
    pub(crate) fn node_compact_raw(&'a self, node_index: u32) -> Option<&'a str> {
        self.arena
            .nodes
            .get(node_index as usize)?
            .compact_raw_json(self.input)
    }
}

impl StateSource for JsonTape<'_> {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        self.root()
    }
}

impl fmt::Debug for JsonTape<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonTape")
            .field("input_bytes", &self.input.len())
            .field("nodes", &self.arena.nodes.len())
            .finish()
    }
}

/// Owned, immutable flat JSON tape (`Send + Sync + 'static`).
///
/// Used for prepared/cached state snapshots (such as Node.js `prepareState`)
/// where parsed state outlives a single request without allocating `BTreeMap`
/// or per-string heap objects.
pub struct OwnedJsonTape {
    input: Box<str>,
    arena: TapeArena,
}

impl OwnedJsonTape {
    /// Parse an owned JSON string into an immutable compact tape without copying the input text.
    pub fn from_string(input: String) -> Result<Self, TapeError> {
        let input = input.into_boxed_str();
        let mut arena = TapeArena::default();
        let mut scratch = parser::ParseScratch::default();
        parser::parse_into(&input, &mut arena, &mut scratch)?;
        arena.shrink_if_excessive();
        Ok(Self { input, arena })
    }

    /// Parse a borrowed JSON string into an immutable compact tape.
    pub fn parse_str(input: &str) -> Result<Self, TapeError> {
        Self::from_string(input.to_owned())
    }

    /// Borrow this owned tape as a [`JsonTape`] implementing [`StateSource`].
    #[must_use]
    #[inline]
    pub fn as_tape(&self) -> JsonTape<'_> {
        JsonTape {
            input: &self.input,
            arena: &self.arena,
        }
    }

    /// Borrow the root JSON value as a [`StateRef`] directly without an
    /// intermediate [`JsonTape`] stack slot.
    #[cfg(feature = "owned-tape-ref")]
    #[must_use]
    #[inline]
    pub fn root(&self) -> StateRef<'_> {
        self.node_ref(0)
    }

    /// Borrow the root value's compact, validated raw JSON span when canonical.
    #[cfg(feature = "owned-tape-ref")]
    #[must_use]
    #[inline]
    pub fn root_compact_raw_json(&self) -> Option<&str> {
        self.node_compact_raw(0)
    }

    #[cfg(feature = "owned-tape-ref")]
    #[inline]
    pub(crate) fn node_ref(&self, node_index: u32) -> StateRef<'_> {
        let Some(node) = self.arena.nodes.get(node_index as usize) else {
            return StateRef::null();
        };
        match node.kind {
            TapeKind::Null => StateRef::null(),
            TapeKind::Bool(b) => StateRef::bool(b),
            TapeKind::Int(i) => StateRef::int(i),
            TapeKind::Uint(u) => StateRef::uint(u),
            TapeKind::Float(f) => StateRef::float(f),
            TapeKind::BorrowedStr => {
                let start = node.raw_start as usize + 1;
                let end = ((node.raw_end_and_flags & NODE_RAW_END_MASK) as usize).saturating_sub(1);
                StateRef::str(self.input.get(start..end).unwrap_or(""))
            }
            TapeKind::EscapedStr { start, len } => {
                let start = start as usize;
                let end = start + len as usize;
                StateRef::str(self.arena.unescaped.get(start..end).unwrap_or(""))
            }
            TapeKind::Array { .. } => StateRef::from_tape_array(TapeSeq::Owned(self, node_index)),
            TapeKind::Object(header_index) => {
                StateRef::from_tape_object(TapeObj::Owned(self, header_index))
            }
        }
    }

    #[cfg(feature = "owned-tape-ref")]
    #[inline]
    pub(crate) fn node_raw(&self, node_index: u32) -> Option<&str> {
        self.arena
            .nodes
            .get(node_index as usize)?
            .raw_json(&self.input)
    }

    #[cfg(feature = "owned-tape-ref")]
    #[inline]
    pub(crate) fn node_compact_raw(&self, node_index: u32) -> Option<&str> {
        self.arena
            .nodes
            .get(node_index as usize)?
            .compact_raw_json(&self.input)
    }

    /// Borrow the exact UTF-8 JSON source text retained by this tape.
    #[must_use]
    #[inline]
    pub fn raw_json(&self) -> &str {
        &self.input
    }

    /// Estimated total heap bytes owned by this snapshot (for GC external memory hints).
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.input.len() + self.arena.allocated_bytes()
    }
}

#[cfg(feature = "owned-tape-ref")]
impl StateSource for OwnedJsonTape {
    #[inline]
    fn as_state_ref(&self) -> StateRef<'_> {
        self.root()
    }
}

impl fmt::Debug for OwnedJsonTape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedJsonTape")
            .field("heap_bytes", &self.heap_bytes())
            .field("nodes", &self.arena.nodes.len())
            .finish()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TapeSeq<'a> {
    Borrowed(&'a JsonTape<'a>, u32),
    #[cfg(feature = "owned-tape-ref")]
    Owned(&'a OwnedJsonTape, u32),
}

impl<'a> TapeSeq<'a> {
    #[inline(always)]
    fn parts(self) -> (&'a str, &'a TapeArena, u32) {
        match self {
            Self::Borrowed(tape, node_index) => (tape.input, tape.arena, node_index),
            #[cfg(feature = "owned-tape-ref")]
            Self::Owned(tape, node_index) => (&tape.input, &tape.arena, node_index),
        }
    }

    #[inline]
    fn node_ref(self, node_index: u32) -> StateRef<'a> {
        match self {
            Self::Borrowed(tape, _) => tape.node_ref(node_index),
            #[cfg(feature = "owned-tape-ref")]
            Self::Owned(tape, _) => tape.node_ref(node_index),
        }
    }

    #[inline]
    fn node_raw(self, node_index: u32) -> Option<&'a str> {
        let (input, arena, _) = self.parts();
        arena.nodes.get(node_index as usize)?.raw_json(input)
    }

    #[inline]
    fn node_compact_raw(self, node_index: u32) -> Option<&'a str> {
        match self {
            Self::Borrowed(tape, _) => tape.node_compact_raw(node_index),
            #[cfg(feature = "owned-tape-ref")]
            Self::Owned(tape, _) => tape.node_compact_raw(node_index),
        }
    }

    #[inline]
    fn children_slice(self) -> &'a [u32] {
        let (_, arena, node_index) = self.parts();
        let Some(node) = arena.nodes.get(node_index as usize) else {
            return &[];
        };
        match node.kind {
            TapeKind::Array { start, len } => arena
                .children
                .get(start as usize..start as usize + len as usize)
                .unwrap_or(&[]),
            _ => &[],
        }
    }

    #[inline]
    pub(crate) fn len(self) -> usize {
        self.children_slice().len()
    }

    #[inline]
    pub(crate) fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(crate) fn get(self, index: usize) -> Option<StateRef<'a>> {
        let &child_node = self.children_slice().get(index)?;
        Some(self.node_ref(child_node))
    }

    #[inline]
    pub(crate) fn get_with_raw(self, index: usize) -> Option<(StateRef<'a>, Option<&'a str>)> {
        let &child_node = self.children_slice().get(index)?;
        Some((self.node_ref(child_node), self.node_compact_raw(child_node)))
    }

    #[inline]
    pub(crate) fn get_with_verbatim_raw(
        self,
        index: usize,
    ) -> Option<(StateRef<'a>, Option<&'a str>)> {
        let &child_node = self.children_slice().get(index)?;
        Some((self.node_ref(child_node), self.node_raw(child_node)))
    }

    #[inline]
    pub(crate) fn raw_json(self) -> Option<&'a str> {
        let (input, arena, node_index) = self.parts();
        arena.nodes.get(node_index as usize)?.raw_json(input)
    }

    #[inline]
    pub(crate) fn compact_raw_json(self) -> Option<&'a str> {
        let (_, _, node_index) = self.parts();
        self.node_compact_raw(node_index)
    }

    pub(crate) fn write_canonical_json_into(self, out: &mut Vec<u8>) {
        let (input, arena, node_index) = self.parts();
        write_tape_node_canonical_json(input, arena, node_index, out);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TapeObj<'a> {
    Borrowed(&'a JsonTape<'a>, u32),
    #[cfg(feature = "owned-tape-ref")]
    Owned(&'a OwnedJsonTape, u32),
}

impl<'a> TapeObj<'a> {
    #[inline(always)]
    fn parts(self) -> (&'a str, &'a TapeArena, u32) {
        match self {
            Self::Borrowed(tape, header_index) => (tape.input, tape.arena, header_index),
            #[cfg(feature = "owned-tape-ref")]
            Self::Owned(tape, header_index) => (&tape.input, &tape.arena, header_index),
        }
    }

    #[inline]
    fn node_ref(self, node_index: u32) -> StateRef<'a> {
        match self {
            Self::Borrowed(tape, _) => tape.node_ref(node_index),
            #[cfg(feature = "owned-tape-ref")]
            Self::Owned(tape, _) => tape.node_ref(node_index),
        }
    }

    #[inline]
    fn node_raw(self, node_index: u32) -> Option<&'a str> {
        match self {
            Self::Borrowed(tape, _) => tape.node_raw(node_index),
            #[cfg(feature = "owned-tape-ref")]
            Self::Owned(tape, _) => tape.node_raw(node_index),
        }
    }

    #[inline]
    fn node_compact_raw(self, node_index: u32) -> Option<&'a str> {
        match self {
            Self::Borrowed(tape, _) => tape.node_compact_raw(node_index),
            #[cfg(feature = "owned-tape-ref")]
            Self::Owned(tape, _) => tape.node_compact_raw(node_index),
        }
    }

    #[inline]
    fn header(self) -> Option<TapeObjectHeader> {
        let (_, arena, header_index) = self.parts();
        arena.objects.get(header_index as usize).copied()
    }

    #[inline]
    fn members_slice(self) -> &'a [TapeMember] {
        let (_, arena, header_index) = self.parts();
        let Some(header) = arena.objects.get(header_index as usize).copied() else {
            return &[];
        };
        let start = header.members_start as usize;
        let end = start + header.len as usize;
        arena.members.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn len(self) -> usize {
        self.header().map_or(0, |h| h.len as usize)
    }

    #[inline]
    pub(crate) fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(crate) fn has_webui_key(self) -> bool {
        self.header()
            .is_some_and(|h| (h.index_mask_and_flags & OBJ_HAS_WEBUI_KEY) != 0)
    }

    #[inline]
    pub(crate) fn raw_json(self) -> Option<&'a str> {
        let (input, arena, header_index) = self.parts();
        let header = arena.objects.get(header_index as usize).copied()?;
        arena.nodes.get(header.node_index as usize)?.raw_json(input)
    }

    #[inline]
    pub(crate) fn compact_raw_json(self) -> Option<&'a str> {
        let header = self.header()?;
        if (header.index_mask_and_flags & OBJ_HAS_RAW_DUPLICATES) != 0 {
            return None;
        }
        self.node_compact_raw(header.node_index)
    }

    pub(crate) fn write_canonical_json_into(self, out: &mut Vec<u8>) {
        let (input, arena, header_index) = self.parts();
        let Some(header) = arena.objects.get(header_index as usize).copied() else {
            out.extend_from_slice(b"{}");
            return;
        };
        write_tape_node_canonical_json(input, arena, header.node_index, out);
    }

    #[inline]
    pub(crate) fn find_value_node(self, key: &str) -> Option<u32> {
        let (input, arena, header_index) = self.parts();
        find_value_node_in(input, arena, header_index, key)
    }

    #[inline]
    pub(crate) fn lookup_dotted_path(self, path: &str) -> Option<StateRef<'a>> {
        let (input, arena, header_index) = self.parts();
        let mut parts = path.split('.');
        let first = parts.next()?;
        let mut node_idx = find_value_node_in(input, arena, header_index, first)?;
        if first.len() == path.len() {
            return Some(self.node_ref(node_idx));
        }
        for part in parts {
            let node = arena.nodes.get(node_idx as usize)?;
            match node.kind {
                TapeKind::Object(next_header) => {
                    node_idx = find_value_node_in(input, arena, next_header, part)?;
                }
                TapeKind::Array { len, .. } if part == "length" => {
                    return Some(StateRef::uint(u64::from(len)));
                }
                TapeKind::BorrowedStr if part == "length" => {
                    let start = node.raw_start as usize + 1;
                    let end =
                        ((node.raw_end_and_flags & NODE_RAW_END_MASK) as usize).saturating_sub(1);
                    return Some(StateRef::uint(end.saturating_sub(start) as u64));
                }
                TapeKind::EscapedStr { len, .. } if part == "length" => {
                    return Some(StateRef::uint(u64::from(len)));
                }
                _ => return None,
            }
        }
        Some(self.node_ref(node_idx))
    }

    #[inline]
    pub(crate) fn get(self, key: &str) -> Option<StateRef<'a>> {
        let node = self.find_value_node(key)?;
        Some(self.node_ref(node))
    }

    /// Look up `key` using a caller-owned member-index `hint` (e.g. from a `<for>`
    /// loop over homogeneous JSON objects). Verifies exact key equality in O(1);
    /// on mismatch or out-of-bounds, falls back to normal lookup and updates `*hint`.
    #[inline]
    pub(crate) fn get_hinted(self, key: &str, hint: &mut u32) -> Option<StateRef<'a>> {
        let (input, arena, header_index) = self.parts();
        let header = arena.objects.get(header_index as usize).copied()?;
        let start = header.members_start as usize;
        let len = header.len as usize;
        let members = arena.members.get(start..start + len)?;
        let key_bytes = key.as_bytes();
        let raw_len = u32::try_from(key_bytes.len()).ok()?;
        let input_bytes = input.as_bytes();
        let unescaped_bytes = arena.unescaped.as_bytes();
        if let Some(member) = members.get(*hint as usize) {
            if member.key_equals_len(input_bytes, unescaped_bytes, key_bytes, raw_len) {
                return Some(self.node_ref(member.value_node));
            }
        }
        let member_idx = find_member_index_in(input, arena, header, members, key)?;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "member_idx is strictly bounded by header.len: u32"
        )]
        {
            *hint = member_idx as u32;
        }
        Some(self.node_ref(members[member_idx].value_node))
    }

    #[inline]
    pub(crate) fn get_with_raw(self, key: &str) -> Option<(StateRef<'a>, Option<&'a str>)> {
        let node = self.find_value_node(key)?;
        Some((self.node_ref(node), self.node_compact_raw(node)))
    }

    #[inline]
    pub(crate) fn get_with_verbatim_raw(
        self,
        key: &str,
    ) -> Option<(StateRef<'a>, Option<&'a str>)> {
        let node = self.find_value_node(key)?;
        Some((self.node_ref(node), self.node_raw(node)))
    }

    #[inline]
    pub(crate) fn get_compact_raw_json(self, key: &str) -> Option<&'a str> {
        let node = self.find_value_node(key)?;
        self.node_compact_raw(node)
    }

    #[inline]
    pub(crate) fn get_raw_json(self, key: &str) -> Option<&'a str> {
        let node = self.find_value_node(key)?;
        self.node_raw(node)
    }

    #[inline]
    pub(crate) fn contains_key(self, key: &str) -> bool {
        self.find_value_node(key).is_some()
    }

    #[inline]
    pub(crate) fn entry_at(self, index: usize) -> Option<(&'a str, StateRef<'a>)> {
        let (input, arena, _) = self.parts();
        let member = self.members_slice().get(index)?;
        let key = member.key_str(input, &arena.unescaped);
        Some((key, self.node_ref(member.value_node)))
    }

    pub(crate) fn for_each_entry(self, visitor: &mut dyn FnMut(&'a str, StateRef<'a>)) {
        let (input, arena, _) = self.parts();
        let unescaped = arena.unescaped.as_str();
        for member in self.members_slice() {
            let key = member.key_str(input, unescaped);
            visitor(key, self.node_ref(member.value_node));
        }
    }

    pub(crate) fn for_each_tape_entry(
        self,
        visitor: &mut dyn FnMut(&'a str, Option<&'a str>, StateRef<'a>),
    ) {
        let (input, arena, _) = self.parts();
        let unescaped = arena.unescaped.as_str();
        for member in self.members_slice() {
            let key = member.key_str(input, unescaped);
            let raw = self.node_compact_raw(member.value_node);
            visitor(key, raw, self.node_ref(member.value_node));
        }
    }
}

const OBJ_INDEXED_FLAGS: u32 = OBJ_INDEX_MASK | OBJ_BINARY_SEARCH_MEMBERS | OBJ_BINARY_SEARCH_SLOTS;

#[inline]
fn find_member_index_in(
    input: &str,
    arena: &TapeArena,
    header: TapeObjectHeader,
    members: &[TapeMember],
    key: &str,
) -> Option<usize> {
    let flags = header.index_mask_and_flags;
    if (flags & OBJ_INDEXED_FLAGS) == 0 {
        let key_bytes = key.as_bytes();
        let raw_len = u32::try_from(key_bytes.len()).ok()?;
        let input_bytes = input.as_bytes();
        let unescaped_bytes = arena.unescaped.as_bytes();
        for (idx, member) in members.iter().enumerate() {
            if member.key_equals_len(input_bytes, unescaped_bytes, key_bytes, raw_len) {
                return Some(idx);
            }
        }
        return None;
    }
    if (flags & (OBJ_BINARY_SEARCH_MEMBERS | OBJ_BINARY_SEARCH_SLOTS)) != 0 {
        return find_member_index_binary_search(input, arena, header, members, key);
    }
    find_member_index_hashed(input, arena, header, members, key)
}

#[inline]
fn find_value_node_in(input: &str, arena: &TapeArena, header_index: u32, key: &str) -> Option<u32> {
    let header = arena.objects.get(header_index as usize).copied()?;
    let start = header.members_start as usize;
    let len = header.len as usize;
    let members = arena.members.get(start..start + len)?;
    let idx = find_member_index_in(input, arena, header, members, key)?;
    Some(members[idx].value_node)
}

#[inline]
fn find_member_index_hashed(
    input: &str,
    arena: &TapeArena,
    header: TapeObjectHeader,
    members: &[TapeMember],
    key: &str,
) -> Option<usize> {
    let key_bytes = key.as_bytes();
    let raw_len = u32::try_from(key_bytes.len()).ok()?;
    let input_bytes = input.as_bytes();
    let unescaped_bytes = arena.unescaped.as_bytes();
    let mask = (header.index_mask_and_flags & OBJ_INDEX_MASK) as usize;
    let index_start = header.index_start as usize;
    let slots = arena.index_slots.get(index_start..index_start + mask + 1)?;
    let mut slot = (hash_key_bytes(key_bytes) as usize) & mask;
    for _ in 0..=MAX_HASH_PROBES {
        let entry = slots[slot];
        if entry == EMPTY_INDEX_SLOT {
            return None;
        }
        let member_idx = entry as usize;
        if let Some(member) = members.get(member_idx) {
            if member.key_equals_len(input_bytes, unescaped_bytes, key_bytes, raw_len) {
                return Some(member_idx);
            }
        }
        slot = (slot + 1) & mask;
    }
    None
}

#[cold]
#[inline(never)]
fn find_member_index_binary_search(
    input: &str,
    arena: &TapeArena,
    header: TapeObjectHeader,
    members: &[TapeMember],
    key: &str,
) -> Option<usize> {
    let unescaped = arena.unescaped.as_str();
    let flags = header.index_mask_and_flags;
    if (flags & OBJ_BINARY_SEARCH_MEMBERS) != 0 {
        return members
            .binary_search_by(|m| m.key_str(input, unescaped).cmp(key))
            .ok();
    }
    let index_start = header.index_start as usize;
    let slots = arena
        .index_slots
        .get(index_start..index_start + members.len())?;
    let pos = slots
        .binary_search_by(|&member_idx| {
            members
                .get(member_idx as usize)
                .map_or("", |m| m.key_str(input, unescaped))
                .cmp(key)
        })
        .ok()?;
    let idx = slots[pos] as usize;
    (idx < members.len()).then_some(idx)
}

/// Per-process randomly-seeded secret for fast hash-table indexing of large JSON objects.
///
/// Stored in an `AtomicU64` (`0` = uninitialized; initialized seed always has bit 0 set)
/// so hot lookups execute a single relaxed load instead of a `LazyLock` once check.
static OBJECT_HASH_SEED: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
fn object_hash_seed() -> u64 {
    let seed = OBJECT_HASH_SEED.load(Ordering::Relaxed);
    if seed != 0 {
        return seed;
    }
    init_object_hash_seed()
}

#[cold]
#[inline(never)]
fn init_object_hash_seed() -> u64 {
    let seed = RandomState::new().hash_one(0x517c_c1b7_2722_0a95u64) | 1;
    match OBJECT_HASH_SEED.compare_exchange(0, seed, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => seed,
        Err(existing) => existing,
    }
}

/// Fast per-process seeded hash for JSON object keys exceeding [`LINEAR_OBJECT_MAX`].
#[inline]
pub(crate) fn hash_key_bytes(bytes: &[u8]) -> u32 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = object_hash_seed() ^ (bytes.len() as u64);
    let (chunks, tail) = bytes.as_chunks::<8>();
    for chunk in chunks {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(*chunk)).wrapping_mul(K);
    }
    if !tail.is_empty() {
        let mut word = [0u8; 8];
        word[..tail.len()].copy_from_slice(tail);
        h = (h.rotate_left(5) ^ u64::from_le_bytes(word)).wrapping_mul(K);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "folding 64-bit hash into 32 bits for power-of-two table indexing"
    )]
    {
        h as u32
    }
}

#[derive(Clone, Copy)]
enum TapeWriteFrame {
    Array { start: u32, end: u32, cur: u32 },
    Object { start: u32, end: u32, cur: u32 },
}

struct TapeWriteCtx<'a> {
    input: &'a str,
    input_bytes: &'a [u8],
    unescaped: &'a str,
    arena: &'a TapeArena,
}

/// Iteratively serialize any `TapeArena` node to exact canonical JSON bytes
/// into `out`, copying validated raw slices directly for every canonical node
/// (strings, integers, canonical floats, bools, null, sorted objects, and
/// primitive arrays) and using zero-scan key copies for unescaped keys.
pub(crate) fn write_tape_node_canonical_json(
    input: &str,
    arena: &TapeArena,
    root_index: u32,
    out: &mut Vec<u8>,
) {
    let ctx = TapeWriteCtx {
        input,
        input_bytes: input.as_bytes(),
        unescaped: arena.unescaped.as_str(),
        arena,
    };
    let mut stack: Vec<TapeWriteFrame> = Vec::with_capacity(8);

    push_tape_node(&ctx, root_index, out, &mut stack);

    while let Some(top) = stack.last_mut() {
        match *top {
            TapeWriteFrame::Array { start, end, cur } => {
                if cur < end {
                    if cur > start {
                        out.push(b',');
                    }
                    *top = TapeWriteFrame::Array {
                        start,
                        end,
                        cur: cur + 1,
                    };
                    if let Some(&child_idx) = ctx.arena.children.get(cur as usize) {
                        push_tape_node(&ctx, child_idx, out, &mut stack);
                    }
                } else {
                    out.push(b']');
                    stack.pop();
                }
            }
            TapeWriteFrame::Object { start, end, cur } => {
                if cur < end {
                    if cur > start {
                        out.push(b',');
                    }
                    *top = TapeWriteFrame::Object {
                        start,
                        end,
                        cur: cur + 1,
                    };
                    if let Some(&member) = ctx.arena.members.get(cur as usize) {
                        if (member.key_len_and_flag & KEY_ESCAPED_FLAG) == 0 {
                            let ks = member.key_start as usize;
                            let ke = ks + member.key_len();
                            if let Some(kb) = ctx.input_bytes.get(ks..ke) {
                                out.push(b'"');
                                out.extend_from_slice(kb);
                                out.extend_from_slice(b"\":");
                            }
                        } else {
                            let key = member.key_str(ctx.input, ctx.unescaped);
                            crate::json_writer::write_json_str(out, key);
                            out.push(b':');
                        }
                        push_tape_node(&ctx, member.value_node, out, &mut stack);
                    }
                } else {
                    out.push(b'}');
                    stack.pop();
                }
            }
        }
    }
}

#[inline]
fn push_tape_node(
    ctx: &TapeWriteCtx<'_>,
    node_index: u32,
    out: &mut Vec<u8>,
    stack: &mut Vec<TapeWriteFrame>,
) {
    let Some(node) = ctx.arena.nodes.get(node_index as usize).copied() else {
        out.extend_from_slice(b"null");
        return;
    };
    if (node.raw_end_and_flags & NODE_NON_COMPACT) == 0 {
        let start = node.raw_start as usize;
        let end = (node.raw_end_and_flags & NODE_RAW_END_MASK) as usize;
        if let Some(raw) = ctx.input_bytes.get(start..end) {
            out.extend_from_slice(raw);
            return;
        }
    }
    match node.kind {
        TapeKind::Array { start, len } => {
            if len == 0 {
                out.extend_from_slice(b"[]");
            } else {
                out.push(b'[');
                stack.push(TapeWriteFrame::Array {
                    start,
                    end: start + len,
                    cur: start,
                });
            }
        }
        TapeKind::Object(header_index) => {
            let Some(header) = ctx.arena.objects.get(header_index as usize).copied() else {
                out.extend_from_slice(b"{}");
                return;
            };
            if header.len == 0 {
                out.extend_from_slice(b"{}");
            } else {
                out.push(b'{');
                stack.push(TapeWriteFrame::Object {
                    start: header.members_start,
                    end: header.members_start + header.len,
                    cur: header.members_start,
                });
            }
        }
        TapeKind::Null => out.extend_from_slice(b"null"),
        TapeKind::Bool(b) => out.extend_from_slice(if b { b"true" } else { b"false" }),
        TapeKind::Int(i) => crate::json_writer::write_json_i64(out, i),
        TapeKind::Uint(u) => crate::json_writer::write_json_u64(out, u),
        TapeKind::Float(f) => crate::json_writer::write_json_f64(out, f),
        TapeKind::BorrowedStr => {
            let s = ctx
                .input
                .get(
                    node.raw_start as usize + 1
                        ..((node.raw_end_and_flags & NODE_RAW_END_MASK) as usize).saturating_sub(1),
                )
                .unwrap_or("");
            crate::json_writer::write_json_str(out, s);
        }
        TapeKind::EscapedStr { start, len } => {
            let s = ctx
                .unescaped
                .get(start as usize..start as usize + len as usize)
                .unwrap_or("");
            crate::json_writer::write_json_str(out, s);
        }
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::*;
    use crate::{find_in_state_ref, StateKind};

    fn as_i64(r: Option<StateRef<'_>>) -> Option<i64> {
        match r?.kind() {
            StateKind::Int(v) => Some(v),
            StateKind::Uint(v) => i64::try_from(v).ok(),
            _ => None,
        }
    }

    #[test]
    fn lookup_dotted_path_handles_fast_single_dotted_escaped_utf8_and_hashed_objects() {
        // Object with > LINEAR_OBJECT_MAX (16) keys exercises both linear and hashed lookup paths,
        // plus escaped keys and multi-byte UTF-8 keys.
        let mut raw = String::from(
            r#"{"title":"hi","nested":{"leaf":{"count":42},"café":"ok","a\"b":"quoted"},"#,
        );
        for i in 0..20 {
            raw.push_str(&format!(r#""k{i}":{i},"#));
        }
        raw.push_str(r#""tail":"end"}"#);

        let mut buf = JsonTapeBuf::new();
        let tape = buf.parse(&raw).expect("valid JSON");
        let root = tape.root();
        assert_eq!(
            find_in_state_ref("title", root).and_then(StateRef::as_str),
            Some("hi"),
            "single-segment fast path"
        );
        assert_eq!(
            as_i64(find_in_state_ref("nested.leaf.count", root)),
            Some(42)
        );
        assert_eq!(
            find_in_state_ref("nested.café", root).and_then(StateRef::as_str),
            Some("ok")
        );
        assert_eq!(
            find_in_state_ref(r#"nested.a"b"#, root).and_then(StateRef::as_str),
            Some("quoted")
        );
        assert_eq!(as_i64(find_in_state_ref("k19", root)), Some(19));
        assert_eq!(
            find_in_state_ref("tail", root).and_then(StateRef::as_str),
            Some("end")
        );
        assert!(find_in_state_ref("missing", root).is_none());
        assert!(find_in_state_ref("nested.leaf.missing", root).is_none());
        assert!(find_in_state_ref("title.child", root).is_none());

        let owned = OwnedJsonTape::from_string(raw).expect("valid owned JSON");
        let owned_tape = owned.as_tape();
        let owned_root = owned_tape.root();
        assert_eq!(
            as_i64(find_in_state_ref("nested.leaf.count", owned_root)),
            Some(42)
        );
        assert_eq!(
            find_in_state_ref("nested.café", owned_root).and_then(StateRef::as_str),
            Some("ok")
        );
        assert_eq!(
            find_in_state_ref(r#"nested.a"b"#, owned_root).and_then(StateRef::as_str),
            Some("quoted")
        );
        assert_eq!(as_i64(find_in_state_ref("k19", owned_root)), Some(19));
    }

    #[test]
    fn get_hinted_handles_homogeneous_reordered_and_missing_keys() {
        let mut obj0 = String::from("{");
        let mut obj2 = String::from("{");
        for i in 0..20 {
            if i > 0 {
                obj0.push(',');
            }
            obj0.push_str(&format!("\"f{i}\":{i}"));
        }
        obj0.push('}');
        for (pos, i) in (0..20).rev().enumerate() {
            if i == 7 {
                continue;
            }
            if pos > 0 {
                obj2.push(',');
            }
            obj2.push_str(&format!("\"f{i}\":{}", i * 10));
        }
        obj2.push('}');
        let raw = format!("[{obj0},{obj0},{obj2}]");

        let mut buf = JsonTapeBuf::new();
        let tape = buf.parse(&raw).expect("valid JSON array");
        let arr = tape.root().as_array().expect("root array");
        let mut hints = [0u32; 20];

        let o0 = arr.get(0).and_then(StateRef::as_object).expect("o0");
        for (i, hint) in hints.iter_mut().enumerate() {
            let key = format!("f{i}");
            assert_eq!(as_i64(o0.get_hinted(&key, hint)), Some(i as i64));
        }
        let primed = hints;
        let o1 = arr.get(1).and_then(StateRef::as_object).expect("o1");
        for (i, hint) in hints.iter_mut().enumerate() {
            let key = format!("f{i}");
            assert_eq!(as_i64(o1.get_hinted(&key, hint)), Some(i as i64));
        }
        assert_eq!(
            hints, primed,
            "homogeneous second object must hit every hint"
        );
        let o2 = arr.get(2).and_then(StateRef::as_object).expect("o2");
        for (i, hint) in hints.iter_mut().enumerate() {
            let key = format!("f{i}");
            let expected = if i == 7 { None } else { Some((i * 10) as i64) };
            assert_eq!(as_i64(o2.get_hinted(&key, hint)), expected);
        }
    }

    #[test]
    fn scientific_notation_matches_serde_json_value() {
        let cases = [
            "121e058",
            "121e+058",
            "-121e058",
            "121e-058",
            "1e23",
            "1e-23",
            "1e308",
            "1.7976931348623157e308",
            "-1.7976931348623157e308",
            "2.2250738585072014e-308",
            "5e-324",
            "1e-324",
            "-1e-324",
            "-0",
            "-0.0",
            "0e0",
            "-0e0",
            "1e0",
            "9007199254740993",
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775808",
            "-9223372036854775809",
            "123456789012345678901234567890e058",
            "[121e058,-0.0,1e-324,5e-324]",
            r#"{"a":121e058,"b":1e-308,"c":-0.0}"#,
        ];

        let mut buf = JsonTapeBuf::new();
        for input in cases {
            let tape = buf
                .parse(input)
                .unwrap_or_else(|e| panic!("tape failed on {input}: {e}"));
            let val: serde_json::Value = serde_json::from_str(input)
                .unwrap_or_else(|e| panic!("serde failed on {input}: {e}"));
            assert_eq!(
                tape.as_state_ref().is_truthy(),
                val.as_state_ref().is_truthy(),
                "truthy mismatch on {input}"
            );
            assert!(
                tape.as_state_ref().json_equals(val.as_state_ref()),
                "json_equals mismatch on {input}: tape={:?} serde={:?}",
                tape.as_state_ref().as_f64(),
                val.as_state_ref().as_f64()
            );
            assert!(
                val.as_state_ref().json_equals(tape.as_state_ref()),
                "reverse json_equals mismatch on {input}"
            );
            let expected = serde_json::to_string(&tape.as_state_ref()).expect("tape serialize");
            let mut canonical = Vec::new();
            let wrote = tape
                .root()
                .write_tape_canonical_json(&mut canonical)
                .expect("canonical write");
            if wrote {
                assert_eq!(
                    std::str::from_utf8(&canonical).expect("utf8"),
                    expected,
                    "canonical json mismatch on {input}"
                );
            }
            if input.contains('e') || input.contains('.') {
                assert_eq!(
                    tape.as_state_ref().as_f64().map(f64::to_bits),
                    val.as_state_ref().as_f64().map(f64::to_bits),
                    "f64 bit mismatch on {input}"
                );
            }
            let mut reparse_buf = JsonTapeBuf::new();
            let reparsed = reparse_buf.parse(&expected).expect("reparse serialized");
            assert!(
                reparsed.as_state_ref().json_equals(val.as_state_ref()),
                "round-trip json_equals mismatch on {input}"
            );
        }

        // Overflowing exponents must be rejected as finite f64 by both parsers.
        for overflow in ["1e309", "-1e309", "1.7976931348623159e308"] {
            assert!(buf.parse(overflow).is_err(), "tape accepted {overflow}");
            assert!(
                serde_json::from_str::<f64>(overflow).is_err(),
                "serde accepted {overflow}"
            );
        }
    }
}
