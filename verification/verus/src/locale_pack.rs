// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Operand permissions and native span narrowing in `webui-handler/src/i18n/prepared.rs`.

use vstd::prelude::*;

verus! {

/// Intersecting permissions for repeated uses never revives a folded operand.
pub fn allowed_argument(previous: u16, paths: u16, index: u32) -> (allowed: bool)
    requires
        index < 16,
    ensures
        allowed == (((previous >> index) & 1u16) != 0 && ((paths >> index) & 1u16) != 0),
{
    let allowed = ((previous & paths) & (1u16 << index)) != 0;
    proof {
        assert(allowed == (((previous >> index) & 1u16) != 0 && ((paths >> index) & 1u16) != 0))
            by (bit_vector)
            requires
                index < 16,
                allowed == (((previous & paths) & (1u16 << index)) != 0),
        ;
    }
    allowed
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
