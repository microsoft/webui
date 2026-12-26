// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import { existsSync, mkdirSync, mkdtempSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, '..', '..', '..', '..', '..');
const frameworkDir = resolve(repoRoot, 'packages', 'webui-framework');
const supportRequire = createRequire(
  resolve(repoRoot, 'packages', 'webui-test-support', 'package.json'),
);
const { build: esbuild } = supportRequire('esbuild') as {
  build: (options: Record<string, unknown>) => Promise<{
    outputFiles: Array<{ text: string }>;
    metafile: {
      outputs: Record<string, { inputs: Record<string, { bytesInOutput: number }> }>;
    };
  }>;
};

function resolveLocalAddon(kind: 'addon' | 'build-addon'): string | null {
  const envKey = kind === 'build-addon' ? 'WEBUI_BUILD_ADDON_PATH' : 'WEBUI_ADDON_PATH';
  if (process.env[envKey]) return process.env[envKey]!;
  const targetRoot = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : resolve(repoRoot, 'target');
  const base = kind === 'build-addon' ? resolve(targetRoot, 'node-build') : targetRoot;
  const file = process.platform === 'win32'
    ? 'webui_node.dll'
    : process.platform === 'darwin'
      ? 'libwebui_node.dylib'
      : 'libwebui_node.so';
  const rel = resolve(base, 'release', file);
  const dbg = resolve(base, 'debug', file);
  if (existsSync(rel) && existsSync(dbg)) {
    return statSync(dbg).mtimeMs > statSync(rel).mtimeMs ? dbg : rel;
  }
  if (existsSync(rel)) return rel;
  if (existsSync(dbg)) return dbg;
  return null;
}

async function loadWebuiTools() {
  const runtimeAddon = resolveLocalAddon('addon');
  const buildAddon = resolveLocalAddon('build-addon');
  if (runtimeAddon && !process.env.WEBUI_ADDON_PATH) process.env.WEBUI_ADDON_PATH = runtimeAddon;
  if (buildAddon && !process.env.WEBUI_BUILD_ADDON_PATH) {
    process.env.WEBUI_BUILD_ADDON_PATH = buildAddon;
  }
  const webuiDist = resolve(repoRoot, 'packages', 'webui', 'dist');
  const [runtimeMod, buildMod] = await Promise.all([
    import(pathToFileURL(resolve(webuiDist, 'index.js')).href) as Promise<{
      Protocol: new (bytes: Buffer, opts?: { plugin?: string }) => {
        render(state: unknown, opts?: { requestPath?: string }): Buffer;
      };
    }>,
    import(pathToFileURL(resolve(webuiDist, 'build.js')).href) as Promise<{
      build(opts: Record<string, unknown>): {
        protocol: Buffer;
        runtimeFeatures: number;
        jsClientEntry?: string;
        jsClientFiles?: Record<string, string>;
      };
      createRuntimeDefines(
        input?: unknown,
        overrides?: Record<string, boolean>,
      ): Record<string, string>;
    }>,
  ]);
  return {
    Protocol: runtimeMod.Protocol,
    buildProtocol: buildMod.build,
    createRuntimeDefines: buildMod.createRuntimeDefines,
  };
}

