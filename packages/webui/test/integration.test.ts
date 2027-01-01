// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Integration test for the @microsoft/webui npm package.
 * Uses the built-in Node.js test runner.
 */

import { describe, test, before, after } from 'node:test';
import { strict as assert } from 'node:assert';
import { createRequire } from 'node:module';
import vm from 'node:vm';
import {
  build,
  compileLocale,
  prepareBuild,
  type I18nManifest,
} from '@microsoft/webui/build.js';
import {
  inspect,
  Protocol,
} from '@microsoft/webui';
import { resolve as resolveNative } from '@microsoft/webui/platform.js';
import type { BuildOptions } from '@microsoft/webui/build.js';
import type {
  BoundaryDescriptor,
  PreparedLocalePack,
  PreparedState,
  StreamStep,
} from '@microsoft/webui';
import { existsSync, writeFileSync, mkdtempSync, rmSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { createServer, get } from 'node:http';
import type { IncomingMessage, ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { once } from 'node:events';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { analyzeMetafile, build as bundle, type Metafile } from 'esbuild';

let appDir: string;

test('non-localized build and prepared.finish omit i18nManifest and compileLocale validates inputs', () => {
  const directory = mkdtempSync(join(tmpdir(), 'webui-i18n-node-'));
  try {
    writeFileSync(join(directory, 'index.html'), '<h1>Plain</h1>');
    const built = build({ appDir: directory });
    assert.equal('i18nManifest' in built, false);

    const prepared = prepareBuild({ appDir: directory });
    const finished = prepared.finish();
    assert.equal('i18nManifest' in finished, false);

    const emptyManifest: I18nManifest = {
      server: { id: `sha256:${'a'.repeat(64)}`, messages: [] },
      client: {},
    };
    assert.throws(
      () => compileLocale(null as unknown as I18nManifest, 'en', {}),
      TypeError,
    );
    assert.throws(
      () => compileLocale(emptyManifest, '   ', {}),
      TypeError,
    );
    assert.throws(
      () => compileLocale(emptyManifest, 'en', [] as unknown as Record<string, string>),
      TypeError,
    );
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('build and prepared.finish expose the same manifest and only a prepared locale can render it', () => {
  const directory = mkdtempSync(join(tmpdir(), 'webui-i18n-positive-'));
  try {
    writeFileSync(
      join(directory, 'index.html'),
      '<!doctype html><html><body><h1>{{@greeting name=user.name}}</h1><i18n-card></i18n-card></body></html>',
    );
    writeFileSync(
      join(directory, 'i18n-card.html'),
      '<section><h2>{{@card.title}}</h2><p>{{@card.count count=total}}</p></section>',
    );
    writeFileSync(join(directory, 'i18n-card.ts'), 'export {};');

    const options: BuildOptions = { appDir: directory, plugin: 'webui', dom: 'light' };
    const built = build(options);
    assert.ok(built.i18nManifest, 'localized build must emit i18nManifest');
    assert.ok(built.i18nManifest.server.id.startsWith('sha256:'));
    assert.ok(built.i18nManifest.server.messages.length >= 2);
    const clientScopeIds = Object.keys(built.i18nManifest.client);
    assert.ok(clientScopeIds.length >= 1, 'localized client component must emit a client scope');

    const prepared = prepareBuild(options);
    const finished = prepared.finish();
    assert.deepEqual(finished.i18nManifest, built.i18nManifest);

    const compiled = compileLocale(built.i18nManifest, 'en', {
      greeting: 'Hello {name}',
      'card.title': 'Details',
      'card.count': { '=0': 'None', one: '{count} item', other: '{count} items' },
    });
    assert.equal(compiled.server.id, built.i18nManifest.server.id);
    assert.equal(compiled.server.locale, 'en');
    for (const scopeId of clientScopeIds) {
      assert.equal(compiled.client[scopeId]?.id, scopeId);
      assert.equal(compiled.client[scopeId]?.locale, 'en');
    }

    const protocol = new Protocol(built.protocol, { plugin: 'webui' });
    const legacy = { $webui: { i18n: compiled.server } };
    const request = { user: { name: 'Ada' }, total: 3 };
    const localePack = protocol.prepareLocalePack(compiled.server);
    const optionsWithPack = { localePack };
    const html = protocol.render(request, optionsWithPack).toString('utf8');
    assert.throws(() => protocol.render({ ...legacy, ...request }), /\$webui\.i18n/);
    assert.throws(() => protocol.prepareState(legacy), /\$webui\.i18n/);
    assert.throws(() => protocol.render(request), /prepared server locale/);
    assert.throws(() => protocol.renderPartial(request, 'index.html', '/', ''), /prepared server locale/);
    assert.throws(() => protocol.streamResponse(), /prepared server locale/);
    assert.match(html, /<h1>Hello Ada<\/h1>/);
    assert.match(html, /<h2>Details<\/h2>/);
    assert.match(html, /<p>3 items<\/p>/);
    assert.equal(html.includes('"$webui"'), false);

    const requestBase = protocol.prepareState(request);
    assert.equal(protocol.render(Buffer.from(JSON.stringify(request)), optionsWithPack).toString(), html);
    assert.throws(() => protocol.renderPrepared(requestBase), /prepared server locale/);
    assert.equal(protocol.renderPrepared(requestBase, optionsWithPack).toString(), html);
    const patched = protocol.renderPreparedWithPatch(requestBase, {
      total: 0, $webui: { bodyEnd: '<!--request-->' },
    }, optionsWithPack).toString();
    assert.match(patched, /<p>None<\/p>/);
    assert.ok(patched.includes('<!--request-->'));
    assert.equal(patched.includes('"$webui"'), false);
    let callbackHtml = '';
    protocol.renderStream(request, chunk => { callbackHtml += chunk; }, optionsWithPack);
    assert.equal(callbackHtml, html);
    const partial = protocol.renderPartial(request, 'index.html', '/', '', localePack);
    assert.equal(partial, protocol.renderPartial(JSON.stringify(request), 'index.html', '/', '', localePack));
    assert.ok(!partial.includes('"messages"'));
    assert.throws(() => protocol.renderPreparedWithPatch(requestBase, legacy, optionsWithPack), /\$webui\.i18n/);
    assert.throws(() => protocol.renderPartial(legacy, 'index.html', '/', '', localePack), /\$webui\.i18n/);
    assert.throws(() => protocol.prepareLocalePack({ ...compiled.server, id: 'stale' }), /build_id/);
    assert.throws(() => protocol.prepareLocalePack(Buffer.from([0xff])), /UTF-8/);
    assert.throws(() => protocol.prepareLocalePack({ ...compiled.server, messages: [] }), /missing slot/);
    assert.throws(() => protocol.render(request, { localePack: {} as PreparedLocalePack }));
    // Invalid native handles must be rejected even when JS type checking is bypassed.
    assert.throws(() => Reflect.apply(protocol.render, protocol, [request, { localePack: requestBase }]));
    assert.throws(() => Reflect.apply(protocol.renderPrepared, protocol, [localePack]));
    const other = new Protocol(build({ appDir: directory, plugin: 'webui', dom: 'shadow' }).protocol);
    assert.notEqual(other.buildId(), protocol.buildId());
    assert.throws(() => other.render(request, optionsWithPack), /build_id/);
    assert.throws(() => other.streamResponse(optionsWithPack), /build_id/);
    compiled.server.messages.fill('mutated');
    assert.equal(protocol.render(request, optionsWithPack).toString(), html);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('a prepared locale is pinned across streamed boundary patches and independent documents', async () => {
  const directory = mkdtempSync(join(tmpdir(), 'webui-i18n-stream-'));
  try {
    writeFileSync(join(directory, 'index.html'),
      '<html><head></head><body><h1>{{@heading}}</h1><boundary name="later"><p>{{@files total}}</p></boundary></body></html>');
    const built = build({ appDir: directory, plugin: 'webui' });
    assert.ok(built.i18nManifest);
    const en = compileLocale(built.i18nManifest, 'en', {
      heading: 'Inbox', files: { one: '{count} file', other: '{count} files' },
    }).server;
    const fr = compileLocale(built.i18nManifest, 'fr', {
      heading: 'Boîte', files: { one: '{count} fichier', other: '{count} fichiers' },
    }).server;
    const protocol = new Protocol(built.protocol, { plugin: 'webui' });
    const bytes = Buffer.from(JSON.stringify(fr));
    const pending = protocol.prepareLocalePackAsync(bytes);
    bytes.fill(0);
    const localePack = await pending;
    await assert.rejects(protocol.prepareLocalePackAsync(Buffer.from([0xff])), /UTF-8/);
    await assert.rejects(protocol.prepareLocalePackAsync(JSON.stringify({ ...fr, id: 'old' })), /build_id/);
    const session = protocol.streamResponse({ localePack });
    assert.throws(() => session.start({ $webui: { i18n: en } }), /i18n/);
    const first = session.start({});
    assert.match(first.bytes.toString(), /Boîte/);
    assert.ok(first.boundary);
    const second = protocol.prepareLocalePack(JSON.stringify(en));
    const chunks: Buffer[] = [];
    protocol.renderStreaming({ total: 2 }, chunk => { chunks.push(chunk); }, { localePack: second });
    const english = Buffer.concat(chunks).toString();
    assert.match(english, /<p>2 files<\/p>/);
    const id = first.boundary.instanceId;
    assert.throws(() => session.resume(id, { total: 2, $webui: { i18n: en } }), /\$webui\.i18n/);
    const step = session.resume(id, { total: 0 });
    assert.match(step.bytes.toString(), /<p>0 fichier<\/p>/);
    assert.ok(!step.bytes.includes('"messages"'));
    assert.ok(session.advance().done);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('prepared pack selects localized lazy styles for a sharded partial without state duplication', () => {
  const directory = mkdtempSync(join(tmpdir(), 'webui-i18n-shard-'));
  try {
    writeFileSync(join(directory, 'index.html'), '<html><head></head><body><route path="/mail" component="mail-page" exact /></body></html>');
    writeFileSync(join(directory, 'mail-page.html'), '<template><mail-gate label="{{@heading}}"></mail-gate></template>');
    writeFileSync(join(directory, 'mail-gate.html'), '<template><if condition="label" lazy><mail-detail></mail-detail></if></template>');
    writeFileSync(join(directory, 'mail-detail.html'), '<template shadowrootmode="open"><b>Detail</b></template>');
    writeFileSync(join(directory, 'mail-detail.link.css'), 'b { color: navy; }');
    const built = build({ appDir: directory, plugin: 'webui', protocolShards: true });
    assert.ok(built.i18nManifest && built.protocolShards);
    const protocol = Protocol.fromShell(built.protocolShards.shell.bytes, { plugin: 'webui' });
    const server = compileLocale(built.i18nManifest, 'en', { heading: 'Open mail' }).server;
    assert.throws(() => protocol.prepareLocalePack({ ...server, messages: [] }), /missing slot/);
    assert.throws(() => protocol.prepareLocalePack({ ...server, messages: [['', 0, '']] }));
    const localePack = protocol.prepareLocalePack(server);
    const empty = protocol.prepareLocalePack(compileLocale(built.i18nManifest, 'en', { heading: '' }).server);
    for (const shard of built.protocolShards.shards) protocol.loadShard(shard.id, shard.bytes);
    const route = protocol.prepareShardRoute('index.html', '/mail');
    try {
      assert.ok(route.render({}, { localePack }).includes('Open mail'));
      const partial = route.renderPartial({}, '', localePack);
      assert.throws(() => route.renderPartial({ $webui: { i18n: server } }), /prepared server locale/);
      assert.equal(partial, protocol.renderPartial({}, 'index.html', '/mail', '', localePack));
      assert.match(partial, /mail-detail/);
      assert.throws(() => route.renderPartial({}), /prepared server locale/);
      assert.doesNotMatch(route.renderPartial({}, '', empty), /mail-detail/);
      assert.doesNotMatch(partial, /Open mail/);
    } finally {
      route.release();
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('theme validation accepts selector-proven local inheritance without hiding missing tokens', () => {
  const directory = mkdtempSync(join(tmpdir(), 'webui-inherited-tokens-'));
  try {
    writeFileSync(join(directory, 'index.html'),
      '<!doctype html><html lang="en"><head><title>Local tokens</title></head>' +
      '<body><local-token></local-token></body></html>');
    writeFileSync(join(directory, 'local-token.html'), '<span>Inherited local color</span>');
    const css = 'local-token { --private-color: #123456; }\n' +
      'local-token span { color: var(--private-color); }';
    const cssPath = join(directory, 'local-token.css');
    writeFileSync(cssPath, css);
    const theme = join(directory, 'theme.json');
    writeFileSync(theme, '{"themes":{"light":{"brand":"#654321"}}}');
    const options: BuildOptions = { appDir: directory, plugin: 'webui', dom: 'light', css: 'style' };
    const baseline = build(options);
    const themed = build({ ...options, theme });
    const render = (protocol: Buffer): string =>
      new Protocol(protocol, { plugin: 'webui' }).render({}).toString('utf8');
    const html = render(themed.protocol);
    assert.ok(html.includes('<span>Inherited local color</span>'));
    assert.ok(!html.includes('shadowrootmode='));
    assert.equal(html, render(baseline.protocol));
    assert.deepEqual(new Protocol(themed.protocol).tokens(), []);
    assert.deepEqual(themed.warnings, []);

    writeFileSync(cssPath, `${css}\nother-token { color: var(--brand-missing); }`);
    assert.throws(() => build({ ...options, theme }), /missing-theme-token[\s\S]*--brand-missing/);

    writeFileSync(cssPath, `${css}\nlocal-token span { color: var(--brnad, #000); }`);
    const optional = build({ ...options, theme });
    assert.equal(optional.warnings.length, 1);
    assert.match(optional.warnings[0]!, /brnad/);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('retained public build bundles generated imports once and finishes the same native snapshot', async () => {
  const directory = mkdtempSync(resolve(process.cwd(), '..', 'webui-delivery', '.tmp-retained-build-'));
  try {
    writeFileSync(join(directory, 'index.html'), '<app-shell></app-shell>');
    writeFileSync(join(directory, 'app-shell.html'), '<if condition="open" lazy><p>{{serverOnly}}</p></if>');
    writeFileSync(join(directory, 'app-shell.css'), ':host { display: block; }');
    writeFileSync(join(directory, 'app-shell.ts'), `
      import { WebUIElement, observable } from '@microsoft/webui-framework';
      class AppShell extends WebUIElement { @observable open = false; }
      AppShell.define('app-shell');
    `);
    writeFileSync(
      join(directory, 'main.ts'),
      "import { registerAotClient } from './.webui/aot/entry.client.mjs'; import './app-shell.ts'; registerAotClient();",
    );
    const options = { appDir: directory, plugin: 'webui', modulesOut: join(directory, '.webui') };
    const prepared = prepareBuild(options);
    const generated = prepared.lazyScriptsModule;
    const packs = prepared.lazyPackFiles;
    assert.ok(generated);
    assert.equal(prepared.componentAssetFiles.length, 0);
    prepared.writeModules();
    const generatedPath = join(options.modulesOut, generated.fileName);
    assert.equal(readFileSync(generatedPath, 'utf8'), generated.content);
    const modified = statSync(generatedPath).mtimeMs;
    prepared.writeModules();
    assert.equal(statSync(generatedPath).mtimeMs, modified);
      await bundle({
        entryPoints: [join(directory, 'main.ts')],
        bundle: true,
        outfile: join(directory, 'dist', 'index.js'),
    });
      const expected = build(options);
    for (const name of ['index.html', 'app-shell.html', 'app-shell.css']) {
      rmSync(join(directory, name));
    }
    const result = prepared.finish();
    assert.deepEqual(JSON.parse(inspect(result.protocol)), JSON.parse(inspect(expected.protocol)));
    assert.deepEqual(result.cssFiles, expected.cssFiles);
    assert.deepEqual(result.lazyScriptsModule, generated);
    assert.deepEqual(result.lazyPackFiles, packs);
    assert.throws(() => prepared.finish(), /already been consumed/);
    assert.throws(() => prepared.writeModules(), /already been consumed/);
    assert.throws(() => prepared.componentAssetFiles, /already been consumed/);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('failed retained manifest validation consumes the native compilation', () => {
  const prepared = prepareBuild({ appDir });
  assert.equal(prepared.lazyScriptsModule, undefined);
  assert.deepEqual(prepared.lazyPackFiles, []);
  assert.throws(() => prepared.finish({ projectionManifests: ['missing.json'] }), /PROJ-B002/);
  assert.throws(() => prepared.finish(), /already been consumed/);
  assert.throws(() => prepared.lazyScriptsModule, /already been consumed/);
  assert.throws(() => prepared.lazyPackFiles, /already been consumed/);
});

test('all example production scripts perform at most one full WebUI compilation', () => {
  const root = resolve(process.cwd(), '..', '..', 'examples', 'app');
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    const file = join(root, entry.name, 'package.json');
    if (!entry.isDirectory() || !existsSync(file)) continue;
    const { scripts } = JSON.parse(readFileSync(file, 'utf8')) as { scripts: Record<string, string> };
    const pending = [scripts.build ?? ''];
    let compilations = 0;
    while (pending.length) {
      const script = pending.pop();
      assert.ok(script !== undefined);
      compilations += [...script.matchAll(/-- build\b/g)].length;
      if (script.includes('node build.mjs')) {
        assert.match(readFileSync(join(root, entry.name, 'build.mjs'), 'utf8'), /runWebUIBuild\(/);
        compilations++;
      }
      for (const [, name] of script.matchAll(/pnpm run ([\w:-]+)/g)) {
        assert.ok(scripts[name], `${entry.name}: missing ${name}`);
        pending.push(scripts[name]);
      }
    }
    assert.ok(compilations <= 1, `${entry.name} compiles templates ${compilations} times`);
  }
});

test('generated lazy installer emits only selected behavior in deferred chunks through public imports', async () => {
  const directory = mkdtempSync(resolve(process.cwd(), '..', 'webui-delivery', 'lazy-composition-'));
  try {
    writeFileSync(join(directory, 'index.html'), '<app-shell></app-shell>');
    writeFileSync(join(directory, 'app-shell.html'), '<if condition="open" lazy="demand"><lazy-card></lazy-card></if>');
    writeFileSync(join(directory, 'app-shell.ts'), 'export {};');
    writeFileSync(join(directory, 'lazy-card.html'), '<p>Lazy</p>');
    writeFileSync(join(directory, 'lazy-card.ts'), 'globalThis.defaultLazyModule = true;');
    writeFileSync(join(directory, 'unrelated-card.ts'), 'globalThis.unrelatedModule = true;');
    const prepared = prepareBuild({ appDir: directory, plugin: 'webui', modulesOut: directory });
    assert.ok(prepared.jsClientFiles);
    assert.ok(prepared.jsClientFiles['aot/lazy.client.mjs']);
    prepared.writeModules();
    const entryPath = JSON.stringify(join(directory, prepared.jsClientEntry!));
    const output = await bundle({
      stdin: {
        contents: `import { registerAotClient } from ${entryPath}; registerAotClient();`,
        // Resolve the installed public framework entry, with no source aliases.
        resolveDir: resolve(process.cwd(), '..', 'webui-delivery'),
      },
      outdir: join(directory, 'output'),
      bundle: true, splitting: true, format: 'esm', write: false,
      metafile: true, minify: true, platform: 'browser',
      define: { __WEBUI_DEV__: 'false' },
    });
    prepared.finish();
    const inputs = Object.values(output.metafile!.outputs).flatMap(file =>
      Object.entries(file.inputs).filter(([, contribution]) => contribution.bytesInOutput > 0)
        .map(([path]) => path.replaceAll('\\', '/')));
    assert.equal(inputs.some(path => path.endsWith('/aot/lazy/app-shell-lazy-0.client.mjs')), true);
    assert.equal(inputs.some(path => path.endsWith('/lazy-card.ts')), true);
    assert.equal(inputs.some(path => path.endsWith('/unrelated-card.ts')), false);
    assert.equal(inputs.some(path => path.includes('/webui-framework/dist/')), true);
    assert.equal(inputs.some(path => path.includes('/webui-delivery/dist/')), false);
    const entry = Object.values(output.metafile!.outputs).find(file => file.entryPoint === '<stdin>');
    assert.ok(entry);
    assert.ok(entry.imports.some(edge => edge.kind === 'dynamic-import'));
    assert.equal(Object.keys(entry.inputs).some(path => path.endsWith('/aot/components/lazy-card.client.mjs')), false,
      'registration must not evaluate deferred component behavior');
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

before(() => {
  const addonName = process.platform === 'win32'
    ? 'webui_node.dll'
    : process.platform === 'darwin'
      ? 'libwebui_node.dylib'
      : 'libwebui_node.so';
  const workspaceAddon = join(process.cwd(), '..', '..', 'target', 'debug', addonName);
  if (!process.env.WEBUI_ADDON_PATH && existsSync(workspaceAddon)) {
    process.env.WEBUI_ADDON_PATH = workspaceAddon;
  }

  appDir = mkdtempSync(join(tmpdir(), 'webui-test-'));

  writeFileSync(join(appDir, 'index.html'), `
<!DOCTYPE html>
<html>
<body>
  <h1>Hello, {{name}}!</h1>
  <for each="item in items">
    <p>{{item}}</p>
  </for>
  <if condition="show">
    <footer>Visible</footer>
  </if>
</body>
</html>
`);

  writeFileSync(join(appDir, 'my-card.html'), '<div class="card">Content</div>');
  writeFileSync(
    join(appDir, 'shadow-card.html'),
    '<template shadowrootmode="open"><div><slot></slot></div></template>',
  );
  writeFileSync(join(appDir, 'my-card.css'), '.card { border: 1px solid #ccc; }');
  writeFileSync(join(appDir, 'index2.html'), '<my-card>Hello</my-card>');
  writeFileSync(join(appDir, 'app-shell.html'), '<div>{{name}}</div>');
  writeFileSync(join(appDir, 'app-shell.ts'), 'export {};');
  writeFileSync(join(appDir, 'lazy-panel.html'), '<p>{{title}}</p>');
  writeFileSync(join(appDir, 'lazy-panel.ts'), 'export {};');
  writeFileSync(join(appDir, 'index3.html'), '<app-shell></app-shell>');

  writeFileSync(join(appDir, 'stream-item.html'), '<p class="item">{{label}}</p>');
  writeFileSync(join(appDir, 'stream-item.ts'), 'export {};');
  writeFileSync(join(appDir, 'index-stream.html'), `
<!DOCTYPE html>
<html>
<head><script type="module" async src="./index.js"></script></head>
<body>
  <boundary name="first">
    <stream-item label="{{firstLabel}}"></stream-item>
  </boundary>
  <p>between</p>
  <boundary name="second">
    <stream-item label="{{secondLabel}}"></stream-item>
  </boundary>
</body>
</html>
`);
  writeFileSync(join(appDir, 'index-stream-keys.html'), `
<!DOCTYPE html>
<html>
<head><script type="module" async src="./index.js"></script></head>
<body>
  <boundary name="string-key" key="{{stringId}}">
    <stream-item label="{{firstLabel}}"></stream-item>
  </boundary>
  <p>between</p>
  <boundary name="number-key" key="{{numberId}}">
    <stream-item label="{{secondLabel}}"></stream-item>
  </boundary>
  <footer>tail</footer>
</body>
</html>
`);
  writeFileSync(join(appDir, 'index-stream-empty.html'), `
<!DOCTYPE html>
<html>
<head><script type="module" async src="./index.js"></script></head>
<body><p>boundary-free</p></body>
</html>
`);
});

after(() => {
  rmSync(appDir, { recursive: true, force: true });
});

describe('build', () => {
  test('returns protocol and stats', () => {
    const result = build({ appDir });
    assert.ok(result.protocol.length > 0);
    assert.ok(result.stats.fragmentCount > 0);
    assert.ok(result.stats.durationMs >= 0);
    assert.ok(result.stats.protocolSizeBytes > 0);
    assert.ok(result.stats.componentCount >= 0);
    assert.ok(Array.isArray(result.warnings));
  });

  test('emits CSS files for used components', () => {
    const result = build({ appDir, entry: 'index2.html', css: 'link' });
    assert.ok(result.stats.componentCount > 0);
    assert.equal(result.cssFiles.length, 2); // [filename, content]
    assert.equal(result.stats.cssFileCount, 1);
  });

  test('defaults to Shadow and supports mixed Light mode', () => {
    const defaultShadow = build({ appDir, entry: 'index2.html' });
    assert.ok(inspect(defaultShadow.protocol).includes('shadowrootmode'));

    const light = build({ appDir, entry: 'index2.html', dom: 'light' });
    assert.ok(!inspect(light.protocol).includes('shadowrootmode'));

    writeFileSync(join(appDir, 'index-shadow.html'), '<shadow-card>slot</shadow-card>');
    const shadow = build({ appDir, entry: 'index-shadow.html', dom: 'light' });
    assert.ok(inspect(shadow.protocol).includes('shadowrootmode'));
  });

  test('BuildOptions exposes the DOM strategy union', () => {
    const options: BuildOptions = { appDir, dom: 'light' };
    assert.equal(options.dom, 'light');
    // @ts-expect-error only open Shadow or global Light strategies are supported.
    const invalid: BuildOptions = { appDir, dom: 'closed' };
    assert.equal(invalid.appDir, appDir);
  });

  test('emits static component asset files and an analyzable metafile', async () => {
    const result = build({
      appDir,
      entry: 'index3.html',
      plugin: 'webui',
      componentAssetRoots: ['lazy-panel'],
      metafile: true,
    });
    assert.equal(result.componentAssetFiles.length, 4); // [filename, content, ...]
    assert.equal(result.componentAssetFiles[0], 'lazy-panel.webui.js');
    assert.match(result.componentAssetFiles[1], /webui-component-asset/);
    assert.match(
      result.componentAssetFiles[1],
      /components\/lazy-panel\.[0-9a-f]{16}\.webui\.js/,
    );
    assert.match(
      result.componentAssetFiles[2],
      /^components\/lazy-panel\.[0-9a-f]{16}\.webui\.js$/,
    );
    assert.match(result.componentAssetFiles[3], /"templates":/);
    assert.doesNotMatch(result.componentAssetFiles[3], /"requiredComponents":|"kind":|"imports":/);
    assert.ok(result.metafile);
    const parsedMetafile: Metafile = JSON.parse(result.metafile);
    const analysis = await analyzeMetafile(parsedMetafile);
    assert.match(analysis, /lazy-panel\.webui\.js/);
    assert.deepEqual((parsedMetafile as Metafile & { lazyPacks: unknown[] }).lazyPacks, []);
  });

  test('throws on missing appDir', () => {
    assert.throws(() => build({ appDir: '/nonexistent' }));
  });

  test('throws on invalid css mode', () => {
    assert.throws(() => build({ appDir, css: 'bogus' as 'link' }));
  });
});

describe('inspect', () => {
  test('returns valid JSON with fragments', () => {
    const result = build({ appDir });
    const json = inspect(result.protocol);
    const parsed = JSON.parse(json);
    assert.ok(parsed.fragments);
    assert.ok(parsed.fragments['index.html']);
  });
});

describe('render', () => {
  test('expands for-loop', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const html = protocol
      .render({ name: 'X', items: ['a', 'b'], show: false })
      .toString('utf8');
    assert.ok(html.includes('<p>a</p>'));
    assert.ok(html.includes('<p>b</p>'));
  });

  test('excludes if-false block', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const html = protocol.render({ name: 'X', items: [], show: false }).toString('utf8');
    assert.ok(!html.includes('<footer>'));
  });

  test('reuses one protocol for object and JSON string state', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const objectHtml = protocol
      .render({ name: 'Object', items: [], show: false })
      .toString('utf8');
    const jsonHtml = protocol
      .render(JSON.stringify({ name: 'JSON', items: [], show: false }))
      .toString('utf8');
    assert.ok(objectHtml.includes('Hello, Object!'));
    assert.ok(jsonHtml.includes('Hello, JSON!'));
  });

  test('accepts zero-copy UTF-8 Buffer state across render, prepareState, renderStream, and renderPartial', () => {
    const result = build({ appDir, plugin: 'webui' });
    const protocol = new Protocol(result.protocol, { plugin: 'webui' });
    const source = { name: 'BufferUser', items: ['one', 'two'], show: true };
    const jsonString = JSON.stringify(source);
    const jsonBuffer = Buffer.from(jsonString, 'utf8');

    const expected = protocol.render(jsonString);
    const fromBuffer = protocol.render(jsonBuffer);
    assert.deepEqual(fromBuffer, expected);

    const preparedFromBuffer = protocol.prepareState(jsonBuffer);
    assert.deepEqual(protocol.renderPrepared(preparedFromBuffer), expected);

    const streamChunks: string[] = [];
    protocol.renderStream(jsonBuffer, (chunk) => {
      streamChunks.push(chunk);
    });
    assert.equal(streamChunks.join(''), expected.toString('utf8'));

    assert.equal(
      protocol.renderPartial(jsonBuffer, 'index.html', '/', ''),
      protocol.renderPartial(jsonString, 'index.html', '/', ''),
    );
  });

  test('renders an immutable prepared state repeatedly', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const source = { name: 'Prepared', items: ['a', 'b'], show: true };
    const expected = protocol.render(source);
    const prepared = protocol.prepareState(source);
    source.name = 'Mutated';
    source.items.push('c');
    source.show = false;

    const first = protocol.renderPrepared(prepared);
    const second = protocol.renderPrepared(prepared);
    assert.ok(Buffer.isBuffer(first));
    assert.deepEqual(first, expected);
    assert.deepEqual(second, expected);
    assert.ok(first.toString('utf8').includes('Hello, Prepared!'));
    assert.throws(() => protocol.renderPrepared({} as PreparedState));
  });

  test('owns decoded state independently of source buffer mutations', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const state = { name: 'Cache', items: [], show: true };
    const initialHtml = protocol.render(state).toString('utf8');
    assert.ok(initialHtml.includes('<footer>Visible</footer>'));

    const offset = result.protocol.indexOf('Visible');
    assert.ok(offset >= 0);
    result.protocol.write('Altered', offset, 'utf8');

    const existingHtml = protocol.render(state).toString('utf8');
    assert.ok(existingHtml.includes('<footer>Visible</footer>'));

    const updatedHtml = new Protocol(result.protocol).render(state).toString('utf8');
    assert.ok(updatedHtml.includes('<footer>Altered</footer>'));
  });

  test('rejects an unknown protocol plugin at construction', () => {
    const result = build({ appDir });
    assert.throws(
      () => new Protocol(result.protocol, { plugin: '' }),
      /Unknown plugin/,
    );
  });
});

describe('renderStream', () => {
  test('streams chunks via callback', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const chunks: string[] = [];
    protocol.renderStream({ name: 'Stream', items: ['x'], show: false }, (chunk) => {
      chunks.push(chunk);
    });
    assert.ok(chunks.length > 0);
    assert.ok(chunks.join('').includes('Hello, Stream!'));
  });

  test('accepts callback return values', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const chunks: string[] = [];
    protocol.renderStream({ name: 'Return', items: [], show: false }, (chunk) => {
      chunks.push(chunk);
      return false;
    });
    assert.ok(chunks.join('').includes('Hello, Return!'));
  });

  test('propagates callback exceptions', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    assert.throws(
      () =>
        protocol.renderStream({ name: 'Throw', items: [], show: false }, () => {
          throw new Error('chunk callback failed');
        }),
      /chunk callback failed/,
    );
  });

  test('remains safe when chunk callback mutates input Buffer or re-enters render/renderStream', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    // Generate >32 KiB of rendered output so multiple 16 KiB chunks flush into JS.
    const items = Array.from({ length: 1500 }, (_, i) => `item-value-${i}-padding-text`);
    const sourceJson = JSON.stringify({ name: 'Outer', items, show: true });
    const expected = protocol.render(sourceJson).toString('utf8');

    const inputBuffer = Buffer.from(sourceJson, 'utf8');
    const chunks: string[] = [];
    let nestedRenderHtml = '';
    let nestedStreamHtml = '';
    protocol.renderStream(inputBuffer, (chunk) => {
      if (chunks.length === 0) {
        // Mutate the caller's Buffer mid-stream; Rust must not hold a live borrow into it.
        inputBuffer.fill(0x21);
        // Re-entrantly invoke render and renderStream on the same thread without RefCell panic.
        nestedRenderHtml = protocol
          .render({ name: 'NestedRender', items: ['n1'], show: false })
          .toString('utf8');
        const innerChunks: string[] = [];
        protocol.renderStream(
          Buffer.from(JSON.stringify({ name: 'NestedStream', items: ['n2'], show: false })),
          (inner) => {
            innerChunks.push(inner);
          },
        );
        nestedStreamHtml = innerChunks.join('');
      }
      chunks.push(chunk);
    });

    assert.ok(chunks.length >= 2, `expected multiple streamed chunks, got ${chunks.length}`);
    assert.equal(chunks.join(''), expected);
    assert.ok(nestedRenderHtml.includes('Hello, NestedRender!'));
    assert.ok(nestedStreamHtml.includes('Hello, NestedStream!'));
  });

  test('supports cross-realm Uint8Array and safely handles SharedArrayBuffer views', () => {
    const result = build({ appDir });
    const protocol = new Protocol(result.protocol);
    const json = JSON.stringify({ name: 'CrossRealm', items: ['a', 'b'], show: true });
    const expected = protocol.render(json).toString('utf8');

    // Cross-realm Uint8Array created in a separate node:vm context (`instanceof Uint8Array` is false).
    const crossRealmBytes = vm.runInNewContext(
      'new Uint8Array(source)',
      { source: Buffer.from(json, 'utf8') },
    ) as Uint8Array;
    assert.equal(crossRealmBytes instanceof Uint8Array, false);
    assert.equal(protocol.render(crossRealmBytes).toString('utf8'), expected);
    const prepared = protocol.prepareState(crossRealmBytes);
    assert.equal(protocol.renderPrepared(prepared).toString('utf8'), expected);

    // SharedArrayBuffer-backed Uint8Array is snapshotted at the JS boundary so Protocol remains safe.
    const utf8 = Buffer.from(json, 'utf8');
    const sab = new SharedArrayBuffer(utf8.byteLength);
    const sharedView = new Uint8Array(sab);
    sharedView.set(utf8);
    assert.equal(protocol.render(sharedView).toString('utf8'), expected);

    // Direct calls to the native addon must reject SharedArrayBuffer before forming a Rust slice.
    const addonPath = resolveNative('addon');
    assert.ok(addonPath, 'expected resolved native addon path');
    const require = createRequire(import.meta.url);
    const nativeAddon = (
      addonPath.endsWith('.node')
        ? require(addonPath)
        : (() => {
            const mod: { exports: unknown } = { exports: {} };
            process.dlopen(mod, addonPath);
            return mod.exports;
          })()
    ) as {
      Protocol: new (data: Buffer) => {
        render: (state: unknown, entry: string, path: string) => Buffer;
      };
    };
    const nativeProtocol = new nativeAddon.Protocol(result.protocol);
    assert.throws(
      () => nativeProtocol.render(sharedView, 'index.html', '/'),
      /SharedArrayBuffer/,
    );
  });
});

describe('renderStreaming', () => {
  test('streams semantic boundary chunks matching streamResponse and survives Buffer mutation and re-entrancy', () => {
    const protocol = new Protocol(
      build({ appDir, entry: 'index-stream.html', plugin: 'webui' }).protocol,
    );
    const state = {
      name: 'StreamPush',
      firstLabel: 'alpha',
      secondLabel: 'beta',
      items: ['alpha', 'beta'],
      show: true,
    };
    const json = JSON.stringify(state);
    const session = protocol.streamResponse({ entry: 'index-stream.html', requestPath: '/' });
    const expectedChunks: Buffer[] = [];
    let step = session.start(state);
    if (step.bytes.byteLength > 0) expectedChunks.push(step.bytes);
    while (!step.done) {
      step = step.boundary
        ? session.resume(step.boundary.instanceId, {})
        : session.advance();
      if (step.bytes.byteLength > 0) expectedChunks.push(step.bytes);
    }
    const expectedHtml = Buffer.concat(expectedChunks).toString('utf8');

    const inputBuffer = Buffer.from(json, 'utf8');
    const chunks: Buffer[] = [];
    let nestedHtml = '';
    protocol.renderStreaming(
      inputBuffer,
      (chunk) => {
        if (chunks.length === 0) {
          inputBuffer.fill(0x21);
          const innerChunks: Buffer[] = [];
          protocol.renderStreaming(
            { name: 'Inner', items: ['nested'], show: false },
            (inner) => innerChunks.push(inner),
            { entry: 'index-stream.html', requestPath: '/' },
          );
          nestedHtml = Buffer.concat(innerChunks).toString('utf8');
        }
        chunks.push(chunk);
      },
      { entry: 'index-stream.html', requestPath: '/' },
    );

    assert.ok(chunks.length >= 2, `expected semantic boundary flushes, got ${chunks.length}`);
    assert.equal(Buffer.concat(chunks).toString('utf8'), expectedHtml);
    assert.ok(nestedHtml.includes('Inner'));
  });

  test('propagates callback exceptions', () => {
    const protocol = new Protocol(
      build({ appDir, entry: 'index-stream.html', plugin: 'webui' }).protocol,
    );
    assert.throws(
      () =>
        protocol.renderStreaming(
          { name: 'Boom', items: [], show: false },
          () => {
            throw new Error('streaming push callback failed');
          },
          { entry: 'index-stream.html', requestPath: '/' },
        ),
      /streaming push callback failed/,
    );
  });
});

describe('streamResponse', () => {
  const streamOptions = { entry: 'index-stream.html', requestPath: '/' };

  function streamingProtocol(entry = 'index-stream.html'): Protocol {
    return new Protocol(
      build({ appDir, entry, plugin: 'webui' }).protocol,
    );
  }

  function boundaryOf(step: StreamStep): BoundaryDescriptor {
    assert.ok(step.boundary);
    return step.boundary;
  }

  test('discovers runtime boundary descriptors from start', () => {
    const session = streamingProtocol().streamResponse(streamOptions);
    const step = session.start({});
    const boundary = boundaryOf(step);

    assert.ok(Buffer.isBuffer(step.bytes));
    assert.equal(step.done, false);
    assert.equal(boundary.instanceId, 0);
    assert.equal(typeof boundary.declarationId, 'number');
    assert.equal(boundary.owner, 'index-stream.html');
    assert.equal(boundary.name, 'first');
    assert.equal(boundary.key, undefined);
  });

  test('resume stops at the checkpoint and advance discovers the next boundary', () => {
    const session = streamingProtocol().streamResponse(streamOptions);
    const start = session.start({});
    const first = boundaryOf(start);
    const resumedFirst = session.resume(first.instanceId, { firstLabel: 'alpha' });
    assert.ok(Buffer.isBuffer(resumedFirst.bytes));
    assert.equal(resumedFirst.done, false);
    assert.equal(resumedFirst.boundary, undefined);
    assert.match(resumedFirst.bytes.toString('utf8'), /alpha/);
    assert.doesNotMatch(resumedFirst.bytes.toString('utf8'), /second/);

    const next = session.advance();
    const second = boundaryOf(next);

    assert.ok(Buffer.isBuffer(next.bytes));
    assert.equal(next.done, false);
    assert.equal(second.instanceId, 1);
    assert.equal(second.name, 'second');
    assert.match(next.bytes.toString('utf8'), /between/);
    assert.doesNotMatch(next.bytes.toString('utf8'), /beta/);

    const resumedSecond = session.resume(second.instanceId, { secondLabel: 'beta' });
    assert.ok(Buffer.isBuffer(resumedSecond.bytes));
    assert.equal(resumedSecond.done, false);
    assert.equal(resumedSecond.boundary, undefined);
    assert.match(resumedSecond.bytes.toString('utf8'), /beta/);
    assert.doesNotMatch(resumedSecond.bytes.toString('utf8'), /<\/html>/);

    const done = session.advance();
    assert.ok(Buffer.isBuffer(done.bytes));
    assert.equal(done.done, true);
    assert.equal(done.boundary, undefined);

    const html = Buffer.concat([
      start.bytes,
      resumedFirst.bytes,
      next.bytes,
      resumedSecond.bytes,
      done.bytes,
    ]).toString('utf8');
    assert.ok(html.includes('<!DOCTYPE html>'));
    assert.ok(html.includes('alpha'));
    assert.ok(html.includes('beta'));
    assert.equal(html.match(/class="item"/g)?.length, 2);
    assert.ok(html.includes('</html>'));
  });

  test('preserves string and number keys on static sibling occurrences', () => {
    const entry = 'index-stream-keys.html';
    const session = streamingProtocol(entry).streamResponse({
      entry,
      requestPath: '/',
    });
    const state = {
      stringId: 'alpha',
      firstLabel: 'first',
      numberId: 20,
      secondLabel: 'second',
    };

    const start = session.start(state);
    const first = boundaryOf(start);
    assert.equal(first.key, 'alpha');

    const resumedFirst = session.resume(first.instanceId, state);
    assert.equal(resumedFirst.done, false);
    assert.equal(resumedFirst.boundary, undefined);
    assert.doesNotMatch(resumedFirst.bytes.toString('utf8'), /between/);

    const next = session.advance();
    const second = boundaryOf(next);
    assert.equal(second.instanceId, 1);
    assert.notEqual(second.declarationId, first.declarationId);
    assert.equal(second.key, 20);
    assert.match(next.bytes.toString('utf8'), /between/);

    const resumedSecond = session.resume(second.instanceId, state);
    assert.equal(resumedSecond.done, false);
    assert.equal(resumedSecond.boundary, undefined);
    assert.doesNotMatch(resumedSecond.bytes.toString('utf8'), /tail/);
    const done = session.advance();
    assert.equal(done.done, true);
    assert.match(done.bytes.toString('utf8'), /tail/);
  });

  test('updates a committed updatable occurrence', () => {
    const session = streamingProtocol().streamResponse(streamOptions);
    const start = session.start({});
    const first = boundaryOf(start);
    const resumed = session.resume(
      first.instanceId,
      { firstLabel: 'alpha' },
      'updatable',
    );
    assert.equal(resumed.done, false);
    assert.equal(resumed.boundary, undefined);
    const update = session.update(first.instanceId, {
      firstLabel: 'alpha-2',
    });

    assert.ok(Buffer.isBuffer(update));
    assert.match(update.toString('utf8'), /alpha-2/);

    const next = session.advance();
    const second = boundaryOf(next);
    const resumedSecond = session.resume(second.instanceId, { secondLabel: 'beta' });
    assert.equal(resumedSecond.done, false);
    assert.equal(resumedSecond.boundary, undefined);
    const done = session.advance();
    assert.equal(done.done, true);
  });

  test('advance defers pending boundaries and resume/resumeCurrent resolve out of order', () => {
    const session = streamingProtocol().streamResponse(streamOptions);
    assert.throws(
      () => session.advance(),
      /start must be called before this operation/,
    );

    const start = session.start({ firstLabel: 'alpha', secondLabel: 'beta' });
    const first = boundaryOf(start);
    assert.equal(first.deferrable, true);

    const afterFirst = session.advance();
    assert.equal(session.deferredCount(), 1);
    assert.match(afterFirst.bytes.toString('utf8'), /<\?marker name="wb0">/);
    const second = boundaryOf(afterFirst);
    assert.equal(second.name, 'second');

    const atBodyEnd = session.advance();
    assert.equal(atBodyEnd.done, false);
    assert.equal(atBodyEnd.boundary, undefined);
    assert.equal(session.deferredCount(), 2);
    assert.match(atBodyEnd.bytes.toString('utf8'), /<\?marker name="wb1">/);

    assert.throws(
      () => session.advance(),
      /deferred boundary/,
    );

    // Resolve second BEFORE first using resumeCurrent(), then first via resume().
    const patch1 = session.resumeCurrent(second.instanceId);
    assert.equal(patch1.done, false);
    assert.match(patch1.bytes.toString('utf8'), /<template for="wb1">.*beta.*<\/template>/s);
    assert.equal(session.deferredCount(), 1);

    const patch0 = session.resume(first.instanceId, { firstLabel: 'ALPHA' });
    assert.equal(patch0.done, false);
    assert.match(patch0.bytes.toString('utf8'), /<template for="wb0">.*ALPHA.*<\/template>/s);
    assert.equal(session.deferredCount(), 0);

    const done = session.advance();
    assert.equal(done.done, true);
    assert.match(done.bytes.toString('utf8'), /<\/body><\/html>/);
  });

  test('routed Light-DOM shell + outlet + deferred boundaries stream B -> C -> A', () => {
    const dir = mkdtempSync(join(tmpdir(), 'webui-light-routed-dpu-'));
    try {
      writeFileSync(
        join(dir, 'index.html'),
        '<!doctype html><html><head><title>Routed</title></head><body>' +
          '<route path="/" component="app-shell">' +
          '<route path="/" component="home-page" exact></route>' +
          '<route path="/about" component="about-page" exact></route>' +
          '</route></body></html>',
      );
      writeFileSync(
        join(dir, 'app-shell.html'),
        '<div class="shell"><header>{{appTitle}}</header><main><outlet /></main><footer>{{footerText}}</footer></div>',
      );
      writeFileSync(join(dir, 'app-shell.ts'), 'export {};');
      writeFileSync(
        join(dir, 'home-page.html'),
        '<section><h2>{{heading}}</h2>' +
          '<boundary name="slot-a" defer><fallback><p>Wait A</p></fallback><slot-card></slot-card></boundary>' +
          '<boundary name="slot-b" defer><fallback><p>Wait B</p></fallback><slot-card></slot-card></boundary>' +
          '<boundary name="slot-c" defer><fallback><p>Wait C</p></fallback><p>{{noteText}}</p></boundary>' +
          '</section>',
      );
      writeFileSync(join(dir, 'home-page.ts'), 'export {};');
      writeFileSync(join(dir, 'about-page.html'), '<article>About</article>');
      writeFileSync(join(dir, 'about-page.ts'), 'export {};');
      writeFileSync(join(dir, 'slot-card.html'), '<article>{{cardLabel}}</article>');
      writeFileSync(join(dir, 'slot-card.ts'), 'export {};');

      const compiled = build({ appDir: dir, dom: 'light', css: 'link', plugin: 'webui' });
      const nodeProto = new Protocol(compiled.protocol, { plugin: 'webui' });

      const shellState = { appTitle: 'Workspace', footerText: 'Ready', heading: 'Home' };
      const stateB = { cardLabel: 'Card B' };
      const stateC = { noteText: 'Note C' };
      const stateA = { cardLabel: 'Card A' };

      const nodeSession = nodeProto.streamResponse({ entry: 'index.html', requestPath: '/', nonce: 'parity-n' });
      const nodeSteps: Buffer[] = [];
      const s0 = nodeSession.start(shellState);
      assert.equal(boundaryOf(s0).deferrable, true);
      nodeSteps.push(s0.bytes);
      const s1 = nodeSession.advance();
      assert.equal(boundaryOf(s1).deferrable, true);
      nodeSteps.push(s1.bytes);
      const s2 = nodeSession.advance();
      assert.equal(boundaryOf(s2).deferrable, true);
      nodeSteps.push(s2.bytes);
      const s3 = nodeSession.advance();
      assert.equal(s3.done, false);
      assert.equal(s3.boundary, undefined);
      assert.equal(nodeSession.deferredCount(), 3);
      nodeSteps.push(s3.bytes);

      // Out-of-order: B (1) -> C (2) -> A (0)
      nodeSteps.push(nodeSession.resume(1, stateB, 'final').bytes);
      nodeSteps.push(nodeSession.resume(2, stateC, 'final').bytes);
      nodeSteps.push(nodeSession.resume(0, stateA, 'final').bytes);
      const done = nodeSession.advance();
      assert.equal(done.done, true);
      nodeSteps.push(done.bytes);

      const shellTail = nodeSteps[3].toString('utf8');
      assert.match(shellTail, /"pendingDeferred":3/);
      const appShellSpanPos = shellTail.indexOf('[1,3,0,');
      assert.ok(appShellSpanPos >= 0, 'app-shell span completion must appear');
      assert.ok(!shellTail.slice(appShellSpanPos).includes('pendingDeferred'));
      assert.match(nodeSteps[4].toString('utf8'), /<template for="wb1">.*"enclosingSpanInstanceId":1/s);
      assert.match(nodeSteps[5].toString('utf8'), /<template for="wb2">.*"enclosingSpanInstanceId":1/s);
      assert.match(nodeSteps[6].toString('utf8'), /<template for="wb0">.*"enclosingSpanInstanceId":1/s);

      // Non-boundary sibling route `/about` under app-shell's outlet streams without signal errors.
      const aboutSession = nodeProto.streamResponse({ entry: 'index.html', requestPath: '/about' });
      const aboutStep = aboutSession.start({ appTitle: 'About', footerText: 'Ready' });
      assert.equal(aboutStep.done, true);
      assert.match(aboutStep.bytes.toString('utf8'), /<about-page data-ws><article>About<\/article><\/about-page>/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test('start completes a boundary-free document', () => {
    const entry = 'index-stream-empty.html';
    const session = streamingProtocol(entry).streamResponse({
      entry,
      requestPath: '/',
    });
    const done = session.start({});

    assert.ok(Buffer.isBuffer(done.bytes));
    assert.equal(done.done, true);
    assert.equal(done.boundary, undefined);
    assert.match(done.bytes.toString('utf8'), /boundary-free/);
    assert.ok(done.bytes.toString('utf8').includes('</html>'));
  });

  test('does not expose legacy wrapper members', () => {
    const session = streamingProtocol().streamResponse(streamOptions);
    const members = session as unknown as Record<string, unknown>;
    assert.equal(members.boundary, undefined);
    assert.equal(members.boundaryCount, undefined);
    assert.equal(members.finished, undefined);
    assert.equal(members.writeShell, undefined);
    assert.equal(members.writeBoundary, undefined);
    assert.equal(members.finish, undefined);
  });

  test('accepts UTF-8 Buffer and Uint8Array state inputs in start, resume, and update', () => {
    const expectedSession = streamingProtocol().streamResponse(streamOptions);
    const expectedStart = expectedSession.start({});
    const expectedFirst = boundaryOf(expectedStart);
    const expectedResume1 = expectedSession.resume(
      expectedFirst.instanceId,
      { firstLabel: 'alpha' },
      'updatable',
    );
    const expectedUpdate = expectedSession.update(expectedFirst.instanceId, {
      firstLabel: 'alpha-2',
    });
    const expectedAdv1 = expectedSession.advance();
    const expectedSecond = boundaryOf(expectedAdv1);
    const expectedResume2 = expectedSession.resume(expectedSecond.instanceId, {
      secondLabel: 'beta',
    });
    const expectedDone = expectedSession.advance();

    const byteSession = streamingProtocol().streamResponse(streamOptions);
    const enc = (obj: object) => new TextEncoder().encode(JSON.stringify(obj));
    const byteStart = byteSession.start(Buffer.from('{}', 'utf8'));
    const byteFirst = boundaryOf(byteStart);
    assert.equal(byteStart.bytes.toString('utf8'), expectedStart.bytes.toString('utf8'));
    const byteResume1 = byteSession.resume(
      byteFirst.instanceId,
      enc({ firstLabel: 'alpha' }),
      'updatable',
    );
    assert.equal(byteResume1.bytes.toString('utf8'), expectedResume1.bytes.toString('utf8'));
    const byteUpdate = byteSession.update(
      byteFirst.instanceId,
      Buffer.from(JSON.stringify({ firstLabel: 'alpha-2' }), 'utf8'),
    );
    assert.equal(byteUpdate.toString('utf8'), expectedUpdate.toString('utf8'));
    const byteAdv1 = byteSession.advance();
    const byteSecond = boundaryOf(byteAdv1);
    const byteResume2 = byteSession.resume(
      byteSecond.instanceId,
      enc({ secondLabel: 'beta' }),
    );
    assert.equal(byteResume2.bytes.toString('utf8'), expectedResume2.bytes.toString('utf8'));
    const byteDone = byteSession.advance();
    assert.equal(byteDone.done, true);
    assert.equal(byteDone.bytes.toString('utf8'), expectedDone.bytes.toString('utf8'));
  });

  test('accepts PreparedState in start/resume and supports resumeCurrent with byte-identical output', () => {
    const protocol = streamingProtocol();
    const initialState = { firstLabel: 'alpha', secondLabel: 'beta' };
    const updatedSecond = { secondLabel: 'beta-updated' };

    const expected = protocol.streamResponse(streamOptions);
    const eStart = expected.start(initialState);
    const eFirst = boundaryOf(eStart);
    const eResume1 = expected.resume(eFirst.instanceId, initialState, 'final');
    const eAdv1 = expected.advance();
    const eSecond = boundaryOf(eAdv1);
    const eResume2 = expected.resume(eSecond.instanceId, updatedSecond, 'final');
    const eDone = expected.advance();

    const preparedInitial = protocol.prepareState(initialState);
    const preparedSecond = protocol.prepareState(updatedSecond);
    const session = protocol.streamResponse(streamOptions);

    const pStart = session.start(preparedInitial);
    const pFirst = boundaryOf(pStart);
    assert.equal(pStart.bytes.toString('utf8'), eStart.bytes.toString('utf8'));

    const pResume1 = session.resumeCurrent(pFirst.instanceId, 'final');
    assert.equal(pResume1.bytes.toString('utf8'), eResume1.bytes.toString('utf8'));

    const pAdv1 = session.advance();
    const pSecond = boundaryOf(pAdv1);
    assert.equal(pAdv1.bytes.toString('utf8'), eAdv1.bytes.toString('utf8'));

    const pResume2 = session.resume(pSecond.instanceId, preparedSecond, 'final');
    assert.equal(pResume2.bytes.toString('utf8'), eResume2.bytes.toString('utf8'));

    const pDone = session.advance();
    assert.equal(pDone.done, true);
    assert.equal(pDone.bytes.toString('utf8'), eDone.bytes.toString('utf8'));
  });

  test('enforces nominal PreparedState identity on renderPrepared and streaming APIs', () => {
    const protocol = streamingProtocol();
    const prepared = protocol.prepareState({ firstLabel: 'ok' });
    const session = protocol.streamResponse(streamOptions);

    // PreparedState is a nominal native class that JS cannot directly construct.
    const PreparedCtor = (prepared as unknown as { constructor: new () => unknown }).constructor;
    assert.equal(PreparedCtor.name, 'PreparedState');
    assert.throws(() => new PreparedCtor());

    // Passing plain values or other native wrapper objects to renderPrepared must fail.
    assert.throws(() => protocol.renderPrepared({} as unknown as typeof prepared));
    assert.throws(() => protocol.renderPrepared('{"firstLabel":"ok"}' as unknown as typeof prepared));
    assert.throws(() => protocol.renderPrepared(protocol as unknown as typeof prepared));
    assert.throws(() => protocol.renderPrepared(session as unknown as typeof prepared));
    assert.throws(() =>
      protocol.renderPreparedWithPatch({} as unknown as typeof prepared, { firstLabel: 'x' }),
    );
  });

  test('renderPreparedWithPatch overlays top-level keys with byte-identical parity to render', () => {
    const protocol = new Protocol(
      build({ appDir, plugin: 'webui' }).protocol,
      { plugin: 'webui' },
    );
    const baseState = {
      title: 'Base Title',
      greeting: 'Hello',
      items: [
        { id: 1, name: 'Alpha', done: true },
        { id: 2, name: 'Beta', done: false },
      ],
    };
    const patchObj = { title: 'Patched Title', extraKey: 'added' };
    const mergedState = { ...baseState, ...patchObj };
    const expected = protocol.render(mergedState).toString('utf8');
    const prepared = protocol.prepareState(baseState);

    assert.equal(protocol.renderPreparedWithPatch(prepared, patchObj).toString('utf8'), expected);
    assert.equal(
      protocol.renderPreparedWithPatch(prepared, JSON.stringify(patchObj)).toString('utf8'),
      expected,
    );
    assert.equal(
      protocol
        .renderPreparedWithPatch(prepared, Buffer.from(JSON.stringify(patchObj), 'utf8'))
        .toString('utf8'),
      expected,
    );
    // Empty patch matches renderPrepared byte-for-byte.
    assert.equal(
      protocol.renderPreparedWithPatch(prepared, {}).toString('utf8'),
      protocol.renderPrepared(prepared).toString('utf8'),
    );
    // Base snapshot stays immutable across patched renders.
    assert.equal(
      protocol.renderPrepared(prepared).toString('utf8'),
      protocol.render(baseState).toString('utf8'),
    );
    // Non-object patches are rejected explicitly.
    assert.throws(
      () => protocol.renderPreparedWithPatch(prepared, '[1,2,3]'),
      /patch must be a JSON object/i,
    );
  });

  test('renders top-level numeric 1 -> 1.0 and 1.0 -> 1 updates during streaming resume', () => {
    const protocol = streamingProtocol();
    const session = protocol.streamResponse(streamOptions);

    const start = session.start('{"firstLabel":1,"secondLabel":1.0}');
    const first = boundaryOf(start);
    const resumedFirst = session.resume(first.instanceId, '{"firstLabel":1.0}');
    const firstHtml = resumedFirst.bytes.toString('utf8');
    assert.ok(firstHtml.includes('<p class="item">1.0</p>'), firstHtml);
    assert.ok(firstHtml.includes('"firstLabel":1.0'), firstHtml);

    const next = session.advance();
    const second = boundaryOf(next);
    const resumedSecond = session.resume(second.instanceId, '{"secondLabel":1}');
    const secondHtml = resumedSecond.bytes.toString('utf8');
    assert.ok(secondHtml.includes('<p class="item">1</p>'), secondHtml);
    assert.ok(secondHtml.includes('"secondLabel":1'), secondHtml);
    assert.ok(!secondHtml.includes('"secondLabel":1.0'), secondHtml);

    assert.equal(session.advance().done, true);
  });

  test('validates boundary mode before parsing resume JSON state', () => {
    const protocol = streamingProtocol();
    const session = protocol.streamResponse(streamOptions);
    const first = boundaryOf(session.start({ firstLabel: 'alpha' }));

    assert.throws(
      () => session.resume(first.instanceId, '{not-valid-json', 'invalid-mode' as 'final'),
      /final.*updatable|boundary mode|invalid-mode/i,
    );
  });

  test('preserves stateRef=0 on unchanged nested scalar intermediate event paths and detects .length changes', () => {
    const directory = mkdtempSync(join(tmpdir(), 'webui-stream-event-scalar-'));
    try {
      writeFileSync(
        join(directory, 'index.html'),
        '<html><head></head><body>' +
          '<boundary name="b0"><scalar-island></scalar-island></boundary>' +
          '<boundary name="b1"><scalar-island></scalar-island></boundary>' +
          '</body></html>',
      );
      writeFileSync(
        join(directory, 'scalar-island.html'),
        '<button @click="{open(selection.a.b)}">Go</button>',
      );
      writeFileSync(
        join(directory, 'scalar-island.ts'),
        'import { WebUIElement } from "@microsoft/webui-framework";\n' +
          'export class ScalarIsland extends WebUIElement { open(_v: unknown) {} }\n' +
          'ScalarIsland.define("scalar-island");\n',
      );

      const compiled = build({ appDir: directory, plugin: 'webui' });
      const protocol = new Protocol(compiled.protocol, { plugin: 'webui' });
      const session = protocol.streamResponse({ entry: 'index.html', requestPath: '/' });

      const start = session.start({ selection: { a: 42 }, other: 1 });
      const b0 = boundaryOf(start);
      const r0 = session.resume(b0.instanceId, { selection: { a: 42 }, other: 2 });
      const adv0 = session.advance();
      const b1 = boundaryOf(adv0);
      const r1 = session.resume(b1.instanceId, { selection: { a: false }, other: 3 });
      const done = session.advance();
      assert.equal(done.done, true);

      const html = Buffer.concat([
        start.bytes,
        r0.bytes,
        adv0.bytes,
        r1.bytes,
        done.bytes,
      ]).toString('utf8');
      assert.ok(html.includes('"stateRef":0'), html);

      // Terminal `.length` on a String scalar must detect length changes instead of reusing stateRef=0.
      writeFileSync(
        join(directory, 'scalar-island.html'),
        '<button @click="{open(selection.a.length)}">Go</button>',
      );
      const lenCompiled = build({ appDir: directory, plugin: 'webui' });
      const lenProtocol = new Protocol(lenCompiled.protocol, { plugin: 'webui' });
      const lenSession = lenProtocol.streamResponse({ entry: 'index.html', requestPath: '/' });

      const lStart = lenSession.start({ selection: { a: 'abc' } });
      const lb0 = boundaryOf(lStart);
      const lr0 = lenSession.resume(lb0.instanceId, { selection: { a: 'abc' } });
      const lAdv0 = lenSession.advance();
      const lb1 = boundaryOf(lAdv0);
      const lr1 = lenSession.resume(lb1.instanceId, { selection: { a: 'abcd' } });
      const lDone = lenSession.advance();
      assert.equal(lDone.done, true);

      const lenHtml = Buffer.concat([
        lStart.bytes,
        lr0.bytes,
        lAdv0.bytes,
        lr1.bytes,
        lDone.bytes,
      ]).toString('utf8');
      assert.ok(!lenHtml.includes('"stateRef":0'), lenHtml);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });
});

describe('streamResponse over node:http', () => {
  const streamOptions = { entry: 'index-stream.html', requestPath: '/' };

  /**
   * Proves the property the session API exists for: an in-process Node server
   * can hand bytes to the client while it is still producing the rest of the
   * body.
   *
   * The synchronisation is a barrier rather than a timer, so the test cannot
   * pass by accident. The server blocks after the first boundary until the
   * client confirms it received it; if anything buffered the response, that
   * handshake could never complete and the test would time out instead of
   * silently asserting nothing.
   */
  test('delivers early boundaries to a real client before the response ends', async () => {
    const protocol = new Protocol(
      build({ appDir, entry: 'index-stream.html', plugin: 'webui' }).protocol,
    );

    let releaseServer: () => void = () => {};
    const clientSawFirstBoundary = new Promise<void>((resolvePromise) => {
      releaseServer = resolvePromise;
    });

    let serverError: unknown;
    const server = createServer((_request, response) => {
      void (async () => {
        const session = protocol.streamResponse(streamOptions);

        response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        let step = session.start({});
        await write(response, step.bytes);
        assert.ok(step.boundary);
        step = session.resume(step.boundary.instanceId, { firstLabel: 'alpha' });
        await write(response, step.bytes);
        assert.equal(step.done, false);
        assert.equal(step.boundary, undefined);

        // Only reached if the client already has the bytes above.
        await clientSawFirstBoundary;

        step = session.advance();
        assert.ok(step.boundary);
        await write(response, step.bytes);
        step = session.resume(step.boundary.instanceId, { secondLabel: 'beta' });
        assert.equal(step.done, false);
        assert.equal(step.boundary, undefined);
        await write(response, step.bytes);
        step = session.advance();
        assert.equal(step.done, true);
        response.end(step.bytes);
      })().catch((error: unknown) => {
        serverError = error;
        response.destroy();
        releaseServer();
      });
    });

    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const { port } = server.address() as AddressInfo;

    try {
      const response = await new Promise<IncomingMessage>((resolvePromise, rejectPromise) => {
        get({ host: '127.0.0.1', port, path: '/' }, resolvePromise).on('error', rejectPromise);
      });
      response.setEncoding('utf8');

      let received = '';
      let released = false;
      let sawTailBeforeRelease = false;
      for await (const chunk of response) {
        received += chunk;
        if (!released && received.includes('alpha')) {
          // Latched: sampled exactly once, on the read that first sees the head.
          sawTailBeforeRelease = received.includes('beta');
          released = true;
          releaseServer();
        }
      }

      assert.equal(serverError, undefined);
      // The tail arrived only after the client acknowledged the head.
      assert.equal(sawTailBeforeRelease, false);
      assert.ok(received.includes('alpha'));
      assert.ok(received.includes('between'));
      assert.ok(received.includes('beta'));
      assert.ok(received.includes('</html>'));
    } finally {
      server.close();
      await once(server, 'close');
    }
  });

  /** Mirrors the host write helper the Node example documents. */
  async function write(response: ServerResponse, chunk: Buffer): Promise<void> {
    if (response.write(chunk)) return;
    // An aborted client never emits 'drain', and surfaces as 'close', not
    // 'error', so a bare drain wait would hang this test forever.
    await new Promise<void>((ok, fail) => {
      const done = (error?: Error): void => {
        response.off('drain', onDrain);
        response.off('close', onClose);
        if (error) fail(error);
        else ok();
      };
      const onDrain = (): void => done();
      const onClose = (): void => done(new Error('client disconnected'));
      response.once('drain', onDrain);
      response.once('close', onClose);
    });
  }
});

describe('lazy template packs', () => {
  test('emits content-addressed packs that closed regions reference from SSR metadata', () => {
    const directory = mkdtempSync(join(tmpdir(), 'webui-lazy-'));
    try {
      writeFileSync(join(directory, 'index.html'), '<html><head></head><body><test-owner></test-owner></body></html>');
      writeFileSync(join(directory, 'test-owner.html'), `
        <h1>Owner</h1>
        <if condition="show" lazy="idle">
          <h2>Inline lazy body</h2><p>{{message}}</p>
          <for each="item in items"><span>{{item}}</span></for>
        </if>
      `);
      const result = build({ appDir: directory, plugin: 'webui', assetBase: '/static/' });
      assert.equal(result.lazyPackFiles.length, 1);
      const [{ fileName, content, path, region, owner, trigger, hash, bytes, brotliBytes, scripts, stylesheets }] =
        result.lazyPackFiles;
      assert.match(fileName, /^test-owner\.[0-9a-f]{16}\.json$/);
      assert.equal(path, `_webui/packs/${fileName}`);
      assert.equal(region, 'test-owner::lazy:@0');
      assert.equal(owner, 'test-owner');
      assert.equal(trigger, 'idle');
      assert.ok(fileName.includes(`.${hash}.`));
      assert.equal(bytes, Buffer.byteLength(content));
      assert.equal(brotliBytes, undefined, 'brotli sizes are measured only for a metafile');
      assert.deepEqual(scripts, []);
      assert.deepEqual(stylesheets, [], 'an unstyled region loads no stylesheets');
      assert.match(result.lazyScriptsModule?.content ?? '', /_rls\(\{\n\}\);/);
      const pack = JSON.parse(content) as Record<string, unknown>;
      assert.equal(pack.type, 'webui-pack');
      assert.equal(pack.version, 1);
      assert.equal(pack.fragment, 'test-owner::lazy:@0');
      assert.equal(pack.state, undefined);
      assert.ok(String(JSON.stringify(pack.templates)).includes('Inline lazy body'));

      const protocol = new Protocol(result.protocol, { plugin: 'webui' });
      const closed = protocol.render({ show: false, message: 'Hidden', items: [] }).toString('utf8');
      assert.ok(!closed.includes('Inline lazy body'));
      assert.ok(!closed.includes('"templates":'));
      assert.ok(closed.includes('"assetBase":"/static/"'));
      // Bundlers can read the base before the runtime starts.
      assert.ok(closed.includes('<meta name="webui-asset-base" content="&#x2F;static&#x2F;">'));
      const open = protocol.render({ show: true, message: 'Fresh', items: [1, 2] }).toString('utf8');
      assert.ok(open.includes('Inline lazy body'));
      assert.ok(open.includes('Fresh'));

      const cdn = protocol
        .render({
          show: false,
          message: 'Hidden',
          items: [],
          $webui: { assetBase: 'https://cdn.example.com/b42/' },
        })
        .toString('utf8');
      assert.ok(cdn.includes('"assetBase":"https://cdn.example.com/b42/"'));
      assert.ok(!cdn.includes('"assetBase":"/static/"'));
      assert.ok(
        cdn.includes(
          '<meta name="webui-asset-base" content="https:&#x2F;&#x2F;cdn.example.com&#x2F;b42&#x2F;">',
        ),
      );
      assert.ok(!cdn.includes('$webui'));
      assert.throws(
        () => protocol.render({ $webui: { assetBase: 'https://cdn.example.com/b42' } }),
        /\$webui\.assetBase/,
      );
      assert.throws(
        () => build({ appDir: directory, plugin: 'webui', assetBase: 'packs' }),
        /invalid asset base "packs"/,
      );
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  test('generates lazy.webui.js and reports packs in the metafile', async () => {
    const directory = mkdtempSync(join(tmpdir(), 'webui-lazy-scripts-'));
    try {
      writeFileSync(join(directory, 'index.html'), '<html><head></head><body><app-shell></app-shell></body></html>');
      writeFileSync(
        join(directory, 'app-shell.html'),
        '<if condition="open" lazy><settings-panel></settings-panel>' +
          '<if condition="advanced" lazy="demand"><theme-picker></theme-picker></if></if>',
      );
      writeFileSync(join(directory, 'settings-panel.html'), '<p>Settings</p>');
      writeFileSync(join(directory, 'settings-panel.ts'), 'export {};');
      writeFileSync(join(directory, 'settings-panel.css'), 'p { margin: 0; }');
      writeFileSync(join(directory, 'theme-picker.html'), '<select></select>');
      writeFileSync(join(directory, 'theme-picker.js'), 'export {};');

      const modulesOut = join(directory, '.webui');
      const result = build({ appDir: directory, plugin: 'webui', modulesOut, metafile: true });
      assert.equal(result.lazyScriptsModule?.fileName, 'lazy.webui.js');
      assert.deepEqual(result.lazyScriptsModule?.declaration, {
        fileName: 'lazy.webui.d.ts',
        content: '// Generated by WebUI. Do not edit.\nexport {};\n',
      });
      assert.equal(
        result.lazyScriptsModule?.content,
        [
          '// Generated by WebUI. Do not edit.',
          "import { _rls } from '@microsoft/webui-framework/aot-runtime.js';",
          '',
          'const _s = {',
          '  "settings-panel": () => import("../settings-panel.ts"),',
          '  "theme-picker": () => import("../theme-picker.js"),',
          '};',
          '_rls({',
          '  "app-shell::lazy:@0": [_s["settings-panel"]],',
          '  "app-shell::lazy:@1": [_s["theme-picker"]],',
          '});',
          '',
        ].join('\n'),
      );

      const packs = new Map(result.lazyPackFiles.map(pack => [pack.region, pack]));
      assert.deepEqual(packs.get('app-shell::lazy:@0')?.scripts, ['../settings-panel.ts']);
      assert.equal(packs.get('app-shell::lazy:@1')?.trigger, 'demand');
      // The report lists the stylesheets each region loads, for precaching.
      assert.deepEqual(packs.get('app-shell::lazy:@0')?.stylesheets, ['settings-panel.css']);
      assert.deepEqual(packs.get('app-shell::lazy:@1')?.stylesheets, []);
      // Closed lazy regions omit both body markup and stylesheet links during SSR.
      const html = new Protocol(result.protocol, { plugin: 'webui' })
        .render({ open: false })
        .toString('utf8');
      assert.ok(!html.includes('"templates":'), html);
      assert.ok(!html.includes('href="settings-panel.css"'), html);
      assert.ok(result.metafile);
      const metafile = JSON.parse(result.metafile) as Metafile & {
        lazyPacks: Array<Record<string, unknown>>;
      };
      assert.deepEqual(metafile.inputs, {});
      assert.deepEqual(metafile.outputs, {});
      assert.equal(metafile.lazyPacks.length, 2);
      for (const entry of metafile.lazyPacks) {
        const pack = packs.get(String(entry.region));
        assert.ok(pack);
        assert.deepEqual(entry, {
          path: pack.path,
          region: pack.region,
          owner: 'app-shell',
          trigger: pack.trigger,
          bytes: pack.bytes,
          brotliBytes: pack.brotliBytes,
          hash: pack.hash,
          scripts: pack.scripts,
          stylesheets: pack.stylesheets,
        });
        assert.ok((pack.brotliBytes ?? 0) > 0 && (pack.brotliBytes ?? 0) < pack.bytes);
      }
      // The pack report stays compatible with esbuild metafile tooling.
      assert.equal(typeof (await analyzeMetafile(metafile)), 'string');

      // Style packs carry CSS text, so they report no stylesheets.
      const inline = build({ appDir: directory, plugin: 'webui', css: 'style', metafile: true });
      assert.ok(inline.lazyPackFiles.every(pack => pack.stylesheets.length === 0));
      assert.ok(inline.metafile);
      const inlineReport = JSON.parse(inline.metafile) as {
        lazyPacks: Array<Record<string, unknown>>;
      };
      assert.equal(inlineReport.lazyPacks.length, 2);
      for (const entry of inlineReport.lazyPacks) {
        assert.deepEqual(entry.stylesheets, []);
      }

      const mapped = build({
        appDir: directory,
        plugin: 'webui',
        componentModules: { 'settings-panel': '@contoso/settings/panel.js', 'unknown-card': './unknown.js' },
      });
      assert.match(
        mapped.lazyScriptsModule?.content ?? '',
        /"settings-panel": \(\) => import\("@contoso\/settings\/panel\.js"\),/,
      );
      assert.match(
        mapped.lazyScriptsModule?.content ?? '',
        /"theme-picker": \(\) => import\("\.\/theme-picker\.js"\),/,
      );
      assert.ok(mapped.warnings.some(warning => warning.includes('unknown-component-module')));
      assert.throws(
        () => build({ appDir: directory, plugin: 'webui', componentModules: { 'settings-panel': '' } }),
        /invalid-component-module/,
      );
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });
});

describe('renderPartial', () => {
  test('retains full state when the component source cannot prove a state surface', () => {
    const result = build({ appDir, entry: 'index3.html', plugin: 'webui' });
    const protocol = new Protocol(result.protocol, { plugin: 'webui' });
    const json = protocol.renderPartial(
      '{"name":"Partial","serverOnly":"drop"}',
      'index3.html',
      '/',
      '',
    );
    const parsed = JSON.parse(json);
    assert.equal(parsed.state.name, 'Partial');
    assert.equal(parsed.state.serverOnly, 'drop');
  });
});

test('an independent esbuild bundle gets projected SSR and navigation state without a manifest', async () => {
  // Resolve the real framework package through the existing delivery workspace.
  const directory = mkdtempSync(resolve(process.cwd(), '..', 'webui-delivery', '.tmp-source-projection-'));
  try {
    writeFileSync(join(directory, 'index.html'), `
      <html><head></head><body>
        <route path="/" component="client-card" exact />
        <script type="module" src="/browser.js"></script>
      </body></html>
    `);
    writeFileSync(join(directory, 'client-card.html'), '<h1>{{title}}</h1><button @click="{increment()}">{{count}}</button>');
    writeFileSync(join(directory, 'client-card.ts'), `
      import { WebUIElement, observable } from '@microsoft/webui-framework';
      class Card extends WebUIElement {
        @observable count = 0;
        increment() { this.count += 1; }
      }
      Card.define('client-card');
    `);
    writeFileSync(join(directory, 'entry.ts'), `
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import './client-card.js';
      startRuntime();
    `);
    await bundle({
      absWorkingDir: directory,
      entryPoints: ['entry.ts'],
      outfile: 'dist/browser.js',
      format: 'esm',
      platform: 'browser',
      bundle: true,
      tsconfigRaw: { compilerOptions: { experimentalDecorators: true, useDefineForClassFields: false } },
    });
    const browserFile = join(directory, 'dist', 'browser.js');
    const before = readFileSync(browserFile);
    assert.match(before.toString(), /client-card/);

    const compiled = build({ appDir: directory, plugin: 'webui' });
    assert.deepEqual(compiled.warnings, []);
    const protocol = new Protocol(compiled.protocol, { plugin: 'webui' });
    const state = { count: 4, title: 'Server-rendered title', unrelated: [1, 2, 3] };
    const html = protocol.render(state).toString();
    assert.match(html, /<h1>.*Server-rendered title/);
    assert.match(html, /"state":\{"count":4\}/);
    assert.doesNotMatch(html, /modulepreload|unrelated/);
    assert.deepEqual(JSON.parse(protocol.renderPartial(state, 'index.html', '/', '')).state, {
      count: 4, title: 'Server-rendered title',
    });
    assert.deepEqual(readFileSync(browserFile), before);
    assert.deepEqual(readdirSync(join(directory, 'dist')), ['browser.js']);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
