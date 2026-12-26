// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Tree-shakeable `<if lazy>` region loader, intent/idle/eager trigger scheduler,
 * deferred script coordinator, and stylesheet preload bridge for Build-time AOT Client JS.
 *
 * Gated behind `FEATURE_LAZY` (`__WEBUI_FEATURES__ & 128`) at call sites so apps
 * without `<if lazy>` drop this entire module to 0 B.
 */

import { componentStyleRuntime, requestLazyComponentStyles, styleTargetFor } from './style-runtime.js';
import {
  associateRenderTask,
  cancelRenderTask,
  enterRenderTask,
  finishRenderTask,
  isElementInRenderScope,
  leaveRenderTask,
  queueRenderTask,
  type RenderTask,
} from '../render-completion-contract.js';
import { registerTrustedTemplateBlock } from '../trusted-types-policy.js';
import {
  lazyStylesSink,
  setLazyAotEngine,
  type LazyErrorRecord,
  type LazyPriority,
} from './lazy-contract.js';
import type {
  AotBlockSpec,
  AotHost,
  AotHtmlBox,
  AotLazyRegionMeta,
  AotScope,
  AotView,
  ComponentStyles,
} from './aot-types.js';
import type { TemplateBlockMeta } from '../template-types.js';

export type { LazyPriority };

const TRIGGER_INTENT = 1;
const TRIGGER_IDLE = 2;
const TRIGGER_EAGER = 3;

const blocks = new Map<string, AotBlockSpec>();
const loaders = new Map<string, () => Promise<{ register(): void }>>();
const metas = new Map<string, AotLazyRegionMeta>();
const scripts = new Map<string, readonly (() => Promise<unknown>)[]>();
const scriptRuns = new Map<string, Promise<void>>();
const pendingMap = new Map<string, Promise<AotBlockSpec | undefined>>();
const terminalErrors = new Map<string, LazyErrorRecord>();
const regionUrls = new Map<string, string>();
const retryCount = new Map<string, number>();
const priorities = new Map<string, LazyPriority>();
const deferredStyles = new Map<string, ComponentStyles[]>();
let activeId: string | undefined;
let deferLinks = false;

function recordDeferred(styles: ComponentStyles): void {
  if (!activeId || !deferLinks) return;
  let list = deferredStyles.get(activeId);
  if (!list) deferredStyles.set(activeId, list = []);
  list.push(styles);
}

function flushDeferred(id: string): void {
  const list = deferredStyles.get(id);
  if (!list || !lazyStylesSink) return;
  deferredStyles.delete(id);
  for (let i = 0; i < list.length; i++) lazyStylesSink(list[i], false);
}

const intentByOwner = new Map<string, Set<string>>();
const armed = new Set<string>();
const watchedHosts = new WeakSet<Element>();
let docIntent = false;
let installed = false;

function registerBox(box: AotHtmlBox): void {
  if (!Object.isFrozen(box)) Object.freeze(box);
  registerTrustedTemplateBlock(box as unknown as TemplateBlockMeta);
}

interface PendingLazySlot {
  id: string;
  want: boolean;
  loading: boolean;
  end: Comment | null;
  rk: boolean;
  cas: number;
  dk: string | undefined;
  fl: boolean | undefined;
  gen: number;
  task?: RenderTask;
  failed?: boolean;
  transient?: boolean;
  reported?: boolean;
}

type LazyMountCb = (
  block: AotBlockSpec,
  end: Comment | null,
  rk: boolean,
  cas: number,
  dk: string | undefined,
  fl: boolean | undefined,
) => void;

let lazySlots: WeakMap<Comment, PendingLazySlot> | undefined;
let hydratingTasks: Map<RenderTask, { host: AotHost; start: Comment; end: Comment | null }> | undefined;

function nodeInRange(node: Node, start: Comment, end: Comment | null): boolean {
  const parent = start.parentNode;
  if (!parent) return false;
  for (let cur: Node | null = node; cur; ) {
    if (cur.parentNode === parent) {
      for (let sib: Node | null = start.nextSibling; sib && sib !== end; sib = sib.nextSibling) {
        if (sib === cur) return true;
      }
      return false;
    }
    cur = cur.parentNode ?? (cur.nodeType === 11 ? (cur as ShadowRoot).host ?? null : null);
  }
  return false;
}

