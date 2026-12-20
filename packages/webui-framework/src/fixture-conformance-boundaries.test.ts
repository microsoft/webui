// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { readdirSync, readFileSync } from 'node:fs';
import { dirname, relative, resolve } from 'node:path';
import { describe, test } from 'node:test';
import { fileURLToPath } from 'node:url';

const packageRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const fixturesRoot = resolve(packageRoot, 'tests', 'fixtures');

/**
 * Explicit allowlist of Level-2 white-box runtime/bench fixture files that
 * intentionally exercise internal test hooks (not part of the Level-1 black-box
 * Outside Harness). Any new fixture file must import exclusively from public
 * `@microsoft/webui-framework` / `@microsoft/webui` package exports.
 */
const ALLOWED_PRIVATE_IMPORTS: Readonly<Record<string, readonly string[]>> = {
  'bench/element.ts': ['render-scheduler.js'],
  'binding-index/element.ts': ['element/types.js', 'template-types.js'],
  'client-runtime/client-runtime.spec.ts': ['render-scheduler.js'],
  'client-runtime/element.ts': ['element/style-catalog.js', 'element/types.js', 'template-types.js'],
  'component-link-sharing/element.ts': ['element/styles.js'],
  'lazy-hydration/element.ts': ['lazy-hydration-contract.js', 'lifecycle.js', 'streaming-mode.js'],
  'lazy-hydration/lazy-hydration.spec.ts': ['render-scheduler.js'],
  'memory-leak/element.ts': ['render-scheduler.js', 'template-registry.js'],
  'render-completion/element.ts': ['streaming-mode.js'],
  'streaming-bootstrap/streaming-bootstrap.spec.ts': ['streaming-protocol.js'],
  'stylesheet-preload/element.ts': ['element/link-styles.js'],
  'template-owner-document/element.ts': ['template-content.js'],
};

function collectTsFiles(dir: string): string[] {
  const results: string[] = [];
  const stack = [dir];
  while (stack.length > 0) {
    const current = stack.pop()!;
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      if (entry.name === 'dist' || entry.name === 'node_modules') continue;
      const fullPath = resolve(current, entry.name);
      if (entry.isDirectory()) {
        stack.push(fullPath);
      } else if (entry.isFile() && entry.name.endsWith('.ts')) {
        results.push(fullPath);
      }
    }
  }
  results.sort();
  return results;
}

