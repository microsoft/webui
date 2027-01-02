// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use proptest::prelude::*;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use webui_expressions::{
    evaluate, evaluate_bytecode_with_state_resolver, evaluate_state, ExpressionError,
};
use webui_protocol::{
    condition_expr, CompactProtocol, ComparisonOperator, CompoundCondition, CondId, ConditionExpr,
    FragmentList, IdentifierCondition, LogicalOperator, NotCondition, Predicate, PredicateOperand,
    WebUIFragment, WebUIProtocol,
};
use webui_state::{find_state_by_dotted_path, JsonTapeBuf, StateRef};

fn eval_via_bytecode(expr: &ConditionExpr, state: &Value) -> webui_expressions::Result<bool> {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::if_cond(expr.clone(), "then")],
            contains_boundary: false,
        },
    );
    fragments.insert("then".to_string(), FragmentList::default());
    let compact = CompactProtocol::from_ir(&WebUIProtocol::new(fragments))
        .expect("lower condition to WUP2 bytecode");
    let bytecode = compact
        .body
        .cond_slice(CondId(0))
        .expect("compiled cond bytecode");
    evaluate_bytecode_with_state_resolver(bytecode, &compact.body.strings, |path| {
        find_state_by_dotted_path(path, state)
    })
}

const KEYS: &[&str] = &["a", "b", "c", "str_num", "emoji", "arr", "obj", "missing"];

fn arb_path() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(KEYS).prop_map(str::to_string),
        Just("emoji.length".to_string()),
        Just("arr.length".to_string()),
        Just("obj.nested".to_string()),
    ]
}

fn arb_right_operand() -> impl Strategy<Value = String> {
    prop_oneof![
        arb_path(),
        Just("0".to_string()),
        Just("1".to_string()),
        Just("-5".to_string()),
        Just("3.5".to_string()),
        Just("9223372036854775807".to_string()),
        Just("9223372036854775808".to_string()),
        Just("9223372036854775809".to_string()),
        Just("18446744073709551615".to_string()),
        Just("18446744073709551616.0".to_string()),
        Just("-9223372036854775808".to_string()),
        Just("true".to_string()),
        Just("false".to_string()),
        Just("'hello'".to_string()),
        Just("'42'".to_string()),
        Just("''".to_string()),
    ]
}

fn arb_comp_op() -> impl Strategy<Value = ComparisonOperator> {
    prop_oneof![
        Just(ComparisonOperator::Equal),
        Just(ComparisonOperator::NotEqual),
        Just(ComparisonOperator::GreaterThan),
        Just(ComparisonOperator::LessThan),
        Just(ComparisonOperator::GreaterThanOrEqual),
        Just(ComparisonOperator::LessThanOrEqual),
    ]
}

fn arb_atomic_expr() -> impl Strategy<Value = ConditionExpr> {
    prop_oneof![
        Just(ConditionExpr {
            expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                value: "true".to_string(),
            })),
        }),
        Just(ConditionExpr {
            expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                value: "false".to_string(),
            })),
        }),
        arb_path().prop_map(|value| ConditionExpr {
            expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                value
            })),
        }),
        (arb_path(), arb_comp_op(), arb_right_operand()).prop_map(|(left, op, right)| {
            ConditionExpr {
                expr: Some(condition_expr::Expr::Predicate(Box::new(Predicate {
                    left,
                    operator: op as i32,
                    right,
                }))),
            }
        }),
    ]
}

fn arb_expr_with_op(op: LogicalOperator, max_terms: usize) -> impl Strategy<Value = ConditionExpr> {
    prop::collection::vec((any::<bool>(), arb_atomic_expr()), 1..=max_terms).prop_map(
        move |terms| {
            let mut iter = terms.into_iter().map(|(neg, e)| {
                if neg {
                    ConditionExpr {
                        expr: Some(condition_expr::Expr::Not(Box::new(NotCondition {
                            condition: Some(Box::new(e)),
                        }))),
                    }
                } else {
                    e
                }
            });
            let first = match iter.next() {
                Some(e) => e,
                None => ConditionExpr {
                    expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                        value: "false".to_string(),
                    })),
                },
            };
            iter.fold(first, |acc, next| ConditionExpr {
                expr: Some(condition_expr::Expr::Compound(Box::new(
                    CompoundCondition {
                        left: Some(Box::new(acc)),
                        op: op as i32,
                        right: Some(Box::new(next)),
                    },
                ))),
            })
        },
    )
}

