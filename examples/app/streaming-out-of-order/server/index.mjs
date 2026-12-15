// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createServer } from 'node:http';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Protocol } from '@microsoft/webui';
import { build } from '@microsoft/webui/build.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(here, '..');
const srcDir = path.join(appRoot, 'src');
const distDir = path.join(appRoot, 'dist');
const manifestPath = path.join(distDir, 'webui-projection.json');
const port = parsePort(process.argv.slice(2));

const MIME_TYPES = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.map': 'application/json; charset=utf-8',
};

function parsePort(argv) {
  const idx = argv.indexOf('--port');
  if (idx >= 0 && argv[idx + 1]) return Number(argv[idx + 1]);
  return Number(process.env.PORT ?? 3024);
}

function compileEntry(entry, withManifest) {
  const result = build({
    appDir: srcDir,
    entry,
    dom: 'light',
    css: 'link',
    plugin: 'webui',
    theme: '@microsoft/webui-examples-theme',
    minify: true,
    projectionManifests: withManifest && existsSync(manifestPath) ? [manifestPath] : undefined,
  });
  mkdirSync(distDir, { recursive: true });
  for (let i = 0; i < result.cssFiles.length; i += 2) {
    writeFileSync(path.join(distDir, result.cssFiles[i]), result.cssFiles[i + 1]);
  }
  return new Protocol(result.protocol, { plugin: 'webui' });
}

const interactiveProtocol = compileEntry('index.html', true);
const pureHtmlProtocol = compileEntry('pure-html.html', false);

const benchProtocols = new Map();
function getBenchProtocol(count, mode) {
  const key = `${mode}:${count}`;
  let cached = benchProtocols.get(key);
  if (cached) return cached;

  const tempDir = mkdtempSync(path.join(tmpdir(), 'webui-ooo-bench-'));
  try {
    const slots = [];
    for (let i = 0; i < count; i++) {
      const content = mode === 'interactive'
        ? `<metric-card panel="${i}" heading="{{heading}}" metric="{{metric}}" note="{{note}}" badge="{{badge}}" :acks="{{acks}}"></metric-card>`
        : `<article class="bench-card" data-slot="${i}" data-testid="bench-card-${i}"><strong>Slot ${i}</strong><span>{{detail}}</span></article>`;
      slots.push(
        `<div class="slot" data-slot="${i}"><boundary name="slot-${i}"><fallback><div class="skel" data-testid="bench-fallback-${i}">Loading ${i}…</div></fallback>${content}</boundary></div>`,
      );
    }

    const headScripts = mode === 'interactive'
      ? `<script type="module" async src="./streaming.js"></script><script type="module" async src="./app.js"></script>`
      : `<script>if(!('htmlFor' in HTMLTemplateElement.prototype))import('./dpu-fallback.js');</script>`;

    writeFileSync(
      path.join(tempDir, 'bench.html'),
      `<!DOCTYPE html><html lang="en"><head><meta charset="UTF-8"><title>WebUI OOO Bench (${count})</title>${headScripts}<style>.grid{display:grid;grid-template-columns:repeat(4,1fr);gap:8px;font-family:system-ui,sans-serif}.slot{min-height:48px}.skel{border:1px dashed #999;padding:8px}.bench-card{border:1px solid #333;padding:8px;display:flex;justify-content:space-between}</style></head><body><main class="grid" data-testid="bench-grid">${slots.join('')}</main></body></html>`,
    );

    const result = build({
      appDir: tempDir,
      entry: 'bench.html',
      dom: 'light',
      css: 'link',
      plugin: 'webui',
      components: mode === 'interactive' ? [srcDir] : undefined,
      minify: true,
      projectionManifests: mode === 'interactive' && existsSync(manifestPath) ? [manifestPath] : undefined,
    });
    for (let i = 0; i < result.cssFiles.length; i += 2) {
      writeFileSync(path.join(distDir, result.cssFiles[i]), result.cssFiles[i + 1]);
    }
    cached = new Protocol(result.protocol, { plugin: 'webui' });
    benchProtocols.set(key, cached);
    return cached;
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
}

const INTERACTIVE_PACES = Object.freeze({
  default: Object.freeze({ delays: [420, 240, 110, 35], updateDelay: 90 }),
  slow: Object.freeze({ delays: [1400, 900, 450, 100], updateDelay: 120 }),
  test: Object.freeze({ delays: [750, 480, 260, 40], updateDelay: 80 }),
  fast: Object.freeze({ delays: [120, 80, 40, 10], updateDelay: 30 }),
  instant: Object.freeze({ delays: [0, 0, 0, 0], updateDelay: 0 }),
});

const PURE_HTML_PACES = Object.freeze({
  default: [360, 220, 110, 30],
  slow: [1200, 800, 400, 100],
  test: [650, 420, 200, 40],
  instant: [0, 0, 0, 0],
});

const BENCH_STEP_MS = Object.freeze({
  streamed: 2,
  burst: 0,
});

const gates = new Map();

function waitGate(gateId, res) {
  let entry = gates.get(gateId);
  if (entry?.released) {
    entry.resolve?.();
    gates.delete(gateId);
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    const finish = () => {
      clearTimeout(timer);
      gates.delete(gateId);
      resolve();
    };
    const timer = setTimeout(finish, 15_000);
    timer.unref?.();
    entry = { released: false, resolve: finish };
    gates.set(gateId, entry);
    res.on('close', finish);
  });
}

