// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

import {
  createRepeatKeyState,
  clearRepeatKeyState,
  dotWalk,
  findRootRepeat,
  lastInstanceNode,
  lastRepeatNode,
  moveInstanceBefore,
  seedHydratedRepeatKeys,
  syncRepeat,
} from './diff.js';
import type {
  RepeatBinding,
  RepeatHost,
  ScopeFrame,
  TemplateInstance,
} from './types.js';

test('repeat identity cleanup reuses its arrays and map without changing key policy', () => {
  const state = createRepeatKeyState('id');
  assert.equal(state.d, false);
  const keys = state.keys;
  const next = state.nextKeys;
  const map = state.map;
  keys.push('old');
  next.push('next');
  map.set('old', 0);
  state.warned = true;
  state.d = true;
  clearRepeatKeyState(state);
  assert.equal(state.keys, keys);
  assert.equal(state.nextKeys, next);
  assert.equal(state.map, map);
  assert.equal(keys.length, 0);
  assert.equal(next.length, 0);
  assert.equal(map.size, 0);
  assert.equal(state.path, 'id');
  assert.equal(state.warned, true);
  assert.equal(state.d, false);
});

describe('dotWalk (allocation-free dotted path)', () => {
  test('resolves a single-segment path', () => {
    assert.equal(dotWalk({ name: 'A' }, 'name', 0), 'A');
  });

  test('resolves a multi-segment nested path', () => {
    const item = { user: { address: { city: 'Seattle' } } };
    assert.equal(dotWalk(item, 'user.address.city', 0), 'Seattle');
  });

  test('returns undefined for a missing intermediate segment', () => {
    assert.equal(dotWalk({ user: null }, 'user.name', 0), undefined);
  });

  test('returns undefined for a missing leaf', () => {
    assert.equal(dotWalk({ user: {} }, 'user.name', 0), undefined);
  });

  test('handles numeric-like keys', () => {
    assert.equal(dotWalk({ '0': 'first' }, '0', 0), 'first');
  });

  test('reads string length as UTF-8 bytes without exposing other string properties', () => {
    assert.equal(dotWalk({ title: 'A\u{1F642}' }, 'title.length', 0), 5);
    assert.equal(dotWalk('\u{E9}\u{20AC}', 'length', 0), 5);
    assert.equal(dotWalk('\uD800x\uDC00', 'item.length', 5), 7);
    assert.equal(dotWalk('Name', 'length', 0), 4);
    assert.equal(dotWalk('', 'length', 0), 0);
    assert.equal(dotWalk('abc', 'length.extra', 0), undefined);
    assert.equal(dotWalk('abc', '0', 0), undefined);
  });

  test('walks from a start offset (skips the scope-var prefix)', () => {
    // Simulates resolving `item.name` against the `item` scope variable.
    assert.equal(dotWalk({ name: 'A' }, 'item.name', 5), 'A');
  });

  test('walks pre-split segment arrays directly without slicing', () => {
    const item = { user: { address: { city: 'Seattle' }, title: 'A\u{1F642}' } };
    assert.equal(dotWalk(item, ['user', 'address', 'city'], 0), 'Seattle');
    assert.equal(dotWalk(item.user, ['item', 'address', 'city'], 1), 'Seattle');
    assert.equal(dotWalk(item, ['user', 'title', 'length'], 0), 5);
    assert.equal(dotWalk(item, ['user', 'missing', 'x'], 0), undefined);
    assert.equal(dotWalk(item, ['user', 'address', 'city'], 0, true), true);
    assert.equal(dotWalk(item, ['user', 'address', 'zip'], 0, true), false);
    assert.equal(dotWalk('abc', ['length'], 0), 3);
    assert.equal(dotWalk('abc', ['length', 'extra'], 0), undefined);
  });
});

function emptyInstance(): TemplateInstance {
  return {
    meta: { h: '' },
    container: null,
    nodes: [],
    targets: [],
    conds: [],
    repeats: [],
  };
}

function itemInstance(value: unknown): TemplateInstance {
  const instance = emptyInstance();
  instance.scope = { name: 'item', value, known: true };
  return instance;
}

function repeatHost(
  items: unknown[],
  created: TemplateInstance[],
  updated: TemplateInstance[],
  removed: TemplateInstance[],
  inserted: TemplateInstance[],
): RepeatHost {
  return {
    $resolveValue: () => items,
    $hasStateRoot: () => true,
    $createBlockInstance: (
      _blockIndex: number,
      scope?: ScopeFrame,
      parent?: TemplateInstance,
      _container?: ParentNode & Node,
    ) => {
      const instance = emptyInstance();
      instance.scope = scope;
      instance.parent = parent;
      created.push(instance);
      return instance;
    },
    $updateInstance: (instance: TemplateInstance) => {
      updated.push(instance);
    },
    $removeInstance: (instance: TemplateInstance) => {
      removed.push(instance);
    },
    $changeStructure: () => {},
    $insertInstanceBefore: (
      _ref: Node | null,
      _container: ParentNode & Node,
      instance: TemplateInstance,
    ) => {
      inserted.push(instance);
    },
  };
}

function repeatBinding(
  items: unknown[],
  instances: TemplateInstance[],
): RepeatBinding {
  return {
    collection: 'items',
    itemVar: 'item',
    blockIndex: 0,
    container: { childNodes: [] } as unknown as ParentNode & Node,
    start: null,
    owner: emptyInstance(),
    instances: items.map((_value, index) => instances[index]),
    synced: true,
  };
}

function keyedRepeatBinding(
  items: unknown[],
  instances: TemplateInstance[],
  path: string,
  keys: Array<string | number>,
): RepeatBinding {
  const repeat = repeatBinding(items, instances);
  const keyState = createRepeatKeyState(path);
  keyState.keys = keys;
  repeat.keyState = keyState;
  return repeat;
}

describe('syncRepeat', () => {
  test('stable keyed rows re-read mutated values without uniqueness maps or placement checks', t => {
    const items = [{ id: 'a', value: 1 }, { id: 'b', value: 2 }];
    const instances = items.map(itemInstance);
    const repeat = keyedRepeatBinding(items, instances, 'id', ['a', 'b']);
    const updated: TemplateInstance[] = [];
    const inserted: TemplateInstance[] = [];
    const host = repeatHost(items, [], updated, [], inserted);
    const writes = t.mock.method(repeat.keyState!.map, 'set');
    items[0].value = 3;
    syncRepeat(host, repeat);
    assert.deepEqual(updated, instances);
    assert.equal(instances[0].scope?.value, items[0]);
    assert.equal(writes.mock.callCount(), 0);
    assert.deepEqual(inserted, []);

    items.push({ id: 'c', value: 4 });
    syncRepeat(host, repeat);
    assert.equal(inserted.length, 1, 'only a new tail needs placement');
    items[1].id = 'a';
    const warn = t.mock.method(console, 'warn', () => {});
    syncRepeat(host, repeat);
    assert.equal(warn.mock.callCount(), 1);
    assert.deepEqual(repeat.keyState!.keys, [], 'in-place duplicate keys lose identity');
    items[1].id = 'b';
    syncRepeat(host, repeat);
    assert.deepEqual(repeat.keyState!.keys, ['a', 'b', 'c']);
  });

  test('reuses entries by position when item attributes are duplicated', () => {
    const oldItems = [
      { label: 'one', className: 'same' },
      { label: 'two', className: 'same' },
      { label: 'three', className: 'same' },
    ];
    const newItems = [
      { label: 'updated-one', className: 'same' },
      { label: 'updated-two', className: 'same' },
    ];
    const oldInstances = oldItems.map(itemInstance);
    const created: TemplateInstance[] = [];
    const updated: TemplateInstance[] = [];
    const removed: TemplateInstance[] = [];
    const inserted: TemplateInstance[] = [];
    const repeat = repeatBinding(oldItems, oldInstances);
    const host = repeatHost(
      newItems,
      created,
      updated,
      removed,
      inserted,
    );

    syncRepeat(host, repeat);

    assert.deepEqual(created, []);
    assert.deepEqual(updated, oldInstances.slice(0, 2));
    assert.deepEqual(removed, [oldInstances[2]]);
    assert.deepEqual(inserted, []);
    assert.equal(repeat.instances.length, 2);
    assert.equal(repeat.instances[0], oldInstances[0]);
    assert.equal(repeat.instances[1], oldInstances[1]);
    assert.equal(oldInstances[0].scope?.value, newItems[0]);
    assert.equal(oldInstances[1].scope?.value, newItems[1]);
  });

  test('appends only the new positional tail', () => {
    const firstItem = { label: 'one' };
    const firstInstance = itemInstance(firstItem);
    const newItems = [firstItem, { label: 'two' }, { label: 'three' }];
    const created: TemplateInstance[] = [];
    const updated: TemplateInstance[] = [];
    const removed: TemplateInstance[] = [];
    const inserted: TemplateInstance[] = [];
    const repeat = repeatBinding([firstItem], [firstInstance]);
    const host = repeatHost(
      newItems,
      created,
      updated,
      removed,
      inserted,
    );

    syncRepeat(host, repeat);

    assert.deepEqual(updated, [firstInstance]);
    assert.deepEqual(removed, []);
    assert.equal(repeat.instances.length, 3);
    assert.equal(repeat.instances[0], firstInstance);
    assert.deepEqual(repeat.instances.slice(1), created);
    assert.deepEqual(inserted, created);
    assert.equal(created[0].scope?.value, newItems[1]);
    assert.equal(created[1].scope?.value, newItems[2]);
  });

  test('moves established explicit keys with their instances', () => {
    const oldItems = [{ id: 1 }, { id: 2 }, { id: 3 }];
    const newItems = [{ id: 3 }, { id: 1 }, { id: 2 }];
    const oldInstances = oldItems.map(itemInstance);
    const created: TemplateInstance[] = [];
    const updated: TemplateInstance[] = [];
    const removed: TemplateInstance[] = [];
    const inserted: TemplateInstance[] = [];
    const repeat = keyedRepeatBinding(oldItems, oldInstances, 'id', [1, 2, 3]);
    const host = repeatHost(
      newItems,
      created,
      updated,
      removed,
      inserted,
    );

    syncRepeat(host, repeat);

    assert.deepEqual(repeat.instances, [
      oldInstances[2],
      oldInstances[0],
      oldInstances[1],
    ]);
    assert.deepEqual(inserted, [oldInstances[2]], 'LIS keeps 1 and 2 stationary; only 3 moves');
    assert.deepEqual(updated, repeat.instances);
    assert.deepEqual(created, []);
    assert.deepEqual(removed, []);
    assert.deepEqual(repeat.keyState?.keys, [3, 1, 2]);
    assert.equal(oldInstances[2].scope?.value, newItems[0]);
  });

  test('uses the positional fast path when explicit key order is stable', () => {
    const oldItems = [{ id: 'a', label: 'old' }, { id: 'b', label: 'old' }];
    const newItems = [{ id: 'a', label: 'new' }, { id: 'b', label: 'new' }];
    const oldInstances = oldItems.map(itemInstance);
    const created: TemplateInstance[] = [];
    const updated: TemplateInstance[] = [];
    const removed: TemplateInstance[] = [];
    const inserted: TemplateInstance[] = [];
    const repeat = keyedRepeatBinding(
      oldItems,
      oldInstances,
      'id',
      ['a', 'b'],
    );
    const instances = repeat.instances;
    const host = repeatHost(
      newItems,
      created,
      updated,
      removed,
      inserted,
    );

    syncRepeat(host, repeat);

    assert.deepEqual(repeat.instances, oldInstances);
    assert.deepEqual(updated, oldInstances);
    assert.deepEqual(created, []);
    assert.deepEqual(removed, []);
    assert.equal(repeat.instances, instances);
  });

  test('reuses surviving keys and replaces removed keys', () => {
    const oldItems = [{ id: 1 }, { id: 2 }];
    const newItems = [{ id: 1 }, { id: 3 }];
    const oldInstances = oldItems.map(itemInstance);
    const created: TemplateInstance[] = [];
    const updated: TemplateInstance[] = [];
    const removed: TemplateInstance[] = [];
    const inserted: TemplateInstance[] = [];
    const repeat = keyedRepeatBinding(oldItems, oldInstances, 'id', [1, 2]);
    const host = repeatHost(
      newItems,
      created,
      updated,
      removed,
      inserted,
    );

    syncRepeat(host, repeat);

    assert.equal(repeat.instances[0], oldInstances[0]);
    assert.equal(repeat.instances[1], created[0]);
    assert.deepEqual(updated, [oldInstances[0]]);
    assert.deepEqual(removed, [oldInstances[1]]);
    assert.deepEqual(repeat.keyState?.keys, [1, 3]);
  });

  test('falls back safely on duplicate keys and re-establishes identity', () => {
    const oldItems = [{ id: 1 }, { id: 2 }];
    const duplicateItems = [{ id: 3 }, { id: 3 }];
    const oldInstances = oldItems.map(itemInstance);
    const created: TemplateInstance[] = [];
    const updated: TemplateInstance[] = [];
    const removed: TemplateInstance[] = [];
    const inserted: TemplateInstance[] = [];
    const repeat = keyedRepeatBinding(oldItems, oldInstances, 'id', [1, 2]);
    let currentItems = duplicateItems;
    const host = repeatHost(
      currentItems,
      created,
      updated,
      removed,
      inserted,
    );
    host.$resolveValue = () => currentItems;
    const originalWarn = console.warn;
    let warningCount = 0;
    console.warn = () => {
      warningCount += 1;
    };

    try {
      syncRepeat(host, repeat);
      assert.deepEqual(repeat.instances, oldInstances);
      assert.deepEqual(repeat.keyState?.keys, []);
      assert.equal(warningCount, 1);

      currentItems = [{ id: 4 }, { id: 5 }];
      syncRepeat(host, repeat);
      assert.deepEqual(repeat.keyState?.keys, [4, 5]);

      currentItems = [{ id: 5 }, { id: 4 }];
      updated.length = 0;
      syncRepeat(host, repeat);
      assert.deepEqual(repeat.instances, [oldInstances[1], oldInstances[0]]);
      assert.equal(warningCount, 1);

      // A throwing row update during a same-length duplicate-key fallback must
      // still have cleared key identity so the next valid update (even with the
      // previous valid keys reversed) reuses rows by position instead of moving
      // them by stale keys.
      const baseUpdate = host.$updateInstance;
      let throwOnce = true;
      host.$updateInstance = (instance, requireKnown, root) => {
        if (throwOnce) {
          throwOnce = false;
          throw new Error('row update failed');
        }
        baseUpdate(instance, requireKnown, root);
      };
      currentItems = [{ id: 6 }, { id: 6 }];
      assert.throws(() => syncRepeat(host, repeat), /row update failed/);
      assert.deepEqual(repeat.keyState?.keys, []);
      assert.equal(repeat.instances[0].scope?.u, 1);

      inserted.length = 0;
      updated.length = 0;
      currentItems = [{ id: 4 }, { id: 5 }];
      syncRepeat(host, repeat);
      assert.deepEqual(repeat.instances, [oldInstances[1], oldInstances[0]]);
      assert.deepEqual(inserted, []);
      assert.deepEqual(updated, [oldInstances[1], oldInstances[0]]);
      assert.deepEqual(repeat.keyState?.keys, [4, 5]);
      assert.equal(repeat.instances[0].scope?.u, 0);
      assert.equal(repeat.instances[1].scope?.u, 0);

      currentItems = [{ id: 5 }, { id: 4 }];
      syncRepeat(host, repeat);
      assert.deepEqual(repeat.instances, [oldInstances[0], oldInstances[1]]);
      assert.deepEqual(repeat.keyState?.keys, [5, 4]);
    } finally {
      console.warn = originalWarn;
    }
  });

  test('supports primitive item keys without a property path', () => {
    const oldItems = ['a', 'b'];
    const newItems = ['b', 'a'];
    const oldInstances = oldItems.map(itemInstance);
    const repeat = keyedRepeatBinding(oldItems, oldInstances, '', oldItems);
    const host = repeatHost(newItems, [], [], [], []);

    syncRepeat(host, repeat);

    assert.deepEqual(repeat.instances, [oldInstances[1], oldInstances[0]]);
    assert.deepEqual(repeat.keyState?.keys, newItems);
  });

  test('seeds SSR identity from bootstrap collection order', () => {
    const items = [{ id: 1 }, { id: 2 }];
    const instances = items.map(itemInstance);
    const repeat = repeatBinding(items, instances);
    repeat.keyState = createRepeatKeyState('id');

    seedHydratedRepeatKeys(repeat, items);

    assert.deepEqual(repeat.keyState.keys, [1, 2]);
  });

  test('does not seed SSR identity when marker and data counts disagree', () => {
    const items = [{ id: 1 }, { id: 2 }];
    const instances = [itemInstance(items[0])];
    const repeat = repeatBinding(items.slice(0, 1), instances);
    repeat.keyState = createRepeatKeyState('id');

    seedHydratedRepeatKeys(repeat, items);

    assert.deepEqual(repeat.keyState.keys, []);
  });
});

