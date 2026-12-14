// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { test, expect, type Page } from '@playwright/test';
import { brotliCompressSync, gzipSync } from 'node:zlib';

interface JsTransfer {
  path: string;
  rawBytes: number;
  gzipBytes: number;
  brotliBytes: number;
}

function trackJsResponses(page: Page): JsTransfer[] {
  const transfers: JsTransfer[] = [];
  page.on('response', async (res) => {
    const url = new URL(res.url());
    if (!url.pathname.endsWith('.js')) return;
    try {
      const buf = await res.body();
      transfers.push({
        path: url.pathname,
        rawBytes: buf.byteLength,
        gzipBytes: gzipSync(buf).byteLength,
        brotliBytes: brotliCompressSync(buf).byteLength,
      });
    } catch {
      // Ignore aborted responses during teardown.
    }
  });
  return transfers;
}

async function installObserverProbe(
  page: Page,
  disableNativeDpu: boolean,
  firstSel: string,
  lastSel: string,
): Promise<void> {
  await page.addInitScript(({ forceFallback, first, last }: { forceFallback: boolean; first: string; last: string }) => {
    if (forceFallback && typeof HTMLTemplateElement !== 'undefined') {
      try {
        delete (HTMLTemplateElement.prototype as unknown as { htmlFor?: unknown }).htmlFor;
      } catch {
        Object.defineProperty(HTMLTemplateElement.prototype, 'htmlFor', {
          configurable: true,
          value: undefined,
        });
      }
    }

    const stats = {
      observerInstances: 0,
      callbackCount: 0,
      recordsDelivered: 0,
      callbackTimeMs: 0,
      jsPatchAdoptions: 0,
      firstPatchMs: -1,
      lastPatchMs: -1,
    };
    (window as unknown as { __dpuProbe: typeof stats }).__dpuProbe = stats;

    const nativeAdoptNode = Document.prototype.adoptNode;
    Document.prototype.adoptNode = function <T extends Node>(node: T): T {
      stats.jsPatchAdoptions += 1;
      return nativeAdoptNode.call(this, node) as T;
    };

    const NativeMO = window.MutationObserver;
    window.MutationObserver = class ProbedMutationObserver extends NativeMO {
      constructor(cb: MutationCallback) {
        stats.observerInstances += 1;
        super((records, observer) => {
          const t0 = performance.now();
          stats.callbackCount += 1;
          stats.recordsDelivered += records.length;
          try {
            cb(records, observer);
          } finally {
            stats.callbackTimeMs += performance.now() - t0;
          }
        });
      }
    } as typeof MutationObserver;

    const tick = (): void => {
      const now = performance.now();
      if (stats.firstPatchMs < 0 && document.querySelector(first)) {
        stats.firstPatchMs = now;
      }
      if (stats.lastPatchMs < 0 && document.querySelector(last)) {
        stats.lastPatchMs = now;
        return;
      }
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }, { forceFallback: disableNativeDpu, first: firstSel, last: lastSel });
}

async function countLeftoverScaffolding(page: Page): Promise<{
  templates: number;
  sentinels: number;
  boundaryScripts: number;
  piComments: number;
}> {
  return page.evaluate(() => {
    const templates = document.querySelectorAll('template[for^="wb"]').length;
    const sentinels = document.querySelectorAll('webui-hydrate').length;
    const boundaryScripts = document.querySelectorAll('script[data-webui-boundary]').length;
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_COMMENT);
    let piComments = 0;
    let node: Node | null;
    while ((node = walker.nextNode())) {
      const data = (node as Comment).data;
      if (data.startsWith('?start') || data.startsWith('?end') || data.startsWith('?marker')) {
        piComments++;
      }
    }
    return { templates, sentinels, boundaryScripts, piComments };
  });
}

