// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { dirname, extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { build as esbuild } from 'esbuild';
import { Protocol, type PreparedLocalePack } from '@microsoft/webui';
import {
  build,
  compileLocale,
  type BuildResult,
  type CompiledLocale,
  type I18nCatalog,
  type I18nManifest,
} from '@microsoft/webui/build.js';
import {
  createShardedProtocol,
  type ProtocolShardManifest,
  type ShardedProtocolConstructor,
  type ShardedProtocolManager,
  type ShardedWasmProtocol,
} from '@microsoft/webui-delivery/sw-shards.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const DELIVERY_PKG_DIR = resolve(HERE, '..', '..');
const FIXTURE_DIR = resolve(HERE, '..', 'fixtures', 'i18n-sw-app');

export const EN_CATALOG: I18nCatalog = {
  'app.title': 'WebUI Localized App',
  'app.brandTitle': 'Localized App Brand',
  'nav.label': 'Primary navigation',
  'nav.home': 'Home',
  'nav.items': 'Items',
  'nav.settings': 'Settings',
  'error.offline': 'Items are unavailable offline',
  'home.heading': 'Localized Home',
  'home.version': 'Release {ver}',
  'home.greeting': 'Welcome back, {name}',
  'home.unread': {
    '=0': 'No unread alerts',
    one: '{count} unread alert',
    other: '{count} unread alerts',
  },
  'home.bumpTitle': 'Add an unread alert',
  'home.bumpButton': 'Add alert',
  'items.heading': 'Items Catalog',
  'items.summaryLabel': 'Items summary',
  'items.count': {
    '=0': 'No items',
    one: '{count} item',
    other: '{count} items',
  },
  'items.filter': 'Showing {count} matches for {query}',
  'items.addButton': 'Add item',
  'items.resetButton': 'Reset items',
  'settings.heading': 'Workspace Settings',
  'settings.headingTitle': 'Settings heading',
  'settings.workspace': 'Workspace: {name}',
  'settings.detailsButton': 'Toggle plan details',
  'settings.lazyNotice': 'Active plan: {plan}',
};

export interface ServerMetrics {
  totalRequests: number;
  packRequests: Record<string, number>;
  reset(): void;
}

export interface ScopeGroups {
  home: string[];
  items: string[];
  settings: string[];
  error: string[];
  allClient: string[];
}

export interface I18nSwHarness {
  readonly baseUrl: string;
  readonly locale: string;
  readonly release: string;
  readonly protocolBuildId: string;
  readonly built: BuildResult;
  readonly compiled: CompiledLocale;
  readonly scopeGroups: ScopeGroups;
  readonly metrics: ServerMetrics;
  stateForPath(pathname: string): Record<string, unknown>;
  createShardedTestManager(options?: { maxShards?: number }): {
    manager: ShardedProtocolManager<ShardedWasmProtocol>;
    fetchCounts: Map<string, number>;
  };
  stopOrigin(): Promise<void>;
  close(): Promise<void>;
}

const MIME_TYPES: Record<string, string> = {
  '.js': 'application/javascript; charset=utf-8',
  '.mjs': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.map': 'application/json; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
};

const CSR_HTML = `<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>WebUI CSR i18n Fixture</title></head>
<body><div id="csr-root"></div><script type="module" src="/csr-entry.js"></script></body>
</html>
`;

function writeFileEnsureDir(root: string, relPath: string, content: string): void {
  const fullPath = join(root, relPath);
  mkdirSync(dirname(fullPath), { recursive: true });
  writeFileSync(fullPath, content, 'utf8');
}

function classifyClientScopes(manifest: I18nManifest): ScopeGroups {
  const groups: ScopeGroups = { home: [], items: [], settings: [], error: [], allClient: [] };
  for (const [scopeId, scope] of Object.entries(manifest.client)) {
    groups.allClient.push(scopeId);
    const keys = scope.messages.map(m => m.key);
    if (keys.some(k => k.startsWith('home.'))) groups.home.push(scopeId);
    if (keys.some(k => k.startsWith('items.'))) groups.items.push(scopeId);
    if (keys.some(k => k.startsWith('settings.'))) groups.settings.push(scopeId);
    if (keys.includes('error.offline')) groups.error.push(scopeId);
  }
  return groups;
}

