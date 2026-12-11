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

// Release production build of main 6ceba632 merged with the lazy-region
// redesign: shared Link sheets and per-request asset-base resolution in
// styles.js.
const BASELINE = {
  startupRaw: 89_976,
  startupGzip: 28_811,
  startupBrotli: 25_260,
  totalRaw: 92_203,
  totalGzip: 29_979,
  totalBrotli: 26_223,
  coldRaw: 1_388,
  coldGzip: 737,
  coldBrotli: 609,
  startupRequests: 2,
  coldRequests: 2,
};

const BUDGETS = {
  // Include the one-time condition-plan validator, partial-bootstrap guards,
  // `$hydratedFromSSR` tracking (#736), SSR inline CSS deduplication (#737),
  // and nested `<for>` live-range bounds, LIS keyed reconciliation, progressive
  // `moveBefore()` / `connectedMoveCallback()`, and Safari focus fallback.
  startupRaw: 94_500,
  startupGzip: 31_050,
  startupBrotli: 27_700,
  totalRaw: 96_650,
  totalGzip: 32_200,
  totalBrotli: 28_650,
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
const lazy = findOutput('.webui/lazy-panel.webui.js');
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
