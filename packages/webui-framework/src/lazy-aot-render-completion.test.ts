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

test('bitmask multi-descent SSR-open <if lazy> forwards single-key writes without wiping form edits and cascades batched two-key writes', async () => {
  const prevWin = (globalThis as { window?: unknown }).window;
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: { __webui: {}, addEventListener() {}, removeEventListener() {} },
  });
  try {
    type FakeNode = {
      nodeType: number;
      data?: string;
      value?: string;
      localName?: string;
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
    const mkHarness = (regionId: string) => {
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
      const textA = mkNode(3, 'old-a');
      const textB = mkNode(3, 'old-b');
      const inputEl: FakeNode = { ...mkNode(1), localName: 'input', value: 'user-typed-draft' };
      const endM = mkNode(8, '/wc');
      container.insertBefore(startM, null);
      container.insertBefore(textA, null);
      container.insertBefore(textB, null);
      container.insertBefore(inputEl, null);
      container.insertBefore(endM, null);

      const patchCalls: Array<string | undefined> = [];
      const state = { a: 'old-a', b: 'old-b', draft: 'stale-ssr-draft' };
      const lazyBlock: AotBlockSpec = {
        h: { h: '<span></span>' },
        m: () => { throw new Error('expected SSR hydration, not client mount'); },
        y: (_h, rt, s) => {
          const v = _vw(rt as ParentNode & Node, s, void 0, 3, 0, 0, lazyBlock.p);
          v.n = [textA as unknown as Node, textB as unknown as Node, inputEl as unknown as Node];
          v.t[0] = textA as unknown as Node;
          v.t[1] = textB as unknown as Node;
          v.t[2] = inputEl as unknown as Node;
          return v;
        },
        p: (_h, v, _s, k) => {
          patchCalls.push(k);
          if (k === void 0 || k === 'a') (v.t[0] as unknown as FakeNode).data = state.a;
          if (k === void 0 || k === 'b') (v.t[1] as unknown as FakeNode).data = state.b;
          if (k === void 0 || k === 'draft') (v.t[2] as unknown as FakeNode).value = state.draft;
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
        [],
      );
      assert.equal(ownerView.cd[0], startM as unknown as Comment);

      // Exact compiler-emitted bitmask multi-descent patch arm for `<if condition="a && b" lazy>`.
      const runRootPatch = (k: number | undefined, rk: boolean, fl: boolean): void => {
        const _f = k === void 0;
        const _m = _f ? -1 : k;
        const _wa = (ownerView.cd[0] as AotView | undefined)?.up;
        const _wh = _wa || _f ? 0 : _m & 3;
        _cond(
          host,
          ownerView,
          0,
          Boolean(state.a && state.b),
          regionId,
          rk,
          (_f || fl || (_wh & (_wh - 1))) ? 1 : 0,
          (_wh === 1 ? 'a' : _wh === 2 ? 'b' : void 0),
          _f || fl,
        );
        if (_wa && !_f) {
          if (_m & 1) _dc(host, ownerView, 0, 'a', rk, fl);
          if (_m & 2) _dc(host, ownerView, 0, 'b', rk, fl);
        }
      };

      return { state, textA, textB, inputEl, patchCalls, releasePack, runRootPatch };
    };

    // 1. Single-key truthy->truthy write before pack resolves updates `a` while preserving the user's input edit.
    const single = mkHarness('lazy-pair-bm::lazy:@0');
    single.state.a = 'new-a';
    single.runRootPatch(1, false, false);
    assert.equal(single.textA.data, 'old-a', 'pack still pending');
    single.releasePack();
    await new Promise((resolve) => setTimeout(resolve, 10));

    assert.equal(single.textA.data, 'new-a', 'single-key pre-resolution write must be applied');
    assert.equal(single.textB.data, 'old-b', 'unrelated key untouched');
    assert.equal(single.inputEl.value, 'user-typed-draft', 'user form edit must NOT be overwritten on single-key replay');
    assert.deepEqual(single.patchCalls, ['a']);

    // Post-mount single-key write uses targeted `_dc` without overwriting the input edit.
    single.patchCalls.length = 0;
    single.state.b = 'new-b';
    single.runRootPatch(2, false, false);
    assert.equal(single.textB.data, 'new-b');
    assert.equal(single.inputEl.value, 'user-typed-draft');
    assert.deepEqual(single.patchCalls, ['b']);

    // 2. Batched two-key write (`a | b` = mask 3) before pack resolves cascades and replays both keys.
    const batched = mkHarness('lazy-pair-bm::lazy:@1');
    batched.state.a = 'batched-a';
    batched.state.b = 'batched-b';
    batched.runRootPatch(3, false, false);
    batched.releasePack();
    await new Promise((resolve) => setTimeout(resolve, 10));

    assert.equal(batched.textA.data, 'batched-a');
    assert.equal(batched.textB.data, 'batched-b');
    assert.deepEqual(batched.patchCalls, [void 0]);
  } finally {
    Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
  }
});
