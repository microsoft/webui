// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

/**
 * `lifecycle.ts` keeps its counters as module-level mutable state (by
 * design — see its own doc comment). Each test below imports it via a
 * unique query string so Node's ESM loader treats it as a fresh module
 * instance with its own state, instead of sharing counters across tests.
 */
async function freshLifecycle(): Promise<typeof import('./lifecycle.js')> {
  const lifecycle = await import(`./lifecycle.js?case=${Math.random()}`);
  lifecycle.installHydrationLifecycle();
  return lifecycle;
}

function withPerformanceAndWindow<T>(run: (dispatched: Event[]) => T): T {
  const previousPerformance = Object.getOwnPropertyDescriptor(globalThis, 'performance');
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const previousEvent = Object.getOwnPropertyDescriptor(globalThis, 'Event');
  const marks = new Set<string>();
  const dispatched: Event[] = [];

  class FakeEvent {
    type: string;
    constructor(type: string) {
      this.type = type;
    }
  }

  Object.defineProperty(globalThis, 'Event', { value: FakeEvent, configurable: true, writable: true });
  Object.defineProperty(globalThis, 'performance', {
    value: {
      mark(name: string) {
        marks.add(name);
      },
      // Mirrors the real Performance API: measuring against a mark that was
      // never placed throws — this is what makes the `if (started)` guard
      // in tryComplete() load-bearing for a component-less streaming page.
      measure(_name: string, start: string, end: string) {
        if (!marks.has(start) || !marks.has(end)) {
          throw new Error(`Failed to execute 'measure': the mark '${start}' does not exist`);
        }
      },
    },
    configurable: true,
    writable: true,
  });
  Object.defineProperty(globalThis, 'window', {
    value: {
      dispatchEvent(event: Event) {
        dispatched.push(event);
        return true;
      },
    },
    configurable: true,
    writable: true,
  });

  try {
    return run(dispatched);
  } finally {
    for (const [key, descriptor] of [
      ['performance', previousPerformance],
      ['window', previousWindow],
      ['Event', previousEvent],
    ] as const) {
      if (descriptor) {
        Object.defineProperty(globalThis, key, descriptor);
      } else {
        Reflect.deleteProperty(globalThis, key);
      }
    }
  }
}

