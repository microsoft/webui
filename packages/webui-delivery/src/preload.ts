// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Speculative prefetch — preloads route partials and warms discovered route
 * assets (CSS, lazy packs, and component JS modules) on link hover
 * (`pointermove`) and keyboard focus (`focusin`) so click/activation avoids
 * chained RTTs on high-latency links.
 */

import {
  focusPreloadPath,
  pointerPreloadPath,
  appendWarmLink,
  resolveAssetUrl,
  warmFromLinkHeader,
  type TrackedWarmLink,
} from './preload-path.js';
import { PreparedRoutePreload, type PreparedRoutePreloadOptions } from './prepared-preload.js';
import { ensureComponentLoaded } from './loaders.js';
import type { PartialResponse } from './cache.js';
import type { StreamingPartialResponse } from './streaming.js';
import { cancelDeferredStream, startDeferredStream } from './partial-response.js';

const TEMPLATES_REGISTERED_EVENT = 'webui:templates-registered';
const noop = (): void => {};

/** One intent policy, optionally prepared before application activation and adopted at start. */
export interface RoutePreload {
  readonly prepared: PreparedRoutePreload | undefined;
  prepare(): void;
  destroy(): void;
  install(context: PreloadContext): () => void;
}

/** Select intent preloading; call prepare() only to preload before router startup. */
export function routePreload(options: PreparedRoutePreloadOptions = {}): RoutePreload {
  let prepared: PreparedRoutePreload | undefined;
  let active: (() => void) | undefined;
  const destroy = (): void => {
    active?.();
    active = undefined;
    prepared?.destroy();
    prepared = undefined;
  };
  return {
    get prepared() { return prepared; },
    prepare() {
      if (active) throw new Error('[Router] Prepare intent preloading before router.start(), not after it.');
      prepared ??= new PreparedRoutePreload(options);
    },
    destroy,
    install(context) {
      if (active) throw new Error('[Router] A preload policy is already installed.');
      prepared?.detach();
      active = setupPreloadListeners(context);
      return destroy;
    },
  };
}

/** Context needed by preload listeners to interact with router state. */
export interface PreloadContext {
  readonly basePath: string;
  readonly excludePaths: string[];
  readonly currentRequestPath: string;
  readonly inventory?: string;
  readonly loaders?: Record<string, () => Promise<unknown>>;
  readonly loaderPromises?: Map<string, Promise<void>>;
  hasCache(requestPath: string): boolean;
  storeCache(
    requestPath: string,
    data: PartialResponse & { inventory?: string },
    preload: boolean,
    streaming: boolean,
  ): void;
  fetchPartial(
    requestPath: string,
    signal: AbortSignal,
    speculative: boolean,
    onResponse?: (response: Response) => void,
  ): Promise<StreamingPartialResponse | null>;
}

interface PreloadTemplateMeta {
  readonly d?: readonly string[];
  readonly lp?: Readonly<Record<string, string>>;
  readonly lc?: Readonly<Record<string, readonly string[]>>;
  readonly c?: ReadonlyArray<readonly [unknown, string | number, unknown, number?]>;
  readonly b?: ReadonlyArray<{
    readonly c?: ReadonlyArray<readonly [unknown, string | number, unknown, number?]>;
  }>;
}

/**
 * Register delegated `pointermove` and `focusin` listeners that speculatively
 * fetch the partial response for internal links and prewarm route CSS, lazy
 * packs, and component JS modules.
 *
 * Returns a cleanup function to remove the listeners.
 */
