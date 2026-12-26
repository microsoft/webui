// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Core router orchestrator — intercepts navigations and activates/deactivates
 * `<webui-route>` elements. The Navigation API is used when the host grants
 * interception; otherwise `fallback-navigation.ts` reproduces the same contract
 * with `history.pushState` and `popstate`.
 *
 * Heavy lifting is delegated to extracted modules:
 * - cache.ts      — NavigationCache (LRU + tag invalidation)
 * - templates.ts  — template & CSS registration
 * - streaming.ts  — NDJSON streaming reader
 * - actions.ts    — form interception (mutation actions)
 * - pending.ts    — pending/error boundary UI
 * - preload.ts    — speculative prefetch on hover
 * - loaders.ts    — lazy component loading & route loaders
 * - chain.ts      — route chain building & reconciliation
 * - route-boundary.ts — destination boundary hint selection
 */

import { buildNavigationTarget, prependBasePath } from './navigation-path.js';

declare const __WEBUI_DEV__: boolean;
import {
  canInterceptNavigations,
  fallbackPush,
  setupFallbackNavigation,
} from './fallback-navigation.js';
import { isStateful } from './types.js';
import { RouteLinks } from './route-links.js';
import type { RouterConfig, NavigationEvent } from './types.js';
import { ResourceRequest, resourceHeaders, validateTimeout, DEFAULT_TIMEOUT_MS } from './request.js';
import { jsonTransport } from './transport.js';
import { readStreamingPartial } from './streaming.js';
import { acceptInventory, acceptStyleInventory, clearInventory, inventoryEpoch } from './inventory.js';
import { loadRuntimeBootstrap } from './runtime-bootstrap.js';
import type { NavigationTarget } from './navigation-path.js';
import {
  ROUTE_SELECTOR,
  hasState,
  parseQuery,
  filterQuery,
  activateRoute,
  deactivateRoute,
  applyParamsAndQuery,
  applyParamsQueryState,
  setRouteMeta,
  getRouteMeta,
  mountedRouteComponent,
  clearRouteContent,
  WebUIRouteElement,
} from './route-element.js';

import type { PartialResponse, RouteChainEntry } from './cache.js';
import type { PendingState } from './pending.js';
import type {
  PreparedRoutePreload,
  RawPreloadedPartial,
} from './prepared-preload.js';
import {
  fetchComponentTemplates,
  notifyTemplatesRegistered,
  registerInitialTemplatesAndStyles,
  waitForTemplateReadiness,
} from './templates.js';
import type { StreamingContext } from './streaming.js';
import {
  cancelDeferredStream,
  hasDeferredStream,
  startDeferredStream,
  type StreamingPartialResponse,
} from './partial-response.js';
import { ensureComponentLoaded, resolveLoaders, LOADER_FAILED } from './loaders.js';
import {
  buildChainFromSSR,
  findChangeLevel,
  findOrCreateRouteElement,
  rebindMissingChainElements,
  sameRouteDeclaration,
} from './chain.js';

export { parseQuery, filterQuery, WebUIRouteElement };

const SSR_PRELOAD_SELECTOR = 'link[data-webui-ssr-preload]';

type RouterRuntimeGlobal = WebUIRuntimeGlobal & {
  templates?: Record<string, unknown>;
};

interface PartialReadResult {
  readonly data: StreamingPartialResponse | null;
  readonly hasDeferredReader: boolean;
}

interface PartialReadOptions {
  speculative?: boolean;
  epoch?: number;
  onResponse?: (response: Response) => void;
  onMetadata?: (data: PartialResponse) => void;
}

export class WebUIRouter {
  private config: RouterConfig = {};
  private timeoutMs = DEFAULT_TIMEOUT_MS;
  private started = false;
  private cleanupFns: Array<() => void> = [];
  private isInitialNavigation = true;
  private loaders: Record<string, () => Promise<unknown>> = {};
  private loaderPromises = new Map<string, Promise<void>>();
  private activeChain: RouteChainEntry[] = [];
  private routeLinks?: RouteLinks;
  private basePath = '';
  /** O(1) lookup sets backed by the global arrays — kept in sync. */
  private cssSet = new Set<string>();
  private navGeneration = 0;
  private currentRequestPath = '/';
  private navCache: import('./cache.js').NavigationCache | null = null;
  private preparedPreload: PreparedRoutePreload | null = null;
  private actionController: AbortController | null = null;
  private deferredReader: Promise<void> | null = null;
  private cancelLateStartup: ((supersede?: boolean) => void) | null = null;
  private deferredGeneration = 0;
  private partialControllers = new Set<AbortController>();
  private partialCleanups = new WeakMap<AbortController, () => void>();
  private boundaryGeneration = 0;
  private pending: PendingState | null = null;
  private pendingTimer: ReturnType<typeof setTimeout> | null = null;
  private excludePaths: string[] = [];
  private loadPromises = new Map<string, Promise<void>>();
  private ssrPreloadsCleared = false;
  private documentNavigationUrl: string | null = null;
  /** True when the host grants `NavigateEvent.intercept()`; see fallback-navigation.ts. */
  private nativeInterception = false;
  private startupNavigation: Promise<void> | null = null;

  /** The component tag of the currently active leaf route. */
  get activeComponent(): string {
    const leaf = this.activeChain[this.activeChain.length - 1];
    return leaf?.component ?? '';
  }

  private pendingState(): PendingState {
    if (this.pending) return this.pending;
    const create = this.config.boundaries?.create;
    if (!create) throw new Error('[Router] Route boundaries require the boundaries capability.');
    return this.pending = create();
  }

  private clearPendingTimer(): void {
    if (this.pendingTimer) {
      clearTimeout(this.pendingTimer);
      this.pendingTimer = null;
    }
  }

