// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { mkdirSync, writeFileSync } from 'node:fs';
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
  // Keep shared dependency order identical so minifier naming does not skew the byte comparison.
  styled: `${renderer} import '@microsoft/webui-framework/styles.js';`,
  templates: `export { getTemplate, registerTemplateData } from '@microsoft/webui-framework/templates.js';`,
  progressive: `import '@microsoft/webui-framework/streaming.js';`,
  jsonRouter: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; new WebUIRouter().start();`,
  ndjsonRouter: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; import { ndjson } from '@microsoft/webui-delivery/resources.js'; new WebUIRouter().start({ transport: ndjson() });`,
  fullRouter: `import { WebUIRouter, navigationCache, routeActions, routePreload, routeBoundaries, viewTransitions, routeDiagnostics } from '@microsoft/webui-delivery/router.js'; import { ndjson } from '@microsoft/webui-delivery/resources.js'; new WebUIRouter().start({ transport: ndjson(), cache: navigationCache(), actions: routeActions(), preload: routePreload(), boundaries: routeBoundaries, transitions: viewTransitions, diagnostics: routeDiagnostics });`,
  resources: `export { fetchComponentTemplates, readJsonPartial } from '@microsoft/webui-delivery/resources.js';`,
  records: `export { ndjson } from '@microsoft/webui-delivery/resources.js';`,
  lazyRegions: `import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js'; registerGeneratedLazyScripts({}, {}); ${renderer}`,
  formElement: `import { WebUIFormElement } from '@microsoft/webui-framework/form.js'; ${renderer} window.FormWidget = class extends WebUIFormElement {};`,
  combined: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; import '@microsoft/webui-framework/lazy.js'; ${renderer} new WebUIRouter().start();`,
  componentAssets: assetConsumer,
  routedAssets: `import { WebUIRouter } from '@microsoft/webui-delivery/router.js'; ${renderer} ${assetConsumer} new WebUIRouter().start();`,
  queryHelper: `export { parseQuery } from '@microsoft/webui-delivery/router.js';`,
  decoratorOnly: `export { observable } from '@microsoft/webui-framework';`,
  virtualFixed: `import '@microsoft/webui-framework/virtual/fixed.js'; ${renderer}`,
  virtualMeasured: `import '@microsoft/webui-framework/virtual/measured.js'; ${renderer}`,
  virtualGrid: `import '@microsoft/webui-framework/virtual/grid.js'; ${renderer}`,
  virtualRail: `import '@microsoft/webui-framework/virtual/rail.js'; ${renderer}`,
  minimalLightLink: `import { WebUIElement } from '@microsoft/webui-framework'; import { startMinimalRuntime } from '@microsoft/webui-framework/runtime.js'; import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js'; window.Widget = class extends WebUIElement {}; startMinimalRuntime({ styles: lightLinkStyles });`,
  bufferedLightLink: renderer,
  bufferedShadowLink: renderer,
  bufferedStyleOnly: renderer,
  bufferedModuleOnly: renderer,
  bufferedNoStyles: renderer,
  bufferedNoCompletion: renderer,
  simpleIslandLightLink: renderer,
  simpleIslandNoCss: renderer,
  islandDelegation: `import { installIslandDelegation } from '@microsoft/webui-framework/island-delegation.js'; installIslandDelegation({ 'like-button': () => import('@microsoft/webui-framework/runtime.js') });`,
};
type Profile = keyof typeof entries;

const profileDefines: Partial<Record<Profile, Record<string, string>>> = {
  bufferedLightLink: { __WEBUI_FEATURES__: String(0x7F1) },
  bufferedShadowLink: { __WEBUI_FEATURES__: String(0x7F3) },
  bufferedStyleOnly: { __WEBUI_FEATURES__: String(0x7F4) },
  bufferedModuleOnly: { __WEBUI_FEATURES__: String(0x7F8) },
  bufferedNoStyles: { __WEBUI_FEATURES__: String(0x7F0) },
  bufferedNoCompletion: { __WEBUI_FEATURES__: String(0x7EF) },
  simpleIslandLightLink: { __WEBUI_FEATURES__: String(1) },
  simpleIslandNoCss: { __WEBUI_FEATURES__: String(0) },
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
    'element/styles.js', 'element/link-styles.js', 'styles-entry.js',
  ]);
});

