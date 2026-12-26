// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Thin AOT custom-element base (`AotElement` & `WebUIElement`), template
 * registry, SSR bootstrap state loader, and `startRuntime` entry point.
 *
 * Completely decoupled from the interpreted `TemplateElement` runtime so
 * AOT-compiled client bundles ship zero JSON `TemplateMeta` interpreter code
 * while preserving full WebUI component semantics and 0 B impact on default builds.
 */

import { kebabCase } from './attribute-name.js';
import {
  attributeNameForProperty,
  getObservableNames,
  syncAttrProperties,
} from './decorators.js';
import { dotWalk } from './element/path.js';
import {
  installedStyleCaps,
  noteStaticHosts,
  queueCatalogStyles,
  styleBags,
  styleCatalogBridge,
} from './element/style-catalog-contract.js';
import type { ComponentStyles } from './element/style-catalog.js';
import { isComponentStyleMarker } from './element/style-markers.js';
import {
  componentStyleRuntime,
  requireComponentStyleRuntime,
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
  MOUNT_WORK,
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
  setKnownTagChecker,
  takePendingParentState,
  WEBUI_SET_STATE_KEY,
} from './element/dom.js';
import { lazyAotEngine, setAotUpgradeDeferHook } from './element/lazy-contract.js';
import { validateTrustedTemplateBlock } from './trusted-types-policy.js';
import type { TemplateBlockMeta } from './template-types.js';
import {
  _rc,
  disposeView,
  hydrateRoot,
  withIsolatedStructuralQueues,
} from './element/diff.js';
import { bindAotStaticHostBridge } from './static-hosts-contract.js';
import { aotVirtualEngine } from './virtual-contract.js';
import type {
  AotComponentSpec,
  AotHost,
  AotListener,
  AotScope,
  AotView,
} from './element/aot-types.js';
import type { PathSpec, TemplateMeta, VirtualScrollToOptions } from './template-types.js';

declare const __WEBUI_DEV__: boolean;
declare const __WEBUI_FEATURES__: number;

// ── AOT Template Registry & SSR Bootstrap State ─────────────────────

import { aotRuntimeReady, pendingDefinitions, setAotRuntimeReady } from './element/registry.js';
const waitingSpecHosts = new Map<string, Set<AotElement>>();

function absorbStaticOwnProps(host: AotElement, sp: AotComponentSpec): void {
  const tr = sp.tr;
  if (!tr || host['$sb']()) return;
  const rec = host as unknown as Record<string, unknown>;
  for (let i = 0; i < tr.length; i++) {
    const k = tr[i];
    if (Object.hasOwn(host, k)) {
      const v = rec[k];
      delete rec[k];
      (host.$ts ??= Object.create(null) as Record<string, unknown>)[k] = v;
      (host['$dr'] ??= new Set()).add(k);
    }
  }
}
let pendingStaticHosts: (() => void) | undefined;
let webuiDataParsed = false;
let activeLeases: Set<() => void> | undefined;
let staticHostHook: ((tag: string, spec: AotComponentSpec) => void) | undefined;

const HYDRATION_COMPLETE_EVENT = 'webui:hydration-complete';
const HYDRATE_ATTR = 'w-hydrate';
const RENDER_ATTR = 'w-render';
const HYDRATE_EAGER = 'eager';
const DEFERRED_REASON = typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
  ? 'hydration is deferred'
  : 'blocked';
const OPEN_SHADOW: ShadowRootInit = { mode: 'open' };
const EMPTY_SET: ReadonlySet<string> = Object.freeze(new Set<string>());
const noopRelease = (): void => {};
const noopPatch = (): void => {};
const MOUNTED = 1;
const HYDRATION_NOTIFIED = 2;
const AUTHORED_LIVE = 1;
const AUTHORED_FLUSHING = 2;

let lazyUpgradeDefer = 0;
let deferredRegistrations: Map<string, AotComponentSpec> | undefined;
if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) {
  setAotUpgradeDeferHook((delta) => {
    lazyUpgradeDefer += delta;
    if (lazyUpgradeDefer <= 0) {
      lazyUpgradeDefer = 0;
      const queued = deferredRegistrations;
      deferredRegistrations = undefined;
      if (queued?.size && aotRuntimeReady) {
        runHydrationBatch(() => {
          for (const [tag, spec] of queued) {
            completeDefinition(tag, spec);
            flushWaitingHosts(tag, spec);
          }
        });
        for (const [tag, spec] of queued) staticHostHook?.(tag, spec);
      }
    }
  });
}

setKnownTagChecker((tag) => aotRegistry.has(tag) || pendingDefinitions.has(tag));
connectAotRegistry(
  (tag, spec) => {
    if (!aotRuntimeReady) return;
    if (spec.hl) componentStyleRuntime?.pt?.(styleMetaShim(spec));
    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) && lazyUpgradeDefer > 0) {
      (deferredRegistrations ??= new Map()).set(tag, spec);
      return;
    }
    runHydrationBatch(() => {
      completeDefinition(tag, spec);
      flushWaitingHosts(tag, spec);
    });
    staticHostHook?.(tag, spec);
  },
  (styles, deferLinks) => {
    registerStyles(styles, deferLinks);
  },
);

export { aotRegistry, registerAotTemplates };

/** Whether `startRuntime()` has completed initial activation. */
export function isAotRuntimeReady(): boolean {
  return aotRuntimeReady;
}

/** Whether `tag` has an authored class queued in `pendingDefinitions`. */
export function hasPendingDefinition(tag: string): boolean {
  return pendingDefinitions.has(tag);
}

/** Merge two hex inventory bitstrings bitwise-OR. */
export function mergeHexBits(current = '', delta = ''): string {
  let merged = '';
  for (let i = 0; delta && (i < current.length || i < delta.length); i++) {
    merged += (+('0x' + (current[i] || 0)) | +('0x' + (delta[i] || 0))).toString(16);
  }
  return delta ? merged : current;
}

