// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type CDPSession, type Page } from '@playwright/test';

// Launch Chromium with --expose-gc so V8 major GC and Blink Oilpan GC run
// deterministically alongside CDP HeapProfiler.collectGarbage.
test.use({
  launchOptions: {
    args: [
      '--enable-blink-features=DeclarativeCSSModules',
      '--js-flags=--expose-gc',
    ],
  },
});

async function waitForCollection(
  page: Page,
  cdp: CDPSession,
  bucket: string,
  maxAllowed = 0,
): Promise<{ total: number; alive: number; rounds: number }> {
  const total = await page.evaluate(name => window.__leakHarness.countTotal(name), bucket);
  let alive = total;
  let rounds = 0;

  for (let round = 1; round <= 8; round++) {
    rounds = round;
    // Yield across macrotask + animation frame boundaries so ECMAScript
    // [[KeptAlive]] clears before forcing V8 + Blink unified-heap GC.
    await page.evaluate(
      () =>
        new Promise<void>(resolve => {
          setTimeout(() => {
            requestAnimationFrame(() => {
              (window as unknown as { gc?: () => void }).gc?.();
              setTimeout(() => {
                (window as unknown as { gc?: () => void }).gc?.();
                resolve();
              }, 10);
            });
          }, 0);
        }),
    );
    await cdp.send('HeapProfiler.collectGarbage');
    await page.evaluate(() => {
      (window as unknown as { gc?: () => void }).gc?.();
    });

    alive = await page.evaluate(name => window.__leakHarness.countAlive(name), bucket);
    if (alive <= maxAllowed) break;
  }

  return { total, alive, rounds };
}

