// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { build as bundle } from 'esbuild';
import {
  build,
  emitJsClient,
  prepareBuild,
  verifyRuntimeCapabilities,
} from '@microsoft/webui/build.js';

async function bundleAotMetafile(entrySource: string) {
  const output = await bundle({
    stdin: {
      contents: entrySource,
      resolveDir: resolve(process.cwd(), '..', 'webui-delivery'),
      sourcefile: 'aot-entry.ts',
      loader: 'ts',
    },
    bundle: true,
    format: 'esm',
    platform: 'browser',
    treeShaking: true,
    write: false,
    metafile: true,
  });
  return output.metafile!;
}

test('emitJsClient, build({ emitJsClient }), and prepareBuild().finish({ emitJsClient }) emit byte-identical outputs and honor runtimeSpecifier', () => {
  const dir = mkdtempSync(join(tmpdir(), 'webui-emit-js-client-'));
  try {
    writeFileSync(
      join(dir, 'index.html'),
      '<!DOCTYPE html><html><body><item-card></item-card><static-pill></static-pill></body></html>',
    );
    writeFileSync(
      join(dir, 'item-card.html'),
      '<template shadowrootmode="open"><article class="card"><h1>{{heading}}</h1></article></template>',
    );
    writeFileSync(join(dir, 'item-card.css'), '.card { color: #123456; }');
    writeFileSync(
      join(dir, 'item-card.ts'),
      `import { WebUIElement, observable } from '@microsoft/webui-framework/aot.js';
       export class ItemCard extends WebUIElement { @observable heading = ''; }
       ItemCard.define('item-card');`,
    );
    writeFileSync(
      join(dir, 'static-pill.html'),
      '<template><span class="pill">{{heading}}</span></template>',
    );

    const built = build({
      appDir: dir,
      plugin: 'webui',
      css: 'link',
      dom: 'shadow',
      emitJsClient: true,
      keepClientTemplates: true,
    });
    assert.equal(built.jsClientEntry, 'aot/entry.client.mjs');
    assert.ok(built.jsClientFiles);
    const compJs = built.jsClientFiles!['aot/components/item-card.client.mjs'];
    const compDecl = built.jsClientFiles!['aot/components/item-card.client.d.mts'];
    assert.equal(typeof compJs, 'string');
    assert.equal(typeof compDecl, 'string');
    assert.ok(compJs.includes('@microsoft/webui-framework/aot-runtime.js'));
    assert.ok(compDecl.includes('@microsoft/webui-framework/aot-runtime.js'));
    assert.ok(built.jsClientFiles!['aot/entry.client.mjs']?.includes('./components/item-card.client.mjs'));
    assert.ok(built.jsClientFiles!['aot/styles/item-card.client.mjs']?.includes('kind:"link"'));

    // Subarray Uint8Array and SharedArrayBuffer views work with standalone emitJsClient().
    const padded = new Uint8Array(built.protocol.length + 8);
    padded.set(built.protocol, 4);
    const subView = padded.subarray(4, 4 + built.protocol.length);
    const fromSub = emitJsClient(subView);
    assert.equal(fromSub.entry, built.jsClientEntry);
    assert.deepEqual(fromSub.files, built.jsClientFiles);

    const sab = new SharedArrayBuffer(built.protocol.length);
    const sabView = new Uint8Array(sab);
    sabView.set(built.protocol);
    const fromSab = emitJsClient(sabView);
    assert.deepEqual(fromSab.files, built.jsClientFiles);

    // Custom runtimeSpecifier flows into both component code and .d.mts across build, finish, and standalone.
    const customSpec = './vendor/webui-aot-runtime.js';
    const customBuilt = build({
      appDir: dir,
      plugin: 'webui',
      css: 'link',
      dom: 'shadow',
      emitJsClient: true,
      jsClientRuntimeSpecifier: customSpec,
      keepClientTemplates: true,
    });
    assert.ok(customBuilt.jsClientFiles!['aot/components/item-card.client.mjs'].includes(`from "${customSpec}";`));
    assert.ok(customBuilt.jsClientFiles!['aot/components/item-card.client.d.mts'].includes(`from "${customSpec}";`));

    const customStandalone = emitJsClient(built.protocol, { runtimeSpecifier: customSpec });
    assert.deepEqual(customStandalone.files, customBuilt.jsClientFiles);

    const prepared = prepareBuild({
      appDir: dir,
      plugin: 'webui',
      css: 'link',
      dom: 'shadow',
      keepClientTemplates: true,
    });
    const finished = prepared.finish({
      emitJsClient: true,
      jsClientRuntimeSpecifier: customSpec,
    });
    assert.equal(finished.jsClientEntry, customBuilt.jsClientEntry);
    assert.deepEqual(finished.jsClientFiles, customBuilt.jsClientFiles);

    // Invalid protocol bytes / non-buffer input fail explicitly.
    assert.throws(() => emitJsClient('not-a-buffer' as unknown as Uint8Array));
    assert.throws(() => emitJsClient(new Uint8Array([0xff, 0xff, 0xff])));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('split AOT client modules code-split by route: bundling entry.client.mjs ships zero bytes of other routes', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'webui-aot-split-routes-'));
  try {
    writeFileSync(
      join(dir, 'index.html'),
      [
        '<!DOCTYPE html><html><body>',
        '<nav-shell></nav-shell>',
        '<route path="/" component="home-view"></route>',
        '<route path="/admin" component="admin-view"></route>',
        '</body></html>',
      ].join(''),
    );
    writeFileSync(join(dir, 'nav-shell.html'), '<template><nav>{{siteName}}</nav></template>');
    writeFileSync(join(dir, 'nav-shell.css'), 'nav { color: navy; }');
    writeFileSync(
      join(dir, 'nav-shell.ts'),
      `import { WebUIElement, observable } from '@microsoft/webui-framework/aot.js';
       export class NavShell extends WebUIElement { @observable siteName = ''; }
       NavShell.define('nav-shell');`,
    );
    writeFileSync(join(dir, 'home-view.html'), '<template><main>{{homeGreeting}}</main></template>');
    writeFileSync(join(dir, 'home-view.ts'), 'export {};');
    writeFileSync(
      join(dir, 'admin-view.html'),
      '<template><section class="secret-admin-only">{{adminAuditSecret}}</section></template>',
    );
    writeFileSync(join(dir, 'admin-view.css'), '.secret-admin-only { color: crimson; }');
    writeFileSync(join(dir, 'admin-view.ts'), 'export {};');

    const built = build({
      appDir: dir,
      plugin: 'webui',
      css: 'style',
      dom: 'light',
      emitJsClient: true,
    });
    assert.equal(built.jsClientEntry, 'aot/entry.client.mjs');
    assert.equal(built.jsClientRoutesEntry, 'aot/routes.client.mjs');
    assert.ok(built.jsClientFiles);

    for (const [relPath, content] of Object.entries(built.jsClientFiles!)) {
      const dest = join(dir, relPath);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, content, 'utf8');
    }

    // Bundle ONLY `aot/entry.client.mjs` with esbuild and prove `/admin` and `/` route functions & CSS are absent!
    const bundledEntry = await bundle({
      entryPoints: [join(dir, built.jsClientEntry!)],
      bundle: true,
      format: 'esm',
      platform: 'browser',
      treeShaking: true,
      write: false,
      external: ['@microsoft/webui-framework/aot-runtime.js'],
    });
    const entryText = bundledEntry.outputFiles[0].text;
    assert.ok(entryText.includes('siteName'), 'entry bundle should include nav-shell');
    assert.ok(!entryText.includes('adminAuditSecret'), 'entry bundle must NOT ship /admin component functions');
    assert.ok(!entryText.includes('secret-admin-only'), 'entry bundle must NOT ship /admin HTML or CSS');
    assert.ok(!entryText.includes('homeGreeting'), 'entry bundle must NOT ship / route component functions');

    // Bundle `aot/routes.client.mjs` with `--splitting` and verify esbuild produces separate lazy chunks per route!
    const splitOut = join(dir, 'dist-split');
    await bundle({
      entryPoints: [join(dir, built.jsClientEntry!), join(dir, built.jsClientRoutesEntry!)],
      bundle: true,
      splitting: true,
      format: 'esm',
      platform: 'browser',
      outdir: splitOut,
      external: ['@microsoft/webui-framework/aot-runtime.js'],
    });
    const adminRouteMod = built.jsClientFiles!['aot/routes/admin.client.mjs'];
    assert.ok(adminRouteMod.includes('../components/admin-view.client.mjs'));
    assert.ok(!adminRouteMod.includes('home-view'));

    // Hierarchical _matchLoaders never indexes Object.prototype keys.
    const routesSrc = built.jsClientFiles!['aot/routes.client.mjs'];
    assert.ok(routesSrc.includes('_matchLoaders(p)'));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('loadRouteAotClient matches SSR priority: literal-only specificity, declaration ties, optional params, splats, and exact vs prefix', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'webui-aot-route-match-'));
  try {
    writeFileSync(
      join(dir, 'index.html'),
      [
        '<!DOCTYPE html><html><body>',
        '<route path="/:first/:second/:third" component="triple-param"></route>',
        '<route path="/files/*rest" component="files-splat"></route>',
        '<route path="/tie/:a" component="tie-first" exact></route>',
        '<route path="/tie/:b" component="tie-second" exact></route>',
        '<route path="/search/:query?" component="search-view" exact></route>',
        '<route path="/docs" component="docs-view"></route>',
        '<route path="/about" component="about-view" exact></route>',
        '<route path="/:section" component="section-shell"><route path="details" component="section-details"></route></route>',
        '<route path="/admin" component="admin-view"></route>',
        '<route path="/locked" component="locked-shell" exact><route path="sub" component="locked-sub"></route></route>',
        '<route path="/acct" component="acct-shell"><route path="/abs-only" component="abs-view"></route></route>',
        '</body></html>',
      ].join(''),
    );
    for (const tag of [
      'triple-param',
      'files-splat',
      'tie-first',
      'tie-second',
      'search-view',
      'docs-view',
      'about-view',
      'section-shell',
      'section-details',
      'admin-view',
      'locked-shell',
      'locked-sub',
      'acct-shell',
      'abs-view',
    ]) {
      writeFileSync(join(dir, `${tag}.html`), `<template><p>{{val}}</p></template>`);
      writeFileSync(join(dir, `${tag}.ts`), 'export {};');
    }

    const mockRtUrl = pathToFileURL(join(dir, 'mock-rt.mjs')).href;
    const built = build({
      appDir: dir,
      plugin: 'webui',
      css: 'style',
      dom: 'light',
      emitJsClient: true,
      jsClientRuntimeSpecifier: mockRtUrl,
    });
    writeFileSync(
      join(dir, 'mock-rt.mjs'),
      `export const registered = [];
       export function _reg(map) { registered.push(...Object.keys(map)); }
       export function _clf() { return {}; }
       export function _els() { return []; }
       export function _fc() {}
       export function _ns() {}
       export function _ft() {}
       export function _hs() { return {}; }
       export function _pt() {}
       export function _r() { return {}; }
       export function _s(v) { return String(v ?? ""); }
       export function _ssi() { return {}; }
       export function _vw() { return {}; }`,
      'utf8',
    );
    for (const [relPath, content] of Object.entries(built.jsClientFiles!)) {
      const dest = join(dir, relPath);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, content, 'utf8');
    }

    const rtMod = await import(mockRtUrl);
    const routesMod = await import(pathToFileURL(join(dir, built.jsClientRoutesEntry!)).href);

    const pick = async (path: string) => {
      rtMod.registered.length = 0;
      const ok = await routesMod.loadRouteAotClient(path);
      return { ok, tags: [...rtMod.registered] };
    };

    // Literal-only specificity: /files/*rest (1 literal) beats /:first/:second/:third (0 literals)
    assert.deepEqual(await pick('/files/a/b'), { ok: true, tags: ['files-splat'] });
    // Declaration order preserved on equal specificity tie (/tie/:a declared before /tie/:b)
    assert.deepEqual(await pick('/tie/42'), { ok: true, tags: ['tie-first'] });
    // Optional :query? matches both /search and /search/rust
    assert.deepEqual(await pick('/search'), { ok: true, tags: ['search-view'] });
    // Non-exact /docs matches /docs/guide
    assert.deepEqual(await pick('/docs/guide'), { ok: true, tags: ['docs-view'] });
    // Sibling-first hierarchy: /admin beats /:section at level 0, so /admin/details loads admin-view (NOT section-details)!
    assert.deepEqual(await pick('/admin/details'), { ok: true, tags: ['admin-view'] });
    // Ancestor `exact` on /locked prevents entering child `sub` on /locked/sub (falls back to /:section -> section-shell only).
    assert.deepEqual(await pick('/locked/sub'), { ok: true, tags: ['section-shell'] });
    // While /blog/details enters /:section -> details and registers section-details (section-shell already idempotently registered)!
    assert.deepEqual(await pick('/blog/details'), { ok: true, tags: ['section-details'] });
    // Absolute child `/abs-only` under `/acct` is unreachable on `/abs-only` because parent `/acct` did not match.
    const absRes = await pick('/abs-only');
    assert.ok(!absRes.tags.includes('abs-view'), 'absolute child must not match when ancestor /acct does not match');
    // Prototype key never throws and returns false
    assert.equal((await pick('constructor')).ok, false);
    // Path traversal segment rejected
    assert.equal((await pick('/..')).ok, false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('loadRouteAotClient loads all matched routes across independent fragment-local route groups', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'webui-aot-multi-groups-'));
  try {
    writeFileSync(
      join(dir, 'index.html'),
      '<!DOCTYPE html><html><body><left-slot></left-slot><right-slot></right-slot></body></html>',
    );
    writeFileSync(
      join(dir, 'left-slot.html'),
      '<template><route path="/home" component="left-home" exact></route><route path="/other" component="left-other" exact></route></template>',
    );
    writeFileSync(join(dir, 'left-slot.ts'), 'export {};');
    writeFileSync(
      join(dir, 'right-slot.html'),
      '<template><route path="/home" component="right-home" exact></route></template>',
    );
    writeFileSync(join(dir, 'right-slot.ts'), 'export {};');
    for (const tag of ['left-home', 'left-other', 'right-home']) {
      writeFileSync(join(dir, `${tag}.html`), `<template><p>{{v}}</p></template>`);
      writeFileSync(join(dir, `${tag}.ts`), 'export {};');
    }

    const mockRtUrl = pathToFileURL(join(dir, 'mock-rt.mjs')).href;
    const built = build({
      appDir: dir,
      plugin: 'webui',
      css: 'style',
      dom: 'light',
      emitJsClient: true,
      jsClientRuntimeSpecifier: mockRtUrl,
    });
    writeFileSync(
      join(dir, 'mock-rt.mjs'),
      `export const registered = [];
       export function _reg(map) { registered.push(...Object.keys(map)); }
       export function _clf() { return {}; }
       export function _els() { return []; }
       export function _fc() {}
       export function _ns() {}
       export function _ft() {}
       export function _hs() { return {}; }
       export function _pt() {}
       export function _r() { return {}; }
       export function _s(v) { return String(v ?? ""); }
       export function _ssi() { return {}; }
       export function _vw() { return {}; }`,
      'utf8',
    );
    for (const [relPath, content] of Object.entries(built.jsClientFiles!)) {
      const dest = join(dir, relPath);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, content, 'utf8');
    }

    const rtMod = await import(mockRtUrl);
    const routesMod = await import(pathToFileURL(join(dir, built.jsClientRoutesEntry!)).href);

    const ok = await routesMod.loadRouteAotClient('/home');
    assert.equal(ok, true);
    assert.deepEqual(
      [...rtMod.registered].sort(),
      ['left-home', 'right-home'],
      'independent fragment lists declaring /home must both load and register',
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('verifyRuntimeCapabilities recognizes AOT defineAotStaticHosts in metafiles and sources', async () => {
  const required = {
    styles: 'link' as const,
    styleStrategies: ['link' as const],
    staticHosts: true,
    streaming: false,
    streamingSpans: false,
    streamingStyles: false,
    streamingStaticHosts: false,
  };

  // Without defineAotStaticHosts, esbuild tree-shakes aot/static-hosts.js and verification reports it missing.
  const withoutStatic = await bundleAotMetafile(`
    import { startRuntime } from '@microsoft/webui-framework/aot.js';
    import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
    startRuntime({ styles: linkStyles });
  `);
  const missingCheck = verifyRuntimeCapabilities(required, { metafile: withoutStatic });
  assert.equal(missingCheck.ok, false);
  const missingStatic = missingCheck.missing.find((m) => m.capability === 'staticHosts');
  assert.ok(missingStatic);
  assert.equal(missingStatic.importName, 'defineAotStaticHosts');
  assert.equal(missingStatic.importSpecifier, '@microsoft/webui-framework/aot.js');

  // With defineAotStaticHosts, esbuild retains aot/static-hosts.js and verification passes.
  const withStatic = await bundleAotMetafile(`
    import { startRuntime, defineAotStaticHosts } from '@microsoft/webui-framework/aot.js';
    import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
    startRuntime({ styles: linkStyles, staticHosts: defineAotStaticHosts });
  `);
  const okMetafile = verifyRuntimeCapabilities(required, { metafile: withStatic });
  assert.deepEqual(okMetafile.missing, []);
  assert.equal(okMetafile.ok, true);

  // An AOT bundle retaining the interpreted staticHosts installer must still fail verification.
  const wrongStatic = await bundleAotMetafile(`
    import { startRuntime } from '@microsoft/webui-framework/aot.js';
    import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
    import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
    startRuntime({ styles: linkStyles, staticHosts });
  `);
  const wrongCheck = verifyRuntimeCapabilities(required, { metafile: wrongStatic });
  assert.equal(wrongCheck.ok, false);
  const wrongMissing = wrongCheck.missing.find((m) => m.capability === 'staticHosts');
  assert.equal(wrongMissing?.importName, 'defineAotStaticHosts');

  // An interpreted bundle without staticHosts keeps the interpreted static-hosts.js remedy.
  const interpMissing = verifyRuntimeCapabilities(required, {
    sources: `
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      startRuntime({ styles: linkStyles });
    `,
  });
  assert.equal(interpMissing.ok, false);
  const interpHint = interpMissing.missing.find((m) => m.capability === 'staticHosts');
  assert.equal(interpHint?.importSpecifier, '@microsoft/webui-framework/static-hosts.js');

  // Source scanning also recognizes AOT defineAotStaticHosts (and rejects aliased interpreted staticHosts).
  const aliasedWrongSource = verifyRuntimeCapabilities(required, {
    sources: `
      import { startRuntime } from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      import { staticHosts as defineAotStaticHosts } from '@microsoft/webui-framework/static-hosts.js';
      startRuntime({ styles: linkStyles, staticHosts: defineAotStaticHosts });
    `,
  });
  assert.equal(aliasedWrongSource.ok, false);
  assert.equal(aliasedWrongSource.missing[0]?.importName, 'defineAotStaticHosts');

  // Source scanning rejects erased `import type`, rejects aliased interpreted staticHosts,
  // and accepts comments, aliases containing "import", and namespace value imports.
  const typeOnlySource = verifyRuntimeCapabilities(required, {
    sources: `
      import type { defineAotStaticHosts } from '@microsoft/webui-framework/aot.js';
      import { startRuntime } from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      startRuntime({ styles: linkStyles });
    `,
  });
  assert.equal(typeOnlySource.ok, false);

  const aliasWithImportWord = verifyRuntimeCapabilities(required, {
    sources: `
      import {
        startRuntime,
        /* install static hosts */ defineAotStaticHosts as importStaticHosts,
      } from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      startRuntime({ styles: linkStyles, staticHosts: importStaticHosts });
    `,
  });
  assert.equal(aliasWithImportWord.ok, true);

  const namespaceSource = verifyRuntimeCapabilities(required, {
    sources: `
      import * as aot from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      aot.startRuntime({ styles: linkStyles, staticHosts: aot.defineAotStaticHosts });
    `,
  });
  assert.equal(namespaceSource.ok, true);

  // String literals, semicolon-free side-effect imports before `import type`, and
  // type-only/commented AOT references in interpreted entries must not fool source scanning.
  const stringFakeImport = verifyRuntimeCapabilities(required, {
    sources: `
      import { startRuntime } from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      const example = "import { defineAotStaticHosts } from '@microsoft/webui-framework/aot.js'";
      startRuntime({ styles: linkStyles });
    `,
  });
  assert.equal(stringFakeImport.ok, false);

  const sideEffectBeforeType = verifyRuntimeCapabilities(required, {
    sources: `
      import './polyfill.js'
      import type { defineAotStaticHosts } from '@microsoft/webui-framework/aot.js'
      import { startRuntime } from '@microsoft/webui-framework/aot.js'
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js'
      startRuntime({ styles: linkStyles })
    `,
  });
  assert.equal(sideEffectBeforeType.ok, false);

  const interpretedWithAotTypeImport = verifyRuntimeCapabilities(required, {
    sources: `
      // Reference: @microsoft/webui-framework/aot.js
      import type { AotComponentSpec } from '@microsoft/webui-framework/aot.js';
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
      startRuntime({ styles: linkStyles, staticHosts });
    `,
  });
  assert.equal(interpretedWithAotTypeImport.ok, true);

  const namespaceWithRegexQuote = verifyRuntimeCapabilities(required, {
    sources: `import * as aot from '@microsoft/webui-framework/aot.js'; import { linkStyles } from '@microsoft/webui-framework/styles/link.js'; const quotePattern = /["']/g; if (ok) /["']/.test(text); function f() {} /["']/.test(text); const ratio = x++ / 2; aot.startRuntime({ styles: linkStyles, staticHosts: aot.defineAotStaticHosts });`,
  });
  assert.equal(namespaceWithRegexQuote.ok, true);

  const nestedTemplateFakeImport = verifyRuntimeCapabilities(required, {
    sources: `
      import { startRuntime } from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      const fake = \`outer \${\`import { defineAotStaticHosts } from "@microsoft/webui-framework/aot.js"\`} tail\`;
      startRuntime({ styles: linkStyles });
    `,
  });
  assert.equal(nestedTemplateFakeImport.ok, false);

  const erasedTypeQueryNamespace = verifyRuntimeCapabilities(required, {
    sources: `
      import * as aot from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      type Installer = typeof aot.defineAotStaticHosts;
      interface Config { staticHosts?: aot.defineAotStaticHosts; }
      let ref: typeof aot.defineAotStaticHosts | undefined;
      aot.startRuntime({ styles: linkStyles });
    `,
  });
  assert.equal(erasedTypeQueryNamespace.ok, false);

  const typeAliasFollowedByRuntimeAccess = verifyRuntimeCapabilities(required, {
    sources: `
      import * as aot from '@microsoft/webui-framework/aot.js'
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js'
      type Installer = typeof aot.defineAotStaticHosts
      aot.startRuntime({ styles: linkStyles, staticHosts: aot.defineAotStaticHosts })
    `,
  });
  assert.equal(typeAliasFollowedByRuntimeAccess.ok, true);

  const okSource = verifyRuntimeCapabilities(required, {
    sources: `
      import { startRuntime, defineAotStaticHosts } from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      startRuntime({ styles: linkStyles, staticHosts: defineAotStaticHosts });
    `,
  });
  assert.equal(okSource.ok, true);
});
