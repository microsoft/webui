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
  addEventListener: () => {},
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
const { installTemplateElementRuntime } = await import('./static-host.js');
const { installInteractionHydration, wakeInteractionHydration } = await import('./interaction-hydration.js');
const {
  hydrationCompletion,
  installHydrationCompletionRuntime,
  whenHydrated,
} = await import('./hydration-completion.js');

activateTemplateDefinitions();
(mockWindow.__webui as { _ls?: unknown })._ls = lazyScriptState;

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

test('standalone whenHydrated handles staticHosts defined and interaction loaders failed before lazy hook install', async () => {
  assert.equal((mockWindow.__webui as { _hc?: unknown })._hc, undefined);
  assert.equal((mockWindow.__webui as { _hn?: unknown })._hn, undefined);

  registerTemplateData({
    'hyd-preexisting-static': { v: 8, h: '<span></span>', l: [0], th: 1 },
    'hyd-preexisting-noop': { v: 8, h: '', th: 1 },
  });
  installTemplateElementRuntime();

  const PreStaticCtor = customElements.get('hyd-preexisting-static')!;
  const PreNoopCtor = customElements.get('hyd-preexisting-noop')!;
  assert.ok(PreStaticCtor);
  assert.ok(PreNoopCtor);

  const preFailRoot = new MockElement() as unknown as Element;
  (preFailRoot as unknown as MockElement).localName = 'div';
  const preFailChild = new MockElement() as unknown as Element;
  (preFailChild as unknown as MockElement).localName = 'hyd-preinstall-failed-child';
  (preFailChild as unknown as MockElement).parentNode = preFailRoot;
  const preInstallErr = new Error('interaction loader failed before whenHydrated');
  installInteractionHydration({
    root: preFailRoot,
    load: () => Promise.reject(preInstallErr),
    onError: () => {},
  });
  await assert.rejects(wakeInteractionHydration(preFailRoot), err => err === preInstallErr);
  assert.equal((mockWindow.__webui as { _hc?: unknown })._hc, undefined);

  // First standalone whenHydrated() call installs hooks lazily after staticHosts & interaction failure.
  const preStatic = new PreStaticCtor() as unknown as InstanceType<typeof TemplateElement>;
  (preStatic as unknown as MockElement).localName = 'hyd-preexisting-static';
  (preStatic as unknown as MockElement).isConnected = false;
  (preStatic as unknown as MockElement).firstChild = { nodeType: 1 } as ChildNode;
  const preStaticWait = whenHydrated(preStatic, () => 'pre-static-ready');
  (preStatic as unknown as MockElement).isConnected = true;
  preStatic.connectedCallback();
  assert.equal(await preStaticWait, 'pre-static-ready');
  assert.equal((preStatic as unknown as { $deferredSSR?: boolean }).$deferredSSR, true);

  // Detaching an already-connected dormant static host abandons subsequent waits while disconnected,
  // and reconnecting then calling whenHydrated() resolves again.
  (preStatic as unknown as MockElement).isConnected = false;
  preStatic.disconnectedCallback();
  assert.equal(await whenHydrated(preStatic, () => 'should-skip'), undefined);
  (preStatic as unknown as MockElement).isConnected = true;
  preStatic.connectedCallback();
  assert.equal(await whenHydrated(preStatic, () => 'pre-static-reconnected'), 'pre-static-reconnected');

  const preNoop = new PreNoopCtor() as unknown as HTMLElement & { connectedCallback(): void };
  (preNoop as unknown as MockElement).localName = 'hyd-preexisting-noop';
  (preNoop as unknown as MockElement).isConnected = false;
  const preNoopWait = whenHydrated(preNoop, () => 'pre-noop-ready');
  (preNoop as unknown as MockElement).isConnected = true;
  preNoop.connectedCallback();
  assert.equal(await preNoopWait, 'pre-noop-ready');

  // Late waiter under the pre-install failed interaction boundary rejects instead of hanging.
  await assert.rejects(whenHydrated(preFailChild), err => err === preInstallErr);

  // Reinstalling the boundary clears the retained failure.
  const disposeRetry = installInteractionHydration({
    root: preFailRoot,
    load: () => new Promise(() => {}),
  });
  let retrySettled = false;
  const retryWait = whenHydrated(preFailChild).then(
    () => { retrySettled = true; },
    () => { retrySettled = true; },
  );
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(retrySettled, false);
  disposeRetry();
  (preFailChild as unknown as MockElement).isConnected = false;
  await Promise.race([retryWait, Promise.resolve()]);
});

