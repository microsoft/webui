// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

interface RecordedListener {
  type: string;
  listener: EventListenerObject;
  capture: boolean;
  passive: boolean;
}

class MockTarget {
  readonly listeners: RecordedListener[] = [];
  addCalls = 0;
  removeCalls = 0;

  addEventListener(
    type: string,
    listener: EventListenerObject,
    options?: boolean | AddEventListenerOptions,
  ): void {
    this.addCalls++;
    const capture = typeof options === 'boolean' ? options : !!options?.capture;
    const passive = typeof options === 'object' && !!options?.passive;
    if (this.listeners.some((l) => l.type === type && l.listener === listener && l.capture === capture)) {
      return;
    }
    this.listeners.push({ type, listener, capture, passive });
  }

  removeEventListener(
    type: string,
    listener: EventListenerObject,
    options?: boolean | EventListenerOptions,
  ): void {
    this.removeCalls++;
    const capture = typeof options === 'boolean' ? options : !!options?.capture;
    const idx = this.listeners.findIndex(
      (l) => l.type === type && l.listener === listener && l.capture === capture,
    );
    if (idx >= 0) this.listeners.splice(idx, 1);
  }

  dispatch(type: string, detail?: unknown): void {
    const ev = { type, detail } as unknown as Event;
    for (const entry of [...this.listeners]) {
      if (entry.type === type) entry.listener.handleEvent(ev);
    }
  }
}

class MockDoc extends MockTarget {
  defaultView: MockTarget | null;
  readyState = 'complete';
  constructor(win: MockTarget | null) {
    super();
    this.defaultView = win;
  }
  querySelector(): null {
    return null;
  }
}

const defaultWin = new MockTarget();
const defaultDoc = new MockDoc(defaultWin);

