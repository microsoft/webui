// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! WebUI expression evaluation module.
//!
//! This module handles the evaluation of condition expressions in WebUI templates.

#[cfg(all(feature = "compiler-ir", feature = "serde-json"))]
use std::borrow::Cow;
use std::fmt;

#[cfg(all(feature = "compiler-ir", feature = "serde-json"))]
use serde_json::Value;
use webui_protocol::compact::cond_bytecode::{
    COND_OP_AND_SKIP, COND_OP_ERR_INVALID, COND_OP_ERR_MIXED, COND_OP_ERR_TOO_MANY, COND_OP_IDENT,
    COND_OP_LIT_FALSE, COND_OP_LIT_TRUE, COND_OP_NOT, COND_OP_OR_SKIP, COND_OP_PRED_EQ,
    COND_OP_PRED_GE, COND_OP_PRED_GT, COND_OP_PRED_LE, COND_OP_PRED_LT, COND_OP_PRED_NE,
};
#[cfg(feature = "compiler-ir")]
use webui_protocol::{
    condition_expr, CompoundCondition, ConditionExpr, LogicalOperator, Predicate,
};
use webui_protocol::{ComparisonOperator, PredicateOperand, StrId, StringPool};
use webui_state::StateRef;
#[cfg(feature = "compiler-ir")]
use webui_state::{find_state_by_dotted_path, StateSource};

/// Error types for expression evaluation.
#[derive(Debug)]
pub enum ExpressionError {
    Evaluation(String),
    MissingValue(String),
    TypeError(String),
    MixedOperators,
    TooManyOperators(usize),
    Comparison(String),
}

impl fmt::Display for ExpressionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Evaluation(msg) => write!(f, "Evaluation error: {msg}"),
            Self::MissingValue(msg) => write!(f, "Missing value: {msg}"),
            Self::TypeError(msg) => write!(f, "Type error: {msg}"),
            Self::MixedOperators => {
                f.write_str("Mixed logical operators: Cannot mix AND and OR operators")
            }
            Self::TooManyOperators(count) => {
                write!(
                    f,
                    "Too many logical operators: Maximum of 5 allowed, found {count}"
                )
            }
            Self::Comparison(msg) => write!(f, "Value comparison error: {msg}"),
        }
    }
}

impl std::error::Error for ExpressionError {}

pub type Result<T> = std::result::Result<T, ExpressionError>;

/// Evaluate a condition expression with the given JSON state.
///
/// Missing identifier paths are falsy operands. Missing values used by
/// comparison predicates remain evaluation errors.
#[cfg(all(feature = "compiler-ir", feature = "serde-json"))]
pub fn evaluate(condition: &ConditionExpr, state: &Value) -> Result<bool> {
    evaluate_state(condition, state)
}

/// Evaluate a condition expression against any zero-copy [`StateSource`].
///
/// Missing identifier paths are falsy operands. Missing values used by
/// comparison predicates remain evaluation errors.
#[cfg(feature = "compiler-ir")]
pub fn evaluate_state<S: StateSource + ?Sized>(
    condition: &ConditionExpr,
    state: &S,
) -> Result<bool> {
    evaluate_with_state_resolver(condition, |path| find_state_by_dotted_path(path, state))
}

/// Evaluate a condition expression using a zero-copy [`StateRef`] resolver closure.
///
/// The `resolver` closure takes a dotted path (e.g., `"contact.name"`) and
/// returns a borrowed [`StateRef`]. This avoids cloning state trees and avoids
/// wrapping synthetic `.length` values in owned `serde_json::Value` allocations.
#[cfg(feature = "compiler-ir")]
pub fn evaluate_with_state_resolver<'a, F>(condition: &ConditionExpr, resolver: F) -> Result<bool>
where
    F: Fn(&str) -> Option<StateRef<'a>>,
{
    evaluate_with_impl(condition, &StateRefResolver(resolver))
}

/// Evaluate a compiled `WUP2` condition bytecode slice against a zero-copy
/// [`StateRef`] resolver closure using a single `bool` accumulator register
/// (zero heap allocations, zero recursion, exact short-circuiting).
#[cfg_attr(not(target_arch = "wasm32"), inline)]
pub fn evaluate_bytecode_with_state_resolver<'a, F>(
    tape: &[u8],
    strings: &StringPool,
    resolver: F,
) -> Result<bool>
where
    F: Fn(&str) -> Option<StateRef<'a>>,
{
    // Fast paths for the dominant 1-identifier and negated 1-identifier
    // conditions with 1-byte varint string IDs (covers >90% of template <if>
    // and boolean-attribute checks without entering the general bytecode loop).
    // Omitted on `wasm32` (`opt-level = "z"`) to keep browser handler size compact.
    #[cfg(not(target_arch = "wasm32"))]
    match tape {
        [COND_OP_IDENT, id] if *id < 0x80 => {
            let path = strings.get(StrId(u32::from(*id)));
            return Ok(resolver(path).is_some_and(StateRef::is_truthy));
        }
        [COND_OP_IDENT, id, COND_OP_NOT] if *id < 0x80 => {
            let path = strings.get(StrId(u32::from(*id)));
            return Ok(!resolver(path).is_some_and(StateRef::is_truthy));
        }
        [COND_OP_LIT_TRUE] => return Ok(true),
        [COND_OP_LIT_FALSE] => return Ok(false),
        _ => {}
    }
    eval_bytecode_impl(tape, strings, &StateRefResolver(resolver))
}

#[inline]
fn read_cond_varint(tape: &[u8], pc: &mut usize) -> Result<u32> {
    let &first = tape.get(*pc).ok_or_else(malformed_bytecode_error)?;
    *pc += 1;
    if first < 0x80 {
        return Ok(u32::from(first));
    }
    let mut val = u32::from(first & 0x7f);
    let mut shift = 7u32;
    loop {
        let &b = tape.get(*pc).ok_or_else(malformed_bytecode_error)?;
        *pc += 1;
        if shift == 28 && b > 0x0f {
            return Err(malformed_bytecode_error());
        }
        val |= u32::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Ok(val);
        }
        shift += 7;
    }
}

#[cold]
#[inline(never)]
fn malformed_bytecode_error() -> ExpressionError {
    ExpressionError::Evaluation("Invalid condition bytecode".to_string())
}

