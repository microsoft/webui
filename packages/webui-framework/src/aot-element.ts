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
  queueCatalogStyles,
  styleCatalogBridge,
} from './element/style-catalog-contract.js';
import type { ComponentStyles } from './element/style-catalog.js';
import { isComponentStyleMarker } from './element/style-markers.js';
import {
  componentStyleRuntime,
  hasCatalogStyleWork,
  requireComponentStyleRuntime,
  styleTargetFor,
  type ComponentStyleRuntime,
} from './element/style-runtime.js';
import type { FormHydrationState } from './form-preservation.js';
import { runHydrationBatch } from './hydration-batch.js';
import {
  hydrationEnd,
  hydrationStart,
  installHydrationLifecycle,
} from './lifecycle.js';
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
  peekPendingParentState,
  registerAotTemplates,
  registerTrustedBox,
  setKnownTagChecker,
  takePendingParentState,
  WEBUI_SET_STATE_KEY,
} from './aot-dom.js';
import { _rc, disposeView } from './aot-diff.js';
import type {
  AotComponentSpec,
  AotHost,
  AotScope,
  AotView,
} from './aot-types.js';
import type { PathSpec, TemplateMeta } from './template-types.js';

declare const __WEBUI_DEV__: boolean;

// ── AOT Template Registry & SSR Bootstrap State ─────────────────────

const pendingDefinitions = new Map<string, CustomElementConstructor>();
let aotRuntimeReady = false;
let webuiDataParsed = false;
let activeLeases: Set<() => void> | undefined;
let holdStaticBootstrap = false;
let heldStaticBootstrap: Record<string, unknown> | undefined;

const HYDRATION_COMPLETE_EVENT = 'webui:hydration-complete';
const DEFERRED_REASON = typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
  ? 'waiting for an ancestor component to hydrate'
  : 'blocked';
const OPEN_SHADOW: ShadowRootInit = { mode: 'open' };
const EMPTY_SET: ReadonlySet<string> = Object.freeze(new Set<string>());
const noopRelease = (): void => {};
const noopPatch = (): void => {};
const MOUNTED = 1;
const HYDRATION_NOTIFIED = 2;
const AUTHORED_LIVE = 1;
const AUTHORED_FLUSHING = 2;

setKnownTagChecker((tag) => aotRegistry.has(tag) || pendingDefinitions.has(tag));
connectAotRegistry(
  (tag, spec) => { if (aotRuntimeReady) completeDefinition(tag, spec); },
  (styles) => {
    if (typeof window < 'u') {
      const bag = (window.__webui ??= {});
      if (!bag.componentStyles) bag.componentStyles = styles;
    }
    registerStyles(styles);
  },
);

export { registerAotTemplates };

function loadBootstrapData(): void {
  if (webuiDataParsed || typeof document > 'u') return;
  const el = document.getElementById('webui-data');
  if (!el && document.readyState === 'loading') return;
  const text = el?.textContent;
  let data: Record<string, unknown> | undefined;
  if (text) {
    try {
      data = JSON.parse(text) as Record<string, unknown>;
    } catch {
      // Ignore malformed bootstrap JSON
    }
  }
  if (data) {
    const prev = window.__webui;
    if (typeof data.buildId === 'string' && prev?.buildId && prev.buildId !== data.buildId) {
      buildMismatch();
    }
    const bag = (window.__webui ??= {});
    if (data.state !== undefined && bag.state === undefined) {
      bag.state = data.state as Record<string, unknown>;
    }
    if (typeof data.assetBase === 'string' && bag.assetBase === undefined) {
      bag.assetBase = data.assetBase;
    }
    if (typeof data.buildId === 'string' && bag.buildId === undefined) {
      bag.buildId = data.buildId;
    }
    if (typeof data.nonce === 'string' && bag.nonce === undefined) {
      bag.nonce = data.nonce;
    }
    if (data.componentStyles && !bag.componentStyles) {
      bag.componentStyles = data.componentStyles as ComponentStyles;
      registerStyles(data.componentStyles);
    }
  }
  el?.remove();
  webuiDataParsed = true;
}

function registerStyles(styles: unknown): void {
  if (!styles) return;
  if (styleCatalogBridge) styleCatalogBridge[2](styles as ComponentStyles);
  else queueCatalogStyles(styles);
}

