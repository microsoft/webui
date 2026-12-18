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

for (const mode of ['native', 'fallback', 'trusted', 'fallback-trusted'] as const) {
  test(`Light-DOM routed shell hydrates early while inner <boundary defer> slots resolve B -> C -> A + WebUIRouter NDJSON (${mode})`, async ({
    page,
    request,
    browserName,
  }) => {
    const isSimulatedFallback =
      (mode === 'fallback' || mode === 'fallback-trusted') && browserName === 'chromium';
    const trustedTypes = mode === 'trusted' || mode === 'fallback-trusted';
    if (trustedTypes && browserName !== 'chromium') test.skip();
    if (browserName === 'webkit') test.skip();

    if (isSimulatedFallback) {
      await page.addInitScript(() => {
        delete (HTMLTemplateElement.prototype as unknown as Record<string, unknown>).htmlFor;
      });
    }

    const pageErrors: string[] = [];
    const consoleErrors: string[] = [];
    page.on('pageerror', (err) => pageErrors.push(err.message));
    page.on('console', (msg) => {
      if (msg.type() === 'error') consoleErrors.push(msg.text());
    });

    const id = randomUUID();
    const query = new URLSearchParams({ id });
    if (isSimulatedFallback) query.set('simulateNonDpu', '1');
    if (trustedTypes) query.set('trusted', '1');

    try {
      await page.goto(`/streaming-bootstrap/light-routed/?${query.toString()}`, {
        waitUntil: 'commit',
      });

      // 1. EARLY SHELL HYDRATION: <test-light-shell> paints and becomes interactive
      //    WHILE all three inner <boundary defer> slots (A, B, C) are held on their fallbacks!
      await expect(page.getByTestId('light-shell-footer')).toHaveText('Shell Footer');
      await expect(page.getByTestId('light-fb-a')).toHaveText('Loading A...');
      await expect(page.getByTestId('light-fb-b')).toHaveText('Loading B...');
      await expect(page.getByTestId('light-fb-c')).toHaveText('Loading C...');

      await page.waitForFunction(
        () =>
          performance.getEntriesByName('webui:span:0').length === 1 &&
          (window as unknown as { __lightShellHydrateCount?: number }).__lightShellHydrateCount === 1,
      );

      // Zero deferred boundaries have resolved yet, yet the shell button is already interactive!
      const beforeSlots = await page.evaluate(() => ({
        span0: performance.getEntriesByName('webui:span:0')[0]?.startTime ?? -1,
        span1Count: performance.getEntriesByName('webui:span:1').length,
        boundaryCount: performance
          .getEntriesByType('mark')
          .filter((e) => e.name.startsWith('webui:boundary:')).length,
        homeHydrates: (window as unknown as { __lightHomeHydrateCount?: number }).__lightHomeHydrateCount ?? 0,
      }));
      expect(beforeSlots.span0).toBeGreaterThan(0);
      expect(beforeSlots.span1Count).toBe(0);
      expect(beforeSlots.boundaryCount).toBe(0);
      expect(beforeSlots.homeHydrates).toBe(0);

      await page.getByTestId('shell-btn').click();
      await page.getByTestId('shell-btn').click();
      await expect(page.getByTestId('shell-btn')).toHaveText('Shell: 2');
      // Fallbacks A, B, C are still visible while shell is live!
      await expect(page.getByTestId('light-fb-a')).toBeVisible();
      await expect(page.getByTestId('light-fb-b')).toBeVisible();
      await expect(page.getByTestId('light-fb-c')).toBeVisible();

      // 2. OUT-OF-ORDER RESOLUTION: B -> C -> A
      // 2a. Release Slot B FIRST:
      await request.post(`/streaming-bootstrap/light-step?id=${id}&action=slot-b`);
      await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:1').length === 1);
      await expect(page.getByTestId('light-fb-b')).toHaveCount(0);
      await expect(page.getByTestId('light-fb-a')).toBeVisible();
      await expect(page.getByTestId('light-fb-c')).toBeVisible();
      await expect(page.getByTestId('widget-btn-b')).toHaveText('Widget B: 0');
      await page.getByTestId('widget-btn-b').click();
      await expect(page.getByTestId('widget-btn-b')).toHaveText('Widget B: 1');
      // Shell state & listeners untouched, never re-hydrated!
      await page.getByTestId('shell-btn').click();
      await expect(page.getByTestId('shell-btn')).toHaveText('Shell: 3');

      // 2b. Release Slot C SECOND (owner-bound plain HTML inside <test-light-home>):
      await request.post(`/streaming-bootstrap/light-step?id=${id}&action=slot-c`);
      await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:2').length === 1);
      await expect(page.getByTestId('light-fb-c')).toHaveCount(0);
      await expect(page.getByTestId('light-note-text')).toHaveText('Loaded Note C');
      await expect(page.getByTestId('light-fb-a')).toBeVisible();

      // 2c. Release Slot A LAST -> unparks & hydrates <test-light-home> ONCE!
      await request.post(`/streaming-bootstrap/light-step?id=${id}&action=slot-a`);
      await page.waitForFunction(
        () =>
          performance.getEntriesByName('webui:boundary:0').length === 1 &&
          performance.getEntriesByName('webui:span:1').length === 1,
      );
      await expect(page.getByTestId('light-fb-a')).toHaveCount(0);
      await expect(page.getByTestId('widget-btn-a')).toHaveText('Widget A: 0');
      await page.getByTestId('widget-btn-a').click();
      await expect(page.getByTestId('widget-btn-a')).toHaveText('Widget A: 1');

      // <test-light-home> own shell button AND its button inside deferred Slot C are BOTH live!
      await page.getByTestId('page-btn').click();
      await expect(page.getByTestId('page-btn')).toHaveText('Page: 1');
      await page.getByTestId('note-btn').click();
      await expect(page.getByTestId('note-btn')).toHaveText('Note: 1');
      await expect(page.getByTestId('light-home-tail')).toHaveText('After slots');

      // Earlier states preserved (zero double hydration / zero clobbering)!
      await expect(page.getByTestId('widget-btn-b')).toHaveText('Widget B: 1');
      await expect(page.getByTestId('shell-btn')).toHaveText('Shell: 3');

      // 3. Finish stream -> terminal & clean scaffolding teardown
      await request.post(`/streaming-bootstrap/light-step?id=${id}&action=finish`);
      await page.waitForFunction(() => window.__streamingCompletions === 1);

      const timings = await page.evaluate(() => {
        const mark = (name: string): number => performance.getEntriesByName(name)[0]?.startTime ?? -1;
        const order = performance
          .getEntriesByType('mark')
          .map((e) => e.name)
          .filter((name) => name.startsWith('webui:'));
        return {
          shellSpan0Ms: mark('webui:span:0'),
          slotBMs: mark('webui:boundary:1'),
          slotCMs: mark('webui:boundary:2'),
          slotAMs: mark('webui:boundary:0'),
          homeSpan1Ms: mark('webui:span:1'),
          terminalMs: mark('webui:streaming:terminal'),
          order,
          shellHydrateCount: (window as unknown as { __lightShellHydrateCount?: number }).__lightShellHydrateCount,
          homeHydrateCount: (window as unknown as { __lightHomeHydrateCount?: number }).__lightHomeHydrateCount,
        };
      });
      console.log(`[LIGHT-ROUTED-DPU:${mode}:${browserName}]`, JSON.stringify(timings));

      expect(timings.shellHydrateCount).toBe(1);
      expect(timings.homeHydrateCount).toBe(1);
      expect(timings.shellSpan0Ms).toBeLessThan(timings.slotBMs);
      expect(timings.slotBMs).toBeLessThan(timings.slotCMs);
      expect(timings.slotCMs).toBeLessThan(timings.slotAMs);
      expect(timings.slotAMs).toBeLessThanOrEqual(timings.homeSpan1Ms);
      expect(timings.order.indexOf('webui:boundary:0')).toBeLessThan(
        timings.order.indexOf('webui:span:1'),
      );
      expect(timings.homeSpan1Ms).toBeLessThan(timings.terminalMs);

      await expect(
        page.locator('[data-ws], [data-ws-span], [data-ws-enclosing], script[data-webui-boundary], webui-hydrate, template[for]'),
      ).toHaveCount(0);

      // 4. WebUIRouter NDJSON soft navigation: `/` -> `/about` -> `/`
      await page.getByTestId('nav-about').click();
      await expect(page.getByTestId('light-about-title')).toHaveText('About via NDJSON');
      await page.getByTestId('about-btn').click();
      await expect(page.getByTestId('about-btn')).toHaveText('About: 1');
      // Shell survived soft navigation without remounting!
      await expect(page.getByTestId('shell-btn')).toHaveText('Shell: 3');

      await page.getByTestId('nav-home').click();
      await expect(page.getByTestId('light-home-heading')).toHaveText('Home via NDJSON');
      await expect(page.getByTestId('light-fb-a')).toHaveCount(0);
      await expect(page.getByTestId('light-fb-b')).toHaveCount(0);
      await expect(page.getByTestId('light-fb-c')).toHaveCount(0);
      await expect(page.getByTestId('widget-btn-a')).toHaveText('Soft A: 0');
      await expect(page.getByTestId('widget-btn-b')).toHaveText('Soft B: 0');
      await expect(page.getByTestId('light-note-text')).toHaveText('Soft Note C');
      await expect(page.getByTestId('shell-btn')).toHaveText('Shell: 3');

      expect(pageErrors).toEqual([]);
      expect(consoleErrors).toEqual([]);
    } finally {
      await request.post(`/streaming-bootstrap/light-step?id=${id}&action=finish`).catch(() => {});
    }
  });
}

