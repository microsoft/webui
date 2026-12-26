// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import './browser-shim.js';
import { strict as assert } from 'node:assert';
import { afterEach, beforeEach, test } from 'node:test';
import { prepareRoutePreload } from './prepared-preload.js';

interface DocumentHooks {
  addEventListener(type: string, listener: EventListener): void;
  removeEventListener(type: string, listener: EventListener): void;
  querySelector(selector: string): Element | null;
}

const documentHooks = document as unknown as DocumentHooks;
const originalAdd = documentHooks.addEventListener;
const originalRemove = documentHooks.removeEventListener;
const originalQuery = documentHooks.querySelector;
const originalFetch = globalThis.fetch;
let pointerMove: ((event: PointerEvent) => void) | undefined;
let focusIn: ((event: FocusEvent) => void) | undefined;

beforeEach(() => {
  pointerMove = undefined;
  focusIn = undefined;
  documentHooks.addEventListener = (type, listener) => {
    if (type === 'pointermove') {
      pointerMove = listener as (event: PointerEvent) => void;
    } else if (type === 'focusin') {
      focusIn = listener as (event: FocusEvent) => void;
    }
  };
  documentHooks.removeEventListener = (type, listener) => {
    if (type === 'pointermove' && pointerMove === listener) {
      pointerMove = undefined;
    } else if (type === 'focusin' && focusIn === listener) {
      focusIn = undefined;
    }
  };
  documentHooks.querySelector = () => null;
  window.__webui = { styleInventory: '0a' };
});

afterEach(() => {
  documentHooks.addEventListener = originalAdd;
  documentHooks.removeEventListener = originalRemove;
  documentHooks.querySelector = originalQuery;
  globalThis.fetch = originalFetch;
  window.__webui = undefined;
});

test('deduplicates one link intent and hands off raw bytes once', async () => {
  let fetches = 0;
  globalThis.fetch = async () => {
    fetches++;
    return jsonResponse({ path: '/next', chain: [] });
  };
  const prepared = prepareRoutePreload();
  const event = pointerEvent('/next');

  pointerMove?.(event);
  pointerMove?.(event);
  const raw = await prepared.take('/next', '0a');

  assert.equal(fetches, 1);
  assert.ok(raw);
  assert.equal(
    await raw.response.text(),
    JSON.stringify({ path: '/next', chain: [] }),
  );
  assert.equal(await prepared.take('/next', '0a'), null);
  prepared.destroy();
});

test('hands off NDJSON after chunk one without waiting for EOF', async () => {
  let fetchSignal: AbortSignal | undefined;
  globalThis.fetch = async (_input, init) => {
    fetchSignal = init?.signal ?? undefined;
    return new Response(new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode(
          '{"path":"/next","chain":[]}\n',
        ));
      },
    }), {
      headers: { 'content-type': 'application/x-ndjson' },
      status: 200,
    });
  };
  const prepared = prepareRoutePreload();
  pointerMove?.(pointerEvent('/next'));

  const raw = await Promise.race([
    prepared.take('/next', '0a'),
    new Promise<null>((resolve) => setTimeout(() => resolve(null), 100)),
  ]);
  assert.ok(raw, 'chunk one should become adoptable before EOF');
  prepared.destroy();
  assert.equal(fetchSignal?.aborted, true);
});

test('aborts old path work when pointer intent changes', async () => {
  let aborted = false;
  globalThis.fetch = async (input, init) => {
    if (String(input).endsWith('/first')) {
      return await new Promise<Response>((resolve, reject) => {
        init?.signal?.addEventListener('abort', () => {
          aborted = true;
          reject(init.signal?.reason);
        }, { once: true });
      });
    }
    return jsonResponse({ path: '/second', chain: [] });
  };
  const prepared = prepareRoutePreload();

  pointerMove?.(pointerEvent('/first'));
  pointerMove?.(pointerEvent('/second'));
  const raw = await prepared.take('/second', '0a');

  assert.equal(aborted, true);
  assert.ok(raw);
  prepared.destroy();
});

