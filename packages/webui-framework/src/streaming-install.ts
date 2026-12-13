// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { beginStreamingGate } from './lifecycle.js';
import {
  configureDpuFallback,
  enqueueStreamingSentinel,
  failStreamingCoordinator,
  installStreamingTruncationGuard,
  sortInitialUpgradedQueue,
} from './streaming-coordinator.js';
import { isStreamingHydrationMode } from './streaming-mode.js';
import { installTemplateRegistry } from './template-registry.js';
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
  const observe = (target: Node): void => {
    stop();
    (obs = new MutationObserver(check)).observe(target, { childList: true });
  };
  const hasPatch = (nodes: Iterable<Node>): boolean => {
    for (const n of nodes) {
      if ((n as Element).tagName === 'TEMPLATE' && (n as Element).getAttribute('for')?.startsWith('wb')) return true;
    }
    return false;
  };
  const check = (recs?: MutationRecord[]): void => {
    let hit = false;
    if (onBody) {
      for (const r of recs ?? obs?.takeRecords() ?? []) if (hasPatch(r.addedNodes)) { hit = true; break; }
    } else {
      const b = document.body;
      if (!b) return;
      onBody = true;
      stop();
      hit = hasPatch(b.children);
      if (!hit) observe(b);
    }
    if (!hit) return;
    stop();
    configureDpuFallback(null, true);
    void import('./streaming-dpu-fallback.js').then(
      (m) => { if (installed) configureDpuFallback(m.installDpuFallback(setImportMapJson), false); },
      (e) => { if (installed) failStreamingCoordinator(e); },
    );
  };
  check();
  if (!onBody && document.documentElement) observe(document.documentElement);
  if (obs) configureDpuFallback([stop, () => check()]);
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
  installTemplateRegistry();
  beginStreamingGate();

  if (
    typeof HTMLTemplateElement < 'u' &&
    !('htmlFor' in HTMLTemplateElement.prototype) &&
    typeof MutationObserver < 'u' &&
    typeof document < 'u'
  ) {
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
