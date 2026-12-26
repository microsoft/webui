// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { brotliCompressSync, gzipSync } from 'node:zlib';
import { build } from 'esbuild';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const consumerRoot = process.env.WEBUI_PACKAGE_TEST_ROOT
  ? resolve(process.env.WEBUI_PACKAGE_TEST_ROOT)
  : resolve(root, 'packages', 'webui-delivery');
const component = `import { WebUIElement } from '@microsoft/webui-framework'; window.Widget = class extends WebUIElement {};`;
const renderer = `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; ${component} startRuntime();`;
const assetConsumer = `import { defineComponentAsset } from '@microsoft/webui-framework/component-asset-runtime.js';
window.asset = defineComponentAsset({
  type: 'webui-component-asset', version: 4, root: 'asset-card', externalComponents: [],
  imports: [{
    templates: { 'asset-card': { v: 8, h: '<p>Asset</p>' } },
    componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
  }],
  componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
});`;

interface Bundle {
  initialBytes: number;
  initialGzip: number;
  totalBytes: number;
  totalGzip: number;
  initialBrotli: number;
  totalBrotli: number;
  initialRequests: number;
  chunks: number;
  inputs: Set<string>;
  initialInputs: Set<string>;
  initialText: string;
  totalText: string;
  inputCopies: Map<string, number>;
  inputBytes: Map<string, number>;
}

const entries = {
  buffered: renderer,
  bufferedLightLink: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js'; ${component} startRuntime({ styles: lightLinkStyles });`,
  bufferedShadowLink: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { linkStyles } from '@microsoft/webui-framework/styles/link.js'; ${component} startRuntime({ styles: linkStyles });`,
  bufferedStyleOnly: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { inlineStyles } from '@microsoft/webui-framework/styles/style.js'; ${component} startRuntime({ styles: inlineStyles });`,
  bufferedModuleOnly: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { moduleStyles } from '@microsoft/webui-framework/styles/module.js'; ${component} startRuntime({ styles: moduleStyles });`,
  bufferedFull: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { linkStyles } from '@microsoft/webui-framework/styles/link.js'; import { staticHosts } from '@microsoft/webui-framework/static-hosts.js'; import { renderCompletion } from '@microsoft/webui-framework/render-completion.js'; ${component} startRuntime({ styles: linkStyles, staticHosts, renderCompletion });`,
  templates: `export { getTemplate, registerTemplateData } from '@microsoft/webui-framework/templates.js';`,
  progressive: `import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js'; import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js'; import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js'; import { streamingStaticHosts } from '@microsoft/webui-framework/streaming/static-hosts.js'; startStreaming({ spans: streamingSpans, styles: streamingStyles, staticHosts: streamingStaticHosts(() => import('@microsoft/webui-framework/static-hosts.js').then((m) => m.staticHosts())) });`,
  progressiveLite: `import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js'; startStreaming();`,
  progressiveWithStyles: `import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js'; import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js'; startStreaming({ styles: streamingStyles });`,
  dpuFallback: `import { installDpuFallback } from '@microsoft/webui-framework/dpu-fallback.js'; installDpuFallback();`,
  jsonRouter: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; new WebUIRouter().start();`,
  interactionRouter: `
    import { routePreload } from '@microsoft/webui-delivery/router/preload.js';
    const preload = routePreload({ onIntent: async () => {
      const { WebUIRouter, navigationCache } = await import('@microsoft/webui-delivery/router.js');
      new WebUIRouter().start({ cache: navigationCache(), preload });
    } });
    preload.prepare();`,
  ndjsonRouter: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; import { ndjson } from '@microsoft/webui-delivery/resources.js'; new WebUIRouter().start({ transport: ndjson() });`,
  fullRouter: `import { WebUIRouter, navigationCache, routeActions, routePreload, routeBoundaries, viewTransitions, routeDiagnostics } from '@microsoft/webui-delivery/router.js'; import { ndjson } from '@microsoft/webui-delivery/resources.js'; new WebUIRouter().start({ transport: ndjson(), cache: navigationCache(), actions: routeActions(), preload: routePreload(), boundaries: routeBoundaries, transitions: viewTransitions, diagnostics: routeDiagnostics });`,
  resources: `export { fetchComponentTemplates, readJsonPartial } from '@microsoft/webui-delivery/resources.js';`,
  records: `export { ndjson } from '@microsoft/webui-delivery/resources.js';`,
  lazyRegions: `import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js'; registerGeneratedLazyScripts({}, {}); ${renderer}`,
  formElement: `import { WebUIFormElement } from '@microsoft/webui-framework/form.js'; ${renderer} window.FormWidget = class extends WebUIFormElement {};`,
  combined: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; import '@microsoft/webui-framework/lazy.js'; ${renderer} new WebUIRouter().start();`,
  componentAssets: assetConsumer,
  routedAssets: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { linkStyles } from '@microsoft/webui-framework/styles/link.js'; ${component} startRuntime({ styles: linkStyles }); ${assetConsumer} new WebUIRouter().start();`,
  queryHelper: `export { parseQuery } from '@microsoft/webui-delivery/router.js';`,
  decoratorOnly: `export { observable } from '@microsoft/webui-framework';`,
  virtualFixed: `import '@microsoft/webui-framework/virtual/fixed.js'; ${renderer}`,
  virtualMeasured: `import '@microsoft/webui-framework/virtual/measured.js'; ${renderer}`,
  virtualGrid: `import '@microsoft/webui-framework/virtual/grid.js'; ${renderer}`,
  virtualRail: `import '@microsoft/webui-framework/virtual/rail.js'; ${renderer}`,
  bufferedRenderCompletion: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { renderCompletion } from '@microsoft/webui-framework/render-completion.js'; ${component} startRuntime({ renderCompletion });`,
  bufferedHydration: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { hydrationCompletion } from '@microsoft/webui-framework/hydration.js'; ${component} startRuntime({ renderCompletion: hydrationCompletion });`,
  simpleIslandLightLink: `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js'; ${component} startRuntime({ styles: lightLinkStyles });`,
  simpleIslandNoCss: renderer,
  pureClientMount: renderer,
  pureClientMountMinimal: renderer,
  ssrOnlyFull: renderer,
  islandDelegation: `import { installIslandDelegation } from '@microsoft/webui-framework/island-delegation.js'; installIslandDelegation({ 'like-button': () => import('@microsoft/webui-framework/runtime.js') });`,
};
type Profile = keyof typeof entries;

