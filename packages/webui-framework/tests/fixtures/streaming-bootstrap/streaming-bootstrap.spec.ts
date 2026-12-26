// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

type TemplateMeta = Record<string, unknown>;
// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import { randomUUID } from 'node:crypto';
import { gzipSync } from 'node:zlib';
import type { StreamingFixtureAssets } from '@microsoft/webui-test-support/fixture-streaming';
import type { BoundaryBootstrap } from '../../../src/streaming-protocol.js';

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    window.__streamingCompletions = 0;
    window.addEventListener('webui:hydration-complete', () => {
      window.__streamingCompletions = (window.__streamingCompletions ?? 0) + 1;
    });
  });
});

for (const trustedTypes of [false, true]) {
  test(`processes streamed checkpoints before the application loads${trustedTypes ? ' with Trusted Types enforced' : ''}`, async ({
    page, request,
  }) => {
    const assets: StreamingFixtureAssets = await (await request.get('/streaming-bootstrap/assets')).json();
    expect(assets.coordinator.inputs.some(input =>
      /\/(?:hydration-batch|template-element|element|template-conditions)\.[jt]s$/.test(input))).toBe(false);
    const appGate = Promise.withResolvers<void>();
    await page.route(`**${assets.application}`, async (route) => {
      await appGate.promise;
      await route.continue();
    });
    const scripts: string[] = [];
    page.on('request', (req) => {
      if (req.resourceType() === 'script') scripts.push(new URL(req.url()).pathname);
    });
    const id = randomUUID();
    try {
      const response = await page.goto(
        `/streaming-bootstrap/fixture.html?id=${id}${trustedTypes ? '&trusted=1' : ''}`,
        { waitUntil: 'commit' },
      );
      await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:0:update').length === 1);
      await expect(page.locator('h1')).toHaveText('Server-rendered before application startup');
      await expect(page.locator('test-stream-parent button')).toHaveText('Nested: 0');
      await expect(page.locator('test-stream-parent button')).toHaveCSS('color', 'rgb(17, 34, 51)');
      expect(await page.evaluate(() => ({
        loading: document.readyState === 'loading',
        application: window.__streamingApplicationStarted,
        defined: !!customElements.get('test-stream-parent'),
        state: window.__webui?.state,
        completions: window.__streamingCompletions,
      }))).toEqual({
        loading: true, application: undefined, defined: false, state: undefined, completions: 0,
      });
      const early = new Set([assets.coordinator.src, ...assets.coordinator.imports]);
      expect(scripts.length).toBeGreaterThan(0);
      expect(scripts.every((src) => early.has(src))).toBe(true);
      const payloads = await Promise.all([...new Set(scripts)].map(async (src) => {
        const response = await request.get(src);
        expect(response.ok()).toBe(true);
        return response.body();
      }));
      const rawBytes = payloads.reduce((sum, body) => sum + body.length, 0);
      const gzipBytes = payloads.reduce((sum, body) => sum + gzipSync(body).length, 0);
      console.log(JSON.stringify({ earlyStreaming: { trustedTypes, rawBytes, gzipBytes, scripts } }));
      expect(rawBytes).toBeLessThanOrEqual(32 * 1024);
      expect(gzipBytes).toBeLessThanOrEqual(11 * 1024);
      await expect(page.locator('script[data-webui-boundary], webui-hydrate')).toHaveCount(0);

      await request.post(`/streaming-bootstrap/release?id=${id}`);
      await page.waitForFunction(() => performance.getEntriesByName('webui:streaming:terminal').length === 1);
      expect(await page.evaluate(() => window.__streamingCompletions)).toBe(0);
      expect(response).not.toBeNull();
      const html = await response!.text();
      const records = [...html.matchAll(/<script [^>]*data-webui-boundary[^>]*>([\s\S]*?)<\/script>/g)]
        .map(match => JSON.parse(match[1]) as [number, number, number, BoundaryBootstrap]);
      const earlyStyles = records.find(([, kind]) => kind === 1)?.[3].componentStyles.resources;
      const lateStyles = records.find(([, kind]) => kind === 0)?.[3].componentStyles.resources;
      expect(earlyStyles?.['test-stream-counter']).toEqual({ kind: 'style', css: null });
      expect(earlyStyles?.['test-stream-parent']).toEqual({
        kind: 'style', css: expect.stringContaining('</STYLE>'),
      });
      expect(earlyStyles?.['test-stream-badge']).toEqual({
        kind: 'style', css: expect.stringContaining('#654'),
      });
      expect(lateStyles?.['test-stream-counter']).toBeUndefined();
      expect(lateStyles?.['test-stream-static']).toEqual({ kind: 'style', css: null });
      const counterStyles = [...html.matchAll(/<style\b[^>]* data-webui-resource="test-stream-counter"[^>]*>/g)]
        .map(([opening]) => opening);
      expect(counterStyles).toHaveLength(2);
      expect(counterStyles[0]).toContain(' data-ws-style');
      expect(counterStyles[1]).not.toContain(' data-ws-style');
      await expect(page.locator('test-stream-static p')).toHaveCSS('color', 'rgb(68, 85, 102)');
      appGate.resolve();
      await page.waitForFunction(() => window.__streamingCompletions === 1);

      await expect(page.locator('test-stream-parent button')).toHaveText('Nested: 1');
      await expect(page.locator('test-stream-parent .active')).toHaveText('Active');
      const order = await page.evaluate(() => window.__streamingActivationOrder ?? []);
      expect(order.filter((name) =>
        name === 'test-stream-parent' || name === 'test-stream-counter:Nested',
      )).toEqual(['test-stream-parent', 'test-stream-counter:Nested']);
      expect(order.filter((name) => name === 'test-stream-counter:Last')).toHaveLength(1);
      await page.locator('test-stream-parent button').click();
      await expect(page.locator('test-stream-parent button')).toHaveText('Nested: 2');
      await expect(page.locator(
        '[data-ws], [data-ws-style], script[data-webui-boundary], webui-hydrate',
      )).toHaveCount(0);
      expect(await page.evaluate(() => window.__webui?.state)).toBeUndefined();

      // Remove both SSR copies before mounting; a later mount cannot read either.
      const hydrationOrigin = await page.evaluate(() => {
        const parent = document.querySelector('test-stream-parent') as HTMLElement & {
          setState(state: Record<string, unknown>): void;
          $hydratedFromSSR: boolean;
        };
        const nestedCounter = parent.shadowRoot?.querySelector('test-stream-counter') as
          | (HTMLElement & { $hydratedFromSSR: boolean })
          | null;
        const outerCounter = document.querySelector('test-stream-counter') as
          | (HTMLElement & { $hydratedFromSSR: boolean })
          | null;
        const ssrFlags = {
          parent: parent.$hydratedFromSSR,
          nestedCounter: nestedCounter?.$hydratedFromSSR,
          outerCounter: outerCounter?.$hydratedFromSSR,
        };
        nestedCounter?.remove();
        outerCounter?.remove();
        parent.setState({ showBadge: true });
        const counter = document.createElement('test-stream-counter') as HTMLElement & {
          $hydratedFromSSR: boolean;
        };
        counter.id = 'client-mount';
        document.body.appendChild(counter);
        const badge = parent.shadowRoot?.querySelector('test-stream-badge') as
          | (HTMLElement & { $hydratedFromSSR: boolean })
          | null;
        return {
          ...ssrFlags,
          clientCounter: counter.$hydratedFromSSR,
          clientBadge: badge?.$hydratedFromSSR,
        };
      });
      expect(hydrationOrigin).toEqual({
        parent: true,
        nestedCounter: true,
        outerCounter: true,
        clientCounter: false,
        clientBadge: false,
      });
      await expect(page.locator('#client-mount button')).toHaveCSS('color', 'rgb(17, 34, 51)');
      await expect(page.locator('test-stream-badge b')).toHaveCSS('color', 'rgb(102, 85, 68)');
      expect(await page.evaluate(() => window.__streamingCompletions)).toBe(1);
    } finally {
      appGate.resolve();
      await request.post(`/streaming-bootstrap/release?id=${id}`);
    }
  });
}

