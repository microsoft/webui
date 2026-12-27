// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import './browser-shim.js';
import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { WebUIRouter } from './router.js';
import { ndjson } from './ndjson.js';
import { hasDeferredStream, startDeferredStream } from './partial-response.js';
import { jsonTransport } from './transport.js';
import { navigationCache } from './cache.js';
import { readJsonPartial } from './partial-json.js';
import { routeBoundaries } from './boundaries.js';
import { viewTransitions } from './view-transitions.js';
import { injectCssLinks } from './templates.js';
import { validateRoutes } from './diagnostics.js';
import { PendingState } from './pending.js';
import { routeActions } from './actions.js';
import { routePreload } from './preload.js';

interface PartialRouter {
  fetchPartial(path: string): Promise<unknown>;
  deferredReader: Promise<void> | null;
  partialControllers: Set<AbortController>;
}

test('selected action and preload listeners are ready before start returns', t => {
  window.__webui = { inventory: '', nonce: '' };
  const listeners = new Map<string, EventListenerOrEventListenerObject>();
  t.mock.method(document, 'addEventListener', (type: string, listener: EventListenerOrEventListenerObject) => {
    listeners.set(type, listener);
  });
  t.mock.method(document, 'removeEventListener', (type: string) => { listeners.delete(type); });
  const preload = routePreload();
  assert.equal(listeners.size, 0, 'selecting a policy does not install it');
  preload.prepare();
  assert.ok(listeners.has('pointermove'), 'early intent preparation is explicit');
  const router = new WebUIRouter();
  try {
    router.start({ cache: navigationCache(), preload, actions: routeActions() });
    assert.ok(listeners.has('submit'));
    assert.ok(listeners.has('pointermove'));
    assert.throws(() => router.start(), /already started/);
    assert.throws(() => preload.prepare(), /before router.start/);
    assert.ok(listeners.has('submit'), 'a rejected reconfiguration does not destroy the active router');
  } finally {
    router.destroy();
  }
  assert.equal(listeners.has('submit'), false);
  assert.equal(listeners.has('pointermove'), false);
  assert.equal(preload.prepared, undefined);
});

test('a declared preload policy can be disposed after adoption without retaining listeners', t => {
  let count = 0;
  t.mock.method(document, 'addEventListener', () => { count++; });
  t.mock.method(document, 'removeEventListener', () => { count--; });
  const policy = routePreload();
  const dispose = policy.install({
    basePath: '', excludePaths: [], currentRequestPath: '/', inventory: '',
    hasCache: () => false, storeCache() {}, fetchPartial: async () => null,
  });
  assert.equal(count, 2);
  policy.destroy();
  dispose();
  assert.equal(count, 0);
});

test('lean routing requests JSON without opting into streaming negotiation', async t => {
  window.__webui = Object.assign({ inventory: '', nonce: '' }, { templates: {} });
  let accept = '';
  t.mock.method(globalThis, 'fetch', async (_input: unknown, options?: RequestInit) => {
    accept = new Headers(options?.headers).get('accept') ?? '';
    return Response.json({ chain: [], templates: {}, path: '/json' });
  });
  const router = new WebUIRouter();
  const data = await (router as unknown as PartialRouter).fetchPartial('/json');
  assert.ok(data);
  assert.equal(accept, 'application/json');
  router.destroy();
});

test('selecting NDJSON readies the partial decoder without changing commit ownership', async t => {
  window.__webui = Object.assign({ inventory: '', nonce: '' }, { templates: {} });
  let accept = '';
  t.mock.method(globalThis, 'fetch', async (_input: unknown, options?: RequestInit) => {
    accept = new Headers(options?.headers).get('accept') ?? '';
    return new Response('{"chain":[],"templates":{},"path":"/stream"}\n{"states":[]}\n', {
      headers: { 'content-type': 'application/x-ndjson' },
    });
  });
  const router = new WebUIRouter();
  router.start({ transport: ndjson() });
  const internals = router as unknown as PartialRouter;
  const data = await internals.fetchPartial('/stream') as Parameters<typeof startDeferredStream>[0];
  assert.ok(data);
  assert.equal(accept, 'application/x-ndjson, application/json');
  assert.equal(internals.deferredReader, null);
  startDeferredStream(data);
  assert.ok(internals.deferredReader);
  await internals.deferredReader;
  router.destroy();
});

