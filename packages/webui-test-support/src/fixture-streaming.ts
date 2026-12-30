// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { prepareBuild, type PreparedBuild } from '@microsoft/webui/build.js';
import { Protocol } from '@microsoft/webui';
import type { StreamStep } from '@microsoft/webui';
import { mkdirSync, writeFileSync } from 'node:fs';
import { relative, resolve, sep } from 'node:path';
import type { FixtureRequestContext } from './fixture-server.js';
import { bundleFixtureClient, workspaceRoot } from './fixture-build.ts';
import { writeAotClientFiles } from './fixture-render.ts';

const LICENSE_HEADER = '// Copyright (c) Microsoft Corporation.\n// Licensed under the MIT license.\n\n';

function toPosixRelative(fromDir: string, toFile: string): string {
  const rel = relative(fromDir, toFile).split(sep).join('/');
  return rel.startsWith('.') ? rel : `./${rel}`;
}

interface StreamingFixtureOptions {
  fixturePath: string;
  outDir: string;
  tsconfig: string;
}

interface CoordinatorAsset {
  src: string;
  imports: string[];
  inputs: string[];
}

/** Public assets plus internal output identities used by browser regressions. */
export interface StreamingFixtureAssets {
  coordinator: CoordinatorAsset;
  application: string;
  templateHostRuntime: string;
}

function attribute(value: string): string {
  return value.replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;');
}

