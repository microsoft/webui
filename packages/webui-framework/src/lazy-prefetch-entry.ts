// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Steerable, Promise-returning lazy region prefetch (`@microsoft/webui-framework/lazy-prefetch.js`).
 *
 * Supports `'assets-only'` (default: warms HTTP/disk cache for packs, Link
 * stylesheets, and JS chunks without parsing `TemplateMeta` or evaluating
 * custom-element modules), `'compile'` (adds `<link rel="modulepreload">` for
 * JS chunks), and `'ready'` (full template registration and module execution),
 * with bounded concurrency, `AbortSignal` cancellation, and automatic yield
 * while high-priority user activations are in flight.
 */

import { resolveAsset } from './asset-base.js';
import { load, regions, resolve } from './lazy-runtime.js';
import { loadScripts } from './lazy-scripts.js';
import { hasPendingRenderTasks } from './render-completion.js';
import { idle } from './speculation.js';
import { getTemplate, getTemplateRegistry } from './template-registry.js';
import type { TemplateMeta } from './template-types.js';

export type LazyPrefetchMode = 'assets-only' | 'compile' | 'ready';

export interface LazyPrefetchOptions {
  /** Optional state-path prefix filter when `target` names an owner. */
  readonly path?: string;
  /** Warming depth; defaults to `'assets-only'` (~0 KB persistent V8 heap). */
  readonly mode?: LazyPrefetchMode;
  /** Maximum concurrent background prefetch tasks (`1..6`, default `2`). */
  readonly concurrency?: number;
  /**
   * Optional cancellation signal for queued and in-flight work.
   * Aborting rejects the returned `prefetchLazy()` promise immediately; in
   * `'ready'` mode any shared runtime pack/script load already started is
   * detached without tearing down shared registry state.
   */
  readonly signal?: AbortSignal;
  /** Bypass `navigator.connection.saveData` on explicit user intent. */
  readonly ignoreSaveData?: boolean;
}

export type LazyPrefetchTarget =
  | string
  | Element
  | readonly (string | Element)[];

interface RegionDescriptor {
  readonly region: string;
  readonly url: string;
  readonly styles?: readonly string[];
  readonly modules?: readonly string[];
}

interface QueuedTask {
  readonly limit: number;
  readonly signal?: AbortSignal;
  readonly run: () => Promise<void>;
  readonly settle: (ok: boolean, reason?: unknown) => void;
}

interface SharedInFlight {
  readonly promise: Promise<void>;
  readonly controller: AbortController;
  refs: number;
  settled: boolean;
}

const MAX_WARMED_URLS = 512;
const warmedAssets = new Set<string>();
const inFlightAssets = new Map<string, SharedInFlight>();
const queue: QueuedTask[] = [];
let activeCount = 0;
let yieldScheduled = false;

function abortReason(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException('The operation was aborted.', 'AbortError');
}

function shareInFlight(
  key: string,
  start: (sharedSignal: AbortSignal) => Promise<void>,
  signal?: AbortSignal,
): Promise<void> {
  if (signal?.aborted) return Promise.reject(abortReason(signal));
  let entry = inFlightAssets.get(key);
  if (!entry || entry.controller.signal.aborted) {
    const controller = new AbortController();
    const created: SharedInFlight = {
      controller,
      refs: 0,
      settled: false,
      promise: Promise.resolve().then(() => start(controller.signal)).finally(() => {
        created.settled = true;
        if (inFlightAssets.get(key) === created) inFlightAssets.delete(key);
      }),
    };
    created.promise.catch(() => {});
    inFlightAssets.set(key, entry = created);
  }
  const active = entry;
  active.refs++;
  return new Promise<void>((res, rej) => {
    let released = false;
    const release = (aborted: boolean): void => {
      if (released) return;
      released = true;
      signal?.removeEventListener('abort', onAbort);
      active.refs--;
      if (aborted && active.refs === 0 && !active.settled) {
        if (inFlightAssets.get(key) === active) inFlightAssets.delete(key);
        active.controller.abort(signal ? abortReason(signal) : undefined);
      }
    };
    const onAbort = (): void => {
      release(true);
      rej(abortReason(signal!));
    };
    signal?.addEventListener('abort', onAbort, { once: true });
    active.promise.then(
      () => {
        if (released) return;
        release(false);
        res();
      },
      err => {
        if (released) return;
        release(false);
        rej(err);
      },
    );
  });
}

