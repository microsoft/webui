// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Lightweight Document-only Link stylesheet strategy (`--dom light --css link`).
 *
 * Installs and orders `<link rel="stylesheet">` elements in `document.head` and
 * warms route/lazy stylesheets via `<link rel="preload" as="style">` — without
 * bundling Shadow DOM FOUC guards, ResourceTiming checks, CSSOM sheet
 * promotion, inline `<style>` harvesting, or CSS Module loaders.
 */

import { resolveAsset } from '../asset-base.js';
import { COMPONENT_LAZY_OWNER } from './sheet-adopt.js';
import {
  registerComponentStyleCatalog,
  type ComponentStyles,
} from './style-catalog.js';
import {
  awaitPreloadLink,
  collectRootLinkHrefs,
  collectStyleLinkHrefs,
  createPreloadLink,
  documentLinks,
} from './style-common.js';
import { installComponentStyleRuntime, type ComponentStyleRuntime } from './style-runtime.js';
import { installConfiguredMountedStyles, setActiveStyleOps } from './styles.js';

export { documentLinks } from './style-common.js';

let lightPreloads: Set<string> | undefined;

/** Lightweight preload hints for Light-DOM Link builds (`routePreload`, lazy packs). */
export function preloadLightLinkStyles(
  hrefs: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  if (typeof document < 'u' && document.head && hrefs.length) {
    const preloads = lightPreloads ??= new Set();
    let pending: Promise<void>[] | undefined;
    for (const raw of hrefs) {
      const resolved = resolveAsset(raw, document);
      if (preloads.has(resolved)) continue;
      preloads.add(resolved);
      const link = createPreloadLink(resolved, priority);
      (pending ??= []).push(awaitPreloadLink(link, () => {
        preloads.delete(resolved);
        link.remove();
      }));
    }
    return pending && Promise.all(pending).then(() => {});
  }
  return undefined;
}

export function prepareLightLinkRoots(
  roots: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  const hrefs = collectRootLinkHrefs(roots);
  return hrefs ? preloadLightLinkStyles(hrefs, priority) : undefined;
}

export function prepareLightComponentLinks(
  styles: ComponentStyles,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  const hrefs = collectStyleLinkHrefs(styles, resident);
  return hrefs ? preloadLightLinkStyles(hrefs) : undefined;
}

const lightLinkStyleRuntime: ComponentStyleRuntime = {
  install: (tag, target, host, _freshShadow, meta) => installConfiguredMountedStyles(
    tag,
    target,
    host,
    meta.lp ? COMPONENT_LAZY_OWNER : 0,
  ),
};

function registerLightLinkStyles(
  value: unknown,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  return prepareLightComponentLinks(registerComponentStyleCatalog(value), resident);
}

/** Install only the Document-level Link stylesheet engine (`--dom light --css link`). */
export function installLightLinkStylesRuntime(): void {
  setActiveStyleOps(true);
  installComponentStyleRuntime(lightLinkStyleRuntime);
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources = prepareLightLinkRoots;
    window.__webuiPreloadStyles = preloadLightLinkStyles;
    window.__webuiDocumentLinks = documentLinks;
    window.__webuiRegisterComponentStyles = registerLightLinkStyles;
  }
}
