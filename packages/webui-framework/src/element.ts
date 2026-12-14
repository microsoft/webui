// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * WebUIElement — authored interactive Web Component base class.
 *
 * The framework runtime is tiered for Interactive Islands:
 * - `template-element.ts` owns compiled-template hydration, hidden template state,
 *   repeat/conditional updates, and DOM patching.
 * - `WebUIElement` adds authored interactivity: decorators, event handlers,
 *   root events, `w-ref`, and `$emit`.
 *
 * Scriptless components use compiler-owned hosts and never import this authored
 * behavior layer. Templates with DOM or reactive work use TemplateElement;
 * templates with no DOM, reactive, or CSS work use a minimal HTMLElement host.
 */

import { TemplateElement } from './template-element.js';
import { invokeRenderCallback } from './render-completion-contract.js';
import { FLUSH_UPDATES } from './render-scheduler.js';
import {
  disconnectLazyHydration,
  isStreamedLazyActivation,
  isLazyHydrationCoordinatorInstalled,
  LAZY_HYDRATION_ACTIVATE,
  LAZY_HYDRATION_CONTENT_VISIBILITY,
  LAZY_HYDRATION_VIEWPORT,
  observeLazyHydration,
  observeStreamedLazyHydration,
  supportsLazyHydration,
  type LazyHydrationMode,
} from './lazy-hydration-contract.js';
import {
  isStreamingHydrationMode,
  STREAMED_HOST_ATTR,
} from './streaming-mode.js';
import {
  attributeNameForProperty,
  getObservableNames,
  syncAttrProperties,
} from './decorators.js';
import type {
  CompiledEventArg,
  CompiledEventArgs,
  TemplateBlockMeta,
  TemplateMeta,
} from './template.js';
import type {
  ScopeFrame,
  TemplateEventListener,
  TemplateInstance,
} from './element/types.js';

type EventHandler = (...args: unknown[]) => unknown;

interface BoundTemplateEvent extends TemplateEventListener {
  readonly o: WebUIElement;
  readonly m: EventHandler;
  readonly a: CompiledEventArgs;
  readonly s: ScopeFrame | undefined;
}

function resolveEventArg(owner: TemplateElement, arg: CompiledEventArg, event: Event, scope?: ScopeFrame): unknown {
  switch (arg[0]) {
    case 'e': return event;
    case 'p': return owner.$resolveValue(arg[1], scope);
    case 's': return arg[1];
    case 'n': return arg[1];
    case 'b': return !!arg[1];
    case 'z': return null;
  }
}

/**
 * Per-instance escape hatches. `w-render="eager"` disables the complete
 * lazy policy; `w-hydrate="eager"` keeps rendering deferral but wires the
 * SSR component synchronously.
 */
const HYDRATE_ATTR = 'w-hydrate';
const RENDER_ATTR = 'w-render';
const HYDRATE_EAGER = 'eager';
const AUTHORED_LIVE = 1;
const AUTHORED_FLUSHING = 2;

// ── Development build flag ──────────────────────────────────────
// Guard the warning at its call site so production bundlers can remove it.
declare const __WEBUI_DEV__: boolean;
declare const __WEBUI_FEATURES__: number | undefined;

let warnedMissingLazyHydrationEntry = false;

/**
 * Warn once, in development, when a visibility-deferred component falls back
 * to eager hydration because the optional
 * `@microsoft/webui-framework/lazy-hydration.js` entry was never imported.
 * Never warns for a missing `IntersectionObserver` — that fallback is
 * documented, expected behavior on older browsers, not a misconfiguration.
 */
function warnMissingLazyHydrationEntry(tag: string, policy: 1 | 2): void {
  if (warnedMissingLazyHydrationEntry) return;
  warnedMissingLazyHydrationEntry = true;
  const directive = policy === LAZY_HYDRATION_CONTENT_VISIBILITY
    ? 'w-render="lazy"'
    : 'w-hydrate="lazy"';
  console.warn(
    `[WebUI] <${tag}> was compiled with \`${directive}\`, but ` +
    "'@microsoft/webui-framework/lazy-hydration.js' was never imported, " +
    'so it hydrated eagerly instead. Import that optional entry once before ' +
    'your component definitions to enable visibility-deferred hydration.',
  );
}

