// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::emit_js_string;
use super::reactive_plan::PathTable;
use std::fmt::Write as _;
use webui_protocol::{condition_expr::Expr, ConditionExpr, LogicalOperator, PredicateOperand};

const PATH_OPERAND: i32 = 8;
const CONSTANT: i32 = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    False,
    True,
    Test(usize),
}

impl std::fmt::Display for Target {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::False => out.write_str("-1"),
            Self::True => out.write_str("-2"),
            Self::Test(index) => index.fmt(out),
        }
    }
}

enum Operand<'a> {
    Path(usize),
    Literal(&'a str),
    Integer(i64),
    Uint(u64),
    Number(f64),
    Bool(bool),
}

struct Test<'a> {
    op: i32,
    left: usize,
    right: Operand<'a>,
    yes: Target,
    no: Target,
}

enum Pending<'a> {
    Test(Option<&'a ConditionExpr>, Target, Target),
    Left(Option<&'a ConditionExpr>, bool, Target, Target),
}

pub(super) fn simple_identifier(condition: &ConditionExpr) -> Option<(&str, bool)> {
    let (expr, yes, _) = strip_negation(Some(condition), Target::True, Target::False);
    if let Some(Expr::Identifier(id)) = expr {
        if boolean_literal(&id.value).is_none() {
            return Some((id.value.as_str(), yes != Target::True));
        }
    }
    None
}

pub(super) fn emit(condition: &ConditionExpr, paths_table: &mut PathTable, out: &mut String) {
    let (expr, yes, _) = strip_negation(Some(condition), Target::True, Target::False);
    if let Some(Expr::Identifier(id)) = expr {
        if boolean_literal(&id.value).is_none() {
            let idx = paths_table.intern(&id.value);
            let _ = write!(
                out,
                "[[{}],[{idx}]]",
                if yes == Target::True { 0 } else { 1 }
            );
            return;
        }
    }
    let mut paths = Vec::with_capacity(2);
    let mut tests = Vec::with_capacity(1);
    let mut pending = vec![Pending::Test(Some(condition), Target::True, Target::False)];
    let mut entry = Target::False;
    while let Some(item) = pending.pop() {
        let (expr, yes, no) = match item {
            Pending::Test(expr, yes, no) => (expr, yes, no),
            Pending::Left(expr, and, yes, no) => {
                if and {
                    (expr, entry, no)
                } else {
                    (expr, yes, entry)
                }
            }
        };
        let (expr, yes, no) = strip_negation(expr, yes, no);
        match expr {
            Some(Expr::Compound(compound)) => {
                pending.push(Pending::Left(
                    compound.left.as_deref(),
                    compound.op == LogicalOperator::And as i32,
                    yes,
                    no,
                ));
                pending.push(Pending::Test(compound.right.as_deref(), yes, no));
            }
            leaf => {
                let (op, left, right) = compile_leaf(leaf, &mut paths);
                // Every target is already emitted or a terminal, so the browser
                // can walk this plan without a stack or a cycle.
                entry = Target::Test(tests.len());
                tests.push(Test {
                    op,
                    left,
                    right,
                    yes,
                    no,
                });
            }
        }
    }

    out.push_str("[[");
    for (index, test) in tests.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(out, "{},{},", test.op, test.left);
        match test.right {
            Operand::Path(slot) => {
                let _ = write!(out, "{slot}");
            }
            Operand::Literal(text) => emit_js_string(text, out),
            Operand::Integer(number) => {
                let _ = write!(out, "{number}");
            }
            Operand::Uint(number) => {
                let _ = write!(out, "{number}");
            }
            Operand::Number(number) => {
                let _ = write!(out, "{number}");
            }
            Operand::Bool(value) => out.push_str(if value { "true" } else { "false" }),
        }
        if tests.len() != 1 || test.yes != Target::True {
            let _ = write!(out, ",{},{}", test.yes, test.no);
        }
    }
    out.push_str("],[");
    for (index, path) in paths.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let idx = paths_table.intern(path);
        let _ = write!(out, "{idx}");
    }
    out.push_str("]]");
}

/// Visit condition dependencies in hydration-root order, stopping if the callback returns false.
pub(super) fn visit_paths<'a>(
    condition: &'a ConditionExpr,
    mut visit: impl FnMut(&'a str) -> bool,
) -> bool {
    visit_read_paths(condition, |path, _| visit(path))
}

pub(super) fn visit_read_paths<'a>(
    condition: &'a ConditionExpr,
    mut visit: impl FnMut(&'a str, bool) -> bool,
) -> bool {
    let mut pending = Vec::new();
    let mut next = Some(condition);
    while let Some(current) = next.or_else(|| pending.pop()) {
        next = None;
        match &current.expr {
            Some(Expr::Identifier(id)) if boolean_literal(&id.value).is_none() => {
                if !visit(&id.value, true) {
                    return false;
                }
            }
            Some(Expr::Predicate(predicate)) => {
                if !visit(&predicate.left, false) {
                    return false;
                }
                if let PredicateOperand::Path(path) = PredicateOperand::classify(&predicate.right) {
                    if !visit(path, false) {
                        return false;
                    }
                }
            }
            Some(Expr::Not(not)) => next = not.condition.as_deref(),
            Some(Expr::Compound(compound)) => {
                // Keep the compiler's existing right-before-left dependency order.
                pending.extend(compound.left.as_deref());
                next = compound.right.as_deref();
            }
            _ => {}
        }
    }
    true
}

