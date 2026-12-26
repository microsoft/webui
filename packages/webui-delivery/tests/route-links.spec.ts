// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';
import { build } from 'esbuild';
import type { ComponentStyles } from '@microsoft/webui-delivery/resources.js';

const scripts: Partial<Record<ComponentStyles['strategy'], string>> = {};
const styleImports: Record<ComponentStyles['strategy'], readonly [string, string]> = {
  link: ['linkStyles', '@microsoft/webui-framework/styles/link.js'],
  style: ['inlineStyles', '@microsoft/webui-framework/styles/style.js'],
  module: ['moduleStyles', '@microsoft/webui-framework/styles/module.js'],
};

test.beforeAll(async () => {
  for (const strategy of ['link', 'style', 'module'] as const) {
    const [fn, spec] = styleImports[strategy];
    const bundle = await build({
      stdin: { contents: `
        import { startRuntime } from '@microsoft/webui-framework/runtime.js';
        import { ${fn} } from '${spec}';
        import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
        import { _clf, _cn, _reg, _vw } from '@microsoft/webui-framework/aot-runtime.js';
        import { WebUIRouter, routeBoundaries, routePreload, navigationCache } from '@microsoft/webui-delivery/router.js';
        const noop = () => {};
        const makeStatic = (html, sd) => {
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
            th: 1,
            ...(sd ? { sd: 1 } : {}),
          };
        };
        const aotPages = {
          'page-a': makeStatic('<span class="probe">Page</span>'),
          'page-b': makeStatic('<span class="probe">Page</span>'),
          'page-c': makeStatic('<span class="probe">Page</span>'),
          'page-broken': makeStatic('<span class="probe">Page</span>'),
          'page-slow': makeStatic('<span class="probe">Page</span>'),
          'light-layout': makeStatic('<webui-route path="b" component="page-b"></webui-route>'),
          'shadow-pending': makeStatic('', 1),
          'light-error': makeStatic(''),
        };
        _reg({ 'page-a': aotPages['page-a'] });
        startRuntime({ styles: ${fn}, staticHosts });
        const router = new WebUIRouter();
        router.start({
          cache: navigationCache({ staleTime: 60000 }),
          preload: routePreload(),
          boundaries: routeBoundaries,
          aotRoutes: async (path) => {
            const name = path.slice(3);
            const tag = 'page-' + name;
            const batch = {};
            if (aotPages[tag]) batch[tag] = aotPages[tag];
            if (name === 'b') {
              batch['light-layout'] = aotPages['light-layout'];
              batch['shadow-pending'] = aotPages['shadow-pending'];
              batch['light-error'] = aotPages['light-error'];
            }
            _reg(batch);
          },
        });
        window.router = router;
        window.registerPanel = () => {
          _reg({ 'late-panel': makeStatic('<i class="probe">Panel</i>') }, {
            version: 1, strategy: 'link', closures: { 'late-panel': ['shell', 'panel'] },
            resources: { panel: { kind: 'link', href: '/r/panel.css' } },
          });
        };
        window.mountPanel = () => {
          window.registerPanel();
          document.querySelector('page-a').append(document.createElement('late-panel'));
        };
      `, resolveDir: process.cwd() },
      bundle: true, write: false, format: 'esm', supported: { 'import-attributes': true },
    });
    scripts[strategy] = bundle.outputFiles[0].text;
  }
});

const colors = { a: 'red', b: 'blue', c: 'green', broken: 'purple', slow: 'gold' };
type Route = keyof typeof colors;
const markup = '<span class="probe">Page</span>';
const rule = (name: Route) => `.probe { color: ${colors[name]}; }`;

