// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Thin AOT custom-element base (`AotElement` & `WebUIElement`), template
 * registry, SSR bootstrap state loader, and `startRuntime` entry point.
 */

import { kebabCase } from './attribute-name.js';
import {
  attributeNameForProperty,
  getObservableNames,
  syncAttrProperties,
} from './decorators.js';
import { dotWalk } from './element/path.js';
import {
  noteStaticHosts,
  queueCatalogStyles,
  styleCatalogBridge,
} from './element/style-catalog-contract.js';
import type { ComponentStyles } from './element/style-catalog.js';
import { isComponentStyleMarker } from './element/style-markers.js';
import {
  componentStyleRuntime,
  requireAotStyleRuntime,
  styleTargetFor,
  type ComponentStyleRuntime,
} from './element/style-runtime.js';
import { fail } from './fail.js';
import type { FormHydrationState } from './form-preservation.js';
import { runHydrationBatch } from './hydration-batch.js';
import {
  disconnectLazyHydration,
  isLazyHydrationCoordinatorInstalled,
  isStreamedLazyActivation,
  LAZY_HYDRATION_ACTIVATE,
  LAZY_HYDRATION_CONTENT_VISIBILITY,
  LAZY_HYDRATION_VIEWPORT,
  observeLazyHydration,
  observeStreamedLazyHydration,
  supportsLazyHydration,
  type LazyHydrationMode,
} from './lazy-hydration-contract.js';
import {
  beginHydrationBatch,
  emitEntryHydrated,
  hydrationEnd,
  hydrationStart,
  installHydrationLifecycle,
} from './lifecycle.js';
import {
  ACTIVATION_ACTIVATED,
  ACTIVATION_ANCESTOR_BARRIER,
  ACTIVATION_MISSING_TEMPLATE,
  ACTIVATION_STATIC_HOST_OPT_OUT,
  isStreamingHydrationMode,
  resumeStreamingRoot,
  STREAMED_HOST_ATTR,
  STREAMING_BOUNDARY_ABANDON,
  STREAMING_BOUNDARY_ACTIVATE,
  type ActivationOutcome,
} from './streaming-mode.js';
import {
  blockRenderWork,
  destroyRenderWork,
  finishRenderWork,
  invokeRenderCallback,
  observingRender,
  queueRenderWork,
  renderWork,
  requestWhenRendered,
  STYLE_WORK,
  unblockRenderWork,
  UPDATE_WORK,
} from './render-completion-contract.js';
import {
  enqueueRender,
  finishRender,
  flush,
  FLUSH_UPDATES,
  flushRender,
  RENDER,
  RENDER_PENDING,
  REQUEST_UPDATE,
} from './render-scheduler.js';
import {
  _cn,
  _vw,
  aotRegistry,
  buildMismatch,
  connectAotRegistry,
  EMPTY,
  registerAotTemplates,
  registerTrustedBox,
  sameBuildId,
  setKnownTagChecker,
  takePendingParentState,
  WEBUI_SET_STATE_KEY,
} from './element/dom.js';
import { lazyAotEngine, setAotUpgradeDeferHook } from './element/lazy-contract.js';
import { validateTrustedTemplateBlock } from './trusted-types-policy.js';
import {
  _rc,
  disposeView,
  hydrateRoot,
  withIsolatedStructuralQueues,
} from './element/diff.js';
import { bindAotStaticHostBridge } from './static-hosts-contract.js';
import { aotVirtualEngine } from './virtual-contract.js';
import type {
  AotBlockSpec,
  AotComponentSpec,
  AotHost,
  AotScope,
  AotView,
} from './element/aot-types.js';
import type { PathSpec, TemplateBlockMeta, TemplateMeta, VirtualScrollToOptions } from './template-types.js';

declare const __WEBUI_DEV__: boolean;
declare const __WEBUI_FEATURES__: number;

// ── AOT Template Registry & SSR Bootstrap State ─────────────────────

import { aotRuntimeReady, hasPendingDefinition, pendingDefinitions, setAotRuntimeReady } from './element/registry.js';
const waitingSpecHosts = new Map<string, Set<AotElement>>();
let pendingStaticHosts: (() => void) | undefined;
let webuiDataParsed = false;
let activeLeases: Set<() => void> | undefined;
let staticHostHook: ((tag: string, spec: AotComponentSpec) => void) | undefined;

const DEFERRED_REASON = typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
  ? 'hydration is deferred'
  : 'blocked';
const OPEN_SHADOW: ShadowRootInit = { mode: 'open' };
const EMPTY_SET: ReadonlySet<string> = Object.freeze(new Set<string>());
const noop = (): void => {};
const hasOwn = Object.hasOwn;
const nullObj = (): Record<string, unknown> => Object.create(null) as Record<string, unknown>;
const enum MountPhase {
  Mounted = 1,
  HydrationNotified = 2,
}
const enum AuthoredPhase {
  Live = 1,
  Flushing = 2,
}
const enum LifeFlag {
  Connected = 1,
  Connecting = 2,
  Disconnecting = 4,
  Moving = 8,
}
const enum DestroyLimit {
  SyncBatch = 32,
  Pending = 2000,
}

type AuthoredConnect = () => void | (() => void);
type WrappedCb = AuthoredConnect & { $o?: AuthoredConnect };

let abortedSignal: AbortSignal | undefined;

interface RuntimeGlobalBag {
  state?: Record<string, unknown>;
  chain?: unknown;
  templateHostExclusions?: Set<string>;
  _sl?: number;
  _rb?: () => void;
  _sc?: () => void;
  _ic?: number;
  __th?: number;
  __si?: number;
  __sr?: () => void;
  __sh?: () => void;
}

const wbag = (create?: 1): RuntimeGlobalBag | undefined =>
  typeof window < 'u' ? ((create ? (window.__webui ??= {}) : window.__webui) as RuntimeGlobalBag | undefined) : undefined;

const takeLease = (start?: 1): RuntimeGlobalBag | undefined => {
  const b = wbag(1);
  if (b) { start ? hydrationStart() : beginHydrationBatch(); b._sl = (b._sl || 0) + 1; }
  return b;
};

function dropStateLease(bag?: RuntimeGlobalBag, clearSc?: boolean): boolean {
  if (!bag?._sl || --bag._sl) return false;
  delete bag._sl;
  if (clearSc) delete bag._sc;
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
    for (const set of waitingSpecHosts.values()) {
      for (const h of set) if (h.$deferredSSR) { untrackWaitingHost(h); if (h.isConnected) resumeStreamingRoot?.(h); }
    }
  }
  bag._rb?.();
  return true;
}

function finishSpec(tag: string, spec: AotComponentSpec): void {
  completeDefinition(tag, spec);
  flushWaitingHosts(tag, spec);
}

let upgradeDefer = 0;
let deferLease = 0;
let routeCohort: Set<string> | undefined;
let deferredRegistrations: Map<string, AotComponentSpec> | undefined;
function adjustUpgradeDefer(delta: number): void {
  if ((upgradeDefer += delta) > 0) {
    if (!deferLease) { takeLease(); deferLease = 1; }
    return;
  }
  upgradeDefer = 0;
  const queued = deferredRegistrations;
  deferredRegistrations = undefined;
  const lease = deferLease;
  deferLease = 0;
  try {
    if (routeWait < 0) { routeWait = 0; activateAotRuntime(1); }
    if (queued?.size && aotRuntimeReady && !routeWait) {
      for (const [tag, spec] of queued) finishSpec(tag, spec);
      for (const [tag, spec] of queued) staticHostHook?.(tag, spec);
    }
  } finally {
    if (lease) { dropStateLease(wbag()); hydrationEnd(); }
  }
}
setAotUpgradeDeferHook(adjustUpgradeDefer);

setKnownTagChecker((tag) => {
  if (pendingDefinitions.has(tag)) return true;
  const spec = aotRegistry.get(tag);
  return !!spec && (!spec.th || !!wbag()?.__th);
});
connectAotRegistry(
  (tag, spec) => {
    if (!aotRuntimeReady) return;
    if (routeWait) { (routeCohort ??= new Set()).add(tag); return; }
    if (spec.hl) componentStyleRuntime?.pt?.(styleMetaShim(spec));
    if (upgradeDefer > 0) { (deferredRegistrations ??= new Map()).set(tag, spec); return; }
    runHydrationBatch(() => finishSpec(tag, spec));
    staticHostHook?.(tag, spec);
  },
  registerStyles,
);

export { aotRegistry, hasPendingDefinition, registerAotTemplates };

/** Whether `startRuntime()` has completed initial activation. */
export function isAotRuntimeReady(): boolean {
  return aotRuntimeReady;
}

