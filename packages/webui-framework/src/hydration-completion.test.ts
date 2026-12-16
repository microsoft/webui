// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';

const savedHtml = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
const savedElement = Object.getOwnPropertyDescriptor(globalThis, 'Element');
const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
const savedDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');

const definitions = new Map<string, CustomElementConstructor>();
const defineWaiters = new Map<string, Array<() => void>>();

class MockElement {
  localName = 'div';
  tagName = 'DIV';
  nodeType = 1;
  isConnected = true;
  parentNode: Node | null = null;
  parentElement: Element | null = null;
  assignedSlot: HTMLSlotElement | null = null;
  shadowRoot: ShadowRoot | null = null;
  firstChild: ChildNode | null = null;
  private attrs = new Map<string, string>();
  ownerDocument = mockDocument;
  appendChild(node: unknown): unknown { return node; }

  hasAttribute(name: string): boolean { return this.attrs.has(name); }
  getAttribute(name: string): string | null { return this.attrs.get(name) ?? null; }
  setAttribute(name: string, val: string): void { this.attrs.set(name, val); }
  removeAttribute(name: string): void { this.attrs.delete(name); }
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
}

const mockWindow = Object.assign(new EventTarget(), {
  __webui: {} as Record<string, unknown>,
});
const mockDocument = {
  nodeType: 9,
  readyState: 'complete',
  getElementById: () => null,
  querySelector: () => null,
  createComment: (data: string) => ({ nodeType: 8, data, parentNode: null }),
  createTextNode: (data: string) => ({ nodeType: 3, data, parentNode: null }),
  createDocumentFragment: () => ({
    nodeType: 11,
    firstChild: null,
    childNodes: [],
    appendChild(node: unknown) { return node; },
  }),
  importNode: () => mockDocument.createDocumentFragment(),
  createElement: () => ({
    nodeType: 1,
    innerHTML: '',
    content: {
      cloneNode: () => mockDocument.createDocumentFragment(),
    },
  }),
};

Object.defineProperties(globalThis, {
  HTMLElement: { configurable: true, value: MockElement },
  Element: { configurable: true, value: MockElement },
  window: { configurable: true, value: mockWindow },
  document: { configurable: true, value: mockDocument },
  customElements: {
    configurable: true,
    value: {
      get: (tag: string) => definitions.get(tag),
      define(tag: string, ctor: CustomElementConstructor) {
        definitions.set(tag, ctor);
        const list = defineWaiters.get(tag);
        if (list) {
          defineWaiters.delete(tag);
          for (const resolve of list) resolve();
        }
      },
      whenDefined(tag: string): Promise<CustomElementConstructor> {
        const existing = definitions.get(tag);
        if (existing) return Promise.resolve(existing);
        return new Promise(resolve => {
          let list = defineWaiters.get(tag);
          if (!list) defineWaiters.set(tag, list = []);
          list.push(() => resolve(definitions.get(tag)!));
        });
      },
      upgrade(el: unknown) {
        const target = el as MockElement;
        const ctor = definitions.get(target.localName);
        if (ctor && !(target instanceof ctor)) {
          Object.setPrototypeOf(target, ctor.prototype);
          if (target.isConnected) {
            (target as unknown as { connectedCallback?: () => void }).connectedCallback?.();
          }
        }
      },
    },
  },
});

const { TemplateElement } = await import('./template-element.js');
const { registerTemplateData, activateTemplateDefinitions } = await import('./template-registry.js');
const { resetStreamingModeForTests } = await import('./streaming-mode.js');
const {
  hydrationCompletion,
  installHydrationCompletionRuntime,
  whenHydrated,
} = await import('./hydration-completion.js');

activateTemplateDefinitions();
hydrationCompletion();

test.after(() => {
  for (const [name, desc] of [
    ['HTMLElement', savedHtml],
    ['Element', savedElement],
    ['window', savedWindow],
    ['document', savedDocument],
    ['customElements', savedCustom],
  ] as const) {
    if (desc) Object.defineProperty(globalThis, name, desc);
    else Reflect.deleteProperty(globalThis, name);
  }
});

async function collectGarbage(): Promise<void> {
  const { setFlagsFromString } = await import('node:v8');
  const { runInNewContext } = await import('node:vm');
  setFlagsFromString('--expose-gc');
  const gc = runInNewContext('gc') as () => void;
  await new Promise(resolve => setTimeout(resolve, 0));
  gc();
}

