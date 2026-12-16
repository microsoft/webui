// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  activateTemplateDefinitions,
  getSSRState,
  getTemplateRegistry,
  installTemplateRegistry,
  retainSSRState,
  setStaticBootstrapHold,
  templateRuntimeReady,
  type TemplateMeta,
} from './template-registry.js';

export { getSSRState, retainSSRState };
import { fail } from './fail.js';
import {
  installedStyleCaps,
  noteStaticHosts,
  pendingCatalogStyles,
} from './element/style-catalog-contract.js';
import type { ComponentStyles } from './element/style-catalog.js';
import { installHydrationLifecycle } from './lifecycle.js';
import { runHydrationBatch } from './hydration-batch.js';

declare const __WEBUI_DEV__: boolean;

function checkStyleBag(styles: unknown, t?: Record<string, TemplateMeta>): void {
  const cat = styles as ComponentStyles | undefined;
  const def = cat?.strategy;
  const closures = cat?.closures;
  if (!def || !closures) return;
  const r = cat.resources;
  for (const tag of Object.keys(closures)) {
    const m = t?.[tag];
    const sd = m?.sd;
    for (const id of closures[tag]) {
      const i = 'l_sm'.indexOf((r?.[id]?.kind || def)[0]) || (sd ? 1 : 0);
      if (i >= 0 && (i > 2 || sd || m?.h) && !(installedStyleCaps & (1 << i))) {
        if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
          const [fn, sub] = [['lightLinkStyles', 'light-link'], ['linkStyles', 'link'], ['inlineStyles', 'style'], ['moduleStyles', 'module']][i];
          fail(`Pass { styles } to startRuntime() before mounting styled <${tag}> (import { ${fn} } from '@microsoft/webui-framework/styles/${sub}.js').`);
        }
        fail('Missing.');
      }
    }
  }
}

/** A single CSS strategy installer (e.g. `linkStyles`, `lightLinkStyles`, `inlineStyles`, `moduleStyles`). */
export type StyleInstaller = () => void;

/** Composable opt-in capabilities for {@link startRuntime}. */
export interface RuntimeOptions {
  /**
   * Component stylesheet strategy installer(s) matching your build's `--css` / `--dom` flags
   * and any per-component CSS strategy override files (pass an array when mixing strategies):
   * - `linkStyles` (`@microsoft/webui-framework/styles/link.js`) — Shadow + Light `<link>`
   * - `lightLinkStyles` (`@microsoft/webui-framework/styles/light-link.js`) — Light-only `<link>`
   * - `inlineStyles` (`@microsoft/webui-framework/styles/style.js`) — `--css style` / `.style.css`
   * - `moduleStyles` (`@microsoft/webui-framework/styles/module.js`) — `--css module` / `.module.css`
   *
   * Omit for styleless apps or Light DOM SSR-only apps whose CSS is owned by `<head>`.
   */
  styles?: StyleInstaller | readonly StyleInstaller[];
  /**
   * Dormant scriptless custom-element host runtime (`staticHosts` from
   * `@microsoft/webui-framework/static-hosts.js`).
   */
  staticHosts?: () => void;
  /**
   * `$whenRendered()` render-completion observer (`renderCompletion` from
   * `@microsoft/webui-framework/render-completion.js`). Automatically enabled
   * when `@microsoft/webui-framework/lazy.js` or `virtual/*` is imported.
   */
  renderCompletion?: () => void;
}

/**
 * Start WebUI hydration and custom-element registration after importing
 * component declarations.
 *
 * Only the capabilities passed in `options` are bundled — unused CSS strategy
 * engines, dormant static hosts, and `$whenRendered()` observation are
 * tree-shaken by standard ES module bundlers with zero extra configuration.
 */
export function startRuntime(options?: RuntimeOptions): void {
  const s = options?.styles;
  if (typeof s === 'function') s();
  else if (s) for (const f of s) f();
  options?.renderCompletion?.();
  installTemplateRegistry();
  installHydrationLifecycle();
  if (templateRuntimeReady) return;
  const staticHosts = options?.staticHosts;
  if (staticHosts) {
    noteStaticHosts();
    if (typeof window < 'u') ((window.__webui ??= {}) as { __th?: number }).__th = 1;
    setStaticBootstrapHold(true);
  }
  let ready = false;
  try {
    if (typeof window < 'u') {
      const t = getTemplateRegistry();
      const bag = window.__webui;
      checkStyleBag(bag?.componentStyles, t);
      if (pendingCatalogStyles) for (const e of pendingCatalogStyles) checkStyleBag(e[0], t);
      (bag as { __sh?: () => void } | undefined)?.__sh?.();
    }
    ready = runHydrationBatch(activateTemplateDefinitions);
  } finally {
    if (staticHosts) {
      if (ready) setTimeout(staticHosts, 0);
      else setStaticBootstrapHold(false);
    }
  }
}

