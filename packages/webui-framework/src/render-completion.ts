// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  enqueueRender,
  finishRender,
  observeRender,
  pendingRenders,
  RENDER,
  RENDER_PENDING,
  type RenderTarget,
} from './render-scheduler.js';
import { whenRenderedHook } from './render-completion-contract.js';

declare const __WEBUI_DEV__: boolean;
declare const __WEBUI_FEATURES__: number | undefined;

interface WorkElement extends Element {
  [RENDER_PENDING]?: number;
}

type Work = WorkElement | RenderTask;

interface Completion {
  /** Root element being awaited. */
  readonly r: Element;
  /** Positive containment root (`shadowRoot ?? root`). */
  rr: Node;
  /** Tracked active work items. */
  readonly j: Set<Work>;
  /** Shared observer set for non-overlapping jobs. */
  g?: Set<Completion>;
  readonly ok: (value?: unknown) => void;
  readonly no: (error: unknown) => void;
  cb: (() => unknown) | undefined;
  /** Pending task count. */
  t: number;
  /** Active blockers. */
  b?: Set<BlockedTarget>;
}

export interface RenderTask {
  readonly element: Element;
}

class BlockedTarget extends WeakRef<Element> {
  constructor(element: Element, public reason: string) {
    super(element);
  }
}

export type WeakElementRefs<
  T extends Element,
  R extends WeakRef<T> = WeakRef<T>,
> = [Set<R>, WeakMap<T, R>, FinalizationRegistry<R>];

export function createWeakElementRefs<
  T extends Element,
  R extends WeakRef<T> = WeakRef<T>,
>(): WeakElementRefs<T, R> {
  const set = new Set<R>();
  return [set, new WeakMap<T, R>(), new FinalizationRegistry<R>(ref => { set.delete(ref); })];
}

export function trackWeakElement<T extends Element, R extends WeakRef<T>>(
  refs: WeakElementRefs<T, R>,
  element: T,
  ref: R,
): void {
  refs[1].set(element, ref);
  refs[0].add(ref);
  refs[2].register(element, ref, ref);
}

export function untrackWeakElement<T extends Element, R extends WeakRef<T>>(
  refs: WeakElementRefs<T, R>,
  element: T,
): void {
  const ref = refs[1].get(element);
  if (!ref) return;
  refs[1].delete(element);
  refs[0].delete(ref);
  refs[2].unregister(ref);
}

export function forEachWeakElement<T extends Element, R extends WeakRef<T>>(
  refs: WeakElementRefs<T, R>,
  visit: (element: T, ref: R) => boolean | void,
): void {
  for (const ref of refs[0]) {
    const element = ref.deref();
    if (!element) refs[0].delete(ref);
    else if (visit(element, ref)) return;
  }
}

export const UPDATE_WORK = 1;
export const MOUNT_WORK = 2;
export const STYLE_WORK = 4;
export let observingRender = false;

let gated: Map<WorkElement, number> | undefined;
let blocked: WeakElementRefs<Element, BlockedTarget> | undefined;
let pendingTasks: Map<Element, Set<RenderTask>> | undefined;
let retryTasks: ((root: Element) => void) | undefined;
type RenderObserverState = ReturnType<typeof createRenderObserver>;
let renderState: RenderObserverState | undefined;
export { renderState as renderWork };
let cachedState: WeakRef<RenderObserverState> | undefined;
let retiring = false;

function getBlocked(): WeakElementRefs<Element, BlockedTarget> {
  return blocked ??= createWeakElementRefs<Element, BlockedTarget>();
}

function retireRenderObserver(): void {
  retiring = false;
  if (!observingRender && !renderState?.delivering) renderState = undefined;
}

function scheduleRetire(): void {
  if (observingRender || retiring || renderState?.delivering) return;
  retiring = true;
  queueMicrotask(retireRenderObserver);
}

export function inScope(
  element: Element, root: Node, renderRoot = (root as Element).shadowRoot ?? root,
): boolean {
  // Native containment proves inclusion, not exclusion through assigned slots.
  let node: Node | null = element;
  while (node) {
    if (node === root || renderRoot.contains(node)) return true;
    const tree = node.getRootNode();
    node = tree.nodeType === 11 ? (tree as ShadowRoot).host ?? null : null;
  }
  node = element;
  while (node) {
    if (node === root) return true;
    node = (node as Element).assignedSlot ?? node.parentNode ??
      (node.nodeType === 11 ? (node as ShadowRoot).host ?? null : null);
  }
  return false;
}

