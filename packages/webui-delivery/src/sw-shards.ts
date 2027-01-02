// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Standalone, zero-import Service Worker manager for opt-in route-split
 * `protocol.bin` sharding (`@microsoft/webui-delivery/sw-shards.js`).
 *
 * Contributes 0 bytes to main-thread browser bundles. Separates Cache Storage
 * disk precaching (`precacheToDisk`, 0 B WASM RAM) from decoded WASM residency
 * (`maxShards` LRU + generation-scoped `release()`), and supports both
 * `primary` sequential partial rendering and `offline-fallback` SW workflows.
 */

export interface ProtocolArtifactDescriptor {
  readonly href: string;
  readonly contentHash: string;
  readonly byteLength: number;
}

export interface ProtocolShardDescriptor extends ProtocolArtifactDescriptor {
  readonly id: number;
  readonly name: string;
  readonly dependsOn: readonly number[];
  readonly recordCount: number;
}

export interface OfflineRouteRecipe {
  readonly path: string;
  readonly shardIds: readonly number[];
}

export interface RouteShardHint {
  readonly prefix: string;
  readonly shardIds: readonly number[];
}

export interface ShardedRenderOptions {
  readonly nonce?: string;
  readonly headInject?: string;
  readonly bodyInject?: string;
  readonly inventory?: string;
  readonly styleInventory?: string;
}

export interface ProtocolShardManifest {
  readonly schema: 'webui.protocol-shards/v2';
  readonly buildId: string;
  readonly entry: string;
  readonly shell: ProtocolArtifactDescriptor;
  readonly shards: readonly ProtocolShardDescriptor[];
  readonly offlineRoutes?: readonly OfflineRouteRecipe[];
  readonly routeHints?: readonly RouteShardHint[];
}

export interface PreparedShardRouteHandle {
  requiredShardIds(): Uint32Array;
  missingShardIds(): Uint32Array;
  isReady(): boolean;
  refresh(): boolean;
  render(stateJson: string, options?: ShardedRenderOptions): string;
  renderPartial?(stateJson: string, styleInventory: string): string;
  free(): void;
}

export interface ShardedWasmProtocol {
  buildId(): string;
  loadShard(shardId: number, bytes: Uint8Array): void;
  evictShard(shardId: number): boolean;
  loadedShards(): Uint32Array;
  setMaxLoadedShards(cap?: number): void;
  prepareShardRoute(
    entry: string,
    requestPath: string,
    mode?: 'buffered' | 'streaming',
  ): PreparedShardRouteHandle;
  free(): void;
}

export interface ShardedProtocolConstructor<TProtocol extends ShardedWasmProtocol> {
  fromShell(shellBytes: Uint8Array, plugin?: string): TProtocol;
}

export interface ShardedProtocolOptions<TProtocol extends ShardedWasmProtocol> {
  /** WASM `Protocol` class (or async initializer returning it lazily). */
  readonly Protocol:
    | ShardedProtocolConstructor<TProtocol>
    | (() => Promise<ShardedProtocolConstructor<TProtocol>>);
  /** Parsed `shards.json` bootstrap manifest for this build. */
  readonly manifest: ProtocolShardManifest;
  /** Public base URL prefix for relative `shell.href` / `shard.href` (default: `"/"`). */
  readonly assetBase?: string;
  /** Cache Storage bucket name (defaults to `webui-shards-<shellHashPrefix>`). */
  readonly cacheName?: string;
  /**
   * Optional resident non-shell shard cap for automatic LRU eviction.
   * Passing `undefined` or `0` disables automatic eviction (unlimited).
   * When combining `sharedStrategy: 'common'` with `splitLazyOverlays: true`,
   * `maxShards >= 3` (`common` + active route + `overlays`) avoids evicting an
   * active overlay on subsequent navigations.
   */
  readonly maxShards?: number;
  /** Handler plugin passed to `Protocol.fromShell` (default: `"webui"`). */
  readonly plugin?: string;
  /** Default entry fragment ID (default: `manifest.entry || "index.html"`). */
  readonly entry?: string;
  /** Maximum concurrent network shard fetches (default: `4` for 1-RTT shell + shards boot). */
  readonly maxConcurrentFetches?: number;
  /** Maximum concurrent WASM shard decodes (default: `1`). */
  readonly maxConcurrentDecodes?: number;
  /**
   * Warm strategy for `webui:warm-route` messages:
   * - `"protocol"` (default): fetch shard into Cache Storage and load into resident `Protocol`.
   * - `"cache-only"`: fetch & verify shards into Cache Storage without waking WASM.
   */
  readonly warmMode?: 'protocol' | 'cache-only';
  /** Optional custom `fetch` implementation (for tests or non-SW hosts). */
  readonly fetchImpl?: typeof fetch;
  /** Optional custom `CacheStorage` implementation (for tests). */
  readonly cachesImpl?: CacheStorage;
}

