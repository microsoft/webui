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

test('lightLinkStyles propagates meta[name="webui-nonce"] under strict CSP, deduplicates head links, and warms low-priority without unused-preload warnings', async ({ page }) => {
  const cspViolations: string[] = [];
  const consoleWarnings: string[] = [];
  page.on('console', msg => {
    if (msg.type() === 'warning') consoleWarnings.push(msg.text());
  });
  await page.route('**/lazy-light-link/fixture.html*', async route => {
    const response = await route.fetch();
    const html = (await response.text()).replace(
      '<head>',
      '<head><meta name="webui-nonce" content="light-csp-nonce"><link rel="stylesheet" nonce="light-csp-nonce" href="/lazy-light-link/already-loaded.css">',
    );
    await route.fulfill({
      response,
      body: html,
      headers: {
        ...response.headers(),
        'content-security-policy': "style-src 'nonce-light-csp-nonce'",
      },
    });
  });
  await page.route('**/lazy-light-link/already-loaded.css', route =>
    route.fulfill({ contentType: 'text/css', body: '.already-loaded { opacity: 1; }' }),
  );
  await page.route('**/lazy-light-link/low-warm.css', route =>
    route.fulfill({ contentType: 'text/css', body: '.low-warm { color: rgb(34, 85, 136); }' }),
  );
  await page.route('**/lazy-light-link/dynamic-card.css', route =>
    route.fulfill({ contentType: 'text/css', body: '.dynamic-light-card { color: rgb(17, 47, 83); }' }),
  );

  await page.goto('/lazy-light-link/fixture.html?mode=light-link');
  await page.waitForFunction(() => (document.querySelector('test-light-link-owner') as { $ready?: boolean })?.$ready);

  await page.evaluate(() => {
    if (window.__webui) delete window.__webui.nonce;
    (window as unknown as { __cspViolations: string[] }).__cspViolations = [];
    document.addEventListener('securitypolicyviolation', ev => {
      (window as unknown as { __cspViolations: string[] }).__cspViolations.push(
        `${ev.violatedDirective}:${ev.blockedURI}`,
      );
    });
  });

  // 1. Deduplication against existing <head> stylesheet (no duplicate <link> created).
  const headCountBefore = await page.locator('head link[href*="already-loaded.css"]').count();
  expect(headCountBefore).toBe(1);
  await page.evaluate(async () => {
    await window.__webuiPreloadStyles?.(['/lazy-light-link/already-loaded.css'], 'high');
  });
  expect(await page.locator('head link[href*="already-loaded.css"]').count()).toBe(1);

  // 2. Low-priority same-origin warming uses non-matching stylesheet (never rel="preload")
  //    and emits zero Blink unused-preload console warnings after >3s.
  const lowRel = await page.evaluate(async () => {
    let observed: { rel: string; media: string; nonce: string } | undefined;
    const origAppend = document.head.appendChild.bind(document.head);
    document.head.appendChild = ((node: Node) => {
      if (node instanceof HTMLLinkElement && node.href.includes('low-warm.css')) {
        observed = { rel: node.rel, media: node.media, nonce: node.nonce };
      }
      return origAppend(node);
    }) as typeof document.head.appendChild;
    try {
      await window.__webuiPreloadStyles?.(['/lazy-light-link/low-warm.css'], 'low');
    } finally {
      document.head.appendChild = origAppend;
    }
    return observed;
  });
  expect(lowRel).toEqual({ rel: 'stylesheet', media: 'not all', nonce: 'light-csp-nonce' });

  // 3. Dynamic Light-DOM stylesheet link receives meta[name="webui-nonce"] and applies under strict CSP.
  await page.evaluate(async () => {
    window.__webuiRegisterComponentStyles?.({
      version: 1,
      strategy: 'link',
      resources: { 'test-light-link-card': { kind: 'link', href: '/lazy-light-link/dynamic-card.css' } },
      closures: { 'test-light-link-card': ['test-light-link-card'] },
    });
    const card = document.createElement('test-light-link-card') as HTMLElement & { $whenRendered(): Promise<void> };
    document.body.append(card);
    await card.$whenRendered();
  });
  await expect(page.locator('.dynamic-light-card')).toHaveCSS('color', 'rgb(17, 47, 83)');
  const installedNonce = await page.locator('head link[data-webui-resource="test-light-link-card"]').evaluate(
    el => (el as HTMLLinkElement).nonce,
  );
  expect(installedNonce).toBe('light-csp-nonce');

  // Wait past Blink's 3-second unused-preload warning threshold and verify zero warnings/CSP violations.
  await page.waitForTimeout(3_200);
  cspViolations.push(...await page.evaluate(() => (window as unknown as { __cspViolations: string[] }).__cspViolations));
  expect(cspViolations).toEqual([]);
  expect(consoleWarnings.filter(w => w.includes('preloaded using link preload'))).toEqual([]);
});