function within(element: Element, completion: Completion): boolean {
  return inScope(element, completion.r, completion.rr);
}

function invalidState(element: Element, reason: string): DOMException {
  return new DOMException(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `[WebUI] Cannot complete rendering for <${element.localName}>: ${reason}. Wait for component readiness before requesting render completion.`
      : `[WebUI] Cannot complete rendering for <${element.localName}>: ${reason}.`,
    'InvalidStateError',
  );
}

function unqueueTask(task: RenderTask): void {
  const tasks = pendingTasks?.get(task.element);
  if (!tasks?.delete(task)) return;
  if (!tasks.size) pendingTasks?.delete(task.element);
}

export function installRenderTaskRetry(retry: (root: Element) => void): void {
  retryTasks = retry;
}

export function unblockRenderWork(element: Element): void {
  if (blocked) untrackWeakElement(blocked, element);
}

export function queueRenderTask(task: RenderTask): void {
  const pending = pendingTasks ??= new Map();
  let tasks = pending.get(task.element);
  if (!tasks) pending.set(task.element, tasks = new Set());
  tasks.add(task);
  if (observingRender) renderState?.enroll(task.element, task);
}

export function startRenderTask(element: Element): RenderTask {
  const task: RenderTask = { element };
  queueRenderTask(task);
  return task;
}

export function enterRenderTask(task: RenderTask): Set<Completion> | undefined {
  const state = renderState;
  if (!state) return undefined;
  const previous = state.active;
  if (!observingRender || !pendingTasks?.get(task.element)?.has(task)) return previous;
  state.prune(task.element, task);
  state.active = state.observers.get(task);
  return previous;
}

export function leaveRenderTask(previous: Set<Completion> | undefined): void {
  if (renderState) renderState.active = previous;
}

export function associateRenderTask(task: RenderTask, element: WorkElement): boolean {
  const state = renderState;
  const observers = observingRender ? state?.observers.get(task) : undefined;
  if (!state || !observers) return false;
  let associated = false;
  for (const completion of observers) {
    state.include(element, completion);
    associated ||= completion.j.has(element);
  }
  return associated;
}

function endRenderTask(
  task: RenderTask,
  cancel: boolean,
  error?: { readonly value: unknown },
): void {
  unqueueTask(task);
  const state = renderState;
  const observers = state?.observers.get(task);
  if (!state || !observers) return;
  state.observers.delete(task);
  for (const completion of observers) {
    completion.j.delete(task);
    completion.t--;
    if (cancel && !state.active?.has(completion)) state.cancel(completion);
    else if (error) state.release(completion, error);
    else state.settle(completion);
  }
}

export function finishRenderTask(task: RenderTask, error?: { readonly value: unknown }): void {
  endRenderTask(task, false, error);
}

export function cancelRenderTask(task: RenderTask): void {
  endRenderTask(task, true);
}

export function queueRenderWork(element: WorkElement, kind: number, immediate = false): boolean {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) {
    if (immediate && !observingRender) return false;
    if (renderState) renderState.queued(element, kind);
    else queueUnobservedWork(element, kind);
    return true;
  }
  return false;
}

function queueUnobservedWork(element: WorkElement, kind?: number): void {
  if (kind !== undefined) (gated ??= new Map()).set(element, (gated.get(element) ?? 0) | kind);
}

export function hasRenderWork(element: WorkElement, kind: number): boolean {
  return !!gated?.size && ((gated.get(element) ?? 0) & kind) !== 0;
}

export function finishRenderWork(element: WorkElement, kind: number): void {
  if (!gated && !renderState) return;
  if (gated) {
    const remaining = (gated.get(element) ?? 0) & ~kind;
    if (remaining) gated.set(element, remaining);
    else gated.delete(element);
  }
  renderState?.finished(element);
}

export function invokeRenderCallback(
  element: Element, callback: (oldValue: unknown, newValue: unknown) => void,
  oldValue?: unknown, newValue?: unknown,
): void {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) {
    const observed = observingRender;
    const previous = observed ? renderState?.enter(element) : undefined;
    try {
      callback.call(element, oldValue, newValue);
    } catch (error) {
      renderState?.fail(element, error);
      throw error;
    } finally {
      if (observed) renderState?.leave(element, previous);
    }
  } else {
    callback.call(element, oldValue, newValue);
  }
}

export function blockRenderWork(element: Element, reason: string): void {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) {
    const refs = getBlocked();
    let state = refs[1].get(element);
    if (state) state.reason = reason;
    else trackWeakElement(refs, element, state = new BlockedTarget(element, reason));
    if (observingRender) renderState?.blocked(element, state);
  }
}