test('rejects stale inventory and removes its listener on destroy', async () => {
  globalThis.fetch = async () =>
    jsonResponse({ path: '/next', chain: [] });
  const prepared = prepareRoutePreload();
  pointerMove?.(pointerEvent('/next'));

  assert.equal(await prepared.take('/next', '0b'), null);
  prepared.destroy();
  assert.equal(pointerMove, undefined);
});

test('intent rejection destroys the prepared listener', async () => {
  globalThis.fetch = async () =>
    jsonResponse({ path: '/next', chain: [] });
  prepareRoutePreload({
    onIntent: async () => {
      throw new Error('activation failed');
    },
  });
  pointerMove?.(pointerEvent('/next'));
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(pointerMove, undefined);
});

test('aborts rejected response bodies before releasing the entry', async () => {
  let fetchSignal: AbortSignal | undefined;
  globalThis.fetch = async (_input, init) => {
    fetchSignal = init?.signal ?? undefined;
    return new Response('not a partial', {
      headers: { 'content-type': 'text/plain' },
      status: 200,
    });
  };
  const prepared = prepareRoutePreload();
  pointerMove?.(pointerEvent('/next'));

  assert.equal(await prepared.take('/next', '0a'), null);
  assert.equal(fetchSignal?.aborted, true);
  prepared.destroy();
});

test('idle expiration aborts and releases one prepared entry', async () => {
  let fetchSignal: AbortSignal | undefined;
  globalThis.fetch = async (_input, init) => {
    fetchSignal = init?.signal ?? undefined;
    return jsonResponse({ path: '/next', chain: [] });
  };
  const prepared = prepareRoutePreload();
  pointerMove?.(pointerEvent('/next'));
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(prepared.has('/next'), true);

  const internals = prepared as unknown as {
    clearExpiry(): void;
    expirePending(): void;
  };
  internals.clearExpiry();
  internals.expirePending();
  assert.equal(prepared.has('/next'), false);
  assert.equal(fetchSignal?.aborted, true);
});

test('destroy aborts a request while take waits for handoff', async () => {
  let fetchSignal: AbortSignal | undefined;
  globalThis.fetch = async (_input, init) => {
    fetchSignal = init?.signal ?? undefined;
    return await new Promise<Response>((_resolve, reject) => {
      init?.signal?.addEventListener(
        'abort',
        () => reject(init.signal?.reason),
        { once: true },
      );
    });
  };
  const prepared = prepareRoutePreload();
  pointerMove?.(pointerEvent('/next'));
  const taking = prepared.take('/next', '0a');
  prepared.destroy();

  assert.equal(fetchSignal?.aborted, true);
  assert.equal(await taking, null);
});

test('focusin triggers prepared preload, deduplicates against pointermove, and cleans up on destroy', async () => {
  let fetches = 0;
  globalThis.fetch = async () => {
    fetches++;
    return jsonResponse({ path: '/keyboard', chain: [] });
  };
  const prepared = prepareRoutePreload();
  focusIn?.(focusEvent('/keyboard'));
  pointerMove?.(pointerEvent('/keyboard'));
  const raw = await prepared.take('/keyboard', '0a');

  assert.equal(fetches, 1, 'focusin followed by pointermove to same link deduplicates');
  assert.ok(raw);
  prepared.destroy();
  assert.equal(pointerMove, undefined);
  assert.equal(focusIn, undefined);
});

