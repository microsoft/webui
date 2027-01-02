// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative compile-time mutual-exclusivity proof for top-level `<if>`
//! branches inside a virtualized `<for>` body.
//!
//! Virtualized row measurement, ARIA indexing, and interaction leases require
//! each logical item to render at most one root element. When a virtual `<for>`
//! switches between alternative row templates using sibling top-level `<if>`
//! directives (for example sticky section headers vs ordinary rows), this
//! module proves pairwise unsatisfiability of `C_i && C_j` across both Rust
//! (`webui-expressions`) and browser (`template-conditions.ts`) semantics.

use webui_protocol::{
    condition_expr::Expr, ComparisonOperator, ConditionExpr, LogicalOperator, PredicateOperand,
};

/// Upper bound on disjunctive clauses produced per branch when expanding to DNF.
const MAX_DNF_CLAUSES: usize = 32;
/// Upper bound on iterative expansion steps per branch.
const MAX_DNF_STEPS: usize = 256;
/// Largest integer magnitude represented losslessly as an IEEE-754 `f64`
/// (`Number.MAX_SAFE_INTEGER`, `2^53 - 1`), so `v + 1 != v` holds strictly.
const MAX_SAFE_INT: u64 = (1u64 << 53) - 1;

#[derive(Clone, Copy)]
enum CondAtom<'a> {
    Const(bool),
    Truthy {
        path: &'a str,
        positive: bool,
    },
    Predicate {
        left: &'a str,
        op: ComparisonOperator,
        right: &'a str,
        positive: bool,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum JsNumeric {
    Nan,
    Finite(f64),
    Ambiguous,
}

/// Returns `true` iff every pair `(i, j)` with `i < j` in `branches` is
/// provably mutually exclusive (cannot both evaluate to `true` for the same
/// item in either Rust SSR or JS client evaluation).
pub(crate) fn branches_are_mutually_exclusive(branches: &[Option<ConditionExpr>]) -> bool {
    if branches.len() < 2 {
        return true;
    }

    let mut dnfs = Vec::with_capacity(branches.len());
    for branch in branches {
        let Some(expr) = branch.as_ref() else {
            return false;
        };
        let Some(dnf) = expr_to_dnf(expr) else {
            return false;
        };
        dnfs.push(dnf);
    }

    for i in 0..dnfs.len() {
        for j in (i + 1)..dnfs.len() {
            if !dnfs_are_disjoint(&dnfs[i], &dnfs[j]) {
                return false;
            }
        }
    }
    true
}

struct PartialClause<'a> {
    atoms: Vec<CondAtom<'a>>,
    pending: Vec<(&'a ConditionExpr, bool)>,
}

/// Iteratively expand `root` into Disjunctive Normal Form (`Vec<Vec<CondAtom>>`).
///
/// Returns `None` if the condition is malformed or exceeds bounded expansion
/// budgets, causing the caller to conservatively reject the branch set.
fn expr_to_dnf<'a>(root: &'a ConditionExpr) -> Option<Vec<Vec<CondAtom<'a>>>> {
    let mut work = vec![PartialClause {
        atoms: Vec::new(),
        pending: vec![(root, false)],
    }];
    let mut done: Vec<Vec<CondAtom<'a>>> = Vec::new();
    let mut steps = 0usize;

    while let Some(mut clause) = work.pop() {
        let Some((expr, negated)) = clause.pending.pop() else {
            done.push(clause.atoms);
            if done.len() > MAX_DNF_CLAUSES {
                return None;
            }
            continue;
        };
        steps += 1;
        if steps > MAX_DNF_STEPS {
            return None;
        }
        match expr.expr.as_ref()? {
            Expr::Not(not_cond) => {
                clause
                    .pending
                    .push((not_cond.condition.as_deref()?, !negated));
                work.push(clause);
            }
            Expr::Identifier(id) => {
                clause
                    .atoms
                    .push(identifier_to_atom(id.value.as_str(), negated));
                work.push(clause);
            }
            Expr::Predicate(pred) => {
                clause.atoms.push(predicate_to_atom(pred, negated)?);
                work.push(clause);
            }
            Expr::Compound(comp) => {
                let left = comp.left.as_deref()?;
                let right = comp.right.as_deref()?;
                let is_conj = match LogicalOperator::try_from(comp.op).ok()? {
                    LogicalOperator::And => !negated,
                    LogicalOperator::Or => negated,
                    LogicalOperator::Unspecified => return None,
                };
                if is_conj {
                    clause.pending.push((right, negated));
                    clause.pending.push((left, negated));
                    work.push(clause);
                } else {
                    if done.len() + work.len() + 2 > MAX_DNF_CLAUSES {
                        return None;
                    }
                    let mut right_pending = clause.pending.clone();
                    right_pending.push((right, negated));
                    work.push(PartialClause {
                        atoms: clause.atoms.clone(),
                        pending: right_pending,
                    });
                    clause.pending.push((left, negated));
                    work.push(clause);
                }
            }
        }
    }

    Some(done)
}