function recordWarmed(href: string): void {
  if (warmedAssets.size >= MAX_WARMED_URLS) {
    const oldest = warmedAssets.values().next().value;
    if (oldest !== undefined) warmedAssets.delete(oldest);
  }
  warmedAssets.add(href);
}

function extractSharedPackHeader(bytes: ArrayBuffer): string[] {
  const head = new TextDecoder().decode(new Uint8Array(bytes, 0, Math.min(bytes.byteLength, 768)));
  const idx = head.indexOf('"shared":[');
  if (idx < 0) return [];
  const start = idx + 10;
  const end = head.indexOf(']', start);
  if (end <= start) return [];
  try {
    const parsed = JSON.parse(head.slice(start - 1, end + 1)) as unknown;
    return Array.isArray(parsed) ? parsed.filter((v): v is string => typeof v === 'string') : [];
  } catch {
    return [];
  }
}

async function waitIfPreempted(signal?: AbortSignal): Promise<void> {
  while (hasPendingRenderTasks()) {
    if (signal?.aborted) throw abortReason(signal);
    await new Promise<void>(res => { idle(() => res()); });
  }
  if (signal?.aborted) throw abortReason(signal);
}

function resolveDocumentUrl(rawPath: string): string {
  try {
    return typeof document !== 'undefined' && document.baseURI
      ? new URL(rawPath, document.baseURI).href
      : rawPath;
  } catch {
    return rawPath;
  }
}

type WarmKind = 'pack' | 'style' | 'module';

async function warmUrl(rawPath: string, signal: AbortSignal | undefined, kind: WarmKind): Promise<void> {
  const href = kind === 'module' ? resolveDocumentUrl(rawPath) : resolveAsset(rawPath);
  if (warmedAssets.has(href)) return;
  await waitIfPreempted(signal);
  if (warmedAssets.has(href)) return;
  await shareInFlight(href, async sharedSignal => {
    const init: RequestInit & { priority?: string } = { priority: 'low', signal: sharedSignal };
    if (kind === 'style') init.mode = 'no-cors';
    const response = await fetch(href, init);
    if (!response.ok && response.type !== 'opaque') {
      throw new Error(`Prefetch failed with HTTP ${response.status}: ${href}`);
    }
    const body = response.type === 'opaque' ? undefined : await response.arrayBuffer();
    if (kind === 'pack' && body && body.byteLength > 0) {
      await Promise.all(extractSharedPackHeader(body).map(shared => warmUrl(shared, sharedSignal, 'pack')));
    }
    recordWarmed(href);
  }, signal);
}

async function preloadModuleLink(rawPath: string, signal?: AbortSignal): Promise<void> {
  const href = resolveDocumentUrl(rawPath);
  await waitIfPreempted(signal);
  const head = typeof document !== 'undefined' ? document.head : undefined;
  if (!head?.appendChild || typeof document.createElement !== 'function') {
    await warmUrl(rawPath, signal, 'module');
    return;
  }
  const key = `mp:${href}`;
  if (warmedAssets.has(key)) return;
  if (!inFlightAssets.has(key)) {
    const existing = head.querySelectorAll?.<HTMLLinkElement>('link[rel="modulepreload"]');
    if (existing) {
      for (let i = 0; i < existing.length; i++) {
        if (existing[i].href === href) {
          recordWarmed(key);
          return;
        }
      }
    }
  }
  await shareInFlight(key, sharedSignal => new Promise<void>((res, rej) => {
    if (sharedSignal.aborted) {
      rej(abortReason(sharedSignal));
      return;
    }
    const link = document.createElement('link');
    link.rel = 'modulepreload';
    link.fetchPriority = 'low';
    const nonce = window.__webui?.nonce
      || document.querySelector?.<HTMLMetaElement>('meta[name="webui-nonce"]')?.content;
    if (nonce) link.nonce = nonce;
    link.href = href;
    const cleanup = (): void => {
      link.removeEventListener('load', onLoad);
      link.removeEventListener('error', onError);
      sharedSignal.removeEventListener('abort', onAbort);
    };
    const onLoad = (): void => {
      cleanup();
      recordWarmed(key);
      res();
    };
    const onError = (): void => {
      cleanup();
      link.remove?.();
      rej(new Error(`Modulepreload failed: ${href}`));
    };
    const onAbort = (): void => {
      cleanup();
      link.remove?.();
      rej(abortReason(sharedSignal));
    };
    link.addEventListener('load', onLoad, { once: true });
    link.addEventListener('error', onError, { once: true });
    sharedSignal.addEventListener('abort', onAbort, { once: true });
    head.appendChild(link);
  }), signal);
}