  private abortPartialRequests(): void {
    for (const controller of this.partialControllers) {
      controller.abort();
      this.releasePartialRequest(controller);
    }
    this.partialControllers.clear();
  }

  private releasePartialRequest(controller: AbortController): void {
    this.partialControllers.delete(controller);
    this.partialCleanups.get(controller)?.();
    this.partialCleanups.delete(controller);
  }

  private trackPartialRequest(controller: AbortController, cleanup: () => void): void {
    this.partialControllers.add(controller);
    const release = (): void => this.releasePartialRequest(controller);
    controller.signal.addEventListener('abort', release, { once: true });
    this.partialCleanups.set(controller, () => {
      controller.signal.removeEventListener('abort', release);
      cleanup();
    });
  }

  private invalidateBoundaryState(expectedGeneration?: number): number | null {
    if (
      expectedGeneration !== undefined &&
      expectedGeneration !== this.boundaryGeneration
    ) {
      return null;
    }
    const generation = ++this.boundaryGeneration;
    this.clearPendingTimer();
    this.pending?.clearElements();
    if (generation === this.boundaryGeneration) this.routeLinks?.clearBoundary();
    return generation === this.boundaryGeneration ? generation : null;
  }

  private destroyPending(): void {
    this.clearPendingTimer();
    this.pending?.destroy();
    this.pending = null;
  }

  /** The bound params of the currently active leaf route. */
  get activeParams(): Record<string, string> {
    const leaf = this.activeChain[this.activeChain.length - 1];
    return leaf?.params ?? {};
  }

  /** Start the router. Lazily registers the `<webui-route>` custom element. */
  start(config: RouterConfig = {}): void {
    if (this.started) throw new Error('[Router] Routing is already started. Destroy it before starting with another configuration.');
    this.started = true;
    try {
      this.initialize(config);
    } catch (error) {
      this.destroy();
      throw error;
    }
  }

  private initialize(config: RouterConfig): void {
    this.validateCapabilities(config);
    this.config = { ...config };
    this.timeoutMs = config.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    validateTimeout(this.timeoutMs);
    this.loaders = config.loaders ?? {};
    this.basePath = document.querySelector('base')?.getAttribute('href')?.replace(/\/+$/, '') ?? '';
    this.excludePaths = config.excludePaths ?? [];
    this.preparedPreload = config.preload?.prepared ?? null;
    this.preparedPreload?.detach();
    this.navCache = config.cache ?? null;

    if (!customElements.get(ROUTE_SELECTOR)) {
      customElements.define(ROUTE_SELECTOR, WebUIRouteElement);
    }

    loadRuntimeBootstrap();

    // Normalize window.__webui — ensure it exists with sensible defaults.
    // Serves as the single source of truth for SSR metadata.
    if (!window.__webui) window.__webui = {};
    const meta = window.__webui as RouterRuntimeGlobal;
    // Ensure sub-fields exist
    if (!meta.inventory) meta.inventory = '';
    if (!meta.nonce) meta.nonce = '';
    if (!meta.css) meta.css = [];
    if (
      (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) &&
      !(meta as { __th?: number }).__th &&
      Array.isArray(meta.chain) &&
      meta.templates
    ) {
      const tmpl = meta.templates as Record<string, { th?: number } | undefined>;
      const excl = (meta as { templateHostExclusions?: Set<string> }).templateHostExclusions;
      for (const entry of meta.chain as Array<{ component?: string }>) {
        const tag = entry?.component;
        if (
          tag &&
          tmpl[tag]?.th &&
          !this.loaders[tag] &&
          !excl?.has(tag) &&
          (typeof customElements > 'u' || !customElements.get(tag))
        ) {
          throw new Error(
            `[WebUI] Pass { staticHosts } to startRuntime() before mounting scriptless <${tag}>.`,
          );
        }
      }
    }
    if (!meta.styles) meta.styles = [];
    if (!meta.templates) meta.templates = {};
    if (!meta.templateHostExclusions) meta.templateHostExclusions = new Set();
    const loaderTags = Object.keys(this.loaders);
    for (let i = 0; i < loaderTags.length; i++) {
      meta.templateHostExclusions.add(loaderTags[i]);
    }

    this.installDocumentTransitionOverride();

    // Build the router's O(1) CSS URL lookup, then free its source array.
    // Keep `styles`: the framework lazily consumes those SSR Module specifiers
    // when it initializes the per-Document import-map deduplication set.
    for (const href of meta.css) this.cssSet.add(href);
    delete meta.css;

    // The Navigation API cannot intercept navigations on non-HTTP schemes,
    // so desktop shells fall back to pushState/popstate interception.
    this.nativeInterception = canInterceptNavigations();

    if (this.nativeInterception) {
      const nav = window.navigation;
      const handler = (event: NavigateEvent) => {
        if (this.documentNavigationUrl === event.destination.url) {
          this.documentNavigationUrl = null;
          return;
        }
        if (!event.canIntercept || event.hashChange) return;
        const url = new URL(event.destination.url);
        if (url.origin !== location.origin) return;
        const pathname = url.pathname;
        for (let i = 0; i < this.excludePaths.length; i++) {
          if (pathname.startsWith(this.excludePaths[i])) return;
        }
        event.intercept({
          handler: async () => {
            try {
              this.cancelLateStartup?.(true);
              await this.handleNavigation(buildNavigationTarget(url, this.basePath), event.signal);
            } catch (err) {
              if (err instanceof DOMException && err.name === 'AbortError') return;
              console.error('[Router] Navigation error:', err);
            }
          },
        });
      };
      nav.addEventListener('navigate', handler);
      this.cleanupFns.push(() => nav.removeEventListener('navigate', handler));
    } else {
      const self = this;
      this.cleanupFns.push(setupFallbackNavigation({
        get excludePaths() { return self.excludePaths; },
        navigate: (url, signal) => {
          this.cancelLateStartup?.(true);
          return this.handleNavigation(buildNavigationTarget(url, this.basePath), signal);
        },
      }));
    }

    if (config.preload) {
      const self = this;
      const cache = this.navCache!;
      this.cleanupFns.push(config.preload.install({
          basePath: this.basePath,
          excludePaths: this.excludePaths,
          get currentRequestPath() { return self.currentRequestPath; },
          loaders: this.loaders,
          loaderPromises: this.loaderPromises,
          hasCache: (p) => cache.has(p) || this.preparedPreload?.has(p) === true,
          storeCache: (p, d, pre, streaming) =>
            cache.store(p, d, pre, streaming),
          fetchPartial: (p, s, spec, onResp, onMeta) => {
            if (this.config.aotRoutes) void this.config.aotRoutes(p).catch(() => {});
            return this.fetchPartial(p, s, spec, onResp, onMeta);
          },
      }));
    }

    if (config.actions) {
      const selfAction = this;
      this.cleanupFns.push(config.actions({
        get activeChain() { return selfAction.activeChain; },
        get currentRequestPath() { return selfAction.currentRequestPath; },
        setActionController: (c) => { this.actionController = c; },
        invalidateTags: (tags) => this.invalidateTags(tags),
      }));
    }

    this.startInitialNavigation(meta);
  }