function makeMemoryCaches(): CacheStorage {
  const buckets = new Map<string, Map<string, ArrayBuffer>>();
  const keyOf = (req: RequestInfo | URL) =>
    typeof req === 'string' ? req : req instanceof URL ? req.href : req.url;

  return {
    async open(name: string) {
      let map = buckets.get(name);
      if (!map) {
        map = new Map();
        buckets.set(name, map);
      }
      const cache: Cache = {
        async match(req: RequestInfo | URL) {
          const buf = map.get(keyOf(req));
          return buf ? new Response(buf.slice(0)) : undefined;
        },
        async matchAll(req?: RequestInfo | URL) {
          if (req !== undefined) {
            const single = await cache.match(req);
            return single ? [single] : [];
          }
          return [...map.values()].map(buf => new Response(buf.slice(0)));
        },
        async add(req: RequestInfo | URL) {
          await cache.put(req, await fetch(req));
        },
        async addAll(reqs: Iterable<RequestInfo | URL>) {
          for (const req of reqs) {
            await cache.add(req);
          }
        },
        async put(req: RequestInfo | URL, resp: Response) {
          map.set(keyOf(req), await resp.arrayBuffer());
        },
        async delete(req: RequestInfo | URL) {
          return map.delete(keyOf(req));
        },
        async keys() {
          return [...map.keys()].map(k => new Request(`https://local.test${k}`));
        },
      };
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

const nativeShardedProtocol = (
  localePack: PreparedLocalePack,
): ShardedProtocolConstructor<ShardedWasmProtocol> => ({
  fromShell(shellBytes, plugin) {
    const protocol = Protocol.fromShell(Buffer.from(shellBytes), { plugin });
    return {
      buildId: () => protocol.buildId(),
      loadShard: (id, bytes) => protocol.loadShard(id, Buffer.from(bytes)),
      evictShard: id => protocol.evictShard(id),
      loadedShards: () => Uint32Array.from(protocol.loadedShards()),
      setMaxLoadedShards: cap => protocol.setMaxLoadedShards(cap),
      prepareShardRoute(entry, requestPath, mode) {
        const route = protocol.prepareShardRoute(entry, requestPath, mode);
        return {
          requiredShardIds: () => Uint32Array.from(route.requiredShardIds()),
          missingShardIds: () => Uint32Array.from(route.missingShardIds()),
          isReady: () => route.isReady(),
          refresh: () => route.refresh(),
          render: (stateJson, options) =>
            route.render(stateJson, { ...options, localePack }).toString('utf8'),
          renderPartial: (stateJson, styleInventory) =>
            route.renderPartial(stateJson, styleInventory, localePack),
          free: () => route.release(),
        };
      },
      free() {},
    };
  },
});

export async function startI18nSwHarness(): Promise<I18nSwHarness> {
  const runId = `${process.pid}-${randomBytes(4).toString('hex')}`;
  const outRoot = join(DELIVERY_PKG_DIR, 'tests', `.generated-i18n-sw-${runId}`);
  const webuiOutDir = join(outRoot, '.webui');
  const distDir = join(outRoot, 'dist');
  mkdirSync(webuiOutDir, { recursive: true });
  mkdirSync(distDir, { recursive: true });

  let server: Server | undefined;
  const stopOrigin = async () => {
    const origin = server;
    if (!origin?.listening) return;
    await new Promise<void>((done, reject) => {
      origin.close(error => error ? reject(error) : done());
      origin.closeAllConnections();
    });
  };

  try {
    const built = build({
      appDir: FIXTURE_DIR,
      modulesOut: webuiOutDir,
      plugin: 'webui',
      css: 'link',
      dom: 'shadow',
      keepClientTemplates: true,
      protocolShards: true,
    });

    if (!built.i18nManifest) {
      throw new Error('Expected WebUI build() to emit i18nManifest for localized templates.');
    }

    const locale = 'en';
    const compiled = compileLocale(built.i18nManifest, locale, EN_CATALOG);
    const release = createHash('sha256').update(JSON.stringify(compiled)).digest('hex').slice(0, 16);
    const scopeGroups = classifyClientScopes(built.i18nManifest);

    if (built.jsClientFiles) {
      for (const [relPath, content] of Object.entries(built.jsClientFiles)) {
        writeFileEnsureDir(webuiOutDir, relPath, content);
      }
    }
    for (let i = 0; i + 1 < built.cssFiles.length; i += 2) {
      const fileName = built.cssFiles[i];
      const cssContent = built.cssFiles[i + 1];
      if (fileName && cssContent !== undefined) {
        writeFileEnsureDir(distDir, fileName, cssContent);
      }
    }

    const tsconfig = join(DELIVERY_PKG_DIR, 'tsconfig.e2e.json');
    await esbuild({
      entryPoints: [join(FIXTURE_DIR, 'app-entry.ts'), join(FIXTURE_DIR, 'csr-entry.ts')],
      bundle: true,
      outdir: distDir,
      format: 'esm',
      splitting: true,
      sourcemap: true,
      platform: 'browser',
      absWorkingDir: DELIVERY_PKG_DIR,
      tsconfig,
      define: { __I18N_RELEASE__: JSON.stringify(release) },
      alias: {
        '#aot/entry': join(webuiOutDir, 'aot', 'entry.client.mjs'),
        '#aot/routes': join(webuiOutDir, 'aot', 'routes.client.mjs'),
      },
    });

    await esbuild({
      entryPoints: [join(FIXTURE_DIR, 'sw.js')],
      bundle: true,
      outfile: join(distDir, 'sw.js'),
      format: 'iife',
      platform: 'browser',
      absWorkingDir: DELIVERY_PKG_DIR,
    });

    const protocol = new Protocol(built.protocol, { plugin: 'webui' });
    const protocolBuildId = protocol.buildId();
    const localePack = protocol.prepareLocalePack(compiled.server);

    const metrics: ServerMetrics = {
      totalRequests: 0,
      packRequests: {},
      reset() {
        this.totalRequests = 0;
        this.packRequests = {};
      },
    };

    const stateForPath = (pathname: string): Record<string, unknown> =>
      pathname === '/items'
        ? { itemCount: 1, filterQuery: 'reports' }
        : pathname === '/settings'
          ? { workspaceName: 'Core', planName: 'Enterprise', showDetails: false }
          : { userName: 'Ada', unreadCount: 0 };

    const handleRequest = (req: IncomingMessage, res: ServerResponse): void => {
      metrics.totalRequests += 1;
      const { pathname } = new URL(req.url ?? '/', 'http://127.0.0.1');

      if (pathname.startsWith('/i18n/') && pathname.endsWith('.json')) {
        const [reqRelease, reqLocale, ...rest] = pathname.slice('/i18n/'.length).split('/');
        const scopeId = decodeURIComponent(rest.join('/').slice(0, -'.json'.length));
        const pack = reqRelease === release && reqLocale === locale ? compiled.client[scopeId] : undefined;
        if (!pack) {
          res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
          res.end('Unknown locale pack');
          return;
        }
        metrics.packRequests[scopeId] = (metrics.packRequests[scopeId] ?? 0) + 1;
        res.writeHead(200, {
          'Content-Type': 'application/json; charset=utf-8',
          'Cache-Control': 'public, max-age=31536000, immutable',
        });
        res.end(JSON.stringify(pack));
        return;
      }

      if (pathname === '/csr') {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(CSR_HTML);
        return;
      }

      if (pathname === '/' || pathname === '/items' || pathname === '/settings') {
        if ((req.headers.accept ?? '').includes('application/json')) {
          const styleInventory =
            typeof req.headers['x-webui-style-inventory'] === 'string'
              ? req.headers['x-webui-style-inventory']
              : '';
          res.writeHead(200, {
            'Content-Type': 'application/json; charset=utf-8',
            Vary: 'Accept',
          });
          res.end(
            protocol.renderPartial(stateForPath(pathname), 'index.html', pathname, styleInventory, localePack),
          );
          return;
        }

        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', Vary: 'Accept' });
        res.end(
          protocol.render(stateForPath(pathname), {
            entry: 'index.html',
            requestPath: pathname,
            localePack,
          }),
        );
        return;
      }

      const assetPath = resolve(distDir, pathname.replace(/^\/+/, ''));
      if (assetPath.startsWith(distDir) && existsSync(assetPath)) {
        res.writeHead(200, {
          'Content-Type': MIME_TYPES[extname(assetPath)] ?? 'application/octet-stream',
          'Cache-Control': pathname === '/sw.js' ? 'no-cache' : 'public, max-age=31536000, immutable',
          ...(pathname === '/sw.js' ? { 'Service-Worker-Allowed': '/' } : {}),
        });
        res.end(readFileSync(assetPath));
        return;
      }

      res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
      res.end(`Not found: ${pathname}`);
    };

    server = createServer(handleRequest);
    await new Promise<void>((resolveListen, rejectListen) => {
      server!.once('error', rejectListen);
      server!.listen(0, '127.0.0.1', () => resolveListen());
    });

    const address = server.address();
    if (!address || typeof address === 'string') {
      throw new Error('Failed to resolve ephemeral HTTP server port.');
    }

    const createShardedTestManager = (options?: { maxShards?: number }) => {
      if (!built.protocolShards) {
        throw new Error('Expected build({ protocolShards: true }) to emit protocolShards.');
      }
      const manifest: ProtocolShardManifest = JSON.parse(built.protocolShards.manifestJson);
      const artifacts = new Map<string, Uint8Array>([
        [`/${built.protocolShards.shell.href}`, new Uint8Array(built.protocolShards.shell.bytes)],
        ...built.protocolShards.shards.map(
          s => [`/${s.href}`, new Uint8Array(s.bytes)] as const,
        ),
      ]);

      const fetchCounts = new Map<string, number>();
      const fetchImpl: typeof fetch = async input => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        fetchCounts.set(url, (fetchCounts.get(url) ?? 0) + 1);
        const bytes = artifacts.get(url);
        return bytes ? new Response(bytes.slice(0)) : new Response(null, { status: 404 });
      };

      const manager = createShardedProtocol({
        Protocol: nativeShardedProtocol(localePack),
        manifest,
        assetBase: '/',
        maxShards: options?.maxShards,
        fetchImpl,
        cachesImpl: makeMemoryCaches(),
      });

      return { manager, fetchCounts };
    };

    return {
      baseUrl: `http://127.0.0.1:${address.port}`,
      locale,
      release,
      protocolBuildId,
      built,
      compiled,
      scopeGroups,
      metrics,
      stateForPath,
      createShardedTestManager,
      stopOrigin,
      async close() {
        await stopOrigin();
        rmSync(outRoot, { recursive: true, force: true });
      },
    };
  } catch (error) {
    await stopOrigin();
    rmSync(outRoot, { recursive: true, force: true });
    throw error;
  }
}