function collectTargetRegions(
  target: LazyPrefetchTarget,
  path: string | undefined,
): RegionDescriptor[] {
  const items = Array.isArray(target) ? target : [target];
  const seen = new Set<string>();
  const out: RegionDescriptor[] = [];
  const addFromMeta = (meta: TemplateMeta | undefined, exactRegion?: string): void => {
    if (!meta) return;
    regions(
      meta,
      (_block, [, id], url, styles) => {
        const region = id as string;
        if (exactRegion !== undefined && region !== exactRegion) return;
        if (seen.has(region)) return;
        seen.add(region);
        out.push({
          region,
          url,
          styles,
          modules: meta.lm?.[region],
        });
      },
      exactRegion === undefined ? path : undefined,
    );
  };
  const addOwnerAndLoadedFragments = (owner: string, rootMeta?: TemplateMeta, exactRegion?: string): void => {
    const ownerMeta = rootMeta ?? getTemplate(owner);
    addFromMeta(ownerMeta, exactRegion);
    const registry = getTemplateRegistry();
    if (registry) {
      for (const id in registry) {
        const frag = registry[id];
        if (frag?.o === owner) {
          const lp = frag.lp ? { ...ownerMeta?.lp, ...frag.lp } : ownerMeta?.lp;
          if (!lp) continue;
          addFromMeta({
            ...frag,
            lp,
            lc: frag.lc ? { ...ownerMeta?.lc, ...frag.lc } : ownerMeta?.lc,
            lm: frag.lm ? { ...ownerMeta?.lm, ...frag.lm } : ownerMeta?.lm,
            p: frag.p ?? ownerMeta?.p,
          }, exactRegion);
        }
      }
    }
  };

  for (const item of items) {
    if (typeof item === 'string') {
      const sep = item.indexOf('::');
      if (sep > 0) {
        addOwnerAndLoadedFragments(item.slice(0, sep), undefined, item);
      } else {
        addOwnerAndLoadedFragments(item);
      }
    } else if (item) {
      const hostMeta = (item as unknown as { $meta?: TemplateMeta }).$meta
        ?? (item.localName ? getTemplate(item.localName) : undefined);
      if (item.localName) addOwnerAndLoadedFragments(item.localName, hostMeta);
      else addFromMeta(hostMeta);
    }
  }
  return out;
}

function pump(): void {
  if (!queue.length) return;
  if (hasPendingRenderTasks()) {
    if (!yieldScheduled) {
      yieldScheduled = true;
      idle(() => {
        yieldScheduled = false;
        pump();
      });
    }
    return;
  }
  while (queue.length > 0) {
    const next = queue[0];
    if (next.signal?.aborted) {
      queue.shift();
      next.settle(false, abortReason(next.signal));
      continue;
    }
    if (activeCount >= next.limit) break;
    queue.shift();
    activeCount++;
    next.run().then(
      () => {
        activeCount--;
        next.settle(true);
        pump();
      },
      (err: unknown) => {
        activeCount--;
        next.settle(false, err);
        pump();
      },
    );
  }
}

