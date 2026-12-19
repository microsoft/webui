// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

test('Commerce Docker context includes only the CLI reference pages from docs', t => {
  const root = mkdtempSync(path.join(tmpdir(), 'commerce-docs-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const context = path.join(root, 'context');
  const output = path.join(root, 'output');
  const pages = ['docs/ai.md', 'docs/build/integrations/node.md'];
  const excluded = [
    'docs/package.json', 'docs/start/tutorials.test.ts', 'docs/.webui-press/public/page.md',
    'docs/dist/page.md', 'docs/dist-test/page.md', 'docs/node_modules/pkg/README.md',
    'docs/.draft.md', 'docs/start/test-results/report.md',
  ];
  for (const file of [...pages, ...excluded]) {
    const target = path.join(context, file);
    mkdirSync(path.dirname(target), { recursive: true });
    writeFileSync(target, file);
  }
  copyFileSync(new URL('../../../.dockerignore', import.meta.url), path.join(context, '.dockerignore'));

  execFileSync('docker', ['build', '-f', '-', '--output', `type=local,dest=${output}`, context], {
    input: 'FROM scratch\nCOPY . /\n',
  });
  for (const file of pages) assert.ok(existsSync(path.join(output, file)), `Missing ${file}`);
  for (const file of excluded) assert.ok(!existsSync(path.join(output, file)), `Unexpected ${file}`);
});
