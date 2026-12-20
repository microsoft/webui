// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('nested event fixture', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/nested-event/fixture.html');
    await page.waitForSelector('test-nested-event');
  });

  test('parent hydrates events correctly with nested child component', async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (err) => errors.push(err.message));

    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-nested-event') as any;
      const root = host?.shadowRoot ?? host;
      const btn = root?.querySelector('.parent-btn');
      btn?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
      await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
      return host?.parentClicks ?? -1;
    });

    expect(result).toBe(1);
    expect(errors).toEqual([]);
  });
});