test('prepared preload warms style and modulepreload Link headers at response arrival', async () => {
  const preloadedStyles: Array<[readonly string[], RequestPriority | undefined]> = [];
  const appendedLinks: Array<{ rel: string; href: string; nonce?: string; fetchPriority?: string }> = [];
  const origPreloadStyles = window.__webuiPreloadStyles;
  const origHead = document.head;
  const origCreateElement = document.createElement;
  window.__webui = { styleInventory: '0a', nonce: 'csp-42' };
  window.__webuiPreloadStyles = (hrefs, priority) => {
    preloadedStyles.push([hrefs, priority]);
    return undefined;
  };
  (document as unknown as { createElement: (tag: string) => unknown }).createElement = () => ({
    rel: '',
    href: '',
    nonce: '',
    fetchPriority: '',
    remove() {},
  });
  Object.defineProperty(document, 'head', {
    value: {
      querySelectorAll: () => [],
      appendChild(el: { rel: string; href: string; nonce?: string; fetchPriority?: string }) {
        appendedLinks.push(el);
      },
    },
    configurable: true,
  });
  globalThis.fetch = async () => new Response(JSON.stringify({ path: '/next', chain: [] }), {
    headers: {
      'content-type': 'application/json',
      link: [
        '</next.css>; rel=preload; as=style',
        '</chunks/next.js>; rel=modulepreload',
        '<javascript:alert(1)>; rel=preload; as=style',
        '<vbscript:msgbox(1)>; rel=preload; as=style',
        '<data:text/css,body{}>; rel=preload; as=style',
        '<blob:https://example.com/id>; rel=modulepreload',
      ].join(', '),
    },
    status: 200,
  });

  try {
    const prepared = prepareRoutePreload();
    focusIn?.(focusEvent('/next'));
    const raw = await prepared.take('/next', '0a');
    assert.ok(raw);
    assert.deepEqual(preloadedStyles, [[[`${location.origin}/next.css`], 'low']]);
    assert.equal(appendedLinks.length, 1);
    assert.equal(appendedLinks[0].rel, 'modulepreload');
    assert.ok(appendedLinks[0].href.endsWith('/chunks/next.js'));
    assert.equal(appendedLinks[0].nonce, 'csp-42');
    assert.equal(appendedLinks[0].fetchPriority, 'low');
    prepared.destroy();
  } finally {
    window.__webuiPreloadStyles = origPreloadStyles;
    (document as unknown as { createElement: typeof origCreateElement }).createElement = origCreateElement;
    Object.defineProperty(document, 'head', { value: origHead, configurable: true });
  }
});

test('Link header resolves relative assetBase hrefs against response URL without double-prefixing', async () => {
  const preloadedStyles: Array<[readonly string[], RequestPriority | undefined]> = [];
  const origPreloadStyles = window.__webuiPreloadStyles;
  window.__webui = { styleInventory: '0a', assetBase: 'static/' };
  window.__webuiPreloadStyles = (hrefs, priority) => {
    preloadedStyles.push([hrefs, priority]);
    return undefined;
  };
  globalThis.fetch = async () => {
    const resp = new Response(JSON.stringify({ path: '/next', chain: [] }), {
      headers: {
        'content-type': 'application/json',
        link: '<static/page.css>; rel=preload; as=style',
      },
      status: 200,
    });
    Object.defineProperty(resp, 'url', { value: `${location.origin}/next` });
    return resp;
  };

  try {
    const prepared = prepareRoutePreload();
    focusIn?.(focusEvent('/next'));
    const raw = await prepared.take('/next', '0a');
    assert.ok(raw);
    assert.deepEqual(preloadedStyles, [[[`${location.origin}/static/page.css`], 'low']]);
    prepared.destroy();
  } finally {
    window.__webuiPreloadStyles = origPreloadStyles;
  }
});

test('pre-hydration prepare() warms style Link headers via <link rel="preload" as="style"> when runtime is not installed yet', async () => {
  const appendedLinks: Array<{ rel: string; as?: string; href: string; fetchPriority?: string; removed?: boolean }> = [];
  const origPreloadStyles = window.__webuiPreloadStyles;
  const origHead = document.head;
  const origCreateElement = document.createElement;
  window.__webuiPreloadStyles = undefined;
  (document as unknown as { createElement: (tag: string) => unknown }).createElement = () => {
    const el = {
      rel: '',
      as: '',
      href: '',
      fetchPriority: '',
      removed: false,
      remove() { el.removed = true; },
    };
    return el;
  };
  Object.defineProperty(document, 'head', {
    value: {
      querySelectorAll: () => [],
      appendChild(el: { rel: string; as?: string; href: string; fetchPriority?: string; removed?: boolean }) {
        appendedLinks.push(el);
      },
    },
    configurable: true,
  });
  globalThis.fetch = async () => new Response(JSON.stringify({ path: '/next', chain: [] }), {
    headers: {
      'content-type': 'application/json',
      link: '</next.css>; rel=preload; as=style',
    },
    status: 200,
  });

  try {
    const prepared = prepareRoutePreload();
    focusIn?.(focusEvent('/next'));
    const raw = await prepared.take('/next', '0a');
    assert.ok(raw);
    assert.equal(appendedLinks.length, 1);
    assert.equal(appendedLinks[0].rel, 'preload');
    assert.equal(appendedLinks[0].as, 'style');
    assert.equal(appendedLinks[0].href, `${location.origin}/next.css`);
    assert.equal(appendedLinks[0].fetchPriority, 'low');
    prepared.destroy();
    assert.equal(appendedLinks[0].removed, true, 'destroy should release pre-hydration warm link');
  } finally {
    window.__webuiPreloadStyles = origPreloadStyles;
    (document as unknown as { createElement: typeof origCreateElement }).createElement = origCreateElement;
    Object.defineProperty(document, 'head', { value: origHead, configurable: true });
  }
});