function loadBootstrapData(): void {
  if (webuiDataParsed || typeof document > 'u') return;
  const el = document.getElementById('webui-data');
  if (!el && document.readyState === 'loading') return;
  const text = el?.textContent;
  const data = text ? (JSON.parse(text) as NonNullable<Window['__webui']>) : undefined;
  let incomingStyles: ComponentStyles | undefined;
  if (data) {
    const prev = window.__webui;
    if (typeof data.buildId === 'string' && prev?.buildId && prev.buildId !== data.buildId) {
      buildMismatch();
    }
    if (prev) {
      const { staticHosts: psh, styleInventory: psi, componentStyles: ps } = prev;
      const ns = data.componentStyles;
      if (ps && !styleCatalogBridge && !window.__webuiRegisterComponentStyles) {
        if (ns) {
          if (ps.strategy !== ns.strategy) buildMismatch();
          const nr = ns.resources, pr = ps.resources;
          for (const id in pr) {
            if (!Object.hasOwn(nr, id) || ((nr[id] as { css?: unknown }).css === null && (pr[id] as { css?: unknown }).css != null)) nr[id] = pr[id];
          }
          Object.assign(ns.closures, ps.closures);
        } else {
          data.componentStyles = ps;
        }
      }
      if (Array.isArray(psh)) {
        const incomingHosts = data.staticHosts;
        if (Array.isArray(incomingHosts)) {
          for (let i = 0; i < incomingHosts.length; i++) {
            if (!psh.includes(incomingHosts[i])) psh.push(incomingHosts[i]);
          }
        }
        data.staticHosts = psh;
      }
      if (psi) data.styleInventory = mergeHexBits(psi, data.styleInventory);
      Object.assign(prev, data);
    } else {
      window.__webui = data;
    }
    incomingStyles = data.componentStyles;
  }
  el?.remove();
  webuiDataParsed = true;
  if (incomingStyles !== undefined) registerStyles(incomingStyles);
}

