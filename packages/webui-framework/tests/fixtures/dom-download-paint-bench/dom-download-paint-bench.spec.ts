// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

interface DomDownloadPaintSummary {
  mode: 'ssr' | 'csr';
  ssrInitialElementCount: number;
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

interface PaintBenchCase {
  id: 'shadow-link' | 'shadow-style' | 'light-link' | 'light-style';
  dom: 'shadow' | 'light';
  css: 'link' | 'style';
  label: string;
}

const MATRIX: readonly PaintBenchCase[] = [
  { id: 'shadow-link', dom: 'shadow', css: 'link', label: 'Shadow DOM + link stylesheet' },
  { id: 'shadow-style', dom: 'shadow', css: 'style', label: 'Shadow DOM + inline style' },
  { id: 'light-link', dom: 'light', css: 'link', label: 'Light DOM + link stylesheet' },
  { id: 'light-style', dom: 'light', css: 'style', label: 'Light DOM + inline style' },
];

const RENDER_MODES = [
  { mode: 'ssr' as const, file: 'fixture.html', label: 'SSR' },
  { mode: 'csr' as const, file: 'csr.html', label: 'CSR' },
] as const;

test.describe('DOM Download + Paint time bench fixture', () => {
  for (const variant of MATRIX) {
    test.describe(variant.label, () => {
      for (const renderMode of RENDER_MODES) {
        const fixtureUrl = `/dom-download-paint-bench/${variant.id}/${renderMode.file}`;

        test(`measures ${renderMode.label} DOM Download + Paint time across repeated custom elements`, async ({
          page,
        }) => {
          const response = await page.goto(fixtureUrl);
          expect(response).not.toBeNull();
          const rawHtml = await response!.text();
          // Inspect only the rendered DOM markup before the embedded JSON template payload.
          const htmlBeforeDataScript = rawHtml.split('<script type="application/json" id="webui-data">')[0];
          if (renderMode.mode === 'csr') {
            // Pure CSR: server HTML must contain no pre-rendered feed or card elements.
            expect(htmlBeforeDataScript).not.toContain('<test-paint-feed');
            expect(htmlBeforeDataScript).not.toContain('<test-paint-card');
          } else {
            expect(htmlBeforeDataScript).toContain('<test-paint-feed');
            expect(htmlBeforeDataScript).toContain('<test-paint-card');
          }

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

          console.log(`\n=== WebUI DOM Download + Paint Time (${renderMode.label}: ${variant.label}) ===`);
          console.log(`Repeated components:        ${summary.markedCount}/${summary.expectedCount}`);
          console.log(`DOM download (responseEnd): ${summary.responseEndMs.toFixed(2)}ms`);
          console.log(`First Contentful Paint:     ${summary.firstContentfulPaintMs.toFixed(2)}ms`);
          console.log(`First component mark:       ${summary.firstComponentMarkMs.toFixed(2)}ms`);
          console.log(`Last component mark:        ${summary.lastComponentMarkMs.toFixed(2)}ms`);
          console.log(`DOM Download + Paint time:  ${summary.domDownloadPaintMs.toFixed(2)}ms`);
          console.log(`Paint after download:       ${summary.paintAfterDownloadMs.toFixed(2)}ms`);
          console.log('================================================================\n');

          // Hardware-independent shape and ordering invariants.
          expect(summary.mode).toBe(renderMode.mode);
          if (renderMode.mode === 'csr') {
            expect(summary.ssrInitialElementCount).toBe(0);
          } else {
            expect(summary.ssrInitialElementCount).toBeGreaterThan(0);
          }
          expect(summary.markedCount).toBe(40);
          expect(summary.expectedCount).toBe(40);
          expect(Object.keys(summary.marks)).toHaveLength(40);
          expect(summary.lastComponentMarkMs).toBeGreaterThanOrEqual(summary.firstComponentMarkMs);
          expect(summary.domDownloadPaintMs).toBeGreaterThan(0);
          expect(summary.domDownloadPaintMs).toBeGreaterThanOrEqual(summary.responseEndMs);
          expect(summary.domDownloadPaintMs).toBeGreaterThanOrEqual(summary.firstContentfulPaintMs);

          // Verify DOM mode, CSS application, and that every repeated component retains
          // its hidden marker in-DOM (never removed).
          const domCheck = await page.evaluate((expectedDom) => {
            const feed = document.querySelector('test-paint-feed');
            const feedRoot: ParentNode | null = expectedDom === 'shadow' ? (feed?.shadowRoot ?? null) : feed;
            const cards = Array.from(feedRoot?.querySelectorAll('test-paint-card') ?? []);
            let matchingDomMode = 0;
            let connectedHiddenMarkers = 0;
            let styledCards = 0;
            for (const card of cards) {
              const hasShadow = card.shadowRoot !== null;
              if ((expectedDom === 'shadow') === hasShadow) {
                matchingDomMode += 1;
              }
              const cardRoot: ParentNode | null = expectedDom === 'shadow' ? card.shadowRoot : card;
              if (!cardRoot) continue;
              const marker = cardRoot.querySelector('perf-paint-mark') as HTMLElement | null;
              if (marker && marker.isConnected && marker.style.display === 'none') {
                connectedHiddenMarkers += 1;
              }
              const heading = cardRoot.querySelector('.card-heading');
              if (heading && getComputedStyle(heading).color === 'rgb(31, 35, 40)') {
                styledCards += 1;
              }
            }
            const headLinks = document.head.querySelectorAll('link[rel="stylesheet"]').length;
            const headStyles = document.head.querySelectorAll('style').length;
            const firstCardRoot = cards[0]?.shadowRoot ?? null;
            const shadowLinks = firstCardRoot?.querySelectorAll('link[rel="stylesheet"]').length ?? 0;
            const shadowStyles = firstCardRoot?.querySelectorAll('style').length ?? 0;
            const shadowAdopted = firstCardRoot?.adoptedStyleSheets?.length ?? 0;
            return {
              cardCount: cards.length,
              matchingDomMode,
              connectedHiddenMarkers,
              styledCards,
              headLinks,
              headStyles,
              shadowLinks,
              shadowStyles,
              shadowAdopted,
              perfMarkCount: performance.getEntriesByType('mark').filter(m =>
                m.name.startsWith('dom-download-paint:card-')).length,
            };
          }, variant.dom);

          expect(domCheck.cardCount).toBe(40);
          expect(domCheck.matchingDomMode).toBe(40);
          expect(domCheck.connectedHiddenMarkers).toBe(40);
          expect(domCheck.styledCards).toBe(40);
          expect(domCheck.perfMarkCount).toBe(40);
          if (variant.dom === 'light' && variant.css === 'link') {
            expect(domCheck.headLinks).toBeGreaterThan(0);
          } else if (variant.dom === 'light' && variant.css === 'style') {
            expect(domCheck.headStyles).toBeGreaterThan(0);
          } else if (variant.dom === 'shadow' && variant.css === 'link') {
            expect(domCheck.shadowLinks + domCheck.shadowAdopted).toBeGreaterThan(0);
          } else {
            expect(domCheck.shadowStyles + domCheck.shadowAdopted).toBeGreaterThan(0);
          }

          // Verify reactive bindings work cleanly after SSR hydration or CSR mount.
          await page.evaluate((expectedDom) => {
            const feed = document.querySelector('test-paint-feed');
            const feedRoot: ParentNode | null = expectedDom === 'shadow' ? (feed?.shadowRoot ?? null) : feed;
            const firstCard = feedRoot?.querySelector('test-paint-card') as
              | (HTMLElement & { heading?: string; summary?: string })
              | null;
            if (firstCard) {
              firstCard.heading = 'Updated Card 1';
              firstCard.summary = 'Binding intact';
            }
          }, variant.dom);

          await expect(
            page.locator('test-paint-feed').locator('test-paint-card').first().locator('.card-heading'),
          ).toHaveText('Updated Card 1');
          await expect(
            page.locator('test-paint-feed').locator('test-paint-card').first().locator('.card-summary'),
          ).toHaveText('Binding intact');
        });
      }
    });
  }
});
