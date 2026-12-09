// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { evaluateCondition } from './template-conditions.js';

test('condition plans use scoped values, collection truthiness, and short-circuit branches', () => {
  const scope = { ready: false, items: [], count: 2, limit: 1 };
  const table = ['count', 'limit', 'ready', 'items'] as const;
  const reads: string[] = [];
  const resolve = (idx: number, value: unknown) => {
    assert.equal(value, scope);
    const key = table[idx];
    reads.push(key);
    return scope[key];
  };
  assert.equal(evaluateCondition([[0], [3]], resolve, scope), false);
  assert.equal(evaluateCondition([[1], [3]], resolve, scope), true);

  // ready && count > limit: the left term jumps directly to false when absent.
  const plan = [9, 0, 1, -2, -1, 0, 2, false, 0, -1];
  const paths = [0, 1, 2];
  assert.equal(evaluateCondition([plan, paths], resolve, scope), false);
  assert.deepEqual(reads, ['items', 'items', 'ready']);
  scope.ready = true;
  assert.equal(evaluateCondition([plan, paths], resolve, scope), true);
  assert.deepEqual(reads.slice(3), ['ready', 'count', 'limit']);
});

test('a malformed condition cannot loop or fall through as a successful evaluation', () => {
  for (const plan of [[0, 0, false, 0, -1], [2], [16, 0, false], [8, 0, 0], [1.5, 0, 0]]) {
    assert.throws(() => evaluateCondition([plan, [0]], () => true, undefined),
      /Invalid compiled condition plan/);
  }
});

test('a negated nested disjunction follows the compiler’s short-circuit branches', () => {
  // !(visible || (enabled || !ready))
  const plan = [0, 0, false, -2, -1, 0, 1, false, -1, 0, 0, 2, false, -1, 1];
  const table = ['ready', 'enabled', 'visible'] as const;
  const paths = [0, 1, 2];
  for (const [scope, expected, reads] of [
    [{ visible: true, enabled: false, ready: true }, false, ['visible']],
    [{ visible: false, enabled: true, ready: true }, false, ['visible', 'enabled']],
    [{ visible: false, enabled: false, ready: true }, true, ['visible', 'enabled', 'ready']],
    [{ visible: false, enabled: false, ready: false }, false, ['visible', 'enabled', 'ready']],
  ] as const) {
    const actualReads: string[] = [];
    assert.equal(evaluateCondition([plan, paths], idx => {
      const key = table[idx];
      actualReads.push(key);
      return scope[key];
    }, scope), expected);
    assert.deepEqual(actualReads, reads);
  }
});

test('comparison plans select literal and scoped path operands', () => {
  const cases = [
    [1, [false, true, false, true, false, true]],
    [2, [false, false, true, false, true, true]],
    [3, [true, false, false, true, true, false]],
  ] as const;
  for (const [i, op] of [1, 2, 3, 4, 5, 6].entries()) {
    for (const [value, expected] of cases) {
      const resolve = (idx: number) => idx === 0 ? value : 2;
      assert.equal(evaluateCondition([[op, 0, 2], [0]], resolve, undefined), expected[i]);
      assert.equal(evaluateCondition([[op | 8, 0, 1], [0, 1]], resolve, undefined), expected[i]);
    }
  }
});

test('compiled constants and negated comparisons terminate without following a fallthrough', () => {
  const resolve = () => 100;
  assert.equal(evaluateCondition([[7, 0, true], []], resolve, undefined), true);
  assert.equal(evaluateCondition([[7, 0, false, -1, -2], []], resolve, undefined), true);
  assert.equal(evaluateCondition([[3, 0, 100, -1, -2], [0]], resolve, undefined), false);
});
