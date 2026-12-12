// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import { randomUUID } from 'node:crypto';
import type { StreamingFixtureAssets } from '@microsoft/webui-test-support/fixture-streaming';

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    window.__streamingCompletions = 0;
    window.addEventListener('webui:hydration-complete', () => {
      window.__streamingCompletions = (window.__streamingCompletions ?? 0) + 1;
    });
  });
});

for (const mode of ['native', 'fallback', 'trusted'] as const) {
  test(`streams Hybrid DPU out-of-order patches, fallbacks, DSD, scriptless HTML, and updates (${mode})`, async ({
    page,
    request,
    browserName,
  }) => {
    const isSimulatedFallback = mode === 'fallback' && browserName === 'chromium';
    const trustedTypes = mode === 'trusted';
    if (trustedTypes && browserName !== 'chromium') test.skip();
    // Windows Playwright WebKit's curl backend buffers open chunked HTTP
    // responses until EOF; WebKit's full out-of-order fallback path is verified
    // end-to-end by the `immediate=1` test below.
    if (browserName === 'webkit') test.skip();

    if (isSimulatedFallback) {
      await page.addInitScript(() => {
        delete (HTMLTemplateElement.prototype as unknown as Record<string, unknown>).htmlFor;
      });
    }

    const scripts: string[] = [];
    const pageErrors: string[] = [];
    const consoleErrors: string[] = [];
    page.on('request', (req) => {
      if (req.resourceType() === 'script') scripts.push(new URL(req.url()).pathname);
    });
    page.on('pageerror', (err) => pageErrors.push(err.message));
    page.on('console', (msg) => {
      if (msg.type() === 'error') consoleErrors.push(msg.text());
    });

    const id = randomUUID();
    const query = new URLSearchParams({ id });
    if (isSimulatedFallback) query.set('simulateNonDpu', '1');
    if (trustedTypes) query.set('trusted', '1');

    try {
      await page.goto(`/streaming-bootstrap/dpu.html?${query.toString()}`, { waitUntil: 'commit' });

      // Full shell + fallbacks + footer paint immediately while all 3 boundaries are still deferred!
      await expect(page.getByTestId('shell-footer')).toHaveText('Shell painted immediately');
      await expect(page.getByTestId('fb-0')).toHaveText('Loading parent: initial');
      await expect(page.getByTestId('fb-1')).toHaveText('Loading note...');
      await expect(page.locator('[data-testid="slot-2"] test-stream-counter')).toHaveCount(0);

      // 1. Release boundary 2 (fast-counter, <?marker name="wb2">) FIRST — out of order!
      await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=fast-counter`);
      await page.waitForFunction(
        () => performance.getEntriesByName('webui:boundary:2').length === 1 && !!customElements.get('test-stream-counter'),
      );
      await expect(page.locator('[data-testid="slot-2"] test-stream-counter button')).toHaveText('Fast: 10');
      await expect(page.locator('[data-testid="slot-2"] test-stream-counter button')).toHaveCSS(
        'color',
        'rgb(17, 34, 51)',
      );
      // Clicking boundary 2 works interactively BEFORE boundary 0 or 1 arrive!
      await page.locator('[data-testid="slot-2"] test-stream-counter button').click();
      await expect(page.locator('[data-testid="slot-2"] test-stream-counter button')).toHaveText('Fast: 11');
      // Fallbacks 0 and 1 are still visible while 0 and 1 remain deferred.
      await expect(page.getByTestId('fb-0')).toBeVisible();
      await expect(page.getByTestId('fb-1')).toBeVisible();

      // 2. Release boundary 1 (scriptless pure HTML, <?start name="wb1">...<?end>) SECOND!
      await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=scriptless-note`);
      await expect(page.getByTestId('note-body')).toHaveText('Patched out of order');
      await expect(page.getByTestId('fb-1')).toHaveCount(0);
      await expect(page.getByTestId('fb-0')).toBeVisible();

      // 3. Release boundary 0 (slow-parent with nested DSD + inline data-ws-style + Updatable update count=5) LAST!
      await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=slow-parent`);
      await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:0:update').length === 1);
      await expect(page.getByTestId('fb-0')).toHaveCount(0);
      await expect(page.locator('[data-testid="slot-0"] test-stream-parent button')).toHaveText('Nested: 5');
      await expect(page.locator('[data-testid="slot-0"] test-stream-parent button')).toHaveCSS(
        'color',
        'rgb(17, 34, 51)',
      );
      await page.locator('[data-testid="slot-0"] test-stream-parent button').click();
      await expect(page.locator('[data-testid="slot-0"] test-stream-parent button')).toHaveText('Nested: 6');

      // 4. Finish stream (emit terminal + </body></html>) and verify clean completion.
      await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
      await page.waitForFunction(() => window.__streamingCompletions === 1);

      expect(pageErrors).toEqual([]);
      expect(consoleErrors).toEqual([]);
      await expect(
        page.locator('[data-ws], [data-ws-style], script[data-webui-boundary], webui-hydrate, template[for]'),
      ).toHaveCount(0);

      // Verify zero fallback chunk requests on native Chromium DPU, and lazy load when non-DPU.
      const loadedFallback = scripts.some((s) => s.includes('streaming-dpu-fallback'));
      if (mode !== 'fallback' && browserName === 'chromium') {
        expect(loadedFallback).toBe(false);
      } else {
        expect(loadedFallback).toBe(true);
      }
    } finally {
      await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
    }
  });
}

test('hydrates out-of-order patches when streaming.js loads late after response completion', async ({
  page,
  request,
  browserName,
}) => {
  const assets: StreamingFixtureAssets = await (await request.get('/streaming-bootstrap/assets')).json();
  const scripts: string[] = [];
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  page.on('request', (req) => {
    if (req.resourceType() === 'script') scripts.push(new URL(req.url()).pathname);
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });

  const gate = Promise.withResolvers<void>();
  await page.route(`**${assets.coordinator.src}`, async (route) => {
    await gate.promise;
    await route.continue();
  });

  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/dpu.html?id=${id}&immediate=1`, { waitUntil: 'domcontentloaded' });
    // Release streaming.js ONLY AFTER all out-of-order patches + terminal are already in the DOM!
    gate.resolve();
    await page.waitForFunction(() => window.__streamingCompletions === 1);

    await expect(page.getByTestId('fb-0')).toHaveCount(0);
    await expect(page.getByTestId('fb-1')).toHaveCount(0);
    await expect(page.locator('[data-testid="slot-2"] test-stream-counter button')).toHaveText('Fast: 10');
    await expect(page.locator('[data-testid="slot-2"] test-stream-counter button')).toHaveCSS('color', 'rgb(17, 34, 51)');
    await page.locator('[data-testid="slot-2"] test-stream-counter button').click();
    await expect(page.locator('[data-testid="slot-2"] test-stream-counter button')).toHaveText('Fast: 11');
    await expect(page.getByTestId('note-body')).toHaveText('Patched out of order');
    await expect(page.locator('[data-testid="slot-0"] test-stream-parent button')).toHaveText('Nested: 5');
    await expect(page.locator('[data-testid="slot-0"] test-stream-parent button')).toHaveCSS('color', 'rgb(17, 34, 51)');
    await page.locator('[data-testid="slot-0"] test-stream-parent button').click();
    await expect(page.locator('[data-testid="slot-0"] test-stream-parent button')).toHaveText('Nested: 6');
    await expect(
      page.locator('[data-ws], [data-ws-style], script[data-webui-boundary], webui-hydrate, template[for]'),
    ).toHaveCount(0);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(scripts.some((s) => s.includes('streaming-dpu-fallback'))).toBe(browserName !== 'chromium');
  } finally {
    gate.resolve();
  }
});
