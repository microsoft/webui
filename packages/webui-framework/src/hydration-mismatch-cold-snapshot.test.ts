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