function registerStyles(styles: unknown, deferLinks?: boolean): void {
  if (!styles) return;
  if (styleCatalogBridge) {
    const prepared = styleCatalogBridge[3](styles as ComponentStyles);
    if (prepared) {
      if (deferLinks && typeof document < 'u' && document.readyState !== 'complete') {
        const run = (): void => { componentStyleRuntime?.ps?.(prepared); };
        if (typeof window < 'u') window.addEventListener('load', run, { once: true });
      } else {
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
  const state = window.__webui?.state;
  if (!state) return undefined;
  return key === undefined ? state : Object.hasOwn(state, key) ? state[key] : undefined;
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
  if (typeof window > 'u') return noopRelease;
  loadBootstrapData();
  const loading = typeof document < 'u' && document.readyState === 'loading' && !webuiDataParsed;
  const bag = (loading ? (window.__webui ??= {}) : window.__webui) as ({
    state?: Record<string, unknown>;
    chain?: unknown;
    templateHostExclusions?: Set<string>;
    _sl?: number;
    _rb?: () => void;
    _sc?: () => void;
    _ic?: number;
  } | undefined);
  if (!bag || (bag.state === undefined && !loading)) return noopRelease;
  const leases = activeLeases ??= new Set();
  bag._sl = (bag._sl ?? 0) + 1;
  bag._sc ??= () => leases.forEach((fn) => fn());
  const release = (timedOut?: unknown): void => {
    if (!leases.delete(release)) return;
    clearTimeout(timer);
    if (bag._sl && !--bag._sl) {
      delete bag._sl;
      delete bag._sc;
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
        for (const set of [...waitingSpecHosts.values()]) {
          for (const h of set) if (h.$deferredSSR) { untrackWaitingHost(h); if (h.isConnected) resumeStreamingRoot?.(h); }
        }
      }
      if (bag._rb) bag._rb();
      else if (
        timedOut === noopRelease
        && !aotRuntimeReady
        && bag.chain === undefined
        && !bag.templateHostExclusions
        && !bag._ic
      ) {
        delete bag.state;
      }
    }
  };
  leases.add(release);
  const timer = setTimeout(
    release,
    Math.min(timeoutMs > 0 && Number.isFinite(timeoutMs) ? timeoutMs : 15_000, 2_147_483_647),
    noopRelease,
  );
  (timer as { unref?: () => void }).unref?.();
  work?.then(release, release);
  return release;
}

export function releaseSSRBootstrapState(): void {
  if (typeof window > 'u') return;
  const bag = window.__webui as ({
    state?: Record<string, unknown>;
    chain?: unknown;
    templateHostExclusions?: Set<string>;
    _sl?: number;
    _rb?: () => void;
    _sc?: () => void;
  } | undefined);
  if (!bag || bag.chain !== undefined) return;
  if (bag._sl || bag.templateHostExclusions) {
    bag._rb ||= releaseSSRBootstrapState;
    return;
  }
  delete bag._rb;
  bag._sc?.();
  delete bag._sc;
  delete bag._sl;
  if ('state' in bag) delete bag.state;
}

/** Look up a registered compiled AOT component spec by tag name. */
export function getAotTemplate(tagName: string): AotComponentSpec | undefined {
  return aotRegistry.get(tagName);
}

const specAttrsCache = new WeakMap<AotComponentSpec, readonly string[]>();

function specAttributes(spec: AotComponentSpec): readonly string[] | undefined {
  const tr = spec.tr;
  if (!tr?.length) return undefined;
  if (spec.ta) return spec.ta;
  let cached = specAttrsCache.get(spec);
  if (!cached) {
    cached = tr.map((k) => kebabCase(k, 1));
    specAttrsCache.set(spec, cached);
  }
  return cached;
}

function specRootForAttribute(spec: AotComponentSpec, attrName: string): string | undefined {
  const tr = spec.tr;
  if (!tr?.length) return undefined;
  const attrs = specAttributes(spec);
  if (!attrs) return undefined;
  const idx = attrs.indexOf(attrName);
  return idx >= 0 ? tr[idx] : undefined;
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

function completeDefinition(tag: string, spec: AotComponentSpec): void {
  const ctor = pendingDefinitions.get(tag);
  if (!ctor) return;
  pendingDefinitions.delete(tag);
  defineAotConstructor(ctor, tag, spec);
}

function trackWaitingHost(host: AotElement): void {
  const tag = host.localName;
  let set = waitingSpecHosts.get(tag);
  if (!set) waitingSpecHosts.set(tag, set = new Set());
  set.add(host);
}

function untrackWaitingHost(host: AotElement): void {
  const tag = host.localName;
  const set = waitingSpecHosts.get(tag);
  if (!set) return;
  set.delete(host);
  if (!set.size) waitingSpecHosts.delete(tag);
}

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
  if (typeof (instance as AotElement)['$sb'] === 'function' && !(instance as AotElement)['$sb']()) return false;
  if (Object.hasOwn(instance, key)) return true;
  const ctor = instance.constructor;
  let members = authoredMembersCache.get(ctor);
  if (!members) {
    let set: Set<string> | undefined;
    for (
      let proto: object | null = ctor.prototype as object | null;
      proto && proto !== AotElement.prototype && proto !== HTMLElement.prototype;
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
  const shim = styleMetaShim(spec);
  const checkMeta = spec.hl && !shim.h
    ? ({ v: 8, h: '<link>', sd: spec.sd } as TemplateMeta)
    : shim;
  const ssrLight = isSSR && root === host;
  const styles = requireComponentStyleRuntime(host.localName, checkMeta, host.ownerDocument, ssrLight);
  if (!styles) return;
  if (observedStyleRuntime !== styles) {
    observedStyleRuntime = styles;
    styles.og?.(handleStyleGuard);
  }
  void styles.install(
    host.localName,
    root.nodeType === 11 ? (root as ShadowRoot) : styleTargetFor(host),
    host,
    freshShadow,
    shim,
  )?.catch(console.error);
}

// ── Coalesced Disconnect Teardown ───────────────────────────────────

const DESTROY_SYNC_BATCH = 32;
const PENDING_DESTROY_LIMIT = 2000;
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
      if ((el['$dq'] ?? 0) & 1) {
        if (!el.isConnected) {
          el['$dq'] = 0;
          el.$destroy();
          if (!all && ++processed >= DESTROY_SYNC_BATCH) break;
        } else {
          el['$dq']! &= ~1;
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

const deferredByAncestor = new WeakMap<Element, AotElement[]>();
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
    if (parent instanceof AotElement) {
      const sp = aotRegistry.get(parent.localName);
      if (!sp?.th && (parent.$deferredSSR || !parent['$h'])) return parent;
    } else {
      const sp = aotRegistry.get(parent.localName);
      if (
        (sp && !sp.th)
        || pendingDefinitions.has(parent.localName)
      ) return parent;
    }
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
    || (policy === LAZY_HYDRATION_CONTENT_VISIBILITY && host.getAttribute(RENDER_ATTR) === HYDRATE_EAGER)
    || host.getAttribute(HYDRATE_ATTR) === HYDRATE_EAGER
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
  let list = deferredByAncestor.get(ancestor);
  if (!list) deferredByAncestor.set(ancestor, list = []);
  list.push(child);
}

function detachBarrier(child: AotElement): void {
  const ancestor = deferredAncestorOf.get(child);
  if (!ancestor) return;
  deferredAncestorOf.delete(child);
  const list = deferredByAncestor.get(ancestor);
  if (list) {
    const idx = list.indexOf(child);
    if (idx >= 0) list.splice(idx, 1);
    if (!list.length) deferredByAncestor.delete(ancestor);
  }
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

function releaseBarriers(ancestor: AotElement): void {
  const list = deferredByAncestor.get(ancestor);
  if (!list) return;
  deferredByAncestor.delete(ancestor);
  for (let i = 0; i < list.length; i++) {
    const child = list[i];
    if (deferredAncestorOf.get(child) === ancestor) {
      deferredAncestorOf.delete(child);
      barrierQueue.push(child);
    }
  }
  if (drainingBarriers) return;
  drainingBarriers = true;
  let errors: unknown[] | undefined;
  try {
    while (barrierCursor < barrierQueue.length) {
      const child = barrierQueue[barrierCursor]!;
      barrierQueue[barrierCursor++] = undefined;
      if (child.isConnected && !child['$h']) {
        const sp = child['$s'] ?? aotRegistry.get(child.localName);
        if (sp) {
          try {
            mountHost(child, sp, true, false);
          } catch (error) {
            (errors ??= []).push(error);
          }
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
    mode === 2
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
    const pu = (host.$pu ??= (host.$pk = host.isConnected, Object.create(null) as Record<string, unknown>));
    pu[name] = rec[name];
    if (isObs) delete rec[name];
    else definePreUpgrade(host, pu, name);
  }
}

function takePreUpgrade(host: AotElement, mode?: 2): Record<string, unknown> | undefined {
  const pu = host.$pu;
  if (!pu) return undefined;
  const connected = host.$pk;
  host.$pk = undefined;
  host.$pu = undefined;
  const rec = host as unknown as Record<string, unknown>;
  const dr = host['$dr'];
  for (const k in pu) {
    const d = Object.getOwnPropertyDescriptor(rec, k);
    const data = d && 'value' in d;
    if (data && !connected) pu[k] = d.value;
    if (mode === 2) {
      if (d) definePreUpgrade(host, pu, k, 2);
      else if (!dr?.has(k)) rec[k] = pu[k];
    } else {
      delete rec[k];
    }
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
  declare private $dp: string | Set<string> | null | undefined;
  declare [RENDER_PENDING]?: number;
  declare private $dq: number | undefined;
  declare $pu: Record<string, unknown> | undefined;
  declare $pk: boolean | undefined;
  declare private $wc: readonly string[] | null | undefined;
  declare private $lm: LazyHydrationMode | undefined;
  declare private $pw: Set<string> | undefined;
  declare private $gu: boolean | undefined;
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
  }

  get $hydratedFromSSR(): boolean {
    return !!this.$sr || this.$deferredSSR;
  }

  static define(tagName: string): void {
    const ctor = this as CustomElementConstructor;
    const deferring = (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) && lazyUpgradeDefer > 0;
    const spec = aotRuntimeReady && !deferring ? aotRegistry.get(tagName) : undefined;
    if (!spec) {
      pendingDefinitions.set(tagName, ctor);
      if (deferring) {
        const existing = aotRegistry.get(tagName);
        if (existing) (deferredRegistrations ??= new Map()).set(tagName, existing);
      }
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
    if (frame ? frame.k === false : !hasAuthoredMember(this, root) && !(this.$ts && Object.hasOwn(this.$ts, root))) {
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

  connectedCallback(): void {
    const dq = this.$dq;
    if (dq) {
      this.$dq = 0;
      if (dq & 4) this.$sa();
      if ((dq & 3) === 2 && !this.$dp && !(this as unknown as { $pc?: Map<string, unknown> }).$pc) return;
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
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))
      && !this.$mp
      && this.hasAttribute(STREAMED_HOST_ATTR)
      && isStreamingHydrationMode()
    ) {
      takePreUpgrade(this);
      this.$deferredSSR = this.$ready = true;
      if (resumeStreamingRoot?.(this)) return;
      return;
    }
    const spec = this.$s ?? aotRegistry.get(this.localName);
    if (!spec || !aotRuntimeReady) {
      trackWaitingHost(this);
      if (aotRuntimeReady && !spec) {
        blockRenderWork(
          this,
          typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
            ? 'template metadata is unavailable'
            : 'missing',
        );
      }
      return;
    }
    untrackWaitingHost(this);
    this.$s = spec;
    mountHost(this, spec, false, !!this.$mp);
  }

  disconnectedCallback(): void {
    renderWork?.c(this);
    if (this.isConnected) return void (this.$h && (this.$dq = (this.$dq ?? 0) | 2));
    aotVirtualEngine?.onDisconnect?.(this);
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256)))
      && this.$lm
    ) disconnectLazyHydration(this);
    untrackWaitingHost(this);
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) detachBarrier(this);
    const guarded = styleGuarded.has(this);
    if (this.$r || guarded) {
      if (!((this.$dq ?? 0) & 1)) { this.$dq = (this.$dq ?? 0) | 1; pendingDestroy.push(this); }
      const urgent = guarded || observingRender || pendingDestroy.length - destroyCursor > PENDING_DESTROY_LIMIT;
      const prev = destroyQueued;
      if (!prev || (urgent && prev !== 3)) {
        destroyQueued = urgent ? 3 : 1;
        if (prev !== 1) queueMicrotask(drainDestroy);
      }
    }
  }

  connectedMoveCallback(): void {
    renderWork?.c(this);
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64))
      && this.$deferredSSR
    ) recheckDeferredBarrier(this);
  }

  $destroy(): void {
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
      const waitingChildren = deferredByAncestor.get(this);
      if (waitingChildren) {
        deferredByAncestor.delete(this);
        for (let i = 0; i < waitingChildren.length; i++) {
          const ch = waitingChildren[i];
          if (deferredAncestorOf.get(ch) === this) {
            deferredAncestorOf.delete(ch);
            if (ch.isConnected && !ch['$h']) recheckDeferredBarrier(ch);
          }
        }
      }
    }
    if (!this.$r) return;
    disposeView(this, this.$r, false);
    this.$r = this.$dp = null;
    this.$wc = undefined;
    this.$h = false;
  }

  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
    if (Object.is(oldVal, newVal)) return;
    const spec = this.$s ?? aotRegistry.get(this.localName);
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
      const dk = this.$s?.dk;
      if ((dk && dk.includes(path)) || resolveWildcards(this)) {
        const dirty = this.$dp;
        if (!dirty || dirty === path) this.$dp = path;
        else if (typeof dirty === 'string') this.$dp = new Set<string>().add(dirty).add(path);
        else dirty.add(path);
        enqueueRender(this);
      }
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
    if (this.$mp === MOUNTED) this.$nh();
    if (this[RENDER_PENDING]) flushRender(this);
  }

  $flush(): void {
    flush();
  }

  $scrollToIndex(index: number, options?: VirtualScrollToOptions): Promise<boolean> {
    return aotVirtualEngine ? aotVirtualEngine.scrollToIndex(this, index, options) : Promise.resolve(false);
  }

  $scrollToKey(key: string | number, options?: VirtualScrollToOptions): Promise<boolean> {
    return aotVirtualEngine ? aotVirtualEngine.scrollToKey(this, key, options) : Promise.resolve(false);
  }

  $prefetch(path?: string): Promise<void> {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) {
      return lazyAotEngine?.p(this.localName, path) ?? Promise.resolve();
    }
    return Promise.resolve();
  }

  $whenRendered(): Promise<void>;
  $whenRendered<T>(callback: () => T): Promise<Awaited<T> | undefined>;
  $whenRendered<T>(callback?: () => T): Promise<Awaited<T> | undefined | void> {
    const unavailable = this.$deferredSSR
      ? DEFERRED_REASON
      : !this.$h || !this.$r
        ? (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'the component has not mounted' : 'blocked')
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
      withIsolatedStructuralQueues(() => {
        while (this.$dp && this.$r === root && this.$ready && this.isConnected) {
          const dirty = this.$dp;
          this.$dp = null;
          if (typeof dirty === 'string') {
            root.up(this, root, void 0, dirty, rk, full);
          } else {
            const iter = dirty.values();
            let step = iter.next();
            try {
              while (!step.done) {
                if (!this.isConnected) {
                  for (let rem: IteratorResult<string> = step; !rem.done; rem = iter.next()) markDirtyKey(this, rem.value);
                  break;
                }
                root.up(this, root, void 0, step.value, rk, full);
                if (this.$r !== root || !this.$ready) break;
                step = iter.next();
              }
            } catch (error) {
              for (const rem of iter) markDirtyKey(this, rem);
              throw error;
            }
          }
          if (this.$r !== root || !this.$ready || !this.isConnected) break;
          const wc = resolveWildcards(this);
          if (wc) for (let i = 0; i < wc.length; i++) root.up(this, root, void 0, wc[i], rk, full);
        }
      });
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
  protected $ra(): boolean { return true; }
  protected $sb(): boolean { return true; }
  protected $ce(): boolean { return this.$h && this.$r !== null && this.$ready && this.isConnected; }
  protected hydratedCallback(): void {}
  protected $nh(): void { invokeRenderCallback(this, deliverHydration); }
}

