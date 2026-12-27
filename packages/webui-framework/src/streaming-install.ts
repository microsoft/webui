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
  let active = true;
  const sel = 'template[for^="wb"]';
  const off = (): void => { obs?.disconnect(); obs = null; };
  const stop = (): void => { active = false; off(); };
  const watch = (n: Node): void => {
    (obs ??= new MutationObserver(check)).disconnect();
    obs.observe(n, { childList: true });
  };
  const check = (recs?: MutationRecord[]): void => {
    const b = document.body;
    if (!b || !active) return;
    let hit = false;
    if (onBody) {
      for (const r of recs ?? obs?.takeRecords() ?? []) {
        for (const n of r.addedNodes) if ((n as Element).matches?.(sel)) hit = true;
      }
    } else if ((onBody = true), !(hit = !!b.querySelector(sel))) {
      watch(b);
    }
    if (!hit) return;
    off();
    if (!configureDpuFallback([stop], true)) return;
    void import('./streaming-dpu-fallback.js').then(
      (m) => active && configureDpuFallback(
        m.installDpuFallback(setImportMapJson, (d) => configureDpuFallback([d], true)),
        false,
      ),
      (e) => active && failStreamingCoordinator(e),
    );
  };
  check();
  if (!onBody && document.documentElement) watch(document.documentElement);
  if (obs) configureDpuFallback([stop, check]);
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
  beginStreamingGate();

  if (
    typeof HTMLTemplateElement < 'u' &&
    !('htmlFor' in HTMLTemplateElement.prototype) &&
    typeof MutationObserver < 'u'
  ) {
    watchNonDpuPatches();
  }

  if (!customElements.get(SENTINEL_TAG)) {
    customElements.define(SENTINEL_TAG, WebUiHydrateSentinel);
    sortInitialUpgradedQueue();
  }
  installStreamingTruncationGuard();
  if (typeof window < 'u') {
    const b = (window.__webui ??= {}) as { __si?: number; __sr?: () => void };
    b.__si = 1;
    b.__sr?.();
  }
}

export function resetStreamingInstallForTests(): void {
  installed = false;
  if (typeof window < 'u') delete (window.__webui as { __si?: number } | undefined)?.__si;
}
