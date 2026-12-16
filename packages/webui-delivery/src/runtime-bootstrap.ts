// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { acceptInventory, acceptStyleInventory, inventoryEpoch } from './inventory.js';
import { mergeFallbackComponentStyles } from './templates.js';

export type RuntimeBootstrap = WebUIRuntimeGlobal & {
  templates?: Record<string, { se?: 1; [key: string]: unknown }>;
  componentAssetStyles?: Record<string, readonly string[]>;
};

let loaded = false;

function sameBootstrapTemplate(
  a: { se?: 1; h?: unknown; [key: string]: unknown },
  b: { se?: 1; h?: unknown; [key: string]: unknown },
): boolean {
  const el = !!a.se !== !!b.se;
  if (el) {
    const e = a.se ? a : b;
    if (e.se !== 1 || e.h !== '') return false;
  }
  const ser = (root: Record<string, unknown>): string => JSON.stringify(root, (_k, v) => {
    if (typeof v === 'function') return String(v);
    if (!v || typeof v !== 'object' || Array.isArray(v)) return v;
    const o = Object.create(null) as Record<string, unknown>;
    const ks = Object.keys(v).sort();
    for (let i = 0; i < ks.length; i++) {
      const key = ks[i];
      if (v === root && el && (key === 'h' || key === 'se')) continue;
      o[key] = (v as Record<string, unknown>)[key];
    }
    return o;
  });
  return ser(a) === ser(b);
}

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
      const incomingTags = pt && incoming ? Object.keys(incoming) : undefined;
      if (incomingTags) {
        for (let i = 0; i < incomingTags.length; i++) {
          const t = incomingTags[i];
          if (Object.hasOwn(pt!, t) && !sameBootstrapTemplate(pt![t], incoming![t])) {
            throw new Error(`[WebUI] Template <${t}> conflicts with a live compiled template. Reload the document.`);
          }
        }
      }
      const mergedStyles = ps && !window.__webuiRegisterComponentStyles
        ? (parsed.componentStyles ? mergeFallbackComponentStyles(ps, parsed.componentStyles) : ps)
        : undefined;
      Object.assign(runtime, parsed);
      if (pt) {
        if (incomingTags) {
          for (let i = 0; i < incomingTags.length; i++) {
            const t = incomingTags[i];
            if (!Object.hasOwn(pt, t) || (pt[t].se && !incoming![t].se)) pt[t] = incoming![t];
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
