// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Isolated test process so `template-element.ts`'s cached `mismatchModule`
 * starts `undefined` and exercises the cold dynamic-import snapshot path.
 */

import { strict as assert } from 'node:assert';
import { test } from 'node:test';

Object.defineProperty(globalThis, 'HTMLElement', {
  value: class HTMLElement {
    tagName = '';
    localName = '';
    isConnected = false;
    childNodes: unknown[] = [];
    shadowRoot = null;
    ownerDocument = globalThis.document;
    get firstChild() { return this.childNodes[0] ?? null; }
    get lastChild() { return this.childNodes[this.childNodes.length - 1] ?? null; }
    hasAttribute() { return false; }
    getAttribute() { return null; }
    setAttribute() {}
    removeAttribute() {}
    getRootNode() { return globalThis.document; }
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'customElements', {
  value: { get: () => undefined, define: () => {} },
  configurable: true,
});

Object.defineProperty(globalThis, 'document', {
  value: {
    nodeType: 9,
    readyState: 'complete',
    getElementById: () => null,
    querySelector: () => null,
    createComment: (data: string) => ({ nodeType: 8, data, parentNode: null, nextSibling: null }),
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'window', {
  value: {
    __webui: { templates: {} },
    dispatchEvent: () => true,
  },
  configurable: true,
});

const { TemplateElement } = await import('./template-element.js');
const { REQUEST_UPDATE } = await import('./render-scheduler.js');
const { registerTemplateData } = await import('./template.js');
const { TEMPLATE_META_VERSION } = await import('./template-types.js');

test('cold mismatch snapshot separates numeric 0 plain-attr vs <if> condition and never invokes child getters', async () => {
  const tag = 'test-cold-snapshot-shared-zero';
  registerTemplateData({
    [tag]: {
      v: TEMPLATE_META_VERSION,
      h: '<div><x-child></x-child></div>',
      l: [2, 2, 0],
      // Binding 0: plain attr `data-count="{{count}}"` (kind 0)
      // Binding 1: complex `:prop` binding on child whose getter throws if invoked! (kind 1)
      a: [['data-count', 0, 0], ['payload', 1, 0]],
      ag: [[1, 0, 1], [2, 1, 1]],
      // Conditional on the SAME `count` path (0 is falsy -> absent in SSR DOM).
      c: [[[[0], [0]], 0, [1, 1]]],
      b: [{ h: '<span>Shown</span>', l: [2, 0] }],
      dp: { count: [0, 1, 2] },
      p: ['count'],
      tr: ['count'],
    },
  });

  let getterInvoked = 0;
  const child = {
    nodeType: 1,
    localName: 'x-child',
    firstChild: null,
    lastChild: null,
    nextSibling: null as unknown,
    parentNode: null as unknown,
    hasAttribute: () => false,
    getAttribute: () => null,
    setAttribute() {},
    removeAttribute() {},
  };
  Object.defineProperty(child, 'payload', {
    get() {
      getterInvoked++;
      throw new Error('snapshot must not invoke child property getters');
    },
    set() {},
    configurable: true,
  });

  const condStart = { nodeType: 8, data: 'wc', nextSibling: null as unknown, parentNode: null as unknown };
  const condEnd = { nodeType: 8, data: '/wc', nextSibling: null as unknown, parentNode: null as unknown };
  child.nextSibling = condStart;
  condStart.nextSibling = condEnd;

  const attrs = new Map<string, string>([['data-count', '0']]);
  const div = {
    nodeType: 1,
    localName: 'div',
    firstChild: child,
    lastChild: condEnd,
    childNodes: [child, condStart, condEnd],
    nextSibling: null,
    hasAttribute: (n: string) => attrs.has(n),
    getAttribute: (n: string) => attrs.get(n) ?? null,
    setAttribute: (n: string, v: string) => attrs.set(n, v),
    removeAttribute: (n: string) => attrs.delete(n),
    removeChild() {},
  };
  child.parentNode = div;
  condStart.parentNode = div;
  condEnd.parentNode = div;

  class ZeroSharedHost extends TemplateElement {
    count = 0;
    protected override $observableNames(): Set<string> {
      return new Set(['count']);
    }
  }

  const host = new ZeroSharedHost();
  const raw = host as unknown as {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
  };
  raw.localName = tag;
  raw.tagName = tag.toUpperCase();
  raw.isConnected = true;
  raw.childNodes.push(div);
  // Record pre-ready write on `count` to trigger the cold mismatch snapshot path.
  (host as unknown as Record<symbol, (p: string) => void>)[REQUEST_UPDATE]('count');

  const warnings: string[] = [];
  const origWarn = console.warn;
  console.warn = (msg?: unknown) => { warnings.push(String(msg)); };
  try {
    host.connectedCallback();
    await new Promise((r) => setTimeout(r, 30));
  } finally {
    console.warn = origWarn;
  }

  assert.equal(getterInvoked, 0, 'snapshotHydrationMismatch must never invoke child property getters');
  assert.deepEqual(warnings, [], 'count=0 shared by data-count and <if> must not emit a false mismatch');
});

test('condition snapshot short-circuits unreachable operands and contains throwing getters without aborting hydration', async () => {
  // Plan for `ready && profile.name`:
  // node 0 (offset 0): truthy(refs[1] = profile.name) -> true: -2, false: -1
  // node 1 (offset 5): truthy(refs[0] = ready)        -> true: 0,  false: -1
  const shortCircuitPlan = [0, 1, 0, -2, -1, 0, 0, 0, 0, -1];
  const tag = 'test-short-circuit-cond-snapshot';
  registerTemplateData({
    [tag]: {
      v: TEMPLATE_META_VERSION,
      h: '<div></div>',
      l: [2, 1],
      c: [[[shortCircuitPlan, [0, 1]], 0, [1, 0]]],
      b: [{ h: '<span>Shown</span>', l: [2, 0] }],
      dp: { ready: [0] },
      p: ['ready', ['profile', 'name']],
      tr: ['ready', 'profile'],
    },
  });

  let nameGetterCalls = 0;
  const condStart = { nodeType: 8, data: 'wc', nextSibling: null as unknown, parentNode: null as unknown };
  const condEnd = { nodeType: 8, data: '/wc', nextSibling: null as unknown, parentNode: null as unknown };
  condStart.nextSibling = condEnd;
  const div = {
    nodeType: 1,
    localName: 'div',
    firstChild: condStart,
    lastChild: condEnd,
    childNodes: [condStart, condEnd],
    nextSibling: null,
    hasAttribute: () => false,
    getAttribute: () => null,
    setAttribute() {},
    removeAttribute() {},
    removeChild() {},
  };
  condStart.parentNode = div;
  condEnd.parentNode = div;

  class ShortCircuitHost extends TemplateElement {
    ready = false;
    profile = Object.defineProperty({}, 'name', {
      get() {
        nameGetterCalls++;
        throw new Error('unreachable getter must not run when ready is false');
      },
      enumerable: true,
    });
    protected override $observableNames(): Set<string> {
      return new Set(['ready']);
    }
  }

  const host = new ShortCircuitHost();
  const raw = host as unknown as {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    $hydrated: boolean;
  };
  raw.localName = tag;
  raw.tagName = tag.toUpperCase();
  raw.isConnected = true;
  raw.childNodes.push(div);
  (host as unknown as Record<symbol, (p: string) => void>)[REQUEST_UPDATE]('ready');

  const warnings: string[] = [];
  const origWarn = console.warn;
  console.warn = (msg?: unknown) => { warnings.push(String(msg)); };
  try {
    host.connectedCallback();
    await new Promise((r) => setTimeout(r, 25));
  } finally {
    console.warn = origWarn;
  }

  assert.equal(raw.$hydrated, true, 'hydration must complete cleanly');
  assert.equal(nameGetterCalls, 0, 'condition snapshot must short-circuit and skip unreachable right-hand getter');
  assert.deepEqual(warnings, []);

  // Error containment: even when a reachable getter throws during diagnostic check, hydration still completes!
  const throwTag = 'test-throwing-mismatch-contained';
  registerTemplateData({
    [throwTag]: {
      v: TEMPLATE_META_VERSION,
      h: '<div></div>',
      l: [2, 0],
      a: [['data-x', 0, 0]],
      ag: [[1, 0, 1]],
      dp: { broken: [0] },
      p: ['broken'],
      tr: ['broken'],
    },
  });
  class ThrowingDiagnosticHost extends TemplateElement {
    get broken(): string { throw new Error('diagnostic boom'); }
    protected override $observableNames(): Set<string> {
      return new Set(['broken']);
    }
  }
  const throwHost = new ThrowingDiagnosticHost();
  const throwRaw = throwHost as unknown as {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    $hydrated: boolean;
  };
  throwRaw.localName = throwTag;
  throwRaw.tagName = throwTag.toUpperCase();
  throwRaw.isConnected = true;
  throwRaw.childNodes.push({
    nodeType: 1, localName: 'div', firstChild: null, lastChild: null, childNodes: [], nextSibling: null,
    hasAttribute: () => false, getAttribute: () => null, setAttribute() {}, removeAttribute() {},
  });
  (throwHost as unknown as Record<symbol, (p: string) => void>)[REQUEST_UPDATE]('broken');
  assert.doesNotThrow(() => throwHost.connectedCallback());
  assert.equal(throwRaw.$hydrated, true, 'diagnostic failure must never abort hydration');

  // Scoped snapshot: unrelated computed getters outside `dp[writtenKey]` must never be invoked.
  const scopedTag = 'test-scoped-mismatch-snapshot';
  registerTemplateData({
    [scopedTag]: {
      v: TEMPLATE_META_VERSION,
      h: '<div><span></span><em></em></div>',
      l: [2, 4, 1, 1],
      tx: [[[2, 0], [0]], [[3, 0], [1]]],
      dp: { count: [0], unrelated: [1] },
      p: ['count', 'unrelated'],
      tr: ['count', 'unrelated'],
    },
  });
  let unrelatedReads = 0;
  const countText = { nodeType: 3, data: '1', nextSibling: null };
  const unrelatedText = { nodeType: 3, data: 'init', nextSibling: null };
  const span = { nodeType: 1, localName: 'span', firstChild: countText, lastChild: countText, childNodes: [countText], nextSibling: null as unknown };
  const em = { nodeType: 1, localName: 'em', firstChild: unrelatedText, lastChild: unrelatedText, childNodes: [unrelatedText], nextSibling: null };
  span.nextSibling = em;
  const scopedDiv = {
    nodeType: 1, localName: 'div', firstChild: span, lastChild: em, childNodes: [span, em], nextSibling: null,
    hasAttribute: () => false, getAttribute: () => null, setAttribute() {}, removeAttribute() {},
  };
  class ScopedHost extends TemplateElement {
    count = 1;
    get unrelated(): string {
      unrelatedReads++;
      throw new Error('unrelated getter must not be read when only count changed');
    }
    protected override $observableNames(): Set<string> {
      return new Set(['count']);
    }
  }
  const scopedHost = new ScopedHost();
  const scopedRaw = scopedHost as unknown as {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    $hydrated: boolean;
  };
  scopedRaw.localName = scopedTag;
  scopedRaw.tagName = scopedTag.toUpperCase();
  scopedRaw.isConnected = true;
  scopedRaw.childNodes.push(scopedDiv);
  (scopedHost as unknown as Record<symbol, (p: string) => void>)[REQUEST_UPDATE]('count');
  scopedHost.connectedCallback();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(scopedRaw.$hydrated, true);
  assert.equal(unrelatedReads, 0, 'cold mismatch snapshot must only resolve bindings affected by recorded writes');

  // Unreachable `dp`-less child subtree must not be visited when `dp[writtenKey]` does not reach that conditional.
  const childTag = 'test-unreachable-dp-less-child';
  registerTemplateData({
    [childTag]: {
      v: TEMPLATE_META_VERSION,
      h: '<div><span></span></div>',
      l: [2, 2, 1],
      tx: [[[2, 0], [0]]],
      c: [[[[0], [1]], 0, [1, 1]]],
      b: [{ h: '<em></em>', l: [2, 1], tx: [[[1, 0], [2]]] }], // no `dp` on child block!
      dp: { count: [0], show: [1], childVal: [-1] },
      p: ['count', 'show', 'childVal'],
      tr: ['count', 'show', 'childVal'],
    },
  });
  let childGetterReads = 0;
  const cCountText = { nodeType: 3, data: '1', nextSibling: null };
  const cSpan = { nodeType: 1, localName: 'span', firstChild: cCountText, lastChild: cCountText, childNodes: [cCountText], nextSibling: null as unknown };
  const cEmText = { nodeType: 3, data: 'ok', nextSibling: null };
  const cEm = { nodeType: 1, localName: 'em', firstChild: cEmText, lastChild: cEmText, childNodes: [cEmText], nextSibling: null as unknown };
  const cStart = { nodeType: 8, data: 'wc', nextSibling: cEm as unknown, parentNode: null as unknown };
  const cEnd = { nodeType: 8, data: '/wc', nextSibling: null as unknown, parentNode: null as unknown };
  cSpan.nextSibling = cStart;
  cEm.nextSibling = cEnd;
  const cDiv = {
    nodeType: 1, localName: 'div', firstChild: cSpan, lastChild: cEnd, childNodes: [cSpan, cStart, cEm, cEnd], nextSibling: null,
    hasAttribute: () => false, getAttribute: () => null, setAttribute() {}, removeAttribute() {}, removeChild() {},
  };
  cStart.parentNode = cDiv;
  cEnd.parentNode = cDiv;
  class UnreachableChildHost extends TemplateElement {
    count = 1;
    show = true;
    get childVal(): string {
      childGetterReads++;
      throw new Error('unreachable child getter must not run when only count changed');
    }
    protected override $observableNames(): Set<string> {
      return new Set(['count', 'show']);
    }
  }
  const cHost = new UnreachableChildHost();
  const cRaw = cHost as unknown as {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    $hydrated: boolean;
  };
  cRaw.localName = childTag;
  cRaw.tagName = childTag.toUpperCase();
  cRaw.isConnected = true;
  cRaw.childNodes.push(cDiv);
  (cHost as unknown as Record<symbol, (p: string) => void>)[REQUEST_UPDATE]('count');
  (cHost as unknown as Record<symbol, (p: string) => void>)[REQUEST_UPDATE]('show');
  const openCondWarnings: string[] = [];
  const origWarn2 = console.warn;
  console.warn = (msg?: unknown) => { openCondWarnings.push(String(msg)); };
  try {
    cHost.connectedCallback();
    await new Promise((r) => setTimeout(r, 20));
  } finally {
    console.warn = origWarn2;
  }
  assert.equal(cRaw.$hydrated, true);
  assert.equal(childGetterReads, 0, 'unreachable dp-less child subtree must not be evaluated during mismatch snapshot');
  assert.deepEqual(openCondWarnings, [], 'matching open <if> with direct dp slot must not emit a false mismatch');
});