fn boolean_literal(identifier: &str) -> Option<bool> {
    match identifier {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn strip_negation(
    mut condition: Option<&ConditionExpr>,
    mut yes: Target,
    mut no: Target,
) -> (Option<&Expr>, Target, Target) {
    loop {
        match condition.and_then(|expr| expr.expr.as_ref()) {
            Some(Expr::Not(not)) => {
                std::mem::swap(&mut yes, &mut no);
                condition = not.condition.as_deref();
            }
            expr => return (expr, yes, no),
        }
    }
}

fn compile_leaf<'a>(expr: Option<&'a Expr>, paths: &mut Vec<&'a str>) -> (i32, usize, Operand<'a>) {
    match expr {
        Some(Expr::Identifier(id)) => match boolean_literal(&id.value) {
            Some(value) => (CONSTANT, 0, Operand::Bool(value)),
            None => (0, slot(paths, &id.value), Operand::Bool(false)),
        },
        Some(Expr::Predicate(predicate)) => {
            let left = slot(paths, &predicate.left);
            let (flag, right) = match PredicateOperand::classify(&predicate.right) {
                PredicateOperand::Path(path) => (PATH_OPERAND, Operand::Path(slot(paths, path))),
                PredicateOperand::String(text) => (0, Operand::Literal(text)),
                PredicateOperand::Bool(value) => (0, Operand::Bool(value)),
                PredicateOperand::Integer(value) => (0, Operand::Integer(value)),
                PredicateOperand::Uint(value) => (0, Operand::Uint(value)),
                PredicateOperand::Float(value) if value.is_finite() => (0, Operand::Number(value)),
                _ => return (CONSTANT, 0, Operand::Bool(false)),
            };
            (predicate.operator | flag, left, right)
        }
        _ => (CONSTANT, 0, Operand::Bool(false)),
    }
}

fn slot<'a>(paths: &mut Vec<&'a str>, path: &'a str) -> usize {
    if let Some(index) = paths.iter().position(|existing| *existing == path) {
        return index;
    }
    let index = paths.len();
    paths.push(path);
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_protocol::ComparisonOperator;

    #[test]
    fn predicates_distinguish_numeric_and_quoted_literals_from_paths() {
        for (right, expected_plan, expected_table) in [
            ("010", r#"[[3,0,10],[0]]"#, r#","p":["count"]"#),
            (
                "18446744073709551615",
                r#"[[3,0,18446744073709551615],[0]]"#,
                r#","p":["count"]"#,
            ),
            (
                "00018446744073709551615",
                r#"[[3,0,18446744073709551615],[0]]"#,
                r#","p":["count"]"#,
            ),
            ("1e2", r#"[[3,0,100],[0]]"#, r#","p":["count"]"#),
            ("'010'", r#"[[3,0,"010"],[0]]"#, r#","p":["count"]"#),
            ("+1", r#"[[11,0,1],[0,1]]"#, r#","p":["count","+1"]"#),
            (".5", r#"[[11,0,1],[0,1]]"#, r#","p":["count",["","5"]]"#),
            (
                "limits.count",
                r#"[[11,0,1],[0,1]]"#,
                r#","p":["count",["limits","count"]]"#,
            ),
        ] {
            let mut table = PathTable::default();
            let mut out = String::new();
            emit(
                &ConditionExpr::predicate("count", ComparisonOperator::Equal, right),
                &mut table,
                &mut out,
            );
            assert_eq!(out, expected_plan);
            let mut p = String::new();
            table.emit(&mut p);
            assert_eq!(p, expected_table);
        }
    }

    #[test]
    fn negation_swaps_terminal_targets_in_single_and_nested_tests() {
        use ConditionExpr as C;
        for (condition, expected_plan, expected_table) in [
            (
                C::negated(C::predicate("count", ComparisonOperator::Equal, "100")),
                r#"[[3,0,100,-1,-2],[0]]"#,
                r#","p":["count"]"#,
            ),
            (
                C::negated(C::identifier("false")),
                r#"[[7,0,false,-1,-2],[]]"#,
                "",
            ),
            (
                C::negated(C::compound(
                    C::identifier("visible"),
                    LogicalOperator::Or,
                    C::compound(
                        C::identifier("enabled"),
                        LogicalOperator::Or,
                        C::negated(C::identifier("ready")),
                    ),
                )),
                r#"[[0,0,false,-2,-1,0,1,false,-1,0,0,2,false,-1,1],[0,1,2]]"#,
                r#","p":["ready","enabled","visible"]"#,
            ),
        ] {
            let mut table = PathTable::default();
            let mut out = String::new();
            emit(&condition, &mut table, &mut out);
            assert_eq!(out, expected_plan);
            let mut p = String::new();
            table.emit(&mut p);
            assert_eq!(p, expected_table);
        }
    }
}
