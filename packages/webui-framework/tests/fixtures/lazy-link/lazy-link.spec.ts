// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';
import type { LinkOwner } from './element.js';

const REGION = 'test-link-owner::lazy:@0';
const CHUNK_GLOB = '**/dist/test-link-owner-lazy-0.client-*.js';
const CHUNK_PATH = /^\/dist\/test-link-owner-lazy-0\.client-[^/]+\.js$/;
const STYLESHEET = '/lazy-link/test-link-chip.css';
const CSS = '.chip { color: rgb(170, 0, 0); }';

interface Probe {
  /** Requests in the order they were sent, with their initial Chromium priority. */
  requests: [path: string, priority: string][];
  /** Stylesheet requests that reached the network. */
  stylesheets(): number;
  /** Hold the region's AOT chunk until the returned function runs. */
  holdPack(): Promise<() => void>;
}

async function probe(page: Page): Promise<Probe> {
  const requests: [string, string][] = [];
  const session = await page.context().newCDPSession(page);
  await session.send('Network.enable');
  session.on('Network.requestWillBeSent', event => {
    requests.push([new URL(event.request.url).pathname, event.request.initialPriority]);
  });
  let stylesheets = 0;
  await page.route(`**${STYLESHEET}`, route => {
    stylesheets++;
    return route.fulfill({ contentType: 'text/css', body: CSS });
  });
  return {
    requests,
    stylesheets: () => stylesheets,
    async holdPack() {
      const pack = Promise.withResolvers<void>();
      await page.route(CHUNK_GLOB, async route => {
        await pack.promise;
        await route.continue();
      });
      return pack.resolve;
    },
  };
}

/** Keep the window loading until the returned function runs, by holding the page's image. */
async function holdWindowLoad(page: Page): Promise<() => void> {
  const image = Promise.withResolvers<void>();
  await page.route('**/lazy-link/slow.gif', async route => {
    await image.promise;
    await route.fulfill({ status: 204 });
  });
  return image.resolve;
}

async function ready(page: Page): Promise<void> {
  await page.waitForFunction(() =>
    (document.querySelector('test-link-owner') as { $ready?: boolean } | null)?.$ready === true);
}

/** Stylesheet preloads in the document head, with their fetch priority. */
function stylesheetPreloads(page: Page): Promise<[string, string][]> {
  return page.evaluate(() => [...document.head.querySelectorAll<HTMLLinkElement>('link[rel="preload"][as="style"]')]
    .map(link => [new URL(link.href).pathname, link.fetchPriority]));
}

test('intent before the window loads defers the chunk and stylesheets until load', async ({ page }) => {
  const network = await probe(page);
  const finishLoading = await holdWindowLoad(page);
  await page.goto('/lazy-link/fixture.html', { waitUntil: 'commit' });
  await ready(page);
  const sent = network.requests.length;
  await page.locator('test-link-owner .open').hover();
  await page.waitForTimeout(150);
  expect(await page.evaluate(() => document.readyState)).not.toBe('complete');
  const speculative = network.requests.slice(sent)
    .map(([path]) => path)
    .filter(path => path !== '/favicon.ico');
  expect(speculative).toEqual([]);
  expect(await stylesheetPreloads(page)).toEqual([]);

  const styled = page.waitForRequest(`**${STYLESHEET}`);
  finishLoading();
  await styled;
  await page.waitForFunction(
    region => (window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded(region),
    REGION,
  );
  expect(network.requests.some(([path]) => CHUNK_PATH.test(path))).toBe(true);
  expect(await page.evaluate(() => document.readyState)).toBe('complete');
  await page.locator('test-link-owner .open').click();
  await expect(page.locator('test-link-chip .chip')).toHaveCSS('color', 'rgb(170, 0, 0)');
  expect(network.stylesheets(), 'the mount reuses the stylesheet prepared after load').toBe(1);
});

test('an activation before the window loads wakes a deferred prefetch and styles the region', async ({ page }) => {
  const network = await probe(page);
  const finishLoading = await holdWindowLoad(page);
  await page.goto('/lazy-link/fixture.html', { waitUntil: 'commit' });
  await ready(page);
  await page.locator('test-link-owner .open').hover();
  const stylesheet = Promise.withResolvers<void>();
  await page.route(`**${STYLESHEET}`, async route => {
    await stylesheet.promise;
    await route.fallback();
  });
  const requested = page.waitForRequest(`**${STYLESHEET}`);
  await page.locator('test-link-owner .open').click();
  // The stylesheet starts at once and the guarded link keeps the body hidden until it applies.
  await requested;
  expect(await page.evaluate(() => document.readyState)).not.toBe('complete');
  const chip = page.locator('test-link-chip .chip');
  await expect(chip).toHaveCount(1);
  await expect(chip).toBeHidden();
  stylesheet.resolve();
  await expect(chip).toBeVisible();
  await expect(chip).toHaveCSS('color', 'rgb(170, 0, 0)');
  expect(network.stylesheets()).toBe(1);
  finishLoading();
});

test('an activation before the window loads starts the stylesheet with its script, not after it', async ({ page }) => {
  const network = await probe(page);
  const finishLoading = await holdWindowLoad(page);
  const script = Promise.withResolvers<void>();
  await page.route('**/lazy-link/chip.js', async route => {
    await script.promise;
    await route.fallback();
  });
  await page.goto('/lazy-link/fixture.html', { waitUntil: 'commit' });
  await ready(page);
  // The hover arms a deferred prefetch; activation promotes chunk, script, and stylesheet at once.
  await page.locator('test-link-owner .open').hover();
  const scriptRequested = page.waitForRequest('**/lazy-link/chip.js');
  const stylesheetRequested = page.waitForRequest(`**${STYLESHEET}`);
  await page.locator('test-link-owner .open').click();
  // The script is still held, so the stylesheet started with the activation.
  await Promise.all([scriptRequested, stylesheetRequested]);
  expect(await page.evaluate(() => document.readyState)).not.toBe('complete');
  expect(network.requests.filter(([path]) => path === STYLESHEET)).toEqual([[STYLESHEET, 'VeryHigh']]);
  await expect(page.locator('test-link-chip'), 'the body waits for its script').toHaveCount(0);

  script.resolve();
  await expect(page.locator('test-link-chip .chip')).toHaveCSS('color', 'rgb(170, 0, 0)');
  expect(network.stylesheets()).toBe(1);
  finishLoading();
});

test('activation preloads the region stylesheets beside its pack at the default priority', async ({ page }) => {
  const network = await probe(page);
  await page.goto('/lazy-link/fixture.html');
  await ready(page);
  const releasePack = await network.holdPack();
  const requested = page.waitForRequest(`**${STYLESHEET}`);
  // Activate without hovering, so no intent prefetch runs first.
  await page.evaluate(() => (document.querySelector('test-link-owner') as LinkOwner).show());
  await requested;
  expect(await stylesheetPreloads(page)).toEqual([[STYLESHEET, 'auto']]);
  expect(network.requests.filter(([path]) => path === STYLESHEET)).toEqual([[STYLESHEET, 'VeryHigh']]);

  releasePack();
  await expect(page.locator('test-link-chip .chip')).toHaveCSS('color', 'rgb(170, 0, 0)');
  expect(network.stylesheets()).toBe(1);
});
