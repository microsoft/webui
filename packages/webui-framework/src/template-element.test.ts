// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { FLUSH_UPDATES, RENDER_PENDING, REQUEST_UPDATE } from './render-scheduler.js';
import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import type { TemplateBlockMeta, TemplateMeta } from './template.js';
import { TEMPLATE_META_VERSION } from './template-types.js';
import type { RepeatBinding, TemplateInstance } from './element/types.js';
import { registerStreamingRootResume, resumeStreamingRoot } from './streaming-mode.js';
import { installRenderCompletionRuntime } from './render-completion-entry.js';

installRenderCompletionRuntime();

/**
 * `TemplateElement extends HTMLElement` at module scope, so `HTMLElement`
 * must exist globally before the module is evaluated — same mocking pattern
 * as `static-host.test.ts` and `streaming.test.ts`.
 */
Object.defineProperty(globalThis, 'HTMLElement', {
  value: class HTMLElement {
    tagName = '';
    get localName(): string { return this.tagName.toLowerCase(); }
    set localName(value: string) { this.tagName = value.toUpperCase(); }
    isConnected = false;
    childNodes: unknown[] = [];
    get firstChild(): unknown { return this.childNodes[0] ?? null; }
    children: unknown[] = [];
    shadowRoot = null;
    ownerDocument = document;
    _attrs: Record<string, string> = {};

    hasAttribute(name: string): boolean {
      return Object.prototype.hasOwnProperty.call(this._attrs, name);
    }

    getAttribute(name: string): string | null {
      return Object.prototype.hasOwnProperty.call(this._attrs, name) ? this._attrs[name] : null;
    }

    setAttribute(name: string, value: string): void {
      this._attrs[name] = String(value);
    }

    removeAttribute(name: string): void {
      delete this._attrs[name];
    }

    getRootNode(): Document {
      return this.ownerDocument;
    }

    contains(other: unknown): boolean {
      return other === this;
    }
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'document', {
  value: {
    nodeType: 9,
    readyState: 'loading',
    getElementById() {
      return null;
    },
    querySelector(selector: string) {
      // Matches the real streaming meta tag detection query in
      // streaming-mode.ts — asserted so this test breaks loudly if that
      // selector ever changes instead of silently detecting non-streaming.
      assert.equal(selector, 'meta[name="webui-streaming"][content="1"]');
      return { getAttribute: () => '1' };
    },
    querySelectorAll() {
      return [];
    },
  },
  configurable: true,
});

const dispatchedEvents: string[] = [];
Object.defineProperty(globalThis, 'window', {
  value: {
    __webui: { templates: {} },
    dispatchEvent(event: Event): boolean {
      dispatchedEvents.push(event.type);
      return true;
    },
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'customElements', {
  value: {
    get() {
      return undefined;
    },
  },
  configurable: true,
});

const { consumePendingParentState, TemplateElement, writeComplexProperty } = await import('./template-element.js');
const { blockRenderWork, unblockRenderWork, whenRendered } = await import('./render-completion.js');
const { registerTemplateData } = await import('./template.js');
const { activateTemplateDefinitions } = await import('./template-registry.js');
activateTemplateDefinitions();
const {
  ACTIVATION_ACTIVATED,
  ACTIVATION_ANCESTOR_BARRIER,
  ACTIVATION_MISSING_TEMPLATE,
  ACTIVATION_STATIC_HOST_OPT_OUT,
  resetStreamingModeForTests,
} = await import('./streaming-mode.js');
const {
  beginStreamingGate,
  markBoundaryPending,
  markBoundaryCommitted,
  __getLifecycleStateForTests,
  __resetLifecycleForTests,
} = await import('./lifecycle.js');

/** The activation hook the streaming coordinator invokes on a committed boundary. */
const STREAMING_BOUNDARY_ACTIVATE = Symbol.for('microsoft.webui.boundaryActivate');
const STREAMING_BOUNDARY_ABANDON = Symbol.for('microsoft.webui.boundaryAbandon');

/** Register template metadata for a tag exactly like `registerTemplateData()`. */
function registerTemplate(tag: string): void {
  (window as unknown as { __webui: { templates: Record<string, unknown> } }).__webui.templates[tag] = {
    v: 8,
    h: '<div></div>',
  };
}

interface PendingParentStateConsumer {
  $pp(replayAfterHydration: boolean): void;
}

test('condition evaluation retains owner, path table, and nested repeat scope across re-entrant calls', async () => {
  const { evalCondition } = await import('./template-element.js');
  const first = Object.assign(new TemplateElement(), { label: 'first' });
  const second = Object.assign(new TemplateElement(), { label: 'second' });
  const paths = ['label', ['child', 'label'], ['parent', 'label']];
  const scope = {
    name: 'child',
    value: { label: 'nested' },
    parent: { name: 'parent', value: { label: 'outer' } },
  };
  assert.equal(evalCondition(first, [[3, 0, 'first'], [0]], undefined, paths), true);
  assert.equal(evalCondition(first, [[3, 0, 'nested'], [1]], scope, paths), true);
  assert.equal(evalCondition(first, [[3, 0, 'outer'], [2]], scope, paths), true);
  assert.equal(evalCondition(second, [[3, 0, 'second'], [0]], undefined, paths), true);
  // Re-entrant nested condition evaluation restores outer host & path table.
  const nestedOk = evalCondition(
    first,
    [(resolve) => evalCondition(second, [[3, 0, 'second'], [0]], undefined, ['label']) && resolve(0) === 'first', [0]],
    undefined,
    paths,
  );
  assert.equal(nestedOk, true);
});

test('scope resolution distinguishes complete names from prefixes and retains readiness', () => {
  const host = Object.assign(new TemplateElement(), {
    itemized: { label: 'component' },
    item: { label: 'component fallback' },
  });
  const scope = {
    name: 'item', value: { label: 'local' }, known: false,
    parent: { name: 'items', value: { label: 'outer' }, known: true },
  };
  assert.equal(host.$resolveValue('item.label', scope), 'local');
  assert.equal(host.$resolveValue('items.label', scope), 'outer');
  assert.equal(host.$resolveValue('itemized.label', scope), 'component');
  assert.equal(host.$hasStateRoot('item.label', scope), false);
  assert.equal(host.$hasStateRoot('items.label', scope), true);
  assert.equal(host.$hasStateRoot('itemized.label', scope), true);
});

test('an unavailable inner scope shadows both an outer scope and component state', () => {
  const host = Object.assign(new TemplateElement(), { item: { label: 'component' } });
  const scope = {
    name: 'item', value: undefined, known: false,
    parent: { name: 'item', value: { label: 'outer' }, known: true },
  };
  assert.equal(host.$resolveValue('item.label', scope), undefined);
  assert.equal(host.$hasStateRoot('item.label', scope), false);
});

test('$hasStateRoot checks dotted path ownership on projected template state and partial scopes', () => {
  const tag = 'test-partial-root-check';
  registerTemplateData({
    [tag]: { v: TEMPLATE_META_VERSION, h: '<p></p>', tr: ['strings'] },
  });
  const host = new TemplateElement();
  (host as unknown as { localName: string }).localName = tag;
  host['$ai']({
    strings: {
      close: 'Localized Close',
      compact: { length: 2048 },
      list: [{ id: 'a' }],
    },
  });
  assert.equal(host.$hasStateRoot('strings'), true);
  assert.equal(host.$hasStateRoot('strings.close'), true);
  assert.equal(host.$hasStateRoot('strings.close.length'), true);
  assert.equal(host.$hasStateRoot('strings.compact.length'), true);
  assert.equal(host.$hasStateRoot('strings.list.length'), true);
  assert.equal(host.$hasStateRoot('strings.list.0.id'), true);
  assert.equal(host.$hasStateRoot('strings.title'), false);
  assert.equal(host.$hasStateRoot('strings.staticList'), false);
  assert.equal(host.$hasStateRoot('strings.toString'), false);

  // Explicit $st clears partiality so authoritative deletions apply.
  host['$st']('strings', {});
  assert.equal(host.$hasStateRoot('strings.close'), true);

  const partialScope = {
    name: 'project', value: { id: 'p1' }, known: true, partial: true,
  };
  assert.equal(host.$hasStateRoot('project', partialScope), true);
  assert.equal(host.$hasStateRoot('project.id', partialScope), true);
  assert.equal(host.$hasStateRoot('project.title', partialScope), false);

  const authoredScope = {
    name: 'item', value: { id: 'i1' }, known: true, partial: false,
  };
  assert.equal(host.$hasStateRoot('item.flagged', authoredScope), true);
});

test('$shouldApplyTemplateStateFromSSR honors existing host attributes including kebab-case names', () => {
  const tag = 'test-attr-precedence-check';
  registerTemplateData({
    [tag]: { v: TEMPLATE_META_VERSION, h: '<p></p>', tr: ['label', 'itemLabel', 'strings'] },
  });
  const host = new TemplateElement();
  (host as unknown as { localName: string }).localName = tag;
  host.setAttribute('label', 'Local');
  host.setAttribute('item-label', 'Local Item');
  host['$ai']({
    label: 'Global',
    itemLabel: 'Global Item',
    strings: { close: 'Close' },
  });
  assert.equal(host.$resolveValue('label'), undefined);
  assert.equal(host.$resolveValue('itemLabel'), undefined);
  assert.equal(host.$resolveValue('strings.close'), 'Close');
});

test('targeted reactive flush updates when a partial root exists even if an optional leaf is absent', () => {
  const tag = 'test-optional-leaf-flush';
  registerTemplateData({
    [tag]: { v: TEMPLATE_META_VERSION, h: '<p></p>', tr: ['strings'] },
  });
  const host = new TemplateElement();
  (host as unknown as { localName: string }).localName = tag;
  host['$ai']({ strings: { close: 'Close' } });
  // Strict partial check rejects unprojected sibling during hydration/reconnect.
  assert.equal(host.$hasStateRoot('strings.suffix'), false);
  // During a targeted reactive flush (e.g. deferred host with $guardUnknownState),
  // root presence is sufficient so genuinely absent optional leaves never freeze updates.
  let seenDuringFlush: boolean | undefined;
  let seenMissingRoot: boolean | undefined;
  const meta: TemplateMeta = {
    v: 8, h: '', tx: [[[0, 0], [0]]], dp: { count: [0] }, p: ['count'], tr: ['strings', 'count'],
  };
  const probe = { data: '' } as CharacterData;
  Object.defineProperty(probe, 'data', {
    get: () => '',
    set() {
      seenDuringFlush = host.$hasStateRoot('strings.suffix');
      seenMissingRoot = host.$hasStateRoot('serverOnly');
    },
  });
  Object.assign(host, {
    count: '1',
    $meta: meta,
    $ready: true,
    $gu: true,
    $root: { meta, container: null, nodes: [], targets: [probe], conds: [], repeats: [] },
  });
  (host as unknown as Record<symbol, (p: string) => void>)[Symbol.for('microsoft.webui.requestUpdate')]('count');
  (host as unknown as Record<symbol, () => void>)[Symbol.for('microsoft.webui.flushUpdates')]();
  assert.equal(seenDuringFlush, true);
  assert.equal(seenMissingRoot, false);
});

test('boundary activation preserves explicit setState $ds updates and attribute-owned template roots', () => {
  const tag = 'test-boundary-ds-attr';
  registerTemplateData({
    [tag]: { v: TEMPLATE_META_VERSION, h: '<p></p>', tr: ['label', 'serverOnly'], ds: ['strings'] },
  });
  const host = new TemplateElement();
  (host as unknown as { localName: string; $deferredSSR: boolean }).localName = tag;
  host.setAttribute('label', 'Local');
  // Pre-deferral attribute initialization (not recorded in $dr)
  host.attributeChangedCallback('label', null, 'Local');
  // Simulate deferred streamed host primed with older global bootstrap state
  (host as unknown as { $deferredSSR: boolean }).$deferredSSR = true;
  host['$ai']({
    serverOnly: 'Stale global',
    strings: { close: 'Stale global close' },
  });
  // Live setState before boundary activation updates descendant state
  host.setState({ strings: { close: 'Fresh live close' } });

  // Boundary commit resets primed global state and applies boundary state
  host['$pb']({
    label: 'Boundary global label',
    strings: { close: 'Older boundary close' },
  }, true);

  assert.equal(host.$resolveValue('label'), 'Local', 'attribute-owned root must survive boundary cleanup');
  assert.equal(host.$resolveValue('serverOnly'), undefined, 'stale global root must be cleared');
  assert.deepEqual(
    (host as unknown as { $ds?: Record<string, unknown> }).$ds,
    { strings: { close: 'Fresh live close' } },
    'explicit setState descendant state must win over older boundary state',
  );
});

test('$destroy retains $pr and $ds alongside retained component state', () => {
  const tag = 'test-destroy-retains-pr-ds';
  registerTemplateData({
    [tag]: { v: TEMPLATE_META_VERSION, h: '<p></p>', tr: ['strings'], ds: 1 },
  });
  const host = new TemplateElement();
  (host as unknown as { localName: string }).localName = tag;
  host['$ai']({ strings: { close: 'Close' }, extra: 42 });
  assert.equal(host.$hasStateRoot('strings.title'), false);

  host.$destroy();

  assert.equal(host.$hasStateRoot('strings.title'), false, '$pr must survive teardown while $templateState survives');
  assert.deepEqual(
    (host as unknown as { $ds?: Record<string, unknown> }).$ds,
    { strings: { close: 'Close' }, extra: 42 },
    '$ds must survive teardown for delayed reconnects',
  );
});

test('parent render flush keeps partial-path checks strict for synchronously activated deferred children', () => {
  const parentTag = 'test-flush-owner-parent';
  const childTag = 'test-flush-deferred-child';
  registerTemplateData({
    [parentTag]: { v: TEMPLATE_META_VERSION, h: '<p></p>', tr: ['strings'] },
    [childTag]: {
      v: TEMPLATE_META_VERSION,
      h: '<nested-leaf></nested-leaf>',
      l: [3, 0],
      tr: ['label', 'strings'],
      a: [
        ['model', 1, 0],
        ['closeLabel', 1, 1],
      ],
      ag: [[1, 0, 2]],
      dp: { strings: [0, 1] },
      p: [['strings', 'suffix'], ['strings', 'close']],
    },
  });

  class DeferredStaticChild extends TemplateElement {
    protected override $sd(): boolean { return true; }
    protected override $su(): boolean { return false; }
    protected override $ew(applied: boolean): void {
      if (applied) this.$activateDeferredSSR();
    }
    override setAttribute(name: string, value: string): void {
      const oldValue = this.getAttribute(name);
      super.setAttribute(name, value);
      this.attributeChangedCallback(name, oldValue, value);
    }
  }

  const nestedLeaf = {
    nodeType: 1,
    localName: 'nested-leaf',
    firstChild: null,
    lastChild: null,
    childNodes: [],
    nextSibling: null,
    hasAttribute: () => false,
    model: 'SSR value' as unknown,
    closeLabel: 'Initial' as unknown,
  };
  const child = new DeferredStaticChild();
  Object.assign(child, {
    localName: childTag,
    nodeType: 1,
    isConnected: true,
    childNodes: [nestedLeaf],
  });
  child.connectedCallback();
  assert.equal((child as unknown as { $deferredSSR: boolean }).$deferredSSR, true);
  child['$pb']({ strings: { close: 'Localized Close' } });

  const parentMeta: TemplateMeta = {
    v: 8, h: '<p></p>', a: [['label', 0, 0]], dp: { count: [0] }, p: ['count'], tr: ['strings', 'count'],
  };
  const parent = new TemplateElement();
  const parentRoot: TemplateInstance = {
    meta: parentMeta,
    container: null,
    nodes: [],
    targets: [child as unknown as Element],
    conds: [],
    repeats: [],
  };
  Object.assign(parent, {
    localName: parentTag,
    count: '1',
    $meta: parentMeta,
    $ready: true,
    $hydrated: true,
    $root: parentRoot,
  });
  parent['$ai']({ strings: { close: 'Parent Close' } });

  parent[REQUEST_UPDATE]('count');
  parent[FLUSH_UPDATES]();

  assert.equal((child as unknown as { $hydrated: boolean }).$hydrated, true);
  assert.equal(child.$resolveValue('label'), '1');
  assert.equal(nestedLeaf.closeLabel, 'Localized Close', 'present partial leaf should still be primed');
  assert.equal(
    nestedLeaf.model,
    'SSR value',
    'missing partial leaf must not pass parent render relaxation and overwrite nested SSR state with undefined',
  );
});

for (const wildcard of [false, true]) {
  test(`an unindexed reactive write preserves batching with wildcard=${wildcard}`, async () => {
    const applied: string[] = [];
    let fullRefreshes = 0;
    const makeProbe = (label: string) => {
      const node = { data: '' } as CharacterData;
      Object.defineProperty(node, 'data', {
        get: () => '',
        set() { applied.push(label); },
      });
      return node;
    };
    const meta: TemplateMeta = {
      v: 8,
      h: '',
      tx: wildcard
        ? [[[0, 0], [0]], [[0, 1], [1]]]
        : [[[0, 0], [0]]],
      dp: wildcard ? { derived: [0], computed: [1] } : { derived: [0] },
      p: wildcard ? ['derived', 'computed'] : ['derived'],
      tr: wildcard ? ['derived', 'computed'] : ['derived'],
    };
    const element = Object.assign(new TemplateElement(), {
      derived: 'd',
      ...(wildcard ? { computed: 'c' } : {}),
    });
    const root: TemplateInstance = {
      meta,
      container: null,
      nodes: [],
      targets: wildcard ? [makeProbe('derived'), makeProbe('computed')] : [makeProbe('derived')],
      conds: [],
      repeats: [],
    };
    Object.defineProperties(element, {
      $meta: { value: meta },
      $ready: { value: true },
      $root: { value: root },
      $on: { value: () => new Set(['derived', 'value']) },
      $updateInstance: { value(inst: TemplateInstance) {
        if (inst === root) fullRefreshes++;
      } },
    });
    element[REQUEST_UPDATE]('derived');
    element[REQUEST_UPDATE]('value');
    assert.equal(fullRefreshes, 0);
    assert.deepEqual(applied, []);
    await Promise.resolve();
    assert.deepEqual(applied, wildcard ? ['derived', 'computed'] : ['derived']);
    element[REQUEST_UPDATE]('value');
    await Promise.resolve();
    assert.deepEqual(applied, wildcard ? ['derived', 'computed', 'computed'] : ['derived']);
    element[REQUEST_UPDATE]();
    assert.equal(fullRefreshes, 1, 'explicit refresh remains synchronous');
  });
}

test('binding arrays reserve their compiled size instead of push-grown capacity', () => {
  const originalArray = globalThis.Array;
  const commentDescriptor = Object.getOwnPropertyDescriptor(document, 'createComment');
  const allocations = new Map<object, unknown[]>();
  const root = {
    nodeType: 11,
    firstChild: null,
    childNodes: [] as Node[],
    insertBefore(node: Node): Node {
      this.childNodes.push(node);
      return node;
    },
  };
  try {
    Object.defineProperty(document, 'createComment', {
      configurable: true,
      value: () => ({ nodeType: 8, data: '', parentNode: root }),
    });
    globalThis.Array = new Proxy(originalArray, {
      construct(target, args) {
        const array = Reflect.construct(target, args);
        allocations.set(array, args);
        return array;
      },
    });
    const host = new TemplateElement() as unknown as {
      $wire(root: Node, meta: TemplateMeta): TemplateInstance;
    };
    const instance = host.$wire(root as unknown as Node, {
      v: 8, h: '', c: [[[() => false, []], 0, [0, 0]]],
    });
    assert.deepEqual(allocations.get(instance.conds), [1]);
    assert.equal(instance.conds.length, 1);
    assert.equal((instance.conds[0] as Comment).nodeType, 8);
    assert.equal(instance.targets.length, 0);
    assert.equal(instance.repeats.length, 0);
  } finally {
    globalThis.Array = originalArray;
    if (commentDescriptor) Object.defineProperty(document, 'createComment', commentDescriptor);
    else Reflect.deleteProperty(document, 'createComment');
  }
});

test('static dp maps dispatch multi-root updates directly without allocating instance path Maps', () => {
  const meta: TemplateMeta = {
    v: 8,
    h: '',
    tx: [[[0, 0], [0]], [[0, 1], [1]]],
    a: [['title', 0, 0]],
    dp: { first: [0, 2], second: [1] },
    p: ['first', 'second'],
    tr: ['first', 'second'],
  };
  const make = (first: string, second: string) => {
    const attrs: Record<string, string> = {};
    const t0 = { data: '' } as CharacterData;
    const t1 = { data: '' } as CharacterData;
    const el = {
      localName: 'div',
      getAttribute: (n: string) => attrs[n] ?? null,
      setAttribute: (n: string, v: string) => { attrs[n] = v; },
      removeAttribute: (n: string) => { delete attrs[n]; },
    } as unknown as Element;
    const host = Object.assign(new TemplateElement(), { first, second });
    Object.defineProperties(host, {
      $meta: { value: meta },
      $ready: { value: true },
      $root: { value: { meta, container: null, nodes: [], targets: [t0, t1, el], conds: [], repeats: [] } },
      $on: { value: () => new Set(['first', 'second']) },
    });
    return { host, t0, t1, attrs };
  };
  const OriginalMap = globalThis.Map;
  let mapAllocations = 0;
  let a: ReturnType<typeof make>;
  let b: ReturnType<typeof make>;
  try {
    globalThis.Map = new Proxy(OriginalMap, {
      construct(target, args) {
        mapAllocations++;
        return Reflect.construct(target, args);
      },
    });
    a = make('alpha', 'beta');
    b = make('gamma', 'delta');
    a.host[REQUEST_UPDATE]('first');
    a.host[FLUSH_UPDATES]();
    b.host[REQUEST_UPDATE]('second');
    b.host[FLUSH_UPDATES]();
    a.host.$changeStructure();
    a.host.first = 'updated';
    a.host[REQUEST_UPDATE]('first');
    a.host[FLUSH_UPDATES]();
  } finally {
    globalThis.Map = OriginalMap;
  }
  assert.equal(mapAllocations, 0, 'multi-root dp dispatch and $changeStructure allocate zero Maps');
  assert.equal(a.t0.data, 'updated');
  assert.equal(a.attrs.title, 'updated');
  assert.equal(a.t1.data, '', 'untouched root binding is never visited');
  assert.equal(b.t1.data, 'delta');
  assert.equal(b.t0.data, '');
});

test('body-only writes can reach a text-only conditional with an empty SSR range', () => {
  const toggled: number[] = [];
  const meta: TemplateMeta = {
    v: 8,
    h: '',
    l: [1],
    c: [
      [[() => true, [4]], 0, [0, 0]],
      [[() => false, [5]], 1, [0, 0]],
      [[() => false, [5]], 2, [0, 0]],
      [[() => false, [5]], 3, [0, 0]],
    ],
    dp: {
      show: [0],
      hidden: [1, 2, 3],
      details: [-1],
      unmounted: [-2],
      probe: [-3],
      staticBody: [-4],
    },
    p: ['details', 'unmounted', 'probe', 'staticBody', 'show', 'hidden'],
    b: [
      { h: '', tx: [[[0, 0], [0, 0]]], dp: { details: [0] } },
      { h: '', tx: [[[0, 0], [1]]], dp: { unmounted: [0] } },
      { h: '', tx: [[[0, 0], [2]]], dp: { probe: [0] } },
      { h: '<span></span>', tx: [[[1, 0], [3]]], dp: { staticBody: [0] } },
    ],
  };
  const ssrChildren: Array<{ nodeType: number; data: string; parentNode: unknown; nextSibling: unknown }> = [];
  const ssrRoot = {
    nodeType: 11,
    firstChild: null as unknown,
    removeChild(node: typeof ssrChildren[number]) {
      const idx = ssrChildren.indexOf(node);
      if (idx >= 0) ssrChildren.splice(idx, 1);
      ssrRoot.firstChild = ssrChildren[0] ?? null;
      for (let i = 0; i < ssrChildren.length; i++) ssrChildren[i].nextSibling = ssrChildren[i + 1] ?? null;
    },
  };
  for (let i = 0; i < 4; i++) {
    ssrChildren.push(
      { nodeType: 8, data: 'wc', parentNode: ssrRoot, nextSibling: null },
      { nodeType: 8, data: '/wc', parentNode: ssrRoot, nextSibling: null },
    );
  }
  ssrRoot.firstChild = ssrChildren[0];
  for (let i = 0; i < ssrChildren.length; i++) ssrChildren[i].nextSibling = ssrChildren[i + 1] ?? null;

  const host = new TemplateElement();
  const origToggle = TemplateElement.prototype['$toggleCond'];
  Object.defineProperties(host, {
    $meta: { value: meta },
    $on: { value: () => new Set(['show', 'details', 'hidden', 'unmounted', 'probe', 'staticBody']) },
  });
  const root = (host as unknown as { $hydrate(r: Node, m: TemplateMeta): TemplateInstance })
    .$hydrate(ssrRoot as unknown as Node, meta);
  // Simulate cond 1 already reconciled to known-false before testing body writes.
  origToggle.call(host, root, 1, false, false);
  Object.defineProperties(host, {
    $root: { value: root },
    $ready: { value: true },
    $toggleCond: { value(owner: TemplateInstance, index: number, rk?: boolean, cs?: boolean) {
      toggled.push(owner.meta.c![index][1] as number);
      // Skip DOM creation when cond 0 evaluates true in this mock environment.
      if (index !== 0) origToggle.call(host, owner, index, rk, cs);
    } },
  });

  host[REQUEST_UPDATE]('details');
  host[FLUSH_UPDATES]();
  assert.deepEqual(toggled, [0], 'empty SSR text-only cond reconciles on body write');

  toggled.length = 0;
  host[REQUEST_UPDATE]('unmounted');
  host[REQUEST_UPDATE]('staticBody');
  host[FLUSH_UPDATES]();
  assert.deepEqual(toggled, [], 'known-null and non-empty-h conds ignore body-only writes');

  host[REQUEST_UPDATE]('probe');
  host[FLUSH_UPDATES]();
  assert.deepEqual(toggled, [2]);
  assert.equal(root.conds[2] && 'meta' in root.conds[2], false);

  toggled.length = 0;
  host[REQUEST_UPDATE]('probe');
  host[FLUSH_UPDATES]();
  assert.deepEqual(toggled, [], 'provisional tracking ends once reconciled to null');
});

test('provisional body paths do not imply a conditional presence mismatch', async (t) => {
  const { reportHydrationMismatch } = await import('./hydration-mismatch.js');
  const meta: TemplateMeta = {
    v: 8,
    h: '',
    c: [
      [[() => true, []], 0, [0, 0]],
      [[() => true, [1]], 1, [0, 0]],
    ],
    dp: { details: [-1], show: [1] },
    p: ['details', ['show', 'enabled']],
    b: [
      { h: '', tx: [[[0, 0], [0]]], dp: { details: [0] } },
      { h: '<span></span>' },
    ],
  };
  const anchor0 = { nodeType: 8, data: 'wc' } as unknown as Comment;
  const anchor1 = { nodeType: 8, data: 'wc' } as unknown as Comment;
  const root: TemplateInstance = {
    meta, container: null, nodes: [], targets: [], conds: [anchor0, anchor1], repeats: [],
  };
  const warnings: string[] = [];
  t.mock.method(console, 'warn', (message: string) => { warnings.push(message); });
  const ctx = { resolveValue: () => '', resolveParts: () => '', ownerMeta: meta };
  reportHydrationMismatch('test-empty-ssr-body', new Set(['details']), root, ctx);
  assert.deepEqual(warnings, [], 'an empty body write cannot prove a presence mismatch');
  assert.equal(root.conds[0], anchor0, 'diagnostics must not reconcile the view');

  reportHydrationMismatch('test-ssr-presence', new Set(['show']), root, ctx);
  assert.equal(warnings.length, 1, 'writes to condition dependencies must still report missing content');
  assert.match(warnings[0], /"show"/);
  warnings.length = 0;
  const textMeta: TemplateMeta = {
    ...meta,
    tx: [[[0, 0], [0]]],
    dp: { details: [0, -1], show: [2] },
  };
  const rootWithText: TemplateInstance = {
    ...root,
    meta: textMeta,
    targets: [{ data: 'server' } as Text],
  };
  reportHydrationMismatch('test-ssr-text', new Set(['details']), rootWithText, { ...ctx, ownerMeta: textMeta });
  assert.equal(warnings.length, 1, 'a provisional condition must not hide a real text mismatch');
});

test('SSR text without a neighboring dynamic marker allocates no topology array', () => {
  const original = globalThis.Int32Array;
  const text = { nodeType: 3, previousSibling: null, nextSibling: null };
  const paragraph = {
    nodeType: 1, localName: 'p', firstChild: text, lastChild: text,
    childNodes: [text], nextSibling: null as unknown,
    hasAttribute: () => false,
  };
  const end = { nodeType: 8, data: '/wc', nextSibling: null };
  const start = { nodeType: 8, data: 'wc', nextSibling: end, parentNode: null as unknown };
  paragraph.nextSibling = start;
  const root = {
    nodeType: 11, firstChild: paragraph, childNodes: [paragraph, start, end],
    removeChild(node: unknown) {
      this.childNodes.splice(this.childNodes.indexOf(node as typeof end), 1);
    },
  };
  start.parentNode = root;
  Object.assign(end, { parentNode: root });
  let allocations = 0;
  try {
    globalThis.Int32Array = new Proxy(original, {
      construct(target, args) {
        allocations++;
        return Reflect.construct(target, args);
      },
    });
    const host = new TemplateElement() as unknown as {
      $hydrate(root: Node, meta: TemplateMeta): TemplateInstance;
    };
    const instance = host.$hydrate(root as unknown as Node, {
      v: 8, h: '<p></p>', l: [3, 1],
      tx: [[[1, 0], ['hello']]],
      c: [[[() => false, []], 0, [0, 1]]],
    });
    assert.equal(instance.targets[0], text);
    assert.equal(instance.conds.length, 1);
    assert.equal(allocations, 0);
  } finally {
    globalThis.Int32Array = original;
  }
});

test('registered constructors retain attribute names, not complete template metadata', () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const constructors = new Map<string, CustomElementConstructor>();
  Object.defineProperty(globalThis, 'customElements', {
    configurable: true,
    value: {
      get: (tag: string) => constructors.get(tag),
      define: (tag: string, ctor: CustomElementConstructor) => constructors.set(tag, ctor),
    },
  });
  const tag = 'collectible-template';
  const metadata: TemplateMeta = { v: 8, h: '<span></span>', tr: ['displayValue', 'title'] };
  window.__webui!.templates![tag] = metadata;
  class CollectibleTemplate extends TemplateElement {
    static readonly observedAttributes = ['title'];

    templateMetadata(): TemplateMeta | undefined {
      return this.$cm();
    }
  }
  try {
    CollectibleTemplate.define(tag);
    assert.deepEqual(CollectibleTemplate.observedAttributes, ['title', 'display-value']);
    assert.equal(Object.getOwnPropertyDescriptor(CollectibleTemplate, 'observedAttributes')?.get, undefined);
    const element = new CollectibleTemplate();
    let constructorReads = 0;
    Object.defineProperties(element, {
      localName: { value: tag },
      constructor: { get() { constructorReads++; return CollectibleTemplate; } },
    });
    assert.equal(element.templateMetadata(), metadata);
    assert.equal(constructorReads, 0, 'Native host identity replaces the constructor-to-tag registry');

    delete window.__webui!.templates![tag];
    assert.equal(element.templateMetadata(), undefined);
    assert.deepEqual(CollectibleTemplate.observedAttributes, ['title', 'display-value']);

    const refreshed: TemplateMeta = { v: 8, h: metadata.h, tr: ['displayValue', 'title'] };
    registerTemplateData({ [tag]: refreshed });
    const next = new CollectibleTemplate();
    Object.defineProperty(next, 'localName', { value: tag });
    assert.equal(next.templateMetadata(), refreshed);
    next.attributeChangedCallback('display-value', null, 'restored');
    assert.equal(next.$resolveValue('displayValue'), 'restored');
  } finally {
    delete window.__webui!.templates![tag];
    if (previous) Object.defineProperty(globalThis, 'customElements', previous);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

for (const wildcard of [false, true]) {
  test(`unmounted template state preserves unrelated SSR bindings (wildcard: ${wildcard})`, () => {
    const updated: string[] = [];
    const probe = (label: string) => {
      const node = { data: '' } as CharacterData;
      Object.defineProperty(node, 'data', {
        get: () => '',
        set() { updated.push(label); },
      });
      return node;
    };
    const meta: TemplateMeta = {
      v: 8,
      h: '',
      tx: wildcard ? [[[0, 0], [0]]] : undefined,
      dp: wildcard ? { computed: [0] } : undefined,
      p: wildcard ? ['computed'] : undefined,
      tr: wildcard ? ['deferredValue', 'computed'] : ['deferredValue'],
    };
    const element = Object.assign(new TemplateElement(), wildcard ? { computed: 'wc' } : {});
    const root: TemplateInstance = {
      meta, container: null, nodes: [], targets: wildcard ? [probe('wc')] : [], conds: [], repeats: [],
    };
    Object.defineProperties(element, {
      $ready: { value: true },
      $root: { value: root },
      $meta: { value: meta },
      $updateInstance: { value() { updated.push('root'); } },
    });

    element.setState({ deferredValue: 'Loaded before the body mounts' });
    assert.equal(element.$resolveValue('deferredValue'), 'Loaded before the body mounts');
    assert.equal(updated.length, wildcard ? 1 : 0);
    if (wildcard) assert.equal(updated[0], 'wc');

    updated.length = 0;
    element[REQUEST_UPDATE]('untracked.path');
    element[FLUSH_UPDATES]();
    assert.equal(updated.length, wildcard ? 1 : 0, 'unindexed writes avoid a full update');
    if (wildcard) assert.equal(updated[0], 'wc');
    element[REQUEST_UPDATE]();
    assert.equal(updated.length, wildcard ? 2 : 1, 'an explicit full update still visits the root');
    assert.equal(updated[updated.length - 1], 'root');
  });
}

test('an observable without live bindings does not trigger a full template update', () => {
  const names = new Set(['deferredValue']);
  class DormantObservable extends TemplateElement {
    protected override $on(): Set<string> { return names; }
  }
  const element = new DormantObservable();
  let updates = 0;
  const meta: TemplateMeta = { v: 8, h: '' };
  Object.defineProperties(element, {
    $ready: { value: true },
    $meta: { value: meta },
    $root: { value: { meta, container: null, nodes: [], targets: [], conds: [], repeats: [] } },
    $updateInstance: { value() { updates++; } },
  });
  element[REQUEST_UPDATE]('deferredValue');
  element[FLUSH_UPDATES]();
  assert.equal(updates, 0);
});

test('a rejected binding releases the flush gate and preserves re-entrant updates', () => {
  const originalQueue = globalThis.queueMicrotask;
  const queued: VoidFunction[] = [];
  globalThis.queueMicrotask = callback => { queued.push(callback); };
  const meta: TemplateMeta = {
    v: 8, h: '', tx: [[[0, 0], [0]], [[0, 1], [1]]], dp: { raw: [0], count: [1] }, p: ['raw', 'count'],
  };
  const element = Object.assign(new TemplateElement(), { raw: 'a', count: '1' });
  let updates = 0;
  const failure = new TypeError('TrustedHTML required');
  const failingNode = { data: '' } as CharacterData;
  Object.defineProperty(failingNode, 'data', {
    get: () => '',
    set() {
      element[REQUEST_UPDATE]('count');
      throw failure;
    },
  });
  const okNode = { data: '' } as CharacterData;
  Object.defineProperty(okNode, 'data', {
    get: () => '',
    set() { updates++; },
  });
  Object.defineProperties(element, {
    $ready: { value: true },
    $meta: { value: meta },
    $on: { value: () => new Set(['raw', 'count']) },
    $root: { value: { meta, container: null, nodes: [], targets: [failingNode, okNode], conds: [], repeats: [] } },
  });
  try {
    element[REQUEST_UPDATE]('raw');
    assert.equal(queued.length, 1);
    assert.throws(() => queued.shift()!(), failure);
    assert.equal(queued.length, 1);
    queued.shift()!();
    assert.equal(updates, 1);
    assert.equal(queued.length, 0);
    element[REQUEST_UPDATE]('count');
    assert.equal(queued.length, 1);
    queued.shift()!();
    assert.equal(updates, 2);
    assert.equal(queued.length, 0);
  } finally {
    globalThis.queueMicrotask = originalQueue;
  }
});

test('single and paired dirty paths allocate no collection and promotion preserves reentrant writes', () => {
  const applied: string[] = [];
  const meta: TemplateMeta = {
    v: 8, h: '',
    tx: [[[0, 0], [0]], [[0, 1], [1]], [[0, 2], [2]]],
    dp: { first: [0], second: [1], third: [2] },
    p: ['first', 'second', 'third'],
  };
  const element = Object.assign(new TemplateElement(), { first: '1', second: '2', third: '3' });
  const makeNode = (name: string) => {
    const node = { data: '' } as CharacterData;
    Object.defineProperty(node, 'data', {
      get: () => '',
      set() {
        applied.push(name);
        if (applied.length === 1) element[REQUEST_UPDATE]('first');
      },
    });
    return node;
  };
  Object.defineProperties(element, {
    $ready: { value: true },
    $meta: { value: meta },
    $on: { value: () => new Set(['first', 'second', 'third']) },
    $root: { value: { meta, container: null, nodes: [], targets: [makeNode('first'), makeNode('second'), makeNode('third')], conds: [], repeats: [] } },
  });
  element[REQUEST_UPDATE]('first');
  element[REQUEST_UPDATE]('first');
  assert.equal(element['$dp'], 'first');
  assert.equal(element['$dp2'], undefined);
  element[REQUEST_UPDATE]('second');
  element[REQUEST_UPDATE]('second');
  assert.equal(element['$dp'], 'first');
  assert.equal(element['$dp2'], 'second');
  element[REQUEST_UPDATE]('third');
  assert.deepEqual(element['$dp'], new Set(['first', 'second', 'third']));
  assert.equal(element['$dp2'], undefined);
  element[FLUSH_UPDATES]();
  assert.deepEqual(applied, ['first', 'second', 'third', 'first']);
  assert.equal(element['$dp'], null);
  assert.equal(element['$dp2'], undefined);
});

test('flat reactive plans are shared without allocating instance indexes', () => {
  const meta: TemplateMeta = {
    v: 8, h: '', tx: [[[0, 0], [0]]], dp: { value: [0] }, p: ['value'], tr: ['value'],
  };
  const make = (value: string) => {
    const element = Object.assign(new TemplateElement(), { value });
    const node = { data: '' } as CharacterData;
    Object.defineProperties(element, {
      $meta: { value: meta },
      $ready: { value: true },
      $root: { value: {
        meta, container: null, nodes: [node], targets: [node], conds: [], repeats: [],
      } },
      $on: { value: () => new Set(['value']) },
    });
    element[REQUEST_UPDATE]('value');
    element[FLUSH_UPDATES]();
    return { element, node };
  };
  const OriginalMap = globalThis.Map;
  let allocations = 0;
  let first: ReturnType<typeof make>;
  let second: ReturnType<typeof make>;
  try {
    globalThis.Map = new Proxy(OriginalMap, {
      construct(target, args) {
        allocations++;
        return Reflect.construct(target, args);
      },
    });
    first = make('first');
    second = make('second');
  } finally {
    globalThis.Map = OriginalMap;
  }
  assert.equal(allocations, 0);
  assert.equal(first.node.data, 'first');
  assert.equal(second.node.data, 'second');
  second.element.value = 'changed';
  second.element[REQUEST_UPDATE]('value');
  second.element[FLUSH_UPDATES]();
  assert.equal(first.node.data, 'first');
  assert.equal(second.node.data, 'changed');
});

test('static dp plan preserves wildcard updates for an authored non-observable value', () => {
  class ComputedHost extends TemplateElement {
    get computed(): string { return 'derived'; }
    protected override $on(): Set<string> { return new Set(['trigger']); }
  }
  const element = new ComputedHost();
  const node = { data: '' } as CharacterData;
  const meta: TemplateMeta = {
    v: 8, h: '', tx: [[[0, 0], [0]]], dp: { computed: [0] }, p: ['computed'], tr: ['computed'],
  };
  Object.defineProperties(element, {
    $meta: { value: meta },
    $ready: { value: true },
    $root: { value: {
      meta, container: null, nodes: [node], targets: [node], conds: [], repeats: [],
    } },
  });
  element[REQUEST_UPDATE]('trigger');
  element[FLUSH_UPDATES]();
  assert.equal(node.data, 'derived');
});

test('a shared plan stops when a binding destroys its current root', () => {
  const element = Object.assign(new TemplateElement(), { value: 'changed' });
  const first = { data: '' } as CharacterData;
  const second = { data: '' } as CharacterData;
  const meta: TemplateMeta = {
    v: 8, h: '', tx: [[[0, 0], [0]], [[0, 1], [0]]], dp: { value: [0, 1] }, p: ['value'], tr: ['value'],
  };
  const root: TemplateInstance = {
    meta, container: null, nodes: [first, second],
    targets: [first, second], conds: [], repeats: [],
  };
  Object.defineProperties(element, {
    $meta: { value: meta },
    $ready: { value: true },
    $root: { value: root, writable: true },
    $on: { value: () => new Set(['value']) },
  });
  Object.defineProperty(first, 'data', {
    get: () => '',
    set() {
      element['$root'] = null;
      root.targets.length = 0;
    },
  });
  element[REQUEST_UPDATE]('value');
  assert.doesNotThrow(() => element[FLUSH_UPDATES]());
  assert.equal(second.data, '');
});

for (const paths of [
  ['raw', 'count'],
  ['before', 'raw', 'count'],
  ['raw', 'otherRaw', 'count'],
]) {
  test(`a rejected binding preserves the remaining queued paths: ${paths.join(', ')}`, () => {
    const originalQueue = globalThis.queueMicrotask;
    const queued: VoidFunction[] = [];
    globalThis.queueMicrotask = callback => { queued.push(callback); };
    const allPaths = [...paths, 'reentrant'];
    const dp: Record<string, number[]> = {};
    const tx = allPaths.map((_, i) => [[0, i], [i]] as [[number, number], number[]]);
    allPaths.forEach((p, i) => { dp[p] = [i]; });
    const meta: TemplateMeta = { v: 8, h: '', tx, dp, p: allPaths };
    const element = new TemplateElement();
    const applied: string[] = [];
    const failures: string[] = [];
    const failure = new TypeError('TrustedHTML required');
    const targets = allPaths.map(path => {
      (element as unknown as Record<string, unknown>)[path] = path;
      const node = { data: '' } as CharacterData;
      Object.defineProperty(node, 'data', {
        get: () => '',
        set() {
          if (path === 'raw' || path === 'otherRaw') {
            failures.push(path);
            element[REQUEST_UPDATE]('count');
            element[REQUEST_UPDATE]('reentrant');
            throw failure;
          }
          applied.push(path);
        },
      });
      return node;
    });
    Object.defineProperties(element, {
      $ready: { value: true },
      $meta: { value: meta },
      $on: { value: () => new Set(allPaths) },
      $root: { value: { meta, container: null, nodes: [], targets, conds: [], repeats: [] } },
    });
    try {
      for (const path of paths) element[REQUEST_UPDATE](path);
      assert.equal(queued.length, 1);
      assert.throws(() => queued.shift()!(), failure);
      if (paths.includes('otherRaw')) {
        assert.equal(queued.length, 1);
        assert.throws(() => queued.shift()!(), failure);
      }
      assert.equal(queued.length, 1);
      queued.shift()!();
      assert.deepEqual(failures, paths.filter(path => path.toLowerCase().includes('raw')));
      assert.deepEqual(applied.filter(path => path === 'before'), paths.filter(path => path === 'before'));
      assert.ok(applied.includes('count'));
      assert.ok(applied.includes('reentrant'));
      assert.equal(queued.length, 0);
    } finally {
      globalThis.queueMicrotask = originalQueue;
    }
  });
}

test('a rejected binding does not drop a later path queued before the flush', () => {
  const originalQueue = globalThis.queueMicrotask;
  const queued: VoidFunction[] = [];
  globalThis.queueMicrotask = callback => { queued.push(callback); };
  const meta: TemplateMeta = {
    v: 8, h: '', tx: [[[0, 0], [0]], [[0, 1], [1]]], dp: { raw: [0], count: [1] }, p: ['raw', 'count'],
  };
  const element = Object.assign(new TemplateElement(), { raw: 'a', count: '1' });
  const applied: string[] = [];
  const failure = new TypeError('TrustedHTML required');
  const rawNode = { data: '' } as CharacterData;
  Object.defineProperty(rawNode, 'data', {
    get: () => '',
    set() { throw failure; },
  });
  const countNode = { data: '' } as CharacterData;
  Object.defineProperty(countNode, 'data', {
    get: () => '',
    set() { applied.push('count'); },
  });
  Object.defineProperties(element, {
    $ready: { value: true },
    $meta: { value: meta },
    $on: { value: () => new Set(['raw', 'count']) },
    $root: { value: { meta, container: null, nodes: [], targets: [rawNode, countNode], conds: [], repeats: [] } },
  });
  try {
    element[REQUEST_UPDATE]('raw');
    element[REQUEST_UPDATE]('count');
    assert.equal(queued.length, 1);
    assert.throws(() => queued.shift()!(), failure);
    assert.equal(queued.length, 1);
    queued.shift()!();
    assert.deepEqual(applied, ['count']);
    assert.equal(queued.length, 0);
  } finally {
    globalThis.queueMicrotask = originalQueue;
  }
});

test('imperative client mount of an SSR-only elided template (se: 1) emits an actionable dev warning', () => {
  const tag = 'test-ssr-elided-dev-warn';
  const meta: TemplateMeta = { v: 8, h: '', se: 1, l: [0] };
  registerTemplateData({ [tag]: meta });
  const warnings: string[] = [];
  const origWarn = console.warn;
  console.warn = (...args: unknown[]) => { warnings.push(args.map(String).join(' ')); };
  const host = new TemplateElement() as InstanceType<typeof TemplateElement> & {
    localName: string;
    isConnected: boolean;
    childNodes: Node[];
    attributes: Attr[];
    getAttribute: (n: string) => string | null;
    hasAttribute: (n: string) => boolean;
    ownerDocument: Document;
  };
  Object.defineProperties(host, {
    localName: { value: tag },
    isConnected: { value: true },
    childNodes: { value: [] },
    attributes: { value: [] },
    getAttribute: { value: () => null },
    hasAttribute: { value: () => false },
    ownerDocument: { value: document },
  });
  try {
    host.connectedCallback();
    assert.equal(warnings.length, 1);
    assert.match(warnings[0], /--keep-client-templates/);
    assert.match(warnings[0], new RegExp(`<${tag}>`));
  } finally {
    console.warn = origWarn;
    delete window.__webui!.templates![tag];
  }
});

describe('TemplateElement complex-property delivery', () => {
  test('queues an unresolved WebUI child without creating an own property', () => {
    const tag = 'test-pending-property';
    registerTemplate(tag);
    class PendingChild extends TemplateElement {
      protected override $on(): Set<string> {
        return new Set(['payload']);
      }
    }
    Object.defineProperty(PendingChild.prototype, 'payload', {
      get(this: { _payload?: unknown }) {
        return this._payload;
      },
      set(this: { _payload?: unknown }, value: unknown) {
        this._payload = value;
      },
      configurable: true,
    });

    const child = new PendingChild() as PendingChild & {
      localName: string;
      _payload?: unknown;
    };
    child.localName = tag;

    writeComplexProperty(
      child,
      'payload',
      { label: 'from parent' },
      false,
    );

    assert.equal(Object.hasOwn(child, 'payload'), false);
    (child as unknown as PendingParentStateConsumer)
      .$pp(false);
    assert.deepEqual(child._payload, { label: 'from parent' });
    assert.equal(Object.hasOwn(child, 'payload'), false);
  });

  test('preserves direct assignment for an unresolved third-party element', () => {
    const child = { localName: 'external-property-target' } as unknown as
      Element & { payload?: unknown };

    writeComplexProperty(
      child,
      'payload',
      { label: 'direct' },
      false,
    );

    assert.deepEqual(child.payload, { label: 'direct' });
    assert.equal(Object.hasOwn(child, 'payload'), true);
  });
});

describe('TemplateElement.connectedCallback — streamed-host (data-ws) deferral', () => {
  test('defers a data-ws-marked streamed host without warning, even when metadata is missing', () => {
    resetStreamingModeForTests();

    const previousWarn = console.warn;
    let warned = false;
    console.warn = () => {
      warned = true;
    };

    try {
      // A streamed SSR component host carries the parser-emitted `data-ws`
      // marker. It connects at its opening tag (zero children, no shadow root)
      // before its boundary — and thus its template metadata — has streamed in.
      const el = new TemplateElement();
      (el as unknown as { tagName: string }).tagName = 'test-stream-widget';
      (el as unknown as { setAttribute(n: string, v: string): void }).setAttribute('data-ws', '');

      assert.equal((el as unknown as { childNodes: unknown[] }).childNodes.length, 0);

      el.connectedCallback();

      assert.equal(warned, false, 'a marked streamed host must never warn about in-flight metadata');
      assert.equal((el as unknown as { $deferredSSR: boolean }).$deferredSSR, true);
      assert.equal((el as unknown as { $ready: boolean }).$ready, true);
      assert.equal(el.$hydratedFromSSR, true);
      assert.equal(el['$hydrated'], false);
      for (const key of ['$root', '$ts', '$dp', '$mp', RENDER_PENDING]) {
        assert.equal(Object.hasOwn(el, key), false, `dormant host allocated ${String(key)}`);
      }
      // The marker stays until the boundary activates the instance.
      assert.equal((el as unknown as { hasAttribute(n: string): boolean }).hasAttribute('data-ws'), true);
    } finally {
      console.warn = previousWarn;
    }
  });

  test('lets a pending-definition resume own activation without replaying ordinary bootstrap state', () => {
    const tag = 'test-pending-resume-widget';
    registerTemplate(tag);
    let ordinaryDeferrals = 0;
    let received: Record<string, unknown> | undefined;

    class PendingResumeElement extends TemplateElement {
      protected override $dd(): void {
        ordinaryDeferrals++;
      }
    }

    const el = new PendingResumeElement();
    const raw = el as unknown as {
      tagName: string;
      $deferredSSR: boolean;
      $hydrated: boolean;
      setAttribute(name: string, value: string): void;
      removeAttribute(name: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](
        state?: Record<string, unknown>,
      ): number;
    };
    raw.tagName = tag;
    raw.$hydrated = true;
    raw.setAttribute('data-ws', '');
    const previousResume = resumeStreamingRoot;
    registerStreamingRootResume((root) => {
      assert.equal(root, el);
      received = { status: 'ready' };
      assert.equal(
        raw[STREAMING_BOUNDARY_ACTIVATE](received),
        ACTIVATION_ACTIVATED,
      );
      raw.removeAttribute('data-ws');
      return true;
    });
    try {
      el.connectedCallback();
    } finally {
      registerStreamingRootResume(previousResume);
    }

    assert.deepEqual(received, { status: 'ready' });
    assert.equal(raw.$deferredSSR, false);
    assert.equal(
      ordinaryDeferrals,
      0,
      'ordinary deferral would replay older page bootstrap state after the queued update',
    );
  });

  test('warns for an UNMARKED client-created element with missing metadata (no silent defer)', () => {
    resetStreamingModeForTests();

    const previousWarn = console.warn;
    let warned = false;
    console.warn = () => {
      warned = true;
    };

    try {
      // No `data-ws`: a genuinely client-created empty element. With the old
      // empty-subtree heuristic removed, a missing template is now a real
      // authoring error surfaced immediately rather than an indefinite defer.
      const el = new TemplateElement();
      (el as unknown as { tagName: string }).tagName = 'test-unmarked-widget';

      el.connectedCallback();

      assert.equal(warned, true, 'an unmarked element with no metadata must warn, not defer');
      assert.notEqual((el as unknown as { $deferredSSR: boolean }).$deferredSSR, true);
    } finally {
      console.warn = previousWarn;
    }
  });

  test('does not reserve an authored data-ws attribute on an ordinary page', () => {
    const documentFake = document as unknown as {
      querySelector(selector: string): unknown;
    };
    const streamingQuery = documentFake.querySelector;
    documentFake.querySelector = () => null;
    resetStreamingModeForTests();

    const previousWarn = console.warn;
    let warned = false;
    console.warn = () => {
      warned = true;
    };

    try {
      const el = new TemplateElement();
      (el as unknown as { tagName: string }).tagName = 'test-ordinary-data-attribute';
      (el as unknown as { setAttribute(n: string, v: string): void }).setAttribute('data-ws', 'authored');

      el.connectedCallback();

      assert.equal(warned, true, 'ordinary lifecycle continues through metadata lookup');
      assert.notEqual((el as unknown as { $deferredSSR: boolean }).$deferredSSR, true);
    } finally {
      console.warn = previousWarn;
      documentFake.querySelector = streamingQuery;
      resetStreamingModeForTests();
    }
  });
});

describe('TemplateElement.connectedCallback — reused-template race', () => {
  test('defers a data-ws instance even when the tag metadata is already registered by an earlier boundary', () => {
    resetStreamingModeForTests();

    // Boundary 0 already committed and registered this tag's template metadata;
    // a later, not-yet-committed boundary connects its own <test-reused-widget>
    // instance whose SSR children have not been parsed yet. The `data-ws`
    // marker short-circuits the metadata lookup, so $mount() can never
    // misclassify the empty instance as client-created.
    registerTemplate('test-reused-widget');

    const el = new TemplateElement();
    (el as unknown as { tagName: string }).tagName = 'test-reused-widget';
    (el as unknown as { setAttribute(n: string, v: string): void }).setAttribute('data-ws', '');

    assert.equal((el as unknown as { childNodes: unknown[] }).childNodes.length, 0);

    el.connectedCallback();

    assert.equal((el as unknown as { $deferredSSR: boolean }).$deferredSSR, true);
    assert.equal((el as unknown as { $ready: boolean }).$ready, true);
    // $mount() must never have run: no client root wired, $meta still unset
    // (resolved lazily at activation).
    assert.equal((el as unknown as { $root: unknown }).$root, null);
    assert.equal((el as unknown as { $meta: unknown }).$meta, undefined);
  });
});

describe('TemplateElement — streamed-host activation ownership', () => {
  test('activation clears the deferral but leaves data-ws for the coordinator to strip', () => {
    resetStreamingModeForTests();
    registerTemplate('test-activate-widget');

    const el = new TemplateElement();
    (el as unknown as { tagName: string }).tagName = 'test-activate-widget';
    const raw = el as unknown as {
      setAttribute(n: string, v: string): void;
      hasAttribute(n: string): boolean;
      $deferredSSR: boolean;
      $hydrated: boolean;
      [STREAMING_BOUNDARY_ACTIVATE](state?: Record<string, unknown>): number;
    };
    raw.setAttribute('data-ws', '');

    // Reach the deferred state the coordinator would activate. Marking the
    // instance already-hydrated makes $mount() a clean no-op so this test
    // isolates the activation contract without a real DOM.
    el.connectedCallback();
    assert.equal(raw.$deferredSSR, true);
    assert.equal(raw.hasAttribute('data-ws'), true);
    raw.$hydrated = true;

    raw[STREAMING_BOUNDARY_ACTIVATE]();

    assert.equal(raw.$deferredSSR, false, 'activation clears the deferral');
    // Successful-path marker removal is centralized in the streaming
    // coordinator's `invokeActivationHook` (proved by the pipeline tests), NOT
    // duplicated in TemplateElement — so invoking the hook directly leaves the
    // marker in place. This guards against re-introducing the duplicate cleanup.
    assert.equal(raw.hasAttribute('data-ws'), true, 'TemplateElement itself does not strip the marker');
  });

  test('activation establishes deferral for a detached root upgraded before first connection', () => {
    let received: Record<string, unknown> | undefined;
    let wasDeferred = false;

    class DetachedUpgradeElement extends TemplateElement {
      protected override $activateDeferredSSR(state?: Record<string, unknown>): void {
        wasDeferred = (this as unknown as { $deferredSSR: boolean }).$deferredSSR;
        received = state;
      }
    }

    const el = new DetachedUpgradeElement();
    const raw = el as unknown as {
      $meta?: TemplateMeta;
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](state?: Record<string, unknown>): number;
    };
    raw.$meta = { v: 8, h: '<span></span>' };
    raw.setAttribute('data-ws', '');

    raw[STREAMING_BOUNDARY_ACTIVATE]({ detached: true });

    assert.equal(wasDeferred, true, 'the marker establishes dormant SSR state without connectedCallback');
    assert.deepEqual(received, { detached: true });
  });

  test('a coordinator-resolved bypass ancestor is skipped exactly once', () => {
    const parentTag = 'test-spanning-parent';
    const childTag = 'test-early-span-child';
    registerTemplate(parentTag);
    registerTemplate(childTag);

    const parent = new TemplateElement();
    const parentRaw = parent as unknown as {
      tagName: string;
      parentElement: Element | null;
      $deferredSSR: boolean;
    };
    parentRaw.tagName = parentTag;
    parentRaw.parentElement = null;
    parentRaw.$deferredSSR = true;

    const child = new TemplateElement();
    const childRaw = child as unknown as {
      tagName: string;
      parentElement: Element;
      $deferredSSR: boolean;
      $hydrated: boolean;
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](
        state?: Record<string, unknown>,
        bypassAncestor?: Element,
      ): number;
    };
    childRaw.tagName = childTag;
    childRaw.parentElement = parent as unknown as Element;
    childRaw.setAttribute('data-ws', '');
    child.connectedCallback();
    childRaw.$hydrated = true;

    assert.equal(
      childRaw[STREAMING_BOUNDARY_ACTIVATE](
        { child: true },
        parent as unknown as Element,
      ),
      ACTIVATION_ACTIVATED,
    );
    assert.equal(childRaw.$deferredSSR, false);
  });

  test('an unrelated bypass ancestor preserves the parent-first barrier', () => {
    const parentTag = 'test-mismatch-span-parent';
    const childTag = 'test-mismatch-span-child';
    registerTemplate(parentTag);
    registerTemplate(childTag);

    const parent = new TemplateElement();
    const parentRaw = parent as unknown as {
      tagName: string;
      parentElement: Element | null;
      $deferredSSR: boolean;
    };
    parentRaw.tagName = parentTag;
    parentRaw.parentElement = null;
    parentRaw.$deferredSSR = true;

    const unrelated = new TemplateElement();
    (unrelated as unknown as { tagName: string }).tagName = parentTag;

    const child = new TemplateElement();
    const childRaw = child as unknown as {
      tagName: string;
      parentElement: Element;
      $deferredSSR: boolean;
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](
        state?: Record<string, unknown>,
        bypassAncestor?: Element,
      ): number;
    };
    childRaw.tagName = childTag;
    childRaw.parentElement = parent as unknown as Element;
    childRaw.setAttribute('data-ws', '');
    child.connectedCallback();

    assert.equal(
      childRaw[STREAMING_BOUNDARY_ACTIVATE](
        { child: true },
        unrelated as unknown as Element,
      ),
      ACTIVATION_ANCESTOR_BARRIER,
    );
    assert.equal(childRaw.$deferredSSR, true);
  });

  test('only one barrier is bypassed when barriers nest', () => {
    const outerTag = 'test-nested-bypass-outer';
    const innerTag = 'test-nested-bypass-inner';
    const childTag = 'test-nested-bypass-child';
    registerTemplate(outerTag);
    registerTemplate(innerTag);
    registerTemplate(childTag);

    const outer = new TemplateElement();
    const outerRaw = outer as unknown as {
      tagName: string;
      parentElement: Element | null;
      $deferredSSR: boolean;
    };
    outerRaw.tagName = outerTag;
    outerRaw.parentElement = null;
    outerRaw.$deferredSSR = true;

    const inner = new TemplateElement();
    const innerRaw = inner as unknown as {
      tagName: string;
      parentElement: Element | null;
      $deferredSSR: boolean;
    };
    innerRaw.tagName = innerTag;
    innerRaw.parentElement = outer as unknown as Element;
    innerRaw.$deferredSSR = true;

    const child = new TemplateElement();
    const childRaw = child as unknown as {
      tagName: string;
      parentElement: Element;
      $deferredSSR: boolean;
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](
        state?: Record<string, unknown>,
        bypassAncestor?: Element,
      ): number;
    };
    childRaw.tagName = childTag;
    childRaw.parentElement = inner as unknown as Element;
    childRaw.setAttribute('data-ws', '');
    child.connectedCallback();

    // `inner` is stepped over, but `outer` is still an unfinished barrier.
    assert.equal(
      childRaw[STREAMING_BOUNDARY_ACTIVATE](
        { child: true },
        inner as unknown as Element,
      ),
      ACTIVATION_ANCESTOR_BARRIER,
    );
    assert.equal(childRaw.$deferredSSR, true);
  });

  test('authored components do not globally defer unmarked SSR-shaped light DOM', () => {
    const el = new TemplateElement() as unknown as {
      $sd(): boolean;
    };
    assert.equal(el.$sd(), false);
  });

  test('reports missing metadata numerically and explicitly abandons internal deferral', () => {
    const el = new TemplateElement();
    const raw = el as unknown as {
      tagName: string;
      $deferredSSR: boolean;
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](state?: Record<string, unknown>): number;
      [STREAMING_BOUNDARY_ABANDON](): void;
    };
    raw.tagName = 'test-missing-activation-meta';
    raw.setAttribute('data-ws', '');
    el.connectedCallback();

    assert.equal(raw[STREAMING_BOUNDARY_ACTIVATE](), ACTIVATION_MISSING_TEMPLATE);
    assert.equal(raw.$deferredSSR, true);

    raw[STREAMING_BOUNDARY_ABANDON]();
    assert.equal(raw.$deferredSSR, false);
  });

  test('caches metadata before static-host opt-out so a later state write can wake it', () => {
    let activationMeta: TemplateMeta | undefined;
    class OptOutElement extends TemplateElement {
      protected override $sb(): boolean {
        return false;
      }

      protected override $ew(applied: boolean): void {
        if (applied) this.$activateDeferredSSR();
      }

      protected override $activateDeferredSSR(): void {
        activationMeta = (this as unknown as { $meta?: TemplateMeta }).$meta;
      }
    }
    const el = new OptOutElement();
    const raw = el as unknown as {
      tagName: string;
      $meta?: TemplateMeta;
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](): number;
    };
    raw.tagName = 'test-static-opt-out';
    registerTemplate(raw.tagName);
    window.__webui!.templates![raw.tagName].tr = ['message'];
    raw.setAttribute('data-ws', '');
    el.connectedCallback();

    assert.equal(raw[STREAMING_BOUNDARY_ACTIVATE](), ACTIVATION_STATIC_HOST_OPT_OUT);
    assert.ok(raw.$meta, 'boundary commit caches metadata without mounting');
    el.setState({ message: 'wake' });
    assert.equal(activationMeta, raw.$meta, 'the later state write can activate from cached metadata');
  });
});

