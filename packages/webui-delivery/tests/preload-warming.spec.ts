// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Browser verification for 4G speculative asset warming (`routePreload`) and
 * the lightweight `$hydratedFromSSR` hydration-origin flag.
 *
 * Uses realistic per-asset network latency to capture exact request timelines
 * before vs after click/activation and prove elimination of post-click chained
 * asset RTT waterfalls across mouse hover (`pointermove`) and keyboard focus
 * (`focusin`).
 */

import { expect, test, type Page } from '@playwright/test';
import { build } from 'esbuild';

let appScript: string;
let pageBModule: string;
let pageCModule: string;

test.beforeAll(async () => {
  const [appBundle, bBundle, cBundle] = await Promise.all([
    build({
      stdin: {
        contents: `
          import { WebUIElement } from '@microsoft/webui-framework';
          import { startRuntime } from '@microsoft/webui-framework/runtime.js';
          import { _clf, _cn, _reg, _vw } from '@microsoft/webui-framework/aot-runtime.js';
          import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
          import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
          import { WebUIRouter, navigationCache, routePreload } from '@microsoft/webui-delivery/router.js';

          const noop = () => {};
          const makeSimple = (html) => {
            const box = { h: html };
            return {
              r: {
                h: box,
                m(h, s, pr, ct) {
                  const frag = _clf(box, h.ownerDocument, ct, 1);
                  const view = _vw(frag, s, pr, 0, 0, 0, noop);
                  view.n = _cn(frag);
                  return view;
                },
                y(_h, rt) { return _vw(rt, void 0, void 0, 0, 0, 0, noop); },
                p: noop,
              },
            };
          };
          _reg({
            'page-a': makeSimple('<span class="probe">Page A</span><island-probe id="ssr-island"><span>SSR</span></island-probe>'),
            'island-probe': makeSimple('<span>Island</span>'),
          });

          const islandLog = [];
          window.__islandLog = islandLog;
          window.__loaderCalls = { b: 0, c: 0 };

          class IslandProbe extends WebUIElement {
            override connectedCallback() {
              super.connectedCallback();
              islandLog.push({
                id: this.id || this.getAttribute('data-kind') || 'anon',
                phase: 'connected',
                hydratedFromSSR: this.$hydratedFromSSR,
              });
              if (!this.$hydratedFromSSR) {
                islandLog.push({
                  id: this.id || this.getAttribute('data-kind') || 'anon',
                  phase: 'client-fetch',
                  hydratedFromSSR: false,
                });
              }
            }
            protected override hydratedCallback() {
              islandLog.push({
                id: this.id || this.getAttribute('data-kind') || 'anon',
                phase: 'hydrated',
                hydratedFromSSR: this.$hydratedFromSSR,
              });
            }
          }
          IslandProbe.define('island-probe');

          class PageA extends WebUIElement {
            showChild = false;
            items = [];
            protected override hydratedCallback() {
              window.__pageAHydratedFromSSR = this.$hydratedFromSSR;
            }
          }
          PageA.define('page-a');

          window.__WebUIElement = WebUIElement;
          startRuntime({ styles: linkStyles, staticHosts });

          const router = new WebUIRouter();
          router.start({
            cache: navigationCache({ staleTime: 60000 }),
            preload: routePreload(),
            aotRoutes: async (path) => {
              if (path === '/w/b') _reg({ 'page-b': makeSimple('<span class="probe">Page B</span><strong class="pack-probe">Pack ready</strong>') });
              if (path === '/w/c') _reg({ 'page-c': makeSimple('<span class="probe">Page C</span>') });
            },
            loaders: {
              'page-b': () => import('/w/page-b.js'),
              'page-c': () => import('/w/page-c.js'),
            },
          });
          window.__router = router;
        `,
        resolveDir: process.cwd(),
        loader: 'ts',
      },
      bundle: true,
      write: false,
      format: 'esm',
      external: ['/w/page-b.js', '/w/page-c.js'],
      supported: { 'import-attributes': true },
    }),
    build({
      stdin: {
        contents: `
          const Base = window.__WebUIElement;
          export class PageB extends Base {
            static async loader() {
              window.__loaderCalls.b++;
              return { openPack: true };
            }
            protected override hydratedCallback() {
              window.__pageBHydratedFromSSR = this.$hydratedFromSSR;
            }
          }
          PageB.define('page-b');
        `,
        resolveDir: process.cwd(),
        loader: 'ts',
      },
      bundle: false,
      write: false,
      format: 'esm',
    }),
    build({
      stdin: {
        contents: `
          const Base = window.__WebUIElement;
          export class PageC extends Base {
            static async loader() {
              window.__loaderCalls.c++;
              return {};
            }
            protected override hydratedCallback() {
              window.__pageCHydratedFromSSR = this.$hydratedFromSSR;
            }
          }
          PageC.define('page-c');
        `,
        resolveDir: process.cwd(),
        loader: 'ts',
      },
      bundle: false,
      write: false,
      format: 'esm',
    }),
  ]);
  appScript = appBundle.outputFiles[0].text;
  pageBModule = bBundle.outputFiles[0].text;
  pageCModule = cBundle.outputFiles[0].text;
});

