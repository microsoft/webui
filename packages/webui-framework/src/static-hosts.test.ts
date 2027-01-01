// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import fc from 'fast-check';

const savedHtml = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
const savedElement = Object.getOwnPropertyDescriptor(globalThis, 'Element');
const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
const savedDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');

const definitions = new Map<string, CustomElementConstructor>();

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
  nextSibling: ChildNode | null = null;
  private attrs = new Map<string, string>();
  ownerDocument = mockDocument;

  hasAttribute(name: string): boolean { return this.attrs.has(name); }
  getAttribute(name: string): string | null { return this.attrs.get(name) ?? null; }
  setAttribute(name: string, val: string): void { this.attrs.set(name, String(val)); }
  removeAttribute(name: string): void { this.attrs.delete(name); }
  matches(selector: string): boolean { return selector === ':defined'; }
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
  addEventListener: () => {},
  getElementById: () => null,
  querySelector: (sel: string) =>
    sel === 'meta[name="webui-streaming"][content="1"]' ? { nodeType: 1 } : null,
  createComment: (data: string) => ({ nodeType: 8, data, parentNode: null }),
  createTextNode: (data: string) => ({ nodeType: 3, data, parentNode: null }),
  createDocumentFragment: () => ({
    nodeType: 11,
    firstChild: null,
    childNodes: [],
    appendChild(node: unknown) { return node; },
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
      },
      upgrade(el: unknown) {
        const target = el as MockElement;
        const ctor = definitions.get(target.localName);
        if (ctor && !(target instanceof ctor)) {
          Object.setPrototypeOf(target, ctor.prototype);
        }
      },
    },
  },
});

const { WebUIElement, registerAotTemplates, startRuntime } = await import('./element.js');
const { _sa, _vw, queuePendingParentState, WEBUI_SET_STATE_KEY } = await import('./element/dom.js');
const { flush } = await import('./render-scheduler.js');
const { staticHosts } = await import('./static-hosts.js');
const { renderCompletion } = await import('./render-completion-entry.js');
const streamingMode = await import('./streaming-mode.js');
const {
  ACTIVATION_ACTIVATED,
  ACTIVATION_ANCESTOR_BARRIER,
  ACTIVATION_STATIC_HOST_OPT_OUT,
  registerStreamingRootResume,
  STREAMED_HOST_ATTR,
  STREAMING_BOUNDARY_ABANDON,
  STREAMING_BOUNDARY_ACTIVATE,
} = streamingMode;
const { activateRootsBetween, resetDeferredActivationForTests } = await import('./streaming-deferred.js');
const {
  __resetLazyHydrationContractForTests,
  LAZY_HYDRATION_ACTIVATE,
  registerLazyHydrationCoordinator,
} = await import('./lazy-hydration-contract.js');
const { observable } = await import('./decorators.js');

type TestStaticHost = HTMLElement & {
  $h?: boolean;
  $st?: number;
  $sr?: boolean;
  $ready?: boolean;
  $deferredSSR?: boolean;
  $ts?: Record<string, unknown>;
  $ds?: Record<string, unknown>;
  connectedCallback(): void;
  disconnectedCallback(): void;
  setState(state: Record<string, unknown>): void;
  $whenRendered(): Promise<void>;
};

const activateHost = (el: TestStaticHost, state?: Record<string, unknown>, bypass?: Element): number =>
  (el as unknown as Record<symbol, (s?: Record<string, unknown>, b?: Element) => number>)[STREAMING_BOUNDARY_ACTIVATE](state, bypass);

const abandonHost = (el: TestStaticHost): void =>
  (el as unknown as Record<symbol, () => void>)[STREAMING_BOUNDARY_ABANDON]();

const setHostProp = (el: TestStaticHost, key: string, value: unknown): boolean =>
  (el as unknown as Record<symbol, (k: string, v: unknown) => boolean>)[WEBUI_SET_STATE_KEY](key, value);

startRuntime({ staticHosts, renderCompletion });
await new Promise((resolve) => setTimeout(resolve, 0));
staticHosts();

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

interface UpdateRecord {
  key: unknown;
  ts: Record<string, unknown>;
}

function registerStaticSpec(
  tag: string,
  tr: readonly string[],
  updates: UpdateRecord[],
  extra?: Partial<import('./element/aot-types.js').AotComponentSpec>,
): void {
  const patch = (host: unknown, _view: unknown, _scope: unknown, key: unknown): void => {
    const ts = (host as { $ts?: Record<string, unknown> }).$ts;
    updates.push({ key, ts: ts ? { ...ts } : {} });
  };
  registerAotTemplates({
    [tag]: {
      th: 1,
      tr,
      dk: tr,
      r: {
        h: { h: '<div></div>' },
        m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, patch),
        y: (_h, root, s) => _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, patch),
        p: patch,
      },
      ...extra,
    },
  });
}

function createHost(tag: string, withSsrChild = true): TestStaticHost {
  const Ctor = definitions.get(tag);
  assert.ok(Ctor, `<${tag}> should be defined`);
  const el = new Ctor!() as unknown as TestStaticHost;
  (el as unknown as MockElement).localName = tag;
  (el as unknown as MockElement).tagName = tag.toUpperCase();
  if (withSsrChild) {
    const child = new MockElement();
    child.parentNode = el as unknown as Node;
    child.parentElement = el;
    (el as unknown as MockElement).firstChild = child as unknown as ChildNode;
  }
  return el;
}