test('interactive hybrid out-of-order streaming hydrates fast slots before slow slots arrive', async ({ page, request, browserName }) => {
  const errors: string[] = [];
  page.on('console', (msg) => { if (msg.type() === 'error') errors.push(msg.text()); });
  page.on('pageerror', (err) => errors.push(err.message));
  const js = trackJsResponses(page);
  const gateId = `interactive-${browserName}-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  try {
    await page.goto(`/?pace=test&gate=${encodeURIComponent(gateId)}`, { waitUntil: 'commit' });

    // Slot 3 (fastest) must appear and become interactive WHILE Slot 0 is deterministically held on its fallback.
    await expect(page.getByTestId('metric-card-3')).toBeVisible({ timeout: 5_000 });
    await expect(page.getByTestId('fallback-0')).toBeVisible();
    await page.waitForFunction(
      () => !!customElements.get('metric-card') && performance.getEntriesByName('webui:boundary:3').length === 1,
    );
    await expect(page.getByTestId('fallback-0')).toBeVisible();

    await page.getByTestId('ack-btn-3').click();
    await expect(page.getByTestId('ack-btn-3')).toHaveText('Acknowledge (1)');
  } finally {
    await request.post(`/release?id=${encodeURIComponent(gateId)}`).catch(() => {});
  }
  await page.waitForFunction(() => performance.getEntriesByName('webui:streaming:terminal').length === 1);
  expect(errors).toEqual([]);
  await expect(page.getByTestId('fallback-0')).toHaveCount(0);
  await expect(page.getByTestId('fallback-1')).toHaveCount(0);
  await expect(page.getByTestId('fallback-2')).toHaveCount(0);
  await expect(page.getByTestId('fallback-3')).toHaveCount(0);

  await expect(page.getByTestId('scriptless-panel-2')).toBeVisible();
  await expect(page.getByTestId('metric-0')).toHaveText('$142,890');
  await expect(page.getByTestId('badge-0')).toHaveText('LIVE PUSH');
  await expect(page.getByTestId('ack-btn-3')).toHaveText('Acknowledge (1)');

  // Clicking the newly arrived Slot 0 works too.
  await page.getByTestId('ack-btn-0').click();
  await expect(page.getByTestId('ack-btn-0')).toHaveText('Acknowledge (1)');

  // Final DOM order stays [0, 1, 2, 3] even though arrival was [3, 2, 1, 0].
  const slotOrder = await page.locator('[data-testid="dashboard-grid"] > [data-slot]').evaluateAll(
    (els) => els.map((el) => el.getAttribute('data-slot')),
  );
  expect(slotOrder).toEqual(['0', '1', '2', '3']);
  expect(await countLeftoverScaffolding(page)).toEqual({
    templates: 0,
    sentinels: 0,
    boundaryScripts: 0,
    piComments: 0,
  });

  // Verify JS bundle separation: Chromium fetches 0 B of DPU fallback; Firefox fetches the lazy fallback chunk.
  const nativeDpu = await page.evaluate(() => 'htmlFor' in HTMLTemplateElement.prototype);
  const fallbackFiles = js.filter((f) => f.path.includes('dpu-fallback'));
  const totalGzip = js.reduce((sum, f) => sum + f.gzipBytes, 0);
  console.log('[DPU-PROOF:interactive]', JSON.stringify({
    browser: browserName,
    nativeDpu,
    jsFiles: js.map((f) => `${f.path} (${f.gzipBytes} B gz / ${f.brotliBytes} B br)`),
    dpuFallbackCount: fallbackFiles.length,
    dpuFallbackBrotli: fallbackFiles.reduce((s, f) => s + f.brotliBytes, 0),
    totalJsGzip: totalGzip,
  }));

  if (nativeDpu) {
    expect(fallbackFiles).toHaveLength(0);
  } else {
    expect(fallbackFiles.length).toBeGreaterThanOrEqual(1);
    expect(fallbackFiles.reduce((s, f) => s + f.brotliBytes, 0)).toBeLessThanOrEqual(1_800);
  }
});

test('zero-JS pure-HTML out-of-order streaming downloads 0 B JS on Chromium and ~1.5 KB brotli on Firefox', async ({ page, request, browserName }) => {
  const js = trackJsResponses(page);
  const gateId = `pure-${browserName}-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  try {
    await page.goto(`/pure-html?pace=test&gate=${encodeURIComponent(gateId)}`, { waitUntil: 'commit' });

    // Fast slot 3 arrives while slow slot 0 is deterministically held on its fallback.
    await expect(page.getByTestId('pure-card-3')).toBeVisible({ timeout: 5_000 });
    await expect(page.getByTestId('pure-fallback-0')).toBeVisible();
  } finally {
    await request.post(`/release?id=${encodeURIComponent(gateId)}`).catch(() => {});
  }
  await expect(page.getByTestId('pure-card-0')).toBeVisible({ timeout: 5_000 });
  await expect(page.getByTestId('pure-card-1')).toBeVisible();
  await expect(page.getByTestId('pure-card-2')).toBeVisible();
  await expect(page.getByTestId('pure-fallback-0')).toHaveCount(0);

  const slotOrder = await page.locator('[data-testid="pure-grid"] > [data-slot]').evaluateAll(
    (els) => els.map((el) => el.getAttribute('data-slot')),
  );
  expect(slotOrder).toEqual(['0', '1', '2', '3']);
  const pureScaffold = await countLeftoverScaffolding(page);
  expect(pureScaffold.templates).toBe(0);
  expect(pureScaffold.piComments).toBe(0);
  // All 4 boundaries emitted pure scriptless <template for>; at most 1 inert terminal record remains.
  expect(pureScaffold.boundaryScripts).toBeLessThanOrEqual(1);
  expect(pureScaffold.sentinels).toBeLessThanOrEqual(1);

  const nativeDpu = await page.evaluate(() => 'htmlFor' in HTMLTemplateElement.prototype);
  const totalRaw = js.reduce((s, f) => s + f.rawBytes, 0);
  const totalGzip = js.reduce((s, f) => s + f.gzipBytes, 0);
  const totalBrotli = js.reduce((s, f) => s + f.brotliBytes, 0);
  console.log('[DPU-PROOF:pure-html]', JSON.stringify({
    browser: browserName,
    nativeDpu,
    jsRequests: js.length,
    totalRaw,
    totalGzip,
    totalBrotli,
  }));

  if (nativeDpu) {
    expect(js).toHaveLength(0);
    expect(totalRaw).toBe(0);
  } else {
    expect(js).toHaveLength(1);
    expect(js[0].path).toContain('dpu-fallback');
    expect(totalBrotli).toBeLessThanOrEqual(1_800);
  }
});

