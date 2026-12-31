// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { compileLocale, createRuntimeDefines, prepareBuild } from '@microsoft/webui/build.js';
import { runWebUIClientBuild } from '../../build-client.mjs';

const LOCALES = ['en', 'es'];

function scopeDigestHex(id) {
  if (typeof id !== 'string' || !id.startsWith('sha256:')) {
    throw new Error(`Invalid client scope id "${id}": expected "sha256:<64-lowercase-hex>".`);
  }
  const hex = id.slice('sha256:'.length);
  if (!/^[0-9a-f]{64}$/.test(hex)) {
    throw new Error(`Invalid client scope id "${id}": expected 64 lowercase hex digits after "sha256:".`);
  }
  return hex;
}

function writeAtomic(targetPath, content) {
  const staged = `${targetPath}.${process.pid}.tmp`;
  writeFileSync(staged, content);
  renameSync(staged, targetPath);
}

// Use WebUI's regular automatic source projection (no external --projection-manifest)
// so `webui serve` locally, in watch mode, and in Docker computes the exact same build_id.
const prepared = prepareBuild({
  appDir: 'src',
  modulesOut: '.webui',
  plugin: 'webui',
  theme: '@microsoft/webui-examples-theme',
  minify: true,
});
prepared.writeModules();

await runWebUIClientBuild({
  outDir: 'dist',
  defines: createRuntimeDefines(prepared),
});

const result = prepared.finish();
if (!result.i18nManifest) {
  throw new Error('Expected WebUI build to emit i18nManifest for localized templates.');
}

const outDir = path.resolve('dist');
mkdirSync(outDir, { recursive: true });
for (let i = 0; i < result.cssFiles.length; i += 2) {
  writeFileSync(path.join(outDir, result.cssFiles[i]), result.cssFiles[i + 1]);
}
for (const pack of result.lazyPackFiles ?? []) {
  const file = path.join(outDir, pack.path);
  mkdirSync(path.dirname(file), { recursive: true });
  if (!existsSync(file) || readFileSync(file, 'utf8') !== pack.content) {
    writeFileSync(file, pack.content);
  }
}
for (const warning of result.warnings) console.warn(warning);
writeAtomic(path.join(outDir, 'protocol.bin'), result.protocol);

const baseState = JSON.parse(readFileSync(path.resolve('data/state.json'), 'utf8'));
const clientI18nRoot = path.join(outDir, 'i18n');
// Keep generated server packs and default-state outside both dist/ and --modules-out (.webui/).
const serverI18nRoot = path.resolve('.i18n-server');
mkdirSync(clientI18nRoot, { recursive: true });
mkdirSync(serverI18nRoot, { recursive: true });

const compiledByLocale = {};
const releaseHash = createHash('sha256');
for (const locale of LOCALES) {
  const catalog = JSON.parse(readFileSync(path.resolve(`locales/${locale}.json`), 'utf8'));
  const compiled = compileLocale(result.i18nManifest, locale, catalog);
  compiledByLocale[locale] = compiled;
  releaseHash.update(`${locale}\0${JSON.stringify(compiled)}\0`);
}
const release = releaseHash.digest('hex').slice(0, 16);

// Retain prior release directories on rebuild so open tabs can still demand-load lazy scopes.
const serverPacks = {};
for (const locale of LOCALES) {
  const compiled = compiledByLocale[locale];
  serverPacks[locale] = compiled.server;

  const localeClientDir = path.join(clientI18nRoot, release, locale);
  mkdirSync(localeClientDir, { recursive: true });
  for (const [scopeId, pack] of Object.entries(compiled.client)) {
    const hex = scopeDigestHex(scopeId);
    writeAtomic(
      path.join(localeClientDir, `${hex}.json`),
      JSON.stringify(pack),
    );
  }
}

// Write one atomic release bundle so the API never observes mixed stale packs across locales.
writeAtomic(
  path.join(serverI18nRoot, 'release.json'),
  JSON.stringify({ release, packs: serverPacks }),
);

const defaultState = {
  ...baseState,
  language: 'en',
  i18nRelease: release,
  $webui: { i18n: serverPacks.en },
};
writeAtomic(
  path.join(serverI18nRoot, 'default-state.json'),
  JSON.stringify(defaultState),
);