export interface PrecacheDiskOptions {
  /** `"all"` caches shell + every shard; `"offline-routes"` uses `manifest.offlineRoutes`. */
  readonly mode?: 'all' | 'offline-routes';
  /** Optional explicit shard names to precache alongside `shell`. */
  readonly shardNames?: readonly string[];
}

export interface ShardedProtocolStats {
  readonly buildId: string;
  readonly shellHash: string;
  readonly wasmLoaded: boolean;
  readonly shellBytes: number;
  readonly loadedShardIds: readonly number[];
  readonly loadedShardBytes: number;
  readonly cachedShardCount: number;
}

export interface WarmRouteMessage {
  readonly type: 'webui:warm-route';
  readonly path: string;
  readonly buildId?: string;
}

export interface MissingShardErrorLike extends Error {
  readonly code: 'WEBUI_MISSING_SHARD';
  readonly shardId: number;
  readonly shardName?: string;
  readonly href?: string;
  readonly fragmentId?: string;
}

export interface ShardedProtocolManager<TProtocol extends ShardedWasmProtocol> {
  /** Ensure the shell protocol is initialized (deduplicated, generation-scoped). */
  ensureShell(): Promise<TProtocol>;
  /** Ensure shell + all shards required by `requestPath` are loaded in WASM. */
  ensureRoute(requestPath: string, mode?: 'buffered' | 'streaming'): Promise<void>;
  /**
   * Single-execution route callback: prepares and pins the route, loads any
   * missing shards, invokes `fn(route, protocol)` ONCE, and deterministically
   * releases the reservation handle in `finally`. Never replays `fn`.
   */
  withPreparedRoute<T>(
    requestPath: string,
    mode: 'buffered' | 'streaming',
    fn: (route: PreparedShardRouteHandle, protocol: TProtocol) => Promise<T> | T,
  ): Promise<T>;
  /**
   * Side-effect-free buffered `renderPartial()` with bounded 1-retry-per-shard
   * auto-loading if a dynamically active cross-shard `<if lazy>` throws
   * `WEBUI_MISSING_SHARD`.
   */
  renderPartial(
    requestPath: string,
    stateJson: string,
    styleInventory?: string,
  ): Promise<string>;
  /**
   * Side-effect-free buffered `render()` with bounded 1-retry-per-shard
   * auto-loading for dynamically active cross-shard `<if lazy>` regions.
   */
  renderBuffered(
    requestPath: string,
    stateJson: string,
    options?: ShardedRenderOptions,
  ): Promise<string>;
  /**
   * Precache `shell` + selected/all shards to Cache Storage with 0 B WASM RAM.
   * Verifies byte length + `mmh3-128` digest synchronously before writing to Cache Storage.
   */
  precacheToDisk(options?: PrecacheDiskOptions): Promise<number>;
  /**
   * Safely release the decoded WASM `Protocol` handle (`protocol.free()`),
   * waiting for active route leases while keeping Cache Storage shards intact.
   */
  release(): Promise<void>;
  /** Handle a `{ type: 'webui:warm-route', path, buildId }` SW `message` event. */
  handleWarmMessage(event: {
    readonly data: unknown;
    waitUntil?(promise: Promise<unknown>): void;
  }): boolean;
  /** Delete older Cache Storage buckets sharing `prefix` except this manager's bucket. */
  purgeStaleCaches(prefix?: string): Promise<number>;
  /** Inspect current residency and disk-cache telemetry. */
  stats(): Promise<ShardedProtocolStats>;
}

/** True when `request` carries WebUI or browser speculative prefetch headers. */
export function isPrefetchRequest(request: Request): boolean {
  if (request.headers.get('X-WebUI-Prefetch') === '1') return true;
  const purpose = request.headers.get('Sec-Purpose') ?? request.headers.get('Purpose');
  return typeof purpose === 'string' && purpose.toLowerCase().includes('prefetch');
}

/** Type guard for structured `WEBUI_MISSING_SHARD` errors thrown by `webui-wasm`. */
export function isMissingShardError(error: unknown): error is MissingShardErrorLike {
  if (!error || typeof error !== 'object') return false;
  const candidate = error as Record<string, unknown>;
  return candidate.code === 'WEBUI_MISSING_SHARD' && typeof candidate.shardId === 'number';
}

