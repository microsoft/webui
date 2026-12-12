// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { beginStreamingGate } from './lifecycle.js';
import {
  enqueueStreamingSentinel,
  failStreamingCoordinator,
  installStreamingTruncationGuard,
  setDpuFallback,
  setDpuPaused,
  sortInitialUpgradedQueue,
} from './streaming-coordinator.js';
import { isStreamingHydrationMode } from './streaming-mode.js';
import {
  installTemplateDefinitionPreparation,
  installTemplateRegistry,
} from './template-registry.js';
import { ensureStyleCatalogBridge } from './element/style-catalog.js';
import { prepareTemplateDefinitions } from './streaming-template-hosts.js';
import { setImportMapJson } from './trusted-types-policy.js';

const SENTINEL_TAG = 'webui-hydrate';
let installed = false;

class WebUiHydrateSentinel extends HTMLElement {
  connectedCallback(): void {
    enqueueStreamingSentinel(this);
  }
}

function watchNonDpuPatches(): void {
  let obs: MutationObserver | null = null;
  let onBody = false;
  const stop = (): void => { obs?.disconnect(); obs = null; };
  const load = (): void => {
    stop();
    setDpuPaused(true);
    void import('./streaming-dpu-fallback.js').then(
      (m) => {
        if (!installed) return;
        setDpuFallback(m.installDpuFallback(setImportMapJson));
        setDpuPaused(false);
      },
      (e) => { if (installed) failStreamingCoordinator(e); },
    );
  };
  const isPatch = (n: Node): boolean =>
    (n as Element).tagName === 'TEMPLATE' && !!(n as Element).getAttribute('for')?.startsWith('wb');
  const check = (recs?: MutationRecord[]): void => {
    if (!onBody) {
      const b = document.body;
      if (!b) return;
      onBody = true;
      stop();
      for (const el of b.children) if (isPatch(el)) return load();
      (obs = new MutationObserver(check)).observe(b, { childList: true });
      return;
    }
    for (const r of recs ?? obs?.takeRecords() ?? []) {
      for (const n of r.addedNodes) if (isPatch(n)) return load();
    }
  };
  check();
  if (!onBody && document.documentElement) {
    (obs = new MutationObserver(() => check())).observe(document.documentElement, { childList: true });
  }
  if (obs) setDpuFallback([stop, () => check()]);
}

/**
 * Install the document coordinator when the server emitted streaming mode.
 *
 * Chrome/Edge 150+ short-circuit immediately with zero extra bytes or
 * allocations; browsers without `HTMLTemplateElement.prototype.htmlFor`
 * install the ordinary coordinator immediately and lazily fetch the fallback
 * chunk only when a deferred `<template for="wb...">` patch arrives.
 */
export function installStreamingCoordinator(): void {
  if (installed || !isStreamingHydrationMode()) return;
  installed = true;
  ensureStyleCatalogBridge();
  installTemplateRegistry();
  installTemplateDefinitionPreparation(prepareTemplateDefinitions);
  beginStreamingGate();

  const g = globalThis as { HTMLTemplateElement?: typeof HTMLTemplateElement; MutationObserver?: typeof MutationObserver };
  if (g.HTMLTemplateElement && !('htmlFor' in g.HTMLTemplateElement.prototype) && g.MutationObserver && typeof document !== 'undefined') {
    watchNonDpuPatches();
  }

  if (!customElements.get(SENTINEL_TAG)) {
    customElements.define(SENTINEL_TAG, WebUiHydrateSentinel);
    sortInitialUpgradedQueue();
  }
  installStreamingTruncationGuard();
}

export function resetStreamingInstallForTests(): void {
  installed = false;
}