export function setupPreloadListeners(ctx: PreloadContext): () => void {
  let preloadController: AbortController | null = null;
  let preloadGeneration = 0;
  let preloadPath: string | null = null;
  const warmLinks = new Map<string, TrackedWarmLink>();

  const releaseWarmLink = (key: string): void => {
    const entry = warmLinks.get(key);
    if (!entry) return;
    clearTimeout(entry.timer);
    warmLinks.delete(key);
    entry.link.remove();
  };

  // Start JS module, CSS closure, and lazy-pack warming synchronously as soon
  // as registerTemplatesAndStyles() announces newly delivered templates — in
  // parallel with stylesheet readiness rather than waiting behind it.
  const onTemplatesRegistered = (event: Event): void => {
    if (!preloadPath || !preloadController || preloadController.signal.aborted) return;
    const templates = (event as CustomEvent<{ templates?: Record<string, unknown> }>)
      .detail?.templates;
    if (!templates) return;
    warmDiscoveredAssets(undefined, templates, ctx, warmLinks, releaseWarmLink);
  };

  const schedulePreload = (requestPath: string | null): void => {
    if (!requestPath || requestPath === preloadPath) return;

    // Skip if already on this path or already cached for it
    if (requestPath === ctx.currentRequestPath) return;
    if (ctx.hasCache(requestPath)) return;

    // Abort any in-flight speculative fetch and start a new one
    preloadController?.abort();
    const controller = new AbortController();
    preloadController = controller;
    preloadPath = requestPath;
    const gen = ++preloadGeneration;

    ctx.fetchPartial(requestPath, controller.signal, true, response => {
      if (gen === preloadGeneration && !controller.signal.aborted) {
        warmFromLinkHeader(response, warmLinks, releaseWarmLink);
      }
    })
      .then(async data => {
        // Only cache if this is still the latest preload request
        if (data && gen === preloadGeneration && !controller.signal.aborted) {
          warmDiscoveredAssets(data.chain, data.templates, ctx, warmLinks, releaseWarmLink);
          ctx.storeCache(
            requestPath,
            data,
            true,
            data._deferredStream === true,
          );
        }
        if (!data?._deferredStream) return;

        if (gen === preloadGeneration && !controller.signal.aborted) {
          startDeferredStream(data);
        } else {
          await cancelDeferredStream(data);
        }
      })
      .catch(noop) // Speculative — silently discard errors
      .finally(() => {
        if (gen === preloadGeneration) {
          preloadPath = null;
          preloadController = null;
        }
      });
  };

  const onPointerMove = (e: PointerEvent): void => {
    schedulePreload(pointerPreloadPath(e, ctx.basePath, ctx.excludePaths));
  };

  const onFocusIn = (e: FocusEvent): void => {
    schedulePreload(focusPreloadPath(e, ctx.basePath, ctx.excludePaths));
  };

  document.addEventListener('pointermove', onPointerMove);
  document.addEventListener('focusin', onFocusIn);
  const canListenWindow =
    typeof window !== 'undefined' && typeof window.addEventListener === 'function';
  if (canListenWindow) {
    window.addEventListener(TEMPLATES_REGISTERED_EVENT, onTemplatesRegistered);
  }
  return () => {
    document.removeEventListener('pointermove', onPointerMove);
    document.removeEventListener('focusin', onFocusIn);
    if (canListenWindow) {
      window.removeEventListener(TEMPLATES_REGISTERED_EVENT, onTemplatesRegistered);
    }
    preloadController?.abort();
    for (const key of [...warmLinks.keys()]) releaseWarmLink(key);
  };
}