/**
 * The interactive element base. Authored components extend this to gain event
 * binding (`@click`, root events), decorator-backed state, `w-ref` wiring, and
 * `$emit`. HTML-only components never reach this class.
 */
export class WebUIElement extends TemplateElement {
  private $lm: LazyHydrationMode | undefined;
  // Only LIVE dispatches directly. Pending/flushing effects retain their
  // original old values, and disconnect clears LIVE without discarding them.
  declare private $ap: number | undefined;
  declare private $pc: Map<string, unknown> | undefined;
  declare private $preUpgradeProperties: Map<string, unknown> | undefined;

  constructor() {
    super();
    const names = getObservableNames(this.constructor as Function);
    for (const name of names) {
      if (!Object.hasOwn(this, name)) continue;
      (this.$preUpgradeProperties ??= new Map()).set(
        name, (this as Record<string, unknown>)[name],
      );
      delete (this as Record<string, unknown>)[name];
    }
  }

  override connectedCallback(): void {
    const properties = this.$preUpgradeProperties;
    if (properties) {
      this.$preUpgradeProperties = undefined;
      for (const [name, value] of properties) {
        (this as Record<string, unknown>)[name] = value;
      }
    }
    super.connectedCallback();
  }

  override $destroy(): void {
    if (this.$ap !== undefined) this.$ap &= ~AUTHORED_LIVE;
    super.$destroy();
  }

  $recordPropertyChange(name: string, oldValue: unknown): void {
    if (this.$ap === undefined) return;
    const changes = this.$pc;
    if ((this.$ap & AUTHORED_LIVE) && this.$canRunAuthoredEffects()) {
      if (changes?.has(name)) {
        oldValue = changes.get(name);
        changes.delete(name);
      }
      try {
        invokePropertyChange(this, name, oldValue);
      } finally {
        releasePropertyChanges(this);
      }
    } else {
      const queued = changes ?? (this.$pc = new Map());
      if (!queued.has(name)) queued.set(name, oldValue);
    }
  }

