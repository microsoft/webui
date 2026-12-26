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
  let gate: PromiseWithResolvers<void> | undefined = Promise.withResolvers<void>();
  const unhandled: string[] = [];
  page.on('pageerror', error => { unhandled.push(error.message); });
  await page.route('**/lazy-light-link/*.css', async route => {
    if (gate) await gate.promise;
    await route.fulfill({
      status: fail ? 404 : 200,
      contentType: 'text/css',
      body: fail ? '' : '.light-link-witness { color: rgb(17, 47, 83); }',
    });
  });
  await page.goto('/lazy-light-link/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-light-link-owner') as { $ready?: boolean })?.$ready);
  await page.evaluate(() => {
    (window as unknown as { __unhandled: string[] }).__unhandled = [];
    window.addEventListener('unhandledrejection', event => {
      (window as unknown as { __unhandled: string[] }).__unhandled.push(String(event.reason));
    });
    const owner = document.querySelector('test-light-link-owner') as LightLinkOwner;
    owner.addEventListener('lazyerror', event => {
      event.preventDefault();
      owner.setAttribute('data-lazy-failed', String(Number(owner.getAttribute('data-lazy-failed') ?? '0') + 1));
    });
    owner.open = true;
  });
  // Wait for the pack to install and the native stylesheet link to be pending.
  await expect(page.locator('head link[data-webui-resource][href*="light-link-note"]')).toHaveCount(1, { timeout: 10_000 });
  // Re-evaluate the still-true condition while the stylesheet is pending.
  await page.evaluate(async () => {
    const owner = document.querySelector('test-light-link-owner') as LightLinkOwner;
    owner.extra = 2;
    await new Promise(resolve => setTimeout(resolve, 25));
  });
  gate.resolve();
  gate = undefined;
  await expect(page.locator('test-light-link-owner')).toHaveAttribute('data-lazy-failed', '1');
  await expect(page.locator('light-link-note')).toHaveCount(0);
  await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 25)));
  expect(unhandled).toEqual([]);
  expect(await page.evaluate(() => (window as unknown as { __unhandled: string[] }).__unhandled)).toEqual([]);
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

test('promoting lazy stylesheets in a ShadowRoot appends after already-adopted eager sheets', async ({ page }) => {
  await page.goto('/lazy-light-link/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-light-link-owner') as { $ready?: boolean })?.$ready);
  await page.evaluate(async () => {
    const host = document.querySelector('test-light-link-owner') as LightLinkOwner;
    host.showShadow = true;
    await host.$whenRendered();
  });
  await page.waitForFunction(() => {
    const link = document.querySelector('test-shadow-link-owner')?.shadowRoot
      ?.querySelector<HTMLLinkElement>('link[data-webui-resource]');
    return !!link?.sheet;
  });
  await page.evaluate(async () => {
    const active = document.createElement('test-shadow-link-owner') as ShadowLinkOwner;
    active.id = 'adopted-eager';
    document.body.append(active);
    await active.$whenRendered();
  });
  await page.waitForFunction(() =>
    (document.getElementById('adopted-eager')?.shadowRoot?.adoptedStyleSheets.length ?? 0) >= 1,
  );
  await page.evaluate(async () => {
    const active = document.getElementById('adopted-eager') as ShadowLinkOwner;
    active.open = true;
    await active.$whenRendered();
  });
  await expect.poll(() => page.locator('#adopted-eager').evaluate(
    host => host.shadowRoot?.adoptedStyleSheets.length ?? 0,
  )).toBe(2);
  await expect(page.locator('#adopted-eager .light-link-witness')).toHaveCSS('color', 'rgb(17, 47, 83)');
});

test('a prefetched open region in a new Shadow host installs Light CSS in that root', async ({ page }) => {
  await page.goto('/lazy-light-link/fixture.html');
  await page.waitForFunction(() => (document.querySelector('test-light-link-owner') as { $ready?: boolean })?.$ready);
  await page.evaluate(async () => {
    const host = document.querySelector('test-light-link-owner') as LightLinkOwner;
    host.showShadow = true;
    await host.$whenRendered();
    const warm = document.querySelector('test-shadow-link-owner') as ShadowLinkOwner & { $prefetch(path?: string): void };
    warm.$prefetch('open');
  });
  await page.waitForFunction(() =>
    (window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded('test-shadow-link-owner::lazy:@0'));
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
