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
let snapshot: Map<object, Set<Work>> | undefined;
let active: Set<Completion> | undefined;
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

function deleteByKey<K extends object, V>(
  map: Map<K, Set<V>> | WeakMap<K, Set<V>> | undefined,
  key: K,
  value: V,
): void {
  const set = map?.get(key);
  if (set?.delete(value) && !set.size) map!.delete(key);
}

export function nextScopeNode(node: Node): Node | null {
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

function shadowHost(node: Node): Element | null {
  const tree = node.getRootNode();
  return tree.nodeType === 11 ? (tree as ShadowRoot).host ?? null : null;
}

export function inScope(
  element: Element, root: Node, renderRoot = (root as Element).shadowRoot ?? root,
): boolean {
  // Native containment proves inclusion, not exclusion through assigned slots.
  for (let node: Node | null = element; node; node = shadowHost(node)) {
    if (node === root || renderRoot.contains(node)) return true;
  }
  for (let node: Node | null = element; node; node = nextScopeNode(node)) {
    if (node === root) return true;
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
  const b = blocked;
  const ref = b?.[1].get(element);
  if (ref) {
    b![1].delete(element);
    b![0].delete(ref);
    b![2].unregister(ref);
  }
}

export function queueRenderTask(task: RenderTask): void {
  addByKey(pendingTasks ??= new Map(), task.element, task);
  if (observingRender) renderState?.e(task.element, task, true);
}

export function startRenderTask(element: Element): RenderTask {
  const task: RenderTask = { element };
  queueRenderTask(task);
  return task;
}

export function enterRenderTask(task: RenderTask): Set<Completion> | undefined {
  const previous = active;
  if (renderState && observingRender && pendingTasks?.get(task.element)?.has(task)) {
    renderState.p(task.element, task);
    active = renderState.o.get(task);
  }
  return previous;
}

export function leaveRenderTask(previous: Set<Completion> | undefined): void {
  active = previous;
}

export function associateRenderTask(task: RenderTask, element: WorkElement): boolean {
  const observers = observingRender ? renderState?.o.get(task) : undefined;
  let associated = false;
  if (observers) {
    for (const completion of observers) {
      renderState!.i(element, completion);
      associated ||= completion.j.has(element);
    }
  }
  return associated;
}

function endRenderTask(
  task: RenderTask,
  cancel: boolean,
  error?: { readonly value: unknown },
): void {
  deleteByKey(pendingTasks, task.element, task);
  snapshot = undefined;
  const state = renderState;
  const observers = state?.o.get(task);
  if (!state || !observers) return;
  state.o.delete(task);
  for (const completion of observers) {
    completion.j.delete(task);
    completion.t--;
    if (cancel && !active?.has(completion)) state.r(completion, null);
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
  return !!((gated?.get(element) ?? 0) & kind);
}

export function finishRenderWork(element: WorkElement, kind: number): void {
  if (!gated && !renderState) return;
  if (gated) {
    const remaining = (gated.get(element) ?? 0) & ~kind;
    if (remaining) gated.set(element, remaining);
    else {
      gated.delete(element);
      snapshot = undefined;
    }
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
  const b = blocked ??= [
    new Set<BlockedTarget>(),
    new WeakMap(),
    new FinalizationRegistry(ref => { b[0].delete(ref); }),
  ];
  let state = b[1].get(element);
  if (state) state.r = reason;
  else {
    b[1].set(element, state = Object.assign(new WeakRef(element), { r: reason }));
    b[0].add(state);
    b[2].register(element, state, state);
  }
  if (observingRender) renderState?.b(element, state);
}

export function destroyRenderWork(element: WorkElement): void {
  unblockRenderWork(element);
  if (renderState) renderState.d(element);
  else {
    gated?.delete(element);
    finishRender(element);
  }
  const tasks = pendingTasks?.get(element);
  if (tasks) for (const task of tasks) cancelRenderTask(task);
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
    if (!(renderState = cachedState?.deref())) cachedState = new WeakRef(renderState = createRenderObserver());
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
  let openingCount = 0;
  const completionsByRoot = new Map<Element, Set<Completion>>();
  let pendingCallbacks: Set<Completion> | undefined;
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
    let snap = snapWork ? snapshot : undefined;
    if (!open && !snap) return;
    for (let cur: Node | null = element; cur; cur = nextScopeNode(cur)) {
      if (snap) {
        if ((cur as Element).assignedSlot || (cur.parentNode as Element | null)?.shadowRoot) {
          addByKey(snap, snap, snapWork!);
          snap = undefined;
          if (!open) break;
        } else addByKey(snap, cur, snapWork!);
      }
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
      for (const tasks of pendingTasks.values()) {
        for (const task of tasks) visit(task.element, task);
      }
    }
  }

  function settleCallback(completion: Completion, run: boolean): void {
    const callback = completion.c;
    completion.c = undefined;
    if (!pendingCallbacks?.delete(completion)) return;
    try {
      completion.y(run && completion.r.isConnected ? callback!() : undefined);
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

  function closeOpening(completion: Completion, next: 0 | 1): void {
    if (completion.s === 2 && !--openingCount) snapshot = undefined;
    completion.s = next;
  }

  function release(completion: Completion, error?: { readonly value: unknown } | null): void {
    if (!completion.s) return;
    closeOpening(completion, 0);
    deleteByKey(completionsByRoot, completion.r, completion);
    if (!completionsByRoot.size) {
      observingRender = false;
      observeRender(undefined);
      expectedRemovals = snapshot = undefined;
      syncContract();
    }
    for (const work of completion.j) {
      dropWorkObserver(work, completion);
      deleteByKey(expectedRemovals, work, completion);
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
    if (completion.b) {
      for (const reference of completion.b) {
        const element = reference.deref();
        if (element && blocked?.[1].get(element) === reference && within(element, completion)) {
          release(completion, { value: invalidState(element, reference.r) });
          return true;
        }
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
    if (active) for (const completion of active) include(element, completion, work);
    if (queued && snapshot?.has(shadowHost(element)!) && !snapshot.has(element.getRootNode())) {
      snapshot = undefined;
    }
    forOpeningAt(
      element,
      completion => { includeInScope(element, completion, work); },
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
    snapshot = undefined;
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
      executing.pop();
      failRenderWork(element, error, true);
      throw error;
    }
  }

  function leaveRenderWork(
    element: WorkElement,
    previous: Set<Completion> | undefined,
  ): void {
    active = previous;
    if (executing.pop() === element && !element[RENDER_PENDING]) schedulerHooks[2](element);
  }

  function failRenderWork(element: Element, error: unknown, observedOnly?: boolean): void {
    const box = { value: error };
    const work = observersByWork.get(element);
    if (work) for (const completion of work) release(completion, box);
    if (!observedOnly) forOpeningAt(element, completion => { release(completion, box); });
  }

  function disconnectRenderWork(element: Element): void {
    snapshot = undefined;
    const tasks = pendingTasks?.get(element);
    if (element.isConnected) {
      pruneObservers(element, element, true);
      if (tasks) for (const task of tasks) pruneObservers(element, task);
      return;
    }
    cancelRoot(element);
    const work = observersByWork.get(element);
    if (active && removing?.some(root => inScope(element, root))) {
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
    cancelRoot(element);
    const expected = expectedRemovals?.get(element);
    const work = observersByWork.get(element);
    if (work) {
      for (const completion of work) {
        if (!expected?.has(completion)) release(completion, null);
      }
    }
    // Destroyed frames cannot keep a replacement generation executing.
    for (let i = 0; i < executing.length; i++) {
      if (executing[i] === element) executing[i] = undefined;
    }
    gated?.delete(element);
    finishRender(element);
    detach(element);
  }

  function expectRenderRemoval(
    node: Node,
    end?: Node,
  ): readonly Node[] | undefined {
    const previous = removing;
    if (observingRender) {
      const nodes = end ? [] : [node];
      if (end) {
        for (let current = node.nextSibling; current && current !== end; current = current.nextSibling) {
          nodes.push(current);
        }
      }
      removing = nodes;
    }
    return previous;
  }

  function scanSnapshot(completion: Completion, key: object, direct?: boolean): void {
    const items = snapshot!.get(key);
    if (items) {
      for (const work of items) {
        (direct ? includeInScope : include)(
          (work as WorkElement).nodeType ? work as WorkElement : (work as RenderTask).element,
          completion,
          work,
        );
      }
    }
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
      if (openingCount > 1) {
        if (!snapshot) {
          snapshot = new Map();
          forEachPending((el, work) => { forOpeningAt(el, undefined, work ?? el); });
        }
        scanSnapshot(completion, element, true);
        // Catch light children newly slotted by a late attachShadow() after snapshot build.
        for (let node: Node | null = element, host: Element | null; (host = shadowHost(node)); node = host) {
          if (!snapshot.has(node.getRootNode())) scanSnapshot(completion, host);
        }
        scanSnapshot(completion, snapshot);
      } else {
        forEachPending((el, work) => { include(el, completion, work); });
      }
      if (blocked) {
        for (const reference of blocked[0]) {
          const target = reference.deref();
          if (!target) blocked[0].delete(reference);
          else if (within(target, completion)) addBlocked(completion, reference);
        }
      }
      queueMicrotask(() => {
        if (completion.s === 2) closeOpening(completion, 1);
        if (completion.t || !rejectBlocked(completion)) settle(completion);
      });
    } catch (error) {
      snapshot = undefined;
      release(completion, { value: error });
    }
    return promise;
  }

  const schedulerHooks = [
    (target: Element, kind?: number): void => {
      queueUnobservedWork(target, kind);
      if (observingRender) {
        if (target.isConnected) expectedRemovals?.delete(target);
        enroll(target, undefined, true);
      }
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

  // Compact observer keys shared with module-level task/work helpers and RenderObserverLike:
  // b=observeBlocked, c=disconnect, d=destroy, e=enroll, f=finishSchedulerWork,
  // g=hasPendingCallbacks, i=include, l=leave, m=expectRemoval, n=enter, o=observersByWork,
  // p=pruneObservers, q=queueSchedulerWork, r=release, s=settle, u=restoreRemoval,
  // w=whenRendered, x=fail.
  const renderObserver = {
    q: schedulerHooks[0],
    f: schedulerHooks[2],
    e: enroll, i: include, r: release, s: settle, p: pruneObservers, o: observersByWork,
    get g() { return !!pendingCallbacks?.size; },
    n: enterRenderWork, l: leaveRenderWork, x: failRenderWork,
    c: disconnectRenderWork, d: destroyRenderWork,
    m: expectRenderRemoval, u(p: readonly Node[] | undefined) { removing = p; }, w: whenRendered,
    b: observeBlocked,
  };

  function addBlocked(completion: Completion, state: BlockedTarget): void {
    (completion.b ??= new Set()).add(state);
  }

  function observeBlocked(element: Element, state: BlockedTarget): void {
    // A write in a captured render or while enrollment is open can unblock synchronously.
    if (active) for (const completion of active) addBlocked(completion, state);
    forOpeningAt(element, completion => { addBlocked(completion, state); });
  }

  return renderObserver;
}