  protected override $reconcileAuthoredState(): boolean {
    if (!this.$canRunAuthoredEffects()) return !this.$pc;
    if (this.$ap === undefined) {
      const names = getObservableNames(this.constructor as Function);
      for (const name of names) {
        if (typeof (this as Record<string, unknown>)[`${name}Changed`] !== 'function') continue;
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
      this.$notifyHydrated();
      // Keep bindings queued until reconnect can deliver the deferred callbacks.
      if (!this.isConnected) return;
    }
    super[FLUSH_UPDATES]();
  }

  protected override $shouldDeferSSRHydration(meta?: TemplateMeta): boolean {
    this.$lm = resolveLazyHydrationMode(this, meta);
    return this.$lm !== undefined;
  }

  protected override $didDeferSSRHydration(): void {
    // A streamed host cannot hydrate until its boundary-local state arrives.
    if (
      (typeof __WEBUI_FEATURES__ !== 'undefined' && !(__WEBUI_FEATURES__ & 8)) ||
      !isStreamingHydrationMode() ||
      !this.hasAttribute(STREAMED_HOST_ATTR)
    ) {
      this.$primeSSRStateForDeferral();
      const mode = this.$lm;
      if (mode !== undefined) observeLazyHydration(this, mode);
    }
  }

  protected override $didDeferStreamedSSRHydration(
    state: Record<string, unknown> | undefined,
  ): void {
    const mode = this.$lm;
    if (mode === undefined) {
      super.$didDeferStreamedSSRHydration(state);
      return;
    }
    observeStreamedLazyHydration(this, state, mode);
  }

  protected override $activateDeferredSSR(
    state?: Record<string, unknown>,
  ): void {
    if (isStreamedLazyActivation(this)) {
      this.$lm = undefined;
      super.$activateDeferredSSRFromBoundary(state);
      return;
    }
    const mode = this.$lm ??
      resolveLazyHydrationMode(this, this.$currentTemplateMetadata());
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) &&
      isStreamingHydrationMode() &&
      this.hasAttribute(STREAMED_HOST_ATTR) &&
      mode !== undefined
    ) {
      this.$lm = mode;
      observeStreamedLazyHydration(this, state, mode);
      return;
    }
    this.$lm = undefined;
    super.$activateDeferredSSR(state);
  }

  [LAZY_HYDRATION_ACTIVATE](
    state: Record<string, unknown> | undefined,
  ): void {
    // Call virtually so an authored override that instruments or extends the
    // protected activation hook retains its existing behavior.
    this.$activateDeferredSSR(state);
  }

  override disconnectedCallback(): void {
    if (this.$ap !== undefined) this.$ap &= ~AUTHORED_LIVE;
    if (this.$lm !== undefined) {
      disconnectLazyHydration(this);
    }
    super.disconnectedCallback();
  }

  protected override $observableNames(): Set<string> {
    return getObservableNames(this.constructor as Function);
  }

  protected override $shouldApplySSRState(key: string): boolean {
    const attribute = attributeNameForProperty(
      this.constructor as Function,
      key,
    );
    return attribute === undefined || !this.hasAttribute(attribute);
  }

  protected override $syncAuthoredAttributes(): void {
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

  /** Wire events + root events + refs (shared by $wire and $hydrate). */
  protected override $finalize(
    instance: TemplateInstance,
    meta: TemplateBlockMeta,
    elements: readonly (Node | undefined)[],
  ): void {
    if (meta.eg || (meta as TemplateMeta).re) {
      wireEvents(this, instance, meta, elements);
    }
    if (meta.rf) wireRefs(this as Record<string, unknown>, instance, meta, elements);
  }

  protected override $usesDefaultFinalizer(): boolean {
    return this.$finalize === interactiveFinalizer;
  }
}

const interactiveFinalizer = WebUIElement.prototype['$finalize'];

function flushAuthoredChanges(host: WebUIElement): void {
  const changes = host['$pc'];
  if (!changes || !host['$canRunAuthoredEffects']()) return;
  host['$ap'] = AUTHORED_LIVE | AUTHORED_FLUSHING;
  try {
    for (const [name, oldValue] of changes) {
      if (!host['$canRunAuthoredEffects']()) {
        host['$ap'] &= ~AUTHORED_LIVE;
        break;
      }
      changes.delete(name);
      invokePropertyChange(host, name, oldValue);
    }
  } finally {
    host['$ap'] &= ~AUTHORED_FLUSHING;
    releasePropertyChanges(host);
  }
}

function invokePropertyChange(host: WebUIElement, name: string, oldValue: unknown): void {
  const rec = host as unknown as Record<string, unknown>;
  const value = rec[name];
  if (Object.is(oldValue, value)) return;
  const callback = rec[`${name}Changed`];
  if (typeof callback === 'function') {
    invokeRenderCallback(host, callback as (old: unknown, next: unknown) => void, oldValue, value);
  }
}

function releasePropertyChanges(host: WebUIElement): void {
  const phase = host['$ap'];
  if (phase !== undefined && host['$pc']?.size === 0 && !(phase & AUTHORED_FLUSHING)) {
    host['$pc'] = undefined;
  }
}

function resolveLazyHydrationMode(
  host: WebUIElement,
  meta?: TemplateMeta,
): LazyHydrationMode | undefined {
  const policy = meta?.wp;
  if (
    policy !== LAZY_HYDRATION_VIEWPORT
    && policy !== LAZY_HYDRATION_CONTENT_VISIBILITY
  ) return undefined;
  if (
    policy === LAZY_HYDRATION_CONTENT_VISIBILITY &&
    host.getAttribute(RENDER_ATTR) === HYDRATE_EAGER
  ) return undefined;
  if (host.getAttribute(HYDRATE_ATTR) === HYDRATE_EAGER) return undefined;
  if (!isLazyHydrationCoordinatorInstalled()) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      warnMissingLazyHydrationEntry(host.tagName, policy);
    }
    return undefined;
  }
  return supportsLazyHydration() ? policy : undefined;
}

