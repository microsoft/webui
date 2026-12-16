// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

/**
 * Item 1 (separate streaming entry): the default `@microsoft/webui-framework`
 * entry must NOT pull the streaming coordinator into its graph. Streaming is
 * opt-in via the `@microsoft/webui-framework/streaming-runtime.js` subpath
 * (`streaming-runtime.ts`), so a non-streaming host never pays for the
 * coordinator.
 *
 * Same guarantee applies to lazy hydration: the default entry must not
 * pull in the viewport/interaction coordinator. That is opt-in via the
 * `@microsoft/webui-framework/lazy-hydration.js` subpath
 * (`lazy-hydration-entry.ts`); compiled visibility policy alone falls back
 * to eager without it.
 *
 * The build is plain `tsc` (no bundler), so emitted JS preserves every static
 * and dynamic relative import. We walk the real emitted graph from `index.js`
 * and assert every coordinator module is unreachable — a transitive guarantee
 * a single-file source grep cannot give.
 *
 * The forbidden set is discovered from the emitted files rather than hard-coded,
 * so splitting a coordinator into more modules cannot silently escape it.
 */

/**
 * The one streaming module the default entry is allowed to reach.
 *
 * `streaming-mode.js` is a dependency-free leaf holding mode detection and the
 * shared hook symbols. `template-element.ts` must consult
 * `isStreamingHydrationMode()` on the hot hydration path, and importing the
 * coordinator instead would close a cycle
 * (`streaming.ts` → `static-host.ts` → `template-element.ts`). It contains no
 * coordinator state and pulls nothing else in.
 */
const ALLOWED_STREAMING_MODULES = new Set(['./streaming-mode.js']);

/**
 * Tokens that must never reach the always-shipped bundle.
 *
 * Component-span hydration is an opt-in streaming feature: the compiler
 * attribute names and the open-span registry that resolves them belong to the
 * coordinator graph. `TemplateElement` receives an already-resolved bypass
 * ancestor element and compares it by identity, so a non-streaming app pays
 * nothing for spans. One leaked string literal is enough to show that contract
 * broke — and because `streaming-mode.js` is allow-listed above, a leak there
 * would slip past the module-reachability walk. So the reachable graph is also
 * checked as text.
 */
const FORBIDDEN_ORDINARY_TOKENS = [
  // Compiler-owned span attribute names.
  'data-ws-span',
  'data-ws-enclosing',
  // Open-span registry surface.
  'registerEnclosingSpans',
  'prepareSpanCompletion',
  'spanHostFor',
  'openSpans',
  'SpanInstanceId',
  // Span registry diagnostics.
  'span instance ',
  'component span',
] as const;

/**
 * The one lazy-hydration module the default entry is allowed to reach.
 *
 * `lazy-hydration-contract.js` is a dependency-free contract: the activation symbol,
 * types, and a coordinator registry that `element.ts` consults through an
 * optional-chained reference. It contains no `IntersectionObserver` usage,
 * activation queue, or DOM traversal — that all lives in
 * `lazy-hydration-coordinator.js`, reachable only from the optional
 * `@microsoft/webui-framework/lazy-hydration.js` entry.
 */
const ALLOWED_LAZY_HYDRATION_MODULES = new Set(['./lazy-hydration-contract.js']);

/**
 * Walk the emitted static/dynamic import graph starting from `./index.js`.
 * The build is plain `tsc` (no bundler), so emitted JS preserves every
 * relative import verbatim — a transitive guarantee a single-file source grep
 * cannot give.
 */