const profileDefines: Partial<Record<Profile, Record<string, string>>> = {
  // Real runnable SSR-only island (FEATURE_HYDRATE = 64, all other 6 bits off).
  simpleIslandLightLink: { __WEBUI_FEATURES__: '64' },
  simpleIslandNoCss: { __WEBUI_FEATURES__: '64' },
  // Pure client-mounted SPA with <for>, <if>, and $wire (FEATURE_HYDRATE = 0).
  pureClientMount: { __WEBUI_FEATURES__: '21' },
  // Pure minimal client-mounted component (FEATURE_CLIENT_MOUNT = 4, FEATURE_HYDRATE = 0).
  pureClientMountMinimal: { __WEBUI_FEATURES__: '4' },
  // Full SSR-only runtime without client-mount (FEATURE_ALL & ~FEATURE_CLIENT_MOUNT = 123).
  ssrOnlyFull: { __WEBUI_FEATURES__: '123' },
};
const bundles = new Map<Profile, Promise<Bundle>>();

function bundle(profile: Profile): Promise<Bundle> {
  let pending = bundles.get(profile);
  if (!pending) {
    pending = buildProfile(profile);
    bundles.set(profile, pending);
  }
  return pending;
}

async function buildProfile(profile: Profile): Promise<Bundle> {
  const result = await build({
    absWorkingDir: root,
    stdin: {
      contents: entries[profile],
      sourcefile: `${profile}.ts`,
      resolveDir: consumerRoot,
      loader: 'ts',
    },
    outdir: resolve(root, 'target', 'runtime-profile-tests', profile),
    bundle: true,
    splitting: true,
    format: 'esm',
    minify: true,
    treeShaking: true,
    write: false,
    metafile: true,
    platform: 'browser',
    target: 'es2022',
    supported: { 'import-attributes': true },
    tsconfig: resolve(root, 'tsconfig.json'),
    define: { __WEBUI_DEV__: 'false', ...profileDefines[profile] },
    logLevel: 'silent',
  });
  const outputs = result.metafile.outputs;
  const entry = Object.keys(outputs).find(path =>
    outputs[path].entryPoint?.replaceAll('\\', '/').endsWith(`/${profile}.ts`));
  assert.ok(entry, 'the application entry must be present');
  const initial = new Set<string>();
  const pending = [entry];
  while (pending.length > 0) {
    const path = pending.pop()!;
    if (initial.has(path)) continue;
    initial.add(path);
    for (const edge of outputs[path].imports) {
      if (!edge.external && edge.kind !== 'dynamic-import') pending.push(edge.path);
    }
  }
  const files = new Map(result.outputFiles.map(file => [resolve(file.path), file.contents]));
  const measured: Bundle = {
    initialBytes: 0, initialGzip: 0, totalBytes: 0, totalGzip: 0,
    initialBrotli: 0, totalBrotli: 0, initialRequests: initial.size, chunks: Object.keys(outputs).length,
    inputs: new Set(), initialInputs: new Set(), initialText: '', totalText: '', inputCopies: new Map(), inputBytes: new Map(),
  };
  for (const [path, output] of Object.entries(outputs)) {
    const bytes = files.get(resolve(root, path));
    assert.ok(bytes);
    const gzip = gzipSync(bytes).byteLength;
    const brotli = brotliCompressSync(bytes).byteLength;
    measured.totalBytes += bytes.byteLength;
    measured.totalGzip += gzip;
    measured.totalBrotli += brotli;
    measured.totalText += new TextDecoder().decode(bytes);
    if (initial.has(path)) {
      measured.initialBytes += bytes.byteLength;
      measured.initialGzip += gzip;
      measured.initialBrotli += brotli;
      measured.initialText += new TextDecoder().decode(bytes);
    }
    for (const [input, contribution] of Object.entries(output.inputs)) {
      if (contribution.bytesInOutput === 0) continue;
      const normalized = input.replaceAll('\\', '/');
      measured.inputs.add(normalized);
      measured.inputCopies.set(normalized, (measured.inputCopies.get(normalized) ?? 0) + 1);
      measured.inputBytes.set(normalized, (measured.inputBytes.get(normalized) ?? 0) + contribution.bytesInOutput);
      if (initial.has(path)) measured.initialInputs.add(normalized);
    }
  }
  return measured;
}

function bytesOf(bundleData: Bundle, suffix: string): number {
  let sum = 0;
  for (const [input, bytes] of bundleData.inputBytes) {
    if (input.endsWith(suffix)) sum += bytes;
  }
  return sum;
}

function excludes(inputs: ReadonlySet<string>, files: readonly string[]): void {
  for (const file of files) {
    assert.equal(
      [...inputs].some(input => input.endsWith(file)),
      false,
      `${file} must contribute no bytes to this composition`,
    );
  }
}

test('public helper imports do not retain navigation or rendering implementations', async () => {
  const [query, decorator] = await Promise.all([bundle('queryHelper'), bundle('decoratorOnly')]);
  excludes(query.inputs, [
    'router-core.js', 'streaming.js', 'ndjson-reader.js',
    'cache.js', 'actions.js', 'pending.js', 'preload.js', 'preload-path.js', 'view-transitions.js',
  ]);
  excludes(decorator.inputs, [
    'template-element.js', 'element.js', 'static-host.js',
    'element/styles.js', 'element/link-styles.js', 'render-completion.js',
  ]);
});