function loadBootstrapData(): void {
  if (webuiDataParsed || typeof document > 'u') return;
  const el = document.getElementById('webui-data');
  if (!el && document.readyState === 'loading') return;
  const data = el?.textContent ? (JSON.parse(el.textContent) as NonNullable<Window['__webui']>) : undefined;
  if (data) {
    const prev = wbag() as NonNullable<Window['__webui']> | undefined;
    if (prev) {
      if (typeof data.buildId === 'string' && prev.buildId && !sameBuildId(prev.buildId, data.buildId)) {
        buildMismatch();
      }
      const { staticHosts: psh, styleInventory: psi, componentStyles: ps } = prev;
      const ns = data.componentStyles;
      if (ps && !styleCatalogBridge && !window.__webuiRegisterComponentStyles) {
        if (ns) {
          if (ps.strategy !== ns.strategy) buildMismatch();
          const nr = ns.resources, pr = ps.resources;
          for (const id of Object.keys(pr)) {
            if (!hasOwn(nr, id) || ((nr[id] as { css?: unknown }).css === null && (pr[id] as { css?: unknown }).css != null)) nr[id] = pr[id];
          }
          Object.assign(ns.closures, ps.closures);
        } else {
          data.componentStyles = ps;
        }
      }
      if (Array.isArray(psh)) {
        if (Array.isArray(data.staticHosts)) for (const h of data.staticHosts) if (!psh.includes(h)) psh.push(h);
        data.staticHosts = psh;
      }
      if (psi) {
        const delta = data.styleInventory || '';
        let merged = delta ? '' : psi;
        for (let i = 0; delta && (i < psi.length || i < delta.length); i++) {
          merged += (+('0x' + (psi[i] || 0)) | +('0x' + (delta[i] || 0))).toString(16);
        }
        data.styleInventory = merged;
      }
      Object.assign(prev, data);
    } else {
      window.__webui = data;
    }
  }
  el?.remove();
  webuiDataParsed = true;
  if (data?.componentStyles !== undefined) registerStyles(data.componentStyles);
}

function registerStyles(styles: unknown, deferLinks?: boolean): void {
  if (!styles) return;
  if (styleCatalogBridge) {
    const prepared = styleCatalogBridge[3](styles as ComponentStyles);
    if (prepared) {
      if (deferLinks && typeof document < 'u' && document.readyState !== 'complete') {
        if (typeof window < 'u') window.addEventListener('load', () => componentStyleRuntime?.ps?.(prepared), { once: true });
      } else if (!wbag()?._sl) {
        componentStyleRuntime?.ps?.(prepared);
      }
    }
  } else {
    queueCatalogStyles(styles);
  }
}

/** Read the SSR bootstrap state (or a single top-level key). */
export function getSSRState<T = Record<string, unknown>>(): Readonly<T> | undefined;
export function getSSRState<T = unknown>(key: string): T | undefined;
export function getSSRState(key?: string): unknown {
  if (typeof window > 'u') return undefined;
  loadBootstrapData();
  const state = wbag()?.state;
  return !state ? undefined : key === undefined ? state : hasOwn(state, key) ? state[key] : undefined;
}

/**
 * Keep SSR bootstrap state alive across an asynchronous component-definition import.
 *
 * When `work` is provided, the lease releases automatically once `work` settles.
 * Every lease is bounded by a finite safety timeout (`timeoutMs`, defaulting to
 * `15_000` ms when omitted, non-positive, or non-finite). Returns an idempotent
 * manual release callback.
 */
export function retainSSRState(
  work?: PromiseLike<unknown>,
  timeoutMs = 15_000,
): () => void {
  if (typeof window > 'u') return noop;
  loadBootstrapData();
  const loading = typeof document < 'u' && document.readyState === 'loading' && !webuiDataParsed;
  const bag = wbag(loading ? 1 : undefined);
  if (!bag || (bag.state === undefined && !loading)) return noop;
  const leases = activeLeases ??= new Set();
  bag._sl = (bag._sl || 0) + 1;
  bag._sc ??= () => leases.forEach((fn) => fn());
  const release = (timedOut?: unknown): void => {
    if (!leases.delete(release)) return;
    clearTimeout(timer);
    if (
      dropStateLease(bag, true)
      && !bag._rb
      && timedOut === noop
      && !aotRuntimeReady
      && bag.chain === undefined
      && !bag.templateHostExclusions
      && !bag._ic
    ) {
      delete bag.state;
    }
  };
  leases.add(release);
  const timer = setTimeout(
    release,
    Math.min(timeoutMs > 0 && Number.isFinite(timeoutMs) ? timeoutMs : 15_000, 2_147_483_647),
    noop,
  );
  (timer as { unref?: () => void }).unref?.();
  work?.then(release, release);
  return release;
}

export function releaseSSRBootstrapState(): void {
  const bag = wbag();
  if (!bag || bag.chain !== undefined) return;
  if (bag._sl || bag.templateHostExclusions) {
    bag._rb ||= releaseSSRBootstrapState;
    return;
  }
  delete bag._rb;
  bag._sc?.();
  delete bag._sc;
  delete bag._sl;
  delete bag.state;
}

const specAttrsCache = new WeakMap<AotComponentSpec, readonly string[]>();

function specAttributes(spec: AotComponentSpec): readonly string[] | undefined {
  if (!spec.tr?.length) return undefined;
  let cached = spec.ta ?? specAttrsCache.get(spec);
  if (!cached) specAttrsCache.set(spec, cached = spec.tr.map((k) => kebabCase(k, 1)));
  return cached;
}

function specRootForAttribute(spec: AotComponentSpec, attrName: string): string | undefined {
  return spec.tr?.[specAttributes(spec)?.indexOf(attrName) ?? -1];
}

function defineAotConstructor(
  ctor: CustomElementConstructor & { readonly observedAttributes?: readonly string[] },
  tagName: string,
  spec: AotComponentSpec,
): void {
  if (customElements.get(tagName)) return;
  const attrs = specAttributes(spec);
  if (attrs?.length) {
    Object.defineProperty(ctor, 'observedAttributes', {
      value: [...new Set([...(ctor.observedAttributes ?? EMPTY), ...attrs])],
      configurable: true,
    });
  }
  customElements.define(tagName, ctor);
}

const specOf = (h: AotElement): AotComponentSpec | undefined => h['$s'] ?? aotRegistry.get(h.localName);

function completeDefinition(tag: string, spec: AotComponentSpec): void {
  const ctor = pendingDefinitions.get(tag);
  if (!ctor) return;
  pendingDefinitions.delete(tag);
  defineAotConstructor(ctor, tag, spec);
}

function addSet<K, V>(m: { get(k: K): Set<V> | undefined; set(k: K, v: Set<V>): unknown }, k: K, v: V): void {
  let s = m.get(k);
  if (!s) m.set(k, s = new Set());
  s.add(v);
}

function delSet<K, V>(m: { get(k: K): Set<V> | undefined; delete(k: K): unknown }, k: K, v: V): void {
  const s = m.get(k);
  if (s?.delete(v) && !s.size) m.delete(k);
}

function trackWaitingHost(host: AotElement): void { addSet(waitingSpecHosts, host.localName, host); }
function untrackWaitingHost(host: AotElement): void { delSet(waitingSpecHosts, host.localName, host); }

function flushWaitingHosts(tag: string, spec: AotComponentSpec): void {
  const set = waitingSpecHosts.get(tag);
  if (!set) return;
  waitingSpecHosts.delete(tag);
  let errs: unknown[] | undefined;
  for (const host of set) {
    if (!host.isConnected) continue;
    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) && host.$deferredSSR) {
      host['$s'] = spec;
      resumeStreamingRoot?.(host);
      continue;
    }
    if (host['$h'] || host['$r'] || host['$dm']) continue;
    host['$s'] = spec;
    try {
      mountHost(host, spec, false, !!host['$mp']);
    } catch (e) {
      (errs ??= []).push(e);
    }
  }
  if (errs) throwHydrationErrors(errs);
}

// ── Authored Member Cache & Ancestor Hydration Barrier ──────────────

const authoredMembersCache = new WeakMap<Function, ReadonlySet<string>>();

function hasAuthoredMember(instance: object, key: string): boolean {
  if (!(instance as AotElement)['$sb']?.()) return false;
  if (hasOwn(instance, key)) return true;
  const ctor = instance.constructor;
  let members = authoredMembersCache.get(ctor);
  if (!members) {
    let set: Set<string> | undefined;
    for (
      let proto: object | null = ctor.prototype as object | null;
      proto && proto !== AotElement.prototype;
      proto = Object.getPrototypeOf(proto) as object | null
    ) {
      for (const name of Object.getOwnPropertyNames(proto)) (set ??= new Set()).add(name);
    }
    authoredMembersCache.set(ctor, members = set ?? EMPTY_SET);
  }
  return members.has(key);
}

function pathRoot(path: PathSpec): string {
  if (typeof path !== 'string') return path[0];
  const dot = path.indexOf('.');
  return dot < 0 ? path : path.slice(0, dot);
}

const styleGuarded = new WeakSet<Element>();
let observedStyleRuntime: ComponentStyleRuntime | undefined;
let activeBootstrapState: Record<string, unknown> | undefined;

function handleStyleGuard(host: HTMLElement, state: number, error?: Error): void {
  if (!state) {
    styleGuarded.add(host);
    queueRenderWork(host, STYLE_WORK);
    return;
  }
  if (state > 1) styleGuarded.delete(host);
  const w = observingRender ? renderWork : undefined;
  const prev = w?.n(host);
  try {
    if (error) renderWork?.x(host, error);
  } finally {
    if (state > 1) finishRenderWork(host, STYLE_WORK);
    w?.l(host, prev);
  }
}

const metaShimCache = new WeakMap<AotComponentSpec, TemplateMeta>();
function styleMetaShim(spec: AotComponentSpec): TemplateMeta {
  let shim = metaShimCache.get(spec);
  if (!shim) {
    shim = {
      v: 8,
      h: spec.r.h.h,
      sd: spec.sd,
      b: spec.bs as unknown as TemplateMeta['b'],
      lp: spec.lo ? {} : undefined,
    };
    registerTrustedBox(shim);
    metaShimCache.set(spec, shim);
  }
  return shim;
}

