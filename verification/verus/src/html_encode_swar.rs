// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Unbounded Verus proof for `crates/webui-handler/src/html_encode.rs`.
//!
//! Proves for all byte slice lengths `N >= 0` and all 64-bit SWAR words that:
//! 1. The 6-byte `ESCAPE_MASK` bitmask test `needs_escape(b)` matches the
//!    exact HTML escape table (`&`, `<`, `>`, `"`, `'`, `/`).
//! 2. The 64-bit SWAR predicate `word_has_escape(w)` (using `has_zero_byte`
//!    and the `0xC0C0_C0C0_C0C0_C0C0` fast-skip mask) is mathematically
//!    equivalent to checking whether any of the 8 packed bytes needs escaping.
//! 3. The 8-byte SWAR chunk-skipping `find_first_escape` loop terminates and
//!    returns the exact minimum index `i` where `spec_needs_escape(bytes[i])`
//!    holds, or `None` iff no byte needs escaping.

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

pub open spec fn spec_word_le(b0: u8, b1: u8, b2: u8, b3: u8, b4: u8, b5: u8, b6: u8, b7: u8) -> u64 {
    (b0 as u64)
        | ((b1 as u64) << 8u64)
        | ((b2 as u64) << 16u64)
        | ((b3 as u64) << 24u64)
        | ((b4 as u64) << 32u64)
        | ((b5 as u64) << 40u64)
        | ((b6 as u64) << 48u64)
        | ((b7 as u64) << 56u64)
}

pub open spec fn spec_has_zero_byte(x: u64) -> bool {
    (x.wrapping_sub(0x0101_0101_0101_0101u64) & !x & 0x8080_8080_8080_8080u64) != 0u64
}

pub open spec fn spec_word_has_escape(w: u64) -> bool {
    if !spec_has_zero_byte(w & 0xC0C0_C0C0_C0C0_C0C0u64) {
        false
    } else {
        spec_has_zero_byte(w ^ 0x2626_2626_2626_2626u64)
            || spec_has_zero_byte(w ^ 0x3C3C_3C3C_3C3C_3C3Cu64)
            || spec_has_zero_byte(w ^ 0x3E3E_3E3E_3E3E_3E3Eu64)
            || spec_has_zero_byte(w ^ 0x2222_2222_2222_2222u64)
            || spec_has_zero_byte(w ^ 0x2727_2727_2727_2727u64)
            || spec_has_zero_byte(w ^ 0x2F2F_2F2F_2F2F_2F2Fu64)
    }
}

pub fn has_zero_byte(x: u64) -> (res: bool)
    ensures
        res == spec_has_zero_byte(x),
{
    (x.wrapping_sub(0x0101_0101_0101_0101u64) & !x & 0x8080_8080_8080_8080u64) != 0u64
}

pub fn word_has_escape(w: u64) -> (res: bool)
    ensures
        res == spec_word_has_escape(w),
{
    if !has_zero_byte(w & 0xC0C0_C0C0_C0C0_C0C0u64) {
        return false;
    }
    has_zero_byte(w ^ 0x2626_2626_2626_2626u64)
        || has_zero_byte(w ^ 0x3C3C_3C3C_3C3C_3C3Cu64)
        || has_zero_byte(w ^ 0x3E3E_3E3E_3E3E_3E3Eu64)
        || has_zero_byte(w ^ 0x2222_2222_2222_2222u64)
        || has_zero_byte(w ^ 0x2727_2727_2727_2727u64)
        || has_zero_byte(w ^ 0x2F2F_2F2F_2F2F_2F2Fu64)
}

proof fn lemma_word_has_escape_equiv(
    b0: u8, b1: u8, b2: u8, b3: u8, b4: u8, b5: u8, b6: u8, b7: u8,
)
    ensures
        spec_word_has_escape(spec_word_le(b0, b1, b2, b3, b4, b5, b6, b7))
            == (spec_needs_escape(b0)
                || spec_needs_escape(b1)
                || spec_needs_escape(b2)
                || spec_needs_escape(b3)
                || spec_needs_escape(b4)
                || spec_needs_escape(b5)
                || spec_needs_escape(b6)
                || spec_needs_escape(b7)),
{
    let w = spec_word_le(b0, b1, b2, b3, b4, b5, b6, b7);
    assert(spec_word_has_escape(w)
        == (spec_needs_escape(b0)
            || spec_needs_escape(b1)
            || spec_needs_escape(b2)
            || spec_needs_escape(b3)
            || spec_needs_escape(b4)
            || spec_needs_escape(b5)
            || spec_needs_escape(b6)
            || spec_needs_escape(b7))) by (bit_vector)
        requires
            w == ((b0 as u64)
                | ((b1 as u64) << 8u64)
                | ((b2 as u64) << 16u64)
                | ((b3 as u64) << 24u64)
                | ((b4 as u64) << 32u64)
                | ((b5 as u64) << 40u64)
                | ((b6 as u64) << 48u64)
                | ((b7 as u64) << 56u64)),
    ;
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
    let mut offset: usize = 0;
    let len = bytes.len();

    // Production 8-byte SWAR chunk fast-skip loop.
    while len - offset >= 8
        invariant
            0 <= offset <= len,
            len == bytes@.len(),
            spec_no_escape_in(bytes@, 0, offset as int),
        decreases len - offset,
    {
        let b0 = bytes[offset];
        let b1 = bytes[offset + 1];
        let b2 = bytes[offset + 2];
        let b3 = bytes[offset + 3];
        let b4 = bytes[offset + 4];
        let b5 = bytes[offset + 5];
        let b6 = bytes[offset + 6];
        let b7 = bytes[offset + 7];
        let w: u64 = (b0 as u64)
            | ((b1 as u64) << 8u64)
            | ((b2 as u64) << 16u64)
            | ((b3 as u64) << 24u64)
            | ((b4 as u64) << 32u64)
            | ((b5 as u64) << 40u64)
            | ((b6 as u64) << 48u64)
            | ((b7 as u64) << 56u64);

        proof {
            lemma_word_has_escape_equiv(b0, b1, b2, b3, b4, b5, b6, b7);
        }

        if word_has_escape(w) {
            let mut j: usize = 0;
            while j < 8
                invariant
                    0 <= j <= 8,
                    offset + 8 <= len,
                    len == bytes@.len(),
                    spec_no_escape_in(bytes@, 0, (offset + j) as int),
                decreases 8 - j,
            {
                if needs_escape(bytes[offset + j]) {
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
            spec_no_escape_in(bytes@, 0, offset as int),
        decreases len - offset,
    {
        if needs_escape(bytes[offset]) {
            return Some(offset);
        }
        offset = offset + 1;
    }
    None
}

} // verus!
