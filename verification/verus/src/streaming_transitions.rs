// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Unbounded Verus proof for `crates/webui-handler/src/streaming/session.rs`
//! and `packages/webui-framework/src/streaming-coordinator.ts` wire & bitset
//! invariants:
//! - Boundary IDs in `0..512` map injectively onto a 16×`u32` (64-byte) bitset
//!   with zero out-of-bounds indexing and O(1) duplicate rejection.
//! - Stream record sequences are strictly monotonic and gapless (`0, 1, 2, ...`),
//!   and at most one terminal record is ever emitted.

use vstd::prelude::*;

verus! {

pub const MAX_BOUNDARY_OCCURRENCES: usize = 512;
pub const BITSET_WORDS: usize = 16;

pub struct BoundaryCommitTracker {
    pub words: Vec<u32>,
    pub next_seq: u64,
    pub terminal_emitted: bool,
}

impl BoundaryCommitTracker {
    pub open spec fn well_formed(&self) -> bool {
        self.words@.len() == BITSET_WORDS
    }

    pub open spec fn spec_is_committed(&self, id: usize) -> bool
        recommends
            self.well_formed(),
            id < MAX_BOUNDARY_OCCURRENCES,
    {
        let word = id / 32;
        let bit = (id % 32) as u32;
        ((self.words@[word as int] >> bit) & 1u32) != 0u32
    }

    pub fn new() -> (res: Self)
        ensures
            res.well_formed(),
            res.next_seq == 0,
            !res.terminal_emitted,
            forall|id: usize| id < MAX_BOUNDARY_OCCURRENCES ==> !res.spec_is_committed(id),
    {
        let mut words: Vec<u32> = Vec::with_capacity(BITSET_WORDS);
        let mut i: usize = 0;
        while i < BITSET_WORDS
            invariant
                0 <= i <= BITSET_WORDS,
                words@.len() == i,
                forall|k: int| 0 <= k < i ==> words@[k] == 0u32,
            decreases BITSET_WORDS - i,
        {
            words.push(0u32);
            i = i + 1;
        }
        let res = Self {
            words,
            next_seq: 0,
            terminal_emitted: false,
        };
        proof {
            assert forall|id: usize| id < MAX_BOUNDARY_OCCURRENCES implies !res.spec_is_committed(id) by {
                let word = (id / 32) as int;
                assert(0 <= word < BITSET_WORDS);
                assert(res.words@[word] == 0u32);
                let bit = (id % 32) as u32;
                assert(((0u32 >> bit) & 1u32) == 0u32) by (bit_vector);
            };
        }
        res
    }

    /// Commit one boundary occurrence (in-order or out-of-order): rejects
    /// out-of-range IDs, post-terminal records, and duplicate commits in O(1),
    /// while preserving all other committed bits and advancing `next_seq` by 1.
    pub fn commit_boundary(&mut self, id: usize) -> (seq: Option<u64>)
        requires
            old(self).well_formed(),
            old(self).next_seq < u64::MAX,
        ensures
            final(self).well_formed(),
            match seq {
                Some(s) => {
                    s == old(self).next_seq
                        && final(self).next_seq == old(self).next_seq + 1
                        && !old(self).terminal_emitted
                        && id < MAX_BOUNDARY_OCCURRENCES
                        && !old(self).spec_is_committed(id)
                        && final(self).spec_is_committed(id)
                        && (forall|other: usize|
                            other < MAX_BOUNDARY_OCCURRENCES && other != id
                                ==> final(self).spec_is_committed(other)
                                    == old(self).spec_is_committed(other))
                        && final(self).terminal_emitted == old(self).terminal_emitted
                }
                None => {
                    final(self).next_seq == old(self).next_seq
                        && final(self).terminal_emitted == old(self).terminal_emitted
                        && final(self).words@ =~= old(self).words@
                }
            },
    {
        if self.terminal_emitted || id >= MAX_BOUNDARY_OCCURRENCES {
            return None;
        }
        let word_idx: usize = id / 32;
        let bit_idx: u32 = (id % 32) as u32;
        let mask: u32 = 1u32 << bit_idx;
        let prev_word: u32 = self.words[word_idx];
        if (prev_word & mask) != 0u32 {
            return None;
        }
        let new_word: u32 = prev_word | mask;
        self.words.set(word_idx, new_word);
        let assigned = self.next_seq;
        self.next_seq = assigned + 1;
        proof {
            assert(bit_idx < 32u32);
            assert((((prev_word | (1u32 << bit_idx)) >> bit_idx) & 1u32) != 0u32) by (bit_vector)
                requires
                    bit_idx < 32u32,
            ;
            assert((((prev_word >> bit_idx) & 1u32) == 0u32)) by (bit_vector)
                requires
                    bit_idx < 32u32,
                    (prev_word & (1u32 << bit_idx)) == 0u32,
            ;
            assert forall|other: usize|
                other < MAX_BOUNDARY_OCCURRENCES && other != id
                implies self.spec_is_committed(other) == old(self).spec_is_committed(other) by {
                let ow = other / 32;
                let ob = (other % 32) as u32;
                if ow == word_idx {
                    assert(ob != bit_idx);
                    assert((((prev_word | (1u32 << bit_idx)) >> ob) & 1u32)
                        == ((prev_word >> ob) & 1u32)) by (bit_vector)
                        requires
                            bit_idx < 32u32,
                            ob < 32u32,
                            ob != bit_idx,
                    ;
                }
            };
        }
        Some(assigned)
    }

    /// Emit the single terminal record (`kind == 4`). Rejects any duplicate terminal.
    pub fn emit_terminal(&mut self) -> (seq: Option<u64>)
        requires
            old(self).well_formed(),
            old(self).next_seq < u64::MAX,
        ensures
            final(self).well_formed(),
            final(self).words@ =~= old(self).words@,
            match seq {
                Some(s) => {
                    !old(self).terminal_emitted
                        && final(self).terminal_emitted
                        && s == old(self).next_seq
                        && final(self).next_seq == old(self).next_seq + 1
                }
                None => {
                    old(self).terminal_emitted
                        && final(self).terminal_emitted
                        && final(self).next_seq == old(self).next_seq
                }
            },
    {
        if self.terminal_emitted {
            return None;
        }
        self.terminal_emitted = true;
        let assigned = self.next_seq;
        self.next_seq = assigned + 1;
        Some(assigned)
    }
}

} // verus!