async function compileBrowserBundle(
  source: string,
  define: Record<string, string>,
  resolveDir = frameworkDir,
): Promise<{ code: string; retainedInputs: string[] }> {
  const result = await esbuild({
    absWorkingDir: repoRoot,
    stdin: {
      contents: source,
      sourcefile: 'feature-split-entry.ts',
      resolveDir,
      loader: 'ts',
    },
    bundle: true,
    format: 'esm',
    minify: true,
    treeShaking: true,
    write: false,
    metafile: true,
    platform: 'browser',
    target: 'es2022',
    tsconfig: resolve(frameworkDir, 'tsconfig.json'),
    alias: {
      '@microsoft/webui-framework': resolve(frameworkDir, 'dist', 'index.js'),
      '@microsoft/webui-framework/runtime.js': resolve(frameworkDir, 'dist', 'runtime.js'),
      '@microsoft/webui-framework/aot-runtime.js': resolve(frameworkDir, 'dist', 'aot-runtime.js'),
      '@microsoft/webui-framework/render-completion.js': resolve(frameworkDir, 'dist', 'render-completion-entry.js'),
    },
    define,
    logLevel: 'silent',
  });
  const output = Object.values(result.metafile.outputs)[0];
  const retainedInputs = Object.entries(output.inputs)
    .filter(([, meta]) => meta.bytesInOutput > 0)
    .map(([key]) => key.replaceAll('\\', '/'));
  return { code: result.outputFiles[0].text, retainedInputs };
}

