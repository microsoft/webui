// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { ASSET_ROOTS, DEFERRED, UIS, VARIANTS, benchConfig, regionsOf, uiEntries, writeApp, writeMain } from './app.mjs';
import { duplication, parallelImportPlans, staticClosure } from './build.mjs';
import { compare, stats, verdict } from './stats.mjs';

test('stats ignores non-finite values and computes upper-median, p90, and bounds', () => {
  assert.equal(stats([]), undefined);
  assert.equal(stats([Number.NaN, Number.POSITIVE_INFINITY]), undefined);

  assert.deepEqual(stats([42]), { n: 1, median: 42, p90: 42, min: 42, max: 42 });
  assert.deepEqual(
    stats([30, Number.NaN, 10, 40, 20, Number.NEGATIVE_INFINITY]),
    { n: 4, median: 20, p90: 40, min: 10, max: 40 },
  );
  assert.deepEqual(
    stats([9, 1, 5, 3, 7, 10, 2, 8, 4, 6]),
    { n: 10, median: 5, p90: 9, min: 1, max: 10 },
  );
});

test('compare and verdict produce deterministic bootstrap intervals and classify shifts', () => {
  assert.equal(compare([], [1, 2, 3]), undefined);
  assert.equal(compare([Number.NaN], [1, 2]), undefined);
  assert.equal(verdict(undefined), 'no data');

  const fast = [10, 11, 12, 10, 11, 12, 11, 10, 12, 11];
  const slow = [30, 31, 32, 30, 31, 32, 31, 30, 32, 31];
  const first = compare(fast, slow, 400);
  const second = compare(fast, slow, 400);
  assert.deepEqual(first, second);
  assert.equal(first.diff, -20);
  assert.equal(verdict(first), 'lower');

  const reversed = compare(slow, fast, 400);
  assert.equal(reversed.diff, 20);
  assert.equal(verdict(reversed), 'higher');

  const noisyA = [10, 20, 30, 40, 50];
  const noisyB = [12, 18, 30, 42, 48];
  assert.equal(verdict(compare(noisyA, noisyB, 400)), 'within noise');
});

test('staticClosure traverses cyclic static imports while skipping dynamic and external edges', () => {
  const outputs = {
    'entry.js': {
      imports: [
        { path: 'a.js', kind: 'import-statement' },
        { path: 'lazy.js', kind: 'dynamic-import' },
        { path: 'external-pkg', kind: 'import-statement', external: true },
      ],
    },
    'a.js': {
      imports: [{ path: 'b.js', kind: 'import-statement' }],
    },
    'b.js': {
      imports: [{ path: 'a.js', kind: 'import-statement' }],
    },
    'lazy.js': { imports: [] },
  };
  assert.deepEqual(staticClosure(outputs, 'entry.js').sort(), ['a.js', 'b.js', 'entry.js']);
});

test('parallelImportPlans rejects invalid targets, out-of-closure dependencies, and uncovered transitive imports', () => {
  assert.throws(
    () => parallelImportPlans({
      'entry.js': {
        imports: [{ path: 'dialog.js', kind: 'dynamic-import' }],
        parallelDynamicImports: { 'other.js': [] },
      },
      'dialog.js': { imports: [] },
    }, 'test'),
    /must name a dynamic target/,
  );

  assert.throws(
    () => parallelImportPlans({
      'entry.js': {
        imports: [
          { path: 'dialog.js', kind: 'dynamic-import' },
          { path: 'unrelated.js', kind: 'dynamic-import' },
        ],
        parallelDynamicImports: { 'dialog.js': ['unrelated.js'] },
      },
      'dialog.js': { imports: [] },
      'unrelated.js': { imports: [] },
    }, 'test'),
    /must belong to dialog\.js's static closure/,
  );

  assert.throws(
    () => parallelImportPlans({
      'entry.js': {
        imports: [{ path: 'dialog.js', kind: 'dynamic-import' }],
        parallelDynamicImports: {},
      },
      'dialog.js': {
        imports: [{ path: 'shared.js', kind: 'import-statement' }],
      },
      'shared.js': { imports: [] },
    }, 'test'),
    /must request shared\.js/,
  );
});