test('default startRuntime excludes CSS engines, static hosts, render completion, and optional coordinators without defines', async () => {
  const [core, full] = await Promise.all([bundle('buffered'), bundle('bufferedFull')]);
  excludes(core.inputs, [
    'element/styles.js', 'element/style-common.js', 'element/style-catalog.js',
    'element/link-styles.js', 'element/light-link-styles.js',
    'element/inline-styles.js', 'element/module-styles.js', 'element/sheet-adopt.js',
    'static-host.js', 'render-completion.js',
    'template-cache.js', 'streaming-coordinator.js', 'lazy-hydration-coordinator.js',
    'form.js', 'stream-text.js', 'route-links.js', 'router-core.js',
  ]);
  for (const [encoding, bytes, limit] of [
    // Lean pure-ESM default (all 6 built-in template features including form
    // preservation, zero bundler defines; excludes all CSS engines, static-host,
    // and render-completion).
    ['raw', core.initialBytes, 60_500], ['gzip', core.initialGzip, 22_800],
  ] as const) {
    assert.ok(bytes <= limit, `default startup (${encoding}): ${bytes} bytes, ${bytes - limit} over the ${limit}-byte limit`);
  }
  assert.equal(/import\([\w$]+,\{with:\{type:"css"\}\}\)/.test(core.totalText), false);
  // Full single-strategy startup (linkStyles + staticHosts + renderCompletion) stays bounded
  // and keeps unused inline/module CSS engines out of the bundle.
  excludes(full.inputs, ['element/inline-styles.js', 'element/module-styles.js']);
  for (const [encoding, bytes, limit] of [
    ['raw', full.initialBytes, 91_500], ['gzip', full.initialGzip, 34_550],
  ] as const) {
    assert.ok(bytes <= limit, `full opt-in startup (${encoding}): ${bytes} bytes, ${bytes - limit} over the ${limit}-byte limit`);
  }
  assert.equal(/import\([\w$]+,\{with:\{type:"css"\}\}\)/.test(full.initialText), false);
});

test('production rendering excludes development diagnostics from every chunk', async () => {
  const core = await bundle('buffered');
  excludes(core.inputs, ['hydration-mismatch.js']);
  for (const diagnostic of [
    'was compiled with',
    'so it hydrated eagerly instead',
    'but they are already installed in the opposite order',
    'uses virtualized <for>',
  ]) {
    assert.equal(core.totalText.includes(diagnostic), false, `${diagnostic} is development-only`);
  }
  excludes(core.inputs, [
    'virtual/fixed.js', 'virtual/measured.js', 'virtual/grid.js', 'virtual/rail.js',
  ]);
});

test('virtual subpaths are strictly opt-in and tree-shake unselected strategies', async () => {
  const [core, withCompletion, vFixed, vMeasured, vGrid, vRail] = await Promise.all([
    bundle('buffered'),
    bundle('bufferedRenderCompletion'),
    bundle('virtualFixed'),
    bundle('virtualMeasured'),
    bundle('virtualGrid'),
    bundle('virtualRail'),
  ]);
  excludes(core.inputs, [
    'virtual/fixed.js', 'virtual/measured.js', 'virtual/grid.js', 'virtual/rail.js',
  ]);
  assert.ok([...vFixed.inputs].some(input => input.endsWith('/virtual/fixed.js')));
  excludes(vFixed.inputs, ['virtual/measured.js', 'virtual/grid.js', 'virtual/rail.js']);

  assert.ok([...vMeasured.inputs].some(input => input.endsWith('/virtual/measured.js')));
  excludes(vMeasured.inputs, ['virtual/grid.js', 'virtual/rail.js']);

  assert.ok([...vGrid.inputs].some(input => input.endsWith('/virtual/grid.js')));
  excludes(vGrid.inputs, ['virtual/measured.js', 'virtual/rail.js']);

  assert.ok([...vRail.inputs].some(input => input.endsWith('/virtual/rail.js')));
  excludes(vRail.inputs, ['virtual/measured.js', 'virtual/grid.js']);

  // Keep each opt-in virtual subpath compact and bounded (measured above renderCompletion,
  // which virtual/fixed.js installs automatically).
  const fixedDelta = vFixed.initialBrotli - withCompletion.initialBrotli;
  const measuredDelta = vMeasured.initialBrotli - vFixed.initialBrotli;
  const gridDelta = vGrid.initialBrotli - vFixed.initialBrotli;
  const railDelta = vRail.initialBrotli - vFixed.initialBrotli;
  assert.ok(fixedDelta <= 9_400, `virtual/fixed.js adds ${fixedDelta} brotli bytes`);
  assert.ok(measuredDelta <= 2_000, `virtual/measured.js adds ${measuredDelta} brotli bytes`);
  assert.ok(gridDelta <= 3_000, `virtual/grid.js adds ${gridDelta} brotli bytes`);
  assert.ok(railDelta <= 800, `virtual/rail.js adds ${railDelta} brotli bytes`);
});

test('component assets and routing reuse the opted-in style engine', async () => {
  const [combined, rendererOnly, assetsOnly, routerOnly] = await Promise.all([
    bundle('routedAssets'), bundle('bufferedShadowLink'), bundle('componentAssets'), bundle('jsonRouter'),
  ]);
  for (const file of [
    '/element/style-catalog.js', '/element/styles.js', '/element/link-styles.js',
  ]) {
    const sources = [...combined.inputs].filter(input => input.endsWith(file));
    assert.equal(sources.length, 1, `${file} must have one shared source`);
    assert.equal(combined.inputCopies.get(sources[0]), 1, `${file} must contribute code to one output`);
  }
  assert.ok(combined.totalBytes < rendererOnly.totalBytes + assetsOnly.totalBytes + routerOnly.totalBytes,
    'the composed application must reuse shared implementation bytes');
});

test('JSON-only routing excludes streaming and unselected policies from all emitted chunks', async () => {
  const [json, full] = await Promise.all([bundle('jsonRouter'), bundle('fullRouter')]);
  excludes(json.inputs, [
    'ndjson.js', 'ndjson-reader.js', 'cache.js', 'actions.js', 'pending.js',
    'preload.js', 'preload-path.js', 'prepared-preload.js', 'route-boundary.js', 'view-transitions.js',
    'diagnostics.js',
  ]);
  assert.ok(json.totalBytes < full.totalBytes * 0.9, 'lean routing should exclude at least 10% of the full dependency graph');
});

