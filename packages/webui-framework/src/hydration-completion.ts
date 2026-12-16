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
} from './render-completion.js';
import {
  wrapRenderCompletionOps,
  type RenderCompletionOps,
  type RenderObserverLike,
} from './render-completion-contract.js';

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
const waitersByElement = new WeakMap<Element, Set<HydrationWaiter>>();
const tokensBySet = new WeakMap<Set<HydrationWaiter>, WaiterToken>();
const activeWaiterRefs = new Set<WeakRef<Element>>();
const pendingDefinedTags = new Map<string, Set<WeakRef<Element>>>();
const wrappedOpsSet = new WeakSet<RenderCompletionOps>();
const wrappedWorkMap = new WeakMap<RenderObserverLike, RenderObserverLike>();
const gcRegistry = new FinalizationRegistry<WaiterToken>(finalizeHydrationToken);

let activeWaiterCount = 0;
let lazyListenerInstalled = false;
let hooksInstalled = false;
let methodInstalled = false;

function nextScope(node: Node): Node | null {
  return (node as Element).assignedSlot ?? node.parentNode ??
    (node.nodeType === 11 ? (node as ShadowRoot).host ?? null : null);
}

function queryLazyScript(tag: string): LazyScriptFailure | 0 | undefined {
  const state = typeof window < 'u'
    ? (window.__webuiPrefetchLazy as { _ls?: LazyScriptState } | undefined)?._ls
    : undefined;
  if (!state) return undefined;
  const cur = state[0].get(tag);
  if (Array.isArray(cur)) return cur as LazyScriptFailure;
  for (const entry of state[1].values()) {
    if (entry[0].includes(tag)) return 0;
  }
  return undefined;
}