fn arb_scalar() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-20i64..=50i64).prop_map(|n| json!(n)),
        Just(json!(i64::MIN)),
        Just(json!(i64::MAX)),
        Just(json!(9_223_372_036_854_775_808_u64)),
        Just(json!(9_223_372_036_854_775_809_u64)),
        Just(json!(u64::MAX)),
        Just(json!(18_446_744_073_709_551_616.0_f64)),
        Just(json!(3.5)),
        Just(json!("")),
        Just(json!("hello")),
        Just(json!("42")),
        Just(json!("-5.5")),
        Just(json!("not-a-number")),
    ]
}

fn arb_state() -> impl Strategy<Value = Value> {
    (
        arb_scalar(),
        arb_scalar(),
        arb_scalar(),
        prop_oneof![Just("42"), Just("-3.5"), Just("abc"), Just("0")],
        prop_oneof![Just(""), Just("abc"), Just("A\u{1F642}"), Just("é€")],
        prop::collection::vec(0i32..5, 0..4),
        any::<bool>(),
    )
        .prop_map(|(a, b, c, str_num, emoji, arr, has_nested)| {
            let mut root = Map::new();
            root.insert("a".to_string(), a);
            root.insert("b".to_string(), b);
            root.insert("c".to_string(), c);
            root.insert("str_num".to_string(), json!(str_num));
            root.insert("emoji".to_string(), json!(emoji));
            root.insert("arr".to_string(), json!(arr));
            let mut obj = Map::new();
            if has_nested {
                obj.insert("nested".to_string(), json!(1));
            }
            root.insert("obj".to_string(), Value::Object(obj));
            Value::Object(root)
        })
}

/// Simple recursive reference oracle defining WebUI expression semantics.
fn reference_eval(expr: &ConditionExpr, state: &Value) -> Result<bool, &'static str> {
    fn count_ops(e: &ConditionExpr, last: &mut Option<i32>, mixed: &mut bool) -> usize {
        match e.expr.as_ref() {
            Some(condition_expr::Expr::Compound(c)) => {
                if let Some(prev) = *last {
                    if prev != c.op {
                        *mixed = true;
                    }
                } else {
                    *last = Some(c.op);
                }
                let l = c.left.as_deref().map_or(0, |n| count_ops(n, last, mixed));
                let r = c.right.as_deref().map_or(0, |n| count_ops(n, last, mixed));
                1 + l + r
            }
            Some(condition_expr::Expr::Not(n)) => n
                .condition
                .as_deref()
                .map_or(0, |inner| count_ops(inner, last, mixed)),
            _ => 0,
        }
    }

    let mut last = None;
    let mut mixed = false;
    let ops = count_ops(expr, &mut last, &mut mixed);
    if ops > 5 {
        return Err("too_many_ops");
    }
    if mixed {
        return Err("mixed_ops");
    }

    fn eval_node(e: &ConditionExpr, state: &Value) -> Result<bool, &'static str> {
        match e.expr.as_ref() {
            Some(condition_expr::Expr::Identifier(id)) => {
                if id.value == "true" {
                    Ok(true)
                } else if id.value == "false" {
                    Ok(false)
                } else {
                    Ok(
                        find_state_by_dotted_path(&id.value, state)
                            .is_some_and(StateRef::is_truthy),
                    )
                }
            }
            Some(condition_expr::Expr::Not(n)) => {
                let inner = n.condition.as_deref().ok_or("eval")?;
                Ok(!eval_node(inner, state)?)
            }
            Some(condition_expr::Expr::Compound(c)) => {
                let l = eval_node(c.left.as_deref().ok_or("eval")?, state)?;
                match LogicalOperator::try_from(c.op) {
                    Ok(LogicalOperator::And) => {
                        if !l {
                            Ok(false)
                        } else {
                            eval_node(c.right.as_deref().ok_or("eval")?, state)
                        }
                    }
                    Ok(LogicalOperator::Or) => {
                        if l {
                            Ok(true)
                        } else {
                            eval_node(c.right.as_deref().ok_or("eval")?, state)
                        }
                    }
                    _ => Err("eval"),
                }
            }
            Some(condition_expr::Expr::Predicate(p)) => {
                let left = find_state_by_dotted_path(&p.left, state).ok_or("missing")?;
                let right = match PredicateOperand::classify(&p.right) {
                    PredicateOperand::Path(path) => {
                        find_state_by_dotted_path(path, state).ok_or("missing")?
                    }
                    PredicateOperand::String(s) => StateRef::str(s),
                    PredicateOperand::Bool(b) => StateRef::bool(b),
                    PredicateOperand::Integer(i) => StateRef::int(i),
                    PredicateOperand::Uint(u) => StateRef::uint(u),
                    PredicateOperand::Float(f) if f.is_finite() => StateRef::float(f),
                    _ => return Err("type"),
                };
                let to_num = |v: StateRef<'_>| -> Result<f64, &'static str> {
                    if let Some(f) = v.as_f64() {
                        Ok(f)
                    } else if let Some(s) = v.as_str() {
                        s.parse::<f64>().map_err(|_| "type")
                    } else if let Some(b) = v.as_bool() {
                        Ok(if b { 1.0 } else { 0.0 })
                    } else {
                        Err("type")
                    }
                };
                match ComparisonOperator::try_from(p.operator) {
                    Ok(ComparisonOperator::Equal) => Ok(left.json_equals(right)),
                    Ok(ComparisonOperator::NotEqual) => Ok(!left.json_equals(right)),
                    Ok(ComparisonOperator::GreaterThan) => Ok(to_num(left)? > to_num(right)?),
                    Ok(ComparisonOperator::LessThan) => Ok(to_num(left)? < to_num(right)?),
                    Ok(ComparisonOperator::GreaterThanOrEqual) => {
                        Ok(to_num(left)? >= to_num(right)?)
                    }
                    Ok(ComparisonOperator::LessThanOrEqual) => Ok(to_num(left)? <= to_num(right)?),
                    _ => Err("eval"),
                }
            }
            None => Err("eval"),
        }
    }

    eval_node(expr, state)
}

