// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Repeatable Chromium (`--expose-gc`) runtime ABBA micro-benchmark harness.
 *
 * Benchmarks `@microsoft/webui-framework` across:
 *   1. SSR hydration latency & post-GC JS heap on conditional-heavy 100-row and
 *      1,000-row templates (12 `<if>` blocks per row).
 *   2. `<for>` keyed list mutations on 1,000 rows:
 *      - single-row edit
 *      - partial filter (1,000 -> 500)
 *      - reverse & swap
 *      - full replace (1,000 disjoint keys)
 *   3. Bulk unmount / route-switch teardown (1,000 custom elements disconnected at once).
 *
 * Usage:
 *   pnpm --filter @microsoft/webui-framework bench:runtime
 *   pnpm --filter @microsoft/webui-framework bench:runtime origin/main
 *   pnpm --filter @microsoft/webui-framework bench:runtime <baseline-ref> <candidate-ref>
 *
 * Options:
 *   --samples <n>            Measured samples per version (default: 12; even in ABBA mode)
 *   --warmup <n>             Warmup iterations discarded before timing (default: 2)
 *   --cpu <rate>             Optional CDP CPU throttling multiplier (default: 1)
 *   --format <both|json|table> Output format (default: both — table on stderr, JSON on stdout)
 *   --out <path>             Write structured JSON output to a file
 *   --only <id1,id2,...>     Comma-separated subset of scenario IDs to run
 */

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { brotliCompressSync, gzipSync } from 'node:zlib';
import { loadWorkspaceWebui } from './lib/index.mjs';

const pkgDir = fileURLToPath(new URL('..', import.meta.url));
const repoRoot = resolve(pkgDir, '..', '..');
const frameworkRequire = createRequire(resolve(pkgDir, 'package.json'));
const supportRequire = createRequire(resolve(pkgDir, '..', 'webui-test-support', 'package.json'));
const { chromium } = frameworkRequire('@playwright/test');
const { build } = supportRequire('esbuild');

const ALL_SCENARIOS = [
  'hydrate-cond-100',
  'hydrate-cond-1000',
  'for-single-edit-1000',
  'for-partial-filter-1000',
  'for-reverse-swap-1000',
  'for-full-replace-1000',
  'bulk-unmount-1000',
];

const { values: cli, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    samples: { type: 'string', default: '12' },
    warmup: { type: 'string', default: '2' },
    cpu: { type: 'string', default: '1' },
    format: { type: 'string', default: 'both' },
    out: { type: 'string' },
    only: { type: 'string' },
  },
});

assert(
  positionals.length <= 2,
  'Usage: node benchmarks/runtime-microbench.mjs [baseline-ref] [candidate-ref] [--samples 12] [--warmup 2] [--cpu 1] [--format both|json|table] [--out path]',
);

const rawSamples = Number(cli.samples);
const warmupCount = Number(cli.warmup);
const cpuRate = Number(cli.cpu);
assert(Number.isInteger(rawSamples) && rawSamples >= 2, '--samples must be an integer >= 2');
assert(Number.isInteger(warmupCount) && warmupCount >= 0, '--warmup must be an integer >= 0');
assert(Number.isFinite(cpuRate) && cpuRate >= 1, '--cpu must be a finite number >= 1');
assert(
  cli.format === 'both' || cli.format === 'json' || cli.format === 'table',
  '--format must be one of: both, json, table',
);

const selectedScenarios = cli.only
  ? cli.only.split(',').map(s => s.trim()).filter(Boolean)
  : ALL_SCENARIOS;
for (const id of selectedScenarios) {
  assert(ALL_SCENARIOS.includes(id), `Unknown scenario "${id}". Valid: ${ALL_SCENARIOS.join(', ')}`);
}

const git = (...args) =>
  execFileSync('git', ['--no-pager', ...args], { cwd: repoRoot, encoding: 'utf8' });

const baselineRef = positionals[0]
  ? git('rev-parse', '--verify', '--end-of-options', `${positionals[0]}^{commit}`).trim()
  : null;
