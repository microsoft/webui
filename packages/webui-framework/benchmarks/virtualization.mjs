// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Chromium memory & frame-time benchmark for `@microsoft/webui-framework/virtual/*`:
 * Compares plain `<for>` (Before) vs opt-in virtualized `<for virtual-*>` (After) across:
 * 1. Flat lists at 1,000, 10,000 (mount/unmount, PURE_FLAT_ROW, measured), and 50,000 rows.
 * 2. Heavy Shadow DOM custom-element rows (5,000 `<bench-card>` instances).
 * 3. 2D uniform ARIA grid (200 x 20 = 4,000 cells).
 * 4. Sparse 10,000,000-row virtual list with `@microsoft/webui-framework/virtual/rail.js`.
 */

import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const require = createRequire(join(root, 'packages', 'webui-framework', 'package.json'));
const support = createRequire(join(root, 'packages', 'webui-test-support', 'package.json'));
const { build } = support('esbuild');
const { chromium } = require('@playwright/test');

const SCROLL_FRAMES = 100;

const percentile = (values, p) => {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(sorted.length * p) - 1))];
};

async function bundleInline(contents) {
  const result = await build({
    stdin: {
      contents,
      sourcefile: 'bench-entry.ts',
      resolveDir: join(root, 'packages', 'webui-framework'),
      loader: 'ts',
    },
    bundle: true,
    minify: true,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    supported: { 'import-attributes': true },
    tsconfig: join(root, 'packages', 'webui-framework', 'tsconfig.test.json'),
    define: { __WEBUI_DEV__: 'false' },
    write: false,
  });
  return result.outputFiles[0].text;
}

const harnessCode = await bundleInline(`
  import { __setPureFlatReuseEnabled } from '@microsoft/webui-framework/virtual/fixed.js';
  import '@microsoft/webui-framework/virtual/measured.js';
  import '@microsoft/webui-framework/virtual/grid.js';
  import '@microsoft/webui-framework/virtual/rail.js';
  import { startRuntime } from '@microsoft/webui-framework/runtime.js';
  import { WebUIElement, observable, registerTemplateData } from '@microsoft/webui-framework';

  const listPaths = ['items', 'id', ['item', 'label'], ['item', 'sub']];
  const gridPaths = ['items', 'id', ['item', 'label']];

  const flatRowBlock = {
    h: '<div class="row"><span></span><small></small></div>',
    l: [2, 4, 0, 0],
    tx: [
      [[2, 0], [2]],
      [[3, 0], [3]],
    ],
  };

  const cardMeta = {
    v: 8,
    h: '<div class="card"><strong></strong><span></span><button type="button">Open</button></div>',
    l: [2, 6, 0, 0, 0],
    tx: [
      [[2, 0], [0]],
      [[3, 0], [1]],
    ],
    dp: { title: [0], subtitle: [1] },
    p: ['title', 'subtitle'],
    tr: ['title', 'subtitle'],
    sd: 1,
  };

  const cardRowBlock = {
    h: '<bench-card class="row"></bench-card>',
    l: [2, 0],
    a: [
      ['title', 0, 2],
      ['subtitle', 0, 3],
    ],
    ag: [[1, 0, 2]],
  };

  const gridCellBlock = {
    h: '<div class="gcell" role="gridcell"><span></span></div>',
    l: [2, 2, 0],
    tx: [[[2, 0], [2]]],
  };

  registerTemplateData({
    'bench-card': cardMeta,
    'bench-plain': {
      v: 8, h: '<div class="vp"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      dp: { items: [0] }, p: listPaths,
      b: [flatRowBlock], tr: ['items'], sd: 1,
    },
    'bench-vfixed': {
      v: 8, h: '<div class="vp"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      vp: [{ v: 1, r: 0, m: 0, rs: 36, sr: 0, an: 0, ck: 0, fl: 1 }],
      dp: { items: [0] }, p: listPaths,
      b: [flatRowBlock], tr: ['items'], sd: 1,
    },
    'bench-vmeasured': {
      v: 8, h: '<div class="vp"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      vp: [{ v: 1, r: 0, m: 1, rs: 44, sr: 0, an: 0, ck: 0, fl: 1 }],
      dp: { items: [0] }, p: listPaths,
      b: [flatRowBlock], tr: ['items'], sd: 1,
    },
    'bench-vsparse': {
      v: 8, h: '<div class="vp"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      vp: [{ v: 1, r: 0, m: 0, rs: 36, sr: 0, an: 0, ck: 0, fl: 3, ct: 'total', st: 'offset', rh: ['onRange', [['e']]] }],
      dp: { items: [0], total: [0], offset: [0] }, p: listPaths,
      b: [flatRowBlock], tr: ['items', 'total', 'offset'], sd: 1,
    },
    'bench-plain-shadow': {
      v: 8, h: '<div class="vp"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      dp: { items: [0] }, p: listPaths,
      b: [cardRowBlock], tr: ['items'], sd: 1,
    },
    'bench-vfixed-shadow': {
      v: 8, h: '<div class="vp"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      vp: [{ v: 1, r: 0, m: 0, rs: 48, sr: 0, an: 0, ck: 0, fl: 0 }],
      dp: { items: [0] }, p: listPaths,
      b: [cardRowBlock], tr: ['items'], sd: 1,
    },
    'bench-plain-grid': {
      v: 8, h: '<div class="vp grid-plain"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      dp: { items: [0] }, p: gridPaths,
      b: [gridCellBlock], tr: ['items'], sd: 1,
    },
    'bench-vgrid': {
      v: 8, h: '<div class="vp" role="grid"></div>', l: [2, 1],
      r: [[0, 'item', 0, [1, 0], 1]],
      vp: [{ v: 1, r: 0, m: 2, rs: 40, sr: 0, an: 0, ck: 3, fl: 9, cs: 100, cp: 20 }],
      dp: { items: [0] }, p: gridPaths,
      b: [gridCellBlock], tr: ['items'], sd: 1,
    },
  });

  startRuntime();

  class BenchCard extends WebUIElement {
    @observable title = '';
    @observable subtitle = '';
  }
  BenchCard.define('bench-card');

  class BenchBase extends WebUIElement {
    @observable items: Array<{ id: number; label: string; sub: string }> = [];
  }
  for (const tag of [
    'bench-plain', 'bench-vfixed', 'bench-vmeasured',
    'bench-plain-shadow', 'bench-vfixed-shadow',
    'bench-plain-grid', 'bench-vgrid',
  ]) {
    class C extends BenchBase {}
    C.define(tag);
  }

  class BenchSparse extends WebUIElement {
    @observable total = 10_000_000;
    @observable offset = 0;
    @observable items: Array<{ id: number; label: string; sub: string }> = [];
    onRange(e: CustomEvent<{ overscanStart: number; overscanEnd: number }>) {
      const s = Math.max(0, e.detail.overscanStart - 10);
      const end = Math.min(this.total, e.detail.overscanEnd + 10);
      const slice = new Array(end - s);
      for (let i = 0; i < slice.length; i++) {
        const idx = s + i;
        slice[i] = { id: idx, label: 'Row ' + idx, sub: 'Sparse ' + idx };
      }
      this.offset = s;
      this.items = slice;
    }
  }
  BenchSparse.define('bench-vsparse');

  (window as any).__bench = {
    setPureFlatReuse: __setPureFlatReuseEnabled,
  };
`);

