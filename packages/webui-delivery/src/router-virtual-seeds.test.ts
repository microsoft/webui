// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Shim must be imported before any router or framework code.
import './browser-shim.js';

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import { WebUIElement, registerTemplateData } from '@microsoft/webui-framework';
import '@microsoft/webui-framework/virtual/fixed.js';
import { WebUIRouter } from './router.js';

interface TestNode {
  nodeType: number;
  data?: string;
  tagName?: string;
  parentNode: TestNode | null;
  nextSibling: TestNode | null;
  previousSibling: TestNode | null;
  firstChild: TestNode | null;
  lastChild: TestNode | null;
  childNodes: TestNode[];
  style?: Record<string, string>;
  clientHeight?: number;
  clientWidth?: number;
  scrollHeight?: number;
  scrollTop?: number;
  scrollLeft?: number;
  getAttribute?(name: string): string | null;
  setAttribute?(name: string, value: string): void;
  removeAttribute?(name: string): void;
  hasAttribute?(name: string): boolean;
  querySelectorAll?(sel: string): TestNode[];
  addEventListener?(): void;
  removeEventListener?(): void;
  contains?(node: TestNode | null): boolean;
  insertBefore?(node: TestNode, before: TestNode | null): TestNode;
  removeChild?(node: TestNode): TestNode;
  remove?(): void;
  getBoundingClientRect?(): { top: number; bottom: number; left: number; right: number; width: number; height: number };
}

function makeContainer(): TestNode {
  const attrs = new Map<string, string>();
  const container: TestNode = {
    nodeType: 1,
    tagName: 'DIV',
    parentNode: null,
    nextSibling: null,
    previousSibling: null,
    firstChild: null,
    lastChild: null,
    childNodes: [],
    style: {},
    clientHeight: 240,
    clientWidth: 400,
    scrollHeight: 4800,
    scrollTop: 0,
    scrollLeft: 0,
    getAttribute: (n) => attrs.get(n) ?? null,
    setAttribute: (n, v) => { attrs.set(n, v); },
    removeAttribute: (n) => { attrs.delete(n); },
    hasAttribute: (n) => attrs.has(n),
    querySelectorAll: (sel) => {
      if (sel === '[data-wv-seed]') {
        return container.childNodes.filter((c) => c.nodeType === 1 && c.hasAttribute?.('data-wv-seed'));
      }
      return container.childNodes.filter((c) => c.nodeType === 1);
    },
    addEventListener() {},
    removeEventListener() {},
    contains: (n) => Boolean(n && (n === container || container.childNodes.includes(n))),
    insertBefore(node, before) {
      if (node.parentNode) node.parentNode.removeChild?.(node);
      const idx = before ? container.childNodes.indexOf(before) : -1;
      if (idx >= 0) container.childNodes.splice(idx, 0, node);
      else container.childNodes.push(node);
      relink(container);
      return node;
    },
    removeChild(node) {
      const idx = container.childNodes.indexOf(node);
      if (idx >= 0) container.childNodes.splice(idx, 1);
      node.parentNode = null;
      node.previousSibling = null;
      node.nextSibling = null;
      relink(container);
      return node;
    },
    getBoundingClientRect: () => ({ top: 0, bottom: 240, left: 0, right: 400, width: 400, height: 240 }),
  };
  return container;
}

function relink(parent: TestNode): void {
  const list = parent.childNodes;
  parent.firstChild = list[0] ?? null;
  parent.lastChild = list[list.length - 1] ?? null;
  for (let i = 0; i < list.length; i++) {
    list[i].parentNode = parent;
    list[i].previousSibling = i > 0 ? list[i - 1] : null;
    list[i].nextSibling = i + 1 < list.length ? list[i + 1] : null;
  }
}

function makeComment(data: string): TestNode {
  return {
    nodeType: 8,
    data,
    parentNode: null,
    nextSibling: null,
    previousSibling: null,
    firstChild: null,
    lastChild: null,
    childNodes: [],
    remove() { this.parentNode?.removeChild?.(this); },
  };
}