function warmDiscoveredAssets(
  chain: PartialResponse['chain'],
  delivered: Record<string, unknown> | undefined,
  ctx: PreloadContext,
  warmLinks: Map<string, TrackedWarmLink>,
  releaseWarmLink: (key: string) => void,
): void {
  if ((document as { prerendering?: boolean }).prerendering) return;

  const tags = new Set<string>();
  if (chain) {
    for (let i = 0; i < chain.length; i++) {
      const component = chain[i].component;
      if (component) tags.add(component);
    }
  }
  if (delivered) {
    const keys = Object.keys(delivered);
    for (let i = 0; i < keys.length; i++) tags.add(keys[i]);
  }
  const registry = (window.__webui as { templates?: Record<string, unknown> } | undefined)?.templates;
  const initialTags = [...tags];
  for (let i = 0; i < initialTags.length; i++) {
    const meta = (delivered?.[initialTags[i]] ?? registry?.[initialTags[i]]) as
      | PreloadTemplateMeta
      | undefined;
    const deps = meta?.d;
    if (deps) {
      for (let j = 0; j < deps.length; j++) tags.add(deps[j]);
    }
  }
  if (tags.size === 0) return;
  const roots = [...tags];

  // 1. Prewarm route & direct-dependency component JS modules (never runs static loader()).
  if (ctx.loaders && ctx.loaderPromises) {
    for (let i = 0; i < roots.length; i++) {
      void ensureComponentLoaded(roots[i], ctx.loaders, ctx.loaderPromises).catch(noop);
    }
  }

  // 2. Prewarm non-resident Link stylesheets at low priority without applying them.
  warmRouteStyles(roots);

  // 3. Prewarm eager/idle lazy template packs (`lp` / `lc`) declared on route templates.
  warmRouteLazyPacks(roots, delivered, registry, warmLinks, releaseWarmLink);
}

function warmRouteStyles(roots: readonly string[]): void {
  const docLinks = window.__webui?.documentLinkRoot
    ? window.__webuiDocumentLinks?.(document, true)
    : undefined;
  if (docLinks) {
    const { catalog, byId } = docLinks;
    let hrefs: Set<string> | undefined;
    for (let i = 0; i < roots.length; i++) {
      const closure = catalog.closures.get(roots[i]);
      if (!closure) continue;
      for (let j = 0; j < closure.length; j++) {
        const id = closure[j];
        if (byId.has(id)) continue;
        const resource = catalog.resources.get(id);
        if (resource?.kind === 'link') {
          (hrefs ??= new Set()).add(resource.href);
        } else if (!resource) {
          for (const [chunkId, chunk] of catalog.resources) {
            if (chunk.kind === 'link' && chunk.members?.includes(id)) {
              if (!byId.has(chunkId)) (hrefs ??= new Set()).add(chunk.href);
              break;
            }
          }
        }
      }
    }
    if (hrefs) window.__webuiPreloadStyles?.([...hrefs], 'low');
    return;
  }
  window.__webuiPrepareResources?.(roots, 'low');
}

function warmRouteLazyPacks(
  roots: readonly string[],
  delivered: Record<string, unknown> | undefined,
  registry: Record<string, unknown> | undefined,
  warmLinks: Map<string, TrackedWarmLink>,
  releaseWarmLink: (key: string) => void,
): void {
  if ((navigator as { connection?: { saveData?: boolean } }).connection?.saveData) return;
  const prefetchLazy = window.__webuiPrefetchLazy;
  const visited = new Set<string>(roots);
  const queue = [...roots];
  for (let i = 0; i < queue.length; i++) {
    const meta = (delivered?.[queue[i]] ?? registry?.[queue[i]]) as PreloadTemplateMeta | undefined;
    if (!meta) continue;
    const deps = meta.d;
    if (deps) {
      for (let j = 0; j < deps.length; j++) {
        if (!visited.has(deps[j])) {
          visited.add(deps[j]);
          queue.push(deps[j]);
        }
      }
    }
    if (!meta.lp) continue;
    const blocks = meta.b;
    for (let b = -1; b < (blocks?.length ?? 0); b++) {
      const conds = b < 0 ? meta.c : blocks![b].c;
      if (!conds) continue;
      for (let c = 0; c < conds.length; c++) {
        const region = conds[c][1];
        const trigger = conds[c][3];
        if (typeof region !== 'string' || (trigger !== 3 && trigger !== 2)) continue;
        const url = meta.lp[region];
        if (!url) continue;
        const styles = meta.lc?.[region];
        if (prefetchLazy) {
          prefetchLazy(region, url, styles);
        } else if (!registry?.[region]) {
          if (styles?.length) window.__webuiPreloadStyles?.(styles, 'low');
          appendWarmLink('fetch', resolveAssetUrl(url), warmLinks, releaseWarmLink);
        }
      }
    }
  }
}
