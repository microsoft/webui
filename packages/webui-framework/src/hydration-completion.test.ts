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
  addEventListener(): void {}
  removeEventListener(): void {}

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
  readyState: 'loading',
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
const { abandonDeferredElement } = await import('./streaming-cleanup.js');
const { addScripts, lazyScriptState, loadScripts } = await import('./lazy-scripts.js');
const contract = await import('./render-completion-contract.js');
const {
  hydrationCompletion,
  installHydrationCompletionRuntime,
  whenHydrated,
} = await import('./hydration-completion.js');

activateTemplateDefinitions();
hydrationCompletion();
(mockWindow as unknown as { __webuiPrefetchLazy?: unknown }).__webuiPrefetchLazy = { _ls: lazyScriptState };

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
  // 1. Missing template metadata rejects immediately with InvalidStateError + dev recovery guidance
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
  await assert.rejects(whenHydrated(missing), (err: unknown) =>
    err instanceof DOMException &&
    err.name === 'InvalidStateError' &&
    err.message.includes('Ensure the component template and script are registered'));

  // 2. Connected child with registered template whose connectedCallback has not run yet waits cleanly (Thread 2)
  registerTemplateData({ 'hyd-pending-connect': { v: 8, h: '' } });
  class HydPendingConnect extends TemplateElement {}
  HydPendingConnect.define('hyd-pending-connect');
  const pendingChild = new HydPendingConnect();
  (pendingChild as unknown as MockElement).localName = 'hyd-pending-connect';
  (pendingChild as unknown as MockElement).isConnected = true;
  const pendingChildWait = pendingChild.$whenHydrated(() => 'connected-later');
  await Promise.resolve();
  pendingChild.connectedCallback();
  assert.equal(await pendingChildWait, 'connected-later');

  // 3. Hydrated callback error rejects current AND later whenHydrated calls, then resets on disconnect/retry (Thread 9)
  registerTemplateData({ 'hyd-throws': { v: 8, h: '' } });
  const boom = new Error('hydratedCallback exploded');
  let shouldThrow = true;
  class HydThrows extends TemplateElement {
    protected override hydratedCallback(): void {
      if (shouldThrow) throw boom;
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
  // Later call while still connected still rejects with the retained failure (never falsely succeeds)
  await assert.rejects(whenHydrated(throwing), err => err === boom);
  // Genuine disconnect + destroy clears the failure so a retry can succeed
  shouldThrow = false;
  (throwing as unknown as MockElement).isConnected = false;
  throwing.disconnectedCallback();
  throwing.$destroy();
  (throwing as unknown as MockElement).isConnected = true;
  throwing.connectedCallback();
  await whenHydrated(throwing);

  // 4. Stylesheet failure reported via renderWork.x before fallback $notifyHydrated MUST reject, not resolve (Thread 1)
  registerTemplateData({ 'hyd-style-fail': { v: 8, h: '' } });
  class HydStyleFail extends TemplateElement {}
  HydStyleFail.define('hyd-style-fail');
  const styleHost = new HydStyleFail();
  (styleHost as unknown as MockElement).localName = 'hyd-style-fail';
  (styleHost as unknown as MockElement).isConnected = false;
  const styleWait = styleHost.$whenHydrated(() => 'must-not-run');
  const cssErr = new Error('child.css 404');
  (styleHost as unknown as MockElement).isConnected = true;
  // Simulate link-styles.ts: deferredCallbacks[3](failure) then synchronous fallback commit -> $notifyHydrated,
  // with no active $whenRendered() wait (observingRender stays false — Thread 1 + Thread 8).
  assert.equal(contract.observingRender, false);
  contract.renderWork?.x(styleHost, cssErr);
  styleHost.connectedCallback();
  await assert.rejects(styleWait, err => err === cssErr);

  // 5. Already-hydrated delivery stays cancellable on $destroy() while connected and remove+reinsert (Thread 3)
  registerTemplateData({ 'hyd-cancel-delivery': { v: 8, h: '' } });
  class HydCancelDelivery extends TemplateElement {}
  HydCancelDelivery.define('hyd-cancel-delivery');
  const cancelEl = new HydCancelDelivery();
  (cancelEl as unknown as MockElement).localName = 'hyd-cancel-delivery';
  cancelEl.connectedCallback();
  let ranAfterDestroy = 0;
  const destroyWait = cancelEl.$whenHydrated(() => { ranAfterDestroy++; return 'bad'; });
  cancelEl.$destroy(); // destroyed while still connected
  assert.equal(await destroyWait, undefined);
  assert.equal(ranAfterDestroy, 0);

  cancelEl.connectedCallback();
  let ranAfterRemoveReinsert = 0;
  const removeReinsertWait = cancelEl.$whenHydrated(() => { ranAfterRemoveReinsert++; return 'bad'; });
  (cancelEl as unknown as MockElement).isConnected = false;
  cancelEl.disconnectedCallback();
  (cancelEl as unknown as MockElement).isConnected = true;
  cancelEl.connectedCallback();
  assert.equal(await removeReinsertWait, undefined);
  assert.equal(ranAfterRemoveReinsert, 0);

  // 6. Lazy script failures: terminal retained query (Thread 4), shadow composedPath emitter (Thread 5),
  // transient retry & sibling region isolation (Thread 6), and upgraded child behind failed ancestor (Thread 12)
  const termErr = new SyntaxError('broken module');
  const transientErr = new Error('temporary 503');
  let retryCalls = 0;
  registerTemplateData({ 'hyd-retry-ok': { v: 8, h: '' } });
  addScripts({
    'owner::lazy:@0': ['hyd-term-tag'],
    'owner::lazy:@1': ['hyd-retry-ok'],
    'owner::lazy:@2': ['hyd-sibling-ok'],
  }, {
    'hyd-term-tag': () => Promise.reject(termErr),
    'hyd-retry-ok': () => {
      if (++retryCalls === 1) return Promise.reject(transientErr);
      class HydRetryOk extends TemplateElement {}
      HydRetryOk.define('hyd-retry-ok');
      return Promise.resolve();
    },
    'hyd-sibling-ok': () => Promise.resolve(),
  });

  // Trigger terminal failure BEFORE calling whenHydrated (Thread 4)
  await assert.rejects(loadScripts('owner::lazy:@0')!, err => err === termErr);
  const lazyOwner = new MockElement() as unknown as Element;
  (lazyOwner as unknown as MockElement).localName = 'hyd-lazy-owner';
  const termChild = new MockElement() as unknown as Element;
  (termChild as unknown as MockElement).localName = 'hyd-term-tag';
  (termChild as unknown as MockElement).parentNode = lazyOwner;
  await assert.rejects(whenHydrated(termChild), err => err === termErr);

  // Already-upgraded child behind failed undefined ancestor rejects immediately (Thread 12)
  registerTemplateData({ 'hyd-inner-upgraded': { v: 8, h: '' } });
  class HydInnerUpgraded extends TemplateElement {
    protected override $shouldDeferSSRHydration(): boolean { return true; }
  }
  HydInnerUpgraded.define('hyd-inner-upgraded');
  const innerUpgraded = new HydInnerUpgraded();
  (innerUpgraded as unknown as MockElement).localName = 'hyd-inner-upgraded';
  (innerUpgraded as unknown as MockElement).parentNode = termChild;
  (innerUpgraded as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  innerUpgraded.connectedCallback();
  await assert.rejects(whenHydrated(innerUpgraded), err => err === termErr);

  // Transient failure allows fresh retry wait to succeed, and sibling region is unaffected (Thread 6)
  const retryEl = new MockElement() as unknown as Element;
  (retryEl as unknown as MockElement).localName = 'hyd-retry-ok';
  (retryEl as unknown as MockElement).parentNode = lazyOwner;
  const siblingEl = new MockElement() as unknown as Element;
  (siblingEl as unknown as MockElement).localName = 'hyd-sibling-ok';
  (siblingEl as unknown as MockElement).parentNode = lazyOwner;
  await assert.rejects(loadScripts('owner::lazy:@1')!, err => err === transientErr);
  // Fresh wait during retry succeeds without seeing stale transient error
  const siblingWait = whenHydrated(siblingEl, () => 'sibling-ok');
  const retryWait = whenHydrated(retryEl, () => 'retry-ok');
  // Dispatching a composed lazyerror from an inner shadow emitter must NOT reject unrelated siblingEl (Thread 5)
  const innerEmitter = new MockElement() as unknown as Element;
  (innerEmitter as unknown as MockElement).localName = 'hyd-inner-emitter';
  const shadowLazyEv = new CustomEvent('lazyerror', { detail: { error: transientErr } });
  Object.defineProperty(shadowLazyEv, 'target', { value: lazyOwner });
  Object.defineProperty(shadowLazyEv, 'composedPath', { value: () => [innerEmitter, lazyOwner] });
  mockWindow.dispatchEvent(shadowLazyEv);

  await loadScripts('owner::lazy:@1');
  assert.equal(await retryWait, 'retry-ok');
  registerTemplateData({ 'hyd-sibling-ok': { v: 8, h: '' } });
  class HydSiblingOk extends TemplateElement {}
  HydSiblingOk.define('hyd-sibling-ok');
  assert.equal(await siblingWait, 'sibling-ok');

  // 7. Un-upgraded element upgrades and resolves once defined
  registerTemplateData({ 'hyd-late-upgrade': { v: 8, h: '' } });
  const lateEl = new MockElement() as unknown as Element;
  (lateEl as unknown as MockElement).localName = 'hyd-late-upgrade';
  const lateWait = whenHydrated(lateEl, () => lateEl instanceof LateUpgraded);

  class LateUpgraded extends TemplateElement {}
  LateUpgraded.define('hyd-late-upgrade');
  assert.equal(await lateWait, true);

  // 8. Un-upgraded detached element with pending whenDefined + lazyerror is GC-collected (Thread 13)
  function createOrphanUndefined(): [WeakRef<Element>, WeakRef<object>] {
    const orphan = new MockElement() as unknown as Element;
    (orphan as unknown as MockElement).localName = 'hyd-orphan-never-defined';
    (orphan as unknown as MockElement).isConnected = false;
    const payload = {};
    void whenHydrated(orphan, () => payload);
    return [new WeakRef(orphan), new WeakRef(payload)];
  }
  const [undefRef, undefPayloadRef] = createOrphanUndefined();
  await collectGarbage();
  assert.equal(undefRef.deref(), undefined);
  assert.equal(undefPayloadRef.deref(), undefined);

  // 9. Streaming boundary abandonment rejects both defined AND unupgraded roots (Thread 11),
  // and static host commit settles waiting hydration promises (Thread 7)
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
    abandonDeferredElement(streamed);
    await assert.rejects(streamWait, { name: 'InvalidStateError' });
    await assert.rejects(whenHydrated(streamed), { name: 'InvalidStateError' });

    // Unupgraded streamed element abandoned by streaming cleanup rejects without hanging (Thread 11)
    const unupgradedStreamed = new MockElement() as unknown as Element;
    (unupgradedStreamed as unknown as MockElement).localName = 'hyd-stream-unupgraded';
    unupgradedStreamed.setAttribute('data-ws', '');
    const unupgradedStreamWait = whenHydrated(unupgradedStreamed);
    abandonDeferredElement(unupgradedStreamed);
    await assert.rejects(unupgradedStreamWait, { name: 'InvalidStateError' });

    // Streamed static host boundary commit notifies existing waiter (Thread 7)
    registerTemplateData({ 'hyd-stream-static': { v: 8, h: '', l: [0], th: 1 } });
    class HydStreamStatic extends TemplateElement {
      protected override $shouldDeferSSRHydration(): boolean { return true; }
    }
    HydStreamStatic.define('hyd-stream-static');
    const staticEl = new HydStreamStatic();
    (staticEl as unknown as MockElement).localName = 'hyd-stream-static';
    staticEl.setAttribute('data-ws', '');
    staticEl.connectedCallback();
    const staticWait = staticEl.$whenHydrated(() => 'static-committed');
    staticEl.removeAttribute('data-ws');
    (mockWindow.__webui as { _hc?: (el: Element, ok: number) => void })._hc?.(staticEl, 1);
    assert.equal(await staticWait, 'static-committed');
  } finally {
    mockDocument.querySelector = origQuery;
    resetStreamingModeForTests();
  }
  // 10. Non-HTML-namespace hyphenated tags (e.g. SVG <font-face>) and invalid hyphenated names
  // where customElements.whenDefined() rejects with SyntaxError must settle cleanly without hanging/leaking.
  const svgFontFace = new MockElement() as unknown as Element;
  (svgFontFace as unknown as MockElement).localName = 'font-face';
  Object.defineProperty(svgFontFace, 'namespaceURI', { value: 'http://www.w3.org/2000/svg' });
  assert.equal(await whenHydrated(svgFontFace, () => 'svg-ok'), 'svg-ok');

  const detachedSvg = new MockElement() as unknown as Element;
  (detachedSvg as unknown as MockElement).localName = 'color-profile';
  (detachedSvg as unknown as MockElement).isConnected = false;
  Object.defineProperty(detachedSvg, 'namespaceURI', { value: 'http://www.w3.org/2000/svg' });
  assert.equal(await whenHydrated(detachedSvg, () => 'must-skip'), undefined);

  const origWhenDefined = customElements.whenDefined;
  let activeLazyListeners = 0;
  const origAdd = mockWindow.addEventListener.bind(mockWindow);
  const origRemove = mockWindow.removeEventListener.bind(mockWindow);
  mockWindow.addEventListener = ((type: string, listener: EventListenerOrEventListenerObject | null, opts?: boolean | AddEventListenerOptions) => {
    if (type === 'lazyerror') activeLazyListeners++;
    return origAdd(type, listener, opts);
  }) as typeof mockWindow.addEventListener;
  mockWindow.removeEventListener = ((type: string, listener: EventListenerOrEventListenerObject | null, opts?: boolean | EventListenerOptions) => {
    if (type === 'lazyerror') activeLazyListeners--;
    return origRemove(type, listener, opts);
  }) as typeof mockWindow.removeEventListener;
  customElements.whenDefined = (tag: string) =>
    tag === 'annotation-xml'
      ? Promise.reject(new DOMException('Invalid custom element name', 'SyntaxError'))
      : origWhenDefined.call(customElements, tag);
  try {
    const invalidHyphen = new MockElement() as unknown as Element;
    (invalidHyphen as unknown as MockElement).localName = 'annotation-xml';
    assert.equal(await whenHydrated(invalidHyphen, () => 'invalid-settled'), 'invalid-settled');
    assert.equal(activeLazyListeners, 0);

    const detachedInvalid = new MockElement() as unknown as Element;
    (detachedInvalid as unknown as MockElement).localName = 'annotation-xml';
    (detachedInvalid as unknown as MockElement).isConnected = false;
    assert.equal(await whenHydrated(detachedInvalid, () => 'must-skip'), undefined);
    assert.equal(activeLazyListeners, 0);
  } finally {
    customElements.whenDefined = origWhenDefined;
    mockWindow.addEventListener = origAdd;
    mockWindow.removeEventListener = origRemove;
  }

  // 11. Non-terminal "the component has not upgraded" block must not reject hydration waits
  const unupgradedAttrEl = new MockElement() as unknown as Element;
  (unupgradedAttrEl as unknown as MockElement).localName = 'hyd-attr-before-upgrade';
  const unupgradedAttrWait = whenHydrated(unupgradedAttrEl, () => 'upgraded-ok');
  contract.blockRenderWork(unupgradedAttrEl, 'the component has not upgraded');
  registerTemplateData({ 'hyd-attr-before-upgrade': { v: 8, h: '' } });
  class HydAttrBeforeUpgrade extends TemplateElement {}
  HydAttrBeforeUpgrade.define('hyd-attr-before-upgrade');
  Object.setPrototypeOf(unupgradedAttrEl, HydAttrBeforeUpgrade.prototype);
  (unupgradedAttrEl as unknown as HydAttrBeforeUpgrade).connectedCallback();
  assert.equal(await unupgradedAttrWait, 'upgraded-ok');

  // 12. Duplicate whenDefined() reactions are not attached when earlier waiters cancel/GC
  let whenDefinedCalls = 0;
  const origWD2 = customElements.whenDefined;
  customElements.whenDefined = (tag: string) => {
    if (tag === 'hyd-once-defined') whenDefinedCalls++;
    return origWD2.call(customElements, tag);
  };
  try {
    const onceA = new MockElement() as unknown as Element;
    (onceA as unknown as MockElement).localName = 'hyd-once-defined';
    const wA = whenHydrated(onceA, () => 'a');
    (onceA as unknown as MockElement).isConnected = false;
    contract.renderWork?.c(onceA);
    assert.equal(await wA, undefined);

    const onceB = new MockElement() as unknown as Element;
    (onceB as unknown as MockElement).localName = 'hyd-once-defined';
    const wB = whenHydrated(onceB, () => 'b');
    assert.equal(whenDefinedCalls, 1);
    registerTemplateData({ 'hyd-once-defined': { v: 8, h: '' } });
    class HydOnceDefined extends TemplateElement {}
    HydOnceDefined.define('hyd-once-defined');
    Object.setPrototypeOf(onceB, HydOnceDefined.prototype);
    (onceB as unknown as HydOnceDefined).connectedCallback();
    assert.equal(await wB, 'b');
  } finally {
    customElements.whenDefined = origWD2;
  }

  // 13. Post-hydration reactive update errors must not poison subsequent whenHydrated() calls
  registerTemplateData({ 'hyd-post-error': { v: 8, h: '' } });
  class HydPostError extends TemplateElement {}
  HydPostError.define('hyd-post-error');
  const postErrEl = new HydPostError();
  (postErrEl as unknown as MockElement).localName = 'hyd-post-error';
  postErrEl.connectedCallback();
  assert.equal(await postErrEl.$whenHydrated(() => 'first-ok'), 'first-ok');
  const updateErr = new Error('reactive setter boom');
  contract.renderWork?.x(postErrEl, updateErr);
  assert.throws(() => contract.invokeRenderCallback(postErrEl, () => { throw updateErr; }), err => err === updateErr);
  assert.equal(await postErrEl.$whenHydrated(() => 'still-hydrated'), 'still-hydrated');

  // 14. Sibling lazyerror on owner must not reject an already-defined child waiting behind a barrier
  registerTemplateData({ 'hyd-barrier-child': { v: 8, h: '', l: [0] } });
  class HydBarrierChild extends TemplateElement {
    protected override $shouldDeferSSRHydration(): boolean { return true; }
    activate(): void { this.$activateDeferredSSR(); }
  }
  HydBarrierChild.define('hyd-barrier-child');
  const barrierChild = new HydBarrierChild();
  (barrierChild as unknown as MockElement).localName = 'hyd-barrier-child';
  (barrierChild as unknown as MockElement).parentNode = lazyOwner;
  (barrierChild as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  barrierChild.connectedCallback();
  const barrierWait = barrierChild.$whenHydrated(() => 'barrier-survived');
  const siblingErrEv = new CustomEvent('lazyerror', { detail: { error: new Error('sibling pack 404') } });
  Object.defineProperty(siblingErrEv, 'target', { value: lazyOwner });
  mockWindow.dispatchEvent(siblingErrEv);
  barrierChild.activate();
  assert.equal(await barrierWait, 'barrier-survived');

  // 15. Registered constructor does not mark an unupgraded sibling as already hydrated,
  // and a failed/inert upgrade rejects with InvalidStateError instead of hanging forever.
  registerTemplateData({ 'hyd-mid-define': { v: 8, h: '', l: [0] } });
  class HydMidDefine extends TemplateElement {
    protected override $shouldDeferSSRHydration(): boolean { return true; }
    activate(): void { this.$activateDeferredSSR(); }
  }
  HydMidDefine.define('hyd-mid-define');
  const notYetUpgraded = new MockElement() as unknown as Element;
  (notYetUpgraded as unknown as MockElement).localName = 'hyd-mid-define';
  (notYetUpgraded as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  let midDefineRan = false;
  const midDefineWait = whenHydrated(notYetUpgraded, () => {
    midDefineRan = true;
    return 'after-defer';
  });
  // Synchronous upgrade in the same turn (simulating customElements.define() sibling loop).
  Object.setPrototypeOf(notYetUpgraded, HydMidDefine.prototype);
  (notYetUpgraded as unknown as HydMidDefine).connectedCallback();
  await Promise.resolve();
  assert.equal(midDefineRan, false, 'deferred sibling must still wait after upgrade');
  (notYetUpgraded as unknown as HydMidDefine).activate();
  assert.equal(await midDefineWait, 'after-defer');

  // If upgrade fails (e.g. throwing constructor before super() or inert document), reject cleanly.
  const stuckUnupgraded = new MockElement() as unknown as Element;
  (stuckUnupgraded as unknown as MockElement).localName = 'hyd-mid-define';
  await assert.rejects(whenHydrated(stuckUnupgraded), { name: 'InvalidStateError' });

  // 16. Third-party undefined element on the same owner is not rejected by an unrelated lazyerror
  const thirdParty = new MockElement() as unknown as Element;
  (thirdParty as unknown as MockElement).localName = 'third-party-widget';
  (thirdParty as unknown as MockElement).parentNode = lazyOwner;
  const thirdPartyWait = whenHydrated(thirdParty, () => 'third-party-ok');
  const unrelatedLazyEv = new CustomEvent('lazyerror', { detail: { error: new Error('unrelated region') } });
  Object.defineProperty(unrelatedLazyEv, 'target', { value: lazyOwner });
  mockWindow.dispatchEvent(unrelatedLazyEv);
  class ThirdPartyWidget extends HTMLElement {}
  customElements.define('third-party-widget', ThirdPartyWidget);
  Object.setPrototypeOf(thirdParty, ThirdPartyWidget.prototype);
  assert.equal(await thirdPartyWait, 'third-party-ok');

  // 17. Interaction boundary failures: retained for late waits, cleared on reinstall,
  // disposed old loaders do not reject reinstalled boundaries, and nested active boundaries are isolated.
  const { installInteractionHydration, wakeInteractionHydration } = await import('./interaction-hydration.js');
  const interactionHost = new MockElement() as unknown as Element;
  (interactionHost as unknown as MockElement).localName = 'hyd-interaction-root';
  const nestedHost = new MockElement() as unknown as Element;
  (nestedHost as unknown as MockElement).localName = 'hyd-nested-root';
  (nestedHost as unknown as MockElement).parentNode = interactionHost;
  const interactionChild = new MockElement() as unknown as Element;
  (interactionChild as unknown as MockElement).localName = 'hyd-interaction-child';
  (interactionChild as unknown as MockElement).parentNode = interactionHost;
  const nestedChild = new MockElement() as unknown as Element;
  (nestedChild as unknown as MockElement).localName = 'hyd-nested-child';
  (nestedChild as unknown as MockElement).parentNode = nestedHost;

  // Dispose an in-flight loader and reinstall: old loader rejection must be a no-op.
  let rejectOldLoader!: (err: unknown) => void;
  let resolveNewLoader!: () => void;
  const disposeOld = installInteractionHydration({
    root: interactionHost,
    load: () => new Promise<void>((_, no) => { rejectOldLoader = no; }),
    onError: () => {},
  });
  const oldWake = wakeInteractionHydration(interactionHost).catch(() => {});
  await Promise.resolve();
  disposeOld();
  const disposeNew = installInteractionHydration({
    root: interactionHost,
    load: () => new Promise<void>(ok => { resolveNewLoader = ok; }),
    onError: () => {},
  });
  const reinstalledWait = whenHydrated(interactionChild, () => 'reinstalled-ok');
  rejectOldLoader(new Error('stale disposed loader'));
  await oldWake;
  const newWake = wakeInteractionHydration(interactionHost);
  await Promise.resolve();
  resolveNewLoader();
  await newWake;
  class HydInteractionChild extends HTMLElement {}
  customElements.define('hyd-interaction-child', HydInteractionChild);
  Object.setPrototypeOf(interactionChild, HydInteractionChild.prototype);
  assert.equal(await reinstalledWait, 'reinstalled-ok');
  disposeNew();

  // Outer interaction failure rejects direct undefined descendants (including late waits
  // and tags listed in lazy-scripts loaders whose lazy load has never started),
  // ignores nested active boundary descendants, and clears on reinstall.
  addScripts({ 'owner::lazy:@unused': ['hyd-registered-unused'] }, {
    'hyd-registered-unused': () => Promise.resolve(),
  });
  const registeredUnusedChild = new MockElement() as unknown as Element;
  (registeredUnusedChild as unknown as MockElement).localName = 'hyd-registered-unused';
  (registeredUnusedChild as unknown as MockElement).parentNode = interactionHost;
  const outerChild = new MockElement() as unknown as Element;
  (outerChild as unknown as MockElement).localName = 'hyd-outer-child';
  (outerChild as unknown as MockElement).parentNode = interactionHost;
  const interactionErr = new Error('interaction chunk failed');
  const disposeNested = installInteractionHydration({
    root: nestedHost,
    load: () => new Promise<void>(() => {}),
    onError: () => {},
  });
  installInteractionHydration({
    root: interactionHost,
    load: () => Promise.reject(interactionErr),
    onError: () => {},
  });
  const outerWait = whenHydrated(outerChild);
  const unusedLazyWait = whenHydrated(registeredUnusedChild);
  const nestedWait = whenHydrated(nestedChild, () => 'nested-ok');
  await wakeInteractionHydration(interactionHost).catch(() => {});
  await assert.rejects(outerWait, err => err === interactionErr);
  await assert.rejects(unusedLazyWait, err => err === interactionErr);
  // Late waits after terminal interaction failure also reject immediately instead of hanging.
  await assert.rejects(whenHydrated(outerChild), err => err === interactionErr);
  await assert.rejects(whenHydrated(registeredUnusedChild), err => err === interactionErr);
  // Nested active boundary child is unaffected by outer failure.
  class HydNestedChild extends HTMLElement {}
  customElements.define('hyd-nested-child', HydNestedChild);
  Object.setPrototypeOf(nestedChild, HydNestedChild.prototype);
  assert.equal(await nestedWait, 'nested-ok');
  disposeNested();

  // Reinstalling clears the retained interaction failure.
  const disposeReinstalled = installInteractionHydration({
    root: interactionHost,
    load: () => Promise.resolve(),
  });
  const afterReinstallWait = whenHydrated(outerChild, () => 'cleared-on-reinstall');
  class HydOuterChild extends HTMLElement {}
  customElements.define('hyd-outer-child', HydOuterChild);
  Object.setPrototypeOf(outerChild, HydOuterChild.prototype);
  assert.equal(await afterReinstallWait, 'cleared-on-reinstall');
  disposeReinstalled();

  // 18. NoopTemplateHost disconnect cancels queued delivery before microtask runs,
  // and wrapped NoopTemplateHost does not throw when an own `hasAttribute` property shadows Element.prototype.hasAttribute.
  const noopEl = new MockElement() as unknown as Element;
  (noopEl as unknown as MockElement).localName = 'hyd-noop-host';
  class HydNoopHost extends HTMLElement {}
  customElements.define('hyd-noop-host', HydNoopHost);
  Object.setPrototypeOf(noopEl, HydNoopHost.prototype);
  (noopEl as unknown as MockElement).isConnected = false;
  let noopRan = 0;
  const noopWait = whenHydrated(noopEl, () => { noopRan++; return 'bad'; });
  (noopEl as unknown as MockElement).isConnected = true;
  (mockWindow.__webui as { _hc?: (el: Element, ok: number) => void })._hc?.(noopEl, 1);
  // Remove and reinsert before delivery microtask: _hc(el, 4) cancels queued delivery.
  (noopEl as unknown as MockElement).isConnected = false;
  (mockWindow.__webui as { _hc?: (el: Element, ok: number) => void })._hc?.(noopEl, 4);
  (noopEl as unknown as MockElement).isConnected = true;
  assert.equal(await noopWait, undefined);
  assert.equal(noopRan, 0);

  // Wrapped NoopTemplateHost with own shadowed `hasAttribute` value in streaming mode must not throw.
  const wrapNoop = (mockWindow.__webui as { _hn?: (b: CustomElementConstructor) => CustomElementConstructor })._hn;
  assert.ok(wrapNoop, 'hydration.js installs _hn wrapper');
  class FakeBaseNoop extends HTMLElement {
    connectedCallback(): void {
      // Simulate `:has-attribute="{{v}}"` applied by applyPendingNoopHostState()
      (this as unknown as Record<string, unknown>).hasAttribute = 'shadowed';
    }
  }
  const WrappedNoop = wrapNoop!(FakeBaseNoop as unknown as CustomElementConstructor);
  customElements.define('hyd-shadowed-noop', WrappedNoop);
  const origQuery2 = mockDocument.querySelector;
  mockDocument.querySelector = () => ({}) as never;
  resetStreamingModeForTests();
  try {
    const shadowedHost = new WrappedNoop() as unknown as HTMLElement & { connectedCallback(): void };
    (shadowedHost as unknown as MockElement).localName = 'hyd-shadowed-noop';
    (shadowedHost as unknown as MockElement).isConnected = false;
    const shadowedWait = whenHydrated(shadowedHost, () => 'shadowed-ok');
    (shadowedHost as unknown as MockElement).isConnected = true;
    shadowedHost.connectedCallback();
    assert.equal(await shadowedWait, 'shadowed-ok');
    assert.equal(await whenHydrated(shadowedHost, () => 'shadowed-again'), 'shadowed-again');
  } finally {
    mockDocument.querySelector = origQuery2;
    resetStreamingModeForTests();
  }

  // 19. Child inside an SSR-open <if lazy> body whose owner is a defined, deferred component under a
  // failed interaction boundary is NOT rejected (both existing and late waits resolve when owner activates).
  const ssrLazyRegion = 'hyd-defer-lazy-owner::lazy:@0';
  registerTemplateData({
    'hyd-defer-lazy-owner': { v: 8, h: '', l: [0], lp: { [ssrLazyRegion]: '/packs/0.js' } },
    [ssrLazyRegion]: { v: 8, h: '', f: ssrLazyRegion, o: 'hyd-defer-lazy-owner' },
    'hyd-ssr-lazy-child': { v: 8, h: '' },
  });
  addScripts({ [ssrLazyRegion]: ['hyd-ssr-lazy-child'] }, {
    'hyd-ssr-lazy-child': () => {
      class HydSsrLazyChild extends TemplateElement {}
      HydSsrLazyChild.define('hyd-ssr-lazy-child');
      return Promise.resolve();
    },
  });
  class HydDeferLazyOwner extends TemplateElement {
    protected override $shouldDeferSSRHydration(): boolean { return true; }
    activate(): void { this.$activateDeferredSSR(); }
  }
  HydDeferLazyOwner.define('hyd-defer-lazy-owner');
  const deferOwnerHost = new MockElement() as unknown as Element;
  (deferOwnerHost as unknown as MockElement).localName = 'hyd-outer-interaction-owner';
  const deferOwner = new HydDeferLazyOwner();
  (deferOwner as unknown as MockElement).localName = 'hyd-defer-lazy-owner';
  (deferOwner as unknown as MockElement).parentNode = deferOwnerHost;
  (deferOwner as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  deferOwner.connectedCallback();

  const ssrLazyChild = new MockElement() as unknown as Element;
  (ssrLazyChild as unknown as MockElement).localName = 'hyd-ssr-lazy-child';
  (ssrLazyChild as unknown as MockElement).parentNode = deferOwner;

  const deferInteractionErr = new Error('outer interaction load failed');
  installInteractionHydration({
    root: deferOwnerHost,
    load: () => Promise.reject(deferInteractionErr),
    onError: () => {},
  });
  const existingLazyChildWait = whenHydrated(ssrLazyChild, () => 'existing-ok');
  await wakeInteractionHydration(deferOwnerHost).catch(() => {});
  // Late wait after outer interaction failure must also stay pending, not reject!
  const lateLazyChildWait = whenHydrated(ssrLazyChild, () => 'late-ok');

  // Now the deferred owner activates and loads its SSR-open lazy region script independently.
  deferOwner.activate();
  await loadScripts(ssrLazyRegion);
  Object.setPrototypeOf(ssrLazyChild, customElements.get('hyd-ssr-lazy-child')!.prototype);
  (ssrLazyChild as unknown as InstanceType<typeof TemplateElement>).connectedCallback();
  assert.deepEqual(await Promise.all([existingLazyChildWait, lateLazyChildWait]), ['existing-ok', 'late-ok']);

  // 20. Already-hydrated fast path installs zero window 'lazyerror' listeners
  let readyLazyAdds = 0;
  const origAddReady = mockWindow.addEventListener.bind(mockWindow);
  mockWindow.addEventListener = ((type: string, listener: EventListenerOrEventListenerObject | null, opts?: boolean | AddEventListenerOptions) => {
    if (type === 'lazyerror') readyLazyAdds++;
    return origAddReady(type, listener, opts);
  }) as typeof mockWindow.addEventListener;
  try {
    const fastEl = new HydPostError();
    (fastEl as unknown as MockElement).localName = 'hyd-post-error';
    fastEl.connectedCallback();
    assert.equal(await fastEl.$whenHydrated(() => 'fast-ok'), 'fast-ok');
    assert.equal(readyLazyAdds, 0, 'already-hydrated wait must not attach window lazyerror listener');
  } finally {
    mockWindow.addEventListener = origAddReady;
  }

  // Ensure live contract.renderWork binding stays active
  assert.ok(contract.renderWork !== undefined);
});
