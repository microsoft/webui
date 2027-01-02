// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  computeShardHash,
  createShardedProtocol,
  isMissingShardError,
  isPrefetchRequest,
  type PreparedShardRouteHandle,
  type ProtocolShardManifest,
  type ShardedWasmProtocol,
} from './sw-shards.js';

function makeMemoryCaches(): CacheStorage {
  const buckets = new Map<string, Map<string, ArrayBuffer>>();
  return {
    async open(name: string) {
      let map = buckets.get(name);
      if (!map) {
        map = new Map();
        buckets.set(name, map);
      }
      const cache: Cache = {
        async match(req: RequestInfo | URL) {
          const key = typeof req === 'string' ? req : req instanceof URL ? req.href : req.url;
          const buf = map!.get(key);
          return buf ? new Response(buf.slice(0)) : undefined;
        },
        async put(req: RequestInfo | URL, resp: Response) {
          const key = typeof req === 'string' ? req : req instanceof URL ? req.href : req.url;
          map!.set(key, await resp.arrayBuffer());
        },
        async delete(req: RequestInfo | URL) {
          const key = typeof req === 'string' ? req : req instanceof URL ? req.href : req.url;
          return map!.delete(key);
        },
        async keys() {
          return [...map!.keys()].map((k) => new Request(`https://example.test${k}`));
        },
      } as unknown as Cache;
      return cache;
    },
    async keys() {
      return [...buckets.keys()];
    },
    async delete(name: string) {
      return buckets.delete(name);
    },
    async has(name: string) {
      return buckets.has(name);
    },
    async match() {
      return undefined;
    },
  };
}

function buildTestFixture() {
  const shellBytes = new Uint8Array([0, 87, 85, 83, 72, 76, 48, 49, 1, 2, 3]);
  const mailBytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 10, 20]);
  const overlayBytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 30, 40, 50]);
  const manifest: ProtocolShardManifest = {
    schema: 'webui.protocol-shards/v2',
    buildId: 'sha256:build111',
    entry: 'index.html',
    shell: {
      href: 'protocol-shards/shell.aaa.bin',
      contentHash: computeShardHash(shellBytes),
      byteLength: shellBytes.byteLength,
    },
    shards: [
      {
        id: 1,
        name: 'mail',
        href: 'protocol-shards/shard.mail.bbb.bin',
        contentHash: computeShardHash(mailBytes),
        byteLength: mailBytes.byteLength,
        dependsOn: [],
        recordCount: 2,
      },
      {
        id: 2,
        name: 'overlays',
        href: 'protocol-shards/shard.overlays.ccc.bin',
        contentHash: computeShardHash(overlayBytes),
        byteLength: overlayBytes.byteLength,
        dependsOn: [],
        recordCount: 1,
      },
    ],
    offlineRoutes: [{ path: '/mail', shardIds: [1] }],
  };

  const payloads = new Map<string, Uint8Array>([
    [`/${manifest.shell.href}`, shellBytes],
    [`/${manifest.shards[0].href}`, mailBytes],
    [`/${manifest.shards[1].href}`, overlayBytes],
  ]);

  let fetchCalls = 0;
  let maxInFlightDecodes = 0;
  let activeDecodes = 0;
  let protocolConstructs = 0;
  let protocolFrees = 0;

  const fetchImpl = (async (input: RequestInfo | URL) => {
    fetchCalls += 1;
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    const bytes = payloads.get(url);
    if (!bytes) return new Response(null, { status: 404 });
    return new Response(bytes.slice(0));
  }) as typeof fetch;

  class MockProtocol implements ShardedWasmProtocol {
    readonly loaded = new Set<number>();
    freed = false;
    maxCap: number | undefined;

    static fromShell(_bytes: Uint8Array): MockProtocol {
      protocolConstructs += 1;
      return new MockProtocol();
    }

    buildId(): string {
      return manifest.buildId;
    }

    loadShard(id: number): void {
      activeDecodes += 1;
      maxInFlightDecodes = Math.max(maxInFlightDecodes, activeDecodes);
      this.loaded.add(id);
      activeDecodes -= 1;
    }

    evictShard(id: number): boolean {
      return this.loaded.delete(id);
    }

    loadedShards(): Uint32Array {
      return new Uint32Array([...this.loaded]);
    }

    setMaxLoadedShards(cap?: number): void {
      this.maxCap = cap;
    }

    prepareShardRoute(_entry: string, path: string): PreparedShardRouteHandle {
      const req = path.startsWith('/mail') ? [1] : [];
      let missing = req.filter((id) => !this.loaded.has(id));
      const self = this;
      return {
        requiredShardIds: () => new Uint32Array(req),
        missingShardIds: () => new Uint32Array(missing),
        isReady: () => missing.length === 0,
        refresh: () => {
          missing = req.filter((id) => !self.loaded.has(id));
          return missing.length === 0;
        },
        render: (stateJson: string, options?: { nonce?: string }) => {
          if (stateJson.includes('"overlay":true') && !self.loaded.has(2)) {
            const err = Object.assign(new Error('missing overlays'), {
              code: 'WEBUI_MISSING_SHARD' as const,
              shardId: 2,
              shardName: 'overlays',
            });
            throw err;
          }
          const nonceTag = options?.nonce ? `:nonce=${options.nonce}` : '';
          return `<html>${path}:${stateJson}${nonceTag}</html>`;
        },
        renderPartial: (stateJson: string, inv: string) => {
          if (stateJson.includes('"overlay":true') && !self.loaded.has(2)) {
            const err = Object.assign(new Error('missing overlays'), {
              code: 'WEBUI_MISSING_SHARD' as const,
              shardId: 2,
              shardName: 'overlays',
            });
            throw err;
          }
          return JSON.stringify({ path, inv, loaded: [...self.loaded] });
        },
        free() {},
      };
    }

    free(): void {
      this.freed = true;
      protocolFrees += 1;
    }
  }

  return {
    manifest,
    fetchImpl,
    MockProtocol,
    counters: () => ({
      fetchCalls,
      maxInFlightDecodes,
      protocolConstructs,
      protocolFrees,
    }),
  };
}