function installStyles(
  host: AotElement,
  spec: AotComponentSpec,
  freshShadow: boolean,
  root: ShadowRoot | HTMLElement,
  isSSR: boolean,
): void {
  const styles = requireAotStyleRuntime(host.localName, !!spec.hl, !!spec.sd, host.ownerDocument, isSSR && root === host);
  if (!styles) return;
  if (observedStyleRuntime !== styles) (observedStyleRuntime = styles).og?.(handleStyleGuard);
  void styles.install(
    host.localName,
    root.nodeType === 11 ? (root as ShadowRoot) : styleTargetFor(host),
    host,
    freshShadow,
    styleMetaShim(spec),
  )?.catch(console.error);
}

// ── Coalesced Disconnect Teardown ───────────────────────────────────

const pendingDestroy: Array<AotElement | undefined> = [];
let destroyCursor = 0;
let destroyQueued = 0;

function drainDestroy(): void {
  const all = destroyQueued === 3 || observingRender;
  destroyQueued = 0;
  let processed = 0;
  try {
    while (destroyCursor < pendingDestroy.length) {
      const el = pendingDestroy[destroyCursor]!;
      pendingDestroy[destroyCursor++] = undefined;
      if (el['$dq'] & 1) {
        if (!el.isConnected) {
          el['$dq'] = 0;
          el.$destroy();
          if (!all && ++processed >= DestroyLimit.SyncBatch) break;
        } else {
          el['$dq'] &= ~1;
        }
      }
    }
  } finally {
    if (destroyCursor >= pendingDestroy.length) {
      pendingDestroy.length = destroyCursor = 0;
    } else if (!destroyQueued) {
      destroyQueued = 2;
      (globalThis as {
        scheduler?: { postTask?: (cb: () => void, o: { priority: string }) => unknown };
      }).scheduler?.postTask?.(drainDestroy, { priority: 'background' }) || setTimeout(drainDestroy);
    }
  }
}

// ── Ancestor Hydration Barrier ──────────────────────────────────────

const deferredByAncestor = new WeakMap<Element, Set<AotElement>>();
const deferredAncestorOf = new WeakMap<AotElement, Element>();
const barrierQueue: Array<AotElement | undefined> = [];
let barrierCursor = 0;
let drainingBarriers = false;

function nearestBarrier(start: Element, bypassAncestor?: Element): Element | undefined {
  for (let cur: Element = start; ;) {
    let parent: Element | null = cur.assignedSlot ?? cur.parentElement;
    if (!parent) {
      const root = cur.getRootNode?.();
      parent = root?.nodeType === 11 ? ((root as ShadowRoot).host ?? null) : null;
    }
    if (!parent) return undefined;
    cur = parent;
    if (parent === bypassAncestor) continue;
    const sp = aotRegistry.get(parent.localName);
    if (parent instanceof AotElement
      ? !sp?.th && (parent.$deferredSSR || !parent['$h'])
      : (sp && !sp.th) || pendingDefinitions.has(parent.localName)
    ) return parent;
  }
}

let warnedMissingLazyCoordinator = false;

export function resolveAotLazyHydrationMode(
  host: Element,
  spec: AotComponentSpec,
): LazyHydrationMode | undefined {
  const policy = spec.wp;
  if (
    (policy !== LAZY_HYDRATION_VIEWPORT && policy !== LAZY_HYDRATION_CONTENT_VISIBILITY)
    || (policy === LAZY_HYDRATION_CONTENT_VISIBILITY && host.getAttribute('w-render') === 'eager')
    || host.getAttribute('w-hydrate') === 'eager'
  ) return undefined;
  if (!isLazyHydrationCoordinatorInstalled()) {
    if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && !warnedMissingLazyCoordinator) {
      warnedMissingLazyCoordinator = true;
      console.warn(
        `[WebUI] <${host.localName}> was compiled with ${policy === LAZY_HYDRATION_CONTENT_VISIBILITY ? 'w-render="lazy"' : 'w-hydrate="lazy"'}, but '@microsoft/webui-framework/lazy-hydration.js' was not imported, so it hydrated eagerly instead.`,
      );
    }
    return undefined;
  }
  return supportsLazyHydration() ? policy : undefined;
}

function registerBarrier(child: AotElement, ancestor: Element): void {
  detachBarrier(child);
  deferredAncestorOf.set(child, ancestor);
  addSet(deferredByAncestor, ancestor, child);
}

function detachBarrier(child: AotElement): void {
  const ancestor = deferredAncestorOf.get(child);
  if (!ancestor) return;
  deferredAncestorOf.delete(child);
  delSet(deferredByAncestor, ancestor, child);
}

function throwHydrationErrors(errors: unknown[]): never {
  if (errors.length === 1) throw errors[0];
  throw new AggregateError(
    errors,
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? 'multiple deferred descendants failed to hydrate'
      : 'Hydration failed.',
  );
}

function drainDeferred(ancestor: AotElement, visit: (child: AotElement) => void): boolean {
  const set = deferredByAncestor.get(ancestor);
  if (!set) return false;
  deferredByAncestor.delete(ancestor);
  for (const child of set) {
    if (deferredAncestorOf.get(child) === ancestor) {
      deferredAncestorOf.delete(child);
      visit(child);
    }
  }
  return true;
}

const isStreamed = (el: Element): boolean =>
  el.hasAttribute(STREAMED_HOST_ATTR) && isStreamingHydrationMode();

function releaseBarriers(ancestor: AotElement): void {
  if (!drainDeferred(ancestor, (c) => { barrierQueue.push(c); }) || drainingBarriers) return;
  drainingBarriers = true;
  let errors: unknown[] | undefined;
  try {
    while (barrierCursor < barrierQueue.length) {
      const child = barrierQueue[barrierCursor]!;
      barrierQueue[barrierCursor++] = undefined;
      if (child.isConnected && !child['$h']) {
        try {
          recheckDeferredBarrier(child);
        } catch (error) {
          (errors ??= []).push(error);
        }
      }
    }
  } finally {
    barrierQueue.length = barrierCursor = 0;
    drainingBarriers = false;
  }
  if (errors) throwHydrationErrors(errors);
}

function finishHostHydration(host: AotElement): void {
  let errors: unknown[] | undefined;
  hydrationStart();
  try {
    const w = observingRender ? renderWork : undefined;
    const prev = w?.n(host);
    try {
      host['$nh']();
    } catch (error) {
      renderWork?.x(host, error);
      (errors ??= []).push(error);
    } finally {
      w?.l(host, prev);
    }
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
      try {
        releaseBarriers(host);
      } catch (error) {
        if (error instanceof AggregateError && errors) errors.push(...error.errors);
        else (errors ??= []).push(error);
      }
    }
  } finally {
    hydrationEnd();
  }
  if (errors) throwHydrationErrors(errors);
}

// ── Pre-upgrade Property Capture ────────────────────────────────────

function definePreUpgrade(
  host: Element,
  pu: Record<string, unknown>,
  k: string,
  mode?: 2,
): void {
  Object.defineProperty(
    host,
    k,
    mode
      ? { configurable: true, enumerable: true, writable: true, value: pu[k] }
      : {
          configurable: true,
          get: () => pu[k],
          set: (v: unknown) => { if (host.matches(':defined')) pu[k] = v; },
        },
  );
}

function capturePreUpgrade(host: AotElement, observables: ReadonlySet<string>): void {
  const rec = host as unknown as Record<string, unknown>;
  let tr: readonly string[] | undefined;
  for (const name of Object.getOwnPropertyNames(host)) {
    const isObs = observables.has(name);
    if (!isObs && !(tr ??= aotRegistry.get(host.localName)?.tr)?.includes(name)) continue;
    const pu = (host.$pu ??= (host.$pk = host.isConnected, nullObj()));
    pu[name] = rec[name];
    if (isObs) delete rec[name];
    else definePreUpgrade(host, pu, name);
  }
}

function takePreUpgrade(host: AotElement, mode?: 2): Record<string, unknown> | undefined {
  const pu = host.$pu;
  if (!pu) return undefined;
  const connected = host.$pk;
  host.$pk = host.$pu = undefined;
  const rec = host as unknown as Record<string, unknown>, dr = host['$dr'];
  for (const k of Object.keys(pu)) {
    const d = Object.getOwnPropertyDescriptor(rec, k);
    if (d && 'value' in d && !connected) pu[k] = d.value;
    if (mode) d ? definePreUpgrade(host, pu, k, 2) : !dr?.has(k) && (rec[k] = pu[k]);
    else delete rec[k];
  }
  return pu;
}

// ── AotElement Base Class ───────────────────────────────────────────

export class AotElement extends HTMLElement implements AotHost {
  declare private $r: AotView | null;
  declare private $s: AotComponentSpec | undefined;
  declare private $ready: boolean;
  declare private $h: boolean;
  /** Shared name checked by `@observable` decorator to preserve deferred writes. */
  declare $deferredSSR: boolean;
  declare private $dr: Set<string> | undefined;
  declare private $dw: Set<string> | undefined;
  declare private $bp: boolean | undefined;
  declare private $mr: boolean | undefined;
  declare private $dm: boolean | undefined;
  declare private $sr: boolean | undefined;
  declare $mp: number | undefined;
  declare $us: boolean | undefined;
  declare $ts: Record<string, unknown> | undefined;
  declare $pr: Set<string> | undefined;
  declare $ds: Record<string, unknown> | undefined;
  declare $x: boolean | undefined;
  declare private $dp: number | string | string[] | null | undefined;
  declare [RENDER_PENDING]?: number;
  declare private $dq: number;
  declare $pu: Record<string, unknown> | undefined;
  declare $pk: boolean | undefined;
  declare private $wc: number | readonly string[] | null | undefined;
  declare private $lm: LazyHydrationMode | undefined;
  declare private $pw: Set<string> | undefined;
  declare private $gu: boolean | undefined;
  declare private $lf: number;
  declare private $lc: readonly (AuthoredConnect | undefined)[] | undefined;
  declare private $as: AbortController | undefined;
  declare private $cl: (() => void) | undefined;
  declare [LAZY_HYDRATION_ACTIVATE]: (state?: Record<string, unknown>) => void;
  declare [STREAMING_BOUNDARY_ACTIVATE]: (
    state?: Record<string, unknown>,
    bypassAncestor?: Element,
  ) => ActivationOutcome;
  declare [STREAMING_BOUNDARY_ABANDON]: () => void;
  protected $fch(): (() => readonly [
    (root: ShadowRoot | HTMLElement, host: HTMLElement, guard: boolean) => FormHydrationState,
    (root: ShadowRoot | HTMLElement, host: HTMLElement, state: FormHydrationState, ok?: boolean) => void,
  ]) | undefined {
    return undefined;
  }

