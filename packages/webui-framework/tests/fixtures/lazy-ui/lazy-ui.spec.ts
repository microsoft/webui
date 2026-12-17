// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page, type Request } from '@playwright/test';
import type { LazyOwner, LazySearch } from './element.js';

const isPack = (request: Request): boolean => request.url().includes('/lazy-ui/_webui/packs/');
const isState = (request: Request): boolean => request.url().includes('/lazy-ui/state');

async function ready(page: Page, tags = ['test-lazy-shadow', 'test-lazy-light']): Promise<void> {
  await page.waitForFunction(list => list.every(tag =>
    (document.querySelector(tag) as { $ready?: boolean } | null)?.$ready === true), tags);
}

/** Wait until both owners' idle-triggered regions have been prefetched. */
async function idlePrefetched(page: Page): Promise<void> {
  await page.waitForFunction(() =>
    window.__lazyFixture.registered('test-lazy-shadow', 2) && window.__lazyFixture.registered('test-lazy-light', 2));
}

function packUrl(page: Page, owner: string, ordinal = 0): Promise<string> {
  return page.evaluate(([tag, index]) => window.__lazyFixture.packUrl(tag, index), [owner, ordinal] as const);
}

test('SSR-open regions hydrate in place without pack or state requests', async ({ page }) => {
  await page.addInitScript(() => {
    const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML')!;
    const captures: string[] = [];
    Object.defineProperty(window, '__templateParses', { value: captures });
    Object.defineProperty(Element.prototype, 'innerHTML', {
      ...descriptor,
      set(value: string) {
        if (this instanceof HTMLTemplateElement) captures.push(String(value));
        descriptor.set!.call(this, value);
      },
    });
  });
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  const requested: string[] = [];
  page.on('request', request => { if (isPack(request) || isState(request)) requested.push(request.url()); });
  const release = Promise.withResolvers<void>();
  await page.route('**/dist/lazy-ui/element.js', async route => {
    await release.promise;
    await route.continue();
  });
  await page.goto('/lazy-ui/fixture.html', { waitUntil: 'commit' });
  await page.locator('test-lazy-shadow .lazy-body').waitFor();
  await page.evaluate(() => {
    const runtime = window as typeof window & { initialLazyNode?: Element | null };
    runtime.initialLazyNode = document.querySelector('test-lazy-shadow')?.shadowRoot?.querySelector('.lazy-body');
  });
  release.resolve();
  await ready(page);
  await idlePrefetched(page);
  expect(await page.evaluate(() => Reflect.get(window, '__templateParses'))).toEqual([]);
  expect(await page.evaluate(() => {
    const runtime = window as typeof window & { initialLazyNode?: Element | null };
    return runtime.initialLazyNode === document.querySelector('test-lazy-shadow')?.shadowRoot?.querySelector('.lazy-body');
  })).toBe(true);
  const openPacks = [await packUrl(page, 'test-lazy-shadow'), await packUrl(page, 'test-lazy-light')];
  expect(openPacks.every(url => url.length > 0)).toBe(true);
  expect(requested.filter(url => openPacks.includes(url) || url.includes('/lazy-ui/state'))).toEqual([]);
  for (const tag of ['test-lazy-shadow', 'test-lazy-light']) {
    await expect(page.locator(`${tag} .message`)).toHaveText('Server state');
    await expect(page.locator(`${tag} .second-root`)).toHaveText('Second inline root');
    await expect(page.locator(`${tag} .lazy-body`)).toHaveCSS('color', 'rgb(17, 34, 51)');
  }
  await page.locator('test-lazy-shadow .increment').click();
  await expect(page.locator('test-lazy-shadow .count')).toHaveText('3');
  await expect(page.locator('test-lazy-light .count')).toHaveText('2');
  await page.locator('test-lazy-shadow .pick').click();
  await expect(page.locator('test-lazy-shadow .chosen')).toHaveText('first');
  expect(await page.evaluate(() => (document.querySelector('test-lazy-shadow') as LazyOwner).inputEl.value)).toBe('Shadow');
  expect(errors).toEqual([]);
});