describe('TemplateElement.define — ordinary (non-streaming) authored definition', () => {
  test('defers an eagerly authored define() until later-registered metadata completes it, even outside streaming mode', () => {
    // Ordinary WebUI Router partial navigation eagerly imports an authored
    // nested component module — which calls the compiler-emitted
    // `MyComponent.define(tag)` at top level — *before* the router has
    // registered that route's compiled template metadata. Native
    // `customElements.define()` snapshots `observedAttributes` at call time,
    // so defining now (as the old streaming-only guard did) would forever
    // miss template-only attributes like `title` below.
    const documentFake = document as unknown as {
      querySelector(selector: string): unknown;
    };
    const previousQuerySelector = documentFake.querySelector;
    documentFake.querySelector = () => null; // no streaming meta tag present
    resetStreamingModeForTests();

    const customElementsFake = customElements as unknown as {
      get(name: string): CustomElementConstructor | undefined;
      define?(name: string, ctor: CustomElementConstructor): void;
    };
    const previousGet = customElementsFake.get;
    const previousDefine = customElementsFake.define;
    const registry = new Map<string, CustomElementConstructor>();
    customElementsFake.get = (name: string) => registry.get(name);
    customElementsFake.define = (name: string, ctor: CustomElementConstructor) => {
      registry.set(name, ctor);
    };

    const tag = `test-router-nested-widget-${Date.now()}`;

    try {
      // No `@attr`/`@observable` for `title` — a template-only binding
      // entirely owned by compiled metadata (`tr`/`ta`).
      class AuthoredNestedWidget extends TemplateElement {}
      const AuthoredNestedWidgetCtor = AuthoredNestedWidget as unknown as {
        define(tagName: string): void;
      };

      AuthoredNestedWidgetCtor.define(tag);

      assert.equal(
        customElements.get(tag),
        undefined,
        'must stay pending — an ordinary (non-streaming) page must not define an incomplete observer surface either',
      );

      // A second eager define() call for the same still-pending tag must
      // preserve the existing duplicate-definition diagnostic.
      assert.throws(
        () => AuthoredNestedWidgetCtor.define(tag),
        /already pending definition/,
      );

      // The router registers this route's compiled template metadata once
      // its partial navigation response resolves.
      registerTemplateData({
        [tag]: {
          v: 8,
          h: '<div><span></span></div>',
          tr: ['title'],
          ta: ['title'],
        },
      });

      const ctor = customElements.get(tag) as (CustomElementConstructor & {
        observedAttributes?: string[];
      }) | undefined;
      assert.ok(ctor, 'the deferred definition must complete once metadata registers');
      assert.deepEqual(
        ctor!.observedAttributes,
        ['title'],
        'observedAttributes must include the template-derived attribute the browser would otherwise have missed',
      );

      const el = new (ctor as CustomElementConstructor)() as unknown as {
        attributeChangedCallback(name: string, oldValue: string | null, newValue: string | null): void;
        $ts: Record<string, unknown> | null;
      };
      Object.defineProperty(el, 'localName', { value: tag });

      // A client-created host now carries `title` in `observedAttributes`,
      // so the browser calls `attributeChangedCallback` for it.
      el.attributeChangedCallback('title', null, 'Hello from router nav');

      assert.equal(
        el.$ts?.title,
        'Hello from router nav',
        'the template-only binding must receive and update from the client-created host attribute',
      );
    } finally {
      documentFake.querySelector = previousQuerySelector;
      resetStreamingModeForTests();
      customElementsFake.get = previousGet;
      customElementsFake.define = previousDefine;
    }
  });
});