test('precacheToDisk caches shell and offlineRoutes with 0 WASM instantiation', async () => {
  const { manifest, fetchImpl, MockProtocol, counters } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();
  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest,
    fetchImpl,
    cachesImpl,
  });

  const cached = await manager.precacheToDisk({ mode: 'offline-routes' });
  assert.equal(cached, 2); // shell + mail (NOT overlays!)
  assert.equal(counters().protocolConstructs, 0);

  const st = await manager.stats();
  assert.equal(st.wasmLoaded, false);
  assert.equal(st.cachedShardCount, 2);
});

test('renderPartial deduplicates concurrent loads and auto-retries typed WEBUI_MISSING_SHARD once', async () => {
  const { manifest, fetchImpl, MockProtocol, counters } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();
  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest,
    fetchImpl,
    cachesImpl,
    maxShards: 2,
  });

  // Concurrent warm + render for /mail deduplicates shard 1 fetch!
  const [r1, r2] = await Promise.all([
    manager.renderPartial('/mail', '{"overlay":false}', 'inv-page1'),
    manager.renderPartial('/mail', '{"overlay":false}', 'inv-page1'),
  ]);
  assert.equal(r1, r2);
  assert.equal(counters().fetchCalls, 2); // 1 shell + 1 mail shard (deduplicated!)
  assert.equal(counters().maxInFlightDecodes, 1);

  // Dynamically active cross-shard lazy overlay triggers 1 bounded retry for shard 2!
  const withOverlay = await manager.renderPartial('/mail', '{"overlay":true}', 'inv-page1');
  const parsed = JSON.parse(withOverlay) as { loaded: number[] };
  assert.deepEqual(parsed.loaded.sort(), [1, 2]);
});

test('withPreparedRoute is strictly single-execution and release() waits for active leases', async () => {
  const { manifest, fetchImpl, MockProtocol, counters } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();
  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest,
    fetchImpl,
    cachesImpl,
  });

  let sideEffects = 0;
  let releaseCalledBeforeLeaseDone = false;
  let signalLeaseAcquired!: () => void;
  const leaseAcquired = new Promise<void>((r) => {
    signalLeaseAcquired = r;
  });
  let finishLease!: () => void;
  const leaseGate = new Promise<void>((r) => {
    finishLease = r;
  });

  const activeWork = manager.withPreparedRoute('/mail', 'buffered', async () => {
    sideEffects += 1;
    signalLeaseAcquired();
    await leaseGate;
    assert.equal(counters().protocolFrees, 0, 'must not free while lease is active');
    return 'done';
  });

  // Deterministically wait until the route lease is active before starting release().
  await leaseAcquired;
  const releasePromise = manager.release().then(() => {
    releaseCalledBeforeLeaseDone = counters().protocolFrees === 1;
  });
  finishLease();

  assert.equal(await activeWork, 'done');
  await releasePromise;
  assert.equal(sideEffects, 1);
  assert.equal(releaseCalledBeforeLeaseDone, true);
  assert.equal(counters().protocolFrees, 1);
});

test('handleWarmMessage ignores mismatched buildId, isPrefetchRequest detects headers, and purgeStaleCaches cleans old buckets', async () => {
  const { manifest, fetchImpl, MockProtocol, counters } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();
  await cachesImpl.open('webui-shards-old000');

  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest,
    fetchImpl,
    cachesImpl,
    warmMode: 'cache-only',
  });

  const staleHandled = manager.handleWarmMessage({
    data: { type: 'webui:warm-route', path: '/mail', buildId: 'sha256:stale' },
  });
  assert.equal(staleHandled, true);
  assert.equal(counters().fetchCalls, 0);

  let waitPromise: Promise<unknown> | undefined;
  const validHandled = manager.handleWarmMessage({
    data: { type: 'webui:warm-route', path: '/mail', buildId: manifest.buildId },
    waitUntil(p) {
      waitPromise = p;
    },
  });
  assert.equal(validHandled, true);
  await waitPromise;
  assert.equal(counters().protocolConstructs, 0); // cache-only mode does not wake WASM!

  const deleted = await manager.purgeStaleCaches();
  assert.equal(deleted, 1);

  assert.equal(
    isPrefetchRequest(new Request('https://example.test/mail', { headers: { 'X-WebUI-Prefetch': '1' } })),
    true,
  );
  assert.equal(
    isPrefetchRequest(new Request('https://example.test/mail', { headers: { 'Sec-Purpose': 'prefetch' } })),
    true,
  );
  assert.equal(isPrefetchRequest(new Request('https://example.test/mail')), false);
  assert.equal(
    isMissingShardError(Object.assign(new Error('x'), { code: 'WEBUI_MISSING_SHARD', shardId: 1 })),
    true,
  );
  assert.equal(isMissingShardError(new Error('other')), false);
});

test('routeHints fetches shell and initial route shard in parallel (1 RTT) and renderBuffered forwards nonce', async () => {
  const { manifest, fetchImpl, MockProtocol } = buildTestFixture();
  const hintedManifest: ProtocolShardManifest = {
    ...manifest,
    routeHints: [{ prefix: '/mail', shardIds: [1] }],
  };
  const cachesImpl = makeMemoryCaches();
  const requestedUrls: string[] = [];
  let signalBothStarted!: () => void;
  const bothStarted = new Promise<void>((r) => {
    signalBothStarted = r;
  });
  let releaseShell!: () => void;
  const shellGate = new Promise<void>((r) => {
    releaseShell = r;
  });

  const parallelFetch: typeof fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input.toString();
    requestedUrls.push(url);
    if (requestedUrls.length === 2) {
      signalBothStarted();
    }
    if (url.includes('shell')) {
      await shellGate;
    }
    return fetchImpl(input, init);
  };

  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest: hintedManifest,
    fetchImpl: parallelFetch,
    cachesImpl,
  });

  const renderPromise = manager.renderBuffered('/mail', '{"overlay":false}', {
    nonce: 'csp-abc',
  });

  // Deterministically wait until shard 1 has started while shell is still blocked!
  await bothStarted;
  assert.equal(requestedUrls.length, 2, 'shell and hinted shard must start in parallel (1 RTT)');
  assert.ok(requestedUrls[0].includes('shell'), 'shell.bin must be requested first');
  assert.ok(requestedUrls.some((u) => u.includes('shard.mail')));

  releaseShell();
  const html = await renderPromise;
  assert.equal(html, '<html>/mail:{"overlay":false}:nonce=csp-abc</html>');
  assert.equal(requestedUrls.length, 2, 'hinted shard must not be fetched twice');
});

