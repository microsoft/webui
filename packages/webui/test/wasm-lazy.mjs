// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { build, compileLocale } from '../dist/build.js';
import { Protocol } from '../dist/index.js';

const repository = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const wasmRoot = join(repository, 'docs', '.webui-press', 'public', 'wasm');

async function loadWasm(variant) {
  const directory = join(wasmRoot, variant);
  const module = await import(pathToFileURL(join(directory, `webui_wasm_${variant}.js`)).href);
  module.initSync({ module: readFileSync(join(directory, `webui_wasm_${variant}_bg.wasm`)) });
  return module;
}

const files = {
  'index.html': '<html><head></head><body><test-owner></test-owner></body></html>',
  'test-owner.html': '<h1>Owner</h1><if condition="show" lazy="idle"><p>{{message}}</p><aside>Inline</aside><lazy-card></lazy-card></if>',
  'lazy-card.html': '<p>Card</p>',
  'lazy-card.ts': 'export {};',
};
const closedState = '{"show":false,"message":"Hidden"}';
const openState = '{"show":true,"message":"Fresh"}';

/** The parts of a pack that WASM and native builds both report. */
function portable(pack) {
  const { brotliBytes, ...rest } = pack;
  return rest;
}

const directory = mkdtempSync(join(tmpdir(), 'webui-wasm-lazy-'));
try {
  for (const [name, content] of Object.entries(files)) {
    writeFileSync(join(directory, name), content);
  }
  // WASM builds inline component CSS, so the native build uses the same strategy.
  const native = build({ appDir: directory, plugin: 'webui', css: 'style' });
  assert.equal(native.lazyPackFiles.length, 1);
  const packUrl = native.lazyPackFiles[0].path;
  assert.equal(packUrl, `_webui/packs/${native.lazyPackFiles[0].fileName}`);
  assert.deepEqual(native.lazyPackFiles[0].scripts, ['./lazy-card.ts']);
  const nativeProtocol = new Protocol(native.protocol, { plugin: 'webui' });
  const nativeClosed = nativeProtocol.render(JSON.parse(closedState)).toString('utf8');
  assert.ok(!nativeClosed.includes('"templates":'));
  assert.ok(!nativeClosed.includes('Inline'));

  const handler = await loadWasm('handler');
  const rendered = new handler.Protocol(native.protocol, 'webui');
  try {
    assert.equal(rendered.render(closedState), nativeClosed);
    assert.equal(
      rendered.render(openState),
      nativeProtocol.render(JSON.parse(openState)).toString('utf8'),
    );
    console.log('WASM and Node render the same lazy-region SSR and pack references.');
  } finally {
    rendered.free();
  }

  const combined = await loadWasm('all');
  const localized = {
    'index.html': '<html><body><h1>{{@title}}</h1><for each="item in items"><p title="{{@caption item.text}}">{{@files item.n}}</p></for></body></html>',
  };
  const translated = combined.buildApp(localized, 'index.html');
  assert.throws(() => combined.build_protocol(localized, 'index.html'), /buildApp/);
  assert.deepEqual(translated.i18nManifest.client, {});
  const selected = compileLocale(translated.i18nManifest, 'ar', {
    title: 'Files',
    caption: 'Open {name}',
    files: { '=0': 'Empty', two: 'Pair', few: '{count} few', other: '{count} other' },
  });
  const items = [0, 2, 3, 100].map(n => ({ n, text: '<A&B>' }));
  items.push({ n: 1, text: 1e-6 }, { n: 2, text: -1.23456789e20 });
  const state = { $webui: { i18n: selected.server }, items };
  const wasm = new handler.Protocol(translated.protocol, 'webui');
  try {
    const html = wasm.render(JSON.stringify(state));
    const native = new Protocol(Buffer.from(translated.protocol), { plugin: 'webui' });
    assert.equal(html, native.render(state).toString());
    assert.match(html, /<h1>Files<\/h1>/);
    assert.match(html, /title="Open &lt;A&amp;B&gt;">Empty<\/p>/);
    assert.match(html, />Pair<\/p>.*>3 few<\/p>.*>100 other<\/p>/);
    assert.ok(html.includes('title="Open 0.000001"'));
    assert.ok(html.includes('title="Open -123456789000000000000"'));
    assert.ok(!html.includes('$webui'));
  } finally {
    wasm.free();
  }
  assert.throws(
    () => combined.build_protocol(files, 'index.html'),
    error => String(error).includes('buildApp'),
  );
  const app = combined.buildApp(files, 'index.html');
  assert.deepEqual(app.lazyPackFiles.map(portable), native.lazyPackFiles.map(portable));
  assert.equal(app.lazyPackFiles[0].brotliBytes, undefined);
  assert.deepEqual(app.lazyPackFiles[0].stylesheets, [], 'WASM builds inline component CSS');
  assert.deepEqual(app.lazyScriptsModule, native.lazyScriptsModule);
  assert.equal(app.lazyScriptsModule.declaration.fileName, 'lazy.webui.d.ts');
  assert.deepEqual(app.warnings, []);
  const browser = new combined.Protocol(app.protocol, 'webui');
  try {
    const closed = browser.render(closedState);
    assert.ok(!closed.includes('"templates":'));
    assert.ok(!closed.includes('Inline'));
    assert.ok(browser.render(openState).includes('Inline'));
  } finally {
    browser.free();
  }
  const cdn = combined.buildApp(files, 'index.html', { assetBase: 'https://cdn.example.com/app/' });
  assert.deepEqual(cdn.lazyPackFiles.map(portable), native.lazyPackFiles.map(portable));
  const cdnProtocol = new combined.Protocol(cdn.protocol, 'webui');
  try {
    // Pack paths stay relative; the browser resolves them against assetBase.
    const closed = cdnProtocol.render(closedState);
    assert.ok(!closed.includes('"templates":'));
    assert.ok(closed.includes('"assetBase":"https://cdn.example.com/app/"'));
    assert.ok(
      closed.includes('<meta name="webui-asset-base" content="https:&#x2F;&#x2F;cdn.example.com&#x2F;app&#x2F;">'),
    );
  } finally {
    cdnProtocol.free();
  }
  const mapped = combined.buildApp(files, 'index.html', {
    modulesOut: 'generated',
    componentModules: { 'lazy-card': '@contoso/cards/lazy-card.js' },
  });
  assert.deepEqual(mapped.lazyPackFiles[0].scripts, ['@contoso/cards/lazy-card.js']);
  assert.match(mapped.lazyScriptsModule.content, /"lazy-card": \(\) => import\("@contoso\/cards\/lazy-card\.js"\),/);
  const relocated = combined.buildApp(files, 'index.html', { modulesOut: 'generated' });
  assert.deepEqual(relocated.lazyPackFiles[0].scripts, ['../lazy-card.ts']);
  assert.throws(
    () => combined.buildApp(files, 'index.html', { assetBase: 'packs' }),
    error => String(error).includes('invalid asset base "packs"'),
  );
  assert.throws(
    () => combined.buildApp(files, 'index.html', { componentModules: { 'lazy-card': 'a b.js' } }),
    error => String(error).includes('invalid-component-module'),
  );
  assert.throws(
    () => combined.buildApp(files, 'index.html', { assetbase: '/static/' }),
    error => String(error).includes('invalid buildApp options'),
  );

  // Unconditional byte-for-byte streaming parity between native Node addon and
  // freshly built WASM handler for routed Light-DOM `<boundary defer>` (B -> C -> A).
  const routedDir = mkdtempSync(join(tmpdir(), 'webui-wasm-light-routed-'));
  try {
    const routedFiles = {
      'index.html':
        '<!doctype html><html><head><title>Routed</title></head><body>' +
        '<route path="/" component="app-shell">' +
        '<route path="/" component="home-page" exact></route>' +
        '</route></body></html>',
      'app-shell.html':
        '<div class="shell"><header>{{appTitle}}</header><main><outlet /></main></div>',
      'app-shell.ts': 'export {};',
      'home-page.html':
        '<section><h2>{{heading}}</h2>' +
        '<boundary name="slot-a" defer><fallback><p>Wait A</p></fallback><slot-card></slot-card></boundary>' +
        '<boundary name="slot-b" defer><fallback><p>Wait B</p></fallback><slot-card></slot-card></boundary>' +
        '<boundary name="slot-c" defer><fallback><p>Wait C</p></fallback><p>{{noteText}}</p></boundary>' +
        '</section>',
      'home-page.ts': 'export {};',
      'slot-card.html': '<article>{{cardLabel}}</article>',
      'slot-card.ts': 'export {};',
    };
    for (const [name, content] of Object.entries(routedFiles)) {
      writeFileSync(join(routedDir, name), content);
    }
    const compiled = build({ appDir: routedDir, dom: 'light', css: 'link', plugin: 'webui' });
    const shellState = { appTitle: 'Workspace', heading: 'Home' };
    const stateB = { cardLabel: 'Card B' };
    const stateC = { noteText: 'Note C' };
    const stateA = { cardLabel: 'Card A' };

    const nodeProto = new Protocol(compiled.protocol, { plugin: 'webui' });
    const ns = nodeProto.streamResponse({ entry: 'index.html', requestPath: '/', nonce: 'parity-n' });
    const nodeSteps = [
      ns.start(shellState).bytes,
      ns.advance().bytes,
      ns.advance().bytes,
      ns.advance().bytes,
      ns.resume(1, stateB, 'final').bytes,
      ns.resume(2, stateC, 'final').bytes,
      ns.resume(0, stateA, 'final').bytes,
      ns.advance().bytes,
    ];

    const wasmProto = new handler.Protocol(compiled.protocol, 'webui');
    try {
      const ws = wasmProto.streamResponse('index.html', '/', { nonce: 'parity-n' });
      try {
        const wasmSteps = [
          Buffer.from(ws.start(JSON.stringify(shellState)).bytes),
          Buffer.from(ws.advance().bytes),
          Buffer.from(ws.advance().bytes),
          Buffer.from(ws.advance().bytes),
          Buffer.from(ws.resume(1, JSON.stringify(stateB), 'final').bytes),
          Buffer.from(ws.resume(2, JSON.stringify(stateC), 'final').bytes),
          Buffer.from(ws.resume(0, JSON.stringify(stateA), 'final').bytes),
          Buffer.from(ws.advance().bytes),
        ];
        assert.equal(wasmSteps.length, nodeSteps.length);
        for (let i = 0; i < nodeSteps.length; i++) {
          assert.equal(
            Buffer.compare(wasmSteps[i], nodeSteps[i]),
            0,
            `WASM and Node routed Light-DOM streaming step ${i} must match byte-for-byte`,
          );
        }
      } finally {
        ws.free();
      }
    } finally {
      wasmProto.free();
    }
    console.log('WASM and Node match byte-for-byte on routed Light-DOM <boundary defer> B -> C -> A.');
  } finally {
    rmSync(routedDir, { recursive: true, force: true });
  }
  // Verify nested owner sidecars and shared pack chunks match Node build() verbatim.
  const sharedBody = `<article>${'<span>Shared row</span>'.repeat(90)}</article>`;
  const splitFiles = {
    'index.html': '<html><head></head><body><test-owner></test-owner></body></html>',
    'test-owner.html': [
      '<if condition="a" lazy><shared-card></shared-card><nested-owner></nested-owner></if>',
      '<if condition="b" lazy><shared-card></shared-card><leaf-b></leaf-b></if>',
      '<if condition="c" lazy><shared-card></shared-card><leaf-c></leaf-c></if>',
    ].join(''),
    'shared-card.html': sharedBody,
    'nested-owner.html': '<section><if condition="deep" lazy><deep-leaf></deep-leaf></if></section>',
    'nested-owner.ts': 'export {};',
    'deep-leaf.html': '<p>Deep</p>',
    'deep-leaf.ts': 'export {};',
    'leaf-b.html': '<p>B</p>',
    'leaf-c.html': '<p>C</p>',
  };
  const splitDir = mkdtempSync(join(tmpdir(), 'webui-wasm-lazy-split-'));
  try {
    for (const [name, content] of Object.entries(splitFiles)) {
      writeFileSync(join(splitDir, name), content);
    }
    const nativeSplit = build({ appDir: splitDir, plugin: 'webui', css: 'style' });
    const wasmSplit = combined.buildApp(splitFiles, 'index.html');
    assert.ok(nativeSplit.lazyPackFiles.some(p => p.sharedPacks.length > 0), 'expected shared pack chunk');
    assert.equal(nativeSplit.lazyScriptsModule.sidecars.length, 1, 'expected nested owner sidecar');
    assert.deepEqual(wasmSplit.lazyPackFiles.map(portable), nativeSplit.lazyPackFiles.map(portable));
    assert.deepEqual(wasmSplit.lazyScriptsModule, nativeSplit.lazyScriptsModule);
  } finally {
    rmSync(splitDir, { recursive: true, force: true });
  }

  console.log('WASM buildApp emits the same packs and lazy.webui.js as the native build.');
} finally {
  rmSync(directory, { recursive: true, force: true });
}
