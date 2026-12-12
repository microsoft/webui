// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { beginStreamingGate } from './lifecycle.js';
import {
  enqueueStreamingSentinel,
  failStreamingCoordinator,
  installStreamingTruncationGuard,
  setDpuFallback,
  sortInitialUpgradedQueue,
} from './streaming-coordinator.js';
import { isStreamingHydrationMode } from './streaming-mode.js';
import { installTemplateDefinitionPreparation } from './template-registry.js';
import { prepareTemplateDefinitions } from './streaming-template-hosts.js';

const SENTINEL_TAG = 'webui-hydrate';
let installed = false;

class WebUiHydrateSentinel extends HTMLElement {
  connectedCallback(): void {
    enqueueStreamingSentinel(this);
  }
}

function finishInstall(): void {
  if (!customElements.get(SENTINEL_TAG)) {
    customElements.define(SENTINEL_TAG, WebUiHydrateSentinel);
    sortInitialUpgradedQueue();
  }
  installStreamingTruncationGuard();
}

/**
 * Install the document coordinator when the server emitted streaming mode.
 *
 * Chrome/Edge 150+ short-circuit past the fallback import with zero extra bytes
 * or allocations; browsers without `HTMLTemplateElement.prototype.htmlFor`
 * lazily load the fallback and sweep parsed `<template for>` patches before
 * upgrading `<webui-hydrate>` sentinels.
 */
export function installStreamingCoordinator(): void {
  if (installed || !isStreamingHydrationMode()) return;
  installed = true;
  installTemplateDefinitionPreparation(prepareTemplateDefinitions);
  beginStreamingGate();

  if (
    typeof HTMLTemplateElement !== 'undefined' &&
    !('htmlFor' in HTMLTemplateElement.prototype)
  ) {
    void import('./streaming-dpu-fallback.js').then(
      (mod) => {
        if (!installed) return;
        setDpuFallback(mod.installDpuFallback());
        finishInstall();
      },
      (error) => {
        if (installed) failStreamingCoordinator(error);
      },
    );
    return;
  }

  finishInstall();
}

export function resetStreamingInstallForTests(): void {
  installed = false;
}