describe('hydration lifecycle — non-streaming pages', () => {
  test('handles interactive documents before and after DOMContentLoaded', async () => {
    const previousDocumentConstructor = Object.getOwnPropertyDescriptor(globalThis, 'Document');
    const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
    const previousPerformance = Object.getOwnPropertyDescriptor(globalThis, 'performance');
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const previousEvent = Object.getOwnPropertyDescriptor(globalThis, 'Event');
    const dispatched: Event[] = [];
    let navigationEntries = [{ domContentLoadedEventStart: 1 }];
    const documentListeners = new Map<string, () => void>();
    const windowListeners = new Map<string, () => void>();

    class FakeDocument {
      querySelector(): null { return null; }
    }
    const fakeDocument = new FakeDocument() as FakeDocument & {
      readyState: DocumentReadyState;
      addEventListener(type: string, listener: () => void): void;
    };
    fakeDocument.readyState = 'interactive';
    fakeDocument.addEventListener = (type, listener) => {
      documentListeners.set(type, listener);
    };

    class FakeEvent {
      type: string;
      constructor(type: string) {
        this.type = type;
      }
    }

    Object.defineProperty(globalThis, 'Document', {
      value: FakeDocument,
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'document', {
      value: fakeDocument,
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'performance', {
      value: {
        getEntriesByType() {
          return navigationEntries;
        },
        mark() {},
        measure() {},
      },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'window', {
      value: {
        addEventListener(type: string, listener: () => void) {
          windowListeners.set(type, listener);
        },
        dispatchEvent(event: Event) {
          dispatched.push(event);
          return true;
        },
      },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'Event', {
      value: FakeEvent,
      configurable: true,
      writable: true,
    });

    try {
      const lifecycle = await freshLifecycle();
      assert.equal(lifecycle.isHydrationStartupPending(), false);
      lifecycle.hydrationStart();
      lifecycle.hydrationEnd();
      assert.equal(dispatched.length, 1);
      assert.equal(dispatched[0].type, 'webui:hydration-complete');
      assert.equal(documentListeners.size, 0);
      assert.equal(windowListeners.size, 0);

      dispatched.length = 0;
      navigationEntries = [];
      const startupLifecycle = await freshLifecycle();
      assert.equal(startupLifecycle.isHydrationStartupPending(), true);
      startupLifecycle.hydrationStart();
      startupLifecycle.hydrationEnd();
      assert.equal(dispatched.length, 0, 'interactive module startup must remain gated');
      assert.equal(documentListeners.has('DOMContentLoaded'), true);
      const loadListener = windowListeners.get('load');
      assert.ok(loadListener);

      loadListener();
      assert.equal(startupLifecycle.isHydrationStartupPending(), false);
      assert.equal(dispatched.length, 1);
      assert.equal(dispatched[0].type, 'webui:hydration-complete');
    } finally {
      for (const [key, descriptor] of [
        ['Document', previousDocumentConstructor],
        ['document', previousDocument],
        ['performance', previousPerformance],
        ['window', previousWindow],
        ['Event', previousEvent],
      ] as const) {
        if (descriptor) {
          Object.defineProperty(globalThis, key, descriptor);
        } else {
          Reflect.deleteProperty(globalThis, key);
        }
      }
    }
  });

  test('fires webui:hydration-complete once pending count reaches zero', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.hydrationStart();
      lifecycle.hydrationStart();
      assert.equal(dispatched.length, 0);
      lifecycle.hydrationEnd();
      assert.equal(dispatched.length, 0, 'must wait for every started component');
      lifecycle.hydrationEnd();
      assert.equal(dispatched.length, 1);
      assert.equal(dispatched[0].type, 'webui:hydration-complete');
    });
  });

  test('fires only once even if hydrationEnd is called again', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.hydrationStart();
      lifecycle.hydrationEnd();
      lifecycle.hydrationEnd();
      assert.equal(dispatched.length, 1);
      assert.equal(lifecycle.__getLifecycleStateForTests().pendingCount, 0);
    });
  });

  test('a synchronous batch retains completion until every queued root hydrates', async () => {
    const lifecycle = await import('./lifecycle.js');
    const { runHydrationBatch } = await import('./hydration-batch.js');
    lifecycle.__resetLifecycleForTests();
    withPerformanceAndWindow(dispatched => {
      const result = runHydrationBatch(() => {
        lifecycle.hydrationStart();
        lifecycle.hydrationEnd();
        assert.equal(dispatched.length, 0);
        runHydrationBatch(() => {
          lifecycle.hydrationStart();
          lifecycle.hydrationEnd();
        });
        assert.equal(dispatched.length, 0);
        return 42;
      });
      assert.equal(result, 42);
      assert.equal(dispatched.length, 1);
      assert.equal(lifecycle.__getLifecycleStateForTests().pendingCount, 0);
    });
  });

  test('empty and failed batches neither invent hydration nor leave a pending count', async () => {
    const lifecycle = await import('./lifecycle.js');
    const { runHydrationBatch } = await import('./hydration-batch.js');
    lifecycle.__resetLifecycleForTests();
    withPerformanceAndWindow(dispatched => {
      runHydrationBatch(() => {});
      const failure = new Error('definition failed');
      assert.throws(() => runHydrationBatch(() => { throw failure; }), failure);
      assert.equal(dispatched.length, 0);
      assert.equal(lifecycle.__getLifecycleStateForTests().pendingCount, 0);
      lifecycle.hydrationStart();
      lifecycle.hydrationEnd();
      assert.equal(dispatched.length, 1);
    });
  });
});