test('streamed StaticAotHost with pendingParentState wakes cleanly on STREAMING_BOUNDARY_ACTIVATE and stays reactive', async () => {
  const updates: UpdateRecord[] = [];
  registerStaticSpec('test-woken-stream-list', ['items', 'currency'], updates, { ds: ['currency'] });

  // Simulate an element that existed before StaticAotHost upgraded it and
  // received pendingParentState from its already-hydrated parent.
  const el = createHost('test-woken-stream-list', true);
  el.setAttribute(STREAMED_HOST_ATTR, '');
  queuePendingParentState(el, 'items', ['Alpha', 'Beta'], false);

  // While data-ws is still uncommitted, connectedCallback defers until streaming boundary activation.
  el.connectedCallback();
  assert.equal(el.$h, false, 'streamed static host waits for boundary activation before waking');
  assert.equal(el.$deferredSSR, true);

  // Streaming coordinator invokes STREAMING_BOUNDARY_ACTIVATE while data-ws is still present.
  const outcome = activateHost(el, {
    items: ['StaleSSR'],
    currency: 'EUR',
  });
  assert.equal(outcome, ACTIVATION_ACTIVATED, 'woken host must report ACTIVATION_ACTIVATED');
  assert.equal(el.$h, true, 'host should wake on pendingParentState during activation');
  assert.equal(el.$deferredSSR, false, 'woken host must not stay deferred');
  assert.equal(el.$st, 0, 'woken host clears dormant flag');
  assert.equal(el.$ready, true);
  assert.deepEqual(el.$ts?.items, ['Alpha', 'Beta'], 'parent complex-prop state must not be overwritten by SSR boundary state');
  assert.equal(el.$ts?.currency, 'EUR', 'boundary root should be seeded');
  assert.equal(el.$ds?.currency, 'EUR', 'descendant state should be captured');

  // Coordinator removes data-ws after ACTIVATION_ACTIVATED.
  el.removeAttribute(STREAMED_HOST_ATTR);

  // Subsequent parent complex-prop updates and setState() must drive DOM updates.
  const countBefore = updates.length;
  assert.equal(setHostProp(el, 'items', ['Beta']), true);
  flush();
  assert.equal(updates.length, countBefore + 1, 'parent update must invoke rootView.up');
  assert.deepEqual(updates.at(-1)?.ts.items, ['Beta']);

  el.setState({ items: ['Gamma'] });
  assert.equal(updates.length, countBefore + 2, 'setState must invoke rootView.up');
  assert.deepEqual(updates.at(-1)?.ts.items, ['Gamma']);

  // $whenRendered() must resolve cleanly instead of rejecting as deferred.
  await el.$whenRendered();
});

test('already-hydrated StaticAotHost stays reactive if STREAMING_BOUNDARY_ACTIVATE runs with data-ws present', async () => {
  const updates: UpdateRecord[] = [];
  registerStaticSpec('test-already-hydrated-static', ['items'], updates);

  const el = createHost('test-already-hydrated-static', true);
  queuePendingParentState(el, 'items', ['One', 'Two'], false);
  el.connectedCallback();
  assert.equal(el.$h, true);
  assert.equal(el.$deferredSSR, false);
  assert.equal(el.$st, 0);

  // If STREAMING_BOUNDARY_ACTIVATE fires while data-ws is still present on an already-hydrated static host,
  // it must return ACTIVATION_ACTIVATED without re-enabling $deferredSSR.
  el.setAttribute(STREAMED_HOST_ATTR, '');
  const outcome = activateHost(el, { items: ['StaleSSR'] });
  assert.equal(outcome, ACTIVATION_ACTIVATED);
  assert.equal(el.$deferredSSR, false, 'STREAMING_BOUNDARY_ACTIVATE must not set $deferredSSR = true on an already-hydrated host');
  assert.deepEqual(el.$ts?.items, ['One', 'Two']);
  el.removeAttribute(STREAMED_HOST_ATTR);

  const before = updates.length;
  assert.equal(setHostProp(el, 'items', ['Two']), true);
  flush();
  assert.equal(updates.length, before + 1);
  assert.deepEqual(updates.at(-1)?.ts.items, ['Two']);
  await el.$whenRendered();
});