async function fixture(page: Page, strategy: ComponentStyles['strategy'], {
  hold = {}, keepAlive = false,
}: { hold?: Partial<Record<string, Promise<void>>>; keepAlive?: boolean } = {}) {
  const requests: string[] = [];
  function payload(name: Route, initial = false) {
    const tag = `page-${name}`;
    const id = name === 'a' ? 'chunk-a' : tag;
    const resources: ComponentStyles['resources'] = {};
    for (const [key, css] of [[id, rule(name)], ...(initial ? [['shell', 'body { margin-left: 13px }']] : [])]) {
      resources[key] = strategy === 'link' ? { kind: 'link', href: `/r/${key}.css` }
        : strategy === 'module' ? { kind: 'module', specifier: key, css } : { kind: 'style', css };
    }
    if (name === 'a') resources[id].members = ['page-a', 'shared'];
    const closures: ComponentStyles['closures'] = { [tag]: name === 'c' ? ['shared', id] : [id] };
    if (name === 'slow' && strategy === 'link') {
      resources[id].members = ['slow-member', 'other-member'];
      closures[tag] = ['slow-member'];
    }
    if (initial) closures['my-entry.html'] = ['shell'];
    return {
      path: `/r/${name}`, chain: [{ component: tag, path: `/r/${name}`, params: {}, exact: true, keepAlive: keepAlive && name === 'a' }],
      templates: { [tag]: { v: 8, h: markup, th: 1 } }, state: {},
      componentStyles: { version: 1, strategy, resources, closures },
    };
  }
  const initial = payload('a', true);
  const ssrStyles = ['shell', 'chunk-a'].map(id => {
    const resource = initial.componentStyles.resources[id];
    const attrs = `data-webui-resource="${id}" data-webui-strategy="${strategy}"`;
    return resource.kind === 'link' ? `<link rel="stylesheet" href="${resource.href}" ${attrs}>`
      : `<style ${attrs}>${resource.css}</style>`;
  }).join('');
  const nav = Object.keys(colors).map(n => `<a href="/r/${n}">${n}</a>`).join(' ');
  const data = { ...initial, documentLinkRoot: strategy === 'link' ? 'my-entry.html' : undefined };
  await page.route('**/r/**', async route => {
    const path = new URL(route.request().url()).pathname.slice(3);
    if (path === 'app.js') return route.fulfill({ contentType: 'text/javascript', body: scripts[strategy]! });
    if (path.endsWith('.css')) {
      requests.push(path);
      if (hold[path]) await hold[path];
      const css = path === 'panel.css' ? '.probe { padding-top: 21px }'
        : path === 'shell.css' ? 'body { margin-left:13px }' : path === 'chunk-a.css'
        ? `${rule('a')} .probe { padding-left:19px }` : rule(path.slice(5, -4) as Route);
      return route.fulfill({ status: path === 'page-broken.css' ? 500 : 200, contentType: 'text/css', body: css });
    }
    if (route.request().resourceType() !== 'document') {
      return route.fulfill({ json: payload(path as Route) });
    }
    return route.fulfill({ contentType: 'text/html', body: `<!doctype html><head>${ssrStyles}</head>
      <body><nav>${nav}</nav><webui-route data-ri="0" path="/r/a" component="page-a" exact active>
      <page-a>${markup}</page-a></webui-route>
      <script type="application/json" id="webui-data">${JSON.stringify(data)}</script>
      <script type="module" src="/r/app.js"></script></body>` });
  });
  await page.goto('/r/a');
  await page.waitForFunction(() => Reflect.get(window, 'router')?.activeComponent === 'page-a');
  return requests;
}

async function navigate(page: Page, name: Route) {
  await page.getByRole('link', { name, exact: true }).evaluate((a: HTMLAnchorElement) => a.click());
}

function firstFrame(page: Page, name: Route) {
  return page.evaluate(tag => new Promise<string[]>(resolve => {
    const observer = new MutationObserver(() => {
      const probe = document.querySelector(`webui-route[active] > ${tag} .probe`);
      if (!probe) return;
      observer.disconnect();
      const color = getComputedStyle(probe).color;
      requestAnimationFrame(() => resolve([color, getComputedStyle(probe).color]));
    });
    observer.observe(document.body, { childList: true, attributes: true, subtree: true });
  }), `page-${name}`);
}

test('cold, shared and warm document links apply at mount and the first frame', async ({ page }) => {
  const gate = Promise.withResolvers<void>();
  const requests = await fixture(page, 'link', { hold: { 'page-b.css': gate.promise } });
  const bRequest = page.waitForRequest('**/page-b.css');
  const samples = firstFrame(page, 'b');
  const leaving = page.evaluate(() => new Promise<string[]>(resolve => {
    const colors = new Set<string>();
    const sample = (): void => {
      const probe = document.querySelector('webui-route[active] > page-a .probe');
      if (!probe) return resolve([...colors]);
      colors.add(getComputedStyle(probe).color);
      requestAnimationFrame(sample);
    };
    sample();
  }));
  try {
    await navigate(page, 'b');
    await bRequest;
    // Impose a cold transfer delay, but do not release CSS until the leaving frame is checked.
    await Promise.all([
      new Promise(resolve => setTimeout(resolve, 300)),
      expect(page.locator('page-a .probe')).toHaveCSS('color', 'rgb(255, 0, 0)'),
    ]);
  } finally { gate.resolve(); }
  expect(await samples).toEqual(['rgb(0, 0, 255)', 'rgb(0, 0, 255)']);
  expect(await leaving).toEqual(['rgb(255, 0, 0)']);
  const chunk = page.locator('link[data-webui-resource="chunk-a"]');
  expect(await chunk.evaluate((link: HTMLLinkElement) => [!!link.sheet, link.sheet?.disabled, link.disabled]))
    .toEqual([true, true, false]);
  const before = requests.length;
  const warm = firstFrame(page, 'a');
  await navigate(page, 'a');
  expect(await warm).toEqual(['rgb(255, 0, 0)', 'rgb(255, 0, 0)']);
  expect(requests.length).toBe(before);
  await navigate(page, 'b');
  await expect(page.locator('page-b .probe')).toBeVisible();
  await navigate(page, 'c');
  await expect(page.locator('page-c .probe')).toHaveCSS('padding-left', '19px');
  await expect(page.locator('body')).toHaveCSS('margin-left', '13px');
  await expect(chunk).toHaveCount(1);
  await navigate(page, 'broken');
  await expect(page.locator('page-broken .probe')).toBeVisible();
});