test('normal bootstrap includes styling once and keeps optional coordinators separate', async () => {
  const [core, styled] = await Promise.all([bundle('buffered'), bundle('styled')]);
  excludes(core.inputs, [
    'styles-entry.js',
    'template-cache.js', 'streaming-coordinator.js', 'lazy-hydration-coordinator.js',
    'form.js', 'route-links.js', 'router-core.js',
  ]);
  for (const [encoding, bytes, limit] of [
    // Includes nested <for> live-range bounds, LIS keyed reconciliation,
    // progressive moveBefore() + connectedMoveCallback(), and Safari focus fallback.
    ['raw', core.initialBytes, 89_350], ['gzip', core.initialGzip, 30_950],
  ] as const) {
    assert.ok(bytes <= limit, `default startup (${encoding}): ${bytes} bytes, ${bytes - limit} over the ${limit}-byte limit`);
  }
  assert.ok(Math.abs(core.initialBytes - styled.initialBytes) <= 128,
    'the compatibility import must not bundle another style implementation');
  for (const [input, copies] of core.inputCopies) {
    if (input.endsWith('/buffered.ts')) continue;
    assert.equal(styled.inputCopies.get(input), copies, `${input} must not be duplicated by the compatibility import`);
  }
  excludes(new Set([...styled.inputs].filter(input => !core.inputs.has(input))), [
    'style-installation.js', 'element/style-catalog.js',
    'element/styles.js', 'element/link-styles.js',
  ]);
  // The CSS module loader imports a runtime specifier; bundling must leave it native.
  assert.match(styled.initialText, /import\([\w$]+,\{with:\{type:"css"\}\}\)/);
  assert.match(core.initialText, /import\([\w$]+,\{with:\{type:"css"\}\}\)/);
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
  const [core, vFixed, vMeasured, vGrid, vRail] = await Promise.all([
    bundle('buffered'),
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

  // Keep each opt-in virtual subpath compact and bounded.
  const fixedDelta = vFixed.initialBrotli - core.initialBrotli;
  const measuredDelta = vMeasured.initialBrotli - vFixed.initialBrotli;
  const gridDelta = vGrid.initialBrotli - vFixed.initialBrotli;
  const railDelta = vRail.initialBrotli - vFixed.initialBrotli;
  assert.ok(fixedDelta <= 9_400, `virtual/fixed.js adds ${fixedDelta} brotli bytes`);
  assert.ok(measuredDelta <= 2_000, `virtual/measured.js adds ${measuredDelta} brotli bytes`);
  assert.ok(gridDelta <= 3_000, `virtual/grid.js adds ${gridDelta} brotli bytes`);
  assert.ok(railDelta <= 800, `virtual/rail.js adds ${railDelta} brotli bytes`);
});

test('component assets and routing reuse the normal bootstrap style engine', async () => {
  const [combined, rendererOnly, assetsOnly, routerOnly] = await Promise.all([
    bundle('routedAssets'), bundle('buffered'), bundle('componentAssets'), bundle('jsonRouter'),
  ]);
  for (const file of [
    '/style-installation.js', '/element/style-catalog.js',
    '/element/styles.js', '/element/link-styles.js',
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
  const [core, lazy] = await Promise.all([bundle('buffered'), bundle('lazyRegions')]);
  assert.equal(
    [...lazy.inputs].some(input => /\/webui-delivery\/(dist|src)\//.test(input)),
    false,
    'lazy regions must not depend on routing delivery',
  );
  assert.ok([...lazy.initialInputs].some(input => input.endsWith('/lazy-entry.js')));
  excludes(core.inputs, ['lazy-entry.js', 'lazy-runtime.js', 'lazy-scripts.js']);
  assert.equal(lazy.initialText.includes('defined at startup'), false, 'the startup guard is development-only');
  assert.equal(lazy.initialText.includes('no script defines'), false, 'the missing-script warning is development-only');
  // The rendering core holds no lazy logic, so this is the whole cost of the
  // feature, including script loading through `registerGeneratedLazyScripts()`.
  const added = lazy.initialBrotli - core.initialBrotli;
  assert.ok(added <= 3_100, `lazy runtime adds ${added} brotli bytes`);
});

test('opt-in WebUIFormElement stays separate from normal bootstrap and unrelated runtimes', async () => {
  const form = await bundle('formElement');
  assert.ok([...form.initialInputs].some(input => input.endsWith('/form.js')));
  excludes(form.inputs, [
    'router-core.js', 'streaming-coordinator.js', 'lazy-entry.js', 'lazy-hydration-coordinator.js',
  ]);
});
test('early progressive HTML remains separate from network partial decoding and authored rendering', async () => {
  const progressive = await bundle('progressive');
  excludes(progressive.inputs, ['router-core.js', 'ndjson-reader.js']);
  excludes(progressive.initialInputs, ['template-element.js', 'element.js', 'element/link-styles.js']);
  // Bound parsed code; compressed sizes remain measurements in the profile report.
  assert.ok(progressive.initialBytes <= 32 * 1024, `early bootstrap: ${progressive.initialBytes} bytes`);
});

test('compile-time __WEBUI_FEATURES__ tree-shakes unused CSS engines, render-completion, and template subsystems', async () => {
  const [
    core,
    lightLink,
    shadowLink,
    styleOnly,
    moduleOnly,
    noStyles,
    noCompletion,
    islandLight,
    islandNoCss,
    minimalLight,
  ] = await Promise.all([
    bundle('buffered'),
    bundle('bufferedLightLink'),
    bundle('bufferedShadowLink'),
    bundle('bufferedStyleOnly'),
    bundle('bufferedModuleOnly'),
    bundle('bufferedNoStyles'),
    bundle('bufferedNoCompletion'),
    bundle('simpleIslandLightLink'),
    bundle('simpleIslandNoCss'),
    bundle('minimalLightLink'),
  ]);

  // Gap 1: CSS strategy tree-shaking
  excludes(lightLink.inputs, [
    'element/link-styles.js', 'element/inline-styles.js', 'element/module-styles.js',
  ]);
  assert.equal(/import\([\w$]+,\{with:\{type:"css"\}\}\)/.test(lightLink.totalText), false);
  excludes(shadowLink.inputs, ['element/inline-styles.js', 'element/module-styles.js']);
  excludes(styleOnly.inputs, [
    'element/link-styles.js', 'element/light-link-styles.js', 'element/module-styles.js',
  ]);
  excludes(moduleOnly.inputs, [
    'element/link-styles.js', 'element/light-link-styles.js', 'element/inline-styles.js',
  ]);
  assert.match(moduleOnly.initialText, /import\([\w$]+,\{with:\{type:"css"\}\}\)/);
  excludes(noStyles.inputs, [
    'style-installation.js', 'element/styles.js', 'element/style-common.js',
    'element/link-styles.js', 'element/light-link-styles.js', 'element/inline-styles.js',
    'element/module-styles.js', 'element/sheet-adopt.js',
  ]);
  assert.ok(bytesOf(noStyles, 'element/style-catalog.js') <= 180,
    'style-catalog.js should collapse to tiny no-op stubs when all CSS bits are cleared');

  // Gap 2: render-completion decoupling
  assert.equal(noCompletion.totalText.includes('FinalizationRegistry'), false);
  assert.ok(bytesOf(noCompletion, 'render-completion.js') <= 500,
    'render-completion.js should eliminate >90% of its observer code when stripped');

  // Gap 3: simple SSR island drops diff/static-host/template-conditions and shrinks template-content
  excludes(islandLight.inputs, [
    'element/link-styles.js', 'element/inline-styles.js', 'element/module-styles.js',
    'element/diff.js', 'static-host.js', 'template-conditions.js',
  ]);
  assert.equal(islandLight.totalText.includes('FinalizationRegistry'), false);
  assert.ok(bytesOf(islandLight, 'template-content.js') <= 600);
  excludes(islandNoCss.inputs, [
    'style-installation.js', 'element/styles.js', 'element/style-common.js',
    'element/link-styles.js', 'element/light-link-styles.js', 'element/inline-styles.js',
    'element/module-styles.js', 'element/diff.js', 'static-host.js', 'template-conditions.js',
  ]);
  assert.equal(islandNoCss.totalText.includes('FinalizationRegistry'), false);

  // Explicit opt-in subpath without any __WEBUI_FEATURES__ bundler define
  excludes(minimalLight.inputs, [
    'style-installation.js', 'element/link-styles.js', 'element/inline-styles.js',
    'element/module-styles.js', 'static-host.js',
  ]);

  // Tight gzip ceilings protecting the achieved reductions (accounting for PR #744 LIS + moveBefore in diff.ts)
  assert.ok(lightLink.initialGzip <= 25_600, `lightLink gzip ${lightLink.initialGzip} > 25600`);
  assert.ok(styleOnly.initialGzip <= 26_100, `styleOnly gzip ${styleOnly.initialGzip} > 26100`);
  assert.ok(moduleOnly.initialGzip <= 26_100, `moduleOnly gzip ${moduleOnly.initialGzip} > 26100`);
  assert.ok(noStyles.initialGzip <= 22_200, `noStyles gzip ${noStyles.initialGzip} > 22200`);
  assert.ok(noCompletion.initialGzip <= 29_200, `noCompletion gzip ${noCompletion.initialGzip} > 29200`);
  assert.ok(islandLight.initialGzip <= 17_500, `islandLight gzip ${islandLight.initialGzip} > 17500`);
  assert.ok(islandNoCss.initialGzip <= 13_000, `islandNoCss gzip ${islandNoCss.initialGzip} > 13000`);
  assert.ok(minimalLight.initialGzip < core.initialGzip - 4_500,
    `minimalLight (${minimalLight.initialGzip}) should save > 4.5 KB gzip over buffered (${core.initialGzip})`);

  // Per-island event-delegated resumability startup stays tiny (~1.7 KB gz)
  // and pulls in zero core rendering, styling, or registry modules at initial load.
  const delegation = await bundle('islandDelegation');
  excludes(delegation.initialInputs, [
    'template-element.js', 'element.js', 'runtime.js', 'template-registry.js',
    'style-installation.js', 'element/styles.js', 'element/link-styles.js',
    'render-completion.js', 'static-host.js', 'element/diff.js',
  ]);
  assert.ok(delegation.initialBytes <= 3_800, `islandDelegation raw ${delegation.initialBytes} > 3800`);
  assert.ok(delegation.initialGzip <= 1_800, `islandDelegation gzip ${delegation.initialGzip} > 1800`);
});

test('feature-gated builds preserve Light Link readiness, Style catalog registration, CSS-less asset passthrough, and render-completion guard', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
  const savedHtml = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');

  async function loadCompiled(contents: string, features: number): Promise<Record<string, unknown>> {
    const res = await build({
      stdin: { contents, resolveDir: resolve(root, 'packages/webui-delivery'), loader: 'js' },
      bundle: true,
      format: 'esm',
      write: false,
      define: { __WEBUI_DEV__: 'true', __WEBUI_FEATURES__: String(features) },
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
    // 1. Light Link only (__WEBUI_FEATURES__ = 1): bridge registers catalog AND returns readiness Promise.
    const lightEnv = makeMockEnv();
    const lightMod = await loadCompiled(`
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { hasRegisteredComponentStyleResource } from '../webui-framework/dist/element/style-catalog.js';
      export { startRuntime, hasRegisteredComponentStyleResource };
    `, 1);
    (lightMod.startRuntime as () => void)();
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

    // 2. Style only (__WEBUI_FEATURES__ = 4): bridge still registers catalog unconditionally.
    const styleEnv = makeMockEnv();
    const styleMod = await loadCompiled(`
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { hasRegisteredComponentStyleResource } from '../webui-framework/dist/element/style-catalog.js';
      export { startRuntime, hasRegisteredComponentStyleResource };
    `, 4);
    (styleMod.startRuntime as () => void)();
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

    // 3. Zero features (__WEBUI_FEATURES__ = 0): requireComponentStyles preserves present payloads
    // and installRenderCompletionRuntime throws cleanly instead of recursing.
    makeMockEnv();
    const zeroMod = await loadCompiled(`
      import { installRenderCompletionRuntime, whenRendered } from '@microsoft/webui-framework/render-completion.js';
      import { requireComponentStyles } from '../webui-framework/dist/element/style-catalog.js';
      export { installRenderCompletionRuntime, whenRendered, requireComponentStyles };
    `, 0);
    const payload = { version: 1, strategy: 'link', resources: {}, closures: {} };
    assert.equal((zeroMod.requireComponentStyles as (v: unknown) => unknown)(payload), payload);
    assert.throws(() => (zeroMod.requireComponentStyles as (v: unknown) => unknown)(undefined), /required/);
    assert.throws(
      () => (zeroMod.installRenderCompletionRuntime as () => void)(),
      /FEATURE_RENDER_COMPLETION/,
    );
    await assert.rejects(
      () => (zeroMod.whenRendered as (el: unknown) => Promise<void>)({ isConnected: true }),
      /FEATURE_RENDER_COMPLETION/,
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
