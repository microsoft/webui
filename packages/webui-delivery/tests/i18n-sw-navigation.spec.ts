// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';
import type {} from './fixtures/i18n-sw-app/types.js';
import { startI18nSwHarness, type I18nSwHarness } from './i18n-sw/harness.js';

let harness: I18nSwHarness;

test.beforeEach(async () => {
  harness = await startI18nSwHarness();
});

test.afterEach(async () => {
  if (harness) {
    await harness.close();
  }
});

function attachErrorCollectors(page: Page): string[] {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(`pageerror: ${error.message}`));
  page.on('console', message => {
    if (message.type() === 'error') {
      errors.push(`console.error: ${message.text()}`);
    }
  });
  return errors;
}

async function waitForAppReady(page: Page): Promise<void> {
  await page.evaluate(async () => {
    if (!window.__i18nTest) {
      throw new Error('window.__i18nTest bridge was not initialized');
    }
    await window.__i18nTest.ready;
  });
}

async function waitForCsrReady(page: Page): Promise<void> {
  await page.evaluate(async () => {
    if (!window.__csrTest) {
      throw new Error('window.__csrTest bridge was not initialized');
    }
    await window.__csrTest.ready;
  });
}

async function waitForActiveRoute(page: Page, componentTag: string): Promise<void> {
  await page.waitForFunction(
    expected => window.__i18nTest?.router.activeComponent === expected,
    componentTag,
  );
}

function expectIsolatedBootstrap(html: string): void {
  const data = /<script[^>]*id="webui-data"[^>]*>([\s\S]*?)<\/script>/.exec(html);
  expect(data, 'the localized document must include #webui-data').not.toBeNull();
  const json = data![1];
  const bootData = JSON.parse(json) as { state?: Record<string, unknown> };
  expect(bootData.state?.['$webui']).toBeUndefined();
  expect(json).not.toContain('"$webui"');
  expect(json).not.toContain('"messages"');
}

test('real compilation, compileLocale, SSR isolation, and initial hydration with reactive plurals', async ({
  page,
  request,
}) => {
  harness.metrics.reset();
  const errors = attachErrorCollectors(page);

  expect(harness.built.i18nManifest?.server.id).toBe(harness.protocolBuildId);
  expect(harness.compiled.server.id).toBe(harness.protocolBuildId);
  expect(harness.compiled.server.locale).toBe('en');
  expect(harness.scopeGroups.allClient.length).toBeGreaterThan(0);
  expect(harness.scopeGroups.home.length).toBeGreaterThan(0);
  expect(harness.scopeGroups.items.length).toBeGreaterThan(0);
  expect(harness.scopeGroups.settings.length).toBeGreaterThan(0);

  // Localized SSR must not leak the server pack into #webui-data.
  const ssrResponse = await request.get(`${harness.baseUrl}/`);
  expect(ssrResponse.ok()).toBe(true);
  const ssrHtml = await ssrResponse.text();

  expect(ssrHtml).toContain('WebUI Localized App');
  expect(ssrHtml).toContain('title="Localized App Brand"');
  expect(ssrHtml).toContain('aria-label="Primary navigation"');
  expect(ssrHtml).toContain('Localized Home');
  expect(ssrHtml).toContain('Release v2');
  expect(ssrHtml).toContain('Welcome back, Ada');
  expect(ssrHtml).toContain('No unread alerts');

  expectIsolatedBootstrap(ssrHtml);

  await page.goto(`${harness.baseUrl}/`);
  await waitForAppReady(page);
  await waitForActiveRoute(page, 'i18n-home');

  await expect(page.locator('h1.brand')).toHaveText('WebUI Localized App');
  await expect(page.locator('h1.brand')).toHaveAttribute('title', 'Localized App Brand');
  await expect(page.locator('nav')).toHaveAttribute('aria-label', 'Primary navigation');
  await expect(page.locator('i18n-home h2')).toHaveText('Localized Home');
  await expect(page.locator('i18n-home .badge')).toHaveText('Release v2');
  await expect(page.locator('i18n-home .greeting')).toHaveText('Welcome back, Ada');
  await expect(page.locator('i18n-home .unread')).toHaveText('No unread alerts');
  await expect(page.locator('i18n-home .bump-unread')).toHaveAttribute('title', 'Add an unread alert');

  const packCountAfterHydration = Object.values(harness.metrics.packRequests).reduce(
    (sum, n) => sum + n,
    0,
  );

  // Reactive plural updates must run locally with zero additional pack fetches.
  await page.locator('i18n-home .bump-unread').click();
  await expect(page.locator('i18n-home .unread')).toHaveText('1 unread alert');

  await page.locator('i18n-home .bump-unread').click();
  await expect(page.locator('i18n-home .unread')).toHaveText('2 unread alerts');

  const packCountAfterUpdates = Object.values(harness.metrics.packRequests).reduce(
    (sum, n) => sum + n,
    0,
  );
  expect(packCountAfterUpdates).toBe(packCountAfterHydration);
  expect(errors).toEqual([]);
});