function makeElement(tag: string, initialAttrs: Record<string, string> = {}): TestNode {
  const attrs = new Map<string, string>(Object.entries(initialAttrs));
  return {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    parentNode: null,
    nextSibling: null,
    previousSibling: null,
    firstChild: null,
    lastChild: null,
    childNodes: [],
    style: {},
    getAttribute: (n) => attrs.get(n) ?? null,
    setAttribute: (n, v) => { attrs.set(n, v); },
    removeAttribute: (n) => { attrs.delete(n); },
    hasAttribute: (n) => attrs.has(n),
    getBoundingClientRect: () => ({ top: 0, bottom: 40, left: 0, right: 400, width: 400, height: 40 }),
    remove() { this.parentNode?.removeChild?.(this); },
  };
}

describe('WebUIRouter initial virtualSeeds cleanup with deferred end-anchored host', () => {
  test('snapshots tail virtualSeed before router.start() deletes window.__webui.virtualSeeds and adopts SSR rows at tail indices', async () => {
    const tag = `x-deferred-chat-${Date.now()}`;
    const messages = Array.from({ length: 120 }, (_, i) => ({ id: `m-${i}`, text: `Msg ${i}` }));
    const tailSeed = { v: 1, id: 0, start: 80, count: 2, total: 120, topPx: 3200, bottomPx: 0 };

    const container = makeContainer();
    const startMarker = makeComment('wr');
    const startSpacer = makeElement('div', { 'data-wv-spacer': 'start', 'data-wv-seed': '0', 'aria-hidden': 'true' });
    const item0Marker = makeComment('wi');
    const row0 = makeElement('div', { 'data-row': '80' });
    const item1Marker = makeComment('wi');
    const row1 = makeElement('div', { 'data-row': '81' });
    const endSpacer = makeElement('div', { 'data-wv-spacer': 'end', 'aria-hidden': 'true' });
    const endMarker = makeComment('/wr');
    for (const node of [startMarker, startSpacer, item0Marker, row0, item1Marker, row1, endSpacer, endMarker]) {
      container.insertBefore!(node, null);
    }

    const hydratedScopes: Array<{ id?: string }> = [];
    const shadowRoot = {
      querySelectorAll: (sel: string) => container.querySelectorAll!(sel),
      activeElement: null,
    };
    const fakeDoc = {
      activeElement: null,
      documentElement: { clientHeight: 600, clientWidth: 800, scrollHeight: 4800, scrollWidth: 400 },
      defaultView: globalThis,
      createComment: (d: string) => makeComment(d),
      createElement: (t: string) => makeElement(t),
      querySelectorAll: () => [],
      addEventListener() {},
      removeEventListener() {},
    };
    const deferredHost = {
      isConnected: true,
      shadowRoot,
      ownerDocument: fakeDoc,
      chatMessages: messages,
      $shouldApplySSRBootstrapState: () => false,
      $applyInitialState() {},
      $applyPendingParentState() {},
      $read: (path: string) => (path === 'chatMessages' ? messages : undefined),
      $block: () => ({ v: 1, h: '<div></div>' }),
      $hydrate(_root: unknown, _meta: unknown, scope: { value?: { id?: string } }, start: TestNode) {
        hydratedScopes.push({ id: scope?.value?.id });
        const el = start.nextSibling;
        return {
          nodes: el ? [el] : [],
          texts: [],
          attrs: [],
          conditions: [],
          repeats: [],
          refs: [],
          scope,
          fragment: undefined,
          parent: undefined,
        };
      },
      $createBlockInstance(_idx: number, scope: Record<string, unknown>) {
        const el = makeElement('div');
        return {
          nodes: [el],
          texts: [],
          attrs: [],
          conditions: [],
          repeats: [],
          refs: [],
          scope,
          fragment: undefined,
          parent: undefined,
        };
      },
      $disposeInstance(inst: { nodes: TestNode[] }) {
        for (const n of inst.nodes) n.remove?.();
      },
    };

    const g = globalThis as Record<string, unknown>;
    const doc = g.document as Record<string, unknown>;
    const origGetById = doc.getElementById;
    const origQS = doc.querySelector;
    const origQSA = doc.querySelectorAll;
    const origAdd = doc.addEventListener;
    const origRemove = doc.removeEventListener;
    const origWin = (g.window as Record<string, unknown>).__webui;

    (g.window as Record<string, unknown>).__webui = undefined;
    doc.getElementById = (id: string) => {
      if (id !== 'webui-data') return null;
      return {
        textContent: JSON.stringify({
          inventory: '01',
          nonce: 'n',
          state: { chatMessages: messages },
          virtualSeeds: [tailSeed, { v: 1, id: 99, start: 0, count: 10, total: 10, topPx: 0, bottomPx: 0 }],
          chain: [{ component: tag, path: '/' }],
        }),
        remove() {},
      };
    };
    doc.querySelector = () => null;
    doc.querySelectorAll = () => [];
    doc.addEventListener = () => {};
    doc.removeEventListener = () => {};

    const proto = WebUIElement.prototype as unknown as {
      $primeSSRStateForDeferral(): void;
      $hydrate(root: unknown, meta: unknown, scope?: unknown, rs?: unknown, re?: unknown): unknown;
      $hydrateRepeats(instance: unknown, repeats: unknown, context: unknown): void;
    };

    try {
      let routerFinished!: () => void;
      const done = new Promise<void>((resolve) => { routerFinished = resolve; });

      const router = new WebUIRouter();
      router.start({
        loaders: {
          [tag]: async () => {
            // Simulates customElements.define(tag, ...) upgrading a below-the-fold
            // deferred host before WebUIRouter clears window.__webui.virtualSeeds.
            proto.$primeSSRStateForDeferral.call(deferredHost);
          },
        },
        diagnostics: () => routerFinished(),
      });

      await done;

      // Router cleared global bootstrap state and remaining unconsumed virtualSeeds.
      const runtime = (g.window as { __webui?: Record<string, unknown> }).__webui;
      assert.equal(runtime?.state, undefined, 'router must release window.__webui.state');
      assert.equal(runtime?.virtualSeeds, undefined, 'router must release window.__webui.virtualSeeds');

      // Later activation hydrates the deferred end-anchored host and adopts SSR rows at tail indices 80..81.
      const blockMeta = { v: 8, h: '<div></div>', l: [0] };
      const hostMeta = {
        v: 8,
        h: '<div></div>',
        l: [0],
        r: [[0, 'msg', 0, undefined, 1]],
        dp: { chatMessages: [0] },
        p: ['chatMessages', 'id'],
        vp: [{ r: 0, m: 0, rs: 40, ck: 0, an: 1, sr: 0, fl: 0 }],
      };
      registerTemplateData({ [tag]: hostMeta as never });
      const prevCreateElement = (g.document as Record<string, unknown>).createElement;
      const prevGcs = g.getComputedStyle;
      (g.document as Record<string, unknown>).createElement = (t: string) => makeElement(t);
      g.getComputedStyle = () => ({ overflowY: 'auto', overflowX: 'visible', scrollBehavior: 'auto', fontSize: '16px' });
      try {
        const runner = Object.assign(Object.create(WebUIElement.prototype), deferredHost, {
          $meta: hostMeta,
          $block: () => blockMeta,
          $finalize() {},
          $hydrate(root: unknown, meta: unknown, scope: Record<string, unknown>, start: TestNode, end: TestNode | null) {
            if (meta === blockMeta) return deferredHost.$hydrate(root, meta, scope, start);
            return proto.$hydrate.call(runner, root, meta, scope, start, end);
          },
        });

        proto.$hydrate.call(runner, container, hostMeta);

        assert.deepEqual(
          hydratedScopes.map((s) => s.id),
          ['m-80', 'm-81'],
          'deferred end-anchored host must adopt SSR rows at tail seed indices (80..81), not fallback index 0',
        );
      } finally {
        (g.document as Record<string, unknown>).createElement = prevCreateElement;
        g.getComputedStyle = prevGcs;
      }
      router.destroy();
    } finally {
      doc.getElementById = origGetById;
      doc.querySelector = origQS;
      doc.querySelectorAll = origQSA;
      doc.addEventListener = origAdd;
      doc.removeEventListener = origRemove;
      (g.window as Record<string, unknown>).__webui = origWin;
    }
  });
});
