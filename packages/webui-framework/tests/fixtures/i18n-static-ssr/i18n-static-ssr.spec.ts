// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('i18n static SSR scriptless fixture', () => {
  test('renders localized SSR text and inert attributes with zero browser scripts', async ({ page }) => {
    const errors: string[] = [];
    const subresourceRequests: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('request', (request) => {
      const url = request.url();
      if (!url.endsWith('/i18n-static-ssr/fixture.html') && !url.startsWith('data:')) {
        subresourceRequests.push(url);
      }
    });

    const response = await page.goto('/i18n-static-ssr/fixture.html');
    expect(response?.ok()).toBe(true);
    const rawHtml = await response!.text();

    // Scriptless SSR: no script tags and no leaked server pack in HTML.
    expect(rawHtml).not.toContain('<script');
    expect(rawHtml).not.toContain('$webui');
    expect(await page.locator('script').count()).toBe(0);

    // Static, quoted, plural, reordered/repeated, mixed, and escaped special characters.
    await expect(page.locator('i18n-static-card .heading')).toHaveText('Static SSR Localization');
    await expect(page.locator('i18n-static-card .quoted')).toHaveText('Quoted: Hello, "WebUI" (v2)');
    await expect(page.locator('i18n-static-card .literal-plural')).toHaveText('3 files');
    await expect(page.locator('i18n-static-card .path-plural')).toHaveText('1 file');
    await expect(page.locator('i18n-static-card .summary')).toHaveText(
      'Found 1 for "rust & wasm" (rust & wasm)',
    );
    await expect(page.locator('i18n-static-card .special')).toHaveText(
      '<safe & "escaped"> <img src=x onerror=alert(1)> & <script>bad()</script>',
    );
    await expect(page.locator('i18n-static-card .mixed')).toHaveText(
      'Prefix Verified / Quoted: A & B!',
    );

    // Special characters must never be parsed as HTML elements.
    expect(await page.locator('i18n-static-card .special img').count()).toBe(0);
    expect(await page.locator('i18n-static-card .special script').count()).toBe(0);

    // Inert text attributes (static, reactive path, and mixed).
    await expect(page.locator('i18n-static-card .card')).toHaveAttribute('title', 'Static tooltip');
    await expect(page.locator('i18n-static-card .card')).toHaveAttribute(
      'aria-description',
      'Count: 1 file',
    );
    await expect(page.locator('i18n-static-card .remove-btn')).toHaveAttribute(
      'aria-label',
      'Remove report.pdf',
    );
    await expect(page.locator('i18n-static-card .search-input')).toHaveAttribute(
      'placeholder',
      'Filter items...',
    );
    await expect(page.locator('i18n-static-card .logo')).toHaveAttribute('alt', 'Brand mark');

    expect(subresourceRequests).toEqual([]);
    expect(errors).toEqual([]);
  });
});