/** Build a real split application and serve independently paced native streams. */
export async function prepareStreamingFixture({
  fixturePath,
  outDir,
  tsconfig,
}: StreamingFixtureOptions): Promise<(context: FixtureRequestContext) => boolean> {
  const publicPath = '/dist/streaming-bootstrap/';
  const aotRoot = resolve(outDir, '_aot');
  mkdirSync(aotRoot, { recursive: true });

  const preparedMap = new Map<string, PreparedBuild>();
  for (const entry of ['page.html', 'static.html', 'bundled.html', 'dpu.html', 'static-activation.html']) {
    const prepared = prepareBuild({
      appDir: resolve(fixturePath, 'src'),
      entry,
      plugin: 'webui',
      css: 'style',
      cssBundle: entry === 'bundled.html',
      keepClientTemplates: true,
    });
    if (!prepared.jsClientFiles || !prepared.jsClientEntry) {
      throw new Error(`Streaming fixture emitted no AOT client modules for ${entry}.`);
    }
    writeAotClientFiles(resolve(aotRoot, entry.replace(/\.html$/, '')), prepared.jsClientFiles);
    preparedMap.set(entry, prepared);
  }

  const appRel = JSON.stringify(toPosixRelative(aotRoot, resolve(fixturePath, 'application.ts')));
  const applicationEntryPath = resolve(aotRoot, 'application-entry.ts');
  writeFileSync(
    applicationEntryPath,
    `${LICENSE_HEADER}import { registerAotClient } from './page/aot/entry.client.mjs';\nregisterAotClient();\nimport ${appRel};\n`,
    'utf-8',
  );
  const bundledAppEntryPath = resolve(aotRoot, 'bundled-app-entry.ts');
  writeFileSync(
    bundledAppEntryPath,
    `${LICENSE_HEADER}import { registerAotClient } from './bundled/aot/entry.client.mjs';\nregisterAotClient();\nimport ${appRel};\n`,
    'utf-8',
  );
  const dpuAppEntryPath = resolve(aotRoot, 'dpu-app-entry.ts');
  writeFileSync(
    dpuAppEntryPath,
    `${LICENSE_HEADER}import { registerAotClient } from './dpu/aot/entry.client.mjs';\nregisterAotClient();\nimport ${appRel};\n`,
    'utf-8',
  );
  const staticActAppRel = JSON.stringify(toPosixRelative(aotRoot, resolve(fixturePath, 'static-activation-app.ts')));
  const staticActAppEntryPath = resolve(aotRoot, 'static-activation-app-entry.ts');
  writeFileSync(
    staticActAppEntryPath,
    `${LICENSE_HEADER}import { registerAotClient } from './static-activation/aot/entry.client.mjs';\nregisterAotClient();\nimport ${staticActAppRel};\n`,
    'utf-8',
  );
  const streamingHostsEntryPath = resolve(aotRoot, 'streaming-hosts-entry.ts');
  writeFileSync(
    streamingHostsEntryPath,
    [
      LICENSE_HEADER + `import { tag, template, componentStyles } from './static/aot/components/test-stream-static.client.mjs';`,
      `import { _reg } from '@microsoft/webui-framework/aot-runtime.js';`,
      `import { startRuntime } from '@microsoft/webui-framework/runtime.js';`,
      `import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';`,
      `import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';`,
      'startRuntime({ client: () => _reg({ [tag]: template }, componentStyles), styles: inlineStyles, staticHosts });',
      '',
    ].join('\n'),
    'utf-8',
  );
  const streamingEntryPath = resolve(aotRoot, 'streaming-entry.ts');
  writeFileSync(
    streamingEntryPath,
    [
      LICENSE_HEADER + `import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';`,
      `import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js';`,
      `import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js';`,
      `import { streamingStaticHosts } from '@microsoft/webui-framework/streaming/static-hosts.js';`,
      'startStreaming({',
      '  spans: streamingSpans,',
      '  styles: streamingStyles,',
      `  staticHosts: streamingStaticHosts(() => import('./streaming-hosts-entry.ts') as Promise<unknown> as Promise<void>),`,
      '});',
      '',
    ].join('\n'),
    'utf-8',
  );

  const projectionPath = resolve(outDir, 'webui-projection.json');
  const built = await bundleFixtureClient({
    project: workspaceRoot,
    entries: {
      application: applicationEntryPath,
      'application-bundled': bundledAppEntryPath,
      'application-dpu': dpuAppEntryPath,
      'application-static-activation': staticActAppEntryPath,
      streaming: streamingEntryPath,
    },
    outDir,
    publicPath,
    entryNames: '[name]-[hash].js',
    chunkNames: 'chunks/[name]-[hash].js',
    format: 'esm',
    target: 'es2022',
    minify: true,
    tsconfig,
    defines: { __WEBUI_DEV__: 'false' },
    manifestPath: projectionPath,
  });
  const servedUrl = (output: string): string =>
    publicPath + relative(outDir, resolve(workspaceRoot, output)).split(sep).join('/');
  let application: string | undefined;
  let bundledApplication: string | undefined;
  let dpuApplication: string | undefined;
  let staticActivationApplication: string | undefined;
  let coordinatorOutput: string | undefined;
  let templateHostRuntime: string | undefined;
  for (const [output, details] of Object.entries(built.metafile.outputs)) {
    const href = servedUrl(output);
    if (details.entryPoint) {
      const resolvedEntry = resolve(workspaceRoot, details.entryPoint);
      if (resolvedEntry === applicationEntryPath) application = href;
      if (resolvedEntry === bundledAppEntryPath) bundledApplication = href;
      if (resolvedEntry === dpuAppEntryPath) dpuApplication = href;
      if (resolvedEntry === staticActAppEntryPath) staticActivationApplication = href;
      if (resolvedEntry === streamingEntryPath) coordinatorOutput = output;
      if (resolvedEntry === streamingHostsEntryPath) {
        if (templateHostRuntime) throw new Error('Streaming fixture bundled two template-host runtimes.');
        templateHostRuntime = href;
      }
    }
  }
  if (!application || !bundledApplication || !dpuApplication || !staticActivationApplication || !templateHostRuntime || !coordinatorOutput) {
    throw new Error('Streaming fixture is missing an application, streaming, or lazy template-host entry.');
  }
  const closure = new Set([coordinatorOutput]);
  for (const output of closure) {
    for (const dependency of built.metafile.outputs[output].imports) {
      if (dependency.kind === 'import-statement' && !dependency.external) closure.add(dependency.path);
    }
  }
  closure.delete(coordinatorOutput);
  const imports = [...closure].sort((a, b) =>
    built.metafile.outputs[b].bytes - built.metafile.outputs[a].bytes ||
    Buffer.compare(Buffer.from(a), Buffer.from(b)),
  );
  const assets: StreamingFixtureAssets = {
    coordinator: {
      src: servedUrl(coordinatorOutput), imports: imports.map(servedUrl),
      inputs: [coordinatorOutput, ...imports].flatMap(output =>
        Object.keys(built.metafile.outputs[output].inputs)
          .map(name => name.replaceAll('\\', '/'))),
    },
    application,
    templateHostRuntime,
  };
  const assetJson = JSON.stringify(assets);
  let head = '';
  for (const href of assets.coordinator.imports) {
    head += `<link rel="modulepreload" href="${attribute(href)}">`;
  }
  head += `<script type="module" async src="${attribute(assets.coordinator.src)}"></script>`;
  const scriptTagFor = (src: string, isEarly: boolean): string =>
    isEarly
      ? `<script type="module" async src="${attribute(src)}"></script>`
      : `<script type="module" src="${attribute(src)}" fetchpriority="low"></script>`;
  const dpuEarlyScript = scriptTagFor(dpuApplication, true);
  const protocols = new Map<string, Protocol>();
  for (const [entry, prepared] of preparedMap) {
    const compiled = prepared.finish({ projectionManifests: [projectionPath] });
    if (!compiled.protocol?.length) {
      throw new Error(`Streaming fixture compiled no protocol for ${entry}.`);
    }
    protocols.set(entry, new Protocol(compiled.protocol, { plugin: 'webui' }));
  }

  const preparedLightRouted = prepareBuild({
    appDir: resolve(fixturePath, 'src'),
    entry: 'light-routed.html',
    dom: 'light',
    css: 'link',
    plugin: 'webui',
    keepClientTemplates: true,
  });
  if (!preparedLightRouted.jsClientFiles || !preparedLightRouted.jsClientEntry) {
    throw new Error('Streaming fixture emitted no AOT client modules for light-routed.html.');
  }
  const lightAotDir = resolve(aotRoot, 'light-routed');
  writeAotClientFiles(lightAotDir, preparedLightRouted.jsClientFiles);
  const lightRegisterPath = resolve(aotRoot, 'light-routed-register.ts');
  const lightRoutesImport = preparedLightRouted.jsClientRoutesEntry
    ? `import { loadRouteAotClient } from ${JSON.stringify(`./light-routed/${preparedLightRouted.jsClientRoutesEntry}`)};\n` +
      `(window as unknown as { __lightAotRoutes?: (path: string) => Promise<unknown> }).__lightAotRoutes = loadRouteAotClient;\n` +
      `void loadRouteAotClient(location.pathname);\n`
    : '';
  writeFileSync(
    lightRegisterPath,
    `${LICENSE_HEADER}import { registerAotClient } from ${JSON.stringify(`./light-routed/${preparedLightRouted.jsClientEntry}`)};\n` +
      `registerAotClient();\n${lightRoutesImport}`,
    'utf-8',
  );
  const lightEntryPath = resolve(aotRoot, 'light-routed-entry.ts');
  writeFileSync(
    lightEntryPath,
    `${LICENSE_HEADER}import './light-routed-register.ts';\nimport ${JSON.stringify(toPosixRelative(aotRoot, resolve(fixturePath, 'light-routed-app.ts')))};\n`,
    'utf-8',
  );
  const lightOutDir = resolve(outDir, 'light-routed');
  const lightProjectionPath = resolve(outDir, 'light-routed-projection.json');
  const lightBuilt = await bundleFixtureClient({
    project: workspaceRoot,
    entries: { 'light-routed-app': lightEntryPath },
    outDir: lightOutDir,
    publicPath: `${publicPath}light-routed/`,
    entryNames: '[name]-[hash].js',
    chunkNames: 'chunks/[name]-[hash].js',
    format: 'esm',
    target: 'es2022',
    minify: true,
    tsconfig,
    defines: { __WEBUI_DEV__: 'false' },
    manifestPath: lightProjectionPath,
  });
  let lightAppHref: string | undefined;
  for (const [output, details] of Object.entries(lightBuilt.metafile.outputs)) {
    if (details.entryPoint && resolve(workspaceRoot, details.entryPoint) === lightEntryPath) {
      lightAppHref =
        `${publicPath}light-routed/` +
        relative(lightOutDir, resolve(workspaceRoot, output)).split(sep).join('/');
    }
  }
  if (!lightAppHref) {
    throw new Error('Streaming fixture failed to bundle light-routed-app.');
  }
  const lightAppScript = `<script type="module" async src="${attribute(lightAppHref)}"></script>`;
  const compiledLightRouted = preparedLightRouted.finish({ projectionManifests: [lightProjectionPath] });
  if (!compiledLightRouted.protocol?.length) {
    throw new Error('Streaming fixture compiled no protocol for light-routed.html.');
  }
  const lightRoutedProtocol = new Protocol(compiledLightRouted.protocol, { plugin: 'webui' });
  const lightControllers = new Map<string, (action: string) => void>();

  const state = {
    count: 0,
    label: 'Ready',
    showBadge: false,
    shellLabel: 'initial',
    noteText: 'Streamed pure HTML',
    counterLabel: 'Fast',
  };
  const pending = new Map<string, () => void>();
  const dpuControllers = new Map<string, (action: string) => void>();
  const staticTemplates = JSON.stringify({ staticHosts: ['test-stream-static'] });

  return ({ req, res, url, send }): boolean => {
    if (url.pathname === '/streaming-bootstrap/assets') {
      send(200, assetJson, 'application/json');
      return true;
    }
    if (url.pathname === '/streaming-bootstrap/static-templates') {
      send(200, staticTemplates, 'application/json');
      return true;
    }
    if (url.pathname === '/streaming-bootstrap/release' && req.method === 'POST') {
      pending.get(url.searchParams.get('id') ?? '')?.();
      send(204, '');
      return true;
    }
    if (url.pathname === '/streaming-bootstrap/dpu-step' && req.method === 'POST') {
      const id = url.searchParams.get('id') ?? '';
      const action = url.searchParams.get('action') ?? 'finish';
      dpuControllers.get(id)?.(action);
      send(204, '');
      return true;
    }
    if (url.pathname === '/streaming-bootstrap/light-step' && req.method === 'POST') {
      const id = url.searchParams.get('id') ?? '';
      const action = url.searchParams.get('action') ?? 'finish';
      lightControllers.get(id)?.(action);
      send(204, '');
      return true;
    }
    if (
      url.pathname === '/streaming-bootstrap/light-routed' ||
      url.pathname === '/streaming-bootstrap/light-routed/' ||
      url.pathname === '/streaming-bootstrap/light-routed/about'
    ) {
      const isPartial =
        req.headers['x-webui-partial'] === '1' ||
        (req.headers.accept ?? '').includes('application/x-ndjson');
      if (isPartial) {
        const isAbout = url.pathname.endsWith('/about');
        const routeState = isAbout
          ? {
              appTitle: 'Light Workspace',
              footerText: 'Shell Footer',
              shellClicks: 0,
              aboutTitle: 'About via NDJSON',
              clicks: 0,
            }
          : {
              appTitle: 'Light Workspace',
              footerText: 'Shell Footer',
              shellClicks: 0,
              heading: 'Home via NDJSON',
              pageClicks: 0,
              noteClicks: 0,
              clicks: 0,
              labelA: 'Soft A',
              labelB: 'Soft B',
              noteText: 'Soft Note C',
              tailText: 'After slots',
            };
        const inv = typeof req.headers['x-webui-style-inventory'] === 'string'
          ? req.headers['x-webui-style-inventory']
          : '';
        const partialJson = lightRoutedProtocol.renderPartial(
          routeState,
          'light-routed.html',
          url.pathname,
          inv,
        );
        const parsed = JSON.parse(partialJson) as Record<string, unknown> & {
          state?: Record<string, unknown>;
          chain?: Array<{ state?: Record<string, unknown> }>;
        };
        const projected = parsed.state ?? null;
        const states = (parsed.chain ?? []).map((entry, idx) =>
          idx === 0 ? null : (entry.state ?? projected),
        );
        if (parsed.chain) {
          for (const entry of parsed.chain) delete entry.state;
        }
        delete parsed.state;
        res.writeHead(200, { 'Content-Type': 'application/x-ndjson; charset=utf-8' });
        res.write(`${JSON.stringify(parsed)}\n`);
        res.write(`${JSON.stringify({ states })}\n`);
        res.end();
        return true;
      }

      const id = url.searchParams.get('id') ?? '';
      if (!id || id.length > 128 || lightControllers.has(id) || lightControllers.size >= 32) {
        send(400, 'A unique streaming fixture id is required.');
        return true;
      }
      const simulateNonDpu = url.searchParams.has('simulateNonDpu');
      const writeChunk = (buf: Buffer): void => {
        if (!simulateNonDpu) {
          res.write(buf);
          return;
        }
        const rewritten = buf
          .toString('utf8')
          .replaceAll('<?start ', '<!--?start ')
          .replaceAll('<?marker ', '<!--?marker ')
          .replaceAll('<?end>', '<!--?end-->')
          .replaceAll(/<!--\?(start|marker) name="(wb\d+)">/g, '<!--?$1 name="$2"-->');
        res.write(rewritten);
      };
      res.setHeader(
        'Content-Security-Policy',
        "script-src 'self' 'nonce-streaming-fixture'; style-src 'self' 'unsafe-inline'; object-src 'none'" +
          (url.searchParams.has('trusted') ? "; require-trusted-types-for 'script'; trusted-types webui" : ''),
      );
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      const session = lightRoutedProtocol.streamResponse({
        entry: 'light-routed.html',
        requestPath: url.pathname,
        nonce: 'streaming-fixture',
        headInject: head + lightAppScript,
        bodyInject: '',
      });
      const shellState = {
        appTitle: 'Light Workspace',
        footerText: 'Shell Footer',
        shellClicks: 0,
        heading: 'Home Dashboard',
        pageClicks: 0,
        noteClicks: 0,
        clicks: 0,
        tailText: 'After slots',
      };
      const boundaries = new Map<string, number>();
      let step: StreamStep = session.start(shellState);
      writeChunk(step.bytes);
      // Defer all 3 inner boundaries so <test-light-shell> closes and hydrates early!
      while (!step.done && step.boundary) {
        boundaries.set(step.boundary.name, step.boundary.instanceId);
        step = session.advance();
        writeChunk(step.bytes);
      }
      const cleanup = (): void => {
        clearTimeout(timeout);
        lightControllers.delete(id);
        res.off('close', cleanup);
      };
      let updatableSlotCId: number | undefined;
      const handleAction = (action: string): void => {
        if (action === 'slot-b') {
          const bid = boundaries.get('slot-b');
          if (bid !== undefined) {
            boundaries.delete('slot-b');
            writeChunk(session.resume(bid, { labelB: 'Widget B' }, 'final').bytes);
          }
          return;
        }
        if (action === 'slot-c' || action === 'slot-c-updatable') {
          const bid = boundaries.get('slot-c');
          if (bid !== undefined) {
            boundaries.delete('slot-c');
            const mode = action === 'slot-c-updatable' ? 'updatable' : 'final';
            if (mode === 'updatable') updatableSlotCId = bid;
            writeChunk(session.resume(bid, { noteText: 'Loaded Note C' }, mode).bytes);
          }
          return;
        }
        if (action === 'update-c') {
          if (updatableSlotCId !== undefined) {
            writeChunk(session.update(updatableSlotCId, { noteText: 'Updated Note C' }));
          }
          return;
        }
        if (action === 'slot-a') {
          const bid = boundaries.get('slot-a');
          if (bid !== undefined) {
            boundaries.delete('slot-a');
            writeChunk(session.resume(bid, { labelA: 'Widget A' }, 'final').bytes);
          }
          return;
        }
        if (action === 'finish') {
          for (const [name, bid] of [...boundaries]) {
            boundaries.delete(name);
            writeChunk(session.resumeCurrent(bid, 'final').bytes);
          }
          const done = session.advance();
          writeChunk(done.bytes);
          cleanup();
          res.end();
        }
      };
      const timeout = setTimeout(() => {
        cleanup();
        res.destroy();
      }, 30_000);
      timeout.unref();
      lightControllers.set(id, handleAction);
      res.once('close', cleanup);
      return true;
    }
    if (url.pathname === '/streaming-bootstrap/dpu.html') {
      const protocol = protocols.get('dpu.html');
      if (!protocol) throw new Error('Streaming fixture has no DPU protocol.');
      const id = url.searchParams.get('id') ?? '';
      if (!id || id.length > 128 || dpuControllers.has(id) || dpuControllers.size >= 32) {
        send(400, 'A unique streaming fixture id is required.');
        return true;
      }
      const simulateNonDpu = url.searchParams.has('simulateNonDpu');
      const writeChunk = (buf: Buffer): void => {
        if (!simulateNonDpu) {
          res.write(buf);
          return;
        }
        const rewritten = buf
          .toString('utf8')
          .replaceAll('<?start ', '<!--?start ')
          .replaceAll('<?marker ', '<!--?marker ')
          .replaceAll('<?end>', '<!--?end-->')
          .replaceAll(/<!--\?(start|marker) name="(wb\d+)">/g, '<!--?$1 name="$2"-->');
        res.write(rewritten);
      };
      res.setHeader(
        'Content-Security-Policy',
        "script-src 'self' 'nonce-streaming-fixture'; style-src 'self' 'unsafe-inline'; object-src 'none'" +
          (url.searchParams.has('trusted') ? "; require-trusted-types-for 'script'; trusted-types webui" : ''),
      );
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      const session = protocol.streamResponse({
        entry: 'dpu.html',
        nonce: 'streaming-fixture',
        headInject: head + dpuEarlyScript,
        bodyInject: '',
      });
      const boundaries = new Map<string, number>();
      let step: StreamStep = session.start(state);
      writeChunk(step.bytes);
      // Defer all 3 boundaries via advance() so the full shell + fallbacks flush immediately.
      while (!step.done && step.boundary) {
        boundaries.set(step.boundary.name, step.boundary.instanceId);
        step = session.advance();
        writeChunk(step.bytes);
      }
      const cleanup = (): void => {
        clearTimeout(timeout);
        dpuControllers.delete(id);
        res.off('close', cleanup);
      };
      let pendingSplitTail: Buffer | undefined;
      const handleAction = (action: string): void => {
        if (action === 'fast-counter') {
          const bid = boundaries.get('fast-counter');
          if (bid !== undefined) {
            boundaries.delete('fast-counter');
            writeChunk(session.resume(bid, { ...state, count: 10, counterLabel: 'Fast' }, 'final').bytes);
          }
          return;
        }
        if (action === 'scriptless-note') {
          const bid = boundaries.get('scriptless-note');
          if (bid !== undefined) {
            boundaries.delete('scriptless-note');
            writeChunk(session.resume(bid, { ...state, noteText: 'Patched out of order' }, 'final').bytes);
          }
          return;
        }
        if (action === 'scriptless-split-1') {
          const bid = boundaries.get('scriptless-note');
          if (bid !== undefined) {
            boundaries.delete('scriptless-note');
            const full = Buffer.from(
              session.resume(bid, { ...state, noteText: 'Split across TCP chunks' }, 'final').bytes,
            );
            const splitAt = full.indexOf('across');
            if (splitAt > 0) {
              pendingSplitTail = full.subarray(splitAt);
              writeChunk(full.subarray(0, splitAt));
            } else {
              writeChunk(full);
            }
          }
          return;
        }
        if (action === 'scriptless-split-2') {
          if (pendingSplitTail) {
            const tail = pendingSplitTail;
            pendingSplitTail = undefined;
            writeChunk(tail);
          }
          return;
        }
        if (action === 'slow-parent') {
          const bid = boundaries.get('slow-parent');
          if (bid !== undefined) {
            boundaries.delete('slow-parent');
            writeChunk(session.resume(bid, { ...state, count: 0 }, 'updatable').bytes);
            writeChunk(session.update(bid, { count: 5 }));
          }
          return;
        }
        if (action === 'coalesced') {
          const chunks: Buffer[] = [];
          const fastId = boundaries.get('fast-counter');
          if (fastId !== undefined) {
            boundaries.delete('fast-counter');
            chunks.push(session.resume(fastId, { ...state, count: 10, counterLabel: 'Fast' }, 'final').bytes);
          }
          const slowId = boundaries.get('slow-parent');
          if (slowId !== undefined) {
            boundaries.delete('slow-parent');
            chunks.push(session.resume(slowId, { ...state, count: 0 }, 'updatable').bytes);
            chunks.push(session.update(slowId, { count: 5 }));
          }
          if (chunks.length > 0) writeChunk(Buffer.concat(chunks));
          return;
        }
        if (action === 'finish') {
          // Resolve any remaining deferred boundaries before closing.
          for (const [name, bid] of [...boundaries]) {
            boundaries.delete(name);
            writeChunk(session.resumeCurrent(bid, 'final').bytes);
          }
          const done = session.advance();
          writeChunk(done.bytes);
          cleanup();
          res.end();
        }
      };
      const timeout = setTimeout(() => {
        cleanup();
        res.destroy();
      }, 30_000);
      timeout.unref();
      dpuControllers.set(id, handleAction);
      res.once('close', cleanup);
      if (url.searchParams.has('immediate')) {
        handleAction('fast-counter');
        handleAction('scriptless-note');
        handleAction('slow-parent');
        handleAction('finish');
      }
      return true;
    }
    if (url.pathname === '/streaming-bootstrap/static-activation.html') {
      const protocol = protocols.get('static-activation.html');
      if (!protocol) throw new Error('Streaming fixture has no static-activation protocol.');
      const id = url.searchParams.get('id') ?? '';
      if (!id || id.length > 128 || pending.has(id) || pending.size >= 32) {
        send(400, 'A unique streaming fixture id is required (at most 32 concurrent streams).');
        return true;
      }
      res.setHeader(
        'Content-Security-Policy',
        "script-src 'self' 'nonce-streaming-fixture'; style-src 'self' 'unsafe-inline'; object-src 'none'",
      );
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      const initialItems = [
        { label: 'Alpha', active: true },
        { label: 'Beta', active: false },
        { label: 'Gamma', active: true },
      ];
      const actState = {
        filter: 'all',
        banner: 'Loaded items',
        allItems: initialItems,
        visibleItems: initialItems,
        summary: { count: 3, mode: 'all' },
        label: 'Initial A',
      };
      const session = protocol.streamResponse({
        entry: 'static-activation.html',
        nonce: 'streaming-fixture',
        headInject: head + scriptTagFor(staticActivationApplication, true),
        bodyInject: '',
      });
      let step: StreamStep = session.start(actState);
      res.write(step.bytes);
      const holdSecondDormant = url.searchParams.has('two-stage');
      const advanceBoundary = (): void => {
        const boundary = step.boundary;
        if (!boundary) return;
        const nextState = boundary.name === 'dormant-b'
          ? { ...actState, label: 'Initial B' }
          : actState;
        step = session.resume(boundary.instanceId, nextState, 'final');
        res.write(step.bytes);
      };
      while (!step.done) {
        if (step.boundary) {
          if (holdSecondDormant && step.boundary.name === 'dormant-b') break;
          advanceBoundary();
        } else {
          step = session.advance();
          res.write(step.bytes);
        }
      }
      if (step.done) {
        res.end();
        return true;
      }
      const cleanup = (): void => {
        clearTimeout(timeout);
        pending.delete(id);
        res.off('close', cleanup);
      };
      const finish = (): void => {
        cleanup();
        while (!step.done) {
          if (step.boundary) advanceBoundary();
          else {
            step = session.advance();
            res.write(step.bytes);
          }
        }
        res.end();
      };
      const timeout = setTimeout(() => {
        cleanup();
        res.destroy();
      }, 30_000);
      timeout.unref();
      pending.set(id, finish);
      res.once('close', cleanup);
      return true;
    }
    if (url.pathname !== '/streaming-bootstrap/fixture.html') return false;
    const staticOnly = url.searchParams.has('static');
    const entry = staticOnly ? 'static.html' :
      url.searchParams.has('bundled') ? 'bundled.html' : 'page.html';
    const protocol = protocols.get(entry);
    if (!protocol) throw new Error(`Streaming fixture has no protocol for ${entry}.`);
    const early = url.searchParams.has('early');
    const appSrc = entry === 'bundled.html' ? bundledApplication : application;
    const options = {
      entry,
      nonce: 'streaming-fixture',
      headInject: early ? head + scriptTagFor(appSrc, true) : head,
      bodyInject: staticOnly || early ? '' : scriptTagFor(appSrc, false),
    };
    if (url.searchParams.has('ordinary')) {
      send(200, protocol.render({
        ...state,
        $webui: { headEnd: options.headInject, bodyEnd: options.bodyInject },
      }, { entry }), 'text/html; charset=utf-8');
      return true;
    }
    res.setHeader(
      'Content-Security-Policy',
      "script-src 'self' 'nonce-streaming-fixture'; style-src 'self' 'unsafe-inline'; object-src 'none'" +
        (url.searchParams.has('trusted') ? "; require-trusted-types-for 'script'; trusted-types webui" : ''),
    );
    const id = url.searchParams.get('id') ?? '';
    if (!id || id.length > 128 || pending.has(id) || pending.size >= 32) {
      send(400, 'A unique streaming fixture id is required (at most 32 concurrent streams).');
      return true;
    }
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    const session = protocol.streamResponse(options);
    let step: StreamStep = session.start(state);
    res.write(step.bytes);
    const commit = (): void => {
      const boundary = step.boundary;
      if (!boundary) throw new Error('Streaming fixture expected a pending boundary.');
      const updatable = boundary.name === 'first';
      step = session.resume(boundary.instanceId, state, updatable ? 'updatable' : 'final');
      res.write(step.bytes);
      if (updatable) res.write(session.update(boundary.instanceId, { count: 1 }));
    };
    if (!url.searchParams.has('before') && step.boundary) commit();
    const cleanup = (): void => {
      clearTimeout(timeout);
      pending.delete(id);
      res.off('close', cleanup);
    };
    const finish = (): void => {
      cleanup();
      while (!step.done) {
        if (step.boundary) {
          commit();
        } else {
          step = session.advance();
          res.write(step.bytes);
        }
      }
      res.end();
    };
    const timeout = setTimeout(() => res.destroy(), 30_000);
    timeout.unref();
    pending.set(id, finish);
    res.once('close', cleanup);
    return true;
  };
}
