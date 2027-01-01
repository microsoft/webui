// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { buildFixtureEntries } from '@microsoft/webui-test-support/fixture-build';
import {
  finishFixtures,
  prepareFixtures,
  type FixtureConfigOverrides,
  type RenderedFixture,
} from '@microsoft/webui-test-support/fixture-render';
import { startFixtureServer } from '@microsoft/webui-test-support/fixture-server';
import { prepareStreamingFixture } from '@microsoft/webui-test-support/fixture-streaming';
import { build as buildWebui } from '@microsoft/webui/build.js';
import { Protocol } from '@microsoft/webui';
import { dirname, resolve } from 'node:path';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { lazyFixtureHandler } from './lazy-server.ts';
import { prepareLazyPages } from '@microsoft/webui-test-support/fixture-lazy-pages';
import { prepareFastAssets } from '@microsoft/webui-test-support/fixture-fast-assets';

const here = dirname(fileURLToPath(import.meta.url));
const fixturesRoot = resolve(here, 'fixtures');
const outDir = resolve(fixturesRoot, 'dist');
const tsconfig = resolve(here, '..', 'tsconfig.test.json');
const port = Number(process.env.PORT ?? 39101);

const paintBenchVariantConfigs: Record<string, FixtureConfigOverrides> = {};
for (const dom of ['shadow', 'light'] as const) {
  for (const css of ['link', 'style'] as const) {
    paintBenchVariantConfigs[`${dom}-${css}`] = { dom, css, retainProtocol: true };
  }
}

// Phase 1: Clean dist, compile templates to split AOT modules + wrapper entries.
rmSync(outDir, { recursive: true, force: true });
const preparedFixtures = prepareFixtures({
  fixturesRoot,
  outDir,
  variants: { 'dom-download-paint-bench': paintBenchVariantConfigs },
});

// Phase 2: Bundle all fixture entries (AOT wrappers + authored-only + static-host) with esbuild.
let projectionManifest: string;
try {
  projectionManifest = await buildFixtureEntries({
    fixturesRoot,
    entryFileName: 'element.ts',
    outDir,
    tsconfig,
    cleanOutDir: false,
    preparedEntries: preparedFixtures.entries,
    emptyMessage: `No fixture entry points found in ${fixturesRoot}`,
  });
} catch (error) {
  preparedFixtures.cleanup();
  throw error;
}

// Phase 3: Finish protocols with exact projection metadata and render SSR HTML.
const { fixtures: rendered, variants: renderedVariants } = finishFixtures(preparedFixtures, {
  projectionManifest,
});
const paintBenchVariants = renderedVariants.get('dom-download-paint-bench') ?? new Map<string, RenderedFixture>();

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

// Compile real HTML templates for island-delegation routes into AOT modules + SSR HTML.
interface CompiledIslandRoute {
  readonly html: string;
  readonly aotFiles: Readonly<Record<string, string>>;
}

