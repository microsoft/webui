// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import { randomUUID } from 'node:crypto';

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    window.__streamingCompletions = 0;
    window.addEventListener('webui:hydration-complete', () => {
      window.__streamingCompletions = (window.__streamingCompletions ?? 0) + 1;
    });
  });
});

test('streamed data-ws static hosts woken by parent complex props remain reactive after STREAMING_BOUNDARY_ACTIVATE', async ({
  page,
}) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  const id = randomUUID();
  const response = await page.goto(`/streaming-bootstrap/static-activation.html?id=${id}`);
  expect(response?.ok()).toBe(true);
  const html = await response!.text();
  // Confirm SSR actually emitted data-ws on both scriptless static hosts rendered after <boundary>.
  expect(html).toMatch(/<test-stream-item-list\b[^>]*\bdata-ws\b/);
  expect(html).toMatch(/<test-stream-item-summary\b[^>]*\bdata-ws\b/);

  await page.waitForFunction(() => window.__streamingCompletions === 1);
  await expect(page.locator('[data-ws]')).toHaveCount(0);

  const listItems = page.locator('test-stream-item-list .item');
  const summary = page.locator('test-stream-item-summary .summary');
  await expect(listItems).toHaveText(['Alpha', 'Beta', 'Gamma']);
  await expect(summary).toHaveText('3 items (all)');

  // Clicking the filter button passes new :items and :summary complex props to both woken static hosts.
  await page.locator('test-stream-filter-host .btn-active').click();
  await expect(listItems).toHaveText(['Alpha', 'Gamma']);
  await expect(summary).toHaveText('2 items (active)');

  await page.locator('test-stream-filter-host .btn-all').click();
  await expect(listItems).toHaveText(['Alpha', 'Beta', 'Gamma']);
  await expect(summary).toHaveText('3 items (all)');

  // Both woken static hosts must report $deferredSSR === false and resolve $whenRendered().
  const hostState = await page.evaluate(async () => {
    const parent = document.querySelector('test-stream-filter-host')!;
    const list = parent.shadowRoot!.querySelector('test-stream-item-list') as HTMLElement & {
      $deferredSSR?: boolean;
      $whenRendered(): Promise<void>;
    };
    const sum = parent.shadowRoot!.querySelector('test-stream-item-summary') as HTMLElement & {
      $deferredSSR?: boolean;
      $whenRendered(): Promise<void>;
    };
    await list.$whenRendered();
    await sum.$whenRendered();
    return {
      listDeferred: list.$deferredSSR,
      summaryDeferred: sum.$deferredSSR,
    };
  });
  expect(hostState).toEqual({ listDeferred: false, summaryDeferred: false });
  expect(errors).toEqual([]);
});

test('dormant streamed data-ws static hosts opt out and wake cleanly on setState across initial and later chunks', async ({
  page,
  request,
}) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/static-activation.html?id=${id}&two-stage=1`, {
      waitUntil: 'commit',
    });

    // Wait for first dormant static host to upgrade and finish boundary activation while stream is still open.
    await page.waitForFunction(() => {
      const host = document.querySelector('[data-testid="dormant-a"] test-stream-static');
      return !!customElements.get('test-stream-static') && !!host && !host.hasAttribute('data-ws');
    });
    await expect(page.locator('[data-testid="dormant-a"] test-stream-static p')).toHaveText('Static: Initial A');

    // Release second boundary chunk AFTER test-stream-static is already defined in customElements!
    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
    await expect(page.locator('[data-ws]')).toHaveCount(0);
    await expect(page.locator('[data-testid="dormant-b"] test-stream-static p')).toHaveText('Static: Initial B');

    // Both dormant static hosts must still be dormant before any live write, then wake on setState().
    const preWrite = await page.evaluate(() => {
      const a = document.querySelector('[data-testid="dormant-a"] test-stream-static') as unknown as {
        $h?: boolean;
        $st?: number;
      };
      const b = document.querySelector('[data-testid="dormant-b"] test-stream-static') as unknown as {
        $h?: boolean;
        $st?: number;
      };
      return { aH: a.$h, aSt: a.$st, bH: b.$h, bSt: b.$st };
    });
    expect(preWrite).toEqual({ aH: false, aSt: 1, bH: false, bSt: 1 });

    await page.evaluate(async () => {
      const a = document.querySelector('[data-testid="dormant-a"] test-stream-static') as HTMLElement & {
        setState(s: Record<string, unknown>): void;
        $whenRendered(): Promise<void>;
      };
      const b = document.querySelector('[data-testid="dormant-b"] test-stream-static') as HTMLElement & {
        setState(s: Record<string, unknown>): void;
        $whenRendered(): Promise<void>;
      };
      a.setState({ label: 'Woken A' });
      b.setState({ label: 'Woken B' });
      await a.$whenRendered();
      await b.$whenRendered();
    });

    await expect(page.locator('[data-testid="dormant-a"] test-stream-static p')).toHaveText('Static: Woken A');
    await expect(page.locator('[data-testid="dormant-b"] test-stream-static p')).toHaveText('Static: Woken B');
    expect(errors).toEqual([]);
  } finally {
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});