/** Read the SSR bootstrap state (or a single top-level key). */
export function getSSRState<T = unknown>(key?: string): T | undefined {
  if (typeof window > 'u') return undefined;
  loadBootstrapData();
  const state = window.__webui?.state;
  if (!state) return undefined;
  return (key === undefined ? state : Object.hasOwn(state, key) ? state[key] : undefined) as T | undefined;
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

function releaseSSRBootstrapState(): void {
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
  if (holdStaticBootstrap && bag.state) heldStaticBootstrap = bag.state;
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

function applyNoopPending(host: HTMLElement): void {
  const pending = takePendingParentState(host);
  if (!pending) return;
  const target = host as unknown as Record<string, unknown>;
  const { d, s } = pending;
  if (d) for (const k of Object.keys(d)) if (!Object.hasOwn(target, k)) target[k] = d[k];
  if (s) for (const k of Object.keys(s)) if (!(d && Object.hasOwn(d, k)) && !Object.hasOwn(target, k)) target[k] = s[k];
}

class NoopAotHost extends HTMLElement {
  connectedCallback(): void { applyNoopPending(this); }
}

/** Register compiler-owned dormant static hosts for scriptless components (`th === 1`). */
export function defineAotStaticHosts(): void {
  for (const [tag, spec] of aotRegistry) {
    if (!spec.th || customElements.get(tag) || pendingDefinitions.has(tag)) continue;
    const hasWork = Boolean(
      spec.r.h.h
      || spec.dk?.length
      || spec.tr?.length
      || spec.ds
      || spec.sd
      || spec.hl
      || hasCatalogStyleWork(tag),
    );
    if (!hasWork) {
      customElements.define(tag, class extends NoopAotHost {});
      continue;
    }
    holdStaticBootstrap = true;
    class StaticAotHost extends AotElement {
      declare private $st: number | undefined;
      override connectedCallback(): void {
        const sp = this['$s'] ?? aotRegistry.get(this.localName);
        if (sp && !this['$h'] && !this['$mp'] && (this.shadowRoot || (!sp.sd && this.firstChild))) {
          this['$s'] = sp;
          this['$sr'] = true;
          this.$st = 1;
          if (peekPendingParentState(this) || this.$ts || this.$ds) this.$wake(sp);
          return;
        }
        super.connectedCallback();
      }
      override $destroy(): void {
        this.$st = 0;
        super.$destroy();
      }
      override [WEBUI_SET_STATE_KEY](key: string, value: unknown): boolean {
        const applied = super[WEBUI_SET_STATE_KEY](key, value);
        if (applied && this.$st) this.$markWake(key);
        return applied;
      }
      override setState(state: Record<string, unknown>): void {
        if (this.$st) {
          for (const k of Object.keys(state)) (this['$dr'] ??= new Set()).add(k);
        }
        super.setState(state);
        if (this.$st && this.isConnected) {
          const sp = this['$s'] ?? aotRegistry.get(this.localName);
          if (sp) this.$wake(sp);
        }
      }
      override attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
        super.attributeChangedCallback(name, oldVal, newVal);
        if (this.$st && !Object.is(oldVal, newVal)) {
          const sp = this['$s'] ?? aotRegistry.get(this.localName);
          const prop = sp && specRootForAttribute(sp, name);
          if (prop) this.$markWake(prop);
        }
      }
      private $markWake(key: string): void {
        (this['$dr'] ??= new Set()).add(key);
        if (this.isConnected) {
          const sp = this['$s'] ?? aotRegistry.get(this.localName);
          if (sp) this.$wake(sp);
        }
      }
      private $wake(sp: AotComponentSpec): void {
        this.$st = 0;
        mountHost(this, sp, true, false, true);
      }
    }
    defineAotConstructor(StaticAotHost, tag, spec);
  }
}

// ── Authored Member Cache & Ancestor Hydration Barrier ──────────────

const authoredMembersCache = new WeakMap<Function, ReadonlySet<string>>();

function hasAuthoredMember(instance: object, key: string): boolean {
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
  const checkMeta = spec.hl && !shim.h && !shim.b?.length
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
      if (el['$dq']) {
        el['$dq'] = 0;
        if (!el.isConnected) {
          el.$destroy();
          if (!all && ++processed >= DESTROY_SYNC_BATCH) break;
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

function nearestBarrier(start: Element): Element | undefined {
  for (let cur: Element = start; ;) {
    let parent: Element | null = cur.assignedSlot ?? cur.parentElement;
    if (!parent) {
      const root = cur.getRootNode?.();
      parent = root?.nodeType === 11 ? ((root as ShadowRoot).host ?? null) : null;
    }
    if (!parent) return undefined;
    cur = parent;
    if (parent instanceof AotElement) {
      const sp = aotRegistry.get(parent.localName);
      if (!sp?.th && (parent['$df'] || !parent['$h'])) return parent;
    } else {
      const sp = aotRegistry.get(parent.localName);
      if (sp && !sp.th) return parent;
    }
  }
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
    try {
      releaseBarriers(host);
    } catch (error) {
      if (error instanceof AggregateError && errors) errors.push(...error.errors);
      else (errors ??= []).push(error);
    }
  } finally {
    hydrationEnd();
  }
  if (errors) throwHydrationErrors(errors);
}

// ── Pre-upgrade Property Capture ────────────────────────────────────

function capturePreUpgrade(host: AotElement, observables: ReadonlySet<string>): void {
  const rec = host as unknown as Record<string, unknown>;
  let tr: readonly string[] | undefined;
  for (const name of Object.getOwnPropertyNames(host)) {
    const isObs = observables.has(name);
    if (!isObs && !(tr ??= aotRegistry.get(host.localName)?.tr)?.includes(name)) continue;
    const pu = (host.$pu ??= (host.$pk = host.isConnected, Object.create(null) as Record<string, unknown>));
    pu[name] = rec[name];
    delete rec[name];
  }
}

function takePreUpgrade(host: AotElement): Record<string, unknown> | undefined {
  const pu = host.$pu;
  if (!pu) return undefined;
  const connected = host.$pk;
  host.$pk = undefined;
  host.$pu = undefined;
  const rec = host as unknown as Record<string, unknown>;
  for (const k in pu) {
    const d = Object.getOwnPropertyDescriptor(rec, k);
    if (d && 'value' in d && !connected) pu[k] = d.value;
    delete rec[k];
  }
  return pu;
}

// ── AotElement Base Class ───────────────────────────────────────────

export class AotElement extends HTMLElement implements AotHost {
  declare private $r: AotView | null;
  declare private $s: AotComponentSpec | undefined;
  declare private $ready: boolean;
  declare private $h: boolean;
  declare private $df: boolean | undefined;
  declare private $dr: Set<string> | undefined;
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

  static {
    const p = this.prototype;
    p.$r = null;
    p.$ready = p.$h = false;
  }

  get $hydratedFromSSR(): boolean {
    return !!this.$sr || !!this.$df;
  }

  static define(tagName: string): void {
    const ctor = this as CustomElementConstructor;
    const spec = aotRuntimeReady ? aotRegistry.get(tagName) : undefined;
    if (!spec) {
      pendingDefinitions.set(tagName, ctor);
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
    if (dq) { this.$dq = 0; if (dq === 2) return; }
    if (this.$df) {
      renderWork?.c(this);
      this.$ready = true;
      detachBarrier(this);
      const barrier = nearestBarrier(this);
      if (barrier) {
        registerBarrier(this, barrier);
      } else {
        const sp = this.$s ?? aotRegistry.get(this.localName);
        if (sp) mountHost(this, sp, true, false);
      }
      return;
    }
    if (this.$dm) return;
    if (this.$h && this.$r) {
      renderWork?.c(this);
      hydrationStart();
      try {
        this.$ready = true;
        this.$sa();
        this.$nh();
        if (this[RENDER_PENDING]) flushRender(this);
      } finally {
        hydrationEnd();
      }
      return;
    }
    const spec = this.$s ?? aotRegistry.get(this.localName);
    if (!spec) {
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
        console.warn(`[WebUI] AOT template for <${this.localName}> not found. Call registerAotClient() before startRuntime().`);
      }
      return;
    }
    this.$s = spec;
    mountHost(this, spec, false, !!this.$mp);
  }

  disconnectedCallback(): void {
    renderWork?.c(this);
    if (this.isConnected) return void (this.$h && (this.$dq = 2));
    detachBarrier(this);
    const guarded = styleGuarded.has(this);
    if (this.$r || guarded) {
      if (!this.$dq) { this.$dq = 1; pendingDestroy.push(this); }
      const urgent = guarded || observingRender || pendingDestroy.length - destroyCursor > PENDING_DESTROY_LIMIT;
      const prev = destroyQueued;
      if (!prev || (urgent && prev !== 3)) {
        destroyQueued = urgent ? 3 : 1;
        if (prev !== 1) queueMicrotask(drainDestroy);
      }
    }
  }

  connectedMoveCallback(): void { renderWork?.c(this); }

  $destroy(): void {
    this.$dq = 0;
    const hasGuard = styleGuarded.delete(this);
    takePreUpgrade(this);
    destroyRenderWork(this);
    takePendingParentState(this);
    if (this.shadowRoot || hasGuard) componentStyleRuntime?.cm?.(this.shadowRoot, hasGuard ? this : undefined);
    this.$ready = this.$us = this.$df = this.$dm = false;
    this.$dr = undefined;
    detachBarrier(this);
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
    captureDescendant(this, state);
    for (const key of Object.keys(state)) setHostKey(this, key, state[key]);
    this[FLUSH_UPDATES]();
  }

  [REQUEST_UPDATE](path?: string): void {
    if (this.$df) {
      if (path) {
        blockRenderWork(this, DEFERRED_REASON);
        (this.$dr ??= new Set()).add(pathRoot(path));
      }
      return;
    }
    if (!this.$ready || !this.$r) return;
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

  $whenRendered(): Promise<void>;
  $whenRendered<T>(callback: () => T): Promise<Awaited<T> | undefined>;
  $whenRendered<T>(callback?: () => T): Promise<Awaited<T> | undefined | void> {
    const unavailable = this.$df
      ? DEFERRED_REASON
      : !this.$h || !this.$r
        ? (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'the component has not mounted' : 'blocked')
        : undefined;
    return requestWhenRendered(this, unavailable, callback);
  }

  [RENDER](requireKnown = false): void {
    if (!this[RENDER_PENDING]) return;
    if (!this.$ready || !this.$r) { this.$dp = null; finishRender(this); return; }
    const prevRelaxed = this.$x;
    this.$x = true;
    try {
      while (this.$dp) {
        const dirty = this.$dp;
        this.$dp = null;
        if (typeof dirty === 'string') {
          this.$r.up(this, this.$r, void 0, dirty, requireKnown, false);
        } else {
          const iter = dirty.values();
          let step = iter.next();
          try {
            while (!step.done) {
              this.$r.up(this, this.$r, void 0, step.value, requireKnown, false);
              step = iter.next();
            }
          } catch (error) {
            for (const rem of iter) {
              if (!this.$dp) this.$dp = rem;
              else if (typeof this.$dp === 'string') this.$dp = new Set([this.$dp, rem]);
              else this.$dp.add(rem);
            }
            throw error;
          }
        }
        const wc = resolveWildcards(this);
        if (wc) for (let i = 0; i < wc.length; i++) this.$r.up(this, this.$r, void 0, wc[i], requireKnown, false);
      }
    } catch (error) {
      renderWork?.x(this, error);
      throw error;
    } finally {
      this.$x = prevRelaxed;
      finishRender(this);
      if (this.$dp) enqueueRender(this);
    }
  }

  protected $on(): ReadonlySet<string> { return EMPTY_SET; }
  protected $sas(_key: string): boolean { return true; }
  protected $sa(): void {}
  protected $ra(): boolean { return true; }
  protected $ce(): boolean { return this.$h && this.$r !== null && this.$ready && this.isConnected; }
  protected hydratedCallback(): void {}
  protected $nh(): void { invokeRenderCallback(this, deliverHydration); }
}

function resolveWildcards(host: AotElement): readonly string[] | null {
  if (host['$wc'] !== undefined) return host['$wc'];
  const dk = host['$s']?.dk;
  if (!dk) return (host['$wc'] = null);
  const obs = host['$on']();
  let list: string[] | undefined;
  for (let i = 0; i < dk.length; i++) {
    const k = dk[i];
    if (!obs.has(k) && hasAuthoredMember(host, k)) (list ??= []).push(k);
  }
  return (host['$wc'] = list ?? null);
}

function writeTplState(host: AotElement, key: string, value: unknown): boolean {
  const ts = host.$ts ?? (host.$ts = Object.create(null) as Record<string, unknown>);
  const changed = !Object.hasOwn(ts, key) || !Object.is(ts[key], value);
  ts[key] = value;
  if (host.$pr?.delete(key) || changed) { host[REQUEST_UPDATE](key); return true; }
  return false;
}

function setHostKey(host: AotElement, key: string, value: unknown, own?: boolean): boolean {
  const rec = host as unknown as Record<string, unknown>;
  const isObs = host['$on']().has(key);
  if (isObs && key in host) return (rec[key] = value, true);
  if (isObs || own) { rec[isObs ? `_${key}` : key] = value; host[REQUEST_UPDATE](key); return true; }
  const spec = host['$s'] ?? aotRegistry.get(host.localName);
  const tr = spec?.tr;
  if (tr?.includes(key) && !hasAuthoredMember(host, key)) { writeTplState(host, key, value); return true; }
  return false;
}

function captureDescendant(host: AotElement, state: Record<string, unknown>): void {
  const spec = host['$s'] ?? aotRegistry.get(host.localName);
  const ds = spec?.ds;
  if (!ds) return;
  const keys = ds === 1 ? Object.keys(state) : ds;
  for (let i = 0; i < keys.length; i++) if (Object.hasOwn(state, keys[i])) (host.$ds ??= {})[keys[i]] = state[keys[i]];
}

function seedState(host: AotElement, state: Record<string, unknown> | undefined, fromParent = false): void {
  if (!state || typeof state !== 'object') return;
  const obs = host['$on'](), spec = host['$s'], tr = spec?.tr, deferred = host['$dr'];
  for (const key of Object.keys(state)) {
    if (!fromParent && deferred?.has(key)) continue;
    const val = state[key];
    if (obs.has(key)) {
      if (fromParent || host['$sas'](key)) (host as unknown as Record<string, unknown>)[`_${key}`] = val;
    } else if (tr?.includes(key) && !hasAuthoredMember(host, key)) {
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
  return componentStyleRuntime!.il!(
    host,
    meta,
    host.shadowRoot,
    staging,
    view.t,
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
      if (rep.f === 1) for (let j = 0; j < rep.rs.length; j++) stack.push(rep.rs[j]);
    }
  }
}

function mountHost(
  host: AotElement,
  spec: AotComponentSpec,
  forceSSR: boolean,
  reconnecting: boolean,
  useStaticBoot = false,
): void {
  if (host['$h']) return;
  const w = observingRender ? renderWork : undefined;
  const prev = w?.n(host);
  let shouldFinish = false;
  try {
    const shadow = host.shadowRoot, shadowInit = spec.sd;
    const renderShadow = shadow ?? (shadowInit ? host.attachShadow(shadowInit === 1 ? OPEN_SHADOW : shadowInit) : null);
    let root: ShadowRoot | HTMLElement = host, isSSR = false, freshShadow = false;

    if (reconnecting && spec.st) {
      root = renderShadow ?? host;
      const retained = [...root.children].filter(isComponentStyleMarker);
      componentStyleRuntime?.cb?.(root.children);
      root.replaceChildren(...retained);
    } else if (shadow) { root = shadow; isSSR = true; }
    else if (!shadowInit && host.firstChild) isSSR = true;
    else if (renderShadow) { freshShadow = shadow === null; root = renderShadow; }

    if ((isSSR || forceSSR) && !reconnecting) host['$sr'] = true;
    installStyles(host, spec, freshShadow, root, isSSR);

    if (isSSR && !forceSSR && !reconnecting) {
      const barrier = nearestBarrier(host);
      if (barrier) {
        host['$df'] = true;
        host['$ready'] = true;
        blockRenderWork(host, DEFERRED_REASON);
        return registerBarrier(host, barrier);
      }
    }

    host['$df'] = false;
    const fc = isSSR && spec.fc ? spec.fc() : undefined;
    const formState: FormHydrationState | undefined = fc ? fc[0](root, host, !reconnecting) : undefined;
    let formOk = false;
    let deferredHydrationFinish = false;

    hydrationStart();
    try {
      const preUpgrade = takePreUpgrade(host);
      const pending = takePendingParentState(host);
      let liveDelta: Record<string, unknown> | undefined;
      let staging: DocumentFragment | Element | null = null;
      try {
        if (!reconnecting) {
          const boot = isSSR
            ? (getSSRState<Record<string, unknown>>() ?? (useStaticBoot ? heldStaticBootstrap : undefined))
            : activeBootstrapState;
          if (boot) seedState(host, boot, false);
          if (pending?.s) seedState(host, pending.s, true);
          if (pending?.d) isSSR ? (liveDelta = pending.d) : seedState(host, pending.d, true);
        }
        if (!isSSR && preUpgrade) applyMap(host, preUpgrade, true);

        if (isSSR) {
          host['$r'] = spec.r.y(host, root, void 0);
        } else if (!spec.se && spec.r.m) {
          const tmp = spec.r.m(host, void 0, void 0, null);
          staging = tmp.c as DocumentFragment | Element;
          host['$r'] = tmp;
        } else {
          if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
            console.warn(
              `[WebUI] <${host.localName}> was compiled as SSR-only so its client HTML was elided. Pass --keep-client-templates if you instantiate <${host.localName}> imperatively on the client.`,
            );
          }
          host['$r'] = _vw(root, void 0, void 0, 0, 0, 0, noopPatch);
        }

        host['$h'] = host['$ready'] = true;
        unblockRenderWork(host);

        if (isSSR && (liveDelta || preUpgrade || reconnecting)) {
          clearRawCaches(host['$r']);
          const deferred = host['$dr'];
          applyMap(host, liveDelta, false, deferred);
          applyMap(host, preUpgrade, true, deferred);
        }

        host['$sa']();
        if (isSSR) {
          const writes = host['$dr'];
          if (writes) {
            host['$dr'] = undefined;
            for (const key of writes) markDirtyKey(host, key);
            enqueueRender(host);
            host[RENDER](true);
          } else if (host[RENDER_PENDING]) {
            host[RENDER](true);
          }
          if (reconnecting) host['$r'].up(host, host['$r'], void 0, void 0, true, true);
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
        view.up(host, view, void 0, void 0, false, true);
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
    } finally {
      hydrationEnd();
    }
  } catch (error) {
    renderWork?.x(host, error);
    if (!host['$h'] && styleGuarded.delete(host)) {
      componentStyleRuntime?.cm?.(null, host);
      finishRenderWork(host, STYLE_WORK);
    }
    throw error;
  } finally {
    w?.l(host, prev);
  }
  if (shouldFinish) finishHostHydration(host);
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
  const value = rec[name];
  if (Object.is(oldValue, value)) return;
  const cb = rec[`${name}Changed`];
  if (typeof cb === 'function') {
    invokeRenderCallback(host, cb as (o: unknown, n: unknown) => void, oldValue, value);
  }
}

// ── AOT Runtime Startup ─────────────────────────────────────────────

export type StyleInstaller = () => void;

export interface AotRuntimeOptions {
  /** Optional compiled AOT templates map (alternative to calling `registerAotClient()` first). */
  templates?: Readonly<Record<string, AotComponentSpec>>;
  /** Optional compiled stylesheet catalog accompanying `templates`. */
  componentStyles?: ComponentStyles;
  /** Optional build identifier validated against `#webui-data`. */
  buildId?: string;
  /** CSS strategy installer(s): `linkStyles`, `lightLinkStyles`, `inlineStyles`, `moduleStyles`. */
  styles?: StyleInstaller | readonly StyleInstaller[];
  /** Dormant scriptless host installer (`defineAotStaticHosts`). */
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
export function startRuntime(options?: AotRuntimeOptions): void {
  const s = options?.styles;
  if (s) for (const f of typeof s === 'function' ? [s] : s) f();
  options?.renderCompletion?.();
  if (options?.templates) registerAotTemplates(options.templates, options.componentStyles, options.buildId);
  loadBootstrapData();
  installHydrationLifecycle();
  if (typeof window < 'u' && window.addEventListener) {
    window.addEventListener(HYDRATION_COMPLETE_EVENT, releaseSSRBootstrapState, { once: true });
  }
  if (aotRuntimeReady) return;

  runHydrationBatch(() => {
    if (aotRuntimeReady) return false;
    aotRuntimeReady = true;
    for (const [tag, ctor] of [...pendingDefinitions]) {
      const spec = aotRegistry.get(tag);
      if (spec) {
        pendingDefinitions.delete(tag);
        defineAotConstructor(ctor, tag, spec);
      }
    }
    options?.staticHosts?.();
    return true;
  });
}