test('closed regions prefetch on intent and render fresh state on activation', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  const response = await page.goto('/lazy-ui/fixture.html?initial=0');
  const html = await response!.text();
  expect(html).not.toContain('Expanded inline body');
  expect(html).not.toContain('Second inline root');
  await ready(page);
  await expect(page.locator('.lazy-body')).toHaveCount(0);
  const shadowPack = await packUrl(page, 'test-lazy-shadow');
  const lightPack = await packUrl(page, 'test-lazy-light');
  expect(shadowPack).toMatch(/\/lazy-ui\/_webui\/packs\/test-lazy-shadow\.[0-9a-f]{16}\.json$/);
  const requested: string[] = [];
  page.on('request', request => { if (isPack(request) || isState(request)) requested.push(request.url()); });

  const prefetched = page.waitForResponse(shadowPack);
  await page.locator('test-lazy-shadow .open').hover();
  expect((await prefetched).ok()).toBe(true);
  await page.waitForFunction(() => window.__lazyFixture.registered('test-lazy-shadow'));
  await expect(page.locator('.lazy-body')).toHaveCount(0);

  await page.locator('test-lazy-shadow .open').click();
  await expect(page.locator('test-lazy-shadow .message')).toContainText('Fresh test-lazy-shadow');
  await expect(page.locator('test-lazy-shadow .pick')).toHaveText('Fresh row');
  await page.locator('test-lazy-shadow .pick').click();
  await expect(page.locator('test-lazy-shadow .chosen')).toHaveText('fresh');
  expect(requested.filter(url => url === shadowPack)).toHaveLength(1);
  expect(requested.filter(url => url.includes('/lazy-ui/state'))).toHaveLength(1);
  expect(requested).not.toContain(lightPack);
  await expect(page.locator('test-lazy-light .lazy-body')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test('idle regions prefetch after load without rendering or touching intent regions', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?initial=0');
  await ready(page);
  await idlePrefetched(page);
  await expect(page.locator('.single-ref')).toHaveCount(0);
  expect(await page.evaluate(() => window.__lazyFixture.registered('test-lazy-light'))).toBe(false);
});

test('$whenRendered waits for an activated lazy body before its ref can be focused', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?initial=0');
  await ready(page);
  const url = await packUrl(page, 'test-lazy-shadow');
  const gate = Promise.withResolvers<void>();
  await page.route(url, async route => {
    await gate.promise;
    await route.continue();
  });
  try {
    const requested = page.waitForRequest(url);
    await page.evaluate(() => {
      const owner = document.querySelector('test-lazy-shadow') as LazyOwner;
      const state = window as unknown as {
        lazyCompletionDone: boolean;
        lazyCompletion: Promise<void>;
      };
      state.lazyCompletionDone = false;
      owner.opened = true;
      state.lazyCompletion = owner.$whenRendered().then(() => { state.lazyCompletionDone = true; });
    });
    await requested;
    expect(await page.evaluate(async () => {
      await new Promise<void>(resolve => setTimeout(resolve, 0));
      return (window as unknown as { lazyCompletionDone: boolean }).lazyCompletionDone;
    })).toBe(false);
    gate.resolve();
    const result = await page.evaluate(async () => {
      const state = window as unknown as { lazyCompletion: Promise<void> };
      await state.lazyCompletion;
      const owner = document.querySelector('test-lazy-shadow') as LazyOwner;
      owner.inputEl.focus();
      return owner.shadowRoot!.activeElement === owner.inputEl;
    });
    expect(result).toBe(true);
  } finally {
    gate.resolve();
  }
});

test('$whenRendered waits for an activated region and the nested region it activates', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?initial=0&advanced=1');
  await ready(page);
  const packs: string[] = [];
  page.on('request', request => { if (isPack(request)) packs.push(request.url()); });
  const outer = await packUrl(page, 'test-lazy-shadow');
  const counts = await page.evaluate(async () => {
    const owner = document.querySelector('test-lazy-shadow') as LazyOwner;
    await owner.open();
    const root = owner.shadowRoot!;
    return [root.querySelectorAll('.lazy-body').length, root.querySelectorAll('.advanced').length];
  });
  expect(counts).toEqual([1, 1]);
  const nested = await packUrl(page, 'test-lazy-shadow', 1);
  expect(nested).not.toBe('');
  expect(packs).toContain(outer);
  expect(packs).toContain(nested);
  await expect(page.locator('test-lazy-shadow .advanced')).toHaveText('Nested lazy body');
});