interface LinkedNode {
  nodeType: number;
  label: string;
  parentNode: LinkedContainer | null;
  nextSibling: LinkedNode | null;
}

class LinkedContainer {
  childNodes: LinkedNode[] = [];
  existingMoves = 0;
  newInserts = 0;

  get firstChild(): LinkedNode | null {
    return this.childNodes[0] ?? null;
  }

  private relink(): void {
    for (let i = 0; i < this.childNodes.length; i++) {
      this.childNodes[i].parentNode = this;
      this.childNodes[i].nextSibling = this.childNodes[i + 1] ?? null;
    }
  }

  insertBefore(node: LinkedNode, ref: LinkedNode | null): LinkedNode {
    if (node.parentNode === this) {
      this.existingMoves += 1;
      const oldIdx = this.childNodes.indexOf(node);
      if (oldIdx >= 0) this.childNodes.splice(oldIdx, 1);
    } else {
      this.newInserts += 1;
      if (node.parentNode) node.parentNode.removeChild(node);
    }
    const idx = ref ? this.childNodes.indexOf(ref) : -1;
    if (idx >= 0) this.childNodes.splice(idx, 0, node);
    else this.childNodes.push(node);
    this.relink();
    return node;
  }

  removeChild(node: LinkedNode): LinkedNode {
    const idx = this.childNodes.indexOf(node);
    if (idx >= 0) this.childNodes.splice(idx, 1);
    node.parentNode = null;
    node.nextSibling = null;
    this.relink();
    return node;
  }

  labels(): string[] {
    return this.childNodes.filter((n) => n.nodeType === 1).map((n) => n.label);
  }
}

function makeLinkedNode(nodeType: number, label: string): LinkedNode {
  return { nodeType, label, parentNode: null, nextSibling: null };
}

function insertLinkedInstanceBefore(
  refNode: Node | null,
  target: ParentNode & Node,
  inst: TemplateInstance,
): void {
  if (!inst.nodes.length) return;
  const c = target as unknown as LinkedContainer;
  const ref = refNode as unknown as LinkedNode | null;
  const first = inst.nodes[0] as unknown as LinkedNode;
  const last = lastInstanceNode(inst) as unknown as LinkedNode;
  if (first === ref || (first.parentNode === c && last.nextSibling === ref)) return;
  for (let node: LinkedNode | null = first; node;) {
    const next: LinkedNode | null = node === last ? null : node.nextSibling;
    c.insertBefore(node, ref);
    node = next;
  }
}

describe('syncRepeat nested root <for> reconciliation', () => {
  test('positional and keyed outer repeats do zero existing-node moves when row 0 ends in a growing nested <for>', () => {
    for (const keyed of [false, true]) {
      const container = new LinkedContainer();
      const outerStart = makeLinkedNode(8, 'wr-outer');
      container.insertBefore(outerStart, null);

      type ChildItem = { id: string; text: string };
      type RowItem = { id: string; title: string; children: ChildItem[] };
      let rows: RowItem[] = [
        { id: 'r0', title: 'R0', children: [{ id: 'c0', text: 'C0' }] },
        { id: 'r1', title: 'R1', children: [{ id: 'd0', text: 'D0' }] },
        { id: 'r2', title: 'R2', children: [{ id: 'e0', text: 'E0' }] },
      ];

      let insertCalls = 0;
      const host: RepeatHost = {
        $resolveValue: (path, scope) => (
          path === 'rows'
            ? rows
            : (scope?.value as RowItem).children
        ),
        $hasStateRoot: () => true,
        $createBlockInstance: (blockIndex, scope, parent, targetContainer) => {
          const staging = new LinkedContainer();
          const inst: TemplateInstance = {
            meta: { h: '' },
            scope,
            parent,
            container: staging as unknown as ParentNode & Node,
            nodes: [],
            targets: [],
            conds: [],
            repeats: [],
          };
          if (blockIndex === 0) {
            const row = scope!.value as RowItem;
            const head = makeLinkedNode(1, row.title);
            const innerStart = makeLinkedNode(8, `wr-${row.id}`);
            staging.insertBefore(head, null);
            staging.insertBefore(innerStart, null);
            inst.nodes = [head as unknown as Node, innerStart as unknown as Node];
            const innerRep: RepeatBinding = {
              collection: 'children',
              itemVar: 'child',
              blockIndex: 1,
              container: staging as unknown as ParentNode & Node,
              start: innerStart as unknown as Comment,
              scope,
              owner: inst,
              instances: [],
              synced: true,
              keyState: keyed ? createRepeatKeyState('id') : undefined,
            };
            inst.repeats.push(innerRep);
            syncRepeat(host, innerRep);
            innerRep.container = targetContainer;
            inst.container = targetContainer;
          } else {
            const child = scope!.value as ChildItem;
            const el = makeLinkedNode(1, child.text);
            staging.insertBefore(el, null);
            inst.nodes = [el as unknown as Node];
            inst.container = targetContainer;
          }
          return inst;
        },
        $updateInstance: (inst) => {
          for (const rep of inst.repeats) syncRepeat(host, rep);
        },
        $removeInstance: (inst) => {
          for (const rep of inst.repeats) {
            for (const child of rep.instances) host.$removeInstance(child);
            rep.instances.length = 0;
          }
          for (const n of inst.nodes) {
            const ln = n as unknown as LinkedNode;
            ln.parentNode?.removeChild(ln);
          }
        },
        $changeStructure: () => {},
        $insertInstanceBefore: (refNode, target, inst) => {
          insertCalls += 1;
          insertLinkedInstanceBefore(refNode, target, inst);
        },
      };

      const outerRep: RepeatBinding = {
        collection: 'rows',
        itemVar: 'row',
        blockIndex: 0,
        container: container as unknown as ParentNode & Node,
        start: outerStart as unknown as Comment,
        owner: emptyInstance(),
        instances: [],
        synced: true,
        keyState: keyed ? createRepeatKeyState('id') : undefined,
      };

      syncRepeat(host, outerRep);
      assert.deepEqual(container.labels(), ['R0', 'C0', 'R1', 'D0', 'R2', 'E0']);

      // Reset counters; now grow row 0 across 4 consecutive updates (only 1 new child inserted per step).
      container.existingMoves = 0;
      container.newInserts = 0;
      insertCalls = 0;
      for (let step = 1; step <= 4; step++) {
        rows = [
          {
            id: 'r0',
            title: 'R0',
            children: Array.from({ length: step + 1 }, (_, i) => ({ id: `c${i}`, text: `C${i}` })),
          },
          rows[1],
          rows[2],
        ];
        syncRepeat(host, outerRep);
        assert.deepEqual(
          container.labels(),
          ['R0', ...Array.from({ length: step + 1 }, (_, i) => `C${i}`), 'R1', 'D0', 'R2', 'E0'],
          `DOM order must stay exact on step ${step} (keyed=${keyed})`,
        );
      }
      assert.equal(
        insertCalls,
        4,
        `only the 4 newly created inner children should call $insertInstanceAfter (keyed=${keyed})`,
      );
      assert.equal(
        container.existingMoves,
        0,
        `expected 0 existing-node moves during nested growth (keyed=${keyed})`,
      );

      // Shrink row 0's nested list to 0, re-grow, then append a new outer tail row r3
      rows = [
        { id: 'r0', title: 'R0', children: [] },
        rows[1],
        rows[2],
      ];
      syncRepeat(host, outerRep);
      assert.deepEqual(container.labels(), ['R0', 'R1', 'D0', 'R2', 'E0']);

      rows = [
        { id: 'r0', title: 'R0', children: [{ id: 'c9', text: 'C9' }] },
        rows[1],
        { id: 'r2', title: 'R2', children: [{ id: 'e0', text: 'E0' }, { id: 'e1', text: 'E1' }] },
        { id: 'r3', title: 'R3', children: [{ id: 'f0', text: 'F0' }] },
      ];
      syncRepeat(host, outerRep);
      assert.deepEqual(
        container.labels(),
        ['R0', 'C9', 'R1', 'D0', 'R2', 'E0', 'E1', 'R3', 'F0'],
        `appending tail row after last row's nested repeat grew must land at the true end (keyed=${keyed})`,
      );
      assert.equal(
        container.existingMoves,
        0,
        `shrinking, re-growing, and appending tail row must move 0 existing nodes (keyed=${keyed})`,
      );
    }
  });

  test('keyed outer reorder moves grown nested root <for> children with their row', () => {
    const container = new LinkedContainer();
    const outerStart = makeLinkedNode(8, 'wr-outer');
    container.insertBefore(outerStart, null);

    type RowItem = { id: string; children: Array<{ id: string; text: string }> };
    let rows: RowItem[] = [
      { id: 'r0', children: [{ id: 'a0', text: 'A0' }] },
      { id: 'r1', children: [{ id: 'b0', text: 'B0' }] },
    ];

    const host: RepeatHost = {
      $resolveValue: (path, scope) => (
        path === 'rows' ? rows : (scope?.value as RowItem).children
      ),
      $hasStateRoot: () => true,
      $createBlockInstance: (blockIndex, scope, parent, targetContainer) => {
        const staging = new LinkedContainer();
        const inst: TemplateInstance = {
          meta: { h: '' },
          scope,
          parent,
          container: staging as unknown as ParentNode & Node,
          nodes: [],
          targets: [],
          conds: [],
          repeats: [],
        };
        if (blockIndex === 0) {
          const row = scope!.value as RowItem;
          const head = makeLinkedNode(1, row.id.toUpperCase());
          const innerStart = makeLinkedNode(8, `wr-${row.id}`);
          staging.insertBefore(head, null);
          staging.insertBefore(innerStart, null);
          inst.nodes = [head as unknown as Node, innerStart as unknown as Node];
          const innerRep: RepeatBinding = {
            collection: 'children',
            itemVar: 'child',
            blockIndex: 1,
            container: staging as unknown as ParentNode & Node,
            start: innerStart as unknown as Comment,
            scope,
            owner: inst,
            instances: [],
            synced: true,
            keyState: createRepeatKeyState('id'),
          };
          inst.repeats.push(innerRep);
          syncRepeat(host, innerRep);
          innerRep.container = targetContainer;
          inst.container = targetContainer;
        } else {
          const child = scope!.value as { id: string; text: string };
          const el = makeLinkedNode(1, child.text);
          staging.insertBefore(el, null);
          inst.nodes = [el as unknown as Node];
          inst.container = targetContainer;
        }
        return inst;
      },
      $updateInstance: (inst) => {
        for (const rep of inst.repeats) syncRepeat(host, rep);
      },
      $removeInstance: (inst) => {
        for (const rep of inst.repeats) {
          for (const child of rep.instances) host.$removeInstance(child);
          rep.instances.length = 0;
        }
        for (const n of inst.nodes) {
          const ln = n as unknown as LinkedNode;
          ln.parentNode?.removeChild(ln);
        }
      },
      $changeStructure: () => {},
      $insertInstanceBefore: insertLinkedInstanceBefore,
    };

    const outerRep: RepeatBinding = {
      collection: 'rows',
      itemVar: 'row',
      blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: outerStart as unknown as Comment,
      owner: emptyInstance(),
      instances: [],
      synced: true,
      keyState: createRepeatKeyState('id'),
    };

    syncRepeat(host, outerRep);
    assert.deepEqual(container.labels(), ['R0', 'A0', 'R1', 'B0']);

    // Grow row 0 and reverse its inner items.
    rows = [
      { id: 'r0', children: [{ id: 'a0', text: 'A0' }, { id: 'a1', text: 'A1' }, { id: 'a2', text: 'A2' }] },
      rows[1],
    ];
    syncRepeat(host, outerRep);
    rows = [
      { id: 'r0', children: [{ id: 'a2', text: 'A2' }, { id: 'a0', text: 'A0' }, { id: 'a1', text: 'A1' }] },
      rows[1],
    ];
    syncRepeat(host, outerRep);
    assert.deepEqual(container.labels(), ['R0', 'A2', 'A0', 'A1', 'R1', 'B0']);

    // Swap keyed outer rows to [r1, r0]: LIS picks r0 (or r1); moving 1 row carries all its nested children cleanly.
    container.existingMoves = 0;
    rows = [rows[1], rows[0]];
    syncRepeat(host, outerRep);
    assert.deepEqual(container.labels(), ['R1', 'B0', 'R0', 'A2', 'A0', 'A1']);
    assert.ok(container.existingMoves === 3 || container.existingMoves === 5, 'only one of the two swapped rows moves');

    // Swap back to [r0, r1] — R0 carries A2, A0, A1 in their live reordered order.
    container.existingMoves = 0;
    rows = [rows[1], rows[0]];
    syncRepeat(host, outerRep);
    assert.deepEqual(container.labels(), ['R0', 'A2', 'A0', 'A1', 'R1', 'B0']);
    assert.ok(container.existingMoves === 3 || container.existingMoves === 5, 'only one of the two swapped rows moves');
  });

  test('lastInstanceNode, lastRepeatNode, and findRootRepeat handle deep chains, empty items, raw comments, and sibling repeats', () => {
    const container = {} as ParentNode & Node;
    const otherContainer = {} as ParentNode & Node;
    const mkInst = (nodes: LinkedNode[], c = container): TemplateInstance => ({
      meta: { h: '' },
      container: c,
      nodes: nodes as unknown as Node[],
      targets: [],
      conds: [],
      repeats: [],
    });

    // Empty instance -> null.
    assert.equal(lastInstanceNode(mkInst([])), null);

    // Non-repeat trailing comment (e.g. raw HTML <!--/w0--> or hidden <if> anchor) returns itself.
    const rawEnd = makeLinkedNode(8, '/w0');
    assert.equal(lastInstanceNode(mkInst([makeLinkedNode(1, 'head'), rawEnd])), rawEnd as unknown as Node);

    // Sibling root repeats: repA has items, trailing repB is empty -> must return repB.start.
    const wrA = makeLinkedNode(8, 'wrA');
    const wrB = makeLinkedNode(8, 'wrB');
    const aEl = makeLinkedNode(1, 'A');
    const row = mkInst([wrA, wrB]);
    const repA: RepeatBinding = {
      collection: 'as', itemVar: 'a', blockIndex: 0, container,
      start: wrA as unknown as Comment, owner: row, instances: [mkInst([aEl])],
    };
    const repB: RepeatBinding = {
      collection: 'bs', itemVar: 'b', blockIndex: 1, container,
      start: wrB as unknown as Comment, owner: row, instances: [],
    };
    row.repeats.push(repA, repB);
    assert.equal(lastInstanceNode(row), wrB as unknown as Node);

    // Populate repB with a 3-level deep chain ending in an active <if> -> <for> plus trailing empty row.
    const wrDeep = makeLinkedNode(8, 'wrDeep');
    const leaf = makeLinkedNode(1, 'LEAF');
    const condChild = mkInst([wrDeep]);
    const repDeep: RepeatBinding = {
      collection: 'deep', itemVar: 'd', blockIndex: 2, container,
      start: wrDeep as unknown as Comment, owner: condChild,
      instances: [mkInst([leaf]), mkInst([])],
    };
    condChild.repeats.push(repDeep);
    const bItem = mkInst([wrDeep]);
    bItem.conds.push(condChild);
    // Also add a wrapped non-root <if> with another container to confirm findRootRepeat skips it.
    const wrappedComment = makeLinkedNode(8, 'wrWrapped');
    const wrappedCond = mkInst([wrappedComment], otherContainer);
    wrappedCond.repeats.push({
      collection: 'w', itemVar: 'w', blockIndex: 4, container: otherContainer,
      start: wrappedComment as unknown as Comment, owner: wrappedCond, instances: [],
    });
    bItem.conds.push(wrappedCond);
    repB.instances.push(bItem, mkInst([]));

    assert.equal(findRootRepeat(bItem, wrappedComment as unknown as Node), undefined);
    assert.equal(findRootRepeat(bItem, wrDeep as unknown as Node), repDeep);
    assert.equal(lastInstanceNode(row), leaf as unknown as Node);
    assert.equal(lastRepeatNode(repB), leaf as unknown as Node);
    assert.equal(lastRepeatNode(repB, 0), wrB as unknown as Node);
  });

  test('reconcileByKey performs minimum DOM moves via prefix/suffix skip and LIS (preserving trailing siblings)', () => {
    const container = new LinkedContainer();
    const startMarker = makeLinkedNode(8, 'wr');
    const footer = makeLinkedNode(1, 'FOOTER');
    container.insertBefore(startMarker, null);
    container.insertBefore(footer, null);

    type Item = { id: string; label: string };
    let items: Item[] = [
      { id: 'a', label: 'A' },
      { id: 'b', label: 'B' },
      { id: 'c', label: 'C' },
      { id: 'd', label: 'D' },
      { id: 'e', label: 'E' },
    ];

    const host: RepeatHost = {
      $resolveValue: () => items,
      $hasStateRoot: () => true,
      $createBlockInstance: (_blockIndex, scope, parent, target) => {
        const staging = new LinkedContainer();
        const el = makeLinkedNode(1, (scope!.value as Item).label);
        staging.insertBefore(el, null);
        return {
          meta: { h: '' },
          scope,
          parent,
          container: target,
          nodes: [el as unknown as Node],
          targets: [],
          conds: [],
          repeats: [],
        };
      },
      $updateInstance: () => {},
      $removeInstance: (inst) => {
        for (const n of inst.nodes) {
          const ln = n as unknown as LinkedNode;
          ln.parentNode?.removeChild(ln);
        }
      },
      $changeStructure: () => {},
      $insertInstanceBefore: insertLinkedInstanceBefore,
    };

    const rep: RepeatBinding = {
      collection: 'items',
      itemVar: 'item',
      blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: startMarker as unknown as Comment,
      owner: emptyInstance(),
      instances: [],
      synced: true,
      keyState: createRepeatKeyState('id'),
    };

    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['A', 'B', 'C', 'D', 'E', 'FOOTER']);

    // 1. Move first to last: [A, B, C, D, E] -> [B, C, D, E, A] must move ONLY A (1 move, not 4!).
    container.existingMoves = 0;
    items = [items[1], items[2], items[3], items[4], items[0]];
    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['B', 'C', 'D', 'E', 'A', 'FOOTER']);
    assert.equal(container.existingMoves, 1, 'move-first-to-last must move only 1 row');

    // 2. Swap first and last: [B, C, D, E, A] -> [A, C, D, E, B] must move ONLY 2 rows (A and B, not 4!).
    container.existingMoves = 0;
    items = [items[4], items[1], items[2], items[3], items[0]];
    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['A', 'C', 'D', 'E', 'B', 'FOOTER']);
    assert.equal(container.existingMoves, 2, 'swap-first-and-last must move only 2 rows');

    // 3. Delete last old row while moving first to end: [A, C, D, E, B] -> [C, D, E, A] (1 move!).
    container.existingMoves = 0;
    items = [items[1], items[2], items[3], items[0]];
    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['C', 'D', 'E', 'A', 'FOOTER']);
    assert.equal(container.existingMoves, 1, 'delete-last + move-first-to-last must move only 1 row');

    // 4. Interleaved new inserts + reorder: [C, D, E, A] -> [A, X, C, Y, D, E] (only A moves + X, Y inserted!).
    container.existingMoves = 0;
    container.newInserts = 0;
    items = [items[3], { id: 'x', label: 'X' }, items[0], { id: 'y', label: 'Y' }, items[1], items[2]];
    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['A', 'X', 'C', 'Y', 'D', 'E', 'FOOTER']);
    assert.equal(container.existingMoves, 1, 'C, D, E form the LIS and must stay stationary');
    assert.equal(container.newInserts, 2);

    // 5. Pure prepend & pure middle delete: 0 existing-node moves.
    container.existingMoves = 0;
    items = [{ id: 'p', label: 'P' }, ...items];
    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['P', 'A', 'X', 'C', 'Y', 'D', 'E', 'FOOTER']);
    assert.equal(container.existingMoves, 0);

    items = [items[0], items[1], items[3], items[4], items[5], items[6]];
    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['P', 'A', 'C', 'Y', 'D', 'E', 'FOOTER']);
    assert.equal(container.existingMoves, 0);
  });
});