const candidateRef = positionals[1]
  ? git('rev-parse', '--verify', '--end-of-options', `${positionals[1]}^{commit}`).trim()
  : null;
const isAbba = baselineRef !== null;
// ABBA executes symmetric [A, B, B, A] blocks (2 samples per version per block).
const sampleCount = isAbba && rawSamples % 2 !== 0 ? rawSamples + 1 : rawSamples;

const COND_COUNT = 12;

async function compileMicrobenchAot() {
  const { buildWebuiProtocol, createRuntimeDefines } = await loadWorkspaceWebui();
  const dir = mkdtempSync(join(tmpdir(), 'webui-runtime-microbench-'));
  const write = (rel, text) => {
    const full = join(dir, rel);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, text, 'utf8');
  };
  let conds = '';
  for (let i = 0; i < COND_COUNT; i++) {
    conds += `<if condition="row.c${i}"><i class="b${i}">{{row.v${i}}}</i></if>`;
  }
  write('index.html', '<!doctype html><html><body><bench-grid></bench-grid><bench-card></bench-card></body></html>');
  write(
    'bench-grid/bench-grid.html',
    `<div class="list"><for each="row in rows" key="{{row.id}}"><div class="row" data-id="{{row.id}}"><span class="title">{{row.title}}</span>${conds}<button class="act" @click="{onSelect(row.id)}">Go</button></div></for></div>`,
  );
  write('bench-grid/bench-grid.ts', 'export {};\n');
  write(
    'bench-card/bench-card.html',
    '<article class="card" ?data-selected="{{selected}}"><span class="name">{{name}}</span><if condition="badge"><em class="badge">{{badge}}</em></if><button class="pick" @click="{onPick()}">Pick</button></article>',
  );
  write('bench-card/bench-card.ts', 'export {};\n');
  const built = buildWebuiProtocol({
    appDir: dir,
    entry: 'index.html',
    css: 'style',
    dom: 'shadow',
    plugin: 'webui',
    minify: true,
    keepClientTemplates: true,
  });
  for (const [rel, content] of Object.entries(built.jsClientFiles)) write(rel, content);
  return { dir, entry: join(dir, built.jsClientEntry), defines: createRuntimeDefines(built) };
}

const aotBench = await compileMicrobenchAot();
process.on('exit', () => { rmSync(aotBench.dir, { recursive: true, force: true }); });

function makeRowData(id, prefix = 'Row') {
  const row = { id, title: `${prefix} ${id}` };
  for (let c = 0; c < COND_COUNT; c++) {
    row[`c${c}`] = ((id + c) & 1) === 0;
    row[`v${c}`] = `${id}:${c}`;
  }
  return row;
}

function makeRowsData(count, startId = 0, prefix = 'Row') {
  const rows = new Array(count);
  for (let i = 0; i < count; i++) rows[i] = makeRowData(startId + i, prefix);
  return rows;
}

function buildSsrHtml(rowCount) {
  const rows = makeRowsData(rowCount);
  const parts = new Array(rowCount + 4);
  parts[0] = '<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Runtime Microbench</title></head><body><bench-grid><template shadowrootmode="open"><div class="list"><!--wr-->';
  for (let i = 0; i < rowCount; i++) {
    const r = rows[i];
    let rowHtml = `<!--wi--><div class="row" data-id="${r.id}"><span class="title">${r.title}</span>`;
    for (let c = 0; c < COND_COUNT; c++) {
      rowHtml += r[`c${c}`] ? `<!--wc--><i class="b${c}">${r[`v${c}`]}</i><!--/wc-->` : '<!--wc--><!--/wc-->';
    }
    rowHtml += '<button class="act">Go</button></div>';
    parts[i + 1] = rowHtml;
  }
  const payload = JSON.stringify({
    state: { rows, name: 'seed', selected: false, badge: 'ok' },
  }).replace(/</g, '\\u003c');
  parts[rowCount + 1] = '<!--/wr--></div></template></bench-grid><div id="route-outlet"></div>';
  parts[rowCount + 2] = `<script type="application/json" id="webui-data">${payload}</script>`;
  parts[rowCount + 3] = '<script type="module" src="/bench.js"></script></body></html>';
  return parts.join('');
}

