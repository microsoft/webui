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
const scopedLightLink = renderFixtureVariant({
  fixturePath: resolve(fixturesRoot, 'dom-download-paint-bench'),
  name: 'dom-download-paint-bench',
  projectionManifest,
  overrides: { dom: 'light', css: 'link', lightCssScope: 'at-scope', retainProtocol: true },
});
if (scopedLightLink) {
  paintBenchVariants.set('light-link-scoped', scopedLightLink);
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
      /^\/dom-download-paint-bench\/(shadow-link|shadow-style|light-link|light-link-scoped|light-style)\/([^/]+)$/,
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