test('maxShards: 2 does not livelock when buffered render retries a dynamic overlay shard', async () => {
  const bytesByPath = new Map<string, Uint8Array>([
    ['/protocol-shards/shell.aaa.bin', new TextEncoder().encode('shell-bytes')],
    ['/protocol-shards/shard.common.111.bin', new TextEncoder().encode('common-bytes')],
    ['/protocol-shards/shard.mail.222.bin', new TextEncoder().encode('mail-bytes')],
    ['/protocol-shards/shard.overlays.333.bin', new TextEncoder().encode('overlays-bytes')],
  ]);
  const manifest: ProtocolShardManifest = {
    schema: 'webui.protocol-shards/v2',
    buildId: 'sha256:livelock-test',
    entry: 'index.html',
    shell: {
      href: 'protocol-shards/shell.aaa.bin',
      contentHash: computeShardHash(bytesByPath.get('/protocol-shards/shell.aaa.bin')!),
      byteLength: bytesByPath.get('/protocol-shards/shell.aaa.bin')!.byteLength,
    },
    shards: [
      {
        id: 1,
        name: 'common',
        href: 'protocol-shards/shard.common.111.bin',
        contentHash: computeShardHash(bytesByPath.get('/protocol-shards/shard.common.111.bin')!),
        byteLength: bytesByPath.get('/protocol-shards/shard.common.111.bin')!.byteLength,
        dependsOn: [],
        recordCount: 2,
      },
      {
        id: 2,
        name: 'mail',
        href: 'protocol-shards/shard.mail.222.bin',
        contentHash: computeShardHash(bytesByPath.get('/protocol-shards/shard.mail.222.bin')!),
        byteLength: bytesByPath.get('/protocol-shards/shard.mail.222.bin')!.byteLength,
        dependsOn: [1],
        recordCount: 4,
      },
      {
        id: 3,
        name: 'overlays',
        href: 'protocol-shards/shard.overlays.333.bin',
        contentHash: computeShardHash(bytesByPath.get('/protocol-shards/shard.overlays.333.bin')!),
        byteLength: bytesByPath.get('/protocol-shards/shard.overlays.333.bin')!.byteLength,
        dependsOn: [1],
        recordCount: 2,
      },
    ],
    routeHints: [{ prefix: '/mail', shardIds: [1, 2] }],
  };

  const startedUrls: string[] = [];
  let signalAllThreeStarted!: () => void;
  const allThreeStarted = new Promise<void>((r) => {
    signalAllThreeStarted = r;
  });
  let releaseShell!: () => void;
  const shellGate = new Promise<void>((r) => {
    releaseShell = r;
  });
  const fetchImpl: typeof fetch = async (input) => {
    const url = typeof input === 'string' ? input : input.toString();
    startedUrls.push(url);
    if (startedUrls.length === 3) {
      signalAllThreeStarted();
    }
    if (url.includes('shell')) await shellGate;
    const path = new URL(url, 'https://example.test').pathname;
    const body = bytesByPath.get(path);
    if (!body) return new Response(null, { status: 404 });
    return new Response(body.slice().buffer, { status: 200 });
  };

  let prepareCount = 0;
  let maxCap: number | undefined;
  class ReservationAwareProtocol implements ShardedWasmProtocol {
    readonly loaded = new Set<number>();
    readonly lru: number[] = [];
    readonly reservations = new Map<number, number>();
    static fromShell(): ReservationAwareProtocol {
      return new ReservationAwareProtocol();
    }
    buildId(): string {
      return manifest.buildId;
    }
    loadShard(id: number): void {
      if (!this.loaded.has(id)) {
        // Mirror Rust `evict_lru_to_fit`: evict ONLY unreserved shards while at/over cap.
        while (maxCap !== undefined && this.loaded.size >= maxCap) {
          const idx = this.lru.findIndex((cand) => (this.reservations.get(cand) ?? 0) === 0);
          if (idx === -1) break;
          const [evicted] = this.lru.splice(idx, 1);
          this.loaded.delete(evicted);
        }
        this.loaded.add(id);
      }
      const existing = this.lru.indexOf(id);
      if (existing !== -1) this.lru.splice(existing, 1);
      this.lru.push(id);
    }
    evictShard(id: number): boolean {
      return this.loaded.delete(id);
    }
    loadedShards(): Uint32Array {
      return new Uint32Array([...this.loaded]);
    }
    setMaxLoadedShards(cap?: number): void {
      maxCap = cap;
    }
    prepareShardRoute(): PreparedShardRouteHandle {
      prepareCount += 1;
      const req = [1, 2];
      for (const id of req) {
        this.reservations.set(id, (this.reservations.get(id) ?? 0) + 1);
      }
      let missing = req.filter((id) => !this.loaded.has(id));
      let freed = false;
      const self = this;
      return {
        requiredShardIds: () => new Uint32Array(req),
        missingShardIds: () => new Uint32Array(missing),
        isReady: () => missing.length === 0,
        refresh: () => {
          missing = req.filter((id) => !self.loaded.has(id));
          return missing.length === 0;
        },
        render: () => {
          if (!self.loaded.has(1) || !self.loaded.has(2)) {
            throw new Error('required shard was evicted during retry!');
          }
          if (!self.loaded.has(3)) {
            throw Object.assign(new Error('missing overlays'), {
              code: 'WEBUI_MISSING_SHARD' as const,
              shardId: 3,
              shardName: 'overlays',
            });
          }
          return '<html>ok-with-overlay</html>';
        },
        free: () => {
          if (freed) return;
          freed = true;
          for (const id of req) {
            self.reservations.set(id, Math.max(0, (self.reservations.get(id) ?? 1) - 1));
          }
        },
      };
    }
    free(): void {}
  }

  const manager = createShardedProtocol({
    Protocol: ReservationAwareProtocol,
    manifest,
    fetchImpl,
    cachesImpl: makeMemoryCaches(),
    maxShards: 2,
  });

  const htmlPromise = manager.renderBuffered('/mail/inbox', '{}');
  // Under default maxConcurrentFetches=4, shell + common + mail ALL start in parallel (1 RTT)!
  await allThreeStarted;
  assert.equal(startedUrls.length, 3, 'shell + common + mail must all overlap in 1 RTT by default');
  assert.ok(startedUrls[0].includes('shell'), 'shell.bin must start first');

  releaseShell();
  assert.equal(await htmlPromise, '<html>ok-with-overlay</html>');
  assert.equal(prepareCount, 1, 'retry must hold the single PreparedShardRoute reservation open');
});

