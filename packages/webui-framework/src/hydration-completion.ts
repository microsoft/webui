// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in component hydration & upgrade completion (`$whenHydrated()` / `whenHydrated()`).
 *
 * Awaits custom-element definition, upgrade, and initial SSR hydration or client
 * mount (including `w-hydrate="lazy"`, `w-render="lazy"`, `w-hydrate="interaction"`,
 * ancestor barriers, `<boundary>` commits, stylesheet-gated client mounts, and
 * pre-mount `createElement` instances) without forcing eager hydration or
 * hanging on terminal lazy-script / template / streaming failures.
 */

import { getTemplate, hasPendingTemplateDefinition } from './template-registry.js';
import { isStreamingHydrationMode, STREAMED_HOST_ATTR } from './streaming-mode.js';
import { TemplateElement } from './template-element.js';
import {
  inScope,
  installRenderCompletionRuntime,
  nextScopeNode,
} from './render-completion.js';
import {
  wrapRenderCompletionOps,
  type RenderCompletionOps,
  type RenderObserverLike,
} from './render-completion-contract.js';
import {
  HYDRATION_DISCONNECTED,
  HYDRATION_INTERACTION_FAILED,
  HYDRATION_READY,
  type HydrationBridge,
  type HydrationEvent,
  type LazyScriptFailureEntry,
} from './hydration-completion-contract.js';

declare const __WEBUI_DEV__: boolean;

declare module './template-element.js' {
  interface TemplateElement {
    /**
     * Await this component's own upgrade and initial hydration or client mount.
     *
     * Unlike `$whenRendered()`, resolves passively once deferred SSR hydration
     * (`w-hydrate="lazy"`, `w-render="lazy"`, `w-hydrate="interaction"`,
     * ancestor barriers, or `<boundary>` commits) or pre-mount connection
     * completes, and rejects on missing templates, failed mount/script loads, or
     * abandoned streaming boundaries without hanging.
     */
    $whenHydrated(): Promise<void>;
    $whenHydrated<T>(callback: () => T): Promise<Awaited<T> | undefined>;
  }
}

interface HydratableElement extends Element {
  readonly $hydrated?: boolean;
  readonly $ready?: boolean;
  readonly $deferredSSR?: boolean;
  readonly $dm?: boolean;
  readonly $meta?: unknown;
  readonly $mp?: number;
  $hw?(): boolean;
}

interface HydrationWaiter {
  readonly ok: (value?: unknown) => void;
  readonly no: (error: unknown) => void;
  cb: (() => unknown) | undefined;
  /** `0` = pending hydration, `1` = queued for delivery microtask, `2` = settled/cancelled. */
  st: 0 | 1 | 2;
  /** Whether the element was connected when awaiting an undefined custom-element tag. */
  wc?: boolean;
  /** `1` if counted in `activeWaiterCount` / `WaiterToken`, `undefined` if fast-path `deliveryCount`. */
  p?: 1;
}

interface WaiterToken {
  count: number;
  ref: WeakRef<Element>;
  reg?: CustomElementRegistry;
  tag?: string;
}

type WaiterEntry = [Set<HydrationWaiter>, WaiterToken?];

interface RecordedFailure {
  readonly e: unknown;
  /** `1` when the failure prevents barrier-deferred descendants from activating. */
  readonly p?: 1;
}

const elementFailures = new WeakMap<Element, RecordedFailure>();
const waitersByElement = new WeakMap<Element, WaiterEntry>();
const seenConnected = new WeakSet<Element>();
const activeWaiterRefs = new Set<WeakRef<Element>>();
const pendingDefinedTags = new WeakMap<CustomElementRegistry, Map<string, Set<WeakRef<Element>>>>();
const wrappedWorkMap = new WeakMap<RenderObserverLike, RenderObserverLike>();
const gcRegistry = new FinalizationRegistry<WaiterToken>(finalizeHydrationToken);

let activeWaiterCount = 0;
let deliveryCount = 0;
let hasFailures = false;
let lazyListenerInstalled = false;
let hooksInstalled = false;
let methodInstalled = false;

const getBridge = (): HydrationBridge | undefined =>
  typeof window < 'u' ? (window.__webui as HydrationBridge | undefined) : undefined;

