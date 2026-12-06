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

  // Capture SSR ordinary-repeat DOM nodes strictly BEFORE deferred hydration runs.
  await page.addInitScript(() => {
    const capture = () => {
      if (document.readyState !== 'interactive') return;
      const host = document.querySelector('test-virtual-fallback') as (Element & { $ready?: boolean }) | null;
      const orows = host?.shadowRoot ? Array.from(host.shadowRoot.querySelectorAll('.orow')) : [];
      const win = window as unknown as {
        __ssrOrdinaryRows?: Element[];
        __capturedBeforeHydration?: boolean;
      };
      win.__ssrOrdinaryRows = orows;
      win.__capturedBeforeHydration = host?.$ready !== true;
    };
    document.addEventListener('readystatechange', capture);
  });

  await page.goto('/virtualization-fallback/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-virtual-fallback') as any)?.$ready === true);

  const state = await page.evaluate(() => {
    const host = document.querySelector('test-virtual-fallback')!;
    const root = host.shadowRoot!;
    const frows = Array.from(root.querySelectorAll('.frow')).map(el => el.textContent?.trim());
    const trows = Array.from(root.querySelectorAll('.trow')).map(el => el.textContent?.trim());
    const orowEls = Array.from(root.querySelectorAll('.orow'));
    const orows = orowEls.map(el => el.textContent?.trim());
    const win = window as unknown as {
      __ssrOrdinaryRows?: Element[];
      __capturedBeforeHydration?: boolean;
    };
    const ordinaryAdoptedInPlace =
      Array.isArray(win.__ssrOrdinaryRows) &&
      win.__ssrOrdinaryRows.length === orowEls.length &&
      orowEls.every((el, idx) => el === win.__ssrOrdinaryRows![idx]);
    const spacers = root.querySelectorAll('[data-wv-spacer]').length;
    return {
      frows,
      trows,
      orows,
      capturedBeforeHydration: win.__capturedBeforeHydration === true,
      ordinaryAdoptedInPlace,
      spacers,
    };
  });

  expect(errors).toEqual([]);
  expect(state.spacers).toBe(0);
  expect(state.capturedBeforeHydration).toBe(true);
  expect(state.ordinaryAdoptedInPlace).toBe(true);
  expect(state.orows).toEqual(['Ordinary 0', 'Ordinary 1', 'Ordinary 2']);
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