fn identifier_to_atom(value: &str, negated: bool) -> CondAtom<'_> {
    match value {
        "true" => CondAtom::Const(!negated),
        "false" => CondAtom::Const(negated),
        path => CondAtom::Truthy {
            path,
            positive: !negated,
        },
    }
}

fn predicate_to_atom(pred: &webui_protocol::Predicate, negated: bool) -> Option<CondAtom<'_>> {
    let op = ComparisonOperator::try_from(pred.operator).ok()?;
    if op == ComparisonOperator::Unspecified {
        return None;
    }
    // `!(a == b)` <-> `a != b` and `!(a != b)` <-> `a == b` hold identically
    // in Rust and JS (including `NaN`/`undefined`). Negated ordered comparisons
    // (`!(a < b)`) are NOT rewritten to `a >= b` because `NaN`/`undefined` makes
    // both `!(a < b)` and `!(a >= b)` true in JS.
    let (norm_op, positive) = if negated {
        match op {
            ComparisonOperator::Equal => (ComparisonOperator::NotEqual, true),
            ComparisonOperator::NotEqual => (ComparisonOperator::Equal, true),
            other => (other, false),
        }
    } else {
        (op, true)
    };
    Some(CondAtom::Predicate {
        left: pred.left.as_str(),
        op: norm_op,
        right: pred.right.as_str(),
        positive,
    })
}

fn dnfs_are_disjoint(a: &[Vec<CondAtom<'_>>], b: &[Vec<CondAtom<'_>>]) -> bool {
    a.iter()
        .all(|ca| b.iter().all(|cb| clauses_contradict(ca, cb)))
}

fn clauses_contradict(a: &[CondAtom<'_>], b: &[CondAtom<'_>]) -> bool {
    clause_is_unsatisfiable(a)
        || clause_is_unsatisfiable(b)
        || a.iter().any(|x| b.iter().any(|y| atoms_contradict(*x, *y)))
}

