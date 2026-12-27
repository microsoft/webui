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
  styleBags,
  styleCatalogBridge,
} from './element/style-catalog-contract.js';
import type { ComponentStyles } from './element/style-catalog.js';
import { installHydrationLifecycle } from './lifecycle.js';
import { runHydrationBatch } from './hydration-batch.js';
export {
  resolveCspNonce,
  trustedTypesPolicy,
  type TrustedTypesInstaller,
  type WebUITrustedTypesPolicy,
} from './trusted-types-policy.js';
import type { TrustedTypesInstaller } from './trusted-types-policy.js';

declare const __WEBUI_DEV__: boolean;
declare const __WEBUI_FEATURES__: number | undefined;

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
  /**
   * Custom Trusted Types policy installer (`trustedTypesPolicy('name')` or
   * `trustedTypesPolicy(hostPolicy)`). Omit to use WebUI's default private
   * `'webui'` policy with zero extra bundle cost.
   */
  trustedTypes?: TrustedTypesInstaller;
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
  const pending = pendingCatalogStyles;
  if (options) {
    options.trustedTypes?.();
    const s = options.styles;
    if (s) for (const f of typeof s === 'function' ? [s] : s) f();
    options.renderCompletion?.();
  }
  installTemplateRegistry();
  installHydrationLifecycle();
  if (templateRuntimeReady) return;
  const staticHosts = options?.staticHosts;
  const hasWin = typeof window < 'u';
  if (staticHosts) {
    noteStaticHosts();
    if (hasWin) ((window.__webui ??= {}) as { __th?: number }).__th = 1;
    setStaticBootstrapHold(true);
  }
  let ready = false;
  try {
    if (hasWin) {
      const t = getTemplateRegistry();
      if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && typeof __WEBUI_FEATURES__ !== 'undefined' && !(__WEBUI_FEATURES__ & 64) && t) {
        for (const [tag, m] of Object.entries(t)) {
          if (m?.se && (!m.th || (window.__webui as { __th?: number } | undefined)?.__th)) {
            fail(
              `<${tag}> was compiled as SSR-only (TemplateMeta.h elided), but FEATURE_HYDRATE is disabled in __WEBUI_FEATURES__. Enable hydrate (RUNTIME_FEATURE_HYDRATE) in createRuntimeDefines().`,
            );
          }
        }
      }
      const bag = window.__webui;
      const bags = styleBags(document, pending);
      for (const b of bags) {
        const def = b?.strategy;
        const cls = b?.closures;
        if (!def || !cls) continue;
        for (const tag of Object.keys(cls)) {
          const m = t?.[tag];
          const sd = m?.sd;
          for (const id of cls[tag]) {
            let k = styleCatalogBridge?.[5](id, document);
            if (!k) for (const x of bags) if ((k = x?.resources?.[id]?.kind)) break;
            const i = 'l_sm'.indexOf((k || def)[0]) || (sd ? 1 : 0);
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

