// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdtemp, writeFile, rm, readdir, readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';
import { prepareBuild } from '../../../packages/webui/dist/build.js';
import { Protocol } from '../../../packages/webui/dist/index.js';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const require = createRequire(join(root, 'packages', 'webui-test-support', 'package.json'));
const { build: bundle, version: esbuildVersion } = require('esbuild');
export { esbuildVersion };
export const modes = ['eager-local', 'eager-fresh', 'lazy'];

function entry(mode, interactive = false) {
  const source = file => JSON.stringify(join(root, 'packages', 'webui-framework', 'src', file));
  return `
import { startRuntime } from ${source('runtime.ts')};
import { renderCompletion } from ${source('render-completion-entry.ts')};
import { WebUIElement, observable } from ${source('index.ts')};
${interactive ? `import { linkStyles } from ${source('styles/link.ts')};` : ''}
import { registerAotClient } from './.webui/aot/entry.client.mjs';
startRuntime({ client: registerAotClient, ${interactive ? 'styles: linkStyles, ' : ''}renderCompletion });
async function fetchState() {
  const response = await fetch(new URL('state', document.baseURI));
  if (!response.ok) throw new Error('State request failed');
  return response.json();
}
class BenchOwner extends WebUIElement {
  @observable shown = false;
  @observable value = 'Fresh';
  ${interactive ? `
  @observable loading = false;
  @observable status = 'Ready';
  @observable shellCount = 0;
  @observable broadcast = false;
  @observable editedValue = '';
  async onOpen(event) {
    const action = window.uiProbe.begin(event, this.loading);
    this.loading = true;
    this.status = 'Loading';
    await this.open();
    this.loading = false;
    this.status = 'Ready';
    await this.$whenRendered();
    window.uiProbe.finish(action);
  }
  onShell(event) {
    const action = window.uiProbe.begin(event, this.loading);
    this.shellCount++;
    queueMicrotask(() => window.uiProbe.finish(action));
  }
  onKeydown(event) {
    if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
      this.inputAction = window.uiProbe.begin(event, this.loading);
    }
  }
  onInput(event) {
    this.editedValue = event.currentTarget.value;
    if (this.broadcast) this.value = this.editedValue;
    const action = this.inputAction;
    this.inputAction = undefined;
    if (action) queueMicrotask(() => window.uiProbe.finish(action));
  }
  changeBroadcast(event) { this.broadcast = event.currentTarget.checked; }
  async onClose(event) {
    const action = window.uiProbe.begin(event, this.loading);
    await this.close();
    this.status = 'Closed';
    await this.$whenRendered();
    window.uiProbe.finish(action);
  }` : ''}
  async open() {
    const start = performance.now();
    ${mode === 'lazy'
      ? "const state = fetchState(); this.shown = true; this.setState(await state); await this.$whenRendered();"
      : mode === 'eager-fresh'
        ? "this.setState(await fetchState()); this.shown = true; await this.$whenRendered();"
        : 'this.shown = true; await this.$whenRendered();'}
    return performance.now() - start;
  }
  async close() { this.shown = false; await this.$whenRendered(); }
}
const started = performance.now();
BenchOwner.define('bench-owner');
window.bench = {
  activationMs: performance.now() - started,
  open: () => document.querySelector('bench-owner').open(),
  close: () => document.querySelector('bench-owner').close(),
  collect: () => 0,
  track() {
    const host = document.querySelector('bench-owner');
    const body = (host?.shadowRoot ?? host)?.querySelector('section');
    this.observed = body ? new WeakRef(body) : undefined;
  },
  retained() { return Boolean(this.observed?.deref()); },
};
`;
}