fn clause_is_unsatisfiable(clause: &[CondAtom<'_>]) -> bool {
    for i in 0..clause.len() {
        if matches!(clause[i], CondAtom::Const(false)) {
            return true;
        }
        for j in (i + 1)..clause.len() {
            if atoms_contradict(clause[i], clause[j]) {
                return true;
            }
        }
    }
    false
}

fn atoms_contradict(a: CondAtom<'_>, b: CondAtom<'_>) -> bool {
    match (a, b) {
        (CondAtom::Const(false), _) | (_, CondAtom::Const(false)) => true,
        (
            CondAtom::Truthy {
                path: p1,
                positive: pos1,
            },
            CondAtom::Truthy {
                path: p2,
                positive: pos2,
            },
        ) => p1 == p2 && pos1 != pos2,
        (
            CondAtom::Predicate {
                left: l1,
                op: op1,
                right: r1,
                positive: pos1,
            },
            CondAtom::Predicate {
                left: l2,
                op: op2,
                right: r2,
                positive: pos2,
            },
        ) => predicates_contradict((l1, op1, r1, pos1), (l2, op2, r2, pos2)),
        _ => false,
    }
}

fn predicates_contradict(
    p1: (&str, ComparisonOperator, &str, bool),
    p2: (&str, ComparisonOperator, &str, bool),
) -> bool {
    let (l1, op1, r1, pos1) = p1;
    let (l2, op2, r2, pos2) = p2;
    let o1 = PredicateOperand::classify(r1);
    let o2 = PredicateOperand::classify(r2);
    if matches!(o1, PredicateOperand::Invalid) || matches!(o2, PredicateOperand::Invalid) {
        return false;
    }

    if pos1 != pos2 {
        return l1 == l2 && op1 == op2 && operands_equivalent(o1, o2);
    }
    if !pos1 {
        return false;
    }

    if l1 == l2 {
        if operands_equivalent(o1, o2) && same_operand_ops_disjoint(op1, op2) {
            return true;
        }
        if op1 == ComparisonOperator::Equal
            && op2 == ComparisonOperator::Equal
            && literals_disjoint(o1, o2)
        {
            return true;
        }
        if let (Some(n1), Some(n2)) = (exact_numeric_literal(o1), exact_numeric_literal(o2)) {
            if numeric_intervals_disjoint((op1, n1), (op2, n2)) {
                return true;
            }
        }
    }

    // Swapped path-to-path comparisons (`a < b` vs `b <= a`, `a == b` vs `b != a`).
    if let (PredicateOperand::Path(p1_rhs), PredicateOperand::Path(p2_rhs)) = (o1, o2) {
        if l1 == p2_rhs && p1_rhs == l2 {
            return same_operand_ops_disjoint(op1, flip_operator(op2));
        }
    }

    false
}

fn same_operand_ops_disjoint(a: ComparisonOperator, b: ComparisonOperator) -> bool {
    use ComparisonOperator as Op;
    matches!(
        (a, b),
        (Op::Equal, Op::NotEqual | Op::LessThan | Op::GreaterThan)
            | (Op::NotEqual, Op::Equal)
            | (
                Op::LessThan,
                Op::Equal | Op::GreaterThan | Op::GreaterThanOrEqual
            )
            | (
                Op::GreaterThan,
                Op::Equal | Op::LessThan | Op::LessThanOrEqual
            )
            | (Op::LessThanOrEqual, Op::GreaterThan)
            | (Op::GreaterThanOrEqual, Op::LessThan)
    )
}

fn flip_operator(op: ComparisonOperator) -> ComparisonOperator {
    match op {
        ComparisonOperator::LessThan => ComparisonOperator::GreaterThan,
        ComparisonOperator::LessThanOrEqual => ComparisonOperator::GreaterThanOrEqual,
        ComparisonOperator::GreaterThan => ComparisonOperator::LessThan,
        ComparisonOperator::GreaterThanOrEqual => ComparisonOperator::LessThanOrEqual,
        other => other,
    }
}

fn exact_numeric_literal(op: PredicateOperand<'_>) -> Option<f64> {
    match op {
        PredicateOperand::Integer(v) if v.unsigned_abs() <= MAX_SAFE_INT => Some(v as f64),
        PredicateOperand::Uint(v) => Some(v as f64),
        PredicateOperand::Float(v) if v.is_finite() => Some(v),
        _ => None,
    }
}

fn operands_equivalent(a: PredicateOperand<'_>, b: PredicateOperand<'_>) -> bool {
    match (a, b) {
        (PredicateOperand::Path(x), PredicateOperand::Path(y))
        | (PredicateOperand::String(x), PredicateOperand::String(y)) => x == y,
        (PredicateOperand::Bool(x), PredicateOperand::Bool(y)) => x == y,
        (PredicateOperand::Integer(x), PredicateOperand::Integer(y)) => x == y,
        (PredicateOperand::Uint(x), PredicateOperand::Uint(y)) => x == y,
        (PredicateOperand::Integer(i), PredicateOperand::Uint(u))
        | (PredicateOperand::Uint(u), PredicateOperand::Integer(i)) => {
            u64::try_from(i).is_ok_and(|iu| iu == u)
        }
        (PredicateOperand::Float(x), PredicateOperand::Float(y)) => {
            x.is_finite() && y.is_finite() && x == y
        }
        (PredicateOperand::Integer(i), PredicateOperand::Float(f))
        | (PredicateOperand::Float(f), PredicateOperand::Integer(i)) => {
            i.unsigned_abs() <= MAX_SAFE_INT && f.is_finite() && (i as f64) == f
        }
        (PredicateOperand::Uint(u), PredicateOperand::Float(f))
        | (PredicateOperand::Float(f), PredicateOperand::Uint(u)) => {
            u <= MAX_SAFE_INT && f.is_finite() && (u as f64) == f
        }
        _ => false,
    }
}

fn js_numeric_coercion(op: PredicateOperand<'_>) -> Option<JsNumeric> {
    match op {
        PredicateOperand::Bool(b) => Some(JsNumeric::Finite(if b { 1.0 } else { 0.0 })),
        PredicateOperand::Integer(v) => {
            if v.unsigned_abs() <= MAX_SAFE_INT {
                Some(JsNumeric::Finite(v as f64))
            } else {
                Some(JsNumeric::Ambiguous)
            }
        }
        PredicateOperand::Uint(v) => {
            if v <= MAX_SAFE_INT {
                Some(JsNumeric::Finite(v as f64))
            } else {
                Some(JsNumeric::Ambiguous)
            }
        }
        PredicateOperand::Float(v) => {
            if v.is_finite() && v.abs() <= MAX_SAFE_INT as f64 {
                Some(JsNumeric::Finite(v))
            } else {
                Some(JsNumeric::Ambiguous)
            }
        }
        PredicateOperand::String(s) => Some(js_string_to_numeric(s)),
        PredicateOperand::Path(_) | PredicateOperand::Invalid => None,
    }
}

/// Exact ECMAScript `StrWhiteSpaceChar` (`WhiteSpace | LineTerminator`,
/// ECMA-262 §7.1.4.1.1 / §12.2 / §12.3), including `U+FEFF` (`<ZWNBSP>`) and
/// all Unicode `Space_Separator` (`Zs`) code points.
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// Returns `true` iff `s` matches the finite decimal production of ECMAScript
/// `StrDecimalLiteral` (`[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?`).
fn is_js_decimal_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let has_int_digits = i > int_start;
    let mut has_frac_digits = false;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        has_frac_digits = i > frac_start;
    }
    if !has_int_digits && !has_frac_digits {
        return false;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == bytes.len()
}