test('duplication reports zero for disjoint packs and measures repeated shared templates', () => {
  const makePack = (region, templates, resources = {}) => {
    const json = { templates, componentStyles: { resources } };
    return { region, json, content: JSON.stringify(json) };
  };

  const disjoint = duplication([
    makePack('r1', { r1: { h: '<div>one</div>' }, c1: { h: '<span>a</span>' } }),
    makePack('r2', { r2: { h: '<div>two</div>' }, c2: { h: '<span>b</span>' } }),
  ]);
  assert.deepEqual(disjoint, { templates: [], raw: 0, brotli: 0 });

  const sharedHtml = '<div class="swatch-grid">' + '<button>color</button>'.repeat(20) + '</div>';
  const sharedCss = '.swatch-grid { display: grid; gap: 8px; }'.repeat(5);
  const repeated = duplication([
    makePack('r1', { r1: { h: '<d1></d1>' }, 'portal-swatch-grid': { h: sharedHtml } }, { 'portal-swatch-grid': sharedCss }),
    makePack('r2', { r2: { h: '<d2></d2>' }, 'portal-swatch-grid': { h: sharedHtml } }, { 'portal-swatch-grid': sharedCss }),
  ]);
  assert.deepEqual(repeated.templates, ['portal-swatch-grid']);
  assert.ok(repeated.raw > sharedHtml.length, `expected raw duplication > template length, got ${repeated.raw}`);
  assert.ok(repeated.brotli > 0, `expected positive brotli duplication, got ${repeated.brotli}`);
});

test('writeApp, writeMain, benchConfig, regionsOf, and uiEntries produce consistent variant outputs', t => {
  const scratch = mkdtempSync(join(tmpdir(), 'portal-app-test-'));
  t.after(() => rmSync(scratch, { recursive: true, force: true }));

  assert.equal(ASSET_ROOTS.length, 4);

  for (const variant of VARIANTS) {
    const dir = join(scratch, variant);
    const triggers = variant === 'lazy' ? { launcher: 'eager', signin: 'idle' } : undefined;
    writeApp(dir, variant, triggers);

    assert.ok(existsSync(join(dir, 'index.html')));
    assert.ok(existsSync(join(dir, 'portal-app.html')));
    assert.ok(existsSync(join(dir, 'portal-telemetry.ts')));

    const launcherTemplate = readFileSync(join(dir, 'portal-app-launcher.html'), 'utf8');
    const settingsTemplate = readFileSync(join(dir, 'portal-settings.html'), 'utf8');
    if (variant === 'lazy') {
      assert.match(launcherTemplate, /<if condition="launcherOpen" lazy="eager">/);
      assert.match(settingsTemplate, /<if condition="settingsOpen" lazy="intent">/);
    } else {
      assert.doesNotMatch(launcherTemplate, /\blazy=/);
    }

    for (const root of ASSET_ROOTS) {
      assert.equal(existsSync(join(dir, `${root}.asset.ts`)), variant === 'assets');
    }

    const regions = variant === 'lazy'
      ? regionsOf(Object.entries(UIS).map(([id, ui], index) => ({
          region: `r${index}`,
          content: JSON.stringify({
            templates: {
              [`r${index}`]: { h: ui.component ? `<${ui.component}></${ui.component}>` : `<div data-ui="${id}"></div>` },
            },
          }),
        })))
      : {};
    if (variant === 'lazy') assert.equal(Object.keys(regions).length, Object.keys(UIS).length);

    const config = benchConfig(variant, regions);
    assert.equal(config.variant, variant);
    assert.equal(Object.keys(config.uis).length, Object.keys(UIS).length);
    assert.equal(config.uis.toast.trigger, undefined);
    assert.equal(config.uis.settings.preload, variant === 'assets' ? 'preloadSettings' : undefined);
    assert.equal(config.uis.settings.region, variant === 'lazy' ? regions.settings : undefined);

    writeMain(dir, variant, config);
    const main = readFileSync(join(dir, 'main.ts'), 'utf8');
    assert.ok(main.includes("import { registerAotClient } from './.webui/aot/entry.client.mjs';"));
    for (const tag of DEFERRED) {
      assert.equal(main.includes(`import './${tag}.js';`), variant === 'eager');
    }
  }

  assert.deepEqual(uiEntries('settings', 'eager'), []);
  assert.deepEqual(uiEntries('launcher', 'lazy'), []);
  assert.deepEqual(uiEntries('settings', 'assets'), ['portal-settings-panel.asset.ts']);
  assert.deepEqual(uiEntries('settings', 'lazy'), ['portal-settings-panel.ts', 'portal-swatch-grid.ts']);
});
