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
        match last {
            Some(prev) => {
                if prev != op {
                    has_mixed = true;
                }
            }
            None => {
                last = Some(op);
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