const BENCH_CLIENT_SOURCE = `
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';
import { FLUSH_UPDATES } from './src/render-scheduler.ts';
import { registerAotClient } from ${JSON.stringify(aotBench.entry)};

let selectedId = -1;
let pickCount = 0;

class BenchGrid extends WebUIElement {
  @observable rows = [];

  onSelect(id) {
    selectedId = id;
  }
}

class BenchCard extends WebUIElement {
  @observable name = '';
  @observable selected = false;
  @observable badge = '';

  onPick() {
    pickCount += 1;
  }
}

const hydrateStart = performance.now();
BenchGrid.define('bench-grid');
BenchCard.define('bench-card');
startRuntime({ client: registerAotClient });
const hydrateEnd = performance.now();

const grid = document.querySelector('bench-grid');
const outlet = document.getElementById('route-outlet');

function makeRow(id, prefix = 'Row') {
  const row = { id, title: prefix + ' ' + id };
  for (let c = 0; c < 12; c++) {
    row['c' + c] = ((id + c) & 1) === 0;
    row['v' + c] = id + ':' + c;
  }
  return row;
}

function makeRows(count, startId = 0, prefix = 'Row') {
  const rows = new Array(count);
  for (let i = 0; i < count; i++) rows[i] = makeRow(startId + i, prefix);
  return rows;
}

let baseRows1000 = null;
let replaceGen = 1;

function ensureBase1000() {
  if (!baseRows1000) baseRows1000 = makeRows(1000, 0, 'Row');
  return baseRows1000;
}

window.__microbench = {
  hydrationMs: hydrateEnd - hydrateStart,
  hydratedFromSSR: grid ? grid.$hydratedFromSSR : false,
  ready: grid ? grid.$ready : false,
  rowCount() {
    return grid?.shadowRoot?.querySelectorAll('.row').length ?? 0;
  },
  verifyHydratedReactivity() {
    const next = grid.rows.slice();
    const updated = { ...next[0], title: 'Verified 0', c1: !next[0].c1 };
    next[0] = updated;
    grid.rows = next;
    grid[FLUSH_UPDATES]();
    const title = grid.shadowRoot.querySelector('.row .title')?.textContent;
    if (title !== 'Verified 0') throw new Error('Hydrated reactivity check failed: ' + title);
    return true;
  },
  resetBase1000() {
    grid.rows = ensureBase1000();
    grid[FLUSH_UPDATES]();
  },
  measureSingleEdit(iter) {
    const base = ensureBase1000();
    const idx = 500;
    const next = base.slice();
    const cur = base[idx];
    next[idx] = {
      ...cur,
      title: 'Edited ' + iter,
      c0: !cur.c0,
      c1: !cur.c1,
    };
    const t0 = performance.now();
    grid.rows = next;
    grid[FLUSH_UPDATES]();
    const elapsed = performance.now() - t0;
    const rows = grid.shadowRoot.querySelectorAll('.row');
    if (rows.length !== 1000) throw new Error('Expected 1000 rows after single edit');
    const title = rows[idx].querySelector('.title')?.textContent;
    if (title !== 'Edited ' + iter) throw new Error('Single edit mismatch: ' + title);
    return elapsed;
  },
  measurePartialFilter() {
    const base = ensureBase1000();
    const filtered = new Array(500);
    for (let i = 0; i < 500; i++) filtered[i] = base[i * 2];
    const t0 = performance.now();
    grid.rows = filtered;
    grid[FLUSH_UPDATES]();
    const elapsed = performance.now() - t0;
    const count = grid.shadowRoot.querySelectorAll('.row').length;
    if (count !== 500) throw new Error('Expected 500 rows after partial filter, got ' + count);
    return elapsed;
  },
  measureReverseSwap() {
    const base = ensureBase1000();
    const reversed = base.slice().reverse();
    // Additional targeted swaps after full reverse
    const swap = (a, b) => { const tmp = reversed[a]; reversed[a] = reversed[b]; reversed[b] = tmp; };
    swap(0, 999);
    swap(1, 998);
    swap(250, 749);
    const t0 = performance.now();
    grid.rows = reversed;
    grid[FLUSH_UPDATES]();
    const elapsed = performance.now() - t0;
    const rows = grid.shadowRoot.querySelectorAll('.row');
    if (rows.length !== 1000) throw new Error('Expected 1000 rows after reverse/swap');
    const firstId = rows[0].getAttribute('data-id');
    const lastId = rows[999].getAttribute('data-id');
    if (firstId !== String(reversed[0].id) || lastId !== String(reversed[999].id)) {
      throw new Error('Reverse/swap order mismatch: ' + firstId + ' / ' + lastId);
    }
    return elapsed;
  },
  measureFullReplace() {
    const startId = ++replaceGen * 10000;
    const replacement = makeRows(1000, startId, 'Gen' + replaceGen);
    const t0 = performance.now();
    grid.rows = replacement;
    grid[FLUSH_UPDATES]();
    const elapsed = performance.now() - t0;
    const rows = grid.shadowRoot.querySelectorAll('.row');
    if (rows.length !== 1000) throw new Error('Expected 1000 rows after full replace');
    if (rows[0].getAttribute('data-id') !== String(startId)) {
      throw new Error('Full replace first key mismatch');
    }
    return elapsed;
  },
  mountCards1000() {
    outlet.replaceChildren();
    const frag = document.createDocumentFragment();
    for (let i = 0; i < 1000; i++) {
      const card = document.createElement('bench-card');
      card.name = 'Card ' + i;
      card.selected = (i & 1) === 0;
      card.badge = (i & 3) === 0 ? 'NEW' : '';
      frag.appendChild(card);
    }
    outlet.appendChild(frag);
    const cards = outlet.children;
    for (let i = 0; i < cards.length; i++) cards[i][FLUSH_UPDATES]();
    if (cards.length !== 1000) throw new Error('Expected 1000 mounted cards');
  },
  async measureBulkUnmount1000() {
    const t0 = performance.now();
    outlet.replaceChildren();
    // Yield microtask so all 1,000 disconnectedCallback -> $destroy() teardowns execute.
    await Promise.resolve();
    const elapsed = performance.now() - t0;
    if (outlet.childElementCount !== 0) throw new Error('Bulk unmount did not clear outlet');
    return elapsed;
  },
  perfHeapBytes() {
    return performance.memory ? performance.memory.usedJSHeapSize : null;
  },
  stats() {
    return { selectedId, pickCount };
  },
};
`;

