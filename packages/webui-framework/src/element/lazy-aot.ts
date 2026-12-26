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

const aotLazyBlocks = new Map<string, AotBlockSpec>();
const aotLazyLoaders = new Map<string, () => Promise<{ register(): void }>>();
const aotLazyMeta = new Map<string, AotLazyRegionMeta>();
const aotLazyScripts = new Map<string, readonly (() => Promise<unknown>)[]>();
const aotLazyScriptRuns = new Map<string, Promise<void>>();
const aotLazyPending = new Map<string, Promise<AotBlockSpec | undefined>>();
const aotLazyTerminalErrors = new Map<string, LazyErrorRecord>();
const aotLazyRegionUrls = new Map<string, string>();
const aotLazyRetryCount = new Map<string, number>();
const aotLazyPriority = new Map<string, LazyPriority>();
const aotLazyDeferredStyles = new Map<string, ComponentStyles[]>();
let activeRegisterRegionId: string | undefined;
let activeRegisterDeferLinks = false;

export function isLazyRegisterDeferringLinks(): boolean {
  return activeRegisterDeferLinks;
}

export function recordLazyDeferredStyle(styles: ComponentStyles): void {
  if (!activeRegisterRegionId || !activeRegisterDeferLinks) return;
  let list = aotLazyDeferredStyles.get(activeRegisterRegionId);
  if (!list) aotLazyDeferredStyles.set(activeRegisterRegionId, list = []);
  list.push(styles);
}

function flushDeferredStylesFor(id: string): void {
  const list = aotLazyDeferredStyles.get(id);
  if (!list || !lazyStylesSink) return;
  aotLazyDeferredStyles.delete(id);
  for (let i = 0; i < list.length; i++) lazyStylesSink(list[i], false);
}

const intentByOwner = new Map<string, Set<string>>();
const armedRegions = new Set<string>();
const watchedHosts = new WeakSet<Element>();
let docIntentInstalled = false;
let engineInstalled = false;

function registerBox(box: AotHtmlBox): void {
  if (!Object.isFrozen(box)) Object.freeze(box);
  registerTrustedTemplateBlock(box as unknown as TemplateBlockMeta);
}

