// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test('omitting virtual/fixed.js degrades safely without crashing and warns in dev', async ({ page }) => {
  const warnings: string[] = [];
  const errors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'warning') warnings.push(msg.text());
  });
  page.on('pageerror', (err) => errors.push(err.message));

  await page.goto('/virtualization-fallback/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-virtual-fallback') as any)?.$ready === true);

  const texts = await page.evaluate(() => {
    const host = document.querySelector('test-virtual-fallback')!;
    return Array.from(host.shadowRoot!.querySelectorAll('.frow')).map(el => el.textContent?.trim());
  });

  expect(errors).toEqual([]);
  expect(texts).toEqual(['Fallback 0', 'Fallback 1', 'Fallback 2']);
  expect(warnings.some(w => w.includes('@microsoft/webui-framework/virtual/fixed.js'))).toBe(true);
});