test('dormant streamed StaticAotHost opts out via ACTIVATION_STATIC_HOST_OPT_OUT and wakes on later setState or parent prop update', async () => {
  const updates: UpdateRecord[] = [];
  registerStaticSpec('test-dormant-stream-card', ['label', 'extra'], updates);

  // Non-boundary window.__webui.state must not block boundary state priming on a data-ws static host.
  mockWindow.__webui.state = { label: 'NonBoundaryStale' };
  try {
    const first = createHost('test-dormant-stream-card', true);
    first.setAttribute(STREAMED_HOST_ATTR, '');
    first.connectedCallback();
    assert.equal(first.$h, false, 'unchanged streamed static host stays dormant on connect');
    assert.equal(first.$deferredSSR, true);

    const outcome = activateHost(first, { label: 'StreamedInit', extra: 'Kept' });
    assert.equal(outcome, ACTIVATION_STATIC_HOST_OPT_OUT);
    assert.equal(first.$h, false, 'dormant opt-out must not eagerly hydrate');
    assert.equal(first.$st, 1);
    assert.equal(first.$ts?.label, 'StreamedInit', 'boundary state must seed dormant host');
    assert.equal(first.$ts?.extra, 'Kept');
    first.removeAttribute(STREAMED_HOST_ATTR);

    // Waking via setState() must hydrate, clear $deferredSSR, and preserve untouched boundary roots.
    first.setState({ label: 'UpdatedViaSetState' });
    assert.equal(first.$h, true);
    assert.equal(first.$deferredSSR, false);
    assert.equal(first.$st, 0);
    assert.equal(first.$ts?.label, 'UpdatedViaSetState');
    assert.equal(first.$ts?.extra, 'Kept');
    assert.ok(updates.length >= 1, 'waking via setState must run view update');
    await first.$whenRendered();

    // Second dormant instance waking via parent [WEBUI_SET_STATE_KEY].
    const second = createHost('test-dormant-stream-card', true);
    second.setAttribute(STREAMED_HOST_ATTR, '');
    second.connectedCallback();
    assert.equal(activateHost(second, { label: 'Init2', extra: 'Kept2' }), ACTIVATION_STATIC_HOST_OPT_OUT);
    second.removeAttribute(STREAMED_HOST_ATTR);
    const beforeSecond = updates.length;
    assert.equal(setHostProp(second, 'label', 'UpdatedViaParent'), true);
    flush();
    assert.equal(second.$h, true);
    assert.equal(second.$deferredSSR, false);
    assert.equal(second.$st, 0);
    assert.equal(second.$ts?.label, 'UpdatedViaParent');
    assert.equal(second.$ts?.extra, 'Kept2');
    assert.ok(updates.length > beforeSecond);
  } finally {
    delete mockWindow.__webui.state;
  }
});

test('already-defined streamed StaticAotHost connected before SSR children parse arms dormancy on opt-out and wakes on later setState', async () => {
  const updates: UpdateRecord[] = [];
  registerStaticSpec('test-late-chunk-static', ['label'], updates);

  // Opening-tag upgrade during HTML parsing: connectedCallback fires while firstChild === null.
  const el = createHost('test-late-chunk-static', false);
  el.setAttribute(STREAMED_HOST_ATTR, '');
  el.connectedCallback();
  assert.equal(el.$h, false);
  assert.equal(el.$deferredSSR, true);

  // Parser finishes SSR children, then boundary sentinel invokes STREAMING_BOUNDARY_ACTIVATE.
  (el as unknown as MockElement).firstChild = { nodeType: 1 } as ChildNode;
  const outcome = activateHost(el, { label: 'Chunk2Init' });
  assert.equal(outcome, ACTIVATION_STATIC_HOST_OPT_OUT);
  assert.equal(el.$h, false, 'must stay dormant until first live write');
  assert.equal(el.$st, 1, 'dormant opt-out must arm $st so subsequent writes wake the host');
  assert.equal(el.$sr, true);
  assert.equal(el.$ts?.label, 'Chunk2Init');
  el.removeAttribute(STREAMED_HOST_ATTR);

  // Subsequent setState() (or streaming boundary update()) must wake and render.
  el.setState({ label: 'Chunk2Patched' });
  assert.equal(el.$h, true);
  assert.equal(el.$deferredSSR, false);
  assert.equal(el.$st, 0);
  assert.equal(el.$ts?.label, 'Chunk2Patched');
  assert.ok(updates.length >= 1, 'waking chunk-2 static host must invoke rootView.up');
  await el.$whenRendered();
});

test('already-defined streamed StaticAotHost with pending parent writes wakes inside STREAMING_BOUNDARY_ACTIVATE', async () => {
  const updates: UpdateRecord[] = [];
  registerStaticSpec('test-late-pending-static', ['label', 'extra'], updates);

  const el = createHost('test-late-pending-static', false);
  el.setAttribute(STREAMED_HOST_ATTR, '');
  el.connectedCallback();

  // Parser attaches SSR child and parent queues state before boundary commits.
  (el as unknown as MockElement).firstChild = { nodeType: 1 } as ChildNode;
  queuePendingParentState(el, 'label', 'ParentWins', true);

  const outcome = activateHost(el, { label: 'StaleBoundary', extra: 'FromBoundary' });
  assert.equal(outcome, ACTIVATION_ACTIVATED, 'pending parent writes should wake host during boundary activation');
  assert.equal(el.$h, true);
  assert.equal(el.$deferredSSR, false);
  assert.equal(el.$st, 0);
  assert.equal(el.$ts?.label, 'ParentWins');
  assert.equal(el.$ts?.extra, 'FromBoundary');
  el.removeAttribute(STREAMED_HOST_ATTR);

  const before = updates.length;
  el.setState({ label: 'AfterWake' });
  assert.ok(updates.length > before);
  assert.equal(el.$ts?.label, 'AfterWake');
  await el.$whenRendered();
});