#[cfg_attr(not(target_arch = "wasm32"), inline(never))]
fn eval_bytecode_impl<R: ValueResolver>(
    tape: &[u8],
    strings: &StringPool,
    resolver: &R,
) -> Result<bool> {
    if tape.is_empty() {
        return Err(ExpressionError::Evaluation(
            "Empty condition expression".to_string(),
        ));
    }
    let mut acc = false;
    let mut pc = 0usize;
    while pc < tape.len() {
        let op = tape[pc];
        pc += 1;
        match op {
            COND_OP_LIT_TRUE => acc = true,
            COND_OP_LIT_FALSE => acc = false,
            COND_OP_IDENT => {
                let id = StrId(read_cond_varint(tape, &mut pc)?);
                let path = strings.get(id);
                acc = resolver.with_value(path, |val| val.is_some_and(StateRef::is_truthy));
            }
            COND_OP_PRED_GT..=COND_OP_PRED_LE => {
                let left_id = StrId(read_cond_varint(tape, &mut pc)?);
                let right_id = StrId(read_cond_varint(tape, &mut pc)?);
                let cmp = match op {
                    COND_OP_PRED_GT => ComparisonOperator::GreaterThan,
                    COND_OP_PRED_LT => ComparisonOperator::LessThan,
                    COND_OP_PRED_EQ => ComparisonOperator::Equal,
                    COND_OP_PRED_NE => ComparisonOperator::NotEqual,
                    COND_OP_PRED_GE => ComparisonOperator::GreaterThanOrEqual,
                    _ => ComparisonOperator::LessThanOrEqual,
                };
                acc = eval_predicate_strs(
                    strings.get(left_id),
                    cmp,
                    strings.get(right_id),
                    resolver,
                )?;
            }
            COND_OP_NOT => acc = !acc,
            COND_OP_AND_SKIP => {
                let skip = read_cond_varint(tape, &mut pc)? as usize;
                let target = pc.checked_add(skip).ok_or_else(malformed_bytecode_error)?;
                if skip == 0 || target > tape.len() {
                    return Err(malformed_bytecode_error());
                }
                if !acc {
                    pc = target;
                }
            }
            COND_OP_OR_SKIP => {
                let skip = read_cond_varint(tape, &mut pc)? as usize;
                let target = pc.checked_add(skip).ok_or_else(malformed_bytecode_error)?;
                if skip == 0 || target > tape.len() {
                    return Err(malformed_bytecode_error());
                }
                if acc {
                    pc = target;
                }
            }
            COND_OP_ERR_MIXED => return Err(ExpressionError::MixedOperators),
            COND_OP_ERR_TOO_MANY => {
                let count = read_cond_varint(tape, &mut pc)? as usize;
                return Err(ExpressionError::TooManyOperators(count));
            }
            COND_OP_ERR_INVALID => return Err(malformed_bytecode_error()),
            _ => return Err(malformed_bytecode_error()),
        }
    }
    Ok(acc)
}

fn eval_predicate_strs<R: ValueResolver>(
    left: &str,
    op: ComparisonOperator,
    right: &str,
    resolver: &R,
) -> Result<bool> {
    resolver.with_value(left, |left_opt| {
        let Some(left_val) = left_opt else {
            return Err(ExpressionError::MissingValue(left.to_owned()));
        };
        match PredicateOperand::classify(right) {
            PredicateOperand::Path(path) => resolver.with_value(path, |right_opt| {
                let Some(right_val) = right_opt else {
                    return Err(ExpressionError::MissingValue(right.to_owned()));
                };
                compare_values(left_val, &op, right_val)
            }),
            literal => {
                let right_val = parse_literal(literal, right)?;
                compare_values(left_val, &op, right_val)
            }
        }
    })
}

/// Evaluate a condition expression using a custom resolver for value lookups.
///
/// The `resolver` closure takes a dotted path (e.g., `"contact.name"`) and
/// returns the resolved value. This allows callers to provide merged views
/// (e.g., local variables overlaid on global state) without cloning the
/// entire state tree.
#[cfg(all(feature = "compiler-ir", feature = "serde-json"))]
pub fn evaluate_with_resolver<'a, F>(condition: &ConditionExpr, resolver: F) -> Result<bool>
where
    F: Fn(&str) -> Option<Cow<'a, Value>>,
{
    evaluate_with_impl(condition, &CowValueResolver(resolver))
}

