// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Unbounded Verus proof for `crates/webui-state/src/tape/mod.rs` bit-packed
//! span/key metadata and zero-panic slice-bound invariants.

use vstd::prelude::*;

verus! {

pub const NODE_NON_COMPACT: u32 = 1u32 << 31;
pub const NODE_RAW_END_MASK: u32 = !NODE_NON_COMPACT;
pub const KEY_ESCAPED_FLAG: u32 = 1u32 << 31;
pub const KEY_LEN_MASK: u32 = !KEY_ESCAPED_FLAG;

/// Proves that packing `(key_len, escaped)` into `key_len_and_flags` is an
/// exact bijection for all `key_len <= KEY_LEN_MASK`.
pub fn pack_unpack_key_len(key_len: u32, escaped: bool) -> (res: (u32, bool))
    requires
        key_len <= KEY_LEN_MASK,
    ensures
        res.0 == key_len,
        res.1 == escaped,
{
    let flag: u32 = if escaped { KEY_ESCAPED_FLAG } else { 0u32 };
    let packed: u32 = key_len | flag;
    let unpacked_len: u32 = packed & KEY_LEN_MASK;
    let unpacked_flag: bool = (packed & KEY_ESCAPED_FLAG) != 0u32;
    proof {
        assert(unpacked_len == key_len && unpacked_flag == escaped) by (bit_vector)
            requires
                key_len <= KEY_LEN_MASK,
                flag == (if escaped { KEY_ESCAPED_FLAG } else { 0u32 }),
                packed == (key_len | flag),
                unpacked_len == (packed & KEY_LEN_MASK),
                unpacked_flag == ((packed & KEY_ESCAPED_FLAG) != 0u32),
        ;
    }
    (unpacked_len, unpacked_flag)
}

/// Proves that packing `(raw_end, non_compact)` into `raw_end_and_flags` is an
/// exact bijection for all `raw_end <= NODE_RAW_END_MASK`.
pub fn pack_unpack_raw_end(raw_end: u32, non_compact: bool) -> (res: (u32, bool))
    requires
        raw_end <= NODE_RAW_END_MASK,
    ensures
        res.0 == raw_end,
        res.1 == non_compact,
{
    let flag: u32 = if non_compact { NODE_NON_COMPACT } else { 0u32 };
    let packed: u32 = raw_end | flag;
    let unpacked_end: u32 = packed & NODE_RAW_END_MASK;
    let unpacked_flag: bool = (packed & NODE_NON_COMPACT) != 0u32;
    proof {
        assert(unpacked_end == raw_end && unpacked_flag == non_compact) by (bit_vector)
            requires
                raw_end <= NODE_RAW_END_MASK,
                flag == (if non_compact { NODE_NON_COMPACT } else { 0u32 }),
                packed == (raw_end | flag),
                unpacked_end == (packed & NODE_RAW_END_MASK),
                unpacked_flag == ((packed & NODE_NON_COMPACT) != 0u32),
        ;
    }
    (unpacked_end, unpacked_flag)
}

/// Proves that a validated tape span `(raw_start, raw_end_and_flags)` over an
/// input buffer of arbitrary length `input_len` always yields safe slice bounds.
pub fn checked_raw_slice_bounds(
    raw_start: u32,
    raw_end_and_flags: u32,
    input_len: usize,
) -> (bounds: Option<(usize, usize)>)
    ensures
        match bounds {
            Some((s, e)) => s <= e && e <= input_len,
            None => true,
        },
{
    let s = raw_start as usize;
    let e = (raw_end_and_flags & NODE_RAW_END_MASK) as usize;
    if s <= e && e <= input_len {
        Some((s, e))
    } else {
        None
    }
}

} // verus!
