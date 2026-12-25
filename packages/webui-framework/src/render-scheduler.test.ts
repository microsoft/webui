// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import fc from 'fast-check';
import {
  destroyRenderWork,
  finishRenderWork,
  MOUNT_WORK,
  queueRenderWork,
  renderWork,
  whenRendered,
} from './render-completion.js';
import {
  batchingRender,
  enqueueRender,
  finishRender,
  flush,
  flushRender,
  pendingRenders,
  RENDER,
  RENDER_PENDING,
} from './render-scheduler.js';

const enterRenderWork = (element: Element) => renderWork?.n(element);
const leaveRenderWork = (element: Element, previous: ReturnType<typeof enterRenderWork>) =>
  renderWork?.l(element, previous);
const disconnectRenderWork = (element: Element) => renderWork?.c(element);

Object.defineProperty(globalThis, 'HTMLElement', {
  value: class {},
  configurable: true,
});

class Target extends HTMLElement {
  parent: Target | null = null;
  override get parentNode(): Target | null { return this.parent; }
  override get isConnected(): boolean { return true; }
  override getRootNode(): Node { return this; }
  override contains(other: Node | null): boolean { return other === this; }
  [RENDER_PENDING] = 0;
  run = (): void => {};
  [RENDER](): void {
    try { this.run(); } finally { finishRender(this); }
  }
}

test('one microtask drains a thousand independently queued components', () => {
  withQueue(queued => {
    let rendered = 0;
    for (let i = 0; i < 1000; i++) {
      const target = new Target();
      target.run = () => { rendered++; };
      enqueueRender(target);
    }
    assert.equal(queued.length, 1);
    queued.shift()?.();
    assert.equal(rendered, 1000);
  });
});

function withQueue(check: (queued: VoidFunction[]) => void): void {
  const original = globalThis.queueMicrotask;
  const queued: VoidFunction[] = [];
  globalThis.queueMicrotask = callback => { queued.push(callback); };
  try {
    check(queued);
    assert.equal(pendingRenders.length, 0);
    assert.equal(queued.length, 0);
  } finally {
    while (queued.length) queued.shift()?.();
    globalThis.queueMicrotask = original;
  }
}

test('one drain coalesces writes and processes cascading jobs in FIFO order', () => {
  withQueue(queued => {
    const root = new Target();
    const sibling = new Target();
    const child = new Target();
    const order: string[] = [];
    root.run = () => {
      order.push('root');
      enqueueRender(child);
    };
    sibling.run = () => { order.push('sibling'); };
    child.run = () => { order.push('child'); };
    for (let i = 0; i < 1000; i++) enqueueRender(root);
    enqueueRender(sibling);
    assert.equal(queued.length, 1);
    queued.shift()?.();
    assert.deepEqual(order, ['root', 'sibling', 'child']);
    assert.equal(root[RENDER_PENDING], 0);
    assert.equal(child[RENDER_PENDING], 0);
  });
});

test('a synchronous host flush cancels its stale slot before a new generation', () => {
  withQueue(queued => {
    const first = new Target();
    const second = new Target();
    const order: string[] = [];
    first.run = () => { order.push('first'); };
    second.run = () => { order.push('second'); };
    enqueueRender(first);
    enqueueRender(second);
    flushRender(first);
    enqueueRender(first);
    assert.equal(queued.length, 1);
    queued.shift()?.();
    assert.deepEqual(order, ['first', 'second', 'first']);
  });
});

test('a synchronous host flush temporarily leaves batching and restores it after failure', () => {
  withQueue(queued => {
    const root = new Target();
    const child = new Target();
    const failure = new Error('synchronous render failed');
    root.run = () => {
      assert.equal(batchingRender, true);
      enqueueRender(child);
      child.run = () => {
        assert.equal(batchingRender, false);
        throw failure;
      };
      assert.throws(() => flushRender(child), error => error === failure);
      assert.equal(batchingRender, true);
    };
    assert.equal(batchingRender, false);
    enqueueRender(root);
    queued.shift()?.();
    assert.equal(batchingRender, false);
  });
});