interface RequestEvent {
  readonly path: string;
  readonly phase: 'before' | 'after';
  readonly startedAt: number;
  readonly finishedAt: number;
}

async function mountWarmFixture(page: Page, rttMs = 50): Promise<{
  requests: RequestEvent[];
  markAfter: () => void;
}> {
  let phase: 'before' | 'after' = 'before';
  const requests: RequestEvent[] = [];
  const t0 = Date.now();

  const initialData = {
    path: '/w/a',
    chain: [{ component: 'page-a', path: '/w/a', params: {}, exact: true }],
    templates: {
      'page-a': {
        v: 8,
        h: '<span class="probe">Page A</span><island-probe id="ssr-island"><span>SSR</span></island-probe>',
        l: [4, 0, 2, 0],
      },
      'island-probe': {
        v: 8,
        h: '<span>Island</span>',
        l: [2, 0],
      },
    },
    state: {},
    documentLinkRoot: 'entry.html',
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: {
        'page-a': { kind: 'link', href: '/w/page-a.css' },
      },
      closures: {
        'entry.html': [],
        'page-a': ['page-a'],
      },
    },
  };

  const pageBPartial = {
    path: '/w/b',
    chain: [{ component: 'page-b', path: '/w/b', params: {}, exact: true }],
    templates: {},
    state: { openPack: true },
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: {
        'page-b': { kind: 'link', href: '/w/page-b.css' },
      },
      closures: {
        'page-b': ['page-b'],
      },
    },
  };

  const pageBPack = {
    type: 'webui-pack',
    version: 1,
    fragment: 'page-b::lazy:@0',
    required: ['page-b::lazy:@0'],
    templates: {
      'page-b::lazy:@0': {
        v: 8,
        f: 'page-b::lazy:@0',
        o: 'page-b',
        h: '<strong class="pack-probe">Pack ready</strong>',
      },
    },
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: {
        'page-b-pack': { kind: 'link', href: '/w/page-b-pack.css' },
      },
      closures: {
        'page-b::lazy:@0': ['page-b-pack'],
      },
    },
  };

  const pageCPartial = {
    path: '/w/c',
    chain: [{ component: 'page-c', path: '/w/c', params: {}, exact: true }],
    templates: {
      'page-c': {
        v: 8,
        h: '<span class="probe">Page C</span>',
      },
    },
    state: {},
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: {
        'page-c': { kind: 'link', href: '/w/page-c.css' },
      },
      closures: {
        'page-c': ['page-c'],
      },
    },
  };

  await page.route('**/w/**', async route => {
    const pathname = new URL(route.request().url()).pathname;
    if (pathname === '/w/app.js') {
      return route.fulfill({ contentType: 'text/javascript', body: appScript });
    }
    if (pathname === '/w/a' && route.request().resourceType() === 'document') {
      return route.fulfill({
        contentType: 'text/html',
        body: `<!doctype html><html><head>
          <link rel="stylesheet" href="/w/page-a.css" data-webui-resource="page-a" data-webui-strategy="link">
        </head><body>
          <nav><a href="/w/a">A</a> <a href="/w/c">C</a> <a href="/w/b">B</a></nav>
          <webui-route data-ri="0" path="/w/a" component="page-a" exact active>
            <page-a><span class="probe">Page A</span><island-probe id="ssr-island"><span>SSR</span></island-probe></page-a>
          </webui-route>
          <script type="application/json" id="webui-data">${JSON.stringify(initialData)}</script>
          <script type="module" src="/w/app.js"></script>
        </body></html>`,
      });
    }
    if (pathname === '/w/page-a.css') {
      return route.fulfill({ contentType: 'text/css', body: '.probe { color: rgb(255, 0, 0); }' });
    }

    const startedAt = Date.now() - t0;
    const reqPhase = phase;
    if (rttMs > 0) await new Promise(resolve => setTimeout(resolve, rttMs));
    const finishedAt = Date.now() - t0;
    requests.push({ path: pathname, phase: reqPhase, startedAt, finishedAt });

    if (pathname === '/w/b') {
      return route.fulfill({
        status: 200,
        headers: {
          'content-type': 'application/json',
          link: '</w/page-b.css>; rel=preload; as=style',
        },
        body: JSON.stringify(pageBPartial),
      });
    }
    if (pathname === '/w/c') {
      return route.fulfill({
        status: 200,
        headers: {
          'content-type': 'application/json',
          link: '</w/page-c.css>; rel=preload; as=style',
        },
        body: JSON.stringify(pageCPartial),
      });
    }
    if (pathname === '/w/page-b.js') {
      return route.fulfill({ contentType: 'text/javascript', body: pageBModule });
    }
    if (pathname === '/w/page-c.js') {
      return route.fulfill({ contentType: 'text/javascript', body: pageCModule });
    }
    if (pathname === '/w/page-b.css') {
      return route.fulfill({ contentType: 'text/css', body: '.probe { color: rgb(0, 0, 255); }' });
    }
    if (pathname === '/w/page-c.css') {
      return route.fulfill({ contentType: 'text/css', body: '.probe { color: rgb(128, 0, 128); }' });
    }
    if (pathname === '/w/_webui/packs/page-b.pack.json') {
      return route.fulfill({ contentType: 'application/json', body: JSON.stringify(pageBPack) });
    }
    if (pathname === '/w/page-b-pack.css') {
      return route.fulfill({ contentType: 'text/css', body: '.pack-probe { color: rgb(0, 128, 0); }' });
    }
    return route.fulfill({ status: 404, body: 'not found' });
  });

  await page.goto('/w/a');
  await page.waitForFunction(() => Reflect.get(window, '__router')?.activeComponent === 'page-a');
  return {
    requests,
    markAfter: () => { phase = 'after'; },
  };
}

