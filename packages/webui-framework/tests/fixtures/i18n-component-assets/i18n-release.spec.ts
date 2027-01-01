// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type CDPSession, type Page } from '@playwright/test';

// Targeted WeakRef/release gate for evicted localized CSR component scopes.
test.use({
  launchOptions: {
    args: [
      '--enable-blink-features=DeclarativeCSSModules',
      '--js-flags=--expose-gc',
    ],
  },
});

async function waitForWeakRefsCollected(
  page: Page,
  cdp: CDPSession,
): Promise<number> {
  let alive = await page.evaluate(() => {
    const refs = (window as unknown as { __i18nRefs?: WeakRef<object>[] }).__i18nRefs ?? [];
    return refs.filter((ref) => ref.deref() !== undefined).length;
  });

  for (let round = 1; round <= 8 && alive > 0; round++) {
    await page.evaluate(
      () =>
        new Promise<void>((resolve) => {
          setTimeout(() => {
            requestAnimationFrame(() => {
              (window as unknown as { gc?: () => void }).gc?.();
              setTimeout(() => {
                (window as unknown as { gc?: () => void }).gc?.();
                resolve();
              }, 10);
            });
          }, 0);
        }),
    );
    await cdp.send('HeapProfiler.collectGarbage');
    await page.evaluate(() => {
      (window as unknown as { gc?: () => void }).gc?.();
    });
    alive = await page.evaluate(() => {
      const refs = (window as unknown as { __i18nRefs?: WeakRef<object>[] }).__i18nRefs ?? [];
      return refs.filter((ref) => ref.deref() !== undefined).length;
    });
  }

  return alive;
}

test.describe('i18n WeakRef release gate (--expose-gc)', () => {
  test('collectI18n releases unmounted CSR panel instances and allows clean reload', async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));

    await page.goto('/i18n-component-assets/fixture.html');
    await page.waitForSelector('i18n-asset-shell[data-hydrated]');

    const hasGc = await page.evaluate(
      () => typeof (window as unknown as { gc?: () => void }).gc === 'function',
    );
    expect(hasGc, 'Chromium must run with --js-flags=--expose-gc').toBe(true);
    const cdp = await page.context().newCDPSession(page);

    try {
      await page.locator('i18n-asset-shell .open-panel').click();
      await expect(page.locator('i18n-csr-panel .panel-heading')).toHaveText(
        'Standalone Localized Panel',
      );

      // Track WeakRefs to the mounted CSR panel host and its localized DOM node.
      const tracked = await page.evaluate(() => {
        const shell = document.querySelector('i18n-asset-shell');
        const panel = shell?.shadowRoot?.querySelector('i18n-csr-panel');
        const heading = panel?.shadowRoot?.querySelector('.panel-heading');
        if (!panel || !heading) return 0;
        const refs = [new WeakRef(panel), new WeakRef(heading)];
        (window as unknown as { __i18nRefs?: WeakRef<object>[] }).__i18nRefs = refs;
        return refs.length;
      });
      expect(tracked).toBe(2);

      // Unmount panel and evict its unused i18n scope.
      await page.locator('i18n-asset-shell .close-panel').click();
      await expect(page.locator('i18n-csr-panel')).toHaveCount(0);
      await page.locator('i18n-asset-shell .collect-scopes').click();
      await expect(page.locator('i18n-asset-shell .evicted-count')).not.toHaveText('0');

      const alive = await waitForWeakRefsCollected(page, cdp);
      expect(alive, `evicted CSR localized panel retained ${alive}/2 WeakRefs`).toBe(0);

      // Verify clean reload after GC + eviction.
      await page.locator('i18n-asset-shell .open-panel').click();
      await expect(page.locator('i18n-csr-panel .panel-heading')).toHaveText(
        'Standalone Localized Panel',
      );
      expect(errors).toEqual([]);
    } finally {
      await cdp.detach();
    }
  });
});