test('a failed job reports its error and schedules every remaining job', () => {
  withQueue(queued => {
    const failed = new Target();
    const sibling = new Target();
    const child = new Target();
    const error = new Error('render failed');
    const order: string[] = [];
    failed.run = () => {
      enqueueRender(child);
      throw error;
    };
    sibling.run = () => { order.push('sibling'); };
    child.run = () => { order.push('child'); };
    enqueueRender(failed);
    enqueueRender(sibling);
    assert.throws(() => queued.shift()?.(), value => value === error);
    assert.equal(queued.length, 1);
    queued.shift()?.();
    assert.deepEqual(order, ['sibling', 'child']);
  });
});

test('the same drain finishes consequences before later application microtasks', () => {
  withQueue(queued => {
    const root = new Target();
    const child = new Target();
    const order: string[] = [];
    root.run = () => {
      order.push('root');
      enqueueRender(child);
    };
    child.run = () => { order.push('child'); };
    enqueueRender(root);
    queueMicrotask(() => { order.push('application'); });
    queued.shift()?.();
    assert.deepEqual(order, ['root', 'child']);
    queued.shift()?.();
    assert.deepEqual(order, ['root', 'child', 'application']);
  });
});

test('a captured write enrolls a job already queued independently after sealing', async () => {
  const root = new Target();
  const child = new Target();
  const leaf = new Target();
  child.parent = root;
  leaf.parent = child;
  child.run = () => { queueRenderWork(leaf, MOUNT_WORK); };
  queueRenderWork(root, MOUNT_WORK);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  await Promise.resolve();
  enqueueRender(child);
  const previous = enterRenderWork(root);
  enqueueRender(child);
  finishRenderWork(root, MOUNT_WORK);
  leaveRenderWork(root, previous);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderWork(leaf, MOUNT_WORK);
  await waiting;
});

test('queued membership abandons a boundary when a target leaves the captured scope', async () => {
  const root = new Target();
  const child = new Target();
  child.parent = root;
  enqueueRender(child);
  let settled = false;
  void whenRendered(root).then(() => { settled = true; }, () => { settled = true; });
  child.parent = null;
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(settled, false);
});

test('moving queued work abandons only the boundary it leaves', async () => {
  const root = new Target();
  const elsewhere = new Target();
  const child = new Target();
  const leaf = new Target();
  child.parent = root;
  leaf.parent = child;
  child.run = () => { queueRenderWork(leaf, MOUNT_WORK); };
  enqueueRender(child);
  let outerSettled = false;
  void whenRendered(root).then(() => { outerSettled = true; }, () => { outerSettled = true; });
  let innerFinished = false;
  const inside = whenRendered(child).then(() => { innerFinished = true; });
  child.parent = elsewhere;
  await Promise.resolve();
  assert.equal(innerFinished, false);
  finishRenderWork(leaf, MOUNT_WORK);
  await inside;
  assert.equal(outerSettled, false);
});

test('a failed scope check retries unattempted work and reports the error', async () => {
  const error = new Error('scope check failed');
  let first: Promise<void> | undefined;
  withQueue(queued => {
    const root = new Target();
    class ThrowsOnCheck extends Target {
      private throwOnRead = true;
      override get isConnected(): boolean {
        if (this.throwOnRead) {
          this.throwOnRead = false;
          throw error;
        }
        return true;
      }
    }
    const child = new ThrowsOnCheck();
    child.parent = root;
    let runs = 0;
    child.run = () => { runs++; };
    try {
      enqueueRender(child);
      first = whenRendered(root);
      void first.catch(() => {});
      assert.throws(() => queued.shift()?.(), value => value === error);
      assert.notEqual(child[RENDER_PENDING], 0);
      while (queued.length) queued.shift()?.();
      assert.equal(runs, 1);
      assert.equal(child[RENDER_PENDING], 0);
    } finally {
      disconnectRenderWork(root);
      destroyRenderWork(child);
    }
  });
  assert.ok(first);
  await assert.rejects(first, value => value === error);
});

test('a boundary opened within a render captures subsequent coalesced child work', async () => {
  const root = new Target();
  const child = new Target();
  const leaf = new Target();
  child.parent = root;
  leaf.parent = child;
  let inner: Promise<void> | undefined;
  root.run = () => {
    enqueueRender(child);
    inner = whenRendered(child);
    enqueueRender(child);
  };
  child.run = () => { queueRenderWork(leaf, MOUNT_WORK); };
  enqueueRender(root);
  const outer = whenRendered(root);
  let finished = 0;
  await Promise.resolve();
  void outer.then(() => { finished++; });
  void inner!.then(() => { finished++; });
  await Promise.resolve();
  assert.equal(finished, 0);
  finishRenderWork(leaf, MOUNT_WORK);
  await Promise.all([outer, inner]);
  assert.equal(finished, 2);
});