export function destroyRenderWork(element: WorkElement): void {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) {
    unblockRenderWork(element);
    renderState?.cancelRoot(element);
    const tasks = pendingTasks?.get(element);
    if (tasks) for (const task of tasks) cancelRenderTask(task);
    if (renderState) renderState.destroy(element);
    else destroyUnobservedWork(element);
  } else {
    finishRender(element);
  }
}

function destroyUnobservedWork(element: WorkElement): void {
  gated?.delete(element);
  finishRender(element);
}

export function whenRendered(element: Element, unavailable?: string): Promise<void>;
export function whenRendered<T>(
  element: Element,
  unavailable: string | undefined,
  callback: () => T,
): Promise<Awaited<T> | undefined>;
export function whenRendered<T>(
  element: Element,
  unavailable?: string,
  callback?: () => T,
): Promise<Awaited<T> | undefined | void>;
export function whenRendered<T>(
  element: Element,
  unavailable?: string,
  callback?: () => T,
): Promise<Awaited<T> | undefined | void> {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) {
    if (callback !== undefined && typeof callback !== 'function') {
      return Promise.reject(new TypeError('Expected a function callback.'));
    }
    // Each abandoned wait is independent so no shared promise retains callers.
    if (!element.isConnected) {
      return callback ? Promise.resolve(undefined) : new Promise<void>(() => {});
    }
    if (unavailable) return Promise.reject(invalidState(element, unavailable));
    if (!renderState) {
      renderState = cachedState?.deref();
      if (!renderState) {
        renderState = createRenderObserver();
        cachedState = new WeakRef(renderState);
      }
    }
    return renderState.complete(element, callback) as Promise<Awaited<T> | undefined | void>;
  }
  if (whenRenderedHook) return whenRenderedHook(element, unavailable, callback);
  return Promise.reject(new Error(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? '[WebUI] $whenRendered() disabled by __WEBUI_FEATURES__; enable FEATURE_RENDER_COMPLETION or import "@microsoft/webui-framework/render-completion.js".'
      : '',
  ));
}

