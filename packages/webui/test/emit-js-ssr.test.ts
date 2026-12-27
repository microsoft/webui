// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { build as bundle } from 'esbuild';
import { Protocol } from '@microsoft/webui';
import {
  assertClientCapabilities,
  build,
  emitJsSsr,
  prepareBuild,
  verifyRuntimeCapabilities,
} from '@microsoft/webui/build.js';

interface EmittedSsrModule {
  render(state: object | string | Uint8Array, options?: { entry?: string; requestPath?: string; nonce?: string; inventory?: string; styleInventory?: string }): string;
  renderToBytes(state: object | string | Uint8Array, options?: { entry?: string; requestPath?: string; nonce?: string; inventory?: string; styleInventory?: string }): Uint8Array;
  renderStreaming(state: object | string | Uint8Array, onChunk: (chunk: Uint8Array) => void, options?: { entry?: string; requestPath?: string; nonce?: string; inventory?: string; styleInventory?: string }): void;
  streamResponse(options?: { entry?: string; requestPath?: string; nonce?: string; inventory?: string; styleInventory?: string }): {
    start(state: object | string | Uint8Array): { bytes: Uint8Array; done: boolean; boundary?: { instanceId: number; name: string; deferrable: boolean } };
    resume(id: number, state: object | string | Uint8Array, mode?: 'final' | 'updatable'): { bytes: Uint8Array; done: boolean };
    resumeCurrent(id: number, mode?: 'final' | 'updatable'): { bytes: Uint8Array; done: boolean };
    advance(): { bytes: Uint8Array; done: boolean; boundary?: { instanceId: number; name: string; deferrable: boolean } };
    deferredCount(): number;
    update(id: number, patch: object | string | Uint8Array): Uint8Array;
  };
  tokens(): string[];
}

