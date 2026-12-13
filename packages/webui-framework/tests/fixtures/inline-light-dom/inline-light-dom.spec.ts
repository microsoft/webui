// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('compile-time inlined scriptless Light DOM leaves', () => {
  test('hydrates, applies CSS, preserves shadowed-absent attrs, and updates reactively without customElements.define for leaves', async ({ page }) => {
    const warnings: string[] = [];
    const errors: string[] = [];
    page.on('console', (msg) => {
      if (msg.type() === 'warning') warnings.push(msg.text());
    });
    page.on('pageerror', (error) => errors.push(error.message));

    await page.goto('/inline-light-dom/fixture.html');
    const host = page.locator('#host');
    await expect(host).toHaveJSProperty('$ready', true);

    const registration = await page.evaluate(() => {
      const webui = Reflect.get(window, '__webui') as
        | { templates?: Record<string, unknown> }
        | undefined;
      return {
        hostDefined: customElements.get('inline-light-host') !== undefined,
        checkDefined: customElements.get('inline-leaf-check') !== undefined,
        badgeDefined: customElements.get('inline-leaf-badge') !== undefined,
        linkDefined: customElements.get('inline-leaf-link') !== undefined,
        templateKeys: Object.keys(webui?.templates ?? {}).sort(),
      };
    });

    expect(registration).toEqual({
      hostDefined: true,
      checkDefined: false,
      badgeDefined: false,
      linkDefined: false,
      templateKeys: ['inline-light-host'],
    });

    // Outer leaf tags and their CSS stylesheets are preserved.
    await expect(page.locator('inline-leaf-badge').first()).toHaveCSS('color', 'rgb(11, 87, 208)');
    await expect(page.locator('inline-leaf-link .leaf-anchor').first()).toHaveCSS('color', 'rgb(25, 135, 84)');

    // Row 1 has no `url`: `href` stays shadowed-absent (must NOT leak global `href`).
    const row1Link = page.locator('li[data-row-id="r1"] inline-leaf-link');
    await expect(row1Link).not.toHaveAttribute('href');
    await expect(row1Link.locator('.leaf-anchor')).not.toHaveAttribute('href');
    await expect(row1Link.locator('.leaf-anchor')).toHaveText('First item');

    // Row 2 has `url`: both outer tag and inner anchor reflect it.
    const row2Link = page.locator('li[data-row-id="r2"] inline-leaf-link');
    await expect(row2Link).toHaveAttribute('href', 'https://example.com/2');
    await expect(row2Link.locator('.leaf-anchor')).toHaveAttribute('href', 'https://example.com/2');

    // Verify initial SSR checked state on both rows before any user interaction.
    const row1Checkbox = page.locator('li[data-row-id="r1"] input.leaf-checkbox');
    const row2Checkbox = page.locator('li[data-row-id="r2"] input.leaf-checkbox');
    await expect(row1Checkbox).not.toBeChecked();
    await expect(row2Checkbox).toBeChecked();

    // Flip row 1 and row 2 from external non-checkbox controls to prove the
    // framework's inlined `:checked` property binding writes `.checked` directly.
    await page.locator('.flip-r1').click();
    await expect(row1Checkbox).toBeChecked();
    await expect(page.locator('li[data-row-id="r1"] inline-leaf-badge')).toHaveText('Done');
    await expect(row1Link).toHaveAttribute('label', 'First item (checked)');
    await expect(row1Link.locator('.leaf-anchor')).toHaveText('First item (checked)');

    await page.locator('.flip-r2').click();
    await expect(row2Checkbox).not.toBeChecked();
    await expect(page.locator('li[data-row-id="r2"] inline-leaf-badge')).toHaveText('Open');

    // Append row 3 client-side with `done: true`: mounts inlined leaves cleanly
    // and initializes `.checked = true` without leaf custom element definitions.
    await page.locator('.add-row').click();
    await expect(page.locator('li.row')).toHaveCount(3);
    const row3 = page.locator('li[data-row-id="r3"]');
    await expect(row3.locator('input.leaf-checkbox')).toBeChecked();
    await expect(row3.locator('inline-leaf-badge')).toHaveText('Done');
    await expect(row3.locator('inline-leaf-link .leaf-anchor')).toHaveAttribute('href', 'https://example.com/3');
    await expect(row3.locator('inline-leaf-link .leaf-anchor')).toHaveText('Row 3');

    const stillUndefined = await page.evaluate(() => ({
      checkDefined: customElements.get('inline-leaf-check') !== undefined,
      badgeDefined: customElements.get('inline-leaf-badge') !== undefined,
      linkDefined: customElements.get('inline-leaf-link') !== undefined,
    }));
    expect(stillUndefined).toEqual({
      checkDefined: false,
      badgeDefined: false,
      linkDefined: false,
    });

    expect(warnings).toEqual([]);
    expect(errors).toEqual([]);
  });
});