if (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256))) {
  (AotElement.prototype as unknown as Record<symbol, unknown>)[LAZY_HYDRATION_ACTIVATE] =
    function (this: AotElement, state?: Record<string, unknown>): void {
      const spec = this['$s'] ?? aotRegistry.get(this.localName);
      if (!spec || this['$h']) return;
      if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))
        && !isStreamedLazyActivation(this as unknown as Parameters<typeof isStreamedLazyActivation>[0])
        && isStreamingHydrationMode()
        && this.hasAttribute(STREAMED_HOST_ATTR)
      ) {
        const mode = this['$lm'] ?? resolveAotLazyHydrationMode(this, spec);
        if (mode) {
          this['$lm'] = mode;
          observeStreamedLazyHydration(
            this as unknown as Parameters<typeof observeStreamedLazyHydration>[0],
            state,
            mode,
          );
          return;
        }
      }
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
      if (!this.$deferredSSR) {
        if (!this.hasAttribute(STREAMED_HOST_ATTR)) return ACTIVATION_ACTIVATED;
        this.$deferredSSR = this['$ready'] = true;
      }
      const spec = this['$s'] ?? aotRegistry.get(this.localName);
      if (!spec) {
        if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) && typeof window < 'u' && (window.__webui as { _sl?: number } | undefined)?._sl) {
          trackWaitingHost(this);
          return ACTIVATION_ANCESTOR_BARRIER;
        }
        blockRenderWork(this, DEFERRED_REASON);
        return ACTIVATION_MISSING_TEMPLATE;
      }
      this['$s'] = spec;
      if (!this['$sb']()) {
        installStyles(this, spec, false, this.shadowRoot ?? this, true);
        if (state && !this['$bp']) {
          seedState(this, state, false);
          this['$bp'] = true;
        }
        return ACTIVATION_STATIC_HOST_OPT_OUT;
      }
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
        const barrier = nearestBarrier(this, bypassAncestor);
        if (barrier) {
          if (state) {
            seedState(this, state, false);
            this['$bp'] = true;
          }
          registerBarrier(this, barrier);
          return ACTIVATION_ANCESTOR_BARRIER;
        }
      }
      if (typeof __WEBUI_FEATURES__ === 'undefined' || ((__WEBUI_FEATURES__ & 64) && (__WEBUI_FEATURES__ & 256))) {
        const mode = this['$lm'] ?? resolveAotLazyHydrationMode(this, spec);
        if (mode) {
          this['$lm'] = mode;
          if (state) {
            seedState(this, state, false);
            this['$bp'] = true;
          }
          observeStreamedLazyHydration(this, state, mode);
          return ACTIVATION_ACTIVATED;
        }
      }
      mountHost(this, spec, true, false, state, true);
      return ACTIVATION_ACTIVATED;
    };
}

