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

for (const mode of ['native', 'fallback', 'trusted', 'fallback-trusted'] as const) {
  test(`streams Hybrid DPU out-of-order patches, fallbacks, DSD, scriptless HTML, and updates (${mode})`, async ({
    page,
    request,
    browserName,
  }) => {
    const isSimulatedFallback =
      (mode === 'fallback' || mode === 'fallback-trusted') && browserName === 'chromium';
    const trustedTypes = mode === 'trusted' || mode === 'fallback-trusted';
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
      if (!isSimulatedFallback && browserName === 'chromium') {
        expect(loadedFallback).toBe(false);
      } else {
        expect(loadedFallback).toBe(true);
      }
    } finally {
      await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
    }
  });
}

test('adopts two coalesced interactive patches in wire order after coordinator installation on non-DPU fallback', async ({
  page,
  request,
  browserName,
}) => {
  if (browserName === 'webkit') test.skip();
  const isSimulatedFallback = browserName === 'chromium';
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

  try {
    await page.goto(`/streaming-bootstrap/dpu.html?${query.toString()}`, { waitUntil: 'commit' });
    await expect(page.getByTestId('shell-footer')).toHaveText('Shell painted immediately');
    // Wait until the coordinator has defined `<webui-hydrate>` BEFORE sending coalesced patches.
    await page.waitForFunction(() => !!customElements.get('webui-hydrate'));

    // Deliver fast-counter + slow-parent + update(0) in ONE coalesced chunk!
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=coalesced`);
    await page.waitForFunction(
      () =>
        performance.getEntriesByName('webui:boundary:2').length === 1 &&
        performance.getEntriesByName('webui:boundary:0:update').length === 1,
    );
    await expect(page.locator('[data-testid="slot-2"] test-stream-counter button')).toHaveText('Fast: 10');
    await expect(page.locator('[data-testid="slot-0"] test-stream-parent button')).toHaveText('Nested: 5');

    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  } finally {
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
  }
});

test('in-order streaming on non-DPU browsers never fetches the optional DPU fallback chunk', async ({
  page,
  request,
  browserName,
}) => {
  if (browserName === 'webkit') test.skip();
  if (browserName === 'chromium') {
    await page.addInitScript(() => {
      delete (HTMLTemplateElement.prototype as unknown as Record<string, unknown>).htmlFor;
    });
  }

  let fallbackRequested = false;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  await page.route('**/streaming-dpu-fallback*.js', (route) => {
    fallbackRequested = true;
    return route.abort();
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });

  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/fixture.html?id=${id}`, { waitUntil: 'commit' });
    await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:0').length === 1);
    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
    expect(fallbackRequested).toBe(false);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  } finally {
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});