function releaseGate(gateId) {
  const entry = gates.get(gateId);
  if (entry?.resolve) {
    entry.resolve();
  } else {
    const timer = setTimeout(() => gates.delete(gateId), 15_000);
    timer.unref?.();
    gates.set(gateId, { released: true, resolve: () => clearTimeout(timer) });
  }
}

function sleep(ms) {
  return ms <= 0 ? Promise.resolve() : new Promise((resolve) => setTimeout(resolve, ms));
}

function selectPreset(table, key, fallbackKey) {
  return key && Object.hasOwn(table, key) ? table[key] : table[fallbackKey];
}

function writeChunk(res, bytes) {
  if (bytes.length > 0 && !res.destroyed) res.write(bytes);
}

async function streamInteractive(url, res) {
  const gateId = url.searchParams.get('gate');
  const { delays, updateDelay } = selectPreset(
    INTERACTIVE_PACES,
    url.searchParams.get('pace'),
    'default',
  );

  res.writeHead(200, {
    'Content-Type': 'text/html; charset=utf-8',
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
  });

  const session = interactiveProtocol.streamResponse({ entry: 'index.html', requestPath: '/' });
  let step = session.start({});
  writeChunk(res, step.bytes);

  // Flush the entire shell + all 4 <fallback> skeletons immediately by deferring each boundary.
  const deferred = [];
  while (step.boundary) {
    deferred.push(step.boundary);
    step = session.advance();
    writeChunk(res, step.bytes);
  }

  const payloads = {
    'hero-forecast': {
      delay: delays[0],
      mode: 'updatable',
      state: {
        heading: 'Slot 0 · Revenue & Forecast',
        metric: '$138,400',
        note: `Warehouse query settled after ${delays[0]}ms`,
        badge: 'UPDATABLE',
        acks: 0,
      },
    },
    'regional-feed': {
      delay: delays[1],
      mode: 'final',
      state: {
        heading: 'Slot 1 · Regional Breakdown',
        metric: '4 Regions',
        note: `EMEA + APAC rollup ready after ${delays[1]}ms`,
        badge: 'INTERACTIVE',
        acks: 0,
      },
    },
    'status-strip': {
      delay: delays[2],
      mode: 'final',
      state: {
        statusTitle: 'Slot 2 · All Edge POPs Healthy',
        statusSummary: `99.99% uptime · streamed scriptless in ${delays[2]}ms`,
      },
    },
    'alert-ticker': {
      delay: delays[3],
      mode: 'final',
      state: {
        heading: 'Slot 3 · Live Alert Ticker',
        metric: '0 Critical',
        note: `Fastest boundary — interactive after ${delays[3]}ms`,
        badge: 'FASTEST',
        acks: 0,
      },
    },
  };

  let heroId = null;
  await Promise.all(
    deferred.map(async (b, idx) => {
      const cfg = payloads[b.name];
      if (gateId && idx === 0) {
        await waitGate(gateId, res);
      } else {
        await sleep(gateId ? (deferred.length - 1 - idx) * 10 : cfg.delay);
      }
      if (res.destroyed) return;
      const patch = session.resume(b.instanceId, cfg.state, cfg.mode);
      writeChunk(res, patch.bytes);
      if (b.name === 'hero-forecast') heroId = b.instanceId;
    }),
  );

  // Push a live reactive state update to the updatable Slot 0 without re-hydrating.
  if (heroId !== null && !res.destroyed) {
    await sleep(gateId ? 20 : updateDelay);
    if (!res.destroyed) {
      writeChunk(
        res,
        session.update(heroId, {
          metric: '$142,890',
          note: 'Live push applied over the open stream without re-hydrating',
          badge: 'LIVE PUSH',
        }),
      );
    }
  }

  if (!res.destroyed) {
    const tail = session.advance();
    res.end(tail.bytes);
  }
}