function resolveWildcards(host: AotElement): readonly string[] | null {
  if (host['$wc'] !== undefined) return host['$wc'];
  const dk = host['$s']?.dk;
  if (!dk) return (host['$wc'] = null);
  const dg = host['$s']?.dg;
  const obs = host['$on']();
  let list: string[] | undefined;
  let seenGroups: Set<number> | undefined;
  for (let i = 0; i < dk.length; i++) {
    const k = dk[i];
    if (!obs.has(k) && hasAuthoredMember(host, k)) {
      if (dg) {
        const g = dg[i];
        if (seenGroups?.has(g)) continue;
        (seenGroups ??= new Set()).add(g);
      }
      (list ??= []).push(k);
    }
  }
  return (host['$wc'] = list ?? null);
}

function writeTplState(host: AotElement, key: string, value: unknown): boolean {
  const ts = host.$ts ?? (host.$ts = Object.create(null) as Record<string, unknown>);
  const changed = !Object.hasOwn(ts, key) || !Object.is(ts[key], value);
  ts[key] = value;
  if (host.$pr?.delete(key) || changed || host.$deferredSSR) { host[REQUEST_UPDATE](key); return true; }
  return false;
}

function setHostKey(host: AotElement, key: string, value: unknown, own?: boolean): boolean {
  const rec = host as unknown as Record<string, unknown>;
  const isObs = host['$on']().has(key);
  if (isObs && key in host) return (rec[key] = value, true);
  if (isObs || own) { rec[isObs ? `_${key}` : key] = value; host[REQUEST_UPDATE](key); return true; }
  const spec = host['$s'] ?? aotRegistry.get(host.localName);
  const tr = spec?.tr;
  if (tr?.includes(key) && !hasAuthoredMember(host, key)) {
    if (Object.hasOwn(host, key)) delete rec[key];
    writeTplState(host, key, value);
    return true;
  }
  return false;
}

function recheckDeferredBarrier(host: AotElement): void {
  detachBarrier(host);
  const barrier = nearestBarrier(host);
  if (barrier) {
    registerBarrier(host, barrier);
  } else {
    const sp = host['$s'] ?? aotRegistry.get(host.localName);
    if (sp) mountHost(host, sp, true, false);
  }
}

function captureDescendant(host: AotElement, state: Record<string, unknown>, explicit = false): void {
  const spec = host['$s'] ?? aotRegistry.get(host.localName);
  const ds = spec?.ds;
  if (!ds) return;
  const keys = ds === 1 ? Object.keys(state) : ds;
  const skip = explicit ? undefined : host['$dw'];
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    if (!Object.hasOwn(state, key)) continue;
    if (skip?.has(key)) continue;
    (host.$ds ??= {})[key] = state[key];
    if (explicit && host.$deferredSSR) (host['$dw'] ??= new Set()).add(key);
  }
}