  private validateCapabilities(config: RouterConfig): void {
    if (config.cache && typeof config.cache.lookup !== 'function')
      throw new Error('[Router] Select a configured navigationCache() in start().');
    if (config.preload && (!config.cache || typeof config.preload.install !== 'function'))
      throw new Error('[Router] Select routePreload() with a configured navigationCache().');
    if (config.actions && typeof config.actions !== 'function')
      throw new Error('[Router] Select routeActions() in start().');
    if (config.transport && (typeof config.transport.read !== 'function' || !config.transport.accept))
      throw new Error('[Router] Select a valid partial transport in start().');
  }

  /** Navigate to a new path. */
  navigate(path: string): void {
    const fullPath = prependBasePath(path, this.basePath);
    if (this.nativeInterception) {
      window.navigation.navigate(fullPath);
    } else {
      fallbackPush(fullPath);
    }
  }

  /** Navigate back. */
  back(): void {
    if (this.nativeInterception) {
      window.navigation.back();
    } else {
      history.back();
    }
  }

  /** Invalidate all cache entries whose tags overlap with the given tags. */
  invalidateTags(tags: string[]): void {
    this.navCache?.invalidateTags(tags);
  }

  /** Invalidate cache entries by path, or all entries if no path is given. */
  invalidate(path?: string): void {
    this.navCache?.invalidate(path);
  }

  /**
   * Ensure one or more components' templates + CSS are loaded before use.
   * Batch-fetches missing templates from `/_webui/templates` in a single request.
   */
  async ensureLoaded(...tags: string[]): Promise<void> {
    if (tags.length === 0) return;
    const registry = (window.__webui as RouterRuntimeGlobal | undefined)?.templates;
    const retained = new Array<unknown>(tags.length);
    const missing: string[] = [];
    for (let i = 0; i < tags.length; i++) {
      const tag = tags[i];
      retained[i] = registry?.[tag] ?? window.__webuiRetainTemplate?.(tag);
      if (!retained[i] && !this.loadPromises.has(tag)) {
        missing.push(tag);
      }
    }

    const promises: Promise<void>[] = [];

    if (missing.length > 0) {
      const epoch = inventoryEpoch();
      const inv = window.__webui!.inventory!;
      const endpoint = this.config.templateEndpoint ?? '/_webui/templates';
      const fetchPromise = fetchComponentTemplates(
        missing,
        inv,
        endpoint,
        window.__webui!.nonce!,
        (inv, styles) => this.updateInventory(inv, epoch, styles),
      ).finally(() => {
        for (const tag of missing) {
          if (this.loadPromises.get(tag) === fetchPromise) this.loadPromises.delete(tag);
        }
      });
      for (const tag of missing) this.loadPromises.set(tag, fetchPromise);
      promises.push(fetchPromise);
    }

    for (const tag of tags) {
      const existing = this.loadPromises.get(tag);
      if (existing) promises.push(existing);
    }

    if (promises.length > 0) await Promise.all(promises);
    const current = (window.__webui as RouterRuntimeGlobal).templates ??= {};
    for (let i = 0; i < tags.length; i++) {
      const tag = tags[i];
      // The operation, not its registry object, owns resident entries across awaits.
      const template = current[tag] ?? retained[i] ?? window.__webuiRetainTemplate?.(tag);
      if (!template) {
        // FAST owns its declarative templates in the document, not this registry.
        if (!document.querySelector(`f-template[name="${tag}"]`)) {
          throw new Error(`[Router] Template <${tag}> is missing after loading. Check the component template endpoint and matching build.`);
        }
        continue;
      }
      current[tag] = template;
    }
  }

  /** Garbage-collect all cached templates to free memory. */
  gc(): void {
    const collect = window.__webuiCollectTemplates;
    if (collect) {
      const keep: string[] = [];
      for (const entry of this.activeChain) {
        if (entry.pendingComponent) keep.push(entry.pendingComponent);
        if (entry.errorComponent) keep.push(entry.errorComponent);
      }
      collect(keep);
      this.navCache?.clear();
      return;
    }
    const runtime = window.__webui as RouterRuntimeGlobal | undefined;
    const registry = runtime?.templates;
    if (registry) {
      if (!this.config.aotRoutes) {
        for (const template of Object.values(registry)) {
          if (template && typeof template === 'object') {
            throw new Error(
              '[Router] Template collection requires an ownership-aware cache adapter. ' +
              "Import your renderer's template-cache entry before component definitions.",
            );
          }
        }
      }
      for (const tag of Object.keys(registry)) {
        delete registry[tag];
      }
    }
    clearInventory();
    this.navCache?.clear();
  }

