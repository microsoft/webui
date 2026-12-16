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
  HYDRATION_INTERACTION_INSTALLED,
  HYDRATION_READY,
  type HydrationBridge,
  type HydrationEvent,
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

type LazyScriptFailure = readonly [error: unknown, rejected?: Promise<void>];
type LazyScriptState = readonly [
  loads: ReadonlyMap<string, Promise<void> | LazyScriptFailure>,
  loaders: ReadonlyMap<string, readonly [readonly string[], unknown]>,
];

interface HydratableElement extends Element {
  readonly $hydrated?: boolean;
  readonly $ready?: boolean;
  readonly $deferredSSR?: boolean;
  readonly $dm?: boolean;
  readonly $meta?: unknown;
  readonly $mountPhase?: number;
  $hasDeferredWrites?(): boolean;
}

interface HydrationWaiter {
  readonly ok: (value?: unknown) => void;
  readonly no: (error: unknown) => void;
  cb: (() => unknown) | undefined;
  /** `0` = pending hydration, `1` = queued for delivery microtask, `2` = settled/cancelled. */
  st: 0 | 1 | 2;
  /** Whether the element was connected when awaiting an undefined custom-element tag. */
  wc?: boolean;
}

interface WaiterToken {
  count: number;
  ref: WeakRef<Element>;
  tag?: string;
}

const elementFailures = new WeakMap<Element, { readonly e: unknown }>();
const interactionFailures = new WeakMap<Element, { readonly e: unknown }>();
const waitersByElement = new WeakMap<Element, readonly [Set<HydrationWaiter>, WaiterToken]>();
const activeWaiterRefs = new Set<WeakRef<Element>>();
const pendingDefinedTags = new Map<string, Set<WeakRef<Element>>>();
const wrappedWorkMap = new WeakMap<RenderObserverLike, RenderObserverLike>();
const gcRegistry = new FinalizationRegistry<WaiterToken>(finalizeHydrationToken);

let activeWaiterCount = 0;
let lazyListenerInstalled = false;
let hooksInstalled = false;
let methodInstalled = false;

/**
 * Inspect `lazy-scripts` state for `tag`:
 * - `LazyScriptFailure` (`[error, terminal]`): script load rejected.
 * - `0`: script load is currently in flight (`loads.get(tag)` holds a pending Promise;
 *   completed loads are removed from `loads` in `lazy-scripts.ts`).
 * - `undefined`: no active or failed load for `tag` (even if registered in `loaders`).
 */
function queryLazyScript(tag: string): LazyScriptFailure | 0 | undefined {
  const state = typeof window < 'u'
    ? (window.__webuiPrefetchLazy as { _ls?: LazyScriptState } | undefined)?._ls
    : undefined;
  const cur = state?.[0].get(tag);
  if (cur === undefined) return undefined;
  return Array.isArray(cur) ? (cur as LazyScriptFailure) : 0;
}