export async function startFixtures(counts, latencyMs, interactive = false) {
  const scratch = await mkdtemp(join(tmpdir(), 'webui-lazy-bench-'));
  const fixtures = new Map();
  const initial = { shown: false, value: 'Fresh' };
  if (interactive) Object.assign(initial, {
    loading: false, status: 'Ready', shellCount: 0, broadcast: false, editedValue: '',
  });
  try {
    if (interactive) await writeFile(join(scratch, 'bench-owner.css'), `
      :host { display: block; max-width: 1080px; margin: auto; font: 14px system-ui; }
      .toolbar { display: flex; align-items: center; gap: 12px; }
      .edit-preview { display: inline-block; width: 180px; overflow: hidden; white-space: nowrap; }
      section { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 8px 16px; max-height: 640px; overflow: auto; }
      section label { display: flex; flex-direction: column; }
      section input { box-sizing: border-box; width: 100%; min-width: 0; }
    `);
    for (const mode of modes) {
      for (const count of counts) {
        const base = `/${mode}/${count}/`;
        const html = `<html><head><base href="${base}"><script type="module" src="app.js"></script></head><body><bench-owner></bench-owner></body></html>`;
        const body = Array.from({ length: count }, (_, index) =>
          `<label>Setting ${index}<input ${interactive ? ':value="{{value}}" @keydown="{onKeydown(e)}" @input="{onInput(e)}"' : 'value="{{value}}"' }></label>`).join('');
        const toolbar = interactive
          ? '<div class="toolbar"><button @click="{onOpen(e)}" ?disabled="{{loading}}">Open panel</button><button @click="{onShell(e)}">Shell click</button><button @click="{onClose(e)}">Close panel</button><output class="shell-count">{{shellCount}}</output><label><input type="checkbox" :checked="{{broadcast}}" @change="{changeBroadcast(e)}">Broadcast edits</label><output class="edit-preview">{{editedValue}}</output></div><p role="status">{{status}}</p>'
          : '';
        const template = `<h1>Shell</h1>${toolbar}<if condition="shown"${mode === 'lazy' ? ' lazy="demand"' : ''}><section>${body}</section></if>`;
        await writeFile(join(scratch, 'index.html'), html);
        await writeFile(join(scratch, 'bench-owner.html'), template);
        await writeFile(join(scratch, 'bench-owner.ts'), entry(mode, interactive));
        const prepared = prepareBuild({
          appDir: scratch, plugin: 'webui', modulesOut: join(scratch, '.webui'),
          ...(interactive ? { css: 'style' } : {}),
        });
        prepared.writeModules();
        const outdir = join(scratch, `dist-${mode}-${count}`);
        await bundle({
          entryPoints: { app: join(scratch, 'bench-owner.ts') },
          outdir,
          bundle: true, splitting: true, minify: true, format: 'esm', platform: 'browser',
          target: 'es2022', tsconfig: join(root, 'tsconfig.json'),
          alias: { '@microsoft/webui-framework/aot-runtime.js': join(root, 'packages', 'webui-framework', 'src', 'aot-runtime.ts') },
          define: { __WEBUI_DEV__: 'false' }, legalComments: 'none',
        });
        const built = prepared.finish({});
        const protocol = new Protocol(built.protocol, { plugin: 'webui' });
        const document = Buffer.from(protocol.render(initial, { entry: 'index.html' }));
        const assets = new Map();
        for (const name of await readdir(outdir)) {
          if (name.endsWith('.js')) assets.set(name, gzipSync(await readFile(join(outdir, name))));
        }
        const script = await readFile(join(outdir, 'app.js'));
        fixtures.set(base, {
          protocol, document, script, assets, gzipDocument: gzipSync(document), gzipScript: gzipSync(script),
          mode, count,
        });
      }
    }
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
  const failures = [];
  const server = createServer((request, response) => {
    void (async () => {
      const url = new URL(request.url, 'http://127.0.0.1');
      const segments = url.pathname.split('/');
      const fixture = fixtures.get(`/${segments[1]}/${segments[2]}/`);
      if (!fixture) { response.writeHead(404).end(); return; }
      const resource = segments[3];
      let bytes, type;
      if (!resource) { bytes = fixture.gzipDocument; type = 'text/html'; }
      else if (fixture.assets.has(resource)) { bytes = fixture.assets.get(resource); type = 'text/javascript'; }
      else if (resource === 'state') {
        await delay(latencyMs);
        bytes = gzipSync(JSON.stringify({ value: 'Fresh' }));
        type = 'application/json';
      } else { response.writeHead(404).end(); return; }
      response.writeHead(200, {
        'Content-Type': type, 'Content-Encoding': 'gzip',
        'Content-Length': bytes.length, 'Cache-Control': 'no-store',
      });
      response.end(bytes);
    })().catch(error => {
      failures.push(error);
      console.error(error);
      response.writeHead(500).end(String(error));
    });
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return {
    fixtures, origin: `http://127.0.0.1:${server.address().port}`,
    async close() {
      await new Promise((resolve, reject) => {
        server.close(error => error ? reject(error) : resolve());
        server.closeAllConnections();
      });
      assert.deepEqual(failures, [], 'all fixture requests must succeed');
    },
  };
}
