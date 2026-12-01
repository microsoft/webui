// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import type { LightLinkOwner, ShadowLinkOwner } from './element.js';

test('a timed-out preload does not allow an unstyled Light region to mount', async ({ page }) => {
  const gate = Promise.withResolvers<void>();
  await page.route('**/lazy-light-link/*.css', async route => {
    await gate.promise;
    await route.fulfill({ contentType: 'text/css', body: '.light-link-witness { color: rgb(17, 47, 83); }' });
  });
  await page.goto('/lazy-light-link/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-light-link-owner') as { $ready?: boolean })?.$ready);
  const requested = page.waitForRequest(request => request.url().endsWith('.css'));
  await page.evaluate(() => { (document.querySelector('test-light-link-owner') as LightLinkOwner).open = true; });
  await requested;
  const preload = page.locator('head link[rel="preload"][as="style"][href*="light-link-note"]');
  await expect(preload).toHaveCount(1);
  // Preparation gives up after three seconds; the installed native link must
  // still gate visibility, rather than treating that timeout as CSS readiness.
  await expect(preload).toHaveCount(0, { timeout: 10_000 });
  await expect(page.locator('light-link-note')).toHaveCount(0);
  gate.resolve();
  await expect(page.locator('.light-link-witness')).toHaveCSS('color', 'rgb(17, 47, 83)');
});

test('a native stylesheet failure reports lazyerror and activation can retry', async ({ page }) => {
  let fail = true;
  await page.route('**/lazy-light-link/*.css', route => route.fulfill({
    status: fail ? 404 : 200,
    contentType: 'text/css',
    body: fail ? '' : '.light-link-witness { color: rgb(17, 47, 83); }',
  }));
  await page.goto('/lazy-light-link/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-light-link-owner') as { $ready?: boolean })?.$ready);
  await page.evaluate(() => {
    const owner = document.querySelector('test-light-link-owner') as LightLinkOwner;
    owner.addEventListener('lazyerror', event => {
      event.preventDefault();
      owner.setAttribute('data-lazy-failed', '');
    });

    owner.open = true;
  });
  await expect(page.locator('test-light-link-owner')).toHaveAttribute('data-lazy-failed', '');
  await expect(page.locator('light-link-note')).toHaveCount(0);
  fail = false;
  await page.evaluate(async () => {
    const owner = document.querySelector('test-light-link-owner') as LightLinkOwner;
    owner.open = false;
    await owner.$whenRendered();
    owner.open = true;
    await owner.$whenRendered();
  });
  await expect(page.locator('.light-link-witness')).toHaveCSS('color', 'rgb(17, 47, 83)');
});

test('a prefetched open region in a new Shadow host installs Light CSS in that root', async ({ page }) => {
  await page.route('**/lazy-light-link/*.css', route => route.fulfill({
    contentType: 'text/css',
    body: route.request().url().includes('eager')
      ? '.light-link-witness { color: rgb(1, 2, 3); }'
      : '.light-link-witness { color: rgb(17, 47, 83); }',
  }));
  await page.goto('/lazy-light-link/fixture.html');
  await page.evaluate(async () => {
    const warm = document.createElement('test-shadow-link-owner') as ShadowLinkOwner;
    document.body.append(warm);
    await warm.$whenRendered();
    warm.$prefetch('open');
  });
  await page.waitForFunction(() => !!window.__webui?.templates?.['test-shadow-link-owner::lazy:@0']);
  await page.evaluate(async () => {
    const owner = document.createElement('test-shadow-link-owner') as ShadowLinkOwner;
    owner.id = 'client-open';
    owner.open = true;
    document.body.append(owner);
    await owner.$whenRendered();
  });
  await expect(page.locator('#client-open .light-link-witness')).toHaveCSS('color', 'rgb(17, 47, 83)');
  expect(await page.locator('#client-open').evaluate(host =>
    host.shadowRoot?.querySelectorAll('link[data-webui-resource]').length)).toBeGreaterThan(0);
});
