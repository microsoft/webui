// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Unbounded Verus proof for `crates/webui-handler/src/html_encode.rs`.
//!
//! Models the live 256-entry `ESCAPE_LUT` 8-byte unrolled OR-reduction chunk +
//! tail loop (`crates/webui-handler/src/html_encode.rs:42-81`) and proves for
//! all byte slice lengths `N >= 0` that:
//! 1. `build_escape_lut()` initializes the 256-byte `ESCAPE_LUT` so that
//!    `lut[b] != 0 <==> b in {'&', '<', '>', '"', '\'', '/'}` for every byte `b: u8`.
//! 2. The 8-byte OR-reduction fast-skip condition
//!    `(lut[c0] | lut[c1] | ... | lut[c7]) != 0` is mathematically equivalent to
//!    checking whether any of the 8 chunk bytes needs HTML escaping.
//! 3. `find_first_escape` terminates and returns the exact minimum index `i`
//!    where `spec_needs_escape(bytes[i])` holds, or `None` iff no byte needs
//!    escaping.

use vstd::prelude::*;

verus! {

pub open spec fn spec_needs_escape(b: u8) -> bool {
    b == b'&' || b == b'<' || b == b'>' || b == b'"' || b == b'\'' || b == b'/'
}

pub open spec fn spec_escape_lut_code(b: u8) -> u8 {
    if b == b'&' {
        1u8
    } else if b == b'<' {
        2u8
    } else if b == b'>' {
        3u8
    } else if b == b'"' {
        4u8
    } else if b == b'\'' {
        5u8
    } else if b == b'/' {
        6u8
    } else {
        0u8
    }
}

pub open spec fn spec_no_escape_in(bytes: Seq<u8>, lo: int, hi: int) -> bool {
    forall|k: int| lo <= k < hi ==> !spec_needs_escape(#[trigger] bytes[k])
}

/// Models `ESCAPE_LUT` initialization in `crates/webui-handler/src/html_encode.rs:42-51`.
pub fn build_escape_lut() -> (table: [u8; 256])
    ensures
        forall|b: u8| #[trigger] table[b as int] == spec_escape_lut_code(b),
        forall|b: u8| (#[trigger] table[b as int] != 0u8) == spec_needs_escape(b),
{
    let mut table: [u8; 256] = [0u8; 256];
    table[b'&' as usize] = 1u8;
    table[b'<' as usize] = 2u8;
    table[b'>' as usize] = 3u8;
    table[b'"' as usize] = 4u8;
    table[b'\'' as usize] = 5u8;
    table[b'/' as usize] = 6u8;
    table
}

proof fn lemma_or8_nonzero_equiv(
    e0: u8, e1: u8, e2: u8, e3: u8, e4: u8, e5: u8, e6: u8, e7: u8,
)
    ensures
        ((e0 | e1 | e2 | e3 | e4 | e5 | e6 | e7) != 0u8)
            == (e0 != 0u8 || e1 != 0u8 || e2 != 0u8 || e3 != 0u8
                || e4 != 0u8 || e5 != 0u8 || e6 != 0u8 || e7 != 0u8),
{
    assert(((e0 | e1 | e2 | e3 | e4 | e5 | e6 | e7) != 0u8)
        == (e0 != 0u8 || e1 != 0u8 || e2 != 0u8 || e3 != 0u8
            || e4 != 0u8 || e5 != 0u8 || e6 != 0u8 || e7 != 0u8)) by (bit_vector);
}

/// Models `find_first_escape` in `crates/webui-handler/src/html_encode.rs:54-81`.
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
    let lut = build_escape_lut();
    let mut offset: usize = 0;
    let len = bytes.len();

    // Production 8-byte unrolled ESCAPE_LUT OR-reduction chunk loop.
    while len - offset >= 8
        invariant
            0 <= offset <= len,
            len == bytes@.len(),
            forall|b: u8| (#[trigger] lut[b as int] != 0u8) == spec_needs_escape(b),
            spec_no_escape_in(bytes@, 0, offset as int),
        decreases len - offset,
    {
        let e0 = lut[bytes[offset] as usize];
        let e1 = lut[bytes[offset + 1] as usize];
        let e2 = lut[bytes[offset + 2] as usize];
        let e3 = lut[bytes[offset + 3] as usize];
        let e4 = lut[bytes[offset + 4] as usize];
        let e5 = lut[bytes[offset + 5] as usize];
        let e6 = lut[bytes[offset + 6] as usize];
        let e7 = lut[bytes[offset + 7] as usize];

        proof {
            lemma_or8_nonzero_equiv(e0, e1, e2, e3, e4, e5, e6, e7);
        }

        if (e0 | e1 | e2 | e3 | e4 | e5 | e6 | e7) != 0u8 {
            let mut j: usize = 0;
            while j < 8
                invariant
                    0 <= j <= 8,
                    offset + 8 <= len,
                    len == bytes@.len(),
                    forall|b: u8| (#[trigger] lut[b as int] != 0u8) == spec_needs_escape(b),
                    spec_no_escape_in(bytes@, 0, (offset + j) as int),
                decreases 8 - j,
            {
                if lut[bytes[offset + j] as usize] != 0u8 {
                    return Some(offset + j);
                }
                j = j + 1;
            }
        }
        offset = offset + 8;
    }

    // Tail scan for the final 0..7 bytes.
    while offset < len
        invariant
            0 <= offset <= len,
            len == bytes@.len(),
            forall|b: u8| (#[trigger] lut[b as int] != 0u8) == spec_needs_escape(b),
            spec_no_escape_in(bytes@, 0, offset as int),
        decreases len - offset,
    {
        if lut[bytes[offset] as usize] != 0u8 {
            return Some(offset);
        }
        offset = offset + 1;
    }
    None
}

} // verus!