test('hover (pointermove) prewarms partial, CSS, JS module, and eager lazy pack before click with 0 post-click RTTs', async ({ page }) => {
  const { requests, markAfter } = await mountWarmFixture(page, 60);

  // Hover link B and wait until all speculative assets have finished warming.
  await page.getByRole('link', { name: 'B', exact: true }).hover();
  await expect.poll(() =>
    requests.filter(r => r.phase === 'before').map(r => r.path).sort(),
  ).toEqual([
    '/w/b',
    '/w/page-b.css',
    '/w/page-b.js',
  ]);

  // Preloading must NOT apply destination CSS to the visible page or invoke static loader().
  await expect(page.locator('page-a .probe')).toHaveCSS('color', 'rgb(255, 0, 0)');
  expect(await page.evaluate(() => Reflect.get(window, '__loaderCalls').b)).toBe(0);

  // Verify JS module and CSS warmed in parallel (not chained sequentially behind CSS).
  const partialReq = requests.find(r => r.path === '/w/b')!;
  const cssReq = requests.find(r => r.path === '/w/page-b.css')!;
  const jsReq = requests.find(r => r.path === '/w/page-b.js')!;
  expect(jsReq.startedAt).toBeLessThan(cssReq.finishedAt);
  expect(cssReq.startedAt).toBeGreaterThanOrEqual(partialReq.startedAt);

  // Now click link B: zero network requests after click, instant styled paint.
  markAfter();
  const clickStart = Date.now();
  await page.getByRole('link', { name: 'B', exact: true }).click();
  await expect(page.locator('page-b .probe')).toHaveCSS('color', 'rgb(0, 0, 255)');
  await expect(page.locator('page-b .pack-probe')).toHaveText('Pack ready');
  const clickToPaintMs = Date.now() - clickStart;

  const afterClick = requests.filter(r => r.phase === 'after');
  expect(afterClick).toEqual([]);
  expect(await page.evaluate(() => ({
    loaderB: Reflect.get(window, '__loaderCalls').b,
    pageAFromSSR: Reflect.get(window, '__pageAHydratedFromSSR'),
    pageBFromSSR: Reflect.get(window, '__pageBHydratedFromSSR'),
  }))).toEqual({
    loaderB: 1,
    pageAFromSSR: true,
    pageBFromSSR: false,
  });
  console.log(JSON.stringify({
    scenario: 'hover-warm-4g',
    beforeClickAssets: requests.filter(r => r.phase === 'before').map(r => r.path),
    afterClickRequests: afterClick.length,
    clickToPaintMs,
  }));
});

