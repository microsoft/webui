// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { beforeEach, test } from 'node:test';
import { registerTemplateData } from './template-registry.js';
import { finishRenderTask, startRenderTask } from './render-completion.js';
import {
  prefetchLazy,
  resetPrefetchLazyStateForTests,
} from './lazy-prefetch-entry.js';

interface RecordedRequest {
  readonly url: string;
  readonly priority: string | undefined;
  readonly mode?: RequestMode;
}

const requests: RecordedRequest[] = [];
const handlers = new Map<string, (signal?: AbortSignal) => Promise<Response> | Response>();
const modulePreloads: string[] = [];
const preloadElements: Array<{
  href: string;
  nonce: string;
  removed: boolean;
  listeners: Map<string, () => void>;
}> = [];
let autoFirePreload: 'load' | 'error' | 'manual' = 'load';
let saveData = false;
let mockReadyState = 'complete';
let mockNonceMeta: string | null = null;

const mockBrowser = Object.assign(new EventTarget(), {
  __webui: {} as WebUIRuntimeGlobal,
});

const mockHead = {
  appendChild(el: { href: string; nonce: string; removed: boolean; listeners: Map<string, () => void> }): void {
    modulePreloads.push(el.href);
    preloadElements.push(el);
    if (autoFirePreload === 'load') {
      queueMicrotask(() => el.listeners.get('load')?.());
    } else if (autoFirePreload === 'error') {
      queueMicrotask(() => el.listeners.get('error')?.());
    }
  },
  querySelector(sel: string): object | null {
    return preloadElements.some(el => !el.removed && sel.includes(el.href)) ? {} : null;
  },
};

beforeEach(() => {
  requests.length = 0;
  handlers.clear();
  modulePreloads.length = 0;
  preloadElements.length = 0;
  autoFirePreload = 'load';
  saveData = false;
  mockReadyState = 'complete';
  mockNonceMeta = null;
  mockBrowser.__webui = {};
  resetPrefetchLazyStateForTests();

  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: mockBrowser,
  });
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: {
      baseURI: 'https://example.test/app/',
      defaultView: mockBrowser,
      get readyState() { return mockReadyState; },
      head: mockHead,
      getElementById: () => null,
      querySelector: (sel: string) => sel === 'meta[name="webui-nonce"]' && mockNonceMeta !== null
        ? { content: mockNonceMeta }
        : null,
      createElement(tag: string) {
        const listeners = new Map<string, () => void>();
        return {
          tagName: tag.toUpperCase(),
          rel: '',
          href: '',
          nonce: '',
          removed: false,
          listeners,
          addEventListener(type: string, cb: () => void) { listeners.set(type, cb); },
          removeEventListener(type: string) { listeners.delete(type); },
          remove() { this.removed = true; },
        };
      },
    },
  });
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: {
      get connection() {
        return { saveData };
      },
    },
  });
  Object.defineProperty(globalThis, 'customElements', {
    configurable: true,
    value: { get: () => true },
  });
  Object.defineProperty(globalThis, 'fetch', {
    configurable: true,
    value: async (input: string, init?: RequestInit & { priority?: string }) => {
      if (init?.signal?.aborted) {
        throw init.signal.reason ?? new DOMException('Aborted', 'AbortError');
      }
      requests.push({ url: String(input), priority: init?.priority, mode: init?.mode });
      const handler = handlers.get(String(input));
      if (handler) return await handler(init?.signal ?? undefined);
      return new Response('{}', { status: 200 });
    },
  });
});

