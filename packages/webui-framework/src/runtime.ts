// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  activateTemplateDefinitions,
  installTemplateRegistry,
  setStaticBootstrapHold,
  templateRuntimeReady,
} from './template-registry.js';
import { installHydrationLifecycle } from './lifecycle.js';
import { runHydrationBatch } from './hydration-batch.js';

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
    ready = runHydrationBatch(activateTemplateDefinitions);
  } finally {
    if (staticHosts) {
      if (ready) setTimeout(staticHosts, 0);
      else setStaticBootstrapHold(false);
    }
  }
}

