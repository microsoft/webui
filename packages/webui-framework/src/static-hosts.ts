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
  STREAMING_BOUNDARY_ABANDON,
  STREAMING_BOUNDARY_ACTIVATE,
} from './streaming-mode.js';
import type { AotComponentSpec, AotHost } from './element/aot-types.js';

function applyNoopPending(host: HTMLElement): void {
  const pending = takePendingParentState(host);
  if (pending) {
    const target = host as unknown as Record<string, unknown>;
    const { d, s } = pending;
    if (d) for (const k of Object.keys(d)) if (!Object.hasOwn(target, k)) target[k] = d[k];
    if (s) for (const k of Object.keys(s)) if (!(d && Object.hasOwn(d, k)) && !Object.hasOwn(target, k)) target[k] = s[k];
  }
  unblockRenderWork(host);
}

function notifyStaticHost(host: Element): void {
  if (typeof window < 'u') {
    (window.__webui as { _hc?: (el: Element, ev: number) => void } | undefined)?._hc?.(host, 1);
  }
}

let NoopAotHost: CustomElementConstructor | undefined;
function noopAotHost(): CustomElementConstructor {
  return NoopAotHost ??= class extends HTMLElement {
    connectedCallback(): void {
      applyNoopPending(this);
      notifyStaticHost(this);
    }
    [STREAMING_BOUNDARY_ACTIVATE](): number {
      applyNoopPending(this);
      notifyStaticHost(this);
      return ACTIVATION_STATIC_HOST_OPT_OUT;
    }
    [STREAMING_BOUNDARY_ABANDON](): void {}
  };
}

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

function absorbStaticOwnProps(host: StaticHostInstance, sp: AotComponentSpec): void {
  const tr = sp.tr;
  if (!tr) return;
  const rec = host as unknown as Record<string, unknown>;
  for (let i = 0; i < tr.length; i++) {
    const k = tr[i];
    if (Object.hasOwn(host, k)) {
      const v = rec[k];
      delete rec[k];
      (host.$ts ??= Object.create(null) as Record<string, unknown>)[k] = v;
      (host.$dr ??= new Set()).add(k);
    }
  }
}

function defineStaticHostFor(tag: string, spec: AotComponentSpec): void {
  const bridge = aotStaticHostBridge;
  if (
    !bridge
    || !spec.th
    || (typeof window < 'u' && window.__webui?.templateHostExclusions?.has(tag))
    || customElements.get(tag)
    || bridge.hasPending(tag)
  ) return;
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
    const Base = noopAotHost();
    const wrapped = typeof window < 'u'
      ? (window.__webui as { _hn?: (b: CustomElementConstructor) => CustomElementConstructor } | undefined)?._hn?.(Base)
      : undefined;
    customElements.define(tag, wrapped ?? class extends Base {});
    return;
  }
  const b = bridge;
  const Base = b.Base as unknown as new () => StaticHostInstance;
  class StaticAotHost extends Base {
    protected $sb(): boolean { return false; }
    override connectedCallback(): void {
      const sp = this.$s ?? aotRegistry.get(this.localName);
      if (sp && !this.$h) absorbStaticOwnProps(this, sp);
      if (sp && !this.$h && !this.$mp && (this.shadowRoot || (!sp.sd && this.firstChild))) {
        const pending = peekPendingParentState(this);
        let hadPendingAttr = false;
        if (pending?.a) {
          hadPendingAttr = true;
          for (const attrName of pending.a) {
            const prop = b.attrRoot(sp, attrName);
            if (prop) (this.$dr ??= new Set()).add(prop);
          }
          delete pending.a;
          if (!pending.d && !pending.s) takePendingParentState(this);
        }
        const hasPendingWrite = Boolean(pending?.d || pending?.s || this.$dr?.size);
        this.$s = sp;
        this.$sr = true;
        this.$st = 1;
        b.prime(this, sp);
        if (hasPendingWrite) this.$wake(sp);
        else {
          this.$deferredSSR = true;
          this.$ready = true;
          if (hadPendingAttr) unblockRenderWork(this);
          notifyStaticHost(this);
        }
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
      if (applied && !this.$h) {
        (this.$dr ??= new Set()).add(key);
        if (this.$st) this.$markWake(key);
      }
      return applied;
    }
    override setState(state: Record<string, unknown>): void {
      if (!this.$h) {
        for (const k of Object.keys(state)) (this.$dr ??= new Set()).add(k);
      }
      super.setState(state);
      if (this.$st && this.isConnected) {
        const sp = this.$s ?? aotRegistry.get(this.localName);
        if (sp) this.$wake(sp);
      }
    }
    override attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
      super.attributeChangedCallback(name, oldVal, newVal);
      if (this.$st && !Object.is(oldVal, newVal)) {
        const sp = this.$s ?? aotRegistry.get(this.localName);
        const prop = sp && b.attrRoot(sp, name);
        if (prop) this.$markWake(prop);
      }
    }
    private $markWake(key: string): void {
      (this.$dr ??= new Set()).add(key);
      if (this.isConnected) {
        const sp = this.$s ?? aotRegistry.get(this.localName);
        if (sp) this.$wake(sp);
      }
    }
    private $wake(sp: AotComponentSpec): void {
      this.$st = 0;
      b.mount(this, sp, true, false);
    }
  }
  b.define(StaticAotHost as unknown as CustomElementConstructor, tag, spec);
}

/** Register compiler-owned dormant static hosts for scriptless components (`th === 1`). */
export function staticHosts(): void {
  aotStaticHostBridge?.setHook(defineStaticHostFor);
  for (const [tag, spec] of aotRegistry) {
    defineStaticHostFor(tag, spec);
  }
}
