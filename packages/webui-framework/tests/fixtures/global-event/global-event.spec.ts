// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('global-event fixture (@window:* & @document:*)', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/global-event/fixture.html');
    await page.waitForFunction(() => {
      const l = document.querySelector('test-global-light');
      const s = document.querySelector('test-global-shadow');
      return Boolean(l?.matches(':defined') && s?.matches(':defined'));
    });
  });

  test('root Light and Shadow global listeners fire with .capture and .passive modifiers and do not collide with @cart:updated', async ({ page }) => {
    const res = await page.evaluate(() => {
      const light = document.querySelector('test-global-light') as unknown as HTMLElement & {
        resizeCount: number;
        visCount: number;
        blurCount: number;
        focusCount: number;
        cartCount: number;
        lastResizePassive: boolean;
        $flush(): void;
      };
      const shadow = document.querySelector('test-global-shadow') as unknown as {
        winCount: number;
        docCount: number;
        lastWinPhase: number;
        lastDocPassive: boolean;
        $flush(): void;
      };

      // Cancelable resize verifies `.passive` ignores preventDefault().
      window.dispatchEvent(new Event('resize', { cancelable: true }));
      document.dispatchEvent(new Event('visibilitychange'));
      // Empty `<if condition="trackBlur" @window:blur>` and text-only empty SSR
      // `<if condition="trackText" @window:focus>{{statusText}}</if>` hydrated true on SSR must already be live.
      window.dispatchEvent(new Event('blur'));
      window.dispatchEvent(new Event('focus'));

      // Custom colon-namespaced event `@cart:updated` fires only on its button, never on window/document.
      window.dispatchEvent(new CustomEvent('cart:updated'));
      document.dispatchEvent(new CustomEvent('cart:updated'));
      const cartAfterGlobal = light.cartCount;
      light.querySelector('.cart-btn')!.dispatchEvent(new CustomEvent('cart:updated'));

      // Shadow root `@window:custom-win.capture` + `@document:custom-doc.passive`
      // Dispatch on a child inside document so capture sees CAPTURING_PHASE (1).
      const probe = document.getElementById('outside-btn')!;
      probe.dispatchEvent(new CustomEvent('custom-win', { bubbles: true, detail: 'w1' }));
      document.dispatchEvent(new CustomEvent('custom-doc', { cancelable: true, detail: 'd1' }));

      light.$flush();
      shadow.$flush();
      return {
        resizeCount: light.resizeCount,
        lastResizePassive: light.lastResizePassive,
        visCount: light.visCount,
        blurCount: light.blurCount,
        focusCount: light.focusCount,
        cartAfterGlobal,
        cartCount: light.cartCount,
        winCount: shadow.winCount,
        lastWinPhase: shadow.lastWinPhase,
        docCount: shadow.docCount,
        lastDocPassive: shadow.lastDocPassive,
      };
    });

    expect(res).toEqual({
      resizeCount: 1,
      lastResizePassive: true,
      visCount: 1,
      blurCount: 1,
      focusCount: 1,
      cartAfterGlobal: 0,
      cartCount: 1,
      winCount: 1,
      lastWinPhase: 1, // Event.CAPTURING_PHASE
      docCount: 1,
      lastDocPassive: true,
    });
    await expect(page.locator('test-global-light .resize-count')).toHaveText('1');
    await expect(page.locator('test-global-light .blur-count')).toHaveText('1');
    await expect(page.locator('test-global-shadow .win-log')).toHaveText('1:w1');
    await expect(page.locator('test-global-shadow .doc-log')).toHaveText('1:d1');
  });

  test('conditional <if> global listeners attach on open, detach on close, and preserve <for> item scope', async ({ page }) => {
    // Initially closed -> Escape and outside click must do nothing.
    await page.keyboard.press('Escape');
    await page.locator('#outside-btn').click();
    await expect(page.locator('test-global-light .escape-count')).toHaveText('0');
    await expect(page.locator('test-global-light .outside-count')).toHaveText('0');

    // Open popover -> Escape dismisses it and detaches listeners.
    await page.locator('test-global-light .toggle-btn').click();
    await expect(page.locator('test-global-light .popover')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('test-global-light .popover')).toHaveCount(0);
    await expect(page.locator('test-global-light .escape-count')).toHaveText('1');

    // Further Escape presses after close must NOT invoke handler.
    await page.keyboard.press('Escape');
    await expect(page.locator('test-global-light .escape-count')).toHaveText('1');

    // Reopen popover -> outside click dismisses it (no duplicate listeners).
    await page.locator('test-global-light .toggle-btn').click();
    await expect(page.locator('test-global-light .popover')).toBeVisible();
    await page.locator('#outside-btn').click();
    await expect(page.locator('test-global-light .popover')).toHaveCount(0);
    await expect(page.locator('test-global-light .outside-count')).toHaveText('1');

    // Empty `<if condition="trackBlur">` toggles off & back on cleanly.
    const blurToggled = await page.evaluate(() => {
      const light = document.querySelector('test-global-light') as unknown as {
        trackBlur: boolean;
        blurCount: number;
        items: Array<{ id: string; label: string; open: boolean }>;
        lastRowKey: string;
        $flush(): void;
      };
      light.trackBlur = false;
      light.$flush();
      window.dispatchEvent(new Event('blur'));
      const afterOff = light.blurCount;

      light.trackBlur = true;
      light.$flush();
      window.dispatchEvent(new Event('blur'));
      const afterOn = light.blurCount;

      // `<for>` row conditional `<if condition="item.open" @document:keydown="{onRowKey(item.id, e)}">`
      light.items = [
        { id: 'a', label: 'Alpha', open: false },
        { id: 'b', label: 'Beta', open: true },
      ];
      light.$flush();
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      const rowKey = light.lastRowKey;

      light.items = [
        { id: 'a', label: 'Alpha', open: false },
        { id: 'b', label: 'Beta', open: false },
      ];
      light.$flush();
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'x', bubbles: true }));
      const rowKeyAfterClose = light.lastRowKey;

      return { afterOff, afterOn, rowKey, rowKeyAfterClose };
    });

    expect(blurToggled).toEqual({
      afterOff: 0,
      afterOn: 1,
      rowKey: 'b:Enter',
      rowKeyAfterClose: 'b:Enter',
    });
  });

  test('disconnect detaches synchronously before drainDestroy, same-turn reconnect restores without duplicates, and connected moves preserve listeners', async ({ page }) => {
    const res = await page.evaluate(() => {
      const light = document.querySelector('test-global-light') as unknown as HTMLElement & {
        open: boolean;
        resizeCount: number;
        escapeCount: number;
        $flush(): void;
      };
      const slotA = document.getElementById('slot-a')!;
      const slotB = document.getElementById('slot-b')!;

      // Open the conditional `<if>` so BOTH root `@window:resize` and `<if @document:keydown>` are active.
      light.open = true;
      light.$flush();

      // 1. Synchronous disconnect: dispatch IMMEDIATELY before microtask drainDestroy runs!
      light.remove();
      window.dispatchEvent(new Event('resize'));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      const duringDetach = { resize: light.resizeCount, esc: light.escapeCount, open: light.open };

      // 2. Same-turn reconnect (cancels queued $destroy): BOTH root and `<if>` listeners MUST re-attach with 0 duplicates!
      slotB.appendChild(light);
      window.dispatchEvent(new Event('resize'));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      light.$flush();
      const afterReconnect = { resize: light.resizeCount, esc: light.escapeCount, open: light.open };

      // 3. Connected move via insertBefore -> listeners stay live with 1 delivery.
      slotA.insertBefore(light, slotA.firstChild);
      window.dispatchEvent(new Event('resize'));
      const afterInsertBefore = light.resizeCount;

      // 4. Connected move via moveBefore (when supported) -> listeners stay live with 1 delivery.
      const moveBefore = (slotB as HTMLElement & { moveBefore?: (n: Node, r: Node | null) => void }).moveBefore;
      if (typeof moveBefore === 'function') {
        moveBefore.call(slotB, light, null);
        window.dispatchEvent(new Event('resize'));
      }
      const afterMoveBefore = light.resizeCount;

      return {
        duringDetach,
        afterReconnect,
        afterInsertBefore,
        afterMoveBefore,
        hadMoveBefore: typeof moveBefore === 'function',
      };
    });

    expect(res.duringDetach).toEqual({ resize: 0, esc: 0, open: true });
    expect(res.afterReconnect).toEqual({ resize: 1, esc: 1, open: false });
    expect(res.afterInsertBefore).toBe(2);
    expect(res.afterMoveBefore).toBe(res.hadMoveBefore ? 3 : 2);
  });

  test('cross-document iframe adoption migrates listeners and inert createHTMLDocument (null defaultView) does not throw', async ({ page }) => {
    const res = await page.evaluate(() => {
      const shadow = document.querySelector('test-global-shadow') as unknown as HTMLElement & {
        winCount: number;
        docCount: number;
      };
      const slotA = document.getElementById('slot-a')!;

      // Create an in-page same-origin iframe.
      const iframe = document.createElement('iframe');
      document.body.appendChild(iframe);
      const iframeDoc = iframe.contentDocument!;
      const iframeWin = iframe.contentWindow! as Window & { CustomEvent: typeof CustomEvent };

      // Move connected host directly into iframe document.
      iframeDoc.body.appendChild(shadow);

      // Old main window/document must NOT trigger the migrated host.
      window.dispatchEvent(new CustomEvent('custom-win', { detail: 'old' }));
      document.dispatchEvent(new CustomEvent('custom-doc', { detail: 'old' }));
      const afterOldDoc = { win: shadow.winCount, doc: shadow.docCount };

      // New iframe window/document MUST trigger the migrated host.
      iframeWin.dispatchEvent(new iframeWin.CustomEvent('custom-win', { detail: 'iframe' }));
      iframeDoc.dispatchEvent(new iframeWin.CustomEvent('custom-doc', { detail: 'iframe' }));
      const afterIframe = { win: shadow.winCount, doc: shadow.docCount };

      // Adopt into an inert HTMLDocument (`defaultView === null`) — must NOT throw!
      const inertDoc = document.implementation.createHTMLDocument('inert');
      inertDoc.body.appendChild(shadow);
      iframeWin.dispatchEvent(new iframeWin.CustomEvent('custom-win', { detail: 'stale' }));
      iframeDoc.dispatchEvent(new iframeWin.CustomEvent('custom-doc', { detail: 'stale' }));
      inertDoc.dispatchEvent(new CustomEvent('custom-doc', { detail: 'inert' }));
      const afterInert = { win: shadow.winCount, doc: shadow.docCount };

      // Move back to main document -> both window and document listeners re-attach cleanly!
      slotA.appendChild(shadow);
      window.dispatchEvent(new CustomEvent('custom-win', { detail: 'back' }));
      document.dispatchEvent(new CustomEvent('custom-doc', { detail: 'back' }));
      const afterReturn = { win: shadow.winCount, doc: shadow.docCount };

      iframe.remove();
      return { afterOldDoc, afterIframe, afterInert, afterReturn };
    });

    expect(res).toEqual({
      afterOldDoc: { win: 0, doc: 0 },
      afterIframe: { win: 1, doc: 1 },
      afterInert: { win: 1, doc: 2 },
      afterReturn: { win: 2, doc: 3 },
    });
  });
});