describe('hydration lifecycle — streaming gate', () => {
  test('does not fire once components finish if the terminal boundary has not committed', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();
      lifecycle.markBoundaryPending();
      lifecycle.hydrationStart();
      lifecycle.hydrationEnd();
      lifecycle.markBoundaryCommitted(false);
      assert.equal(dispatched.length, 0, 'non-terminal boundary commit must not complete hydration');
    });
  });

  test('fires once the terminal boundary commits with no pending boundaries left', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();

      lifecycle.markBoundaryPending();
      lifecycle.hydrationStart();
      lifecycle.hydrationEnd();
      lifecycle.markBoundaryCommitted(false);
      assert.equal(dispatched.length, 0);

      lifecycle.markBoundaryPending();
      lifecycle.markBoundaryCommitted(true);
      assert.equal(dispatched.length, 1);
      assert.equal(dispatched[0].type, 'webui:hydration-complete');
    });
  });

  test('waits for a still-pending boundary even after the terminal boundary commits', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();

      lifecycle.markBoundaryPending(); // boundary 0: still being walked
      lifecycle.markBoundaryPending(); // boundary 1 (terminal): commits first
      lifecycle.markBoundaryCommitted(true);
      assert.equal(dispatched.length, 0, 'boundary 0 has not finished committing yet');

      lifecycle.markBoundaryCommitted(false);
      assert.equal(dispatched.length, 1);
    });
  });

  test('a streaming page with no components reaches terminal without a start mark', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();
      lifecycle.markBoundaryPending();
      // No hydrationStart()/hydrationEnd() calls — no components on this page.
      assert.doesNotThrow(() => lifecycle.markBoundaryCommitted(true));
      assert.equal(dispatched.length, 1);
    });
  });

  test('unmatched completion signals do not underflow or open the gate', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();
      lifecycle.markBoundaryCommitted(true);
      lifecycle.settleLateActivation();

      const state = lifecycle.__getLifecycleStateForTests();
      assert.equal(state.pendingBoundaries, 0);
      assert.equal(state.pendingLateActivations, 0);
      assert.equal(state.terminalReached, false);
      assert.equal(dispatched.length, 0);
    });
  });
});

