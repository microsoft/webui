// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import { createHash } from 'node:crypto';
import type { CssOwner } from './element.js';

test('exclusive Light CSS waits for its pack and applies in source order before the first visible frame', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/lazy-light-css/fixture.html', async route => {
    const response = await route.fetch();
    const body = await response.text();
    const hashes = [...body.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)]
      .map(([, css]) => `'sha256-${createHash('sha256').update(css).digest('base64')}'`);
    await route.fulfill({
      response,
      headers: {
        ...response.headers(),
        'content-security-policy': `require-trusted-types-for 'script'; trusted-types webui; style-src 'nonce-synthetic-style-nonce' ${hashes.join(' ')}`,
      },
    });
  });
  const response = await page.goto('/lazy-light-css/fixture.html');
  const html = await response!.text();
  expect(html).not.toContain('.lazy-exclusive-witness');
  expect(html).not.toContain('.nested-exclusive-witness');
  await page.waitForFunction(() => (document.querySelector('test-css-owner') as { $ready?: boolean })?.$ready);
  await expect(page.locator('.shared-witness')).toHaveCSS('color', 'rgb(1, 2, 3)');
  const chunkGlob = '**/dist/test-css-owner-lazy-0.client-*.js';
  const gate = Promise.withResolvers<void>();
  const requested: string[] = [];
  page.on('request', request => {
    if (/\/test-css-owner-lazy-\d+\.client-[^/]+\.js$/.test(new URL(request.url()).pathname)) {
      requested.push(request.url());
    }
  });
  await page.route(chunkGlob, async route => { await gate.promise; await route.continue(); });
  const requestedPack = page.waitForRequest(chunkGlob);
  await page.evaluate(() => {
    Object.assign(window, { cssFrames: [] as string[] });
    const sample = (): void => {
      const leaf = document.querySelector('.lazy-exclusive-witness');
      if (leaf && leaf.getBoundingClientRect().height > 0) {
        Reflect.get(window, 'cssFrames').push(getComputedStyle(leaf).color);
      }
      requestAnimationFrame(sample);
    };
    requestAnimationFrame(sample);
    (document.querySelector('test-css-owner') as CssOwner).show();
  });
  const chunkRequest = await requestedPack;
  await expect(page.locator('.lazy-exclusive-witness')).toHaveCount(0);
  gate.resolve();
  await expect(page.locator('.lazy-exclusive-witness')).toHaveCount(2);
  await expect(page.locator('.lazy-exclusive-witness').first()).toHaveCSS('color', 'rgb(31, 63, 95)');
  await expect(page.locator('.cascade-witness')).toHaveCSS('background-color', 'rgb(17, 47, 83)');
  await expect.poll(() => page.evaluate(() => Reflect.get(window, 'cssFrames').length)).toBeGreaterThan(0);
  expect(await page.evaluate(() => [...new Set(Reflect.get(window, 'cssFrames'))])).toEqual(['rgb(31, 63, 95)']);
  expect(requested).toEqual([chunkRequest.url()]);
  expect(await page.evaluate(() => [...document.querySelectorAll('style[data-webui-resource]')]
    .filter(style => style.textContent?.includes('.shared-witness')).length)).toBe(1);
  expect(await page.evaluate(() => [...document.querySelectorAll('style[data-webui-resource]')]
    .filter(style => style.textContent?.includes('.lazy-exclusive-witness')).length)).toBe(2);
  expect(await page.evaluate(() => [...document.querySelectorAll<HTMLStyleElement>('style[data-webui-resource]')]
    .filter(style => style.textContent?.includes('.lazy-exclusive-witness'))
    .every(style => style.nonce === 'synthetic-style-nonce'))).toBe(true);
  expect(await page.evaluate(() => document.documentElement.textContent?.includes('.nested-exclusive-witness'))).toBe(false);
  await page.evaluate(async () => {
    const owner = document.querySelector('test-css-owner') as CssOwner;
    owner.open = false;
    await owner.$whenRendered();
    owner.open = true;
    await owner.$whenRendered();
  });
  await expect(page.locator('.lazy-exclusive-witness')).toHaveCount(2);
  expect(requested).toEqual([chunkRequest.url()]);
  expect(errors).toEqual([]);
});

test('SSR-open styles survive closing and keep their cascade before a later lazy activation', async ({ page }) => {
  await page.goto('/lazy-light-css/fixture.html?open');
  await page.waitForFunction(() => (document.querySelector('test-css-owner') as { $ready?: boolean })?.$ready);
  await expect(page.locator('.cascade-witness')).toHaveCSS('background-color', 'rgb(17, 47, 83)');
  await page.evaluate(async () => {
    const owner = document.querySelector('test-css-owner') as CssOwner;
    owner.open = false;
    await owner.$whenRendered();
    owner.open = true;
    await owner.$whenRendered();
  });
  await expect(page.locator('.lazy-exclusive-witness').first()).toHaveCSS('color', 'rgb(31, 63, 95)');
  await page.evaluate(async () => {
    const owner = document.querySelector('test-css-owner') as CssOwner;
    owner.nested = true;
    await owner.$whenRendered();
  });
  await expect(page.locator('.cascade-witness')).toHaveCSS('background-color', 'rgb(41, 71, 101)');
});

test('a prefetched open region inside a new ordinary block installs its bundled styles', async ({ page }) => {
  await page.goto('/lazy-light-css/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-css-owner') as { $ready?: boolean })?.$ready);
  const pack = page.waitForResponse(response => /\/test-css-owner-lazy-0\.client-[^/]+\.js$/.test(new URL(response.url()).pathname));
  await page.evaluate(async () => {
    const owner = document.querySelector('test-css-owner') as CssOwner & { $prefetch(path?: string): void };
    owner.visible = false;
    await owner.$whenRendered();
    owner.$prefetch('open');
  });
  await pack;
  await page.waitForFunction(() =>
    (window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded('test-css-owner::lazy:@0'));
  await page.evaluate(async () => {
    const owner = document.querySelector('test-css-owner') as CssOwner;
    owner.open = true;
    owner.visible = true;
    await owner.$whenRendered();
  });
  await expect(page.locator('.lazy-exclusive-witness').first()).toHaveCSS('color', 'rgb(31, 63, 95)');
});

test('an active Light region is styled with JavaScript disabled', async ({ browser, baseURL }) => {
  const context = await browser.newContext({ javaScriptEnabled: false, baseURL });
  try {
    const page = await context.newPage();
    await page.goto('/lazy-light-css/fixture.html?open');
    await expect(page.locator('.lazy-exclusive-witness')).toHaveCount(2);
    await expect(page.locator('.lazy-exclusive-witness').first()).toHaveCSS('color', 'rgb(31, 63, 95)');
    await expect(page.locator('.shared-witness').first()).toHaveCSS('color', 'rgb(1, 2, 3)');
  } finally {
    await context.close();
  }
});