test('closing before the pack arrives keeps the region unmounted', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/lazy-ui/fixture.html?initial=0&delay=0');
  await ready(page);
  const url = await packUrl(page, 'test-lazy-shadow');
  const release = Promise.withResolvers<void>();
  await page.route(url, async route => {
    await release.promise;
    await route.continue();
  });
  await page.evaluate(() => {
    const state = window as unknown as { cancelledOpenResumed: boolean };
    state.cancelledOpenResumed = false;
    void (async () => {
      await (document.querySelector('test-lazy-shadow') as LazyOwner).open();
      state.cancelledOpenResumed = true;
    })();
  });
  await page.waitForFunction(() => (document.querySelector('test-lazy-shadow') as LazyOwner).opened);
  await page.locator('test-lazy-shadow .close').click();
  release.resolve();
  await page.waitForFunction(() => window.__lazyFixture.registered('test-lazy-shadow'));
  await expect(page.locator('test-lazy-shadow .lazy-body')).toHaveCount(0);
  await expect(page.locator('test-lazy-shadow .loading')).toHaveCount(0);
  expect(await page.evaluate(() =>
    (window as unknown as { cancelledOpenResumed: boolean }).cancelledOpenResumed)).toBe(false);
  expect(errors).toEqual([]);
});

test('a failed pack rejects $whenRendered and the next activation retries it', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/lazy-ui/fixture.html?initial=0&delay=0');
  await ready(page);
  const url = await packUrl(page, 'test-lazy-light');
  let failures = 1;
  await page.route(url, route => failures-- > 0
    ? route.fulfill({ status: 503, body: 'unavailable' })
    : route.continue());
  await page.evaluate(() => (document.querySelector('test-lazy-light') as LazyOwner).open());
  await expect(page.locator('test-lazy-light .error')).toContainText('failed with HTTP 503');
  await expect(page.locator('test-lazy-light .lazy-body')).toHaveCount(0);
  await page.evaluate(() => (document.querySelector('test-lazy-light') as LazyOwner).open());
  await expect(page.locator('test-lazy-light .lazy-body')).toHaveCount(1);
  await expect(page.locator('test-lazy-light .error')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test('state failures remain local and reopening does not reuse stale instance state', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?initial=0&fail=1');
  await ready(page);
  await page.evaluate(() => (document.querySelector('test-lazy-light') as LazyOwner).open());
  await expect(page.locator('test-lazy-light .error')).toContainText('could not load lazy state');
  await expect(page.locator('test-lazy-light .lazy-body')).toHaveCount(0);
  await page.evaluate(() => history.replaceState({}, '', '/lazy-ui/fixture.html?initial=0'));
  await page.evaluate(() => (document.querySelector('test-lazy-light') as LazyOwner).open());
  const first = await page.locator('test-lazy-light .message').textContent();
  await page.locator('test-lazy-light .close').click();
  await page.evaluate(() => (document.querySelector('test-lazy-light') as LazyOwner).open());
  await expect(page.locator('test-lazy-light .message')).not.toHaveText(first!);
});

test('closed regions are released at idle, become collectable, and reload when reopened', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?initial=0&delay=0');
  await ready(page);
  await idlePrefetched(page);
  const owner = page.locator('test-lazy-shadow');
  await owner.evaluate(element => (element as LazyOwner).open());
  await expect(page.locator('test-lazy-shadow .lazy-body')).toHaveCount(1);
  const openInventory = await page.evaluate(() => window.__lazyFixture.inventory());
  await page.evaluate(() => window.__lazyFixture.track('test-lazy-shadow'));
  const session = await page.context().newCDPSession(page);
  await session.send('HeapProfiler.collectGarbage');
  const before = await session.send('Runtime.getHeapUsage');

  await page.locator('test-lazy-shadow .close').click();
  await page.waitForFunction(() => !window.__lazyFixture.registered('test-lazy-shadow'));
  expect(await page.evaluate(() => window.__lazyFixture.inventory())).not.toBe(openInventory);
  let retained = true;
  for (let attempt = 0; attempt < 5 && retained; attempt++) {
    await page.evaluate(() => new Promise<void>(resolve => setTimeout(resolve, 0)));
    await session.send('HeapProfiler.collectGarbage');
    retained = await page.evaluate(() => window.__lazyFixture.retained());
  }
  const after = await session.send('Runtime.getHeapUsage');
  console.log(JSON.stringify({
    lazyMemory: { releasedBodyRetained: retained, beforeUsedHeap: before.usedSize, afterUsedHeap: after.usedSize },
  }));
  expect(retained).toBe(false);
  await expect(owner).toHaveCount(1);
  expect(await owner.evaluate(element => (element as LazyOwner).inputEl === undefined)).toBe(true);

  const reload = page.waitForRequest(await packUrl(page, 'test-lazy-shadow'));
  await owner.evaluate(element => (element as LazyOwner).open());
  await reload;
  await expect(page.locator('test-lazy-shadow .lazy-body')).toHaveCount(1);
  expect(await page.evaluate(() => window.__lazyFixture.inventory())).toBe(openInventory);
  await session.detach();
});

