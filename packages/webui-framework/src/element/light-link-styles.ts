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
import { COMPONENT_LAZY_OWNER, listenLink } from './sheet-adopt.js';
import {
  catalogFor,
  registerComponentStyleCatalog,
  type ComponentStyles,
} from './style-catalog.js';
import { documentLinks, readNonce } from './style-common.js';
import { installComponentStyleRuntime, type ComponentStyleRuntime } from './style-runtime.js';
import { installConfiguredMountedStyles, setActiveStyleOps } from './styles.js';

export { documentLinks } from './style-common.js';

const LIGHT_PRELOAD_TTL_MS = 3_000;
let lightPreloads: Map<string, HTMLLinkElement> | undefined;

/** Lightweight preload hints for Light-DOM Link builds (`routePreload`, lazy packs). */
export function preloadLightLinkStyles(
  hrefs: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  if (typeof document === 'undefined' || !document.head || hrefs.length === 0) return undefined;
  const nonce = readNonce(document);
  const preloads = lightPreloads ??= new Map();
  let pending: Promise<void>[] | undefined;
  for (let i = 0; i < hrefs.length; i++) {
    const resolved = resolveAsset(hrefs[i], document);
    if (preloads.has(resolved)) continue;
    const link = document.createElement('link');
    link.rel = 'preload';
    link.as = 'style';
    link.href = resolved;
    if (priority) link.fetchPriority = priority;
    if (nonce) link.nonce = nonce;
    preloads.set(resolved, link);
    let done = false;
    const promise = new Promise<void>(resolve => {
      const cleanup = (): void => {
        if (done) return;
        done = true;
        listenLink(link, cleanup, true);
        clearTimeout(timer);
        if (preloads.get(resolved) === link) preloads.delete(resolved);
        link.remove();
        resolve();
      };
      const timer = setTimeout(cleanup, LIGHT_PRELOAD_TTL_MS);
      listenLink(link, cleanup);
    });
    document.head.appendChild(link);
    (pending ??= []).push(promise);
  }
  return pending ? Promise.all(pending).then(() => {}) : undefined;
}

export function prepareLightLinkRoots(
  roots: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  const catalog = catalogFor(document);
  let hrefs: Set<string> | undefined;
  for (let i = 0; i < roots.length; i++) {
    const closure = catalog.closures.get(roots[i]);
    if (!closure) continue;
    for (let j = 0; j < closure.length; j++) {
      const resource = catalog.resources.get(closure[j]);
      if (resource?.kind === 'link') (hrefs ??= new Set()).add(resource.href);
    }
  }
  return hrefs ? preloadLightLinkStyles([...hrefs], priority) : undefined;
}

export function prepareLightComponentLinks(
  styles: ComponentStyles,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  const existing = resident?.();
  let hrefs: string[] | undefined;
  for (const id in styles.resources) {
    if (!Object.hasOwn(styles.resources, id)) continue;
    if (existing?.has(id)) continue;
    const resource = styles.resources[id];
    if (resource.kind === 'link') (hrefs ??= []).push(resource.href);
  }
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