async function bundleVersion(reference) {
  const snapshotSources = new Map();
  if (reference) {
    const files = git('ls-tree', '-r', '--name-only', reference, '--', 'packages/webui-framework/src')
      .trim()
      .split(/\r?\n/)
      .filter(Boolean);
    for (const file of files) {
      if (file.endsWith('.ts')) snapshotSources.set(file, git('show', `${reference}:${file}`));
    }
  }

  const res = await build({
    stdin: {
      contents: BENCH_CLIENT_SOURCE,
      sourcefile: 'runtime-microbench-entry.ts',
      resolveDir: pkgDir,
      loader: 'ts',
    },
    tsconfig: resolve(pkgDir, 'tsconfig.test.json'),
    bundle: true,
    minify: true,
    write: false,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    supported: { 'import-attributes': true },
    define: { __WEBUI_DEV__: 'false', ...aotBench.defines },
    alias: {
      '@microsoft/webui-framework/aot-runtime.js': resolve(pkgDir, 'src', 'aot-runtime.ts'),
      '@microsoft/webui-framework/runtime.js': resolve(pkgDir, 'src', 'runtime.ts'),
      '@microsoft/webui-framework': resolve(pkgDir, 'src', 'index.ts'),
    },
    plugins: reference
      ? [{
          name: 'git-snapshot-loader',
          setup(plugin) {
            plugin.onResolve({ filter: /^\.\.?\/.+\.[jt]s$/ }, ({ path: spec, importer }) => {
              if (!importer || !/[\\/]webui-framework[\\/]src[\\/]/.test(importer)) return null;
              const resolvedTs = resolve(dirname(importer), spec.replace(/\.js$/, '.ts'));
              const key = relative(repoRoot, resolvedTs).replaceAll('\\', '/');
              if (snapshotSources.has(key)) return { path: resolvedTs };
              return null;
            });
            plugin.onLoad({ filter: /[\\/]webui-framework[\\/]src[\\/].*\.ts$/ }, ({ path }) => {
              const key = relative(repoRoot, path).replaceAll('\\', '/');
              const contents = snapshotSources.get(key);
              if (contents === undefined) {
                throw new Error(`Snapshot ${reference} is missing ${key}`);
              }
              return { contents, loader: 'ts' };
            });
          },
        }]
      : [],
  });

  const code = res.outputFiles[0].text;
  const buf = Buffer.from(code, 'utf8');
  return {
    code,
    sha256: createHash('sha256').update(buf).digest('hex').slice(0, 16),
    bytes: buf.byteLength,
    gzipBytes: gzipSync(buf).byteLength,
    brotliBytes: brotliCompressSync(buf).byteLength,
  };
}