async function streamPureHtml(url, res) {
  const gateId = url.searchParams.get('gate');
  const delays = selectPreset(PURE_HTML_PACES, url.searchParams.get('pace'), 'default');
  res.writeHead(200, {
    'Content-Type': 'text/html; charset=utf-8',
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
  });

  const session = pureHtmlProtocol.streamResponse({ entry: 'pure-html.html', requestPath: '/pure-html' });
  let step = session.start({});
  writeChunk(res, step.bytes);

  const deferred = [];
  while (step.boundary) {
    deferred.push(step.boundary);
    step = session.advance();
    writeChunk(res, step.bytes);
  }

  await Promise.all(
    deferred.map(async (b, idx) => {
      if (gateId && idx === 0) {
        await waitGate(gateId, res);
      } else {
        await sleep(gateId ? (deferred.length - 1 - idx) * 10 : delays[idx]);
      }
      if (res.destroyed) return;
      const patch = session.resume(
        b.instanceId,
        {
          title: `Slot ${idx} · Resolved Pure HTML`,
          detail: `Patched out of order after ${delays[idx]}ms with 0 hydration scripts.`,
        },
        'final',
      );
      writeChunk(res, patch.bytes);
    }),
  );

  if (!res.destroyed) {
    const tail = session.advance();
    res.end(tail.bytes);
  }
}

async function streamBench(url, res) {
  const count = url.searchParams.get('n') === '120' ? 120 : 48;
  const mode = url.searchParams.get('mode') === 'interactive' ? 'interactive' : 'pure';
  const stepMs = selectPreset(BENCH_STEP_MS, url.searchParams.get('pace'), 'streamed');
  const protocol = getBenchProtocol(count, mode);

  res.writeHead(200, {
    'Content-Type': 'text/html; charset=utf-8',
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
  });

  const session = protocol.streamResponse({ entry: 'bench.html', requestPath: '/bench' });
  let step = session.start({});
  writeChunk(res, step.bytes);

  const deferred = [];
  while (step.boundary) {
    deferred.push(step.boundary);
    step = session.advance();
    writeChunk(res, step.bytes);
  }

  // Emit patches in strict reverse order (N-1 down to 0) to stress out-of-order patching.
  for (let i = deferred.length - 1; i >= 0; i--) {
    if (stepMs > 0) await sleep(stepMs);
    if (res.destroyed) return;
    const b = deferred[i];
    const state = mode === 'interactive'
      ? { heading: `Slot ${i}`, metric: `#${i}`, note: `Resolved #${deferred.length - i}`, badge: 'OOO', acks: 0 }
      : { detail: `Resolved #${deferred.length - i} of ${deferred.length}` };
    const patch = session.resume(b.instanceId, state, 'final');
    writeChunk(res, patch.bytes);
  }

  if (!res.destroyed) {
    const tail = session.advance();
    res.end(tail.bytes);
  }
}

function serveStatic(pathname, res) {
  const rel = pathname.replace(/^\/+/, '');
  const full = path.resolve(distDir, rel);
  if (!full.startsWith(distDir + path.sep) || !existsSync(full)) {
    res.writeHead(404);
    res.end('Not Found');
    return;
  }
  const ext = path.extname(full);
  res.writeHead(200, {
    'Content-Type': MIME_TYPES[ext] ?? 'application/octet-stream',
    'Cache-Control': 'no-cache',
  });
  res.end(readFileSync(full));
}

const server = createServer((req, res) => {
  const url = new URL(req.url ?? '/', `http://127.0.0.1:${port}`);
  if (req.method === 'GET' && url.pathname === '/health') {
    res.writeHead(204);
    res.end();
    return;
  }
  if (req.method === 'POST' && url.pathname === '/release') {
    const id = url.searchParams.get('id');
    if (id) releaseGate(id);
    res.writeHead(204);
    res.end();
    return;
  }
  if (req.method === 'GET' && url.pathname === '/') {
    void streamInteractive(url, res).catch((err) => {
      console.error(err);
      if (!res.headersSent) res.writeHead(500);
      res.end();
    });
    return;
  }
  if (req.method === 'GET' && url.pathname === '/pure-html') {
    void streamPureHtml(url, res).catch((err) => {
      console.error(err);
      if (!res.headersSent) res.writeHead(500);
      res.end();
    });
    return;
  }
  if (req.method === 'GET' && url.pathname === '/bench') {
    void streamBench(url, res).catch((err) => {
      console.error(err);
      if (!res.headersSent) res.writeHead(500);
      res.end();
    });
    return;
  }
  serveStatic(url.pathname, res);
});

// Pre-warm the default benchmark protocols so first request has zero build jitter.
getBenchProtocol(48, 'pure');
getBenchProtocol(48, 'interactive');
getBenchProtocol(120, 'pure');

server.listen(port, '127.0.0.1', () => {
  console.log(`WebUI Out-of-Order Streaming Demo listening on http://127.0.0.1:${port}`);
  console.log(`  Interactive Hybrid OOO : http://127.0.0.1:${port}/`);
  console.log(`  Zero-JS Pure-HTML OOO  : http://127.0.0.1:${port}/pure-html`);
  console.log(`  48-Slot OOO Benchmark  : http://127.0.0.1:${port}/bench?n=48&mode=pure`);
});