describe('Fixture outside-harness import boundaries', () => {
  test('fixture files never use relative imports into src/ or dist/ outside the explicit L2 white-box allowlist', () => {
    const files = collectTsFiles(fixturesRoot);
    assert.ok(files.length > 100, `expected > 100 fixture TypeScript files, found ${files.length}`);

    const violations: string[] = [];
    const seenAllowed = new Map<string, Set<string>>();
    const importPattern = /(?:from|import)\s+['"]((?:\.\.\/)+(?:src|dist)\/([^'"]+))['"]/g;

    for (const file of files) {
      const rel = relative(fixturesRoot, file).replaceAll('\\', '/');
      const source = readFileSync(file, 'utf8');
      const allowed = ALLOWED_PRIVATE_IMPORTS[rel] ?? [];

      for (const match of source.matchAll(importPattern)) {
        const subPath = match[2];
        if (!allowed.includes(subPath)) {
          violations.push(`${rel}: disallowed internal import "${match[1]}" (use public @microsoft/* export)`);
        } else {
          let set = seenAllowed.get(rel);
          if (!set) {
            set = new Set();
            seenAllowed.set(rel, set);
          }
          set.add(subPath);
        }
      }
    }

    assert.deepEqual(
      violations,
      [],
      `Outside-harness fixture import violations:\n${violations.join('\n')}`,
    );

    // Ensure the allowlist shrinks cleanly when internal dependencies are removed.
    const staleEntries: string[] = [];
    for (const [rel, expected] of Object.entries(ALLOWED_PRIVATE_IMPORTS)) {
      const observed = seenAllowed.get(rel);
      for (const subPath of expected) {
        if (!observed?.has(subPath)) {
          staleEntries.push(`${rel} -> ${subPath}`);
        }
      }
    }
    assert.deepEqual(
      staleEntries,
      [],
      `Remove stale entries from ALLOWED_PRIVATE_IMPORTS:\n${staleEntries.join('\n')}`,
    );
  });

  test('webui-delivery E2E specs never import internal ../src/ or ../dist/ modules', () => {
    const deliveryTests = resolve(packageRoot, '..', 'webui-delivery', 'tests');
    const files = collectTsFiles(deliveryTests).filter(f => f.endsWith('.spec.ts'));
    assert.ok(files.length >= 6, 'expected webui-delivery Playwright specs');

    const violations: string[] = [];
    const importPattern = /(?:from|import)\s+['"]((?:\.\.\/)+(?:src|dist)\/[^'"]+)['"]/g;
    for (const file of files) {
      const rel = relative(deliveryTests, file).replaceAll('\\', '/');
      const source = readFileSync(file, 'utf8');
      for (const match of source.matchAll(importPattern)) {
        violations.push(`${rel}: disallowed internal import "${match[1]}"`);
      }
    }
    assert.deepEqual(violations, []);
  });

  test('Level-1 behavioral conformance specs never assert wire internals or private imports', () => {
    const manifestSource = readFileSync(
      resolve(packageRoot, 'tests', 'conformance-manifest.ts'),
      'utf8',
    );
    const l2Section = manifestSource.match(
      /LEVEL2_WIRE_AND_INTERNAL_SPECS[\s\S]*?=\s*\[([\s\S]*?)\];/,
    );
    assert.ok(l2Section, 'expected LEVEL2_WIRE_AND_INTERNAL_SPECS in tests/conformance-manifest.ts');
    const l2Set = new Set([...l2Section[1].matchAll(/'([^']+)'/g)].map(m => m[1]));

    const specFiles = collectTsFiles(fixturesRoot).filter(f => f.endsWith('.spec.ts'));
    const specRelSet = new Set(specFiles.map(f => relative(fixturesRoot, f).replaceAll('\\', '/')));

    // Every manifest L2 entry must exist on disk.
    const missing = [...l2Set].filter(entry => !specRelSet.has(entry));
    assert.deepEqual(missing, [], `Stale LEVEL2_WIRE_AND_INTERNAL_SPECS entries: ${missing.join(', ')}`);

    const wirePattern = /__webui|webui-data|data-webui-|data-ws-style|<!--\/?w[rcio0-9]|<!--\?marker|<!--\?start|<webui-hydrate/;
    const privateInternalPattern = /(?:\.|\[['"`]|['"`])\$(?:root|block|updateInstance|ready)\b/;
    const privImportPattern = /(?:from|import)\s+['"](?:\.\.\/)+(?:src|dist)\//;
    const violations: string[] = [];
    let l1Count = 0;

    for (const file of specFiles) {
      const rel = relative(fixturesRoot, file).replaceAll('\\', '/');
      if (l2Set.has(rel)) continue;
      l1Count += 1;
      const specText = readFileSync(file, 'utf8');
      if (wirePattern.test(specText)) {
        violations.push(`${rel}: Level-1 behavioral spec references internal wire/marker contract (classify in LEVEL2_WIRE_AND_INTERNAL_SPECS or remove wire assertion)`);
      }
      if (privateInternalPattern.test(specText)) {
        violations.push(`${rel}: Level-1 behavioral spec accesses private renderer internals ($root/$block/$updateInstance/$ready)`);
      }
      if (privImportPattern.test(specText)) {
        violations.push(`${rel}: Level-1 behavioral spec imports private ../src or ../dist module`);
      }
      // Sibling fixture TypeScript files must stay both private-import-free and wire-contract-free.
      const dir = dirname(file);
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (!entry.isFile() || !entry.name.endsWith('.ts') || entry.name.endsWith('.spec.ts')) continue;
        const siblingText = readFileSync(resolve(dir, entry.name), 'utf8');
        if (privImportPattern.test(siblingText)) {
          violations.push(`${rel}: sibling ${entry.name} imports private ../src or ../dist module`);
        }
        if (wirePattern.test(siblingText)) {
          violations.push(`${rel}: sibling ${entry.name} references internal wire/marker contract (classify in LEVEL2_WIRE_AND_INTERNAL_SPECS or remove wire usage)`);
        }
        if (privateInternalPattern.test(siblingText)) {
          violations.push(`${rel}: sibling ${entry.name} accesses private renderer internals ($root/$block/$updateInstance/$ready)`);
        }
      }
    }

    assert.ok(l1Count >= 35, `expected >= 35 pure Level-1 behavioral specs, found ${l1Count}`);
    assert.deepEqual(violations, [], `Level-1 black-box violations:\n${violations.join('\n')}`);
  });
});