function joinHydratedLazyMount(host: AotHost): void {
  if (!hydratingTasks?.size) return;
  for (const [task, range] of hydratingTasks) {
    if (isElementInRenderScope(host, range.host) && nodeInRange(host, range.start, range.end)) {
      associateRenderTask(task, host);
    }
  }
}

function clearSsrRange(start: Comment, end: Comment | null): void {
  const parent = start.parentNode;
  if (!parent) return;
  for (let cur: Node | null = start.nextSibling; cur && cur !== end; ) {
    const next = cur.nextSibling;
    parent.removeChild(cur);
    cur = next;
  }
  if (end?.parentNode === parent) parent.removeChild(end);
}

function cancelLazySlot(anchor: Comment, clearSsr = false): void {
  const pending = lazySlots?.get(anchor);
  if (!pending) return;
  pending.want = false;
  pending.gen++;
  pending.loading = false;
  if (pending.task) {
    hydratingTasks?.delete(pending.task);
    cancelRenderTask(pending.task);
    pending.task = undefined;
  }
  if (clearSsr && pending.end) {
    clearSsrRange(anchor, pending.end);
    pending.end = null;
  }
  if (pending.transient !== false) lazySlots!.delete(anchor);
}

function reportLazyError(host: AotHost, state: PendingLazySlot, raw: unknown, task?: RenderTask): void {
  const rec = raw && typeof raw === 'object' && 'error' in raw && 'transient' in raw
    ? (raw as LazyErrorRecord)
    : { error: raw, transient: true, url: undefined };
  state.loading = false;
  state.failed = true;
  state.transient = rec.transient;
  if (task) {
    hydratingTasks?.delete(task);
    if (state.task === task) state.task = undefined;
  }
  const allowed = host.dispatchEvent(new CustomEvent('lazyerror', {
    bubbles: true,
    composed: true,
    cancelable: true,
    detail: { region: state.id, url: rec.url ?? '', error: rec.error, transient: rec.transient },
  }));
  if (allowed && !state.reported) {
    state.reported = true;
    const report = (globalThis as { reportError?: (e: unknown) => void }).reportError;
    if (typeof report === 'function') report(rec.error);
    else console.error(rec.error);
  }
  if (task) finishRenderTask(task, { value: rec.error });
}

function runLazyActivation(
  host: AotHost,
  owner: AotView,
  idx: number,
  anchor: Comment,
  state: PendingLazySlot,
  mount: LazyMountCb,
): void {
  const gen = ++state.gen;
  const task: RenderTask = { element: host };
  state.task = task;
  queueRenderTask(task);
  if (state.end) (hydratingTasks ??= new Map()).set(task, { host, start: anchor, end: state.end });

  const abortIfStale = (): boolean => {
    if (state.gen === gen && state.want && owner.cd[idx] === anchor && anchor.parentNode) return false;
    hydratingTasks?.delete(task);
    if (state.task === task) state.task = undefined;
    cancelRenderTask(task);
    return true;
  };

  const failAct = (err: unknown): void => {
    if (state.gen !== gen) {
      hydratingTasks?.delete(task);
      cancelRenderTask(task);
      return;
    }
    reportLazyError(host, state, err, task);
  };

  const commit = (block: AotBlockSpec): void => {
    hydratingTasks?.delete(task);
    if (abortIfStale()) return;
    state.loading = false;
    lazySlots?.delete(anchor);
    const prev = enterRenderTask(task);
    try {
      mount(block, state.end, state.rk, state.cas, state.dk, state.fl);
      if (block.lz) armBlockLazyTriggers(host, block.lz);
    } catch (err) {
      if (state.task === task) state.task = undefined;
      finishRenderTask(task, { value: err });
      throw err;
    } finally {
      leaveRenderTask(prev);
    }
    if (state.task === task) state.task = undefined;
    finishRenderTask(task);
  };

  loadLazyBlock(state.id, 'high').then((block) => {
    if (abortIfStale()) return;
    if (!block) return failAct(new Error(`Lazy region "${state.id}" failed to register`));
    const styleReady = componentStyleRuntime?.lz?.(state.id, styleTargetFor(host), host);
    if (styleReady && typeof (styleReady as PromiseLike<unknown>).then === 'function') {
      (styleReady as Promise<void>).then(() => commit(block), failAct);
      return;
    }
    commit(block);
  }, failAct);
}

