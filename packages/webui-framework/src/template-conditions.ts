// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type {
  CompiledCondition,
  CompiledConditionFn,
  ConditionPlan,
  PathRef,
} from './template-types.js';

/** Coerce a resolved JSON condition operand using the server's truthiness rules. */
export function isConditionTruthy(value: unknown): boolean {
  if (typeof value !== 'object' || value === null) return !!value;
  return (Array.isArray(value) ? value.length : Object.keys(value).length) > 0;
}

type Resolver = Parameters<CompiledConditionFn>[0];

function isUnaryOp(op: unknown): boolean {
  return op === 0 || op === 1;
}

function isTestOp(op: unknown): op is number {
  return typeof op === 'number' && (op & 15) === op && op < 15 && op !== 8;
}

function indexIn(value: unknown, start: number, end: number): value is number {
  return Number.isInteger(value) && (value as number) >= start && (value as number) < end;
}

/** Run a compiler plan without allocating a stack or a closure per condition. */
export function evaluateCondition(condition: CompiledCondition, resolve: Resolver, scope: unknown): boolean {
  const plan = condition[0];
  if (typeof plan === 'function') return plan(resolve, scope, isConditionTruthy);
  const paths = condition[1];
  if (plan.length === 1) {
    const op = plan[0];
    if (!isUnaryOp(op)) throw invalidPlan();
    return isConditionTruthy(resolve(paths[0], scope)) !== (op === 1);
  }
  // Keep single tests out of the branching interpreter so hot callers can inline them.
  if (plan.length === 3) return evaluateTest(plan, 0, paths, resolve, scope);
  return evaluateBranches(plan, paths, resolve, scope);
}

function evaluateBranches(plan: ConditionPlan, paths: readonly PathRef[], resolve: Resolver, scope: unknown): boolean {
  // The compiler emits dependencies in reverse execution order. Each jump
  // points strictly backwards, or to one of the two terminal values.
  let node = plan.length / 5 - 1;
  for (;;) {
    const offset = node * 5;
    const result = evaluateTest(plan, offset, paths, resolve, scope);
    const next = plan[offset + (result ? 3 : 4)];
    if (next === -2 || next === -1) return next === -2;
    if (!indexIn(next, -2, node)) throw invalidPlan();
    node = next;
  }
}

function evaluateTest(plan: ConditionPlan, offset: number, paths: readonly PathRef[], resolve: Resolver, scope: unknown): boolean {
  const op = plan[offset];
  if (!isTestOp(op)) throw invalidPlan();
  const argument = plan[offset + 2];
  if (op === 7) return argument === true;
  const left = resolve(paths[plan[offset + 1] as number], scope);
  const right = op & 8 ? resolve(paths[argument as number], scope) : argument;
  // Preserve the compiler's existing browser coercion for comparisons.
  switch (op & 7) {
    case 0: return isConditionTruthy(left);
    case 1: return (left as number) > (right as number);
    case 2: return (left as number) < (right as number);
    case 3: return left == right;
    case 4: return left != right;
    case 5: return (left as number) >= (right as number);
    // 6 is the only remaining operator after validation and the constant case above.
    default: return (left as number) <= (right as number);
  }
}

function invalidPlan(): Error {
  return new Error('[WebUI] Invalid compiled condition plan. Rebuild templates.');
}
