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
