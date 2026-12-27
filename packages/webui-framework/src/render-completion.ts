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
let snapshot: Map<object, Set<Work> | undefined> | undefined;
let active: Set<Completion> | undefined;
type RenderObserverState = ReturnType<typeof createRenderObserver>;
let renderState: RenderObserverState | undefined;
export { renderState as renderWork };
let cachedState: WeakRef<RenderObserverState> | undefined;
let retiring = false;

function addByKey<K extends object, V>(
  map: Map<K, Set<V> | undefined> | WeakMap<K, Set<V>>,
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
  if (set?.has(value)) set.size === 1 ? map!.delete(key) : set.delete(value);
}

export function nextScopeNode(node: Node): Node | null {
  return (node as Element).assignedSlot ?? node.parentNode ??
    (node.nodeType === 11 ? (node as ShadowRoot).host ?? null : null);
}

function syncContract(): void {
  setRenderCompletionState(observingRender, renderState);
}

function retireObserver(): void {
  retiring = false;
  if (!observingRender && !renderState?.g) {
    renderState = undefined;
    syncContract();
  }
}

function scheduleRetire(): void {
  if (observingRender || retiring || renderState?.g) return;
  retiring = true;
  queueMicrotask(retireObserver);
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
      : `[WebUI] <${element.localName}>: ${reason}.`,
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

/** Whether any high-priority activation or boundary render task is currently in flight. */
export const hasPendingRenderTasks = (): boolean => !!pendingTasks?.size;

export function queueRenderTask(task: RenderTask): void {
  addByKey(pendingTasks ??= new Map(), task.element, task);
  if (observingRender) renderState?.e(task.element, task, true);
}

export const startRenderTask = (element: Element): RenderTask => {
  const task: RenderTask = { element };
  queueRenderTask(task);
  return task;
};

export function enterRenderTask(task: RenderTask): Set<Completion> | undefined {
  const previous = active;
  if (renderState && observingRender && pendingTasks?.get(task.element)?.has(task)) {
    renderState.p(task.element, task);
    active = renderState.o.get(task);
  }
  return previous;
}

export const leaveRenderTask = (previous: Set<Completion> | undefined): void => {
  active = previous;
};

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

export const finishRenderTask = (task: RenderTask, error?: { readonly value: unknown }): void =>
  endRenderTask(task, false, error);

export const cancelRenderTask = (task: RenderTask): void => endRenderTask(task, true);

export function queueRenderWork(element: WorkElement, kind: number, immediate = false): boolean {
  if (immediate && !observingRender) return false;
  (gated ??= new Map()).set(element, gated.get(element)! | kind);
  if (observingRender) renderState?.q(element);
  return true;
}

export const hasRenderWork = (element: WorkElement, kind: number): boolean =>
  !!(gated?.get(element)! & kind);

export function finishRenderWork(element: WorkElement, kind: number): void {
  const r = gated ? gated.get(element)! & ~kind : 0;
  if (gated) r ? gated.set(element, r) : gated.delete(element);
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
    return Promise.reject(new TypeError(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'Expected a function callback.'
        : 'Callback.',
    ));
  }
  // Each abandoned wait is independent so no shared promise retains callers.
  if (!element.isConnected) {
    return callback ? Promise.resolve(undefined) : new Promise<void>(() => {});
  }
  if (unavailable) return Promise.reject(invalidState(element, unavailable));
  renderState ??= cachedState?.deref();
  if (!renderState) cachedState = new WeakRef(renderState = createRenderObserver());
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
    undefined,
    {
      q: queueRenderTask,
      n: enterRenderTask,
      l: (previous) => leaveRenderTask(previous as Set<Completion> | undefined),
      f: finishRenderTask,
      c: cancelRenderTask,
      a: associateRenderTask,
      s: inScope,
    },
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
  let removing: Set<Node> | undefined;
  let spareJ: Set<Work> | undefined;
  const resolved = Promise.resolve();
  // A lone root needs no membership indexes until another observer or
  // descendant joins it. Keep the same opening microtask across promotion.
  let solo: Completion | undefined;

  function index(completion: Completion): void {
    openingCount++;
    addByKey(completionsByRoot, completion.r, completion);
  }

  function promoteSolo(): void {
    const c = solo;
    if (!c) return;
    solo = undefined;
    index(c);
    const el = c.r as WorkElement;
    if (executing.length || el[RENDER_PENDING] || gated?.has(el)) include(el, c, el, true);
    if (executing.length) active = observersByWork.get(el);
  }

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
        } else if (cur.nodeType === 11 && !snap.has(cur) && snap.has((cur as ShadowRoot).host)) {
          snapshot = snap = undefined;
        } else {
          const sr = !snap.has(cur) && (cur as Element).shadowRoot;
          if (sr) snap.set(sr, snap.get(sr));
          addByKey(snap, cur, snapWork!);
        }
        if (!snap && !open) break;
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

  function closeOpening(completion: Completion, next: 0 | 1): void {
    if (completion.s === 2 && !--openingCount) snapshot = undefined;
    completion.s = next;
  }

  function setObserving(on: boolean): void {
    observingRender = on;
    observeRender(on ? schedulerHooks : undefined);
    syncContract();
  }

  function release(completion: Completion, error?: { readonly value: unknown } | null): void {
    if (!completion.s) return;
    closeOpening(completion, 0);
    deleteByKey(completionsByRoot, completion.r, completion);
    if (!completionsByRoot.size) {
      expectedRemovals = snapshot = undefined;
      setObserving(false);
    }
    for (const work of completion.j) {
      deleteByKey(observersByWork, work, completion);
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

  function include(
    element: WorkElement,
    completion: Completion,
    work: Work = element,
    checked?: boolean,
  ): void {
    if (completion.j.has(work) || !completion.s || (!checked && !within(element, completion))) return;
    let observers = observersByWork.get(work);
    if (!observers) {
      observersByWork.set(work, completion.g ??= new Set<Completion>().add(completion));
    } else if (!observers.has(completion)) {
      // A single observer is shared across its jobs; only overlaps need a copy.
      if (observers.size === 1) observersByWork.set(work, observers = new Set(observers));
      observers.add(completion);
    }
    completion.j.add(work);
    if (work !== element) completion.t++;
  }

  function enroll(element: WorkElement, work?: Work, queued = false): void {
    promoteSolo();
    if (active) for (const completion of active) include(element, completion, work);
    if (openingCount) {
      forOpeningAt(
        element,
        completion => { include(element, completion, work, true); },
        queued && snapshot ? (work ?? element) : undefined,
      );
    }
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
    if (solo && queued && element === solo.r && element.isConnected) {
      executing.push(element);
      return active;
    }
    promoteSolo();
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

  function finishIfIdle(target: WorkElement): void {
    if (solo) {
      if (target !== solo.r || target.isConnected) return;
      promoteSolo();
      cancelRoot(target);
    }
    if (!executing.includes(target) && !gated?.has(target)) detach(target);
  }

  function leaveRenderWork(
    element: WorkElement,
    previous: Set<Completion> | undefined,
  ): void {
    active = previous;
    if (executing.pop() === element && !element[RENDER_PENDING]) finishIfIdle(element);
  }

  function failRenderWork(element: Element, error: unknown, observedOnly?: boolean): void {
    promoteSolo();
    const box = { value: error };
    const work = observersByWork.get(element);
    if (work) for (const completion of work) release(completion, box);
    if (!observedOnly) forOpeningAt(element, completion => { release(completion, box); });
  }

  function disconnectRenderWork(element: Element): void {
    promoteSolo();
    snapshot = undefined;
    const tasks = pendingTasks?.get(element);
    if (element.isConnected) {
      pruneObservers(element, element, true);
      if (tasks) for (const task of tasks) pruneObservers(element, task);
      return;
    }
    cancelRoot(element);
    const work = observersByWork.get(element);
    let cur: Node | null = active && removing ? element : null;
    while (cur && !removing!.has(cur)) cur = nextScopeNode(cur);
    if (cur) {
      if (work) {
        for (const completion of work) {
          if (active!.has(completion)) {
            addByKey(expectedRemovals ??= new WeakMap(), element, completion);
          }
        }
      }
      if (tasks) {
        for (const task of tasks) {
          const observers = observersByWork.get(task);
          if (!observers) continue;
          for (const completion of observers) {
            if (!active!.has(completion)) continue;
            deleteByKey(observersByWork, task, completion);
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
    promoteSolo();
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
    end?: Node | null,
  ): Set<Node> | undefined {
    if (executing.length) promoteSolo();
    const previous = removing;
    if (observingRender && active) {
      const s = removing = new Set<Node>();
      if (end === undefined) s.add(node);
      else for (let n = node.nextSibling; n && n !== end; n = n.nextSibling) s.add(n);
    }
    return previous;
  }

  function scanSnapshot(completion: Completion, key: object, direct?: boolean): void {
    const items = snapshot!.get(key);
    if (items) {
      for (const work of items) {
        include(
          (work as WorkElement).nodeType ? work as WorkElement : (work as RenderTask).element,
          completion,
          work,
          direct,
        );
      }
    }
  }

  function close(completion: Completion): void {
    if (solo === completion) {
      const root = completion.r as WorkElement;
      if (!root[RENDER_PENDING] && !gated?.has(root)) {
        solo = undefined;
        spareJ = completion.j;
        if (!pendingCallbacks?.size) renderState = undefined;
        setObserving(false);
        completion.y();
        return;
      }
      promoteSolo();
    }
    if (completion.s === 2) closeOpening(completion, 1);
    if (completion.t || !rejectBlocked(completion)) settle(completion);
  }

  function discoverPending(completion: Completion): void {
    const element = completion.r;
    if (openingCount > 1 && !snapshot) {
      snapshot = new Map();
      forEachPending((el, work) => { forOpeningAt(el, undefined, work ?? el); });
    }
    if (openingCount > 1 && snapshot) {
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
  }

  function whenRendered(element: Element, callback?: () => unknown): Promise<unknown> {
    promoteSolo();
    let completion!: Completion;
    const j = spareJ ?? new Set<Work>();
    spareJ = undefined;
    const promise = new Promise<unknown>((y, n) => {
      completion = {
        r: element,
        q: element,
        j,
        y,
        n,
        c: callback,
        t: 0,
        s: 2,
      };
    });
    if (
      !observingRender && !executing.length && !callback && !gated?.size
      && !pendingTasks?.size && !blocked?.[0].size
      && (!pendingRenders.length || (pendingRenders.length === 1 && pendingRenders[0] === element))
    ) solo = completion;
    else index(completion);
    setObserving(true);
    try {
      // Only a positive containment shortcut; live ancestry remains authoritative.
      completion.q = element.shadowRoot ?? element;
      if (solo === completion) {
        void resolved.then(() => close(completion));
      } else {
        discoverPending(completion);
        queueMicrotask(() => close(completion));
      }
    } catch (error) {
      if (solo === completion) promoteSolo();
      snapshot = undefined;
      release(completion, { value: error });
    }
    return promise;
  }

  const schedulerHooks = [
    (target: Element): void => {
      if (solo && target === solo.r) return;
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
      } catch (error) {
        failRenderWork(target, error, true);
        throw error;
      } finally {
        leaveRenderWork(target, previous);
      }
    },
    (target: WorkElement): void => {
      if (solo && executing.length) return;
      snapshot = undefined;
      finishIfIdle(target);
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
    m: expectRenderRemoval, u(p: unknown) { removing = p as Set<Node> | undefined; }, w: whenRendered,
    b: observeBlocked,
  };

  function addBlocked(completion: Completion, state: BlockedTarget): void {
    (completion.b ??= new Set()).add(state);
  }

  function observeBlocked(element: Element, state: BlockedTarget): void {
    promoteSolo();
    // A write in a captured render or while enrollment is open can unblock synchronously.
    if (active) for (const c of active) addBlocked(c, state);
    forOpeningAt(element, c => addBlocked(c, state));
  }

  return renderObserver;
}