test('reuses bundled inline CSS after removing its streamed source hosts', async ({ page, request }) => {
  const assets: StreamingFixtureAssets = await (await request.get('/streaming-bootstrap/assets')).json();
  const gate = Promise.withResolvers<void>();
  await page.route(`**${assets.coordinator.src}`, async route => {
    await gate.promise;
    await route.continue();
  });
  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/fixture.html?id=${id}&bundled=1`, { waitUntil: 'commit' });
    const ssrHosts = page.locator('test-stream-bundle');
    // Read the native checkpoint and its source before the coordinator consumes them.
    await page.locator('webui-hydrate').waitFor({ state: 'attached' });
    const source = ssrHosts.locator('style[data-ws-style]');
    const resourceId = await source.getAttribute('data-webui-resource');
    if (!resourceId) throw new Error('The streamed stylesheet is missing its resource key.');
    const record = await page.locator('script[data-webui-boundary]').textContent();
    const [, , , { componentStyles }] =
      JSON.parse(record ?? '') as [number, number, number, BoundaryBootstrap];
    expect(componentStyles.resources[resourceId]).toEqual({
      kind: 'style',
      css: null,
      members: ['test-stream-bundle-base', 'test-stream-bundle-override'],
    });
    expect(componentStyles.closures['test-stream-bundle']).toEqual([resourceId]);
    // The base background survives, and the later equal-specificity color wins.
    await expect(ssrHosts.locator('.bundle-probe')).toHaveCSS('background-color', 'rgb(232, 244, 255)');
    await expect(ssrHosts.locator('.bundle-probe')).toHaveCSS('color', 'rgb(20, 66, 114)');

    gate.resolve();
    await page.waitForFunction(() => performance.getEntriesByName('webui:boundary:0').length === 1);
    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
    const sheets = page.locator(`style[data-webui-resource=${JSON.stringify(resourceId)}]`);
    await expect(ssrHosts).toHaveCount(2);
    await expect(ssrHosts.locator(sheets)).toHaveCount(2);
    await ssrHosts.evaluateAll(hosts => hosts.forEach(host => host.remove()));
    await expect(ssrHosts).toHaveCount(0);
    await expect(sheets).toHaveCount(0);

    await page.evaluate(() => {
      const host = document.createElement('test-stream-bundle');
      host.id = 'client-bundle';
      document.body.appendChild(host);
      const second = document.createElement('test-stream-bundle');
      second.id = 'client-bundle-2';
      document.body.appendChild(second);
    });
    const mounted = page.locator('#client-bundle');
    await expect(mounted.locator(sheets)).toHaveCount(0);
    const adopted = await page.evaluate(() => {
      const first = document.getElementById('client-bundle')?.shadowRoot?.adoptedStyleSheets;
      const second = document.getElementById('client-bundle-2')?.shadowRoot?.adoptedStyleSheets;
      return {
        firstCount: first?.length ?? 0,
        shared: Boolean(first?.[0]) && first?.[0] === second?.[0],
      };
    });
    expect(adopted).toEqual({ firstCount: 1, shared: true });
    await expect(mounted.locator('.bundle-probe')).toHaveCSS('background-color', 'rgb(232, 244, 255)');
    await expect(mounted.locator('.bundle-probe')).toHaveCSS('color', 'rgb(20, 66, 114)');
  } finally {
    gate.resolve();
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});

test('does not publish inventory or activate a checkpoint with a missing inline stylesheet', async ({
  page, request,
}) => {
  const assets: StreamingFixtureAssets = await (await request.get('/streaming-bootstrap/assets')).json();
  const gate = Promise.withResolvers<void>();
  const errors: string[] = [];
  page.on('console', message => {
    if (message.type() === 'error') errors.push(message.text());
  });
  await page.route(`**${assets.coordinator.src}`, async route => {
    await gate.promise;
    await route.continue();
  });
  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/fixture.html?id=${id}`, { waitUntil: 'commit' });
    const source = page.locator('test-stream-counter style[data-ws-style]');
    await expect(source).toHaveCount(1);
    await source.evaluate(node => node.removeAttribute('data-ws-style'));
    gate.resolve();
    await expect.poll(() => errors.find(error => error.includes('Missing inline component stylesheet')))
      .toMatch(/: test-stream-counter\.$/);
    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForLoadState('load');
    expect(await page.evaluate(() => ({
      completions: window.__streamingCompletions,
      commits: performance.getEntriesByName('webui:boundary:0').length,
      styleInventory: window.__webui?.styleInventory,
    }))).toEqual({ completions: 0, commits: 0, styleInventory: undefined });
  } finally {
    gate.resolve();
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});