test('throwing prepareShardRoute and release() racing a pending request never leak leases', async () => {
  const { manifest, fetchImpl, MockProtocol, counters } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();
  let failNextPrepare = true;

  class FlakyPrepareProtocol extends MockProtocol {
    static override fromShell(bytes: Uint8Array): FlakyPrepareProtocol {
      const base = MockProtocol.fromShell(bytes);
      Object.setPrototypeOf(base, FlakyPrepareProtocol.prototype);
      return base as FlakyPrepareProtocol;
    }
    override prepareShardRoute(
      entry: string,
      path: string,
    ): PreparedShardRouteHandle {
      if (failNextPrepare) {
        failNextPrepare = false;
        throw new Error('bad entry');
      }
      return super.prepareShardRoute(entry, path);
    }
  }

  const manager = createShardedProtocol({
    Protocol: FlakyPrepareProtocol,
    manifest,
    fetchImpl,
    cachesImpl,
    maxShards: 0, // normalized to unlimited
  });

  // 1. Synchronous throw in prepareShardRoute must not leak activeLeases.
  await assert.rejects(() => manager.renderBuffered('/mail', '{}'), /bad entry/);
  // Subsequent release() must resolve immediately (not hang waiting on leaked lease).
  await manager.release();
  assert.equal(counters().protocolFrees, 1);

  // 2. release() racing a pending withPreparedRoute after ensureShell() resolves must
  //    re-initialize cleanly without touching the freed handle or hanging release().
  await manager.ensureShell();
  const pendingRender = manager.renderBuffered('/mail', '{"overlay":false}');
  await manager.release();
  const html = await pendingRender;
  assert.equal(html, '<html>/mail:{"overlay":false}</html>');
  await manager.release();
  assert.equal(counters().protocolFrees, 3);
});

test('cache-only warm scopes to routeHints, skips redundant re-hashing, and swallows fetch errors', async () => {
  const { manifest, fetchImpl, MockProtocol } = buildTestFixture();
  const hintedManifest: ProtocolShardManifest = {
    ...manifest,
    offlineRoutes: [],
    routeHints: [{ prefix: '/mail', shardIds: [1] }],
  };
  const cachesImpl = makeMemoryCaches();
  const fetched: string[] = [];
  let failNetwork = false;
  const trackingFetch: typeof fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input.toString();
    fetched.push(url);
    if (failNetwork) {
      return new Response(null, { status: 503 });
    }
    return fetchImpl(input, init);
  };

  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest: hintedManifest,
    fetchImpl: trackingFetch,
    cachesImpl,
    warmMode: 'cache-only',
  });

  let wait1: Promise<unknown> | undefined;
  manager.handleWarmMessage({
    data: { type: 'webui:warm-route', path: '/mail/inbox', buildId: hintedManifest.buildId },
    waitUntil(p) {
      wait1 = p;
    },
  });
  await wait1;
  // Must only fetch shell + hinted shard 1 (NOT shard 2 overlays!).
  assert.equal(fetched.length, 2);
  assert.ok(fetched.every((u) => !u.includes('overlays')));

  // Failed background warm must never produce an unhandled rejection.
  failNetwork = true;
  let wait2: Promise<unknown> | undefined;
  manager.handleWarmMessage({
    data: { type: 'webui:warm-route', path: '/unknown', buildId: hintedManifest.buildId },
    waitUntil(p) {
      wait2 = p;
    },
  });
  await wait2;
});

test('computeShardHash matches Rust MurmurHash3_x86_128 golden vectors and handles sub-slices', () => {
  const enc = (s: string) => new TextEncoder().encode(s);
  const p49 = new Uint8Array(49);
  for (let i = 0; i < 49; i++) p49[i] = (i * 37 + 11) & 0xff;

  const vectors: Array<[Uint8Array, string]> = [
    [new Uint8Array(0), 'mmh3-128:00000000000000000000000000000000'],
    [enc('a'), 'mmh3-128:3c9394a71bb056551bb056551bb05655'],
    [enc('hello world'), 'mmh3-128:881ab2c0e1c1f3141a150d1c2c9e0c9b'],
    [enc('0123456789abcdef'), 'mmh3-128:09447dfb0ad3ae369b1dad48fd3b2b57'],
    [enc('0123456789abcdef!'), 'mmh3-128:876782542ee11f1c9ad05f7477e80a61'],
    [p49, 'mmh3-128:33ec6313f7e7ad07a804d5080c45f0e9'],
  ];
  for (const [input, expected] of vectors) {
    assert.equal(computeShardHash(input), expected);
    // Verify non-zero byteOffset sub-slice matches identically.
    const padded = new Uint8Array(input.byteLength + 7);
    padded.fill(0xaa);
    padded.set(input, 3);
    assert.equal(computeShardHash(padded.subarray(3, 3 + input.byteLength)), expected);
  }

  // Cumulative 0..255 seed-0 prefix digest exercises every tail branch (0..15)
  // and matches `crates/webui-protocol/src/shard_hash.rs` byte-for-byte.
  const key = new Uint8Array(256);
  const acc = new Uint8Array(256 * 16);
  for (let i = 0; i < 256; i++) {
    key[i] = i;
    const hex = computeShardHash(key.subarray(0, i)).slice(9);
    for (let j = 0; j < 16; j++) {
      acc[i * 16 + j] = Number.parseInt(hex.slice(j * 2, j * 2 + 2), 16);
    }
  }
  assert.equal(computeShardHash(acc), 'mmh3-128:2da8b0d95b74baa129fc9888107a272d');
});

test('createShardedProtocol rejects stale v1 manifests and tampered shell payloads', async () => {
  const { manifest, fetchImpl, MockProtocol } = buildTestFixture();
  assert.throws(
    () =>
      createShardedProtocol({
        Protocol: MockProtocol,
        manifest: {
          ...manifest,
          schema: 'webui.protocol-shards/v1',
        } as unknown as ProtocolShardManifest,
        fetchImpl,
      }),
    /Unsupported shard manifest schema.*webui\.protocol-shards\/v1/,
  );

  // Tampered shell digest fails fail-closed in ensureShell().
  const tampered: ProtocolShardManifest = {
    ...manifest,
    shell: {
      ...manifest.shell,
      contentHash: 'mmh3-128:ffffffffffffffffffffffffffffffff',
    },
  };
  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest: tampered,
    fetchImpl,
    cachesImpl: makeMemoryCaches(),
  });
  await assert.rejects(() => manager.ensureShell(), /Artifact digest mismatch/);
});

