// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Single-register short-circuiting condition bytecode (`cond_tape`).
//!
//! Replaces nested heap-allocated `ConditionExpr` protobuf trees with a flat,
//! deduplicated byte stream that evaluates iteratively using a single `bool`
//! accumulator register, zero stack, zero heap allocations, and exact
//! short-circuit semantics for `&&` and `||`.

#[cfg(feature = "compiler-ir")]
use std::collections::HashMap;

use super::string_pool::{StrId, StringPool};
use super::varint::{read_u8, read_varint, WupError};
#[cfg(feature = "compiler-ir")]
use super::varint::{varint_size, write_varint};
#[cfg(feature = "compiler-ir")]
use crate::enums::{ComparisonOperator, LogicalOperator};
#[cfg(feature = "compiler-ir")]
use crate::ir::{
    condition_expr, CompoundCondition, ConditionExpr, IdentifierCondition, NotCondition, Predicate,
};

/// Index into a `CompactBodyBlock`'s deduplicated condition table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CondId(pub u32);

impl CondId {
    /// Sentinel representing an absent condition (`Option::None`).
    pub const NONE: Self = Self(u32::MAX);

    #[inline]
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }
}

/// Condition bytecode opcodes (shared with `webui-expressions`).
pub const COND_OP_LIT_TRUE: u8 = 0x01;
pub const COND_OP_LIT_FALSE: u8 = 0x02;
pub const COND_OP_IDENT: u8 = 0x03;
pub const COND_OP_PRED_GT: u8 = 0x04;
pub const COND_OP_PRED_LT: u8 = 0x05;
pub const COND_OP_PRED_EQ: u8 = 0x06;
pub const COND_OP_PRED_NE: u8 = 0x07;
pub const COND_OP_PRED_GE: u8 = 0x08;
pub const COND_OP_PRED_LE: u8 = 0x09;
pub const COND_OP_NOT: u8 = 0x0A;
pub const COND_OP_AND_SKIP: u8 = 0x0B;
pub const COND_OP_OR_SKIP: u8 = 0x0C;
pub const COND_OP_ERR_MIXED: u8 = 0x0D;
pub const COND_OP_ERR_TOO_MANY: u8 = 0x0E;
pub const COND_OP_ERR_INVALID: u8 = 0x0F;

/// Validate one condition bytecode slice in a single non-recursive O(N) pass:
/// verifies all opcodes, `StrId` bounds, value-before-branch ordering, and
/// that every `AND_SKIP` / `OR_SKIP` jump lands on a strict-forward instruction
/// boundary `<= slice.len()`.
pub(crate) fn validate_cond_slice(slice: &[u8], strings: &StringPool) -> Result<(), WupError> {
    if slice.is_empty() {
        return Err(WupError::InvalidCondition);
    }
    // Preserve exact jump validation without allocating a boundary table
    // for each small condition.
    let mut short = [false; 64];
    let mut long;
    let boundaries = if slice.len() < short.len() {
        &mut short[..]
    } else {
        long = vec![false; slice.len() + 1];
        &mut long[..]
    };
    let mut jumps: Vec<usize> = Vec::new();
    let mut cursor = slice;
    let mut expect_value = true;

    while !cursor.is_empty() {
        let pc = slice.len() - cursor.len();
        boundaries[pc] = true;
        let op = read_u8(&mut cursor)?;
        match op {
            COND_OP_LIT_TRUE | COND_OP_LIT_FALSE => {
                if !expect_value {
                    return Err(WupError::InvalidCondition);
                }
                expect_value = false;
            }
            COND_OP_IDENT => {
                if !expect_value {
                    return Err(WupError::InvalidCondition);
                }
                let id = StrId(read_varint(&mut cursor)?);
                if !strings.contains(id) {
                    return Err(WupError::OutOfBoundsId);
                }
                expect_value = false;
            }
            COND_OP_PRED_GT..=COND_OP_PRED_LE => {
                if !expect_value {
                    return Err(WupError::InvalidCondition);
                }
                let left = StrId(read_varint(&mut cursor)?);
                let right = StrId(read_varint(&mut cursor)?);
                if !strings.contains(left) || !strings.contains(right) {
                    return Err(WupError::OutOfBoundsId);
                }
                expect_value = false;
            }
            COND_OP_NOT => {
                if expect_value {
                    return Err(WupError::InvalidCondition);
                }
            }
            COND_OP_AND_SKIP | COND_OP_OR_SKIP => {
                if expect_value {
                    return Err(WupError::InvalidCondition);
                }
                let skip = read_varint(&mut cursor)? as usize;
                let after = slice.len() - cursor.len();
                let target = after.checked_add(skip).ok_or(WupError::InvalidJump)?;
                if skip == 0 || target > slice.len() {
                    return Err(WupError::InvalidJump);
                }
                jumps.push(target);
                expect_value = true;
            }
            COND_OP_ERR_MIXED | COND_OP_ERR_INVALID => {
                if pc != 0 {
                    return Err(WupError::InvalidCondition);
                }
                if cursor.is_empty() {
                    return Ok(());
                }
            }
            COND_OP_ERR_TOO_MANY => {
                let _count = read_varint(&mut cursor)?;
                if pc != 0 {
                    return Err(WupError::InvalidCondition);
                }
                if cursor.is_empty() {
                    return Ok(());
                }
            }
            _ => return Err(WupError::InvalidOpcode),
        }
    }
    if expect_value {
        return Err(WupError::InvalidCondition);
    }
    boundaries[slice.len()] = true;
    for target in jumps {
        if !boundaries.get(target).copied().unwrap_or(false) {
            return Err(WupError::InvalidJump);
        }
    }
    Ok(())
}