for (const mode of ['light-link', 'link'] as const) {
  test(`$whenRendered() waits for pending Light-DOM link loads and settles cleanly on stylesheet error (${mode})`, async ({ page }) => {
    const gate = Promise.withResolvers<void>();
    await page.route('**/lazy-light-link/dynamic-card.css', async route => {
      await gate.promise;
      await route.fulfill({
        status: 200,
        contentType: 'text/css',
        body: '.dynamic-light-card { color: rgb(17, 47, 83); }',
      });
    });

    await page.goto(mode === 'light-link' ? '/lazy-light-link/fixture.html?mode=light-link' : '/lazy-light-link/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-light-link-owner') as { $ready?: boolean })?.$ready);

    // Mount a Light-DOM component while its stylesheet request is gated.
    await page.evaluate(() => {
      window.__webuiRegisterComponentStyles?.({
        version: 1,
        strategy: 'link',
        resources: { 'test-light-link-card': { kind: 'link', href: '/lazy-light-link/dynamic-card.css' } },
        closures: { 'test-light-link-card': ['test-light-link-card'] },
      });
      const w = window as unknown as { __cardState: string };
      w.__cardState = 'pending';
      const card = document.createElement('test-light-link-card') as HTMLElement & { $whenRendered(): Promise<void> };
      card.id = 'gated-card';
      document.body.append(card);
      void card.$whenRendered().then(
        () => { w.__cardState = `resolved:${getComputedStyle(card.querySelector('.dynamic-light-card')!).color}`; },
        err => { w.__cardState = `rejected:${String(err)}`; },
      );
    });

    await expect(page.locator('head link[data-webui-resource="test-light-link-card"]')).toHaveCount(1);
    await page.waitForTimeout(80);
    // $whenRendered() must still be waiting on STYLE_WORK while the stylesheet is in-flight.
    expect(await page.evaluate(() => (window as unknown as { __cardState: string }).__cardState)).toBe('pending');

    // Release the stylesheet: $whenRendered() resolves with styled DOM.
    gate.resolve();
    await expect.poll(() =>
      page.evaluate(() => (window as unknown as { __cardState: string }).__cardState),
    ).toBe('resolved:rgb(17, 47, 83)');

    // Now test 404 error settlement: $whenRendered() rejects cleanly without hanging and evicts the failed link.
    await page.route('**/lazy-light-link/broken-card.css', route =>
      route.fulfill({ status: 404, contentType: 'text/css', body: '' }),
    );
    const errorResult = await page.evaluate(async () => {
      window.__webuiRegisterComponentStyles?.({
        version: 1,
        strategy: 'link',
        resources: { 'test-light-link-broken': { kind: 'link', href: '/lazy-light-link/broken-card.css' } },
        closures: { 'test-light-link-broken': ['test-light-link-broken'] },
      });
      const card = document.createElement('test-light-link-broken') as HTMLElement & { $whenRendered(): Promise<void> };
      document.body.append(card);
      try {
        await card.$whenRendered();
        return 'resolved';
      } catch (err) {
        return `rejected:${err instanceof Error ? err.message : String(err)}`;
      }
    });
    expect(errorResult).toContain('rejected:');
    await expect(page.locator('head link[data-webui-resource="test-light-link-broken"]')).toHaveCount(0);
  });
}