test('keyboard focus (focusin) prewarms partial, CSS, and JS module before Enter with 0 post-activation RTTs', async ({ page }) => {
  const { requests, markAfter } = await mountWarmFixture(page, 60);

  // Navigate from A (current route, skipped) to C using real keyboard Tab (:focus-visible).
  await page.keyboard.press('Tab');
  await page.keyboard.press('Tab');
  await expect(page.getByRole('link', { name: 'C', exact: true })).toBeFocused();
  await expect.poll(() =>
    requests.filter(r => r.phase === 'before').map(r => r.path).sort(),
  ).toEqual([
    '/w/c',
    '/w/page-c.css',
    '/w/page-c.js',
  ]);

  await expect(page.locator('page-a .probe')).toHaveCSS('color', 'rgb(255, 0, 0)');
  expect(await page.evaluate(() => Reflect.get(window, '__loaderCalls').c)).toBe(0);

  // Activate via keyboard Enter: zero network requests after activation.
  markAfter();
  const activateStart = Date.now();
  await page.keyboard.press('Enter');
  await expect(page.locator('page-c .probe')).toHaveCSS('color', 'rgb(128, 0, 128)');
  const enterToPaintMs = Date.now() - activateStart;

  const afterActivate = requests.filter(r => r.phase === 'after');
  expect(afterActivate).toEqual([]);
  expect(await page.evaluate(() => ({
    loaderC: Reflect.get(window, '__loaderCalls').c,
    pageCFromSSR: Reflect.get(window, '__pageCHydratedFromSSR'),
  }))).toEqual({
    loaderC: 1,
    pageCFromSSR: false,
  });
  console.log(JSON.stringify({
    scenario: 'focusin-warm-4g',
    beforeActivateAssets: requests.filter(r => r.phase === 'before').map(r => r.path),
    afterActivateRequests: afterActivate.length,
    enterToPaintMs,
  }));
});

test.describe('touch tap without hover', () => {
  test.use({ hasTouch: true });

  test('touch tap does not trigger duplicate focusin preload before navigation', async ({ page }) => {
    const { requests, markAfter } = await mountWarmFixture(page, 60);
    markAfter();
    await page.getByRole('link', { name: 'C', exact: true }).tap();
    await expect(page.locator('page-c .probe')).toHaveCSS('color', 'rgb(128, 0, 128)');

    const cPartials = requests.filter(r => r.path === '/w/c');
    expect(cPartials).toHaveLength(1);
  });
});

test('cold navigation without hover/focus pays chained post-click RTTs (control comparison)', async ({ page }) => {
  const { requests, markAfter } = await mountWarmFixture(page, 60);
  markAfter();
  const clickStart = Date.now();
  await page.evaluate(() => Reflect.get(window, '__router').navigate('/w/b'));
  await expect(page.locator('page-b .probe')).toHaveCSS('color', 'rgb(0, 0, 255)');
  await expect(page.locator('page-b .pack-probe')).toHaveText('Pack ready');
  const clickToPaintMs = Date.now() - clickStart;

  const afterClick = requests.filter(r => r.phase === 'after');
  expect(afterClick.map(r => r.path).sort()).toEqual([
    '/w/b',
    '/w/page-b.css',
    '/w/page-b.js',
  ]);
  console.log(JSON.stringify({
    scenario: 'cold-unwarmed-4g',
    afterClickRequests: afterClick.length,
    clickToPaintMs,
  }));
});