function stats(values) {
  const sorted = values.slice().sort((a, b) => a - b);
  const n = sorted.length;
  const quantile = p => {
    const pos = (n - 1) * p;
    const lo = Math.floor(pos);
    const hi = Math.ceil(pos);
    return lo === hi ? sorted[lo] : sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo);
  };
  const p25 = quantile(0.25);
  const p50 = quantile(0.5);
  const p75 = quantile(0.75);
  const p95 = quantile(0.95);
  const mean = values.reduce((sum, v) => sum + v, 0) / n;
  return {
    p50: round3(p50),
    p95: round3(p95),
    mean: round3(mean),
    min: round3(sorted[0]),
    max: round3(sorted[n - 1]),
    iqr: round3(p75 - p25),
    samples: values.map(round3),
  };
}

function round3(n) {
  return Math.round(n * 1000) / 1000;
}

function toMB(bytes) {
  return bytes === null ? null : round3(bytes / (1024 * 1024));
}

function buildAbbaOrder(count) {
  const order = [];
  for (let i = 0; i < count; i += 2) {
    order.push('baseline', 'candidate', 'candidate', 'baseline');
  }
  return order;
}

async function collectPostGcHeap(page, cdp) {
  await page.evaluate(
    () =>
      new Promise(resolve => {
        setTimeout(() => {
          requestAnimationFrame(() => {
            window.gc?.();
            setTimeout(() => {
              window.gc?.();
              resolve();
            }, 5);
          });
        }, 0);
      }),
  );
  await cdp.send('HeapProfiler.collectGarbage');
  await page.evaluate(() => window.gc?.());
  await cdp.send('HeapProfiler.collectGarbage');
  const [{ usedSize: cdpUsedBytes }, perfUsedBytes] = await Promise.all([
    cdp.send('Runtime.getHeapUsage'),
    page.evaluate(() => window.__microbench.perfHeapBytes()),
  ]);
  return { cdpUsedBytes, perfUsedBytes };
}

async function openBenchPage(browser, bundleCode, html) {
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', err => errors.push(err.message));
  await page.route('http://microbench.test/**', route => {
    const pathname = new URL(route.request().url()).pathname;
    if (pathname === '/bench.js') {
      return route.fulfill({ contentType: 'application/javascript; charset=utf-8', body: bundleCode });
    }
    return route.fulfill({ contentType: 'text/html; charset=utf-8', body: html });
  });
  const cdp = await context.newCDPSession(page);
  if (cpuRate !== 1) {
    await cdp.send('Emulation.setCPUThrottlingRate', { rate: cpuRate });
  }
  await page.goto('http://microbench.test/', { waitUntil: 'load' });
  await page.waitForFunction(() => window.__microbench?.ready === true);
  assert.deepEqual(errors, [], `Page errors: ${errors.join('; ')}`);
  return { context, page, cdp, errors };
}

