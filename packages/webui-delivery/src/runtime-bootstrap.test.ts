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

test('loadRuntimeBootstrap losslessly merges pre-registered templates, inventory, and styles', () => {
  window.__webui = {
    buildId: 'b-1',
    inventory: '01',
    styleInventory: '04',
    templates: {
      'preloaded-card': { v: 8, h: '<article>Full</article>' },
      'preloaded-elided': { v: 8, h: '', se: 1 },
      'cached-only': { v: 8, h: '<aside></aside>' },
    },
    componentStyles: {
      version: 1,
      strategy: 'style',
      resources: { 'cached-only': { kind: 'style', css: '.c{}' } },
      closures: { 'cached-only': ['cached-only'] },
    },
  } as typeof window.__webui;

  const el = installDataElement({
    buildId: 'b-1',
    inventory: '02',
    styleInventory: '08',
    state: { page: 'home' },
    templates: {
      'preloaded-card': { v: 8, h: '', se: 1 },
      'preloaded-elided': { v: 8, h: '<main>Upgraded</main>' },
      'ssr-card': { v: 8, h: '<p></p>' },
    },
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
  const templates = (window.__webui as { templates?: Record<string, { h?: string; se?: number }> })?.templates;
  assert.equal(templates?.['cached-only']?.h, '<aside></aside>');
  assert.equal(templates?.['ssr-card']?.h, '<p></p>');
  assert.equal(templates?.['preloaded-card']?.h, '<article>Full</article>');
  assert.equal(templates?.['preloaded-card']?.se, undefined);
  assert.equal(templates?.['preloaded-elided']?.h, '<main>Upgraded</main>');
  assert.equal(window.__webui?.inventory, '03');
  assert.equal(window.__webui?.styleInventory, '0c');
  assert.ok(window.__webui?.componentStyles?.resources['cached-only']);
  assert.ok(window.__webui?.componentStyles?.resources['ssr-card']);
});

test('loadRuntimeBootstrap merges pre-registered shared-module templates and preserves buildId', () => {
  const preRegisteredHome = { v: 8 as const, h: '<main>Cached</main>' };
  window.__webui = {
    buildId: 'sha256:warm-build',
    templates: {
      'shell-header': { v: 8, h: '<header>Warm</header>' },
      'route-home': preRegisteredHome,
    },
  };
  const el = installDataElement({
    state: { user: 'Ada' },
    chain: [{ component: 'route-home', path: '/', params: {} }],
    inventory: '03',
    templates: {
      'route-home': { v: 8, h: '<main>Cached</main>' },
      'uncached-leaf': { v: 8, h: '<span>Fresh</span>' },
    },
  });

  loadRuntimeBootstrap();

  assert.equal(window.__webui?.buildId, 'sha256:warm-build');
  assert.equal(
    window.__webui?.templates?.['route-home'],
    preRegisteredHome,
    'pre-registered TemplateMeta identity must win over duplicate #webui-data entry',
  );
  assert.deepEqual(Object.keys(window.__webui?.templates ?? {}).sort(), [
    'route-home',
    'shell-header',
    'uncached-leaf',
  ]);
  assert.equal(el.removed, true);
});

test('loadRuntimeBootstrap rejects mismatched buildId between shared module and #webui-data', () => {
  window.__webui = {
    buildId: 'sha256:old-build',
    templates: { 'shell-header': { v: 8, h: '<header></header>' } },
  };
  installDataElement({
    buildId: 'sha256:new-build',
    state: {},
    templates: {},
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
    // 1. Evaluate lazy-entry.js before router initialization (publishes window.__webui._ls).
    const { registerGeneratedLazyScripts } = await import('@microsoft/webui-framework/lazy.js');
    const { whenHydrated } = await import('@microsoft/webui-framework/hydration.js');
    const { WebUIElement } = await import('@microsoft/webui-framework');
    assert.ok(Array.isArray((window.__webui as { _ls?: unknown } | undefined)?._ls));

    // 2. Start the router before any framework template lookup; start() -> initialize() calls loadRuntimeBootstrap().
    installDataElement({
      state: { user: 'Ada' },
      chain: [{ component: 'route-owner', path: '/', params: {} }],
      templates: {
        'route-owner': { v: 8, h: '', lp: { 'route-owner::lazy:@0': '/packs/route-owner.json' } },
        'route-owner::lazy:@0': { v: 8, h: '', f: 'route-owner::lazy:@0', o: 'route-owner' },
      },
    });
    router = new WebUIRouter();
    router.start({});
    assert.ok(
      Array.isArray((window.__webui as { _ls?: unknown } | undefined)?._ls),
      'loadRuntimeBootstrap must preserve _ls on window.__webui',
    );

    // 3. Register a terminal lazy script failure, open an existing guarded wait, and trigger activation.
    const failErr = new SyntaxError('routed lazy chunk syntax error');
    registerGeneratedLazyScripts(
      { 'route-owner::lazy:@0': ['route-failed-child'] },
      { 'route-failed-child': () => Promise.reject(failErr) },
    );

    const owner = new MockEl() as unknown as Element & { $meta?: unknown };
    (owner as unknown as MockEl).localName = 'route-owner';
    owner.$meta = window.__webui?.templates?.['route-owner'];
    const child = new MockEl() as unknown as Element;
    (child as unknown as MockEl).localName = 'route-failed-child';
    (child as unknown as MockEl).parentNode = owner;

    let existingRan = 0;
    const existingWait = whenHydrated(child, () => {
      existingRan++;
      return 'should-not-run';
    });

    const toggleCond = (WebUIElement.prototype as unknown as {
      $toggleCond: (inst: unknown, index: number) => void;
    }).$toggleCond;
    const fakeComment = { parentNode: owner };
    toggleCond.call(owner, {
      meta: { c: [[[() => true], 'route-owner::lazy:@0']] },
      conds: [fakeComment],
      scope: {},
      fragment: undefined,
    }, 0);

    await assert.rejects(existingWait, err => err === failErr);
    assert.equal(existingRan, 0);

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