test('already-hydrated authored WebUIElement stays reactive if STREAMING_BOUNDARY_ACTIVATE runs with data-ws present', async () => {
  const updates: UpdateRecord[] = [];
  const patch = (host: unknown, _view: unknown, _scope: unknown, key: unknown): void => {
    updates.push({ key, ts: { count: (host as { count: number }).count } });
  };
  registerAotTemplates({
    'test-woken-authored': {
      dk: ['count'],
      r: {
        h: { h: '<span></span>' },
        m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, patch),
        y: (_h, root, s) => _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, patch),
        p: patch,
      },
    },
  });

  class AuthoredCounter extends WebUIElement {
    @observable count = 1;
  }
  AuthoredCounter.define('test-woken-authored');

  const el = createHost('test-woken-authored', true) as unknown as TestStaticHost & { count: number };
  el.connectedCallback();
  assert.equal(el.$h, true);
  assert.equal(el.$deferredSSR, false);
  el.count = 5;
  flush();

  el.setAttribute(STREAMED_HOST_ATTR, '');
  const outcome = activateHost(el, { count: 999 });
  assert.equal(outcome, ACTIVATION_ACTIVATED);
  assert.equal(el.$deferredSSR, false, 'already-hydrated authored element must not become deferred');
  assert.equal(el.count, 5, 'already-hydrated authored observable must not be clobbered');
  el.removeAttribute(STREAMED_HOST_ATTR);

  const before = updates.length;
  el.count = 6;
  flush();
  assert.equal(updates.length, before + 1);
  assert.equal(updates.at(-1)?.ts.count, 6);
  await el.$whenRendered();
});

test('reconnect before streaming checkpoint does not wake static host prematurely or skip untouched boundary roots', async () => {
  const updates: UpdateRecord[] = [];
  registerStaticSpec('test-reconnect-before-checkpoint', ['items', 'currency'], updates);

  const el = createHost('test-reconnect-before-checkpoint', true);
  el.setAttribute(STREAMED_HOST_ATTR, '');
  queuePendingParentState(el, 'items', ['ParentItem'], false);

  // Initial connect sets $deferredSSR = true while waiting for checkpoint.
  el.connectedCallback();
  assert.equal(el.$h, false);
  assert.equal(el.$deferredSSR, true);

  // Detach and reinsert BEFORE checkpoint arrives: must stay deferred, not wake early.
  (el as unknown as MockElement).isConnected = false;
  el.disconnectedCallback();
  (el as unknown as MockElement).isConnected = true;
  el.connectedCallback();
  assert.equal(el.$h, false, 'reconnect before checkpoint must not wake streamed static host');
  assert.equal(el.$deferredSSR, true);
  assert.equal(updates.length, 0);

  // Checkpoint arrives: seeds untouched boundary root and wakes with parent prop winning.
  const outcome = activateHost(el, { items: ['StaleSSR'], currency: 'JPY' });
  assert.equal(outcome, ACTIVATION_ACTIVATED);
  assert.equal(el.$h, true);
  assert.equal(el.$deferredSSR, false);
  assert.equal(el.$st, 0);
  assert.deepEqual(el.$ts?.items, ['ParentItem']);
  assert.equal(el.$ts?.currency, 'JPY', 'untouched boundary root must be seeded on checkpoint');
  el.removeAttribute(STREAMED_HOST_ATTR);

  const before = updates.length;
  el.setState({ currency: 'USD' });
  assert.equal(updates.length, before + 1);
  assert.equal(el.$ts?.currency, 'USD');
  await el.$whenRendered();
});

test('parent attribute removal before streamed static host upgrade overrides stale boundary state', async () => {
  const updates: UpdateRecord[] = [];
  const tag = 'test-attr-remove-before-upgrade';

  // Simulate an unupgraded SSR element with attribute="Old" removed by hydrated parent before staticHosts defines it.
  const raw = new MockElement();
  raw.localName = tag;
  raw.tagName = tag.toUpperCase();
  raw.firstChild = { nodeType: 1 } as ChildNode;
  raw.setAttribute(STREAMED_HOST_ATTR, '');
  raw.setAttribute('label', 'Old');
  (mockWindow.__webui as { staticHosts?: string[] }).staticHosts = [tag];
  try {
    _sa(raw as unknown as Node, 'label', null);
    assert.equal(raw.hasAttribute('label'), false);
    assert.equal(raw.getAttribute('label'), null);

    // Register spec and upgrade element (no attributeChangedCallback runs because attribute is already absent).
    registerStaticSpec(tag, ['label', 'note'], updates);
    const Ctor = definitions.get(tag)!;
    Object.setPrototypeOf(raw, Ctor.prototype);
    const el = raw as unknown as TestStaticHost;

    el.connectedCallback();
    assert.equal(el.$h, false);
    assert.equal(el.$deferredSSR, true);

    const outcome = activateHost(el, { label: 'StaleBoundary', note: 'Kept' });
    assert.equal(outcome, ACTIVATION_ACTIVATED);
    assert.equal(el.$h, true);
    assert.equal(el.$deferredSSR, false);
    assert.equal(el.$ts?.label, null, 'removed attribute must not be overwritten with stale boundary value');
    assert.equal(el.$ts?.note, 'Kept', 'untouched boundary root must still be seeded');
    assert.ok(updates.length >= 1);
    assert.equal(updates.at(-1)?.ts.label, null);
    el.removeAttribute(STREAMED_HOST_ATTR);
    await el.$whenRendered();
  } finally {
    delete (mockWindow.__webui as { staticHosts?: string[] }).staticHosts;
  }
});