describe('TemplateElement — scoped state availability', () => {
  test('uses scope knownness when an item value is explicitly undefined', () => {
    const el = new TemplateElement();

    assert.equal(
      el.$hasStateRoot('item', {
        name: 'item',
        value: undefined,
        known: true,
      }),
      true,
    );
    assert.equal(
      el.$hasStateRoot('item.label', {
        name: 'item',
        value: 'trusted SSR value',
        known: false,
      }),
      false,
    );
  });
});

describe('TemplateElement — hydration lifecycle exceptions', () => {
  test('a real streamed activation throw balances lifecycle and does not wedge terminal completion', () => {
    class ThrowingStateElement extends TemplateElement {
      protected override $su(): boolean {
        throw new Error('state hydration failed');
      }
    }

    const tag = 'test-throwing-hydration-widget';
    registerTemplate(tag);
    __resetLifecycleForTests();
    dispatchedEvents.length = 0;
    beginStreamingGate();
    markBoundaryPending();

    const el = new ThrowingStateElement();
    const raw = el as unknown as {
      tagName: string;
      childNodes: unknown[];
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](state?: Record<string, unknown>): number;
    };
    raw.tagName = tag;
    raw.childNodes.push({});
    raw.setAttribute('data-ws', '');
    el.connectedCallback();

    assert.throws(
      () => raw[STREAMING_BOUNDARY_ACTIVATE]({ count: 1 }),
      /state hydration failed/,
      'TemplateElement must not swallow the hydration error',
    );
    let state = __getLifecycleStateForTests();
    assert.equal(state.pendingCount, 0, 'the throwing activation balances hydrationStart');
    assert.equal(state.completed, false, 'terminal has not committed yet');

    markBoundaryCommitted(true);
    state = __getLifecycleStateForTests();
    assert.equal(state.completed, true, 'balanced accounting allows terminal completion');
    assert.equal(dispatchedEvents.includes('webui:hydration-complete'), true);
  });

  test('a reconnect update throw also balances hydration lifecycle', () => {
    const throwingNode = { data: '' } as CharacterData;
    Object.defineProperty(throwingNode, 'data', {
      get: () => '',
      set() { throw new Error('reconnect update failed'); },
    });
    const meta: TemplateMeta = {
      v: 8, h: '', tx: [[[0, 0], [0]]], dp: { count: [0] }, p: ['count'],
    };

    __resetLifecycleForTests();
    dispatchedEvents.length = 0;
    const el = Object.assign(new TemplateElement(), { count: '1' });
    Object.assign(el, {
      tagName: 'test-throwing-reconnect-widget',
      isConnected: true,
      $meta: meta,
      $hydrated: true, $ready: true,
      $root: { meta, container: null, nodes: [], targets: [throwingNode], conds: [], repeats: [] },
    });
    Object.defineProperty(el, '$on', { value: () => new Set(['count']) });
    el[REQUEST_UPDATE]('count');

    assert.throws(() => el.connectedCallback(), /reconnect update failed/);
    const state = __getLifecycleStateForTests();
    assert.equal(state.pendingCount, 0);
    assert.equal(state.completed, true);
  });

  test('re-entrant $destroy() and remount during [RENDER]() routes new writes to the new root, not the disposed one', () => {
    const meta: TemplateMeta = {
      v: 8, h: '', tx: [[[0, 0], [0]]], dp: { count: [0] }, p: ['count'],
    };
    const oldWrites: string[] = [];
    const newNode = { data: '' } as CharacterData;
    const newRoot = { meta, container: null, nodes: [], targets: [newNode], conds: [], repeats: [] };

    const el = Object.assign(new TemplateElement(), { count: '1' });
    let remounted = false;
    const oldNode = { data: '' } as CharacterData;
    Object.defineProperty(oldNode, 'data', {
      get: () => '',
      set(val: string) {
        oldWrites.push(val);
        if (!remounted) {
          remounted = true;
          // Re-entrantly tear down and remount with a fresh root, then write a new value.
          el.$destroy();
          Object.assign(el, { $hydrated: true, $ready: true, $root: newRoot, count: '2' });
          el[REQUEST_UPDATE]('count');
        }
      },
    });
    Object.assign(el, {
      tagName: 'test-remount-during-render',
      isConnected: true,
      $meta: meta,
      $hydrated: true,
      $ready: true,
      $root: { meta, container: null, nodes: [], targets: [oldNode], conds: [], repeats: [] },
    });
    Object.defineProperty(el, '$on', { value: () => new Set(['count']) });

    el[REQUEST_UPDATE]('count');
    el.$flush();

    assert.deepEqual(oldWrites, ['1'], 'disposed root must never receive writes made after remount');
    assert.equal(newNode.data, '2', 'remounted root must commit the new write');
  });

  test('nested $flush() disconnecting the rendering host mid-[RENDER]() stops further paths and replays them on same-turn reconnect', () => {
    const meta: TemplateMeta = {
      v: 8,
      h: '',
      tx: [[[0, 0], [0]], [[0, 1], [1]], [[0, 2], [2]]],
      dp: { a: [0], b: [1], c: [2] },
      p: ['a', 'b', 'c'],
    };

    const runScenario = (pathsToDirty: readonly ('a' | 'b' | 'c')[], reconnect: boolean) => {
      const log: string[] = [];
      const makeNode = (label: string, onWrite?: () => void) => {
        const node = { data: '' } as CharacterData;
        Object.defineProperty(node, 'data', {
          get: () => '',
          set(val: string) {
            log.push(`${label}=${val}`);
            onWrite?.();
          },
        });
        return node;
      };

      const parent = Object.assign(new TemplateElement(), { a: '1', b: '2', c: '3' });
      const sibling = Object.assign(new TemplateElement(), { a: 's' });
      const siblingNode = makeNode('sib', () => {
        // Queued sibling disconnects parent while parent is mid-[RENDER]().
        (parent as unknown as { isConnected: boolean }).isConnected = false;
        parent.disconnectedCallback();
      });
      Object.assign(sibling, {
        tagName: 'test-disconnecting-sibling',
        isConnected: true,
        $meta: meta,
        $hydrated: true,
        $ready: true,
        $mp: 2,
        $root: { meta, container: null, nodes: [], targets: [siblingNode], conds: [], repeats: [] },
      });
      Object.defineProperty(sibling, '$on', { value: () => new Set(['a']) });

      const nodeA = makeNode('a', () => {
        // Child callback during path 'a' triggers re-entrant $flush(), draining sibling.
        parent.$flush();
      });
      const nodeB = makeNode('b');
      const nodeC = makeNode('c');
      Object.assign(parent, {
        tagName: 'test-disconnected-mid-render',
        isConnected: true,
        $meta: meta,
        $hydrated: true,
        $ready: true,
        $mp: 2,
        $root: { meta, container: null, nodes: [], targets: [nodeA, nodeB, nodeC], conds: [], repeats: [] },
      });
      Object.defineProperty(parent, '$on', { value: () => new Set(['a', 'b', 'c']) });

      for (const p of pathsToDirty) parent[REQUEST_UPDATE](p);
      sibling[REQUEST_UPDATE]('a');
      parent.$flush();
      const afterDisconnect = log.slice();

      if (reconnect) {
        (parent as unknown as { isConnected: boolean }).isConnected = true;
        parent.connectedCallback();
      }
      return { afterDisconnect, finalLog: log };
    };

    // 2-path ($dp + $dp2) permanent disconnect vs same-turn reconnect
    const twoPerm = runScenario(['a', 'b'], false);
    assert.deepEqual(twoPerm.afterDisconnect, ['a=1', 'sib=s'], 'path b must not run after mid-render disconnect');
    const twoReconn = runScenario(['a', 'b'], true);
    assert.deepEqual(twoReconn.afterDisconnect, ['a=1', 'sib=s']);
    assert.deepEqual(twoReconn.finalLog, ['a=1', 'sib=s', 'b=2'], 'retained $dp2 path must replay on reconnect');

    // 3-path (Set iterator) same-turn reconnect
    const threeReconn = runScenario(['a', 'b', 'c'], true);
    assert.deepEqual(threeReconn.afterDisconnect, ['a=1', 'sib=s'], 'neither b nor c may run while disconnected');
    assert.deepEqual(threeReconn.finalLog, ['a=1', 'sib=s', 'b=2', 'c=3'], 'all unprocessed Set paths must replay on reconnect');

    // Single dirty path + computed getters (wildcards) interrupted by disconnect:
    // wildcards must skip while disconnected and replay once on same-turn reconnect.
    class WildcardHost extends TemplateElement {
      a = 'init';
      get doubled(): string { return `${this.a}!`; }
      get tripled(): string { return `${this.a}?`; }
      protected override $on(): ReadonlySet<string> { return new Set(['a']); }
    }
    const wcMeta: TemplateMeta = {
      v: 8,
      h: '',
      tx: [[[0, 0], [0]], [[0, 1], [1]], [[0, 2], [2]]],
      dp: { a: [0], doubled: [1], tripled: [2] },
      p: ['a', 'doubled', 'tripled'],
    };
    const wcLog: string[] = [];
    const makeWcNode = (label: string, onWrite?: () => void) => {
      const node = { data: '' } as CharacterData;
      Object.defineProperty(node, 'data', {
        get: () => '',
        set(val: string) { wcLog.push(`${label}=${val}`); onWrite?.(); },
      });
      return node;
    };
    const wcHost = new WildcardHost();
    const wcNodeA = makeWcNode('a', () => {
      (wcHost as unknown as { isConnected: boolean }).isConnected = false;
      wcHost.disconnectedCallback();
    });
    const wcNodeD = makeWcNode('doubled');
    const wcNodeT = makeWcNode('tripled');
    Object.assign(wcHost, {
      tagName: 'test-wildcard-disconnected-mid-render',
      isConnected: true,
      $meta: wcMeta,
      $hydrated: true,
      $ready: true,
      $mp: 2,
      $root: { meta: wcMeta, container: null, nodes: [], targets: [wcNodeA, wcNodeD, wcNodeT], conds: [], repeats: [] },
    });
    wcHost.a = 'live';
    wcHost[REQUEST_UPDATE]('a');
    wcHost.$flush();
    assert.deepEqual(wcLog, ['a=live'], 'computed getters must not update after disconnect during the only dirty path');
    (wcHost as unknown as { isConnected: boolean }).isConnected = true;
    wcHost.connectedCallback();
    assert.deepEqual(wcLog, ['a=live', 'doubled=live!', 'tripled=live?'], 'same-turn reconnect must refresh all pending computed getters once');
  });
});

describe('TemplateElement — deferred SSR seeding and hydration unblock ordering', () => {
  type DeferredChildHost = {
    localName: string;
    isConnected: boolean;
    parentElement: Element | null;
    parentNode: ParentNode | null;
    _label?: unknown;
    $deferredSSR: boolean;
    $dr?: Set<string>;
    $pp(replayAfterHydration: boolean): void;
  };

  test('SSR complex-property seeding to an unhydrated deferred child does not block completion or wake dormant hosts', async () => {
    const tag = 'test-ssr-seed-deferred-child';
    registerTemplateData({ [tag]: { v: 8, h: '', l: [0], tr: ['label'] } });
    let externalWrites = 0;

    class DeferredChild extends TemplateElement {
      protected override $on(): Set<string> {
        return new Set(['label']);
      }

      protected override $ew(applied: boolean): void {
        if (applied) externalWrites++;
      }
    }

    const parent = new TemplateElement() as unknown as Element & {
      isConnected: boolean;
    };
    parent.isConnected = true;

    const child = new DeferredChild();
    const childRaw = child as unknown as DeferredChildHost;
    childRaw.localName = tag;
    childRaw.isConnected = true;
    childRaw.parentElement = parent;
    childRaw.parentNode = parent;
    childRaw.$deferredSSR = true;

    try {
      writeComplexProperty(child, 'label', 'server', false);

      assert.equal(externalWrites, 0, 'SSR seeding must not wake a dormant deferred host');
      assert.equal(childRaw.$dr, undefined, 'SSR seeding must not schedule deferred replay');
      await whenRendered(parent);

      childRaw.$pp(true);
      assert.equal(childRaw._label, 'server');
    } finally {
      unblockRenderWork(child);
    }
  });

  test('hydration unblocks render work before hydratedCallback runs and when hydratedCallback throws', async () => {
    const tag = 'test-unblock-before-hydrated-callback';
    registerTemplateData({ [tag]: { v: 8, h: '', l: [0] } });

    let inCallback: Promise<void> | undefined;
    class ReadyInCallback extends TemplateElement {
      protected override hydratedCallback(): void {
        inCallback = this.$whenRendered();
      }
    }

    const el = new ReadyInCallback();
    const elRaw = el as unknown as {
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
    };
    elRaw.tagName = tag;
    elRaw.isConnected = true;
    elRaw.childNodes.push({});
    blockRenderWork(el, 'hydration is deferred');

    try {
      el.connectedCallback();
      assert.ok(inCallback, 'hydratedCallback should have run');
      await inCallback;
    } finally {
      unblockRenderWork(el);
    }

    const failure = new Error('hydratedCallback failed');
    class ThrowingCallback extends TemplateElement {
      protected override hydratedCallback(): void {
        throw failure;
      }
    }

    const failing = new ThrowingCallback();
    const failingRaw = failing as unknown as {
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
    };
    failingRaw.tagName = tag;
    failingRaw.isConnected = true;
    failingRaw.childNodes.push({});
    blockRenderWork(failing, 'hydration is deferred');

    try {
      assert.throws(() => failing.connectedCallback(), error => error === failure);
      await failing.$whenRendered();
    } finally {
      unblockRenderWork(failing);
    }
  });

  test('deferred pending-parent application preserves pre-existing blockers and live deferred writes', async () => {
    const tag = 'test-deferred-pending-parent-blocker';
    registerTemplateData({ [tag]: { v: 8, h: '', l: [0], tr: ['label'] } });

    class DeferredChild extends TemplateElement {
      protected override $on(): Set<string> {
        return new Set(['label']);
      }
    }

    const parent = new TemplateElement() as unknown as Element & {
      isConnected: boolean;
    };
    parent.isConnected = true;

    const child = new DeferredChild();
    const childRaw = child as unknown as DeferredChildHost;
    childRaw.localName = tag;
    childRaw.isConnected = true;
    childRaw.parentElement = parent;
    childRaw.parentNode = parent;
    childRaw.$deferredSSR = true;

    try {
      // Pre-existing live write while deferred must stay blocked when SSR seed is consumed.
      childRaw._label = 'live';
      childRaw.$dr = new Set(['label']);
      blockRenderWork(child, 'hydration is deferred');
      writeComplexProperty(child, 'label', 'server', false);

      childRaw.$pp(true);
      assert.equal(childRaw._label, 'live', 'newer live write must win over SSR parent seed');
      await assert.rejects(whenRendered(parent), { name: 'InvalidStateError' });
      unblockRenderWork(child);

      // Live write queued before upgrade must remain blocked when upgrading into deferral.
      const unupgraded = {
        localName: tag,
        isConnected: true,
        parentElement: parent,
        parentNode: parent,
        getRootNode() { return document; },
        contains(other: unknown) { return other === this; },
      } as unknown as Element;
      writeComplexProperty(unupgraded, 'label', 'live-pre-upgrade', true);
      Object.setPrototypeOf(unupgraded, DeferredChild.prototype);
      const upgraded = unupgraded as unknown as DeferredChildHost & { $hw(): boolean };
      upgraded.$deferredSSR = true;

      // SSR seed stays untouched while deferred; live delta remains queued until activation.
      upgraded.$pp(true);
      assert.equal(upgraded._label, undefined);
      assert.equal(upgraded.$hw(), true);
      await assert.rejects(whenRendered(parent), { name: 'InvalidStateError' });
      upgraded.$deferredSSR = false;
      const delta = (upgraded.$pp(true) as unknown as Record<string, unknown> | undefined);
      assert.equal(delta?.label, 'live-pre-upgrade');
      unblockRenderWork(unupgraded);
    } finally {
      unblockRenderWork(child);
    }
  });

  test('reconnecting SSR parent and destroyed child do not retain stale pending parent state', () => {
    const childTag = 'test-reconnect-leak-child';
    const parentTag = 'test-reconnect-leak-parent';
    registerTemplateData({
      [childTag]: { v: 8, h: '', l: [0], tr: ['payload'] },
      [parentTag]: {
        v: 8,
        h: `<${childTag}></${childTag}>`,
        l: [2, 0],
        a: [['payload', 1, 0]],
        ag: [[1, 0, 1]],
        dp: { payload: [0] },
        p: ['payload'],
        tr: ['payload'],
      },
    });

    class LeakChild extends TemplateElement {
      protected override $on(): Set<string> {
        return new Set(['payload']);
      }
    }
    Object.defineProperty(LeakChild.prototype, 'payload', {
      get(this: { _payload?: unknown }) { return this._payload; },
      set(this: { _payload?: unknown }, value: unknown) { this._payload = value; },
      configurable: true,
    });

    const child = new LeakChild();
    const childRaw = child as unknown as {
      tagName: string;
      localName: string;
      nodeType: number;
      isConnected: boolean;
      childNodes: unknown[];
      nextSibling: null;
      _payload?: unknown;
      $hydrated: boolean;
      $mp: number;
    };
    childRaw.tagName = childTag.toUpperCase();
    childRaw.nodeType = 1;
    childRaw.isConnected = true;
    childRaw.childNodes.push({});
    child.connectedCallback();
    assert.equal(childRaw.$hydrated, true);
    assert.notEqual(childRaw.$mp, 0);

    // Destroy simulates disconnect microtask teardown before reconnect.
    child.$destroy();
    assert.equal(childRaw.$hydrated, false);
    assert.notEqual(childRaw.$mp, 0);

    const stale = { version: 1 };
    writeComplexProperty(child, 'payload', stale, false);
    assert.equal(
      consumePendingParentState(child),
      undefined,
      'a previously mounted child must not retain pending parent state across reconnect',
    );
    assert.equal(childRaw._payload, stale);

    // Reconnecting non-structural SSR parent must not double-write or re-queue SSR priming.
    const writes: unknown[] = [];
    Object.defineProperty(child, 'payload', {
      get(this: { _payload?: unknown }) { return this._payload; },
      set(this: { _payload?: unknown }, value: unknown) {
        writes.push(value);
        this._payload = value;
      },
      configurable: true,
    });

    class LeakParent extends TemplateElement {
      payload: unknown = { version: 2 };
      protected override $on(): Set<string> {
        return new Set(['payload']);
      }
    }
    const parent = new LeakParent();
    const parentRaw = parent as unknown as {
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
      $mp: number;
    };
    parentRaw.tagName = parentTag.toUpperCase();
    parentRaw.isConnected = true;
    parentRaw.childNodes.push(child);
    parentRaw.$mp = 2;
    parent.connectedCallback();

    assert.equal(consumePendingParentState(child), undefined);
    assert.deepEqual(writes, [{ version: 2 }], 'reconnecting parent should reconcile complex binding once');

    // $destroy() must also drop any pending parent state queued on an unmounted element.
    const unmounted = new LeakChild();
    (unmounted as unknown as { localName: string }).localName = childTag;
    writeComplexProperty(unmounted, 'payload', { version: 3 }, false);
    unmounted.$destroy();
    assert.equal(
      consumePendingParentState(unmounted),
      undefined,
      '$destroy must clear queued pending parent state',
    );
  });
});

