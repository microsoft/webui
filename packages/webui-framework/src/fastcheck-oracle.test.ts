// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import fc from 'fast-check';
import type { AotComponentSpec, AotHost, AotView } from './aot-types.js';
import { createRepeatKeyState, dotWalk, syncRepeat } from './element/diff.js';
import type { RepeatBinding, RepeatHost, ScopeFrame, TemplateInstance } from './element/types.js';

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

  test('keyed syncRepeat preserves exact order, surviving identity, and zero leaked instances across random mutations', () => {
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
      fc.property(fc.array(arbOp, { minLength: 1, maxLength: 40 }), ops => {
        // Minimal in-memory DOM container to verify exact node sequence & zero leaks.
        interface FakeNode {
          parentNode: FakeContainer | null;
          nextSibling: FakeNode | null;
          id: number;
          owner?: TemplateInstance;
        }
        interface FakeContainer {
          children: FakeNode[];
          insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode;
          removeChild(node: FakeNode): FakeNode;
        }

        const relink = (c: FakeContainer): void => {
          for (let i = 0; i < c.children.length; i++) {
            c.children[i].parentNode = c;
            c.children[i].nextSibling = c.children[i + 1] ?? null;
          }
        };
        const container: FakeContainer = {
          children: [],
          insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode {
            const existing = this.children.indexOf(node);
            if (existing >= 0) this.children.splice(existing, 1);
            const target = ref ? this.children.indexOf(ref) : -1;
            if (target >= 0) this.children.splice(target, 0, node);
            else this.children.push(node);
            relink(this);
            return node;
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
        const anchor: FakeNode = { parentNode: container, nextSibling: null, id: 0 };
        container.children.push(anchor);
        relink(container);

        let items: KeyedItem[] = [];
        const liveInstances = new Set<TemplateInstance>();

        const host: RepeatHost = {
          $resolveValue: () => items,
          $hasStateRoot: () => true,
          $createBlockInstance: (_blockIndex: number, scope?: ScopeFrame) => {
            const node: FakeNode = { parentNode: null, nextSibling: null, id: nextNodeId++ };
            const inst: TemplateInstance = {
              meta: { h: '' },
              container: container as unknown as ParentNode & Node,
              nodes: [node as unknown as Node],
              targets: [],
              conds: [],
              repeats: [],
              scope,
            };
            node.owner = inst;
            liveInstances.add(inst);
            return inst;
          },
          $updateInstance: () => {},
          $removeInstance: (inst: TemplateInstance) => {
            liveInstances.delete(inst);
            for (const n of inst.nodes) {
              container.removeChild(n as unknown as FakeNode);
            }
          },
          $changeStructure: () => {},
          $insertInstanceBefore: (ref: Node | null, _parent: ParentNode & Node, inst: TemplateInstance) => {
            for (const n of inst.nodes) {
              container.insertBefore(n as unknown as FakeNode, ref as unknown as FakeNode | null);
            }
          },
        };

        const rootInstance: TemplateInstance = {
          meta: { h: '' },
          container: container as unknown as ParentNode & Node,
          nodes: [],
          targets: [],
          conds: [],
          repeats: [],
        };

        const keyState = createRepeatKeyState('id');
        keyState.warned = true; // Duplicate-key fallback is intentionally exercised by arbitrary inputs.
        const repeat: RepeatBinding = {
          collection: 'items',
          itemVar: 'item',
          blockIndex: 0,
          container: container as unknown as ParentNode & Node,
          start: anchor as unknown as Comment,
          owner: rootInstance,
          instances: [],
          keyState,
        };

        for (const op of ops) {
          // Track unique-key identity map before mutation to verify surviving unique rows keep identity.
          const prevUniqueKeys = new Set(items.map(i => i.id)).size === items.length;
          const prevByKey = new Map<string, TemplateInstance>();
          if (prevUniqueKeys) {
            for (let i = 0; i < items.length; i++) {
              prevByKey.set(items[i].id, repeat.instances[i]);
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

          syncRepeat(host, repeat, undefined);

          // 1. Exact count and zero leaked instances.
          assert.equal(repeat.instances.length, items.length);
          assert.equal(liveInstances.size, items.length);
          assert.equal(container.children.length, items.length + 1);
          assert.equal(container.children[0], anchor);

          // 2. Exact DOM child order matches `items` and `repeat.instances`.
          for (let i = 0; i < items.length; i++) {
            const inst = repeat.instances[i];
            assert.equal(inst.scope?.value, items[i]);
            assert.equal(container.children[i + 1].owner, inst);
          }

          // 3. When both previous and next collections have unique keys, every surviving key
          //    must retain its exact TemplateInstance identity (`===`).
          const nextUniqueKeys = new Set(items.map(i => i.id)).size === items.length;
          if (prevUniqueKeys && nextUniqueKeys) {
            for (let i = 0; i < items.length; i++) {
              const prev = prevByKey.get(items[i].id);
              if (prev) {
                assert.equal(repeat.instances[i], prev, `surviving key ${items[i].id} lost identity`);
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

      const { AotElement, registerAotTemplates, startRuntime } = await import('./aot-element.js');
      const { _pt, _vw } = await import('./aot-dom.js');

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
    } finally {
      Object.assign(globalThis, prevGlobal);
    }
  });
});
