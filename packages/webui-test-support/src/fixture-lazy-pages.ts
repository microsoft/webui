// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { prepareBuild } from '@microsoft/webui/build.js';
import { Protocol } from '@microsoft/webui';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { relative, resolve, sep } from 'node:path';
import { brotliCompressSync, gzipSync } from 'node:zlib';
import type { FixtureRequestContext } from './fixture-server.js';
import { bundleFixtureClient, workspaceRoot } from './fixture-build.ts';
import { writeAotClientFiles } from './fixture-render.ts';

const LICENSE_HEADER = '// Copyright (c) Microsoft Corporation.\n// Licensed under the MIT license.\n\n';

function resolveLazyChunkPaths(
  lazyClientSource: string,
  subdir: string,
  outputs: Record<string, { inputs: string[] }>,
  packs: readonly { region: string; path: string; scripts: readonly string[]; stylesheets: readonly string[] }[],
): { region: string; path: string; scripts: readonly string[]; stylesheets: readonly string[] }[] {
  const slugByRegion = new Map<string, string>();
  for (const match of lazyClientSource.matchAll(/"([^"]+)"[:,]\(\)=>import\("\.\/lazy\/([^"]+)\.client\.mjs"\)/g)) {
    slugByRegion.set(match[1], match[2]);
  }
  const outputEntries = Object.entries(outputs);
  return packs.map(pack => {
    const slug = slugByRegion.get(pack.region);
    const inputSuffix = slug ? `/generated/${subdir}/aot/lazy/${slug}.client.mjs` : undefined;
    const chunk = inputSuffix
      ? outputEntries.find(([, details]) => details.inputs.some(input => input.endsWith(inputSuffix)))?.[0]
      : undefined;
    return {
      region: pack.region,
      path: chunk ?? `/lazy-pages/${pack.path}`,
      scripts: pack.scripts,
      stylesheets: pack.stylesheets,
    };
  });
}

