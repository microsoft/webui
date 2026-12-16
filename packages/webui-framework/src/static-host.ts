// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Compiler-owned TemplateElement host runtime.
 *
 * Scriptless templates are registered as custom elements so the router can
 * create them without empty authored modules. SSR instances remain dormant:
 * they do not walk DOM, consume bootstrap state, or install bindings until a
 * browser state write actually needs them. Client-created instances mount
 * immediately because they have no server-rendered DOM to preserve.
 */

import {
  consumePendingParentState,
  TemplateElement,
} from './template-element.js';
import { hasCatalogStyleWork } from './element/style-runtime.js';
import {
  activateTemplateDefinitions,
  getTemplateRegistry,
  installTemplateDefinitionPreparation,
  installTemplateRegistry,
  setStaticBootstrapHold,
  staticBootstrapState,
} from './template-registry.js';
import { templateNeedsStaticHost } from './template-roots.js';
import {
  ACTIVATION_STATIC_HOST_OPT_OUT,
  isStreamingHydrationMode,
  STREAMED_HOST_ATTR,
  STREAMING_BOUNDARY_ACTIVATE,
} from './streaming-mode.js';
import { onTemplatesRegistered } from './template-events.js';
import type { TemplateMeta } from './template.js';
import { templateCacheHooks } from './template-cache-contract.js';
import { runHydrationBatch } from './hydration-batch.js';
import type { HydrationBridge } from './hydration-completion-contract.js';

let runtimeInstalled = false;

function notifyStaticHost(host: Element): void {
  (window.__webui as HydrationBridge | undefined)?._hc?.(host, 1);
}

// Static hosts are defined in a later task, so parent `:` writes can arrive
// first. The WeakMap keeps hosts with no queued writes field-free.
function applyPendingNoopHostState(host: HTMLElement): void {
  const values = consumePendingParentState(host)?.v;
  if (values) {
    for (const key of Object.keys(values)) {
      if (!Object.hasOwn(host, key)) (host as unknown as Record<string, unknown>)[key] = values[key];
    }
  }
  notifyStaticHost(host);
}

class NoopTemplateHost extends HTMLElement {
  connectedCallback(): void {
    // Preserve streamed deferral before a queued property can shadow
    // hasAttribute(). Ordinary data-ws attributes remain author-owned.
    if (isStreamingHydrationMode() && this.hasAttribute(STREAMED_HOST_ATTR)) return;
    applyPendingNoopHostState(this);
  }

  [STREAMING_BOUNDARY_ACTIVATE](): typeof ACTIVATION_STATIC_HOST_OPT_OUT {
    applyPendingNoopHostState(this);
    return ACTIVATION_STATIC_HOST_OPT_OUT;
  }
}

class StaticTemplateHost extends TemplateElement {
  protected $afterExternalStateWrite(applied: boolean): void {
    if (applied) this.$activateDeferredSSR();
  }

  protected $shouldDeferSSRHydration(): boolean {
    return true;
  }

  protected $didDeferSSRHydration(): void {
    if (!isStreamingHydrationMode() || !this.hasAttribute(STREAMED_HOST_ATTR)) {
      this.$pb(staticBootstrapState());
    }
    if (this.$hasDeferredWrites()) this.$activateDeferredSSR();
    notifyStaticHost(this);
  }

  protected override $primeSSRStateForDeferral(): void {
    this.$pb(staticBootstrapState());
    super.$primeSSRStateForDeferral();
  }

  protected override $dds(
    state: Record<string, unknown> | undefined,
  ): void {
    this.$pb(state, true);
    if (this.$hasDeferredWrites()) this.$adb(state);
    notifyStaticHost(this);
  }

  protected $shouldApplySSRBootstrapState(): boolean {
    return false;
  }

  // Streaming boundaries have no per-root activation signal, so
  // a committed boundary alone must not wake a compiler-owned host — it
  // stays dormant until an explicit client state write, same as today.
  protected $shouldActivateOnBoundaryCommit(): boolean {
    return this.$hasDeferredWrites();
  }
}

/** Define a dormant host for one compiler-owned template tag when safe. */
function defineMissingTemplateHost(tag: string, meta: TemplateMeta): void {
  const bag = (window as Window).__webui ??= {};
  if (
    !templateNeedsStaticHost(meta) ||
    bag.templateHostExclusions?.has(tag) ||
    customElements.get(tag)
  ) {
    return;
  }
  const templates = bag.templates ??= {};
  if (!templates[tag] && templateCacheHooks?.lookup(tag) !== meta) {
    templates[tag] = meta;
  }
  if (
    meta.h || meta.tx || meta.a || meta.c || meta.r ||
    meta.eg || meta.b || meta.re || meta.tr || meta.sd ||
    hasCatalogStyleWork(tag)
  ) {
    (class extends StaticTemplateHost {}).define(tag);
  } else {
    // Prototype-only behavior avoids TemplateElement's per-instance state.
    // Only wrap with disconnect hooks when `hydration.js` is active.
    customElements.define(
      tag,
      (bag as HydrationBridge)._hn?.(NoopTemplateHost) ?? class extends NoopTemplateHost {},
    );
  }
}

/** Claim every eligible template in a registry snapshot. */
function defineTemplateHosts(templates?: Record<string, TemplateMeta>): void {
  const source = templates ?? getTemplateRegistry();
  if (source) {
    for (const tag of Object.keys(source)) {
      if (source[tag]) defineMissingTemplateHost(tag, source[tag]);
    }
  }
  if (!templates) templateCacheHooks?.visitRetained(source, defineMissingTemplateHost);
}

/**
 * Install the runtime for compiler-owned dormant template hosts.
 *
 * Installed by runtime startup or demanded by a streamed compiler-owned
 * root. Authored custom elements always win.
 */
export function installTemplateElementRuntime(): void {
  try {
    if (!runtimeInstalled) {
      if (typeof window > 'u' || typeof document > 'u') return;
      installTemplateRegistry();
      runHydrationBatch(activateTemplateDefinitions);
      runtimeInstalled = true;
      installTemplateDefinitionPreparation(null);
      onTemplatesRegistered(detail => defineTemplateHosts(detail.templates));
      if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', () => defineTemplateHosts(), { once: true });
      }
    }
    defineTemplateHosts();
  } finally {
    setStaticBootstrapHold(false);
  }
}
