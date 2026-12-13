// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test('installIslandDelegation keeps zero elements upgraded on load and hydrates each island independently with click replay', async ({
  page,
}) => {
  const requests: string[] = [];
  page.on('request', (req) => {
    const pathname = new URL(req.url()).pathname;
    if (pathname.endsWith('.js')) requests.push(pathname);
  });

  await page.goto('/island-delegation/fixture.html');
  await expect(page.locator('#btn-alpha')).toHaveText('10');
  await expect(page.locator('#btn-beta')).toHaveText('20');

  // Initial load: ONLY island-delegation.js was fetched; zero core framework
  // modules, zero customElements.define(), and #webui-data remains unparsed.
  expect(requests).toEqual(['/framework-dist/island-delegation.js']);
  const initialState = await page.evaluate(() => ({
    alphaDefined: customElements.get('island-alpha') !== undefined,
    betaDefined: customElements.get('island-beta') !== undefined,
    dataScriptPresent: document.getElementById('webui-data') !== null,
    parsedState: (window as unknown as { __webui?: { state?: unknown } }).__webui?.state,
  }));
  expect(initialState).toEqual({
    alphaDefined: false,
    betaDefined: false,
    dataScriptPresent: true,
    parsedState: undefined,
  });

  // Click Island Alpha: dynamically imports ONLY alpha.js, hydrates alpha from
  // SSR state (10), and replays the click so it increments to 11.
  await page.locator('#btn-alpha').click();
  await expect(page.locator('#btn-alpha')).toHaveText('11');
  expect(requests.includes('/island-delegation/alpha.js')).toBe(true);
  expect(requests.includes('/island-delegation/beta.js')).toBe(false);

  const afterAlpha = await page.evaluate(() => ({
    alphaDefined: customElements.get('island-alpha') !== undefined,
    betaDefined: customElements.get('island-beta') !== undefined,
  }));
  expect(afterAlpha).toEqual({ alphaDefined: true, betaDefined: false });

  // Click Island Beta later: loads beta.js, reads preserved SSR state (20),
  // replays click -> 21, and clears owned templateHostExclusions.
  await page.locator('#btn-beta').click();
  await expect(page.locator('#btn-beta')).toHaveText('21');
  expect(requests.includes('/island-delegation/beta.js')).toBe(true);

  const afterBeta = await page.evaluate(() => ({
    betaDefined: customElements.get('island-beta') !== undefined,
    exclusions: (window as unknown as { __webui?: { templateHostExclusions?: Set<string> } })
      .__webui?.templateHostExclusions,
  }));
  expect(afterBeta.betaDefined).toBe(true);
  expect(afterBeta.exclusions).toBeUndefined();
});

test('installIslandDelegation preserves early typing, mid-text caret, and replays input after form island loads', async ({
  page,
}) => {
  await page.goto('/island-delegation/form.html');
  const query = page.locator('#df-query');
  const mirror = page.locator('#df-mirror');

  await expect(query).toHaveValue('Hello world');
  expect(await page.evaluate(() => customElements.get('island-form') !== undefined)).toBe(false);

  // Focus input, position caret in the middle, and type while dynamic import is still gated.
  await query.focus();
  await query.evaluate((el: HTMLInputElement) => el.setSelectionRange(5, 5));
  await page.keyboard.type(' fast');
  await expect(query).toHaveValue('Hello fast world');

  // Release dynamic import and wait for hydration.
  await page.evaluate(() => (window as unknown as { __releaseFormIsland(): void }).__releaseFormIsland());
  await expect(page.locator('island-form')).toHaveJSProperty('$ready', true);

  // Zero lost characters, exact mid-text caret preserved, and replayed input updated reactive mirror.
  await expect(query).toHaveValue('Hello fast world');
  await expect(mirror).toHaveText('Hello fast world');
  expect(await query.evaluate((el: HTMLInputElement) => ({
    start: el.selectionStart,
    end: el.selectionEnd,
    focused: document.activeElement === el,
  }))).toEqual({ start: 10, end: 10, focused: true });

  // Post-hydration reactive updates still work normally.
  await page.locator('island-form').evaluate((el) => {
    (el as unknown as { resetQuery(): void }).resetQuery();
  });
  await expect(query).toHaveValue('Cleared');
  await expect(mirror).toHaveText('Cleared');
});

test('installIslandDelegation replays non-composed change after edit and blur inside open Shadow DOM', async ({
  page,
}) => {
  await page.goto('/island-delegation/shadow-form.html');
  const input = page.locator('#sf-input');
  const mirror = page.locator('#sf-mirror');

  await expect(input).toHaveValue('initial');
  expect(await page.evaluate(() => customElements.get('island-shadow-form') !== undefined)).toBe(false);

  // Edit an @change-only text input inside an open ShadowRoot, then blur BEFORE module release.
  await input.focus();
  await input.fill('committed draft');
  await page.locator('#sf-outside').focus();
  await expect(input).toHaveValue('committed draft');
  expect(await page.evaluate(() => customElements.get('island-shadow-form') !== undefined)).toBe(false);

  // Release dynamic import: island hydrates and replayed shadow change delivers commit to @change.
  await page.evaluate(() => (window as unknown as { __releaseShadowForm(): void }).__releaseShadowForm());
  await expect(page.locator('island-shadow-form')).toHaveJSProperty('$ready', true);

  await expect(input).toHaveValue('committed draft');
  await expect(mirror).toHaveText('committed draft');
});

test('installIslandDelegation keeps shadow change capture alive for island B after overlapping island A settles first', async ({
  page,
}) => {
  await page.goto('/island-delegation/shadow-overlap.html');
  const btnA = page.locator('#so-btn-a');
  const inputB = page.locator('#so-input-b');
  const mirrorB = page.locator('#so-mirror-b');

  // 1. Start loading A inside the shared open ShadowRoot.
  await btnA.dispatchEvent('pointerdown', { bubbles: true, composed: true });

  // 2. While A is still loading, edit B's @change-only input in the same ShadowRoot.
  await inputB.focus();
  await inputB.fill('overlap commit');

  // 3. Release A FIRST and wait for A to hydrate while B is still pending.
  await page.evaluate(() => (window as unknown as { __releaseOverlapA(): void }).__releaseOverlapA());
  await expect(page.locator('island-overlap-a')).toHaveJSProperty('$ready', true);
  expect(await page.evaluate(() => customElements.get('island-overlap-b') !== undefined)).toBe(false);

  // 4. Blur B's input outside the ShadowRoot -> non-composed change must still be captured for B.
  await page.locator('#so-outside').focus();

  // 5. Release B -> B hydrates and receives the replayed @change commit.
  await page.evaluate(() => (window as unknown as { __releaseOverlapB(): void }).__releaseOverlapB());
  await expect(page.locator('island-overlap-b')).toHaveJSProperty('$ready', true);

  await expect(inputB).toHaveValue('overlap commit');
  await expect(mirrorB).toHaveText('overlap commit');
});