test('a cold pre-attached bundle is awaited by member, even following a timeout or supersession', async ({ page }) => {
  const gate = Promise.withResolvers<void>();
  const requests = await fixture(page, 'link', { hold: { 'page-slow.css': gate.promise } });
  try {
    const fetching = page.waitForRequest('**/page-slow.css');
    await page.evaluate(() => {
      const link = document.createElement('link');
      link.rel = 'stylesheet';
      link.media = 'not all';
      link.href = '/r/page-slow.css';
      link.dataset.webuiResource = 'page-slow';
      link.dataset.webuiStrategy = 'link';
      document.head.append(link);
    });
    await fetching;
    const hovered = page.waitForResponse(r => r.url().endsWith('/r/slow') && r.request().resourceType() === 'fetch');
    await page.getByRole('link', { name: 'slow', exact: true }).hover();
    await hovered;
    const slow = page.locator('head link[data-webui-resource="page-slow"]');
    await expect(slow).toHaveAttribute('media', 'not all');
    // A loader runs pre-commit. Observe the frame after it returns, rather than
    // guessing when the router has received the partial and begun waiting on CSS.
    const startSlow = () => page.evaluate(async () => {
      const ctor = await customElements.whenDefined('page-slow');
      const started = Promise.withResolvers<void>();
      Reflect.set(ctor, 'loader', () => { started.resolve(); return {}; });
      try {
        document.querySelector<HTMLAnchorElement>('a[href="/r/slow"]')!.click();
        await started.promise;
        await new Promise(resolve => requestAnimationFrame(resolve));
      } finally { Reflect.deleteProperty(ctor, 'loader'); }
    });
    await startSlow();
    await expect(page.locator('page-a .probe')).toHaveCSS('color', 'rgb(255, 0, 0)');
    // The native response stays held: let the bounded wait release this one navigation.
    await expect(page.locator('page-slow')).toBeAttached({ timeout: 6000 });
    await navigate(page, 'a');
    await expect(page.locator('page-a .probe')).toHaveCSS('color', 'rgb(255, 0, 0)');
    await startSlow();
    await expect(page.locator('page-a .probe')).toBeVisible();
    await navigate(page, 'b');
    await expect(page.locator('page-b .probe')).toHaveCSS('color', 'rgb(0, 0, 255)');
    gate.resolve();
    await expect.poll(() => slow.evaluate((link: HTMLLinkElement) => !!link.sheet)).toBe(true);
    await expect(page.locator('page-b .probe')).toHaveCSS('color', 'rgb(0, 0, 255)');
    await navigate(page, 'slow');
    await expect(page.locator('page-slow .probe')).toHaveCSS('color', 'rgb(255, 215, 0)');
    await expect(slow).toHaveCount(1);
    expect(requests.filter(path => path === 'page-slow.css')).toHaveLength(1);
  } finally { gate.resolve(); }
});