/// Deduplicating condition bytecode pool builder (build-time only).
#[cfg(feature = "compiler-ir")]
#[derive(Default)]
pub(crate) struct CondPoolBuilder {
    tape: Vec<u8>,
    offsets: Vec<u32>,
    dedup: HashMap<Vec<u8>, CondId>,
}

#[cfg(feature = "compiler-ir")]
impl CondPoolBuilder {
    pub(crate) fn new() -> Self {
        Self {
            tape: Vec::new(),
            offsets: vec![0],
            dedup: HashMap::new(),
        }
    }

    /// Compile and intern `expr` into the deduplicated condition tape.
    pub(crate) fn intern(
        &mut self,
        expr: &ConditionExpr,
        str_ids: &HashMap<String, StrId>,
    ) -> Result<CondId, WupError> {
        let bytes = compile_condition_to_tape(expr, str_ids)?;
        if let Some(&existing) = self.dedup.get(&bytes) {
            return Ok(existing);
        }
        let id =
            CondId(u32::try_from(self.offsets.len() - 1).map_err(|_| WupError::VarintOverflow)?);
        self.tape.extend_from_slice(&bytes);
        let end = u32::try_from(self.tape.len()).map_err(|_| WupError::VarintOverflow)?;
        self.offsets.push(end);
        self.dedup.insert(bytes, id);
        Ok(id)
    }

    pub(crate) fn finish(self) -> (Box<[u8]>, Box<[u32]>) {
        if self.offsets.len() <= 1 {
            return (Box::default(), Box::default());
        }
        (
            self.tape.into_boxed_slice(),
            self.offsets.into_boxed_slice(),
        )
    }
}

/// Visit every string inside a `ConditionExpr` iteratively for string-pool counting.
#[cfg(feature = "compiler-ir")]
pub(crate) fn count_condition_strings(root: &ConditionExpr, mut on_str: impl FnMut(&str)) {
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        match expr.expr.as_ref() {
            Some(condition_expr::Expr::Identifier(id)) => {
                if id.value != "true" && id.value != "false" {
                    on_str(&id.value);
                }
            }
            Some(condition_expr::Expr::Predicate(pred)) => {
                on_str(&pred.left);
                on_str(&pred.right);
            }
            Some(condition_expr::Expr::Not(not)) => {
                if let Some(inner) = not.condition.as_deref() {
                    stack.push(inner);
                }
            }
            Some(condition_expr::Expr::Compound(comp)) => {
                if let Some(r) = comp.right.as_deref() {
                    stack.push(r);
                }
                if let Some(l) = comp.left.as_deref() {
                    stack.push(l);
                }
            }
            None => {}
        }
    }
}