function normalizeAssetUrl(assetBase: string, href: string): string {
  const cleanBase = assetBase.endsWith('/') ? assetBase : `${assetBase}/`;
  const cleanHref = href.startsWith('/') ? href.slice(1) : href;
  return `${cleanBase}${cleanHref}`;
}

function rotl32(x: number, r: number): number {
  return (x << r) | (x >>> (32 - r));
}

function fmix32(h: number): number {
  h ^= h >>> 16;
  h = Math.imul(h, 0x85ebca6b);
  h ^= h >>> 13;
  h = Math.imul(h, 0xc2b2ae35);
  return (h ^ (h >>> 16)) >>> 0;
}

function hexLe32(v: number): string {
  const bswap =
    (((v & 0xff) << 24) |
      ((v & 0xff00) << 8) |
      ((v >>> 8) & 0xff00) |
      ((v >>> 24) & 0xff)) >>>
    0;
  return bswap.toString(16).padStart(8, '0');
}

/**
 * Compute the deterministic `"mmh3-128:<32-lowercase-hex>"` (`MurmurHash3_x86_128`,
 * seed 0) integrity digest of `bytes` synchronously with zero buffer copies.
 * Matches `webui_protocol::shards::shard_hash_prefixed` byte-for-byte.
 */
export function computeShardHash(bytes: Uint8Array): string {
  const C1 = 0x239b961b;
  const C2 = 0xab0e9789;
  const C3 = 0x38b34ae5;
  const C4 = 0xa1e38b93;

  let h1 = 0;
  let h2 = 0;
  let h3 = 0;
  let h4 = 0;

  const len = bytes.byteLength >>> 0;
  const blockBytes = (len >>> 4) * 16;
  const dv = new DataView(bytes.buffer, bytes.byteOffset, len);

  for (let o = 0; o < blockBytes; o += 16) {
    let k1 = Math.imul(dv.getUint32(o, true), C1);
    k1 = Math.imul(rotl32(k1, 15), C2);
    h1 ^= k1;
    h1 = (Math.imul((rotl32(h1, 19) + h2) | 0, 5) + 0x561ccd1b) | 0;

    let k2 = Math.imul(dv.getUint32(o + 4, true), C2);
    k2 = Math.imul(rotl32(k2, 16), C3);
    h2 ^= k2;
    h2 = (Math.imul((rotl32(h2, 17) + h3) | 0, 5) + 0x0bcaa747) | 0;

    let k3 = Math.imul(dv.getUint32(o + 8, true), C3);
    k3 = Math.imul(rotl32(k3, 17), C4);
    h3 ^= k3;
    h3 = (Math.imul((rotl32(h3, 15) + h4) | 0, 5) + 0x96cd1c35) | 0;

    let k4 = Math.imul(dv.getUint32(o + 12, true), C4);
    k4 = Math.imul(rotl32(k4, 18), C1);
    h4 ^= k4;
    h4 = (Math.imul((rotl32(h4, 13) + h1) | 0, 5) + 0x32ac3b17) | 0;
  }

  const rem = len & 15;
  if (rem > 0) {
    const o = blockBytes;
    let k1 = 0;
    let k2 = 0;
    let k3 = 0;
    let k4 = 0;
    /* eslint-disable no-fallthrough */
    switch (rem) {
      case 15:
        k4 ^= bytes[o + 14] << 16;
      case 14:
        k4 ^= bytes[o + 13] << 8;
      case 13:
        k4 ^= bytes[o + 12];
        h4 ^= Math.imul(rotl32(Math.imul(k4, C4), 18), C1);
      case 12:
        k3 ^= bytes[o + 11] << 24;
      case 11:
        k3 ^= bytes[o + 10] << 16;
      case 10:
        k3 ^= bytes[o + 9] << 8;
      case 9:
        k3 ^= bytes[o + 8];
        h3 ^= Math.imul(rotl32(Math.imul(k3, C3), 17), C4);
      case 8:
        k2 ^= bytes[o + 7] << 24;
      case 7:
        k2 ^= bytes[o + 6] << 16;
      case 6:
        k2 ^= bytes[o + 5] << 8;
      case 5:
        k2 ^= bytes[o + 4];
        h2 ^= Math.imul(rotl32(Math.imul(k2, C2), 16), C3);
      case 4:
        k1 ^= bytes[o + 3] << 24;
      case 3:
        k1 ^= bytes[o + 2] << 16;
      case 2:
        k1 ^= bytes[o + 1] << 8;
      case 1:
        k1 ^= bytes[o];
        h1 ^= Math.imul(rotl32(Math.imul(k1, C1), 15), C2);
    }
    /* eslint-enable no-fallthrough */
  }

  h1 ^= len;
  h2 ^= len;
  h3 ^= len;
  h4 ^= len;

  h1 = (h1 + h2 + h3 + h4) | 0;
  h2 = (h2 + h1) | 0;
  h3 = (h3 + h1) | 0;
  h4 = (h4 + h1) | 0;

  h1 = fmix32(h1);
  h2 = fmix32(h2);
  h3 = fmix32(h3);
  h4 = fmix32(h4);

  h1 = (h1 + h2 + h3 + h4) | 0;
  h2 = (h2 + h1) | 0;
  h3 = (h3 + h1) | 0;
  h4 = (h4 + h1) | 0;

  return `mmh3-128:${hexLe32(h1)}${hexLe32(h2)}${hexLe32(h3)}${hexLe32(h4)}`;
}