test('preparing intent before hydration keeps navigation out of the initial graph', async () => {
  const app = await bundle('interactionRouter');
  excludes(app.initialInputs, [
    'router-core.js', 'route-element.js', 'chain.js', 'cache.js', 'actions.js',
    'route-links.js', 'view-transitions.js', 'ndjson-reader.js',
  ]);
  assert.ok([...app.initialInputs].some(input => input.endsWith('/prepared-preload.js')));
  assert.ok([...app.inputs].some(input => input.endsWith('/router-core.js')));
  assert.ok(app.initialGzip < 6_000, `intent startup: ${app.initialGzip} bytes gzip`);
});

test('NDJSON routing adds only the partial reader, not unrelated router policies', async () => {
  const streamed = await bundle('ndjsonRouter');
  assert.ok([...streamed.inputs].some(input => input.endsWith('/ndjson-reader.js')));
  excludes(streamed.inputs, [
    'streaming-coordinator.js', 'cache.js', 'actions.js', 'pending.js', 'preload.js',
    'preload-path.js', 'route-boundary.js', 'view-transitions.js',
  ]);
});

test('resource and record consumers have no route or rendering engine dependency', async () => {
  const [resources, records, templates] = await Promise.all([
    bundle('resources'), bundle('records'), bundle('templates'),
  ]);
  for (const output of [resources, records, templates]) {
    excludes(output.inputs, [
      'router-core.js', 'chain.js', 'route-element.js',
      'template-element.js', 'element.js', 'element/styles.js',
      'element/link-styles.js', 'streaming-coordinator.js',
    ]);
  }
  excludes(resources.inputs, ['streaming.js', 'ndjson-reader.js']);
});