#[cfg(feature = "compiler-ir")]
fn check_logical_limits(root: &ConditionExpr) -> Option<Vec<u8>> {
    let mut count = 0u32;
    let mut first_op: Option<i32> = None;
    let mut mixed = false;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.expr.as_ref() {
            Some(condition_expr::Expr::Compound(comp)) => {
                count = count.saturating_add(1);
                if let Some(prev) = first_op {
                    if prev != comp.op {
                        mixed = true;
                    }
                } else {
                    first_op = Some(comp.op);
                }
                if let Some(r) = comp.right.as_deref() {
                    stack.push(r);
                }
                if let Some(l) = comp.left.as_deref() {
                    stack.push(l);
                }
            }
            Some(condition_expr::Expr::Not(not)) => {
                if let Some(inner) = not.condition.as_deref() {
                    stack.push(inner);
                }
            }
            _ => {}
        }
    }
    if count > 5 {
        let mut out = Vec::with_capacity(3);
        out.push(COND_OP_ERR_TOO_MANY);
        write_varint(count, &mut out);
        return Some(out);
    }
    if mixed {
        return Some(vec![COND_OP_ERR_MIXED]);
    }
    None
}

#[cfg(feature = "compiler-ir")]
enum CompileTask<'a> {
    Eval(&'a ConditionExpr),
    EmitNot,
    /// Record the start offset of the RHS, emit placeholder skip, evaluate RHS, then patch skip.
    EmitBranch {
        op: u8,
        rhs: &'a ConditionExpr,
    },
    PatchBranch {
        skip_pos: usize,
        rhs_start: usize,
    },
}

/// Compile a `ConditionExpr` AST into single-register short-circuiting bytecode
/// iteratively (zero recursion).
///
/// Invalid operator-limit conditions (`>5` logical ops or mixed `&&`/`||`) carry
/// a leading `COND_OP_ERR_*` marker so runtime evaluation fails in O(1) while
/// preserving the full bytecode body for lossless `decode_cond_to_ir`.
#[cfg(feature = "compiler-ir")]
pub(crate) fn compile_condition_to_tape(
    root: &ConditionExpr,
    str_ids: &HashMap<String, StrId>,
) -> Result<Vec<u8>, WupError> {
    let mut out = check_logical_limits(root).unwrap_or_else(|| Vec::with_capacity(16));
    let mut tasks = vec![CompileTask::Eval(root)];

    while let Some(task) = tasks.pop() {
        match task {
            CompileTask::Eval(node) => {
                if !push_eval_task(node, str_ids, &mut out, &mut tasks) {
                    return Ok(vec![COND_OP_ERR_INVALID]);
                }
            }
            CompileTask::EmitNot => out.push(COND_OP_NOT),
            CompileTask::EmitBranch { op, rhs } => {
                out.push(op);
                let skip_pos = out.len();
                out.push(0);
                let rhs_start = out.len();
                tasks.push(CompileTask::PatchBranch {
                    skip_pos,
                    rhs_start,
                });
                tasks.push(CompileTask::Eval(rhs));
            }
            CompileTask::PatchBranch {
                skip_pos,
                rhs_start,
            } => {
                patch_skip(&mut out, skip_pos, rhs_start)?;
            }
        }
    }
    Ok(out)
}