function wireEvents(
  host: WebUIElement,
  instance: TemplateInstance,
  meta: TemplateBlockMeta,
  elements: readonly (Node | undefined)[],
): void {
  const groups = meta.eg;
  const rootEvents = (meta as TemplateMeta).re;
  let capacity = rootEvents?.length ?? 0;
  if (groups) {
    for (let i = 0; i < groups.length; i++) capacity += groups[i][1].length;
  }
  if (!capacity) return;
  const listeners = capacity > 1 ? new Array<TemplateEventListener>(capacity) : undefined;
  let count = 0;
  if (groups) {
    for (let i = 0; i < groups.length; i++) {
      const [eventName, bindings] = groups[i];
      for (let j = 0; j < bindings.length; j++) {
        const [handlerName, args, target] = bindings[j];
        const el = elements[target];
        if (el && el.nodeType === 1) {
          const listener = addEvent(host, el, eventName, handlerName, args, instance.scope);
          if (listener) {
            if (listeners) listeners[count++] = listener;
            else instance.listeners = listener;
          }
        }
      }
    }
  }
  // Only composed inner events reach these host listeners.
  if (rootEvents) {
    for (let i = 0; i < rootEvents.length; i++) {
      const listener = addEvent(host, host, rootEvents[i][0], rootEvents[i][1], rootEvents[i][2]);
      if (listener) {
        if (listeners) listeners[count++] = listener;
        else instance.listeners = listener;
      }
    }
  }
  if (listeners && count) {
    listeners.length = count;
    instance.listeners = count === 1 ? listeners[0] : listeners;
  }
}

function addEvent(
  host: WebUIElement,
  target: EventTarget,
  eventName: string,
  handlerName: string,
  args: CompiledEventArgs,
  scope?: ScopeFrame,
): BoundTemplateEvent | undefined {
  const method = (host as unknown as Record<string, unknown>)[handlerName];
  if (typeof method !== 'function') return;
  const listener: BoundTemplateEvent = {
    o: host, target, eventName, m: method as EventHandler, a: args, s: scope,
    handleEvent: handleTemplateEvent,
  };
  target.addEventListener(eventName, listener);
  return listener;
}

function wireRefs(
  owner: Record<string, unknown>,
  instance: TemplateInstance,
  meta: TemplateBlockMeta,
  elements: readonly (Node | undefined)[],
): void {
  const refs = meta.rf;
  if (!refs) return;
  // Component roots retain their DOM; only removable views release refs.
  const removable = !(meta as TemplateMeta).v || !!meta.f;
  let tracked: (string | Node)[] | undefined;
  for (let i = 0; i < refs.length; i++) {
    const [name, target] = refs[i];
    const node = elements[target];
    if (!node || node.nodeType !== 1) continue;
    owner[name] = node;
    if (removable) (tracked ??= []).push(name, node);
  }
  if (tracked) instance.refs = tracked;
}

function handleTemplateEvent(this: BoundTemplateEvent, event: Event): void {
  const { o: owner, m: method, a: args, s: scope } = this;
  switch (args.length) {
    case 0:
      method.call(owner);
      return;
    case 1:
      method.call(owner, resolveEventArg(owner, args[0], event, scope));
      return;
    case 2:
      method.call(
        owner,
        resolveEventArg(owner, args[0], event, scope),
        resolveEventArg(owner, args[1], event, scope),
      );
      return;
    default: {
      const values = new Array<unknown>(args.length);
      for (let i = 0; i < args.length; i++) {
        values[i] = resolveEventArg(owner, args[i], event, scope);
      }
      method.apply(owner, values);
    }
  }
}