function hydrationInvalidState(element: Element, reason: string): DOMException {
  return new DOMException(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}. Ensure the component template and script are registered and its streaming boundary completes.`
      : `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}.`,
    'InvalidStateError',
  );
}

function failUpgrade(el: Element): void {
  settlePending(el, 2, hydrationInvalidState(el, 'element upgrade did not complete'));
}

function isTerminalBlockReason(reason: string): boolean {
  return reason !== 'hydration is deferred' &&
    reason !== 'the component definition has not loaded' &&
    reason !== 'the component has not upgraded';
}

function cleanupToken(token: WaiterToken): void {
  activeWaiterRefs.delete(token.ref);
  if (token.tag) {
    // Keep the Set entry until onTagDefined() runs so each unresolved tag only
    // attaches a single .then() reaction to customElements.whenDefined(tag).
    pendingDefinedTags.get(token.tag)?.delete(token.ref);
    token.tag = undefined;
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
function isCustomCandidate(el: Element): boolean {
  return el.localName.includes('-') && (!el.namespaceURI || el.namespaceURI === 'http://www.w3.org/1999/xhtml');
}

function findPendingLoadFailure(
  el: Element,
  terminalOnly: boolean,
  stop?: Element,
  respectNestedBoundary = false,
): { readonly e: unknown } | 0 | -1 | undefined {
  const activeBounds = respectNestedBoundary && typeof window < 'u'
    ? (window.__webui as { _ib?: WeakMap<Element, unknown> } | undefined)?._ib
    : undefined;
  let sawManaged = false;
  let sawUndefined = false;
  for (let cur: Node | null = el; cur; cur = nextScopeNode(cur)) {
    if (cur.nodeType === 1) {
      const target = cur as Element;
      if (activeBounds && target !== stop && activeBounds.has(target)) return 0;
      const tag = target.localName;
      if (isCustomCandidate(target) && !customElements.get(tag)) {
        sawUndefined = true;
        const status = queryLazyScript(tag);
        if (status !== undefined) {
          if (status && (!terminalOnly || status[1])) return { e: status[0] };
          sawManaged = true;
        }
      }
      if (!stop && sawUndefined && !sawManaged) {
        const iFail = interactionFailures.get(target);
        if (iFail) return iFail;
      }
    }
    if (cur === stop) break;
  }
  if (sawManaged) return 0;
  return sawUndefined ? -1 : undefined;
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

function onTagDefined(tag: string, defined: boolean): void {
  const refs = pendingDefinedTags.get(tag);
  if (!refs) return;
  pendingDefinedTags.delete(tag);
  const ctor = defined ? customElements.get(tag) : undefined;
  for (const ref of refs) {
    const el = ref.deref() as HydratableElement | undefined;
    if (!el) continue;
    const entry = waitersByElement.get(el);
    if (!entry) continue;
    entry[1].tag = undefined;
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
    if (ctor && !(el instanceof ctor)) {
      try {
        customElements.upgrade(el);
      } catch (error) {
        settlePending(el, 2, error);
        continue;
      }
      if (!(el instanceof ctor)) {
        failUpgrade(el);
        continue;
      }
    }
    const failed = storedOrMissingFailure(el);
    if (failed) settlePending(el, 2, failed.e);
    else if (isAlreadyHydrated(el)) settlePending(el, 1);
  }
}

function watchTagDefinition(tag: string, token: WaiterToken): void {
  token.tag = tag;
  let refs = pendingDefinedTags.get(tag);
  if (!refs) {
    pendingDefinedTags.set(tag, refs = new Set());
    void customElements.whenDefined(tag).then(
      () => { onTagDefined(tag, true); },
      () => { onTagDefined(tag, false); },
    );
  }
  refs.add(token.ref);
}

function storedOrMissingFailure(el: HydratableElement): { readonly e: unknown } | undefined {
  const recorded = elementFailures.get(el);
  if (recorded) return recorded;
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
  const streamed = isStreamingHydrationMode() && element.hasAttribute(STREAMED_HOST_ATTR);
  const tag = element.localName;
  if ('$hydrated' in element) {
    return Boolean(
      (element.$hydrated && element.$ready && !element.$deferredSSR && !element.$dm) ||
      (element.$deferredSSR && !streamed && getTemplate(tag)?.th === 1 && !element.$hasDeferredWrites?.()),
    );
  }
  if (!isCustomCandidate(element)) return true;
  if (streamed) return false;
  const ctor = customElements.get(tag);
  return ctor ? element instanceof ctor : getTemplate(tag)?.th === 1 && !hasPendingTemplateDefinition(tag);
}

function detachWaiter(
  el: Element,
  entry: readonly [Set<HydrationWaiter>, WaiterToken],
  waiter: HydrationWaiter,
): void {
  if (!entry[0].delete(waiter)) return;
  const token = entry[1];
  if (token.count > 0) {
    token.count--;
    activeWaiterCount--;
    if (token.count === 0) {
      waitersByElement.delete(el);
      gcRegistry.unregister(token);
      cleanupToken(token);
    } else {
      syncLazyListener();
    }
  }
}

function deliverWaiter(
  elRef: WeakRef<Element>,
  waiter: HydrationWaiter,
): void {
  if (waiter.st !== 1) return;
  waiter.st = 2;
  const el = elRef.deref();
  const entry = el && waitersByElement.get(el);
  if (el && entry) detachWaiter(el, entry, waiter);
  const cb = waiter.cb;
  waiter.cb = undefined;
  if (!el?.isConnected) {
    if (cb) waiter.ok(undefined);
    return;
  }
  if (cb) {
    try {
      waiter.ok(cb());
    } catch (err) {
      waiter.no(err);
    }
  } else {
    waiter.ok();
  }
}

function releaseWaiter(
  el: Element,
  entry: readonly [Set<HydrationWaiter>, WaiterToken],
  waiter: HydrationWaiter,
  mode: 0 | 1 | 2, // 0 = cancel, 1 = queue delivery, 2 = reject
  error?: unknown,
): void {
  if (waiter.st === 2) return;
  if (mode === 1) {
    if (waiter.st === 1) return;
    waiter.st = 1;
    const elRef = entry[1].ref;
    queueMicrotask(() => { deliverWaiter(elRef, waiter); });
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

function isPostHydration(el: Element): boolean {
  const h = el as HydratableElement;
  return h.$mountPhase === 2 && isAlreadyHydrated(h);
}

function recordFailure(el: Element, error: unknown): void {
  elementFailures.set(el, { e: error });
  settlePending(el, 2, error);
}

function resetElement(el: Element): void {
  elementFailures.delete(el);
  settlePending(el, 0);
}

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
      if (!isPostHydration(el)) recordFailure(el, error);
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
      const post = isPostHydration(el);
      try {
        base[2](el, cb, oldValue, newValue);
      } catch (error) {
        if (!post) recordFailure(el, error);
        throw error;
      }
      if (waitersByElement.has(el) && isAlreadyHydrated(el as HydratableElement)) {
        settlePending(el, 1);
      }
    },
    (el, reason) => {
      base[3](el, reason);
      if (isTerminalBlockReason(reason)) {
        recordFailure(el, hydrationInvalidState(el, reason));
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
  if (event === HYDRATION_INTERACTION_INSTALLED) interactionFailures.delete(el);
  else if (event === HYDRATION_DISCONNECTED) { if (!el.isConnected) resetElement(el); }
  else if (event === HYDRATION_INTERACTION_FAILED) {
    const fail = { e: error };
    interactionFailures.set(el, fail);
    rejectWaitersInScope(el, fail);
  } else if (!event) recordFailure(el, hydrationInvalidState(el, 'streaming boundary was abandoned'));
  else if (waitersByElement.has(el) && isAlreadyHydrated(el as HydratableElement)) settlePending(el, 1);
}

function wrapNoopHost(Base: CustomElementConstructor): CustomElementConstructor {
  const baseConnect = (Base.prototype as { connectedCallback?: () => void }).connectedCallback;
  return class extends Base {
    connectedCallback(): void {
      baseConnect?.call(this);
      if (!isStreamingHydrationMode() || !this.hasAttribute(STREAMED_HOST_ATTR)) {
        onHydrationEvent(this, HYDRATION_READY);
      }
    }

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
): WaiterToken {
  let entry = waitersByElement.get(el);
  if (!entry) {
    const ref = new WeakRef(el);
    const token: WaiterToken = { count: 0, ref };
    entry = [new Set(), token];
    waitersByElement.set(el, entry);
    activeWaiterRefs.add(ref);
    gcRegistry.register(el, token, token);
  }
  entry[0].add(waiter);
  entry[1].count++;
  activeWaiterCount++;
  syncLazyListener();
  return entry[1];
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
  if (!el.isConnected && (el.$mountPhase || !custom)) {
    return callback ? Promise.resolve(undefined) : new Promise<void>(() => {});
  }

  const ready = isAlreadyHydrated(el);
  if (!ready) {
    // Query retained terminal lazy-script or interaction-boundary failures on `el` or ancestors.
    const retained = findPendingLoadFailure(el, true, undefined, true);
    if (retained && typeof retained === 'object') {
      return Promise.reject(retained.e);
    }
  }

  const definedCtor = !ready && custom ? customElements.get(tag) : undefined;
  const unupgraded = !ready && custom && !definedCtor;
  let waiter!: HydrationWaiter;
  const promise = new Promise<Awaited<T> | undefined | void>((ok, no) => {
    waiter = {
      ok: ok as (value?: unknown) => void,
      no,
      cb: callback,
      st: ready ? 1 : 0,
      wc: unupgraded && el.isConnected,
    };
  });
  const token = registerWaiter(el, waiter);
  const elRef = token.ref;
  if (ready) {
    queueMicrotask(() => { deliverWaiter(elRef, waiter); });
  } else if (unupgraded) {
    watchTagDefinition(tag, token);
  } else if (definedCtor && !(el instanceof definedCtor) && el.isConnected) {
    // Registered constructor whose upgrade for this sibling is still in flight
    // during customElements.define(): after upgrade reactions drain, settle native
    // elements or reject if upgrade failed (e.g. throwing ctor or inert document).
    queueMicrotask(() => {
      const target = elRef.deref() as HydratableElement | undefined;
      if (!target) return;
      if (!(target instanceof definedCtor)) {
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