const pageHtml = `<!doctype html>
<html>
<head>
<style>
  body { margin: 0; font-family: sans-serif; }
</style>
</head>
<body>
<script type="module">${harnessCode}</script>
</body>
</html>`;

async function readMetrics(cdp) {
  await cdp.send('HeapProfiler.collectGarbage');
  await cdp.send('HeapProfiler.collectGarbage');
  const { metrics } = await cdp.send('Performance.getMetrics');
  const map = Object.fromEntries(metrics.map(m => [m.name, m.value]));
  return {
    nodes: map.Nodes,
    jsHeapKiB: Math.round(map.JSHeapUsedSize / 1024),
    layoutMs: Number((map.LayoutDuration * 1000).toFixed(2)),
    recalcStyleMs: Number((map.RecalcStyleDuration * 1000).toFixed(2)),
  };
}

const browser = await chromium.launch({
  args: ['--js-flags=--expose-gc', '--enable-precise-memory-info'],
});

async function runCase(label, tagName, count, opts = {}) {
  const {
    reuseFlag = true,
    sparse = false,
    css = '.vp{height:600px;width:800px;overflow:auto}.row{height:36px;box-sizing:border-box;display:flex;gap:8px}',
    scrollStep = 180,
    scrollLeftStep = 0,
  } = opts;
  const context = await browser.newContext({ viewport: { width: 1024, height: 768 } });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send('Performance.enable');
  await cdp.send('HeapProfiler.enable');

  await page.setContent(pageHtml, { waitUntil: 'load' });
  await page.waitForFunction(() => Boolean(window.__bench));
  const before = await readMetrics(cdp);

  const mountMs = await page.evaluate(async ({ tagName, count, reuseFlag, css, sparse }) => {
    window.__bench.setPureFlatReuse(reuseFlag);
    const initLen = sparse ? 40 : count;
    const items = new Array(initLen);
    for (let i = 0; i < initLen; i++) items[i] = { id: i, label: `Item ${i}`, sub: `Detail ${i}` };

    const t0 = performance.now();
    const el = document.createElement(tagName);
    document.body.appendChild(el);
    await el.$whenRendered();
    const style = document.createElement('style');
    style.textContent = css;
    el.shadowRoot.appendChild(style);
    if (sparse) { el.total = count; el.offset = 0; }
    el.items = items;
    await el.$whenRendered();
    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    return performance.now() - t0;
  }, { tagName, count, reuseFlag, css, sparse });

  const afterMount = await readMetrics(cdp);

  const scrollStats = await page.evaluate(async ({ tagName, frames, scrollStep, scrollLeftStep }) => {
    const el = document.querySelector(tagName);
    const vp = el.shadowRoot.querySelector('.vp');
    const jsDurations = [];

    const origRaf = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = (cb) => origRaf((ts) => {
      const s = performance.now();
      cb(ts);
      jsDurations.push(performance.now() - s);
    });

    for (let f = 1; f <= frames; f++) {
      vp.scrollTop = f * scrollStep;
      if (scrollLeftStep) vp.scrollLeft = (f % 10) * scrollLeftStep;
      await new Promise(r => origRaf(r));
    }
    window.requestAnimationFrame = origRaf;
    return { jsDurations };
  }, { tagName, frames: SCROLL_FRAMES, scrollStep, scrollLeftStep });

  const afterScroll = await readMetrics(cdp);
  const liveRows = await page.evaluate(
    (t) => document.querySelector(t).shadowRoot.querySelectorAll('.row, .gcell').length,
    tagName,
  );
  if (liveRows === 0) {
    throw new Error(`Expected liveRows > 0 for ${label} (${tagName})`);
  }

  await context.close();
  return {
    label,
    count,
    liveRows,
    domNodesAfterMount: afterMount.nodes,
    domNodesAfterScroll: afterScroll.nodes,
    jsHeapAfterMountKiB: afterMount.jsHeapKiB,
    jsHeapAfterScrollKiB: afterScroll.jsHeapKiB,
    mountMs: Number(mountMs.toFixed(1)),
    layoutMs: Number((afterMount.layoutMs - before.layoutMs).toFixed(1)),
    styleMs: Number((afterMount.recalcStyleMs - before.recalcStyleMs).toFixed(1)),
    virtualizerJsP50Ms: scrollStats.jsDurations.length
      ? Number(percentile(scrollStats.jsDurations, 0.5).toFixed(2))
      : 0,
    virtualizerJsP99Ms: scrollStats.jsDurations.length
      ? Number(percentile(scrollStats.jsDurations, 0.99).toFixed(2))
      : 0,
  };
}