describe('$hydratedFromSSR hydration-origin flag', () => {
  test('is false before connect and on client-created mounts, staying false across reconnect', () => {
    const tag = 'test-origin-client';
    registerTemplateData({ [tag]: { v: 8, h: '', l: [0] } });
    const seen: boolean[] = [];

    class ClientEl extends TemplateElement {
      protected override hydratedCallback(): void {
        seen.push(this.$hydratedFromSSR);
      }
    }

    const el = new ClientEl();
    const raw = el as unknown as {
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
      ownerDocument: unknown;
      appendChild(node: unknown): unknown;
    };
    raw.tagName = tag.toUpperCase();
    raw.appendChild = (node: unknown) => {
      raw.childNodes.push(node);
      return node;
    };
    const fakeDoc = globalThis.document as unknown as {
      createElement?: () => unknown;
      createDocumentFragment?: () => unknown;
      importNode?: () => unknown;
    };
    const origCreateElement = fakeDoc.createElement;
    const origCreateFragment = fakeDoc.createDocumentFragment;
    const origImportNode = fakeDoc.importNode;
    const fakeCE = globalThis.customElements as unknown as { upgrade?: () => void };
    const origUpgrade = fakeCE.upgrade;
    fakeDoc.createElement = () => ({
      innerHTML: '',
      content: {
        childNodes: [],
        firstChild: null,
        cloneNode: () => ({ childNodes: [], firstChild: null }),
      },
    });
    fakeDoc.createDocumentFragment = () => ({ childNodes: [], firstChild: null, appendChild() {} });
    fakeDoc.importNode = () => ({ childNodes: [], firstChild: null });
    fakeCE.upgrade = () => {};

    try {
      assert.equal(el.$hydratedFromSSR, false, 'false before first connection');
      assert.throws(() => {
        (el as unknown as { $hydratedFromSSR: boolean }).$hydratedFromSSR = true;
      }, TypeError, '$hydratedFromSSR must be read-only');

      raw.isConnected = true;
      el.connectedCallback();
      assert.equal(el.$hydratedFromSSR, false, 'false after client-created mount');
      assert.deepEqual(seen, [false], 'hydratedCallback sees false on client-created mount');

      // Simulate client DOM now existing, disconnect, $destroy(), and reconnect.
      raw.childNodes.push({ nodeType: 1, tagName: 'DIV', childNodes: [] });
      el.$destroy();
      assert.equal(el.$hydratedFromSSR, false, 'stays false after $destroy()');
      el.connectedCallback();
      assert.equal(
        el.$hydratedFromSSR,
        false,
        'client-created light-DOM element must not flip to true on reconnect',
      );
    } finally {
      fakeDoc.createElement = origCreateElement;
      fakeDoc.createDocumentFragment = origCreateFragment;
      fakeDoc.importNode = origImportNode;
      fakeCE.upgrade = origUpgrade;
    }
  });

  test('is true on eager SSR hydration, readable in hydratedCallback and across reconnect', () => {
    const tag = 'test-origin-ssr';
    registerTemplateData({ [tag]: { v: 8, h: '', l: [0] } });
    const seenInHydrated: boolean[] = [];

    class SSREl extends TemplateElement {
      protected override hydratedCallback(): void {
        seenInHydrated.push(this.$hydratedFromSSR);
      }
    }

    const el = new SSREl();
    const raw = el as unknown as {
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
    };
    raw.tagName = tag.toUpperCase();
    raw.childNodes.push({});
    assert.equal(el.$hydratedFromSSR, false, 'false before connectedCallback runs');

    raw.isConnected = true;
    el.connectedCallback();
    assert.equal(el.$hydratedFromSSR, true, 'true immediately after eager SSR connectedCallback');
    assert.deepEqual(seenInHydrated, [true], 'hydratedCallback sees true for SSR hydration');

    el.$destroy();
    assert.equal(el.$hydratedFromSSR, true, 'remains true after $destroy()');
    el.connectedCallback();
    assert.equal(el.$hydratedFromSSR, true, 'remains true after reconnect');
  });

  test('is true while lazy-deferred SSR hydration waits and after activation', () => {
    const tag = 'test-origin-lazy-ssr';
    registerTemplateData({ [tag]: { v: 8, h: '', l: [0] } });
    const seen: boolean[] = [];

    class LazySSREl extends TemplateElement {
      protected override $sd(): boolean {
        return true;
      }

      protected override hydratedCallback(): void {
        seen.push(this.$hydratedFromSSR);
      }
    }

    const el = new LazySSREl();
    const raw = el as unknown as {
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
      $deferredSSR: boolean;
      $activateDeferredSSR(): void;
    };
    raw.tagName = tag.toUpperCase();
    raw.childNodes.push({});
    raw.isConnected = true;

    el.connectedCallback();
    assert.equal(raw.$deferredSSR, true, 'lazy SSR element deferred');
    assert.equal(
      el.$hydratedFromSSR,
      true,
      'true immediately after super.connectedCallback() even while lazy SSR is deferred',
    );
    assert.deepEqual(seen, [], 'hydratedCallback has not fired while deferred');

    raw.$activateDeferredSSR();
    assert.equal(raw.$deferredSSR, false);
    assert.equal(el.$hydratedFromSSR, true, 'stays true after deferred activation');
    assert.deepEqual(seen, [true], 'hydratedCallback sees true once activated');
  });

  test('is true for streamed SSR (data-ws) before and after commit, and clears on fatal abandon', () => {
    const tag = 'test-origin-streamed-ssr';
    registerTemplateData({ [tag]: { v: 8, h: '', l: [0] } });
    const seen: boolean[] = [];

    class StreamedEl extends TemplateElement {
      protected override hydratedCallback(): void {
        seen.push(this.$hydratedFromSSR);
      }
    }

    // 1. Connected before boundary commits -> deferred with data-ws -> committed
    const el = new StreamedEl();
    const raw = el as unknown as {
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ACTIVATE](state?: Record<string, unknown>): number;
    };
    raw.tagName = tag.toUpperCase();
    raw.setAttribute('data-ws', '');
    raw.isConnected = true;

    el.connectedCallback();
    assert.equal(
      el.$hydratedFromSSR,
      true,
      'true immediately after super.connectedCallback() on a streamed SSR host',
    );

    raw.childNodes.push({});
    const outcome = raw[STREAMING_BOUNDARY_ACTIVATE]({});
    assert.equal(outcome, ACTIVATION_ACTIVATED);
    assert.equal(el.$hydratedFromSSR, true, 'remains true after boundary activation');
    assert.deepEqual(seen, [true]);

    // 2. Destroying a streamed host before boundary commit preserves sticky SSR origin
    const destroyedEarly = new StreamedEl();
    const destroyedEarlyRaw = destroyedEarly as unknown as {
      tagName: string;
      isConnected: boolean;
      setAttribute(name: string, value: string): void;
      $deferredSSR: boolean;
    };
    destroyedEarlyRaw.tagName = tag.toUpperCase();
    destroyedEarlyRaw.setAttribute('data-ws', '');
    destroyedEarlyRaw.isConnected = true;
    destroyedEarly.connectedCallback();
    assert.equal(destroyedEarly.$hydratedFromSSR, true);
    destroyedEarly.$destroy();
    assert.equal(destroyedEarlyRaw.$deferredSSR, false);
    assert.equal(
      destroyedEarly.$hydratedFromSSR,
      true,
      'sticky SSR origin must survive $destroy() before boundary commit',
    );

    // 3. Fatal abandon before mount resets deferred flag cleanly
    const abandoned = new StreamedEl();
    const abandonedRaw = abandoned as unknown as {
      tagName: string;
      isConnected: boolean;
      setAttribute(name: string, value: string): void;
      [STREAMING_BOUNDARY_ABANDON](): void;
    };
    abandonedRaw.tagName = tag.toUpperCase();
    abandonedRaw.setAttribute('data-ws', '');
    abandonedRaw.isConnected = true;
    abandoned.connectedCallback();
    assert.equal(abandoned.$hydratedFromSSR, true);
    abandonedRaw[STREAMING_BOUNDARY_ABANDON]();
    assert.equal(abandoned.$hydratedFromSSR, false, 'cleared when unmounted stream is abandoned');
  });
});

describe('TemplateElement — WeakMap member cache and wide/nested dp descent', () => {
  test('caches constructor prototype member names once per class while still detecting own fields', () => {
    class BaseAuthored extends TemplateElement {
      get inheritedGetter(): string { return 'base'; }
    }
    class ChildAuthored extends BaseAuthored {
      ownField = 'field-val';
      get childGetter(): string { return 'child'; }
      childMethod(): string { return 'ok'; }
    }

    const first = new ChildAuthored();
    const second = new ChildAuthored();
    const origGetProto = Object.getPrototypeOf;
    let protoWalks = 0;
    try {
      // Prime the cache once via first instance.
      assert.equal(first.$resolveValue('inheritedGetter'), 'base');
      assert.equal(first.$resolveValue('childGetter'), 'child');
      assert.equal(first.$resolveValue('ownField'), 'field-val');
      assert.equal(first.$resolveValue('templateOnly'), undefined);

      Object.getPrototypeOf = (target: unknown) => {
        protoWalks++;
        return origGetProto(target);
      };
      // Repeated reads across multiple instances of the same class must not walk the prototype chain.
      for (let i = 0; i < 20; i++) {
        assert.equal(first.$resolveValue('inheritedGetter'), 'base');
        assert.equal(second.$resolveValue('childGetter'), 'child');
        assert.equal(second.$resolveValue('ownField'), 'field-val');
        assert.equal(second.$resolveValue('templateOnly'), undefined);
      }
      assert.equal(protoWalks, 0, 'cached constructor member surface avoids per-read prototype walks');
    } finally {
      Object.getPrototypeOf = origGetProto;
    }
  });

  test('negative dp child-descent slots support >32 child blocks in forward document order', () => {
    const childCount = 40;
    const childBlocks: TemplateBlockMeta[] = [];
    const condSpecs: NonNullable<TemplateMeta['c']> = [];
    const childDescentSlots: number[] = [];
    const updatedOrder: number[] = [];

    for (let i = 0; i < childCount; i++) {
      childBlocks.push({ h: '', tx: [[[0, 0], [0]]], dp: { theme: [0] } });
      condSpecs.push([[() => true, []], i, [0, 0]]);
      // Reverse document order so LIFO stack pushes visit children in forward order 0..39.
      childDescentSlots.push(-1 - (childCount - 1 - i));
    }

    const meta: TemplateMeta = {
      v: 8,
      h: '',
      c: condSpecs,
      b: childBlocks,
      p: ['theme'],
      dp: { theme: childDescentSlots },
      tr: ['theme'],
    };

    const root: TemplateInstance = {
      meta, container: null, nodes: [], targets: [], conds: [], repeats: [],
    };
    for (let i = 0; i < childCount; i++) {
      const node = { data: '' } as CharacterData;
      Object.defineProperty(node, 'data', {
        get: () => '',
        set(val: string) { updatedOrder.push(i); assert.equal(val, 'dark'); },
      });
      const childInst: TemplateInstance = {
        meta: childBlocks[i], container: null, nodes: [node], targets: [node], conds: [], repeats: [],
      };
      root.conds.push(i === 35 ? ({ nodeType: 8, data: '' } as unknown as Comment) : childInst);
    }

    const host = Object.assign(new TemplateElement(), { theme: 'dark' });
    Object.defineProperties(host, {
      $meta: { value: meta },
      $ready: { value: true },
      $root: { value: root },
      $on: { value: () => new Set(['theme']) },
    });

    host[REQUEST_UPDATE]('theme');
    host[FLUSH_UPDATES]();

    const expected = Array.from({ length: childCount }, (_, i) => i).filter(i => i !== 35);
    assert.deepEqual(updatedOrder, expected, 'all active blocks including index >= 32 update in forward document order');
  });

  test('multi-wildcard merge deduplicates conditional toggle/descent and caches across rows and flushes', () => {
    let condEvals = 0;
    let leafWrites = 0;
    const leafNode = { data: '' } as CharacterData;
    Object.defineProperty(leafNode, 'data', {
      get: () => '',
      set() { leafWrites++; },
    });

    // Three nested conditionals where wildcard `a` toggles+descends (slot 1)
    // and wildcard `b` only toggles (slot 0) or purely descends (slot -1).
    // Without per-conditional merging, nested levels multiply visits exponentially (2^3 = 8x).
    const leafBlock: TemplateBlockMeta = {
      h: '', tx: [[[0, 0], [0, 1]]], dp: { a: [0], b: [0] },
    };
    const c2Block: TemplateBlockMeta = {
      h: '', c: [[[() => { condEvals++; return true; }, []], 0, [0, 0]]],
      // a toggles+descends (1), b purely descends (-1)
      dp: { a: [1], b: [-1] },
    };
    const c1Block: TemplateBlockMeta = {
      h: '', c: [[[() => { condEvals++; return true; }, []], 1, [0, 0]]],
      // a toggles-only (0), b toggles+descends (1)
      dp: { a: [0], b: [1] },
    };
    const meta: TemplateMeta = {
      v: 8,
      h: '',
      c: [[[() => { condEvals++; return true; }, []], 2, [0, 0]]],
      // a toggles+descends (1), b toggles-only (0) and purely descends (-1)
      dp: { a: [1], b: [0, -1] },
      p: ['a', 'b'],
      b: [leafBlock, c2Block, c1Block],
    };

    const leafInst: TemplateInstance = {
      meta: leafBlock, container: null, nodes: [leafNode], targets: [leafNode], conds: [], repeats: [],
    };
    const c2Inst: TemplateInstance = {
      meta: c2Block, container: null, nodes: [], targets: [], conds: [leafInst], repeats: [],
    };
    const c1Inst: TemplateInstance = {
      meta: c1Block, container: null, nodes: [], targets: [], conds: [c2Inst], repeats: [],
    };
    const root: TemplateInstance = {
      meta, container: null, nodes: [], targets: [], conds: [c1Inst], repeats: [],
    };

    class TwoWildcards extends TemplateElement {
      a = 'A';
      b = 'B';
      protected override $on(): Set<string> { return new Set(['trigger']); }
    }
    const host = new TwoWildcards();
    Object.defineProperties(host, {
      $meta: { value: meta },
      $ready: { value: true },
      $root: { value: root },
    });

    // First flush builds & caches the merged slot lists once.
    host[REQUEST_UPDATE]('trigger');
    host[FLUSH_UPDATES]();
    assert.equal(condEvals, 3, 'each of the 3 nested conditionals evaluates exactly once');
    assert.equal(leafWrites, 1, 'the nested leaf updates exactly once (no exponential blowup)');

    // Subsequent flushes hit the WeakMap cache with zero Set allocations.
    condEvals = 0;
    leafWrites = 0;
    const OriginalSet = globalThis.Set;
    let setAllocs = 0;
    try {
      globalThis.Set = new Proxy(OriginalSet, {
        construct(target, args) {
          setAllocs++;
          return Reflect.construct(target, args);
        },
      });
      for (let i = 0; i < 5; i++) {
        host[REQUEST_UPDATE]('trigger');
        host[FLUSH_UPDATES]();
      }
    } finally {
      globalThis.Set = OriginalSet;
    }
    assert.equal(setAllocs, 0, 'cached wildcard merge allocates zero Sets on steady-state flushes');
    assert.equal(condEvals, 15, '3 conditionals x 5 flushes');
    assert.equal(leafWrites, 5, '1 leaf write x 5 flushes');
  });

  test('dp dispatch treats computed ["__proto__"] keys identically to JSON.parse', () => {
    const esmMeta: TemplateMeta = {
      v: 8, h: '', tx: [[[0, 0], [0]]], dp: { ['__proto__']: [0] }, p: [['__proto__', 'label']],
    };
    const jsonMeta = JSON.parse(
      '{"v":8,"h":"","tx":[[[0,0],[0]]],"dp":{"__proto__":[0]},"p":[["__proto__","label"]]}',
    ) as TemplateMeta;

    for (const meta of [esmMeta, jsonMeta]) {
      assert.equal(Object.hasOwn(meta.dp!, '__proto__'), true);
      const node = { data: '' } as CharacterData;
      const host = new TemplateElement();
      Object.defineProperty(host, '__proto__', { value: { label: 'proto-val' }, configurable: true });
      Object.defineProperties(host, {
        $meta: { value: meta },
        $ready: { value: true },
        $root: { value: { meta, container: null, nodes: [node], targets: [node], conds: [], repeats: [] } },
        $on: { value: () => new Set(['__proto__']) },
      });
      host[REQUEST_UPDATE]('__proto__');
      host[FLUSH_UPDATES]();
      assert.equal(node.data, 'proto-val');
    }
  });
});

