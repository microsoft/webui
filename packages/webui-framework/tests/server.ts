// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { buildFixtureEntries, workspaceRoot } from '@microsoft/webui-test-support/fixture-build';
import {
  renderFixtureVariant,
  renderFixtures,
  type RenderedFixture,
} from '@microsoft/webui-test-support/fixture-render';
import { startFixtureServer } from '@microsoft/webui-test-support/fixture-server';
import { prepareStreamingFixture } from '@microsoft/webui-test-support/fixture-streaming';
import { dirname, resolve } from 'node:path';
import { readFileSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { lazyFixtureHandler } from './lazy-server.ts';
import { prepareLazyPages } from '@microsoft/webui-test-support/fixture-lazy-pages';
import { prepareFastAssets } from '@microsoft/webui-test-support/fixture-fast-assets';

const here = dirname(fileURLToPath(import.meta.url));
const fixturesRoot = resolve(here, 'fixtures');
const outDir = resolve(fixturesRoot, 'dist');
const tsconfig = resolve(here, '..', 'tsconfig.test.json');
const port = Number(process.env.PORT ?? 39101);

// Bundle element.ts entrypoints (component class definitions) for client-side.
const projectionManifest = await buildFixtureEntries({
  fixturesRoot,
  entryFileName: 'element.ts',
  outDir,
  tsconfig,
  emptyMessage: `No fixture entry points found in ${fixturesRoot}`,
  extraBuilds: [{
    project: workspaceRoot,
    entries: { 'static-host': resolve(here, 'static-host.ts') },
    format: 'iife',
    outDir,
    manifestPath: resolve(outDir, 'static-host-projection.json'),
    development: true,
    minify: false,
    target: 'es2022',
    tsconfig,
  }],
});

// Render only after the client bundle has produced exact projection metadata.
const rendered = renderFixtures({
  fixturesRoot,
  projectionManifest,
});
const handleDeferred = lazyFixtureHandler(rendered.get('lazy-ui'));
const handleStreaming = await prepareStreamingFixture({
  fixturePath: resolve(fixturesRoot, 'streaming-bootstrap'),
  outDir: resolve(outDir, 'streaming-bootstrap'),
  tsconfig,
});
const handleLazyPages = await prepareLazyPages(
  resolve(fixturesRoot, 'lazy-pages'), resolve(outDir, 'lazy-pages'), tsconfig,
);
const handleFastAssets = await prepareFastAssets(resolve(here, '../../..'), resolve(outDir, 'fast-assets'));

const paintBenchVariants = new Map<string, RenderedFixture>();
for (const dom of ['shadow', 'light'] as const) {
  for (const css of ['link', 'style'] as const) {
    const variant = renderFixtureVariant({
      fixturePath: resolve(fixturesRoot, 'dom-download-paint-bench'),
      name: 'dom-download-paint-bench',
      projectionManifest,
      overrides: { dom, css, retainProtocol: true },
    });
    if (variant) {
      paintBenchVariants.set(`${dom}-${css}`, variant);
    }
  }
}

startFixtureServer({
  name: 'webui-framework',
  fixturesRoot,
  port,
  handleRequest(context) {
    if (handleDeferred(context)) return true;
    if (handleStreaming(context)) return true;
    if (handleLazyPages(context)) return true;
    if (handleFastAssets(context)) return true;
    const { url, send, serveStatic } = context;
    const paintBenchMatch = url.pathname.match(
      /^\/dom-download-paint-bench\/(shadow-link|shadow-style|light-link|light-style)\/([^/]+)$/,
    );
    if (paintBenchMatch) {
      const variant = paintBenchVariants.get(paintBenchMatch[1]);
      const file = paintBenchMatch[2];
      if (variant) {
        if (file === 'fixture.html') {
          send(200, variant.html, 'text/html; charset=utf-8');
          return true;
        }
        if (file === 'csr.html' && variant.render) {
          send(200, variant.render(JSON.stringify({ ssr: false, cards: [] })), 'text/html; charset=utf-8');
          return true;
        }
        const cssContent = variant.styles?.get(file);
        if (cssContent !== undefined) {
          send(200, cssContent, 'text/css; charset=utf-8');
          return true;
        }
      }
    }
    if (url.pathname.startsWith('/framework-dist/')) {
      const distRoot = resolve(here, '..', 'dist');
      const rel = url.pathname.slice('/framework-dist/'.length);
      const target = resolve(distRoot, rel);
      if (target.startsWith(distRoot) && target.endsWith('.js') && existsSync(target)) {
        send(200, readFileSync(target, 'utf8'), 'application/javascript; charset=utf-8');
        return true;
      }
    }
    if (url.pathname === '/island-delegation/fixture.html') {
      const data = JSON.stringify({
        state: { alpha: 10, beta: 20 },
        templates: {
          'island-alpha': {
            v: 8, h: '', l: [3, 1], p: ['alpha'], tx: [[[1, 0], [0]]],
            dp: { alpha: [0] }, eg: [['click', [['inc', [], 1]]]], tr: ['alpha'],
          },
          'island-beta': {
            v: 8, h: '', l: [3, 1], p: ['beta'], tx: [[[1, 0], [0]]],
            dp: { beta: [0] }, eg: [['click', [['inc', [], 1]]]], tr: ['beta'],
          },
        },
      });
      const html = `<!doctype html><html><head><meta charset="utf-8"><title>Island Delegation</title></head><body>
        <island-alpha><button id="btn-alpha">10</button></island-alpha>
        <island-beta><button id="btn-beta">20</button></island-beta>
        <script type="application/json" id="webui-data">${data}</script>
        <script type="module">
          import { installIslandDelegation } from '/framework-dist/island-delegation.js';
          installIslandDelegation({
            'island-alpha': () => import('/island-delegation/alpha.js'),
            'island-beta': () => import('/island-delegation/beta.js'),
          });
        </script>
      </body></html>`;
      send(200, html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/alpha.js' || url.pathname === '/island-delegation/beta.js') {
      const isAlpha = url.pathname.endsWith('alpha.js');
      const prop = isAlpha ? 'alpha' : 'beta';
      const tag = isAlpha ? 'island-alpha' : 'island-beta';
      const js = `
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        class Island extends WebUIElement {
          inc() { this.${prop} = Number(this.${prop}) + 1; }
        }
        observable(Island.prototype, '${prop}');
        Island.define('${tag}');
        startRuntime();
      `;
      send(200, js, 'application/javascript; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/form.html') {
      const data = JSON.stringify({
        state: { query: 'Hello world', note: 'Alpha Beta', agree: false },
        templates: {
          'island-form': {
            v: 8,
            h: '',
            l: [9, 0, 0, 0, 1],
            p: ['query', 'note', 'agree'],
            tx: [[[4, 0], [0]]],
            a: [['value', 4, 0], ['value', 4, 1], ['checked', 5, [[0], [2]]]],
            ag: [[1, 0, 1], [2, 1, 1], [3, 2, 1]],
            eg: [
              ['input', [['onQuery', [['e']], 1, 1], ['onNote', [['e']], 2, 1]]],
              ['change', [['onAgree', [['e']], 3, 1]]],
            ],
            dp: { query: [0, 1], note: [2], agree: [3] },
            tr: ['query', 'note', 'agree'],
            fc: 1,
          },
        },
      });
      const html = `<!doctype html><html><head><meta charset="utf-8"><title>Island Delegation Form</title></head><body>
        <island-form>
          <input id="df-query" type="text" value="Hello world">
          <textarea id="df-note">Alpha Beta</textarea>
          <input id="df-agree" type="checkbox">
          <output id="df-mirror">Hello world</output>
        </island-form>
        <script type="application/json" id="webui-data">${data}</script>
        <script type="module">
          import { installIslandDelegation } from '/framework-dist/island-delegation.js';
          let release;
          window.__releaseFormIsland = () => release?.();
          const gate = new Promise((r) => { release = r; });
          installIslandDelegation({
            'island-form': async () => {
              await gate;
              await import('/island-delegation/form.js');
            },
          });
        </script>
      </body></html>`;
      send(200, html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/form.js') {
      const js = `
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        class IslandForm extends WebUIElement {
          onQuery(e) { this.query = e.currentTarget.value; }
          onNote(e) { this.note = e.currentTarget.value; }
          onAgree(e) { this.agree = e.currentTarget.checked; }
          resetQuery() { this.query = 'Cleared'; }
        }
        observable(IslandForm.prototype, 'query');
        observable(IslandForm.prototype, 'note');
        observable(IslandForm.prototype, 'agree');
        IslandForm.define('island-form');
        startRuntime();
      `;
      send(200, js, 'application/javascript; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/shadow-form.html') {
      const data = JSON.stringify({
        state: { committed: 'initial' },
        templates: {
          'island-shadow-form': {
            v: 8,
            h: '',
            sd: 1,
            l: [5, 0, 1],
            p: ['committed'],
            tx: [[[2, 0], [0]]],
            a: [['value', 4, 0]],
            ag: [[1, 0, 1]],
            eg: [['change', [['onCommit', [['e']], 1, 1]]]],
            dp: { committed: [0, 1] },
            tr: ['committed'],
            fc: 1,
          },
        },
      });
      const html = `<!doctype html><html><head><meta charset="utf-8"><title>Shadow Island Change Replay</title></head><body>
        <island-shadow-form>
          <template shadowrootmode="open">
            <input id="sf-input" type="text" value="initial">
            <output id="sf-mirror">initial</output>
          </template>
        </island-shadow-form>
        <button id="sf-outside" type="button">Outside</button>
        <script type="application/json" id="webui-data">${data}</script>
        <script type="module">
          import { installIslandDelegation } from '/framework-dist/island-delegation.js';
          let release;
          window.__releaseShadowForm = () => release?.();
          const gate = new Promise((r) => { release = r; });
          installIslandDelegation({
            'island-shadow-form': async () => {
              await gate;
              await import('/island-delegation/shadow-form.js');
            },
          });
        </script>
      </body></html>`;
      send(200, html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/shadow-form.js') {
      const js = `
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        class IslandShadowForm extends WebUIElement {
          onCommit(e) { this.committed = e.currentTarget.value; }
        }
        observable(IslandShadowForm.prototype, 'committed');
        IslandShadowForm.define('island-shadow-form');
        startRuntime();
      `;
      send(200, js, 'application/javascript; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/shadow-overlap.html') {
      const data = JSON.stringify({
        state: { count: 0, committed: 'initial' },
        templates: {
          'island-overlap-a': {
            v: 8, h: '', l: [3, 1], p: ['count'], tx: [[[1, 0], [0]]],
            dp: { count: [0] }, eg: [['click', [['inc', [], 1]]]], tr: ['count'],
          },
          'island-overlap-b': {
            v: 8, h: '', l: [5, 0, 1], p: ['committed'], tx: [[[2, 0], [0]]],
            a: [['value', 4, 0]], ag: [[1, 0, 1]],
            eg: [['change', [['onCommit', [['e']], 1, 1]]]],
            dp: { committed: [0, 1] }, tr: ['committed'], fc: 1,
          },
        },
      });
      const html = `<!doctype html><html><head><meta charset="utf-8"><title>Shadow Overlap Replay</title></head><body>
        <div id="so-shell">
          <template shadowrootmode="open">
            <island-overlap-a><button id="so-btn-a" type="button">0</button></island-overlap-a>
            <island-overlap-b>
              <input id="so-input-b" type="text" value="initial">
              <output id="so-mirror-b">initial</output>
            </island-overlap-b>
          </template>
        </div>
        <button id="so-outside" type="button">Outside</button>
        <script type="application/json" id="webui-data">${data}</script>
        <script type="module">
          import { installIslandDelegation } from '/framework-dist/island-delegation.js';
          let releaseA, releaseB;
          window.__releaseOverlapA = () => releaseA?.();
          window.__releaseOverlapB = () => releaseB?.();
          const gateA = new Promise((r) => { releaseA = r; });
          const gateB = new Promise((r) => { releaseB = r; });
          installIslandDelegation({
            'island-overlap-a': async () => { await gateA; await import('/island-delegation/overlap-a.js'); },
            'island-overlap-b': async () => { await gateB; await import('/island-delegation/overlap-b.js'); },
          });
        </script>
      </body></html>`;
      send(200, html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/overlap-a.js') {
      const js = `
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        class OverlapA extends WebUIElement { inc() { this.count = Number(this.count) + 1; } }
        observable(OverlapA.prototype, 'count');
        OverlapA.define('island-overlap-a');
        startRuntime();
      `;
      send(200, js, 'application/javascript; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/overlap-b.js') {
      const js = `
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        class OverlapB extends WebUIElement { onCommit(e) { this.committed = e.currentTarget.value; } }
        observable(OverlapB.prototype, 'committed');
        OverlapB.define('island-overlap-b');
        startRuntime();
      `;
      send(200, js, 'application/javascript; charset=utf-8');
      return true;
    }
    if (url.pathname.startsWith('/mpa-navigation/')) {
      const mpaMatch = url.pathname.match(/^\/mpa-navigation\/(plain|speculation)\/(page-a|page-b)$/);
      if (mpaMatch) {
        const [, mode, pageName] = mpaMatch;
        const basics = rendered.get('basics');
        const nextPath = `/mpa-navigation/${mode}/${pageName === 'page-a' ? 'page-b' : 'page-a'}`;
        const speculationHead = mode === 'speculation'
          ? `<script type="speculationrules">{"prerender":[{"where":{"and":[{"href_matches":["/mpa-navigation/speculation/*"]},{"not":{"selector_matches":"[data-no-speculate], [rel~=nofollow], [download]"}}]},"eagerness":"moderate"}]}</script><style>@view-transition{navigation:auto}</style>`
          : '';
        const baseHtml = basics?.html ?? '<!doctype html><html><head><meta charset="utf-8"></head><body></body></html>';
        const html = baseHtml
          .replace('</head>', `${speculationHead}</head>`)
          .replace(
            '</body>',
            `<nav><a id="mpa-next" href="${nextPath}">Go to ${pageName === 'page-a' ? 'Page B' : 'Page A'}</a><span id="mpa-page-id">${pageName}</span></nav></body>`,
          );
        const delayMs = pageName === 'page-b' ? Number(url.searchParams.get('delay') ?? '100') : 0;
        const respond = () => {
          context.res.writeHead(200, {
            'Content-Type': 'text/html; charset=utf-8',
            'Cache-Control': 'public, max-age=60',
          });
          context.res.end(html);
        };
        if (delayMs > 0) setTimeout(respond, delayMs);
        else respond();
        return true;
      }
    }
    if (url.pathname === '/') {
      send(200, 'webui-framework fixture server');
      return true;
    }

    // Serve pipeline-rendered fixture HTML.
    // URL pattern: /<fixture-name>/fixture.html
    const match = url.pathname.match(/^\/([^/]+)\/fixture\.html$/);
    if (match) {
      const fixture = rendered.get(match[1]);
      if (fixture) {
        if (match[1] === 'lazy-light-css' && fixture.render) {
          send(200, fixture.render(JSON.stringify({ open: url.searchParams.has('open'), nested: false, visible: true })), 'text/html; charset=utf-8');
          return true;
        }
        send(200, fixture.html, 'text/html; charset=utf-8');
        return true;
      }
    }

    // Serve other fixtures' lazy-region packs beside their page.
    // URL pattern: /<fixture-name>/_webui/packs/<file>
    const pack = url.pathname.match(/^\/([^/]+)\/_webui\/packs\/([^/]+)$/);
    if (pack) {
      const content = rendered.get(pack[1])?.packs?.get(pack[2]);
      if (content !== undefined) {
        send(200, content, 'application/json');
        return true;
      }
    }

    // Serve Link-mode CSS files emitted by pipeline-rendered fixtures.
    const style = url.pathname.match(/^\/([^/]+)\/([^/]+\.css)$/);
    if (style) {
      const content = rendered.get(style[1])?.styles?.get(style[2]);
      if (content !== undefined) {
        send(200, content, 'text/css; charset=utf-8');
        return true;
      }
    }

    // Serve static files for bundled JS, authored fixture HTML, and assets.
    return serveStatic(url.pathname);
  },
});