class Semaphore {
  private active = 0;
  private readonly queue: Array<() => void> = [];

  constructor(private readonly limit: number) {}

  async run<T>(task: () => Promise<T>): Promise<T> {
    if (this.active >= this.limit) {
      await new Promise<void>((resolve) => {
        this.queue.push(resolve);
      });
    }
    this.active += 1;
    try {
      return await task();
    } finally {
      this.active -= 1;
      const next = this.queue.shift();
      if (next) next();
    }
  }
}

/**
 * Create a generation-scoped Service Worker shard protocol manager for a
 * build's `shards.json` manifest.
 */
export function createShardedProtocol<TProtocol extends ShardedWasmProtocol>(
  options: ShardedProtocolOptions<TProtocol>,
): ShardedProtocolManager<TProtocol> {
  const { manifest } = options;
  if (manifest.schema !== 'webui.protocol-shards/v2') {
    throw new Error(
      `[webui-sw] Unsupported shard manifest schema "${String(manifest.schema)}" (expected "webui.protocol-shards/v2"; rebuild with matching webui build)`,
    );
  }
  const assetBase = options.assetBase ?? '/';
  const shellHashShort = manifest.shell.contentHash.replace(/^mmh3-128:/, '').slice(0, 16);
  const cacheName = options.cacheName ?? `webui-shards-${shellHashShort}`;
  const entry = options.entry ?? manifest.entry ?? 'index.html';
  const plugin = options.plugin ?? 'webui';
  const warmMode = options.warmMode ?? 'protocol';
  const maxShards =
    typeof options.maxShards === 'number' && options.maxShards > 0
      ? options.maxShards
      : undefined;
  const fetchFn = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
  const cachesApi = options.cachesImpl ?? (typeof caches !== 'undefined' ? caches : undefined);
  const fetchGate = new Semaphore(Math.max(1, options.maxConcurrentFetches ?? 4));
  const decodeGate = new Semaphore(Math.max(1, options.maxConcurrentDecodes ?? 1));
  const verifiedHrefs = new Set<string>();

  const descriptorsById = new Map<number, ProtocolShardDescriptor>();
  const descriptorsByName = new Map<string, ProtocolShardDescriptor>();
  for (let i = 0; i < manifest.shards.length; i++) {
    const desc = manifest.shards[i];
    descriptorsById.set(desc.id, desc);
    descriptorsByName.set(desc.name, desc);
  }

  let generation = 0;
  let protocol: TProtocol | null = null;
  let shellInitPromise: Promise<TProtocol> | null = null;
  const inFlightShards = new Map<number, Promise<void>>();
  const prefetchedShardBytes = new Map<
    number,
    Promise<{ readonly bytes: Uint8Array; readonly fromCache: boolean }>
  >();
  let activeLeases = 0;
  const leaseWaiters: Array<() => void> = [];

  const normalizeHintPath = (raw: string): string => {
    const q = raw.indexOf('?');
    const h = raw.indexOf('#');
    let end = raw.length;
    if (q !== -1 && q < end) end = q;
    if (h !== -1 && h < end) end = h;
    while (end > 0 && raw.charCodeAt(end - 1) === 47) {
      end -= 1;
    }
    return end === 0 ? '/' : raw.slice(0, end);
  };

  const matchRouteHintShardIds = (requestPath: string): readonly number[] => {
    const hints = manifest.routeHints;
    if (!hints || hints.length === 0) return [];
    const clean = normalizeHintPath(requestPath);
    let bestLen = -1;
    let bestIds: readonly number[] = [];
    for (let i = 0; i < hints.length; i++) {
      const hint = hints[i];
      const prefix = normalizeHintPath(hint.prefix);
      const matches =
        prefix === '/'
          ? clean.startsWith('/')
          : clean === prefix || clean.startsWith(`${prefix}/`);
      if (matches && prefix.length > bestLen) {
        bestLen = prefix.length;
        bestIds = hint.shardIds;
      }
    }
    return bestIds;
  };

  const startHintedShardPrefetch = (requestPath: string): void => {
    if (protocol !== null) return;
    const hintIds = matchRouteHintShardIds(requestPath);
    for (let i = 0; i < hintIds.length; i++) {
      const id = hintIds[i];
      if (prefetchedShardBytes.has(id) || inFlightShards.has(id)) continue;
      const desc = descriptorsById.get(id);
      if (!desc) continue;
      const p = readOrFetchArtifact(desc, false);
      // Swallow unhandled rejections if shell init fails before consumption.
      void p.catch(() => {});
      prefetchedShardBytes.set(id, p);
    }
  };

  let cachePromise: Promise<Cache | null> | null = null;
  const openCache = (): Promise<Cache | null> => {
    if (!cachesApi) return Promise.resolve(null);
    if (!cachePromise) {
      cachePromise = cachesApi.open(cacheName).catch(() => {
        cachePromise = null;
        return null;
      });
    }
    return cachePromise;
  };

  const resolveCtor = async (): Promise<ShardedProtocolConstructor<TProtocol>> => {
    const provider = options.Protocol;
    if (typeof provider === 'function' && !('fromShell' in provider)) {
      return provider();
    }
    return provider as ShardedProtocolConstructor<TProtocol>;
  };

  const readOrFetchArtifact = async (
    artifact: ProtocolArtifactDescriptor,
    verifyInJs: boolean,
  ): Promise<{ readonly bytes: Uint8Array; readonly fromCache: boolean }> => {
    const url = normalizeAssetUrl(assetBase, artifact.href);
    const cache = await openCache();
    if (cache) {
      const hit = await cache.match(url);
      if (hit) {
        const bytes = new Uint8Array(await hit.arrayBuffer());
        if (bytes.byteLength === artifact.byteLength) {
          if (!verifyInJs || verifiedHrefs.has(artifact.href)) {
            return { bytes, fromCache: true };
          }
          if (computeShardHash(bytes) === artifact.contentHash) {
            verifiedHrefs.add(artifact.href);
            return { bytes, fromCache: true };
          }
        }
        // Corrupt or truncated cached artifact -> evict before refetching.
        verifiedHrefs.delete(artifact.href);
        await cache.delete(url);
      }
    }

    return fetchGate.run(async () => {
      const response = await fetchFn(url, { credentials: 'same-origin' });
      if (!response.ok) {
        throw new Error(`[webui-sw] Failed to fetch ${url}: HTTP ${response.status}`);
      }
      const bytes = new Uint8Array(await response.arrayBuffer());
      if (bytes.byteLength !== artifact.byteLength) {
        throw new Error(
          `[webui-sw] Artifact length mismatch for ${url}: expected ${artifact.byteLength}, got ${bytes.byteLength}`,
        );
      }
      if (verifyInJs) {
        const digest = computeShardHash(bytes);
        if (digest !== artifact.contentHash) {
          throw new Error(
            `[webui-sw] Artifact digest mismatch for ${url}: expected ${artifact.contentHash}, got ${digest}`,
          );
        }
        verifiedHrefs.add(artifact.href);
      }
      if (cache && verifyInJs) {
        const copy = new Uint8Array(bytes.byteLength);
        copy.set(bytes);
        await cache.put(
          url,
          new Response(copy.buffer, {
            headers: {
              'Content-Type': 'application/octet-stream',
              'Cache-Control': 'public, max-age=31536000, immutable',
            },
          }),
        );
      }
      return { bytes, fromCache: false };
    });
  };

  const cacheVerifiedBytes = async (
    artifact: ProtocolArtifactDescriptor,
    bytes: Uint8Array,
  ): Promise<void> => {
    const cache = await openCache();
    if (!cache) return;
    const url = normalizeAssetUrl(assetBase, artifact.href);
    const existing = await cache.match(url);
    if (existing) return;
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    await cache.put(
      url,
      new Response(copy.buffer, {
        headers: {
          'Content-Type': 'application/octet-stream',
          'Cache-Control': 'public, max-age=31536000, immutable',
        },
      }),
    );
  };

  const ensureShell = async (): Promise<TProtocol> => {
    if (protocol) return protocol;
    if (shellInitPromise) return shellInitPromise;

    const myGen = generation;
    const task = (async () => {
      const [ctor, shellArtifact] = await Promise.all([
        resolveCtor(),
        readOrFetchArtifact(manifest.shell, true),
      ]);
      if (myGen !== generation) {
        throw new Error('[webui-sw] Protocol released during shell initialization');
      }
      const instance = await decodeGate.run(async () => {
        if (myGen !== generation) {
          throw new Error('[webui-sw] Protocol released before shell decode');
        }
        return ctor.fromShell(shellArtifact.bytes, plugin);
      });
      if (myGen !== generation) {
        instance.free();
        throw new Error('[webui-sw] Protocol released after shell decode');
      }
      if (instance.buildId() !== manifest.buildId) {
        instance.free();
        throw new Error(
          `[webui-sw] Shell buildId mismatch: manifest=${manifest.buildId}, shell=${instance.buildId()}`,
        );
      }
      if (maxShards !== undefined) {
        instance.setMaxLoadedShards(maxShards);
      }
      protocol = instance;
      return instance;
    })();

    shellInitPromise = task;
    try {
      return await task;
    } finally {
      if (Object.is(shellInitPromise, task)) shellInitPromise = null;
    }
  };

  const loadOneShard = async (proto: TProtocol, shardId: number, myGen: number): Promise<void> => {
    const existing = inFlightShards.get(shardId);
    if (existing) {
      await existing;
      return;
    }
    const desc = descriptorsById.get(shardId);
    if (!desc) {
      throw new Error(`[webui-sw] Unknown shard ID ${shardId} in manifest`);
    }

    const work = (async () => {
      // Single integrity check: Rust `loadShard()` verifies exact byte length + `mmh3-128`.
      // Reuse any 1-RTT hinted prefetch in flight, and cache only AFTER `loadShard()` succeeds
      // (skipping copy when already served from Cache Storage).
      const prefetched = prefetchedShardBytes.get(shardId);
      if (prefetched) prefetchedShardBytes.delete(shardId);
      const { bytes, fromCache } = prefetched
        ? await prefetched
        : await readOrFetchArtifact(desc, false);
      if (myGen !== generation || protocol !== proto) {
        return;
      }
      let cacheCopy: Uint8Array | null = null;
      if (!fromCache) {
        cacheCopy = new Uint8Array(bytes.byteLength);
        cacheCopy.set(bytes);
      }
      await decodeGate.run(async () => {
        if (myGen !== generation || protocol !== proto) return;
        proto.loadShard(shardId, bytes);
      });
      if (cacheCopy && myGen === generation) {
        void cacheVerifiedBytes(desc, cacheCopy).catch(() => {});
      }
    })();

    inFlightShards.set(shardId, work);
    try {
      await work;
    } finally {
      if (Object.is(inFlightShards.get(shardId), work)) {
        inFlightShards.delete(shardId);
      }
    }
  };

  const loadShardIdsInOrder = async (
    proto: TProtocol,
    ids: Uint32Array | readonly number[],
    myGen: number,
  ): Promise<void> => {
    if (ids.length === 0) return;
    // Fetch & load in parallel through bounded fetch/decode semaphores.
    const tasks: Array<Promise<void>> = [];
    for (let i = 0; i < ids.length; i++) {
      tasks.push(loadOneShard(proto, ids[i], myGen));
    }
    await Promise.all(tasks);
  };

  const acquireLease = (): void => {
    activeLeases += 1;
  };

  const releaseLease = (): void => {
    activeLeases = Math.max(0, activeLeases - 1);
    if (activeLeases === 0 && leaseWaiters.length > 0) {
      while (leaseWaiters.length > 0) {
        const wake = leaseWaiters.shift();
        if (wake) wake();
      }
    }
  };

  const ensureRoute = async (
    requestPath: string,
    mode: 'buffered' | 'streaming' = 'buffered',
  ): Promise<void> => {
    await withPreparedRoute(requestPath, mode, () => {});
  };

  const withPreparedRoute = async <T>(
    requestPath: string,
    mode: 'buffered' | 'streaming',
    fn: (route: PreparedShardRouteHandle, protocol: TProtocol) => Promise<T> | T,
  ): Promise<T> => {
    // 1-RTT cold boot: start `ensureShell()` first so `shell.bin` is never queued
    // behind hinted shards, then immediately kick off hinted shard fetches in parallel.
    const hintedIds = protocol === null ? matchRouteHintShardIds(requestPath) : [];
    const clearHints = (): void => {
      for (let i = 0; i < hintedIds.length; i++) {
        prefetchedShardBytes.delete(hintedIds[i]);
      }
    };
    let proto: TProtocol;
    let myGen: number;
    while (true) {
      const shellPromise = ensureShell();
      if (hintedIds.length > 0 && protocol === null) {
        startHintedShardPrefetch(requestPath);
      }
      try {
        proto = await shellPromise;
      } catch (error) {
        clearHints();
        throw error;
      }
      if (protocol === proto) {
        myGen = generation;
        break;
      }
      // `release()` freed `proto` during the await microtask; re-initialize cleanly.
    }
    let route: PreparedShardRouteHandle;
    try {
      route = proto.prepareShardRoute(entry, requestPath, mode);
    } catch (error) {
      clearHints();
      throw error;
    }
    acquireLease();
    try {
      const missing = route.missingShardIds();
      if (missing.length > 0) {
        await loadShardIdsInOrder(proto, missing, myGen);
        if (myGen !== generation || protocol !== proto) {
          throw new Error('[webui-sw] Protocol released while loading route shards');
        }
        route.refresh();
      }
      clearHints();
      return await fn(route, proto);
    } finally {
      clearHints();
      try {
        route.free();
      } catch {
        // Ignore already-freed WASM handle.
      }
      releaseLease();
    }
  };

  let capBoostUsers = 0;
  const runTypedBufferedWithRetry = (
    requestPath: string,
    run: (route: PreparedShardRouteHandle) => string,
  ): Promise<string> =>
    withPreparedRoute(requestPath, 'buffered', async (route, proto) => {
      // Keep the single `PreparedShardRoute` open across bounded `WEBUI_MISSING_SHARD`
      // retries so Rust reservations keep `requiredShardIds` pinned (preventing LRU
      // eviction livelock when e.g. `maxShards: 2` and a route needs `common + route + overlays`).
      const myGen = generation;
      const retriedShards = new Set<number>();
      let boostedCap = false;
      try {
        while (true) {
          try {
            return run(route);
          } catch (error) {
            if (!isMissingShardError(error) || retriedShards.has(error.shardId)) {
              throw error;
            }
            retriedShards.add(error.shardId);
            if (maxShards !== undefined && retriedShards.size > 1) {
              const needed = route.requiredShardIds().length + retriedShards.size;
              if (needed > maxShards) {
                if (!boostedCap) {
                  boostedCap = true;
                  capBoostUsers += 1;
                }
                proto.setMaxLoadedShards(needed);
              }
            }
            await loadOneShard(proto, error.shardId, myGen);
            if (myGen !== generation || protocol !== proto) {
              throw new Error('[webui-sw] Protocol released while loading dynamic shard');
            }
            route.refresh();
          }
        }
      } finally {
        if (boostedCap) {
          capBoostUsers = Math.max(0, capBoostUsers - 1);
          if (capBoostUsers === 0 && maxShards !== undefined && protocol === proto) {
            proto.setMaxLoadedShards(maxShards);
          }
        }
      }
    });

  const renderPartial = (
    requestPath: string,
    stateJson: string,
    styleInventory = '',
  ): Promise<string> =>
    runTypedBufferedWithRetry(requestPath, (route) => {
      if (typeof route.renderPartial !== 'function') {
        throw new Error('[webui-sw] Loaded WASM handler does not include handler-partial');
      }
      return route.renderPartial(stateJson, styleInventory);
    });

  const renderBuffered = (
    requestPath: string,
    stateJson: string,
    renderOptions?: ShardedRenderOptions,
  ): Promise<string> =>
    runTypedBufferedWithRetry(requestPath, (route) => route.render(stateJson, renderOptions));

  const precacheToDisk = async (precacheOpts: PrecacheDiskOptions = {}): Promise<number> => {
    const targetIds = new Set<number>();
    if (precacheOpts.shardNames && precacheOpts.shardNames.length > 0) {
      for (let i = 0; i < precacheOpts.shardNames.length; i++) {
        const desc = descriptorsByName.get(precacheOpts.shardNames[i]);
        if (desc) {
          targetIds.add(desc.id);
          for (let j = 0; j < desc.dependsOn.length; j++) targetIds.add(desc.dependsOn[j]);
        }
      }
    } else if (precacheOpts.mode === 'offline-routes' && manifest.offlineRoutes?.length) {
      for (let i = 0; i < manifest.offlineRoutes.length; i++) {
        const ids = manifest.offlineRoutes[i].shardIds;
        for (let j = 0; j < ids.length; j++) targetIds.add(ids[j]);
      }
    } else {
      for (let i = 0; i < manifest.shards.length; i++) {
        targetIds.add(manifest.shards[i].id);
      }
    }

    // 0 B WASM RAM: verify synchronously via `mmh3-128` and write straight to Cache Storage.
    await readOrFetchArtifact(manifest.shell, true);
    let cachedCount = 1;
    const tasks: Array<Promise<void>> = [];
    for (const id of targetIds) {
      const desc = descriptorsById.get(id);
      if (!desc) continue;
      tasks.push(
        readOrFetchArtifact(desc, true).then(() => {
          cachedCount += 1;
        }),
      );
    }
    await Promise.all(tasks);
    return cachedCount;
  };

  const release = async (): Promise<void> => {
    generation += 1;
    inFlightShards.clear();
    prefetchedShardBytes.clear();
    if (activeLeases > 0) {
      await new Promise<void>((resolve) => {
        leaseWaiters.push(resolve);
      });
    }
    const current = protocol;
    protocol = null;
    if (current) {
      try {
        current.free();
      } catch {
        // Ignore double-free.
      }
    }
  };

  const warmCacheForPath = async (requestPath: string): Promise<void> => {
    const targetIds = new Set<number>();
    const hinted = matchRouteHintShardIds(requestPath);
    const collectWithDeps = (ids: readonly number[]): void => {
      const stack: number[] = [];
      for (let i = 0; i < ids.length; i++) stack.push(ids[i]);
      while (stack.length > 0) {
        const id = stack.pop()!;
        if (targetIds.has(id)) continue;
        targetIds.add(id);
        const desc = descriptorsById.get(id);
        if (desc) {
          for (let j = 0; j < desc.dependsOn.length; j++) {
            stack.push(desc.dependsOn[j]);
          }
        }
      }
    };
    if (hinted.length > 0) {
      collectWithDeps(hinted);
    } else if (manifest.offlineRoutes?.length) {
      for (let i = 0; i < manifest.offlineRoutes.length; i++) {
        collectWithDeps(manifest.offlineRoutes[i].shardIds);
      }
    }
    await readOrFetchArtifact(manifest.shell, true);
    const tasks: Array<Promise<unknown>> = [];
    for (const id of targetIds) {
      const desc = descriptorsById.get(id);
      if (desc) tasks.push(readOrFetchArtifact(desc, true));
    }
    await Promise.all(tasks);
  };

  const handleWarmMessage = (event: {
    readonly data: unknown;
    waitUntil?(promise: Promise<unknown>): void;
  }): boolean => {
    const data = event.data as Partial<WarmRouteMessage> | null | undefined;
    if (!data || data.type !== 'webui:warm-route' || typeof data.path !== 'string') {
      return false;
    }
    if (data.buildId && data.buildId !== manifest.buildId) {
      return true;
    }
    const work =
      warmMode === 'cache-only'
        ? warmCacheForPath(data.path).catch(() => undefined)
        : ensureRoute(data.path, 'buffered').catch(() => undefined);
    event.waitUntil?.(work);
    return true;
  };

  const purgeStaleCaches = async (prefix = 'webui-shards-'): Promise<number> => {
    if (!cachesApi) return 0;
    const names = await cachesApi.keys();
    let deleted = 0;
    await Promise.all(
      names
        .filter((name) => name.startsWith(prefix) && name !== cacheName)
        .map(async (name) => {
          if (await cachesApi.delete(name)) deleted += 1;
        }),
    );
    return deleted;
  };

  const stats = async (): Promise<ShardedProtocolStats> => {
    const loadedIds = protocol ? Array.from(protocol.loadedShards()) : [];
    let loadedShardBytes = 0;
    for (let i = 0; i < loadedIds.length; i++) {
      loadedShardBytes += descriptorsById.get(loadedIds[i])?.byteLength ?? 0;
    }
    let cachedShardCount = 0;
    const cache = await openCache();
    if (cache) {
      try {
        cachedShardCount = (await cache.keys()).length;
      } catch {
        cachedShardCount = 0;
      }
    }
    return {
      buildId: manifest.buildId,
      shellHash: manifest.shell.contentHash,
      wasmLoaded: protocol !== null,
      shellBytes: manifest.shell.byteLength,
      loadedShardIds: loadedIds,
      loadedShardBytes,
      cachedShardCount,
    };
  };

  return {
    ensureShell,
    ensureRoute,
    withPreparedRoute,
    renderPartial,
    renderBuffered,
    precacheToDisk,
    release,
    handleWarmMessage,
    purgeStaleCaches,
    stats,
  };
}