test('assets-only warms pack, shared chunk, CSS, and lm modules without mutating template registry', async () => {
  const r0 = 'nav-shell::lazy:@0';
  registerTemplateData({
    'nav-shell': {
      v: 8,
      h: '<div><!--webui-if-0--></div>',
      p: ['tab'],
      c: [[[() => false, [0]], r0, [0, 0], 4]],
      lp: { [r0]: '_webui/packs/nav-shell.1111.json' },
      lc: { [r0]: ['styles/page-a.css'] },
      lm: { [r0]: ['/dist/page-a.js'] },
    },
  });

  handlers.set('https://example.test/app/_webui/packs/nav-shell.1111.json', () => new Response(
    JSON.stringify({
      type: 'webui-pack',
      version: 1,
      fragment: r0,
      shared: ['_webui/packs/shared.2222.json'],
      templates: { [r0]: { v: 8, f: r0, o: 'nav-shell', h: '<p>A</p>' } },
    }),
    { status: 200 },
  ));
  handlers.set('https://example.test/app/_webui/packs/shared.2222.json', () => new Response('{}', { status: 200 }));

  await prefetchLazy('nav-shell');

  assert.deepEqual(
    requests.map(r => r.url).sort(),
    [
      'https://example.test/app/_webui/packs/nav-shell.1111.json',
      'https://example.test/app/_webui/packs/shared.2222.json',
      'https://example.test/app/styles/page-a.css',
      'https://example.test/dist/page-a.js',
    ].sort(),
  );
  assert.ok(requests.every(r => r.priority === 'low'), 'all assets-only fetches use low priority');
  assert.equal(
    mockBrowser.__webui.templates?.[r0],
    undefined,
    'assets-only must not register TemplateMeta objects on window.__webui.templates',
  );

  // Repeated call deduplicates already-warmed URLs.
  requests.length = 0;
  await prefetchLazy('nav-shell');
  assert.deepEqual(requests, []);
});

test('compile mode injects modulepreload links while ready mode installs templates', async () => {
  const r0 = 'compile-shell::lazy:@0';
  registerTemplateData({
    'compile-shell': {
      v: 8,
      h: '<div><!--webui-if-0--></div>',
      p: ['open'],
      c: [[[() => false, [0]], r0, [0, 0], 4]],
      lp: { [r0]: '_webui/packs/compile-shell.1111.json' },
      lm: { [r0]: ['/dist/chunk-x.js'] },
    },
  });
  handlers.set('https://example.test/app/_webui/packs/compile-shell.1111.json', () => new Response(
    JSON.stringify({
      type: 'webui-pack',
      version: 1,
      fragment: r0,
      templates: { [r0]: { v: 8, f: r0, o: 'compile-shell', h: '<p>Compiled</p>' } },
    }),
    { status: 200 },
  ));

  await prefetchLazy(r0, { mode: 'compile' });
  assert.deepEqual(modulePreloads, ['https://example.test/dist/chunk-x.js']);
  assert.equal(mockBrowser.__webui.templates?.[r0], undefined, 'compile mode still avoids TemplateMeta registration');

  await prefetchLazy(r0, { mode: 'ready' });
  assert.ok(mockBrowser.__webui.templates?.[r0], 'ready mode registers TemplateMeta');
});

test('bounded concurrency, AbortSignal cancellation, Save-Data, and activation preemption', async () => {
  const r0 = 'queue-shell::lazy:@0';
  const r1 = 'queue-shell::lazy:@1';
  const r2 = 'queue-shell::lazy:@2';
  registerTemplateData({
    'queue-shell': {
      v: 8,
      h: '<div></div>',
      p: ['a', 'b', 'c'],
      c: [
        [[() => false, [0]], r0, [0, 0], 4],
        [[() => false, [1]], r1, [0, 1], 4],
        [[() => false, [2]], r2, [0, 2], 4],
      ],
      lp: {
        [r0]: '_webui/packs/q0.json',
        [r1]: '_webui/packs/q1.json',
        [r2]: '_webui/packs/q2.json',
      },
    },
  });

  // Save-Data blocks default prefetch unless ignoreSaveData is true.
  saveData = true;
  await prefetchLazy('queue-shell');
  assert.equal(requests.length, 0);
  saveData = false;

  // Bounded concurrency: concurrency: 2 starts at most 2 packs in parallel.
  let inFlight = 0;
  let maxInFlight = 0;
  const gates = [
    Promise.withResolvers<void>(),
    Promise.withResolvers<void>(),
    Promise.withResolvers<void>(),
  ];
  ['q0.json', 'q1.json', 'q2.json'].forEach((name, idx) => {
    handlers.set(`https://example.test/app/_webui/packs/${name}`, async () => {
      inFlight++;
      maxInFlight = Math.max(maxInFlight, inFlight);
      await gates[idx].promise;
      inFlight--;
      return new Response('{}', { status: 200 });
    });
  });

  const controller = new AbortController();
  const batch = prefetchLazy([r0, r1], { concurrency: 1 });
  const cancellable = prefetchLazy(r2, { concurrency: 1, signal: controller.signal });
  await new Promise(res => setTimeout(res, 5));
  assert.equal(maxInFlight, 1, 'concurrency: 1 caps active prefetch tasks at 1');

  // Abort queued r2 before it starts.
  controller.abort(new Error('navigation changed'));
  await assert.rejects(cancellable, /navigation changed/);

  gates[0].resolve();
  gates[1].resolve();
  await batch;
  assert.equal(requests.some(r => r.url.endsWith('q2.json')), false, 'aborted queued region never fetched');

  // Activation preemption: active render task holds prefetch until render task finishes.
  resetPrefetchLazyStateForTests();
  requests.length = 0;
  gates[2] = Promise.withResolvers<void>();
  const activeTask = startRenderTask({} as Element);
  let finished = false;
  const yielded = prefetchLazy(r2).then(() => { finished = true; });
  await new Promise(res => setTimeout(res, 20));
  assert.equal(requests.length, 0, 'prefetchLazy yields while high-priority activation render task is active');
  assert.equal(finished, false);

  finishRenderTask(activeTask);
  gates[2].resolve();
  await yielded;
  assert.equal(finished, true);
  assert.equal(requests.length, 1);
});