test('emitJsSsr, build({ emitJsSsr }), and prepareBuild({ emitJsSsr }) emit byte-identical SSR and DPU streaming', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'webui-emit-js-ssr-'));
  try {
    writeFileSync(
      join(dir, 'index.html'),
      [
        '<!DOCTYPE html><html><head><title>{{title}}</title></head><body>',
        '<boundary name="hero" defer><fallback><div class="skel">Loading...</div></fallback><summary-card></summary-card></boundary>',
        '<boundary name="inline-slot"><summary-card></summary-card></boundary>',
        '</body></html>',
      ].join(''),
    );
    writeFileSync(
      join(dir, 'summary-card.html'),
      '<template shadowrootmode="open"><article class="card"><h1>{{heading}}</h1></article></template>',
    );
    writeFileSync(join(dir, 'summary-card.css'), '.card { color: var(--brand-accent, #123456); }');
    writeFileSync(
      join(dir, 'summary-card.ts'),
      `import { WebUIElement, observable } from '@microsoft/webui-framework';
       export class SummaryCard extends WebUIElement { @observable heading = ''; }
       SummaryCard.define('summary-card');`,
    );

    const built = build({
      appDir: dir,
      plugin: 'webui',
      css: 'style',
      dom: 'shadow',
      emitJsSsr: true,
    });
    assert.equal(typeof built.jsSsr, 'string');
    assert.equal(typeof built.jsSsrDeclaration, 'string');
    assert.ok(built.jsSsrDeclaration!.includes('deferredCount(): number;'));
    assert.ok(built.jsSsrDeclaration!.includes('deferrable: boolean;'));

    // Subarray Uint8Array and SharedArrayBuffer views both work with standalone emitJsSsr().
    const padded = new Uint8Array(built.protocol.length + 8);
    padded.set(built.protocol, 4);
    const subView = padded.subarray(4, 4 + built.protocol.length);
    const fromSub = emitJsSsr(subView);
    assert.equal(fromSub.code, built.jsSsr);
    assert.equal(fromSub.declaration, built.jsSsrDeclaration);

    const sab = new SharedArrayBuffer(built.protocol.length);
    const sabView = new Uint8Array(sab);
    sabView.set(built.protocol);
    const fromSab = emitJsSsr(sabView);
    assert.equal(fromSab.code, built.jsSsr);

    // Retained prepareBuild().finish() supports emitJsSsr both at prepare and finish time.
    const prepared = prepareBuild({ appDir: dir, plugin: 'webui', css: 'style', dom: 'shadow' });
    const finished = prepared.finish({ emitJsSsr: true });
    assert.equal(finished.jsSsr, built.jsSsr);

    const ssrPath = join(dir, 'protocol.ssr.mjs');
    writeFileSync(ssrPath, built.jsSsr!);
    const aot = (await import(pathToFileURL(ssrPath).href)) as EmittedSsrModule;
    const native = new Protocol(built.protocol, { plugin: 'webui' });

    const state = { title: 'AOT Node Build', heading: 'Hello from ESM' };
    const nativeHtml = native.render(state).toString('utf8');
    assert.equal(aot.render(state), nativeHtml);
    assert.equal(Buffer.from(aot.renderToBytes(state)).toString('utf8'), nativeHtml);
    assert.deepEqual(aot.tokens(), native.tokens());

    // One-shot borrowed renderStreaming matches across AOT JS and native Protocol.renderStreaming()
    const aotStreamChunks: Uint8Array[] = [];
    aot.renderStreaming(state, (chunk) => aotStreamChunks.push(chunk), { nonce: 'n123' });
    const nativeStreamChunks: Buffer[] = [];
    native.renderStreaming(state, (chunk) => nativeStreamChunks.push(chunk), { nonce: 'n123' });
    assert.ok(aotStreamChunks.length > 1);
    assert.equal(
      Buffer.concat(aotStreamChunks).toString('utf8'),
      Buffer.concat(nativeStreamChunks).toString('utf8'),
    );

    // Slab retention guard: a large outlier response must not pin a huge ArrayBuffer on a subsequent small renderStreaming()
    const bigHeading = 'X'.repeat(256 * 1024);
    aot.renderStreaming({ title: 'Big', heading: bigHeading }, () => {}, { nonce: 'n123' });
    const smallChunks: Uint8Array[] = [];
    aot.renderStreaming(state, (chunk) => smallChunks.push(chunk), { nonce: 'n123' });
    const maxSmallBacking = Math.max(16384, Buffer.poolSize + 1024);
    for (const chunk of smallChunks) {
      assert.ok(
        chunk.buffer.byteLength <= maxSmallBacking,
        `small renderStreaming chunk pinned oversized ${chunk.buffer.byteLength}-byte slab (limit ${maxSmallBacking})`,
      );
    }

    // Boxed primitives and toJSON() objects passed to streamResponse().resume() must match native Protocol parity
    const boxedNative = native.streamResponse({ nonce: 'n123' });
    const boxedAot = aot.streamResponse({ nonce: 'n123' });
    const bn0 = boxedNative.start(state);
    const ba0 = boxedAot.start(state);
    // eslint-disable-next-line no-new-wrappers
    const boxedNum = new Number(42);
    const bn1 = boxedNative.resume(bn0.boundary!.instanceId, boxedNum as unknown as object, 'final');
    const ba1 = boxedAot.resume(ba0.boundary!.instanceId, boxedNum as unknown as object, 'final');
    assert.equal(Buffer.from(ba1.bytes).toString('utf8'), bn1.bytes.toString('utf8'));
    const bn2 = boxedNative.advance();
    const ba2 = boxedAot.advance();
    const toJsonPatch = { toJSON: () => ({ heading: 'From toJSON' }) };
    const bn3 = boxedNative.resume(bn2.boundary!.instanceId, toJsonPatch, 'final');
    const ba3 = boxedAot.resume(ba2.boundary!.instanceId, toJsonPatch, 'final');
    assert.equal(Buffer.from(ba3.bytes).toString('utf8'), bn3.bytes.toString('utf8'));
    assert.ok(Buffer.from(ba3.bytes).toString('utf8').includes('From toJSON'));

    // Matching and stale build-qualified style inventories match byte-for-byte on buffered and streaming renders.
    const coldDataMatch = native.render(state).toString('utf8').match(/"buildId":"([^"]+)"/);
    const buildId = coldDataMatch?.[1] ?? 'sha256:unknown';
    for (const invOpts of [
      { styleInventory: `${buildId}:01` },
      { styleInventory: 'sha256:stale-build:ffff' },
    ]) {
      assert.equal(aot.render(state, invOpts), native.render(state, invOpts).toString('utf8'));
      const nw = native.streamResponse({ nonce: 'n123', ...invOpts });
      const jw = aot.streamResponse({ nonce: 'n123', ...invOpts });
      const nw0 = nw.start(state);
      const jw0 = jw.start(state);
      assert.equal(Buffer.from(jw0.bytes).toString('utf8'), nw0.bytes.toString('utf8'));
      const nw1 = nw.resume(nw0.boundary!.instanceId, state, 'final');
      const jw1 = jw.resume(jw0.boundary!.instanceId, state, 'final');
      assert.equal(Buffer.from(jw1.bytes).toString('utf8'), nw1.bytes.toString('utf8'));
    }

    // Verify Hybrid DPU out-of-order streaming parity against native Protocol.streamResponse()
    const nSess = native.streamResponse({ nonce: 'n123' });
    const jSess = aot.streamResponse({ nonce: 'n123' });

    const ns0 = nSess.start({ title: 'Stream' });
    const js0 = jSess.start({ title: 'Stream' });
    assert.equal(Buffer.from(js0.bytes).toString('utf8'), ns0.bytes.toString('utf8'));
    assert.equal(js0.boundary?.deferrable, true);
    assert.equal(jSess.deferredCount(), 0);

    // Defer hero (b0) -> advance to inline-slot (b1)
    const ns1 = nSess.advance();
    const js1 = jSess.advance();
    assert.equal(Buffer.from(js1.bytes).toString('utf8'), ns1.bytes.toString('utf8'));
    assert.equal(jSess.deferredCount(), 1);

    // Stream b1 inline, advance to body_end pause, then resolve deferred b0 out of order
    const ns2 = nSess.resume(ns1.boundary!.instanceId, { heading: 'Inline Card' }, 'final');
    const js2 = jSess.resume(js1.boundary!.instanceId, { heading: 'Inline Card' }, 'final');
    assert.equal(Buffer.from(js2.bytes).toString('utf8'), ns2.bytes.toString('utf8'));

    const ns3 = nSess.advance();
    const js3 = jSess.advance();
    assert.equal(Buffer.from(js3.bytes).toString('utf8'), ns3.bytes.toString('utf8'));
    assert.equal(js3.done, false);

    const ns4 = nSess.resume(ns0.boundary!.instanceId, { heading: 'Deferred Hero' }, 'final');
    const js4 = jSess.resume(js0.boundary!.instanceId, { heading: 'Deferred Hero' }, 'final');
    assert.equal(Buffer.from(js4.bytes).toString('utf8'), ns4.bytes.toString('utf8'));
    assert.equal(jSess.deferredCount(), 0);

    const ns5 = nSess.advance();
    const js5 = jSess.advance();
    assert.equal(Buffer.from(js5.bytes).toString('utf8'), ns5.bytes.toString('utf8'));
    assert.equal(js5.done, true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

async function bundleClientMetafile(entrySource: string) {
  const output = await bundle({
    stdin: {
      contents: entrySource,
      resolveDir: resolve(process.cwd(), '..', 'webui-delivery'),
      loader: 'ts',
    },
    bundle: true,
    format: 'esm',
    write: false,
    metafile: true,
    minify: true,
    platform: 'browser',
    define: { __WEBUI_DEV__: 'false' },
  });
  return output.metafile;
}

test('requiredCapabilities, verifyRuntimeCapabilities, and assertClientCapabilities validate esbuild metafiles', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'webui-capabilities-'));
  try {
    // 1. Light DOM SSR-only link build needs 0 B client CSS runtime.
    const lightSsrDir = mkdtempSync(join(tmpdir(), 'webui-cap-ssr-'));
    try {
      writeFileSync(
        join(lightSsrDir, 'index.html'),
        '<!DOCTYPE html><html><head></head><body><ssr-banner></ssr-banner></body></html>',
      );
      writeFileSync(
        join(lightSsrDir, 'ssr-banner.html'),
        '<template><header>{{title}}</header></template>',
      );
      writeFileSync(join(lightSsrDir, 'ssr-banner.css'), 'ssr-banner header { color: navy; }');

      const ssrPrepared = prepareBuild({
        appDir: lightSsrDir,
        plugin: 'webui',
        css: 'link',
        dom: 'light',
      });
      assert.deepEqual(ssrPrepared.requiredCapabilities(), {
        styles: null,
        styleStrategies: [],
        staticHosts: false,
        streaming: false,
        streamingSpans: false,
        streamingStyles: false,
        streamingStaticHosts: false,
      });
      const ssrBuilt = ssrPrepared.finish();
      assert.equal(ssrBuilt.requiredCapabilities.styles, null);
      const bareRuntimeMeta = await bundleClientMetafile(
        `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; startRuntime();`,
      );
      assert.doesNotThrow(() => assertClientCapabilities(ssrBuilt, { metafile: bareRuntimeMeta }));
    } finally {
      rmSync(lightSsrDir, { recursive: true, force: true });
    }

    // 2. Shadow DOM --css link + scriptless host inside <if> catches bare startRuntime() and underpowered lightLinkStyles.
    writeFileSync(
      join(dir, 'index.html'),
      '<!DOCTYPE html><html><body><if condition="open"><alert-card></alert-card></if></body></html>',
    );
    writeFileSync(
      join(dir, 'alert-card.html'),
      '<template shadowrootmode="open"><p>{{message}}</p></template>',
    );
    writeFileSync(join(dir, 'alert-card.css'), ':host { display: block; }');

    const shadowBuilt = build({ appDir: dir, plugin: 'webui', css: 'link' });
    assert.equal(shadowBuilt.requiredCapabilities.styles, 'link');
    assert.equal(shadowBuilt.requiredCapabilities.staticHosts, true);
    assert.equal(shadowBuilt.requiredCapabilities.streaming, false);

    const bareMeta = await bundleClientMetafile(
      `import { startRuntime } from '@microsoft/webui-framework/runtime.js'; startRuntime();`,
    );
    const bareCheck = verifyRuntimeCapabilities(shadowBuilt, { metafile: bareMeta });
    assert.equal(bareCheck.ok, false);
    assert.deepEqual(
      bareCheck.missing.map((m) => m.capability),
      ['styles', 'staticHosts'],
    );
    assert.throws(
      () => assertClientCapabilities(shadowBuilt, { metafile: bareMeta }),
      {
        message:
          /^\[WebUI\] Missing client runtime capabilities:\n[\s\S]*linkStyles[\s\S]*staticHosts/,
      },
    );

    // lightLinkStyles must NOT satisfy Shadow DOM Link requirement.
    const lightOnlyMeta = await bundleClientMetafile(`
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js';
      import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
      startRuntime({ styles: lightLinkStyles, staticHosts });
    `);
    const lightOnlyCheck = verifyRuntimeCapabilities(shadowBuilt, { metafile: lightOnlyMeta });
    assert.equal(lightOnlyCheck.ok, false);
    assert.equal(lightOnlyCheck.missing.length, 1);
    assert.equal(lightOnlyCheck.missing[0].importName, 'linkStyles');

    // Full linkStyles + staticHosts passes cleanly.
    const fullRuntimeMeta = await bundleClientMetafile(`
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
      import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
      startRuntime({ styles: linkStyles, staticHosts });
    `);
    assert.doesNotThrow(() => assertClientCapabilities(shadowBuilt, { metafile: fullRuntimeMeta }));

    // Verify { sources } and Windows-separator { modules } inputs as well.
    assert.equal(
      verifyRuntimeCapabilities(shadowBuilt.requiredCapabilities, {
        sources: `
          import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
          import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
        `,
      }).ok,
      true,
    );
    assert.equal(
      verifyRuntimeCapabilities(shadowBuilt.requiredCapabilities, {
        modules: [
          'packages\\webui-framework\\dist\\styles\\link.js',
          'packages\\webui-framework\\dist\\static-hosts.js',
        ],
      }).ok,
      true,
    );

    // 3. Component-owned <boundary> + --css style + scriptless host catches bare startStreaming().
    const streamDir = mkdtempSync(join(tmpdir(), 'webui-cap-stream-'));
    try {
      writeFileSync(
        join(streamDir, 'index.html'),
        '<!DOCTYPE html><html><body><page-shell></page-shell></body></html>',
      );
      writeFileSync(
        join(streamDir, 'page-shell.html'),
        '<template><main><boundary name="panel"><detail-panel></detail-panel></boundary></main></template>',
      );
      writeFileSync(
        join(streamDir, 'page-shell.ts'),
        `import { WebUIElement } from '@microsoft/webui-framework';
         export class PageShell extends WebUIElement {}
         PageShell.define('page-shell');`,
      );
      writeFileSync(
        join(streamDir, 'detail-panel.html'),
        '<template><section class="panel">{{summary}}</section></template>',
      );
      writeFileSync(join(streamDir, 'detail-panel.css'), '.panel { padding: 12px; }');

      const streamBuilt = build({
        appDir: streamDir,
        plugin: 'webui',
        css: 'style',
        dom: 'light',
      });
      assert.equal(streamBuilt.requiredCapabilities.streaming, true);
      assert.equal(streamBuilt.requiredCapabilities.streamingSpans, true);
      assert.equal(streamBuilt.requiredCapabilities.streamingStyles, true);
      assert.equal(streamBuilt.requiredCapabilities.streamingStaticHosts, true);

      const bareStreamMeta = await bundleClientMetafile(`
        import { startRuntime } from '@microsoft/webui-framework/runtime.js';
        import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
        import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';
        startRuntime({ styles: inlineStyles });
        startStreaming();
      `);
      const bareStreamCheck = verifyRuntimeCapabilities(streamBuilt, { metafile: bareStreamMeta });
      assert.equal(bareStreamCheck.ok, false);
      assert.deepEqual(
        bareStreamCheck.missing.map((m) => m.capability),
        ['streamingSpans', 'streamingStyles', 'streamingStaticHosts'],
      );
      assert.throws(
        () => assertClientCapabilities(streamBuilt, { metafile: bareStreamMeta }),
        {
          message:
            /^\[WebUI\] Missing client runtime capabilities:\n[\s\S]*streamingSpans[\s\S]*streamingStyles[\s\S]*streamingStaticHosts/,
        },
      );

      const fullStreamMeta = await bundleClientMetafile(`
        import { startRuntime } from '@microsoft/webui-framework/runtime.js';
        import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
        import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';
        import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js';
        import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js';
        import { streamingStaticHosts } from '@microsoft/webui-framework/streaming/static-hosts.js';
        startRuntime({ styles: inlineStyles });
        startStreaming({
          spans: streamingSpans,
          styles: streamingStyles,
          staticHosts: streamingStaticHosts(() => {}),
        });
      `);
      assert.doesNotThrow(() => assertClientCapabilities(streamBuilt, { metafile: fullStreamMeta }));
    } finally {
      rmSync(streamDir, { recursive: true, force: true });
    }

    // 4. PreparedBuild can be passed directly to verifyRuntimeCapabilities / assertClientCapabilities.
    const preparedCheck = prepareBuild({ appDir: dir, plugin: 'webui', css: 'link' });
    const preparedBare = verifyRuntimeCapabilities(preparedCheck, { metafile: bareMeta });
    assert.equal(preparedBare.ok, false);
    assert.deepEqual(
      preparedBare.missing.map((m) => m.capability),
      ['styles', 'staticHosts'],
    );
    assert.doesNotThrow(() =>
      assertClientCapabilities(preparedCheck, { metafile: fullRuntimeMeta }),
    );
    preparedCheck.finish();

    // 5. App-owned files sharing path suffixes (src/styles/link.ts, src/static-hosts.ts)
    // and unbundled metafile.inputs must NOT satisfy framework capability checks.
    const appCollisionCheck = verifyRuntimeCapabilities(shadowBuilt, {
      modules: ['src/styles/link.ts', 'src/static-hosts.ts'],
      sources: "import './styles/link.js'; import './static-hosts.js';",
      metafile: {
        inputs: {
          'node_modules/@microsoft/webui-framework/dist/styles/link.js': {},
          'node_modules/@microsoft/webui-framework/dist/static-hosts.js': {},
        },
        outputs: {
          'dist/app.js': {
            inputs: {
              'src/styles/link.ts': {},
              'src/static-hosts.ts': {},
            },
          },
        },
      },
    });
    assert.equal(appCollisionCheck.ok, false);
    assert.deepEqual(
      appCollisionCheck.missing.map((m) => m.capability),
      ['styles', 'staticHosts'],
    );

    // 6. PreparedBuild.finish({ emitJsSsr: true }) rejects unsupported plugins BEFORE consuming the handle.
    const fastPrepared = prepareBuild({ appDir: dir, plugin: 'fast', css: 'link' });
    assert.throws(() => fastPrepared.finish({ emitJsSsr: true }), /plugin/i);
    const fastFinished = fastPrepared.finish();
    assert.ok(fastFinished.protocol.length > 0);

    // 7. Per-component CSS strategy override reports all required styleStrategies and validates every one.
    const mixedDir = mkdtempSync(join(tmpdir(), 'webui-caps-mixed-'));
    try {
      writeFileSync(
        join(mixedDir, 'index.html'),
        '<!doctype html><html><body><mixed-shell></mixed-shell></body></html>',
      );
      writeFileSync(
        join(mixedDir, 'mixed-shell.html'),
        '<template shadowrootmode="open"><inline-leaf></inline-leaf></template>',
      );
      writeFileSync(join(mixedDir, 'mixed-shell.css'), ':host { display: block; }');
      writeFileSync(
        join(mixedDir, 'inline-leaf.html'),
        '<template><p>Leaf</p></template>',
      );
      writeFileSync(join(mixedDir, 'inline-leaf.style.css'), 'inline-leaf { color: teal; }');

      const mixedBuilt = build({ appDir: mixedDir, plugin: 'webui', css: 'link' });
      assert.equal(mixedBuilt.requiredCapabilities.styles, 'link');
      assert.deepEqual(mixedBuilt.requiredCapabilities.styleStrategies, ['link', 'style']);

      const linkOnlyCheck = verifyRuntimeCapabilities(mixedBuilt, {
        modules: [
          '@microsoft/webui-framework/dist/styles/link.js',
          '@microsoft/webui-framework/dist/static-hosts.js',
        ],
      });
      assert.equal(linkOnlyCheck.ok, false);
      assert.deepEqual(
        linkOnlyCheck.missing.map((m) => m.importSpecifier),
        ['@microsoft/webui-framework/styles/style.js'],
      );

      const bothCheck = verifyRuntimeCapabilities(mixedBuilt, {
        modules: [
          '@microsoft/webui-framework/dist/styles/link.js',
          '@microsoft/webui-framework/dist/styles/style.js',
          '@microsoft/webui-framework/dist/static-hosts.js',
        ],
      });
      assert.equal(bothCheck.ok, true);
    } finally {
      rmSync(mixedDir, { recursive: true, force: true });
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('AOT JS streaming review regressions: normalization, mutable onChunk, zero-boundary validation, slab compaction, and already-sent style closures', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'webui-stream-regress-'));
  try {
    // 1. Multi-boundary app (full-state scripted component + shared style resource across two Shadow components)
    writeFileSync(
      join(dir, 'index.html'),
      '<!DOCTYPE html><html><head><title>{{title}}</title></head><body>' +
        '<boundary name="first"><first-box></first-box></boundary>' +
        '<boundary name="second"><second-box></second-box></boundary>' +
        '</body></html>',
    );
    writeFileSync(
      join(dir, 'shared-leaf.html'),
      '<template><span class="leaf">{{heading}} / {{meta.label}}</span></template>',
    );
    writeFileSync(join(dir, 'shared-leaf.css'), '.leaf { color: navy; }');
    writeFileSync(
      join(dir, 'first-box.html'),
      '<template shadowrootmode="open"><shared-leaf></shared-leaf></template>',
    );
    writeFileSync(
      join(dir, 'first-box.ts'),
      `import { WebUIElement } from '@microsoft/webui-framework';
       export class FirstBox extends WebUIElement { connectedCallback() { super.connectedCallback(); (globalThis as Record<string, unknown>).__x = this; } }
       FirstBox.define('first-box');`,
    );
    writeFileSync(
      join(dir, 'second-box.html'),
      '<template shadowrootmode="open"><shared-leaf></shared-leaf></template>',
    );
    writeFileSync(
      join(dir, 'second-box.ts'),
      `import { WebUIElement } from '@microsoft/webui-framework';
       export class SecondBox extends WebUIElement { connectedCallback() { super.connectedCallback(); (globalThis as Record<string, unknown>).__y = this; } }
       SecondBox.define('second-box');`,
    );

    const built = build({ appDir: dir, plugin: 'webui', css: 'style', dom: 'shadow', emitJsSsr: true });
    const ssrPath = join(dir, 'protocol.ssr.mjs');
    writeFileSync(ssrPath, built.jsSsr!);
    const aot = (await import(pathToFileURL(ssrPath).href)) as EmittedSsrModule;
    const native = new Protocol(built.protocol, { plugin: 'webui' });

    // (a) Empty-object resume patch after non-object root (null / array) must normalize to {} (not stay null/array)
    for (const initial of ['null', '[1,2]']) {
      const ns = native.streamResponse({ nonce: 'n1' });
      const js = aot.streamResponse({ nonce: 'n1' });
      const n0 = ns.start(initial);
      const j0 = js.start(initial);
      assert.equal(Buffer.from(j0.bytes).toString('utf8'), n0.bytes.toString('utf8'));
      const n1 = ns.resume(n0.boundary!.instanceId, {}, 'final');
      const j1 = js.resume(j0.boundary!.instanceId, {}, 'final');
      const j1Str = Buffer.from(j1.bytes).toString('utf8');
      assert.equal(j1Str, n1.bytes.toString('utf8'));
      assert.ok(j1Str.includes('"state":{}'), `expected normalized object state in checkpoint: ${j1Str}`);
    }

    // (b) toJSON() root normalization (including string return not parsed as JSON) + single invocation on resume
    const toJsonState = {
      title: 'raw-title',
      heading: 'raw',
      meta: { label: 'raw-label' },
      toJSON: () => ({ title: 'ser-title', heading: 'serialized', meta: { label: 'ser-label' } }),
    };
    const aotToJson: Uint8Array[] = [];
    const natToJson: Buffer[] = [];
    aot.renderStreaming(toJsonState, (c) => aotToJson.push(c), { nonce: 'n1' });
    native.renderStreaming(toJsonState, (c) => natToJson.push(c), { nonce: 'n1' });
    const aotToJsonHtml = Buffer.concat(aotToJson).toString('utf8');
    assert.equal(aotToJsonHtml, Buffer.concat(natToJson).toString('utf8'));
    assert.ok(aotToJsonHtml.includes('serialized'));
    assert.ok(!aotToJsonHtml.includes('>raw '));

    const stringToJson = { toJSON: () => '{"heading":"must-not-parse"}' };
    const aotStrTj: Uint8Array[] = [];
    const natStrTj: Buffer[] = [];
    aot.renderStreaming(stringToJson, (c) => aotStrTj.push(c), { nonce: 'n1' });
    native.renderStreaming(stringToJson, (c) => natStrTj.push(c), { nonce: 'n1' });
    const aotStrTjHtml = Buffer.concat(aotStrTj).toString('utf8');
    assert.equal(aotStrTjHtml, Buffer.concat(natStrTj).toString('utf8'));
    assert.ok(!aotStrTjHtml.includes('must-not-parse'));

    let toJsonCalls = 0;
    const countedPatch = {
      toJSON() {
        toJsonCalls++;
        return { heading: 'once', meta: { label: 'ok' } };
      },
    };
    const jsOnce = aot.streamResponse({ nonce: 'n1' });
    const jOnce0 = jsOnce.start({ title: 'T', heading: 'init', meta: { label: 'init' } });
    jsOnce.resume(jOnce0.boundary!.instanceId, countedPatch, 'final');
    assert.equal(toJsonCalls, 1, 'toJSON() on resume patch must be invoked exactly once');

    // (c) Mutating caller object inside onChunk must not cause HTML / stateRef divergence
    const mutable = { title: 'Snap', heading: 'original', meta: { label: 'keep' } };
    const mutChunks: Uint8Array[] = [];
    aot.renderStreaming(
      mutable,
      (chunk) => {
        mutChunks.push(chunk);
        mutable.heading = 'MUTATED';
        mutable.meta.label = 'MUTATED-NESTED';
      },
      { nonce: 'n1' },
    );
    const mutHtml = Buffer.concat(mutChunks).toString('utf8');
    assert.ok(!mutHtml.includes('MUTATED'), `onChunk mutation leaked into later HTML or state: ${mutHtml}`);
    assert.ok(mutHtml.includes('original / keep'));

    // (c2) Array item accessor with subsequent object property must be read once (no speculative double-read)
    const makeGetterState = () => {
      let reads = 0;
      const item = {
        get label() {
          return ++reads;
        },
        child: {},
      };
      return {
        state: { title: 'Getter', heading: 'ok', meta: { label: 'g' }, rows: [item] },
        getReads: () => reads,
      };
    };
    const gsNative = makeGetterState();
    const gsAotStream = makeGetterState();
    const gsAotOneShot = makeGetterState();
    const natGetBufs: Buffer[] = [];
    native.renderStreaming(gsNative.state, (c) => natGetBufs.push(c), { nonce: 'n1' });
    const aotGetBufs: Uint8Array[] = [];
    aot.renderStreaming(gsAotOneShot.state, (c) => aotGetBufs.push(c), { nonce: 'n1' });
    assert.equal(gsAotOneShot.getReads(), 1, 'renderStreaming must evaluate array item getter exactly once');
    assert.equal(Buffer.concat(aotGetBufs).toString('utf8'), Buffer.concat(natGetBufs).toString('utf8'));
    const jsGetSess = aot.streamResponse({ nonce: 'n1' });
    const natGetSess = native.streamResponse({ nonce: 'n1' });
    const jgs0 = jsGetSess.start(gsAotStream.state);
    const ngs0 = natGetSess.start(makeGetterState().state);
    assert.equal(gsAotStream.getReads(), 1, 'streamResponse().start() must evaluate array item getter exactly once');
    assert.equal(Buffer.from(jgs0.bytes).toString('utf8'), ngs0.bytes.toString('utf8'));
    const jgs1 = jsGetSess.resumeCurrent(jgs0.boundary!.instanceId, 'final');
    const ngs1 = natGetSess.resumeCurrent(ngs0.boundary!.instanceId, 'final');
    assert.equal(Buffer.from(jgs1.bytes).toString('utf8'), ngs1.bytes.toString('utf8'));

    // (c3) Full-state buffered render (mode === 0) must invoke self-returning root toJSON() once while still invoking nested toJSON()
    const fullDir = mkdtempSync(join(tmpdir(), 'webui-full-tojson-'));
    try {
      writeFileSync(
        join(fullDir, 'index.html'),
        '<!DOCTYPE html><html><head><title>{{title}}</title></head><body><full-box></full-box></body></html>',
      );
      writeFileSync(join(fullDir, 'full-box.html'), '<template><p>{{heading}}</p></template>');
      writeFileSync(
        join(fullDir, 'full-box.ts'),
        `import { UnknownBase } from 'unproven-external-pkg';
         export class FullBox extends UnknownBase {}
         FullBox.define('full-box');`,
      );
      const fullBuilt = build({ appDir: fullDir, plugin: 'webui', emitJsSsr: true });
      const fullSsrPath = join(fullDir, 'full.ssr.mjs');
      writeFileSync(fullSsrPath, fullBuilt.jsSsr!);
      const fullAot = (await import(pathToFileURL(fullSsrPath).href)) as EmittedSsrModule;
      const fullNat = new Protocol(fullBuilt.protocol, { plugin: 'webui' });

      const makeSelfToJson = () => {
        let calls = 0;
        const obj = {
          title: 'SelfToJson',
          heading: 'before',
          extra: { raw: 'x', toJSON: () => ({ normalized: 'nested-serialized' }) },
          toJSON() {
            calls++;
            this.heading = `call-${calls}`;
            return this;
          },
        };
        return { obj, getCalls: () => calls };
      };
      const stjAot = makeSelfToJson();
      const stjNat = makeSelfToJson();
      const aotSelfHtml = fullAot.render(stjAot.obj, { nonce: 'n1' });
      const natSelfHtml = fullNat.render(stjNat.obj, { nonce: 'n1' }).toString('utf8');
      assert.equal(stjAot.getCalls(), 1, 'full-state buffered render must invoke root toJSON() exactly once');
      assert.equal(aotSelfHtml, natSelfHtml);
      assert.ok(aotSelfHtml.includes('<p>call-1</p>'));
      assert.ok(aotSelfHtml.includes('"heading":"call-1"'));
      assert.ok(!aotSelfHtml.includes('call-2'));
      assert.ok(aotSelfHtml.includes('"normalized":"nested-serialized"'));
    } finally {
      rmSync(fullDir, { recursive: true, force: true });
    }

    // (d) Medium-chunk (10 KiB) after 256 KiB outlier AND tiny tail after huge boundary must not pin oversized slabs
    const big = 'Z'.repeat(256 * 1024);
    const bigChunks: Uint8Array[] = [];
    aot.renderStreaming(
      { title: 'Big', heading: big, meta: { label: 'tail' } },
      (c) => bigChunks.push(c),
      { nonce: 'n1' },
    );
    assert.ok(bigChunks.length >= 3);
    const tailChunk = bigChunks[bigChunks.length - 1]!;
    assert.ok(tailChunk.byteLength < 2048);
    assert.ok(
      tailChunk.buffer.byteLength <= Math.max(16384, Buffer.poolSize + 1024),
      `tiny tail chunk pinned ${tailChunk.buffer.byteLength}-byte outlier slab`,
    );

    const medChunks: Uint8Array[] = [];
    aot.renderStreaming(
      { title: 'Med', heading: 'M'.repeat(10 * 1024), meta: { label: 'ok' } },
      (c) => medChunks.push(c),
      { nonce: 'n1' },
    );
    const maxMedBacking = Math.max(65536, Buffer.poolSize + 1024);
    for (const c of medChunks) {
      assert.ok(
        c.buffer.byteLength <= maxMedBacking,
        `medium (~10 KiB) chunk pinned oversized ${c.buffer.byteLength}-byte slab (limit ${maxMedBacking})`,
      );
    }

    // (e) Already-sent style resource closure on second boundary omits styleInventory with exact native parity
    const parityAot: Uint8Array[] = [];
    const parityNat: Buffer[] = [];
    const cleanState = { title: 'Style', heading: 'hi', meta: { label: 'ok' } };
    aot.renderStreaming(cleanState, (c) => parityAot.push(c), { nonce: 'n1' });
    native.renderStreaming(cleanState, (c) => parityNat.push(c), { nonce: 'n1' });
    const parityAotStr = Buffer.concat(parityAot).toString('utf8');
    const parityNatStr = Buffer.concat(parityNat).toString('utf8');
    assert.equal(parityAotStr, parityNatStr);
    const styleInvMatches = parityNatStr.match(/"styleInventory":/g) ?? [];
    assert.equal(
      styleInvMatches.length,
      1,
      `second checkpoint introducing only an already-sent style closure must omit styleInventory: ${parityNatStr}`,
    );

    // 2. Zero-boundary app: malformed inventory/styleInventory hex rejected + root toJSON normalized
    const zeroDir = mkdtempSync(join(tmpdir(), 'webui-zero-stream-'));
    try {
      writeFileSync(
        join(zeroDir, 'index.html'),
        '<!DOCTYPE html><html><head><title>{{title}}</title></head><body><p>{{heading}}</p></body></html>',
      );
      const zBuilt = build({ appDir: zeroDir, plugin: 'webui', emitJsSsr: true });
      const zPath = join(zeroDir, 'zero.ssr.mjs');
      writeFileSync(zPath, zBuilt.jsSsr!);
      const zAot = (await import(pathToFileURL(zPath).href)) as EmittedSsrModule;
      const zNat = new Protocol(zBuilt.protocol, { plugin: 'webui' });

      assert.throws(() => zAot.renderStreaming({}, () => {}, { inventory: 'zz' }));
      assert.throws(() => zAot.renderStreaming({}, () => {}, { styleInventory: 'zz' }));

      const zToJson = {
        title: 'raw',
        heading: 'raw',
        toJSON: () => ({ title: 'Z', heading: 'zero-serialized' }),
      };
      const zAotOut: Uint8Array[] = [];
      const zNatOut: Buffer[] = [];
      zAot.renderStreaming(zToJson, (c) => zAotOut.push(c));
      zNat.renderStreaming(zToJson, (c) => zNatOut.push(c));
      const zHtml = Buffer.concat(zAotOut).toString('utf8');
      assert.equal(zHtml, Buffer.concat(zNatOut).toString('utf8'));
      assert.ok(zHtml.includes('zero-serialized'));

      const zStrTj = { toJSON: () => '{"heading":"not-json"}' };
      const zAotStr: Uint8Array[] = [];
      const zNatStr: Buffer[] = [];
      zAot.renderStreaming(zStrTj, (c) => zAotStr.push(c));
      zNat.renderStreaming(zStrTj, (c) => zNatStr.push(c));
      assert.equal(
        Buffer.concat(zAotStr).toString('utf8'),
        Buffer.concat(zNatStr).toString('utf8'),
      );
      assert.ok(!Buffer.concat(zAotStr).toString('utf8').includes('not-json'));
    } finally {
      rmSync(zeroDir, { recursive: true, force: true });
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