async function runHydrationScenario(browser, versions, versionOrder, rowCount) {
  const html = buildSsrHtml(rowCount);
  const perVersion = Object.fromEntries(
    Object.keys(versions).map(v => [v, { latency: [], cdpHeap: [], perfHeap: [] }]),
  );

  // Warmup
  for (let w = 0; w < warmupCount; w++) {
    for (const v of Object.keys(versions)) {
      const { context, page, cdp } = await openBenchPage(browser, versions[v].code, html);
      await collectPostGcHeap(page, cdp);
      await context.close();
    }
  }

  for (const v of versionOrder) {
    const { context, page, cdp, errors } = await openBenchPage(browser, versions[v].code, html);
    const meta = await page.evaluate(() => ({
      ms: window.__microbench.hydrationMs,
      fromSSR: window.__microbench.hydratedFromSSR,
      rows: window.__microbench.rowCount(),
    }));
    assert.equal(meta.fromSSR, true, `Expected SSR hydration for ${v}`);
    assert.equal(meta.rows, rowCount, `Expected ${rowCount} hydrated rows for ${v}`);
    const heap = await collectPostGcHeap(page, cdp);
    await page.evaluate(() => window.__microbench.verifyHydratedReactivity());
    assert.deepEqual(errors, [], `Page errors: ${errors.join('; ')}`);
    perVersion[v].latency.push(meta.ms);
    perVersion[v].cdpHeap.push(heap.cdpUsedBytes);
    if (heap.perfUsedBytes !== null) perVersion[v].perfHeap.push(heap.perfUsedBytes);
    await context.close();
  }

  return perVersion;
}

async function runStatefulMutationScenario(browser, versions, versionOrder, kind) {
  const html = buildSsrHtml(kind === 'bulk-unmount-1000' ? 0 : 1000);
  const sessions = {};
  for (const [v, bundle] of Object.entries(versions)) {
    sessions[v] = await openBenchPage(browser, bundle.code, html);
    if (kind !== 'bulk-unmount-1000') {
      await sessions[v].page.evaluate(() => window.__microbench.resetBase1000());
    }
  }

  const perVersion = Object.fromEntries(
    Object.keys(versions).map(v => [v, { latency: [], cdpHeap: [], perfHeap: [] }]),
  );

  let iter = 0;
  const runOnce = async (v, record) => {
    const { page, cdp, errors } = sessions[v];
    let elapsed;
    if (kind === 'for-single-edit-1000') {
      await page.evaluate(() => window.__microbench.resetBase1000());
      elapsed = await page.evaluate(n => window.__microbench.measureSingleEdit(n), ++iter);
    } else if (kind === 'for-partial-filter-1000') {
      await page.evaluate(() => window.__microbench.resetBase1000());
      elapsed = await page.evaluate(() => window.__microbench.measurePartialFilter());
    } else if (kind === 'for-reverse-swap-1000') {
      await page.evaluate(() => window.__microbench.resetBase1000());
      elapsed = await page.evaluate(() => window.__microbench.measureReverseSwap());
    } else if (kind === 'for-full-replace-1000') {
      elapsed = await page.evaluate(() => window.__microbench.measureFullReplace());
    } else if (kind === 'bulk-unmount-1000') {
      await page.evaluate(() => window.__microbench.mountCards1000());
      elapsed = await page.evaluate(() => window.__microbench.measureBulkUnmount1000());
    }
    assert.deepEqual(errors, [], `Page errors in ${kind}: ${errors.join('; ')}`);
    if (record) {
      perVersion[v].latency.push(elapsed);
      if (kind === 'for-full-replace-1000' || kind === 'bulk-unmount-1000') {
        const heap = await collectPostGcHeap(page, cdp);
        perVersion[v].cdpHeap.push(heap.cdpUsedBytes);
        if (heap.perfUsedBytes !== null) perVersion[v].perfHeap.push(heap.perfUsedBytes);
      }
    }
  };

  try {
    for (let w = 0; w < warmupCount; w++) {
      for (const v of Object.keys(versions)) await runOnce(v, false);
    }
    for (const v of versionOrder) {
      await runOnce(v, true);
    }
    // Capture one post-GC steady-state heap snapshot for non-teardown scenarios too.
    for (const [v, { page, cdp }] of Object.entries(sessions)) {
      if (perVersion[v].cdpHeap.length === 0) {
        const heap = await collectPostGcHeap(page, cdp);
        perVersion[v].cdpHeap.push(heap.cdpUsedBytes);
        if (heap.perfUsedBytes !== null) perVersion[v].perfHeap.push(heap.perfUsedBytes);
      }
    }
  } finally {
    for (const { context } of Object.values(sessions)) await context.close();
  }

  return perVersion;
}