test('whenHydrated validates callback, resolves already-hydrated elements asynchronously, and installs $whenHydrated', async () => {
  assert.equal(installHydrationCompletionRuntime, hydrationCompletion);
  registerTemplateData({ 'hyd-ready': { v: 8, h: '' } });
  class HydReady extends TemplateElement {}
  HydReady.define('hyd-ready');

  const el = new HydReady();
  (el as unknown as MockElement).localName = 'hyd-ready';
  el.connectedCallback();

  await assert.rejects(
    whenHydrated(el, 'bad' as unknown as () => void),
    { name: 'TypeError' },
  );

  let syncResolved = false;
  const p = el.$whenHydrated(() => 'hydrated-ok').then(v => {
    syncResolved = true;
    return v;
  });
  assert.equal(syncResolved, false, 'completion must remain asynchronous');
  assert.equal(await p, 'hydrated-ok');

  // Disconnecting before delivery microtask skips callback and resolves undefined
  const skipped = el.$whenHydrated(() => 'should-not-run');
  (el as unknown as MockElement).isConnected = false;
  el.disconnectedCallback();
  assert.equal(await skipped, undefined);
});

test('whenHydrated passively awaits deferred SSR hydration and survives synchronous moves', async () => {
  registerTemplateData({ 'hyd-deferred': { v: 8, h: '', l: [0] } });
  let allowHydrate = false;
  class HydDeferred extends TemplateElement {
    hydratedCount = 0;
    protected override $shouldDeferSSRHydration(): boolean {
      return !allowHydrate;
    }
    protected override hydratedCallback(): void {
      this.hydratedCount++;
    }
    activateNow(): void {
      this.$activateDeferredSSR();
    }
  }
  HydDeferred.define('hyd-deferred');

  const el = new HydDeferred();
  const mock = el as unknown as MockElement;
  mock.localName = 'hyd-deferred';
  mock.firstChild = { nodeType: 3 } as ChildNode;
  el.connectedCallback();
  assert.equal(el.$hydratedFromSSR, true);

  let settled = false;
  const plainWait = el.$whenHydrated().then(() => { settled = true; });
  const cbWait = whenHydrated(el, () => el.hydratedCount);

  await Promise.resolve();
  await Promise.resolve();
  assert.equal(settled, false, 'deferred SSR must wait passively without forcing activation');

  // Simulate synchronous `insertBefore` move (`isConnected` stays true across disconnectedCallback)
  el.disconnectedCallback();
  el.connectedCallback();
  await Promise.resolve();
  assert.equal(settled, false, 'synchronous move must not cancel pending whenHydrated');

  allowHydrate = true;
  el.activateNow();
  await plainWait;
  assert.equal(settled, true);
  assert.equal(await cbWait, 1);
});

test('whenHydrated supports pre-mount elements, abandons post-mount disconnects, and releases unmounted elements to GC', async () => {
  registerTemplateData({ 'hyd-premount': { v: 8, h: '' } });
  class HydPremount extends TemplateElement {}
  HydPremount.define('hyd-premount');

  // 1. Pre-mount element resolves once connected
  const pre = new HydPremount();
  const preMock = pre as unknown as MockElement;
  preMock.localName = 'hyd-premount';
  preMock.isConnected = false;

  let mounted = false;
  const waiting = pre.$whenHydrated(() => {
    mounted = true;
    return 'mounted-now';
  });
  await Promise.resolve();
  assert.equal(mounted, false);

  preMock.isConnected = true;
  pre.connectedCallback();
  assert.equal(await waiting, 'mounted-now');

  // 2. Post-mount disconnect abandons plain wait and resolves callback to undefined
  preMock.isConnected = false;
  pre.disconnectedCallback();
  pre.$destroy();
  assert.equal(await pre.$whenHydrated(() => 'dead'), undefined);

  // 3. Never-connected pre-mount element and closure are garbage-collected cleanly via WeakMap
  function createAbandonedPremount(): [WeakRef<HydPremount>, WeakRef<object>] {
    const orphan = new HydPremount();
    (orphan as unknown as MockElement).localName = 'hyd-premount';
    (orphan as unknown as MockElement).isConnected = false;
    const closureData = {};
    void orphan.$whenHydrated(() => closureData);
    return [new WeakRef(orphan), new WeakRef(closureData)];
  }
  const [orphanRef, closureRef] = createAbandonedPremount();
  await collectGarbage();
  assert.equal(orphanRef.deref(), undefined);
  assert.equal(closureRef.deref(), undefined);
});