test('ndjson transport transparently accepts buffered application/json responses without a deferred reader', async t => {
  let contentType = 'application/json';
  let accept = '';
  t.mock.method(globalThis, 'fetch', async (_input: unknown, options?: RequestInit) => {
    accept = new Headers(options?.headers).get('accept') ?? '';
    return new Response(
      JSON.stringify({ chain: [], templates: {}, path: '/buffered', state: { greeting: 'ok' } }),
      { headers: { 'content-type': contentType } },
    );
  });

  for (const nextContentType of ['application/json', 'application/json; charset=utf-8']) {
    contentType = nextContentType;
    accept = '';
    window.__webui = Object.assign({ inventory: '', nonce: '' }, { templates: {} });
    const router = new WebUIRouter();
    router.start({ transport: ndjson() });
    const internals = router as unknown as PartialRouter;
    try {
      const data = await internals.fetchPartial('/buffered') as Parameters<typeof startDeferredStream>[0] & {
        path?: string;
        state?: Record<string, unknown>;
      };
      assert.ok(data);
      assert.equal(accept, 'application/x-ndjson, application/json');
      assert.equal(data.path, '/buffered');
      assert.deepEqual(data.state, { greeting: 'ok' });
      assert.equal(hasDeferredStream(data), false);
      assert.equal(internals.deferredReader, null);
    } finally {
      router.destroy();
    }
  }
});

test('jsonTransport accepts application/json and rejects application/x-ndjson', async () => {
  const signal = new AbortController().signal;
  const jsonOk = await jsonTransport.read(
    new Response(JSON.stringify({ chain: [], path: '/ok' }), {
      headers: { 'content-type': 'application/json' },
    }),
    signal,
  );
  assert.deepEqual(jsonOk, { data: { chain: [], path: '/ok' } });

  await assert.rejects(
    jsonTransport.read(
      new Response('{"chain":[],"path":"/bad"}\n', {
        headers: { 'content-type': 'application/x-ndjson' },
      }),
      signal,
    ),
    /Received NDJSON for JSON-only delivery/,
  );
});

test('invalid policy flags fail with actionable configuration errors', () => {
  for (const [config, capability] of [
    ['{"cache":{}}', 'navigationCache'],
    ['{"preload":true}', 'routePreload'],
    ['{"actions":true}', 'routeActions'],
    ['{"transport":{}}', 'transport'],
  ]) {
    assert.throws(() => new WebUIRouter().start(JSON.parse(config)), new RegExp(capability));
  }
});

test('explicit cache and boundary implementations can be composed independently', () => {
  const cache = navigationCache({ staleTime: 1000, gcTime: 2000, maxEntries: 2 });
  assert.equal(cache.has('/missing'), false);
  const previous = Object.getOwnPropertyDescriptor(document.body, 'querySelectorAll');
  Object.defineProperty(document.body, 'querySelectorAll', { configurable: true, value: () => [] });
  try {
    assert.equal(routeBoundaries.pending([], '/missing'), null);
    assert.equal(routeBoundaries.error([], '/missing'), null);
  } finally {
    if (previous) Object.defineProperty(document.body, 'querySelectorAll', previous);
    else Reflect.deleteProperty(document.body, 'querySelectorAll');
  }
  const pending = routeBoundaries.create();
  assert.ok(!(pending instanceof Promise));
  pending.destroy();
  validateRoutes([]);
});

for (const start of [false, true]) {
  test(`the partial deadline releases a ${start ? 'started' : 'unread'} state tail`, async t => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    window.__webui = Object.assign({ inventory: '', nonce: '' }, { templates: {} });
    let signal: AbortSignal | null | undefined;
    let cancelled = false;
    const response = new Response(new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode('{"chain":[],"templates":{},"path":"/slow"}\n'));
      },
      cancel() { cancelled = true; },
    }), { headers: { 'content-type': 'application/x-ndjson' } });
    t.mock.method(globalThis, 'fetch', async (_input: unknown, options?: RequestInit) => {
      signal = options?.signal;
      return response;
    });
    const router = new WebUIRouter();
    router.start({ transport: ndjson() });
    const internals = router as unknown as PartialRouter;
    try {
      const data = await internals.fetchPartial('/slow') as Parameters<typeof startDeferredStream>[0];
      assert.ok(data);
      if (start) startDeferredStream(data);
      const pending = internals.deferredReader;
      if (start) assert.ok(pending);
      else assert.equal(pending, null);
      t.mock.timers.tick(10_001);
      await pending;
      assert.equal(signal?.aborted, true);
      assert.equal(cancelled, true);
      assert.equal(response.body?.locked, false);
      assert.equal(internals.partialControllers.size, 0);
    } finally {
      router.destroy();
    }
  });
}