/** Generated lazy graph with manual page switching and real partial route navigation. */
export async function prepareLazyPages(
  fixture: string,
  outDir: string,
  tsconfig: string,
): Promise<(context: FixtureRequestContext) => boolean> {
  const generatedDir = resolve(outDir, 'generated');
  mkdirSync(generatedDir, { recursive: true });
  const srcDir = resolve(fixture, 'src');
  const pageAotDir = resolve(generatedDir, 'page');
  const routedAotDir = resolve(generatedDir, 'routed');
  const options = {
    appDir: srcDir, plugin: 'webui', css: 'link' as const,
    modulesOut: pageAotDir, assetBase: '/lazy-pages/', entry: 'page.html',
  };
  const prepared = prepareBuild(options);
  const preparedRouted = prepareBuild({ ...options, modulesOut: routedAotDir, entry: 'routed.html' });
  if (!prepared.jsClientFiles || !prepared.jsClientEntry) {
    throw new Error('Lazy pages fixture emitted no AOT client modules for page.html.');
  }
  if (!preparedRouted.jsClientFiles || !preparedRouted.jsClientEntry) {
    throw new Error('Lazy pages fixture emitted no AOT client modules for routed.html.');
  }
  writeAotClientFiles(pageAotDir, prepared.jsClientFiles);
  writeAotClientFiles(routedAotDir, preparedRouted.jsClientFiles);

  const entryPoints: Record<string, string> = {};
  const pageRegister = resolve(generatedDir, 'application-register.ts');
  writeFileSync(
    pageRegister,
    `${LICENSE_HEADER}import { registerAotClient } from ${JSON.stringify(`./page/${prepared.jsClientEntry}`)};\n` +
      `registerAotClient();\n`,
  );
  const applicationEntry = resolve(generatedDir, 'application.ts');
  writeFileSync(
    applicationEntry,
    `${LICENSE_HEADER}import './application-register.ts';\n` +
      `import ${JSON.stringify(relative(generatedDir, resolve(fixture, 'application.ts')).split(sep).join('/'))};\n`,
  );
  entryPoints.application = applicationEntry;

  const routedRegister = resolve(generatedDir, 'routed-register.ts');
  const routedRoutesCode = preparedRouted.jsClientRoutesEntry
    ? `import { loadRouteAotClient } from ${JSON.stringify(`./routed/${preparedRouted.jsClientRoutesEntry}`)};\n` +
      `(window as unknown as { __lazyAotRoutes?: (path: string) => Promise<unknown> }).__lazyAotRoutes = loadRouteAotClient;\n`
    : '';
  writeFileSync(
    routedRegister,
    `${LICENSE_HEADER}import { registerAotClient } from ${JSON.stringify(`./routed/${preparedRouted.jsClientEntry}`)};\n` +
      `registerAotClient();\n${routedRoutesCode}`,
  );
  const routedEntry = resolve(generatedDir, 'routed.ts');
  writeFileSync(
    routedEntry,
    `${LICENSE_HEADER}import './routed-register.ts';\n` +
      `import ${JSON.stringify(relative(generatedDir, resolve(fixture, '../../../../webui-delivery/tests/fixtures/lazy-routes/index.ts')).split(sep).join('/'))};\n`,
  );
  entryPoints.routed = routedEntry;

  const manifest = resolve(outDir, 'webui-projection.json');
  const publicPath = '/dist/lazy-pages/';
  const output = await bundleFixtureClient({
    project: workspaceRoot,
    entries: entryPoints,
    outDir, publicPath, entryNames: '[name]-[hash].js', chunkNames: '[name]-[hash].js',
    format: 'esm', minify: true, target: 'es2022', tsconfig,
    defines: { __WEBUI_DEV__: 'false' },
    manifestPath: manifest,
  });
  const preparedClientFiles = prepared.jsClientFiles;
  const preparedRoutedClientFiles = preparedRouted.jsClientFiles;
  const built = prepared.finish({ projectionManifests: [manifest] });
  const routed = preparedRouted.finish({ projectionManifests: [manifest] });
  const assertMatchingClientFiles = (
    label: string,
    before: Record<string, string> | undefined,
    after: Record<string, string> | undefined,
  ): void => {
    const beforeKeys = Object.keys(before ?? {}).sort();
    const afterKeys = Object.keys(after ?? {}).sort();
    if (beforeKeys.length !== afterKeys.length || beforeKeys.some((k, i) => k !== afterKeys[i] || before![k] !== after![k])) {
      throw new Error(`${label} prepareBuild() AOT client modules diverged from finish() output.`);
    }
  };
  assertMatchingClientFiles('lazy-pages', preparedClientFiles, built.jsClientFiles);
  assertMatchingClientFiles('lazy-pages routed', preparedRoutedClientFiles, routed.jsClientFiles);
  const independent = prepareBuild({ ...options, entry: 'other-document.html' }).finish();
  const registration = built.jsClientFiles?.['aot/lazy.client.mjs'] ?? built.lazyScriptsModule?.content ?? '';
  const independentRegistration = independent.jsClientFiles?.['aot/lazy.client.mjs'] ?? independent.lazyScriptsModule?.content ?? '';
  const protocol = new Protocol(built.protocol, { plugin: 'webui' });
  const routeProtocol = new Protocol(routed.protocol, { plugin: 'webui' });
  const outputs: Record<string, {
    bytes: number; gzip: number; brotli: number;
    inputs: string[]; imports: { path: string; kind: string }[];
  }> = {};
  let application = '';
  let routeApplication = '';
  for (const [file, details] of Object.entries(output.metafile.outputs)) {
    const url = publicPath + relative(outDir, resolve(workspaceRoot, file)).split(sep).join('/');
    const bytes = readFileSync(resolve(workspaceRoot, file));
    outputs[url] = {
      bytes: details.bytes, gzip: gzipSync(bytes).length, brotli: brotliCompressSync(bytes).length,
      inputs: Object.keys(details.inputs).map(name => name.replaceAll('\\', '/')),
      imports: details.imports,
    };
    if (details.entryPoint && resolve(workspaceRoot, details.entryPoint) === entryPoints.application) application = url;
    if (details.entryPoint && resolve(workspaceRoot, details.entryPoint) === entryPoints.routed) routeApplication = url;
  }
  if (!application || !routeApplication) throw new Error('Lazy pages fixture has no application output.');
  const state = {
    pageA: false, pageB: false, help: '', sibling: false, nested: false, warm: false,
    message: 'Page-owned value', count: 0, title: 'Home from SSR',
  };
  const html = protocol.render({
    ...state, $webui: { bodyEnd: `<script type="module" src="${application}"></script>` },
  }, { entry: 'page.html' }).toString();
  const assets = new Map<string, [string, string]>();
  for (const pack of [...built.lazyPackFiles, ...routed.lazyPackFiles]) {
    assets.set(`/lazy-pages/${pack.path}`, [pack.content, 'application/json']);
  }
  for (let i = 0; i < built.cssFiles.length; i += 2) {
    assets.set(`/lazy-pages/${built.cssFiles[i]}`, [built.cssFiles[i + 1], 'text/css']);
  }
  const graph = JSON.stringify({
    application, routeApplication, outputs,
    registrationBytes: Buffer.byteLength(registration),
    registration,
    independentEntryRegistration: independentRegistration,
    packs: resolveLazyChunkPaths(
      built.jsClientFiles?.['aot/lazy.client.mjs'] ?? '',
      'page',
      outputs,
      built.lazyPackFiles,
    ),
    routePacks: resolveLazyChunkPaths(
      routed.jsClientFiles?.['aot/lazy.client.mjs'] ?? '',
      'routed',
      outputs,
      routed.lazyPackFiles,
    ),
  });
  writeFileSync(resolve(outDir, 'graph.json'), graph);
  return ({ req, url, send }): boolean => {
    if (['/lazy-routes/', '/lazy-routes/preview', '/lazy-routes/other'].includes(url.pathname)) {
      if (req.headers.accept === 'application/json') {
        const inventory = req.headers['x-webui-style-inventory'];
        send(200, routeProtocol.renderPartial(
          state, 'routed.html', url.pathname, typeof inventory === 'string' ? inventory : '',
        ), 'application/json');
      } else {
        const documentState = url.searchParams.get('open') === '1'
          ? { ...state, help: 'hello' }
          : state;
        send(200, routeProtocol.render({
          ...documentState, $webui: { bodyEnd: `<script type="module" src="${routeApplication}"></script>` },
        }, { entry: 'routed.html', requestPath: url.pathname }), 'text/html; charset=utf-8');
      }
      return true;
    }
    if (url.pathname === '/lazy-pages/fixture.html') {
      send(200, html, 'text/html; charset=utf-8');
      return true;
    }
    if (url.pathname === '/lazy-pages/graph') {
      send(200, graph, 'application/json');
      return true;
    }
    const asset = assets.get(url.pathname);
    if (!asset) return false;
    send(200, asset[0], asset[1]);
    return true;
  };
}