function compileIslandRoute(options: {
  name: string;
  dom: 'light' | 'shadow';
  files: Readonly<Record<string, string>>;
  state: Record<string, unknown>;
  bodyScript: string;
}): CompiledIslandRoute {
  const tmp = mkdtempSync(resolve(tmpdir(), `webui-island-${options.name}-`));
  try {
    for (const [rel, content] of Object.entries(options.files)) {
      const dest = resolve(tmp, rel);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, content, 'utf-8');
    }
    const built = buildWebui({
      appDir: tmp,
      entry: 'index.html',
      plugin: 'webui',
      dom: options.dom,
      css: 'style',
      jsClientRuntimeSpecifier: '/framework-dist/aot-runtime.js',
    });
    if (!built.protocol?.length || !built.jsClientFiles) {
      throw new Error(`[server] Failed to compile island-delegation fixture "${options.name}".`);
    }
    const protocol = new Protocol(built.protocol, { plugin: 'webui' });
    const rawHtml = protocol.render(options.state, { entry: 'index.html' }).toString('utf8');
    const bodyEnd = rawHtml.lastIndexOf('</body>');
    const html = bodyEnd === -1
      ? rawHtml + options.bodyScript
      : rawHtml.slice(0, bodyEnd) + options.bodyScript + rawHtml.slice(bodyEnd);
    return { html, aotFiles: built.jsClientFiles };
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

const islandRoutes: Record<string, CompiledIslandRoute> = {
  fixture: compileIslandRoute({
    name: 'fixture',
    dom: 'light',
    files: {
      'index.html': '<!doctype html><html><head><meta charset="utf-8"><title>Island Delegation</title></head><body><island-alpha></island-alpha><island-beta></island-beta></body></html>',
      'island-alpha.html': '<template><button id="btn-alpha" @click="{inc()}">{{alpha}}</button></template>',
      'island-alpha.ts': `import { WebUIElement, observable } from '@microsoft/webui-framework'; export class IslandAlpha extends WebUIElement { @observable alpha = 10; inc() { this.alpha++; } } IslandAlpha.define('island-alpha');`,
      'island-beta.html': '<template><button id="btn-beta" @click="{inc()}">{{beta}}</button></template>',
      'island-beta.ts': `import { WebUIElement, observable } from '@microsoft/webui-framework'; export class IslandBeta extends WebUIElement { @observable beta = 20; inc() { this.beta++; } } IslandBeta.define('island-beta');`,
    },
    state: { alpha: 10, beta: 20 },
    bodyScript: `<script type="module">
      import { installIslandDelegation } from '/framework-dist/island-delegation.js';
      installIslandDelegation({
        'island-alpha': () => import('/island-delegation/alpha.js'),
        'island-beta': () => import('/island-delegation/beta.js'),
      });
    </script>`,
  }),
  form: compileIslandRoute({
    name: 'form',
    dom: 'light',
    files: {
      'index.html': '<!doctype html><html><head><meta charset="utf-8"><title>Island Delegation Form</title></head><body><island-form></island-form></body></html>',
      'island-form.html': `<template><input id="df-query" type="text" :value="{{query}}" @input="{onQuery($event)}"><textarea id="df-note" :value="{{note}}" @input="{onNote($event)}"></textarea><input id="df-agree" type="checkbox" ?checked="{{agree}}" @change="{onAgree($event)}"><output id="df-mirror">{{query}}</output></template>`,
      'island-form.ts': `import { WebUIElement, observable } from '@microsoft/webui-framework'; export class IslandForm extends WebUIElement { @observable query = ''; @observable note = ''; @observable agree = false; onQuery() {} onNote() {} onAgree() {} } IslandForm.define('island-form');`,
    },
    state: { query: 'Hello world', note: 'Alpha Beta', agree: false },
    bodyScript: `<script type="module">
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
    </script>`,
  }),
  'shadow-form': compileIslandRoute({
    name: 'shadow-form',
    dom: 'shadow',
    files: {
      'index.html': '<!doctype html><html><head><meta charset="utf-8"><title>Shadow Island Change Replay</title></head><body><island-shadow-form></island-shadow-form><button id="sf-outside" type="button">Outside</button></body></html>',
      'island-shadow-form.html': `<template shadowrootmode="open"><input id="sf-input" type="text" :value="{{committed}}" @change="{onCommit($event)}"><output id="sf-mirror">{{committed}}</output></template>`,
      'island-shadow-form.ts': `import { WebUIElement, observable } from '@microsoft/webui-framework'; export class IslandShadowForm extends WebUIElement { @observable committed = ''; onCommit() {} } IslandShadowForm.define('island-shadow-form');`,
    },
    state: { committed: 'initial' },
    bodyScript: `<script type="module">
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
    </script>`,
  }),
  'shadow-overlap': compileIslandRoute({
    name: 'shadow-overlap',
    dom: 'light',
    files: {
      'index.html': '<!doctype html><html><head><meta charset="utf-8"><title>Shadow Overlap Replay</title></head><body><div id="so-shell"><template shadowrootmode="open"><island-overlap-a></island-overlap-a><island-overlap-b></island-overlap-b></template></div><button id="so-outside" type="button">Outside</button></body></html>',
      'island-overlap-a.html': '<template><button id="so-btn-a" type="button" @click="{inc()}">{{count}}</button></template>',
      'island-overlap-a.ts': `import { WebUIElement, observable } from '@microsoft/webui-framework'; export class OverlapA extends WebUIElement { @observable count = 0; inc() {} } OverlapA.define('island-overlap-a');`,
      'island-overlap-b.html': '<template><input id="so-input-b" type="text" :value="{{committed}}" @change="{onCommit($event)}"><output id="so-mirror-b">{{committed}}</output></template>',
      'island-overlap-b.ts': `import { WebUIElement, observable } from '@microsoft/webui-framework'; export class OverlapB extends WebUIElement { @observable committed = ''; onCommit() {} } OverlapB.define('island-overlap-b');`,
    },
    state: { count: 0, committed: 'initial' },
    bodyScript: `<script type="module">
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
    </script>`,
  }),
};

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
    const islandAotMatch = url.pathname.match(/^\/island-delegation\/aot\/(fixture|form|shadow-form|shadow-overlap)\/(.+\.mjs)$/);
    if (islandAotMatch) {
      const route = islandRoutes[islandAotMatch[1]];
      const content = route?.aotFiles[islandAotMatch[2]];
      if (content !== undefined) {
        send(200, content, 'application/javascript; charset=utf-8');
        return true;
      }
    }
    if (url.pathname === '/island-delegation/fixture.html') {
      send(200, islandRoutes.fixture.html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/alpha.js' || url.pathname === '/island-delegation/beta.js') {
      const isAlpha = url.pathname.endsWith('alpha.js');
      const prop = isAlpha ? 'alpha' : 'beta';
      const tag = isAlpha ? 'island-alpha' : 'island-beta';
      const js = `
        import { register } from '/island-delegation/aot/fixture/aot/components/${tag}.client.mjs';
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        register();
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
      send(200, islandRoutes.form.html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/form.js') {
      const js = `
        import { register } from '/island-delegation/aot/form/aot/components/island-form.client.mjs';
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        register();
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
      send(200, islandRoutes['shadow-form'].html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/shadow-form.js') {
      const js = `
        import { register } from '/island-delegation/aot/shadow-form/aot/components/island-shadow-form.client.mjs';
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        register();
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
      send(200, islandRoutes['shadow-overlap'].html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/island-delegation/overlap-a.js') {
      const js = `
        import { register } from '/island-delegation/aot/shadow-overlap/aot/components/island-overlap-a.client.mjs';
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        register();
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
        import { register } from '/island-delegation/aot/shadow-overlap/aot/components/island-overlap-b.client.mjs';
        import { WebUIElement, observable } from '/framework-dist/index.js';
        import { startRuntime } from '/framework-dist/runtime.js';
        register();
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

    // Serve compiled client i18n scope packs beside their page.
    // URL pattern: /<fixture-name>/_webui/i18n/<scope-id>.json
    const i18nPack = url.pathname.match(/^\/([^/]+)\/_webui\/i18n\/([^/]+)\.json$/);
    if (i18nPack) {
      const scopeId = decodeURIComponent(i18nPack[2]);
      const content = rendered.get(i18nPack[1])?.i18nPacks?.get(scopeId);
      if (content !== undefined) {
        send(200, content, 'application/json; charset=utf-8');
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