function summarizeVersion(raw) {
  const latency = stats(raw.latency);
  const cdpHeap = raw.cdpHeap.length ? stats(raw.cdpHeap) : null;
  const perfHeap = raw.perfHeap.length ? stats(raw.perfHeap) : null;
  return {
    latencyMs: latency,
    postGcHeap: {
      cdpUsedMB: cdpHeap ? toMB(cdpHeap.p50) : null,
      cdpUsedBytesP50: cdpHeap ? Math.round(cdpHeap.p50) : null,
      perfMemoryMB: perfHeap ? toMB(perfHeap.p50) : null,
      perfMemoryBytesP50: perfHeap ? Math.round(perfHeap.p50) : null,
    },
  };
}

function computeComparison(base, cand) {
  const msDelta = round3(cand.latencyMs.p50 - base.latencyMs.p50);
  const pctDelta = base.latencyMs.p50 > 0
    ? round3((msDelta / base.latencyMs.p50) * 100)
    : 0;
  const heapDeltaBytes = (base.postGcHeap.cdpUsedBytesP50 !== null && cand.postGcHeap.cdpUsedBytesP50 !== null)
    ? cand.postGcHeap.cdpUsedBytesP50 - base.postGcHeap.cdpUsedBytesP50
    : null;
  const heapDeltaPct = (heapDeltaBytes !== null && base.postGcHeap.cdpUsedBytesP50 > 0)
    ? round3((heapDeltaBytes / base.postGcHeap.cdpUsedBytesP50) * 100)
    : null;
  return {
    latencyDeltaMs: msDelta,
    latencyDeltaPct: pctDelta,
    cdpHeapDeltaKB: heapDeltaBytes === null ? null : round3(heapDeltaBytes / 1024),
    cdpHeapDeltaPct: heapDeltaPct,
  };
}

function formatTable(report) {
  const lines = [];
  lines.push('');
  lines.push('=== WebUI Framework Runtime Micro-Benchmark ===');
  lines.push(
    `Mode: ${report.environment.mode} | Samples: ${report.environment.samples} (warmup: ${report.environment.warmup}) | Chromium: ${report.environment.chromium} | Node: ${report.environment.node}`,
  );
  if (report.environment.mode === 'abba') {
    lines.push(
      `Baseline: ${report.environment.baselineRef.slice(0, 10)} (${report.bundles.baseline.gzipBytes} B gz) vs Candidate: ${(report.environment.candidateRef ?? 'working-tree').slice(0, 12)} (${report.bundles.candidate.gzipBytes} B gz)`,
    );
    lines.push('');
    lines.push(
      'Scenario'.padEnd(26) +
      'Base P50'.padStart(10) +
      'Cand P50'.padStart(10) +
      'Delta %'.padStart(10) +
      'Base Heap'.padStart(12) +
      'Cand Heap'.padStart(12) +
      'Heap Δ'.padStart(10),
    );
    lines.push('-'.repeat(90));
    for (const [id, data] of Object.entries(report.scenarios)) {
      const b = data.baseline;
      const c = data.candidate;
      const d = data.comparison;
      const sign = d.latencyDeltaPct >= 0 ? '+' : '';
      const hSign = (d.cdpHeapDeltaPct ?? 0) >= 0 ? '+' : '';
      lines.push(
        id.padEnd(26) +
        `${b.latencyMs.p50.toFixed(2)}ms`.padStart(10) +
        `${c.latencyMs.p50.toFixed(2)}ms`.padStart(10) +
        `${sign}${d.latencyDeltaPct.toFixed(1)}%`.padStart(10) +
        `${(b.postGcHeap.cdpUsedMB ?? 0).toFixed(2)}MB`.padStart(12) +
        `${(c.postGcHeap.cdpUsedMB ?? 0).toFixed(2)}MB`.padStart(12) +
        `${hSign}${(d.cdpHeapDeltaPct ?? 0).toFixed(1)}%`.padStart(10),
      );
    }
  } else {
    lines.push(
      `HEAD: ${report.environment.head.slice(0, 10)} | Bundle: ${report.bundles.current.bytes} B raw / ${report.bundles.current.gzipBytes} B gz / ${report.bundles.current.brotliBytes} B br`,
    );
    lines.push('');
    lines.push(
      'Scenario'.padEnd(26) +
      'P50'.padStart(10) +
      'P95'.padStart(10) +
      'IQR'.padStart(10) +
      'CDP Heap'.padStart(12) +
      'Perf Mem'.padStart(12),
    );
    lines.push('-'.repeat(80));
    for (const [id, data] of Object.entries(report.scenarios)) {
      const cur = data.current;
      lines.push(
        id.padEnd(26) +
        `${cur.latencyMs.p50.toFixed(2)}ms`.padStart(10) +
        `${cur.latencyMs.p95.toFixed(2)}ms`.padStart(10) +
        `${cur.latencyMs.iqr.toFixed(2)}ms`.padStart(10) +
        `${(cur.postGcHeap.cdpUsedMB ?? 0).toFixed(2)}MB`.padStart(12) +
        `${cur.postGcHeap.perfMemoryMB !== null ? `${cur.postGcHeap.perfMemoryMB.toFixed(2)}MB` : 'n/a'}`.padStart(12),
      );
    }
  }
  lines.push('');
  return lines.join('\n');
}