test('flush() is a no-op when empty and drains cascading FIFO work synchronously', () => {
  withQueue(queued => {
    flush();
    assert.equal(queued.length, 0);
    assert.equal(batchingRender, false);

    const root = new Target();
    const sibling = new Target();
    const child = new Target();
    const order: string[] = [];
    root.run = () => {
      assert.equal(batchingRender, true);
      order.push('root');
      enqueueRender(child);
    };
    sibling.run = () => { order.push('sibling'); };
    child.run = () => { order.push('child'); };

    enqueueRender(root);
    enqueueRender(sibling);
    assert.equal(queued.length, 1);

    flush();
    assert.deepEqual(order, ['root', 'sibling', 'child']);
    assert.equal(batchingRender, false);
    assert.equal(pendingRenders.length, 0);
    assert.equal(root[RENDER_PENDING], 0);
    assert.equal(sibling[RENDER_PENDING], 0);
    assert.equal(child[RENDER_PENDING], 0);

    // Subsequent enqueue + flush in the same turn reuses the single microtask.
    enqueueRender(root);
    assert.equal(queued.length, 1);
    flush();
    assert.deepEqual(order, ['root', 'sibling', 'child', 'root', 'child']);

    // An un-flushed write still drains when the trailing microtask runs.
    enqueueRender(sibling);
    assert.equal(queued.length, 1);
    queued.shift()?.();
    assert.deepEqual(order, ['root', 'sibling', 'child', 'root', 'child', 'sibling']);

    // After the microtask completes, scheduled is reset for future turns.
    enqueueRender(child);
    assert.equal(queued.length, 1);
    queued.shift()?.();
    assert.deepEqual(order, ['root', 'sibling', 'child', 'root', 'child', 'sibling', 'child']);
  });
});

test('re-entrant flush() inside an active drain preserves active RENDER_PENDING slots', () => {
  withQueue(queued => {
    const first = new Target();
    const second = new Target();
    const late = new Target();
    const order: string[] = [];
    first.run = () => {
      order.push('first:start');
      // Drain `second` re-entrantly while `first` still holds slot 1.
      flush();
      // Enqueue `late` before `first` calls finishRender(first): slot 1 must not be reused.
      enqueueRender(late);
      order.push('first:end');
    };
    second.run = () => { order.push('second'); };
    late.run = () => { order.push('late'); };

    enqueueRender(first);
    enqueueRender(second);
    flush();
    assert.deepEqual(order, ['first:start', 'second', 'first:end', 'late']);
    assert.equal(first[RENDER_PENDING], 0);
    assert.equal(second[RENDER_PENDING], 0);
    assert.equal(late[RENDER_PENDING], 0);
    assert.equal(pendingRenders.length, 0);
    queued.shift()?.();
  });
});

test('re-entrant flush() inside flushRender() skips the executing host and drains siblings', () => {
  withQueue(queued => {
    const host = new Target();
    const sibling = new Target();
    let hostRuns = 0;
    const order: string[] = [];
    host.run = () => {
      hostRuns++;
      order.push('host:start');
      assert.equal(batchingRender, false);
      flush();
      assert.equal(batchingRender, false);
      order.push('host:end');
    };
    sibling.run = () => {
      assert.equal(batchingRender, true);
      order.push('sibling');
    };

    enqueueRender(host);
    enqueueRender(sibling);
    flushRender(host);
    assert.equal(hostRuns, 1);
    assert.deepEqual(order, ['host:start', 'sibling', 'host:end']);
    assert.equal(batchingRender, false);
    assert.equal(pendingRenders.length, 0);
    queued.shift()?.();
  });
});