  static {
    const p = this.prototype;
    p.$r = null;
    p.$ready = p.$h = p.$deferredSSR = false;
    p.$dq = p.$lf = 0;
  }

  get $hydratedFromSSR(): boolean {
    return !!this.$sr || this.$deferredSSR;
  }

  /** Connection-scoped `AbortSignal` allocated lazily on first read and aborted on disconnect or teardown. */
  get $signal(): AbortSignal {
    return !this.isConnected || (this.$lf & LifeFlag.Disconnecting)
      ? (abortedSignal ??= AbortSignal.abort())
      : (this.$as ??= new AbortController()).signal;
  }

  static define(tagName: string): void {
    const ctor = this as CustomElementConstructor;
    installLifecycleGate(ctor);
    const spec = aotRuntimeReady && !routeWait ? aotRegistry.get(tagName) : undefined;
    if (!spec || upgradeDefer > 0) {
      pendingDefinitions.set(tagName, ctor);
      if (spec) (deferredRegistrations ??= new Map()).set(tagName, spec);
      return;
    }
    defineAotConstructor(ctor, tagName, spec);
  }

  $a(key: string): boolean { return hasAuthoredMember(this, key); }

  $k(path: PathSpec, scope?: AotScope): boolean {
    const root = pathRoot(path);
    let frame: AotScope | undefined;
    for (let cur = scope; cur; cur = cur.p) {
      if (cur.n === root) { frame = cur; break; }
    }
    if (frame ? frame.k === false : !hasAuthoredMember(this, root) && !(this.$ts && hasOwn(this.$ts, root))) {
      return false;
    }
    return !!this.$x
      || !(frame ? frame.pr : this.$pr?.has(root))
      || !!dotWalk(frame ? frame.v : this.$ts![root], path, typeof path === 'string' ? root.length + 1 : 1, true);
  }

  $i(path: PathSpec, scope?: AotScope): boolean {
    const root = pathRoot(path);
    for (let cur = scope; cur; cur = cur.p) if (cur.n === root) return !!cur.pr;
    return !!this.$pr?.has(root);
  }

  $b(fn: () => void): void {
    const prev = activeBootstrapState;
    activeBootstrapState = this.$ds;
    try { fn(); } finally { activeBootstrapState = prev; }
  }

  [WEBUI_SET_STATE_KEY](key: string, value: unknown): boolean {
    return setHostKey(this, key, value);
  }

  connectedCallback(): void | (() => void) {
    if (this.$lf & LifeFlag.Connecting) return;
    const dq = this.$dq;
    if (dq) {
      this.$dq = 0;
      if (dq & 4) this.$sa();
      if ((dq & 3) === 2 && !this.$dp && !(this as unknown as { $pc?: Map<string, unknown> }).$pc) {
        if (this.$lc && !(this.$lf & LifeFlag.Connected)) this.$nh();
        return;
      }
    }
    if (this.$deferredSSR) {
      renderWork?.c(this);
      this.$ready = true;
      if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256)))
        && this.$lm
        && !nearestBarrier(this)
      ) {
        observeLazyHydration(this, this.$lm);
        return;
      }
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
        recheckDeferredBarrier(this);
      }
      return;
    }
    if (this.$dm) return;
    if (this.$h && this.$r) {
      renderWork?.c(this);
      aotVirtualEngine?.onConnect?.(this);
      hydrationStart();
      try {
        this.$ready = true;
        if (this.$dp) enqueueRender(this);
        if (dq !== 1) this.$sa();
        this.$nh();
        if (this[RENDER_PENDING]) flushRender(this);
      } finally {
        hydrationEnd();
      }
      return;
    }
    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) && !this.$mp && isStreamed(this)) {
      takePreUpgrade(this);
      this.$deferredSSR = this.$ready = true;
      resumeStreamingRoot?.(this);
      return;
    }
    const spec = specOf(this);
    if (!spec || !aotRuntimeReady || routeCohort?.has(this.localName)) {
      trackWaitingHost(this);
      if (aotRuntimeReady && !spec && !routeWait) {
        blockRenderWork(this, MISSING_META_REASON);
      }
      return;
    }
    untrackWaitingHost(this);
    this.$s = spec;
    mountHost(this, spec, false, !!this.$mp);
  }

  disconnectedCallback(): void {
    if (this.$lf & LifeFlag.Disconnecting) return;
    try {
      if (this.$lf & LifeFlag.Connected) teardownConnection(this, 1);
    } finally {
      this.$dc();
      renderWork?.c(this);
      if (this.isConnected) {
        if (this.$h) this.$dq |= 2;
      } else {
        teardownConnection(this);
        aotVirtualEngine?.onDisconnect?.(this);
        if (
          (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256)))
          && this.$lm
        ) disconnectLazyHydration(this);
        untrackWaitingHost(this);
        if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) detachBarrier(this);
        const guarded = styleGuarded.has(this);
        if (this.$r || guarded) {
          if (!(this.$dq & 1)) { this.$dq |= 1; pendingDestroy.push(this); }
          const urgent = guarded || observingRender || pendingDestroy.length - destroyCursor > DestroyLimit.Pending;
          const prev = destroyQueued;
          if (!prev || (urgent && prev !== 3)) {
            destroyQueued = urgent ? 3 : 1;
            if (prev !== 1) queueMicrotask(drainDestroy);
          }
        }
      }
    }
  }

  connectedMoveCallback(): void {
    if (this.$lf & LifeFlag.Moving) return;
    renderWork?.c(this);
    if (this.$lf & LifeFlag.Connected) {
      if (this.$lc?.[2] && this.isConnected) callWithFlag(this, LifeFlag.Moving, this.$lc[2]);
    } else if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64))
      && this.$deferredSSR
    ) {
      recheckDeferredBarrier(this);
    }
  }

  $destroy(): void {
    try {
      teardownConnection(this, this.$lf & LifeFlag.Connected);
    } finally {
      this.$dq = 0;
      const hasGuard = styleGuarded.delete(this);
      takePreUpgrade(this, 2);
      destroyRenderWork(this);
      takePendingParentState(this);
      if (this.shadowRoot || hasGuard) {
        if (componentStyleRuntime?.cm?.(this.shadowRoot, hasGuard ? this : undefined)) {
          this.$mr = true;
        }
      }
      this.$ready = this.$us = this.$deferredSSR = this.$dm = this.$bp = false;
      this.$dr = this.$dw = undefined;
      if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256)))
        && this.$lm
      ) { disconnectLazyHydration(this); this.$lm = undefined; }
      untrackWaitingHost(this);
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
        detachBarrier(this);
        drainDeferred(this, (ch) => { if (ch.isConnected && !ch['$h']) recheckDeferredBarrier(ch); });
      }
      if (this.$r) {
        disposeView(this, this.$r, false);
        this.$r = this.$dp = null;
        this.$wc = undefined;
        this.$h = false;
      }
    }
  }

  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
    if (Object.is(oldVal, newVal)) return;
    const spec = specOf(this);
    const prop = spec && specRootForAttribute(spec, name);
    if (prop && !hasAuthoredMember(this, prop)) writeTplState(this, prop, newVal);
  }

  setState(state: Record<string, unknown>): void {
    captureDescendant(this, state, true);
    for (const key of Object.keys(state)) setHostKey(this, key, state[key]);
    this[FLUSH_UPDATES]();
  }

  [REQUEST_UPDATE](path?: string): void {
    if (this.$deferredSSR) {
      if (path) {
        blockRenderWork(this, DEFERRED_REASON);
        (this.$dr ??= new Set()).add(pathRoot(path));
      }
      return;
    }
    if (!this.$ready || !this.$r) {
      if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && path && !this.$h) {
        (this.$pw ??= new Set()).add(pathRoot(path));
      }
      return;
    }
    if (path) {
      if (markDirtyKey(this, path)) enqueueRender(this);
      return;
    }
    this.$dp = null;
    const tracked = queueRenderWork(this, UPDATE_WORK, true);
    const prev = tracked ? renderWork?.n(this) : undefined;
    try {
      this.$r.up(this, this.$r, void 0, void 0, false, true);
    } catch (error) {
      renderWork?.x(this, error);
      throw error;
    } finally {
      if (tracked) { finishRenderWork(this, UPDATE_WORK); renderWork?.l(this, prev); }
    }
  }

  [FLUSH_UPDATES](): void {
    if (this.$mp === MountPhase.Mounted) this.$nh();
    if (this[RENDER_PENDING]) flushRender(this);
  }

  $flush(): void {
    flush();
  }

  $scrollToIndex(index: number, options?: VirtualScrollToOptions): Promise<boolean> {
    return aotVirtualEngine?.scrollToIndex(this, index, options) ?? Promise.resolve(false);
  }

  $scrollToKey(key: string | number, options?: VirtualScrollToOptions): Promise<boolean> {
    return aotVirtualEngine?.scrollToKey(this, key, options) ?? Promise.resolve(false);
  }

  $prefetch(path?: string): Promise<void> {
    return ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128))
      && lazyAotEngine?.p(this.localName, path)) || Promise.resolve();
  }

  $whenRendered(): Promise<void>;
  $whenRendered<T>(callback: () => T): Promise<Awaited<T> | undefined>;
  $whenRendered<T>(callback?: () => T): Promise<Awaited<T> | undefined | void> {
    const unavailable = this.$deferredSSR
      ? DEFERRED_REASON
      : !this.$h || !this.$r
        ? (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'the component has not mounted' : DEFERRED_REASON)
        : undefined;
    return requestWhenRendered(this, unavailable, callback);
  }

  [RENDER](requireKnown = false, full = false): void {
    if (!this[RENDER_PENDING]) return;
    const root = this.$r;
    if (!this.$ready || !root) { this.$dp = null; finishRender(this); return; }
    if (!this.isConnected) { finishRender(this); return; }
    const rk = requireKnown || !!this.$gu;
    const prevRelaxed = this.$x;
    this.$x = true;
    try {
      withIsolatedStructuralQueues(runRenderLoop, this, rk, full);
    } catch (error) {
      renderWork?.x(this, error);
      throw error;
    } finally {
      this.$x = prevRelaxed;
      finishRender(this);
      if (this.$dp && this.isConnected) enqueueRender(this);
    }
  }

  protected $on(): ReadonlySet<string> { return EMPTY_SET; }
  protected $sas(_key: string): boolean { return true; }
  /** Whether SSR bootstrap state should seed observables on this element. */
  protected $su(): boolean { return true; }
  /** Shared hydration state read by `@attr` decorator for deferred attribute reflection. */
  get $hydrated(): boolean { return this.$h; }
  protected $sa(): void {}
  protected $dc(): void {}
  protected $ra(): boolean { return true; }
  protected $sb(): boolean { return true; }
  protected $ce(): boolean { return this.$h && this.$r !== null && this.$ready && this.isConnected; }
  protected hydratedCallback(): void {}
  protected $nh(): void { invokeRenderCallback(this, deliverHydration); }
}