function seedState(host: AotElement, state: Record<string, unknown> | undefined, fromParent = false): void {
  if (!state || typeof state !== 'object') return;
  const obs = host['$on'](), spec = host['$s'], tr = spec?.tr, deferred = host['$dr'];
  for (const key of Object.keys(state)) {
    if (deferred?.has(key)) continue;
    const val = state[key];
    if (obs.has(key)) {
      if (fromParent || host['$sas'](key)) (host as unknown as Record<string, unknown>)[`_${key}`] = val;
    } else if (tr?.includes(key) && !hasAuthoredMember(host, key)) {
      if (Object.hasOwn(host, key)) delete (host as unknown as Record<string, unknown>)[key];
      const attr = spec && specAttributes(spec)?.[tr.indexOf(key)];
      if (fromParent || !attr || !host.hasAttribute(attr)) {
        const ts = host.$ts ?? (host.$ts = Object.create(null) as Record<string, unknown>);
        ts[key] = val;
        if (fromParent) host.$pr?.delete(key);
        else if (val && typeof val === 'object') (host.$pr ??= new Set()).add(key);
      }
    } else if (fromParent) {
      (host as unknown as Record<string, unknown>)[key] = val;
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
  for (const k in src) {
    if (skip?.has(k)) continue;
    if (!setHostKey(host, k, src[k], own)) (host as unknown as Record<string, unknown>)[k] = src[k];
    host[REQUEST_UPDATE](k);
  }
}

function markDirtyKey(host: AotElement, path: string): void {
  const dirty = host['$dp'];
  if (!dirty || dirty === path) host['$dp'] = path;
  else if (typeof dirty === 'string') host['$dp'] = new Set<string>().add(dirty).add(path);
  else dirty.add(path);
}

function deferClientTemplate(
  host: AotElement,
  meta: TemplateMeta,
  root: ShadowRoot | HTMLElement,
  staging: DocumentFragment | Element,
  view: AotView,
): boolean {
  const ok = (): boolean => host['$r'] === view && host['$h'];
  let targets = view.t;
  const ls = view.ls;
  if (ls) {
    if (Array.isArray(ls)) {
      let extra: Node[] | undefined;
      for (let i = 0; i < ls.length; i++) {
        const l: AotListener | undefined = ls[i];
        if (l && l.t !== host) (extra ??= []).push(l.t as Node);
      }
      if (extra) targets = [...targets, ...extra];
    } else if (ls.t !== host) {
      targets = [...targets, ls.t as Node];
    }
  }
  return componentStyleRuntime!.il!(
    host,
    meta,
    host.shadowRoot,
    staging,
    targets,
    [
      () => { queueRenderWork(host, MOUNT_WORK); },
      () => { finishRenderWork(host, MOUNT_WORK); },
      (append) => {
        const prev = renderWork?.n(host);
        try {
          host.$b(append);
        } catch (error) {
          renderWork?.x(host, error);
          finishRenderWork(host, MOUNT_WORK);
          throw error;
        } finally {
          renderWork?.l(host, prev);
        }
      },
      (error) => { renderWork?.x(host, error); },
      host['hydratedCallback'] !== AotElement.prototype['hydratedCallback'],
      () => { if (ok()) view.up(host, view, void 0, void 0, false, true); },
      () => {
        if (!ok()) return;
        _rc(view, staging, root);
        view.c = root;
        host['$dm'] = false;
        host['$ready'] = true;
        finishHostHydration(host);
      },
    ],
  );
}

function clearRawCaches(root: AotView): void {
  const stack: AotView[] = [root];
  while (stack.length) {
    const cur = stack.pop()!;
    if (cur.rw) for (let i = 0; i < cur.rw.length; i++) if (cur.rw[i]) cur.rw[i]!.v = undefined;
    for (let i = 0; i < cur.cd.length; i++) {
      const slot = cur.cd[i];
      if (slot && (slot as AotView).up) stack.push(slot as AotView);
    }
    for (let i = 0; i < cur.rp.length; i++) {
      const rep = cur.rp[i];
      if (rep.f === 1) {
        if (rep.vst) stack.push(rep.vst);
        for (let j = 0; j < rep.rs.length; j++) stack.push(rep.rs[j]);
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
  try {
    const shadow = host.shadowRoot, shadowInit = spec.sd;
    const renderShadow = shadow ?? (shadowInit ? host.attachShadow(shadowInit === 1 ? OPEN_SHADOW : shadowInit) : null);
    let root: ShadowRoot | HTMLElement = host, isSSR = false, freshShadow = false;
    const resetRoot = (reconnecting && (!!spec.st || (typeof __WEBUI_FEATURES__ !== 'undefined' && !(__WEBUI_FEATURES__ & 64)))) || !!host['$mr'];
    if (host['$mr']) host['$mr'] = false;

    if (resetRoot) {
      root = renderShadow ?? host;
      const retained = [...root.children].filter(isComponentStyleMarker);
      componentStyleRuntime?.cb?.(root.children);
      root.replaceChildren(...retained);
    } else if (shadow) { root = shadow; isSSR = true; }
    else if (!shadowInit && host.firstChild) isSSR = true;
    else if (renderShadow) { freshShadow = shadow === null; root = renderShadow; }

    if ((isSSR || forceSSR) && !reconnecting) host['$sr'] = true;
    installStyles(host, spec, freshShadow, root, isSSR);

    const isStreamedHost = (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))
      && !!host.hasAttribute?.(STREAMED_HOST_ATTR);
    const allowGlobalSSR = !isStreamedHost && host['$su']();
    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) && isSSR && !reconnecting) {
      if (!forceSSR) {
        const barrier = nearestBarrier(host);
        if (barrier) {
          host.$deferredSSR = true;
          host['$ready'] = true;
          if (!host['$bp']) {
            const boot = boundaryState ?? (allowGlobalSSR ? getSSRState<Record<string, unknown>>() : undefined);
            if (boot) {
              seedState(host, boot, false);
              host['$bp'] = true;
            }
          }
          return registerBarrier(host, barrier);
        }
      }
      if (!fromLazyWake && (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 256))) {
        const lazyMode = resolveAotLazyHydrationMode(host, spec);
        if (lazyMode) {
          host.$deferredSSR = true;
          host['$ready'] = true;
          host['$lm'] = lazyMode;
          if (!host['$bp']) {
            const boot = boundaryState ?? (allowGlobalSSR ? getSSRState<Record<string, unknown>>() : undefined);
            if (boot) {
              seedState(host, boot, false);
              host['$bp'] = true;
            }
          }
          observeLazyHydration(
            host as unknown as Parameters<typeof observeLazyHydration>[0],
            lazyMode,
          );
          return;
        }
      }
    }

    host.$deferredSSR = false;
    host['$lm'] = undefined;
    const primed = host['$bp'];
    host['$bp'] = false;
    const fcHook = isSSR ? (spec.fc ?? host['$fch']()) : undefined;
    const fc = fcHook ? fcHook() : undefined;
    const formState: FormHydrationState | undefined = fc ? fc[0](root, host, !reconnecting) : undefined;
    let formOk = false;
    let deferredHydrationFinish = false;

    hydrationStart();
    hydrationActive = true;
    const preUpgrade = takePreUpgrade(host);
    absorbStaticOwnProps(host, spec);
    const pending = takePendingParentState(host);
    let liveDelta: Record<string, unknown> | undefined;
    let staging: DocumentFragment | Element | null = null;
    try {
      if (!reconnecting) {
        if (!primed) {
          const boot = boundaryState ?? (isSSR ? (allowGlobalSSR ? getSSRState<Record<string, unknown>>() : undefined) : activeBootstrapState);
          if (boot) seedState(host, boot, false);
        }
        host['$dw'] = undefined;
        if (pending?.s) seedState(host, pending.s, true);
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
        validateTrustedTemplateBlock(spec.r.h as unknown as TemplateBlockMeta);
        if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
          rootView = withIsolatedStructuralQueues(() => hydrateRoot(host, spec.r, root));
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
        const mountFn = spec.r.m;
        rootView = withIsolatedStructuralQueues(() => mountFn(host, void 0, void 0, null));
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
        rootView = _vw(root, void 0, void 0, 0, 0, 0, noopPatch);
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

      if (isSSR && (liveDelta || preUpgrade || reconnecting)) {
        if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 2)) {
          clearRawCaches(rootView);
        }
        const deferred = host['$dr'];
        applyMap(host, liveDelta, false, deferred);
        applyMap(host, preUpgrade, true, deferred);
      }

      host['$sa']();
      if (isSSR) {
        const writes = host['$dr'];
        if (writes || host.$us || boundaryState || !host['$sb']()) host['$gu'] = true;
        if (writes) {
          host['$dr'] = undefined;
          for (const key of writes) markDirtyKey(host, key);
          enqueueRender(host);
        }
        if (host[RENDER_PENDING]) flushRender(host, () => host[RENDER](true, !!writes));
        if (reconnecting) {
          withIsolatedStructuralQueues(() => rootView.up(host, rootView, void 0, void 0, true, true));
        }
      }
      formOk = true;
    } finally {
      if (fc && formState !== undefined) fc[1](root, host, formState, formOk);
    }

    if (!isSSR && staging) {
      const view = host['$r']!;
      const meta = styleMetaShim(spec);
      const hasLinks = !!(spec.hl && componentStyleRuntime?.hl?.(meta));
      if (hasLinks) view.n = _cn(staging);
      try {
        withIsolatedStructuralQueues(() => view.up(host, view, void 0, void 0, false, true));
      } catch (error) {
        disposeView(host, view, false);
        host['$r'] = null;
        host['$h'] = host['$ready'] = false;
        throw error;
      }
      if (hasLinks && deferClientTemplate(host, meta, root, staging, view)) {
        host['$dm'] = true;
        host['$ready'] = false;
        deferredHydrationFinish = true;
      } else {
        _rc(view, staging, root);
        view.c = root;
        if (staging.firstChild) host.$b(() => { root.appendChild(staging!); });
      }
    }

    if (!deferredHydrationFinish) shouldFinish = true;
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
      if (shouldFinish) finishHostHydration(host);
    } finally {
      hydrationEnd();
    }
  }
}