#[cfg(feature = "compiler-ir")]
fn push_eval_task<'a>(
    node: &'a ConditionExpr,
    str_ids: &HashMap<String, StrId>,
    out: &mut Vec<u8>,
    tasks: &mut Vec<CompileTask<'a>>,
) -> bool {
    match node.expr.as_ref() {
        Some(condition_expr::Expr::Identifier(id)) => {
            if id.value == "true" {
                out.push(COND_OP_LIT_TRUE);
            } else if id.value == "false" {
                out.push(COND_OP_LIT_FALSE);
            } else {
                out.push(COND_OP_IDENT);
                let sid = str_ids.get(&id.value).copied().unwrap_or(StrId::EMPTY);
                write_varint(sid.0, out);
            }
            true
        }
        Some(condition_expr::Expr::Predicate(pred)) => {
            let op_byte = match ComparisonOperator::try_from(pred.operator) {
                Ok(ComparisonOperator::GreaterThan) => COND_OP_PRED_GT,
                Ok(ComparisonOperator::LessThan) => COND_OP_PRED_LT,
                Ok(ComparisonOperator::Equal) => COND_OP_PRED_EQ,
                Ok(ComparisonOperator::NotEqual) => COND_OP_PRED_NE,
                Ok(ComparisonOperator::GreaterThanOrEqual) => COND_OP_PRED_GE,
                Ok(ComparisonOperator::LessThanOrEqual) => COND_OP_PRED_LE,
                _ => return false,
            };
            out.push(op_byte);
            let left = str_ids.get(&pred.left).copied().unwrap_or(StrId::EMPTY);
            let right = str_ids.get(&pred.right).copied().unwrap_or(StrId::EMPTY);
            write_varint(left.0, out);
            write_varint(right.0, out);
            true
        }
        Some(condition_expr::Expr::Not(not)) => {
            let Some(inner) = not.condition.as_deref() else {
                return false;
            };
            tasks.push(CompileTask::EmitNot);
            tasks.push(CompileTask::Eval(inner));
            true
        }
        Some(condition_expr::Expr::Compound(comp)) => {
            let (Some(left), Some(right)) = (comp.left.as_deref(), comp.right.as_deref()) else {
                return false;
            };
            let op = match LogicalOperator::try_from(comp.op) {
                Ok(LogicalOperator::And) => COND_OP_AND_SKIP,
                Ok(LogicalOperator::Or) => COND_OP_OR_SKIP,
                _ => return false,
            };
            tasks.push(CompileTask::EmitBranch { op, rhs: right });
            tasks.push(CompileTask::Eval(left));
            true
        }
        None => false,
    }
}

#[cfg(feature = "compiler-ir")]
fn patch_skip(out: &mut Vec<u8>, skip_pos: usize, rhs_start: usize) -> Result<(), WupError> {
    let skip_len = u32::try_from(out.len() - rhs_start).map_err(|_| WupError::VarintOverflow)?;
    let vlen = varint_size(skip_len);
    if vlen == 1 {
        out[skip_pos] = u8::try_from(skip_len).unwrap_or(0);
    } else {
        let extra = vlen - 1;
        let rhs_bytes = out.len() - rhs_start;
        out.resize(out.len() + extra, 0);
        out.copy_within(rhs_start..rhs_start + rhs_bytes, rhs_start + extra);
        let mut v = skip_len;
        let mut pos = skip_pos;
        loop {
            if v < 0x80 {
                out[pos] = u8::try_from(v).unwrap_or(0);
                break;
            }
            out[pos] = (u8::try_from(v & 0x7f).unwrap_or(0)) | 0x80;
            v >>= 7;
            pos += 1;
        }
    }
    Ok(())
}

