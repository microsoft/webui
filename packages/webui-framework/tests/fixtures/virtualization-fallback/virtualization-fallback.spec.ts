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

test('omitting virtual/fixed.js strips inert SSR spacers immediately even when collection state is deferred', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (err) => errors.push(err.message));

  // Defer template-only `deferredItems` by removing it from the initial SSR #webui-data payload.
  await page.route('**/virtualization-fallback/fixture.html', async (route) => {
    const response = await route.fetch();
    const html = await response.text();
    const modified = html.replace(
      /(<script[^>]*id="webui-data"[^>]*>)([\s\S]*?)(<\/script>)/,
      (_m, open, json, close) => {
        const data = JSON.parse(json);
        if (data.state) delete data.state.deferredItems;
        return `${open}${JSON.stringify(data)}${close}`;
      },
    );
    await route.fulfill({ response, body: modified });
  });

  await page.goto('/virtualization-fallback/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-virtual-fallback') as any)?.$ready === true);

  const deferred = await page.evaluate(async () => {
    const host = document.querySelector('test-virtual-fallback') as any;
    const root = host.shadowRoot as ShadowRoot;
    const spacersBeforeState = root.querySelectorAll('[data-wv-spacer]').length;
    const ssrDrowsBeforeState = Array.from(root.querySelectorAll('.drow')).map(el => el.textContent?.trim());

    // Now deliver deferred state via setState() and confirm full reconciliation without orphaned spacers.
    host.setState({
      deferredItems: Array.from({ length: 12 }, (_, i) => ({ id: `d-${i}`, label: `Deferred ${i}` })),
    });
    await host.$whenRendered();

    const spacersAfterState = root.querySelectorAll('[data-wv-spacer]').length;
    const drowsAfterState = Array.from(root.querySelectorAll('.drow')).map(el => el.textContent?.trim());
    return { spacersBeforeState, ssrDrowsBeforeState, spacersAfterState, drowsAfterState };
  });

  expect(errors).toEqual([]);
  expect(deferred.spacersBeforeState).toBe(0);
  expect(deferred.ssrDrowsBeforeState).toEqual(['Deferred SSR 0', 'Deferred SSR 1', 'Deferred SSR 2', 'Deferred SSR 3']);
  expect(deferred.spacersAfterState).toBe(0);
  expect(deferred.drowsAfterState.length).toBe(12);
  expect(deferred.drowsAfterState[0]).toBe('Deferred 0');
  expect(deferred.drowsAfterState[11]).toBe('Deferred 11');
});

test('omitting virtual/fixed.js on a deferred ARIA 2D grid strips only spacers, preserves SSR rows and trailing siblings, and reconciles cleanly when state arrives', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (err) => errors.push(err.message));

  await page.route('**/virtualization-fallback/fixture.html', async (route) => {
    const response = await route.fetch();
    const html = await response.text();
    const modified = html.replace(
      /(<script[^>]*id="webui-data"[^>]*>)([\s\S]*?)(<\/script>)/,
      (_m, open, json, close) => {
        const data = JSON.parse(json);
        if (data.state) delete data.state.deferredAriaCells;
        return `${open}${JSON.stringify(data)}${close}`;
      },
    );
    await route.fulfill({ response, body: modified });
  });

  await page.goto('/virtualization-fallback/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-virtual-fallback') as any)?.$ready === true);

  const res = await page.evaluate(async () => {
    const host = document.querySelector('test-virtual-fallback') as any;
    const root = host.shadowRoot as ShadowRoot;
    const grid = root.querySelector('.vp-aria-grid-deferred') as HTMLElement;

    const before = {
      spacers: grid.querySelectorAll('[data-wv-spacer]').length,
      rows: grid.querySelectorAll('[role="row"]').length,
      cells: Array.from(grid.querySelectorAll('.agcell')).map(el => el.textContent?.trim()),
      trailing: grid.querySelector('.grid-trailing-sibling')?.textContent?.trim() ?? null,
    };

    // Unrelated observable update while grid state is still deferred must preserve SSR rows.
    host.ordinaryItems = [{ id: 'o-x', label: 'Updated Ordinary' }];
    await host.$whenRendered();
    const afterUnrelated = {
      rows: grid.querySelectorAll('[role="row"]').length,
      cells: Array.from(grid.querySelectorAll('.agcell')).map(el => el.textContent?.trim()),
      trailing: grid.querySelector('.grid-trailing-sibling')?.textContent?.trim() ?? null,
    };

    // Now supply deferred ARIA-grid state: old SSR [role="row"] wrappers are replaced cleanly,
    // no duplicate cells remain, and the trailing sibling stays intact.
    host.setState({
      deferredAriaCells: Array.from({ length: 6 }, (_, i) => ({ id: `ag-live-${i}`, label: `Grid Live ${i}` })),
    });
    await host.$whenRendered();
    const afterState = {
      spacers: grid.querySelectorAll('[data-wv-spacer]').length,
      staleRowWrappers: grid.querySelectorAll('[role="row"]').length,
      cells: Array.from(grid.querySelectorAll('.agcell')).map(el => el.textContent?.trim()),
      trailing: grid.querySelector('.grid-trailing-sibling')?.textContent?.trim() ?? null,
    };

    return { before, afterUnrelated, afterState };
  });

  expect(errors).toEqual([]);
  expect(res.before.spacers).toBe(0);
  expect(res.before.rows).toBe(2);
  expect(res.before.cells).toEqual(['Grid SSR 0', 'Grid SSR 1', 'Grid SSR 2', 'Grid SSR 3']);
  expect(res.before.trailing).toBe('Trailing sibling content');
  expect(res.afterUnrelated.rows).toBe(2);
  expect(res.afterUnrelated.cells).toEqual(['Grid SSR 0', 'Grid SSR 1', 'Grid SSR 2', 'Grid SSR 3']);
  expect(res.afterUnrelated.trailing).toBe('Trailing sibling content');
  expect(res.afterState.spacers).toBe(0);
  expect(res.afterState.staleRowWrappers).toBe(0);
  expect(res.afterState.cells).toEqual([
    'Grid Live 0', 'Grid Live 1', 'Grid Live 2', 'Grid Live 3', 'Grid Live 4', 'Grid Live 5',
  ]);
  expect(res.afterState.trailing).toBe('Trailing sibling content');
});