test('streamed static host with pending writes respects non-bypassed unfinished ancestor barrier before waking', async () => {
  const order: string[] = [];
  const childUpdates: UpdateRecord[] = [];
  const patchOuter = (): void => { order.push('outer'); };
  registerAotTemplates({
    'test-outer-barrier': {
      dk: ['title'],
      r: {
        h: { h: '<div></div>' },
        m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, patchOuter),
        y: (_h, root, s) => { order.push('outer-hydrate'); return _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, patchOuter); },
        p: patchOuter,
      },
    },
    'test-inner-span': {
      dk: ['x'],
      r: {
        h: { h: '<div></div>' },
        m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, () => {}),
        y: (_h, root, s) => _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, () => {}),
        p: () => {},
      },
    },
  });
  class OuterBarrier extends WebUIElement { @observable title = 'Outer'; }
  OuterBarrier.define('test-outer-barrier');
  class InnerSpan extends WebUIElement { @observable x = 1; }
  InnerSpan.define('test-inner-span');

  registerStaticSpec('test-barrier-static-child', ['items', 'note'], childUpdates, {
    r: {
      h: { h: '<div></div>' },
      m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, () => {}),
      y: (_h, root, s) => {
        order.push('child-hydrate');
        return _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, (host, _v, _sc, key) => {
          const ts = (host as { $ts?: Record<string, unknown> }).$ts;
          childUpdates.push({ key, ts: ts ? { ...ts } : {} });
        });
      },
      p: () => {},
    },
  });

  const outer = createHost('test-outer-barrier', true);
  outer.setAttribute(STREAMED_HOST_ATTR, '');
  outer.connectedCallback();
  assert.equal(outer.$h, false);

  const inner = createHost('test-inner-span', true);
  (inner as unknown as MockElement).parentNode = outer as unknown as Node;
  (inner as unknown as MockElement).parentElement = outer;
  inner.setAttribute(STREAMED_HOST_ATTR, '');
  inner.connectedCallback();

  const child = createHost('test-barrier-static-child', true);
  (child as unknown as MockElement).parentNode = inner as unknown as Node;
  (child as unknown as MockElement).parentElement = inner;
  child.setAttribute(STREAMED_HOST_ATTR, '');
  queuePendingParentState(child, 'items', ['LiveParent'], true);
  child.connectedCallback();

  // bypassAncestor skips `inner`, but `outer` is still unfinished: child must return ACTIVATION_ANCESTOR_BARRIER!
  const outcome = activateHost(child, { items: ['SSR'], note: 'BoundaryNote' }, inner);
  assert.equal(outcome, ACTIVATION_ANCESTOR_BARRIER);
  assert.equal(child.$h, false, 'static host must not hydrate ahead of unfinished non-bypassed ancestor barrier');
  assert.deepEqual(order, []);

  // Simulate coordinator's retained barrier resume hook when `outer` finishes hydrating.
  const prevResume = streamingMode.resumeStreamingRoot;
  registerStreamingRootResume((el) => {
    if (el !== child) return false;
    const nextOutcome = activateHost(child, { items: ['SSR'], note: 'BoundaryNote' }, inner);
    assert.equal(nextOutcome, ACTIVATION_ACTIVATED);
    child.removeAttribute(STREAMED_HOST_ATTR);
    return true;
  });
  try {
    assert.equal(activateHost(outer, { title: 'OuterReady' }), ACTIVATION_ACTIVATED);
    outer.removeAttribute(STREAMED_HOST_ATTR);
    assert.deepEqual(order, ['outer-hydrate', 'child-hydrate'], 'outer barrier must hydrate before static child');
    assert.equal(child.$h, true);
    assert.equal(child.$deferredSSR, false);
    assert.deepEqual(child.$ts?.items, ['LiveParent']);
    assert.equal(child.$ts?.note, 'BoundaryNote');
    await child.$whenRendered();
  } finally {
    registerStreamingRootResume(prevResume);
  }
});

test('completed empty Light DOM static host arms dormancy and wakes through SSR hydration', async () => {
  const updates: UpdateRecord[] = [];
  let clientMounts = 0;
  let ssrHydrates = 0;
  const patch = (host: unknown, _view: unknown, _scope: unknown, key: unknown): void => {
    const ts = (host as { $ts?: Record<string, unknown> }).$ts;
    updates.push({ key, ts: ts ? { ...ts } : {} });
  };
  registerStaticSpec('test-empty-light-static', ['label'], updates, {
    r: {
      h: { h: '<span></span>' },
      m: (_h, s, p, c) => {
        clientMounts++;
        return _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, patch);
      },
      y: (_h, root, s) => {
        ssrHydrates++;
        return _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, patch);
      },
      p: patch,
    },
  });

  // Light DOM element whose SSR output was empty text -> firstChild === null.
  const el = createHost('test-empty-light-static', false);
  el.setAttribute(STREAMED_HOST_ATTR, '');
  el.connectedCallback();
  assert.equal(el.$h, false);
  assert.equal(el.$deferredSSR, true);

  const outcome = activateHost(el, { label: '' });
  assert.equal(outcome, ACTIVATION_STATIC_HOST_OPT_OUT);
  assert.equal(el.$h, false, 'empty completed Light DOM host must stay dormant');
  assert.equal(el.$st, 1, 'empty completed Light DOM host must arm $st = 1');
  assert.equal(el.$sr, true);
  assert.equal(clientMounts, 0);
  assert.equal(ssrHydrates, 0);
  el.removeAttribute(STREAMED_HOST_ATTR);

  // Subsequent setState must wake through SSR hydration (not client mounting) and remain reactive.
  el.setState({ label: 'NowVisible' });
  assert.equal(el.$h, true);
  assert.equal(el.$deferredSSR, false);
  assert.equal(el.$st, 0);
  assert.equal(ssrHydrates, 1, 'first wake must use SSR hydration');
  assert.equal(clientMounts, 0, 'first wake must not fall back to client mount');
  assert.equal(el.$ts?.label, 'NowVisible');
  assert.ok(updates.length >= 1);
  await el.$whenRendered();
});

