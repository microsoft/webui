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
import type { ComponentStyles } from './style-catalog.js';
import { aotRegistry } from './dom.js';
import {
  awaitPreloadLink,
  collectRootLinkHrefs,
  collectStyleLinkHrefs,
  documentLinks,
  enableLinkCommon,
} from './style-common.js';
import { enableLinkStyleEngine } from './styles.js';

export { documentLinks } from './style-common.js';

const lightPreloads = new Set<string>();

/** Lightweight preload hints for Light-DOM Link builds (`routePreload`, lazy packs). */
export function preloadLightLinkStyles(
  hrefs: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  if (typeof document > 'u' || !document.head) return;
  let pending: Promise<void>[] | undefined;
  for (const raw of hrefs) {
    const href = resolveAsset(raw, document);
    if (lightPreloads.has(href)) continue;
    lightPreloads.add(href);
    const link = document.createElement('link');
    link.rel = 'preload';
    link.as = 'style';
    link.href = href;
    if (priority) link.fetchPriority = priority;
    (pending ??= []).push(awaitPreloadLink(link, () => {
      lightPreloads.delete(href);
      link.remove();
    }));
  }
  return pending && Promise.all(pending).then(() => {});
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

/** Install only the Document-level Link stylesheet engine (`--dom light --css link`). */
export function installLightLinkStylesRuntime(): void {
  const runtime = enableLinkStyleEngine(enableLinkCommon(), prepareLightComponentLinks);
  runtime.ps ??= prepareLightComponentLinks;
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources ??= prepareLightLinkRoots;
    window.__webuiPreloadStyles ??= preloadLightLinkStyles;
    window.__webuiDocumentLinks = documentLinks;
    (window as { __webuiHasShadow?: (tag: string) => boolean }).__webuiHasShadow ??= (tag: string) => Boolean(aotRegistry.get(tag)?.sd);
  }
}
