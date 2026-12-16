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
import {
  installRenderCompletionOps,
  setRenderCompletionState,
} from './render-completion-contract.js';

declare const __WEBUI_DEV__: boolean;

interface WorkElement extends Element {
  [RENDER_PENDING]?: number;
}

type Work = WorkElement | RenderTask;

interface Completion {
  /** Root element being awaited. */
  readonly r: Element;
  /** Positive containment root (`shadowRoot ?? root`). */
  q: Node;
  /** Tracked active work items. */
  readonly j: Set<Work>;
  /** Shared observer set for non-overlapping jobs. */
  g?: Set<Completion>;
  readonly y: (value?: unknown) => void;
  readonly n: (error: unknown) => void;
  c: (() => unknown) | undefined;
  /** Pending task count. */
  t: number;
  /** Open state: `2` = opening, `1` = open, `0` = released. */
  s: 0 | 1 | 2;
  /** Active blockers. */
  b?: Set<BlockedTarget>;
}

export interface RenderTask {
  readonly element: Element;
}

type BlockedTarget = WeakRef<Element> & { r: string };
type BlockedRefs = [Set<BlockedTarget>, WeakMap<Element, BlockedTarget>, FinalizationRegistry<BlockedTarget>];

export const UPDATE_WORK = 1;
export const MOUNT_WORK = 2;
export const STYLE_WORK = 4;
export let observingRender = false;

let gated: Map<WorkElement, number> | undefined;
let blocked: BlockedRefs | undefined;
let pendingTasks: Map<Element, Set<RenderTask>> | undefined;
type RenderObserverState = ReturnType<typeof createRenderObserver>;
let renderState: RenderObserverState | undefined;
export { renderState as renderWork };
let cachedState: WeakRef<RenderObserverState> | undefined;
let retiring = false;

function addByKey<K extends object, V>(
  map: Map<K, Set<V>> | WeakMap<K, Set<V>>,
  key: K,
  value: V,
): void {
  let set = map.get(key);
  if (!set) map.set(key, set = new Set());
  set.add(value);
}

function deleteByKey<K, V>(map: Map<K, Set<V>>, key: K, value: V): boolean {
  const set = map.get(key);
  if (!set?.delete(value)) return false;
  if (!set.size) map.delete(key);
  return true;
}

function nextScopeNode(node: Node): Node | null {
  return (node as Element).assignedSlot ?? node.parentNode ??
    (node.nodeType === 11 ? (node as ShadowRoot).host ?? null : null);
}

function syncContract(): void {
  setRenderCompletionState(observingRender, renderState);
}

function scheduleRetire(): void {
  if (observingRender || retiring || renderState?.g) return;
  retiring = true;
  queueMicrotask(() => {
    retiring = false;
    if (!observingRender && !renderState?.g) {
      renderState = undefined;
      syncContract();
    }
  });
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
    node = nextScopeNode(node);
  }
  return false;
}

function within(element: Element, completion: Completion): boolean {
  return inScope(element, completion.r, completion.q);
}

function invalidState(element: Element, reason: string): DOMException {
  return new DOMException(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `[WebUI] Cannot complete rendering for <${element.localName}>: ${reason}. Wait for component readiness before requesting render completion.`
      : `[WebUI] Cannot complete rendering for <${element.localName}>: ${reason}.`,
    'InvalidStateError',
  );
}

export function unblockRenderWork(element: Element): void {
  const ref = blocked?.[1].get(element);
  if (ref) {
    blocked![1].delete(element);
    blocked![0].delete(ref);
    blocked![2].unregister(ref);
  }
}

export function queueRenderTask(task: RenderTask): void {
  addByKey(pendingTasks ??= new Map(), task.element, task);
  if (observingRender) renderState?.e(task.element, task);
}

export function startRenderTask(element: Element): RenderTask {
  const task: RenderTask = { element };
  queueRenderTask(task);
  return task;
}

export function enterRenderTask(task: RenderTask): Set<Completion> | undefined {
  const state = renderState;
  const previous = state?.a;
  if (!state || !observingRender || !pendingTasks?.get(task.element)?.has(task)) return previous;
  state.p(task.element, task);
  state.a = state.o.get(task);
  return previous;
}

export function leaveRenderTask(previous: Set<Completion> | undefined): void {
  if (renderState) renderState.a = previous;
}

export function associateRenderTask(task: RenderTask, element: WorkElement): boolean {
  const state = renderState;
  const observers = observingRender ? state?.o.get(task) : undefined;
  if (!state || !observers) return false;
  let associated = false;
  for (const completion of observers) {
    state.i(element, completion);
    associated ||= completion.j.has(element);
  }
  return associated;
}

