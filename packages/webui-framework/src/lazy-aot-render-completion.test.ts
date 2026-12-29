// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { requestWhenRendered } from './render-completion-contract.js';
import { _rll, _rlz } from './element/lazy-aot.js';
import { _cond, _dc, _hc } from './element/diff.js';
import { _vw } from './element/dom.js';
import type { AotBlockSpec, AotHost, AotView } from './element/aot-types.js';

test('_rll auto-installs renderCompletion so $whenRendered works without explicit opt-in', async () => {
  const fakeHost = {
    isConnected: true,
    localName: 'lazy-dialog-host',
    shadowRoot: null,
    parentNode: null,
    assignedSlot: null,
    getRootNode() { return this; },
    contains(other: unknown) { return other === this; },
  } as unknown as Element;

  _rll({
    'lazy-dialog-host::lazy:@0': async () => ({ register() {} }),
  }, {
    'lazy-dialog-host::lazy:@0': { t: 4, o: 'lazy-dialog-host', p: ['open'] },
  });

  // Must resolve instead of rejecting with the missing-renderCompletion error.
  await assert.doesNotReject(() => requestWhenRendered(fakeHost));
});

test('bitmask multi-descent SSR-open <if lazy> flushes truthy->truthy writes made before lazy pack resolves', async () => {
  const prevWin = (globalThis as { window?: unknown }).window;
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: { __webui: {}, addEventListener() {}, removeEventListener() {} },
  });
  try {
    type FakeNode = {
      nodeType: number;
      data?: string;
      parentNode: FakeContainer | null;
      nextSibling: FakeNode | null;
      remove(): void;
    };
    type FakeContainer = {
      nodeType: number;
      children: FakeNode[];
      get firstChild(): FakeNode | null;
      insertBefore(n: FakeNode, ref: FakeNode | null): FakeNode;
      removeChild(n: FakeNode): FakeNode;
    };
    const sync = (c: FakeContainer): void => {
      for (let i = 0; i < c.children.length; i++) {
        c.children[i].parentNode = c;
        c.children[i].nextSibling = c.children[i + 1] ?? null;
      }
    };
    const container: FakeContainer = {
      nodeType: 1,
      children: [],
      get firstChild() { return this.children[0] ?? null; },
      insertBefore(n, ref) {
        const idx = ref ? this.children.indexOf(ref) : this.children.length;
        this.children.splice(idx < 0 ? this.children.length : idx, 0, n);
        sync(this);
        return n;
      },
      removeChild(n) {
        const idx = this.children.indexOf(n);
        if (idx >= 0) this.children.splice(idx, 1);
        n.parentNode = null;
        n.nextSibling = null;
        sync(this);
        return n;
      },
    };
    const mkNode = (nodeType: number, data?: string): FakeNode => ({
      nodeType,
      data,
      parentNode: null,
      nextSibling: null,
      remove() { this.parentNode?.removeChild(this); },
    });
    const startM = mkNode(8, 'wc');
    const textNode = mkNode(3, 'old-a - old-b');
    const endM = mkNode(8, '/wc');
    container.insertBefore(startM, null);
    container.insertBefore(textNode, null);
    container.insertBefore(endM, null);

    const regionId = 'lazy-pair-bm::lazy:@0';
    const patchCalls: Array<string | undefined> = [];
    const state = { a: 'old-a', b: 'old-b' };
    const lazyBlock: AotBlockSpec = {
      h: { h: '<span></span>' },
      m: () => { throw new Error('expected SSR hydration, not client mount'); },
      y: (_h, rt, s) => {
        const v = _vw(rt as ParentNode & Node, s, void 0, 1, 0, 0, lazyBlock.p);
        v.n = [textNode as unknown as Node];
        v.t[0] = textNode as unknown as Node;
        return v;
      },
      p: (_h, v, _s, k) => {
        patchCalls.push(k);
        if (k === void 0 || k === 'a' || k === 'b') {
          (v.t[0] as unknown as FakeNode).data = `${state.a} - ${state.b}`;
        }
      },
    };

    let releasePack!: () => void;
    const packGate = new Promise<void>((resolve) => { releasePack = resolve; });
    _rll({
      [regionId]: async () => {
        await packGate;
        return { register() { _rlz(regionId, lazyBlock, [lazyBlock.h]); } };
      },
    }, {
      [regionId]: { t: 4, o: 'lazy-pair-bm', p: ['a', 'b'] },
    });

    const host = {
      isConnected: true,
      localName: 'lazy-pair-bm',
      ownerDocument: { createComment: (d: string) => mkNode(8, d) },
      shadowRoot: null,
      parentNode: null,
      assignedSlot: null,
      getRootNode() { return this; },
      contains(other: unknown) { return other === this; },
      dispatchEvent(ev: CustomEvent<{ error?: unknown }>) {
        throw ev.detail?.error ?? new Error('unexpected lazyerror');
      },
    } as unknown as AotHost;

    const ownerView: AotView = _vw(container as unknown as ParentNode & Node, void 0, void 0, 0, 1, 0, () => {});
    const stale: Node[] = [];
    _hc(
      host,
      ownerView,
      0,
      regionId,
      [startM as unknown as Comment, endM as unknown as Comment],
      [container as unknown as Node],
      container as unknown as Node,
      void 0,
      void 0,
      null,
      0,
      0,
      stale,
    );
    assert.equal(ownerView.cd[0], startM as unknown as Comment, 'slot remains pending Comment while pack loads');

    // Exact compiler-emitted bitmask multi-descent patch arm for `<if condition="a && b" lazy>`.
    const runRootPatch = (k: number | undefined, rk: boolean, fl: boolean): void => {
      const _f = k === void 0;
      const _m = _f ? -1 : k;
      const _wa = (ownerView.cd[0] as AotView | undefined)?.up;
      _cond(
        host,
        ownerView,
        0,
        Boolean(state.a && state.b),
        regionId,
        rk,
        (_f || fl || (!_wa && (_m & 3))) ? 1 : 0,
        void 0,
        _f || fl,
      );
      if (_wa && !_f) {
        if (_m & 1) _dc(host, ownerView, 0, 'a', rk, fl);
        if (_m & 2) _dc(host, ownerView, 0, 'b', rk, fl);
      }
    };

    // Truthy -> truthy write to `a` (bit 1) BEFORE the lazy pack resolves.
    state.a = 'new-a';
    runRootPatch(1, false, false);
    assert.equal(textNode.data, 'old-a - old-b', 'pack still pending');

    // Resolve the lazy pack and allow microtasks to flush hydration + dirty cascade.
    releasePack();
    await new Promise((resolve) => setTimeout(resolve, 10));

    assert.equal(textNode.data, 'new-a - old-b', 'hydrated SSR-open lazy branch must reflect pre-resolution write');
    assert.deepEqual(patchCalls, [void 0], 'pending lazy slot escalated to cascade patch on hydration');

    // Subsequent write to `b` (bit 2) after mount uses targeted per-key `_dc` (not full cascade).
    patchCalls.length = 0;
    state.b = 'new-b';
    runRootPatch(2, false, false);
    assert.equal(textNode.data, 'new-a - new-b');
    assert.deepEqual(patchCalls, ['b']);
  } finally {
    Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
  }
});
