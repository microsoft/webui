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

const { AotElement, WebUIElement, registerAotTemplates, startRuntime } = await import('./element.js');
const { _vw, queuePendingParentState, WEBUI_SET_STATE_KEY } = await import('./element/dom.js');
const { flush } = await import('./render-scheduler.js');
const { staticHosts } = await import('./static-hosts.js');
const { renderCompletion } = await import('./render-completion-entry.js');
const {
  ACTIVATION_ACTIVATED,
  ACTIVATION_STATIC_HOST_OPT_OUT,
  STREAMED_HOST_ATTR,
  STREAMING_BOUNDARY_ACTIVATE,
} = await import('./streaming-mode.js');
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
  setState(state: Record<string, unknown>): void;
  $whenRendered(): Promise<void>;
};

const activateHost = (el: TestStaticHost, state?: Record<string, unknown>, bypass?: Element): number =>
  (el as unknown as Record<symbol, (s?: Record<string, unknown>, b?: Element) => number>)[STREAMING_BOUNDARY_ACTIVATE](state, bypass);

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
    (el as unknown as MockElement).firstChild = { nodeType: 1 } as ChildNode;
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