test('pure client-mount bundle with FEATURE_HYDRATE=0 drops SSR hydration and runs reactivity, <for>, <if>, events, reconnect, and $whenRendered()', async ({
  page,
}) => {
  const { Protocol, buildProtocol, createRuntimeDefines } = await loadWebuiTools();
  const dir = mkdtempSync(join(tmpdir(), 'webui-e2e-pure-client-'));
  try {
    writeFileSync(
      join(dir, 'index.html'),
      '<!doctype html><html><body><split-client-app></split-client-app><split-label></split-label></body></html>',
    );
    writeFileSync(
      join(dir, 'split-label.html'),
      '<template><span class="lbl">{{label}}</span></template>',
    );
    writeFileSync(
      join(dir, 'split-label.ts'),
      `import { WebUIElement, observable } from '@microsoft/webui-framework';
       export class SplitLabel extends WebUIElement {
         @observable label = 'Plain';
       }
       SplitLabel.define('split-label');`,
    );
    writeFileSync(
      join(dir, 'split-client-app.html'),
      [
        '<template>',
        '  <h2 w-ref={heading} ?data-open="{{open}}">{{title}} ({{clicks}})</h2>',
        '  <button id="btn-inc" type="button" @click="{increment()}">Inc</button>',
        '  <button id="btn-toggle" type="button" @click="{toggle()}">Toggle</button>',
        '  <if condition="open"><p id="banner">Visible: {{title}}</p></if>',
        '  <ul id="items"><for each="item in items" key="{{item.id}}"><li data-id="{{item.id}}">{{item.label}}</li></for></ul>',
        '</template>',
      ].join('\n'),
    );
    writeFileSync(
      join(dir, 'split-client-app.ts'),
      `import { WebUIElement, observable } from '@microsoft/webui-framework';
       export class SplitClientApp extends WebUIElement {
         @observable title = 'Hello';
         @observable clicks = 0;
         @observable open = false;
         @observable items = [];
         increment() { this.clicks += 1; }
         toggle() { this.open = !this.open; }
       }
       SplitClientApp.define('split-client-app');`,
    );

    const built = buildProtocol({
      appDir: dir,
      entry: 'index.html',
      plugin: 'webui',
      dom: 'light',
      css: 'style',
      keepClientTemplates: true,
    });
    expect(built.jsClientEntry).toBeTruthy();
    expect(built.jsClientFiles).toBeTruthy();
    for (const [relPath, content] of Object.entries(built.jsClientFiles!)) {
      const dest = resolve(dir, relPath);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, content, 'utf8');
    }
    const aotEntryPath = resolve(dir, built.jsClientEntry!).replaceAll('\\', '/');
    const protocol = new Protocol(built.protocol, { plugin: 'webui' });
    const rendered = protocol.render({
      title: 'Initial',
      clicks: 0,
      open: false,
      items: [],
    }).toString('utf8');
    // Extract the compiled #webui-data JSON so we mount purely on the client into an empty body.
    const dataMatch = rendered.match(/<script[^>]*\bid="webui-data"[^>]*>([\s\S]*?)<\/script>/);
    expect(dataMatch).not.toBeNull();
    const webuiDataJson = dataMatch![1];

    const defines = createRuntimeDefines(built, { hydrate: false, development: false });
    expect(Number(defines.__WEBUI_FEATURES__) & 64).toBe(0);
    expect(Number(defines.__WEBUI_FEATURES__) & 4).toBe(4);

    const { code, retainedInputs } = await compileBrowserBundle(
      `
      import { registerAotClient } from ${JSON.stringify(aotEntryPath)};
      import { WebUIElement, observable } from '@microsoft/webui-framework';
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';

      class SplitClientApp extends WebUIElement {
        heading: HTMLElement | undefined;
        @observable title = 'Client Ready';
        @observable clicks = 0;
        @observable open = false;
        @observable items: Array<{ id: number; label: string }> = [
          { id: 1, label: 'Alpha' },
          { id: 2, label: 'Beta' },
        ];
        increment() { this.clicks += 1; }
        toggle() { this.open = !this.open; }
      }
      class SplitLabel extends WebUIElement {
        @observable label = 'Plain';
      }
      SplitLabel.define('split-label');
      SplitClientApp.define('split-client-app');
      startRuntime({ client: registerAotClient, renderCompletion });

      const mount = document.getElementById('mount')!;
      const app = document.createElement('split-client-app') as SplitClientApp;
      const lbl = document.createElement('split-label') as SplitLabel;
      mount.appendChild(app);
      mount.appendChild(lbl);
      (window as unknown as { __app: SplitClientApp; __lbl: SplitLabel }).__app = app;
      (window as unknown as { __app: SplitClientApp; __lbl: SplitLabel }).__lbl = lbl;
      `,
      defines,
    );

    // Confirm esbuild tree-shook SSR hydration helpers out (form preservation & layout).
    expect(retainedInputs.some(p => p.endsWith('template-layout.js'))).toBe(false);
    expect(retainedInputs.some(p => p.endsWith('form-preservation.js'))).toBe(false);

    const html = `<!doctype html><html><body>
      <div id="mount"></div>
      <script id="webui-data" type="application/json">${webuiDataJson}</script>
      <script type="module" src="/__feature-split/client-only.js"></script>
    </body></html>`;

    await page.route('**/__feature-split/client-only.html', route =>
      route.fulfill({ status: 200, contentType: 'text/html', body: html }),
    );
    await page.route('**/__feature-split/client-only.js', route =>
      route.fulfill({ status: 200, contentType: 'application/javascript', body: code }),
    );

    const errors: string[] = [];
    page.on('pageerror', err => errors.push(err.message));

    await page.goto('/__feature-split/client-only.html');
    await expect(page.locator('h2')).toHaveText('Client Ready (0)');
    await expect(page.locator('#banner')).toHaveCount(0);
    await expect(page.locator('#items li')).toHaveText(['Alpha', 'Beta']);

    // Events + reactivity + <if> toggle + w-ref
    await page.locator('#btn-inc').click();
    await page.locator('#btn-toggle').click();
    await expect(page.locator('h2')).toHaveText('Client Ready (1)');
    await expect(page.locator('h2')).toHaveAttribute('data-open', '');
    await expect(page.locator('#banner')).toHaveText('Visible: Client Ready');

    // Keyed <for> reorder/append/remove + $whenRendered() + disconnect/reconnect
    const outcome = await page.evaluate(async () => {
      const app = (window as unknown as {
        __app: HTMLElement & {
          heading?: HTMLElement;
          title: string;
          items: Array<{ id: number; label: string }>;
          $hydratedFromSSR: boolean;
          $whenRendered(): Promise<void>;
        };
      }).__app;
      const alphaNode = app.querySelector('li[data-id="1"]');
      app.title = 'Updated';
      app.items = [
        { id: 2, label: 'Beta' },
        { id: 3, label: 'Gamma' },
        { id: 1, label: 'Alpha!' },
      ];
      await app.$whenRendered();
      const preservedKey = app.querySelector('li[data-id="1"]') === alphaNode;
      const labelsAfter = [...app.querySelectorAll('#items li')].map(n => n.textContent);
      const refTag = app.heading?.tagName ?? null;
      const fromSSR = app.$hydratedFromSSR;

      // Disconnect both structural and non-structural binding-only components, let microtask
      // teardown run, then reconnect cleanly without FEATURE_HYDRATE.
      const lbl = (window as unknown as {
        __lbl: HTMLElement & { label: string; $whenRendered(): Promise<void> };
      }).__lbl;
      const mount = document.getElementById('mount')!;
      app.remove();
      lbl.remove();
      await Promise.resolve();
      mount.appendChild(app);
      mount.appendChild(lbl);
      await app.$whenRendered();
      await lbl.$whenRendered();
      app.title = 'Reconnected';
      lbl.label = 'Reconnected Plain';
      await app.$whenRendered();
      await lbl.$whenRendered();
      return {
        preservedKey,
        labelsAfter,
        refTag,
        fromSSR,
        afterReconnectHeading: app.querySelector('h2')?.textContent ?? null,
        afterReconnectLabel: lbl.querySelector('.lbl')?.textContent ?? null,
      };
    });

    expect(outcome).toEqual({
      preservedKey: true,
      labelsAfter: ['Beta', 'Gamma', 'Alpha!'],
      refTag: 'H2',
      fromSSR: false,
      afterReconnectHeading: 'Reconnected (1)',
      afterReconnectLabel: 'Reconnected Plain',
    });
    expect(errors).toEqual([]);

    // Trying to hydrate SSR markup with the FEATURE_HYDRATE=0 bundle fails loudly
    // during custom-element upgrade (reported as an uncaught pageerror in the browser).
    const devDefines = createRuntimeDefines(built, { hydrate: false, development: true });
    const { code: devCode } = await compileBrowserBundle(
      `
      import { registerAotClient } from ${JSON.stringify(aotEntryPath)};
      import { WebUIElement, observable } from '@microsoft/webui-framework';
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';
      class SplitClientApp extends WebUIElement {
        @observable title = '';
        @observable clicks = 0;
        @observable open = false;
        @observable items = [];
      }
      SplitClientApp.define('split-client-app');
      startRuntime({ client: registerAotClient });
      `,
      devDefines,
    );
    const ssrMismatchHtml = rendered.replace(
      '</body>',
      '<script type="module" src="/__feature-split/client-only-dev.js"></script></body>',
    );
    await page.route('**/__feature-split/ssr-mismatch.html', route =>
      route.fulfill({ status: 200, contentType: 'text/html', body: ssrMismatchHtml }),
    );
    await page.route('**/__feature-split/client-only-dev.js', route =>
      route.fulfill({ status: 200, contentType: 'application/javascript', body: devCode }),
    );
    const mismatchError = page.waitForEvent('pageerror');
    await page.goto('/__feature-split/ssr-mismatch.html');
    const err = await mismatchError;
    expect(err.message).toMatch(/FEATURE_HYDRATE/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('SSR-only island bundle with FEATURE_CLIENT_MOUNT=0 drops client-mount and hydrates real SSR markup in-place', async ({
  page,
}) => {
  const { Protocol, buildProtocol, createRuntimeDefines } = await loadWebuiTools();
  const dir = mkdtempSync(join(tmpdir(), 'webui-e2e-ssr-only-'));
  try {
    writeFileSync(
      join(dir, 'index.html'),
      '<!doctype html><html><body><ssr-counter></ssr-counter></body></html>',
    );
    writeFileSync(
      join(dir, 'ssr-counter.html'),
      '<template><button id="ssr-btn" w-ref={btn} type="button" @click="{bump()}">Count: {{count}}</button></template>',
    );
    writeFileSync(
      join(dir, 'ssr-counter.ts'),
      `import { WebUIElement, observable } from '@microsoft/webui-framework';
       export class SsrCounter extends WebUIElement {
         @observable count = 0;
         bump() { this.count += 1; }
       }
       SsrCounter.define('ssr-counter');`,
    );

    const built = buildProtocol({
      appDir: dir,
      entry: 'index.html',
      plugin: 'webui',
      dom: 'light',
      css: 'link',
    });
    expect(built.jsClientEntry).toBeTruthy();
    expect(built.jsClientFiles).toBeTruthy();
    for (const [relPath, content] of Object.entries(built.jsClientFiles!)) {
      const dest = resolve(dir, relPath);
      mkdirSync(dirname(dest), { recursive: true });
      writeFileSync(dest, content, 'utf8');
    }
    const aotEntryPath = resolve(dir, built.jsClientEntry!).replaceAll('\\', '/');
    // Derived features for a simple SSR-only island: FEATURE_HYDRATE (64) only, FEATURE_CLIENT_MOUNT = 0!
    expect(built.runtimeFeatures & 64).toBe(64);
    expect(built.runtimeFeatures & 4).toBe(0);

    const defines = createRuntimeDefines(built);
    const { code, retainedInputs } = await compileBrowserBundle(
      `
      import { registerAotClient } from ${JSON.stringify(aotEntryPath)};
      import { WebUIElement, observable } from '@microsoft/webui-framework';
      import { startRuntime } from '@microsoft/webui-framework/runtime.js';

      class SsrCounter extends WebUIElement {
        btn: HTMLButtonElement | undefined;
        hydratedCalls = 0;
        @observable count = 0;
        override hydratedCallback() { this.hydratedCalls += 1; }
        bump() { this.count += 1; }
      }
      SsrCounter.define('ssr-counter');
      (window as unknown as { __preNode: Element | null }).__preNode = document.getElementById('ssr-btn');
      startRuntime({ client: registerAotClient });
      `,
      defines,
    );

    expect(retainedInputs.some(p => p.endsWith('form-preservation.js'))).toBe(false);
    expect(retainedInputs.some(p => p.endsWith('lazy-hydration-coordinator.js'))).toBe(false);

    const protocol = new Protocol(built.protocol, { plugin: 'webui' });
    const rendered = protocol
      .render({ count: 7 })
      .toString('utf8')
      .replace('</body>', '<script type="module" src="/__feature-split/ssr-only.js"></script></body>');

    await page.route('**/__feature-split/ssr-only.html', route =>
      route.fulfill({ status: 200, contentType: 'text/html', body: rendered }),
    );
    await page.route('**/__feature-split/ssr-only.js', route =>
      route.fulfill({ status: 200, contentType: 'application/javascript', body: code }),
    );

    const errors: string[] = [];
    page.on('pageerror', err => errors.push(err.message));

    await page.goto('/__feature-split/ssr-only.html');
    await expect(page.locator('#ssr-btn')).toHaveText('Count: 7');
    await page.locator('#ssr-btn').click();
    await expect(page.locator('#ssr-btn')).toHaveText('Count: 8');

    const details = await page.evaluate(() => {
      const host = document.querySelector('ssr-counter') as HTMLElement & {
        btn?: HTMLButtonElement;
        hydratedCalls: number;
        $hydratedFromSSR: boolean;
      };
      const preNode = (window as unknown as { __preNode: Element | null }).__preNode;
      return {
        sameNodeAdopted: preNode !== null && host.btn === preNode,
        hydratedCalls: host.hydratedCalls,
        fromSSR: host.$hydratedFromSSR,
      };
    });
    expect(details).toEqual({
      sameNodeAdopted: true,
      hydratedCalls: 1,
      fromSSR: true,
    });
    expect(errors).toEqual([]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