test('dormant boundaries do not activate CSS or interrupt a nested Light route’s readiness', async ({ page }) => {
  const gate = Promise.withResolvers<void>();
  await fixture(page, 'link', { hold: { 'page-slow.css': gate.promise } });
  try {
    const request = page.waitForRequest('**/page-slow.css');
    await page.evaluate(() => {
      const link = document.createElement('link');
      Object.assign(link, { rel: 'stylesheet', media: 'not all', href: '/r/page-slow.css' });
      Object.assign(link.dataset, { webuiResource: 'child', webuiStrategy: 'link' });
      document.head.append(link);
    });
    await request;
    await page.route('**/r/b', route => route.fulfill({ json: {
      path: '/r/b', state: {}, chain: [
        { component: 'light-layout', path: '/r', pendingComponent: 'shadow-pending', errorComponent: 'light-error' },
        { component: 'page-b', path: 'b' },
      ],
      templates: {
        'light-layout': { v: 8, h: '<webui-route path="b" component="page-b"></webui-route>', th: 1 },
        'shadow-pending': { v: 8, h: '', th: 1, sd: 1 },
        'light-error': { v: 8, h: '', th: 1 },
        'page-b': { v: 8, h: markup, th: 1 },
      },
      componentStyles: { version: 1, strategy: 'link', resources: {
        child: { kind: 'link', href: '/r/page-slow.css' }, error: { kind: 'link', href: '/r/panel.css' },
      }, closures: { 'page-b': ['child'], 'light-error': ['error'] } },
    } }));
    const frame = firstFrame(page, 'b');
    await navigate(page, 'b');
    await page.waitForFunction(() => !!customElements.get('page-b'));
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await expect(page.locator('webui-route[active] > page-a')).toBeVisible();
    gate.resolve();
    expect(await frame).toEqual(['rgb(255, 215, 0)', 'rgb(255, 215, 0)']);
    await expect(page.locator('page-b .probe')).toHaveCSS('padding-top', '0px');
    await expect(page.locator('light-error, shadow-pending')).toHaveCount(0);
  } finally { gate.resolve(); }
});

for (const kind of ['pending', 'error'] as const) {
  test(`a mounted ${kind} boundary releases only its exclusive document styles`, async ({ page }) => {
    await fixture(page, 'link');
    await page.evaluate(attribute => {
      Reflect.get(window, 'registerPanel')();
      const stub = document.createElement('webui-route');
      stub.setAttribute('path', '/r/b');
      stub.setAttribute('component', 'page-b');
      stub.setAttribute(attribute, 'late-panel');
      document.body.append(stub);
    }, kind);
    const gate = Promise.withResolvers<void>();
    await page.route('**/r/b', async route => {
      if (kind === 'error') return route.fulfill({ status: 500, body: '' });
      await gate.promise;
      await route.fallback();
    });
    try {
      await navigate(page, 'b');
      await expect(page.locator(`late-panel[data-webui-${kind}] .probe`)).toHaveCSS('padding-top', '21px');
    } finally { gate.resolve(); }
    if (kind === 'error') await navigate(page, 'c');
    await expect(page.locator(`page-${kind === 'error' ? 'c' : 'b'} .probe`)).toHaveCSS('padding-top', '0px');
    await expect(page.locator('body')).toHaveCSS('margin-left', '13px');
    await expect(page.locator('late-panel')).toHaveCount(0);
  });
}

test('a member-only closure stages its registered bundle even when no native link exists yet', async ({ page }) => {
  await fixture(page, 'link');
  await navigate(page, 'slow');
  await expect(page.locator('page-slow .probe')).toHaveCSS('color', 'rgb(255, 215, 0)');
  await expect(page.locator('link[data-webui-resource="page-slow"]')).toHaveCount(1);
});

test('a late component in a kept route keeps its sheet, not its effect on sibling routes', async ({ page }) => {
  const requests = await fixture(page, 'link', { keepAlive: true });
  await page.evaluate(() => Reflect.get(window, 'mountPanel')());
  await expect(page.locator('page-a > .probe')).toHaveCSS('padding-top', '21px');
  const sheet = await page.locator('link[data-webui-resource="panel"]').evaluateHandle((el: HTMLLinkElement) => el.sheet);
  await navigate(page, 'b');
  await expect(page.locator('page-b .probe')).toHaveCSS('padding-top', '0px');
  expect(await sheet.evaluate(s => s?.disabled)).toBe(true);
  const before = requests.length;
  await navigate(page, 'a');
  await expect(page.locator('page-a > .probe')).toHaveCSS('padding-top', '21px');
  expect(await sheet.evaluate(s => s === document.querySelector<HTMLLinkElement>('link[data-webui-resource="panel"]')?.sheet)).toBe(true);
  expect(requests.length).toBe(before);
});

for (const strategy of ['style', 'module'] as const) {
  test(`${strategy} keeps its existing install path and never disables a shared Shadow sheet`, async ({ page }) => {
    await fixture(page, strategy);
    await page.evaluate(async () => {
      const root = document.body.appendChild(document.createElement('aside')).attachShadow({ mode: 'open' });
      root.appendChild(document.createElement('span')).className = 'probe';
      root.adoptedStyleSheets = document.adoptedStyleSheets;
    });
    await navigate(page, 'b');
    await expect(page.locator('page-b .probe')).toHaveCSS('color', 'rgb(0, 0, 255)');
    if (strategy === 'module') await expect(page.locator('aside .probe')).toHaveCSS('color', 'rgb(255, 0, 0)');
    await expect(page.locator('head link[data-webui-resource]')).toHaveCount(0);
  });
}
