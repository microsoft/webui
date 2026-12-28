// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

export const REQUEST_UPDATE = Symbol.for('microsoft.webui.requestUpdate');
export const FLUSH_UPDATES = Symbol.for('microsoft.webui.flushUpdates');
export const RENDER = Symbol('render');
export const RENDER_PENDING = Symbol();

export interface RenderTarget extends Element {
  [RENDER_PENDING]?: number;
  [RENDER](): void;
}

type RenderObserver = readonly [
  queued: (element: Element) => void,
  render: (element: RenderTarget) => void,
  finished: (element: Element) => void,
];

export const pendingRenders: Array<RenderTarget | undefined> = [];
export let batchingRender = false;
let observer: RenderObserver | undefined;
let scheduled = false;
let cursor = 0;
let flushing = 0;

export function observeRender(observerOrUndefined: RenderObserver | undefined): void {
  observer = observerOrUndefined;
}

export function enqueueRender(element: RenderTarget): void {
  if (!element[RENDER_PENDING]) {
    element[RENDER_PENDING] = pendingRenders.push(element);
    if (!scheduled) {
      scheduled = true;
      queueMicrotask(drain);
    }
  }
  observer?.[0](element);
}

export function finishRender(element: Element & { [RENDER_PENDING]?: number }): void {
  const index = element[RENDER_PENDING];
  if (index) {
    pendingRenders[index - 1] = undefined;
    element[RENDER_PENDING] = 0;
  }
  observer?.[2](element);
}

export const flushRender: (element: RenderTarget, invoke?: () => void) => void = drain;

/**
 * Synchronously commit all pending batched template updates in enqueue order,
 * including cascading updates to affected WebUI descendants.
 *
 * Safe to call re-entrantly (for example from `<property>Changed`,
 * `attributeChangedCallback`, or a nested render). When called while a host is
 * already mid-render, other queued hosts drain immediately up to a bounded
 * nesting depth (32) and any new writes on that active host commit before its
 * in-flight render returns; deeper nested calls defer to the enclosing
 * iterative drain so large batches never overflow the call stack. If a
 * component throws during flush, the error propagates to the caller while
 * remaining queued components stay scheduled and still run.
 *
 * Synchronous commits do not wait for asynchronous work such as `<if lazy>`
 * pack/script loads, stylesheet-gated mounts, or deferred hydration; use
 * `$whenRendered()` when asynchronous completion is needed.
 */
export function flush(): void {
  // Bound nested re-entrant flushes to 32 frames; deeper calls defer to the enclosing loop.
  if (cursor < pendingRenders.length && flushing < 32) drain(0);
}

function render(element: RenderTarget): void {
  if (observer) observer[1](element);
  else element[RENDER]();
}

function drain(single?: RenderTarget | 0, invoke?: () => void): void {
  if (!single && cursor >= pendingRenders.length) return void (scheduled = false);
  const previous = batchingRender;
  batchingRender = !single;
  flushing++;
  try {
    if (single) {
      const index = single[RENDER_PENDING];
      if (index) {
        if (pendingRenders[index - 1] !== single) return;
        pendingRenders[index - 1] = undefined;
      }
      invoke ? invoke() : render(single);
    } else {
      while (cursor < pendingRenders.length) {
        const element = pendingRenders[cursor];
        pendingRenders[cursor++] = undefined;
        if (element) render(element);
      }
    }
  } finally {
    batchingRender = previous;
    if (single == null) scheduled = false;
    flushing--;
    if (cursor < pendingRenders.length) {
      if (!scheduled) {
        // A failed job is still thrown to the host; other queued work must run.
        scheduled = true;
        queueMicrotask(drain);
      }
    } else if (!flushing) pendingRenders.length = cursor = 0;
  }
}