test('detached streamed static host activated on late definition primes boundary state and wakes on reconnect', async () => {
  const updates: UpdateRecord[] = [];
  registerStaticSpec('test-detached-def-static', ['items', 'currency'], updates);

  // Retained root detached while awaiting definition: coordinator upgrades and activates while detached.
  const el = createHost('test-detached-def-static', true);
  (el as unknown as MockElement).isConnected = false;
  el.setAttribute(STREAMED_HOST_ATTR, '');
  queuePendingParentState(el, 'items', ['FromParent'], false);

  const outcome = activateHost(el, { items: ['StaleSSR'], currency: 'GBP' });
  assert.equal(outcome, ACTIVATION_STATIC_HOST_OPT_OUT, 'detached activation must not mount while disconnected');
  assert.equal(el.$h, false);
  assert.equal(el.$st, 1);
  assert.equal(el.$ts?.currency, 'GBP', 'boundary state must be primed even while detached');
  el.removeAttribute(STREAMED_HOST_ATTR);

  // Later reconnect wakes with both untouched boundary root and pending parent prop intact.
  (el as unknown as MockElement).isConnected = true;
  el.connectedCallback();
  assert.equal(el.$h, true);
  assert.equal(el.$deferredSSR, false);
  assert.equal(el.$st, 0);
  assert.deepEqual(el.$ts?.items, ['FromParent']);
  assert.equal(el.$ts?.currency, 'GBP', 'untouched boundary root must survive detached activation through reconnect');

  const before = updates.length;
  el.setState({ currency: 'CAD' });
  assert.equal(updates.length, before + 1);
  assert.equal(el.$ts?.currency, 'CAD');
  await el.$whenRendered();
});

test('lazy scripted parent -> Light-DOM StaticAotHost -> marked interactive child hydrates descendant on lazy release', async () => {
  const staticUpdates: UpdateRecord[] = [];
  const innerUpdates: UpdateRecord[] = [];
  const innerPatch = (host: unknown, _v: unknown, _sc: unknown, key: unknown): void => {
    innerUpdates.push({ key, ts: { count: (host as { count: number }).count } });
  };
  registerAotTemplates({
    'test-lazy-parent': {
      wp: 1,
      dk: ['title'],
      r: {
        h: { h: '<div></div>' },
        m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, () => {}),
        y: (_h, root, s) => _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, () => {}),
        p: () => {},
      },
    },
    'test-lazy-inner-control': {
      dk: ['count'],
      r: {
        h: { h: '<button></button>' },
        m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, innerPatch),
        y: (_h, root, s) => _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, innerPatch),
        p: innerPatch,
      },
    },
  });
  registerStaticSpec('test-lazy-mid-static', ['note'], staticUpdates);

  class LazyParent extends WebUIElement { @observable title = 'Lazy'; }
  LazyParent.define('test-lazy-parent');
  class InnerControl extends WebUIElement { @observable count = 0; }
  InnerControl.define('test-lazy-inner-control');

  let observedTarget: Element | undefined;
  let observedState: Record<string, unknown> | undefined;
  let streamedActivating: Element | undefined;
  registerLazyHydrationCoordinator({
    supportsLazyHydration: () => true,
    observe() {},
    observeStreamed(el, state) {
      observedTarget = el as unknown as Element;
      observedState = state;
    },
    disconnect() {},
    isStreamedActivation: (el) => (el as unknown as Element) === streamedActivating,
  });

  resetDeferredActivationForTests();
  try {
    const container = new MockElement();
    const startMarker = { nodeType: 8, data: 'wb:0', parentNode: container, nextSibling: null as unknown };
    const endMarker = { nodeType: 8, data: '/wb:0', parentNode: container, nextSibling: null as unknown };

    const parent = createHost('test-lazy-parent', false);
    const mid = createHost('test-lazy-mid-static', false);
    const inner = createHost('test-lazy-inner-control', true) as unknown as TestStaticHost & { count: number };

    (parent as unknown as MockElement).parentNode = container as unknown as Node;
    (parent as unknown as MockElement).parentElement = container as unknown as Element;
    (parent as unknown as MockElement).firstChild = mid as unknown as ChildNode;
    (parent as unknown as MockElement).nextSibling = endMarker as unknown as ChildNode;
    (mid as unknown as MockElement).parentNode = parent as unknown as Node;
    (mid as unknown as MockElement).parentElement = parent;
    (mid as unknown as MockElement).firstChild = inner as unknown as ChildNode;
    (inner as unknown as MockElement).parentNode = mid as unknown as Node;
    (inner as unknown as MockElement).parentElement = mid;
    startMarker.nextSibling = parent;
    container.firstChild = startMarker as unknown as ChildNode;

    parent.setAttribute(STREAMED_HOST_ATTR, '');
    mid.setAttribute(STREAMED_HOST_ATTR, '');
    inner.setAttribute(STREAMED_HOST_ATTR, '');
    parent.connectedCallback();
    mid.connectedCallback();
    inner.connectedCallback();

    activateRootsBetween(
      startMarker as unknown as Comment,
      endMarker as unknown as Comment,
      { title: 'StreamedParent', note: 'StreamedNote', count: 42 },
    );

    assert.equal(observedTarget, parent, 'lazy parent must defer hydration to lazy coordinator');
    assert.equal(parent.$h, false);
    assert.equal(parent.hasAttribute(STREAMED_HOST_ATTR), false);
    assert.equal(mid.$h, false, 'static host stays deferred behind lazy parent');
    assert.equal(mid.hasAttribute(STREAMED_HOST_ATTR), true);
    assert.equal(inner.$h, false, 'interactive descendant inside static host is skipped while deferred');
    assert.equal(inner.hasAttribute(STREAMED_HOST_ATTR), true);

    // Trigger lazy hydration of parent -> releaseBarriers(parent) -> resumeStreamingRoot(mid) -> walks subtree -> hydrates inner!
    streamedActivating = parent;
    (parent as unknown as Record<symbol, (s?: Record<string, unknown>) => void>)[LAZY_HYDRATION_ACTIVATE](observedState);
    streamedActivating = undefined;

    assert.equal(parent.$h, true);
    assert.equal(mid.$h, false, 'static host remains dormant after opt-out');
    assert.equal(mid.$st, 1);
    assert.equal(mid.$ts?.note, 'StreamedNote');
    assert.equal(mid.hasAttribute(STREAMED_HOST_ATTR), false);
    assert.equal(inner.$h, true, 'marked interactive descendant inside static host must hydrate after lazy parent releases');
    assert.equal(inner.$deferredSSR, false);
    assert.equal(inner.hasAttribute(STREAMED_HOST_ATTR), false);
    assert.equal(inner.count, 42, 'descendant must receive retained boundary state');

    const before = innerUpdates.length;
    inner.count = 43;
    flush();
    assert.equal(innerUpdates.length, before + 1);
    assert.equal(innerUpdates.at(-1)?.ts.count, 43);
    await inner.$whenRendered();
  } finally {
    resetDeferredActivationForTests();
    __resetLazyHydrationContractForTests();
  }
});