test('fallback attaches nested declarative shadow roots and forwards shadowrootreferencetarget', async ({
  page,
  request,
  browserName,
}) => {
  if (browserName === 'webkit') test.skip();
  const isSimulatedFallback = browserName === 'chromium';
  if (isSimulatedFallback) {
    await page.addInitScript(() => {
      delete (HTMLTemplateElement.prototype as unknown as Record<string, unknown>).htmlFor;
    });
  }
  await page.addInitScript(() => {
    const calls: Array<{ id: string; options: ShadowRootInit & { referenceTarget?: string } }> = [];
    const orig = Element.prototype.attachShadow;
    Element.prototype.attachShadow = function (init: ShadowRootInit) {
      calls.push({ id: this.id, options: { ...init } as ShadowRootInit & { referenceTarget?: string } });
      return orig.call(this, init);
    };
    (window as unknown as Record<string, unknown>).__attachShadowCalls = calls;
  });

  const id = randomUUID();
  const query = new URLSearchParams({ id });
  if (isSimulatedFallback) query.set('simulateNonDpu', '1');

  try {
    await page.goto(`/streaming-bootstrap/dpu.html?${query.toString()}`, { waitUntil: 'commit' });
    await expect(page.getByTestId('shell-footer')).toHaveText('Shell painted immediately');
    // Trigger lazy fallback load via one real patch first so the observer is active.
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=fast-counter`);
    await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:2').length === 1);

    // Inject a marker + nested unscripted DSD patch carrying `shadowrootreferencetarget`
    // directly into the live document while the fallback observer is active.
    const result = await page.evaluate(async () => {
      const hostWrap = document.createElement('div');
      hostWrap.appendChild(document.createComment('?marker name="wb99"'));
      document.body.appendChild(hostWrap);

      const tpl = document.createElement('template');
      tpl.setAttribute('for', 'wb99');
      const outer = document.createElement('div');
      outer.id = 'outer-dsd';
      const outerTpl = document.createElement('template');
      outerTpl.setAttribute('shadowrootmode', 'open');
      const inner = document.createElement('div');
      inner.id = 'inner-dsd';
      const innerTpl = document.createElement('template');
      innerTpl.setAttribute('shadowrootmode', 'open');
      innerTpl.setAttribute('shadowrootreferencetarget', 'target-input');
      const input = document.createElement('input');
      input.id = 'target-input';
      innerTpl.content.appendChild(input);
      inner.appendChild(innerTpl);
      outerTpl.content.appendChild(inner);
      outer.appendChild(outerTpl);
      tpl.content.appendChild(outer);

      // Append template followed by a sibling so the fallback knows `</template>` is complete.
      const sentinel = document.createElement('span');
      document.body.append(tpl, sentinel);
      await new Promise((r) => setTimeout(r, 20));

      const adoptedOuter = hostWrap.querySelector('#outer-dsd');
      const adoptedInner = adoptedOuter?.shadowRoot?.querySelector('#inner-dsd');
      const adoptedInput = adoptedInner?.shadowRoot?.querySelector('#target-input');
      const calls = (window as unknown as {
        __attachShadowCalls: Array<{ id: string; options: ShadowRootInit & { referenceTarget?: string } }>;
      }).__attachShadowCalls;
      return {
        hasOuter: !!adoptedOuter?.shadowRoot,
        hasInner: !!adoptedInner?.shadowRoot,
        hasInput: !!adoptedInput,
        innerRefTarget: calls.find((c) => c.id === 'inner-dsd')?.options.referenceTarget ?? null,
      };
    });

    expect(result).toEqual({
      hasOuter: true,
      hasInner: true,
      hasInput: true,
      innerRefTarget: 'target-input',
    });
  } finally {
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
  }
});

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

test('non-DPU fallback holds mid-element scriptless chunk splits until </template>\\n closes without truncation', async ({
  page,
  request,
  browserName,
}) => {
  if (browserName === 'webkit') test.skip();
  const isSimulatedFallback = browserName === 'chromium';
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

  try {
    await page.goto(`/streaming-bootstrap/dpu.html?${query.toString()}`, { waitUntil: 'commit' });
    await expect(page.getByTestId('shell-footer')).toHaveText('Shell painted immediately');

    // First half of `<template for="wb1"><p data-testid="note-body">Split ` arrives without `</template>\n`.
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=scriptless-split-1`);
    // Wait briefly to confirm fallback does NOT prematurely tear down the fallback or detach mid-element.
    await page.waitForTimeout(40);
    await expect(page.getByTestId('fb-1')).toBeVisible();

    // Second half `across TCP chunks</p></template>\n` closes the template atomically.
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=scriptless-split-2`);
    await expect(page.getByTestId('note-body')).toHaveText('Split across TCP chunks');
    await expect(page.getByTestId('fb-1')).toHaveCount(0);

    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    await expect(page.locator('template[for]')).toHaveCount(0);
  } finally {
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
  }
});

test('non-DPU fallback stays stopped on halt during chunk load and during initial adoption scan', async ({
  page,
  request,
  browserName,
}) => {
  if (browserName === 'webkit') test.skip();
  const isSimulatedFallback = browserName === 'chromium';

  const setupPage = async () => {
    await page.addInitScript((simulate: boolean) => {
      if (simulate) {
        delete (HTMLTemplateElement.prototype as unknown as Record<string, unknown>).htmlFor;
      }
      const NativeMO = window.MutationObserver;
      let activeObservers = 0;
      let createdObservers = 0;
      const tracked = new WeakSet<MutationObserver>();
      const live = new Set<MutationObserver>();
      (window as unknown as { __moStats: () => { created: number; active: number } }).__moStats = () => ({
        created: createdObservers,
        active: activeObservers,
      });
      window.MutationObserver = class TrackedMO extends NativeMO {
        constructor(cb: MutationCallback) {
          super(cb);
          const stack = new Error().stack ?? '';
          if (!stack.includes('InjectedScript')) {
            tracked.add(this);
            createdObservers++;
          }
        }
        override observe(target: Node, options?: MutationObserverInit): void {
          if (tracked.has(this) && !live.has(this)) {
            live.add(this);
            activeObservers++;
          }
          super.observe(target, options);
        }
        override disconnect(): void {
          if (tracked.has(this) && live.delete(this)) activeObservers--;
          super.disconnect();
        }
      } as typeof MutationObserver;
    }, isSimulatedFallback);
  };

  // Case 1: stream halts while streaming-dpu-fallback.js import is in flight.
  await setupPage();
  const consoleErrors1: string[] = [];
  const onConsole1 = (msg: { type: () => string; text: () => string }) => {
    if (msg.type() === 'error') consoleErrors1.push(msg.text());
  };
  page.on('console', onConsole1);
  const gate1 = Promise.withResolvers<void>();
  let fallbackUrl1 = '';
  await page.route('**/streaming-dpu-fallback*.js', async (route) => {
    fallbackUrl1 = route.request().url();
    await gate1.promise;
    await route.continue().catch(() => {});
  });
  const id1 = randomUUID();
  const query1 = new URLSearchParams({ id: id1 });
  if (isSimulatedFallback) query1.set('simulateNonDpu', '1');
  try {
    await page.goto(`/streaming-bootstrap/dpu.html?${query1.toString()}`, { waitUntil: 'commit' });
    await expect(page.getByTestId('shell-footer')).toHaveText('Shell painted immediately');
    await page.waitForFunction(() => !!customElements.get('webui-hydrate'));

    // Trigger lazy fallback import with wb2 while the fallback chunk is gated.
    await request.post(`/streaming-bootstrap/dpu-step?id=${id1}&action=fast-counter`);
    await expect.poll(() => fallbackUrl1).not.toBe('');

    // Overflow MAX_REPLAY_RECORDS (4096) while paused so the coordinator halts before import resolves.
    const beforeHaltStats = await page.evaluate(() => {
      for (let i = 0; i < 4097; i++) {
        const s = document.createElement('script');
        s.setAttribute('data-webui-boundary', '');
        s.textContent = `[${i + 10},2,0,{"count":${i}}]`;
        const h = document.createElement('webui-hydrate');
        document.body.append(s, h);
      }
      return (window as unknown as { __moStats: () => { created: number; active: number } }).__moStats();
    });
    await expect.poll(() => consoleErrors1.some((m) => m.includes('queued boundaries exceed 4096'))).toBe(true);
    expect(beforeHaltStats.active).toBe(0);

    // Release the fallback chunk and synchronize on its module evaluation + import `.then()` continuation.
    const fallbackResponse1 = page.waitForResponse((res) => res.url() === fallbackUrl1 && res.ok());
    gate1.resolve();
    await fallbackResponse1;
    const afterReleaseStats = await page.evaluate(async (url: string) => {
      await import(url);
      await new Promise<void>((r) => setTimeout(r, 0));
      return (window as unknown as { __moStats: () => { created: number; active: number } }).__moStats();
    }, fallbackUrl1);
    expect(afterReleaseStats.created).toBe(beforeHaltStats.created);
    expect(afterReleaseStats.active).toBe(0);
    await expect(page.locator('template[for="wb2"]')).toHaveCount(1);
    await expect(page.locator('[data-testid="slot-2"] test-stream-counter')).toHaveCount(0);
  } finally {
    page.off('console', onConsole1);
    gate1.resolve();
    await page.unroute('**/streaming-dpu-fallback*.js');
    await request.post(`/streaming-bootstrap/dpu-step?id=${id1}&action=finish`);
  }

  // Case 2: stream is live when import resolves, then initial adoption hits MAX_REPLAY_RECORDS synchronously.
  const consoleErrors2: string[] = [];
  const onConsole2 = (msg: { type: () => string; text: () => string }) => {
    if (msg.type() === 'error') consoleErrors2.push(msg.text());
  };
  page.on('console', onConsole2);
  const gate2 = Promise.withResolvers<void>();
  let fallbackUrl2 = '';
  await page.route('**/streaming-dpu-fallback*.js', async (route) => {
    fallbackUrl2 = route.request().url();
    await gate2.promise;
    await route.continue().catch(() => {});
  });
  const id2 = randomUUID();
  const query2 = new URLSearchParams({ id: id2 });
  if (isSimulatedFallback) query2.set('simulateNonDpu', '1');
  try {
    await page.goto(`/streaming-bootstrap/dpu.html?${query2.toString()}`, { waitUntil: 'commit' });
    await expect(page.getByTestId('shell-footer')).toHaveText('Shell painted immediately');
    await page.waitForFunction(() => !!customElements.get('webui-hydrate'));

    // Queue wb2 (interactive) followed by wb1 (scriptless) while fallback import is gated.
    await request.post(`/streaming-bootstrap/dpu-step?id=${id2}&action=fast-counter`);
    await expect.poll(() => fallbackUrl2).not.toBe('');
    await request.post(`/streaming-bootstrap/dpu-step?id=${id2}&action=scriptless-note`);
    await expect(page.locator('template[for="wb1"]')).toHaveCount(1);

    // Fill the replay buffer to exact capacity (4096) so the stream stays live until wb2's <webui-hydrate> is #4097.
    const beforeReleaseStats = await page.evaluate(() => {
      for (let i = 0; i < 4096; i++) {
        const s = document.createElement('script');
        s.setAttribute('data-webui-boundary', '');
        s.textContent = `[${i + 10},2,0,{"count":${i}}]`;
        const h = document.createElement('webui-hydrate');
        document.body.append(s, h);
      }
      return (window as unknown as { __moStats: () => { created: number; active: number } }).__moStats();
    });
    expect(consoleErrors2.some((m) => m.includes('queued boundaries exceed 4096'))).toBe(false);

    gate2.resolve();
    // Wait deterministically for wb2 adoption to trigger the replay-limit halt.
    await expect.poll(() => consoleErrors2.some((m) => m.includes('queued boundaries exceed 4096'))).toBe(true);
    await expect(page.locator('template[for="wb2"]')).toHaveCount(0);
    await expect(page.locator('[data-testid="slot-2"] test-stream-counter')).toHaveCount(1);

    // Halt during wb2 adoption must have created & disconnected the fallback observer and stopped before wb1.
    const stats = await page.evaluate(() =>
      (window as unknown as { __moStats: () => { created: number; active: number } }).__moStats(),
    );
    expect(stats.created).toBeGreaterThan(beforeReleaseStats.created);
    expect(stats.active).toBe(0);
    await expect(page.getByTestId('fb-1')).toBeVisible();
    await expect(page.locator('template[for="wb1"]')).toHaveCount(1);
    await expect(page.getByTestId('note-body')).toHaveCount(0);

    // Appending another template after the halt must arrive unadopted with 0 active observers.
    await request.post(`/streaming-bootstrap/dpu-step?id=${id2}&action=slow-parent`);
    await expect(page.locator('template[for="wb0"]')).toHaveCount(1);
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => r())));
    await expect(page.getByTestId('fb-0')).toBeVisible();
    await expect(page.locator('template[for="wb0"]')).toHaveCount(1);
  } finally {
    page.off('console', onConsole2);
    gate2.resolve();
    await page.unroute('**/streaming-dpu-fallback*.js');
    await request.post(`/streaming-bootstrap/dpu-step?id=${id2}&action=finish`);
  }
});

test('non-DPU fallback preserves placeholder when fragment preparation throws and tears down standalone observer', async ({
  page,
  request,
  browserName,
}) => {
  if (browserName === 'webkit') test.skip();
  const isSimulatedFallback = browserName === 'chromium';

  await page.addInitScript((simulate: boolean) => {
    if (simulate) {
      delete (HTMLTemplateElement.prototype as unknown as Record<string, unknown>).htmlFor;
    }
    const NativeMO = window.MutationObserver;
    let activeObservers = 0;
    let createdObservers = 0;
    const tracked = new WeakSet<MutationObserver>();
    const live = new Set<MutationObserver>();
    (window as unknown as { __moStats: () => { created: number; active: number } }).__moStats = () => ({
      created: createdObservers,
      active: activeObservers,
    });
    window.MutationObserver = class TrackedMO extends NativeMO {
      constructor(cb: MutationCallback) {
        super(cb);
        const stack = new Error().stack ?? '';
        if (!stack.includes('InjectedScript')) {
          tracked.add(this);
          createdObservers++;
        }
      }
      override observe(target: Node, options?: MutationObserverInit): void {
        if (tracked.has(this) && !live.has(this)) {
          live.add(this);
          activeObservers++;
        }
        super.observe(target, options);
      }
      override disconnect(): void {
        if (tracked.has(this) && live.delete(this)) activeObservers--;
        super.disconnect();
      }
    } as typeof MutationObserver;
  }, isSimulatedFallback);

  // Grab the built fallback chunk URL via a quick streamed DPU load first.
  let fallbackUrl = '';
  const id = randomUUID();
  const query = new URLSearchParams({ id });
  if (isSimulatedFallback) query.set('simulateNonDpu', '1');
  page.on('response', (res) => {
    if (res.url().includes('streaming-dpu-fallback') && res.url().endsWith('.js')) {
      fallbackUrl = res.url();
    }
  });
  try {
    await page.goto(`/streaming-bootstrap/dpu.html?${query.toString()}`, { waitUntil: 'commit' });
    await expect(page.getByTestId('shell-footer')).toHaveText('Shell painted immediately');
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=scriptless-note`);
    await expect(page.getByTestId('note-body')).toBeVisible();
    await expect.poll(() => fallbackUrl).not.toBe('');
  } finally {
    await request.post(`/streaming-bootstrap/dpu-step?id=${id}&action=finish`);
  }

  // Case 1: prepareFragment throws (invalid shadowrootmode on <input> cannot host a ShadowRoot)
  // — placeholder fallback DOM must remain intact rather than being deleted first.
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));
  await page.setContent(
    '<!DOCTYPE html><html><body>' +
    '<div id="slot"><!--?start name="wb0"--><span id="fb0">Keep fallback</span><!--?end--></div>' +
    '<div id="slot1"><!--?start name="wb1"--><span id="fb1">Old 1</span><!--?end--></div>' +
    '</body></html>',
  );
  const res1 = await page.evaluate(async (url: string) => {
    const mod = await import(url) as {
      installDpuFallback: (setImportMap?: unknown, onRegister?: (d: (f?: boolean) => void) => boolean | void) => readonly [(f?: boolean) => void, () => void];
    };
    const [disconnect, flush] = mod.installDpuFallback(undefined, () => true);
    const bad = document.createElement('template');
    bad.setAttribute('for', 'wb0');
    // <input> cannot host a ShadowRoot: attachShadow throws NotSupportedError inside prepareFragment.
    const inp = document.createElement('input');
    const badShadow = document.createElement('template');
    badShadow.setAttribute('shadowrootmode', 'open');
    inp.appendChild(badShadow);
    bad.content.appendChild(inp);
    document.body.appendChild(bad);
    document.body.appendChild(document.createTextNode('\n'));
    let threw = false;
    try {
      flush();
    } catch {
      threw = true;
    }
    const fb0AfterBad = document.getElementById('fb0')?.textContent ?? null;

    // A subsequent valid patch still applies cleanly after the failed one.
    const good = document.createElement('template');
    good.setAttribute('for', 'wb1');
    const okSpan = document.createElement('span');
    okSpan.id = 'ok1';
    okSpan.textContent = 'Patched 1';
    good.content.appendChild(okSpan);
    document.body.appendChild(good);
    document.body.appendChild(document.createTextNode('\n'));
    flush();
    const ok1 = document.getElementById('ok1')?.textContent ?? null;
    disconnect();
    return { threw, fb0AfterBad, ok1 };
  }, fallbackUrl);
  expect(res1.threw).toBe(true);
  expect(res1.fb0AfterBad).toBe('Keep fallback');
  expect(res1.ok1).toBe('Patched 1');

  // Case 2: standalone installDpuFallback() tears down its MutationObserver on DOMContentLoaded
  // (while loading) and immediately after sweeping (when readyState !== 'loading').
  await page.setContent(
    '<!DOCTYPE html><html><body>' +
    '<div id="slot"><!--?start name="wb0"--><span id="fb">Old</span><!--?end--></div>' +
    '</body></html>',
  );
  const res2 = await page.evaluate(async (url: string) => {
    const mod = await import(url) as {
      installDpuFallback: () => readonly [(f?: boolean) => void, () => void];
    };
    let state = 'loading';
    Object.defineProperty(document, 'readyState', { configurable: true, get: () => state });
    const stats = (window as unknown as { __moStats: () => { created: number; active: number } }).__moStats;
    const beforeLoading = stats();
    mod.installDpuFallback();
    const whileLoading = stats();
    const tpl = document.createElement('template');
    tpl.setAttribute('for', 'wb0');
    const span = document.createElement('span');
    span.id = 'patched-loading';
    span.textContent = 'Standalone Loading OK';
    tpl.content.appendChild(span);
    document.body.appendChild(tpl);
    state = 'interactive';
    document.dispatchEvent(new Event('DOMContentLoaded'));
    const afterDcl = stats();
    const patchedLoading = document.getElementById('patched-loading')?.textContent ?? null;

    // Already-loaded standalone install sweeps and disconnects synchronously.
    document.body.innerHTML =
      '<div id="slot2"><!--?start name="wb1"--><span id="fb2">Old 2</span><!--?end--></div>' +
      '<template for="wb1"><span id="patched-complete">Standalone Complete OK</span></template>\n';
    state = 'complete';
    mod.installDpuFallback();
    const afterComplete = stats();
    return {
      beforeLoading,
      whileLoading,
      afterDcl,
      afterComplete,
      patchedLoading,
      patchedComplete: document.getElementById('patched-complete')?.textContent ?? null,
      templatesLeft: document.querySelectorAll('template[for]').length,
    };
  }, fallbackUrl);
  expect(res2.whileLoading.active).toBe(1);
  expect(res2.patchedLoading).toBe('Standalone Loading OK');
  expect(res2.afterDcl.active).toBe(0);
  expect(res2.patchedComplete).toBe('Standalone Complete OK');
  expect(res2.afterComplete.created).toBeGreaterThan(res2.afterDcl.created);
  expect(res2.afterComplete.active).toBe(0);
  expect(res2.templatesLeft).toBe(0);
});