function createRenderObserver() {
  let active: Set<Completion> | undefined;
  const completions = new Set<Completion>();
  const opening = new Set<Completion>();
  let pendingCallbacks: Set<Completion> | undefined;
  const observersByWork = new WeakMap<Work, Set<Completion>>();
  // Execution is LIFO; destruction tombstones only the old generation's frames.
  const executing: Array<WorkElement | undefined> = [];
  let expectedRemovals: WeakMap<Work, Set<Completion>> | undefined;
  let removing: readonly Node[] | undefined;

  function settleCallback(completion: Completion, run: boolean): void {
    const callback = completion.cb;
    completion.cb = undefined;
    if (!pendingCallbacks?.delete(completion)) return;
    try {
      completion.ok(run && callback && completion.r.isConnected ? callback() : undefined);
    } catch (error) {
      completion.no(error);
    } finally {
      scheduleRetire();
    }
  }

  function release(completion: Completion, error?: { readonly value: unknown } | null): void {
    if (!completions.delete(completion)) return;
    observingRender = completions.size !== 0;
    if (!observingRender) {
      observeRender(undefined);
      expectedRemovals = undefined;
    }
    opening.delete(completion);
    for (const work of completion.j) {
      const waiters = observersByWork.get(work);
      if (waiters?.size === 1) observersByWork.delete(work);
      else waiters?.delete(completion);
      const expected = expectedRemovals?.get(work);
      if (expected?.delete(completion) && !expected.size) {
        expectedRemovals?.delete(work);
      }
    }
    completion.j.clear();
    completion.b?.clear();
    const callback = completion.cb;
    // Teardown releases observation without resuming obsolete async effects;
    // guarded callbacks skip invocation and settle to undefined so cleanup runs.
    if (error !== undefined) {
      completion.cb = undefined;
      if (error) completion.no(error.value);
      else if (callback) completion.ok(undefined);
    } else if (callback) {
      // Keep the completion cancellable until the microtask actually enters the
      // callback so disconnects or same-turn reconnects in between still win.
      (pendingCallbacks ??= new Set()).add(completion);
      queueMicrotask(() => { settleCallback(completion, true); });
      return;
    } else {
      completion.ok();
    }
    scheduleRetire();
  }

  function rejectBlocked(completion: Completion): boolean {
    if (!completion.b) return false;
    for (const reference of completion.b) {
      const element = reference.deref();
      const state = element && blocked?.[1].get(element);
      if (element && state === reference && within(element, completion)) {
        release(completion, { value: invalidState(element, state.reason) });
        return true;
      }
    }
    return false;
  }

  function settle(completion: Completion): void {
    if (completion.j.size || opening.has(completion)) return;
    if (!rejectBlocked(completion)) release(completion);
  }

  function include(element: WorkElement, completion: Completion, work: Work = element): void {
    if (completion.j.has(work) ||
        !completions.has(completion) || !within(element, completion)) return;
    let observers = observersByWork.get(work);
    if (!observers) {
      observers = completion.g ??= new Set<Completion>().add(completion);
      observersByWork.set(work, observers);
    } else if (!observers.has(completion)) {
      // A single observer is shared across its jobs; only overlaps need a copy.
      if (observers.size === 1) {
        observers = new Set(observers);
        observersByWork.set(work, observers);
      }
      observers.add(completion);
    }
    completion.j.add(work);
    if (work !== element) completion.t++;
  }

  function enroll(element: WorkElement, work?: Work): void {
    const current = active;
    if (current) {
      for (const completion of current) include(element, completion, work);
    }
    for (const completion of opening) {
      if (!current?.has(completion)) include(element, completion, work);
    }
  }

  function cancelRenderScope(completion: Completion): void {
    release(completion, null);
  }

  function detach(element: WorkElement): void {
    if (!observingRender) return;
    const work = observersByWork.get(element);
    const expected = expectedRemovals?.get(element);
    expectedRemovals?.delete(element);
    if (!work) return;
    observersByWork.delete(element);
    for (const completion of work) {
      completion.j.delete(element);
      if ((!element.isConnected || !within(element, completion)) &&
          !expected?.has(completion)) {
        cancelRenderScope(completion);
      } else {
        settle(completion);
      }
    }
  }

  function pruneObservers(element: Element, work: Work, checkExpected = false): void {
    const observers = observersByWork.get(work);
    if (!observers) return;
    const expected = checkExpected ? expectedRemovals?.get(element) : undefined;
    for (const completion of observers) {
      if ((!element.isConnected || !within(element, completion)) && !expected?.has(completion)) {
        cancelRenderScope(completion);
      }
    }
  }

  function enterRenderWork(
    element: WorkElement,
    queued = false,
  ): Set<Completion> | undefined {
    const previous = active;
    executing.push(element);
    if (!observingRender) return previous;
    try {
      pruneObservers(element, element, true);
      // Queued jobs enrolled on writes and initial boundary discovery already.
      if (!queued) enroll(element);
      active = observersByWork.get(element);
      return previous;
    } catch (error) {
      unwindRenderWork(element);
      const work = observersByWork.get(element);
      if (work) {
        for (const completion of work) release(completion, { value: error });
      }
      throw error;
    }
  }

  function unwindRenderWork(element: WorkElement): boolean {
    return executing.pop() === element && !executing.includes(element);
  }

  function leaveRenderWork(
    element: WorkElement,
    previous: Set<Completion> | undefined,
  ): void {
    active = previous;
    if (unwindRenderWork(element) && !element[RENDER_PENDING] && !gated?.has(element)) {
      detach(element);
    }
  }

  function failRenderWork(element: Element, error: unknown): void {
    const work = observersByWork.get(element);
    if (work) {
      for (const completion of work) release(completion, { value: error });
    }
    for (const completion of opening) {
      if (within(element, completion)) release(completion, { value: error });
    }
  }

  function disconnectRenderWork(element: Element): void {
    cancelRoot(element);
    const work = observersByWork.get(element);
    const tasks = pendingTasks?.get(element);
    if ((work || tasks) && active && removing) {
      let expectedTarget = false;
      for (const root of removing) {
        if (inScope(element, root)) {
          expectedTarget = true;
          break;
        }
      }
      if (!expectedTarget) return;
      if (work) {
        for (const completion of work) {
          if (active.has(completion)) {
            const removals = expectedRemovals ??= new WeakMap();
            let expected = removals.get(element);
            if (!expected) {
              expected = new Set();
              removals.set(element, expected);
            }
            expected.add(completion);
          }
        }
      }
      if (tasks) {
        for (const task of tasks) {
          const observers = observersByWork.get(task);
          if (!observers) continue;
          for (const completion of observers) {
            if (!active.has(completion)) continue;
            if (observers.size === 1) observersByWork.delete(task);
            else observers.delete(completion);
            completion.j.delete(task);
            completion.t--;
            settle(completion);
          }
        }
      }
    }
  }

  function cancelRoot(element: Element): void {
    for (const completion of completions) {
      if (completion.r === element) {
        cancelRenderScope(completion);
      }
    }
    if (pendingCallbacks) {
      for (const completion of pendingCallbacks) {
        if (completion.r === element) settleCallback(completion, false);
      }
    }
  }

  function destroyRenderWork(element: WorkElement): void {
    const work = observersByWork.get(element);
    if (work) {
      for (const completion of work) {
        if (!expectedRemovals?.get(element)?.has(completion)) {
          cancelRenderScope(completion);
        }
      }
    }
    // Destroyed frames cannot keep a replacement generation executing.
    for (let i = 0; i < executing.length; i++) {
      if (executing[i] === element) executing[i] = undefined;
    }
    destroyUnobservedWork(element);
    detach(element);
    expectedRemovals?.delete(element);
  }

  function expectRenderRemoval(
    node: Node,
    end?: Node,
  ): readonly Node[] | undefined {
    const previous = removing;
    if (!observingRender) return previous;
    if (end) {
      const nodes: Node[] = [];
      for (let current = node.nextSibling; current && current !== end; current = current.nextSibling) {
        nodes.push(current);
      }
      removing = nodes;
    } else {
      removing = [node];
    }
    return previous;
  }

  function finishRenderRemoval(previous: readonly Node[] | undefined): void {
    removing = previous;
  }

  function whenRendered(element: Element, callback?: () => unknown): Promise<unknown> {
    let completion!: Completion;
    const promise = new Promise<unknown>((ok, no) => {
      completion = {
        r: element,
        rr: element,
        j: new Set(),
        ok,
        no,
        cb: callback,
        t: 0,
      };
    });
    completions.add(completion);
    observingRender = true;
    observeRender(renderObserver);
    opening.add(completion);
    try {
      // Only a positive containment shortcut; live ancestry remains authoritative.
      completion.rr = element.shadowRoot ?? element;
      retryTasks?.(element);
      for (const node of pendingRenders) {
        if (node) include(node, completion);
      }
      if (gated) for (const node of gated.keys()) include(node, completion);
      if (pendingTasks) {
        for (const tasks of pendingTasks.values()) {
          for (const task of tasks) include(task.element, completion, task);
        }
      }
      if (blocked) forEachWeakElement(blocked, (target, reference) => {
        if (within(target, completion)) {
          (completion.b ??= new Set()).add(reference);
        }
      });
      queueMicrotask(() => {
        opening.delete(completion);
        if (!completion.t && rejectBlocked(completion)) return;
        settle(completion);
      });
    } catch (error) {
      release(completion, { value: error });
    }
    return promise;
  }

  const renderObserver = {
    queued(target: Element, kind?: number): void {
      if (expectedRemovals && observingRender && target.isConnected) expectedRemovals.delete(target);
      queueUnobservedWork(target, kind);
      if (observingRender) enroll(target);
    },
    render(target: RenderTarget): void {
      let previous: Set<Completion> | undefined;
      try {
        previous = enterRenderWork(target, true);
      } catch (error) {
        finishRender(target);
        enqueueRender(target);
        throw error;
      }
      try {
        target[RENDER]();
      } finally {
        leaveRenderWork(target, previous);
      }
    },
    finished(target: WorkElement): void {
      if (!executing.includes(target) && !gated?.has(target)) detach(target);
    },
    enroll, include, release, settle, cancel: cancelRenderScope, prune: pruneObservers, observers: observersByWork,
    get active() { return active; },
    set active(previous: Set<Completion> | undefined) { active = previous; },
    get delivering() { return !!pendingCallbacks?.size; },
    enter: enterRenderWork, leave: leaveRenderWork, fail: failRenderWork,
    disconnect: disconnectRenderWork, destroy: destroyRenderWork, cancelRoot,
    remove: expectRenderRemoval, restoreRemoval: finishRenderRemoval, complete: whenRendered,
    blocked: observeBlocked,
  };

  function observeBlocked(element: Element, state: BlockedTarget): void {
    // A write in a captured render or while enrollment is open can unblock synchronously.
    if (active) {
      for (const completion of active) {
        (completion.b ??= new Set()).add(state);
      }
    }
    for (const completion of opening) {
      if (!active?.has(completion) && within(element, completion)) {
        (completion.b ??= new Set()).add(state);
      }
    }
  }

  return renderObserver;
}