describe('TemplateElement — nested root structural block placement and movement', () => {
  interface FakeNode {
    nodeType: number;
    data?: string;
    label: string;
    parentNode: FakeContainer | null;
    nextSibling: FakeNode | null;
    remove(): void;
  }

  class FakeContainer {
    nodeType = 11;
    childNodes: FakeNode[] = [];
    existingMoves = 0;
    newInserts = 0;

    get firstChild(): FakeNode | null {
      return this.childNodes[0] ?? null;
    }

    get lastChild(): FakeNode | null {
      return this.childNodes[this.childNodes.length - 1] ?? null;
    }

    private relink(): void {
      for (let i = 0; i < this.childNodes.length; i++) {
        this.childNodes[i].parentNode = this;
        this.childNodes[i].nextSibling = this.childNodes[i + 1] ?? null;
      }
    }

    insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode {
      if (node.parentNode === this) {
        this.existingMoves += 1;
        const idx = this.childNodes.indexOf(node);
        if (idx >= 0) this.childNodes.splice(idx, 1);
      } else {
        this.newInserts += 1;
        node.parentNode?.removeChild(node);
      }
      const refIdx = ref ? this.childNodes.indexOf(ref) : -1;
      if (refIdx >= 0) this.childNodes.splice(refIdx, 0, node);
      else this.childNodes.push(node);
      this.relink();
      return node;
    }

    removeChild(node: FakeNode): FakeNode {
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

  function fakeNode(nodeType: number, label: string, data?: string): FakeNode {
    return {
      nodeType,
      data,
      label,
      parentNode: null,
      nextSibling: null,
      remove() {
        this.parentNode?.removeChild(this);
      },
    };
  }

  test('$insertInstanceBefore moves all live nested root <for> children and skips stationary rows', () => {
    const host = new TemplateElement();
    const container = new FakeContainer();
    const outerStart = fakeNode(8, 'wr-outer', 'wr');
    const row0Head = fakeNode(1, 'R0');
    const row0InnerStart = fakeNode(8, 'wr-r0', 'wr');
    const c0 = fakeNode(1, 'C0');
    const c1 = fakeNode(1, 'C1');
    const row1Head = fakeNode(1, 'R1');
    const row1InnerStart = fakeNode(8, 'wr-r1', 'wr');
    const d0 = fakeNode(1, 'D0');

    for (const n of [outerStart, row0Head, row0InnerStart, c0, c1, row1Head, row1InnerStart, d0]) {
      container.insertBefore(n, null);
    }

    const emptyMeta: TemplateBlockMeta = { h: '' };
    const mk = (node: FakeNode): TemplateInstance => ({
      meta: emptyMeta, container: container as unknown as ParentNode & Node,
      nodes: [node as unknown as Node], targets: [], conds: [], repeats: [],
    });
    const row0: TemplateInstance = {
      meta: emptyMeta, container: container as unknown as ParentNode & Node,
      nodes: [row0Head as unknown as Node, row0InnerStart as unknown as Node],
      targets: [], conds: [], repeats: [],
    };
    row0.repeats.push({
      collection: 'items', itemVar: 'item', blockIndex: 1,
      container: container as unknown as ParentNode & Node,
      start: row0InnerStart as unknown as Comment,
      owner: row0, instances: [mk(c0), mk(c1)], synced: true,
    });
    const row1: TemplateInstance = {
      meta: emptyMeta, container: container as unknown as ParentNode & Node,
      nodes: [row1Head as unknown as Node, row1InnerStart as unknown as Node],
      targets: [], conds: [], repeats: [],
    };
    row1.repeats.push({
      collection: 'items', itemVar: 'item', blockIndex: 1,
      container: container as unknown as ParentNode & Node,
      start: row1InnerStart as unknown as Comment,
      owner: row1, instances: [mk(d0)], synced: true,
    });

    // Stationary row0 already sits immediately before row1Head (via C1.nextSibling === row1Head): 0 moves!
    container.existingMoves = 0;
    host.$insertInstanceBefore(
      row1Head as unknown as Node,
      container as unknown as ParentNode & Node,
      row0,
    );
    host.$insertInstanceBefore(
      null,
      container as unknown as ParentNode & Node,
      row1,
    );
    assert.equal(container.existingMoves, 0, 'stationary rows must cause 0 insertBefore moves');

    // Move row1 before row0Head: carries D0, leaving row0 + C0 + C1 intact.
    host.$insertInstanceBefore(
      row0Head as unknown as Node,
      container as unknown as ParentNode & Node,
      row1,
    );
    assert.deepEqual(container.labels(), ['R1', 'D0', 'R0', 'C0', 'C1']);

    // Move row0 before row1Head: carries both C0 and C1 even though row0.nodes only holds [R0, wr-r0].
    host.$insertInstanceBefore(
      row1Head as unknown as Node,
      container as unknown as ParentNode & Node,
      row0,
    );
    assert.deepEqual(container.labels(), ['R0', 'C0', 'C1', 'R1', 'D0']);
  });

  test('$insertInstanceBefore walks through nested <if> -> <for> and sibling root <for>s', () => {
    const host = new TemplateElement();
    const container = new FakeContainer();
    const outerStart = fakeNode(8, 'wr-outer', 'wr');
    const r0Head = fakeNode(1, 'R0');
    const r0ForA = fakeNode(8, 'wr-a', 'wr');
    const a0 = fakeNode(1, 'A0');
    const a1 = fakeNode(1, 'A1');
    const r0CondForB = fakeNode(8, 'wr-b', 'wr');
    const b0 = fakeNode(1, 'B0');
    const b1 = fakeNode(1, 'B1');
    const r1Head = fakeNode(1, 'R1');

    for (const n of [outerStart, r0Head, r0ForA, a0, a1, r0CondForB, b0, b1, r1Head]) {
      container.insertBefore(n, null);
    }

    const emptyMeta: TemplateBlockMeta = { h: '' };
    const mk = (node: FakeNode): TemplateInstance => ({
      meta: emptyMeta, container: container as unknown as ParentNode & Node,
      nodes: [node as unknown as Node], targets: [], conds: [], repeats: [],
    });
    const row0: TemplateInstance = {
      meta: emptyMeta, container: container as unknown as ParentNode & Node,
      nodes: [r0Head as unknown as Node, r0ForA as unknown as Node, r0CondForB as unknown as Node],
      targets: [], conds: [], repeats: [],
    };
    const condInst: TemplateInstance = {
      meta: emptyMeta, container: container as unknown as ParentNode & Node,
      parent: row0,
      nodes: [r0CondForB as unknown as Node], targets: [], conds: [], repeats: [],
    };
    condInst.repeats.push({
      collection: 'bs', itemVar: 'b', blockIndex: 2,
      container: container as unknown as ParentNode & Node,
      start: r0CondForB as unknown as Comment,
      owner: condInst, instances: [mk(b0), mk(b1)], synced: true,
    });
    row0.repeats.push({
      collection: 'as', itemVar: 'a', blockIndex: 1,
      container: container as unknown as ParentNode & Node,
      start: r0ForA as unknown as Comment,
      owner: row0, instances: [mk(a0), mk(a1)], synced: true,
    });
    row0.conds.push(condInst);
    const row1 = mk(r1Head);

    host.$insertInstanceBefore(
      r0Head as unknown as Node,
      container as unknown as ParentNode & Node,
      row1,
    );
    assert.deepEqual(container.labels(), ['R1', 'R0', 'A0', 'A1', 'B0', 'B1']);

    host.$insertInstanceBefore(
      r1Head as unknown as Node,
      container as unknown as ParentNode & Node,
      row0,
    );
    assert.deepEqual(container.labels(), ['R0', 'A0', 'A1', 'B0', 'B1', 'R1']);
  });

  test('$hydrate excludes descendant root <for> items from owner.nodes and keeps <if><for> teardown clean', () => {
    // Build an SSR tree:
    // <!--wi--><span R0></span><!--wc--><!--wr--><!--wi--><em X0></em><!--wi--><em X1></em><!--/wr--><!--/wc--><!--/wr-->
    const container = new FakeContainer();
    const outerWi = fakeNode(8, 'outer-wi', 'wi');
    const r0Span = Object.assign(fakeNode(1, 'R0'), { localName: 'span', firstChild: null, childNodes: [] });
    const condStart = fakeNode(8, 'wc', 'wc');
    const innerWr = fakeNode(8, 'inner-wr', 'wr');
    const innerWi0 = fakeNode(8, 'wi0', 'wi');
    const x0Em = Object.assign(fakeNode(1, 'X0'), { localName: 'em', firstChild: null, childNodes: [] });
    const innerWi1 = fakeNode(8, 'wi1', 'wi');
    const x1Em = Object.assign(fakeNode(1, 'X1'), { localName: 'em', firstChild: null, childNodes: [] });
    const innerEnd = fakeNode(8, '/wr', '/wr');
    const condEnd = fakeNode(8, '/wc', '/wc');
    const outerEnd = fakeNode(8, 'outer-/wr', '/wr');

    for (const n of [
      outerWi, r0Span, condStart, innerWr, innerWi0, x0Em, innerWi1, x1Em, innerEnd, condEnd, outerEnd,
    ]) {
      container.insertBefore(n, null);
    }

    const leafBlock: TemplateBlockMeta = { h: '<em></em>', l: [2, 0] };
    const condBlock: TemplateBlockMeta = {
      h: '',
      l: [0],
      r: [[1, 'x', 0, [0, 0]]],
    };
    const rowBlock: TemplateBlockMeta = {
      h: '<span></span>',
      l: [2, 0],
      c: [[[() => true, [0]], 1, [0, 1]]],
    };
    const meta: TemplateMeta = {
      v: 8,
      h: '',
      l: [0],
      p: ['show', 'xs'],
      b: [leafBlock, condBlock, rowBlock],
    };

    const host = Object.assign(new TemplateElement(), { show: true, xs: ['x0', 'x1'] });
    Object.defineProperty(host, '$meta', { value: meta });

    const hydrate = host as unknown as {
      $hydrate(
        ssrRoot: Node,
        blockMeta: TemplateBlockMeta,
        scope?: unknown,
        rangeStart?: Node,
        rangeEnd?: Node | null,
      ): TemplateInstance;
    };
    const rowInst = hydrate.$hydrate(
      container as unknown as Node,
      rowBlock,
      undefined,
      outerWi as unknown as Node,
      outerEnd as unknown as Node,
    );

    // owner.nodes and condInst.nodes must hold ONLY their own root nodes (not X0/X1).
    const slot0 = rowInst.conds[0];
    const condInst = slot0 && 'meta' in slot0 ? slot0 : undefined;
    assert.ok(condInst);
    assert.deepEqual(condInst.nodes, [innerWr as unknown as Node]);
    assert.deepEqual(rowInst.nodes, [r0Span as unknown as Node, innerWr as unknown as Node]);
    assert.equal(condInst.repeats[0].instances.length, 2);

    // Removing the outer row must still remove R0, innerWr, X0, AND X1 cleanly.
    host.$removeInstance(rowInst);
    assert.deepEqual(container.labels(), []);
    assert.deepEqual(
      container.childNodes.map((n) => n.label),
      ['outer-wi', 'outer-/wr'],
    );
  });

  test('$insertInstanceBefore uses atomic moveBefore() for connected moves and falls back to insertBefore()', () => {
    const host = new TemplateElement();
    const container = new FakeContainer() as FakeContainer & {
      isConnected: boolean;
      moveBefore?: (node: FakeNode, ref: FakeNode | null) => void;
    };
    container.isConnected = true;

    const a = Object.assign(fakeNode(1, 'A'), { isConnected: true });
    const b = Object.assign(fakeNode(1, 'B'), { isConnected: true });
    const c = Object.assign(fakeNode(1, 'C'), { isConnected: false });
    container.insertBefore(a, null);
    container.insertBefore(b, null);

    let atomicCalls = 0;
    let shouldThrow = false;
    container.moveBefore = (node: FakeNode, ref: FakeNode | null) => {
      if (shouldThrow) throw new Error('HierarchyRequestError');
      atomicCalls += 1;
      const idx = container.childNodes.indexOf(node);
      if (idx >= 0) container.childNodes.splice(idx, 1);
      const refIdx = ref ? container.childNodes.indexOf(ref) : -1;
      if (refIdx >= 0) container.childNodes.splice(refIdx, 0, node);
      else container.childNodes.push(node);
      for (let i = 0; i < container.childNodes.length; i++) {
        container.childNodes[i].parentNode = container;
        container.childNodes[i].nextSibling = container.childNodes[i + 1] ?? null;
      }
    };

    const emptyMeta: TemplateBlockMeta = { h: '' };
    const mk = (node: FakeNode): TemplateInstance => ({
      meta: emptyMeta, container: container as unknown as ParentNode & Node,
      nodes: [node as unknown as Node], targets: [], conds: [], repeats: [],
    });

    // 1. Connected same-tree move uses moveBefore() without calling insertBefore().
    container.existingMoves = 0;
    host.$insertInstanceBefore(a as unknown as Node, container as unknown as ParentNode & Node, mk(b));
    assert.equal(atomicCalls, 1);
    assert.equal(container.existingMoves, 0);
    assert.deepEqual(container.labels(), ['B', 'A']);

    // 2. Detached (newly staged) node skips moveBefore() and uses insertBefore().
    container.newInserts = 0;
    host.$insertInstanceBefore(a as unknown as Node, container as unknown as ParentNode & Node, mk(c));
    assert.equal(atomicCalls, 1);
    assert.equal(container.newInserts, 1);
    assert.deepEqual(container.labels(), ['B', 'C', 'A']);

    // 3. When moveBefore() throws, falls back cleanly to insertBefore() and restores focus if lost.
    shouldThrow = true;
    container.existingMoves = 0;
    let focusedOptions: unknown;
    const fakeDoc = { activeElement: a as unknown as Element | null };
    Object.assign(a, {
      ownerDocument: fakeDoc,
      focus(opts: unknown) {
        focusedOptions = opts;
        fakeDoc.activeElement = a as unknown as Element;
      },
    });
    const origInsertBefore = container.insertBefore.bind(container);
    container.insertBefore = (node: FakeNode, ref: FakeNode | null) => {
      if (node === a) fakeDoc.activeElement = null; // Simulate Safari/iOS losing focus on insertBefore
      return origInsertBefore(node, ref);
    };
    host.$insertInstanceBefore(b as unknown as Node, container as unknown as ParentNode & Node, mk(a));
    assert.equal(atomicCalls, 1);
    assert.equal(container.existingMoves, 1);
    assert.deepEqual(container.labels(), ['A', 'B', 'C']);
    assert.deepEqual(focusedOptions, { preventScroll: true }, 'insertBefore fallback must restore focus without scrolling');
    assert.equal(fakeDoc.activeElement, a as unknown as Element);
  });

  test('$hydrate keeps trailing siblings when a root repeat wraps cells in a child container (ARIA virtual grid shape)', () => {
    const container = new FakeContainer();
    const condStart = fakeNode(8, 'wc', 'wc');
    const gridStart = fakeNode(8, 'grid-wr', 'wr');
    const rowWrapper = new FakeContainer() as FakeContainer & FakeNode & { localName: string };
    rowWrapper.nodeType = 1;
    rowWrapper.localName = 'div';
    rowWrapper.label = 'row-wrapper';
    rowWrapper.parentNode = null;
    rowWrapper.nextSibling = null;
    rowWrapper.remove = function () { this.parentNode?.removeChild(this); };
    const cell0 = Object.assign(fakeNode(1, 'CELL0'), { localName: 'div', firstChild: null, childNodes: [] });
    rowWrapper.insertBefore(cell0, null);
    const trailing = Object.assign(fakeNode(1, 'AFTER'), { localName: 'span', firstChild: null, childNodes: [] });
    const condEnd = fakeNode(8, '/wc', '/wc');

    for (const n of [condStart, gridStart, rowWrapper, trailing, condEnd]) {
      container.insertBefore(n, null);
    }

    const cellBlock: TemplateBlockMeta = { h: '<div></div>', l: [2, 0] };
    const condBlock: TemplateBlockMeta = {
      h: '<span></span>',
      l: [2, 0],
      r: [[0, 'cell', 0, [0, 0]]],
    };
    const meta: TemplateMeta = {
      v: 8, h: '', l: [0], p: ['cells'], b: [cellBlock, condBlock],
    };

    const host = Object.assign(new TemplateElement(), { cells: ['c0'] });
    Object.defineProperty(host, '$meta', { value: meta });
    Object.defineProperty(host, '$hydrateRepeats', {
      value(instance: TemplateInstance, repeats: NonNullable<TemplateBlockMeta['r']>): void {
        const cellInst: TemplateInstance = {
          meta: cellBlock,
          container: rowWrapper as unknown as ParentNode & Node,
          parent: instance,
          nodes: [cell0 as unknown as Node],
          targets: [],
          conds: [],
          repeats: [],
        };
        instance.repeats[0] = {
          collection: 'cells',
          itemVar: 'cell',
          blockIndex: repeats[0][2],
          container: container as unknown as ParentNode & Node,
          start: gridStart as unknown as Comment,
          owner: instance,
          instances: [cellInst],
          synced: true,
        };
      },
    });
    const hydrate = host as unknown as {
      $hydrate(
        ssrRoot: Node,
        blockMeta: TemplateBlockMeta,
        scope?: unknown,
        rangeStart?: Node,
        rangeEnd?: Node | null,
      ): TemplateInstance;
    };

    const condInst = hydrate.$hydrate(
      container as unknown as Node,
      condBlock,
      undefined,
      condStart as unknown as Node,
      condEnd as unknown as Node,
    );

    assert.equal(
      condInst.nodes.includes(trailing as unknown as Node),
      true,
      'trailing outer sibling must not be truncated when repeat instances live inside a wrapper element',
    );
    host.$removeInstance(condInst);
    assert.equal(trailing.parentNode, null, 'hiding the conditional must remove its trailing sibling');
  });

  test('$hydrate preserves exact-size 1-node and non-comment 2-node fast paths when nested structural bindings exist', () => {
    const emptyBlock: TemplateBlockMeta = { h: '', l: [0] };
    const oneNodeRowBlock: TemplateBlockMeta = {
      h: '<div></div>',
      l: [2, 1],
      r: [[0, 'x', 0, [1, 0]]],
    };
    const twoNodeRowBlock: TemplateBlockMeta = {
      h: '<span></span><em></em>',
      l: [4, 1, 0],
      r: [[0, 'x', 0, [1, 0]]],
    };
    const meta: TemplateMeta = {
      v: 8, h: '', l: [0], p: ['xs'], b: [emptyBlock, oneNodeRowBlock, twoNodeRowBlock],
    };

    const runHydrate = (block: TemplateBlockMeta, nodes: FakeNode[]): { inst: TemplateInstance; pushCalls: number } => {
      const container = new FakeContainer();
      const start = fakeNode(8, 'wi', 'wi');
      const end = fakeNode(8, '/wr', '/wr');
      container.insertBefore(start, null);
      for (const n of nodes) container.insertBefore(n, null);
      container.insertBefore(end, null);

      const host = Object.assign(new TemplateElement(), { xs: [] as string[] });
      Object.defineProperty(host, '$meta', { value: meta });
      const hydrate = host as unknown as {
        $hydrate(
          ssrRoot: Node,
          blockMeta: TemplateBlockMeta,
          scope?: unknown,
          rangeStart?: Node,
          rangeEnd?: Node | null,
        ): TemplateInstance;
      };

      const origPush = Array.prototype.push;
      let pushCalls = 0;
      Array.prototype.push = function (this: unknown[], ...args: unknown[]): number {
        if (args.length === 1 && args[0] === nodes[0]) pushCalls += 1;
        return origPush.apply(this, args);
      };
      try {
        const inst = hydrate.$hydrate(
          container as unknown as Node,
          block,
          undefined,
          start as unknown as Node,
          end as unknown as Node,
        );
        return { inst, pushCalls };
      } finally {
        Array.prototype.push = origPush;
      }
    };

    // 1-node row with an inner nested <for> inside the <div> wrapper -> hits [first] fast path (0 push calls).
    const wrapDiv = new FakeContainer() as FakeContainer & FakeNode & { localName: string };
    wrapDiv.nodeType = 1;
    wrapDiv.localName = 'div';
    wrapDiv.label = 'wrap';
    wrapDiv.parentNode = null;
    wrapDiv.nextSibling = null;
    wrapDiv.remove = function () { this.parentNode?.removeChild(this); };
    wrapDiv.insertBefore(fakeNode(8, 'wr', 'wr'), null);
    wrapDiv.insertBefore(fakeNode(8, '/wr', '/wr'), null);

    const one = runHydrate(oneNodeRowBlock, [wrapDiv]);
    assert.deepEqual(one.inst.nodes, [wrapDiv as unknown as Node]);
    assert.equal(one.inst.repeats.length, 1);
    assert.equal(one.pushCalls, 0, 'single-node hydrated row must use exact [first] literal');

    // 2-node row starting with a non-comment element -> hits [first, second] fast path (0 push calls).
    const spanEl = new FakeContainer() as FakeContainer & FakeNode & { localName: string };
    spanEl.nodeType = 1;
    spanEl.localName = 'span';
    spanEl.label = 'span';
    spanEl.parentNode = null;
    spanEl.nextSibling = null;
    spanEl.remove = function () { this.parentNode?.removeChild(this); };
    spanEl.insertBefore(fakeNode(8, 'wr', 'wr'), null);
    spanEl.insertBefore(fakeNode(8, '/wr', '/wr'), null);
    const emEl = Object.assign(fakeNode(1, 'em'), { localName: 'em', firstChild: null, childNodes: [] });

    const two = runHydrate(twoNodeRowBlock, [spanEl, emEl]);
    assert.deepEqual(two.inst.nodes, [spanEl as unknown as Node, emEl as unknown as Node]);
    assert.equal(two.inst.repeats.length, 1);
    assert.equal(two.pushCalls, 0, 'two-node row with non-comment first node must use exact [first, second] literal');
  });

  test('scoped <for> updates skip outer-scope bindings and unchanged frozen rows, while outer roots and shared collection roots still update every row', () => {
    const rowTextNodes: Array<{ data: string }> = [];
    const themeTextNodes: Array<{ data: string }> = [];
    let themeReads = 0;
    let labelReads = 0;

    type Row = { id: string; label: string };
    // Read-counting spy returning a constant value (rows must expose
    // stable bound properties under the fs:3 contract).
    const mkRow = (id: string, label: string): Row => {
      const obj = { id };
      Object.defineProperty(obj, 'label', {
        enumerable: true,
        get() { labelReads += 1; return label; },
      });
      return Object.freeze(obj) as Row;
    };

    const r0 = mkRow('a', 'Alpha');
    const r1 = mkRow('b', 'Beta');
    const r2 = mkRow('c', 'Gamma');

    const rowBlock: TemplateBlockMeta = {
      h: '<li><span></span><em></em></li>',
      tx: [
        [[1, 0], [1]], // row.label
        [[2, 0], [2]], // theme
      ],
      fs: 3,
      dp: { row: [0], theme: [1] },
    };
    const meta: TemplateMeta = {
      v: 8,
      h: '<ul></ul>',
      r: [[0, 'row', 0, [1, 0], 3]],
      dp: { rows: [0], theme: [-1] },
      p: ['rows', ['row', 'label'], 'theme', 'id'],
      b: [rowBlock],
    };

    let currentTheme = 'light';
    const observableSet = new Set(['rows', 'theme']);
    const host = Object.assign(new TemplateElement(), { rows: [r0, r1, r2] });
    Object.defineProperty(host, '$on', { value: () => observableSet });
    Object.defineProperty(host, 'theme', {
      enumerable: true,
      get() { themeReads += 1; return currentTheme; },
    });
    Object.defineProperty(host, '$meta', { value: meta });
    Object.defineProperty(host, '$ready', { value: true, writable: true });
    Object.defineProperty(host, '$hydrated', { value: true, writable: true });

    const container = new FakeContainer();
    const start = fakeNode(8, 'wr', 'wr');
    container.insertBefore(start, null);

    const makeRowInst = (row: Row): TemplateInstance => {
      const nameNode = { nodeType: 3, data: row.label };
      const themeNode = { nodeType: 3, data: currentTheme };
      rowTextNodes.push(nameNode);
      themeTextNodes.push(themeNode);
      const li = fakeNode(1, row.id);
      container.insertBefore(li, null);
      return {
        meta: rowBlock,
        scope: { name: 'row', value: row, known: true },
        container: container as unknown as ParentNode & Node,
        nodes: [li as unknown as Node],
        targets: [nameNode as unknown as Node, themeNode as unknown as Node],
        conds: [],
        repeats: [],
      };
    };

    const rowInstances = [r0, r1, r2].map(makeRowInst);
    const rootInst: TemplateInstance = {
      meta,
      container: container as unknown as ParentNode & Node,
      nodes: [],
      targets: [],
      conds: [],
      repeats: [{
        collection: 'rows',
        itemVar: 'row',
        blockIndex: 0,
        container: container as unknown as ParentNode & Node,
        start: start as unknown as Comment,
        owner: null as unknown as TemplateInstance,
        instances: rowInstances,
        synced: true,
        keyState: {
          path: 'id',
          warned: false,
          keys: ['a', 'b', 'c'],
          nextKeys: [],
          map: new Map(),
          d: false,
        },
      }],
    };
    rootInst.repeats[0].owner = rootInst;
    Object.defineProperty(host, '$root', { value: rootInst, writable: true });

    // Reset read counters after initial setup.
    labelReads = 0;
    themeReads = 0;

    // 1. Edit single frozen row r1: r0 & r2 skip completely, r1 runs ONLY dp['row'] (zero theme reads!).
    const r1Next = mkRow('b', 'Beta Updated');
    host.rows = [r0, r1Next, r2];
    host[REQUEST_UPDATE]('rows');
    host[FLUSH_UPDATES]();

    assert.equal(labelReads, 1, 'only the single edited frozen row should read row.label');
    assert.equal(themeReads, 0, 'collection-only update must not re-evaluate outer-scope theme bindings');
    assert.deepEqual(rowTextNodes.map((n) => n.data), ['Alpha', 'Beta Updated', 'Gamma']);
    assert.deepEqual(themeTextNodes.map((n) => n.data), ['light', 'light', 'light']);

    // 2. Outer root `theme` changes: ALL frozen rows update theme via dp['theme'] with zero row.label reads!
    labelReads = 0;
    themeReads = 0;
    currentTheme = 'dark';
    host[REQUEST_UPDATE]('theme');
    host[FLUSH_UPDATES]();

    assert.equal(themeReads, 3, 'outer root update must patch every row including frozen ones');
    assert.equal(labelReads, 0, 'outer root update must not re-evaluate row.label bindings');
    assert.deepEqual(themeTextNodes.map((n) => n.data), ['dark', 'dark', 'dark']);

    // 3. Explicit full refresh (no path): updates BOTH row.label and theme on every row including frozen ones.
    labelReads = 0;
    themeReads = 0;
    host[REQUEST_UPDATE]();
    assert.equal(labelReads, 3, 'full refresh must re-evaluate row bindings on every row');
    assert.equal(themeReads, 3, 'full refresh must re-evaluate outer bindings on every row');
  });

  test('collection root shared with row body still updates row outer bindings even when items are frozen', () => {
    const r0 = Object.freeze({ id: 'a', name: 'One' });
    const r1 = Object.freeze({ id: 'b', name: 'Two' });
    const nameNodes = [{ nodeType: 3, data: 'One' }, { nodeType: 3, data: 'Two' }];
    const themeNodes = [{ nodeType: 3, data: 'light' }, { nodeType: 3, data: 'light' }];

    const rowBlock: TemplateBlockMeta = {
      h: '<li><span></span><em></em></li>',
      tx: [
        [[1, 0], [1]], // row.name
        [[2, 0], [2]], // state.theme
      ],
      fs: 3,
      dp: { row: [0], state: [1] },
    };
    const meta: TemplateMeta = {
      v: 8,
      h: '<ul></ul>',
      r: [[0, 'row', 0, [1, 0], 3]],
      // Compiler emits BOTH repeat sync (0) and child descent (-1) for shared root `state`.
      dp: { state: [0, -1] },
      p: [['state', 'rows'], ['row', 'name'], ['state', 'theme'], 'id'],
      b: [rowBlock],
    };

    const host = Object.assign(new TemplateElement(), {
      state: { rows: [r0, r1], theme: 'light' },
    });
    Object.defineProperty(host, '$meta', { value: meta });
    Object.defineProperty(host, '$ready', { value: true, writable: true });
    Object.defineProperty(host, '$hydrated', { value: true, writable: true });

    const container = new FakeContainer();
    const start = fakeNode(8, 'wr', 'wr');
    container.insertBefore(start, null);
    const instances: TemplateInstance[] = [r0, r1].map((row, i) => ({
      meta: rowBlock,
      scope: { name: 'row', value: row, known: true },
      container: container as unknown as ParentNode & Node,
      nodes: [fakeNode(1, row.id) as unknown as Node],
      targets: [nameNodes[i] as unknown as Node, themeNodes[i] as unknown as Node],
      conds: [],
      repeats: [],
    }));
    const rootInst: TemplateInstance = {
      meta,
      container: container as unknown as ParentNode & Node,
      nodes: [],
      targets: [],
      conds: [],
      repeats: [{
        collection: ['state', 'rows'],
        itemVar: 'row',
        blockIndex: 0,
        container: container as unknown as ParentNode & Node,
        start: start as unknown as Comment,
        owner: null as unknown as TemplateInstance,
        instances,
        synced: true,
        keyState: { path: 'id', warned: false, keys: ['a', 'b'], nextKeys: [], map: new Map(), d: false },
      }],
    };
    rootInst.repeats[0].owner = rootInst;
    Object.defineProperty(host, '$root', { value: rootInst, writable: true });

    // Replace `state` with the EXACT SAME frozen rows and a new `state.theme`.
    host.state = { rows: [r0, r1], theme: 'high-contrast' };
    host[REQUEST_UPDATE]('state');
    host[FLUSH_UPDATES]();

    assert.deepEqual(nameNodes.map((n) => n.data), ['One', 'Two']);
    assert.deepEqual(themeNodes.map((n) => n.data), ['high-contrast', 'high-contrast']);
  });

  test('deferred SSR activation replays primitive and frozen <for> writes against stale SSR DOM', () => {
    const runDeferredCase = (
      itemPath: string | readonly string[],
      nextItems: unknown[],
      expectedText: string,
    ): void => {
      const rowBlock: TemplateBlockMeta = {
        h: '<li></li>',
        l: [3, 1],
        tx: [[[1, 0], [1]]],
        fs: 3,
      };
      const meta: TemplateMeta = {
        v: 8,
        h: '<ul></ul>',
        l: [3, 1],
        r: [[0, 'item', 0, [1, 0]]],
        dp: { items: [0] },
        p: ['items', itemPath],
        b: [rowBlock],
        tr: ['items'],
      };

      const ul = new FakeContainer() as FakeContainer & FakeNode & { localName: string };
      ul.nodeType = 1;
      ul.localName = 'ul';
      ul.label = 'ul';
      ul.parentNode = null;
      ul.nextSibling = null;
      ul.remove = function () { this.parentNode?.removeChild(this); };

      const wr = fakeNode(8, 'wr', 'wr');
      const wi = fakeNode(8, 'wi', 'wi');
      const li = new FakeContainer() as FakeContainer & FakeNode & { localName: string };
      li.nodeType = 1;
      li.localName = 'li';
      li.label = 'li';
      li.parentNode = null;
      li.nextSibling = null;
      li.remove = function () { this.parentNode?.removeChild(this); };
      const ssrText = fakeNode(3, 'First', 'First');
      li.insertBefore(ssrText, null);
      const wrEnd = fakeNode(8, '/wr', '/wr');
      for (const n of [wr, wi, li, wrEnd]) ul.insertBefore(n, null);

      const host = new TemplateElement();
      Object.assign(host, {
        tagName: 'DEFERRED-LIST',
        childNodes: [ul],
        children: [ul],
        isConnected: true,
      });
      Object.defineProperty(host, '$meta', { value: meta, writable: true });
      Object.defineProperty(host, '$deferredSSR', { value: true, writable: true });
      Object.defineProperty(host, '$ready', { value: true, writable: true });
      Object.defineProperty(host, '$ts', {
        value: Object.assign(Object.create(null) as Record<string, unknown>, { items: nextItems }),
        writable: true,
      });
      Object.defineProperty(host, '$dr', { value: new Set(['items']), writable: true });

      (host as unknown as { $activateDeferredSSR(): void }).$activateDeferredSSR();
      assert.equal(ssrText.data, expectedText);
    };

    runDeferredCase('item', ['Updated'], 'Updated');
    runDeferredCase('item', [undefined], '');
    runDeferredCase('item', new Array<string | undefined>(1), '');
    runDeferredCase(['item', 'label'], [Object.freeze({ label: 'Frozen Updated' })], 'Frozen Updated');
  });

  test('unknown-to-known SSR repeat transition reconciles gated outer bindings and live-property rows reset edited DOM values', () => {
    // 1. Unknown-to-known transition catches up outer `theme` updates that were gated while collection was missing.
    const nameNode = { nodeType: 3, data: 'SSR Name' };
    const themeNode = { nodeType: 3, data: 'light' };
    const rowBlock: TemplateBlockMeta = {
      h: '<li><span></span><em></em></li>',
      tx: [[[1, 0], [1]], [[2, 0], [2]]],
      fs: 3,
      dp: { row: [0], theme: [1] },
    };
    const meta: TemplateMeta = {
      v: 8,
      h: '<ul></ul>',
      r: [[0, 'row', 0, [1, 0]]],
      dp: { rows: [0], theme: [-1] },
      p: ['rows', ['row', 'name'], 'theme'],
      b: [rowBlock],
    };
    const obs = new Set(['rows', 'theme']);
    const host = Object.assign(new TemplateElement(), { theme: 'light', rows: undefined as unknown });
    Object.defineProperty(host, '$on', { value: () => obs });
    Object.defineProperty(host, '$meta', { value: meta, writable: true });
    Object.defineProperty(host, '$ready', { value: true, writable: true });
    Object.defineProperty(host, '$hydrated', { value: true, writable: true });
    Object.defineProperty(host, '$us', { value: true, writable: true });

    const container = new FakeContainer();
    const start = fakeNode(8, 'wr', 'wr');
    container.insertBefore(start, null);
    const rowInst: TemplateInstance = {
      meta: rowBlock,
      scope: { name: 'row', value: undefined, known: false },
      container: container as unknown as ParentNode & Node,
      nodes: [fakeNode(1, 'li') as unknown as Node],
      targets: [nameNode as unknown as Node, themeNode as unknown as Node],
      conds: [],
      repeats: [],
    };
    const rootInst: TemplateInstance = {
      meta,
      container: container as unknown as ParentNode & Node,
      nodes: [],
      targets: [],
      conds: [],
      repeats: [{
        collection: 'rows',
        itemVar: 'row',
        blockIndex: 0,
        container: container as unknown as ParentNode & Node,
        start: start as unknown as Comment,
        owner: null as unknown as TemplateInstance,
        instances: [rowInst],
        synced: false,
      }],
    };
    rootInst.repeats[0].owner = rootInst;
    Object.defineProperty(host, '$root', { value: rootInst, writable: true });

    // Outer `theme` changes while row scope is unknown -> gated at SSR value 'light'.
    host.theme = 'dark';
    host[REQUEST_UPDATE]('theme');
    host[FLUSH_UPDATES]();
    assert.equal(themeNode.data, 'light');

    // Collection arrives -> full row pass catches up BOTH `row.name` AND gated `theme`!
    host.rows = [Object.freeze({ name: 'Live Name' })];
    host[REQUEST_UPDATE]('rows');
    host[FLUSH_UPDATES]();
    assert.equal(nameNode.data, 'Live Name');
    assert.equal(themeNode.data, 'dark');

    // 2. Native live-property row (`:value`, absent `fs`) resets user-edited input.value when same primitive is reassigned.
    const fakeInput = { nodeType: 1, value: '123' };
    const inputBlock: TemplateBlockMeta = {
      h: '<input>',
      a: [['value', 4, 1]],
      ag: [[1, 0, 1]],
    };
    const inputMeta: TemplateMeta = {
      v: 8,
      h: '<div></div>',
      r: [[0, 'item', 0, [1, 0]]],
      dp: { items: [0] },
      p: ['items', 'item'],
      b: [inputBlock],
    };
    const inputHost = Object.assign(new TemplateElement(), { items: ['123'] });
    Object.defineProperty(inputHost, '$on', { value: () => new Set(['items']) });
    Object.defineProperty(inputHost, '$meta', { value: inputMeta, writable: true });
    Object.defineProperty(inputHost, '$ready', { value: true, writable: true });
    Object.defineProperty(inputHost, '$hydrated', { value: true, writable: true });
    const inputContainer = new FakeContainer();
    const inputStart = fakeNode(8, 'wr', 'wr');
    inputContainer.insertBefore(inputStart, null);
    const inputRow: TemplateInstance = {
      meta: inputBlock,
      scope: { name: 'item', value: '123', known: true },
      container: inputContainer as unknown as ParentNode & Node,
      nodes: [fakeInput as unknown as Node],
      targets: [fakeInput as unknown as Node],
      conds: [],
      repeats: [],
    };
    const inputRoot: TemplateInstance = {
      meta: inputMeta,
      container: inputContainer as unknown as ParentNode & Node,
      nodes: [],
      targets: [],
      conds: [],
      repeats: [{
        collection: 'items',
        itemVar: 'item',
        blockIndex: 0,
        container: inputContainer as unknown as ParentNode & Node,
        start: inputStart as unknown as Comment,
        owner: null as unknown as TemplateInstance,
        instances: [inputRow],
        synced: true,
      }],
    };
    inputRoot.repeats[0].owner = inputRoot;
    Object.defineProperty(inputHost, '$root', { value: inputRoot, writable: true });

    // Simulate user typing invalid text and validation handler reassigning the same primitive array.
    fakeInput.value = 'invalid';
    inputHost.items = ['123'];
    inputHost[REQUEST_UPDATE]('items');
    inputHost[FLUSH_UPDATES]();
    assert.equal(fakeInput.value, '123');
  });

  test('empty-body flat conditional preserves its wc anchor across open/close/reopen cycles', () => {
    let show = false;
    const emptyBlock: TemplateBlockMeta = { h: '' };
    const meta: TemplateMeta = {
      v: 8,
      h: '',
      c: [[[() => show, []], 0, [0, 0]]],
      b: [emptyBlock],
    };
    const container = new FakeContainer();
    const anchor = fakeNode(8, 'wc', 'wc');
    container.insertBefore(anchor, null);

    const root: TemplateInstance = {
      meta,
      container: container as unknown as ParentNode & Node,
      nodes: [anchor as unknown as Node],
      targets: [],
      conds: [anchor as unknown as Comment],
      repeats: [],
    };
    const host = new TemplateElement();
    Object.defineProperties(host, {
      $meta: { value: meta },
      $root: { value: root },
      $ready: { value: true },
      $createBlockInstance: {
        value: (): TemplateInstance => ({
          meta: emptyBlock,
          container: container as unknown as ParentNode & Node,
          parent: root,
          nodes: [],
          targets: [],
          conds: [],
          repeats: [],
        }),
      },
    });
    const toggle = (host as unknown as { $toggleCond(o: TemplateInstance, idx: number): void }).$toggleCond;

    // Open empty body: slot becomes active TemplateInstance retaining the original wc anchor.
    show = true;
    toggle.call(host, root, 0);
    const active = root.conds[0];
    assert.ok(active && 'meta' in active, 'active empty conditional must store TemplateInstance directly in flat slot');
    assert.equal(active.anchor, anchor as unknown as Comment);
    assert.equal(anchor.data, 'wc');

    // Close empty body: slot restores the exact original anchor with data === 'wc'.
    show = false;
    toggle.call(host, root, 0);
    assert.equal(root.conds[0], anchor as unknown as Comment);
    assert.equal(anchor.data, 'wc');
    assert.equal(anchor.parentNode, container);

    // Reopen works cleanly using the preserved anchor.
    show = true;
    toggle.call(host, root, 0);
    assert.ok(root.conds[0] && 'meta' in root.conds[0]);
  });

  test('$wire resolves many sibling offsets in O(N) without quadratic nextSibling scans and skips childNodes for before === 0', () => {
    const count = 80;
    const container = Object.assign(new FakeContainer(), { nodeType: 1 });
    let nextSiblingReads = 0;
    const rawChildren: FakeNode[] = [];
    for (let i = 0; i < count; i++) {
      const span = fakeNode(1, `S${i}`);
      let next: FakeNode | null = null;
      Object.defineProperty(span, 'nextSibling', {
        configurable: true,
        get() { nextSiblingReads++; return next; },
        set(val: FakeNode | null) { next = val; },
      });
      container.insertBefore(span, null);
      rawChildren.push(span);
    }

    // Track external reads of `parent.childNodes` when wiring a single `before === 0` slot.
    let childNodesReads = 0;
    const backing: FakeNode[] = [];
    const onlyChild = fakeNode(1, 'ONLY');
    const singleParent = {
      nodeType: 1,
      get firstChild(): FakeNode | null { return backing[0] ?? null; },
      get childNodes(): FakeNode[] { childNodesReads++; return backing; },
      insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode {
        const refIdx = ref ? backing.indexOf(ref) : -1;
        if (refIdx >= 0) backing.splice(refIdx, 0, node);
        else backing.push(node);
        for (let i = 0; i < backing.length; i++) {
          backing[i].parentNode = singleParent as unknown as FakeContainer;
          backing[i].nextSibling = backing[i + 1] ?? null;
        }
        return node;
      },
    };
    singleParent.insertBefore(onlyChild, null);

    const ownerDoc = {
      createTextNode(text: string) { return fakeNode(3, `T:${text}`, text); },
      createComment(data: string) { return fakeNode(8, `C:${data}`, data); },
    };
    const host = new TemplateElement();
    Object.defineProperty(host, 'ownerDocument', { value: ownerDoc, configurable: true });
    const wire = host as unknown as {
      $wire(root: Node, meta: TemplateBlockMeta): TemplateInstance;
    };

    // 1. Single before === 0 slot uses parent.firstChild without touching parent.childNodes.
    const singleMeta: TemplateBlockMeta = { h: '', tx: [[[0, 0], [0]]] };
    const singleInst = wire.$wire(singleParent as unknown as Node, singleMeta);
    assert.equal(childNodesReads, 0, 'before === 0 must use parent.firstChild without reading parent.childNodes');
    assert.equal(backing.length, 2);
    assert.equal(backing[0], singleInst.targets[0] as unknown as FakeNode);
    assert.equal(backing[1], onlyChild);

    // 2. 80 sibling slots at offsets 0..79 resolve in O(N) without O(N^2) nextSibling hops.
    const tx: NonNullable<TemplateBlockMeta['tx']> = [];
    for (let i = 0; i < count; i++) tx.push([[0, i], [0]]);
    const wideMeta: TemplateBlockMeta = { h: '', tx };
    nextSiblingReads = 0;
    const wideInst = wire.$wire(container as unknown as Node, wideMeta);
    assert.equal(
      nextSiblingReads,
      count,
      'sibling offset lookup must stay O(N) rather than rescanning from firstChild via nextSibling',
    );
    assert.equal(container.childNodes.length, count * 2);
    for (let i = 0; i < count; i++) {
      assert.equal(container.childNodes[i * 2], wideInst.targets[i] as unknown as FakeNode);
      assert.equal(container.childNodes[i * 2 + 1], rawChildren[i]);
    }
  });

  test('$hydrate preserves SSR markers when a w-ref setter throws in $finalize so retry succeeds', async () => {
    const { WebUIElement } = await import('./element.js');
    const container = new FakeContainer();
    const condStart = fakeNode(8, 'wc', 'wc');
    const condSpan = Object.assign(fakeNode(1, 'COND'), { localName: 'span', firstChild: null, childNodes: [] });
    const condEnd = fakeNode(8, '/wc', '/wc');
    const refBtn = Object.assign(fakeNode(1, 'BTN'), { localName: 'button', firstChild: null, childNodes: [] });
    for (const n of [condStart, condSpan, condEnd, refBtn]) {
      container.insertBefore(n, null);
    }

    const condBlock: TemplateBlockMeta = { h: '<span></span>', l: [2, 0] };
    const rootBlock: TemplateBlockMeta = {
      h: '<button></button>',
      l: [2, 0],
      c: [[[() => true, []], 0, [0, 0]]],
      rf: [['btn', 1]],
    };
    const meta: TemplateMeta = { v: 8, h: rootBlock.h, l: rootBlock.l, c: rootBlock.c, rf: rootBlock.rf, b: [condBlock] };

    let shouldThrow = true;
    let assignedBtn: unknown = null;
    const host = new WebUIElement();
    Object.defineProperties(host, {
      $meta: { value: meta, configurable: true },
      btn: {
        configurable: true,
        get() { return assignedBtn; },
        set(val: unknown) {
          if (shouldThrow) throw new Error('ref setter failed');
          assignedBtn = val;
        },
      },
    });
    const hydrate = host as unknown as {
      $hydrate(ssrRoot: Node, blockMeta: TemplateBlockMeta): TemplateInstance;
    };

    // First hydration fails inside $finalize (w-ref setter throws): SSR markers must remain intact.
    assert.throws(() => hydrate.$hydrate(container as unknown as Node, meta), /ref setter failed/);
    assert.equal(condStart.parentNode, container, 'opening wc marker must remain in DOM when $finalize throws');
    assert.equal(condEnd.parentNode, container, 'closing /wc marker must remain in DOM when $finalize throws');

    // Retry once the setter stops throwing: markers are now stripped and the ref is wired cleanly.
    shouldThrow = false;
    const inst = hydrate.$hydrate(container as unknown as Node, meta);
    assert.equal(assignedBtn, refBtn);
    assert.equal(condStart.parentNode, null, 'opening wc marker is removed once hydration succeeds');
    assert.equal(condEnd.parentNode, null, 'closing /wc marker is removed once hydration succeeds');
    assert.ok(inst.conds[0] && 'meta' in inst.conds[0]);
  });
});

describe('coalesced disconnectedCallback teardown and bounded background disposal', () => {
  function makeMountedHost(destroyed: number[], id: number) {
    const el = new TemplateElement();
    const root: TemplateInstance = {
      meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [],
    };
    Object.defineProperties(el, {
      isConnected: { value: false, writable: true, configurable: true },
      $root: { value: root, writable: true, configurable: true },
      $hydrated: { value: true, writable: true, configurable: true },
      $ready: { value: true, writable: true, configurable: true },
    });
    const origDestroy = el.$destroy.bind(el);
    el.$destroy = () => {
      destroyed.push(id);
      origDestroy();
    };
    return el;
  }

  test('coalesces multiple disconnects into a single microtask and cancels on reconnect', () => {
    const origQueue = globalThis.queueMicrotask;
    const microtasks: VoidFunction[] = [];
    globalThis.queueMicrotask = (cb: VoidFunction) => { microtasks.push(cb); };
    try {
      const destroyed: number[] = [];
      const a = makeMountedHost(destroyed, 0);
      const b = makeMountedHost(destroyed, 1);
      const c = makeMountedHost(destroyed, 2);

      a.disconnectedCallback();
      a.disconnectedCallback(); // duplicate disconnect deduplicates
      b.disconnectedCallback();
      c.disconnectedCallback();
      assert.equal(microtasks.length, 1, 'multiple disconnects must schedule exactly one shared microtask');

      // Reconnect `b` before microtask runs: connectedCallback cancels its teardown.
      (b as unknown as { isConnected: boolean }).isConnected = true;
      b.connectedCallback();

      while (microtasks.length) microtasks.shift()!();
      assert.deepEqual(destroyed, [0, 2], 'only disconnected elements are destroyed; reconnected element stays live');
      assert.ok((b as unknown as { $root: unknown }).$root !== null);
    } finally {
      globalThis.queueMicrotask = origQueue;
    }
  });

  test('yields bursts > 32 via scheduler.postTask background priority and supports mid-drain reconnect cancellation', () => {
    const origQueue = globalThis.queueMicrotask;
    const origScheduler = Object.getOwnPropertyDescriptor(globalThis, 'scheduler');
    const microtasks: VoidFunction[] = [];
    const bgTasks: Array<{ cb: VoidFunction; priority?: string }> = [];
    globalThis.queueMicrotask = (cb: VoidFunction) => { microtasks.push(cb); };
    Object.defineProperty(globalThis, 'scheduler', {
      configurable: true,
      writable: true,
      value: {
        postTask(cb: VoidFunction, opts?: { priority?: string }) {
          bgTasks.push({ cb, priority: opts?.priority });
          return Promise.resolve();
        },
      },
    });
    try {
      const destroyed: number[] = [];
      const elements = Array.from({ length: 70 }, (_, i) => makeMountedHost(destroyed, i));
      for (const el of elements) el.disconnectedCallback();
      assert.equal(microtasks.length, 1);

      // Microtask drains first 32 and yields remaining 38 to background postTask.
      microtasks.shift()!();
      assert.equal(destroyed.length, 32);
      assert.equal(bgTasks.length, 1);
      assert.equal(bgTasks[0].priority, 'background');

      // Reconnect element #50 while waiting in background queue.
      (elements[50] as unknown as { isConnected: boolean }).isConnected = true;
      elements[50].connectedCallback();

      // Drain remaining background chunks.
      let chunks = 0;
      while (bgTasks.length) {
        chunks++;
        bgTasks.shift()!.cb();
      }
      assert.equal(chunks, 2, '37 remaining disconnected elements drain in 2 background chunks (32 + 5)');
      assert.equal(destroyed.length, 69);
      assert.equal(destroyed.includes(50), false, 'reconnected element must not be destroyed');
      assert.ok((elements[50] as unknown as { $root: unknown }).$root !== null);
    } finally {
      globalThis.queueMicrotask = origQueue;
      if (origScheduler) Object.defineProperty(globalThis, 'scheduler', origScheduler);
      else Reflect.deleteProperty(globalThis, 'scheduler');
    }
  });

  test('falls back cleanly to setTimeout when scheduler.postTask is unavailable', () => {
    const origQueue = globalThis.queueMicrotask;
    const origScheduler = Object.getOwnPropertyDescriptor(globalThis, 'scheduler');
    const origSetTimeout = globalThis.setTimeout;
    const microtasks: VoidFunction[] = [];
    const timers: VoidFunction[] = [];
    globalThis.queueMicrotask = (cb: VoidFunction) => { microtasks.push(cb); };
    Object.defineProperty(globalThis, 'scheduler', { configurable: true, writable: true, value: undefined });
    globalThis.setTimeout = ((cb: VoidFunction) => { timers.push(cb); return 0; }) as unknown as typeof setTimeout;
    try {
      const destroyed: number[] = [];
      for (let i = 0; i < 40; i++) makeMountedHost(destroyed, i).disconnectedCallback();
      microtasks.shift()!();
      assert.equal(destroyed.length, 32);
      assert.equal(timers.length, 1);
      timers.shift()!();
      assert.equal(destroyed.length, 40);
    } finally {
      globalThis.queueMicrotask = origQueue;
      globalThis.setTimeout = origSetTimeout;
      if (origScheduler) Object.defineProperty(globalThis, 'scheduler', origScheduler);
      else Reflect.deleteProperty(globalThis, 'scheduler');
    }
  });

  test('exceeding PENDING_DESTROY_LIMIT (2000) preserves same-turn reconnects and flushes disconnected overflow synchronously in the microtask', () => {
    const origQueue = globalThis.queueMicrotask;
    const origScheduler = Object.getOwnPropertyDescriptor(globalThis, 'scheduler');
    const microtasks: VoidFunction[] = [];
    const bgTasks: VoidFunction[] = [];
    globalThis.queueMicrotask = (cb: VoidFunction) => { microtasks.push(cb); };
    Object.defineProperty(globalThis, 'scheduler', {
      configurable: true,
      writable: true,
      value: { postTask(cb: VoidFunction) { bgTasks.push(cb); return Promise.resolve(); } },
    });
    try {
      // 1. Moving > 2000 hosts within one synchronous turn must NOT destroy any reconnected host.
      const movedDestroyed: number[] = [];
      const moved = Array.from({ length: 2005 }, (_, i) => makeMountedHost(movedDestroyed, i));
      for (const el of moved) el.disconnectedCallback();
      assert.equal(movedDestroyed.length, 0, 'disconnect must never destroy synchronously before the microtask checkpoint');
      for (const el of moved) {
        (el as unknown as { isConnected: boolean }).isConnected = true;
        el.connectedCallback();
      }
      while (microtasks.length) microtasks.shift()!();
      assert.equal(movedDestroyed.length, 0, 'same-turn reconnected hosts > 2000 must stay mounted');
      assert.equal(bgTasks.length, 0);

      // 2. Leaving > 2000 hosts disconnected flushes all of them synchronously in the microtask without yielding.
      const destroyed: number[] = [];
      for (let i = 0; i < 2005; i++) makeMountedHost(destroyed, i).disconnectedCallback();
      assert.equal(destroyed.length, 0, 'overflow waits for the connection-checked microtask');
      assert.equal(microtasks.length, 1);
      microtasks.shift()!();
      assert.equal(destroyed.length, 2005, 'microtask drains overflow synchronously without yielding to background');
      assert.equal(bgTasks.length, 0, 'no background task should be scheduled when urgent overflow drains');
    } finally {
      globalThis.queueMicrotask = origQueue;
      if (origScheduler) Object.defineProperty(globalThis, 'scheduler', origScheduler);
      else Reflect.deleteProperty(globalThis, 'scheduler');
    }
  });
});

test('updateRoot descends into single-root dp-less conditional subtrees', () => {
  const innerMeta: TemplateBlockMeta = {
    h: '',
    tx: [[[0, 0], [0]]],
  };
  const outerMeta: TemplateBlockMeta = {
    h: '',
    tx: [[[0, 0], [0]]],
    c: [[[() => true, [0]], 1, [0, 0]]],
  };
  const rootMeta: TemplateMeta = {
    v: TEMPLATE_META_VERSION,
    h: '',
    c: [[[() => true, [0]], 0, [0, 0]]],
    dp: { count: [0, -1] },
    p: ['count'],
    b: [outerMeta, innerMeta],
  };

  const outerText = { nodeType: 3, data: '0' } as unknown as Text;
  const innerText = { nodeType: 3, data: '0' } as unknown as Text;
  const innerInst: TemplateInstance = {
    meta: innerMeta,
    container: null,
    nodes: [innerText],
    targets: [innerText],
    conds: [],
    repeats: [],
  };
  const outerInst: TemplateInstance = {
    meta: outerMeta,
    container: null,
    nodes: [outerText],
    targets: [outerText],
    conds: [innerInst],
    repeats: [],
  };
  const rootInst: TemplateInstance = {
    meta: rootMeta,
    container: null,
    nodes: [],
    targets: [],
    conds: [outerInst],
    repeats: [],
  };
  const host = Object.assign(new TemplateElement(), { count: 7 });
  Object.defineProperties(host, {
    $meta: { value: rootMeta },
    $ready: { value: true },
    $root: { value: rootInst },
    $on: { value: () => new Set(['count']) },
  });

  host[REQUEST_UPDATE]('count');
  host[FLUSH_UPDATES]();
  assert.equal(outerText.data, '7', 'dp-less single-root outer conditional updates on root dirty flush');
  assert.equal(innerText.data, '7', 'nested dp-less conditional updates via $updateInstance descent');
});

test('late-chunk :prop handoff hydrates SSR priming before replaying live parent delta and pre-upgrade expandos', async () => {
  const tag = 'test-late-prop-handoff';
  const rowBlock: TemplateBlockMeta = {
    h: '<li></li>',
    l: [2, 1],
    tx: [[[1, 0], [2]]],
    dp: { item: [0] },
    fs: 1,
  };
  registerTemplateData({
    [tag]: {
      v: TEMPLATE_META_VERSION,
      h: '<ul></ul><span></span>',
      l: [4, 1, 1],
      tx: [[[2, 0], [3]]],
      r: [[0, 'item', 0, [1, 0], 1]],
      b: [rowBlock],
      dp: { items: [1], label: [0] },
      p: ['items', 'id', ['item', 'text'], 'label'],
      tr: ['items', 'label'],
    },
  });

  type LinkNode = {
    nodeType: number;
    localName?: string;
    tagName?: string;
    data?: string;
    parentNode: LinkNode | null;
    previousSibling: LinkNode | null;
    nextSibling: LinkNode | null;
    firstChild: LinkNode | null;
    lastChild: LinkNode | null;
    childNodes: LinkNode[];
    isConnected: boolean;
    ownerDocument: unknown;
    appendChild(child: LinkNode): LinkNode;
    insertBefore(child: LinkNode, ref: LinkNode | null): LinkNode;
    removeChild(child: LinkNode): LinkNode;
    remove(): void;
  };
  const makeNode = (nodeType: number, extra: Partial<LinkNode> = {}): LinkNode => {
    const node: LinkNode = {
      nodeType,
      parentNode: null,
      previousSibling: null,
      nextSibling: null,
      firstChild: null,
      lastChild: null,
      childNodes: [],
      isConnected: true,
      ownerDocument: null,
      appendChild(child) {
        return node.insertBefore(child, null);
      },
      insertBefore(child, ref) {
        if (child.nodeType === 11) {
          while (child.firstChild) node.insertBefore(child.firstChild, ref);
          return child;
        }
        if (child.parentNode) child.parentNode.removeChild(child);
        child.parentNode = node;
        if (!ref) {
          child.previousSibling = node.lastChild;
          child.nextSibling = null;
          if (node.lastChild) node.lastChild.nextSibling = child;
          else node.firstChild = child;
          node.lastChild = child;
          node.childNodes.push(child);
        } else {
          const prev = ref.previousSibling;
          child.previousSibling = prev;
          child.nextSibling = ref;
          if (prev) prev.nextSibling = child;
          else node.firstChild = child;
          ref.previousSibling = child;
          const idx = node.childNodes.indexOf(ref);
          if (idx >= 0) node.childNodes.splice(idx, 0, child);
          else node.childNodes.push(child);
        }
        return child;
      },
      removeChild(child) {
        if (child.parentNode !== node) return child;
        if (child.previousSibling) child.previousSibling.nextSibling = child.nextSibling;
        else node.firstChild = child.nextSibling;
        if (child.nextSibling) child.nextSibling.previousSibling = child.previousSibling;
        else node.lastChild = child.previousSibling;
        child.parentNode = child.previousSibling = child.nextSibling = null;
        const idx = node.childNodes.indexOf(child);
        if (idx >= 0) node.childNodes.splice(idx, 1);
        return child;
      },
      remove() {
        node.parentNode?.removeChild(node);
      },
      ...extra,
    };
    return node;
  };

  const doc = {
    createComment: (data: string) => makeNode(8, { data, ownerDocument: null }),
    createTextNode: (data: string) => makeNode(3, { data, ownerDocument: null }),
    createDocumentFragment: () => makeNode(11),
    createElement: (name: string) => makeNode(1, { localName: name, tagName: name.toUpperCase() }),
    importNode(frag: { cloneNode(): LinkNode }) { return frag.cloneNode(); },
  };
  const ul = makeNode(1, { localName: 'ul', tagName: 'UL', ownerDocument: doc });
  const liA = makeNode(1, { localName: 'li', tagName: 'LI', ownerDocument: doc });
  liA.appendChild(makeNode(3, { data: 'Alpha', ownerDocument: doc }));
  const liB = makeNode(1, { localName: 'li', tagName: 'LI', ownerDocument: doc });
  liB.appendChild(makeNode(3, { data: 'Beta', ownerDocument: doc }));
  ul.appendChild(doc.createComment('wr'));
  ul.appendChild(doc.createComment('wi'));
  ul.appendChild(liA);
  ul.appendChild(doc.createComment('wi'));
  ul.appendChild(liB);
  ul.appendChild(doc.createComment('/wr'));
  const span = makeNode(1, { localName: 'span', tagName: 'SPAN', ownerDocument: doc });
  const spanText = makeNode(3, { data: 'SSR Label', ownerDocument: doc });
  span.appendChild(spanText);

  class LateChild extends TemplateElement {
    _items: unknown;
    _label: unknown;
    get items(): unknown { return this._items; }
    set items(v: unknown) { this._items = v; this[REQUEST_UPDATE]('items'); }
    get label(): unknown { return this._label; }
    set label(v: unknown) { this._label = v; this[REQUEST_UPDATE]('label'); }
    protected override $on(): Set<string> {
      return new Set(['items', 'label']);
    }
    override $createBlockInstance(
      _blockIndex: unknown,
      scope: { name: string; value: unknown; known?: boolean },
      parent: TemplateInstance,
      container: ParentNode & Node,
    ): TemplateInstance {
      const li = makeNode(1, { localName: 'li', tagName: 'LI', ownerDocument: doc });
      const text = makeNode(3, { data: '', ownerDocument: doc });
      li.appendChild(text);
      const inst: TemplateInstance = {
        meta: rowBlock,
        scope,
        parent,
        container,
        nodes: [li as unknown as Node],
        targets: [text as unknown as Node],
        conds: [],
        repeats: [],
      };
      this.$updateInstance(inst, false);
      return inst;
    }
  }

  const host = new LateChild();
  const hostRaw = host as unknown as {
    localName: string;
    tagName: string;
    isConnected: boolean;
    ownerDocument: unknown;
    childNodes: unknown[];
  };
  hostRaw.localName = tag;
  hostRaw.tagName = tag.toUpperCase();
  hostRaw.isConnected = true;
  hostRaw.ownerDocument = doc;
  hostRaw.childNodes.push(ul, span);
  ul.nextSibling = span;
  span.previousSibling = ul;
  ul.parentNode = hostRaw as unknown as LinkNode;
  span.parentNode = hostRaw as unknown as LinkNode;

  const rowA = Object.freeze({ id: 'a', text: 'Alpha' });
  const rowB = Object.freeze({ id: 'b', text: 'Beta' });
  const rowZ = Object.freeze({ id: 'z', text: 'Prepended' });

  // 1) SSR priming (replay = false) queued first, then live parent mutation (replay = true) before upgrade.
  const preUpgradeView = host as unknown as Element;
  const origProto = Object.getPrototypeOf(host);
  Object.setPrototypeOf(host, Object.prototype);
  Object.defineProperty(host, 'localName', { value: tag, configurable: true });
  writeComplexProperty(preUpgradeView, 'items', [rowA, rowB], false);
  writeComplexProperty(preUpgradeView, 'items', [rowZ, rowA, rowB], true);
  // 2) Pre-upgrade own expando property captured by WebUIElement constructor.
  host.$pu = { label: 'Live Expando Label' };
  Reflect.deleteProperty(host, 'localName');
  Object.setPrototypeOf(host, origProto);

  const warnings: string[] = [];
  const origWarn = console.warn;
  console.warn = (msg?: unknown) => { warnings.push(String(msg)); };
  try {
    host.connectedCallback();
    await new Promise((r) => setTimeout(r, 15));
  } finally {
    console.warn = origWarn;
  }

  const finalLis = ul.childNodes.filter((n) => n.nodeType === 1);
  assert.deepEqual(warnings, [], 'must not emit repeat-count or hydration-mismatch warnings');
  assert.equal(finalLis.length, 3);
  assert.equal(finalLis[1], liA, 'SSR row A DOM node identity must be preserved across prepend');
  assert.equal(finalLis[2], liB, 'SSR row B DOM node identity must be preserved across prepend');
  assert.deepEqual(finalLis.map((n) => n.firstChild?.data), ['Prepended', 'Alpha', 'Beta']);
  assert.equal(spanText.data, 'Live Expando Label', 'pre-upgrade expando must replay onto hydrated SSR DOM');
});

test('hydration mismatch snapshots synchronously so async post-hydration mutations never false-positive', async () => {
  const tag = 'test-sync-mismatch-snapshot';
  registerTemplateData({
    [tag]: {
      v: TEMPLATE_META_VERSION,
      h: '<div></div>',
      l: [2, 0],
      a: [['data-title', 0, 0]],
      ag: [[1, 0, 1]],
      dp: { title: [0] },
      p: ['title'],
      tr: ['title'],
    },
  });
  const prevState = window.__webui?.state;
  window.__webui!.state = { title: 'Server Title' };

  const attrs = new Map<string, string>([['data-title', 'Server Title']]);
  const inner = {
    nodeType: 1,
    localName: 'div',
    firstChild: null,
    lastChild: null,
    nextSibling: null,
    hasAttribute: (n: string) => attrs.has(n),
    getAttribute: (n: string) => attrs.get(n) ?? null,
    setAttribute: (n: string, v: string) => attrs.set(n, v),
    removeAttribute: (n: string) => attrs.delete(n),
  };

  class AsyncMutator extends TemplateElement {
    _title = 'Client Default';
    protected override $on(): Set<string> {
      return new Set(['title']);
    }
    get title(): string { return this._title; }
    set title(v: string) {
      this._title = v;
      this[REQUEST_UPDATE]('title');
    }
    protected override hydratedCallback(): void {
      queueMicrotask(() => {
        this.title = 'Valid Async Update';
      });
    }
  }

  const host = new AsyncMutator();
  const raw = host as unknown as {
    localName: string;
    tagName: string;
    isConnected: boolean;
    childNodes: unknown[];
  };
  raw.localName = tag;
  raw.tagName = tag.toUpperCase();
  raw.isConnected = true;
  raw.childNodes.push(inner);
  // Simulate a pre-hydration field initializer write recorded in $pw before SSR state seeds.
  host[REQUEST_UPDATE]('title');

  const warnings: string[] = [];
  const origWarn = console.warn;
  console.warn = (msg?: unknown) => { warnings.push(String(msg)); };
  try {
    host.connectedCallback();
    await new Promise((r) => setTimeout(r, 25));
  } finally {
    console.warn = origWarn;
    window.__webui!.state = prevState;
  }

  assert.deepEqual(warnings, [], 'seeded SSR state + valid async post-hydration update must not warn');
  assert.equal(attrs.get('data-title'), 'Valid Async Update');
});

test('empty client-created Light DOM child with queued SSR seed still clones template as client mount', () => {
  const tag = 'test-empty-client-pending-seed';
  registerTemplateData({ [tag]: { v: TEMPLATE_META_VERSION, h: '<p>Client</p>', l: [2, 0], tr: ['label'] } });
  let cloned = 0;
  const fakeDoc = globalThis.document as unknown as {
    createElement?: () => unknown;
    createDocumentFragment?: () => unknown;
    importNode?: () => unknown;
  };
  const origCreateElement = fakeDoc.createElement;
  const origCreateFragment = fakeDoc.createDocumentFragment;
  const origImportNode = fakeDoc.importNode;
  const fakeCE = globalThis.customElements as unknown as { upgrade?: () => void };
  const origUpgrade = fakeCE.upgrade;

  fakeDoc.createElement = () => ({
    innerHTML: '',
    content: {
      childNodes: [],
      firstChild: null,
      cloneNode: () => {
        cloned++;
        return { childNodes: [], firstChild: null };
      },
    },
  });
  fakeDoc.createDocumentFragment = () => ({ childNodes: [], firstChild: null, appendChild() {} });
  fakeDoc.importNode = () => {
    cloned++;
    return { childNodes: [], firstChild: null };
  };
  fakeCE.upgrade = () => {};

  try {
    class EmptyClientChild extends TemplateElement {}
    const el = new EmptyClientChild();
    const raw = el as unknown as {
      localName: string;
      tagName: string;
      isConnected: boolean;
      childNodes: unknown[];
      appendChild(node: unknown): unknown;
    };
    raw.localName = tag;
    raw.tagName = tag.toUpperCase();
    raw.isConnected = true;
    raw.appendChild = (node: unknown) => {
      raw.childNodes.push(node);
      return node;
    };

    // Queue an SSR seed on an empty Light DOM host — must NOT trick mountTemplate into SSR mode.
    writeComplexProperty(el, 'label', 'Seeded', false);
    el.connectedCallback();
    assert.equal(el.$hydratedFromSSR, false, 'empty client-created host must not be classified as SSR');
    assert.equal(cloned, 1, 'empty client-created host must clone its client template');
  } finally {
    fakeDoc.createElement = origCreateElement;
    fakeDoc.createDocumentFragment = origCreateFragment;
    fakeDoc.importNode = origImportNode;
    fakeCE.upgrade = origUpgrade;
  }
});

test('pre-upgrade expando and queued live :prop preserve chronological write order in both directions', () => {
  const tag = 'test-expando-prop-ordering';
  registerTemplateData({ [tag]: { v: TEMPLATE_META_VERSION, h: '', l: [0], tr: ['label'] } });

  // Case 1: expando written first, then newer live :prop -> live :prop deletes stale expando and wins.
  const first = Object.assign(new HTMLElement(), {
    localName: tag,
    tagName: tag.toUpperCase(),
  }) as unknown as Element & Record<string, unknown>;
  first.label = 'older-expando';
  writeComplexProperty(first, 'label', 'newer-prop', true);
  assert.equal(Object.hasOwn(first, 'label'), false, 'newer live :prop must clear superseded own expando');
  const p1 = consumePendingParentState(first);
  assert.equal(p1?.d?.label, 'newer-prop');

  // Case 2: live :prop written first, then newer expando -> expando stays on element and wins on replay.
  const second = Object.assign(new HTMLElement(), {
    localName: tag,
    tagName: tag.toUpperCase(),
  }) as unknown as Element & Record<string, unknown>;
  writeComplexProperty(second, 'label', 'older-prop', true);
  second.label = 'newer-expando';
  assert.equal(Object.hasOwn(second, 'label'), true);
  assert.equal(second.label, 'newer-expando');
});

test('deferred SSR activation keeps newer $dr writes over older queued live delta and stashed pre-upgrade values', () => {
  const tag = 'test-deferred-dr-precedence';
  registerTemplateData({
    [tag]: {
      v: TEMPLATE_META_VERSION,
      h: '<span></span>',
      l: [2, 1],
      tx: [[[1, 0], [0]]],
      dp: { label: [0] },
      p: ['label'],
      tr: ['label'],
    },
  });

  const textNode = { nodeType: 3, data: 'SSR', nextSibling: null };
  const span = {
    nodeType: 1,
    localName: 'span',
    firstChild: textNode,
    lastChild: textNode,
    childNodes: [textNode],
    nextSibling: null,
  };

  class DeferredPrecedence extends TemplateElement {
    _label = 'SSR';
    protected override $on(): Set<string> {
      return new Set(['label']);
    }
    protected override $sd(): boolean {
      return true;
    }
    get label(): string { return this._label; }
    set label(v: string) {
      this._label = v;
      this[REQUEST_UPDATE]('label');
    }
  }

  const host = new DeferredPrecedence();
  const raw = host as unknown as {
    localName: string;
    tagName: string;
    isConnected: boolean;
    childNodes: unknown[];
    $deferredSSR: boolean;
    $activateDeferredSSR(): void;
  };
  raw.localName = tag;
  raw.tagName = tag.toUpperCase();
  raw.isConnected = true;
  raw.childNodes.push(span);

  // Queue an older live delta before deferred mount.
  writeComplexProperty(host, 'label', 'older-queued-delta', true);
  host.connectedCallback();
  assert.equal(raw.$deferredSSR, true);

  // Newer write while deferred lands in `$dr` and must supersede older queued delta on activation.
  host.label = 'newest-deferred-write';
  raw.$activateDeferredSSR();
  assert.equal(host.label, 'newest-deferred-write');
  assert.equal(textNode.data, 'newest-deferred-write');
});

test('hydration mismatch snapshot captures nested object leaf values synchronously before post-mount mutation', async () => {
  const tag = 'test-sync-nested-mismatch-snapshot';
  registerTemplateData({
    [tag]: {
      v: TEMPLATE_META_VERSION,
      h: '<div><span></span></div>',
      l: [2, 2, 1],
      tx: [[[2, 0], [0]]],
      dp: { profile: [0] },
      p: [['profile', 'name']],
      tr: ['profile'],
    },
  });

  const textNode = { nodeType: 3, data: 'Server Name', nextSibling: null };
  const span = {
    nodeType: 1,
    localName: 'span',
    firstChild: textNode,
    lastChild: textNode,
    childNodes: [textNode],
    nextSibling: null,
  };
  const div = {
    nodeType: 1,
    localName: 'div',
    firstChild: span,
    lastChild: span,
    childNodes: [span],
    nextSibling: null,
  };

  class NestedMutator extends TemplateElement {
    profile = { name: 'Server Name' };
    protected override $on(): Set<string> {
      return new Set(['profile']);
    }
    protected override hydratedCallback(): void {
      // Mutate nested object synchronously after hydration completes: snapshot already
      // captured 'Server Name' (matching SSR DOM), so no false-positive warning may fire.
      this.profile.name = 'Mutated After Hydration';
    }
  }

  const host = new NestedMutator();
  const raw = host as unknown as {
    localName: string;
    tagName: string;
    isConnected: boolean;
    childNodes: unknown[];
  };
  raw.localName = tag;
  raw.tagName = tag.toUpperCase();
  raw.isConnected = true;
  raw.childNodes.push(div);
  host[REQUEST_UPDATE]('profile');

  const warnings: string[] = [];
  const origWarn = console.warn;
  console.warn = (msg?: unknown) => { warnings.push(String(msg)); };
  try {
    host.connectedCallback();
    await new Promise((r) => setTimeout(r, 25));
  } finally {
    console.warn = origWarn;
  }

  assert.deepEqual(warnings, [], 'mutating nested object properties after hydration must not trigger a false mismatch');
});

test('captured undecorated meta.tr own property preserves own-property identity on immediate and deferred SSR and respects detached native field writes', async () => {
  const { capturePreUpgrade } = await import('./template-element.js');
  const tag = 'test-own-prop-identity';
  registerTemplateData({
    [tag]: {
      v: TEMPLATE_META_VERSION,
      h: '<span></span>',
      l: [2, 1],
      tx: [[[1, 0], [0]]],
      dp: { label: [0] },
      p: ['label'],
      tr: ['label'],
    },
  });

  // 1. Immediate SSR mount: captured own property is restored onto `this.label` (not buried in $ts).
  const textA = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanA = { nodeType: 1, localName: 'span', firstChild: textA, lastChild: textA, childNodes: [textA], nextSibling: null };
  let seenInHydrated: unknown;
  class OwnRootEl extends TemplateElement {
    protected override hydratedCallback(): void {
      seenInHydrated = (this as unknown as { label?: unknown }).label;
    }
  }
  const hostA = new OwnRootEl();
  const rawA = hostA as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean;
  };
  rawA.localName = tag;
  rawA.tagName = tag.toUpperCase();
  rawA.isConnected = true;
  rawA.matches = () => false;
  rawA.childNodes.push(spanA);
  rawA.label = 'Pre-Upgrade Own';
  capturePreUpgrade(hostA, new Set());
  hostA.connectedCallback();
  assert.equal(seenInHydrated, 'Pre-Upgrade Own', 'hydratedCallback must read restored own property on `this`');
  assert.equal(Object.hasOwn(hostA, 'label'), true);
  assert.equal(textA.data, 'Pre-Upgrade Own');

  // 2. Detached native class-field replacement + post-upgrade detached write preserves newer write on connect!
  const textB = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanB = { nodeType: 1, localName: 'span', firstChild: textB, lastChild: textB, childNodes: [textB], nextSibling: null };
  const hostB = new OwnRootEl();
  const rawB = hostB as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean;
  };
  rawB.localName = tag;
  rawB.tagName = tag.toUpperCase();
  rawB.isConnected = false; // Detached upgrade!
  rawB.matches = () => false;
  rawB.childNodes.push(spanB);
  rawB.label = 'Stale Pre-Upgrade';
  capturePreUpgrade(hostB, new Set());
  // Native JS class field initializer replaces temporary accessor via [[DefineOwnProperty]].
  Object.defineProperty(rawB, 'label', { value: 'Class Default', writable: true, enumerable: true, configurable: true });
  // Post-upgrade detached assignment updates the data property before connection.
  rawB.label = 'Post-Upgrade Detached';
  rawB.isConnected = true;
  hostB.connectedCallback();
  assert.equal(rawB.label, 'Post-Upgrade Detached');
  assert.equal(textB.data, 'Post-Upgrade Detached');

  // 3. Client mount: newer pre-upgrade expando wins over older queued live :prop!
  const clientTag = 'test-client-expando-order';
  registerTemplateData({ [clientTag]: { v: TEMPLATE_META_VERSION, h: '<p></p>', l: [2, 0], tr: ['label'] } });
  const fakeDoc = globalThis.document as unknown as {
    createElement?: () => unknown;
    createDocumentFragment?: () => unknown;
    importNode?: () => unknown;
  };
  const origCE = fakeDoc.createElement;
  const origDF = fakeDoc.createDocumentFragment;
  const origIN = fakeDoc.importNode;
  const fakeCustom = globalThis.customElements as unknown as { upgrade?: () => void };
  const origUp = fakeCustom.upgrade;
  fakeDoc.createElement = () => ({ innerHTML: '', content: { childNodes: [], firstChild: null } });
  fakeDoc.createDocumentFragment = () => ({ childNodes: [], firstChild: null, appendChild() {} });
  fakeDoc.importNode = () => ({ childNodes: [], firstChild: null });
  fakeCustom.upgrade = () => {};
  try {
    const hostC = new OwnRootEl();
    const rawC = hostC as unknown as Record<string, unknown> & {
      localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
      matches(sel: string): boolean; appendChild(n: unknown): unknown;
    };
    rawC.localName = clientTag;
    rawC.tagName = clientTag.toUpperCase();
    rawC.isConnected = true;
    rawC.matches = () => false;
    rawC.appendChild = (n: unknown) => (rawC.childNodes.push(n), n);
    // Queue older live :prop FIRST, then write newer expando SECOND.
    writeComplexProperty(hostC, 'label', 'older-prop', true);
    rawC.label = 'newer-expando';
    capturePreUpgrade(hostC, new Set());
    hostC.connectedCallback();
    assert.equal(rawC.label, 'newer-expando', 'client mount must apply pre-upgrade expando after older queued :prop');

    // Reverse order: pre-upgrade expando -> detached upgrade -> newer live :prop BEFORE first connect!
    const hostC2 = new OwnRootEl();
    const rawC2 = hostC2 as unknown as Record<string, unknown> & {
      localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
      matches(sel: string): boolean; appendChild(n: unknown): unknown;
    };
    rawC2.localName = clientTag;
    rawC2.tagName = clientTag.toUpperCase();
    rawC2.isConnected = false; // Detached upgrade
    rawC2.matches = () => true;
    rawC2.appendChild = (n: unknown) => (rawC2.childNodes.push(n), n);
    rawC2.label = 'older-expando';
    capturePreUpgrade(hostC2, new Set());
    // Parent writes newer live :prop while child is upgraded but still detached!
    writeComplexProperty(hostC2, 'label', 'newer-live-prop', true);
    rawC2.isConnected = true;
    hostC2.connectedCallback();
    assert.equal(hostC2.$resolveValue('label'), 'newer-live-prop', 'newer detached live :prop must supersede older pre-upgrade expando');
  } finally {
    fakeDoc.createElement = origCE;
    fakeDoc.createDocumentFragment = origDF;
    fakeDoc.importNode = origIN;
    fakeCustom.upgrade = origUp;
  }

  // 4. Deferred SSR child with captured undecorated root: pending.s SSR priming must not overwrite $pu,
  //    and $destroy() before mount must restore an ordinary own data property without leaving an orphaned accessor.
  class DeferredOwnRootEl extends TemplateElement {
    protected override $sd(): boolean { return true; }
  }
  const textD = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanD = { nodeType: 1, localName: 'span', firstChild: textD, lastChild: textD, childNodes: [textD], nextSibling: null };
  const hostD = new DeferredOwnRootEl();
  const rawD = hostD as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean; $activateDeferredSSR(): void;
  };
  rawD.localName = tag;
  rawD.tagName = tag.toUpperCase();
  rawD.isConnected = true;
  rawD.matches = () => true;
  rawD.childNodes.push(spanD);
  rawD.label = 'Captured Pre-Upgrade';
  capturePreUpgrade(hostD, new Set());
  // Queue an older SSR seed (replayAfterHydration = false) before deferred mount.
  writeComplexProperty(hostD, 'label', 'Older SSR Seed', false);
  hostD.connectedCallback();
  // Activate deferred SSR: captured pre-upgrade value must survive pending.s priming!
  rawD.$activateDeferredSSR();
  assert.equal(rawD.label, 'Captured Pre-Upgrade', 'pending.s SSR seed must not overwrite captured $pu value');
  assert.equal(textD.data, 'Captured Pre-Upgrade');

  // Destroying a never-mounted deferred host must remove the temporary accessor and restore a plain own property.
  const hostE = new DeferredOwnRootEl();
  const rawE = hostE as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean;
  };
  rawE.localName = tag;
  rawE.tagName = tag.toUpperCase();
  rawE.isConnected = true;
  rawE.matches = () => true;
  rawE.childNodes.push({ nodeType: 1, localName: 'span', firstChild: null, lastChild: null, childNodes: [], nextSibling: null });
  rawE.label = 'Restored On Destroy';
  capturePreUpgrade(hostE, new Set());
  hostE.connectedCallback();
  hostE.$destroy();
  const descAfterDestroy = Object.getOwnPropertyDescriptor(hostE, 'label');
  assert.ok(descAfterDestroy && 'value' in descAfterDestroy, '$destroy must replace temporary accessor with plain own data property');
  assert.equal(descAfterDestroy.value, 'Restored On Destroy');

  // 5. Upgraded detached child with authored non-observable own field `label = null` receiving a live :prop write
  //    preserves `this.label` and schedules reactive DOM updates after SSR adoption.
  class AuthoredFieldEl extends TemplateElement {
    label: string | null = null;
  }
  const textF = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanF = { nodeType: 1, localName: 'span', firstChild: textF, lastChild: textF, childNodes: [textF], nextSibling: null };
  const hostF = new AuthoredFieldEl();
  const rawF = hostF as unknown as {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
  };
  rawF.localName = tag;
  rawF.tagName = tag.toUpperCase();
  rawF.isConnected = false; // Upgraded and detached
  rawF.childNodes.push(spanF);
  writeComplexProperty(hostF, 'label', 'Live Authored Value', true);
  assert.equal(Object.hasOwn(hostF, 'label'), true, 'live :prop write on upgraded detached host must not delete authored own field');
  rawF.isConnected = true;
  hostF.connectedCallback();
  assert.equal(hostF.label, 'Live Authored Value', 'authored own field must receive live :prop value');
  assert.equal(textF.data, 'Live Authored Value', 'non-observable authored field replay must request targeted DOM update');

  // 6. Upgraded detached host with captured undecorated `$pu` property overwritten by a live :prop write
  //    preserves `this.label` as an own property on mount instead of demoting it into `$ts`.
  const textG = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanG = { nodeType: 1, localName: 'span', firstChild: textG, lastChild: textG, childNodes: [textG], nextSibling: null };
  const hostG = new TemplateElement();
  const rawG = hostG as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean;
  };
  rawG.localName = tag;
  rawG.tagName = tag.toUpperCase();
  rawG.isConnected = false;
  rawG.matches = () => true;
  rawG.childNodes.push(spanG);
  rawG.label = 'Pre-Upgrade Label';
  capturePreUpgrade(hostG, new Set());
  writeComplexProperty(hostG, 'label', 'Detached Live Override', true);
  rawG.isConnected = true;
  hostG.connectedCallback();
  assert.equal(Object.hasOwn(hostG, 'label'), true, 'captured undecorated meta.tr property must remain an own property after live :prop override');
  assert.equal(rawG.label, 'Detached Live Override');
  assert.equal(textG.data, 'Detached Live Override');

  // 7. Destroying a deferred never-mounted host restores observable properties through their
  //    prototype setter (so reconnecting keeps reactivity intact without shadowing) while restoring
  //    non-observable template roots as plain own data properties (so getter-only accessors never throw).
  let deferH = true;
  class DeferredAccessorEl extends TemplateElement {
    private _label = 'init';
    get label(): string { return this._label; }
    set label(v: string) { this._label = v; this[REQUEST_UPDATE]('label'); }
    get title(): string { return 'readonly-proto'; }
    protected override $on(): Set<string> { return new Set(['label']); }
    protected override $sd(): boolean { return deferH; }
  }
  const textH = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanH = { nodeType: 1, localName: 'span', firstChild: textH, lastChild: textH, childNodes: [textH], nextSibling: null };
  const hostH = new DeferredAccessorEl();
  const rawH = hostH as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean;
  };
  rawH.localName = tag;
  rawH.tagName = tag.toUpperCase();
  rawH.isConnected = true;
  rawH.matches = () => true;
  rawH.childNodes.push(spanH);
  Object.defineProperty(hostH, 'label', { value: 'Pre-Upgrade Obs', configurable: true, writable: true, enumerable: true });
  Object.defineProperty(hostH, 'title', { value: 'Pre-Upgrade Readonly', configurable: true, writable: true, enumerable: true });
  window.__webui!.templates![tag].tr = ['label', 'title'];
  capturePreUpgrade(hostH, new Set(['label']));
  hostH.connectedCallback();
  assert.doesNotThrow(() => hostH.$destroy(), '$destroy must not throw on getter-only prototype accessor');
  assert.equal(Object.hasOwn(hostH, 'label'), false, '@observable must not be shadowed by an own data property after $destroy');
  assert.equal(hostH.label, 'Pre-Upgrade Obs');
  assert.equal(hostH.title, 'Pre-Upgrade Readonly');
  await assert.doesNotReject(() => whenRendered(hostH), '$destroy must not leave deferred host tracked as blocked');

  // Reconnect after $destroy() and verify reactive @observable writes still update the DOM.
  deferH = false;
  hostH.connectedCallback();
  hostH.label = 'After Reconnect';
  hostH[FLUSH_UPDATES]();
  assert.equal(textH.data, 'After Reconnect', '@observable write after destroy + reconnect must still update DOM');

  // 8. Deferred @attr write via setAttribute() before $destroy() must not be overwritten by stale $pu.
  const { attr } = await import('./decorators.js');
  let deferI = true;
  class DeferredAttrEl extends TemplateElement {
    declare label: string;
    protected override $on(): Set<string> { return new Set(['label']); }
    protected override $sd(): boolean { return deferI; }
  }
  attr(DeferredAttrEl.prototype, 'label');
  const textI = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanI = { nodeType: 1, localName: 'span', firstChild: textI, lastChild: textI, childNodes: [textI], nextSibling: null };
  const attrsI = new Map<string, string>([['label', 'A']]);
  const hostI = new DeferredAttrEl();
  const rawI = hostI as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean;
    getAttribute(n: string): string | null;
    setAttribute(n: string, v: string): void;
    hasAttribute(n: string): boolean;
    removeAttribute(n: string): void;
  };
  rawI.localName = tag;
  rawI.tagName = tag.toUpperCase();
  rawI.isConnected = true;
  rawI.matches = () => true;
  rawI.childNodes.push(spanI);
  rawI.getAttribute = (n: string) => attrsI.get(n) ?? null;
  rawI.hasAttribute = (n: string) => attrsI.has(n);
  rawI.setAttribute = (n: string, v: string) => {
    const prev = attrsI.get(n) ?? null;
    attrsI.set(n, v);
    hostI.attributeChangedCallback(n, prev, v);
  };
  rawI.removeAttribute = (n: string) => {
    const prev = attrsI.get(n) ?? null;
    attrsI.delete(n);
    hostI.attributeChangedCallback(n, prev, null);
  };
  Object.defineProperty(hostI, 'label', { value: 'A', configurable: true, writable: true, enumerable: true });
  capturePreUpgrade(hostI, new Set(['label']));
  hostI.connectedCallback(); // defers SSR hydration
  rawI.setAttribute('label', 'B'); // deferred @attr write while $pu still holds 'A'
  assert.equal(hostI.label, 'B');
  hostI.$destroy();
  assert.equal(hostI.label, 'B', '$destroy must not overwrite newer deferred @attr write with stale $pu');
  assert.equal(attrsI.get('label'), 'B', '$destroy must not reflect stale $pu back onto the attribute');
  deferI = false;
  hostI.connectedCallback(); // reconnect and hydrate
  assert.equal(hostI.label, 'B');
  hostI.label = 'C';
  hostI[FLUSH_UPDATES]();
  assert.equal(textI.data, 'C', '@attr remains reactive after deferred write + destroy + reconnect');
  assert.equal(attrsI.get('label'), 'C', '@attr continues reflecting to its attribute after destroy + reconnect');

  // 9. Detached SSR host with captured @observable overwritten before connection replays the newer write after SSR adoption.
  class DetachedObsEl extends TemplateElement {
    declare label: string;
    protected override $on(): Set<string> { return new Set(['label']); }
  }
  attr(DetachedObsEl.prototype, 'label');
  const textJ = { nodeType: 3, data: 'SSR', nextSibling: null };
  const spanJ = { nodeType: 1, localName: 'span', firstChild: textJ, lastChild: textJ, childNodes: [textJ], nextSibling: null };
  const hostJ = new DetachedObsEl();
  const rawJ = hostJ as unknown as Record<string, unknown> & {
    localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
    matches(sel: string): boolean;
  };
  rawJ.localName = tag;
  rawJ.tagName = tag.toUpperCase();
  rawJ.isConnected = false;
  rawJ.matches = () => true;
  rawJ.childNodes.push(spanJ);
  Object.defineProperty(hostJ, 'label', { value: 'Pre-Upgrade', configurable: true, writable: true, enumerable: true });
  capturePreUpgrade(hostJ, new Set(['label']));
  hostJ.label = 'Post-Upgrade Detached';
  const prevStateJ = window.__webui!.state;
  window.__webui!.state = { label: 'Older SSR State' };
  try {
    rawJ.isConnected = true;
    hostJ.connectedCallback();
    hostJ[FLUSH_UPDATES]();
  } finally {
    window.__webui!.state = prevStateJ;
  }
  assert.equal(hostJ.label, 'Post-Upgrade Detached', 'post-upgrade detached write must survive SSR bootstrap seeding');
  assert.equal(textJ.data, 'Post-Upgrade Detached', 'post-upgrade detached write must replay to SSR DOM after adoption');

  // 10. Detached upgrade -> property write -> setAttribute -> connect: the later explicit setAttribute
  //     must win across property, attribute, and bound DOM (both without and with an initial SSR attribute),
  //     while an upgrade-time attribute reaction alone still preserves the pre-upgrade capture.
  const { syncAttrProperties } = await import('./decorators.js');
  class DetachedAttrOrderEl extends TemplateElement {
    declare label: string;
    protected override $on(): Set<string> { return new Set(['label']); }
    protected override $sas(key: string): boolean { return !this.hasAttribute(key); }
    protected override $sa(): void { if (this.isConnected) syncAttrProperties(this, this.constructor as Function); }
  }
  attr(DetachedAttrOrderEl.prototype, 'label');

  const runDetachedAttrCase = (initialAttr: string | null, propWrite: string | null, attrWrite: string | null) => {
    const textNode = { nodeType: 3, data: 'SSR', nextSibling: null };
    const spanNode = { nodeType: 1, localName: 'span', firstChild: textNode, lastChild: textNode, childNodes: [textNode], nextSibling: null };
    const attrs = new Map<string, string>(initialAttr !== null ? [['label', initialAttr]] : []);
    const el = new DetachedAttrOrderEl();
    const raw = el as unknown as Record<string, unknown> & {
      localName: string; tagName: string; isConnected: boolean; childNodes: unknown[];
      matches(sel: string): boolean;
      getAttribute(n: string): string | null;
      setAttribute(n: string, v: string): void;
      hasAttribute(n: string): boolean;
      removeAttribute(n: string): void;
    };
    raw.localName = tag;
    raw.tagName = tag.toUpperCase();
    raw.isConnected = false;
    raw.matches = () => true;
    raw.childNodes.push(spanNode);
    raw.getAttribute = (n: string) => attrs.get(n) ?? null;
    raw.hasAttribute = (n: string) => attrs.has(n);
    raw.setAttribute = (n: string, v: string) => {
      const prev = attrs.get(n) ?? null;
      attrs.set(n, v);
      el.attributeChangedCallback(n, prev, v);
    };
    raw.removeAttribute = (n: string) => {
      const prev = attrs.get(n) ?? null;
      attrs.delete(n);
      el.attributeChangedCallback(n, prev, null);
    };
    Object.defineProperty(el, 'label', { value: 'A', configurable: true, writable: true, enumerable: true });
    capturePreUpgrade(el, new Set(['label']));
    if (initialAttr !== null) el.attributeChangedCallback('label', null, initialAttr);
    if (propWrite !== null) el.label = propWrite;
    if (attrWrite !== null) raw.setAttribute('label', attrWrite);
    raw.isConnected = true;
    el.connectedCallback();
    el[FLUSH_UPDATES]();
    return { prop: el.label, attr: attrs.get('label') ?? null, dom: textNode.data };
  };

  // Without initial attribute: pre-upgrade 'A' -> prop 'B' -> setAttribute 'C' -> connect => 'C' everywhere.
  assert.deepEqual(
    runDetachedAttrCase(null, 'B', 'C'),
    { prop: 'C', attr: 'C', dom: 'C' },
    'detached prop write followed by setAttribute (no initial attr) must end at setAttribute value',
  );
  // With initial attribute: pre-upgrade 'A' -> upgrade attr 'init' -> prop 'B' -> setAttribute 'C' -> connect => 'C'.
  assert.deepEqual(
    runDetachedAttrCase('init', 'B', 'C'),
    { prop: 'C', attr: 'C', dom: 'C' },
    'detached prop write followed by setAttribute (with initial attr) must end at setAttribute value',
  );
  // Upgrade-time reaction alone must still preserve pre-upgrade capture 'A' over initial attribute 'init'.
  assert.deepEqual(
    runDetachedAttrCase('init', null, null),
    { prop: 'A', attr: 'A', dom: 'A' },
    'upgrade-time attribute reaction must not overwrite pre-upgrade own property capture',
  );
});