interface PendingLazySlot {
  id: string;
  want: boolean;
  loading: boolean;
  end: Comment | null;
  requireKnown: boolean;
  cascade: number;
  descendKey: string | undefined;
  full: boolean | undefined;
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
let hydratingLazyTasks: Map<RenderTask, { host: AotHost; start: Comment; end: Comment | null }> | undefined;

function nodeInCommentRange(node: Node, start: Comment, end: Comment | null): boolean {
  const parent = start.parentNode;
  if (!parent) return false;
  for (let cur: Node | null = node; cur; ) {
    if (cur.parentNode === parent) {
      for (let sib: Node | null = start.nextSibling; sib && sib !== end; sib = sib.nextSibling) {
        if (sib === cur) return true;
      }
      return false;
    }
    if (cur.parentNode) cur = cur.parentNode;
    else if (cur.nodeType === 11) cur = (cur as ShadowRoot).host ?? null;
    else cur = null;
  }
  return false;
}

function joinHydratedLazyMount(host: AotHost): void {
  if (!hydratingLazyTasks?.size) return;
  for (const [task, range] of hydratingLazyTasks) {
    if (isElementInRenderScope(host, range.host) && nodeInCommentRange(host, range.start, range.end)) {
      associateRenderTask(task, host);
    }
  }
}

function clearSsrRange(start: Comment, end: Comment | null): void {
  const parent = start.parentNode;
  if (!parent) return;
  let cur: Node | null = start.nextSibling;
  while (cur && cur !== end) {
    const next = cur.nextSibling;
    parent.removeChild(cur);
    cur = next;
  }
  if (end && end.parentNode === parent) parent.removeChild(end);
}

function cancelLazySlot(anchor: Comment, clearSsr = false): void {
  const pending = lazySlots?.get(anchor);
  if (!pending) return;
  pending.want = false;
  pending.gen++;
  pending.loading = false;
  if (pending.task) {
    hydratingLazyTasks?.delete(pending.task);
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
  const err = rec.error;
  state.loading = false;
  state.failed = true;
  state.transient = rec.transient;
  if (task) {
    hydratingLazyTasks?.delete(task);
    if (state.task === task) state.task = undefined;
  }
  const ev = new CustomEvent('lazyerror', {
    bubbles: true,
    composed: true,
    cancelable: true,
    detail: { region: state.id, url: rec.url ?? '', error: err, transient: rec.transient },
  });
  const allowed = host.dispatchEvent(ev);
  if (allowed && !state.reported) {
    state.reported = true;
    const report = (globalThis as { reportError?: (e: unknown) => void }).reportError;
    if (typeof report === 'function') report(err);
    else console.error(err);
  }
  if (task) finishRenderTask(task, { value: err });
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
  if (state.end) (hydratingLazyTasks ??= new Map()).set(task, { host, start: anchor, end: state.end });

  const failAct = (err: unknown): void => {
    if (state.gen !== gen) {
      hydratingLazyTasks?.delete(task);
      cancelRenderTask(task);
      return;
    }
    reportLazyError(host, state, err, task);
  };

  const commit = (block: AotBlockSpec): void => {
    hydratingLazyTasks?.delete(task);
    if (state.gen !== gen || !state.want || owner.cd[idx] !== anchor || !anchor.parentNode) {
      if (state.task === task) state.task = undefined;
      cancelRenderTask(task);
      return;
    }
    state.loading = false;
    lazySlots?.delete(anchor);
    const prev = enterRenderTask(task);
    try {
      mount(block, state.end, state.requireKnown, state.cascade, state.descendKey, state.full);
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

  loadAotLazyBlock(state.id, 'high').then((block) => {
    if (state.gen !== gen || !state.want || owner.cd[idx] !== anchor || !anchor.parentNode) {
      hydratingLazyTasks?.delete(task);
      if (state.task === task) state.task = undefined;
      cancelRenderTask(task);
      return;
    }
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
    requireKnown: false, cascade: 0, descendKey: void 0, full: void 0, gen: 0,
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
      const terminal = aotLazyTerminalErrors.get(id);
      if (terminal) {
        const task: RenderTask = { element: host };
        queueRenderTask(task);
        queueMicrotask(() => finishRenderTask(task, { value: terminal.error }));
      }
    }
    return true;
  }
  const resolved = aotLazyBlocks.get(id);
  if (!resolved || componentStyleRuntime?.lz) {
    if (state) {
      state.want = true; state.requireKnown = rk;
      state.cascade = state.cascade || cas; state.descendKey = dk; state.full = state.full || fl;
      if (state.loading) return true;
      state.loading = true;
    } else {
      state = { id, want: true, loading: true, end: null, requireKnown: rk, cascade: cas, descendKey: dk, full: fl, gen: 0 };
      (lazySlots ??= new WeakMap()).set(anchor, state);
    }
    runLazyActivation(host, owner, idx, anchor, state, mount);
    return true;
  }
  if (state) {
    lazySlots!.delete(anchor);
    mount(resolved, state.end, rk, state.cascade || cas, dk, state.full || fl);
    if (resolved.lz) armBlockLazyTriggers(host, resolved.lz);
    return true;
  }
  return false;
}

function ensureLazyEngine(): void {
  if (engineInstalled) return;
  engineInstalled = true;
  setLazyAotEngine({
    g: _glz,
    a: armBlockLazyTriggers,
    w: watchLazyHost,
    p: prefetchAotLazyRegions,
    d: isLazyRegisterDeferringLinks,
    r: recordLazyDeferredStyle,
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
    const low = activeRegisterDeferLinks || aotLazyPriority.get(id) === 'low';
    if (low) recordLazyDeferredStyle(componentStyles);
    lazyStylesSink(componentStyles, low);
  }
  aotLazyBlocks.set(id, block);
}

/** Register bundler-splittable dynamic `import()` loaders and optional trigger/style metadata for `<if lazy>` regions. */
export function _rll(
  map: Readonly<Record<string, () => Promise<{ register(): void }>>>,
  meta?: Readonly<Record<string, AotLazyRegionMeta>>,
): void {
  ensureLazyEngine();
  requestLazyComponentStyles();
  for (const id of Object.keys(map)) aotLazyLoaders.set(id, map[id]);
  if (meta) {
    for (const id of Object.keys(meta)) aotLazyMeta.set(id, meta[id]);
  }
}

/** Register per-region deferred script loaders executed in parallel on activation (or after `load` on low-priority prefetch). */
export function _rls(
  scripts: Readonly<Record<string, readonly (() => Promise<unknown>)[]>>,
): void {
  ensureLazyEngine();
  for (const id of Object.keys(scripts)) aotLazyScripts.set(id, scripts[id]);
}

/** Synchronously look up an already-registered `<if lazy>` block descriptor. */
export function _glz(id: string): AotBlockSpec | undefined {
  return aotLazyBlocks.get(id);
}

export function getLazyRegionMeta(id: string): AotLazyRegionMeta | undefined {
  return aotLazyMeta.get(id);
}

export function getLazyTerminalError(id: string): LazyErrorRecord | undefined {
  return aotLazyTerminalErrors.get(id);
}

function afterLoad(cb: () => void): void {
  if (typeof document > 'u' || document.readyState === 'complete') {
    cb();
    return;
  }
  window.addEventListener('load', () => cb(), { once: true });
}

function isSaveData(): boolean {
  const nav = typeof navigator < 'u'
    ? (navigator as Navigator & { connection?: { saveData?: boolean } })
    : undefined;
  return !!nav?.connection?.saveData;
}

function preloadStylesFor(id: string, priority: LazyPriority): void {
  const hrefs = aotLazyMeta.get(id)?.s;
  if (!hrefs?.length || typeof window > 'u') return;
  const run = (): void => {
    window.__webuiPreloadStyles?.(hrefs, priority);
  };
  if (priority === 'low' && typeof document < 'u' && document.readyState !== 'complete') {
    afterLoad(run);
  } else {
    run();
  }
}

function runRegionScripts(id: string, priority: LazyPriority): Promise<void> {
  const existing = aotLazyScriptRuns.get(id);
  if (existing) return existing;
  const list = aotLazyScripts.get(id);
  if (!list?.length) return Promise.resolve();
  const start = (): Promise<void> => {
    const run = Promise.all(list.map((fn) => fn())).then(() => undefined);
    aotLazyScriptRuns.set(id, run);
    run.catch(() => {
      if (aotLazyScriptRuns.get(id) === run) aotLazyScriptRuns.delete(id);
    });
    return run;
  };
  if (priority === 'low' && typeof document < 'u' && document.readyState !== 'complete') {
    afterLoad(() => { void start().catch(() => {}); });
    return Promise.resolve();
  }
  return start();
}

function extractUrlFromError(error: unknown): string | undefined {
  const msg = error instanceof Error ? error.message : String(error);
  const idx = msg.indexOf('http://');
  const sidx = idx >= 0 ? idx : msg.indexOf('https://');
  if (sidx < 0) return undefined;
  let end = msg.length;
  for (let i = sidx; i < msg.length; i++) {
    const ch = msg.charCodeAt(i);
    if (ch <= 32 || ch === 34 || ch === 39 || ch === 41) { end = i; break; }
  }
  const raw = msg.slice(sidx, end);
  const q = raw.indexOf('?webui-retry=');
  return q >= 0 ? raw.slice(0, q) : raw;
}

function classifyLazyFailure(id: string, error: unknown, beforeCount: number): LazyErrorRecord {
  let url = aotLazyRegionUrls.get(id) ?? extractUrlFromError(error);
  let status = 0;
  if (typeof performance < 'u' && typeof performance.getEntriesByType === 'function') {
    const entries = performance.getEntriesByType('resource') as Array<PerformanceResourceTiming & { responseStatus?: number }>;
    for (let i = entries.length - 1; i >= beforeCount; i--) {
      const entry = entries[i];
      if (entry.initiatorType === 'script' || entry.name.includes('.client')) {
        if (!url) {
          const q = entry.name.indexOf('?webui-retry=');
          url = q >= 0 ? entry.name.slice(0, q) : entry.name;
        }
        if (typeof entry.responseStatus === 'number' && entry.responseStatus >= 400) {
          const q = entry.name.indexOf('?webui-retry=');
          url = q >= 0 ? entry.name.slice(0, q) : entry.name;
          status = entry.responseStatus;
          break;
        }
      }
    }
  }
  if (url) aotLazyRegionUrls.set(id, url);
  const terminal = error instanceof SyntaxError || status === 404 || status === 410;
  return { error, transient: !terminal, url };
}

/** Load and register an `<if lazy>` region module on demand, deduplicating concurrent calls. */
export function loadAotLazyBlock(
  id: string,
  priority: LazyPriority = 'high',
): Promise<AotBlockSpec | undefined> {
  const ready = aotLazyBlocks.get(id);
  if (ready) {
    if (priority === 'high') {
      aotLazyPriority.set(id, 'high');
      flushDeferredStylesFor(id);
      preloadStylesFor(id, 'high');
      const scripts = runRegionScripts(id, 'high');
      return scripts.then(() => ready);
    }
    return Promise.resolve(ready);
  }
  const terminal = aotLazyTerminalErrors.get(id);
  if (terminal) return Promise.reject(terminal);

  if (priority === 'high') {
    aotLazyPriority.set(id, 'high');
    flushDeferredStylesFor(id);
    preloadStylesFor(id, 'high');
  } else if (!aotLazyPriority.has(id)) {
    aotLazyPriority.set(id, 'low');
    preloadStylesFor(id, 'low');
  }

  const inflight = aotLazyPending.get(id);
  if (inflight) {
    if (priority === 'high') {
      return Promise.all([inflight, runRegionScripts(id, 'high')]).then(([b]) => b);
    }
    return inflight;
  }

  const loader = aotLazyLoaders.get(id);
  if (!loader) return Promise.resolve(undefined);

  const beforeCount = typeof performance < 'u' && typeof performance.getEntriesByType === 'function'
    ? performance.getEntriesByType('resource').length
    : 0;
  const scriptWork = runRegionScripts(id, priority);
  const attempt = aotLazyRetryCount.get(id) ?? 0;
  const retryUrl = attempt > 0 ? aotLazyRegionUrls.get(id) : undefined;
  const invokeLoader = (): Promise<{ register(): void }> =>
    retryUrl
      ? (import(/* @vite-ignore */ `${retryUrl}?webui-retry=${attempt}`) as Promise<{ register(): void }>)
      : loader();

  const pending = Promise.resolve()
    .then(invokeLoader)
    .then((mod) => {
      const deferLinks = aotLazyPriority.get(id) === 'low';
      const prevId = activeRegisterRegionId;
      const prevDefer = activeRegisterDeferLinks;
      activeRegisterRegionId = id;
      activeRegisterDeferLinks = deferLinks;
      try {
        mod?.register();
      } finally {
        activeRegisterRegionId = prevId;
        activeRegisterDeferLinks = prevDefer;
      }
      if (aotLazyPriority.get(id) === 'high') flushDeferredStylesFor(id);
      return aotLazyBlocks.get(id);
    })
    .then((block) => (aotLazyPriority.get(id) === 'high' ? scriptWork.then(() => block) : block))
    .catch((err) => {
      const rec = classifyLazyFailure(id, err, beforeCount);
      if (!rec.transient) aotLazyTerminalErrors.set(id, rec);
      else aotLazyRetryCount.set(id, attempt + 1);
      throw rec;
    })
    .finally(() => {
      aotLazyPending.delete(id);
    });

  aotLazyPending.set(id, pending);
  return pending;
}

export function prefetchAotLazyRegion(id: string): void {
  if (aotLazyBlocks.has(id) || aotLazyPending.has(id) || aotLazyTerminalErrors.has(id)) return;
  if (!aotLazyLoaders.has(id)) return;
  void loadAotLazyBlock(id, 'low').catch(() => {});
}

export function prefetchAotLazyRegions(ownerTag: string, path?: string): void {
  for (const [id, meta] of aotLazyMeta) {
    if (meta.o !== ownerTag) continue;
    if (path !== undefined && (!meta.p || !meta.p.includes(path))) continue;
    prefetchAotLazyRegion(id);
  }
}

function triggerIntentForTarget(target: EventTarget | null): void {
  if (!(target instanceof Node) || !intentByOwner.size) return;
  for (let cur: Node | null = target; cur; ) {
    if (cur.nodeType === 1) {
      const tag = (cur as Element).localName;
      const set = intentByOwner.get(tag);
      if (set) {
        for (const id of set) prefetchAotLazyRegion(id);
      }
    }
    if (cur.parentNode) cur = cur.parentNode;
    else if (cur.nodeType === 11) cur = (cur as ShadowRoot).host ?? null;
    else cur = null;
  }
}

function onIntentEvent(ev: Event): void {
  const path = typeof ev.composedPath === 'function' ? ev.composedPath() : null;
  if (path?.length) {
    for (let i = 0; i < path.length; i++) {
      const node = path[i];
      if (node instanceof Element) {
        const set = intentByOwner.get(node.localName);
        if (set) {
          for (const id of set) prefetchAotLazyRegion(id);
        }
      }
    }
    return;
  }
  triggerIntentForTarget(ev.target);
}

function ensureDocIntentListeners(): void {
  if (docIntentInstalled || typeof document > 'u') return;
  docIntentInstalled = true;
  const opts: AddEventListenerOptions = { capture: true, passive: true };
  document.addEventListener('pointerover', onIntentEvent, opts);
  document.addEventListener('focusin', onIntentEvent, opts);
  document.addEventListener('touchstart', onIntentEvent, opts);
  document.addEventListener('pointerdown', onIntentEvent, opts);
}

function deepestActiveElement(): Element | null {
  if (typeof document > 'u') return null;
  let cur: Element | null = document.activeElement;
  while (cur?.shadowRoot?.activeElement) cur = cur.shadowRoot.activeElement;
  return cur;
}

/** Watch a host's shadow root for internal pointer/focus moves onto nested lazy owners. */
export function watchLazyHost(host: Element): void {
  if (!aotLazyLoaders.size || watchedHosts.has(host)) return;
  const root = host.shadowRoot;
  if (!root) return;
  watchedHosts.add(host);
  const opts: AddEventListenerOptions = { capture: true, passive: true };
  root.addEventListener('pointerover', onIntentEvent, opts);
  root.addEventListener('focusin', onIntentEvent, opts);
}

/** Arm compiler-declared intent/idle/eager triggers for `<if lazy>` regions owned by a newly mounted block. */
export function armBlockLazyTriggers(host: Element, regionIds?: readonly string[]): void {
  if (!regionIds?.length) return;
  for (let i = 0; i < regionIds.length; i++) {
    const id = regionIds[i];
    if (armedRegions.has(id) || aotLazyBlocks.has(id)) continue;
    const meta = aotLazyMeta.get(id);
    if (!meta) continue;
    armedRegions.add(id);
    const trigger = meta.t;
    if (trigger === TRIGGER_INTENT) {
      let set = intentByOwner.get(meta.o);
      if (!set) intentByOwner.set(meta.o, set = new Set());
      set.add(id);
      ensureDocIntentListeners();
      // If an element inside this owner is already autofocused at mount, schedule
      // prefetch once the window finishes loading.
      const active = deepestActiveElement();
      if (active && (active === host || host.contains(active) || host.shadowRoot?.contains(active))) {
        afterLoad(() => prefetchAotLazyRegion(id));
      }
    } else if (trigger === TRIGGER_IDLE) {
      if (!isSaveData()) {
        afterLoad(() => {
          const ric = (globalThis as { requestIdleCallback?: (cb: () => void) => unknown }).requestIdleCallback;
          if (ric) ric(() => prefetchAotLazyRegion(id));
          else setTimeout(() => prefetchAotLazyRegion(id), 0);
        });
      }
    } else if (trigger === TRIGGER_EAGER) {
      setTimeout(() => prefetchAotLazyRegion(id), 0);
    }
  }
}
