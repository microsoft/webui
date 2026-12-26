// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  brotliCompressSync,
  constants,
  gzipSync,
} from 'node:zlib';

// AOT compiled client JS baseline: eliminates the interpreted template runtime
// from startup (-20% raw startup) while compiling each lazy component into a
// standalone zero-eval ES module (`aot/components/<tag>.client.mjs`).
const BASELINE = {
  startupRaw: 71_331,
  startupGzip: 26_712,
  startupBrotli: 24_061,
  totalRaw: 76_149,
  totalGzip: 29_409,
  totalBrotli: 26_363,
  coldRaw: 2_544,
  coldGzip: 1_211,
  coldBrotli: 1_045,
  startupRequests: 3,
  coldRequests: 2,
};

const BUDGETS = {
  startupRaw: 79_500,
  startupGzip: 30_000,
  startupBrotli: 27_000,
  totalRaw: 84_500,
  totalGzip: 32_700,
  totalBrotli: 29_300,
  coldRaw: Math.ceil(BASELINE.coldRaw * 1.1),
  coldGzip: Math.ceil(BASELINE.coldGzip * 1.1),
  coldBrotli: Math.ceil(BASELINE.coldBrotli * 1.1),
  startupRequests: 3,
  coldRequests: BASELINE.coldRequests,
};

const metafile = JSON.parse(readFileSync('dist/client-metafile.json', 'utf8'));
const workspaceRoot = fileURLToPath(new URL('../../../../', import.meta.url));
if (Object.values(metafile.outputs).some(output => Object.keys(output.inputs).some(
  input => /\/hydration-mismatch\.[jt]s$/.test(input.replaceAll('\\', '/')),
))) {
  throw new Error('Production builds must set __WEBUI_DEV__=false to exclude hydration diagnostics.');
}
const outputs = metafile.outputs;
const entry = findOutput('src/index.ts');
const lazy = findOutput('.webui/aot/components/lazy-panel.client.mjs');
const startup = staticClosure(entry);
const cold = staticClosure(lazy);
for (const output of startup) cold.delete(output);

const allJavaScript = new Set(
  Object.keys(outputs).filter(path => path.endsWith('.js')),
);
const measurements = {
  ...sizes('startup', startup),
  ...sizes('total', allJavaScript),
  ...sizes('cold', cold),
  startupRequests: startup.size,
  coldRequests: cold.size,
};

let failed = false;
console.log('| Metric | Main | Current | Delta | Budget |');
console.log('|---|---:|---:|---:|---:|');
for (const key of Object.keys(BUDGETS)) {
  const baseline = BASELINE[key];
  const current = measurements[key];
  const delta = ((current - baseline) / baseline) * 100;
  const budget = BUDGETS[key];
  if (current > budget) failed = true;
  console.log(
    `| ${key} | ${baseline} | ${current} | ${delta >= 0 ? '+' : ''}${delta.toFixed(1)}% | <= ${budget} |`,
  );
}

if (failed) {
  throw new Error('Component asset production bundle exceeded its performance budget.');
}

function findOutput(entryPoint) {
  const match = Object.entries(outputs)
    .find(([, output]) => output.entryPoint &&
      resolve(workspaceRoot, output.entryPoint) === resolve(entryPoint));
  if (!match) throw new Error(`Missing bundle output for ${entryPoint}.`);
  return match[0];
}

function staticClosure(entryPoint) {
  const closure = new Set();
  const pending = [entryPoint];
  while (pending.length > 0) {
    const path = pending.pop();
    if (closure.has(path)) continue;
    closure.add(path);
    const output = outputs[path];
    if (!output) throw new Error(`Missing bundle output ${path}.`);
    for (const imported of output.imports ?? []) {
      if (imported.kind === 'import-statement' && !imported.external) {
        pending.push(imported.path);
      }
    }
  }
  return closure;
}

function sizes(prefix, paths) {
  let raw = 0;
  let gzip = 0;
  let brotli = 0;
  for (const path of paths) {
    const bytes = readFileSync(resolve(workspaceRoot, path));
    raw += bytes.length;
    gzip += gzipSync(bytes, { level: 9 }).length;
    brotli += brotliCompressSync(bytes, {
      params: { [constants.BROTLI_PARAM_QUALITY]: 11 },
    }).length;
  }
  return {
    [`${prefix}Raw`]: raw,
    [`${prefix}Gzip`]: gzip,
    [`${prefix}Brotli`]: brotli,
  };
}
