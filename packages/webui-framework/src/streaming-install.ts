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
  let active = true;
  const off = (): void => { obs?.disconnect(); obs = null; };
  const stop = (): void => { active = false; off(); };
  const observe = (t: Node): void => {
    (obs ??= new MutationObserver(check)).disconnect();
    obs.observe(t, { childList: true });
  };
  const sel = 'template[for^="wb"]';
  const check = (recs?: MutationRecord[]): void => {
    const b = document.body;
    if (!b || !active) return;
    let hit = false;
    if (onBody) {
      for (const r of recs ?? obs?.takeRecords() ?? []) {
        for (const n of r.addedNodes) if ((n as Element).matches?.(sel)) hit = true;
      }
    } else if ((onBody = true), !(hit = !!b.querySelector(sel))) {
      observe(b);
    }
    if (!hit) return;
    off();
    if (!configureDpuFallback([stop], true)) return;
    void import('./streaming-dpu-fallback.js').then(
      (m) => active && installed && configureDpuFallback(
        m.installDpuFallback(setImportMapJson, (d) => configureDpuFallback([d], true)),
        false,
      ),
      (e) => active && installed && failStreamingCoordinator(e),
    );
  };
  check();
  if (!onBody && document.documentElement) observe(document.documentElement);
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
  installTemplateRegistry();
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
}

export function resetStreamingInstallForTests(): void {
  installed = false;
}