function hydrateLazySlotEntry(
  host: AotHost,
  owner: AotView,
  idx: number,
  anchor: Comment,
  endMarker: Comment | null,
  id: string,
  _scope: AotScope | undefined,
  mount: LazyMountCb,
): void {
  const state: PendingLazySlot = {
    id, want: true, loading: true, end: endMarker,
    rk: false, cas: 0, dk: void 0, fl: void 0, gen: 0,
  };
  (lazySlots ??= new WeakMap()).set(anchor, state);
  owner.cd[idx] = anchor;
  runLazyActivation(host, owner, idx, anchor, state, mount);
}

function toggleLazySlotEntry(
  host: AotHost,
  owner: AotView,
  idx: number,
  anchor: Comment,
  id: string,
  _scope: AotScope | undefined,
  rk: boolean,
  cas: number,
  dk: string | undefined,
  fl: boolean | undefined,
  mount: LazyMountCb,
): boolean {
  let state = lazySlots?.get(anchor);
  if (state?.failed) {
    if (state.transient === false && !state.want) {
      state.want = true;
      const terminal = terminalErrors.get(id);
      if (terminal) {
        const task: RenderTask = { element: host };
        queueRenderTask(task);
        queueMicrotask(() => finishRenderTask(task, { value: terminal.error }));
      }
    }
    return true;
  }
  const resolved = blocks.get(id);
  if (!resolved || componentStyleRuntime?.lz) {
    if (state) {
      state.want = true; state.rk = rk;
      state.cas ||= cas; state.dk = dk; state.fl ||= fl;
      if (state.loading) return true;
      state.loading = true;
    } else {
      state = { id, want: true, loading: true, end: null, rk, cas, dk, fl, gen: 0 };
      (lazySlots ??= new WeakMap()).set(anchor, state);
    }
    runLazyActivation(host, owner, idx, anchor, state, mount);
    return true;
  }
  if (state) {
    lazySlots!.delete(anchor);
    mount(resolved, state.end, rk, state.cas || cas, dk, state.fl || fl);
    if (resolved.lz) armBlockLazyTriggers(host, resolved.lz);
    return true;
  }
  return false;
}

function ensureLazyEngine(): void {
  if (installed) return;
  installed = true;
  setLazyAotEngine({
    g: _glz,
    a: armBlockLazyTriggers,
    w: watchLazyHost,
    p: prefetchRegions,
    d: () => deferLinks,
    r: recordDeferred,
    j: joinHydratedLazyMount,
    c: cancelLazySlot,
    h: hydrateLazySlotEntry,
    t: toggleLazySlotEntry,
  });
}

/** Register a compiled `<if lazy>` block descriptor, its Trusted Types HTML boxes, and optional styles. */
export function _rlz(
  id: string,
  block: AotBlockSpec,
  boxes?: readonly AotHtmlBox[],
  componentStyles?: ComponentStyles,
): void {
  ensureLazyEngine();
  registerBox(block.h);
  if (boxes) for (let i = 0; i < boxes.length; i++) registerBox(boxes[i]);
  if (componentStyles && lazyStylesSink) {
    const low = deferLinks || priorities.get(id) === 'low';
    if (low) recordDeferred(componentStyles);
    lazyStylesSink(componentStyles, low);
  }
  blocks.set(id, block);
}

/** Register bundler-splittable dynamic `import()` loaders and optional trigger/style metadata for `<if lazy>` regions. */
export function _rll(
  map: Readonly<Record<string, () => Promise<{ register(): void }>>>,
  meta?: Readonly<Record<string, AotLazyRegionMeta>>,
): void {
  ensureLazyEngine();
  requestLazyComponentStyles();
  for (const id of Object.keys(map)) loaders.set(id, map[id]);
  if (meta) for (const id of Object.keys(meta)) metas.set(id, meta[id]);
}

/** Register per-region deferred script loaders executed in parallel on activation (or after `load` on low-priority prefetch). */
export function _rls(
  map: Readonly<Record<string, readonly (() => Promise<unknown>)[]>>,
): void {
  ensureLazyEngine();
  for (const id of Object.keys(map)) scripts.set(id, map[id]);
}

/** Synchronously look up an already-registered `<if lazy>` block descriptor. */
export function _glz(id: string): AotBlockSpec | undefined {
  return blocks.get(id);
}