function endRenderTask(
  task: RenderTask,
  cancel: boolean,
  error?: { readonly value: unknown },
): void {
  if (pendingTasks) deleteByKey(pendingTasks, task.element, task);
  const state = renderState;
  const observers = state?.o.get(task);
  if (!state || !observers) return;
  state.o.delete(task);
  for (const completion of observers) {
    completion.j.delete(task);
    completion.t--;
    if (cancel && !state.a?.has(completion)) state.r(completion, null);
    else if (error) state.r(completion, error);
    else state.s(completion);
  }
}

export function finishRenderTask(task: RenderTask, error?: { readonly value: unknown }): void {
  endRenderTask(task, false, error);
}

export function cancelRenderTask(task: RenderTask): void {
  endRenderTask(task, true);
}

export function queueRenderWork(element: WorkElement, kind: number, immediate = false): boolean {
  if (immediate && !observingRender) return false;
  if (renderState) renderState.q(element, kind);
  else queueUnobservedWork(element, kind);
  return true;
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
  renderState?.f(element);
}

export function invokeRenderCallback(
  element: Element, callback: (oldValue: unknown, newValue: unknown) => void,
  oldValue?: unknown, newValue?: unknown,
): void {
  const observed = observingRender;
  const previous = observed ? renderState?.n(element) : undefined;
  try {
    callback.call(element, oldValue, newValue);
  } catch (error) {
    renderState?.x(element, error);
    throw error;
  } finally {
    if (observed) renderState?.l(element, previous);
  }
}

export function blockRenderWork(element: Element, reason: string): void {
  if (!blocked) {
    const set = new Set<BlockedTarget>();
    blocked = [set, new WeakMap(), new FinalizationRegistry(ref => { set.delete(ref); })];
  }
  let state = blocked[1].get(element);
  if (state) state.r = reason;
  else {
    state = Object.assign(new WeakRef(element), { r: reason });
    blocked[1].set(element, state);
    blocked[0].add(state);
    blocked[2].register(element, state, state);
  }
  if (observingRender) renderState?.b(element, state);
}

export function destroyRenderWork(element: WorkElement): void {
  unblockRenderWork(element);
  renderState?.k(element);
  const tasks = pendingTasks?.get(element);
  if (tasks) for (const task of tasks) cancelRenderTask(task);
  if (renderState) renderState.d(element);
  else {
    gated?.delete(element);
    finishRender(element);
  }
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
    syncContract();
  }
  return renderState.w(element, callback) as Promise<Awaited<T> | undefined | void>;
}

/** Install render-completion tracking and `$whenRendered()` support. */
export function installRenderCompletionRuntime(): void {
  installRenderCompletionOps([
    queueRenderWork,
    finishRenderWork,
    invokeRenderCallback,
    blockRenderWork,
    unblockRenderWork,
    destroyRenderWork,
    whenRendered,
  ]);
  syncContract();
}