fn js_string_to_numeric(s: &str) -> JsNumeric {
    let trimmed = s.trim_matches(is_js_whitespace);
    if trimmed.is_empty() {
        return JsNumeric::Finite(0.0);
    }
    let unsigned = trimmed
        .strip_prefix('+')
        .or_else(|| trimmed.strip_prefix('-'))
        .unwrap_or(trimmed);
    if unsigned.eq_ignore_ascii_case("infinity") || unsigned.eq_ignore_ascii_case("inf") {
        return JsNumeric::Ambiguous;
    }
    if unsigned.len() >= 2
        && unsigned.as_bytes()[0] == b'0'
        && matches!(
            unsigned.as_bytes()[1],
            b'x' | b'X' | b'b' | b'B' | b'o' | b'O'
        )
    {
        return JsNumeric::Ambiguous;
    }
    if is_js_decimal_literal(trimmed) {
        return match trimmed.parse::<f64>() {
            Ok(v) if v.is_finite() && v.abs() <= MAX_SAFE_INT as f64 => JsNumeric::Finite(v),
            _ => JsNumeric::Ambiguous,
        };
    }
    // Only prove `ToNumber(s) === NaN` (and `StringToBigInt(s) === undefined`)
    // when every remaining character is a positively known non-whitespace
    // printable/alphabetic character; any control, format, or unrecognized
    // Unicode character stays `Ambiguous` so coercive conversions are never
    // wrongly assumed disjoint.
    if trimmed
        .chars()
        .all(|c| c.is_ascii_graphic() || c == ' ' || c.is_alphabetic())
    {
        JsNumeric::Nan
    } else {
        JsNumeric::Ambiguous
    }
}