function deliverHydration(this: AotElement): void {
  if (!this.$mp) this.$mp = MOUNTED;
  if (!this['$ra']()) return;
  if (this.$mp === MOUNTED) {
    this.$mp = HYDRATION_NOTIFIED;
    this['hydratedCallback']();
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
    if (this.$ap) this.$ap &= ~AUTHORED_LIVE;
    super.$destroy();
  }

  $rc(name: string, oldValue: unknown): void {
    if (this.$ap === undefined) return;
    const changes = this.$pc;
    if ((this.$ap & AUTHORED_LIVE) && this.$ce()) {
      if (changes?.has(name)) {
        oldValue = changes.get(name);
        changes.delete(name);
      }
      try {
        invokePropertyChange(this, name, oldValue);
      } finally {
        if (!this.$pc?.size && !((this.$ap ?? 0) & AUTHORED_FLUSHING)) this.$pc = undefined;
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
        this.$ap = AUTHORED_LIVE;
        if (Object.hasOwn(this, `_${name}`)) {
          (this.$pc ??= new Map()).set(name, undefined);
        }
      }
    }
    if (this.$ap === undefined) return true;
    this.$ap |= AUTHORED_LIVE;
    if (this.$ap & AUTHORED_FLUSHING) return false;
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

  override disconnectedCallback(): void {
    if (!this.isConnected && this.$ap) this.$ap &= ~AUTHORED_LIVE;
    super.disconnectedCallback();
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
  host['$ap'] = AUTHORED_LIVE | AUTHORED_FLUSHING;
  try {
    for (const [name, oldValue] of changes) {
      if (!host['$ce']()) {
        host['$ap'] &= ~AUTHORED_LIVE;
        break;
      }
      changes.delete(name);
      invokePropertyChange(host, name, oldValue);
    }
  } finally {
    host['$ap'] &= ~AUTHORED_FLUSHING;
    if (!host['$pc']?.size) host['$pc'] = undefined;
  }
}

function invokePropertyChange(host: WebUIElement, name: string, oldValue: unknown): void {
  const rec = host as unknown as Record<string, unknown>;
  const backing = `_${name}`;
  const value = Object.hasOwn(rec, backing) ? rec[backing] : rec[name];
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
   * Optional dynamic route loader (`loadRouteAotClient` from `aot/routes.client.mjs`).
   * Automatically loads the initial pathname's AOT route chunk while retaining SSR
   * bootstrap state so `<route path="/">` shells hydrate without deadlock.
   */
  aotRoutes?: (pathname: string) => Promise<boolean | void>;
  /** CSS strategy installer(s): `linkStyles`, `lightLinkStyles`, `inlineStyles`, `moduleStyles`. */
  styles?: StyleInstaller | readonly StyleInstaller[];
  /** Dormant scriptless host installer (`staticHosts` from `@microsoft/webui-framework/aot.js`). */
  staticHosts?: () => void;
  /** `$whenRendered()` render-completion observer (`renderCompletion`). */
  renderCompletion?: () => void;
}

/**
 * Start the thin AOT WebUI client runtime.
 *
 * Installs selected capabilities, loads SSR bootstrap state from `#webui-data`
 * (without parsing JSON `TemplateMeta`), and activates all deferred component
 * definitions in one hydration batch.
 */
function activateAotRuntime(staticHosts?: () => void): void {
  loadBootstrapData();
  installHydrationLifecycle();
  if (typeof window < 'u' && window.addEventListener) {
    window.addEventListener(HYDRATION_COMPLETE_EVENT, releaseSSRBootstrapState, { once: true });
  }
  if (aotRuntimeReady) return;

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
      const shim = styleMetaShim(spec);
      const checkMeta = spec.hl && !shim.h
        ? ({ v: 8, h: '<link>', sd: spec.sd } as TemplateMeta)
        : shim;
      requireComponentStyleRuntime(tag, checkMeta, document, !spec.sd && !spec.r.m);
      if (spec.hl) componentStyleRuntime?.pt?.(shim);
    }
    const bags = styleBags(document);
    for (const b of bags) {
      const def = b?.strategy, cls = b?.closures;
      if (!def || !cls) continue;
      for (const tag of Object.keys(cls)) {
        const spec = aotRegistry.get(tag);
        if (!spec) continue;
        const sd = spec.sd;
        for (const id of cls[tag]) {
          let k = styleCatalogBridge?.[5](id, document);
          if (!k) for (const x of bags) if ((k = x?.resources?.[id]?.kind)) break;
          const i = 'l_sm'.indexOf((k || def)[0]) || (sd ? 1 : 0);
          if (i >= 0 && (i > 2 || sd || spec.r.h.h) && !(installedStyleCaps & (1 << i))) {
            if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
              const [fn, sub] = [['lightLinkStyles', 'light-link'], ['linkStyles', 'link'], ['inlineStyles', 'style'], ['moduleStyles', 'module']][i];
              fail(`Pass { styles } to startRuntime() before mounting styled <${tag}> (import { ${fn} } from '@microsoft/webui-framework/styles/${sub}.js').`);
            }
            fail('Missing.');
          }
        }
      }
    }
  }

  let deferredStaticBoot: Record<string, unknown> | undefined;
  if (staticHosts) {
    noteStaticHosts();
    if (typeof window < 'u') {
      ((window.__webui ??= {}) as { __th?: number }).__th = 1;
      deferredStaticBoot = window.__webui?.state;
    }
    bindAotStaticHostBridge({
      Base: AotElement,
      define: defineAotConstructor,
      mount: (h, sp, f, r) => mountHost(h as AotElement, sp, f, r),
      prime: (h, sp) => {
        const el = h as AotElement;
        el['$s'] = sp;
        absorbStaticOwnProps(el, sp);
        installStyles(el, sp, false, el.shadowRoot ?? el, true);
        if (el['$bp']) return;
        const boot = getSSRState<Record<string, unknown>>() ?? deferredStaticBoot;
        if (boot) {
          seedState(el, boot, false);
          el['$bp'] = true;
        }
      },
      attrRoot: specRootForAttribute,
      hasPending: (tag) => pendingDefinitions.has(tag),
      setHook: (fn) => { staticHostHook = fn; },
    });
  }

  let started = false;
  try {
    started = runHydrationBatch(() => {
      if (aotRuntimeReady) return false;
      setAotRuntimeReady(true);
      for (const [tag, ctor] of [...pendingDefinitions]) {
        const spec = aotRegistry.get(tag);
        if (spec) {
          pendingDefinitions.delete(tag);
          defineAotConstructor(ctor, tag, spec);
        }
      }
      for (const tag of [...waitingSpecHosts.keys()]) {
        const spec = aotRegistry.get(tag);
        if (spec) flushWaitingHosts(tag, spec);
      }
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
        (window.__webui as { __sh?: () => void } | undefined)?.__sh?.();
      }
      return true;
    });
  } finally {
    if (staticHosts) {
      if (started) {
        setTimeout(() => {
          try {
            staticHosts();
          } finally {
            deferredStaticBoot = undefined;
          }
        }, 0);
      } else {
        deferredStaticBoot = undefined;
      }
    }
  }
}

