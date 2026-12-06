// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

interface DomDownloadPaintSummary {
  expectedCount: number;
  markedCount: number;
  responseEndMs: number;
  firstContentfulPaintMs: number;
  firstComponentMarkMs: number;
  lastComponentMarkMs: number;
  domDownloadPaintMs: number;
  paintAfterDownloadMs: number;
  marks: Record<string, number>;
}

interface CsrBatchSummary {
  count: number;
  startMs: number;
  lastMarkMs: number;
  paintMs: number;
}

test.describe('DOM Download + Paint time bench fixture', () => {
  test('measures SSR DOM Download + Paint time across repeated custom elements', async ({
    page,
  }) => {
    await page.goto('/dom-download-paint-bench/fixture.html');

    await page.waitForFunction(() => {
      const summary = (window as unknown as Record<string, unknown>)
        .__domDownloadPaintSummary as DomDownloadPaintSummary | undefined;
      if (!summary) return false;
      const supportsPaint =
        typeof PerformanceObserver !== 'undefined' &&
        Array.isArray(PerformanceObserver.supportedEntryTypes) &&
        PerformanceObserver.supportedEntryTypes.includes('paint');
      return !supportsPaint || summary.firstContentfulPaintMs > 0;
    });

    const summary = await page.evaluate(
      () =>
        (window as unknown as Record<string, unknown>)
          .__domDownloadPaintSummary as DomDownloadPaintSummary,
    );

    console.log('\n=== WebUI DOM Download + Paint Time Benchmark (SSR) ===');
    console.log(`Repeated components:        ${summary.markedCount}/${summary.expectedCount}`);
    console.log(`DOM download (responseEnd): ${summary.responseEndMs.toFixed(2)}ms`);
    console.log(`First Contentful Paint:     ${summary.firstContentfulPaintMs.toFixed(2)}ms`);
    console.log(`First component mark:       ${summary.firstComponentMarkMs.toFixed(2)}ms`);
    console.log(`Last component mark:        ${summary.lastComponentMarkMs.toFixed(2)}ms`);
    console.log(`DOM Download + Paint time:  ${summary.domDownloadPaintMs.toFixed(2)}ms`);
    console.log(`Paint after download:       ${summary.paintAfterDownloadMs.toFixed(2)}ms`);
    console.log('=======================================================\n');

    // Hardware-independent shape and ordering invariants.
    expect(summary.markedCount).toBe(40);
    expect(summary.expectedCount).toBe(40);
    expect(Object.keys(summary.marks)).toHaveLength(40);
    expect(summary.lastComponentMarkMs).toBeGreaterThanOrEqual(summary.firstComponentMarkMs);
    expect(summary.domDownloadPaintMs).toBeGreaterThan(0);
    expect(summary.domDownloadPaintMs).toBeGreaterThanOrEqual(summary.responseEndMs);
    expect(summary.domDownloadPaintMs).toBeGreaterThanOrEqual(summary.firstContentfulPaintMs);

    // Every repeated component must retain its hidden marker in-DOM (never removed)
    // and have its external stylesheet applied.
    const domCheck = await page.evaluate(() => {
      const feed = document.querySelector('test-paint-feed');
      const cards = Array.from(feed?.shadowRoot?.querySelectorAll('test-paint-card') ?? []);
      let connectedHiddenMarkers = 0;
      let styledCards = 0;
      for (const card of cards) {
        const sr = card.shadowRoot;
        if (!sr) continue;
        const marker = sr.querySelector('perf-paint-mark') as HTMLElement | null;
        if (marker && marker.isConnected && marker.style.display === 'none') {
          connectedHiddenMarkers += 1;
        }
        const heading = sr.querySelector('.card-heading');
        if (heading && getComputedStyle(heading).color === 'rgb(31, 35, 40)') {
          styledCards += 1;
        }
      }
      return {
        cardCount: cards.length,
        connectedHiddenMarkers,
        styledCards,
        perfMarkCount: performance.getEntriesByType('mark').filter(m =>
          m.name.startsWith('dom-download-paint:card-')).length,
      };
    });

    expect(domCheck.cardCount).toBe(40);
    expect(domCheck.connectedHiddenMarkers).toBe(40);
    expect(domCheck.styledCards).toBe(40);
    expect(domCheck.perfMarkCount).toBe(40);

    // Verify SSR hydration element ordinals stayed intact: mutating an existing
    // card updates its hydrated shadow DOM bindings cleanly.
    await page.evaluate(() => {
      const feed = document.querySelector('test-paint-feed');
      const firstCard = feed?.shadowRoot?.querySelector('test-paint-card') as
        | (HTMLElement & { heading?: string; summary?: string })
        | null;
      if (firstCard) {
        firstCard.heading = 'Updated Card 1';
        firstCard.summary = 'Hydrated binding intact';
      }
    });

    await expect(
      page.locator('test-paint-feed').locator('test-paint-card').first().locator('.card-heading'),
    ).toHaveText('Updated Card 1');
    await expect(
      page.locator('test-paint-feed').locator('test-paint-card').first().locator('.card-summary'),
    ).toHaveText('Hydrated binding intact');
  });

  test('measures CSR paint completion when appending repeated custom elements', async ({
    page,
  }) => {
    await page.goto('/dom-download-paint-bench/fixture.html');

    await page.waitForFunction(
      () =>
        (window as unknown as Record<string, unknown>).__domDownloadPaintSummary !=
        null,
    );

    await page.evaluate(() => {
      (window as unknown as { __runCsrPaintBatch: (n: number) => void }).__runCsrPaintBatch(20);
    });

    await page.waitForFunction(
      () =>
        (window as unknown as Record<string, unknown>).__domDownloadPaintCsrBatch !=
        null,
    );

    const csr = await page.evaluate(
      () =>
        (window as unknown as Record<string, unknown>)
          .__domDownloadPaintCsrBatch as CsrBatchSummary,
    );

    console.log('\n=== WebUI DOM Download + Paint Time Benchmark (CSR Batch) ===');
    console.log(`Appended components: ${csr.count}`);
    console.log(`CSR paint duration:  ${csr.paintMs.toFixed(2)}ms`);
    console.log('=============================================================\n');

    expect(csr.count).toBe(20);
    expect(csr.lastMarkMs).toBeGreaterThanOrEqual(csr.startMs);
    expect(csr.paintMs).toBeGreaterThan(0);

    await expect(
      page.locator('test-paint-feed').locator('test-paint-card'),
    ).toHaveCount(60);
    await expect(
      page.locator('test-paint-feed').locator('test-paint-card').last().locator('.card-heading'),
    ).toHaveText('Client Card 20');
  });
});