  /** Tear down. */
  destroy(): void {
    this.loaderPromises.clear();
    this.loadPromises.clear();
    this.loaders = {};
    this.activeChain = [];
    for (const fn of this.cleanupFns) fn();
    this.cleanupFns = [];
    this.started = false;
    this.ssrPreloadsCleared = false;
    this.documentNavigationUrl = null;
    this.nativeInterception = false;
    this.startupNavigation = null;
    this.cssSet.clear();
    this.routeLinks?.dispose();
    this.routeLinks = undefined;

    this.currentRequestPath = '/';
    this.navCache?.clear();
    this.navCache = null;
    this.preparedPreload?.destroy();
    this.preparedPreload = null;
    this.actionController?.abort();
    this.actionController = null;
    this.navGeneration++;
    this.invalidateBoundaryState();
    this.destroyPending();
    this.abortPartialRequests();
    this.deferredReader = null;
    this.config = {};
  }

  // ── Core Navigation ─────────────────────────────────────────────

  private adoptInitialChain(): void {
    const meta = window.__webui;
    if (!this.routeLinks && meta?.documentLinkRoot && window.__webuiDocumentLinks) {
      this.routeLinks = new RouteLinks(window.__webuiDocumentLinks(document), meta.documentLinkRoot, false);
    }
    this.activeChain = buildChainFromSSR();
    const links = this.routeLinks;
    if (links && this.activeChain.length) {
      links.activate(links.required(this.activeChain, false), this.activeChain);
    }
    if (meta && this.activeChain.length) {
      delete meta.chain;
    }
  }

  private hasPendingDocumentStream(): boolean {
    if (typeof document === 'undefined') return false;
    if (!document.querySelector?.('meta[name="webui-streaming"][content="1"]')) return false;
    return !(globalThis.performance?.getEntriesByName?.('webui:streaming:terminal').length);
  }