function createRenderObserver() {
  let active: Set<Completion> | undefined;
  let openingCount = 0;
  const completionsByRoot = new Map<Element, Set<Completion>>();
  let pendingCallbacks: Set<Completion> | undefined;
  let snapshot: Map<Node, Set<Work>> | undefined;
  const observersByWork = new WeakMap<Work, Set<Completion>>();
  // Execution is LIFO; destruction tombstones only the old generation's frames.
  const executing: Array<WorkElement | undefined> = [];
  let expectedRemovals: WeakMap<Work, Set<Completion>> | undefined;
  let removing: readonly Node[] | undefined;

  function forOpeningAt(
    element: Element,
    visit?: (completion: Completion) => void,
    snapWork?: Work,
  ): void {
    const open = visit && openingCount;
    if (!open && !snapWork) return;
    for (let cur: Node | null = element; cur; cur = nextScopeNode(cur)) {
      if (snapWork) addByKey(snapshot!, cur, snapWork);
      if (open) {
        const matches = completionsByRoot.get(cur as Element);
        if (matches) {
          for (const completion of matches) {
            if (completion.s === 2) visit(completion);
          }
        }
      }
    }
  }

  function forEachPending(visit: (element: WorkElement, work?: Work) => void): void {
    for (const node of pendingRenders) if (node) visit(node);
    if (gated) for (const node of gated.keys()) visit(node);
    if (pendingTasks) {
      for (const [el, tasks] of pendingTasks) {
        for (const task of tasks) visit(el, task);
      }
    }
  }

  function ensureSnapshot(): Map<Node, Set<Work>> {
    if (!snapshot) {
      snapshot = new Map();
      forEachPending((el, work) => { forOpeningAt(el, undefined, work ?? el); });
    }
    return snapshot;
  }

  function settleCallback(completion: Completion, run: boolean): void {
    const callback = completion.c;
    completion.c = undefined;
    if (!pendingCallbacks?.delete(completion)) return;
    try {
      completion.y(run && callback && completion.r.isConnected ? callback() : undefined);
    } catch (error) {
      completion.n(error);
    } finally {
      scheduleRetire();
    }
  }

  function dropWorkObserver(work: Work, completion: Completion): void {
    const waiters = observersByWork.get(work);
    if (waiters?.size === 1) observersByWork.delete(work);
    else waiters?.delete(completion);
  }

  function release(completion: Completion, error?: { readonly value: unknown } | null): void {
    if (!completion.s) return;
    if (completion.s === 2 && !--openingCount) snapshot = undefined;
    completion.s = 0;
    deleteByKey(completionsByRoot, completion.r, completion);
    observingRender = completionsByRoot.size !== 0;
    syncContract();
    if (!observingRender) {
      observeRender(undefined);
      expectedRemovals = snapshot = undefined;
    }
    for (const work of completion.j) {
      dropWorkObserver(work, completion);
      const expected = expectedRemovals?.get(work);
      if (expected?.delete(completion) && !expected.size) {
        expectedRemovals?.delete(work);
      }
    }
    completion.j.clear();
    completion.b?.clear();
    const callback = completion.c;
    // Teardown releases observation without resuming obsolete async effects;
    // guarded callbacks skip invocation and settle to undefined so cleanup runs.
    if (error !== undefined) {
      completion.c = undefined;
      if (error) completion.n(error.value);
      else if (callback) completion.y(undefined);
    } else if (callback) {
      // Keep the completion cancellable until the microtask actually enters the
      // callback so disconnects or same-turn reconnects in between still win.
      (pendingCallbacks ??= new Set()).add(completion);
      queueMicrotask(() => { settleCallback(completion, true); });
      return;
    } else {
      completion.y();
    }
    scheduleRetire();
  }

  function rejectBlocked(completion: Completion): boolean {
    if (!completion.b) return false;
    for (const reference of completion.b) {
      const element = reference.deref();
      const state = element && blocked?.[1].get(element);
      if (element && state === reference && within(element, completion)) {
        release(completion, { value: invalidState(element, state.r) });
        return true;
      }
    }
    return false;
  }

  function settle(completion: Completion): void {
    if (completion.j.size || completion.s === 2) return;
    if (!rejectBlocked(completion)) release(completion);
  }

  function includeInScope(element: WorkElement, completion: Completion, work: Work = element): void {
    if (completion.j.has(work) || !completion.s) return;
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

  function include(element: WorkElement, completion: Completion, work: Work = element): void {
    if (!completion.j.has(work) && completion.s && within(element, completion)) {
      includeInScope(element, completion, work);
    }
  }

  function enroll(element: WorkElement, work?: Work, queued = false): void {
    const current = active;
    if (current) {
      for (const completion of current) include(element, completion, work);
    }
    forOpeningAt(
      element,
      completion => { if (!current?.has(completion)) includeInScope(element, completion, work); },
      queued && snapshot ? (work ?? element) : undefined,
    );
  }

  function lostScope(
    element: Element,
    completion: Completion,
    expected?: Set<Completion>,
  ): boolean {
    return (!element.isConnected || !within(element, completion)) &&
      !expected?.has(completion);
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
      if (lostScope(element, completion, expected)) release(completion, null);
      else settle(completion);
    }
  }

  function pruneObservers(element: Element, work: Work, checkExpected = false): void {
    const observers = observersByWork.get(work);
    if (!observers) return;
    const expected = checkExpected ? expectedRemovals?.get(element) : undefined;
    for (const completion of observers) {
      if (lostScope(element, completion, expected)) release(completion, null);
    }
  }

  function failObserved(element: Element, error: unknown): void {
    const work = observersByWork.get(element);
    if (work) {
      for (const completion of work) release(completion, { value: error });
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
      failObserved(element, error);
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
    failObserved(element, error);
    forOpeningAt(element, completion => { release(completion, { value: error }); });
  }

  function disconnectRenderWork(element: Element): void {
    snapshot = undefined;
    if (element.isConnected) {
      pruneObservers(element, element, true);
      const movedTasks = pendingTasks?.get(element);
      if (movedTasks) for (const task of movedTasks) pruneObservers(element, task);
      return;
    }
    cancelRoot(element);
    const work = observersByWork.get(element);
    const tasks = pendingTasks?.get(element);
    if ((work || tasks) && active && removing?.some(root => inScope(element, root))) {
      if (work) {
        for (const completion of work) {
          if (active.has(completion)) {
            addByKey(expectedRemovals ??= new WeakMap(), element, completion);
          }
        }
      }
      if (tasks) {
        for (const task of tasks) {
          const observers = observersByWork.get(task);
          if (!observers) continue;
          for (const completion of observers) {
            if (!active.has(completion)) continue;
            dropWorkObserver(task, completion);
            completion.j.delete(task);
            completion.t--;
            settle(completion);
          }
        }
      }
    }
  }

  function cancelRoot(element: Element): void {
    const roots = completionsByRoot.get(element);
    if (roots) {
      for (const completion of roots) release(completion, null);
    }
    if (pendingCallbacks) {
      for (const completion of pendingCallbacks) {
        if (completion.r === element) settleCallback(completion, false);
      }
    }
  }

  function destroyRenderWork(element: WorkElement): void {
    snapshot = undefined;
    const work = observersByWork.get(element);
    if (work) {
      for (const completion of work) {
        if (!expectedRemovals?.get(element)?.has(completion)) {
          release(completion, null);
        }
      }
    }
    // Destroyed frames cannot keep a replacement generation executing.
    for (let i = 0; i < executing.length; i++) {
      if (executing[i] === element) executing[i] = undefined;
    }
    gated?.delete(element);
    finishRender(element);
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
    const promise = new Promise<unknown>((y, n) => {
      completion = {
        r: element,
        q: element,
        j: new Set(),
        y,
        n,
        c: callback,
        t: 0,
        s: 2,
      };
    });
    openingCount++;
    addByKey(completionsByRoot, element, completion);
    observingRender = true;
    syncContract();
    observeRender(schedulerHooks);
    try {
      // Only a positive containment shortcut; live ancestry remains authoritative.
      completion.q = element.shadowRoot ?? element;
      if (openingCount < 2 && !snapshot) {
        forEachPending((el, work) => { include(el, completion, work); });
      } else {
        const items = ensureSnapshot().get(element);
        if (items) {
          for (const work of items) {
            const taskEl = (work as RenderTask).element;
            if (taskEl && pendingTasks?.get(taskEl)?.has(work as RenderTask)) {
              includeInScope(taskEl, completion, work);
            } else if ((work as WorkElement)[RENDER_PENDING] || gated?.has(work as WorkElement)) {
              includeInScope(work as WorkElement, completion);
            }
          }
        }
      }
      if (blocked) {
        for (const reference of blocked[0]) {
          const target = reference.deref();
          if (!target) blocked[0].delete(reference);
          else if (within(target, completion)) (completion.b ??= new Set()).add(reference);
        }
      }
      queueMicrotask(() => {
        if (completion.s === 2) {
          completion.s = 1;
          if (!--openingCount) snapshot = undefined;
        }
        if (!completion.t && rejectBlocked(completion)) return;
        settle(completion);
      });
    } catch (error) {
      snapshot = undefined;
      release(completion, { value: error });
    }
    return promise;
  }

  const schedulerHooks = [
    (target: Element, kind?: number): void => {
      if (expectedRemovals && observingRender && target.isConnected) expectedRemovals.delete(target);
      queueUnobservedWork(target, kind);
      if (observingRender) enroll(target, undefined, true);
    },
    (target: RenderTarget): void => {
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
    (target: WorkElement): void => {
      if (!executing.includes(target) && !gated?.has(target)) detach(target);
    },
  ] as const;

  const renderObserver = {
    q: schedulerHooks[0],
    f: schedulerHooks[2],
    e(element: WorkElement, work?: Work): void {
      enroll(element, work, !!work);
    },
    i: include, r: release, s: settle, p: pruneObservers, o: observersByWork,
    get a() { return active; },
    set a(previous: Set<Completion> | undefined) { active = previous; },
    get g() { return !!pendingCallbacks?.size; },
    n: enterRenderWork, l: leaveRenderWork, x: failRenderWork,
    c: disconnectRenderWork, d: destroyRenderWork, k: cancelRoot,
    m: expectRenderRemoval, u: finishRenderRemoval, w: whenRendered,
    b: observeBlocked,
  };

  function observeBlocked(element: Element, state: BlockedTarget): void {
    // A write in a captured render or while enrollment is open can unblock synchronously.
    if (active) {
      for (const completion of active) {
        (completion.b ??= new Set()).add(state);
      }
    }
    forOpeningAt(element, completion => {
      if (!active?.has(completion)) (completion.b ??= new Set()).add(state);
    });
  }

  return renderObserver;
}
