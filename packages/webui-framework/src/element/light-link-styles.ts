// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Lightweight Document-only Link stylesheet strategy (`--dom light --css link`).
 *
 * Installs and orders `<link rel="stylesheet">` elements in `document.head`,
 * deduplicates against already-installed `<head>` stylesheets, and warms
 * route/lazy stylesheets without bundling Shadow DOM FOUC guards, ResourceTiming
 * checks, CSSOM sheet promotion, inline `<style>` harvesting, or CSS Module loaders.
 */

import { resolveAsset } from '../asset-base.js';
import type { ComponentStyles } from './style-catalog.js';
import { aotRegistry } from './dom.js';
import {
  awaitPreloadLink,
  collectRootLinkHrefs,
  collectStyleLinkHrefs,
  createNonced,
  documentLinks,
  enableLinkCommon,
} from './style-common.js';
import { enableLinkStyleEngine } from './styles.js';

export { documentLinks } from './style-common.js';

const lightPreloads = new Set<string>();

function toUrl(href: string, base?: URL): URL | undefined {
  try { return new URL(href, base); } catch { return; }
}

/** Lightweight preload/warming hints for Light-DOM Link builds (`routePreload`, lazy packs). */
export function preloadLightLinkStyles(
  hrefs: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  const head = typeof document < 'u' && document.head;
  if (!head) return;
  const base = toUrl(document.baseURI);
  const present = new Set<string>();
  if (head.children) {
    for (const el of head.children as unknown as HTMLLinkElement[]) {
      const r = el.href && el.rel?.toLowerCase();
      if ((r === 'stylesheet' && !el.disabled && el.media !== 'not all')
        || (r === 'preload' && el.as === 'style')) {
        present.add(toUrl(el.href, base)?.href ?? el.href);
      }
    }
  }
  const low = priority === 'low';
  let pending: Promise<void>[] | undefined;
  for (const raw of hrefs) {
    if (!raw) continue;
    const href = resolveAsset(raw, document);
    const u = toUrl(href, base);
    const key = u?.href ?? href;
    if (present.has(key) || lightPreloads.has(key)) continue;
    if (low && (base ? u?.origin !== base.origin : !!u || (href[0] === '/' && href[1] === '/'))) continue;
    lightPreloads.add(key);
    const link = createNonced(document, 'link');
    link.rel = low ? 'stylesheet' : 'preload';
    if (low) link.media = 'not all';
    else link.as = 'style';
    link.href = href;
    if (priority) link.fetchPriority = priority;
    (pending ??= []).push(awaitPreloadLink(link, () => {
      lightPreloads.delete(key);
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
  return hrefs && preloadLightLinkStyles(hrefs, priority);
}

export function prepareLightComponentLinks(
  styles: ComponentStyles,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  const hrefs = collectStyleLinkHrefs(styles, resident);
  return hrefs && preloadLightLinkStyles(hrefs);
}

/** Install only the Document-level Link stylesheet engine (`--dom light --css link`). */
export function installLightLinkStylesRuntime(): void {
  const runtime = enableLinkStyleEngine(enableLinkCommon(), prepareLightComponentLinks);
  runtime.ps ??= prepareLightComponentLinks;
  if (typeof window < 'u' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources ??= prepareLightLinkRoots;
    window.__webuiPreloadStyles ??= preloadLightLinkStyles;
    window.__webuiDocumentLinks = documentLinks;
    (window as { __webuiHasShadow?: (tag: string) => boolean }).__webuiHasShadow ??= (tag: string) => Boolean(aotRegistry.get(tag)?.sd);
  }
}