test('createShardedProtocol rejects malformed v2 descriptors and unsafe hrefs', () => {
  const { manifest, fetchImpl, MockProtocol } = buildTestFixture();
  // Duplicate shard ID
  assert.throws(
    () =>
      createShardedProtocol({
        Protocol: MockProtocol,
        manifest: {
          ...manifest,
          shards: [manifest.shards[0], { ...manifest.shards[1], id: 1 }],
        },
        fetchImpl,
      }),
    /Invalid shards\[1\]\.id/,
  );
  // Duplicate shard name
  assert.throws(
    () =>
      createShardedProtocol({
        Protocol: MockProtocol,
        manifest: {
          ...manifest,
          shards: [manifest.shards[0], { ...manifest.shards[1], name: 'mail' }],
        },
        fetchImpl,
      }),
    /duplicate shards\[1\]\.name/,
  );
  // Non-canonical hash
  assert.throws(
    () =>
      createShardedProtocol({
        Protocol: MockProtocol,
        manifest: {
          ...manifest,
          shell: { ...manifest.shell, contentHash: 'sha256:0000' },
        },
        fetchImpl,
      }),
    /Invalid shell contentHash/,
  );
  // URL-unsafe href with '#'
  assert.throws(
    () =>
      createShardedProtocol({
        Protocol: MockProtocol,
        manifest: {
          ...manifest,
          shell: { ...manifest.shell, href: 'my#build/shell.aaa.bin' },
        },
        fetchImpl,
      }),
    /Invalid shell href/,
  );
  // Unknown shard ID in offlineRoutes
  assert.throws(
    () =>
      createShardedProtocol({
        Protocol: MockProtocol,
        manifest: {
          ...manifest,
          offlineRoutes: [{ path: '/mail', shardIds: [99] }],
        },
        fetchImpl,
      }),
    /Unknown shard ID 99/,
  );

  // Table-driven coverage of path traversal, slashes, numeric bounds, dependsOn ordering, and routeHints.
  const invalidCases: Array<[string, ProtocolShardManifest, RegExp]> = [
    [
      'dotdot traversal in href',
      { ...manifest, shell: { ...manifest.shell, href: 'protocol-shards/../shell.aaa.bin' } },
      /Invalid shell href/,
    ],
    [
      'dot segment in href',
      { ...manifest, shell: { ...manifest.shell, href: 'protocol-shards/./shell.aaa.bin' } },
      /Invalid shell href/,
    ],
    [
      'leading slash in href',
      { ...manifest, shell: { ...manifest.shell, href: '/protocol-shards/shell.aaa.bin' } },
      /Invalid shell href/,
    ],
    [
      'trailing slash in href',
      { ...manifest, shell: { ...manifest.shell, href: 'protocol-shards/shell.aaa.bin/' } },
      /Invalid shell href/,
    ],
    [
      'backslash in href',
      { ...manifest, shell: { ...manifest.shell, href: 'protocol-shards\\shell.aaa.bin' } },
      /Invalid shell href/,
    ],
    [
      'zero byteLength',
      { ...manifest, shell: { ...manifest.shell, byteLength: 0 } },
      /Invalid shell\.byteLength/,
    ],
    [
      'non-integer byteLength',
      { ...manifest, shell: { ...manifest.shell, byteLength: 1.5 } },
      /Invalid shell\.byteLength/,
    ],
    [
      'byteLength > u32::MAX',
      { ...manifest, shell: { ...manifest.shell, byteLength: 0x1_0000_0000 } },
      /Invalid shell\.byteLength/,
    ],
    [
      'zero recordCount',
      {
        ...manifest,
        shards: [{ ...manifest.shards[0], recordCount: 0 }, manifest.shards[1]],
      },
      /Invalid shards\[0\]\.recordCount/,
    ],
    [
      'non-integer recordCount',
      {
        ...manifest,
        shards: [{ ...manifest.shards[0], recordCount: 2.5 }, manifest.shards[1]],
      },
      /Invalid shards\[0\]\.recordCount/,
    ],
    [
      'recordCount > u32::MAX',
      {
        ...manifest,
        shards: [{ ...manifest.shards[0], recordCount: 0x1_0000_0000 }, manifest.shards[1]],
      },
      /Invalid shards\[0\]\.recordCount/,
    ],
    [
      'self dependency in dependsOn',
      {
        ...manifest,
        shards: [{ ...manifest.shards[0], dependsOn: [1] }, manifest.shards[1]],
      },
      /Invalid or non-topological shards\[0\]\.dependsOn/,
    ],
    [
      'forward dependency in dependsOn',
      {
        ...manifest,
        shards: [{ ...manifest.shards[0], dependsOn: [2] }, manifest.shards[1]],
      },
      /Invalid or non-topological shards\[0\]\.dependsOn/,
    ],
    [
      'duplicate/unsorted dependsOn',
      {
        ...manifest,
        shards: [
          manifest.shards[0],
          { ...manifest.shards[1], dependsOn: [1, 1] },
        ],
      },
      /Invalid or non-topological shards\[1\]\.dependsOn/,
    ],
    [
      'unknown shard ID in routeHints',
      {
        ...manifest,
        routeHints: [{ prefix: '/mail', shardIds: [99] }],
      },
      /Unknown shard ID 99/,
    ],
  ];
  for (const [label, badManifest, expected] of invalidCases) {
    assert.throws(
      () => createShardedProtocol({ Protocol: MockProtocol, manifest: badManifest, fetchImpl }),
      expected,
      `expected manifest rejection for: ${label}`,
    );
  }
});

