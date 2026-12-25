// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { beforeEach, describe, test } from 'node:test';

import type { BoundaryBootstrap } from './streaming-protocol.js';
import {
  clearRangeState,
  resolveRangeState,
} from './streaming-record-state.js';

function payload(
  value: Omit<BoundaryBootstrap, 'componentStyles' | 'declarationId'>,
): BoundaryBootstrap {
  return {
    declarationId: 0,
    componentStyles: {} as BoundaryBootstrap['componentStyles'],
    ...value,
  };
}

describe('streaming range state references', () => {
  beforeEach(clearRangeState);

  test('reuses an exact prior projection without aliasing component state', () => {
    const first = resolveRangeState(
      payload({ state: { todos: [{ id: 1 }] } }),
      0,
    );
    const second = resolveRangeState(payload({ stateRef: 0 }), 1);

    assert.deepEqual(second, first);
    assert.notStrictEqual(second, first);
    assert.notStrictEqual(second?.todos, first?.todos);
    const firstTodos = first?.todos as Array<{ id: number }>;
    firstTodos[0].id = 9;
    assert.deepEqual(second, { todos: [{ id: 1 }] });
  });

  test('applies a top-level delta without mutating the referenced state', () => {
    const first = resolveRangeState(
      payload({ state: { todos: [{ id: 1 }] } }),
      0,
    );
    const second = resolveRangeState(
      payload({ stateRef: 0, stateDelta: { toolbar: { active: true } } }),
      2,
    );

    assert.deepEqual(first, { todos: [{ id: 1 }] });
    assert.deepEqual(second, {
      todos: [{ id: 1 }],
      toolbar: { active: true },
    });
  });

  test('reuses an earlier non-empty range record across intervening empty records (OOO patches)', () => {
    resolveRangeState(payload({ state: { todos: [{ id: 1 }] } }), 0);
    resolveRangeState(payload({ state: {} }), 1);
    resolveRangeState(payload({}), 2);
    const deferred = resolveRangeState(
      payload({ stateRef: 0, stateDelta: { summary: { count: 1 } } }),
      3,
    );
    assert.deepEqual(deferred, {
      todos: [{ id: 1 }],
      summary: { count: 1 },
    });
  });

  test('bounds history to the single most recent non-empty range record and rejects superseded refs', () => {
    resolveRangeState(payload({ state: { a: 1 } }), 0);
    const merged = resolveRangeState(
      payload({ stateRef: 0, stateDelta: { b: 2 } }),
      1,
    );
    assert.deepEqual(merged, { a: 1, b: 2 });

    // Sequence 1 replaced sequence 0 as the sole retained reference base.
    assert.throws(
      () => resolveRangeState(payload({ stateRef: 0 }), 2),
      /has no prior range record/,
    );

    const chained = resolveRangeState(
      payload({ stateRef: 1, stateDelta: { c: 3 } }),
      2,
    );
    assert.deepEqual(chained, { a: 1, b: 2, c: 3 });

    // A new non-empty complete projection also supersedes the previous base.
    resolveRangeState(payload({ state: { fresh: true } }), 3);
    assert.throws(
      () => resolveRangeState(payload({ stateRef: 2 }), 4),
      /has no prior range record/,
    );
    assert.deepEqual(
      resolveRangeState(payload({ stateRef: 3 }), 4),
      { fresh: true },
    );

    // An initial empty {} record never becomes a referenceable base.
    clearRangeState();
    assert.deepEqual(resolveRangeState(payload({ state: {} }), 0), {});
    assert.throws(
      () => resolveRangeState(payload({ stateRef: 0 }), 1),
      /has no prior range record/,
    );
  });

  test('ignores inherited enumerable Object.prototype properties when checking empty records', () => {
    const proto = Object.prototype as Record<string, unknown>;
    Object.defineProperty(proto, '__webuiStreamingProtoTest', {
      value: { polluted: true },
      enumerable: true,
      configurable: true,
    });
    try {
      resolveRangeState(payload({ state: { shared: 'ok' } }), 0);
      resolveRangeState(payload({ state: {} }), 1);
      assert.deepEqual(
        resolveRangeState(payload({ stateRef: 0, stateDelta: { extra: 1 } }), 2),
        { shared: 'ok', extra: 1 },
      );
    } finally {
      delete proto.__webuiStreamingProtoTest;
    }
  });

  test('rejects missing, unknown, forward, and malformed references', () => {
    assert.throws(
      () => resolveRangeState(payload({ stateRef: 0 }), 1),
      /has no prior range record/,
    );

    clearRangeState();
    resolveRangeState(payload({ state: { a: 1 } }), 0);
    assert.throws(
      () => resolveRangeState(payload({ stateRef: 2 }), 1),
      /invalid streaming state reference/,
    );
    assert.throws(
      () => resolveRangeState(payload({ stateRef: 0, state: { a: 1 } }), 1),
      /must not include complete state/,
    );
    assert.throws(
      () =>
        resolveRangeState(
          payload({
            stateRef: 0,
            stateDelta: [] as unknown as Record<string, unknown>,
          }),
          1,
        ),
      /state delta must be an object/,
    );

    clearRangeState();
    resolveRangeState(payload({ state: { a: 1 } }), 0);
    assert.throws(
      () => resolveRangeState(payload({ stateRef: 1 }), 2),
      /has no prior range record/,
    );
  });

  test('releases the reference base on cancellation or reset', () => {
    resolveRangeState(payload({ state: { retained: true } }), 0);
    clearRangeState();

    assert.throws(
      () => resolveRangeState(payload({ stateRef: 0 }), 1),
      /has no prior range record/,
    );
  });
});
