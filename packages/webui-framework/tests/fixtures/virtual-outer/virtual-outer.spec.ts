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
    const deleted = {
      top: outer.scrollTop,
      footerY: footerY(),
      labels: visibleLabels(),
    };

    // Settle at Row 99 (3774), then jump to Row 112 and delete it in the same task before rAF.
    host.rows = Array.from({ length: 120 }, (_, i) => i);
    await settle();
    outer.scrollTop = 3774;
    await settle();
    outer.scrollTop = 4203;
    host.rows = host.rows.slice(0, 100);
    await settle();
    return {
      initialFooterY,
      kept,
      deleted,
      sameTaskDeleted: {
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
  const expectedDeleted = {
    top: 3543,
    footerY: result.initialFooterY,
    labels: Array.from({ length: 8 }, (_, i) => `Row ${92 + i}`),
  };
  expect(result.deleted).toEqual(expectedDeleted);
  expect(result.sameTaskDeleted).toEqual(expectedDeleted);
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

test('keeps hydration bounded while an outer scroll root stylesheet is delayed', async ({ page }) => {
  let realCss = '';
  await page.route('**/*.css', async route => {
    const response = await route.fetch();
    realCss = await response.text();
    // Apply only overflow: auto without any height constraint to verify content-sized roots stay bounded.
    await route.fulfill({ status: 200, contentType: 'text/css', body: '#outer { overflow: auto; }' });
  });
  try {
    await page.goto('/virtual-outer/fixture.html');
    await page.waitForFunction(() => document.querySelector<TestOuterList>('test-outer-list')?.$hydratedFromSSR);
    const pending = await page.locator('#outer').evaluate(outer => ({
      clientHeight: outer.clientHeight,
      windowHeight: window.innerHeight,
      mounted: outer.querySelectorAll('.row').length,
    }));
    expect(pending.clientHeight).toBeGreaterThan(pending.windowHeight);
    expect(pending.mounted).toBeLessThan(40);

    // Apply the delayed stylesheet rules after hydration and wait for ResizeObserver delivery.
    const labels = await page.locator('test-outer-list').evaluate(async (host, css) => {
      const outer = host.shadowRoot!.getElementById('outer')!;
      await new Promise<void>(resolve => {
        new ResizeObserver((_, observer) => {
          if (outer.clientHeight === 736) {
            observer.disconnect();
            requestAnimationFrame(() => resolve());
          }
        }).observe(outer);
        const style = document.createElement('style');
        style.textContent = css;
        host.shadowRoot!.appendChild(style);
      });
      outer.scrollTop = 1600;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const top = outer.getBoundingClientRect().top + outer.clientTop;
      const bottom = top + outer.clientHeight;
      return Array.from(outer.querySelectorAll('.row'))
        .filter(row => {
          const rect = row.getBoundingClientRect();
          return rect.bottom > top && rect.top < bottom;
        })
        .map(row => row.textContent);
    }, realCss);
    expect(labels).toEqual(Array.from({ length: 23 }, (_, i) => `Row ${33 + i}`));
  } finally {
    await page.unroute('**/*.css');
  }
});

test('batched edits to sibling lists sharing an outer root refresh origin before compensating', async ({ page }) => {
  const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList) => {
    const shared = host.shadowRoot!.getElementById('shared')!;
    const secondList = shared.querySelector('#shared-second')!;
    const settle = async () => {
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    };
    shared.style.overflowAnchor = 'none';
    host.first = Array.from({ length: 50 }, (_, i) => i);
    host.second = Array.from({ length: 50 }, (_, i) => i);
    await settle();

    // Position 10px before the end of the second list (first=1650, second=1650 -> 3290).
    shared.scrollTop = 50 * 33 + 50 * 33 - 10;
    await settle();
    const rowY = () => {
      const row = Array.from(secondList.querySelectorAll('.row')).find(r => r.textContent === 'Second 49')!;
      return row.getBoundingClientRect().top - (shared.getBoundingClientRect().top + shared.clientTop);
    };
    const beforeY = rowY();
    const beforeTop = shared.scrollTop;

    // Append 33px to both lists in one batched microtask: only the first list's 33px should shift scrollTop.
    host.first = [...host.first, 50];
    host.second = [...host.second, 50];
    await settle();
    return { beforeTop, afterTop: shared.scrollTop, beforeY, afterY: rowY() };
  });
  expect(result.afterTop).toBe(result.beforeTop + 33);
  expect(result.afterY).toBe(result.beforeY);
});