test('$rr bulk repeat clear preserves anchor and siblings, disposes effects, and falls back safely', () => {
  interface MiniNode {
    nodeType: number;
    label: string;
    parentNode: MiniNode | null;
    childNodes: MiniNode[];
    readonly firstChild: MiniNode | null;
    readonly lastChild: MiniNode | null;
    readonly nextSibling: MiniNode | null;
    textContent: string;
    textClears: number;
    singleRemovals: number;
    appendChild(n: MiniNode): MiniNode;
    removeChild(n: MiniNode): MiniNode;
  }
  const makeNode = (nodeType: number, label: string): MiniNode => {
    const node: MiniNode = {
      nodeType,
      label,
      parentNode: null,
      childNodes: [],
      textClears: 0,
      singleRemovals: 0,
      get firstChild() { return this.childNodes[0] ?? null; },
      get lastChild() { return this.childNodes[this.childNodes.length - 1] ?? null; },
      get nextSibling() {
        const p = this.parentNode;
        if (!p) return null;
        const idx = p.childNodes.indexOf(this);
        return idx >= 0 ? (p.childNodes[idx + 1] ?? null) : null;
      },
      get textContent() { return ''; },
      set textContent(v: string) {
        if (v === '') {
          this.textClears++;
          for (const c of this.childNodes) c.parentNode = null;
          this.childNodes.length = 0;
        }
      },
      appendChild(child: MiniNode) {
        child.parentNode = this;
        this.childNodes.push(child);
        return child;
      },
      removeChild(child: MiniNode) {
        this.singleRemovals++;
        const idx = this.childNodes.indexOf(child);
        if (idx >= 0) this.childNodes.splice(idx, 1);
        child.parentNode = null;
        return child;
      },
    };
    return node;
  };

  const host = new TemplateElement();
  const removedListeners: string[] = [];
  const makeRowInst = (container: MiniNode, id: string): TemplateInstance => {
    const row = makeNode(1, `row-${id}`);
    container.appendChild(row);
    return {
      meta: { h: '' },
      container: container as unknown as ParentNode & Node,
      nodes: [row as unknown as Node],
      targets: [],
      conds: [],
      repeats: [],
      listeners: {
        t: { removeEventListener: (e: string) => removedListeners.push(`${id}:${e}`) } as unknown as EventTarget,
        e: 'click',
        c: false,
        handleEvent() {},
      },
    };
  };

  // 1. Whole-container clear uses textContent = '', preserves exact anchor, and disposes listeners + refs.
  const c1 = makeNode(1, 'tbody');
  const a1 = makeNode(8, 'anchor');
  c1.appendChild(a1);
  const r1 = makeRowInst(c1, '1');
  const r2 = makeRowInst(c1, '2');
  (host as unknown as Record<string, unknown>).lastRow = r2.nodes[0];
  r2.refs = ['lastRow', r2.nodes[0]];
  const rep1: RepeatBinding = {
    collection: 'items', itemVar: 'item', blockIndex: 0,
    container: c1 as unknown as ParentNode & Node,
    start: a1 as unknown as Comment,
    owner: { meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [] },
    instances: [r1, r2],
  };
  host.$rr(rep1, c1 as unknown as ParentNode & Node);
  assert.equal(c1.textClears, 1, 'whole-container clear must use bulk textContent = ""');
  assert.equal(c1.singleRemovals, 0);
  assert.deepEqual(c1.childNodes, [a1], 'anchor identity must be preserved as sole remaining child');
  assert.deepEqual(removedListeners, ['1:click', '2:click'], 'row listeners must be disposed before bulk clear');
  assert.equal((host as unknown as Record<string, unknown>).lastRow, undefined, 'row refs must be cleared on bulk clear');

  // 2. Sibling BEFORE anchor falls back to per-row removal without wiping sibling.
  const c2 = makeNode(1, 'div');
  const before = makeNode(1, 'before');
  const a2 = makeNode(8, 'anchor');
  c2.appendChild(before);
  c2.appendChild(a2);
  const rep2: RepeatBinding = {
    collection: 'items', itemVar: 'item', blockIndex: 0,
    container: c2 as unknown as ParentNode & Node,
    start: a2 as unknown as Comment,
    owner: { meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [] },
    instances: [makeRowInst(c2, '3'), makeRowInst(c2, '4')],
  };
  host.$rr(rep2, c2 as unknown as ParentNode & Node);
  assert.equal(c2.textClears, 0, 'container with leading sibling must not use textContent = ""');
  assert.equal(c2.singleRemovals, 2);
  assert.deepEqual(c2.childNodes, [before, a2]);

  // 3. Sibling AFTER last row falls back to per-row removal without wiping trailing sibling.
  const c3 = makeNode(1, 'div');
  const a3 = makeNode(8, 'anchor');
  c3.appendChild(a3);
  const rows3 = [makeRowInst(c3, '5'), makeRowInst(c3, '6')];
  const after = makeNode(1, 'after');
  c3.appendChild(after);
  const rep3: RepeatBinding = {
    collection: 'items', itemVar: 'item', blockIndex: 0,
    container: c3 as unknown as ParentNode & Node,
    start: a3 as unknown as Comment,
    owner: { meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [] },
    instances: rows3,
  };
  host.$rr(rep3, c3 as unknown as ParentNode & Node);
  assert.equal(c3.textClears, 0, 'container with trailing sibling must not use textContent = ""');
  assert.equal(c3.singleRemovals, 2);
  assert.deepEqual(c3.childNodes, [a3, after]);

  // 4. Nested repeat disposal stays iterative (no recursive $disposeInstance fallback)
  //    and does not bulk-clear a child container while its parent wrapper is still attached.
  const outer = makeNode(1, 'outer');
  const wrapper = makeNode(1, 'wrapper');
  outer.appendChild(wrapper);
  const a4 = makeNode(8, 'inner-anchor');
  wrapper.appendChild(a4);
  const innerRows = [makeRowInst(wrapper, '7'), makeRowInst(wrapper, '8')];
  const parentInst: TemplateInstance = {
    meta: { h: '' },
    container: outer as unknown as ParentNode & Node,
    nodes: [wrapper as unknown as Node],
    targets: [],
    conds: [],
    repeats: [],
  };
  parentInst.repeats.push({
    collection: 'items', itemVar: 'item', blockIndex: 0,
    container: wrapper as unknown as ParentNode & Node,
    start: a4 as unknown as Comment,
    owner: parentInst,
    instances: innerRows,
  });
  let rrCalls = 0;
  const origRr = host.$rr.bind(host);
  host.$rr = ((rep: RepeatBinding, container: ParentNode & Node) => {
    rrCalls++;
    origRr(rep, container);
  }) as typeof host.$rr;
  host.$removeInstance(parentInst);
  assert.equal(rrCalls, 0, 'child-container repeat must not call $rr before parent wrapper detaches');
  assert.equal(wrapper.textClears, 0, 'child container must not be wiped via textContent = "" during parent disposal');
  assert.equal(outer.childNodes.length, 0, 'parent wrapper must be detached from outer container');
});