test('cached shard rejected by Rust loadShard() is deleted from Cache Storage', async () => {
  const { manifest, fetchImpl, MockProtocol } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();

  class RejectingLoadShardProtocol extends MockProtocol {
    static override fromShell(): RejectingLoadShardProtocol {
      return new RejectingLoadShardProtocol();
    }
    override loadShard(id: number): void {
      throw new Error(`structural validation failed for shard ${id}`);
    }
  }

  const manager = createShardedProtocol({
    Protocol: RejectingLoadShardProtocol,
    manifest,
    fetchImpl,
    cachesImpl,
  });

  // Precache valid bytes (matching mmh3-128) into Cache Storage first.
  await manager.precacheToDisk({ mode: 'offline-routes' });
  const cacheName = `webui-shards-${manifest.shell.contentHash.replace(/^mmh3-128:/, '').slice(0, 16)}`;
  const cache = await cachesImpl.open(cacheName);
  assert.ok(await cache.match(`/${manifest.shards[0].href}`), 'mail shard should start cached');

  // When loadShard() rejects the cached bytes, the cache entry must be evicted.
  await assert.rejects(() => manager.ensureRoute('/mail'), /structural validation failed/);
  assert.equal(
    await cache.match(`/${manifest.shards[0].href}`),
    undefined,
    'rejected cached shard entry must be deleted from Cache Storage',
  );
});

test('corrupted same-length Cache Storage entries are evicted and refetched for shell and shards', async () => {
  const { manifest, fetchImpl, MockProtocol, counters } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();
  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest,
    fetchImpl,
    cachesImpl,
  });

  await manager.precacheToDisk({ mode: 'offline-routes' });
  const fetchesAfterPrecache = counters().fetchCalls;
  assert.equal(fetchesAfterPrecache, 2);

  // Tamper with BOTH cached shell and cached mail shard using identical byte lengths.
  const cacheName = `webui-shards-${manifest.shell.contentHash.replace(/^mmh3-128:/, '').slice(0, 16)}`;
  const cache = await cachesImpl.open(cacheName);
  const corruptShell = new Uint8Array(manifest.shell.byteLength).fill(0x55);
  const corruptMail = new Uint8Array(manifest.shards[0].byteLength).fill(0x77);
  await cache.put(`/${manifest.shell.href}`, new Response(corruptShell));
  await cache.put(`/${manifest.shards[0].href}`, new Response(corruptMail));

  // Re-precaching must detect the modified shell & shard (no verifiedHrefs bypass) and refetch both.
  await manager.precacheToDisk({ mode: 'offline-routes' });
  assert.equal(counters().fetchCalls, fetchesAfterPrecache + 2);

  // Corrupt mail shard again and verify normal route load evicts & refetches cleanly.
  await cache.put(`/${manifest.shards[0].href}`, new Response(corruptMail));
  const beforeRouteFetches = counters().fetchCalls;
  await manager.ensureRoute('/mail');
  assert.equal(counters().fetchCalls, beforeRouteFetches + 1);
});

test('release() isolates new generations from active leases and cancelled shell inits', async () => {
  const { manifest, fetchImpl, MockProtocol, counters } = buildTestFixture();
  const cachesImpl = makeMemoryCaches();
  let releaseFetch!: () => void;
  let signalFetchStarted!: () => void;
  const fetchStarted = new Promise<void>((r) => {
    signalFetchStarted = r;
  });
  let blockFirstShell = true;
  const blockedFetch: typeof fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input.toString();
    if (blockFirstShell && url.includes('shell')) {
      blockFirstShell = false;
      signalFetchStarted();
      await new Promise<void>((r) => {
        releaseFetch = r;
      });
    }
    return fetchImpl(input, init);
  };

  const manager = createShardedProtocol({
    Protocol: MockProtocol,
    manifest,
    fetchImpl: blockedFetch,
    cachesImpl,
  });

  // Start shell init, retire via release() while fetch is in flight, then call ensureShell() again.
  const cancelledInit = manager.ensureShell();
  await fetchStarted;
  const releaseDone = manager.release();
  releaseFetch();
  await assert.rejects(() => cancelledInit, /Protocol released/);
  await releaseDone;

  // Next ensureShell() must use a fresh generation and succeed cleanly.
  const freshProto = await manager.ensureShell();
  assert.equal(freshProto.buildId(), manifest.buildId);

  // Active lease + overlapping release() + new route call must never use a freed handle.
  let holdLease!: () => void;
  let leaseEntered!: () => void;
  const entered = new Promise<void>((r) => {
    leaseEntered = r;
  });
  const firstLease = manager.withPreparedRoute('/mail', 'buffered', async (_r, proto) => {
    leaseEntered();
    await new Promise<void>((r) => {
      holdLease = r;
    });
    assert.equal((proto as unknown as { freed: boolean }).freed, false);
    return 'first';
  });
  await entered;
  const retiring = manager.release();
  const secondLease = manager.withPreparedRoute('/mail', 'buffered', async (_r, proto) => {
    assert.equal((proto as unknown as { freed: boolean }).freed, false);
    return 'second';
  });
  holdLease();
  assert.deepEqual(await Promise.all([firstLease, secondLease]), ['first', 'second']);
  await retiring;
  assert.equal(counters().protocolFrees, 1);
  await manager.release();
  assert.equal(counters().protocolFrees, 2);
});

test('ensureShell buildId mismatch reports actual id without use-after-free, and precacheToDisk fails when Cache Storage is unavailable', async () => {
  const { manifest, fetchImpl, MockProtocol } = buildTestFixture();
  class StrictOwnershipMismatchProtocol extends MockProtocol {
    static override fromShell(): StrictOwnershipMismatchProtocol {
      return new StrictOwnershipMismatchProtocol();
    }
    override buildId(): string {
      if (this.freed) throw new Error('use-after-free on buildId()');
      return 'sha256:other-build';
    }
  }
  const mismatchMgr = createShardedProtocol({
    Protocol: StrictOwnershipMismatchProtocol,
    manifest,
    fetchImpl,
    cachesImpl: makeMemoryCaches(),
  });
  await assert.rejects(
    () => mismatchMgr.ensureShell(),
    /Shell buildId mismatch: manifest=sha256:build111, shell=sha256:other-build/,
  );

  const failingCaches = {
    async open() {
      throw new Error('storage quota denied');
    },
    async keys() {
      return [];
    },
    async delete() {
      return false;
    },
    async has() {
      return false;
    },
    async match() {
      return undefined;
    },
  } as unknown as CacheStorage;
  const noCacheMgr = createShardedProtocol({
    Protocol: MockProtocol,
    manifest,
    fetchImpl,
    cachesImpl: failingCaches,
  });
  await assert.rejects(() => noCacheMgr.precacheToDisk(), /Cache Storage is unavailable/);
});