trait ValueResolver {
    fn with_value<R>(&self, path: &str, f: impl FnOnce(Option<StateRef<'_>>) -> R) -> R;
}

struct StateRefResolver<F>(F);

impl<'a, F> ValueResolver for StateRefResolver<F>
where
    F: Fn(&str) -> Option<StateRef<'a>>,
{
    #[inline]
    fn with_value<R>(&self, path: &str, f: impl FnOnce(Option<StateRef<'_>>) -> R) -> R {
        f((self.0)(path))
    }
}

#[cfg(all(feature = "compiler-ir", feature = "serde-json"))]
struct CowValueResolver<F>(F);

#[cfg(all(feature = "compiler-ir", feature = "serde-json"))]
impl<'a, F> ValueResolver for CowValueResolver<F>
where
    F: Fn(&str) -> Option<Cow<'a, Value>>,
{
    #[inline]
    fn with_value<R>(&self, path: &str, f: impl FnOnce(Option<StateRef<'_>>) -> R) -> R {
        let value = (self.0)(path);
        f(value.as_deref().map(StateSource::as_state_ref))
    }
}

#[cfg(feature = "compiler-ir")]
fn evaluate_with_impl<R: ValueResolver>(condition: &ConditionExpr, resolver: &R) -> Result<bool> {
    // Single-term conditions carry no logical operators, so the traversal in
    // `count_logical_operators` is pure overhead for the most common template
    // conditions.
    if matches!(
        condition.expr,
        Some(condition_expr::Expr::Identifier(_)) | Some(condition_expr::Expr::Predicate(_))
    ) {
        return evaluate_expr(condition, resolver);
    }

    let (logical_op_count, has_mixed_ops) = count_logical_operators(condition);

    if logical_op_count > 5 {
        return Err(ExpressionError::TooManyOperators(logical_op_count));
    }

    if has_mixed_ops {
        return Err(ExpressionError::MixedOperators);
    }

    evaluate_expr(condition, resolver)
}

/// Inline capacity of [`PendingExprs`].
///
/// The depth-first walk keeps at most one pending node per open compound plus
/// the node being visited, so any condition within the five-operator limit
/// fits inline and only trees that will be rejected anyway reach the heap.
#[cfg(feature = "compiler-ir")]
const INLINE_PENDING_EXPRS: usize = 8;

/// LIFO stack of sub-expressions still to visit, kept on the call stack.
///
/// Compound conditions are evaluated on every render of every `<if>` and
/// boolean attribute, so the operator check must not allocate per call.
#[cfg(feature = "compiler-ir")]
struct PendingExprs<'a> {
    inline: [Option<&'a ConditionExpr>; INLINE_PENDING_EXPRS],
    inline_len: usize,
    overflow: Vec<&'a ConditionExpr>,
}

#[cfg(feature = "compiler-ir")]
impl<'a> PendingExprs<'a> {
    fn new(root: &'a ConditionExpr) -> Self {
        let mut inline = [None; INLINE_PENDING_EXPRS];
        inline[0] = Some(root);
        Self {
            inline,
            inline_len: 1,
            overflow: Vec::new(),
        }
    }

    fn push(&mut self, expr: &'a ConditionExpr) {
        if self.inline_len < INLINE_PENDING_EXPRS {
            self.inline[self.inline_len] = Some(expr);
            self.inline_len += 1;
        } else {
            self.overflow.push(expr);
        }
    }

    fn pop(&mut self) -> Option<&'a ConditionExpr> {
        if let Some(expr) = self.overflow.pop() {
            return Some(expr);
        }
        if self.inline_len == 0 {
            return None;
        }
        self.inline_len -= 1;
        self.inline[self.inline_len].take()
    }
}

// Helper function to count logical operators and check if they're mixed
#[cfg(feature = "compiler-ir")]
fn count_logical_operators(condition: &ConditionExpr) -> (usize, bool) {
    let mut count = 0;
    let mut last_op: Option<i32> = None;
    let mut has_mixed = false;

    // We need to use a stack to avoid recursion
    let mut stack = PendingExprs::new(condition);

    while let Some(expr) = stack.pop() {
        match &expr.expr {
            Some(condition_expr::Expr::Compound(compound)) => {
                count += 1;

                // Check if we're mixing operators
                if let Some(last) = last_op {
                    if last != compound.op {
                        has_mixed = true;
                    }
                } else {
                    last_op = Some(compound.op);
                }

                // Push sub-expressions to stack
                if let Some(right) = compound.right.as_ref() {
                    stack.push(right);
                }
                if let Some(left) = compound.left.as_ref() {
                    stack.push(left);
                }
            }
            Some(condition_expr::Expr::Not(not_cond)) => {
                if let Some(inner) = not_cond.condition.as_ref() {
                    stack.push(inner);
                }
            }
            _ => {} // Predicates and identifiers don't have logical operators
        }
    }

    (count, has_mixed)
}

// Iterative evaluation of expressions using a resolver
#[cfg(feature = "compiler-ir")]
fn evaluate_expr<R: ValueResolver>(condition: &ConditionExpr, resolver: &R) -> Result<bool> {
    match &condition.expr {
        Some(condition_expr::Expr::Predicate(pred)) => evaluate_predicate(pred, resolver),
        Some(condition_expr::Expr::Not(not_cond)) => {
            let inner = not_cond.condition.as_ref().ok_or_else(|| {
                ExpressionError::Evaluation("Not condition missing inner expression".to_string())
            })?;
            let result = evaluate_expr(inner, resolver)?;
            Ok(!result)
        }
        Some(condition_expr::Expr::Compound(compound)) => evaluate_compound(compound, resolver),
        Some(condition_expr::Expr::Identifier(id)) if id.value == "true" => Ok(true),
        Some(condition_expr::Expr::Identifier(id)) if id.value == "false" => Ok(false),
        Some(condition_expr::Expr::Identifier(id)) => {
            Ok(resolver.with_value(&id.value, |val| val.is_some_and(StateRef::is_truthy)))
        }
        None => Err(ExpressionError::Evaluation(
            "Empty condition expression".to_string(),
        )),
    }
}

#[cfg(feature = "compiler-ir")]
fn evaluate_compound<R: ValueResolver>(compound: &CompoundCondition, resolver: &R) -> Result<bool> {
    let left = compound.left.as_ref().ok_or_else(|| {
        ExpressionError::Evaluation("Compound missing left expression".to_string())
    })?;
    let right = compound.right.as_ref().ok_or_else(|| {
        ExpressionError::Evaluation("Compound missing right expression".to_string())
    })?;

    let left_result = evaluate_expr(left, resolver)?;
    let op = LogicalOperator::try_from(compound.op).map_err(|_| {
        ExpressionError::Evaluation(format!("Invalid logical operator: {}", compound.op))
    })?;

    match op {
        LogicalOperator::And => {
            if !left_result {
                return Ok(false);
            }
            evaluate_expr(right, resolver)
        }
        LogicalOperator::Or => {
            if left_result {
                return Ok(true);
            }
            evaluate_expr(right, resolver)
        }
        LogicalOperator::Unspecified => Err(ExpressionError::Evaluation(
            "Unspecified logical operator".to_string(),
        )),
    }
}

#[cfg(feature = "compiler-ir")]
fn evaluate_predicate<R: ValueResolver>(predicate: &Predicate, resolver: &R) -> Result<bool> {
    resolver.with_value(&predicate.left, |left_opt| {
        let Some(left_val) = left_opt else {
            return Err(ExpressionError::MissingValue(predicate.left.clone()));
        };

        match PredicateOperand::classify(&predicate.right) {
            PredicateOperand::Path(path) => resolver.with_value(path, |right_opt| {
                let Some(right_val) = right_opt else {
                    return Err(ExpressionError::MissingValue(predicate.right.clone()));
                };
                let op = decode_comparison_op(predicate.operator)?;
                compare_values(left_val, &op, right_val)
            }),
            literal => {
                let right_val = parse_literal(literal, &predicate.right)?;
                let op = decode_comparison_op(predicate.operator)?;
                compare_values(left_val, &op, right_val)
            }
        }
    })
}

#[cfg(feature = "compiler-ir")]
fn decode_comparison_op(raw: i32) -> Result<ComparisonOperator> {
    ComparisonOperator::try_from(raw)
        .map_err(|_| ExpressionError::Evaluation(format!("Invalid comparison operator: {raw}")))
}

fn parse_literal<'a>(literal: PredicateOperand<'a>, text: &str) -> Result<StateRef<'a>> {
    match literal {
        PredicateOperand::String(value) => Ok(StateRef::str(value)),
        PredicateOperand::Bool(value) => Ok(StateRef::bool(value)),
        PredicateOperand::Integer(value) => Ok(StateRef::int(value)),
        PredicateOperand::Uint(value) => Ok(StateRef::uint(value)),
        PredicateOperand::Float(value) => {
            if value.is_finite() {
                Ok(StateRef::float(value))
            } else {
                Err(unrepresentable_literal_error(text))
            }
        }
        _ => Err(invalid_literal_error(text)),
    }
}

#[cold]
#[inline(never)]
fn unrepresentable_literal_error(s: &str) -> ExpressionError {
    ExpressionError::TypeError(format!("Cannot convert {s} to JSON number"))
}

#[cold]
#[inline(never)]
fn invalid_literal_error(s: &str) -> ExpressionError {
    ExpressionError::TypeError(format!("Invalid literal: {s}"))
}

// Compare two zero-copy state values with exact JSON equality and numeric ordering.
fn compare_values(
    left: StateRef<'_>,
    op: &ComparisonOperator,
    right: StateRef<'_>,
) -> Result<bool> {
    match op {
        ComparisonOperator::Equal => Ok(left.json_equals(right)),
        ComparisonOperator::NotEqual => Ok(!left.json_equals(right)),
        ComparisonOperator::GreaterThan => compare_ordered(left, right, |a, b| a > b),
        ComparisonOperator::LessThan => compare_ordered(left, right, |a, b| a < b),
        ComparisonOperator::GreaterThanOrEqual => compare_ordered(left, right, |a, b| a >= b),
        ComparisonOperator::LessThanOrEqual => compare_ordered(left, right, |a, b| a <= b),
        ComparisonOperator::Unspecified => Err(ExpressionError::Evaluation(
            "Unspecified comparison operator".to_string(),
        )),
    }
}

// Helper for ordered comparisons using IEEE 754 f64 to match browser/JS
// hydration and `webui-codegen-js` numeric ordering semantics.
fn compare_ordered<F>(left: StateRef<'_>, right: StateRef<'_>, compare_fn: F) -> Result<bool>
where
    F: Fn(&f64, &f64) -> bool,
{
    let left_num = extract_number(left)?;
    let right_num = extract_number(right)?;
    Ok(compare_fn(&left_num, &right_num))
}

// Extract a numeric value from a StateRef without widening through StateKind
#[inline]
fn extract_number(val: StateRef<'_>) -> Result<f64> {
    if let Some(f) = val.as_f64() {
        return Ok(f);
    }
    if let Some(s) = val.as_str() {
        return parse_string_number(s);
    }
    if let Some(b) = val.as_bool() {
        return Ok(if b { 1.0 } else { 0.0 });
    }
    Err(non_numeric_error(val))
}

#[cold]
#[inline(never)]
fn non_numeric_error(val: StateRef<'_>) -> ExpressionError {
    let kind = val.kind_name();
    let mut msg = String::with_capacity("Cannot convert to number: ".len() + kind.len());
    msg.push_str("Cannot convert to number: ");
    msg.push_str(kind);
    ExpressionError::TypeError(msg)
}

fn parse_string_number(s: &str) -> Result<f64> {
    s.parse::<f64>().map_err(|_| string_number_error(s))
}

#[cold]
#[inline(never)]
fn string_number_error(s: &str) -> ExpressionError {
    ExpressionError::TypeError(format!("Cannot convert string to number: {s}"))
}

#[cfg(all(test, feature = "compiler-ir"))]
mod tests {
    use super::*;
    use std::borrow::Cow;
    use webui_protocol::{ComparisonOperator, ConditionExpr, LogicalOperator};
    use webui_test_utils::test_json;