function enqueue(limit: number, signal: AbortSignal | undefined, run: () => Promise<void>): Promise<void> {
  if (signal?.aborted) return Promise.reject(abortReason(signal));
  return new Promise<void>((res, rej) => {
    let settled = false;
    const settle = (ok: boolean, reason?: unknown): void => {
      if (settled) return;
      settled = true;
      if (signal) signal.removeEventListener('abort', onAbort);
      if (ok) res();
      else rej(reason);
    };
    const onAbort = (): void => {
      const idx = queue.indexOf(task);
      if (idx >= 0) queue.splice(idx, 1);
      settle(false, abortReason(signal!));
    };
    const task: QueuedTask = { limit, signal, run, settle };
    signal?.addEventListener('abort', onAbort, { once: true });
    queue.push(task);
    pump();
  });
}

async function waitForWindowLoad(signal?: AbortSignal): Promise<void> {
  if (typeof document === 'undefined' || document.readyState === 'complete') return;
  await new Promise<void>((res, rej) => {
    if (signal?.aborted) {
      rej(abortReason(signal));
      return;
    }
    const onLoad = (): void => {
      signal?.removeEventListener('abort', onAbort);
      res();
    };
    const onAbort = (): void => {
      window.removeEventListener('load', onLoad);
      rej(abortReason(signal!));
    };
    window.addEventListener('load', onLoad, { once: true });
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

/**
 * Steerably prefetch one or more `<if lazy>` regions with bounded concurrency.
 *
 * Defaults to `mode: 'assets-only'`, warming HTTP/disk cache for `.json` packs,
 * Link CSS stylesheets, and `lm` JS chunks without parsing `TemplateMeta`
 * objects onto the V8 heap or executing custom-element modules. Aborting
 * `options.signal` rejects the returned promise; in `'ready'` mode, shared
 * in-flight runtime `load()` work detaches rather than tearing down concurrent
 * activations.
 */
export async function prefetchLazy(
  target: LazyPrefetchTarget,
  options?: LazyPrefetchOptions,
): Promise<void> {
  const signal = options?.signal;
  if (signal?.aborted) throw abortReason(signal);
  if (
    !options?.ignoreSaveData
    && typeof navigator !== 'undefined'
    && (navigator as { connection?: { saveData?: boolean } }).connection?.saveData
  ) {
    return;
  }
  const mode: LazyPrefetchMode = options?.mode ?? 'assets-only';
  const rawLimit = options?.concurrency ?? 2;
  const limit = Math.max(1, Math.min(6, Math.trunc(rawLimit) || 2));
  const descriptors = collectTargetRegions(target, options?.path);
  if (!descriptors.length) return;

  await Promise.all(descriptors.map(desc => enqueue(limit, signal, async () => {
    await waitIfPreempted(signal);
    if (mode === 'ready') {
      const wasLoading = typeof document !== 'undefined' && document.readyState !== 'complete';
      await load(desc.region, desc.url, 'low', desc.styles);
      if (wasLoading) {
        await waitForWindowLoad(signal);
        await waitIfPreempted(signal);
        await Promise.all([
          loadScripts(desc.region),
          desc.styles ? window.__webuiPreloadStyles?.(desc.styles, 'low') : undefined,
          window.__webuiPrepareResources?.([desc.region], 'low'),
        ]);
      }
      if (signal?.aborted) throw abortReason(signal);
      return;
    }
    const jobs: Promise<void>[] = [];
    if (!resolve(desc.region)) {
      jobs.push(warmUrl(desc.url, signal, 'pack'));
    }
    if (desc.styles) {
      for (const css of desc.styles) jobs.push(warmUrl(css, signal, 'style'));
    }
    if (desc.modules) {
      for (const mod of desc.modules) {
        jobs.push(mode === 'compile' ? preloadModuleLink(mod, signal) : warmUrl(mod, signal, 'module'));
      }
    }
    await Promise.all(jobs);
  })));
}

/** @internal Reset warmed URL deduplication state between isolated unit tests. */
export function resetPrefetchLazyStateForTests(): void {
  warmedAssets.clear();
  inFlightAssets.clear();
  queue.length = 0;
}
