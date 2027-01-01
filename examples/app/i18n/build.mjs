// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, watch, writeFileSync } from 'node:fs';
import path from 'node:path';
import { build, compileLocale, createRuntimeDefines } from '@microsoft/webui/build.js';
import { runWebUIClientBuild } from '../../build-client.mjs';

const LOCALES = ['en', 'es'];
const watching = process.argv.includes('--watch');
const modulesOut = '.webui';
const outDir = path.resolve('dist');
const clientI18nRoot = path.join(outDir, 'i18n');
const serverI18nRoot = path.resolve('.i18n-server');
const releaseFile = path.join(serverI18nRoot, 'release.json');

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

function writeIfChanged(file, content) {
  if (existsSync(file) && readFileSync(file, 'utf8') === content) return;
  mkdirSync(path.dirname(file), { recursive: true });
  writeAtomic(file, content);
}

function prepareRelease() {
  // Source projection lets us keep the entire build in memory while linking both catalogs.
  const result = build({
    appDir: 'src',
    modulesOut,
    plugin: 'webui',
    theme: '@microsoft/webui-examples-theme',
    minify: true,
  });
  const defines = watching ? createRuntimeDefines({ development: true }) : createRuntimeDefines(result);
  if (!result.i18nManifest) {
    throw new Error('Expected WebUI build to emit i18nManifest for localized templates.');
  }
  const { jsClientFiles, jsClientEntry, lazyScriptsModule } = result;
  if (!jsClientFiles?.[jsClientEntry]) {
    throw new Error('Expected WebUI build to emit an AOT client entry.');
  }
  const baseState = JSON.parse(readFileSync('data/state.json', 'utf8'));
  const compiledByLocale = {};
  const releaseHash = createHash('sha256');
  for (const locale of LOCALES) {
    const catalog = JSON.parse(readFileSync(`locales/${locale}.json`, 'utf8'));
    const compiled = compileLocale(result.i18nManifest, locale, catalog);
    compiledByLocale[locale] = compiled;
    releaseHash.update(`${locale}\0${JSON.stringify(compiled)}\0`);
  }
  const release = releaseHash.digest('hex').slice(0, 16);

  mkdirSync(outDir, { recursive: true });
  for (let i = 0; i < result.cssFiles.length; i += 2) {
    writeFileSync(path.join(outDir, result.cssFiles[i]), result.cssFiles[i + 1]);
  }
  for (const pack of result.lazyPackFiles ?? []) {
    writeIfChanged(path.join(outDir, pack.path), pack.content);
  }
  for (const warning of result.warnings) console.warn(warning);
  writeAtomic(path.join(outDir, 'protocol.bin'), result.protocol);

  // Keep old URLs available to tabs that have not opened the lazy region yet.
  for (const locale of LOCALES) {
    const localeClientDir = path.join(clientI18nRoot, release, locale);
    mkdirSync(localeClientDir, { recursive: true });
    for (const [scopeId, pack] of Object.entries(compiledByLocale[locale].client)) {
      writeAtomic(path.join(localeClientDir, `${scopeDigestHex(scopeId)}.json`), JSON.stringify(pack));
    }
  }

  // The API reads only the atomic release selector, never the message tables.
  const packIds = {};
  for (const locale of LOCALES) {
    const dir = path.join(serverI18nRoot, locale);
    mkdirSync(dir, { recursive: true });
    const json = JSON.stringify(compiledByLocale[locale].server);
    packIds[locale] = `sha256:${createHash('sha256').update(json).digest('hex')}`;
    writeAtomic(path.join(dir, 'server.json'), json);
  }
  const defaultState = { ...baseState, language: 'en', i18nRelease: release };
  writeAtomic(path.join(serverI18nRoot, 'default-state.json'), JSON.stringify(defaultState));

  // esbuild watches these files. Publish dependencies before the entry and only
  // once every scope referenced by the new code has a pack in both languages.
  if (lazyScriptsModule) {
    for (const file of [...lazyScriptsModule.sidecars, lazyScriptsModule.declaration, lazyScriptsModule]) {
      writeIfChanged(path.join(modulesOut, file.fileName), file.content);
    }
  }
  for (const [name, content] of Object.entries(jsClientFiles)) {
    if (name !== jsClientEntry) writeIfChanged(path.join(modulesOut, name), content);
  }
  writeIfChanged(path.join(modulesOut, jsClientEntry), jsClientFiles[jsClientEntry]);
  writeAtomic(releaseFile, JSON.stringify({ release, packIds }));
  return defines;
}

// xtask dev starts the CLI once esbuild has published its first projection manifest.
await runWebUIClientBuild({ outDir, defines: prepareRelease() });
if (watching) {
  let timer;
  function refresh() {
    clearTimeout(timer);
    timer = setTimeout(() => {
      try {
        prepareRelease();
      } catch (error) {
        // Keep the last published selector. The CLI still checks each pack's digest.
        console.error('Cannot rebuild the i18n release:', error);
      }
    }, 50);
  }
  watch('src', { recursive: true }, refresh);
  watch('locales', refresh);
  watch('data', refresh);
}