test('template collection keeps live regions and closed regions load again', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html');
  await ready(page);
  await page.evaluate(() => window.__lazyFixture.collect());
  await page.locator('test-lazy-light .increment').click();
  await expect(page.locator('test-lazy-light .count')).toHaveText('3');
  await page.locator('test-lazy-shadow .close').click();
  await page.locator('test-lazy-light .close').click();
  expect(await page.evaluate(() => (document.querySelector('test-lazy-light') as LazyOwner).inputEl === undefined)).toBe(true);
  await page.evaluate(() => window.__lazyFixture.collect());
  await page.evaluate(() => (document.querySelector('test-lazy-light') as LazyOwner).open());
  await expect(page.locator('test-lazy-light .message')).toContainText('Fresh test-lazy-light');
  await expect(page.locator('test-lazy-light .second-root')).toHaveCount(1);
});

test('a ref on the SSR body root belongs to its owner and is released on removal', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?initial=0&single=1');
  await ready(page);
  for (const tag of ['test-lazy-shadow', 'test-lazy-light']) {
    expect(await page.locator(tag).evaluate(element => {
      const owner = element as LazyOwner;
      return owner.singleEl?.value;
    })).toBe('Server state');
    await page.locator(tag).evaluate(element => { (element as LazyOwner).single = false; });
    await expect(page.locator(`${tag} .single-ref`)).toHaveCount(0);
    expect(await page.locator(tag).evaluate(element => (element as LazyOwner).singleEl)).toBeUndefined();
  }
});

test('a closed native dialog loads its body and Escape releases its state', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?dialog=1&initial=0');
  await ready(page, ['test-lazy-dialog']);
  await page.locator('test-lazy-dialog .open').click();
  await expect(page.locator('test-lazy-dialog .message')).toContainText('Fresh test-lazy-dialog');
  await page.keyboard.press('Escape');
  await expect(page.locator('test-lazy-dialog dialog')).not.toBeVisible();
  await expect(page.locator('test-lazy-dialog .message')).toHaveCount(0);
  expect(await page.locator('test-lazy-dialog').evaluate(element => (element as LazyOwner).message)).toBe('');
});

/** Keep the window loading until the returned function runs, by holding the search page's image. */
async function holdWindowLoad(page: Page): Promise<() => void> {
  const image = Promise.withResolvers<void>();
  await page.route('**/lazy-ui/slow.gif', async route => {
    await image.promise;
    await route.fulfill({ status: 204 });
  });
  return image.resolve;
}

test('focus inside an intent owner before the runtime listens prefetches its pack once the loaded page is idle', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  const sent: [url: string, priority: string][] = [];
  const session = await page.context().newCDPSession(page);
  await session.send('Network.enable');
  session.on('Network.requestWillBeSent', event => { sent.push([event.request.url, event.request.initialPriority]); });
  const finishLoading = await holdWindowLoad(page);
  const runtime = Promise.withResolvers<void>();
  await page.route('**/dist/lazy-ui/element.js', async route => {
    await runtime.promise;
    await route.continue();
  });
  await page.goto('/lazy-ui/fixture.html?initial=0&search=1', { waitUntil: 'commit' });
  // Like autofocus, focus lands in the owner before the runtime listens for it.
  await page.locator('test-lazy-search .query').focus();
  const started = sent.length;
  runtime.resolve();
  await ready(page, ['test-lazy-search']);
  await page.evaluate(() => new Promise<void>(resolve => setTimeout(resolve, 100)));
  expect(await page.evaluate(() => document.readyState)).not.toBe('complete');
  // Static runtime chunks are startup work, not intent-triggered region loads.
  expect(sent.slice(started).filter(([url]) =>
    url.includes('/lazy-ui/_webui/packs/') || url.includes('/lazy-ui/state'))).toEqual([]);
  expect(await page.evaluate(() => window.__lazyFixture.imports())).toEqual([]);
  expect(await page.evaluate(() => window.__lazyFixture.registered('test-lazy-search'))).toBe(false);

  finishLoading();
  await page.waitForFunction(() => window.__lazyFixture.registered('test-lazy-search'));
  const pack = await packUrl(page, 'test-lazy-search');
  expect(sent.filter(([url]) => url === pack)).toEqual([[pack, 'Low']]);
  await page.waitForFunction(() => window.__lazyFixture.imports().length > 0);
  expect(await page.evaluate(() => window.__lazyFixture.imports())).toEqual(['complete']);
  await page.locator('test-lazy-search .query').fill('w');
  await expect(page.locator('test-lazy-search .suggestions')).toHaveCount(1);
  expect(await page.evaluate(() => window.__lazyFixture.imports())).toHaveLength(1);
  expect(await page.evaluate(() => window.__lazyFixture.registered('test-lazy-shadow'))).toBe(false);
  expect(errors).toEqual([]);
  await session.detach();
});

