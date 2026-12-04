// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test('omitting virtual/fixed.js strips virtual spacers, adopts offset windows, reconciles full collections (>40 items + end-anchored), and warns in dev', async ({ page }) => {
  const warnings: string[] = [];
  const errors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'warning') warnings.push(msg.text());
  });
  page.on('pageerror', (err) => errors.push(err.message));

  await page.goto('/virtualization-fallback/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-virtual-fallback') as any)?.$ready === true);

  const state = await page.evaluate(() => {
    const host = document.querySelector('test-virtual-fallback')!;
    const root = host.shadowRoot!;
    const frows = Array.from(root.querySelectorAll('.frow')).map(el => el.textContent?.trim());
    const trows = Array.from(root.querySelectorAll('.trow')).map(el => el.textContent?.trim());
    const spacers = root.querySelectorAll('[data-wv-spacer]').length;
    return { frows, trows, spacers };
  });

  expect(errors).toEqual([]);
  expect(state.spacers).toBe(0);
  expect(state.frows.length).toBe(55);
  expect(state.frows[0]).toBe('Fallback 0');
  expect(state.frows[40]).toBe('Fallback 40');
  expect(state.frows[54]).toBe('Fallback 54');
  expect(state.trows.length).toBe(55);
  expect(state.trows[0]).toBe('Tail 0');
  expect(state.trows[15]).toBe('Tail 15');
  expect(state.trows[54]).toBe('Tail 54');
  expect(warnings.some(w => w.includes('@microsoft/webui-framework/virtual/fixed.js'))).toBe(true);
});