test('whenHydrated awaits un-upgraded custom elements and never hangs on lazyerror, missing templates, or abandoned streams', async () => {
  // 1. Missing template metadata rejects immediately with InvalidStateError
  class HydMissing extends TemplateElement {}
  const missing = new HydMissing();
  (missing as unknown as MockElement).localName = 'hyd-missing';
  const origWarn = console.warn;
  console.warn = () => {};
  try {
    missing.connectedCallback();
  } finally {
    console.warn = origWarn;
  }
  await assert.rejects(whenHydrated(missing), { name: 'InvalidStateError' });

  // 2. Hydrated callback error rejects whenHydrated with the exact error
  registerTemplateData({ 'hyd-throws': { v: 8, h: '' } });
  const boom = new Error('hydratedCallback exploded');
  class HydThrows extends TemplateElement {
    protected override hydratedCallback(): void {
      throw boom;
    }
  }
  HydThrows.define('hyd-throws');
  const throwing = new HydThrows();
  (throwing as unknown as MockElement).localName = 'hyd-throws';
  (throwing as unknown as MockElement).isConnected = false;
  const throwingWait = whenHydrated(throwing);
  (throwing as unknown as MockElement).isConnected = true;
  assert.throws(() => throwing.connectedCallback(), err => err === boom);
  await assert.rejects(throwingWait, err => err === boom);

  // 3. Un-upgraded element inside a lazy host rejects on in-flight AND terminal prior `lazyerror` (#764)
  const lazyHost = new MockElement() as unknown as Element;
  (lazyHost as unknown as MockElement).localName = 'hyd-lazy-host';
  const unupgradedFail = new MockElement() as unknown as Element;
  (unupgradedFail as unknown as MockElement).localName = 'hyd-never-defined';
  (unupgradedFail as unknown as MockElement).parentNode = lazyHost;

  const packError = new Error('Lazy region pack 404');
  const inflightFail = whenHydrated(unupgradedFail);
  const lazyEvent = new CustomEvent('lazyerror', { detail: { error: packError } });
  Object.defineProperty(lazyEvent, 'target', { value: lazyHost });
  mockWindow.dispatchEvent(lazyEvent);
  await assert.rejects(inflightFail, err => err === packError);

  // Subsequent call after terminal failure also rejects immediately without hanging!
  await assert.rejects(whenHydrated(unupgradedFail), err => err === packError);

  // 4. Un-upgraded element upgrades and resolves once defined
  registerTemplateData({ 'hyd-late-upgrade': { v: 8, h: '' } });
  const lateEl = new MockElement() as unknown as Element;
  (lateEl as unknown as MockElement).localName = 'hyd-late-upgrade';
  const lateWait = whenHydrated(lateEl, () => lateEl instanceof LateUpgraded);

  class LateUpgraded extends TemplateElement {}
  LateUpgraded.define('hyd-late-upgrade');
  assert.equal(await lateWait, true);

  // 5. Abandoned streaming boundary rejects both active and subsequent waits
  const origQuery = mockDocument.querySelector;
  mockDocument.querySelector = () => ({}) as never;
  resetStreamingModeForTests();
  try {
    registerTemplateData({ 'hyd-streamed': { v: 8, h: '' } });
    class HydStreamed extends TemplateElement {}
    HydStreamed.define('hyd-streamed');

    const streamed = new HydStreamed();
    (streamed as unknown as MockElement).localName = 'hyd-streamed';
    streamed.setAttribute('data-ws', '');
    streamed.connectedCallback();

    const streamWait = streamed.$whenHydrated();
    (streamed as unknown as Record<symbol, () => void>)[
      Symbol.for('microsoft.webui.boundaryAbandon')
    ]();
    await assert.rejects(streamWait, { name: 'InvalidStateError' });
    await assert.rejects(whenHydrated(streamed), { name: 'InvalidStateError' });
  } finally {
    mockDocument.querySelector = origQuery;
    resetStreamingModeForTests();
  }
});
