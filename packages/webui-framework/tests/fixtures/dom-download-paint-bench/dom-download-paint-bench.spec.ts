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
  id: 'shadow-link' | 'shadow-style' | 'light-link' | 'light-link-scoped' | 'light-style';
  dom: 'shadow' | 'light';
  css: 'link' | 'style';
  scoped?: boolean;
  label: string;
}

const MATRIX: readonly PaintBenchCase[] = [
  { id: 'shadow-link', dom: 'shadow', css: 'link', label: 'Shadow DOM + link stylesheet' },
  { id: 'shadow-style', dom: 'shadow', css: 'style', label: 'Shadow DOM + inline style' },
  { id: 'light-link', dom: 'light', css: 'link', label: 'Light DOM + link stylesheet' },
  { id: 'light-link-scoped', dom: 'light', css: 'link', scoped: true, label: 'Light DOM + @scope link stylesheet' },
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
          const cdp = await page.context().newCDPSession(page).catch(() => null);
          await cdp?.send('Performance.enable').catch(() => {});
          const response = await page.goto(fixtureUrl);
          expect(response).not.toBeNull();
          const rawHtml = await response!.text();
          // Inspect only the rendered DOM markup before the embedded JSON template payload.
          const dataScriptMarker = '<script type="application/json" id="webui-data">';
          const [htmlBeforeDataScript, dataScriptTail] = rawHtml.split(dataScriptMarker);
          const webuiDataJson = dataScriptTail ? dataScriptTail.split('</script>')[0] : '';
          const rawHtmlBytes = Buffer.byteLength(rawHtml, 'utf8');
          const webuiDataBytes = Buffer.byteLength(webuiDataJson, 'utf8');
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

          const cdpMetrics = cdp
            ? await cdp.send('Performance.getMetrics').then(
                ({ metrics }) => Object.fromEntries(metrics.map(m => [m.name, m.value])),
                () => null,
              )
            : null;
          const recalcMs = cdpMetrics?.RecalcStyleDuration !== undefined
            ? (cdpMetrics.RecalcStyleDuration * 1000).toFixed(2)
            : 'n/a';
          const heapMb = cdpMetrics?.JSHeapUsedSize !== undefined
            ? (cdpMetrics.JSHeapUsedSize / (1024 * 1024)).toFixed(2)
            : 'n/a';

          console.log(`\n=== WebUI DOM Download + Paint Time (${renderMode.label}: ${variant.label}) ===`);
          console.log(`Repeated components:        ${summary.markedCount}/${summary.expectedCount}`);
          console.log(`HTML payload:               ${rawHtmlBytes} B (#webui-data: ${webuiDataBytes} B)`);
          console.log(`DOM download (responseEnd): ${summary.responseEndMs.toFixed(2)}ms`);
          console.log(`First Contentful Paint:     ${summary.firstContentfulPaintMs.toFixed(2)}ms`);
          console.log(`First component mark:       ${summary.firstComponentMarkMs.toFixed(2)}ms`);
          console.log(`Last component mark:        ${summary.lastComponentMarkMs.toFixed(2)}ms`);
          console.log(`DOM Download + Paint time:  ${summary.domDownloadPaintMs.toFixed(2)}ms`);
          console.log(`Paint after download:       ${summary.paintAfterDownloadMs.toFixed(2)}ms`);
          console.log(`RecalcStyleDuration:        ${recalcMs}ms | JSHeapUsedSize: ${heapMb} MiB`);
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
            if (variant.scoped) {
              const cssText = await page.evaluate(async () => {
                const links = Array.from(document.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]'));
                const bodies = await Promise.all(links.map(l => fetch(l.href).then(r => r.text())));
                return bodies.join('\n');
              });
              expect(cssText).toContain('@scope (test-paint-card)');
            }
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

          // In SSR inline-style mode, rendered component CSS must not be duplicated
          // into #webui-data, and a freshly mounted client element must still resolve
          // its styles from the recovered catalog.
          if (renderMode.mode === 'ssr' && variant.css === 'style') {
            expect(webuiDataJson.length).toBeGreaterThan(0);
            const webuiData = JSON.parse(webuiDataJson) as {
              componentStyles?: {
                resources?: Record<string, { kind: string; css: string | null }>;
              };
            };
            const resources = webuiData.componentStyles?.resources ?? {};
            expect(resources['test-paint-card']).toEqual({ kind: 'style', css: null });
            for (const resource of Object.values(resources)) {
              expect(resource).toEqual({ kind: 'style', css: null });
            }
            expect(htmlBeforeDataScript).not.toContain('data-ws-style');
            expect(htmlBeforeDataScript).toContain(
              'data-webui-resource="test-paint-card" data-webui-strategy="style"',
            );

            const remountCheck = await page.evaluate(async (expectedDom) => {
              const host = document.createElement('test-paint-card') as HTMLElement & {
                cardId?: string;
                heading?: string;
                summary?: string;
                whenRendered?: () => Promise<void>;
              };
              host.cardId = 'remount-card';
              host.heading = 'Remounted Card';
              host.summary = 'Recovered from inline style';
              document.body.appendChild(host);
              if (typeof host.whenRendered === 'function') {
                await host.whenRendered();
              }
              const root: ParentNode | null = expectedDom === 'shadow' ? host.shadowRoot : host;
              const heading = root?.querySelector('.card-heading') ?? null;
              const color = heading ? getComputedStyle(heading).color : '';
              host.remove();
              return { color };
            }, variant.dom);

            expect(remountCheck.color).toBe('rgb(31, 35, 40)');
          }
        });
      }
    });
  }
});