  private async handleNavigation(
    target: NavigationTarget,
    signal?: AbortSignal,
  ): Promise<void> {
    this.cancelLateStartup?.();
    const { requestPath } = target;
    this.currentRequestPath = requestPath;
    const query = parseQuery(requestPath);

    if (this.isInitialNavigation) {
      this.isInitialNavigation = false;
      const thisGen = ++this.navGeneration;
      this.adoptInitialChain();

      try {
        const tasks: Promise<unknown>[] = this.activeChain
          .filter(entry => entry.component)
          .map(entry => ensureComponentLoaded(entry.component, this.loaders, this.loaderPromises));
        if (this.config.aotRoutes) tasks.push(this.config.aotRoutes(requestPath));
        const results = await Promise.allSettled(tasks);
        const failed = results.find((r): r is PromiseRejectedResult => r.status === 'rejected');
        if (failed) throw failed.reason;
        if (thisGen !== this.navGeneration) return;

        const ssrFresh = this.config.ssrFresh !== false;
        const loaderStates = await resolveLoaders(this.activeChain, query, undefined, ssrFresh);
        if (thisGen !== this.navGeneration) return;

        // If the first streaming checkpoint arrived before descendant
        // `<webui-route>` elements parsed, rebind them once parsed before
        // applying initial loader state.
        if (
          this.activeChain.some(entry => !entry.el) &&
          typeof document !== 'undefined' &&
          document.readyState === 'loading' &&
          typeof document.addEventListener === 'function'
        ) {
          await new Promise<void>(resolve => {
            document.addEventListener('DOMContentLoaded', () => resolve(), { once: true });
          });
          if (thisGen !== this.navGeneration) return;
        }
        if (rebindMissingChainElements(this.activeChain) && this.routeLinks) {
          this.routeLinks.activate(
            this.routeLinks.required(this.activeChain, false),
            this.activeChain,
          );
        }

        for (const entry of this.activeChain) {
          const state = loaderStates.get(entry);
          if (state && state !== LOADER_FAILED && entry.el) {
            const compEl = entry.compEl ?? mountedRouteComponent(entry.el, entry.component);
            if (compEl) entry.compEl = compEl;
            if (compEl && isStateful(compEl)) {
              compEl.setState(state);
            }
          }
        }

        this.config.diagnostics?.(this.activeChain);
      } finally {
        // SSR state was consumed by framework $applySSRState() during
        // DOMContentLoaded — free it (or arm _rb) even if a soft navigation
        // superseded startup before loaders settled.
        const rt = window.__webui as (RouterRuntimeGlobal & { _sl?: number; _rb?: () => void }) | undefined;
        if (rt) {
          if (rt._sl) rt._rb = () => { if (!rt._sl) delete rt.state; };
          else delete rt.state;
          delete (rt as Record<string, unknown>).virtualSeeds;
        }
      }
    } else {
      this.isInitialNavigation = false;
      // While the initial streaming HTML response still has unresolved/parked
      // hosts, swapping an outlet would remove deferred-patch placeholders and
      // fail terminal validation; perform a real document navigation instead so
      // the browser cancels the open stream immediately.
      if (this.hasPendingDocumentStream()) {
        if (!signal?.aborted) this.navigateDocument(requestPath);
        return;
      }
      // Streaming SSR delivers `window.__webui.chain` on the first checkpoint,
      // which can arrive after an async application script called `router.start()`.
      if (!this.activeChain.length && window.__webui?.chain?.length) {
        this.adoptInitialChain();
      }
      this.clearSsrPreloads();
      this.actionController?.abort();
      this.actionController = null;
      const thisGen = ++this.navGeneration;
      const boundaryGen = this.invalidateBoundaryState();
      if (boundaryGen === null) return;

      try {
        if (thisGen !== this.navGeneration) return;
        this.abortPartialRequests();
        const navCache = this.navCache;
        if (thisGen !== this.navGeneration) return;
        navCache?.gc();

        let partialData: StreamingPartialResponse | null = null;
        const cached = navCache?.lookup(requestPath) ?? null;
        if (cached) {
          partialData = cached;
        } else {
          const pendingBoundary = this.config.boundaries?.pending(this.activeChain, requestPath);
          if (pendingBoundary && !pendingBoundary.keepAlive) {
            this.pendingTimer = setTimeout(() => {
              if (boundaryGen !== this.boundaryGeneration) return;
              this.pendingTimer = null;
              try {
                const pending = this.pendingState();
                if (
                  thisGen === this.navGeneration &&
                  boundaryGen === this.boundaryGeneration
                ) {
                  pending.mountPending(
                    pendingBoundary.component,
                    pendingBoundary.container,
                  );
                }
              } catch (error) {
                if (error instanceof DOMException && error.name === 'AbortError') return;
                console.error('[Router] Pending UI preparation failed:', error);
              }
            }, 150);
          }

          partialData =
            await this.takePreparedPartial(requestPath, signal)
            ?? await this.fetchPartial(requestPath, signal);

          if (!partialData && !signal?.aborted && thisGen === this.navGeneration) {
            const errorBoundary = this.config.boundaries?.error(this.activeChain, requestPath);
            if (errorBoundary) {
              const errorBoundaryGen = this.invalidateBoundaryState(boundaryGen);
              if (errorBoundaryGen === null) return;
              const pending = this.pendingState();
              if (
                thisGen !== this.navGeneration ||
                errorBoundaryGen !== this.boundaryGeneration
              ) {
                return;
              }
              pending.mountError(
                errorBoundary.component,
                {
                  error: 'Navigation failed',
                  status: 0,
                  path: requestPath,
                },
                errorBoundary.container,
              );
              return;
            }
            console.warn('[Router] Navigation fetch failed for:', requestPath);
            return;
          }
        }

        if (!partialData || signal?.aborted || thisGen !== this.navGeneration) {
          this.invalidateBoundaryState(boundaryGen);
          if (partialData) {
            await cancelDeferredStream(partialData);
          }
          this.preparedPreload?.release(requestPath);
          return;
        }

        if (partialData.path) {
          const requestPathname = requestPath.split('?')[0];
          if (partialData.path !== requestPathname && partialData.path !== requestPath) {
            console.warn(`[Router] Response path mismatch: expected ${requestPathname}, got ${partialData.path}`);
            this.invalidateBoundaryState(boundaryGen);
            await cancelDeferredStream(partialData);
            this.preparedPreload?.release(requestPath);
            return;
          }
        }

        if (!cached) {
          const isStreaming = hasDeferredStream(partialData);
          navCache?.store(requestPath, partialData, undefined, isStreaming);
          this.preparedPreload?.release(requestPath);
        }

        let committed = false;
        try {
          committed = await this.commitWithData(
            partialData,
            requestPath,
            query,
            thisGen,
            boundaryGen,
            signal,
          );
        } catch (error) {
          this.invalidateBoundaryState(boundaryGen);
          await cancelDeferredStream(partialData);
          if (!cached) navCache?.evict(requestPath);
          throw error;
        }
        if (!committed || signal?.aborted || thisGen !== this.navGeneration) {
          this.invalidateBoundaryState(boundaryGen);
          await cancelDeferredStream(partialData);
          if (!cached) navCache?.evict(requestPath);
          return;
        }
        startDeferredStream(partialData);
      } finally {
        this.invalidateBoundaryState(boundaryGen);
      }
    }

    const leaf = this.activeChain[this.activeChain.length - 1];
    const detail: NavigationEvent = {
      component: leaf?.component ?? '',
      params: leaf?.params ?? {},
      query,
      path: requestPath,
    };
    window.dispatchEvent(new CustomEvent('webui:route:navigated', { detail }));
  }

  // ── Fetch + Mount ──────────────────────────────────────────────

  private async fetchPartial(
    requestPath: string,
    signal?: AbortSignal,
    speculative?: boolean,
    onResponse?: (response: Response) => void,
    onMetadata?: (data: PartialResponse) => void,
  ): Promise<StreamingPartialResponse | null> {
    const epoch = inventoryEpoch();
    const fullPath = prependBasePath(requestPath, this.basePath);
    const headers = resourceHeaders((this.config.transport ?? jsonTransport).accept);

    const request = new ResourceRequest(signal, this.timeoutMs);
    const requestController = request.controller;
    if (!speculative) this.abortPartialRequests();
    this.trackPartialRequest(requestController, request.dispose);
    const requestSignal = request.signal;
    let hasDeferredReader = false;

    try {
      const resp = await fetch(fullPath, { headers, signal: requestSignal });
      const result = await this.readPartialResponse(
        resp,
        requestPath,
        requestController,
        requestSignal,
        { speculative, epoch, onResponse, onMetadata },
      );
      hasDeferredReader = result.hasDeferredReader;
      return result.data;
    } catch (error) {
      requestController.abort(error);
      if (signal?.aborted) throw error;
      return null;
    } finally {
      if (!hasDeferredReader) this.releasePartialRequest(requestController);
    }
  }

