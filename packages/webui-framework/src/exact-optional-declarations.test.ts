// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const frameworkDir = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const requireFromPkg = createRequire(resolve(frameworkDir, 'package.json'));
const tscBin = resolve(dirname(requireFromPkg.resolve('typescript/package.json')), 'bin/tsc');

function collectDtsFiles(dir: string): string[] {
  const out: string[] = [];
  const stack: string[] = [dir];
  while (stack.length > 0) {
    const current = stack.pop()!;
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      const full = join(current, entry.name);
      if (entry.isDirectory()) stack.push(full);
      else if (entry.name.endsWith('.d.ts')) out.push(full);
    }
  }
  return out.sort();
}

function runTsc(args: string[], cwd: string): { status: number | null; output: string } {
  const res = spawnSync(process.execPath, [tscBin, ...args], { cwd, encoding: 'utf8' });
  assert.ifError(res.error);
  return {
    status: res.status,
    output: `${res.stdout ?? ''}${res.stderr ?? ''}`.trim(),
  };
}

test('published declarations type-check under exactOptionalPropertyTypes with skipLibCheck disabled', (t) => {
  const workDir = mkdtempSync(join(tmpdir(), 'webui-exact-optional-dts-'));
  t.after(() => rmSync(workDir, { recursive: true, force: true }));

  const pkgDir = join(workDir, 'node_modules', '@microsoft', 'webui-framework');
  const distDir = join(pkgDir, 'dist');
  mkdirSync(distDir, { recursive: true });
  copyFileSync(resolve(frameworkDir, 'package.json'), join(pkgDir, 'package.json'));

  // Emit the exact declarations published by `prepack` / `pnpm build`.
  const emit = runTsc(
    [
      '-p',
      resolve(frameworkDir, 'tsconfig.json'),
      '--declaration',
      '--emitDeclarationOnly',
      '--incremental',
      'false',
      '--outDir',
      distDir,
    ],
    frameworkDir,
  );
  assert.equal(emit.status, 0, `declaration emit failed:\n${emit.output}`);

  const dtsFiles = collectDtsFiles(distDir);
  assert.ok(dtsFiles.length > 0, 'expected emitted .d.ts files');

  const pkgJson = JSON.parse(readFileSync(resolve(frameworkDir, 'package.json'), 'utf8')) as {
    exports: Record<string, { import?: { types?: string } }>;
  };
  const exportLines: string[] = [];
  let idx = 0;
  for (const [subpath, target] of Object.entries(pkgJson.exports)) {
    if (!target?.import?.types) continue;
    const spec = subpath === '.'
      ? '@microsoft/webui-framework'
      : `@microsoft/webui-framework/${subpath.slice(2)}`;
    exportLines.push(`import * as entry_${idx} from '${spec}'; void entry_${idx};`);
    idx++;
  }
  assert.ok(idx > 0, 'expected typed package exports');

  const consumerSource = [
    "export { WebUIElement } from '@microsoft/webui-framework';",
    "import { WebUIElement } from '@microsoft/webui-framework';",
    "import { _r, type AotHost } from '@microsoft/webui-framework/aot-runtime.js';",
    ...exportLines,
    '',
    'class ConsumerElement extends WebUIElement {}',
    'declare const el: ConsumerElement;',
    'export const host: AotHost = el;',
    "export const resolved: unknown = _r(el, 'title');",
    '',
    '// Lazily populated host slots are absent until initialized and never assigned undefined;',
    '// `$x` restores `prevRelaxed` (`boolean | undefined`) at runtime.',
    'export function checkHostSemantics(h: AotHost): Record<string, unknown> {',
    '  h.$x = undefined;',
    "  if ('$ts' in h) {",
    '    const ts: Record<string, unknown> = h.$ts;',
    '    return ts;',
    '  }',
    '  return {};',
    '}',
    '',
    'export abstract class CustomAotHost extends HTMLElement implements AotHost {',
    '  $ts?: Record<string, unknown>;',
    '  $pr?: Set<string>;',
    '  $ds?: Record<string, unknown>;',
    '  $us?: boolean;',
    '  $mp?: number;',
    '  $x?: boolean | undefined;',
    '  abstract $a(key: string): boolean;',
    '  abstract $k(path: string | readonly string[]): boolean;',
    '  abstract $i(path: string | readonly string[]): boolean;',
    '  abstract $b(fn: () => void): void;',
    '}',
    '',
  ].join('\n');

  const consumerPath = join(workDir, 'consumer.ts');
  writeFileSync(consumerPath, consumerSource, 'utf8');

  const consumerTsconfig = {
    compilerOptions: {
      module: 'ESNext',
      moduleResolution: 'Bundler',
      target: 'ES2022',
      lib: ['ESNext', 'DOM'],
      types: [],
      strict: true,
      exactOptionalPropertyTypes: true,
      skipLibCheck: false,
      noEmit: true,
    },
    files: [consumerPath, ...dtsFiles],
  };
  const tsconfigPath = join(workDir, 'tsconfig.json');
  writeFileSync(tsconfigPath, JSON.stringify(consumerTsconfig, null, 2), 'utf8');

  const check = runTsc(['-p', tsconfigPath], workDir);
  assert.equal(
    check.status,
    0,
    `published declarations failed exactOptionalPropertyTypes check:\n${check.output}`,
  );
});
