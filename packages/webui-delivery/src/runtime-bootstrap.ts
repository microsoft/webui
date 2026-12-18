// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { acceptInventory, acceptStyleInventory, inventoryEpoch } from './inventory.js';
import { mergeFallbackComponentStyles } from './templates.js';

export type RuntimeBootstrap = WebUIRuntimeGlobal & {
  templates?: Record<string, { se?: 1; [key: string]: unknown }>;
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
    if (runtime?.buildId && parsed.buildId && runtime.buildId !== parsed.buildId) {
      throw new Error('[WebUI] Resources use different builds. Reload the document.');
    }
    if (runtime) {
      const { templates: pt, inventory: pi, styleInventory: psi, componentStyles: ps } = runtime;
      const incoming = parsed.templates;
      const mergedStyles = ps && !window.__webuiRegisterComponentStyles
        ? (parsed.componentStyles ? mergeFallbackComponentStyles(ps, parsed.componentStyles) : ps)
        : undefined;
      Object.assign(runtime, parsed);
      if (pt) {
        if (incoming) {
          for (const t in incoming) {
            if (!Object.hasOwn(pt, t) || (pt[t].se && !incoming[t].se)) pt[t] = incoming[t];
          }
        }
        runtime.templates = pt;
      }
      const epoch = inventoryEpoch();
      if (pi) acceptInventory(pi, epoch);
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