proptest! {
    #[test]
    fn evaluator_matches_reference_and_json_tape(
        use_or in any::<bool>(),
        state in arb_state(),
        and_expr in arb_expr_with_op(LogicalOperator::And, 6),
        or_expr in arb_expr_with_op(LogicalOperator::Or, 6),
    ) {
        let expr = if use_or { or_expr } else { and_expr };
        let expected = reference_eval(&expr, &state);
        let actual_val = evaluate(&expr, &state);

        let raw = match serde_json::to_string(&state) {
            Ok(s) => s,
            Err(err) => return Err(TestCaseError::fail(format!("json serialize failed: {err}"))),
        };
        let mut buf = JsonTapeBuf::new();
        let tape = match buf.parse(&raw) {
            Ok(t) => t,
            Err(err) => return Err(TestCaseError::fail(format!("tape parse failed: {err}"))),
        };
        let actual_tape = evaluate_state(&expr, &tape);
        let actual_bytecode = eval_via_bytecode(&expr, &state);

        // Value, JsonTape, and WUP2 condition bytecode must produce identical results.
        prop_assert_eq!(actual_val.as_ref().ok(), actual_tape.as_ref().ok());
        prop_assert_eq!(actual_val.is_err(), actual_tape.is_err());
        prop_assert_eq!(actual_val.as_ref().ok(), actual_bytecode.as_ref().ok());
        prop_assert_eq!(actual_val.is_err(), actual_bytecode.is_err());

        match (expected, actual_val) {
            (Ok(e), Ok(a)) => prop_assert_eq!(a, e),
            (Err("too_many_ops"), Err(ExpressionError::TooManyOperators(_))) => {}
            (Err("mixed_ops"), Err(ExpressionError::MixedOperators)) => {}
            (Err("missing"), Err(ExpressionError::MissingValue(_))) => {}
            (Err("type"), Err(ExpressionError::TypeError(_))) => {}
            (exp, act) => {
                return Err(TestCaseError::fail(format!(
                    "oracle mismatch: expected={exp:?}, actual={act:?}, expr={expr:?}, state={state}"
                )));
            }
        }
    }

    #[test]
    fn mixed_and_or_operators_are_always_rejected(
        a in arb_atomic_expr(),
        b in arb_atomic_expr(),
        c in arb_atomic_expr(),
        state in arb_state(),
    ) {
        let mixed = ConditionExpr {
            expr: Some(condition_expr::Expr::Compound(Box::new(CompoundCondition {
                left: Some(Box::new(ConditionExpr {
                    expr: Some(condition_expr::Expr::Compound(Box::new(CompoundCondition {
                        left: Some(Box::new(a)),
                        op: LogicalOperator::And as i32,
                        right: Some(Box::new(b)),
                    }))),
                })),
                op: LogicalOperator::Or as i32,
                right: Some(Box::new(c)),
            }))),
        };
        prop_assert!(matches!(evaluate(&mixed, &state), Err(ExpressionError::MixedOperators)));
        prop_assert!(matches!(
            eval_via_bytecode(&mixed, &state),
            Err(ExpressionError::MixedOperators)
        ));
    }

    #[test]
    fn more_than_five_logical_operators_are_always_rejected(
        expr in arb_expr_with_op(LogicalOperator::And, 8),
        state in arb_state(),
    ) {
        let res = evaluate(&expr, &state);
        let bc_res = eval_via_bytecode(&expr, &state);
        let mut count = 0usize;
        let mut cur = &expr;
        while let Some(condition_expr::Expr::Compound(c)) = cur.expr.as_ref() {
            count += 1;
            if let Some(left) = c.left.as_deref() {
                cur = left;
            } else {
                break;
            }
        }
        if count > 5 {
            prop_assert!(matches!(res, Err(ExpressionError::TooManyOperators(_))));
            prop_assert!(matches!(bc_res, Err(ExpressionError::TooManyOperators(_))));
        }
    }
}

