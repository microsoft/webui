// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Server slot permissions, dense visitation, and native text span narrowing.

use vstd::prelude::*;

verus! {

/// All uses of one slot must agree on its mask; a zero bit cannot be
/// referenced even by a plural branch that the current count never selects.
pub fn allowed_argument(paths: u16, index: u32) -> (allowed: bool)
    requires
        index < 16,
    ensures
        allowed == (((paths >> index) & 1u16) != 0),
{
    let allowed = (paths & (1u16 << index)) != 0;
    proof {
        assert(allowed == (((paths >> index) & 1u16) != 0))
            by (bit_vector)
            requires
                index < 16,
                allowed == ((paths & (1u16 << index)) != 0),
        ;
    }
    allowed
}

/// Marking a server slot cannot change a different slot's presence in the word.
pub fn mark_seen(word: u64, slot: u32, other: u32) -> (updated: u64)
    requires
        other < 64,
    ensures
        ((updated >> (slot & 63u32)) & 1u64) == 1,
        other != (slot & 63u32) ==> ((updated >> other) & 1u64) == ((word >> other) & 1u64),
{
    let bit = slot & 63u32;
    assert((slot & 63u32) < 64u32) by (bit_vector);
    let updated = word | (1u64 << bit);
    proof {
        assert(((updated >> bit) & 1u64) == 1) by (bit_vector)
            requires bit < 64, updated == (word | (1u64 << bit));
        assert(other != bit ==> ((updated >> other) & 1u64) == ((word >> other) & 1u64))
            by (bit_vector)
            requires other < 64, bit < 64, updated == (word | (1u64 << bit));
    }
    updated
}

/// An append-only text or opcode arena preserves both checked endpoints
/// through narrowing, subsequent appends and widening for slicing.
pub fn compact_span(start: usize, end: usize, final_len: usize) -> (span: Option<(u32, u32)>)
    requires
        start <= end <= final_len,
    ensures
        match span {
            Some((s, e)) => s as usize == start && e as usize == end && s <= e && e <= final_len,
            None => end > u32::MAX,
        },
{
    if start <= u32::MAX as usize && end <= u32::MAX as usize {
        Some((start as u32, end as u32))
    } else {
        None
    }
}

} // verus!