test.describe('WeakRef memory-leak gate (--expose-gc)', () => {
  let cdp: CDPSession;

  test.beforeEach(async ({ page }) => {
    await page.goto('/memory-leak/fixture.html');
    await page.waitForFunction(() => {
      const host = document.querySelector('leak-host') as { $ready?: boolean } | null;
      const lazy = document.querySelector('leak-lazy') as { $ready?: boolean } | null;
      return host?.$ready === true && lazy?.$ready === true && window.__leakHarness !== undefined;
    });
    const hasGc = await page.evaluate(
      () => typeof (window as unknown as { gc?: () => void }).gc === 'function',
    );
    expect(hasGc, 'Chromium must run with --js-flags=--expose-gc').toBe(true);
    cdp = await page.context().newCDPSession(page);
  });

  test.afterEach(async ({ page }) => {
    await page.evaluate(() => window.__leakHarness?.reset());
    await cdp.detach();
  });

  test('1. component $destroy() and DOM disconnection (disconnectedCallback) retain zero instances', async ({ page }) => {
    const explicit = await page.evaluate(() =>
      window.__leakHarness.runComponentDestroyScenario(1_000, 'destroy'),
    );
    expect(explicit.mounted).toBe(1_000);
    expect(explicit.tracked).toBe(4_000);

    const explicitGc = await waitForCollection(page, cdp, 'component-destroy');
    expect(
      explicitGc.alive,
      `explicit $destroy() retained ${explicitGc.alive}/${explicitGc.total} WeakRefs`,
    ).toBe(0);

    const disconnected = await page.evaluate(() =>
      window.__leakHarness.runComponentDestroyScenario(1_000, 'disconnect'),
    );
    expect(disconnected.mounted).toBe(1_000);
    expect(disconnected.tracked).toBe(4_000);

    const disconnectGc = await waitForCollection(page, cdp, 'component-disconnect');
    expect(
      disconnectGc.alive,
      `disconnectedCallback retained ${disconnectGc.alive}/${disconnectGc.total} WeakRefs`,
    ).toBe(0);
  });

  test('2. <for> list full replacement and clear (1,200 rows) retain zero old rows or payloads', async ({ page }) => {
    const replaced = await page.evaluate(() =>
      window.__leakHarness.runForReplaceAndClearScenario(1_200),
    );
    expect(replaced.firstBatchMounted).toBe(1_200);
    expect(replaced.secondBatchMounted).toBe(1_200);
    expect(replaced.trackedFirstBatch).toBe(4_800);

    const replaceGc = await waitForCollection(page, cdp, 'for-batch-1');
    expect(
      replaceGc.alive,
      `<for> full replacement retained ${replaceGc.alive}/${replaceGc.total} WeakRefs`,
    ).toBe(0);

    const cleared = await page.evaluate(() => window.__leakHarness.clearForList());
    expect(cleared.remainingRows).toBe(0);
    expect(cleared.trackedSecondBatch).toBe(4_800);

    const clearGc = await waitForCollection(page, cdp, 'for-batch-2');
    expect(
      clearGc.alive,
      `<for> clear retained ${clearGc.alive}/${clearGc.total} WeakRefs`,
    ).toBe(0);
  });

  test('3. <if> branch toggling (1,000 mount/unmount transitions) retains zero subtrees or child components', async ({ page }) => {
    const result = await page.evaluate(() => window.__leakHarness.runIfToggleScenario(500));
    expect(result.toggles).toBe(1_000);
    expect(result.branchNodesRemaining).toBe(0);
    expect(result.tracked).toBe(4_000);

    const gc = await waitForCollection(page, cdp, 'if-toggle');
    expect(
      gc.alive,
      `<if> toggling retained ${gc.alive}/${gc.total} WeakRefs`,
    ).toBe(0);
  });

  test('4. externally held detached DOM elements retain zero event payloads or destroyed component hosts', async ({ page }) => {
    const rowCase = await page.evaluate(() =>
      window.__leakHarness.runDetachedRowEventsScenario(1_000),
    );
    expect(rowCase.heldButtons).toBe(1_000);
    expect(rowCase.trackedPayloads).toBe(2_000);
    expect(rowCase.clicksBeforeClear).toBe(1);
    expect(rowCase.clicksAfterClear).toBe(1);

    const rowGc = await waitForCollection(page, cdp, 'detached-row-events');
    expect(await page.evaluate(() => window.__leakHarness.heldCount())).toBe(1_000);
    expect(
      rowGc.alive,
      `held detached <for> buttons retained ${rowGc.alive}/${rowGc.total} row payloads`,
    ).toBe(0);

    const compCase = await page.evaluate(() =>
      window.__leakHarness.runDetachedComponentEventsScenario(1_000),
    );
    expect(compCase.heldButtons).toBe(1_000);
    expect(compCase.trackedHostsAndPayloads).toBe(2_000);
    expect(compCase.clicksBeforeDestroy).toBe(1);
    expect(compCase.clicksAfterDestroy).toBe(1);

    const compGc = await waitForCollection(page, cdp, 'detached-component-events');
    expect(await page.evaluate(() => window.__leakHarness.heldCount())).toBe(1_000);
    // Verify disconnectedCallback-torn-down button (index 1) also removed its listener.
    expect(await page.evaluate(() => window.__leakHarness.clickHeldAt(1).itemClicks)).toBe(1);
    expect(
      compGc.alive,
      `held detached component buttons retained ${compGc.alive}/${compGc.total} hosts/payloads`,
    ).toBe(0);

    await page.evaluate(() => window.__leakHarness.releaseHeld());
  });

  test('5. w-ref cleanup releases conditional and torn-down element references', async ({ page }) => {
    const toggleRefs = await page.evaluate(() => window.__leakHarness.runWRefToggleScenario(1_000));
    expect(toggleRefs.cycles).toBe(1_000);
    expect(toggleRefs.trackedRefs).toBe(2_000);
    expect(toggleRefs.refsClearedEveryCycle).toBe(true);

    const toggleGc = await waitForCollection(page, cdp, 'wref-toggle');
    expect(
      toggleGc.alive,
      `conditional w-ref cleanup retained ${toggleGc.alive}/${toggleGc.total} WeakRefs`,
    ).toBe(0);

    const teardownRefs = await page.evaluate(() =>
      window.__leakHarness.runWRefComponentTeardownScenario(1_000),
    );
    expect(teardownRefs.mounted).toBe(1_000);
    expect(teardownRefs.trackedRefsAndHosts).toBe(3_000);

    const teardownGc = await waitForCollection(page, cdp, 'wref-teardown');
    expect(
      teardownGc.alive,
      `component teardown w-ref retained ${teardownGc.alive}/${teardownGc.total} WeakRefs`,
    ).toBe(0);
  });

  test('6. lazy region pack and conditional binding release at idle and on bulk unmount', async ({ page }) => {
    const opened = await page.evaluate(() => window.__leakHarness.openSingleLazyAndTrack());
    expect(opened.registered).toBe(true);
    expect(opened.inputWired).toBe(true);
    expect(opened.tracked).toBe(2);

    const closed = await page.evaluate(() => window.__leakHarness.closeSingleLazy());
    expect(closed.inputCleared).toBe(true);

    const singleGc = await waitForCollection(page, cdp, 'lazy-single');
    expect(
      singleGc.alive,
      `lazy region close retained ${singleGc.alive}/${singleGc.total} WeakRefs`,
    ).toBe(0);

    // Verify reopening reuses the compiled lazy module cleanly, then closes again.
    const reopened = await page.evaluate(() => window.__leakHarness.reopenAndCloseSingleLazy());
    expect(reopened.reopened).toBe(true);
    expect(reopened.closedAgain).toBe(true);

    // Bulk unmount 250 active lazy hosts simultaneously.
    const bulk = await page.evaluate(() => window.__leakHarness.runBulkLazyUnmountScenario(250));
    expect(bulk.mounted).toBe(250);
    expect(bulk.tracked).toBe(1_000);

    const bulkGc = await waitForCollection(page, cdp, 'lazy-bulk-unmount');
    expect(
      bulkGc.alive,
      `bulk lazy unmount retained ${bulkGc.alive}/${bulkGc.total} WeakRefs`,
    ).toBe(0);
  });

  test('7. window.__webui.state held by retainSSRState() is garbage-collected once leases settle', async ({ page }) => {
    const result = await page.evaluate(() => window.__leakHarness.runSSRStateLeaseScenario());
    expect(result.visibleWhileLeased).toBe(true);
    expect(result.clearedAfterRelease).toBe(true);
    expect(result.tracked).toBe(2);

    const stateGc = await waitForCollection(page, cdp, 'ssr-state-lease');
    expect(
      stateGc.alive,
      `SSR bootstrap state lease retained ${stateGc.alive}/${stateGc.total} WeakRefs`,
    ).toBe(0);
  });

  test('8. 400 concurrent $whenRendered() and $whenHydrated() waits retain zero roots or closures after disconnect', async ({ page }) => {
    const res = await page.evaluate(() =>
      window.__leakHarness.runRenderAndHydrationWaitsScenario(400),
    );
    expect(res.preMountHydrated).toBe(true);
    expect(res.resolvedWaits).toBe(400);
    expect(res.tracked).toBe(1_303);

    const gc = await waitForCollection(page, cdp, 'when-rendered-hydrated');
    expect(
      gc.alive,
      `concurrent $whenRendered()/$whenHydrated() retained ${gc.alive}/${gc.total} WeakRefs`,
    ).toBe(0);
  });

  test('9. CDP JSEventListeners, DOM Nodes, and JSHeapUsedSize stay bounded after churn cycles', async ({ page }) => {
    await cdp.send('Performance.enable');
    const sampleMetrics = async (): Promise<Record<string, number>> => {
      await cdp.send('HeapProfiler.collectGarbage');
      await page.evaluate(() => (window as unknown as { gc?: () => void }).gc?.());
      await cdp.send('HeapProfiler.collectGarbage');
      const { metrics } = await cdp.send('Performance.getMetrics');
      return Object.fromEntries(metrics.map(m => [m.name, m.value]));
    };

    // Warm up once, then capture post-GC baseline.
    await page.evaluate(() => window.__leakHarness.runIfToggleScenario(50));
    await page.evaluate(() => window.__leakHarness.reset());
    const before = await sampleMetrics();

    // Run 400 mount/unmount cycles of components, <for> rows, and <if> branches.
    await page.evaluate(() => window.__leakHarness.runComponentDestroyScenario(200, 'destroy'));
    await page.evaluate(() => window.__leakHarness.runForReplaceAndClearScenario(200));
    await page.evaluate(() => window.__leakHarness.clearForList());
    await page.evaluate(() => window.__leakHarness.runIfToggleScenario(200));
    await page.evaluate(() => window.__leakHarness.reset());

    const after = await sampleMetrics();
    const listenerDelta = (after.JSEventListeners ?? 0) - (before.JSEventListeners ?? 0);
    const nodeDelta = (after.Nodes ?? 0) - (before.Nodes ?? 0);
    const heapDeltaBytes = (after.JSHeapUsedSize ?? 0) - (before.JSHeapUsedSize ?? 0);

    expect(
      listenerDelta,
      `CDP JSEventListeners grew by ${listenerDelta} after churn (${before.JSEventListeners} -> ${after.JSEventListeners})`,
    ).toBeLessThanOrEqual(4);
    expect(
      nodeDelta,
      `CDP DOM Nodes grew by ${nodeDelta} after churn (${before.Nodes} -> ${after.Nodes})`,
    ).toBeLessThanOrEqual(32);
    expect(
      heapDeltaBytes,
      `CDP JSHeapUsedSize grew by ${heapDeltaBytes} bytes after churn`,
    ).toBeLessThanOrEqual(4 * 1024 * 1024);
  });

  test('10. virtualized <for> inside <if> trims off-viewport SSR rows without pinning them in parent view .n', async ({ page }) => {
    await page.waitForFunction(() => {
      const el = document.querySelector('leak-virtual-if') as { $ready?: boolean } | null;
      return el?.$ready === true;
    });
    const trimmed = await page.evaluate(() => window.__leakHarness.collectTrimmedVirtualSsrRows());
    expect(trimmed.generalTrimmed).toBeGreaterThanOrEqual(20);
    expect(trimmed.leafTrimmed).toBeGreaterThanOrEqual(20);

    const generalGc = await waitForCollection(page, cdp, 'virtual-ssr-general');
    expect(
      generalGc.alive,
      `virtualized general <for> inside <if> pinned ${generalGc.alive}/${generalGc.total} detached SSR rows`,
    ).toBe(0);

    const leafGc = await waitForCollection(page, cdp, 'virtual-ssr-leaf');
    expect(
      leafGc.alive,
      `virtualized leaf <for> inside <if> pinned ${leafGc.alive}/${leafGc.total} detached SSR rows`,
    ).toBe(0);
  });

  test('11. collectI18n(liveIds) releases evicted locale packs, parsed template fragments, and _il leaf prototypes', async ({ page }) => {
    const res = await page.evaluate(() =>
      window.__leakHarness.runI18nCollectScenario(40),
    );
    expect(res.evicted).toBe(40);
    expect(res.keepOk).toBe(true);
    expect(res.tracked).toBe(160);

    const gc = await waitForCollection(page, cdp, 'i18n-collect');
    expect(
      gc.alive,
      `collectI18n() retained ${gc.alive}/${gc.total} WeakRefs (admitted packs / template fragments / _il prototypes)`,
    ).toBe(0);
  });

  test('12. global @window:* and @document:* root and conditional <if> listeners retain zero hosts, subtrees, or CDP listeners', async ({ page }) => {
    await cdp.send('Performance.enable');
    const getListeners = async (): Promise<number> => {
      await cdp.send('HeapProfiler.collectGarbage');
      await page.evaluate(() => (window as unknown as { gc?: () => void }).gc?.());
      await cdp.send('HeapProfiler.collectGarbage');
      const { metrics } = await cdp.send('Performance.getMetrics');
      return metrics.find(m => m.name === 'JSEventListeners')?.value ?? 0;
    };

    const beforeListeners = await getListeners();

    const disconnected = await page.evaluate(() =>
      window.__leakHarness.runGlobalListenersLeakScenario(500),
    );
    expect(disconnected.mounted).toBe(500);
    expect(disconnected.tracked).toBe(1_500);
    expect(disconnected.firedWhileMounted).toBe(1_000);
    // Synchronous disconnect must suppress all global events BEFORE drainDestroy microtask!
    expect(disconnected.firedAfterSyncDisconnect).toBe(1_000);

    const disconnectGc = await waitForCollection(page, cdp, 'global-listeners-disconnect');
    expect(
      disconnectGc.alive,
      `global @window:*/@document:* disconnect retained ${disconnectGc.alive}/${disconnectGc.total} WeakRefs`,
    ).toBe(0);

    const toggled = await page.evaluate(() =>
      window.__leakHarness.runGlobalIfToggleLeakScenario(500),
    );
    expect(toggled.cycles).toBe(500);
    expect(toggled.tracked).toBe(500);
    expect(toggled.firedForClosedIf).toBe(0);
    expect(toggled.firedForRoot).toBe(1);

    const toggleGc = await waitForCollection(page, cdp, 'global-if-toggle');
    expect(
      toggleGc.alive,
      `global <if> listener toggle retained ${toggleGc.alive}/${toggleGc.total} WeakRefs`,
    ).toBe(0);

    const afterListeners = await getListeners();
    expect(
      afterListeners - beforeListeners,
      `CDP JSEventListeners grew after global listener churn (${beforeListeners} -> ${afterListeners})`,
    ).toBeLessThanOrEqual(4);
  });

  test('13. mountedCallback() $signal window listeners and returned cleanup closures retain zero hosts, signals, or payloads', async ({ page }) => {
    const res = await page.evaluate(() =>
      window.__leakHarness.runSignalAndCleanupScenario(500),
    );
    expect(res.mounted).toBe(500);
    expect(res.pingsWhileMounted).toBe(500);
    expect(res.pingsAfterDisconnect).toBe(500);
    expect(res.cleanupsRan).toBe(500);
    expect(res.tracked).toBe(1_500);

    const gc = await waitForCollection(page, cdp, 'signal-cleanup');
    expect(
      gc.alive,
      `$signal + cleanup return retained ${gc.alive}/${gc.total} WeakRefs`,
    ).toBe(0);
  });

  test('14. repeatedly superseded virtual $scrollToIndex render waits release hosts, rows, and continuations on destroy', async ({ page }) => {
    const res = await page.evaluate(() =>
      window.__leakHarness.runVirtualSupersededJumpLeakScenario(25, 12),
    );
    expect(res.mounted).toBe(25);
    expect(res.settledFalse).toBe(300);
    expect(res.tracked).toBeGreaterThanOrEqual(625);

    const gc = await waitForCollection(page, cdp, 'virtual-jump-waits');
    expect(
      gc.alive,
      `superseded virtual $scrollToIndex waits retained ${gc.alive}/${gc.total} WeakRefs`,
    ).toBe(0);
  });
});
