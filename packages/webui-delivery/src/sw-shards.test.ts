// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { createHash } from 'node:crypto';
import { test } from 'node:test';
import {
  createShardedProtocol,
  isMissingShardError,
  isPrefetchRequest,
  type PreparedShardRouteHandle,
  type ProtocolShardManifest,
  type ShardedWasmProtocol,
} from './sw-shards.js';

function sha256(bytes: Uint8Array): string {
  return `sha256:${createHash('sha256').update(bytes).digest('hex')}`;
}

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
    schema: 'webui.protocol-shards/v1',
    buildId: 'sha256:build111',
    entry: 'index.html',
    shell: {
      href: 'protocol-shards/shell.aaa.bin',
      contentHash: sha256(shellBytes),
      byteLength: shellBytes.byteLength,
    },
    shards: [
      {
        id: 1,
        name: 'mail',
        href: 'protocol-shards/shard.mail.bbb.bin',
        contentHash: sha256(mailBytes),
        byteLength: mailBytes.byteLength,
        dependsOn: [],
        recordCount: 2,
      },
      {
        id: 2,
        name: 'overlays',
        href: 'protocol-shards/shard.overlays.ccc.bin',
        contentHash: sha256(overlayBytes),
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
  let finishLease!: () => void;
  const leaseGate = new Promise<void>((r) => {
    finishLease = r;
  });

  const activeWork = manager.withPreparedRoute('/mail', 'buffered', async () => {
    sideEffects += 1;
    await leaseGate;
    assert.equal(counters().protocolFrees, 0, 'must not free while lease is active');
    return 'done';
  });

  // Wait a microtask so lease is acquired, then start release().
  await new Promise((r) => setTimeout(r, 10));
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
  let releaseShell!: () => void;
  const shellGate = new Promise<void>((r) => {
    releaseShell = r;
  });

  const parallelFetch: typeof fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input.toString();
    requestedUrls.push(url);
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

  // Yield a tick while shell is still blocked: shard 1 MUST already have started fetching!
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(requestedUrls.length, 2, 'shell and hinted shard must start in parallel (1 RTT)');
  assert.ok(requestedUrls.some((u) => u.includes('shell')));
  assert.ok(requestedUrls.some((u) => u.includes('shard.mail')));

  releaseShell();
  const html = await renderPromise;
  assert.equal(html, '<html>/mail:{"overlay":false}:nonce=csp-abc</html>');
  assert.equal(requestedUrls.length, 2, 'hinted shard must not be fetched twice');
});
