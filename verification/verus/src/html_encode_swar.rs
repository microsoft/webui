// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Unbounded Verus proof for `crates/webui-handler/src/html_encode.rs`.
//!
//! Proves for all byte slice lengths `N >= 0` that:
//! 1. The 6-byte `ESCAPE_MASK` bitmask test `needs_escape(b)` matches the
//!    exact HTML escape table (`&`, `<`, `>`, `"`, `'`, `/`).
//! 2. `find_first_escape` terminates and returns the exact minimum index `i`
//!    where `spec_needs_escape(bytes[i])` holds, or `None` iff no byte needs escaping.

use vstd::prelude::*;

verus! {

pub const ESCAPE_MASK: u64 =
    (1u64 << (b'"' as u64))
    | (1u64 << (b'&' as u64))
    | (1u64 << (b'\'' as u64))
    | (1u64 << (b'/' as u64))
    | (1u64 << (b'<' as u64))
    | (1u64 << (b'>' as u64));

pub open spec fn spec_needs_escape(b: u8) -> bool {
    b == b'&' || b == b'<' || b == b'>' || b == b'"' || b == b'\'' || b == b'/'
}

pub open spec fn spec_no_escape_in(bytes: Seq<u8>, lo: int, hi: int) -> bool {
    forall|k: int| lo <= k < hi ==> !spec_needs_escape(#[trigger] bytes[k])
}

pub fn needs_escape(byte: u8) -> (res: bool)
    ensures
        res == spec_needs_escape(byte),
{
    let res = byte < 64 && (((ESCAPE_MASK >> (byte as u64)) & 1u64) != 0);
    proof {
        assert(res == spec_needs_escape(byte)) by (bit_vector)
            requires
                res == (byte < 64 && (((ESCAPE_MASK >> (byte as u64)) & 1u64) != 0)),
        ;
    }
    res
}

pub fn find_first_escape(bytes: &[u8]) -> (res: Option<usize>)
    ensures
        match res {
            Some(idx) => {
                idx < bytes@.len()
                    && spec_needs_escape(bytes@[idx as int])
                    && spec_no_escape_in(bytes@, 0, idx as int)
            }
            None => spec_no_escape_in(bytes@, 0, bytes@.len() as int),
        },
{
    let mut i: usize = 0;
    while i < bytes.len()
        invariant
            0 <= i <= bytes@.len(),
            spec_no_escape_in(bytes@, 0, i as int),
        decreases bytes@.len() - i,
    {
        if needs_escape(bytes[i]) {
            return Some(i);
        }
        i = i + 1;
    }
    None
}

} // verus!
