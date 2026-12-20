// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Unbounded Verus proof for `crates/webui-expressions/src/lib.rs` logical
//! operator limit enforcement (`<= 5` operators, no mixed `AND`/`OR`).

use vstd::prelude::*;

verus! {

pub const MAX_LOGICAL_OPS: usize = 5;

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Op {
    And,
    Or,
}

pub open spec fn spec_all_same_op(ops: Seq<Op>) -> bool {
    forall|i: int, j: int| 0 <= i < ops.len() && 0 <= j < ops.len() ==> ops[i] == ops[j]
}

pub open spec fn spec_valid_compound_ops(ops: Seq<Op>) -> bool {
    ops.len() <= MAX_LOGICAL_OPS && spec_all_same_op(ops)
}

/// Iterative validator mirroring `count_logical_operators` in `webui-expressions`:
/// proves termination and exact equivalence to `spec_valid_compound_ops` for all
/// operator sequences of arbitrary length `N >= 0`.
pub fn validate_logical_ops(ops: &[Op]) -> (ok: bool)
    ensures
        ok == spec_valid_compound_ops(ops@),
{
    let mut count: usize = 0;
    let mut last: Option<Op> = None;
    let mut has_mixed: bool = false;
    let mut i: usize = 0;

    while i < ops.len()
        invariant
            0 <= i <= ops@.len(),
            count == i,
            i == 0 ==> last.is_none() && !has_mixed,
            i > 0 ==> last == Some(ops@[0]),
            !has_mixed <==> spec_all_same_op(ops@.subrange(0, i as int)),
        decreases ops@.len() - i,
    {
        let op = ops[i];
        let ghost prev_mixed = has_mixed;
        match last {
            Some(prev) => {
                let same = match (prev, op) {
                    (Op::And, Op::And) | (Op::Or, Op::Or) => true,
                    _ => false,
                };
                if !same {
                    has_mixed = true;
                }
            }
            None => {
                last = Some(op);
            }
        }
        proof {
            let next_sub = ops@.subrange(0, (i + 1) as int);
            if !has_mixed {
                assert forall|a: int, b: int| 0 <= a < next_sub.len() && 0 <= b < next_sub.len()
                    implies next_sub[a] == next_sub[b] by {
                    if i > 0 {
                        if a < i as int {
                            assert(ops@.subrange(0, i as int)[a] == ops@.subrange(0, i as int)[0]);
                        }
                        if b < i as int {
                            assert(ops@.subrange(0, i as int)[b] == ops@.subrange(0, i as int)[0]);
                        }
                    }
                };
            } else if prev_mixed {
                let (a, b) = choose|a: int, b: int|
                    0 <= a < i as int && 0 <= b < i as int && ops@[a] != ops@[b];
                assert(next_sub[a] != next_sub[b]);
            } else {
                assert(next_sub[0] != next_sub[i as int]);
            }
        }
        count = count + 1;
        i = i + 1;
    }

    proof {
        assert(ops@.subrange(0, ops@.len() as int) =~= ops@);
    }

    count <= MAX_LOGICAL_OPS && !has_mixed
}

} // verus!