test('multi-boundary reverse-order benchmark proves native DPU zero-JS / zero-observer advantage over JS fallback', async ({ browser, browserName }) => {
  async function runBench(
    label: string,
    mode: 'pure' | 'interactive',
    count: 48 | 120,
    pace: 'streamed' | 'burst',
    disableNativeDpu: boolean,
  ) {
    const context = await browser.newContext({ baseURL: 'http://127.0.0.1:3024' });
    const page = await context.newPage();
    const firstSelector = mode === 'interactive'
      ? `[data-testid="metric-card-${count - 1}"]`
      : `[data-testid="bench-card-${count - 1}"]`;
    const lastSelector = mode === 'interactive'
      ? '[data-testid="metric-card-0"]'
      : '[data-testid="bench-card-0"]';

    await installObserverProbe(page, disableNativeDpu, firstSelector, lastSelector);
    const js = trackJsResponses(page);

    const navStart = Date.now();
    await page.goto(`/bench?n=${count}&mode=${mode}&pace=${pace}`, { waitUntil: 'load' });
    // Wait without injecting a Playwright MutationObserver: poll in Node via evaluate until settled.
    for (let attempt = 0; attempt < 200; attempt++) {
      const done = await page.evaluate(({ sel, interactive }) =>
        !!document.querySelector(sel) &&
        (!interactive || performance.getEntriesByName('webui:streaming:terminal').length === 1),
      { sel: lastSelector, interactive: mode === 'interactive' });
      if (done) break;
      await page.waitForTimeout(10);
    }
    const wallMs = Date.now() - navStart;

    const result = await page.evaluate((expectedCount: number) => {
      const slots = [...document.querySelectorAll('[data-testid="bench-grid"] > [data-slot]')].map(
        (el) => Number(el.getAttribute('data-slot')),
      );
      const orderOk = slots.length === expectedCount && slots.every((v, idx) => v === idx);
      const probe = (window as unknown as {
        __dpuProbe: {
          observerInstances: number;
          callbackCount: number;
          recordsDelivered: number;
          callbackTimeMs: number;
          jsPatchAdoptions: number;
          firstPatchMs: number;
          lastPatchMs: number;
        };
      }).__dpuProbe;
      if (probe.lastPatchMs < 0) probe.lastPatchMs = performance.now();
      return {
        nativeDpu: 'htmlFor' in HTMLTemplateElement.prototype,
        orderOk,
        remainingFallbacks: document.querySelectorAll('.skel').length,
        probe,
      };
    }, count);

    const scaffold = await countLeftoverScaffolding(page);
    expect(result.orderOk).toBe(true);
    expect(result.remainingFallbacks).toBe(0);
    expect(scaffold.templates).toBe(0);
    expect(scaffold.piComments).toBe(0);
    if (mode === 'interactive') {
      expect(scaffold.boundaryScripts).toBe(0);
      expect(scaffold.sentinels).toBe(0);
    } else {
      expect(scaffold.boundaryScripts).toBeLessThanOrEqual(1);
      expect(scaffold.sentinels).toBeLessThanOrEqual(1);
    }

    const fallbackJs = js.filter((f) => f.path.includes('dpu-fallback'));
    const metrics = {
      label,
      browser: browserName,
      mode,
      count,
      pace,
      nativeDpu: result.nativeDpu,
      jsRequests: js.length,
      jsRawBytes: js.reduce((s, f) => s + f.rawBytes, 0),
      jsGzipBytes: js.reduce((s, f) => s + f.gzipBytes, 0),
      jsBrotliBytes: js.reduce((s, f) => s + f.brotliBytes, 0),
      dpuFallbackBrotli: fallbackJs.reduce((s, f) => s + f.brotliBytes, 0),
      observerInstances: result.probe.observerInstances,
      observerCallbacks: result.probe.callbackCount,
      observerTimeMs: Number(result.probe.callbackTimeMs.toFixed(2)),
      jsPatchAdoptions: result.probe.jsPatchAdoptions,
      firstPatchMs: Number(result.probe.firstPatchMs.toFixed(1)),
      lastPatchMs: Number(result.probe.lastPatchMs.toFixed(1)),
      wallMs,
    };
    console.log(`[DPU-PROOF:bench-${count}]`, JSON.stringify(metrics));

    await context.close();
    return metrics;
  }

  // 1) Pure-HTML 48-slot streamed reverse-order proof
  const pure48 = await runBench(`${browserName}`, 'pure', 48, 'streamed', false);
  if (pure48.nativeDpu) {
    expect(pure48.jsRequests).toBe(0);
    expect(pure48.jsRawBytes).toBe(0);
    expect(pure48.jsPatchAdoptions).toBe(0);
    expect(pure48.observerInstances).toBe(0);
    expect(pure48.observerCallbacks).toBe(0);
    expect(pure48.observerTimeMs).toBe(0);
  } else {
    expect(pure48.jsRequests).toBe(1);
    expect(pure48.jsPatchAdoptions).toBe(48);
    expect(pure48.observerInstances).toBeGreaterThanOrEqual(1);
    // O(1) observer budget: body observer (+ at most one reused tail observer).
    expect(pure48.observerInstances).toBeLessThanOrEqual(2);
  }

  // 2) Pure-HTML 120-slot wire-speed burst measuring pure client patching overhead
  const pure120 = await runBench(`${browserName}`, 'pure', 120, 'burst', false);
  if (pure120.nativeDpu) {
    expect(pure120.jsRequests).toBe(0);
    expect(pure120.jsPatchAdoptions).toBe(0);
    expect(pure120.observerInstances).toBe(0);
    expect(pure120.observerTimeMs).toBe(0);
  } else {
    expect(pure120.jsRequests).toBe(1);
    expect(pure120.jsPatchAdoptions).toBe(120);
    expect(pure120.observerInstances).toBeGreaterThanOrEqual(1);
    expect(pure120.observerInstances).toBeLessThanOrEqual(2);
  }

  // 3) Interactive 48-slot reverse-order proof (pure-ESM bare startStreaming() + metric-card)
  const interactive48 = await runBench(`${browserName}`, 'interactive', 48, 'streamed', false);
  if (interactive48.nativeDpu) {
    expect(interactive48.dpuFallbackBrotli).toBe(0);
    expect(interactive48.jsPatchAdoptions).toBe(0);
    expect(interactive48.observerInstances).toBe(0);
    expect(interactive48.observerCallbacks).toBe(0);
    expect(interactive48.observerTimeMs).toBe(0);
  } else {
    expect(interactive48.dpuFallbackBrotli).toBeGreaterThan(0);
    expect(interactive48.jsPatchAdoptions).toBe(48);
    expect(interactive48.observerInstances).toBeGreaterThanOrEqual(1);
    // O(1) observer budget: watcher + body observer (+ at most one reused tail observer).
    expect(interactive48.observerInstances).toBeLessThanOrEqual(3);
  }
});