function tryStreamedLazy(
  host: AotElement,
  spec: AotComponentSpec,
  state: Record<string, unknown> | undefined,
  prime?: 1,
): boolean {
  const mode = host['$lm'] ?? resolveAotLazyHydrationMode(host, spec);
  if (!mode) return false;
  host['$lm'] = mode;
  if (prime) primeBoot(host, state, 1);
  observeStreamedLazyHydration(host as unknown as Parameters<typeof observeStreamedLazyHydration>[0], state, mode);
  return true;
}

if (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256))) {
  (AotElement.prototype as unknown as Record<symbol, unknown>)[LAZY_HYDRATION_ACTIVATE] =
    function (this: AotElement, state?: Record<string, unknown>): void {
      const spec = specOf(this);
      if (!spec || this['$h']) return;
      if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))
        && !isStreamedLazyActivation(this as unknown as Parameters<typeof isStreamedLazyActivation>[0])
        && isStreamed(this)
        && tryStreamedLazy(this, spec, state)
      ) return;
      this['$lm'] = undefined;
      this['$s'] = spec;
      mountHost(this, spec, true, false, state, true);
    };
}

if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
  (AotElement.prototype as unknown as Record<symbol, unknown>)[STREAMING_BOUNDARY_ABANDON] =
    function (this: AotElement): void {
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
        detachBarrier(this);
        releaseBarriers(this);
      }
      if (!this.$mp) this['$sr'] = false;
      this.$deferredSSR = this['$ready'] = false;
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) this['$pw'] = undefined;
      this['$dw'] = this['$dr'] = undefined;
    };

  (AotElement.prototype as unknown as Record<symbol, unknown>)[STREAMING_BOUNDARY_ACTIVATE] =
    function (
      this: AotElement,
      state?: Record<string, unknown>,
      bypassAncestor?: Element,
    ): ActivationOutcome {
      if (this['$h'] || !(this.$deferredSSR || this.hasAttribute(STREAMED_HOST_ATTR))) {
        return ACTIVATION_ACTIVATED;
      }
      this.$deferredSSR = this['$ready'] = true;
      const spec = specOf(this);
      if (!spec) {
        if (wbag()?._sl) {
          trackWaitingHost(this);
          return ACTIVATION_ANCESTOR_BARRIER;
        }
        blockRenderWork(this, DEFERRED_REASON);
        return ACTIVATION_MISSING_TEMPLATE;
      }
      this['$s'] = spec;
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
        const barrier = nearestBarrier(this, bypassAncestor);
        if (barrier) {
          if (this['$sb']()) primeBoot(this, state, 1);
          registerBarrier(this, barrier);
          return ACTIVATION_ANCESTOR_BARRIER;
        }
      }
      if (!(this['$sb'] as (a?: 1 | 2, b?: Record<string, unknown>) => boolean)(1, state)) {
        return this['$h'] ? ACTIVATION_ACTIVATED : ACTIVATION_STATIC_HOST_OPT_OUT;
      }
      if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256)))
        && tryStreamedLazy(this, spec, state, 1)
      ) return ACTIVATION_ACTIVATED;
      mountHost(this, spec, true, false, state, true);
      return ACTIVATION_ACTIVATED;
    };
}

function resolveWildcards(host: AotElement): number | readonly string[] | null {
  if (host['$wc'] !== undefined) return host['$wc'];
  const spec = host['$s'], dk = spec?.dk, bm = spec?.bm, dg = spec?.dg, obs = host['$on']();
  let list: string[] | undefined, mask = 0, seenGroups: Set<number> | undefined;
  if (dk) {
    for (let i = 0; i < dk.length; i++) {
      const k = dk[i];
      if (!obs.has(k) && hasAuthoredMember(host, k)) {
        if (dg) {
          const g = dg[i];
          if (seenGroups?.has(g)) continue;
          (seenGroups ??= new Set()).add(g);
        }
        if (bm) mask |= 1 << i;
        else (list ??= []).push(k);
      }
    }
  }
  return (host['$wc'] = bm ? mask : (list ?? null));
}

function writeTplState(host: AotElement, key: string, value: unknown): void {
  const ts = host.$ts ?? (host.$ts = nullObj());
  const changed = !hasOwn(ts, key) || !Object.is(ts[key], value);
  ts[key] = value;
  if (host.$pr?.delete(key) || changed || host.$deferredSSR) host[REQUEST_UPDATE](key);
}

function setHostKey(host: AotElement, key: string, value: unknown, own?: boolean): boolean {
  const rec = host as unknown as Record<string, unknown>;
  const isObs = host['$on']().has(key);
  if (isObs && key in host) return (rec[key] = value, true);
  if (isObs || own) { rec[isObs ? `_${key}` : key] = value; host[REQUEST_UPDATE](key); return true; }
  const tr = specOf(host)?.tr;
  if (tr?.includes(key) && !hasAuthoredMember(host, key)) {
    if (hasOwn(host, key)) delete rec[key];
    writeTplState(host, key, value);
    return true;
  }
  return false;
}

function recheckDeferredBarrier(host: AotElement): void {
  detachBarrier(host);
  if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) && isStreamed(host)) return void resumeStreamingRoot?.(host);
  const barrier = nearestBarrier(host);
  if (barrier) return registerBarrier(host, barrier);
  const sp = specOf(host);
  if (sp && (host['$sb'] as (a?: 1 | 2) => boolean)(2)) mountHost(host, sp, true, false);
}

function captureDescendant(host: AotElement, state: Record<string, unknown>, explicit = false): void {
  const ds = specOf(host)?.ds;
  if (!ds) return;
  const keys = ds === 1 ? Object.keys(state) : ds;
  const skip = explicit ? undefined : host['$dw'];
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    if (!hasOwn(state, key) || skip?.has(key)) continue;
    (host.$ds ??= {})[key] = state[key];
    if (explicit && host.$deferredSSR) (host['$dw'] ??= new Set()).add(key);
  }
}

function primeBoot(host: AotElement, boot: Record<string, unknown> | undefined, force?: 1): void {
  if (boot && (force || !host['$bp'])) {
    seedState(host, boot, false);
    host['$bp'] = true;
  }
}

function seedState(host: AotElement, state: Record<string, unknown> | undefined, fromParent = false): void {
  if (!state || typeof state !== 'object') return;
  const obs = host['$on'](), spec = host['$s'], tr = spec?.tr, deferred = host['$dr'];
  const rec = host as unknown as Record<string, unknown>;
  let idx: number;
  for (const key of Object.keys(state)) {
    if (deferred?.has(key)) continue;
    const val = state[key];
    if (obs.has(key)) {
      if (fromParent || host['$sas'](key)) rec[`_${key}`] = val;
    } else if (tr && (idx = tr.indexOf(key)) >= 0) {
      const attr = specAttributes(spec!)?.[idx];
      const ok = fromParent || !attr || !host.hasAttribute(attr);
      if (!hasAuthoredMember(host, key)) {
        if (hasOwn(host, key)) delete rec[key];
        if (ok) {
          (host.$ts ??= nullObj())[key] = val;
          if (fromParent) host.$pr?.delete(key);
          else if (val && typeof val === 'object') (host.$pr ??= new Set()).add(key);
        }
      } else if (fromParent) {
        rec[key] = val;
      } else if (ok) {
        const d = Object.getOwnPropertyDescriptor(host, key);
        if (d?.writable && typeof d.value !== 'function') rec[key] = val;
      }
    } else if (fromParent) {
      rec[key] = val;
    }
  }
  if (!fromParent) captureDescendant(host, state);
}

