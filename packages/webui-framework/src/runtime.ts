// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  activateTemplateDefinitions,
  getTemplateRegistry,
  hasPendingTemplateDefinition,
  installTemplateRegistry,
  setStaticBootstrapHold,
  templateRuntimeReady,
  type TemplateMeta,
} from './template-registry.js';
import { fail } from './fail.js';
import {
  installedStyleCaps,
  pendingCatalogStyles,
  staticHostsInstalled,
} from './element/style-catalog-contract.js';
import type { ComponentStyles } from './element/style-catalog.js';
import { installHydrationLifecycle } from './lifecycle.js';
import { runHydrationBatch } from './hydration-batch.js';

declare const __WEBUI_DEV__: boolean;

function checkStyleBag(styles: unknown, t?: Record<string, TemplateMeta>): void {
  const cat = styles as ComponentStyles | undefined;
  const s = cat?.strategy;
  const closures = cat?.closures;
  if (s && closures) {
    for (const tag in closures) {
      if (!closures[tag]?.length) continue;
      const m = t?.[tag];
      const i = s === 'module' ? 3 : m?.sd && s === 'link' ? 1 : (m && (m.sd || m.h)) || installedStyleCaps ? (s === 'style' ? 2 : s === 'link' ? 0 : -1) : -1;
      if (i >= 0 && !(installedStyleCaps & (1 << i))) {
        let hint = '';
        if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
          const [fn, sub] = [['lightLinkStyles', 'light-link'], ['linkStyles', 'link'], ['inlineStyles', 'style'], ['moduleStyles', 'module']][i];
          hint = ` (import { ${fn} } from '@microsoft/webui-framework/styles/${sub}.js')`;
        }
        fail(`Pass { styles } to startRuntime() before mounting styled <${tag}>${hint}.`);
      }
    }
  }
}

function checkStartupCapabilities(): void {
  if (typeof window > 'u') return;
  const t = getTemplateRegistry();
  const bag = window.__webui;
  checkStyleBag(bag?.componentStyles, t);
  if (pendingCatalogStyles) for (const e of pendingCatalogStyles) checkStyleBag(e[0], t);
  if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && !staticHostsInstalled && Array.isArray(bag?.chain) && t) {
    for (const s of bag.chain as Array<{ component?: string }>) {
      const tag = s?.component;
      if (tag && t[tag]?.th && !bag.templateHostExclusions?.has(tag) && !hasPendingTemplateDefinition(tag) && (typeof customElements > 'u' || !customElements.get(tag))) {
        fail(`Pass { staticHosts } from '@microsoft/webui-framework/static-hosts.js' to startRuntime() before mounting scriptless <${tag}>.`);
      }
    }
  }
}

/** A single CSS strategy installer (e.g. `linkStyles`, `lightLinkStyles`, `inlineStyles`, `moduleStyles`). */
export type StyleInstaller = () => void;

/** Composable opt-in capabilities for {@link startRuntime}. */
export interface RuntimeOptions {
  /**
   * Component stylesheet strategy matching your build's `--css` / `--dom` flags:
   * - `linkStyles` (`@microsoft/webui-framework/styles/link.js`) — Shadow + Light `<link>`
   * - `lightLinkStyles` (`@microsoft/webui-framework/styles/light-link.js`) — Light-only `<link>`
   * - `inlineStyles` (`@microsoft/webui-framework/styles/style.js`) — `--css style`
   * - `moduleStyles` (`@microsoft/webui-framework/styles/module.js`) — `--css module`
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
  const styles = options?.styles;
  if (styles) {
    if (Array.isArray(styles)) {
      for (let i = 0; i < styles.length; i++) styles[i]();
    } else {
      (styles as StyleInstaller)();
    }
  }
  options?.renderCompletion?.();
  installTemplateRegistry();
  installHydrationLifecycle();
  if (templateRuntimeReady) return;
  const staticHosts = options?.staticHosts;
  if (staticHosts) setStaticBootstrapHold(true);
  let ready = false;
  try {
    checkStartupCapabilities();
    ready = runHydrationBatch(activateTemplateDefinitions);
  } finally {
    if (staticHosts) {
      if (ready) setTimeout(staticHosts, 0);
      else setStaticBootstrapHold(false);
    }
  }
}