test('SSR -> SPA -> lazy block -> collectI18n eviction -> Back with provider load coalescing', async ({
  page,
}) => {
  harness.metrics.reset();
  const errors = attachErrorCollectors(page);

  await page.goto(`${harness.baseUrl}/`);
  await waitForAppReady(page);
  await waitForActiveRoute(page, 'i18n-home');

  // Stamp the document to verify SPA navigations do not reload the page.
  await page.evaluate(() => {
    document.body.dataset['instance'] = 'ssr-doc';
  });

  // Exercise provider load coalescing for concurrent prepareI18n calls on an unloaded route scope.
  const itemsScopeId = harness.scopeGroups.items[0];
  expect(itemsScopeId).toBeTruthy();

  const coalescedCount = await page.evaluate(async scopeId => {
    const bridge = window.__i18nTest!;
    bridge.resetLoadCalls();
    bridge.setLoadDelay(100);
    try {
      await Promise.all([
        bridge.prepareI18n([scopeId]),
        bridge.prepareI18n([scopeId]),
        bridge.prepareI18n([scopeId]),
      ]);
      return bridge.loadCalls.filter(call => call.id === scopeId).length;
    } finally {
      bridge.setLoadDelay(0);
    }
  }, itemsScopeId!);

  expect(coalescedCount).toBe(1);

  // Soft SPA navigation: / -> /items
  await page.locator('nav a[href="/items"]').click();
  await waitForActiveRoute(page, 'i18n-items');
  await expect(page.locator('body')).toHaveAttribute('data-instance', 'ssr-doc');

  await expect(page.locator('i18n-items h2')).toHaveText('Items Catalog');
  await expect(page.locator('i18n-items .summary')).toHaveAttribute('aria-label', 'Items summary');
  await expect(page.locator('i18n-items .summary')).toHaveText('1 item');
  await expect(page.locator('i18n-items .filter-note')).toHaveText('Showing 1 matches for reports');

  await page.locator('i18n-items .add-item').click();
  await expect(page.locator('i18n-items .summary')).toHaveText('2 items');
  await expect(page.locator('i18n-items .filter-note')).toHaveText('Showing 2 matches for reports');

  await page.locator('i18n-items .reset-items').click();
  await expect(page.locator('i18n-items .summary')).toHaveText('No items');

  // Soft SPA navigation: /items -> /settings + localized <if lazy>
  await page.locator('nav a[href="/settings"]').click();
  await waitForActiveRoute(page, 'i18n-settings');
  await expect(page.locator('body')).toHaveAttribute('data-instance', 'ssr-doc');

  await expect(page.locator('i18n-settings h2')).toHaveText('Workspace Settings');
  await expect(page.locator('i18n-settings h2')).toHaveAttribute('title', 'Settings heading');
  await expect(page.locator('i18n-settings .workspace')).toHaveText('Workspace: Core');

  await page.locator('i18n-settings .toggle-details').click();
  await expect(page.locator('i18n-settings .lazy-copy')).toHaveText('Active plan: Enterprise');

  // Release the closed lazy body and /items without having to ship a key manifest.
  await page.locator('i18n-settings .toggle-details').click();
  await expect(page.locator('i18n-settings .lazy-copy')).toHaveCount(0);
  const evictedCount = await page.evaluate(() => {
    const bridge = window.__i18nTest!;
    const live = [...bridge.entryScopes, ...bridge.getRouteI18nScopes('/settings/?a=1#section')];
    const evicted = bridge.collectI18n(live);
    bridge.resetLoadCalls();
    return evicted;
  });
  expect(evictedCount).toBeGreaterThanOrEqual(1);
  await page.locator('i18n-settings .toggle-details').click();
  await expect(page.locator('i18n-settings .lazy-copy')).toHaveText('Active plan: Enterprise');
  expect(await page.evaluate(() => window.__i18nTest!.loadCalls.length)).toBe(1);

  await page.goBack();
  await waitForActiveRoute(page, 'i18n-items');
  await expect(page.locator('body')).toHaveAttribute('data-instance', 'ssr-doc');

  await expect(page.locator('i18n-items h2')).toHaveText('Items Catalog');
  await expect(page.locator('i18n-items .summary')).toHaveText('1 item');

  const reloadedIds = await page.evaluate(() => window.__i18nTest!.loadCalls.map(call => call.id));
  expect(reloadedIds).toContain(itemsScopeId);

  await page.locator('i18n-items .add-item').click();
  await expect(page.locator('i18n-items .summary')).toHaveText('2 items');

  // Navigate Back to /
  await page.goBack();
  await waitForActiveRoute(page, 'i18n-home');
  await expect(page.locator('i18n-home h2')).toHaveText('Localized Home');
  expect(errors).toEqual([]);
});