function applyMap(
  host: AotElement,
  src: Record<string, unknown> | undefined,
  own?: boolean,
  skip?: ReadonlySet<string>,
): void {
  if (!src) return;
  for (const k of Object.keys(src)) {
    if (skip?.has(k)) continue;
    if (!setHostKey(host, k, src[k], own)) (host as unknown as Record<string, unknown>)[k] = src[k];
    host[REQUEST_UPDATE](k);
  }
}

const isHostAlive = (h: AotElement, r: AotView): boolean => h['$r'] === r && h['$ready'] && h.isConnected;
const runFullPatch = (h: AotElement, v: AotView, rk: boolean): void => v.up(h, v, void 0, void 0, rk, true);

function runRenderLoop(host: AotElement, rk: boolean, full: boolean): void {
  const root = host['$r']!;
  const patch = (d: string | number): void => root.up(host, root, void 0, d as string, rk, full);
  let ok = true;
  while (host['$dp'] && ok) {
    const dirty = host['$dp'];
    host['$dp'] = null;
    if (typeof dirty === 'number') {
      patch(dirty | (resolveWildcards(host) as number));
    } else {
      if (typeof dirty === 'string') {
        patch(dirty);
      } else {
        let i = 0;
        try {
          for (; i < dirty.length; i++) {
            patch(dirty[i]);
            if (!(ok = isHostAlive(host, root))) break;
          }
        } finally {
          while (++i < dirty.length) markDirtyKey(host, dirty[i], 1);
        }
      }
      const wc = ok && (resolveWildcards(host) as readonly string[] | null);
      if (wc && (ok = isHostAlive(host, root))) {
        for (let i = 0; i < wc.length; i++) patch(wc[i]);
      }
    }
    if (ok && host['$dp']) ok = isHostAlive(host, root);
  }
}

function markDirtyKey(host: AotElement, path: string, force?: 1): boolean {
  const spec = host['$s'], dk = spec?.dk, idx = dk ? dk.indexOf(path) : -1;
  if (spec?.bm) {
    const bit = idx >= 0 ? 1 << idx : (resolveWildcards(host) as number);
    return !!bit && ((host['$dp'] = ((host['$dp'] as number) | 0) | bit), true);
  }
  if (!force && idx < 0 && !resolveWildcards(host)) return false;
  const dirty = host['$dp'];
  host['$dp'] = !dirty || dirty === path
    ? path
    : typeof dirty === 'string'
      ? [dirty, path]
      : ((dirty as string[]).includes(path) || (dirty as string[]).push(path), dirty);
  return true;
}

function clearRawCaches(root: AotView): void {
  const stack: AotView[] = [root];
  while (stack.length) {
    const cur = stack.pop()!;
    if (cur.rw) for (const r of cur.rw) if (r) r.v = undefined;
    for (const slot of cur.cd) if (slot && (slot as AotView).up) stack.push(slot as AotView);
    for (const rep of cur.rp) {
      if (rep.f === 1) {
        if (rep.vst) stack.push(rep.vst);
        for (const child of rep.rs) stack.push(child);
      }
    }
  }
}

function mountHost(
  host: AotElement,
  spec: AotComponentSpec,
  forceSSR: boolean,
  reconnecting: boolean,
  boundaryState?: Record<string, unknown>,
  fromLazyWake = false,
): void {
  if (host['$h']) return;
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) {
    lazyAotEngine?.j(host);
  }
  const w = observingRender ? renderWork : undefined;
  const prev = w?.n(host);
  let shouldFinish = false;
  let hydrationActive = false;
  let linkReconcile: (() => void) | undefined;
  try {
    const shadow = host.shadowRoot, shadowInit = spec.sd;
    const renderShadow = shadow ?? (shadowInit ? host.attachShadow(shadowInit === 1 ? OPEN_SHADOW : shadowInit) : null);
    const root: ShadowRoot | HTMLElement = renderShadow ?? host;
    let isSSR = false, freshShadow = false;
    const resetRoot = (reconnecting && (!!spec.st || (typeof __WEBUI_FEATURES__ !== 'undefined' && !(__WEBUI_FEATURES__ & 64)))) || !!host['$mr'];
    host['$mr'] = false;

    if (resetRoot) {
      const ch = root.children, retained = [...ch].filter(isComponentStyleMarker);
      componentStyleRuntime?.cb?.(ch);
      root.replaceChildren(...retained);
    } else if (shadow || (!shadowInit && (host.firstChild || forceSSR))) {
      isSSR = true;
    } else if (renderShadow) {
      freshShadow = true;
    }

    if ((isSSR || forceSSR) && !reconnecting) host['$sr'] = true;
    installStyles(host, spec, freshShadow, root, isSSR);

    const ssrBoot = boundaryState ?? (
      isSSR
        ? (!((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) && host.hasAttribute?.(STREAMED_HOST_ATTR)) && host['$su']() ? getSSRState<Record<string, unknown>>() : undefined)
        : activeBootstrapState
    );
    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) && isSSR && !reconnecting) {
      const barrier = !forceSSR ? nearestBarrier(host) : undefined;
      if (barrier) {
        host.$deferredSSR = host['$ready'] = true;
        primeBoot(host, ssrBoot);
        return registerBarrier(host, barrier);
      }
      if (!fromLazyWake && (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 256))) {
        const lazyMode = resolveAotLazyHydrationMode(host, spec);
        if (lazyMode) {
          host.$deferredSSR = host['$ready'] = true;
          host['$lm'] = lazyMode;
          primeBoot(host, ssrBoot);
          return observeLazyHydration(
            host as unknown as Parameters<typeof observeLazyHydration>[0],
            lazyMode,
          );
        }
      }
    }

    host.$deferredSSR = false;
    host['$lm'] = undefined;
    const primed = host['$bp'];
    host['$bp'] = false;
    const fc = (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 32)) && isSSR
      ? (spec.fc ?? host['$fch']())?.()
      : undefined;
    const formState: FormHydrationState | undefined = fc?.[0](root, host, !reconnecting);
    let formOk = false;

    hydrationStart();
    hydrationActive = true;
    const preUpgrade = takePreUpgrade(host);
    const pending = takePendingParentState(host);
    let liveDelta: Record<string, unknown> | undefined;
    let staging: DocumentFragment | Element | null = null;
    try {
      if (!reconnecting) {
        if (!primed) seedState(host, ssrBoot);
        host['$dw'] = undefined;
        seedState(host, pending?.s, true);
        if (pending?.d) isSSR ? (liveDelta = pending.d) : seedState(host, pending.d, true);
      }
      if (!isSSR && preUpgrade) applyMap(host, preUpgrade, true);

      let mismatchWrites: Set<string> | undefined;
      let mismatchClone: DocumentFragment | null = null;
      let mismatchSnap: Record<string, unknown> | undefined;
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
        const pw = host['$pw'];
        host['$pw'] = undefined;
        if (isSSR && !reconnecting && pw?.size) {
          mismatchWrites = pw;
          mismatchSnap = Object.create(null) as Record<string, unknown>;
          const rec = host as unknown as Record<string, unknown>;
          for (const k of pw) mismatchSnap[k] = rec[k];
          const doc = root.ownerDocument;
          if (doc?.implementation?.createHTMLDocument) {
            const probeDoc = doc.implementation.createHTMLDocument('');
            mismatchClone = probeDoc.createDocumentFragment();
            for (let ch = root.firstChild; ch; ch = ch.nextSibling) {
              mismatchClone.appendChild(probeDoc.importNode(ch, true));
            }
          }
        }
      }

      let rootView: AotView;
      if (isSSR) {
        if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
          validateTrustedTemplateBlock(spec.r.h as unknown as TemplateBlockMeta);
          rootView = withIsolatedStructuralQueues(hydrateRoot, host, spec.r, root);
        } else {
          fail(
            typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
              ? `<${host.localName}> encountered SSR DOM, but FEATURE_HYDRATE is disabled in __WEBUI_FEATURES__. Pass createRuntimeDefines(prepared) (or { hydrate: true }) to your bundler.`
              : 'Hydration disabled.',
          );
        }
      } else if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4))
        && !spec.se
        && spec.r.m
      ) {
        rootView = withIsolatedStructuralQueues(() => (spec.r as AotBlockSpec).m(host, void 0, void 0, null));
        staging = rootView.c as DocumentFragment | Element;
      } else if (spec.se && typeof __WEBUI_FEATURES__ !== 'undefined' && !(__WEBUI_FEATURES__ & 64)) {
        fail(
          typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
            ? `<${host.localName}> was compiled as SSR-only (client HTML elided). Pass keepClientTemplates: true (and FEATURE_CLIENT_MOUNT) to mount it on the client, or enable FEATURE_HYDRATE.`
            : 'Client mount unavailable.',
        );
      } else {
        if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
          console.warn(
            `[WebUI] <${host.localName}> was compiled as SSR-only so its client HTML was elided. Pass --keep-client-templates if you instantiate <${host.localName}> imperatively on the client.`,
          );
        }
        rootView = _vw(root, void 0, void 0, 0, 0, 0, noop);
      }
      host['$r'] = rootView;

      if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && mismatchWrites && mismatchClone) {
        const tag = host.localName;
        const writes = mismatchWrites;
        const clone = mismatchClone;
        const snap = mismatchSnap;
        void import('./hydration-mismatch.js').then((m) => {
          m.reportAotHydrationMismatch(tag, writes, host, spec, clone, snap);
        }, () => {});
      }

      host['$h'] = host['$ready'] = true;
      unblockRenderWork(host);

      if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) && isSSR && (liveDelta || preUpgrade || reconnecting)) {
        if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 2)) {
          clearRawCaches(rootView);
        }
        const deferred = host['$dr'];
        applyMap(host, liveDelta, false, deferred);
        applyMap(host, preUpgrade, true, deferred);
      }

      host['$sa']();
      if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) && isSSR) {
        const writes = host['$dr'];
        if (writes || host.$us || boundaryState || !host['$sb']()) host['$gu'] = true;
        if (writes) {
          host['$dr'] = undefined;
          for (const key of writes) markDirtyKey(host, key, 1);
          enqueueRender(host);
        }
        if (host[RENDER_PENDING]) flushRender(host, () => host[RENDER](true, !!writes));
        if (reconnecting) {
          withIsolatedStructuralQueues(runFullPatch, host, rootView, true);
        }
      }
      formOk = true;
    } finally {
      if (fc && formState !== undefined) fc[1](root, host, formState, formOk);
    }

    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4)) && !isSSR && staging) {
      const view = host['$r']!;
      const csr = componentStyleRuntime;
      const meta = spec.hl && csr?.hl ? styleMetaShim(spec) : undefined;
      const hasLinks = !!(meta && csr!.hl!(meta));
      if (hasLinks) view.n = _cn(staging);
      try {
        withIsolatedStructuralQueues(runFullPatch, host, view, false);
      } catch (error) {
        disposeView(host, view, false);
        host['$r'] = null;
        host['$h'] = host['$ready'] = false;
        throw error;
      }
      const linkRes = hasLinks && csr!.il!(
        host,
        meta!,
        staging,
        view,
        () => {
          if (host['$r'] !== view || !host['$h']) return;
          _rc(view, staging!, root);
          view.c = root;
          host['$dm'] = false;
          host['$ready'] = true;
          finishHostHydration(host);
        },
      );
      if (linkRes === true) {
        host['$dm'] = true;
        host['$ready'] = false;
      } else {
        if (typeof linkRes === 'function') linkReconcile = linkRes;
        _rc(view, staging, root);
        view.c = root;
        if (staging.firstChild) host.$b(() => { root.appendChild(staging!); });
        shouldFinish = true;
      }
    } else {
      shouldFinish = true;
    }
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) {
      if (spec.r.lz) lazyAotEngine?.a(host, spec.r.lz);
      lazyAotEngine?.w(host);
    }
  } catch (error) {
    renderWork?.x(host, error);
    if (!host['$h'] && styleGuarded.delete(host)) {
      componentStyleRuntime?.cm?.(null, host);
      finishRenderWork(host, STYLE_WORK);
    }
    if (hydrationActive) { hydrationActive = false; hydrationEnd(); }
    throw error;
  } finally {
    w?.l(host, prev);
  }
  if (hydrationActive) {
    try {
      if (shouldFinish) {
        finishHostHydration(host);
        linkReconcile?.();
      }
    } finally {
      hydrationEnd();
    }
  }
}