test('lazy regions add one small framework runtime and no delivery code', async () => {
  const [core, withCompletion, lazy] = await Promise.all([
    bundle('buffered'),
    bundle('bufferedRenderCompletion'),
    bundle('lazyRegions'),
  ]);
  assert.equal(
    [...lazy.inputs].some(input => /\/webui-delivery\/(dist|src)\//.test(input)),
    false,
    'lazy regions must not depend on routing delivery',
  );
  assert.ok([...lazy.initialInputs].some(input => input.endsWith('/lazy-entry.js')));
  excludes(core.inputs, ['lazy-entry.js', 'lazy-runtime.js', 'lazy-scripts.js']);
  assert.equal(lazy.initialText.includes('defined at startup'), false, 'the startup guard is development-only');
  assert.equal(lazy.initialText.includes('no script defines'), false, 'the missing-script warning is development-only');
  // Measured above renderCompletion (which lazy-entry.js installs automatically) and
  // excludes all CSS runtime modules when no style strategy is installed.
  // Because bare `buffered` no longer bundles `asset-base.js` or `speculation.js`,
  // this delta covers the full lazy runtime plus those shared helpers.
  excludes(lazy.inputs, [
    'element/styles.js', 'element/style-common.js', 'element/style-catalog.js',
    'element/link-styles.js', 'element/inline-styles.js', 'element/module-styles.js',
  ]);
  const added = lazy.initialBrotli - withCompletion.initialBrotli;
  assert.ok(added <= 3_300, `lazy runtime adds ${added} brotli bytes`);
  assert.ok(lazy.initialBrotli <= 26_150, `lazyRegions total ${lazy.initialBrotli} > 26150 brotli bytes`);
});

test('opt-in WebUIFormElement stays separate from normal bootstrap and unrelated runtimes', async () => {
  const form = await bundle('formElement');
  assert.ok([...form.initialInputs].some(input => input.endsWith('/form.js')));
  excludes(form.inputs, [
    'router-core.js', 'streaming-coordinator.js', 'lazy-entry.js', 'lazy-hydration-coordinator.js',
  ]);
});
test('early progressive HTML remains separate from network partial decoding and authored rendering', async () => {
  const [progressive, lite, withStyles, fallback] = await Promise.all([
    bundle('progressive'),
    bundle('progressiveLite'),
    bundle('progressiveWithStyles'),
    bundle('dpuFallback'),
  ]);
  excludes(progressive.inputs, ['router-core.js', 'ndjson-reader.js']);
  excludes(progressive.initialInputs, [
    'template-element.js', 'element.js', 'element/link-styles.js', 'streaming-dpu-fallback.js',
  ]);
  // Bound parsed code; compressed sizes remain measurements in the profile report.
  assert.ok(progressive.initialBytes <= 32 * 1024, `early bootstrap: ${progressive.initialBytes} bytes`);

  // Pure-ESM startStreaming() drops spans, inline style catalog, and the dormant static-host runtime.
  excludes(lite.inputs, [
    'streaming-spans.js', 'streaming-styles-entry.js', 'element/style-catalog.js',
    'streaming-template-hosts.js', 'streaming-host-runtime.js',
    'template-element.js', 'element.js', 'router-core.js', 'ndjson-reader.js',
  ]);
  excludes(lite.initialInputs, ['streaming-dpu-fallback.js']);
  assert.ok(lite.initialGzip <= 8_400, `progressiveLite initialGzip ${lite.initialGzip} > 8400`);
  assert.ok(lite.totalBytes <= 26_000, `progressiveLite totalBytes ${lite.totalBytes} > 26000`);

  excludes(withStyles.inputs, [
    'streaming-spans.js', 'streaming-template-hosts.js', 'streaming-host-runtime.js',
  ]);
  assert.ok(withStyles.initialGzip <= 9_800, `progressiveWithStyles initialGzip ${withStyles.initialGzip} > 9800`);

  // Standalone scriptless DPU fallback stays a tiny zero-import leaf (~1.4 KB brotli).
  excludes(fallback.inputs, [
    'streaming-coordinator.js', 'streaming-install.js', 'template-registry.js',
    'lifecycle.js', 'trusted-types-policy.js', 'element/style-catalog.js',
  ]);
  assert.ok(fallback.initialBytes <= 3_800, `dpuFallback raw ${fallback.initialBytes} > 3800`);
  assert.ok(fallback.initialGzip <= 1_700, `dpuFallback gzip ${fallback.initialGzip} > 1700`);
  assert.ok(fallback.initialBrotli <= 1_500, `dpuFallback brotli ${fallback.initialBrotli} > 1500`);
});

test('pure-ESM strategy subpaths and 7-bit __WEBUI_FEATURES__ tree-shake unused engines and template subsystems', async () => {
  const [
    core,
    lightLink,
    shadowLink,
    styleOnly,
    moduleOnly,
    withCompletion,
    islandLight,
    islandNoCss,
    pureClient,
    pureClientMin,
    ssrOnlyFull,
  ] = await Promise.all([
    bundle('buffered'),
    bundle('bufferedLightLink'),
    bundle('bufferedShadowLink'),
    bundle('bufferedStyleOnly'),
    bundle('bufferedModuleOnly'),
    bundle('bufferedRenderCompletion'),
    bundle('simpleIslandLightLink'),
    bundle('simpleIslandNoCss'),
    bundle('pureClientMount'),
    bundle('pureClientMountMinimal'),
    bundle('ssrOnlyFull'),
  ]);

  // Gap 1: Pure-ESM CSS strategy tree-shaking (zero defines required)
  excludes(lightLink.inputs, [
    'element/link-styles.js', 'element/inline-styles.js', 'element/module-styles.js',
    'render-completion.js', 'static-host.js',
  ]);
  assert.equal(/import\([\w$]+,\{with:\{type:"css"\}\}\)/.test(lightLink.totalText), false);
  excludes(shadowLink.inputs, [
    'element/inline-styles.js', 'element/module-styles.js', 'render-completion.js', 'static-host.js',
  ]);
  excludes(styleOnly.inputs, [
    'element/link-styles.js', 'element/light-link-styles.js', 'element/module-styles.js',
    'render-completion.js', 'static-host.js',
  ]);
  excludes(moduleOnly.inputs, [
    'element/link-styles.js', 'element/light-link-styles.js', 'element/inline-styles.js',
    'render-completion.js', 'static-host.js',
  ]);
  assert.match(moduleOnly.initialText, /import\([\w$]+,\{with:\{type:"css"\}\}\)/);

  // Gap 2: render-completion and hydration excluded by default; opt-in via { renderCompletion }
  assert.equal(core.totalText.includes('FinalizationRegistry'), false);
  assert.equal(withCompletion.totalText.includes('FinalizationRegistry'), true);
  excludes(core.inputs, ['hydration-completion.js']);
  excludes(withCompletion.inputs, ['hydration-completion.js']);
  const withHydration = await bundle('bufferedHydration');
  assert.ok([...withHydration.inputs].some(input => input.endsWith('/hydration-completion.js')));
  const hydrationDelta = withHydration.initialBrotli - withCompletion.initialBrotli;
  assert.ok(hydrationDelta <= 2_330, `hydration.js adds ${hydrationDelta} brotli bytes`);

  // Gap 3: 7-bit __WEBUI_FEATURES__ splits SSR hydration (FEATURE_HYDRATE) from client mount (FEATURE_CLIENT_MOUNT)
  // SSR-only island (FEATURE_HYDRATE = 64) drops diff.js, template-conditions.js, form-preservation.js, and $wire cloning
  excludes(islandLight.inputs, [
    'element/link-styles.js', 'element/inline-styles.js', 'element/module-styles.js',
    'element/diff.js', 'static-host.js', 'template-conditions.js', 'render-completion.js',
    'form-preservation.js',
  ]);
  assert.ok(bytesOf(islandLight, 'template-content.js') <= 600);
  excludes(islandNoCss.inputs, [
    'element/styles.js', 'element/style-common.js', 'element/style-catalog.js',
    'element/link-styles.js', 'element/light-link-styles.js', 'element/inline-styles.js',
    'element/module-styles.js', 'element/diff.js', 'static-host.js',
    'template-conditions.js', 'render-completion.js', 'form-preservation.js',
  ]);
  // Full SSR-only runtime (FEATURE_CLIENT_MOUNT = 0) drops client template cloning ($wire / cloneTemplateContent)
  assert.ok(bytesOf(ssrOnlyFull, 'template-content.js') <= 600);
  // Pure client-mounted SPA (FEATURE_HYDRATE = 0) drops SSR hydration completely (element/markers.js, template-layout.js, form-preservation.js)
  excludes(pureClient.inputs, [
    'element/markers.js', 'template-layout.js', 'form-preservation.js', 'hydration-mismatch.js',
    'element/styles.js', 'static-host.js', 'render-completion.js',
  ]);
  excludes(pureClientMin.inputs, [
    'element/markers.js', 'template-layout.js', 'form-preservation.js', 'hydration-mismatch.js',
    'element/diff.js', 'template-conditions.js',
    'element/styles.js', 'static-host.js', 'render-completion.js',
  ]);

  // Tight gzip ceilings protecting the pure-ESM and 7-bit DCE reductions
  assert.ok(core.initialGzip <= 22_800, `bare buffered gzip ${core.initialGzip} > 22800`);
  assert.ok(lightLink.initialGzip <= 27_000, `lightLink gzip ${lightLink.initialGzip} > 27000`);
  assert.ok(shadowLink.initialGzip <= 31_500, `shadowLink gzip ${shadowLink.initialGzip} > 31500`);
  assert.ok(styleOnly.initialGzip <= 27_000, `styleOnly gzip ${styleOnly.initialGzip} > 27000`);
  assert.ok(moduleOnly.initialGzip <= 27_100, `moduleOnly gzip ${moduleOnly.initialGzip} > 27100`);
  assert.ok(islandLight.initialGzip <= 17_800, `islandLight gzip ${islandLight.initialGzip} > 17800`);
  assert.ok(islandNoCss.initialGzip <= 13_800, `islandNoCss gzip ${islandNoCss.initialGzip} > 13800`);
  assert.ok(ssrOnlyFull.initialGzip <= 20_800, `ssrOnlyFull gzip ${ssrOnlyFull.initialGzip} > 20800`);
  assert.ok(pureClient.initialGzip <= 18_800, `pureClient gzip ${pureClient.initialGzip} > 18800`);
  assert.ok(pureClientMin.initialGzip <= 13_600, `pureClientMin gzip ${pureClientMin.initialGzip} > 13600`);

  // Per-island event-delegated resumability startup stays tiny (~1.7 KB gz)
  // and pulls in zero core rendering, styling, or registry modules at initial load.
  const delegation = await bundle('islandDelegation');
  excludes(delegation.initialInputs, [
    'template-element.js', 'element.js', 'runtime.js', 'template-registry.js',
    'element/styles.js', 'element/link-styles.js',
    'render-completion.js', 'static-host.js', 'element/diff.js',
  ]);
  assert.ok(delegation.initialBytes <= 3_800, `islandDelegation raw ${delegation.initialBytes} > 3800`);
  assert.ok(delegation.initialGzip <= 1_800, `islandDelegation gzip ${delegation.initialGzip} > 1800`);
});

test('pure-ESM strategy opt-ins preserve Light Link readiness, Style catalog registration, and render-completion error', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
  const savedHtml = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');

  async function loadCompiled(contents: string, features?: number): Promise<Record<string, unknown>> {
    const define: Record<string, string> = { __WEBUI_DEV__: 'true' };
    if (features !== undefined) define.__WEBUI_FEATURES__ = String(features);
    const res = await build({
      stdin: { contents, resolveDir: resolve(root, 'packages/webui-delivery'), loader: 'js' },
      bundle: true,
      format: 'esm',
      write: false,
      define,
    });
    const code = res.outputFiles[0].text;
    return import(`data:text/javascript;base64,${Buffer.from(code).toString('base64')}`);
  }

  function makeMockEnv() {
    const appended: Array<Record<string, unknown>> = [];
    const mockWin = Object.assign(new EventTarget(), { __webui: {} }) as unknown as Record<string, unknown>;
    const mockDoc = {
      readyState: 'complete',
      baseURI: 'http://localhost/',
      getElementById: () => null,
      querySelector: () => null,
      querySelectorAll: () => [],
      head: {
        childElementCount: 0,
        children: [],
        appendChild: (node: Record<string, unknown>) => {
          appended.push(node);
          queueMicrotask(() => (node.onload as (() => void) | null)?.());
          return node;
        },
      },
      createElement: (tag: string) => ({
        tagName: tag.toUpperCase(),
        localName: tag,
        onload: null,
        onerror: null,
        remove() {},
      }),
    };
    Object.defineProperties(globalThis, {
      HTMLElement: { configurable: true, value: class {} },
      window: { configurable: true, value: mockWin },
      document: { configurable: true, value: mockDoc },
      customElements: { configurable: true, value: { get: () => undefined, define() {} } },
    });
    return { mockWin, mockDoc, appended };
  }

  try {
    // 1. Light Link opt-in: bridge registers catalog AND returns readiness Promise.
    const lightEnv = makeMockEnv();
    const lightMod = await loadCompiled(`
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js';
      import { hasRegisteredComponentStyleResource } from '../webui-framework/dist/element/style-catalog.js';
      export { startRuntime, lightLinkStyles, hasRegisteredComponentStyleResource };
    `);
    (lightMod.startRuntime as (opts: unknown) => void)({ styles: lightMod.lightLinkStyles });
    assert.equal(typeof (lightEnv.mockWin as Record<string, unknown>).__webuiPrepareResources, 'function');
    assert.equal(typeof (lightEnv.mockWin as Record<string, unknown>).__webuiPreloadStyles, 'function');
    const regLight = (lightEnv.mockWin as Record<string, (v: unknown) => Promise<void> | undefined>).__webuiRegisterComponentStyles;
    assert.equal(typeof regLight, 'function');
    const ready = regLight({
      version: 1,
      strategy: 'link',
      resources: { card: { kind: 'link', href: '/card.css' } },
      closures: { card: ['card'] },
    });
    assert.ok(ready instanceof Promise, 'Light Link bridge must return a readiness promise');
    await ready;
    assert.equal(lightEnv.appended.length, 1, 'Light Link preload link was appended');
    assert.equal(
      (lightMod.hasRegisteredComponentStyleResource as (id: string) => boolean)('card'),
      true,
      'Light Link bridge must register componentStyles into the document catalog',
    );

    // 2. Inline Style opt-in: bridge registers catalog cleanly.
    const styleEnv = makeMockEnv();
    const styleMod = await loadCompiled(`
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
      import { hasRegisteredComponentStyleResource } from '../webui-framework/dist/element/style-catalog.js';
      export { startRuntime, inlineStyles, hasRegisteredComponentStyleResource };
    `);
    (styleMod.startRuntime as (opts: unknown) => void)({ styles: styleMod.inlineStyles });
    const regStyle = (styleEnv.mockWin as Record<string, (v: unknown) => Promise<void> | undefined>).__webuiRegisterComponentStyles;
    const styleRes = regStyle({
      version: 1,
      strategy: 'style',
      resources: { box: { kind: 'style', css: '.box{color:red}' } },
      closures: { box: ['box'] },
    });
    assert.equal(styleRes, undefined);
    assert.equal(
      (styleMod.hasRegisteredComponentStyleResource as (id: string) => boolean)('box'),
      true,
      'Style-only bridge must register componentStyles into the document catalog',
    );

    // 3. Bare startRuntime() without renderCompletion rejects $whenRendered() with an actionable message.
    makeMockEnv();
    const bareMod = await loadCompiled(`
      import { requestWhenRendered } from '../webui-framework/dist/render-completion-contract.js';
      export { requestWhenRendered };
    `, 0);
    await assert.rejects(
      () => (bareMod.requestWhenRendered as (el: unknown, unavailable?: string) => Promise<void>)({ isConnected: true }, undefined),
      /renderCompletion/,
    );
  } finally {
    for (const [name, desc] of [
      ['window', savedWindow],
      ['document', savedDocument],
      ['HTMLElement', savedHtml],
      ['customElements', savedCustom],
    ] as const) {
      if (desc) Object.defineProperty(globalThis, name, desc);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

interface EsmDepthCeiling {
  /** Maximum browser waterfall waves (1 = zero extra static import hops). */
  readonly maxWaterfallDepth: number;
  /** Maximum longest static import chain length from the entrypoint. */
  readonly maxChainDepth: number;
  /** Optional cap on total statically reachable ESM modules for lean entrypoints. */
  readonly maxModules?: number;
}

interface EsmImportGraphMetrics {
  readonly entrypoint: string;
  readonly staticModules: number;
  readonly waterfallDepth: number;
  readonly maxChainDepth: number;
  readonly hasCycle: boolean;
  readonly longestChain: readonly string[];
}

const esmImportDepthCeilings: Readonly<Record<string, EsmDepthCeiling>> = {
  // Zero-hop / ultra-lean startup entrypoints
  '@microsoft/webui-framework/dpu-fallback.js': { maxWaterfallDepth: 1, maxChainDepth: 1, maxModules: 1 },
  '@microsoft/webui-framework/island-delegation.js': { maxWaterfallDepth: 1, maxChainDepth: 1, maxModules: 1 },
  '@microsoft/webui-framework/features.js': { maxWaterfallDepth: 1, maxChainDepth: 1, maxModules: 1 },
  '@microsoft/webui-framework/interaction-hydration.js': { maxWaterfallDepth: 2, maxChainDepth: 2, maxModules: 2 },
  '@microsoft/webui-framework/streaming/spans.js': { maxWaterfallDepth: 2, maxChainDepth: 2, maxModules: 3 },
  '@microsoft/webui-framework/streaming/styles.js': { maxWaterfallDepth: 3, maxChainDepth: 3, maxModules: 6 },
  '@microsoft/webui-framework/streaming/static-hosts.js': { maxWaterfallDepth: 3, maxChainDepth: 3, maxModules: 10 },
  '@microsoft/webui-framework/templates.js': { maxWaterfallDepth: 3, maxChainDepth: 3, maxModules: 9 },
  '@microsoft/webui-framework/runtime.js': { maxWaterfallDepth: 3, maxChainDepth: 4, maxModules: 12 },
  '@microsoft/webui-framework/render-completion.js': { maxWaterfallDepth: 3, maxChainDepth: 4, maxModules: 4 },
  '@microsoft/webui-framework/hydration.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/lazy-hydration.js': { maxWaterfallDepth: 4, maxChainDepth: 4, maxModules: 5 },
  '@microsoft/webui-framework/template-cache.js': { maxWaterfallDepth: 4, maxChainDepth: 4, maxModules: 10 },
  // Core element, static host, lazy, form, virtual, and streaming entrypoints
  '@microsoft/webui-framework': { maxWaterfallDepth: 4, maxChainDepth: 6 },
  '@microsoft/webui-framework/aot.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/aot-runtime.js': { maxWaterfallDepth: 4, maxChainDepth: 5 },
  '@microsoft/webui-framework/aot-form.js': { maxWaterfallDepth: 5, maxChainDepth: 7 },
  '@microsoft/webui-framework/aot-virtual.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/static-hosts.js': { maxWaterfallDepth: 4, maxChainDepth: 6 },
  '@microsoft/webui-framework/lazy.js': { maxWaterfallDepth: 4, maxChainDepth: 5 },
  '@microsoft/webui-framework/lazy-prefetch.js': { maxWaterfallDepth: 4, maxChainDepth: 5 },
  '@microsoft/webui-framework/virtual/fixed.js': { maxWaterfallDepth: 4, maxChainDepth: 5 },
  '@microsoft/webui-framework/virtual/measured.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/virtual/grid.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/virtual/rail.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/form.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/stream-text.js': { maxWaterfallDepth: 1, maxChainDepth: 1, maxModules: 1 },
  '@microsoft/webui-framework/streaming-runtime.js': { maxWaterfallDepth: 5, maxChainDepth: 6 },
  '@microsoft/webui-framework/component-asset-runtime.js': { maxWaterfallDepth: 5, maxChainDepth: 5 },
  '@microsoft/webui-framework/component-asset.js': { maxWaterfallDepth: 6, maxChainDepth: 6 },
  // Pure-ESM style strategy subpaths
  '@microsoft/webui-framework/styles/link.js': { maxWaterfallDepth: 4, maxChainDepth: 7 },
  '@microsoft/webui-framework/styles/module.js': { maxWaterfallDepth: 5, maxChainDepth: 7 },
  '@microsoft/webui-framework/styles/light-link.js': { maxWaterfallDepth: 6, maxChainDepth: 7 },
  '@microsoft/webui-framework/styles/style.js': { maxWaterfallDepth: 6, maxChainDepth: 7 },
  // Delivery entrypoints
  '@microsoft/webui-delivery/resources.js': { maxWaterfallDepth: 3, maxChainDepth: 4, maxModules: 7 },
  '@microsoft/webui-delivery/router.js': { maxWaterfallDepth: 4, maxChainDepth: 6 },
  '@microsoft/webui-delivery/router/preload.js': { maxWaterfallDepth: 4, maxChainDepth: 5, maxModules: 7 },
};

async function measureStaticEsmImportGraph(specifier: string): Promise<EsmImportGraphMetrics> {
  const result = await build({
    absWorkingDir: root,
    stdin: {
      contents: `import * as entry from '${specifier}'; globalThis.__webuiEsmProbe = entry;`,
      sourcefile: 'esm-depth-probe.js',
      resolveDir: consumerRoot,
      loader: 'js',
    },
    bundle: true,
    format: 'esm',
    write: false,
    metafile: true,
    platform: 'browser',
    target: 'es2022',
    supported: { 'import-attributes': true },
    define: { __WEBUI_DEV__: 'false' },
    logLevel: 'silent',
  });
  const inputs = result.metafile.inputs;
  const probeKey = Object.keys(inputs).find(key => key.replaceAll('\\', '/').endsWith('/esm-depth-probe.js') || key === 'esm-depth-probe.js');
  assert.ok(probeKey, `probe input missing for ${specifier}`);
  const rootEdge = inputs[probeKey].imports.find(edge => !edge.external && edge.kind !== 'dynamic-import');
  assert.ok(rootEdge && inputs[rootEdge.path], `could not resolve static entrypoint for ${specifier}`);
  const entrypoint = rootEdge.path;

  // 1. Iterative BFS over static ESM edges computes exact unbundled fetch-wave
  //    depth (shortest-path distance from entrypoint) and the reachable subgraph.
  const dist = new Map<string, number>([[entrypoint, 1]]);
  const adj = new Map<string, string[]>();
  const inDegree = new Map<string, number>([[entrypoint, 0]]);
  const bfsQueue = [entrypoint];
  let waterfallDepth = 1;

  for (let head = 0; head < bfsQueue.length; head++) {
    const node = bfsQueue[head];
    const depth = dist.get(node)!;
    if (depth > waterfallDepth) waterfallDepth = depth;
    const seenTargets = new Set<string>();
    const neighbors: string[] = [];
    for (const edge of inputs[node]?.imports ?? []) {
      if (edge.external || edge.kind === 'dynamic-import' || !inputs[edge.path]) continue;
      if (seenTargets.has(edge.path)) continue;
      seenTargets.add(edge.path);
      neighbors.push(edge.path);
      if (!dist.has(edge.path)) {
        dist.set(edge.path, depth + 1);
        inDegree.set(edge.path, 0);
        bfsQueue.push(edge.path);
      }
      inDegree.set(edge.path, (inDegree.get(edge.path) ?? 0) + 1);
    }
    adj.set(node, neighbors);
  }

  // 2. Iterative Kahn topological sort verifies acyclicity and computes the
  //    exact longest static import chain in O(V + E).
  const topoQueue: string[] = [];
  for (const [node, deg] of inDegree) {
    if (deg === 0) topoQueue.push(node);
  }
  const longest = new Map<string, number>([[entrypoint, 1]]);
  const parent = new Map<string, string | null>([[entrypoint, null]]);
  let visited = 0;
  let maxChainDepth = 1;
  let maxChainTail = entrypoint;

  for (let head = 0; head < topoQueue.length; head++) {
    const node = topoQueue[head];
    visited += 1;
    const nodeLen = longest.get(node) ?? 1;
    if (nodeLen > maxChainDepth) {
      maxChainDepth = nodeLen;
      maxChainTail = node;
    }
    for (const next of adj.get(node) ?? []) {
      const candidate = nodeLen + 1;
      if (candidate > (longest.get(next) ?? 0)) {
        longest.set(next, candidate);
        parent.set(next, node);
      }
      const remaining = inDegree.get(next)! - 1;
      inDegree.set(next, remaining);
      if (remaining === 0) topoQueue.push(next);
    }
  }

  const hasCycle = visited !== dist.size;
  const longestChain: string[] = [];
  if (!hasCycle) {
    for (let cursor: string | null | undefined = maxChainTail; cursor; cursor = parent.get(cursor)) {
      longestChain.push(cursor.replaceAll('\\', '/'));
    }
    longestChain.reverse();
  }

  return {
    entrypoint: entrypoint.replaceAll('\\', '/'),
    staticModules: dist.size,
    waterfallDepth,
    maxChainDepth,
    hasCycle,
    longestChain,
  };
}

function exportedSpecifiers(packageDir: string, packageName: string): string[] {
  const pkg = JSON.parse(readFileSync(resolve(root, 'packages', packageDir, 'package.json'), 'utf8')) as {
    exports?: Record<string, unknown>;
  };
  return Object.keys(pkg.exports ?? {}).map(subpath =>
    subpath === '.' ? packageName : `${packageName}/${subpath.replace(/^\.\//, '')}`,
  );
}

test('unbundled ESM public entrypoints enforce static import-depth ceilings and remain acyclic', async () => {
  const allExports = [
    ...exportedSpecifiers('webui-framework', '@microsoft/webui-framework'),
    ...exportedSpecifiers('webui-delivery', '@microsoft/webui-delivery'),
  ].sort();
  const coveredExports = Object.keys(esmImportDepthCeilings).sort();
  assert.deepEqual(
    coveredExports,
    allExports,
    'every public package export must declare an unbundled ESM import-depth ceiling',
  );

  const measured = await Promise.all(
    allExports.map(async specifier => [specifier, await measureStaticEsmImportGraph(specifier)] as const),
  );

  for (const [specifier, metrics] of measured) {
    const ceiling = esmImportDepthCeilings[specifier];
    const chainSummary = metrics.longestChain.map(p => p.split('/dist/').pop() ?? p).join(' -> ');
    assert.equal(
      metrics.hasCycle,
      false,
      `${specifier} must not introduce circular static ESM imports`,
    );
    assert.ok(
      metrics.waterfallDepth <= ceiling.maxWaterfallDepth,
      `${specifier} unbundled waterfall depth ${metrics.waterfallDepth} exceeds ceiling ${ceiling.maxWaterfallDepth} (${metrics.staticModules} static modules; longest chain: ${chainSummary})`,
    );
    assert.ok(
      metrics.maxChainDepth <= ceiling.maxChainDepth,
      `${specifier} longest static ESM import chain ${metrics.maxChainDepth} exceeds ceiling ${ceiling.maxChainDepth} (${chainSummary})`,
    );
    if (ceiling.maxModules !== undefined) {
      assert.ok(
        metrics.staticModules <= ceiling.maxModules,
        `${specifier} pulls ${metrics.staticModules} static ESM modules, exceeding lean ceiling ${ceiling.maxModules}`,
      );
    }
  }
});

test('combined delivery reuses shared code and records public bundle measurements', async () => {
  const names = Object.keys(entries) as Profile[];
  const profiles = await Promise.all(names.map(bundle));
  const combined = await bundle('combined');
  for (const file of ['/router-core.js', '/lazy-entry.js', '/template-element.js']) {
    assert.ok([...combined.inputs].some(input => input.endsWith(file)), `${file} is bundled once`);
  }
  const output = resolve(root, 'target', process.env.WEBUI_PACKAGE_TEST_ROOT
    ? 'delivery-packed-public.json' : 'delivery-public-after.json');
  mkdirSync(dirname(output), { recursive: true });
  writeFileSync(output, JSON.stringify(Object.fromEntries(names.map((name, index) => {
    const { inputs, initialInputs, initialText: _text, totalText: _totalText, inputCopies: _copies, inputBytes: _bytes, ...sizes } = profiles[index];
    return [name, { ...sizes, inputs: [...inputs], initialInputs: [...initialInputs] }];
  })), null, 2));
});