test('a registered error boundary waits for its evicted scope and keeps the working route on failure', async ({ page }) => {
  const [id] = harness.scopeGroups.error;
  expect(id).toBeTruthy();
  const packUrl = `${harness.baseUrl}/i18n/${harness.release}/${harness.locale}/${encodeURIComponent(id)}.json`;
  const pageErrors: string[] = [];
  page.on('pageerror', error => pageErrors.push(error.message));
  await page.route(url => url.pathname === '/items', route => route.fulfill({ status: 503 }));
  await page.goto(`${harness.baseUrl}/`);
  await waitForAppReady(page);
  await waitForActiveRoute(page, 'i18n-home');
  const error = page.getByRole('alert');
  await page.locator('nav a[href="/items"]').click();
  await expect(error).toHaveText('Items are unavailable offline');
  await page.locator('nav a[href="/settings"]').click();
  await waitForActiveRoute(page, 'i18n-settings');
  await expect(error).toHaveCount(0);
  const live = harness.scopeGroups.allClient.filter(scope => scope !== id);
  expect(await page.evaluate(ids => window.__i18nTest!.collectI18n(ids), live)).toBe(1);
  expect(await page.evaluate(() => !!customElements.get('i18n-unavailable'))).toBe(true);

  await page.route(packUrl, route => route.fulfill({ status: 503 }));
  const reported = page.waitForEvent('console', message =>
    message.type() === 'warning' && message.text().includes('Error UI preparation failed'));
  await page.locator('nav a[href="/items"]').click();
  await reported;
  await expect(page.locator('i18n-settings h2')).toBeVisible();
  await expect(page.locator('i18n-unavailable')).toHaveCount(0);
  await page.unroute(packUrl);
  await page.evaluate(() => window.__i18nTest!.router.navigate('/items?retry=1'));
  await expect(error).toHaveText('Items are unavailable offline');
  expect(pageErrors).toEqual([]);
});

