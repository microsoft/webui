// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import { describe, test } from 'node:test';
import { createStreamText } from './stream-text.js';

class MockText {
  readonly nodeType = 3;
  data: string;
  appendCalls: string[] = [];
  constructor(initial = '') {
    this.data = initial;
  }
  get length(): number {
    return this.data.length;
  }
  appendData(chunk: string): void {
    this.appendCalls.push(chunk);
    this.data += chunk;
  }
}

class MockElement {
  readonly nodeType = 1;
  childNodes: Array<MockText | MockElement> = [];
  ownerDocument = {
    createTextNode: (data: string) => new MockText(data),
  };
  get lastChild(): MockText | MockElement | null {
    return this.childNodes[this.childNodes.length - 1] ?? null;
  }
  appendChild<T extends MockText | MockElement>(child: T): T {
    this.childNodes.push(child);
    return child;
  }
}

describe('createStreamText', () => {
  test('coalesces bursty appends into one appendData per requestAnimationFrame', () => {
    const callbacks = new Map<number, FrameRequestCallback>();
    let nextId = 1;
    const cancelled: number[] = [];
    const prevRaf = globalThis.requestAnimationFrame;
    const prevCancel = globalThis.cancelAnimationFrame;

    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      const id = nextId++;
      callbacks.set(id, cb);
      return id;
    }) as typeof requestAnimationFrame;
    globalThis.cancelAnimationFrame = ((id: number) => {
      cancelled.push(id);
      callbacks.delete(id);
    }) as typeof cancelAnimationFrame;

    try {
      const flushes: Array<[string, number]> = [];
      const stream = createStreamText({
        onFlush: (delta, total) => flushes.push([delta, total]),
      });
      const el = new MockElement();
      const text = stream.attach(el as unknown as Element) as unknown as MockText;

      assert.equal(el.childNodes.length, 1);
      assert.equal(stream.node, text as unknown as Text);

      stream.append('Hello');
      stream.append(', ');
      stream.append('world');
      stream.append('');
      assert.equal(callbacks.size, 1, 'multiple appends share one rAF');
      assert.equal(stream.pending, 'Hello, world');
      assert.equal(stream.length, 12);
      assert.equal(text.data, '');

      // Run frame callback.
      const [[id, cb]] = [...callbacks.entries()];
      callbacks.delete(id);
      cb(16);

      assert.deepEqual(text.appendCalls, ['Hello, world']);
      assert.equal(text.data, 'Hello, world');
      assert.equal(stream.pending, '');
      assert.equal(stream.length, 12);
      assert.deepEqual(flushes, [['Hello, world', 12]]);

      // Synchronous flush cancels redundant scheduled rAF when sole queued sink.
      stream.append('!');
      assert.equal(callbacks.size, 1);
      stream.flush();
      assert.equal(cancelled.length, 1);
      assert.equal(text.data, 'Hello, world!');
      assert.equal(stream.finalize(), 'Hello, world!');
    } finally {
      globalThis.requestAnimationFrame = prevRaf;
      globalThis.cancelAnimationFrame = prevCancel;
    }
  });

  test('adopts an existing trailing SSR Text node and supports reset, pre-attach buffer, and dispose', async () => {
    const el = new MockElement();
    const ssrText = new MockText('SSR prefix: ');
    el.appendChild(ssrText);

    const stream = createStreamText();
    // Pre-attach buffering flushes once attached.
    stream.append('alpha ');
    const adopted = stream.attach(el as unknown as Element) as unknown as MockText;
    assert.equal(adopted, ssrText, 'must adopt trailing SSR Text node in place');
    assert.equal(el.childNodes.length, 1);

    // Without rAF in Node, falls back to queueMicrotask.
    await Promise.resolve();
    assert.equal(ssrText.data, 'SSR prefix: alpha ');
    assert.deepEqual(ssrText.appendCalls, ['alpha ']);

    // reset() discards pending delta and sets initial text synchronously.
    stream.append('discarded');
    stream.reset('next tail');
    assert.equal(stream.pending, '');
    assert.equal(ssrText.data, 'next tail');

    // dispose() cancels pending work and detaches without mutating DOM.
    stream.append('never committed');
    stream.dispose();
    assert.equal(stream.node, null);
    assert.equal(stream.pending, '');
    await Promise.resolve();
    assert.equal(ssrText.data, 'next tail');
  });

  test('handles re-entrant append inside onFlush without dropping chunks', () => {
    const callbacks: FrameRequestCallback[] = [];
    const prevRaf = globalThis.requestAnimationFrame;
    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      callbacks.push(cb);
      return callbacks.length;
    }) as typeof requestAnimationFrame;

    try {
      let reentered = false;
      const stream = createStreamText({
        onFlush: () => {
          if (!reentered) {
            reentered = true;
            stream.append(' second');
          }
        },
      });
      const text = new MockText();
      stream.attach(text as unknown as Text);
      stream.append('first');
      assert.equal(callbacks.length, 1);
      callbacks.shift()!(16);
      assert.equal(text.data, 'first');
      assert.equal(callbacks.length, 1, 're-entrant append schedules next frame');
      callbacks.shift()!(32);
      assert.equal(text.data, 'first second');
    } finally {
      globalThis.requestAnimationFrame = prevRaf;
    }
  });

  test('a throwing onFlush hook drains remaining controllers and never stalls subsequent frames', () => {
    const callbacks: FrameRequestCallback[] = [];
    const prevRaf = globalThis.requestAnimationFrame;
    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      callbacks.push(cb);
      return callbacks.length;
    }) as typeof requestAnimationFrame;

    try {
      const boom = new Error('hook failed');
      const a = createStreamText({
        onFlush: () => {
          throw boom;
        },
      });
      const b = createStreamText();
      const textA = new MockText();
      const textB = new MockText();
      a.attach(textA as unknown as Text);
      b.attach(textB as unknown as Text);

      a.append('alpha');
      b.append('beta');
      assert.equal(callbacks.length, 1);

      assert.throws(() => callbacks.shift()!(16), (err: unknown) => err === boom);
      assert.equal(textA.data, 'alpha');
      assert.equal(textB.data, 'beta', 'second controller must still flush in the same frame');

      // Subsequent appends on controller B must still schedule a new rAF cleanly.
      b.append(' gamma');
      assert.equal(callbacks.length, 1, 'second controller must not be stuck with q === true');
      callbacks.shift()!(32);
      assert.equal(textB.data, 'beta gamma');
    } finally {
      globalThis.requestAnimationFrame = prevRaf;
    }
  });

  test('disposing all queued controllers removes them from the queue and cancels the pending frame', () => {
    const callbacks = new Map<number, FrameRequestCallback>();
    const cancelled: number[] = [];
    let nextId = 1;
    const prevRaf = globalThis.requestAnimationFrame;
    const prevCancel = globalThis.cancelAnimationFrame;

    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      const id = nextId++;
      callbacks.set(id, cb);
      return id;
    }) as typeof requestAnimationFrame;
    globalThis.cancelAnimationFrame = ((id: number) => {
      cancelled.push(id);
      callbacks.delete(id);
    }) as typeof cancelAnimationFrame;

    try {
      const a = createStreamText();
      const b = createStreamText();
      const textA = new MockText();
      const textB = new MockText();
      a.attach(textA as unknown as Text);
      b.attach(textB as unknown as Text);

      a.append('one');
      b.append('two');
      assert.equal(callbacks.size, 1);

      // Disposing only `a` keeps the frame alive for `b`.
      a.dispose();
      assert.equal(cancelled.length, 0);
      assert.equal(callbacks.size, 1);

      // Disposing `b` empties the queue and cancels the scheduled rAF.
      b.dispose();
      assert.equal(cancelled.length, 1);
      assert.equal(callbacks.size, 0);
      assert.equal(textA.data, '');
      assert.equal(textB.data, '');

      // Reattaching and appending after empty-queue cancel schedules a fresh frame.
      b.attach(textB as unknown as Text);
      b.append('fresh');
      assert.equal(callbacks.size, 1);
      const [[id, cb]] = [...callbacks.entries()];
      callbacks.delete(id);
      cb(16);
      assert.equal(textB.data, 'fresh');
    } finally {
      globalThis.requestAnimationFrame = prevRaf;
      globalThis.cancelAnimationFrame = prevCancel;
    }
  });

  test('reentrant reset+append to a sibling controller during drain commits once in the next frame', () => {
    const callbacks: FrameRequestCallback[] = [];
    const prevRaf = globalThis.requestAnimationFrame;
    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      callbacks.push(cb);
      return callbacks.length;
    }) as typeof requestAnimationFrame;

    try {
      const textA = new MockText();
      const textB = new MockText();
      let bFlushes = 0;
      const b = createStreamText({
        onFlush: () => {
          bFlushes++;
          if (bFlushes === 1) b.append(' after');
        },
      });
      const a = createStreamText({
        onFlush: () => {
          b.reset('seed:');
          b.append(' next');
        },
      });
      a.attach(textA as unknown as Text);
      b.attach(textB as unknown as Text);

      a.append('go');
      b.append('stale');
      assert.equal(callbacks.length, 1);

      // Frame 1: A flushes and resets+appends to B; B's stale batch entry must NOT consume ' next'.
      callbacks.shift()!(16);
      assert.equal(textA.data, 'go');
      assert.equal(textB.data, 'seed:');
      assert.equal(bFlushes, 0);
      assert.equal(callbacks.length, 1);

      // Frame 2: B flushes ' next' exactly once; B's reentrant append schedules Frame 3.
      callbacks.shift()!(32);
      assert.equal(textB.data, 'seed: next');
      assert.equal(bFlushes, 1);
      assert.equal(callbacks.length, 1);

      // Frame 3: B flushes ' after' cleanly.
      callbacks.shift()!(48);
      assert.equal(textB.data, 'seed: next after');
      assert.equal(bFlushes, 2);
      assert.equal(callbacks.length, 0);
    } finally {
      globalThis.requestAnimationFrame = prevRaf;
    }
  });

  test('finalize drains reentrant chunks appended from onFlush before returning', () => {
    let addedTail = false;
    const stream = createStreamText({
      onFlush: () => {
        if (!addedTail) {
          addedTail = true;
          stream.append(' [done]');
        }
      },
    });
    const text = new MockText();
    stream.attach(text as unknown as Text);
    stream.append('body');

    const result = stream.finalize();
    stream.dispose();
    assert.equal(result, 'body [done]');
    assert.equal(text.data, 'body [done]');

    // If onFlush calls dispose() or attach(null), finalize() still returns the committed text
    // plus any detached pending tail appended in either order.
    const selfDisposing = createStreamText({
      onFlush: () => {
        selfDisposing.dispose();
        selfDisposing.append(' [after-dispose]');
      },
    });
    const text2 = new MockText('prefix:');
    selfDisposing.attach(text2 as unknown as Text);
    selfDisposing.append(' tail');
    assert.equal(selfDisposing.finalize(), 'prefix: tail [after-dispose]');
    assert.equal(selfDisposing.node, null);

    const appendThenDetach = createStreamText({
      onFlush: () => {
        appendThenDetach.append(' [before-detach]');
        appendThenDetach.attach(null);
      },
    });
    const text3 = new MockText('head:');
    appendThenDetach.attach(text3 as unknown as Text);
    appendThenDetach.append(' body');
    assert.equal(appendThenDetach.finalize(), 'head: body [before-detach]');
    assert.equal(appendThenDetach.node, null);
  });

  test('non-cancellable rAF and microtask fallback keep scheduled flag instead of queueing duplicate drains', async () => {
    // 1. rAF present without cancelAnimationFrame: append -> reset -> append schedules only 1 rAF.
    const prevRaf = globalThis.requestAnimationFrame;
    const prevCancel = globalThis.cancelAnimationFrame;
    const callbacks: FrameRequestCallback[] = [];
    let nextId = 1;
    globalThis.requestAnimationFrame = (cb) => { callbacks.push(cb); return nextId++; };
    (globalThis as unknown as { cancelAnimationFrame?: unknown }).cancelAnimationFrame = undefined;
    try {
      let flushes = 0;
      const stream = createStreamText({
        onFlush: () => {
          flushes++;
          if (flushes === 1) stream.append(' next-frame');
        },
      });
      const text = new MockText();
      stream.attach(text as unknown as Text);
      stream.append('stale');
      stream.reset('fresh:');
      stream.append(' first');
      assert.equal(callbacks.length, 1, 'must reuse existing uncancelled rAF instead of scheduling a second');

      // Frame 1 drains only `' first'`; re-entrant `' next-frame'` waits for Frame 2.
      callbacks.shift()!(16);
      assert.equal(text.data, 'fresh: first');
      assert.equal(flushes, 1);
      assert.equal(callbacks.length, 1);

      callbacks.shift()!(32);
      assert.equal(text.data, 'fresh: first next-frame');
      assert.equal(flushes, 2);
      assert.equal(callbacks.length, 0);
      stream.dispose();
    } finally {
      globalThis.requestAnimationFrame = prevRaf;
      globalThis.cancelAnimationFrame = prevCancel;
    }

    // 2. Microtask fallback: append -> reset -> append commits once in the already-scheduled microtask.
    (globalThis as unknown as { requestAnimationFrame?: unknown }).requestAnimationFrame = undefined;
    try {
      let flushes = 0;
      const stream = createStreamText({
        onFlush: () => {
          flushes++;
          if (flushes === 1) stream.append(' second');
        },
      });
      const text = new MockText();
      stream.attach(text as unknown as Text);
      stream.append('drop');
      stream.reset('mt:');
      stream.append(' first');
      await Promise.resolve();
      assert.equal(text.data, 'mt: first');
      assert.equal(flushes, 1);
      await Promise.resolve();
      assert.equal(text.data, 'mt: first second');
      assert.equal(flushes, 2);
      stream.dispose();
    } finally {
      globalThis.requestAnimationFrame = prevRaf;
      globalThis.cancelAnimationFrame = prevCancel;
    }
  });
});
