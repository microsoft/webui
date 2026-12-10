// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { installTemplateElementRuntime } from './static-host.js';
import {
  activateTemplateDefinitions,
  installTemplateRegistry,
  setStaticBootstrapHold,
  templateRuntimeReady,
} from './template-registry.js';
import { installHydrationLifecycle } from './lifecycle.js';
import { runHydrationBatch } from './hydration-batch.js';
import { installStylesRuntime } from './style-installation.js';

/** Compile-time feature bitmask (`features.ts`); undefined enables all features. */
declare const __WEBUI_FEATURES__: number | undefined;

/** Explicit opt-in installers for {@link startMinimalRuntime}. */
export interface MinimalRuntimeOptions {
  /** Strategy-specific style installer (e.g. `lightLinkStyles` from `@microsoft/webui-framework/styles/light-link.js`). */
  styles?: () => void;
  /** Optional dormant scriptless host installer (`installTemplateElementRuntime`). */
  staticHosts?: () => void;
  /** Optional `$whenRendered()` observer installer (`installRenderCompletionRuntime`). */
  renderCompletion?: () => void;
}

/**
 * Start rendering and component styling after importing component declarations.
 *
 * Automatically tree-shakes unused CSS strategy runtimes and unused runtime
 * features when `__WEBUI_FEATURES__` is defined at bundle time (automatic in
 * `webui app build` and via `createRuntimeDefines()`). When undefined, all
 * features are enabled for full backwards compatibility.
 */
export function startRuntime(): void {
  installTemplateRegistry();
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 15)) {
    installStylesRuntime();
  }
  installHydrationLifecycle();
  if (templateRuntimeReady) return;
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 512)) {
    setStaticBootstrapHold(true);
    let ready = false;
    try {
      ready = runHydrationBatch(activateTemplateDefinitions);
    } finally {
      if (ready) setTimeout(installTemplateElementRuntime, 0);
      else setStaticBootstrapHold(false);
    }
  } else {
    runHydrationBatch(activateTemplateDefinitions);
  }
}

/**
 * Start rendering with only explicitly supplied optional installers, allowing
 * standalone consumers to tree-shake unused CSS strategies, dormant static
 * hosts, and render-completion observers without bundler defines.
 */
export function startMinimalRuntime(options?: MinimalRuntimeOptions): void {
  installTemplateRegistry();
  options?.styles?.();
  options?.renderCompletion?.();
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
