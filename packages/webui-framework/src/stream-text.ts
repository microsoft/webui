// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in `requestAnimationFrame`-coalesced `Text.appendData()` streaming primitive
 * (`@microsoft/webui-framework/stream-text.js`).
 *
 * Pure ESM with zero framework-core imports: adds 0 bytes to `startRuntime()`
 * when unused. Coalesces high-frequency token deltas (50-250+ tokens/sec) into
 * at most one `CharacterData.prototype.appendData(delta)` call per animation
 * frame, avoiding O(N^2) prefix string copies, C++ `node.data` reads, and
 * preserving active user `Selection` ranges inside already-streamed prefix text.
 */

/** Options for {@link createStreamText}. */
export interface StreamTextOptions {
  /** Invoked after each non-empty `appendData` commit with `(delta, totalLength)`. */
  onFlush?: (delta: string, totalLength: number) => void;
}

/** Controller for a single `requestAnimationFrame`-coalesced streaming `Text` sink. */
export interface StreamText {
  /** Currently bound `Text` node, or `null` before `attach()`. */
  readonly node: Text | null;
  /** Total UTF-16 code units (committed `node.length` + buffered `pending.length`). */
  readonly length: number;
  /** Unflushed delta buffered since the previous frame. */
  readonly pending: string;
  /**
   * Bind to a `Text` node or container `Element` (such as a `w-ref` target).
   * Adopts a trailing `Text` child in place for zero-copy SSR hydration handoff,
   * or creates and appends a `Text` node when none is present.
   */
  attach(target: Text | Element | null): Text | null;
  /** Buffer a token chunk for the next animation frame's `appendData()` commit. */
  append(chunk: string): void;
  /** Synchronously commit any buffered delta to the bound `Text` node immediately. */
  flush(): void;
  /**
   * Discard any buffered delta and synchronously replace the bound `Text` node's
   * content (for example when promoting a completed block into `<for>`
   * and seeding the active tail with `remainder` in the same microtask).
   */
  reset(initialText?: string): void;
  /** Synchronously flush remaining buffered text and return the complete string. */
  finalize(): string;
  /** Cancel pending frame work and detach from the `Text` node without mutating DOM. */
  dispose(): void;
}

let queue: StreamTextImpl[] = [];
let spare: StreamTextImpl[] = [];
let scheduled = 0;
let usingRaf = false;
let gen = 1;

function scheduleQueue(): void {
  if (scheduled) return;
  if (typeof requestAnimationFrame === 'function') {
    usingRaf = true;
    scheduled = requestAnimationFrame(drainQueue);
  } else {
    usingRaf = false;
    scheduled = 1;
    queueMicrotask(drainQueue);
  }
}

function dequeue(target: StreamTextImpl): void {
  const queuedGen = target.g;
  if (!queuedGen) return;
  target.g = 0;
  if (queuedGen === gen) {
    const idx = queue.indexOf(target);
    if (idx >= 0) {
      const last = queue.pop()!;
      if (idx < queue.length) queue[idx] = last;
    }
    if (!queue.length && scheduled && usingRaf && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(scheduled);
      scheduled = 0;
    }
  }
}

function drainQueue(): void {
  scheduled = 0;
  const activeGen = gen++;
  const batch = queue;
  queue = spare;
  spare = batch;
  let firstErr: unknown;
  let hasErr = false;
  for (let i = 0; i < batch.length; i++) {
    const item = batch[i];
    if (item.g !== activeGen) continue;
    item.g = 0;
    const delta = item.p;
    const node = item.n;
    if (!delta || !node) continue;
    item.p = '';
    try {
      node.appendData(delta);
      item.f?.(delta, node.length);
    } catch (err) {
      if (!hasErr) {
        firstErr = err;
        hasErr = true;
      }
    }
  }
  batch.length = 0;
  if (hasErr) throw firstErr;
}

class StreamTextImpl implements StreamText {
  /** Bound `Text` node. */
  n: Text | null = null;
  /** Pending unflushed delta (or pre-attach initial buffer). */
  p = '';
  /** Queued batch generation (`0` when unqueued). */
  g = 0;
  /** Optional `onFlush` callback. */
  readonly f: ((delta: string, totalLength: number) => void) | undefined;

  constructor(options?: StreamTextOptions) {
    this.f = options?.onFlush;
  }

  get node(): Text | null {
    return this.n;
  }

  get pending(): string {
    return this.p;
  }

  get length(): number {
    return (this.n ? this.n.length : 0) + this.p.length;
  }

  attach(target: Text | Element | null): Text | null {
    if (!target) {
      dequeue(this);
      this.n = null;
      return null;
    }
    let textNode: Text;
    if (target.nodeType === 3 /* TEXT_NODE */) {
      textNode = target as Text;
    } else {
      const last = target.lastChild;
      if (last && last.nodeType === 3 /* TEXT_NODE */) {
        textNode = last as Text;
      } else {
        textNode = target.ownerDocument.createTextNode('');
        target.appendChild(textNode);
      }
    }
    this.n = textNode;
    if (this.p && !this.g) {
      this.g = gen;
      queue.push(this);
      scheduleQueue();
    }
    return textNode;
  }

  append(chunk: string): void {
    if (!chunk) return;
    this.p = this.p ? this.p + chunk : chunk;
    if (this.n && !this.g) {
      this.g = gen;
      queue.push(this);
      scheduleQueue();
    }
  }

  flush(): void {
    const delta = this.p;
    const node = this.n;
    if (!delta || !node) return;
    this.p = '';
    dequeue(this);
    node.appendData(delta);
    this.f?.(delta, node.length);
  }

  reset(initialText = ''): void {
    this.p = '';
    dequeue(this);
    if (this.n) {
      if (this.n.data !== initialText) this.n.data = initialText;
    } else if (initialText) {
      this.p = initialText;
    }
  }

  finalize(): string {
    let last = this.n;
    while (this.p && this.n) {
      last = this.n;
      this.flush();
    }
    const node = this.n ?? last;
    return node ? (this.p ? node.data + this.p : node.data) : this.p;
  }

  dispose(): void {
    this.p = '';
    dequeue(this);
    this.n = null;
  }
}

/**
 * Create an opt-in `requestAnimationFrame`-coalesced streaming `Text` controller.
 *
 * Attach it to a template `w-ref` element in `hydratedCallback()` (or lazily on
 * stream start) and call `stream.append(delta)` as SSE/WebSocket chunks arrive.
 */
export function createStreamText(options?: StreamTextOptions): StreamText {
  return new StreamTextImpl(options);
}
