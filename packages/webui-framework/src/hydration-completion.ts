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
  whenRendered,
} from './render-completion.js';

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
  readonly $mountPhase?: number;
  $hasDeferredWrites?(): boolean;
}

interface HydrationWaiter {
  readonly el: Element;
  readonly ok: (value?: unknown) => void;
  readonly no: (error: unknown) => void;
  cb: (() => unknown) | undefined;
  u?: () => void;
  done?: boolean;
}

const STREAMING_BOUNDARY_ABANDON = Symbol.for('microsoft.webui.boundaryAbandon');
const abandonedStreams = new WeakSet<Element>();
const lazyFailures = new WeakMap<Element, { readonly e: unknown }>();
const tokensBySet = new WeakMap<Set<HydrationWaiter>, { count: number }>();
let waitersByElement: WeakMap<Element, Set<HydrationWaiter>> | undefined;
let activeWaiterCount = 0;
let gcRegistry: FinalizationRegistry<{ count: number }> | undefined;
let hooksInstalled = false;
let methodInstalled = false;

function finalizeHydrationToken(held: { count: number }): void {
  if (held.count > 0) {
    activeWaiterCount -= held.count;
    held.count = 0;
  }
}

function hydrationInvalidState(element: Element, reason: string): DOMException {
  return new DOMException(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}.`
      : `[WebUI] Cannot complete hydration for <${element.localName}>: ${reason}.`,
    'InvalidStateError',
  );
}

function terminalBlockReason(el: HydratableElement): string | undefined {
  if (abandonedStreams.has(el)) return 'streaming boundary was abandoned';
  if (
    '$hydrated' in el &&
    el.isConnected &&
    !el.$hydrated &&
    !el.$deferredSSR &&
    !el.$dm &&
    !el.$meta
  ) {
    return 'template metadata is unavailable';
  }
  return undefined;
}

function isAlreadyHydrated(element: HydratableElement): boolean {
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
  const tag = element.localName;
  if (!tag.includes('-')) return element.isConnected;
  if (!element.isConnected) return false;
  if (isStreamingHydrationMode() && element.hasAttribute(STREAMED_HOST_ATTR)) return false;
  if (customElements.get(tag)) return true;
  return getTemplate(tag)?.th === 1 && !hasPendingTemplateDefinition(tag);
}

function releaseWaiter(
  waiter: HydrationWaiter,
  token: { count: number } | undefined,
  mode: 0 | 1 | 2,
  error?: unknown,
): void {
  if (waiter.done) return;
  waiter.done = true;
  waiter.u?.();
  waiter.u = undefined;
  if (token && token.count > 0) {
    token.count--;
    activeWaiterCount--;
    if (token.count === 0) {
      waitersByElement?.delete(waiter.el);
      gcRegistry?.unregister(token);
    }
  }
  const cb = waiter.cb;
  waiter.cb = undefined;
  if (mode === 2) {
    waiter.no(error);
  } else if (mode === 0) {
    if (cb) waiter.ok(undefined);
  } else if (cb) {
    queueMicrotask(() => {
      try {
        waiter.ok(waiter.el.isConnected ? cb() : undefined);
      } catch (err) {
        waiter.no(err);
      }
    });
  } else {
    queueMicrotask(() => {
      if (waiter.el.isConnected) waiter.ok();
    });
  }
}

function settleElement(element: Element, mode: 0 | 1 | 2, error?: unknown): void {
  const set = waitersByElement?.get(element);
  if (!set) return;
  const token = tokensBySet.get(set);
  for (const waiter of set) releaseWaiter(waiter, token, mode, error);
}

function ensurePrototypeHooks(): void {
  if (hooksInstalled) return;
  hooksInstalled = true;
  installRenderCompletionRuntime();
  if (typeof window < 'u' && typeof window.addEventListener === 'function') {
    window.addEventListener('lazyerror', (event: Event) => {
      const host = event.target;
      if (host instanceof Element) {
        const error = (event as CustomEvent<{ error: unknown }>).detail?.error;
        lazyFailures.set(host, { e: error });
      }
    }, true);
  }
  const proto = TemplateElement.prototype as unknown as Record<string | symbol, unknown>;
  const origNotify = proto.$notifyHydrated as () => void;
  const origMount = proto.$mount as (...args: unknown[]) => void;
  const origConnected = proto.connectedCallback as () => void;
  const origDisconnected = proto.disconnectedCallback as () => void;
  const origDestroy = proto.$destroy as () => void;
  const origAbandon = proto[STREAMING_BOUNDARY_ABANDON] as (() => void) | undefined;

  proto.$notifyHydrated = function (this: HydratableElement): void {
    try {
      origNotify.call(this);
      if (activeWaiterCount && isAlreadyHydrated(this)) settleElement(this, 1);
    } catch (error) {
      if (activeWaiterCount) settleElement(this, 2, error);
      throw error;
    }
  };
  proto.$mount = function (this: HydratableElement, ...args: unknown[]): void {
    try {
      origMount.apply(this, args);
      if (activeWaiterCount && this.$dm) {
        void whenRendered(this).catch((err: unknown) => { settleElement(this, 2, err); });
      }
    } catch (error) {
      if (activeWaiterCount) settleElement(this, 2, error);
      throw error;
    }
  };
  proto.connectedCallback = function (this: HydratableElement): void {
    origConnected.call(this);
    if (activeWaiterCount) {
      const reason = terminalBlockReason(this);
      if (reason) settleElement(this, 2, hydrationInvalidState(this, reason));
    }
  };
  proto.disconnectedCallback = function (this: HydratableElement): void {
    origDisconnected.call(this);
    if (activeWaiterCount && !this.isConnected) settleElement(this, 0);
  };
  proto.$destroy = function (this: HydratableElement): void {
    if (activeWaiterCount) settleElement(this, 0);
    origDestroy.call(this);
  };
  if (origAbandon) {
    proto[STREAMING_BOUNDARY_ABANDON] = function (this: HydratableElement): void {
      origAbandon.call(this);
      abandonedStreams.add(this);
      if (activeWaiterCount) {
        settleElement(this, 2, hydrationInvalidState(this, 'streaming boundary was abandoned'));
      }
    };
  }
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
  ensurePrototypeHooks();
  const el = element as HydratableElement;
  const blocked = terminalBlockReason(el);
  if (blocked) return Promise.reject(hydrationInvalidState(el, blocked));

  const tag = el.localName;
  if (!el.isConnected && (el.$mountPhase || !tag.includes('-'))) {
    return callback ? Promise.resolve(undefined) : new Promise<void>(() => {});
  }

  if (isAlreadyHydrated(el)) {
    return new Promise<Awaited<T> | undefined | void>((ok, no) => {
      queueMicrotask(() => {
        if (!el.isConnected) {
          if (callback) ok(undefined);
          return;
        }
        try {
          ok(callback ? callback() as Awaited<T> : undefined);
        } catch (err) {
          no(err);
        }
      });
    });
  }

  const unupgraded = tag.includes('-') && !customElements.get(tag);
  let unwatchScript: (() => void) | undefined;
  if (unupgraded && typeof window < 'u' && typeof window.addEventListener === 'function') {
    for (
      let cur: Node | null = el;
      cur;
      cur = (cur as Element).assignedSlot ?? cur.parentNode ??
        (cur.nodeType === 11 ? (cur as ShadowRoot).host ?? null : null)
    ) {
      const prior = lazyFailures.get(cur as Element);
      if (prior) return Promise.reject(prior.e);
    }
    const onLazyError = (event: Event): void => {
      const host = event.target;
      if (host instanceof Element && inScope(el, host)) {
        settleElement(el, 2, (event as CustomEvent<{ error: unknown }>).detail?.error);
      }
    };
    window.addEventListener('lazyerror', onLazyError, true);
    unwatchScript = () => { window.removeEventListener('lazyerror', onLazyError, true); };
  }

  let waiter!: HydrationWaiter;
  const promise = new Promise<Awaited<T> | undefined | void>((ok, no) => {
    waiter = {
      el,
      ok: ok as (value?: unknown) => void,
      no,
      cb: callback,
      u: unwatchScript,
    };
  });

  const map = waitersByElement ??= new WeakMap();
  let set = map.get(el);
  let token: { count: number };
  if (!set) {
    set = new Set();
    token = { count: 0 };
    map.set(el, set);
    tokensBySet.set(set, token);
    (gcRegistry ??= new FinalizationRegistry(finalizeHydrationToken)).register(el, token, token);
  } else {
    token = tokensBySet.get(set)!;
  }
  set.add(waiter);
  token.count++;
  activeWaiterCount++;

  if (el.$dm) {
    void whenRendered(el).catch((err: unknown) => { settleElement(el, 2, err); });
  }

  if (unupgraded) {
    const wasConnected = el.isConnected;
    void customElements.whenDefined(tag).then(() => {
      if (waiter.done) return;
      waiter.u?.();
      waiter.u = undefined;
      if (!el.isConnected) {
        if (wasConnected) releaseWaiter(waiter, token, 0);
        return;
      }
      const ctor = customElements.get(tag);
      if (ctor && !(el instanceof ctor)) customElements.upgrade(el);
      const reason = terminalBlockReason(el);
      if (reason) releaseWaiter(waiter, token, 2, hydrationInvalidState(el, reason));
      else if (isAlreadyHydrated(el)) releaseWaiter(waiter, token, 1);
    });
  }

  return promise;
}

/** Install both `$whenRendered()` and `$whenHydrated()` support. */
export function installHydrationCompletionRuntime(): void {
  ensurePrototypeHooks();
  if (!methodInstalled) {
    methodInstalled = true;
    (TemplateElement.prototype as unknown as Record<string, unknown>).$whenHydrated = function <T>(
      this: TemplateElement,
      callback?: () => T,
    ): Promise<Awaited<T> | undefined | void> {
      return whenHydrated(this, callback);
    };
  }
  installRenderCompletionRuntime();
}

export { installHydrationCompletionRuntime as hydrationCompletion };