test('host-produced resume(updatable) -> update() -> resumeCurrent() preserves parked Light-DOM owner update', async ({
  page,
  request,
  browserName,
}) => {
  if (browserName === 'webkit') test.skip();

  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });

  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/light-routed/?id=${id}`, { waitUntil: 'commit' });
    await page.waitForFunction(() => performance.getEntriesByName('webui:span:0').length === 1);

    // 1. Commit owner-bound slot-c as updatable while slot-a and slot-b keep <test-light-home> parked:
    await request.post(`/streaming-bootstrap/light-step?id=${id}&action=slot-c-updatable`);
    await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:2').length === 1);
    await expect(page.getByTestId('light-note-text')).toHaveText('Loaded Note C');

    // 2. Push a state update for slot-c while <test-light-home> is still parked:
    await request.post(`/streaming-bootstrap/light-step?id=${id}&action=update-c`);
    await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:2:update').length === 1);

    // 3. Finish remaining slots via real host `session.resumeCurrent(..., 'final')` (emits `stateRef` without delta):
    await request.post(`/streaming-bootstrap/light-step?id=${id}&action=finish`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);

    // <test-light-home> must unpark with the queued update ('Updated Note C'), not revert to 'Loaded Note C'!
    await expect(page.getByTestId('light-note-text')).toHaveText('Updated Note C');
    await page.getByTestId('note-btn').click();
    await expect(page.getByTestId('note-btn')).toHaveText('Note: 1');
    await expect(page.getByTestId('light-note-text')).toHaveText('Updated Note C');

    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  } finally {
    await request.post(`/streaming-bootstrap/light-step?id=${id}&action=finish`).catch(() => {});
  }
});