test('flush() isolates throwing targets and keeps remaining work runnable via flush() or microtask', () => {
  withQueue(queued => {
    const failed = new Target();
    const sibling = new Target();
    const child = new Target();
    const boom = new Error('sync flush failed');
    const order: string[] = [];
    failed.run = () => {
      enqueueRender(child);
      throw boom;
    };
    sibling.run = () => { order.push('sibling'); };
    child.run = () => { order.push('child'); };

    enqueueRender(failed);
    enqueueRender(sibling);
    assert.throws(() => flush(), error => error === boom);
    assert.equal(batchingRender, false);
    assert.equal(failed[RENDER_PENDING], 0);
    assert.equal(queued.length, 1);

    // A follow-up synchronous flush drains remaining work cleanly.
    flush();
    assert.deepEqual(order, ['sibling', 'child']);
    assert.equal(pendingRenders.length, 0);
    queued.shift()?.();

    // And if the caller does not call flush() again, the microtask still drains remaining work.
    order.length = 0;
    enqueueRender(failed);
    enqueueRender(sibling);
    assert.throws(() => flush(), error => error === boom);
    queued.shift()?.();
    assert.deepEqual(order, ['sibling', 'child']);
  });
});

test('error thrown inside re-entrant flush() recovers whether caught or uncaught', () => {
  withQueue(queued => {
    const outer = new Target();
    const failing = new Target();
    const tail = new Target();
    const boom = new Error('nested flush error');
    const order: string[] = [];

    failing.run = () => { throw boom; };
    tail.run = () => { order.push('tail'); };

    // Case 1: outer catches the error from re-entrant flush(); outer drain finishes `tail`.
    outer.run = () => {
      order.push('outer');
      assert.throws(() => flush(), error => error === boom);
    };
    enqueueRender(outer);
    enqueueRender(failing);
    enqueueRender(tail);
    flush();
    assert.deepEqual(order, ['outer', 'tail']);
    queued.shift()?.();

    // Case 2: outer lets the error propagate; trailing microtask still runs `tail`.
    order.length = 0;
    outer.run = () => {
      order.push('outer');
      flush();
    };
    enqueueRender(outer);
    enqueueRender(failing);
    enqueueRender(tail);
    assert.throws(() => queued.shift()?.(), error => error === boom);
    assert.equal(queued.length, 1);
    queued.shift()?.();
    assert.deepEqual(order, ['outer', 'tail']);
  });
});

test('flush() settles synchronous work while preserving async whenRendered() waits and error propagation', async () => {
  const root = new Target();
  const child = new Target();
  child.parent = root;
  let rendered = 0;
  root.run = () => {
    rendered++;
    queueRenderWork(child, MOUNT_WORK);
  };

  enqueueRender(root);
  const wait = whenRendered(root);
  let resolved = false;
  void wait.then(() => { resolved = true; });
  flush();
  assert.equal(rendered, 1);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(resolved, false, 'whenRendered must still wait for async MOUNT_WORK started during flush()');
  finishRenderWork(child, MOUNT_WORK);
  await wait;
  assert.equal(resolved, true);

  // A failure inside flush() propagates synchronously AND rejects an active whenRendered().
  const failure = new Error('flush render error');
  root.run = () => {
    renderWork?.x(root, failure);
    throw failure;
  };
  enqueueRender(root);
  const failedWait = whenRendered(root);
  void failedWait.catch(() => {});
  assert.throws(() => flush(), error => error === failure);
  await assert.rejects(failedWait, error => error === failure);
});

test('flushRender(host, invoke) clears active queue slot and protects SSR replay from re-entrant flush()', () => {
  withQueue(queued => {
    const host = new Target();
    const sibling = new Target();
    let defaultRenderCalls = 0;
    let replayCalls = 0;
    const order: string[] = [];
    host.run = () => { defaultRenderCalls++; };
    sibling.run = () => { order.push('sibling'); };

    enqueueRender(host);
    enqueueRender(sibling);
    flushRender(host, () => {
      replayCalls++;
      order.push('replay:start');
      // Re-entrant flush() during replay must NOT re-enter host[RENDER]() with default flags.
      flush();
      finishRender(host);
      order.push('replay:end');
    });

    assert.equal(replayCalls, 1);
    assert.equal(defaultRenderCalls, 0);
    assert.deepEqual(order, ['replay:start', 'sibling', 'replay:end']);
    assert.equal(host[RENDER_PENDING], 0);
    assert.equal(sibling[RENDER_PENDING], 0);
    assert.equal(pendingRenders.length, 0);
    queued.shift()?.();
  });
});