describe('hydration lifecycle — late activation gate', () => {
  test('does not fire while a late activation is still pending after terminal', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();

      // A boundary committed but one of its roots is waiting on a
      // not-yet-defined class, so the coordinator opened a late-activation.
      lifecycle.markBoundaryPending();
      lifecycle.markLateActivationPending();
      lifecycle.markBoundaryCommitted(true);
      assert.equal(dispatched.length, 0, 'terminal alone must not complete while a late activation is pending');

      // Once the class defines and its roots activate, completion fires.
      lifecycle.settleLateActivation();
      assert.equal(dispatched.length, 1);
      assert.equal(dispatched[0].type, 'webui:hydration-complete');
    });
  });

  test('waits for every distinct late activation before firing', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();

      lifecycle.markBoundaryPending();
      lifecycle.markLateActivationPending(); // tag A undefined
      lifecycle.markLateActivationPending(); // tag B undefined
      lifecycle.markBoundaryCommitted(true);
      assert.equal(dispatched.length, 0);

      lifecycle.settleLateActivation(); // A defines
      assert.equal(dispatched.length, 0, 'still waiting on the second undefined tag');

      lifecycle.settleLateActivation(); // B defines
      assert.equal(dispatched.length, 1);
    });
  });

  test('a late activation settling before terminal does not fire early', async () => {
    const lifecycle = await freshLifecycle();
    withPerformanceAndWindow((dispatched) => {
      lifecycle.beginStreamingGate();

      lifecycle.markBoundaryPending();
      lifecycle.markLateActivationPending();
      lifecycle.markBoundaryCommitted(false);
      lifecycle.settleLateActivation();
      assert.equal(dispatched.length, 0, 'terminal boundary has not committed yet');

      lifecycle.markBoundaryPending();
      lifecycle.markBoundaryCommitted(true);
      assert.equal(dispatched.length, 1);
    });
  });

  test('flushes pending post-hydration renders before dispatching webui:hydration-complete', async () => {
    // Renders queued during connectedCallback()/hydratedCallback() must flush BEFORE
    // webui:hydration-complete listeners (such as layout binders) run, so post-hydration
    // renders never overwrite attributes set by hydration-complete listeners.
    const lifecycle = await freshLifecycle();
    const sched = await import('./render-scheduler.js');
    lifecycle.installHydrationLifecycle(sched.flush);
    const order: string[] = [];
    withPerformanceAndWindow((dispatched) => {
      const target = {
        [sched.RENDER_PENDING]: 0,
        [sched.RENDER]() {
          order.push('render');
          sched.finishRender(target as unknown as Element);
        },
      } as unknown as Parameters<typeof sched.enqueueRender>[0];

      lifecycle.hydrationStart();
      sched.enqueueRender(target);
      lifecycle.hydrationEnd();
      if (dispatched.length) order.push(dispatched[0].type);
      assert.deepEqual(
        order,
        ['render', 'webui:hydration-complete'],
        `pending render must flush before webui:hydration-complete (got: ${JSON.stringify(order)})`,
      );
    });
  });

  test('propagates a throwing pre-completion render and still dispatches webui:hydration-complete after remaining queue drains', async () => {
    const lifecycle = await freshLifecycle();
    const sched = await import('./render-scheduler.js');
    lifecycle.installHydrationLifecycle(sched.flush);
    const order: string[] = [];
    const prevPerf = Object.getOwnPropertyDescriptor(globalThis, 'performance');
    const prevWin = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const prevEv = Object.getOwnPropertyDescriptor(globalThis, 'Event');
    const marks = new Set<string>();
    const dispatched: Event[] = [];
    Object.defineProperty(globalThis, 'Event', { value: class { constructor(public type: string) {} }, configurable: true, writable: true });
    Object.defineProperty(globalThis, 'performance', {
      value: { mark(n: string) { marks.add(n); }, measure(_n: string, s: string, e: string) { if (!marks.has(s) || !marks.has(e)) throw new Error('missing mark'); } },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'window', {
      value: { dispatchEvent(ev: Event) { dispatched.push(ev); return true; } },
      configurable: true,
      writable: true,
    });
    try {
      const boom = new Error('render boom');
      const bad = {
        [sched.RENDER_PENDING]: 0,
        [sched.RENDER]() {
          order.push('bad');
          sched.finishRender(bad as unknown as Element);
          throw boom;
        },
      } as unknown as Parameters<typeof sched.enqueueRender>[0];
      const good = {
        [sched.RENDER_PENDING]: 0,
        [sched.RENDER]() {
          order.push('good');
          sched.finishRender(good as unknown as Element);
        },
      } as unknown as Parameters<typeof sched.enqueueRender>[0];

      lifecycle.hydrationStart();
      sched.enqueueRender(bad);
      sched.enqueueRender(good);
      assert.throws(() => lifecycle.hydrationEnd(), (err) => err === boom);
      assert.equal(dispatched.length, 0, 'must not dispatch before remaining queued render drains');

      await Promise.resolve();
      await Promise.resolve();
      if (dispatched.length) order.push(dispatched[0].type);
      assert.deepEqual(
        order,
        ['bad', 'good', 'webui:hydration-complete'],
        `remaining queue must drain before webui:hydration-complete (got: ${JSON.stringify(order)})`,
      );
    } finally {
      for (const [k, d] of [['performance', prevPerf], ['window', prevWin], ['Event', prevEv]] as const) {
        if (d) Object.defineProperty(globalThis, k, d);
        else Reflect.deleteProperty(globalThis, k);
      }
    }
  });
});
