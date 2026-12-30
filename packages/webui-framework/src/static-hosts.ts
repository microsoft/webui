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

const spOf = (h: StaticHostInstance): AotComponentSpec | undefined => h.$s ?? aotRegistry.get(h.localName);

function applyNoopPending(host: HTMLElement): void {
  const pending = takePendingParentState(host);
  if (pending) {
    const target = host as unknown as Record<string, unknown>;
    const copy = (src?: Record<string, unknown>): void => {
      if (src) for (const k in src) if (!Object.hasOwn(target, k)) target[k] = src[k];
    };
    copy(pending.d);
    copy(pending.s);
  }
  unblockRenderWork(host);
  notifyStaticHost(host);
}

type StaticBag = {
  templateHostExclusions?: Set<string>;
  _hc?: (el: Element, ev: number) => void;
  _hn?: (b: CustomElementConstructor) => CustomElementConstructor;
};
const wbag = (): StaticBag | undefined =>
  typeof window < 'u' ? (window.__webui as StaticBag | undefined) : undefined;

function notifyStaticHost(host: Element): void {
  wbag()?._hc?.(host, 1);
}

let NoopAotHost: CustomElementConstructor | undefined;
function noopAotHost(): CustomElementConstructor {
  return NoopAotHost ??= class extends HTMLElement {
    connectedCallback(): void { applyNoopPending(this); }
    [STREAMING_BOUNDARY_ACTIVATE](): number {
      applyNoopPending(this);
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
  if (!sp.tr) return;
  const rec = host as unknown as Record<string, unknown>;
  for (const k of sp.tr) {
    if (Object.hasOwn(host, k)) {
      const v = rec[k];
      delete rec[k];
      (host.$ts ??= Object.create(null) as Record<string, unknown>)[k] = v;
      (host.$dr ??= new Set()).add(k);
    }
  }
}

function defineStaticHostFor(tag: string, spec: AotComponentSpec): void {
  const b = aotStaticHostBridge;
  if (
    !b
    || !spec.th
    || wbag()?.templateHostExclusions?.has(tag)
    || customElements.get(tag)
    || b.hasPending(tag)
  ) return;
  if (!(spec.r.h.h || spec.dk?.length || spec.tr?.length || spec.ds || spec.sd || spec.hl || hasCatalogStyleWork(tag))) {
    const Base = noopAotHost();
    customElements.define(tag, wbag()?._hn?.(Base) ?? class extends Base {});
    return;
  }
  const Base = b.Base as unknown as new () => StaticHostInstance;
  class StaticAotHost extends Base {
    protected $sb(): boolean { return false; }
    override connectedCallback(): void {
      const sp = spOf(this);
      if (sp && !this.$h) {
        absorbStaticOwnProps(this, sp);
        if (
          !this.$mp
          && (this.shadowRoot || (!sp.sd && this.firstChild))
          && (
            (typeof __WEBUI_FEATURES__ !== 'undefined' && !(__WEBUI_FEATURES__ & 8))
            || this.$deferredSSR
            || !this.hasAttribute(STREAMED_HOST_ATTR)
            || !isStreamingHydrationMode()
          )
        ) {
          const pending = peekPendingParentState(this);
          const pendingAttrs = pending?.a;
          if (pendingAttrs) {
            for (const attrName of pendingAttrs) {
              const prop = b!.attrRoot(sp, attrName);
              if (prop) (this.$dr ??= new Set()).add(prop);
            }
            delete pending.a;
            if (!pending.d && !pending.s) takePendingParentState(this);
          }
          this.$sr = true;
          this.$st = 1;
          b!.prime(this, sp);
          if (pending?.d || pending?.s || this.$dr?.size) this.$wake(sp);
          else {
            this.$deferredSSR = this.$ready = true;
            if (pendingAttrs) unblockRenderWork(this);
            notifyStaticHost(this);
          }
          return;
        }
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
        if (this.$st) this.$wake();
      }
      return applied;
    }
    override setState(state: Record<string, unknown>): void {
      if (!this.$h) for (const k of Object.keys(state)) (this.$dr ??= new Set()).add(k);
      super.setState(state);
      if (this.$st) this.$wake();
    }
    override attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
      super.attributeChangedCallback(name, oldVal, newVal);
      if (this.$st && !Object.is(oldVal, newVal)) {
        const sp = spOf(this);
        const prop = sp && b!.attrRoot(sp, name);
        if (prop) {
          (this.$dr ??= new Set()).add(prop);
          this.$wake(sp);
        }
      }
    }
    private $wake(sp = spOf(this)): void {
      if (!sp || !this.isConnected) return;
      this.$st = 0;
      b!.mount(this, sp, true, false);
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
