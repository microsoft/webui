// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import type { TestOuterList } from './element.js';

test.beforeEach(async ({ page }) => {
  await page.goto('/virtual-outer/fixture.html');
  await page.waitForFunction(() => document.querySelector<TestOuterList>('test-outer-list')?.$hydratedFromSSR);
  // Wait for native intersection delivery after hydration, not just the first paint.
  await page.locator('#outer').evaluate(outer => new Promise<void>(resolve => {
    new IntersectionObserver((_, observer) => {
      observer.disconnect();
      resolve();
    }, { root: outer }).observe(outer.querySelector('#list')!);
  }));
});

test('outer scrollport stays covered across intersection, resize and re-entry', async ({ page }) => {
  const result = await page.locator('#outer').evaluate(async (outer) => {
    const list = outer.querySelector('#list')!;
    const scroll = async (top: number) => {
      const scrolled = new Promise(resolve => outer.addEventListener('scroll', resolve, { once: true }));
      outer.scrollTop = top;
      await scrolled;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    };
    const snapshot = () => {
      const top = outer.getBoundingClientRect().top + outer.clientTop;
      const bottom = top + outer.clientHeight;
      const rows = Array.from(list.querySelectorAll('.row')).filter(row => {
        const rect = row.getBoundingClientRect();
        return rect.bottom > top && rect.top < bottom;
      });
      return {
        scrollTop: outer.scrollTop,
        labels: rows.map(row => row.textContent),
        start: rows[0]?.getBoundingClientRect().top - top,
        end: rows.at(-1)!.getBoundingClientRect().bottom - bottom,
      };
    };
    await scroll(1599);
    await scroll(1600);
    const before = snapshot();
    await new Promise<void>(resolve => {
      new ResizeObserver((_, observer) => {
        observer.disconnect();
        requestAnimationFrame(() => resolve());
      }).observe(outer);
      outer.style.width = '520px';
      outer.style.borderTop = '40px solid';
    });
    const after = snapshot();
    await scroll(5500);
    await scroll(1600);
    return { before, after, reentry: snapshot() };
  });
  expect(result.before).toEqual({
    scrollTop: 1600, start: -4, end: 19,
    labels: Array.from({ length: 23 }, (_, i) => `Row ${33 + i}`),
  });
  expect(result.after).toEqual(result.before);
  expect(result.reentry).toEqual(result.before);
});

for (const anchor of ['auto', 'none']) {
  test(`keeps the reading row stable with a visible footer and overflow-anchor: ${anchor}`, async ({ page }) => {
    const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList, mode) => {
      const outer = host.shadowRoot!.getElementById('outer')!;
      if (mode === 'none') outer.style.overflowAnchor = 'none';
      const settle = async () => {
        await host.$whenRendered();
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      };
      const sample = async () => {
        await settle();
        const row = Array.from(outer.querySelectorAll('.row')).find(row => row.textContent === 'Row 112')!;
        return { top: outer.scrollTop, y: row.getBoundingClientRect().top - outer.getBoundingClientRect().top };
      };
      // A direct jump refreshes the origin independently of intersection gating.
      await host.$scrollToIndex(80, { align: 'start' });
      outer.scrollTop = 4203;
      const before = await sample();
      host.rows = [-1, ...host.rows];
      const prepend = await sample();
      host.rows = [...host.rows, 120];
      const append = await sample();
      // Once the list is above the viewport, leave anchoring to the browser.
      outer.scrollTop = 4600;
      await settle();
      host.rows = [-2, ...host.rows];
      await settle();
      return { before, prepend, append, below: outer.scrollTop };
    }, anchor);
    expect(result).toEqual({
      before: { top: 4203, y: 0 },
      prepend: { top: 4236, y: 0 },
      append: { top: 4236, y: 0 },
      below: anchor === 'auto' ? 4633 : 4600,
    });
  });
}