/// Iteratively reconstruct a `ConditionExpr` AST from validated condition bytecode
/// (used by `webui-codegen-rust`, `webui-codegen-js`, and `webui inspect`).
#[cfg(feature = "compiler-ir")]
pub(crate) fn decode_cond_to_ir(slice: &[u8], strings: &StringPool) -> ConditionExpr {
    enum Step<'a> {
        Parse(&'a [u8]),
        WrapNot,
        WrapCompound(LogicalOperator),
    }

    // Strip any leading compile-time operator-limit prefix so lossless AST
    // reconstruction still recovers the full expression tree.
    let mut body = slice;
    if let Some(&first) = body.first() {
        if first == COND_OP_ERR_MIXED {
            body = &body[1..];
        } else if first == COND_OP_ERR_TOO_MANY {
            body = &body[1..];
            let _ = read_varint(&mut body);
        }
    }

    let mut stack = vec![Step::Parse(body)];
    let mut values: Vec<ConditionExpr> = Vec::new();

    while let Some(step) = stack.pop() {
        match step {
            Step::WrapNot => {
                if let Some(inner) = values.pop() {
                    values.push(ConditionExpr {
                        expr: Some(condition_expr::Expr::Not(Box::new(NotCondition {
                            condition: Some(Box::new(inner)),
                        }))),
                    });
                }
            }
            Step::WrapCompound(op) => {
                if let (Some(right), Some(left)) = (values.pop(), values.pop()) {
                    values.push(ConditionExpr {
                        expr: Some(condition_expr::Expr::Compound(Box::new(
                            CompoundCondition {
                                left: Some(Box::new(left)),
                                op: op as i32,
                                right: Some(Box::new(right)),
                            },
                        ))),
                    });
                }
            }
            Step::Parse(mut cur) => {
                // Collect sequential suffix ops (NOT, AND_SKIP(rhs), OR_SKIP(rhs))
                // applied to the leading atom, then fold left-to-right.
                let mut atom_parsed = false;
                let mut ops: Vec<Step<'_>> = Vec::new();
                while !cur.is_empty() {
                    let Ok(op) = read_u8(&mut cur) else {
                        break;
                    };
                    match op {
                        COND_OP_LIT_TRUE if !atom_parsed => {
                            values.push(ConditionExpr {
                                expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                                    value: "true".to_owned(),
                                })),
                            });
                            atom_parsed = true;
                        }
                        COND_OP_LIT_FALSE if !atom_parsed => {
                            values.push(ConditionExpr {
                                expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                                    value: "false".to_owned(),
                                })),
                            });
                            atom_parsed = true;
                        }
                        COND_OP_IDENT if !atom_parsed => {
                            let id = StrId(read_varint(&mut cur).unwrap_or(0));
                            values.push(ConditionExpr {
                                expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                                    value: strings.get(id).to_owned(),
                                })),
                            });
                            atom_parsed = true;
                        }
                        COND_OP_PRED_GT..=COND_OP_PRED_LE if !atom_parsed => {
                            let left = StrId(read_varint(&mut cur).unwrap_or(0));
                            let right = StrId(read_varint(&mut cur).unwrap_or(0));
                            let cmp = match op {
                                COND_OP_PRED_GT => ComparisonOperator::GreaterThan,
                                COND_OP_PRED_LT => ComparisonOperator::LessThan,
                                COND_OP_PRED_EQ => ComparisonOperator::Equal,
                                COND_OP_PRED_NE => ComparisonOperator::NotEqual,
                                COND_OP_PRED_GE => ComparisonOperator::GreaterThanOrEqual,
                                _ => ComparisonOperator::LessThanOrEqual,
                            };
                            values.push(ConditionExpr {
                                expr: Some(condition_expr::Expr::Predicate(Box::new(Predicate {
                                    left: strings.get(left).to_owned(),
                                    operator: cmp as i32,
                                    right: strings.get(right).to_owned(),
                                }))),
                            });
                            atom_parsed = true;
                        }
                        COND_OP_NOT => ops.push(Step::WrapNot),
                        COND_OP_AND_SKIP | COND_OP_OR_SKIP => {
                            let skip = read_varint(&mut cur).unwrap_or(0) as usize;
                            let rhs = cur.get(..skip).unwrap_or(&[]);
                            cur = cur.get(skip..).unwrap_or(&[]);
                            let log_op = if op == COND_OP_AND_SKIP {
                                LogicalOperator::And
                            } else {
                                LogicalOperator::Or
                            };
                            // Execute `Parse(rhs)` BEFORE `WrapCompound` (stack is LIFO,
                            // and `ops` is pushed onto `stack` in reverse order below).
                            ops.push(Step::Parse(rhs));
                            ops.push(Step::WrapCompound(log_op));
                        }
                        _ => return ConditionExpr::default(),
                    }
                }
                for step in ops.into_iter().rev() {
                    stack.push(step);
                }
            }
        }
    }

    values.pop().unwrap_or_default()
}
