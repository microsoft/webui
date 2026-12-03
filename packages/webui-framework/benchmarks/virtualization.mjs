// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Chromium memory & frame-time benchmark for `@microsoft/webui-framework/virtual/*`:
 * 1. Non-virtualized `<for>` vs Virtualized `<for virtual-row-size="36">` (10,000 rows).
 * 2. `PURE_FLAT_ROW` ordered head-to-tail reuse vs mount/unmount across 200 scroll frames.
 */

import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const require = createRequire(join(root, 'packages', 'webui-framework', 'package.json'));
const support = createRequire(join(root, 'packages', 'webui-test-support', 'package.json'));
const { build } = support('esbuild');
const { chromium } = require('@playwright/test');

const ROW_COUNT = 10_000;
const SCROLL_FRAMES = 200;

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
  import { startRuntime } from '@microsoft/webui-framework/runtime.js';
  import { WebUIElement, observable, registerTemplateData } from '@microsoft/webui-framework';

  const plainMeta = {
    v: 5,
    h: '<div class="vp"></div>',
    l: [2, 1],
    r: [['items', 'item', 0, [1, 0], 'id']],
    b: [{
      h: '<div class="row"><span></span></div>',
      l: [2, 2, 0],
      tx: [[[2, 0], [['item.label']]]],
    }],
    tr: ['items'],
    sd: 1,
  };

  const virtualMeta = {
    v: 5,
    h: '<div class="vp"></div>',
    l: [2, 1],
    r: [['items', 'item', 0, [1, 0], 'id']],
    vp: [{ v: 1, r: 0, m: 0, rs: 36, sr: 0, an: 0, ck: 0, fl: 1 }],
    b: [{
      h: '<div class="row"><span></span></div>',
      l: [2, 2, 0],
      tx: [[[2, 0], [['item.label']]]],
    }],
    tr: ['items'],
    sd: 1,
  };

  registerTemplateData({
    'bench-plain': plainMeta,
    'bench-virtual': virtualMeta,
  });

  startRuntime();

  class BenchList extends WebUIElement {
    @observable items: Array<{ id: number; label: string }> = [];
  }
  class BenchPlain extends BenchList {}
  class BenchVirtual extends BenchList {}
  BenchPlain.define('bench-plain');
  BenchVirtual.define('bench-virtual');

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
  const { metrics } = await cdp.send('Performance.getMetrics');
  const map = Object.fromEntries(metrics.map(m => [m.name, m.value]));
  return {
    nodes: map.Nodes,
    jsHeapKiB: Math.round(map.JSHeapUsedSize / 1024),
    layouts: map.LayoutCount,
  };
}

const browser = await chromium.launch({
  args: ['--js-flags=--expose-gc', '--enable-precise-memory-info'],
});

async function runCase(tagName, reuseFlag) {
  const context = await browser.newContext({ viewport: { width: 1024, height: 768 } });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send('Performance.enable');
  await cdp.send('HeapProfiler.enable');

  await page.setContent(pageHtml, { waitUntil: 'load' });
  await page.waitForFunction(() => Boolean(window.__bench));

  const mountMs = await page.evaluate(async ({ tagName, count, reuseFlag }) => {
    window.__bench.setPureFlatReuse(reuseFlag);
    const items = new Array(count);
    for (let i = 0; i < count; i++) items[i] = { id: i, label: `Item ${i}` };

    const t0 = performance.now();
    const el = document.createElement(tagName);
    document.body.appendChild(el);
    await el.$whenRendered();
    const style = document.createElement('style');
    style.textContent = '.vp{height:600px;overflow-y:auto}.row{height:36px;box-sizing:border-box}';
    el.shadowRoot.appendChild(style);
    el.items = items;
    await el.$whenRendered();
    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    return performance.now() - t0;
  }, { tagName, count: ROW_COUNT, reuseFlag });

  const afterMount = await readMetrics(cdp);

  const scrollStats = await page.evaluate(async ({ tagName, frames }) => {
    const el = document.querySelector(tagName);
    const vp = el.shadowRoot.querySelector('.vp');
    const frameIntervals = [];
    const jsDurations = [];

    // Wrap rAF briefly to measure exact main-thread virtualizer JS callback duration.
    const origRaf = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = (cb) => origRaf((ts) => {
      const s = performance.now();
      cb(ts);
      jsDurations.push(performance.now() - s);
    });

    for (let f = 1; f <= frames; f++) {
      const t0 = performance.now();
      vp.scrollTop = f * 180;
      await new Promise(r => origRaf(r));
      frameIntervals.push(performance.now() - t0);
    }
    window.requestAnimationFrame = origRaf;
    return { frameIntervals, jsDurations };
  }, { tagName, frames: SCROLL_FRAMES });

  const afterScroll = await readMetrics(cdp);
  const liveRows = await page.evaluate((t) => document.querySelector(t).shadowRoot.querySelectorAll('.row').length, tagName);

  await context.close();
  return {
    tagName,
    pureFlatReuse: reuseFlag,
    mountMs: Number(mountMs.toFixed(2)),
    liveRows,
    nodesAfterMount: afterMount.nodes,
    nodesAfterScroll: afterScroll.nodes,
    jsHeapAfterMountKiB: afterMount.jsHeapKiB,
    jsHeapAfterScrollKiB: afterScroll.jsHeapKiB,
    virtualizerJsP50Ms: scrollStats.jsDurations.length
      ? Number(percentile(scrollStats.jsDurations, 0.5).toFixed(3))
      : 0,
    virtualizerJsP99Ms: scrollStats.jsDurations.length
      ? Number(percentile(scrollStats.jsDurations, 0.99).toFixed(3))
      : 0,
    scrollFrameP50Ms: Number(percentile(scrollStats.frameIntervals, 0.5).toFixed(2)),
    scrollFrameP99Ms: Number(percentile(scrollStats.frameIntervals, 0.99).toFixed(2)),
  };
}

try {
  const plain = await runCase('bench-plain', false);
  const virtualMountUnmount = await runCase('bench-virtual', false);
  const virtualPureFlatReuse = await runCase('bench-virtual', true);

  console.log(JSON.stringify({
    chromium: browser.version(),
    rowCount: ROW_COUNT,
    scrollFrames: SCROLL_FRAMES,
    results: {
      plain,
      virtualMountUnmount,
      virtualPureFlatReuse,
    },
  }, null, 2));
} finally {
  await browser.close();
}