/// Returns `true` iff no JSON/JS value `left` can satisfy `left == a && left == b`
/// under either Rust strict JSON equality or JS abstract `==` equality.
fn literals_disjoint(a: PredicateOperand<'_>, b: PredicateOperand<'_>) -> bool {
    let (Some(na), Some(nb)) = (js_numeric_coercion(a), js_numeric_coercion(b)) else {
        return false;
    };
    if let (PredicateOperand::String(sa), PredicateOperand::String(sb)) = (a, b) {
        if sa == sb {
            return false;
        }
    }
    match (na, nb) {
        (JsNumeric::Nan, _) | (_, JsNumeric::Nan) => true,
        (JsNumeric::Finite(x), JsNumeric::Finite(y)) => x != y,
        _ => false,
    }
}

fn numeric_bound(op: ComparisonOperator, c: f64) -> Option<(f64, bool, f64, bool)> {
    match op {
        ComparisonOperator::Equal => Some((c, true, c, true)),
        ComparisonOperator::LessThan => Some((f64::NEG_INFINITY, false, c, false)),
        ComparisonOperator::LessThanOrEqual => Some((f64::NEG_INFINITY, false, c, true)),
        ComparisonOperator::GreaterThan => Some((c, false, f64::INFINITY, false)),
        ComparisonOperator::GreaterThanOrEqual => Some((c, true, f64::INFINITY, false)),
        ComparisonOperator::NotEqual | ComparisonOperator::Unspecified => None,
    }
}