test('large batch of 1,000 re-entrant flush() calls stays stack-bounded and commits every host', () => {
  withQueue(queued => {
    const total = 1000;
    let rendered = 0;
    let activeDepth = 0;
    let maxDepth = 0;
    for (let i = 0; i < total; i++) {
      const target = new Target();
      target.run = () => {
        activeDepth++;
        if (activeDepth > maxDepth) maxDepth = activeDepth;
        try {
          rendered++;
          flush();
        } finally {
          activeDepth--;
        }
      };
      enqueueRender(target);
    }

    flush();
    assert.equal(rendered, total, 'every queued host must commit without RangeError');
    assert.ok(maxDepth <= 33, `expected bounded re-entrant depth, observed ${maxDepth}`);
    assert.equal(batchingRender, false);
    assert.equal(pendingRenders.length, 0);
    queued.shift()?.();
  });
});

test('stateful fast-check model verifies scheduler invariants across nested flush, flushRender, and failures', () => {
  type Action =
    | { kind: 'enqueue'; id: number; reentrantFlush: boolean; reentrantEnqueue: number | null; fail: boolean; catchNested: boolean }
    | { kind: 'flush' }
    | { kind: 'flushRender'; id: number }
    | { kind: 'tick' };

  const arbAction: fc.Arbitrary<Action> = fc.oneof(
    fc.record({
      kind: fc.constant('enqueue' as const),
      id: fc.integer({ min: 0, max: 3 }),
      reentrantFlush: fc.boolean(),
      reentrantEnqueue: fc.option(fc.integer({ min: 0, max: 3 }), { nil: null }),
      fail: fc.boolean(),
      catchNested: fc.boolean(),
    }),
    fc.constant({ kind: 'flush' as const }),
    fc.record({ kind: fc.constant('flushRender' as const), id: fc.integer({ min: 0, max: 3 }) }),
    fc.constant({ kind: 'tick' as const }),
  );

  fc.assert(
    fc.property(fc.array(arbAction, { minLength: 1, maxLength: 35 }), actions => {
      withQueue(queued => {
        const targets = Array.from({ length: 4 }, () => new Target());
        const checkInvariants = () => {
          const seen = new Set<Element>();
          let liveCount = 0;
          for (let i = 0; i < pendingRenders.length; i++) {
            const el = pendingRenders[i];
            if (!el) continue;
            assert.equal(seen.has(el), false, 'NoDuplicateSlots violated');
            seen.add(el);
            assert.equal(el[RENDER_PENDING], i + 1, 'slot index must match RENDER_PENDING');
            liveCount++;
          }
          if (liveCount > 0) {
            assert.ok(queued.length >= 1, 'DirtyImpliesScheduled violated');
          }
          assert.ok(queued.length <= 1, 'never schedule more than one pending drain microtask');
        };

        for (const action of actions) {
          if (action.kind === 'enqueue') {
            const target = targets[action.id];
            const boom = new Error('fc render fail');
            let ranOnce = false;
            target.run = () => {
              if (ranOnce) return;
              ranOnce = true;
              if (action.reentrantEnqueue !== null && action.reentrantEnqueue !== action.id) {
                enqueueRender(targets[action.reentrantEnqueue]);
              }
              if (action.reentrantFlush) {
                if (action.catchNested) {
                  try { flush(); } catch { /* expected */ }
                } else {
                  flush();
                }
              }
              if (action.fail) throw boom;
            };
            enqueueRender(target);
          } else if (action.kind === 'flush') {
            try { flush(); } catch { /* expected */ }
          } else if (action.kind === 'flushRender') {
            const target = targets[action.id];
            if (target[RENDER_PENDING]) {
              try { flushRender(target); } catch { /* expected */ }
            }
          } else if (queued.length) {
            try { queued.shift()?.(); } catch { /* expected */ }
          }
          assert.equal(batchingRender, false, 'batchingRender must always restore after top-level op');
          checkInvariants();
        }

        // Drain all remaining microtasks; every host must settle and compact cleanly.
        let guard = 0;
        while (queued.length) {
          assert.ok(++guard < 200, 'drain must terminate');
          try { queued.shift()?.(); } catch { /* expected */ }
        }
        assert.equal(pendingRenders.length, 0, 'IdleImpliesCompacted violated');
        assert.equal(batchingRender, false);
        for (const t of targets) assert.equal(t[RENDER_PENDING], 0);
      });
    }),
    { numRuns: 250, seed: 0x0f10_5400 },
  );
});