function callWithFlag(el: AotElement, flag: number, fn: AuthoredConnect): void {
  el['$lf'] |= flag;
  let cl: void | (() => void), same = 0;
  try { cl = fn.call(el); same = el['$lf'] & flag; } finally { el['$lf'] &= ~flag; }
  if (flag === LifeFlag.Connecting && typeof cl === 'function') same ? (el['$cl'] = cl) : cl();
}

function teardownConnection(el: AotElement, live?: number): void {
  if (live) el['$lf'] &= ~(LifeFlag.Connected | LifeFlag.Connecting);
  try {
    const ac = el['$as'], cl = el['$cl'];
    if (ac) { el['$as'] = undefined; ac.abort(); }
    if (cl) { el['$cl'] = undefined; cl(); }
  } finally {
    if (live && el['$lc']?.[1]) callWithFlag(el, LifeFlag.Disconnecting, el['$lc'][1]);
  }
}

function installLifecycleGate(ctor: CustomElementConstructor): void {
  const base = AotElement.prototype as unknown as Record<string, AuthoredConnect>;
  const leaf = ctor.prototype as Record<string, unknown>;
  const keys = ['connectedCallback', 'disconnectedCallback', 'connectedMoveCallback'] as const;
  let top: (AuthoredConnect | undefined)[] | undefined;
  for (
    let p: Record<string, unknown> | null = leaf;
    p && p !== (base as unknown);
    p = Object.getPrototypeOf(p) as Record<string, unknown> | null
  ) {
    for (let i = 0; i < 3; i++) {
      const k = keys[i];
      if (!hasOwn(p, k)) continue;
      const cur = p[k] as WrappedCb, orig = cur.$o ?? cur;
      (top ??= [])[i] ??= orig;
      if (orig === cur) {
        const flag = 2 << i;
        p[k] = Object.assign(function (this: AotElement): void | (() => void) {
          return this['$lf'] & flag ? orig.call(this) : base[k].call(this);
        }, { $o: orig });
      }
    }
  }
  if (top) leaf.$lc = top;
}

function deliverHydration(this: AotElement): void {
  if (!this.$mp) this.$mp = MountPhase.Mounted;
  if (!this['$ra']()) return;
  const lc = this['$lc'], fn = lc?.[0];
  if (lc && !fn && this['$ce']()) this['$lf'] |= LifeFlag.Connected;
  if (this.$mp === MountPhase.Mounted) {
    this.$mp = MountPhase.HydrationNotified;
    this['hydratedCallback']();
  }
  if (fn && !(this['$lf'] & LifeFlag.Connected) && this['$ce']()) {
    this['$lf'] |= LifeFlag.Connected;
    callWithFlag(this, LifeFlag.Connecting, fn);
  }
}

// ── Authored Interactive Base Class (WebUIElement) ──────────────────

export class WebUIElement extends AotElement {
  declare private $ap: number | undefined;
  declare private $pc: Map<string, unknown> | undefined;

  constructor() {
    super();
    capturePreUpgrade(this, getObservableNames(this.constructor as Function));
  }

  override $destroy(): void {
    if (this.$ap) this.$ap &= ~AuthoredPhase.Live;
    super.$destroy();
  }

  $rc(name: string, oldValue: unknown): void {
    if (this.$ap === undefined) return;
    const changes = this.$pc;
    if ((this.$ap & AuthoredPhase.Live) && this.$ce()) {
      if (changes?.has(name)) {
        oldValue = changes.get(name);
        changes.delete(name);
      }
      try {
        invokePropertyChange(this, name, oldValue);
      } finally {
        if (!this.$pc?.size && !(this.$ap & AuthoredPhase.Flushing)) this.$pc = undefined;
      }
    } else if (!(this.$pc ??= new Map()).has(name)) {
      this.$pc.set(name, oldValue);
    }
  }

  protected override $ra(): boolean {
    if (!this.$ce()) return !this.$pc;
    if (this.$ap === undefined) {
      for (const name of this.$on()) {
        if (typeof (this as unknown as Record<string, unknown>)[`${name}Changed`] !== 'function') continue;
        this.$ap = AuthoredPhase.Live;
        if (hasOwn(this, `_${name}`)) (this.$pc ??= new Map()).set(name, undefined);
      }
    }
    if (this.$ap === undefined) return true;
    this.$ap |= AuthoredPhase.Live;
    if (this.$ap & AuthoredPhase.Flushing) return false;
    if (this.$pc) flushAuthoredChanges(this);
    return !this.$pc;
  }

  override [FLUSH_UPDATES](): void {
    if (this.$pc) {
      this.$nh();
      if (!this.isConnected) return;
    }
    super[FLUSH_UPDATES]();
  }

  protected override $dc(): void {
    if (!this.isConnected && this.$ap) this.$ap &= ~AuthoredPhase.Live;
  }

  protected override $on(): ReadonlySet<string> {
    return getObservableNames(this.constructor as Function);
  }

  protected override $sas(key: string): boolean {
    const attr = attributeNameForProperty(this.constructor as Function, key);
    return !attr || !this.hasAttribute(attr);
  }

  protected override $sa(): void {
    if (this.isConnected) syncAttrProperties(this, this.constructor as Function);
  }

  /** Dispatch a bubbling, composed custom event for parent communication. */
  $emit(name: string, detail?: unknown): boolean {
    return this.dispatchEvent(
      new CustomEvent(name, {
        bubbles: true,
        cancelable: true,
        composed: true,
        detail,
      }),
    );
  }
}

function flushAuthoredChanges(host: WebUIElement): void {
  const changes = host['$pc'];
  if (!changes || !host['$ce']()) return;
  host['$ap'] = AuthoredPhase.Live | AuthoredPhase.Flushing;
  try {
    for (const [name, oldValue] of changes) {
      if (!host['$ce']()) {
        host['$ap'] &= ~AuthoredPhase.Live;
        break;
      }
      changes.delete(name);
      invokePropertyChange(host, name, oldValue);
    }
  } finally {
    host['$ap'] &= ~AuthoredPhase.Flushing;
    if (!host['$pc']?.size) host['$pc'] = undefined;
  }
}