test('real Service Worker caches immutable packs and routes for reload CSR and true offline navigation', async ({
  browserName,
  context,
  page,
  request,
}) => {
  harness.metrics.reset();
  const errors = attachErrorCollectors(page);

  await page.goto(`${harness.baseUrl}/`);
  await waitForAppReady(page);

  // Register real Service Worker at root scope and wait until it controls this client.
  await page.evaluate(async () => {
    const reg = await navigator.serviceWorker.register('/sw.js', { scope: '/' });
    await navigator.serviceWorker.ready;
    if (!navigator.serviceWorker.controller) {
      await new Promise<void>(resolve => {
        navigator.serviceWorker.addEventListener('controllerchange', () => resolve(), {
          once: true,
        });
        if (reg.active && navigator.serviceWorker.controller) {
          resolve();
        }
      });
    }
  });

  // Warm SW caches for SSR /, SPA /items (partial JSON + route chunk + pack), and /csr.
  await page.reload();
  await waitForAppReady(page);
  await waitForActiveRoute(page, 'i18n-home');

  await page.locator('nav a[href="/items"]').click();
  await waitForActiveRoute(page, 'i18n-items');
  await expect(page.locator('i18n-items h2')).toHaveText('Items Catalog');

  await page.goto(`${harness.baseUrl}/csr`);
  await waitForCsrReady(page);
  await expect(page.locator('i18n-items h2')).toHaveText('Items Catalog');
  await expect(page.locator('i18n-items .summary')).toHaveText('No items');

  // Verify immutable client locale packs are stored in SW Cache Storage.
  const cachedPackUrls = await page.evaluate(async () => {
    const cache = await caches.open('webui-i18n-packs-v1');
    const keys = await cache.keys();
    return keys.map(req => new URL(req.url).pathname);
  });
  const packBase = `/i18n/${harness.release}/${harness.locale}/`;
  expect(cachedPackUrls.length).toBeGreaterThan(0);
  expect(cachedPackUrls.every(p => p.startsWith(packBase) && p.endsWith('.json'))).toBe(true);
  for (const url of cachedPackUrls) {
    const scope = decodeURIComponent(url.slice(packBase.length, -'.json'.length));
    expect(harness.scopeGroups.allClient).toContain(scope);
  }
  expect((await request.get(`${harness.baseUrl}${packBase}server.json`)).status()).toBe(404);
  const itemUrl = `${packBase}${encodeURIComponent(harness.scopeGroups.items[0])}.json`;
  expect(cachedPackUrls).toContain(itemUrl);
  const otherReleaseUrl = itemUrl.replace(harness.release, 'previous-release');
  expect((await request.get(harness.baseUrl + otherReleaseUrl)).status()).toBe(404);
  // An older tab may have cached different wording for the same scope ID.
  await page.evaluate(async ({ current, previous }) => {
    const cache = await caches.open('webui-i18n-packs-v1');
    const pack = await (await cache.match(current))!.json();
    await cache.put(previous, Response.json({ ...pack, messages: ['Previous release'] }));
  }, { current: itemUrl, previous: otherReleaseUrl });

  // Reload /csr online under SW control: packs must come from SW cache with 0 origin pack hits.
  harness.metrics.reset();
  await page.reload();
  await waitForCsrReady(page);

  await expect(page.locator('i18n-items h2')).toHaveText('Items Catalog');
  await expect(page.locator('i18n-items .summary')).toHaveAttribute('aria-label', 'Items summary');
  await expect(page.locator('i18n-items .summary')).toHaveText('No items');
  await expect(page.locator('i18n-items .filter-note')).toHaveText('Showing 0 matches for offline');

  const csrReloadCalls = await page.evaluate(() => window.__csrTest!.loadCalls);
  expect(csrReloadCalls.length).toBeGreaterThan(0);
  expect(csrReloadCalls.every(call => call.cacheHeader === 'hit')).toBe(true);
  expect(Object.keys(harness.metrics.packRequests)).toEqual([]);

  await page.locator('i18n-items .add-item').click();
  await expect(page.locator('i18n-items .summary')).toHaveText('1 item');
  await page.locator('i18n-items .add-item').click();
  await expect(page.locator('i18n-items .summary')).toHaveText('2 items');

  // Some engines exempt worker fetches from Playwright's offline emulation.
  // Shut down the origin itself so successful loads must come from the cache.
  const hitsBeforeOffline = harness.metrics.totalRequests;
  await harness.stopOrigin();
  await expect(request.get(`${harness.baseUrl}/csr`)).rejects.toThrow();
  if (browserName === 'chromium') await context.setOffline(true);
  try {
    const previous = await page.evaluate(async url => (await fetch(url)).json(), otherReleaseUrl);
    expect(previous.messages).toEqual(['Previous release']);
    await page.reload();
    await waitForCsrReady(page);
    await expect(page.locator('i18n-items h2')).toHaveText('Items Catalog');
    await expect(page.locator('i18n-items .summary')).toHaveText('No items');
    await page.locator('i18n-items .add-item').click();
    await expect(page.locator('i18n-items .summary')).toHaveText('1 item');

    // Offline SSR document load from SW route cache -> hydration -> offline SPA navigation.
    await page.goto(`${harness.baseUrl}/`);
    await waitForAppReady(page);
    await waitForActiveRoute(page, 'i18n-home');
    await expect(page.locator('h1.brand')).toHaveText('WebUI Localized App');
    await expect(page.locator('i18n-home h2')).toHaveText('Localized Home');

    await page.locator('nav a[href="/items"]').click();
    await waitForActiveRoute(page, 'i18n-items');
    await expect(page.locator('i18n-items h2')).toHaveText('Items Catalog');
    await expect(page.locator('i18n-items .summary')).toHaveText('1 item');
    await page.locator('i18n-items .add-item').click();
    await expect(page.locator('i18n-items .summary')).toHaveText('2 items');

    expect(harness.metrics.totalRequests).toBe(hitsBeforeOffline);
  } finally {
    if (browserName === 'chromium') await context.setOffline(false);
  }

  expect(errors).toEqual([]);
});