function walkIndexImportGraph(distDir: string, entry = './index.js'): Set<string> {
  const staticImport = /(?:from|import)\s*\(?\s*['"](\.{1,2}\/[^'"]+)['"]/g;

  const visited = new Set<string>();
  const stack: string[] = [entry];

  while (stack.length > 0) {
    const spec = stack.pop() as string;
    if (visited.has(spec)) continue;
    visited.add(spec);

    let source: string;
    try {
      source = readFileSync(resolve(distDir, spec), 'utf8');
    } catch {
      // A `.js` specifier with no emitted file (e.g. a types-only import) is
      // not part of the runtime graph — skip it rather than fail the walk.
      continue;
    }

    for (const match of source.matchAll(staticImport)) {
      const next = match[1];
      // Normalize to a `./`-relative specifier keyed off the dist root.
      const abs = resolve(distDir, dirname(spec), next);
      const rel = './' + abs.slice(distDir.length + 1).split('\\').join('/');
      stack.push(rel);
    }
  }

  return visited;
}

describe('default entry decoupling', () => {
  test('default runtime entry excludes CSS strategies, static hosts, render completion, and optional coordinators', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));
    assert.ok(existsSync(resolve(distDir, 'runtime.js')), 'the renderer installer must be emitted');
    const visited = walkIndexImportGraph(distDir, './runtime.js');
    for (const forbidden of [
      './element/styles.js',
      './element/link-styles.js',
      './element/light-link-styles.js',
      './element/inline-styles.js',
      './element/module-styles.js',
      './element/style-catalog.js',
      './static-host.js',
      './render-completion.js',
      './template-cache.js',
      './template-cache-entry.js',
      './streaming-coordinator.js',
      './lazy-hydration-coordinator.js',
      './form.js',
      './stream-text.js',
    ]) {
      assert.equal(visited.has(forbidden), false, `${forbidden} must not reach default runtime.js`);
    }
    assert.ok(visited.has('./template-registry.js'));
    assert.equal(visited.has('./element.js'), false, 'runtime.js does not require authored behavior');
  });

  test('the template data entry excludes rendering and transport implementations', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));
    assert.ok(existsSync(resolve(distDir, 'templates-entry.js')), 'the template data entry must be emitted');
    const visited = walkIndexImportGraph(distDir, './templates-entry.js');
    for (const forbidden of [
      './template-element.js',
      './element.js',
      './static-host.js',
      './render-completion.js',
      './element/styles.js',
      './element/link-styles.js',
      './element/style-catalog.js',
      './template-cache.js',
      './streaming-coordinator.js',
    ]) {
      assert.equal(visited.has(forbidden), false, `${forbidden} must not reach the template data entry`);
    }
    assert.ok(visited.has('./template-registry.js'));
  });

  test('each opt-in CSS strategy subpath reaches only its own engine', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));
    const lightLink = walkIndexImportGraph(distDir, './styles/light-link.js');
    assert.equal(lightLink.has('./element/light-link-styles.js'), true);
    for (const forbidden of ['./element/link-styles.js', './element/inline-styles.js', './element/module-styles.js']) {
      assert.equal(lightLink.has(forbidden), false, `styles/light-link.js must not reach ${forbidden}`);
    }

    const shadowLink = walkIndexImportGraph(distDir, './styles/link.js');
    assert.equal(shadowLink.has('./element/link-styles.js'), true);
    for (const forbidden of ['./element/inline-styles.js', './element/module-styles.js']) {
      assert.equal(shadowLink.has(forbidden), false, `styles/link.js must not reach ${forbidden}`);
    }

    const inlineOnly = walkIndexImportGraph(distDir, './styles/style.js');
    assert.equal(inlineOnly.has('./element/inline-styles.js'), true);
    for (const forbidden of ['./element/link-styles.js', './element/module-styles.js']) {
      assert.equal(inlineOnly.has(forbidden), false, `styles/style.js must not reach ${forbidden}`);
    }

    const moduleOnly = walkIndexImportGraph(distDir, './styles/module.js');
    assert.equal(moduleOnly.has('./element/module-styles.js'), true);
    for (const forbidden of ['./element/link-styles.js', './element/inline-styles.js']) {
      assert.equal(moduleOnly.has(forbidden), false, `styles/module.js must not reach ${forbidden}`);
    }
  });

  test('dist/index.js has no static or dynamic path to any streaming coordinator module', () => {
    // This compiled test lives beside the emitted modules in `dist-test/`.
    const distDir = dirname(fileURLToPath(import.meta.url));

    const streamingModules = readdirSync(distDir)
      .filter(
        (name) =>
          name.startsWith('streaming') &&
          name.endsWith('.js') &&
          !name.endsWith('.test.js'),
      )
      .map((name) => `./${name}`);

    assert.ok(
      streamingModules.length > 1,
      'expected the emitted streaming modules to be discoverable in dist/',
    );
    for (const allowed of ALLOWED_STREAMING_MODULES) {
      assert.ok(
        streamingModules.includes(allowed),
        `${allowed} is allow-listed but was not emitted — update the allow-list`,
      );
    }

    const visited = walkIndexImportGraph(distDir);

    const leaked = streamingModules.filter(
      (name) => visited.has(name) && !ALLOWED_STREAMING_MODULES.has(name),
    );
    assert.deepEqual(
      leaked,
      [],
      `the default index entry must not reach any streaming coordinator module, but reached: ${leaked.join(', ')}`,
    );
    // Sanity: the walk actually traversed a non-trivial graph.
    assert.ok(visited.size > 3, 'import-graph walk should visit multiple modules');
  });

  test('the reachable default-entry graph contains no span attribute or registry token', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));
    const visited = walkIndexImportGraph(distDir);

    const leaks: string[] = [];
    for (const spec of visited) {
      let source: string;
      try {
        source = readFileSync(resolve(distDir, spec), 'utf8');
      } catch {
        continue;
      }
      for (const token of FORBIDDEN_ORDINARY_TOKENS) {
        if (source.includes(token)) leaks.push(`${spec}: ${token}`);
      }
    }

    assert.deepEqual(
      leaks,
      [],
      'the default index entry must ship no component-span attribute names or ' +
        `open-span registry code, but found: ${leaks.join(', ')}`,
    );
    // Sanity: the tokens are real — the opt-in streaming graph does carry them.
    const dom = readFileSync(resolve(distDir, 'streaming-dom.js'), 'utf8');
    assert.ok(
      dom.includes('data-ws-span') && dom.includes('data-ws-enclosing'),
      'expected the opt-in streaming graph to own the compiler span attributes',
    );
    const spans = readFileSync(resolve(distDir, 'streaming-spans.js'), 'utf8');
    assert.ok(
      spans.includes('registerEnclosingSpans'),
      'expected the opt-in streaming graph to own the open-span registry',
    );
  });

  test('dist/index.js has no static or dynamic path to the lazy-hydration coordinator', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));

    const lazyHydrationModules = readdirSync(distDir)
      .filter(
        (name) =>
          (name.startsWith('lazy-hydration') || name.startsWith('lazy-hydration')) &&
          name.endsWith('.js') &&
          !name.endsWith('.test.js'),
      )
      .map((name) => `./${name}`);

    assert.ok(
      lazyHydrationModules.length > 1,
      'expected the emitted lazy-hydration modules to be discoverable in dist/',
    );
    for (const allowed of ALLOWED_LAZY_HYDRATION_MODULES) {
      assert.ok(
        lazyHydrationModules.includes(allowed),
        `${allowed} is allow-listed but was not emitted — update the allow-list`,
      );
    }

    const visited = walkIndexImportGraph(distDir);

    const leaked = lazyHydrationModules.filter(
      (name) => visited.has(name) && !ALLOWED_LAZY_HYDRATION_MODULES.has(name),
    );
    assert.deepEqual(
      leaked,
      [],
      `the default index entry must not reach the lazy-hydration coordinator, but reached: ${leaked.join(', ')}`,
    );
  });

  test('default entries have zero static or dynamic path to any virtual/* module', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));
    const virtualDir = resolve(distDir, 'virtual');
    assert.ok(existsSync(virtualDir), 'expected emitted virtual/ subpath directory');
    const virtualModules = readdirSync(virtualDir)
      .filter((name) => name.endsWith('.js') && !name.endsWith('.test.js'))
      .map((name) => `./virtual/${name}`);
    assert.ok(virtualModules.length >= 4, 'expected fixed/measured/grid/rail virtual modules');

    for (const entry of ['./index.js', './runtime.js', './templates-entry.js']) {
      const visited = walkIndexImportGraph(distDir, entry);
      const leaked = virtualModules.filter((mod) => visited.has(mod));
      assert.deepEqual(
        leaked,
        [],
        `${entry} must not reach any virtual/* module, but reached: ${leaked.join(', ')}`,
      );
    }
  });

  test('virtual subpaths preserve strict 4-subpath layering without cross-imports', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));
    const fixedGraph = walkIndexImportGraph(distDir, './virtual/fixed.js');
    for (const excluded of ['./virtual/measured.js', './virtual/grid.js', './virtual/rail.js']) {
      assert.equal(fixedGraph.has(excluded), false, `virtual/fixed.js must not import ${excluded}`);
    }

    const measuredGraph = walkIndexImportGraph(distDir, './virtual/measured.js');
    assert.equal(measuredGraph.has('./virtual/fixed.js'), true);
    assert.equal(measuredGraph.has('./virtual/grid.js'), false);
    assert.equal(measuredGraph.has('./virtual/rail.js'), false);

    const gridGraph = walkIndexImportGraph(distDir, './virtual/grid.js');
    assert.equal(gridGraph.has('./virtual/fixed.js'), true);
    assert.equal(gridGraph.has('./virtual/measured.js'), false);
    assert.equal(gridGraph.has('./virtual/rail.js'), false);

    const railGraph = walkIndexImportGraph(distDir, './virtual/rail.js');
    assert.equal(railGraph.has('./virtual/fixed.js'), true);
    assert.equal(railGraph.has('./virtual/measured.js'), false);
    assert.equal(railGraph.has('./virtual/grid.js'), false);
  });

  test('dist/index.js has no static or dynamic path to the opt-in form.js subpath', () => {
    const distDir = dirname(fileURLToPath(import.meta.url));
    assert.ok(existsSync(resolve(distDir, 'form.js')), 'the opt-in form module must be emitted');

    const indexVisited = walkIndexImportGraph(distDir, './index.js');
    assert.equal(
      indexVisited.has('./form.js'),
      false,
      'the default index entry must not reach ./form.js',
    );

    const runtimeVisited = walkIndexImportGraph(distDir, './runtime.js');
    assert.equal(
      runtimeVisited.has('./form.js'),
      false,
      'the normal runtime entry must not reach ./form.js',
    );

    assert.ok(existsSync(resolve(distDir, 'stream-text.js')), 'the opt-in stream-text module must be emitted');
    assert.equal(indexVisited.has('./stream-text.js'), false, 'the default index entry must not reach ./stream-text.js');
    assert.equal(runtimeVisited.has('./stream-text.js'), false, 'the normal runtime entry must not reach ./stream-text.js');
  });

  test('exports startStreaming on ./streaming-runtime.js and removes legacy side-effect ./streaming.js', () => {
    const pkgPath = resolve(dirname(fileURLToPath(import.meta.url)), '..', 'package.json');
    const pkg = JSON.parse(readFileSync(pkgPath, 'utf8')) as {
      exports: Record<string, { import?: { default?: string; types?: string } }>;
    };
    assert.equal(
      Object.hasOwn(pkg.exports, './streaming.js'),
      false,
      'legacy side-effect ./streaming.js must not be exported so old bare imports fail loudly at build time',
    );
    assert.deepEqual(pkg.exports['./streaming-runtime.js'], {
      import: {
        types: './dist/streaming-runtime.d.ts',
        default: './dist/streaming-runtime.js',
      },
    });
  });
});