function invokePropertyChange(host: WebUIElement, name: string, oldValue: unknown): void {
  const rec = host as unknown as Record<string, unknown>;
  const backing = `_${name}`;
  const value = hasOwn(rec, backing) ? rec[backing] : rec[name];
  if (Object.is(oldValue, value)) return;
  const cb = rec[`${name}Changed`];
  if (typeof cb === 'function') {
    invokeRenderCallback(host, cb as (o: unknown, n: unknown) => void, oldValue, value);
  }
}

// ── AOT Runtime Startup ─────────────────────────────────────────────

export type StyleInstaller = () => void;
export type ClientRegistrar = () => void;

/** Composable opt-in capabilities for AOT {@link startRuntime}. */
export interface RuntimeOptions {
  /**
   * Compiled AOT client registrar(s) (e.g. `registerAotClient` from
   * `aot/entry.client.mjs`, or individual `register` functions from
   * `aot/components/<tag>.client.mjs`). Invoked before the initial
   * hydration batch begins.
   */
  client?: ClientRegistrar | readonly ClientRegistrar[];
  /**
   * Optional dynamic route loader (`loadRouteAotClient` from `aot/routes.client.mjs`,
   * optionally wrapped with {@link withRouteLoaders}).
   * Automatically loads the initial pathname's AOT route chunk while retaining SSR
   * bootstrap state so `<route path="/">` shells hydrate without deadlock.
   */
  aotRoutes?: (pathname: string) => Promise<boolean | void>;
  /** CSS strategy installer(s): `linkStyles`, `lightLinkStyles`, `inlineStyles`, `moduleStyles`. */
  styles?: StyleInstaller | readonly StyleInstaller[];
  /** Dormant scriptless host installer (`staticHosts` from `@microsoft/webui-framework/static-hosts.js`). */
  staticHosts?: () => void;
  /** `$whenRendered()` render-completion observer (`renderCompletion`). */
  renderCompletion?: () => void;
  /** Custom Trusted Types policy installer (`trustedTypesPolicy('name' | hostPolicy)`). */
  trustedTypes?: () => void;
}

const MISSING_META_REASON =
  typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
    ? 'template metadata is unavailable'
    : DEFERRED_REASON;

/**
 * Start the thin AOT WebUI client runtime.
 *
 * Installs selected capabilities, loads SSR bootstrap state from `#webui-data`
 * (without parsing JSON `TemplateMeta`), activates ready `entry` component
 * definitions synchronously (emitting `webui:entry-hydrated`), and when
 * `aotRoutes` is supplied, activates newly loaded route components together in
 * a single Phase 2 batch before firing `webui:hydration-complete`.
 */
let routeWait = 0;

function activateAotRuntime(phase2?: 1): void {
  const phase1 = !aotRuntimeReady;
  if (!phase1 && !phase2) return;
  if (phase2 && upgradeDefer > 0) { routeWait = -1; return; }
  if (
    (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))
    && isStreamingHydrationMode()
    && typeof document < 'u'
    && document.readyState === 'loading'
    && !wbag()?.__si
  ) {
    const bag = wbag(1)!;
    if (!bag.__sr) {
      const resume = (): void => { if (bag.__sr === resume) { delete bag.__sr; activateAotRuntime(); } };
      bag.__sr = resume;
      document.addEventListener('DOMContentLoaded', resume, { once: true });
    }
    return;
  }
  if (phase1) {
    loadBootstrapData();
    if (typeof window < 'u') window.addEventListener?.('webui:hydration-complete', releaseSSRBootstrapState, { once: true });
  }
  const staticHosts = routeWait ? undefined : pendingStaticHosts;
  if (!routeWait) pendingStaticHosts = undefined;

  // Validate compiled stylesheet requirements (including per-resource strategy bits)
  // before activating any definitions so a missing/mismatched `{ styles }` installer
  // throws without consuming definitions or marking the runtime ready.
  if (typeof document < 'u') {
    if (
      (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__)
      && typeof __WEBUI_FEATURES__ !== 'undefined'
      && !(__WEBUI_FEATURES__ & 64)
    ) {
      for (const [tag, spec] of aotRegistry) {
        if (spec.se && (!spec.th || staticHosts)) {
          fail(
            `<${tag}> was compiled as SSR-only (client HTML elided), but FEATURE_HYDRATE is disabled in __WEBUI_FEATURES__. Enable hydrate (RUNTIME_FEATURE_HYDRATE) in createRuntimeDefines().`,
          );
        }
      }
    }
    for (const [tag, spec] of aotRegistry) {
      requireAotStyleRuntime(tag, !!spec.hl, !!spec.sd, document, !spec.sd && !spec.r.m, !!spec.r.h.h);
      if (spec.hl) componentStyleRuntime?.pt?.(styleMetaShim(spec));
    }
  }

  let deferredStaticBoot: Record<string, unknown> | undefined;
  if (staticHosts) {
    noteStaticHosts();
    const b = wbag(1);
    if (b) {
      b.__th = 1;
      deferredStaticBoot = b.state;
    }
    bindAotStaticHostBridge({
      Base: AotElement,
      define: defineAotConstructor,
      mount: mountHost as (h: HTMLElement, sp: AotComponentSpec, f: boolean, r: boolean) => void,
      prime: (h, sp, boot, force) => {
        const el = h as AotElement;
        el['$s'] = sp;
        if (!sp.sd || el.shadowRoot) installStyles(el, sp, false, el.shadowRoot ?? el, true);
        primeBoot(el, force ? boot : (wbag()?.state ?? deferredStaticBoot), force);
      },
      attrRoot: specRootForAttribute,
      hasPending: hasPendingDefinition,
      setHook: (fn) => { staticHostHook = fn; },
    });
  }

  try {
    runHydrationBatch(() => {
      if (phase1) setAotRuntimeReady(true);
      if (!routeWait) routeCohort = undefined;
      for (const [tag] of pendingDefinitions) {
        const spec = aotRegistry.get(tag);
        if (spec) completeDefinition(tag, spec);
      }
      for (const [tag, set] of waitingSpecHosts) {
        const spec = aotRegistry.get(tag);
        if (spec) flushWaitingHosts(tag, spec);
        else if (!routeWait) for (const h of set) if (!h.$deferredSSR) blockRenderWork(h, MISSING_META_REASON);
      }
      if (!routeWait && (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))) {
        wbag()?.__sh?.();
      }
      if (phase1) {
        flush();
        emitEntryHydrated();
      }
    });
  } catch (error) {
    deferredStaticBoot = undefined;
    throw error;
  }
  if (staticHosts) setTimeout(() => { try { staticHosts(); } finally { deferredStaticBoot = undefined; } }, 0);
}

function invokeCallbacks(cb?: (() => void) | readonly (() => void)[]): void {
  if (cb) for (const f of typeof cb === 'function' ? [cb] : cb) f();
}

/** Map of custom-element tag names to dynamic module loaders (matches `WebUIRouter` `loaders`). */
export type RouteLoaders = Readonly<Record<string, () => Promise<unknown>>>;

/**
 * Compose `loadRouteAotClient` with the app's route component `loaders` for
 * `startRuntime({ aotRoutes })`.
 *
 * At startup (`!aotRuntimeReady`), kicks off `aotRoutes(pathname)` and every
 * loader whose custom-element tag is present in the initial SSR route chain or
 * document in parallel, waiting for all to settle (`Promise.allSettled`) so
 * shell and initial route components hydrate together in a single batch even
 * when `jsClientRouteModules` is preloaded. After startup, delegates straight
 * to `aotRoutes(pathname)` with zero overhead.
 */
export function withRouteLoaders(
  aotRoutes: (pathname: string) => Promise<boolean | void>,
  loaders: RouteLoaders,
): (pathname: string) => Promise<boolean | void> {
  return (pathname: string) => {
    if (aotRuntimeReady) return aotRoutes(pathname);
    const tasks: Promise<unknown>[] = [new Promise((r) => r(aotRoutes(pathname)))];
    if (typeof document < 'u') {
      loadBootstrapData();
      const ch = wbag()?.chain as readonly { component?: string }[] | undefined;
      for (const tag of Object.keys(loaders)) {
        if (
          !(typeof customElements < 'u' && customElements.get(tag))
          && !pendingDefinitions.has(tag)
          && (ch?.some((e) => e.component === tag) || document.querySelector(tag))
        ) {
          tasks.push(new Promise((r) => r(loaders[tag]())));
        }
      }
    }
    return Promise.allSettled(tasks).then((res) =>
      res[0]?.status === 'fulfilled' ? (res[0].value as boolean | void) : false,
    );
  };
}

export function startRuntime(o?: RuntimeOptions): void {
  o?.trustedTypes?.();
  invokeCallbacks(o?.styles);
  o?.renderCompletion?.();
  if (o?.staticHosts) pendingStaticHosts = o.staticHosts;
  installHydrationLifecycle(flush);
  const bag = o?.aotRoutes && takeLease(1);
  if (bag) {
    let t: ReturnType<typeof setTimeout> | 0;
    const done = (end?: 1): void => {
      const f = t;
      t = 0;
      try { if (f) { clearTimeout(f); if (!--routeWait) activateAotRuntime(1); } }
      finally { if (f) hydrationEnd(); if (end) dropStateLease(bag); }
    };
    t = setTimeout(done, 3_000);
    routeWait++;
    void new Promise((r) => r(o.aotRoutes!(location.pathname))).finally(() => done(1));
  }
  invokeCallbacks(o?.client);
  activateAotRuntime();
}