const queryLazyScript = (tag: string): LazyScriptFailureEntry | 0 | undefined => {
  const cur = getBridge()?._ls?.[0].get(tag);
  return cur === undefined ? undefined : Array.isArray(cur) ? (cur as LazyScriptFailureEntry) : 0;
};

const registryFor = (el: Element): CustomElementRegistry =>
  el.ownerDocument?.defaultView?.customElements ?? customElements;

const isNativeDefined = (el: Element, ctor: CustomElementConstructor): boolean => {
  const matches = typeof Element < 'u' && Element.prototype.matches;
  return el instanceof ctor && (!matches || matches.call(el, ':defined'));
};

const isStreamedHost = (el: Element): boolean =>
  isStreamingHydrationMode() &&
  Element.prototype.hasAttribute.call(el, STREAMED_HOST_ATTR);

const hydrationInvalidState = (element: Element, reason: string): DOMException =>
  new DOMException(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}. Ensure the component template and script are registered and its streaming boundary completes.`
      : `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}.`,
    'InvalidStateError',
  );

const failUpgrade = (el: Element): void =>
  settlePending(el, 2, hydrationInvalidState(el, 'element upgrade did not complete'));

const isTerminalBlockReason = (reason: string): boolean =>
  typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
    ? reason !== 'hydration is deferred' &&
      reason !== 'the component definition has not loaded' &&
      reason !== 'the component has not upgraded'
    : reason !== 'blocked';

function cleanupToken(token: WaiterToken): void {
  activeWaiterRefs.delete(token.ref);
  if (token.tag && token.reg) {
    // Keep the Set entry until onTagDefined() runs so each unresolved tag only
    // attaches a single .then() reaction to reg.whenDefined(tag).
    pendingDefinedTags.get(token.reg)?.get(token.tag)?.delete(token.ref);
    token.tag = token.reg = undefined;
  }
  syncLazyListener();
}

function finalizeHydrationToken(held: WaiterToken): void {
  if (held.count > 0) {
    activeWaiterCount -= held.count;
    held.count = 0;
  }
  cleanupToken(held);
}

function syncLazyListener(): void {
  if (typeof window > 'u' || typeof window.addEventListener !== 'function') return;
  const need = activeWaiterCount > 0;
  if (need === lazyListenerInstalled) return;
  lazyListenerInstalled = need;
  if (need) window.addEventListener('lazyerror', handleLazyError, true);
  else window.removeEventListener('lazyerror', handleLazyError, true);
}

/** Find a retained lazy-script failure affecting `el` or any undefined hyphenated ancestor up to `stop`. */
const isCustomCandidate = (el: Element): boolean =>
  el.localName.includes('-') && (!el.namespaceURI || el.namespaceURI === 'http://www.w3.org/1999/xhtml');

function findPendingLoadFailure(
  el: Element,
  terminalOnly: boolean,
  stop?: Element,
  respectNestedBoundary = false,
): { readonly e: unknown } | 0 | -1 | undefined {
  const bridge = getBridge();
  const activeBounds = respectNestedBoundary ? bridge?._ib : undefined;
  const failedBounds = !stop ? bridge?._if : undefined;
  const loaders = respectNestedBoundary ? bridge?._ls?.[1] : undefined;
  let sawManaged = false;
  let pendingTags: string[] | undefined;
  for (let cur: Node | null = el; cur; cur = nextScopeNode(cur)) {
    if (cur.nodeType === 1) {
      const target = cur as Element;
      if (activeBounds && target !== stop && activeBounds.has(target)) return 0;
      const tag = target.localName;
      if (target !== el && pendingTags?.length) {
        const sidecar = queryLazyScript('lazy:' + tag);
        if (sidecar !== undefined) {
          if (sidecar && (!terminalOnly || sidecar[1])) return { e: sidecar[0] };
          sawManaged = true;
          if (respectNestedBoundary) pendingTags = undefined;
        }
      }
      if (loaders && pendingTags?.length && (target as HydratableElement).$deferredSSR) {
        const packs = getTemplate(tag)?.lp;
        if (packs) {
          if (loaders.has('lazy:' + tag)) {
            pendingTags = undefined;
            sawManaged = true;
          } else {
            for (const region in packs) {
              const body = getTemplate(region);
              const entry = body?.f === region && body.o === tag ? loaders.get(region) : undefined;
              if (entry) pendingTags = pendingTags.filter(t => !entry[0].includes(t));
              if (!pendingTags.length) { sawManaged = true; break; }
            }
          }
        }
      }
      if (isCustomCandidate(target) && !registryFor(target).get(tag)) {
        const status = queryLazyScript(tag);
        if (status !== undefined) {
          if (status && (!terminalOnly || status[1])) return { e: status[0] };
          sawManaged = true;
        } else if (target === el) {
          (pendingTags ??= []).push(tag);
        } else {
          const meta = getTemplate(tag);
          if (meta && meta.th !== 1) (pendingTags ??= []).push(tag);
        }
      }
      if (failedBounds && pendingTags?.length) {
        const iFail = failedBounds.get(target);
        if (iFail) return iFail;
      }
    }
    if (cur === stop) break;
  }
  return pendingTags?.length ? -1 : sawManaged ? 0 : undefined;
}

function rejectWaitersInScope(emitter: Element, interactionError?: { readonly e: unknown }): void {
  const isInteraction = !!interactionError;
  for (const ref of activeWaiterRefs) {
    const el = ref.deref();
    if (!el) {
      activeWaiterRefs.delete(ref);
      continue;
    }
    if (!inScope(el, emitter) || !waitersByElement.has(el)) continue;
    const check = findPendingLoadFailure(el, false, emitter, isInteraction);
    if (typeof check === 'object') settlePending(el, 2, check.e);
    else if (isInteraction && check === -1) settlePending(el, 2, interactionError.e);
  }
}

function handleLazyError(event: Event): void {
  const emitter = (event.composedPath?.()[0] ?? event.target) as EventTarget | null;
  if (emitter instanceof Element) rejectWaitersInScope(emitter);
}

function onTagDefined(reg: CustomElementRegistry, tag: string, defined: boolean): void {
  const byTag = pendingDefinedTags.get(reg);
  const refs = byTag?.get(tag);
  if (!refs) return;
  byTag!.delete(tag);
  const ctor = defined ? reg.get(tag) : undefined;
  for (const ref of refs) {
    const el = ref.deref() as HydratableElement | undefined;
    if (!el) continue;
    const entry = waitersByElement.get(el);
    if (!entry?.[1]) continue;
    entry[1].tag = entry[1].reg = undefined;
    if (!el.isConnected) {
      for (const waiter of entry[0]) {
        if (waiter.st === 0 && (waiter.wc || !defined)) releaseWaiter(el, entry, waiter, 0);
      }
      continue;
    }
    if (!defined) {
      settlePending(el, 1);
      continue;
    }
    if (ctor && !isNativeDefined(el, ctor)) {
      if (!(el instanceof ctor)) {
        try {
          reg.upgrade(el);
        } catch (error) {
          settlePending(el, 2, error);
          continue;
        }
      }
      if (!isNativeDefined(el, ctor)) {
        failUpgrade(el);
        continue;
      }
    }
    const failed = storedOrMissingFailure(el);
    if (failed) settlePending(el, 2, failed.e);
    else if (isAlreadyHydrated(el)) settlePending(el, 1);
  }
}

function watchTagDefinition(reg: CustomElementRegistry, tag: string, token: WaiterToken): void {
  token.reg = reg;
  token.tag = tag;
  let byTag = pendingDefinedTags.get(reg);
  if (!byTag) pendingDefinedTags.set(reg, byTag = new Map());
  let refs = byTag.get(tag);
  if (!refs) {
    byTag.set(tag, refs = new Set());
    void reg.whenDefined(tag).then(
      () => { onTagDefined(reg, tag, true); },
      () => { onTagDefined(reg, tag, false); },
    );
  }
  refs.add(token.ref);
}

function isLazyDescendantOf(el: HydratableElement, anc: Element): boolean {
  const tag = el.localName;
  if (!isCustomCandidate(el) || registryFor(el).get(tag) || queryLazyScript(tag) !== undefined) {
    return false;
  }
  const bridge = getBridge();
  const activeBounds = bridge?._ib;
  if (activeBounds) {
    for (let cur = nextScopeNode(el); cur && cur !== anc; cur = nextScopeNode(cur)) {
      if (activeBounds.has(cur as Element)) return false;
    }
  }
  const loaders = bridge?._ls?.[1];
  if (!loaders) return false;
  const ancTag = anc.localName;
  if (loaders.has('lazy:' + ancTag)) return true;
  const prefix = ancTag + ':';
  for (const [region, entry] of loaders) {
    if (region.startsWith(prefix) && entry[0].includes(tag)) return true;
  }
  return false;
}

function storedOrMissingFailure(el: HydratableElement): { readonly e: unknown } | undefined {
  const recorded = elementFailures.get(el);
  if (recorded) return recorded;
  if (hasFailures && (el.$deferredSSR || (isCustomCandidate(el) && !registryFor(el).get(el.localName)))) {
    for (let cur = nextScopeNode(el); cur; cur = nextScopeNode(cur)) {
      const anc = elementFailures.get(cur as Element);
      if (anc?.p && (el.$deferredSSR || isLazyDescendantOf(el, cur as Element))) return anc;
    }
  }
  if (
    '$hydrated' in el &&
    el.isConnected &&
    !el.$hydrated &&
    !el.$deferredSSR &&
    !el.$dm &&
    !el.$meta &&
    !getTemplate(el.localName)
  ) {
    return { e: hydrationInvalidState(el, 'template metadata is unavailable') };
  }
  return undefined;
}

function isAlreadyHydrated(element: HydratableElement): boolean {
  if (!element.isConnected || elementFailures.has(element)) return false;
  const streamed = isStreamedHost(element);
  const tag = element.localName;
  if ('$hydrated' in element) {
    return Boolean(
      (element.$hydrated && element.$ready && element.$mp === 2 && !element.$deferredSSR && !element.$dm) ||
      (element.$deferredSSR && !streamed && getTemplate(tag)?.th === 1 && !element.$hw?.()),
    );
  }
  if (!isCustomCandidate(element)) return true;
  if (streamed) return false;
  const ctor = registryFor(element).get(tag);
  if (ctor) return isNativeDefined(element, ctor);
  const bridge = getBridge();
  return getTemplate(tag)?.th === 1 && !hasPendingTemplateDefinition(tag) &&
    !(bridge?.__th && !bridge.templateHostExclusions?.has(tag));
}

function detachWaiter(
  el: Element,
  entry: WaiterEntry,
  waiter: HydrationWaiter,
): void {
  if (!entry[0].delete(waiter)) return;
  if (!entry[0].size) waitersByElement.delete(el);
  if (waiter.p) {
    const token = entry[1];
    if (token && token.count > 0) {
      activeWaiterCount--;
      if (!--token.count) {
        entry[1] = undefined;
        gcRegistry.unregister(token);
        cleanupToken(token);
      } else syncLazyListener();
    }
  } else {
    deliveryCount--;
  }
}

function deliverWaiter(
  target: Element | WeakRef<Element>,
  waiter: HydrationWaiter,
): void {
  if (waiter.st !== 1) return;
  waiter.st = 2;
  const el = target instanceof WeakRef ? target.deref() : target;
  const entry = el && waitersByElement.get(el);
  if (el && entry) detachWaiter(el, entry, waiter);
  const cb = waiter.cb;
  waiter.cb = undefined;
  if (!el?.isConnected) {
    if (cb) waiter.ok(undefined);
    return;
  }
  try {
    waiter.ok(cb?.());
  } catch (err) {
    waiter.no(err);
  }
}

function releaseWaiter(
  el: Element,
  entry: WaiterEntry,
  waiter: HydrationWaiter,
  mode: 0 | 1 | 2, // 0 = cancel, 1 = queue delivery, 2 = reject
  error?: unknown,
): void {
  if (waiter.st === 2) return;
  if (mode === 1) {
    if (waiter.st === 1) return;
    waiter.st = 1;
    const target: Element | WeakRef<Element> = entry[1]?.ref ?? el;
    queueMicrotask(() => { deliverWaiter(target, waiter); });
    return;
  }
  waiter.st = 2;
  detachWaiter(el, entry, waiter);
  const cb = waiter.cb;
  waiter.cb = undefined;
  if (mode === 2) waiter.no(error);
  else if (cb) waiter.ok(undefined);
}

function settlePending(el: Element, mode: 0 | 1 | 2, error?: unknown): void {
  const entry = waitersByElement.get(el);
  if (!entry) return;
  for (const waiter of entry[0]) {
    // Rejections and cancellations apply to both pending (st=0) and queued deliveries (st=1);
    // success only transitions pending (st=0) waiters into delivery (st=1).
    if (mode !== 1 || waiter.st === 0) {
      releaseWaiter(el, entry, waiter, mode, error);
    }
  }
}

const isPostHydration = (el: Element): boolean => {
  const h = el as HydratableElement;
  return h.$mp === 2 && isAlreadyHydrated(h);
};

function recordFailure(el: Element, error: unknown, propagate?: boolean): void {
  hasFailures = true;
  elementFailures.set(el, propagate ? { e: error, p: 1 } : { e: error });
  if (activeWaiterCount || deliveryCount) settlePending(el, 2, error);
  if (propagate && activeWaiterCount) {
    for (const ref of activeWaiterRefs) {
      const target = ref.deref() as HydratableElement | undefined;
      if (!target) activeWaiterRefs.delete(ref);
      else if (
        target !== el &&
        inScope(target, el) &&
        (target.$deferredSSR || isLazyDescendantOf(target, el))
      ) {
        settlePending(target, 2, error);
      }
    }
  }
}

const resetElement = (el: Element): void => {
  if (hasFailures) elementFailures.delete(el);
  if (activeWaiterCount || deliveryCount) settlePending(el, 0);
};

const settleIfReady = (el: Element): void => {
  if (activeWaiterCount && waitersByElement.has(el) && isAlreadyHydrated(el as HydratableElement)) {
    settlePending(el, 1);
  }
};

function wrapRenderObserver(base?: RenderObserverLike): RenderObserverLike {
  if (base) {
    const cached = wrappedWorkMap.get(base);
    if (cached) return cached;
  }
  const wrapped: RenderObserverLike = {
    get g() { return !!base?.g; },
    n(el, queued) { return base?.n(el, queued); },
    l(el, prev) { base?.l(el, prev); },
    x(el, error) {
      if (!isPostHydration(el)) {
        const h = el as HydratableElement;
        const propagate = !h.$mp || !h.$hydrated;
        if (propagate || !elementFailures.has(el)) recordFailure(el, error, propagate);
      }
      base?.x(el, error);
    },
    c(el) {
      base?.c(el);
      if (!el.isConnected) resetElement(el);
    },
    m(start, end) { return base?.m(start, end); },
    u(prev) { base?.u(prev); },
  };
  if (base) wrappedWorkMap.set(base, wrapped);
  return wrapped;
}

const idleWork = wrapRenderObserver(undefined);

function wrapOps(base: RenderCompletionOps): RenderCompletionOps {
  return [
    base[0],
    base[1],
    (el, cb, oldValue, newValue) => {
      const preHydrated = (el as HydratableElement).$mp === 2;
      try {
        base[2](el, cb, oldValue, newValue);
      } catch (error) {
        if (!preHydrated) recordFailure(el, error);
        throw error;
      }
      settleIfReady(el);
    },
    (el, reason) => {
      base[3](el, reason);
      if (isTerminalBlockReason(reason)) {
        recordFailure(el, hydrationInvalidState(el, reason), true);
      }
    },
    base[4],
    (el) => {
      resetElement(el);
      base[5](el);
    },
    base[6],
    work => (work ? wrapRenderObserver(work) : idleWork),
  ];
}

function onHydrationEvent(el: Element, event: HydrationEvent, error?: unknown): void {
  if (event === HYDRATION_DISCONNECTED) {
    seenConnected.add(el);
    if (!el.isConnected) resetElement(el);
  } else if (event === HYDRATION_INTERACTION_FAILED) {
    rejectWaitersInScope(el, { e: error });
  } else if (!event) {
    recordFailure(el, hydrationInvalidState(el, 'streaming boundary was abandoned'), true);
  } else if (event === HYDRATION_READY) {
    if (!isStreamedHost(el)) seenConnected.add(el);
    settleIfReady(el);
  }
}

function wrapNoopHost(Base: CustomElementConstructor): CustomElementConstructor {
  return class extends Base {
    disconnectedCallback(): void {
      onHydrationEvent(this, HYDRATION_DISCONNECTED);
    }
  };
}

function ensureHooks(): void {
  if (hooksInstalled) return;
  hooksInstalled = true;
  if (typeof window < 'u') {
    const bridge = (window.__webui ??= {}) as HydrationBridge;
    bridge._hc = onHydrationEvent;
    bridge._hn = wrapNoopHost;
  }
  installRenderCompletionRuntime();
  wrapRenderCompletionOps(wrapOps);
}

function registerWaiter(
  el: Element,
  waiter: HydrationWaiter,
): WaiterToken | undefined {
  let entry = waitersByElement.get(el);
  if (!entry) waitersByElement.set(el, entry = [new Set()]);
  entry[0].add(waiter);
  if (!waiter.p) {
    deliveryCount++;
    return undefined;
  }
  let token = entry[1];
  if (!token) {
    const ref = new WeakRef(el);
    entry[1] = token = { count: 0, ref };
    activeWaiterRefs.add(ref);
    gcRegistry.register(el, token, token);
  }
  token.count++;
  activeWaiterCount++;
  syncLazyListener();
  return token;
}

export function whenHydrated(element: Element): Promise<void>;
export function whenHydrated<T>(
  element: Element,
  callback: () => T,
): Promise<Awaited<T> | undefined>;
export function whenHydrated<T>(
  element: Element,
  callback?: () => T,
): Promise<Awaited<T> | undefined | void>;
export function whenHydrated<T>(
  element: Element,
  callback?: () => T,
): Promise<Awaited<T> | undefined | void> {
  if (callback !== undefined && typeof callback !== 'function') {
    return Promise.reject(new TypeError('Expected a function callback.'));
  }
  ensureHooks();
  const el = element as HydratableElement;

  const failed = storedOrMissingFailure(el);
  if (failed) return Promise.reject(failed.e);

  const tag = el.localName;
  const custom = isCustomCandidate(el);
  if (!el.isConnected && (el.$mp || !custom || seenConnected.has(el))) {
    return callback ? Promise.resolve(undefined) : new Promise<void>(() => {});
  }

  const ready = isAlreadyHydrated(el);
  if (ready) {
    seenConnected.add(el);
  } else {
    // Query retained terminal lazy-script or interaction-boundary failures on `el` or ancestors.
    const retained = findPendingLoadFailure(el, true, undefined, true);
    if (retained && typeof retained === 'object') {
      return Promise.reject(retained.e);
    }
  }

  const reg = custom ? registryFor(el) : undefined;
  const definedCtor = !ready && reg ? reg.get(tag) : undefined;
  const unupgraded = !ready && custom && !definedCtor;
  let waiter!: HydrationWaiter;
  const promise = new Promise<Awaited<T> | undefined | void>((ok, no) => {
    waiter = {
      ok: ok as (value?: unknown) => void,
      no,
      cb: callback,
      st: ready ? 1 : 0,
      wc: unupgraded && el.isConnected,
      p: ready ? undefined : 1,
    };
  });
  const token = registerWaiter(el, waiter);
  if (ready) {
    // Fast path: cancellable until microtask delivery with zero WeakRef/FinalizationRegistry/lazyerror churn.
    queueMicrotask(() => { deliverWaiter(el, waiter); });
  } else if (unupgraded) {
    watchTagDefinition(reg!, tag, token!);
  } else if (definedCtor && !isNativeDefined(el, definedCtor) && el.isConnected) {
    // Registered constructor whose upgrade for this sibling is still in flight
    // during customElements.define(): after upgrade reactions drain, settle native
    // elements or reject if upgrade failed (e.g. throwing ctor or inert document).
    const elRef = token!.ref;
    queueMicrotask(() => {
      const target = elRef.deref() as HydratableElement | undefined;
      if (!target) return;
      if (!isNativeDefined(target, definedCtor)) {
        failUpgrade(target);
      } else if (isAlreadyHydrated(target)) {
        settlePending(target, 1);
      }
    });
  }
  return promise;
}

/** Install both `$whenRendered()` and `$whenHydrated()` support. */
export function installHydrationCompletionRuntime(): void {
  ensureHooks();
  if (!methodInstalled) {
    methodInstalled = true;
    (TemplateElement.prototype as unknown as Record<string, unknown>).$whenHydrated = function <T>(
      this: TemplateElement,
      callback?: () => T,
    ): Promise<Awaited<T> | undefined | void> {
      return whenHydrated(this, callback);
    };
  }
}

export { installHydrationCompletionRuntime as hydrationCompletion };