const versions = isAbba
  ? {
      baseline: await bundleVersion(baselineRef),
      candidate: await bundleVersion(candidateRef),
    }
  : {
      current: await bundleVersion(null),
    };

const versionOrder = isAbba
  ? buildAbbaOrder(sampleCount)
  : new Array(sampleCount).fill('current');

const browser = await chromium.launch({
  args: [
    '--js-flags=--expose-gc',
    '--enable-precise-memory-info',
    '--enable-blink-features=DeclarativeCSSModules',
  ],
});

try {
  const scenarios = {};
  for (const id of selectedScenarios) {
    let raw;
    if (id === 'hydrate-cond-100') {
      raw = await runHydrationScenario(browser, versions, versionOrder, 100);
    } else if (id === 'hydrate-cond-1000') {
      raw = await runHydrationScenario(browser, versions, versionOrder, 1000);
    } else {
      raw = await runStatefulMutationScenario(browser, versions, versionOrder, id);
    }

    const entry = {};
    for (const v of Object.keys(versions)) entry[v] = summarizeVersion(raw[v]);
    if (isAbba) entry.comparison = computeComparison(entry.baseline, entry.candidate);
    scenarios[id] = entry;
  }

  const report = {
    environment: {
      mode: isAbba ? 'abba' : 'baseline',
      head: git('rev-parse', 'HEAD').trim(),
      baselineRef,
      candidateRef,
      samples: sampleCount,
      warmup: warmupCount,
      cpuSlowdown: cpuRate,
      chromium: browser.version(),
      node: process.version,
      platform: process.platform,
      arch: process.arch,
    },
    bundles: Object.fromEntries(
      Object.entries(versions).map(([k, b]) => [
        k,
        { sha256: b.sha256, bytes: b.bytes, gzipBytes: b.gzipBytes, brotliBytes: b.brotliBytes },
      ]),
    ),
    scenarios,
  };

  const json = JSON.stringify(report, null, 2);
  if (cli.out) {
    const outPath = resolve(process.cwd(), cli.out);
    mkdirSync(dirname(outPath), { recursive: true });
    writeFileSync(outPath, `${json}\n`, 'utf8');
  }

  const table = formatTable(report);
  if (cli.format === 'table') {
    process.stdout.write(`${table}\n`);
  } else if (cli.format === 'json') {
    process.stdout.write(`${json}\n`);
  } else {
    process.stderr.write(`${table}\n`);
    process.stdout.write(`${json}\n`);
  }
} finally {
  await browser.close();
}