function hydrationInvalidState(element: Element, reason: string): DOMException {
  return new DOMException(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}. Ensure the component template and script are registered and its streaming boundary completes.`
      : `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}.`,
    'InvalidStateError',
  );
}

function isTerminalBlockReason(reason: string): boolean {
  return reason !== 'hydration is deferred' &&
    reason !== 'the component definition has not loaded';
}

function cleanupToken(token: WaiterToken): void {
  activeWaiterRefs.delete(token.ref);
  if (token.tag) {
    const tagRefs = pendingDefinedTags.get(token.tag);
    if (tagRefs?.delete(token.ref) && !tagRefs.size) pendingDefinedTags.delete(token.tag);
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

function findLazyScriptFailure(
  el: Element,
  terminalOnly: boolean,
  stop?: Element,
): { readonly e: unknown } | 0 | undefined {
  let sawManaged = false;
  for (let cur: Node | null = el; cur; cur = nextScope(cur)) {
    if (cur.nodeType === 1) {
      const target = cur as Element;
      const tag = target.localName;
      if (isCustomCandidate(target) && !customElements.get(tag)) {
        const status = queryLazyScript(tag);
        if (Array.isArray(status)) {
          if (!terminalOnly || status[1]) return { e: status[0] };
          sawManaged = true;
        } else if (status === 0) {
          sawManaged = true;
        }
      }
    }
    if (cur === stop) break;
  }
  return sawManaged ? 0 : undefined;
}

function handleLazyError(event: Event): void {
  const emitter = (event.composedPath?.()[0] ?? event.target) as EventTarget | null;
  if (!(emitter instanceof Element)) return;
  const detailError = (event as CustomEvent<{ error: unknown }>).detail?.error;
  for (const ref of activeWaiterRefs) {
    const el = ref.deref();
    if (!el) {
      activeWaiterRefs.delete(ref);
      continue;
    }
    if (!inScope(el, emitter)) continue;
    const set = waitersByElement.get(el);
    if (!set) continue;
    const scriptCheck = findLazyScriptFailure(el, false, emitter);
    // If lazy-scripts manages the element/ancestor tags and none of them failed,
    // this error belongs to a sibling region on the same owner — do not reject `el`.
    if (scriptCheck === 0) continue;
    const err = scriptCheck ? scriptCheck.e : detailError;
    settlePending(el, 2, err);
  }
}

function onTagDefined(tag: string, defined: boolean): void {
  const refs = pendingDefinedTags.get(tag);
  if (!refs) return;
  pendingDefinedTags.delete(tag);
  const ctor = defined ? customElements.get(tag) : undefined;
  for (const ref of refs) {
    const el = ref.deref() as HydratableElement | undefined;
    if (!el) continue;
    const set = waitersByElement.get(el);
    if (!set) continue;
    const token = tokensBySet.get(set)!;
    token.tag = undefined;
    if (!el.isConnected) {
      for (const waiter of set) {
        if (waiter.st === 0 && (waiter.wc || !defined)) releaseWaiter(el, set, token, waiter, 0);
      }
      continue;
    }
    if (!defined) {
      settlePending(el, 1);
      continue;
    }
    if (ctor && !(el instanceof ctor)) customElements.upgrade(el);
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
  if (elementFailures.has(element)) return false;
  if ('$hydrated' in element) {
    if (
      element.$hydrated &&
      element.$ready &&
      !element.$deferredSSR &&
      !element.$dm &&
      element.isConnected
    ) {
      return true;
    }
    if (
      element.isConnected &&
      element.$deferredSSR &&
      getTemplate(element.localName)?.th === 1 &&
      !(isStreamingHydrationMode() && element.hasAttribute(STREAMED_HOST_ATTR)) &&
      !element.$hasDeferredWrites?.()
    ) {
      return true;
    }
    return false;
  }
  if (!isCustomCandidate(element)) return element.isConnected;
  if (!element.isConnected) return false;
  const tag = element.localName;
  if (isStreamingHydrationMode() && element.hasAttribute(STREAMED_HOST_ATTR)) return false;
  if (customElements.get(tag)) return true;
  return getTemplate(tag)?.th === 1 && !hasPendingTemplateDefinition(tag);
}

function detachWaiter(
  el: Element,
  set: Set<HydrationWaiter>,
  token: WaiterToken,
  waiter: HydrationWaiter,
): void {
  if (!set.delete(waiter)) return;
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
  if (el) {
    const set = waitersByElement.get(el);
    if (set) detachWaiter(el, set, tokensBySet.get(set)!, waiter);
  }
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
  set: Set<HydrationWaiter>,
  token: WaiterToken,
  waiter: HydrationWaiter,
  mode: 0 | 1 | 2, // 0 = cancel, 1 = queue delivery, 2 = reject
  error?: unknown,
): void {
  if (waiter.st === 2) return;
  if (mode === 1) {
    if (waiter.st === 1) return;
    waiter.st = 1;
    const elRef = token.ref;
    queueMicrotask(() => { deliverWaiter(elRef, waiter); });
    return;
  }
  waiter.st = 2;
  detachWaiter(el, set, token, waiter);
  const cb = waiter.cb;
  waiter.cb = undefined;
  if (mode === 2) waiter.no(error);
  else if (cb) waiter.ok(undefined);
}

function settlePending(el: Element, mode: 0 | 1 | 2, error?: unknown): void {
  const set = waitersByElement.get(el);
  if (!set) return;
  const token = tokensBySet.get(set)!;
  for (const waiter of set) {
    // Rejections and cancellations apply to both pending (st=0) and queued deliveries (st=1);
    // success only transitions pending (st=0) waiters into delivery (st=1).
    if (mode !== 1 || waiter.st === 0) {
      releaseWaiter(el, set, token, waiter, mode, error);
    }
  }
}

function recordFailure(el: Element, error: unknown): void {
  elementFailures.set(el, { e: error });
  settlePending(el, 2, error);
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
      recordFailure(el, error);
      base?.x(el, error);
    },
    c(el) {
      base?.c(el);
      if (!el.isConnected) {
        elementFailures.delete(el);
        settlePending(el, 0);
      }
    },
    m(start, end) { return base?.m(start, end); },
    u(prev) { base?.u(prev); },
  };
  if (base) wrappedWorkMap.set(base, wrapped);
  return wrapped;
}

const idleWork = wrapRenderObserver(undefined);

function wrapOps(base: RenderCompletionOps): RenderCompletionOps {
  if (wrappedOpsSet.has(base)) return base;
  const wrapped: RenderCompletionOps = [
    base[0],
    base[1],
    (el, cb, oldValue, newValue) => {
      try {
        base[2](el, cb, oldValue, newValue);
      } catch (error) {
        recordFailure(el, error);
        throw error;
      }
      if (!elementFailures.has(el) && isAlreadyHydrated(el as HydratableElement)) {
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
      elementFailures.delete(el);
      settlePending(el, 0);
      base[5](el);
    },
    base[6],
    work => (work ? wrapRenderObserver(work) : idleWork),
  ];
  wrappedOpsSet.add(wrapped);
  return wrapped;
}

function onStreamingHook(el: Element, ok: number): void {
  if (!ok) {
    recordFailure(el, hydrationInvalidState(el, 'streaming boundary was abandoned'));
  } else if (!elementFailures.has(el) && isAlreadyHydrated(el as HydratableElement)) {
    settlePending(el, 1);
  }
}

function ensureHooks(): void {
  if (hooksInstalled) return;
  hooksInstalled = true;
  if (typeof window < 'u') {
    ((window.__webui ??= {}) as { _hc?: typeof onStreamingHook })._hc = onStreamingHook;
  }
  installRenderCompletionRuntime();
  wrapRenderCompletionOps(wrapOps);
}

function registerWaiter(
  el: Element,
  waiter: HydrationWaiter,
): WaiterToken {
  let set = waitersByElement.get(el);
  let token: WaiterToken;
  if (!set) {
    set = new Set();
    const ref = new WeakRef(el);
    token = { count: 0, ref };
    waitersByElement.set(el, set);
    tokensBySet.set(set, token);
    activeWaiterRefs.add(ref);
    gcRegistry.register(el, token, token);
  } else {
    token = tokensBySet.get(set)!;
  }
  set.add(waiter);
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
  if (!el.isConnected && (el.$mountPhase || !custom)) {
    return callback ? Promise.resolve(undefined) : new Promise<void>(() => {});
  }

  // Already-hydrated elements still register a cancellable delivery microtask so
  // `$destroy()` while connected or remove+reinsert before delivery cancels cleanly.
  if (isAlreadyHydrated(el)) {
    let waiter!: HydrationWaiter;
    const promise = new Promise<Awaited<T> | undefined | void>((ok, no) => {
      waiter = { ok: ok as (value?: unknown) => void, no, cb: callback, st: 1 };
    });
    const token = registerWaiter(el, waiter);
    const elRef = token.ref;
    queueMicrotask(() => { deliverWaiter(elRef, waiter); });
    return promise;
  }

  // Query retained terminal lazy-script failures on `el` or any undefined ancestor
  // (covers late standalone `whenHydrated()` calls after a terminal failure and
  // upgraded children blocked behind a failed lazy ancestor).
  const retainedLazy = findLazyScriptFailure(el, true);
  if (retainedLazy) {
    return Promise.reject(retainedLazy.e);
  }

  const unupgraded = custom && !customElements.get(tag);
  let waiter!: HydrationWaiter;
  const promise = new Promise<Awaited<T> | undefined | void>((ok, no) => {
    waiter = {
      ok: ok as (value?: unknown) => void,
      no,
      cb: callback,
      st: 0,
      wc: unupgraded && el.isConnected,
    };
  });
  const token = registerWaiter(el, waiter);
  if (unupgraded) watchTagDefinition(tag, token);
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