try {
  await runCase('warmup', 'bench-vfixed', 100);
  const shadowCss = '.vp{height:600px;width:800px;overflow:auto}.row{display:block;height:48px;box-sizing:border-box}';
  const gridCss = '.vp{height:600px;width:800px;overflow:auto}.grid-plain{display:grid;grid-template-columns:repeat(20,100px)}.gcell{height:40px;width:100px;box-sizing:border-box}';

  const results = [
    await runCase('1k flat (Before: plain <for>)', 'bench-plain', 1_000),
    await runCase('1k flat (After: virtual fixed)', 'bench-vfixed', 1_000),
    await runCase('10k flat (Before: plain <for>)', 'bench-plain', 10_000),
    await runCase('10k flat (After: virtual fixed, mount/unmount)', 'bench-vfixed', 10_000, { reuseFlag: false }),
    await runCase('10k flat (After: virtual fixed, PURE_FLAT_ROW)', 'bench-vfixed', 10_000, { reuseFlag: true }),
    await runCase('10k flat (After: virtual measured)', 'bench-vmeasured', 10_000, { reuseFlag: true }),
    await runCase('50k flat (Before: plain <for>)', 'bench-plain', 50_000),
    await runCase('50k flat (After: virtual fixed, PURE_FLAT_ROW)', 'bench-vfixed', 50_000, { reuseFlag: true }),
    await runCase('5k Shadow DOM rows (Before: plain <for>)', 'bench-plain-shadow', 5_000, { css: shadowCss }),
    await runCase('5k Shadow DOM rows (After: virtual fixed)', 'bench-vfixed-shadow', 5_000, { css: shadowCss }),
    await runCase('4k 2D Grid 200x20 (Before: plain <for>)', 'bench-plain-grid', 4_000, { css: gridCss, scrollStep: 60, scrollLeftStep: 120 }),
    await runCase('4k 2D Grid 200x20 (After: virtual grid)', 'bench-vgrid', 4_000, { css: gridCss, scrollStep: 60, scrollLeftStep: 120 }),
    await runCase('10M sparse (After: virtual fixed + rail)', 'bench-vsparse', 10_000_000, { sparse: true, scrollStep: 36_000 }),
  ];

  console.log(JSON.stringify({
    chromium: browser.version(),
    scrollFrames: SCROLL_FRAMES,
    results,
  }, null, 2));
} finally {
  await browser.close();
}