fn numeric_intervals_disjoint(a: (ComparisonOperator, f64), b: (ComparisonOperator, f64)) -> bool {
    let (Some((lo1, lo1_in, hi1, hi1_in)), Some((lo2, lo2_in, hi2, hi2_in))) =
        (numeric_bound(a.0, a.1), numeric_bound(b.0, b.1))
    else {
        return false;
    };
    hi1 < lo2
        || (hi1 == lo2 && !(hi1_in && lo2_in))
        || hi2 < lo1
        || (hi2 == lo1 && !(hi2_in && lo1_in))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negated_ordered_comparisons_preserve_js_nan_soundness() {
        let lt = ConditionExpr::predicate("row.n", ComparisonOperator::LessThan, "5");
        let ge = ConditionExpr::predicate("row.n", ComparisonOperator::GreaterThanOrEqual, "5");
        let not_lt = ConditionExpr::negated(lt.clone());
        let not_ge = ConditionExpr::negated(ge.clone());

        // `P` vs `!P` is always mutually exclusive, even on NaN/undefined.
        assert!(branches_are_mutually_exclusive(&[
            Some(lt.clone()),
            Some(not_lt.clone())
        ]));
        // `row.n < 5` vs `row.n >= 5` is mutually exclusive (NaN makes both false).
        assert!(branches_are_mutually_exclusive(&[
            Some(lt),
            Some(ge.clone())
        ]));
        // `!(row.n < 5)` vs `!(row.n >= 5)` is NOT mutually exclusive in JS (undefined/NaN makes BOTH true).
        assert!(!branches_are_mutually_exclusive(&[
            Some(not_lt),
            Some(not_ge)
        ]));
        // `!(a && b)` vs `a && b` via De Morgan expansion.
        let both = ConditionExpr::compound(
            ConditionExpr::identifier("row.a"),
            LogicalOperator::And,
            ConditionExpr::identifier("row.b"),
        );
        let not_both = ConditionExpr::negated(both.clone());
        assert!(branches_are_mutually_exclusive(&[
            Some(both),
            Some(not_both)
        ]));
        // Large integers beyond Number.MAX_SAFE_INTEGER (2^53 - 1) are conservatively NOT treated as disjoint.
        let big1 =
            ConditionExpr::predicate("row.id", ComparisonOperator::Equal, "9007199254740992");
        let big2 =
            ConditionExpr::predicate("row.id", ComparisonOperator::Equal, "9007199254740993");
        assert!(!branches_are_mutually_exclusive(&[Some(big1), Some(big2)]));

        // u64 literals > i64::MAX: `==` vs `!=` on identical literal is mutually exclusive,
        // ordered intervals remain disjoint under f64 ordering, and distinct literals that
        // round to the same f64 stay conservatively rejected due to browser Number rounding.
        let u64_eq =
            ConditionExpr::predicate("row.id", ComparisonOperator::Equal, "18446744073709551615");
        let u64_ne = ConditionExpr::predicate(
            "row.id",
            ComparisonOperator::NotEqual,
            "18446744073709551615",
        );
        let u64_other =
            ConditionExpr::predicate("row.id", ComparisonOperator::Equal, "18446744073709551614");
        let u64_gt = ConditionExpr::predicate(
            "row.n",
            ComparisonOperator::GreaterThan,
            "9999999999999999999",
        );
        let zero_le = ConditionExpr::predicate("row.n", ComparisonOperator::LessThanOrEqual, "0");
        assert!(branches_are_mutually_exclusive(&[
            Some(u64_eq.clone()),
            Some(u64_ne)
        ]));
        assert!(branches_are_mutually_exclusive(&[
            Some(u64_gt),
            Some(zero_le)
        ]));
        assert!(!branches_are_mutually_exclusive(&[
            Some(u64_eq),
            Some(u64_other)
        ]));
    }

    #[test]
    fn js_whitespace_and_coercive_string_literals_are_never_wrongly_proved_disjoint() {
        // U+FEFF (BOM / ZWNBSP) converts to 0 in JS `ToNumber`, so `0 == "\uFEFF"` and `0 == "0"` are both true.
        let bom_only =
            ConditionExpr::predicate("row.code", ComparisonOperator::Equal, "'\u{FEFF}'");
        let zero_str = ConditionExpr::predicate("row.code", ComparisonOperator::Equal, "'0'");
        let zero_num = ConditionExpr::predicate("row.code", ComparisonOperator::Equal, "0");
        let false_lit = ConditionExpr::predicate("row.code", ComparisonOperator::Equal, "false");
        assert!(!branches_are_mutually_exclusive(&[
            Some(bom_only.clone()),
            Some(zero_str)
        ]));
        assert!(!branches_are_mutually_exclusive(&[
            Some(bom_only.clone()),
            Some(zero_num)
        ]));
        assert!(!branches_are_mutually_exclusive(&[
            Some(bom_only),
            Some(false_lit)
        ]));

        // Leading/trailing U+FEFF around a digit converts to that number (`1 == "\uFEFF1"`).
        let bom_one =
            ConditionExpr::predicate("row.code", ComparisonOperator::Equal, "'\u{FEFF}1'");
        let one_str = ConditionExpr::predicate("row.code", ComparisonOperator::Equal, "'1'");
        assert!(!branches_are_mutually_exclusive(&[
            Some(bom_one),
            Some(one_str)
        ]));

        // Non-JS control/format characters (U+0085 NEL, U+180E, U+200B) stay conservative (`Ambiguous`).
        for tricky in ["'\u{0085}'", "'\u{180E}'", "'\u{200B}'", "'a\u{FEFF}b'"] {
            let expr = ConditionExpr::predicate("row.code", ComparisonOperator::Equal, tricky);
            let other = ConditionExpr::predicate("row.code", ComparisonOperator::Equal, "'0'");
            assert!(
                !branches_are_mutually_exclusive(&[Some(expr), Some(other)]),
                "expected {tricky:?} vs '0' to stay conservatively rejected"
            );
        }

        // Ordinary distinct non-numeric strings (including spaces and non-ASCII letters) remain provably disjoint.
        let in_progress =
            ConditionExpr::predicate("row.status", ComparisonOperator::Equal, "'In Progress'");
        let done = ConditionExpr::predicate("row.status", ComparisonOperator::Equal, "'Done'");
        assert!(branches_are_mutually_exclusive(&[
            Some(in_progress),
            Some(done)
        ]));

        let accented_a =
            ConditionExpr::predicate("row.kind", ComparisonOperator::Equal, "'héader'");
        let accented_b =
            ConditionExpr::predicate("row.kind", ComparisonOperator::Equal, "'fóoter'");
        assert!(branches_are_mutually_exclusive(&[
            Some(accented_a),
            Some(accented_b)
        ]));
    }
}