test('keeps definitions deferred when the application arrives before the coordinator', async ({
  page, request,
}) => {
  const assets: StreamingFixtureAssets = await (await request.get('/streaming-bootstrap/assets')).json();
  const bootstrapGate = Promise.withResolvers<void>();
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.route(`**${assets.coordinator.src}`, async (route) => {
    await bootstrapGate.promise;
    await route.continue();
  });
  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/fixture.html?id=${id}&early=1&before=1`, { waitUntil: 'commit' });
    await page.waitForFunction(() => window.__streamingApplicationStarted);
    expect(await page.evaluate(() => ({
      coordinator: !!customElements.get('webui-hydrate'),
      component: !!customElements.get('test-stream-counter'),
      complete: window.__streamingCompletions,
    }))).toEqual({ coordinator: false, component: false, complete: 0 });
    bootstrapGate.resolve();
    await page.waitForFunction(() => !!customElements.get('webui-hydrate'));

    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
    expect(await page.evaluate(() => {
      const ctor = customElements.get('test-stream-counter') as
        (CustomElementConstructor & { observedAttributes: string[] }) | undefined;
      return ctor?.observedAttributes;
    })).toContain('label');
    await expect(page.locator('test-stream-parent button')).toHaveText('Nested: 1');
    expect(errors).toEqual([]);
  } finally {
    bootstrapGate.resolve();
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});

test('loads compiler-owned host support on demand without loading application code', async ({ page, request }) => {
  const assets: StreamingFixtureAssets = await (await request.get('/streaming-bootstrap/assets')).json();
  const scripts: string[] = [];
  page.on('request', (req) => {
    if (req.resourceType() === 'script') scripts.push(new URL(req.url()).pathname);
  });
  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/fixture.html?id=${id}&static=1`, { waitUntil: 'commit' });
    await page.waitForFunction(() =>
      !!customElements.get('test-stream-static') &&
      !document.querySelector('test-stream-static')?.hasAttribute('data-ws'),
    );
    await expect(page.locator('test-stream-static p')).toHaveText('Static: Ready');
    expect(scripts).toContain(assets.templateHostRuntime);
    expect(scripts).not.toContain(assets.application);
    expect(await page.evaluate(() => window.__streamingApplicationStarted)).toBeUndefined();
    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
    await expect(page.locator('[data-ws], script[data-webui-boundary], webui-hydrate')).toHaveCount(0);
  } finally {
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});