    #[test]
    fn boolean_literals_do_not_resolve_state_keys() {
        let state = test_json!({"true": false, "false": true});
        assert_eq!(
            evaluate(&ConditionExpr::identifier("true"), &state).unwrap(),
            true
        );
        assert_eq!(
            evaluate(&ConditionExpr::identifier("false"), &state).unwrap(),
            false
        );
    }

    #[test]
    fn test_not_expression() {
        let condition = ConditionExpr::negated(ConditionExpr::identifier("flag"));

        // Test with flag = true
        let state = test_json!({
            "flag": true
        });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(false)),
            "Expected Ok(false), got {:?}",
            result
        );

        // Test with flag = false
        let state = test_json!({
            "flag": false
        });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    #[test]
    fn test_compound_expression() {
        // Test AND
        let condition = ConditionExpr::compound(
            ConditionExpr::identifier("isAdmin"),
            LogicalOperator::And,
            ConditionExpr::identifier("isActive"),
        );

        let state = test_json!({
            "isAdmin": true,
            "isActive": true
        });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );

        // Test OR
        let condition = ConditionExpr::compound(
            ConditionExpr::identifier("isAdmin"),
            LogicalOperator::Or,
            ConditionExpr::identifier("isEditor"),
        );

        let state = test_json!({
            "isAdmin": false,
            "isEditor": true
        });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    #[test]
    fn test_mixed_operators_error() {
        // Create a condition with mixed operators (AND and OR)
        let condition = ConditionExpr::compound(
            ConditionExpr::compound(
                ConditionExpr::identifier("a"),
                LogicalOperator::And,
                ConditionExpr::identifier("b"),
            ),
            LogicalOperator::Or,
            ConditionExpr::identifier("c"),
        );

        let state = test_json!({
            "a": true, "b": true, "c": true
        });

        let result = evaluate(&condition, &state);
        assert!(matches!(result, Err(ExpressionError::MixedOperators)));
    }

    #[test]
    fn test_too_many_operators_error() {
        // Create a condition with more than 5 operators
        let mut condition = ConditionExpr::identifier("a");

        // Add 6 logical operators (exceeding the limit of 5)
        for i in 0..6 {
            condition = ConditionExpr::compound(
                condition,
                LogicalOperator::And,
                ConditionExpr::identifier(format!("var{}", i)),
            );
        }

        let state = test_json!({
            "a": true, "var0": true, "var1": true,
            "var2": true, "var3": true, "var4": true, "var5": true
        });

        let result = evaluate(&condition, &state);
        assert!(matches!(result, Err(ExpressionError::TooManyOperators(_))));
    }

    #[test]
    fn test_comparison_operators() {
        let state = test_json!({
            "value": 10
        });

        // Test each comparison operator
        let ops = [
            (ComparisonOperator::GreaterThan, "5", true),
            (ComparisonOperator::GreaterThan, "15", false),
            (ComparisonOperator::LessThan, "15", true),
            (ComparisonOperator::LessThan, "5", false),
            (ComparisonOperator::Equal, "10", true),
            (ComparisonOperator::Equal, "11", false),
            (ComparisonOperator::NotEqual, "11", true),
            (ComparisonOperator::NotEqual, "10", false),
            (ComparisonOperator::GreaterThanOrEqual, "10", true),
            (ComparisonOperator::GreaterThanOrEqual, "11", false),
            (ComparisonOperator::LessThanOrEqual, "10", true),
            (ComparisonOperator::LessThanOrEqual, "9", false),
        ];

        for (op, right, expected) in ops.iter() {
            let condition = ConditionExpr::predicate("value", *op, *right);

            let result = evaluate(&condition, &state);
            assert!(
                matches!(result, Ok(val) if val == *expected),
                "Failed for operator {:?} with right value {}: expected Ok({}), got {:?}",
                op,
                right,
                expected,
                result
            );
        }
    }

    #[test]
    fn test_string_comparison() {
        let state = test_json!({
            "name": "John"
        });

        // Test string equality
        let condition = ConditionExpr::predicate("name", ComparisonOperator::Equal, "\"John\"");

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );

        // Test string inequality
        let condition = ConditionExpr::predicate("name", ComparisonOperator::NotEqual, "\"Jane\"");

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    #[test]
    fn quoted_literals_match_string_state_operands() {
        let values = [
            Value::Null,
            test_json!(false),
            test_json!(true),
            test_json!(0),
            test_json!(-0.0),
            test_json!(42),
            test_json!(i64::MIN),
            test_json!(u64::MAX),
            test_json!(0.5),
            test_json!(""),
            test_json!("active"),
            test_json!("42"),
            test_json!("NaN"),
            test_json!([]),
            test_json!({}),
        ];
        let literals = ["", "active", "42", "-0", "1e300", "NaN", "é水", r"a\nb"];
        let operators = [
            ComparisonOperator::Equal,
            ComparisonOperator::NotEqual,
            ComparisonOperator::GreaterThan,
            ComparisonOperator::LessThan,
            ComparisonOperator::GreaterThanOrEqual,
            ComparisonOperator::LessThanOrEqual,
            ComparisonOperator::Unspecified,
        ];

        for left in values {
            for literal in literals {
                let state = test_json!({ "left": left, "right": literal });
                for op in operators {
                    let variable = ConditionExpr::predicate("left", op, "right");
                    let expected = evaluate(&variable, &state).map_err(|error| error.to_string());
                    for quote in ['\'', '"'] {
                        let condition = ConditionExpr::predicate(
                            "left",
                            op,
                            format!("{quote}{literal}{quote}"),
                        );
                        assert_eq!(
                            evaluate(&condition, &state).map_err(|error| error.to_string()),
                            expected,
                            "literal {literal:?}, left {left:?}, operator {op:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn quoted_literals_borrow_the_condition_text() {
        for text in ["''", "\"\"", "'active'", "\"é水\"", r"'a\nb'"] {
            let Ok(literal) = parse_literal(PredicateOperand::classify(text), text) else {
                panic!("expected a borrowed string literal for {text:?}");
            };
            let Some(value) = literal.as_str() else {
                panic!("expected StateRef::Str for {text:?}");
            };
            let expected = &text[1..text.len() - 1];
            assert_eq!(value, expected);
            assert_eq!(value.as_ptr(), expected.as_ptr());
        }
    }

    #[test]
    fn evaluate_state_matches_value_for_json_tape_and_derived_structs() {
        #[derive(webui_state::WebUIState)]
        #[webui(rename_all = "camelCase")]
        struct Sample {
            status: &'static str,
            count: u64,
            large: i64,
            rounded: f64,
            text: &'static str,
            items: Vec<i32>,
        }

        let sample = Sample {
            status: "active",
            count: 100,
            large: 9_007_199_254_740_993,
            rounded: 9_007_199_254_740_992.0,
            text: "A🙂",
            items: vec![1, 2, 3],
        };
        let json = r#"{"status":"active","count":100,"large":9007199254740993,"rounded":9007199254740992.0,"text":"A🙂","items":[1,2,3]}"#;
        let value: Value = serde_json::from_str(json).expect("valid json");
        let mut buf = webui_state::JsonTapeBuf::new();
        let tape = buf.parse(json).expect("valid tape");

        let cases = [
            ConditionExpr::predicate("status", ComparisonOperator::Equal, "'active'"),
            ConditionExpr::predicate("count", ComparisonOperator::Equal, "1e2"),
            ConditionExpr::predicate("large", ComparisonOperator::Equal, "rounded"),
            ConditionExpr::predicate("large", ComparisonOperator::NotEqual, "9007199254740992"),
            ConditionExpr::predicate("text.length", ComparisonOperator::Equal, "5"),
            ConditionExpr::predicate("items.length", ComparisonOperator::GreaterThan, "2"),
            ConditionExpr::identifier("items"),
            ConditionExpr::negated(ConditionExpr::identifier("missing")),
        ];

        for cond in &cases {
            let expected = evaluate(cond, &value).expect("eval value");
            assert_eq!(
                evaluate_state(cond, &tape).expect("eval tape"),
                expected,
                "tape mismatch for {cond:?}"
            );
            assert_eq!(
                evaluate_state(cond, &sample).expect("eval struct"),
                expected,
                "struct mismatch for {cond:?}"
            );
        }
    }

    #[test]
    fn integer_and_exponent_literals_compare_by_numeric_value() {
        let state = test_json!({
            "count": 100,
            "floating": 100.0,
            "large": 9007199254740993_i64,
            "rounded": 9007199254740992.0,
            "min": i64::MIN,
            "negative": -9007199254740993_i64,
            "signed_max": i64::MAX,
            "unsigned": 1_u64 << 63,
            "unsigned_max": u64::MAX,
            "zero": 0
        });
        for (left, right, expected) in [
            ("count", "1e2", true),
            ("floating", "100", true),
            ("count", "1e1", false),
            ("large", "9007199254740992", false),
            ("large", "rounded", false),
            ("rounded", "large", false),
            ("negative", "-9007199254740992.0", false),
            ("min", "-9223372036854775808.0", true),
            ("signed_max", "9223372036854775808.0", false),
            ("unsigned", "9223372036854775808.0", true),
            ("unsigned_max", "18446744073709551616.0", false),
            ("unsigned_max", "1e100", false),
            ("count", "100.5", false),
            ("zero", "-0.0", true),
        ] {
            let equal = ConditionExpr::predicate(left, ComparisonOperator::Equal, right);
            let unequal = ConditionExpr::predicate(left, ComparisonOperator::NotEqual, right);
            assert_eq!(
                evaluate(&equal, &state).ok(),
                Some(expected),
                "{left} == {right}"
            );
            assert_eq!(
                evaluate(&unequal, &state).ok(),
                Some(!expected),
                "{left} != {right}"
            );
        }
    }

    #[test]
    fn malformed_quoted_literals_return_errors() {
        let state = test_json!({ "value": "active" });
        for right in ["'", "\"", "'active", "\"active", "'active\"", "\"active'"] {
            let condition = ConditionExpr::predicate("value", ComparisonOperator::Equal, right);
            assert_eq!(
                evaluate(&condition, &state).map_err(|error| error.to_string()),
                Err(format!("Type error: Invalid literal: {right}"))
            );
        }
    }

    #[test]
    fn quoted_literals_preserve_error_order_and_short_circuiting() {
        let state = test_json!({ "value": "active", "enabled": false });
        let missing = ConditionExpr::predicate("absent", ComparisonOperator::Unspecified, "'");
        assert!(matches!(
            evaluate(&missing, &state),
            Err(ExpressionError::MissingValue(name)) if name == "absent"
        ));

        let malformed = ConditionExpr::predicate("value", ComparisonOperator::Unspecified, "'");
        assert!(matches!(
            evaluate(&malformed, &state),
            Err(ExpressionError::TypeError(_))
        ));

        let short_circuit = ConditionExpr::compound(
            ConditionExpr::identifier("enabled"),
            LogicalOperator::And,
            malformed,
        );
        assert_eq!(evaluate(&short_circuit, &state).ok(), Some(false));
    }

    #[test]
    fn test_borrowed_resolver_value() {
        let condition = ConditionExpr::identifier("flag");
        let value = Value::Bool(true);

        let result = evaluate_with_resolver(&condition, |path| {
            if path == "flag" {
                Some(Cow::Borrowed(&value))
            } else {
                None
            }
        });

        assert!(matches!(result, Ok(true)));
    }

    #[test]
    fn test_missing_value() {
        let state = test_json!({
            "user": {
                "name": "John"
            }
        });

        // Test with a missing value
        let condition = ConditionExpr::predicate("user.age", ComparisonOperator::GreaterThan, "18");

        let result = evaluate(&condition, &state);
        assert!(matches!(result, Err(ExpressionError::MissingValue(_))));
    }

    // === Identifier Edge Cases ===

    #[test]
    fn test_missing_identifier_is_falsy_before_negation() {
        let condition = ConditionExpr::identifier("notExist");
        let negated = ConditionExpr::negated(condition.clone());
        let state = test_json!({ "flag": true });

        assert!(
            matches!(evaluate(&condition, &state), Ok(false)),
            "a missing identifier must be a falsy operand"
        );
        assert!(
            matches!(evaluate(&negated, &state), Ok(true)),
            "negating a missing identifier must evaluate to true"
        );
    }

    #[test]
    fn test_empty_string_field() {
        let condition = ConditionExpr::identifier("empty");
        let state = test_json!({ "empty": "" });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(false)),
            "Expected Ok(false), got {:?}",
            result
        );
    }

    #[test]
    fn test_nonempty_array() {
        let condition = ConditionExpr::identifier("myList");
        let state = test_json!({ "myList": [1, 2, 3] });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    #[test]
    fn test_empty_array() {
        let condition = ConditionExpr::identifier("emptyList");
        let state = test_json!({ "emptyList": [] });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(false)),
            "Expected Ok(false), got {:?}",
            result
        );
    }

    // === Deep Dotted Path ===

    #[test]
    fn test_dotted_path_deep() {
        let condition = ConditionExpr::identifier("outer.nested.deep.value");
        let state = test_json!({
            "outer": { "nested": { "deep": { "value": true } } }
        });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    // === Comparison Edge Cases ===

    #[test]
    fn test_less_than() {
        let condition = ConditionExpr::predicate("x", ComparisonOperator::LessThan, "y");
        let state = test_json!({ "x": 5, "y": 10 });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    #[test]
    fn test_f64_ordered_comparison_matches_js_above_2_pow_53() {
        let cond_gt = ConditionExpr::predicate("big", ComparisonOperator::GreaterThan, "base");
        // Both 2^53 + 1 and 2^53 round to the same IEEE 754 f64 (matching JS Number).
        let state = test_json!({
            "big": 9_007_199_254_740_993_i64,
            "base": 9_007_199_254_740_992_i64,
        });
        assert!(matches!(evaluate(&cond_gt, &state), Ok(false)));

        // Strictly distinct f64 values still compare accurately.
        let state_distinct = test_json!({
            "big": 9_007_199_254_740_994_i64,
            "base": 9_007_199_254_740_992_i64,
        });
        assert!(matches!(evaluate(&cond_gt, &state_distinct), Ok(true)));
    }

    // === Short-Circuit Evaluation ===

    #[test]
    fn test_and_true_true() {
        let condition = ConditionExpr::compound(
            ConditionExpr::identifier("isEnabled"),
            LogicalOperator::And,
            ConditionExpr::identifier("x"),
        );
        let state = test_json!({ "isEnabled": true, "x": 5 });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    #[test]
    fn test_and_true_false() {
        let condition = ConditionExpr::compound(
            ConditionExpr::identifier("isEnabled"),
            LogicalOperator::And,
            ConditionExpr::identifier("isDisabled"),
        );
        let state = test_json!({ "isEnabled": true, "isDisabled": false });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(false)),
            "Expected Ok(false), got {:?}",
            result
        );
    }

    #[test]
    fn test_or_false_false() {
        let condition = ConditionExpr::compound(
            ConditionExpr::identifier("isDisabled"),
            LogicalOperator::Or,
            ConditionExpr::identifier("zero"),
        );
        let state = test_json!({ "isDisabled": false, "zero": 0 });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(false)),
            "Expected Ok(false), got {:?}",
            result
        );
    }

    // === Complex Expressions ===

    #[test]
    fn test_appearance_and_actions() {
        let condition = ConditionExpr::compound(
            ConditionExpr::predicate("appearance", ComparisonOperator::Equal, "\"hub\""),
            LogicalOperator::And,
            ConditionExpr::identifier("actions.trailing"),
        );
        let state = test_json!({
            "appearance": "hub",
            "actions": { "trailing": true }
        });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    #[test]
    fn test_negated_binary() {
        let condition = ConditionExpr::negated(ConditionExpr::predicate(
            "appearance",
            ComparisonOperator::Equal,
            "\"hub\"",
        ));
        let state = test_json!({ "appearance": "sidepanel" });

        let result = evaluate(&condition, &state);
        assert!(
            matches!(result, Ok(true)),
            "Expected Ok(true), got {:?}",
            result
        );
    }

    // === Single-term fast path ===

    #[test]
    fn test_single_term_matches_operator_guard_semantics() {
        let state = test_json!({
            "flag": true,
            "off": false,
            "count": 0,
            "name": "Alice",
            "user": { "age": 25 }
        });

        // Single identifiers and predicates carry no logical operators, so they
        // must evaluate normally and never surface an operator-limit error.
        let cases: [(ConditionExpr, bool); 6] = [
            (ConditionExpr::identifier("flag"), true),
            (ConditionExpr::identifier("off"), false),
            (ConditionExpr::identifier("count"), false),
            (ConditionExpr::identifier("name"), true),
            (
                ConditionExpr::predicate("user.age", ComparisonOperator::GreaterThan, "18"),
                true,
            ),
            (
                ConditionExpr::predicate("name", ComparisonOperator::Equal, "'Bob'"),
                false,
            ),
        ];

        for (condition, expected) in cases {
            assert_eq!(
                evaluate(&condition, &state).ok(),
                Some(expected),
                "single-term condition {:?} must evaluate to {}",
                condition,
                expected
            );
        }
    }

    #[test]
    fn test_single_term_predicate_still_reports_missing_value() {
        let state = test_json!({ "user": { "name": "John" } });
        let condition = ConditionExpr::predicate("user.age", ComparisonOperator::LessThan, "18");

        assert!(matches!(
            evaluate(&condition, &state),
            Err(ExpressionError::MissingValue(_))
        ));
    }

    #[test]
    fn test_negated_tree_still_enforces_operator_limit() {
        // A `Not` wrapper must not be mistaken for a single term: the operator
        // guard has to keep walking the tree underneath it.
        let mut inner = ConditionExpr::identifier("a");
        for i in 0..6 {
            inner = ConditionExpr::compound(
                inner,
                LogicalOperator::And,
                ConditionExpr::identifier(format!("var{}", i)),
            );
        }
        let condition = ConditionExpr::negated(inner);

        let state = test_json!({
            "a": true, "var0": true, "var1": true,
            "var2": true, "var3": true, "var4": true, "var5": true
        });

        assert!(matches!(
            evaluate(&condition, &state),
            Err(ExpressionError::TooManyOperators(6))
        ));
    }

    #[test]
    fn test_operator_count_is_exact_beyond_inline_stack() {
        // A left-deep tree keeps one pending node per open compound, so twelve
        // operators spill past the inline stack; the reported count must
        // still cover every node.
        let mut condition = ConditionExpr::identifier("a");
        for i in 0..12 {
            condition = ConditionExpr::compound(
                condition,
                LogicalOperator::Or,
                ConditionExpr::identifier(format!("var{}", i)),
            );
        }

        let state = test_json!({ "a": true });

        assert!(matches!(
            evaluate(&condition, &state),
            Err(ExpressionError::TooManyOperators(12))
        ));
    }

    #[test]
    fn test_negated_tree_still_rejects_mixed_operators() {
        let condition = ConditionExpr::negated(ConditionExpr::compound(
            ConditionExpr::compound(
                ConditionExpr::identifier("a"),
                LogicalOperator::And,
                ConditionExpr::identifier("b"),
            ),
            LogicalOperator::Or,
            ConditionExpr::identifier("c"),
        ));

        let state = test_json!({ "a": true, "b": true, "c": true });

        assert!(matches!(
            evaluate(&condition, &state),
            Err(ExpressionError::MixedOperators)
        ));
    }

    #[test]
    fn test_single_term_fast_path_uses_same_resolver_contract() {
        let value = Value::String("active".to_string());
        let lookups = std::cell::Cell::new(0usize);

        let condition = ConditionExpr::predicate("status", ComparisonOperator::Equal, "'active'");
        let result = evaluate_with_resolver(&condition, |path| {
            lookups.set(lookups.get() + 1);
            if path == "status" {
                Some(Cow::Borrowed(&value))
            } else {
                None
            }
        });

        assert!(matches!(result, Ok(true)));
        assert_eq!(
            lookups.get(),
            1,
            "a single-term predicate must resolve exactly one path"
        );
    }

    #[test]
    fn test_nested_container_equality_does_not_coerce_int_and_float() {
        let json = r#"{
            "arrInt": [1],
            "arrFloat": [1.0],
            "arrInt2": [1],
            "objInt": {"a": 1},
            "objFloat": {"a": 1.0},
            "objInt2": {"a": 1},
            "scalarInt": 1,
            "scalarFloat": 1.0
        }"#;
        let value: Value = serde_json::from_str(json).expect("parse value");
        let mut buf = webui_state::JsonTapeBuf::new();
        let tape = buf.parse(json).expect("parse tape");

        let cases = [
            (
                ConditionExpr::predicate("arrInt", ComparisonOperator::Equal, "arrFloat"),
                false,
            ),
            (
                ConditionExpr::predicate("arrInt", ComparisonOperator::Equal, "arrInt2"),
                true,
            ),
            (
                ConditionExpr::predicate("objInt", ComparisonOperator::Equal, "objFloat"),
                false,
            ),
            (
                ConditionExpr::predicate("objInt", ComparisonOperator::Equal, "objInt2"),
                true,
            ),
            (
                ConditionExpr::predicate("scalarInt", ComparisonOperator::Equal, "scalarFloat"),
                true,
            ),
        ];

        for (cond, expected) in cases {
            assert_eq!(
                evaluate(&cond, &value).expect("value eval"),
                expected,
                "serde_json::Value mismatch for {cond:?}"
            );
            assert_eq!(
                evaluate_state(&cond, &tape).expect("tape eval"),
                expected,
                "JsonTape mismatch for {cond:?}"
            );
        }
    }

    #[test]
    fn test_exactly_five_logical_operators_allowed() {
        let mut condition = ConditionExpr::identifier("a");
        for i in 0..5 {
            condition = ConditionExpr::compound(
                condition,
                LogicalOperator::And,
                ConditionExpr::identifier(format!("var{i}")),
            );
        }
        let state = test_json!({
            "a": true, "var0": true, "var1": true,
            "var2": true, "var3": true, "var4": true
        });
        assert!(matches!(evaluate(&condition, &state), Ok(true)));
    }

    #[test]
    fn test_pending_exprs_stays_inline_until_capacity() {
        let root = ConditionExpr::identifier("root");
        let extra = ConditionExpr::identifier("extra");
        let mut pending = PendingExprs::new(&root);
        for _ in 1..INLINE_PENDING_EXPRS {
            pending.push(&extra);
        }
        assert!(
            pending.overflow.is_empty(),
            "entries within INLINE_PENDING_EXPRS must stay inline"
        );
        pending.push(&extra);
        assert_eq!(pending.overflow.len(), 1);
        let mut popped = 0;
        while pending.pop().is_some() {
            popped += 1;
        }
        assert_eq!(popped, INLINE_PENDING_EXPRS + 1);
    }

    #[test]
    fn test_boolean_literal_strict_lt_and_string_number_comparisons() {
        let state = test_json!({
            "enabled": true,
            "disabled": false,
            "ten": 10,
            "posStr": "42",
            "negStr": "-5",
            "badStr": "abc"
        });

        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("enabled", ComparisonOperator::Equal, "true"),
                &state
            ),
            Ok(true)
        ));
        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("enabled", ComparisonOperator::Equal, "false"),
                &state
            ),
            Ok(false)
        ));
        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("disabled", ComparisonOperator::Equal, "false"),
                &state
            ),
            Ok(true)
        ));

        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("ten", ComparisonOperator::LessThan, "10"),
                &state
            ),
            Ok(false)
        ));
        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("ten", ComparisonOperator::GreaterThan, "10"),
                &state
            ),
            Ok(false)
        ));

        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("posStr", ComparisonOperator::GreaterThan, "10"),
                &state
            ),
            Ok(true)
        ));
        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("negStr", ComparisonOperator::LessThan, "-2"),
                &state
            ),
            Ok(true)
        ));
        assert!(matches!(
            evaluate(
                &ConditionExpr::predicate("badStr", ComparisonOperator::GreaterThan, "0"),
                &state
            ),
            Err(ExpressionError::TypeError(_))
        ));
    }

    #[test]
    fn test_bytecode_short_circuit_and_parity() {
        use std::collections::HashMap;
        use webui_protocol::{
            CompactOp, CompactProtocol, FragmentList, WebUIFragment, WebUIProtocol,
        };

        let eval_via_wup2 = |cond: &ConditionExpr, state: &Value| -> Result<bool> {
            let mut frags = HashMap::new();
            frags.insert(
                "entry".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::if_cond(cond.clone(), "body")],
                    contains_boundary: false,
                },
            );
            frags.insert(
                "body".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("ok")],
                    contains_boundary: false,
                },
            );
            let compact = CompactProtocol::from_ir(&WebUIProtocol::new(frags)).expect("lower");
            let slot = compact.named_root("entry").expect("entry");
            let CompactOp::IfCond { cond: cid, .. } = compact.body.slot_ops(slot.0 as usize)[0]
            else {
                panic!("expected IfCond");
            };
            let tape = compact.body.cond_slice(cid).expect("cond tape");
            evaluate_bytecode_with_state_resolver(tape, &compact.body.strings, |p| {
                find_state_by_dotted_path(p, state)
            })
        };

        let states = [
            test_json!({}),
            test_json!({ "item": { "count": 3 }, "a": true, "b": false, "c": true, "true": false }),
            test_json!({ "item": { "count": 0 }, "a": false, "b": true, "c": false }),
        ];
        let cases = [
            // Short-circuit AND: missing `item.count` must NOT fail when `item` is missing/falsy!
            ConditionExpr::compound(
                ConditionExpr::identifier("item"),
                LogicalOperator::And,
                ConditionExpr::predicate("item.count", ComparisonOperator::GreaterThan, "0"),
            ),
            // Short-circuit OR: missing `item.count` must NOT fail when `a` is truthy!
            ConditionExpr::compound(
                ConditionExpr::identifier("a"),
                LogicalOperator::Or,
                ConditionExpr::predicate("item.count", ComparisonOperator::Equal, "3"),
            ),
            // Nested negation over compound: !(a && b)
            ConditionExpr::negated(ConditionExpr::compound(
                ConditionExpr::identifier("a"),
                LogicalOperator::And,
                ConditionExpr::identifier("b"),
            )),
            // Right-nested compound: a && (b && c)
            ConditionExpr::compound(
                ConditionExpr::identifier("a"),
                LogicalOperator::And,
                ConditionExpr::compound(
                    ConditionExpr::identifier("b"),
                    LogicalOperator::And,
                    ConditionExpr::identifier("c"),
                ),
            ),
            // Boolean literal `true` does not resolve state key "true"
            ConditionExpr::identifier("true"),
            ConditionExpr::identifier("false"),
            // Mixed operators error
            ConditionExpr::compound(
                ConditionExpr::compound(
                    ConditionExpr::identifier("a"),
                    LogicalOperator::And,
                    ConditionExpr::identifier("b"),
                ),
                LogicalOperator::Or,
                ConditionExpr::identifier("c"),
            ),
        ];

        for state in &states {
            for cond in &cases {
                let expected = evaluate(cond, state);
                let actual = eval_via_wup2(cond, state);
                assert_eq!(
                    actual.as_ref().ok(),
                    expected.as_ref().ok(),
                    "ok mismatch for {cond:?} on {state}"
                );
                assert_eq!(
                    actual.as_ref().err().map(ToString::to_string),
                    expected.as_ref().err().map(ToString::to_string),
                    "err mismatch for {cond:?} on {state}"
                );
            }
        }
    }

    #[test]
    fn test_bytecode_rejects_malformed_zero_and_oob_skip_jumps() {
        let strings = StringPool::default();
        let bad_tapes: &[&[u8]] = &[
            &[COND_OP_LIT_FALSE, COND_OP_AND_SKIP, 50],
            &[COND_OP_LIT_TRUE, COND_OP_AND_SKIP, 50],
            &[COND_OP_LIT_FALSE, COND_OP_AND_SKIP, 0],
            &[COND_OP_LIT_TRUE, COND_OP_OR_SKIP, 50],
            &[COND_OP_LIT_FALSE, COND_OP_OR_SKIP, 0],
        ];
        for tape in bad_tapes {
            assert!(
                matches!(
                    evaluate_bytecode_with_state_resolver(tape, &strings, |_| None),
                    Err(ExpressionError::Evaluation(_))
                ),
                "malformed jump tape {tape:?} must return Evaluation error"
            );
        }
    }

    #[test]
    fn test_bytecode_single_ident_and_negated_ident_fast_paths_and_multibyte_varint() {
        use std::collections::HashMap;
        use webui_protocol::{
            CompactOp, CompactProtocol, FragmentList, WebUIFragment, WebUIProtocol,
        };

        // Add >130 distinct strings so at least one identifier uses a 2-byte varint ID (>= 128).
        let mut frags = HashMap::new();
        let mut ops = Vec::new();
        for i in 0..140 {
            ops.push(WebUIFragment::raw(format!("s{i:03}")));
        }
        ops.push(WebUIFragment::if_cond(
            ConditionExpr::identifier("flag"),
            "body",
        ));
        ops.push(WebUIFragment::if_cond(
            ConditionExpr::negated(ConditionExpr::identifier("flag")),
            "body",
        ));
        ops.push(WebUIFragment::if_cond(
            ConditionExpr::identifier("zzz_late_1"),
            "body",
        ));
        ops.push(WebUIFragment::if_cond(
            ConditionExpr::negated(ConditionExpr::identifier("zzz_late_2")),
            "body",
        ));
        frags.insert(
            "entry".to_string(),
            FragmentList {
                fragments: ops,
                contains_boundary: false,
            },
        );
        frags.insert(
            "body".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("ok")],
                contains_boundary: false,
            },
        );
        let compact = CompactProtocol::from_ir(&WebUIProtocol::new(frags)).expect("lower");
        let slot = compact.named_root("entry").expect("entry");
        let conds: Vec<&[u8]> = compact
            .body
            .slot_ops(slot.0 as usize)
            .iter()
            .filter_map(|op| match *op {
                CompactOp::IfCond { cond, .. } => compact.body.cond_slice(cond),
                _ => None,
            })
            .collect();
        assert_eq!(conds.len(), 4);
        assert!(
            conds[2].len() >= 3,
            "expected multi-byte varint for >128 pool string, got {:?}",
            conds[2]
        );
        let state = test_json!({ "flag": true, "zzz_late_1": true, "zzz_late_2": true });
        let expected = [true, false, true, false];
        for (tape, want) in conds.iter().zip(expected) {
            assert_eq!(
                evaluate_bytecode_with_state_resolver(tape, &compact.body.strings, |p| {
                    find_state_by_dotted_path(p, &state)
                })
                .expect("eval"),
                want
            );
        }
    }

    #[test]
    fn u64_literals_above_i64_max_preserve_exact_equality_and_f64_ordering() {
        use std::collections::HashMap;
        use webui_protocol::{
            CompactOp, CompactProtocol, FragmentList, WebUIFragment, WebUIProtocol,
        };

        let eval_all_paths = |cond: &ConditionExpr, json: &str| -> Result<bool> {
            let value: Value = serde_json::from_str(json).expect("parse json");
            let mut tape_buf = webui_state::JsonTapeBuf::new();
            let tape = tape_buf.parse(json).expect("parse tape");

            let mut frags = HashMap::new();
            frags.insert(
                "entry".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::if_cond(cond.clone(), "body")],
                    contains_boundary: false,
                },
            );
            frags.insert("body".to_string(), FragmentList::default());
            let compact = CompactProtocol::from_ir(&WebUIProtocol::new(frags)).expect("lower");
            let slot = compact.named_root("entry").expect("entry");
            let CompactOp::IfCond { cond: cid, .. } = compact.body.slot_ops(slot.0 as usize)[0]
            else {
                panic!("expected IfCond");
            };
            let bc = compact.body.cond_slice(cid).expect("cond tape");

            let res_val = evaluate(cond, &value);
            let res_tape = evaluate_state(cond, &tape);
            let res_bc = evaluate_bytecode_with_state_resolver(bc, &compact.body.strings, |p| {
                find_state_by_dotted_path(p, &tape)
            });

            assert_eq!(
                res_val.as_ref().ok(),
                res_tape.as_ref().ok(),
                "value vs tape ok mismatch for {cond:?}"
            );
            assert_eq!(
                res_val.is_err(),
                res_tape.is_err(),
                "value vs tape err mismatch for {cond:?}"
            );
            assert_eq!(
                res_val.as_ref().ok(),
                res_bc.as_ref().ok(),
                "value vs bytecode ok mismatch for {cond:?}"
            );
            assert_eq!(
                res_val.is_err(),
                res_bc.is_err(),
                "value vs bytecode err mismatch for {cond:?}"
            );
            res_val
        };

        let json = r#"{
            "maxU64": 18446744073709551615,
            "maxU64Minus1": 18446744073709551614,
            "pow63": 9223372036854775808,
            "pow63Plus1": 9223372036854775809,
            "pow63Float": 9223372036854775808.0,
            "pow64Float": 18446744073709551616.0,
            "maxI64": 9223372036854775807,
            "minI64": -9223372036854775808,
            "negOne": -1,
            "zero": 0,
            "negZero": -0.0,
            "hugeFloat": 1e20
        }"#;

        let cases = [
            // Exact u64::MAX equality and inequality
            (
                "maxU64",
                ComparisonOperator::Equal,
                "18446744073709551615",
                true,
            ),
            (
                "maxU64",
                ComparisonOperator::NotEqual,
                "18446744073709551615",
                false,
            ),
            (
                "maxU64",
                ComparisonOperator::Equal,
                "00018446744073709551615",
                true,
            ),
            (
                "maxU64",
                ComparisonOperator::Equal,
                "18446744073709551614",
                false,
            ),
            (
                "maxU64",
                ComparisonOperator::NotEqual,
                "18446744073709551614",
                true,
            ),
            (
                "maxU64Minus1",
                ComparisonOperator::Equal,
                "18446744073709551614",
                true,
            ),
            (
                "maxU64",
                ComparisonOperator::Equal,
                "18446744073709551616",
                false,
            ),
            (
                "maxU64",
                ComparisonOperator::Equal,
                "18446744073709551616.0",
                false,
            ),
            (
                "pow64Float",
                ComparisonOperator::Equal,
                "18446744073709551615",
                false,
            ),
            (
                "pow64Float",
                ComparisonOperator::Equal,
                "18446744073709551616",
                true,
            ),
            // i64::MAX + 1 / i64::MAX + 2 boundary and ULP collision prevention
            (
                "pow63",
                ComparisonOperator::Equal,
                "9223372036854775808",
                true,
            ),
            (
                "pow63Plus1",
                ComparisonOperator::Equal,
                "9223372036854775809",
                true,
            ),
            (
                "pow63",
                ComparisonOperator::Equal,
                "9223372036854775809",
                false,
            ),
            (
                "pow63Float",
                ComparisonOperator::Equal,
                "9223372036854775808",
                true,
            ),
            (
                "pow63Float",
                ComparisonOperator::Equal,
                "9223372036854775809",
                false,
            ),
            (
                "pow63",
                ComparisonOperator::Equal,
                "9223372036854775808.0",
                true,
            ),
            // Signed boundaries and -0
            (
                "maxI64",
                ComparisonOperator::Equal,
                "9223372036854775807",
                true,
            ),
            (
                "maxI64",
                ComparisonOperator::Equal,
                "9223372036854775808",
                false,
            ),
            (
                "minI64",
                ComparisonOperator::Equal,
                "-9223372036854775808",
                true,
            ),
            (
                "negOne",
                ComparisonOperator::Equal,
                "18446744073709551615",
                false,
            ),
            ("zero", ComparisonOperator::Equal, "-0", true),
            ("negZero", ComparisonOperator::Equal, "0", true),
            // Ordered comparisons use IEEE 754 f64 per specs/expressions-and-state.md
            (
                "zero",
                ComparisonOperator::LessThan,
                "18446744073709551615",
                true,
            ),
            (
                "negOne",
                ComparisonOperator::LessThan,
                "9223372036854775808",
                true,
            ),
            (
                "maxU64",
                ComparisonOperator::LessThan,
                "18446744073709551615",
                false,
            ),
            (
                "maxU64",
                ComparisonOperator::LessThanOrEqual,
                "18446744073709551615",
                true,
            ),
            (
                "maxU64",
                ComparisonOperator::GreaterThan,
                "18446744073709551615",
                false,
            ),
            (
                "maxU64",
                ComparisonOperator::GreaterThanOrEqual,
                "18446744073709551615",
                true,
            ),
            (
                "hugeFloat",
                ComparisonOperator::GreaterThan,
                "18446744073709551615",
                true,
            ),
        ];

        for (left, op, right, expected) in cases {
            let cond = ConditionExpr::predicate(left, op, right);
            assert_eq!(
                eval_all_paths(&cond, json).expect("evaluate predicate"),
                expected,
                "failed for `{left} {op:?} {right}`"
            );
        }

        // Non-finite overflow literals (> f64::MAX) must fail cleanly with TypeError
        let huge_400 = "9".repeat(400);
        for overflow_lit in ["1e309", huge_400.as_str()] {
            let cond = ConditionExpr::predicate("maxU64", ComparisonOperator::Equal, overflow_lit);
            assert!(
                matches!(
                    eval_all_paths(&cond, json),
                    Err(ExpressionError::TypeError(_))
                ),
                "expected TypeError for non-finite literal `{overflow_lit}`"
            );
        }
    }
}