test('stateful generation/lease/cap interleaving preserves ownership and restores maxShards across 100 schedules', async () => {
  const shellBytes = new Uint8Array([0, 87, 85, 83, 72, 76, 48, 49, 1, 2, 3]);
  const s1Bytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 10, 20]);
  const s2Bytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 30, 40]);
  const s3Bytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 50, 60]);
  const manifest: ProtocolShardManifest = {
    schema: 'webui.protocol-shards/v2',
    buildId: 'sha256:stateful-interleaving',
    entry: 'index.html',
    shell: {
      href: 'protocol-shards/shell.aaa.bin',
      contentHash: computeShardHash(shellBytes),
      byteLength: shellBytes.byteLength,
    },
    shards: [
      {
        id: 1,
        name: 'mail',
        href: 'protocol-shards/shard.mail.111.bin',
        contentHash: computeShardHash(s1Bytes),
        byteLength: s1Bytes.byteLength,
        dependsOn: [],
        recordCount: 1,
      },
      {
        id: 2,
        name: 'overlay-a',
        href: 'protocol-shards/shard.overlaya.222.bin',
        contentHash: computeShardHash(s2Bytes),
        byteLength: s2Bytes.byteLength,
        dependsOn: [],
        recordCount: 1,
      },
      {
        id: 3,
        name: 'overlay-b',
        href: 'protocol-shards/shard.overlayb.333.bin',
        contentHash: computeShardHash(s3Bytes),
        byteLength: s3Bytes.byteLength,
        dependsOn: [],
        recordCount: 1,
      },
    ],
  };
  const payloadByPath = new Map<string, Uint8Array>([
    [`/${manifest.shell.href}`, shellBytes],
    [`/${manifest.shards[0].href}`, s1Bytes],
    [`/${manifest.shards[1].href}`, s2Bytes],
    [`/${manifest.shards[2].href}`, s3Bytes],
  ]);

  // Deterministic LCG PRNG for reproducible interleaving schedules.
  let rng = 0x5eed_cafe;
  const nextInt = (max: number): number => {
    rng = (Math.imul(rng, 1664525) + 1013904223) >>> 0;
    return rng % max;
  };

  for (let trial = 0; trial < 100; trial++) {
    const pendingFetches: Array<() => void> = [];
    const created: StrictProto[] = [];
    let doubleFreeCount = 0;
    let useAfterFreeCount = 0;

    class StrictProto implements ShardedWasmProtocol {
      readonly loaded = new Set<number>();
      freed = false;
      cap: number | undefined;

      constructor() {
        created.push(this);
      }
      static fromShell(): StrictProto {
        return new StrictProto();
      }
      private checkLive(): void {
        if (this.freed) useAfterFreeCount += 1;
      }
      buildId(): string {
        this.checkLive();
        return manifest.buildId;
      }
      loadShard(id: number): void {
        this.checkLive();
        this.loaded.add(id);
      }
      evictShard(id: number): boolean {
        this.checkLive();
        return this.loaded.delete(id);
      }
      loadedShards(): Uint32Array {
        this.checkLive();
        return new Uint32Array([...this.loaded]);
      }
      setMaxLoadedShards(cap?: number): void {
        this.checkLive();
        this.cap = cap;
      }
      prepareShardRoute(): PreparedShardRouteHandle {
        this.checkLive();
        const req = [1];
        let missing = req.filter((id) => !this.loaded.has(id));
        const self = this;
        return {
          requiredShardIds: () => {
            self.checkLive();
            return new Uint32Array(req);
          },
          missingShardIds: () => {
            self.checkLive();
            return new Uint32Array(missing);
          },
          isReady: () => missing.length === 0,
          refresh: () => {
            self.checkLive();
            missing = req.filter((id) => !self.loaded.has(id));
            return missing.length === 0;
          },
          render: (stateJson: string) => {
            self.checkLive();
            if (stateJson.includes('"boost":true')) {
              if (!self.loaded.has(2)) {
                throw Object.assign(new Error('m2'), { code: 'WEBUI_MISSING_SHARD', shardId: 2 });
              }
              if (!self.loaded.has(3)) {
                throw Object.assign(new Error('m3'), { code: 'WEBUI_MISSING_SHARD', shardId: 3 });
              }
            }
            return 'ok';
          },
          free() {},
        };
      }
      free(): void {
        if (this.freed) doubleFreeCount += 1;
        this.freed = true;
      }
    }

    const fetchImpl: typeof fetch = async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      await new Promise<void>((resolve) => {
        pendingFetches.push(resolve);
      });
      const bytes = payloadByPath.get(url);
      if (!bytes) return new Response(null, { status: 404 });
      return new Response(bytes.slice(0));
    };

    const manager = createShardedProtocol({
      Protocol: StrictProto,
      manifest,
      fetchImpl,
      cachesImpl: makeMemoryCaches(),
      maxShards: 2,
    });

    const ops: Array<Promise<unknown>> = [];
    const stepCount = 6 + nextInt(6);
    for (let step = 0; step < stepCount; step++) {
      const action = nextInt(5);
      if (action === 0) {
        ops.push(manager.ensureShell().catch(() => {}));
      } else if (action === 1) {
        // Exercises cap boost (req=[1] + 2 dynamic retries -> needed=3 > maxShards=2)
        ops.push(manager.renderBuffered('/mail', '{"boost":true}').catch(() => {}));
      } else if (action === 2) {
        ops.push(manager.renderBuffered('/mail', '{"boost":false}').catch(() => {}));
      } else if (action === 3) {
        ops.push(manager.release());
      } else if (pendingFetches.length > 0) {
        const idx = nextInt(pendingFetches.length);
        const [wake] = pendingFetches.splice(idx, 1);
        wake();
      }
      await new Promise<void>((r) => setImmediate(r));
    }

    // Drain all remaining fetches in randomized order until every operation settles.
    let guard = 0;
    while (guard < 200) {
      guard += 1;
      if (pendingFetches.length > 0) {
        const idx = nextInt(pendingFetches.length);
        const [wake] = pendingFetches.splice(idx, 1);
        wake();
      }
      await new Promise<void>((r) => setImmediate(r));
      if (pendingFetches.length === 0) {
        const settled = await Promise.race([
          Promise.all(ops).then(() => true),
          new Promise<boolean>((r) => setImmediate(() => r(false))),
        ]);
        if (settled) break;
      }
    }
    await Promise.all(ops);

    assert.equal(useAfterFreeCount, 0, `trial ${trial}: detected use-after-free`);
    assert.equal(doubleFreeCount, 0, `trial ${trial}: detected double-free`);
    // Every live (non-freed) protocol at quiescence MUST have its cap restored to maxShards=2!
    const live = created.filter((p) => !p.freed);
    assert.ok(live.length <= 1, `trial ${trial}: at most one live protocol expected`);
    for (const p of live) {
      assert.equal(p.cap, 2, `trial ${trial}: maxShards cap was leaked across generations`);
    }

    await manager.release();
    assert.equal(created.every((p) => p.freed), true, `trial ${trial}: leaked protocol handle`);
    assert.equal(doubleFreeCount, 0, `trial ${trial}: double-free during final release`);
  }
});