test('fast-check stateful lifecycle oracle: streamed StaticAotHost interleavings preserve boundary seeding, write precedence, and reactivity', () => {
  type Op =
    | { kind: 'connect' }
    | { kind: 'reconnect' }
    | { kind: 'pending_prop'; val: string }
    | { kind: 'set_prop'; key: 'a' | 'b'; val: string }
    | { kind: 'set_state'; key: 'a' | 'b'; val: string }
    | { kind: 'activate'; a: string; b: string; blocked: boolean }
    | { kind: 'release_barrier' }
    | { kind: 'abandon' };

  const arbOp: fc.Arbitrary<Op> = fc.oneof(
    fc.constant({ kind: 'connect' as const }),
    fc.constant({ kind: 'reconnect' as const }),
    fc.record({ kind: fc.constant('pending_prop' as const), val: fc.constantFrom('p1', 'p2') }),
    fc.record({ kind: fc.constant('set_prop' as const), key: fc.constantFrom('a' as const, 'b' as const), val: fc.constantFrom('w1', 'w2') }),
    fc.record({ kind: fc.constant('set_state' as const), key: fc.constantFrom('a' as const, 'b' as const), val: fc.constantFrom('s1', 's2') }),
    fc.record({
      kind: fc.constant('activate' as const),
      a: fc.constantFrom('ba1', 'ba2'),
      b: fc.constantFrom('bb1', 'bb2'),
      blocked: fc.boolean(),
    }),
    fc.constant({ kind: 'release_barrier' as const }),
    fc.constant({ kind: 'abandon' as const }),
  );

  const updates: UpdateRecord[] = [];
  let ssrHydrates = 0;
  let clientMounts = 0;
  const patch = (host: unknown, _v: unknown, _sc: unknown, key: unknown): void => {
    const ts = (host as { $ts?: Record<string, unknown> }).$ts;
    updates.push({ key, ts: ts ? { ...ts } : {} });
  };
  registerStaticSpec('test-fc-stream-static', ['a', 'b'], updates, {
    r: {
      h: { h: '<span></span>' },
      m: (_h, s, p, c) => { clientMounts++; return _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, patch); },
      y: (_h, root, s) => { ssrHydrates++; return _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, patch); },
      p: patch,
    },
  });
  registerAotTemplates({
    'test-fc-barrier': {
      dk: ['x'],
      r: {
        h: { h: '<div></div>' },
        m: (_h, s, p, c) => _vw(c ?? (new MockElement() as unknown as ParentNode & Node), s, p, 0, 0, 0, () => {}),
        y: (_h, root, s) => _vw(root as ParentNode & Node, s, undefined, 0, 0, 0, () => {}),
        p: () => {},
      },
    },
  });
  class FcBarrier extends WebUIElement { @observable x = 0; }
  FcBarrier.define('test-fc-barrier');

  fc.assert(
    fc.property(fc.boolean(), fc.array(arbOp, { minLength: 1, maxLength: 18 }), (emptyLight, ops) => {
      updates.length = 0;
      ssrHydrates = 0;
      clientMounts = 0;

      const barrier = createHost('test-fc-barrier', true);
      barrier.setAttribute(STREAMED_HOST_ATTR, '');
      barrier.connectedCallback();

      const el = createHost('test-fc-stream-static', !emptyLight);
      el.setAttribute(STREAMED_HOST_ATTR, '');

      let connected = false;
      let activated = false;
      let abandoned = false;
      let barrierAttached = false;
      let stashedBoot: Record<string, unknown> | undefined;
      let expectedA: string | undefined;
      let expectedB: string | undefined;
      let liveA = false;
      let liveB = false;

      const prevResume = streamingMode.resumeStreamingRoot;
      registerStreamingRootResume((target) => {
        if (target !== el || !stashedBoot || abandoned) return false;
        const boot = stashedBoot;
        const out = activateHost(el, boot);
        if (out === ACTIVATION_ANCESTOR_BARRIER) return true;
        stashedBoot = undefined;
        activated = true;
        if (!liveA && expectedA === undefined) expectedA = boot.a as string;
        if (!liveB && expectedB === undefined) expectedB = boot.b as string;
        el.removeAttribute(STREAMED_HOST_ATTR);
        return true;
      });

      try {
        for (const op of ops) {
          if (op.kind === 'connect') {
            if (!connected) {
              connected = true;
              (el as unknown as MockElement).isConnected = true;
              el.connectedCallback();
            }
            if (!activated && !abandoned) assert.equal(el.$h, false, 'connect before checkpoint must never wake');
          } else if (op.kind === 'reconnect') {
            if (connected) {
              (el as unknown as MockElement).isConnected = false;
              el.disconnectedCallback();
              (el as unknown as MockElement).isConnected = true;
              el.connectedCallback();
              if (!activated && !abandoned) assert.equal(el.$h, false, 'reconnect before checkpoint must never wake');
            }
          } else if (op.kind === 'pending_prop') {
            if (!activated && !abandoned && !el.$h) {
              queuePendingParentState(el, 'a', op.val, false);
              if (!liveA) expectedA = op.val;
            }
          } else if (op.kind === 'set_prop') {
            if (connected && !abandoned) {
              const before = updates.length;
              assert.equal(setHostProp(el, op.key, op.val), true);
              flush();
              if (op.key === 'a') { expectedA = op.val; liveA = true; }
              else { expectedB = op.val; liveB = true; }
              if (activated) {
                assert.equal(el.$h, true, 'activated host must wake on set_prop');
                assert.equal(el.$deferredSSR, false);
                assert.equal(el.$st, 0);
                assert.ok(updates.length >= before);
                assert.equal(el.$ts?.[op.key], op.val);
              }
            }
          } else if (op.kind === 'set_state') {
            if (connected && !abandoned) {
              el.setState({ [op.key]: op.val });
              if (op.key === 'a') { expectedA = op.val; liveA = true; }
              else { expectedB = op.val; liveB = true; }
              if (activated) {
                assert.equal(el.$h, true, 'activated host must wake on setState');
                assert.equal(el.$deferredSSR, false);
                assert.equal(el.$st, 0);
                assert.equal(el.$ts?.[op.key], op.val);
              }
            }
          } else if (op.kind === 'activate') {
            if (connected && !activated && !abandoned && !stashedBoot) {
              if (op.blocked && !barrier.$h) {
                (el as unknown as MockElement).parentNode = barrier as unknown as Node;
                (el as unknown as MockElement).parentElement = barrier;
                barrierAttached = true;
              }
              const boot = { a: op.a, b: op.b };
              const out = activateHost(el, boot);
              if (barrierAttached && !barrier.$h) {
                assert.equal(out, ACTIVATION_ANCESTOR_BARRIER);
                assert.equal(el.$h, false);
                stashedBoot = boot;
              } else {
                activated = true;
                if (!liveA && expectedA === undefined) expectedA = op.a;
                if (!liveB && expectedB === undefined) expectedB = op.b;
                el.removeAttribute(STREAMED_HOST_ATTR);
                assert.ok(out === ACTIVATION_ACTIVATED || out === ACTIVATION_STATIC_HOST_OPT_OUT);
                if (out === ACTIVATION_ACTIVATED) {
                  assert.equal(el.$h, true);
                  assert.equal(el.$deferredSSR, false);
                  assert.equal(el.$st, 0);
                } else {
                  assert.equal(el.$h, false);
                  assert.equal(el.$st, 1);
                }
                assert.equal(el.$ts?.a, expectedA, 'key a must preserve live precedence or seed boundary state');
                assert.equal(el.$ts?.b, expectedB, 'key b must preserve live precedence or seed boundary state');
              }
            }
          } else if (op.kind === 'release_barrier') {
            if (barrierAttached && !barrier.$h) {
              activateHost(barrier, { x: 1 });
              barrier.removeAttribute(STREAMED_HOST_ATTR);
              if (activated) {
                assert.equal(el.$ts?.a, expectedA);
                assert.equal(el.$ts?.b, expectedB);
              }
            }
          } else if (op.kind === 'abandon') {
            if (!activated && !abandoned) {
              abandoned = true;
              stashedBoot = undefined;
              abandonHost(el);
              el.removeAttribute(STREAMED_HOST_ATTR);
              assert.equal(el.$deferredSSR, false, 'abandon must clear $deferredSSR');
            }
          }
        }
        if (!abandoned) {
          assert.equal(clientMounts, 0, 'streamed static host must never fall back to client mount');
        }
      } finally {
        registerStreamingRootResume(prevResume);
      }
    }),
    { numRuns: 200, seed: 0x57a7_1c01 },
  );
});