for (const anchor of ['auto', 'none']) {
  test(`past a measured list, unmeasured tall final rows preserve footer position with overflow-anchor: ${anchor}`, async ({ page }) => {
    const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList, mode) => {
      const root = host.shadowRoot!.getElementById('measured')!;
      const footer = root.querySelector('footer')!;
      const settle = async () => {
        await host.$whenRendered();
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      };
      const footerY = () => footer.getBoundingClientRect().top - (root.getBoundingClientRect().top + root.clientTop);
      if (mode === 'none') root.style.overflowAnchor = 'none';
      // Start with 120 short (33px) rows; key 119 is tall (132px), so use keys 0..118 + 200.
      host.measured = [...Array.from({ length: 119 }, (_, i) => i), 200];
      await settle();

      // Scroll past the 3960px list into the footer.
      root.scrollTop = 4300;
      await settle();
      const baseTop = root.scrollTop;
      const baseFooterY = footerY();

      // Append an unmeasured 132px final row (key 121): footer must stay motionless without double-shift.
      host.measured = [...host.measured, 121];
      await settle();
      const afterAppend = { top: root.scrollTop, footerY: footerY() };

      // Replace the 132px final row with a 33px row (key 201): shrinks by 99px.
      host.measured = [...host.measured.slice(0, -1), 201];
      await settle();
      const afterShrink = { top: root.scrollTop, footerY: footerY() };

      // Replace the 33px final row with another unmeasured 132px row (key 122): grows by 99px.
      host.measured = [...host.measured.slice(0, -1), 122];
      await settle();
      const afterGrow = { top: root.scrollTop, footerY: footerY() };

      // Replace with a transformed 132px row (scaleY(0.5), key 123) while keeping it unchanged across a later past-list append:
      // ResizeObserver measures 132px, and the subsequent past-list append must not overwrite it with 66px.
      host.measured = [...host.measured.slice(0, -1), 123, 202];
      await settle();
      host.measured = [...host.measured, 203];
      await settle();
      // Scroll back to row 0 (unmounting 123 into the bottom spacer) so bottom spacer reflects cached height of key 123.
      root.scrollTop = 0;
      await settle();
      const afterTransform = {
        scrollHeight: root.scrollHeight,
      };

      return { baseTop, baseFooterY, afterAppend, afterShrink, afterGrow, afterTransform };
    }, anchor);
    expect(result.afterAppend).toEqual({ top: result.baseTop + 132, footerY: result.baseFooterY });
    expect(result.afterShrink).toEqual({ top: result.baseTop + 33, footerY: result.baseFooterY });
    expect(result.afterGrow).toEqual({ top: result.baseTop + 132, footerY: result.baseFooterY });
    expect(result.afterTransform.scrollHeight).toBe(122 * 33 + 132 + 2000);
  });
}

test('past a measured list, synchronous tail measurement crossing 8M px re-enters rail reconciliation', async ({ page }) => {
  const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList) => {
    const root = host.shadowRoot!.getElementById('measured-rail')!;
    const settle = async () => {
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    };
    root.style.overflowAnchor = 'none';
    host.measuredRail = Array.from({ length: 79 }, (_, i) => i);
    await settle();
    // Scroll past the 7,900,000px list into the footer.
    root.scrollTop = 7_900_200;
    await settle();
    // Appending key 79 (estimated 100,000px -> 8,000,000px; actual 150,000px -> 8,050,000px) crosses the rail threshold during tail measurement.
    host.measuredRail = [...host.measuredRail, 79];
    await settle();
    const spacers = Array.from(root.querySelectorAll<HTMLElement>('[data-wv-spacer]'))
      .reduce((sum, el) => sum + parseFloat(el.style.blockSize || '0'), 0);
    return {
      listHeight: root.firstElementChild!.getBoundingClientRect().height,
      spacers,
      scrollTop: root.scrollTop,
    };
  });
  expect(result.listHeight).toBeLessThanOrEqual(8_000_000);
  expect(result.scrollTop).toBeLessThanOrEqual(8_000_000);
  expect(result.scrollTop).toBeGreaterThan(3_000_000);
});

