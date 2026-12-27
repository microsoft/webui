// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { acceptStyleInventory, inventoryEpoch } from './inventory.js';
import { mergeFallbackComponentStyles } from './templates.js';

export type RuntimeBootstrap = WebUIRuntimeGlobal & {
  componentAssetStyles?: Record<string, readonly string[]>;
};

let loaded = false;

export function loadRuntimeBootstrap(): void {
  const runtime = window.__webui as RuntimeBootstrap | undefined;
  if (loaded || runtime?.state !== undefined) return;
  const element = document.getElementById('webui-data');
  if (!element) { loaded = true; return; }
  const text = element.textContent;
  if (text) {
    const parsed = JSON.parse(text) as RuntimeBootstrap;
    if (
      runtime?.buildId
      && parsed.buildId
      && runtime.buildId !== parsed.buildId
      && !(
        ((runtime.buildId.length === 23 && parsed.buildId.startsWith(runtime.buildId))
          || (parsed.buildId.length === 23 && runtime.buildId.startsWith(parsed.buildId)))
        && runtime.buildId.startsWith('sha256:')
      )
    ) {
      throw new Error('[WebUI] Resources use different builds. Reload the document.');
    }
    if (runtime) {
      const { staticHosts: psh, styleInventory: psi, componentStyles: ps } = runtime;
      const incomingHosts = parsed.staticHosts;
      const mergedStyles = ps && !window.__webuiRegisterComponentStyles
        ? (parsed.componentStyles ? mergeFallbackComponentStyles(ps, parsed.componentStyles) : ps)
        : undefined;
      Object.assign(runtime, parsed);
      if (Array.isArray(psh)) {
        if (Array.isArray(incomingHosts)) {
          for (let i = 0; i < incomingHosts.length; i++) {
            if (!psh.includes(incomingHosts[i])) psh.push(incomingHosts[i]);
          }
        }
        runtime.staticHosts = psh;
      }
      const epoch = inventoryEpoch();
      if (psi) acceptStyleInventory(psi, epoch);
      if (mergedStyles) runtime.componentStyles = mergedStyles;
    } else {
      window.__webui = parsed;
    }
  }
  element.remove();
  loaded = true;
}

/** @internal Reset module-local bootstrap flag between isolated unit tests. */
export function resetRuntimeBootstrapForTests(): void {
  loaded = false;
}