#[test]
fn canary_exposed_edge_cases_precedence_non_finite_strings_and_malformed_nodes() {
    let id = |name: &str| ConditionExpr {
        expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
            value: name.to_string(),
        })),
    };
    let compound = |l: ConditionExpr, op: LogicalOperator, r: ConditionExpr| ConditionExpr {
        expr: Some(condition_expr::Expr::Compound(Box::new(
            CompoundCondition {
                left: Some(Box::new(l)),
                op: op as i32,
                right: Some(Box::new(r)),
            },
        ))),
    };

    // 1. When an expression has BOTH > 5 logical operators and mixed AND/OR,
    //    TooManyOperators(total_count) takes precedence over MixedOperators.
    let mut expr = id("a");
    for _ in 0..5 {
        expr = compound(expr, LogicalOperator::And, id("a"));
    }
    expr = compound(expr, LogicalOperator::Or, id("a"));
    assert!(matches!(
        evaluate(&expr, &json!({ "a": true })),
        Err(ExpressionError::TooManyOperators(6))
    ));

    // 2. Malformed compiler IR nodes map to ExpressionError::Evaluation.
    assert!(matches!(
        evaluate(&ConditionExpr { expr: None }, &json!({})),
        Err(ExpressionError::Evaluation(_))
    ));
    let unspec_pred = ConditionExpr {
        expr: Some(condition_expr::Expr::Predicate(Box::new(Predicate {
            left: "a".to_string(),
            operator: ComparisonOperator::Unspecified as i32,
            right: "1".to_string(),
        }))),
    };
    assert!(matches!(
        evaluate(&unspec_pred, &json!({ "a": 1 })),
        Err(ExpressionError::Evaluation(_))
    ));

    // 3. Rust `f64::from_str` accepts "inf" and "NaN" in string ordering comparisons.
    let gt_pred = ConditionExpr {
        expr: Some(condition_expr::Expr::Predicate(Box::new(Predicate {
            left: "s".to_string(),
            operator: ComparisonOperator::GreaterThan as i32,
            right: "100".to_string(),
        }))),
    };
    assert_eq!(evaluate(&gt_pred, &json!({ "s": "inf" })).ok(), Some(true));
    assert_eq!(evaluate(&gt_pred, &json!({ "s": "NaN" })).ok(), Some(false));
}