test('createShardedProtocol reuses prepared translations across shard eviction without locale state', async () => {
  const { manager, fetchCounts } = harness.createShardedTestManager({ maxShards: 1 });
  try {
    const cachedArtifacts = await manager.precacheToDisk();
    expect(cachedArtifacts).toBeGreaterThanOrEqual(1);

    const home = JSON.stringify(harness.stateForPath('/'));
    const items = JSON.stringify(harness.stateForPath('/items'));
    expect(home).not.toContain('"$webui"');
    expect(items).not.toContain('"$webui"');
    harness.compiled.server.messages.fill('mutated after preparation');
    const homeHtml = await manager.renderBuffered('/', home);
    expect(homeHtml).toContain('WebUI Localized App');
    expect(homeHtml).toContain('Localized Home');
    expect(homeHtml).toContain('Welcome back, Ada');
    expect(homeHtml).toContain('No unread alerts');

    expectIsolatedBootstrap(homeHtml);

    const itemsHtml = await manager.renderBuffered('/items', items);
    expect(itemsHtml).toContain('Items Catalog');
    expect(itemsHtml).toContain('1 item');
    expect(itemsHtml).toContain('Showing 1 matches for reports');

    const partialJson = await manager.renderPartial('/items', items, '');
    const partial = JSON.parse(partialJson) as {
      state?: Record<string, unknown>;
      chain?: Array<{ component?: string }>;
    };
    expect(partial.chain?.some(entry => entry.component === 'i18n-items')).toBe(true);
    expect(partial.state?.['$webui']).toBeUndefined();
    expect(partialJson).not.toContain('"messages"');
    expect(partialJson).not.toContain('Items Catalog');

    // Both pages have their own shard; the home page lives in the shell.
    const itemShards = (await manager.stats()).loadedShardIds;
    expect(itemShards).toHaveLength(1);
    const settingsHtml = await manager.renderBuffered(
      '/settings',
      JSON.stringify(harness.stateForPath('/settings')),
    );
    expect(settingsHtml).toContain('Workspace Settings');
    expect((await manager.stats()).loadedShardIds).not.toContain(itemShards[0]);
    expect(await manager.renderBuffered('/items', items)).toBe(itemsHtml);

    const homeHtmlAgain = await manager.renderBuffered('/', home);
    expect(homeHtmlAgain).toContain('Localized Home');

    const stats = await manager.stats();
    expect(stats.wasmLoaded).toBe(true);
    expect(stats.cachedShardCount).toBeGreaterThanOrEqual(1);
    expect(stats.loadedShardIds.length).toBeLessThanOrEqual(1);
    for (const count of fetchCounts.values()) {
      expect(count).toBe(1);
    }
  } finally {
    await manager.release();
  }
});