test('past a measured list, fractional row heights remain exact across tail edits', async ({ page }) => {
  const result = await page.locator('test-outer-list').evaluate(async (host: TestOuterList) => {
    const root = host.shadowRoot!.getElementById('measured')!;
    const settle = async () => {
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    };
    root.classList.add('fractional');
    root.style.overflowAnchor = 'none';
    // 40 rows: 38 at 33.375px + 2 tail rows (338, 339) at 40px with scaleY(0.99) -> 1348.25px total.
    host.measured = Array.from({ length: 40 }, (_, i) => i + 300);
    await settle();
    // Read the engine's actual quantized fractional row height (Blink uses 1/64px so 33.375px is
    // exact; Gecko uses 1/60px so 33.375px quantizes to 2003/60 = 33.3833...px).
    const rowHeight = root.querySelector<HTMLElement>('[data-key="300"]')!.getBoundingClientRect().height;
    // Scroll to cover the tail rows so ResizeObserver measures their exact 33.375px and 40px heights.
    root.scrollTop = 800;
    await settle();
    // Now scroll past the 1348.25px list into the 2000px footer.
    root.scrollTop = 1600;
    await settle();
    const beforeTop = root.scrollTop;
    // Append a 132.375px fractional row while scrolled past the list.
    host.measured = [...host.measured, 124];
    await settle();
    const afterAppendTop = root.scrollTop;
    // Scroll back to 0 so the tail rows unmount into the bottom spacer, exposing any cached fractional or scaleY(0.99) loss.
    root.scrollTop = 0;
    await settle();
    const listHeight = root.firstElementChild!.getBoundingClientRect().height;
    return {
      deltaTop: afterAppendTop - beforeTop,
      listHeight,
      rowHeight,
    };
  });
  expect(Math.abs(result.rowHeight - 33.375)).toBeLessThanOrEqual(1 / 60);
  // Gecko quantizes both 33.375px and 132.375px identically (both end in .375 = 22.5/60).
  const tailHeight = 132 + (result.rowHeight - 33);
  expect(Math.abs(result.deltaTop - tailHeight)).toBeLessThanOrEqual(1);
  expect(Math.abs(result.listHeight - (38 * result.rowHeight + 2 * 40 + tailHeight))).toBeLessThan(0.25);
});

test('recovers outer scrollport origin regardless of IntersectionObserver percentage margin basis', async ({ page }) => {
  // Simulate a spec-strict IntersectionObserver that resolves vertical % rootMargin against root width (200px -> 1136px).
  await page.route('**/*.css', async route => {
    const response = await route.fetch();
    const css = (await response.text()).replace('width: 480px', 'width: 200px');
    await route.fulfill({ status: 200, contentType: 'text/css', body: css });
  });
  await page.addInitScript(() => {
    const NativeIO = window.IntersectionObserver;
    window.IntersectionObserver = class extends NativeIO {
      constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
        const root = options?.root instanceof Element ? options.root : null;
        super((entries, observer) => {
          if (!root || options?.rootMargin !== '100% 0px') {
            callback(entries, observer);
            return;
          }
          const rect = root.getBoundingClientRect();
          const pad = root.clientWidth;
          const top = rect.top + root.clientTop - pad;
          const left = rect.left + root.clientLeft;
          const width = root.clientWidth;
          const height = root.clientHeight + pad * 2;
          const widthBasedBounds = new DOMRectReadOnly(left, top, width, height);
          const wrapped = entries.map(entry => ({
            boundingClientRect: entry.boundingClientRect,
            intersectionRatio: entry.intersectionRatio,
            intersectionRect: entry.intersectionRect,
            isIntersecting: entry.isIntersecting,
            rootBounds: widthBasedBounds,
            target: entry.target,
            time: entry.time,
          })) as IntersectionObserverEntry[];
          callback(wrapped, observer);
        }, options);
      }
    };
  });
  try {
    await page.goto('/virtual-outer/fixture.html');
    await page.waitForFunction(() => document.querySelector<TestOuterList>('test-outer-list')?.$hydratedFromSSR);
    const labels = await page.locator('#outer').evaluate(async outer => {
      const list = outer.querySelector('#list')!;
      await new Promise<void>(resolve => {
        new IntersectionObserver((_, observer) => {
          observer.disconnect();
          resolve();
        }, { root: outer, rootMargin: '100% 0px' }).observe(list);
      });
      outer.scrollTop = 1600;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const top = outer.getBoundingClientRect().top + outer.clientTop;
      const bottom = top + outer.clientHeight;
      return Array.from(list.querySelectorAll('.row'))
        .filter(row => {
          const rect = row.getBoundingClientRect();
          return rect.bottom > top && rect.top < bottom;
        })
        .map(row => row.textContent);
    });
    expect(labels).toEqual(Array.from({ length: 23 }, (_, i) => `Row ${33 + i}`));
  } finally {
    await page.unroute('**/*.css');
  }
});
