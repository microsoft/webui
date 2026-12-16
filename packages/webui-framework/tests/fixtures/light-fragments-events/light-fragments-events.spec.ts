// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('Light DOM w-inline fragments, slots, and host-root event delegation', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/light-fragments-events/fixture.html');
    await expect(page.locator('#list-host')).toHaveJSProperty('$ready', true);
  });

  test('expands w-inline hostless buttons with 0 wrappers, preserves CSS > child combinator, native submit, and w-ref', async ({ page }) => {
    // 0 `<ui-button>` wrapper elements in live DOM!
    await expect(page.locator('ui-button')).toHaveCount(0);
    // `w-inline="host"` keeps `<ui-card class="elevated">` with 0 customElements registration!
    await expect(page.locator('ui-card.elevated')).toHaveCount(1);
    expect(await page.evaluate(() => customElements.get('ui-button'))).toBeUndefined();
    expect(await page.evaluate(() => customElements.get('ui-card'))).toBeUndefined();

    // Direct child combinator `.toolbar > button.ui-btn` matches because `<ui-button>` has 0 wrapper!
    const primaryBtn = page.locator('.toolbar > button.primary-cta');
    await expect(primaryBtn).toHaveCount(1);
    await expect(primaryBtn).toHaveCSS('color', 'rgb(11, 88, 44)');
    await expect(primaryBtn.locator('.ui-btn__icon')).toHaveText('+');
    await expect(primaryBtn.locator('.ui-btn__label')).toHaveText('Save Changes');

    // Second `<ui-button>` uses both named and default slot fallbacks!
    const fallbackBtn = page.locator('.toolbar > button.fallback-cta');
    await expect(fallbackBtn.locator('.ui-btn__icon')).toHaveText('•');
    await expect(fallbackBtn.locator('.ui-btn__label')).toHaveText('Fallback Action');

    // `w-ref="{submitBtn}"` points directly to the native HTMLButtonElement and native `type="submit"` submits `<form>`!
    expect(await page.locator('#list-host').evaluate(el => {
      const host = el as HTMLElement & { submitBtn?: HTMLElement };
      return host.submitBtn?.tagName;
    })).toBe('BUTTON');
    await primaryBtn.click();
    await expect(page.locator('.submitted')).toHaveText('1');
  });

  test('200-row Light DOM list uses 1 host-root click listener + 1 focus.capture listener instead of per-row listeners', async ({ page }) => {
    // Populate 200 rows dynamically and verify root listener count stays constant (3 listeners total: form submit + root click + root focus.capture)
    const listenerCount = await page.locator('#list-host').evaluate(async el => {
      const host = el as HTMLElement & {
        items: Array<{ id: string; label: string }>;
        $root: { listeners?: unknown | unknown[]; repeats: Array<{ instances: Array<{ listeners?: unknown }> }> };
        $whenRendered(): Promise<void>;
      };
      host.items = Array.from({ length: 200 }, (_, i) => ({ id: `row-${i}`, label: `Item ${i}` }));
      await host.$whenRendered();
      const rootListeners = Array.isArray(host.$root.listeners)
        ? host.$root.listeners.length
        : (host.$root.listeners ? 1 : 0);
      const perRowListeners = host.$root.repeats[0].instances.reduce(
        (acc, inst) => acc + (inst.listeners ? 1 : 0),
        0,
      );
      return { rootListeners, perRowListeners };
    });

    expect(listenerCount).toEqual({ rootListeners: 3, perRowListeners: 0 });
    await expect(page.locator('template')).toHaveCount(0);

    // Click row #137 -> handled by the single Light DOM host-root `re` listener!
    await page.locator('.row-trigger[data-row-id="row-137"]').click();
    await expect(page.locator('.selected')).toHaveText('Selected: row-137');

    // Non-bubbling `focus` on row #42 button -> caught by `@focus.capture` on Light DOM host!
    await page.locator('.row-trigger[data-row-id="row-42"]').focus();
    await expect(page.locator('.focused')).toHaveText('row-42');
  });
});