test('fails closed and releases pending roots when the demanded host runtime cannot load', async ({
  page, request,
}) => {
  const assets: StreamingFixtureAssets = await (await request.get('/streaming-bootstrap/assets')).json();
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(message.text());
  });
  await page.route(`**${assets.templateHostRuntime}`, (route) => route.abort('failed'));
  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/fixture.html?id=${id}&static=1`, { waitUntil: 'commit' });
    await expect.poll(() => errors.some((error) => error.includes('failed to load template-host runtime'))).toBe(true);
    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForLoadState('load');
    expect(await page.evaluate(() => window.__streamingCompletions)).toBe(0);
    await expect(page.locator('[data-ws], script[data-webui-boundary], webui-hydrate')).toHaveCount(0);
  } finally {
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});

test('joins navigation readiness for scriptless templates before any streamed host needs the runtime', async ({
  page, request,
}) => {
  const id = randomUUID();
  try {
    await page.goto(`/streaming-bootstrap/fixture.html?id=${id}&before=1`, { waitUntil: 'commit' });
    await page.waitForFunction(() => !!customElements.get('webui-hydrate'));
    const payload: {
      templates: Record<string, TemplateMeta>;
      componentStyles: unknown;
    } = await (await request.get('/streaming-bootstrap/static-templates')).json();
    const defined = await page.evaluate(async (data) => {
      const waits: PromiseLike<unknown>[] = [];
      window.dispatchEvent(new CustomEvent('webui:templates-registered', {
        detail: {
          ...data,
          waitUntil: (promise: PromiseLike<unknown>): void => { waits.push(promise); },
        },
      }));
      await Promise.all(waits);
      return !!customElements.get('test-stream-static');
    }, payload);
    expect(defined).toBe(true);
    expect(await page.evaluate(() => window.__streamingApplicationStarted)).toBeUndefined();
    await page.evaluate(() => {
      const host = document.createElement('test-stream-static') as HTMLElement & {
        setState(state: Record<string, unknown>): void;
      };
      document.body.appendChild(host);
      host.setState({ label: 'Navigation' });
    });
    await expect(page.locator('test-stream-static p')).toHaveText('Static: Navigation');
    await request.post(`/streaming-bootstrap/release?id=${id}`);
    await page.waitForFunction(() => window.__streamingCompletions === 1);
  } finally {
    await request.post(`/streaming-bootstrap/release?id=${id}`);
  }
});

test('keeps ordinary rendering and hydration independent of streaming mode', async ({ page }) => {
  await page.goto('/streaming-bootstrap/fixture.html?ordinary=1');
  await page.waitForFunction(() => window.__streamingCompletions === 1);
  expect(await page.evaluate(() => customElements.get('webui-hydrate'))).toBeUndefined();
  await expect(page.locator('test-stream-parent button')).toHaveText('Nested: 0');
  await page.locator('test-stream-parent button').click();
  await expect(page.locator('test-stream-parent button')).toHaveText('Nested: 1');
  await expect(page.locator('meta[name="webui-streaming"], [data-ws], webui-hydrate')).toHaveCount(0);
});