  private async takePreparedPartial(
    requestPath: string,
    signal?: AbortSignal,
  ): Promise<StreamingPartialResponse | null> {
    const epoch = inventoryEpoch();
    const raw = await this.preparedPreload?.take(
      requestPath,
      window.__webui!.inventory!,
      signal,
    );
    if (!raw) return null;

    const request = new ResourceRequest(signal, this.timeoutMs);
    const requestController = request.controller;
    const requestSignal = request.signal;
    const abortRaw = (): void => raw.controller.abort(requestSignal.reason);
    this.trackPartialRequest(requestController, () => {
      // The owning controller can abort before AbortSignal.any dispatches.
      if (requestController.signal.aborted) raw.controller.abort(requestController.signal.reason);
      request.dispose();
      requestSignal.removeEventListener('abort', abortRaw);
    });
    if (requestSignal.aborted) {
      abortRaw();
    } else {
      requestSignal.addEventListener('abort', abortRaw, { once: true });
    }
    let hasDeferredReader = false;
    try {
      const result = await this.readPartialResponse(
        rawResponse(raw),
        requestPath,
        requestController,
        requestSignal,
        { speculative: true, epoch },
      );
      hasDeferredReader = result.hasDeferredReader;
      if (!result.data) this.preparedPreload?.release(requestPath);
      return result.data;
    } catch (error) {
      requestController.abort(error);
      this.preparedPreload?.release(requestPath);
      if (signal?.aborted) throw error;
      return null;
    } finally {
      if (!hasDeferredReader) this.releasePartialRequest(requestController);
    }
  }

  private async readPartialResponse(
    response: Response,
    requestPath: string,
    requestController: AbortController,
    signal: AbortSignal,
    options: PartialReadOptions = {},
  ): Promise<PartialReadResult> {
    if (!response.ok) {
      requestController.abort();
      return { data: null, hasDeferredReader: false };
    }
    const contentType = response.headers.get('content-type') ?? '';
    if (!contentType.includes('json') && !contentType.includes('ndjson')) {
      if (!options.speculative && !signal.aborted) this.navigateDocument(requestPath);
      requestController.abort();
      return { data: null, hasDeferredReader: false };
    }
    options.onResponse?.(response);
    const data = await readStreamingPartial(
      response, requestPath, this.streamingContext(requestController, options.epoch, options.onMetadata),
      signal, this.config.transport ?? jsonTransport,
    );
    return {
      data,
      hasDeferredReader: data !== null && hasDeferredStream(data),
    };
  }

  private mountComponent(
    routeEl: HTMLElement,
    componentTag: string,
    params: Record<string, string>,
    state?: Record<string, unknown> | null,
    query?: Record<string, string>,
  ): void {
    // Destroy existing component bindings before clearing DOM
    const existing = mountedRouteComponent(routeEl);
    if (existing && typeof (existing as unknown as { $destroy?: () => void }).$destroy === 'function') {
      (existing as unknown as { $destroy: () => void }).$destroy();
    }
    const component = document.createElement(componentTag);
    clearRouteContent(routeEl);
    applyParamsQueryState(component, routeEl, params, state, query);
    routeEl.appendChild(component);
  }

  private applyState(
    entry: RouteChainEntry,
    query?: Record<string, string>,
    loaderStates?: Map<RouteChainEntry, Record<string, unknown> | typeof LOADER_FAILED>,
  ): void {
    if (!entry.component || !entry.el) return;
    const compEl = entry.compEl ?? mountedRouteComponent(entry.el, entry.component);
    if (!compEl) return;
    entry.compEl = compEl;

    const override = loaderStates?.get(entry);
    const effectiveOverride = override === LOADER_FAILED ? undefined : override;
    const loaderExists = override !== undefined;
    const isKeepAlive = entry.keepAlive || getRouteMeta(entry.el)?.keepAlive || false;

    if (isKeepAlive) {
      if (effectiveOverride) {
        applyParamsQueryState(compEl, entry.el, entry.params, effectiveOverride, query);
      } else if (loaderExists) {
        applyParamsQueryState(compEl, entry.el, entry.params, entry.state, query);
      } else if (hasState(entry.state)) {
        applyParamsQueryState(compEl, entry.el, entry.params, entry.state, query);
      } else {
        applyParamsAndQuery(compEl, entry.el, entry.params, query);
      }
    } else {
      const stateToApply = effectiveOverride ?? entry.state;
      applyParamsQueryState(compEl, entry.el, entry.params, stateToApply, query);
    }
  }

  // ── Helpers ─────────────────────────────────────────────────────

  private streamingContext(
    requestController?: AbortController,
    epoch = inventoryEpoch(),
    onMetadata?: (data: PartialResponse) => void,
  ): StreamingContext {
    const self = this;
    let trackedReader: Promise<void> | null = null;
    return {
      get navGeneration() { return self.navGeneration; },
      get currentRequestPath() { return self.currentRequestPath; },
      get activeChain() { return self.activeChain; },
      get nonce() { return window.__webui!.nonce!; },
      get injectedCss() { return self.cssSet; },
      onMetadata,
      setDeferredReader(r) {
        if (r) {
          trackedReader = r;
          self.deferredReader = r;
          return;
        }
        if (self.deferredReader === trackedReader) self.deferredReader = null;
        if (requestController) self.releasePartialRequest(requestController);
      },
      setDeferredGeneration(g) { self.deferredGeneration = g; },
      updateInventory(inv, styles) { self.updateInventory(inv, epoch, styles); },
      settleCacheStream(path, data, completed, accounted) {
        self.navCache?.settleStream(
          path, data, completed && !requestController?.signal.aborted, accounted,
        );
      },
      refreshCacheStream(path, data, states) {
        self.navCache?.refreshStream(path, data, states);
      },
    };
  }

  private clearSsrPreloads(): void {
    if (this.ssrPreloadsCleared) return;
    this.ssrPreloadsCleared = true;
    for (const link of document.head.querySelectorAll(SSR_PRELOAD_SELECTOR)) {
      link.remove();
    }
  }