test('boundary requests reuse one synchronous instance and destruction releases it', () => {
  let creations = 0;
  let destroyed = false;
  const pending = new PendingState();
  pending.destroy = () => { destroyed = true; };
  const router = new WebUIRouter();
  router.start({
    boundaries: {
      ...routeBoundaries,
      create: () => { creations++; return pending; },
    },
  });
  const internals = router as unknown as {
    pendingState(): PendingState;
    pending: PendingState | null;
  };
  const first = internals.pendingState();
  const second = internals.pendingState();
  assert.equal(creations, 1);
  assert.equal(first, pending);
  assert.equal(second, pending);
  router.destroy();
  assert.equal(destroyed, true);
  assert.equal(internals.pending, null);
});

test('the transition capability guards unsupported browsers and removes its own style', t => {
  const original = document.startViewTransition;
  Object.defineProperty(document, 'startViewTransition', { configurable: true, writable: true, value: undefined });
  assert.equal(viewTransitions.supported(), false);
  viewTransitions.install()();
  let removed = false;
  const style = { textContent: '', nonce: '', remove() { removed = true; } };
  t.mock.method(document, 'createElement', () => style as unknown as HTMLStyleElement);
  t.mock.method(document.head, 'appendChild', <T extends Node>(node: T): T => node);
  Object.defineProperty(document, 'startViewTransition', {
    configurable: true, writable: true,
    value: (commit: () => void) => { commit(); return { updateCallbackDone: Promise.resolve() }; },
  });
  try {
    window.__webui = { nonce: 'nonce' };
    const dispose = viewTransitions.install();
    assert.equal(style.textContent, '@view-transition { navigation: none; }');
    assert.equal(style.nonce, 'nonce');
    let committed = false;
    viewTransitions.startViewTransition(() => { committed = true; });
    assert.equal(committed, true);
    dispose();
    assert.equal(removed, true);

    // Falls back to <meta name="webui-nonce"> when window.__webui.nonce is absent.
    style.nonce = '';
    window.__webui = {};
    t.mock.method(document, 'querySelector', (sel: string) =>
      sel === 'meta[name="webui-nonce"]' ? { content: 'meta-vt-nonce' } as unknown as HTMLMetaElement : null);
    const disposeMeta = viewTransitions.install();
    assert.equal(style.nonce, 'meta-vt-nonce');
    disposeMeta();
  } finally {
    document.startViewTransition = original;
  }
});

test('injectCssLinks propagates CSP nonce from window.__webui.nonce or meta[name="webui-nonce"]', t => {
  const appended: Array<{ rel: string; href: string; nonce: string }> = [];
  t.mock.method(document, 'createElement', () => ({ rel: '', href: '', nonce: '' }) as unknown as HTMLLinkElement);
  t.mock.method(document.head, 'appendChild', <T extends Node>(node: T): T => {
    appended.push(node as unknown as { rel: string; href: string; nonce: string });
    return node;
  });
  t.mock.method(document, 'querySelector', (sel: string) =>
    sel === 'meta[name="webui-nonce"]' ? { content: 'meta-css-nonce' } as unknown as HTMLMetaElement : null);

  const prev = window.__webui;
  try {
    const seen = new Set<string>();
    window.__webui = {};
    injectCssLinks({ css: ['/meta.css'] }, seen);
    assert.equal(appended[0].nonce, 'meta-css-nonce');

    window.__webui = { nonce: 'global-css-nonce' };
    injectCssLinks({ css: ['/global.css'] }, seen);
    assert.equal(appended[1].nonce, 'global-css-nonce');
  } finally {
    window.__webui = prev;
  }
});

test('the JSON resource reader validates shape and respects cancellation', async () => {
  const context = { nonce: '', injectedCss: new Set<string>(), updateInventory() {} };
  await assert.rejects(readJsonPartial(Response.json([]), context), /must be a JSON object/);
  const controller = new AbortController();
  controller.abort();
  assert.equal(
    await readJsonPartial(Response.json({ templates: { 'x-cancelled': { h: '' } } }), context, controller.signal),
    null,
  );
});

test('router.start() fails in dev when SSR chain contains a scriptless th:1 route component without staticHosts', () => {
  const previous = window.__webui;
  try {
    window.__webui = {
      chain: [{ component: 'scriptless-route', path: '/', params: {} }],
      templates: { 'scriptless-route': { v: 8, h: '<main></main>', th: 1 } },
    };
    const router = new WebUIRouter();
    assert.throws(
      () => router.start(),
      /Pass \{ staticHosts \} to startRuntime\(\) before mounting scriptless <scriptless-route>/,
    );

    // Succeeds once staticHosts has registered itself (__th).
    (window.__webui as { __th?: number }).__th = 1;
    assert.doesNotThrow(() => router.start());
    router.destroy();
  } finally {
    window.__webui = previous;
  }
});
