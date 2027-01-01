// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Tree-shakeable dormant static-host installer for Build-time AOT Client JS.
 *
 * Kept in its own module so bundlers omit static-host code when unused and
 * capability verification (`verifyRuntimeCapabilities` / `verify_retained_client_modules`)
 * can observe exact retention from bundler metafiles.
 */

import { hasCatalogStyleWork } from './element/style-runtime.js';
import { unblockRenderWork } from './render-completion-contract.js';
import {
  aotRegistry,
  peekPendingParentState,
  takePendingParentState,
  WEBUI_SET_STATE_KEY,
} from './element/dom.js';
import { aotStaticHostBridge } from './static-hosts-contract.js';
import {
  ACTIVATION_STATIC_HOST_OPT_OUT,
  isStreamingHydrationMode,
  STREAMED_HOST_ATTR,
  STREAMING_BOUNDARY_ABANDON,
  STREAMING_BOUNDARY_ACTIVATE,
} from './streaming-mode.js';
import type { AotComponentSpec, AotHost } from './element/aot-types.js';

declare const __WEBUI_FEATURES__: number | undefined;

function applyNoopPending(host: HTMLElement): void {
  const p = takePendingParentState(host);
  if (p) for (const s of [p.d, p.s]) for (const k in s) if (!Object.hasOwn(host, k)) (host as unknown as Record<string, unknown>)[k] = s[k];
  unblockRenderWork(host);
  wbag()?._hc?.(host, 1);
}

type StaticBag = {
  templateHostExclusions?: Set<string>;
  _hc?: (el: Element, ev: number) => void;
  _hn?: (b: CustomElementConstructor) => CustomElementConstructor;
};
const wbag = (): StaticBag | undefined =>
  typeof window < 'u' ? (window.__webui as StaticBag | undefined) : undefined;

let NoopAotHost: CustomElementConstructor | undefined;
const setTs = (el: StaticHostInstance, k: string, v: unknown): void => {
  (el.$ts ??= Object.create(null) as Record<string, unknown>)[k] = v;
  (el.$dr ??= new Set()).add(k);
};

interface StaticHostInstance extends AotHost {
  $s?: AotComponentSpec;
  $h?: boolean;
  $sr?: boolean;
  $bp?: boolean;
  $dr?: Set<string>;
  $st?: number;
  $deferredSSR?: boolean;
  $ready?: boolean;
  connectedCallback(): void;
  $destroy(): void;
  setState(state: Record<string, unknown>): void;
  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void;
  [WEBUI_SET_STATE_KEY](key: string, value: unknown): boolean;
}

const wakeStatic = (el: StaticHostInstance, sp = el.$s): void => {
  if (sp && el.isConnected) { el.$st = 0; aotStaticHostBridge!.mount(el, sp, true, false); }
};
const markWake = (el: StaticHostInstance, k: string, sp?: AotComponentSpec): void => {
  (el.$dr ??= new Set()).add(k);
  if (el.$st) wakeStatic(el, sp);
};

function connectStatic(
  el: StaticHostInstance,
  fromBoundary?: 1,
  boot?: Record<string, unknown>,
): boolean {
  const b = aotStaticHostBridge!, sp = el.$s ?? aotRegistry.get(el.localName);
  if (!sp || el.$h) return false;
  if (sp.tr) {
    for (const k of sp.tr) if (Object.hasOwn(el, k)) {
      setTs(el, k, (el as unknown as Record<string, unknown>)[k]);
      delete (el as unknown as Record<string, unknown>)[k];
    }
  }
  if (
    el.$mp
    || !(el.shadowRoot || (!sp.sd && (el.firstChild || fromBoundary || el.$sr)))
    || (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8))
      && !fromBoundary
      && el.hasAttribute(STREAMED_HOST_ATTR)
      && isStreamingHydrationMode()
    )
  ) return false;
  const p = peekPendingParentState(el), pa = p?.a;
  if (pa) {
    for (const a of pa) {
      const k = b.attrRoot(sp, a);
      if (k && !el.$dr?.has(k)) setTs(el, k, el.getAttribute(a));
    }
    delete p.a;
    if (!p.d && !p.s) takePendingParentState(el);
  }
  el.$sr = true;
  el.$st = 1;
  b.prime(el, sp, boot, fromBoundary);
  if (p?.d || p?.s || el.$dr?.size) wakeStatic(el, sp);
  else {
    el.$deferredSSR = el.$ready = true;
    if (pa) unblockRenderWork(el);
    wbag()?._hc?.(el, 1);
  }
  return true;
}

function defineStaticHostFor(tag: string, spec: AotComponentSpec): void {
  const b = aotStaticHostBridge, w = wbag();
  if (!b || !spec.th || w?.templateHostExclusions?.has(tag) || customElements.get(tag) || b.hasPending(tag)) return;
  if (!(spec.r.h.h || spec.dk?.length || spec.tr?.length || spec.ds || spec.sd || spec.hl || hasCatalogStyleWork(tag))) {
    const Base = NoopAotHost ??= class extends HTMLElement {
      connectedCallback(): void { applyNoopPending(this); }
      [STREAMING_BOUNDARY_ACTIVATE](): number { applyNoopPending(this); return ACTIVATION_STATIC_HOST_OPT_OUT; }
      [STREAMING_BOUNDARY_ABANDON](): void {}
    };
    customElements.define(tag, w?._hn?.(Base) ?? class extends Base {});
    return;
  }
  const Base = b.Base as unknown as new () => StaticHostInstance;
  class StaticAotHost extends Base {
    protected $sb(activate?: 1 | 2, boot?: Record<string, unknown>): boolean {
      if (activate && (activate === 1 || this.isConnected)) connectStatic(this, activate === 1 ? 1 : undefined, boot);
      return false;
    }
    override connectedCallback(): void { connectStatic(this) || super.connectedCallback(); }
    override $destroy(): void { this.$st = 0; super.$destroy(); }
    override [WEBUI_SET_STATE_KEY](key: string, value: unknown): boolean {
      const applied = super[WEBUI_SET_STATE_KEY](key, value);
      if (applied && !this.$h) markWake(this, key);
      return applied;
    }
    override setState(state: Record<string, unknown>): void {
      if (!this.$h) for (const k of Object.keys(state)) (this.$dr ??= new Set()).add(k);
      super.setState(state);
      if (this.$st) wakeStatic(this);
    }
    override attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
      super.attributeChangedCallback(name, oldVal, newVal);
      if (this.$st && oldVal !== newVal) {
        const sp = this.$s, prop = sp && b!.attrRoot(sp, name);
        if (prop) markWake(this, prop, sp);
      }
    }
  }
  b.define(StaticAotHost as unknown as CustomElementConstructor, tag, spec);
}

/** Register compiler-owned dormant static hosts for scriptless components (`th === 1`). */
export function staticHosts(): void {
  aotStaticHostBridge?.setHook(defineStaticHostFor);
  for (const [tag, spec] of aotRegistry) defineStaticHostFor(tag, spec);
}
