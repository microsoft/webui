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
import { hasPendingRenderTasks } from './render-completion.js';
import { idle } from './speculation.js';
import { getTemplate } from './template-registry.js';
import type { TemplateMeta } from './template-types.js';

export type LazyPrefetchMode = 'assets-only' | 'compile' | 'ready';

export interface LazyPrefetchOptions {
  /** Optional state-path prefix filter when `target` names an owner. */
  readonly path?: string;
  /** Warming depth; defaults to `'assets-only'` (~0 KB persistent V8 heap). */
  readonly mode?: LazyPrefetchMode;
  /** Maximum concurrent background prefetch tasks (`1..6`, default `2`). */
  readonly concurrency?: number;
  /** Optional cancellation signal for queued and in-flight work. */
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
  readonly resolve: () => void;
  readonly reject: (reason: unknown) => void;
}

const MAX_WARMED_URLS = 512;
const warmedAssets = new Set<string>();
const queue: QueuedTask[] = [];
let activeCount = 0;
let yieldScheduled = false;

function abortReason(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException('The operation was aborted.', 'AbortError');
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

async function warmUrl(rawPath: string, signal?: AbortSignal, inspectPack?: boolean): Promise<void> {
  const href = resolveAsset(rawPath);
  if (warmedAssets.has(href)) return;
  await waitIfPreempted(signal);
  const response = await fetch(href, { priority: 'low', signal } as RequestInit);
  if (!response.ok) return;
  const body = await response.arrayBuffer();
  recordWarmed(href);
  if (inspectPack && body.byteLength > 0) {
    for (const shared of extractSharedPackHeader(body)) {
      await warmUrl(shared, signal, false);
    }
  }
}

async function preloadModuleLink(rawPath: string, signal?: AbortSignal): Promise<void> {
  const href = resolveAsset(rawPath);
  await waitIfPreempted(signal);
  const head = typeof document !== 'undefined' ? document.head : undefined;
  if (!head?.appendChild || typeof document.createElement !== 'function') {
    await warmUrl(rawPath, signal, false);
    return;
  }
  if (warmedAssets.has(`mp:${href}`)) return;
  recordWarmed(`mp:${href}`);
  const escaped = typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(href) : href.replaceAll('"', '\\"');
  const existing = head.querySelector?.(`link[rel="modulepreload"][href="${escaped}"]`);
  if (existing) return;
  await new Promise<void>((res, rej) => {
    if (signal?.aborted) {
      rej(abortReason(signal));
      return;
    }
    const link = document.createElement('link');
    link.rel = 'modulepreload';
    link.href = href;
    const cleanup = (): void => {
      link.removeEventListener('load', done);
      link.removeEventListener('error', done);
      signal?.removeEventListener('abort', onAbort);
    };
    const done = (): void => {
      cleanup();
      res();
    };
    const onAbort = (): void => {
      cleanup();
      link.remove?.();
      rej(abortReason(signal!));
    };
    link.addEventListener('load', done, { once: true });
    link.addEventListener('error', done, { once: true });
    signal?.addEventListener('abort', onAbort, { once: true });
    head.appendChild(link);
  });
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

  for (const item of items) {
    if (typeof item === 'string') {
      const sep = item.indexOf('::');
      if (sep > 0) {
        addFromMeta(getTemplate(item.slice(0, sep)), item);
      } else {
        addFromMeta(getTemplate(item));
      }
    } else if (item) {
      const hostMeta = (item as unknown as { $meta?: TemplateMeta }).$meta
        ?? (item.localName ? getTemplate(item.localName) : undefined);
      addFromMeta(hostMeta);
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
      next.reject(abortReason(next.signal));
      continue;
    }
    if (activeCount >= next.limit) break;
    queue.shift();
    activeCount++;
    next.run().then(
      () => {
        activeCount--;
        next.resolve();
        pump();
      },
      (err: unknown) => {
        activeCount--;
        next.reject(err);
        pump();
      },
    );
  }
}

function enqueue(limit: number, signal: AbortSignal | undefined, run: () => Promise<void>): Promise<void> {
  if (signal?.aborted) return Promise.reject(abortReason(signal));
  return new Promise<void>((res, rej) => {
    const task: QueuedTask = { limit, signal, run, resolve: res, reject: rej };
    if (signal) {
      const onAbort = (): void => {
        const idx = queue.indexOf(task);
        if (idx >= 0) {
          queue.splice(idx, 1);
          rej(abortReason(signal));
        }
      };
      signal.addEventListener('abort', onAbort, { once: true });
    }
    queue.push(task);
    pump();
  });
}

/**
 * Steerably prefetch one or more `<if lazy>` regions with bounded concurrency.
 *
 * Defaults to `mode: 'assets-only'`, warming HTTP/disk cache for `.json` packs,
 * Link CSS stylesheets, and `lm` JS chunks without parsing `TemplateMeta`
 * objects onto the V8 heap or executing custom-element modules.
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
      await load(desc.region, desc.url, 'low', desc.styles);
      return;
    }
    const jobs: Promise<void>[] = [];
    if (!resolve(desc.region)) {
      jobs.push(warmUrl(desc.url, signal, true));
    }
    if (desc.styles) {
      for (const css of desc.styles) jobs.push(warmUrl(css, signal, false));
    }
    if (desc.modules) {
      for (const mod of desc.modules) {
        jobs.push(mode === 'compile' ? preloadModuleLink(mod, signal) : warmUrl(mod, signal, false));
      }
    }
    await Promise.all(jobs);
  })));
}

/** @internal Reset warmed URL deduplication state between isolated unit tests. */
export function resetPrefetchLazyStateForTests(): void {
  warmedAssets.clear();
  queue.length = 0;
}