test('focusin ignores pointer-generated focus when :focus-visible does not match', async () => {
  let fetches = 0;
  globalThis.fetch = async () => {
    fetches++;
    return jsonResponse({ path: '/tap', chain: [] });
  };
  const prepared = prepareRoutePreload();
  focusIn?.(focusEvent('/tap', false));
  assert.equal(fetches, 0, 'non-:focus-visible focusin must not trigger speculative fetch');
  focusIn?.(focusEvent('/tap', true));
  const raw = await prepared.take('/tap', '0a');
  assert.equal(fetches, 1, ':focus-visible focusin triggers speculative fetch');
  assert.ok(raw);
  prepared.destroy();
});

test('pre-hydration modulepreload reads CSP nonce from <meta name="webui-nonce"> when window.__webui is absent', async () => {
  const appendedLinks: Array<{ rel: string; href: string; nonce?: string; fetchPriority?: string }> = [];
  const origHead = document.head;
  const origCreateElement = document.createElement;
  window.__webui = undefined;
  documentHooks.querySelector = (selector: string) =>
    selector === 'meta[name="webui-nonce"]'
      ? ({ content: 'meta-csp-99' } as unknown as Element)
      : null;
  (document as unknown as { createElement: (tag: string) => unknown }).createElement = () => ({
    rel: '',
    href: '',
    nonce: '',
    fetchPriority: '',
    remove() {},
  });
  Object.defineProperty(document, 'head', {
    value: {
      querySelectorAll: () => [],
      appendChild(el: { rel: string; href: string; nonce?: string; fetchPriority?: string }) {
        appendedLinks.push(el);
      },
    },
    configurable: true,
  });
  globalThis.fetch = async () => new Response(JSON.stringify({ path: '/mod', chain: [] }), {
    headers: {
      'content-type': 'application/json',
      link: '</chunks/mod.js>; rel=modulepreload',
    },
    status: 200,
  });

  try {
    const prepared = prepareRoutePreload();
    focusIn?.(focusEvent('/mod'));
    const raw = await prepared.take('/mod', '');
    assert.ok(raw);
    assert.equal(appendedLinks.length, 1);
    assert.equal(appendedLinks[0].rel, 'modulepreload');
    assert.equal(appendedLinks[0].nonce, 'meta-csp-99');
    prepared.destroy();
  } finally {
    (document as unknown as { createElement: typeof origCreateElement }).createElement = origCreateElement;
    Object.defineProperty(document, 'head', { value: origHead, configurable: true });
  }
});

function focusEvent(pathname: string, focusVisible?: boolean): FocusEvent {
  const anchor: Record<string, unknown> = {
    getAttribute: (name: string) => name === 'href' ? pathname : null,
    origin: location.origin,
    pathname,
    search: '',
    tagName: 'A',
  };
  if (focusVisible !== undefined) {
    anchor.matches = (selector: string) => selector === ':focus-visible' && focusVisible;
  }
  return {
    composedPath: () => [anchor],
  } as unknown as FocusEvent;
}

function pointerEvent(pathname: string): PointerEvent {
  const anchor = {
    getAttribute: (name: string) => name === 'href' ? pathname : null,
    origin: location.origin,
    pathname,
    search: '',
    tagName: 'A',
  };
  return {
    composedPath: () => [anchor],
    pointerType: 'mouse',
  } as unknown as PointerEvent;
}

function jsonResponse(value: unknown): Response {
  return new Response(JSON.stringify(value), {
    headers: { 'content-type': 'application/json' },
    status: 200,
  });
}
