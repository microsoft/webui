// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('split repeat fixture', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/split-repeat/fixture.html');
    await page.waitForSelector('test-split-repeat');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-split-repeat');
      return el && (el as any).$ready === true;
    });
  });

  test('keeps multiple SSR-hydrated repeats in their own containers', async ({ page }) => {
    await expect(page.locator('test-split-repeat .primary-item')).toHaveText(['Seed Alpha', 'Seed Beta']);
    await expect(page.locator('test-split-repeat .secondary-item')).toHaveText(['Seed One', 'Seed Two']);
    await expect(page.locator('test-split-repeat .primary .secondary-item')).toHaveCount(0);
    await expect(page.locator('test-split-repeat .secondary .primary-item')).toHaveCount(0);

    await page.locator('test-split-repeat .load').click();

    await expect(page.locator('test-split-repeat .primary-item')).toHaveText(['Alpha', 'Beta']);
    await expect(page.locator('test-split-repeat .secondary-item')).toHaveText(['One', 'Two', 'Three']);
    await expect(page.locator('test-split-repeat .primary .secondary-item')).toHaveCount(0);
    await expect(page.locator('test-split-repeat .secondary .primary-item')).toHaveCount(0);
  });

  test('keeps multiple client-created repeats in their own containers', async ({ page }) => {
    await page.locator('test-split-repeat .load').click();

    await expect(page.locator('test-split-repeat .primary-item')).toHaveText(['Alpha', 'Beta']);
    await expect(page.locator('test-split-repeat .secondary-item')).toHaveText(['One', 'Two', 'Three']);
    await expect(page.locator('test-split-repeat .primary .secondary-item')).toHaveCount(0);
    await expect(page.locator('test-split-repeat .secondary .primary-item')).toHaveCount(0);

    const compiledMarkers = await page.evaluate(() => {
      const host = document.querySelector('test-split-repeat');
      const renderedHtml = host?.shadowRoot?.innerHTML ?? host?.innerHTML ?? '';
      return {
        hasTextMarker: renderedHtml.includes('<!--t:'),
        hasRepeatMarker: renderedHtml.includes('<!--r:'),
        hasBindingAttr: renderedHtml.includes('data-w-'),
        hasEventAttr: renderedHtml.includes('data-ev'),
      };
    });

    expect(compiledMarkers).toEqual({
      hasTextMarker: false,
      hasRepeatMarker: false,
      hasBindingAttr: false,
      hasEventAttr: false,
    });
  });
});