function afterLoad(cb: () => void): void {
  if (typeof document > 'u' || document.readyState === 'complete') cb();
  else window.addEventListener('load', () => cb(), { once: true });
}

function preloadStylesFor(id: string, priority: LazyPriority): void {
  const hrefs = metas.get(id)?.s;
  if (!hrefs?.length || typeof window > 'u') return;
  const run = (): void => { window.__webuiPreloadStyles?.(hrefs, priority); };
  if (priority === 'low' && typeof document < 'u' && document.readyState !== 'complete') afterLoad(run);
  else run();
}

function runRegionScripts(id: string, priority: LazyPriority): Promise<void> {
  const existing = scriptRuns.get(id);
  if (existing) return existing;
  const list = scripts.get(id);
  if (!list?.length) return Promise.resolve();
  const start = (): Promise<void> => {
    const run = Promise.all(list.map((fn) => fn())).then(() => undefined);
    scriptRuns.set(id, run);
    run.catch(() => { if (scriptRuns.get(id) === run) scriptRuns.delete(id); });
    return run;
  };
  if (priority === 'low' && typeof document < 'u' && document.readyState !== 'complete') {
    afterLoad(() => { void start().catch(() => {}); });
    return Promise.resolve();
  }
  return start();
}

function stripRetry(url: string): string {
  const q = url.indexOf('?webui-retry=');
  return q >= 0 ? url.slice(0, q) : url;
}

function classifyFailure(id: string, error: unknown, beforeCount: number): LazyErrorRecord {
  let url = regionUrls.get(id);
  if (!url) {
    const msg = error instanceof Error ? error.message : String(error);
    let sidx = msg.indexOf('http://');
    if (sidx < 0) sidx = msg.indexOf('https://');
    if (sidx >= 0) {
      let end = msg.length;
      for (let i = sidx; i < end; i++) {
        const ch = msg.charCodeAt(i);
        if (ch <= 32 || ch === 34 || ch === 39 || ch === 41) { end = i; break; }
      }
      url = stripRetry(msg.slice(sidx, end));
    }
  }
  let status = 0;
  if (typeof performance < 'u' && performance.getEntriesByType) {
    const entries = performance.getEntriesByType('resource') as Array<PerformanceResourceTiming & { responseStatus?: number }>;
    for (let i = entries.length - 1; i >= beforeCount; i--) {
      const entry = entries[i];
      if (entry.initiatorType === 'script' || entry.name.includes('.client')) {
        if (!url) url = stripRetry(entry.name);
        if (typeof entry.responseStatus === 'number' && entry.responseStatus >= 400) {
          url = stripRetry(entry.name);
          status = entry.responseStatus;
          break;
        }
      }
    }
  }
  if (url) regionUrls.set(id, url);
  return { error, transient: !(error instanceof SyntaxError || status === 404 || status === 410), url };
}

function promoteHigh(id: string): void {
  priorities.set(id, 'high');
  flushDeferred(id);
  preloadStylesFor(id, 'high');
}

function loadLazyBlock(
  id: string,
  priority: LazyPriority = 'high',
): Promise<AotBlockSpec | undefined> {
  const high = priority === 'high';
  const ready = blocks.get(id);
  if (ready) {
    if (!high) return Promise.resolve(ready);
    promoteHigh(id);
    return runRegionScripts(id, 'high').then(() => ready);
  }
  const terminal = terminalErrors.get(id);
  if (terminal) return Promise.reject(terminal);

  if (high) promoteHigh(id);
  else if (!priorities.has(id)) {
    priorities.set(id, 'low');
    preloadStylesFor(id, 'low');
  }

  const inflight = pendingMap.get(id);
  if (inflight) {
    return high ? Promise.all([inflight, runRegionScripts(id, 'high')]).then(([b]) => b) : inflight;
  }

  const loader = loaders.get(id);
  if (!loader) return Promise.resolve(undefined);

  const beforeCount = typeof performance < 'u' && performance.getEntriesByType
    ? performance.getEntriesByType('resource').length
    : 0;
  const scriptWork = runRegionScripts(id, priority);
  const attempt = retryCount.get(id) ?? 0;
  const retryUrl = attempt > 0 ? regionUrls.get(id) : undefined;

  const pending = Promise.resolve()
    .then(() => (retryUrl
      ? (import(/* @vite-ignore */ `${retryUrl}?webui-retry=${attempt}`) as Promise<{ register(): void }>)
      : loader()))
    .then((mod) => {
      const prevId = activeId;
      const prevDefer = deferLinks;
      activeId = id;
      deferLinks = priorities.get(id) === 'low';
      try { mod?.register(); } finally { activeId = prevId; deferLinks = prevDefer; }
      const isHigh = priorities.get(id) === 'high';
      if (isHigh) flushDeferred(id);
      const block = blocks.get(id);
      return isHigh ? scriptWork.then(() => block) : block;
    })
    .catch((err) => {
      const rec = classifyFailure(id, err, beforeCount);
      if (!rec.transient) terminalErrors.set(id, rec);
      else retryCount.set(id, attempt + 1);
      throw rec;
    })
    .finally(() => { pendingMap.delete(id); });

  pendingMap.set(id, pending);
  return pending;
}