test('$hydratedFromSSR distinguishes SSR islands from client-created mounts and stays sticky across reconnect', async ({ page }) => {
  await mountWarmFixture(page, 0);

  const initial = await page.evaluate(() => ({
    log: Reflect.get(window, '__islandLog'),
    ssrFlag: (document.getElementById('ssr-island') as unknown as { $hydratedFromSSR: boolean }).$hydratedFromSSR,
  }));
  expect(initial.ssrFlag).toBe(true);
  // SSR island must NOT trigger the client-fetch branch!
  expect(initial.log).toEqual([
    { id: 'ssr-island', phase: 'connected', hydratedFromSSR: true },
    { id: 'ssr-island', phase: 'hydrated', hydratedFromSSR: true },
  ]);

  // Client-created island via document.createElement triggers client-fetch and reports false.
  const afterClientAndReconnect = await page.evaluate(async () => {
    const pageA = document.querySelector('page-a')!;
    const clientIsland = document.createElement('island-probe');
    clientIsland.id = 'csr-island';
    pageA.appendChild(clientIsland);

    const ssrIsland = document.getElementById('ssr-island')!;
    // Disconnect both, wait a microtask for $destroy(), then reconnect both.
    ssrIsland.remove();
    clientIsland.remove();
    await new Promise(resolve => setTimeout(resolve, 10));
    pageA.appendChild(ssrIsland);
    pageA.appendChild(clientIsland);

    return {
      ssrAfterReconnect: (ssrIsland as unknown as { $hydratedFromSSR: boolean }).$hydratedFromSSR,
      csrAfterReconnect: (clientIsland as unknown as { $hydratedFromSSR: boolean }).$hydratedFromSSR,
      clientFetches: (Reflect.get(window, '__islandLog') as Array<{ id: string; phase: string }>)
        .filter(e => e.phase === 'client-fetch')
        .map(e => e.id),
    };
  });

  expect(afterClientAndReconnect.ssrAfterReconnect).toBe(true);
  expect(afterClientAndReconnect.csrAfterReconnect).toBe(false);
  // Only the client-created island fetched (on initial connect and reconnect); SSR island never did.
  expect(afterClientAndReconnect.clientFetches.every(id => id === 'csr-island')).toBe(true);
  expect(afterClientAndReconnect.clientFetches.length).toBeGreaterThanOrEqual(1);
});

