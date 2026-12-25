// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { test } from 'node:test';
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
    assert.equal(typeof built.jsClient, 'string');
    assert.equal(typeof built.jsClientDeclaration, 'string');
    assert.ok(built.jsClient!.includes('@microsoft/webui-framework/aot-runtime.js'));
    assert.ok(built.jsClientDeclaration!.includes('@microsoft/webui-framework/aot-runtime.js'));

    // Subarray Uint8Array and SharedArrayBuffer views work with standalone emitJsClient().
    const padded = new Uint8Array(built.protocol.length + 8);
    padded.set(built.protocol, 4);
    const subView = padded.subarray(4, 4 + built.protocol.length);
    const fromSub = emitJsClient(subView);
    assert.equal(fromSub.code, built.jsClient);
    assert.equal(fromSub.declaration, built.jsClientDeclaration);

    const sab = new SharedArrayBuffer(built.protocol.length);
    const sabView = new Uint8Array(sab);
    sabView.set(built.protocol);
    const fromSab = emitJsClient(sabView);
    assert.equal(fromSab.code, built.jsClient);

    // Custom runtimeSpecifier flows into both code and TypeScript declaration across build, finish, and standalone.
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
    assert.ok(customBuilt.jsClient!.includes(`from "${customSpec}";`));
    assert.ok(customBuilt.jsClientDeclaration!.includes(`from "${customSpec}";`));

    const customStandalone = emitJsClient(built.protocol, { runtimeSpecifier: customSpec });
    assert.equal(customStandalone.code, customBuilt.jsClient);
    assert.equal(customStandalone.declaration, customBuilt.jsClientDeclaration);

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
    assert.equal(finished.jsClient, customBuilt.jsClient);
    assert.equal(finished.jsClientDeclaration, customBuilt.jsClientDeclaration);

    // Invalid protocol bytes / non-buffer input fail explicitly.
    assert.throws(() => emitJsClient('not-a-buffer' as unknown as Uint8Array));
    assert.throws(() => emitJsClient(new Uint8Array([0xff, 0xff, 0xff])));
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

  // Without defineAotStaticHosts, esbuild tree-shakes aot-static-hosts.js and verification reports it missing.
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

  // With defineAotStaticHosts, esbuild retains aot-static-hosts.js and verification passes.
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
    sources: `
      import * as aot from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      const quotePattern = /["']/g;
      const division = 10 / 2;
      aot.startRuntime({ styles: linkStyles, staticHosts: aot.defineAotStaticHosts });
    `,
  });
  assert.equal(namespaceWithRegexQuote.ok, true);

  const okSource = verifyRuntimeCapabilities(required, {
    sources: `
      import { startRuntime, defineAotStaticHosts } from '@microsoft/webui-framework/aot.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      startRuntime({ styles: linkStyles, staticHosts: defineAotStaticHosts });
    `,
  });
  assert.equal(okSource.ok, true);
});