test('whenHydrated validates callback, resolves already-hydrated elements asynchronously, and installs $whenHydrated', async () => {
  hydrationCompletion();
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

test('whenHydrated rejects missing templates, mount/stylesheet failures, and cancels already-hydrated deliveries', async () => {
  // Missing template metadata rejects immediately with InvalidStateError + dev recovery guidance.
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

  // Connected child with registered template whose connectedCallback has not run yet waits cleanly.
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

  // Hydrated callback error rejects current and later whenHydrated calls, then resets on disconnect/retry.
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
  await assert.rejects(whenHydrated(throwing), err => err === boom);
  shouldThrow = false;
  (throwing as unknown as MockElement).isConnected = false;
  throwing.disconnectedCallback();
  throwing.$destroy();
  (throwing as unknown as MockElement).isConnected = true;
  throwing.connectedCallback();
  await whenHydrated(throwing);

  // Stylesheet failure reported via renderWork.x before fallback $notifyHydrated rejects without toggling observingRender.
  registerTemplateData({ 'hyd-style-fail': { v: 8, h: '' } });
  class HydStyleFail extends TemplateElement {}
  HydStyleFail.define('hyd-style-fail');
  const styleHost = new HydStyleFail();
  (styleHost as unknown as MockElement).localName = 'hyd-style-fail';
  (styleHost as unknown as MockElement).isConnected = false;
  const styleWait = styleHost.$whenHydrated(() => 'must-not-run');
  const cssErr = new Error('child.css 404');
  (styleHost as unknown as MockElement).isConnected = true;
  assert.equal(contract.observingRender, false);
  contract.renderWork?.x(styleHost, cssErr);
  styleHost.connectedCallback();
  await assert.rejects(styleWait, err => err === cssErr);

  // Already-hydrated delivery stays cancellable on $destroy() while connected and remove+reinsert.
  registerTemplateData({ 'hyd-cancel-delivery': { v: 8, h: '' } });
  class HydCancelDelivery extends TemplateElement {}
  HydCancelDelivery.define('hyd-cancel-delivery');
  const cancelEl = new HydCancelDelivery();
  (cancelEl as unknown as MockElement).localName = 'hyd-cancel-delivery';
  cancelEl.connectedCallback();
  let ranAfterDestroy = 0;
  const destroyWait = cancelEl.$whenHydrated(() => { ranAfterDestroy++; return 'bad'; });
  cancelEl.$destroy();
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
});

test('whenHydrated handles lazy-script failures, retries, shadow composedPath, and third-party isolation', async () => {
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

  // Retained terminal failure before calling whenHydrated.
  await assert.rejects(loadScripts('owner::lazy:@0')!, err => err === termErr);
  const lazyOwner = new MockElement() as unknown as Element;
  (lazyOwner as unknown as MockElement).localName = 'hyd-lazy-owner';
  const termChild = new MockElement() as unknown as Element;
  (termChild as unknown as MockElement).localName = 'hyd-term-tag';
  (termChild as unknown as MockElement).parentNode = lazyOwner;
  await assert.rejects(whenHydrated(termChild), err => err === termErr);

  // Already-upgraded child behind failed undefined ancestor rejects immediately.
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

  // Transient failure allows retry, and shadow composedPath lazyerror does not reject siblings.
  const retryEl = new MockElement() as unknown as Element;
  (retryEl as unknown as MockElement).localName = 'hyd-retry-ok';
  (retryEl as unknown as MockElement).parentNode = lazyOwner;
  const siblingEl = new MockElement() as unknown as Element;
  (siblingEl as unknown as MockElement).localName = 'hyd-sibling-ok';
  (siblingEl as unknown as MockElement).parentNode = lazyOwner;
  await assert.rejects(loadScripts('owner::lazy:@1')!, err => err === transientErr);
  const siblingWait = whenHydrated(siblingEl, () => 'sibling-ok');
  const retryWait = whenHydrated(retryEl, () => 'retry-ok');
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

  // Sibling lazyerror on owner must not reject an already-defined child waiting behind a barrier.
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

  // Third-party undefined element on the same owner is not rejected by an unrelated lazyerror.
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
});

test('whenHydrated handles late upgrades, GC, non-HTML/invalid hyphenated tags, failed upgrades, and iframe registries', async () => {
  // Un-upgraded element upgrades and resolves once defined.
  registerTemplateData({ 'hyd-late-upgrade': { v: 8, h: '' } });
  const lateEl = new MockElement() as unknown as Element;
  (lateEl as unknown as MockElement).localName = 'hyd-late-upgrade';
  const lateWait = whenHydrated(lateEl, () => lateEl instanceof LateUpgraded);

  class LateUpgraded extends TemplateElement {}
  LateUpgraded.define('hyd-late-upgrade');
  assert.equal(await lateWait, true);

  // Un-upgraded detached element with pending whenDefined + lazyerror is GC-collected.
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

  // Non-HTML-namespace hyphenated tags and invalid hyphenated names settle without hanging or leaking.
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

  // Non-terminal "the component has not upgraded" block must not reject hydration waits.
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

  // Duplicate whenDefined() reactions are not attached when earlier waiters cancel/GC.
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

  // Post-hydration reactive update errors must not poison subsequent whenHydrated() calls.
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

  // Registered constructor does not mark an unupgraded sibling as already hydrated,
  // and failed upgrades (including throwing after super(), where :defined is false) reject with InvalidStateError.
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
  Object.setPrototypeOf(notYetUpgraded, HydMidDefine.prototype);
  (notYetUpgraded as unknown as HydMidDefine).connectedCallback();
  await Promise.resolve();
  assert.equal(midDefineRan, false, 'deferred sibling must still wait after upgrade');
  (notYetUpgraded as unknown as HydMidDefine).activate();
  assert.equal(await midDefineWait, 'after-defer');

  const stuckUnupgraded = new MockElement() as unknown as Element;
  (stuckUnupgraded as unknown as MockElement).localName = 'hyd-mid-define';
  await assert.rejects(whenHydrated(stuckUnupgraded), { name: 'InvalidStateError' });

  // Constructor that threw after super(): instanceof ctor is true, but native :defined does not match.
  // Also verify own component `matches()` methods cannot shadow Element.prototype.matches.
  class NativeFailedAfterSuper extends HTMLElement {}
  customElements.define('hyd-failed-after-super', NativeFailedAfterSuper);
  const failedAfterSuper = new NativeFailedAfterSuper() as unknown as Element;
  (failedAfterSuper as unknown as MockElement).localName = 'hyd-failed-after-super';
  const origProtoMatches = (Element.prototype as { matches?: (sel: string) => boolean }).matches;
  (Element.prototype as { matches?: (sel: string) => boolean }).matches = function (sel: string) {
    return this !== failedAfterSuper && sel === ':defined';
  };
  try {
    await assert.rejects(whenHydrated(failedAfterSuper), { name: 'InvalidStateError' });

    class NativeWithMatches extends HTMLElement {}
    customElements.define('hyd-domain-matches', NativeWithMatches);
    const domainMatchesEl = new NativeWithMatches() as unknown as Element;
    (domainMatchesEl as unknown as MockElement).localName = 'hyd-domain-matches';
    (domainMatchesEl as unknown as Record<string, unknown>).matches = () => {
      throw new Error('domain matches() must not be called');
    };
    assert.equal(await whenHydrated(domainMatchesEl, () => 'matches-safe'), 'matches-safe');
  } finally {
    if (origProtoMatches === undefined) {
      delete (Element.prototype as { matches?: (sel: string) => boolean }).matches;
    } else {
      (Element.prototype as { matches?: (sel: string) => boolean }).matches = origProtoMatches;
    }
  }

  // Same-origin iframe element uses its own ownerDocument.defaultView.customElements registry.
  const iframeDefs = new Map<string, CustomElementConstructor>();
  const iframeWaiters = new Map<string, Array<() => void>>();
  const iframeRegistry = {
    get: (name: string) => iframeDefs.get(name),
    define(name: string, ctor: CustomElementConstructor) {
      iframeDefs.set(name, ctor);
      const list = iframeWaiters.get(name);
      if (list) { iframeWaiters.delete(name); for (const fn of list) fn(); }
    },
    upgrade() {},
    whenDefined(name: string) {
      if (iframeDefs.has(name)) return Promise.resolve(iframeDefs.get(name)!);
      return new Promise(resolve => {
        const list = iframeWaiters.get(name) ?? [];
        list.push(() => resolve(iframeDefs.get(name)!));
        iframeWaiters.set(name, list);
      });
    },
  } as unknown as CustomElementRegistry;
  const iframeEl = new MockElement() as unknown as Element;
  (iframeEl as unknown as MockElement).localName = 'iframe-only-el';
  (iframeEl as unknown as { ownerDocument: unknown }).ownerDocument = {
    defaultView: { customElements: iframeRegistry },
  };
  class IframeOnlyEl extends HTMLElement {}
  const iframeWait = whenHydrated(iframeEl, () => 'iframe-ok');
  iframeRegistry.define('iframe-only-el', IframeOnlyEl);
  Object.setPrototypeOf(iframeEl, IframeOnlyEl.prototype);
  assert.equal(await iframeWait, 'iframe-ok');

  // Already-hydrated fast path installs zero window 'lazyerror' listeners.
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
});

test('whenHydrated handles streaming boundaries, static hosts, and interaction boundaries', async () => {
  // Streaming abandonment rejects defined and unupgraded roots; static commit settles waiters.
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

    const unupgradedStreamed = new MockElement() as unknown as Element;
    (unupgradedStreamed as unknown as MockElement).localName = 'hyd-stream-unupgraded';
    unupgradedStreamed.setAttribute('data-ws', '');
    const unupgradedStreamWait = whenHydrated(unupgradedStreamed);
    abandonDeferredElement(unupgradedStreamed);
    await assert.rejects(unupgradedStreamWait, { name: 'InvalidStateError' });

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

  // Pending scheduled staticHosts (__th === 1) prevents metadata-only readiness before upgrade.
  (mockWindow.__webui as { templateHostExclusions?: Set<string> }).templateHostExclusions = new Set(['hyd-scheduled-static']);
  registerTemplateData({ 'hyd-scheduled-static': { v: 8, h: '', th: 1 } });
  delete (mockWindow.__webui as { templateHostExclusions?: Set<string> }).templateHostExclusions;
  const scheduledStatic = new MockElement() as unknown as Element;
  (scheduledStatic as unknown as MockElement).localName = 'hyd-scheduled-static';
  (mockWindow.__webui as { __th?: number }).__th = 1;
  try {
    let settledEarly = false;
    const schedWait = whenHydrated(scheduledStatic, () => {
      settledEarly = true;
      return 'after-static-define';
    });
    await Promise.resolve();
    assert.equal(settledEarly, false, 'must wait for scheduled staticHosts definition');
    class HydScheduledStatic extends HTMLElement {}
    customElements.define('hyd-scheduled-static', HydScheduledStatic);
    Object.setPrototypeOf(scheduledStatic, HydScheduledStatic.prototype);
    assert.equal(await schedWait, 'after-static-define');
  } finally {
    delete (mockWindow.__webui as { __th?: number }).__th;
  }

  // Interaction boundary failures: disposed loaders, nested active boundaries, retained failures,
  // reinstall clearing, and SSR-open lazy children under deferred owners.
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
  await assert.rejects(whenHydrated(outerChild), err => err === interactionErr);
  await assert.rejects(whenHydrated(registeredUnusedChild), err => err === interactionErr);
  class HydNestedChild extends HTMLElement {}
  customElements.define('hyd-nested-child', HydNestedChild);
  Object.setPrototypeOf(nestedChild, HydNestedChild.prototype);
  assert.equal(await nestedWait, 'nested-ok');
  disposeNested();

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

  // NoopTemplateHost disconnect cancels queued delivery and wrapped host handles shadowed hasAttribute.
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
  (noopEl as unknown as MockElement).isConnected = false;
  (mockWindow.__webui as { _hc?: (el: Element, ok: number) => void })._hc?.(noopEl, 4);
  (noopEl as unknown as MockElement).isConnected = true;
  assert.equal(await noopWait, undefined);
  assert.equal(noopRan, 0);

  registerTemplateData({ 'hyd-shadowed-noop': { v: 8, h: '', th: 1 } });
  const ShadowedNoopCtor = customElements.get('hyd-shadowed-noop')!;
  assert.ok(ShadowedNoopCtor, 'staticHosts defines NoopTemplateHost');
  const origQuery2 = mockDocument.querySelector;
  mockDocument.querySelector = () => ({}) as never;
  resetStreamingModeForTests();
  try {
    const shadowedHost = new ShadowedNoopCtor() as unknown as HTMLElement & {
      connectedCallback(): void;
      disconnectedCallback(): void;
    };
    (shadowedHost as unknown as MockElement).localName = 'hyd-shadowed-noop';
    (shadowedHost as unknown as MockElement).isConnected = false;
    const shadowedWait = whenHydrated(shadowedHost, () => 'shadowed-ok');
    (shadowedHost as unknown as MockElement).isConnected = true;
    const origApply = shadowedHost.connectedCallback.bind(shadowedHost);
    // Simulate a parent `:has-attribute` binding shadowing `hasAttribute` during connection.
    shadowedHost.connectedCallback = function () {
      (this as unknown as Record<string, unknown>).hasAttribute = 'shadowed';
      origApply();
    };
    (shadowedHost as unknown as MockElement).hasAttribute = MockElement.prototype.hasAttribute;
    origApply();
    (shadowedHost as unknown as Record<string, unknown>).hasAttribute = 'shadowed';
    assert.equal(await shadowedWait, 'shadowed-ok');
    assert.equal(await whenHydrated(shadowedHost, () => 'shadowed-again'), 'shadowed-again');
    assert.equal(typeof shadowedHost.disconnectedCallback, 'function', 'wrapped NoopTemplateHost installs disconnectedCallback');
  } finally {
    mockDocument.querySelector = origQuery2;
    resetStreamingModeForTests();
  }

  // Child inside an SSR-open <if lazy> body whose owner is a defined, deferred component under a
  // failed interaction boundary is not rejected (both existing and late waits resolve on activation).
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
  const lateLazyChildWait = whenHydrated(ssrLazyChild, () => 'late-ok');

  deferOwner.activate();
  await loadScripts(ssrLazyRegion);
  Object.setPrototypeOf(ssrLazyChild, customElements.get('hyd-ssr-lazy-child')!.prototype);
  (ssrLazyChild as unknown as InstanceType<typeof TemplateElement>).connectedCallback();
  assert.deepEqual(await Promise.all([existingLazyChildWait, lateLazyChildWait]), ['existing-ok', 'late-ok']);

  // Late whenHydrated() on a child inside a deferred owner's SSR-open lazy region STILL rejects
  // when an outer barrier ancestor's lazy module failed terminally.
  const outerTermErr = new SyntaxError('outer barrier module broken');
  const nestedLazyRegion = 'hyd-inner-y::lazy:@0';
  registerTemplateData({
    'hyd-outer-x': { v: 8, h: '', l: [0] },
    'hyd-inner-y': { v: 8, h: '', l: [0], lp: { [nestedLazyRegion]: '/packs/y.js' } },
    [nestedLazyRegion]: { v: 8, h: '', f: nestedLazyRegion, o: 'hyd-inner-y' },
    'hyd-child-z': { v: 8, h: '' },
  });
  addScripts({
    'root::lazy:@outer': ['hyd-outer-x'],
    [nestedLazyRegion]: ['hyd-child-z'],
  }, {
    'hyd-outer-x': () => Promise.reject(outerTermErr),
    'hyd-child-z': () => Promise.resolve(),
  });
  await assert.rejects(loadScripts('root::lazy:@outer')!, err => err === outerTermErr);
  class HydInnerY extends TemplateElement {
    protected override $shouldDeferSSRHydration(): boolean { return true; }
  }
  HydInnerY.define('hyd-inner-y');
  const outerX = new MockElement() as unknown as Element;
  (outerX as unknown as MockElement).localName = 'hyd-outer-x';
  const innerY = new HydInnerY();
  (innerY as unknown as MockElement).localName = 'hyd-inner-y';
  (innerY as unknown as MockElement).parentNode = outerX;
  (innerY as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  innerY.connectedCallback();
  const childZ = new MockElement() as unknown as Element;
  (childZ as unknown as MockElement).localName = 'hyd-child-z';
  (childZ as unknown as MockElement).parentNode = innerY;
  await assert.rejects(whenHydrated(childZ), err => err === outerTermErr);

  // Non-barrier undefined wrapper (e.g. CSS-only <page-section>) between an interaction root and a
  // child whose own lazy script is in flight does not cause a false rejection when interaction load fails.
  let resolveInFlight!: () => void;
  registerTemplateData({ 'hyd-inflight-child': { v: 8, h: '' } });
  addScripts({ 'owner::lazy:@inflight': ['hyd-inflight-child'] }, {
    'hyd-inflight-child': () => new Promise<void>(ok => {
      resolveInFlight = () => {
        class HydInFlightChild extends TemplateElement {}
        HydInFlightChild.define('hyd-inflight-child');
        ok();
      };
    }),
  });
  const inFlightLoad = loadScripts('owner::lazy:@inflight')!;
  const wrapInteractionRoot = new MockElement() as unknown as Element;
  (wrapInteractionRoot as unknown as MockElement).localName = 'div';
  const cssOnlyWrapper = new MockElement() as unknown as Element;
  (cssOnlyWrapper as unknown as MockElement).localName = 'page-section';
  (cssOnlyWrapper as unknown as MockElement).parentNode = wrapInteractionRoot;
  const inFlightChild = new MockElement() as unknown as Element;
  (inFlightChild as unknown as MockElement).localName = 'hyd-inflight-child';
  (inFlightChild as unknown as MockElement).parentNode = cssOnlyWrapper;
  installInteractionHydration({
    root: wrapInteractionRoot,
    load: () => Promise.reject(new Error('interaction root failed')),
    onError: () => {},
  });
  const inFlightWait = whenHydrated(inFlightChild, () => 'inflight-survived');
  await wakeInteractionHydration(wrapInteractionRoot).catch(() => {});
  resolveInFlight();
  await inFlightLoad;
  Object.setPrototypeOf(inFlightChild, customElements.get('hyd-inflight-child')!.prototype);
  (inFlightChild as unknown as InstanceType<typeof TemplateElement>).connectedCallback();
  assert.equal(await inFlightWait, 'inflight-survived');

  // Pre-mount wait on an already-defined dormant StaticTemplateHost with SSR children resolves on connect without activating.
  const { installTemplateElementRuntime } = await import('./static-host.js');
  registerTemplateData({ 'hyd-dormant-static-host': { v: 8, h: '<span></span>', l: [0], th: 1 } });
  installTemplateElementRuntime();
  const DormantCtor = customElements.get('hyd-dormant-static-host')!;
  assert.ok(DormantCtor, 'staticHosts defines StaticTemplateHost');
  const dormantStatic = new DormantCtor() as unknown as InstanceType<typeof TemplateElement>;
  (dormantStatic as unknown as MockElement).localName = 'hyd-dormant-static-host';
  (dormantStatic as unknown as MockElement).isConnected = false;
  (dormantStatic as unknown as MockElement).firstChild = { nodeType: 1 } as ChildNode;
  const dormantWait = whenHydrated(dormantStatic, () => 'dormant-ready');
  (dormantStatic as unknown as MockElement).isConnected = true;
  dormantStatic.connectedCallback();
  assert.equal(await dormantWait, 'dormant-ready');
  assert.equal((dormantStatic as unknown as { $deferredSSR?: boolean }).$deferredSSR, true, 'must stay dormant');

  // Calling whenHydrated() before $mountPhase reaches HYDRATION_NOTIFIED (e.g. during mount-time
  // attributeChangedCallback before stylesheet gating) must wait until hydration actually finishes.
  registerTemplateData({ 'hyd-mid-mount': { v: 8, h: '' } });
  class HydMidMount extends TemplateElement {}
  HydMidMount.define('hyd-mid-mount');
  const midMount = new HydMidMount();
  (midMount as unknown as MockElement).localName = 'hyd-mid-mount';
  (midMount as unknown as { $hydrated: boolean; $ready: boolean }).$hydrated = true;
  (midMount as unknown as { $hydrated: boolean; $ready: boolean }).$ready = true;
  let midMountSettled = false;
  const midMountWait = midMount.$whenHydrated(() => {
    midMountSettled = true;
    return 'after-notify';
  });
  await Promise.resolve();
  assert.equal(midMountSettled, false, 'must not settle while $mountPhase < 2');
  (midMount as unknown as { $hydrated: boolean; $ready: boolean }).$hydrated = false;
  (midMount as unknown as { $hydrated: boolean; $ready: boolean }).$ready = false;
  midMount.connectedCallback();
  assert.equal(await midMountWait, 'after-notify');

  // Barrier-blocking ancestor failure (e.g. missing template / pre-finishHydration mount error)
  // propagates to stranded barrier-deferred children (existing and late waits).
  registerTemplateData({
    'hyd-blocked-child': { v: 8, h: '', l: [0] },
  });
  class HydMissingParent extends TemplateElement {}
  class HydBlockedChild extends TemplateElement {}
  HydMissingParent.define('hyd-missing-parent');
  HydBlockedChild.define('hyd-blocked-child');
  const missingParent = new HydMissingParent();
  (missingParent as unknown as MockElement).localName = 'hyd-missing-parent';
  (missingParent as unknown as MockElement).isConnected = false;
  const blockedChild = new HydBlockedChild();
  (blockedChild as unknown as MockElement).localName = 'hyd-blocked-child';
  (blockedChild as unknown as MockElement).parentNode = missingParent;
  (blockedChild as unknown as MockElement).parentElement = missingParent;
  (blockedChild as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  blockedChild.connectedCallback();
  const blockedChildWait = blockedChild.$whenHydrated();
  const origWarn2 = console.warn;
  console.warn = () => {};
  try {
    (missingParent as unknown as MockElement).isConnected = true;
    missingParent.connectedCallback();
  } finally {
    console.warn = origWarn2;
  }
  await assert.rejects(blockedChildWait, { name: 'InvalidStateError' });
  await assert.rejects(blockedChild.$whenHydrated(), { name: 'InvalidStateError' });

  // Host-local callback error (hydratedCallback / initial @observable xxxChanged) rejects the
  // parent only — finishHydration still runs releaseDeferredDescendants(), so released children
  // hydrate and resolve (or remain pending under their own deferral policy) instead of rejecting.
  registerTemplateData({
    'hyd-cb-fail-parent': { v: 8, h: '' },
    'hyd-released-child': { v: 8, h: '', l: [0] },
    'hyd-self-deferred-child': { v: 8, h: '', l: [0] },
  });
  const parentCbBoom = new Error('parent hydratedCallback failed');
  class HydCbFailParent extends TemplateElement {
    protected override hydratedCallback(): void { throw parentCbBoom; }
  }
  class HydReleasedChild extends TemplateElement {
    hydratedCount = 0;
    protected override hydratedCallback(): void { this.hydratedCount++; }
  }
  class HydSelfDeferredChild extends TemplateElement {
    protected override $shouldDeferSSRHydration(): boolean { return true; }
    activate(): void { this.$activateDeferredSSR(); }
  }
  HydCbFailParent.define('hyd-cb-fail-parent');
  HydReleasedChild.define('hyd-released-child');
  HydSelfDeferredChild.define('hyd-self-deferred-child');
  const cbFailParent = new HydCbFailParent();
  (cbFailParent as unknown as MockElement).localName = 'hyd-cb-fail-parent';
  (cbFailParent as unknown as MockElement).isConnected = false;
  const releasedChild = new HydReleasedChild();
  (releasedChild as unknown as MockElement).localName = 'hyd-released-child';
  (releasedChild as unknown as MockElement).parentNode = cbFailParent;
  (releasedChild as unknown as MockElement).parentElement = cbFailParent;
  (releasedChild as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  releasedChild.connectedCallback();
  const selfDeferredChild = new HydSelfDeferredChild();
  (selfDeferredChild as unknown as MockElement).localName = 'hyd-self-deferred-child';
  (selfDeferredChild as unknown as MockElement).parentNode = cbFailParent;
  (selfDeferredChild as unknown as MockElement).parentElement = cbFailParent;
  (selfDeferredChild as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  selfDeferredChild.connectedCallback();

  const parentCbWait = cbFailParent.$whenHydrated();
  const releasedChildWait = releasedChild.$whenHydrated(() => releasedChild.hydratedCount);
  let selfDeferredSettled = false;
  const selfDeferredWait = selfDeferredChild.$whenHydrated(() => {
    selfDeferredSettled = true;
    return 'self-deferred-ok';
  });
  (cbFailParent as unknown as MockElement).isConnected = true;
  assert.throws(() => cbFailParent.connectedCallback(), err => err === parentCbBoom);
  await assert.rejects(parentCbWait, err => err === parentCbBoom);
  await assert.rejects(cbFailParent.$whenHydrated(), err => err === parentCbBoom);
  assert.equal(await releasedChildWait, 1);
  assert.equal(await releasedChild.$whenHydrated(() => 'late-released-ok'), 'late-released-ok');
  assert.equal(selfDeferredSettled, false, 'own-deferral child must not reject with parent callback error');
  const lateSelfDeferredWait = selfDeferredChild.$whenHydrated(() => 'late-self-deferred-ok');
  selfDeferredChild.activate();
  assert.equal(await selfDeferredWait, 'self-deferred-ok');
  assert.equal(await lateSelfDeferredWait, 'late-self-deferred-ok');

  // Same host-local isolation when an initial $reconcileAuthoredState() callback throws at $mountPhase=1.
  registerTemplateData({ 'hyd-reconcile-fail-parent': { v: 8, h: '' } });
  const reconcileBoom = new Error('initial observable callback failed');
  class HydReconcileFailParent extends TemplateElement {
    protected override $reconcileAuthoredState(): boolean {
      contract.invokeRenderCallback(this, () => { throw reconcileBoom; });
      return true;
    }
  }
  HydReconcileFailParent.define('hyd-reconcile-fail-parent');
  const recParent = new HydReconcileFailParent();
  (recParent as unknown as MockElement).localName = 'hyd-reconcile-fail-parent';
  (recParent as unknown as MockElement).isConnected = false;
  const recChild = new HydReleasedChild();
  (recChild as unknown as MockElement).localName = 'hyd-released-child';
  (recChild as unknown as MockElement).parentNode = recParent;
  (recChild as unknown as MockElement).parentElement = recParent;
  (recChild as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  recChild.connectedCallback();
  const recParentWait = recParent.$whenHydrated();
  const recChildWait = recChild.$whenHydrated(() => recChild.hydratedCount);
  (recParent as unknown as MockElement).isConnected = true;
  assert.throws(() => recParent.connectedCallback(), err => err === reconcileBoom);
  await assert.rejects(recParentWait, err => err === reconcileBoom);
  assert.equal(await recChildWait, 1);

  // Failed reconnect remount after $destroy() ($mountPhase === 2, $hydrated === false) leaves
  // the parent as an unreleased hydration barrier and must reject stranded deferred descendants.
  registerTemplateData({
    'hyd-remount-fail-parent': { v: 8, h: '', l: [0] },
    'hyd-remount-stranded-child': { v: 8, h: '', l: [0] },
  });
  const remountBoom = new Error('reconnect remount failed');
  class HydRemountFailParent extends TemplateElement {}
  class HydRemountStrandedChild extends TemplateElement {}
  HydRemountFailParent.define('hyd-remount-fail-parent');
  HydRemountStrandedChild.define('hyd-remount-stranded-child');
  const remountParent = new HydRemountFailParent();
  (remountParent as unknown as MockElement).localName = 'hyd-remount-fail-parent';
  (remountParent as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  remountParent.connectedCallback();
  await remountParent.$whenHydrated();

  (remountParent as unknown as MockElement).isConnected = false;
  remountParent.$destroy();
  (remountParent as unknown as { $hydrate: () => never }).$hydrate = () => { throw remountBoom; };

  const strandedEarly = new HydRemountStrandedChild();
  (strandedEarly as unknown as MockElement).localName = 'hyd-remount-stranded-child';
  (strandedEarly as unknown as MockElement).parentNode = remountParent;
  (strandedEarly as unknown as MockElement).parentElement = remountParent;
  (strandedEarly as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  strandedEarly.connectedCallback();
  const strandedEarlyWait = strandedEarly.$whenHydrated();

  (remountParent as unknown as MockElement).isConnected = true;
  assert.throws(() => remountParent.connectedCallback(), err => err === remountBoom);
  await assert.rejects(strandedEarlyWait, err => err === remountBoom);

  const strandedLate = new HydRemountStrandedChild();
  (strandedLate as unknown as MockElement).localName = 'hyd-remount-stranded-child';
  (strandedLate as unknown as MockElement).parentNode = remountParent;
  (strandedLate as unknown as MockElement).parentElement = remountParent;
  (strandedLate as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  strandedLate.connectedCallback();
  await assert.rejects(strandedLate.$whenHydrated(), err => err === remountBoom);

  // Owner-sidecar lazy script failure (`lazy:${ownerTag}`) rejects both existing (via lazyerror)
  // and late whenHydrated(child) waiters even when the owner is already defined.
  registerTemplateData({ 'hyd-sidecar-owner': { v: 8, h: '', lp: { 'hyd-sidecar-owner::lazy:@0': '/packs/s.js' } } });
  class HydSidecarOwner extends TemplateElement {}
  HydSidecarOwner.define('hyd-sidecar-owner');
  const sidecarOwner = new HydSidecarOwner();
  (sidecarOwner as unknown as MockElement).localName = 'hyd-sidecar-owner';
  sidecarOwner.connectedCallback();
  const sidecarChild = new MockElement() as unknown as Element;
  (sidecarChild as unknown as MockElement).localName = 'hyd-sidecar-child';
  (sidecarChild as unknown as MockElement).parentNode = sidecarOwner;
  const sidecarErr = new SyntaxError('sidecar chunk invalid');
  addScripts({ 'lazy:hyd-sidecar-owner': ['lazy:hyd-sidecar-owner'] }, {
    'lazy:hyd-sidecar-owner': () => Promise.reject(sidecarErr),
  });
  const sidecarExistingWait = whenHydrated(sidecarChild);
  await assert.rejects(loadScripts('hyd-sidecar-owner::lazy:@0')!, err => err === sidecarErr);
  const sidecarEvent = new Event('lazyerror');
  sidecarEvent.composedPath = () => [sidecarOwner];
  mockWindow.dispatchEvent(sidecarEvent);
  await assert.rejects(sidecarExistingWait, err => err === sidecarErr);
  await assert.rejects(whenHydrated(sidecarChild), err => err === sidecarErr);

  // Barrier-blocking ancestor failure propagates to dependent unupgraded descendants whose script
  // is registered under that ancestor's lazy region, without rejecting independently scripted
  // descendants or descendants behind a nested active interaction boundary.
  registerTemplateData({
    'hyd-fail-lazy-anc': { v: 8, h: '', l: [0], lp: { 'hyd-fail-lazy-anc::lazy:@0': '/packs/a.js' } },
  });
  addScripts({ 'hyd-fail-lazy-anc::lazy:@0': ['hyd-dep-unupgraded'] }, {
    'hyd-dep-unupgraded': () => new Promise(() => {}),
  });
  const ancMountBoom = new Error('ancestor lazy owner mount failed');
  class HydFailLazyAnc extends TemplateElement {}
  HydFailLazyAnc.define('hyd-fail-lazy-anc');
  const failLazyAnc = new HydFailLazyAnc();
  (failLazyAnc as unknown as MockElement).localName = 'hyd-fail-lazy-anc';
  (failLazyAnc as unknown as MockElement).isConnected = false;
  (failLazyAnc as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  (failLazyAnc as unknown as { $hydrate: () => never }).$hydrate = () => { throw ancMountBoom; };

  const depUnupgraded = new MockElement() as unknown as Element;
  (depUnupgraded as unknown as MockElement).localName = 'hyd-dep-unupgraded';
  (depUnupgraded as unknown as MockElement).parentNode = failLazyAnc;
  const indepUnupgraded = new MockElement() as unknown as Element;
  (indepUnupgraded as unknown as MockElement).localName = 'hyd-indep-unupgraded';
  (indepUnupgraded as unknown as MockElement).parentNode = failLazyAnc;
  const nestedBound = new MockElement() as unknown as Element;
  (nestedBound as unknown as MockElement).localName = 'div';
  (nestedBound as unknown as MockElement).parentNode = failLazyAnc;
  const behindBoundChild = new MockElement() as unknown as Element;
  (behindBoundChild as unknown as MockElement).localName = 'hyd-dep-unupgraded';
  (behindBoundChild as unknown as MockElement).parentNode = nestedBound;
  const disposeNestedBound = installInteractionHydration({
    root: nestedBound,
    load: () => new Promise(() => {}),
  });

  const depWait = whenHydrated(depUnupgraded);
  const indepWait = whenHydrated(indepUnupgraded, () => 'indep-ok');
  let behindRejected = false;
  const behindWait = whenHydrated(behindBoundChild).catch(() => { behindRejected = true; });
  (failLazyAnc as unknown as MockElement).isConnected = true;
  assert.throws(() => failLazyAnc.connectedCallback(), err => err === ancMountBoom);
  await assert.rejects(depWait, err => err === ancMountBoom);
  await assert.rejects(whenHydrated(depUnupgraded), err => err === ancMountBoom);
  await Promise.resolve();
  assert.equal(behindRejected, false, 'nested active interaction boundary isolates unupgraded descendant');
  class HydIndepUnupgraded extends HTMLElement {}
  customElements.define('hyd-indep-unupgraded', HydIndepUnupgraded);
  Object.setPrototypeOf(indepUnupgraded, HydIndepUnupgraded.prototype);
  assert.equal(await indepWait, 'indep-ok');
  disposeNestedBound();
  (behindBoundChild as unknown as MockElement).isConnected = false;
  await Promise.race([behindWait, Promise.resolve()]);

  // Post-mount disconnected NoopTemplateHost abandons whenHydrated(host, cb) immediately instead
  // of registering a pre-mount waiter that fires on a later reconnect.
  registerTemplateData({ 'hyd-postmount-noop': { v: 8, h: '', th: 1 } });
  const PostNoopCtor = customElements.get('hyd-postmount-noop')!;
  const postNoop = new PostNoopCtor() as unknown as HTMLElement & {
    connectedCallback(): void;
    disconnectedCallback(): void;
  };
  (postNoop as unknown as MockElement).localName = 'hyd-postmount-noop';
  (postNoop as unknown as MockElement).isConnected = true;
  postNoop.connectedCallback();
  (postNoop as unknown as MockElement).isConnected = false;
  postNoop.disconnectedCallback();
  let postNoopRan = 0;
  const postNoopRes = await whenHydrated(postNoop, () => { postNoopRan++; return 'stale'; });
  (postNoop as unknown as MockElement).isConnected = true;
  postNoop.connectedCallback();
  await Promise.resolve();
  assert.equal(postNoopRes, undefined);
  assert.equal(postNoopRan, 0);

  // Atomic connectedMoveCallback() releases a barrier-deferred child moved out of a deferred parent.
  registerTemplateData({
    'hyd-lazy-barrier': { v: 8, h: '', l: [0] },
    'hyd-moved-barrier-child': { v: 8, h: '', l: [0] },
  });
  class HydLazyBarrier extends TemplateElement {
    protected override $shouldDeferSSRHydration(): boolean { return true; }
  }
  class HydMovedBarrierChild extends TemplateElement {}
  HydLazyBarrier.define('hyd-lazy-barrier');
  HydMovedBarrierChild.define('hyd-moved-barrier-child');
  const lazyBarrier = new HydLazyBarrier();
  (lazyBarrier as unknown as MockElement).localName = 'hyd-lazy-barrier';
  (lazyBarrier as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  lazyBarrier.connectedCallback();
  const movedChild = new HydMovedBarrierChild();
  (movedChild as unknown as MockElement).localName = 'hyd-moved-barrier-child';
  (movedChild as unknown as MockElement).parentNode = lazyBarrier;
  (movedChild as unknown as MockElement).firstChild = { nodeType: 3 } as ChildNode;
  movedChild.connectedCallback();
  const movedChildWait = movedChild.$whenHydrated(() => 'moved-released');
  const hydratedParent = new MockElement() as unknown as Element;
  (movedChild as unknown as MockElement).parentNode = hydratedParent;
  movedChild.connectedMoveCallback();
  assert.equal(await movedChildWait, 'moved-released');

  // defineTemplateHosts ignores inherited prototype properties on registered template maps.
  const protoTemplates = Object.create({ 'invalid inherited': { v: 8, h: '', th: 1 } });
  protoTemplates['hyd-own-static'] = { v: 8, h: '', th: 1 };
  registerTemplateData(protoTemplates);
  assert.ok(customElements.get('hyd-own-static'));
  assert.equal(customElements.get('invalid inherited'), undefined);

  assert.ok(contract.renderWork !== undefined);
});