test('$wire direct text-slot fast path preserves document order for colliding [parent, 0] slots and upgradeCache skips plain blocks', () => {
  interface WireNode {
    nodeType: number;
    localName: string;
    data?: string;
    childNodes: WireNode[];
    readonly firstChild: WireNode | null;
    nextSibling: WireNode | null;
    attrs?: Set<string>;
    hasAttribute?(n: string): boolean;
    insertBefore(n: WireNode, ref: WireNode | null): WireNode;
  }
  const makeWireNode = (nodeType: number, localName: string, attrs?: string[]): WireNode => {
    const attrSet = new Set(attrs);
    const n: WireNode = {
      nodeType,
      localName,
      childNodes: [],
      nextSibling: null,
      get firstChild() { return this.childNodes[0] ?? null; },
      hasAttribute: (k: string) => attrSet.has(k),
      insertBefore(child: WireNode, ref: WireNode | null) {
        const idx = ref ? this.childNodes.indexOf(ref) : this.childNodes.length;
        this.childNodes.splice(idx < 0 ? this.childNodes.length : idx, 0, child);
        for (let i = 0; i < this.childNodes.length; i++) {
          this.childNodes[i].nextSibling = this.childNodes[i + 1] ?? null;
        }
        return child;
      },
    };
    return n;
  };

  // 1. Direct text-slot fast path in $wire: colliding [1, 0] slots without explicit order must land in [t0, t1, staticSpan] order.
  const host = new TemplateElement();
  const rootFrag = makeWireNode(11, '#frag');
  const cell = makeWireNode(1, 'td');
  const staticSpan = makeWireNode(1, 'span');
  cell.insertBefore(staticSpan, null);
  rootFrag.insertBefore(cell, null);

  let textSeq = 0;
  Object.defineProperty(host, 'ownerDocument', {
    value: {
      createTextNode: (d: string) => {
        const t = makeWireNode(3, '#text');
        t.data = `${d}#${textSeq++}`;
        return t;
      },
    },
    configurable: true,
  });
  const collidingMeta: TemplateBlockMeta = {
    h: '<td><span></span></td>',
    tx: [[[1, 0], [0]], [[1, 0], [1]]],
  };
  const wired = (host as unknown as {
    $wire(r: Node, m: TemplateBlockMeta): TemplateInstance;
  }).$wire(rootFrag as unknown as Node, collidingMeta);
  assert.deepEqual(
    cell.childNodes,
    [wired.targets[0], wired.targets[1], staticSpan],
    'direct text-slot fast path must keep slot 0 before slot 1 before existing static firstChild',
  );

  // 2. upgradeCache in createStagingRoot: skips customElements.upgrade for plain HTML blocks,
  //    but always calls it for blocks containing custom elements (`<my-el>`) or customized built-ins (`is=...`).
  const fakeDoc = globalThis.document as unknown as {
    createElement?: () => unknown;
    importNode?: (frag: unknown) => unknown;
  };
  const origCE = fakeDoc.createElement;
  const origIN = fakeDoc.importNode;
  const fakeCustom = globalThis.customElements as unknown as { upgrade?: (n: unknown) => void };
  const origUp = fakeCustom.upgrade;
  let upgradeCalls = 0;
  const plainMeta: TemplateBlockMeta = { h: '<tr><td></td></tr>' };
  const customElMeta: TemplateBlockMeta = { h: '<div><my-widget></my-widget></div>' };
  const isAttrMeta: TemplateBlockMeta = { h: '<button is="fancy-btn"></button>' };

  const buildFragFor = (html: string): WireNode => {
    const f = makeWireNode(11, '#frag');
    if (html.includes('my-widget')) {
      const d = makeWireNode(1, 'div');
      d.insertBefore(makeWireNode(1, 'my-widget'), null);
      f.insertBefore(d, null);
    } else if (html.includes('fancy-btn')) {
      f.insertBefore(makeWireNode(1, 'button', ['is']), null);
    } else {
      const tr = makeWireNode(1, 'tr');
      tr.insertBefore(makeWireNode(1, 'td'), null);
      f.insertBefore(tr, null);
    }
    return f;
  };

  fakeDoc.createElement = () => {
    let html = '';
    return {
      set innerHTML(v: string) { html = v; },
      get content() { return { __html: html }; },
    };
  };
  fakeDoc.importNode = (frag: unknown) => buildFragFor((frag as { __html: string }).__html);
  fakeCustom.upgrade = () => { upgradeCalls++; };
  try {
    const blockHost = new TemplateElement();
    Object.defineProperty(blockHost, '$meta', {
      value: { v: 8, h: '', b: [plainMeta, customElMeta, isAttrMeta] },
      configurable: true,
    });
    const parentInst: TemplateInstance = {
      meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [],
    };
    const cont = makeWireNode(11, '#frag') as unknown as ParentNode & Node;

    upgradeCalls = 0;
    blockHost.$createBlockInstance(0, undefined, parentInst, cont);
    blockHost.$createBlockInstance(0, undefined, parentInst, cont);
    assert.equal(upgradeCalls, 0, 'plain HTML block must never invoke customElements.upgrade');

    blockHost.$createBlockInstance(1, undefined, parentInst, cont);
    blockHost.$createBlockInstance(1, undefined, parentInst, cont);
    assert.equal(upgradeCalls, 2, 'block containing <my-widget> must invoke customElements.upgrade every time');

    upgradeCalls = 0;
    blockHost.$createBlockInstance(2, undefined, parentInst, cont);
    assert.equal(upgradeCalls, 1, 'block containing customized built-in is="..." must invoke customElements.upgrade');
  } finally {
    fakeDoc.createElement = origCE;
    fakeDoc.importNode = origIN;
    fakeCustom.upgrade = origUp;
  }
});

