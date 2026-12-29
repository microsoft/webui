// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Speculative prefetch — preloads route partials and warms discovered route
 * assets (CSS and component JS modules) on link hover (`pointermove`) and
 * keyboard focus (`focusin`) so click/activation avoids chained RTTs on
 * high-latency links.
 */

import {
  focusPreloadPath,
  pointerPreloadPath,
  warmFromLinkHeader,
  warmServiceWorkerRoute,
  type TrackedWarmLink,
} from './preload-path.js';
import { PreparedRoutePreload, type PreparedRoutePreloadOptions } from './prepared-preload.js';
import { ensureComponentLoaded } from './loaders.js';
import type { PartialResponse } from './cache.js';
import type { StreamingPartialResponse } from './streaming.js';
import { cancelDeferredStream, startDeferredStream } from './partial-response.js';

const noop = (): void => {};

/** One intent policy, optionally prepared before application activation and adopted at start. */
export interface RoutePreload {
  readonly prepared: PreparedRoutePreload | undefined;
  prepare(): void;
  /** Explicitly notify an active Service Worker to warm route shards (`webui:warm-route`). */
  warm(path: string): void;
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
    warm(path: string) {
      warmServiceWorkerRoute(path, window.__webui?.buildId);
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
  readonly loaders?: Record<string, () => Promise<unknown>>;
  readonly loaderPromises?: Map<string, Promise<void>>;
  hasCache(requestPath: string): boolean;
  storeCache(
    requestPath: string,
    data: PartialResponse,
    preload: boolean,
    streaming: boolean,
  ): void;
  fetchPartial(
    requestPath: string,
    signal: AbortSignal,
    speculative: boolean,
    onResponse?: (response: Response) => void,
    onMetadata?: (data: PartialResponse) => void,
  ): Promise<StreamingPartialResponse | null>;
}

/**
 * Register delegated `pointermove` and `focusin` listeners that speculatively
 * fetch the partial response for internal links and prewarm route CSS and
 * component JS modules.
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
    let warmed = false;

    const warmOnce = (data: PartialResponse): void => {
      if (warmed || gen !== preloadGeneration || controller.signal.aborted) return;
      warmed = true;
      warmDiscoveredAssets(data.chain, ctx);
    };

    ctx.fetchPartial(
      requestPath,
      controller.signal,
      true,
      response => {
        if (gen === preloadGeneration && !controller.signal.aborted) {
          warmFromLinkHeader(response, warmLinks, releaseWarmLink);
        }
      },
      warmOnce,
    )
      .then(async data => {
        // Only cache if this is still the latest preload request
        if (data && gen === preloadGeneration && !controller.signal.aborted) {
          warmOnce(data);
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
  return () => {
    document.removeEventListener('pointermove', onPointerMove);
    document.removeEventListener('focusin', onFocusIn);
    preloadController?.abort();
    for (const key of [...warmLinks.keys()]) releaseWarmLink(key);
  };
}

function warmDiscoveredAssets(
  chain: PartialResponse['chain'],
  ctx: PreloadContext,
): void {
  if ((document as { prerendering?: boolean }).prerendering || !chain?.length) return;

  const routeTags = new Set<string>();
  for (let i = 0; i < chain.length; i++) {
    const component = chain[i].component;
    if (component) routeTags.add(component);
  }
  if (routeTags.size === 0) return;

  const roots = [...routeTags];

  // 1. Prewarm route component JS modules (never runs static loader()).
  if (ctx.loaders && ctx.loaderPromises) {
    for (let i = 0; i < roots.length; i++) {
      void ensureComponentLoaded(roots[i], ctx.loaders, ctx.loaderPromises).catch(noop);
    }
  }

  // 2. Prewarm non-resident Link stylesheets at low priority without applying them.
  warmRouteStyles(roots);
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