test('overlapping cross-generation cap boost restores maxShards on generation B while generation A is retiring', async () => {
  const shellBytes = new Uint8Array([0, 87, 85, 83, 72, 76, 48, 49, 1, 2, 3]);
  const s1Bytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 10, 20]);
  const s2Bytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 30, 40]);
  const s3Bytes = new Uint8Array([0, 87, 85, 83, 72, 68, 48, 49, 50, 60]);
  const manifest: ProtocolShardManifest = {
    schema: 'webui.protocol-shards/v2',
    buildId: 'sha256:cap-boost-overlap',
    entry: 'index.html',
    shell: {
      href: 'protocol-shards/shell.aaa.bin',
      contentHash: computeShardHash(shellBytes),
      byteLength: shellBytes.byteLength,
    },
    shards: [
      {
        id: 1,
        name: 'mail',
        href: 'protocol-shards/shard.mail.111.bin',
        contentHash: computeShardHash(s1Bytes),
        byteLength: s1Bytes.byteLength,
        dependsOn: [],
        recordCount: 1,
      },
      {
        id: 2,
        name: 'overlay-a',
        href: 'protocol-shards/shard.overlaya.222.bin',
        contentHash: computeShardHash(s2Bytes),
        byteLength: s2Bytes.byteLength,
        dependsOn: [],
        recordCount: 1,
      },
      {
        id: 3,
        name: 'overlay-b',
        href: 'protocol-shards/shard.overlayb.333.bin',
        contentHash: computeShardHash(s3Bytes),
        byteLength: s3Bytes.byteLength,
        dependsOn: [],
        recordCount: 1,
      },
    ],
  };
  const payloadByPath = new Map<string, Uint8Array>([
    [`/${manifest.shell.href}`, shellBytes],
    [`/${manifest.shards[0].href}`, s1Bytes],
    [`/${manifest.shards[1].href}`, s2Bytes],
    [`/${manifest.shards[2].href}`, s3Bytes],
  ]);

  let gateFirstShard3 = true;
  let releaseGenAShard3!: () => void;
  let signalGenAShard3Started!: () => void;
  const genAShard3Started = new Promise<void>((r) => {
    signalGenAShard3Started = r;
  });

  const instances: BoostProto[] = [];
  class BoostProto implements ShardedWasmProtocol {
    readonly loaded = new Set<number>();
    freed = false;
    cap: number | undefined;
    constructor() {
      instances.push(this);
    }
    static fromShell(): BoostProto {
      return new BoostProto();
    }
    buildId(): string {
      return manifest.buildId;
    }
    loadShard(id: number): void {
      this.loaded.add(id);
    }
    evictShard(id: number): boolean {
      return this.loaded.delete(id);
    }
    loadedShards(): Uint32Array {
      return new Uint32Array([...this.loaded]);
    }
    setMaxLoadedShards(cap?: number): void {
      this.cap = cap;
    }
    prepareShardRoute(): PreparedShardRouteHandle {
      const req = [1];
      let missing = req.filter((id) => !this.loaded.has(id));
      const self = this;
      return {
        requiredShardIds: () => new Uint32Array(req),
        missingShardIds: () => new Uint32Array(missing),
        isReady: () => missing.length === 0,
        refresh: () => {
          missing = req.filter((id) => !self.loaded.has(id));
          return missing.length === 0;
        },
        render: () => {
          if (!self.loaded.has(2)) {
            throw Object.assign(new Error('m2'), { code: 'WEBUI_MISSING_SHARD', shardId: 2 });
          }
          if (!self.loaded.has(3)) {
            throw Object.assign(new Error('m3'), { code: 'WEBUI_MISSING_SHARD', shardId: 3 });
          }
          return 'ok-boosted';
        },
        free() {},
      };
    }
    free(): void {
      this.freed = true;
    }
  }

  const fetchImpl: typeof fetch = async (input) => {
    const url = typeof input === 'string' ? input : input.toString();
    if (gateFirstShard3 && url.includes('overlayb')) {
      gateFirstShard3 = false;
      signalGenAShard3Started();
      await new Promise<void>((r) => {
        releaseGenAShard3 = r;
      });
    }
    const bytes = payloadByPath.get(url);
    if (!bytes) return new Response(null, { status: 404 });
    return new Response(bytes.slice(0));
  };

  const manager = createShardedProtocol({
    Protocol: BoostProto,
    manifest,
    fetchImpl,
    cachesImpl: makeMemoryCaches(),
    maxShards: 2,
  });

  // 1. Start boosted render on gen A and wait until gen A has raised cap to 3 and paused on shard 3.
  const genARender = manager.renderBuffered('/mail', '{}');
  await genAShard3Started;
  assert.equal(instances.length, 1);
  assert.equal(instances[0].cap, 3, 'gen A should be actively boosted to 3');

  // 2. Retire gen A while gen A is still mid-boost awaiting shard 3.
  const retiringGenA = manager.release();

  // 3. Run a boosted render to completion on gen B — gen B MUST restore its cap back to 2!
  const genBResult = await manager.renderBuffered('/mail', '{}');
  assert.equal(genBResult, 'ok-boosted');
  assert.equal(instances.length, 2);
  assert.equal(instances[1].cap, 2, 'gen B must restore maxShards=2 independently of retiring gen A');

  // 4. Unblock gen A's shard 3 fetch; gen A settles and frees while gen B stays live with cap=2.
  releaseGenAShard3();
  await assert.rejects(() => genARender, /Protocol released/);
  await retiringGenA;
  assert.equal(instances[0].freed, true);
  assert.equal(instances[1].freed, false);
  assert.equal(instances[1].cap, 2);

  await manager.release();
  assert.equal(instances[1].freed, true);
});
