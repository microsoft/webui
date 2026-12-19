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
      // Past the list, edits above the footer should shift by the net extent change once.
      outer.scrollTop = 4600;
      await settle();
      host.rows = [-2, ...host.rows];
      await settle();
      const below = outer.scrollTop;
      host.rows = [...host.rows, 121];
      await settle();
      const appendBelow = outer.scrollTop;
      host.rows = [...host.rows.slice(1), 122];
      await settle();
      const rolling = outer.scrollTop;
      host.rows = [-3, ...host.rows, 123];
      await settle();
      return { before, prepend, append, below, appendBelow, rolling, both: outer.scrollTop };
    }, anchor);
    expect(result).toEqual({
      before: { top: 4203, y: 0 },
      prepend: { top: 4236, y: 0 },
      append: { top: 4236, y: 0 },
      below: 4633,
      appendBelow: 4666,
      rolling: 4666,
      both: 4732,
    });
  });
}

test('tail deletion keeps a surviving reading row and lets native anchoring keep the footer when deleted', async ({ page }) => {
  const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList) => {
    const outer = host.shadowRoot!.getElementById('outer')!;
    const footer = outer.querySelector('footer')!;
    const settle = async () => {
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    };
    const visibleLabels = () => {
      const top = outer.getBoundingClientRect().top + outer.clientTop;
      const bottom = top + outer.clientHeight;
      return Array.from(outer.querySelectorAll('.row'))
        .filter(row => {
          const rect = row.getBoundingClientRect();
          return rect.bottom > top && rect.top < bottom;
        })
        .map(row => row.textContent);
    };
    const footerY = () => footer.getBoundingClientRect().top - (outer.getBoundingClientRect().top + outer.clientTop);

    await host.$scrollToIndex(80, { align: 'start' });
    outer.scrollTop = 4203;
    await settle();
    const initialFooterY = footerY();

    // Deleting only rows below the surviving reading row (Row 112) keeps Row 112 pinned.
    host.rows = host.rows.slice(0, 115);
    await settle();
    const keptRow = Array.from(outer.querySelectorAll('.row')).find(row => row.textContent === 'Row 112');
    const kept = {
      top: outer.scrollTop,
      y: keptRow ? keptRow.getBoundingClientRect().top - outer.getBoundingClientRect().top : NaN,
      labels: visibleLabels(),
    };

    // Reset to 120 rows at scrollTop 4203, then delete the reading row itself.
    host.rows = Array.from({ length: 120 }, (_, i) => i);
    await settle();
    outer.scrollTop = 4203;
    await settle();
    host.rows = host.rows.slice(0, 100);
    await settle();
    return {
      initialFooterY,
      kept,
      deleted: {
        top: outer.scrollTop,
        footerY: footerY(),
        labels: visibleLabels(),
      },
    };
  });
  expect(result.kept).toEqual({
    top: 4203,
    y: 0,
    labels: ['Row 112', 'Row 113', 'Row 114'],
  });
  expect(result.deleted).toEqual({
    top: 3543,
    footerY: result.initialFooterY,
    labels: Array.from({ length: 8 }, (_, i) => `Row ${92 + i}`),
  });
});

test('an initially empty tall root covers its full height and preserves the row when the rail activates', async ({ page }) => {
  const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList) => {
    const root = host.shadowRoot!.getElementById('large')!;
    const settle = async () => {
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    };
    // 80 large rows reach the physical limit without a large fixture.
    host.large = Array.from({ length: 80 }, (_, i) => i);
    await settle();
    root.scrollTop = 507 + 100000 - 1100;
    await settle();
    const labels = Array.from(root.querySelectorAll('.large-row'), row => row.textContent);
    await host.$scrollToIndex(75, { target: root, align: 'start' });
    await settle();
    const first = () => {
      const row = root.querySelector('.large-row')!;
      return { label: row.textContent, y: row.getBoundingClientRect().top - root.getBoundingClientRect().top };
    };
    const before = first();
    host.large = [-1, ...host.large];
    await settle();
    return { labels, before, after: first() };
  });
  expect.soft(result.labels).toEqual(['Row 0', 'Row 1']);
  expect(result.before).toEqual({ label: 'Row 75', y: 0 });
  expect(result.after).toEqual(result.before);
});

test('replacing a tall measured row below the reading row preserves its position', async ({ page }) => {
  const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList) => {
    const root = host.shadowRoot!.getElementById('measured')!;
    const settle = async () => {
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    };
    host.measured = host.rows;
    await settle();
    // First materialize the tall last row so its measured height replaces the estimate.
    await host.$scrollToIndex(119, { target: root, align: 'end' });
    await settle();
    root.scrollTop = 112 * 33;
    await settle();
    const before = root.scrollTop;
    const height = root.scrollHeight;
    host.measured = [...host.measured.slice(0, -1), 120];
    await settle();
    const afterShrink = root.scrollTop;
    const shrink = height - root.scrollHeight;
    // Replacing the short row with an unmeasured taller row keeps extent === nextExtent
    // until ResizeObserver runs; the reading row must still stay pinned.
    host.measured = [...host.measured.slice(0, -1), 121];
    await settle();
    return { before, afterShrink, shrink, afterGrow: root.scrollTop, grow: root.scrollHeight - (height - shrink) };
  });
  expect(result).toEqual({ before: 3696, afterShrink: 3696, shrink: 99, afterGrow: 3696, grow: 99 });
});