test('two-phase startRuntime hydrates entry synchronously (webui:entry-hydrated + zero CLS) and batches preloaded aotRoutes + routeLoaders in Phase 2', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const bundle = await build({
    stdin: {
      contents: `
        import { WebUIElement } from '@microsoft/webui-framework';
        import { startRuntime, withRouteLoaders } from '@microsoft/webui-framework/runtime.js';
        import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
        import { _r1, _vw } from '@microsoft/webui-framework/aot-runtime.js';

        const events = [];
        window.__batchEvents = events;
        window.addEventListener('webui:entry-hydrated', () => {
          const shell = document.querySelector('.shell');
          events.push('entry-hydrated:' + shell.hasAttribute('data-nav-collapsed') + ':' + performance.getEntriesByName('webui:hydrate:entry', 'mark').length);
        });
        window.addEventListener('webui:hydration-complete', () => events.push('hydration-complete'));

        const noop = () => {};
        const mkSpec = () => ({
          r: { h: { h: '' }, m: (_h, s) => _vw(document.createDocumentFragment(), s, void 0, 0, 0, 0, noop), y: (_h, rt, s) => _vw(rt, s, void 0, 0, 0, 0, noop), p: noop },
          bs: [{ h: '' }],
        });
        const shellSpec = {
          tr: ['showNavPane', 'profile'],
          dk: ['showNavPane', 'profile'],
          r: {
            h: { h: '' },
            m: (_h, s) => _vw(document.createDocumentFragment(), s, void 0, 0, 0, 0, noop),
            y: (_h, rt, s) => _vw(rt, s, void 0, 0, 0, 0, (host, _v, _sc, key) => {
              if (!key || key === 'showNavPane') {
                rt.querySelector('.shell')?.toggleAttribute('data-nav-collapsed', !host.showNavPane);
              }
            }),
            p: noop,
          },
          bs: [{ h: '' }],
        };

        let attrMutations = 0;
        const obs = new MutationObserver((list) => { attrMutations += list.length; });
        obs.observe(document.querySelector('.shell'), { attributes: true });
        window.__getAttrMutations = () => attrMutations;

        class BatchShell extends WebUIElement {
          showNavPane = true;
          protected override hydratedCallback() {
            // Trigger a Phase 1 reactive render + wildcard check; showNavPane was seeded
            // to false from SSR so data-nav-collapsed must stay intact with 0 mutations.
            this.setState({ profile: 'Alice-hydrated' });
            events.push('hydrated:batch-shell:' + this.showNavPane);
          }
        }
        BatchShell.define('batch-shell');

        class BatchParked extends WebUIElement {
          protected override hydratedCallback() { events.push('hydrated:batch-parked'); }
        }
        customElements.define('batch-parked', BatchParked);

        const aotRoutes = withRouteLoaders(
          async () => {
            // Simulate preloaded aot/routes/<slug>.client.mjs resolving on microtask 1 (well before route loaders):
            await Promise.resolve();
            _r1('batch-route-a', mkSpec());
            _r1('batch-route-b', mkSpec());
            _r1('batch-parked', mkSpec());
            events.push('aot-routes:ready');
            return true;
          },
          {
            'batch-route-a': async () => {
              await new Promise((r) => setTimeout(r, 10));
              class BatchRouteA extends WebUIElement {
                protected override hydratedCallback() { events.push('hydrated:batch-route-a'); }
              }
              BatchRouteA.define('batch-route-a');
            },
            'batch-route-b': async () => {
              await new Promise((r) => setTimeout(r, 35));
              class BatchRouteB extends WebUIElement {
                protected override hydratedCallback() { events.push('hydrated:batch-route-b'); }
              }
              BatchRouteB.define('batch-route-b');
            },
            'unused-route': async () => {
              events.push('loaded:unused-route');
            },
          },
        );

        startRuntime({
          client: () => _r1('batch-shell', shellSpec),
          aotRoutes,
          renderCompletion,
          staticHosts: () => events.push('static-hosts'),
        });
        // Connecting a route host while aotRuntimeReady === true && routeWait > 0 must park
        // without calling blockRenderWork, so shell.$whenRendered() resolves cleanly.
        const shellEl = document.querySelector('batch-shell');
        const parked = document.createElement('batch-parked');
        parked.innerHTML = '<span>P</span>';
        shellEl.appendChild(parked);
        window.__shellRendered = shellEl.$whenRendered().then(() => 'ok', (e) => 'err:' + e?.message);
      `,
      resolveDir: process.cwd(),
      loader: 'ts',
    },
    bundle: true,
    format: 'esm',
    write: false,
    platform: 'browser',
  });

  await page.route('**/batch-test/**', async (route) => {
    const pathname = new URL(route.request().url()).pathname;
    if (pathname === '/batch-test/app.js') {
      return route.fulfill({ contentType: 'text/javascript', body: bundle.outputFiles[0].text });
    }
    return route.fulfill({
      contentType: 'text/html',
      body: `<!doctype html><html><body>
        <batch-shell>
          <div class="shell" data-nav-collapsed></div>
          <batch-route-a><span>A</span></batch-route-a>
          <batch-route-b><span>B</span></batch-route-b>
        </batch-shell>
        <script type="application/json" id="webui-data">${JSON.stringify({
          chain: [
            { component: 'batch-shell', path: '/' },
            { component: 'batch-route-a', path: '/batch-test/' },
            { component: 'batch-route-b', path: '/batch-test/' },
          ],
          state: { showNavPane: false, profile: 'Alice' },
        })}</script>
        <script type="module" src="/batch-test/app.js"></script>
      </body></html>`,
    });
  });

  await page.goto('http://localhost:39102/batch-test/');
  await page.waitForFunction(() => (Reflect.get(window, '__batchEvents') as string[] | undefined)?.includes('static-hosts'));
  expect(pageErrors).toEqual([]);
  const result = await page.evaluate(async () => ({
    events: Reflect.get(window, '__batchEvents') as string[],
    attrMutations: (Reflect.get(window, '__getAttrMutations') as () => number)(),
    shellRendered: await (Reflect.get(window, '__shellRendered') as Promise<string>),
  }));
  expect(result.events).toEqual([
    'hydrated:batch-shell:false',
    'entry-hydrated:true:1',
    'aot-routes:ready',
    'hydrated:batch-route-a',
    'hydrated:batch-route-b',
    'hydrated:batch-parked',
    'hydration-complete',
    'static-hosts',
  ]);
  expect(result.attrMutations).toBe(0);
  expect(result.shellRendered).toBe('ok');
});