test('activating a region before the window loads imports its scripts at once', async ({ page }) => {
  const finishLoading = await holdWindowLoad(page);
  await page.goto('/lazy-ui/fixture.html?initial=0&search=1', { waitUntil: 'commit' });
  await ready(page, ['test-lazy-search']);
  await page.locator('test-lazy-search .query').fill('w');
  await expect(page.locator('test-lazy-search .suggestions')).toHaveCount(1);
  expect(await page.evaluate(() => window.__lazyFixture.imports())).toEqual(['interactive']);
  finishLoading();
  await page.waitForFunction(() => document.readyState === 'complete');
  await page.evaluate(() => new Promise<void>(resolve => setTimeout(resolve, 0)));
  expect(await page.evaluate(() => window.__lazyFixture.imports()), 'the deferred import finds it loaded').toHaveLength(1);
});

test('ancestor $whenRendered never retries failed descendant lazy regions or amplifies terminal 404 errors', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  const finishLoading = await holdWindowLoad(page);
  let packRequests = 0;
  await page.route('**/lazy-ui/_webui/packs/test-lazy-search.*.json', route => {
    packRequests++;
    return route.fulfill({ status: 404, body: 'missing' });
  });
  await page.goto('/lazy-ui/fixture.html?initial=0&search=1', { waitUntil: 'commit' });
  await ready(page, ['test-lazy-search']);
  await page.evaluate(() => {
    (window as unknown as { __lazyErrorCount: number }).__lazyErrorCount = 0;
    document.addEventListener('lazyerror', () => {
      (window as unknown as { __lazyErrorCount: number }).__lazyErrorCount++;
    });
  });

  // Trigger activation of the descendant lazy region (pack returns terminal HTTP 404).
  const initialOutcome = await page.evaluate(async () => {
    const search = document.querySelector('test-lazy-search') as LazySearch;
    search.suggesting = true;
    try {
      await search.$whenRendered();
      return 'resolved';
    } catch (error) {
      return String(error);
    }
  });
  expect(initialOutcome).toContain('failed with HTTP 404');
  expect(packRequests).toBe(1);
  expect(errors).toHaveLength(1);
  expect(await page.evaluate(() => (window as unknown as { __lazyErrorCount: number }).__lazyErrorCount)).toBe(1);

  // Repeated ancestor and host $whenRendered() calls must not refetch, re-dispatch lazyerror, or call reportError().
  await page.evaluate(async () => {
    const search = document.querySelector('test-lazy-search') as LazySearch;
    await window.__lazyFixture.whenRendered(document.body);
    await window.__lazyFixture.whenRendered(document.body);
    await search.$whenRendered();
  });
  expect(packRequests).toBe(1);
  expect(errors).toHaveLength(1);
  expect(await page.evaluate(() => (window as unknown as { __lazyErrorCount: number }).__lazyErrorCount)).toBe(1);

  // Explicit close and reopen after a terminal 404 rejects completion without refetching or re-reporting.
  const reopenOutcome = await page.evaluate(async () => {
    const search = document.querySelector('test-lazy-search') as LazySearch;
    search.suggesting = false;
    await search.$whenRendered();
    search.suggesting = true;
    try {
      await search.$whenRendered();
      return 'resolved';
    } catch (error) {
      return String(error);
    }
  });
  expect(reopenOutcome).toContain('failed with HTTP 404');
  expect(packRequests).toBe(1);
  expect(errors).toHaveLength(1);
  expect(await page.evaluate(() => (window as unknown as { __lazyErrorCount: number }).__lazyErrorCount)).toBe(1);
  finishLoading();
});