Object.defineProperty(globalThis, 'HTMLElement', {
  value: class HTMLElement extends MockTarget {
    tagName = '';
    localName = 'test-global';
    nodeType = 1;
    isConnected = false;
    ownerDocument: MockDoc | null = defaultDoc;
    childNodes: unknown[] = [];
    shadowRoot = null;
    hasAttribute(): boolean { return false; }
    getAttribute(): string | null { return null; }
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'document', {
  value: defaultDoc,
  configurable: true,
});

Object.defineProperty(globalThis, 'window', {
  value: Object.assign(defaultWin, { __webui: {}, dispatchEvent: () => true }),
  configurable: true,
});

const { _evs, _vw, _wr } = await import('./element/dom.js');
const { _cond, _db, _hc, _hrg, afterHydrateRoot, disposeView } = await import('./element/diff.js');
const { AotElement } = await import('./element.js');
type AotView = import('./element/aot-types.js').AotView;

const noopPatch = (): void => {};

class GlobalHost extends AotElement {
  events: string[] = [];
  onResize(e: Event): void { this.events.push(`win:${e.type}`); }
  onKey(e: Event): void { this.events.push(`doc:${e.type}`); }
  onClick(): void { this.events.push('local:click'); }
}

function setConnected(host: GlobalHost, value: boolean): void {
  (host as unknown as { isConnected: boolean }).isConnected = value;
}

function setOwnerDoc(host: GlobalHost, doc: MockDoc | null): void {
  (host as unknown as { ownerDocument: MockDoc | null }).ownerDocument = doc;
}

function setRoot(host: GlobalHost, root: AotView | null): void {
  (host as unknown as { $r: AotView | null; $h: boolean }).$r = root;
  (host as unknown as { $h: boolean }).$h = root !== null;
}

function attachView(host: GlobalHost, spec: readonly unknown[], parent?: AotView): AotView {
  const view = _vw(null, void 0, parent, 0, 1, 0, noopPatch);
  _evs(host, view, void 0, host, null, spec);
  return view;
}

describe('AOT global event listeners (@window:* & @document:*)', () => {
  test('local listeners carry zero extra fields and leave $g undefined across a 10,000-listener list', () => {
    const host = new GlobalHost();
    setConnected(host, true);
    const root = attachView(host, [-1, 'click', 'onClick', 0, 0]);
    setRoot(host, root);

    // Local AotListener must keep the exact 8-property shape with zero global-listener fields.
    const localListener = root.ls as unknown as Record<string, unknown>;
    assert.deepEqual(Object.keys(localListener).sort(), ['c', 'd', 'e', 'handleEvent', 'm', 'o', 's', 't']);
    assert.equal('g' in localListener, false);
    assert.equal('gf' in localListener, false);
    assert.equal('gt' in localListener, false);
    assert.equal(host.$g, undefined);
    (host as unknown as MockTarget).dispatch('click');
    assert.deepEqual(host.events, ['local:click']);

    // Stress 10,000 local listeners to confirm zero global-hook overhead or extra fields.
    const views: AotView[] = new Array(10_000);
    for (let i = 0; i < 10_000; i++) {
      views[i] = attachView(host, [-1, 'click', 'onClick', 0, 0]);
    }
    assert.equal(host.$g, undefined);
    assert.equal(Object.keys(views[9_999].ls as object).length, 8);
    for (let i = 0; i < 10_000; i++) disposeView(host, views[i], false);

    setConnected(host, false);
    host.disconnectedCallback();
    assert.equal(host.$g, undefined);
    disposeView(host, root, false);
  });

  test('encodes -2 (ownerDocument) and -3 (defaultView) with capture/passive, sync disconnect, and duplicate-free same-turn reconnect', () => {
    const winA = new MockTarget();
    const docA = new MockDoc(winA);
    const host = new GlobalHost();
    setOwnerDoc(host, docA);
    setConnected(host, true);

    const root = attachView(host, [-3, 'resize', 'onResize', 1, 2]);
    const cond = attachView(host, [-2, 'keydown', 'onKey', 1, 3], root);
    root.cd[0] = cond;
    setRoot(host, root);

    assert.equal(winA.listeners.length, 1);
    assert.equal(winA.listeners[0].passive, true);
    assert.equal(winA.listeners[0].capture, false);
    assert.equal(docA.listeners.length, 1);
    assert.equal(docA.listeners[0].capture, true);
    assert.equal(docA.listeners[0].passive, true);

    winA.dispatch('resize');
    docA.dispatch('keydown');
    assert.deepEqual(host.events, ['win:resize', 'doc:keydown']);

    // Synchronous disconnect MUST detach immediately BEFORE drainDestroy microtask runs.
    setConnected(host, false);
    host.disconnectedCallback();
    assert.equal(winA.listeners.length, 0);
    assert.equal(docA.listeners.length, 0);
    winA.dispatch('resize');
    docA.dispatch('keydown');
    assert.deepEqual(host.events, ['win:resize', 'doc:keydown']);

    // Same-turn reconnect re-attaches both root & active <if> listeners with exact options & 0 duplicates.
    setConnected(host, true);
    host.connectedCallback();
    assert.equal(winA.listeners.length, 1);
    assert.equal(winA.listeners[0].passive, true);
    assert.equal(docA.listeners.length, 1);
    assert.equal(docA.listeners[0].capture, true);
    assert.equal(docA.listeners[0].passive, true);

    winA.dispatch('resize');
    docA.dispatch('keydown');
    assert.deepEqual(host.events, ['win:resize', 'doc:keydown', 'win:resize', 'doc:keydown']);

    // Closing the <if> block removes only the conditional listener.
    disposeView(host, cond, false);
    root.cd[0] = undefined;
    assert.equal(docA.listeners.length, 0);
    assert.equal(winA.listeners.length, 1);

    // Same-turn disconnect + reconnect does NOT resurrect the closed <if> listener.
    setConnected(host, false);
    host.disconnectedCallback();
    setConnected(host, true);
    host.connectedCallback();
    assert.equal(docA.listeners.length, 0);
    assert.equal(winA.listeners.length, 1);

    host.$destroy();
    assert.equal(winA.listeners.length, 0);
  });

  test('preserves listeners on same-document connected move with zero churn and migrates on cross-document adoptNode', () => {
    const winA = new MockTarget();
    const docA = new MockDoc(winA);
    const winB = new MockTarget();
    const docB = new MockDoc(winB);

    const host = new GlobalHost();
    setOwnerDoc(host, docA);
    setConnected(host, true);

    const root = attachView(host, [
      -3, 'resize', 'onResize', 1, 2,
      -2, 'keydown', 'onKey', 1, 1,
    ]);
    setRoot(host, root);

    const addsBefore = winA.addCalls + docA.addCalls;
    const removesBefore = winA.removeCalls + docA.removeCalls;

    // Connected same-document move (`isConnected === true` during disconnectedCallback).
    host.disconnectedCallback();
    host.connectedCallback();
    assert.equal(winA.addCalls + docA.addCalls, addsBefore);
    assert.equal(winA.removeCalls + docA.removeCalls, removesBefore);

    // Connected cross-document adoption (`docB.body.appendChild(host)`).
    setOwnerDoc(host, docB);
    host.disconnectedCallback();
    host.connectedCallback();
    assert.equal(winA.listeners.length, 0);
    assert.equal(docA.listeners.length, 0);
    assert.equal(winB.listeners.length, 1);
    assert.equal(winB.listeners[0].passive, true);
    assert.equal(docB.listeners.length, 1);
    assert.equal(docB.listeners[0].capture, true);

    winB.dispatch('resize');
    docB.dispatch('keydown');
    assert.deepEqual(host.events, ['win:resize', 'doc:keydown']);

    host.$destroy();
    assert.equal(winB.listeners.length, 0);
    assert.equal(docB.listeners.length, 0);
  });

  test('handles null defaultView (inert document) safely without throwing and attaches once moved to a live document', () => {
    const inertDoc = new MockDoc(null);
    const liveWin = new MockTarget();
    const liveDoc = new MockDoc(liveWin);

    const host = new GlobalHost();
    setOwnerDoc(host, inertDoc);
    setConnected(host, true);

    const root = attachView(host, [
      -3, 'resize', 'onResize', 1, 0,
      -2, 'keydown', 'onKey', 1, 0,
    ]);
    setRoot(host, root);

    assert.equal(inertDoc.listeners.length, 1);
    inertDoc.dispatch('keydown');
    assert.deepEqual(host.events, ['doc:keydown']);

    // Adopt into live document with a defaultView -> window listener attaches cleanly.
    setOwnerDoc(host, liveDoc);
    host.disconnectedCallback();
    host.connectedCallback();
    assert.equal(inertDoc.listeners.length, 0);
    assert.equal(liveDoc.listeners.length, 1);
    assert.equal(liveWin.listeners.length, 1);
    liveWin.dispatch('resize');
    assert.deepEqual(host.events, ['doc:keydown', 'win:resize']);

    // Move back into inert document -> old window listener detaches cleanly without throwing.
    setOwnerDoc(host, inertDoc);
    host.disconnectedCallback();
    host.connectedCallback();
    assert.equal(liveWin.listeners.length, 0);
    assert.equal(liveDoc.listeners.length, 0);
    assert.equal(inertDoc.listeners.length, 1);

    host.$destroy();
    assert.equal(inertDoc.listeners.length, 0);
  });

  test('_by runs prime after _hcs so empty global-event <if> inside async <if lazy> attaches when drainingHydrate is false', () => {
    const win = new MockTarget();
    const doc = new MockDoc(win);
    const host = new GlobalHost();
    setOwnerDoc(host, doc);
    setConnected(host, true);

    // Minimal linked DOM tree representing `<!--wc--><!--wc--><!--/wc--><!--/wc-->`
    // hydrated directly via `lazyBlock.y(...)` (same path as `mountLazyBranch`).
    interface MiniNode {
      nodeType: number;
      data?: string;
      parentNode: MiniNode | null;
      firstChild: MiniNode | null;
      lastChild: MiniNode | null;
      nextSibling: MiniNode | null;
      previousSibling: MiniNode | null;
      ownerDocument: MockDoc;
      removeChild?(child: MiniNode): MiniNode;
    }
    const parent: MiniNode = {
      nodeType: 1,
      parentNode: null,
      firstChild: null,
      lastChild: null,
      nextSibling: null,
      previousSibling: null,
      ownerDocument: doc,
      removeChild(child: MiniNode): MiniNode {
        if (child.previousSibling) child.previousSibling.nextSibling = child.nextSibling;
        else this.firstChild = child.nextSibling;
        if (child.nextSibling) child.nextSibling.previousSibling = child.previousSibling;
        else this.lastChild = child.previousSibling;
        child.parentNode = child.previousSibling = child.nextSibling = null;
        return child;
      },
    };
    const mkComment = (data: string): MiniNode => ({
      nodeType: 8,
      data,
      parentNode: parent,
      firstChild: null,
      lastChild: null,
      nextSibling: null,
      previousSibling: null,
      ownerDocument: doc,
    });
    const nodes = [mkComment('wc'), mkComment('wc'), mkComment('/wc'), mkComment('/wc')];
    for (let i = 0; i < nodes.length; i++) {
      nodes[i].previousSibling = i > 0 ? nodes[i - 1] : null;
      nodes[i].nextSibling = i + 1 < nodes.length ? nodes[i + 1] : null;
    }
    parent.firstChild = nodes[0];
    parent.lastChild = nodes[3];
    (doc as unknown as { createDocumentFragment: () => MiniNode }).createDocumentFragment = () => ({
      nodeType: 11,
      parentNode: null,
      firstChild: null,
      lastChild: null,
      nextSibling: null,
      previousSibling: null,
      ownerDocument: doc,
    });

    const innerBlock = _db(0, 0, [0, 0, 0, 0, 0, 0, 0, [-3, 'resize', 'onResize', 1, 0]], 1);
    const lazyBlock = _db(
      0,
      0,
      [
        8, 0, [1], 0, 0, 0,
        [innerBlock, 0, 0],
        0, 0,
        (h, v) => { afterHydrateRoot(() => { _cond(h, v, 0, true, innerBlock, true); }); },
      ],
    );

    const view = lazyBlock.y(
      host,
      parent as unknown as Node,
      void 0,
      nodes[0] as unknown as Node,
      nodes[3] as unknown as Node,
    );
    assert.equal(win.listeners.length, 1);
    win.dispatch('resize');
    assert.deepEqual(host.events, ['win:resize']);

    disposeView(host, view, false);
    assert.equal(win.listeners.length, 0);
  });

  test('disconnect triggered by a w-ref setter mid-mount (before $r/cd publication) detaches global listeners immediately', () => {
    const win = new MockTarget();
    const doc = new MockDoc(win);
    (doc as unknown as { createDocumentFragment: () => unknown }).createDocumentFragment = () => ({
      nodeType: 11,
      firstChild: null,
      ownerDocument: doc,
    });
    const host = new GlobalHost();
    setOwnerDoc(host, doc);
    setConnected(host, true);
    // `$r` is NOT set yet (simulating mid-mount / mid-hydrate before root/child publication).
    Object.defineProperty(host, 'refEl', {
      configurable: true,
      set() {
        setConnected(host, false);
        host.disconnectedCallback();
      },
    });

    const block = _db(
      0,
      0,
      [0, 0, 0, 0, 0, 0, 0, [_wr, [-3, 'resize', 'onResize', 1, 0, -2, 'keydown', 'onKey', 1, 0], 0, 'refEl']],
    );
    // Hydrate directly without publishing `$r` or `cd`.
    const view = block.y(host, host as unknown as Node, void 0);

    // Both global listeners MUST already be detached even though `$r` was never published.
    assert.equal(win.listeners.length, 0);
    assert.equal(doc.listeners.length, 0);
    win.dispatch('resize');
    doc.dispatch('keydown');
    assert.deepEqual(host.events, []);

    disposeView(host, view, false);
    assert.equal(host.$g, undefined);
  });

  test('throwing getter during _bm or _by aborts cleanly and disposes already-attached global listeners', () => {
    const win = new MockTarget();
    const doc = new MockDoc(win);
    (doc as unknown as { createDocumentFragment: () => unknown }).createDocumentFragment = () => ({
      nodeType: 11,
      firstChild: null,
      ownerDocument: doc,
    });
    const host = new GlobalHost();
    setOwnerDoc(host, doc);
    setConnected(host, true);

    // 1. Failing `_bm` initial patch throws after `wireBlock` attached global listeners.
    const failingMountBlock = _db(
      0,
      0,
      [0, 0, 0, 0, 0, 0, 0, [-3, 'resize', 'onResize', 1, 0, -2, 'keydown', 'onKey', 1, 0]],
    );
    failingMountBlock.p = () => {
      throw new Error('boom-in-patch');
    };
    assert.throws(
      () => failingMountBlock.m(host, void 0, void 0, null),
      /boom-in-patch/,
    );
    assert.equal(win.listeners.length, 0);
    assert.equal(doc.listeners.length, 0);
    assert.equal(host.$g, undefined);

    // 2. Failing `_by` ref setter throws after `_evs` attached global listeners.
    Object.defineProperty(host, 'badRef', {
      configurable: true,
      set() {
        throw new Error('boom-in-ref');
      },
    });
    const failingHydrateBlock = _db(
      0,
      0,
      [0, 0, 0, 0, 0, 0, 0, [_wr, [-3, 'resize', 'onResize', 1, 0], 0, 'badRef']],
    );
    assert.throws(
      () => failingHydrateBlock.y(host, host as unknown as Node, void 0),
      /boom-in-ref/,
    );
    assert.equal(win.listeners.length, 0);
    assert.equal(host.$g, undefined);
    win.dispatch('resize');
    assert.deepEqual(host.events, []);
  });

  test('async two-row repeat hydration publishes rep before hydrating rows so row-2 failure disposes row-1 global listeners', () => {
    const win = new MockTarget();
    const doc = new MockDoc(win);
    const host = new GlobalHost();
    setOwnerDoc(host, doc);
    setConnected(host, true);
    const items = [{ id: 1 }, { id: 2 }];
    (host as unknown as { items: typeof items }).items = items;

    let refWrites = 0;
    Object.defineProperty(host, 'rowRef', {
      configurable: true,
      set() {
        refWrites++;
        if (refWrites === 2) throw new Error('boom-on-row-2');
      },
    });

    interface FakeNode {
      nodeType: number;
      data?: string;
      parentNode: FakeNode | null;
      firstChild: FakeNode | null;
      nextSibling: FakeNode | null;
      removeChild?: (n: FakeNode) => FakeNode;
    }
    const mkComment = (data: string): FakeNode => ({
      nodeType: 8,
      data,
      parentNode: null,
      firstChild: null,
      nextSibling: null,
    });
    const mkElem = (): FakeNode => ({
      nodeType: 1,
      parentNode: null,
      firstChild: null,
      nextSibling: null,
    });
    const link = (children: FakeNode[]): FakeNode => {
      const parent: FakeNode = {
        nodeType: 1,
        parentNode: null,
        firstChild: children[0] ?? null,
        nextSibling: null,
        removeChild(n) {
          const i = children.indexOf(n);
          if (i >= 0) children.splice(i, 1);
          n.parentNode = null;
          parent.firstChild = children[0] ?? null;
          for (let j = 0; j < children.length; j++) children[j].nextSibling = children[j + 1] ?? null;
          return n;
        },
      };
      for (let i = 0; i < children.length; i++) {
        children[i].parentNode = parent;
        children[i].nextSibling = children[i + 1] ?? null;
      }
      return parent;
    };

    // Row spec: attaches `@window:resize` and writes `host.rowRef` (which throws on row 2).
    const rowSpec = _db(
      0,
      0,
      [0, 0, 0, 0, 0, 0, 0, [_wr, [-3, 'resize', 'onResize', 1, 0], 0, 'rowRef']],
    );

    // 1. `_by` data-driven async hydration (`drainingHydrate === false`, matching `<if lazy>` hydration):
    const rs = mkComment('wc');
    const rfStart = mkComment('wr');
    const item0 = mkComment('wi');
    const el0 = mkElem();
    const item1 = mkComment('wi');
    const el1 = mkElem();
    const rfEnd = mkComment('/wr');
    const re = mkComment('/wc');
    const parent = link([rs, rfStart, item0, el0, item1, el1, rfEnd, re]);

    const lazyParent = _db(
      0,
      0,
      [
        0, 0, [1], 0, 0, 0, 0, 0,
        [1, rowSpec, 'item', 0, 0, -1, 'items', 0],
      ],
    );

    assert.throws(
      () => lazyParent.y(host, parent as unknown as Node, void 0, rs as unknown as Node, re as unknown as Node),
      /boom-on-row-2/,
    );
    // Row 0's global listener MUST have been disposed when row 1 threw!
    assert.equal(win.listeners.length, 0);
    assert.equal(host.$g, undefined);
    win.dispatch('resize');
    assert.deepEqual(host.events, []);

    // 2. `_hrg` (raw-HTML emitted `_y` path) with parent try/catch `disposeView`:
    refWrites = 0;
    const rs2 = mkComment('wc');
    const rfStart2 = mkComment('wr');
    const i20 = mkComment('wi');
    const e20 = mkElem();
    const i21 = mkComment('wi');
    const e21 = mkElem();
    const rfEnd2 = mkComment('/wr');
    const re2 = mkComment('/wc');
    const parent2 = link([rs2, rfStart2, i20, e20, i21, e21, rfEnd2, re2]);

    const v2 = _vw(parent2 as unknown as ParentNode & Node, void 0, void 0, 0, 0, 1, () => {});
    const marker = {
      start: rfStart2 as unknown as Comment,
      end: rfEnd2 as unknown as Comment,
      items: [i20 as unknown as Comment, i21 as unknown as Comment],
    };
    assert.throws(() => {
      try {
        _hrg(
          host,
          v2,
          0,
          rowSpec,
          'item',
          0 as unknown as import('./element/aot-types.js').AotKeyFn,
          marker,
          [],
          parent2 as unknown as Node,
          void 0,
          rs2 as unknown as Node,
          re2 as unknown as Node,
          0,
          -1,
          'items',
          items,
          [],
        );
      } catch (err) {
        disposeView(host, v2, false);
        throw err;
      }
    }, /boom-on-row-2/);
    assert.equal(win.listeners.length, 0);
    assert.equal(host.$g, undefined);
    win.dispatch('resize');
    assert.deepEqual(host.events, []);
  });

  test('failed async lazy raw-HTML mount and hydration dispose descendant global listeners via parent catch guard', () => {
    const win = new MockTarget();
    const doc = new MockDoc(win);
    (doc as unknown as { createDocumentFragment: () => unknown }).createDocumentFragment = () => ({
      nodeType: 11,
      firstChild: null,
      ownerDocument: doc,
    });
    const host = new GlobalHost();
    setOwnerDoc(host, doc);
    setConnected(host, true);

    const childGlobalSpec = _db(
      0,
      0,
      [0, 0, 0, 0, 0, 0, 0, [-3, 'resize', 'onResize', 1, 0]],
    );

    // 1. Failed lazy raw-HTML mount: parent has no direct global events, child <if> mounts `@window:resize`,
    //    then a later condition getter throws inside the parent's initial patch -> parent catch disposes child.
    let getterThrows = true;
    Object.defineProperty(host, 'secondCond', {
      configurable: true,
      get() {
        if (getterThrows) throw new Error('boom-in-second-cond');
        return false;
      },
    });
    const parentMountView = _vw(host as unknown as ParentNode & Node, void 0, void 0, 0, 2, 0, () => {});
    const anchor = {
      nodeType: 8,
      parentNode: {
        insertBefore() {},
        removeChild() {},
      },
      nextSibling: null,
    } as unknown as Comment;
    parentMountView.cd[0] = anchor;
    assert.throws(() => {
      try {
        _cond(host, parentMountView, 0, true, childGlobalSpec, false);
        assert.equal(win.listeners.length, 1);
        void (host as unknown as { secondCond: boolean }).secondCond;
      } catch (err) {
        disposeView(host, parentMountView, false);
        throw err;
      }
    }, /boom-in-second-cond/);
    assert.equal(win.listeners.length, 0);
    assert.equal(host.$g, undefined);
    win.dispatch('resize');
    assert.deepEqual(host.events, []);

    // 2. Failed lazy raw-HTML hydration: child <if> hydrates `@window:resize`, then a later ref setter throws
    //    -> parent catch disposes child.
    getterThrows = false;
    Object.defineProperty(host, 'afterRef', {
      configurable: true,
      set() {
        throw new Error('boom-in-after-ref');
      },
    });
    const parentHydrateView = _vw(host as unknown as ParentNode & Node, void 0, void 0, 0, 1, 0, () => {});
    const cs = { nodeType: 8, data: 'wc', parentNode: null as unknown, nextSibling: null as unknown };
    const span = { nodeType: 1, parentNode: null as unknown, nextSibling: null as unknown };
    const ce = { nodeType: 8, data: '/wc', parentNode: null as unknown, nextSibling: null as unknown };
    const pNode = { nodeType: 1, firstChild: cs, removeChild() {} };
    cs.parentNode = span.parentNode = ce.parentNode = pNode;
    cs.nextSibling = span;
    span.nextSibling = ce;

    assert.throws(() => {
      try {
        _hc(
          host,
          parentHydrateView,
          0,
          childGlobalSpec,
          [cs as unknown as Comment, ce as unknown as Comment],
          [],
          pNode as unknown as Node,
          void 0,
          void 0,
          null,
          0,
          -1,
          [],
        );
        assert.equal(win.listeners.length, 1);
        (host as unknown as { afterRef: unknown }).afterRef = span;
      } catch (err) {
        disposeView(host, parentHydrateView, false);
        throw err;
      }
    }, /boom-in-after-ref/);
    assert.equal(win.listeners.length, 0);
    assert.equal(host.$g, undefined);
    win.dispatch('resize');
    assert.deepEqual(host.events, []);
  });
});