  private currentTarget(): NavigationTarget {
    return buildNavigationTarget(new URL(window.location.href), this.basePath);
  }

  private updateInventory(serverInventory: string, epoch = inventoryEpoch(), styles?: string): void {
    acceptInventory(serverInventory, epoch);
    if (styles !== undefined) acceptStyleInventory(styles, epoch);
  }

  private navigateDocument(requestPath: string): void {
    const href = prependBasePath(requestPath, this.basePath);
    this.documentNavigationUrl = new URL(href, window.location.href).href;
    if (window.location.href === this.documentNavigationUrl) {
      window.location.reload();
    } else {
      window.location.href = href;
    }
  }

  private installDocumentTransitionOverride(): void {
    const transitions = this.config.transitions;
    if (transitions) this.cleanupFns.push(transitions.install());
  }

  private startInitialNavigation(meta: RouterRuntimeGlobal): void {
    if (meta.componentStyles) {
      registerInitialTemplatesAndStyles(meta.templates ?? {}, meta.componentStyles);
    } else {
      notifyTemplatesRegistered(meta.templates);
    }
    if (meta.documentLinkRoot && window.__webuiDocumentLinks) {
      this.routeLinks = new RouteLinks(window.__webuiDocumentLinks(document), meta.documentLinkRoot, !this.isInitialNavigation);
    }
    const pendingStream = this.hasPendingDocumentStream();
    if (
      !meta.chain &&
      typeof document !== 'undefined' &&
      ((document.readyState === 'loading' && typeof document.addEventListener === 'function') || pendingStream)
    ) {
      let armed = true;
      const finish = (): void => {
        disarm(undefined, false);
        if (this.started && this.isInitialNavigation) this.launchInitialNavigation();
      };
      const onReady = (): void => {
        if (this.hasPendingDocumentStream()) return;
        finish();
      };
      const disarm = (value: unknown, keepPendingCancel: boolean): void => {
        if (!keepPendingCancel) this.cancelLateStartup = null;
        if (!armed) return;
        armed = false;
        document.removeEventListener?.('DOMContentLoaded', onReady);
        window.removeEventListener?.('webui:hydration-complete', finish);
        if (value === undefined) {
          delete meta.chain;
        } else {
          Object.defineProperty(meta, 'chain', {
            value,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        }
      };
      Object.defineProperty(meta, 'chain', {
        configurable: true,
        enumerable: true,
        get: () => undefined,
        set: (value: unknown) => {
          disarm(value, true);
          queueMicrotask(() => {
            if (this.started && this.isInitialNavigation) {
              this.cancelLateStartup = null;
              this.launchInitialNavigation();
            }
          });
        },
      });
      if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', onReady, { once: true });
      }
      window.addEventListener?.('webui:hydration-complete', finish, { once: true });
      this.cancelLateStartup = (supersede?: boolean) => {
        disarm(undefined, false);
        if (supersede) this.isInitialNavigation = false;
      };
      this.cleanupFns.push(() => this.cancelLateStartup?.());
      return;
    }
    this.launchInitialNavigation();
  }

  private launchInitialNavigation(): void {
    const startup = this.handleNavigation(this.currentTarget());
    const startupGeneration = this.navGeneration;
    this.startupNavigation = startup;
    void startup.then(
      () => {
        if (this.startupNavigation === startup) {
          this.startupNavigation = null;
        }
      },
      (error) => {
        if (this.startupNavigation !== startup) return;
        this.startupNavigation = null;
        if (this.navGeneration !== startupGeneration) return;
        this.destroy();
        console.error('[Router] Initial navigation error:', error);
      },
    );
  }

  // ── Commit ─────────────────────────────────────────────────────

  private async commitWithData(
    partialData: PartialResponse & { inventory?: string },
    requestPath: string,
    query: Record<string, string>,
    navigationGeneration: number,
    boundaryGeneration: number,
    signal?: AbortSignal,
  ): Promise<boolean> {
    const topState = partialData.state ?? null;
    const newChain: RouteChainEntry[] = (partialData.chain ?? []).map(e => ({
      component: e.component ?? '',
      path: e.path ?? '',
      params: e.params ?? {},
      exact: e.exact,
      allowedQuery: e.allowedQuery,
      keepAlive: e.keepAlive,
      pendingComponent: e.pendingComponent,
      errorComponent: e.errorComponent,
      invalidates: e.invalidates,
      // Per-entry state (streaming Chunk 2) > top-level state (non-streaming) > null
      state: e.state ?? topState,
    }));

    if (newChain.length === 0) {
      console.warn(`[Router] No route matched for path: ${requestPath}`);
      this.navigateDocument(requestPath);
      return false;
    }

    // Pre-load component modules
    if (signal?.aborted || navigationGeneration !== this.navGeneration) {
      return false;
    }
    const tasks: Promise<unknown>[] = newChain
      .filter(entry => entry.component)
      .map(entry => ensureComponentLoaded(entry.component, this.loaders, this.loaderPromises));
    if (this.config.aotRoutes) tasks.push(this.config.aotRoutes(requestPath));
    const preload = Promise.all(tasks);
    const links = this.routeLinks;
    const required = links?.required(newChain, true, this.activeChain);
    const styleReady = required && links?.wait(required, signal);
    if (!await waitForTemplateReadiness(preload, signal)) return false;
    if (signal?.aborted || navigationGeneration !== this.navGeneration) {
      return false;
    }

    // A component claimed by neither an authored module nor the framework's
    // dormant template-host runtime cannot be mounted safely.
    if (newChain.some(entry => entry.component && !customElements.get(entry.component))) {
      this.navigateDocument(requestPath);
      return false;
    }

    // Resolve static loader() methods on component constructors (pre-commit).
    // Loader results replace server state for those components.
    const loaderStates = await resolveLoaders(newChain, query, signal);
    if (styleReady) await styleReady;
    if (signal?.aborted || navigationGeneration !== this.navGeneration) {
      return false;
    }

    rebindMissingChainElements(this.activeChain);
    const changeLevel = findChangeLevel(this.activeChain, newChain);
    const isQueryOnlyChange = changeLevel === newChain.length && newChain.length > 0;

    let committed = false;
    const commitNavigation = (): void => {
      if (
        signal?.aborted ||
        navigationGeneration !== this.navGeneration ||
        this.invalidateBoundaryState(boundaryGeneration) === null
      ) {
        return;
      }

      // Release initial SSR bootstrap state and active leases once a route
      // swap actually commits (true query-only updates keep the active chain intact).
      if (!isQueryOnlyChange || this.activeChain.length !== newChain.length) {
        const rt = window.__webui as (RouterRuntimeGlobal & { _sc?: () => void; _sl?: number; _rb?: () => void }) | undefined;
        if (rt) {
          rt._sc?.();
          delete rt._sc;
          delete rt._sl;
          delete rt._rb;
          delete rt.state;
        }
      }

      // Deactivate old chain from leaf up. Preserve route-owned style markers,
      // but tear down component state when the declaration will not be reused.
      for (let i = this.activeChain.length - 1; i >= changeLevel; i--) {
        const oldEntry = this.activeChain[i];
        if (oldEntry.el) {
          const newEntry = i < newChain.length ? newChain[i] : undefined;
          const willReuse = newEntry !== undefined && sameRouteDeclaration(oldEntry, newEntry);
          if (!willReuse) {
            const isKeepAlive = oldEntry.keepAlive || getRouteMeta(oldEntry.el)?.keepAlive || false;
            if (!isKeepAlive) {
              const existing = oldEntry.compEl ?? mountedRouteComponent(oldEntry.el);
              if (existing && typeof (existing as unknown as { $destroy?: () => void }).$destroy === 'function') {
                (existing as unknown as { $destroy: () => void }).$destroy();
              }
              clearRouteContent(oldEntry.el);
              links?.forget(oldEntry.el);
            }
          }
          deactivateRoute(oldEntry.el);
        }
        oldEntry.compEl = undefined; // Release component reference
      }
      for (let i = 0; i < changeLevel; i++) {
        newChain[i].el = this.activeChain[i].el;
        newChain[i].compEl = this.activeChain[i].compEl;
        if (newChain[i].el) {
          setRouteMeta(newChain[i].el!, {
            allowedQuery: newChain[i].allowedQuery,
            keepAlive: newChain[i].keepAlive ?? false,
          });
        }
      }
      if (required) links?.activate(required, newChain);
      if (changeLevel > 0 || isQueryOnlyChange) {
        const end = isQueryOnlyChange ? newChain.length : changeLevel;
        for (let i = 0; i < end; i++) {
          this.applyState(newChain[i], query, loaderStates);
        }
      }
      for (let i = changeLevel; i < newChain.length; i++) {
        const entry = newChain[i];
        const oldEntry = i < this.activeChain.length ? this.activeChain[i] : null;
        const parent = i > 0 ? newChain[i - 1] : null;
        if (oldEntry?.el && sameRouteDeclaration(oldEntry, entry)) {
          entry.el = oldEntry.el;
          links?.enter(entry.el);
          entry.compEl = oldEntry.compEl;
          setRouteMeta(entry.el, {
            allowedQuery: entry.allowedQuery,
            keepAlive: entry.keepAlive ?? false,
          });
          if (entry.component) this.applyState(entry, query, loaderStates);
          activateRoute(entry.el, entry.params);
          continue;
        }
        const routeEl = findOrCreateRouteElement(parent, entry);
        entry.el = routeEl;
        links?.enter(routeEl);
        setRouteMeta(routeEl, {
          allowedQuery: entry.allowedQuery,
          keepAlive: entry.keepAlive ?? false,
        });
        if (entry.component) {
          const override = loaderStates.get(entry);
          const effectiveOverride = override === LOADER_FAILED ? undefined : override;

          const isKeepAlive = entry.keepAlive || getRouteMeta(routeEl)?.keepAlive || false;
          const existingComp = mountedRouteComponent(routeEl);
          if (isKeepAlive && existingComp?.localName === entry.component.toLowerCase()) {
            entry.compEl = existingComp;
            const stateToApply = effectiveOverride ?? entry.state;
            if (hasState(stateToApply)) {
              applyParamsQueryState(existingComp, routeEl, entry.params, stateToApply, query);
            } else {
              applyParamsAndQuery(existingComp, routeEl, entry.params, query);
            }
          } else {
            const stateToApply = effectiveOverride ?? entry.state;
            this.mountComponent(routeEl, entry.component, entry.params, stateToApply, query);
            entry.compEl = mountedRouteComponent(routeEl) ?? undefined;
          }
        }
        activateRoute(routeEl, entry.params);
      }
      this.activeChain = newChain;
      committed = true;
    };

    if (this.config.transitions?.supported() && !isQueryOnlyChange) {
      const transition = this.config.transitions.startViewTransition(commitNavigation);
      // Animation skips are non-fatal; updateCallbackDone still owns commit errors.
      void transition.ready.catch(ignoreTransitionRejection);
      void transition.finished.catch(ignoreTransitionRejection);
      await transition.updateCallbackDone;
    } else {
      commitNavigation();
    }
    return committed;
  }

}

function ignoreTransitionRejection(): void {}

function rawResponse(raw: RawPreloadedPartial): Response {
  return raw.response;
}