test('build-time meta.bp ($mb and $bp) patches primitives, null/undefined, NaN, mutable objects, inverted booleans, and SSR cache misses', () => {
  interface BpNode {
    nodeType: number;
    localName: string;
    data: string;
    childNodes: BpNode[];
    attrs: Map<string, string>;
    parentNode: BpNode | null;
    readonly firstChild: BpNode | null;
    readonly firstElementChild: BpNode | null;
    readonly nextSibling: BpNode | null;
    readonly nextElementSibling: BpNode | null;
    insertBefore(n: BpNode, ref: BpNode | null): BpNode;
    appendChild(n: BpNode): BpNode;
    setAttribute(k: string, v: string): void;
    removeAttribute(k: string): void;
    getAttribute(k: string): string | null;
    hasAttribute(k: string): boolean;
    cloneNode(deep?: boolean): BpNode;
  }
  let attrReads = 0;
  let dataReads = 0;
  const makeEl = (nodeType: number, localName: string, data = ''): BpNode => {
    let rawData = data;
    const node: BpNode = {
      nodeType,
      localName,
      get data() { dataReads++; return rawData; },
      set data(v: string) { rawData = v; },
      childNodes: [],
      attrs: new Map(),
      parentNode: null,
      get firstChild() { return this.childNodes[0] ?? null; },
      get firstElementChild() { return this.childNodes.find(c => c.nodeType === 1) ?? null; },
      get nextSibling() {
        const p = this.parentNode;
        if (!p) return null;
        const i = p.childNodes.indexOf(this);
        return i >= 0 ? (p.childNodes[i + 1] ?? null) : null;
      },
      get nextElementSibling() {
        for (let c = this.nextSibling; c; c = c.nextSibling) if (c.nodeType === 1) return c;
        return null;
      },
      insertBefore(child: BpNode, ref: BpNode | null) {
        if (child.nodeType === 11) {
          for (const sub of child.childNodes.splice(0)) this.insertBefore(sub, ref);
          return child;
        }
        const idx = ref ? this.childNodes.indexOf(ref) : this.childNodes.length;
        child.parentNode = this;
        this.childNodes.splice(idx < 0 ? this.childNodes.length : idx, 0, child);
        return child;
      },
      appendChild(child: BpNode) { return this.insertBefore(child, null); },
      setAttribute(k: string, v: string) { this.attrs.set(k, v); },
      removeAttribute(k: string) { this.attrs.delete(k); },
      getAttribute(k: string) { attrReads++; return this.attrs.get(k) ?? null; },
      hasAttribute(k: string) { attrReads++; return this.attrs.has(k); },
      cloneNode(deep?: boolean) {
        const copy = makeEl(this.nodeType, this.localName, rawData);
        for (const [k, v] of this.attrs) copy.attrs.set(k, v);
        if (deep) for (const c of this.childNodes) copy.appendChild(c.cloneNode(true));
        return copy;
      },
    };
    return node;
  };

  const bpMeta: TemplateBlockMeta = {
    h: '<tr class="row"><td></td><td><a></a></td></tr>',
    tx: [[[2, 0], [0]], [[4, 0], [1]]],
    a: [
      ['data-id', 0, 0],
      ['data-active', 2, [[0], [2]]],
      ['data-hidden', 2, [[1], [3]]],
    ],
    ag: [[1, 0, 3]],
    fs: 3,
    bp: [[0, -2, 2], [1, 3], [0, 0, 0], ['id', 'label'], ['id', 'active', 'visible'], [0, 1, 2]],
  };

  const fakeDoc = globalThis.document as unknown as {
    createElement?: (tag: string) => unknown;
    createTextNode?: (s: string) => unknown;
    createDocumentFragment?: () => unknown;
    importNode?: (f: unknown) => unknown;
  };
  const origCE = fakeDoc.createElement;
  const origCT = fakeDoc.createTextNode;
  const origCF = fakeDoc.createDocumentFragment;
  const origIN = fakeDoc.importNode;

  const buildRowFrag = () => {
    const frag = makeEl(11, '#frag');
    const tr = makeEl(1, 'tr');
    const td1 = makeEl(1, 'td');
    const td2 = makeEl(1, 'td');
    const a = makeEl(1, 'a');
    td2.appendChild(a);
    tr.appendChild(td1);
    tr.appendChild(td2);
    frag.appendChild(tr);
    return frag;
  };
  fakeDoc.createElement = () => ({ set innerHTML(_v: string) {}, get content() { return {}; } });
  fakeDoc.createTextNode = (s: string) => makeEl(3, '#text', s);
  fakeDoc.createDocumentFragment = () => makeEl(11, '#frag');
  fakeDoc.importNode = () => buildRowFrag();

  try {
    const host = new TemplateElement();
    Object.defineProperties(host, {
      $meta: { value: { v: 8, h: '', b: [bpMeta], p: [['row', 'id'], ['row', 'label'], ['row', 'active'], ['row', 'visible']] }, configurable: true },
      ownerDocument: { value: globalThis.document, configurable: true },
    });
    const container = makeEl(11, '#frag');
    const owner: TemplateInstance = {
      meta: { h: '' }, container: container as unknown as ParentNode & Node,
      nodes: [], targets: [], conds: [], repeats: [],
    };
    const rep: RepeatBinding = {
      collection: 'rows', itemVar: 'row', blockIndex: 0,
      container: container as unknown as ParentNode & Node, start: null,
      owner, instances: [],
    };

    const dynObj = { n: 1, toString() { return `obj-${this.n}`; } };
    const initial = [
      { id: 10, label: 'Alpha', active: true, visible: true },
      { id: Number.NaN, label: dynObj, active: false, visible: false },
    ];
    const mounted = host.$mb(rep, initial, 0, 2, container as unknown as ParentNode & Node, rep.instances, 0, null);
    assert.equal(mounted, 2);
    assert.equal(container.childNodes.length, 2);
    assert.equal((rep.instances[0].targets[0] as unknown as BpNode).data, '10');
    assert.equal((rep.instances[0].targets[1] as unknown as BpNode).data, 'Alpha');
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.get('data-id'), '10');
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-active'), true);
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-hidden'), false);
    assert.equal((rep.instances[1].targets[0] as unknown as BpNode).data, 'NaN');
    assert.equal((rep.instances[1].targets[1] as unknown as BpNode).data, 'obj-1');
    assert.equal((rep.instances[1].nodes[0] as unknown as BpNode).attrs.has('data-hidden'), true);

    // Patch row 0 (label changed, id/active/visible unchanged) & row 1 (NaN unchanged, mutable toString object mutated).
    attrReads = 0;
    dataReads = 0;
    dynObj.n = 2;
    const next = [
      { id: 10, label: 'Alpha!', active: true, visible: true },
      { id: Number.NaN, label: dynObj, active: false, visible: true },
    ];
    assert.equal(host.$bp(rep, rep.instances, next, 2, 0, 1, 0, 1), true);
    assert.equal(attrReads, 0, 'cached primitive/boolean attrs must skip DOM reads on steady-state $bp');
    assert.equal((rep.instances[0].targets[1] as unknown as BpNode).data, 'Alpha!');
    assert.equal((rep.instances[1].targets[1] as unknown as BpNode).data, 'obj-2', 'mutable object must never skip toString re-evaluation');
    assert.equal((rep.instances[1].nodes[0] as unknown as BpNode).attrs.has('data-hidden'), false);

    // Null/undefined removes string attribute and clears text to ''.
    const cleared = [{ id: null, label: undefined, active: false, visible: false }, next[1]];
    assert.equal(host.$bp(rep, rep.instances, cleared, 1, 0, -1, 0, 0), true);
    assert.equal((rep.instances[0].targets[0] as unknown as BpNode).data, '');
    assert.equal((rep.instances[0].targets[1] as unknown as BpNode).data, '');
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-id'), false);
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-active'), false);
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-hidden'), true);

    // Empty arrays and empty objects must evaluate falsy in boolean attributes (SSR parity with isConditionTruthy).
    const emptyCollections = [{ id: 1, label: 'x', active: [], visible: {} }, next[1]];
    assert.equal(host.$bp(rep, rep.instances, emptyCollections, 1, 0, -1, 0, 0), true);
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-active'), false, '[] must be falsy');
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-hidden'), true, '!{} must be true');

    // Non-blueprint $updateInstance (requireKnownState=true) must invalidate cached values so returning to an earlier value writes DOM.
    const backToV1 = { id: 1, label: 'v1', active: false, visible: true };
    const toV2 = { id: 1, label: 'v2', active: true, visible: false };
    assert.equal(host.$bp(rep, rep.instances, [backToV1, next[1]], 1, 0, -1, 0, 0), true);
    rep.instances[0].scope!.value = toV2;
    host.$updateInstance(rep.instances[0], true);
    assert.equal((rep.instances[0].targets[1] as unknown as BpNode).data, 'v2');
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-active'), true);
    assert.equal(host.$bp(rep, rep.instances, [backToV1, next[1]], 1, 0, -1, 0, 0), true);
    assert.equal((rep.instances[0].targets[1] as unknown as BpNode).data, 'v1', 'returning to pre-fallback value must not hit stale cache');
    assert.equal((rep.instances[0].nodes[0] as unknown as BpNode).attrs.has('data-active'), false);

    // The text placeholder inserted before <a> changes firstChild, but not firstElementChild.
    const mixedMeta: TemplateBlockMeta = {
      h: '<tr><td></td><td><a></a></td></tr>',
      tx: [[[3, 0], [0]], [[4, 0], [1]]],
      bp: [[0, -2, 2], [2, 3], [], ['id', 'label'], [], []],
    };
    Object.defineProperty(host, '$meta', { value: { v: 8, h: '', b: [mixedMeta] } });
    const mixed = host.$createBlockInstance(0, { name: 'row', value: initial[0], known: true }, owner, rep.container!)!;
    const cell = (mixed.nodes[0] as unknown as BpNode).childNodes[1];
    assert.equal(cell.firstChild?.data, '10');
    assert.equal(cell.firstElementChild?.firstChild?.data, 'Alpha');

    // Dropped-element fallback (e.g. nested <form> or stray <tr>/<td> dropped by browser HTML parser):
    // getBpPlan caches null and falls back to $wire, leaving missing ordinals unwired.
    // wireAttrs must truncate targets.length to tc so $updateInstance and $bp never dereference undefined in patchBpRow.
    const droppedMeta: TemplateBlockMeta = {
      h: '<form><form><span></span></form></form>',
      fs: 3,
      dp: { row: [0, 1] },
      tx: [[[3, 0], [0]]],
      a: [['class', 0, 1]],
      ag: [[3, 0, 1]],
      bp: [[0, 1], [2], [2], ['name'], ['cls'], [0]],
    };
    const partialDropMeta: TemplateBlockMeta = {
      h: '<div><span></span><form><form></form></form><b></b></div>',
      fs: 3,
      dp: { row: [0, 1] },
      tx: [[[2, 0], [2]], [[5, 0], [3]]],
      bp: [[0, 0, ~1, 2, ~2], [1, 4], [], ['a', 'b'], [], []],
    };
    fakeDoc.createElement = () => {
      const box = { html: '' };
      return {
        set innerHTML(v: string) { box.html = v; },
        get content() { return box; },
      };
    };
    fakeDoc.importNode = (tplContent: unknown) => {
      const html = (tplContent as { html?: string })?.html;
      const frag = makeEl(11, '#frag');
      if (html === droppedMeta.h) {
        // Browser drops inner <form> -> <form><span></span></form> (2 elements, ordinal 2 missing).
        const form = makeEl(1, 'form');
        form.appendChild(makeEl(1, 'span'));
        frag.appendChild(form);
      } else if (html === partialDropMeta.h) {
        // Browser drops inner <form> -> <div><span></span><form></form><b></b></div> (4 elements, ordinal 4 missing).
        const div = makeEl(1, 'div');
        div.appendChild(makeEl(1, 'span'));
        div.appendChild(makeEl(1, 'form'));
        div.appendChild(makeEl(1, 'b'));
        frag.appendChild(div);
      }
      return frag;
    };
    const host2 = new TemplateElement();
    Object.defineProperties(host2, {
      $meta: {
        value: {
          v: 8, h: '', b: [droppedMeta, partialDropMeta],
          p: [['row', 'name'], ['row', 'cls'], ['row', 'a'], ['row', 'b']],
        },
        configurable: true,
      },
      ownerDocument: { value: globalThis.document, configurable: true },
    });
    const frag2 = makeEl(11, '#frag');
    const owner2: TemplateInstance = {
      meta: { h: '' }, container: frag2 as unknown as ParentNode & Node,
      nodes: [], targets: [], conds: [], repeats: [],
    };
    const scope0 = { name: 'row', value: { id: 1, name: 'Ada', cls: 'hi' }, known: true };
    const instDropped = host2.$createBlockInstance(0, scope0, owner2, frag2 as unknown as ParentNode & Node)!;
    assert.ok(instDropped, 'dropped-element block must still mount via $wire fallback without throwing');
    assert.equal(instDropped.targets.length, 2, 'missing targets must truncate targets.length to tc');
    const repDropped: RepeatBinding = {
      collection: 'rows', itemVar: 'row', blockIndex: 0,
      container: frag2 as unknown as ParentNode & Node, start: null,
      owner: owner2, instances: [instDropped],
    };
    const nextDropped = [{ id: 1, name: 'Grace', cls: 'ok' }];
    assert.equal(host2.$bp(repDropped, repDropped.instances, nextDropped, 1, 0, -1, 0, 0), false);
    scope0.value = nextDropped[0];
    host2.$updateInstance(instDropped, false, 'row');

    const scope1 = { name: 'row', value: { id: 2, a: 'first', b: 'second' }, known: true };
    const instPartial = host2.$createBlockInstance(1, scope1, owner2, frag2 as unknown as ParentNode & Node)!;
    assert.equal(instPartial.targets.length, 2, 'partial target drop must disable blueprint cache length');
    assert.equal((instPartial.targets[0] as unknown as BpNode).data, 'first');
    const repPartial: RepeatBinding = {
      collection: 'rows', itemVar: 'row', blockIndex: 1,
      container: frag2 as unknown as ParentNode & Node, start: null,
      owner: owner2, instances: [instPartial],
    };
    const nextPartial = [{ id: 2, a: 'updated', b: 'still-missing' }];
    assert.equal(host2.$bp(repPartial, repPartial.instances, nextPartial, 1, 0, -1, 0, 0), false);
    scope1.value = nextPartial[0];
    host2.$updateInstance(instPartial, false, 'row');
    assert.equal((instPartial.targets[0] as unknown as BpNode).data, 'updated');
  } finally {
    fakeDoc.createElement = origCE;
    fakeDoc.createTextNode = origCT;
    fakeDoc.createDocumentFragment = origCF;
    fakeDoc.importNode = origIN;
  }
});

test('blueprint row removal and bulk clear track dynamically appended WebUI descendants for $whenRendered', async () => {
  const rc = await import('./render-completion.js');

  for (const mode of ['single', 'bulk'] as const) {
    const parent = new TemplateElement();
    Object.defineProperty(parent, 'isConnected', { value: true, writable: true, configurable: true });

    const child = new TemplateElement();
    let childConnected = true;
    Object.defineProperty(child, 'isConnected', { get: () => childConnected, configurable: true });

    type FakeNode = {
      nodeType: number;
      parentNode: FakeNode | null;
      childNodes: FakeNode[];
      readonly firstChild: FakeNode | null;
      readonly lastChild: FakeNode | null;
      readonly nextSibling: FakeNode | null;
      textContent: string;
      appendChild(n: FakeNode): FakeNode;
      removeChild(n: FakeNode): FakeNode;
    };

    const disconnectSubtree = (node: FakeNode): void => {
      if ((node as unknown) === child) {
        childConnected = false;
        rc.renderWork?.c(child);
      }
      for (const c of node.childNodes) disconnectSubtree(c);
    };

    const makeNode = (nodeType: number): FakeNode => {
      const n: FakeNode = {
        nodeType,
        parentNode: null,
        childNodes: [],
        get firstChild() { return this.childNodes[0] ?? null; },
        get lastChild() { return this.childNodes[this.childNodes.length - 1] ?? null; },
        get nextSibling() {
          const p = this.parentNode;
          if (!p) return null;
          const i = p.childNodes.indexOf(this);
          return i >= 0 ? (p.childNodes[i + 1] ?? null) : null;
        },
        get textContent() { return ''; },
        set textContent(v: string) {
          if (v === '') {
            const removed = this.childNodes.splice(0);
            for (const c of removed) {
              c.parentNode = null;
              disconnectSubtree(c);
            }
          }
        },
        appendChild(c: FakeNode) {
          c.parentNode = this;
          this.childNodes.push(c);
          return c;
        },
        removeChild(c: FakeNode) {
          const i = this.childNodes.indexOf(c);
          if (i >= 0) this.childNodes.splice(i, 1);
          c.parentNode = null;
          disconnectSubtree(c);
          return c;
        },
      };
      return n;
    };

    const container = makeNode(1);
    container.parentNode = parent as unknown as FakeNode;
    const anchor = makeNode(8);
    const row1 = makeNode(1);
    const row2 = makeNode(1);
    container.appendChild(anchor);
    container.appendChild(row1);
    container.appendChild(row2);

    // Application code dynamically appends a WebUI descendant inside blueprint row1.
    row1.appendChild(child as unknown as FakeNode);
    Object.defineProperty(child, 'parentNode', { value: row1, configurable: true });
    Object.defineProperty(child, 'parentElement', { value: row1, configurable: true });

    const bpMeta: TemplateBlockMeta = {
      h: '<tr><td></td></tr>',
      fs: 3,
      bp: [[0], [1], [], ['label'], [], []],
    };
    const inst1: TemplateInstance = {
      meta: bpMeta,
      container: container as unknown as ParentNode & Node,
      nodes: [row1 as unknown as Node],
      targets: [], conds: [], repeats: [],
    };
    const inst2: TemplateInstance = {
      meta: bpMeta,
      container: container as unknown as ParentNode & Node,
      nodes: [row2 as unknown as Node],
      targets: [], conds: [], repeats: [],
    };
    const rep: RepeatBinding = {
      collection: 'rows', itemVar: 'row', blockIndex: 0,
      container: container as unknown as ParentNode & Node,
      start: anchor as unknown as Comment,
      owner: { meta: { h: '' }, container: container as unknown as ParentNode & Node, nodes: [], targets: [], conds: [], repeats: [] },
      instances: [inst1, inst2],
      bpUniform: true,
    };

    rc.queueRenderWork(parent, rc.UPDATE_WORK);
    rc.queueRenderWork(child, rc.UPDATE_WORK);
    const waited = rc.whenRendered(parent, undefined, () => `done-${mode}`);
    await Promise.resolve();

    const prev = rc.renderWork?.n(parent);
    if (mode === 'single') {
      parent.$removeInstance(inst1);
    } else {
      assert.equal(parent.$rr(rep, container as unknown as ParentNode & Node), true);
    }
    rc.finishRenderWork(child, rc.UPDATE_WORK);
    rc.finishRenderWork(parent, rc.UPDATE_WORK);
    rc.renderWork?.l(parent, prev);

    assert.equal(
      await waited,
      `done-${mode}`,
      `parent $whenRendered() must resolve instead of abandoning on blueprint ${mode} removal`,
    );
    assert.equal(rc.observingRender, false);
  }
});

test('relocating a parent block with a top-level bpUniform repeat updates every row container off the staging fragment', () => {
  type RelocNode = {
    nodeType: number;
    parentNode: RelocNode | null;
    childNodes: RelocNode[];
    readonly firstChild: RelocNode | null;
    readonly lastChild: RelocNode | null;
    readonly nextSibling: RelocNode | null;
    insertBefore(c: RelocNode, ref: RelocNode | null): RelocNode;
  };
  const makeReloc = (nodeType: number): RelocNode => ({
    nodeType,
    parentNode: null,
    childNodes: [],
    get firstChild() { return this.childNodes[0] ?? null; },
    get lastChild() { return this.childNodes[this.childNodes.length - 1] ?? null; },
    get nextSibling() {
      const p = this.parentNode;
      if (!p) return null;
      const i = p.childNodes.indexOf(this);
      return i >= 0 ? (p.childNodes[i + 1] ?? null) : null;
    },
    insertBefore(c: RelocNode, ref: RelocNode | null) {
      if (c.nodeType === 11) {
        for (const sub of c.childNodes.splice(0)) this.insertBefore(sub, ref);
        return c;
      }
      if (c.parentNode) {
        const old = c.parentNode.childNodes.indexOf(c);
        if (old >= 0) c.parentNode.childNodes.splice(old, 1);
      }
      const idx = ref ? this.childNodes.indexOf(ref) : this.childNodes.length;
      c.parentNode = this;
      this.childNodes.splice(idx < 0 ? this.childNodes.length : idx, 0, c);
      return c;
    },
  });

  const staging = makeReloc(11);
  const liveContainer = makeReloc(1);
  const anchor = makeReloc(8);
  const r0 = makeReloc(1);
  const r1 = makeReloc(1);
  staging.insertBefore(anchor, null);
  staging.insertBefore(r0, null);
  staging.insertBefore(r1, null);

  const bpMeta: TemplateBlockMeta = {
    h: '<div></div>', fs: 3, bp: [[], [0], [], ['label'], [], []],
  };
  const host = new TemplateElement();
  const condInst: TemplateInstance = {
    meta: { h: '' },
    container: staging as unknown as ParentNode & Node,
    nodes: [anchor as unknown as Node],
    targets: [], conds: [], repeats: [],
  };
  const rowInst0: TemplateInstance = {
    meta: bpMeta,
    container: staging as unknown as ParentNode & Node,
    parent: condInst,
    nodes: [r0 as unknown as Node],
    targets: [], conds: [], repeats: [],
  };
  const rowInst1: TemplateInstance = {
    meta: bpMeta,
    container: staging as unknown as ParentNode & Node,
    parent: condInst,
    nodes: [r1 as unknown as Node],
    targets: [], conds: [], repeats: [],
  };
  const rep: RepeatBinding = {
    collection: 'rows', itemVar: 'row', blockIndex: 0,
    container: staging as unknown as ParentNode & Node,
    start: anchor as unknown as Comment,
    owner: condInst,
    instances: [rowInst0, rowInst1],
    bpUniform: true,
  };
  condInst.repeats.push(rep);

  host.$insertInstanceBefore(null, liveContainer as unknown as ParentNode & Node, condInst);
  assert.equal(condInst.container, liveContainer as unknown as ParentNode & Node);
  assert.equal(rep.container, liveContainer as unknown as ParentNode & Node);
  assert.equal(rowInst0.container, liveContainer as unknown as ParentNode & Node);
  assert.equal(rowInst1.container, liveContainer as unknown as ParentNode & Node);
  assert.equal(staging.childNodes.length, 0);
});
