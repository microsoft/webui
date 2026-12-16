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
}

const requests: RecordedRequest[] = [];
const handlers = new Map<string, (signal?: AbortSignal) => Promise<Response> | Response>();
const modulePreloads: string[] = [];
let saveData = false;

const mockBrowser = Object.assign(new EventTarget(), {
  __webui: {} as WebUIRuntimeGlobal,
});

const mockHead = {
  appendChild(el: { href: string; dispatchEvent?: (ev: Event) => void; listeners?: Map<string, () => void> }): void {
    modulePreloads.push(el.href);
    queueMicrotask(() => el.listeners?.get('load')?.());
  },
  querySelector(sel: string): object | null {
    return modulePreloads.some(href => sel.includes(href)) ? {} : null;
  },
};

beforeEach(() => {
  requests.length = 0;
  handlers.clear();
  modulePreloads.length = 0;
  saveData = false;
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
      readyState: 'complete',
      head: mockHead,
      getElementById: () => null,
      querySelector: () => null,
      createElement(tag: string) {
        const listeners = new Map<string, () => void>();
        return {
          tagName: tag.toUpperCase(),
          rel: '',
          href: '',
          listeners,
          addEventListener(type: string, cb: () => void) { listeners.set(type, cb); },
          removeEventListener(type: string) { listeners.delete(type); },
          remove() {},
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
      requests.push({ url: String(input), priority: init?.priority });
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
