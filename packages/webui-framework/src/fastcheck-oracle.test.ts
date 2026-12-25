// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import fc from 'fast-check';
import { createRepeatKeyState, dotWalk, syncRepeat } from './element/diff.js';
import type { RepeatBinding, RepeatHost, ScopeFrame, TemplateInstance } from './element/types.js';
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
      | { op: 'destroy'; who: 0 | 1 };

    const arbStep: fc.Arbitrary<Step> = fc.oneof(
      fc.record({ op: fc.constant('queue' as const), who: fc.constantFrom(0 as const, 1 as const), mode: fc.constantFrom('sched' as const, 'gate' as const) }),
      fc.record({ op: fc.constant('wait' as const), who: fc.constantFrom(0 as const, 1 as const), cb: fc.boolean() }),
      fc.record({ op: fc.constant('flush' as const), who: fc.constantFrom(0 as const, 1 as const), fail: fc.boolean() }),
      fc.record({ op: fc.constant('finishGate' as const), who: fc.constantFrom(0 as const, 1 as const) }),
      fc.record({ op: fc.constant('disconnect' as const), who: fc.constantFrom(0 as const, 1 as const), reconnect: fc.boolean() }),
      fc.record({ op: fc.constant('destroy' as const), who: fc.constantFrom(0 as const, 1 as const) }),
    );

    await fc.assert(
      fc.asyncProperty(fc.array(arbStep, { minLength: 1, maxLength: 18 }), async steps => {
        const parent = new ModelHost();
        const child = new ModelHost();
        child.parent = parent;
        const hosts: [ModelHost, ModelHost] = [parent, child];
        const settled: Array<{ cb: boolean; state: 'pending' | 'ok' | 'err'; value?: unknown }> = [];

        for (const step of steps) {
          const h = hosts[step.who];
          switch (step.op) {
            case 'queue':
              if (!h.connected) break;
              if (step.mode === 'sched') enqueueRender(h);
              else queueRenderWork(h, UPDATE_WORK);
              break;
            case 'wait': {
              const rec: { cb: boolean; state: 'pending' | 'ok' | 'err'; value?: unknown } = {
                cb: step.cb,
                state: 'pending',
              };
              settled.push(rec);
              const p = step.cb ? whenRendered(h, undefined, () => 'cb-ok') : whenRendered(h);
              void p.then(
                v => { rec.state = 'ok'; rec.value = v; },
                e => { rec.state = 'err'; rec.value = e; },
              );
              break;
            }
            case 'flush':
              h.shouldThrow = step.fail;
              try { flushRender(h); } catch { /* expected when step.fail */ }
              h.shouldThrow = false;
              break;
            case 'finishGate':
              finishRenderWork(h, UPDATE_WORK);
              break;
            case 'disconnect':
              h.connected = step.reconnect;
              renderWork?.c(h);
              break;
            case 'destroy':
              h.connected = false;
              destroyRenderWork(h);
              break;
          }
        }

        // Drain all remaining work on both hosts so every non-abandoned wait settles.
        for (const h of hosts) {
          h.shouldThrow = false;
          try { flushRender(h); } catch { /* ignore */ }
          finishRenderWork(h, UPDATE_WORK);
        }
        await Promise.resolve();
        await Promise.resolve();
        await new Promise(resolve => setTimeout(resolve, 0));

        // Callback waits must ALWAYS settle (either 'cb-ok', undefined on cancellation, or rejected on throw).
        for (const rec of settled) {
          if (rec.cb) {
            assert.notEqual(rec.state, 'pending', 'callback wait must never hang after work drains');
            if (rec.state === 'ok') {
              assert.ok(rec.value === 'cb-ok' || rec.value === undefined);
            }
          }
        }
        // Observer must retire cleanly once all work has drained.
        assert.equal(observingRender, false, 'observer must retire with zero leaked state');
      }),
      { numRuns: 100, seed: 0x7e57_5010 },
    );
  });
});
