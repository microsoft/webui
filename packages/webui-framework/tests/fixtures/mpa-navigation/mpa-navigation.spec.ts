// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { chromium, expect, test } from '@playwright/test';

test.describe('Zero-JS MPA navigation preset & bfcache eligibility', () => {
  test('startRuntime() stays bfcache-eligible on back navigation (pageshow persisted)', async ({
    baseURL,
  }) => {
    // Playwright's headless shell disables bfcache; launch full Chromium
    // (`channel: 'chromium'`) without `--disable-back-forward-cache` so
    // Chromium runs real same-site bfcache restoration for startRuntime().
    const browser = await chromium.launch({
      channel: 'chromium',
      ignoreDefaultArgs: ['--disable-back-forward-cache'],
    });
    const context = await browser.newContext({ baseURL });
    const page = await context.newPage();
    try {
      const cdp = await context.newCDPSession(page).catch(() => null);
      await cdp?.send('Page.enable').catch(() => {});

      let notRestoredReasons: unknown = null;
      cdp?.on('Page.backForwardCacheNotUsed', (event) => {
        notRestoredReasons = event;
      });

      await page.goto('/mpa-navigation/plain/page-a');
      await expect(page.locator('#mpa-page-id')).toHaveText('page-a');
      await expect(page.locator('test-basics')).toBeVisible();

      await page.evaluate(() => {
        const w = window as unknown as Record<string, unknown>;
        w.__bfcachePersisted = [];
        window.addEventListener('pageshow', (event) => {
          (w.__bfcachePersisted as boolean[]).push(event.persisted);
        });
      });

      await Promise.all([
        page.waitForURL('**/mpa-navigation/plain/page-b'),
        page.locator('#mpa-next').click(),
      ]);
      await expect(page.locator('#mpa-page-id')).toHaveText('page-b');

      await page.goBack({ waitUntil: 'commit' });
      await expect(page.locator('#mpa-page-id')).toHaveText('page-a');

      const result = await page.evaluate(() => {
        const w = window as unknown as Record<string, unknown>;
        const nav = performance.getEntriesByType('navigation')[0] as
          | (PerformanceNavigationTiming & { notRestoredReasons?: unknown })
          | undefined;
        return {
          persistedEvents: (w.__bfcachePersisted as boolean[] | undefined) ?? [],
          navType: nav?.type ?? null,
          notRestoredReasons: nav?.notRestoredReasons ?? null,
        };
      });

      console.log('\n=== WebUI startRuntime() bfcache Check ===');
      console.log(`persisted events:     ${JSON.stringify(result.persistedEvents)}`);
      console.log(`navigation type:      ${result.navType}`);
      console.log(`notRestoredReasons:   ${JSON.stringify(result.notRestoredReasons)}`);
      console.log(`CDP bfcache event:    ${JSON.stringify(notRestoredReasons)}`);
      console.log('==========================================\n');

      expect(
        result.persistedEvents.includes(true),
        `Expected pageshow event.persisted === true; CDP reasons: ${JSON.stringify(notRestoredReasons)}`,
      ).toBe(true);
    } finally {
      await browser.close();
    }
  });

  test('measures Plain MPA vs Speculation Rules MPA navigation timing', async ({ page }) => {
    const measureNav = async (mode: 'plain' | 'speculation') => {
      await page.goto(`/mpa-navigation/${mode}/page-a`);
      await expect(page.locator('#mpa-page-id')).toHaveText('page-a');

      const link = page.locator('#mpa-next');
      await link.hover();
      await page.waitForTimeout(350);

      const started = performance.now();
      await Promise.all([
        page.waitForURL(`**/mpa-navigation/${mode}/page-b`),
        link.click(),
      ]);
      await expect(page.locator('#mpa-page-id')).toHaveText('page-b');
      const clickToVisibleMs = performance.now() - started;

      const timing = await page.evaluate(() => {
        const nav = performance.getEntriesByType('navigation')[0] as
          | (PerformanceNavigationTiming & { activationStart?: number })
          | undefined;
        const paint = performance.getEntriesByType('paint');
        const fcp = paint.find((e) => e.name === 'first-contentful-paint')?.startTime ?? 0;
        const activationStart = nav?.activationStart ?? 0;
        const hasSpeculationScript = !!document.querySelector('script[type="speculationrules"]');
        const speculationText =
          document.querySelector('script[type="speculationrules"]')?.textContent ?? '';
        const hasViewTransition = Array.from(document.querySelectorAll('style')).some((s) =>
          s.textContent?.includes('@view-transition'),
        );
        return {
          activationStart,
          responseEndMs: nav ? Math.max(0, nav.responseEnd - activationStart) : 0,
          fcpFromActivationMs: Math.max(0, fcp - activationStart),
          hasSpeculationScript,
          speculationText,
          hasViewTransition,
        };
      });

      return { mode, clickToVisibleMs, ...timing };
    };

    const plain = await measureNav('plain');
    const speculated = await measureNav('speculation');

    console.log('\n=== WebUI MPA Navigation Timing (100ms server SSR delay on Page B) ===');
    console.log(
      `Plain MPA:             click->visible=${plain.clickToVisibleMs.toFixed(2)}ms | responseEnd=${plain.responseEndMs.toFixed(2)}ms | activationStart=${plain.activationStart.toFixed(2)}ms`,
    );
    console.log(
      `Speculation Rules MPA: click->visible=${speculated.clickToVisibleMs.toFixed(2)}ms | responseEnd=${speculated.responseEndMs.toFixed(2)}ms | activationStart=${speculated.activationStart.toFixed(2)}ms`,
    );
    console.log('======================================================================\n');

    expect(plain.hasSpeculationScript).toBe(false);
    expect(speculated.hasSpeculationScript).toBe(true);
    expect(speculated.hasViewTransition).toBe(true);
    const rules = JSON.parse(speculated.speculationText);
    expect(rules.prerender?.[0]?.eagerness).toBe('moderate');
    expect(rules.prerender?.[0]?.where?.and?.[0]?.href_matches).toContain(
      '/mpa-navigation/speculation/*',
    );
    // Keep wall-clock timing comparisons as logged telemetry only (CI hardware
    // and headless shells can skip prerender activation); assert deterministic
    // non-negative timing invariants instead.
    expect(Number.isFinite(plain.clickToVisibleMs) && plain.clickToVisibleMs > 0).toBe(true);
    expect(Number.isFinite(speculated.clickToVisibleMs) && speculated.clickToVisibleMs > 0).toBe(
      true,
    );
    expect(speculated.activationStart).toBeGreaterThanOrEqual(0);
  });
});