describe('syncRepeat scoped dp updates and default Object.is row skips', () => {
  test('plain non-frozen objects with fs === 3 skip unchanged rows in positional and keyed paths and update on replacement', () => {
    const r0 = { id: 'a', meta: { label: 'A' } };
    const r1 = { id: 'b', meta: { label: 'B' } };
    const r2 = { id: 'c', meta: { label: 'C' } };
    let items = [r0, r1, r2];
    const instances = items.map((v) => {
      const inst = itemInstance(v);
      inst.meta = { h: '', fs: 3, dp: { item: [0], theme: [1] } };
      return inst;
    });
    const calls: Array<{ inst: TemplateInstance; root: string | undefined }> = [];
    const host = repeatHost(items, [], [], [], []);
    host.$resolveValue = () => items;
    host.$updateInstance = (inst, _partial, root) => { calls.push({ inst, root }); };

    const rep = keyedRepeatBinding(items, instances, 'id', ['a', 'b', 'c']);

    // 1. Single-row replacement (positional fast path): only edited r1 updates, scoped to `item`.
    const r1Next = { id: 'b', meta: { label: 'B!' } };
    items = [r0, r1Next, r2];
    syncRepeat(host, rep);
    assert.equal(calls.length, 1, 'unchanged rows r0 and r2 must skip by Object.is');
    assert.equal(calls[0].inst, instances[1]);
    assert.equal(calls[0].root, 'item');

    // 2. Keyed reorder/reverse with zero replaced items: 0 binding updates!
    calls.length = 0;
    items = [r2, r1Next, r0];
    syncRepeat(host, rep);
    assert.equal(calls.length, 0, 'pure reorder of unchanged fs:3 rows must perform 0 row updates');

    // 3. Full refresh (full = true): NEVER skips rows and dispatches full update (root = undefined).
    calls.length = 0;
    syncRepeat(host, rep, true);
    assert.equal(calls.length, 3, 'full refresh must update every row even when references are unchanged');
    assert.deepEqual(calls.map((c) => c.root), [undefined, undefined, undefined]);
  });

  test('rows without fs or with legacy v8 fs 1/2 always reconcile even when reference is unchanged', () => {
    const a = { id: 'a', value: '1' };
    const b = { id: 'b', value: '2' };
    const items = [a, b];
    const instances = items.map((v) => {
      const inst = itemInstance(v);
      inst.meta = { h: '', dp: { item: [0], theme: [1] } };
      return inst;
    });
    const calls: Array<{ inst: TemplateInstance; root: string | undefined }> = [];
    const host = repeatHost(items, [], [], [], []);
    host.$updateInstance = (inst, _partial, root) => { calls.push({ inst, root }); };

    const posRep = repeatBinding(items, instances.slice());
    syncRepeat(host, posRep);
    assert.equal(calls.length, 2, 'rows without fs must never be skipped');
    assert.deepEqual(calls.map((c) => c.root), ['item', 'item'], 'scoped update dispatches dp[itemVar]');

    // Legacy v8 metadata (`fs: 1` or `fs: 2`, emitted before nested derived-alias live-input checks)
    // must reconcile conservatively rather than skipping objects.
    for (const legacyFs of [1, 2] as const) {
      calls.length = 0;
      const legacyInstances = items.map((v) => {
        const inst = itemInstance(v);
        inst.meta = { h: '', fs: legacyFs, dp: { item: [0], theme: [1] } };
        return inst;
      });
      syncRepeat(host, repeatBinding(items, legacyInstances));
      assert.equal(calls.length, 2, `legacy v8 fs:${legacyFs} must reconcile conservatively`);
      assert.deepEqual(calls.map((c) => c.root), ['item', 'item']);
    }

    calls.length = 0;
    const keyedInstances = items.map((v) => {
      const inst = itemInstance(v);
      inst.meta = { h: '', dp: { item: [0], theme: [1] } };
      return inst;
    });
    const keyedRep = keyedRepeatBinding(items, keyedInstances, 'id', ['a', 'b']);
    const reordered = [b, a];
    host.$resolveValue = () => reordered;
    syncRepeat(host, keyedRep);
    assert.equal(calls.length, 2);
    assert.deepEqual(calls.map((c) => c.inst), [keyedInstances[1], keyedInstances[0]]);
    assert.deepEqual(calls.map((c) => c.root), ['item', 'item']);
  });

  test('primitive and function items skip when fs is 3, respect Object.is/known/partial, and never skip when fs is absent', () => {
    let items: unknown[] = ['alpha', 42, NaN, null, +0, undefined];
    const instances = items.map((v) => {
      const inst = itemInstance(v);
      inst.meta = { h: '', fs: 3 };
      return inst;
    });
    // Mark index 5 (`undefined`) as previously unknown SSR scope (known: false).
    instances[5].scope!.known = false;
    // Mark index 0 (`'alpha'`) as previously partial scope (partial: true).
    instances[0].scope!.partial = true;

    const updated: TemplateInstance[] = [];
    const host = repeatHost(items, [], updated, [], []);
    host.$resolveValue = () => items;
    const rep = repeatBinding(items, instances);

    // Next items: 'alpha' (partial changed true->undefined -> update), 42 (skip), NaN (skip),
    // null (skip), -0 (Object.is(+0, -0) is false -> update), undefined (known changed false->true -> update).
    items = ['alpha', 42, NaN, null, -0, undefined];
    syncRepeat(host, rep);
    assert.deepEqual(updated, [instances[0], instances[4], instances[5]]);

    // Second sync with identical primitives (now all known & non-partial): 0 updates!
    updated.length = 0;
    syncRepeat(host, rep);
    assert.deepEqual(updated, []);

    // Rows without `fs` (e.g., native live-property `<input :value="{{item}}">` or uncompiled blocks) NEVER skip primitives.
    const liveInst = itemInstance('123');
    liveInst.meta = { h: '', dp: { item: [0] } };
    const liveUpdated: TemplateInstance[] = [];
    const liveHost = repeatHost(['123'], [], liveUpdated, [], []);
    syncRepeat(liveHost, repeatBinding(['123'], [liveInst]));
    assert.deepEqual(liveUpdated, [liveInst], 'rows without fs must always reconcile live properties');

    // Function items with unchanged reference also skip by Object.is under fs: 3.
    const fn = () => {};
    const fnInst = itemInstance(fn);
    fnInst.meta = { h: '', fs: 3 };
    const fnUpdated: TemplateInstance[] = [];
    const fnHost = repeatHost([fn], [], fnUpdated, [], []);
    syncRepeat(fnHost, repeatBinding([fn], [fnInst]));
    assert.deepEqual(fnUpdated, [], 'unchanged function reference skips by Object.is');
  });

  test('outer-only dp with empty itemVar slot skips updates, while legacy v8 dp without itemVar and missing dp fall back to full update', () => {
    const a = { id: 'a' };
    const b = { id: 'b' };

    // 1. New compiler outer-only row emits `dp: { theme: [0], item: [] }`: collection update calls $updateInstance 0 times.
    const outerOnlyInst = itemInstance(a);
    outerOnlyInst.meta = { h: '', fs: 3, dp: { theme: [0], item: [] } };
    const calls: Array<{ root: string | undefined }> = [];
    const host = repeatHost([b], [], [], [], []);
    host.$updateInstance = (_inst, _partial, root) => { calls.push({ root }); };
    const rep = repeatBinding([a], [outerOnlyInst]);
    syncRepeat(host, rep);
    assert.equal(calls.length, 0, 'outer-only row with empty dp[itemVar] needs zero updates on collection change');
    assert.equal(outerOnlyInst.scope?.value, b, 'scope value still advances for events/outer updates');

    // Full refresh still updates outer-only rows with root = undefined.
    syncRepeat(host, rep, true);
    assert.deepEqual(calls, [{ root: undefined }]);

    // 2. Legacy v8 repeat block (`dp` present without `itemVar` key): falls back to full update even for unchanged primitives.
    const legacyCalls: Array<{ root: string | undefined }> = [];
    const legacyInst = itemInstance('same');
    legacyInst.meta = { h: '', dp: { theme: [0] } };
    const legacyHost = repeatHost(['same'], [], [], [], []);
    legacyHost.$updateInstance = (_inst, _partial, root) => { legacyCalls.push({ root }); };
    syncRepeat(legacyHost, repeatBinding(['same'], [legacyInst]));
    assert.deepEqual(legacyCalls, [{ root: undefined }], 'legacy v8 dp omitting itemVar must fall back to full update');

    // 3. Uncompiled fallback (missing dp): falls back cleanly to full $updateInstance (root = undefined).
    calls.length = 0;
    const uncompiledInst = itemInstance(a);
    uncompiledInst.meta = { h: '' };
    syncRepeat(host, repeatBinding([a], [uncompiledInst]));
    assert.deepEqual(calls, [{ root: undefined }]);
  });

  test('unknown-to-known SSR transition forces full row update including outer bindings', () => {
    const row = Object.freeze({ id: 'a', label: 'A' });
    const inst = itemInstance(row);
    inst.scope!.known = false;
    inst.meta = { h: '', fs: 3, dp: { item: [0], theme: [1] } };
    const calls: Array<{ root: string | undefined }> = [];
    const host = repeatHost([row], [], [], [], []);
    host.$updateInstance = (_inst, _partial, root) => { calls.push({ root }); };

    const rep = repeatBinding([row], [inst]);
    syncRepeat(host, rep);
    assert.deepEqual(calls, [{ root: undefined }], 'unknown->known transition must force full update');
    assert.equal(inst.scope?.known, true);

    // Subsequent sync with the same row now skips cleanly.
    calls.length = 0;
    syncRepeat(host, rep);
    assert.equal(calls.length, 0);
  });

  test('failed row update stays pending so retries with the same primitive or object item still reconcile', () => {
    const row = { id: 'a', label: 'A' };
    const inst = itemInstance('initial');
    inst.meta = { h: '', fs: 3, dp: { item: [0], theme: [1] } };

    let shouldThrow = true;
    const calls: Array<{ value: unknown; root: string | undefined }> = [];
    let current: unknown[] = [row];
    const host = repeatHost(current, [], [], [], []);
    host.$resolveValue = () => current;
    host.$updateInstance = (target, _partial, root) => {
      calls.push({ value: target.scope?.value, root });
      if (shouldThrow) throw new Error('boom');
    };

    const rep = repeatBinding(['initial'], [inst]);
    assert.throws(() => syncRepeat(host, rep), /boom/);
    assert.equal(inst.scope?.value, row);
    assert.equal(calls.length, 1);

    // Retry with the exact same item must NOT skip!
    shouldThrow = false;
    syncRepeat(host, rep);
    assert.equal(calls.length, 2, 'retry after throw must re-run update instead of skipping');
    assert.equal(calls[1].root, 'item');

    // After success, the next sync with the same item skips.
    syncRepeat(host, rep);
    assert.equal(calls.length, 2);

    // Failed full refresh must not be downgraded to a scoped update on retry.
    shouldThrow = true;
    assert.throws(() => syncRepeat(host, rep, true), /boom/);
    shouldThrow = false;
    calls.length = 0;
    syncRepeat(host, rep);
    assert.deepEqual(calls, [{ value: row, root: undefined }]);
  });

  test('reused scopes are rebound before DOM removals, creations, and moves in both positional and keyed reconciliation', () => {
    // 1. Keyed reorder with replacement object under the same key: `$insertInstanceBefore` sees new scope.value.
    const oldA = { id: 'a', label: 'old-a' };
    const oldB = { id: 'b', label: 'old-b' };
    const newA = { id: 'a', label: 'new-a' };
    const newB = { id: 'b', label: 'new-b' };
    const instA = itemInstance(oldA);
    const instB = itemInstance(oldB);
    instA.meta = instB.meta = { h: '', fs: 3, dp: { item: [0] } };

    const seenDuringMove: unknown[] = [];
    const keyedHost = repeatHost([newB, newA], [], [], [], []);
    keyedHost.$insertInstanceBefore = (_ref, _container, inst) => {
      seenDuringMove.push(inst.scope?.value);
    };
    const keyedRep = keyedRepeatBinding([oldA, oldB], [instA, instB], 'id', ['a', 'b']);
    syncRepeat(keyedHost, keyedRep);
    assert.ok(seenDuringMove.length > 0);
    for (const val of seenDuringMove) {
      assert.ok(val === newA || val === newB, 'move callback must see rebound scope value');
    }

    // 2. Positional sync: `$removeInstance` and `$createBlockInstance` see already-rebound reused scopes.
    const posOld0 = { id: 'a', label: 'old-0' };
    const posOld1 = { id: 'b', label: 'old-1' };
    const posNew0 = { id: 'a', label: 'new-0' };
    const posInst0 = itemInstance(posOld0);
    const posInst1 = itemInstance(posOld1);
    let seenOnRemove: unknown;
    const posHost = repeatHost([posNew0], [], [], [], []);
    posHost.$removeInstance = () => { seenOnRemove = posInst0.scope?.value; };
    syncRepeat(posHost, repeatBinding([posOld0, posOld1], [posInst0, posInst1]));
    assert.equal(seenOnRemove, posNew0, 'reused positional scope must be rebound before removals');
  });

  test('reconcileByKey keeps exact item alignment when $createBlockInstance returns null for new keys', () => {
    const p0 = { id: 'p0', v: 1 };
    const a = { id: 'a', v: 2 };
    const b = { id: 'b', v: 3 };
    const s0 = { id: 's0', v: 4 };
    const oldItems = [p0, a, b, s0];
    const instances = oldItems.map(itemInstance);
    const p0Next = { id: 'p0', v: 10 };
    const xNew = { id: 'x', v: 99 };
    const yNew = { id: 'y', v: 100 };
    const bNext = { id: 'b', v: 30 };
    const aNext = { id: 'a', v: 20 };
    const s0Next = { id: 's0', v: 40 };
    const nextItems = [p0Next, xNew, bNext, yNew, aNext, s0Next];

    const host = repeatHost(nextItems, [], [], [], []);
    host.$createBlockInstance = () => null;
    const rep = keyedRepeatBinding(oldItems, instances, 'id', ['p0', 'a', 'b', 's0']);
    syncRepeat(host, rep);

    assert.deepEqual(rep.instances, [instances[0], instances[2], instances[1], instances[3]]);
    assert.equal(instances[0].scope?.value, p0Next);
    assert.equal(instances[2].scope?.value, bNext);
    assert.equal(instances[1].scope?.value, aNext);
    assert.equal(instances[3].scope?.value, s0Next);
    assert.deepEqual(rep.keyState?.keys, ['p0', 'b', 'a', 's0']);
  });

  test('batches contiguous newly created rows into a single DocumentFragment live insertion in positional and keyed sync', () => {
    class MockNode {
      nodeType: number;
      parentNode: MockNode | null = null;
      childNodes: MockNode[] = [];
      isConnected = false;
      ownerDocument: MockDoc;
      label: string;
      liveInserts = 0;
      constructor(doc: MockDoc, nodeType: number, label: string) {
        this.ownerDocument = doc;
        this.nodeType = nodeType;
        this.label = label;
      }
      get firstChild(): MockNode | null { return this.childNodes[0] ?? null; }
      get lastChild(): MockNode | null { return this.childNodes[this.childNodes.length - 1] ?? null; }
      get nextSibling(): MockNode | null {
        if (!this.parentNode) return null;
        const idx = this.parentNode.childNodes.indexOf(this);
        return idx >= 0 ? this.parentNode.childNodes[idx + 1] ?? null : null;
      }
      insertBefore(node: MockNode, ref: MockNode | null): MockNode {
        if (this.isConnected) this.liveInserts++;
        const items = node.nodeType === 11 ? node.childNodes.splice(0) : [node];
        const refIdx = ref ? this.childNodes.indexOf(ref) : -1;
        let at = refIdx >= 0 ? refIdx : this.childNodes.length;
        for (const item of items) {
          if (item.parentNode) {
            const oldIdx = item.parentNode.childNodes.indexOf(item);
            if (oldIdx >= 0) {
              item.parentNode.childNodes.splice(oldIdx, 1);
              if (item.parentNode === this && oldIdx < at) at--;
            }
          }
          item.parentNode = this;
          item.isConnected = this.isConnected;
          this.childNodes.splice(at++, 0, item);
        }
        return node;
      }
      removeChild(node: MockNode): MockNode {
        const idx = this.childNodes.indexOf(node);
        if (idx >= 0) this.childNodes.splice(idx, 1);
        node.parentNode = null;
        node.isConnected = false;
        return node;
      }
    }
    class MockDoc {
      createDocumentFragment(): MockNode { return new MockNode(this, 11, '#frag'); }
    }

    const doc = new MockDoc();
    const container = new MockNode(doc, 1, 'container');
    container.isConnected = true;
    const anchor = new MockNode(doc, 8, 'start');
    container.insertBefore(anchor, null);

    let items: Array<{ id: string }> = [{ id: 'a' }, { id: 'b' }, { id: 'c' }];
    const host: RepeatHost = {
      $resolveValue: () => items,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => {
        const id = (scope!.value as { id: string }).id;
        const staging = doc.createDocumentFragment();
        const n1 = new MockNode(doc, 1, `${id}:1`);
        const n2 = new MockNode(doc, 1, `${id}:2`);
        staging.insertBefore(n1, null);
        staging.insertBefore(n2, null);
        return {
          meta: { h: '', fs: 3 },
          scope,
          parent,
          container: cont,
          nodes: [n1 as unknown as Node, n2 as unknown as Node],
          targets: [],
          conds: [],
          repeats: [],
        };
      },
      $updateInstance: () => {},
      $removeInstance: (inst) => {
        for (const n of inst.nodes) {
          const mn = n as unknown as MockNode;
          mn.parentNode?.removeChild(mn);
        }
      },
      $changeStructure: () => {},
      $insertInstanceBefore: (ref, cont, inst) => {
        moveInstanceBefore(ref, cont, inst);
      },
    };

    const rep: RepeatBinding = {
      collection: 'items',
      itemVar: 'item',
      blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: anchor as unknown as Comment,
      owner: emptyInstance(),
      instances: [],
      synced: true,
      keyState: createRepeatKeyState('id'),
    };

    // 1. Positional initial mount of 3 multi-node rows -> 1 live insertBefore!
    container.liveInserts = 0;
    syncRepeat(host, rep);
    assert.equal(container.liveInserts, 1, 'positional mount of 3 rows must coalesce into 1 live insertBefore');
    assert.deepEqual(
      container.childNodes.slice(1).map(n => n.label),
      ['a:1', 'a:2', 'b:1', 'b:2', 'c:1', 'c:2'],
    );

    // 2. Keyed prepend of 2 new rows before existing [a, b, c] -> 1 live insertBefore in forward order!
    items = [{ id: 'x' }, { id: 'y' }, ...items];
    container.liveInserts = 0;
    syncRepeat(host, rep);
    assert.equal(container.liveInserts, 1, 'keyed prepend of 2 contiguous rows must coalesce into 1 live insertBefore');
    assert.deepEqual(
      container.childNodes.slice(1).map(n => n.label),
      ['x:1', 'x:2', 'y:1', 'y:2', 'a:1', 'a:2', 'b:1', 'b:2', 'c:1', 'c:2'],
    );
  });

  test('syncPositional dirty range, reconcileByKey anyDirty/swap, $rr bulk hooks, and dotWalk 2-segment path', () => {
    // 1. dotWalk 2-segment array fast path: object prop, nullish, UTF-8 string.length, and own=true prototype guard.
    const proto = { inherited: 'from-proto' };
    const obj = Object.create(proto) as Record<string, unknown>;
    obj.label = 'hello';
    assert.equal(dotWalk(obj, ['item', 'label'], 1), 'hello');
    assert.equal(dotWalk(null, ['item', 'label'], 1), undefined);
    assert.equal(dotWalk('é', ['item', 'length'], 1), 2, 'string .length must still return UTF-8 byte length');
    assert.equal(dotWalk(obj, ['item', 'inherited'], 1, true), false, 'own=true must reject prototype properties');
    assert.equal(dotWalk(obj, ['item', 'label'], 1, true), true);

    // 2. Positional firstDirty..lastDirty skips untouched prefix/suffix and keyed swap skips flushRow entirely.
    const flushed: unknown[] = [];
    let bulkClears = 0;
    let singleRemovals = 0;
    const rowMeta = { h: '', fs: 3 as const, dp: { item: [0] } };
    const a = { id: 1, label: 'A' };
    const b = { id: 2, label: 'B' };
    const c = { id: 3, label: 'C' };
    const d = { id: 4, label: 'D' };
    let items: Array<{ id: number; label: string }> = [a, b, c, d];
    interface MiniNode {
      nodeType: number;
      label: string;
      parentNode: MiniNode | null;
      childNodes: MiniNode[];
      readonly firstChild: MiniNode | null;
      readonly nextSibling: MiniNode | null;
      insertBefore(n: MiniNode, ref: MiniNode | null): MiniNode;
      removeChild(n: MiniNode): MiniNode;
    }
    const mk = (label: string, nodeType = 1): MiniNode => ({
      nodeType,
      label,
      parentNode: null,
      childNodes: [],
      get firstChild() { return this.childNodes[0] ?? null; },
      get nextSibling() {
        const p = this.parentNode;
        if (!p) return null;
        const i = p.childNodes.indexOf(this);
        return i >= 0 ? (p.childNodes[i + 1] ?? null) : null;
      },
      insertBefore(child: MiniNode, ref: MiniNode | null) {
        if (child.parentNode) child.parentNode.removeChild(child);
        const idx = ref ? this.childNodes.indexOf(ref) : this.childNodes.length;
        this.childNodes.splice(idx < 0 ? this.childNodes.length : idx, 0, child);
        child.parentNode = this;
        return child;
      },
      removeChild(child: MiniNode) {
        const idx = this.childNodes.indexOf(child);
        if (idx >= 0) this.childNodes.splice(idx, 1);
        child.parentNode = null;
        return child;
      },
    });
    const container = mk('tbody');
    const anchor = mk('#comment', 8);
    container.insertBefore(anchor, null);

    const host: RepeatHost = {
      $resolveValue: () => items,
      $hasStateRoot: () => true,
      $createBlockInstance: (_bi, scope, parent, cont) => ({
        meta: rowMeta,
        scope,
        parent,
        container: cont,
        nodes: [mk(`row-${(scope!.value as { id: number }).id}`) as unknown as Node],
        targets: [],
        conds: [],
        repeats: [],
      }),
      $updateInstance: (inst) => { flushed.push(inst.scope?.value); },
      $removeInstance: (inst) => {
        singleRemovals++;
        for (const n of inst.nodes) n.parentNode?.removeChild(n);
      },
      $rr: (r) => {
        bulkClears++;
        for (const inst of r.instances) for (const n of inst.nodes) n.parentNode?.removeChild(n);
      },
      $changeStructure: () => {},
      $insertInstanceBefore: (ref, cont, inst) => { moveInstanceBefore(ref, cont, inst); },
    };

    const rep: RepeatBinding = {
      collection: 'items',
      itemVar: 'item',
      blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: anchor as unknown as Comment,
      owner: emptyInstance(),
      instances: [],
      synced: true,
      keyState: createRepeatKeyState('id'),
    };

    syncRepeat(host, rep);
    assert.equal(flushed.length, 0);

    // Replace only middle row b -> b2: positional path flushes ONLY b2.
    const b2 = { id: 2, label: 'B2' };
    items = [a, b2, c, d];
    syncRepeat(host, rep);
    assert.deepEqual(flushed, [b2]);

    // Pure keyed swap of identical object refs [a, d, c, b2]: anyDirty stays false -> zero flushes!
    flushed.length = 0;
    items = [a, d, c, b2];
    syncRepeat(host, rep);
    assert.deepEqual(flushed, [], 'pure keyed swap of unchanged fs:3 items must skip flushRow');

    // Keyed reorder + suffix mutation: suffix row must still be rebound and flushed (regression for ||= short-circuit).
    const b3 = { id: 2, label: 'B3' };
    const a2 = { id: 1, label: 'A2' };
    items = [a2, c, d, b3];
    syncRepeat(host, rep);
    assert.deepEqual(flushed, [a2, b3], 'keyed reconcile with dirty prefix AND dirty suffix must flush both');

    // Full keyed replacement (all new keys) invokes $rr once instead of per-row $removeInstance.
    bulkClears = 0;
    singleRemovals = 0;
    items = [{ id: 10, label: 'X' }, { id: 11, label: 'Y' }];
    syncRepeat(host, rep);
    assert.equal(bulkClears, 1, 'full keyed replacement must invoke $rr');
    assert.equal(singleRemovals, 0);

    // Full clear (items = []) invokes $rr once on positional path.
    bulkClears = 0;
    items = [];
    syncRepeat(host, rep);
    assert.equal(bulkClears, 1, 'full clear of >1 rows must invoke $rr');
    assert.equal(singleRemovals, 0);
  });

  test('syncKeyedFast handles pure deletion, adjacent and non-adjacent 2-row swaps with dirty rows, and falls back on duplicate keys', () => {
    interface NodeStub {
      nodeType: number;
      id: string;
      parentNode: ContainerStub | null;
      nextSibling: NodeStub | null;
    }
    interface ContainerStub {
      nodeType: number;
      children: NodeStub[];
      readonly firstChild: NodeStub | null;
      insertBefore(n: NodeStub, ref: NodeStub | null): NodeStub;
      removeChild(n: NodeStub): NodeStub;
    }
    const relink = (c: ContainerStub) => {
      for (let i = 0; i < c.children.length; i++) {
        c.children[i].parentNode = c;
        c.children[i].nextSibling = c.children[i + 1] ?? null;
      }
    };
    const mk = (id: string): NodeStub => ({ nodeType: 1, id, parentNode: null, nextSibling: null });
    const container: ContainerStub = {
      nodeType: 1,
      children: [],
      get firstChild() { return this.children[0] ?? null; },
      insertBefore(n, ref) {
        if (n.parentNode === this) {
          const old = this.children.indexOf(n);
          if (old >= 0) this.children.splice(old, 1);
        }
        const idx = ref ? this.children.indexOf(ref) : this.children.length;
        this.children.splice(idx < 0 ? this.children.length : idx, 0, n);
        relink(this);
        return n;
      },
      removeChild(n) {
        const idx = this.children.indexOf(n);
        if (idx >= 0) this.children.splice(idx, 1);
        n.parentNode = null;
        n.nextSibling = null;
        relink(this);
        return n;
      },
    };
    const anchor = mk('anchor');
    anchor.nodeType = 8;
    container.insertBefore(anchor, null);

    const rowMeta = { h: '<li></li>', fs: 3 as const };
    const r = [
      { id: 1, v: 'A' },
      { id: 2, v: 'B' },
      { id: 3, v: 'C' },
      { id: 4, v: 'D' },
      { id: 5, v: 'E' },
    ];
    let items: Array<{ id: number; v: string }> = [...r];
    const patched: Array<{ id: number; v: string }> = [];
    let bpCalls = 0;
    const host: RepeatHost = {
      $resolveValue: () => items,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => ({
        meta: rowMeta,
        scope,
        parent,
        container: cont,
        nodes: [mk(`row-${(scope!.value as { id: number }).id}`) as unknown as Node],
        targets: [],
        conds: [],
        repeats: [],
      }),
      $updateInstance: (inst) => { patched.push(inst.scope!.value as { id: number; v: string }); },
      $bp: (_rep, instances, list, count, d0, d1, lo, hi) => {
        bpCalls++;
        const visit = (idx: number) => {
          const s = instances[idx].scope!;
          s.value = list[idx];
          s.u = 0;
          patched.push(list[idx] as { id: number; v: string });
        };
        if (count === 1) visit(d0);
        else if (count === 2) { visit(d0); visit(d1); }
        else for (let i = lo; i <= hi; i++) {
          const s = instances[i].scope!;
          if (s.u || !Object.is(s.value, list[i])) visit(i);
        }
        return true;
      },
      $removeInstance: (inst) => { for (const n of inst.nodes) n.parentNode?.removeChild(n); },
      $changeStructure: () => {},
      $insertInstanceBefore: (ref, cont, inst) => { moveInstanceBefore(ref, cont, inst); },
    };

    const rep: RepeatBinding = {
      collection: 'items',
      itemVar: 'item',
      blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: anchor as unknown as Comment,
      owner: emptyInstance(),
      instances: [],
      synced: true,
      keyState: createRepeatKeyState('id'),
    };
    const domIds = () => container.children.slice(1).map((n) => n.id);

    syncRepeat(host, rep);
    assert.deepEqual(domIds(), ['row-1', 'row-2', 'row-3', 'row-4', 'row-5']);

    // 1. Non-adjacent 2-row swap (indices 1 and 3) with dirty payload on one swapped item.
    const r4Next = { id: 4, v: 'D*' };
    items = [r[0], r4Next, r[2], r[1], r[4]];
    syncRepeat(host, rep);
    assert.deepEqual(domIds(), ['row-1', 'row-4', 'row-3', 'row-2', 'row-5']);
    assert.deepEqual(patched, [r4Next]);
    assert.equal(bpCalls, 1);

    // 2. Adjacent 2-row swap (indices 2 and 3) with zero dirty items.
    patched.length = 0;
    items = [r[0], r4Next, r[1], r[2], r[4]];
    syncRepeat(host, rep);
    assert.deepEqual(domIds(), ['row-1', 'row-4', 'row-2', 'row-3', 'row-5']);
    assert.deepEqual(patched, []);

    // 3. Pure contiguous middle deletion (remove row-2) with dirty surviving suffix row.
    const r5Next = { id: 5, v: 'E*' };
    items = [r[0], r4Next, r[2], r5Next];
    syncRepeat(host, rep);
    assert.deepEqual(domIds(), ['row-1', 'row-4', 'row-3', 'row-5']);
    assert.deepEqual(patched, [r5Next]);

    // 4. Duplicate keys must NOT be accepted by syncKeyedFast; falls back cleanly to positional.
    const origWarn = console.warn;
    console.warn = () => {};
    try {
      patched.length = 0;
      items = [r[0], r[0], r[2], r5Next];
      syncRepeat(host, rep);
      assert.equal(rep.instances.length, 4);
      assert.equal(rep.keyState?.keys.length, 0, 'duplicate keys must clear keyState via positional fallback');
    } finally {
      console.warn = origWarn;
    }
  });

  test('syncKeyedFast rebinds dirty surviving scopes before DOM remove/move and key="length" preserves UTF-8 string keys', () => {
    interface MiniEl { nodeType: number; id: string; parentNode: MiniBox | null; nextSibling: MiniEl | null; }
    interface MiniBox {
      nodeType: number;
      children: MiniEl[];
      readonly firstChild: MiniEl | null;
      insertBefore(n: MiniEl, ref: MiniEl | null): MiniEl;
      removeChild(n: MiniEl): MiniEl;
    }
    const relink = (b: MiniBox) => {
      for (let i = 0; i < b.children.length; i++) {
        b.children[i].parentNode = b;
        b.children[i].nextSibling = b.children[i + 1] ?? null;
      }
    };
    const mk = (id: string, nodeType = 1): MiniEl => ({ nodeType, id, parentNode: null, nextSibling: null });
    const makeBox = (): MiniBox => ({
      nodeType: 1,
      children: [],
      get firstChild() { return this.children[0] ?? null; },
      insertBefore(n, ref) {
        if (n.parentNode === this) {
          const old = this.children.indexOf(n);
          if (old >= 0) this.children.splice(old, 1);
        }
        const i = ref ? this.children.indexOf(ref) : this.children.length;
        this.children.splice(i < 0 ? this.children.length : i, 0, n);
        relink(this);
        return n;
      },
      removeChild(n) {
        const i = this.children.indexOf(n);
        if (i >= 0) this.children.splice(i, 1);
        n.parentNode = null;
        n.nextSibling = null;
        relink(this);
        return n;
      },
    });

    // 1. Scope rebind happens BEFORE $removeInstance and BEFORE $insertInstanceBefore.
    const box = makeBox();
    const anchor = mk('a', 8);
    box.insertBefore(anchor, null);
    const rowMeta = { h: '<li></li>', fs: 3 as const };
    let rows: Array<{ id: number; label: string }> = [
      { id: 1, label: 'old-1' },
      { id: 2, label: 'old-2' },
      { id: 3, label: 'old-3' },
    ];
    let observedDuringRemove: unknown;
    let observedDuringMove: unknown;
    const observedSiblingDuringPatch: unknown[] = [];
    const rep: RepeatBinding = {
      collection: 'rows', itemVar: 'row', blockIndex: 0,
      container: box as unknown as ParentNode & Node,
      start: anchor as unknown as Comment,
      owner: emptyInstance(), instances: [], synced: true,
      keyState: createRepeatKeyState('id'),
    };
    const host: RepeatHost = {
      $resolveValue: () => rows,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => ({
        meta: rowMeta, scope, parent, container: cont,
        nodes: [mk(`r${(scope!.value as { id: number }).id}`) as unknown as Node],
        targets: [], conds: [], repeats: [],
      }),
      $updateInstance: (inst) => {
        if (inst === rep.instances[0]) {
          observedSiblingDuringPatch.push(
            rep.instances.map((r) => (r.scope?.value as { label: string } | undefined)?.label),
          );
        }
      },
      $removeInstance: (inst) => {
        observedDuringRemove = (rep.instances[2]?.scope?.value as { label: string } | undefined)?.label;
        for (const n of inst.nodes) n.parentNode?.removeChild(n);
      },
      $changeStructure: () => {},
      $insertInstanceBefore: (ref, cont, inst) => {
        if (rep.instances.length === 2) {
          observedDuringMove = (rep.instances[0]?.scope?.value as { label: string } | undefined)?.label;
        }
        moveInstanceBefore(ref, cont, inst);
      },
    };
    syncRepeat(host, rep);
    // Same-length replacement (c === 2 and c === 3): all dirty sibling scopes must already hold new items before row 0 flushes.
    rows = [{ id: 1, label: 'same2-1' }, rows[1], { id: 3, label: 'same2-3' }];
    syncRepeat(host, rep);
    rows = [{ id: 1, label: 'same3-1' }, { id: 2, label: 'same3-2' }, { id: 3, label: 'same3-3' }];
    syncRepeat(host, rep);
    assert.deepEqual(observedSiblingDuringPatch, [
      ['same2-1', 'old-2', 'same2-3'],
      ['same3-1', 'same3-2', 'same3-3'],
    ], 'all dirty sibling scopes must be rebound before first same-length row flushes');
    // Delete row 2 while updating surviving row 3: $removeInstance must observe 'new-3'.
    rows = [{ id: 1, label: 'same3-1' }, { id: 3, label: 'new-3' }];
    syncRepeat(host, rep);
    assert.equal(observedDuringRemove, 'new-3', 'surviving scope must be rebound before $removeInstance');
    // Swap rows [1, 3] -> [3, 1] while updating row 3: $insertInstanceBefore must observe 'swapped-3'.
    rows = [{ id: 3, label: 'swapped-3' }, { id: 1, label: 'same3-1' }];
    syncRepeat(host, rep);
    assert.equal(observedDuringMove, 'swapped-3', 'swapped scope must be rebound before $insertInstanceBefore');

    // 2. key="{{item.length}}" on string items preserves keyed DOM identity via UTF-8 byte lengths.
    const sBox = makeBox();
    const sAnchor = mk('sa', 8);
    sBox.insertBefore(sAnchor, null);
    let words = ['a', 'é', 'abc']; // UTF-8 byte lengths: 1, 2, 3
    const sRep: RepeatBinding = {
      collection: 'words', itemVar: 'word', blockIndex: 0,
      container: sBox as unknown as ParentNode & Node,
      start: sAnchor as unknown as Comment,
      owner: emptyInstance(), instances: [], synced: true,
      keyState: createRepeatKeyState('length'),
    };
    const sHost: RepeatHost = {
      $resolveValue: () => words,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => ({
        meta: rowMeta, scope, parent, container: cont,
        nodes: [mk(`w-${scope!.value}`) as unknown as Node],
        targets: [], conds: [], repeats: [],
      }),
      $updateInstance: () => {},
      $removeInstance: (inst) => { for (const n of inst.nodes) n.parentNode?.removeChild(n); },
      $changeStructure: () => {},
      $insertInstanceBefore: (ref, cont, inst) => { moveInstanceBefore(ref, cont, inst); },
    };
    syncRepeat(sHost, sRep);
    const nodeE = sRep.instances[1].nodes[0];
    words = ['abc', 'a', 'é'];
    syncRepeat(sHost, sRep);
    assert.deepEqual(sRep.keyState?.keys, [3, 1, 2], 'string length keys must stay keyed with UTF-8 byte lengths');
    assert.equal(sRep.instances[2].nodes[0], nodeE, 'string item "é" must preserve its DOM node across reorder');

    // 3. Keyed append (newLen > oldLen) bails before scanning so key getters run once,
    //    and a throwing mount leaves rep.instances dense with zero undefined holes.
    const aBox = makeBox();
    const aAnchor = mk('aa', 8);
    aBox.insertBefore(aAnchor, null);
    let keyReads = 0;
    const mkKeyed = (id: number, explode = false) => ({
      get id() { keyReads++; return id; },
      explode,
    });
    let appendItems = [mkKeyed(1), mkKeyed(2)];
    const aRep: RepeatBinding = {
      collection: 'items', itemVar: 'item', blockIndex: 0,
      container: aBox as unknown as ParentNode & Node,
      start: aAnchor as unknown as Comment,
      owner: emptyInstance(), instances: [], synced: true,
      keyState: createRepeatKeyState('id'),
    };
    const aHost: RepeatHost = {
      $resolveValue: () => appendItems,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => {
        const val = scope!.value as { id: number; explode: boolean };
        if (val.explode) throw new Error('mount failed');
        return {
          meta: rowMeta, scope, parent, container: cont,
          nodes: [mk(`a-${val.id}`) as unknown as Node],
          targets: [], conds: [], repeats: [],
        };
      },
      $updateInstance: () => {},
      $removeInstance: (inst) => { for (const n of inst.nodes) n.parentNode?.removeChild(n); },
      $changeStructure: () => {},
      $insertInstanceBefore: (ref, cont, inst) => { moveInstanceBefore(ref, cont, inst); },
    };
    syncRepeat(aHost, aRep);
    keyReads = 0;
    appendItems = [appendItems[0], appendItems[1], mkKeyed(3), mkKeyed(4, true), mkKeyed(5)];
    assert.throws(() => syncRepeat(aHost, aRep), /mount failed/);
    assert.equal(keyReads, 4, 'keyed fs:3 append skips untouched prefix key reads (3 new in collectRepeatKeys + 1 for mounted row 3)');
    assert.equal(aRep.instances.length, 3, 'throwing append must leave rep.instances dense with zero holes');
    assert.equal(aRep.instances.every(Boolean), true);
  });

  test('keyed fs:3 Object.is short-circuit skips key extraction on untouched rows across replace, swap, delete, append, prepend, full refresh, and dotted paths', (t) => {
    interface NodeStub { nodeType: number; id: string; parentNode: BoxStub | null; nextSibling: NodeStub | null; }
    interface BoxStub {
      nodeType: number;
      children: NodeStub[];
      readonly firstChild: NodeStub | null;
      insertBefore(n: NodeStub, ref: NodeStub | null): NodeStub;
      removeChild(n: NodeStub): NodeStub;
    }
    const relink = (b: BoxStub) => {
      for (let i = 0; i < b.children.length; i++) {
        b.children[i].parentNode = b;
        b.children[i].nextSibling = b.children[i + 1] ?? null;
      }
    };
    const mk = (id: string, nodeType = 1): NodeStub => ({ nodeType, id, parentNode: null, nextSibling: null });
    const makeBox = (): BoxStub => ({
      nodeType: 1,
      children: [],
      get firstChild() { return this.children[0] ?? null; },
      insertBefore(n, ref) {
        if (n.parentNode === this) {
          const old = this.children.indexOf(n);
          if (old >= 0) this.children.splice(old, 1);
        }
        const i = ref ? this.children.indexOf(ref) : this.children.length;
        this.children.splice(i < 0 ? this.children.length : i, 0, n);
        relink(this);
        return n;
      },
      removeChild(n) {
        const i = this.children.indexOf(n);
        if (i >= 0) this.children.splice(i, 1);
        n.parentNode = null;
        n.nextSibling = null;
        relink(this);
        return n;
      },
    });

    const box = makeBox();
    const anchor = mk('anchor', 8);
    box.insertBefore(anchor, null);
    const rowMeta = { h: '<tr></tr>', fs: 3 as const, dp: { item: [0], selectedId: [1] } };
    const reads = new Map<number, number>();
    const makeRow = (id: number, label: string) => ({
      label,
      get id() {
        reads.set(id, (reads.get(id) ?? 0) + 1);
        return id;
      },
    });
    const totalReads = () => [...reads.values()].reduce((a, b) => a + b, 0);

    let items = Array.from({ length: 10 }, (_, i) => makeRow(i + 1, `R${i + 1}`));
    const flushed: Array<{ label: string; root: string | undefined }> = [];
    const host: RepeatHost = {
      $resolveValue: () => items,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => {
        const row = scope!.value as { label: string };
        return {
          meta: rowMeta, scope, parent, container: cont,
          nodes: [mk(row.label) as unknown as Node],
          targets: [], conds: [], repeats: [],
        };
      },
      $updateInstance: (inst, _partial, root) => {
        flushed.push({ label: (inst.scope!.value as { label: string }).label, root });
      },
      $removeInstance: (inst) => { for (const n of inst.nodes) n.parentNode?.removeChild(n); },
      $changeStructure: () => {},
      $insertInstanceBefore: (ref, cont, inst) => { moveInstanceBefore(ref, cont, inst); },
    };

    const rep: RepeatBinding = {
      collection: 'items', itemVar: 'item', blockIndex: 0,
      container: box as unknown as ParentNode & Node,
      start: anchor as unknown as Comment,
      owner: emptyInstance(), instances: [], synced: true,
      keyState: createRepeatKeyState('id'),
    };
    const mapWrites = t.mock.method(rep.keyState!.map, 'set');
    const domLabels = () => box.children.slice(1).map((n) => n.id);

    syncRepeat(host, rep);
    const initialNodes = rep.instances.map((inst) => inst.nodes[0]);
    reads.clear();
    flushed.length = 0;
    mapWrites.mock.resetCalls();

    // 1. update1RowOf10k-style 1-row replacement: 0 key reads on all 9 untouched rows, 1 read on replaced row, 0 Map writes.
    const next5 = makeRow(5, 'R5*');
    items = items.slice();
    items[4] = next5;
    syncRepeat(host, rep);
    assert.equal(totalReads(), 1, 'only the single replaced row should extract its key');
    assert.equal(reads.get(5), 1);
    assert.equal(mapWrites.mock.callCount(), 0);
    assert.deepEqual(flushed, [{ label: 'R5*', root: 'item' }]);
    for (let i = 0; i < 10; i++) assert.equal(rep.instances[i].nodes[0], initialNodes[i]);

    // 2. Identical shallow copy with 0 changed rows: 0 key reads, 0 flushes, 0 Map writes.
    reads.clear();
    flushed.length = 0;
    items = items.slice();
    syncRepeat(host, rep);
    assert.equal(totalReads(), 0);
    assert.equal(flushed.length, 0);
    assert.equal(mapWrites.mock.callCount(), 0);

    // 3. Explicit full refresh (full = true, e.g. outer-scope refresh): 0 key reads, 0 Map writes, ALL 10 rows flush with root=undefined.
    reads.clear();
    flushed.length = 0;
    syncRepeat(host, rep, true);
    assert.equal(totalReads(), 0, 'full refresh of unchanged fs:3 refs still skips key extraction');
    assert.equal(mapWrites.mock.callCount(), 0);
    assert.equal(flushed.length, 10, 'full refresh must still reconcile every row including outer bindings');
    assert.ok(flushed.every((f) => f.root === undefined));

    // 4. Keyed 2-row swap (indices 1 and 8): 0 key reads on all 8 untouched rows and only 1 read at the first swapped endpoint.
    reads.clear();
    flushed.length = 0;
    items = items.slice();
    [items[1], items[8]] = [items[8], items[1]];
    syncRepeat(host, rep);
    assert.equal(totalReads(), 1, 'swap reads key only once at the first mismatch boundary');
    assert.equal(flushed.length, 0);
    assert.equal(mapWrites.mock.callCount(), 0);
    assert.equal(rep.instances[1].nodes[0], initialNodes[8]);
    assert.equal(rep.instances[8].nodes[0], initialNodes[1]);
    // Swap back to restore 1..10 order.
    items = items.slice();
    [items[1], items[8]] = [items[8], items[1]];
    syncRepeat(host, rep);

    // 5. Pure middle deletion (remove index 5): 1 key read at mismatch boundary, 0 on all 9 surviving rows, 0 Map writes.
    reads.clear();
    flushed.length = 0;
    mapWrites.mock.resetCalls();
    items = [...items.slice(0, 5), ...items.slice(6)];
    syncRepeat(host, rep);
    assert.equal(totalReads(), 1, 'middle delete extracts key only once at the gap boundary');
    assert.equal(flushed.length, 0);
    assert.equal(mapWrites.mock.callCount(), 0);
    assert.equal(rep.instances.length, 9);
    assert.equal(rep.instances[4].nodes[0], initialNodes[4]);
    assert.equal(rep.instances[5].nodes[0], initialNodes[6]);

    // 6. Append 2 rows: 0 key reads on all 9 untouched prefix rows, 2 reads for the 2 new rows.
    reads.clear();
    flushed.length = 0;
    items = [...items, makeRow(11, 'R11'), makeRow(12, 'R12')];
    syncRepeat(host, rep);
    assert.equal(totalReads(), 2, 'append extracts keys only for the 2 newly appended rows');
    assert.equal(reads.get(11), 1);
    assert.equal(reads.get(12), 1);
    assert.equal(flushed.length, 0);

    // 7. Prepend 2 rows: 0 key reads on all 11 untouched suffix rows, 2 reads for the 2 prepended rows.
    reads.clear();
    flushed.length = 0;
    items = [makeRow(100, 'P1'), makeRow(101, 'P2'), ...items];
    syncRepeat(host, rep);
    assert.equal(totalReads(), 2, 'prepend extracts keys only for the 2 newly prepended rows');
    assert.equal(reads.get(100), 1);
    assert.equal(reads.get(101), 1);
    assert.equal(flushed.length, 0);
    assert.equal(domLabels()[0], 'P1');
    assert.equal(domLabels()[1], 'P2');
    assert.equal(domLabels()[2], 'R1');

    // 8. Dotted pre-split key path (`['meta', 'id']`) also short-circuits untouched fs:3 rows.
    const dBox = makeBox();
    const dAnchor = mk('da', 8);
    dBox.insertBefore(dAnchor, null);
    let dottedReads = 0;
    const mkDotted = (id: string, label: string) => ({
      label,
      meta: { get id() { dottedReads++; return id; } },
    });
    let dottedItems = [mkDotted('a', 'A'), mkDotted('b', 'B'), mkDotted('c', 'C')];
    const dHost: RepeatHost = {
      ...host,
      $resolveValue: () => dottedItems,
    };
    const dRep: RepeatBinding = {
      collection: 'items', itemVar: 'item', blockIndex: 0,
      container: dBox as unknown as ParentNode & Node,
      start: dAnchor as unknown as Comment,
      owner: emptyInstance(), instances: [], synced: true,
      keyState: createRepeatKeyState(['meta', 'id']),
    };
    syncRepeat(dHost, dRep);
    dottedReads = 0;
    dottedItems = [dottedItems[0], mkDotted('b', 'B!'), dottedItems[2]];
    syncRepeat(dHost, dRep);
    assert.equal(dottedReads, 1, 'dotted fs:3 key path skips untouched rows and reads only the replaced row');
    assert.deepEqual(dRep.keyState!.keys, ['a', 'b', 'c']);
  });

  test('keyed fs:3 short-circuit catches duplicate keys against skipped prefix/suffix, handles NaN/-0/+0 primitives, respects non-fs:3 form controls, and commits keys on throw', () => {
    const rowMeta = { h: '<li></li>', fs: 3 as const, dp: { item: [0] } };
    const origWarn = console.warn;
    let warns = 0;
    console.warn = () => { warns++; };

    try {
      // 1. Duplicate key colliding with skipped Object.is prefix (append), skipped suffix (prepend), and deletion.
      const r1 = { id: 1, v: '1' };
      const r2 = { id: 2, v: '2' };
      const r3 = { id: 3, v: '3' };
      const mkHostAndRep = () => {
        let list = [r1, r2, r3];
        const instances = list.map((v) => {
          const inst = itemInstance(v);
          inst.meta = rowMeta;
          return inst;
        });
        const rep = keyedRepeatBinding(list, instances, 'id', [1, 2, 3]);
        const host = repeatHost(list, [], [], [], []);
        host.$resolveValue = () => list;
        return { host, rep, set: (next: typeof list) => { list = next; } };
      };

      // Append duplicate of skipped prefix key `1`.
      const case1 = mkHostAndRep();
      case1.set([r1, r2, r3, { id: 1, v: 'dup' }]);
      syncRepeat(case1.host, case1.rep);
      assert.deepEqual(case1.rep.keyState!.keys, [], 'append colliding with skipped prefix must fall back');

      // Prepend duplicate of skipped suffix key `3`.
      const case2 = mkHostAndRep();
      case2.set([{ id: 3, v: 'dup' }, r1, r2, r3]);
      syncRepeat(case2.host, case2.rep);
      assert.deepEqual(case2.rep.keyState!.keys, [], 'prepend colliding with skipped suffix must fall back');

      // Delete + duplicate key (`[r1, { id: 1 }]`).
      const case3 = mkHostAndRep();
      case3.set([r1, { id: 1, v: 'dup' }]);
      syncRepeat(case3.host, case3.rep);
      assert.deepEqual(case3.rep.keyState!.keys, [], 'delete with duplicate of prefix key must fall back');
      assert.equal(warns, 3);

      // 2. Primitive keys (`key="{{item}}"`): +0 vs -0 updates without skipping; [+0, -0] is a duplicate; NaN is invalid.
      let prims: number[] = [+0, 1, 2];
      const primInsts = prims.map((v) => {
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        return inst;
      });
      const primUpdated: number[] = [];
      const primHost = repeatHost(prims, [], [], [], []);
      primHost.$resolveValue = () => prims;
      primHost.$updateInstance = (inst) => { primUpdated.push(inst.scope!.value as number); };
      const primRep = keyedRepeatBinding(prims, primInsts, '', [+0, 1, 2]);

      // +0 -> -0 in place: Object.is(+0, -0) is false -> must flush row 0, skip rows 1 & 2!
      prims = [-0, 1, 2];
      syncRepeat(primHost, primRep);
      assert.equal(primUpdated.length, 1);
      assert.ok(Object.is(primUpdated[0], -0));
      assert.ok(Object.is(primInsts[0].scope!.value, -0));

      // Identical [-0, 1, 2]: Object.is(-0, -0) is true -> 0 flushes!
      primUpdated.length = 0;
      syncRepeat(primHost, primRep);
      assert.equal(primUpdated.length, 0);

      // Duplicate zero [+0, -0, 2]: caught as duplicate key!
      prims = [+0, -0, 2];
      syncRepeat(primHost, primRep);
      assert.deepEqual(primRep.keyState!.keys, [], '[+0, -0] must fall back as duplicate keys');

      // Re-establish valid keys, then introduce NaN -> invalid key fallback!
      prims = [10, 20, 30];
      syncRepeat(primHost, primRep);
      assert.deepEqual(primRep.keyState!.keys, [10, 20, 30]);
      prims = [10, NaN, 30];
      syncRepeat(primHost, primRep);
      assert.deepEqual(primRep.keyState!.keys, [], 'NaN primitive key must fall back to positional');

      // 3. Non-fs:3 rows (form-control `:value`/`:checked` rows with absent `fs`, or legacy `fs: 1 | 2`)
      //    NEVER skip key extraction or row updates even when references are Object.is-identical.
      for (const nonFs of [undefined, 1 as const, 2 as const]) {
        let reads = 0;
        const a = { get id() { reads++; return 'a'; }, val: '1' };
        const b = { get id() { reads++; return 'b'; }, val: '2' };
        const list = [a, b];
        const insts = list.map((v) => {
          const inst = itemInstance(v);
          inst.meta = { h: '<input>', ...(nonFs ? { fs: nonFs } : {}), dp: { item: [0] } };
          return inst;
        });
        const flushed: TemplateInstance[] = [];
        const h = repeatHost(list, [], flushed, [], []);
        const r = keyedRepeatBinding(list, insts, 'id', ['a', 'b']);
        syncRepeat(h, r);
        assert.equal(reads, 2, `fs=${String(nonFs)} must still read all keys`);
        assert.deepEqual(flushed, insts, `fs=${String(nonFs)} must still reconcile all rows`);
      }

      // 4. Throwing flushRow inside reconcileByKey commits state.keys in lockstep with rep.instances
      //    and keeps the failed row's scope.u pending so retrying with the same item still flushes.
      const x1 = { id: 'x1', v: 1 };
      const x2 = { id: 'x2', v: 2 };
      const x3 = { id: 'x3', v: 3 };
      const x1Next = { id: 'x1', v: 10 };
      const x2Next = { id: 'x2', v: 20 };
      const x3Next = { id: 'x3', v: 30 };
      let throwList = [x1, x2, x3];
      const throwInsts = throwList.map((v) => {
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        return inst;
      });
      let failOnce = true;
      const retried: unknown[] = [];
      const throwHost = repeatHost(throwList, [], [], [], []);
      throwHost.$resolveValue = () => throwList;
      throwHost.$updateInstance = (inst) => {
        const val = inst.scope!.value;
        retried.push(val);
        if (failOnce && val === x2Next) {
          failOnce = false;
          throw new Error('flush failed');
        }
      };
      const throwRep = keyedRepeatBinding(throwList, throwInsts, 'id', ['x1', 'x2', 'x3']);
      // 3-way rotation (goes through reconcileByKey) with all items replaced.
      throwList = [x3Next, x2Next, x1Next];
      assert.throws(() => syncRepeat(throwHost, throwRep), /flush failed/);
      assert.deepEqual(throwRep.keyState!.keys, ['x3', 'x2', 'x1'], 'keys must stay committed in lockstep with reordered instances');
      assert.equal(throwRep.instances[0].scope!.u, 0, 'row 0 already flushed');
      assert.equal(throwRep.instances[1].scope!.u, 1, 'failed row 1 remains pending');
      assert.equal(throwRep.instances[2].scope!.u, 1, 'unflushed row 2 remains pending');

      // Retry with identical references must flush rows 1 and 2 (and skip already-flushed row 0).
      retried.length = 0;
      syncRepeat(throwHost, throwRep);
      assert.deepEqual(retried, [x2Next, x1Next]);

      // 5. Throwing DOM move inside reconcileByKey keeps instances/keys untouched so retry
      //    actually repairs the live DOM order (not merely committing keys positionally).
      const moveBox = new LinkedContainer();
      const moveAnchor = makeLinkedNode(8, 'anchor');
      moveBox.insertBefore(moveAnchor, null);
      const m1 = { id: 'm1', v: 1 };
      const m2 = { id: 'm2', v: 2 };
      const m3 = { id: 'm3', v: 3 };
      let moveList = [m1, m2, m3];
      const moveInsts = moveList.map((v) => {
        const el = makeLinkedNode(1, v.id);
        moveBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = moveBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failMove = true;
      const moveHost = repeatHost(moveList, [], [], [], []);
      moveHost.$resolveValue = () => moveList;
      moveHost.$insertInstanceBefore = (ref, cont, inst) => {
        if (failMove) {
          failMove = false;
          throw new Error('move failed');
        }
        insertLinkedInstanceBefore(ref, cont, inst);
      };
      const moveRep = keyedRepeatBinding(moveList, moveInsts, 'id', ['m1', 'm2', 'm3']);
      moveRep.container = moveBox as unknown as ParentNode & Node;
      moveRep.start = moveAnchor as unknown as Comment;
      moveList = [m3, m1, m2];
      assert.throws(() => syncRepeat(moveHost, moveRep), /move failed/);
      assert.deepEqual(moveBox.labels(), ['m1', 'm2', 'm3'], 'DOM unchanged after failed first move');
      assert.deepEqual(moveRep.keyState!.keys, ['m1', 'm2', 'm3'], 'key identity remains aligned with unmoved DOM');
      syncRepeat(moveHost, moveRep);
      assert.deepEqual(moveRep.keyState!.keys, ['m3', 'm1', 'm2']);
      assert.deepEqual(moveBox.labels(), ['m3', 'm1', 'm2'], 'retry repairs actual DOM order');

      // 6. Throwing insertion in pureBatch ($mb) on replacement and prepend leaves zero detached
      //    rows or stale keys in rep.instances/keyState so retry inserts into exact DOM order.
      const bpMeta = { h: '<li></li>', fs: 3 as const, dp: { item: [0] }, bp: [[], [], [], [], [], []] as unknown as TemplateInstance['meta']['bp'] };
      const bpBox = new LinkedContainer();
      const bpAnchor = makeLinkedNode(8, 'bp-anchor');
      bpBox.insertBefore(bpAnchor, null);
      const b1 = { id: 'b1' }, b2 = { id: 'b2' };
      const b3 = { id: 'b3' }, b4 = { id: 'b4' };
      const b0 = { id: 'b0' };
      let bpList = [b1, b2];
      const mkBpInst = (val: { id: string }) => {
        const el = makeLinkedNode(1, val.id);
        const inst = itemInstance(val);
        inst.meta = bpMeta;
        inst.container = bpBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      };
      const bpInsts = bpList.map((v) => {
        const inst = mkBpInst(v);
        bpBox.insertBefore(inst.nodes[0] as unknown as LinkedNode, null);
        return inst;
      });
      let failBatchInsert = false;
      const bpHost: RepeatHost = {
        ...repeatHost(bpList, [], [], [], []),
        $resolveValue: () => bpList,
        $removeInstance: (inst) => {
          for (const n of inst.nodes) {
            const ln = n as unknown as LinkedNode;
            ln.parentNode?.removeChild(ln);
          }
        },
        $insertInstanceBefore: insertLinkedInstanceBefore,
        $mb: (_rep, items, start, end, cont, out, outStart, ref, beforeInsert) => {
          let cursor = outStart;
          for (let i = start; i < end; i++) out[cursor++] = mkBpInst(items[i] as { id: string });
          if (beforeInsert) ref = beforeInsert();
          if (failBatchInsert) {
            failBatchInsert = false;
            throw new Error('batch insert failed');
          }
          for (let i = outStart; i < cursor; i++) insertLinkedInstanceBefore(ref, cont, out[i]);
          return cursor;
        },
      };
      const bpRep = keyedRepeatBinding(bpList, bpInsts, 'id', ['b1', 'b2']);
      bpRep.container = bpBox as unknown as ParentNode & Node;
      bpRep.start = bpAnchor as unknown as Comment;

      // 6a. Same-length full replacement throws during insertBefore: must not leave detached rows paired with stale keys.
      bpList = [b3, b4];
      failBatchInsert = true;
      assert.throws(() => syncRepeat(bpHost, bpRep), /batch insert failed/);
      assert.deepEqual(bpBox.labels(), []);
      assert.equal(bpRep.instances.length, 0);
      assert.deepEqual(bpRep.keyState!.keys, []);
      syncRepeat(bpHost, bpRep);
      assert.deepEqual(bpBox.labels(), ['b3', 'b4'], 'retry after failed pureBatch replacement populates DOM');
      assert.deepEqual(bpRep.keyState!.keys, ['b3', 'b4']);

      // 6b. Prepend throws during insertBefore: existing connected rows and keys stay intact and retry prepends cleanly.
      bpList = [b0, b3, b4];
      failBatchInsert = true;
      assert.throws(() => syncRepeat(bpHost, bpRep), /batch insert failed/);
      assert.deepEqual(bpBox.labels(), ['b3', 'b4']);
      assert.deepEqual(bpRep.keyState!.keys, ['b3', 'b4']);
      syncRepeat(bpHost, bpRep);
      assert.deepEqual(bpBox.labels(), ['b0', 'b3', 'b4'], 'retry after failed pureBatch prepend inserts in exact order');
      assert.deepEqual(bpRep.keyState!.keys, ['b0', 'b3', 'b4']);

      // 7. Failed move during [a,b,c] -> [c,a] must not leak `b` in state.map into a
      //    subsequent deletion-only full reconciliation to [b,c].
      const leakBox = new LinkedContainer();
      const leakAnchor = makeLinkedNode(8, 'leak-anchor');
      leakBox.insertBefore(leakAnchor, null);
      const la = { id: 'a' }, lb = { id: 'b' }, lc = { id: 'c' };
      let leakList = [la, lb, lc];
      const leakInsts = leakList.map((v) => {
        const el = makeLinkedNode(1, v.id);
        leakBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = leakBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failLeakMove = true;
      const leakHost: RepeatHost = {
        ...repeatHost(leakList, [], [], [], []),
        $resolveValue: () => leakList,
        $removeInstance: (inst) => {
          for (const n of inst.nodes) {
            const ln = n as unknown as LinkedNode;
            ln.parentNode?.removeChild(ln);
          }
        },
        $insertInstanceBefore: (ref, cont, inst) => {
          if (failLeakMove) {
            failLeakMove = false;
            throw new Error('leak move failed');
          }
          insertLinkedInstanceBefore(ref, cont, inst);
        },
      };
      const leakRep = keyedRepeatBinding(leakList, leakInsts, 'id', ['a', 'b', 'c']);
      leakRep.container = leakBox as unknown as ParentNode & Node;
      leakRep.start = leakAnchor as unknown as Comment;
      leakList = [lc, la];
      assert.throws(() => syncRepeat(leakHost, leakRep), /leak move failed/);
      assert.equal(leakRep.keyState!.map.size, 0, 'failed placement must clear scratch map');
      leakList = [lb, lc];
      syncRepeat(leakHost, leakRep, true);
      assert.deepEqual(leakBox.labels(), ['b', 'c'], 'surviving row b must not be deleted by stale map entry');
      assert.deepEqual(leakRep.keyState!.keys, ['b', 'c']);

      // 8. Throwing insertion after an earlier new run succeeded ([a,b,c] -> [x,a,y,b,c]:
      //    `y` inserts cleanly, then `x` throws) must roll back `y` so retry never duplicates it.
      const rbBox = new LinkedContainer();
      const rbAnchor = makeLinkedNode(8, 'rb-anchor');
      rbBox.insertBefore(rbAnchor, null);
      const ra = { id: 'a' }, rb = { id: 'b' }, rc = { id: 'c' };
      const rx = { id: 'x' }, ry = { id: 'y' };
      let rbList = [ra, rb, rc];
      const rbInsts = rbList.map((v) => {
        const el = makeLinkedNode(1, v.id);
        rbBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = rbBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failXInsert = true;
      const rbHost: RepeatHost = {
        ...repeatHost(rbList, [], [], [], []),
        $resolveValue: () => rbList,
        $createBlockInstance: (_b, scope, parent, cont) => {
          const id = (scope!.value as { id: string }).id;
          const el = makeLinkedNode(1, id);
          return {
            meta: rowMeta, scope, parent, container: cont,
            nodes: [el as unknown as Node],
            targets: [], conds: [], repeats: [],
          };
        },
        $removeInstance: (inst) => {
          for (const n of inst.nodes) {
            const ln = n as unknown as LinkedNode;
            ln.parentNode?.removeChild(ln);
          }
        },
        $insertInstanceBefore: (ref, cont, inst) => {
          const id = (inst.scope!.value as { id: string }).id;
          if (failXInsert && id === 'x') {
            failXInsert = false;
            throw new Error('x insert failed');
          }
          insertLinkedInstanceBefore(ref, cont, inst);
        },
      };
      const rbRep = keyedRepeatBinding(rbList, rbInsts, 'id', ['a', 'b', 'c']);
      rbRep.container = rbBox as unknown as ParentNode & Node;
      rbRep.start = rbAnchor as unknown as Comment;
      rbList = [rx, ra, ry, rb, rc];
      assert.throws(() => syncRepeat(rbHost, rbRep), /x insert failed/);
      assert.deepEqual(rbBox.labels(), ['a', 'b', 'c'], 'inserted y must be rolled back when x insertion throws');
      assert.deepEqual(rbRep.keyState!.keys, ['a', 'b', 'c']);
      syncRepeat(rbHost, rbRep);
      assert.deepEqual(rbBox.labels(), ['x', 'a', 'y', 'b', 'c'], 'retry inserts x and y exactly once without duplicating y');
      assert.deepEqual(rbRep.keyState!.keys, ['x', 'a', 'y', 'b', 'c']);

      // 9. Throwing fast-swap on nested key (`item.meta.id`): [a,b,c] -> [c,b,a] throws on first move;
      //    retrying the same collection must repair the DOM to [c,b,a] instead of short-circuiting.
      const fsBox = new LinkedContainer();
      const fsAnchor = makeLinkedNode(8, 'fs-anchor');
      fsBox.insertBefore(fsAnchor, null);
      const fa = { meta: { id: 'a' } }, fb = { meta: { id: 'b' } }, fc = { meta: { id: 'c' } };
      let fsList = [fa, fb, fc];
      const fsInsts = fsList.map((v) => {
        const el = makeLinkedNode(1, v.meta.id);
        fsBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = fsBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failFastSwap = true;
      const fsHost: RepeatHost = {
        ...repeatHost(fsList, [], [], [], []),
        $resolveValue: () => fsList,
        $insertInstanceBefore: (ref, cont, inst) => {
          if (failFastSwap) {
            failFastSwap = false;
            throw new Error('fast swap failed');
          }
          insertLinkedInstanceBefore(ref, cont, inst);
        },
      };
      const fsRep = keyedRepeatBinding(fsList, fsInsts, 'meta.id', ['a', 'b', 'c']);
      fsRep.container = fsBox as unknown as ParentNode & Node;
      fsRep.start = fsAnchor as unknown as Comment;
      fsList = [fc, fb, fa];
      assert.throws(() => syncRepeat(fsHost, fsRep), /fast swap failed/);
      assert.deepEqual(fsBox.labels(), ['a', 'b', 'c']);
      syncRepeat(fsHost, fsRep);
      assert.deepEqual(fsBox.labels(), ['c', 'b', 'a'], 'retry after throwing fast-swap repairs DOM order');
      assert.deepEqual(fsRep.keyState!.keys, ['c', 'b', 'a']);

      // 10. Partial multi-move failure ([a,b,c,d] -> [d,c,a,b] where moving `c` succeeds and `d` throws):
      //     restoring the original [a,b,c,d] references must repair the DOM back to [a,b,c,d].
      const pmBox = new LinkedContainer();
      const pmAnchor = makeLinkedNode(8, 'pm-anchor');
      pmBox.insertBefore(pmAnchor, null);
      const pa = { id: 'a' }, pb = { id: 'b' }, pc = { id: 'c' }, pd = { id: 'd' };
      let pmList = [pa, pb, pc, pd];
      const pmInsts = pmList.map((v) => {
        const el = makeLinkedNode(1, v.id);
        pmBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = pmBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failSecondMove = true;
      const pmHost: RepeatHost = {
        ...repeatHost(pmList, [], [], [], []),
        $resolveValue: () => pmList,
        $insertInstanceBefore: (ref, cont, inst) => {
          const id = (inst.scope!.value as { id: string }).id;
          if (failSecondMove && id === 'd') {
            failSecondMove = false;
            throw new Error('second move failed');
          }
          insertLinkedInstanceBefore(ref, cont, inst);
        },
      };
      const pmRep = keyedRepeatBinding(pmList, pmInsts, 'id', ['a', 'b', 'c', 'd']);
      pmRep.container = pmBox as unknown as ParentNode & Node;
      pmRep.start = pmAnchor as unknown as Comment;
      pmList = [pd, pc, pa, pb];
      assert.throws(() => syncRepeat(pmHost, pmRep), /second move failed/);
      assert.deepEqual(pmBox.labels(), ['c', 'a', 'b', 'd'], 'c already moved before d threw');
      pmList = [pa, pb, pc, pd];
      syncRepeat(pmHost, pmRep);
      assert.deepEqual(pmBox.labels(), ['a', 'b', 'c', 'd'], 'restoring original refs repairs DOM order after partial move throw');
      assert.deepEqual(pmRep.keyState!.keys, ['a', 'b', 'c', 'd']);

      // 11. Failed fast-swap followed by duplicate/invalid keys must restore DOM/instance
      //     alignment before positional fallback so rendered labels match item order [X1, X2, X3].
      const dSwapBox = new LinkedContainer();
      const dSwapAnchor = makeLinkedNode(8, 'ds-anchor');
      dSwapBox.insertBefore(dSwapAnchor, null);
      type LabeledRow = { id: string | number; label: string };
      let dSwapList: LabeledRow[] = [
        { id: 'a', label: 'A' },
        { id: 'b', label: 'B' },
        { id: 'c', label: 'C' },
      ];
      const dSwapInsts = dSwapList.map((v) => {
        const el = makeLinkedNode(1, v.label);
        dSwapBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = dSwapBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failDSwap = true;
      const dSwapHost: RepeatHost = {
        ...repeatHost(dSwapList, [], [], [], []),
        $resolveValue: () => dSwapList,
        $updateInstance: (inst) => {
          (inst.nodes[0] as unknown as LinkedNode).label = (inst.scope!.value as LabeledRow).label;
        },
        $insertInstanceBefore: (ref, cont, inst) => {
          if (failDSwap) {
            failDSwap = false;
            throw new Error('dswap failed');
          }
          insertLinkedInstanceBefore(ref, cont, inst);
        },
      };
      const dSwapRep = keyedRepeatBinding(dSwapList, dSwapInsts, 'id', ['a', 'b', 'c']);
      dSwapRep.container = dSwapBox as unknown as ParentNode & Node;
      dSwapRep.start = dSwapAnchor as unknown as Comment;
      dSwapList = [dSwapList[2], dSwapList[1], dSwapList[0]];
      assert.throws(() => syncRepeat(dSwapHost, dSwapRep), /dswap failed/);
      assert.deepEqual(dSwapBox.labels(), ['A', 'B', 'C']);
      // Retry with duplicate keys -> positional fallback must repair DOM alignment first.
      dSwapList = [
        { id: 'dup', label: 'X1' },
        { id: 'dup', label: 'X2' },
        { id: 'dup', label: 'X3' },
      ];
      syncRepeat(dSwapHost, dSwapRep);
      assert.deepEqual(dSwapBox.labels(), ['X1', 'X2', 'X3'], 'duplicate-key fallback after failed fast-swap displays items in order');
      assert.deepEqual(dSwapRep.keyState!.keys, []);

      // 12. Partially completed multi-move ([a,b,c,d] -> [d,c,a,b] failing on `d`) followed by
      //     invalid keys (NaN) must also restore DOM/instance alignment before positional fallback.
      const dMoveBox = new LinkedContainer();
      const dMoveAnchor = makeLinkedNode(8, 'dm-anchor');
      dMoveBox.insertBefore(dMoveAnchor, null);
      let dMoveList: LabeledRow[] = [
        { id: 'a', label: 'A' },
        { id: 'b', label: 'B' },
        { id: 'c', label: 'C' },
        { id: 'd', label: 'D' },
      ];
      const dMoveInsts = dMoveList.map((v) => {
        const el = makeLinkedNode(1, v.label);
        dMoveBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = dMoveBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failDMove = true;
      const dMoveHost: RepeatHost = {
        ...repeatHost(dMoveList, [], [], [], []),
        $resolveValue: () => dMoveList,
        $updateInstance: (inst) => {
          (inst.nodes[0] as unknown as LinkedNode).label = (inst.scope!.value as LabeledRow).label;
        },
        $insertInstanceBefore: (ref, cont, inst) => {
          if (failDMove && (inst.scope!.value as LabeledRow).id === 'd') {
            failDMove = false;
            throw new Error('dmove failed');
          }
          insertLinkedInstanceBefore(ref, cont, inst);
        },
      };
      const dMoveRep = keyedRepeatBinding(dMoveList, dMoveInsts, 'id', ['a', 'b', 'c', 'd']);
      dMoveRep.container = dMoveBox as unknown as ParentNode & Node;
      dMoveRep.start = dMoveAnchor as unknown as Comment;
      dMoveList = [dMoveList[3], dMoveList[2], dMoveList[0], dMoveList[1]];
      assert.throws(() => syncRepeat(dMoveHost, dMoveRep), /dmove failed/);
      assert.deepEqual(dMoveBox.labels(), ['C', 'A', 'B', 'D']);
      dMoveList = [
        { id: NaN, label: 'Y1' },
        { id: NaN, label: 'Y2' },
        { id: NaN, label: 'Y3' },
        { id: NaN, label: 'Y4' },
      ];
      syncRepeat(dMoveHost, dMoveRep);
      assert.deepEqual(dMoveBox.labels(), ['Y1', 'Y2', 'Y3', 'Y4'], 'invalid-key fallback after partial move displays items in order');
      assert.deepEqual(dMoveRep.keyState!.keys, []);

      // 13. Disposal failure ($removeInstance throws, e.g. author w-ref setter) after a successful
      //     move ([a,b,c,d] -> [b,c,a] moves `a`, then disposing `d` throws): state.d must stay true
      //     so restoring [a,b,c,d] repairs DOM order back to [a,b,c,d] instead of short-circuiting.
      const dispBox = new LinkedContainer();
      const dispAnchor = makeLinkedNode(8, 'disp-anchor');
      dispBox.insertBefore(dispAnchor, null);
      const da = { id: 'a' }, db = { id: 'b' }, dc = { id: 'c' }, dd = { id: 'd' };
      let dispList = [da, db, dc, dd];
      const dispInsts = dispList.map((v) => {
        const el = makeLinkedNode(1, v.id);
        dispBox.insertBefore(el, null);
        const inst = itemInstance(v);
        inst.meta = rowMeta;
        inst.container = dispBox as unknown as ParentNode & Node;
        inst.nodes = [el as unknown as Node];
        return inst;
      });
      let failDispose = true;
      const dispHost: RepeatHost = {
        ...repeatHost(dispList, [], [], [], []),
        $resolveValue: () => dispList,
        $insertInstanceBefore: insertLinkedInstanceBefore,
        $removeInstance: (inst) => {
          if (failDispose && (inst.scope!.value as { id: string }).id === 'd') {
            failDispose = false;
            throw new Error('dispose failed');
          }
          for (const n of inst.nodes) {
            const ln = n as unknown as LinkedNode;
            ln.parentNode?.removeChild(ln);
          }
        },
      };
      const dispRep = keyedRepeatBinding(dispList, dispInsts, 'id', ['a', 'b', 'c', 'd']);
      dispRep.container = dispBox as unknown as ParentNode & Node;
      dispRep.start = dispAnchor as unknown as Comment;
      dispList = [db, dc, da];
      assert.throws(() => syncRepeat(dispHost, dispRep), /dispose failed/);
      assert.deepEqual(dispBox.labels(), ['b', 'c', 'd', 'a'], 'a moved before disposing d threw');
      assert.equal(dispRep.keyState!.d, true, 'state.d stays pending when disposal fails after move');
      dispList = [da, db, dc, dd];
      syncRepeat(dispHost, dispRep);
      assert.deepEqual(dispBox.labels(), ['a', 'b', 'c', 'd'], 'restoring original refs repairs DOM order after disposal throw');
      assert.equal(dispRep.keyState!.d, false);
    } finally {
      console.warn = origWarn;
    }
  });

  test('failed keyed mount clears state.map so an increasing-key retry never removes live prefix or suffix rows', () => {
    const container = new LinkedContainer();
    const start = makeLinkedNode(8, 'wr');
    container.insertBefore(start, null);
    const rowMeta: TemplateInstance['meta'] = { h: '<li></li>', fs: 3, dp: { row: [1] } };
    type Item = { id: number; explode?: boolean };
    let items: Item[] = [{ id: 1 }, { id: 2 }, { id: 3 }, { id: 4 }];
    const removed: number[] = [];

    const host: RepeatHost = {
      $resolveValue: () => items,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => {
        const item = scope!.value as Item;
        if (item.explode) throw new Error('boom-mid-mount');
        return {
          meta: rowMeta, scope, parent, container: cont,
          nodes: [makeLinkedNode(1, `r-${item.id}`) as unknown as Node],
          targets: [], conds: [], repeats: [],
        };
      },
      $updateInstance: () => {},
      $removeInstance: (inst) => {
        removed.push((inst.scope!.value as Item).id);
        for (const n of inst.nodes) (n as unknown as LinkedNode).parentNode?.removeChild(n as unknown as LinkedNode);
      },
      $changeStructure: () => {},
      $insertInstanceBefore: insertLinkedInstanceBefore,
    };
    const owner: TemplateInstance = {
      meta: { h: '' }, container: container as unknown as ParentNode & Node,
      nodes: [], targets: [], conds: [], repeats: [],
    };
    const rep: RepeatBinding = {
      collection: 'rows', itemVar: 'row', blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: start as unknown as Comment, owner, instances: [],
      keyState: createRepeatKeyState('id'), synced: true,
    };

    syncRepeat(host, rep);
    assert.deepEqual(container.labels(), ['r-1', 'r-2', 'r-3', 'r-4']);

    // Middle replacement throws during mount, after populating state.map with keys 2 and 3.
    items = [items[0], { id: 99, explode: true }, items[3]];
    assert.throws(() => syncRepeat(host, rep), /boom-mid-mount/);
    assert.equal(rep.keyState!.map.size, 0, 'failed keyed mount must not retain stale map entries');

    // Retry with strictly increasing numeric keys (hits the increasing-key shortcut in collectRepeatKeys):
    // keys 1 and 2 are in the reused prefix and must NOT be removed as stale leftovers!
    removed.length = 0;
    items = [{ id: 1 }, { id: 2 }, { id: 5 }, { id: 6 }];
    syncRepeat(host, rep);
    assert.deepEqual(removed, [3, 4], 'only replaced keys 3 and 4 should be removed');
    assert.deepEqual(container.labels(), ['r-1', 'r-2', 'r-5', 'r-6']);
    assert.deepEqual(rep.keyState!.keys, [1, 2, 5, 6]);
  });

  test('bpUniform invariants across fresh batch mount, replacement, swap/delete, partial/fallback, clear/remount, and throwing patch retry', () => {
    const container = new LinkedContainer();
    const start = makeLinkedNode(8, 'wr');
    container.insertBefore(start, null);
    const bpMeta: TemplateInstance['meta'] = {
      h: '<li></li>', fs: 3, dp: { row: [1] },
      bp: [[], [0], [], ['label'], [], []],
    };
    type Row = { id: number; label: string; failPatch?: boolean };
    let items: Row[] = [{ id: 1, label: 'a' }, { id: 2, label: 'b' }, { id: 3, label: 'c' }];
    let forceMbFallback = false;
    let patchCalls = 0;
    const patchedLabels = new Map<TemplateInstance, string>();

    const makeRow = (item: Row, parent: TemplateInstance, cont: ParentNode & Node): TemplateInstance => {
      const node = makeLinkedNode(1, `${item.id}:${item.label}`);
      const inst: TemplateInstance = {
        meta: bpMeta,
        scope: { name: 'row', value: item, known: true, u: 0 },
        parent,
        container: cont,
        nodes: [node as unknown as Node],
        targets: [], conds: [], repeats: [],
      };
      patchedLabels.set(inst, item.label);
      return inst;
    };

    const host: RepeatHost = {
      $resolveValue: () => items,
      $hasStateRoot: () => true,
      $createBlockInstance: (_b, scope, parent, cont) => makeRow(scope!.value as Row, parent, cont),
      $mb: (rep, list, from, to, cont, out, outStart, ref, beforeInsert) => {
        if (forceMbFallback) return -1;
        const staged: TemplateInstance[] = [];
        for (let i = from; i < to; i++) staged.push(makeRow(list[i] as Row, rep.owner, cont));
        const insertRef = beforeInsert ? beforeInsert() : ref;
        for (let i = 0; i < staged.length; i++) {
          out[outStart + i] = staged[i];
          insertLinkedInstanceBefore(insertRef, cont, staged[i]);
        }
        return outStart + staged.length;
      },
      $bp: (_rep, instances, list, count, d0, d1, lo, hi) => {
        const step = count === 2 ? d1 - d0 : 1;
        for (let i = lo; i <= hi; i += step) {
          const row = list[i] as Row;
          if (row.failPatch) throw new Error('patch-failed');
          const inst = instances[i];
          patchCalls++;
          (inst.nodes[0] as unknown as LinkedNode).label = `${row.id}:${row.label}`;
          patchedLabels.set(inst, row.label);
          inst.scope!.u = 0;
        }
        return true;
      },
      $rr: (rep) => {
        for (const inst of rep.instances) {
          for (const n of inst.nodes) (n as unknown as LinkedNode).parentNode?.removeChild(n as unknown as LinkedNode);
        }
        rep.bpUniform = undefined;
        return true;
      },
      $updateInstance: (inst) => {
        const row = inst.scope!.value as Row;
        if (row.failPatch) throw new Error('patch-failed');
        patchCalls++;
        (inst.nodes[0] as unknown as LinkedNode).label = `${row.id}:${row.label}`;
        patchedLabels.set(inst, row.label);
      },
      $removeInstance: (inst) => {
        for (const n of inst.nodes) (n as unknown as LinkedNode).parentNode?.removeChild(n as unknown as LinkedNode);
      },
      $changeStructure: () => {},
      $insertInstanceBefore: insertLinkedInstanceBefore,
    };

    const owner: TemplateInstance = {
      meta: { h: '' }, container: container as unknown as ParentNode & Node,
      nodes: [], targets: [], conds: [], repeats: [],
    };
    const rep: RepeatBinding = {
      collection: 'rows', itemVar: 'row', blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: start as unknown as Comment, owner, instances: [],
      keyState: createRepeatKeyState('id'), synced: true,
    };

    // 1. Fresh batch mount sets bpUniform = true.
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, true);
    assert.deepEqual(container.labels(), ['1:a', '2:b', '3:c']);

    // 2. Full keyed replacement preserves bpUniform = true.
    items = [{ id: 10, label: 'x' }, { id: 20, label: 'y' }, { id: 30, label: 'z' }];
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, true);
    assert.deepEqual(container.labels(), ['10:x', '20:y', '30:z']);

    // 3. Keyed swap and delete via syncKeyedFast keep bpUniform = true.
    items = [items[2], items[1], items[0]];
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, true);
    assert.deepEqual(container.labels(), ['30:z', '20:y', '10:x']);

    items = [items[0], items[2]];
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, true);
    assert.deepEqual(container.labels(), ['30:z', '10:x']);

    // 4. Throwing patch clears bpUniform and leaves scope.u dirty so next sync retries pending row work!
    const failingRow: Row = { id: 10, label: 'x2', failPatch: true };
    items = [items[0], failingRow];
    assert.throws(() => syncRepeat(host, rep), /patch-failed/);
    assert.equal(rep.bpUniform, undefined, 'throwing patch must leave bpUniform cleared');
    assert.equal(rep.instances[1].scope!.u, 1, 'unpatched row must retain pending scope.u');

    // Fix the same item reference in place: next sync must NOT skip row 1 via uniform fast-path!
    failingRow.failPatch = false;
    patchCalls = 0;
    syncRepeat(host, rep);
    assert.equal(patchCalls, 1, 'next sync must retry the pending dirty row');
    assert.deepEqual(container.labels(), ['30:z', '10:x2']);

    // 5. Clear clears bpUniform; remount restores it.
    items = [];
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, undefined);
    assert.deepEqual(container.labels(), []);

    items = [{ id: 1, label: 'm1' }, { id: 2, label: 'm2' }];
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, true);

    // 6. Partial mount clears bpUniform.
    rep.partial = true;
    items = [{ id: 3, label: 'p3' }, { id: 4, label: 'p4' }];
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, undefined);
    rep.partial = undefined;

    // 7. Fallback mount ($mb returning -1) leaves bpUniform cleared.
    items = [];
    syncRepeat(host, rep);
    forceMbFallback = true;
    items = [{ id: 5, label: 'f5' }, { id: 6, label: 'f6' }];
    syncRepeat(host, rep);
    assert.equal(rep.bpUniform, undefined);
    assert.deepEqual(container.labels(), ['5:f5', '6:f6']);
  });
});
