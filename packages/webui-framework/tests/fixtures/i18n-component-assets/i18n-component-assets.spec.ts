// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

const isI18nPack = (url: string): boolean => url.includes('/i18n-component-assets/_webui/i18n/');
const isPanelAsset = (url: string): boolean =>
  url.includes('/dist/i18n-component-assets/components/i18n-csr-panel.js');

test.describe('i18n standalone componentAssetRoots fixture (CSR)', () => {
  test('loads standalone component asset and its i18n scope on demand from CSR, evicts via collectI18n, and reloads cleanly', async ({ page }) => {
    const errors: string[] = [];
    const packRequests: string[] = [];
    const assetRequests: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('request', (request) => {
      const url = request.url();
      if (isI18nPack(url)) packRequests.push(url);
      if (isPanelAsset(url)) assetRequests.push(url);
    });

    const response = await page.goto('/i18n-component-assets/fixture.html');
    expect(response?.ok()).toBe(true);
    const rawHtml = await response!.text();
    expect(rawHtml).not.toContain('$webui');
    expect(rawHtml).not.toContain('Standalone Localized Panel');

    await page.waitForSelector('i18n-asset-shell[data-hydrated]');
    await expect(page.locator('i18n-asset-shell .shell-heading')).toHaveText(
      'Component Asset Shell',
    );
    await expect(page.locator('i18n-csr-panel')).toHaveCount(0);
    expect(assetRequests).toEqual([]);

    const initialPacks = new Set(packRequests);

    // Open standalone component asset from CSR.
    await page.locator('i18n-asset-shell .open-panel').click();
    await expect(page.locator('i18n-csr-panel .panel-heading')).toHaveText(
      'Standalone Localized Panel',
    );
    await expect(page.locator('i18n-csr-panel .panel-greeting')).toHaveText('Hello, Ada!');
    await expect(page.locator('i18n-csr-panel .panel-items')).toHaveText('1 item');
    await expect(page.locator('i18n-csr-panel .panel-special')).toHaveText('Note: <A & "B">');
    await expect(page.locator('i18n-csr-panel .panel-add')).toHaveAttribute(
      'aria-label',
      'Add item for Ada',
    );

    expect(assetRequests).toHaveLength(1);
    const panelPacks = packRequests.filter((url) => !initialPacks.has(url));
    expect(panelPacks.length).toBeGreaterThanOrEqual(1);

    // Reactive update inside the CSR-mounted standalone component.
    await page.locator('i18n-csr-panel .panel-add').click();
    await expect(page.locator('i18n-csr-panel .panel-items')).toHaveText('2 items');

    // Unmount and collect unused scopes via collectI18n(liveShellScopes).
    await page.locator('i18n-asset-shell .close-panel').click();
    await expect(page.locator('i18n-csr-panel')).toHaveCount(0);
    await page.locator('i18n-asset-shell .collect-scopes').click();
    await expect(page.locator('i18n-asset-shell .evicted-count')).not.toHaveText('0');

    // Shell remains live after evicting only the unmounted panel scope.
    await expect(page.locator('i18n-asset-shell .shell-heading')).toHaveText(
      'Component Asset Shell',
    );

    // Reopen panel: prepareI18n re-fetches the evicted scope pack and mounts cleanly.
    const packsBeforeReopen = packRequests.length;
    await page.locator('i18n-asset-shell .open-panel').click();
    await expect(page.locator('i18n-csr-panel .panel-heading')).toHaveText(
      'Standalone Localized Panel',
    );
    await expect(page.locator('i18n-csr-panel .panel-items')).toHaveText('1 item');
    expect(packRequests.length).toBeGreaterThan(packsBeforeReopen);

    expect(errors).toEqual([]);
  });
});