test('transient 503 failure does not retry on ancestor $whenRendered but recovers on explicit condition toggle', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  const finishLoading = await holdWindowLoad(page);
  let fail = true;
  let packRequests = 0;
  await page.route('**/lazy-ui/_webui/packs/test-lazy-search.*.json', route => {
    packRequests++;
    return fail ? route.fulfill({ status: 503, body: 'unavailable' }) : route.continue();
  });
  await page.goto('/lazy-ui/fixture.html?initial=0&search=1', { waitUntil: 'commit' });
  await ready(page, ['test-lazy-search']);

  const first = await page.evaluate(async () => {
    const search = document.querySelector('test-lazy-search') as LazySearch;
    search.suggesting = true;
    try {
      await search.$whenRendered();
      return 'resolved';
    } catch (error) {
      return String(error);
    }
  });
  expect(first).toContain('failed with HTTP 503');
  expect(packRequests).toBe(1);
  expect(errors).toHaveLength(1);

  // Even once the server recovers, ancestor and owner $whenRendered() must not implicitly retry.
  fail = false;
  await page.evaluate(async () => {
    const search = document.querySelector('test-lazy-search') as LazySearch;
    await window.__lazyFixture.whenRendered(document.body);
    await search.$whenRendered();
  });
  expect(packRequests).toBe(1);
  expect(errors).toHaveLength(1);
  await expect(page.locator('test-lazy-search .suggestions')).toHaveCount(0);

  // Explicitly toggling the condition off and on retries and mounts cleanly.
  await page.evaluate(async () => {
    const search = document.querySelector('test-lazy-search') as LazySearch;
    search.suggesting = false;
    await search.$whenRendered();
    search.suggesting = true;
    await search.$whenRendered();
  });
  expect(packRequests).toBe(2);
  expect(errors).toHaveLength(1);
  await expect(page.locator('test-lazy-search .suggestions')).toHaveCount(1);
  finishLoading();
});

test('whenHydrated uses real lazy-entry _ls publication for lazy upgrades and terminal script failures', async ({ page }) => {
  await page.goto('/lazy-ui/fixture.html?initial=0&search=1');
  await ready(page, ['test-lazy-search']);

  const upgradeResult = await page.evaluate(async () => {
    const webui = window.__webui as { _ls?: unknown } | undefined;
    const lsPublished = Array.isArray(webui?._ls);
    const search = document.querySelector('test-lazy-search') as LazySearch;
    const pendingChip = document.createElement('test-lazy-search-chip');
    search.appendChild(pendingChip);
    const chipWait = window.__lazyFixture.whenHydrated(pendingChip, () => pendingChip.matches(':defined'));
    search.suggesting = true;
    await search.$whenRendered();
    const chipDefined = await chipWait;
    pendingChip.remove();
    return { lsPublished, chipDefined };
  });

  expect(upgradeResult.lsPublished).toBe(true);
  expect(upgradeResult.chipDefined).toBe(true);

  // Fresh page: override the region's generated script loader with a failing module so
  // real lazy-entry.js activation populates window.__webui._ls and dispatches lazyerror.
  await page.goto('/lazy-ui/fixture.html?initial=0&search=1');
  await ready(page, ['test-lazy-search']);
  const failureResult = await page.evaluate(async () => {
    const search = document.querySelector('test-lazy-search') as LazySearch;
    search.addEventListener('lazyerror', event => event.preventDefault());
    const failErr = new SyntaxError('broken lazy script module');
    window.__lazyFixture.registerLazyScripts(
      { 'test-lazy-search::lazy:@0': ['test-broken-lazy-chip'] },
      { 'test-broken-lazy-chip': () => Promise.reject(failErr) },
    );
    const brokenChip = document.createElement('test-broken-lazy-chip');
    search.appendChild(brokenChip);
    const existingWait = window.__lazyFixture.whenHydrated(brokenChip);
    search.suggesting = true;
    let ownerErr = '';
    try { await search.$whenRendered(); } catch (e) { ownerErr = String(e); }
    let existingMsg = '';
    try { await existingWait; } catch (e) { existingMsg = String(e); }
    let lateMsg = '';
    try { await window.__lazyFixture.whenHydrated(brokenChip); } catch (e) { lateMsg = String(e); }
    brokenChip.remove();
    return { ownerErr, existingMsg, lateMsg };
  });

  expect(failureResult.ownerErr).toContain('broken lazy script module');
  expect(failureResult.existingMsg).toContain('broken lazy script module');
  expect(failureResult.lateMsg).toContain('broken lazy script module');
});