function prefetchRegion(id: string): void {
  if (blocks.has(id) || pendingMap.has(id) || terminalErrors.has(id) || !loaders.has(id)) return;
  void loadLazyBlock(id, 'low').catch(() => {});
}

function prefetchRegions(ownerTag: string, path?: string): void {
  for (const [id, meta] of metas) {
    if (meta.o === ownerTag && (path === undefined || meta.p?.includes(path))) prefetchRegion(id);
  }
}

function onIntentEvent(ev: Event): void {
  if (!intentByOwner.size) return;
  const path = ev.composedPath?.();
  if (path?.length) {
    for (let i = 0; i < path.length; i++) {
      const node = path[i];
      if (node instanceof Element) {
        const set = intentByOwner.get(node.localName);
        if (set) for (const id of set) prefetchRegion(id);
      }
    }
    return;
  }
  for (let cur: Node | null = ev.target instanceof Node ? ev.target : null; cur; ) {
    if (cur.nodeType === 1) {
      const set = intentByOwner.get((cur as Element).localName);
      if (set) for (const id of set) prefetchRegion(id);
    }
    cur = cur.parentNode ?? (cur.nodeType === 11 ? (cur as ShadowRoot).host ?? null : null);
  }
}

const INTENT_OPTS: AddEventListenerOptions = { capture: true, passive: true };

function ensureDocIntentListeners(): void {
  if (docIntent || typeof document > 'u') return;
  docIntent = true;
  for (const t of ['pointerover', 'focusin', 'touchstart', 'pointerdown']) {
    document.addEventListener(t, onIntentEvent, INTENT_OPTS);
  }
}

function watchLazyHost(host: Element): void {
  if (!loaders.size || watchedHosts.has(host) || !host.shadowRoot) return;
  watchedHosts.add(host);
  host.shadowRoot.addEventListener('pointerover', onIntentEvent, INTENT_OPTS);
  host.shadowRoot.addEventListener('focusin', onIntentEvent, INTENT_OPTS);
}

function armBlockLazyTriggers(host: Element, regionIds?: readonly string[]): void {
  if (!regionIds?.length) return;
  for (let i = 0; i < regionIds.length; i++) {
    const id = regionIds[i];
    if (armed.has(id) || blocks.has(id)) continue;
    const meta = metas.get(id);
    if (!meta) continue;
    armed.add(id);
    if (meta.t === TRIGGER_INTENT) {
      let set = intentByOwner.get(meta.o);
      if (!set) intentByOwner.set(meta.o, set = new Set());
      set.add(id);
      ensureDocIntentListeners();
      let active: Element | null = typeof document < 'u' ? document.activeElement : null;
      while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
      if (active && (active === host || host.contains(active) || host.shadowRoot?.contains(active))) {
        afterLoad(() => prefetchRegion(id));
      }
    } else if (meta.t === TRIGGER_IDLE) {
      if (!(typeof navigator < 'u' && (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData)) {
        afterLoad(() => {
          const ric = (globalThis as { requestIdleCallback?: (cb: () => void) => unknown }).requestIdleCallback;
          if (ric) ric(() => prefetchRegion(id));
          else setTimeout(() => prefetchRegion(id), 0);
        });
      }
    } else if (meta.t === TRIGGER_EAGER) {
      setTimeout(() => prefetchRegion(id), 0);
    }
  }
}
