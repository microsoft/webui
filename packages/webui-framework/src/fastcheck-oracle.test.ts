// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import fc from 'fast-check';
import type { AotComponentSpec, AotHost, AotLeafRow, AotLeafSpec, AotView } from './element/aot-types.js';
import { _forF, _rf } from './element/diff.js';
import { dotWalk } from './element/path.js';
import {
  enqueueRender,
  finishRender,
  flushRender,
  RENDER,
} from './render-scheduler.js';
import {
  destroyRenderWork,
  finishRenderWork,
  observingRender,
  queueRenderWork,
  renderWork,
  UPDATE_WORK,
  whenRendered,
} from './render-completion.js';

const utf8 = new TextEncoder();

interface KeyedItem {
  id: string;
  label: string;
}

describe('fast-check property oracles (dotWalk UTF-8 .length & <for> reconciliation)', () => {
  test('dotWalk string .length matches TextEncoder UTF-8 byte length on arbitrary Unicode & surrogates', () => {
    const arbStr = fc.oneof(
      fc.string({ maxLength: 64 }),
      fc.string({ unit: 'binary-ascii', maxLength: 64 }),
      fc.array(
        fc.oneof(
          fc.constant('A'),
          fc.constant('\u{1F642}'),
          fc.constant('\u{00E9}'),
          fc.constant('\u{20AC}'),
          fc.constant('\uD800'),
          fc.constant('\uDC00'),
          fc.constant('\uD83D\uDE80'),
        ),
        { maxLength: 24 },
      ).map(parts => parts.join('')),
    );

    fc.assert(
      fc.property(arbStr, value => {
        const expectedBytes = utf8.encode(value).byteLength;
        assert.equal(dotWalk(value, 'length', 0), expectedBytes);
        assert.equal(dotWalk({ title: value }, 'title.length', 0), expectedBytes);
        assert.equal(dotWalk({ title: value }, ['title', 'length'], 0), expectedBytes);
      }),
      { numRuns: 400, seed: 0x51a7_c0de },
    );
  });

  test('keyed AOT _forF preserves exact order, surviving identity, and zero leaked rows across random mutations', () => {
    type Op =
      | { kind: 'insert'; idx: number; item: KeyedItem }
      | { kind: 'delete'; idx: number }
      | { kind: 'swap'; a: number; b: number }
      | { kind: 'reverse' }
      | { kind: 'mutate'; idx: number; label: string }
      | { kind: 'replace_all'; items: KeyedItem[] }
      | { kind: 'clear' };

    const arbId = fc.constantFrom('k0', 'k1', 'k2', 'k3', 'k4', 'k5', 'k6', 'k7', 'k8', 'k9');
    const arbItem = fc.record({
      id: arbId,
      label: fc.string({ maxLength: 10 }),
    });
    const arbOp: fc.Arbitrary<Op> = fc.oneof(
      fc.record({ kind: fc.constant('insert' as const), idx: fc.nat(12), item: arbItem }),
      fc.record({ kind: fc.constant('delete' as const), idx: fc.nat(12) }),
      fc.record({ kind: fc.constant('swap' as const), a: fc.nat(12), b: fc.nat(12) }),
      fc.constant({ kind: 'reverse' as const }),
      fc.record({ kind: fc.constant('mutate' as const), idx: fc.nat(12), label: fc.string({ maxLength: 10 }) }),
      fc.record({ kind: fc.constant('replace_all' as const), items: fc.array(arbItem, { maxLength: 10 }) }),
      fc.constant({ kind: 'clear' as const }),
    );

    fc.assert(
      fc.property(fc.array(arbOp, { minLength: 1, maxLength: 40 }), (ops) => {
        interface FakeNode {
          nodeType: number;
          parentNode: FakeContainer | null;
          nextSibling: FakeNode | null;
          id: number;
          row?: AotLeafRow;
        }
        interface FakeContainer {
          nodeType: number;
          children: FakeNode[];
          firstChild: FakeNode | null;
          lastChild: FakeNode | null;
          textContent: string;
          insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode;
          appendChild(node: FakeNode): FakeNode;
          removeChild(node: FakeNode): FakeNode;
        }

        const relink = (c: FakeContainer): void => {
          c.firstChild = c.children[0] ?? null;
          c.lastChild = c.children[c.children.length - 1] ?? null;
          for (let i = 0; i < c.children.length; i++) {
            c.children[i].parentNode = c;
            c.children[i].nextSibling = c.children[i + 1] ?? null;
          }
        };
        const container: FakeContainer & { ownerDocument: unknown } = {
          nodeType: 1,
          ownerDocument: {
            createDocumentFragment: () => ({
              nodeType: 11,
              children: [] as FakeNode[],
              firstChild: null as FakeNode | null,
              lastChild: null as FakeNode | null,
              appendChild(n: FakeNode) {
                this.children.push(n);
                this.firstChild = this.children[0] ?? null;
                this.lastChild = this.children[this.children.length - 1] ?? null;
                return n;
              },
            }),
          },
          children: [],
          firstChild: null,
          lastChild: null,
          get textContent() { return ''; },
          set textContent(v: string) {
            if (v === '') {
              for (const ch of this.children) { ch.parentNode = null; ch.nextSibling = null; }
              this.children.length = 0;
              relink(this);
            }
          },
          insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode {
            const toInsert = node.nodeType === 11
              ? (node as unknown as { children: FakeNode[] }).children.splice(0)
              : [node];
            for (const item of toInsert) {
              const existing = this.children.indexOf(item);
              if (existing >= 0) this.children.splice(existing, 1);
              const target = ref ? this.children.indexOf(ref) : -1;
              if (target >= 0) this.children.splice(target, 0, item);
              else this.children.push(item);
            }
            relink(this);
            return node;
          },
          appendChild(node: FakeNode): FakeNode {
            return this.insertBefore(node, null);
          },
          removeChild(node: FakeNode): FakeNode {
            const idx = this.children.indexOf(node);
            if (idx >= 0) this.children.splice(idx, 1);
            node.parentNode = null;
            node.nextSibling = null;
            relink(this);
            return node;
          },
        };

        let nextNodeId = 1;
        const anchor: FakeNode = { nodeType: 8, parentNode: container, nextSibling: null, id: 0 };
        container.children.push(anchor);
        relink(container);

        let items: KeyedItem[] = [];
        const leafSpec: AotLeafSpec = {
          m(item: unknown) {
            const node: FakeNode = { nodeType: 1, parentNode: null, nextSibling: null, id: nextNodeId++ };
            const row: AotLeafRow = { n: node as unknown as Element, v: item };
            node.row = row;
            return row;
          },
          p(row: AotLeafRow, item: unknown) {
            row.v = item;
          },
          y() { return null; },
        };
        const host = {
          ownerDocument: {
            createDocumentFragment: () => ({
              nodeType: 11,
              children: [] as FakeNode[],
              firstChild: null as FakeNode | null,
              lastChild: null as FakeNode | null,
              appendChild(n: FakeNode) {
                this.children.push(n);
                this.firstChild = this.children[0] ?? null;
                this.lastChild = this.children[this.children.length - 1] ?? null;
                return n;
              },
            }),
          },
          $k: () => true,
          $i: () => false,
          $a: () => false,
          $b: (fn: () => void) => fn(),
        } as unknown as AotHost;
        const rep = _rf(
          leafSpec,
          (item: unknown) => (item as KeyedItem).id,
          container as unknown as ParentNode & Node,
          anchor as unknown as Comment,
          'items',
          undefined,
        );

        for (const op of ops) {
          const prevUniqueKeys = new Set(items.map(i => i.id)).size === items.length;
          const prevByKey = new Map<string, AotLeafRow>();
          if (prevUniqueKeys) {
            for (let i = 0; i < items.length; i++) {
              prevByKey.set(items[i].id, rep.rs[i]);
            }
          }

          switch (op.kind) {
            case 'insert': {
              const at = items.length === 0 ? 0 : op.idx % (items.length + 1);
              items = [...items.slice(0, at), op.item, ...items.slice(at)];
              break;
            }
            case 'delete': {
              if (items.length > 0) {
                const at = op.idx % items.length;
                items = [...items.slice(0, at), ...items.slice(at + 1)];
              }
              break;
            }
            case 'swap': {
              if (items.length > 1) {
                const a = op.a % items.length;
                const b = op.b % items.length;
                const copy = items.slice();
                [copy[a], copy[b]] = [copy[b], copy[a]];
                items = copy;
              }
              break;
            }
            case 'reverse':
              items = items.slice().reverse();
              break;
            case 'mutate': {
              if (items.length > 0) {
                const at = op.idx % items.length;
                const copy = items.slice();
                copy[at] = { ...copy[at], label: op.label };
                items = copy;
              }
              break;
            }
            case 'replace_all':
              items = op.items.slice();
              break;
            case 'clear':
              items = [];
              break;
          }

          _forF(host, rep, items, false);

          assert.equal(rep.rs.length, items.length);
          assert.equal(container.children.length, items.length + 1);
          assert.equal(container.children[0], anchor);

          for (let i = 0; i < items.length; i++) {
            assert.equal(rep.rs[i].v, items[i]);
            assert.equal(container.children[i + 1].row, rep.rs[i]);
          }

          const nextUniqueKeys = new Set(items.map(i => i.id)).size === items.length;
          if (prevUniqueKeys && nextUniqueKeys) {
            for (let i = 0; i < items.length; i++) {
              const prev = prevByKey.get(items[i].id);
              if (prev) {
                assert.equal(rep.rs[i], prev, `surviving key ${items[i].id} lost identity`);
              }
            }
          }
        }
      }),
      { numRuns: 150, seed: 0x0f01_2345 },
    );
  });

  test('AotElement async lifecycle model preserves state, coalesced teardown, and once-only hydratedCallback across interleaved microtasks', async () => {
    type LifecycleOp =
      | { kind: 'connect' }
      | { kind: 'disconnect' }
      | { kind: 'destroy' }
      | { kind: 'drainMicrotasks' }
      | { kind: 'setState'; value: string };

    const arbOp: fc.Arbitrary<LifecycleOp> = fc.oneof(
      fc.constant({ kind: 'connect' as const }),
      fc.constant({ kind: 'disconnect' as const }),
      fc.constant({ kind: 'destroy' as const }),
      fc.constant({ kind: 'drainMicrotasks' as const }),
      fc.record({ kind: fc.constant('setState' as const), value: fc.string({ maxLength: 12 }) }),
    );

    const prevGlobal = {
      HTMLElement: globalThis.HTMLElement,
      window: globalThis.window,
      document: globalThis.document,
      customElements: globalThis.customElements,
    };

    class MockText {
      nodeType = 3;
      data = '';
      parentNode: MockEl | null = null;
      nextSibling: MockText | null = null;
      remove(): void {
        if (!this.parentNode) return;
        const idx = this.parentNode._nodes.indexOf(this);
        if (idx >= 0) this.parentNode._nodes.splice(idx, 1);
        this.parentNode = null;
      }
    }

    class MockEl {
      nodeType = 1;
      localName = 'fc-aot-box';
      isConnected = false;
      shadowRoot: null = null;
      parentElement: MockEl | null = null;
      assignedSlot: null = null;
      _nodes: MockText[] = [];
      get firstChild(): MockText | null { return this._nodes[0] ?? null; }
      get ownerDocument(): unknown { return globalThis.document; }
      getRootNode(): MockEl { return this; }
      hasAttribute(): boolean { return false; }
      appendChild(node: MockText | { _nodes: MockText[] }): unknown {
        if ('_nodes' in node) {
          for (const ch of node._nodes.splice(0)) {
            ch.parentNode = this;
            this._nodes.push(ch);
          }
          return node;
        }
        node.parentNode = this;
        this._nodes.push(node);
        return node;
      }
      removeChild(node: MockText): MockText {
        node.remove();
        return node;
      }
      replaceChildren(): void {
        for (const ch of this._nodes.splice(0)) ch.parentNode = null;
      }
    }

    try {
      const defined = new Map<string, CustomElementConstructor>();
      (globalThis as Record<string, unknown>).HTMLElement = MockEl;
      (globalThis as Record<string, unknown>).window = {
        __webui: {},
        addEventListener() {},
        dispatchEvent() { return true; },
      };
      (globalThis as Record<string, unknown>).document = {
        readyState: 'complete',
        getElementById() { return null; },
        createElement() { return new MockEl(); },
        createTextNode(t: string) { const n = new MockText(); n.data = t; return n; },
      };
      (globalThis as Record<string, unknown>).customElements = {
        get(tag: string) { return defined.get(tag); },
        define(tag: string, ctor: CustomElementConstructor) { defined.set(tag, ctor); },
      };

      const { AotElement, registerAotTemplates, startRuntime } = await import('./element.js');
      const { _pt, _vw } = await import('./element/dom.js');

      const patch = (host: AotHost, view: AotView): void => {
        const val = host.$ts && Object.hasOwn(host.$ts, 'label') ? host.$ts.label : '';
        _pt(view.t[0], val == null ? '' : String(val));
      };
      const spec: AotComponentSpec = {
        tr: ['label'],
        dk: ['label'],
        r: {
          h: { h: '' },
          m(_host, scope, parent) {
            const frag = { _nodes: [] as MockText[], get firstChild() { return this._nodes[0] ?? null; } };
            const txt = new MockText();
            frag._nodes.push(txt);
            const v = _vw(frag as unknown as ParentNode & Node, scope, parent, 1, 0, 0, patch);
            v.t[0] = txt as unknown as Node;
            v.n = [txt as unknown as Node];
            return v;
          },
          y(_host, root, scope) {
            const el = root as unknown as MockEl;
            const txt = el.firstChild ?? (() => { const n = new MockText(); el.appendChild(n); return n; })();
            const v = _vw(root as ParentNode & Node, scope, undefined, 1, 0, 0, patch);
            v.t[0] = txt as unknown as Node;
            v.n = [txt as unknown as Node];
            return v;
          },
          p: patch,
        },
      };

      registerAotTemplates({ 'fc-aot-box': spec });
      startRuntime();

      await fc.assert(
        fc.asyncProperty(fc.array(arbOp, { minLength: 1, maxLength: 30 }), async ops => {
          let hydratedCount = 0;
          const host = Object.create(AotElement.prototype) as unknown as InstanceType<typeof AotElement> & MockEl;
          host.nodeType = 1;
          host.localName = 'fc-aot-box';
          host.isConnected = false;
          host.shadowRoot = null;
          host.parentElement = null;
          host.assignedSlot = null;
          host._nodes = [];
          (host as unknown as { hydratedCallback: () => void }).hydratedCallback = () => {
            hydratedCount++;
          };

          let expectedLabel = '';
          let mountedEver = false;
          let connected = false;

          for (const op of ops) {
            switch (op.kind) {
              case 'setState':
                expectedLabel = op.value;
                host.setState({ label: op.value });
                break;
              case 'connect':
                if (!connected) {
                  connected = true;
                  mountedEver = true;
                  host.isConnected = true;
                  host.connectedCallback();
                }
                break;
              case 'disconnect':
                if (connected) {
                  connected = false;
                  host.isConnected = false;
                  host.disconnectedCallback();
                }
                break;
              case 'drainMicrotasks':
                await Promise.resolve();
                await Promise.resolve();
                break;
              case 'destroy':
                connected = false;
                host.isConnected = false;
                host.$destroy();
                break;
            }

            // Invariant 1: hydratedCallback fires at most once across async teardowns, reconnects & $destroy().
            assert.equal(hydratedCount, mountedEver ? 1 : 0);

            // Invariant 2: while connected, rendered DOM text always equals latest label.
            if (connected) {
              assert.equal(host.firstChild?.data, expectedLabel);
            }
          }

          host.$destroy();
          await Promise.resolve();
        }),
        { numRuns: 150, seed: 0xa07_11fe },
      );

      // Destroying an unhydrated host must restore captured pre-upgrade properties.
      const preHost = Object.create(AotElement.prototype) as unknown as InstanceType<typeof AotElement> & MockEl & { label?: string };
      preHost.nodeType = 1;
      preHost.localName = 'fc-aot-box';
      preHost.isConnected = true;
      preHost.shadowRoot = null;
      preHost.parentElement = null;
      preHost.assignedSlot = null;
      preHost._nodes = [];
      preHost.$pu = { label: 'preserved-before-hydration' };
      preHost.$pk = true;
      Object.defineProperty(preHost, 'label', {
        configurable: true,
        get: () => preHost.$pu?.label,
        set: (v: unknown) => { if (preHost.$pu) preHost.$pu.label = v; },
      });
      preHost.$destroy();
      assert.equal(preHost.label, 'preserved-before-hydration');
      assert.equal(Object.getOwnPropertyDescriptor(preHost, 'label')?.value, 'preserved-before-hydration');

      // Disconnecting a host whose `$dq` already carries deferred-attr bit 4 must still queue and run `$destroy()`.
      const dqHost = Object.create(AotElement.prototype) as unknown as InstanceType<typeof AotElement> & MockEl;
      dqHost.nodeType = 1;
      dqHost.localName = 'fc-aot-box';
      dqHost.isConnected = true;
      dqHost.shadowRoot = null;
      dqHost.parentElement = null;
      dqHost.assignedSlot = null;
      dqHost._nodes = [];
      dqHost.connectedCallback();
      assert.equal(dqHost.$hydrated, true);
      (dqHost as unknown as Record<string, unknown>)['$dq'] = 4;
      dqHost.isConnected = false;
      dqHost.disconnectedCallback();
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(dqHost.$hydrated, false, 'host with $dq=4 before disconnect must still be destroyed');
    } finally {
      Object.assign(globalThis, prevGlobal);
    }
  });

  test('render-completion solo, promotion, overlapping waits, throws, and disconnect/destroy settle cleanly without observer leaks', async () => {
    if (typeof globalThis.HTMLElement === 'undefined') {
      Object.defineProperty(globalThis, 'HTMLElement', { value: class {}, configurable: true });
    }
    class ModelHost extends HTMLElement {
      override readonly nodeType = 1;
      parent: ModelHost | null = null;
      connected = true;
      shouldThrow = false;
      override get parentElement(): ModelHost | null { return this.parent; }
      override get parentNode(): ParentNode | null { return this.parent; }
      override get assignedSlot(): HTMLSlotElement | null { return null; }
      override get localName(): string { return 'model-host'; }
      override get isConnected(): boolean { return this.connected; }
      override getRootNode(): Node { return this; }
      override contains(other: Node | null): boolean { return other === this; }
      [RENDER](): void {
        finishRender(this);
        if (this.shouldThrow) {
          this.shouldThrow = false;
          throw new Error('model-render-boom');
        }
      }
    }

    type Step =
      | { op: 'queue'; who: 0 | 1; mode: 'sched' | 'gate' }
      | { op: 'wait'; who: 0 | 1; cb: boolean }
      | { op: 'flush'; who: 0 | 1; fail: boolean }
      | { op: 'finishGate'; who: 0 | 1 }
      | { op: 'disconnect'; who: 0 | 1; reconnect: boolean }
      | { op: 'destroy'; who: 0 | 1 }
      | { op: 'tick' };

    const arbStep: fc.Arbitrary<Step> = fc.oneof(
      fc.record({ op: fc.constant('queue' as const), who: fc.constantFrom(0 as const, 1 as const), mode: fc.constantFrom('sched' as const, 'gate' as const) }),
      fc.record({ op: fc.constant('wait' as const), who: fc.constantFrom(0 as const, 1 as const), cb: fc.boolean() }),
      fc.record({ op: fc.constant('flush' as const), who: fc.constantFrom(0 as const, 1 as const), fail: fc.boolean() }),
      fc.record({ op: fc.constant('finishGate' as const), who: fc.constantFrom(0 as const, 1 as const) }),
      fc.record({ op: fc.constant('disconnect' as const), who: fc.constantFrom(0 as const, 1 as const), reconnect: fc.boolean() }),
      fc.record({ op: fc.constant('destroy' as const), who: fc.constantFrom(0 as const, 1 as const) }),
      fc.constant({ op: 'tick' as const }),
    );

    interface WaitModel {
      root: 0 | 1;
      cb: boolean;
      open: boolean;
      jobs: Set<0 | 1>;
      expected: 'pending' | 'resolved' | 'cancelled' | 'rejected';
      state: 'pending' | 'ok' | 'err';
      value?: unknown;
    }

    const flushMicrotasks = async (): Promise<void> => {
      for (let i = 0; i < 4; i++) await Promise.resolve();
    };

    await fc.assert(
      fc.asyncProperty(fc.array(arbStep, { minLength: 1, maxLength: 18 }), async steps => {
        const parent = new ModelHost();
        const child = new ModelHost();
        child.parent = parent;
        const hosts: [ModelHost, ModelHost] = [parent, child];
        const schedPending: [boolean, boolean] = [false, false];
        const gatePending: [boolean, boolean] = [false, false];
        const waits: WaitModel[] = [];

        const hasWork = (who: 0 | 1): boolean => schedPending[who] || gatePending[who];
        const inModelScope = (who: 0 | 1, root: 0 | 1): boolean =>
          who === root || (root === 0 && who === 1 && child.parent === parent);

        const settleReady = (): void => {
          for (const w of waits) {
            if (w.expected === 'pending' && !w.open && w.jobs.size === 0) {
              w.expected = 'resolved';
            }
          }
        };

        const assertModelParity = (phase: string): void => {
          for (const w of waits) {
            if (w.expected === 'pending') {
              assert.equal(w.state, 'pending', `${phase}: wait settled prematurely (cb=${w.cb}, jobs=${w.jobs.size})`);
            } else if (w.expected === 'resolved') {
              assert.equal(w.state, 'ok', `${phase}: wait should have resolved (got ${w.state})`);
              assert.equal(w.value, w.cb ? 'cb-ok' : undefined);
            } else if (w.expected === 'cancelled') {
              if (w.cb) {
                assert.equal(w.state, 'ok', `${phase}: cancelled callback wait must resolve undefined`);
                assert.equal(w.value, undefined);
              } else {
                assert.equal(w.state, 'pending', `${phase}: cancelled plain wait must stay abandoned`);
              }
            } else if (w.expected === 'rejected') {
              assert.equal(w.state, 'err', `${phase}: failed wait must reject`);
            }
          }
        };

        const finishWork = (who: 0 | 1): void => {
          if (hasWork(who)) return;
          for (const w of waits) {
            if (w.expected !== 'pending' || !w.jobs.has(who)) continue;
            w.jobs.delete(who);
            if (!hosts[who].connected) {
              w.jobs.clear();
              w.open = false;
              w.expected = 'cancelled';
            }
          }
          settleReady();
        };

        for (const step of steps) {
          if (step.op === 'tick') {
            // Scheduler microtasks flush any queued `schedPending` targets during the tick!
            for (const who of [0, 1] as const) {
              if (schedPending[who]) {
                schedPending[who] = false;
                finishWork(who);
              }
            }
            for (const w of waits) w.open = false;
            settleReady();
            await flushMicrotasks();
            assertModelParity('tick');
            continue;
          }

          const who = step.who;
          const h = hosts[who];
          switch (step.op) {
            case 'queue':
              if (!h.connected) break;
              if (step.mode === 'sched') {
                schedPending[who] = true;
                enqueueRender(h);
              } else {
                gatePending[who] = true;
                queueRenderWork(h, UPDATE_WORK);
              }
              for (const w of waits) {
                if (w.expected === 'pending' && w.open && inModelScope(who, w.root)) {
                  w.jobs.add(who);
                }
              }
              break;
            case 'wait': {
              const rec: WaitModel = {
                root: who,
                cb: step.cb,
                open: h.connected,
                jobs: new Set(),
                expected: h.connected ? 'pending' : 'cancelled',
                state: 'pending',
              };
              if (h.connected) {
                for (const candidate of [0, 1] as const) {
                  if (hasWork(candidate) && inModelScope(candidate, who)) rec.jobs.add(candidate);
                }
              }
              waits.push(rec);
              const p = step.cb ? whenRendered(h, undefined, () => 'cb-ok') : whenRendered(h);
              void p.then(
                v => { rec.state = 'ok'; rec.value = v; },
                e => { rec.state = 'err'; rec.value = e; },
              );
              break;
            }
            case 'flush': {
              if (!schedPending[who]) break;
              h.shouldThrow = step.fail;
              try { flushRender(h); } catch { /* expected when step.fail */ }
              h.shouldThrow = false;
              schedPending[who] = false;
              if (step.fail) {
                for (const w of waits) {
                  if (w.expected === 'pending' && (w.jobs.has(who) || (w.open && inModelScope(who, w.root)))) {
                    w.jobs.clear();
                    w.open = false;
                    w.expected = 'rejected';
                  }
                }
              } else {
                finishWork(who);
              }
              break;
            }
            case 'finishGate':
              gatePending[who] = false;
              finishRenderWork(h, UPDATE_WORK);
              finishWork(who);
              break;
            case 'disconnect':
              h.connected = step.reconnect;
              renderWork?.c(h);
              if (!step.reconnect) {
                // Disconnecting cancels only waits rooted at `who` immediately;
                // ancestor waits capturing `who`'s gated work stay pending until
                // `who` detaches while still disconnected or is destroyed.
                for (const w of waits) {
                  if (w.expected === 'pending' && w.root === who) {
                    w.jobs.clear();
                    w.open = false;
                    w.expected = 'cancelled';
                  }
                }
              }
              break;
            case 'destroy':
              h.connected = false;
              schedPending[who] = false;
              gatePending[who] = false;
              destroyRenderWork(h);
              for (const w of waits) {
                if (w.expected === 'pending' && (w.root === who || w.jobs.has(who))) {
                  w.jobs.clear();
                  w.open = false;
                  w.expected = 'cancelled';
                }
              }
              break;
          }
        }

        // Drain all remaining work on both hosts so every non-abandoned wait settles.
        for (const who of [0, 1] as const) {
          hosts[who].shouldThrow = false;
          if (schedPending[who]) {
            try { flushRender(hosts[who]); } catch { /* ignore */ }
            schedPending[who] = false;
          }
          if (gatePending[who]) {
            finishRenderWork(hosts[who], UPDATE_WORK);
            gatePending[who] = false;
          }
          finishWork(who);
        }
        for (const w of waits) w.open = false;
        settleReady();
        await flushMicrotasks();
        await new Promise(resolve => setTimeout(resolve, 0));

        assertModelParity('final');
        assert.equal(observingRender, false, 'observer must retire with zero leaked state');
      }),
      { numRuns: 120, seed: 0x7e57_5010 },
    );

    // Explicit regression: disconnecting a child with captured gated work keeps the
    // parent callback wait pending across a microtask tick, resolves 'cb-ok' when the
    // child reconnects before finishing, and cancels (resolves undefined) if it detaches disconnected.
    for (const reconnectBeforeFinish of [true, false]) {
      const p = new ModelHost();
      const c = new ModelHost();
      c.parent = p;
      queueRenderWork(c, UPDATE_WORK);
      let state: 'pending' | 'ok' | 'err' = 'pending';
      let value: unknown;
      const wait = whenRendered(p, undefined, () => 'cb-ok');
      void wait.then(v => { state = 'ok'; value = v; }, () => { state = 'err'; });

      c.connected = false;
      renderWork?.c(c);
      await flushMicrotasks();
      assert.equal(state, 'pending', 'parent wait must remain pending while child gate is open');

      if (reconnectBeforeFinish) {
        c.connected = true;
        renderWork?.c(c);
      }
      finishRenderWork(c, UPDATE_WORK);
      await flushMicrotasks();
      assert.equal(state, 'ok');
      assert.equal(value, reconnectBeforeFinish ? 'cb-ok' : undefined);
      assert.equal(observingRender, false);
    }
  });

  test('virtualizer stateful jump/clamp/disconnect lifecycle model rejects stale writes and focus across interleaved events', async () => {
    const prevGlobal = {
      HTMLElement: globalThis.HTMLElement,
      window: globalThis.window,
      document: globalThis.document,
      ResizeObserver: globalThis.ResizeObserver,
      requestAnimationFrame: globalThis.requestAnimationFrame,
      cancelAnimationFrame: globalThis.cancelAnimationFrame,
      CustomEvent: globalThis.CustomEvent,
    };

    let nextRafId = 1;
    const rafs = new Map<number, FrameRequestCallback>();
    const ros: Array<{ cb: ResizeObserverCallback; targets: Set<VNode> }> = [];
    let nowMs = 100;

    class VNode {
      nodeType = 1;
      localName = 'div';
      parentNode: VNode | null = null;
      parentElement: VNode | null = null;
      nextSibling: VNode | null = null;
      children: VNode[] = [];
      attrs = new Map<string, string>();
      style: Record<string, string> = {};
      listeners = new Map<string, Array<{ fn: EventListenerOrEventListenerObject; cap: boolean }>>();
      clientHeight = 320;
      clientWidth = 400;
      clientLeft = 0;
      clientTop = 0;
      tabIndex = -1;
      rowHeight = 26;
      private _scrollTop = 0;
      scrollLeft = 0;
      focusCount = 0;
      scrollWriteCount = 0;
      focusedIds: string[] = [];
      connected = true;
      ownerDocument: VDoc;

      constructor(doc: VDoc, tag = 'div', nodeType = 1) {
        this.ownerDocument = doc;
        this.localName = tag;
        this.nodeType = nodeType;
      }

      get isConnected(): boolean { return this.connected; }
      get firstChild(): VNode | null { return this.children[0] ?? null; }
      get firstElementChild(): VNode | null { return this.children.find(c => c.nodeType === 1) ?? null; }
      get nextElementSibling(): VNode | null {
        for (let c = this.nextSibling; c; c = c.nextSibling) if (c.nodeType === 1) return c;
        return null;
      }
      get scrollHeight(): number {
        let total = 0;
        for (const ch of this.children) {
          if (ch.nodeType !== 1) continue;
          if (ch.attrs.has('data-wv-spacer')) {
            total += parseFloat(ch.style.blockSize || '0') || 0;
          } else {
            total += ch.rowHeight;
          }
        }
        return total;
      }
      get scrollTop(): number {
        const maxS = Math.max(0, this.scrollHeight - this.clientHeight);
        if (this._scrollTop > maxS) this._scrollTop = maxS;
        return this._scrollTop;
      }
      set scrollTop(v: number) {
        const maxS = Math.max(0, this.scrollHeight - this.clientHeight);
        this._scrollTop = Math.max(0, Math.min(maxS, v));
      }
      get offsetHeight(): number { return Math.round(this.rowHeight); }
      getBoundingClientRect(): { height: number; top: number; left: number; bottom: number; right: number; width: number } {
        return { height: this.rowHeight, top: 0, left: 0, bottom: this.rowHeight, right: this.clientWidth, width: this.clientWidth };
      }
      getRootNode(): VDoc { return this.ownerDocument; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      contains(other: unknown): boolean {
        for (let c = other as VNode | null; c; c = c.parentNode) if (c === this) return true;
        return false;
      }
      querySelector(): null { return null; }
      closest(): null { return null; }
      focus(): void {
        this.focusCount++;
        const id = this.attrs.get('data-id');
        if (id && this.parentNode) this.parentNode.focusedIds.push(id);
      }
      scrollTo(arg: ScrollToOptions | number): void {
        const top = typeof arg === 'object' ? (arg.top ?? 0) : arg;
        this.scrollWriteCount++;
        this.scrollTop = top;
      }
      addEventListener(type: string, fn: EventListenerOrEventListenerObject, opt?: boolean | AddEventListenerOptions): void {
        const cap = typeof opt === 'boolean' ? opt : !!opt?.capture;
        let arr = this.listeners.get(type);
        if (!arr) this.listeners.set(type, arr = []);
        arr.push({ fn, cap });
      }
      removeEventListener(type: string, fn: EventListenerOrEventListenerObject, opt?: boolean | EventListenerOptions): void {
        const cap = typeof opt === 'boolean' ? opt : !!opt?.capture;
        const arr = this.listeners.get(type);
        if (!arr) return;
        const idx = arr.findIndex(x => x.fn === fn && x.cap === cap);
        if (idx >= 0) arr.splice(idx, 1);
      }
      dispatch(type: string, captureOnly?: boolean): void {
        const arr = (this.listeners.get(type) ?? []).slice();
        const ev = { type, target: this, clientX: 0 } as unknown as Event;
        for (const entry of arr) {
          if (captureOnly !== undefined && entry.cap !== captureOnly) continue;
          if (typeof entry.fn === 'function') entry.fn(ev);
          else entry.fn.handleEvent(ev);
        }
      }
      dispatchEvent(): boolean { return true; }
      private relink(): void {
        for (let i = 0; i < this.children.length; i++) {
          this.children[i].parentNode = this;
          this.children[i].parentElement = this;
          this.children[i].nextSibling = this.children[i + 1] ?? null;
        }
      }
      appendChild(node: VNode): VNode { return this.insertBefore(node, null); }
      insertBefore(node: VNode, ref: VNode | null): VNode {
        if (node.parentNode) node.parentNode.removeChild(node);
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, node);
        else this.children.push(node);
        this.relink();
        return node;
      }
      removeChild(node: VNode): VNode {
        const idx = this.children.indexOf(node);
        if (idx >= 0) this.children.splice(idx, 1);
        node.parentNode = null;
        node.parentElement = null;
        node.nextSibling = null;
        this.relink();
        return node;
      }
      remove(): void { this.parentNode?.removeChild(this); }
    }

    interface VDoc {
      nodeType: number;
      head: VNode;
      body: VNode;
      documentElement: VNode;
      defaultView: {
        innerHeight: number;
        innerWidth: number;
        addEventListener(): void;
        removeEventListener(): void;
        getComputedStyle(): { direction: string; scrollBehavior: string };
      };
      activeElement: null;
      querySelector(): null;
      createElement(tag: string): VNode;
    }

    try {
      const mockWin = {
        __webui: {},
        innerHeight: 600,
        innerWidth: 800,
        addEventListener() {},
        removeEventListener() {},
        getComputedStyle: () => ({ direction: 'ltr', scrollBehavior: 'auto' }),
      };
      class MockRO {
        targets = new Set<VNode>();
        cb: ResizeObserverCallback;
        constructor(cb: ResizeObserverCallback) {
          this.cb = cb;
          ros.push(this);
        }
        observe(el: Element): void { this.targets.add(el as unknown as VNode); }
        unobserve(el: Element): void { this.targets.delete(el as unknown as VNode); }
        disconnect(): void { this.targets.clear(); }
      }
      (globalThis as Record<string, unknown>).HTMLElement = VNode;
      (globalThis as Record<string, unknown>).window = mockWin;
      (globalThis as Record<string, unknown>).ResizeObserver = MockRO;
      (globalThis as Record<string, unknown>).requestAnimationFrame = (fn: FrameRequestCallback): number => {
        const id = nextRafId++;
        rafs.set(id, fn);
        return id;
      };
      (globalThis as Record<string, unknown>).cancelAnimationFrame = (id: number): void => {
        rafs.delete(id);
      };
      if (typeof globalThis.CustomEvent !== 'function') {
        (globalThis as Record<string, unknown>).CustomEvent = class {
          type: string;
          detail: unknown;
          constructor(type: string, init?: { detail?: unknown }) { this.type = type; this.detail = init?.detail; }
        };
      }

      await import('./virtual.js');
      const { aotVirtualEngine } = await import('./virtual-contract.js');
      assert.ok(aotVirtualEngine, 'virtual engine must register');

      type VStep =
        | { op: 'jump'; target: number; align: 'start' | 'end' | 'nearest' }
        | { op: 'deliverSlice'; start: number }
        | { op: 'extScroll'; top: number }
        | { op: 'scrollEv' }
        | { op: 'deliverRO'; rowH: number }
        | { op: 'raf' }
        | { op: 'finishRender' }
        | { op: 'userInput'; kind: 'wheel' | 'keydown' }
        | { op: 'disconnect' }
        | { op: 'reconnect' };

      const arbVStep: fc.Arbitrary<VStep> = fc.oneof(
        fc.record({
          op: fc.constant('jump' as const),
          target: fc.constantFrom(0, 10, 49, 120, 199),
          align: fc.constantFrom('start' as const, 'end' as const, 'nearest' as const),
        }),
        fc.record({ op: fc.constant('deliverSlice' as const), start: fc.constantFrom(0, 30, 100, 160) }),
        fc.record({ op: fc.constant('extScroll' as const), top: fc.constantFrom(0, 200, 900, 99999) }),
        fc.constant({ op: 'scrollEv' as const }),
        fc.record({ op: fc.constant('deliverRO' as const), rowH: fc.constantFrom(26, 26.25, 32, 48) }),
        fc.constant({ op: 'raf' as const }),
        fc.constant({ op: 'finishRender' as const }),
        fc.record({ op: fc.constant('userInput' as const), kind: fc.constantFrom('wheel' as const, 'keydown' as const) }),
        fc.constant({ op: 'disconnect' as const }),
        fc.constant({ op: 'reconnect' as const }),
      );

      const flushMicrotasks = async (): Promise<void> => {
        for (let i = 0; i < 20; i++) await Promise.resolve();
      };

      await fc.assert(
        fc.asyncProperty(fc.array(arbVStep, { minLength: 2, maxLength: 18 }), async steps => {
          rafs.clear();
          ros.length = 0;
          let curRowH = 26;
          const doc: VDoc = {
            nodeType: 9,
            head: null as unknown as VNode,
            body: null as unknown as VNode,
            documentElement: null as unknown as VNode,
            defaultView: mockWin,
            activeElement: null,
            querySelector: () => null,
            createElement: (tag: string) => {
              const n = new VNode(doc, tag, 1);
              n.rowHeight = curRowH;
              return n;
            },
          };
          doc.head = new VNode(doc, 'head');
          doc.body = new VNode(doc, 'body');
          doc.documentElement = new VNode(doc, 'html');
          (globalThis as Record<string, unknown>).document = doc;

          const host = new VNode(doc, 'fc-virtual-host') as VNode & Record<string, unknown>;
          const pane = new VNode(doc, 'div');
          const anchor = new VNode(doc, '#comment', 8);
          pane.appendChild(anchor);
          host.appendChild(pane);

          const total = 200;
          const mkSlice = (st: number, len: number) =>
            Array.from({ length: Math.min(len, total - st) }, (_, i) => ({ id: `r-${st + i}`, idx: st + i }));

          host.count = total;
          host.start = 0;
          host.rows = mkSlice(0, 40);
          let renderGateOpen = false;
          host.$whenRendered = (cb?: () => void) =>
            cb ? whenRendered(host as unknown as Element, undefined, cb) : whenRendered(host as unknown as Element);

          const leafSpec: AotLeafSpec = {
            m(item: unknown) {
              const el = doc.createElement('div');
              el.setAttribute('data-id', (item as { id: string }).id);
              el.rowHeight = curRowH;
              return { n: el as unknown as Element, v: item };
            },
            p(row: AotLeafRow, item: unknown) {
              row.v = item;
              (row.n as unknown as VNode).setAttribute('data-id', (item as { id: string }).id);
              (row.n as unknown as VNode).rowHeight = curRowH;
            },
            y() { return null; },
          };

          const rep = {
            f: 0 as const,
            b: leafSpec,
            k: (item: unknown) => (item as { id: string }).id,
            c: pane as unknown as ParentNode & Node,
            a: anchor as unknown as Comment,
            col: 'rows',
            rs: [] as AotLeafRow[],
            ks: [] as (string | number)[],
            nk: [] as (string | number)[],
            vp: { v: 1 as const, r: 0, m: 1 as const, rs: 32, sr: 0 as const, an: 0 as const, ck: 0 as const, fl: 1, ov: 6, ct: 'count', st: 'start' },
          };

          aotVirtualEngine.sync(host as unknown as AotHost, rep, host.rows as unknown[], true);

          interface JumpRec {
            id: number;
            targetId: string;
            invalidated: boolean;
            settled: boolean;
            result?: boolean;
          }
          const jumps: JumpRec[] = [];
          const invalidateAll = (): void => {
            for (const j of jumps) {
              if (!j.settled && !j.invalidated) j.invalidated = true;
            }
          };

          let nextJumpId = 1;
          let disconnected = false;

          const deliverRO = (): void => {
            for (const ro of ros) {
              const entries: ResizeObserverEntry[] = [];
              for (const t of ro.targets) {
                if (!t.connected || !t.parentNode) continue;
                t.rowHeight = curRowH;
                entries.push({
                  target: t as unknown as Element,
                  borderBoxSize: [{ blockSize: t.rowHeight, inlineSize: t.clientWidth }],
                  contentRect: { height: t.rowHeight, width: t.clientWidth },
                } as unknown as ResizeObserverEntry);
              }
              if (entries.length) ro.cb(entries, ro as unknown as ResizeObserver);
            }
          };

          for (const step of steps) {
            const focusedLenBefore = pane.focusedIds.length;
            switch (step.op) {
              case 'jump': {
                if (disconnected) break;
                invalidateAll();
                const id = nextJumpId++;
                const rec: JumpRec = { id, targetId: `r-${step.target}`, invalidated: false, settled: false };
                jumps.push(rec);
                if (!renderGateOpen) {
                  renderGateOpen = true;
                  queueRenderWork(host as unknown as Element, UPDATE_WORK);
                }
                void aotVirtualEngine
                  .scrollToIndex(host as unknown as AotHost, step.target, { align: step.align, behavior: 'instant', focus: true })
                  .then(ok => { rec.settled = true; rec.result = ok; });
                break;
              }
              case 'deliverSlice': {
                if (disconnected) break;
                host.start = step.start;
                host.rows = mkSlice(step.start, 45);
                aotVirtualEngine.sync(host as unknown as AotHost, rep, host.rows as unknown[], false);
                break;
              }
              case 'extScroll': {
                const prevTop = pane.scrollTop;
                pane.scrollTop = step.top;
                if (Math.abs(pane.scrollTop - prevTop) > 2) invalidateAll();
                break;
              }
              case 'scrollEv': {
                if (!disconnected) pane.dispatch('scroll');
                break;
              }
              case 'deliverRO': {
                curRowH = step.rowH;
                if (!disconnected) deliverRO();
                break;
              }
              case 'raf': {
                const first = rafs.entries().next();
                if (!first.done) {
                  const [id, fn] = first.value;
                  rafs.delete(id);
                  nowMs += 16;
                  fn(nowMs);
                }
                break;
              }
              case 'finishRender': {
                if (renderGateOpen) {
                  const hasLiveJump = jumps.some(j => !j.settled && !j.invalidated);
                  const writesBefore = pane.scrollWriteCount;
                  const focusBefore = pane.children.reduce((acc, c) => acc + c.focusCount, 0) + pane.focusCount;
                  renderGateOpen = false;
                  finishRenderWork(host as unknown as Element, UPDATE_WORK);
                  await flushMicrotasks();
                  if (!hasLiveJump) {
                    const focusAfter = pane.children.reduce((acc, c) => acc + c.focusCount, 0) + pane.focusCount;
                    assert.equal(pane.scrollWriteCount, writesBefore, 'stale jump must not write scrollTop on finishRender');
                    assert.equal(focusAfter, focusBefore, 'stale jump must not transfer focus on finishRender');
                  }
                }
                break;
              }
              case 'userInput': {
                if (disconnected) break;
                invalidateAll();
                pane.dispatch(step.kind, true);
                break;
              }
              case 'disconnect': {
                if (disconnected) break;
                disconnected = true;
                invalidateAll();
                host.connected = false;
                pane.connected = false;
                aotVirtualEngine.onDisconnect?.(host as unknown as AotHost);
                renderWork?.c(host as unknown as Element);
                break;
              }
              case 'reconnect': {
                if (!disconnected) break;
                disconnected = false;
                host.connected = true;
                pane.connected = true;
                aotVirtualEngine.onConnect?.(host as unknown as AotHost);
                break;
              }
            }
            await flushMicrotasks();
            assert.equal(Number.isFinite(pane.scrollTop) && pane.scrollTop >= 0, true, 'scrollTop must stay finite and non-negative');
            // Check invalidated generations after every generated step, including while a newer jump is live.
            const liveTargets = new Set(jumps.filter(j => !j.invalidated).map(j => j.targetId));
            for (let k = focusedLenBefore; k < pane.focusedIds.length; k++) {
              assert.equal(
                liveTargets.has(pane.focusedIds[k]),
                true,
                `superseded/invalidated jump focused stale target ${pane.focusedIds[k]}`,
              );
            }
            for (const j of jumps) {
              if (j.invalidated && j.settled) {
                assert.equal(j.result, false, `invalidated jump ${j.id} must resolve false`);
              }
            }
          }

          // Final drain: release any open render gate, deliver final slice, flush rAFs, and dispose.
          if (renderGateOpen) finishRenderWork(host as unknown as Element, UPDATE_WORK);
          if (!disconnected) {
            host.start = 0;
            host.rows = mkSlice(0, total);
            aotVirtualEngine.sync(host as unknown as AotHost, rep, host.rows as unknown[], false);
          }
          for (let i = 0; i < 8 && rafs.size > 0; i++) {
            const entries = [...rafs.entries()];
            rafs.clear();
            for (const [, fn] of entries) { nowMs += 16; fn(nowMs); }
            await flushMicrotasks();
          }
          await flushMicrotasks();

          // Every invalidated jump must have resolved false (never hung or reported success).
          for (const j of jumps) {
            if (j.invalidated) {
              assert.equal(j.settled, true, `invalidated jump ${j.id} must settle (never hang on disconnect/cancel)`);
              assert.equal(j.result, false, `invalidated jump ${j.id} must resolve false`);
            }
          }

          aotVirtualEngine.dispose(host as unknown as AotHost, rep, true);
          destroyRenderWork(host as unknown as Element);
          await flushMicrotasks();
          assert.equal(rafs.size, 0, 'dispose must cancel all pending virtualizer rAFs');
        }),
        { numRuns: 150, seed: 0x8410_beef },
      );
    } finally {
      Object.assign(globalThis, prevGlobal);
    }
  });

  test('symmetric component lifecycle state machine matches reference model across arbitrary interleavings', async () => {
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevHtml = (globalThis as { HTMLElement?: unknown }).HTMLElement;
    const prevEl = (globalThis as { Element?: unknown }).Element;
    if (typeof (globalThis as { HTMLElement?: unknown }).HTMLElement === 'undefined') {
      class StubElement {}
      class StubHTMLElement extends StubElement {}
      Object.defineProperty(globalThis, 'Element', { configurable: true, value: StubElement });
      Object.defineProperty(globalThis, 'HTMLElement', { configurable: true, value: StubHTMLElement });
    }
    const defs = new Map<string, CustomElementConstructor>();
    const elMod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lazyMod = await import('./lazy-hydration-contract.js');
    const prevReady = regMod.aotRuntimeReady;
    regMod.setAotRuntimeReady(true);
    lazyMod.registerLazyHydrationCoordinator({
      supportsLazyHydration: () => true,
      observe: () => {},
      observeStreamed: () => {},
      disconnect: () => {},
      isStreamedActivation: () => false,
    });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: { get: (t: string) => defs.get(t), define: (t: string, c: CustomElementConstructor) => { defs.set(t, c); } },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: {}, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return true; } },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: { readyState: 'complete', head: null, getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, removeEventListener() {} },
    });
    const noop = () => {};
    const mkSpec = (wp?: 1): AotComponentSpec => ({
      r: {
        h: { h: '' },
        m: () => ({ c: null, n: [], t: [], cd: [], rp: [], up: noop } as never),
        y: (_h: unknown, rt: unknown) => ({ c: rt, n: [], t: [], cd: [], rp: [], up: noop } as never),
        p: noop,
      },
      bs: [{ h: '' }],
      ...(wp ? { wp } : {}),
    });
    domMod._r1('fc-life-eager', mkSpec(), undefined, 'b1');
    domMod._r1('fc-life-lazy', mkSpec(1), undefined, 'b1');

    type Op =
      | 'connect'
      | 'disconnect'
      | 'insertBeforeMove'
      | 'moveBefore'
      | 'activateDeferred'
      | 'destroy'
      | 'readSignal'
      | 'drainMicrotasks'
      | 'setState';

    const arbOp = fc.constantFrom<Op>(
      'connect', 'disconnect', 'insertBeforeMove', 'moveBefore',
      'activateDeferred', 'destroy', 'readSignal', 'drainMicrotasks', 'setState',
    );

    try {
      class ModelEl extends elMod.WebUIElement {
        hydratedCalls = 0;
        mountCalls = 0;
        unmountCalls = 0;
        cleanupCalls = 0;
        moveCalls = 0;
        returnsCleanup = true;
        protected override hydratedCallback(): void { this.hydratedCalls++; }
        protected override mountedCallback(): void | (() => void) {
          this.mountCalls++;
          if (this.returnsCleanup) return () => { this.cleanupCalls++; };
        }
        protected override unmountedCallback(): void {
          this.unmountCalls++;
        }
        override connectedMoveCallback(): void {
          this.moveCalls++;
          super.connectedMoveCallback();
        }
      }
      ModelEl.define('fc-life-eager');
      class LazyModelEl extends ModelEl {}
      LazyModelEl.define('fc-life-lazy');

      await fc.assert(
        fc.asyncProperty(
          fc.boolean(),
          fc.boolean(),
          fc.array(arbOp, { minLength: 1, maxLength: 28 }),
          async (isLazy, returnsCleanup, ops) => {
            const Ctor = isLazy ? LazyModelEl : ModelEl;
            const tag = isLazy ? 'fc-life-lazy' : 'fc-life-eager';
            const el = Object.create(Ctor.prototype) as ModelEl & { _connected: boolean };
            el.hydratedCalls = el.mountCalls = el.unmountCalls = el.cleanupCalls = el.moveCalls = 0;
            el.returnsCleanup = returnsCleanup;
            el._connected = false;
            Object.defineProperties(el, {
              isConnected: {
                configurable: true,
                get() { return el._connected; },
                set(v: boolean) { el._connected = v; },
              },
              localName: { configurable: true, value: tag },
              shadowRoot: { configurable: true, value: null },
              firstChild: { configurable: true, value: { nodeType: 3 } as ChildNode },
              ownerDocument: { configurable: true, value: document },
              hasAttribute: { configurable: true, value: () => false },
              getAttribute: { configurable: true, value: () => null },
              getRootNode: { configurable: true, value: () => document },
              parentNode: { configurable: true, value: null },
              parentElement: { configurable: true, value: null },
              assignedSlot: { configurable: true, value: null },
            });

            // Reference model state
            let connected = false;
            let everHydrated = false;
            let mounted = false;
            let deferred = false;
            let authoredLive = false;
            let pendingDestroy = false;
            let expectedHydrated = 0;
            let expectedMount = 0;
            let expectedUnmount = 0;
            let expectedCleanup = 0;
            let expectedMove = 0;
            let liveSignal: AbortSignal | undefined;
            const retiredSignals: AbortSignal[] = [];

            const retireSignal = () => {
              if (liveSignal) {
                retiredSignals.push(liveSignal);
                liveSignal = undefined;
              }
            };
            const finishHydrate = () => {
              mounted = true;
              deferred = false;
              if (!everHydrated) {
                everHydrated = true;
                expectedHydrated = 1;
              }
              if (!authoredLive && connected) {
                authoredLive = true;
                expectedMount++;
              }
            };
            const assertInvariants = (step: string) => {
              assert.equal(el.hydratedCalls, expectedHydrated, `${step}: hydratedCalls`);
              assert.ok(el.hydratedCalls <= 1, `${step}: hydratedCallback must be at most once`);
              assert.equal(el.mountCalls, expectedMount, `${step}: mountCalls`);
              assert.equal(el.unmountCalls, expectedUnmount, `${step}: unmountCalls`);
              assert.equal(el.cleanupCalls, expectedCleanup, `${step}: cleanupCalls`);
              assert.equal(el.moveCalls, expectedMove, `${step}: moveCalls`);
              assert.equal(
                el.mountCalls - el.unmountCalls,
                authoredLive ? 1 : 0,
                `${step}: strict 1:1 mount/unmount pairing (${el.mountCalls} vs ${el.unmountCalls})`,
              );
              if (liveSignal) assert.equal(liveSignal.aborted, false, `${step}: live $signal must stay non-aborted`);
              for (const s of retiredSignals) assert.equal(s.aborted, true, `${step}: retired $signal must be aborted`);
              if (!connected) {
                assert.equal((el as unknown as { $as?: unknown }).$as, undefined, `${step}: no leaked $as while detached`);
              }
              if (!authoredLive) {
                assert.equal((el as unknown as { $cl?: unknown }).$cl, undefined, `${step}: no leaked $cl while inactive`);
              }
            };

            for (const op of ops) {
              switch (op) {
                case 'connect':
                  if (connected) break;
                  connected = true;
                  el._connected = true;
                  pendingDestroy = false;
                  el.connectedCallback();
                  if (deferred) {
                    // stays deferred until activateDeferred
                  } else if (mounted) {
                    if (!authoredLive) { authoredLive = true; expectedMount++; }
                  } else if (isLazy && !everHydrated) {
                    deferred = true;
                  } else {
                    finishHydrate();
                  }
                  break;
                case 'disconnect':
                  if (!connected) break;
                  connected = false;
                  el._connected = false;
                  el.disconnectedCallback();
                  retireSignal();
                  if (authoredLive) {
                    authoredLive = false;
                    if (returnsCleanup) expectedCleanup++;
                    expectedUnmount++;
                  }
                  if (mounted) pendingDestroy = true;
                  break;
                case 'insertBeforeMove':
                  if (!connected) break;
                  // Synchronous reparenting: isConnected remains true across disconnectedCallback -> connectedCallback
                  el.disconnectedCallback();
                  retireSignal();
                  if (authoredLive) {
                    authoredLive = false;
                    if (returnsCleanup) expectedCleanup++;
                    expectedUnmount++;
                  }
                  el.connectedCallback();
                  if (deferred) {
                    // stays deferred
                  } else if (mounted) {
                    if (!authoredLive) { authoredLive = true; expectedMount++; }
                  } else if (isLazy && !everHydrated) {
                    deferred = true;
                  } else {
                    finishHydrate();
                  }
                  break;
                case 'moveBefore':
                  if (!connected) break;
                  el.connectedMoveCallback();
                  expectedMove++;
                  break;
                case 'activateDeferred':
                  if (!connected || !deferred) break;
                  el[lazyMod.LAZY_HYDRATION_ACTIVATE](undefined);
                  finishHydrate();
                  break;
                case 'destroy':
                  el.$destroy();
                  retireSignal();
                  if (authoredLive) {
                    authoredLive = false;
                    if (returnsCleanup) expectedCleanup++;
                    expectedUnmount++;
                  }
                  mounted = false;
                  deferred = false;
                  pendingDestroy = false;
                  break;
                case 'readSignal': {
                  const sig = el.$signal;
                  if (!connected) {
                    assert.equal(sig.aborted, true, 'detached $signal must be pre-aborted');
                  } else if (authoredLive) {
                    if (liveSignal) assert.strictEqual(sig, liveSignal);
                    else liveSignal = sig;
                    assert.equal(sig.aborted, false);
                  } else {
                    // Connected while deferred (or after explicit $destroy while still connected): live AbortSignal
                    // is still aborted on next disconnect/$destroy.
                    if (liveSignal) assert.strictEqual(sig, liveSignal);
                    else liveSignal = sig;
                  }
                  break;
                }
                case 'drainMicrotasks':
                  await Promise.resolve();
                  await Promise.resolve();
                  if (pendingDestroy && !connected) {
                    mounted = false;
                    pendingDestroy = false;
                  }
                  break;
                case 'setState':
                  el.setState({ x: 1 });
                  break;
              }
              assertInvariants(op);
            }
            // Final cleanup
            el._connected = false;
            el.$destroy();
            await Promise.resolve();
            await Promise.resolve();
          },
        ),
        { numRuns: 150, seed: 0x7e57_5011 },
      );
    } finally {
      regMod.aotRegistry.delete('fc-life-eager');
      regMod.aotRegistry.delete('fc-life-lazy');
      regMod.setAotRuntimeReady(prevReady);
      lazyMod.__resetLazyHydrationContractForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      if (prevHtml === undefined) Reflect.deleteProperty(globalThis, 'HTMLElement');
      else Object.defineProperty(globalThis, 'HTMLElement', { configurable: true, value: prevHtml });
      if (prevEl === undefined) Reflect.deleteProperty(globalThis, 'Element');
      else Object.defineProperty(globalThis, 'Element', { configurable: true, value: prevEl });
    }
  });

  test('stateful fast-check global-listener lifecycle model preserves exact registration and zero detached delivery across <if>, <for>, virtual/sticky, lazy, failed mounts, and adoption', async () => {
    interface TargetEntry {
      type: string;
      listener: EventListenerObject;
      capture: boolean;
    }
    class ModelTarget {
      readonly regs: TargetEntry[] = [];
      addEventListener(type: string, listener: EventListenerObject, opts?: boolean | AddEventListenerOptions): void {
        const capture = typeof opts === 'boolean' ? opts : !!opts?.capture;
        if (!this.regs.some(r => r.type === type && r.listener === listener && r.capture === capture)) {
          this.regs.push({ type, listener, capture });
        }
      }
      removeEventListener(type: string, listener: EventListenerObject, opts?: boolean | AddEventListenerOptions): void {
        const capture = typeof opts === 'boolean' ? opts : !!opts?.capture;
        const idx = this.regs.findIndex(r => r.type === type && r.listener === listener && r.capture === capture);
        if (idx >= 0) this.regs.splice(idx, 1);
      }
      dispatch(type: string): void {
        const ev = { type } as Event;
        for (const r of [...this.regs]) if (r.type === type) r.listener.handleEvent(ev);
      }
    }
    class ModelDoc extends ModelTarget {
      defaultView: ModelTarget | null;
      readyState = 'complete';
      constructor(win: ModelTarget | null) { super(); this.defaultView = win; }
      getElementById(): null { return null; }
      createDocumentFragment(): unknown { return { nodeType: 11, firstChild: null, ownerDocument: this }; }
    }

    type GlobalOp =
      | { kind: 'connect' }
      | { kind: 'disconnect' }
      | { kind: 'drain' }
      | { kind: 'destroy' }
      | { kind: 'toggleCond' }
      | { kind: 'setRows'; count: number }
      | { kind: 'toggleSticky' }
      | { kind: 'completeLazy' }
      | { kind: 'failMount' }
      | { kind: 'adopt'; target: 0 | 1 | 2 };

    const arbGlobalOp: fc.Arbitrary<GlobalOp> = fc.oneof(
      fc.constant({ kind: 'connect' as const }),
      fc.constant({ kind: 'disconnect' as const }),
      fc.constant({ kind: 'drain' as const }),
      fc.constant({ kind: 'destroy' as const }),
      fc.constant({ kind: 'toggleCond' as const }),
      fc.record({ kind: fc.constant('setRows' as const), count: fc.integer({ min: 0, max: 3 }) }),
      fc.constant({ kind: 'toggleSticky' as const }),
      fc.constant({ kind: 'completeLazy' as const }),
      fc.constant({ kind: 'failMount' as const }),
      fc.record({ kind: fc.constant('adopt' as const), target: fc.constantFrom(0 as const, 1 as const, 2 as const) }),
    );

    const { _evs, _vw } = await import('./element/dom.js');
    const { _db, disposeView } = await import('./element/diff.js');
    const { AotElement } = await import('./element.js');
    const { aotVirtualEngine, setAotVirtualEngine } = await import('./virtual-contract.js');
    const prevVirtualEngine = aotVirtualEngine;
    const noopPatch = (): void => {};

    setAotVirtualEngine({
      hydrate: () => false,
      sync: () => false,
      scrollToIndex: async () => false,
      scrollToKey: async () => false,
      dispose(h, rep) {
        if (rep.f === 1) {
          if (rep.vst) { disposeView(h, rep.vst, false); rep.vst = undefined; }
          for (const child of rep.rs) if (child) disposeView(h, child, false);
        }
      },
    });
    try {
      await fc.assert(
        fc.asyncProperty(fc.array(arbGlobalOp, { minLength: 1, maxLength: 35 }), async ops => {
          const winA = new ModelTarget();
          const docA = new ModelDoc(winA);
          const winB = new ModelTarget();
          const docB = new ModelDoc(winB);
          const inertDoc = new ModelDoc(null);
          const docs = [docA, docB, inertDoc] as const;
          const wins = [winA, winB] as const;

          let delivered = 0;
          let currentDocIdx: 0 | 1 | 2 = 0;
          let connected = false;
          let rootView: AotView | null = null;
          const getRoot = (): AotView | null => rootView;
          let condView: AotView | undefined;
          let lazyView: AotView | undefined;
          let stickyView: AotView | undefined;
          let rowViews: AotView[] = [];

          const host = Object.create(AotElement.prototype) as InstanceType<typeof AotElement> & {
            onWin(): void;
            onDoc(): void;
          };
          const setConn = (v: boolean): void => {
            (host as unknown as { isConnected: boolean }).isConnected = v;
          };
          Object.defineProperty(host, 'ownerDocument', {
            configurable: true,
            get: () => docs[currentDocIdx],
          });
          setConn(false);
          host.onWin = () => { delivered++; };
          host.onDoc = () => { delivered++; };

          const mountRoot = (): void => {
            const rv = _vw(null, void 0, void 0, 0, 2, 1, noopPatch);
            _evs(host, rv, void 0, host, null, [-3, 'resize', 'onWin', 0, 2]);
            rv.rp[0] = {
              f: 1,
              b: { h: { h: '' }, m: () => rv, y: () => rv, p: noopPatch },
              iv: 'x',
              k: 0,
              c: null,
              a: null,
              o: rv,
              col: 'xs',
              rs: rowViews,
              ks: [],
              nk: [],
              vh: {},
            };
            rootView = rv;
            (host as unknown as { $r: AotView | null; $h: boolean }).$r = rv;
            (host as unknown as { $h: boolean }).$h = true;
          };

          const clearChildRefs = (): void => {
            rootView = null;
            condView = undefined;
            lazyView = undefined;
            stickyView = undefined;
            rowViews = [];
          };

          for (const op of ops) {
            const rv = getRoot();
            switch (op.kind) {
              case 'connect':
                if (!connected) {
                  connected = true;
                  setConn(true);
                  if (!rv) mountRoot();
                  else host.connectedCallback();
                }
                break;
              case 'disconnect':
                if (connected) {
                  connected = false;
                  setConn(false);
                  host.disconnectedCallback();
                }
                break;
              case 'drain':
                await Promise.resolve();
                await Promise.resolve();
                if (!(host as unknown as { $r: AotView | null }).$r) clearChildRefs();
                break;
              case 'destroy':
                connected = false;
                setConn(false);
                host.$destroy();
                clearChildRefs();
                break;
              case 'toggleCond':
                if (connected && rv) {
                  if (condView) {
                    disposeView(host, condView, false);
                    rv.cd[0] = undefined;
                    condView = undefined;
                  } else {
                    condView = _vw(null, void 0, rv, 0, 0, 0, noopPatch);
                    _evs(host, condView, void 0, host, null, [-2, 'keydown', 'onDoc', 0, 1]);
                    rv.cd[0] = condView;
                  }
                }
                break;
              case 'setRows':
                if (connected && rv && rv.rp[0]?.f === 1) {
                  while (rowViews.length > op.count) {
                    disposeView(host, rowViews.pop()!, false);
                  }
                  while (rowViews.length < op.count) {
                    const row = _vw(null, void 0, rv, 0, 0, 0, noopPatch);
                    _evs(host, row, void 0, host, null, [-3, 'resize', 'onWin', 0, 0]);
                    rowViews.push(row);
                  }
                }
                break;
              case 'toggleSticky':
                if (connected && rv && rv.rp[0]?.f === 1) {
                  if (stickyView) {
                    disposeView(host, stickyView, false);
                    stickyView = undefined;
                  } else {
                    stickyView = _vw(null, void 0, rv, 0, 0, 0, noopPatch);
                    _evs(host, stickyView, void 0, host, null, [-2, 'keydown', 'onDoc', 0, 0]);
                  }
                  rv.rp[0].vst = stickyView;
                }
                break;
              case 'completeLazy':
                if (connected && rv && !lazyView) {
                  const lzSpec = _db(0, 0, [0, 0, 0, 0, 0, 0, 0, [-2, 'keydown', 'onDoc', 0, 0]]);
                  lazyView = lzSpec.y(host, host as unknown as Node, void 0);
                  rv.cd[1] = lazyView;
                }
                break;
              case 'failMount':
                if (connected) {
                  const boomSpec = _db(0, 0, [0, 0, 0, 0, 0, 0, 0, [-3, 'resize', 'onWin', 0, 0, -2, 'keydown', 'onDoc', 0, 0]]);
                  boomSpec.p = () => { throw new Error('model-mount-fail'); };
                  try { boomSpec.m(host, void 0, void 0, null); } catch { /* expected */ }
                }
                break;
              case 'adopt':
                currentDocIdx = op.target;
                if (connected && rv) {
                  host.disconnectedCallback();
                  host.connectedCallback();
                }
                break;
            }

            // Expected live binding counts.
            const liveRoot = getRoot();
            const liveWin: number = connected && liveRoot ? 1 + rowViews.length : 0;
            const liveDoc: number = connected && liveRoot
              ? (condView ? 1 : 0) + (lazyView ? 1 : 0) + (stickyView ? 1 : 0)
              : 0;
            const curDoc: ModelDoc = docs[currentDocIdx];
            const curWin: ModelTarget | null = curDoc.defaultView;

            // Invariant 1: exact registration counts on current targets and 0 on all stale targets.
            for (const d of docs) {
              assert.equal(d.regs.length, d === curDoc ? liveDoc : 0, `unexpected doc registrations on op ${op.kind}`);
            }
            for (const w of wins) {
              assert.equal(w.regs.length, w === curWin ? liveWin : 0, `unexpected win registrations on op ${op.kind}`);
            }

            // Invariant 2: dispatching on all windows/documents yields 0 while disconnected/disposed
            // and exact live counts while connected.
            delivered = 0;
            for (const w of wins) w.dispatch('resize');
            for (const d of docs) d.dispatch('keydown');
            const expectedDeliveries = (curWin ? liveWin : 0) + liveDoc;
            assert.equal(delivered, expectedDeliveries, `delivery mismatch on op ${op.kind}`);
          }

          // Clean teardown leaves zero registrations anywhere.
          host.$destroy();
          for (const d of docs) assert.equal(d.regs.length, 0);
          for (const w of wins) assert.equal(w.regs.length, 0);
          assert.equal(host.$g, undefined);
        }),
        { numRuns: 150, seed: 0x910b_a1e5 },
      );
    } finally {
      setAotVirtualEngine(prevVirtualEngine as NonNullable<typeof prevVirtualEngine>);
    }
  });
});