test('retries failed shared chunks/preloads, honors CSP nonce & baseURI/no-cors, resolves nested fragments, cleans up abort listeners, and awaits pre-load ready', async () => {
  const outer = 'deep-shell::lazy:@0';
  const inner = 'deep-shell::lazy:@1';
  mockBrowser.__webui = {
    assetBase: 'https://cdn.example.test/packs-root/',
    nonce: 'csp-nonce-123',
  };
  registerTemplateData({
    'deep-shell': {
      v: 8,
      h: '<div></div>',
      lp: { [outer]: '_webui/packs/outer.json' },
    },
    // Loaded outer fragment belonging to deep-shell carries its own nested `lp`/`lc`/`lm` maps.
    [outer]: {
      v: 8,
      f: outer,
      o: 'deep-shell',
      h: '<div><!--webui-if-0--></div>',
      p: ['sub'],
      c: [[[() => false, [0]], inner, [0, 0], 4]],
      lp: { [inner]: '_webui/packs/inner.json' },
      lc: { [inner]: ['styles/inner.css'] },
      lm: { [inner]: ['./dist/inner-mod.js'] },
    },
  });

  // 1) Shared chunk HTTP 503 rejects and does NOT poison parent pack; retry succeeds.
  let sharedAttempts = 0;
  handlers.set('https://cdn.example.test/packs-root/_webui/packs/inner.json', () => new Response(
    JSON.stringify({
      type: 'webui-pack',
      version: 1,
      fragment: inner,
      shared: ['_webui/packs/shared-inner.json'],
      templates: { [inner]: { v: 8, f: inner, o: 'deep-shell', h: '<p>Inner</p>' } },
    }),
    { status: 200 },
  ));
  handlers.set('https://cdn.example.test/packs-root/_webui/packs/shared-inner.json', () => {
    if (++sharedAttempts === 1) return new Response('unavailable', { status: 503 });
    return new Response('{}', { status: 200 });
  });
  // Cross-origin opaque stylesheet response (status 0, type 'opaque') succeeds via mode: 'no-cors'.
  handlers.set('https://cdn.example.test/packs-root/styles/inner.css', () => {
    const opaque = new Response('', { status: 200 });
    Object.defineProperty(opaque, 'type', { value: 'opaque' });
    Object.defineProperty(opaque, 'ok', { value: false });
    Object.defineProperty(opaque, 'status', { value: 0 });
    return opaque;
  });

  // Prefetching owner tag 'deep-shell' discovers `inner` via loaded fragment `outer`!
  await assert.rejects(prefetchLazy('deep-shell'), /HTTP 503/);
  await prefetchLazy('deep-shell');
  assert.equal(sharedAttempts, 2, 'parent pack retried shared chunk after transient 503');
  const cssReq = requests.find(r => r.url.endsWith('styles/inner.css'));
  assert.equal(cssReq?.mode, 'no-cors', 'CSS warmup uses mode: no-cors');
  assert.ok(
    requests.some(r => r.url === 'https://example.test/app/dist/inner-mod.js'),
    'lm resolves against document.baseURI instead of assetBase',
  );

  // 2) Failed modulepreload removes broken link, rejects, and retries cleanly with CSP nonce.
  resetPrefetchLazyStateForTests();
  preloadElements.length = 0;
  autoFirePreload = 'error';
  await assert.rejects(prefetchLazy(inner, { mode: 'compile' }), /Modulepreload failed/i);
  assert.equal(preloadElements[0]?.nonce, 'csp-nonce-123');
  assert.equal(preloadElements[0]?.removed, true, 'failed modulepreload link removed from DOM');

  autoFirePreload = 'load';
  delete mockBrowser.__webui.nonce;
  mockNonceMeta = 'meta-nonce-456';
  await prefetchLazy(inner, { mode: 'compile' });
  assert.equal(preloadElements.length, 2, 'retry injected a fresh modulepreload link');
  assert.equal(preloadElements[1]?.nonce, 'meta-nonce-456', 'falls back to meta[name="webui-nonce"]');
  assert.equal(preloadElements[1]?.removed, false);

  // 3) Long-lived AbortSignal removes its listener once prefetchLazy settles.
  const { getEventListeners } = await import('node:events');
  const reused = new AbortController();
  const beforeCount = getEventListeners(reused.signal, 'abort').length;
  await prefetchLazy(inner, { signal: reused.signal });
  assert.equal(getEventListeners(reused.signal, 'abort').length, beforeCount);

  // 4) 'ready' mode before window load waits for window 'load', and in-flight signal abort rejects immediately.
  const readyRegion = 'ready-shell::lazy:@0';
  registerTemplateData({
    'ready-shell': {
      v: 8,
      h: '',
      c: [[[() => false, []], readyRegion, [0, 0], 4]],
      lp: { [readyRegion]: '_webui/packs/ready-shell.json' },
    },
  });
  const readyGate = Promise.withResolvers<Response>();
  handlers.set('https://cdn.example.test/packs-root/_webui/packs/ready-shell.json', () => readyGate.promise);
  mockReadyState = 'loading';

  const abortInFlight = new AbortController();
  const abortedReady = prefetchLazy(readyRegion, { mode: 'ready', signal: abortInFlight.signal });
  await new Promise(res => setTimeout(res, 5));
  abortInFlight.abort(new Error('aborted in flight'));
  await assert.rejects(abortedReady, /aborted in flight/);

  let preLoadSettled = false;
  const preLoadReady = prefetchLazy(readyRegion, { mode: 'ready' }).then(() => { preLoadSettled = true; });
  readyGate.resolve(new Response(
    JSON.stringify({
      type: 'webui-pack',
      version: 1,
      fragment: readyRegion,
      templates: { [readyRegion]: { v: 8, f: readyRegion, o: 'ready-shell', h: '<p>Ready</p>' } },
    }),
    { status: 200 },
  ));
  await new Promise(res => setTimeout(res, 15));
  assert.equal(preLoadSettled, false, 'ready mode must wait while document.readyState === loading');
  mockReadyState = 'complete';
  mockBrowser.dispatchEvent(new Event('load'));
  await preLoadReady;
  assert.equal(preLoadSettled, true);

  // 5) Concurrent region prefetches sharing a stylesheet/module deduplicate in-flight fetches,
  // and aborting one waiter does not cancel the shared fetch for the other waiter.
  resetPrefetchLazyStateForTests();
  requests.length = 0;
  const sibA = 'sib-shell::lazy:@0';
  const sibB = 'sib-shell::lazy:@1';
  registerTemplateData({
    'sib-shell': {
      v: 8,
      h: '',
      c: [
        [[() => false, []], sibA, [0, 0], 4],
        [[() => false, []], sibB, [0, 0], 4],
      ],
      lp: { [sibA]: '_webui/packs/sib-a.json', [sibB]: '_webui/packs/sib-b.json' },
      lc: { [sibA]: ['styles/shared.css'], [sibB]: ['styles/shared.css'] },
      lm: { [sibA]: ['./dist/shared-mod.js'], [sibB]: ['./dist/shared-mod.js'] },
    },
  });
  const sharedCssGate = Promise.withResolvers<void>();
  handlers.set(
    'https://cdn.example.test/packs-root/styles/shared.css',
    () => sharedCssGate.promise.then(() => new Response('', { status: 200 })),
  );
  const cancelA = new AbortController();
  const waitA = prefetchLazy(sibA, { concurrency: 2, signal: cancelA.signal });
  const waitB = prefetchLazy(sibB, { concurrency: 2 });
  await new Promise(res => setTimeout(res, 10));
  cancelA.abort(new Error('caller A cancelled'));
  await assert.rejects(waitA, /caller A cancelled/);
  sharedCssGate.resolve();
  await waitB;
  assert.equal(
    requests.filter(r => r.url.endsWith('styles/shared.css')).length,
    1,
    'shared stylesheet fetched once across concurrent tasks',
  );
  assert.equal(
    requests.filter(r => r.url.endsWith('dist/shared-mod.js')).length,
    1,
    'shared module chunk fetched once across concurrent tasks',
  );

  // 6) Aborting the sole assets-only caller cancels the underlying fetch signal,
  // and concurrent compile-mode callers join inFlightAssets rather than prematurely marking DOM links warmed.
  resetPrefetchLazyStateForTests();
  let soleSignalAborted = false;
  handlers.set('https://cdn.example.test/packs-root/_webui/packs/sib-a.json', sig => new Promise<Response>((_res, rej) => {
    sig?.addEventListener('abort', () => {
      soleSignalAborted = true;
      rej(sig.reason ?? new DOMException('Aborted', 'AbortError'));
    }, { once: true });
  }));
  const soleAbort = new AbortController();
  const solePromise = prefetchLazy(sibA, { signal: soleAbort.signal });
  await new Promise(res => setTimeout(res, 10));
  soleAbort.abort(new Error('sole caller aborted'));
  await assert.rejects(solePromise, /sole caller aborted/);
  assert.equal(soleSignalAborted, true, 'aborting the last caller must abort the underlying fetch');

  // Immediate retry while the canceled fetch's rejection settles must start a fresh request cleanly.
  let slowCleanupResolve: (() => void) | undefined;
  let retryHits = 0;
  handlers.set('https://cdn.example.test/packs-root/_webui/packs/sib-a.json', sig => {
    if (++retryHits === 1) {
      return new Promise<Response>((_res, rej) => {
        sig?.addEventListener('abort', () => {
          slowCleanupResolve = () => rej(new DOMException('Aborted', 'AbortError'));
        }, { once: true });
      });
    }
    return new Response('{}', { status: 200 });
  });
  const slowAbort = new AbortController();
  const slowWait = prefetchLazy(sibA, { signal: slowAbort.signal });
  await new Promise(res => setTimeout(res, 10));
  slowAbort.abort(new Error('cancel slow'));
  await assert.rejects(slowWait, /cancel slow/);
  await prefetchLazy(sibA);
  slowCleanupResolve?.();
  await new Promise(res => setTimeout(res, 5));
  assert.equal(retryHits, 2, 'retry started a fresh fetch without inheriting aborted entry');

  resetPrefetchLazyStateForTests();
  preloadElements.length = 0;
  handlers.delete('https://cdn.example.test/packs-root/_webui/packs/sib-a.json');
  handlers.delete('https://cdn.example.test/packs-root/styles/shared.css');
  autoFirePreload = 'manual';
  const c1 = prefetchLazy(sibA, { mode: 'compile', concurrency: 2 });
  const c2 = prefetchLazy(sibB, { mode: 'compile', concurrency: 2 });
  await new Promise(res => setTimeout(res, 10));
  assert.equal(preloadElements.length, 1, 'concurrent compile callers share one modulepreload link');
  preloadElements[0]!.listeners.get('error')?.();
  await Promise.all([
    assert.rejects(c1, /Modulepreload failed/i),
    assert.rejects(c2, /Modulepreload failed/i),
  ]);
  autoFirePreload = 'load';
  await prefetchLazy(sibA, { mode: 'compile' });
  assert.equal(preloadElements.length, 2, 'retry after shared compile error injects fresh link');
});