export function startRuntime(options?: RuntimeOptions): void {
  const s = options?.styles;
  if (s) for (const f of typeof s === 'function' ? [s] : s) f();
  options?.renderCompletion?.();
  const c = options?.client;
  if (c) for (const f of typeof c === 'function' ? [c] : c) f();
  if (options?.aotRoutes && typeof window < 'u') {
    const bag = (window.__webui ??= {}) as { _sl?: number; _rb?: () => void };
    bag._sl = (bag._sl || 0) + 1;
    hydrationStart();
    void Promise.resolve(options.aotRoutes(location.pathname)).finally(() => {
      if (bag._sl && !--bag._sl) {
        delete bag._sl;
        if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
          for (const set of [...waitingSpecHosts.values()]) {
            for (const h of set) if (h.$deferredSSR) { untrackWaitingHost(h); if (h.isConnected) resumeStreamingRoot?.(h); }
          }
        }
        bag._rb?.();
      }
      hydrationEnd();
    });
  }
  if (options?.staticHosts) pendingStaticHosts = options.staticHosts;
  if (aotRuntimeReady) return;
  if (
    (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))
    && isStreamingHydrationMode()
    && typeof document < 'u'
    && document.readyState === 'loading'
    && typeof window < 'u'
    && !(window.__webui as { __si?: number } | undefined)?.__si
  ) {
    const bag = (window.__webui ??= {}) as { __sr?: () => void };
    if (!bag.__sr) {
      const resume = (): void => {
        if (bag.__sr !== resume) return;
        delete bag.__sr;
        const sh = pendingStaticHosts;
        pendingStaticHosts = undefined;
        activateAotRuntime(sh);
      };
      bag.__sr = resume;
      document.addEventListener('DOMContentLoaded', resume, { once: true });
    }
    return;
  }
  const sh = pendingStaticHosts;
  pendingStaticHosts = undefined;
  activateAotRuntime(sh);
}
