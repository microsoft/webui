// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import './browser-shim.js';
import { strict as assert } from 'node:assert';
import { afterEach, test } from 'node:test';
import {
  loadRuntimeBootstrap,
  resetRuntimeBootstrapForTests,
} from './runtime-bootstrap.js';
import { WebUIRouter } from './router-core.js';

const origGetById = document.getElementById;
let mockDataEl: { textContent: string; removed: boolean; remove(): void } | null = null;

afterEach(() => {
  resetRuntimeBootstrapForTests();
  mockDataEl = null;
  document.getElementById = origGetById;
  delete (window as { __webui?: unknown }).__webui;
});

function installDataElement(json: unknown): { textContent: string; removed: boolean; remove(): void } {
  const el = {
    textContent: JSON.stringify(json),
    removed: false,
    remove() { el.removed = true; },
  };
  mockDataEl = el;
  (document as unknown as { getElementById: (id: string) => unknown }).getElementById =
    (id: string) => (id === 'webui-data' && mockDataEl && !mockDataEl.removed ? mockDataEl : null);
  return el;
}

test('loadRuntimeBootstrap losslessly merges pre-registered staticHosts, styleInventory, and styles', () => {
  window.__webui = {
    buildId: 'b-1',
    styleInventory: '04',
    staticHosts: ['preloaded-host', 'shared-host'],
    componentStyles: {
      version: 1,
      strategy: 'style',
      resources: { 'cached-only': { kind: 'style', css: '.c{}' } },
      closures: { 'cached-only': ['cached-only'] },
    },
  } as typeof window.__webui;

  const el = installDataElement({
    buildId: 'b-1',
    styleInventory: '08',
    state: { page: 'home' },
    staticHosts: ['shared-host', 'ssr-host'],
    componentStyles: {
      version: 1,
      strategy: 'style',
      resources: { 'ssr-card': { kind: 'style', css: '.s{}' } },
      closures: { 'ssr-card': ['ssr-card'] },
    },
  });

  loadRuntimeBootstrap();

  assert.equal(el.removed, true);
  assert.deepEqual(window.__webui?.state, { page: 'home' });
  assert.deepEqual(window.__webui?.staticHosts, ['preloaded-host', 'shared-host', 'ssr-host']);
  assert.equal(window.__webui?.styleInventory, '0c');
  assert.ok(window.__webui?.componentStyles?.resources['cached-only']);
  assert.ok(window.__webui?.componentStyles?.resources['ssr-card']);
});

test('loadRuntimeBootstrap merges pre-registered staticHosts and preserves buildId', () => {
  window.__webui = {
    buildId: 'sha256:warm-build',
    staticHosts: ['shell-header'],
  };
  const el = installDataElement({
    state: { user: 'Ada' },
    chain: [{ component: 'route-home', path: '/', params: {} }],
    styleInventory: '03',
    staticHosts: ['shell-header', 'uncached-leaf'],
  });

  loadRuntimeBootstrap();

  assert.equal(window.__webui?.buildId, 'sha256:warm-build');
  assert.deepEqual(window.__webui?.staticHosts, ['shell-header', 'uncached-leaf']);
  assert.equal(window.__webui?.styleInventory, '03');
  assert.equal(el.removed, true);
});

test('loadRuntimeBootstrap rejects mismatched buildId between pre-registered metadata and #webui-data', () => {
  window.__webui = {
    buildId: 'sha256:old-build',
    staticHosts: ['shell-header'],
  };
  installDataElement({
    buildId: 'sha256:new-build',
    state: {},
  });

  assert.throws(() => loadRuntimeBootstrap(), /Resources use different builds/);
});

test('router-first bootstrap preserves lazy-entry _ls so existing and late guarded whenHydrated waits reject', async () => {
  const savedElement = Object.getOwnPropertyDescriptor(globalThis, 'Element');
  const pendingRegistry = {
    get: () => undefined,
    define: () => {},
    whenDefined: () => new Promise<CustomElementConstructor>(() => {}),
    upgrade: () => {},
  };
  class MockEl {
    nodeType = 1;
    localName = 'div';
    isConnected = true;
    parentNode: Node | null = null;
    assignedSlot: HTMLSlotElement | null = null;
    shadowRoot: ShadowRoot | null = null;
    ownerDocument = { defaultView: { customElements: pendingRegistry } };
    hasAttribute(): boolean { return false; }
    matches(): boolean { return false; }
    getRootNode(): Node {
      let cur: Node = this as unknown as Node;
      while (cur.parentNode) cur = cur.parentNode;
      return cur;
    }
    contains(other: Node | null): boolean {
      for (let cur = other; cur; cur = cur.parentNode) {
        if (cur === (this as unknown as Node)) return true;
      }
      return false;
    }
    dispatchEvent(event: Event): boolean {
      (event as unknown as { composedPath: () => EventTarget[] }).composedPath = () => [this as unknown as EventTarget];
      window.dispatchEvent(event);
      event.preventDefault();
      return false;
    }
  }
  let router: WebUIRouter | undefined;
  Object.defineProperty(globalThis, 'Element', { configurable: true, value: MockEl });
  try {
    // 1. Pre-populate window.__webui._ls before router initialization.
    const failErr = new SyntaxError('routed lazy chunk syntax error');
    const bridge = [new Map<string, unknown>([['route-failed-child', [failErr, true]]]), new Map()] as const;
    (window as { __webui?: Record<string, unknown> }).__webui = { _ls: bridge };

    // 2. Start the router before any framework template lookup; start() -> initialize() calls loadRuntimeBootstrap().
    installDataElement({
      state: { user: 'Ada' },
      chain: [{ component: 'route-owner', path: '/', params: {} }],
    });
    router = new WebUIRouter();
    router.start({});
    assert.equal(
      (window.__webui as { _ls?: unknown } | undefined)?._ls,
      bridge,
      'loadRuntimeBootstrap must preserve _ls on window.__webui',
    );

    // 3. whenHydrated observes the preserved _ls terminal failure without hanging.
    const { whenHydrated } = await import('@microsoft/webui-framework/hydration.js');
    const child = new MockEl() as unknown as Element;
    (child as unknown as MockEl).localName = 'route-failed-child';

    let lateRan = 0;
    await assert.rejects(
      whenHydrated(child, () => {
        lateRan++;
        return 'should-not-run-late';
      }),
      err => err === failErr,
    );
    assert.equal(lateRan, 0);
  } finally {
    router?.destroy();
    if (savedElement) Object.defineProperty(globalThis, 'Element', savedElement);
    else Reflect.deleteProperty(globalThis, 'Element');
  }
});
