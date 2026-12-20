// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type CDPSession, type Page } from '@playwright/test';

test.use({
  launchOptions: {
    args: ['--js-flags=--expose-gc'],
  },
});

async function collectGarbage(page: Page, cdp: CDPSession): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>(resolve => {
        setTimeout(() => {
          requestAnimationFrame(() => {
            (window as unknown as { gc?: () => void }).gc?.();
            resolve();
          });
        }, 0);
      }),
  );
  await cdp.send('HeapProfiler.collectGarbage');
  await page.evaluate(() => (window as unknown as { gc?: () => void }).gc?.());
}

test.describe('Router WeakRef & CDP memory-leak gate', () => {
  test('repeated soft navigations retain zero detached route views and bounded listeners', async ({ page }) => {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Performance.enable');

    await page.goto('/alpha');
    await page.waitForFunction(() => {
      const shell = document.querySelector('route-shell')?.shadowRoot;
      const router = (window as unknown as { __testRouter?: { activeComponent?: string } }).__testRouter;
      return Boolean(shell?.querySelector('page-alpha')) && router?.activeComponent === 'page-alpha';
    });

    // Warm up routes once so template/module caches settle before measuring.
    for (const [href, tag] of [['/beta', 'page-beta'], ['/alpha', 'page-alpha']] as const) {
      await page.click(`a[href="${href}"]`);
      await page.waitForURL(`**${href}`);
      await page.waitForFunction(
        expectedTag => Boolean(document.querySelector('route-shell')?.shadowRoot?.querySelector(expectedTag)),
        tag,
      );
    }
    await collectGarbage(page, cdp);
    const { metrics: beforeMetrics } = await cdp.send('Performance.getMetrics');
    const before = Object.fromEntries(beforeMetrics.map(m => [m.name, m.value]));

    // Track WeakRefs to detached route elements across 24 soft navigations (and stamp a
    // window sentinel to prove zero full-document reload fallbacks occurred).
    await page.evaluate(() => {
      const w = window as unknown as { __routerLeakRefs?: WeakRef<Element>[]; __softNavSentinel?: string };
      w.__routerLeakRefs = [];
      w.__softNavSentinel = 'alive';
    });

    for (let round = 0; round < 12; round++) {
      await page.evaluate(() => {
        const w = window as unknown as { __routerLeakRefs?: WeakRef<Element>[] };
        const el = document.querySelector('route-shell')?.shadowRoot?.querySelector('page-alpha');
        if (el) w.__routerLeakRefs?.push(new WeakRef(el));
      });
      await page.click('a[href="/beta"]');
      await page.waitForURL('**/beta');
      await page.waitForFunction(() =>
        Boolean(document.querySelector('route-shell')?.shadowRoot?.querySelector('page-beta')),
      );

      await page.evaluate(() => {
        const w = window as unknown as { __routerLeakRefs?: WeakRef<Element>[] };
        const el = document.querySelector('route-shell')?.shadowRoot?.querySelector('page-beta');
        if (el) w.__routerLeakRefs?.push(new WeakRef(el));
      });
      await page.click('a[href="/alpha"]');
      await page.waitForURL('**/alpha');
      await page.waitForFunction(() =>
        Boolean(document.querySelector('route-shell')?.shadowRoot?.querySelector('page-alpha')),
      );
    }

    const tracked = await page.evaluate(() => {
      const w = window as unknown as { __routerLeakRefs?: WeakRef<Element>[]; __softNavSentinel?: string };
      return { count: w.__routerLeakRefs?.length ?? 0, sentinel: w.__softNavSentinel };
    });
    expect(tracked.sentinel, 'expected soft navigations without full-page reload fallback').toBe('alive');
    expect(
      tracked.count,
      `expected all 24 soft-navigation WeakRefs to survive without full-page reload fallback (got ${tracked.count})`,
    ).toBe(24);

    let alive = tracked.count;
    for (let attempt = 0; attempt < 8; attempt++) {
      await collectGarbage(page, cdp);
      alive = await page.evaluate(() => {
        const w = window as unknown as { __routerLeakRefs?: WeakRef<Element>[] };
        return (w.__routerLeakRefs ?? []).filter(ref => ref.deref() !== undefined).length;
      });
      if (alive === 0) break;
    }

    const { metrics: afterMetrics } = await cdp.send('Performance.getMetrics');
    const after = Object.fromEntries(afterMetrics.map(m => [m.name, m.value]));
    await cdp.detach();

    expect(alive, `soft navigation retained ${alive} detached route elements`).toBe(0);
    const listenerDelta = (after.JSEventListeners ?? 0) - (before.JSEventListeners ?? 0);
    expect(
      listenerDelta,
      `router JSEventListeners grew by ${listenerDelta} across 24 navigations`,
    ).toBeLessThanOrEqual(4);
  });
});
