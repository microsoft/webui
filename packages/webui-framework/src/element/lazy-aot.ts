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
import { installRenderCompletionRuntime } from '../render-completion.js';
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
import { i18nLazyBridge } from './i18n-contract.js';
import {
  aotUpgradeDeferHook,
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

interface RegionRec {
  b?: AotBlockSpec;
  l?: () => Promise<{ register(): void }>;
  m?: AotLazyRegionMeta;
  h?: readonly string[];
  s?: readonly (() => Promise<unknown>)[];
  sr?: Promise<void>;
  p?: Promise<AotBlockSpec | undefined>;
  ip?: Promise<void>;
  e?: LazyErrorRecord;
  u?: string;
  r: number;
  pr?: LazyPriority;
  d?: ComponentStyles[];
  gw?: () => void;
  a?: boolean;
}

const regions = new Map<string, RegionRec>();
function reg(id: string): RegionRec {
  let r = regions.get(id);
  if (!r) regions.set(id, r = { r: 0 });
  return r;
}

let activeRec: RegionRec | undefined;
let deferLinks = false;

function recordDeferred(styles: ComponentStyles): void {
  if (!activeRec || !deferLinks) return;
  (activeRec.d ??= []).push(styles);
}

function flushDeferred(rec: RegionRec): void {
  const list = rec.d;
  if (!list || !lazyStylesSink) return;
  rec.d = undefined;
  for (let i = 0; i < list.length; i++) lazyStylesSink(list[i], false);
}

const intentByOwner = new Map<string, Set<string>>();
const watchedHosts = new WeakSet<Element>();
let lazyScriptState: Map<string, [unknown, boolean] | 0> | undefined;
let docIntent = false;
let installed = false;

function getLazyScriptState(): Map<string, [unknown, boolean] | 0> {
  if (!lazyScriptState) lazyScriptState = new Map();
  if (typeof window < 'u') {
    const bag = (window.__webui ??= {}) as { _ls?: [Map<string, [unknown, boolean] | 0>] };
    bag._ls ??= [lazyScriptState];
    lazyScriptState = bag._ls[0];
  }
  return lazyScriptState;
}

function metaOwner(id: string, m?: AotLazyRegionMeta): string {
  if (m?.o) return m.o;
  const sep = id.indexOf('::');
  return sep > 0 ? id.slice(0, sep) : id;
}

function lazyOwnerKey(id: string, r: RegionRec): string {
  return 'lazy:' + metaOwner(id, r.m);
}

function registerBox(box: AotHtmlBox): void {
  registerTrustedTemplateBlock(Object.freeze(box) as unknown as TemplateBlockMeta);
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
    while (anchor.nextSibling && anchor.nextSibling !== pending.end) anchor.nextSibling.remove();
    pending.end.remove();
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
    (globalThis.reportError ?? console.error)(rec.error);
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
  let deferred = false;
  const startDefer = (): void => {
    if (!deferred && state.end) {
      deferred = true;
      aotUpgradeDeferHook?.(1);
    }
  };
  const finishDefer = (): void => {
    if (!deferred) return;
    deferred = false;
    aotUpgradeDeferHook?.(-1);
  };

  const clearTask = (): void => {
    hydratingTasks?.delete(task);
    if (state.task === task) state.task = undefined;
  };

  const abortIfStale = (): boolean => {
    if (state.gen === gen && state.want && owner.cd[idx] === anchor && anchor.parentNode) return false;
    finishDefer();
    clearTask();
    cancelRenderTask(task);
    return true;
  };

  const failAct = (err: unknown): void => {
    finishDefer();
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
    // Styles can finish after the loader handed off a ready block.
    if (needsI18n(regions.get(state.id))) return failAct(collectedLocaleError());
    state.loading = false;
    lazySlots?.delete(anchor);
    const prev = enterRenderTask(task);
    try {
      mount(block, state.end, state.rk, state.cas, state.dk, state.fl);
      if (block.lz) armBlockLazyTriggers(host, block.lz);
      finishDefer();
    } catch (err) {
      finishDefer();
      clearTask();
      finishRenderTask(task, { value: err });
      throw err;
    } finally {
      leaveRenderTask(prev);
    }
    clearTask();
    finishRenderTask(task);
  };

  loadLazyBlock(state.id, 'high', state.end ? startDefer : undefined).then((block) => {
    if (abortIfStale()) return;
    if (!block) return failAct(new Error(`Missing lazy region: ${state.id}`));
    const styleReady = componentStyleRuntime?.lz?.(state.id, styleTargetFor(host), host);
    if (styleReady && typeof (styleReady as PromiseLike<unknown>).then === 'function') {
      (styleReady as Promise<void>).then(() => commit(block), failAct);
      return;
    }
    commit(block);
  }, failAct);
}

function mkSlot(
  id: string,
  end: Comment | null,
  rk: boolean,
  cas: number,
  dk: string | undefined,
  fl: boolean | undefined,
): PendingLazySlot {
  return { id, want: true, loading: true, end, rk, cas, dk, fl, gen: 0 };
}

function hydrateLazySlotEntry(
  host: AotHost,
  owner: AotView,
  idx: number,
  anchor: Comment,
  endMarker: Comment | null,
  id: string,
  mount: LazyMountCb,
): void {
  const state = mkSlot(id, endMarker, false, 0, void 0, void 0);
  (lazySlots ??= new WeakMap()).set(anchor, state);
  owner.cd[idx] = anchor;
  runLazyActivation(host, owner, idx, anchor, state, mount);
}

function noteDirty(state: PendingLazySlot, rk: boolean, cas: number, dk: string | undefined, fl: boolean | undefined): void {
  state.rk ||= rk;
  state.fl ||= fl;
  if (cas || (dk !== undefined && state.dk !== undefined && state.dk !== dk)) state.cas = 1;
  else if (dk !== undefined) state.dk = dk;
}

function dirtyLazySlot(anchor: Comment, rk: boolean, dk: string | undefined, fl: boolean | undefined): void {
  const state = lazySlots?.get(anchor);
  if (state) noteDirty(state, rk, 0, dk, fl);
}

function needsI18n(r: RegionRec | undefined): boolean {
  const ids = r?.m?.i;
  return !!ids?.length && (!i18nLazyBridge || !i18nLazyBridge.r(ids));
}

declare const __WEBUI_DEV__: boolean;

function collectedLocaleError(): LazyErrorRecord {
  return {
    error: new Error(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? '[WebUI] Lazy translations were collected before activation.' : '[WebUI] i18n:lazy-collected'),
    transient: true,
  };
}

// A data failure must not be classified as a failed module import. In
// particular, never feed a locale URL into the script retry mechanism.
function prepareLocale(ids: readonly string[]): Promise<void> {
  const ready = i18nLazyBridge
    ? i18nLazyBridge.p(ids)
    : Promise.reject(new Error(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? '[WebUI] Configure i18n before opening a localized lazy region.' : '[WebUI] i18n:lazy-unconfigured'));
  return ready.catch(error => { throw { error, transient: true }; });
}

function toggleLazySlotEntry(
  host: AotHost,
  owner: AotView,
  idx: number,
  anchor: Comment,
  id: string,
  rk: boolean,
  cas: number,
  dk: string | undefined,
  fl: boolean | undefined,
  mount: LazyMountCb,
): boolean {
  let state = lazySlots?.get(anchor);
  const rec = regions.get(id);
  if (state?.failed) {
    if (state.transient === false && !state.want) {
      state.want = true;
      if (rec?.e) {
        const task: RenderTask = { element: host };
        queueRenderTask(task);
        queueMicrotask(() => finishRenderTask(task, { value: rec.e!.error }));
      }
    }
    return true;
  }
  const resolved = rec?.b;
  if (!resolved || componentStyleRuntime?.lz || needsI18n(rec)) {
    if (state) {
      state.want = true;
      noteDirty(state, rk, cas, dk, fl);
      if (state.loading) return true;
      state.loading = true;
    } else {
      state = mkSlot(id, null, rk, cas, dk, fl);
      (lazySlots ??= new WeakMap()).set(anchor, state);
    }
    runLazyActivation(host, owner, idx, anchor, state, mount);
    return true;
  }
  if (state) {
    lazySlots!.delete(anchor);
    noteDirty(state, rk, cas, dk, fl);
    mount(resolved, state.end, state.rk, state.cas, state.dk, state.fl);
    if (resolved.lz) armBlockLazyTriggers(host, resolved.lz);
    return true;
  }
  return false;
}

function ensureLazyEngine(): void {
  getLazyScriptState();
  if (installed) return;
  installed = true;
  installRenderCompletionRuntime();
  if (typeof window < 'u') {
    ((window.__webui ??= {}) as { _lp?: (id: string) => Promise<unknown> })._lp =
      (id) => loadLazyBlock(id, 'high');
  }
  setLazyAotEngine({
    g: _glz,
    a: armBlockLazyTriggers,
    w: watchLazyHost,
    p: prefetchRegions,
    d: () => deferLinks,
    r: recordDeferred,
    j: joinHydratedLazyMount,
    u: dirtyLazySlot,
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
  const r = reg(id);
  if (componentStyles && lazyStylesSink) {
    const low = deferLinks || r.pr === 'low';
    if (low) recordDeferred(componentStyles);
    lazyStylesSink(componentStyles, low);
  }
  r.b = block;
  releaseIntentRegion(id, metaOwner(id, r.m));
}

/** Compact `_rll` registration; trailing options are omitted, interior gaps use 0. */
export type AotLazyFlatEntry = readonly [
  id: string,
  loader: () => Promise<{ register(): void }>,
  paths?: readonly string[] | 0,
  styles?: readonly (string | number)[] | 0,
  scripts?: readonly (() => Promise<unknown>)[] | 0,
  trigger?: number | 0,
  owner?: string | 0,
  i18nScopes?: readonly string[],
];

/** Register bundler-splittable dynamic `import()` loaders and optional trigger/style/script metadata for `<if lazy>` regions. */
export function _rll(
  entries: readonly AotLazyFlatEntry[],
  hrefs?: readonly string[],
): void {
  ensureLazyEngine();
  requestLazyComponentStyles();
  for (let i = 0; i < entries.length; i++) {
    const e = entries[i];
    const r = reg(e[0]);
    r.l = e[1];
    const p = e[2] || void 0;
    const s = e[3] || void 0;
    const sc = e[4] || void 0;
    const t = e[5] || void 0;
    const o = e[6] || void 0;
    const scopes = e[7];
    r.m = p || s || t || o || scopes ? { t, o, p, s, i: scopes } : {};
    if (hrefs) r.h = hrefs;
    if (sc) {
      r.s = sc;
      r.sr = undefined;
    }
  }
}

/** Register per-region deferred script loaders executed in parallel on activation (or after `load` on low-priority prefetch). */
export function _rls(
  map: Readonly<Record<string, readonly (() => Promise<unknown>)[]>>,
): void {
  ensureLazyEngine();
  for (const id in map) {
    const r = reg(id);
    r.s = map[id];
    r.sr = undefined;
  }
}

/** Synchronously look up an already-registered `<if lazy>` block descriptor (returns `undefined` if its i18n scopes were evicted). */
export function _glz(id: string): AotBlockSpec | undefined {
  const r = regions.get(id);
  return r?.b && !needsI18n(r) ? r.b : undefined;
}

function afterLoad(cb: () => void): void {
  if (typeof document > 'u' || document.readyState === 'complete') cb();
  else window.addEventListener('load', () => cb(), { once: true });
}

function preloadStylesFor(r: RegionRec, priority: LazyPriority): void {
  const raw = r.m?.s;
  if (!raw?.length || typeof window > 'u') return;
  const hrefs = r.h
    ? raw.map((x) => (typeof x === 'number' ? r.h![x] : x))
    : (raw as readonly string[]);
  const run = (): void => { window.__webuiPreloadStyles?.(hrefs, priority); };
  if (priority === 'low') afterLoad(run);
  else run();
}

function runRegionScripts(r: RegionRec, priority: LazyPriority): Promise<void> {
  if (r.sr) return r.sr;
  const list = r.s;
  if (!list?.length) return Promise.resolve();
  const start = (): Promise<void> => {
    if (r.sr) return r.sr;
    const run = Promise.all(list.map((fn) => fn())).then(() => undefined);
    r.sr = run;
    run.catch(() => { if (r.sr === run) r.sr = undefined; });
    return run;
  };
  if (priority === 'low') {
    afterLoad(() => { void start().catch(() => {}); });
    return Promise.resolve();
  }
  return start();
}

function stripRetry(url: string): string {
  const i = url.indexOf('webui-retry=');
  return i > 0 ? url.slice(0, i - 1) : url;
}

function resEntries(): Array<PerformanceResourceTiming & { responseStatus?: number }> {
  return typeof performance < 'u' && performance.getEntriesByType
    ? (performance.getEntriesByType('resource') as Array<PerformanceResourceTiming & { responseStatus?: number }>)
    : [];
}

function classifyFailure(r: RegionRec, error: unknown, beforeCount: number): LazyErrorRecord {
  let url = r.u;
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
  const entries = resEntries();
  for (let i = entries.length - 1; i >= beforeCount; i--) {
    const entry = entries[i];
    if (entry.initiatorType === 'script' || entry.name.includes('.client')) {
      const clean = stripRetry(entry.name);
      if (!url) url = clean;
      if (typeof entry.responseStatus === 'number' && entry.responseStatus >= 400) {
        url = clean;
        status = entry.responseStatus;
        break;
      }
    }
  }
  if (url) r.u = url;
  return { error, transient: !(error instanceof SyntaxError || status === 404 || status === 410), url };
}

function promoteHigh(r: RegionRec): void {
  r.pr = 'high';
  r.gw?.();
  flushDeferred(r);
  preloadStylesFor(r, 'high');
}

function failScript(
  r: RegionRec,
  ownerKey: string,
  ls: Map<string, [unknown, boolean] | 0>,
  err: unknown,
  beforeCount: number,
  recordRec?: boolean,
): never {
  const rec = (err && typeof err === 'object' && 'transient' in err && 'error' in err)
    ? (err as LazyErrorRecord)
    : classifyFailure(r, err, beforeCount);
  if (recordRec) {
    if (!rec.transient) r.e = rec;
    else r.r++;
  }
  if (r.pr === 'high' || !rec.transient) ls.set(ownerKey, [rec.error, !rec.transient]);
  throw rec;
}

function loadLazyBlock(
  id: string,
  priority: LazyPriority = 'high',
  onBeforeRegister?: () => void,
): Promise<AotBlockSpec | undefined> {
  const r = regions.get(id);
  if (!r) return Promise.resolve(undefined);
  const ownerKey = lazyOwnerKey(id, r);
  const ls = getLazyScriptState();
  const high = priority === 'high';
  // Registration can finish before scripts, including on a promoted prefetch.
  const ready = () => {
    if (needsI18n(r)) throw collectedLocaleError();
    if (high) ls.delete(ownerKey);
    return r.b;
  };
  if (r.b) {
    const missingI18n = needsI18n(r);
    if (!high && !missingI18n) return Promise.resolve(r.b);
    if (high) promoteHigh(r);
    if (high && r.s?.length) ls.set(ownerKey, 0);
    return Promise.resolve().then(() => {
      if (high) onBeforeRegister?.();
      const before = resEntries().length;
      const scripts = high ? runRegionScripts(r, 'high') : Promise.resolve();
      return (missingI18n && r.m?.i ? Promise.all([scripts, prepareLocale(r.m.i)]) : scripts)
        .then(ready)
        .catch(err => failScript(r, ownerKey, ls, err, before));
    });
  }
  if (r.e) return Promise.reject(r.e);

  if (high) promoteHigh(r);
  else if (!r.pr) {
    r.pr = 'low';
    preloadStylesFor(r, 'low');
  }

  if (r.p) {
    const pending = r.p;
    // A previous prefetch can have finished loading data, but not code.
    // Rejoin the data load now and gate registration on the new admission.
    if (high && r.m?.i && needsI18n(r)) r.ip ??= prepareLocale(r.m.i);
    return high
      ? Promise.resolve().then(() => {
          onBeforeRegister?.();
          const before = resEntries().length;
          const scripts = runRegionScripts(r, 'high');
          return Promise.all([pending, r.ip ? Promise.all([scripts, r.ip]) : scripts])
            .then(ready)
            .catch(err => failScript(r, ownerKey, ls, err, before));
        })
      : pending;
  }

  if (!r.l) return Promise.resolve(undefined);
  const loader = r.l;

  const beforeCount = resEntries().length;
  const attempt = r.r;
  const retryUrl = attempt > 0 ? r.u : undefined;
  let scriptWork: Promise<void> | undefined;
  if (high) ls.set(ownerKey, 0);

  const waitGate = !high && typeof document < 'u' && document.readyState !== 'complete'
    ? new Promise<void>((resolve) => {
        const wake = (): void => {
          if (r.gw !== wake) return;
          r.gw = undefined;
          resolve();
        };
        r.gw = wake;
        afterLoad(wake);
      })
    : Promise.resolve();

  const register = (mod: { register(): void }) => {
    if (needsI18n(r)) throw collectedLocaleError();
    const prevRec = activeRec;
    const prevDefer = deferLinks;
    activeRec = r;
    deferLinks = r.pr === 'low';
    try { mod?.register(); } finally { activeRec = prevRec; deferLinks = prevDefer; }
    const isHigh = r.pr === 'high';
    if (isHigh) flushDeferred(r);
    return isHigh ? (scriptWork ?? Promise.resolve()).then(ready) : r.b;
  };
  const pending = waitGate
    .then(() => {
      onBeforeRegister?.();
      scriptWork = runRegionScripts(r, r.pr ?? priority);
      const code = retryUrl
        ? (import(/* @vite-ignore */ `${retryUrl}${retryUrl.includes('?') ? '&' : '?'}webui-retry=${attempt}`) as Promise<{ register(): void }>)
        : loader();
      return r.m?.i ? Promise.all([code, prepareLocale(r.m.i)]).then(([module]) => module) : code;
    })
    .then(mod => r.ip ? r.ip.then(() => register(mod)) : register(mod))
    .catch((err) => failScript(r, ownerKey, ls, err, beforeCount, true))
    .finally(() => { r.p = r.ip = undefined; });

  r.p = pending;
  return pending;
}

function prefetchRegion(id: string): Promise<void> {
  const r = regions.get(id);
  if (!r || (r.b && !needsI18n(r)) || r.e || (!r.b && !r.l)) return Promise.resolve();
  return (r.p ?? loadLazyBlock(id, 'low')).then(() => undefined, () => undefined);
}

function prefetchRegions(ownerTag: string, path?: string): Promise<void> {
  const dot = path ? path.indexOf('.') : -1;
  const root = dot > 0 ? path!.slice(0, dot) : path;
  let tasks: Promise<void>[] | undefined;
  for (const [id, r] of regions) {
    if (!r.m || metaOwner(id, r.m) !== ownerTag) continue;
    if (root !== undefined && !r.m.p?.includes(path!) && !r.m.p?.includes(root)) continue;
    (tasks ??= []).push(prefetchRegion(id));
  }
  return tasks ? Promise.all(tasks).then(() => undefined) : Promise.resolve();
}

function onIntentEvent(ev: Event): void {
  if (!intentByOwner.size) return;
  const path = ev.composedPath?.();
  if (!path) return;
  for (let i = 0; i < path.length; i++) {
    const node = path[i];
    if (node instanceof Element) {
      const set = intentByOwner.get(node.localName);
      if (set) for (const id of set) prefetchRegion(id);
    }
  }
}

const INTENT_OPTS: AddEventListenerOptions = { capture: true, passive: true };
const DOC_INTENT_EVENTS = ['pointerover', 'focusin', 'touchstart', 'pointerdown'] as const;

function listenIntent(target: EventTarget, types: readonly string[], remove?: boolean): void {
  const m = remove ? 'removeEventListener' : 'addEventListener';
  for (let i = 0; i < types.length; i++) target[m](types[i], onIntentEvent, INTENT_OPTS);
}

function ensureDocIntentListeners(): void {
  if (docIntent || typeof document > 'u') return;
  docIntent = true;
  listenIntent(document, DOC_INTENT_EVENTS);
}

function releaseIntentRegion(id: string, owner?: string): void {
  if (!intentByOwner.size) return;
  const set = owner ? intentByOwner.get(owner) : undefined;
  if (set) {
    if (set.delete(id) && !set.size) intentByOwner.delete(owner!);
  } else {
    for (const [o, s] of intentByOwner) if (s.delete(id) && !s.size) intentByOwner.delete(o);
  }
  if (!intentByOwner.size && docIntent && typeof document < 'u') {
    docIntent = false;
    listenIntent(document, DOC_INTENT_EVENTS, true);
  }
}

function watchLazyHost(host: Element): void {
  if (!regions.size || watchedHosts.has(host) || !host.shadowRoot) return;
  watchedHosts.add(host);
  listenIntent(host.shadowRoot, ['pointerover', 'focusin']);
}

function armBlockLazyTriggers(host: Element, regionIds?: readonly string[]): void {
  if (!regionIds?.length) return;
  for (let i = 0; i < regionIds.length; i++) {
    const id = regionIds[i];
    const r = regions.get(id);
    if (!r || r.a || r.b || !r.m) continue;
    r.a = true;
    const meta = r.m;
    const run = (): void => { void prefetchRegion(id); };
    if (meta.t === TRIGGER_INTENT) {
      const owner = metaOwner(id, meta);
      let set = intentByOwner.get(owner);
      if (!set) intentByOwner.set(owner, set = new Set());
      set.add(id);
      ensureDocIntentListeners();
      let active: Element | null = typeof document < 'u' ? document.activeElement : null;
      while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
      if (active && (active === host || host.contains(active) || host.shadowRoot?.contains(active))) {
        afterLoad(run);
      }
    } else if (meta.t === TRIGGER_IDLE) {
      if (!(typeof navigator < 'u' && (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData)) {
        afterLoad(() => {
          const ric = (globalThis as { requestIdleCallback?: (cb: () => void) => unknown }).requestIdleCallback;
          if (ric) ric(run);
          else setTimeout(run, 0);
        });
      }
    } else if (meta.t === TRIGGER_EAGER) {
      setTimeout(run, 0);
    }
  }
}
